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
