//! Motor del modo chat: Claude Code sin consola, hablando en JSON por stdin y stdout (`stream-json`), como la
//! extensión de VS Code. `Protocol` traduce cada línea de salida en `Event` (puro); `Chat` lleva el proceso.

use crate::agents::{Finder, read_lines};
use crate::conversation::{Reader, Update};
use crate::sessions::{Roots, valid_session_id};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Bytes finales de stderr que se guardan para explicar una salida inesperada.
const STDERR_TAIL: usize = 4096;

/// Flags de Claude Code para hablar en `stream-json`; con `resume`, reanuda esa sesión. `None` si el id no es
/// `valid_session_id`: con uno que empieza por `-`, Claude lo tomaría por una opción.
pub fn args(resume: Option<&str>) -> Option<Vec<String>> {
    let mut v: Vec<String> = [
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool=stdio",
        "--replay-user-messages",
    ]
    .map(String::from)
    .into();
    if let Some(id) = resume {
        if !valid_session_id(id) {
            return None;
        }
        v.extend(["--resume".to_string(), id.to_string()]);
    }
    Some(v)
}

/// Flags de una sesión nueva: su id lo fija Arusty y arranca en `mode` («Nueva sesión»: `auto`; un chat que abre la API
/// local: `default`, que pide permiso para cada herramienta). Al reanudar no se pasa el modo: `--resume` conserva el de
/// la sesión.
pub fn new_args(session: &str, mode: &str) -> Option<Vec<String>> {
    let mut v = args(None).filter(|_| valid_session_id(session))?;
    v.extend(["--session-id", session, "--permission-mode", mode].map(String::from));
    Some(v)
}

/// Flags de una bifurcación: `--fork-session` copia `original` en una sesión nueva con id `new`. Claude Code solo
/// acepta `--session-id` junto a `--resume` si también va `--fork-session`. El modo es el de la original.
pub fn fork_args(original: &str, new: &str) -> Option<Vec<String>> {
    let mut v = args(Some(original)).filter(|_| valid_session_id(new))?;
    v.extend(["--fork-session", "--session-id", new].map(String::from));
    Some(v)
}

/// Lee en un hilo el transcript entero de `session` y envía una sola vez lo leído y el `Reader`, que el motor
/// sigue usando: así los índices de `Update::changed` cuentan desde el primer mensaje del historial.
/// Con transcript, `Update::agent` es `Some`; sin él (sesión nueva), el `Update` va vacío con un `Reader` nuevo.
pub fn load_history(session: String, wake: impl Fn() + Send + 'static) -> mpsc::Receiver<(Update, Reader)> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = Reader::new(stats::Agent::Claude);
        let mut batch = Update::default();
        if let Some((agent, path)) = Finder::default().find(&Roots::default_for_home(), &session) {
            batch.agent = Some(agent);
            // `base`: ítems emitidos antes de este lote (ninguno: el `Reader` es nuevo).
            read_lines(&path, 0, |line| {
                let next = reader.feed(line);
                batch.merge(next, 0);
                true
            });
        }
        if tx.send((batch, reader)).is_ok() {
            wake();
        }
    });
    rx
}

/// Claude pide permiso para usar una herramienta. `AskUserQuestion` también llega así: se contesta
/// `Answer::Allow` con `answers` (pregunta → etiqueta elegida) añadido a `input`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Permission {
    pub id: String,
    pub tool: String,
    pub input: Value,
    /// Texto corto de Claude Code sobre lo que hará (`description`), si lo trae.
    pub description: Option<String>,
    /// Reglas que Claude Code propone para no volver a preguntar (`permission_suggestions`).
    pub suggestions: Value,
    pub tool_use_id: Option<String>,
    /// Lo pide un subagente (`agent_id`), que puede seguir en marcha al acabar el turno.
    pub agent: bool,
    /// Por qué Claude Code pregunta (`decision_reason`): el `permissionDecisionReason` de un hook, como «Guardia: …».
    pub reason: Option<String>,
    /// Claude Code pide no ofrecer «Permitir siempre» (`suppress_always_allow_rule`).
    pub no_always: bool,
    /// Claude Code pide que la respuesta por defecto sea «no» (`default_to_no`): ninguna tecla aprueba.
    pub default_no: bool,
    /// Es de una herramienta del Lienzo servida por este Arusty (`mcp_server`), no de otro servidor con su nombre.
    pub lienzo: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// `permissions`: las `suggestions` aceptadas, para no volver a preguntar.
    Allow { input: Value, permissions: Option<Value> },
    Deny { message: String },
    /// Agentes ACP: la opción del permiso con ese `optionId` (`acp::options`). Claude no la usa: se contesta como
    /// `Deny`.
    Select(String),
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Empieza un turno (`system/init`): la sesión, el modelo, el modo de permisos y las órdenes `/`.
    Init { session: String, model: String, mode: String, commands: Vec<String> },
    /// `/clear`: la conversación empieza de cero. El siguiente `Init` trae la sesión nueva.
    Reset,
    /// Cambió el modo de permisos (`system/status` con `permissionMode`).
    Mode(String),
    /// Uso del plan de la cuenta (`rate_limit_event`): sesión de 5 h y semana, al día.
    Usage(Vec<crate::usage::Limit>),
    /// Mensajes completos de la conversación. El texto parcial de `Delta` acumulado hasta aquí sobra.
    Items(Update),
    /// Un trozo del texto que el modelo está escribiendo.
    Delta(String),
    Permission(Permission),
    /// Claude Code retira el permiso con ese id (`control_cancel_request`): su tarjeta sobra.
    PermissionGone(String),
    /// Respuesta a una petición nuestra (`interrupt`, `set_model`…); `error` si falló. `data` es su contenido
    /// (`response.response`), `Null` si no trae.
    Control { id: String, error: Option<String>, data: Value },
    /// Un mensaje enviado con `uuid` cambia de estado (`command_lifecycle`): `queued`, `started` (Claude lo ha leído),
    /// `completed`, `cancelled`…
    Command { uuid: String, state: String },
    /// Algo cambió en los agentes y órdenes en segundo plano: la línea `system` tal cual (`TASK_EVENTS`), que lee
    /// `activity::Activity`.
    Task(Value),
    /// Una orden de Claude o de un subagente acaba de subir algo a GitHub.
    Pushed(crate::ci::Pushed),
    /// Fin del turno (`result`). `error` es falso si acabó bien; `reason` es `terminal_reason`; `usage`, los tokens del
    /// turno (nulo si no llegan). 
    TurnEnd { error: bool, reason: String, usage: Value },
    /// El turno se paró por un error de la API (`error` de un mensaje `assistant`): lleva el tipo y el texto del error,
    /// como el detalle del hook `StopFailure` («rate_limit: API Error: Rate limit reached»).
    Failed(String),
    /// Lo que lleva gastado este proceso, en dólares a precio de API (`missions::Meter`).
    Spent(f64),
    /// El `total_cost_usd` del `result`: lo de la sesión entera, también antes de este proceso (en una copia, lo de la original).
    Total(f64),
    /// El plan se ha agotado y Claude Code sigue con uso que se paga aparte.
    ExtraUsage,
    /// Un mensaje MCP para el servidor `lienzo`, que vive en este proceso (`chat_lienzo.rs`): la petición `id` espera la respuesta.
    Mcp { id: String, message: Value },
    /// Petición de Claude que Arusty no atiende. `Chat` la contesta con error y no la reenvía.
    Unsupported(String),
    /// El proceso cerró su salida. `stderr` lleva el final de lo que escribió.
    Exited { stderr: String },
}

