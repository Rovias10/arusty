//! Sesiones locales de Claude Code y Codex para la barra lateral. Solo lee `~/.claude` y `~/.codex`.

use crate::store::Store;
use serde::Deserialize;
use serde_json::Value;
use stats::Agent;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const NO_TITLE: &str = "(sin título)";
const TITLE_CHARS: usize = 60;
/// La última línea `ai-title` se busca primero en este final del transcript.
const TAIL_BYTES: u64 = 256 * 1024;
/// Largo máximo de la vista previa del último mensaje del modelo.
pub const PREVIEW_CHARS: usize = 300;

#[derive(Clone, Debug)]
pub struct Session {
    pub agent: Agent,
    pub id: String,
    /// `cwd` con el que arrancó la sesión. `claude --resume` solo la encuentra desde ahí.
    pub cwd: PathBuf,
    pub project: String,
    pub title: String,
    pub last_activity: SystemTime,
    /// Caché de prompts de la última petición al modelo. Solo Claude Code; `None` si no hay respuestas.
    pub cache: Option<CacheInfo>,
    /// Último texto del modelo, en una línea y recortado a `PREVIEW_CHARS`.
    pub preview: Option<String>,
}

/// Estado de la caché de prompts de Anthropic para una sesión.
#[derive(Clone, Debug, PartialEq)]
pub struct CacheInfo {
    /// Hora de la última petición. Leer de la caché renueva su TTL.
    pub last_request: SystemTime,
    /// 1 h o 5 min, según la última escritura en caché (`cache_creation.ephemeral_*`).
    pub ttl: Duration,
    /// Tokens de contexto de la última petición: los que se reescriben si se reanuda con la caché caducada.
    pub context: u64,
    /// Modelo de la última petición (`claude-opus-5-5`…): fija el precio de leer y reescribir el contexto.
    pub model: String,
}

impl CacheInfo {
    /// Tiempo de caché que queda en `now`; `None` si ya caducó.
    pub fn remaining(&self, now: SystemTime) -> Option<Duration> {
        (self.last_request + self.ttl).duration_since(now).ok().filter(|d| !d.is_zero())
    }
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
        // Codex está escondido en Windows (`actions::codex_available`): sin sus carpetas, no sale ninguna de sus sesiones.
        let codex = if crate::actions::codex_available() { of(Agent::Codex) } else { vec![] };
        let codex_index = codex.first().and_then(|p| p.parent()).map_or_else(
            || PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".codex/session_index.jsonl"),
            |home| home.join("session_index.jsonl"),
        );
        Roots { claude: of(Agent::Claude), codex, codex_index }
    }
}

/// Todas las sesiones, de la más reciente a la más antigua.
#[cfg(test)]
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
        out.sort_by_key(|s| std::cmp::Reverse(s.last_activity));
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

/// Un id de sesión que se puede pasar a `claude --resume` o `codex resume`: `[A-Za-z0-9-]{1,64}` y empieza por letra
/// o número (Claude toma `--dangerously-skip-permissions` por una opción). Sale del nombre de un fichero o de un hook,
/// y en Windows `cmd.exe` ejecutaría lo que vaya tras un `&` al lanzar `claude.cmd`.
pub fn valid_session_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Directorio y comando para reanudar la sesión. Error si el directorio ya no existe o el id no es `valid_session_id`.
pub fn resume_command(s: &Session) -> Result<(PathBuf, Vec<String>), String> {
    if !valid_session_id(&s.id) {
        return Err(format!("El id de sesión «{}» no es válido: no se reanuda", s.id));
    }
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
    let (cache, preview) = claude_tail(path);
    Some(Session {
        cache,
        preview,
        agent: Agent::Claude,
        project: stats::resolve_project(&cwd.to_string_lossy()),
        id,
        cwd,
        title,
        last_activity: modified,
    })
}

