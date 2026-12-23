//! Panel de chat: la conversación con Claude (o con Codex por ACP) sin consola. La lógica está en `chat_state`; aquí se pinta con egui
//! y se lleva el motor (`Engine`), que arranca con el primer mensaje.

use crate::pixel_balloon::{Balloon, TAIL_Y, Tail};
use crate::accounts;
use crate::acp::{self, AcpChat};
use crate::attach;
use crate::bang;
use crate::chat::{self, Answer, Chat, Event, Permission};
use crate::chat_state::{self, ChatState, Effect, Outgoing, next_mode};
use crate::config::Theme;
use crate::conversation::{self, Reader, Update};
use crate::conversation_view::{ConvAction, ConversationView, RunRow};
use crate::layout::PaneId;
use crate::resources;
use crate::themes::Palette;
use crate::themes::scale::{ICON, LINE, RADIUS, S1, S2, S3, SMALL, TEXT};
use crate::skins::{Look, Skin};
use crate::module_view::{button, button_with, title_ui};
use crate::viewer::rgb;
use egui::{Frame, Key, Label, Margin, Modifiers, RichText, ScrollArea, Stroke, TextEdit, Vec2, vec2};
use std::path::PathBuf;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

// Partes del chat con su propio fichero: métodos de `ChatPane` (hijos de este módulo para llegar a sus campos).
#[path = "chat_activity.rs"]
mod chat_activity;
#[path = "chat_context.rs"]
mod chat_context;
#[path = "chat_lienzo.rs"]
mod chat_lienzo;
#[path = "chat_margin.rs"]
pub(crate) mod chat_margin;
#[path = "mission_view.rs"]
mod mission_view;

/// Petición nuestra a Claude Code que espera su respuesta (`ChatPane::ask`, `Event::Control`).
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// Pregunta al margen (`side_question`) de la nota con ese número (`chat_margin.rs`).
    Margin(u64),
    /// Grupos de los cambios de esa sesión (`side_question`), para el visor (`ChatAction::Groups`).
    Groups(String),
    /// Reparto del contexto (`get_context_usage`), para `chat_context.rs`.
    Context,
    /// Servidores MCP y su estado (`mcp_status`), y la respuesta a apagar o encender uno (`mcp_toggle`).
    Servers,
    ServerToggled,
    /// Final de la salida de la tarea con ese id (`get_task_output`), para `chat_activity.rs`.
    Output(String),
    /// Una orden cuya respuesta solo importa si falla (`stop_task`, `mcp_toggle`, `cancel_async_message`…).
    Plain,
}

/// Cómo lanzar el agente de este chat. El argv de Claude se construye en cada arranque (`launch_argv`).
#[derive(Clone, Debug)]
pub struct Launch {
    /// `claude` (o el de `ARUSTY_CLAUDE`, pruebas); con Codex, `acp::program()`.
    pub program: String,
    /// Cuenta de `cswap`; `None`: la global.
    pub account: Option<u32>,
    /// Lanzar en su scope de systemd (`resources::scoped`).
    pub scope: bool,
    pub cwd: PathBuf,
    /// Agente del chat: Claude por `stream-json` (`Chat`) o Codex por ACP (`AcpChat`).
    pub agent: stats::Agent,
    /// Sesión de Claude de la que bifurca este chat: el historial sale de ella y el primer arranque la copia con
    /// `chat::fork_args`. Tras arrancar vale `None` y el chat sigue su propia sesión.
    pub fork: Option<String>,
    /// Variables del entorno del panel (`envs::Env::process_vars`); vacía sin entorno. Las lleva cada arranque del agente
    /// y cada `!comando`.
    pub env: Vec<(String, String)>,
    /// Modo de permisos de una sesión nueva (`chat::new_args`): `auto`, o `default` si la abre la API local.
    pub mode: &'static str,
}

/// El proceso con que habla un chat. Cada motor da los mismos `Event` de `chat`; un motor nuevo es una variante
/// más y un brazo en cada `match`.
pub enum Engine {
    Claude(Chat),
    Acp(AcpChat),
}

impl Engine {
    /// El siguiente evento que ya llegó, sin esperar.
    pub fn try_recv(&self) -> Option<Event> {
        match self {
            Engine::Claude(c) => c.rx.try_recv().ok(),
            Engine::Acp(c) => c.rx.try_recv().ok(),
        }
    }

    pub fn pid(&self) -> u32 {
        match self {
            Engine::Claude(c) => c.pid(),
            Engine::Acp(c) => c.pid(),
        }
    }

    pub fn send(&self, text: &str) -> std::io::Result<()> {
        match self {
            Engine::Claude(c) => c.send(text),
            Engine::Acp(c) => c.send(text),
        }
    }

    pub fn send_blocks(&self, content: &serde_json::Value) -> std::io::Result<()> {
        match self {
            Engine::Claude(c) => c.send_blocks(content),
            Engine::Acp(c) => c.send_blocks(content),
        }
    }

    pub fn answer(&self, id: &str, answer: &Answer) -> std::io::Result<()> {
        match self {
            Engine::Claude(c) => c.answer(id, answer),
            Engine::Acp(c) => c.answer(id, answer),
        }
    }

    pub fn interrupt(&mut self) -> std::io::Result<()> {
        match self {
            Engine::Claude(c) => c.interrupt().map(drop),
            Engine::Acp(c) => c.interrupt().map(drop),
        }
    }

    pub fn set_mode(&mut self, mode: &str) -> std::io::Result<()> {
        match self {
            Engine::Claude(c) => c.set_mode(mode).map(drop),
            Engine::Acp(c) => c.set_mode(mode).map(drop),
        }
    }

    pub fn set_model(&mut self, model: &str) -> std::io::Result<()> {
        match self {
            Engine::Claude(c) => c.set_model(model).map(drop),
            Engine::Acp(c) => c.set_model(model).map(drop),
        }
    }

    /// Modos y modelos que ofrece un agente ACP (`AcpChat::modes`, `models`); con Claude, vacíos (son fijos).
    pub fn choices(&self) -> (Vec<acp::Choice>, Vec<acp::Choice>) {
        match self {
            Engine::Claude(_) => (vec![], vec![]),
            Engine::Acp(c) => (c.modes(), c.models()),
        }
    }

    /// Cierra el proceso; el canal avisa cuando ha salido.
    pub fn close(self) -> mpsc::Receiver<()> {
        match self {
            Engine::Claude(c) => c.close(),
            Engine::Acp(c) => c.close(),
        }
    }
}

/// Opción de ahorro del arranque de `claude`, elegida en la pastilla «Autocompactar». Se aplica al siguiente
/// arranque del proceso. Por defecto, 1 millón de tokens (decisión del usuario del 2026-12-12).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Savings {
    /// Valor de `--autocompact` (`claude --help`: «auto, or at least 100k tokens»).
    pub autocompact: &'static str,
}

impl Default for Savings {
    fn default() -> Savings {
        Savings { autocompact: AUTOCOMPACT[0].1 }
    }
}

/// Opciones de la pastilla «Autocompactar»: rótulo y valor de `--autocompact`; la primera es la de por defecto.
pub const AUTOCOMPACT: [(&str, &str); 3] = [("1M", "1000000"), ("400k", "400000"), ("200k", "200000")];
/// Contexto a partir del cual la pastilla de contexto pasa al color de aviso.
pub const CONTEXT_WARN: u64 = 200_000;

/// Cuánto cuesta `f` con el precio de `model` (`savings::price`); `None` si el modelo no tiene precio: no se enseña coste.
fn cost(model: &str, f: impl Fn(&stats::Price) -> f64) -> Option<f64> {
    crate::savings::price(model).map(f)
}

/// Texto de la pastilla de contexto (`ctx 310k`) y si avisa: desde `CONTEXT_WARN`, en el color de aviso. Sin precio:
/// el usuario lo quitó el 2026-12-12.
pub fn context_label(tokens: u64) -> (String, bool) {
    (format!("ctx {}k", tokens / 1000), tokens >= CONTEXT_WARN)
}

/// Texto de la tarjeta de sesión fría: lo que cuesta reanudar (reescribir el contexto con TTL de 1 h) y compactar
/// al entrar (leerlo sin caché). Solo informa.
pub fn cold_text(model: &str, tokens: u64) -> String {
    let head = format!("La caché ha caducado. Reanudar reescribe {}k tokens", tokens / 1000);
    let rewrite = cost(model, |p| crate::savings::rewrite_cost(tokens, std::time::Duration::from_secs(3600), p));
    let compact = cost(model, |p| crate::savings::compact_estimate(tokens, p).cold);
    match (rewrite, compact) {
        (Some(r), Some(c)) => format!("{head}: {}. Compactar al entrar: {}.", crate::savings::approx(r), crate::savings::approx(c)),
        _ => format!("{head}."),
    }
}

/// Primera línea del relevo en el cuadro de escribir.
const RELAY_HEAD: &str = "Relevo de una sesión anterior:";

/// Ayuda de la pastilla «relevo»: de dónde parte la sesión nueva y en cuántas peticiones se paga. Solo informa.
fn relay_tip(model: &str, info: &ChatInfo) -> String {
    let from = if info.base.is_some() { "una copia de la sesión base" } else { "una sesión limpia" };
    let head = format!("Seguir en {from} con un prompt que escribe Claude y revisas tú");
    let pays = info.context.and_then(|c| crate::savings::price(model).and_then(|p| crate::savings::relay_payback(c, info.base.map(|b| b.1), info.warm, p)));
    match pays {
        Some(n) => format!("{head}. Se paga en ≈{n} peticiones"),
        None => head,
    }
}

/// Rótulo del valor actual de «Autocompactar».
fn autocompact_label(s: &Savings) -> &'static str {
    AUTOCOMPACT.iter().find(|o| o.1 == s.autocompact).map_or("?", |o| o.0)
}

/// Programa y argumentos de un arranque. `fresh`: sesión nueva (`chat::new_args`); con `Launch::fork`, la bifurcación
/// (`chat::fork_args`); si no, `--resume`. `None` si algún id no es `sessions::valid_session_id`.
pub fn launch_argv(l: &Launch, session: &str, fresh: bool, effort: Option<&str>, savings: &Savings) -> Option<(String, Vec<String>)> {
    let mut args = match &l.fork {
        Some(original) => chat::fork_args(original, session),
        None if fresh => chat::new_args(session, l.mode),
        None => chat::args(Some(session)),
    }?;
    if let Some(e) = effort {
        args.extend(["--effort".to_string(), e.to_string()]);
    }
    args.extend(["--autocompact".to_string(), savings.autocompact.to_string()]);
    let mut argv = accounts::claude_argv(l.account, &args.iter().map(String::as_str).collect::<Vec<_>>());
    if l.account.is_none() {
        argv[0] = l.program.clone();
    }
    let (program, args) = argv.split_first().map(|(p, a)| (p.clone(), a.to_vec())).unwrap_or_default();
    Some(if l.scope { resources::scoped(&program, &args) } else { (program, args) })
}

/// El id que sigue a `current` en `choices`, dando la vuelta; uno desconocido pasa al primero. `None` sin opciones.
fn next_choice(choices: &[acp::Choice], current: &str) -> Option<String> {
    let i = choices.iter().position(|c| c.id == current).map_or(0, |i| (i + 1) % choices.len());
    choices.get(i).map(|c| c.id.clone())
}

/// `program` se puede ejecutar: una ruta a un fichero o un nombre que está en el `PATH` (en Windows, con las
/// extensiones de `PATHEXT`: `codex-acp` es `codex-acp.cmd`).
pub(crate) fn on_path(program: &str) -> bool {
    if program.contains(['/', '\\']) {
        return std::path::Path::new(program).is_file();
    }
    crate::plataforma::find_program(program).is_some()
}

/// La opción de un permiso ACP que elige la tecla `digit` (1 es la primera, en el orden del agente).
fn acp_pick(options: &[acp::PermissionOption], digit: u8) -> Option<String> {
    options.get(usize::from(digit).checked_sub(1)?).map(|o| o.id.clone())
}

/// Cómo se pinta el botón de una opción ACP: `Some(true)` como «Permitir» (`allow_*`), `Some(false)` como «Denegar»
/// (`reject_*`) y `None` como un botón normal.
fn option_style(kind: &str) -> Option<bool> {
    if kind.starts_with("allow") {
        Some(true)
    } else if kind.starts_with("reject") {
        Some(false)
    } else {
        None
    }
}

/// Orden de la consola de Claude para la sesión de un chat (`Ctrl+Shift+J`). Sin transcript (`exists` falso), la
/// sesión aún no existe y `--resume` fallaría: se abre con su id.
pub fn console_argv(account: Option<u32>, session: &str, exists: bool) -> Vec<String> {
    accounts::claude_argv(account, &[if exists { "--resume" } else { "--session-id" }, session])
}

/// Orden de la consola que bifurca `original` en la sesión nueva `new`, con la cuenta de `cswap` si hay una.
pub fn fork_console_argv(account: Option<u32>, original: &str, new: &str) -> Vec<String> {
    accounts::claude_argv(account, &["--resume", original, "--fork-session", "--session-id", new])
}

/// Lo que `App` tiene que saber de un chat.
pub enum ChatAction {
    /// Clic en la conversación (abrir Cambios, el mapa de agentes, una URL).
    Conv(ConvAction),
    /// Claude pide permiso.
    Asked(Permission),
    /// El usuario contestó el permiso.
    Answered,
    /// El usuario cortó el turno con el botón «Detener».
    Interrupted,
    /// Una orden `/` de consola: el panel pasa a la consola de la misma sesión.
    ToConsole,
    /// Uso del plan de la cuenta del chat, al día.
    Usage(Vec<crate::usage::Limit>),
    /// Arrancó el proceso `claude` con este PID.
    Started(u32),
    /// El panel pasa a esta sesión (`/clear`).
    Linked(String),
    /// Clic en el botón de «Copiar rápido» (`ChatPane::copy_button`).
    QuickCopy,
    /// El turno se paró por un error de la API: se aplica como el hook `StopFailure`.
    Failed(String),
    /// Un agente ACP empezó (`true`) o acabó (`false`) un turno. Claude lo cuenta con sus hooks; con ACP lo cuenta el
    /// chat, para que la barra y la pestaña digan «corriendo» y «tu turno».
    Turn(bool),
    /// Claude contestó cómo agrupar los cambios de `session` (`Ask::Groups`).
    Groups { session: String, result: Result<serde_json::Value, String> },
    /// Acabaron las pruebas de GitHub que vigila la franja «En marcha»: notificación con este texto.
    Notify(String),
    /// Clic en la tarjeta del mensaje propuesto (`ChatInfo::proposal`). El chat ya lo envió o lo pasó al cuadro de
    /// escribir; `App` quita la propuesta.
    Proposal(ProposalChoice),
    /// Abrir (o no) las sesiones nuevas de esta carpeta y cuenta desde la sesión base (`App::set_base_auto`).
    BaseAuto(bool),
    /// La misión de este chat ha cambiado: se guarda y se enseña en la barra lateral.
    Mission(Box<crate::missions::Mission>),
    /// Claude usa una herramienta del Lienzo: la lleva el panel, que contesta él mismo.
    Lienzo(Box<crate::lienzo::Call>),
}

/// Botón pulsado en la tarjeta de un mensaje propuesto.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposalChoice {
    Send,
    Edit,
    Drop,
}

/// Una imagen leída en un hilo. `Err`: no se pudo leer; va como `@ruta`.
type Read = Result<attach::Pasted, PathBuf>;

pub struct ChatPane {
    pub state: ChatState,
    /// Aviso fijo sobre el cuadro de escribir (sesión que puede seguir abierta en otra parte).
    pub notice: Option<String>,
    engine: Option<Engine>,
    /// Historial que se está leyendo; al llegar da el `Reader` con que arranca el motor.
    history: Option<mpsc::Receiver<(Update, Reader)>>,
    reader: Option<Reader>,
    /// Mensajes que esperan a que arranque el motor.
    outbox: Vec<Outgoing>,
    /// Lo mismo con los del turno en marcha (`Effect::Steer`): se escribieron mientras el motor arrancaba.
    steer_box: Vec<chat_state::Steer>,
    /// Peticiones sin contestar, por su id, y las que esperan a que arranque el motor.
    asks: HashMap<String, Ask>,
    ask_box: Vec<(Ask, serde_json::Value)>,
    /// Agentes y órdenes en segundo plano (`chat_activity.rs`).
    activity: crate::activity::Activity,
    /// Ventana «Contexto» (`chat_context.rs`), si está abierta.
    context_window: Option<crate::context_view::ContextWindow>,
    /// La sesión nueva es una copia de la sesión base (`start_from_base`): el contexto de la base en tokens y su modelo.
    base_copy: Option<(u64, String)>,
    /// Modo y modelo elegidos antes de que arranque `claude`: se aplican al arrancar.
    pending_mode: Option<String>,
    pending_model: Option<String>,
    view: ConversationView,
    input: String,
    /// Texto de «Qué hacer en su lugar» de la tarjeta de permiso.
    deny: String,
    /// Respuestas en curso a la pregunta de Claude (`AskUserQuestion`) que está en pantalla.
    question: Option<Question>,
    /// Menú `@` (ficheros) o `/` (órdenes) del último frame, sobre el cuadro de escribir.
    popup: Option<Popup>,
    /// Inicio de la palabra cuyo menú se cerró con `Esc`: no vuelve a salir hasta otra palabra.
    popup_dismissed: Option<usize>,
    /// Ficheros del proyecto para `@` (`attach::project_files`), leídos en un hilo la primera vez.
    files: Option<Vec<String>>,
    files_rx: Option<mpsc::Receiver<Vec<String>>>,
    /// Cuándo acabó el último turno: la mascota celebra un rato (`mascot::DONE_FOR`).
    ended_at: Option<std::time::Instant>,
    /// Ediciones de ficheros que han acabado bien desde que se abrió el chat: el Lienzo recarga la página con cada una.
    pub edits: u64,
    /// Cuándo empezó el turno en curso: la línea de estado cuenta los segundos (`working_line`).
    busy_since: Option<std::time::Instant>,
    /// Lo que ha andado el muñeco por el suelo de «Píxel», en puntos, y cuándo dio el último paso (`pixel_ground`).
    walk: (f32, Option<std::time::Instant>),
    /// Skin con que se pintó el último frame.
    skin: crate::skins::Skin,
    /// Esfuerzo que enseña la pastilla: el de `effortLevel` en `~/.claude/settings.json` hasta que se elige otro.
    effort: String,
    /// Esfuerzo elegido en este chat: va como `--effort` al arrancar `claude`.
    effort_set: Option<String>,
    /// Hay que enviar `/effort` al proceso en marcha en cuanto no trabaje.
    effort_due: bool,
    /// Alto del cuadro de escribir de «Retro CRT» en el último frame, sin el relleno que lo sube hasta `SUN_H`.
    composer_h: f32,
    /// Ventana de `/usage`, `/config` o `/mcp`, si está abierta.
    modal: Option<LocalModal>,
    /// Índice desde el que los ítems que llegan son la salida de una orden de la ventana: no se pintan en la lista.
    silent_from: Option<usize>,
    /// Comandos `!` lanzados desde este chat; `bool`: si un `!-comando` ya se envió a Claude.
    runs: Vec<(bang::Run, bool)>,
    /// Imágenes y ficheros que irán con el próximo mensaje.
    attachments: Vec<Attachment>,
    /// Imágenes pegadas que se están codificando en un hilo (`attach::encode`).
    pasted: (mpsc::Sender<Read>, mpsc::Receiver<Read>),
    /// Imagen adjunta ampliada (clic en su miniatura): índice y textura a tamaño real.
    zoom: Option<(usize, egui::TextureHandle)>,
    /// Permiso en pantalla y desde cuándo: las teclas 1, 2 y 3 esperan `CARD_KEYS_DELAY`.
    card_shown: Option<(String, std::time::Instant)>,
    launch: Launch,
    /// La sesión no tiene transcript: el arranque usa `--session-id` y no `--resume`. Lo decide el historial.
    fresh: bool,
    /// `claude` arrancó alguna vez desde este panel: la sesión ya existe aunque `fresh` diga que no.
    started: bool,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// Dónde se pintó el botón de «Copiar rápido» en el último frame: la lista se abre encima.
    pub copy_button: egui::Rect,
    /// Pastillas «Autocompactar» y «Subagentes»: van en el siguiente arranque de `claude` (`launch_argv`).
    pub savings: Savings,
    /// «Respuestas visuales»: al arrancar, `claude` se entera de los bloques que pinta el chat (`context::VISUAL`).
    pub visual: bool,
    /// Formulario de «Compactar…» abierto, con las instrucciones que el usuario edita.
    compact_form: Option<String>,
    /// Tarjeta de sesión fría (`set_cold`): contexto en tokens, último texto de Claude y ficheros cambiados (relevo).
    cold: Option<(u64, String, Vec<String>)>,
    /// Relevo que Claude está escribiendo en una copia de la sesión (`relay::write`).
    relay: Option<crate::relay::Writing>,
    /// Por qué falló el último relevo; se quita al pedir otro o al cerrar la tarjeta.
    relay_error: Option<String>,
    /// Sesión base que había al pintar el último frame (`ChatInfo::base`).
    base: Option<String>,
    /// «Sigue hasta que…» (`mission_view.rs`).
    mission: mission_view::Missions,
    /// Las herramientas del Lienzo (`chat_lienzo.rs`).
    hands: chat_lienzo::Hands,
}

/// Lo que el panel enseña bajo el cuadro de escribir y no sale de `claude`: la cuenta (`Pane.account`) y el contexto de
/// la última petición (`CacheInfo.context` de la barra lateral).
#[derive(Default)]
pub struct ChatInfo<'a> {
    pub account: Option<&'a str>,
    pub context: Option<u64>,
    /// «Copiar rápido» acaba de copiar: su botón enseña ✓.
    pub copied: bool,
    /// Mensaje propuesto que se enseña sobre el cuadro de escribir (el más antiguo del panel) y cuántos hay.
    pub proposal: Option<(&'a crate::proposal::Proposal, usize)>,
    /// Sesión base con la caché viva, del mismo modelo, cuenta y carpeta, y su contexto (`App::base_for`): el relevo
    /// parte de una copia suya.
    pub base: Option<(&'a str, u64)>,
    /// La caché de esta sesión sigue viva.
    pub warm: bool,
    /// Modelo de la última petición (`CacheInfo.model`): da el precio de los costes mientras `claude` no ha dicho el suyo.
    pub model: &'a str,
    /// Sesión base de la carpeta y la cuenta, viva o no: para el interruptor de la ventana «Contexto».
    pub base_new: Option<crate::context_view::BaseNew<'a>>,
}

/// Icono de «Copiar rápido» dibujado con formas (la 📋 de la fuente de emojis parece una etiqueta): una tablilla con su
/// pinza o, durante `COPIED_FOR` tras copiar, una ✓. Va sobre un hueco del tamaño de un carácter.
fn paint_copy_icon(p: &egui::Painter, center: egui::Pos2, copied: bool, color: egui::Color32) {
    let h = SMALL;
    // Grosor y esquinas en proporción a la letra, como el resto del dibujo.
    let stroke = Stroke::new(0.14 * h, color);
    if copied {
        p.line(vec![center + vec2(-0.35 * h, 0.0), center + vec2(-0.1 * h, 0.3 * h), center + vec2(0.4 * h, -0.35 * h)], stroke);
    } else {
        let board = egui::Rect::from_center_size(center + vec2(0.0, 0.05 * h), vec2(0.7 * h, 0.9 * h));
        p.rect_stroke(board, 0.09 * h, stroke, egui::StrokeKind::Inside);
        p.rect_filled(egui::Rect::from_center_size(board.center_top(), vec2(0.35 * h, 0.2 * h)), 0.09 * h, color);
    }
}

/// Ayuda del botón de «Copiar rápido».
const COPY_TIP: &str = "Copiar rápido (Ctrl+Shift+Y)";

/// Modelos del menú de la pastilla del modelo (los alias que acepta `set_model`).
pub(crate) const MODELS: &[&str] = &["sonnet", "opus", "haiku", "fable", "default"];

/// Niveles de `--effort` de Claude Code, de menos a más.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// `effortLevel` de `~/.claude/settings.json`, o `""` si no está.
fn configured_effort() -> String {
    let path = std::env::home_dir().map(std::path::PathBuf::into_os_string).map(|h| std::path::PathBuf::from(h).join(".claude/settings.json"));
    let json = path.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&json).ok().and_then(|v| v["effortLevel"].as_str().map(String::from)).unwrap_or_default()
}

/// Atajos del chat, para la ventana «?».
const CHAT_KEYS: &[(&str, &str)] = &[
    ("Enter", "enviar"),
    ("Shift+Enter", "otra línea"),
    ("Esc", "cortar el turno"),
    ("Shift+Tab", "cambiar el modo de permisos"),
    ("↑ / ↓", "mensajes anteriores (con el cuadro vacío)"),
    ("Alt+↑ / Alt+↓", "saltar entre tus mensajes"),
    ("@", "adjuntar un fichero del proyecto"),
    ("/", "órdenes"),
    ("!orden", if cfg!(windows) { "comando de PowerShell (Claude no lo ve)" } else { "comando de fish (Claude no lo ve)" }),
    ("!-orden", "comando; al acabar, Claude recibe su salida"),
    ("Ctrl+V", "pegar una imagen o ficheros copiados"),
    ("1 / 2 / 3", "contestar un permiso"),
    ("Ctrl+Shift+J", "pasar a la consola"),
];

/// Ajustes de Claude Code: clave → valor.
type Settings = HashMap<String, String>;

/// Ventana de una orden que el chat resuelve sin la consola: `/usage`, `/config` o `/mcp`.
struct LocalModal {
    kind: &'static str,
    /// Lo que contestó Claude Code a la última orden de la ventana.
    text: String,
    /// Esperando la respuesta de Claude Code.
    waiting: bool,
    /// `/mcp`: la salida de `claude mcp list` (`Err` mientras se ejecuta).
    mcp: Option<Result<String, mpsc::Receiver<String>>>,
    /// `/mcp`: el servidor con `claude mcp login` en marcha y su salida, y lo que dijo el último que acabó.
    login: Option<(String, mpsc::Receiver<String>)>,
    login_msg: Option<String>,
    /// `/config`: las claves con sus valores posibles (`chat_state::config_options`), lo elegido para cada una y los
    /// valores actuales que hay en `~/.claude/settings.json` (`Err` mientras se lee).
    options: Vec<(String, Vec<String>)>,
    choice: HashMap<String, String>,
    current: Option<Result<Settings, mpsc::Receiver<Settings>>>,
}

/// Menú sobre el cuadro de escribir: la palabra que lo abrió (`@` o `/`, su tramo en bytes), lo que se puede elegir y
/// la fila elegida.
/// Elegir `item` en el menú `/` deja `input`: si es una orden de consola (el panel cambia a la consola) o de ventana
/// (`/usage`, `/config`, `/mcp`) y no hay nada más escrito, se envía ya en vez de pedir otro Enter. Con Codex (`acp`)
/// todas van al agente y nunca se envían solas. `/btw` espera su pregunta.
fn console_pick(acp: bool, input: &str, item: &str) -> bool {
    !acp && item != "btw" && input.trim() == format!("/{item}")
        && matches!(chat_state::slash(input), Some(chat_state::Slash::Console | chat_state::Slash::Modal(_)))
}

/// Tiempo máximo de `claude mcp list` (ventana `/mcp`): comprueba cada servidor y uno colgado lo dejaría esperando.
const MCP_LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Tiempo máximo de `claude mcp login`: espera a que el usuario acabe en el navegador.
const MCP_LOGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// `output_within` en un hilo: el canal recibe la salida al acabar y `wake` repinta.
fn output_in_thread(argv: Vec<String>, cwd: std::path::PathBuf, timeout: std::time::Duration, wake: impl Fn() + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(output_within(&argv, &cwd, timeout));
        wake();
    });
    rx
}

