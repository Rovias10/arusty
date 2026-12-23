//! Puente del móvil: Arusty lanza `arusty-movil` (`crates/movil`) como hijo y le da un canal de ida y vuelta (`link`). El
//! canal es la credencial: lo que llega por él tiene autoridad de móvil (`ctl::serve_phone`). El token de la URL del móvil
//! vive solo en memoria: Arusty lo genera y lo manda como primera línea por el canal; nunca va en argumentos, entorno,
//! disco ni registros.
//!
//! - Linux: un extremo de un `socketpair` en el descriptor 3 (`ARUSTY_MOVIL_FD=3`). Un agente no puede alcanzarlo: no es hijo
//!   del puente y `ptrace_scope` = 1 le impide leer sus descriptores.
//! - Windows: dos tuberías anónimas. Arusty copia un extremo de cada una dentro del puente (`plataforma::give`) y le dice sus
//!   números por la entrada estándar. Los dos procesos quedan cerrados a los demás programas (`plataforma::close_process`).

use crate::ctl::{CtlCall, PHONE, Peer};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;

/// Nombre del binario del puente.
pub const PROGRAM: &str = if cfg!(windows) { "arusty-movil.exe" } else { "arusty-movil" };
/// Lo que instala `PROGRAM` junto a Arusty.
const INSTALLER: &str = if cfg!(windows) { "instalar.cmd" } else { "scripts/instalar.sh" };

/// 32 bytes del generador del sistema en hexadecimal.
pub fn new_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    crate::plataforma::random(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// URL de acceso que se abre una vez en el móvil. `base`: `http://ip:puerto` o la dirección de `tailscale serve`.
pub fn url(base: &str, token: &str) -> String {
    format!("{base}/?t={token}")
}

/// Lo que `ARUSTY_MOVIL=1` escribe en stderr. La URL lleva el token: solo sale si stderr es una terminal
/// (`terminal`), no si va a un fichero o a un registro que otro programa pueda leer.
pub fn stderr_line(url: &str, terminal: bool) -> String {
    if terminal { format!("movil: {url}") } else { "movil: stderr no es una terminal; la URL está en la tarjeta del puente".into() }
}

/// `arusty-movil` junto al ejecutable de Arusty (`exe_dir`). No se busca en el `PATH`: ahí podría haber puesto otro
/// cualquier programa con el mismo usuario. Si no está, el error dice dónde tiene que estar.
pub fn program(exe_dir: Option<&Path>) -> Result<PathBuf, String> {
    let Some(path) = exe_dir.map(|d| d.join(PROGRAM)) else { return Err(format!("No sé dónde está Arusty para buscar {PROGRAM} junto a él.")) };
    if path.is_file() {
        return Ok(path);
    }
    Err(format!("Falta {}: tiene que estar junto a Arusty (lo instala {INSTALLER}).", path.display()))
}

/// Lo que la tarjeta añade en Windows si el puente escucha en `listen` y no solo en este PC (`127.0.0.1`): el cortafuegos
/// pregunta la primera vez, y Arusty no lo toca.
pub fn firewall_note(listen: &str, windows: bool) -> &'static str {
    let local = listen.parse::<std::net::SocketAddr>().is_ok_and(|a| a.ip().is_loopback());
    if windows && !local { "\nSi Windows pregunta por arusty-movil.exe, permite el acceso: si no, el móvil no puede conectar." } else { "" }
}

/// El canal con el puente en Linux.
#[cfg(unix)]
mod link {
    use std::io::Result;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    /// Número del descriptor en el hijo.
    pub const FD: i32 = 3;

    /// Extremo de Arusty del descriptor: cerrarlo da EOF al puente, que sale.
    pub struct Link(UnixStream);

