//! Uso de tokens de Claude Code y Codex CLI leído de sus transcripts locales.
//!
//! `load` lee los ficheros en paralelo y devuelve un `Dataset` normalizado.
//! `summarize` lo filtra y lo agrega. El binario `arusty-stats` solo pinta el `Summary`.

mod cache;
mod claude;
mod codex;
mod pricing;
mod project;

pub use claude::parse_file as parse_claude_file;
pub use codex::parse_file as parse_codex_file;
pub use pricing::{Cost, ModelCost, Price, Pricing, default_pricing, usd};
pub use project::resolve_project;

use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use memchr::{memchr, memmem};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

/// Dos eventos separados por menos de esto cuentan como tiempo activo.
const ACTIVE_GAP_SECS: i64 = 5 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }
}

/// Una petición al modelo, normalizada entre agentes.
/// `input` no incluye la caché. `reasoning` ya está contado dentro de `output`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub agent: Agent,
    pub session_id: String,
    pub timestamp: DateTime<Utc>,
    pub project: String,
    /// `cwd` con el que arrancó la sesión (ver `FileData::cwd`).
    pub cwd: String,
    pub branch: String,
    pub model: String,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
    /// Claude: `message.id` + `requestId`. La misma respuesta aparece en varias líneas.
    pub dedup_key: Option<String>,
}

/// Lo que sale de leer un fichero.
#[derive(Debug, Serialize, Deserialize)]
pub struct FileData {
    pub agent: Agent,
    pub records: Vec<Record>,
    /// Segundos Unix de cada línea con `timestamp`, para calcular el tiempo activo.
    pub events: Vec<i64>,
    pub session_id: String,
    /// `cwd` con el que arrancó la sesión. Decide el proyecto de todo el fichero, porque
    /// el `cwd` de cada línea cambia cuando el agente hace `cd` (a `/tmp`, a `memory/`…).
    pub cwd: String,
    pub limits: Option<RateLimits>,
}

impl FileData {
    fn new(agent: Agent) -> Self {
        FileData {
            agent,
            records: vec![],
            events: vec![],
            session_id: String::new(),
            cwd: String::new(),
            limits: None,
        }
    }
}

/// Límites del plan de Codex según el último `token_count` con `rate_limits`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RateLimits {
    pub at: DateTime<Utc>,
    pub limit_id: Option<String>,
    pub plan_type: Option<String>,
    pub primary: Option<Window>,
    pub secondary: Option<Window>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Window {
    pub used_percent: f64,
    pub window_minutes: u64,
    pub resets_at: Option<DateTime<Utc>>,
}

/// Eventos de un fichero, ya con su proyecto resuelto.
#[derive(Debug)]
pub struct Activity {
    pub agent: Agent,
    pub session_id: String,
    pub project: String,
    pub cwd: String,
    pub events: Vec<i64>,
}

#[derive(Debug, Default)]
pub struct Dataset {
    pub records: Vec<Record>,
    pub activity: Vec<Activity>,
    pub limits: Option<RateLimits>,
}

/// Directorios de transcripts que existen en esta máquina.
pub fn default_roots() -> Vec<(Agent, PathBuf)> {
    let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
    let env_dir = |var: &str| std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_dir());

    let mut roots = match env_dir("CLAUDE_CONFIG_DIR") {
        Some(d) => vec![(Agent::Claude, d.join("projects"))],
        None => vec![
            (Agent::Claude, home.join(".claude/projects")),
            (Agent::Claude, home.join(".config/claude/projects")),
        ],
    };
    let codex = env_dir("CODEX_HOME").unwrap_or(home.join(".codex"));
    roots.push((Agent::Codex, codex.join("sessions")));
    roots.push((Agent::Codex, codex.join("archived_sessions")));

    // Quita las raíces inexistentes y las que son el mismo directorio por un enlace simbólico.
    let mut seen = HashSet::new();
    roots.retain(|(_, p)| p.canonicalize().is_ok_and(|c| seen.insert(c)));
    roots
}

/// `$XDG_CACHE_HOME/arusty/stats.db`, o `~/.cache/arusty/stats.db`.
pub fn default_cache() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".cache"))
        .join("arusty/stats.db")
}

