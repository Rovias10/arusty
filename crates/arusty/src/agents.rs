//! Subagentes de una sesión de Claude Code o de Codex, para el mapa de agentes.
//! Solo lee `~/.claude` y `~/.codex`. `watch` los relee en un hilo aparte mientras el mapa está abierto.

use crate::savings;
use crate::sessions::Roots;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime};

/// Sin terminar y con escrituras más recientes que esto: el agente sigue trabajando.
pub const ACTIVE: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Done,
    Working,
    Idle,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.output
    }
}

/// Un carril del mapa: la sesión principal (índice 0) o un subagente.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub id: String,
    /// Índice del padre en la lista; `None` solo en la sesión principal.
    pub parent: Option<usize>,
    pub depth: usize,
    /// `agentType` en Claude Code y `agent_role` en Codex.
    pub kind: String,
    pub description: String,
    /// Primera petición del usuario: el encargo del subagente.
    pub task: String,
    pub model: String,
    /// Milisegundos Unix del primer y del último `timestamp`.
    pub start: i64,
    pub end: i64,
    pub tokens: Tokens,
    pub tools: usize,
    pub status: Status,
    /// Coste estimado a precio de lista (`savings::turn_cost`); `None` si alguna petición es de un modelo sin precio.
    pub usd: Option<f64>,
    /// Peticiones que reescribieron más de la mitad del contexto tras una pausa de más de `COLD_PAUSE`:
    /// el agente se reanudó con la caché caducada.
    pub cold: usize,
}

/// TTL de la caché de los subagentes: una pausa más larga la deja caducada.
pub const COLD_PAUSE: i64 = 5 * 60 * 1000;

/// Coste total de la sesión y la parte de los subagentes (0 a 1). `None` si no hay precio de algún carril.
pub fn cost_split(runs: &[Run]) -> Option<(f64, f64)> {
    let total: f64 = runs.iter().map(|r| r.usd).sum::<Option<f64>>()?;
    let subs: f64 = runs.iter().skip(1).filter_map(|r| r.usd).sum();
    Some((total, if total > 0.0 { subs / total } else { 0.0 }))
}

pub fn status(finished: bool, modified: SystemTime, now: SystemTime) -> Status {
    match now.duration_since(modified) {
        _ if finished => Status::Done,
        Ok(d) if d >= ACTIVE => Status::Idle,
        _ => Status::Working,
    }
}

/// Máximo de carriles que se solapan en el tiempo.
pub fn max_concurrent(runs: &[Run]) -> usize {
    // Un final cuenta antes que un inicio en el mismo instante: `(t, -1)` se ordena antes que `(t, 1)`.
    let mut edges: Vec<(i64, i32)> = runs.iter().flat_map(|r| [(r.start, 1), (r.end, -1)]).collect();
    edges.sort_unstable();
    let mut open = 0;
    let mut max = 0;
    for (_, d) in edges {
        open += d;
        max = max.max(open);
    }
    max as usize
}

const REFRESH: Duration = Duration::from_secs(2);

/// Carriles que llegan del hilo lector. Al soltarlo, el hilo termina en su siguiente vuelta.
pub struct Feed {
    pub rx: mpsc::Receiver<Vec<Run>>,
    alive: Arc<AtomicBool>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

/// Lee la sesión en un hilo aparte cada `REFRESH` y envía los carriles cuando cambian. `wake` avisa a la interfaz.
pub fn watch(session: String, wake: impl Fn() + Send + 'static) -> Feed {
    let (tx, rx) = mpsc::channel();
    let alive = Arc::new(AtomicBool::new(true));
    let flag = alive.clone();
    std::thread::spawn(move || {
        let roots = Roots::default_for_home();
        let mut loader = Loader::default();
        let mut last = None;
        while flag.load(Ordering::Relaxed) {
            let runs = loader.load(&roots, &session, SystemTime::now());
            if last.as_ref() != Some(&runs) {
                last = Some(runs.clone());
                if tx.send(runs).is_err() {
                    return;
                }
                wake();
            }
            std::thread::sleep(REFRESH);
        }
    });
    Feed { rx, alive }
}

/// Lo leído de un transcript. Claude Code se lee por incrementos desde `offset`; Codex, entero.
#[derive(Clone, Default)]
struct Parsed {
    size: u64,
    modified: Option<SystemTime>,
    offset: u64,
    start: Option<i64>,
    end: Option<i64>,
    model: String,
    /// `message.id:requestId` → tokens y coste. Una respuesta sale en varias líneas: gana la de mayor `output`.
    usage: HashMap<String, (Tokens, f64)>,
    /// Respuestas sin clave de deduplicación.
    loose: Tokens,
    loose_usd: f64,
    /// Alguna petición sin precio: el coste del carril es `None`.
    unpriced: bool,
    /// `timestamp` de la última respuesta, para medir la pausa antes de la siguiente.
    last_request: Option<i64>,
    cold: usize,
    tool_ids: HashSet<String>,
    tool_count: usize,
    task: Option<String>,
    /// Codex: el último evento de turno fue `task_complete`.
    finished: bool,
}

impl Parsed {
    fn stamp(&mut self, ts: i64) {
        self.start = Some(self.start.map_or(ts, |s| s.min(ts)));
        self.end = Some(self.end.map_or(ts, |e| e.max(ts)));
    }