    impl Link {
        pub fn close(&self) {
            let _ = self.0.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Lanza `cmd` con el canal: el proceso, por dónde se lee y se escribe, y lo que lo cierra.
    pub fn launch(cmd: &mut Command) -> Result<(Child, UnixStream, UnixStream, Link)> {
        // Los dos extremos llevan `FD_CLOEXEC`: ningún otro hijo de Arusty (paneles, agentes) los hereda.
        let (ours, theirs) = UnixStream::pair()?;
        let fd = theirs.as_raw_fd();
        // SAFETY: entre `fork` y `exec` solo se llama a `dup2` y `fcntl`, que son seguras tras `fork`.
        unsafe {
            cmd.env("ARUSTY_MOVIL_FD", FD.to_string()).pre_exec(move || {
                // `dup2` deja el descriptor nuevo sin `FD_CLOEXEC`; si ya es el 3, hay que quitárselo a mano.
                let r = if fd == FD { libc::fcntl(fd, libc::F_SETFD, 0) } else { libc::dup2(fd, FD) };
                if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
            });
        }
        let (read, link) = (ours.try_clone()?, Link(ours.try_clone()?));
        Ok((cmd.spawn()?, read, ours, link))
    }
}

/// El canal con el puente en Windows.
#[cfg(windows)]
mod link {
    use crate::plataforma::{Job, close_process, give, job_for, resume, self_closed, spawn_suspended};
    use std::io::{PipeReader, PipeWriter, Result, Write, pipe};
    use std::os::windows::io::AsHandle;
    use std::process::{Child, Command, Stdio};

    /// El Job Object del puente: si Arusty muere sin pararlo, Windows lo mata.
    pub struct Link(#[allow(dead_code)] Option<Job>);

    impl Link {
        /// Nada: `Bridge::stop` mata el proceso, y con él se cierran sus extremos.
        pub fn close(&self) {}
    }

    /// Lanza `cmd` sin ventana y le da el canal: el proceso, por dónde se lee y se escribe, y su Job Object. No ejecuta nada
    /// hasta que está en su Job Object y cerrado a los demás programas; el canal y el token van después. Son dos
    /// tuberías porque en una sola de ida y vuelta Windows no deja escribir mientras otro hilo espera leyendo.
    ///
    /// Los extremos no se heredan: con un handle heredable, aunque `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` lo limite en el
    /// puente, otro programa que Arusty lanzara a la vez desde otro hilo también se lo llevaría. Se copian dentro del puente
    /// ya cerrado a los demás; por la entrada estándar solo van sus números, que fuera de él no valen nada.
    pub fn launch(cmd: &mut Command) -> Result<(Child, PipeReader, PipeWriter, Link)> {
        // El otro extremo del canal y el token están en Arusty: `main` ya lo cerró a los demás programas.
        self_closed()?;
        let (read, their_write) = pipe()?;
        let (their_read, write) = pipe()?;
        let mut child = spawn_suspended(cmd.stdin(Stdio::piped()))?;
        let job = job_for(&child);
        let given = (|| {
            close_process(child.as_handle())?;
            let (r, w) = (give(&child, their_read.as_handle())?, give(&child, their_write.as_handle())?);
            let mut stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("sin stdin"))?;
            stdin.write_all(format!("{r} {w}\n").as_bytes())?;
            resume(&child)
        })();
        if let Err(e) = given {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok((child, read, write, Link(job)))
    }
}

/// El puente en marcha. Al soltarlo se para (`stop`).
pub struct Bridge {
    child: Child,
    link: link::Link,
    base: String,
    token: String,
    pub url: String,
}

impl Bridge {
    /// Lanza `program --escuchar <listen>` con el canal, le manda el token y atiende sus peticiones con `send`.
    /// `ended` se llama con la última línea de su stderr cuando el puente sale (también si lo para Arusty).
    pub fn start(program: &Path, listen: &str, board: Arc<crate::phone_feed::Board>, send: impl Fn(CtlCall) + Send + Sync + 'static, ended: impl FnOnce(Option<String>) + Send + 'static) -> std::io::Result<Bridge> {
        let token = new_token()?;
        let mut cmd = Command::new(program);
        cmd.args(["--escuchar", listen]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let (mut child, read, mut write, link) = link::launch(&mut cmd)?;
        let started = (|| {
            write.write_all(format!("{token}\n").as_bytes())?;
            let peer = Peer { pid: child.id(), chain: vec![child.id()], agent: None, comm: PHONE.into() };
            crate::ctl::serve_phone(read, write, peer, board, send)?;
            let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("sin stderr"))?;
            std::thread::Builder::new().name("arusty-movil-stderr".into()).spawn(move || {
                // Lo que escribe el puente sale en el stderr de Arusty; la última línea explica por qué salió.
                let mut last = None;
                for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                    // Sus errores ya empiezan por «arusty-movil: »: no se repite.
                    let line = line.strip_prefix("arusty-movil: ").unwrap_or(&line);
                    eprintln!("{PROGRAM}: {line}");
                    if !line.trim().is_empty() {
                        last = Some(line.to_string());
                    }
                }
                ended(last);
            })?;
            Ok::<(), std::io::Error>(())
        })();
        if let Err(e) = started {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        let base = format!("http://{listen}");
        Ok(Bridge { child, link, url: url(&base, &token), base, token })
    }

