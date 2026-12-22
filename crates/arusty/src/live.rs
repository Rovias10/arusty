//! Estado en vivo de las sesiones. Los hooks de Claude Code y de Codex ejecutan `arusty hook <agente>`,
//! que traduce su entrada a un `HookEvent`; Arusty lo recibe por un socket y mantiene el estado de cada sesión.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stats::Agent;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// La sesión arranca, se reanuda o empieza de nuevo tras `/clear`.
    Start,
    /// El usuario mandó un mensaje.
    Prompt,
    /// El agente va a usar una herramienta.
    Tool,
    ToolDone,
    /// El agente pide permiso.
    Permission,
    /// Claude lleva un rato esperando al usuario.
    Idle,
    /// Fin del turno.
    Stop,
    /// La sesión terminó.
    End,
    /// Claude va a compactar el contexto. `detail` es `auto` o `manual`.
    Compact,
    /// Un subagente empieza o termina. `detail` es su `agent_type`. No cambia el estado de la sesión.
    Subagent,
    /// El turno acabó por un error de la API (`StopFailure`). `detail` es el tipo de error y, tras `: `, su texto
    /// (`failure_kind`).
    Failure,
    /// `arusty guardia` pidió preguntar antes de una orden de Bash. `detail` es el motivo («Guardia: <nombre>»): el
    /// permiso que le sigue lo enseña en vez de la herramienta. No cambia el estado de la sesión.
    Guard,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookEvent {
    pub agent: Agent,
    pub session: String,
    pub kind: Kind,
    /// Herramienta y objetivo («Edit app.rs») o motivo del permiso.
    pub detail: Option<String>,
    pub cwd: String,
    /// PID del proceso del agente.
    pub pid: Option<u32>,
    /// Milisegundos Unix.
    pub at: u64,
    /// Transcript de la sesión, para detectar la interrupción con Esc.
    #[serde(default)]
    pub transcript: Option<String>,
    /// `agent_id` del subagente que lanza el evento; `None` si lo lanza el agente principal.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Fichero que va a leer o editar la herramienta (`tool_file`) y la línea, si se sabe. Para «Seguir al agente».
    #[serde(default)]
    pub file: Option<(String, Option<u32>)>,
}

/// Una orden de `Bash` más larga que esto (en caracteres) se corta con `…` en el detalle.
const MAX_COMMAND: usize = 60;

/// «Edit app.rs», «Bash cargo test -p arusty»: herramienta y, si se puede, a qué afecta. De una orden de `Bash`
/// se queda la primera línea, cortada a `MAX_COMMAND` caracteres.
fn tool_detail(v: &Value) -> Option<String> {
    let tool = v["tool_name"].as_str()?;
    let input = &v["tool_input"];
    let target = match input["file_path"].as_str().and_then(|p| Path::new(p).file_name()?.to_str()) {
        Some(file) => Some(file.to_string()),
        None => input["command"].as_str().and_then(|c| c.lines().next()).map(str::trim).filter(|c| !c.is_empty()).map(|c| match c.char_indices().nth(MAX_COMMAND) {
            Some((i, _)) => format!("{}…", &c[..i]),
            None => c.to_string(),
        }),
    };
    Some(match target {
        Some(t) => format!("{tool} {t}"),
        None => tool.to_string(),
    })
}

/// Traduce el JSON que el agente pasa a un hook. `None` si no es un evento que interese o si está roto.
pub fn parse_hook(agent: Agent, stdin: &str, pid: Option<u32>, now_ms: u64) -> Option<HookEvent> {
    let v: Value = serde_json::from_str(stdin).ok()?;
    // Un hook falso puede traer cualquier `session_id`; el id acaba en `claude --resume` o `codex resume`.
    let session = v["session_id"].as_str().filter(|s| crate::sessions::valid_session_id(s))?.to_string();
    let (kind, detail) = match v["hook_event_name"].as_str()? {
        "SessionStart" => (Kind::Start, (v["source"] == "compact").then(|| "compact".to_string())),
        "UserPromptSubmit" => (Kind::Prompt, None),
        "PreToolUse" => (Kind::Tool, tool_detail(&v)),
        // Una herramienta que falla lanza `PostToolUseFailure` en vez de `PostToolUse`: también la cierra.
        "PostToolUse" | "PostToolUseFailure" => (Kind::ToolDone, v["tool_name"].as_str().map(String::from)),
        "PermissionRequest" => (Kind::Permission, v["tool_name"].as_str().map(String::from)),
        "Notification" => match v["notification_type"].as_str()? {
            "permission_prompt" => (Kind::Permission, v["message"].as_str().map(String::from)),
            "idle_prompt" => (Kind::Idle, None),
            _ => return None,
        },
        "Stop" => (Kind::Stop, None),
        "StopFailure" => (Kind::Failure, Some(failure_detail(&v))),
        "SessionEnd" => (Kind::End, None),
        "PreCompact" => (Kind::Compact, v["trigger"].as_str().map(String::from)),
        "SubagentStart" | "SubagentStop" => (Kind::Subagent, v["agent_type"].as_str().map(String::from)),
        _ => return None,
    };
    let cwd = v["cwd"].as_str().unwrap_or("").to_string();
    let transcript = v["transcript_path"].as_str().map(String::from);
    let agent_id = v["agent_id"].as_str().filter(|id| !id.is_empty()).map(String::from);
    let file = tool_file(&v);
    Some(HookEvent { agent, session, kind, detail, cwd, pid, at: now_ms, transcript, agent_id, file })
}

/// En un `PreToolUse` de `Read`, `Edit`, `MultiEdit` o `Write`: el fichero (`file_path`) y, en `Read`, la línea desde
/// la que lee (`offset`, que empieza en 1).
fn tool_file(v: &Value) -> Option<(String, Option<u32>)> {
    if v["hook_event_name"] != "PreToolUse" || !matches!(v["tool_name"].as_str()?, "Read" | "Edit" | "MultiEdit" | "Write") {
        return None;
    }
    let input = &v["tool_input"];
    let line = input["offset"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0);
    Some((input["file_path"].as_str().filter(|p| !p.is_empty())?.to_string(), line))
}

/// Detalle de un `StopFailure`: `error` («rate_limit», «authentication_failed»…) y, si llega, `: ` y el texto del
/// error (`error_details` o, si no, `last_assistant_message`).
fn failure_detail(v: &Value) -> String {
    let kind = v["error"].as_str().filter(|e| !e.is_empty()).unwrap_or("unknown");
    match v["error_details"].as_str().or(v["last_assistant_message"].as_str()).filter(|d| !d.is_empty()) {
        Some(d) => format!("{kind}: {d}"),
        None => kind.to_string(),
    }
}

/// Tipo de error de un detalle de `Kind::Failure`: «rate_limit: 429 Too Many Requests» → «rate_limit».
pub fn failure_kind(detail: &str) -> &str {
    detail.split_once(": ").map_or(detail, |(kind, _)| kind)
}

/// Línea de `login.log`: hora local, cuenta (número de `cswap` y nombre, o «global»), sesión, carpeta y el detalle
/// del error, separados por tabuladores.
pub fn login_line(at: &str, account: Option<(u32, &str)>, session: &str, cwd: &str, detail: &str) -> String {
    let account = account.map_or_else(|| "cuenta global".to_string(), |(n, name)| format!("cuenta {n} ({name})"));
    format!("{at}\t{account}\t{session}\t{cwd}\t{detail}\n")
}

/// Los eventos de subagentes no se guardan como último estado de la sesión: el estado es del agente principal.
pub fn persists(e: &HookEvent) -> bool {
    e.agent_id.is_none() && !matches!(e.kind, Kind::Subagent | Kind::Guard)
}

/// Si la línea de órdenes de un proceso (`plataforma::command_line`) es la de un agente. En Windows el primer
/// elemento ya llega sin `.exe` y el segundo es la línea entera.
fn is_agent(args: &[String]) -> bool {
    let base = |a: &str| Path::new(a).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    match base(args.first().map(String::as_str).unwrap_or("")).as_str() {
        "claude" | "claude.exe" | "codex" | "codex-acp" => true,
        "node" => args.iter().skip(1).any(|a| a.contains("codex") || a.contains("claude")),
        _ => false,
    }
}

/// Primer antepasado de `start` (incluido) que es el proceso de un agente. Los hooks corren dentro de una
/// shell, así que el padre directo no sirve.
pub fn agent_pid(start: u32) -> Option<u32> {
    agent_pid_by(start, crate::plataforma::parent, |p| is_agent(&crate::plataforma::command_line(p)))
}

/// `agent_pid` con el padre y la prueba de agente dados (los tests usan una tabla falsa). Como mucho 16 saltos.
fn agent_pid_by(start: u32, parent: impl Fn(u32) -> Option<u32>, is_agent: impl Fn(u32) -> bool) -> Option<u32> {
    let mut pid = start;
    for _ in 0..16 {
        if is_agent(pid) {
            return Some(pid);
        }
        pid = parent(pid).filter(|p| *p > 1)?;
    }
    None
}

/// Carpeta con el último estado de cada sesión: `$XDG_RUNTIME_DIR/arusty/estado`.
pub fn state_dir() -> PathBuf {
    runtime_dir().join("arusty/estado")
}

/// Socket por el que Arusty recibe los eventos.
pub fn socket_path() -> PathBuf {
    runtime_dir().join("arusty.sock")
}

/// Socket de la API local (`ctl.rs`): `arusty ctl` y `arusty mcp` hablan por él con la Arusty abierta.
pub fn ctl_socket_path() -> PathBuf {
    runtime_dir().join("arusty-ctl.sock")
}

/// `pid` y sus antepasados, él primero (como mucho 32, sin el 1).
pub fn ancestors(pid: u32) -> Vec<u32> {
    ancestors_by(pid, crate::plataforma::parent)
}

fn ancestors_by(pid: u32, parent: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    let mut chain = vec![pid];
    while chain.len() < 32
        && let Some(p) = chain.last().and_then(|p| parent(*p)).filter(|p| *p > 1)
    {
        chain.push(p);
    }
    chain
}

/// `$XDG_RUNTIME_DIR` (privado del usuario). Sin esa variable, `~/.cache`: nunca un `/tmp` compartido,
/// donde otro usuario podría dejar un enlace o un socket con el mismo nombre.
fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".cache"))
}

/// Deja solo letras, números, `_` y `-`: un nombre que venga del agente no puede salir de su carpeta.
pub fn sanitize(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect()
}

/// Guarda `e` como último estado de su sesión, con escritura atómica.
pub fn store_event(dir: &Path, e: &HookEvent) -> io::Result<()> {
    let name = sanitize(&e.session);
    if name.is_empty() {
        return Ok(());
    }
    write_atomic(dir, &format!("{name}.json"), &serde_json::to_vec(e).unwrap_or_default()).map(drop)
}