    fn add(&mut self, key: Option<String>, t: Tokens, usd: Option<f64>) {
        self.unpriced |= usd.is_none();
        let usd = usd.unwrap_or(0.0);
        match key {
            Some(k) => {
                let slot = self.usage.entry(k).or_default();
                if t.output >= slot.0.output {
                    *slot = (t, usd);
                }
            }
            None => {
                self.loose = sum(&self.loose, &t);
                self.loose_usd += usd;
            }
        }
    }

    fn tokens(&self) -> Tokens {
        self.usage.values().fold(self.loose.clone(), |acc, (t, _)| sum(&acc, t))
    }

    fn usd(&self) -> Option<f64> {
        (!self.unpriced).then(|| self.loose_usd + self.usage.values().map(|(_, c)| c).sum::<f64>())
    }
}

fn sum(a: &Tokens, b: &Tokens) -> Tokens {
    Tokens {
        input: a.input + b.input,
        cache_read: a.cache_read + b.cache_read,
        cache_write: a.cache_write + b.cache_write,
        output: a.output + b.output,
    }
}

/// `session_meta` de un rollout de Codex.
#[derive(Clone)]
pub(crate) struct CodexMeta {
    pub(crate) id: String,
    pub(crate) parent: Option<String>,
    nickname: String,
    path: String,
    role: Option<String>,
}

/// Guarda lo leído de cada fichero. Solo relee los que cambian de tamaño o de fecha de modificación.
#[derive(Default)]
pub struct Loader {
    files: HashMap<PathBuf, Parsed>,
    /// `session_meta` de cada rollout de Codex; no cambia nunca.
    codex_meta: HashMap<PathBuf, Option<CodexMeta>>,
}

/// Un carril antes de ordenarlo.
struct Node {
    run: Run,
    /// Índice del padre en la lista de nodos.
    parent: usize,
}

impl Loader {
    /// Carriles de la sesión `session`, padres antes que hijos y hermanos por hora de inicio.
    /// Lista vacía si no encuentra la sesión.
    pub fn load(&mut self, roots: &Roots, session: &str, now: SystemTime) -> Vec<Run> {
        match claude_path(roots, session) {
            Some(path) => self.claude(&path, session, now),
            None => self.codex(roots, session, now),
        }
    }

    fn claude(&mut self, path: &Path, session: &str, now: SystemTime) -> Vec<Run> {
        let Some(main) = self.read(path, read_claude) else { return vec![] };
        let mut nodes = vec![Node { run: run_of(session, &main, now, false), parent: 0 }];
        // Qué carril lanzó cada `tool_use`, para encontrar el padre de los anidados.
        let mut owner: HashMap<String, usize> = main.tool_ids.iter().map(|t| (t.clone(), 0)).collect();
        let mut spawned_by: Vec<Option<String>> = vec![None];
        let sub = path.with_extension("").join("subagents");
        let mut metas: Vec<PathBuf> = read_dir(&sub).filter(|p| p.to_string_lossy().ends_with(".meta.json")).collect();
        metas.sort();
        for meta_path in metas {
            let Some(meta) = std::fs::read_to_string(&meta_path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
                continue;
            };
            let name = meta_path.file_name().unwrap_or_default().to_string_lossy().replace(".meta.json", "");
            let Some(p) = self.read(&sub.join(format!("{name}.jsonl")), read_claude) else { continue };
            let mut run = run_of(name.trim_start_matches("agent-"), &p, now, meta["finished"].as_bool() == Some(true));
            run.kind = meta["agentType"].as_str().unwrap_or("agente").to_string();
            run.description = meta["description"].as_str().unwrap_or("").to_string();
            for t in &p.tool_ids {
                owner.insert(t.clone(), nodes.len());
            }
            let nested = meta["spawnDepth"].as_u64().unwrap_or(1) > 1;
            spawned_by.push(meta["toolUseId"].as_str().filter(|_| nested).map(String::from));
            nodes.push(Node { run, parent: 0 });
        }
        // Con `spawnDepth > 1`, el padre es el subagente cuyo transcript tiene el `tool_use`; si no, la sesión.
        for (n, key) in nodes.iter_mut().zip(&spawned_by) {
            n.parent = key.as_ref().and_then(|k| owner.get(k)).copied().unwrap_or(0);
        }
        order(nodes)
    }

