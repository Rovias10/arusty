//! API local: el socket de control `$XDG_RUNTIME_DIR/arusty-ctl.sock`, su protocolo y `arusty ctl`. En Windows, la
//! named pipe de esa ruta (`live::pipe_name`, `plataforma::pipe::serve_duplex`).
//!
//! Una conexión lleva una petición en una línea JSON (`Request`) y recibe una respuesta en otra (`Reply`). Arusty lee
//! el PID y el UID del que conecta con `SO_PEERCRED` (`peer_cred`) y cierra la conexión si el UID no es el suyo; en
//! Windows, la DACL de la tubería solo deja abrirla al usuario y el PID sale de `GetNamedPipeClientProcessId`. Sin
//! egui: el hilo de cada conexión valida la petición (`parse_op`), resuelve el origen (`Peer`) y la pasa al hilo
//! principal (`CtlCall`), que contesta las lecturas con `answer_read` sobre un `Snapshot`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Read, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const VERSION: u32 = 1;
/// Lo que espera una escritura (`enviar`, `abrir_chat`) a que el usuario conteste en Arusty.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
/// Lo que espera el hilo de la conexión a que el hilo principal conteste una lectura o `notificar`.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Caracteres de `texto` y `mensaje`.
pub const MAX_TEXT: usize = 8000;
/// `notificar.texto` se corta a estos caracteres.
pub const NOTIFY_MAX: usize = 200;
/// Notificaciones por minuto y origen.
pub const NOTIFY_PER_MIN: usize = 6;
/// Conexiones abiertas a la vez; la siguiente se cierra con error.
pub const MAX_CONNECTIONS: usize = 8;
/// Lecturas por segundo en total; las demás esperan su turno.
pub const READS_PER_SEC: usize = 20;
const MAX_SESSIONS: usize = 50;
const TITLE_MAX: usize = 120;
const PREVIEW_MAX: usize = 300;
/// Caracteres del resultado de una herramienta en `conversacion`.
const TOOL_RESULT_MAX: usize = 200;
/// Bytes de una línea de petición: 8.000 caracteres escapados caben de sobra.
const MAX_LINE: u64 = 128 * 1024;

