//! Sesiones locales de Claude Code y Codex para la barra lateral. Solo lee `~/.claude` y `~/.codex`.

use crate::store::Store;
use serde::Deserialize;
use serde_json::Value;
use stats::Agent;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const NO_TITLE: &str = "(sin título)";
const TITLE_CHARS: usize = 60;
/// La última línea `ai-title` se busca primero en este final del transcript.
const TAIL_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug)]
pub struct Session {
    pub agent: Agent,
    pub id: String,
    /// `cwd` con el que arrancó la sesión. `claude --resume` solo la encuentra desde ahí.
    pub cwd: PathBuf,
    pub project: String,
    pub title: String,
    pub last_activity: SystemTime,
    pub path: PathBuf,
}

pub struct Roots {
    pub claude: Vec<PathBuf>,
    pub codex: Vec<PathBuf>,
    pub codex_index: PathBuf,
}

impl Roots {
    pub fn default_for_home() -> Roots {
        let roots = stats::default_roots();
        let of = |agent| roots.iter().filter(|(a, _)| *a == agent).map(|(_, p)| p.clone()).collect::<Vec<_>>();
        let codex = of(Agent::Codex);
        let codex_index = codex.first().and_then(|p| p.parent()).map_or_else(
            || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".codex/session_index.jsonl"),
            |home| home.join("session_index.jsonl"),
        );
        Roots { claude: of(Agent::Claude), codex, codex_index }
    }
}

/// Todas las sesiones, de la más reciente a la más antigua.
pub fn discover(roots: &Roots, store: &Store) -> Vec<Session> {
    Discovery::default().refresh(roots, store)
}

/// Recuerda cada fichero leído con su tamaño y su fecha de modificación.
/// `refresh` solo vuelve a leer los ficheros que han cambiado desde la llamada anterior.
#[derive(Default)]
pub struct Discovery {
    known: HashMap<PathBuf, (u64, SystemTime, Option<Session>)>,
}

impl Discovery {
    pub fn refresh(&mut self, roots: &Roots, store: &Store) -> Vec<Session> {
        let mut files = vec![];
        for root in &roots.claude {
            // `<root>/<cwd codificado>/<id>.jsonl`. Los subagentes van un nivel más abajo y no se listan.
            for dir in read_dir(root).filter(|p| p.is_dir()) {
                files.extend(read_dir(&dir).filter(|p| p.extension().is_some_and(|e| e == "jsonl")).map(|p| (p, Agent::Claude)));
            }
        }
        for root in &roots.codex {
            stats::walk(root, &mut |p| {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) {
                    files.push((p.to_path_buf(), Agent::Codex));
                }
            });
        }

        let index = codex_index(&roots.codex_index);
        let mut next = HashMap::with_capacity(files.len());
        for (path, agent) in files {
            let Some((size, modified)) = meta(&path) else { continue };
            let session = match self.known.remove(&path) {
                Some((s, m, session)) if s == size && m == modified => session,
                _ => match agent {
                    Agent::Claude => claude_session(&path, store),
                    Agent::Codex => codex_session(&path, &index, store),
                },
            };
            next.insert(path, (size, modified, session));
        }
        self.known = next;

        let mut out: Vec<Session> = self.known.values().filter_map(|(_, _, s)| s.clone()).collect();
        // El nombre de un hilo de Codex puede cambiar en el índice sin que cambie su rollout.
        for s in out.iter_mut().filter(|s| s.agent == Agent::Codex) {
            if let Some(name) = index.get(&s.id) {
                s.title = cut(name);
            }
        }
        out.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
        out
    }
}

/// Proyectos en el orden de su sesión más reciente; dentro, las sesiones en el orden recibido.
pub fn group_by_project(sessions: &[Session]) -> Vec<(String, Vec<&Session>)> {
    let mut groups: Vec<(String, Vec<&Session>)> = vec![];
    for s in sessions {
        match groups.iter_mut().find(|(p, _)| *p == s.project) {
            Some((_, v)) => v.push(s),
            None => groups.push((s.project.clone(), vec![s])),
        }
    }
    groups
}

