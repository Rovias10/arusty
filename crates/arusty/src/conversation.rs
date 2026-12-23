//! Conversación de una sesión: el transcript convertido en `Item`s (usuario, respuesta, comentarios,
//! herramientas y razonamiento). Módulo puro: sin egui ni hilos.

use crate::agents::{Finder, read_lines};
use crate::sessions::Roots;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// Tope de caracteres del resultado de una herramienta.
pub const RESULT_MAX: usize = 2000;
/// Tope de caracteres del texto de un mensaje, respuesta, comentario o razonamiento.
pub const TEXT_MAX: usize = 20_000;
const CUT_MARK: &str = "\n… (recortado)";
const SUMMARY_MAX: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Plain,
    /// `Edit`, `MultiEdit`, `Write` y una orden de Bash que cambió ficheros: enlazan con el modo Cambios.
    Edit,
    /// `Agent` y `Task`: enlazan con el mapa de agentes.
    Subagent,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    User { text: String, at_ms: u64 },
    /// Lo que la persona escribió con un turno en marcha: Claude lo lee entre dos herramientas y el turno sigue.
    Steer { text: String, at_ms: u64 },
    Reply { text: String, at_ms: u64 },
    Note { text: String, author: Option<String>, at_ms: u64 },
    Thinking { text: String },
    /// El usuario interrumpió al agente (`[Request interrupted by user]`): el turno acaba sin respuesta.
    Interrupted,
    /// `edit`: líneas añadidas y quitadas, y el cambio, de `Edit`, `MultiEdit` y `Write` (`edit_diff`) y de Bash (`bash_diff`).
    Tool { id: String, name: String, summary: String, kind: ToolKind, result: Option<String>, error: bool, edit: Option<Box<Edit>> },
}

/// Lo que cambia una edición, sacado de su `input`: líneas añadidas y quitadas y el cambio en texto, una línea por
/// renglón con `+ `, `- ` o `  ` delante (recortado a `TEXT_MAX`).
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub added: u32,
    pub removed: u32,
    pub diff: String,
}

/// El cambio de una herramienta de edición; `None` si `name` no edita.
pub fn edit_diff(name: &str, input: &Value) -> Option<Edit> {
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let pairs: Vec<(String, String)> = match name {
        "Edit" => vec![(s(input, "old_string"), s(input, "new_string"))],
        "MultiEdit" => input["edits"].as_array()?.iter().map(|e| (s(e, "old_string"), s(e, "new_string"))).collect(),
        "Write" => vec![(String::new(), s(input, "content"))],
        _ => return None,
    };
    let mut e = Edit { added: 0, removed: 0, diff: String::new() };
    for (old, new) in &pairs {
        for change in similar::TextDiff::from_lines(old, new).iter_all_changes() {
            let mark = match change.tag() {
                similar::ChangeTag::Insert => {
                    e.added += 1;
                    "+ "
                }
                similar::ChangeTag::Delete => {
                    e.removed += 1;
                    "- "
                }
                similar::ChangeTag::Equal => "  ",
            };
            if e.diff.len() < TEXT_MAX {
                e.diff.push_str(mark);
                e.diff.push_str(change.value().trim_end_matches('\n'));
                e.diff.push('\n');
            }
        }
    }
    Some(e)
}

/// Lo que cambió una orden de Bash, según `bashEditDiff` en su resultado: el nombre de cada fichero y su diff debajo.
/// `None` si no cambió ninguno. `result` es `toolUseResult` (transcript) o `tool_use_result` (`stream-json`).
fn bash_diff(result: &Value) -> Option<Edit> {
    let edits = crate::changes::bash_edits(&result["bashEditDiff"]);
    if edits.is_empty() {
        return None;
    }
    let mut out = Edit { added: 0, removed: 0, diff: String::new() };
    for e in &edits {
        if out.diff.len() < TEXT_MAX {
            out.diff.push_str(&format!("{}{}\n", e.path.display(), if e.unsaved { " (sin diff guardado)" } else { "" }));
        }
        for l in e.hunks.iter().flat_map(|h| &h.lines) {
            let Some(mark) = l.chars().next().filter(|c| matches!(c, '+' | '-' | ' ')) else { continue };
            match mark {
                '+' => out.added += 1,
                '-' => out.removed += 1,
                _ => {}
            }
            if out.diff.len() < TEXT_MAX {
                out.diff.push_str(&format!("{mark} {}\n", l[1..].trim_end()));
            }
        }
    }
    Some(out)
}

/// Tramos de dos o más lecturas o búsquedas seguidas (`Read`, `Grep`, `Glob`): el chat los enseña como una sola línea.
pub fn explored(items: &[Item]) -> Vec<std::ops::Range<usize>> {
    let reads = |i: &Item| matches!(i, Item::Tool { name, .. } if matches!(name.as_str(), "Read" | "Grep" | "Glob"));
    let mut out = vec![];
    let mut i = 0;
    while i < items.len() {
        let start = i;
        while i < items.len() && reads(&items[i]) {
            i += 1;
        }
        if i - start >= 2 {
            out.push(start..i);
        }
        i = i.max(start + 1);
    }
    out
}

/// Lo que cambia en la conversación tras leer más transcript.
#[derive(Debug, Default, PartialEq)]
pub struct Update {
    pub appended: Vec<Item>,
    /// Ítems ya emitidos que cambian; el índice cuenta desde el primer `Item` de la conversación.
    pub changed: Vec<(usize, Item)>,
    /// Agente del transcript encontrado. Solo lo pone el hilo lector, y `None` si aún no hay transcript.
    pub agent: Option<stats::Agent>,
}

impl Update {
    pub fn is_empty(&self) -> bool {
        self.appended.is_empty() && self.changed.is_empty() && self.agent.is_none()
    }

    /// Suma `next`, que sigue a `self`, en un solo `Update`. `base` es el número de ítems emitidos
    /// antes de `self`: un cambio de `next` sobre un ítem de `self.appended` lo modifica ahí mismo.
    pub fn merge(&mut self, next: Update, base: usize) {
        self.agent = next.agent.or(self.agent);
        for (idx, item) in next.changed {
            if idx >= base {
                self.appended[idx - base] = item;
            } else if let Some(slot) = self.changed.iter_mut().find(|(i, _)| *i == idx) {
                slot.1 = item;
            } else {
                self.changed.push((idx, item));
            }
        }
        self.appended.extend(next.appended);
    }
}

