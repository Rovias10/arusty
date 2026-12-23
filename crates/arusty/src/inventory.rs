//! Inventario de la carga inicial: lo que Claude Code mete en cada petición antes del primer mensaje
//! (`CLAUDE.md`, reglas, `MEMORY.md`, skills, agentes, MCP y plugins), con sus tokens estimados por bytes y la
//! última vez que una sesión del proyecto lo usó. `month` mira los últimos 30 días para la ventana «Contexto»: en
//! cuántas conversaciones se cargó y se usó cada servidor MCP, skill y agente, y lo que cuesta releerlo. Solo lee; sin
//! egui. `scan` y `month` son lentos: van en un hilo.

use crate::context_view::{Usage, norm};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Bytes por token para estimar. Medido el 2026-12-22 en transcripts reales de Claude Code: los bytes que se añaden
/// entre dos peticiones seguidas, divididos entre los tokens que crece el contexto según `usage` (51.959 incrementos,
/// R² 0,98). Cambia con el texto (de 2,0 en listas de nombres a 3,2 en prosa): por eso la ventana rotula con «≈».
pub const BYTES_PER_TOKEN: f64 = 2.2;
/// Un `CLAUDE.md` por encima de esto se marca como largo.
pub const MAX_LINES: usize = 200;
pub const MAX_BYTES: u64 = 25 * 1024;
/// Transcripts del proyecto que se miran para la última vez de uso y la primera petición real.
const RECENT: usize = 30;
/// Profundidad máxima al buscar `CLAUDE.md` en subcarpetas.
const SUB_DEPTH: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    User,
    Project,
    /// `CLAUDE.md` de una subcarpeta: entra solo al leer ficheros de ella, no en cada petición.
    Sub,
    Rule,
    Memory,
    Skill,
    Agent,
    Mcp,
    Plugin,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::User => "CLAUDE.md usuario",
            Kind::Project => "CLAUDE.md proyecto",
            Kind::Sub => "CLAUDE.md subcarpeta",
            Kind::Rule => "regla",
            Kind::Memory => "memoria",
            Kind::Skill => "skill",
            Kind::Agent => "agente",
            Kind::Mcp => "MCP",
            Kind::Plugin => "plugin",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    /// Fichero que se abre con `links::open`; `None` en plugins y servidores MCP sin fichero propio.
    pub path: Option<PathBuf>,
    /// Tokens estimados de lo que entra en cada petición; `None` si no se puede estimar (MCP, plugins).
    pub tokens: Option<u64>,
    /// `CLAUDE.md` de más de `MAX_LINES` líneas o `MAX_BYTES` bytes.
    pub too_long: bool,
    /// Milisegundos Unix de la última vez que una sesión reciente del proyecto lo usó (skills, agentes y MCP).
    pub last_used: Option<i64>,
    /// `tokens` los contó Claude Code (`get_context_usage`); si no, es la estimación por bytes.
    pub exact: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    /// De más a menos tokens.
    pub items: Vec<Item>,
    /// Contexto de la primera petición de las sesiones recientes del proyecto, de la más nueva a la más vieja.
    pub first_requests: Vec<u64>,
}

impl Inventory {
    /// Suma estimada de lo que entra en cada petición (sin `Kind::Sub`).
    pub fn per_turn(&self) -> u64 {
        self.items.iter().filter(|i| i.kind != Kind::Sub).filter_map(|i| i.tokens).sum()
    }

    /// Mediana de `first_requests`.
    pub fn median_first(&self) -> Option<u64> {
        let mut v = self.first_requests.clone();
        v.sort_unstable();
        v.get(v.len() / 2).copied()
    }
}

pub fn estimate(bytes: usize) -> u64 {
    (bytes as f64 / BYTES_PER_TOKEN).round() as u64
}