/// Crea `dir` (0700) y escribe `name` dentro con 0600: primero un fichero temporal y luego `rename`.
fn write_atomic(dir: &Path, name: &str, data: &[u8]) -> io::Result<PathBuf> {
    crate::plataforma::private_dir(std::fs::DirBuilder::new().recursive(true)).create(dir)?;
    let tmp = dir.join(format!(".{name}.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = crate::plataforma::private(std::fs::OpenOptions::new().write(true).create_new(true)).open(&tmp)?;
    f.write_all(data)?;
    drop(f);
    let dest = dir.join(name);
    std::fs::rename(tmp, &dest)?;
    Ok(dest)
}

/// Carpeta con las copias de los ficheros previas a cada edición: `$XDG_CACHE_HOME/arusty/antes`.
/// `None` si ni `XDG_CACHE_HOME` ni `HOME` son rutas absolutas: con una relativa, el hook copiaría
/// dentro del proyecto del agente.
pub fn before_dir() -> Option<PathBuf> {
    cache_dir(std::env::var_os("XDG_CACHE_HOME"), std::env::home_dir().map(std::path::PathBuf::into_os_string)).map(|c| c.join("arusty/antes"))
}

/// `$XDG_CACHE_HOME` o, si no es absoluta, `$HOME/.cache`.
pub(crate) fn cache_dir(xdg: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let abs = |v: Option<std::ffi::OsString>| v.map(PathBuf::from).filter(|p| p.is_absolute());
    abs(xdg).or_else(|| abs(home).map(|h| h.join(".cache")))
}

/// FNV-1a de 64 bits de `path`, en 16 dígitos hexadecimales. Es estable entre versiones de Rust,
/// a diferencia de `DefaultHasher`.
pub fn path_key(path: &str) -> String {
    let h = path.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{h:016x}")
}

/// Un fichero más grande que esto no se copia.
const MAX_BEFORE: u64 = 5 << 20;

/// En un `PreToolUse` de `Edit`, `MultiEdit` o `Write`, copia el fichero a `<dir>/<sesión>/<tool_use_id>`
/// (o `<path_key>-<now_ms>` si el agente no manda `tool_use_id`). `None` si no toca copiar: otra
/// herramienta, un fichero que no existe todavía o uno de más de 5 MB.
pub fn save_before(dir: &Path, input: &Value, now_ms: u64) -> io::Result<Option<PathBuf>> {
    if input["hook_event_name"] != "PreToolUse" || !matches!(input["tool_name"].as_str(), Some("Edit" | "MultiEdit" | "Write")) {
        return Ok(None);
    }
    let Some(file) = input["tool_input"]["file_path"].as_str() else { return Ok(None) };
    let session = sanitize(input["session_id"].as_str().unwrap_or(""));
    if session.is_empty() {
        return Ok(None);
    }
    // El hook corre antes de que el usuario apruebe la edición: una ruta de red no se mira en disco.
    if !crate::plataforma::may_check_on_disk(Path::new(file)) {
        return Ok(None);
    }
    match std::fs::metadata(file) {
        Ok(m) if m.is_file() && m.len() <= MAX_BEFORE => {}
        _ => return Ok(None),
    }
    let name = match sanitize(input["tool_use_id"].as_str().unwrap_or("")) {
        id if id.is_empty() => format!("{}-{now_ms}", path_key(file)),
        id => id,
    };
    // El fichero puede crecer entre `metadata` y la lectura: se lee como mucho un byte más del límite.
    let mut data = Vec::new();
    if std::fs::File::open(file).and_then(|f| f.take(MAX_BEFORE + 1).read_to_end(&mut data)).is_err() || data.len() as u64 > MAX_BEFORE {
        return Ok(None);
    }
    write_atomic(&dir.join(session), &name, &data).map(Some)
}

/// Borra las carpetas de sesión de `dir` cuya última modificación es de hace más de `max_age`.
pub fn prune_before(dir: &Path, max_age: Duration, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > max_age));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// `e` como una línea JSON, lo que viaja por el canal.
fn event_line(e: &HookEvent) -> Vec<u8> {
    let mut line = serde_json::to_vec(e).unwrap_or_default();
    line.push(b'\n');
    line
}

/// Lee de `r` una línea JSON por evento hasta que se cierra y llama a `f` con cada una; las que no son un
/// `HookEvent` se saltan. La usan los dos canales: el socket de Unix y la tubería de Windows.
pub fn read_events(r: impl Read, mut f: impl FnMut(HookEvent)) {
    use std::io::BufRead;
    for line in io::BufReader::new(r).lines().map_while(Result::ok) {
        if let Ok(e) = serde_json::from_str::<HookEvent>(&line) {
            f(e);
        }
    }
}

/// Envía `e` a Arusty como una línea JSON. Si nadie escucha o tarda más de 50 ms, lo deja estar.
#[cfg(unix)]
pub fn send_event(socket: &Path, e: &HookEvent) {
    let Ok(mut s) = std::os::unix::net::UnixStream::connect(socket) else { return };
    let _ = s.set_write_timeout(Some(Duration::from_millis(50)));
    let _ = s.write_all(&event_line(e));
}

/// Named pipe de Windows que hace de `socket`: la ruta entra en el nombre, para que dos instancias de prueba con
/// otro `XDG_RUNTIME_DIR` no choquen.
#[cfg(any(windows, test))]
pub fn pipe_name(socket: &Path) -> String {
    format!(r"\\.\pipe\arusty-{}", path_key(&socket.to_string_lossy()))
}

/// Envía `e` a Arusty por su tubería. Si nadie escucha, lo deja estar (espera como mucho 50 ms si está ocupada).
#[cfg(windows)]
pub fn send_event(socket: &Path, e: &HookEvent) {
    let _ = crate::plataforma::pipe::send(&pipe_name(socket), &event_line(e));
}

/// Escucha la tubería de `socket` en un hilo y llama a `f` con cada evento. Falla si otra Arusty ya la tiene.
#[cfg(windows)]
pub fn listen(socket: &Path, f: impl Fn(HookEvent) + Send + Sync + 'static) -> io::Result<()> {
    crate::plataforma::pipe::serve(&pipe_name(socket), move |conn| read_events(conn, &f))
}

/// `arusty hook <claude|codex>`: lo ejecutan los hooks del agente. Siempre sale con 0 y sin escribir nada en
/// la salida estándar, aunque algo falle: un hook de Arusty nunca puede cambiar lo que hace el agente.
pub fn run_hook(agent: Agent) -> ! {
    // La copia que escribe un relevo no es una sesión del usuario: sin estado ni notificaciones.
    if std::env::var_os(crate::relay::COPY_VAR).is_some() {
        std::process::exit(0);
    }
    let _ = std::panic::catch_unwind(|| {
        let mut input = String::new();
        let _ = io::stdin().take(1 << 20).read_to_string(&mut input);
        let now = now_ms();
        let pid = agent_pid(std::process::id());
        if let Ok(v) = serde_json::from_str::<Value>(&input)
            && let Some(dir) = before_dir()
        {
            let _ = save_before(&dir, &v, now);
        }
        if let Some(e) = parse_hook(agent, &input, pid, now) {
            if persists(&e) {
                let _ = store_event(&state_dir(), &e);
            }
            send_event(&socket_path(), &e);
        }
    });
    std::process::exit(0)
}

#[derive(Clone, Debug, PartialEq)]
pub enum WaitReason {
    /// Pide permiso; lleva la herramienta o el mensaje del agente.
    Permission(String),
    /// Terminó su turno, o acaba de arrancar, y espera un mensaje.
    YourTurn,
    /// El turno acabó por un error de la API: límite de uso, `/login`… Lleva el detalle de `Kind::Failure`.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Running { action: Option<String> },
    Waiting(WaitReason),
    Closed,
    /// Sin ningún evento y con actividad reciente: no se sabe y no se inventa.
    NoData,
}

/// Punto de una pestaña: resume el estado de todos sus paneles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabDot {
    Waiting,
    Running(Agent),
}

/// Estado de una pestaña a partir de sus paneles con sesión (el del foco primero).
/// Si alguno espera, `Waiting`; si no, `Running` con el agente del primero que corre; si no, nada.
pub fn tab_dot(panes: &[(Agent, Status)]) -> Option<TabDot> {
    if panes.iter().any(|(_, s)| matches!(s, Status::Waiting(_))) {
        return Some(TabDot::Waiting);
    }
    panes.iter().find(|(_, s)| matches!(s, Status::Running { .. })).map(|(a, _)| TabDot::Running(*a))
}

/// Texto corto del estado para el registro de `ARUSTY_DEBUG_LIVE` y para las pruebas.
pub fn label(s: &Status) -> String {
    match s {
        Status::Running { action: None } => "corriendo".into(),
        Status::Running { action: Some(a) } => format!("corriendo:{a}"),
        Status::Waiting(WaitReason::Permission(d)) => format!("permiso:{d}"),
        Status::Waiting(WaitReason::YourTurn) => "tu-turno".into(),
        Status::Waiting(WaitReason::Failed(d)) => format!("fallo:{}", failure_kind(d)),
        Status::Closed => "cerrada".into(),
        Status::NoData => "sin-datos".into(),
    }
}

/// Línea de registro de un cambio de estado: `live: <sesión> <antes> -> <después> (<causa>)`.
pub fn debug_line(session: &str, before: &Status, after: &Status, cause: &str) -> String {
    format!("live: {session} {} -> {} ({cause})", label(before), label(after))
}

/// Tecla enviada al panel de una sesión que puede cambiar su estado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveKey {
    /// `Esc`: interrumpe al agente o rechaza el permiso.
    Interrupt,
    /// Texto o `Enter`: contesta una pregunta de permiso.
    Answer,
}

/// Estado de una sesión, el PID de su agente y los ms Unix del evento que fijó el estado.
struct Entry {
    status: Status,
    pid: Option<u32>,
    since: u64,
    /// Con un permiso pendiente, el subagente que lo pidió (`None`: el agente principal).
    asker: Option<String>,
    /// El agente principal paró (fin de turno, Esc o sesión recién empezada). Un subagente ya solo puede
    /// pedir permiso, y al resolverse ese permiso la sesión vuelve a «tu turno».
    stopped: bool,
    /// Agente de la sesión, del último `HookEvent` aplicado. Colorea el punto de la pestaña.
    agent: Agent,
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// «Tu turno» solo cuenta para `waiting_order` durante estas horas (ms).
const YOUR_TURN_WINDOW: u64 = 2 * 3600 * 1000;

/// El que sigue a `current` en `order`, dando la vuelta. Si `current` no está o es `None`, el primero.
pub fn next_in<'a>(order: &'a [String], current: Option<&str>) -> Option<&'a String> {
    let i = current.and_then(|c| order.iter().position(|s| s == c)).map_or(0, |i| (i + 1) % order.len().max(1));
    order.get(i)
}

/// Sesión desde la que se cuenta el siguiente `Ctrl+Shift+Espacio`. Si la pulsación anterior pidió una
/// sesión sin panel (`last`: panel con foco y sesión pedida) y el foco no ha cambiado, cuenta desde la pedida:
/// así la tecla no reabre la misma confirmación. Si no, la del panel con foco.
pub fn waiting_current<'a>(pane: Option<crate::layout::PaneId>, session: Option<&'a str>, last: Option<&'a (Option<crate::layout::PaneId>, String)>) -> Option<&'a str> {
    match last {
        Some((p, asked)) if *p == pane => Some(asked),
        _ => session,
    }
}

/// Una sesión sin eventos y sin actividad desde hace más de esto se da por cerrada.
const STALE: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub struct LiveStates {
    sessions: HashMap<String, Entry>,
    transcripts: HashMap<String, String>,
    /// Sube cuando cambia el estado de alguna sesión: la barra lateral solo recalcula entonces.
    version: u64,
    /// Sesión actual de cada proceso de agente. `/clear` cambia la sesión sin cambiar el proceso.
    by_pid: HashMap<u32, String>,
    /// Con `ARUSTY_DEBUG_LIVE`, cada cambio de estado se escribe en stderr.
    pub debug: bool,
    /// Sesiones que están compactando por orden del usuario (`/compact`): al acabar esperan su turno.
    manual_compact: HashSet<String>,
    /// Herramientas lanzadas (`PreToolUse`) que aún no han acabado, por sesión.
    tools: HashMap<String, Tools>,
    /// Una herramienta está colgada si su sesión corre y lleva esto sin ningún evento (ms). 0 no avisa nunca.
    pub stuck_after: u64,
    /// Sesiones «sin ver»: acabaron su turno, pidieron permiso o fallaron sin que su panel estuviera a la vista.
    /// Se quitan cuando su panel recibe el foco o la sesión se cierra.
    unseen: HashSet<String>,
    /// Motivo de la guardia por sesión, con el agente que lanzó la orden (`None`: el principal). Lo usa el siguiente
    /// permiso de ese agente; lo borran el fin de la herramienta, un mensaje, el fin del turno o de la sesión.
    guards: HashMap<String, (Option<String>, String)>,
}

