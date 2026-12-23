//! Named pipe local: el canal que en Unix es un socket. Solo el usuario que lo creó puede abrirlo (DACL con su SID),
//! nunca desde otra máquina (`PIPE_REJECT_REMOTE_CLIENTS`), y la primera instancia es única
//! (`FILE_FLAG_FIRST_PIPE_INSTANCE`): una segunda Arusty no puede escuchar con el mismo nombre. `serve`/`send` llevan
//! los eventos de los hooks en un sentido; `serve_duplex`/`request`, la API local (`ctl.rs`): una línea y su respuesta.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::{Arc, mpsc};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND, READ_CONTROL, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Lo que cabe en la tubería sin que el cliente espere a que el servidor lea: un evento ocupa unos cientos de bytes.
const BUFFER: u32 = 64 << 10;

/// Escucha `name` en un hilo y llama a `on_conn` en un hilo propio por cada cliente, con la conexión para leerla
/// hasta que el cliente la cierra. Falla si la tubería ya existe (otra Arusty escucha).
pub fn serve(name: &str, on_conn: impl Fn(File) + Send + Sync + 'static) -> io::Result<()> {
    listen(name, PIPE_ACCESS_INBOUND, on_conn)
}

/// Como `serve`, pero la conexión es de ida y vuelta y `on_conn` recibe también el PID del cliente. Una conexión cuyo
/// PID no se puede leer se cierra sin llamar a `on_conn`.
pub fn serve_duplex(name: &str, on_conn: impl Fn(File, u32) + Send + Sync + 'static) -> io::Result<()> {
    listen(name, PIPE_ACCESS_DUPLEX, move |conn| {
        let mut pid = 0;
        // SAFETY: `conn` es el extremo de servidor de una tubería con un cliente conectado.
        if unsafe { GetNamedPipeClientProcessId(conn.as_raw_handle(), &mut pid) } != 0 {
            on_conn(conn, pid);
        }
    })
}

fn listen(name: &str, access: u32, on_conn: impl Fn(File) + Send + Sync + 'static) -> io::Result<()> {
    let sid = user_sid()?;
    let sddl = format!("O:{sid}D:P(A;;GA;;;{sid})");
    let name = wide(name);
    // Wine (11.23) no hace caso de FILE_FLAG_FIRST_PIPE_INSTANCE: se mira antes si la tubería ya existe. Sin
    // instancias, WaitNamedPipeW falla al momento con ERROR_FILE_NOT_FOUND; si existe, devuelve 1 o espera 1 ms.
    // SAFETY: `name` acaba en 0.
    if unsafe { WaitNamedPipeW(name.as_ptr(), 1) } != 0 || io::Error::last_os_error().raw_os_error() != Some(ERROR_FILE_NOT_FOUND as i32) {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    let mut next = create(&name, &sddl, access, true)?;
    let on_conn = Arc::new(on_conn);
    std::thread::Builder::new().name("arusty-pipe".into()).spawn(move || {
        loop {
            // SAFETY: `next` es una instancia abierta de la tubería; sin OVERLAPPED, espera a un cliente.
            // ERROR_NO_DATA: el cliente ya escribió y cerró antes de esta llamada; lo que escribió aún se puede leer.
            let connected = unsafe { ConnectNamedPipe(next.as_raw_handle(), null_mut()) } != 0
                || matches!(io::Error::last_os_error().raw_os_error(), Some(e) if e == ERROR_PIPE_CONNECTED as i32 || e == ERROR_NO_DATA as i32);
            // La instancia siguiente se crea antes de soltar esta: la tubería nunca se queda sin instancias, así que
            // otra Arusty no puede crearla de nuevo con `FILE_FLAG_FIRST_PIPE_INSTANCE`.
            let new = match create(&name, &sddl, access, false) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("aviso: la tubería de Arusty deja de escuchar: {e}");
                    return;
                }
            };
            let conn = std::mem::replace(&mut next, new);
            if connected {
                let on_conn = on_conn.clone();
                std::thread::spawn(move || on_conn(File::from(conn)));
            }
        }
    })?;
    Ok(())
}

/// Abre `name`, escribe `data` y cierra. Si nadie escucha, falla al momento (`open`).
pub fn send(name: &str, data: &[u8]) -> io::Result<()> {
    open(name, GENERIC_WRITE)?.write_all(data)
}