/// stdout y stderr de `argv` (en `cwd`, sin entrada). Si tarda más de `timeout`, lo corta (soltar `bang::Run` lo mata
/// con su grupo) y lo dice al final.
fn output_within(argv: &[String], cwd: &std::path::Path, timeout: std::time::Duration) -> String {
    let run = match bang::spawn_argv(argv, cwd, || {}) {
        Ok(run) => run,
        Err(e) => return format!("No se pudo ejecutar {}: {e}", argv.join(" ")),
    };
    let start = std::time::Instant::now();
    // ponytail: sondeo cada 50 ms, como `module_view::read_until`.
    while !run.done() && start.elapsed() < timeout {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let s = run.state.lock().map(|s| format!("{}{}", s.out, s.err)).unwrap_or_default();
    if run.done() { s } else { format!("{s}\nSin respuesta en {} s: cortado.", timeout.as_secs()) }
}

struct Popup {
    kind: char,
    range: std::ops::Range<usize>,
    items: Vec<String>,
    /// Nota a la derecha de cada fila: «consola» o «chat» en las órdenes `/`.
    notes: Vec<&'static str>,
    sel: usize,
}

/// Órdenes del menú `/` antes del primer `init`, cuando aún no se saben las de la sesión.
const DEFAULT_COMMANDS: &[&str] = &["compact", "clear", "context", "cost", "init", "review", "model", "plan"];

/// Filas del menú `@` o `/`.
const POPUP_ROWS: usize = 10;
/// Ficheros del proyecto que lee el menú `@` como mucho.
const PROJECT_FILES_MAX: usize = 20_000;

/// Un adjunto del próximo mensaje: una imagen pegada (su PNG y la miniatura) o un fichero arrastrado.
enum Attachment {
    Image { data: Vec<u8>, media_type: &'static str, thumb: egui::TextureHandle },
    File(PathBuf),
}

/// Alto con que se pinta la miniatura de un adjunto, en puntos.
const THUMB_SHOWN: f32 = 48.0;

/// Lado del botón de enviar o detener, dentro del cuadro de escribir.
const SEND_BUTTON: f32 = 22.0;

/// «Retro CRT»: el sol mide `SUN_SCALE` veces el que llevaba la barra inferior (radio `SUN_BASE`). Ocupa una columna a
/// la derecha del cuadro de escribir, con su rótulo debajo.
const SUN_BASE: f32 = 14.0;
const SUN_SCALE: f32 = 3.0;
const SUN_R: f32 = SUN_BASE * SUN_SCALE;
const SUN_COL: f32 = SUN_R * 2.0 + S3;
/// Alto del sol con su rótulo y el espacio entre ambos: el cuadro de escribir de «Retro CRT» no baja de aquí.
const SUN_H: f32 = SUN_R * 2.0 + S1 + SMALL * 1.5;
/// Ancho mínimo que el sol deja al cuadro de escribir de «Retro CRT» (unas 25 letras): en un panel más estrecho no se pinta.
const SUN_MIN_INPUT: f32 = TEXT * 15.0;
/// «Retro CRT»: marco del monitor alrededor del chat (grosor, separación del borde del panel y radio de sus esquinas).
const BEZEL: f32 = 4.0;
const BEZEL_INSET: f32 = BEZEL / 2.0;
const BEZEL_RADIUS: f32 = 14.0;

/// Ancho máximo de la ventana de `/config`, `/mcp` y `/usage` (después se queda en el 90 %).
const MODAL_MAX_W: f32 = S2 * 80.0;
/// Ancho del campo de texto de un ajuste sin opciones en la ventana de `/config`.
const CONFIG_FIELD_W: f32 = S2 * 20.0;
/// Ancho máximo del menú `@`/`/` sobre el cuadro de escribir.
const POPUP_MAX_W: f32 = S2 * 60.0;

/// Fila de un menú de «Píxel» (`pixel_item`): ancho del muñeco, ancho mínimo y alto.
const PIXEL_ITEM_SPRITE: f32 = 52.0;
const PIXEL_ITEM_MIN_W: f32 = 170.0;
const PIXEL_ITEM_H: f32 = 34.0;

/// Porcentaje del contexto del modelo que ocupan `tokens`.
fn context_pct(tokens: u64) -> u64 {
    tokens * 100 / crate::app::CONTEXT_MAX
}

/// `▓▓░░░ 41%`: `cells` celdas, llenas en proporción a `pct`.
fn ctx_meter(pct: u64, cells: usize) -> String {
    let on = ((pct.min(100) as usize * cells + 50) / 100).min(cells);
    format!("{}{} {pct}%", "▓".repeat(on), "░".repeat(cells - on))
}

/// Tabla de atajos del chat (`CHAT_KEYS`), para la ventana «?».
fn keys_grid(ui: &mut egui::Ui, pal: &Palette) {
    egui::Grid::new("atajos-chat").num_columns(2).spacing(vec2(S3, S1)).show(ui, |ui| {
        for (k, d) in CHAT_KEYS {
            ui.label(RichText::new(*k).monospace().color(pal.claude));
            ui.label(*d);
            ui.end_row();
        }
    });
}

/// Menú de «Píxel»: fondo morado oscuro y borde de 3 px, como las cajas del boceto.
fn pixel_popup<R>(r: &egui::Response, add: impl FnOnce(&mut egui::Ui) -> R) -> Option<R> {
    use crate::conversation_view::pix;
    let frame = Frame::NONE.fill(pix::CLAUDE_BG).stroke(Stroke::new(crate::skins::PIXEL_BORDER, pix::USER_BORDER)).shadow(egui::Shadow { offset: [4, 4], blur: 0, spread: 0, color: pix::SHADOW }).inner_margin(S2 as i8);
    let theme = Theme::default();
    let c = crate::skins::chrome(pix::skin(), &theme, &crate::themes::palette(&theme));
    let add = |ui: &mut egui::Ui| {
        crate::sidebar::fixed_visuals(ui.visuals_mut(), &c);
        add(ui)
    };
    egui::Popup::menu(r).frame(frame).show(add).map(|i| i.inner)
}

/// Fila de un menú de «Píxel»: el muñeco de `(modelo, esfuerzo)` y el texto en letra de píxeles. El muñeco se mueve
/// (el menú pide redibujar mientras está abierto).
fn pixel_item(ui: &mut egui::Ui, text: &str, selected: bool, character: (&str, &str), fg: egui::Color32) -> egui::Response {
    use crate::conversation_view::pix;
    let s = crate::skins::PIXEL_PX;
    let sprite = PIXEL_ITEM_SPRITE;
    let w = (sprite + crate::pixel_font::width(text, s) + S2 * 2.0).max(PIXEL_ITEM_MIN_W);
    let h = (crate::mascot::height(character.0, character.1, 2.0) + S2).max(PIXEL_ITEM_H);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 0.0, pix::PIN_BG);
    }
    let pose = if resp.hovered() { crate::mascot::Pose::Thinking } else { crate::mascot::Pose::Idle };
    let at = egui::Rect::from_min_size(rect.min + vec2(0.0, S1), vec2(sprite, rect.height() - S2));
    crate::mascot::paint_character(ui.painter(), at, character.0, character.1, pose, ui.input(|i| i.time));
    let color = if selected { pix::USER_BORDER } else { fg };
    crate::pixel_font::paint(ui.painter(), egui::pos2(rect.left() + S2 + sprite, rect.center().y - crate::pixel_font::height(s) / 2.0), text, s, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Alto de las pastillas de «Píxel» y sitio de su icono, a la izquierda del texto.
const PILL_H: f32 = 26.0;
const PILL_ICON: f32 = 22.0;

/// Pastilla de «Píxel»: un botón pequeño (`pixel_art::button_box`) con lo que `icon` pinte en su hueco (el centro que recibe)
/// y el texto en letra de píxeles.
fn icon_pill(ui: &mut egui::Ui, text: &str, (border, fg, fill): (egui::Color32, egui::Color32, egui::Color32), icon: impl FnOnce(&mut crate::pixel_art::Canvas, egui::Pos2)) -> egui::Response {
    if crate::conversation_view::pix::flat() {
        // «Píxel»: solo el texto.
        return flat_pill(ui, text, border, fg, fill, None);
    }
    let w = PILL_ICON + pixel_pill_w(text);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, PILL_H), egui::Sense::click());
    let face = crate::pixel_art::button_box(ui.painter(), rect, fill, border, &resp, true);
    let mut c = crate::pixel_art::Canvas::default();
    icon(&mut c, egui::pos2(face.left() + PILL_ICON / 2.0 + 1.0, face.center().y));
    c.paint(ui.painter());
    let shadow = (fg == egui::Color32::WHITE).then(|| crate::pixel_art::fill_shadow(fill)).flatten();
    crate::pixel_art::text_in(ui.painter(), face, face.left() + PILL_ICON + S1, text, fg, shadow);
    resp
}

/// Pastilla lisa de «Píxel»: una caja de borde fino con el texto en letra de píxeles y, delante, el muñeco de `(modelo, esfuerzo)`.
fn flat_pill(ui: &mut egui::Ui, text: &str, border: egui::Color32, fg: egui::Color32, fill: egui::Color32, character: Option<(&str, &str)>) -> egui::Response {
    const SPRITE: f32 = 30.0;
    let s = crate::skins::PIXEL_PX;
    let sprite = if character.is_some() { SPRITE } else { 0.0 };
    let size = vec2(sprite + crate::pixel_font::width(text, s) + S2 * 2.0, crate::pixel_font::height(s) + S2);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    crate::pixel_art::button_box(ui.painter(), rect, fill, border, &resp, true);
    if let Some((model, effort)) = character {
        // `t = 0`: aquí el muñeco no se mueve, para no redibujar sin parar.
        let at = egui::Rect::from_min_size(rect.min + vec2(S1, 2.0), vec2(SPRITE, rect.height() - 4.0));
        crate::mascot::paint_character(ui.painter(), at, model, effort, crate::mascot::Pose::Idle, 0.0);
    }
    let x = rect.left() + if sprite > 0.0 { S1 + sprite } else { S2 };
    crate::pixel_font::paint(ui.painter(), egui::pos2(x, rect.top() + S1 - LINE), text, s, fg);
    resp
}

/// Pastilla de «Píxel»: texto en letra de píxeles dentro de un botón pequeño. Tiene clic.
fn pixel_pill(ui: &mut egui::Ui, text: &str, border: egui::Color32, fg: egui::Color32, fill: egui::Color32) -> egui::Response {
    if crate::conversation_view::pix::flat() {
        return flat_pill(ui, text, border, fg, fill, None).on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(pixel_pill_w(text), PILL_H), egui::Sense::click());
    let face = crate::pixel_art::button_box(ui.painter(), rect, fill, border, &resp, true);
    crate::pixel_art::text_in(ui.painter(), face, rect.left() + S2 + 1.0, text, fg, None);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Ancho de la pastilla `pixel_pill` con `text`.
fn pixel_pill_w(text: &str) -> f32 {
    crate::pixel_font::width(text, crate::skins::PIXEL_PX) + S2 * 2.0 + 2.0
}

/// Pastilla del contexto usado: un corazón y una barra de vida de bloques, los dos del color de `context_color`, y la cifra.
fn context_pill(ui: &mut egui::Ui, tokens: u64) -> egui::Response {
    use crate::conversation_view::pix;
    use crate::pixel_art as art;
    const BAR: Vec2 = vec2(82.0, 12.0);
    let (label, high) = context_label(tokens);
    if pix::flat() {
        let border = if high { pix::AMBER } else { pix::tool_border() };
        return pixel_pill(ui, &label.to_uppercase(), border, pix::dim(), pix::TOOL_BG);
    }
    let text = label.trim_start_matches("ctx ").to_uppercase();
    let color = art::context_color(tokens);
    let w = PILL_ICON + BAR.x + pixel_pill_w(&text);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, PILL_H), egui::Sense::click());
    let face = art::button_box(ui.painter(), rect, pix::TOOL_BG, art::blend(pix::tool_border(), color, 0.35), &resp, true);
    let mut c = art::Canvas::default();
    art::icon(&mut c, egui::pos2(face.left() + PILL_ICON / 2.0 + 1.0, face.center().y), art::HEART, color);
    let at = egui::pos2(face.left() + PILL_ICON + 1.0, face.center().y - BAR.y / 2.0);
    art::bar(&mut c, at, BAR, 10, tokens as f32 / crate::app::CONTEXT_MAX as f32, color);
    c.paint(ui.painter());
    art::text_in(ui.painter(), face, at.x + BAR.x + S2, &text, pix::TEXT, None);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Botón de «Copiar rápido» de «Píxel»: del tamaño de la pastilla «?», con una tablilla o, tras copiar, una ✓.
fn pixel_copy(ui: &mut egui::Ui, copied: bool, fg: egui::Color32) -> egui::Response {
    use crate::conversation_view::pix;
    let h = if pix::flat() { crate::pixel_font::height(crate::skins::PIXEL_PX) + S2 } else { PILL_H };
    let (rect, resp) = ui.allocate_exact_size(vec2(pixel_pill_w("?"), h), egui::Sense::click());
    let face = crate::pixel_art::button_box(ui.painter(), rect, pix::TOOL_BG, pix::tool_border(), &resp, true);
    let mut c = crate::pixel_art::Canvas::default();
    let (sprite, color) = if copied { (crate::pixel_art::CHECK, pix::GOOD) } else { (crate::pixel_art::CLIPBOARD, fg) };
    if pix::flat() {
        let at = (face.center() - crate::pixel_art::sprite_size(sprite) / 2.0).round();
        c.sprite(at, crate::pixel_art::P, sprite, |b| matches!(b, b'#' | b'o').then_some(color));
    } else {
        crate::pixel_art::icon(&mut c, face.center(), sprite, color);
    }
    c.paint(ui.painter());
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Botón cuadrado del cuadro de escribir, dibujado con formas (las fuentes de egui no tienen flechas ni `■`):
/// `stop` es un cuadrado relleno; si no, un triángulo de enviar. Sin `enabled`, se pinta apagado.
fn send_button(ui: &mut egui::Ui, pal: &Palette, stop: bool, enabled: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(SEND_BUTTON), egui::Sense::click());
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let color = match (stop, enabled) {
        (_, false) => pal.weak.gamma_multiply(0.5),
        (true, _) => pal.alert,
        (false, _) => pal.claude,
    };
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, RADIUS, color.gamma_multiply(0.15));
    }
    ui.painter().rect_stroke(rect, RADIUS, Stroke::new(LINE, color), egui::StrokeKind::Inside);
    let c = rect.center();
    if stop {
        ui.painter().rect_filled(egui::Rect::from_center_size(c, Vec2::splat(S2)), RADIUS / 4.0, color);
    } else {
        let s = S1 + LINE;
        let tip = vec![egui::pos2(c.x - s * 0.6, c.y - s), egui::pos2(c.x + s, c.y), egui::pos2(c.x - s * 0.6, c.y + s)];
        ui.painter().add(egui::Shape::convex_polygon(tip, color, Stroke::NONE));
    }
    resp
}

/// Un mensaje que aún no ha leído Claude, sobre el cuadro de escribir: una línea y, en «Píxel», en un globo a trazos (en
/// «Cosmic», en una caja).
fn waiting_row(ui: &mut egui::Ui, look: &Look, add: impl FnOnce(&mut egui::Ui)) {
    use crate::conversation_view::pix;
    if !look.skin.is_pixel() {
        ui.horizontal(add);
        return;
    }
    if look.skin != Skin::Cosmic {
        let fill = crate::pixel_art::blend(rgb(look.user_bg), rgb(look.bg), 0.55);
        crate::conversation_view::balloon(ui, Balloon::Unread, (fill, pix::USER_BORDER), Tail::None, |ui| {
            // Hasta donde llega el cuadro de escribir, que deja sitio a su sombra.
            ui.set_width(ui.available_width() - crate::skins::PIXEL_SHADOW);
            ui.horizontal(add);
        });
        ui.add_space(S1 + 2.0);
        return;
    }
    let bg = ui.painter().add(egui::Shape::Noop);
    let r = Frame::NONE.inner_margin(Margin::symmetric(S3 as i8, S2 as i8)).show(ui, |ui| ui.horizontal(add));
    ui.painter().set(bg, crate::skins::pixel_box(r.response.rect, pix::TOOL_BG, crate::pixel_art::blend(pix::tool_border(), pix::AMBER, 0.45), true));
    ui.add_space(crate::skins::PIXEL_SHADOW);
}

/// Color de los enlaces en «Píxel»: el del tema puede ser oscuro.
const LINK: egui::Color32 = egui::Color32::from_rgb(0x8f, 0xc7, 0xff);
/// Suelo de «Cosmic»: un tercio del alto del panel desde el que se pinta, puntos por segundo que anda el muñeco y cuánto tarda
/// en dormirse sentado (se ve en el siguiente redibujo; no pide ninguno).
const GROUND_MIN_H: f32 = 110.0;
/// Píxel del muñeco en el suelo y lo que baja la hierba bajo sus pies, hasta el cuadro de escribir.
const GROUND_SCALE: f32 = 2.0;
const TURF: f32 = 12.0;
const WALK_SPEED: f32 = 34.0;
const NAP_AFTER: std::time::Duration = std::time::Duration::from_secs(300);

/// Dónde está quien ha andado `walked` puntos yendo y viniendo por un tramo de `len`, y si mira hacia la izquierda.
fn walk_at(walked: f32, len: f32) -> (f32, bool) {
    let m = walked % (len * 2.0);
    if m < len { (m, false) } else { (len * 2.0 - m, true) }
}

pub fn input_id(pane: PaneId) -> egui::Id {
    egui::Id::unique(("chat-escribir", pane))
}

impl ChatPane {
    /// Lee el historial de `session` en un hilo; el proceso `claude` arranca al enviar el primer mensaje.
    /// Si la sesión no tiene transcript (nueva, o un chat restaurado en el que no se llegó a escribir), arranca con
    /// `--session-id`.
    /// Con Codex no se lee nada: el historial llega por `session/load` al arrancar el agente (`load`).
    pub fn new(session: String, title: String, launch: Launch, wake: impl Fn() + Send + Sync + 'static) -> ChatPane {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let w = wake.clone();
        let acp = launch.agent == stats::Agent::Codex;
        ChatPane {
            history: (!acp).then(|| chat::load_history(launch.fork.clone().unwrap_or_else(|| session.clone()), move || w())),
            view: {
                let mut v = ConversationView::detached(session.clone(), title);
                // Las cabeceras de las respuestas dicen el agente («CODEX»); con Codex, `close_turn` no toca nada: el
                // motor ACP ya da la respuesta al acabar el turno.
                v.agent = Some(launch.agent);
                v.cwd = Some(launch.cwd.clone());
                let w = wake.clone();
                v.images.get_mut().wake = Some(std::sync::Arc::new(move || w()));
                v
            },
            state: {
                let mut s = ChatState::new(session);
                s.acp = acp;
                s
            },
            notice: None,
            engine: None,
            reader: None,
            outbox: vec![],
            steer_box: vec![],
            asks: HashMap::new(),
            ask_box: vec![],
            activity: Default::default(),
            context_window: None,
            base_copy: None,
            pending_mode: None,
            pending_model: None,
            input: String::new(),
            deny: String::new(),
            question: None,
            popup: None,
            popup_dismissed: None,
            runs: vec![],
            modal: None,
            silent_from: None,
            ended_at: None,
            edits: 0,
            busy_since: None,
            walk: (0.0, None),
            skin: crate::skins::Skin::Clasico,
            // El esfuerzo es de Claude Code: un chat de Codex no lo lleva (ni en su muñeco).
            effort: if acp { String::new() } else { configured_effort() },
            effort_set: None,
            effort_due: false,
            composer_h: 0.0,
            files: None,
            files_rx: None,
            attachments: vec![],
            pasted: mpsc::channel(),
            zoom: None,
            card_shown: None,
            launch,
            fresh: false,
            started: false,
            wake,
            copy_button: egui::Rect::NOTHING,
            savings: Savings::default(),
            visual: true,
            compact_form: None,
            cold: None,
            relay: None,
            relay_error: None,
            base: None,
            mission: Default::default(),
            hands: Default::default(),
        }
    }

    /// Enseña la tarjeta de sesión fría sobre el cuadro de escribir: la caché de esta sesión caducó y reanudarla
    /// reescribe `context` tokens. Para el relevo: `last_reply`, el último texto de Claude (`sessions::Session::preview`),
    /// y `files`, los ficheros cambiados en la sesión (`changes.rs`).
    pub fn set_cold(&mut self, context: u64, last_reply: String, files: Vec<String>) {
        self.cold = Some((context, last_reply, files));
    }

    /// Modelo con el que se calculan los costes: el del proceso o, sin él (antes de arrancar), el de la última petición.
    fn cost_model(&self, info: &ChatInfo) -> String {
        if self.state.model.is_empty() { info.model.to_string() } else { self.state.model.clone() }
    }

    /// Abre el formulario de «Compactar…» con las instrucciones por defecto (`chat_state::COMPACT_DEFAULT`).
    pub fn open_compact(&mut self) {
        self.compact_form.get_or_insert_with(|| chat_state::COMPACT_DEFAULT.to_string());
    }

    /// «Sesión nueva con relevo»: el panel pasa a una sesión nueva (`--session-id`) y deja en el cuadro de escribir el
    /// borrador del relevo (`chat_state::relay_draft`) para editarlo y enviarlo. No llama al modelo.
    fn relay(&mut self, last_reply: &str, files: &[String], out: &mut Vec<ChatAction>) {
        self.relay_to(chat_state::relay_draft(last_reply, files), None, out);
    }

    /// El relevo se puede pedir: un chat de Claude con sesión, sin turno ni tareas en marcha y sin otro relevo a medias.
    fn can_relay(&self) -> bool {
        !self.acp() && !self.mission_open() && self.session_exists() && !self.state.busy && self.activity.tasks_running() == 0 && self.state.queue.is_empty() && self.history.is_none() && self.relay.is_none()
    }

    /// La ayuda de «relevo»: lo que hace y cuándo se paga, o por qué hay que esperar.
    fn relay_tip(&self, info: &ChatInfo) -> String {
        match self.activity.tasks_running() {
            _ if self.mission_open() => "Hay una misión sin acabar en este chat. Termínala antes".into(),
            0 => relay_tip(&self.cost_model(info), info),
            1 => "Hay una tarea en segundo plano y el relevo la cortaría. Espera a que acabe o párala en «En marcha»".into(),
            n => format!("Hay {n} tareas en segundo plano y el relevo las cortaría. Espera a que acaben o páralas en «En marcha»"),
        }
    }

    /// Pastilla «relevo»: Claude escribe el prompt en una copia de la sesión (`relay::write`). Al acabar, `poll` abre la
    /// sesión nueva con él en el cuadro de escribir. No envía nada.
    fn start_relay(&mut self, model: &str) {
        if !self.can_relay() {
            return;
        }
        self.relay_error = None;
        let copy = Launch { fork: Some(self.state.session.clone()), ..self.launch.clone() };
        let Some((program, mut argv)) = launch_argv(&copy, &crate::sidebar::new_session_id(), false, self.effort_set.as_deref(), &self.savings) else {
            self.relay_error = Some("La sesión no tiene un id válido".into());
            return;
        };
        argv.extend(crate::relay::extra_args(model));
        let w = self.wake.clone();
        self.relay = Some(crate::relay::write(program, argv, self.launch.env.clone(), self.launch.cwd.clone(), crate::relay::log_path(), move || w()));
    }

    /// El panel pasa a una sesión nueva con `draft` en el cuadro de escribir, delante de lo que hubiera escrito. Con
    /// `base`, la sesión nueva es una copia de esa sesión.
    fn relay_to(&mut self, draft: String, base: Option<String>, out: &mut Vec<ChatAction>) {
        let id = crate::sidebar::new_session_id();
        if id.is_empty() {
            self.relay_error = Some("Sin id para la sesión nueva".into());
            return;
        }
        self.engine_gone("El chat ha pasado a otra sesión", out);
        // Lo permitido «en esta sesión» era de la otra.
        self.hands = Default::default();
        // La caché de la base es de su modelo, que es el de esta sesión.
        let model = std::mem::take(&mut self.state.model);
        // El modo también se conserva. Sin saberlo (sesión reabierta en la que aún no se ha escrito), el que pide permiso:
        // ni la sesión nueva ni la copia de la base pasan solas a uno con más permisos.
        let mode = Some(std::mem::take(&mut self.state.mode)).filter(|m| !m.is_empty()).unwrap_or_else(|| "default".to_string());
        self.state = ChatState::new(id.clone());
        self.set_mode(&mode);
        if !model.is_empty() {
            self.set_model(&model);
        }
        self.view.clear();
        self.view.margin.clear();
        self.view.set_session(id.clone());
        self.reader = None;
        self.started = false;
        let w = self.wake.clone();
        self.history = Some(chat::load_history(base.clone().unwrap_or_else(|| id.clone()), move || w()));
        self.launch.fork = base;
        // El texto lo escribe el modelo: con una frase fija delante nunca empieza por `!` ni `/`, que ejecutan órdenes.
        let draft = format!("{RELAY_HEAD}\n\n{draft}");
        self.input = if self.input.trim().is_empty() { draft } else { format!("{draft}\n\n{}", self.input) };
        out.push(ChatAction::Linked(id));
    }

    /// Envía `/compact <instrucciones>` (o lo encola con un turno en marcha) y arranca `claude` si hace falta.
    fn compact(&mut self, instructions: &str, out: &mut Vec<ChatAction>) {
        if let Some(e) = self.state.compact(instructions) {
            self.apply(e, out);
        }
        self.view.pending.clone_from(&self.state.pending);
    }

    /// Tarjetas de ahorro sobre el cuadro de escribir: la de sesión fría (`set_cold`) y el formulario de «Compactar…».
    fn savings_cards(&mut self, ui: &mut egui::Ui, (theme, pal, look): (&Theme, &Palette, &Look), info: &ChatInfo, out: &mut Vec<ChatAction>) {
        let color = match look.skin {
            Skin::Retro => rgb(look.accent),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => rgb(crate::skins::chrome(Skin::Pixel, theme, pal).wait),
            _ => pal.wait,
        };
        let model = self.cost_model(info);
        if let Some((ctx, last_reply, files)) = self.cold.clone() {
            #[derive(PartialEq)]
            enum Pick { Compact, Relay, Resume }
            let pick = card(ui, (theme, pal, look), color, |ui| {
                ui.set_min_width(ui.available_width());
                card_title(ui, look, "Sesión fría", color);
                ui.add(Label::new(RichText::new(cold_text(&model, ctx)).size(SMALL).color(pal.weak)).wrap());
                ui.add_space(S1);
                let mut pick = None;
                ui.horizontal_wrapped(|ui| {
                    if button(ui, look, "Compactar al entrar", true).clicked() {
                        pick = Some(Pick::Compact);
                    }
                    if button(ui, look, "Sesión nueva con relevo", true).clicked() {
                        pick = Some(Pick::Relay);
                    }
                    if button(ui, look, "Reanudar", true).clicked() {
                        pick = Some(Pick::Resume);
                    }
                });
                pick
            });
            if let Some(p) = pick {
                self.cold = None;
                match p {
                    Pick::Compact => self.compact(chat_state::COMPACT_DEFAULT, out),
                    Pick::Relay => self.relay(&last_reply, &files, out),
                    Pick::Resume => {}
                }
            }
            ui.add_space(S1);
        }
        if self.relay.is_some() || self.relay_error.is_some() {
            let close = card(ui, (theme, pal, look), color, |ui| {
                ui.set_min_width(ui.available_width());
                card_title(ui, look, "Relevo", color);
                let text = self.relay_error.as_deref().unwrap_or("Claude escribe el relevo en una copia de la sesión. Después lo revisas en una sesión nueva: no se envía nada.");
                ui.add(Label::new(RichText::new(text).size(SMALL).color(pal.weak)).wrap());
                ui.add_space(S1);
                button(ui, look, if self.relay.is_some() { "Cancelar" } else { "Cerrar" }, true).clicked()
            });
            if close {
                (self.relay, self.relay_error) = (None, None);
            }
            ui.add_space(S1);
        }
        let Some(mut text) = self.compact_form.take() else { return };
        let (mut send, mut cancel) = (false, false);
        card(ui, (theme, pal, look), color, |ui| {
            ui.set_min_width(ui.available_width());
            card_title(ui, look, "Compactar la conversación", color);
            let costs = info.context.and_then(|c| crate::savings::price(&model).map(|p| crate::savings::compact_estimate(c, p)));
            let costs = match costs {
                Some(c) => format!("Ahora {} · con la caché caducada {}. ", crate::savings::approx(c.warm), crate::savings::approx(c.cold)),
                None => String::new(),
            };
            let note = format!("{costs}Compactar pierde detalle: revisa las instrucciones antes de enviar.");
            ui.add(Label::new(RichText::new(note).size(SMALL).color(pal.weak)).wrap());
            ui.add(TextEdit::multiline(&mut text).desired_rows(2).desired_width(f32::INFINITY).hint_text("Qué conservar al compactar"));
            ui.add_space(S1);
            ui.horizontal_wrapped(|ui| {
                send = button(ui, look, "Compactar", true).clicked();
                cancel = button(ui, look, "Cancelar", true).clicked();
            });
        });
        if send {
            self.compact(&text, out);
        } else if !cancel {
            self.compact_form = Some(text);
        }
        ui.add_space(S1);
    }

    /// La sesión tiene transcript, o ya se le envió un mensaje: se puede reanudar con `--resume`. Con `claude` en marcha y
    /// sin mensajes (una pregunta al margen, la ventana «Contexto») aún no lo tiene. Con Codex, la sesión existe en cuanto
    /// el agente le dio un id.
    pub fn session_exists(&self) -> bool {
        // Una bifurcación sin mensajes no tiene sesión propia: el historial es el de la original.
        if self.acp() { !self.state.session.is_empty() } else { !self.fresh && self.launch.fork.is_none() }
    }

    pub fn agent(&self) -> stats::Agent {
        self.launch.agent
    }

    /// El chat habla con un agente ACP (Codex) y no con Claude Code.
    fn acp(&self) -> bool {
        self.launch.agent == stats::Agent::Codex
    }