/// Herramientas en marcha de una sesión y la hora de su último evento (ms Unix), de cualquier agente.
#[derive(Default)]
struct Tools {
    last: u64,
    pending: Vec<Pending>,
}

/// Una herramienta en marcha: quién la lanzó (`None`: el agente principal), su detalle («Bash npm run dev»), desde
/// cuándo y si ya se avisó de que está colgada.
struct Pending {
    agent: Option<String>,
    detail: String,
    at: u64,
    notified: bool,
}

/// «Bash lleva 12 min: npm run dev». `detail` es el de `tool_detail`; `elapsed`, los ms desde su `PreToolUse`.
pub fn stuck_text(detail: &str, elapsed: u64) -> String {
    let min = elapsed / 60_000;
    match detail.split_once(' ') {
        Some((tool, target)) => format!("{tool} lleva {min} min: {target}"),
        None => format!("{detail} lleva {min} min"),
    }
}

impl LiveStates {
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Único punto donde cambia el estado de una sesión. Si el estado cambia, sube `version` y, con `debug`,
    /// registra el cambio. `by`: subagente que causa el cambio (`None`: el agente principal u Arusty).
    fn set(&mut self, session: &str, status: Status, pid: Option<u32>, since: u64, cause: &str, by: Option<&str>) {
        if status == Status::Closed {
            self.manual_compact.remove(session);
            self.unseen.remove(session);
        }
        let old = self.sessions.get(session);
        let before = old.map_or(Status::NoData, |e| e.status.clone());
        // Un permiso de un subagente no dice nada del principal: se conserva la marca que hubiera.
        let stopped = match &status {
            Status::Running { .. } => false,
            Status::Waiting(WaitReason::Permission(_)) => by.is_some() && old.is_some_and(|e| e.stopped),
            _ => true,
        };
        let asker = matches!(status, Status::Waiting(WaitReason::Permission(_))).then(|| by.map(String::from)).flatten();
        // `apply` lo corrige tras llamar aquí; los demás cambios (tecla, PID, transcript) conservan el que había.
        let agent = old.map_or(Agent::Claude, |e| e.agent);
        if before != status {
            self.version += 1;
            if self.debug {
                eprintln!("{}", debug_line(session, &before, &status, cause));
            }
        }
        // Esperando de forma continuada: `since` es desde cuándo espera, no la hora del último evento repetido.
        let since = match old {
            Some(e) if e.status == status && matches!(status, Status::Waiting(_)) => e.since,
            _ => since,
        };
        // Al volver a correr (un permiso concedido) el reloj de las herramientas cuenta desde ahora; un permiso las
        // deja en marcha; parada o cerrada, la sesión ya no tiene ninguna.
        match &status {
            Status::Running { .. } => {
                if let Some(t) = self.tools.get_mut(session) {
                    t.last = t.last.max(since);
                }
            }
            Status::Waiting(WaitReason::Permission(_)) => {}
            _ => {
                self.tools.remove(session);
            }
        }
        self.sessions.insert(session.to_string(), Entry { status, pid, since, asker, stopped, agent });
    }

    pub fn apply(&mut self, e: &HookEvent) {
        if let Some(pid) = e.pid
            && let Some(old) = self.by_pid.insert(pid, e.session.clone()).filter(|old| *old != e.session)
            && let Some(old_pid) = self.sessions.get(&old).map(|entry| entry.pid)
        {
            self.set(&old, Status::Closed, old_pid, e.at, "pid", None);
        }
        self.track_tool(e);
        match e.kind {
            Kind::Subagent => return,
            Kind::Guard => {
                if let Some(reason) = &e.detail {
                    self.guards.insert(e.session.clone(), (e.agent_id.clone(), reason.clone()));
                }
                return;
            }
            Kind::ToolDone if self.guards.get(&e.session).is_some_and(|(a, _)| *a == e.agent_id) => {
                self.guards.remove(&e.session);
            }
            Kind::Prompt | Kind::Stop | Kind::End | Kind::Start => {
                self.guards.remove(&e.session);
            }
            _ => {}
        }
        let cur = self.sessions.get(&e.session);
        let stopped = cur.is_none_or(|c| c.stopped);
        // Con un permiso pendiente, una herramienta solo lo resuelve si es del agente que lo pidió: la de otro
        // subagente, o la del principal si lo pidió un subagente (y al revés), deja el diálogo abierto.
        let pending = cur.and_then(|c| matches!(c.status, Status::Waiting(WaitReason::Permission(_))).then_some(&c.asker));
        let resolves = matches!(e.kind, Kind::Tool | Kind::ToolDone) && pending.is_some();
        if resolves && pending != Some(&e.agent_id) {
            return;
        }
        // Con el agente principal parado, un subagente solo pide permiso o resuelve el suyo: sus herramientas
        // no reactivan la sesión.
        if e.agent_id.is_some() && stopped && e.kind != Kind::Permission && !resolves {
            return;
        }
        // La marca de `/compact` vale hasta el `SessionStart(compact)` que le sigue. Un mensaje nuevo la borra:
        // si el usuario canceló el `/compact`, ese `SessionStart` no llega nunca. Cerrar la sesión la borra en `set`.
        let manual_done = match e.kind {
            Kind::Start if e.detail.as_deref() == Some("compact") => self.manual_compact.remove(&e.session),
            Kind::Prompt => self.manual_compact.remove(&e.session),
            _ => false,
        };
        let status = match e.kind {
            // El permiso de un subagente con el principal parado se resolvió: la sesión vuelve a esperar al usuario.
            Kind::Tool | Kind::ToolDone if e.agent_id.is_some() && stopped => Status::Waiting(WaitReason::YourTurn),
            Kind::Prompt | Kind::ToolDone => Status::Running { action: None },
            Kind::Tool => Status::Running { action: e.detail.clone() },
            Kind::Permission => {
                let guard = self.guards.get(&e.session).filter(|(a, _)| *a == e.agent_id).map(|(_, r)| r.clone());
                Status::Waiting(WaitReason::Permission(guard.or_else(|| e.detail.clone()).unwrap_or_default()))
            }
            Kind::Failure => Status::Waiting(WaitReason::Failed(e.detail.clone().unwrap_or_default())),
            Kind::Compact => {
                // Cada `PreCompact` fija la marca de su compactación: una automática borra la de una manual cancelada.
                if e.detail.as_deref() == Some("manual") {
                    self.manual_compact.insert(e.session.clone());
                } else {
                    self.manual_compact.remove(&e.session);
                }
                Status::Running { action: Some("compactando".into()) }
            }
            Kind::Start if e.detail.as_deref() == Some("compact") && !manual_done => Status::Running { action: None },
            Kind::Start | Kind::Idle | Kind::Stop => Status::Waiting(WaitReason::YourTurn),
            Kind::End => Status::Closed,
            Kind::Subagent | Kind::Guard => return, // inalcanzable: ya salieron arriba; el `match` pide el brazo
        };
        // Un subagente que sigue trabajando no mueve `since`: `watched` lo compara con la fecha del transcript
        // para detectar un Esc, y un Esc fuera de Arusty no se vería mientras el subagente emita eventos.
        let since = match self.sessions.get(&e.session) {
            Some(Entry { status: Status::Running { .. }, since, .. }) if e.agent_id.is_some() && matches!(status, Status::Running { .. }) => *since,
            _ => e.at,
        };
        self.set(&e.session, status, e.pid, since, &format!("{:?}", e.kind), e.agent_id.as_deref());
        if let Some(entry) = self.sessions.get_mut(&e.session) {
            entry.agent = e.agent;
        }
        // Solo los transcripts de Claude: `interrupted` no reconoce el formato de los rollouts de Codex.
        if e.agent_id.is_none()
            && e.agent == Agent::Claude
            && let Some(t) = &e.transcript
        {
            self.transcripts.insert(e.session.clone(), t.clone());
        }
    }

    /// Apunta las herramientas que empiezan y acaban y la hora del último evento de la sesión, de cualquier agente.
    /// Un `PostToolUse` cierra la más antigua del mismo agente con esa herramienta (o, si no hay, la más antigua del
    /// agente). Un mensaje del usuario las cierra todas: el turno anterior ya acabó.
    fn track_tool(&mut self, e: &HookEvent) {
        let t = self.tools.entry(e.session.clone()).or_default();
        t.last = t.last.max(e.at);
        match e.kind {
            Kind::Tool => t.pending.push(Pending { agent: e.agent_id.clone(), detail: e.detail.clone().unwrap_or_default(), at: e.at, notified: false }),
            Kind::ToolDone => {
                let tool = e.detail.as_deref().unwrap_or_default();
                let same = |p: &Pending| p.agent == e.agent_id;
                let i = t.pending.iter().position(|p| same(p) && p.detail.split(' ').next() == Some(tool)).or_else(|| t.pending.iter().position(same));
                if let Some(i) = i {
                    t.pending.remove(i);
                }
            }
            Kind::Prompt if e.agent_id.is_none() => t.pending.clear(),
            _ => {}
        }
    }

    /// La herramienta colgada de `session`: la sesión corre, tiene alguna herramienta en marcha y no llega ningún evento
    /// desde hace `stuck_after` o más. Da el texto de la más antigua («Bash lleva 12 min: npm run dev»).
    pub fn stuck(&self, session: &str, now_ms: u64) -> Option<String> {
        let t = self.tools.get(session)?;
        let p = t.pending.first()?;
        let running = matches!(self.sessions.get(session), Some(Entry { status: Status::Running { .. }, .. }));
        (self.stuck_after > 0 && running && now_ms.saturating_sub(t.last) >= self.stuck_after).then(|| stuck_text(&p.detail, now_ms.saturating_sub(p.at)))
    }

    /// Herramientas que acaban de quedar colgadas (`stuck`): `(sesión, texto)`, una sola vez por herramienta. Si hay
    /// alguna, sube `version` para que la barra lateral la enseñe ya.
    pub fn check_stuck(&mut self, now_ms: u64) -> Vec<(String, String)> {
        let found: Vec<String> = self.tools.keys().filter(|s| self.stuck(s, now_ms).is_some()).cloned().collect();
        let mut out = vec![];
        for s in found {
            let text = self.stuck(&s, now_ms);
            if let (Some(p), Some(text)) = (self.tools.get_mut(&s).and_then(|t| t.pending.first_mut()), text)
                && !p.notified
            {
                p.notified = true;
                if self.debug {
                    eprintln!("live: {s} colgada ({text})");
                }
                out.push((s, text));
            }
        }
        if !out.is_empty() {
            self.version += 1;
        }
        out
    }

    /// Marca `session` como «sin ver». Sube `version` si no lo estaba.
    pub fn mark_unseen(&mut self, session: &str) {
        if self.unseen.insert(session.to_string()) {
            self.version += 1;
            if self.debug {
                eprintln!("live: {session} sin-ver");
            }
        }
    }

    /// El panel de `session` recibió el foco: deja de estar «sin ver». Devuelve `true` si lo estaba.
    pub fn seen(&mut self, session: &str) -> bool {
        let was = self.unseen.remove(session);
        if was {
            self.version += 1;
            if self.debug {
                eprintln!("live: {session} vista");
            }
        }
        was
    }

    pub fn is_unseen(&self, session: &str) -> bool {
        self.unseen.contains(session)
    }

    /// Agente de `session` según sus hooks. `None` si no ha llegado ninguno.
    pub fn agent(&self, session: &str) -> Option<Agent> {
        self.sessions.get(session).map(|e| e.agent)
    }