    fn codex(&mut self, roots: &Roots, session: &str, now: SystemTime) -> Vec<Run> {
        let mut paths = vec![];
        for root in &roots.codex {
            stats::walk(root, &mut |p| {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) {
                    paths.push(p.to_path_buf());
                }
            });
        }
        paths.sort();
        let metas: Vec<(PathBuf, CodexMeta)> = paths
            .into_iter()
            .filter_map(|p| {
                let m = self.codex_meta.entry(p.clone()).or_insert_with(|| codex_meta(&p)).clone()?;
                Some((p, m))
            })
            .collect();
        let Some((main_path, _)) = metas.iter().find(|(_, m)| m.id == session) else { return vec![] };
        let Some(main) = self.read(main_path, read_codex) else { return vec![] };
        let mut nodes = vec![Node { run: run_of(session, &main, now, false), parent: 0 }];
        // Recorre en anchura: cada subagente apunta a su padre con `parent_thread_id`.
        let mut i = 0;
        while i < nodes.len() {
            let parent = nodes[i].run.id.clone();
            for (path, m) in metas.iter().filter(|(_, m)| m.parent.as_deref() == Some(parent.as_str())) {
                let Some(p) = self.read(path, read_codex) else { continue };
                let mut run = run_of(&m.id, &p, now, p.finished);
                run.kind = m.role.clone().unwrap_or_else(|| "subagente".into());
                run.description = m.nickname.clone();
                if run.task.is_empty() {
                    run.task = m.path.clone();
                }
                nodes.push(Node { run, parent: i });
            }
            i += 1;
        }
        order(nodes)
    }

    /// Lo leído de `path`, releyendo con `parse` solo si cambió. `None` si el fichero no existe.
    fn read(&mut self, path: &Path, parse: fn(&Path, &mut Parsed)) -> Option<Parsed> {
        let m = std::fs::metadata(path).ok()?;
        let (size, modified) = (m.len(), m.modified().ok()?);
        let p = self.files.entry(path.to_path_buf()).or_default();
        if p.size != size || p.modified != Some(modified) {
            if size < p.size {
                *p = Parsed::default();
            }
            parse(path, p);
            p.size = size;
            p.modified = Some(modified);
        }
        Some(p.clone())
    }
}

fn run_of(id: &str, p: &Parsed, now: SystemTime, finished: bool) -> Run {
    let modified = p.modified.unwrap_or(now);
    let start = p.start.unwrap_or_else(|| modified.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64));
    Run {
        id: id.to_string(),
        parent: None,
        depth: 0,
        kind: String::new(),
        description: String::new(),
        task: p.task.clone().unwrap_or_default(),
        model: p.model.clone(),
        start,
        end: p.end.unwrap_or(start),
        tokens: p.tokens(),
        tools: p.tool_count,
        status: status(finished, modified, now),
        usd: p.usd(),
        cold: p.cold,
    }
}

/// Ordena en profundidad: cada padre seguido de sus hijos, los hermanos por hora de inicio.
fn order(nodes: Vec<Node>) -> Vec<Run> {
    let mut children: Vec<Vec<usize>> = vec![vec![]; nodes.len()];
    for (i, n) in nodes.iter().enumerate().skip(1) {
        children[n.parent].push(i);
    }
    for c in &mut children {
        c.sort_by_key(|&i| (nodes[i].run.start, i));
    }
    let mut out: Vec<Run> = Vec::with_capacity(nodes.len());
    // Pila de (nodo, índice del padre en `out`, profundidad).
    let mut stack = vec![(0, None, 0)];
    while let Some((i, parent, depth)) = stack.pop() {
        let at = out.len();
        out.push(Run { parent, depth, ..nodes[i].run.clone() });
        stack.extend(children[i].iter().rev().map(|&c| (c, Some(at), depth + 1)));
    }
    out
}