    /// Nombre del agente para los textos del chat.
    fn agent_name(&self) -> &'static str {
        if self.acp() { "Codex" } else { "Claude" }
    }

    /// Con Codex y una sesión que ya existe, arranca el agente para que traiga la conversación (`session/load`): el
    /// chat no tiene otro sitio de donde leerla. Con Claude no hace nada (el historial sale del transcript).
    pub fn load(&mut self) -> Vec<ChatAction> {
        let mut out = vec![];
        if self.acp() && !self.state.session.is_empty() {
            self.start(&mut out);
        }
        out
    }

    /// Pasa al modo siguiente (`Shift+Tab` o clic en su pastilla): con Claude, `next_mode`; con un agente ACP, el que
    /// sigue entre los que ofrece (sin proceso aún no se saben y no hace nada).
    fn cycle_mode(&mut self) {
        let next = if self.acp() {
            next_choice(&self.engine.as_ref().map(|e| e.choices().0).unwrap_or_default(), &self.state.mode)
        } else {
            Some(next_mode(&self.state.mode).to_string())
        };
        if let Some(m) = next {
            self.set_mode(&m);
        }
    }

    /// Modelos del menú de la pastilla del modelo: `(id, nombre)`. Con Claude, `MODELS`; con un agente ACP, los que
    /// ofrece (sin proceso aún, ninguno).
    fn model_choices(&self) -> Vec<(String, String)> {
        if self.acp() {
            self.engine.as_ref().map(|e| e.choices().1).unwrap_or_default().into_iter().map(|c| (c.id, c.name)).collect()
        } else {
            MODELS.iter().map(|m| (m.to_string(), m.to_string())).collect()
        }
    }

    /// Cambia el modo de permisos. Con `claude` vivo, Claude lo confirma con `Event::Mode`; sin él, se aplica al
    /// arrancar.
    pub fn set_mode(&mut self, mode: &str) {
        match self.engine.as_mut() {
            Some(e) => {
                let _ = e.set_mode(mode);
            }
            None => {
                self.pending_mode = Some(mode.to_string());
                self.state.mode = mode.to_string();
            }
        }
    }

    /// Cambia el esfuerzo (`/effort`). Sin proceso va como `--effort` al arrancar; con él, se envía en cuanto no
    /// trabaje (en `poll`).
    pub fn set_effort(&mut self, effort: &str, out: &mut Vec<ChatAction>) {
        self.effort = effort.to_string();
        self.effort_set = Some(effort.to_string());
        self.effort_due = self.engine.is_some();
        if self.effort_due && self.send_silent(&format!("/effort {effort}"), out) {
            self.effort_due = false;
        }
    }

    /// Modo de permisos con que arranca una sesión nueva (`Launch::mode`). Antes del primer arranque.
    pub fn set_launch_mode(&mut self, mode: &'static str) {
        self.launch.mode = mode;
        self.state.mode = mode.to_string();
    }

    /// Pone el modo `auto` antes de un mensaje que llega del móvil (allí no se pueden aprobar permisos). Con `claude`
    /// vivo lo cambia `set_permission_mode`, que va por stdin antes que el mensaje; sin él, se aplica al arrancar.
    /// Devuelve `false` con un agente ACP, que tiene sus propios modos: no se toca.
    pub fn ensure_auto(&mut self) -> bool {
        if self.acp() {
            return false;
        }
        if self.state.mode != "auto" {
            self.set_mode("auto");
        }
        true
    }

    pub fn set_model(&mut self, model: &str) {
        match self.engine.as_mut() {
            Some(e) => {
                let _ = e.set_model(model);
            }
            None => self.pending_model = Some(model.to_string()),
        }
        // `set_model` no se confirma con un evento: la pastilla cambia ya y el `init` del turno siguiente trae el nombre completo.
        self.state.model = model.to_string();
    }

    /// Cierra el proceso `claude`; el canal avisa cuando ha salido. `None` si no había ninguno.
    pub fn close(self) -> Option<mpsc::Receiver<()>> {
        self.engine.map(Engine::close)
    }

    /// Corta el turno en curso. `false` si no había ninguno.
    pub fn interrupt(&mut self) -> bool {
        if self.mission_interrupted() {
            return true;
        }
        match self.engine.as_mut() {
            Some(e) if self.state.busy => e.interrupt().is_ok(),
            _ => false,
        }
    }

    /// Aplica lo que llegó del historial y del motor.
    pub fn poll(&mut self) -> Vec<ChatAction> {
        let mut out = vec![];
        if let Some(rx) = &self.history
            && let Ok((update, reader)) = rx.try_recv()
        {
            self.history = None;
            self.fresh = update.agent.is_none();
            self.state.load_history(&update);
            self.view.push(update);
            // Una orden de ventana enviada antes de llegar el historial oculta desde aquí, no desde el principio.
            if self.silent_from.is_some() {
                self.silent_from = Some(self.view.item_count());
            }
            // El historial es de turnos ya acabados: su último texto es la respuesta, como al llegar `TurnEnd`.
            self.view.close_turn();
            self.reader = Some(reader);
            if !self.outbox.is_empty() || !self.ask_box.is_empty() {
                self.start(&mut out);
            }
        }
        // Con un turno o una tarea en marcha el relevo espera: abrir la sesión nueva los cortaría.
        if !self.state.busy
            && self.activity.tasks_running() == 0
            && let Some(r) = self.relay.as_ref().and_then(|w| w.rx.try_recv().ok())
        {
            self.relay = None;
            match r {
                Ok(text) => {
                    let base = self.base.clone();
                    self.relay_to(text, base, &mut out);
                }
                Err(e) => self.relay_error = Some(e),
            }
        }
        self.activity_poll(&mut out);
        let (mut effects, mut ended) = (vec![], false);
        while let Some(e) = self.engine.as_ref().and_then(Engine::try_recv) {
            if self.lienzo_event(&e, &mut out) {
                continue;
            }
            match &e {
                Event::Exited { .. } => self.engine_gone("Claude Code se ha cerrado", &mut out),
                Event::Control { id, error, data } => {
                    if let Some(ask) = self.asks.remove(id) {
                        self.answered_ask(ask, error.clone().map_or_else(|| Ok(data.clone()), Err), &mut out);
                    }
                }
                Event::Task(v) => self.activity_event(v),
                Event::Pushed(what) => self.activity_pushed(what.clone()),
                _ => {}
            }
            self.mission_event(&e);
            ended |= matches!(e, Event::TurnEnd { .. } | Event::Exited { .. });
            effects.extend(self.state.on_event(e));
        }
        for e in effects {
            self.apply(e, &mut out);
        }
        self.lienzo_poll(&mut out);
        // El último texto del turno pasa a respuesta (`conversation::close_turn`), como en la vista «Conversación».
        if ended {
            self.activity.turn_ended(std::time::Instant::now());
            self.view.close_turn();
            self.ended_at = Some(std::time::Instant::now());
            if self.acp() {
                out.push(ChatAction::Turn(false));
            }
        }
        // La salida de una orden de la ventana no se pinta en la lista: va a la ventana.
        if let Some(from) = self.silent_from {
            let text: Vec<String> = (from..self.view.item_count()).filter_map(|i| self.view.item_text(i).map(String::from)).collect();
            for i in from..self.view.item_count() {
                self.view.hide(i);
            }
            if let Some(m) = self.modal.as_mut() {
                m.text = text.join("\n\n");
            }
            if ended {
                self.silent_from = None;
                if let Some(m) = self.modal.as_mut() {
                    m.waiting = false;
                    if m.kind == "config" && m.options.is_empty() {
                        m.options = chat_state::config_options(&m.text);
                    }
                }
            }
        }
        // Un esfuerzo elegido con Claude trabajando se envía al acabar el turno: `/effort` es una orden de la consola.
        if self.effort_due
            && self.engine.is_some()
            && self.silent_from.is_none()
            && let Some(e) = self.effort_set.clone()
            && self.send_silent(&format!("/effort {e}"), &mut out)
        {
            self.effort_due = false;
        }
        // Un `!-comando` que acaba se envía a Claude con su salida (a la cola si trabaja), como el `!` de la consola.
        let finished: Vec<serde_json::Value> = self
            .runs
            .iter_mut()
            .filter(|(r, sent)| r.shared && !*sent && r.done())
            .filter_map(|(r, sent)| {
                *sent = true;
                let s = r.state.lock().ok()?;
                Some(bang::blocks(&r.cmd, &s.out, &s.err))
            })
            .collect();
        for content in finished {
            if let Some(e) = self.state.submit_blocks(content) {
                self.apply(e, &mut out);
            }
        }
        self.view.pending.clone_from(&self.state.pending);
        self.margin_send(&mut out);
        self.mission_poll(&mut out);
        out
    }

    fn apply(&mut self, e: Effect, out: &mut Vec<ChatAction>) {
        match e {
            Effect::Show(u) => {
                let changed: Vec<usize> = u.changed.iter().map(|(i, _)| *i).collect();
                self.view.push(u);
                let edited = |i: &usize| matches!(self.view.items().get(*i), Some(crate::conversation::Item::Tool { edit: Some(_), result: Some(_), error: false, .. }));
                self.edits += changed.iter().filter(|i| edited(i)).count() as u64;
            }
            Effect::ClearView => {
                self.view.clear();
                self.view.margin.clear();
            }
            Effect::Aside(question) => self.margin_btw(&question, out),
            Effect::Linked(id) => {
                self.view.set_session(id.clone());
                out.push(ChatAction::Linked(id));
            }
            Effect::Asked(p) => out.push(ChatAction::Asked(p)),
            Effect::Unasked => self.permission_settled(out),
            Effect::Send(o) => self.deliver(o, out),
            Effect::Steer(s) => self.deliver_steer(s, out),
            Effect::Draft => self.view.draft.clone_from(&self.state.draft),
            Effect::ToConsole => out.push(ChatAction::ToConsole),
            Effect::SetModel(m) => self.set_model(&m),
            Effect::SetMode(m) => self.set_mode(&m),
            Effect::Usage(limits) => out.push(ChatAction::Usage(limits)),
            Effect::OpenModal(kind) => self.open_modal(kind, out),
            Effect::Failed(detail) => out.push(ChatAction::Failed(detail)),
        }
    }

    /// El proceso ya no está: salió, no se le pudo escribir o el panel cambia de sesión. Lo que esperaba su respuesta la
    /// recibe como error, y sus tareas en segundo plano, que mueren con él, salen de la franja.
    fn engine_gone(&mut self, why: &str, out: &mut Vec<ChatAction>) {
        self.engine = None;
        self.lienzo_gone();
        self.activity.exited();
        // Una copia sin mensajes se vuelve a hacer desde la original, que puede tener otro modo de permisos y otro modelo:
        // se le vuelven a pedir los de este chat.
        if self.launch.fork.is_some() {
            let keep = |now: &str| Some(now.to_string()).filter(|v| !v.is_empty());
            self.pending_mode = self.pending_mode.take().or_else(|| keep(&self.state.mode));
            self.pending_model = self.pending_model.take().or_else(|| keep(&self.state.model));
        }
        for (_, ask) in std::mem::take(&mut self.asks) {
            self.answered_ask(ask, Err(why.into()), out);
        }
    }

    fn deliver(&mut self, o: Outgoing, out: &mut Vec<ChatAction>) {
        // La conversación sigue aquí: un relevo a medias ya no la contaría entera.
        self.relay = None;
        self.lienzo_before_send();
        let Some(engine) = &self.engine else {
            self.outbox.push(o);
            self.start(out);
            return;
        };
        let sent = match &o {
            Outgoing::Text(t) => engine.send(t),
            Outgoing::Blocks(b) => engine.send_blocks(b),
        };
        match sent {
            Ok(()) if self.acp() => out.push(ChatAction::Turn(true)),
            // Con su primer mensaje la sesión ya tiene transcript, y una copia deja de depender de la original.
            Ok(()) => (self.fresh, self.launch.fork) = (false, None),
            Err(e) => {
                self.engine_gone(&e.to_string(), out);
                for e in self.state.on_event(Event::Exited { stderr: e.to_string() }) {
                    self.apply(e, out);
                }
                // No le llegó: espera en la cola, como lo que quedó sin leer.
                self.state.queue.insert(0, o);
            }
        }
    }

    /// Un mensaje para el turno en marcha. Si el motor aún arranca, sale detrás del que empezó el turno.
    fn deliver_steer(&mut self, s: chat_state::Steer, out: &mut Vec<ChatAction>) {
        self.relay = None;
        let sent = match &self.engine {
            Some(Engine::Claude(c)) => c.steer(&s.uuid, &s.what.content()),
            _ => {
                self.steer_box.push(s);
                return;
            }
        };
        if let Err(e) = sent {
            self.engine_gone(&e.to_string(), out);
            for e in self.state.on_event(Event::Exited { stderr: e.to_string() }) {
                self.apply(e, out);
            }
        }
    }

    /// El permiso en pantalla se contestó o se retiró: la sesión vuelve a «corriendo», o a «permiso» si espera otro.
    fn permission_settled(&mut self, out: &mut Vec<ChatAction>) {
        out.push(ChatAction::Answered);
        if let Some(p) = &self.state.permission {
            out.push(ChatAction::Asked(p.clone()));
        }
    }

    /// Hace a Claude Code una petición de control (`request` lleva `subtype`). La respuesta llega a `answered_ask`. Sin
    /// proceso, lo arranca: no gasta tokens hasta que hay un mensaje. Con un agente ACP falla.
    pub fn ask(&mut self, what: Ask, request: serde_json::Value, out: &mut Vec<ChatAction>) {
        if self.acp() {
            return self.answered_ask(what, Err("Solo con Claude Code".into()), out);
        }
        match self.engine.as_mut() {
            Some(Engine::Claude(c)) => match c.control(request) {
                Ok(id) => {
                    self.asks.insert(id, what);
                }
                Err(e) => self.answered_ask(what, Err(e.to_string()), out),
            },
            _ => {
                self.ask_box.push((what, request));
                self.start(out);
            }
        }
    }

    /// Reparte la respuesta de una petición de `ask`: su contenido, o el error.
    fn answered_ask(&mut self, what: Ask, result: Result<serde_json::Value, String>, out: &mut Vec<ChatAction>) {
        match what {
            Ask::Margin(n) => self.margin_answer(n, result),
            Ask::Groups(session) => out.push(ChatAction::Groups { session, result }),
            Ask::Context => self.context_answer(result),
            Ask::Servers => self.servers_answer(result),
            Ask::ServerToggled => self.server_toggled(result, out),
            Ask::Output(task) => self.activity_output(&task, result),
            Ask::Plain => {
                if let Err(e) = result {
                    self.notice = Some(e);
                }
            }
        }
    }

    /// Arranca el motor con el `Reader` del historial y le pasa lo que espera en `outbox`. Sin `Reader` (el proceso
    /// anterior salió y se llevó el suyo), vuelve a leer el historial y arranca al llegar.
    /// Con Codex no hay `Reader`: arranca `AcpChat`, que carga la sesión si ya existe.
    fn start(&mut self, out: &mut Vec<ChatAction>) {
        if self.engine.is_some() || self.history.is_some() || self.mission.closing.is_some() {
            return;
        }
        let w = self.wake.clone();
        let (program, spawned) = if self.acp() {
            // `session/load` vuelve a mandar toda la conversación: la que ya se ve se quita para no repetirla.
            if self.view.item_count() > 0 {
                self.view.clear();
                self.state.load_history(&Update::default());
            }
            let session = Some(self.state.session.as_str()).filter(|s| !s.is_empty());
            let real = self.launch.program.clone();
            let (program, argv) = if self.launch.scope { resources::scoped(&real, &[]) } else { (real.clone(), vec![]) };
            // Con el scope, el programa es `systemd-run`: un agente que no está se ve aquí y no al salir.
            let spawned = if on_path(&real) {
                AcpChat::spawn_with(&program, &argv, &self.launch.env, &self.launch.cwd, session, move || w()).map(Engine::Acp)
            } else {
                Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("No se encuentra «{real}». Para instalar codex-acp: {}", acp::INSTALL)))
            };
            (real, spawned)
        } else {
            let Some(reader) = self.reader.take() else {
                self.view.clear();
                self.history = Some(chat::load_history(self.launch.fork.clone().unwrap_or_else(|| self.state.session.clone()), move || w()));
                return;
            };
            let launched = launch_argv(&self.launch, &self.state.session, self.fresh, self.effort_set.as_deref(), &self.savings);
            self.effort_due = false;
            match launched {
                Some((program, argv)) => {
                    let (program, argv) = self.mission_launch(program, argv);
                    // El diff de lo que cambia cada orden de Bash, en todos los modos de permisos (`changes::bash_edits`), los
                    // hallazgos de `/code-review` como llamada a `ReportFindings` (`findings.rs`) y el aviso de que la franja
                    // «En marcha» vigila GitHub (`context::watch_text`).
                    let extra = ["CLAUDE_CODE_BASH_EDIT_DIFF", "CLAUDE_CODE_REPORT_FINDINGS", crate::context::WATCH].map(|k| (k.to_string(), "1".to_string()));
                    let visual = self.visual.then(|| (crate::context::VISUAL.to_string(), "1".to_string()));
                    let env: Vec<_> = self.launch.env.iter().chain(&extra).cloned().chain(visual).collect();
                    let spawned = Chat::spawn_with(&program, &argv, &env, &self.launch.cwd, reader, move || w()).map(Engine::Claude);
                    (program, spawned)
                }
                None => {
                    let msg = format!("el id de sesión «{}» no es válido", self.state.session);
                    (self.launch.program.clone(), Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, msg)))
                }
            }
        };
        match spawned {
            Ok(engine) => {
                (self.notice, self.started) = (None, true);
                out.push(ChatAction::Started(engine.pid()));
                self.engine = Some(engine);
                // Lo primero: la franja «En marcha» para cada tarea con su botón, así que `Esc` corta el turno y no mata los
                // agentes que corren por detrás. Sin decirlo, Claude Code los mata.
                if !self.acp() {
                    self.ask(Ask::Plain, serde_json::json!({"subtype": "initialize", "perTaskStopAffordance": true}), out);
                }
                self.lienzo_attach();
                if let Some(m) = self.pending_mode.take() {
                    self.set_mode(&m);
                }
                if let Some(m) = self.pending_model.take() {
                    self.set_model(&m);
                }
                for o in std::mem::take(&mut self.outbox) {
                    self.deliver(o, out);
                }
                for s in std::mem::take(&mut self.steer_box) {
                    self.deliver_steer(s, out);
                }
                for (what, request) in std::mem::take(&mut self.ask_box) {
                    self.ask(what, request, out);
                }
            }
            Err(e) => {
                self.outbox.clear();
                self.steer_box.clear();
                for (what, _) in std::mem::take(&mut self.ask_box) {
                    self.answered_ask(what, Err(format!("No se pudo lanzar {program}: {e}")), out);
                }
                let effects = self.state.on_event(Event::Exited { stderr: format!("No se pudo lanzar {program}: {e}") });
                for e in effects {
                    self.apply(e, out);
                }
            }
        }
    }

    fn send_input(&mut self, out: &mut Vec<ChatAction>) {
        let input = std::mem::take(&mut self.input);
        let text = self.plan_text(&input).unwrap_or(input);
        // Con adjuntos va como bloques, salvo un `!comando` o una orden que resuelve el chat o la consola.
        let local = !self.state.acp && chat_state::is_local_command(&text);
        if !self.attachments.is_empty() && bang::parse(&text).is_none() && !local {
            let (mut images, mut files) = (vec![], vec![]);
            for a in std::mem::take(&mut self.attachments) {
                match a {
                    Attachment::Image { data, media_type, .. } => images.push((data, media_type)),
                    Attachment::File(f) => files.push(f),
                }
            }
            self.zoom = None;
            self.mission_user_wrote(out);
            if let Some(e) = self.state.submit_blocks(attach::blocks(&text, &images, &files)) {
                self.apply(e, out);
            }
        } else if text.trim().is_empty() {
            self.input = text;
        } else {
            out.extend(self.send_text(&text));
        }
    }

    /// Abre la ventana de `/usage`, `/config` o `/mcp` y pide a Claude Code su contenido sin enseñarlo en la lista.
    fn open_modal(&mut self, kind: &'static str, out: &mut Vec<ChatAction>) {
        let mut m = LocalModal { kind, text: String::new(), waiting: true, mcp: None, login: None, login_msg: None, options: vec![], choice: HashMap::new(), current: None };
        if kind == "config" {
            let (tx, rx) = mpsc::channel();
            let wake = self.wake.clone();
            std::thread::spawn(move || {
                let path = std::env::home_dir().map(std::path::PathBuf::into_os_string).map(|h| std::path::PathBuf::from(h).join(".claude/settings.json"));
                let _ = tx.send(path.and_then(|p| std::fs::read_to_string(p).ok()).map(|t| chat_state::current_config(&t)).unwrap_or_default());
                wake();
            });
            m.current = Some(Err(rx));
        }
        if kind == "mcp" {
            // Todo sale de `claude mcp list`, que comprueba cada servidor (tarda), con la cuenta del chat y en su
            // carpeta. No se pregunta a Claude Code: `claude -p` no puede autenticar y su respuesta repetía la lista.
            m.waiting = false;
            let argv = accounts::claude_argv(self.launch.account, &["mcp", "list"]);
            let wake = self.wake.clone();
            m.mcp = Some(Err(output_in_thread(argv, self.launch.cwd.clone(), MCP_LIST_TIMEOUT, move || wake())));
        } else if self.state.busy {
            m.waiting = false;
            m.text = "Claude está trabajando: abre la ventana cuando acabe el turno.".into();
        } else {
            let _ = self.send_silent(&format!("/{kind}"), out);
        }
        self.modal = Some(m);
    }

    /// Envía una orden a Claude Code cuya salida va a la ventana y no a la lista. Con un turno en marcha no la envía
    /// (devuelve `false`): su salida y la del turno se mezclarían.
    fn send_silent(&mut self, cmd: &str, out: &mut Vec<ChatAction>) -> bool {
        if self.state.busy {
            return false;
        }
        self.silent_from = Some(self.view.item_count());
        if let Some(e) = self.state.submit_silent(cmd) {
            self.apply(e, out);
        }
        true
    }

    /// La ventana de `/usage`, `/config` o `/mcp` sobre el chat. Esc o «Cerrar» la cierran.
    fn modal_ui(&mut self, ui: &mut egui::Ui, (theme, pal, look): (&Theme, &Palette, &Look), out: &mut Vec<ChatAction>) {
        let busy = self.state.busy;
        let (account, cwd, wake) = (self.launch.account, self.launch.cwd.clone(), self.wake.clone());
        let Some(m) = self.modal.as_mut() else { return };
        if let Some(Err(rx)) = &m.current
            && let Ok(values) = rx.try_recv()
        {
            m.current = Some(Ok(values));
        }
        if let Some(Err(rx)) = &m.mcp
            && let Ok(text) = rx.try_recv()
        {
            m.mcp = Some(Ok(text));
        }
        // Al acabar un `claude mcp login`: sus últimas líneas y la lista otra vez, para ver el estado nuevo.
        if let Some((name, rx)) = &m.login
            && let Ok(text) = rx.try_recv()
        {
            let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            m.login_msg = Some(format!("{name}: {}", tail[tail.len().saturating_sub(3)..].join(" · ")));
            m.login = None;
            let wake = wake.clone();
            m.mcp = Some(Err(output_in_thread(accounts::claude_argv(account, &["mcp", "list"]), cwd.clone(), MCP_LIST_TIMEOUT, move || wake())));
        }
        let title = match m.kind {
            "usage" => "Uso del plan",
            "config" => "Ajustes de Claude Code",
            _ => "Servidores MCP",
        };
        let max_h = ui.ctx().content_rect().height() * 0.7;
        let mut apply = None;
        let mut close = false;
        let skinned = matches!(look.skin, Skin::Retro | Skin::Pixel | Skin::PixelNew | Skin::Cosmic);
        let modal = egui::Modal::new(egui::Id::unique(("ventana-chat", self.state.session.as_str())));
        // En «Retro» y «Píxel», sin el marco de egui: lo pone `card`.
        let modal = if skinned { modal.frame(Frame::NONE) } else { modal };
        let mut body = |ui: &mut egui::Ui| {
            ui.set_width(ui.ctx().content_rect().width().min(MODAL_MAX_W) * 0.9);
            if skinned {
                title_ui(ui, look, title, rgb(look.accent));
            } else {
                ui.label(RichText::new(title).strong().size(TEXT));
            }
            ui.add_space(S1);
            ScrollArea::vertical().max_height(max_h).show(ui, |ui| {
                if m.waiting && m.text.is_empty() {
                    ui.label(RichText::new("Preguntando a Claude Code…").size(SMALL).color(pal.weak));
                }
                if m.kind == "config" && !m.options.is_empty() {
                    egui::Grid::new("ajustes-claude").num_columns(3).spacing(vec2(S2, S1)).show(ui, |ui| {
                        for (key, values) in &m.options {
                            ui.label(RichText::new(key).monospace().size(SMALL));
                            let choice = m.choice.entry(key.clone()).or_default();
                            if values.is_empty() {
                                ui.add(TextEdit::singleline(choice).desired_width(CONFIG_FIELD_W));
                            } else {
                                let now = match &m.current {
                                    Some(Ok(values)) => values.get(key).map_or("por defecto", String::as_str),
                                    _ => "…",
                                };
                                egui::ComboBox::from_id_salt(("ajuste", key)).selected_text(if choice.is_empty() { now } else { choice.as_str() }).show_ui(ui, |ui| {
                                    for v in values {
                                        ui.selectable_value(choice, v.clone(), v);
                                    }
                                });
                            }
                            let ok = !choice.trim().is_empty() && !m.waiting && !busy;
                            let tip = "Espera a que Claude acabe el turno";
                            // En «Píxel» un botón apagado no está desactivado para egui: su aviso va con `on_hover_text`.
                            let r = button(ui, look, "Aplicar", ok);
                            let r = if ok { r } else { r.on_disabled_hover_text(tip).on_hover_text(tip) };
                            if r.clicked() {
                                apply = Some(format!("/config {key}={}", choice.trim()));
                            }
                            ui.end_row();
                        }
                    });
                    // Tras «Aplicar», la respuesta de Claude Code (la lista de opciones empieza por «Usage:»).
                    if !m.text.is_empty() && !m.text.starts_with("Usage:") {
                        ui.add_space(S1);
                        ui.label(RichText::new(m.text.as_str()).size(SMALL).color(pal.weak));
                    }
                } else if !m.text.is_empty() {
                    // Tal cual, con sus saltos de línea: es texto de consola, no Markdown.
                    ui.add(Label::new(RichText::new(m.text.as_str()).size(SMALL).color(rgb(theme.foreground))).wrap());
                }
                match &m.mcp {
                    Some(Err(_)) => {
                        ui.add_space(S1);
                        ui.label(RichText::new("Comprobando los servidores (claude mcp list)…").size(SMALL).color(pal.weak));
                    }
                    Some(Ok(list)) => {
                        ui.add_space(S1);
                        let servers = chat_state::parse_mcp_list(list);
                        if servers.is_empty() {
                            ui.add(Label::new(RichText::new(list.trim_end()).monospace().size(SMALL)).wrap());
                        }
                        egui::Grid::new("servidores-mcp").num_columns(3).spacing(vec2(S2, S1)).show(ui, |ui| {
                            for sv in &servers {
                                // Sin `●` ni `✘`: no están en todas las letras. El punto se pinta.
                                let (mark, color) = match &sv.status {
                                    chat_state::McpStatus::Connected => ("conectado", pal.ok),
                                    chat_state::McpStatus::NeedsAuth => ("sin autenticar", pal.wait),
                                    chat_state::McpStatus::Other(st) => (st.trim_start_matches(|c: char| !c.is_alphanumeric()), rgb(look.error)),
                                };
                                ui.label(RichText::new(&sv.name).size(SMALL).color(rgb(theme.foreground))).on_hover_text(&sv.target);
                                ui.horizontal(|ui| {
                                    let (dot, _) = ui.allocate_exact_size(vec2(S2, S2), egui::Sense::hover());
                                    ui.painter().circle_filled(dot.center(), S2 / 2.0 - 1.0, color);
                                    ui.label(RichText::new(mark).size(SMALL).color(color));
                                });
                                if sv.status == chat_state::McpStatus::NeedsAuth {
                                    let free = m.login.is_none();
                                    // Abre el navegador; Claude Code guarda el token de la cuenta del chat.
                                    if button(ui, look, "Autenticar", free).clicked() && free {
                                        let argv = accounts::claude_argv(account, &["mcp", "login", &sv.name]);
                                        let wake = wake.clone();
                                        m.login = Some((sv.name.clone(), output_in_thread(argv, cwd.clone(), MCP_LOGIN_TIMEOUT, move || wake())));
                                        m.login_msg = None;
                                    }
                                } else {
                                    ui.label("");
                                }
                                ui.end_row();
                            }
                        });
                    }
                    None => {}
                }
                if let Some((name, _)) = &m.login {
                    ui.add_space(S1);
                    ui.label(RichText::new(format!("Autenticando «{name}»: acaba en el navegador que se ha abierto…")).size(SMALL).color(pal.wait));
                } else if let Some(msg) = &m.login_msg {
                    ui.add_space(S1);
                    ui.add(Label::new(RichText::new(msg).size(SMALL).color(pal.weak)).wrap());
                }
            });
            ui.add_space(S1);
            close = button(ui, look, "Cerrar", true).clicked();
        };
        let border = if look.skin.is_pixel() { crate::conversation_view::pix::USER_BORDER } else { rgb(look.accent) };
        let r = modal.show(ui.ctx(), |ui| if skinned { card(ui, (theme, pal, look), border, body) } else { body(ui) });
        if close || r.should_close() {
            self.modal = None;
        }
        if let Some(cmd) = apply
            && self.send_silent(&cmd, out)
            && let Some(m) = self.modal.as_mut()
        {
            m.waiting = true;
        }
    }

    /// Modelo y modo de permisos que Claude Code dijo en su último `init` (vacíos hasta entonces).
    pub fn model(&self) -> &str {
        &self.state.model
    }

    pub fn mode(&self) -> &str {
        &self.state.mode
    }

    /// `Esc` con el cuadro de escribir enfocado: cierra el menú `@` o `/` si está abierto; si no, corta el último
    /// comando `!` que siga en marcha; si no, corta el turno. Devuelve `true` si cortó el turno.
    pub fn escape(&mut self) -> bool {
        // La barra sobre el texto marcado, la imagen ampliada, la ventana de una orden y «Contexto» se cierran con Esc.
        if self.view.bar.close() || self.zoom.take().is_some() || self.modal.take().is_some() || self.context_window.take().is_some() || self.view.images.get_mut().close_zoom() {
            return false;
        }
        if let Some(p) = self.popup.take() {
            self.popup_dismissed = Some(p.range.start);
            return false;
        }
        if let Some((run, _)) = self.runs.iter().rev().find(|(r, _)| !r.done()) {
            run.kill();
            return false;
        }
        self.interrupt()
    }

    /// Lanza un `!comando` o `!-comando` con fish (en Windows, PowerShell) en la carpeta de la sesión y lo pone en la lista.
    fn run_bang(&mut self, b: bang::Bang) {
        let (cmd, shared) = match b {
            bang::Bang::Hidden(c) => (c, false),
            bang::Bang::Shared(c) => (c, true),
        };
        let wake = self.wake.clone();
        let shell = if cfg!(windows) { "PowerShell" } else { "fish" };
        match bang::spawn(&cmd, shared, &self.launch.cwd, &self.launch.env, move || wake()).map_err(|e| format!("No se pudo lanzar {shell}: {e}")) {
            Ok(run) => {
                let before = self.view.item_count();
                self.view.runs.push(RunRow { before, cmd: run.cmd.clone(), shared, state: run.state.clone(), open: true });
                self.runs.push((run, false));
            }
            Err(err) => {
                let state = std::sync::Arc::new(std::sync::Mutex::new(bang::RunState { err, code: Some(-1), ..Default::default() }));
                self.view.runs.push(RunRow { before: self.view.item_count(), cmd, shared: false, state, open: true });
            }
        }
    }

    /// Sustituye la palabra `range` del cuadro por lo elegido en el menú y deja el cursor detrás. Devuelve `true` si
    /// hay que enviar ya: una orden de consola o de ventana sola en el cuadro no tiene nada más que escribir (`console_pick`).
    fn choose(&mut self, ui: &egui::Ui, id: egui::Id, range: std::ops::Range<usize>, item: &str) -> bool {
        let Some(p) = &self.popup else { return false };
        let text = if p.kind == '@' { attach::mention(item) } else { format!("/{item}") } + " ";
        self.input.replace_range(range.clone(), &text);
        let end = self.input[..range.start + text.len()].chars().count();
        let mut st = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(end))));
        st.store(ui.ctx(), id);
        self.popup = None;
        console_pick(self.state.acp, &self.input, item)
    }

    /// Calcula el menú del frame según la palabra bajo el cursor (`attach::word_at`) y lo pinta sobre el cuadro.
    /// Devuelve `true` si un clic eligió una orden que se envía ya (ver `choose`).
    fn update_popup(&mut self, ui: &mut egui::Ui, id: egui::Id, input_rect: egui::Rect, pal: &Palette) -> bool {
        let cursor = egui::text_edit::TextEditState::load(ui.ctx(), id).and_then(|s| s.cursor.char_range()).map(|r| r.primary.index.0);
        let byte = cursor.map(|c| self.input.char_indices().nth(c).map_or(self.input.len(), |(b, _)| b));
        let word = byte.and_then(|b| attach::word_at(&self.input, b)).filter(|(_, r)| self.popup_dismissed != Some(r.start));
        if word.is_none() {
            self.popup_dismissed = None;
        }
        let Some((kind, range)) = word.filter(|_| ui.memory(|m| m.has_focus(id))) else {
            self.popup = None;
            return false;
        };
        let query = &self.input[range.start + 1..range.end];
        let items: Vec<String> = match kind {
            '@' => {
                if self.files.is_none() && self.files_rx.is_none() {
                    let (tx, rx) = mpsc::channel();
                    let (root, wake) = (self.launch.cwd.clone(), self.wake.clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(attach::project_files(&root, PROJECT_FILES_MAX));
                        wake();
                    });
                    self.files_rx = Some(rx);
                }
                if let Some(files) = self.files_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    (self.files, self.files_rx) = (Some(files), None);
                }
                self.files.as_deref().map_or_else(Vec::new, |f| attach::filter(f, query, POPUP_ROWS).into_iter().map(String::from).collect())
            }
            _ => {
                // Las de la sesión (`init`) o, antes, las de siempre; más las de consola, que el chat no envía.
                // Con un agente ACP, solo las suyas (`available_commands_update`): las de Claude no le dicen nada.
                let mut all: Vec<String> = match (self.state.acp, self.state.commands.is_empty()) {
                    (false, true) => DEFAULT_COMMANDS.iter().map(|c| c.to_string()).collect(),
                    _ => self.state.commands.clone(),
                };
                for c in chat_state::CONSOLE_ONLY.iter().filter(|_| !self.state.acp) {
                    if !all.iter().any(|a| a == c) {
                        all.push(c.to_string());
                    }
                }
                attach::filter(&all, query, POPUP_ROWS).into_iter().map(String::from).collect()
            }
        };
        let notes = items
            .iter()
            .map(|i| match (kind, self.state.slash_of(&format!("/{i}"))) {
                ('/', Some(chat_state::Slash::Console)) if i == "btw" => "chat",
                ('/', Some(chat_state::Slash::Console)) => "consola",
                ('/', Some(chat_state::Slash::Model(_) | chat_state::Slash::Plan(_) | chat_state::Slash::Modal(_))) => "chat",
                _ => "",
            })
            .collect();
        let sel = self.popup.as_ref().filter(|p| p.range.start == range.start).map_or(0, |p| p.sel.min(items.len().saturating_sub(1)));
        let loading = kind == '@' && self.files.is_none();
        self.popup = Some(Popup { kind, range, items, notes, sel });
        let Some(p) = &self.popup else { return false };
        let mut clicked = None;
        egui::Area::new(ui.scope_id().with("menu-chat"))
            .order(egui::Order::Foreground)
            .fixed_pos(input_rect.left_top() - vec2(0.0, S1))
            .pivot(egui::Align2::LEFT_BOTTOM)
            .show(ui.ctx(), |ui| {
                Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(input_rect.width().min(POPUP_MAX_W));
                    if loading {
                        ui.label(RichText::new("Buscando ficheros…").size(SMALL).color(pal.weak));
                    } else if p.items.is_empty() {
                        ui.label(RichText::new("Nada coincide").size(SMALL).color(pal.weak));
                    }
                    for (k, (item, note)) in p.items.iter().zip(&p.notes).enumerate() {
                        ui.horizontal(|ui| {
                            let label = if p.kind == '/' { format!("/{item}") } else { item.clone() };
                            if ui.selectable_label(k == p.sel, RichText::new(label).size(SMALL)).clicked() {
                                clicked = Some(item.clone());
                            }
                            if !note.is_empty() {
                                ui.label(RichText::new(*note).size(SMALL).color(if *note == "consola" { pal.wait } else { pal.weak }))
                                    .on_hover_text(if *note == "consola" { "Solo en la consola: el panel cambiará a la consola" } else { "La resuelve el chat" });
                            }
                        });
                    }
                });
            });
        let Some(item) = clicked else { return false };
        let range = p.range.clone();
        ui.memory_mut(|m| m.request_focus(id));
        self.choose(ui, id, range, &item)
    }

    /// Añade `text` al final de lo que haya en el cuadro de escribir. No lo envía.
    pub fn add_draft(&mut self, text: &str) {
        self.input = if self.input.trim().is_empty() { text.to_string() } else { format!("{}\n\n{text}", self.input.trim_end()) };
    }

    /// `ConversationView::last_turn_text`.
    pub fn last_turn_text(&self) -> String {
        self.view.last_turn_text()
    }

    /// Claude ha usado la caché hace nada: el transcript, del que sale lo demás, tarda un poco en decirlo.
    pub fn just_used(&self) -> bool {
        self.state.busy || self.ended_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(300))
    }

    /// Hay un turno en marcha.
    pub fn busy(&self) -> bool {
        self.state.busy
    }

    /// Adjunta un fichero al próximo mensaje: una imagen PNG o JPEG, con su miniatura (se lee en un hilo); lo demás, como `@ruta`.
    pub fn attach(&mut self, path: PathBuf) {
        if attach::image_media(&path).is_none() {
            return self.attach_file(path);
        }
        let (tx, wake) = (self.pasted.0.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(attach::load_image_file(&path).ok_or(path));
            wake();
        });
    }

    /// Adjunta un fichero como `@ruta`.
    pub fn attach_file(&mut self, path: PathBuf) {
        if !self.attachments.iter().any(|a| matches!(a, Attachment::File(f) if *f == path)) {
            self.attachments.push(Attachment::File(path));
        }
    }

    /// Recoge lo pegado en este frame que va como adjunto: imágenes (`Event::PasteImage`, egui-winit las da si el
    /// portapapeles no tiene texto) y ficheros copiados en el gestor de ficheros (`Event::Paste` con sus URIs,
    /// `attach::pasted_paths`). Las imágenes se codifican o se leen en un hilo; añade las que ya están listas.
    fn take_pasted(&mut self, ui: &mut egui::Ui, has_focus: bool) {
        if has_focus {
            let (images, paths) = ui.input_mut(|i| {
                let (mut images, mut paths) = (vec![], vec![]);
                i.events.retain(|e| match e {
                    egui::Event::PasteImage(img) => {
                        images.push(img.clone());
                        false
                    }
                    egui::Event::Paste(text) => {
                        let found = attach::pasted_paths(text);
                        let keep = found.is_empty();
                        paths.extend(found);
                        keep
                    }
                    _ => true,
                });
                (images, paths)
            });
            for path in paths {
                self.attach(path);
            }
            for img in images {
                let (tx, wake) = (self.pasted.0.clone(), self.wake.clone());
                std::thread::spawn(move || {
                    if let Some(p) = attach::encode(&img) {
                        let _ = tx.send(Ok(p));
                        wake();
                    }
                });
            }
        }
        while let Ok(p) = self.pasted.1.try_recv() {
            let p = match p {
                Ok(p) => p,
                Err(path) => {
                    self.attach_file(path);
                    continue;
                }
            };
            let thumb = ui.ctx().load_texture("adjunto", p.thumb, egui::TextureOptions::LINEAR);
            self.attachments.push(Attachment::Image { data: p.data, media_type: p.media_type, thumb });
        }
    }

    /// Miniaturas y ficheros adjuntos sobre el cuadro de escribir, con su ✕. Clic en una miniatura la amplía.
    fn attachments_row(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        if self.attachments.is_empty() {
            return;
        }
        let (mut remove, mut zoom) = (None, None);
        ui.horizontal_wrapped(|ui| {
            for (k, a) in self.attachments.iter().enumerate() {
                match a {
                    Attachment::Image { thumb, .. } => {
                        let size = thumb.resolution_vec2() * (THUMB_SHOWN / thumb.resolution_vec2().y.max(1.0));
                        let r = ui.add(egui::Image::new(thumb).fit_to_exact_size(size).corner_radius(RADIUS).sense(egui::Sense::click()));
                        if r.on_hover_cursor(egui::CursorIcon::ZoomIn).on_hover_text("Ampliar").clicked() {
                            zoom = Some(k);
                        }
                    }
                    Attachment::File(f) => {
                        let name = f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into_owned());
                        ui.label(RichText::new(format!("@{name}")).size(SMALL).color(pal.claude)).on_hover_text(f.display().to_string());
                    }
                }
                if close_button(ui, pal).on_hover_text("Quitar el adjunto").clicked() {
                    remove = Some(k);
                }
            }
        });
        if let Some(k) = remove {
            self.attachments.remove(k);
            self.zoom = None;
        }
        if let Some(k) = zoom
            && let Some(Attachment::Image { data, .. }) = self.attachments.get(k)
            && let Ok(img) = image::load_from_memory(data)
        {
            // A tamaño real, salvo que pase del lado máximo de una textura: wgpu haría panic y cerraría Arusty.
            let max = ui.input(|i| i.max_texture_side) as u32;
            let (w, h) = attach::fit_within(img.width(), img.height(), max);
            let img = if (w, h) == (img.width(), img.height()) { img } else { img.resize(w, h, image::imageops::FilterType::Triangle) };
            let rgba = img.to_rgba8();
            let color = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
            self.zoom = Some((k, ui.ctx().load_texture("adjunto-ampliado", color, egui::TextureOptions::LINEAR)));
        }
        if let Some((_, tex)) = &self.zoom {
            let max = ui.ctx().content_rect().size() * 0.85;
            let r = egui::Modal::new(egui::Id::unique(("adjunto-ampliado", self.state.session.as_str()))).show(ui.ctx(), |ui| {
                ui.add(egui::Image::new(tex).max_size(max).sense(egui::Sense::click())).on_hover_text("Clic o Esc: cerrar").clicked()
            });
            if r.inner || r.should_close() {
                self.zoom = None;
            }
        }
        ui.add_space(S1);
    }

    /// `/plan texto`: pasa al modo «plan» y devuelve el texto, que sale como un mensaje normal (con los adjuntos).
    fn plan_text(&mut self, text: &str) -> Option<String> {
        let Some(chat_state::Slash::Plan(Some(rest))) = self.state.slash_of(text) else { return None };
        self.set_mode("plan");
        Some(rest)
    }

    /// Envía `text` como si se hubiera escrito: ahora, a la cola o en cuanto llegue el historial.
    pub fn send_text(&mut self, text: &str) -> Vec<ChatAction> {
        let mut out = vec![];
        let plan = self.plan_text(text);
        let text = plan.as_deref().unwrap_or(text);
        // `!comando` y `!-comando` los ejecuta Arusty con fish: no van a Claude como texto.
        if let Some(b) = bang::parse(text) {
            self.run_bang(b);
            return out;
        }
        if !text.trim().is_empty() && (self.state.acp || !chat_state::is_local_command(text)) {
            self.mission_user_wrote(&mut out);
        }
        if let Some(e) = self.state.submit(text) {
            self.apply(e, &mut out);
        }
        self.view.pending.clone_from(&self.state.pending);
        out
    }

    /// Envía `text` tal cual, como un bloque de texto: sin `bang::parse` (`!comando`) ni las órdenes `/` del chat
    /// (`ChatState::submit`). Para mensajes que no escribió el usuario en este cuadro (reglas, API local).
    pub fn send_external(&mut self, text: &str) -> Vec<ChatAction> {
        self.send_blocks(serde_json::json!([{"type": "text", "text": text}]))
    }

    /// `send_external` con imágenes (`attach::blocks`): lo señalado en el Lienzo.
    pub fn send_blocks(&mut self, content: serde_json::Value) -> Vec<ChatAction> {
        let mut out = vec![];
        self.mission_user_wrote(&mut out);
        if let Some(e) = self.state.submit_blocks(content) {
            self.apply(e, &mut out);
        }
        self.view.pending.clone_from(&self.state.pending);
        out
    }

    /// La tarjeta del permiso `id` lleva en pantalla lo bastante para que un clic o una tecla la contesten
    /// (`CARD_KEYS_DELAY`): al contestar una, la siguiente ocupa su sitio bajo el ratón.
    fn card_ready(&self, id: &str) -> bool {
        self.card_shown.as_ref().is_some_and(|(shown, at)| shown == id && chat_state::card_keys_ready(*at, std::time::Instant::now()))
    }

    /// Contesta el permiso `id`; si ya no es el que está en pantalla, no hace nada.
    fn answer(&mut self, id: &str, answer: Answer, out: &mut Vec<ChatAction>) {
        if self.state.permission.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        let Some(id) = self.state.answered() else { return };
        if self.lienzo_answer(&id, &answer) {
            return self.permission_settled(out);
        }
        self.mission.answered = Some(matches!(answer, Answer::Allow { .. }));
        if let Some(e) = &self.engine {
            let _ = e.answer(&id, &answer);
        }
        self.permission_settled(out);
    }

    /// Pinta el panel. `focused`: es el panel con foco (el cuadro de escribir toma el teclado).
    /// Pinta el panel con la skin `look`. `focused`: es el panel con foco (el cuadro de escribir toma el teclado).
    pub fn ui(&mut self, ui: &mut egui::Ui, pane: PaneId, theme: &Theme, look: &crate::skins::Look, focused: bool, info: &ChatInfo) -> Vec<ChatAction> {
        self.base = info.base.map(|b| b.0.to_string());
        let mut out = vec![];
        // Con Codex no salen la cuenta de `cswap` ni el contexto de Claude.
        let codex_info;
        let info = if self.acp() {
            codex_info = ChatInfo { copied: info.copied, proposal: info.proposal, ..Default::default() };
            &codex_info
        } else {
            info
        };
        // El chat se pinta con un tema derivado: el fondo y el texto de la skin. Así el Markdown, las herramientas y el
        // cuadro de escribir la siguen sin tocar cada widget. En «Clásico» es el mismo tema.
        let mut theme = theme.clone();
        (theme.background, theme.foreground) = (look.bg, look.fg);
        let mut pal = crate::themes::palette(&theme);
        if look.skin.is_pixel() {
            // Colores fijos, legibles sobre sus cajas con cualquier tema.
            use crate::conversation_view::pix;
            pal = Palette { bar_bg: pix::INK, border: pix::tool_border(), weak: rgb(look.weak), alert: pix::BAD, wait: pix::AMBER, ok: pix::GOOD, claude: rgb(look.accent), ..pal };
        }
        let (theme, pal) = (&theme, &pal);
        ui.painter().rect_filled(ui.max_rect(), 0.0, rgb(look.bg));
        self.skin = look.skin;
        self.view.look = Some(*look);
        let pose = crate::mascot::pose(self.state.busy, self.state.permission.is_some(), self.ended_at, std::time::Instant::now());
        self.view.pose = pose;
        // «Píxel»: hasta que Claude arranca, el retrato lleva el modelo de la última petición.
        let model = if self.state.model.is_empty() && look.skin.is_pixel() { info.model } else { self.state.model.as_str() };
        if self.view.character.0 != model || self.view.character.1 != self.effort {
            self.view.character = (model.to_string(), self.effort.clone());
        }
        // Las mascotas solo piden redibujar mientras se mueven (`mascot::repaint_after`); quietas, nada.
        if matches!(look.skin, crate::skins::Skin::Retro | crate::skins::Skin::Pixel | crate::skins::Skin::PixelNew | crate::skins::Skin::Cosmic)
            && let Some(after) = crate::mascot::repaint_after(pose)
        {
            ui.ctx().request_repaint_after(after);
        }
        let retro = look.skin == crate::skins::Skin::Retro;
        if retro {
            // Las rayas entre el encabezado, la lista y el cuadro de escribir, del verde oscuro del boceto.
            ui.visuals_mut().widgets.noninteractive.bg_stroke = Stroke::new(LINE, crate::skins::retro::RULE);
            // Líneas de barrido cada 3 px, debajo de todo lo demás, y el marco del monitor.
            let r = ui.max_rect();
            crate::skins::paint_scanlines(ui.painter(), r);
            ui.painter().rect_stroke(r.shrink(BEZEL_INSET), BEZEL_RADIUS, Stroke::new(BEZEL, crate::skins::retro::BEZEL), egui::StrokeKind::Inside);
        }
        if retro {
            // Fondo fijo y oscuro: el cursor y el texto de ayuda no salen del tema, que si es claro no se verían.
            let v = ui.visuals_mut();
            v.text_cursor.stroke.color = rgb(look.accent);
            v.weak_text_color = Some(rgb(look.weak));
        }
        if look.skin.is_pixel() {
            // El fondo es fijo: con un tema claro, las listas, las casillas y las filas de las tablas también van en oscuro.
            let v = ui.visuals_mut();
            *v = crate::skins::visuals(look.skin, theme);
            v.text_cursor.stroke.color = rgb(look.fg);
            v.weak_text_color = Some(rgb(look.weak));
            v.widgets.noninteractive.bg_stroke.color = crate::conversation_view::pix::tool_border();
            v.faint_bg_color = crate::conversation_view::pix::TOOL_BG;
            v.extreme_bg_color = crate::conversation_view::pix::INK;
            v.hyperlink_color = LINK;
            if look.skin != Skin::Pixel {
                ui.style_mut().text_styles.insert(crate::skins::line_height_style(), egui::FontId::monospace(crate::conversation_view::LINE_H));
            }
            crate::skins::paint_dots(look.skin, ui.ctx(), ui.painter(), ui.max_rect());
        }
        if look.mono {
            for font in ui.style_mut().text_styles.values_mut() {
                font.family = egui::FontFamily::Monospace;
            }
        }
        let max_input = ui.available_height() / 3.0;
        if retro {
            self.retro_header(ui, pane, look, info);
        }
        // «Retro CRT»: a la derecha del cuadro de escribir queda la columna del sol, si deja `SUN_MIN_INPUT` al cuadro.
        let sun = retro && ui.available_width() >= SUN_COL + S3 * 2.0 + SUN_MIN_INPUT;
        let margin = Margin { left: S3 as i8, right: (S3 + if sun { SUN_COL } else { 0.0 }) as i8, top: S2 as i8, bottom: S2 as i8 };
        if !sun {
            // Sin sol no hay relleno ni, por tanto, la raya extra sobre el cuadro (`composer`).
            self.composer_h = SUN_H;
        }
        // En «Cosmic» el suelo hace de raya.
        egui::Panel::bottom(("chat-abajo", pane)).resizable(false).show_separator_line(look.skin != Skin::Cosmic).frame(Frame::NONE.inner_margin(margin)).show(ui, |ui| {
            // El sol y su rótulo no caben en un cuadro de escribir bajo: el relleno sube su contenido hasta `SUN_H`.
            let pad = if sun { (SUN_H - self.composer_h).max(0.0) } else { 0.0 };
            ui.add_space(pad);
            let queued = self.state.queue.len();
            self.composer(ui, pane, (theme, pal, look), focused, max_input, info, &mut out);
            // La cola se pinta antes que el cuadro de escribir: un mensaje que se acaba de encolar sale en el frame siguiente.
            if self.state.queue.len() > queued {
                ui.ctx().request_repaint();
            }
            if sun {
                let h = ui.min_rect().height() - pad;
                if (h - self.composer_h).abs() > 0.5 {
                    self.composer_h = h;
                    ui.ctx().request_repaint();
                }
            }
        });
        if sun {
            Self::paint_sun(ui, look, pose);
        }
        self.modal_ui(ui, (theme, pal, look), &mut out);
        self.context_ui(ui, (theme, pal, look), info, &mut out);
        self.mission_ui(ui, (theme, pal, look), info, &mut out);
        egui::CentralPanel::default().frame(Frame::NONE.inner_margin(Margin::symmetric(S3 as i8, S2 as i8))).show(ui, |ui| {
            self.view.bubbles = true;
            self.view.busy = self.state.busy;
            self.margin_before(info);
            self.view.given = crate::answers::given(&self.input);
            match self.view.ui(ui, theme, pal, Vec2::ZERO) {
                // Contestar por puntos escribe en el cuadro y le da el foco; enviarlo es cosa del usuario.
                Some(ConvAction::Answer(n, a)) => {
                    let (text, cursor) = crate::answers::answer(&self.input, n, a);
                    self.write_input_at(ui, pane, text, cursor);
                }
                // Señalar algo de un mensaje lo cita en el cuadro; escribir la pregunta es cosa del usuario.
                Some(ConvAction::Quote(what)) => {
                    let text = crate::figure::quote_into(&self.input, &what);
                    self.write_input(ui, pane, text);
                }
                Some(a) => out.push(ChatAction::Conv(a)),
                None => {}
            }
            self.margin_after(ui, pane, &mut out);
        });
        out
    }

    /// Pone `text` en el cuadro de escribir, con el foco y el cursor al final.
    fn write_input(&mut self, ui: &egui::Ui, pane: PaneId, text: String) {
        let end = text.chars().count();
        self.write_input_at(ui, pane, text, end);
    }

    fn write_input_at(&mut self, ui: &egui::Ui, pane: PaneId, text: String, cursor: usize) {
        self.input = text;
        let id = input_id(pane);
        let mut st = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(cursor))));
        st.store(ui.ctx(), id);
        ui.memory_mut(|m| m.request_focus(id));
        ui.ctx().request_repaint();
    }

    /// Cabecera de «Retro CRT»: `ARUSTY//OS 0.9` en vídeo inverso, la sesión, la carpeta, el modo y el contexto.
    fn retro_header(&self, ui: &mut egui::Ui, pane: PaneId, look: &crate::skins::Look, info: &ChatInfo) {
        use crate::skins::retro;
        let (green, dim) = (rgb(look.fg), rgb(look.weak));
        let folder = self.view.cwd.as_deref().map(|p| {
            let home = std::env::home_dir().map(std::path::PathBuf::into_os_string).map(PathBuf::from).unwrap_or_default();
            p.strip_prefix(&home).map_or_else(|_| p.display().to_string(), |rest| format!("~/{}", rest.display()))
        });
        let mode = if self.state.mode.is_empty() { "--" } else { self.state.mode.as_str() };
        // Sin contexto con Codex: el rótulo se queda vacío y no se pinta.
        let ctx = if self.acp() { String::new() } else { format!("CTX {}", info.context.map_or("--".to_string(), |c| format!("{}%", context_pct(c)))) };
        let session: String = self.state.session.chars().take(8).collect();
        let parts = [
            (" ARUSTY//OS 0.9 ".to_string(), retro::ON_GREEN, Some(green)),
            (format!("SESIÓN {session}"), green, None),
            (folder.unwrap_or_default(), dim, None),
            (format!("MODO {mode}"), green, None),
            (ctx, dim, None),
        ];
        egui::Panel::top(("chat-cabecera", pane)).resizable(false).frame(Frame::NONE.inner_margin(Margin { left: S3 as i8, right: S3 as i8, top: S2 as i8, bottom: S1 as i8 })).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = S3;
                for (text, color, fill) in parts.into_iter().filter(|p| !p.0.is_empty()) {
                    let text = RichText::new(text.to_uppercase()).monospace().size(SMALL).color(color);
                    ui.add(Label::new(if let Some(f) = fill { text.background_color(f) } else { text }).selectable(false).truncate());
                }
            });
        });
    }

    /// El sol de «Retro CRT» en la esquina de abajo a la derecha, con el rótulo de su pose debajo.
    fn paint_sun(ui: &egui::Ui, look: &crate::skins::Look, pose: crate::mascot::Pose) {
        let r = ui.max_rect();
        let cx = r.right() - S3 - SUN_R;
        let label = ui.painter().text(egui::pos2(cx, r.bottom() - S2), egui::Align2::CENTER_BOTTOM, crate::mascot::pose_label(pose), egui::FontId::monospace(SMALL), rgb(look.accent));
        crate::mascot::paint_sun(ui.painter(), egui::pos2(cx, label.top() - S1 - SUN_R), SUN_R, pose, ui.input(|i| i.time));
    }

    #[allow(clippy::too_many_arguments)]
    fn composer(&mut self, ui: &mut egui::Ui, pane: PaneId, (theme, pal, look): (&Theme, &Palette, &Look), focused: bool, max_input: f32, info: &ChatInfo, out: &mut Vec<ChatAction>) {
        let fg = rgb(theme.foreground);
        let scene = ui.painter().add(egui::Shape::Noop);
        if let Some(stderr) = &self.state.exited {
            let tail: String = stderr.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            let body = |ui: &mut egui::Ui| {
                ui.set_min_width(ui.available_width());
                let text = format!("{} se ha cerrado. Escribe para reanudar la sesión.", self.agent_name());
                ui.label(RichText::new(text).color(pal.alert).size(TEXT));
                if !tail.trim().is_empty() {
                    ui.label(RichText::new(tail).monospace().size(SMALL).color(pal.weak));
                }
            };
            if matches!(look.skin, Skin::Pixel | Skin::PixelNew) {
                card_as(ui, (theme, pal, look), pal.alert, Balloon::Alert, body);
            } else {
                Frame::NONE.stroke(Stroke::new(LINE, pal.alert)).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, body);
            }
            ui.add_space(S1);
        }
        if let Some(n) = &self.notice {
            ui.label(RichText::new(n.as_str()).size(SMALL).color(pal.wait));
            ui.add_space(S1);
        }
        if !self.acp() {
            self.savings_cards(ui, (theme, pal, look), info, out);
        }
        // En «Cosmic» el suelo también ocupa: la franja le deja su sitio.
        let ground = if look.skin == Skin::Cosmic && max_input >= GROUND_MIN_H { self.ground_h() } else { 0.0 };
        self.activity_ui(ui, (theme, pal, look), max_input - ground, out);
        let id = input_id(pane);
        let has_focus = ui.memory(|m| m.has_focus(id));
        // Con el cuadro vacío, 1, 2, 3… contestan la tarjeta en pantalla en vez de escribirse.
        let now = std::time::Instant::now();
        match &self.state.permission {
            Some(p) if self.card_shown.as_ref().is_none_or(|(id, _)| *id != p.id) => {
                // Lo escrito en «Qué hacer en su lugar» era para la tarjeta anterior.
                self.deny.clear();
                self.card_shown = Some((p.id.clone(), now));
            }
            None => self.card_shown = None,
            _ => {}
        }
        let ready = self.state.permission.as_ref().is_some_and(|p| self.card_ready(&p.id));
        let digit = if has_focus && self.input.is_empty() && ready { take_digit(ui) } else { None };
        if let Some(p) = self.state.permission.clone() {
            if p.tool == "AskUserQuestion" {
                self.question_card(ui, &p, (theme, pal, look), digit, out);
            } else {
                self.permission_card(ui, &p, (theme, pal, look), digit, out);
            }
            ui.add_space(S1);
        }
        if let Some((p, n)) = info.proposal {
            self.proposal_card(ui, p, n, (theme, pal, look), max_input, id, out);
            ui.add_space(S1);
        }
        let mut unqueue = None;
        for (k, q) in self.state.queue.iter().enumerate() {
            let text = match q {
                Outgoing::Text(t) => t.as_str(),
                Outgoing::Blocks(_) => "[adjuntos]",
            };
            waiting_row(ui, look, |ui| {
                if close_button(ui, pal).on_hover_text("Quitar de la cola").clicked() {
                    unqueue = Some(k);
                }
                ui.label(RichText::new("en cola").size(SMALL).color(pal.wait));
                ui.add(Label::new(RichText::new(text).size(SMALL).color(pal.weak)).truncate());
            });
        }
        if let Some(k) = unqueue {
            self.state.unqueue(k);
        }
        // Lo escrito durante el turno: sale de aquí cuando Claude lo lee. La ✕ pide retirarlo, si aún llega a tiempo.
        let mut withdraw = None;
        for s in &self.state.steering {
            waiting_row(ui, look, |ui| {
                if close_button(ui, pal).on_hover_text("Retirar el mensaje").clicked() {
                    withdraw = Some(s.uuid.clone());
                }
                ui.label(RichText::new("entra en el siguiente paso").size(SMALL).color(pal.wait));
                ui.add(Label::new(RichText::new(s.what.label()).size(SMALL).color(pal.weak)).truncate());
            });
        }
        if let Some(uuid) = withdraw {
            self.ask(Ask::Plain, serde_json::json!({"subtype": "cancel_async_message", "message_uuid": uuid}), out);
        }
        // Con el menú `@` o `/` abierto, las flechas lo recorren y Enter o Tab eligen: antes que el cuadro y que el envío.
        if has_focus && let Some(p) = self.popup.as_mut().filter(|p| !p.items.is_empty()) {
            let n = p.items.len();
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                p.sel = (p.sel + 1) % n;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                p.sel = (p.sel + n - 1) % n;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab) || take_plain_enter(i)) {
                let (range, item) = (p.range.clone(), p.items[p.sel].clone());
                if self.choose(ui, id, range, &item) {
                    self.send_input(out);
                }
            }
        }
        // `Shift+Tab` cambia el modo de permisos, como en la consola.
        if has_focus && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab)) {
            self.cycle_mode();
        }
        // `Alt+↑` y `Alt+↓` saltan entre los mensajes del usuario de la lista.
        for (key, up) in [(Key::ArrowUp, true), (Key::ArrowDown, false)] {
            if has_focus && ui.input_mut(|i| i.consume_key(Modifiers::ALT, key)) {
                self.view.jump_user(up);
                ui.ctx().request_repaint();
            }
        }
        // ↑ y ↓ recuperan los mensajes anteriores con el cuadro vacío o con uno ya recuperado; si no, mueven el cursor.
        for (key, up) in [(Key::ArrowUp, true), (Key::ArrowDown, false)] {
            if !has_focus || !ui.input(|i| i.key_pressed(key) && i.modifiers.is_none()) {
                continue;
            }
            let recalled = if up { self.state.history_prev(&self.input) } else { self.state.history_next(&self.input) };
            if let Some(text) = recalled {
                ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
                let end = text.chars().count();
                self.input = text;
                let mut st = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(end))));
                st.store(ui.ctx(), id);
            }
        }
        // Enter envía y Shift+Enter salta de línea: Enter se quita de la entrada antes de que lo vea el campo.
        if has_focus && ui.input_mut(take_plain_enter) {
            self.send_input(out);
        }
        // Con un turno en marcha, una línea con un verbo que cambia y los segundos, como la consola. En «Píxel», el muñeco
        // andando y lo que piensa en una nube; en «Cosmic», en el suelo.
        let now = std::time::Instant::now();
        self.busy_since = if self.state.busy { Some(*self.busy_since.get_or_insert(now)) } else { None };
        if self.skin == Skin::Cosmic {
            self.pixel_ground(ui, scene, now, max_input);
        }
        if let Some(since) = self.busy_since.filter(|_| self.state.permission.is_none()) {
            let secs = now.saturating_duration_since(since).as_secs();
            let verb = working_verb(secs);
            if matches!(self.skin, Skin::Pixel | Skin::PixelNew) {
                self.pixel_working(ui, &format!("{}… {secs} S", verb.to_uppercase()));
            } else if self.skin != Skin::Cosmic {
                // «Clásico» y «Retro CRT»: ámbar, como la línea de estado del boceto (en mayúsculas en «Retro CRT»).
                let color = match self.view.look.filter(|l| l.skin == crate::skins::Skin::Retro) {
                    Some(l) => rgb(l.accent),
                    None if self.skin == crate::skins::Skin::Clasico => pal.wait,
                    None => pal.claude,
                };
                let line = format!("{verb}… {secs} s");
                let line = if self.skin == crate::skins::Skin::Retro { line.to_uppercase() } else { line };
                ui.horizontal(|ui| {
                    // Recortada: una línea más ancha que el panel lo ensancharía todo por debajo, también bajo el sol.
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    ui.label(RichText::new("●").monospace().color(color));
                    ui.label(RichText::new(line).color(color));
                    ui.label(RichText::new("· Esc para parar").size(SMALL).color(pal.weak));
                });
                ui.add_space(S1);
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        self.take_pasted(ui, has_focus);
        self.attachments_row(ui, pal);
        let mut action = None;
        let pixel = self.skin.is_pixel();
        let agent_name = self.agent_name();
        let classic = self.skin == crate::skins::Skin::Clasico;
        // «Retro CRT»: sin cuadro; el prompt `TÚ>` y el texto en ámbar sobre una raya.
        let retro = self.view.look.filter(|l| l.skin == crate::skins::Skin::Retro);
        let blue = rgb(crate::skins::blue(theme));
        let input_frame = if retro.is_some() {
            Frame::NONE.inner_margin(Margin { top: S1 as i8, bottom: S1 as i8, ..Default::default() })
        } else if classic {
            // «Clásico»: borde fino del azul del tema, sin fondo ni esquinas.
            Frame::NONE.stroke(Stroke::new(LINE, if has_focus { blue } else { blue.gamma_multiply(0.6) })).inner_margin(S2 as i8)
        } else if pixel {
            crate::conversation_view::pixel_frame(if self.skin == Skin::Cosmic { crate::conversation_view::pix::INK } else { crate::conversation_view::pix::TOOL_BG }, egui::Color32::TRANSPARENT).outer_margin(Margin { right: crate::skins::PIXEL_SHADOW as i8, bottom: crate::skins::PIXEL_SHADOW as i8, ..Default::default() })
        } else {
            Frame::NONE.fill(pal.bar_bg).stroke(Stroke::new(LINE, if has_focus { pal.claude } else { pal.border })).corner_radius(RADIUS).inner_margin(S2 as i8)
        };
        let edit = input_frame.show(ui, |ui| {
            ui.horizontal_top(|ui| {
                if classic {
                    ui.label(RichText::new(">").monospace().size(TEXT).color(blue));
                }
                if let Some(l) = retro {
                    ui.label(RichText::new("TÚ>").monospace().size(TEXT).color(rgb(l.accent)));
                }
                // En «Clásico» el envío y la parada van en la línea de teclas de abajo.
                let w = (ui.available_width() - if classic || pixel { 0.0 } else { SEND_BUTTON + S2 }).max(0.0);
                let resp = ScrollArea::vertical().id_salt(("chat-campo", pane)).max_height(max_input).max_width(w).stick_to_bottom(true).show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(&mut self.input)
                            .id(id)
                            .frame(Frame::NONE)
                            .desired_rows(1)
                            .desired_width(w)
                            // `Tab` no saca el foco del campo.
                            .lock_focus(true)
                            .hint_text(if retro.is_some() { "Enter envía · Shift+Enter: otra línea".to_string() } else { format!("Escribe a {} · Enter envía · Shift+Enter, otra línea", agent_name) })
                            .text_color(retro.map_or(fg, |l| rgb(l.accent))),
                    )
                })
                .inner;
                // A la derecha del cuadro: detener mientras Claude trabaja; si no, enviar. En «Píxel» van en la fila de
                // pastillas, como «ENVIAR».
                let (busy, empty) = (self.state.busy, self.input.trim().is_empty() && self.attachments.is_empty());
                if pixel || classic {
                } else {
                    // «Retro CRT»: el botón con el ámbar, el rojo y el verde atenuado de su boceto.
                    let pal = &retro.map_or(*pal, |l| Palette { claude: rgb(l.accent), alert: crate::skins::retro::BAD, weak: rgb(l.weak), ..*pal });
                    if busy {
                        if send_button(ui, pal, true, true).on_hover_text("Detener la respuesta (Esc)").clicked() {
                            action = Some(true);
                        }
                    } else if send_button(ui, pal, false, !empty).on_hover_text("Enviar (Enter)").clicked() && !empty {
                        action = Some(false);
                    }
                }
                resp
            })
            .inner
        });
        match action {
            Some(true) if self.interrupt() => out.push(ChatAction::Interrupted),
            Some(false) => self.send_input(out),
            _ => {}
        }
        let resp = edit.inner;
        // Con el relleno del sol, la raya del panel queda lejos del texto: se pinta otra encima del cuadro.
        if retro.is_some() && self.composer_h < SUN_H {
            ui.painter().hline(edit.response.rect.x_range(), edit.response.rect.top(), Stroke::new(LINE, crate::skins::retro::RULE));
        }
        if pixel {
            let boxed = edit.response.rect.with_max_x(edit.response.rect.right() - crate::skins::PIXEL_SHADOW).with_max_y(edit.response.rect.bottom() - crate::skins::PIXEL_SHADOW);
            crate::conversation_view::pixel_corners(ui, boxed, rgb(theme.background), if has_focus { crate::conversation_view::pix::USER_BORDER } else { crate::conversation_view::pix::INPUT_BORDER });
        }
        if self.update_popup(ui, id, resp.rect, pal) {
            self.send_input(out);
        }
        if focused && !has_focus && ui.memory(|m| m.focused().is_none()) {
            resp.request_focus();
        } else if !focused && has_focus {
            ui.memory_mut(|m| m.surrender_focus(id));
        }
        ui.add_space(S1);
        // Con el ancho justo, las pastillas bajan a otra línea en vez de salirse del panel.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = S2;
            if self.skin.is_pixel() {
                ui.spacing_mut().item_spacing = vec2(S1 + 2.0, S1 + 2.0);
                self.pixel_pills(ui, pal, info, out);
                return;
            }
            if let Some(l) = self.view.look.filter(|l| l.skin == crate::skins::Skin::Retro) {
                // Con el ancho justo, la barra baja a otra línea en vez de meterse bajo el sol.
                ui.horizontal_wrapped(|ui| self.retro_bar(ui, pal, info, &l, out));
                return;
            }
            let small = |t: &str| RichText::new(t).size(SMALL).color(pal.weak);
            // «Clásico»: texto monoespaciado clicable, sin fondo de botón y separado por «·».
            let classic = self.skin == crate::skins::Skin::Clasico;
            if classic {
                ui.spacing_mut().item_spacing.x = S1;
                let w = &mut ui.visuals_mut().widgets;
                w.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
                w.inactive.bg_stroke = Stroke::NONE;
            }
            let sep = |ui: &mut egui::Ui| {
                if classic {
                    ui.label(small("·"));
                }
            };
            // Pastillas: modelo (clic: elegir otro), modo (clic o Shift+Tab: el siguiente), cuenta y contexto usado.
            let model = if self.state.model.is_empty() { "modelo".to_string() } else { chat_state::model_label(&self.state.model) };
            let mut chosen = None;
            let models = self.model_choices();
            ui.menu_button(small(&model), |ui| {
                if models.is_empty() {
                    ui.label(small("Escribe para ver los modelos"));
                }
                for (m, name) in &models {
                    if ui.button(name).clicked() {
                        chosen = Some(m.clone());
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text("Cambiar el modelo");
            if let Some(m) = chosen {
                self.set_model(&m);
            }
            sep(ui);
            // Hasta el primer `init` el modo no se sabe: una sesión reanudada conserva el suyo, que puede no ser «auto».
            let mode = self.state.mode.clone();
            let (label, color) = match mode.as_str() {
                "" => ("modo".to_string(), pal.weak),
                "auto" => ("modo auto".to_string(), pal.ok),
                m => (format!("modo {m}"), pal.wait),
            };
            // «Terminal de siempre»: como la línea de estado de la consola.
            let label = if self.skin == crate::skins::Skin::Terminal { format!("» {label}") } else { label };
            if ui.add(egui::Button::new(RichText::new(label).size(SMALL).color(color)).small()).on_hover_text("Cambiar el modo de permisos (Shift+Tab)").clicked() {
                self.cycle_mode();
            }
            // El esfuerzo es de Claude Code (`--effort`, `/effort`): con Codex no sale.
            if !self.acp() {
                sep(ui);
                let mut effort = None;
                let shown = if self.effort.is_empty() { "esfuerzo".to_string() } else { format!("esfuerzo {}", self.effort) };
                ui.menu_button(small(&shown), |ui| {
                    for e in EFFORTS {
                        if ui.selectable_label(self.effort == e, e).clicked() {
                            effort = Some(e);
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text("Cambiar el esfuerzo (/effort)");
                if let Some(e) = effort {
                    self.set_effort(e, out);
                }
            }
            // En «Clásico», la ayuda es `? Ayuda` de la línea de teclas.
            if !classic {
                // Un «?» transparente: el botón mide lo mismo que el de la ayuda.
                let r = ui.button(RichText::new("?").size(SMALL).color(egui::Color32::TRANSPARENT)).on_hover_text(COPY_TIP);
                paint_copy_icon(ui.painter(), r.rect.center(), info.copied, pal.weak);
                self.copy_button = r.rect;
                if r.clicked() {
                    out.push(ChatAction::QuickCopy);
                }
                ui.menu_button(small("?"), |ui| keys_grid(ui, pal)).response.on_hover_text("Atajos del chat");
            }
            if let Some(a) = info.account {
                sep(ui);
                ui.label(small(a));
            }
            if !self.acp() {
                if let Some(c) = info.context {
                    sep(ui);
                    let (text, high) = context_label(c);
                    let r = ui.add(Label::new(RichText::new(text).size(SMALL).color(if high { pal.wait } else { pal.weak })).sense(egui::Sense::click()).selectable(false));
                    self.context_pill(r, out);
                }
                sep(ui);
                self.savings_pills(ui, info, pal.weak, |t, c| RichText::new(t).size(SMALL).color(c));
            }
            if self.history.is_some() {
                ui.label(small("cargando…"));
            } else if self.state.busy {
                ui.label(RichText::new("trabajando…").size(SMALL).color(pal.claude));
            }
        });
        if classic {
            self.classic_keys(ui, id, (theme, pal), info.copied, out);
        }
    }

    /// «Compactar…» y «Autocompactar» de «Clásico», «Terminal» y «Retro». `item` da el rótulo en el estilo
    /// de la skin. «Autocompactar» vale para el siguiente arranque de `claude` y enseña siempre su valor.
    fn savings_pills(&mut self, ui: &mut egui::Ui, info: &ChatInfo, dim: egui::Color32, item: impl Fn(String, egui::Color32) -> RichText) {
        let on = self.view.look.filter(|_| self.mission_pill_on()).map(|l| rgb(l.accent));
        let r = ui.add(Label::new(item(mission_view::LABEL.into(), on.unwrap_or(dim))).sense(egui::Sense::click()).selectable(false).extend());
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(mission_view::TIP).clicked() {
            self.toggle_mission();
        }
        let ready = self.can_relay();
        let r = ui.add(Label::new(item("relevo".into(), if ready { dim } else { dim.gamma_multiply(0.5) })).sense(egui::Sense::click()).selectable(false));
        let r = if ready { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r };
        if r.on_hover_text(self.relay_tip(info)).clicked() {
            self.start_relay(&self.cost_model(info));
        }
        let r = ui.add(Label::new(item("compactar…".into(), dim)).sense(egui::Sense::click()).selectable(false));
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Compactar con instrucciones (/compact)").clicked() {
            self.open_compact();
        }
        let auto = autocompact_label(&self.savings);
        let mut pick = None;
        ui.menu_button(item(format!("autocompactar {auto}"), dim), |ui| {
            for (label, v) in AUTOCOMPACT {
                if ui.selectable_label(self.savings.autocompact == v, label).clicked() {
                    pick = Some(v);
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text("--autocompact: se aplica al arrancar claude");
        if let Some(v) = pick {
            self.savings.autocompact = v;
        }
    }

    /// Las mismas pastillas en «Píxel», en su letra y con su menú.
    fn pixel_savings_pills(&mut self, ui: &mut egui::Ui, info: &ChatInfo, pal: &Palette) {
        use crate::conversation_view::pix;
        use crate::pixel_art as art;
        let pill = |ui: &mut egui::Ui, t: &str, sprite: art::Sprite, fg| icon_pill(ui, t, (pix::tool_border(), fg, pix::TOOL_BG), |c, at| art::icon(c, at, sprite, fg));
        let fg = if self.mission_pill_on() { pix::USER_BORDER } else { pal.weak };
        if pill(ui, "SIGUE HASTA…", mission_view::FLAG, fg).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(mission_view::TIP).clicked() {
            self.toggle_mission();
        }
        let ready = self.can_relay();
        // Apagada, se lee menos que las demás pero se lee.
        let fg = if ready { pal.weak } else { art::blend(pal.weak, pix::TOOL_BG, 0.25) };
        let r = pill(ui, "RELEVO", art::ARROW, fg);
        let r = if ready { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r };
        if r.on_hover_text(self.relay_tip(info)).clicked() {
            self.start_relay(&self.cost_model(info));
        }
        if pill(ui, "COMPACTAR", art::PRESS, pal.weak).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Compactar con instrucciones (/compact)").clicked() {
            self.open_compact();
        }
        let auto = autocompact_label(&self.savings);
        let r = pill(ui, &format!("AUTO {}", auto.to_uppercase()), art::LOOP, pal.weak).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("--autocompact: se aplica al arrancar claude");
        let current = self.savings;
        if let Some(Some(v)) = pixel_popup(&r, |ui| AUTOCOMPACT.iter().find(|(label, v)| ui.selectable_label(current.autocompact == *v, label.to_uppercase()).clicked()).map(|o| o.1)) {
            self.savings.autocompact = v;
        }
    }

    /// Barra inferior de «Retro CRT», como el boceto: `[⇧⇥] MODO: AUTO  MODELO: …  CTX ▓▓░░░ 41%` a la izquierda (el
    /// esfuerzo, la cuenta y la ayuda de atajos también) y `@ FICHEROS · / ÓRDENES` a la derecha.
    fn retro_bar(&mut self, ui: &mut egui::Ui, pal: &Palette, info: &ChatInfo, look: &crate::skins::Look, out: &mut Vec<ChatAction>) {
        let (green, dim) = (rgb(look.fg), rgb(look.weak));
        ui.spacing_mut().item_spacing.x = S3;
        // Un rótulo que no cabe pasa entero a la línea siguiente, no se parte.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
        w.inactive.bg_stroke = Stroke::NONE;
        let item = |t: String, c| RichText::new(t.to_uppercase()).monospace().size(SMALL).color(c);
        let mode = self.state.mode.clone();
        let label = item(format!("[⇧⇥] MODO: {}", if mode.is_empty() { "--" } else { mode.as_str() }), green);
        if ui.add(Label::new(label).sense(egui::Sense::click()).selectable(false)).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Cambiar el modo de permisos (Shift+Tab)").clicked() {
            self.cycle_mode();
        }
        let model = if self.state.model.is_empty() { "--".to_string() } else { chat_state::model_label(&self.state.model) };
        let mut chosen = None;
        let models = self.model_choices();
        ui.menu_button(item(format!("MODELO: {model}"), dim), |ui| {
            if models.is_empty() {
                ui.label("Escribe para ver los modelos");
            }
            for (m, name) in &models {
                if ui.button(name).clicked() {
                    chosen = Some(m.clone());
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text("Cambiar el modelo");
        if let Some(m) = chosen {
            self.set_model(&m);
        }
        // Esfuerzo y contexto son de Claude Code: con Codex no salen.
        let claude = !self.acp();
        let mut effort = None;
        if claude {
            ui.menu_button(item(format!("ESFUERZO: {}", if self.effort.is_empty() { "--" } else { self.effort.as_str() }), dim), |ui| {
                for e in EFFORTS {
                    if ui.selectable_label(self.effort == e, e).clicked() {
                        effort = Some(e);
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text("Cambiar el esfuerzo (/effort)");
        }
        if let Some(e) = effort {
            self.set_effort(e, out);
        }
        if let Some(a) = info.account {
            ui.add(Label::new(item(format!("CUENTA: {a}"), dim)).selectable(false));
        }
        if claude {
            let meter = info.context.map_or("--".to_string(), |c| ctx_meter(context_pct(c), 5));
            // Desde `CONTEXT_WARN`, la barra pasa a ámbar.
            let (meter, color) = match info.context.map(context_label) {
                Some((_, true)) => (meter, rgb(look.accent)),
                _ => (meter, dim),
            };
            let r = ui.add(Label::new(item(format!("CTX {meter}"), color)).sense(egui::Sense::click()).selectable(false));
            self.context_pill(r, out);
            self.savings_pills(ui, info, dim, item);
        }
        let r = ui.add(Label::new(item("[ ]".into(), dim)).sense(egui::Sense::click()).selectable(false));
        paint_copy_icon(ui.painter(), r.rect.center(), info.copied, dim);
        self.copy_button = r.rect;
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(COPY_TIP).clicked() {
            out.push(ChatAction::QuickCopy);
        }
        ui.menu_button(item("[?]".into(), dim), |ui| keys_grid(ui, pal)).response.on_hover_text("Atajos del chat");
        if self.history.is_some() {
            ui.add(Label::new(item("cargando…".into(), dim)).selectable(false));
        }
        let help = "@ FICHEROS · / ÓRDENES";
        let width = ui.fonts_mut(|f| f.layout_no_wrap(help.into(), egui::FontId::monospace(SMALL), dim).size().x);
        // Solo si cabe en lo que queda de la línea (`available_width` da la línea entera): si no, taparía «[?]».
        if ui.available_size_before_wrap().x > width + S2 {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.add(Label::new(item(help.into(), dim)).selectable(false)));
        }
    }

    /// Línea de teclas de «Clásico», como la de Midnight Commander: cada tecla con su acción actual, clicable.
    /// `Intro` envía, `Esc` para el turno, `⇧⇥` cambia el modo, `@` y `/` abren sus menús, `📋` abre «Copiar rápido» y `?`
    /// enseña los atajos.
    fn classic_keys(&mut self, ui: &mut egui::Ui, id: egui::Id, (theme, pal): (&Theme, &Palette), copied: bool, out: &mut Vec<ChatAction>) {
        use crate::skins::{Skin, chrome};
        // La tecla de «Copiar rápido» es un hueco donde va `paint_copy_icon`.
        let copy = (" ", if copied { "Copiado" } else { "Copiar" });
        let keys: [(&str, &str); 7] = [("Intro", "Enviar"), ("Esc", "Parar"), ("⇧⇥", "Modo"), ("@", "Ficheros"), ("/", "Órdenes"), copy, ("?", "Ayuda")];
        let c = chrome(Skin::Clasico, theme, pal);
        let font = egui::FontId::monospace(SMALL);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TEXT * 1.5), egui::Sense::hover());
        // Cada celda ocupa lo que su texto, repartiendo el ancho en esa proporción. Si no caben, se quitan `/`, `@`,
        // `⇧⇥`, «Copiar» y `Esc`, en ese orden: tienen tecla, y `?` las enseña todas.
        let text_w = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), rgb(c.fg)).size().x;
        let needed = keys.map(|(key, label)| text_w(key) + text_w(label) + S1 * 5.0);
        let (shown, unit) = crate::sidebar::fit_keys(&needed, rect.width(), &[4, 3, 2, 5, 1]);
        ui.add_space(S1);
        let mut clicked = None;
        let mut left = rect.left();
        // Las teclas que ahora no hacen nada (enviar sin texto, parar sin turno, `/` con texto) no llevan la mano.
        let active = [!self.input.trim().is_empty() || !self.attachments.is_empty(), self.state.busy && self.engine.is_some(), true, true, self.input.is_empty(), true, true];
        // Si la tecla «Copiar» no cabe, la lista sale en la esquina del panel, no sobre un botón que ya no está.
        self.copy_button = egui::Rect::NOTHING;
        for k in shown {
            let (key, label) = &keys[k];
            let cell = egui::Rect::from_min_size(egui::pos2(left, rect.top()), vec2(needed[k] * unit, rect.height()));
            left = cell.right();
            let resp = ui.interact(cell, id.with(("tecla", k)), egui::Sense::click());
            let resp = if active[k] { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
            let lit = active[k] && resp.hovered();
            let p = ui.painter_at(cell);
            let g = p.layout_no_wrap(key.to_string(), font.clone(), rgb(c.fg));
            p.galley(egui::pos2(cell.left() + S1, cell.center().y - g.size().y / 2.0), g.clone(), rgb(c.fg));
            let band = egui::Rect::from_min_max(egui::pos2(cell.left() + g.size().x + S1 * 2.0, cell.top()), egui::pos2(cell.right() - S1, cell.bottom()));
            p.rect_filled(band, 0.0, rgb(if lit { c.focus_bg } else { c.band_bg }));
            let (fg, g) = if lit { (c.focus_fg, p.layout_no_wrap(label.to_string(), font.clone(), rgb(c.focus_fg))) } else { (c.band_fg, p.layout_no_wrap(label.to_string(), font.clone(), rgb(c.band_fg))) };
            p.with_clip_rect(band).galley(egui::pos2(band.left() + S1, band.center().y - g.size().y / 2.0), g, rgb(fg));
            if *key == "?" {
                egui::Popup::menu(&resp).show(|ui| keys_grid(ui, pal));
            } else if k == 5 {
                paint_copy_icon(&p, egui::pos2((cell.left() + band.left()) / 2.0, cell.center().y), copied, rgb(c.fg));
                self.copy_button = cell;
                if resp.on_hover_text(COPY_TIP).clicked() {
                    out.push(ChatAction::QuickCopy);
                }
            } else if resp.clicked() {
                clicked = Some(k);
            }
        }
        match clicked.filter(|&k| active[k]) {
            Some(0) => self.send_input(out),
            Some(1) if self.interrupt() => out.push(ChatAction::Interrupted),
            Some(2) => self.cycle_mode(),
            // `/` solo abre su menú al principio del mensaje (`active[4]`).
            Some(k @ (3 | 4)) => {
                let (sep, trigger) = if k == 3 { (!self.input.is_empty() && !self.input.ends_with(char::is_whitespace), "@") } else { (false, "/") };
                self.input.push_str(&format!("{}{trigger}", if sep { " " } else { "" }));
                let end = self.input.chars().count();
                let mut st = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(end))));
                st.store(ui.ctx(), id);
                ui.memory_mut(|m| m.request_focus(id));
                ui.ctx().request_repaint();
            }
            _ => {}
        }
    }

    /// Fila de pastillas de «Píxel», como el boceto: modelo (menú), modo, cuenta y contexto en letra de píxeles y, a la
    /// derecha, la ayuda de `/` y `@` y el botón «ENVIAR» (o «PARAR» con un turno en marcha).
    fn pixel_pills(&mut self, ui: &mut egui::Ui, pal: &Palette, info: &ChatInfo, out: &mut Vec<ChatAction>) {
        use crate::conversation_view::pix;
        let model = if self.state.model.is_empty() { "MODELO".to_string() } else { chat_state::model_label(&self.state.model).to_uppercase() };
        use crate::pixel_art as art;
        let plain = (pix::tool_border(), pix::TEXT, pix::TOOL_BG);
        let flat = pix::flat();
        let plain = if flat { (pix::tool_border(), pix::dim(), pix::TOOL_BG) } else { plain };
        let r = if flat { flat_pill(ui, &model, plain.0, plain.1, plain.2, Some((&self.state.model, ""))) } else { icon_pill(ui, &model, plain, |c, at| crate::mascot::head(c, at, &self.state.model)) };
        let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Cambiar el modelo");
        let mut chosen = None;
        let current = self.state.model.clone();
        let models = self.model_choices();
        pixel_popup(&r, |ui| {
            ui.ctx().request_repaint_after(crate::mascot::FRAME);
            if models.is_empty() {
                ui.label(RichText::new("Escribe para ver los modelos").color(pal.weak));
            }
            for (m, name) in &models {
                if pixel_item(ui, &name.to_uppercase(), current.contains(m.as_str()), (m, ""), pal.weak).clicked() {
                    chosen = Some(m.clone());
                }
            }
        });
        if let Some(m) = chosen {
            self.set_model(&m);
        }
        let mode = self.state.mode.clone();
        let (label, sprite, color) = match mode.as_str() {
            "" => ("MODO".to_string(), art::SHIELD, pal.weak),
            "auto" => ("AUTO".to_string(), art::BOLT, pix::GOOD),
            m => (m.to_uppercase(), art::SHIELD, pal.wait),
        };
        let border = match mode.as_str() {
            "auto" if flat => pix::GREEN,
            _ => art::blend(pix::tool_border(), color, if mode.is_empty() { 0.0 } else if flat { 1.0 } else { 0.55 }),
        };
        // «Píxel» escribe `AUTO` en su verde claro y los demás modos, en el atenuado.
        let color = if !flat { color } else if mode == "auto" { egui::Color32::from_rgb(0x6d, 0xff, 0xa0) } else { pix::dim() };
        if icon_pill(ui, &label, (border, color, pix::TOOL_BG), |c, at| art::icon(c, at, sprite, color)).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Cambiar el modo de permisos (Shift+Tab)").clicked() {
            self.cycle_mode();
        }
        // Esfuerzo: el muñeco levanta más peso cuanto más esfuerzo (`mascot::paint_character`). Con Codex no sale.
        if !self.acp() {
            let text = if self.effort.is_empty() { "ESFUERZO".to_string() } else { self.effort.to_uppercase() };
            let effort_now = self.effort.clone();
            let r = if flat { flat_pill(ui, &text, plain.0, plain.1, plain.2, Some(("", &effort_now))) } else { icon_pill(ui, &text, plain, |c, at| art::icon(c, at, art::WEIGHT, pix::dim())) };
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Cambiar el esfuerzo (/effort)");
            let mut effort = None;
            let current = self.effort.clone();
            let model = self.state.model.clone();
            pixel_popup(&r, |ui| {
                // Los muñecos se mueven solo mientras el menú está abierto.
                ui.ctx().request_repaint_after(crate::mascot::FRAME);
                for e in EFFORTS {
                    if pixel_item(ui, &e.to_uppercase(), current == e, (&model, e), pal.weak).clicked() {
                        effort = Some(e);
                    }
                }
            });
            if let Some(e) = effort {
                self.set_effort(e, out);
            }
        }
        if let Some(a) = info.account {
            icon_pill(ui, &a.to_uppercase(), plain, |c, at| art::icon(c, at, art::PERSON, pix::dim()));
        }
        if !self.acp() {
            if let Some(c) = info.context {
                let r = context_pill(ui, c);
                self.context_pill(r, out);
            }
            self.pixel_savings_pills(ui, info, pal);
        }
        let busy = self.state.busy;
        let (text, fill, sprite) = if busy { ("PARAR", if flat { pix::RED_FLAT } else { pix::RED }, art::STOP) } else { ("ENVIAR", pix::GREEN, art::PLAY) };
        // Si «ENVIAR», «?» y «Copiar» (del ancho de «?») no caben a la derecha de las pastillas, bajan a otra línea en
        // vez de taparlas.
        if ui.available_size_before_wrap().x < PILL_ICON + pixel_pill_w(text) + pixel_pill_w("?") * 2.0 + S2 * 3.0 {
            ui.end_row();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let empty = self.input.trim().is_empty() && self.attachments.is_empty();
            // La mano solo si el clic hace algo: parar un turno o enviar un mensaje que no está vacío.
            let live = busy || !empty;
            // «Píxel» lo deja siempre en su color macizo, con las letras en blanco.
            let solid = self.skin != Skin::Cosmic;
            let fill = if live || solid { fill } else { art::blend(fill, pix::TOOL_BG, 0.72) };
            let fg = if solid { egui::Color32::WHITE } else if live { art::ink(fill) } else { pal.weak };
            if !flat {
                ui.add_space(crate::skins::PIXEL_SHADOW);
            }
            let r = icon_pill(ui, text, (if flat { fill } else { art::blend(fill, egui::Color32::WHITE, 0.3) }, fg, fill), |c, at| art::icon(c, at, sprite, fg));
            let r = if busy || !empty { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r };
            let r = r.on_hover_text(if busy { "Detener la respuesta (Esc)" } else { "Enviar (Enter)" });
            if r.clicked() {
                if busy {
                    if self.interrupt() {
                        out.push(ChatAction::Interrupted);
                    }
                } else if !empty {
                    self.send_input(out);
                }
            }
            let r = pixel_pill(ui, "?", pix::tool_border(), pal.weak, pix::TOOL_BG).on_hover_text("Atajos del chat");
            pixel_popup(&r, |ui| keys_grid(ui, pal));
            let r = pixel_copy(ui, info.copied, pal.weak);
            self.copy_button = r.rect;
            if r.on_hover_text(COPY_TIP).clicked() {
                out.push(ChatAction::QuickCopy);
            }
            if flat {
                let (s, help) = (crate::skins::PIXEL_PX, "/ ÓRDENES · @ FICHEROS");
                if ui.available_size_before_wrap().x > crate::pixel_font::width(help, s) + S2 {
                    let (rect, _) = ui.allocate_exact_size(vec2(crate::pixel_font::width(help, s), crate::pixel_font::height(s)), egui::Sense::hover());
                    crate::pixel_font::paint(ui.painter(), rect.min, help, s, pal.weak);
                }
                return;
            }
            // Solo si cabe en lo que queda de la fila: en un panel estrecho taparía las pastillas.
            let help = ui.painter().layout_no_wrap("/ órdenes · @ ficheros".into(), egui::FontId::monospace(SMALL), pal.weak);
            if ui.available_size_before_wrap().x > help.size().x + S3 {
                ui.add_space(S1);
                ui.add(Label::new(help).selectable(false));
            }
        });
    }

    /// El turno en marcha en «Píxel», sobre el cuadro de escribir: el muñeco anda y `text` va en su nube de pensamiento.
    fn pixel_working(&self, ui: &mut egui::Ui, text: &str) {
        use crate::conversation_view::pix;
        use crate::mascot;
        const PX: f32 = crate::pixel_art::P;
        let (model, effort) = (&self.view.character.0, &self.view.character.1);
        if pix::flat() {
            // «Píxel»: el muñeco andando y, a su lado, el verbo.
            let sprite = vec2(44.0, 34.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), sprite.y), egui::Sense::hover());
            mascot::paint_character(ui.painter(), egui::Rect::from_min_size(rect.min, sprite), model, effort, mascot::Pose::Thinking, ui.input(|i| i.time));
            crate::pixel_art::text_in(&ui.painter().with_clip_rect(rect), rect, rect.left() + sprite.x + S2, text, pix::ACCENT, None);
            return;
        }
        let cloud = vec2(crate::pixel_font::width(text, crate::skins::PIXEL_PX) + 40.0, 36.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), cloud.y.max(mascot::height(model, effort, PX)) + S1), egui::Sense::hover());
        let feet = egui::pos2(rect.left() + 13.0 * PX, rect.bottom() - 4.0).round();
        let mut c = crate::pixel_art::Canvas::default();
        // Donde no caben los dos, solo la nube.
        let column = crate::conversation_view::STAND_COLUMN;
        let (column, tail) = if rect.width() < column + cloud.x { (0.0, Tail::None) } else { (column, Tail::Left(TAIL_Y)) };
        if column > 0.0 {
            c.rect(feet.x - 12.0, feet.y, 24.0, PX, pix::OUTLINE);
            mascot::character(&mut c, feet, PX, false, (model, effort), mascot::Pose::Thinking, ui.input(|i| i.time));
        }
        let at = egui::Rect::from_min_size(egui::pos2(rect.left() + column, rect.top()), cloud);
        crate::pixel_balloon::paint(&mut c, Balloon::Thought, at, pix::CLAUDE_BG, pix::INPUT_BORDER, tail, rect);
        let p = ui.painter().with_clip_rect(rect.expand(S1).intersect(ui.clip_rect()));
        c.paint(&p);
        crate::pixel_art::text_in(&p, at, at.left() + 20.0, text, pix::ACCENT, Some(pix::INK));
        ui.add_space(S1);
    }

    /// Alto del suelo de «Cosmic»: el muñeco con su pesa, lo que salta y la hierba.
    fn ground_h(&self) -> f32 {
        let (model, effort) = &self.view.character;
        crate::mascot::height(model, effort, GROUND_SCALE) + GROUND_SCALE * 4.0 + TURF
    }

    /// El suelo de «Cosmic» sobre el cuadro de escribir: colinas, hierba y, por ella, el muñeco: anda mientras Claude trabaja,
    /// salta con «!» si espera un permiso, celebra el fin del turno con chispas y, sin nada que hacer, se sienta o duerme. A la
    /// izquierda, qué hace y cuánto lleva; el muñeco no pasa por encima. `scene`: el hueco de la lista de formas detrás de todo.
    fn pixel_ground(&mut self, ui: &mut egui::Ui, scene: egui::layers::ShapeIdx, now: std::time::Instant, max_input: f32) {
        use crate::conversation_view::pix;
        use crate::mascot::{self, Pose};
        use crate::pixel_art as art;
        const SCALE: f32 = GROUND_SCALE;
        let pose = self.view.pose;
        let who = self.view.character.clone();
        let who = (who.0.as_str(), who.1.as_str());
        let text = match (pose, self.busy_since) {
            (Pose::Waiting, _) => Some(("TE ESPERA".to_string(), pix::AMBER)),
            (_, Some(since)) => {
                let secs = now.saturating_duration_since(since).as_secs();
                Some((format!("{}… {secs} S", working_verb(secs).to_uppercase()), pix::ACCENT))
            }
            _ => None,
        };
        // En un panel muy bajo no hay escenario: solo el texto.
        let low = max_input < GROUND_MIN_H;
        if low && text.is_none() {
            return;
        }
        let h = if low { S2 * 3.0 } else { self.ground_h() };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
        let grass = (rect.bottom() - TURF).round();
        let sky = if low { rect } else { rect.with_max_y(grass) };
        // El sitio del texto se reserva siempre: así el muñeco no cambia de sitio al empezar ni al acabar un turno.
        // En un panel donde no cabrían los dos, el muñeco solo sale cuando no hay texto.
        let room = crate::pixel_font::width("ELUCUBRANDO… 100 S", crate::skins::PIXEL_PX) + S3;
        let from = rect.left() + if text.is_none() && rect.width() < room + GROUND_SCALE * 50.0 { 0.0 } else { room };
        if let Some((text, color)) = &text {
            let line = egui::Rect::from_center_size(sky.center(), vec2(sky.width(), S2 * 2.0));
            art::text_in(&ui.painter().with_clip_rect(rect), line, rect.left() + 2.0, text, *color, Some(pix::INK));
        }
        if low {
            return;
        }
        let bottom = ui.max_rect().bottom() + S2;
        let wide = rect.x_range().expand(S3);
        let all = egui::Rect::from_x_y_ranges(wide, ui.clip_rect().top().min(grass - 100.0)..=bottom.max(rect.bottom()));
        ui.painter().with_clip_rect(all).set(scene, art::ground(ui.ctx(), wide, grass, all.bottom()));
        // El muñeco va y viene entre el texto y el borde; su sitio sale de lo andado, así que al parar se queda donde está.
        let walking = pose == Pose::Thinking;
        if walking {
            self.walk.0 += self.walk.1.map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f32().min(0.1) * WALK_SPEED);
        }
        self.walk.1 = walking.then_some(now);
        let half = 20.0 * SCALE;
        let (a, b) = (from + half, rect.right() - half - S2);
        if b <= a {
            return;
        }
        let (x, flip) = walk_at(self.walk.0, b - a);
        let feet = egui::pos2(a + (x / SCALE).round() * SCALE, grass).round();
        let mut c = art::Canvas::default();
        // Sombra en la hierba.
        c.rect(feet.x - 14.0, grass, 28.0, 2.0, pix::INK.gamma_multiply(0.45));
        let t = ui.input(|i| i.time);
        match pose {
            Pose::Idle => {
                let asleep = self.ended_at.is_none_or(|at| now.saturating_duration_since(at) > NAP_AFTER);
                mascot::resting(&mut c, feet, SCALE, who, asleep);
            }
            _ => mascot::character(&mut c, feet, SCALE, flip, who, pose, t),
        }
        if walking && (t * 6.0) as i64 % 2 == 0 {
            // Polvo detrás de los pies.
            let back = if flip { 16.0 } else { -20.0 };
            c.rect(feet.x + back, grass - 4.0, 4.0, 2.0, pix::dim().gamma_multiply(0.5));
            c.rect(feet.x + back * 1.3, grass - 6.0, 2.0, 2.0, pix::dim().gamma_multiply(0.35));
        }
        if let (Pose::Done, Some(at)) = (pose, self.ended_at) {
            let age = now.saturating_duration_since(at).as_secs_f32() / mascot::DONE_FOR.as_secs_f32();
            art::sparks(&mut c, feet - vec2(0.0, 14.0), h - 26.0, age);
        }
        c.paint(&ui.painter().with_clip_rect(rect.expand2(vec2(S3, 0.0))));
    }

    fn permission_card(&mut self, ui: &mut egui::Ui, p: &Permission, (theme, pal, look): (&Theme, &Palette, &Look), digit: Option<u8>, out: &mut Vec<ChatAction>) {
        let color = match look.skin {
            Skin::Retro => rgb(look.accent),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => rgb(crate::skins::chrome(Skin::Pixel, theme, pal).wait),
            _ => pal.wait,
        };
        card_as(ui, (theme, pal, look), color, Balloon::Alert, |ui| {
            ui.set_min_width(ui.available_width());
            card_title(ui, look, &format!("{} pide permiso: {}", self.agent_name(), p.tool), color);
            let retro = look.skin == Skin::Retro;
            let summary = conversation::summary(&p.tool, &p.input);
            if look.skin == Skin::PixelNew && !summary.is_empty() {
                // Lo que se va a ejecutar, hundido y en grande: es lo que hay que leer antes de permitir.
                ui.add_space(S1);
                crate::conversation_view::pixel_inset(ui, |ui| ui.add(Label::new(RichText::new(summary).monospace().size(TEXT).color(crate::conversation_view::pix::TEXT)).wrap()));
                ui.add_space(S1);
            } else if !summary.is_empty() {
                let text = RichText::new(summary).monospace().size(SMALL);
                ui.add(Label::new(if retro { text.color(crate::skins::retro::CMD) } else { text }).wrap());
            }
            if let Some(d) = &p.description {
                ui.add(Label::new(RichText::new(d.as_str()).size(SMALL).color(if retro { crate::skins::retro::WHY } else { pal.weak })).wrap());
            }
            // El motivo de un hook (la guardia), en el color de la tarjeta; Claude Code a veces ya lo pone en `description`.
            if let Some(r) = p.reason.as_deref().filter(|r| !p.description.as_deref().is_some_and(|d| d.contains(r))) {
                ui.add(Label::new(RichText::new(r).size(SMALL).strong().color(color)).wrap());
            }
            ui.add_space(S1);
            // Como el boceto: en «Retro», «Permitir» relleno de ámbar; en «Píxel», «Permitir» verde y «Denegar» rojo.
            use crate::conversation_view::pix;
            let (yes, no) = match look.skin {
                Skin::Retro => (Some((rgb(look.accent), crate::skins::retro::ON_AMBER)), None),
                Skin::Pixel | Skin::PixelNew | Skin::Cosmic => (Some((pix::GREEN, egui::Color32::WHITE)), Some((pix::RED, egui::Color32::WHITE))),
                _ => (None, None),
            };
            let ready = self.card_ready(&p.id);
            // Con un agente ACP, un botón por opción del agente, en su orden y con su nombre; 1, 2, 3… las eligen.
            if self.acp() {
                let options = acp::options(p);
                let mut chosen = digit.and_then(|d| acp_pick(&options, d));
                ui.horizontal_wrapped(|ui| {
                    for (k, o) in options.iter().enumerate() {
                        let fill = match option_style(&o.kind) {
                            Some(true) => yes,
                            Some(false) => no,
                            None => None,
                        };
                        if button_with(ui, look, &format!("{}  {}", k + 1, o.name), true, fill).clicked() && ready {
                            chosen = Some(o.id.clone());
                        }
                    }
                });
                if let Some(id) = chosen {
                    self.answer(&p.id, Answer::Select(id), out);
                }
                return;
            }
            // `default_to_no`: las teclas 1 y 2 no aprueban, solo el clic.
            let digit = digit.filter(|d| !p.default_no || *d == 3);
            ui.horizontal_wrapped(|ui| {
                if button_with(ui, look, "1  Permitir", true, yes).clicked() && ready || digit == Some(1) {
                    self.answer(&p.id, Answer::Allow { input: p.input.clone(), permissions: None }, out);
                }
                let always = !p.no_always && p.suggestions.as_array().is_some_and(|a| !a.is_empty());
                if always && (button(ui, look, "2  Permitir siempre en esta sesión", true).clicked() && ready || digit == Some(2)) {
                    self.answer(&p.id, Answer::Allow { input: p.input.clone(), permissions: Some(p.suggestions.clone()) }, out);
                }
                if button_with(ui, look, "3  Denegar", true, no).clicked() && ready || digit == Some(3) {
                    let message = if self.deny.trim().is_empty() { "El usuario lo ha denegado".to_string() } else { self.deny.clone() };
                    self.answer(&p.id, Answer::Deny { message }, out);
                }
            });
            ui.add(TextEdit::singleline(&mut self.deny).hint_text("Qué hacer en su lugar (al denegar)").desired_width(f32::INFINITY));
        });
    }

    /// Tarjeta de una pregunta de Claude (`AskUserQuestion`): cada opción con su número (clic o tecla) y su vista
    /// previa en Markdown, y un campo para otra respuesta. Una sola pregunta de una opción se contesta con el clic; si
    /// no, con «Responder» cuando todas tienen respuesta.
    fn question_card(&mut self, ui: &mut egui::Ui, p: &Permission, (theme, pal, look): (&Theme, &Palette, &Look), digit: Option<u8>, out: &mut Vec<ChatAction>) {
        let questions = p.input["questions"].as_array().cloned().unwrap_or_default();
        if self.question.as_ref().is_none_or(|q| q.id != p.id) {
            self.question = Some(Question::new(&p.id, &questions));
        }
        let Some(mut q) = self.question.take() else { return };
        let mut send = false;
        let live = self.card_ready(&p.id);
        let color = match look.skin {
            Skin::Retro => rgb(look.accent),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::conversation_view::pix::USER_BORDER,
            _ => pal.claude,
        };
        card(ui, (theme, pal, look), color, |ui| {
            ui.set_min_width(ui.available_width());
            card_title(ui, look, "Claude pregunta", color);
            // La tecla de número va a la primera pregunta sin contestar.
            let target = (0..questions.len()).find(|&k| q.picks[k].is_empty() && q.other[k].trim().is_empty());
            for (k, item) in questions.iter().enumerate() {
                ui.add_space(S1);
                if let Some(h) = item["header"].as_str() {
                    ui.label(RichText::new(h).size(SMALL).color(pal.weak));
                }
                ui.add(Label::new(RichText::new(item["question"].as_str().unwrap_or_default()).size(TEXT)).wrap());
                let multi = item["multiSelect"].as_bool().unwrap_or(false);
                for (n, opt) in item["options"].as_array().into_iter().flatten().enumerate() {
                    let label = opt["label"].as_str().unwrap_or_default();
                    let chosen = q.picks[k].contains(&n);
                    let key = target == Some(k) && digit == Some(n as u8 + 1);
                    if ui.selectable_label(chosen, RichText::new(format!("{}  {label}", n + 1)).size(TEXT)).clicked() && live || key {
                        q.pick(k, n, multi);
                        send |= questions.len() == 1 && !multi;
                    }
                    if let Some(d) = opt["description"].as_str() {
                        ui.add(Label::new(RichText::new(d).size(SMALL).color(pal.weak)).wrap());
                    }
                    if let Some(blocks) = q.previews.get(k).and_then(|v| v.get(n)).and_then(Option::as_ref) {
                        Frame::NONE.fill(pal.bar_bg).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, |ui| {
                            for (b, block) in blocks.iter().enumerate() {
                                crate::viewer::block_ui(ui, (k << 20) | (n << 10) | b, block, None, SMALL, theme, true, None);
                            }
                        });
                    }
                }
                ui.add(TextEdit::singleline(&mut q.other[k]).hint_text("Otra respuesta").desired_width(f32::INFINITY));
            }
            ui.add_space(S1);
            ui.horizontal(|ui| {
                let ready = (0..questions.len()).all(|k| !q.picks[k].is_empty() || !q.other[k].trim().is_empty());
                send |= button(ui, look, "Responder", ready).clicked() && live;
                if button(ui, look, "No contestar", true).clicked() && live {
                    self.answer(&p.id, Answer::Deny { message: "El usuario no ha contestado la pregunta".into() }, out);
                }
            });
        });
        if send {
            let picks = q.answers(&questions);
            self.answer(&p.id, Answer::Allow { input: chat_state::question_answer(&p.input, &picks), permissions: None }, out);
        } else if self.state.permission.is_some() {
            self.question = Some(q);
        }
    }

    /// Tarjeta de un mensaje propuesto (`proposal::Proposal`) sobre el cuadro de escribir, con «Enviar», «Editar» y
    /// «Descartar» (`proposal_card`). `input` es el cuadro de escribir, que «Editar» rellena con el texto.
    #[allow(clippy::too_many_arguments)]
    fn proposal_card(&mut self, ui: &mut egui::Ui, p: &crate::proposal::Proposal, n: usize, parts: (&Theme, &Palette, &Look), max_h: f32, input: egui::Id, out: &mut Vec<ChatAction>) {
        let (title, origin) = card_origin(p, "Mensaje propuesto");
        let extra = counts(p, n);
        let choice = proposal_card(ui, parts, &title, origin, &extra, &p.text, max_h, &["Enviar", "Editar", "Descartar"], p.shown_at).map(|i| [ProposalChoice::Send, ProposalChoice::Edit, ProposalChoice::Drop][i]);
        match choice {
            Some(ProposalChoice::Send) => out.extend(self.send_external(&p.text)),
            Some(ProposalChoice::Edit) => {
                self.input = p.text.clone();
                let mut st = egui::text_edit::TextEditState::load(ui.ctx(), input).unwrap_or_default();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(p.text.chars().count()))));
                st.store(ui.ctx(), input);
                ui.memory_mut(|m| m.request_focus(input));
            }
            _ => {}
        }
        out.extend(choice.map(ChatAction::Proposal));
    }
}