pub const NOT_RUNNING: &str = "Arusty no está abierto";
pub const REJECTED: &str = "rechazado por el usuario";
pub const NO_ANSWER: &str = "sin respuesta del usuario";
/// Origen en `ctl.log` de lo que llega por el descriptor del puente del móvil (`serve_phone`).
pub const PHONE: &str = "móvil";
/// Respuesta a una operación del móvil (`Op::phone_only`) que llega por el socket de la API local.
pub const PHONE_ONLY: &str = "esa operación solo llega por el puente del móvil";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    pub op: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datos: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Reply {
    pub fn good(datos: Value) -> Reply {
        Reply { ok: true, datos: Some(datos), error: None }
    }

    pub fn bad(error: impl Into<String>) -> Reply {
        Reply { ok: false, datos: None, error: Some(error.into()) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Sessions { project: Option<String>, open_only: bool },
    Status { session: String },
    Modules { name: Option<String> },
    Send { session: String, text: String },
    OpenChat { dir: String, account: Option<u32>, model: Option<String>, message: Option<String> },
    Notify { text: String, session: Option<String> },
    /// Mensajes de la sesión desde el índice `from` (`conversation_json`).
    Conversation { session: String, from: usize },
    /// Primer acceso de un móvil al puente: espera a que el usuario lo acepte en Arusty (solo por `serve_phone`).
    PhoneLogin { ip: String, agent: String },
    /// La sesión del móvil acabó, o se rechazó su acceso: contesta con otro token para la URL (solo por `serve_phone`).
    PhoneEnd,
    /// La dirección HTTPS por la que también se llega al puente (`tailscale serve`): desde ahora, la de la URL de acceso.
    PhoneAddress { url: String },
    /// Espera hasta que haya algo que el móvil no tenga (`phone_feed::Board::wait`): `list` y `rev` son lo último que vio.
    PhoneWatch { list: u64, open: Option<(String, Option<u64>)>, wait: Duration },
    /// Los mensajes de `session` de antes del número `before` (`phone_feed::Board::older`).
    PhoneOlder { session: String, before: usize },
}

impl Op {
    /// `sesiones`, `estado`, `modulos` y `conversacion`: sin confirmación y con el tope de `READS_PER_SEC`.
    pub fn is_read(&self) -> bool {
        matches!(self, Op::Sessions { .. } | Op::Status { .. } | Op::Modules { .. } | Op::Conversation { .. })
    }

    /// Las que solo existen por el canal del puente del móvil.
    pub fn phone_only(&self) -> bool {
        matches!(self, Op::PhoneLogin { .. } | Op::PhoneEnd | Op::PhoneAddress { .. } | Op::PhoneWatch { .. } | Op::PhoneOlder { .. })
    }
}

/// Lo que espera el hilo de la conexión a la respuesta del hilo principal, según la `op`.
pub fn timeout_for(op: &str) -> Duration {
    if matches!(op, "enviar" | "abrir_chat" | "login_movil") { CONFIRM_TIMEOUT } else { READ_TIMEOUT }
}

/// Un número entero desde 0; `None` si no está.
fn arg_u64(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or(format!("`{key}` tiene que ser un número entero desde 0")),
    }
}

fn arg_str(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{key}` tiene que ser un texto")),
    }
}

fn required(args: &Value, key: &str) -> Result<String, String> {
    arg_str(args, key)?.filter(|s| !s.trim().is_empty()).ok_or(format!("falta `{key}`"))
}

/// Un mensaje para otra sesión: no vacío, hasta `MAX_TEXT` caracteres y sin `/` ni `!` iniciales (una orden `/`
/// cambia el chat y `!` ejecuta fish).
fn check_text(key: &str, text: String) -> Result<String, String> {
    if text.chars().count() > MAX_TEXT {
        return Err(format!("`{key}` pasa de {MAX_TEXT} caracteres"));
    }
    if text.trim_start().starts_with(['/', '!']) {
        return Err("la API no manda órdenes / ni !".into());
    }
    Ok(text)
}

/// Valida la petición sin tocar el disco.
pub fn parse_op(req: &Request) -> Result<Op, String> {
    let a = &req.args;
    if !(a.is_object() || a.is_null()) {
        return Err("`args` tiene que ser un objeto".into());
    }
    Ok(match req.op.as_str() {
        "sesiones" => Op::Sessions {
            project: arg_str(a, "proyecto")?.filter(|p| !p.is_empty()),
            open_only: match a.get("abiertas") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("`abiertas` tiene que ser true o false".into()),
            },
        },
        "estado" => Op::Status { session: required(a, "sesion")? },
        "modulos" => Op::Modules { name: arg_str(a, "nombre")?.filter(|n| !n.is_empty()) },
        "enviar" => Op::Send { session: required(a, "sesion")?, text: check_text("texto", required(a, "texto")?)? },
        // Se enseñan en una tarjeta: sin caracteres de control y cortados.
        "login_movil" => {
            let shown = |key: &str, max: usize| -> Result<String, String> {
                Ok(cut(&arg_str(a, key)?.unwrap_or_default().chars().filter(|c| !c.is_control()).collect::<String>(), max))
            };
            Op::PhoneLogin { ip: shown("ip", 64)?, agent: shown("agente", 120)? }
        }
        "fin_movil" => Op::PhoneEnd,
        "direccion_movil" => {
            let url = required(a, "url")?;
            let host = url.strip_prefix("https://").unwrap_or_default();
            if host.is_empty() || host.len() > 120 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)) {
                return Err("`url` tiene que ser https://nombre[:puerto]".into());
            }
            Op::PhoneAddress { url }
        }
        "cambios" => {
            let rev = arg_u64(a, "rev")?;
            Op::PhoneWatch {
                list: arg_u64(a, "lista")?.unwrap_or(0),
                open: arg_str(a, "sesion")?.filter(|s| !s.is_empty()).map(|s| (s, rev)),
                wait: Duration::from_millis(arg_u64(a, "espera_ms")?.unwrap_or(0)),
            }
        }
        "anteriores" => Op::PhoneOlder { session: required(a, "sesion")?, before: arg_u64(a, "antes")?.and_then(|n| usize::try_from(n).ok()).ok_or("falta `antes`")? },
        "conversacion" => Op::Conversation {
            session: required(a, "sesion")?,
            from: arg_u64(a, "desde")?.and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
        },
        "abrir_chat" => {
            let dir = required(a, "carpeta")?;
            // Antes de tocar el disco (`dispatch` mira `is_dir` antes de la tarjeta): en Windows, sin rutas UNC.
            if !crate::plataforma::is_local_absolute(&dir) {
                return Err("`carpeta` tiene que ser una ruta absoluta".into());
            }
            let account = match a.get("cuenta") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("`cuenta` tiene que ser un número de cswap")?),
            };
            let model = arg_str(a, "modelo")?.filter(|m| !m.is_empty());
            if let Some(m) = &model
                && (m.len() > 64 || !m.chars().all(|c| c.is_ascii_alphanumeric() || "._-[]".contains(c)))
            {
                return Err("`modelo` solo admite letras, números y . _ - [ ], hasta 64".into());
            }
            let message = arg_str(a, "mensaje")?.filter(|m| !m.trim().is_empty()).map(|m| check_text("mensaje", m)).transpose()?;
            Op::OpenChat { dir, account, model, message }
        }
        "notificar" => Op::Notify { text: cut(&required(a, "texto")?, NOTIFY_MAX), session: arg_str(a, "sesion")?.filter(|s| !s.is_empty()) },
        other => return Err(format!("operación desconocida: {other}")),
    })
}

/// Un ítem de `conversacion`: `tipo`, `texto` y `at_ms` (0 si el ítem no lo tiene). El razonamiento no sale.
fn item_json(item: &crate::conversation::Item) -> Option<Value> {
    use crate::conversation::Item;
    let (tipo, texto, at_ms) = match item {
        Item::User { text, at_ms } | Item::Steer { text, at_ms } => ("usuario", text.clone(), *at_ms),
        Item::Reply { text, at_ms } => ("respuesta", text.clone(), *at_ms),
        Item::Note { text, at_ms, .. } => ("nota", text.clone(), *at_ms),
        Item::Interrupted => ("nota", "Interrumpido por el usuario".into(), 0),
        Item::Tool { name, summary, result, error, .. } => {
            let mut t = format!("{name}: {summary}");
            if *error {
                t += " (error)";
            }
            if let Some(r) = result.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                t += &format!("\n{}", cut(r, TOOL_RESULT_MAX));
            }
            ("herramienta", t, 0)
        }
        Item::Thinking { .. } => return None,
    };
    Some(json!({ "tipo": tipo, "texto": texto, "at_ms": at_ms }))
}

/// Datos de `conversacion`: los ítems desde el índice `from` y el total. Los índices cuentan sobre la lista sin
/// razonamiento.
pub fn conversation_json(items: &[crate::conversation::Item], from: usize) -> Value {
    let list: Vec<Value> = items.iter().filter_map(item_json).collect();
    json!({ "items": list.get(from..).unwrap_or_default(), "total": list.len() })
}

/// Lee entero el transcript de `session` (E/S: va en un hilo aparte, no en el principal) y contesta `conversacion`.
/// `closed`: la sesión no corre ni espera un permiso; su último comentario de Claude pasa a respuesta
/// (`conversation::close_turn`), como en la vista «Conversación».
pub fn read_conversation(roots: &crate::sessions::Roots, session: &str, from: usize, closed: bool) -> Reply {
    use crate::conversation::{Reader, apply, close_turn};
    let Some((agent, path)) = crate::agents::Finder::default().find(roots, session) else {
        return Reply::bad(format!("la sesión «{session}» no tiene transcript"));
    };
    let mut reader = Reader::new(agent);
    let mut items = vec![];
    crate::agents::read_lines(&path, 0, |line| {
        apply(&mut items, reader.feed(line));
        true
    });
    if closed && agent == stats::Agent::Claude {
        close_turn(&mut items);
    }
    Reply::good(conversation_json(&items, from))
}

/// Los `max` primeros caracteres de `s`, con `…` si sobraba algo.
pub fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// El id entero o un prefijo de 8 caracteres o más que solo tiene una sesión de `ids`.
pub fn resolve_session(prefix: &str, ids: &[&str]) -> Result<String, String> {
    let prefix = prefix.trim();
    if ids.contains(&prefix) {
        return Ok(prefix.to_string());
    }
    if prefix.chars().count() < 8 {
        return Err(format!("«{prefix}»: el prefijo de una sesión necesita al menos 8 caracteres"));
    }
    let found: Vec<&str> = ids.iter().copied().filter(|id| id.starts_with(prefix)).collect();
    match found.as_slice() {
        [] => Err(format!("no hay ninguna sesión «{prefix}»")),
        [one] => Ok(one.to_string()),
        many => Err(format!("«{prefix}» es ambiguo: {}", many.iter().take(10).copied().collect::<Vec<_>>().join(", "))),
    }
}

/// Una sesión tal como la ve la barra lateral, en datos simples.
#[derive(Clone, Debug, Default)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub project: String,
    pub agent: String,
    /// `live::label` del estado: `corriendo:Bash`, `permiso:…`, `tu-turno`…
    pub status: String,
    /// Ms Unix del último cambio de estado o de la última actividad, lo más reciente.
    pub since: u64,
    pub account: Option<String>,
    pub open: bool,
    pub preview: Option<String>,
}

/// Un panel de módulo abierto.
#[derive(Clone, Debug, Default)]
pub struct ModuleInfo {
    pub name: String,
    pub error: Option<String>,
    /// Segundos desde la última lectura buena; `None` si aún no hay ninguna.
    pub read_secs: Option<u64>,
    /// Bloques en el JSON de `leer` (`modules::block_json`).
    pub blocks: Vec<Value>,
}

/// Lo que necesitan las lecturas, copiado del hilo principal en una petición.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub sessions: Vec<SessionInfo>,
    pub modules: Vec<ModuleInfo>,
}

/// `corriendo:Bash` → (`corriendo`, `Bash`).
fn split_status(label: &str) -> (&str, Option<&str>) {
    match label.split_once(':') {
        Some((s, d)) => (s, Some(d)),
        None => (label, None),
    }
}

fn session_json(s: &SessionInfo) -> serde_json::Map<String, Value> {
    let (status, detail) = split_status(&s.status);
    let v = json!({
        "id": s.id,
        "titulo": cut(&s.title, TITLE_MAX),
        "proyecto": s.project,
        "agente": s.agent,
        "estado": status,
        "detalle": detail.map(|d| cut(d, TITLE_MAX)),
        "desde": s.since,
        "cuenta": s.account,
        "abierta": s.open,
    });
    let Value::Object(map) = v else { unreachable!() };
    map
}

/// Contesta `sesiones`, `estado` y `modulos` con los datos de `s`.
pub fn answer_read(op: &Op, s: &Snapshot) -> Reply {
    match op {
        Op::Sessions { project, open_only } => {
            let project = project.as_deref().map(str::to_lowercase);
            let mut list: Vec<&SessionInfo> = s
                .sessions
                .iter()
                .filter(|x| !open_only || x.open)
                .filter(|x| project.as_deref().is_none_or(|p| x.project.to_lowercase().contains(p)))
                .collect();
            list.sort_by(|a, b| b.since.cmp(&a.since).then_with(|| a.id.cmp(&b.id)));
            Reply::good(Value::Array(list.into_iter().take(MAX_SESSIONS).map(|x| Value::Object(session_json(x))).collect()))
        }
        Op::Status { session } => {
            let ids: Vec<&str> = s.sessions.iter().map(|x| x.id.as_str()).collect();
            match resolve_session(session, &ids) {
                Err(e) => Reply::bad(e),
                Ok(id) => {
                    let Some(x) = s.sessions.iter().find(|x| x.id == id) else { return Reply::bad(format!("no hay ninguna sesión «{id}»")) };
                    let mut map = session_json(x);
                    map.insert("ultimo_texto".into(), json!(x.preview.as_deref().map(|p| cut(p, PREVIEW_MAX))));
                    Reply::good(Value::Object(map))
                }
            }
        }
        Op::Modules { name } => {
            let name = name.as_deref().map(str::to_lowercase);
            let list = s
                .modules
                .iter()
                .filter(|m| name.as_deref().is_none_or(|n| m.name.to_lowercase().contains(n)))
                .map(|m| json!({ "nombre": m.name, "error": m.error, "leido_hace_s": m.read_secs, "bloques": m.blocks }))
                .collect();
            Reply::good(Value::Array(list))
        }
        _ => Reply::bad("no es una lectura"),
    }
}

/// Quien conecta: su PID, la cadena de antepasados (él primero), el agente del que desciende y el `comm` del
/// proceso que se enseña como origen (el agente o, sin él, el padre del que conecta). Lo lee el hilo de la conexión (E/S en `/proc` o Toolhelp32).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Peer {
    pub pid: u32,
    pub chain: Vec<u32>,
    pub agent: Option<u32>,
    pub comm: String,
}

impl Peer {
    pub fn read(pid: u32) -> Peer {
        let chain = crate::live::ancestors(pid);
        let agent = crate::live::agent_pid(pid);
        // `arusty ctl` lo lanza un script: sin agente, el origen que se enseña es ese script, el padre del que conecta.
        let shown = agent.or(chain.get(1).copied()).unwrap_or(pid);
        let comm = crate::plataforma::process_name(shown).unwrap_or_default();
        Peer { pid, agent, chain, comm }
    }
}

/// Texto del origen y clave para los topes por origen. `session_title`: la sesión del agente del que desciende
/// (`LiveStates::pid_session`); `pane`: PID y título del panel del que desciende.
pub fn origin(peer: &Peer, session_title: Option<&str>, pane: Option<(u32, &str)>) -> (String, u32) {
    if let (Some(agent), Some(title)) = (peer.agent, session_title) {
        return (format!("la sesión «{}»", cut(title, 60)), agent);
    }
    if let Some((pid, title)) = pane {
        return (format!("la consola del panel «{}»", cut(title, 60)), pid);
    }
    let shown = peer.agent.or(peer.chain.get(1).copied()).unwrap_or(peer.pid);
    (format!("el proceso {shown} ({})", cut(&peer.comm, 32)), shown)
}

/// Topes por clave en una ventana de tiempo (`notificar`: `NOTIFY_PER_MIN` por minuto y origen).
#[derive(Debug, Default)]
pub struct RateLimit {
    hits: HashMap<u32, VecDeque<Instant>>,
}

impl RateLimit {
    pub fn allow(&mut self, key: u32, max: usize, window: Duration, now: Instant) -> bool {
        self.hits.retain(|_, q| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= window) {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = self.hits.entry(key).or_default();
        if q.len() >= max {
            return false;
        }
        q.push_back(now);
        true
    }
}

/// Una línea de `ctl.log`: fecha, origen, operación, destino, los 200 primeros caracteres del texto y la respuesta.
pub fn log_line(at: &str, origin: &str, op: &str, target: &str, text: &str, result: &str) -> String {
    let text = cut(text, 200).replace(['\n', '\t'], " ");
    format!("{at}\t{origin}\t{op}\t{target}\t{text}\t{result}\n")
}

/// Petición que el hilo de una conexión pasa al hilo principal. `reply` lleva la respuesta de vuelta.
#[derive(Debug)]
pub struct CtlCall {
    pub op: Op,
    pub peer: Peer,
    /// Llegó por el descriptor del puente del móvil (`serve_phone`): `enviar` va sin tarjeta. Nunca por el socket.
    pub phone: bool,
    pub reply: mpsc::Sender<Reply>,
}

/// PID y UID del proceso al otro lado de `s` (`SO_PEERCRED`).
#[cfg(unix)]
pub fn peer_cred(s: &UnixStream) -> std::io::Result<(u32, u32)> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` y `len` viven durante la llamada y `len` es el tamaño de `cred`.
    let r = unsafe {
        libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast::<libc::c_void>(), &mut len)
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((cred.pid as u32, cred.uid))
}

#[cfg(unix)]
fn my_uid() -> u32 {
    // SAFETY: `geteuid` no tiene precondiciones.
    unsafe { libc::geteuid() }
}

/// Tope de lecturas por segundo, compartido por los hilos de las conexiones.
#[derive(Default)]
struct Throttle(Mutex<VecDeque<Instant>>);

impl Throttle {
    fn wait(&self) {
        loop {
            let now = Instant::now();
            let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
            while q.front().is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(1)) {
                q.pop_front();
            }
            if q.len() < READS_PER_SEC {
                q.push_back(now);
                return;
            }
            let rest = Duration::from_secs(1).saturating_sub(now.duration_since(q[0]));
            drop(q);
            std::thread::sleep(rest);
        }
    }
}