/// Carpeta de transcripts de Claude Code para `cwd`: cada carácter que no es letra ni cifra pasa a `-`.
pub fn project_dir(home: &Path, cwd: &Path) -> PathBuf {
    home.join(".claude/projects").join(encoded(cwd))
}

/// Nombre de la carpeta de transcripts de `cwd`.
fn encoded(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Lee todo el inventario de `cwd` con `home` como carpeta personal. `exact`: el último reparto que dio Claude Code en
/// esa carpeta (`context_view::recent`); lo que mide sustituye a la estimación por bytes.
pub fn scan(home: &Path, cwd: &Path, exact: Option<&Usage>) -> Inventory {
    let claude = home.join(".claude");
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd).to_path_buf();
    let mut items = vec![];
    if let Some(i) = memory_file(Kind::User, &claude.join("CLAUDE.md"), "~/.claude/CLAUDE.md") {
        items.push(i);
    }
    // Claude Code sube desde `cwd`: cada carpeta hasta la raíz del repo puede tener el suyo.
    for dir in cwd.ancestors().take_while(|d| d.starts_with(&root)) {
        for f in ["CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md"] {
            let p = dir.join(f);
            let name = p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().into_owned();
            items.extend(memory_file(Kind::Project, &p, &name));
        }
    }
    for p in sub_claude_mds(&root, cwd) {
        let name = p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().into_owned();
        items.extend(memory_file(Kind::Sub, &p, &name));
    }
    for dir in [claude.join("rules"), root.join(".claude/rules")] {
        for p in files(&dir, "md") {
            items.extend(memory_file(Kind::Rule, &p, &p.file_name().unwrap_or_default().to_string_lossy()));
        }
    }
    items.extend(memory_file(Kind::Memory, &project_dir(home, cwd).join("memory/MEMORY.md"), "MEMORY.md"));
    // Skills y agentes: solo su frontmatter (nombre y descripción) entra en cada petición.
    for dir in [claude.join("skills"), root.join(".claude/skills")] {
        for d in subdirs(&dir) {
            items.extend(frontmatter_item(Kind::Skill, &d.join("SKILL.md"), &d.file_name().unwrap_or_default().to_string_lossy()));
        }
    }
    for dir in [claude.join("agents"), root.join(".claude/agents")] {
        for p in files(&dir, "md") {
            let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            items.extend(frontmatter_item(Kind::Agent, &p, &stem));
        }
    }
    let user_json = read_json(&home.join(".claude.json"));
    let mut mcp: Vec<(String, Option<PathBuf>)> = vec![];
    let project_mcp = root.join(".mcp.json");
    for name in keys(&read_json(&project_mcp)["mcpServers"]) {
        mcp.push((name, Some(project_mcp.clone())));
    }
    for name in keys(&user_json["mcpServers"]).into_iter().chain(keys(&user_json["projects"][root.to_string_lossy().as_ref()]["mcpServers"])) {
        if !mcp.iter().any(|(n, _)| *n == name) {
            mcp.push((name, None));
        }
    }
    items.extend(mcp.into_iter().map(|(name, path)| Item { kind: Kind::Mcp, name, path, tokens: None, too_long: false, last_used: None, exact: false }));
    let settings = read_json(&claude.join("settings.json"));
    let plugins = settings["enabledPlugins"].as_object().into_iter().flatten().filter(|(_, on)| on.as_bool() == Some(true));
    items.extend(plugins.map(|(name, _)| Item { kind: Kind::Plugin, name: name.clone(), path: None, tokens: None, too_long: false, last_used: None, exact: false }));

    if let Some(u) = exact {
        for i in &mut items {
            if let Some(t) = exact_tokens(i, u) {
                (i.tokens, i.exact) = (Some(t), true);
            }
        }
    }
    let (used, first_requests) = usage(&project_dir(home, cwd));
    for i in &mut items {
        i.last_used = match i.kind {
            Kind::Skill => used.get(&format!("skill:{}", i.name)).copied(),
            Kind::Agent => used.get(&format!("agent:{}", i.name)).copied(),
            Kind::Mcp => used.get(&format!("mcp:{}", norm(&i.name))).copied(),
            // Los servidores de un plugin se llaman `plugin_<plugin>_<servidor>`.
            Kind::Plugin => {
                let prefix = format!("mcp:plugin_{}_", i.name.split('@').next().unwrap_or(""));
                used.iter().filter(|(k, _)| k.starts_with(&prefix)).map(|(_, t)| *t).max()
            }
            _ => None,
        };
    }
    items.sort_by_key(|i| std::cmp::Reverse(i.tokens.unwrap_or(0)));
    Inventory { items, first_requests }
}