/// Respuestas en curso a una pregunta de Claude: opciones elegidas y texto libre por pregunta, y la vista previa de
/// cada opción ya parseada (se parsea una vez, al llegar la pregunta).
struct Question {
    id: String,
    picks: Vec<Vec<usize>>,
    other: Vec<String>,
    previews: Vec<Vec<Option<Vec<crate::markdown::Block>>>>,
}

impl Question {
    fn new(id: &str, questions: &[serde_json::Value]) -> Question {
        let previews = questions
            .iter()
            .map(|q| q["options"].as_array().into_iter().flatten().map(|o| o["preview"].as_str().map(crate::markdown::parse)).collect())
            .collect();
        Question { id: id.into(), picks: vec![vec![]; questions.len()], other: vec![String::new(); questions.len()], previews }
    }

    /// Elige la opción `n` de la pregunta `k` (o la quita, con varias). Borra la otra respuesta escrita: si no, se
    /// enviaría ese texto y no la opción pulsada.
    fn pick(&mut self, k: usize, n: usize, multi: bool) {
        self.other[k].clear();
        let p = &mut self.picks[k];
        match (multi, p.iter().position(|&x| x == n)) {
            (true, Some(i)) => {
                p.remove(i);
            }
            (true, None) => p.push(n),
            (false, _) => *p = vec![n],
        }
    }

