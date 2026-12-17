//! Puente del móvil (solo Linux): Arusty lanza `arusty-movil` (`crates/movil`) como hijo y le pasa un extremo de un
//! `socketpair` como descriptor 3 (`ARUSTY_MOVIL_FD=3`). Ese descriptor es la credencial: lo que llega por él tiene
//! autoridad de móvil (`ctl::serve_phone`), y un agente no puede alcanzarlo (no es hijo del puente y `ptrace_scope` = 1
//! le impide leer sus descriptores). El token de la URL del móvil vive solo en memoria: Arusty lo genera y lo manda como
//! primera línea por el descriptor; nunca va en argumentos, entorno, disco ni registros.

use crate::ctl::{CtlCall, PHONE, Peer};
use std::io::{BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

/// Número del descriptor en el hijo.
pub const FD: i32 = 3;
/// Nombre del binario del puente.
pub const PROGRAM: &str = "arusty-movil";

/// 32 bytes de `/dev/urandom` en hexadecimal.
pub fn new_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// URL de acceso que se abre una vez en el móvil.
pub fn url(listen: &str, token: &str) -> String {
    format!("http://{listen}/?t={token}")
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
    Err(format!("Falta {}: tiene que estar junto a Arusty (lo instala scripts/instalar.sh).", path.display()))
}

/// El puente en marcha. Al soltarlo se para (`stop`).
pub struct Bridge {
    child: Child,
    /// Extremo de Arusty del descriptor: cerrarlo da EOF al puente, que sale.
    link: UnixStream,
    pub url: String,
}

impl Bridge {
    /// Lanza `program --escuchar <listen>` con el descriptor 3, le manda el token y atiende sus peticiones con `send`.
    /// `ended` se llama con la última línea de su stderr cuando el puente sale (también si lo para Arusty).
    pub fn start(program: &Path, listen: &str, send: impl Fn(CtlCall) + Send + 'static, ended: impl FnOnce(Option<String>) + Send + 'static) -> std::io::Result<Bridge> {
        let token = new_token()?;
        // Los dos extremos llevan `FD_CLOEXEC`: ningún otro hijo de Arusty (paneles, agentes) los hereda.
        let (mut ours, theirs) = UnixStream::pair()?;
        let fd = theirs.as_raw_fd();
        let mut cmd = Command::new(program);
        cmd.args(["--escuchar", listen]).env("ARUSTY_MOVIL_FD", FD.to_string()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        // SAFETY: entre `fork` y `exec` solo se llama a `dup2` y `fcntl`, que son seguras tras `fork`.
        unsafe {
            cmd.pre_exec(move || {
                // `dup2` deja el descriptor nuevo sin `FD_CLOEXEC`; si ya es el 3, hay que quitárselo a mano.
                let r = if fd == FD { libc::fcntl(fd, libc::F_SETFD, 0) } else { libc::dup2(fd, FD) };
                if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
            });
        }
        let mut child = cmd.spawn()?;
        drop(theirs);
        let link = ours.try_clone()?;
        let started = (|| {
            ours.write_all(format!("{token}\n").as_bytes())?;
            let peer = Peer { pid: child.id(), chain: vec![child.id()], agent: None, comm: PHONE.into() };
            crate::ctl::serve_phone(ours, peer, send)?;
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
        Ok(Bridge { child, link, url: url(listen, &token) })
    }

    /// Cómo salió, si ya salió. Lo llama `App` cuando `ended` avisa: el hijo ya cerró su stderr.
    pub fn wait(&mut self) -> Option<ExitStatus> {
        self.child.wait().ok()
    }

    /// Cierra el descriptor (el puente sale al leer EOF) y, por si acaso, lo mata.
    pub fn stop(&mut self) {
        let _ = self.link.shutdown(std::net::Shutdown::Both);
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
        assert_eq!(url("127.0.0.1:8765", "ab"), "http://127.0.0.1:8765/?t=ab");
    }

    #[test]
    fn la_url_con_token_solo_sale_en_una_terminal() {
        let u = url("127.0.0.1:8765", "ab");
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

    /// Un puente falso (`sh`) que apunta sus argumentos, su entorno y la primera línea del descriptor 3, contesta una
    /// petición y espera a que Arusty cierre. El token solo llega por el descriptor.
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
        let mut bridge = Bridge::start(&prog, "127.0.0.1:9", send, move |last| {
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

        bridge.stop();
        assert_eq!(ends.1.recv_timeout(Duration::from_secs(5)).unwrap().as_deref(), Some("última línea"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