/// Crea el socket de control en `path` (0600; borra el que quedara de otra Arusty) y lo atiende en un hilo.
#[cfg(unix)]
pub fn listen(path: &Path, send: impl Fn(CtlCall) + Send + Sync + 'static) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // Solo lo llama la Arusty que creó el socket de hooks: uno que ya exista es de una que se cerró mal.
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    serve(listener, send);
    Ok(())
}

/// Atiende `listener` en el hilo `arusty-ctl`: un hilo corto por conexión, como mucho `MAX_CONNECTIONS` a la vez.
#[cfg(unix)]
pub fn serve(listener: UnixListener, send: impl Fn(CtlCall) + Send + Sync + 'static) {
    let send = Arc::new(send);
    let open = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(Throttle::default());
    let _ = std::thread::Builder::new().name("arusty-ctl".into()).spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            if !admit(&open, &mut stream) {
                continue;
            }
            let (send, open, reads) = (send.clone(), open.clone(), reads.clone());
            std::thread::spawn(move || {
                if let Ok((pid, uid)) = peer_cred(&stream)
                    && uid == my_uid()
                {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    connection(&mut stream, pid, &*send, &reads);
                }
                open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
}

/// Escucha la tubería de `path` (`live::pipe_name`) con un hilo por conexión, como mucho `MAX_CONNECTIONS` a la vez.
/// Falla si otra Arusty ya la tiene.
#[cfg(windows)]
pub fn listen(path: &Path, send: impl Fn(CtlCall) + Send + Sync + 'static) -> std::io::Result<()> {
    let open = AtomicUsize::new(0);
    let reads = Throttle::default();
    crate::plataforma::pipe::serve_duplex(&crate::live::pipe_name(path), move |mut conn, pid| {
        if admit(&open, &mut conn) {
            connection(&mut conn, pid, &send, &reads);
            // Espera a que el cliente lea la respuesta antes de cerrar la tubería.
            let _ = conn.sync_all();
            open.fetch_sub(1, Ordering::SeqCst);
        }
    })
}

/// Cuenta una conexión en `open`. Si ya hay `MAX_CONNECTIONS`, contesta con un error y devuelve `false`.
fn admit(open: &AtomicUsize, stream: &mut impl Write) -> bool {
    if open.fetch_add(1, Ordering::SeqCst) < MAX_CONNECTIONS {
        return true;
    }
    open.fetch_sub(1, Ordering::SeqCst);
    let _ = write_line(stream, &Reply::bad("demasiadas conexiones abiertas con Arusty"));
    false
}

/// Lee una petición de `stream`, la pasa al hilo principal con el origen `pid` y escribe la respuesta.
fn connection(stream: &mut (impl Read + Write), pid: u32, send: &dyn Fn(CtlCall), reads: &Throttle) {
    let reply = match read_line::<Request>(stream) {
        Err(e) => Reply::bad(e),
        Ok(req) => dispatch(req, || Peer::read(pid), false, send, reads),
    };
    let _ = write_line(stream, &reply);
}

/// Peticiones del puente que esperan respuesta a la vez.
const PHONE_CALLS: usize = 24;

/// Atiende en el hilo `arusty-movil` el extremo de Arusty del canal del puente del móvil (`phone.rs`): una petición por
/// línea y su respuesta en otra, como el socket, pero con autoridad de móvil (`CtlCall::phone`). La credencial es el propio
/// canal: solo lo tiene el hijo que lanzó Arusty. Una petición con `id` se contesta desde su hilo, con el mismo `id` y sin
/// esperar a las de antes (`cambios` tarda hasta que algo cambia). El hilo acaba cuando el puente cierra su extremo.
pub fn serve_phone(
    read: impl Read + Send + 'static,
    write: impl Write + Send + 'static,
    peer: Peer,
    board: Arc<crate::phone_feed::Board>,
    send: impl Fn(CtlCall) + Send + Sync + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("arusty-movil".into()).spawn(move || {
        let out = Arc::new(Mutex::new(write));
        let shared = Arc::new((peer, board, send, Throttle::default(), AtomicUsize::new(0)));
        let mut lines = std::io::BufReader::new(read);
        loop {
            let mut line = String::new();
            match (&mut lines).take(MAX_LINE).read_line(&mut line) {
                Ok(0) | Err(_) => return,
                // Sin salto de línea al llegar al tope: el resto de la línea quedaría como petición siguiente.
                Ok(_) if !line.ends_with('\n') => return,
                Ok(_) => {}
            }
            let (id, req) = match serde_json::from_str::<PhoneRequest>(line.trim_end()) {
                Ok(r) => (r.id, r.req),
                Err(e) => {
                    let _ = write_phone(&out, None, Reply::bad(format!("la línea no es JSON válido: {e}")));
                    continue;
                }
            };
            let Some(id) = id else {
                let (peer, board, send, reads, _) = &*shared;
                if write_phone(&out, None, dispatch_phone(req, peer, board, send, reads)).is_err() {
                    return;
                }
                continue;
            };
            if shared.4.fetch_add(1, Ordering::SeqCst) >= PHONE_CALLS {
                shared.4.fetch_sub(1, Ordering::SeqCst);
                let _ = write_phone(&out, Some(id), Reply::bad("demasiadas peticiones a la vez"));
                continue;
            }
            let (shared, out) = (shared.clone(), out.clone());
            std::thread::spawn(move || {
                let (peer, board, send, reads, open) = &*shared;
                let reply = dispatch_phone(req, peer, board, send, reads);
                open.fetch_sub(1, Ordering::SeqCst);
                let _ = write_phone(&out, Some(id), reply);
            });
        }
    })
}

/// Una petición del puente: la de siempre, más el `id` que vuelve en su respuesta.
#[derive(Deserialize)]
struct PhoneRequest {
    id: Option<u64>,
    #[serde(flatten)]
    req: Request,
}

fn write_phone(out: &Mutex<impl Write>, id: Option<u64>, reply: Reply) -> std::io::Result<()> {
    #[derive(Serialize)]
    struct Answer {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(flatten)]
        reply: Reply,
    }
    write_line(&mut *out.lock().unwrap_or_else(|e| e.into_inner()), &Answer { id, reply })
}

/// `cambios` y `anteriores` se contestan aquí, sin pasar por el hilo principal salvo para pedirle una lista al día; lo demás,
/// como cualquier petición de la API.
fn dispatch_phone(req: Request, peer: &Peer, board: &crate::phone_feed::Board, send: &(impl Fn(CtlCall) + Sync), reads: &Throttle) -> Reply {
    let op = if req.v == VERSION { parse_op(&req).ok() } else { None };
    let Some(op @ (Op::PhoneWatch { .. } | Op::PhoneOlder { .. })) = op else {
        return dispatch(req, || peer.clone(), true, send, reads);
    };
    if board.stale() {
        let (tx, rx) = mpsc::channel();
        send(CtlCall { op: op.clone(), peer: peer.clone(), phone: true, reply: tx });
        if rx.recv_timeout(READ_TIMEOUT).is_err() {
            return Reply::bad("Arusty no contestó a tiempo");
        }
    }
    match op {
        Op::PhoneWatch { list, open, wait } => board.wait(&crate::phone_feed::Ask { list, open, wait }),
        Op::PhoneOlder { session, before } => board.older(&session, before),
        _ => unreachable!("filtrado arriba"),
    }
}

/// Valida `req` y la pasa al hilo principal. `peer` se lee solo si la petición es válida (E/S en `/proc`).
fn dispatch(req: Request, peer: impl FnOnce() -> Peer, phone: bool, send: &dyn Fn(CtlCall), reads: &Throttle) -> Reply {
    if req.v != VERSION {
        return Reply::bad(format!("versión de protocolo no soportada: {} (esta Arusty habla la {VERSION})", req.v));
    }
    let op = match parse_op(&req) {
        Ok(op) => op,
        Err(e) => return Reply::bad(e),
    };
    if op.phone_only() && !phone {
        return Reply::bad(PHONE_ONLY);
    }
    let peer = peer();
    if let Op::OpenChat { dir, .. } = &op
        && !Path::new(dir).is_dir()
    {
        return Reply::bad(format!("«{dir}» no es una carpeta"));
    }
    if op.is_read() {
        reads.wait();
    }
    let (tx, rx) = mpsc::channel();
    send(CtlCall { op, peer, phone, reply: tx });
    let write = timeout_for(&req.op) == CONFIRM_TIMEOUT;
    rx.recv_timeout(timeout_for(&req.op)).unwrap_or_else(|_| Reply::bad(if write { NO_ANSWER } else { "Arusty no contestó a tiempo" }))
}

fn read_line<T: for<'de> Deserialize<'de>>(stream: &mut impl Read) -> Result<T, String> {
    let mut line = String::new();
    std::io::BufReader::new(stream.take(MAX_LINE)).read_line(&mut line).map_err(|e| format!("no se pudo leer: {e}"))?;
    if !line.ends_with('\n') && line.len() as u64 >= MAX_LINE {
        return Err("petición demasiado larga".into());
    }
    serde_json::from_str(line.trim_end()).map_err(|e| format!("la línea no es JSON válido: {e}"))
}

fn write_line(stream: &mut impl Write, v: &impl Serialize) -> std::io::Result<()> {
    let mut text = serde_json::to_string(v).map_err(std::io::Error::other)?;
    text.push('\n');
    stream.write_all(text.as_bytes())
}

#[derive(Debug, PartialEq)]
pub enum CallError {
    /// No hay socket o nadie escucha en él.
    NotRunning,
    /// Arusty no contestó en el tiempo dado.
    NoAnswer,
    Io(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::NotRunning => f.write_str(NOT_RUNNING),
            CallError::NoAnswer => f.write_str("Arusty no contestó a tiempo"),
            CallError::Io(e) => write!(f, "error hablando con Arusty: {e}"),
        }
    }
}