    /// Pregunta → respuesta: el texto libre si lo hay; si no, las etiquetas elegidas separadas por comas.
    fn answers(&self, questions: &[serde_json::Value]) -> Vec<(String, String)> {
        questions
            .iter()
            .enumerate()
            .map(|(k, q)| {
                let labels: Vec<&str> = self.picks[k].iter().filter_map(|&n| q["options"][n]["label"].as_str()).collect();
                let answer = if self.other[k].trim().is_empty() { labels.join(", ") } else { self.other[k].trim().to_string() };
                (q["question"].as_str().unwrap_or_default().to_string(), answer)
            })
            .collect()
    }
}

/// Quita de la entrada un Enter sin modificadores y dice si lo había. `consume_key(NONE, Enter)` sola también quita
/// `Shift+Enter`: egui compara los modificadores de forma lógica y no cuenta un Shift de más.
fn take_plain_enter(i: &mut egui::InputState) -> bool {
    let plain = i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Enter, pressed: true, modifiers, .. } if modifiers.is_none()));
    plain && i.consume_key(Modifiers::NONE, Key::Enter)
}

/// Quita de la entrada de este frame un número del 1 al 9 tecleado y lo devuelve.
fn take_digit(ui: &mut egui::Ui) -> Option<u8> {
    ui.input_mut(|i| {
        let pos = i.events.iter().position(|e| matches!(e, egui::Event::Text(t) if t.len() == 1 && t.as_bytes()[0].is_ascii_digit() && t != "0"))?;
        let egui::Event::Text(t) = i.events.remove(pos) else { return None };
        Some(t.as_bytes()[0] - b'0')
    })
}