/// `subtype` de las líneas `system` sobre agentes y órdenes en segundo plano (`Event::Task`).
pub const TASK_EVENTS: [&str; 5] = ["task_started", "task_progress", "task_updated", "task_notification", "background_tasks_changed"];

/// Traduce la salida de `claude` en `Event`. Los mensajes de subagentes (`parent_tool_use_id`) no van en la conversación
/// principal: de ellos solo sale lo que enseña la franja «En marcha» (`activity::agent_line`).
pub struct Protocol {
    reader: Reader,
    /// Error de la API del último mensaje `assistant` (`Event::Failed`); el hilo lector lo envía tras su `Items`.
    pub failure: Option<String>,
    /// El turno en marcha ya tiene su mensaje (o lo empezó Claude Code solo): el siguiente de la persona llegó a mitad.
    in_turn: bool,
    /// Órdenes que suben algo a GitHub, y lo que subió la que acaba de terminar bien (el hilo lector envía `Event::Pushed`).
    pushes: crate::ci::Pushes,
    pub pushed: Option<crate::ci::Pushed>,
    /// Gasto del proceso, y el total nuevo si la última línea lo subió (el hilo lector envía `Event::Spent`).
    meter: crate::missions::Meter,
    pub spent: Option<f64>,
    /// El gasto de la sesión que trae el final de un turno (el hilo lector envía `Event::Total` antes de `TurnEnd`).
    pub total: Option<f64>,
    /// La última línea dice que se está pagando uso extra (el hilo lector envía `Event::ExtraUsage`).
    pub extra_usage: bool,
}

impl Default for Protocol {
    fn default() -> Protocol {
        Protocol::new(Reader::new(stats::Agent::Claude))
    }
}

impl Protocol {
    /// Sigue con `reader`, el que ya leyó el historial (`load_history`).
    pub fn new(reader: Reader) -> Protocol {
        Protocol { reader, failure: None, in_turn: false, pushes: Default::default(), pushed: None, meter: Default::default(), spent: None, total: None, extra_usage: false }
    }

