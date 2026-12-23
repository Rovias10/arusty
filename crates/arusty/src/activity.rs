//! En marcha: los agentes y las órdenes en segundo plano de una sesión, sin egui. Los datos llegan por `Event::Task`:
//! las líneas `system` de `chat::TASK_EVENTS` y la que añade `chat::Protocol` (`agent_line`).

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Lo que se queda en la franja una tarea que acaba bien o que se para.
pub const KEEP: Duration = Duration::from_secs(10);
/// Tiempo para el segundo clic de «Parar».
pub const CONFIRM_FOR: Duration = Duration::from_secs(3);
/// Un segundo clic antes de este tiempo es un doble clic: no para nada.
const CONFIRM_AFTER: Duration = Duration::from_millis(300);
/// Cada cuánto se pide la salida de la orden desplegada.
const OUTPUT_EVERY: Duration = Duration::from_secs(2);
/// Herramientas que recuerda cada agente.
const TOOLS_MAX: usize = 6;
/// Caracteres de cada texto que viene de Claude (nombre, resumen, lo que hace).
const TEXT_MAX: usize = 160;

/// `subtype` de la línea de un subagente (`agent_line`). No es de Claude Code.
const AGENT: &str = "arusty_agent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Agent,
    /// Una orden de Bash o un `Monitor`: su salida se puede leer con `get_task_output`.
    Shell,
    /// Workflows, herramientas MCP en segundo plano y lo que venga.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Paused,
    Done,
    Failed,
    Stopped,
    /// Ya no corre, pero Claude Code no dijo cómo acabó.
    Gone,
}

#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    /// `run_id`: una tarea reanudada conserva su id y estrena este. Se ordenan como texto. Vacío si no llega.
    run: String,
    pub kind: Kind,
    pub name: String,
    /// La herramienta que la lanzó espera a que acabe (`is_backgrounded: false`).
    foreground: bool,
    pub state: State,
    started: Instant,
    ended: Option<Instant>,
    pub tokens: u64,
    pub uses: u64,
    /// Lo que hace ahora («lee chat.rs») y la herramienta de la que sale.
    doing: String,
    tool: String,
    /// Cómo acabó, en palabras de Claude Code.
    summary: String,
    /// Últimas herramientas, de la más antigua a la más nueva.
    pub tools: Vec<String>,
    /// Modelo del agente (su muñeco); vacío hasta su primer mensaje.
    pub model: String,
}

impl Task {
    fn new(id: &str, v: &Value, now: Instant) -> Task {
        let kind = match v["task_type"].as_str().unwrap_or_default() {
            "local_agent" => Kind::Agent,
            "local_bash" => Kind::Shell,
            _ => Kind::Other,
        };
        Task {
            id: id.into(),
            run: text(&v["run_id"]),
            kind,
            name: text(&v["description"]),
            foreground: v["is_backgrounded"] == false,
            state: State::Running,
            started: now,
            ended: None,
            tokens: 0,
            uses: 0,
            doing: String::new(),
            tool: String::new(),
            summary: String::new(),
            tools: vec![],
            model: String::new(),
        }
    }

    pub fn running(&self) -> bool {
        self.ended.is_none()
    }

    /// Segundos que lleva o que tardó.
    pub fn secs(&self, now: Instant) -> u64 {
        self.ended.unwrap_or(now).saturating_duration_since(self.started).as_secs()
    }

    /// `usage` de `task_progress` y `task_notification`. El reloj solo se adelanta: nunca vuelve atrás.
    fn usage(&mut self, u: &Value, now: Instant) {
        self.tokens = u["total_tokens"].as_u64().unwrap_or(0).max(self.tokens);
        self.uses = u["tool_uses"].as_u64().unwrap_or(0).max(self.uses);
        self.lasted(&u["duration_ms"], now);
    }

    fn lasted(&mut self, ms: &Value, now: Instant) {
        if let Some(s) = ms.as_u64().and_then(|ms| self.ended.unwrap_or(now).checked_sub(Duration::from_millis(ms))) {
            self.started = self.started.min(s);
        }
    }

