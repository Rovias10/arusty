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