    fn note_push(&mut self, v: &Value) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if let Some(p) = self.pushes.feed(v, now) {
            self.pushed = Some(p);
        }
    }

    pub fn feed(&mut self, line: &str) -> Option<Event> {
        let v: Value = serde_json::from_str(line).ok()?;
        let top = v["parent_tool_use_id"].is_null();
        if self.meter.feed(&v) {
            self.spent = Some(self.meter.total);
        }
        self.extra_usage = v["type"] == "rate_limit_event" && v["rate_limit_info"]["isUsingOverage"] == true;
        if v["type"] == "result" || v["type"] == "system" && v["subtype"] == "init" {
            self.in_turn = false;
        }
        if v["type"] == "result" {
            self.total = v["total_cost_usd"].as_f64();
        }
        match v["type"].as_str()? {
            "system" if v["subtype"] == "init" => Some(Event::Init {
                session: v["session_id"].as_str()?.to_string(),
                model: v["model"].as_str().unwrap_or_default().to_string(),
                mode: v["permissionMode"].as_str().unwrap_or_default().to_string(),
                commands: v["slash_commands"].as_array().map_or_else(Vec::new, |a| a.iter().filter_map(|c| Some(c.as_str()?.to_string())).collect()),
            }),
            "system" if v["subtype"].as_str().is_some_and(|s| TASK_EVENTS.contains(&s)) => Some(Event::Task(v)),
            "command_lifecycle" => Some(Event::Command { uuid: v["command_uuid"].as_str()?.to_string(), state: v["state"].as_str()?.to_string() }),
            "control_cancel_request" => Some(Event::PermissionGone(v["request_id"].as_str()?.to_string())),
            "system" if v["subtype"] == "status" => v["permissionMode"].as_str().map(|m| Event::Mode(m.to_string())),
            // La conversación empieza de cero: los índices de `Update::changed` también.
            "rate_limit_event" => {
                // Ventanas del plan: `five_hour` y `seven_day` (y las que añada Claude Code, con su nombre).
                let windows = v["rate_limit_info"]["unifiedWindows"].as_object()?;
                let order = |k: &str| match k {
                    "five_hour" => (0, crate::usage::SESSION_5H.to_string()),
                    "seven_day" => (1, crate::usage::WEEKLY.to_string()),
                    other => (2, other.replace('_', " ")),
                };
                let mut limits: Vec<(u8, crate::usage::Limit)> = windows
                    .iter()
                    .map(|(k, w)| {
                        let (rank, label) = order(k);
                        let resets_at = w["resetsAt"].as_u64().map(|s| std::time::UNIX_EPOCH + Duration::from_secs(s));
                        (rank, crate::usage::Limit { label, percent: (w["utilization"].as_f64().unwrap_or(0.0) * 100.0) as f32, resets_at })
                    })
                    .collect();
                limits.sort_by_key(|(rank, _)| *rank);
                (!limits.is_empty()).then(|| Event::Usage(limits.into_iter().map(|(_, l)| l).collect()))
            }
            "conversation_reset" => {
                self.reader = Reader::new(stats::Agent::Claude);
                Some(Event::Reset)
            }
            "user" | "assistant" if !top => {
                self.note_push(&v);
                crate::activity::agent_line(&v).map(Event::Task)
            }
            "user" | "assistant" => {
                self.note_push(&v);
                if let Some(kind) = v["error"].as_str().filter(|_| v["type"] == "assistant") {
                    let text = v["message"]["content"][0]["text"].as_str().filter(|t| !t.is_empty());
                    self.failure = Some(text.map_or_else(|| kind.to_string(), |t| format!("{kind}: {t}")));
                }
                let mid = std::mem::replace(&mut self.in_turn, true) && v["isReplay"] == true;
                let u = if mid { self.reader.feed_mid_turn(&v) } else { self.reader.feed_value(&v) };
                Some(u).filter(|u| !u.is_empty()).map(Event::Items)
            }
            "stream_event" if top => {
                let d = &v["event"]["delta"];
                (v["event"]["type"] == "content_block_delta" && d["type"] == "text_delta")
                    .then(|| Event::Delta(d["text"].as_str().unwrap_or_default().to_string()))
            }
            "control_request" => {
                let (id, r) = (v["request_id"].as_str()?.to_string(), &v["request"]);
                if r["subtype"] == "mcp_message" && r["server_name"] == crate::lienzo_tools::SERVER {
                    return Some(Event::Mcp { id, message: r["message"].clone() });
                }
                if r["subtype"] != "can_use_tool" {
                    return Some(Event::Unsupported(id));
                }
                Some(Event::Permission(Permission {
                    id,
                    tool: r["tool_name"].as_str().unwrap_or_default().to_string(),
                    input: r["input"].clone(),
                    description: r["description"].as_str().map(String::from),
                    suggestions: r["permission_suggestions"].clone(),
                    tool_use_id: r["tool_use_id"].as_str().map(String::from),
                    agent: r["agent_id"].is_string(),
                    reason: r["decision_reason"].as_str().filter(|d| !d.is_empty()).map(String::from),
                    no_always: r["suppress_always_allow_rule"] == true,
                    default_no: r["default_to_no"] == true,
                    lienzo: r["mcp_server"]["name"] == crate::lienzo_tools::SERVER && r["mcp_server"]["source"] == "sdk",
                }))
            }
            "control_response" => {
                let r = &v["response"];
                Some(Event::Control {
                    id: r["request_id"].as_str()?.to_string(),
                    error: (r["subtype"] != "success").then(|| r["error"].as_str().unwrap_or("error").to_string()),
                    data: r["response"].clone(),
                })
            }
            "result" => Some(Event::TurnEnd {
                error: v["subtype"] != "success" || v["is_error"].as_bool().unwrap_or(false),
                reason: v["terminal_reason"].as_str().unwrap_or_default().to_string(),
                usage: v["usage"].clone(),
            }),
            _ => None,
        }
    }
}

/// Línea de un mensaje del usuario.
pub fn user_line(text: &str) -> String {
    blocks_line(&json!(text))
}

/// Línea de un mensaje del usuario con `content` ya hecho: texto o lista de bloques (texto, imagen).
pub fn blocks_line(content: &Value) -> String {
    json!({"type": "user", "message": {"role": "user", "content": content}, "parent_tool_use_id": null, "session_id": ""})
        .to_string()
}

/// Línea de un mensaje escrito con un turno en marcha: Claude lo lee en cuanto acaba la herramienta en curso
/// (`priority: next`). Con su `uuid`, Claude Code cuenta qué fue de él (`Event::Command`) y se puede retirar.
pub fn steer_line(uuid: &str, content: &Value) -> String {
    json!({"type": "user", "message": {"role": "user", "content": content}, "parent_tool_use_id": null, "session_id": "",
        "uuid": uuid, "priority": "next"})
    .to_string()
}

/// Línea que contesta el permiso `id`.
pub fn answer_line(id: &str, answer: &Answer) -> String {
    let response = match answer {
        Answer::Allow { input, permissions: None } => json!({"behavior": "allow", "updatedInput": input}),
        Answer::Allow { input, permissions: Some(p) } => {
            json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": p})
        }
        Answer::Deny { message } => json!({"behavior": "deny", "message": message}),
        Answer::Select(_) => json!({"behavior": "deny", "message": "Respuesta no admitida"}),
    };
    json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": response}})
        .to_string()
}

/// Línea que rechaza una petición de Claude que Arusty no atiende.
pub fn unsupported_line(id: &str) -> String {
    json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": "Arusty no atiende esta petición"}})
        .to_string()
}

/// Línea de una petición nuestra: `request` lleva `subtype` (`interrupt`, `set_model` con `model`…).
pub fn control_line(id: &str, request: &Value) -> String {
    json!({"type": "control_request", "request_id": id, "request": request}).to_string()
}

/// Entrada del proceso. `None` tras cerrarla: escribir da `BrokenPipe`.
type Stdin = Arc<Mutex<Option<ChildStdin>>>;