/// Lo que mide Claude Code de esa fila, si está en su reparto. Un `CLAUDE.md` suma sus `@imports`, que el reparto da
/// como ficheros aparte.
fn exact_tokens(i: &Item, u: &Usage) -> Option<u64> {
    let by_name = |list: &[(String, u64)]| list.iter().find(|(n, _)| *n == i.name).map(|(_, t)| *t);
    match i.kind {
        Kind::User | Kind::Project | Kind::Sub | Kind::Rule | Kind::Memory => {
            let path = i.path.as_ref()?;
            let of = |p: &Path| u.memory.iter().find(|(m, _)| m == p).map(|(_, t)| *t);
            let own = of(path)?;
            let text = std::fs::read_to_string(path).unwrap_or_default();
            Some(own + imports(&text, path).iter().filter_map(|p| of(p)).sum::<u64>())
        }
        Kind::Skill => by_name(&u.skills),
        Kind::Agent => by_name(&u.agents),
        Kind::Mcp => u.servers.get(&norm(&i.name)).map(|s| s.tokens),
        Kind::Plugin => None,
    }
}

/// Ficheros que incluye un `CLAUDE.md` con una línea `@ruta`.
fn imports(text: &str, path: &Path) -> Vec<PathBuf> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    let lines = text.lines().filter_map(|l| l.trim().strip_prefix('@')).filter(|l| !l.is_empty() && !l.contains(' '));
    lines
        .map(|import| match import.strip_prefix("~/") {
            Some(rest) => PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(rest),
            None => dir.join(import),
        })
        .collect()
}

/// Un `CLAUDE.md` (o regla, o memoria) con los `@imports` de sus líneas sumados a sus tokens.
fn memory_file(kind: Kind, path: &Path, name: &str) -> Option<Item> {
    let text = std::fs::read_to_string(path).ok()?;
    let bytes = text.len() + imports(&text, path).iter().map(|p| std::fs::metadata(p).map_or(0, |m| m.len() as usize)).sum::<usize>();
    let too_long = matches!(kind, Kind::User | Kind::Project | Kind::Sub) && (text.lines().count() > MAX_LINES || text.len() as u64 > MAX_BYTES);
    Some(Item { kind, name: name.to_string(), path: Some(path.to_path_buf()), tokens: Some(estimate(bytes)), too_long, last_used: None, exact: false })
}

/// Skill o agente: los tokens son los del frontmatter entre las dos líneas `---`.
fn frontmatter_item(kind: Kind, path: &Path, fallback: &str) -> Option<Item> {
    let text = std::fs::read_to_string(path).ok()?;
    let front = text.strip_prefix("---").and_then(|r| r.find("\n---").map(|end| &r[..end])).unwrap_or("");
    let name = front.lines().find_map(|l| l.strip_prefix("name:")).map(|n| n.trim().trim_matches('"').to_string()).filter(|n| !n.is_empty());
    Some(Item {
        kind,
        name: name.unwrap_or_else(|| fallback.to_string()),
        path: Some(path.to_path_buf()),
        tokens: Some(estimate(front.len())),
        too_long: false,
        last_used: None,
        exact: false,
    })
}

