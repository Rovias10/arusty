//! Linux y demás Unix.

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

/// El fichero que se cree con `o` solo lo lee el usuario (0600).
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o.mode(0o600)
}

/// Las carpetas que se creen con `b` solo las abre el usuario (0700).
pub fn private_dir(b: &mut DirBuilder) -> &mut DirBuilder {
    b.mode(0o700)
}

/// Deja `path` en 0600 aunque ya existiera con otros permisos.
pub fn make_private(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// Una ruta a partir de sus bytes (por ejemplo, los de una URI `file://` ya decodificada).
pub fn os_string_from_bytes(b: Vec<u8>) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(b)
}

/// Devuelve al sistema la memoria libre que glibc se guarda: tras decodificar imágenes grandes pueden ser decenas de MB.
pub fn trim_memory() {
    // SAFETY: no recibe punteros y se puede llamar desde cualquier hilo.
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Lanza `c` en su propio grupo de procesos: `kill_group` corta también lo que lance.
/// En Unix no hay ventanas de consola: no cambia nada.
pub fn no_window(c: &mut std::process::Command) -> &mut std::process::Command {
    c
}

/// Llena `buf` con bytes del generador del sistema.
pub fn random(buf: &mut [u8]) -> std::io::Result<()> {
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, buf)
}

/// En Unix el chat corta su grupo con el hijo directo; no hay Job Object.
pub struct Job;

pub fn job_for(_child: &std::process::Child) -> Option<Job> {
    None
}

pub fn new_group(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    c.process_group(0)
}

/// Señal al grupo de procesos `pid` con el programa `kill` (SIGTERM, o SIGKILL con `hard`): sin dependencia nueva
/// para un caso raro.
pub fn kill_group(pid: u32, hard: bool) {
    let sig = if hard { "-KILL" } else { "-TERM" };
    let _ = std::process::Command::new("kill").args([sig, "--", &format!("-{pid}")]).status();
}

/// Programa que abre una URL, un fichero o una carpeta con la aplicación por defecto.
pub const OPENER: &str = "xdg-open";

/// Ruta de `name` en el `PATH`.
pub fn find_program(name: &str) -> Option<std::path::PathBuf> {
    super::find_in(name, &std::env::var_os("PATH")?, &[""])
}

/// Lanza `c`, un navegador con `--remote-debugging-pipe`, y devuelve los extremos de Arusty de sus dos tuberías: por la
/// primera se le escribe (su descriptor 3) y por la segunda se le lee (el 4). Muere con Arusty por dos vías: al cerrarse la
/// tubería sale solo, y en Linux recibe SIGTERM cuando muere el hilo que llama aquí, que tiene que durar lo que el navegador.
/// `lock` se queda abierto también en él: el cerrojo de su perfil dura hasta que sale.
pub fn spawn_browser(c: &mut std::process::Command, lock: &std::fs::File) -> std::io::Result<(std::process::Child, std::io::PipeWriter, std::io::PipeReader)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    // `std::io::pipe` crea los cuatro extremos con `FD_CLOEXEC`: ningún otro hijo de Arusty los hereda.
    let (theirs_in, ours_out) = std::io::pipe()?;
    let (ours_in, theirs_out) = std::io::pipe()?;
    let (read, write, lock) = (theirs_in.as_raw_fd(), theirs_out.as_raw_fd(), lock.as_raw_fd());
    // SAFETY: entre `fork` y `exec` solo se llama a `fcntl`, `dup2` y `prctl`, que son seguras tras `fork`.
    unsafe {
        c.pre_exec(move || {
            let check = |r: libc::c_int| if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(r) };
            // Primero a números altos: si uno de los dos ya fuera el 3 o el 4, el otro `dup2` lo pisaría.
            let read = check(libc::fcntl(read, libc::F_DUPFD_CLOEXEC, 10))?;
            let write = check(libc::fcntl(write, libc::F_DUPFD_CLOEXEC, 10))?;
            check(libc::dup2(read, 3))?;
            check(libc::dup2(write, 4))?;
            // Una copia sin `FD_CLOEXEC`, y no en el 3 ni en el 4.
            check(libc::fcntl(lock, libc::F_DUPFD, 10))?;
            #[cfg(target_os = "linux")]
            check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM))?;
            Ok(())
        });
    }
    Ok((c.spawn()?, ours_out, ours_in))
}