/// `<raíz>/<cwd codificado>/<sesión>.jsonl` de una sesión de Claude Code.
fn claude_path(roots: &Roots, session: &str) -> Option<PathBuf> {
    let file = format!("{session}.jsonl");
    roots.claude.iter().flat_map(|r| read_dir(r)).map(|d| d.join(&file)).find(|p| p.is_file())
}

/// Busca el transcript de una sesión. Guarda el `session_meta` de cada rollout de Codex ya leído:
/// con reintentos, solo se abren los ficheros nuevos.
#[derive(Default)]
pub struct Finder {
    codex_meta: HashMap<PathBuf, CodexMeta>,
}

impl Finder {
    /// Transcript de la sesión `session` y el agente al que pertenece. Claude Code, por su nombre de fichero;
    /// Codex, el rollout cuyo `session_meta` tiene ese id (se miran antes los que lo llevan en el nombre).
    pub fn find(&mut self, roots: &Roots, session: &str) -> Option<(stats::Agent, PathBuf)> {
        if let Some(path) = claude_path(roots, session) {
            return Some((stats::Agent::Claude, path));
        }
        let mut paths = vec![];
        for root in &roots.codex {
            stats::walk(root, &mut |p| {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) {
                    paths.push(p.to_path_buf());
                }
            });
        }
        paths.sort_by_key(|p| !p.to_string_lossy().contains(session));
        paths.into_iter().find_map(|p| {
            // Solo se guarda un `session_meta` leído: un rollout recién creado puede no tener aún su primera línea.
            if !self.codex_meta.contains_key(&p) {
                let m = codex_meta(&p)?;
                self.codex_meta.insert(p.clone(), m);
            }
            (self.codex_meta[&p].id == session).then_some((stats::Agent::Codex, p))
        })
    }
}

fn read_dir(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
}

/// Llama a `f` con cada línea completa desde `offset` mientras devuelva `true`, y devuelve el offset
/// tras la última línea leída. Un `.zst` se descomprime siempre desde el principio.
pub(crate) fn read_lines(path: &Path, offset: u64, mut f: impl FnMut(&str) -> bool) -> u64 {
    let Ok(mut file) = File::open(path) else { return offset };
    let mut reader: Box<dyn BufRead> = if path.extension().is_some_and(|e| e == "zst") {
        match zstd::Decoder::new(file) {
            Ok(d) => Box::new(BufReader::new(d)),
            Err(_) => return offset,
        }
    } else {
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return offset;
        }
        Box::new(BufReader::with_capacity(1 << 16, file))
    };
    let mut pos = offset;
    let mut buf = vec![];
    loop {
        buf.clear();
        // Una línea sin `\n` final está a medio escribir: se leerá entera la próxima vez.
        match reader.read_until(b'\n', &mut buf) {
            Ok(n) if buf.ends_with(b"\n") => {
                pos += n as u64;
                if !f(&String::from_utf8_lossy(&buf)) {
                    return pos;
                }
            }
            _ => return pos,
        }
    }
}

/// Primer `"timestamp":"…"` de la línea en milisegundos Unix, sin parsear el JSON entero.
fn line_ts(line: &str) -> Option<i64> {
    const KEY: &str = "\"timestamp\":\"";
    let rest = &line[line.find(KEY)? + KEY.len()..];
    chrono::DateTime::parse_from_rfc3339(&rest[..rest.find('"')?]).ok().map(|d| d.timestamp_millis())
}

/// El encargo se guarda recortado: la tarjeta del mapa no enseña más.
const TASK_CHARS: usize = 600;

/// Primer texto que no sea una etiqueta interna (`<command-name>`…) ni las instrucciones de `AGENTS.md`.
fn first_text(content: &Value) -> Option<String> {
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
        .map(|t| t.chars().take(TASK_CHARS).collect())
}