/// `CLAUDE.md` de las subcarpetas del repo que no están en el camino de `cwd`.
fn sub_claude_mds(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        for d in subdirs(&dir) {
            let name = d.file_name().unwrap_or_default().to_string_lossy();
            if name.starts_with('.') || ["target", "node_modules", "dist", "build", "vendor"].contains(&name.as_ref()) {
                continue;
            }
            let p = d.join("CLAUDE.md");
            if p.is_file() && !cwd.starts_with(&d) {
                out.push(p);
            }
            if depth + 1 < SUB_DEPTH {
                stack.push((d, depth + 1));
            }
        }
    }
    out.sort();
    out
}

/// Clave de lo que usa una llamada a herramienta: `skill:<n>`, `agent:<n>` o `mcp:<servidor>`.
fn tool_key(name: &str, input: &Value) -> Option<String> {
    match name {
        "Skill" => input["skill"].as_str().map(|s| format!("skill:{s}")),
        "Task" | "Agent" => Some(format!("agent:{}", input["subagent_type"].as_str().unwrap_or("general-purpose"))),
        _ => mcp_server(name).map(|s| format!("mcp:{s}")),
    }
}

/// El servidor de una herramienta `mcp__<servidor>__<herramienta>`.
pub fn mcp_server(tool: &str) -> Option<&str> {
    tool.strip_prefix("mcp__")?.split("__").next()
}

/// Última vez de uso por clave (`tool_key`) y contexto de la primera
/// petición de cada uno de los `RECENT` transcripts más nuevos del proyecto.
fn usage(dir: &Path) -> (HashMap<String, i64>, Vec<u64>) {
    let mut paths: Vec<(std::time::SystemTime, PathBuf)> = files(dir, "jsonl")
        .into_iter()
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    paths.sort_by_key(|p| std::cmp::Reverse(p.0));
    let mut used: HashMap<String, i64> = HashMap::new();
    let mut firsts = vec![];
    for (_, path) in paths.into_iter().take(RECENT) {
        let mut first = None;
        crate::agents::read_lines(&path, 0, |line| {
            if !line.contains("\"type\":\"assistant\"") {
                return true;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else { return true };
            let u = &v["message"]["usage"];
            let ctx: u64 = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"].iter().filter_map(|k| u[k].as_u64()).sum();
            if first.is_none() && ctx > 0 {
                first = Some(ctx);
            }
            let ts = v["timestamp"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|d| d.timestamp_millis());
            for b in v["message"]["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                let key = tool_key(b["name"].as_str().unwrap_or(""), &b["input"]);
                if let (Some(k), Some(ts)) = (key, ts) {
                    let slot = used.entry(k).or_insert(ts);
                    *slot = (*slot).max(ts);
                }
            }
            true
        });
        firsts.extend(first);
    }
    (used, firsts)
}

/// Días que mira `month`.
const MONTH: Duration = Duration::from_secs(30 * 86_400);
/// Hilos que leen transcripts a la vez.
const READERS: usize = 4;
/// Claves de `Month::loaded` de las listas de skills y de agentes.
pub const SKILLS: &str = "skills";
pub const AGENTS: &str = "agentes";

/// Lo que `month` saca de un transcript.
#[derive(Debug, Default)]
struct FileUse {
    /// Cada petición: huella de `message.id` (una bifurcación copia las de su original), hora y modelo (`models`).
    requests: Vec<(u64, i64, usize)>,
    models: Vec<String>,
    /// Última vez de cada clave de `tool_key`.
    used: HashMap<String, i64>,
    /// `mcp:<servidor>`, `SKILLS` y `AGENTS` que entraron en el contexto, según los adjuntos del transcript.
    loaded: HashSet<String>,
}

/// Uso de una carpeta en los últimos 30 días.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Month {
    /// Por clave: en cuántas conversaciones se usó y la última vez (ms Unix).
    pub used: HashMap<String, (usize, i64)>,
    /// Por clave: cuántas conversaciones la cargaron y lo que costó en $ releer un token suyo en todas sus peticiones.
    pub loaded: HashMap<String, (usize, f64)>,
}