    /// Milisegundos Unix del último cambio de estado de `session`.
    pub fn since(&self, session: &str) -> Option<u64> {
        self.sessions.get(session).map(|e| e.since)
    }

    /// Sesiones que esperan al usuario: primero las que piden permiso, después las «sin ver» y por último las demás
    /// de hace `YOUR_TURN_WINDOW` o menos. En cada grupo, de la más antigua a la más reciente; el empate lo decide el id.
    pub fn waiting_order(&self, now_ms: u64) -> Vec<String> {
        let mut found: Vec<(u8, u64, &String)> = self
            .sessions
            .iter()
            .filter_map(|(id, e)| match &e.status {
                Status::Waiting(WaitReason::Permission(_)) => Some((0, e.since, id)),
                Status::Waiting(_) if self.unseen.contains(id) => Some((1, e.since, id)),
                Status::Waiting(_) if now_ms.saturating_sub(e.since) <= YOUR_TURN_WINDOW => Some((2, e.since, id)),
                _ => None,
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, _, id)| id.clone()).collect()
    }

    pub fn status(&self, session: &str, last_activity: SystemTime, now: SystemTime) -> Status {
        match self.sessions.get(session) {
            Some(entry) => entry.status.clone(),
            None if now.duration_since(last_activity).unwrap_or_default() > STALE => Status::Closed,
            None => Status::NoData,
        }
    }

    /// Cierra las sesiones cuyo proceso ya no existe. Devuelve `true` si cerró alguna.
    pub fn check_pids(&mut self, alive: impl Fn(u32) -> bool) -> bool {
        let dead: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, e)| e.status != Status::Closed && e.pid.is_some_and(|p| !alive(p)))
            .map(|(k, _)| k.clone())
            .collect();
        for session in &dead {
            let pid = self.sessions[session].pid;
            self.set(session, Status::Closed, pid, now_ms(), "pid", None);
        }
        !dead.is_empty()
    }

    /// Lee el último estado que dejaron los hooks mientras Arusty estaba cerrado.
    pub fn load_dir(&mut self, dir: &Path) {
        let mut events: Vec<HookEvent> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|f| serde_json::from_slice(&std::fs::read(f.path()).ok()?).ok())
            .collect();
        events.sort_by_key(|e| e.at);
        for e in &events {
            self.apply(e);
        }
    }

    /// Una tecla enviada al panel de `session`: `Esc` pasa a «tu turno» y una respuesta a un permiso, a «corriendo»
    /// (a «tu turno» si el agente principal ya había parado). Resuelve el permiso de cualquier agente.
    /// Devuelve `true` si cambió el estado.
    pub fn on_key(&mut self, session: &str, key: LiveKey, now_ms: u64) -> bool {
        let Some(Entry { status, pid, stopped, .. }) = self.sessions.get(session) else { return false };
        let pid = *pid;
        let next = match (key, status) {
            (LiveKey::Interrupt, Status::Running { .. } | Status::Waiting(WaitReason::Permission(_))) => Status::Waiting(WaitReason::YourTurn),
            (LiveKey::Answer, Status::Waiting(WaitReason::Permission(_))) if *stopped => Status::Waiting(WaitReason::YourTurn),
            (LiveKey::Answer, Status::Waiting(WaitReason::Permission(d))) => Status::Running { action: Some(permission_label(d).to_string()) },
            _ => return false,
        };
        self.set(session, next, pid, now_ms, "tecla", None);
        true
    }

    /// Sesiones en `Running` o `Waiting(Permission)` con transcript conocido: `(sesión, transcript, since)`.
    pub fn watched(&self) -> Vec<(String, PathBuf, u64)> {
        self.sessions
            .iter()
            .filter(|(_, e)| matches!(e.status, Status::Running { .. } | Status::Waiting(WaitReason::Permission(_))))
            .filter_map(|(k, e)| Some((k.clone(), PathBuf::from(self.transcripts.get(k)?), e.since)))
            .collect()
    }

    /// Claude Code no lanza `Stop` al interrumpir con Esc: pasa a tu turno si el transcript lo dice.
    /// Solo actúa si el estado sigue siendo el de `since`: un evento posterior descarta la lectura.
    pub fn mark_interrupted(&mut self, session: &str, since: u64) -> bool {
        let Some(Entry { status: Status::Running { .. } | Status::Waiting(WaitReason::Permission(_)), pid, since: s, .. }) = self.sessions.get(session) else {
            return false;
        };
        if *s != since {
            return false;
        }
        let pid = *pid;
        self.set(session, Status::Waiting(WaitReason::YourTurn), pid, now_ms(), "transcript", None);
        true
    }

    pub fn pid_session(&self, pid: u32) -> Option<&str> {
        self.by_pid.get(&pid).map(String::as_str)
    }

}

/// Final de un fichero (64 KB), para mirar la última línea del usuario de un transcript.
pub fn read_tail(path: &Path) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024))).ok()?;
    let mut buf = vec![];
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Un evento deja la sesión «sin ver» si la hizo acabar su turno (`Stop`) o pedir permiso, tiene panel en Arusty y ese
/// panel no está a la vista (`in_view`: la ventana tiene el foco y el panel es el del foco). Arrancar o pulsar `Esc`
/// también dejan «tu turno», pero no son algo nuevo que ver.
pub fn marks_unseen(kind: Kind, before: &Status, after: &Status, has_pane: bool, in_view: bool) -> bool {
    let news = matches!(
        (kind, after),
        (Kind::Stop, Status::Waiting(WaitReason::YourTurn))
            | (Kind::Permission, Status::Waiting(WaitReason::Permission(_)))
            | (Kind::Failure, Status::Waiting(WaitReason::Failed(_)))
    );
    news && has_pane && !in_view && before != after
}

/// Notificar al pasar a «Esperando»: solo sesiones con panel en Arusty; un permiso o un fallo siempre, el fin de turno
/// solo con la ventana sin foco; como mucho una notificación por sesión cada 30 s.
pub fn should_notify(reason: &WaitReason, has_pane: bool, window_focused: bool, last: Option<Instant>, now: Instant) -> bool {
    let recent = last.is_some_and(|t| now.duration_since(t) < Duration::from_secs(30));
    has_pane && !recent && (matches!(reason, WaitReason::Permission(_) | WaitReason::Failed(_)) || !window_focused)
}

/// «Claude needs your permission to use Bash» → «Bash». El hook `PermissionRequest` ya trae la herramienta.
pub fn permission_label(detail: &str) -> &str {
    detail.rsplit_once(" to use ").map_or(detail, |(_, tool)| tool)
}

/// De las sesiones vigiladas, las que el transcript marca como interrumpidas con Esc después de `since`.
/// Hace E/S: la llama un hilo, no el bucle principal.
pub fn interrupted_sessions(list: &[(String, PathBuf, u64)]) -> Vec<(String, u64)> {
    list.iter()
        .filter(|(_, path, since)| {
            let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
            modified.is_some_and(|d| d.as_millis() as u64 > *since) && read_tail(path).is_some_and(|t| interrupted(&t))
        })
        .map(|(s, _, since)| (s.clone(), *since))
        .collect()
}