fn read_claude(path: &Path, p: &mut Parsed) {
    p.offset = read_lines(path, p.offset, |line| {
        let ts = line_ts(line);
        if let Some(ts) = ts {
            p.stamp(ts);
        }
        // Solo se parsean las respuestas y, hasta encontrar el encargo, las líneas del usuario.
        let wanted = line.contains("\"type\":\"assistant\"") || (p.task.is_none() && line.contains("\"type\":\"user\""));
        if !wanted {
            return true;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { return true };
        let msg = &v["message"];
        if v["type"] == "user" {
            p.task = first_text(&msg["content"]);
            return true;
        }
        if v["type"] != "assistant" {
            return true;
        }
        for block in msg["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
            if let Some(id) = block["id"].as_str()
                && p.tool_ids.insert(id.to_string())
            {
                p.tool_count += 1;
            }
        }
        let u = &msg["usage"];
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let t = Tokens {
            input: n("input_tokens"),
            cache_read: n("cache_read_input_tokens"),
            cache_write: n("cache_creation_input_tokens"),
            output: n("output_tokens"),
        };
        // Los mensajes `<synthetic>` llegan con todo a cero.
        if t.total() == 0 {
            return true;
        }
        if let Some(m) = msg["model"].as_str() {
            p.model = m.to_string();
        }
        let key = msg["id"].as_str().zip(v["requestId"].as_str()).map(|(m, r)| format!("{m}:{r}"));
        // Una respuesta nueva que reescribe más de la mitad del contexto tras una pausa larga: caché caducada.
        if key.as_ref().is_none_or(|k| !p.usage.contains_key(k)) {
            let pause = ts.zip(p.last_request).map_or(0, |(now, before)| now - before);
            if pause > COLD_PAUSE && t.cache_write * 2 > t.input + t.cache_read + t.cache_write {
                p.cold += 1;
            }
        }
        if ts.is_some() {
            p.last_request = ts;
        }
        let w1h = u["cache_creation"]["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0);
        let usd = request_cost(&p.model, &t, w1h);
        p.add(key, t, usd);
        true
    });
}

/// Los tokens salen de `stats` (deduplicados y con la caché restada de `input`); el resto, de una pasada aparte.
fn read_codex(path: &Path, p: &mut Parsed) {
    *p = Parsed::default();
    if let Ok(data) = stats::parse_codex_file(path) {
        for r in stats::dedup(data.records) {
            p.model.clone_from(&r.model);
            let t = Tokens { input: r.input, cache_read: r.cache_read, cache_write: r.cache_write, output: r.output };
            let usd = request_cost(&r.model, &t, 0);
            p.add(None, t, usd);
        }
    }
    read_lines(path, 0, |line| {
        if let Some(ts) = line_ts(line) {
            p.stamp(ts);
        }
        if ["function_call", "custom_tool_call", "local_shell_call"].iter().any(|k| line.contains(&format!("\"type\":\"{k}\""))) {
            p.tool_count += 1;
        } else if line.contains("\"type\":\"task_complete\"") {
            p.finished = true;
        } else if line.contains("\"type\":\"task_started\"") {
            p.finished = false;
        } else if p.task.is_none() && line.contains("\"role\":\"user\"") {
            p.task = serde_json::from_str::<Value>(line).ok().and_then(|v| first_text(&v["payload"]["content"]));
        }
        true
    });
}

/// Coste de una petición con `w1h` de sus `cache_write` escritos a 1 h y el resto a 5 min. `None` sin precio.
fn request_cost(model: &str, t: &Tokens, w1h: u64) -> Option<f64> {
    let price = savings::price(model)?;
    let w1h = w1h.min(t.cache_write);
    let totals = stats::Totals { input: t.input, cache_read: t.cache_read, cache_write: t.cache_write - w1h, output: t.output, ..Default::default() };
    Some(savings::turn_cost(&totals, Duration::from_secs(300), price) + savings::rewrite_cost(w1h, Duration::from_secs(3600), price))
}

/// `session_meta` de la primera línea del rollout.
pub(crate) fn codex_meta(path: &Path) -> Option<CodexMeta> {
    let mut first = None;
    read_lines(path, 0, |l| {
        first = serde_json::from_str::<Value>(l).ok();
        false
    });
    let v = first.filter(|v| v["type"] == "session_meta")?;
    let p = &v["payload"];
    let spawn = &p["source"]["subagent"]["thread_spawn"];
    Some(CodexMeta {
        id: p["id"].as_str()?.to_string(),
        parent: spawn["parent_thread_id"].as_str().map(String::from),
        nickname: spawn["agent_nickname"].as_str().unwrap_or("").to_string(),
        path: spawn["agent_path"].as_str().unwrap_or("").to_string(),
        role: spawn["agent_role"].as_str().map(String::from),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("arusty-agents-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(path: &Path, lines: &[String]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    fn set_mtime(path: &Path, secs_ago: u64) {
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(secs_ago)).unwrap();
    }

    fn roots(dir: &Path) -> Roots {
        Roots { claude: vec![dir.join("claude")], codex: vec![dir.join("codex")], codex_index: dir.join("codex/session_index.jsonl") }
    }

    fn user(ts: &str, text: &str) -> String {
        format!(r#"{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":{}}}}}"#, serde_json::to_string(text).unwrap())
    }

    /// Una línea de respuesta con un bloque; `tool` añade un `tool_use` con ese id.
    fn assistant(ts: &str, msg: &str, req: &str, output: u64, tool: Option<&str>) -> String {
        let block = match tool {
            Some(id) => format!(r#"{{"type":"tool_use","id":"{id}","name":"Bash","input":{{}}}}"#),
            None => r#"{"type":"text","text":"hola"}"#.to_string(),
        };
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"{req}","message":{{"id":"{msg}","model":"claude-opus-5-5","content":[{block}],"usage":{{"input_tokens":10,"cache_read_input_tokens":100,"cache_creation_input_tokens":1000,"output_tokens":{output}}}}}}}"#
        )
    }

    fn ms(ts: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(ts).unwrap().timestamp_millis()
    }

    #[test]
    fn subagentes_de_claude_con_anidados() {
        let d = tmp("claude");
        let dir = d.join("claude/-x");
        write(&dir.join("s1.jsonl"), &[
            user("2026-12-03T10:00:00Z", "<command-name>/clear</command-name>"),
            user("2026-12-03T10:00:01Z", "haz la entrega"),
            assistant("2026-12-03T10:00:05Z", "m1", "r1", 5, Some("toolu_A")),
            assistant("2026-12-03T10:00:06Z", "m1", "r1", 7, Some("toolu_B")),
            r#"{"type":"system","timestamp":"2026-12-03T11:00:00Z"}"#.to_string(),
        ]);
        let sub = dir.join("s1/subagents");
        write(&sub.join("agent-a.jsonl"), &[
            user("2026-12-03T10:01:00Z", "Revisa los commits"),
            assistant("2026-12-03T10:02:00Z", "m2", "r2", 3, Some("toolu_C")),
            assistant("2026-12-03T10:03:00Z", "m3", "r3", 4, Some("toolu_D")),
            assistant("2026-12-03T10:03:00Z", "m3", "r3", 4, None),
        ]);
        fs::write(sub.join("agent-a.meta.json"), r#"{"agentType":"code-reviewer","description":"Revisar G10","toolUseId":"toolu_A","spawnDepth":1,"finished":true}"#).unwrap();
        write(&sub.join("agent-b.jsonl"), &[user("2026-12-03T10:02:30Z", "Mira un fichero"), assistant("2026-12-03T10:04:00Z", "m4", "r4", 1, None)]);
        fs::write(sub.join("agent-b.meta.json"), r#"{"agentType":"Explore","description":"Buscar","toolUseId":"toolu_D","spawnDepth":2}"#).unwrap();
        write(&sub.join("agent-c.jsonl"), &[user("2026-12-03T10:00:30Z", "Planea"), assistant("2026-12-03T10:05:00Z", "m5", "r5", 1, None)]);
        fs::write(sub.join("agent-c.meta.json"), r#"{"agentType":"Plan","description":"Planear","toolUseId":"toolu_B","spawnDepth":1}"#).unwrap();
        set_mtime(&sub.join("agent-c.jsonl"), 600);

        let runs = Loader::default().load(&roots(&d), "s1", SystemTime::now());
        let ids: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["s1", "c", "a", "b"], "hermanos por hora de inicio, hijos tras su padre");
        let main = &runs[0];
        assert_eq!((main.parent, main.depth), (None, 0));
        assert_eq!(main.task, "haz la entrega");
        assert_eq!((main.start, main.end), (ms("2026-12-03T10:00:00Z"), ms("2026-12-03T11:00:00Z")));
        assert_eq!(main.tokens, Tokens { input: 10, cache_read: 100, cache_write: 1000, output: 7 }, "deduplica por message.id + requestId");
        assert_eq!(main.tools, 2);
        assert_eq!(main.status, Status::Working, "la sesión acaba de escribirse");

        let a = &runs[2];
        assert_eq!((a.kind.as_str(), a.description.as_str(), a.task.as_str()), ("code-reviewer", "Revisar G10", "Revisa los commits"));
        assert_eq!((a.parent, a.depth, a.tools, a.status), (Some(0), 1, 2, Status::Done));
        assert_eq!(a.tokens.output, 3 + 4);
        assert_eq!(a.model, "claude-opus-5-5");
        let b = &runs[3];
        assert_eq!((b.parent, b.depth, b.status), (Some(2), 2, Status::Working), "su toolUseId está en el transcript de a");
        assert_eq!(runs[1].status, Status::Idle, "sin terminar y sin escribir hace 10 min");
    }

    #[test]
    fn relee_solo_lo_nuevo() {
        let d = tmp("incremental");
        let p = d.join("claude/-x/s1.jsonl");
        write(&p, &[user("2026-12-03T10:00:00Z", "hola"), assistant("2026-12-03T10:00:05Z", "m1", "r1", 5, None)]);
        let mut loader = Loader::default();
        assert_eq!(loader.load(&roots(&d), "s1", SystemTime::now())[0].tokens.output, 5);
        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        use std::io::Write;
        writeln!(f, "{}", assistant("2026-12-03T10:00:09Z", "m1", "r1", 9, None)).unwrap();
        writeln!(f, "{}", assistant("2026-12-03T10:01:00Z", "m2", "r2", 1, None)).unwrap();
        // Una línea a medio escribir no se cuenta hasta que llegue entera.
        write!(f, r#"{{"type":"assistant","timestamp":"2026-12-03T10:02"#).unwrap();
        drop(f);
        let runs = loader.load(&roots(&d), "s1", SystemTime::now());
        assert_eq!(runs[0].tokens.output, 9 + 1, "la copia repetida de m1 se queda con el mayor output");
        assert_eq!(runs[0].end, ms("2026-12-03T10:01:00Z"));
    }

    #[test]
    fn subagentes_de_codex() {
        let d = tmp("codex");
        let meta = |id: &str, spawn: &str| {
            format!(r#"{{"timestamp":"2026-11-09T15:00:00Z","type":"session_meta","payload":{{"id":"{id}","cwd":"/nonexistent/p","source":{spawn}}}}}"#)
        };
        let child = |id: &str, parent: &str, nick: &str| {
            meta(id, &format!(r#"{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{parent}","depth":1,"agent_path":"/root/{nick}","agent_nickname":"{nick}","agent_role":null}}}}}}"#))
        };
        let usage = |ts: &str, resp: &str, out: u64| {
            format!(r#"{{"timestamp":"{ts}","type":"token_usage_record","payload":{{"response_id":"{resp}","usage":{{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":{out}}}}}}}"#)
        };
        let call = |ts: &str| format!(r#"{{"timestamp":"{ts}","type":"response_item","payload":{{"type":"function_call","name":"shell"}}}}"#);
        let done = |ts: &str| format!(r#"{{"timestamp":"{ts}","type":"event_msg","payload":{{"type":"task_complete"}}}}"#);
        let day = d.join("codex/2026/11/09");
        write(&day.join("rollout-1.jsonl"), &[meta("root", r#""cli""#), usage("2026-11-09T15:10:00Z", "x1", 5)]);
        write(&day.join("rollout-2.jsonl"), &[
            child("hijo", "root", "Arendt"),
            call("2026-11-09T15:01:00Z"),
            call("2026-11-09T15:02:00Z"),
            usage("2026-11-09T15:03:00Z", "x2", 7),
            done("2026-11-09T15:04:00Z"),
        ]);
        write(&day.join("rollout-3.jsonl"), &[child("nieto", "hijo", "Kant"), usage("2026-11-09T15:02:00Z", "x3", 1)]);
        write(&day.join("rollout-4.jsonl"), &[child("ajeno", "otro", "Hume")]);
        set_mtime(&day.join("rollout-3.jsonl"), 600);

        let runs = Loader::default().load(&roots(&d), "root", SystemTime::now());
        let ids: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["root", "hijo", "nieto"]);
        let hijo = &runs[1];
        assert_eq!((hijo.parent, hijo.depth, hijo.tools, hijo.status), (Some(0), 1, 2, Status::Done));
        assert_eq!(hijo.description, "Arendt");
        assert_eq!(hijo.task, "/root/Arendt", "Codex cifra el encargo: queda la ruta del agente");
        assert_eq!(hijo.tokens, Tokens { input: 60, cache_read: 40, cache_write: 0, output: 7 });
        assert_eq!((hijo.start, hijo.end), (ms("2026-11-09T15:00:00Z"), ms("2026-11-09T15:04:00Z")));
        assert_eq!((runs[2].parent, runs[2].depth, runs[2].status), (Some(1), 2, Status::Idle));
    }

    /// Una respuesta con los tokens dados (`w1h` de los `write` son de 1 h).
    fn usage_line(ts: &str, msg: &str, model: &str, read: u64, write: u64, w1h: u64) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r{msg}","message":{{"id":"{msg}","model":"{model}","content":[],"usage":{{"input_tokens":0,"cache_read_input_tokens":{read},"cache_creation_input_tokens":{write},"cache_creation":{{"ephemeral_5m_input_tokens":{},"ephemeral_1h_input_tokens":{w1h}}},"output_tokens":1}}}}}}"#,
            write - w1h
        )
    }

    #[test]
    fn coste_y_reanudado_en_frio() {
        let d = tmp("coste");
        let dir = d.join("claude/-x");
        // Principal: 1 M escritos a 1 h en Opus (8 $) y 1 M leídos (0,20 $).
        write(&dir.join("s1.jsonl"), &[
            usage_line("2026-12-03T10:00:00Z", "m1", "claude-opus-5-5", 0, 1_000_000, 1_000_000),
            usage_line("2026-12-03T10:00:10Z", "m2", "claude-opus-5-5", 1_000_000, 0, 0),
        ]);
        let sub = dir.join("s1/subagents");
        // Subagente en Sonnet: arranca (escribe todo, sin pausa previa), lee a los 2 min y, tras 15 min, reescribe todo.
        write(&sub.join("agent-a.jsonl"), &[
            usage_line("2026-12-03T10:01:00Z", "a1", "claude-sonnet-5-5", 0, 1_000_000, 0),
            usage_line("2026-12-03T10:03:00Z", "a2", "claude-sonnet-5-5", 1_000_000, 0, 0),
            usage_line("2026-12-03T10:18:00Z", "a3", "claude-sonnet-5-5", 0, 1_000_000, 0),
        ]);
        fs::write(sub.join("agent-a.meta.json"), r#"{"agentType":"general-purpose","finished":true}"#).unwrap();
        let runs = Loader::default().load(&roots(&d), "s1", SystemTime::now());
        // Cada respuesta lleva 1 token de salida: 20 $/M en Opus y 10 $/M en Sonnet.
        let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 1e-9);
        assert!(close(runs[0].usd, 8.2 + 2.0 * 20e-6), "{:?}", runs[0].usd);
        assert_eq!(runs[0].cold, 0);
        assert!(close(runs[1].usd, 2.5 + 0.1 + 2.5 + 3.0 * 10e-6), "{:?}", runs[1].usd);
        assert_eq!(runs[1].cold, 1, "solo la reescritura tras 15 min; el arranque no cuenta");
        let (total, share) = cost_split(&runs).unwrap();
        assert!((total - 13.30007).abs() < 1e-9 && (share - 5.10003 / 13.30007).abs() < 1e-9, "{total} {share}");
    }

    #[test]
    fn sin_precio_no_hay_coste() {
        let d = tmp("sin-precio");
        write(&d.join("claude/-x/s1.jsonl"), &[usage_line("2026-12-03T10:00:00Z", "m1", "modelo-raro", 0, 10, 0)]);
        let runs = Loader::default().load(&roots(&d), "s1", SystemTime::now());
        assert_eq!(runs[0].usd, None);
        assert_eq!(cost_split(&runs), None);
    }

    #[test]
    fn sesion_desconocida() {
        let d = tmp("vacia");
        assert!(Loader::default().load(&roots(&d), "nada", SystemTime::now()).is_empty());
    }

    fn run(start: i64, end: i64) -> Run {
        Run {
            id: String::new(),
            parent: None,
            depth: 0,
            kind: String::new(),
            description: String::new(),
            task: String::new(),
            model: String::new(),
            start,
            end,
            tokens: Tokens::default(),
            tools: 0,
            status: Status::Done,
            usd: None,
            cold: 0,
        }
    }

    #[test]
    fn maximo_a_la_vez() {
        assert_eq!(max_concurrent(&[]), 0);
        assert_eq!(max_concurrent(&[run(0, 10), run(10, 20), run(20, 30)]), 1, "acabar y empezar en el mismo instante no solapa");
        assert_eq!(max_concurrent(&[run(0, 100), run(10, 20), run(15, 30), run(25, 40)]), 3);
    }
}