fn write_line(stdin: &Stdin, line: &str) -> io::Result<()> {
    let mut guard = stdin.lock().unwrap_or_else(|e| e.into_inner());
    let w = guard.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
    w.write_all(line.as_bytes())?;
    w.write_all(b"\n")?;
    w.flush()
}

/// Lee `stderr` hasta el final y devuelve sus últimos `STDERR_TAIL` bytes, sin guardar el resto.
pub(crate) fn stderr_tail(mut stderr: impl Read) -> String {
    let (mut tail, mut chunk) = (Vec::new(), [0u8; 8192]);
    while let Ok(n @ 1..) = stderr.read(&mut chunk) {
        tail.extend_from_slice(&chunk[..n]);
        if tail.len() > 2 * STDERR_TAIL {
            tail.drain(..tail.len() - STDERR_TAIL);
        }
    }
    let start = tail.len().saturating_sub(STDERR_TAIL);
    String::from_utf8_lossy(&tail[start..]).into_owned()
}

/// Espera máxima a que `claude` salga solo al soltar `Chat`; después se mata.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(5);
/// Espera máxima al final de stderr tras cerrarse stdout: un nieto puede heredarlo y no cerrarlo nunca.
pub(crate) const STDERR_WAIT: Duration = Duration::from_secs(1);

/// Un proceso `claude` en modo `stream-json`. Los `Event` llegan por `rx`; tras cada uno se llama a `wake`.
/// Al soltarlo, se corta el turno y se cierra la entrada: Claude sale solo (~1 s).
/// Si tarda más de `EXIT_GRACE`, un hilo lo mata.
pub struct Chat {
    /// Siempre `Some` salvo dentro de `drop`.
    child: Option<Child>,
    /// Windows: el Job Object del proceso y sus hijos (`node`); se suelta cuando el proceso ha salido.
    job: Option<crate::plataforma::Job>,
    stdin: Stdin,
    pub rx: mpsc::Receiver<Event>,
    next_id: u64,
}

impl Chat {
    /// Arranca `program` con `argv` (que ya llevan `args`: `claude …` o `cswap run N -- …`) en `cwd`. `reader` es el
    /// que leyó el historial (`load_history`), o uno nuevo.
    #[cfg(test)]
    pub fn spawn(program: &str, argv: &[String], cwd: &Path, reader: Reader, wake: impl Fn() + Send + 'static) -> io::Result<Chat> {
        Chat::spawn_with(program, argv, &[], cwd, reader, wake)
    }

    /// Como `spawn`, con `vars` (el entorno del panel) en el entorno del proceso: nunca en el argv, donde cualquiera
    /// las leería en `/proc/<pid>/cmdline` y `systemd-run` las dejaría en el journal.
    pub fn spawn_with(
        program: &str,
        argv: &[String],
        vars: &[(String, String)],
        cwd: &Path,
        reader: Reader,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Chat> {
        // En Windows, `claude` es `claude.cmd` (npm): `Command::new` solo prueba `.exe`.
        #[cfg(windows)]
        let program = crate::plataforma::find_program(program).unwrap_or_else(|| program.into());
        let mut child = crate::plataforma::no_window(&mut Command::new(program))
            .args(argv)
            .envs(vars.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let job = crate::plataforma::job_for(&child);
        let stdin: Stdin = Arc::new(Mutex::new(child.stdin.take()));
        let (stdout, stderr) = (child.stdout.take().expect("stdout con pipe"), child.stderr.take().expect("stderr con pipe"));
        let (err_tx, err_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = err_tx.send(stderr_tail(stderr));
        });
        let (tx, rx) = mpsc::channel();
        let writer = stdin.clone();
        std::thread::spawn(move || {
            let (mut protocol, mut out, mut line) = (Protocol::new(reader), BufReader::new(stdout), Vec::new());
            // `read_until` y no `lines`: un byte no UTF-8 cortaría la lectura con el proceso vivo.
            while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let event = protocol.feed(&String::from_utf8_lossy(&line));
                if let Some(t) = protocol.total.take()
                    && tx.send(Event::Total(t)).is_err()
                {
                    return;
                }
                match event {
                    Some(Event::Unsupported(id)) => {
                        let _ = write_line(&writer, &unsupported_line(&id));
                    }
                    Some(event) => {
                        if tx.send(event).is_err() {
                            return;
                        }
                        wake();
                    }
                    None => {}
                }
                if let Some(f) = protocol.failure.take() {
                    if tx.send(Event::Failed(f)).is_err() {
                        return;
                    }
                    wake();
                }
                let more = [protocol.pushed.take().map(Event::Pushed), protocol.spent.take().map(Event::Spent), std::mem::take(&mut protocol.extra_usage).then_some(Event::ExtraUsage)];
                for e in more.into_iter().flatten() {
                    if tx.send(e).is_err() {
                        return;
                    }
                    wake();
                }
                line.clear();
            }
            let stderr = err_rx.recv_timeout(STDERR_WAIT).unwrap_or_default();
            let _ = tx.send(Event::Exited { stderr });
            wake();
        });
        Ok(Chat { child: Some(child), job, stdin, rx, next_id: 0 })
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }

    pub fn send(&self, text: &str) -> io::Result<()> {
        write_line(&self.stdin, &user_line(text))
    }

    /// Mensaje con `content` como lista de bloques (texto e imágenes, o los de un `!-comando`).
    pub fn send_blocks(&self, content: &Value) -> io::Result<()> {
        write_line(&self.stdin, &blocks_line(content))
    }

    /// Mensaje para el turno en marcha (`steer_line`).
    pub fn steer(&self, uuid: &str, content: &Value) -> io::Result<()> {
        write_line(&self.stdin, &steer_line(uuid, content))
    }

    /// Cambia el modo de permisos; el nuevo llega como `Event::Mode`.
    pub fn set_mode(&mut self, mode: &str) -> io::Result<String> {
        self.control(json!({"subtype": "set_permission_mode", "mode": mode}))
    }