    /// Otro token para la URL: el anterior ya se usó y su sesión acabó. Lo devuelve para contestar al puente (`fin_movil`).
    pub fn renew(&mut self) -> std::io::Result<String> {
        self.token = new_token()?;
        self.url = url(&self.base, &self.token);
        Ok(self.token.clone())
    }

    /// Desde ahora la URL lleva la dirección `base` (HTTPS): el puente atiende las dos.
    pub fn set_address(&mut self, base: String) {
        self.url = url(&base, &self.token);
        self.base = base;
    }

    /// Cómo salió, si ya salió. Lo llama `App` cuando `ended` avisa: el hijo ya cerró su stderr.
    pub fn wait(&mut self) -> Option<ExitStatus> {
        self.child.wait().ok()
    }

    /// Cierra el canal (el puente sale al leer EOF) y, por si acaso, lo mata.
    pub fn stop(&mut self) {
        self.link.close();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn token_de_64_hex_y_distinto_cada_vez() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert_eq!(url("http://127.0.0.1:8765", "ab"), "http://127.0.0.1:8765/?t=ab");
    }

    #[test]
    fn la_url_con_token_solo_sale_en_una_terminal() {
        let u = url("http://127.0.0.1:8765", "ab");
        assert_eq!(stderr_line(&u, true), format!("movil: {u}"));
        let redirigido = stderr_line(&u, false);
        assert!(!redirigido.contains("ab") && redirigido.contains("tarjeta"), "{redirigido}");
    }