    fn remember(&mut self, tool: String) {
        self.tools.push(tool);
        if self.tools.len() > TOOLS_MAX {
            self.tools.remove(0);
        }
    }

    /// Lo que se enseña bajo el nombre: el estado (va en su color) y el detalle.
    pub fn status(&self, now: Instant) -> (String, String) {
        let mut parts = vec![];
        let head = match self.state {
            State::Running => {
                parts.push(match (self.doing.is_empty(), self.kind) {
                    (false, _) => self.doing.clone(),
                    (true, Kind::Agent) => "empieza".into(),
                    (true, _) => "corre".into(),
                });
                String::new()
            }
            State::Paused => "en pausa".into(),
            State::Done if !self.summary.is_empty() => format!("ha acabado: {}", self.summary),
            State::Done | State::Gone => "ha acabado".into(),
            State::Failed if !self.summary.is_empty() => format!("ha fallado: {}", self.summary),
            State::Failed => "ha fallado".into(),
            State::Stopped => "parado".into(),
        };
        parts.push(clock(self.secs(now)));
        if self.tokens > 0 {
            parts.push(format!("{} tokens", crate::sidebar::tokens(self.tokens)));
        }
        if self.uses > 0 {
            parts.push(format!("{} {}", self.uses, if self.uses == 1 { "herramienta" } else { "herramientas" }));
        }
        (head, parts.join(" · "))
    }
}

/// Salida de la orden desplegada (`get_task_output`).
#[derive(Default)]
struct Output {
    text: String,
    asked: Option<Instant>,
    waiting: bool,
}

/// Lo que corre por detrás en una sesión, y cómo se ve su franja.
#[derive(Default)]
pub struct Activity {
    pub tasks: Vec<Task>,
    /// Tareas de mantenimiento (`ambient`): no salen.
    hidden: HashSet<String>,
    /// Último `run_id` acabado de cada tarea: una línea suya que llegue después sobra.
    over: HashMap<String, String>,
    /// La franja está plegada: solo se ve su cabecera.
    pub folded: bool,
    /// Se pulsó «y N más»: salen todas las filas.
    pub all: bool,
    /// Fila desplegada: el id de una tarea o `ci::ROW`.
    pub open: Option<String>,
    output: Output,
    /// Tarea cuyo «Parar» se pulsó una vez, y cuándo.
    confirm: Option<(String, Instant)>,
    /// Pruebas de GitHub que se vigilan (`ci.rs`).
    pub ci: Option<crate::ci::Watch>,
}