/// Directorio y comando para reanudar la sesión. Error si el directorio ya no existe.
pub fn resume_command(s: &Session) -> Result<(PathBuf, Vec<String>), String> {
    if !s.cwd.is_dir() {
        return Err(format!("El directorio de la sesión ya no existe: {}", s.cwd.display()));
    }
    let argv = match s.agent {
        Agent::Claude => ["claude", "--resume", &s.id],
        Agent::Codex => ["codex", "resume", &s.id],
    };
    Ok((s.cwd.clone(), argv.map(String::from).to_vec()))
}

fn read_dir(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
}

fn meta(path: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

fn cut(text: &str) -> String {
    text.trim().lines().next().unwrap_or("").chars().take(TITLE_CHARS).collect()
}

/// Primer texto del usuario que no sea una etiqueta interna (`<command-name>`, `<environment_context>`…).
fn user_text(content: &Value) -> Option<String> {
    let texts: Vec<&str> = match content {
        Value::String(s) => vec![s],
        Value::Array(items) => items
            .iter()
            .filter(|i| matches!(i["type"].as_str(), Some("text" | "input_text")))
            .filter_map(|i| i["text"].as_str())
            .collect(),
        _ => vec![],
    };
    texts
        .into_iter()
        .map(str::trim)
        .find(|t| !t.is_empty() && !t.starts_with('<') && !t.starts_with("# AGENTS.md"))
        .map(cut)
}

fn claude_session(path: &Path, store: &Store) -> Option<Session> {
    let (size, modified) = meta(path)?;
    let id = path.file_stem()?.to_str()?.to_string();
    let cached = store.cached_title(path, size);
    // Con el título en caché solo hace falta el `cwd`, que está en las primeras líneas.
    let mut cwd = None;
    let mut first_user = None;
    for_each_line(path, |line| {
        if cwd.is_none() && line.contains("\"cwd\"") {
            cwd = serde_json::from_str::<Value>(line).ok().and_then(|v| v["cwd"].as_str().map(PathBuf::from));
        }
        if cached.is_none() && first_user.is_none() && line.contains("\"type\":\"user\"") {
            first_user = serde_json::from_str::<Value>(line).ok().and_then(|v| user_text(&v["message"]["content"]));
        }
        cwd.is_none() || (cached.is_none() && first_user.is_none())
    });
    let title = cached.unwrap_or_else(|| {
        let custom = std::fs::read_to_string(path.with_extension("").join("custom-title.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["customTitle"].as_str().map(cut));
        let t = custom.or_else(|| last_ai_title(path)).or(first_user).unwrap_or_else(|| NO_TITLE.into());
        store.put_title(path, size, &t);
        t
    });
    let cwd = cwd.unwrap_or_default();
    Some(Session {
        agent: Agent::Claude,
        project: stats::resolve_project(&cwd.to_string_lossy()),
        id,
        cwd,
        title,
        last_activity: modified,
        path: path.to_path_buf(),
    })
}

/// Última línea `ai-title`: primero en los últimos `TAIL_BYTES`; si no aparece, en el fichero entero.
fn last_ai_title(path: &Path) -> Option<String> {
    let find = |text: &str| {
        text.lines()
            .rev()
            .filter(|l| l.contains("\"type\":\"ai-title\""))
            .find_map(|l| serde_json::from_str::<Value>(l).ok()?["aiTitle"].as_str().map(cut))
    };
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut tail = vec![];
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES))).ok()?;
    f.read_to_end(&mut tail).ok()?;
    if let Some(t) = find(&String::from_utf8_lossy(&tail)) {
        return Some(t);
    }
    if len <= TAIL_BYTES {
        return None;
    }
    let mut last = None;
    for_each_line(path, |l| {
        if l.contains("\"type\":\"ai-title\"") {
            last = find(l).or(last.take());
        }
        true
    });
    last
}