    #[test]
    fn busca_el_puente_junto_al_ejecutable() {
        let dir = std::env::temp_dir().join(format!("arusty-phone-prog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PROGRAM), "").unwrap();
        assert_eq!(program(Some(&dir)), Ok(dir.join(PROGRAM)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Un `arusty-movil` en el `PATH` lo pondría ahí cualquiera con el mismo usuario: solo vale el de junto a Arusty.
    #[test]
    fn sin_el_puente_junto_al_ejecutable_dice_donde_tiene_que_estar() {
        let dir = std::env::temp_dir().join(format!("arusty-phone-sin-prog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let e = program(Some(&dir)).unwrap_err();
        assert!(e.contains(&dir.join(PROGRAM).display().to_string()) && !e.contains("PATH"), "{e}");
        assert!(program(None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn el_aviso_del_cortafuegos_solo_sale_en_windows_y_fuera_del_pc() {
        assert!(firewall_note("100.64.0.7:8765", true).contains("permite el acceso"));
        for (listen, windows) in [("127.0.0.1:8765", true), ("[::1]:8765", true), ("100.64.0.7:8765", false)] {
            assert_eq!(firewall_note(listen, windows), "", "{listen}");
        }
    }

    /// Un puente falso (`sh`) que apunta sus argumentos, su entorno y la primera línea del descriptor 3, contesta una
    /// petición y espera a que Arusty cierre. El token solo llega por el descriptor.
    #[cfg(unix)]
    #[test]
    fn el_token_solo_va_por_el_descriptor() {
        let dir = std::env::temp_dir().join(format!("arusty-phone-hijo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.display();
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$0\" \"$@\" > {d}/args\nenv > {d}/env\nread -r t <&3\necho \"$t\" > {d}/fd3\n\
             echo '{{\"v\":1,\"op\":\"sesiones\",\"args\":{{}}}}' >&3\nread -r r <&3\necho \"$r\" > {d}/respuesta\n\
             echo 'última línea' >&2\ncat <&3 > /dev/null\n"
        );
        let prog = dir.join("puente");
        std::fs::write(&prog, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (calls, ends) = (mpsc::channel(), mpsc::channel());
        let tx = std::sync::Mutex::new(calls.0);
        let send = move |c: CtlCall| {
            let _ = c.reply.send(crate::ctl::Reply::good(serde_json::json!([])));
            let _ = tx.lock().unwrap().send((c.op, c.phone, c.peer.pid));
        };
        let end_tx = ends.0;
        let mut bridge = Bridge::start(&prog, "127.0.0.1:9", Arc::default(), send, move |last| {
            let _ = end_tx.send(last);
        })
        .unwrap();
        let (op, phone, pid) = calls.1.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((op, phone, pid), (crate::ctl::Op::Sessions { project: None, open_only: false }, true, bridge.child.id()));
        let token = bridge.url.rsplit("?t=").next().unwrap().to_string();
        assert_eq!(token.len(), 64);
        // Lo que escribe tras recibir la respuesta: espera a que llegue.
        let respuesta = dir.join("respuesta");
        for _ in 0..50 {
            if std::fs::read_to_string(&respuesta).is_ok_and(|r| r.ends_with('\n')) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(std::fs::read_to_string(&respuesta).unwrap().trim(), r#"{"ok":true,"datos":[]}"#);
        assert_eq!(std::fs::read_to_string(dir.join("fd3")).unwrap().trim(), token);
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert_eq!(args.lines().skip(1).collect::<Vec<_>>(), ["--escuchar", "127.0.0.1:9"]);
        let env = std::fs::read_to_string(dir.join("env")).unwrap();
        assert!(env.lines().any(|l| l == "ARUSTY_MOVIL_FD=3"));
        assert!(!args.contains(&token) && !env.contains(&token), "el token no va en argumentos ni en el entorno");
        let otro = bridge.renew().unwrap();
        assert!(otro != token && bridge.url == url("http://127.0.0.1:9", &otro), "tras una sesión, la URL cambia");
        bridge.set_address("https://pc.ts.net".into());
        assert_eq!(bridge.url, format!("https://pc.ts.net/?t={otro}"));

        bridge.stop();
        assert_eq!(ends.1.recv_timeout(Duration::from_secs(5)).unwrap().as_deref(), Some("última línea"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// El hijo de `el_canal_de_windows_solo_llega_al_puente`: este mismo binario de pruebas. Lee los dos números como
    /// `arusty-movil`, contesta el token por el canal con lo que ve y espera a que Arusty cierre.
    #[cfg(windows)]
    #[test]
    fn hijo_del_canal() {
        use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
        if std::env::var_os("ARUSTY_PRUEBA_CANAL").is_none() {
            return;
        }
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        let n: Vec<usize> = line.split_whitespace().map(|n| n.parse().unwrap()).collect();
        let inherit = n.iter().any(|h| {
            let mut flags = 0;
            // SAFETY: `flags` vive durante la llamada.
            unsafe { GetHandleInformation(*h as RawHandle, &mut flags) == 0 || flags & HANDLE_FLAG_INHERIT != 0 }
        });
        // SAFETY: son los dos handles que `link::launch` copió en este proceso.
        let (read, write) = unsafe { (OwnedHandle::from_raw_handle(n[0] as RawHandle), OwnedHandle::from_raw_handle(n[1] as RawHandle)) };
        let (mut read, mut write) = (std::io::BufReader::new(std::io::PipeReader::from(read)), std::io::PipeWriter::from(write));
        let mut token = String::new();
        read.read_line(&mut token).unwrap();
        let secret = token.trim();
        let seen = std::env::args().any(|a| a.contains(secret)) || std::env::vars().any(|(_, v)| v.contains(secret)) || line.contains(secret);
        writeln!(write, "{secret} heredable={inherit} a_la_vista={seen}").unwrap();
        // Lee sin fin: sale cuando Arusty cierra su extremo.
        assert_eq!(read.read_line(&mut token).unwrap(), 0);
    }

    /// El canal llega al hijo, va en los dos sentidos a la vez, no es heredable y el token no va por otro sitio. Al
    /// cerrar Arusty su extremo, el hijo lee EOF y sale solo.
    #[cfg(windows)]
    #[test]
    fn el_canal_de_windows_solo_llega_al_puente() {
        crate::plataforma::close_self();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "phone::tests::hijo_del_canal"]).env("ARUSTY_PRUEBA_CANAL", "1").stdout(Stdio::null()).stderr(Stdio::null());
        let (mut child, read, mut write, _link) = link::launch(&mut cmd).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut l = String::new();
            let _ = std::io::BufReader::new(read).read_line(&mut l);
            let _ = tx.send(l);
        });
        // El hilo ya espera leyendo: en una sola tubería de ida y vuelta, esta escritura no pasaría.
        std::thread::sleep(Duration::from_millis(100));
        let token = new_token().unwrap();
        writeln!(write, "{token}").unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap().trim(), format!("{token} heredable=false a_la_vista=false"));
        drop(write);
        let status = (0..200).find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            child.try_wait().unwrap()
        });
        let _ = child.kill();
        assert!(status.expect("no salió al cerrar el canal").success());
    }
}