/// Quita a `c` (un navegador sin ventana) con qué abrir otros programas: un `mailto:` pulsado en una web, también dentro de un iframe
/// de otro sitio, abriría el correo del usuario sin preguntar. Los que Chrome busca en el `PATH` salen primero de `dir`, donde no
/// hacen nada, y no tiene el bus de la sesión, que es por donde pediría lo mismo al escritorio.
pub fn no_launchers(c: &mut std::process::Command, dir: &Path) -> std::io::Result<()> {
    let nothing = find_program("false").ok_or_else(|| std::io::Error::other("falta el programa «false»"))?;
    private_dir(DirBuilder::new().recursive(true)).create(dir)?;
    for name in ["xdg-open", "xdg-email", "gio", "gvfs-open", "kde-open", "kde-open5", "kde-open6", "kfmclient", "exo-open"] {
        match std::os::unix::fs::symlink(&nothing, dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path))).map_err(std::io::Error::other)?;
    c.env("PATH", path).env("DBUS_SESSION_BUS_ADDRESS", "disabled:");
    Ok(())
}

/// Navegadores que valen para el Lienzo, por orden de preferencia (nombres en el `PATH`).
const BROWSERS: [&str; 8] = ["google-chrome-stable", "google-chrome", "chromium", "chromium-browser", "microsoft-edge-stable", "microsoft-edge", "brave", "brave-browser"];

/// El navegador instalado que usa el Lienzo.
pub fn find_browser() -> Option<std::path::PathBuf> {
    BROWSERS.iter().find_map(|b| find_program(b))
}

/// Cómo instalar un navegador: lo dice el Lienzo si no hay ninguno.
pub const BROWSER_HINT: &str = "Instala Chrome, Chromium o Edge. En Arch o CachyOS: sudo pacman -S chromium. En Ubuntu o Pop!_OS, el paquete .deb de google.com/chrome.";

/// Puertos TCP de este equipo donde escucha un proceso del usuario. Recorre `/proc`: va en un hilo.
pub fn listening() -> Vec<super::Listening> {
    let mut by_inode = std::collections::HashMap::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        by_inode.extend(listening_in(&std::fs::read_to_string(table).unwrap_or_default()));
    }
    let mut out: Vec<super::Listening> = vec![];
    for pid in std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()) {
        // Los descriptores de otro usuario no se pueden leer: sus puertos no salen.
        for fd in std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
            let Some(inode) = std::fs::read_link(fd.path()).ok().and_then(|l| l.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok()) else { continue };
            if let Some(port) = by_inode.get(&inode).copied().filter(|p| !out.iter().any(|l| l.port == *p)) {
                out.push(super::Listening { port, pid, name: process_name(pid).unwrap_or_default(), cwd: std::fs::read_link(format!("/proc/{pid}/cwd")).ok() });
            }
        }
    }
    out.sort_by_key(|l| l.port);
    out
}

/// `(inode, puerto)` de cada línea de `/proc/net/tcp` o `tcp6` que escucha (`0A`) en este equipo o en todas las direcciones.
fn listening_in(table: &str) -> Vec<(u64, u16)> {
    let line = |l: &str| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let (addr, port) = f.get(1)?.split_once(':')?;
        // 127.x.x.x (los bytes van al revés), `::1`, `::ffff:127.x.x.x` y todas las direcciones.
        let local = addr.bytes().all(|b| b == b'0') || (addr.len() == 8 && addr.ends_with("7F")) || addr == "00000000000000000000000001000000" || (addr.len() == 32 && addr.starts_with("0000000000000000FFFF0000") && addr.ends_with("7F"));
        (local && *f.get(3)? == "0A").then_some(())?;
        Some((f.get(9)?.parse().ok()?, u16::from_str_radix(port, 16).ok()?))
    };
    table.lines().skip(1).filter_map(line).collect()
}

/// `$SHELL` o, si no está, `fish`.
pub fn default_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "fish".into())
}

