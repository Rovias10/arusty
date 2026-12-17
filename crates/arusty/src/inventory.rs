//! Inventario de la carga inicial: lo que Claude Code mete en cada petición antes del primer mensaje
//! (`CLAUDE.md`, reglas, `MEMORY.md`, skills, agentes, MCP y plugins), con sus tokens estimados por bytes y la
//! última vez que una sesión del proyecto lo usó. Solo lee; sin egui. `scan` es lento: va en un hilo.

use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Bytes por token para estimar: falla hasta un 20 %, por eso la ventana rotula con «≈».
pub const BYTES_PER_TOKEN: f64 = 3.2;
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
    let enc: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    home.join(".claude/projects").join(enc)
}

/// Lee todo el inventario de `cwd` con `home` como carpeta personal.
pub fn scan(home: &Path, cwd: &Path) -> Inventory {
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
    items.extend(mcp.into_iter().map(|(name, path)| Item { kind: Kind::Mcp, name, path, tokens: None, too_long: false, last_used: None }));
    let settings = read_json(&claude.join("settings.json"));
    let plugins = settings["enabledPlugins"].as_object().into_iter().flatten().filter(|(_, on)| on.as_bool() == Some(true));
    items.extend(plugins.map(|(name, _)| Item { kind: Kind::Plugin, name: name.clone(), path: None, tokens: None, too_long: false, last_used: None }));

    let (used, first_requests) = usage(&project_dir(home, cwd));
    for i in &mut items {
        let key = match i.kind {
            Kind::Skill => format!("skill:{}", i.name),
            Kind::Agent => format!("agent:{}", i.name),
            Kind::Mcp => format!("mcp:{}", i.name),
            Kind::Plugin => format!("plugin:{}", i.name.split('@').next().unwrap_or("")),
            _ => continue,
        };
        i.last_used = used.get(&key).copied();
    }
    items.sort_by_key(|i| std::cmp::Reverse(i.tokens.unwrap_or(0)));
    Inventory { items, first_requests }
}

/// Un `CLAUDE.md` (o regla, o memoria) con los `@imports` de sus líneas sumados a sus tokens.
fn memory_file(kind: Kind, path: &Path, name: &str) -> Option<Item> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut bytes = text.len();
    let dir = path.parent().unwrap_or(Path::new("/"));
    for import in text.lines().filter_map(|l| l.trim().strip_prefix('@')).filter(|l| !l.is_empty() && !l.contains(' ')) {
        let p = match import.strip_prefix("~/") {
            Some(rest) => PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(rest),
            None => dir.join(import),
        };
        bytes += std::fs::metadata(&p).map_or(0, |m| m.len() as usize);
    }
    let too_long = matches!(kind, Kind::User | Kind::Project | Kind::Sub) && (text.lines().count() > MAX_LINES || text.len() as u64 > MAX_BYTES);
    Some(Item { kind, name: name.to_string(), path: Some(path.to_path_buf()), tokens: Some(estimate(bytes)), too_long, last_used: None })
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

/// Última vez de uso por clave (`skill:<n>`, `agent:<n>`, `mcp:<servidor>`, `plugin:<n>`) y contexto de la primera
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
                let (name, input) = (b["name"].as_str().unwrap_or(""), &b["input"]);
                let key = match name {
                    "Skill" => input["skill"].as_str().map(|s| format!("skill:{s}")),
                    "Task" | "Agent" => input["subagent_type"].as_str().map(|s| format!("agent:{s}")),
                    _ => name.strip_prefix("mcp__").and_then(|r| r.split("__").next()).map(|s| match s.strip_prefix("plugin_") {
                        // `mcp__plugin_<plugin>_<servidor>__…`: cuenta para el plugin.
                        Some(p) => format!("plugin:{}", p.split('_').next().unwrap_or(p)),
                        None => format!("mcp:{s}"),
                    }),
                };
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

        let inv = scan(&home, &cwd);
        let find = |k: Kind, n: &str| inv.items.iter().find(|i| i.kind == k && i.name == n).unwrap_or_else(|| panic!("{n}: {:?}", inv.items));
        let proj = find(Kind::Project, "CLAUDE.md");
        assert!(proj.too_long, "más de 200 líneas");
        assert_eq!(proj.tokens, Some(estimate(15 + 1500 + 64)), "suma el @import");
        assert_eq!(find(Kind::User, "~/.claude/CLAUDE.md").tokens, Some(100));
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
    }
}
