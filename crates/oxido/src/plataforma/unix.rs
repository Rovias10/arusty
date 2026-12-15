//! Linux y demás Unix.

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_un_proc_falso() {
        let root = std::env::temp_dir().join(format!("oxido-proc-falso-{}", std::process::id()));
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
}