/// Recuadro de las tarjetas y ventanas del chat con `border`: en «Clásico» y «Terminal», un marco fino; en «Retro»,
/// doble borde sobre el fondo, como el boceto; en «Píxel», una caja de `paint_pixel_box`. En «Retro» y «Píxel», con
/// los widgets de la skin (`module_view::style`).
/// «×3» (disparos juntados) y «1 de 2» (propuestas del mismo panel) de una tarjeta de propuesta; vacío si no hay.
pub(crate) fn counts(p: &crate::proposal::Proposal, n: usize) -> String {
    [(p.count > 1).then(|| format!("×{}", p.count)), (n > 1).then(|| format!("1 de {n}"))].into_iter().flatten().collect::<Vec<_>>().join("  ")
}

/// Título y línea de origen de una tarjeta de propuesta. Una regla: «Regla «X» propone:» (su nombre es corto). La API
/// local: `title` y, debajo, «De <origen>» en una línea que se parte (el título de una sesión no cabe en la letra de
/// «Píxel» ni de «Retro», que no se parte).
pub(crate) fn card_origin<'a>(p: &'a crate::proposal::Proposal, title: &str) -> (String, Option<&'a str>) {
    if p.reply.is_some() { (title.to_string(), Some(p.origin.as_str())) } else { (format!("{} propone:", p.origin), None) }
}

/// Tarjeta de propuesta (reglas y API local) en la skin de `look`: `title`, `origin` (quién propone, en el color de
/// aviso de la skin), `extra` en gris, `body`
/// entero con barra si pasa de `max_h` y `buttons`. El primer botón va relleno («Enviar», «Abrir») y el último, en
/// rojo en «Píxel» («Descartar»). Devuelve el botón pulsado. Los botones solo responden al ratón (`clicked_by`: ni
/// Enter ni Espacio los pulsan) y no aceptan clics hasta `CARD_KEYS_DELAY` después de `shown_at`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn proposal_card(ui: &mut egui::Ui, (theme, pal, look): (&Theme, &Palette, &Look), title: &str, origin: Option<&str>, extra: &str, body: &str, max_h: f32, buttons: &[&str], shown_at: Option<std::time::Instant>) -> Option<usize> {
    use crate::conversation_view::pix;
    let chrome = crate::skins::chrome(look.skin, theme, pal);
    // Borde y título: el azul del cuadro de escribir en «Clásico», el acento del tema en «Terminal», ámbar en
    // «Retro» y el lila de los mensajes del usuario en «Píxel».
    let color = match look.skin {
        Skin::Clasico => rgb(crate::skins::blue(theme)),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => pix::USER_BORDER,
        Skin::Terminal | Skin::Retro => rgb(look.accent),
    };
    let first_fill = match look.skin {
        Skin::Clasico => Some((rgb(chrome.focus_bg), rgb(chrome.focus_fg))),
        Skin::Retro => Some((rgb(look.accent), crate::skins::retro::ON_AMBER)),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => Some((pix::GREEN, egui::Color32::WHITE)),
        Skin::Terminal => None,
    };
    let last_fill = (look.skin.is_pixel()).then_some((pix::RED, egui::Color32::WHITE));
    let now = std::time::Instant::now();
    let ready = chat_state::card_keys_ready(shown_at.unwrap_or(now), now);
    if !ready {
        ui.ctx().request_repaint_after(chat_state::CARD_KEYS_DELAY.saturating_sub(now.saturating_duration_since(shown_at.unwrap_or(now))));
    }
    let mut choice = None;
    card(ui, (theme, pal, look), color, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            card_title(ui, look, title, color);
            if !extra.is_empty() {
                ui.label(RichText::new(crate::module_view::caption(look, extra)).size(SMALL).color(rgb(look.weak)));
            }
        });
        if let Some(o) = origin {
            ui.add(Label::new(RichText::new(format!("De {o}")).size(TEXT).strong().color(rgb(chrome.wait))).wrap());
        }
        ScrollArea::vertical().id_salt("propuesta").max_height(max_h).show(ui, |ui| {
            ui.add(Label::new(RichText::new(body).size(TEXT)).wrap());
        });
        ui.add_space(S1);
        ui.horizontal_wrapped(|ui| {
            for (i, label) in buttons.iter().enumerate() {
                let fill = if i == 0 { first_fill } else if i + 1 == buttons.len() { last_fill } else { None };
                if button_with(ui, look, label, ready, fill).clicked_by(egui::PointerButton::Primary) {
                    choice = Some(i);
                }
            }
        });
    });
    choice
}

pub(crate) fn card<R>(ui: &mut egui::Ui, parts: (&Theme, &Palette, &Look), border: egui::Color32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    card_as(ui, parts, border, Balloon::Speech, add)
}