#[derive(Deserialize)]
struct IndexLine {
    id: String,
    thread_name: Option<String>,
}

/// `id → thread_name` de `session_index.jsonl`. Gana la última línea de cada id.
fn codex_index(path: &Path) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for_each_line(path, |l| {
        if let Ok(IndexLine { id, thread_name: Some(name) }) = serde_json::from_str(l) {
            m.insert(id, name);
        }
        true
    });
    m
}

fn codex_session(path: &Path, index: &HashMap<String, String>, store: &Store) -> Option<Session> {
    let (size, modified) = meta(path)?;
    let mut meta_payload: Option<Value> = None;
    let mut first_user = None;
    let mut first = true;
    for_each_line(path, |line| {
        if std::mem::take(&mut first) {
            meta_payload = serde_json::from_str::<Value>(line).ok().filter(|v| v["type"] == "session_meta").map(|v| v["payload"].clone());
            // Sin `session_meta` no hay id: no sigue leyendo.
            return meta_payload.is_some() && !index.contains_key(meta_payload.as_ref().unwrap()["id"].as_str().unwrap_or(""));
        }
        if line.contains("\"role\":\"user\"") {
            first_user = serde_json::from_str::<Value>(line).ok().and_then(|v| user_text(&v["payload"]["content"]));
        }
        first_user.is_none()
    });
    let p = meta_payload?;
    if p["source"]["subagent"].is_object() {
        return None;
    }
    let id = p["id"].as_str()?.to_string();
    let title = match index.get(&id) {
        Some(name) => cut(name),
        None => store.cached_title(path, size).unwrap_or_else(|| {
            let t = first_user.unwrap_or_else(|| NO_TITLE.into());
            store.put_title(path, size, &t);
            t
        }),
    };
    let cwd = PathBuf::from(p["cwd"].as_str().unwrap_or(""));
    Some(Session {
        agent: Agent::Codex,
        project: stats::resolve_project(&cwd.to_string_lossy()),
        id,
        cwd,
        title,
        last_activity: modified,
        path: path.to_path_buf(),
    })
}

