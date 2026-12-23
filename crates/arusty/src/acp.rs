//! Cliente ACP (Agent Client Protocol v1, https://agentclientprotocol.com): JSON-RPC 2.0 por stdin y stdout, un mensaje
//! por línea. Lo habla `codex-acp` (Codex CLI) y `opencode acp`. `AcpProtocol` traduce cada línea a `chat::Event`
//! (puro salvo la caché de imágenes); `AcpChat` lleva el proceso con la misma interfaz que `chat::Chat`.
//! Arusty no anuncia `fs` ni `terminal`: el agente lee, escribe y ejecuta él mismo.

use crate::chat::{Answer, Event, Permission};
use crate::conversation::{Item, RESULT_MAX, TEXT_MAX, ToolKind, Update, clip};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};

/// Orden de instalación de `codex-acp`, del README de https://github.com/agentclientprotocol/codex-acp.
pub const INSTALL: &str = "npm install -g @agentclientprotocol/codex-acp";

/// JSON-RPC: método no encontrado.
const METHOD_NOT_FOUND: i64 = -32601;
/// ACP: hace falta iniciar sesión (`authenticate`) antes.
const AUTH_REQUIRED: i64 = -32000;

/// Programa del agente de Codex: `codex-acp` del `PATH`, o el de `ARUSTY_CODEX_ACP` (pruebas: `scripts/acp-falso.py`).
pub fn program() -> String {
    std::env::var("ARUSTY_CODEX_ACP").unwrap_or_else(|_| "codex-acp".into())
}

/// Un modo o un modelo que ofrece el agente.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

/// Una opción de un permiso ACP: `kind` es `allow_once`, `allow_always`, `reject_once` o `reject_always`.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: String,
}

/// Las opciones de un permiso que llegó por ACP, en el orden del agente. En ACP, `Permission::suggestions` lleva la
/// lista `options` de `session/request_permission` tal cual.
pub fn options(p: &Permission) -> Vec<PermissionOption> {
    p.suggestions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            Some(PermissionOption {
                id: o["optionId"].as_str()?.to_string(),
                name: o["name"].as_str().unwrap_or_default().to_string(),
                kind: o["kind"].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

/// Para qué era cada petición nuestra.
enum Req {
    Initialize,
    /// `session/new` o `session/load`.
    Session,
    Authenticate,
    Prompt,
    SetMode(String),
    SetConfig,
}

#[derive(Clone, Copy, PartialEq)]
enum Speaker {
    User,
    Agent,
    Thought,
}

/// Texto que llega en trozos y aún no es un `Item`.
struct Chunks {
    who: Speaker,
    text: String,
    /// `messageId` de ACP: si cambia, empieza otro mensaje.
    message: Option<String>,
}

/// Una herramienta de la conversación: lo último que se sabe de ella (`tool_call` y sus `tool_call_update`).
struct Tool {
    idx: usize,
    title: String,
    kind: String,
    status: String,
    content: Value,
    raw_output: Value,
}

pub struct AcpProtocol {
    cwd: String,
    /// Sesión que se quiere cargar (`session/load`).
    resume: Option<String>,
    next_id: u64,
    requests: HashMap<u64, Req>,
    /// Líneas que hay que escribir en la entrada del agente, en orden.
    out: Vec<String>,
    session: Option<String>,
    model: String,
    mode: String,
    commands: Vec<String>,
    modes: Vec<Choice>,
    models: Vec<Choice>,
    /// `configId` del selector de modelo (`configOptions` con `category: "model"`).
    model_option: Option<String>,
    /// `configId` del selector de modo, si el agente da los modos así y no con `modes`.
    mode_option: Option<String>,
    /// La sesión trajo `modes` (`session/set_mode`).
    has_modes: bool,
    load_session: bool,
    image: bool,
    auth_methods: Vec<String>,
    authenticated: bool,
    /// Mensajes enviados antes de tener sesión: salen al tenerla.
    waiting: Vec<Vec<Value>>,
    /// Hay un `session/prompt` en curso.
    turn: bool,
    /// Mensajes ya enviados que aún no están en la conversación: entran como `Item::User` en el siguiente `feed`.
    echo: Vec<Vec<Value>>,
    /// Eventos que salen al principio del siguiente `feed`.
    stash: Vec<Event>,
    chunks: Option<Chunks>,
    /// Ítems emitidos hasta ahora y los de este `feed` que aún no han salido.
    n: usize,
    update: Update,
    /// Último `Note` del turno abierto: pasa a `Reply` al acabar el turno o con el siguiente mensaje del usuario.
    open_note: Option<(usize, String, u64)>,
    tools: HashMap<String, Tool>,
    /// Permisos sin contestar: id JSON de la petición → opciones.
    permissions: HashMap<String, Vec<PermissionOption>>,
    /// El saludo falló: el motor cierra la entrada y lo cuenta en `Event::Exited`.
    pub fatal: Option<String>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Nombre de la herramienta según su `kind` de ACP, con los nombres de Claude Code donde los hay: así «Exploró»
/// agrupa lecturas y búsquedas igual.
fn tool_name(kind: &str) -> &'static str {
    match kind {
        "read" => "Read",
        "search" => "Grep",
        "edit" => "Edit",
        "delete" => "Delete",
        "move" => "Move",
        "execute" => "Bash",
        "fetch" => "WebFetch",
        "think" => "Think",
        "switch_mode" => "Mode",
        _ => "Tool",
    }
}

/// Texto de un bloque de contenido ACP. Una imagen se guarda en la caché de Arusty y queda como `![imagen](ruta)`,
/// como en `conversation::Reader`.
fn block_text(b: &Value) -> Option<String> {
    match b["type"].as_str()? {
        "text" => b["text"].as_str().map(String::from),
        "image" => {
            let cached = crate::attach::image_cache_dir()
                .and_then(|dir| crate::attach::cache_image(&dir, b["data"].as_str()?, b["mimeType"].as_str().unwrap_or("image/png")));
            Some(cached.map_or_else(|| "[imagen]".to_string(), |p| format!("![imagen]({})", p.display())))
        }
        "resource_link" => b["uri"].as_str().map(String::from),
        "resource" => b["resource"]["text"].as_str().or(b["resource"]["uri"].as_str()).map(String::from),
        _ => None,
    }
}

/// Un mensaje del chat (texto, o bloques como los de Claude: `text` e `image` con `source` en base64) en bloques ACP.
fn to_acp(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) => vec![json!({"type": "text", "text": s})],
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| match b["type"].as_str() {
                Some("image") => json!({"type": "image", "mimeType": b["source"]["media_type"], "data": b["source"]["data"]}),
                _ => b.clone(),
            })
            .collect(),
        _ => vec![],
    }
}