/// `card` con la forma de `kind` en «Píxel»: una caja o, si es `Alert`, un globo de aviso.
fn card_as<R>(ui: &mut egui::Ui, (theme, pal, look): (&Theme, &Palette, &Look), border: egui::Color32, kind: Balloon, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    if !matches!(look.skin, Skin::Retro | Skin::Pixel | Skin::PixelNew | Skin::Cosmic) {
        return Frame::NONE.stroke(Stroke::new(LINE, border)).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, add).inner;
    }
    let bg = ui.painter().add(egui::Shape::Noop);
    let chrome = crate::skins::chrome(look.skin, theme, pal);
    let alert = matches!(look.skin, Skin::Pixel | Skin::PixelNew) && kind == Balloon::Alert;
    let r = Frame::NONE.inner_margin(if alert { kind.margin() } else { Margin::same(S3 as i8) }).show(ui, |ui| {
        crate::module_view::style(ui, look, &chrome);
        if look.skin == Skin::Retro {
            // Botones del boceto: borde y texto ámbar; al pasar el ratón, rellenos de ámbar.
            let amber = rgb(look.accent);
            let w = &mut ui.visuals_mut().widgets;
            for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
                v.bg_stroke.color = amber;
                v.fg_stroke.color = amber;
            }
            for v in [&mut w.hovered, &mut w.active] {
                v.weak_bg_fill = amber;
                v.fg_stroke.color = crate::skins::retro::ON_AMBER;
            }
        }
        add(ui)
    });
    let rect = r.response.rect;
    let shape = if alert {
        let mut c = crate::pixel_art::Canvas::default();
        crate::pixel_balloon::paint(&mut c, kind, rect, crate::conversation_view::pix::CLAUDE_BG, border, Tail::None, rect);
        c.shape()
    } else if look.skin.is_pixel() {
        let mut c = crate::pixel_art::Canvas::default();
        crate::pixel_art::boxed(&mut c, rect, crate::conversation_view::pix::CLAUDE_BG, border, crate::pixel_art::Level::High);
        c.shape()
    } else {
        // `border: 3px double` del boceto: dos rayas de 1 px con 1 px entre ellas.
        let line = |r| egui::Shape::rect_stroke(r, 0.0, Stroke::new(LINE, border), egui::StrokeKind::Inside);
        egui::Shape::Vec(vec![egui::Shape::rect_filled(rect, 0.0, rgb(look.bg)), line(rect), line(rect.shrink(LINE * 2.0))])
    };
    ui.painter().set(bg, shape);
    r.inner
}

/// Título de una tarjeta o ventana: en «Píxel», en letra de píxeles; en «Retro», en mayúsculas; si no, en negrita.
fn card_title(ui: &mut egui::Ui, look: &Look, text: &str, color: egui::Color32) {
    if matches!(look.skin, Skin::Retro | Skin::Pixel | Skin::PixelNew | Skin::Cosmic) {
        title_ui(ui, look, text, color);
        if look.skin == Skin::Cosmic && ui.layout().is_vertical() {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), S2), egui::Sense::hover());
            let mut c = crate::pixel_art::Canvas::default();
            crate::conversation_view::dots_h(&mut c, r.left(), r.right(), r.top() + 1.0, color.gamma_multiply(0.6));
            c.paint(ui.painter());
        } else if look.skin == Skin::PixelNew && ui.layout().is_vertical() {
            ui.add_space(S1 / 2.0);
        }
    } else {
        ui.label(RichText::new(text).strong().size(TEXT).color(color));
    }
}

/// Botón pequeño con una ✕ dibujada con líneas (las fuentes de egui no la tienen).
pub(crate) fn close_button(ui: &mut egui::Ui, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(SMALL + LINE * 2.0), egui::Sense::click());
    let color = if resp.hovered() { pal.alert } else { pal.weak };
    let r = rect.shrink(S1);
    let stroke = Stroke::new(ICON, color);
    ui.painter().line_segment([r.left_top(), r.right_bottom()], stroke);
    ui.painter().line_segment([r.right_top(), r.left_bottom()], stroke);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}


/// Verbos de la línea de estado del turno: cambian cada `VERB_SECS` segundos, como los de la consola de Claude Code.
const WORKING_VERBS: [&str; 10] =
    ["Pensando", "Cavilando", "Rumiando", "Maquinando", "Hilando", "Barruntando", "Elucubrando", "Trasteando", "Tramando", "Cocinando"];
const VERB_SECS: u64 = 4;

fn working_verb(secs: u64) -> &'static str {
    WORKING_VERBS[(secs / VERB_SECS) as usize % WORKING_VERBS.len()]
}

#[cfg(test)]
mod tests {
    /// `PATHEXT` encuentra `cmd` (`cmd.exe`) y una ruta con `\` es un fichero, sin tocar el `PATH` del proceso (otro test
    /// lo cambia).
    #[cfg(windows)]
    #[test]
    fn on_path_usa_pathext() {
        assert!(super::on_path("cmd"));
        assert!(!super::on_path("codex-acp-que-no-existe"));
        let dir = std::env::temp_dir().join(format!("arusty-onpath-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cmd = dir.join("codex-acp.cmd");
        std::fs::write(&cmd, "").unwrap();
        let ok = super::on_path(&cmd.to_string_lossy());
        let missing = super::on_path(&dir.join("nada.cmd").to_string_lossy());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(ok && !missing);
    }

    #[test]
    fn medidor_de_contexto() {
        assert_eq!(super::ctx_meter(41, 5), "▓▓░░░ 41%");
        assert_eq!(super::ctx_meter(0, 5), "░░░░░ 0%");
        assert_eq!(super::ctx_meter(100, 5), "▓▓▓▓▓ 100%");
        assert_eq!(super::ctx_meter(250, 5), "▓▓▓▓▓ 250%", "pasarse del tope no desborda el medidor");
        assert_eq!(super::context_pct(100_000), 10);
    }

    #[test]
    fn el_muneco_va_y_viene() {
        use super::walk_at;
        assert_eq!([0.0, 30.0, 100.0, 130.0, 200.0].map(|w| walk_at(w, 100.0)), [(0.0, false), (30.0, false), (100.0, true), (70.0, true), (0.0, false)]);
    }

    #[test]
    fn el_verbo_cambia_cada_pocos_segundos() {
        use super::{VERB_SECS, WORKING_VERBS, working_verb};
        assert_eq!(working_verb(0), "Pensando");
        assert_eq!(working_verb(VERB_SECS - 1), "Pensando");
        assert_ne!(working_verb(VERB_SECS), "Pensando");
        assert_eq!(working_verb(VERB_SECS * WORKING_VERBS.len() as u64), "Pensando", "vuelve a empezar");
    }

    use super::*;

    fn launch(account: Option<u32>, scope: bool) -> Launch {
        Launch { program: "claude-falso".into(), account, scope, cwd: "/tmp".into(), agent: stats::Agent::Claude, fork: None, env: vec![], mode: "auto" }
    }

    #[test]
    fn el_ultimo_texto_del_historial_es_respuesta() {
        use crate::conversation::{Item, Reader, Update};
        let mut pane = ChatPane::new("no-existe-0001".into(), String::new(), launch(None, false), || {});
        let (tx, rx) = std::sync::mpsc::channel();
        pane.history = Some(rx);
        let items = vec![Item::User { text: "hola".into(), at_ms: 0 }, Item::Note { text: "**Hola**".into(), author: None, at_ms: 0 }];
        tx.send((Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() }, Reader::new(stats::Agent::Claude))).unwrap();
        pane.poll();
        assert!(matches!(pane.view.items().last(), Some(Item::Reply { .. })), "{:?}", pane.view.items());
    }

    /// Un chat sin proceso `claude` con el historial `items` inyectado (sin leer disco).
    pub(super) fn pane_with_history(items: Vec<crate::conversation::Item>) -> (ChatPane, std::sync::mpsc::Sender<(crate::conversation::Update, crate::conversation::Reader)>) {
        let mut pane = ChatPane::new("no-existe-0003".into(), String::new(), launch(None, false), || {});
        let (tx, rx) = std::sync::mpsc::channel();
        pane.history = Some(rx);
        let _ = items;
        (pane, tx)
    }

    #[test]
    fn una_orden_antes_del_historial_no_oculta_la_conversacion() {
        use crate::conversation::{Item, Reader, Update};
        let (mut pane, tx) = pane_with_history(vec![]);
        let mut out = vec![];
        pane.open_modal("usage", &mut out);
        let items = vec![Item::User { text: "hola".into(), at_ms: 0 }, Item::Reply { text: "qué tal".into(), at_ms: 0 }];
        tx.send((Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() }, Reader::new(stats::Agent::Claude))).unwrap();
        pane.poll();
        assert!(!pane.view.is_hidden(0) && !pane.view.is_hidden(1), "el historial se ve");
        assert_eq!(pane.silent_from, Some(2), "lo que oculta empieza tras el historial");
    }

    #[cfg(unix)]
    #[test]
    fn una_orden_colgada_se_corta() {
        let t = std::time::Instant::now();
        let argv = ["sh", "-c", "echo hola; sleep 30"].map(String::from);
        let text = output_within(&argv, std::path::Path::new("/tmp"), std::time::Duration::from_secs(2));
        assert!(t.elapsed() < std::time::Duration::from_secs(15), "{:?}", t.elapsed());
        assert!(text.starts_with("hola\n") && text.ends_with("cortado."), "{text}");
        assert_eq!(output_within(&["true".to_string()], std::path::Path::new("/tmp"), std::time::Duration::from_secs(10)), "");
    }

    #[test]
    fn elegir_una_orden_de_consola_la_envia_ya() {
        assert!(console_pick(false, "/hooks ", "hooks"));
        assert!(!console_pick(false, "/compact ", "compact"), "va a Claude: se puede añadir texto");
        assert!(!console_pick(false, "/hooks algo más", "hooks"));
        assert!(!console_pick(false, "@src/hooks ", "src/hooks"), "el menú @ no envía");
        for o in ["usage", "config", "settings", "mcp"] {
            assert!(console_pick(false, &format!("/{o} "), o), "/{o} abre su ventana sin otro Enter");
            assert!(!console_pick(true, &format!("/{o} "), o), "con Codex, /{o} va al agente: se puede añadir texto");
        }
        assert!(!console_pick(true, "/hooks ", "hooks"), "Codex no tiene órdenes de consola");
    }

