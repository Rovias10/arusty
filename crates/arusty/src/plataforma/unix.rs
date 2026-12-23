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

/// Lanza `c` en su propio grupo de procesos: `kill_group` corta también lo que lance.
/// En Unix no hay ventanas de consola: no cambia nada.
pub fn no_window(c: &mut std::process::Command) -> &mut std::process::Command {
    c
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

#[cfg(test)]
mod tests {
    use super::*;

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