    pub fn set_model(&mut self, model: &str) -> io::Result<String> {
        self.control(json!({"subtype": "set_model", "model": model}))
    }

    pub fn answer(&self, id: &str, answer: &Answer) -> io::Result<()> {
        write_line(&self.stdin, &answer_line(id, answer))
    }

    /// Quien contesta el mensaje MCP de la petición `id`, desde cualquier hilo: una captura pesa y no se escribe en el de la interfaz.
    pub fn mcp_replier(&self, id: &str) -> impl FnOnce(Value) + Send + 'static {
        let (stdin, id) = (self.stdin.clone(), id.to_string());
        move |r| {
            let line = json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": {"mcp_response": r}}});
            let _ = write_line(&stdin, &line.to_string());
        }
    }

    /// Envía una petición nuestra y devuelve su id; la respuesta llega como `Event::Control`.
    pub fn control(&mut self, request: Value) -> io::Result<String> {
        self.next_id += 1;
        let id = format!("arusty-{}", self.next_id);
        write_line(&self.stdin, &control_line(&id, &request))?;
        Ok(id)
    }

    /// Corta el turno en curso. Claude contesta con `Event::Control` y acaba el turno con un `TurnEnd` de error.
    pub fn interrupt(&mut self) -> io::Result<String> {
        self.control(json!({"subtype": "interrupt"}))
    }
}

impl Chat {
    /// Como soltarlo, pero avisa por el canal cuando el proceso ha salido (o se mató tras `EXIT_GRACE`).
    /// Antes de lanzar otro `claude` sobre la misma sesión hay que esperar ese aviso.
    pub fn close(mut self) -> mpsc::Receiver<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> mpsc::Receiver<()> {
        // Sin `interrupt`, Claude acaba el turno entero antes de salir (20 s en una prueba).
        let _ = self.interrupt();
        self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
        shutdown_child(self.child.take(), self.job.take())
    }
}