/// Lee todos los transcripts de `roots`, quita duplicados y resuelve el proyecto de cada fichero.
pub fn load(roots: &[(Agent, PathBuf)]) -> Dataset {
    load_cached(roots, None)
}

/// Como `load`, pero reutiliza de la caché `cache` los ficheros que no han cambiado.
pub fn load_cached(roots: &[(Agent, PathBuf)], cache: Option<&Path>) -> Dataset {
    let mut files = vec![];
    for (agent, root) in roots {
        walk(root, &mut |p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let keep = match agent {
                Agent::Claude => name.ends_with(".jsonl"),
                Agent::Codex => {
                    name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
                }
            };
            if keep {
                files.push((*agent, p.to_path_buf()));
            }
        });
    }

    let mut cache = cache.and_then(cache::Cache::open);
    let entries = cache.as_ref().map(|c| &c.entries);
    // La clave se lee antes de parsear: si el fichero cambia entre medias, la próxima vez no casa.
    let read: Vec<_> = files
        .par_iter()
        .map(|(agent, path)| {
            let key = entries.and_then(|_| cache::key(path));
            let hit = key.and_then(|k| entries?.get(path).filter(|(ck, _)| *ck == k));
            if let Some(d) = hit.and_then(|(_, data)| cache::decode(data)) {
                return Some((d, None));
            }
            let res = match agent {
                Agent::Claude => claude::parse_file(path),
                Agent::Codex => codex::parse_file(path),
            };
            let d = res
                .map_err(|e| eprintln!("aviso: no se pudo leer {}: {e}", path.display()))
                .ok()?;
            let fresh = key.map(|k| (k, cache::encode(&d)));
            Some((d, fresh))
        })
        .collect();
    let mut fresh = vec![];
    let mut parsed = Vec::with_capacity(read.len());
    for ((_, path), (d, new)) in files.iter().zip(read).filter_map(|(f, r)| Some((f, r?))) {
        parsed.push(d);
        fresh.extend(new.map(|(k, data)| (path.as_path(), k, data)));
    }
    if let Some(c) = &mut cache {
        let present: Vec<&Path> = files.iter().map(|(_, p)| p.as_path()).collect();
        c.save(fresh, &present);
    }

    let mut data = Dataset::default();
    let mut projects: HashMap<String, String> = HashMap::new();
    let mut project_of = |cwd: &str| {
        projects
            .entry(cwd.to_string())
            .or_insert_with(|| resolve_project(cwd))
            .clone()
    };

    // Un subagente arranca en el directorio al que el padre haya hecho `cd` (`memory/`, `/tmp`…).
    // Por eso toda la sesión usa el `cwd` del fichero que empezó antes, que es el del padre.
    let mut launch: HashMap<String, (i64, String)> = HashMap::new();
    for f in parsed.iter().filter(|f| !f.session_id.is_empty()) {
        let start = f.events.iter().min().copied().unwrap_or(i64::MAX);
        let e = launch
            .entry(f.session_id.clone())
            .or_insert_with(|| (start, f.cwd.clone()));
        if start < e.0 {
            *e = (start, f.cwd.clone());
        }
    }

    for mut f in parsed {
        if let Some((_, cwd)) = launch.get(&f.session_id) {
            f.cwd.clone_from(cwd);
        }
        let project = project_of(&f.cwd);
        for r in &mut f.records {
            r.project.clone_from(&project);
            r.cwd.clone_from(&f.cwd);
        }
        if f.limits
            .as_ref()
            .is_some_and(|l| data.limits.as_ref().is_none_or(|d| l.at > d.at))
        {
            data.limits = f.limits;
        }
        if !f.session_id.is_empty() {
            data.activity.push(Activity {
                agent: f.agent,
                project,
                session_id: f.session_id,
                cwd: f.cwd,
                events: f.events,
            });
        }
        data.records.extend(f.records);
    }
    data.records = dedup(std::mem::take(&mut data.records));
    data
}

