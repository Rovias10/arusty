//! Lógica del panel de chat, sin egui ni procesos: qué hacer con cada `Event` del motor y con cada mensaje que
//! escribe el usuario (cola, permisos, texto en curso, `/clear`). `chat_view` la pinta y ejecuta sus `Effect`.

use crate::chat::{Event, Permission};
use crate::conversation::Update;
use std::collections::VecDeque;

/// Lo que se envía a Claude: texto, o bloques (imágenes, la salida de un `!-comando`).
#[derive(Clone, Debug, PartialEq)]
pub enum Outgoing {
    Text(String),
    Blocks(serde_json::Value),
}

/// Un mensaje enviado con un turno en marcha que Claude aún no ha leído: lo lee en cuanto acaba la herramienta en curso
/// (`chat::steer_line`).
#[derive(Clone, Debug, PartialEq)]
pub struct Steer {
    /// `uuid` del mensaje: con él llega su estado (`Event::Command`) y se puede retirar.
    pub uuid: String,
    pub what: Outgoing,
}

impl Outgoing {
    /// El mensaje como `content` de `stream-json`.
    pub fn content(&self) -> serde_json::Value {
        match self {
            Outgoing::Text(t) => serde_json::json!(t),
            Outgoing::Blocks(b) => b.clone(),
        }
    }

    /// Lo que se enseña de él mientras espera.
    pub fn label(&self) -> String {
        match self {
            Outgoing::Text(t) => t.clone(),
            Outgoing::Blocks(b) => blocks_text(b).unwrap_or_else(|| "[salida de un comando]".into()),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Mensajes para la lista (`ConversationView::push`).
    Show(Update),
    /// `/clear`: vaciar la lista.
    ClearView,
    /// El panel pasa a esta sesión.
    Linked(String),
    /// Claude pide permiso: estado «permiso» y notificación.
    Asked(Permission),
    /// La tarjeta de permiso en pantalla ya no vale (Claude Code la retiró).
    Unasked,
    /// Enviar al motor.
    Send(Outgoing),
    /// Enviar al motor para el turno en marcha.
    Steer(Steer),
    /// Cambió `draft`.
    Draft,
    /// Una orden `/` que solo funciona en la consola: el panel cambia a la consola (como `Ctrl+Shift+J`).
    ToConsole,
    /// `/model <nombre>`: cambiar el modelo.
    SetModel(String),
    /// `/plan`: pasar al modo «plan».
    SetMode(String),
    /// Uso del plan de la cuenta, al día (`rate_limit_event`).
    Usage(Vec<crate::usage::Limit>),
    /// `/usage`, `/config` o `/mcp`: abrir la ventana de esa orden.
    OpenModal(&'static str),
    /// `/btw <pregunta>`: abrir una nota al margen con ella.
    Aside(String),
    /// El turno se paró por un error de la API (`Event::Failed`): estado y notificación, como el hook `StopFailure`.
    Failed(String),
}

/// El `input` de `AskUserQuestion` con `answers` (pregunta → etiqueta elegida o texto libre) añadido: así se contesta
/// el permiso con `Answer::Allow`.
pub fn question_answer(input: &serde_json::Value, picks: &[(String, String)]) -> serde_json::Value {
    let mut out = input.clone();
    let answers: serde_json::Map<String, serde_json::Value> = picks.iter().map(|(q, a)| (q.clone(), a.clone().into())).collect();
    out["answers"] = answers.into();
    out
}

/// Tiempo que una tarjeta de permiso o de pregunta tiene que llevar en pantalla para que 1, 2, 3… la contesten: así
/// un número que se estaba tecleando cuando apareció no aprueba nada.
pub const CARD_KEYS_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

pub fn card_keys_ready(shown_at: std::time::Instant, now: std::time::Instant) -> bool {
    now.saturating_duration_since(shown_at) >= CARD_KEYS_DELAY
}

/// Órdenes `/` que solo funcionan en la consola: la extensión de VS Code las resuelve ella misma con su tabla `kBt`
/// (`webview/index.js` de anthropic.claude-code 2.1.334) y no se las envía a Claude. En el chat cambian a la consola.
pub const CONSOLE_ONLY: &[&str] = &[
    "mcp", "config", "settings", "hooks", "memory", "permissions", "allowed-tools", "plugin", "plugins", "marketplace", "rewind",
    "checkpoint", "undo", "resume", "continue", "help", "bookmarks", "status", "skills", "login", "logout", "tasks", "workflows",
    "export", "fork", "sandbox", "chrome", "bug", "feedback", "btw", "focus", "copy", "remote-control", "rc", "design-login",
];

/// Qué hace el chat con un mensaje que es una orden `/`.
#[derive(Debug, PartialEq)]
pub enum Slash {
    /// Solo en la consola (`CONSOLE_ONLY`).
    Console,
    /// `/model`, con o sin nombre: el chat cambia el modelo.
    Model(Option<String>),
    /// `/plan`: el chat pasa al modo «plan». Con texto (`/plan texto`), además envía el texto.
    Plan(Option<String>),
    /// `/usage`, `/config` (o `/settings`) y `/mcp` sin argumentos: el chat abre su propia ventana, como el plugin.
    Modal(&'static str),
    /// `/btw <pregunta>`: el chat la contesta en una nota. Sin pregunta, la consola.
    Aside(String),
    /// Cualquier otra (`/compact`, `/clear`, las del usuario, las skills): va al agente. Con un agente ACP, todas.
    Claude,
}

/// Opciones de `/config` a partir del texto con que Claude Code contesta a `/config` sin argumentos: cada línea
/// `clave=a|b|c` da la clave y sus valores; `clave=<value>`, la clave sin valores fijos (se escribe).
pub fn config_options(text: &str) -> Vec<(String, Vec<String>)> {
    text.lines()
        .filter_map(|l| {
            let (key, values) = l.trim().split_once('=')?;
            if key.is_empty() || key.contains(char::is_whitespace) || key.starts_with('/') {
                return None;
            }
            let values = if values.starts_with('<') { vec![] } else { values.split('|').map(String::from).collect() };
            Some((key.to_string(), values))
        })
        .collect()
}

/// Estado de un servidor en la salida de `claude mcp list`.
#[derive(Debug, PartialEq)]
pub enum McpStatus {
    Connected,
    NeedsAuth,
    /// Cualquier otro estado («✘ Failed to connect», «⏸ Pending approval»…), tal cual.
    Other(String),
}

/// Un servidor de `claude mcp list`: su nombre (lo que pide `claude mcp login`), a qué apunta y su estado.
#[derive(Debug, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub target: String,
    pub status: McpStatus,
}

/// Lee las líneas `<nombre>: <destino> - <estado>` de `claude mcp list`. El nombre puede llevar `:`
/// (`plugin:context7:context7`): se corta en el primer `": "`. Las líneas sin esa forma se ignoran.
pub fn parse_mcp_list(text: &str) -> Vec<McpServer> {
    text.lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(": ")?;
            let (target, status) = rest.rsplit_once(" - ")?;
            let status = status.trim();
            let status = if status.contains("Connected") {
                McpStatus::Connected
            } else if status.contains("Needs authentication") {
                McpStatus::NeedsAuth
            } else {
                McpStatus::Other(status.to_string())
            };
            Some(McpServer { name: name.trim().to_string(), target: target.trim().to_string(), status })
        })
        .collect()
}

/// Valores de `~/.claude/settings.json` que puede enseñar la ventana de `/config`: las claves con texto, número o
/// booleano. Claude Code solo guarda ahí las que se cambiaron; las demás valen lo de por defecto.
pub fn current_config(json: &str) -> std::collections::HashMap<String, String> {
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str(json) else { return Default::default() };
    root.into_iter()
        .filter_map(|(k, v)| match v {
            serde_json::Value::String(s) => Some((k, s)),
            serde_json::Value::Bool(_) | serde_json::Value::Number(_) => Some((k, v.to_string())),
            _ => None,
        })
        .collect()
}

impl ChatState {
    /// Envía `text` a Claude Code sin pasar por las órdenes `/` del chat ni enseñarlo como mensaje pendiente: las
    /// órdenes de las ventanas (`/usage`, `/config clave=valor`…) que resuelve Claude Code sin el modelo.
    pub fn submit_silent(&mut self, text: &str) -> Option<Effect> {
        let e = self.enqueue(Outgoing::Text(text.to_string()));
        self.pending.retain(|p| p != text);
        e
    }
}

/// Lo que se pinta de un mensaje con adjuntos hasta que Claude lo devuelve: su texto y `[imagen]` por imagen. `None`
/// con los bloques de un `!-comando`, que ya salen en su fila.
fn blocks_text(b: &serde_json::Value) -> Option<String> {
    let parts: Vec<&str> = b
        .as_array()?
        .iter()
        .filter_map(|x| match x["type"].as_str()? {
            "text" => x["text"].as_str().filter(|t| !t.trim().is_empty()),
            "image" => Some("[imagen]"),
            _ => None,
        })
        .collect();
    (!parts.first()?.starts_with("<bash-input>")).then(|| parts.join("\n\n"))
}

/// `text` sin espacios en los extremos y con cada imagen (`![imagen](ruta)`, como la deja `conversation::Reader`) como
/// `[imagen]`: así se reconoce un mensaje pendiente cuando Claude lo devuelve.
pub fn plain(text: &str) -> String {
    text.trim().split("\n\n").map(|p| if p.starts_with("![imagen](") { "[imagen]" } else { p }).collect::<Vec<_>>().join("\n\n")
}

/// La orden `/` de un mensaje; `None` si no empieza por `/`.
pub fn slash(text: &str) -> Option<Slash> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, arg) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(n, a)| (n, a.trim()));
    Some(match name {
        "usage" | "cost" if arg.is_empty() => Slash::Modal("usage"),
        "config" | "settings" if arg.is_empty() => Slash::Modal("config"),
        "mcp" if arg.is_empty() => Slash::Modal("mcp"),
        "config" | "settings" => Slash::Claude,
        "btw" if !arg.is_empty() => Slash::Aside(arg.to_string()),
        n if CONSOLE_ONLY.contains(&n) => Slash::Console,
        "model" => Slash::Model((!arg.is_empty()).then(|| arg.to_string())),
        "plan" => Slash::Plan((!arg.is_empty()).then(|| arg.to_string())),
        _ => Slash::Claude,
    })
}

