//! Windows.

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