/// Deja una sola copia de cada `dedup_key`: la de mayor `output`, por si alguna línea es parcial.
pub fn dedup(records: Vec<Record>) -> Vec<Record> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Record> = Vec::with_capacity(records.len());
    for r in records {
        let Some(key) = r.dedup_key.clone() else {
            out.push(r);
            continue;
        };
        match index.get(&key) {
            Some(&i) if r.output > out[i].output => out[i] = r,
            Some(_) => {}
            None => {
                index.insert(key, out.len());
                out.push(r);
            }
        }
    }
    out
}

/// Recorre `dir` de forma recursiva y llama a `f` con cada fichero.
pub fn walk(dir: &Path, f: &mut impl FnMut(&Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&e.path(), f);
        } else if ft.is_file() {
            f(&e.path());
        }
    }
}

/// Llama a `f` con cada línea del fichero, sin cargarlo entero. Descomprime `.zst` al vuelo.
pub(crate) fn for_each_line(path: &Path, mut f: impl FnMut(&[u8])) -> io::Result<()> {
    let file = File::open(path)?;
    let mut reader: Box<dyn BufRead> = if path.extension().is_some_and(|e| e == "zst") {
        Box::new(BufReader::with_capacity(1 << 16, zstd::Decoder::new(file)?))
    } else {
        Box::new(BufReader::with_capacity(1 << 16, file))
    };
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        f(&buf);
    }
}

/// Lee el primer `"timestamp":"…"` de la línea sin parsear el JSON entero.
pub(crate) fn line_ts(line: &[u8]) -> Option<i64> {
    const KEY: &[u8] = b"\"timestamp\":\"";
    let start = memmem::find(line, KEY)? + KEY.len();
    let len = memchr(b'"', &line[start..])?;
    let s = std::str::from_utf8(&line[start..start + len]).ok()?;
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp())
}

// ---------------------------------------------------------------- agregación

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub since: Option<DateTime<Utc>>,
    /// Subcadena, sin distinguir mayúsculas, del proyecto o del `cwd`.
    pub project: Option<String>,
    pub agent: Option<Agent>,
}