/// Manda `req` a la Arusty que escucha en `socket` y espera su respuesta como mucho `timeout`.
#[cfg(unix)]
pub fn call(socket: &Path, req: &Request, timeout: Duration) -> Result<Reply, CallError> {
    use std::io::ErrorKind::*;
    let mut s = UnixStream::connect(socket).map_err(|e| match e.kind() {
        NotFound | ConnectionRefused => CallError::NotRunning,
        _ => CallError::Io(e.to_string()),
    })?;
    let io = |e: std::io::Error| match e.kind() {
        WouldBlock | TimedOut => CallError::NoAnswer,
        _ => CallError::Io(e.to_string()),
    };
    s.set_read_timeout(Some(timeout)).map_err(io)?;
    s.set_write_timeout(Some(Duration::from_secs(5))).map_err(io)?;
    write_line(&mut s, req).map_err(io)?;
    let mut line = vec![];
    std::io::BufReader::new(s).read_until(b'\n', &mut line).map_err(io)?;
    parse_reply(&line)
}

/// Manda `req` a la Arusty que escucha en la tubería de `socket` (`live::pipe_name`) y espera su respuesta como mucho
/// `timeout`.
#[cfg(windows)]
pub fn call(socket: &Path, req: &Request, timeout: Duration) -> Result<Reply, CallError> {
    let mut line = serde_json::to_vec(req).map_err(|e| CallError::Io(e.to_string()))?;
    line.push(b'\n');
    let line = crate::plataforma::pipe::request(&crate::live::pipe_name(socket), &line, timeout).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => CallError::NotRunning,
        std::io::ErrorKind::TimedOut => CallError::NoAnswer,
        _ => CallError::Io(e.to_string()),
    })?;
    parse_reply(&line)
}

fn parse_reply(line: &[u8]) -> Result<Reply, CallError> {
    if line.is_empty() {
        return Err(CallError::Io("Arusty cerró la conexión sin contestar".into()));
    }
    serde_json::from_slice(line.trim_ascii_end()).map_err(|e| CallError::Io(format!("respuesta que no es JSON: {e}")))
}

const USAGE: &str = "uso: arusty ctl <orden> [--json]
  sesiones [--proyecto <texto>] [--abiertas]
  estado <sesion>
  modulos [<nombre>]
  enviar <sesion> <texto>            («-» como texto lee stdin)
  conversacion <sesion> [--desde N]
  abrir-chat --carpeta <ruta> [--cuenta N] [--modelo M] [--mensaje T]
  notificar <texto> [--sesion <id>]