fn request_line(id: u64, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

fn notification_line(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string()
}

fn result_line(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn error_line(id: &Value, code: i64, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

fn choices(list: &Value, id: &str) -> Vec<Choice> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some(Choice { id: c[id].as_str()?.to_string(), name: c["name"].as_str().unwrap_or_default().to_string() }))
        .collect()
}

impl AcpProtocol {
    /// Empieza el saludo: deja `initialize` en la salida. Con `resume`, carga esa sesión si el agente sabe.
    pub fn new(cwd: &Path, resume: Option<String>) -> AcpProtocol {
        let mut p = AcpProtocol {
            cwd: cwd.display().to_string(),
            resume,
            next_id: 0,
            requests: HashMap::new(),
            out: vec![],
            session: None,
            model: String::new(),
            mode: String::new(),
            commands: vec![],
            modes: vec![],
            models: vec![],
            model_option: None,
            mode_option: None,
            has_modes: false,
            load_session: false,
            image: false,
            auth_methods: vec![],
            authenticated: false,
            waiting: vec![],
            turn: false,
            echo: vec![],
            stash: vec![],
            chunks: None,
            n: 0,
            update: Update::default(),
            open_note: None,
            tools: HashMap::new(),
            permissions: HashMap::new(),
            fatal: None,
        };
        let info = json!({"name": "arusty", "version": env!("CARGO_PKG_VERSION")});
        let caps = json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false});
        p.request(Req::Initialize, "initialize", json!({"protocolVersion": 1, "clientCapabilities": caps, "clientInfo": info}));
        p
    }

    /// Las líneas pendientes de escribir, en orden.
    pub fn take_out(&mut self) -> Vec<String> {
        std::mem::take(&mut self.out)
    }

    fn request(&mut self, req: Req, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        self.requests.insert(self.next_id, req);
        self.out.push(request_line(self.next_id, method, params));
        self.next_id
    }

    /// Envía un mensaje (bloques de `to_acp`); sin sesión aún, espera a tenerla.
    pub fn prompt(&mut self, blocks: Vec<Value>) {
        let Some(session) = self.session.clone() else {
            self.waiting.push(blocks);
            return;
        };
        self.turn = true;
        self.request(Req::Prompt, "session/prompt", json!({"sessionId": session, "prompt": &blocks}));
        // Una orden `/` no vuelve como mensaje del usuario, como con Claude (`ChatState::send`).
        if !blocks.first().and_then(|b| b["text"].as_str()).is_some_and(|t| t.trim_start().starts_with('/')) {
            self.echo.push(blocks);
        }
    }

    /// Corta el turno: `session/cancel` y «cancelado» a los permisos pendientes. Un mensaje que esperaba la sesión
    /// se descarta y su turno acaba al momento.
    pub fn cancel(&mut self) {
        for id in std::mem::take(&mut self.permissions).into_keys() {
            let id = serde_json::from_str(&id).unwrap_or(Value::String(id));
            self.out.push(result_line(&id, json!({"outcome": {"outcome": "cancelled"}})));
        }
        if let Some(session) = &self.session {
            self.out.push(notification_line("session/cancel", json!({"sessionId": session})));
        }
        if !self.waiting.is_empty() {
            self.waiting.clear();
            self.stash.push(Event::TurnEnd { error: false, reason: "cancelled".into(), usage: serde_json::Value::Null });
        }
    }

    /// Contesta el permiso `id`. `Allow` elige `allow_once` (con `permissions`, `allow_always`) y `Deny`,
    /// `reject_once`; si el agente no ofrece esa clase, la otra del mismo signo. Sin opción, «cancelado».
    pub fn answer(&mut self, id: &str, answer: &Answer) {
        let opts = self.permissions.remove(id).unwrap_or_default();
        let find = |kinds: [&str; 2]| kinds.iter().find_map(|k| opts.iter().find(|o| o.kind == *k)).map(|o| o.id.clone());
        let pick = match answer {
            Answer::Select(o) => Some(o.clone()),
            Answer::Allow { permissions: Some(_), .. } => find(["allow_always", "allow_once"]),
            Answer::Allow { permissions: None, .. } => find(["allow_once", "allow_always"]),
            Answer::Deny { .. } => find(["reject_once", "reject_always"]),
        };
        let outcome = match pick {
            Some(o) => json!({"outcome": "selected", "optionId": o}),
            None => json!({"outcome": "cancelled"}),
        };
        let id = serde_json::from_str(id).unwrap_or_else(|_| Value::String(id.to_string()));
        self.out.push(result_line(&id, json!({ "outcome": outcome })));
    }

    /// Pide cambiar el modo; devuelve el id de la petición (su respuesta llega como `Event::Control`). Con `modes`,
    /// `session/set_mode`; si el agente da los modos como selector de `configOptions` (OpenCode), ese selector.
    pub fn set_mode(&mut self, mode: &str) -> io::Result<String> {
        let session = self.session.clone().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "la sesión aún no ha empezado"))?;
        if let Some(config) = self.mode_option.clone() {
            return Ok(self.set_config(&session, &config, mode));
        }
        Ok(self.request(Req::SetMode(mode.into()), "session/set_mode", json!({"sessionId": session, "modeId": mode})).to_string())
    }

    /// Pide cambiar el modelo con el selector `model` de `configOptions`. Sin él, error «no admitido».
    pub fn set_model(&mut self, model: &str) -> io::Result<String> {
        let (Some(session), Some(config)) = (self.session.clone(), self.model_option.clone()) else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "este agente no deja elegir el modelo"));
        };
        Ok(self.set_config(&session, &config, model))
    }

    fn set_config(&mut self, session: &str, config: &str, value: &str) -> String {
        let params = json!({"sessionId": session, "configId": config, "value": value});
        self.request(Req::SetConfig, "session/set_config_option", params).to_string()
    }

    pub fn modes(&self) -> Vec<Choice> {
        self.modes.clone()
    }

    pub fn models(&self) -> Vec<Choice> {
        self.models.clone()
    }

    pub fn image(&self) -> bool {
        self.image
    }

    /// Traduce una línea del agente. Las respuestas que haga falta escribir quedan en `take_out`.
    pub fn feed(&mut self, line: &str) -> Vec<Event> {
        let mut ev = std::mem::take(&mut self.stash);
        self.flush_echo();
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            match (v.get("method").and_then(Value::as_str), v.get("id")) {
                (Some(m), Some(id)) => self.on_request(m, id, &v["params"], &mut ev),
                (Some("session/update"), None) => self.on_update(&v["params"]["update"], &mut ev),
                (Some(_), None) => {}
                (None, Some(id)) => self.on_response(id, &v, &mut ev),
                (None, None) => {}
            }
        }
        // Mensajes que salieron en este `feed` (los que esperaban la sesión).
        self.flush_echo();
        self.flush_items(&mut ev);
        ev
    }

    /// Saca los ítems acumulados y después `e`: así el texto completo llega antes que el evento que lo sigue.
    fn emit(&mut self, ev: &mut Vec<Event>, e: Event) {
        self.flush_items(ev);
        ev.push(e);
    }

    fn flush_items(&mut self, ev: &mut Vec<Event>) {
        if !self.update.is_empty() {
            ev.push(Event::Items(std::mem::take(&mut self.update)));
        }
    }

    fn push(&mut self, item: Item) -> usize {
        self.update.appended.push(item);
        self.n += 1;
        self.n - 1
    }

    fn change(&mut self, idx: usize, item: Item) {
        let first = self.n - self.update.appended.len();
        if idx >= first {
            self.update.appended[idx - first] = item;
        } else if let Some(slot) = self.update.changed.iter_mut().find(|(i, _)| *i == idx) {
            slot.1 = item;
        } else {
            self.update.changed.push((idx, item));
        }
    }

    /// El último texto del turno pasa de `Note` a `Reply`.
    fn close_note(&mut self) {
        if let Some((idx, text, at_ms)) = self.open_note.take() {
            self.change(idx, Item::Reply { text, at_ms });
        }
    }

    fn push_user(&mut self, text: String, at_ms: u64) {
        self.close_note();
        self.push(Item::User { text: clip(text.trim(), TEXT_MAX), at_ms });
    }

    fn flush_echo(&mut self) {
        for blocks in std::mem::take(&mut self.echo) {
            self.flush_chunks();
            let text = blocks.iter().filter_map(block_text).filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join("\n\n");
            if !text.is_empty() {
                self.push_user(text, now_ms());
            }
        }
    }

    /// El texto en trozos pasa a su `Item`.
    fn flush_chunks(&mut self) {
        let Some(c) = self.chunks.take() else { return };
        if c.text.trim().is_empty() {
            return;
        }
        // Al cargar una sesión no hay horas: `at_ms` 0 no se enseña.
        let at = if self.turn { now_ms() } else { 0 };
        match c.who {
            Speaker::User => self.push_user(c.text, at),
            Speaker::Thought => {
                self.push(Item::Thinking { text: clip(&c.text, TEXT_MAX) });
            }
            Speaker::Agent => {
                let text = clip(&c.text, TEXT_MAX);
                let idx = self.push(Item::Note { text: text.clone(), author: None, at_ms: at });
                self.open_note = Some((idx, text, at));
            }
        }
    }

    fn chunk(&mut self, who: Speaker, u: &Value, ev: &mut Vec<Event>) {
        let message = u["messageId"].as_str().map(String::from);
        let same = self.chunks.as_ref().is_some_and(|c| c.who == who && (message.is_none() || c.message.is_none() || c.message == message));
        if !same {
            self.flush_chunks();
            self.chunks = Some(Chunks { who, text: String::new(), message: message.clone() });
        }
        let Some(text) = block_text(&u["content"]) else { return };
        let text = if text.starts_with("![imagen](") { format!("\n\n{text}\n\n") } else { text };
        if let Some(c) = self.chunks.as_mut() {
            c.text.push_str(&text);
            c.message = c.message.take().or(message);
        }
        if who == Speaker::Agent && self.turn {
            self.emit(ev, Event::Delta(text));
        }
    }

    fn tool_item(id: &str, t: &Tool) -> Item {
        let name = tool_name(&t.kind).to_string();
        let done = matches!(t.status.as_str(), "completed" | "failed");
        let blocks = t.content.as_array().map(Vec::as_slice).unwrap_or_default();
        let diffs: Vec<Value> = blocks
            .iter()
            .filter(|c| c["type"] == "diff")
            .map(|d| json!({"old_string": d["oldText"].as_str().unwrap_or_default(), "new_string": d["newText"]}))
            .collect();
        let result = done.then(|| {
            let mut text: Vec<String> = blocks.iter().filter(|c| c["type"] == "content").filter_map(|c| block_text(&c["content"])).collect();
            if text.is_empty()
                && let Some(s) = t.raw_output.as_str()
            {
                text.push(s.to_string());
            }
            clip(&text.join("\n"), RESULT_MAX)
        });
        Item::Tool {
            id: id.to_string(),
            summary: crate::conversation::summary("", &Value::String(t.title.clone())),
            name,
            // `Plain` y no `Edit`: el modo Cambios solo lee transcripts de Claude. La edición se ve al desplegarla.
            kind: ToolKind::Plain,
            result,
            error: t.status == "failed",
            edit: (!diffs.is_empty()).then(|| crate::conversation::edit_diff("MultiEdit", &json!({"edits": diffs}))).flatten().map(Box::new),
        }
    }

    fn on_tool(&mut self, u: &Value) {
        self.flush_chunks();
        let Some(id) = u["toolCallId"].as_str() else { return };
        let set = |slot: &mut String, v: &Value| {
            if let Some(s) = v.as_str() {
                *slot = s.to_string();
            }
        };
        // Una actualización de una herramienta que no se anunció la crea.
        let (new, idx) = self.tools.get(id).map_or((true, self.n), |t| (false, t.idx));
        let t = self.tools.entry(id.to_string()).or_insert_with(|| Tool {
            idx,
            title: String::new(),
            kind: String::new(),
            status: "pending".into(),
            content: Value::Null,
            raw_output: Value::Null,
        });
        set(&mut t.title, &u["title"]);
        set(&mut t.kind, &u["kind"]);
        set(&mut t.status, &u["status"]);
        if !u["content"].is_null() {
            t.content = u["content"].clone();
        }
        if !u["rawOutput"].is_null() {
            t.raw_output = u["rawOutput"].clone();
        }
        let item = Self::tool_item(id, t);
        if new {
            self.push(item);
        } else {
            self.change(idx, item);
        }
    }

    fn on_update(&mut self, u: &Value, ev: &mut Vec<Event>) {
        match u["sessionUpdate"].as_str().unwrap_or_default() {
            "user_message_chunk" => self.chunk(Speaker::User, u, ev),
            "agent_message_chunk" => self.chunk(Speaker::Agent, u, ev),
            "agent_thought_chunk" => self.chunk(Speaker::Thought, u, ev),
            "tool_call" | "tool_call_update" => self.on_tool(u),
            "current_mode_update" => {
                if let Some(m) = u["currentModeId"].as_str() {
                    self.mode = m.to_string();
                    self.emit(ev, Event::Mode(m.to_string()));
                }
            }
            "available_commands_update" => {
                self.commands = u["availableCommands"].as_array().into_iter().flatten().filter_map(|c| Some(c["name"].as_str()?.to_string())).collect();
                self.init(ev);
            }
            "config_option_update" => {
                self.read_config(&u["configOptions"]);
                self.init(ev);
            }
            // `plan`, `usage_update`, `session_info_update`… no se enseñan.
            _ => {}
        }
    }

    /// `Event::Init` con lo que se sabe de la sesión; sin sesión aún, nada.
    fn init(&mut self, ev: &mut Vec<Event>) {
        if let Some(session) = self.session.clone() {
            let e = Event::Init { session, model: self.model.clone(), mode: self.mode.clone(), commands: self.commands.clone() };
            self.emit(ev, e);
        }
    }

    /// Lee los selectores de modelo y de modo de `configOptions`. El de modo solo cuenta si el agente no da `modes`
    /// (OpenCode da los modos solo así).
    fn read_config(&mut self, options: &Value) {
        for o in options.as_array().into_iter().flatten() {
            let (id, value) = (o["id"].as_str().map(String::from), o["currentValue"].as_str().unwrap_or_default().to_string());
            // Las opciones van sueltas o en grupos (`group` con su lista `options`).
            let flat: Vec<Value> = o["options"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|x| x["options"].as_array().cloned().unwrap_or_else(|| vec![x.clone()]))
                .collect();
            let list = choices(&Value::Array(flat), "value");
            match o["category"].as_str() {
                Some("model") => (self.model_option, self.model, self.models) = (id, value, list),
                Some("mode") if !self.has_modes => (self.mode_option, self.mode, self.modes) = (id, value, list),
                _ => {}
            }
        }
    }

    fn on_request(&mut self, method: &str, id: &Value, params: &Value, ev: &mut Vec<Event>) {
        if method != "session/request_permission" {
            self.out.push(error_line(id, METHOD_NOT_FOUND, &format!("Arusty no atiende {method}")));
            ev.push(Event::Unsupported(method.to_string()));
            return;
        }
        self.flush_chunks();
        let key = id.to_string();
        let tc = &params["toolCall"];
        let title = tc["title"].as_str().map(String::from);
        let p = Permission {
            id: key.clone(),
            tool: tc["kind"].as_str().map_or_else(|| title.clone().unwrap_or_default(), |k| tool_name(k).to_string()),
            input: tc["rawInput"].clone(),
            description: title,
            suggestions: params["options"].clone(),
            tool_use_id: tc["toolCallId"].as_str().map(String::from),
            ..Default::default()
        };
        self.permissions.insert(key, options(&p));
        self.emit(ev, Event::Permission(p));
    }

    fn on_response(&mut self, id: &Value, v: &Value, ev: &mut Vec<Event>) {
        let Some(req) = id.as_u64().and_then(|n| self.requests.remove(&n)) else { return };
        let (r, err) = (&v["result"], &v["error"]);
        let message = err["message"].as_str().unwrap_or("error").to_string();
        match req {
            Req::Initialize if err.is_null() => {
                let caps = &r["agentCapabilities"];
                self.load_session = caps["loadSession"].as_bool().unwrap_or(false);
                self.image = caps["promptCapabilities"]["image"].as_bool().unwrap_or(false);
                self.auth_methods = r["authMethods"].as_array().into_iter().flatten().filter_map(|m| Some(m["id"].as_str()?.to_string())).collect();
                self.setup();
            }
            Req::Initialize => self.fatal = Some(format!("El agente rechazó el saludo (initialize): {message}")),
            // Con una cuenta de ChatGPT ya iniciada, `authenticate` con `chat-gpt` vuelve al momento (README de
            // `codex-acp`); sin ella, abre el navegador para iniciarla.
            Req::Session if err["code"].as_i64() == Some(AUTH_REQUIRED) && !self.authenticated && self.auth_methods.iter().any(|m| m == "chat-gpt") => {
                self.authenticated = true;
                self.request(Req::Authenticate, "authenticate", json!({"methodId": "chat-gpt"}));
            }
            Req::Session if !err.is_null() => self.fatal = Some(format!("El agente no abrió la sesión: {message}")),
            Req::Session => {
                self.session = r["sessionId"].as_str().map(String::from).or(self.resume.clone());
                if let Some(m) = r["modes"]["currentModeId"].as_str() {
                    self.has_modes = true;
                    self.mode = m.to_string();
                    self.modes = choices(&r["modes"]["availableModes"], "id");
                }
                self.read_config(&r["configOptions"]);
                if self.model_option.is_none()
                    && let Some(m) = r["models"]["currentModelId"].as_str()
                {
                    self.model = m.to_string();
                    self.models = choices(&r["models"]["availableModels"], "modelId");
                }
                // Fin del historial de `session/load`.
                self.flush_chunks();
                self.close_note();
                self.init(ev);
                for blocks in std::mem::take(&mut self.waiting) {
                    self.prompt(blocks);
                }
            }
            Req::Authenticate if err.is_null() => self.setup(),
            Req::Authenticate => self.fatal = Some(format!("No se pudo iniciar sesión en el agente: {message}. Prueba `codex login`.")),
            Req::Prompt => {
                self.flush_chunks();
                self.turn = false;
                self.tools.clear();
                let reason = r["stopReason"].as_str().map_or_else(|| message.clone(), String::from);
                if reason == "cancelled" {
                    self.open_note = None;
                    self.push(Item::Interrupted);
                } else {
                    self.close_note();
                }
                let error = !err.is_null() || !matches!(reason.as_str(), "end_turn" | "cancelled");
                self.emit(ev, Event::TurnEnd { error, reason, usage: serde_json::Value::Null });
            }
            Req::SetMode(mode) => {
                let error = (!err.is_null()).then(|| message.clone());
                if error.is_none() {
                    self.mode = mode.clone();
                    self.emit(ev, Event::Mode(mode));
                }
                self.emit(ev, Event::Control { id: id.to_string(), error, data: Value::Null });
            }
            Req::SetConfig => {
                let error = (!err.is_null()).then(|| message.clone());
                if error.is_none() {
                    self.read_config(&r["configOptions"]);
                    self.init(ev);
                }
                self.emit(ev, Event::Control { id: id.to_string(), error, data: Value::Null });
            }
        }
    }

    fn setup(&mut self) {
        let cwd = self.cwd.clone();
        match self.resume.clone().filter(|_| self.load_session) {
            Some(s) => self.request(Req::Session, "session/load", json!({"sessionId": s, "cwd": cwd, "mcpServers": []})),
            None => self.request(Req::Session, "session/new", json!({"cwd": cwd, "mcpServers": []})),
        };
    }
}

