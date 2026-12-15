//! Caché por fichero de lo que devuelve el parser (`FileData`), en SQLite.
//!
//! La clave es (ruta, tamaño, mtime en ns). Un fichero nuevo o cambiado se relee entero.
// ponytail: un transcript activo enorme se relee entero en cada cambio; si pesa, guardar el
// offset leído y seguir desde ahí (Codex necesita el acumulado de `token_count` para ello).

use crate::FileData;
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Súbela al cambiar el parser o `FileData`: descarta la caché entera.
const CACHE_VERSION: i32 = 1;

/// Tamaño y mtime en ns.
pub(crate) type Key = (i64, i64);

pub(crate) struct Cache {
    db: Connection,
    /// Lo guardado: ruta → (clave, `FileData` en JSON comprimido con zstd).
    pub entries: HashMap<PathBuf, (Key, Vec<u8>)>,
}

impl Cache {
    /// `None` si no se puede abrir; una caché ilegible se borra y se crea de nuevo.
    pub fn open(path: &Path) -> Option<Cache> {
        let res = open_db(path).or_else(|_| {
            let _ = std::fs::remove_file(path);
            open_db(path)
        });
        match res {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("aviso: sin caché en {}: {e}", path.display());
                None
            }
        }
    }

    /// Guarda los ficheros leídos de nuevo y quita los que ya no están en `present`.
    pub fn save(&mut self, fresh: Vec<(&Path, Key, Vec<u8>)>, present: &[&Path]) {
        let present: std::collections::HashSet<&Path> = present.iter().copied().collect();
        let gone: Vec<&PathBuf> = self.entries.keys().filter(|p| !present.contains(p.as_path())).collect();
        if fresh.is_empty() && gone.is_empty() {
            return;
        }
        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.transaction()?;
            for p in gone {
                tx.execute("DELETE FROM files WHERE path = ?1", [path_bytes(p)])?;
            }
            for (p, (size, mtime), data) in fresh {
                tx.execute(
                    "INSERT OR REPLACE INTO files VALUES (?1, ?2, ?3, ?4)",
                    params![path_bytes(p), size, mtime, data],
                )?;
            }
            tx.commit()
        })();
        if let Err(e) = res {
            eprintln!("aviso: no se pudo escribir la caché: {e}");
        }
    }
}

fn open_db(path: &Path) -> rusqlite::Result<Cache> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let db = Connection::open(path)?;
    let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != CACHE_VERSION {
        db.execute_batch(&format!(
            "DROP TABLE IF EXISTS files; PRAGMA user_version = {CACHE_VERSION};"
        ))?;
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS files (
            path BLOB PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL, data BLOB NOT NULL)",
    )?;
    let entries = db
        .prepare("SELECT path, size, mtime, data FROM files")?
        .query_map([], |r| {
            let path = path_from_bytes(r.get(0)?);
            Ok((path, ((r.get(1)?, r.get(2)?), r.get(3)?)))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Cache { db, entries })
}

/// Clave del fichero en disco, o `None` si no se puede leer su fecha.
pub(crate) fn key(path: &Path) -> Option<Key> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some((m.len() as i64, mtime as i64))
}

pub(crate) fn encode(d: &FileData) -> Vec<u8> {
    let json = serde_json::to_vec(d).expect("FileData siempre serializa");
    zstd::encode_all(json.as_slice(), 1).expect("zstd en memoria no falla")
}

pub(crate) fn decode(data: &[u8]) -> Option<FileData> {
    serde_json::from_slice(&zstd::decode_all(data).ok()?).ok()
}

/// La ruta como BLOB: sus bytes tal cual (en Unix, los mismos que `OsStrExt::as_bytes`).
fn path_bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_encoded_bytes()
}

fn path_from_bytes(b: Vec<u8>) -> PathBuf {
    // SAFETY: los bytes salen de `path_bytes` en la misma plataforma: la caché solo se lee donde se escribió.
    PathBuf::from(unsafe { OsString::from_encoded_bytes_unchecked(b) })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn la_ruta_se_guarda_con_los_bytes_de_siempre() {
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new("/home/x/proyecto ñ/s1.jsonl");
        assert_eq!(path_bytes(p), p.as_os_str().as_bytes());
        assert_eq!(path_from_bytes(path_bytes(p).to_vec()), p);
    }
}
