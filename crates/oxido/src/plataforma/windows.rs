//! Windows.

pub mod pipe;

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::path::Path;

/// En Windows el perfil del usuario ya es privado por la ACL que hereda: no hace falta nada.
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o
}

pub fn private_dir(b: &mut DirBuilder) -> &mut DirBuilder {
    b
}

pub fn make_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Las rutas de Windows no son bytes arbitrarios: los bytes se leen como UTF-8.
pub fn os_string_from_bytes(b: Vec<u8>) -> OsString {
    String::from_utf8_lossy(&b).into_owned().into()
}

/// Lanza `c` en su propio grupo de procesos (`CREATE_NEW_PROCESS_GROUP`).
pub fn new_group(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0000_0200)
}

/// Corta `pid` y sus descendientes con `taskkill /T` (`/F` con `hard`). Sin `/F`, Windows pide cerrar solo a los
/// programas con ventana.
// ponytail: taskkill mata el árbol por PID padre; Job Object cuando la fase 3 ofrezca !comando en Windows.
pub fn kill_group(pid: u32, hard: bool) {
    let pid = pid.to_string();
    let mut args = vec!["/T", "/PID", pid.as_str()];
    if hard {
        args.insert(0, "/F");
    }
    let _ = std::process::Command::new("taskkill")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// `explorer` abre una URL en el navegador y un fichero o una carpeta con su programa, sin pasar por `cmd` (que
/// interpretaría el `&` de una URL).
pub const OPENER: &str = "explorer";

/// Ruta de `name` en el `PATH`, probando también las extensiones de `PATHEXT` (`code` es `code.cmd`).
pub fn find_program(name: &str) -> Option<std::path::PathBuf> {
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let exts: Vec<&str> = exts.split(';').filter(|e| !e.is_empty()).collect();
    super::find_in(name, &std::env::var_os("PATH")?, &exts)
}

/// `pwsh` si está en el `PATH`; si no, `powershell.exe`.
pub fn default_shell() -> String {
    super::default_shell_with(find_program("pwsh"))
}