/// Entrada del proceso. `None` tras cerrarla.
type Stdin = Arc<Mutex<Option<ChildStdin>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Escribe lo pendiente del protocolo. Se toma la entrada antes que el protocolo: así las líneas salen en el orden en
/// que el protocolo las creó, las escriba el hilo que las escriba.
fn flush(stdin: &Stdin, proto: &Mutex<AcpProtocol>) -> io::Result<()> {
    let mut w = lock(stdin);
    let lines = lock(proto).take_out();
    let w = w.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
    for line in lines {
        w.write_all(line.as_bytes())?;
        w.write_all(b"\n")?;
    }
    w.flush()
}

/// Un agente ACP. Los `Event` llegan por `rx`; tras cada línea que da alguno se llama a `wake`. Al soltarlo se corta el
/// turno y se cierra la entrada; si el proceso no sale en `chat::EXIT_GRACE`, un hilo lo mata.
pub struct AcpChat {
    /// Siempre `Some` salvo dentro de `drop`.
    child: Option<Child>,
    /// Windows: Job Object con el agente (`codex-acp.cmd` lanza `node`); al soltarlo muere el árbol entero.
    job: Option<crate::plataforma::Job>,
    stdin: Stdin,
    proto: Arc<Mutex<AcpProtocol>>,
    pub rx: mpsc::Receiver<Event>,
}