impl Activity {
    /// Aplica una línea de `Event::Task`. Una línea repetida, atrasada o de una tarea desconocida no hace nada.
    pub fn feed(&mut self, v: &Value, now: Instant) {
        let kind = v["subtype"].as_str().unwrap_or_default();
        if kind == "background_tasks_changed" {
            return self.replace(v["tasks"].as_array().map_or(&[], Vec::as_slice), now);
        }
        let Some(id) = v["task_id"].as_str() else { return };
        if kind == "task_started" {
            return self.start(id, v, now);
        }
        let run = v["run_id"].as_str().unwrap_or_default();
        let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) else {
            // El final de una tarea que no se vio empezar: si su principio llega después, no se cree.
            if kind == "task_notification" {
                self.note_over(id, run);
            }
            return;
        };
        if !run.is_empty() && !t.run.is_empty() && run != t.run {
            return;
        }
        let mut end = None;
        match kind {
            "task_progress" if t.running() => {
                t.usage(&v["usage"], now);
                let tool = v["last_tool_name"].as_str().unwrap_or_default();
                let summary = text(&v["summary"]);
                if !tool.is_empty() && tool != t.tool {
                    (t.tool, t.doing) = (tool.into(), doing(tool, &Value::Null));
                    t.remember(line(tool));
                }
                if !summary.is_empty() {
                    t.doing = summary;
                }
            }
            AGENT if t.running() => {
                if let Some(m) = v["model"].as_str() {
                    t.model = m.into();
                }
                for b in v["tools"].as_array().into_iter().flatten() {
                    (t.tool, t.doing) = (text(&b["name"]), text(&b["doing"]));
                    t.remember(text(&b["line"]));
                }
            }
            "task_updated" => {
                let p = &v["patch"];
                if let Some(b) = p["is_backgrounded"].as_bool() {
                    t.foreground = !b;
                }
                if p["description"].is_string() {
                    t.name = text(&p["description"]);
                }
                if p["error"].is_string() {
                    t.summary = text(&p["error"]);
                }
                match p["status"].as_str().unwrap_or_default() {
                    "running" if t.running() => t.state = State::Running,
                    "paused" if t.running() => t.state = State::Paused,
                    s => end = ended(s),
                }
            }
            "task_notification" => {
                t.usage(&v["usage"], now);
                t.lasted(&v["duration_ms"], now);
                // Un agente que entrega su informe como mensaje trae aquí una nota de Claude Code para el modelo.
                if v["summary"].as_str().is_some_and(|s| !s.starts_with("This agent's report was delivered")) {
                    t.summary = text(&v["summary"]);
                }
                end = ended(v["status"].as_str().unwrap_or_default());
            }
            _ => {}
        }
        if let Some(state) = end {
            self.end(id, state, now);
        }
    }

    fn start(&mut self, id: &str, v: &Value, now: Instant) {
        if v["ambient"] == true || v["skip_transcript"] == true {
            self.hidden.insert(id.into());
            return;
        }
        let new = Task::new(id, v, now);
        if self.late(id, &new.run) {
            return;
        }
        match self.tasks.iter_mut().find(|t| t.id == id) {
            // Repetida. Si `background_tasks_changed` llegó antes, esta trae si corre en primer plano.
            Some(t) if t.running() && t.run == new.run => t.foreground = new.foreground,
            Some(t) if t.run > new.run => {}
            // Se reanudó: empieza de cero, con el modelo que ya se sabía.
            Some(t) => *t = Task { model: std::mem::take(&mut t.model), ..new },
            None => self.tasks.push(new),
        }
    }

    /// `background_tasks_changed`: `list` es todo lo que corre en segundo plano. Lo que ya no está ha acabado.
    fn replace(&mut self, list: &[Value], now: Instant) {
        let live = |t: &Task| list.iter().any(|v| v["task_id"] == t.id.as_str());
        let gone: Vec<String> = self.tasks.iter().filter(|t| t.running() && !t.foreground && !live(t)).map(|t| t.id.clone()).collect();
        for id in gone {
            self.end(&id, State::Gone, now);
        }
        for v in list {
            let Some(id) = v["task_id"].as_str() else { continue };
            // Una acabada que sigue en la lista sale en la siguiente: solo un `run_id` nuevo la reanuda.
            let known = self.tasks.iter().find(|t| t.id == id).is_some_and(|t| t.run >= text(&v["run_id"]));
            if !known && !self.hidden.contains(id) {
                self.start(id, v, now);
            }
        }
    }

    fn late(&self, id: &str, run: &str) -> bool {
        !run.is_empty() && self.over.get(id).is_some_and(|o| run <= o.as_str())
    }

    fn note_over(&mut self, id: &str, run: &str) {
        if !run.is_empty() && !self.late(id, run) {
            self.over.insert(id.into(), run.into());
        }
    }

    fn end(&mut self, id: &str, state: State, now: Instant) {
        let Some(i) = self.tasks.iter().position(|t| t.id == id) else { return };
        let t = &mut self.tasks[i];
        t.ended = t.ended.or(Some(now));
        if state != State::Gone || matches!(t.state, State::Running | State::Paused) {
            t.state = state;
        }
        let run = t.run.clone();
        // Una orden en primer plano ya enseña su resultado en la conversación.
        if t.foreground && t.kind == Kind::Shell {
            self.tasks.remove(i);
        }
        self.note_over(id, &run);
    }

    /// Acabó el turno: lo que Claude esperaba en primer plano ya no corre.
    pub fn turn_ended(&mut self, now: Instant) {
        let left: Vec<String> = self.tasks.iter().filter(|t| t.foreground && t.running()).map(|t| t.id.clone()).collect();
        for id in left {
            self.end(&id, State::Gone, now);
        }
    }

    /// Salió el proceso: sus tareas mueren con él. Las pruebas de GitHub siguen: no dependen de Claude.
    pub fn exited(&mut self) {
        let ci = self.ci.take();
        *self = Activity { ci, folded: self.folded, ..Default::default() };
    }

    /// Quita lo que acabó hace más de `KEEP`. Lo que falló y la fila desplegada se quedan.
    pub fn expire(&mut self, now: Instant) {
        let open = self.open.as_deref();
        self.tasks.retain(|t| t.state == State::Failed || open == Some(&t.id) || t.ended.is_none_or(|e| now.saturating_duration_since(e) < KEEP));
        if self.confirm.as_ref().is_some_and(|(_, at)| now.saturating_duration_since(*at) >= CONFIRM_FOR) {
            self.confirm = None;
        }
    }

    /// Algo de la franja cambia solo con el tiempo: un reloj, una fila que se va o un «¿Seguro?».
    pub fn ticking(&self) -> bool {
        let open = self.open.as_deref();
        self.confirm.is_some()
            || self.ci.as_ref().is_some_and(|w| w.ticking(open == Some(crate::ci::ROW)))
            || self.tasks.iter().any(|t| t.running() || (t.state != State::Failed && open != Some(&t.id)))
    }

    /// Filas en orden: primero lo que ha fallado (no puede quedar tras «y N más») y después por orden de llegada.
    pub fn rows(&self) -> Vec<&Task> {
        let mut rows: Vec<&Task> = self.tasks.iter().collect();
        rows.sort_by_key(|t| t.state != State::Failed);
        rows
    }

    /// Agentes y órdenes en marcha: mueren con el proceso de Claude.
    pub fn tasks_running(&self) -> usize {
        self.tasks.iter().filter(|t| t.running()).count()
    }

    /// Cuántas cosas siguen en marcha, con las pruebas de GitHub.
    pub fn running(&self) -> usize {
        self.tasks_running() + usize::from(self.ci.as_ref().is_some_and(crate::ci::Watch::running))
    }

    pub fn confirming(&self, id: &str) -> bool {
        self.confirm.as_ref().is_some_and(|(c, _)| c == id)
    }

    /// Clic en «Parar» de `id`: `true` si es el segundo y hay que pararla.
    pub fn stop_clicked(&mut self, id: &str, now: Instant) -> bool {
        match &self.confirm {
            Some((c, at)) if c == id => {
                let sure = now.saturating_duration_since(*at) >= CONFIRM_AFTER;
                if sure {
                    self.confirm = None;
                }
                sure
            }
            _ => {
                self.confirm = Some((id.into(), now));
                false
            }
        }
    }

    /// Despliega la fila `id`, o la pliega si ya lo estaba.
    pub fn toggle(&mut self, id: &str) {
        self.open = (self.open.as_deref() != Some(id)).then(|| id.to_string());
        self.output = Output::default();
    }

    /// La orden desplegada cuya salida toca pedir ahora: al abrirla, cada `OUTPUT_EVERY` mientras corre y otra vez al acabar.
    pub fn output_due(&mut self, now: Instant) -> Option<String> {
        let t = self.tasks.iter().find(|t| Some(&t.id) == self.open.as_ref() && t.kind == Kind::Shell)?;
        let due = match self.output.asked {
            None => true,
            Some(at) => t.ended.map_or(now.saturating_duration_since(at) >= OUTPUT_EVERY, |e| at < e),
        };
        if !due || self.output.waiting {
            return None;
        }
        (self.output.asked, self.output.waiting) = (Some(now), true);
        Some(t.id.clone())
    }

    /// Respuesta de `get_task_output` para `task`. La de otra fila, o la que pidió otro cliente (`task_id`), se descarta.
    pub fn set_output(&mut self, task: &str, result: Result<Value, String>) {
        if self.open.as_deref() != Some(task) {
            return;
        }
        self.output.waiting = false;
        match result {
            Ok(v) if v["task_id"].as_str().is_some_and(|id| id != task) => {}
            Ok(v) => self.output.text = plain(v["output"].as_str().unwrap_or_default()),
            Err(e) => self.output.text = e,
        }
    }

    /// Las últimas `n` líneas de la salida desplegada; `None` hasta que llega.
    pub fn output_tail(&self, n: usize) -> Option<String> {
        if self.output.waiting && self.output.text.is_empty() {
            return None;
        }
        Some(tail(&self.output.text, n))
    }
}

