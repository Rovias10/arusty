//! Búsqueda global: los mensajes de todas las sesiones de Claude Code y Codex (lo que escribe el usuario y el texto
//! del modelo; no las herramientas) en un índice FTS5 de SQLite, `$XDG_CACHE_HOME/arusty/busqueda.db`. `update` relee
//! solo los transcripts que cambiaron de tamaño o de fecha; `Searcher` actualiza y busca en un hilo.

use crate::conversation::{Item, Reader, apply};
use crate::sessions::Roots;
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Sube al cambiar el esquema o lo que se guarda: borra el índice y lo rehace.
const VERSION: i64 = 1;
/// Con menos caracteres no se busca: casi todo coincide.
pub const MIN_CHARS: usize = 3;
/// Sesiones distintas que se enseñan.
const MAX_SESSIONS: usize = 30;
/// Palabras que se dejan delante de la primera coincidencia: la fila es estrecha y recorta por la derecha.
const LEAD_WORDS: usize = 3;
/// Mensajes que se leen, del más reciente al más antiguo, para sacar esas sesiones.
const MAX_ROWS: i64 = 500;
/// Transcripts que se leen a la vez (un hilo cada uno) antes de escribirlos en una transacción.
const PARALLEL: usize = 4;
/// Espera tras la última tecla antes de buscar.
const DEBOUNCE: Duration = Duration::from_millis(200);
/// Entre dos búsquedas seguidas no se vuelve a mirar el disco: releer la sesión en curso cuesta ~100 ms.
const FRESH: Duration = Duration::from_secs(10);

/// La sesión `session` tiene un mensaje que coincide: el más reciente es el ítem `item` de su conversación (el
/// mismo índice que da `conversation::Reader`). `snippet` lleva las coincidencias entre `\x01` y `\x02`.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub session: String,
    pub item: usize,
    pub snippet: String,
}

/// `$XDG_CACHE_HOME/arusty/busqueda.db`.
pub fn db_path() -> Option<PathBuf> {
    crate::live::cache_dir(std::env::var_os("XDG_CACHE_HOME"), std::env::home_dir().map(std::path::PathBuf::into_os_string)).map(|c| c.join("arusty/busqueda.db"))
}

/// Abre el índice y lo crea si hace falta. Con otra `VERSION`, lo vacía.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // El índice lleva el texto de las conversaciones (puede haber secretos pegados): solo lo lee el usuario. SQLite
    // crea `-wal` y `-shm` con los permisos de la base de datos.
    let _ = crate::plataforma::private(std::fs::OpenOptions::new().create(true).append(true)).open(path);
    let _ = crate::plataforma::make_private(path);
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != VERSION {
        conn.execute_batch("DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS msgs;")?;
    }
    // `first`..=`last`: rowids de `msgs` de ese fichero, para borrarlos sin recorrer la tabla.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS files(path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL, first INTEGER, last INTEGER);
         CREATE VIRTUAL TABLE IF NOT EXISTS msgs USING fts5(text, session UNINDEXED, item UNINDEXED, at_ms UNINDEXED,
             tokenize = 'unicode61 remove_diacritics 2');",
    )?;
    conn.pragma_update(None, "user_version", VERSION)?;
    Ok(conn)
}

/// Transcripts de las sesiones: `<raíz de Claude>/<proyecto>/<sesión>.jsonl` (sin subagentes) y los rollouts de Codex.
fn transcripts(roots: &Roots) -> Vec<(PathBuf, stats::Agent)> {
    let mut out = vec![];
    let dirs = |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path());
    for root in &roots.claude {
        for dir in dirs(root) {
            out.extend(dirs(&dir).filter(|p| p.extension().is_some_and(|e| e == "jsonl")).map(|p| (p, stats::Agent::Claude)));
        }
    }
    for root in &roots.codex {
        stats::walk(root, &mut |p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) {
                out.push((p.to_path_buf(), stats::Agent::Codex));
            }
        });
    }
    out
}

/// Sesión de un transcript y sus mensajes: ítem, hora en ms y texto.
type Messages = (String, Vec<(usize, u64, String)>);