/// La última línea del usuario en este final de transcript es una interrupción con Esc.
pub fn interrupted(tail: &str) -> bool {
    tail.lines()
        .rev()
        .find(|l| l.contains("\"type\":\"user\""))
        .is_some_and(|l| l.contains("[Request interrupted by user"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stats::Agent;

    #[test]
    fn punto_de_pestana_resume_paneles() {
        use stats::Agent::{Claude, Codex};
        let run = || Status::Running { action: None };
        assert_eq!(tab_dot(&[]), None);
        assert_eq!(tab_dot(&[(Claude, Status::Closed), (Codex, Status::NoData)]), None);
        assert_eq!(tab_dot(&[(Codex, run()), (Claude, run())]), Some(TabDot::Running(Codex)), "el primero que corre");
        assert_eq!(tab_dot(&[(Claude, run()), (Claude, Status::Waiting(WaitReason::Permission("Bash".into())))]), Some(TabDot::Waiting));
        assert_eq!(tab_dot(&[(Claude, Status::Waiting(WaitReason::YourTurn))]), Some(TabDot::Waiting));
    }

    /// Evento de Claude sin `agent_id` ni PID: con el mismo PID, `apply` cerraría la sesión anterior como un `/clear`.
    fn evento(session: &str, kind: Kind, at: u64) -> HookEvent {
        HookEvent { agent: Agent::Claude, session: session.into(), kind, detail: Some("Bash".into()), cwd: "/r".into(), pid: None, at, transcript: None, agent_id: None, file: None }
    }

    #[test]
    fn orden_de_las_que_esperan() {
        let mut l = LiveStates::default();
        let now = 10 * 3600 * 1000;
        l.apply(&evento("turno-viejo", Kind::Stop, now - 3 * 3600 * 1000)); // fuera de las 2 h
        l.apply(&evento("turno-a", Kind::Stop, now - 600_000));
        l.apply(&evento("turno-b", Kind::Stop, now - 900_000));
        l.apply(&evento("permiso-a", Kind::Permission, now - 60_000));
        l.apply(&evento("permiso-b", Kind::Permission, now - 120_000));
        l.apply(&evento("corriendo", Kind::Prompt, now - 5_000));
        assert_eq!(l.waiting_order(now), ["permiso-b", "permiso-a", "turno-b", "turno-a"]);
    }

    #[test]
    fn siguiente_da_la_vuelta() {
        let order: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(next_in(&order, None).map(String::as_str), Some("a"));
        assert_eq!(next_in(&order, Some("a")).map(String::as_str), Some("b"));
        assert_eq!(next_in(&order, Some("c")).map(String::as_str), Some("a"));
        assert_eq!(next_in(&order, Some("x")).map(String::as_str), Some("a"));
        assert_eq!(next_in(&[], Some("a")), None);
    }

    #[test]
    fn esperar_de_forma_continuada_conserva_el_since() {
        let mut l = LiveStates::default();
        l.apply(&evento("a", Kind::Stop, 1_000));
        l.apply(&evento("a", Kind::Idle, 5_000));
        assert_eq!(l.since("a"), Some(1_000));
        l.apply(&evento("b", Kind::Permission, 2_000));
        l.apply(&evento("b", Kind::Permission, 6_000));
        assert_eq!(l.since("b"), Some(2_000));
        l.apply(&evento("c", Kind::Stop, 3_000));
        assert_eq!(l.waiting_order(10_000), ["b", "a", "c"]);
    }

    #[test]
    fn repetir_la_tecla_avanza_tras_una_confirmacion() {
        let last = Some((Some(7), "x".to_string()));
        assert_eq!(waiting_current(Some(7), Some("a"), None), Some("a"));
        assert_eq!(waiting_current(Some(7), Some("a"), last.as_ref()), Some("x"), "mismo panel: sigue desde la pedida");
        assert_eq!(waiting_current(Some(8), Some("a"), last.as_ref()), Some("a"), "otro panel: el del foco");
        assert_eq!(waiting_current(None, None, last.as_ref()), None);
    }

    fn ev(agent: Agent, json: &str) -> Option<HookEvent> {
        parse_hook(agent, json, Some(42), 1_000)
    }

    #[test]
    fn traduce_eventos_claude() {
        let base = |name: &str, extra: &str| format!(r#"{{"session_id":"s1","cwd":"/r","transcript_path":"/t.jsonl","hook_event_name":"{name}"{extra}}}"#);
        let kind = |name: &str, extra: &str| ev(Agent::Claude, &base(name, extra)).map(|e| (e.kind, e.detail));
        assert_eq!(kind("SessionStart", r#","source":"startup""#), Some((Kind::Start, None)));
        assert_eq!(kind("UserPromptSubmit", r#","prompt":"hola""#), Some((Kind::Prompt, None)));
        assert_eq!(kind("PreToolUse", r#","tool_name":"Edit","tool_input":{"file_path":"/r/crates/x/app.rs"}"#), Some((Kind::Tool, Some("Edit app.rs".into()))));
        assert_eq!(kind("PreToolUse", r#","tool_name":"Bash","tool_input":{"command":"cargo test -p arusty"}"#), Some((Kind::Tool, Some("Bash cargo test -p arusty".into()))));
        let long = format!(r#","tool_name":"Bash","tool_input":{{"command":"{}\necho dos"}}"#, "x".repeat(70));
        assert_eq!(kind("PreToolUse", &long), Some((Kind::Tool, Some(format!("Bash {}…", "x".repeat(60))))), "primera línea, cortada");
        assert_eq!(kind("PostToolUseFailure", r#","tool_name":"Bash","error":"exit 1""#), Some((Kind::ToolDone, Some("Bash".into()))));
        assert_eq!(kind("PostToolUse", r#","tool_name":"Bash""#), Some((Kind::ToolDone, Some("Bash".into()))));
        assert_eq!(kind("PermissionRequest", r#","tool_name":"Bash""#), Some((Kind::Permission, Some("Bash".into()))));
        assert_eq!(kind("Notification", r#","notification_type":"permission_prompt","message":"Claude needs your permission to use Bash""#), Some((Kind::Permission, Some("Claude needs your permission to use Bash".into()))));
        assert_eq!(kind("Notification", r#","notification_type":"idle_prompt","message":"waiting""#), Some((Kind::Idle, None)));
        assert_eq!(kind("Notification", r#","notification_type":"auth_success""#), None);
        assert_eq!(kind("Stop", ""), Some((Kind::Stop, None)));
        assert_eq!(kind("SessionEnd", r#","reason":"exit""#), Some((Kind::End, None)));
        let e = ev(Agent::Claude, &base("Stop", "")).unwrap();
        assert_eq!((e.session.as_str(), e.cwd.as_str(), e.pid, e.at, e.agent), ("s1", "/r", Some(42), 1_000, Agent::Claude));
    }

    #[test]
    fn descarta_un_session_id_invalido() {
        let hook = |id: &str| format!(r#"{{"session_id":"{id}","cwd":"/r","hook_event_name":"Stop"}}"#);
        for id in ["--dangerously-skip-permissions", "-x", "x&calc", "s 1", &"a".repeat(65)] {
            assert_eq!(ev(Agent::Claude, &hook(id)), None, "{id:?}");
            assert_eq!(ev(Agent::Codex, &hook(id)), None, "{id:?}");
        }
        assert!(ev(Agent::Claude, &hook("4f1c2a9e-7b3d-4e1a-9c2f-0123456789ab")).is_some());
    }

    #[test]
    fn traduce_stop_failure() {
        let base = |extra: &str| format!(r#"{{"session_id":"s1","cwd":"/r","hook_event_name":"StopFailure"{extra}}}"#);
        let detail = |extra: &str| ev(Agent::Claude, &base(extra)).map(|e| (e.kind, e.detail.unwrap_or_default()));
        assert_eq!(
            detail(r#","error":"rate_limit","error_details":"429 Too Many Requests","last_assistant_message":"API Error: Rate limit reached""#),
            Some((Kind::Failure, "rate_limit: 429 Too Many Requests".into()))
        );
        assert_eq!(detail(r#","error":"authentication_failed","last_assistant_message":"API Error: 401""#), Some((Kind::Failure, "authentication_failed: API Error: 401".into())));
        assert_eq!(detail(""), Some((Kind::Failure, "unknown".into())), "sin `error`: desconocido");
        assert_eq!(failure_kind("rate_limit: 429 Too Many Requests"), "rate_limit");
        assert_eq!(failure_kind("billing_error"), "billing_error");
    }

    #[test]
    fn un_fallo_espera_al_usuario_y_avisa_siempre() {
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        l.apply(&ev_at("s1", Kind::Failure, 7, Some("rate_limit: 429")));
        let failed = Status::Waiting(WaitReason::Failed("rate_limit: 429".into()));
        assert_eq!(estado(&l, "s1"), failed);
        assert_eq!(label(&failed), "fallo:rate_limit");
        assert!(marks_unseen(Kind::Failure, &Status::Running { action: None }, &failed, true, false));
        let t = Instant::now();
        assert!(should_notify(&WaitReason::Failed("rate_limit".into()), true, true, None, t), "con la ventana activa también");
        l.apply(&ev_at("s1", Kind::Start, 7, None));
        assert_eq!(estado(&l, "s1"), Status::Waiting(WaitReason::YourTurn), "reabierta con otra cuenta: el fallo se va");
    }

    #[test]
    fn linea_de_login_log() {
        assert_eq!(
            login_line("2026-12-12 15:40:03", Some((2, "personal")), "s1", "/r", "authentication_failed: API Error: 401"),
            "2026-12-12 15:40:03\tcuenta 2 (personal)\ts1\t/r\tauthentication_failed: API Error: 401\n"
        );
        assert!(login_line("t", None, "s1", "/r", "authentication_failed").contains("\tcuenta global\t"));
    }

    #[test]
    fn traduce_eventos_codex() {
        let e = ev(Agent::Codex, r#"{"session_id":"c1","cwd":"/r","hook_event_name":"PermissionRequest","tool_name":"shell"}"#).unwrap();
        assert_eq!((e.kind, e.detail.as_deref(), e.agent), (Kind::Permission, Some("shell"), Agent::Codex));
        assert_eq!(ev(Agent::Codex, r#"{"session_id":"c1","hook_event_name":"Stop"}"#).unwrap().kind, Kind::Stop);
    }

    #[test]
    fn traduce_eventos_nuevos() {
        let base = |name: &str, extra: &str| format!(r#"{{"session_id":"s1","cwd":"/r","transcript_path":"/t.jsonl","hook_event_name":"{name}"{extra}}}"#);
        let kind = |name: &str, extra: &str| ev(Agent::Claude, &base(name, extra)).map(|e| (e.kind, e.detail));
        assert_eq!(kind("PreCompact", r#","trigger":"auto","custom_instructions":"""#), Some((Kind::Compact, Some("auto".into()))));
        assert_eq!(kind("SubagentStart", r#","agent_id":"a1","agent_type":"Explore""#), Some((Kind::Subagent, Some("Explore".into()))));
        assert_eq!(
            kind("SubagentStop", r#","agent_id":"a1","agent_type":"Explore","stop_hook_active":false,"agent_transcript_path":"/a.jsonl""#),
            Some((Kind::Subagent, Some("Explore".into())))
        );
        assert_eq!(kind("SessionStart", r#","source":"compact""#), Some((Kind::Start, Some("compact".into()))));
        assert_eq!(kind("SessionStart", r#","source":"clear""#), Some((Kind::Start, None)));
        let sub = |extra: &str| ev(Agent::Claude, &base("PreToolUse", &format!(r#","tool_name":"Read"{extra}"#))).unwrap().agent_id;
        assert_eq!(sub(r#","agent_id":"a1""#).as_deref(), Some("a1"));
        assert_eq!(sub(""), None);
        assert_eq!(sub(r#","agent_id":"""#), None);
    }

    #[test]
    fn entrada_rota_no_da_evento() {
        for bad in ["", "{", "[]", r#"{"hook_event_name":"Stop"}"#, r#"{"session_id":"s","hook_event_name":"Inventado"}"#] {
            assert!(ev(Agent::Claude, bad).is_none(), "{bad:?}");
        }
    }

    /// Tabla de procesos falsa (pid, ppid, línea de órdenes separada por espacios) y sus dos cierres: padre y agente.
    fn fake<'a>(procs: &'a [(u32, u32, &'a str)]) -> (impl Fn(u32) -> Option<u32> + 'a, impl Fn(u32) -> bool + 'a) {
        let find = move |pid: u32| procs.iter().find(|p| p.0 == pid);
        (move |pid| find(pid).map(|p| p.1), move |pid| find(pid).is_some_and(|p| is_agent(&p.2.split(' ').map(String::from).collect::<Vec<_>>())))
    }

    #[test]
    fn pid_del_agente() {
        let (parent, agent) = fake(&[(10, 1, "/usr/bin/fish"), (20, 10, "/home/u/.local/bin/claude --resume x"), (30, 20, "/bin/sh -c arusty hook claude"), (40, 30, "arusty hook claude")]);
        assert_eq!(agent_pid_by(40, &parent, &agent), Some(20));
        let (parent, agent) = fake(&[(5, 1, "node /x/@openai/codex/bin/codex.js"), (6, 5, "/x/vendor/bin/codex"), (7, 6, "sh -c hook")]);
        assert_eq!(agent_pid_by(7, &parent, &agent), Some(6), "el primer antepasado que es codex");
        let (parent, agent) = fake(&[(8, 1, "/usr/bin/arusty"), (9, 8, "/x/bin/codex-acp"), (10, 9, "sh -c hook")]);
        assert_eq!(agent_pid_by(10, &parent, &agent), Some(9), "el codex-acp del chat de Codex");
        let (parent, agent) = fake(&[(3, 1, "bash"), (4, 3, "sh")]);
        assert_eq!(agent_pid_by(4, &parent, &agent), None);
        // Un PID reutilizado puede cerrar un ciclo: el recorrido acaba igual.
        let (parent, agent) = fake(&[(3, 4, "bash"), (4, 3, "sh")]);
        assert_eq!(agent_pid_by(4, &parent, &agent), None);
    }

    #[test]
    fn agente_por_su_linea_de_ordenes() {
        let a = |cmd: &str| is_agent(&cmd.split(' ').map(String::from).collect::<Vec<_>>());
        assert!(a("/x/claude --resume y") && a("claude.exe") && a("codex") && a("codex-acp"));
        assert!(a("node /x/@anthropic-ai/claude-code/cli.js") && a("node /x/codex.js"));
        assert!(!a("node /x/servidor.js") && !a("fish") && !a(""));
        // Windows: `plataforma::command_line` da el nombre del exe sin `.exe` y, detrás, la línea entera.
        assert!(a("node \"C:\\Program_Files\\nodejs\\node.exe\" C:\\npm\\node_modules\\@anthropic-ai\\claude-code\\cli.js"));
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("arusty-live-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn event(session: &str, kind: Kind) -> HookEvent {
        HookEvent { agent: Agent::Claude, session: session.into(), kind, detail: None, cwd: "/r".into(), pid: Some(1), at: 5, transcript: None, agent_id: None, file: None }
    }

    #[test]
    fn guarda_ultimo_estado() {
        let d = tmp("guarda");
        store_event(&d, &event("s1", Kind::Prompt)).unwrap();
        store_event(&d, &event("s1", Kind::Stop)).unwrap();
        let saved: HookEvent = serde_json::from_str(&std::fs::read_to_string(d.join("s1.json")).unwrap()).unwrap();
        assert_eq!(saved.kind, Kind::Stop);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "sin ficheros temporales sueltos");
    }

    #[test]
    fn nombre_de_sesion_saneado() {
        let d = tmp("saneado");
        store_event(&d, &event("../fuera", Kind::Stop)).unwrap();
        assert!(d.join("fuera.json").exists());
        assert!(!d.parent().unwrap().join("fuera.json").exists());
    }

    #[test]
    fn la_tuberia_se_llama_como_la_ruta_del_socket() {
        let a = pipe_name(Path::new("C:\\Users\\a\\.cache\\arusty.sock"));
        assert_eq!(a, format!(r"\\.\pipe\arusty-{}", path_key("C:\\Users\\a\\.cache\\arusty.sock")));
        assert_ne!(a, pipe_name(Path::new("C:\\Users\\b\\.cache\\arusty.sock")));
    }

    #[test]
    fn lee_una_linea_por_evento_y_salta_las_rotas() {
        let mut data = serde_json::to_vec(&event("s1", Kind::Stop)).unwrap();
        data.extend_from_slice(b"\nno es json\n");
        data.extend(serde_json::to_vec(&event("s2", Kind::Stop)).unwrap());
        let mut got = Vec::new();
        read_events(&data[..], |e| got.push(e.session));
        assert_eq!(got, ["s1", "s2"]);
    }

    #[cfg(windows)]
    #[test]
    fn el_evento_llega_por_la_tuberia() {
        let socket = tmp("tuberia").join("o.sock");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        listen(&socket, move |e| drop(tx.lock().unwrap().send(e.session))).unwrap();
        send_event(&socket, &event("s1", Kind::Stop));
        send_event(&socket, &event("s2", Kind::Stop));
        let mut got = [rx.recv_timeout(Duration::from_secs(5)).unwrap(), rx.recv_timeout(Duration::from_secs(5)).unwrap()];
        got.sort();
        assert_eq!(got, ["s1", "s2"]);
        assert!(listen(&socket, |_| {}).is_err(), "la segunda instancia no puede escuchar");
    }

    #[cfg(windows)]
    #[test]
    fn envio_sin_escucha_no_se_cuelga() {
        let t = std::time::Instant::now();
        send_event(&tmp("sin-tuberia").join("o.sock"), &event("s1", Kind::Stop));
        assert!(t.elapsed() < std::time::Duration::from_millis(200), "{:?}", t.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn envio_sin_escucha_no_se_cuelga() {
        let d = tmp("socket");
        let path = d.join("o.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap()); // queda el fichero, sin nadie escuchando
        let t = std::time::Instant::now();
        send_event(&path, &event("s1", Kind::Stop));
        send_event(&d.join("no-existe.sock"), &event("s1", Kind::Stop));
        assert!(t.elapsed() < std::time::Duration::from_millis(200), "{:?}", t.elapsed());
    }


    fn ev_at(session: &str, kind: Kind, pid: u32, detail: Option<&str>) -> HookEvent {
        HookEvent { agent: Agent::Claude, session: session.into(), kind, detail: detail.map(String::from), cwd: "/r".into(), pid: Some(pid), at: 5, transcript: None, agent_id: None, file: None }
    }

    fn ev_sub(session: &str, kind: Kind, pid: u32, detail: Option<&str>) -> HookEvent {
        ev_de("a1", session, kind, pid, detail)
    }

    /// Evento del subagente `id`.
    fn ev_de(id: &str, session: &str, kind: Kind, pid: u32, detail: Option<&str>) -> HookEvent {
        HookEvent { agent_id: Some(id.into()), ..ev_at(session, kind, pid, detail) }
    }

    #[test]
    fn transiciones_basicas() {
        let now = SystemTime::now();
        let mut l = LiveStates::default();
        let st = |l: &LiveStates| l.status("s1", now, now);
        assert_eq!(st(&l), Status::NoData);
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        assert_eq!(st(&l), Status::Running { action: None });
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Edit app.rs")));
        assert_eq!(st(&l), Status::Running { action: Some("Edit app.rs".into()) });
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        assert_eq!(st(&l), Status::Waiting(WaitReason::Permission("Bash".into())));
        l.apply(&ev_at("s1", Kind::ToolDone, 7, None));
        assert_eq!(st(&l), Status::Running { action: None });
        l.apply(&ev_at("s1", Kind::Stop, 7, None));
        assert_eq!(st(&l), Status::Waiting(WaitReason::YourTurn));
        l.apply(&ev_at("s1", Kind::End, 7, None));
        assert_eq!(st(&l), Status::Closed);
    }

    #[test]
    fn etiqueta_de_estado() {
        assert_eq!(label(&Status::Running { action: None }), "corriendo");
        assert_eq!(label(&Status::Running { action: Some("Edit app.rs".into()) }), "corriendo:Edit app.rs");
        assert_eq!(label(&Status::Waiting(WaitReason::Permission("Bash".into()))), "permiso:Bash");
        assert_eq!(label(&Status::Waiting(WaitReason::YourTurn)), "tu-turno");
        assert_eq!(label(&Status::Closed), "cerrada");
        assert_eq!(label(&Status::NoData), "sin-datos");
        assert_eq!(
            debug_line("s1", &Status::NoData, &Status::Running { action: Some("Bash cargo".into()) }, "Tool"),
            "live: s1 sin-datos -> corriendo:Bash cargo (Tool)"
        );
    }

    #[test]
    fn pid_muerto_cierra() {
        let now = SystemTime::now();
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        assert!(!l.check_pids(|_| true));
        assert!(l.check_pids(|p| p != 7));
        assert_eq!(l.status("s1", now, now), Status::Closed);
        assert!(!l.check_pids(|p| p != 7), "ya estaba cerrada: no cambia nada");
    }

    #[test]
    fn sin_datos_viejo_es_cerrada() {
        let now = SystemTime::now();
        let l = LiveStates::default();
        assert_eq!(l.status("x", now - Duration::from_secs(2 * 3600), now), Status::Closed);
        assert_eq!(l.status("x", now - Duration::from_secs(600), now), Status::NoData);
    }

    #[test]
    fn fila6_clear_mismo_pid() {
        let now = SystemTime::now();
        let mut l = LiveStates::default();
        l.apply(&ev_at("vieja", Kind::Stop, 7, None));
        l.apply(&ev_at("nueva", Kind::Start, 7, None));
        assert_eq!(l.status("vieja", now, now), Status::Closed);
        assert_eq!(l.pid_session(7), Some("nueva"));
        assert_eq!(l.status("nueva", now, now), Status::Waiting(WaitReason::YourTurn), "recién empezada, espera tu mensaje");
    }

    fn estado(l: &LiveStates, s: &str) -> Status {
        let now = SystemTime::now();
        l.status(s, now, now)
    }

    fn corriendo(a: Option<&str>) -> Status {
        Status::Running { action: a.map(String::from) }
    }

    #[test]
    fn el_permiso_de_la_guardia_lleva_su_motivo() {
        let guardia = Status::Waiting(WaitReason::Permission("Guardia: ECS".into()));
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Bash ls")));
        l.apply(&ev_at("s1", Kind::Guard, 7, Some("Guardia: ECS")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Bash ls")), "la guardia sola no cambia el estado");
        // El permiso de un subagente no se lleva el motivo del principal.
        l.apply(&ev_sub("s1", Kind::Permission, 7, Some("Bash")));
        assert_eq!(estado(&l, "s1"), Status::Waiting(WaitReason::Permission("Bash".into())));
        l.apply(&ev_sub("s1", Kind::ToolDone, 7, Some("Bash")));
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        assert_eq!(estado(&l, "s1"), guardia);
        // La notificación `permission_prompt` que llega después no lo pisa.
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Claude needs your permission to use Bash")));
        assert_eq!(estado(&l, "s1"), guardia);
        l.apply(&ev_at("s1", Kind::ToolDone, 7, Some("Bash")));
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        assert_eq!(estado(&l, "s1"), Status::Waiting(WaitReason::Permission("Bash".into())), "acabada la orden, el motivo se borra");
        assert!(!persists(&ev_at("s1", Kind::Guard, 7, None)));
    }

    #[test]
    fn fila2_permiso_concedido_fuera() {
        let permiso = Status::Waiting(WaitReason::Permission("Bash".into()));
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Bash ls")));
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        assert!(!l.check_pids(|_| true));
        assert_eq!(estado(&l, "s1"), permiso);
        l.apply(&ev_at("s1", Kind::ToolDone, 7, None));
        assert_eq!(estado(&l, "s1"), corriendo(None));
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Bash ls")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Bash ls")));
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        l.apply(&ev_at("s1", Kind::Stop, 7, None));
        assert_eq!(estado(&l, "s1"), Status::Waiting(WaitReason::YourTurn));
    }

    #[test]
    fn fila1_permiso_concedido_desde_arusty() {
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Bash cargo")));
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Claude needs your permission to use Bash")));
        assert!(l.on_key("s1", LiveKey::Answer, 10));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Bash")));
        assert!(!l.on_key("s1", LiveKey::Answer, 11), "ya corre: otra tecla no cambia nada");
    }

    #[test]
    fn fila3_esc_desde_permiso_o_corriendo() {
        let turno = Status::Waiting(WaitReason::YourTurn);
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        assert!(l.on_key("s1", LiveKey::Interrupt, 10));
        assert_eq!(estado(&l, "s1"), turno);
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        assert!(l.on_key("s1", LiveKey::Interrupt, 11));
        assert_eq!(estado(&l, "s1"), turno);
        assert!(!l.on_key("s1", LiveKey::Interrupt, 12), "en tu turno, Esc no cambia nada");
        assert!(!l.on_key("otra", LiveKey::Answer, 12), "sesión sin estado: nada");
    }

    #[test]
    fn fila4_subagentes_en_paralelo() {
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Agent")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Agent")));
        l.apply(&ev_at("s1", Kind::Subagent, 7, Some("Explore")));
        l.apply(&ev_at("s1", Kind::Subagent, 7, Some("Explore")));
        l.apply(&ev_sub("s1", Kind::Tool, 7, Some("Read a.rs")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Read a.rs")));
        let antes = estado(&l, "s1");
        l.apply(&ev_at("s1", Kind::Subagent, 7, Some("Explore")));
        assert_eq!(estado(&l, "s1"), antes);
        l.apply(&ev_at("s1", Kind::ToolDone, 7, Some("Agent")));
        assert_eq!(estado(&l, "s1"), corriendo(None));
        l.apply(&ev_at("s1", Kind::Stop, 7, None));
        assert_eq!(estado(&l, "s1"), Status::Waiting(WaitReason::YourTurn));
    }

    #[test]
    fn fila5_stop_con_subagente_en_segundo_plano() {
        let turno = Status::Waiting(WaitReason::YourTurn);
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        l.apply(&ev_at("s1", Kind::Subagent, 7, Some("Explore")));
        l.apply(&ev_at("s1", Kind::Stop, 7, None));
        assert_eq!(estado(&l, "s1"), turno);
        l.apply(&ev_sub("s1", Kind::Tool, 7, Some("Read a.rs")));
        l.apply(&ev_sub("s1", Kind::ToolDone, 7, None));
        l.apply(&ev_at("s1", Kind::Subagent, 7, Some("Explore")));
        assert_eq!(estado(&l, "s1"), turno);
        l.apply(&ev_sub("s1", Kind::Permission, 7, Some("Bash")));
        assert_eq!(estado(&l, "s1"), Status::Waiting(WaitReason::Permission("Bash".into())));
        // Contestar el permiso del subagente devuelve la sesión a tu turno: el principal sigue parado.
        assert!(l.on_key("s1", LiveKey::Answer, 10));
        assert_eq!(estado(&l, "s1"), turno);
        l.apply(&ev_sub("s1", Kind::Tool, 7, Some("Bash ls")));
        assert_eq!(estado(&l, "s1"), turno, "lo que siga haciendo el subagente no reactiva la sesión");
        // Concedido fuera de Arusty: el `PostToolUse` del mismo subagente también vuelve a tu turno.
        l.apply(&ev_sub("s1", Kind::Permission, 7, Some("Bash")));
        l.apply(&ev_sub("s1", Kind::ToolDone, 7, Some("Bash")));
        assert_eq!(estado(&l, "s1"), turno);
        l.apply(&ev_sub("s1", Kind::Tool, 7, Some("Read b.rs")));
        assert_eq!(estado(&l, "s1"), turno);
        // Un mensaje del usuario reactiva al principal: el subagente vuelve a contar.
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        l.apply(&ev_sub("s1", Kind::Tool, 7, Some("Read c.rs")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Read c.rs")));
    }

    #[test]
    fn el_permiso_de_un_subagente_solo_lo_resuelve_el() {
        let permiso = Status::Waiting(WaitReason::Permission("Bash".into()));
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Agent")));
        l.apply(&ev_de("a1", "s1", Kind::Permission, 7, Some("Bash")));
        l.apply(&ev_de("a2", "s1", Kind::Tool, 7, Some("Read a.rs")));
        l.apply(&ev_de("a2", "s1", Kind::ToolDone, 7, Some("Read")));
        assert_eq!(estado(&l, "s1"), permiso, "otro subagente no cierra el diálogo");
        l.apply(&ev_at("s1", Kind::ToolDone, 7, Some("Agent")));
        assert_eq!(estado(&l, "s1"), permiso, "el principal tampoco");
        l.apply(&ev_de("a1", "s1", Kind::ToolDone, 7, Some("Bash")));
        assert_eq!(estado(&l, "s1"), corriendo(None));
        // Y al revés: el permiso del principal no lo cierra un subagente en segundo plano.
        l.apply(&ev_at("s1", Kind::Permission, 7, Some("Bash")));
        l.apply(&ev_de("a2", "s1", Kind::Tool, 7, Some("Read b.rs")));
        assert_eq!(estado(&l, "s1"), permiso);
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Bash ls")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Bash ls")));
        // Una tecla resuelve el permiso de cualquiera.
        l.apply(&ev_de("a2", "s1", Kind::Permission, 7, Some("Bash")));
        assert!(l.on_key("s1", LiveKey::Answer, 10));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Bash")));
    }

    #[test]
    fn version_solo_sube_si_cambia_el_estado() {
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        let v = l.version();
        l.apply(&ev_at("s1", Kind::ToolDone, 7, None));
        assert_eq!(l.version(), v, "sigue corriendo: la barra no recalcula");
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Edit a.rs")));
        assert_eq!(l.version(), v + 1);
    }

    #[test]
    fn solo_vigila_transcripts_de_claude() {
        let mut l = LiveStates::default();
        let c = HookEvent { agent: Agent::Codex, transcript: Some("/r.jsonl".into()), ..ev_at("c1", Kind::Prompt, 9, None) };
        l.apply(&c);
        assert!(l.watched().is_empty(), "`interrupted` no entiende los rollouts de Codex");
    }

    #[test]
    fn la_entrada_guarda_el_agente_del_hook() {
        let mut l = LiveStates::default();
        assert_eq!(l.agent("c1"), None);
        l.apply(&HookEvent { agent: Agent::Codex, ..ev_at("c1", Kind::Prompt, 9, None) });
        assert_eq!(l.agent("c1"), Some(Agent::Codex), "sin barra lateral, el punto de la pestaña sale verde");
        assert!(l.on_key("c1", LiveKey::Interrupt, 10));
        assert_eq!(l.agent("c1"), Some(Agent::Codex), "una tecla conserva el agente");
    }

    #[test]
    fn fila7_compactacion() {
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        l.apply(&ev_at("s1", Kind::Compact, 7, Some("auto")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("compactando")));
        l.apply(&ev_at("s1", Kind::Start, 7, Some("compact")));
        assert_eq!(estado(&l, "s1"), corriendo(None));
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Edit x.rs")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("Edit x.rs")));
        l.apply(&ev_at("s1", Kind::Stop, 7, None));
        l.apply(&ev_at("s1", Kind::Compact, 7, Some("manual")));
        assert_eq!(estado(&l, "s1"), corriendo(Some("compactando")));
        l.apply(&ev_at("s1", Kind::Start, 7, Some("compact")));
        assert_eq!(estado(&l, "s1"), Status::Waiting(WaitReason::YourTurn));
    }

    #[test]
    fn compactacion_manual_cancelada_no_marca_la_siguiente() {
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Compact, 7, Some("manual")));
        l.apply(&ev_at("s1", Kind::Compact, 7, Some("auto"))); // la manual se canceló
        l.apply(&ev_at("s1", Kind::Start, 7, Some("compact")));
        assert_eq!(estado(&l, "s1"), corriendo(None));
        // Cancelada y el usuario escribe otro mensaje: la marca no sobrevive.
        l.apply(&ev_at("s1", Kind::Compact, 7, Some("manual")));
        l.apply(&ev_at("s1", Kind::Prompt, 7, None));
        l.apply(&ev_at("s1", Kind::Start, 7, Some("compact")));
        assert_eq!(estado(&l, "s1"), corriendo(None));
    }

    #[test]
    fn la_marca_de_compactacion_manual_es_de_su_sesion_y_se_borra_al_cerrar() {
        let mut l = LiveStates::default();
        l.apply(&ev_at("a", Kind::Compact, 7, Some("manual")));
        l.apply(&ev_at("b", Kind::Compact, 8, Some("auto")));
        l.apply(&ev_at("b", Kind::Start, 8, Some("compact")));
        assert_eq!(estado(&l, "b"), corriendo(None), "la marca de a no afecta a b");
        l.apply(&ev_at("a", Kind::End, 7, None));
        l.apply(&ev_at("a", Kind::Start, 7, Some("compact")));
        assert_eq!(estado(&l, "a"), corriendo(None), "End borró la marca");
        l.apply(&ev_at("c", Kind::Compact, 9, Some("manual")));
        assert!(l.check_pids(|p| p != 9));
        l.apply(&ev_at("c", Kind::Start, 9, Some("compact")));
        assert_eq!(estado(&l, "c"), corriendo(None), "cerrar por PID borró la marca");
        assert!(l.manual_compact.is_empty());
    }

    #[test]
    fn fila8_codex() {
        let mut l = LiveStates::default();
        let c = |kind, detail: Option<&str>| HookEvent { agent: Agent::Codex, ..ev_at("c1", kind, 9, detail) };
        l.apply(&c(Kind::Start, None));
        assert_eq!(estado(&l, "c1"), Status::Waiting(WaitReason::YourTurn));
        l.apply(&c(Kind::Prompt, None));
        assert_eq!(estado(&l, "c1"), corriendo(None));
        l.apply(&c(Kind::Permission, Some("shell")));
        assert_eq!(estado(&l, "c1"), Status::Waiting(WaitReason::Permission("shell".into())));
        l.apply(&c(Kind::ToolDone, None));
        assert_eq!(estado(&l, "c1"), corriendo(None));
        l.apply(&c(Kind::Stop, None));
        assert_eq!(estado(&l, "c1"), Status::Waiting(WaitReason::YourTurn));
        l.apply(&c(Kind::End, None));
        assert_eq!(estado(&l, "c1"), Status::Closed);
    }

    #[test]
    fn no_guarda_eventos_de_subagentes() {
        assert!(persists(&ev_at("s1", Kind::Stop, 7, None)));
        assert!(!persists(&ev_sub("s1", Kind::Tool, 7, Some("Read a.rs"))));
        assert!(!persists(&ev_at("s1", Kind::Subagent, 7, Some("Explore"))));
    }

    #[test]
    fn interrupcion_con_esc() {
        let tail = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#, "\n",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#, "\n",
        );
        assert!(interrupted(tail));
        assert!(!interrupted(r#"{"type":"user","message":{"content":"hola"}}"#));
        let mut l = LiveStates::default();
        l.apply(&ev_at("s1", Kind::Tool, 7, Some("Bash ls")));
        assert!(l.mark_interrupted("s1", 5));
        let now = SystemTime::now();
        assert_eq!(l.status("s1", now, now), Status::Waiting(WaitReason::YourTurn));
    }

    const ASSISTANT: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#;
    const ESC: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#;

    fn ev_t(kind: Kind, detail: Option<&str>, at: u64, transcript: &Path) -> HookEvent {
        HookEvent { at, transcript: Some(transcript.display().to_string()), detail: detail.map(String::from), ..ev_at("s1", kind, 7, None) }
    }

    #[test]
    fn fila3_interrupcion_en_transcript_desde_permiso() {
        let t = tmp("fila3").join("t.jsonl");
        std::fs::write(&t, format!("{ASSISTANT}\n")).unwrap();
        let mut l = LiveStates::default();
        l.apply(&ev_t(Kind::Permission, Some("Bash"), 1_000, &t));
        assert_eq!(l.watched(), [("s1".to_string(), t.clone(), 1_000)]);
        assert!(interrupted_sessions(&l.watched()).is_empty(), "sin línea de Esc no hay interrupción");
        std::fs::write(&t, format!("{ASSISTANT}\n{ESC}\n")).unwrap();
        assert_eq!(interrupted_sessions(&l.watched()), [("s1".to_string(), 1_000)]);
        assert!(l.mark_interrupted("s1", 1_000));
        let now = SystemTime::now();
        assert_eq!(l.status("s1", now, now), Status::Waiting(WaitReason::YourTurn));
        assert!(l.watched().is_empty());
    }

    #[test]
    fn interrupcion_vieja_no_cuenta() {
        let t = tmp("vieja").join("t.jsonl");
        std::fs::write(&t, format!("{ASSISTANT}\n{ESC}\n")).unwrap();
        let mut l = LiveStates::default();
        let since = now_ms() + 60_000;
        l.apply(&ev_t(Kind::Prompt, None, since, &t));
        assert!(interrupted_sessions(&l.watched()).is_empty(), "el transcript es anterior al evento");
        // Un evento posterior a la petición de lectura descarta el resultado.
        l.apply(&ev_t(Kind::Tool, Some("Bash ls"), now_ms() + 61_000, &t));
        assert!(!l.mark_interrupted("s1", since));
        let now = SystemTime::now();
        assert_eq!(l.status("s1", now, now), Status::Running { action: Some("Bash ls".into()) });
    }

    #[test]
    fn subagente_no_mueve_since_del_padre() {
        let t = tmp("sub-since").join("t.jsonl");
        std::fs::write(&t, format!("{ASSISTANT}\n")).unwrap();
        let mut l = LiveStates::default();
        l.apply(&ev_t(Kind::Prompt, None, 1_000, &t));
        l.apply(&HookEvent { agent_id: Some("a1".into()), ..ev_t(Kind::Tool, Some("Bash ls"), 5_000, &t) });
        assert_eq!(l.watched(), [("s1".to_string(), t.clone(), 1_000)], "el padre conserva su `since`");
        // Un evento del agente principal sí lo mueve.
        l.apply(&ev_t(Kind::Tool, Some("Edit a.rs"), 6_000, &t));
        assert_eq!(l.watched(), [("s1".to_string(), t, 6_000)]);
    }

    #[test]
    fn carga_ficheros_al_arrancar() {
        let d = tmp("carga");
        store_event(&d, &ev_at("s1", Kind::Permission, 7, Some("Bash"))).unwrap();
        let mut l = LiveStates::default();
        l.load_dir(&d);
        let now = SystemTime::now();
        assert_eq!(l.status("s1", now, now), Status::Waiting(WaitReason::Permission("Bash".into())));
    }


    #[test]
    fn antepasados_de_un_proceso() {
        let (parent, _) = fake(&[(100, 1, "fish"), (200, 100, "claude"), (300, 200, "sh"), (400, 1, "otro")]);
        assert_eq!(ancestors_by(300, &parent), vec![300, 200, 100]);
        assert_eq!(ancestors_by(400, &parent), vec![400]);
        assert_eq!(ancestors_by(999, &parent), vec![999], "un PID que no existe no tiene antepasados");
        let (parent, _) = fake(&[(3, 4, "bash"), (4, 3, "sh")]);
        assert_eq!(ancestors_by(3, &parent).len(), 32, "un ciclo para en 32");
    }


    #[test]
    fn cuando_notificar() {
        let now = Instant::now();
        let perm = WaitReason::Permission("Bash".into());
        let turn = WaitReason::YourTurn;
        assert!(should_notify(&perm, true, true, None, now), "permiso: siempre, aunque mires Arusty");
        assert!(!should_notify(&turn, true, true, None, now), "tu turno con la ventana enfocada: no");
        assert!(should_notify(&turn, true, false, None, now));
        assert!(!should_notify(&perm, false, false, None, now), "sesión sin panel en Arusty: no");
        assert!(!should_notify(&perm, true, false, Some(now - Duration::from_secs(10)), now), "como mucho una cada 30 s");
        assert!(should_notify(&perm, true, false, Some(now - Duration::from_secs(31)), now));
    }

    #[test]
    fn texto_del_permiso() {
        assert_eq!(permission_label("Claude needs your permission to use Bash"), "Bash");
        assert_eq!(permission_label("Edit"), "Edit");
    }

    fn entrada(tool: &str, file: &Path, id: Option<&str>) -> Value {
        let mut v = serde_json::json!({"hook_event_name":"PreToolUse","session_id":"s1","tool_name":tool,"tool_input":{"file_path":file}});
        if let Some(id) = id {
            v["tool_use_id"] = id.into();
        }
        v
    }

    #[test]
    fn copia_antes_de_editar() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("antes");
        let a = d.join("a.rs");
        std::fs::write(&a, "uno\n").unwrap();
        let out = d.join("copias");
        save_before(&out, &entrada("Edit", &a, Some("toolu_1")), 7).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(out.join("s1/toolu_1")).unwrap(), "uno\n");
        #[cfg(unix)]
        assert_eq!(std::fs::metadata(out.join("s1")).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn sin_tool_use_id_usa_ruta_y_hora() {
        let d = tmp("antes-sin-id");
        let a = d.join("a.rs");
        std::fs::write(&a, "uno\n").unwrap();
        let out = d.join("copias");
        save_before(&out, &entrada("Edit", &a, None), 42).unwrap().unwrap();
        assert!(out.join("s1").join(format!("{}-42", path_key(a.to_str().unwrap()))).exists());
    }

    /// En Windows, el `file_path` de una edición que es una ruta de red no se mira en disco: el hook corre antes de que
    /// el usuario apruebe la edición.
    #[cfg(windows)]
    #[test]
    fn en_windows_no_copia_rutas_de_red() {
        let d = tmp("antes-red");
        let a = d.join("a.rs");
        std::fs::write(&a, "uno\n").unwrap();
        let device = crate::plataforma::tests::device_path(&a);
        assert!(Path::new(&device).exists(), "{device}");
        let out = d.join("copias");
        assert_eq!(save_before(&out, &entrada("Edit", Path::new(&device), Some("t")), 1).unwrap(), None);
        assert!(!out.exists());
    }

    #[test]
    fn no_copia_otras_herramientas_ni_ficheros_nuevos() {
        let d = tmp("antes-no");
        let a = d.join("a.rs");
        std::fs::write(&a, "uno\n").unwrap();
        let out = d.join("copias");
        assert_eq!(save_before(&out, &entrada("Bash", &a, Some("t")), 1).unwrap(), None);
        assert_eq!(save_before(&out, &entrada("Write", &d.join("nuevo.rs"), Some("t")), 1).unwrap(), None);
        assert!(!out.exists());
    }

    #[test]
    fn nombres_saneados() {
        let d = tmp("antes-saneado");
        let a = d.join("a.rs");
        std::fs::write(&a, "uno\n").unwrap();
        let out = d.join("copias");
        let mut v = entrada("Edit", &a, Some("../../y"));
        v["session_id"] = "../x".into();
        let p = save_before(&out, &v, 1).unwrap().unwrap();
        assert!(p.starts_with(&out), "{p:?}");
        assert_eq!(p, out.join("x/y"));
    }

    #[cfg(unix)]
    #[test]
    fn borra_copias_viejas() {
        let d = tmp("antes-prune");
        let now = SystemTime::now();
        for (name, days) in [("vieja", 8), ("hoy", 0)] {
            std::fs::create_dir(d.join(name)).unwrap();
            std::fs::File::open(d.join(name)).unwrap().set_modified(now - Duration::from_secs(days * 86400)).unwrap();
        }
        prune_before(&d, Duration::from_secs(7 * 86400), now);
        assert!(!d.join("vieja").exists());
        assert!(d.join("hoy").exists());
    }

    #[cfg(unix)]
    #[test]
    fn carpeta_de_copias_solo_absoluta() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(cache_dir(os("/c"), os("/h")), Some(PathBuf::from("/c")));
        assert_eq!(cache_dir(os("rel"), os("/h")), Some(PathBuf::from("/h/.cache")), "una XDG_CACHE_HOME relativa se ignora");
        assert_eq!(cache_dir(os(""), os("")), None, "sin rutas absolutas no se copia");
        assert_eq!(cache_dir(None, os("casa")), None);
        assert_eq!(cache_dir(None, None), None);
    }

    #[test]
    fn no_copia_ficheros_de_mas_de_5_mb() {
        let d = tmp("antes-grande");
        let a = d.join("a.bin");
        std::fs::write(&a, vec![b'x'; MAX_BEFORE as usize + 1]).unwrap();
        let out = d.join("copias");
        assert_eq!(save_before(&out, &entrada("Edit", &a, Some("t")), 1).unwrap(), None);
        assert!(!out.exists());
    }

    /// Evento de Claude en el instante `at` (ms), del agente principal o de un subagente.
    fn ev_ms(kind: Kind, detail: Option<&str>, at: u64, agent: Option<&str>) -> HookEvent {
        HookEvent { at, agent_id: agent.map(String::from), ..ev_at("s1", kind, 7, detail) }
    }

    #[test]
    fn sin_ver_al_acabar_o_pedir_permiso_fuera_de_la_vista() {
        let run = Status::Running { action: None };
        let turn = Status::Waiting(WaitReason::YourTurn);
        let perm = Status::Waiting(WaitReason::Permission("Bash".into()));
        assert!(marks_unseen(Kind::Stop, &run, &turn, true, false));
        assert!(marks_unseen(Kind::Permission, &run, &perm, true, false));
        assert!(!marks_unseen(Kind::Stop, &run, &turn, true, true), "a la vista: ya lo ve");
        assert!(!marks_unseen(Kind::Stop, &run, &turn, false, false), "sin panel en Arusty");
        assert!(!marks_unseen(Kind::Stop, &turn, &turn, true, false), "ya esperaba: nada nuevo");
        assert!(!marks_unseen(Kind::Start, &Status::NoData, &turn, true, false), "recién abierta");
        assert!(!marks_unseen(Kind::ToolDone, &perm, &turn, true, false), "un subagente con el principal parado");
    }

    #[test]
    fn sin_ver_hasta_el_foco_o_el_cierre() {
        let mut l = LiveStates::default();
        l.apply(&evento("a", Kind::Stop, 1_000));
        let v = l.version();
        l.mark_unseen("a");
        assert!(l.is_unseen("a") && l.version() > v, "la barra y la pestaña lo enseñan ya");
        l.mark_unseen("a");
        assert!(l.seen("a"));
        assert!(!l.seen("a") && !l.is_unseen("a"));
        l.mark_unseen("a");
        l.apply(&evento("a", Kind::End, 2_000));
        assert!(!l.is_unseen("a"), "cerrada: ya no hay nada que ver");
    }

    #[test]
    fn siguiente_que_espera_permisos_y_despues_las_sin_ver() {
        let mut l = LiveStates::default();
        let now = 10 * 3600 * 1000;
        l.apply(&evento("turno-viejo", Kind::Stop, now - 3 * 3600 * 1000));
        l.apply(&evento("turno", Kind::Stop, now - 900_000));
        l.apply(&evento("sin-ver", Kind::Stop, now - 60_000));
        l.apply(&evento("sin-ver-vieja", Kind::Stop, now - 4 * 3600 * 1000));
        l.apply(&evento("permiso", Kind::Permission, now - 30_000));
        l.mark_unseen("sin-ver");
        l.mark_unseen("sin-ver-vieja");
        assert_eq!(l.waiting_order(now), ["permiso", "sin-ver-vieja", "sin-ver", "turno"], "una «sin ver» no caduca a las 2 h");
    }

    const LIMITE: u64 = 600_000;

    fn colgadas() -> LiveStates {
        LiveStates { stuck_after: LIMITE, ..Default::default() }
    }

    #[test]
    fn herramienta_colgada_una_vez() {
        let mut l = colgadas();
        l.apply(&ev_ms(Kind::Prompt, None, 0, None));
        l.apply(&ev_ms(Kind::Tool, Some("Bash npm run dev"), 1_000, None));
        assert_eq!(l.stuck("s1", 1_000 + LIMITE - 1), None);
        assert_eq!(l.stuck("s1", 1_000 + 12 * 60_000).as_deref(), Some("Bash lleva 12 min: npm run dev"));
        let v = l.version();
        assert_eq!(l.check_stuck(1_000 + LIMITE), [("s1".to_string(), "Bash lleva 10 min: npm run dev".to_string())]);
        assert!(l.version() > v, "la barra lo enseña ya");
        assert!(l.check_stuck(1_000 + 2 * LIMITE).is_empty(), "una sola notificación por herramienta");
        l.apply(&ev_ms(Kind::ToolDone, Some("Bash"), 2_000 + LIMITE, None));
        assert_eq!(l.stuck("s1", 2_000 + 3 * LIMITE), None);
        assert_eq!(LiveStates::default().stuck_after, 0, "sin configurar no avisa");
    }

    #[test]
    fn herramienta_colgada_en_paralelo_y_con_subagentes() {
        let mut l = colgadas();
        l.apply(&ev_ms(Kind::Tool, Some("Bash sleep 900"), 0, None));
        l.apply(&ev_ms(Kind::Tool, Some("Read a.rs"), 10, None));
        l.apply(&ev_ms(Kind::ToolDone, Some("Read"), 20, None));
        assert_eq!(l.stuck("s1", 20 + LIMITE).as_deref(), Some("Bash lleva 10 min: sleep 900"), "el Read que acabó no cierra el Bash");
        // Un subagente que sigue trabajando no está colgado: sus eventos cuentan como actividad.
        let mut l = colgadas();
        l.apply(&ev_ms(Kind::Tool, Some("Agent"), 0, None));
        l.apply(&ev_ms(Kind::Tool, Some("Read b.rs"), LIMITE - 10, Some("a1")));
        l.apply(&ev_ms(Kind::ToolDone, Some("Read"), LIMITE - 5, Some("a1")));
        assert_eq!(l.stuck("s1", LIMITE + 5), None);
        assert_eq!(l.stuck("s1", 2 * LIMITE).as_deref(), Some("Agent lleva 20 min"));
    }

    #[test]
    fn herramienta_colgada_no_cuenta_el_permiso_ni_el_turno_acabado() {
        let mut l = colgadas();
        l.apply(&ev_ms(Kind::Tool, Some("Bash rm x"), 0, None));
        l.apply(&ev_ms(Kind::Permission, Some("Bash"), 10, None));
        assert_eq!(l.stuck("s1", 3 * LIMITE), None, "esperando permiso no corre");
        assert!(l.on_key("s1", LiveKey::Answer, 3 * LIMITE));
        assert_eq!(l.stuck("s1", 4 * LIMITE - 1), None, "el reloj cuenta desde el permiso concedido");
        assert!(l.stuck("s1", 4 * LIMITE).is_some());
        l.apply(&ev_ms(Kind::Stop, None, 4 * LIMITE, None));
        l.apply(&ev_ms(Kind::Prompt, None, 4 * LIMITE + 1, None));
        assert_eq!(l.stuck("s1", 9 * LIMITE), None, "el turno acabó: no queda ninguna en marcha");
    }
}