/// Espera en un hilo a que `child` salga solo y lo mata si tarda más de `EXIT_GRACE`. Avisa por el canal al acabar
/// (al momento si no hay proceso).
pub(crate) fn shutdown_child(child: Option<Child>, job: Option<crate::plataforma::Job>) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    let Some(mut child) = child else {
        let _ = tx.send(());
        return rx;
    };
    std::thread::spawn(move || {
        let deadline = Instant::now() + EXIT_GRACE;
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
        }
        let _ = child.wait();
        #[allow(clippy::drop_non_drop)] // en Unix, `Job` está vacío
        drop(job); // Windows: mata lo que quede del árbol (`node`)
        let _ = tx.send(());
    });
    rx
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Item;

    // Líneas recortadas de una sesión real de Claude Code 2.1.337 en `stream-json`.
    const INIT: &str = r#"{"type":"system","subtype":"init","cwd":"/w","session_id":"s1","tools":["Bash"],"model":"claude-haiku-5-5","permissionMode":"default","uuid":"x"}"#;
    const REPLAY: &str = r#"{"type":"user","message":{"role":"user","content":"Responde solo: hola"},"session_id":"s1","parent_tool_use_id":null,"uuid":"u1","timestamp":"2026-12-08T20:00:00.000Z","isReplay":true}"#;
    const DELTA: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hola."}},"session_id":"s1","parent_tool_use_id":null,"uuid":"x"}"#;
    const THINKING_DELTA: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":50}},"session_id":"s1","parent_tool_use_id":null}"#;
    const TEXT: &str = r#"{"type":"assistant","message":{"model":"claude-haiku-5-5","id":"m1","type":"message","role":"assistant","content":[{"type":"text","text":"Hola."}]},"parent_tool_use_id":null,"session_id":"s1","uuid":"a1","timestamp":"2026-12-08T20:00:01.000Z"}"#;
    const ASK: &str = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Write","display_name":"Write","input":{"file_path":"/w/prueba.txt","content":"x"},"description":"prueba.txt","permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}],"tool_use_id":"t1"}}"#;
    const RESULT_OK: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_api_ms":1044,"stop_reason":"end_turn","session_id":"s1","total_cost_usd":0.005,"terminal_reason":"completed"}"#;
    const RESULT_CUT: &str = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s1","total_cost_usd":0.008,"terminal_reason":"aborted_streaming"}"#;

    fn items(e: Option<Event>) -> Vec<Item> {
        match e {
            Some(Event::Items(u)) => u.appended,
            other => panic!("se esperaba Items, llegó {other:?}"),
        }
    }

    #[test]
    fn un_turno_entero() {
        let mut p = Protocol::default();
        assert_eq!(
            p.feed(INIT),
            Some(Event::Init { session: "s1".into(), model: "claude-haiku-5-5".into(), mode: "default".into(), commands: vec![] })
        );
        assert!(matches!(&items(p.feed(REPLAY))[..], [Item::User { text, .. }] if text == "Responde solo: hola"));
        assert_eq!(p.feed(THINKING_DELTA), None, "el razonamiento llega vacío y no se enseña");
        assert_eq!(p.feed(DELTA), Some(Event::Delta("Hola.".into())));
        assert!(matches!(&items(p.feed(TEXT))[..], [Item::Note { text, .. }] if text == "Hola."));
        let end = p.feed(RESULT_OK);
        let Some(Event::TurnEnd { error: false, reason, usage }) = end else { panic!("{end:?}") };
        assert_eq!((reason.as_str(), usage), ("completed", serde_json::from_str::<Value>(RESULT_OK).unwrap()["usage"].clone()));
        assert_eq!(p.feed(r#"{"type":"rate_limit_event"}"#), None);
        assert_eq!(p.feed("no es json"), None);
    }

    #[test]
    fn el_uso_que_se_paga_aparte_y_el_gasto_se_notan() {
        let mut p = Protocol::default();
        p.feed(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","isUsingOverage":true}}"#);
        assert!(p.extra_usage);
        p.feed(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","isUsingOverage":false}}"#);
        assert!(!p.extra_usage && p.spent.is_none());
        p.feed(r#"{"type":"assistant","message":{"id":"m1","model":"claude-opus-5-5","content":[],"usage":{"output_tokens":1000}},"parent_tool_use_id":null}"#);
        assert!(p.spent.is_some_and(|s| s > 0.0));
    }

    // Capturadas el 2026-12-09: `/clear` y `set_permission_mode`.
    const RESET: &str = r#"{"type":"conversation_reset","session_id":"s1"}"#;
    const STATUS_MODE: &str = r#"{"type":"system","subtype":"status","status":null,"permissionMode":"plan","session_id":"s1"}"#;
    const STATUS_BUSY: &str = r#"{"type":"system","subtype":"status","status":"requesting","session_id":"s1"}"#;
    const INIT_CMDS: &str = r#"{"type":"system","subtype":"init","session_id":"s2","model":"claude-haiku-5-5","permissionMode":"plan","slash_commands":["compact","clear","model"]}"#;

    #[test]
    fn historial_de_una_sesion_que_no_existe() {
        // Busca en todo ~/.claude y ~/.codex: con la máquina cargada tarda más de 10 s.
        let (u, _) = load_history("no-existe-0000".into(), || {}).recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(u, Update::default(), "sin transcript: sin ítems y sin agente (sesión nueva)");
    }

    #[test]
    fn init_lleva_las_ordenes() {
        let mut p = Protocol::default();
        assert_eq!(
            p.feed(INIT_CMDS),
            Some(Event::Init {
                session: "s2".into(),
                model: "claude-haiku-5-5".into(),
                mode: "plan".into(),
                commands: vec!["compact".into(), "clear".into(), "model".into()]
            })
        );
    }

    #[test]
    fn tras_clear_los_indices_empiezan_de_cero() {
        let mut p = Protocol::default();
        p.feed(REPLAY);
        p.feed(TEXT);
        assert_eq!(p.feed(RESET), Some(Event::Reset));
        let Some(Event::Items(u)) = p.feed(&REPLAY.replace("u1", "u9")) else { panic!("se esperaba el mensaje") };
        assert!(u.changed.is_empty(), "un ítem de antes de /clear no cambia: {:?}", u.changed);
        assert_eq!(u.appended.len(), 1);
    }

    // Capturado el 2026-12-09 con Claude Code 2.1.337.
    const RATE: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1796841600,"rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":0.04,"resetsAt":1796841600,"status":"allowed"},"seven_day":{"utilization":0.17,"resetsAt":1797098400,"status":"allowed"}}},"session_id":"s1"}"#;

    #[test]
    fn el_uso_del_plan_llega_con_cada_turno() {
        let mut p = Protocol::default();
        let Some(Event::Usage(limits)) = p.feed(RATE) else { panic!("se esperaba el uso") };
        assert_eq!(limits.len(), 2);
        assert_eq!((limits[0].label.as_str(), limits[0].percent.round()), (crate::usage::SESSION_5H, 4.0));
        assert_eq!((limits[1].label.as_str(), limits[1].percent.round()), (crate::usage::WEEKLY, 17.0));
        assert_eq!(limits[0].resets_at, Some(std::time::UNIX_EPOCH + Duration::from_secs(1_796_841_600)));
    }

    #[test]
    fn reset_y_modo() {
        let mut p = Protocol::default();
        assert_eq!(p.feed(RESET), Some(Event::Reset));
        assert_eq!(p.feed(STATUS_MODE), Some(Event::Mode("plan".into())));
        assert_eq!(p.feed(STATUS_BUSY), None, "un status sin modo no es un cambio de modo");
    }

    #[test]
    fn sesion_nueva_en_auto() {
        let a = new_args("abc", "auto").unwrap();
        assert!(a.windows(2).any(|w| w == ["--session-id", "abc"]));
        assert!(a.windows(2).any(|w| w == ["--permission-mode", "auto"]));
        let d = new_args("abc", "default").unwrap();
        assert!(d.windows(2).any(|w| w == ["--permission-mode", "default"]) && !d.iter().any(|x| x == "auto"));
        assert!(!args(Some("abc")).unwrap().iter().any(|x| x == "--permission-mode"));
    }

    #[test]
    fn un_error_de_la_api_para_el_turno() {
        let mut p = Protocol::default();
        let line = r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"API Error: Rate limit reached"}]},"parent_tool_use_id":null,"session_id":"s1","error":"rate_limit"}"#;
        p.feed(line);
        assert_eq!(p.failure.take().as_deref(), Some("rate_limit: API Error: Rate limit reached"));
        p.feed(TEXT);
        assert_eq!(p.failure, None, "un mensaje normal no es un error");
    }

    #[test]
    fn una_interrupcion_acaba_el_turno_con_error() {
        let mut p = Protocol::default();
        let cut = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]},"parent_tool_use_id":null,"session_id":"s1","uuid":"u2","timestamp":"2026-12-08T20:00:02.000Z"}"#;
        assert_eq!(items(p.feed(cut)), [Item::Interrupted]);
        assert!(matches!(p.feed(RESULT_CUT), Some(Event::TurnEnd { error: true, .. })));
        let ack = r#"{"type":"control_response","response":{"subtype":"success","request_id":"arusty-1","response":{"still_queued":[]}}}"#;
        assert_eq!(p.feed(ack), Some(Event::Control { id: "arusty-1".into(), error: None, data: json!({"still_queued": []}) }));
    }

    /// Líneas de Claude Code 2.1.354: estado de un mensaje, tareas en segundo plano y permiso retirado.
    #[test]
    fn estados_de_un_mensaje_tareas_y_permiso_retirado() {
        let mut p = Protocol::default();
        let life = r#"{"type":"command_lifecycle","command_uuid":"u9","state":"started","uuid":"x"}"#;
        assert_eq!(p.feed(life), Some(Event::Command { uuid: "u9".into(), state: "started".into() }));
        let task = r#"{"type":"system","subtype":"task_started","task_id":"a1","description":"Auditar"}"#;
        assert!(matches!(p.feed(task), Some(Event::Task(v)) if v["task_id"] == "a1"));
        assert_eq!(p.feed(r#"{"type":"control_cancel_request","request_id":"r1"}"#), Some(Event::PermissionGone("r1".into())));
        let ask = r#"{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{},"suppress_always_allow_rule":true,"default_to_no":true}}"#;
        assert!(matches!(p.feed(ask), Some(Event::Permission(p)) if p.no_always && p.default_no));
        let line: Value = serde_json::from_str(&steer_line("u9", &json!("hola"))).unwrap();
        assert_eq!((line["priority"].as_str(), line["uuid"].as_str(), line["message"]["content"].as_str()), (Some("next"), Some("u9"), Some("hola")));
    }

    /// Secuencia real de la 2.1.354: el segundo mensaje que devuelve antes del `result` llegó a mitad de turno.
    #[test]
    fn el_segundo_mensaje_de_un_turno_llega_a_mitad() {
        let mut p = Protocol::default();
        let user = |t: &str| format!(r#"{{"type":"user","message":{{"role":"user","content":"{t}"}},"parent_tool_use_id":null,"isReplay":true,"uuid":"{t}"}}"#);
        let (init, result) = (r#"{"type":"system","subtype":"init","session_id":"s","model":"m"}"#, r#"{"type":"result","subtype":"success"}"#);
        p.feed(init);
        assert!(matches!(&items(p.feed(&user("a")))[..], [Item::User { .. }]));
        assert!(matches!(&items(p.feed(&user("b")))[..], [Item::Steer { .. }]));
        p.feed(result);
        p.feed(init);
        assert!(matches!(&items(p.feed(&user("c")))[..], [Item::User { .. }]), "el turno siguiente empieza con el suyo");
    }

    #[test]
    fn un_permiso_y_su_respuesta() {
        let mut p = Protocol::default();
        let Some(Event::Permission(perm)) = p.feed(ASK) else { panic!("se esperaba un permiso") };
        assert_eq!((perm.id.as_str(), perm.tool.as_str()), ("r1", "Write"));
        assert_eq!(perm.description.as_deref(), Some("prueba.txt"));
        assert_eq!(perm.tool_use_id.as_deref(), Some("t1"));
        assert_eq!(perm.reason, None);
        // Un hook que pide preguntar llega en `decision_reason`.
        let guard = ASK.replace(r#""tool_use_id":"t1""#, r#""tool_use_id":"t1","decision_reason":"Guardia: ECS","decision_reason_type":"hook""#);
        let Some(Event::Permission(g)) = p.feed(&guard) else { panic!("se esperaba un permiso") };
        assert_eq!(g.reason.as_deref(), Some("Guardia: ECS"));
        assert_eq!(perm.suggestions[0]["mode"], "acceptEdits");
        let line: Value = serde_json::from_str(&answer_line("r1", &Answer::Allow { input: perm.input.clone(), permissions: None })).unwrap();
        assert_eq!(line["response"]["request_id"], "r1");
        assert_eq!(line["response"]["response"]["behavior"], "allow");
        assert_eq!(line["response"]["response"]["updatedInput"]["content"], "x");
        let deny: Value = serde_json::from_str(&answer_line("r1", &Answer::Deny { message: "no".into() })).unwrap();
        assert_eq!(deny["response"]["response"], json!({"behavior": "deny", "message": "no"}));
    }

    #[test]
    fn una_peticion_desconocida_se_rechaza() {
        let mut p = Protocol::default();
        let dialog = r#"{"type":"control_request","request_id":"r9","request":{"subtype":"request_user_dialog"}}"#;
        assert_eq!(p.feed(dialog), Some(Event::Unsupported("r9".into())));
        let line: Value = serde_json::from_str(&unsupported_line("r9")).unwrap();
        assert_eq!((line["response"]["subtype"].as_str(), line["response"]["request_id"].as_str()), (Some("error"), Some("r9")));
    }

    /// Lo que manda la 2.1.354 al usar una herramienta de un servidor de Arusty.
    #[test]
    fn los_mensajes_del_lienzo_y_de_quien_es_un_permiso() {
        let mut p = Protocol::default();
        let m = r#"{"type":"control_request","request_id":"m1","request":{"subtype":"mcp_message","server_name":"lienzo","message":{"method":"tools/list","jsonrpc":"2.0","id":1}}}"#;
        assert!(matches!(p.feed(m), Some(Event::Mcp { id, message }) if id == "m1" && message["method"] == "tools/list"));
        assert_eq!(p.feed(&m.replace("lienzo", "otro")), Some(Event::Unsupported("m1".into())));
        let ask = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"mcp__lienzo__pulsar","mcp_server":{"name":"lienzo","source":"sdk"},"input":{}}}"#;
        assert!(matches!(p.feed(ask), Some(Event::Permission(p)) if p.lienzo));
        assert!(matches!(p.feed(&ask.replace("sdk", "project")), Some(Event::Permission(p)) if !p.lienzo), "un .mcp.json con ese nombre no cuela");
    }

    #[test]
    fn los_subagentes_no_entran_en_la_conversacion() {
        let mut p = Protocol::default();
        let sub = TEXT.replace(r#""parent_tool_use_id":null"#, r#""parent_tool_use_id":"t7""#);
        assert_eq!(p.feed(&sub), None);
        let sub_delta = DELTA.replace(r#""parent_tool_use_id":null"#, r#""parent_tool_use_id":"t7""#);
        assert_eq!(p.feed(&sub_delta), None);
    }

    #[test]
    fn no_arma_flags_con_un_id_invalido() {
        for id in ["--dangerously-skip-permissions", "-x", "x&calc", ""] {
            assert_eq!(args(Some(id)), None, "{id:?}");
            assert_eq!(new_args(id, "auto"), None, "{id:?}");
            assert_eq!(fork_args(id, "s2"), None, "{id:?}");
            assert_eq!(fork_args("s1", id), None, "{id:?}");
        }
        assert!(fork_args("s1", "s2").is_some() && new_args("s1", "auto").is_some());
    }

    #[test]
    fn flags_y_lineas_de_entrada() {
        assert_eq!(args(Some("abc")).unwrap().last().map(String::as_str), Some("abc"));
        assert!(args(None).unwrap().contains(&"--permission-prompt-tool=stdio".to_string()));
        let u: Value = serde_json::from_str(&user_line("hola")).unwrap();
        assert_eq!((u["type"].as_str(), u["message"]["content"].as_str()), (Some("user"), Some("hola")));
        let c: Value = serde_json::from_str(&control_line("arusty-1", &json!({"subtype": "interrupt"}))).unwrap();
        assert_eq!(c["request"]["subtype"], "interrupt");
    }

    #[test]
    fn stderr_guarda_solo_el_final() {
        let big: Vec<u8> = (0..10 * STDERR_TAIL).map(|i| b'a' + (i % 26) as u8).chain(*b"FIN").collect();
        let tail = stderr_tail(&big[..]);
        assert_eq!(tail.len(), STDERR_TAIL);
        assert!(tail.ends_with("FIN"));
        assert_eq!(stderr_tail(&b"corto"[..]), "corto");
    }

    /// Turno real contra `claude` con Haiku: `cargo test -p arusty chat::tests::turno_real -- --ignored`.
    /// Gasta unos céntimos de la cuenta activa.
    #[test]
    #[ignore]
    fn turno_real() {
        let dir = std::env::temp_dir().join(format!("arusty-chat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut argv = args(None).unwrap();
        // Sin hooks: la sesión de prueba no debe llegar al Arusty del usuario ni notificar.
        argv.extend(["--model".into(), "haiku".into(), "--settings".into(), r#"{"disableAllHooks":true}"#.into()]);
        let chat = Chat::spawn("claude", &argv, &dir, Reader::new(stats::Agent::Claude), || {}).unwrap();
        chat.send("Crea el fichero a.txt con el texto x usando Write. Nada más.").unwrap();
        let (mut asked, mut session) = (false, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match chat.rx.recv_timeout(left).expect("sin respuesta de claude") {
                Event::Init { session: s, .. } => session = Some(s),
                Event::Permission(p) => {
                    asked = true;
                    chat.answer(&p.id, &Answer::Allow { input: p.input, permissions: None }).unwrap();
                }
                Event::TurnEnd { error, .. } => {
                    assert!(!error);
                    break;
                }
                Event::Exited { stderr } => panic!("claude salió: {stderr}"),
                _ => {}
            }
        }
        assert!(session.is_some() && asked, "init y permiso");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap().trim(), "x");
        let (pid, started) = (chat.pid(), Instant::now());
        drop(chat);
        while std::path::Path::new(&format!("/proc/{pid}")).exists() && started.elapsed() < EXIT_GRACE {
            std::thread::sleep(Duration::from_millis(50));
        }
        // El hilo de `drop` espera al proceso; sin él quedaría zombi y `/proc/<pid>` seguiría existiendo.
        assert!(started.elapsed() < Duration::from_secs(3), "claude tardó {:?} en salir", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un turno real: envía `text`, contesta los permisos y devuelve los `Update` hasta el fin del turno.
    fn real_turn(chat: &Chat, text: &str) -> (String, Vec<Update>) {
        chat.send(text).unwrap();
        let (mut session, mut updates) = (String::new(), vec![]);
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            match chat.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("sin respuesta de claude") {
                Event::Init { session: s, .. } => session = s,
                Event::Items(u) => updates.push(u),
                Event::Permission(p) => chat.answer(&p.id, &Answer::Allow { input: p.input, permissions: None }).unwrap(),
                Event::TurnEnd { error, .. } => {
                    assert!(!error);
                    return (session, updates);
                }
                Event::Exited { stderr } => panic!("claude salió: {stderr}"),
                _ => {}
            }
        }
    }

    fn real_argv(mut argv: Vec<String>) -> Vec<String> {
        argv.extend(["--model".into(), "haiku".into(), "--settings".into(), r#"{"disableAllHooks":true}"#.into()]);
        argv
    }

    /// Reanudar con el historial no duplica mensajes:
    /// `cargo test -p arusty chat::tests::historial_y_turno_sin_duplicados -- --ignored`. Gasta unos céntimos.
    #[test]
    #[ignore]
    fn historial_y_turno_sin_duplicados() {
        let dir = std::env::temp_dir().join(format!("arusty-chat-hist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = crate::sidebar::new_session_id();
        let first = Chat::spawn("claude", &real_argv(new_args(&id, "auto").unwrap()), &dir, Reader::new(stats::Agent::Claude), || {}).unwrap();
        let (session, _) = real_turn(&first, "Responde solo: uno");
        assert_eq!(session, id);
        let pid = first.pid();
        let rx = first.close();
        rx.recv_timeout(Duration::from_secs(10)).expect("claude no salió");
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
        let (history, reader) = load_history(id.clone(), || {}).recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(history.agent, Some(stats::Agent::Claude), "con transcript, el agente dice que la sesión existe");
        let mut items = vec![];
        crate::conversation::apply(&mut items, history);
        let second = Chat::spawn("claude", &real_argv(args(Some(&id)).unwrap()), &dir, reader, || {}).unwrap();
        for u in real_turn(&second, "Responde solo: dos").1 {
            crate::conversation::apply(&mut items, u);
        }
        let users: Vec<_> = items.iter().filter_map(|i| if let Item::User { text, .. } = i { Some(text.as_str()) } else { None }).collect();
        assert_eq!(users, ["Responde solo: uno", "Responde solo: dos"]);
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