impl Month {
    /// $ al mes de tener `tokens` de `key` en el contexto: tokens × peticiones que la llevaban × precio de leer la caché.
    /// `None` si ningún transcript dice que se cargó.
    pub fn cost(&self, key: &str, tokens: u64) -> Option<f64> {
        self.loaded.get(key).map(|(_, per_token)| per_token * tokens as f64)
    }
}

/// Uso de los últimos 30 días en `cwd`, con los transcripts de sus conversaciones y de sus subagentes.
/// ponytail: recuerda cada fichero leído solo mientras Arusty está abierto; la primera vez lee el proyecto entero.
pub fn month(roots: &[PathBuf], cwd: &Path) -> Month {
    type Seen = HashMap<PathBuf, ((SystemTime, u64), Arc<FileUse>)>;
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let since = SystemTime::now() - MONTH;
    let mut files: Vec<(String, PathBuf, (SystemTime, u64))> = vec![];
    for root in roots {
        let dir = root.join(encoded(cwd));
        stats::walk(&dir, &mut |p| {
            // La conversación es la primera parte de la ruta: `<sesión>.jsonl` o `<sesión>/subagents/…`.
            let Some(first) = p.strip_prefix(&dir).ok().and_then(|r| r.iter().next()).map(|f| f.to_string_lossy()) else { return };
            let Some(key) = std::fs::metadata(p).ok().and_then(|m| Some((m.modified().ok()?, m.len()))) else { return };
            if p.extension().is_some_and(|e| e == "jsonl") && key.0 >= since {
                files.push((first.trim_end_matches(".jsonl").to_string(), p.to_path_buf(), key));
            }
        });
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let read = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..READERS {
            s.spawn(|| {
                while let Some((session, path, key)) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let hit = SEEN.lock().unwrap().get_or_insert_default().get(path).filter(|(k, _)| k == key).map(|(_, u)| u.clone());
                    let used = hit.unwrap_or_else(|| {
                        let u = Arc::new(file_use(path));
                        SEEN.lock().unwrap().get_or_insert_default().insert(path.clone(), (*key, u.clone()));
                        u
                    });
                    read.lock().unwrap().push((session.clone(), used));
                }
            });
        }
    });
    let since = since.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
    aggregate(&read.into_inner().unwrap(), since, |m| crate::savings::price(m).map(|p| p.cache_leida))
}

/// Suma los transcripts de cada conversación. `price`: $ por millón de tokens leídos de la caché con ese modelo.
fn aggregate(files: &[(String, Arc<FileUse>)], since: i64, price: impl Fn(&str) -> Option<f64>) -> Month {
    let mut counted = HashSet::new();
    let mut used: HashMap<&str, (HashSet<&str>, i64)> = HashMap::new();
    let mut loaded: HashMap<&str, (HashSet<&str>, f64)> = HashMap::new();
    for (session, f) in files {
        let mut per_token = 0.0;
        let mut any = false;
        for (id, _, model) in f.requests.iter().filter(|r| r.1 >= since) {
            any = true;
            if counted.insert(*id) {
                per_token += price(&f.models[*model]).unwrap_or(0.0) / 1e6;
            }
        }
        for (k, at) in f.used.iter().filter(|(_, at)| **at >= since) {
            let e = used.entry(k).or_default();
            e.0.insert(session);
            e.1 = e.1.max(*at);
        }
        for k in f.loaded.iter().filter(|_| any) {
            let e = loaded.entry(k).or_default();
            e.0.insert(session);
            e.1 += per_token;
        }
    }
    Month {
        used: used.into_iter().map(|(k, (s, at))| (k.to_string(), (s.len(), at))).collect(),
        loaded: loaded.into_iter().map(|(k, (s, usd))| (k.to_string(), (s.len(), usd))).collect(),
    }
}