/// Escribe `line` en la tubería `name` y devuelve la línea de respuesta, con el salto de línea. Sin servidor falla con
/// `NotFound`; sin respuesta en `timeout`, con `TimedOut`. Comprueba el dueño de la tubería como `send`.
pub fn request(name: &str, line: &[u8], timeout: Duration) -> io::Result<Vec<u8>> {
    let conn = open(name, GENERIC_READ | GENERIC_WRITE)?;
    let line = line.to_vec();
    let (tx, rx) = mpsc::channel();
    // Un `File` de tubería no tiene `set_read_timeout`: la escritura y la lectura van en un hilo. Si se agota el tiempo,
    // el hilo sigue hasta que Arusty conteste o cierre la tubería (la conexión de `ctl.rs` siempre contesta en
    // `timeout_for`). `arusty ctl` sale justo después; `arusty mcp` sigue vivo y el hilo acaba cuando Arusty contesta.
    std::thread::spawn(move || {
        let mut out = vec![];
        let r = (&conn).write_all(&line).and_then(|_| BufReader::new(&conn).read_until(b'\n', &mut out)).map(|_| out);
        let _ = tx.send(r);
    });
    rx.recv_timeout(timeout).map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// Abre la tubería `name` con `access` y comprueba que es del usuario actual: otro usuario podría haber creado una con
/// el mismo nombre para leer lo que se le manda. Si todas las instancias están ocupadas, espera como mucho 50 ms.
fn open(name: &str, access: u32) -> io::Result<File> {
    let name = wide(name);
    // SAFETY: `name` acaba en 0. SECURITY_IDENTIFICATION impide que el servidor actúe en nombre de este proceso.
    let open = || unsafe {
        CreateFileW(
            name.as_ptr(),
            access | READ_CONTROL,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    };
    let mut h = open();
    // SAFETY: `name` acaba en 0.
    if h == INVALID_HANDLE_VALUE
        && io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
        && unsafe { WaitNamedPipeW(name.as_ptr(), 50) } != 0
    {
        h = open();
    }
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `h` es un handle válido recién abierto y pasa a ser solo de `OwnedHandle`.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    if owner_sid(&h)? != user_sid()? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(File::from(h))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Descriptor de seguridad escrito en SDDL.
pub(super) struct Descriptor(pub(super) PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(super) fn parse(sddl: &str) -> io::Result<Descriptor> {
        let sddl = wide(sddl);
        let mut sd = null_mut();
        // SAFETY: `sddl` acaba en 0; `sd` lo reserva Windows y se libera en `drop`.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Descriptor(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: lo reservó ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.0) };
    }
}

/// Una instancia de la tubería `name` (acabado en 0), de solo entrada o dúplex (`access`), con la seguridad `sddl`.
fn create(name: &[u16], sddl: &str, access: u32, first: bool) -> io::Result<OwnedHandle> {
    let sd = Descriptor::parse(sddl)?;
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: 0 };
    let mode = access | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    // SAFETY: `name` acaba en 0 y `sa` vive durante la llamada.
    let h = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            if access == PIPE_ACCESS_DUPLEX { BUFFER } else { 0 },
            BUFFER,
            0,
            &sa,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `h` es un handle válido recién creado.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}

/// SID del usuario de este proceso (el de su token), como `S-1-5-21-…`.
pub(super) fn user_sid() -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: el pseudo-handle del proceso actual no se cierra; `token` se cierra con su `OwnedHandle`.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `token` es un handle válido que solo es de este `OwnedHandle`.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // `TOKEN_USER` lleva un puntero dentro: el búfer va en `u64` para que quede alineado.
    let mut buf = vec![0u64; 64];
    let mut len = 0;
    // SAFETY: `buf` tiene los bytes que se dicen.
    if unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetTokenInformation dejó un TOKEN_USER al principio de `buf`, y su SID apunta dentro de `buf`.
    sid_string(unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid })
}

/// SID del dueño del objeto de `h`.
fn owner_sid(h: &OwnedHandle) -> io::Result<String> {
    let (mut owner, mut sd) = (null_mut(), null_mut());
    // SAFETY: `h` es válido y se abrió con READ_CONTROL; `owner` apunta dentro de `sd`, que se libera con LocalFree.
    let r = unsafe { GetSecurityInfo(h.as_raw_handle(), SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, &mut owner, null_mut(), null_mut(), null_mut(), &mut sd) };
    if r != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(r as i32));
    }
    let s = sid_string(owner);
    // SAFETY: `sd` lo reservó GetSecurityInfo.
    unsafe { LocalFree(sd) };
    s
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut p = null_mut();
    // SAFETY: `sid` es un SID válido; `p` lo reserva Windows, acaba en 0 y se libera con LocalFree.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut p) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        LocalFree(p.cast());
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_segunda_instancia_no_puede_escuchar() {
        let name = format!(r"\\.\pipe\arusty-prueba-{}", std::process::id());
        serve(&name, drop).unwrap();
        assert!(serve(&name, drop).is_err());
    }

    #[test]
    fn pregunta_y_respuesta_por_la_tuberia() {
        use std::io::{BufRead, BufReader};
        let name = format!(r"\\.\pipe\arusty-prueba-duplex-{}", std::process::id());
        let pids = Arc::new(std::sync::Mutex::new(vec![]));
        let seen = pids.clone();
        serve_duplex(&name, move |conn, pid| {
            seen.lock().unwrap().push(pid);
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            (&conn).write_all(line.to_uppercase().as_bytes()).unwrap();
        })
        .unwrap();
        assert!(serve_duplex(&name, |_, _| ()).is_err(), "la segunda instancia no puede escuchar");
        assert_eq!(request(&name, b"hola\n", Duration::from_secs(5)).unwrap(), b"HOLA\n");
        assert_eq!(*pids.lock().unwrap(), [std::process::id()]);
    }

    #[test]
    fn request_sin_servidor_da_not_found() {
        let name = format!(r"\\.\pipe\arusty-prueba-nadie-{}", std::process::id());
        assert_eq!(request(&name, b"x\n", Duration::from_secs(1)).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn request_sin_respuesta_da_timed_out() {
        let name = format!(r"\\.\pipe\arusty-prueba-mudo-{}", std::process::id());
        serve_duplex(&name, |_conn, _| std::thread::sleep(Duration::from_secs(3))).unwrap();
        let t = std::time::Instant::now();
        assert_eq!(request(&name, b"x\n", Duration::from_millis(200)).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}