/// El mensaje es una orden que resuelve el chat o la consola (no va a Claude): con adjuntos también.
pub fn is_local_command(text: &str) -> bool {
    matches!(slash(text), Some(Slash::Console | Slash::Model(Some(_)) | Slash::Plan(None) | Slash::Modal(_) | Slash::Aside(_)))
}

/// Modos de permisos en el orden en que los recorre `Shift+Tab`.
pub const MODES: [&str; 4] = ["auto", "default", "acceptEdits", "plan"];

/// El modo que sigue a `mode` (`Shift+Tab` o clic en su pastilla). Uno desconocido pasa a «auto».
pub fn next_mode(mode: &str) -> &'static str {
    MODES.iter().position(|m| *m == mode).map_or(MODES[0], |i| MODES[(i + 1) % MODES.len()])
}

/// Nombre corto de un modelo para enseñarlo: `claude-sonnet-4-5-20250929` → «Sonnet 4.5», `opus` → «Opus». Quita
/// `claude-`, `[1m]` y la fecha final, y une las versiones con un punto. Uno desconocido sale tal cual, sin `claude-`.
pub fn model_label(id: &str) -> String {
    let id = id.strip_prefix("claude-").unwrap_or(id);
    let mut parts: Vec<&str> = id.trim_end_matches("[1m]").split('-').collect();
    let digits = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if parts.len() > 1 && parts.last().is_some_and(|p| p.len() == 8 && digits(p)) {
        parts.pop();
    }
    let family = ["opus", "sonnet", "haiku", "fable"].into_iter().find(|f| parts[0].eq_ignore_ascii_case(f));
    match family {
        Some(f) if parts[1..].iter().all(digits) => {
            let name = f[..1].to_uppercase() + &f[1..];
            if parts.len() == 1 { name } else { format!("{name} {}", parts[1..].join(".")) }
        }
        _ => id.to_string(),
    }
}

