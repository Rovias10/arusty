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
}