/// La sesión del transcript y sus mensajes (ítem, hora en ms, texto). `None`: el fichero no se indexa (un subagente
/// de Codex) o aún no se puede (un rollout sin su primera línea).
fn read(path: &Path, agent: stats::Agent) -> Option<Option<Messages>> {
    let session = match agent {
        stats::Agent::Claude => path.file_stem()?.to_str()?.to_string(),
        stats::Agent::Codex => match crate::agents::codex_meta(path)? {
            m if m.parent.is_some() => return Some(None),
            m => m.id,
        },
    };
    let (mut reader, mut items) = (Reader::new(agent), vec![]);
    crate::agents::read_lines(path, 0, |line| {
        apply(&mut items, reader.feed(line));
        true
    });
    let msgs = items
        .into_iter()
        .enumerate()
        .filter_map(|(i, item)| match item {
            Item::User { text, at_ms } | Item::Reply { text, at_ms } | Item::Note { text, at_ms, .. } => Some((i, at_ms, text)),
            _ => None,
        })
        .collect();
    Some(Some((session, msgs)))
}

fn stamp(path: &Path) -> Option<(i64, i64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos() as i64;
    Some((m.len() as i64, mtime))
}

/// Pone el índice al día con los transcripts de `roots`: relee los que cambiaron, añade los nuevos y quita los
/// borrados. `progress(hechos, total)` avisa tras cada tanda.
pub fn update(conn: &mut Connection, roots: &Roots, progress: &dyn Fn(usize, usize)) -> rusqlite::Result<()> {
    let known: HashMap<String, (i64, i64)> = conn
        .prepare("SELECT path, size, mtime FROM files")?
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<_>>()?;
    let files = transcripts(roots);
    let present: std::collections::HashSet<String> = files.iter().map(|(p, _)| p.to_string_lossy().into_owned()).collect();
    let gone: Vec<&String> = known.keys().filter(|p| !present.contains(*p)).collect();
    if !gone.is_empty() {
        let tx = conn.transaction()?;
        for path in gone {
            forget(&tx, path)?;
        }
        tx.commit()?;
    }
    let stale: Vec<_> = files
        .into_iter()
        .filter_map(|(p, a)| {
            let s = stamp(&p)?;
            (known.get(p.to_string_lossy().as_ref()) != Some(&s)).then_some((p, a, s))
        })
        .collect();
    let total = stale.len();
    for (n, chunk) in stale.chunks(PARALLEL).enumerate() {
        let read: Vec<_> = std::thread::scope(|s| {
            let jobs: Vec<_> = chunk.iter().map(|(p, a, _)| s.spawn(move || read(p, *a))).collect();
            jobs.into_iter().map(|j| j.join().ok().flatten()).collect()
        });
        let tx = conn.transaction()?;
        let mut next: i64 = tx.query_row("SELECT coalesce(max(rowid), 0) + 1 FROM msgs", [], |r| r.get(0))?;
        for ((path, _, (size, mtime)), read) in chunk.iter().zip(read) {
            // Sin sesión todavía: se vuelve a intentar la próxima vez.
            let Some(read) = read else { continue };
            let key = path.to_string_lossy();
            forget(&tx, &key)?;
            let (first, last) = match read {
                Some((session, msgs)) if !msgs.is_empty() => {
                    let first = next;
                    let mut insert = tx.prepare_cached("INSERT INTO msgs(rowid, text, session, item, at_ms) VALUES (?1, ?2, ?3, ?4, ?5)")?;
                    for (item, at_ms, text) in msgs {
                        insert.execute(params![next, text, session, item as i64, at_ms as i64])?;
                        next += 1;
                    }
                    (Some(first), Some(next - 1))
                }
                _ => (None, None),
            };
            tx.execute("INSERT INTO files(path, size, mtime, first, last) VALUES (?1, ?2, ?3, ?4, ?5)", params![key, size, mtime, first, last])?;
        }
        tx.commit()?;
        progress((n * PARALLEL + chunk.len()).min(total), total);
    }
    Ok(())
}