/// Llama a `f` con cada línea (texto UTF-8 con pérdidas) mientras devuelva `true`. Descomprime `.zst`.
fn for_each_line(path: &Path, mut f: impl FnMut(&str) -> bool) {
    let Ok(file) = File::open(path) else { return };
    let reader: Box<dyn BufRead> = if path.extension().is_some_and(|e| e == "zst") {
        match zstd::Decoder::new(file) {
            Ok(d) => Box::new(BufReader::new(d)),
            Err(_) => return,
        }
    } else {
        Box::new(BufReader::new(file))
    };
    for line in reader.split(b'\n') {
        let Ok(line) = line else { return };
        if !f(&String::from_utf8_lossy(&line)) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tuterm-sessions-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(path: &Path, lines: &[&str]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, lines.join("\n")).unwrap();
    }

    fn set_mtime(path: &Path, secs_ago: u64) {
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(secs_ago)).unwrap();
    }

    fn user(text: &str) -> String {
        format!(r#"{{"type":"user","cwd":"/nonexistent/repo","message":{{"role":"user","content":{}}}}}"#, serde_json::to_string(text).unwrap())
    }

    fn roots(dir: &Path) -> Roots {
        Roots { claude: vec![dir.join("claude")], codex: vec![dir.join("codex")], codex_index: dir.join("codex/session_index.jsonl") }
    }

    #[test]
    fn titulo_claude_prioridad() {
        let d = tmp("prioridad");
        let p = d.join("claude/-nonexistent-repo");
        write(&p.join("s1.jsonl"), &[&user("hola"), r#"{"type":"ai-title","aiTitle":"generado"}"#]);
        write(&p.join("s1/custom-title.json"), &[r#"{"customTitle":"Mi título"}"#]);
        write(&p.join("s2.jsonl"), &[
            &user("hola"),
            r#"{"type":"ai-title","aiTitle":"primero"}"#,
            r#"{"type":"ai-title","aiTitle":"último"}"#,
        ]);
        let largo = "a".repeat(100);
        write(&p.join("s3.jsonl"), &[
            r#"{"type":"user","cwd":"/nonexistent/repo","message":{"role":"user","content":[{"type":"text","text":"<command-name>/clear</command-name>"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"x"}]}}"#,
            &user(&largo),
        ]);
        let s = discover(&roots(&d), &Store::open_in_memory().unwrap());
        let title = |id: &str| s.iter().find(|s| s.id == id).unwrap().title.clone();
        assert_eq!(title("s1"), "Mi título");
        assert_eq!(title("s2"), "último");
        assert_eq!(title("s3"), "a".repeat(60));
        assert!(s.iter().all(|s| s.agent == Agent::Claude && s.project == "repo"));
        assert_eq!(s[0].cwd, PathBuf::from("/nonexistent/repo"));
    }

    #[test]
    fn omite_subagentes() {
        let d = tmp("subagentes");
        write(&d.join("claude/-x/s1.jsonl"), &[&user("padre")]);
        write(&d.join("claude/-x/s1/subagents/agent-a.jsonl"), &[&user("hijo")]);
        write(&d.join("codex/2026/11/01/rollout-a.jsonl"), &[r#"{"type":"session_meta","payload":{"id":"cx-padre","cwd":"/nonexistent/p","source":"cli"}}"#]);
        write(&d.join("codex/2026/11/01/rollout-b.jsonl"), &[r#"{"type":"session_meta","payload":{"id":"cx-hijo","cwd":"/nonexistent/p","source":{"subagent":{"thread_spawn":{"parent_thread_id":"cx-padre"}}}}}"#]);
        let s = discover(&roots(&d), &Store::open_in_memory().unwrap());
        let mut ids: Vec<&str> = s.iter().map(|s| s.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["cx-padre", "s1"]);
    }

    #[test]
    fn titulo_codex_desde_index() {
        let d = tmp("codex");
        let meta = |id: &str| format!(r#"{{"timestamp":"2026-11-01T10:00:00Z","type":"session_meta","payload":{{"id":"{id}","cwd":"/nonexistent/proj-a","source":"vscode"}}}}"#);
        let msg = |t: &str| format!(r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"{t}"}}]}}}}"#);
        write(&d.join("codex/2026/11/01/rollout-1.jsonl"), &[&meta("c1"), &msg("ignorado")]);
        write(&d.join("codex/2026/11/01/rollout-2.jsonl"), &[&meta("c2"), &msg("<environment_context>x"), &msg("arregla el login")]);
        let z = d.join("codex/2026/11/02/rollout-3.jsonl.zst");
        fs::create_dir_all(z.parent().unwrap()).unwrap();
        fs::write(&z, zstd::encode_all([meta("c3"), msg("comprimido")].join("\n").as_bytes(), 3).unwrap()).unwrap();
        write(&d.join("codex/session_index.jsonl"), &[
            r#"{"id":"c1","thread_name":"Viejo","updated_at":"x"}"#,
            r#"{"id":"c1","thread_name":"Nuevo nombre","updated_at":"y"}"#,
        ]);
        let s = discover(&roots(&d), &Store::open_in_memory().unwrap());
        let title = |id: &str| s.iter().find(|s| s.id == id).unwrap().title.clone();
        assert_eq!(title("c1"), "Nuevo nombre");
        assert_eq!(title("c2"), "arregla el login");
        assert_eq!(title("c3"), "comprimido");
        assert!(s.iter().all(|s| s.agent == Agent::Codex && s.project == "proj-a"));
    }

    #[test]
    fn transcript_vacio_o_roto() {
        let d = tmp("roto");
        write(&d.join("claude/-x/vacio.jsonl"), &[]);
        write(&d.join("claude/-x/roto.jsonl"), &["{basura", "\u{0}\u{1}"]);
        write(&d.join("codex/2026/11/01/rollout-roto.jsonl"), &["{basura"]);
        let s = discover(&roots(&d), &Store::open_in_memory().unwrap());
        assert_eq!(s.len(), 2, "Claude sin cwd sigue listado; Codex sin session_meta no tiene id");
        assert!(s.iter().all(|s| s.title == "(sin título)"));
    }

    #[test]
    fn agrupa_por_proyecto_ordenado() {
        let d = tmp("grupos");
        let u = |cwd: &str, t: &str| format!(r#"{{"type":"user","cwd":"{cwd}","message":{{"role":"user","content":"{t}"}}}}"#);
        for (id, cwd, ago) in [("a1", "/nonexistent/a", 300), ("b1", "/nonexistent/b", 100), ("a2", "/nonexistent/a", 50)] {
            let p = d.join(format!("claude/-x/{id}.jsonl"));
            write(&p, &[&u(cwd, id)]);
            set_mtime(&p, ago);
        }
        let s = discover(&roots(&d), &Store::open_in_memory().unwrap());
        assert_eq!(s.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a2", "b1", "a1"]);
        let g = group_by_project(&s);
        assert_eq!(g.iter().map(|(p, v)| (p.as_str(), v.len())).collect::<Vec<_>>(), [("a", 2), ("b", 1)]);
    }

    #[test]
    fn usa_cache_de_titulo() {
        let d = tmp("cache");
        let p = d.join("claude/-x/s1.jsonl");
        write(&p, &[&user("original")]);
        let store = Store::open_in_memory().unwrap();
        store.put_title(&p, fs::metadata(&p).unwrap().len(), "cacheado");
        assert_eq!(discover(&roots(&d), &store)[0].title, "cacheado");
    }

    #[test]
    fn refresco_detecta_cambios() {
        let d = tmp("refresco");
        let p = d.join("claude/-x/s1.jsonl");
        write(&p, &[&user("primero")]);
        let store = Store::open_in_memory().unwrap();
        let mut disc = Discovery::default();
        assert_eq!(disc.refresh(&roots(&d), &store)[0].title, "primero");
        assert_eq!(disc.refresh(&roots(&d), &store)[0].title, "primero");
        write(&p, &[&user("primero"), r#"{"type":"ai-title","aiTitle":"renombrada"}"#]);
        write(&d.join("claude/-x/s2.jsonl"), &[&user("nueva")]);
        let s = disc.refresh(&roots(&d), &store);
        assert_eq!(s.len(), 2);
        assert!(s.iter().any(|s| s.title == "renombrada"));
        std::fs::remove_file(&p).unwrap();
        assert_eq!(disc.refresh(&roots(&d), &store).len(), 1, "un fichero borrado desaparece de la lista");
    }

    fn session(agent: Agent, cwd: &Path) -> Session {
        Session {
            agent,
            id: "id1".into(),
            cwd: cwd.into(),
            project: "p".into(),
            title: "t".into(),
            last_activity: SystemTime::now(),
            path: PathBuf::new(),
        }
    }

    #[test]
    fn resume_cwd_inexistente_es_error() {
        let err = resume_command(&session(Agent::Claude, Path::new("/nonexistent/borrado"))).unwrap_err();
        assert!(err.contains("/nonexistent/borrado"));
    }

    #[test]
    fn resume_codex() {
        let d = tmp("resume");
        assert_eq!(resume_command(&session(Agent::Codex, &d)).unwrap(), (d.clone(), vec!["codex".into(), "resume".into(), "id1".into()]));
        assert_eq!(resume_command(&session(Agent::Claude, &d)).unwrap().1, ["claude", "--resume", "id1"]);
    }
}