Salida: 0 bien, 1 error, 2 rechazado o sin respuesta, 3 Arusty no está abierto.";

/// Convierte la línea de órdenes de `arusty ctl` en petición. Devuelve también si se pidió `--json`.
fn cli_request(args: &[String], stdin: &mut dyn FnMut() -> String) -> Result<(Request, bool), String> {
    let mut json_out = false;
    let mut flags: HashMap<&str, String> = HashMap::new();
    let mut open_only = false;
    let mut pos: Vec<&str> = vec![];
    let mut it = args.iter().map(String::as_str);
    let cmd = it.next().ok_or("falta la orden")?;
    while let Some(a) = it.next() {
        match a {
            "--json" => json_out = true,
            "--abiertas" => open_only = true,
            "--proyecto" | "--carpeta" | "--cuenta" | "--modelo" | "--mensaje" | "--sesion" | "--desde" => {
                let v = it.next().ok_or(format!("falta el valor de {a}"))?;
                flags.insert(&a[2..], v.to_string());
            }
            f if f.starts_with("--") => return Err(format!("opción desconocida: {f}")),
            p => pos.push(p),
        }
    }
    let flag = |k: &str| flags.get(k).cloned();
    let (op, args) = match (cmd, pos.as_slice()) {
        ("sesiones", []) => ("sesiones", json!({ "proyecto": flag("proyecto"), "abiertas": open_only })),
        ("estado", [s]) => ("estado", json!({ "sesion": s })),
        ("modulos", []) => ("modulos", json!({})),
        ("modulos", [n]) => ("modulos", json!({ "nombre": n })),
        ("enviar", [s, t]) => ("enviar", json!({ "sesion": s, "texto": if *t == "-" { stdin() } else { t.to_string() } })),
        ("abrir-chat", []) => {
            let account = flag("cuenta").map(|c| c.parse::<u32>().map_err(|_| format!("--cuenta {c}: no es un número"))).transpose()?;
            ("abrir_chat", json!({ "carpeta": flag("carpeta"), "cuenta": account, "modelo": flag("modelo"), "mensaje": flag("mensaje") }))
        }
        ("notificar", [t]) => ("notificar", json!({ "texto": t, "sesion": flag("sesion") })),
        ("conversacion", [s]) => {
            let from = flag("desde").map(|d| d.parse::<u64>().map_err(|_| format!("--desde {d}: no es un número"))).transpose()?;
            let mut args = json!({ "sesion": s });
            if let Some(d) = from {
                args["desde"] = json!(d);
            }
            ("conversacion", args)
        }
        ("sesiones" | "estado" | "modulos" | "enviar" | "abrir-chat" | "notificar" | "conversacion", _) => return Err(format!("argumentos de más o de menos para «{cmd}»")),
        _ => return Err(format!("orden desconocida: {cmd}")),
    };
    Ok((Request { v: VERSION, op: op.into(), args }, json_out))
}