/// Caché de la última petición y último texto del modelo, en un solo recorrido del final del transcript.
fn claude_tail(path: &Path) -> (Option<CacheInfo>, Option<String>) {
    let Some(tail) = read_tail(path) else { return (None, None) };
    let mut last: Option<(SystemTime, u64, String)> = None;
    let mut ttl = None;
    let mut cache_done = false;
    let mut preview = None;
    for line in tail.lines().rev().filter(|l| l.contains("\"type\":\"assistant\"")) {
        let wants_text = preview.is_none() && line.contains("\"type\":\"text\"");
        let wants_cache = !cache_done && line.contains("\"usage\"");
        if !wants_text && !wants_cache {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if wants_text {
            preview = model_text(&v["message"]["content"], "text");
        }
        let u = &v["message"]["usage"];
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let context = n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
        // `context == 0`: mensajes `<synthetic>`.
        if wants_cache && context > 0 {
            if last.is_none() {
                let ts = v["timestamp"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
                let model = v["message"]["model"].as_str().unwrap_or_default().to_string();
                last = ts.map(|ts| (SystemTime::from(ts), context, model));
                cache_done = last.is_none(); // sin hora no hay caché
            }
            if n("cache_creation_input_tokens") > 0 {
                let one_hour = u["cache_creation"]["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0) > 0;
                ttl = Some(Duration::from_secs(if one_hour { 3600 } else { 300 }));
                cache_done = true;
            }
        }
        if cache_done && preview.is_some() {
            break;
        }
    }
    let cache = last.map(|(last_request, context, model)| CacheInfo {
        last_request,
        ttl: ttl.unwrap_or(Duration::from_secs(300)),
        context,
        model,
    });
    (cache, preview)
}

/// Último bloque `kind` (`text` u `output_text`) de un `content`, en una línea y recortado.
fn model_text(content: &Value, kind: &str) -> Option<String> {
    let text = content.as_array()?.iter().rev().filter(|i| i["type"] == kind).find_map(|i| i["text"].as_str())?;
    let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    if let Some((cut, _)) = line.char_indices().nth(PREVIEW_CHARS) {
        line.truncate(cut);
        line.push('…');
    }
    Some(line)
}

/// Último mensaje del modelo en un rollout de Codex. Los `.zst` no se leen: habría que descomprimirlos enteros.
fn codex_preview(path: &Path) -> Option<String> {
    if path.extension().is_some_and(|e| e == "zst") {
        return None;
    }
    read_tail(path)?
        .lines()
        .rev()
        .filter(|l| l.contains("\"role\":\"assistant\"") && l.contains("\"output_text\""))
        .find_map(|l| {
            let v = serde_json::from_str::<Value>(l).ok()?;
            model_text(&v["payload"]["content"], "output_text").filter(|_| v["type"] == "response_item")
        })
}

fn read_tail(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut tail = vec![];
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES))).ok()?;
    f.read_to_end(&mut tail).ok()?;
    Some(String::from_utf8_lossy(&tail).into_owned())
}