impl AcpChat {
    /// Arranca `program argv` en `cwd` y saluda: `initialize` y después `session/load` de `session` (si el agente sabe
    /// cargar sesiones) o `session/new`. `Event::Init` llega con la sesión abierta; un mensaje enviado antes espera.
    #[cfg(test)]
    pub fn spawn(program: &str, argv: &[String], cwd: &Path, session: Option<&str>, wake: impl Fn() + Send + 'static) -> io::Result<AcpChat> {
        AcpChat::spawn_with(program, argv, &[], cwd, session, wake)
    }

    /// Como `spawn`, con `vars` (el entorno del panel) en el entorno del proceso, nunca en el argv.
    pub fn spawn_with(
        program: &str,
        argv: &[String],
        vars: &[(String, String)],
        cwd: &Path,
        session: Option<&str>,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<AcpChat> {
        // En Windows, `codex-acp` es `codex-acp.cmd` (npm): `Command::new` solo prueba `.exe`.
        #[cfg(windows)]
        let exe = crate::plataforma::find_program(program).unwrap_or_else(|| program.into());
        #[cfg(unix)]
        let exe = program;
        let mut child = crate::plataforma::no_window(&mut Command::new(exe))
            .args(argv)
            .envs(vars.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => {
                    io::Error::new(e.kind(), format!("No se encuentra «{program}». Para instalar codex-acp: {INSTALL}"))
                }
                _ => e,
            })?;
        let job = crate::plataforma::job_for(&child);
        let stdin: Stdin = Arc::new(Mutex::new(child.stdin.take()));
        let proto = Arc::new(Mutex::new(AcpProtocol::new(cwd, session.map(String::from))));
        let (stdout, stderr) = (child.stdout.take().expect("stdout con pipe"), child.stderr.take().expect("stderr con pipe"));
        let (err_tx, err_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = err_tx.send(crate::chat::stderr_tail(stderr));
        });
        let (tx, rx) = mpsc::channel();
        let (writer, reader) = (stdin.clone(), proto.clone());
        std::thread::spawn(move || {
            let (mut out, mut line) = (BufReader::new(stdout), Vec::new());
            // `read_until` y no `lines`: un byte no UTF-8 cortaría la lectura con el proceso vivo.
            while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let events = lock(&reader).feed(&String::from_utf8_lossy(&line));
                line.clear();
                let _ = flush(&writer, &reader);
                if lock(&reader).fatal.is_some() {
                    // Sin sesión no hay nada que hacer: el agente sale al cerrarse su entrada.
                    lock(&writer).take();
                }
                let mut sent = false;
                for e in events.into_iter().filter(|e| !matches!(e, Event::Unsupported(_))) {
                    if tx.send(e).is_err() {
                        return;
                    }
                    sent = true;
                }
                if sent {
                    wake();
                }
            }
            let tail = err_rx.recv_timeout(crate::chat::STDERR_WAIT).unwrap_or_default();
            let stderr = match lock(&reader).fatal.take() {
                Some(f) if tail.trim().is_empty() => f,
                Some(f) => format!("{f}\n{tail}"),
                None => tail,
            };
            let _ = tx.send(Event::Exited { stderr });
            wake();
        });
        flush(&stdin, &proto)?;
        Ok(AcpChat { child: Some(child), job, stdin, proto, rx })
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }

    /// Hace `f` con el protocolo y escribe lo que deje pendiente.
    fn with<R>(&self, f: impl FnOnce(&mut AcpProtocol) -> R) -> io::Result<R> {
        let r = f(&mut lock(&self.proto));
        flush(&self.stdin, &self.proto)?;
        Ok(r)
    }

    pub fn send(&self, text: &str) -> io::Result<()> {
        self.send_blocks(&json!(text))
    }

    /// Mensaje con `content` como los de Claude: texto o lista de bloques `text` e `image` (de `attach::blocks`).
    /// Con imágenes y un agente sin `promptCapabilities.image`, error sin enviar nada.
    pub fn send_blocks(&self, content: &Value) -> io::Result<()> {
        let blocks = to_acp(content);
        let images = blocks.iter().any(|b| b["type"] == "image");
        self.with(|p| {
            if images && !p.image() {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "este agente no admite imágenes"));
            }
            p.prompt(blocks);
            Ok(())
        })?
    }

    pub fn answer(&self, id: &str, answer: &Answer) -> io::Result<()> {
        self.with(|p| p.answer(id, answer))
    }

    /// `session/cancel`: el agente acaba el turno con `stopReason: "cancelled"` (`Event::TurnEnd`). Es una
    /// notificación: no hay respuesta y el id devuelto va vacío.
    pub fn interrupt(&self) -> io::Result<String> {
        self.with(AcpProtocol::cancel).map(|()| String::new())
    }

    /// Cambia el modo (`session/set_mode`); el nuevo llega como `Event::Mode`.
    pub fn set_mode(&self, mode: &str) -> io::Result<String> {
        self.with(|p| p.set_mode(mode))?
    }

    /// Cambia el modelo con `session/set_config_option`; el nuevo llega en otro `Event::Init`. Error `Unsupported`
    /// si el agente no ofrece selector de modelo.
    pub fn set_model(&self, model: &str) -> io::Result<String> {
        self.with(|p| p.set_model(model))?
    }

    /// Modos que ofrece el agente (`modes.availableModes`), para la pastilla de modo.
    pub fn modes(&self) -> Vec<Choice> {
        lock(&self.proto).modes()
    }

    /// Modelos que ofrece el agente (selector `model` de `configOptions`).
    pub fn models(&self) -> Vec<Choice> {
        lock(&self.proto).models()
    }

    /// Como soltarlo, pero avisa por el canal cuando el proceso ha salido (o se mató tras `EXIT_GRACE`).
    pub fn close(mut self) -> mpsc::Receiver<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> mpsc::Receiver<()> {
        let _ = self.interrupt();
        lock(&self.stdin).take();
        crate::chat::shutdown_child(self.child.take(), self.job.take())
    }
}