/// Padre de `pid` (`/proc/<pid>/stat`), o `None` si ya no existe.
pub fn parent(pid: u32) -> Option<u32> {
    parent_in(pid, Path::new("/proc"))
}

/// Línea de órdenes de `pid`, un argumento por elemento (`/proc/<pid>/cmdline`); vacía si ya no existe.
pub fn command_line(pid: u32) -> Vec<String> {
    command_line_in(pid, Path::new("/proc"))
}

/// Nombre corto de `pid` (`/proc/<pid>/comm`, como mucho 15 caracteres).
pub fn process_name(pid: u32) -> Option<String> {
    process_name_in(pid, Path::new("/proc"))
}

/// `pid` existe (también si es un zombi que nadie ha esperado).
pub fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// El nombre del proceso va entre paréntesis y puede tener espacios, así que se lee lo que hay después del último `)`.
fn parent_in(pid: u32, proc_root: &Path) -> Option<u32> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn command_line_in(pid: u32, proc_root: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")) else { return vec![] };
    raw.strip_suffix(b"\0").unwrap_or(&raw).split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
}

fn process_name_in(pid: u32, proc_root: &Path) -> Option<String> {
    Some(std::fs::read_to_string(proc_root.join(pid.to_string()).join("comm")).ok()?.trim().to_string())
}

/// Lo que `notify-send -A` espera a que se pulse «Ir». Después se mata: KDE no cierra la notificación que pasa al
/// historial, y cada proceso esperando ocupa ~5 MB y un hilo de Arusty.
const NOTIFY_WAIT: Duration = Duration::from_secs(15 * 60);

/// Notificación de KDE (`notify-send`) con `title` y `body` (vacío: sin cuerpo), lanzada en su propio hilo. Con `go`,
/// lleva el botón «Ir», y `go` se llama si se pulsa.
pub fn notify(title: String, body: String, go: Option<super::OnGo>) {
    // Una ventana de prueba no avisa en el escritorio del usuario.
    if std::env::var_os("ARUSTY_SCREENSHOT").is_some() {
        return;
    }
    std::thread::spawn(move || {
        let body = (!body.is_empty()).then_some(body);
        let Some(go) = go else {
            let _ = std::process::Command::new("notify-send").args(["-a", "Arusty", "-i", "arusty", "--", &title]).args(&body).output();
            return;
        };
        // `notify-send -A` espera a que se pulse o se cierre la notificación.
        // Con `--activation-token-fd=2` escribe en stderr el token para traer la ventana al frente. libnotify
        // anterior a 0.8.8 (Pop!_OS 24.04) no conoce esa opción y sale con error: se repite sin ella.
        let run = |token: bool| {
            let mut args = vec!["-a", "Arusty", "-i", "arusty", "-A", "ir=Ir"];
            if token {
                args.push("--activation-token-fd=2");
            }
            let mut cmd = std::process::Command::new("notify-send");
            cmd.args(args).arg("--").arg(&title).args(&body);
            output_within(cmd, NOTIFY_WAIT)
        };
        let Ok(mut o) = run(true) else { return };
        if token_fd_unknown(o.status.success(), &String::from_utf8_lossy(&o.stderr)) {
            let Ok(again) = run(false) else { return };
            // Sin la opción no hay token: su stderr no se lee como tal.
            o = std::process::Output { stderr: Vec::new(), ..again };
        }
        if let Some(token) = parse_notify(&String::from_utf8_lossy(&o.stdout), &String::from_utf8_lossy(&o.stderr)) {
            go(token);
        }
    });
}

/// Salida de `notify-send -A ir=Ir --activation-token-fd=2`: `None` si no se pulsó «Ir»; si se pulsó,
/// el token de xdg-activation, que es la última línea no vacía de stderr (antes puede haber avisos).
fn parse_notify(stdout: &str, stderr: &str) -> Option<Option<String>> {
    (stdout.trim() == "ir").then(|| stderr.lines().map(str::trim).rfind(|l| !l.is_empty()).map(String::from))
}

/// `notify-send` salió con error porque no conoce `--activation-token-fd` (libnotify anterior a 0.8.8).
fn token_fd_unknown(success: bool, stderr: &str) -> bool {
    !success && stderr.contains("activation-token-fd")
}