/// Quita del índice los mensajes de `path` y su fila de `files`.
fn forget(conn: &Connection, path: &str) -> rusqlite::Result<()> {
    let range: Option<(Option<i64>, Option<i64>)> =
        conn.query_row("SELECT first, last FROM files WHERE path = ?1", [path], |r| Ok((r.get(0)?, r.get(1)?))).ok();
    if let Some((Some(first), Some(last))) = range {
        conn.execute("DELETE FROM msgs WHERE rowid BETWEEN ?1 AND ?2", [first, last])?;
    }
    conn.execute("DELETE FROM files WHERE path = ?1", [path])?;
    Ok(())
}

/// La consulta FTS5 de lo escrito: cada palabra, entre comillas y como prefijo; todas tienen que estar.
/// `None` si no hay ninguna palabra con letras o números.
pub fn fts_query(text: &str) -> Option<String> {
    let terms: Vec<String> = text
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// Las sesiones con mensajes que coinciden con `text`, de la más reciente a la más antigua, cada una con su
/// mensaje más reciente que coincide.
pub fn query(conn: &Connection, text: &str) -> rusqlite::Result<Vec<Hit>> {
    let Some(q) = fts_query(text) else { return Ok(vec![]) };
    let mut st = conn.prepare_cached(
        "SELECT session, item, snippet(msgs, 0, char(1), char(2), '…', 12) FROM msgs WHERE msgs MATCH ?1 ORDER BY at_ms DESC LIMIT ?2",
    )?;
    let mut hits: Vec<Hit> = vec![];
    for row in st.query_map(params![q, MAX_ROWS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))? {
        let (session, item, snippet) = row?;
        if hits.len() < MAX_SESSIONS && !hits.iter().any(|h| h.session == session) {
            hits.push(Hit { session, item: item as usize, snippet: lead(&snippet.split_whitespace().collect::<Vec<_>>().join(" ")) });
        }
    }
    Ok(hits)
}

/// Lo que enseña la barra lateral bajo las sesiones.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    /// Primera lectura (o tras muchos cambios): transcripts leídos y total.
    Indexing(usize, usize),
    Ready { query: String, hits: Vec<Hit> },
    Failed(String),
}

/// Hilo que mantiene el índice y busca la última consulta pedida. `state` sube su versión con cada cambio.
pub struct Searcher {
    tx: mpsc::Sender<String>,
    pub state: Arc<Mutex<(u64, State)>>,
}

impl Searcher {
    /// `wake` avisa a la interfaz de que `state` cambió.
    pub fn spawn(wake: Arc<dyn Fn() + Send + Sync>) -> Searcher {
        let (tx, rx) = mpsc::channel::<String>();
        let state = Arc::new(Mutex::new((0, State::Idle)));
        let shared = state.clone();
        std::thread::Builder::new()
            .name("arusty-busqueda".into())
            .spawn(move || {
                let set = |s: State| {
                    if let Ok(mut g) = shared.lock() {
                        *g = (g.0 + 1, s);
                    }
                    wake();
                };
                let conn = db_path().ok_or_else(|| "sin carpeta de caché".to_string()).and_then(|p| open(&p).map_err(|e| e.to_string()));
                let mut conn = match conn {
                    Ok(c) => c,
                    Err(e) => return set(State::Failed(e)),
                };
                let roots = Roots::default_for_home();
                let mut fresh: Option<Instant> = None;
                while let Ok(mut q) = rx.recv() {
                    std::thread::sleep(DEBOUNCE);
                    q = rx.try_iter().last().unwrap_or(q);
                    if fresh.is_none_or(|t| t.elapsed() > FRESH) {
                        // Solo se enseña el progreso si hay mucho que leer: la primera vez.
                        let progress = |done: usize, total: usize| {
                            if total > PARALLEL * 4 {
                                set(State::Indexing(done, total));
                            }
                        };
                        if let Err(e) = update(&mut conn, &roots, &progress) {
                            set(State::Failed(e.to_string()));
                            continue;
                        }
                        fresh = Some(Instant::now());
                        q = rx.try_iter().last().unwrap_or(q);
                    }
                    match query(&conn, &q) {
                        Ok(hits) => set(State::Ready { query: q, hits }),
                        Err(e) => set(State::Failed(e.to_string())),
                    }
                }
            })
            .expect("hilo de búsqueda");
        Searcher { tx, state }
    }