impl Drop for AcpChat {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn proto() -> AcpProtocol {
        AcpProtocol::new(Path::new("/w"), None)
    }

    /// Un protocolo con la sesión `s1` abierta y la salida vacía.
    fn open() -> AcpProtocol {
        let mut p = proto();
        p.feed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}"#);
        p.feed(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","modes":{"currentModeId":"auto","availableModes":[{"id":"auto","name":"Auto"}]}}}"#);
        p.take_out();
        p
    }

    fn update(u: &str) -> String {
        format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{u}}}}}"#)
    }

    fn line(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    fn all_items(events: &[Event]) -> Vec<Item> {
        let mut items = vec![];
        for e in events {
            if let Event::Items(u) = e {
                crate::conversation::apply(&mut items, Update { appended: u.appended.clone(), changed: u.changed.clone(), agent: None });
            }
        }
        items
    }

    #[test]
    fn el_saludo_abre_una_sesion_nueva() {
        let mut p = proto();
        let init = line(&p.take_out()[0]);
        assert_eq!((init["method"].as_str(), init["params"]["protocolVersion"].as_u64()), (Some("initialize"), Some(1)));
        assert_eq!(init["params"]["clientCapabilities"]["terminal"], false);
        assert!(p.feed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":false}}}"#).is_empty());
        let new = line(&p.take_out()[0]);
        assert_eq!((new["method"].as_str(), new["params"]["cwd"].as_str()), (Some("session/new"), Some("/w")));
        assert_eq!(new["params"]["mcpServers"], json!([]));
        let resp = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","modes":{"currentModeId":"auto","availableModes":[{"id":"read-only","name":"Solo lectura"},{"id":"auto","name":"Auto"}]},"configOptions":[{"id":"model","name":"Modelo","category":"model","type":"select","currentValue":"gpt-5","options":[{"value":"gpt-5","name":"GPT-5"},{"group":"g","name":"Otros","options":[{"value":"o3","name":"o3"}]}]}]}}"#;
        assert_eq!(p.feed(resp), [Event::Init { session: "s1".into(), model: "gpt-5".into(), mode: "auto".into(), commands: vec![] }]);
        assert_eq!(p.modes().len(), 2);
        assert_eq!(p.models().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["gpt-5", "o3"]);
        let cmds = update(r#"{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"review","description":"x"}]}"#);
        assert_eq!(p.feed(&cmds), [Event::Init { session: "s1".into(), model: "gpt-5".into(), mode: "auto".into(), commands: vec!["review".into()] }]);
    }

    #[test]
    fn cargar_una_sesion_trae_su_historial() {
        let mut p = AcpProtocol::new(Path::new("/w"), Some("s1".into()));
        p.take_out();
        p.feed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}"#);
        let load = line(&p.take_out()[0]);
        assert_eq!((load["method"].as_str(), load["params"]["sessionId"].as_str()), (Some("session/load"), Some("s1")));
        let mut ev = vec![];
        for u in [
            r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"hola"}}"#,
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Ho"}}"#,
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"la"}}"#,
            r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"adiós"}}"#,
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Adiós."}}"#,
        ] {
            ev.extend(p.feed(&update(u)));
        }
        assert!(!ev.iter().any(|e| matches!(e, Event::Delta(_))), "al cargar no hay texto en curso");
        ev.extend(p.feed(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#));
        assert!(matches!(ev.last(), Some(Event::Init { session, .. }) if session == "s1"), "sin sessionId en la respuesta, la pedida");
        assert_eq!(
            all_items(&ev),
            [
                Item::User { text: "hola".into(), at_ms: 0 },
                Item::Reply { text: "Hola".into(), at_ms: 0 },
                Item::User { text: "adiós".into(), at_ms: 0 },
                Item::Reply { text: "Adiós.".into(), at_ms: 0 },
            ]
        );
    }

    #[test]
    fn un_turno_con_texto_razonamiento_y_herramienta() {
        let mut p = open();
        p.prompt(to_acp(&json!("hola")));
        let prompt = line(&p.take_out()[0]);
        assert_eq!((prompt["method"].as_str(), prompt["params"]["prompt"][0]["text"].as_str()), (Some("session/prompt"), Some("hola")));
        let mut ev = p.feed(&update(r#"{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"Pienso"}}"#));
        assert!(matches!(&ev[..], [Event::Items(u)] if matches!(&u.appended[..], [Item::User { text, .. }] if text == "hola")), "el mensaje enviado vuelve: {ev:?}");
        let delta = p.feed(&update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Miro. "}}"#));
        assert_eq!(delta.last(), Some(&Event::Delta("Miro. ".into())));
        ev.extend(delta);
        ev.extend(p.feed(&update(r#"{"sessionUpdate":"tool_call","toolCallId":"t1","title":"ls -la","kind":"execute","status":"in_progress","rawInput":{"command":["ls"]}}"#)));
        let running = all_items(&ev);
        assert!(matches!(running.last(), Some(Item::Tool { name, summary, result: None, .. }) if name == "Bash" && summary == "ls -la"));
        ev.extend(p.feed(&update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed","content":[{"type":"content","content":{"type":"text","text":"a.txt"}}]}"#)));
        ev.extend(p.feed(&update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hecho."}}"#)));
        ev.extend(p.feed(r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#));
        assert_eq!(ev.last(), Some(&Event::TurnEnd { error: false, reason: "end_turn".into(), usage: serde_json::Value::Null }));
        let items = all_items(&ev);
        assert_eq!(items.len(), 5, "{items:?}");
        assert!(matches!(&items[1], Item::Thinking { text } if text == "Pienso"));
        assert!(matches!(&items[2], Item::Note { text, .. } if text == "Miro. "));
        assert!(matches!(&items[3], Item::Tool { result: Some(r), error: false, .. } if r == "a.txt"));
        assert!(matches!(&items[4], Item::Reply { text, at_ms } if text == "Hecho." && *at_ms > 0), "el último texto del turno es la respuesta");
    }

    #[test]
    fn una_edicion_con_diff() {
        let mut p = open();
        let ev = p.feed(&update(r#"{"sessionUpdate":"tool_call","toolCallId":"e1","title":"Editar a.txt","kind":"edit","status":"pending","content":[{"type":"diff","path":"/w/a.txt","oldText":"uno\n","newText":"uno\ndos\n"}]}"#));
        let Some(Item::Tool { name, edit: Some(e), result: None, .. }) = all_items(&ev).pop() else { panic!("{ev:?}") };
        assert_eq!((name.as_str(), e.added, e.removed), ("Edit", 1, 0));
        assert!(e.diff.contains("+ dos"));
        let ev = p.feed(&update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"e1","status":"failed"}"#));
        let Some(Event::Items(u)) = ev.first() else { panic!("{ev:?}") };
        assert!(matches!(&u.changed[..], [(0, Item::Tool { error: true, result: Some(_), edit: Some(_), .. })]), "{u:?}");
    }

    #[test]
    fn un_permiso_y_sus_respuestas() {
        let mut p = open();
        let ask = r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1","title":"Ejecutar rm a.txt","kind":"execute","rawInput":{"command":"rm a.txt"}},"options":[{"optionId":"a","name":"Permitir","kind":"allow_once"},{"optionId":"b","name":"Siempre","kind":"allow_always"},{"optionId":"c","name":"No","kind":"reject_once"}]}}"#;
        let [Event::Permission(perm)] = &p.feed(ask)[..] else { panic!() };
        assert_eq!((perm.id.as_str(), perm.tool.as_str(), perm.description.as_deref()), ("7", "Bash", Some("Ejecutar rm a.txt")));
        assert_eq!(perm.tool_use_id.as_deref(), Some("t1"));
        assert_eq!(options(perm).iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["Permitir", "Siempre", "No"]);
        let picked = |p: &mut AcpProtocol, a: Answer| {
            p.feed(ask);
            p.answer("7", &a);
            let l = line(&p.take_out()[0]);
            assert_eq!(l["id"], 7, "el id vuelve con su tipo");
            l["result"]["outcome"].clone()
        };
        assert_eq!(picked(&mut p, Answer::Allow { input: Value::Null, permissions: None }), json!({"outcome": "selected", "optionId": "a"}));
        assert_eq!(picked(&mut p, Answer::Allow { input: Value::Null, permissions: Some(Value::Null) })["optionId"], "b");
        assert_eq!(picked(&mut p, Answer::Deny { message: "no".into() })["optionId"], "c");
        assert_eq!(picked(&mut p, Answer::Select("b".into()))["optionId"], "b");
        // Sin opción de rechazo, «cancelado».
        p.feed(&ask.replace(r#",{"optionId":"c","name":"No","kind":"reject_once"}"#, "").replace(r#""id":7"#, r#""id":"x""#));
        p.answer(r#""x""#, &Answer::Deny { message: "no".into() });
        let l = line(&p.take_out()[0]);
        assert_eq!((l["id"].as_str(), &l["result"]["outcome"]), (Some("x"), &json!({"outcome": "cancelled"})));
    }

    #[test]
    fn cancelar_contesta_los_permisos_y_acaba_el_turno() {
        let mut p = open();
        p.prompt(to_acp(&json!("hola")));
        p.feed(r#"{"jsonrpc":"2.0","id":9,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1"},"options":[]}}"#);
        p.take_out();
        p.cancel();
        let out: Vec<Value> = p.take_out().iter().map(|l| line(l)).collect();
        assert_eq!(out[0]["result"]["outcome"]["outcome"], "cancelled");
        assert_eq!((out[1]["method"].as_str(), out[1].get("id")), (Some("session/cancel"), None));
        let ev = p.feed(r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"cancelled"}}"#);
        assert_eq!(ev.last(), Some(&Event::TurnEnd { error: false, reason: "cancelled".into(), usage: serde_json::Value::Null }));
        assert_eq!(all_items(&ev).last(), Some(&Item::Interrupted));
    }

    #[test]
    fn un_mensaje_antes_de_la_sesion_espera() {
        let mut p = proto();
        p.take_out();
        p.prompt(to_acp(&json!("pronto")));
        assert!(p.take_out().is_empty());
        p.feed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#);
        p.take_out();
        let ev = p.feed(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s9"}}"#);
        assert!(matches!(&ev[0], Event::Init { session, .. } if session == "s9"));
        assert!(matches!(all_items(&ev)[..], [Item::User { .. }]));
        assert_eq!(line(&p.take_out()[0])["params"]["sessionId"], "s9");
        // Cortado antes de tener sesión: el turno acaba sin llegar al agente.
        let mut q = proto();
        q.prompt(to_acp(&json!("x")));
        q.cancel();
        assert!(matches!(&q.feed("")[..], [Event::TurnEnd { reason, .. }] if reason == "cancelled"));
    }

    #[test]
    fn errores_y_peticiones_desconocidas() {
        let mut p = open();
        let ev = p.feed(r#"{"jsonrpc":"2.0","id":4,"method":"fs/read_text_file","params":{"path":"/etc/passwd"}}"#);
        assert_eq!(ev, [Event::Unsupported("fs/read_text_file".into())]);
        let l = line(&p.take_out()[0]);
        assert_eq!((l["id"].as_u64(), l["error"]["code"].as_i64()), (Some(4), Some(METHOD_NOT_FOUND)));
        assert!(p.feed(r#"{"jsonrpc":"2.0","method":"_codex/algo","params":{}}"#).is_empty(), "una notificación desconocida se ignora");
        assert!(p.feed(&update(r#"{"sessionUpdate":"plan","entries":[]}"#)).is_empty());
        assert!(p.feed("no es json").is_empty());
        p.prompt(to_acp(&json!("x")));
        p.take_out();
        let ev = p.feed(r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32603,"message":"se rompió"}}"#);
        assert!(matches!(ev.last(), Some(Event::TurnEnd { error: true, reason, .. }) if reason == "se rompió"));
        assert!(p.feed(r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"max_tokens"}}"#).is_empty(), "respuesta repetida");
        let mut q = proto();
        q.feed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#);
        q.feed(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32002,"message":"no existe"}}"#);
        assert!(q.fatal.as_deref().is_some_and(|f| f.contains("no existe")));
    }

    #[test]
    fn sin_cuenta_inicia_sesion_y_reintenta() {
        let mut p = proto();
        p.feed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"chat-gpt","name":"ChatGPT"}]}}"#);
        p.feed(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"auth"}}"#);
        let auth = line(p.take_out().last().unwrap());
        assert_eq!((auth["method"].as_str(), auth["params"]["methodId"].as_str()), (Some("authenticate"), Some("chat-gpt")));
        p.feed(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#);
        assert_eq!(line(&p.take_out()[0])["method"], "session/new");
        p.feed(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"auth"}}"#);
        assert!(p.fatal.is_some(), "solo se reintenta una vez");
    }

    #[test]
    fn modo_y_modelo() {
        let mut p = open();
        assert_eq!(p.set_model("x").unwrap_err().kind(), io::ErrorKind::Unsupported, "sin selector de modelo");
        let id = p.set_mode("read-only").unwrap();
        assert_eq!(line(&p.take_out()[0])["params"]["modeId"], "read-only");
        let ev = p.feed(&format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#));
        assert_eq!(ev, [Event::Mode("read-only".into()), Event::Control { id, error: None, data: Value::Null }]);
        let ev = p.feed(&update(r#"{"sessionUpdate":"current_mode_update","currentModeId":"auto"}"#));
        assert_eq!(ev, [Event::Mode("auto".into())]);
    }

    #[test]
    fn modos_como_selector_de_configuracion() {
        // Respuesta recortada de `opencode acp` 2.5.0: los modos van en `configOptions`, sin `modes`.
        let mut p = proto();
        p.feed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#);
        let ev = p.feed(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"ses_1","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"opencode/big-pickle","options":[{"value":"opencode/big-pickle","name":"Big Pickle"}]},{"id":"mode","name":"Session Mode","category":"mode","type":"select","currentValue":"build","options":[{"value":"build","name":"Build"},{"value":"plan","name":"Plan"}]}]}}"#);
        assert_eq!(ev, [Event::Init { session: "ses_1".into(), model: "opencode/big-pickle".into(), mode: "build".into(), commands: vec![] }]);
        assert_eq!(p.modes().len(), 2);
        p.take_out();
        p.set_mode("plan").unwrap();
        let l = line(&p.take_out()[0]);
        assert_eq!((l["method"].as_str(), l["params"]["configId"].as_str(), l["params"]["value"].as_str()), (Some("session/set_config_option"), Some("mode"), Some("plan")));
    }

    #[test]
    fn imagenes_al_formato_de_acp() {
        let blocks = to_acp(&json!([{"type":"text","text":"mira"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AQI="}}]));
        assert_eq!(blocks[1], json!({"type": "image", "mimeType": "image/png", "data": "AQI="}));
    }

    // Con el agente falso de verdad (`scripts/acp-falso.py`).

    const FAKE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/acp-falso.py");

    /// El agente falso. En Linux se ejecuta tal cual (`#!/usr/bin/env python3`); en Windows, como `python <script>`:
    /// sin `python` (Wine no lo trae) devuelve `None` y el test se salta, salvo en el CI de GitHub, donde falla.
    fn fake(args: &[&str], session: Option<&str>) -> Option<AcpChat> {
        #[cfg(unix)]
        let (program, mut argv) = (FAKE.to_string(), vec![]);
        #[cfg(windows)]
        let (program, mut argv) = {
            let Some(python) = crate::plataforma::find_program("python") else {
                assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "el CI de Windows no encuentra python");
                eprintln!("sin python: no se prueba");
                return None;
            };
            (python.to_string_lossy().into_owned(), vec![FAKE.to_string()])
        };
        argv.extend(args.iter().map(|s| s.to_string()));
        Some(AcpChat::spawn(&program, &argv, &std::env::temp_dir(), session, || {}).unwrap())
    }

    /// Eventos hasta que `stop` diga basta (o 20 s).
    fn until(chat: &AcpChat, mut stop: impl FnMut(&Event) -> bool) -> Vec<Event> {
        let (deadline, mut out) = (Instant::now() + Duration::from_secs(20), vec![]);
        loop {
            let e = chat.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("el agente falso no contesta");
            let done = stop(&e) || matches!(e, Event::Exited { .. });
            out.push(e);
            if done {
                return out;
            }
        }
    }

    #[test]
    fn turno_con_el_agente_falso() {
        let Some(chat) = fake(&["--trozos", "3", "--pausa", "0"], None) else { return };
        chat.send("hola, pide permiso").unwrap();
        let mut ev = until(&chat, |e| matches!(e, Event::Permission(_)));
        let Some(Event::Permission(p)) = ev.pop() else { panic!("{ev:?}") };
        assert!(ev.iter().any(|e| matches!(e, Event::Init { session, model, mode, .. } if session == "acp-falso-1" && model == "falso-1" && mode == "auto")));
        assert_eq!(options(&p).len(), 3);
        chat.answer(&p.id, &Answer::Allow { input: p.input.clone(), permissions: None }).unwrap();
        ev.extend(until(&chat, |e| matches!(e, Event::TurnEnd { .. })));
        assert_eq!(ev.last(), Some(&Event::TurnEnd { error: false, reason: "end_turn".into(), usage: serde_json::Value::Null }));
        assert_eq!(ev.iter().filter(|e| matches!(e, Event::Delta(_))).count(), 3);
        let items = all_items(&ev);
        assert!(matches!(&items[0], Item::User { text, .. } if text == "hola, pide permiso"), "{items:?}");
        assert!(items.iter().any(|i| matches!(i, Item::Tool { name, error: false, result: Some(_), edit: Some(_), .. } if name == "Edit")), "{items:?}");
        assert!(items.iter().any(|i| matches!(i, Item::Tool { name, result: Some(r), .. } if name == "Bash" && r.contains("a.txt"))));
        assert!(matches!(items.last(), Some(Item::Reply { text, .. }) if text == "palabra0 palabra1 palabra2 "));
        assert_eq!(chat.models().len(), 2);
        chat.set_model("falso-2").unwrap();
        let ev = until(&chat, |e| matches!(e, Event::Control { .. }));
        assert!(ev.iter().any(|e| matches!(e, Event::Init { model, .. } if model == "falso-2")), "{ev:?}");
        let (pid, rx) = (chat.pid(), chat.close());
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!crate::plataforma::alive(pid));
    }

    #[test]
    fn cancelar_con_el_agente_falso() {
        let Some(chat) = fake(&["--trozos", "1000", "--pausa", "0.01"], None) else { return };
        chat.send("largo").unwrap();
        until(&chat, |e| matches!(e, Event::Delta(_)));
        chat.interrupt().unwrap();
        let ev = until(&chat, |e| matches!(e, Event::TurnEnd { .. }));
        assert_eq!(ev.last(), Some(&Event::TurnEnd { error: false, reason: "cancelled".into(), usage: serde_json::Value::Null }));
        assert_eq!(all_items(&ev).last(), Some(&Item::Interrupted));
    }

    #[test]
    fn cargar_con_el_agente_falso() {
        let Some(chat) = fake(&[], Some("vieja")) else { return };
        let ev = until(&chat, |e| matches!(e, Event::Init { .. }));
        assert!(matches!(ev.last(), Some(Event::Init { session, .. }) if session == "vieja"));
        let items = all_items(&ev);
        let users: Vec<_> = items.iter().filter_map(|i| if let Item::User { text, .. } = i { Some(text.as_str()) } else { None }).collect();
        assert_eq!(users, ["hola", "adiós"]);
        assert!(matches!(&items[1], Item::Reply { text, .. } if text == "Hola, ¿qué tal?"), "{items:?}");
        assert!(matches!(&items[2], Item::Tool { name, .. } if name == "Read"));
    }

    #[test]
    fn sin_programa_dice_como_instalarlo() {
        let Err(e) = AcpChat::spawn("/no/existe/codex-acp", &[], Path::new("/"), None, || {}) else { panic!() };
        assert!(e.to_string().contains(INSTALL), "{e}");
    }

    /// Solo el saludo con `opencode acp` (no envía ningún mensaje: no gasta tokens):
    /// `cargo test -p arusty acp::tests::saludo_con_opencode -- --ignored`.
    #[test]
    #[ignore]
    fn saludo_con_opencode() {
        let chat = AcpChat::spawn("opencode", &["acp".into()], &std::env::temp_dir(), None, || {}).unwrap();
        let ev = until(&chat, |e| matches!(e, Event::Init { .. }));
        let Some(Event::Init { session, model, mode, .. }) = ev.last() else { panic!("{ev:?}") };
        eprintln!("opencode: sesión {session}, modelo «{model}», modo «{mode}», modos {:?}", chat.modes());
        assert!(!session.is_empty());
    }
}