/// Lee un transcript: sus peticiones, lo que usó y lo que se cargó.
fn file_use(path: &Path) -> FileUse {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    let mut f = FileUse::default();
    let mut last = None;
    crate::agents::read_lines(path, 0, |line| {
        if !["\"type\":\"assistant\"", "\"type\":\"attachment\"", "<command-name>/"].iter().any(|t| line.contains(t)) {
            return true;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { return true };
        let Some(at) = v["timestamp"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|d| d.timestamp_millis()) else { return true };
        let mut use_it = |k: String| {
            let slot = f.used.entry(k).or_insert(at);
            *slot = (*slot).max(at);
        };
        match v["type"].as_str() {
            Some("attachment") => {
                let a = &v["attachment"];
                let names = a["addedNames"].as_array().into_iter().flatten().filter_map(Value::as_str);
                match a["type"].as_str() {
                    Some("deferred_tools_delta") => f.loaded.extend(names.filter_map(mcp_server).map(|s| format!("mcp:{s}"))),
                    Some("mcp_instructions_delta") => f.loaded.extend(names.map(|n| format!("mcp:{}", norm(n)))),
                    Some("skill_listing") => drop(f.loaded.insert(SKILLS.into())),
                    Some("agent_listing_delta") => drop(f.loaded.insert(AGENTS.into())),
                    _ => {}
                }
            }
            // Una skill que escribió el usuario (`/nombre`). El texto de una orden empieza siempre por su etiqueta.
            Some("user") => {
                let name = v["message"]["content"].as_str().filter(|t| t.starts_with("<command-")).and_then(|t| t.split("<command-name>/").nth(1)?.split('<').next());
                if let Some(n) = name {
                    use_it(format!("skill:{n}"));
                }
            }
            Some("assistant") => {
                let m = &v["message"];
                for b in m["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                    if let Some(k) = tool_key(b["name"].as_str().unwrap_or(""), &b["input"]) {
                        // Con las herramientas sin diferir no hay adjunto: usar un servidor ya dice que estaba cargado.
                        if k.starts_with("mcp:") {
                            f.loaded.insert(k.clone());
                        }
                        use_it(k);
                    }
                }
                // Una respuesta sale en varias líneas seguidas con el mismo id. Los mensajes sintéticos no son peticiones.
                let (id, model) = (m["id"].as_str().unwrap_or(""), m["model"].as_str().unwrap_or(""));
                if !id.is_empty() && model != "<synthetic>" && last.as_deref() != Some(id) {
                    last = Some(id.to_string());
                    let k = f.models.iter().position(|x| x == model).unwrap_or_else(|| {
                        f.models.push(model.to_string());
                        f.models.len() - 1
                    });
                    f.requests.push((hasher.hash_one(id), at, k));
                }
            }
            _ => {}
        }
        true
    });
    f
}