/// `cmd.output()`, pero mata el proceso si no ha salido en `max` (mira cada segundo).
fn output_within(mut cmd: std::process::Command, max: Duration) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let start = Instant::now();
    while child.try_wait()?.is_none() && start.elapsed() < max {
        std::thread::sleep(Duration::from_secs(1));
    }
    // Si ya salió, no hace nada.
    let _ = child.kill();
    child.wait_with_output()
}

/// La memoria residente de un proceso, en bytes.
pub fn process_memory(pid: u32) -> Option<u64> {
    let pages: u64 = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?.split(' ').nth(1)?.parse().ok()?;
    // SAFETY: solo pregunta el tamaño de página.
    Some(pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sin_con_que_abrir_otros_programas() {
        let dir = std::env::temp_dir().join(format!("arusty-sin-lanzadores-{}", std::process::id()));
        for _ in 0..2 {
            let mut c = std::process::Command::new("sh");
            no_launchers(&mut c, &dir).unwrap();
            let out = c.args(["-c", "command -v xdg-open; xdg-open arusty-prueba:x || echo no; echo $DBUS_SESSION_BUS_ADDRESS; command -v ls >/dev/null && echo ls"]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{}/xdg-open\nno\ndisabled:\nls\n", dir.display()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn puertos_que_escuchan() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111 1 0\n\
             1: 0100007F:1435 0100007F:9999 01 00000000:00000000 00:00000000 00000000  1000        0 112 1 0\n\
             2: 0501A8C0:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 113 1 0\n\
             3: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 114 1 0\n";
        assert_eq!(listening_in(table), [(111, 5173), (114, 3000)], "ni las conexiones abiertas ni otra tarjeta de red");
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let me = listening().into_iter().find(|p| p.port == port).unwrap();
        assert_eq!((me.pid, me.cwd), (std::process::id(), std::env::current_dir().ok()));
    }

    #[test]
    fn lee_un_proc_falso() {
        let root = std::env::temp_dir().join(format!("arusty-proc-falso-{}", std::process::id()));
        let d = root.join("20");
        std::fs::create_dir_all(&d).unwrap();
        // El nombre va entre paréntesis y puede llevar espacios y `)`.
        std::fs::write(d.join("stat"), "20 (x) y) S 10 1 1 0").unwrap();
        std::fs::write(d.join("cmdline"), "/bin/claude\0--resume\0x\0").unwrap();
        std::fs::write(d.join("comm"), "claude\n").unwrap();
        assert_eq!(parent_in(20, &root), Some(10));
        assert_eq!(parent_in(21, &root), None);
        assert_eq!(command_line_in(20, &root), ["/bin/claude", "--resume", "x"]);
        assert!(command_line_in(21, &root).is_empty());
        assert_eq!(process_name_in(20, &root).as_deref(), Some("claude"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn respuesta_de_notify_send() {
        assert_eq!(parse_notify("", ""), None, "cerrada sin pulsar");
        assert_eq!(parse_notify("ir\n", ""), Some(None), "pulsada sin token: solo foco interno");
        assert_eq!(parse_notify("ir\n", "aviso de glib\ntoken-123\n"), Some(Some("token-123".into())));
        assert!(token_fd_unknown(false, "Unknown option --activation-token-fd=2\n"), "libnotify 0.8.3: se repite sin la opción");
        assert!(!token_fd_unknown(true, ""), "salió bien");
        assert!(!token_fd_unknown(false, "Cannot connect to the notification daemon"), "otro error: no se repite");
    }

    #[test]
    fn output_within_mata_lo_que_no_sale() {
        let sh = |c: &str| {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", c]);
            cmd
        };
        let o = output_within(sh("echo ir; echo token >&2"), Duration::from_secs(10)).unwrap();
        assert!(o.status.success());
        assert_eq!((o.stdout.as_slice(), o.stderr.as_slice()), (&b"ir\n"[..], &b"token\n"[..]));
        let start = Instant::now();
        let o = output_within(sh("exec sleep 30"), Duration::ZERO).unwrap();
        assert!(!o.status.success() && start.elapsed() < Duration::from_secs(5));
    }
}