    pub fn search(&self, text: &str) {
        let _ = self.tx.send(text.to_string());
    }
}

/// `snippet` con como mucho `LEAD_WORDS` palabras delante de la primera coincidencia.
fn lead(snippet: &str) -> String {
    let Some(at) = snippet.find('\x01') else { return snippet.to_string() };
    let prefix = &snippet[..at];
    let starts: Vec<usize> = prefix
        .char_indices()
        .filter(|&(i, c)| !c.is_whitespace() && (i == 0 || prefix[..i].ends_with(char::is_whitespace)))
        .map(|(i, _)| i)
        .collect();
    // Lo pegado a la coincidencia, como un paréntesis, no cuenta como palabra.
    let glued = !prefix.is_empty() && !prefix.ends_with(char::is_whitespace);
    match starts.len().checked_sub(LEAD_WORDS + glued as usize) {
        Some(n) if n > 0 => format!("…{}", &snippet[starts[n]..]),
        _ => snippet.to_string(),
    }
}

/// Tramos de `snippet`: texto y si es una coincidencia (entre `\x01` y `\x02`).
pub fn spans(snippet: &str) -> Vec<(&str, bool)> {
    let mut out = vec![];
    for (n, part) in snippet.split('\x01').enumerate() {
        match part.split_once('\x02') {
            Some((hit, rest)) if n > 0 => {
                out.push((hit, true));
                out.push((rest, false));
            }
            _ => out.push((part, false)),
        }
    }
    out.retain(|(t, _)| !t.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roots(dir: &Path) -> Roots {
        Roots { claude: vec![dir.join("claude")], codex: vec![dir.join("codex")], codex_index: dir.join("index.jsonl") }
    }

    fn write_claude(dir: &Path, session: &str, lines: &[serde_json::Value]) {
        let p = dir.join("claude/proyecto");
        std::fs::create_dir_all(&p).unwrap();
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(p.join(format!("{session}.jsonl")), text).unwrap();
    }

    fn user(text: &str, ts: &str) -> serde_json::Value {
        json!({"type":"user","timestamp":ts,"message":{"role":"user","content":text}})
    }

    fn reply(id: &str, text: &str, ts: &str) -> serde_json::Value {
        json!({"type":"assistant","timestamp":ts,"message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}]}})
    }

    #[test]
    fn consulta_de_lo_escrito() {
        assert_eq!(fts_query("  rows_in_view  Arusty "), Some("\"rows_in_view\"* \"Arusty\"*".into()));
        assert_eq!(fts_query("di \"hola\""), Some("\"di\"* \"\"\"hola\"\"\"*".into()), "las comillas no rompen la consulta");
        assert_eq!(fts_query(":: -- "), None);
    }

    #[test]
    fn tramos_del_fragmento() {
        assert_eq!(spans("…el \x01caché\x02 de \x01SQLite\x02"), [("…el ", false), ("caché", true), (" de ", false), ("SQLite", true)]);
        assert_eq!(spans("sin nada"), [("sin nada", false)]);
        assert_eq!(lead("…uno dos tres cuatro cinco (\x01Klipper\x02) seis"), "…tres cuatro cinco (\x01Klipper\x02) seis");
        assert_eq!(lead("dos tres \x01x\x02"), "dos tres \x01x\x02", "con pocas palabras delante, igual");
    }

    #[test]
    fn indexa_busca_y_sigue_los_cambios() {
        let dir = std::env::temp_dir().join(format!("arusty-busqueda-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = roots(&dir);
        write_claude(&dir, "s1", &[user("¿Cómo va la caché?", "2026-12-01T10:00:00Z"), reply("m1", "La caché de SQLite funciona", "2026-12-01T10:00:01Z")]);
        write_claude(&dir, "s2", &[user("Arregla el rows_in_view", "2026-12-02T10:00:00Z")]);
        let mut conn = open(&dir.join("busqueda.db")).unwrap();
        update(&mut conn, &r, &|_, _| {}).unwrap();
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        #[cfg(unix)]
        for f in ["busqueda.db", "busqueda.db-wal"] {
            #[cfg(unix)]
            assert_eq!(std::fs::metadata(dir.join(f)).unwrap().permissions().mode() & 0o777, 0o600, "{f}: solo el usuario");
        }
        let hits = query(&conn, "cache").unwrap();
        assert_eq!(hits.len(), 1, "sin tildes ni mayúsculas, una sola fila por sesión: {hits:?}");
        assert_eq!((hits[0].session.as_str(), hits[0].item), ("s1", 1), "el mensaje más reciente que coincide");
        assert!(hits[0].snippet.contains("\x01caché\x02"), "{}", hits[0].snippet);
        assert_eq!(query(&conn, "rows_in").unwrap()[0].session, "s2", "prefijo y guiones bajos");
        assert!(query(&conn, "caché inexistente").unwrap().is_empty(), "todas las palabras");

        // Un cambio se relee entero; un fichero borrado sale del índice.
        std::thread::sleep(Duration::from_millis(10));
        write_claude(&dir, "s1", &[user("Otra cosa", "2026-12-01T10:00:00Z")]);
        std::fs::remove_file(dir.join("claude/proyecto/s2.jsonl")).unwrap();
        update(&mut conn, &r, &|_, _| {}).unwrap();
        assert!(query(&conn, "caché").unwrap().is_empty());
        assert!(query(&conn, "rows_in_view").unwrap().is_empty());
        assert_eq!(query(&conn, "otra").unwrap()[0].session, "s1");
        let rows: i64 = conn.query_row("SELECT count(*) FROM msgs", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 1, "no quedan mensajes viejos");
        drop(conn); // Windows no borra un fichero abierto
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Indexa los transcripts reales en una base de datos temporal y mide: `cargo test --release -p arusty
    /// global_search::tests::indice_real -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn indice_real() {
        let path = std::env::temp_dir().join(format!("arusty-busqueda-real-{}.db", std::process::id()));
        let mut conn = open(&path).unwrap();
        let roots = Roots::default_for_home();
        let t = Instant::now();
        update(&mut conn, &roots, &|_, _| {}).unwrap();
        let first = t.elapsed();
        let t = Instant::now();
        update(&mut conn, &roots, &|_, _| {}).unwrap();
        let again = t.elapsed();
        let t = Instant::now();
        let hits = query(&conn, "caché").unwrap();
        let q = t.elapsed();
        let rows: i64 = conn.query_row("SELECT count(*) FROM msgs", [], |r| r.get(0)).unwrap();
        let size = std::fs::metadata(&path).unwrap().len() >> 20;
        let (text, big, big_text): (i64, i64, i64) = conn
            .query_row("SELECT sum(length(text)), sum(length(text) > 8192), sum(CASE WHEN length(text) > 8192 THEN length(text) ELSE 0 END) FROM msgs", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        println!("texto {} MB; {big} mensajes de más de 8 KB suman {} MB", text >> 20, big_text >> 20);
        println!("primera vez {first:?}, otra vez {again:?}, consulta {q:?}, {rows} mensajes, {size} MB, {} sesiones", hits.len());
        drop(conn);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    #[test]
    fn otra_version_vacia_el_indice() {
        let dir = std::env::temp_dir().join(format!("arusty-busqueda-v-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_claude(&dir, "s1", &[user("hola mundo", "2026-12-01T10:00:00Z")]);
        let path = dir.join("busqueda.db");
        let mut conn = open(&path).unwrap();
        update(&mut conn, &roots(&dir), &|_, _| {}).unwrap();
        conn.pragma_update(None, "user_version", VERSION + 1).unwrap();
        drop(conn);
        let conn = open(&path).unwrap();
        assert!(query(&conn, "hola").unwrap().is_empty());
        drop(conn); // Windows no borra un fichero abierto
        std::fs::remove_dir_all(dir).unwrap();
    }
}