pub fn apply(items: &mut Vec<Item>, u: Update) {
    for (i, item) in u.changed {
        if let Some(slot) = items.get_mut(i) {
            *slot = item;
        }
    }
    items.extend(u.appended);
}

/// Pasa el último `Note` sin autor posterior al último `User` (o interrupción) a `Reply`. Devuelve si cambió algo.
/// Si el último texto del turno ya es un `Reply`, no hace nada.
pub fn close_turn(items: &mut [Item]) -> bool {
    let start = items.iter().rposition(|i| matches!(i, Item::User { .. } | Item::Interrupted)).map_or(0, |p| p + 1);
    let Some(p) = items[start..].iter().rposition(|i| matches!(i, Item::Reply { .. } | Item::Note { author: None, .. }))
    else {
        return false;
    };
    let Item::Note { text, at_ms, .. } = &items[start + p] else { return false };
    items[start + p] = Item::Reply { text: text.clone(), at_ms: *at_ms };
    true
}

/// Recorta a `max` caracteres y añade la marca si cortó algo.
pub(crate) fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}{CUT_MARK}", &s[..i]),
        None => s.to_string(),
    }
}

/// Una línea legible del `input` de una herramienta, de `SUMMARY_MAX` caracteres como mucho.
pub fn summary(name: &str, input: &Value) -> String {
    let key = match name {
        "Bash" => Some("command"),
        "Read" | "Edit" | "MultiEdit" | "Write" => Some("file_path"),
        "Grep" | "Glob" => Some("pattern"),
        "Agent" | "Task" => Some("description"),
        "exec_command" => Some("cmd"),
        _ => None,
    };
    let show = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let text = match (input.as_str(), key.and_then(|k| input.get(k))) {
        _ if name.starts_with(crate::lienzo_tools::PREFIX) => crate::lienzo_tools::summary(input),
        // Una herramienta de Codex cuyo `input` es texto plano (`apply_patch`, `exec`).
        (Some(s), _) => s.to_string(),
        (None, Some(v)) => show(v),
        (None, None) => input
            .as_object()
            .map(|o| o.iter().take(3).map(|(k, v)| format!("{k}={}", show(v))).collect::<Vec<_>>().join(" "))
            .unwrap_or_default(),
    };
    let text = text.replace(['\n', '\r'], " ");
    match text.char_indices().nth(SUMMARY_MAX) {
        Some(_) => text.chars().take(SUMMARY_MAX - 1).chain(['…']).collect(),
        None => text,
    }
}

fn kind_of(name: &str) -> ToolKind {
    match name {
        "Edit" | "MultiEdit" | "Write" => ToolKind::Edit,
        "Agent" | "Task" | "spawn_agent" => ToolKind::Subagent,
        _ => ToolKind::Plain,
    }
}

/// Texto de un `tool_result.content`: una cadena o un array de bloques `text`.
pub(crate) fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