#[derive(Debug, Default)]
pub struct ChatState {
    pub session: String,
    pub model: String,
    pub mode: String,
    /// Órdenes `/` de `system/init`.
    pub commands: Vec<String>,
    /// El agente habla ACP (Codex): las órdenes `/` van todas a él, sin las del chat de Claude (`slash_of`).
    pub acp: bool,
    /// Hay un turno en curso: lo que se escriba va a la cola.
    pub busy: bool,
    pub queue: Vec<Outgoing>,
    /// Mensajes del turno en marcha que Claude aún no ha leído.
    pub steering: Vec<Steer>,
    /// Permiso en pantalla.
    pub permission: Option<Permission>,
    /// Permisos que llegaron con otro en pantalla (agentes en paralelo): salen, en orden, al contestar el anterior.
    pub waiting: VecDeque<Permission>,
    /// Texto que el modelo está escribiendo.
    pub draft: String,
    /// El proceso salió: el final de su stderr.
    pub exited: Option<String>,
    /// Mensajes enviados que Claude aún no ha devuelto: se pintan al momento, al final de la lista.
    pub pending: Vec<String>,
    /// Mensajes del usuario de la sesión, para recuperarlos con ↑ y ↓; `hist_pos` es el que está en el cuadro.
    history: Vec<String>,
    hist_pos: Option<usize>,
}

impl ChatState {
    pub fn new(session: String) -> ChatState {
        ChatState { session, ..Default::default() }
    }

    /// La orden `/` de un mensaje para este chat: con Claude, `slash`; con un agente ACP, toda orden va al agente.
    pub fn slash_of(&self, text: &str) -> Option<Slash> {
        if self.acp { text.trim().starts_with('/').then_some(Slash::Claude) } else { slash(text) }
    }

    pub fn on_event(&mut self, e: Event) -> Vec<Effect> {
        let mut out = vec![];
        match e {
            Event::Init { session, model, mode, commands } => {
                if session != self.session {
                    self.session = session.clone();
                    out.push(Effect::Linked(session));
                }
                (self.model, self.mode, self.commands) = (model, mode, commands);
                // Claude Code también empieza turnos solo: con lo escrito en el anterior o al acabar un agente. Un agente ACP
                // manda su `Init` al abrir la sesión, sin turno.
                if !self.acp {
                    (self.busy, self.exited) = (true, None);
                }
            }
            Event::Items(u) => {
                self.remember(&u);
                for item in &u.appended {
                    if let crate::conversation::Item::User { text, .. } = item
                        && let Some(i) = self.pending.iter().position(|p| plain(p) == plain(text))
                    {
                        self.pending.remove(i);
                    }
                    // Sin `Event::Command` (un Claude Code antiguo), el mensaje que vuelve ya está leído.
                    if let crate::conversation::Item::User { text, .. } | crate::conversation::Item::Steer { text, .. } = item
                        && let Some(i) = self.steering.iter().position(|s| plain(&s.what.label()) == plain(text))
                    {
                        self.steering.remove(i);
                    }
                }
                out.push(Effect::Show(u));
                self.clear_draft(&mut out);
            }
            Event::Delta(text) => {
                self.draft.push_str(&text);
                out.push(Effect::Draft);
            }
            Event::Permission(p) => {
                match self.permission {
                    Some(_) => self.waiting.push_back(p.clone()),
                    None => self.permission = Some(p.clone()),
                }
                out.push(Effect::Asked(p));
            }
            Event::PermissionGone(id) => {
                self.waiting.retain(|p| p.id != id);
                if self.permission.as_ref().is_some_and(|p| p.id == id) {
                    self.permission = self.waiting.pop_front();
                    out.push(Effect::Unasked);
                }
            }
            // `queued`: sigue esperando. Con cualquier otro estado, Claude ya lo leyó o Claude Code lo descartó.
            Event::Command { uuid, state } => {
                if state != "queued" {
                    self.steering.retain(|s| s.uuid != uuid);
                }
            }
            Event::TurnEnd { .. } => {
                // Un permiso del turno se pierde con él (Esc): su petición ya no existe. El de un agente en segundo plano
                // sigue esperando; si ese agente acaba antes, Claude Code lo retira (`PermissionGone`).
                self.waiting.retain(|p| p.agent);
                if self.permission.as_ref().is_some_and(|p| !p.agent) {
                    self.permission = self.waiting.pop_front();
                    out.extend(self.permission.clone().map(Effect::Asked));
                }
                self.pending.clear();
                self.clear_draft(&mut out);
                // Con lo que quedó sin leer, Claude Code empieza solo el turno siguiente.
                self.busy = !self.steering.is_empty();
                if !self.busy && !self.queue.is_empty() {
                    let next = self.queue.remove(0);
                    out.push(self.send(next));
                }
            }
            Event::Reset => {
                self.pending.clear();
                out.push(Effect::ClearView);
            }
            Event::Mode(mode) => self.mode = mode,
            Event::Usage(limits) => out.push(Effect::Usage(limits)),
            Event::Exited { stderr } => {
                self.exited = Some(stderr);
                (self.busy, self.permission) = (false, None);
                self.waiting.clear();
                // Lo que no llegó a leer vuelve a la cola, delante: sale con el siguiente mensaje.
                let unread = std::mem::take(&mut self.steering);
                self.queue.splice(0..0, unread.into_iter().map(|s| s.what));
                self.pending.clear();
                self.clear_draft(&mut out);
            }
            Event::Failed(detail) => out.push(Effect::Failed(detail)),
            Event::Control { .. } | Event::Unsupported(_) | Event::Task(_) | Event::Pushed(_) | Event::Spent(_) | Event::Total(_) | Event::ExtraUsage | Event::Mcp { .. } => {}
        }
        out
    }

    fn clear_draft(&mut self, out: &mut Vec<Effect>) {
        if !self.draft.is_empty() {
            self.draft.clear();
            out.push(Effect::Draft);
        }
    }

    fn send(&mut self, o: Outgoing) -> Effect {
        (self.busy, self.exited) = (true, None);
        // Una orden `/` no vuelve como mensaje del usuario: su burbuja no se quitaría hasta el final del turno.
        let shown = match &o {
            Outgoing::Text(t) if !t.trim_start().starts_with('/') => Some(t.clone()),
            Outgoing::Text(_) => None,
            Outgoing::Blocks(b) => blocks_text(b),
        };
        self.pending.extend(shown);
        Effect::Send(o)
    }

