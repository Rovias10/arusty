//! El binario `arusty-movil` como lo lanza Arusty (`phone.rs`): en Linux, con un extremo de un `socketpair` en el
//! descriptor 3; en Windows, con dos tuberías copiadas dentro del proceso y sus números en la entrada estándar.
#![cfg(any(target_os = "linux", windows))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01";

#[cfg(unix)]
type Canal = std::os::unix::net::UnixStream;
/// Por dónde lee Arusty y por dónde escribe.
#[cfg(windows)]
type Canal = (std::io::PipeReader, std::io::PipeWriter);

#[cfg(unix)]
fn launch(cmd: &mut Command) -> (Child, Canal) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let (ours, theirs) = Canal::pair().unwrap();
    let fd = theirs.as_raw_fd();
    // SAFETY: entre `fork` y `exec` solo se llama a `dup2` y `fcntl`.
    unsafe {
        cmd.env("ARUSTY_MOVIL_FD", "3").pre_exec(move || {
            let r = if fd == 3 { libc::fcntl(fd, libc::F_SETFD, 0) } else { libc::dup2(fd, 3) };
            if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        });
    }
    (cmd.spawn().unwrap(), ours)
}

#[cfg(windows)]
fn launch(cmd: &mut Command) -> (Child, Canal) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SetKernelObjectSecurity};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let (read, their_write) = std::io::pipe().unwrap();
    let (their_read, write) = std::io::pipe().unwrap();
    let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
    // Como `plataforma::close_process`: solo SYSTEM puede abrirlo, ni siquiera él mismo por su PID.
    let sddl: Vec<u16> = "D:P(A;;0x1fffff;;;SY)\0".encode_utf16().collect();
    let mut sd = std::ptr::null_mut();
    // SAFETY: `sddl` acaba en 0 y `child` es un proceso abierto con todos los permisos; `sd` se deja sin liberar.
    unsafe {
        assert_ne!(ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()), 0);
        assert_ne!(SetKernelObjectSecurity(child.as_raw_handle(), DACL_SECURITY_INFORMATION, sd), 0);
    }
    let give = |h: HANDLE| {
        let mut there = std::ptr::null_mut();
        // SAFETY: los dos procesos y `h` están abiertos durante la llamada.
        assert_ne!(unsafe { DuplicateHandle(GetCurrentProcess(), h, child.as_raw_handle(), &mut there, 0, 0, DUPLICATE_SAME_ACCESS) }, 0);
        there as usize
    };
    let line = format!("{} {}\n", give(their_read.as_raw_handle()), give(their_write.as_raw_handle()));
    child.stdin.take().unwrap().write_all(line.as_bytes()).unwrap();
    (child, (read, write))
}

/// El puente en marcha, su canal y su dirección.
fn start() -> (Child, Canal, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arusty-movil"));
    let (mut child, mut ours) = launch(cmd.args(["--escuchar", "127.0.0.1:0"]).stdout(Stdio::null()).stderr(Stdio::piped()));
    #[cfg(unix)]
    let write = &mut ours;
    #[cfg(windows)]
    let write = &mut ours.1;
    write.write_all(format!("{TOKEN}\n").as_bytes()).unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    let addr = line.trim().strip_prefix("escucha en http://").unwrap_or_else(|| panic!("{line}")).to_string();
    std::thread::spawn(move || std::io::copy(&mut err, &mut std::io::sink()));
    (child, ours, addr)
}

/// Otro programa del mismo usuario no puede abrir su memoria ni sus descriptores (`PR_SET_DUMPABLE` a 0). En Windows lo
/// cierra Arusty: `plataforma::windows::tests`.
#[cfg(unix)]
#[test]
fn el_proceso_esta_cerrado_a_otros_programas() {
    let (mut child, _ours, _) = start();
    for f in ["environ", "mem", "maps", "fd"] {
        let p = format!("/proc/{}/{f}", child.id());
        let e = if f == "fd" { std::fs::read_dir(&p).err() } else { std::fs::File::open(&p).err() };
        assert_eq!(e.map(|e| e.kind()), Some(std::io::ErrorKind::PermissionDenied), "{p}");
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Con conexiones calladas y a medias, el puente sale en cuanto Arusty cierra su extremo.
#[test]
fn una_conexion_colgada_no_impide_parar() {
    let (mut child, ours, addr) = start();
    let mut hung: Vec<TcpStream> = (0..6).map(|_| TcpStream::connect(&addr).unwrap()).collect();
    for s in &mut hung[..3] {
        s.write_all(b"GET / HTTP/1.1\r\nHost: ").unwrap();
    }
    // Aun así atiende a otros.
    let mut s = TcpStream::connect(&addr).unwrap();
    s.write_all(format!("GET /app.css HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    let t = Instant::now();
    drop(ours);
    while child.try_wait().unwrap().is_none() {
        assert!(t.elapsed() < Duration::from_secs(2), "no salió");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// El camino entero con el proceso ya cerrado: acceso, avisos y una petición. En Windows, un proceso cerrado no puede
/// abrirse a sí mismo por su PID, y `TcpStream::try_clone` lo hace: sin esta prueba, los avisos salían vacíos.
#[test]
fn cerrado_a_otros_programas_sigue_mandando_avisos() {
    let (mut child, ours, addr) = start();
    #[cfg(unix)]
    let (read, mut write) = (ours.try_clone().unwrap(), ours);
    #[cfg(windows)]
    let (read, mut write) = ours;
    std::thread::spawn(move || {
        for line in BufReader::new(read).lines().map_while(Result::ok) {
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let datos = match req["op"].as_str() {
                Some("cambios") => serde_json::json!({"lista": 1, "sesiones": [{"id": "s1"}]}),
                _ => serde_json::json!({"aceptado": true}),
            };
            let _ = writeln!(write, "{}", serde_json::json!({"id": req["id"], "ok": true, "datos": datos}));
        }
    });
    let get = |path: &str, extra: &str| {
        let mut s = TcpStream::connect(&addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n{extra}\r\n").as_bytes()).unwrap();
        BufReader::new(s)
    };
    let whole = |path: &str| {
        let mut out = String::new();
        get(path, "").read_to_string(&mut out).unwrap();
        out
    };
    let header = |r: &str, name: &str| r.lines().find_map(|l| l.strip_prefix(name)).map(str::to_string);
    let wait = header(&whole(&format!("/?t={TOKEN}")), "Location: ").unwrap();
    let inside = (0..100)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            Some(whole(&wait)).filter(|r| r.starts_with("HTTP/1.1 303"))
        })
        .expect("no aceptó");
    let (cookie, key) = (header(&inside, "Set-Cookie: ").unwrap(), header(&inside, "Location: /#clave=").unwrap());
    let news = get("/api/vivo?lista=0", &format!("Cookie: {}\r\nX-Arusty-Clave: {key}\r\n", cookie.split(';').next().unwrap()));
    let first = news.lines().map_while(Result::ok).find(|l| l.starts_with("data: "));
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(first.as_deref(), Some(r#"data: {"lista":1,"sesiones":[{"id":"s1"}]}"#));
}

/// Sin el canal (lanzado a mano o por otro programa), sale con un error que dice quién lo arranca.
#[test]
fn sin_el_canal_de_arusty_no_arranca() {
    let out = Command::new(env!("CARGO_BIN_EXE_arusty-movil")).stdin(Stdio::null()).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(2) && err.contains("lo arranca Arusty"), "{err}");
}
