//! Lo único del puente que depende del sistema: el canal que hereda de Arusty, cerrar el proceso a los demás programas del
//! usuario, los bytes aleatorios y dónde está Tailscale. Portarlo a otro sistema es escribir aquí las mismas cinco funciones
//! (`channel`, `harden`, `bind`, `random` y `tailscale`).

use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

/// Los dos sentidos del canal con Arusty.
pub type Channel = (Box<dyn Read + Send>, Box<dyn Write + Send>);

/// Por qué se niega a arrancar sin el canal de Arusty.
pub const NOT_FROM_ARUSTY: &str = "lo arranca Arusty (paleta → Puente del móvil)";

#[cfg(unix)]
pub use unix::{bind, channel, harden};
#[cfg(unix)]
use unix::{random, tailscale};
#[cfg(windows)]
pub use windows::{bind, channel, harden};
#[cfg(windows)]
use windows::{random, tailscale};

/// 32 bytes del generador del sistema en hexadecimal.
pub fn secret() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    random(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Lo que escribe `tailscale serve status --json`, que solo lee.
pub fn tailscale_serve() -> Option<String> {
    let mut child = tailscale()?.args(["serve", "status", "--json"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = tx.send(out.take(1 << 20).read_to_string(&mut text).ok().map(|_| text));
    });
    // Sin el servicio de Tailscale puede no contestar.
    let text = rx.recv_timeout(std::time::Duration::from_secs(5)).ok().flatten();
    let _ = child.kill();
    let _ = child.wait();
    text
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::ffi::OsString;
    use std::os::fd::{AsRawFd, FromRawFd, RawFd};
    use std::os::unix::net::UnixStream;

    /// El extremo del `socketpair` que Arusty deja en el descriptor `ARUSTY_MOVIL_FD` (`phone.rs`). Se le pone
    /// `FD_CLOEXEC`: es la credencial del puente y no puede heredarla un programa que este lance.
    pub fn channel() -> Result<Channel, String> {
        let fd = descriptor(std::env::var_os("ARUSTY_MOVIL_FD"))?;
        // SAFETY: Arusty deja abierto ese descriptor solo para este proceso; nada más lo usa aquí.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        if stream.local_addr().is_err() {
            return Err(format!("ARUSTY_MOVIL_FD={fd} no es un socket: {NOT_FROM_ARUSTY}"));
        }
        close_on_exec(&stream).map_err(|e| format!("no se pudo proteger el descriptor {fd}: {e}"))?;
        let read = stream.try_clone().map_err(|e| e.to_string())?;
        Ok((Box::new(read), Box::new(stream)))
    }

    /// El descriptor que da `ARUSTY_MOVIL_FD`. Sin la variable, o con 0, 1, 2 o algo que no es un número, no lo
    /// arrancó Arusty.
    fn descriptor(var: Option<OsString>) -> Result<RawFd, String> {
        let Some(v) = var else { return Err(format!("falta ARUSTY_MOVIL_FD: {NOT_FROM_ARUSTY}")) };
        match v.to_str().and_then(|s| s.parse::<RawFd>().ok()) {
            Some(fd) if fd > 2 => Ok(fd),
            _ => Err(format!("ARUSTY_MOVIL_FD={} no es un descriptor válido: {NOT_FROM_ARUSTY}", v.to_string_lossy())),
        }
    }

    fn close_on_exec(s: &UnixStream) -> io::Result<()> {
        // SAFETY: `F_SETFD` sobre un descriptor abierto que es de `s`.
        if unsafe { libc::fcntl(s.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Cierra el proceso a los demás programas del usuario: con `PR_SET_DUMPABLE` a 0, ni `ptrace`, ni `/proc/<pid>/mem`,
    /// ni `pidfd_getfd` llegan al canal o a los secretos, tampoco donde `ptrace_scope` vale 0; y no deja volcados.
    pub fn harden() -> io::Result<()> {
        // SAFETY: `prctl` con esta opción solo cambia un atributo de este proceso.
        #[cfg(target_os = "linux")]
        if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Escucha en `addr`. En Linux nadie más puede escuchar en un puerto ocupado sin `SO_REUSEPORT` en los dos.
    pub fn bind(addr: std::net::SocketAddr) -> io::Result<std::net::TcpListener> {
        std::net::TcpListener::bind(addr)
    }

    /// Llena `buf` con bytes del generador del sistema.
    pub fn random(buf: &mut [u8]) -> io::Result<()> {
        std::fs::File::open("/dev/urandom")?.read_exact(buf)
    }

    /// El programa de Tailscale. Se busca en rutas del sistema y no en el `PATH`: uno puesto por otro programa del usuario
    /// podría dar una dirección falsa para la URL de acceso.
    pub fn tailscale() -> Option<Command> {
        ["/usr/bin/tailscale", "/usr/local/bin/tailscale"].into_iter().find(|p| std::path::Path::new(p).is_file()).map(Command::new)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sin_arusty_movil_fd_se_niega() {
            assert_eq!(descriptor(None).unwrap_err(), "falta ARUSTY_MOVIL_FD: lo arranca Arusty (paleta → Puente del móvil)");
            for v in ["", "tres", "-1", "0", "1", "2"] {
                assert!(descriptor(Some(v.into())).unwrap_err().contains(NOT_FROM_ARUSTY), "{v}");
            }
            assert_eq!(descriptor(Some("3".into())), Ok(3));
        }

        /// Un programa lanzado por el puente no hereda el canal con Arusty.
        #[test]
        fn el_canal_no_lo_hereda_un_hijo() {
            let (a, _b) = UnixStream::pair().unwrap();
            let flags = |s: &UnixStream| unsafe { libc::fcntl(s.as_raw_fd(), libc::F_GETFD) };
            unsafe { libc::fcntl(a.as_raw_fd(), libc::F_SETFD, 0) };
            assert_eq!(flags(&a), 0, "así llega de Arusty");
            close_on_exec(&a).unwrap();
            assert_eq!(flags(&a), libc::FD_CLOEXEC);
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::io::{BufRead, IsTerminal, PipeReader, PipeWriter};
    use std::os::windows::ffi::OsStringExt;
    use std::net::{SocketAddr, TcpListener};
    use std::os::windows::io::{AsRawSocket, FromRawHandle, FromRawSocket, OwnedHandle, RawHandle, RawSocket};
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, INVALID_SOCKET, IPPROTO_TCP, SO_EXCLUSIVEADDRUSE, SOCK_STREAM, SOCKADDR_IN, SOCKADDR_IN6, SOCKET, SOL_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT,
        WSA_FLAG_OVERLAPPED, WSASocketW, bind as winsock_bind, listen, setsockopt,
    };
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};

    /// Las dos tuberías que Arusty copió dentro de este proceso (`phone.rs`): por la entrada estándar llegan sus números,
    /// `<leer> <escribir>`. Las copias no son heredables: no se las lleva un programa que este lance.
    pub fn channel() -> Result<Channel, String> {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Err(format!("falta el canal: {NOT_FROM_ARUSTY}"));
        }
        let mut line = String::new();
        stdin.lock().take(64).read_line(&mut line).map_err(|e| e.to_string())?;
        let [read, write] = handles(&line)?;
        // SAFETY: Arusty puso esos dos handles en este proceso solo para esto; nada más los usa.
        let (read, write) = unsafe { (pipe_end(read)?, pipe_end(write)?) };
        Ok((Box::new(PipeReader::from(read)), Box::new(PipeWriter::from(write))))
    }

    /// Los dos números de la línea que manda Arusty.
    fn handles(line: &str) -> Result<[usize; 2], String> {
        let mut n = line.split_whitespace().map(|n| n.parse::<usize>().ok().filter(|n| *n != 0));
        match (n.next(), n.next(), n.next()) {
            (Some(Some(r)), Some(Some(w)), None) if r != w => Ok([r, w]),
            _ => Err(format!("falta el canal: {NOT_FROM_ARUSTY}")),
        }
    }

    /// # Safety
    /// `n` no puede ser de otro dueño en este proceso.
    unsafe fn pipe_end(n: usize) -> Result<OwnedHandle, String> {
        let h = n as RawHandle;
        // SAFETY: con un número que no es un handle abierto, `GetFileType` falla sin más.
        if unsafe { GetFileType(h) } != FILE_TYPE_PIPE {
            return Err(format!("{n} no es una tubería: {NOT_FROM_ARUSTY}"));
        }
        // SAFETY: es una tubería abierta y, por el contrato de esta función, sin otro dueño.
        Ok(unsafe { OwnedHandle::from_raw_handle(h) })
    }

    /// Nada: Arusty cierra este proceso a los demás programas (`plataforma::close_process`) antes de darle el canal, y
    /// el canal ya llega sin ser heredable.
    pub fn harden() -> io::Result<()> {
        Ok(())
    }

    /// Escucha en `addr` con `SO_EXCLUSIVEADDRUSE`, que va antes de `bind`: sin ella, otro programa del usuario podría
    /// escuchar en el mismo puerto con `SO_REUSEADDR` y recibir las conexiones del móvil, con su cookie y su clave.
    pub fn bind(addr: SocketAddr) -> io::Result<TcpListener> {
        // La biblioteca estándar arranca Winsock al crear su primer socket.
        drop(std::net::UdpSocket::bind("127.0.0.1:0")?);
        let family = if addr.is_ipv4() { AF_INET } else { AF_INET6 };
        // SAFETY: sin punteros; el socket pasa a ser solo de `TcpListener`, que lo cierra si algo falla.
        let listener = unsafe {
            let s = WSASocketW(family.into(), SOCK_STREAM, IPPROTO_TCP, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
            if s == INVALID_SOCKET {
                return Err(io::Error::last_os_error());
            }
            TcpListener::from_raw_socket(s as RawSocket)
        };
        let s = listener.as_raw_socket() as SOCKET;
        let ok = |r: i32| if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
        let on = 1i32;
        // SAFETY: `on` y la dirección viven durante cada llamada y su tamaño es el que se dice.
        unsafe {
            ok(setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (&raw const on).cast(), size_of::<i32>() as i32))?;
            ok(match addr {
                SocketAddr::V4(a) => {
                    let mut sa: SOCKADDR_IN = std::mem::zeroed();
                    sa.sin_family = AF_INET;
                    sa.sin_port = a.port().to_be();
                    sa.sin_addr.S_un.S_addr = u32::from_ne_bytes(a.ip().octets());
                    winsock_bind(s, (&raw const sa).cast(), size_of::<SOCKADDR_IN>() as i32)
                }
                SocketAddr::V6(a) => {
                    let mut sa: SOCKADDR_IN6 = std::mem::zeroed();
                    sa.sin6_family = AF_INET6;
                    sa.sin6_port = a.port().to_be();
                    sa.sin6_addr.u.Byte = a.ip().octets();
                    sa.Anonymous.sin6_scope_id = a.scope_id();
                    winsock_bind(s, (&raw const sa).cast(), size_of::<SOCKADDR_IN6>() as i32)
                }
            })?;
            ok(listen(s, 128))?;
        }
        Ok(listener)
    }

    /// Llena `buf` con bytes del generador del sistema.
    pub fn random(buf: &mut [u8]) -> io::Result<()> {
        // SAFETY: `buf` tiene los bytes que se dicen; sin algoritmo, la bandera elige el generador del sistema.
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status < 0 { Err(io::Error::other(format!("BCryptGenRandom: {status:#x}"))) } else { Ok(()) }
    }

    /// `Tailscale\tailscale.exe` de «Archivos de programa», sin ventana de consola. La carpeta la da Windows, no la variable
    /// `ProgramFiles` ni el `PATH`, que otro programa del usuario puede cambiar; escribir en ella pide ser administrador.
    pub fn tailscale() -> Option<Command> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let program = program_files()?.join(r"Tailscale\tailscale.exe");
        program.is_file().then(|| {
            let mut c = Command::new(program);
            c.creation_flags(CREATE_NO_WINDOW);
            c
        })
    }

    fn program_files() -> Option<std::path::PathBuf> {
        let mut p = std::ptr::null_mut();
        // SAFETY: si sale bien, `p` es una cadena acabada en 0 que reserva Windows; se libera siempre con CoTaskMemFree.
        unsafe {
            let ok = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut p) >= 0 && !p.is_null();
            let path = ok.then(|| {
                let len = (0..).take_while(|&i| *p.add(i) != 0).count();
                std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len)).into()
            });
            CoTaskMemFree(p.cast());
            path
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sin_los_dos_numeros_de_arusty_se_niega() {
            for l in ["", "\n", "12\n", "0 8\n", "8 8\n", "a b\n", "-1 4\n", "4 8 12\n"] {
                assert!(handles(l).unwrap_err().contains(NOT_FROM_ARUSTY), "{l:?}");
            }
            assert_eq!(handles("264 268\n"), Ok([264, 268]));
        }

        #[test]
        fn un_numero_que_no_es_una_tuberia_se_rechaza() {
            use std::os::windows::io::AsRawHandle;
            let exe = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
            // SAFETY: se rechaza antes de quedarse con el handle.
            for n in [exe.as_raw_handle() as usize, 0xffff0] {
                assert!(unsafe { pipe_end(n) }.is_err(), "{n}");
            }
        }

        /// Otro programa no puede escuchar en el puerto del puente, tampoco con `SO_REUSEADDR`; el móvil sí conecta.
        #[test]
        fn el_puerto_es_solo_del_puente() {
            use windows_sys::Win32::Networking::WinSock::{SO_REUSEADDR, getsockopt};
            for any in ["127.0.0.1:0", "[::1]:0"] {
                let ours = bind(any.parse().unwrap()).unwrap();
                let addr = ours.local_addr().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0, "{addr}");
                assert!(bind(addr).is_err() && TcpListener::bind(addr).is_err(), "{addr}");
                let SocketAddr::V4(v4) = addr else {
                    std::net::TcpStream::connect(addr).unwrap();
                    continue;
                };
                // SAFETY: como en `bind`.
                let r = unsafe {
                    let s = WSASocketW(AF_INET.into(), SOCK_STREAM, IPPROTO_TCP, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED);
                    let _own = TcpListener::from_raw_socket(s as RawSocket);
                    let on = 1i32;
                    assert_eq!(setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (&raw const on).cast(), 4), 0);
                    let mut sa: SOCKADDR_IN = std::mem::zeroed();
                    sa.sin_family = AF_INET;
                    sa.sin_port = v4.port().to_be();
                    sa.sin_addr.S_un.S_addr = u32::from_ne_bytes(v4.ip().octets());
                    winsock_bind(s, (&raw const sa).cast(), size_of::<SOCKADDR_IN>() as i32)
                };
                assert_ne!(r, 0, "con SO_REUSEADDR tampoco");
                // Wine usa los sockets de Linux, que ya se niegan sin la opción: se mira también que esté puesta.
                let (mut on, mut len) = (0i32, 4i32);
                // SAFETY: `on` y `len` viven durante la llamada.
                assert_eq!(unsafe { getsockopt(ours.as_raw_socket() as SOCKET, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (&raw mut on).cast(), &mut len) }, 0);
                assert_ne!(on, 0, "SO_EXCLUSIVEADDRUSE");
                std::net::TcpStream::connect(addr).unwrap();
                ours.accept().unwrap();
            }
        }

        /// En Wine y en Windows existe; que esté `tailscale.exe` depende del equipo.
        #[test]
        fn archivos_de_programa_existe() {
            assert!(program_files().unwrap().is_dir());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_secreto_es_de_64_hex_y_distinto_cada_vez() {
        let (a, b) = (secret().unwrap(), secret().unwrap());
        assert!(crate::puente::is_token(&a) && crate::puente::is_token(&b) && a != b);
    }
}