    /// Historial de ↑ y ↓ desde cero con los mensajes de `u` (el historial de la sesión, también al releerlo).
    pub fn load_history(&mut self, u: &Update) {
        (self.history, self.hist_pos) = (vec![], None);
        self.remember(u);
    }

    /// Guarda los mensajes del usuario de `u` (historial al abrir o los que devuelve Claude) para ↑ y ↓.
    pub fn remember(&mut self, u: &Update) {
        for item in &u.appended {
            // Sin las imágenes (`![imagen](ruta)`): ↑ recupera lo que se escribió; un mensaje solo con imagen no se guarda.
            if let crate::conversation::Item::User { text, .. } | crate::conversation::Item::Steer { text, .. } = item {
                let text = text.trim().split("\n\n").filter(|p| !p.starts_with("![imagen](")).collect::<Vec<_>>().join("\n\n");
                // Lo señalado en el Lienzo tampoco: no se escribió, y va atado a sus recortes.
                if !text.is_empty() && crate::lienzo_marks::told(&text).is_none() && self.history.last() != Some(&text) {
                    self.history.push(text);
                }
            }
        }
    }

    /// ↑ en el cuadro de escribir: el mensaje anterior. Solo con el cuadro vacío o con un mensaje ya recuperado
    /// sin tocar: nunca pisa lo que el usuario está escribiendo.
    pub fn history_prev(&mut self, current: &str) -> Option<String> {
        let pos = match self.hist_pos {
            Some(p) if self.history.get(p).map(String::as_str) == Some(current) => p.checked_sub(1)?,
            // Con el cuadro vacío (también tras borrar uno recuperado), se empieza otra vez por el último.
            _ if current.is_empty() => self.history.len().checked_sub(1)?,
            _ => return None,
        };
        self.hist_pos = Some(pos);
        Some(self.history[pos].clone())
    }

    /// ↓: el mensaje siguiente; pasado el último, el cuadro vuelve a quedar vacío.
    pub fn history_next(&mut self, current: &str) -> Option<String> {
        let p = self.hist_pos.filter(|&p| self.history.get(p).map(String::as_str) == Some(current))?;
        if p + 1 < self.history.len() {
            self.hist_pos = Some(p + 1);
            Some(self.history[p + 1].clone())
        } else {
            self.hist_pos = None;
            Some(String::new())
        }
    }

    /// Texto del cuadro de escribir. Vacío o solo espacios: nada. Libre: `Send`. Trabajando: `Steer`, y Claude lo lee en
    /// el siguiente paso; una orden `/` y un agente ACP esperan en la cola al final del turno.
    /// Con cola y libre (el proceso salió con mensajes en cola), se envía el primero de la cola y el texto espera.
    pub fn submit(&mut self, text: &str) -> Option<Effect> {
        if text.trim().is_empty() {
            return None;
        }
        self.hist_pos = None;
        // Las órdenes que resuelve el chat (o la consola) no van a Claude ni empiezan un turno. `/model` sin nombre sí va:
        // Claude Code contesta con la lista de modelos.
        match self.slash_of(text) {
            Some(Slash::Console) => return Some(Effect::ToConsole),
            Some(Slash::Model(Some(m))) => return Some(Effect::SetModel(m)),
            Some(Slash::Plan(_)) => return Some(Effect::SetMode("plan".into())),
            Some(Slash::Modal(kind)) => return Some(Effect::OpenModal(kind)),
            Some(Slash::Aside(question)) => return Some(Effect::Aside(question)),
            _ => {}
        }
        self.enqueue(Outgoing::Text(text.to_string()))
    }

    /// Quita de la cola el mensaje `index` (✕ en la cola). Un índice que no existe no hace nada.
    pub fn unqueue(&mut self, index: usize) {
        if index < self.queue.len() {
            self.queue.remove(index);
        }
    }

    /// Un mensaje con adjuntos (`attach::blocks`): se envía o se encola como `submit`.
    pub fn submit_blocks(&mut self, content: serde_json::Value) -> Option<Effect> {
        self.hist_pos = None;
        self.enqueue(Outgoing::Blocks(content))
    }

    /// Con un turno en marcha, al turno (`Steer`); si no, a la cola, y se envía el primero de la cola. Detrás de algo que
    /// ya espera en la cola, también a la cola: los mensajes llegan en el orden en que se escribieron.
    fn enqueue(&mut self, o: Outgoing) -> Option<Effect> {
        let slash = matches!(&o, Outgoing::Text(t) if t.trim_start().starts_with('/'));
        if self.busy && !self.acp && !slash && self.queue.is_empty() {
            let s = Steer { uuid: crate::sidebar::new_session_id(), what: o };
            self.steering.push(s.clone());
            return Some(Effect::Steer(s));
        }
        self.queue.push(o);
        if self.busy {
            return None;
        }
        let next = self.queue.remove(0);
        Some(self.send(next))
    }

    /// Quita el permiso en pantalla y devuelve su id; `None` si no había. El siguiente de `waiting` ocupa su sitio.
    pub fn answered(&mut self) -> Option<String> {
        let id = self.permission.take().map(|p| p.id)?;
        self.permission = self.waiting.pop_front();
        Some(id)
    }

    /// «Compactar…»: envía (o encola) `/compact <instrucciones>`, como cualquier mensaje. Nunca es automático.
    pub fn compact(&mut self, instructions: &str) -> Option<Effect> {
        self.submit(&compact_command(instructions))
    }
}

/// Instrucciones de «Compactar…» antes de que el usuario las edite.
pub const COMPACT_DEFAULT: &str = "Conserva sin resumir las decisiones tomadas y su motivo, las rutas de los ficheros tocados, los comandos ejecutados, los errores encontrados y las tareas pendientes.";

/// `/compact` con las instrucciones en una sola línea; sin instrucciones, `/compact` solo.
pub fn compact_command(instructions: &str) -> String {
    let one_line = instructions.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.is_empty() { "/compact".to_string() } else { format!("/compact {one_line}") }
}