/// Última línea `ai-title`: primero en los últimos `TAIL_BYTES`; si no aparece, en el fichero entero.
fn last_ai_title(path: &Path) -> Option<String> {
    let find = |text: &str| {
        text.lines()
            .rev()
            .filter(|l| l.contains("\"type\":\"ai-title\""))
            .find_map(|l| serde_json::from_str::<Value>(l).ok()?["aiTitle"].as_str().map(cut))
    };
    let len = std::fs::metadata(path).ok()?.len();
    if let Some(t) = find(&read_tail(path)?) {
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
    // El id va a `codex resume`: uno que no es `valid_session_id` no se lista.
    let id = p["id"].as_str().filter(|id| valid_session_id(id))?.to_string();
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
        cache: None,
        preview: codex_preview(path),
        agent: Agent::Codex,
        project: stats::resolve_project(&cwd.to_string_lossy()),
        id,
        cwd,
        title,
        last_activity: modified,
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
        let d = std::env::temp_dir().join(format!("arusty-sessions-{}-{name}", std::process::id()));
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
        // Por componentes: en Windows, `discover` da la ruta con `\` y la caché de títulos compara el texto de la ruta.
        let p = d.join("claude").join("-x").join("s1.jsonl");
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

    fn assistant(ts: &str, read: u64, write_1h: u64, write_5m: u64) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","cwd":"/nonexistent/repo","message":{{"id":"m","usage":{{"input_tokens":2,"cache_read_input_tokens":{read},"cache_creation_input_tokens":{},"cache_creation":{{"ephemeral_1h_input_tokens":{write_1h},"ephemeral_5m_input_tokens":{write_5m}}}}}}}}}"#,
            write_1h + write_5m
        )
    }

    #[test]
    fn cache_de_la_ultima_peticion() {
        let d = tmp("cache-info");
        let p = d.join("claude/-x/s1.jsonl");
        write(&p, &[
            &user("hola"),
            &assistant("2026-12-03T10:00:00Z", 0, 50_000, 0),
            &assistant("2026-12-03T10:20:00Z", 170_000, 0, 0),
            r#"{"type":"system","timestamp":"2026-12-03T10:21:00Z"}"#,
        ]);
        let s = &discover(&roots(&d), &Store::open_in_memory().unwrap())[0];
        let c = s.cache.as_ref().expect("una sesión con respuestas tiene caché");
        assert_eq!(c.ttl, Duration::from_secs(3600), "la última escritura en caché fue de 1 h");
        assert_eq!(c.context, 170_002);
        let at = |hms: &str| SystemTime::from(chrono::DateTime::parse_from_rfc3339(&format!("2026-12-03T{hms}Z")).unwrap());
        assert_eq!(c.last_request, at("10:20:00"));
        assert_eq!(c.remaining(at("10:50:00")), Some(Duration::from_secs(30 * 60)));
        assert_eq!(c.remaining(at("11:20:01")), None, "caducada");
    }

    #[test]
    fn cache_de_5_minutos_y_sin_respuestas() {
        let d = tmp("cache-5m");
        write(&d.join("claude/-x/s1.jsonl"), &[&assistant("2026-12-03T10:00:00Z", 0, 0, 900)]);
        write(&d.join("claude/-x/s2.jsonl"), &[&user("sin respuesta")]);
        let all = discover(&roots(&d), &Store::open_in_memory().unwrap());
        let get = |id: &str| all.iter().find(|s| s.id == id).unwrap().cache.clone();
        assert_eq!(get("s1").unwrap().ttl, Duration::from_secs(300));
        assert_eq!(get("s2"), None);
    }

    fn said(text: &str) -> String {
        format!(r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":{}}}]}}}}"#, serde_json::to_string(text).unwrap())
    }

    #[test]
    fn vista_previa_claude_es_el_ultimo_texto_del_modelo() {
        let d = tmp("preview");
        let tool = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash","input":{}}]}}"#;
        let largo = format!("inicio {}", "x".repeat(400));
        write(&d.join("claude/-x/s1.jsonl"), &[&user("hola"), &said("primero"), &said("Hecho.\n\n  Los  tests pasan."), tool, &user("gracias")]);
        write(&d.join("claude/-x/s2.jsonl"), &[&user("hola"), &said(&largo)]);
        write(&d.join("claude/-x/s3.jsonl"), &[&user("sin respuesta"), tool]);
        let all = discover(&roots(&d), &Store::open_in_memory().unwrap());
        let get = |id: &str| all.iter().find(|s| s.id == id).unwrap().preview.clone();
        assert_eq!(get("s1").as_deref(), Some("Hecho. Los tests pasan."), "en una línea y sin el tool_use posterior");
        let p2 = get("s2").unwrap();
        assert!(p2.starts_with("inicio x") && p2.ends_with('…'));
        assert_eq!(p2.chars().count(), PREVIEW_CHARS + 1);
        assert_eq!(get("s3"), None);
    }

    #[test]
    fn vista_previa_codex() {
        let d = tmp("preview-codex");
        let meta = r#"{"type":"session_meta","payload":{"id":"c1","cwd":"/nonexistent/p","source":"cli"}}"#;
        let msg = |role: &str, kind: &str, t: &str| format!(r#"{{"type":"response_item","payload":{{"type":"message","role":"{role}","content":[{{"type":"{kind}","text":"{t}"}}]}}}}"#);
        write(&d.join("codex/2026/11/01/rollout-1.jsonl"), &[meta, &msg("user", "input_text", "pide algo"), &msg("assistant", "output_text", "respuesta final"), &msg("user", "input_text", "otra")]);
        let s = &discover(&roots(&d), &Store::open_in_memory().unwrap())[0];
        assert_eq!(s.preview.as_deref(), Some("respuesta final"));
    }

    fn session(agent: Agent, cwd: &Path) -> Session {
        Session {
            agent,
            id: "id1".into(),
            cwd: cwd.into(),
            project: "p".into(),
            title: "t".into(),
            last_activity: SystemTime::now(),
            cache: None,
            preview: None,
        }
    }

    #[test]
    fn resume_cwd_inexistente_es_error() {
        let err = resume_command(&session(Agent::Claude, Path::new("/nonexistent/borrado"))).unwrap_err();
        assert!(err.contains("/nonexistent/borrado"));
    }

    /// Ids que `claude --resume` o `codex resume` tomarían por una opción (`claude --resume --version` lo demuestra).
    const OPCIONES: [&str; 4] = ["--dangerously-skip-permissions", "-x", "-", "--"];

    #[test]
    fn un_id_que_empieza_por_guion_no_vale() {
        for id in OPCIONES.into_iter().chain(["x&calc", "s1 --x", "ñ", "", &"a".repeat(65)]) {
            assert!(!valid_session_id(id), "{id:?}");
        }
        for id in ["4f1c2a9e-7b3d-4e1a-9c2f-0123456789ab", "s1", "a-", "0-x", &"a".repeat(64)] {
            assert!(valid_session_id(id), "{id:?}");
        }
    }

    #[test]
    fn no_reanuda_un_id_invalido() {
        let d = tmp("resume-invalido");
        for id in OPCIONES {
            for agent in [Agent::Claude, Agent::Codex] {
                let s = Session { id: id.into(), ..session(agent, &d) };
                assert!(resume_command(&s).unwrap_err().contains("no es válido"), "{agent:?} {id:?}");
            }
        }
    }

    #[test]
    fn no_lista_sesiones_de_codex_con_un_id_invalido() {
        let d = tmp("codex-invalido");
        let meta = |id: &str| format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/nonexistent/p","source":"cli"}}}}"#);
        write(&d.join("codex/2026/11/01/rollout-a.jsonl"), &[&meta("cx-bueno")]);
        write(&d.join("codex/2026/11/01/rollout-b.jsonl"), &[&meta("--dangerously-skip-permissions")]);
        write(&d.join("codex/2026/11/01/rollout-c.jsonl"), &[&meta("-x")]);
        write(&d.join("codex/2026/11/01/rollout-d.jsonl"), &[&meta("x&calc")]);
        let s = discover(&roots(&d), &Store::open_in_memory().unwrap());
        assert_eq!(s.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["cx-bueno"]);
    }

    #[test]
    fn resume_codex() {
        let d = tmp("resume");
        assert_eq!(resume_command(&session(Agent::Codex, &d)).unwrap(), (d.clone(), vec!["codex".into(), "resume".into(), "id1".into()]));
        assert_eq!(resume_command(&session(Agent::Claude, &d)).unwrap().1, ["claude", "--resume", "id1"]);
    }
}