fn ended(status: &str) -> Option<State> {
    match status {
        "completed" => Some(State::Done),
        "failed" => Some(State::Failed),
        "killed" | "stopped" => Some(State::Stopped),
        _ => None,
    }
}

/// Del mensaje de un subagente (`parent_tool_use_id`), su modelo y las herramientas que lanza, como una línea más de
/// `Event::Task`. `agent_id` es el `task_id` de su tarea. `None` si no trae nada de eso.
pub fn agent_line(v: &Value) -> Option<Value> {
    let id = v["agent_id"].as_str().filter(|_| v["type"] == "assistant")?;
    let tools: Vec<Value> = v["message"]["content"]
        .as_array()?
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .map(|b| {
            let name = b["name"].as_str().unwrap_or_default();
            json!({"name": name, "doing": doing(name, &b["input"]), "line": format!("{name} {}", crate::conversation::summary(name, &b["input"]))})
        })
        .collect();
    Some(json!({"subtype": AGENT, "task_id": id, "model": v["message"]["model"], "tools": tools}))
}

/// Qué hace un agente, en claro, según su herramienta y, si se conoce, su `input`: «lee chat.rs», «busca «queue»».
pub fn doing(tool: &str, input: &Value) -> String {
    let file = |k: &str| input[k].as_str().map(|p| p.rsplit(['/', '\\']).next().unwrap_or(p).to_string());
    let (verb, what) = match tool {
        "Read" => ("lee", file("file_path")),
        "Grep" | "Glob" => ("busca", input["pattern"].as_str().map(|p| format!("«{p}»"))),
        "Edit" | "MultiEdit" => ("edita", file("file_path")),
        "Write" => ("escribe", file("file_path")),
        "NotebookEdit" => ("edita", file("notebook_path")),
        "Bash" | "PowerShell" => ("ejecuta", Some(input["command"].as_str().unwrap_or("una orden").to_string())),
        "WebSearch" => ("busca en la web", None),
        "WebFetch" => ("lee una página web", None),
        "Agent" | "Task" => ("lanza un agente", None),
        // `mcp__servidor__herramienta`: basta con la herramienta.
        _ => ("usa", Some(tool.rsplit("__").next().unwrap_or(tool).to_string())),
    };
    line(&what.map_or_else(|| verb.to_string(), |w| format!("{verb} {w}")))
}