/// Borrador del relevo a una sesión nueva, sin llamar al modelo: el último texto de Claude y los ficheros cambiados.
/// El usuario lo edita antes de enviarlo.
pub fn relay_draft(last_reply: &str, files: &[String]) -> String {
    let mut out = String::from("Seguimos una sesión anterior. Esto es lo último que dijiste:\n\n");
    out.push_str(last_reply.trim());
    if !files.is_empty() {
        out.push_str("\n\nFicheros cambiados en esa sesión:\n");
        for f in files {
            out.push_str(&format!("- {f}\n"));
        }
    }
    out.push_str("\n\nSiguiente paso: ");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lista_de_servidores_mcp() {
        let out = "Checking MCP server health…\n\nclaude.ai Slack: https://mcp.slack.com/mcp - ! Needs authentication\n\
plugin:context7:context7: https://mcp.context7.com/mcp?client=x (HTTP) - ✔ Connected\n\
jev: npx -y jev-mcp - ✘ Failed to connect\n";
        let l = parse_mcp_list(out);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0], McpServer { name: "claude.ai Slack".into(), target: "https://mcp.slack.com/mcp".into(), status: McpStatus::NeedsAuth });
        assert_eq!(l[1].name, "plugin:context7:context7");
        assert_eq!(l[1].status, McpStatus::Connected);
        assert_eq!(l[2].target, "npx -y jev-mcp");
        assert_eq!(l[2].status, McpStatus::Other("✘ Failed to connect".into()));
        assert!(parse_mcp_list("No MCP servers configured. Use `claude mcp add` to add a server.").is_empty());
    }

    #[test]
    fn compactar_envia_la_orden_con_las_instrucciones() {
        let mut s = ChatState::new("s1".into());
        assert_eq!(s.compact("guarda\n los  ficheros"), Some(Effect::Send(Outgoing::Text("/compact guarda los ficheros".into()))));
        assert_eq!(compact_command("  "), "/compact");
        // Con un turno en marcha va a la cola, como un mensaje.
        let mut s = ChatState::new("s1".into());
        s.busy = true;
        assert_eq!(s.compact(COMPACT_DEFAULT), None);
        assert_eq!(s.queue, vec![Outgoing::Text(compact_command(COMPACT_DEFAULT))]);
    }

    #[test]
    fn el_relevo_lleva_la_ultima_respuesta_y_los_ficheros() {
        let d = relay_draft(" Hecho el parser. ", &["src/a.rs".into()]);
        assert!(d.contains("Hecho el parser.\n\nFicheros cambiados"));
        assert!(d.contains("- src/a.rs"));
        assert!(!relay_draft("x", &[]).contains("Ficheros"));
    }
    use crate::conversation::Item;
    use serde_json::json;

    #[test]
    fn nombre_corto_del_modelo() {
        assert_eq!(model_label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_label("claude-sonnet-4-5-20250929"), "Sonnet 4.5");
        assert_eq!(model_label("claude-haiku-4-5"), "Haiku 4.5");
        assert_eq!(model_label("opus"), "Opus");
        assert_eq!(model_label("claude-fable-5-2"), "Fable 5.2");
        assert_eq!(model_label("claude-opus-5-5[1m]"), "Opus 5.5");
        assert_eq!(model_label("claude-falso-1"), "falso-1", "desconocido: tal cual, sin claude-");
        assert_eq!(model_label("default"), "default");
        assert_eq!(model_label(""), "");
    }

    fn turn_end(error: bool) -> Event {
        Event::TurnEnd { error, reason: if error { "aborted_streaming".into() } else { "completed".into() }, usage: serde_json::Value::Null }
    }

    fn perm() -> Permission {
        Permission { id: "r1".into(), tool: "Write".into(), input: json!({}), description: None, suggestions: json!([]), ..Default::default() }
    }

    #[test]
    fn no_envia_vacio() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.submit("  \n"), None);
        assert!(s.queue.is_empty() && !s.busy);
    }

    #[test]
    fn envia_si_esta_libre() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.submit("hola"), Some(Effect::Send(Outgoing::Text("hola".into()))));
        assert!(s.busy);
    }

    #[test]
    fn encola_si_trabaja() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        assert_eq!(s.submit("/compact"), None, "una orden espera al final del turno");
        assert_eq!(s.submit("b"), None, "detrás de lo que ya espera, también");
        assert_eq!(s.queue.len(), 2);
        assert!(s.on_event(turn_end(false)).contains(&Effect::Send(Outgoing::Text("/compact".into()))));
        assert!(s.queue.len() == 1 && s.busy);
        let mut acp = ChatState { acp: true, ..ChatState::new("s".into()) };
        acp.submit("a");
        assert_eq!(acp.submit("b"), None, "un agente ACP no lee a mitad de turno");
    }

    fn state_of(uuid: &str, state: &str) -> Event {
        Event::Command { uuid: uuid.into(), state: state.into() }
    }

    /// Secuencia real de Claude Code 2.1.354: el mensaje sale al momento, Claude lo lee al acabar la herramienta y el
    /// turno sigue.
    #[test]
    fn lo_escrito_con_un_turno_en_marcha_entra_en_el() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        let Some(Effect::Steer(m)) = s.submit("b") else { panic!("tiene que salir ya") };
        assert_eq!((m.what.label().as_str(), s.queue.len(), s.steering.len()), ("b", 0, 1));
        assert_eq!(s.pending, ["a"], "aún no está en la lista: Claude no lo ha leído");
        s.on_event(state_of(&m.uuid, "queued"));
        assert_eq!(s.steering.len(), 1);
        s.on_event(state_of(&m.uuid, "started"));
        assert!(s.steering.is_empty() && s.busy);
        s.on_event(turn_end(false));
        assert!(!s.busy, "un solo turno");
    }

    /// Sin leer al acabar o al cortar el turno, Claude Code empieza otro con él: el chat sigue ocupado.
    #[test]
    fn lo_que_queda_sin_leer_empieza_el_turno_siguiente() {
        for cut in [false, true] {
            let mut s = ChatState::new("s".into());
            s.submit("a");
            let Some(Effect::Steer(m)) = s.submit("b") else { panic!() };
            assert!(!s.on_event(turn_end(cut)).iter().any(|e| matches!(e, Effect::Send(_))), "no se envía dos veces");
            assert!(s.busy);
            s.on_event(state_of(&m.uuid, "started"));
            s.on_event(Event::Init { session: "s".into(), model: "m".into(), mode: "auto".into(), commands: vec![] });
            assert!(s.busy && s.steering.is_empty());
            s.on_event(turn_end(false));
            assert!(!s.busy);
        }
    }

    #[test]
    fn un_mensaje_retirado_o_devuelto_deja_de_esperar() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        let Some(Effect::Steer(m)) = s.submit("b") else { panic!() };
        s.on_event(state_of(&m.uuid, "cancelled"));
        assert!(s.steering.is_empty());
        s.submit("c");
        s.on_event(user_items(&["c"]));
        assert!(s.steering.is_empty(), "un Claude Code sin estados: vuelve el mensaje");
    }

    #[test]
    fn si_el_proceso_sale_lo_no_leido_vuelve_a_la_cola() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.submit("b");
        s.on_event(Event::Exited { stderr: String::new() });
        assert_eq!(s.queue, [Outgoing::Text("b".into())]);
        assert!(s.steering.is_empty() && !s.busy);
    }

    #[test]
    fn dos_permisos_a_la_vez_salen_uno_tras_otro() {
        let other = Permission { id: "r2".into(), ..perm() };
        let mut s = ChatState::new("s".into());
        s.on_event(Event::Permission(perm()));
        s.on_event(Event::Permission(other.clone()));
        assert_eq!(s.permission.as_ref().map(|p| p.id.as_str()), Some("r1"), "el que estaba en pantalla sigue");
        assert_eq!(s.answered(), Some("r1".into()));
        assert_eq!(s.permission, Some(other), "el segundo no se pierde");
        assert_eq!(s.answered(), Some("r2".into()));
        assert_eq!(s.answered(), None);
    }

    #[test]
    fn un_permiso_retirado_quita_su_tarjeta() {
        let mut s = ChatState::new("s".into());
        s.on_event(Event::Permission(perm()));
        s.on_event(Event::Permission(Permission { id: "r2".into(), ..perm() }));
        assert!(s.on_event(Event::PermissionGone("r2".into())).is_empty(), "el que esperaba se quita sin más");
        assert_eq!(s.on_event(Event::PermissionGone("r1".into())), [Effect::Unasked]);
        assert!(s.permission.is_none() && s.waiting.is_empty());
    }

    #[test]
    fn un_turno_que_empieza_claude_solo_cuenta_como_trabajo() {
        let mut s = ChatState::new("s".into());
        s.on_event(Event::Init { session: "s".into(), model: "m".into(), mode: "auto".into(), commands: vec![] });
        assert!(s.busy, "al acabar un agente en segundo plano, Claude sigue sin que nadie escriba");
        s.on_event(turn_end(false));
        assert!(!s.busy);
    }

    #[test]
    fn la_cola_sigue_tras_interrumpir() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.submit("/b");
        assert!(s.on_event(turn_end(true)).contains(&Effect::Send(Outgoing::Text("/b".into()))));
        assert!(s.queue.is_empty() && s.busy);
        assert!(!s.on_event(turn_end(false)).iter().any(|e| matches!(e, Effect::Send(_))));
        assert!(!s.busy);
    }

    #[test]
    fn delta_y_mensaje() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.on_event(Event::Delta("Ho".into())), [Effect::Draft]);
        s.on_event(Event::Delta("la".into()));
        assert_eq!(s.draft, "Hola");
        let u = Update { appended: vec![Item::Note { text: "Hola".into(), author: None, at_ms: 0 }], ..Default::default() };
        let effects = s.on_event(Event::Items(u));
        assert!(matches!(&effects[..], [Effect::Show(_), Effect::Draft]));
        assert!(s.draft.is_empty());
    }

    #[test]
    fn clear_cambia_de_sesion() {
        let mut s = ChatState::new("s1".into());
        assert_eq!(s.on_event(Event::Reset), [Effect::ClearView]);
        let init = Event::Init { session: "s2".into(), model: "m".into(), mode: "auto".into(), commands: vec!["clear".into()] };
        assert!(s.on_event(init).contains(&Effect::Linked("s2".into())));
        assert_eq!((s.session.as_str(), s.model.as_str(), s.mode.as_str()), ("s2", "m", "auto"));
        assert_eq!(s.commands, ["clear"]);
        let again = Event::Init { session: "s2".into(), model: "m".into(), mode: "auto".into(), commands: vec![] };
        assert!(!s.on_event(again).iter().any(|e| matches!(e, Effect::Linked(_))), "la misma sesión no se vuelve a enlazar");
    }

    #[test]
    fn permiso_y_respuesta() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.on_event(Event::Permission(perm())), [Effect::Asked(perm())]);
        assert_eq!(s.answered(), Some("r1".into()));
        assert_eq!(s.answered(), None);
    }

    #[test]
    fn el_fin_del_turno_quita_el_permiso() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.on_event(Event::Permission(perm()));
        s.on_event(turn_end(true));
        assert!(s.permission.is_none(), "tras Esc la tarjeta no puede seguir");
    }

    #[test]
    fn el_permiso_de_un_agente_en_segundo_plano_sobrevive_al_turno() {
        let of = |id: &str, agent| Permission { id: id.into(), agent, ..perm() };
        let mut s = ChatState::new("s".into());
        s.submit("lanza un agente");
        for p in [of("turno", false), of("agente", true), of("otro del turno", false)] {
            s.on_event(Event::Permission(p));
        }
        let out = s.on_event(turn_end(false));
        assert_eq!(s.permission.as_ref().map(|p| p.id.as_str()), Some("agente"));
        assert!(s.waiting.is_empty() && matches!(&out[..], [Effect::Asked(p)] if p.id == "agente"), "{out:?}");
        assert!(s.on_event(turn_end(false)).is_empty(), "ya estaba en pantalla: no se vuelve a avisar");
        assert_eq!(s.permission.as_ref().map(|p| p.id.as_str()), Some("agente"));
        s.on_event(Event::PermissionGone("agente".into()));
        assert!(s.permission.is_none(), "el agente acabó");
    }

    fn user_items(texts: &[&str]) -> Event {
        Event::Items(Update { appended: texts.iter().map(|t| Item::User { text: t.to_string(), at_ms: 0 }).collect(), ..Default::default() })
    }

    #[test]
    fn el_mensaje_enviado_sale_al_momento() {
        let mut s = ChatState::new("s".into());
        s.submit("hola");
        assert_eq!(s.pending, ["hola"], "se pinta antes de que Claude lo devuelva");
        s.on_event(user_items(&["hola"]));
        assert!(s.pending.is_empty(), "al volver de Claude ya está en la lista");
        s.on_event(turn_end(false));
        s.submit("otro");
        assert_eq!(s.pending, ["otro"]);
        s.on_event(Event::Exited { stderr: String::new() });
        assert!(s.pending.is_empty());
    }

    #[test]
    fn flechas_recuperan_mensajes_anteriores() {
        let mut s = ChatState::new("s".into());
        s.on_event(user_items(&["uno", "dos"]));
        assert_eq!(s.history_prev(""), Some("dos".to_string()));
        assert_eq!(s.history_prev("dos"), Some("uno".to_string()));
        assert_eq!(s.history_prev("uno"), None, "no hay más antiguos");
        assert_eq!(s.history_next("uno"), Some("dos".to_string()));
        assert_eq!(s.history_next("dos"), Some(String::new()), "pasado el último, el cuadro vuelve a estar vacío");
        assert_eq!(s.history_prev("escribiendo algo"), None, "con texto propio en el cuadro, ↑ no lo pisa");
    }

    #[test]
    fn borrar_un_mensaje_recuperado_no_bloquea_las_flechas() {
        let mut s = ChatState::new("s".into());
        s.on_event(user_items(&["uno", "dos"]));
        assert_eq!(s.history_prev(""), Some("dos".to_string()));
        // El usuario borra el texto recuperado: el cuadro vuelve a estar vacío.
        assert_eq!(s.history_prev(""), Some("dos".to_string()), "con el cuadro vacío, ↑ empieza otra vez por el último");
    }

    #[test]
    fn releer_el_historial_no_lo_duplica() {
        let mut s = ChatState::new("s".into());
        let u = || Update { appended: vec![Item::User { text: "a".into(), at_ms: 0 }, Item::User { text: "b".into(), at_ms: 0 }], ..Default::default() };
        s.load_history(&u());
        s.load_history(&u());
        assert_eq!(s.history_prev(""), Some("b".to_string()));
        assert_eq!(s.history_prev("b"), Some("a".to_string()));
        assert_eq!(s.history_prev("a"), None);
    }

    #[test]
    fn una_orden_no_deja_burbuja_pendiente() {
        let mut s = ChatState::new("s".into());
        s.submit("/compact");
        assert!(s.pending.is_empty(), "Claude no devuelve las órdenes / como mensaje");
    }

    #[test]
    fn un_mensaje_repetido_no_se_duplica_en_el_historial() {
        let mut s = ChatState::new("s".into());
        s.remember(&Update { appended: vec![Item::User { text: "a".into(), at_ms: 0 }], ..Default::default() });
        s.on_event(user_items(&["a"]));
        assert_eq!(s.history_prev(""), Some("a".to_string()));
        assert_eq!(s.history_prev("a"), None);
    }

    #[test]
    fn respuesta_a_una_pregunta() {
        let input = json!({"questions": [{"question": "¿Color?", "options": [{"label": "Rojo"}]}]});
        let out = question_answer(&input, &[("¿Color?".into(), "Rojo".into())]);
        assert_eq!(out["answers"]["¿Color?"], "Rojo");
        assert_eq!(out["questions"], input["questions"], "el resto del input no cambia");
    }

    #[test]
    fn quitar_de_la_cola() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.submit("/b");
        s.submit("/c");
        s.unqueue(0);
        assert_eq!(s.queue, [Outgoing::Text("/c".into())]);
        s.unqueue(5);
        assert_eq!(s.queue.len(), 1, "un índice que no existe no hace nada");
    }

    #[test]
    fn las_teclas_de_la_tarjeta_esperan_medio_segundo() {
        let t = std::time::Instant::now();
        assert!(!card_keys_ready(t, t), "una tecla que ya se estaba escribiendo no contesta la tarjeta");
        assert!(!card_keys_ready(t, t + std::time::Duration::from_millis(300)));
        assert!(card_keys_ready(t, t + CARD_KEYS_DELAY));
    }

    /// Lo enviado sale en la lista al momento, sin esperar a que Claude arranque o lo devuelva: también con el proceso
    /// cerrado y con adjuntos. Un `!-comando` no, porque ya sale en su fila.
    #[test]
    fn las_imagenes_no_salen_en_el_historial_del_cuadro() {
        let mut s = ChatState::new("s".into());
        s.on_event(user_items(&["mira\n\n![imagen](/tmp/x.png)", "![imagen](/tmp/y.png)"]));
        assert_eq!(s.history_prev(""), Some("mira".to_string()));
        assert_eq!(s.history_prev("mira"), None, "el mensaje solo con imagen no se guarda");
        assert_eq!(plain("mira\n\n![imagen](/tmp/x.png)"), "mira\n\n[imagen]", "la línea fija");
    }

    #[test]
    fn lo_enviado_se_pinta_sin_esperar_a_claude() {
        let mut s = ChatState::new("s".into());
        s.on_event(Event::Exited { stderr: String::new() });
        s.submit("hola");
        assert_eq!(s.pending, ["hola"], "con el proceso cerrado");
        s.on_event(turn_end(false));
        s.submit_blocks(crate::attach::blocks("mira", &[(vec![1, 2, 3], "image/png")], &[]));
        assert_eq!(s.pending, ["mira\n\n[imagen]"], "con una imagen");
        s.on_event(user_items(&["mira\n\n![imagen](/tmp/x.png)"]));
        assert!(s.pending.is_empty(), "al volver de Claude, con la imagen en la caché");
        s.on_event(turn_end(false));
        s.submit_blocks(crate::bang::blocks("ls", "a", ""));
        assert!(s.pending.is_empty(), "un !-comando sale en su fila");
    }

    #[test]
    fn un_mensaje_con_adjuntos_se_envia_o_se_encola() {
        let mut s = ChatState::new("s".into());
        let content = json!([{"type": "text", "text": "mira"}]);
        assert_eq!(s.submit_blocks(content.clone()), Some(Effect::Send(Outgoing::Blocks(content.clone()))));
        assert!(s.busy);
        assert!(matches!(s.submit_blocks(content.clone()), Some(Effect::Steer(m)) if m.what == Outgoing::Blocks(content.clone())), "también a mitad de turno");
        let mut acp = ChatState { acp: true, busy: true, ..ChatState::new("s".into()) };
        assert_eq!(acp.submit_blocks(content.clone()), None);
        assert_eq!(acp.queue, [Outgoing::Blocks(content)]);
    }

    #[test]
    fn ordenes_de_la_barra() {
        assert_eq!(slash("/hooks"), Some(Slash::Console));
        assert_eq!(slash("/model opus"), Some(Slash::Model(Some("opus".into()))));
        assert_eq!(slash("/model"), Some(Slash::Model(None)));
        assert_eq!(slash("/plan"), Some(Slash::Plan(None)));
        assert_eq!(slash("/plan revisa el login"), Some(Slash::Plan(Some("revisa el login".into()))));
        assert_eq!(slash("/compact"), Some(Slash::Claude));
        assert_eq!(slash("/btw ¿qué fichero era?"), Some(Slash::Aside("¿qué fichero era?".into())));
        assert_eq!(slash("/btw"), Some(Slash::Console));
        assert_eq!(slash("  /memory  "), Some(Slash::Console));
        assert_eq!(slash("hola /config"), None);
        assert_eq!(slash("/"), Some(Slash::Claude), "una barra sola va a Claude, que la ignora o contesta");
    }

    #[test]
    fn una_orden_de_consola_no_va_a_claude() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.submit("/hooks"), Some(Effect::ToConsole));
        assert!(!s.busy && s.queue.is_empty());
        assert_eq!(s.submit("/model haiku"), Some(Effect::SetModel("haiku".into())));
        assert_eq!(s.submit("/plan"), Some(Effect::SetMode("plan".into())));
        assert!(!s.busy, "cambiar el modelo o el modo no empieza un turno");
        assert!(matches!(s.submit("/compact"), Some(Effect::Send(_))));
    }

    #[test]
    fn una_orden_con_adjuntos_sigue_siendo_una_orden() {
        assert!(is_local_command("/config"));
        assert!(is_local_command("/model opus"));
        assert!(is_local_command("/plan"));
        assert!(!is_local_command("/compact"), "va a Claude");
        assert!(!is_local_command("mira esto"));
    }

    #[test]
    fn ordenes_con_ventana_propia() {
        assert_eq!(slash("/usage"), Some(Slash::Modal("usage")));
        assert_eq!(slash("/config"), Some(Slash::Modal("config")));
        assert_eq!(slash("/settings"), Some(Slash::Modal("config")));
        assert_eq!(slash("/mcp"), Some(Slash::Modal("mcp")));
        assert_eq!(slash("/config autoCompact=false"), Some(Slash::Claude), "con valor va a Claude Code, que la aplica");
        let mut s = ChatState::new("s".into());
        assert_eq!(s.submit("/usage"), Some(Effect::OpenModal("usage")));
        assert!(!s.busy);
    }

    #[test]
    fn opciones_de_config() {
        let text = "Usage: /config key=value [key=value ...]\n  autoCompact=true|false\n  editor=normal|vim\n  language=<value>\n";
        assert_eq!(
            config_options(text),
            [("autoCompact".to_string(), vec!["true".to_string(), "false".to_string()]), ("editor".into(), vec!["normal".into(), "vim".into()]), ("language".into(), vec![])]
        );
    }

    #[test]
    fn valores_actuales_de_config() {
        let v = current_config(r#"{"model": "opus[1m]", "outputStyle": "Concise", "verbose": false, "hooks": {}}"#);
        assert_eq!(v.get("model").map(String::as_str), Some("opus[1m]"));
        assert_eq!(v.get("verbose").map(String::as_str), Some("false"));
        assert!(!v.contains_key("hooks"), "solo valores sencillos");
        assert!(current_config("no es json").is_empty());
    }

    #[test]
    fn el_modo_siguiente() {
        assert_eq!(next_mode("auto"), "default");
        assert_eq!(next_mode("default"), "acceptEdits");
        assert_eq!(next_mode("acceptEdits"), "plan");
        assert_eq!(next_mode("plan"), "auto");
        assert_eq!(next_mode("raro"), "auto");
    }

    #[test]
    fn modo_nuevo() {
        let mut s = ChatState::new("s".into());
        assert!(s.on_event(Event::Mode("plan".into())).is_empty());
        assert_eq!(s.mode, "plan");
    }

    #[test]
    fn sale_el_proceso_y_avisa() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.on_event(Event::Permission(perm()));
        s.on_event(Event::Exited { stderr: "x".into() });
        assert!(!s.busy && s.permission.is_none());
        assert_eq!(s.exited.as_deref(), Some("x"));
        assert_eq!(s.submit("otra"), Some(Effect::Send(Outgoing::Text("otra".into()))), "tras salir se puede volver a enviar");
        assert_eq!(s.exited, None);
    }

    #[test]
    fn con_un_agente_acp_las_ordenes_van_todas_al_agente() {
        let mut s = ChatState { acp: true, ..ChatState::new("s".into()) };
        for o in ["/config", "/usage", "/mcp", "/hooks", "/model gpt-5", "/plan", "/compact"] {
            assert_eq!(s.slash_of(o), Some(Slash::Claude), "{o}");
            assert_eq!(s.submit(o), Some(Effect::Send(Outgoing::Text(o.into()))), "{o}");
            s.on_event(Event::TurnEnd { error: false, reason: "end_turn".into(), usage: serde_json::Value::Null });
        }
        assert_eq!(s.slash_of("hola"), None);
        let claude = ChatState::new("s".into());
        assert_eq!(claude.slash_of("/hooks"), Some(Slash::Console), "con Claude, igual que antes");
    }
}