fn at_ms(v: &Value) -> u64 {
    v["timestamp"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map_or(0, |d| d.timestamp_millis().max(0) as u64)
}

/// El texto entero es un solo bloque `<etiqueta>…</etiqueta>` (sin atributos en la de cierre).
/// `<pasted_content id=…>` no cuenta: es lo que pegó la persona y su cierre lleva atributos.
fn tag_block(t: &str) -> bool {
    let Some(rest) = t.strip_prefix('<') else { return false };
    let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')).collect();
    !name.is_empty() && t.trim_end().ends_with(&format!("</{name}>"))
}

/// Texto que no es de la persona: contexto que Claude Code inyecta como mensaje de usuario.
fn injected(text: &str) -> bool {
    let t = text.trim();
    t.is_empty()
        || ["<command-", "<local-command-", "<system-reminder>", "<task-notification>", "<browser_instruction>", "<ide_"]
            .iter()
            .any(|p| t.starts_with(p))
        || tag_block(t)
}

/// La persona cortó al agente: Claude Code lo anota como un mensaje de usuario.
fn interruption(text: &str) -> bool {
    text.trim().starts_with("[Request interrupted by user")
}

/// Texto que no es de la persona: contexto que Codex inyecta como mensaje de usuario.
fn codex_injected(text: &str) -> bool {
    let t = text.trim_start();
    t.is_empty() || ["# AGENTS.md instructions", "<environment_context>", "<user_instructions>"].iter().any(|p| t.starts_with(p))
}

fn hash(s: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Une el `text` de cada bloque de un array (`content` o `summary`).
fn join_text(blocks: &Value) -> String {
    blocks.as_array().map(|b| b.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}

/// Lee el transcript línea a línea y devuelve solo lo nuevo. Guarda lo mínimo: los ítems no se
/// guardan, solo las herramientas sin resultado y el último comentario del turno.
pub struct Reader {
    agent: stats::Agent,
    /// Ítems emitidos hasta ahora.
    n: usize,
    /// Hash de 64 bits de los bloques ya vistos (`message.id` + bloque): Claude repite líneas.
    seen: HashSet<u64>,
    /// Herramientas sin resultado: id → (índice, ítem).
    pending: HashMap<String, (usize, Item)>,
    /// Último `Note` sin autor del turno abierto: pasa a `Reply` con el siguiente `User`.
    open_note: Option<(usize, Item)>,
    /// El mensaje de la persona que se está leyendo llegó con un turno en marcha.
    mid_turn: bool,
}

impl Reader {
    pub fn new(agent: stats::Agent) -> Reader {
        Reader { agent, n: 0, seen: HashSet::new(), pending: HashMap::new(), open_note: None, mid_turn: false }
    }

    /// `feed_value` de un mensaje de la persona que Claude leyó con un turno en marcha (`Item::Steer`).
    pub fn feed_mid_turn(&mut self, v: &Value) -> Update {
        self.mid_turn = true;
        let u = self.feed_value(v);
        self.mid_turn = false;
        u
    }

    /// Procesa una línea completa del transcript. Una línea que no es JSON se ignora.
    pub fn feed(&mut self, line: &str) -> Update {
        serde_json::from_str::<Value>(line).map_or_else(|_| Update::default(), |v| self.feed_value(&v))
    }

    /// Como `feed`, con la línea ya convertida en JSON (el chat la lee antes para decidir a quién va).
    pub fn feed_value(&mut self, v: &Value) -> Update {
        let mut u = Update::default();
        if matches!(self.agent, stats::Agent::Codex) {
            self.codex(v, &mut u);
            return u;
        }
        match v["type"].as_str() {
            Some("user") => self.user(v, &mut u),
            Some("assistant") => self.assistant(v, &mut u),
            // En el transcript, lo escrito con un turno en marcha no es un mensaje `user` sino un adjunto.
            Some("attachment") if v["attachment"]["type"] == "queued_command" && v["attachment"]["commandMode"] == "prompt" => {
                let a = &v["attachment"];
                return self.feed_mid_turn(&serde_json::json!({"type": "user", "timestamp": v["timestamp"], "origin": a["origin"], "message": {"content": a["prompt"]}}));
            }
            _ => {}
        }
        u
    }

    /// Ítems emitidos hasta ahora: el `base` de `Update::merge` para el siguiente lote.
    pub fn emitted(&self) -> usize {
        self.n
    }

    /// Añade una herramienta sin resultado y la recuerda hasta que llegue su salida.
    fn open_tool(&mut self, u: &mut Update, id: String, name: String, input: &Value) {
        let name_for_edit = name.clone();
        let item = Item::Tool {
            summary: summary(&name, input),
            kind: kind_of(&name),
            id: id.clone(),
            name,
            result: None,
            error: false,
            edit: edit_diff(&name_for_edit, input).map(Box::new),
        };
        let idx = self.push(u, item.clone());
        self.pending.insert(id, (idx, item));
    }

    /// Pone el resultado a la herramienta `id`; `bash` es lo que cambió, si es una orden de Bash. Si no hay ninguna abierta con ese id, no hace nada.
    fn close_tool(&mut self, u: &mut Update, id: Option<&str>, content: &Value, error: bool, bash: Option<Edit>) {
        let Some((idx, Item::Tool { id, name, summary, kind, edit, .. })) = id.and_then(|id| self.pending.remove(id)) else {
            return;
        };
        let result = Some(clip(&result_text(content), RESULT_MAX));
        // Una orden de Bash que cambió ficheros se enseña como una edición: enlaza con el modo Cambios.
        let (kind, edit) = match bash {
            Some(e) => (ToolKind::Edit, Some(Box::new(e))),
            None => (kind, edit),
        };
        self.change(u, idx, Item::Tool { id, name, summary, kind, result, error, edit });
    }

    fn codex(&mut self, v: &Value, u: &mut Update) {
        if v["type"] != "response_item" {
            return;
        }
        let (p, at) = (&v["payload"], at_ms(v));
        match p["type"].as_str() {
            Some("message") => match p["role"].as_str() {
                Some("user") => {
                    let texts: Vec<&str> = p["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|b| b["text"].as_str())
                        .filter(|t| !codex_injected(t))
                        .collect();
                    if !texts.is_empty() {
                        self.push(u, Item::User { text: clip(&texts.join("\n"), TEXT_MAX), at_ms: at });
                    }
                }
                Some("assistant") => {
                    let text = join_text(&p["content"]);
                    if text.trim().is_empty() {
                        return;
                    }
                    let text = clip(&text, TEXT_MAX);
                    self.push(
                        u,
                        if p["phase"] == "final_answer" { Item::Reply { text, at_ms: at } } else { Item::Note { text, author: None, at_ms: at } },
                    );
                }
                _ => {}
            },
            Some("reasoning") => {
                self.push(u, Item::Thinking { text: clip(&join_text(&p["summary"]), TEXT_MAX) });
            }
            Some("function_call") | Some("custom_tool_call") => {
                let name = p["name"].as_str().unwrap_or_default().to_string();
                let id = p["call_id"].as_str().unwrap_or_default().to_string();
                // `arguments` es JSON dentro de un texto; `input`, texto plano.
                let input = match (p["arguments"].as_str(), p["input"].as_str()) {
                    (Some(a), _) => serde_json::from_str(a).unwrap_or_else(|_| Value::String(a.to_string())),
                    (None, Some(i)) => Value::String(i.to_string()),
                    _ => Value::Null,
                };
                self.open_tool(u, id, name, &input);
            }
            Some("function_call_output") | Some("custom_tool_call_output") => {
                self.close_tool(u, p["call_id"].as_str(), &p["output"], false, None);
            }
            Some("agent_message") => {
                let text = join_text(&p["content"]);
                if !text.trim().is_empty() {
                    let author = p["author"].as_str().map(String::from);
                    self.push(u, Item::Note { text: clip(&text, TEXT_MAX), author, at_ms: at });
                }
            }
            _ => {}
        }
    }

    fn push(&mut self, u: &mut Update, item: Item) -> usize {
        u.appended.push(item);
        self.n += 1;
        self.n - 1
    }

    /// Cambia un ítem ya emitido: en el `Update` actual si está ahí, y si no como `changed`.
    fn change(&mut self, u: &mut Update, idx: usize, item: Item) {
        let first = self.n - u.appended.len();
        if idx >= first {
            u.appended[idx - first] = item;
        } else {
            u.changed.push((idx, item));
        }
    }

    /// Añade un mensaje del usuario; el último comentario del turno anterior pasa a respuesta. Uno escrito con el turno
    /// en marcha no cierra nada.
    fn push_user(&mut self, u: &mut Update, text: String, at_ms: u64) {
        if self.mid_turn {
            self.push(u, Item::Steer { text, at_ms });
            return;
        }
        if let Some((idx, Item::Note { text, at_ms, .. })) = self.open_note.take() {
            self.change(u, idx, Item::Reply { text, at_ms });
        }
        self.push(u, Item::User { text, at_ms });
    }

    fn user(&mut self, v: &Value, u: &mut Update) {
        let at = at_ms(v);
        // Contexto que Claude Code escribe como mensaje de usuario sin serlo: ficheros de contexto y texto de una
        // skill (`isMeta` en el transcript, `isSynthetic` en `stream-json`), el resumen de una compactación y los
        // avisos de tareas (`origin.kind` distinto de `human`).
        let foreign = v["isMeta"].as_bool().unwrap_or(false)
            || v["isSynthetic"].as_bool().unwrap_or(false)
            || v["isCompactSummary"].as_bool().unwrap_or(false)
            || v["origin"]["kind"].as_str().is_some_and(|k| k != "human");
        let content = &v["message"]["content"];
        let texts: Vec<(Option<&str>, &Value)> = match content {
            Value::String(s) => vec![(Some(s.as_str()), &Value::Null)],
            Value::Array(blocks) => blocks.iter().map(|b| (None, b)).collect(),
            _ => vec![],
        };
        // Los textos y las imágenes de un mismo mensaje van en un solo `Item::User`. Cada imagen se guarda en la caché
        // de Arusty y entra como `![imagen](ruta)`: el chat pinta su miniatura (también al reabrir la sesión).
        let mut parts: Vec<String> = vec![];
        let mut bash = bash_diff(&v["toolUseResult"]).or_else(|| bash_diff(&v["tool_use_result"]));
        for (plain, block) in texts {
            let text = plain.or_else(|| (block["type"] == "text").then(|| block["text"].as_str()).flatten());
            if let Some(text) = text {
                if foreign || injected(text) {
                    continue;
                }
                if interruption(text) {
                    self.open_note = None;
                    self.push(u, Item::Interrupted);
                } else {
                    parts.push(clip(text, TEXT_MAX));
                }
            } else if block["type"] == "tool_result" {
                let error = block["is_error"].as_bool().unwrap_or(false);
                self.close_tool(u, block["tool_use_id"].as_str(), &block["content"], error, bash.take());
            } else if block["type"] == "image" && !foreign {
                let src = &block["source"];
                let cached = (src["type"] == "base64")
                    .then(|| crate::attach::cache_image(&crate::attach::image_cache_dir()?, src["data"].as_str()?, src["media_type"].as_str().unwrap_or("image/png")))
                    .flatten();
                parts.push(cached.map_or_else(|| "[imagen]".to_string(), |p| format!("![imagen]({})", p.display())));
            }
        }
        if !parts.is_empty() {
            self.push_user(u, parts.join("\n\n"), at);
        }
    }

    fn assistant(&mut self, v: &Value, u: &mut Update) {
        let at = at_ms(v);
        let mid = v["message"]["id"].as_str().unwrap_or_default();
        let Some(blocks) = v["message"]["content"].as_array() else { return };
        for b in blocks {
            // Claude Code escribe un bloque por línea y todas llevan el mismo `message.id`:
            // la clave incluye el bloque, o solo se leería el primero de cada mensaje.
            let key = match b["type"].as_str() {
                Some("tool_use") => format!("{mid}/{}", b["id"].as_str().unwrap_or_default()),
                Some("text") => format!("{mid}/text/{}", b["text"].as_str().unwrap_or_default()),
                Some("thinking") => format!("{mid}/thinking/{}", b["thinking"].as_str().unwrap_or_default()),
                _ => continue,
            };
            if !mid.is_empty() && !self.seen.insert(hash(&key)) {
                continue;
            }
            match b["type"].as_str() {
                Some("text") => {
                    let text = b["text"].as_str().unwrap_or_default();
                    if text.trim().is_empty() {
                        continue;
                    }
                    let item = Item::Note { text: clip(text, TEXT_MAX), author: None, at_ms: at };
                    let idx = self.push(u, item.clone());
                    self.open_note = Some((idx, item));
                }
                Some("thinking") => {
                    let text = clip(b["thinking"].as_str().unwrap_or_default(), TEXT_MAX);
                    self.push(u, Item::Thinking { text });
                }
                _ => {
                    let name = b["name"].as_str().unwrap_or_default().to_string();
                    let id = b["id"].as_str().unwrap_or_default().to_string();
                    self.open_tool(u, id, name, &b["input"]);
                }
            }
        }
    }
}

const REFRESH: Duration = Duration::from_secs(1);
/// Espera máxima entre búsquedas mientras el transcript no existe.
const SEARCH_MAX: Duration = Duration::from_secs(10);

/// Lo nuevo de la conversación, que llega del hilo lector. Al soltarlo, el hilo termina en su siguiente vuelta.
pub struct Feed {
    pub rx: mpsc::Receiver<Update>,
    alive: Arc<AtomicBool>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

/// Lee el transcript de la sesión en un hilo aparte cada `REFRESH` y envía lo nuevo. `wake` avisa a la
/// interfaz. El primer `Update` llega aunque esté vacío: lleva el agente si hay transcript y `None` si aún no
/// existe. Mientras no existe, lo busca con una espera creciente (1 s, 2 s, 4 s… hasta `SEARCH_MAX`).
pub fn watch(session: String, wake: impl Fn() + Send + 'static) -> Feed {
    let (tx, rx) = mpsc::channel();
    let alive = Arc::new(AtomicBool::new(true));
    let flag = alive.clone();
    std::thread::spawn(move || {
        let roots = Roots::default_for_home();
        let mut finder = Finder::default();
        // Transcript, lector y offset; `done` para un `.zst`, que se lee una sola vez.
        let mut source: Option<(std::path::PathBuf, Reader)> = None;
        let (mut offset, mut done) = (0, false);
        let (mut search_wait, mut first) = (REFRESH, true);
        while flag.load(Ordering::Relaxed) {
            let mut batch = Update::default();
            if source.is_none() {
                source = finder.find(&roots, &session).map(|(agent, path)| {
                    batch.agent = Some(agent);
                    (path, Reader::new(agent))
                });
            }
            let wait = if source.is_some() {
                REFRESH
            } else {
                let w = search_wait;
                search_wait = (search_wait * 2).min(SEARCH_MAX);
                w
            };
            if let (Some((path, reader)), false) = (&mut source, done) {
                let base = reader.emitted();
                offset = read_lines(path, offset, |line| {
                    let next = reader.feed(line);
                    batch.merge(next, base);
                    flag.load(Ordering::Relaxed)
                });
                done = path.extension().is_some_and(|e| e == "zst");
            }
            if first || !batch.is_empty() {
                first = false;
                if tx.send(batch).is_err() {
                    return;
                }
                wake();
            }
            std::thread::sleep(wait);
        }
    });
    Feed { rx, alive }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Item {
        Item::Tool { id: "t".into(), name: name.into(), summary: String::new(), kind: ToolKind::Plain, result: None, error: false, edit: None }
    }

    /// Lo escrito a mitad de turno (en el transcript, un adjunto `queued_command`) sale en su sitio al reabrir la sesión y
    /// no cierra el turno: el comentario de antes sigue siendo un comentario. Los avisos de tareas no son de la persona.
    #[test]
    fn un_mensaje_a_mitad_de_turno_no_cierra_el_turno() {
        let mut r = Reader::new(stats::Agent::Claude);
        let mut items = vec![];
        for line in [
            r#"{"type":"user","message":{"role":"user","content":"lee las notas"}}"#,
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"Voy."}]}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"solo la primera","commandMode":"prompt","source_uuid":"u1"}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":[{"type":"text","text":"y rápido"}],"commandMode":"prompt","origin":{"kind":"human"}}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>x</task-notification>","commandMode":"task-notification","origin":{"kind":"task-notification"}}}"#,
            r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"Hecho."}]}}"#,
        ] {
            apply(&mut items, r.feed(line));
        }
        let steer = |t: &str| Item::Steer { text: t.into(), at_ms: 0 };
        let note = |t: &str| Item::Note { text: t.into(), author: None, at_ms: 0 };
        assert_eq!(items, [Item::User { text: "lee las notas".into(), at_ms: 0 }, note("Voy."), steer("solo la primera"), steer("y rápido"), note("Hecho.")]);
        assert!(close_turn(&mut items) && matches!(items.last(), Some(Item::Reply { .. })), "la respuesta es la del final");
    }

    #[test]
    fn lecturas_seguidas_se_agrupan() {
        let items = [tool("Read"), tool("Grep"), tool("Bash"), tool("Read"), tool("Glob"), tool("Read"), Item::Interrupted, tool("Read")];
        assert_eq!(explored(&items), [0..2, 3..6], "solo dos o más seguidas");
    }

    #[test]
    fn lineas_de_cada_edicion() {
        let e = edit_diff("Edit", &serde_json::json!({"old_string": "a\nb", "new_string": "a\nc\nd"})).unwrap();
        assert_eq!((e.added, e.removed), (2, 1));
        assert!(e.diff.contains("- b") && e.diff.contains("+ c") && e.diff.contains("  a"), "{}", e.diff);
        let w = edit_diff("Write", &serde_json::json!({"content": "x\ny\n"})).unwrap();
        assert_eq!((w.added, w.removed), (2, 0));
        let m = edit_diff("MultiEdit", &serde_json::json!({"edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": ""}]})).unwrap();
        assert_eq!((m.added, m.removed), (1, 2));
        assert!(edit_diff("Bash", &serde_json::json!({"command": "ls"})).is_none());
    }
    use serde_json::json;

    fn user(text: &str, ts: &str) -> String {
        json!({"type":"user","timestamp":ts,"message":{"role":"user","content":text}}).to_string()
    }
    fn assistant(id: &str, block: serde_json::Value, ts: &str) -> String {
        json!({"type":"assistant","timestamp":ts,"message":{"id":id,"role":"assistant","content":[block]}}).to_string()
    }
    fn result(tool: &str, content: serde_json::Value, err: bool) -> String {
        json!({"type":"user","timestamp":"2026-12-04T10:00:05.000Z","message":{"role":"user","content":[
            {"tool_use_id":tool,"type":"tool_result","content":content,"is_error":err}]}})
        .to_string()
    }
    fn run(lines: &[String]) -> Vec<Item> {
        let mut r = Reader::new(stats::Agent::Claude);
        let mut items = vec![];
        for l in lines {
            apply(&mut items, r.feed(l));
        }
        items
    }
    fn bash(id: &str) -> serde_json::Value {
        json!({"type":"tool_use","id":id,"name":"Bash","input":{"command":"cargo test","description":"Probar"}})
    }

    #[test]
    fn turno_claude() {
        let items = run(&[
            user("arregla el login", "2026-12-04T10:00:00.000Z"),
            assistant("m1", json!({"type":"thinking","thinking":"","signature":"x"}), "2026-12-04T10:00:01.000Z"),
            assistant("m1", json!({"type":"text","text":"Voy a probar."}), "2026-12-04T10:00:02.000Z"),
            assistant("m1", bash("t1"), "2026-12-04T10:00:03.000Z"),
            result("t1", json!("ok\n"), false),
            assistant("m2", json!({"type":"text","text":"Arreglado."}), "2026-12-04T10:00:06.000Z"),
            user("gracias", "2026-12-04T10:01:00.000Z"),
        ]);
        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis() as u64;
        assert_eq!(
            items,
            vec![
                Item::User { text: "arregla el login".into(), at_ms: at("2026-12-04T10:00:00Z") },
                Item::Thinking { text: String::new() },
                Item::Note { text: "Voy a probar.".into(), author: None, at_ms: at("2026-12-04T10:00:02Z") },
                Item::Tool {
                    id: "t1".into(),
                    name: "Bash".into(),
                    summary: "cargo test".into(),
                    kind: ToolKind::Plain,
                    result: Some("ok\n".into()),
                    error: false,
                    edit: None,
                },
                Item::Reply { text: "Arreglado.".into(), at_ms: at("2026-12-04T10:00:06Z") },
                Item::User { text: "gracias".into(), at_ms: at("2026-12-04T10:01:00Z") },
            ]
        );
    }

    #[test]
    fn misma_respuesta_dos_veces() {
        let l = assistant("m1", json!({"type":"text","text":"Hola"}), "2026-12-04T10:00:00.000Z");
        let items = run(&[l.clone(), l]);
        assert_eq!(items.len(), 1);
        assert!(matches!(items[0], Item::Note { .. }));
    }

    #[test]
    fn bloques_de_un_mismo_mensaje_se_conservan() {
        // Claude Code escribe un bloque por línea y todas llevan el mismo `message.id`.
        let items = run(&[
            assistant("m1", json!({"type":"text","text":"a"}), "2026-12-04T10:00:00.000Z"),
            assistant("m1", bash("t1"), "2026-12-04T10:00:01.000Z"),
            assistant("m1", bash("t2"), "2026-12-04T10:00:02.000Z"),
        ]);
        assert_eq!(items.len(), 3);
    }

    #[test]
    fn contexto_inyectado_claude() {
        let meta = json!({"type":"user","isMeta":true,"message":{"role":"user","content":"Caveat: …"}}).to_string();
        let items = run(&[
            meta,
            user("<system-reminder>\nrecuerda\n</system-reminder>", "2026-12-04T10:00:00.000Z"),
            user("<command-name>/clear</command-name>", "2026-12-04T10:00:00.000Z"),
            user("<local-command-stdout>hecho</local-command-stdout>", "2026-12-04T10:00:00.000Z"),
        ]);
        assert!(items.is_empty(), "{items:?}");
    }

    /// Línea `user` con `content` y campos extra, con la forma de las reales de Claude Code.
    fn user_line(content: serde_json::Value, extra: serde_json::Value) -> String {
        let mut v = json!({"type":"user","timestamp":"2026-12-04T10:00:00.000Z","message":{"role":"user","content":content}});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v.to_string()
    }

    #[test]
    fn tarea_terminada_no_es_un_mensaje() {
        let notice = "<task-notification>\n<task-id>br02wg3xl</task-id>\n<status>completed</status>\n</task-notification>";
        let items = run(&[
            assistant("m1", json!({"type":"text","text":"Lanzado."}), "2026-12-04T10:00:00.000Z"),
            user_line(json!(notice), json!({"origin":{"kind":"task-notification","producer":"session-task"}})),
            // Sin `origin`, también se descarta por la etiqueta.
            user_line(json!(notice), json!({})),
        ]);
        assert!(matches!(&items[..], [Item::Note { .. }]), "{items:?}");
    }

    #[test]
    fn resumen_de_compactacion_no_es_un_mensaje() {
        let items = run(&[user_line(
            json!("This session is being continued from a previous conversation that ran out of context."),
            json!({"isCompactSummary":true}),
        )]);
        assert!(items.is_empty(), "{items:?}");
    }

    #[test]
    fn contexto_del_navegador_y_del_ide_no_es_un_mensaje() {
        let human = json!({"origin":{"kind":"human"}});
        let items = run(&[
            user_line(
                json!([{"type":"text","text":"<browser_instruction># Claude in Chrome\nUse tabs_context_mcp</browser_instruction>"},
                       {"type":"text","text":"abre la pagina"}]),
                human.clone(),
            ),
            user_line(
                json!([{"type":"text","text":"<ide_opened_file>The user opened the file /a/b.rs in the IDE.</ide_opened_file>"},
                       {"type":"text","text":"crea la ruta"}]),
                human.clone(),
            ),
            user_line(json!([{"type":"text","text":"<ide_selection>The user selected lines 1 to 3</ide_selection>"}]), human),
        ]);
        let texts: Vec<&str> = items.iter().map(|i| if let Item::User { text, .. } = i { text.as_str() } else { "?" }).collect();
        assert_eq!(texts, ["abre la pagina", "crea la ruta"]);
    }

    #[test]
    fn un_bloque_de_etiqueta_no_es_un_mensaje() {
        let items = run(&[
            user("<mcp-resource>contenido</mcp-resource>", "2026-12-04T10:00:00.000Z"),
            user("<new-thing attr=\"x\">algo</new-thing>", "2026-12-04T10:00:00.000Z"),
        ]);
        assert!(items.is_empty(), "{items:?}");
    }

    #[test]
    fn los_mensajes_de_la_persona_se_conservan() {
        let pasted = "\n\n<pasted_content id=\"87d6\">\nlog\n</pasted_content id=\"87d6\">\n";
        let items = run(&[
            user_line(json!("Sigue"), json!({"origin":{"kind":"human"}})),
            user_line(json!(pasted), json!({"origin":{"kind":"human"}})),
            user("usa <div> y </div> en el HTML", "2026-12-04T10:00:00.000Z"),
        ]);
        assert_eq!(items.len(), 3, "{items:?}");
    }

    #[test]
    fn interrupcion_cierra_el_turno_sin_respuesta() {
        let mut items = run(&[
            user("haz algo", "2026-12-04T10:00:00.000Z"),
            assistant("m1", json!({"type":"text","text":"Voy a empezar"}), "2026-12-04T10:00:01.000Z"),
            user_line(json!([{"type":"text","text":"[Request interrupted by user]"}]), json!({})),
        ]);
        assert!(matches!(&items[..], [Item::User { .. }, Item::Note { .. }, Item::Interrupted]), "{items:?}");
        assert!(!close_turn(&mut items), "el comentario del turno interrumpido no pasa a respuesta");
    }

    #[test]
    fn el_texto_de_una_skill_no_es_del_usuario() {
        // Así llega en `stream-json` tras la herramienta Skill (capturado con Claude Code 2.1.337).
        let skill = json!([{"type":"text","text":"Base directory for this skill: /x\n\n# Brainstorming"}]);
        let items = run(&[user_line(json!("Hazlo"), json!({})), user_line(skill, json!({"isSynthetic":true}))]);
        assert!(matches!(&items[..], [Item::User { text, .. }] if text == "Hazlo"), "{items:?}");
    }

    #[test]
    fn mensaje_solo_con_imagen() {
        let items = run(&[
            assistant("m1", json!({"type":"text","text":"Hecho"}), "2026-12-04T10:00:00.000Z"),
            user_line(json!([{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]), json!({})),
            // Un mensaje de contexto con la ruta de la imagen no cuenta.
            user_line(json!([{"type":"text","text":"[Image: source: /tmp/a.png]"}]), json!({"isMeta":true})),
        ]);
        assert!(matches!(&items[..], [Item::Reply { .. }, Item::User { text, .. }] if text.starts_with("![imagen](") && text.ends_with(".png)")), "{items:?}");
    }

    #[test]
    fn texto_con_imagen() {
        let items = run(&[user_line(
            json!([{"type":"text","text":"mira esto"},{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"AQI="}}]),
            json!({}),
        )]);
        let [Item::User { text, .. }] = &items[..] else { panic!("{items:?}") };
        let (said, image) = text.split_once("\n\n").unwrap();
        assert_eq!(said, "mira esto");
        let path = image.strip_prefix("![imagen](").and_then(|p| p.strip_suffix(')')).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), [1, 2], "la imagen está en la caché");
    }

    #[test]
    fn el_agente_viaja_en_el_update() {
        let mut a = Update { agent: Some(stats::Agent::Codex), ..Default::default() };
        a.merge(Update::default(), 0);
        assert_eq!(a.agent, Some(stats::Agent::Codex));
        assert!(!a.is_empty(), "un Update con solo el agente se envía");
        assert!(Update::default().is_empty());
    }

    #[test]
    fn resultado_recortado() {
        let items = run(&[
            assistant("m1", bash("t1"), "2026-12-04T10:00:00.000Z"),
            result("t1", json!("x".repeat(10_000)), true),
        ]);
        let Item::Tool { result: Some(r), error, .. } = &items[0] else { panic!("{items:?}") };
        assert!(error);
        assert_eq!(r.chars().count(), RESULT_MAX + "\n… (recortado)".chars().count());
        assert!(r.ends_with("\n… (recortado)"));
    }

    #[test]
    fn resultado_en_otra_lectura() {
        let mut r = Reader::new(stats::Agent::Claude);
        let first = r.feed(&assistant("m1", bash("t1"), "2026-12-04T10:00:00.000Z"));
        assert_eq!(first.appended.len(), 1);
        assert!(first.changed.is_empty());
        let second = r.feed(&result("t1", json!([{"type":"text","text":"uno"},{"type":"text","text":"dos"}]), false));
        assert!(second.appended.is_empty());
        let [(0, Item::Tool { result: Some(res), .. })] = &second.changed[..] else { panic!("{second:?}") };
        assert_eq!(res, "uno\ndos");
    }

    #[test]
    fn cerrar_turno() {
        let mut items = run(&[
            user("hola", "2026-12-04T10:00:00.000Z"),
            assistant("m1", json!({"type":"text","text":"uno"}), "2026-12-04T10:00:01.000Z"),
            assistant("m2", json!({"type":"text","text":"dos"}), "2026-12-04T10:00:02.000Z"),
        ]);
        assert!(close_turn(&mut items));
        assert!(matches!(items[1], Item::Note { .. }));
        assert!(matches!(&items[2], Item::Reply { text, .. } if text == "dos"));
        assert!(!close_turn(&mut items));
    }

    #[test]
    fn tipos_de_herramienta() {
        let kind = |name: &str| {
            let b = json!({"type":"tool_use","id":"t","name":name,"input":{}});
            match &run(&[assistant("m", b, "2026-12-04T10:00:00.000Z")])[0] {
                Item::Tool { kind, .. } => *kind,
                i => panic!("{i:?}"),
            }
        };
        assert_eq!(kind("Edit"), ToolKind::Edit);
        assert_eq!(kind("Write"), ToolKind::Edit);
        assert_eq!(kind("Agent"), ToolKind::Subagent);
        assert_eq!(kind("Task"), ToolKind::Subagent);
        assert_eq!(kind("Bash"), ToolKind::Plain);
    }

    #[test]
    fn resumen_de_herramienta() {
        assert_eq!(summary("Read", &json!({"file_path":"/a/b.rs"})), "/a/b.rs");
        assert_eq!(summary("Grep", &json!({"pattern":"fn main"})), "fn main");
        assert_eq!(summary("Agent", &json!({"description":"Buscar"})), "Buscar");
        assert_eq!(summary("exec_command", &json!({"cmd":"ls"})), "ls");
        assert_eq!(summary("Otra", &json!({"a":1,"b":"x"})), "a=1 b=x");
        assert_eq!(summary("Bash", &json!({"command":"y".repeat(500)})).chars().count(), 120);
    }

    #[test]
    fn linea_a_medias() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("arusty-conversation-{}.jsonl", std::process::id()));
        std::fs::write(&path, "{\"a\":1}\n{\"b\":").unwrap();
        let mut got = vec![];
        let off = crate::agents::read_lines(&path, 0, |l| {
            got.push(l.to_string());
            true
        });
        assert_eq!(got, vec!["{\"a\":1}\n"]);
        assert_eq!(off, 8, "el offset se queda antes de la línea a medias");
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"2}\n").unwrap();
        let mut got = vec![];
        let off2 = crate::agents::read_lines(&path, off, |l| {
            got.push(l.to_string());
            true
        });
        assert_eq!(got, vec!["{\"b\":2}\n"]);
        let mut again = 0;
        crate::agents::read_lines(&path, off2, |_| {
            again += 1;
            true
        });
        assert_eq!(again, 0, "la línea completada se entrega una sola vez");
        let _ = std::fs::remove_file(&path);
    }

    fn cx(payload: serde_json::Value) -> String {
        json!({"timestamp":"2026-12-04T10:00:00.000Z","type":"response_item","payload":payload}).to_string()
    }
    fn cx_msg(role: &str, phase: Option<&str>, text: &str) -> String {
        let kind = if role == "assistant" { "output_text" } else { "input_text" };
        cx(json!({"type":"message","role":role,"phase":phase,"content":[{"type":kind,"text":text}]}))
    }
    fn run_codex(lines: &[String]) -> Vec<Item> {
        let mut r = Reader::new(stats::Agent::Codex);
        let mut items = vec![];
        for l in lines {
            apply(&mut items, r.feed(l));
        }
        items
    }

    #[test]
    fn turno_codex() {
        let items = run_codex(&[
            cx_msg("developer", None, "You are Codex"),
            cx_msg("user", None, "arregla el login"),
            cx(json!({"type":"reasoning","summary":[],"encrypted_content":"gAAAAAB"})),
            cx_msg("assistant", Some("commentary"), "Voy a probar."),
            cx(json!({"type":"custom_tool_call","call_id":"c1","name":"exec","input":"cargo test"})),
            cx(json!({"type":"custom_tool_call_output","call_id":"c1","output":[{"type":"input_text","text":"ok"}]})),
            cx_msg("assistant", Some("final_answer"), "Arreglado."),
        ]);
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-04T10:00:00Z").unwrap().timestamp_millis() as u64;
        assert_eq!(
            items,
            vec![
                Item::User { text: "arregla el login".into(), at_ms: at },
                Item::Thinking { text: String::new() },
                Item::Note { text: "Voy a probar.".into(), author: None, at_ms: at },
                Item::Tool {
                    id: "c1".into(),
                    name: "exec".into(),
                    summary: "cargo test".into(),
                    kind: ToolKind::Plain,
                    result: Some("ok".into()),
                    error: false,
                    edit: None,
                },
                Item::Reply { text: "Arreglado.".into(), at_ms: at },
            ]
        );
    }

    #[test]
    fn contexto_inyectado_codex() {
        let items = run_codex(&[
            cx_msg("user", None, "# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>x</INSTRUCTIONS>"),
            cx_msg("user", None, "<environment_context>\n  <cwd>/repo</cwd>\n</environment_context>"),
            cx_msg("user", None, "<user_instructions>sé breve</user_instructions>"),
        ]);
        assert_eq!(items, vec![]);
    }

    #[test]
    fn subagente_codex() {
        let items = run_codex(&[
            cx(json!({"type":"function_call","call_id":"s1","name":"spawn_agent","arguments":"{\"message\":\"revisa\"}"})),
            cx(json!({"type":"function_call_output","call_id":"s1","output":"{\"agent_id\":\"a\"}"})),
            cx(json!({"type":"agent_message","author":"/root/judge4","content":[{"type":"input_text","text":"Listo"}]})),
            cx(json!({"type":"function_call","call_id":"s2","name":"exec_command","arguments":"{\"cmd\":\"ls -la\",\"workdir\":\"/x\"}"})),
        ]);
        assert!(matches!(&items[0], Item::Tool { kind: ToolKind::Subagent, result: Some(r), .. } if r.contains("agent_id")));
        assert!(matches!(&items[1], Item::Note { text, author: Some(a), .. } if text == "Listo" && a == "/root/judge4"));
        assert!(matches!(&items[2], Item::Tool { kind: ToolKind::Plain, summary, .. } if summary == "ls -la"));
    }

    fn roots_in(d: &std::path::Path) -> crate::sessions::Roots {
        crate::sessions::Roots {
            claude: vec![d.join("claude")],
            codex: vec![d.join("codex")],
            codex_index: d.join("codex/session_index.jsonl"),
        }
    }

    #[test]
    fn sin_transcript() {
        let d = std::env::temp_dir().join(format!("arusty-conversation-vacio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("claude")).unwrap();
        std::fs::create_dir_all(d.join("codex")).unwrap();
        assert!(crate::agents::Finder::default().find(&roots_in(&d), "no-existe").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn transcript_por_id_de_sesion() {
        let d = std::env::temp_dir().join(format!("arusty-conversation-cx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let day = d.join("codex/2026/11/01");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::create_dir_all(d.join("claude/-repo")).unwrap();
        std::fs::write(day.join("rollout-a.jsonl"), "{\"type\":\"session_meta\",\"payload\":{\"id\":\"otra\"}}\n").unwrap();
        std::fs::write(day.join("rollout-b.jsonl"), "{\"type\":\"session_meta\",\"payload\":{\"id\":\"cx-1\"}}\n").unwrap();
        std::fs::write(d.join("claude/-repo/cl-1.jsonl"), "{}\n").unwrap();
        let (agent, path) = crate::agents::Finder::default().find(&roots_in(&d), "cx-1").unwrap();
        assert_eq!(agent, stats::Agent::Codex);
        assert!(path.ends_with("rollout-b.jsonl"));
        let (agent, path) = crate::agents::Finder::default().find(&roots_in(&d), "cl-1").unwrap();
        assert_eq!(agent, stats::Agent::Claude);
        assert!(path.ends_with("-repo/cl-1.jsonl"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn el_buscador_guarda_el_meta_de_cada_rollout() {
        let d = std::env::temp_dir().join(format!("arusty-conversation-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let day = d.join("codex/2026/11/01");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::create_dir_all(d.join("claude")).unwrap();
        let a = day.join("rollout-a.jsonl");
        std::fs::write(&a, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"otra\"}}\n").unwrap();
        // Un rollout recién creado, sin su primera línea completa.
        let b = day.join("rollout-b.jsonl");
        std::fs::write(&b, "{\"type\":\"sess").unwrap();
        let roots = roots_in(&d);
        let mut finder = crate::agents::Finder::default();
        assert!(finder.find(&roots, "cx-1").is_none());
        // Con `a` ya guardado, no se vuelve a abrir: aunque cambie, se sigue leyendo su meta guardado.
        std::fs::write(&a, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"cx-1\"}}\n").unwrap();
        assert!(finder.find(&roots, "cx-1").is_none());
        // El rollout incompleto se lee otra vez cuando ya está entero.
        std::fs::write(&b, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"cx-1\"}}\n").unwrap();
        let (agent, path) = finder.find(&roots, "cx-1").unwrap();
        assert_eq!(agent, stats::Agent::Codex);
        assert!(path.ends_with("rollout-b.jsonl"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lote_de_lineas_se_une() {
        // Una herramienta de un lote anterior y otra del lote actual reciben su salida en el lote actual.
        let mut r = Reader::new(stats::Agent::Codex);
        let mut items = vec![];
        apply(&mut items, r.feed(&cx(json!({"type":"custom_tool_call","call_id":"c1","name":"exec","input":"a"}))));
        let base = r.emitted();
        let mut batch = r.feed(&cx(json!({"type":"custom_tool_call","call_id":"c2","name":"exec","input":"b"})));
        for l in [
            cx(json!({"type":"custom_tool_call_output","call_id":"c2","output":"dos"})),
            cx(json!({"type":"custom_tool_call_output","call_id":"c1","output":"uno"})),
        ] {
            let next = r.feed(&l);
            batch.merge(next, base);
        }
        assert_eq!(batch.appended.len(), 1);
        assert_eq!(batch.changed.len(), 1);
        apply(&mut items, batch);
        assert!(matches!(&items[0], Item::Tool { result: Some(r), .. } if r == "uno"));
        assert!(matches!(&items[1], Item::Tool { result: Some(r), .. } if r == "dos"));
    }

    #[test]
    fn una_orden_de_bash_que_cambia_ficheros() {
        let diff = serde_json::json!({"files": [{"filePath": "/r/a.rs", "hunks": [{"oldStart": 1, "oldLines": 2, "newStart": 1, "newLines": 3, "lines": [" x", "-y", "+z", "+w"]}]}],
            "changedFiles": ["/r/a.rs", "/r/b.rs"], "moreFiles": 1});
        // `tool_use_result` en `stream-json`, `toolUseResult` en el transcript.
        for field in ["tool_use_result", "toolUseResult"] {
            let mut r = Reader::new(stats::Agent::Claude);
            let mut items = vec![];
            for v in [
                serde_json::json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "sed -i s/y/z/ a.rs"}}, {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "ls"}}]}}),
                serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "salida"}]}, field: {"stdout": "salida", "bashEditDiff": diff.clone()}}),
                serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t2", "content": "a.rs"}]}, field: {"stdout": "a.rs", "bashEditDiff": {"files": [], "moreFiles": 0}}}),
            ] {
                apply(&mut items, r.feed_value(&v));
            }
            let Item::Tool { kind: ToolKind::Edit, result, edit: Some(e), .. } = &items[0] else { panic!("{:?}", items[0]) };
            assert_eq!((e.added, e.removed, result.as_deref()), (2, 1, Some("salida")));
            assert_eq!(e.diff, "/r/a.rs\n  x\n- y\n+ z\n+ w\n/r/b.rs (sin diff guardado)\n");
            assert!(matches!(&items[1], Item::Tool { kind: ToolKind::Plain, edit: None, .. }), "{:?}", items[1]);
        }
    }
}