fn text(v: &Value) -> String {
    line(v.as_str().unwrap_or_default())
}

/// `s` en una línea, sin códigos ANSI ni caracteres de control, de `TEXT_MAX` caracteres como mucho.
pub fn line(s: &str) -> String {
    let s = plain(s).split_whitespace().collect::<Vec<_>>().join(" ");
    match s.char_indices().nth(TEXT_MAX) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// Las últimas `n` líneas de `s`, sin las vacías del final.
pub fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.trim_end().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// `s` sin códigos ANSI ni caracteres de control (deja los saltos de línea y los tabuladores) ni marcas que cambian el
/// sentido del texto.
pub fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: hasta su letra final.
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // OSC: hasta BEL o `ESC \`.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' | '\t' => out.push(c),
            // Un `\r` suelto reescribe la línea (barras de progreso); el de `\r\n` sobra.
            '\r' if chars.peek().is_some_and(|&c| c != '\n') => out.push('\n'),
            c if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}') => {}
            c => out.push(c),
        }
    }
    out
}

/// «0:41», «12:05» o «1:02:03».
pub fn clock(secs: u64) -> String {
    match secs / 3600 {
        0 => format!("{}:{:02}", secs / 60, secs % 60),
        h => format!("{h}:{:02}:{:02}", secs % 3600 / 60, secs % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t0: Instant, secs: u64) -> Instant {
        t0 + Duration::from_secs(secs)
    }

    fn started(id: &str, kind: &str) -> Value {
        json!({"subtype": "task_started", "task_id": id, "description": format!("Tarea {id}"), "task_type": kind, "is_backgrounded": true})
    }

    fn changed(ids: &[&str]) -> Value {
        json!({"subtype": "background_tasks_changed", "tasks": ids.iter().map(|i| json!({"task_id": i, "task_type": "local_agent", "description": i})).collect::<Vec<_>>()})
    }

    fn ids(a: &Activity) -> Vec<&str> {
        a.tasks.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn un_agente_de_principio_a_fin() {
        let (mut a, t0) = (Activity::default(), Instant::now() + Duration::from_secs(1000));
        a.feed(&started("a1", "local_agent"), t0);
        assert_eq!(a.tasks[0].status(at(t0, 5)), (String::new(), "empieza · 0:05".into()));
        a.feed(&json!({"subtype": "task_progress", "task_id": "a1", "description": "x", "last_tool_name": "Grep", "usage": {"total_tokens": 48_200, "tool_uses": 12, "duration_ms": 92_000}}), at(t0, 6));
        assert_eq!(a.tasks[0].status(at(t0, 6)).1, "busca · 1:32 · 48k tokens · 12 herramientas", "el reloj sigue al de Claude Code");
        // El mensaje del subagente dice qué busca y con qué modelo; el progreso de la misma herramienta no lo borra.
        let msg = json!({"type": "assistant", "agent_id": "a1", "parent_tool_use_id": "t", "message": {"model": "claude-haiku-5-5",
            "content": [{"type": "tool_use", "name": "Read", "input": {"file_path": "/repo/src/chat.rs"}}]}});
        a.feed(&agent_line(&msg).unwrap(), at(t0, 7));
        a.feed(&json!({"subtype": "task_progress", "task_id": "a1", "last_tool_name": "Read", "usage": {}}), at(t0, 7));
        assert_eq!(a.tasks[0].status(at(t0, 6)).1, "lee chat.rs · 1:32 · 48k tokens · 12 herramientas");
        assert_eq!((a.tasks[0].model.as_str(), &a.tasks[0].tools[..]), ("claude-haiku-5-5", &["Grep".to_string(), "Read /repo/src/chat.rs".into()][..]));
        assert_eq!(a.running(), 1);
        a.feed(&json!({"subtype": "task_updated", "task_id": "a1", "patch": {"status": "completed"}}), at(t0, 8));
        a.feed(&json!({"subtype": "task_notification", "task_id": "a1", "status": "completed", "summary": "Dos\navisos"}), at(t0, 8));
        a.feed(&changed(&[]), at(t0, 8));
        assert_eq!(a.tasks[0].status(at(t0, 60)), ("ha acabado: Dos avisos".into(), "1:34 · 48k tokens · 12 herramientas".into()), "el reloj se para");
        assert_eq!(a.running(), 0);
        a.expire(at(t0, 17));
        assert_eq!(a.tasks.len(), 1);
        assert!(a.ticking());
        a.expire(at(t0, 18));
        assert!(a.tasks.is_empty() && !a.ticking(), "se va a los 10 s y nada pide redibujar");
    }

    #[test]
    fn lo_que_falla_se_queda_y_sale_primero() {
        let (mut a, t0) = (Activity::default(), Instant::now());
        for id in ["a1", "a2", "a3"] {
            a.feed(&started(id, "local_bash"), t0);
        }
        a.feed(&json!({"subtype": "task_notification", "task_id": "a3", "status": "failed", "summary": "Código 101"}), t0);
        a.expire(at(t0, 3600));
        assert_eq!(a.rows().iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a3", "a1", "a2"]);
        assert_eq!(a.tasks[2].status(at(t0, 9)).0, "ha fallado: Código 101");
        a.exited();
        assert!(a.tasks.is_empty() && !a.ticking(), "sin proceso no queda nada");
    }

    #[test]
    fn las_de_mantenimiento_no_salen() {
        let (mut a, now) = (Activity::default(), Instant::now());
        for k in ["ambient", "skip_transcript"] {
            let mut v = started(k, "local_bash");
            v[k] = json!(true);
            a.feed(&v, now);
        }
        a.feed(&changed(&["ambient", "a1"]), now);
        a.feed(&json!({"subtype": "background_tasks_changed", "tasks": [{"task_id": "a1", "task_type": "local_agent", "description": "a1"}, {"task_id": "x", "task_type": "local_bash", "description": "x", "ambient": true}]}), now);
        assert_eq!(ids(&a), ["a1"]);
    }

    #[test]
    fn la_lista_entera_sustituye_a_la_que_habia() {
        let (mut a, now) = (Activity::default(), Instant::now());
        a.feed(&started("a1", "local_agent"), now);
        let mut wait = started("fg", "local_agent");
        wait["is_backgrounded"] = json!(false);
        a.feed(&wait, now);
        a.feed(&changed(&["a2"]), now);
        assert_eq!(ids(&a), ["a1", "fg", "a2"], "a2 no se vio empezar");
        assert_eq!(a.tasks[0].state, State::Gone);
        assert_eq!(a.tasks[0].status(now).0, "ha acabado");
        assert_eq!(a.tasks[1].state, State::Running, "la de primer plano no va en esa lista");
        a.feed(&json!({"subtype": "task_notification", "task_id": "a1", "status": "completed", "summary": "This agent's report was delivered to you as a message from \"a1\""}), now);
        assert_eq!(a.tasks[0].status(now).0, "ha acabado", "la nota de Claude Code no es para el usuario");
        a.feed(&json!({"subtype": "task_notification", "task_id": "a1", "status": "failed", "summary": "x"}), now);
        assert_eq!(a.tasks[0].state, State::Failed, "el final de verdad manda");
        a.turn_ended(now);
        assert_eq!(a.tasks[1].state, State::Gone);
        assert_eq!(a.tasks[2].state, State::Running);
    }

    #[test]
    fn lineas_repetidas_atrasadas_y_desconocidas() {
        let (mut a, t0) = (Activity::default(), Instant::now());
        let run = |mut v: Value, r: &str| {
            v["run_id"] = json!(r);
            v
        };
        a.feed(&json!({"subtype": "task_progress", "task_id": "nadie", "usage": {}}), t0);
        a.feed(&json!({"subtype": "task_updated", "task_id": "nadie", "patch": {"status": "running"}}), t0);
        a.feed(&json!({"subtype": "task_started"}), t0);
        a.feed(&json!({}), t0);
        assert!(a.tasks.is_empty());
        // El final llega antes que el principio.
        a.feed(&run(json!({"subtype": "task_notification", "task_id": "a1", "status": "completed"}), "r1"), t0);
        a.feed(&run(started("a1", "local_agent"), "r1"), t0);
        assert!(a.tasks.is_empty(), "ya había acabado");
        // Se reanuda con otro `run_id`; las líneas de la vuelta anterior no la tocan.
        a.feed(&run(started("a1", "local_agent"), "r2"), t0);
        a.feed(&run(started("a1", "local_agent"), "r2"), at(t0, 5));
        a.feed(&run(json!({"subtype": "task_updated", "task_id": "a1", "patch": {"status": "failed"}}), "r1"), t0);
        assert_eq!((a.tasks.len(), a.tasks[0].state, a.tasks[0].secs(at(t0, 5))), (1, State::Running, 5), "repetir el principio no reinicia el reloj");
        a.feed(&run(json!({"subtype": "task_updated", "task_id": "a1", "patch": {"status": "killed"}}), "r2"), at(t0, 6));
        a.feed(&run(json!({"subtype": "task_updated", "task_id": "a1", "patch": {"status": "running"}}), "r2"), at(t0, 6));
        assert_eq!(a.tasks[0].state, State::Stopped);
        a.feed(&run(started("a1", "local_agent"), "r3"), at(t0, 7));
        assert_eq!((a.tasks.len(), a.tasks[0].state), (1, State::Running));
    }

    #[test]
    fn una_orden_en_primer_plano_se_va_al_acabar() {
        let (mut a, now) = (Activity::default(), Instant::now());
        let mut v = started("b1", "local_bash");
        v["is_backgrounded"] = json!(false);
        a.feed(&v, now);
        assert_eq!(a.running(), 1);
        a.feed(&json!({"subtype": "task_updated", "task_id": "b1", "patch": {"status": "failed"}}), now);
        assert!(a.tasks.is_empty(), "su error ya sale en la conversación");
        // Pasa a segundo plano: ya es una más.
        a.feed(&v, now);
        a.feed(&json!({"subtype": "task_updated", "task_id": "b1", "patch": {"is_backgrounded": true}}), now);
        a.feed(&json!({"subtype": "task_updated", "task_id": "b1", "patch": {"status": "failed"}}), now);
        assert_eq!(a.tasks.len(), 1);
    }

    #[test]
    fn parar_pide_dos_clics_separados() {
        let (mut a, t0) = (Activity::default(), Instant::now());
        assert!(!a.stop_clicked("a1", t0));
        assert!(!a.stop_clicked("a1", t0 + Duration::from_millis(100)), "un doble clic no para");
        assert!(a.confirming("a1"));
        assert!(a.stop_clicked("a1", at(t0, 1)));
        assert!(!a.stop_clicked("a1", at(t0, 2)));
        a.expire(at(t0, 5));
        assert!(!a.confirming("a1"), "a los 3 s se olvida");
        assert!(!a.stop_clicked("a2", at(t0, 6)) && !a.stop_clicked("a1", at(t0, 7)), "cada tarea pide los suyos");
    }

    #[test]
    fn la_salida_se_pide_cada_2_s_mientras_corre() {
        let (mut a, t0) = (Activity::default(), Instant::now());
        a.feed(&started("b1", "local_bash"), t0);
        a.feed(&started("a1", "local_agent"), t0);
        assert_eq!(a.output_due(t0), None, "nada desplegado");
        a.toggle("a1");
        assert_eq!(a.output_due(t0), None, "un agente no tiene salida");
        a.toggle("b1");
        assert_eq!(a.output_due(t0).as_deref(), Some("b1"));
        assert_eq!((a.output_due(at(t0, 9)), a.output_tail(2)), (None, None), "una petición a la vez");
        a.set_output("otra", Ok(json!({"output": "no"})));
        a.set_output("b1", Ok(json!({"output": "uno\n\x1b[31mdos\x1b[0m\ntres\n\n"})));
        assert_eq!(a.output_tail(2).as_deref(), Some("dos\ntres"));
        assert_eq!(a.output_due(at(t0, 1)), None);
        assert_eq!(a.output_due(at(t0, 2)).as_deref(), Some("b1"));
        a.set_output("b1", Err("sin salida".into()));
        assert_eq!(a.output_tail(2).as_deref(), Some("sin salida"));
        a.feed(&json!({"subtype": "task_updated", "task_id": "b1", "patch": {"status": "completed"}}), at(t0, 3));
        assert!(a.output_due(at(t0, 3)).is_some(), "una última vez al acabar");
        a.set_output("b1", Ok(json!({"output": "fin"})));
        assert_eq!(a.output_due(at(t0, 60)), None);
        a.expire(at(t0, 60));
        assert_eq!(ids(&a), ["b1"].as_slice().iter().chain(&["a1"]).copied().collect::<Vec<_>>(), "la desplegada no se va");
    }

    #[test]
    fn verbos_y_textos() {
        assert_eq!(doing("Bash", &json!({"command": "cargo test\n -p arusty"})), "ejecuta cargo test -p arusty");
        assert_eq!(doing("Bash", &Value::Null), "ejecuta una orden");
        assert_eq!(doing("Edit", &Value::Null), "edita");
        assert_eq!(doing("Grep", &json!({"pattern": "queue"})), "busca «queue»");
        assert_eq!(doing("mcp__docs__search", &Value::Null), "usa search");
        assert_eq!(plain("a\x1b[1;31mb\x1b]0;t\x07c\r\nd\re\u{202e}f\x08"), "abc\nd\nef");
        assert_eq!(line(&"x".repeat(300)).chars().count(), TEXT_MAX + 1);
        assert_eq!((clock(41), clock(725), clock(3723)), ("0:41".into(), "12:05".into(), "1:02:03".into()));
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc");
    }
}
