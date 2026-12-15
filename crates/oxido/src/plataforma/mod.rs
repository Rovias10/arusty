//! Primitivas del sistema operativo que se usan desde varios ficheros, con la misma firma en Unix (`unix.rs`) y en
//! Windows (`windows.rs`). Los detalles de una sola línea se quedan con `#[cfg]` en su sitio, no aquí.
//! Diseño: `docs/superpowers/specs/2026-12-15-windows-design.md`.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

use std::ffi::OsStr;
use std::path::PathBuf;

/// Primer `name`, o `name` con una de `exts`, que es un fichero en alguna carpeta de `path` (con el formato de `PATH`).
pub(crate) fn find_in(name: &str, path: &OsStr, exts: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| {
        std::iter::once("").chain(exts.iter().copied()).map(|e| dir.join(format!("{name}{e}"))).find(|p| p.is_file())
    })
}

/// Shell por defecto en Windows: PowerShell 7 (`pwsh`) si está instalado; si no, el `powershell.exe` de `System32`, que
/// trae todo Windows. Se compila también en Unix para probarla.
#[cfg(any(windows, test))]
pub(crate) fn default_shell_with(pwsh: Option<PathBuf>) -> String {
    pwsh.map_or_else(|| "powershell.exe".into(), |p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_utf8_a_ruta() {
        assert_eq!(os_string_from_bytes("C:\\Users\\José Pérez".into()), std::ffi::OsString::from("C:\\Users\\José Pérez"));
    }

    #[cfg(unix)]
    #[test]
    fn private_crea_el_fichero_con_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("oxido-plataforma-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x");
        private(std::fs::OpenOptions::new().write(true).create(true)).open(&f).unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn find_in_prueba_las_extensiones() {
        let dir = std::env::temp_dir().join(format!("oxido-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("code.cmd"), "").unwrap();
        assert_eq!(find_in("code", dir.as_os_str(), &[".exe", ".cmd"]), Some(dir.join("code.cmd")));
        assert_eq!(find_in("nada", dir.as_os_str(), &[".exe", ".cmd"]), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sin_pwsh_la_shell_es_powershell() {
        assert_eq!(default_shell_with(None), "powershell.exe");
        assert_eq!(default_shell_with(Some("C:\\pwsh\\pwsh.exe".into())), "C:\\pwsh\\pwsh.exe");
    }
}