impl Filter {
    fn matches(&self, agent: Agent, project: &str, cwd: &str) -> bool {
        self.agent.is_none_or(|a| a == agent)
            && self.project.as_ref().is_none_or(|p| {
                let p = p.to_lowercase();
                project.to_lowercase().contains(&p) || cwd.to_lowercase().contains(&p)
            })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Totals {
    pub requests: u64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl Totals {
    fn add(&mut self, r: &Record) {
        self.requests += 1;
        self.input += r.input;
        self.cache_read += r.cache_read;
        self.cache_write += r.cache_write;
        self.output += r.output;
        self.reasoning += r.reasoning;
    }
    /// Input con caché incluida.
    pub fn input_total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }
    pub fn total(&self) -> u64 {
        self.input_total() + self.output
    }
    /// Porcentaje del input total que sale de la caché.
    pub fn cache_pct(&self) -> f64 {
        match self.input_total() {
            0 => 0.0,
            t => self.cache_read as f64 * 100.0 / t as f64,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    pub key: String,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionRow {
    pub session_id: String,
    pub agent: Agent,
    pub project: String,
    pub branch: String,
    pub model: String,
    pub start: DateTime<Utc>,
    pub active_secs: u64,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub totals: Totals,
    pub sessions: usize,
    pub active_secs: u64,
    /// Día local `AAAA-MM-DD`, en orden de fecha.
    pub by_day: Vec<Row>,
    /// Hora local `00`..`23`, en orden.
    pub by_hour: Vec<Row>,
    /// Mapa de calor: tokens totales (`Totals::total`) por día de la semana local
    /// (0 = lunes … 6 = domingo) y hora local (0..23).
    pub heatmap: [[u64; 24]; 7],
    pub by_model: Vec<Row>,
    pub by_agent: Vec<Row>,
    pub by_project: Vec<Row>,
    /// Clave `proyecto · rama`.
    pub by_branch: Vec<Row>,
    /// Todas las sesiones, de más a menos tokens.
    pub by_session: Vec<SessionRow>,
    pub codex_limits: Option<RateLimits>,
    /// Coste en $; `summarize` lo deja en `None` y lo rellena quien tenga un `Pricing`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<Cost>,
}

pub fn summarize(data: &Dataset, f: &Filter) -> Summary {
    let since = f.since.map(|s| s.timestamp());
    let after = |t: i64| since.is_none_or(|s| t >= s);
    let recs: Vec<&Record> = data
        .records
        .iter()
        .filter(|r| after(r.timestamp.timestamp()) && f.matches(r.agent, &r.project, &r.cwd))
        .collect();

    let mut all_events = vec![];
    let mut session_events: HashMap<&str, Vec<i64>> = HashMap::new();
    for a in data.activity.iter().filter(|a| f.matches(a.agent, &a.project, &a.cwd)) {
        let ev = a.events.iter().copied().filter(|&t| after(t));
        session_events.entry(&a.session_id).or_default().extend(ev.clone());
        all_events.extend(ev);
    }

    let mut totals = Totals::default();
    let mut heatmap = [[0u64; 24]; 7];
    let mut sessions: HashMap<&str, SessionRow> = HashMap::new();
    for r in &recs {
        totals.add(r);
        let t = r.timestamp.with_timezone(&Local);
        heatmap[t.weekday().num_days_from_monday() as usize][t.hour() as usize] +=
            r.input + r.cache_read + r.cache_write + r.output;
        let s = sessions.entry(&r.session_id).or_insert_with(|| SessionRow {
            session_id: r.session_id.clone(),
            agent: r.agent,
            project: r.project.clone(),
            branch: r.branch.clone(),
            model: r.model.clone(),
            start: r.timestamp,
            active_secs: 0,
            totals: Totals::default(),
        });
        s.start = s.start.min(r.timestamp);
        s.totals.add(r);
    }
    let mut by_session: Vec<SessionRow> = sessions
        .into_values()
        .map(|mut s| {
            s.active_secs = session_events.remove(s.session_id.as_str()).map_or(0, active_secs);
            s
        })
        .collect();
    by_session.sort_by_key(|s| std::cmp::Reverse(s.totals.total()));

    let local = |r: &Record, fmt: &str| r.timestamp.with_timezone(&Local).format(fmt).to_string();
    Summary {
        sessions: by_session.len(),
        active_secs: active_secs(all_events),
        by_day: group(&recs, |r| local(r, "%Y-%m-%d")),
        by_hour: group(&recs, |r| local(r, "%H")),
        heatmap,
        by_model: by_total(group(&recs, |r| r.model.clone())),
        by_agent: by_total(group(&recs, |r| r.agent.name().to_string())),
        by_project: by_total(group(&recs, |r| r.project.clone())),
        by_branch: by_total(group(&recs, |r| {
            let branch = if r.branch.is_empty() { "(sin rama)" } else { &r.branch };
            format!("{} · {branch}", r.project)
        })),
        by_session,
        totals,
        codex_limits: data.limits.clone(),
        cost: None,
    }
}

/// Tokens en corto: `950`, `12.3k`, `4.5M`, `1.20B`.
pub fn human(n: u64) -> String {
    let f = n as f64;
    match n {
        1_000_000_000.. => format!("{:.2}B", f / 1e9),
        1_000_000.. => format!("{:.1}M", f / 1e6),
        1_000.. => format!("{:.1}k", f / 1e3),
        _ => n.to_string(),
    }
}

/// Suma los huecos menores de 5 min entre eventos consecutivos.
fn active_secs(mut events: Vec<i64>) -> u64 {
    events.sort_unstable();
    events
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&gap| gap < ACTIVE_GAP_SECS)
        .sum::<i64>() as u64
}

fn group(recs: &[&Record], key: impl Fn(&Record) -> String) -> Vec<Row> {
    let mut m: BTreeMap<String, Totals> = BTreeMap::new();
    for r in recs {
        m.entry(key(r)).or_default().add(r);
    }
    m.into_iter().map(|(key, totals)| Row { key, totals }).collect()
}

fn by_total(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by_key(|r| std::cmp::Reverse(r.totals.total()));
    rows
}