fn read_json(path: &Path) -> Value {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

fn keys(v: &Value) -> Vec<String> {
    v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    entries(dir).into_iter().filter(|p| p.is_file() && p.extension().is_some_and(|e| e == ext)).collect()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    entries(dir).into_iter().filter(|p| p.is_dir()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn inventario_de_una_carpeta() {
        let d = std::env::temp_dir().join(format!("arusty-inventario-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let (home, repo) = (d.join("home"), d.join("repo"));
        let cwd = repo.join("crates");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        put(&home.join(".claude/CLAUDE.md"), &"x".repeat(320));
        put(&repo.join("CLAUDE.md"), &format!("@docs/extra.md\n{}", "linea\n".repeat(250)));
        put(&repo.join("docs/extra.md"), &"y".repeat(64));
        put(&repo.join("otra/CLAUDE.md"), "sub");
        put(&repo.join(".mcp.json"), r#"{"mcpServers":{"figma":{},"db":{}}}"#);
        put(&home.join(".claude/skills/jev/SKILL.md"), "---\nname: jev\ndescription: juicios\n---\ncuerpo largo que no cuenta");
        put(&home.join(".claude/settings.json"), r#"{"enabledPlugins":{"superpowers@x":true,"apagado@x":false}}"#);
        let tr = project_dir(&home, &cwd).join("s1.jsonl");
        put(&tr, &[
            r#"{"type":"user","timestamp":"2026-12-03T10:00:00Z"}"#,
            r#"{"type":"assistant","timestamp":"2026-12-03T10:00:01Z","message":{"usage":{"input_tokens":5,"cache_creation_input_tokens":60000},"content":[{"type":"tool_use","name":"Skill","input":{"skill":"jev"}}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-03T10:05:00Z","message":{"usage":{"cache_read_input_tokens":70000},"content":[{"type":"tool_use","name":"mcp__figma__get","input":{}}]}}"#,
        ].join("\n"));
        fs::write(&tr, fs::read_to_string(&tr).unwrap() + "\n").unwrap();

        let inv = scan(&home, &cwd, None);
        let find = |k: Kind, n: &str| inv.items.iter().find(|i| i.kind == k && i.name == n).unwrap_or_else(|| panic!("{n}: {:?}", inv.items));
        let proj = find(Kind::Project, "CLAUDE.md");
        assert!(proj.too_long, "más de 200 líneas");
        assert_eq!(proj.tokens, Some(estimate(15 + 1500 + 64)), "suma el @import");
        assert_eq!(find(Kind::User, "~/.claude/CLAUDE.md").tokens, Some(estimate(320)));
        assert_eq!(find(Kind::Sub, &format!("otra{}CLAUDE.md", std::path::MAIN_SEPARATOR)).tokens, Some(1));
        let skill = find(Kind::Skill, "jev");
        assert_eq!(skill.tokens, Some(estimate("\nname: jev\ndescription: juicios".len())), "solo el frontmatter");
        let ms = |t: &str| chrono::DateTime::parse_from_rfc3339(t).unwrap().timestamp_millis();
        assert_eq!(skill.last_used, Some(ms("2026-12-03T10:00:01Z")));
        assert_eq!(find(Kind::Mcp, "figma").last_used, Some(ms("2026-12-03T10:05:00Z")));
        assert_eq!(find(Kind::Mcp, "db").last_used, None);
        find(Kind::Plugin, "superpowers@x");
        assert!(!inv.items.iter().any(|i| i.name == "apagado@x"));
        assert_eq!(inv.first_requests, [60005]);
        assert_eq!(inv.per_turn(), inv.items.iter().filter(|i| i.kind != Kind::Sub).filter_map(|i| i.tokens).sum::<u64>());
        assert_eq!(inv.items[0].name, "CLAUDE.md", "ordenado por tokens");

        // Con un reparto reciente de Claude Code, sus tokens sustituyen a la estimación.
        let exact = Usage { memory: vec![(repo.join("CLAUDE.md"), 700), (repo.join("docs/extra.md"), 30)], skills: vec![("jev".into(), 44)], ..Default::default() };
        let inv = scan(&home, &cwd, Some(&exact));
        let find = |k: Kind, n: &str| inv.items.iter().find(|i| i.kind == k && i.name == n).map(|i| (i.tokens, i.exact)).unwrap();
        assert_eq!(find(Kind::Project, "CLAUDE.md"), (Some(730), true), "con su @import");
        assert_eq!(find(Kind::Skill, "jev"), (Some(44), true));
        assert_eq!(find(Kind::User, "~/.claude/CLAUDE.md"), (Some(estimate(320)), false), "lo que no mide sigue estimado");
    }

    /// Tiempo de `month` sobre los transcripts de verdad: `CARPETA=<cwd> cargo test --release -p arusty mes_real -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn mes_real() {
        let roots = crate::sessions::Roots::default_for_home().claude;
        let cwd = PathBuf::from(std::env::var("CARPETA").unwrap());
        for _ in 0..2 {
            let t = std::time::Instant::now();
            let m = month(&roots, &cwd);
            println!("{} ms · {} claves cargadas · {} usadas", t.elapsed().as_millis(), m.loaded.len(), m.used.len());
        }
    }

    #[test]
    fn un_mes_de_transcripts() {
        let d = std::env::temp_dir().join(format!("arusty-mes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let cwd = Path::new("/repo/x");
        let now = chrono::Utc::now();
        let at = |days: i64| (now - chrono::Duration::days(days)).to_rfc3339();
        let load = |days, names: &str| format!(r#"{{"type":"attachment","timestamp":"{}","attachment":{{"type":"deferred_tools_delta","addedNames":[{names}]}}}}"#, at(days));
        let ask = |days, id: &str, content: &str| format!(r#"{{"type":"assistant","timestamp":"{}","message":{{"id":"{id}","model":"m","content":[{content}],"usage":{{"input_tokens":1}}}}}}"#, at(days));
        let dir = d.join(encoded(cwd));
        let both = r#""Monitor","mcp__db__leer","mcp__claude_ai_Gmail__send""#;
        // s1: dos peticiones y un subagente que solo carga `db`; la segunda usa `db`.
        put(&dir.join("s1.jsonl"), &[load(3, both), ask(3, "a", ""), ask(2, "b", r#"{"type":"tool_use","name":"mcp__db__leer","input":{}}"#), ask(2, "b", "")].join("\n"));
        put(&dir.join("s1/subagents/agent-1.jsonl"), &[load(2, r#""mcp__db__leer""#), ask(2, "c", "")].join("\n"));
        // s2 no usa nada, copia la petición «a» de s1 (bifurcación) y tiene una de hace 40 días.
        let slash = format!(r#"{{"type":"user","timestamp":"{}","message":{{"content":"<command-message>jev</command-message>\n<command-name>/jev</command-name>"}}}}"#, at(1));
        put(&dir.join("s2.jsonl"), &[load(40, both), ask(40, "z", ""), ask(3, "a", ""), slash, ask(1, "e", "")].join("\n"));
        for f in ["s1.jsonl", "s1/subagents/agent-1.jsonl", "s2.jsonl"] {
            fs::write(dir.join(f), fs::read_to_string(dir.join(f)).unwrap() + "\n").unwrap();
        }
        let files: Vec<_> = [("s1", "s1.jsonl"), ("s1", "s1/subagents/agent-1.jsonl"), ("s2", "s2.jsonl")].map(|(s, f)| (s.to_string(), Arc::new(file_use(&dir.join(f))))).into();
        let since = (now - chrono::Duration::days(30)).timestamp_millis();
        let m = aggregate(&files, since, |_| Some(0.5));
        assert_eq!(m.loaded["mcp:db"].0, 2, "por conversación, no por transcript");
        assert_eq!((m.used["mcp:db"].0, m.used.get("mcp:claude_ai_Gmail")), (1, None));
        assert_eq!(m.used["skill:jev"].0, 1, "también la que escribe el usuario");
        // `db` va en a, b, c y e; Gmail, en a, b y e. «a» cuenta una vez y la de hace 40 días, ninguna.
        assert!((m.cost("mcp:db", 1_000_000).unwrap() - 2.0).abs() < 1e-9, "{m:?}");
        assert!((m.cost("mcp:claude_ai_Gmail", 2_000_000).unwrap() - 3.0).abs() < 1e-9);
        assert_eq!(m.cost("mcp:otro", 5), None, "sin registro no hay coste");
        // La misma cuenta desde el disco, con las rutas de Claude Code.
        assert_eq!(month(std::slice::from_ref(&d), cwd).loaded["mcp:db"].0, 2);
        let _ = fs::remove_dir_all(&d);
    }
}