fn text_of(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Salida legible de `datos` (sin `--json`).
fn human(op: &str, datos: &Value) -> String {
    let field = |v: &Value, k: &str| text_of(v.get(k).unwrap_or(&Value::Null));
    let mut out = String::new();
    match op {
        "sesiones" => {
            for s in datos.as_array().into_iter().flatten() {
                let id = field(s, "id");
                let mark = if s.get("abierta") == Some(&Value::Bool(true)) { '*' } else { ' ' };
                out += &format!(
                    "{mark} {:<8} {:<10} {:<6} {:<20} {}\n",
                    id.chars().take(8).collect::<String>(),
                    field(s, "estado"),
                    field(s, "agente"),
                    cut(&field(s, "proyecto"), 20),
                    field(s, "titulo")
                );
            }
        }
        "estado" => {
            for k in ["id", "titulo", "proyecto", "agente", "estado", "detalle", "cuenta", "ultimo_texto"] {
                out += &format!("{k}: {}\n", field(datos, k));
            }
        }
        "modulos" => {
            for m in datos.as_array().into_iter().flatten() {
                out += &format!("{} (leído hace {} s)\n", field(m, "nombre"), field(m, "leido_hace_s"));
                if let Some(Value::String(e)) = m.get("error") {
                    out += &format!("  error: {e}\n");
                }
                for b in m.get("bloques").and_then(Value::as_array).into_iter().flatten() {
                    out += &format!("  {}\n", serde_json::to_string(b).unwrap_or_default());
                }
            }
        }
        "notificar" => {}
        "conversacion" => {
            for i in datos.get("items").and_then(Value::as_array).into_iter().flatten() {
                out += &format!("[{}] {}\n", field(i, "tipo"), field(i, "texto"));
            }
        }
        _ => out += &format!("{}\n", serde_json::to_string(datos).unwrap_or_default()),
    }
    out
}

/// `arusty ctl …`: devuelve el código de salida.
pub fn main(args: &[String]) -> i32 {
    let mut stdin = || {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        s
    };
    let (req, json_out) = match cli_request(args, &mut stdin) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("arusty ctl: {e}\n{USAGE}");
            return 1;
        }
    };
    // Lo que se puede comprobar sin Arusty falla ya, sin «Esperando confirmación».
    if let Err(e) = parse_op(&req) {
        eprintln!("arusty ctl: {e}");
        return 1;
    }
    if timeout_for(&req.op) == CONFIRM_TIMEOUT {
        eprintln!("Esperando confirmación en Arusty…");
    }
    match call(&crate::live::ctl_socket_path(), &req, timeout_for(&req.op) + Duration::from_secs(5)) {
        Err(e) => {
            eprintln!("arusty ctl: {e}");
            match e {
                CallError::NotRunning => 3,
                CallError::NoAnswer => 2,
                CallError::Io(_) => 1,
            }
        }
        Ok(Reply { ok: true, datos, .. }) => {
            let datos = datos.unwrap_or(Value::Null);
            if json_out {
                println!("{}", serde_json::to_string_pretty(&datos).unwrap_or_default());
            } else {
                print!("{}", human(&req.op, &datos));
            }
            0
        }
        Ok(Reply { error, .. }) => {
            let e = error.unwrap_or_default();
            eprintln!("arusty ctl: {e}");
            if e == REJECTED || e == NO_ANSWER { 2 } else { 1 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una carpeta absoluta en cada sistema (`abrir_chat` pide ruta absoluta).
    const DIR: &str = if cfg!(windows) { r"C:\tmp" } else { "/tmp" };

    fn req(op: &str, args: Value) -> Request {
        Request { v: 1, op: op.into(), args }
    }

    fn info(id: &str, project: &str, since: u64, open: bool) -> SessionInfo {
        SessionInfo { id: id.into(), title: format!("título {id}"), project: project.into(), agent: "claude".into(), status: "tu-turno".into(), since, open, ..Default::default() }
    }

    #[test]
    fn parse_op_de_cada_operacion() {
        assert_eq!(parse_op(&req("sesiones", Value::Null)), Ok(Op::Sessions { project: None, open_only: false }));
        assert_eq!(
            parse_op(&req("sesiones", json!({"proyecto": "back", "abiertas": true}))),
            Ok(Op::Sessions { project: Some("back".into()), open_only: true })
        );
        assert!(parse_op(&req("sesiones", json!({"abiertas": "sí"}))).is_err());
        assert_eq!(parse_op(&req("estado", json!({"sesion": "4f1c2a9e"}))), Ok(Op::Status { session: "4f1c2a9e".into() }));
        assert_eq!(parse_op(&req("estado", json!({}))), Err("falta `sesion`".into()));
        assert!(parse_op(&req("estado", json!({"sesion": 3}))).is_err());
        assert_eq!(parse_op(&req("modulos", json!({"nombre": "salud"}))), Ok(Op::Modules { name: Some("salud".into()) }));
        assert_eq!(
            parse_op(&req("enviar", json!({"sesion": "4f1c2a9e", "texto": "Revisa el último commit."}))),
            Ok(Op::Send { session: "4f1c2a9e".into(), text: "Revisa el último commit.".into() })
        );
        assert_eq!(
            parse_op(&req("abrir_chat", json!({"carpeta": DIR, "cuenta": 2, "modelo": "claude-opus-5-5[1m]", "mensaje": "hola"}))),
            Ok(Op::OpenChat { dir: DIR.into(), account: Some(2), model: Some("claude-opus-5-5[1m]".into()), message: Some("hola".into()) })
        );
        assert!(parse_op(&req("abrir_chat", json!({"carpeta": "tmp"}))).is_err());
        if cfg!(windows) {
            for bad in [r"\\host\share", "//host/share", r"\\?\UNC\h\s", "C:foo", "/tmp"] {
                assert!(parse_op(&req("abrir_chat", json!({"carpeta": bad}))).is_err(), "{bad}");
            }
            assert!(parse_op(&req("abrir_chat", json!({"carpeta": r"C:\Users\José"}))).is_ok());
        } else {
            assert!(parse_op(&req("abrir_chat", json!({"carpeta": "/home/José"}))).is_ok());
        }
        assert!(parse_op(&req("abrir_chat", json!({"carpeta": DIR, "cuenta": "dos"}))).is_err());
        assert!(parse_op(&req("abrir_chat", json!({"carpeta": DIR, "cuenta": -1}))).is_err());
        assert_eq!(parse_op(&req("notificar", json!({"texto": "verde sano"}))), Ok(Op::Notify { text: "verde sano".into(), session: None }));
        assert!(parse_op(&req("notificar", json!({}))).is_err());
        assert!(parse_op(&req("borrar", json!({}))).is_err());
        assert!(parse_op(&req("sesiones", json!([1]))).is_err());
        // `login_movil`: la IP y el navegador se enseñan en una tarjeta; sin caracteres de control y cortados.
        assert_eq!(
            parse_op(&req("login_movil", json!({"ip": "100.64.0.7", "agente": "Mozilla/5.0\u{1b}[2J\n(Android)"}))),
            Ok(Op::PhoneLogin { ip: "100.64.0.7".into(), agent: "Mozilla/5.0[2J(Android)".into() })
        );
        let Ok(Op::PhoneLogin { ip, agent }) = parse_op(&req("login_movil", json!({"ip": "1".repeat(300), "agente": "x".repeat(300)}))) else { panic!() };
        assert!(ip.chars().count() <= 65 && agent.chars().count() <= 121, "{ip} {agent}");
        assert_eq!(parse_op(&req("login_movil", json!({}))), Ok(Op::PhoneLogin { ip: String::new(), agent: String::new() }));
        assert!(parse_op(&req("login_movil", json!({"agente": 3}))).is_err());
        assert_eq!(timeout_for("login_movil"), CONFIRM_TIMEOUT);
        let address = |url: &str| parse_op(&req("direccion_movil", json!({ "url": url })));
        assert_eq!(address("https://pc.tail1.ts.net:8443"), Ok(Op::PhoneAddress { url: "https://pc.tail1.ts.net:8443".into() }));
        for bad in ["http://pc.ts.net", "https://", "https://a/b", "https://a@b", "javascript:1"] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parse_op_de_conversacion() {
        assert_eq!(parse_op(&req("conversacion", json!({"sesion": "4f1c2a9e"}))), Ok(Op::Conversation { session: "4f1c2a9e".into(), from: 0 }));
        assert_eq!(parse_op(&req("conversacion", json!({"sesion": "4f1c2a9e", "desde": 12}))), Ok(Op::Conversation { session: "4f1c2a9e".into(), from: 12 }));
        assert!(parse_op(&req("conversacion", json!({}))).is_err());
        for d in [json!(-1), json!("3"), json!(1.5)] {
            assert!(parse_op(&req("conversacion", json!({"sesion": "4f1c2a9e", "desde": d}))).is_err(), "{d}");
        }
        assert!(parse_op(&req("conversacion", json!({"sesion": "x"}))).unwrap().is_read());
        assert_eq!(timeout_for("conversacion"), READ_TIMEOUT);
    }

    #[test]
    fn conversacion_desde_un_transcript() {
        use crate::conversation::{Item, ToolKind};
        let tool = |result: Option<String>| Item::Tool { id: "t1".into(), name: "Bash".into(), summary: "cargo test".into(), kind: ToolKind::Plain, result, error: false, edit: None };
        let items = vec![
            Item::User { text: "arregla el login".into(), at_ms: 1 },
            Item::Thinking { text: "pienso".into() },
            Item::Note { text: "Voy a probar.".into(), author: None, at_ms: 2 },
            tool(Some("x".repeat(1000))),
            Item::Interrupted,
            Item::Reply { text: "Arreglado.".into(), at_ms: 3 },
        ];
        let v = conversation_json(&items, 0);
        assert_eq!(v["total"], 5, "el razonamiento no sale");
        let list = v["items"].as_array().unwrap();
        assert_eq!(list[0], json!({"tipo": "usuario", "texto": "arregla el login", "at_ms": 1}));
        assert_eq!(list[1], json!({"tipo": "nota", "texto": "Voy a probar.", "at_ms": 2}));
        assert_eq!(list[2]["tipo"], "herramienta");
        let t = list[2]["texto"].as_str().unwrap();
        assert!(t.starts_with("Bash: cargo test\n") && t.chars().count() < 400, "resumida y recortada: {t}");
        assert_eq!(list[3]["tipo"], "nota");
        assert_eq!(list[4], json!({"tipo": "respuesta", "texto": "Arreglado.", "at_ms": 3}));
        let v = conversation_json(&items, 4);
        assert_eq!((v["total"].as_u64(), v["items"].as_array().unwrap().len()), (Some(5), 1));
        assert_eq!(conversation_json(&items, 99)["items"], json!([]));

        // De un fichero: el último comentario pasa a respuesta solo si la sesión ya no corre.
        let dir = std::env::temp_dir().join(format!("arusty-ctl-conv-{}", std::process::id()));
        let proj = dir.join("projects/-tmp-x");
        std::fs::create_dir_all(&proj).unwrap();
        let lines = [
            json!({"type":"user","timestamp":"2026-12-04T10:00:00.000Z","message":{"role":"user","content":"hola"}}),
            json!({"type":"assistant","timestamp":"2026-12-04T10:00:01.000Z","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"Hola."}]}}),
        ];
        std::fs::write(proj.join("prueba-conv-0001.jsonl"), lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        let roots = crate::sessions::Roots { claude: vec![dir.join("projects")], codex: vec![], codex_index: dir.join("nada") };
        let open = read_conversation(&roots, "prueba-conv-0001", 0, false).datos.unwrap();
        assert_eq!((open["total"].as_u64(), open["items"][1]["tipo"].as_str()), (Some(2), Some("nota")));
        let closed = read_conversation(&roots, "prueba-conv-0001", 1, true).datos.unwrap();
        assert_eq!(closed["items"], json!([{"tipo": "respuesta", "texto": "Hola.", "at_ms": 1_796_378_401_000_u64}]));
        assert!(!read_conversation(&roots, "no-existe-0000", 0, true).ok);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_op_rechaza_ordenes_y_textos_largos() {
        for t in ["/clear", "  !rm -rf /", "!ls"] {
            assert_eq!(parse_op(&req("enviar", json!({"sesion": "x", "texto": t}))), Err("la API no manda órdenes / ni !".into()));
            assert!(parse_op(&req("abrir_chat", json!({"carpeta": DIR, "mensaje": t}))).is_err());
        }
        let largo = "a".repeat(MAX_TEXT + 1);
        assert!(parse_op(&req("enviar", json!({"sesion": "x", "texto": largo}))).is_err());
        assert!(parse_op(&req("enviar", json!({"sesion": "x", "texto": "a".repeat(MAX_TEXT)}))).is_ok());
        for m in ["opus; rm", "op us", "ópus", &"a".repeat(65)] {
            assert!(parse_op(&req("abrir_chat", json!({"carpeta": DIR, "modelo": m}))).is_err(), "{m}");
        }
        let Ok(Op::Notify { text, .. }) = parse_op(&req("notificar", json!({"texto": "ñ".repeat(500)}))) else { panic!() };
        assert_eq!(text.chars().count(), NOTIFY_MAX + 1); // 200 y el «…»
    }

    #[test]
    fn resolve_session_por_id_o_prefijo() {
        let ids = ["4f1c2a9e-1111", "4f1c2a9e-2222", "77aa00bb-3333"];
        assert_eq!(resolve_session("77aa00bb-3333", &ids), Ok("77aa00bb-3333".into()));
        assert_eq!(resolve_session("77aa00bb", &ids), Ok("77aa00bb-3333".into()));
        let e = resolve_session("4f1c2a9e", &ids).unwrap_err();
        assert!(e.contains("ambiguo") && e.contains("4f1c2a9e-1111") && e.contains("4f1c2a9e-2222"), "{e}");
        assert!(resolve_session("77aa", &ids).unwrap_err().contains("8 caracteres"));
        assert!(resolve_session("00000000", &ids).unwrap_err().contains("ninguna"));
    }

    #[test]
    fn answer_read_filtra_ordena_y_corta() {
        let mut s = Snapshot::default();
        for i in 0..60 {
            s.sessions.push(info(&format!("{i:08}-x"), if i % 2 == 0 { "Backend" } else { "web" }, i, i == 3));
        }
        s.sessions[59].title = "t".repeat(500);
        s.sessions[59].status = "corriendo:Bash".into();
        s.sessions[59].preview = Some("p".repeat(1000));
        let all = answer_read(&Op::Sessions { project: None, open_only: false }, &s).datos.unwrap();
        let all = all.as_array().unwrap();
        assert_eq!(all.len(), 50);
        assert_eq!(all[0]["id"], "00000059-x"); // la más reciente primero
        assert_eq!(all[0]["titulo"].as_str().unwrap().chars().count(), TITLE_MAX + 1);
        assert_eq!((all[0]["estado"].as_str(), all[0]["detalle"].as_str()), (Some("corriendo"), Some("Bash")));
        let back = answer_read(&Op::Sessions { project: Some("back".into()), open_only: false }, &s).datos.unwrap();
        assert!(back.as_array().unwrap().iter().all(|x| x["proyecto"] == "Backend"));
        let open = answer_read(&Op::Sessions { project: None, open_only: true }, &s).datos.unwrap();
        assert_eq!(open.as_array().unwrap().len(), 1);

        let st = answer_read(&Op::Status { session: "00000059".into() }, &s).datos.unwrap();
        assert_eq!(st["ultimo_texto"].as_str().unwrap().chars().count(), PREVIEW_MAX + 1);
        assert!(!answer_read(&Op::Status { session: "0000005".into() }, &s).ok);

        s.modules = vec![
            ModuleInfo { name: "Salud".into(), read_secs: Some(3), blocks: vec![json!({"tipo": "cifra", "titulo": "Servicio web", "valor": "ok"})], ..Default::default() },
            ModuleInfo { name: "Otro".into(), error: Some("código 1".into()), ..Default::default() },
        ];
        let m = answer_read(&Op::Modules { name: Some("salud".into()) }, &s).datos.unwrap();
        assert_eq!(m, json!([{"nombre": "Salud", "error": null, "leido_hace_s": 3, "bloques": [{"tipo": "cifra", "titulo": "Servicio web", "valor": "ok"}]}]));
    }

    /// Dos extremos de un canal de ida y vuelta que vale en los dos sistemas.
    fn pair() -> (std::net::TcpStream, std::net::TcpStream) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    /// `cambios` espera en su hilo sin retener a las peticiones de detrás, y contesta en cuanto se publica algo.
    #[test]
    fn una_peticion_del_movil_que_espera_no_retiene_a_las_demas() {
        let (puente, arusty) = pair();
        let peer = Peer { pid: 77, chain: vec![77], agent: None, comm: PHONE.into() };
        let board = Arc::new(crate::phone_feed::Board::default());
        board.publish(vec![json!({"id": "a"})], Value::Null);
        serve_phone(arusty.try_clone().unwrap(), arusty, peer, board.clone(), |c: CtlCall| {
            let _ = c.reply.send(Reply::good(json!([])));
        })
        .unwrap();
        puente.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut lines = std::io::BufReader::new(puente.try_clone().unwrap());
        let mut next = || {
            let mut l = String::new();
            lines.read_line(&mut l).unwrap();
            serde_json::from_str::<Value>(&l).unwrap()
        };
        let mut w = &puente;
        writeln!(w, r#"{{"v":1,"id":1,"op":"cambios","args":{{"lista":1,"espera_ms":4000}}}}"#).unwrap();
        writeln!(w, r#"{{"v":1,"id":2,"op":"sesiones"}}"#).unwrap();
        assert_eq!(next(), json!({"id": 2, "ok": true, "datos": []}));
        board.publish(vec![json!({"id": "a", "estado": "permiso"})], Value::Null);
        let r = next();
        assert_eq!((&r["id"], &r["datos"]["sesiones"][0]["estado"]), (&json!(1), &json!("permiso")));
        writeln!(w, r#"{{"v":1,"id":3,"op":"anteriores","args":{{"sesion":"a"}}}}"#).unwrap();
        assert_eq!(next(), json!({"id": 3, "ok": false, "error": "falta `antes`"}));
    }

    /// Por el descriptor del puente las peticiones llegan con autoridad de móvil, en orden y con su respuesta; al
    /// cerrar el puente su extremo, el hilo acaba.
    #[test]
    fn el_descriptor_del_puente_da_autoridad_de_movil() {
        let (arusty, puente) = pair();
        let seen: Arc<Mutex<Vec<(Op, bool, u32)>>> = Arc::default();
        let seen2 = seen.clone();
        let peer = Peer { pid: 77, chain: vec![77], agent: None, comm: PHONE.into() };
        let hilo = serve_phone(arusty.try_clone().unwrap(), arusty, peer, Arc::default(), move |c: CtlCall| {
            seen2.lock().unwrap().push((c.op.clone(), c.phone, c.peer.pid));
            let _ = c.reply.send(Reply::good(json!({ "resultado": "enviado" })));
        })
        .unwrap();
        let mut w = puente.try_clone().unwrap();
        let mut r = std::io::BufReader::new(puente);
        let mut ask = |line: &str| {
            w.write_all(format!("{line}\n").as_bytes()).unwrap();
            let mut out = String::new();
            r.read_line(&mut out).unwrap();
            serde_json::from_str::<Reply>(&out).unwrap()
        };
        assert!(ask(r#"{"v":1,"op":"enviar","args":{"sesion":"4f1c2a9e","texto":"sigue"}}"#).ok);
        assert!(ask(r#"{"v":1,"op":"sesiones","args":{}}"#).ok);
        assert!(!ask("no es json").ok, "una línea mala tiene respuesta y no corta el canal");
        assert!(!ask(r#"{"v":1,"op":"enviar","args":{"sesion":"x","texto":"/clear"}}"#).ok);
        assert!(ask(r#"{"v":1,"op":"login_movil","args":{"ip":"100.64.0.7","agente":"Mozilla/5.0"}}"#).ok);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3, "las peticiones malas no llegan al hilo principal");
        assert_eq!(seen[2].0, Op::PhoneLogin { ip: "100.64.0.7".into(), agent: "Mozilla/5.0".into() });
        assert_eq!(seen[0], (Op::Send { session: "4f1c2a9e".into(), text: "sigue".into() }, true, 77));
        assert!(seen.iter().all(|(_, phone, _)| *phone));
        drop(w);
        drop(r);
        hilo.join().unwrap();
    }

    #[test]
    fn origen_por_sesion_panel_o_proceso() {
        let peer = Peer { pid: 30, chain: vec![30, 20, 10], agent: Some(20), comm: "claude".into() };
        assert_eq!(origin(&peer, Some("Revisión"), Some((10, "fish"))), ("la sesión «Revisión»".into(), 20));
        let shell = Peer { agent: None, comm: "deploy.sh".into(), ..peer.clone() };
        assert_eq!(origin(&shell, None, Some((10, "fish"))), ("la consola del panel «fish»".into(), 10));
        assert_eq!(origin(&shell, None, None), ("el proceso 20 (deploy.sh)".into(), 20));
    }

    #[test]
    fn tope_de_notificaciones_por_origen() {
        let mut r = RateLimit::default();
        let t = Instant::now();
        let min = Duration::from_secs(60);
        for _ in 0..NOTIFY_PER_MIN {
            assert!(r.allow(1, NOTIFY_PER_MIN, min, t));
        }
        assert!(!r.allow(1, NOTIFY_PER_MIN, min, t + Duration::from_secs(30)));
        assert!(r.allow(2, NOTIFY_PER_MIN, min, t)); // otro origen
        assert!(r.allow(1, NOTIFY_PER_MIN, min, t + min));
    }

    #[test]
    fn cli_arma_cada_peticion() {
        let a = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        let mut stdin = || "desde stdin".to_string();
        let (r, j) = cli_request(&a("sesiones --proyecto back --abiertas --json"), &mut stdin).unwrap();
        assert_eq!((r.op.as_str(), r.args, j), ("sesiones", json!({"proyecto": "back", "abiertas": true}), true));
        let (r, _) = cli_request(&a("enviar 4f1c2a9e -"), &mut stdin).unwrap();
        assert_eq!(r.args["texto"], "desde stdin");
        let (r, _) = cli_request(&a("conversacion 4f1c2a9e --desde 3 --json"), &mut stdin).unwrap();
        assert_eq!((r.op.as_str(), r.args), ("conversacion", json!({"sesion": "4f1c2a9e", "desde": 3})));
        let (r, _) = cli_request(&a("conversacion 4f1c2a9e"), &mut stdin).unwrap();
        assert!(parse_op(&r).is_ok());
        assert!(cli_request(&a("conversacion 4f1c2a9e --desde tres"), &mut stdin).is_err());
        let (r, _) = cli_request(&a("abrir-chat --carpeta /tmp --cuenta 2"), &mut stdin).unwrap();
        assert_eq!((r.op.as_str(), &r.args["cuenta"]), ("abrir_chat", &json!(2)));
        assert!(cli_request(&a("abrir-chat --cuenta dos"), &mut stdin).is_err());
        assert!(cli_request(&a("estado"), &mut stdin).is_err());
        assert!(cli_request(&a("borrar x"), &mut stdin).is_err());
        assert!(parse_op(&cli_request(&a("notificar hola --sesion 4f1c2a9e"), &mut stdin).unwrap().0).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn main_sin_socket_sale_con_3() {
        let dir = std::env::temp_dir().join(format!("arusty-ctl-vacio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // `call` con un socket que no existe: lo mismo que hace `main` sin Arusty.
        let r = call(&dir.join("arusty-ctl.sock"), &req("sesiones", json!({})), Duration::from_secs(1));
        assert_eq!(r, Err(CallError::NotRunning));
        // Un fichero de socket sin nadie escuchando (Arusty se cerró mal).
        drop(UnixListener::bind(dir.join("muerto.sock")).unwrap());
        assert_eq!(call(&dir.join("muerto.sock"), &req("sesiones", json!({})), Duration::from_secs(1)), Err(CallError::NotRunning));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn main_sin_tuberia_sale_con_3() {
        // `call` con una tubería que nadie escucha: lo mismo que hace `main` sin Arusty.
        let path = std::env::temp_dir().join(format!("arusty-ctl-vacio-{}.sock", std::process::id()));
        assert_eq!(call(&path, &req("sesiones", json!({})), Duration::from_secs(1)), Err(CallError::NotRunning));
    }

    /// Servidor real sobre la tubería de prueba: el PID que ve `Peer::read` es el del test, la lectura vuelve con los
    /// datos del `Snapshot` y una petición mala no llega al hilo principal.
    #[cfg(windows)]
    #[test]
    fn sesiones_por_la_tuberia() {
        let path = std::env::temp_dir().join(format!("arusty-ctl-prueba-{}.sock", std::process::id()));
        let seen: Arc<Mutex<Vec<Peer>>> = Arc::default();
        let seen2 = seen.clone();
        listen(&path, move |c: CtlCall| {
            seen2.lock().unwrap().push(c.peer.clone());
            let snap = Snapshot { sessions: vec![info("4f1c2a9e-0000", "arusty", 1, true)], modules: vec![] };
            let _ = c.reply.send(answer_read(&c.op, &snap));
        })
        .unwrap();
        assert!(listen(&path, |_: CtlCall| ()).is_err(), "otra Arusty no puede escuchar en la misma tubería");
        let r = call(&path, &req("sesiones", json!({})), Duration::from_secs(5)).unwrap();
        assert!(r.ok, "{r:?}");
        assert_eq!(r.datos.unwrap()[0]["id"], "4f1c2a9e-0000");
        assert_eq!(seen.lock().unwrap()[0].pid, std::process::id());
        let r = call(&path, &req("enviar", json!({"sesion": "4f1c2a9e", "texto": "/clear"})), Duration::from_secs(5)).unwrap();
        assert!(!r.ok && seen.lock().unwrap().len() == 1, "una petición mala no llega al hilo principal");
    }

    /// Servidor real sobre un socket de prueba: `SO_PEERCRED` da nuestro PID y nuestro UID, la lectura vuelve con
    /// los datos del `Snapshot` y una escritura, lo que conteste el hilo principal (aquí, «rechazado»).
    #[cfg(unix)]
    #[test]
    fn socket_de_prueba_con_peercred() {
        let dir = std::env::temp_dir().join(format!("arusty-ctl-prueba-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("arusty-ctl.sock");
        let seen: Arc<Mutex<Vec<Peer>>> = Arc::default();
        let phones: Arc<Mutex<Vec<bool>>> = Arc::default();
        let (seen2, phones2) = (seen.clone(), phones.clone());
        listen(&path, move |c: CtlCall| {
            seen2.lock().unwrap().push(c.peer.clone());
            phones2.lock().unwrap().push(c.phone);
            let snap = Snapshot { sessions: vec![info("4f1c2a9e-0000", "arusty", 1, true)], modules: vec![] };
            let reply = if c.op.is_read() { answer_read(&c.op, &snap) } else { Reply::bad(REJECTED) };
            let _ = c.reply.send(reply);
        })
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

        let (a, b) = UnixStream::pair().unwrap();
        assert_eq!(peer_cred(&a).unwrap(), (std::process::id(), my_uid()));
        drop(b);

        let r = call(&path, &req("estado", json!({"sesion": "4f1c2a9e"})), Duration::from_secs(5)).unwrap();
        assert_eq!(r.datos.unwrap()["id"], "4f1c2a9e-0000");
        let peer = seen.lock().unwrap()[0].clone();
        assert_eq!(peer.pid, std::process::id());
        assert_eq!(peer.chain.first(), Some(&std::process::id()));
        let r = call(&path, &req("enviar", json!({"sesion": "4f1c2a9e", "texto": "hola"})), Duration::from_secs(5)).unwrap();
        assert_eq!(r.error.as_deref(), Some(REJECTED));
        // Un `token` en los argumentos no da nada: la API local siempre espera el clic.
        let r = call(&path, &req("enviar", json!({"sesion": "4f1c2a9e", "texto": "hola", "token": "ab".repeat(32)})), Duration::from_secs(5)).unwrap();
        assert_eq!(r.error.as_deref(), Some(REJECTED));
        let r = call(&path, &req("enviar", json!({"sesion": "4f1c2a9e", "texto": "/clear"})), Duration::from_secs(5)).unwrap();
        assert!(!r.ok && seen.lock().unwrap().len() == 3, "una petición mala no llega al hilo principal");
        // `login_movil` solo existe por el descriptor del puente: por el socket ni llega al hilo principal.
        let r = call(&path, &req("login_movil", json!({"ip": "127.0.0.1", "agente": "curl"})), Duration::from_secs(5)).unwrap();
        assert!(!r.ok && r.error.as_deref() == Some(PHONE_ONLY), "{r:?}");
        let r = call(&path, &req("fin_movil", json!({"motivo": "cerrada"})), Duration::from_secs(5)).unwrap();
        assert!(!r.ok && r.error.as_deref() == Some(PHONE_ONLY), "por el socket nadie pide un token: {r:?}");
        for r in [req("cambios", json!({})), req("anteriores", json!({"sesion": "a", "antes": 1}))] {
            assert_eq!(call(&path, &r, Duration::from_secs(5)).unwrap().error.as_deref(), Some(PHONE_ONLY));
        }
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert_eq!(*phones.lock().unwrap(), [false; 3], "por el socket nada llega con autoridad de móvil");
        let r = call(&path, &Request { v: 9, op: "sesiones".into(), args: json!({}) }, Duration::from_secs(5)).unwrap();
        assert!(r.error.unwrap().contains("versión"));
        let r = call(&path, &req("abrir_chat", json!({"carpeta": "/no/existe/nunca"})), Duration::from_secs(5)).unwrap();
        assert!(r.error.unwrap().contains("no es una carpeta"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