    #[test]
    fn lo_del_movil_pone_auto_antes_del_mensaje() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        pane.state.mode = "default".into();
        assert!(pane.ensure_auto());
        pane.send_external("hola");
        assert_eq!(pane.state.mode, "auto");
        // Sin proceso, el modo se aplica al arrancar (`set_permission_mode`), antes de entregar lo que espera.
        assert_eq!(pane.pending_mode.as_deref(), Some("auto"));
        assert_eq!(pane.outbox.len(), 1);
        // `--resume` conserva el modo de la sesión: el arranque no lo pasa y vale el que fija `set_permission_mode`.
        let (_, argv) = launch_argv(&pane.launch, "s1", false, None, &Savings::default()).unwrap();
        assert!(!argv.iter().any(|a| a == "--permission-mode"), "{argv:?}");
        let (_, fresh) = launch_argv(&pane.launch, "s1", true, None, &Savings::default()).unwrap();
        assert!(fresh.windows(2).any(|w| w == ["--permission-mode", "auto"]), "{fresh:?}");
        let mut codex = ChatPane::new(String::new(), String::new(), codex("no-existe-codex-acp"), || {});
        codex.state.mode = "read-only".into();
        assert!(!codex.ensure_auto(), "Codex tiene sus propios modos");
        assert_eq!(codex.state.mode, "read-only");
    }

    #[test]
    fn plan_con_texto_cambia_el_modo_y_envia_el_texto() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        pane.send_text("/plan revisa el login");
        assert_eq!(pane.state.mode, "plan");
        assert_eq!(pane.outbox, vec![Outgoing::Text("revisa el login".into())], "el texto espera al historial y sale");
    }

    #[test]
    fn una_orden_de_ventana_no_se_envia_con_un_turno_en_marcha() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        pane.state.busy = true;
        let mut out = vec![];
        assert!(!pane.send_silent("/config autoCompact=false", &mut out));
        assert_eq!(pane.silent_from, None);
    }

    #[test]
    fn esc_cierra_la_imagen_de_un_mensaje() {
        let ctx = egui::Context::default();
        let (mut pane, _tx) = pane_with_history(vec![]);
        let tex = ctx.load_texture("t", egui::ColorImage::new([2, 2], vec![egui::Color32::RED; 4]), Default::default());
        pane.view.images.get_mut().open_zoom(tex);
        assert!(!pane.escape(), "no corta el turno");
        assert!(!pane.view.images.get_mut().has_zoom(), "cierra la imagen");
    }

    #[test]
    fn esc_cierra_la_imagen_ampliada() {
        let ctx = egui::Context::default();
        let mut pane = ChatPane::new("no-existe-0002".into(), String::new(), launch(None, false), || {});
        let tex = ctx.load_texture("t", egui::ColorImage::new([2, 2], vec![egui::Color32::RED; 4]), Default::default());
        pane.zoom = Some((0, tex));
        assert!(!pane.escape(), "no corta el turno");
        assert!(pane.zoom.is_none(), "cierra la imagen");
    }

    #[test]
    fn shift_enter_no_envia() {
        let enter = |modifiers| {
            let mut i = egui::InputState::default();
            i.modifiers = modifiers;
            i.events.push(egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers });
            take_plain_enter(&mut i)
        };
        assert!(enter(Modifiers::NONE));
        assert!(!enter(Modifiers::SHIFT), "Shift+Enter salta de línea");
        assert!(!enter(Modifiers::ALT));
    }

    #[test]
    fn elegir_una_opcion_borra_la_otra_respuesta() {
        let questions = [serde_json::json!({"question": "¿Color?", "options": [{"label": "Rojo"}]})];
        let mut q = Question::new("p", &questions);
        q.other[0] = "azul".into();
        q.pick(0, 0, false);
        assert_eq!(q.answers(&questions), [("¿Color?".to_string(), "Rojo".to_string())]);
    }

    #[test]
    fn consola_de_una_sesion_sin_transcript() {
        assert_eq!(console_argv(None, "s1", false), ["claude", "--session-id", "s1"]);
        assert_eq!(console_argv(None, "s1", true), ["claude", "--resume", "s1"]);
        assert_eq!(console_argv(Some(3), "s1", true), ["cswap", "run", "3", "--", "--resume", "s1"]);
    }

    #[test]
    fn el_esfuerzo_elegido_llega_a_claude() {
        let (_, a) = launch_argv(&launch(None, false), "s1", true, Some("max"), &Savings::default()).unwrap();
        assert!(a.windows(2).any(|w| w == ["--effort", "max"]));
        let (_, a) = launch_argv(&launch(None, false), "s1", false, Some("low"), &Savings::default()).unwrap();
        assert!(a.windows(2).any(|w| w == ["--effort", "low"]));
        let (_, a) = launch_argv(&launch(None, false), "s1", false, None, &Savings::default()).unwrap();
        assert!(!a.iter().any(|x| x == "--effort"));
    }

    #[test]
    fn el_esfuerzo_antes_de_arrancar_va_en_la_orden() {
        let mut pane = ChatPane::new("no-existe-0004".into(), String::new(), launch(None, false), || {});
        let mut out = vec![];
        pane.set_effort("xhigh", &mut out);
        assert_eq!(pane.effort, "xhigh");
        assert_eq!(pane.effort_set.as_deref(), Some("xhigh"));
        assert!(!pane.effort_due, "sin proceso no hay nada que enviar: va como --effort al arrancar");
        assert!(out.is_empty());
    }

    #[test]
    fn no_lanza_claude_con_un_id_invalido() {
        for id in ["--dangerously-skip-permissions", "-x"] {
            for fresh in [true, false] {
                assert_eq!(launch_argv(&launch(None, false), id, fresh, None, &Savings::default()), None, "{id:?} {fresh}");
            }
            let fork = Launch { fork: Some(id.into()), ..launch(None, false) };
            assert_eq!(launch_argv(&fork, "s2", true, None, &Savings::default()), None, "fork {id:?}");
        }
        // El panel avisa en vez de lanzar.
        let mut pane = ChatPane::new("-x".into(), String::new(), launch(None, false), || {});
        pane.reader = Some(crate::conversation::Reader::new(stats::Agent::Claude));
        let mut out = vec![];
        pane.start(&mut out);
        assert!(pane.engine.is_none() && !out.iter().any(|a| matches!(a, ChatAction::Started(_))));
    }

    #[test]
    fn argv_de_cada_arranque() {
        let (p, a) = launch_argv(&launch(None, false), "s1", true, None, &Savings::default()).unwrap();
        assert_eq!(p, "claude-falso");
        assert!(a.windows(2).any(|w| w == ["--session-id", "s1"]));
        let (p, a) = launch_argv(&launch(None, false), "s1", false, None, &Savings::default()).unwrap();
        assert_eq!(p, "claude-falso");
        assert!(a.windows(2).any(|w| w == ["--resume", "s1"]));
        let (p, a) = launch_argv(&launch(Some(2), false), "s1", false, None, &Savings::default()).unwrap();
        assert_eq!(p, "cswap");
        assert_eq!(&a[..3], ["run", "2", "--"]);
        let (p, a) = launch_argv(&launch(None, true), "s1", false, None, &Savings::default()).unwrap();
        assert_eq!(p, "systemd-run");
        assert!(a.iter().any(|x| x == "claude-falso"));
        // Con entorno, las variables NO van en el argv (cualquiera lo lee en `/proc/<pid>/cmdline` y `systemd-run`
        // lo deja en el journal): `Chat::spawn_with` las pone en el entorno del proceso.
        let l = Launch { env: vec![("ARUSTY_ENTORNO".into(), "prod".into()), ("TOKEN".into(), "s3cr3t".into())], ..launch(Some(2), true) };
        let (p, a) = launch_argv(&l, "s1", false, None, &Savings::default()).unwrap();
        assert_eq!(p, "systemd-run");
        assert!(!a.iter().any(|x| x.contains("s3cr3t") || x.contains("ARUSTY_ENTORNO") || x == "env"), "{a:?}");
    }

    #[test]
    fn el_arranque_lleva_las_opciones_de_ahorro() {
        let (p, a) = launch_argv(&launch(None, false), "s1", false, None, &Savings { autocompact: "200000" }).unwrap();
        assert_eq!(p, "claude-falso");
        assert!(a.windows(2).any(|w| w == ["--autocompact", "200000"]));
        // Por defecto, 1 millón de tokens.
        let (_, a) = launch_argv(&launch(Some(2), true), "s1", false, None, &Savings::default()).unwrap();
        assert!(a.windows(2).any(|w| w == ["--autocompact", "1000000"]), "{a:?}");
    }

    #[test]
    fn el_contexto_alto_avisa_sin_precio() {
        assert_eq!(context_label(150_000), ("ctx 150k".to_string(), false));
        assert_eq!(context_label(310_000), ("ctx 310k".to_string(), true));
        assert!(cold_text("claude-opus-5-5", 269_000).contains("Reanudar reescribe 269k tokens: ≈2,15 $"));
    }

    #[test]
    fn sin_proceso_los_costes_usan_el_modelo_de_la_ultima_peticion() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let info = ChatInfo { model: "claude-opus-5-5", ..Default::default() };
        assert_eq!(pane.cost_model(&info), "claude-opus-5-5");
        pane.state.model = "claude-sonnet-5".into();
        assert_eq!(pane.cost_model(&info), "claude-sonnet-5", "el del proceso manda");
    }

    #[test]
    fn compactar_y_sesion_fria_en_todas_las_skins() {
        for skin in crate::skins::ALL {
            let (mut pane, _tx) = pane_with_history(vec![]);
            pane.state.model = "claude-opus-5-5".into();
            pane.open_compact();
            pane.set_cold(269_000, String::new(), vec![]);
            let text = pinta_con(&mut pane, skin, Some(310_000)).to_lowercase();
            // En «Píxel» títulos, botones y pastillas van en letra de píxeles (rectángulos, no texto).
            let wants: &[&str] = if skin.is_pixel() {
                &["la caché ha caducado", "≈2,15 $", "compactar pierde detalle"]
            } else {
                &["compactar la conversación", "sesión fría", "sesión nueva con relevo", "≈2,15 $", "autocompactar 1m"]
            };
            for want in wants {
                assert!(text.contains(want), "{skin:?}: falta «{want}» en {text}");
            }
        }
    }

    #[test]
    fn las_pastillas_empiezan_apagadas_y_nada_se_envia_sin_un_clic() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        assert_eq!(pane.savings, Savings::default());
        assert_eq!(pane.savings.autocompact, "1000000");
        // Abrir el formulario, la tarjeta fría y pintar con el contexto alto no envía ni encola nada.
        pane.open_compact();
        pane.set_cold(400_000, String::new(), vec![]);
        for skin in crate::skins::ALL {
            pinta_con(&mut pane, skin, Some(400_000));
        }
        assert!(pane.state.pending.is_empty() && pane.state.queue.is_empty() && pane.outbox.is_empty());
        assert!(pane.compact_form.is_some() && pane.cold.is_some(), "siguen abiertos hasta un clic");
        for want in ["decisiones", "rutas", "comandos", "errores", "pendientes"] {
            assert!(chat_state::COMPACT_DEFAULT.contains(want), "{want}");
        }
    }

    #[test]
    fn la_sesion_nueva_con_relevo_cambia_de_sesion_y_deja_el_borrador() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let mut out = vec![];
        pane.relay("Hecho.", &["src/a.rs".into()], &mut out);
        let Some(ChatAction::Linked(id)) = out.first() else { panic!("sin Linked") };
        assert_ne!(id, "s1");
        assert_eq!(pane.state.session, *id);
        assert!(pane.input.contains("Hecho.") && pane.input.contains("- src/a.rs"));
    }

    #[test]
    fn el_relevo_escrito_abre_una_copia_de_la_base_sin_enviar_nada() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        pane.history = None;
        pane.input = "y mira esto".into();
        pane.state.model = "claude-opus-5-6".into();
        let mut out = vec![];
        pane.relay_to("Objetivo: x".into(), Some("base-1".into()), &mut out);
        assert_eq!(pane.input, format!("{RELAY_HEAD}\n\nObjetivo: x\n\ny mira esto"), "no pierde lo que había escrito");
        assert_eq!(pane.launch.fork.as_deref(), Some("base-1"));
        assert_eq!(pane.pending_model.as_deref(), Some("claude-opus-5-6"), "conserva el modelo");
        assert!(pane.engine.is_none() && pane.outbox.is_empty() && !pane.session_exists());
        let (_, a) = launch_argv(&pane.launch, &pane.state.session, pane.fresh, None, &Savings::default()).unwrap();
        assert!(a.windows(2).any(|w| w == ["--resume", "base-1"]) && a.iter().any(|x| x == "--fork-session"));
    }

    /// Un programa que hace de `claude`: `body` es un guion de sh.
    #[cfg(unix)]
    fn pane_running(name: &str, body: &str) -> (std::path::PathBuf, ChatPane) {
        let dir = std::env::temp_dir().join(format!("arusty-chat-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("claude");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut pane = ChatPane::new("s1".into(), String::new(), Launch { program: script.display().to_string(), ..launch(None, false) }, || {});
        new_history(&mut pane);
        pane.view.margin.claude = true;
        (dir, pane)
    }

    /// El historial de una sesión sin transcript, ya leído.
    #[cfg(unix)]
    fn new_history(pane: &mut ChatPane) {
        let (tx, rx) = mpsc::channel();
        tx.send((Update::default(), Reader::new(stats::Agent::Claude))).unwrap();
        pane.history = Some(rx);
    }

    #[cfg(unix)]
    fn background_task() -> serde_json::Value {
        serde_json::json!({"subtype": "task_started", "task_id": "a0", "description": "Agente", "task_type": "local_agent", "is_backgrounded": true})
    }

    #[cfg(unix)]
    #[test]
    fn una_pregunta_al_margen_no_crea_la_sesion() {
        let (dir, mut pane) = pane_running("margen", "exec cat >/dev/null");
        pane.margin_btw("uno", &mut vec![]);
        pane.poll();
        assert!(pane.engine.is_some() && !pane.session_exists(), "sin mensajes no hay transcript que reanudar en la consola");
        pane.send_text("hola");
        assert!(pane.session_exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// La base puede estar en `bypassPermissions`: la copia nunca hereda su modo, tampoco si hay que hacerla dos veces.
    #[cfg(unix)]
    #[test]
    fn una_copia_que_se_vuelve_a_hacer_conserva_su_modo_de_permisos() {
        let (dir, mut pane) = pane_running("copia", "exec cat >/dev/null");
        pane.start_from_base("base-1".into(), "claude-opus-5-6", 90_000);
        new_history(&mut pane);
        pane.margin_btw("uno", &mut vec![]);
        pane.poll();
        assert!(pane.engine.is_some() && pane.pending_mode.is_none(), "ya se lo ha pedido a este proceso");
        pane.engine_gone("Claude Code se ha cerrado", &mut vec![]);
        assert_eq!(pane.launch.fork.as_deref(), Some("base-1"), "sin mensajes, la copia se hará otra vez");
        assert_eq!((pane.pending_mode.as_deref(), pane.pending_model.as_deref()), (Some(pane.launch.mode), Some("claude-opus-5-6")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn el_relevo_cierra_lo_que_esperaba_de_la_sesion_vieja() {
        let (dir, mut pane) = pane_running("relevo", "exec cat >/dev/null");
        let mut out = vec![];
        pane.margin_btw("uno", &mut out);
        pane.poll();
        pane.send_text("hola");
        pane.state.busy = false;
        assert!(pane.can_relay() && pane.asks.values().any(|a| *a == Ask::Margin(1)));
        pane.activity_event(&background_task());
        assert!(!pane.can_relay(), "el relevo cortaría el agente");
        assert!(pane.relay_tip(&ChatInfo::default()).starts_with("Hay una tarea en segundo plano"));
        pane.relay_to("x".into(), None, &mut out);
        assert!(pane.asks.is_empty() && pane.view.margin.notes.is_empty(), "las notas eran de la otra sesión");
        assert!(!pane.activity.ticking(), "nada queda en marcha para siempre");
        new_history(&mut pane);
        pane.margin_btw("dos", &mut out);
        pane.poll();
        assert!(pane.asks.values().any(|a| *a == Ask::Margin(2)), "la nota de la sesión nueva sale");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn un_mensaje_a_un_proceso_muerto_vuelve_a_la_cola() {
        let (dir, mut pane) = pane_running("muerto", "exit 1");
        pane.margin_btw("uno", &mut vec![]);
        pane.poll();
        pane.activity_event(&background_task());
        // Escribe hasta que el proceso ha cerrado su entrada; `poll` no corre: aún no ha leído `Exited`.
        let t = std::time::Instant::now();
        while pane.engine.is_some() && t.elapsed() < std::time::Duration::from_secs(10) {
            pane.state.busy = false;
            pane.send_text("mi mensaje");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(pane.state.queue.last(), Some(&Outgoing::Text("mi mensaje".into())), "no se pierde");
        assert!(pane.state.exited.is_some() && pane.asks.is_empty() && pane.activity.tasks_running() == 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn el_relevo_conserva_el_modo_y_no_ejecuta_ordenes() {
        for base in [None, Some("base-1".to_string())] {
            for (mode, want) in [("plan", "plan"), ("default", "default"), ("", "default")] {
                let (mut pane, _tx) = pane_with_history(vec![]);
                pane.state.mode = mode.into();
                pane.relay_to("!rm -rf x".into(), base.clone(), &mut vec![]);
                assert_eq!(pane.pending_mode.as_deref(), Some(want));
                assert!(bang::parse(&pane.input).is_none() && !pane.input.starts_with('/'));
            }
        }
    }

    #[test]
    fn sin_sesion_o_con_un_turno_no_hay_relevo() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        assert!(!pane.can_relay(), "historial sin leer");
        pane.history = None;
        assert!(pane.can_relay());
        pane.state.busy = true;
        pane.start_relay("");
        assert!(pane.relay.is_none());
        pane.state.busy = false;
        pane.fresh = true;
        assert!(!pane.can_relay(), "sesión nueva sin mensajes");
    }

    #[test]
    fn la_bifurcacion_copia_la_original_con_el_id_nuevo() {
        let l = Launch { fork: Some("orig".into()), ..launch(Some(2), false) };
        let (p, a) = launch_argv(&l, "nueva", false, None, &Savings::default()).unwrap();
        assert_eq!(p, "cswap", "con la misma cuenta");
        assert!(a.windows(2).any(|w| w == ["--resume", "orig"]));
        assert!(a.iter().any(|x| x == "--fork-session"));
        assert!(a.windows(2).any(|w| w == ["--session-id", "nueva"]));
        assert!(!a.iter().any(|x| x == "--permission-mode"), "conserva el modo de la original");
        let pane = ChatPane::new("nueva".into(), String::new(), l, || {});
        assert!(!pane.session_exists(), "sin arrancar, la sesión nueva aún no existe");
    }

    #[test]
    fn consola_de_una_bifurcacion() {
        assert_eq!(fork_console_argv(None, "o", "n"), ["claude", "--resume", "o", "--fork-session", "--session-id", "n"]);
        assert_eq!(fork_console_argv(Some(3), "o", "n")[..4], ["cswap", "run", "3", "--"]);
    }

    fn textos(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| textos(s, out)),
            _ => {}
        }
    }

    /// Los textos del chat de `skin` tras dos frames de 500 × 600.
    fn pinta(pane: &mut ChatPane, skin: crate::skins::Skin) -> String {
        pinta_con(pane, skin, None)
    }

    fn pinta_con(pane: &mut ChatPane, skin: crate::skins::Skin, context: Option<u64>) -> String {
        let theme = crate::config::Theme::default();
        let look = crate::skins::look(skin, &theme, &crate::themes::palette(&theme));
        let info = ChatInfo { context, ..Default::default() };
        let ctx = egui::Context::default();
        let mut text = String::new();
        for _ in 0..2 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 600.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                pane.ui(ui, 0, &theme, &look, true, &info);
            });
            out.textures_delta.clear();
            text.clear();
            out.shapes.iter().for_each(|c| textos(&c.shape, &mut text));
        }
        text
    }

    /// El cielo y el suelo son de «Cosmic»; «Píxel» pinta su trama de puntos, quieto y con un turno en marcha.
    #[test]
    fn pixel_no_pinta_cielo_ni_suelo() {
        use crate::skins::Skin;
        for (skin, wants) in [(Skin::Pixel, vec!["puntos-pixel"]), (Skin::PixelNew, vec!["puntos-pixel"]), (Skin::Cosmic, vec!["cielo-pixel", "suelo-pixel"])] {
            let theme = crate::config::Theme::default();
            let look = crate::skins::look(skin, &theme, &crate::themes::palette(&theme));
            let (mut pane, _tx) = pane_with_history(vec![]);
            let ctx = egui::Context::default();
            for busy in [false, true] {
                pane.state.busy = busy;
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 900.0))), ..Default::default() };
                ctx.run_ui(input, |ui| drop(pane.ui(ui, 0, &theme, &look, true, &ChatInfo::default()))).textures_delta.clear();
            }
            let mut names: Vec<String> = ctx.tex_manager().read().allocated().map(|(_, t)| t.name.clone()).filter(|n| n.ends_with("-pixel")).collect();
            names.sort();
            assert_eq!(names, wants, "{skin:?}");
        }
    }

    #[test]
    fn tarjetas_y_ventana_en_todas_las_skins() {
        use crate::skins::Skin;
        let permission = |tool: &str, input: serde_json::Value| crate::chat::Permission {
            id: "p1".into(),
            tool: tool.into(),
            input,
            description: Some("Lista la carpeta".into()),
            suggestions: serde_json::json!([{"type": "addRules"}]),
            reason: Some("Guardia: terraform".into()),
            ..Default::default()
        };
        let question = serde_json::json!({"questions": [{"header": "Color", "question": "¿Qué color?", "multiSelect": false,
            "options": [{"label": "Rojo", "description": "Cálido"}, {"label": "Azul", "description": "Frío"}]}]});
        for skin in crate::skins::ALL {
            let mut pane = ChatPane::new("no-existe-0004".into(), String::new(), launch(None, false), || {});
            pane.state.permission = Some(permission("Bash", serde_json::json!({"command": "ls -la"})));
            let text = pinta(&mut pane, skin);
            // En «Píxel» el título y los botones van en letra de píxeles (rectángulos, no texto).
            let title = match skin {
                Skin::Retro => "CLAUDE PIDE PERMISO: BASH",
                Skin::Pixel | Skin::PixelNew | Skin::Cosmic => "ls -la",
                _ => "Claude pide permiso: Bash",
            };
            for want in [title, "ls -la", "Lista la carpeta", "Guardia: terraform"] {
                assert!(text.contains(want), "{skin:?}: falta «{want}» en:\n{text}");
            }
            pane.state.permission = Some(permission("AskUserQuestion", question.clone()));
            let text = pinta(&mut pane, skin);
            for want in ["¿Qué color?", "1  Rojo", "Frío"] {
                assert!(text.contains(want), "{skin:?}: falta «{want}» en:\n{text}");
            }
            pane.state.permission = None;
            pane.modal = Some(LocalModal {
                kind: "config",
                text: "Hecho".into(),
                waiting: false,
                mcp: Some(Ok("github: conectado".into())),
                login: None,
                login_msg: None,
                options: vec![("theme".into(), vec!["dark".into(), "light".into()]), ("model".into(), vec![])],
                choice: HashMap::new(),
                current: Some(Ok(HashMap::new())),
            });
            let text = pinta(&mut pane, skin);
            for want in ["theme", "Hecho", "github: conectado"] {
                assert!(text.contains(want), "{skin:?}: falta «{want}» en:\n{text}");
            }
            // `/mcp`: una fila por servidor, y «Autenticar» en el que lo necesita.
            pane.modal = Some(LocalModal {
                kind: "mcp",
                text: String::new(),
                waiting: false,
                mcp: Some(Ok("claude.ai Slack: https://mcp.slack.com/mcp - ! Needs authentication\njev: npx -y jev-mcp - ✔ Connected\n".into())),
                login: None,
                login_msg: Some("claude.ai Notion: Authentication successful".into()),
                options: vec![],
                choice: HashMap::new(),
                current: None,
            });
            let text = pinta(&mut pane, skin);
            for want in ["claude.ai Slack", "sin autenticar", "jev", "conectado", "Authentication successful"] {
                assert!(text.contains(want), "{skin:?}: falta «{want}» en:\n{text}");
            }
            // En «Píxel» los botones van en letra de píxeles (rectángulos, no texto).
            assert_eq!(text.lines().any(|l| l.trim().eq_ignore_ascii_case("autenticar")), !skin.is_pixel(), "{skin:?}:\n{text}");
        }
    }

    #[test]
    fn un_mensaje_de_fuera_no_ejecuta_bang_ni_ordenes() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let mut acts = pane.send_external("!rm x");
        acts.extend(pane.send_external("/clear"));
        acts.extend(pane.send_external("/config"));
        assert!(pane.runs.is_empty(), "«!» no lanza fish");
        assert!(!acts.iter().any(|a| matches!(a, ChatAction::ToConsole)), "«/clear» no pasa a la consola");
        assert!(pane.modal.is_none(), "«/config» no abre su ventana");
        // Los tres van a Claude como bloques de texto: el primero empieza el turno y los otros entran en él.
        let text = |o: &Outgoing| match o {
            Outgoing::Blocks(b) => b[0]["text"].as_str().map(String::from),
            Outgoing::Text(_) => None,
        };
        let sent: Vec<Option<String>> = pane.outbox.iter().chain(pane.steer_box.iter().map(|s| &s.what)).map(text).collect();
        assert_eq!(sent, [Some("!rm x".into()), Some("/clear".into()), Some("/config".into())]);
    }

    /// Un frame del chat con `events`: textos pintados con su rectángulo y lo que devuelve el chat.
    fn frame(ctx: &egui::Context, pane: &mut ChatPane, info: &ChatInfo, events: Vec<egui::Event>) -> (Vec<(String, egui::Rect)>, Vec<ChatAction>) {
        frame_in(crate::skins::Skin::Clasico, ctx, pane, info, events)
    }

    pub(super) fn frame_in(skin: crate::skins::Skin, ctx: &egui::Context, pane: &mut ChatPane, info: &ChatInfo, events: Vec<egui::Event>) -> (Vec<(String, egui::Rect)>, Vec<ChatAction>) {
        let theme = crate::config::Theme::default();
        let look = crate::skins::look(skin, &theme, &crate::themes::palette(&theme));
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 600.0))), events, ..Default::default() };
        let mut acts = vec![];
        let mut out = ctx.run_ui(input, |ui| acts = pane.ui(ui, 0, &theme, &look, true, info));
        out.textures_delta.clear();
        let mut texts = vec![];
        fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), egui::Rect::from_min_size(t.pos, t.galley.size()))),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        out.shapes.iter().for_each(|c| walk(&c.shape, &mut texts));
        (texts, acts)
    }

    /// Los botones de contestar por puntos escriben en el cuadro sin enviar nada, en todas las skins; con un turno en marcha
    /// o con un mensaje detrás de la respuesta no salen.
    #[test]
    fn contestar_por_puntos_escribe_y_no_envia() {
        use crate::conversation::{Item, Update};
        for skin in crate::skins::ALL {
            let ctx = egui::Context::default();
            let (mut pane, _tx) = pane_with_history(vec![]);
            let info = ChatInfo::default();
            pane.view.push(Update { appended: vec![Item::Reply { text: "Dudas:\n\n1. ¿Uno?\n2. ¿Dos?\n".into(), at_ms: 0 }], ..Default::default() });
            pane.input = "Va".into();
            for _ in 0..4 {
                frame_in(skin, &ctx, &mut pane, &info, vec![]);
            }
            let buttons = |texts: &[(String, egui::Rect)], label: &str| -> Vec<egui::Pos2> { texts.iter().filter(|t| t.0.trim_matches(['[', ']']).eq_ignore_ascii_case(label)).map(|t| t.1.center()).collect() };
            for (label, k, want) in [("no", 1, "Va\n2: no"), ("otra cosa", 0, "Va\n1:  · 2: no")] {
                let pos = buttons(&frame_in(skin, &ctx, &mut pane, &info, vec![]).0, label)[k];
                let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                frame_in(skin, &ctx, &mut pane, &info, vec![egui::Event::PointerMoved(pos), button(true)]);
                let (_, acts) = frame_in(skin, &ctx, &mut pane, &info, vec![button(false)]);
                assert_eq!((pane.input.as_str(), acts.len()), (want, 0), "{skin:?}");
            }
            assert!(!pane.state.busy && pane.state.pending.is_empty(), "no envía");
            // El cursor queda detrás de «1: »: lo que se escribe va ahí.
            frame_in(skin, &ctx, &mut pane, &info, vec![]);
            frame_in(skin, &ctx, &mut pane, &info, vec![egui::Event::Text("tal vez".into())]);
            assert_eq!(pane.input, "Va\n1: tal vez · 2: no", "{skin:?}");
            pane.state.busy = true;
            assert!(buttons(&frame_in(skin, &ctx, &mut pane, &info, vec![]).0, "otra cosa").is_empty(), "{skin:?}: con un turno en marcha");
            pane.state.busy = false;
            pane.view.push(Update { appended: vec![Item::User { text: "vale".into(), at_ms: 0 }], ..Default::default() });
            assert!(buttons(&frame_in(skin, &ctx, &mut pane, &info, vec![]).0, "otra cosa").is_empty(), "{skin:?}: ya contestada");
        }
    }

    #[test]
    fn un_texto_largo_en_el_cuadro_baja_de_linea() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let ctx = egui::Context::default();
        use crate::skins::Skin;
        for (skin, long) in [Skin::Clasico, Skin::Terminal, Skin::Retro, Skin::Pixel, Skin::PixelNew, Skin::Cosmic].into_iter().flat_map(|s| [(s, "palabra ".repeat(60)), (s, format!("http://127.0.0.1:8765/?t={}", "cfdc9a2d".repeat(12)))]) {
            pane.input = long.clone();
            frame_in(skin, &ctx, &mut pane, &ChatInfo::default(), vec![]);
            let (texts, _) = frame_in(skin, &ctx, &mut pane, &ChatInfo::default(), vec![]);
            let r = texts.iter().find(|(t, _)| *t == long).expect("el texto del cuadro").1;
            assert!(r.right() <= 500.0 && r.height() > 30.0, "{skin:?} no baja de línea: {r:?}");
        }
    }

    #[test]
    fn un_mensaje_largo_de_la_conversacion_baja_de_linea() {
        use crate::conversation::{Item, Reader, Update};
        use crate::skins::Skin;
        let long = format!("mira http://127.0.0.1:8765/?t={}", "cfdc9a2d".repeat(12));
        for skin in [Skin::Clasico, Skin::Terminal, Skin::Retro, Skin::Pixel, Skin::PixelNew, Skin::Cosmic] {
            let (mut pane, tx) = pane_with_history(vec![]);
            let items = vec![Item::User { text: long.clone(), at_ms: 0 }, Item::Reply { text: long.clone(), at_ms: 0 }];
            tx.send((Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() }, Reader::new(stats::Agent::Claude))).unwrap();
            pane.poll();
            let ctx = egui::Context::default();
            for _ in 0..3 {
                frame_in(skin, &ctx, &mut pane, &ChatInfo::default(), vec![]);
            }
            let (texts, _) = frame_in(skin, &ctx, &mut pane, &ChatInfo::default(), vec![]);
            assert!(texts.iter().filter(|(t, _)| t.contains("cfdc")).count() >= 2, "{skin:?}: no se pintan los dos mensajes: {texts:?}");
            let wide: Vec<_> = texts.iter().filter(|(t, r)| t.contains("cfdc") && r.right() > 500.0).collect();
            assert!(wide.is_empty(), "{skin:?}: {wide:?}");
        }
    }

    #[test]
    fn seleccionar_entre_negrita_y_texto_copia_lo_arrastrado() {
        use crate::conversation::{Item, Reader, Update};
        let skin = crate::skins::Skin::Pixel;
        // Largo: el trozo en negrita y el código empiezan a mitad de una línea partida.
        let text = "Primero hay un trozo largo de texto normal que ocupa varias líneas en el panel para ver qué pasa al seleccionar. Después viene **algo en negrita** y sigue `un código` y termina con más texto normal hasta el final.";
        let (mut pane, tx) = pane_with_history(vec![]);
        tx.send((Update { appended: vec![Item::Reply { text: text.into(), at_ms: 0 }], agent: Some(stats::Agent::Claude), ..Default::default() }, Reader::new(stats::Agent::Claude))).unwrap();
        pane.poll();
        let ctx = egui::Context::default();
        let theme = crate::config::Theme::default();
        let look = crate::skins::look(skin, &theme, &crate::themes::palette(&theme));
        // Un frame que devuelve cada texto pintado con su galley y su posición, y lo copiado.
        let run = |pane: &mut ChatPane, events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 600.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                pane.ui(ui, 0, &theme, &look, true, &ChatInfo::default());
            });
            out.textures_delta.clear();
            fn walk(shape: &egui::Shape, out: &mut Vec<(std::sync::Arc<egui::Galley>, egui::Pos2)>) {
                match shape {
                    egui::Shape::Text(t) => out.push((t.galley.clone(), t.pos)),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                    _ => {}
                }
            }
            let mut texts = vec![];
            out.shapes.iter().for_each(|c| walk(&c.shape, &mut texts));
            let copied = out.platform_output.commands.into_iter().find_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t),
                _ => None,
            });
            (texts, copied)
        };
        for _ in 0..3 {
            run(&mut pane, vec![]);
        }
        let (texts, _) = run(&mut pane, vec![]);
        // El centro de la letra `n` (en caracteres) de la palabra `word`, en el galley que la pinta.
        let at = |word: &str, n: usize| {
            let (g, pos) = texts.iter().find(|(g, _)| g.text().contains(word)).unwrap_or_else(|| panic!("no se pinta «{word}»"));
            let c = g.text()[..g.text().find(word).unwrap()].chars().count() + n;
            *pos + g.pos_from_cursor(egui::text::CCursor::new(c)).center().to_vec2() + egui::vec2(2.0, 0.0)
        };
        let press = |p, d| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: d, modifiers: Default::default() };
        for ((from, n), (to, m), want) in [(("Primero", 2), ("trozo", 1), "imero hay un t"), (("seleccionar", 2), ("negrita", 3), "leccionar. Después viene algo en neg"), (("sigue", 2), ("termina", 3), "gue un código y ter")] {
            let (a, b) = (at(from, n), at(to, m));
            run(&mut pane, vec![egui::Event::PointerMoved(a), press(a, true)]);
            run(&mut pane, vec![egui::Event::PointerMoved(b)]);
            run(&mut pane, vec![egui::Event::PointerMoved(b), press(b, false)]);
            let (_, copied) = run(&mut pane, vec![egui::Event::Copy]);
            // La barra que sale bajo el texto marcado tapa el principio del arrastre siguiente.
            pane.escape();
            run(&mut pane, vec![]);
            assert_eq!(copied.as_deref(), Some(want), "de «{from}» a «{to}»");
        }
    }

    pub(super) fn click(at: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        let button = egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        vec![egui::Event::PointerMoved(at), button]
    }

    /// Dos permisos a la vez: el segundo ocupa el sitio del primero, y el clic que contestó el primero (o su doble) no
    /// puede aprobar el segundo sin que dé tiempo a leerlo.
    #[test]
    fn un_doble_clic_no_aprueba_el_permiso_siguiente() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let ctx = egui::Context::default();
        let info = ChatInfo::default();
        let ask = |id: &str, cmd: &str| Permission { id: id.into(), tool: "Bash".into(), input: serde_json::json!({ "command": cmd }), ..Default::default() };
        pane.state.on_event(Event::Permission(ask("p1", "ls")));
        pane.state.on_event(Event::Permission(ask("p2", "rm x")));
        frame(&ctx, &mut pane, &info, vec![]);
        pane.deny = "usa otra carpeta".into();
        let (texts, _) = frame(&ctx, &mut pane, &info, vec![]);
        let allow = texts.iter().find(|(t, _)| t == "1  Permitir").expect("botón").1.center();
        let press = |pane: &mut ChatPane| {
            frame(&ctx, pane, &info, click(allow, true));
            frame(&ctx, pane, &info, click(allow, false));
        };
        let old = std::time::Instant::now() - std::time::Duration::from_secs(5);
        pane.card_shown = Some(("p1".into(), old));
        press(&mut pane);
        assert_eq!(pane.state.permission.as_ref().map(|p| p.id.as_str()), Some("p2"), "el primero queda contestado");
        frame(&ctx, &mut pane, &info, vec![]);
        assert!(pane.deny.is_empty(), "lo escrito para el primero no pasa al segundo");
        // La tarjeta del segundo acaba de aparecer: el segundo clic no cuenta.
        pane.card_shown = Some(("p2".into(), std::time::Instant::now() + std::time::Duration::from_secs(3600)));
        press(&mut pane);
        assert!(pane.state.permission.is_some(), "un doble clic no aprueba el segundo");
        pane.card_shown = Some(("p2".into(), old));
        press(&mut pane);
        assert!(pane.state.permission.is_none(), "ya leída, el clic la contesta");
    }

    #[test]
    fn la_propuesta_solo_se_envia_con_un_clic_y_tras_medio_segundo() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let ctx = egui::Context::default();
        let text = "Mensaje propuesto por la regla «R» de Arusty:\nRevisa el último commit.";
        let mut p = crate::proposal::Proposal { count: 3, ..crate::proposal::Proposal::new("Regla «R»".into(), Some(0), text.into()) };
        // Recién aparecida: `shown_at` en el futuro (con `now()` el test fallaba si cuatro frames tardaban medio segundo).
        p.shown_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(3600));
        fn info(p: &crate::proposal::Proposal) -> ChatInfo<'_> {
            ChatInfo { proposal: Some((p, 2)), ..Default::default() }
        }
        frame(&ctx, &mut pane, &info(&p), vec![]);
        let (texts, _) = frame(&ctx, &mut pane, &info(&p), vec![]);
        for want in ["Regla «R» propone:", "×3  1 de 2", "Revisa el último commit."] {
            assert!(texts.iter().any(|(t, _)| t.contains(want)), "falta «{want}» en {texts:?}");
        }
        let enviar = texts.iter().find(|(t, _)| t == "Enviar").expect("botón Enviar").1.center();
        // Recién aparecida: el clic no cuenta.
        let mut acts = frame(&ctx, &mut pane, &info(&p), click(enviar, true)).1;
        acts.extend(frame(&ctx, &mut pane, &info(&p), click(enviar, false)).1);
        assert!(!acts.iter().any(|a| matches!(a, ChatAction::Proposal(_))) && pane.outbox.is_empty(), "un clic antes de medio segundo no envía");
        // Lista: Enter y Espacio no la contestan.
        p.shown_at = Some(std::time::Instant::now() - chat_state::CARD_KEYS_DELAY);
        let key = |k| egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let acts = frame(&ctx, &mut pane, &info(&p), vec![key(Key::Enter), key(Key::Space), egui::Event::Text("1".into())]).1;
        assert!(!acts.iter().any(|a| matches!(a, ChatAction::Proposal(_))) && pane.outbox.is_empty(), "el teclado no envía");
        // Un clic de ratón, sí.
        let mut acts = frame(&ctx, &mut pane, &info(&p), click(enviar, true)).1;
        acts.extend(frame(&ctx, &mut pane, &info(&p), click(enviar, false)).1);
        assert!(acts.iter().any(|a| matches!(a, ChatAction::Proposal(ProposalChoice::Send))), "el clic envía");
        assert!(matches!(&pane.outbox[..], [Outgoing::Blocks(b)] if b[0]["text"] == text));
    }

    #[test]
    fn tarjeta_de_propuesta_en_todas_las_skins() {
        use crate::skins::Skin;
        let p = crate::proposal::Proposal::new("Regla «R»".into(), Some(0), "Revisa el último commit.".into());
        for skin in crate::skins::ALL {
            let (mut pane, _tx) = pane_with_history(vec![]);
            let theme = crate::config::Theme::default();
            let look = crate::skins::look(skin, &theme, &crate::themes::palette(&theme));
            let info = ChatInfo { proposal: Some((&p, 1)), ..Default::default() };
            let ctx = egui::Context::default();
            let mut text = String::new();
            for _ in 0..2 {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 600.0))), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    pane.ui(ui, 0, &theme, &look, true, &info);
                });
                out.textures_delta.clear();
                text.clear();
                out.shapes.iter().for_each(|c| textos(&c.shape, &mut text));
            }
            // En «Píxel» el título y los botones van en letra de píxeles (rectángulos, no texto).
            let want: &[&str] = match skin {
                Skin::Retro => &["REGLA «R» PROPONE:", "ENVIAR", "EDITAR", "DESCARTAR"],
                Skin::Pixel | Skin::PixelNew | Skin::Cosmic => &[],
                _ => &["Regla «R» propone:", "Enviar", "Editar", "Descartar"],
            };
            for w in want.iter().chain(&["Revisa el último commit."]) {
                assert!(text.contains(w), "{skin:?}: falta «{w}» en:\n{text}");
            }
        }
    }

    fn codex(program: &str) -> Launch {
        Launch { program: program.into(), account: None, scope: false, cwd: "/tmp".into(), agent: stats::Agent::Codex, fork: None, env: vec![], mode: "auto" }
    }

    #[test]
    fn opciones_de_permiso_a_botones_y_teclas() {
        let o = |id: &str, kind: &str| acp::PermissionOption { id: id.into(), name: id.into(), kind: kind.into() };
        let opts = [o("si", "allow_once"), o("siempre", "allow_always"), o("no", "reject_once")];
        assert_eq!(acp_pick(&opts, 1).as_deref(), Some("si"));
        assert_eq!(acp_pick(&opts, 3).as_deref(), Some("no"));
        assert_eq!(acp_pick(&opts, 4), None, "una tecla sin opción no contesta");
        assert_eq!(acp_pick(&opts, 0), None);
        assert_eq!(opts.map(|o| option_style(&o.kind)), [Some(true), Some(true), Some(false)]);
        assert_eq!(option_style("otra"), None);
    }

    #[test]
    fn el_modo_siguiente_de_un_agente_acp() {
        let c = |id: &str| acp::Choice { id: id.into(), name: id.into() };
        let modes = [c("read-only"), c("auto"), c("full-access")];
        assert_eq!(next_choice(&modes, "auto").as_deref(), Some("full-access"));
        assert_eq!(next_choice(&modes, "full-access").as_deref(), Some("read-only"), "da la vuelta");
        assert_eq!(next_choice(&modes, "plan").as_deref(), Some("read-only"), "uno desconocido pasa al primero");
        assert_eq!(next_choice(&[], "auto"), None);
    }

    #[test]
    fn con_codex_las_ordenes_de_claude_van_al_agente() {
        let mut pane = ChatPane::new(String::new(), String::new(), codex("no-existe-codex-acp"), || {});
        assert!(pane.history.is_none(), "con Codex no se lee ningún transcript");
        pane.state.busy = true;
        for o in ["/config", "/usage", "/hooks", "/plan algo"] {
            assert!(pane.send_text(o).is_empty(), "{o}");
        }
        assert!(pane.modal.is_none() && pane.state.mode.is_empty());
        let queued: Vec<_> = ["/config", "/usage", "/hooks", "/plan algo"].map(|o| Outgoing::Text(o.into())).into();
        assert_eq!(pane.state.queue, queued, "todas a la cola del agente, tal cual");
    }

    #[test]
    fn codex_sin_programa_dice_como_instalarlo() {
        let mut pane = ChatPane::new(String::new(), String::new(), codex("no-existe-codex-acp"), || {});
        assert!(pane.load().is_empty(), "sin sesión no hay nada que cargar");
        pane.send_text("hola");
        assert!(pane.engine.is_none());
        let exited = pane.state.exited.clone().unwrap_or_default();
        assert!(exited.contains(acp::INSTALL), "{exited}");
    }

    /// `scripts/acp-falso.py` con un turno corto, en un guion de la carpeta `dir` (`Launch` no lleva argumentos).
    #[cfg(unix)]
    fn fake_codex(dir: &str) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("arusty-chat-{dir}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("agente");
        let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/acp-falso.py");
        std::fs::write(&script, format!("#!/bin/sh\nexec python3 {fake} --trozos 3 --pausa 0\n")).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let script = script.display().to_string();
        (dir, script)
    }

    #[cfg(unix)]
    #[test]
    fn un_chat_nuevo_de_codex_se_enlaza_con_la_sesion_que_da_el_agente() {
        let (dir, script) = fake_codex("codex-nuevo");
        let mut pane = ChatPane::new(String::new(), String::new(), codex(&script), || {});
        assert!(!pane.session_exists());
        let out = pane.send_text("hola");
        assert!(out.iter().any(|a| matches!(a, ChatAction::Started(_))), "el primer mensaje arranca el agente");
        let t = std::time::Instant::now();
        let mut linked = None;
        while linked.is_none() && t.elapsed() < std::time::Duration::from_secs(10) {
            linked = pane.poll().into_iter().find_map(|a| if let ChatAction::Linked(s) = a { Some(s) } else { None });
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(linked.as_deref(), Some("acp-falso-1"));
        assert!(pane.session_exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn codex_carga_la_sesion_y_recorre_sus_modos() {
        let (dir, script) = fake_codex("codex-carga");
        let mut pane = ChatPane::new("acp-falso-1".into(), String::new(), codex(&script), || {});
        let out = pane.load();
        assert!(matches!(out.as_slice(), [ChatAction::Started(pid)] if *pid != 0));
        assert!(matches!(pane.engine, Some(Engine::Acp(_))));
        let until = |pane: &mut ChatPane, done: &dyn Fn(&ChatPane) -> bool| {
            let t = std::time::Instant::now();
            while !done(pane) && t.elapsed() < std::time::Duration::from_secs(10) {
                pane.poll();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        until(&mut pane, &|p| p.state.mode == "auto");
        assert_eq!(pane.state.mode, "auto");
        assert!(pane.view.item_count() >= 4, "la conversación llega por session/load: {}", pane.view.item_count());
        assert!(pane.model_choices().iter().any(|(id, _)| id == "falso-2"));
        pane.cycle_mode();
        until(&mut pane, &|p| p.state.mode == "full-access");
        assert_eq!(pane.state.mode, "full-access");
        let started: Vec<_> = pane.send_text("hola").into_iter().filter_map(|a| if let ChatAction::Turn(r) = a { Some(r) } else { None }).collect();
        assert_eq!(started, [true], "el principio del turno se cuenta al enviar");
        let t = std::time::Instant::now();
        let mut turns = vec![];
        while turns.is_empty() && t.elapsed() < std::time::Duration::from_secs(10) {
            turns.extend(pane.poll().into_iter().filter_map(|a| if let ChatAction::Turn(r) = a { Some(r) } else { None }));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(turns, [false], "el fin del turno se cuenta");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tarjeta_de_permiso_de_codex_en_todas_las_skins() {
        use crate::skins::Skin;
        let options = serde_json::json!([
            {"optionId": "si", "name": "Permitir", "kind": "allow_once"},
            {"optionId": "siempre", "name": "Permitir siempre", "kind": "allow_always"},
            {"optionId": "no", "name": "Rechazar", "kind": "reject_once"}]);
        for skin in crate::skins::ALL {
            let mut pane = ChatPane::new(String::new(), String::new(), codex("no-existe-codex-acp"), || {});
            pane.state.permission = Some(crate::chat::Permission {
                id: "7".into(),
                tool: "Edit".into(),
                input: serde_json::Value::Null,
                description: Some("Editar /tmp/a.txt".into()),
                suggestions: options.clone(),
                ..Default::default()
            });
            let text = pinta(&mut pane, skin);
            let mut want = vec!["Editar /tmp/a.txt"];
            // En «Píxel» el título, los botones y las pastillas van en letra de píxeles (rectángulos, no texto).
            match skin {
                Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {}
                Skin::Retro => want.extend(["CODEX PIDE PERMISO: EDIT", "1  PERMITIR", "2  PERMITIR SIEMPRE", "3  RECHAZAR"]),
                _ => want.extend(["Codex pide permiso: Edit", "1  Permitir", "2  Permitir siempre", "3  Rechazar"]),
            }
            for w in want {
                assert!(text.contains(w), "{skin:?}: falta «{w}» en:\n{text}");
            }
            for no in ["Qué hacer en su lugar", "esfuerzo", "ESFUERZO", "CTX"] {
                assert!(!text.contains(no), "{skin:?}: sobra «{no}» en:\n{text}");
            }
        }
    }
}
