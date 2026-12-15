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

/// Lo que hace «Ir» en una notificación (`notify`). Recibe el token de xdg-activation si el sistema lo dio.
pub type OnGo = Box<dyn FnOnce(Option<String>) + Send>;

/// Primer `name` con una de `exts` (`""` es el nombre tal cual) que es un fichero en alguna carpeta de `path` (con el
/// formato de `PATH`). En Windows no se prueba el nombre sin extensión, como `cmd`: junto a `code.cmd`, VS Code deja un
/// guion `code` para WSL que `CreateProcess` no puede lanzar.
pub(crate) fn find_in(name: &str, path: &OsStr, exts: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| exts.iter().map(|e| dir.join(format!("{name}{e}"))).find(|p| p.is_file()))
}

/// `CreateProcessW` lee el programa del principio de la línea de órdenes, y alacritty lo escribe sin comillas: con un
/// espacio (`C:\Program Files\...`), Windows probaría antes `C:\Program.exe`. Se compila también en Unix para probarla.
#[cfg(any(windows, test))]
pub(crate) fn quote_program(p: &str) -> String {
    if p.contains(' ') && !p.starts_with('"') { format!("\"{p}\"") } else { p.to_string() }
}

/// `explorer` separa sus objetos por comas: cada argumento que no es una opción (`/select,`) va entre comillas, para
/// que `https://x.dev/,C:\malo.exe` siga siendo uno solo. Las URLs con `"` no llegan aquí (`links::allowed_url`).
#[cfg(any(windows, test))]
pub(crate) fn explorer_args(args: &[String]) -> Vec<String> {
    args.iter().map(|a| if a.starts_with('/') { a.clone() } else { format!("\"{a}\"") }).collect()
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
        std::fs::write(dir.join("code"), "").unwrap(); // el guion sh que VS Code deja junto a `code.cmd`
        assert_eq!(find_in("code", dir.as_os_str(), &[".exe", ".cmd"]), Some(dir.join("code.cmd")));
        assert_eq!(find_in("code", dir.as_os_str(), &[""]), Some(dir.join("code")));
        assert_eq!(find_in("nada", dir.as_os_str(), &[".exe", ".cmd"]), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn el_programa_con_espacios_va_entre_comillas() {
        assert_eq!(quote_program("C:\\Program Files\\PowerShell\\7\\pwsh.exe"), "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\"");
        assert_eq!(quote_program("cmd"), "cmd");
        assert_eq!(quote_program("\"C:\\a b\\x.exe\""), "\"C:\\a b\\x.exe\"");
    }

    #[test]
    fn explorer_recibe_cada_objeto_entre_comillas() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(explorer_args(&a(&["https://x.dev/,C:\\malo.exe"])), a(&["\"https://x.dev/,C:\\malo.exe\""]));
        assert_eq!(explorer_args(&a(&["/select,", "C:\\a,b.rs"])), a(&["/select,", "\"C:\\a,b.rs\""]));
    }

    #[test]
    fn sin_pwsh_la_shell_es_powershell() {
        assert_eq!(default_shell_with(None), "powershell.exe");
        assert_eq!(default_shell_with(Some("C:\\pwsh\\pwsh.exe".into())), "C:\\pwsh\\pwsh.exe");
    }
}
