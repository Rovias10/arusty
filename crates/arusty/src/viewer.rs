//! Visor: panel de egui a la derecha con dos modos. Fichero: código resaltado o Markdown formateado.
//! Cambios: los ficheros que cambió cada turno de una sesión de Claude, con su diff.
//! La lectura y el resaltado van en un hilo (`load`, `load_changes`); el frame solo pinta lo que ya está cargado.

use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use egui::text::LayoutJob;
use egui::{Color32, FontId, Label, Layout, RichText, ScrollArea, Sense, Stroke, TextFormat, Vec2, vec2};

use crate::changes::{DiffLine, FileDiff, LineKind, Turn};
use crate::config::{Rgb, Theme};
use crate::conversation_view::{ConvAction, ConversationView};
use crate::highlight::{self, Highlighter, Tok};
use crate::links::Target;
use crate::markdown::{self, Block, Span};
use crate::review::{Review, Row, Slot};
use crate::skins::Skin;
use crate::themes::{Palette, mix, scale::{RADIUS, S1, S2, S3}};

/// Tramos coloreados de una línea.
pub type Toks = Vec<(Range<usize>, Tok)>;

/// Tamaño máximo que se lee de un fichero; lo que pasa de aquí no se enseña ni se resalta.
pub const MAX_BYTES: u64 = 5 << 20;

/// Caracteres que se enseñan de cada línea; el resto se cambia por `…`. Una línea minificada de
/// varios MB costaría resaltarla y maquetarla en cada frame.
pub const MAX_LINE: usize = 2000;

/// Espera antes de releer los cambios tras un evento del hook. Claude Code escribe la línea del resultado
/// de la herramienta en el transcript después de ejecutar el hook `PostToolUse`: sin esperar, se lee sin el
/// último cambio. En una sesión real, esa línea llegó 170 ms después de la copia del `PreToolUse`.
const RELOAD_DELAY: Duration = Duration::from_millis(500);

pub enum Content {
    Loading,
    Error(String),
    /// Aviso que no es un error: se pinta en el color del texto.
    Notice(String),
    Binary,
    /// PNG o JPEG decodificado en el hilo (`pixels`). El primer frame lo sube a la GPU (`tex`) y suelta `pixels`.
    Image { pixels: Option<egui::ColorImage>, tex: Option<egui::TextureHandle> },
    /// Líneas listas para pintar (ver `prepare`). `toks` va vacío si el fichero se cortó (`cut`) o no hay resaltador.
    Code { lines: Vec<String>, toks: Vec<Toks>, cut: bool },
    /// `code` tiene una entrada por bloque: las líneas preparadas de los `Block::Code`, vacías en los demás.
    Markdown { blocks: Vec<Block>, source: Vec<String>, code: Vec<(Vec<String>, Vec<Toks>)> },
    /// Modo Cambios: turnos con cambios en el orden del transcript. Las líneas de los diffs ya van
    /// preparadas (`prepare_diff`) y `toks[t][f]` tiene los tramos de cada una en el fichero `f` del turno `t`
    /// (en `Separate`, las líneas de todos sus cambios seguidas). `turn` y `file`: lo elegido.
    Changes { turns: Vec<(Turn, Vec<FileDiff>)>, toks: Vec<Vec<Vec<Toks>>>, turn: usize, file: usize },
}

pub enum ViewerAction {
    Close,
    OpenEditor(Target),
    /// URL `http` o `https` de un enlace del Markdown: va al navegador.
    OpenUrl(String),
    OpenFile(PathBuf, Option<u32>),
    ShowInFolder(PathBuf),
    /// Desde la conversación: abre Cambios en el turno que contiene la edición con ese `tool_use_id`.
    OpenChangesAt(String),
    /// Desde la conversación: abre el mapa de agentes de la sesión.
    AgentMap,
    /// Modo Cambios: comentarios para la sesión de los cambios (`review::message`).
    SendReview(String),
    /// Modo Cambios: preguntar a Claude, al margen, cómo se agrupan los ficheros del turno (`groups::question`).
    Group(String),
    /// Botón «Seguir» de la cabecera: activa o desactiva «Seguir al agente».
    ToggleFollow,
    /// Modo Módulos (`module_list.rs`) y su botón en la cabecera de los otros modos.
    Modules(crate::module_list::Pick),
}

/// Lado máximo, en píxeles, de una imagen del visor: una mayor se reduce al leerla (4 bytes por píxel en la GPU).
const IMAGE_MAX: u32 = 2048;

/// `bytes` como imagen si es un PNG o un JPEG que se puede decodificar, reducida a `IMAGE_MAX` de lado.
fn decode_image(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = crate::attach::fit_within(img.width(), img.height(), IMAGE_MAX);
    let img = if (w, h) == (img.width(), img.height()) { img } else { img.resize_exact(w, h, image::imageops::FilterType::Triangle) };
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

/// Hay un byte `0` en el principio del fichero.
pub fn is_binary(head: &[u8]) -> bool {
    head.contains(&0)
}

/// Lee y prepara `path`. Se ejecuta en un hilo.
pub fn load(path: &Path, hl: Option<&Highlighter>) -> Content {
    let mut bytes = Vec::new();
    if let Err(e) = std::fs::File::open(path).and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes)) {
        return Content::Error(format!("{}: {e}", path.display()));
    }
    let cut = bytes.len() as u64 > MAX_BYTES;
    bytes.truncate(MAX_BYTES as usize);
    // Una imagen de más de 5 MB llega cortada y no se decodifica: sale como binaria.
    if !cut && image::guess_format(&bytes).is_ok() {
        return decode_image(&bytes).map_or(Content::Binary, |i| Content::Image { pixels: Some(i), tex: None });
    }
    if is_binary(&bytes[..bytes.len().min(8 << 10)]) {
        return Content::Binary;
    }
    // El corte de los 5 MB puede partir un carácter: `from_utf8_lossy` lo cambia por `�`.
    let text = String::from_utf8_lossy(&bytes);
    if cut {
        return Content::Code { lines: prepare(&text, path, None).0, toks: vec![], cut };
    }
    if markdown::is_markdown(path) {
        let blocks = markdown::parse(&text);
        let code = blocks
            .iter()
            .map(|b| match b {
                // La sintaxis sale del lenguaje del bloque como si fuera una extensión (`rust`, `rs`, `sh`…).
                Block::Code { lang, text } => prepare(text, &Path::new("x").with_extension(lang), hl),
                _ => (vec![], vec![]),
            })
            .collect();
        return Content::Markdown { blocks, source: prepare(&text, path, None).0, code };
    }
    let (lines, toks) = prepare(&text, path, hl);
    Content::Code { lines, toks, cut }
}

/// Deja las líneas de `text` listas para pintarlas sin más trabajo en el frame: corta cada una a
/// `MAX_LINE` caracteres (con `…`), la resalta si hay `hl` y cambia los tabuladores por 4 espacios.
fn prepare(text: &str, path: &Path, hl: Option<&Highlighter>) -> (Vec<String>, Vec<Toks>) {
    let mut cut_any = false;
    let lines: Vec<(&str, bool)> = text
        .lines()
        .map(|l| match l.char_indices().nth(MAX_LINE) {
            Some((i, _)) => {
                cut_any = true;
                (&l[..i], true)
            }
            None => (l, false),
        })
        .collect();
    let toks = match hl {
        // Con alguna línea cortada se resalta el texto cortado: syntect no ve la línea entera.
        Some(h) if cut_any => h.lines(&lines.iter().map(|(l, _)| format!("{l}\n")).collect::<String>(), path),
        Some(h) => h.lines(text, path),
        None => vec![],
    };
    lines
        .iter()
        .enumerate()
        .map(|(i, &(line, cut))| {
            let (mut out, toks) = expand_tabs(line, toks.get(i));
            if cut {
                out.push('…');
            }
            (out, toks)
        })
        .unzip()
}

/// Cambia cada tabulador por 4 espacios y mueve los tramos para que sigan cubriendo el mismo texto.
fn expand_tabs(line: &str, toks: Option<&Toks>) -> (String, Toks) {
    let toks = toks.map_or(&[][..], |t| &t[..]);
    if !line.contains('\t') {
        return (line.to_string(), toks.to_vec());
    }
    let mut out = String::with_capacity(line.len() + 12);
    let mut moved = Vec::with_capacity(toks.len());
    let mut end = 0;
    for (r, tok) in toks {
        let start = out.len();
        out.push_str(&line.get(r.clone()).unwrap_or_default().replace('\t', "    "));
        moved.push((start..out.len(), *tok));
        end = r.end;
    }
    out.push_str(&line.get(end..).unwrap_or_default().replace('\t', "    "));
    (out, moved)
}

/// Lee los turnos de `session` y calcula sus diffs. Se ejecuta en un hilo: un diff puede tardar 500 ms.
/// `roots`: carpetas de proyectos de Claude; `before_root`: carpeta de las copias del hook (`live::before_dir`).
/// `before_root`: carpeta de las copias del hook (`live::before_dir`); sin ella, los diffs salen sin el contenido de antes.
pub fn load_changes(session: &str, roots: &[PathBuf], before_root: Option<&Path>, hl: Option<&Highlighter>) -> Content {
    // Una sesión de Claude recién lanzada no tiene transcript hasta su primer mensaje. Las de Codex no llegan
    // aquí: `App::open_changes` las para antes.
    let Some(main) = crate::changes::transcript_path(roots, session) else {
        return Content::Notice("Aún no hay transcript de esta sesión".into());
    };
    // El mismo saneado que usa `live::save_before` al guardar las copias.
    let dir = before_root.map(|r| r.join(crate::live::sanitize(session)));
    let mut turns: Vec<_> = crate::changes::read_turns(&main)
        .into_iter()
        .map(|t| {
            let diffs = crate::changes::file_diffs(&t, |e| crate::changes::before_of(e, dir.as_deref()?));
            (t, diffs)
        })
        .collect();
    crate::changes::fill_unsaved(turns.iter_mut().flat_map(|(_, d)| d));
    let toks = turns.iter_mut().map(|(_, d)| d.iter_mut().map(|d| prepare_diff(d, hl)).collect()).collect();
    Content::Changes { turn: turns.len().saturating_sub(1), file: 0, turns, toks }
}

/// Prepara las líneas de `d` como `prepare` (corte, tabuladores) y devuelve sus tramos, resaltados por la
/// extensión del fichero. El Markdown va sin resaltar, como su fuente en el modo Fichero: la sintaxis de
/// Markdown de syntect tarda más de 1 ms por línea (233 líneas de un plan: 324 ms).
fn prepare_diff(d: &mut FileDiff, hl: Option<&Highlighter>) -> Vec<Toks> {
    let (path, lines): (&Path, Vec<&mut DiffLine>) = match d {
        FileDiff::Whole { path, lines, .. } => (path, lines.iter_mut().collect()),
        FileDiff::Separate { path, edits, .. } => (path, edits.iter_mut().flatten().collect()),
        FileDiff::Unsaved { path, lines } => (path, lines.iter_mut().collect()),
    };
    let hl = hl.filter(|_| !markdown::is_markdown(path));
    let text: String = lines.iter().map(|l| format!("{}\n", l.text)).collect();
    let (prepared, toks) = prepare(&text, path, hl);
    for (line, p) in lines.into_iter().zip(prepared) {
        line.text = p;
    }
    toks
}

/// El evento del hook puede haber cambiado los cambios de su sesión o su recibo: el fin de una herramienta que escribe
/// ficheros o ejecuta órdenes, o el fin del turno (`Stop`), por si el último resultado tardó en escribirse.
pub fn rereads_changes(e: &crate::live::HookEvent) -> bool {
    use crate::live::Kind;
    match e.kind {
        Kind::ToolDone => matches!(e.detail.as_deref(), Some("Edit" | "MultiEdit" | "Write" | "Bash" | "PowerShell")),
        Kind::Stop => true,
        _ => false,
    }
}

/// Fondo de una línea de diff: verde (`ansi[2]`) o rojo (`ansi[1]`) al 18 % sobre el fondo del tema.
fn diff_bg(kind: LineKind, theme: &Theme) -> Option<Color32> {
    let c = match kind {
        LineKind::Add => theme.ansi[2],
        LineKind::Del => theme.ansi[1],
        LineKind::Ctx | LineKind::Gap => return None,
    };
    Some(rgb(mix(theme.background, c, 0.18)))
}

/// «Turno N · hace X · K ficheros».
fn turn_label(t: &Turn, files: usize, now: SystemTime) -> String {
    let when = match crate::sidebar::ago(now, SystemTime::UNIX_EPOCH + Duration::from_millis(t.at_ms)) {
        s if s == "ahora" || s == "ayer" => s,
        s if s.contains('/') => format!("el {s}"),
        s => format!("hace {s}"),
    };
    let s = if files == 1 { "" } else { "s" };
    format!("Turno {} · {when} · {files} fichero{s}", t.number)
}

/// Turno y fichero elegidos tras releer los cambios: el mismo turno (por número) y el mismo fichero (por
/// ruta) si siguen. Si se miraba el último turno, el nuevo último. Si no, el último turno y su primer fichero.
fn keep_selection(old: &[(Turn, Vec<FileDiff>)], turn: usize, file: usize, new: &[(Turn, Vec<FileDiff>)]) -> (usize, usize) {
    let last = new.len().saturating_sub(1);
    let Some((t, diffs)) = old.get(turn) else { return (last, 0) };
    let turn = match new.iter().position(|(n, _)| n.number == t.number) {
        Some(i) if turn + 1 < old.len() => i,
        _ => last,
    };
    let path = diffs.get(file).map(FileDiff::path);
    let file = new.get(turn).and_then(|(_, d)| d.iter().position(|f| Some(f.path()) == path)).unwrap_or(0);
    (turn, file)
}

/// Qué hace un clic en un enlace del Markdown de `doc`. Solo `http` y `https` van al navegador; una URL
/// `file://` o una ruta (relativa a `doc`) se abre en el visor. Cualquier otro esquema, o un ancla
/// sola (`#título`), no hace nada: un enlace escrito por un agente no puede lanzar programas con `xdg-open`.
fn link_action(url: &str, doc: &Path) -> Option<ViewerAction> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(ViewerAction::OpenUrl(url.to_string()));
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    if lower.starts_with("file://") {
        let path = &path["file://".len()..];
        let path = Some(percent_decode(path)).filter(|p| crate::plataforma::may_check_on_disk(p) && path.starts_with('/'));
        return path.map(|p| ViewerAction::OpenFile(p, None));
    }
    if path.is_empty() || path.split('/').next().is_some_and(|s| s.contains(':')) {
        return None;
    }
    // Una ruta de red no se abre: el visor la leería con `metadata()`.
    let path = Some(percent_decode(path)).filter(|p| crate::plataforma::may_check_on_disk(p))?;
    Some(ViewerAction::OpenFile(doc.parent().unwrap_or(Path::new("/")).join(path), None))
}

/// `%20` → espacio, y así con cada `%XX`; lo demás se queda igual.
fn percent_decode(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    PathBuf::from(crate::plataforma::os_string_from_bytes(out))
}

/// Índice del turno cuyo `edits` contiene la edición `tool_use_id`.
fn turn_of(turns: &[(Turn, Vec<FileDiff>)], tool_use_id: &str) -> Option<usize> {
    turns.iter().position(|(t, _)| t.edits.iter().any(|e| e.tool_use_id == tool_use_id))
}

/// Índice, dentro de los ficheros del turno, del fichero que cambió la edición `tool_use_id`.
fn file_of(turn: &(Turn, Vec<FileDiff>), tool_use_id: &str) -> Option<usize> {
    let path = &turn.0.edits.iter().find(|e| e.tool_use_id == tool_use_id)?.path;
    turn.1.iter().position(|d| d.path() == path)
}

/// Identificador del visor en la memoria de egui: con el foco en él, el teclado va al visor.
pub fn focus_id() -> egui::Id {
    egui::Id::unique("visor")
}

/// Número de carga, contenido, fecha de modificación y si es el último mensaje de esa carga
/// (un fichero grande llega primero sin resaltar; ver `PLAIN_FIRST`).
type Loaded = (u64, Content, Option<SystemTime>, bool);

/// Un fichero de más de esto se enseña primero sin resaltar: syntect tarda unos 2,2 s por MB (`app.rs`, 258 KB,
/// tardaba 641 ms en salir con 256 KB de umbral).
const PLAIN_FIRST: u64 = 64 << 10;
/// Más de esto no se resalta: 1 MB tarda 2,2 s y 5 MB 11 s con +90 MB de RAM en los tramos (medido el 2026-12-12).
const HIGHLIGHT_MAX: u64 = 1 << 20;

pub struct Viewer {
    /// Se crea en el hilo de la primera carga y se queda cargado hasta cerrar Arusty.
    hl: Arc<OnceLock<Highlighter>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    /// Número de la última carga pedida: los resultados de cargas anteriores se tiran.
    generation: u64,
    /// Número de la última carga recibida. Si no es `generation`, hay una carga en marcha.
    loaded: u64,
    /// Alto de cada bloque del Markdown formateado: estimado al llegar y medido al pintarlo.
    md_heights: Vec<f32>,
    path: PathBuf,
    line: Option<u32>,
    content: Content,
    /// Fecha de modificación del fichero cuando se leyó.
    mtime: Option<SystemTime>,
    /// Línea a la que desplazarse (0: el principio) en cuanto llegue el contenido de `open_file`.
    jump: Option<u32>,
    /// Markdown: enseña el texto tal cual en vez de formateado.
    source: bool,
    /// `cwd` del panel con foco: la cabecera enseña la ruta relativa a él. Lo pone `App` en cada frame.
    pub cwd: PathBuf,
    /// Modo Cambios: sesión cuyos cambios se enseñan, y su título (lo completa `App` si llega vacío).
    session: Option<String>,
    pub title: String,
    /// `cwd` con el que arrancó la sesión: la lista de ficheros enseña las rutas relativas a él. Lo pone `App`.
    pub session_cwd: PathBuf,
    /// El visor está en modo Cambios (si no, en modo Fichero).
    changes: bool,
    /// Los cambios que se enseñaban antes de abrir un fichero desde ellos: la flecha «←» vuelve ahí.
    back: Option<Content>,
    /// Llegó un `reload_changes` con una carga en marcha: se relee al terminar esa carga.
    reload_pending: bool,
    /// Modo Conversación: la vista de una sesión. Si está, es lo que se pinta.
    conversation: Option<ConversationView>,
    /// `tool_use_id` de la edición que `open_changes_at` quiere ver al llegar los cambios.
    pending_edit: Option<String>,
    /// La edición pedida no está en ningún turno de los cambios: se avisa en la cabecera del cuerpo.
    edit_missing: bool,
    /// La conversación desde la que se abrió Cambios: sigue viva y la flecha «←» vuelve a ella.
    parked: Option<ConversationView>,
    /// Modo Cambios: comentarios sobre el diff y ficheros revisados de la sesión.
    pub review: Review,
    /// «Seguir al agente» activado (`settings.follow_agent`): la cabecera del modo Fichero lo enseña. Lo pone `App`.
    pub follow: bool,
    /// Con `ARUSTY_PROFILE`: cuándo empezó la última carga, para imprimir en stderr cuánto tardó en llegar.
    load_started: Option<Instant>,
    /// Depuración: `ARUSTY_VISOR_DESPLAZAR=1` baja tres filas por frame en el modo Fichero (coste por frame al desplazar).
    demo_scroll: bool,
    /// Modo Módulos: la lista de módulos y recetas. Si está, es lo que se pinta.
    pub modules: Option<crate::module_list::ModuleList>,
}

/// Fichero que abre «Seguir al agente» con el evento `e`: el de su herramienta (`HookEvent::file`) si `e` es de
/// `session`, la sesión del panel con foco. Una ruta relativa se resuelve contra el `cwd` del hook. La ruta la elige
/// el agente y el visor la lee sin un clic: una ruta de red no se abre (`plataforma::may_check_on_disk`).
pub fn follow_target(e: &crate::live::HookEvent, session: Option<&str>) -> Option<(PathBuf, Option<u32>)> {
    if e.kind != crate::live::Kind::Tool || session != Some(e.session.as_str()) {
        return None;
    }
    let (path, line) = e.file.as_ref().filter(|(p, _)| crate::plataforma::may_check_on_disk(Path::new(p)))?;
    Some((Path::new(&e.cwd).join(path), *line))
}

impl Viewer {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Viewer {
        let (tx, rx) = channel();
        Viewer {
            hl: Arc::default(),
            wake: Arc::new(wake),
            tx,
            rx,
            generation: 0,
            loaded: 0,
            md_heights: vec![],
            path: PathBuf::new(),
            line: None,
            content: Content::Loading,
            mtime: None,
            jump: None,
            source: false,
            cwd: PathBuf::new(),
            session: None,
            title: String::new(),
            session_cwd: PathBuf::new(),
            changes: false,
            back: None,
            reload_pending: false,
            conversation: None,
            pending_edit: None,
            edit_missing: false,
            parked: None,
            review: Default::default(),
            follow: false,
            load_started: None,
            demo_scroll: std::env::var_os("ARUSTY_VISOR_DESPLAZAR").is_some(),
            modules: None,
        }
    }

    /// Enseña los cambios de `session`, con el último turno y su primer fichero elegidos.
    pub fn open_changes(&mut self, session: String, title: String) {
        self.modules = None;
        self.conversation = None;
        self.parked = None;
        self.edit_missing = false;
        self.review.open(&session, self.wake.clone());
        self.session = Some(session);
        self.title = title;
        self.session_cwd = PathBuf::new();
        self.changes = true;
        self.back = None;
        self.reload_pending = false;
        self.content = Content::Loading;
        self.spawn_load(Duration::ZERO);
    }

    /// Como `open_changes`, y al llegar los cambios elige el turno y el fichero de la edición `tool_use_id`.
    /// La conversación abierta se guarda, con sus ítems y su posición, y la flecha «←» de Cambios vuelve a ella.
    pub fn open_changes_at(&mut self, session: String, title: String, tool_use_id: String) {
        let keep = self.conversation.take();
        self.open_changes(session, title);
        self.parked = keep;
        self.pending_edit = Some(tool_use_id);
    }

    /// Vuelve de Cambios a la conversación guardada por `open_changes_at`. Sin ella, no hace nada.
    fn back_to_conversation(&mut self) {
        let Some(view) = self.parked.take() else { return };
        self.close();
        self.conversation = Some(view);
    }

    /// Enseña la conversación de `view`, que se queda en su sesión. Cierra el modo anterior.
    pub fn open_conversation(&mut self, view: ConversationView) {
        self.close();
        self.conversation = Some(view);
    }

    /// Sesión de la conversación abierta.
    pub fn conversation_session(&self) -> Option<&str> {
        self.conversation.as_ref().map(ConversationView::session)
    }

    /// Sesión de la conversación guardada mientras se ven los cambios de una de sus ediciones.
    pub fn parked_session(&self) -> Option<&str> {
        self.parked.as_ref().map(ConversationView::session)
    }

    /// Vuelve a la conversación guardada. Devuelve si había una.
    pub fn restore_conversation(&mut self) -> bool {
        let had = self.parked.is_some();
        self.back_to_conversation();
        had
    }

    /// La conversación abierta o, en su defecto, la guardada: para completar su título y su agente o cerrar su turno.
    pub fn conversation_mut(&mut self) -> Option<&mut ConversationView> {
        self.conversation.as_mut().or(self.parked.as_mut())
    }

    /// Modo Cambios sin sesión, con un aviso en el cuerpo (un panel sin sesión, una sesión de Codex).
    pub fn show_notice(&mut self, msg: &str) {
        self.close();
        self.session = None;
        self.title.clear();
        self.changes = true;
        self.content = Content::Notice(msg.to_string());
    }

    /// Al cerrar el visor: olvida los cambios (y la flecha «←» hacia ellos) y tira la carga en marcha.
    pub fn close(&mut self) {
        self.modules = None;
        self.conversation = None;
        self.parked = None;
        self.edit_missing = false;
        self.pending_edit = None;
        self.changes = false;
        self.back = None;
        self.reload_pending = false;
        self.generation += 1;
        self.loaded = self.generation;
        self.content = Content::Loading;
    }

    /// El visor está en modo Cambios, con sesión o con un aviso.
    pub fn is_changes(&self) -> bool {
        self.changes
    }

    /// El turno a la vista del modo Cambios está agrupado: `J` y `K` pasan de grupo (`input::viewer_keeps`).
    pub fn grouped(&self) -> bool {
        matches!(&self.content, Content::Changes { turns, turn, .. } if self.changes && turns.get(*turn).is_some_and(|(t, _)| self.review.groups.has(t.number)))
    }

    /// Relee los cambios en un hilo, tras `RELOAD_DELAY`, conservando el turno y el fichero elegidos (ver `keep_selection`).
    /// Con una carga en marcha, espera a que termine: así una ráfaga de eventos no lanza un hilo por evento.
    pub fn reload_changes(&mut self) {
        if self.changes_session().is_none() {
            return;
        }
        if self.loaded != self.generation {
            self.reload_pending = true;
        } else {
            self.spawn_load(RELOAD_DELAY);
        }
    }

    /// Sesión cuyos cambios se enseñan, si el visor está en modo Cambios.
    pub fn changes_session(&self) -> Option<&str> {
        self.session.as_deref().filter(|_| self.changes)
    }

    /// Enseña `path` y, con `line`, marca esa línea. Un Markdown con línea se abre como fuente.
    /// Si se abre desde el modo Cambios, la flecha «←» vuelve a ellos.
    pub fn open_file(&mut self, path: PathBuf, line: Option<u32>) {
        self.modules = None;
        self.conversation = None;
        let prev = std::mem::replace(&mut self.content, Content::Loading);
        // Con el aviso de `show_notice` (sin sesión) no hay cambios a los que volver.
        if std::mem::take(&mut self.changes) && self.session.is_some() {
            self.back = Some(prev);
        }
        self.path = path;
        self.line = line;
        self.source = line.is_some();
        self.mtime = None;
        self.jump = Some(line.unwrap_or(0));
        self.spawn_load(Duration::ZERO);
    }

    /// «Seguir al agente»: abre `path` (en `line`, si se sabe) solo con el visor en modo Fichero. El fichero que ya se
    /// ve no se vuelve a abrir sin una línea nueva: no pierde la posición (`check_file` lo relee si cambia).
    pub fn follow_file(&mut self, path: PathBuf, line: Option<u32>) {
        let same = path == self.path && (line.is_none() || line == self.line);
        if self.conversation.is_none() && self.modules.is_none() && !self.changes && !same {
            self.open_file(path, line);
        }
    }

    /// Lee el fichero, o los cambios en modo Cambios, en un hilo. El contenido anterior se queda a la vista
    /// hasta que llega el nuevo. El hilo espera `delay` antes de leer.
    fn spawn_load(&mut self, delay: Duration) {
        self.generation += 1;
        self.load_started = std::env::var_os("ARUSTY_PROFILE").map(|_| Instant::now());
        let (generation, path, hl, tx, wake) = (self.generation, self.path.clone(), self.hl.clone(), self.tx.clone(), self.wake.clone());
        let session = self.changes_session().map(String::from);
        // Solo la primera carga enseña antes el texto plano: una recarga deja a la vista el resaltado anterior.
        let plain_first = matches!(self.content, Content::Loading);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let send = |content, mtime, done| {
                if tx.send((generation, content, mtime, done)).is_ok() {
                    wake();
                }
            };
            // Un panic en la carga llega como error: si no, `loaded` no volvería a valer `generation` y el
            // visor no releería nunca más.
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &session {
                Some(s) => {
                    let roots = crate::sessions::Roots::default_for_home().claude;
                    send(load_changes(s, &roots, crate::live::before_dir().as_deref(), Some(hl.get_or_init(Highlighter::load))), None, true);
                }
                None => {
                    let meta = std::fs::metadata(&path).ok();
                    let mtime = meta.as_ref().and_then(|m| m.modified().ok());
                    // Más de `HIGHLIGHT_MAX` no se resalta: basta con una carga.
                    if meta.as_ref().is_some_and(|m| m.len() > HIGHLIGHT_MAX) {
                        send(load(&path, None), mtime, true);
                        return;
                    }
                    if plain_first && meta.is_some_and(|m| (PLAIN_FIRST + 1..=MAX_BYTES).contains(&m.len())) {
                        // Una imagen o un binario no se resaltan: no hace falta leerlos otra vez.
                        let plain = load(&path, None);
                        let done = matches!(plain, Content::Image { .. } | Content::Binary);
                        send(plain, mtime, done);
                        if done {
                            return;
                        }
                    }
                    send(load(&path, Some(hl.get_or_init(Highlighter::load))), mtime, true);
                }
            }));
            if run.is_err() {
                send(Content::Error(format!("{}: falló la lectura", path.display())), None, true);
            }
        });
    }

    pub fn poll(&mut self) {
        self.review.poll();
        for c in self.conversation.iter_mut().chain(self.parked.iter_mut()) {
            c.poll();
        }
        // Una misma carga puede mandar dos mensajes (texto plano y luego resaltado): los dos se aceptan.
        // El desplazamiento se conserva porque el `ScrollArea` no cambia de id, y `jump` ya se gastó con el primero.
        while let Ok((generation, content, mtime, done)) = self.rx.try_recv() {
            if generation == self.generation {
                self.content = match (content, &self.content) {
                    (Content::Changes { turns, toks, .. }, Content::Changes { turns: old, turn, file, .. }) => {
                        let (turn, file) = keep_selection(old, *turn, *file, &turns);
                        Content::Changes { turns, toks, turn, file }
                    }
                    (content, _) => content,
                };
                if let Content::Changes { turns, turn, file, .. } = &mut self.content
                    && let Some(id) = self.pending_edit.take()
                {
                    match turn_of(turns, &id) {
                        Some(t) => (*turn, *file) = (t, file_of(&turns[t], &id).unwrap_or(0)),
                        // Una edición que falló no tiene `structuredPatch`: no está en ningún turno.
                        None => self.edit_missing = true,
                    }
                }
                if let Content::Changes { turns, .. } = &self.content {
                    let files = turns.iter().flat_map(|(_, d)| d.iter().map(|d| d.path().to_path_buf())).collect();
                    self.review.load_findings(files, self.wake.clone());
                }
                self.mtime = mtime;
                self.md_heights.clear();
                if let Some(t) = self.load_started {
                    let what = if done { "carga completa" } else { "texto plano" };
                    eprintln!("visor: {what} a los {:.0} ms de pedirla ({})", crate::profile::ms(t), self.path.display());
                }
                if !done {
                    continue;
                }
                self.loaded = generation;
                if std::mem::take(&mut self.reload_pending) {
                    self.reload_changes();
                }
            }
        }
    }

    /// Vuelve a leer el fichero si cambió su fecha de modificación. Lo llama `App::check_live` cada 2 s.
    /// Con una carga en marcha no hace nada: una carga nueva tiraría la anterior, y un fichero que tarda
    /// más de 2 s en cargarse no se actualizaría nunca.
    pub fn check_file(&mut self) {
        if self.conversation.is_some() || self.modules.is_some() || self.changes || self.loaded != self.generation || self.path.as_os_str().is_empty() {
            return;
        }
        if std::fs::metadata(&self.path).and_then(|m| m.modified()).ok() != self.mtime {
            self.spawn_load(Duration::ZERO);
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, theme: &Theme, pal: &Palette, font_pt: f32) -> Option<ViewerAction> {
        let focused = take_focus(ui);
        if let Some(m) = self.modules.as_mut() {
            return m.ui(ui);
        }
        let mut action = self.header(ui);
        ui.separator();
        let font = FontId::monospace(font_pt * 4.0 / 3.0);
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let page = (ui.available_height() - 2.0 * row_h).max(row_h);
        let mut keys = if focused { key_scroll(ui, row_h, page) } else { Vec2::ZERO };
        if self.demo_scroll && matches!(self.content, Content::Code { .. }) {
            keys.y -= 3.0 * row_h;
            ui.ctx().request_repaint();
        }
        if let Some(c) = self.conversation.as_mut() {
            let from_conversation = c.ui(ui, theme, pal, keys).and_then(|a| Some(match a {
                ConvAction::OpenChanges { tool_use_id } => ViewerAction::OpenChangesAt(tool_use_id),
                ConvAction::AgentMap => ViewerAction::AgentMap,
                ConvAction::OpenUrl(url) => ViewerAction::OpenUrl(url),
                ConvAction::ShowInFolder(path) => ViewerAction::ShowInFolder(path),
                ConvAction::OpenFile(path, line) => ViewerAction::OpenFile(path, line),
                // Los botones de contestar solo salen en el chat.
                ConvAction::Answer(..) => return None,
            }));
            return from_conversation.or(action);
        }
        let jump = if matches!(self.content, Content::Loading) { None } else { self.jump.take() };
        match &mut self.content {
            Content::Loading => {
                ui.weak("Cargando…");
            }
            Content::Error(e) => {
                ui.colored_label(rgb(theme.ansi[1]), e.as_str());
            }
            Content::Notice(msg) => {
                ui.label(msg.as_str());
            }
            Content::Binary => {
                ui.label("Fichero binario");
            }
            Content::Image { pixels, tex } => image_ui(ui, pixels, tex, &self.path),
            Content::Code { lines, toks, cut } => {
                if *cut {
                    ui.colored_label(rgb(theme.ansi[3]), "El fichero pasa de 5 MB: se ven los primeros 5 MB, sin resaltado.");
                }
                code_rows(ui, lines, toks, self.line, jump, keys, &font, theme);
            }
            Content::Markdown { source, .. } if self.source => code_rows(ui, source, &[], self.line, jump, keys, &font, theme),
            Content::Changes { turns, toks, turn, file } => {
                if self.edit_missing {
                    ui.colored_label(rgb(theme.ansi[3]), "Esta edición no tiene cambios guardados");
                }
                if let Some(a) = changes_ui(ui, turns, toks, turn, file, &self.session_cwd, keys, focused, &font, (theme, pal), &mut self.review) {
                    action = Some(a);
                }
            }
            Content::Markdown { blocks, code, .. } => {
                if let Some(a) = markdown_ui(ui, blocks, code, &mut self.md_heights, &self.path, jump.is_some(), keys, font_pt, theme) {
                    action = Some(a);
                }
            }
        }
        action
    }

    fn header(&mut self, ui: &mut egui::Ui) -> Option<ViewerAction> {
        let mut action = None;
        if let Some(c) = &self.conversation {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("×").on_hover_text("Cerrar el visor").clicked() {
                        action = Some(ViewerAction::Close);
                    }
                    if crate::module_list::header_button(ui) {
                        action = Some(ViewerAction::Modules(crate::module_list::Pick::Show));
                    }
                    let title = if c.title.is_empty() { "Conversación".to_string() } else { format!("Conversación · «{}»", c.title) };
                    ui.add(Label::new(RichText::new(title).strong()).truncate());
                });
            });
            return action;
        }
        if self.changes {
            let mut to_conversation = false;
            let parked = self.parked.is_some();
            ui.horizontal(|ui| {
                if parked {
                    to_conversation = back_button(ui).on_hover_text("Volver a la conversación").clicked();
                }
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("×").on_hover_text("Cerrar el visor").clicked() {
                        action = Some(ViewerAction::Close);
                    }
                    if crate::module_list::header_button(ui) {
                        action = Some(ViewerAction::Modules(crate::module_list::Pick::Show));
                    }
                    if let Content::Changes { turns, turn, file, .. } = &self.content
                        && let Some(d) = turns.get(*turn).and_then(|(_, d)| d.get(*file))
                    {
                        let path = d.path().to_path_buf();
                        if ui.button("Abrir en editor").on_hover_text("En la primera línea añadida").clicked() {
                            action = Some(ViewerAction::OpenEditor(Target::File { path: path.clone(), line: first_added(d), col: None }));
                        }
                        if ui.button("Abrir carpeta").clicked() {
                            action = Some(ViewerAction::ShowInFolder(path.clone()));
                        }
                        if ui.button("Abrir").on_hover_text("Abrir el fichero en el visor").clicked() {
                            action = Some(ViewerAction::OpenFile(path, None));
                        }
                    }
                    let title = if self.title.is_empty() { "Cambios".to_string() } else { format!("Cambios · «{}»", self.title) };
                    ui.add(Label::new(RichText::new(title).strong()).truncate());
                });
            });
            if to_conversation {
                self.back_to_conversation();
            }
            return action;
        }
        let mut back = false;
        ui.horizontal(|ui| {
            if self.back.is_some() {
                back = back_button(ui).on_hover_text("Volver a los cambios").clicked();
            }
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("×").on_hover_text("Cerrar el visor").clicked() {
                    action = Some(ViewerAction::Close);
                }
                if crate::module_list::header_button(ui) {
                    action = Some(ViewerAction::Modules(crate::module_list::Pick::Show));
                }
                let follow = ui.add(egui::Button::selectable(self.follow, "Seguir"));
                if follow.on_hover_text("Seguir al agente: abre aquí cada fichero que lee o edita la sesión del panel con foco").clicked() {
                    action = Some(ViewerAction::ToggleFollow);
                }
                if ui.button("Abrir en editor").clicked() {
                    action = Some(ViewerAction::OpenEditor(Target::File { path: self.path.clone(), line: self.line, col: None }));
                }
                if ui.button("Abrir carpeta").clicked() {
                    action = Some(ViewerAction::ShowInFolder(self.path.clone()));
                }
                if matches!(self.content, Content::Markdown { .. }) && ui.button(if self.source { "Formateado" } else { "Fuente" }).clicked() {
                    self.source = !self.source;
                }
                let shown = self.path.strip_prefix(&self.cwd).unwrap_or(&self.path);
                ui.add(Label::new(RichText::new(shown.to_string_lossy()).strong()).truncate()).on_hover_text(self.path.to_string_lossy());
            });
        });
        if back && let Some(content) = self.back.take() {
            // Vuelve con los cambios que había y los relee: pudieron llegar turnos nuevos mientras tanto.
            self.content = content;
            self.changes = true;
            self.spawn_load(Duration::ZERO);
        }
        action
    }
}

/// Botón con una flecha a la izquierda dibujada con formas: las fuentes de egui no tienen `←`.
fn back_button(ui: &mut egui::Ui) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    let r = ui.add(egui::Button::new("").min_size(vec2(h * 1.4, h)));
    let (c, w) = (r.rect.center(), h * 0.3);
    let stroke = Stroke::new(1.5, ui.visuals().text_color());
    ui.painter().line_segment([c + vec2(w, 0.0), c - vec2(w, 0.0)], stroke);
    ui.painter().line_segment([c - vec2(w, 0.0), c + vec2(0.0, -w)], stroke);
    ui.painter().line_segment([c - vec2(w, 0.0), c + vec2(0.0, w)], stroke);
    r
}

/// Parte del alto que ocupa como mucho la lista de ficheros o de grupos: el resto es para el diff.
const LIST_SHARE: f32 = 0.3;

/// Modo Cambios: desplegable de turnos, ficheros del turno (o sus grupos por intención, `groups.rs`) y diff del fichero
/// elegido con los avisos de revisión bajo su línea. `focused`: el visor tiene el teclado.
#[allow(clippy::too_many_arguments)]
fn changes_ui(ui: &mut egui::Ui, turns: &[(Turn, Vec<FileDiff>)], toks: &[Vec<Vec<Toks>>], turn: &mut usize, file: &mut usize, cwd: &Path, keys: Vec2, focused: bool, font: &FontId, (theme, pal): (&Theme, &Palette), review: &mut Review) -> Option<ViewerAction> {
    let Some((t, diffs)) = turns.get(*turn) else {
        ui.weak("Esta sesión no ha cambiado ficheros.");
        return None;
    };
    let look = review.look.unwrap_or_else(|| crate::skins::look(Skin::Clasico, theme, pal));
    let skin = (theme, pal, &look);
    let mut action = None;
    let now = SystemTime::now();
    let before = *turn;
    egui::ComboBox::from_id_salt("visor-turno").width(ui.available_width()).selected_text(turn_label(t, diffs.len(), now)).show_ui(ui, |ui| {
        // El más reciente arriba.
        for (i, (t, d)) in turns.iter().enumerate().rev() {
            ui.selectable_value(turn, i, turn_label(t, d.len(), now)).on_hover_text(&t.prompt);
        }
    });
    if *turn != before {
        *file = 0;
    }
    let (t, diffs) = &turns[*turn];
    let number = t.number;
    let shown = |d: &FileDiff| crate::review::shown_path(d.path(), cwd);
    ui.add(Label::new(RichText::new(&t.prompt).weak()).truncate());
    if !t.edits.is_empty() {
        crate::receipt::ui(ui, &t.receipt, theme);
    }
    let views = review.groups.view(number, diffs.len(), || diffs.iter().map(shown).collect());
    if let Some(a) = group_button(ui, t, diffs, views.as_deref(), cwd, review) {
        action = Some(a);
    }
    let mut moved = false;
    if let Some(v) = views.as_deref().filter(|_| focused) {
        let by = ui.input(|i| i.key_pressed(egui::Key::J) as isize - i.key_pressed(egui::Key::K) as isize);
        if by != 0 && let Some(f) = crate::groups::step(v, *file, by) {
            (*file, moved) = (f, true);
        }
    }
    ScrollArea::vertical().id_salt("visor-ficheros").max_height(ui.available_height() * LIST_SHARE).show(ui, |ui| match views.as_deref() {
        None => {
            for i in 0..diffs.len() {
                action = file_row(ui, diffs, i, file, t, &shown(&diffs[i]), theme, review).or(action.take());
            }
        }
        Some(views) => {
            for (n, g) in views.iter().enumerate() {
                let selected = g.files.contains(file);
                let seen = g.files.iter().all(|&i| review.is_seen(number, diffs[i].path()));
                let sum = g.files.iter().filter_map(|&i| diffs[i].counts()).reduce(|a, c| (a.0 + c.0, a.1 + c.1));
                let warned = g.files.iter().map(|&i| review.findings_of(diffs[i].path()).len()).sum::<usize>();
                let r = crate::review::group_row(ui, skin, n + 1, g, selected, seen, (warned, sum));
                if r.clicked() && !selected {
                    *file = g.files[0];
                }
                if selected {
                    if moved {
                        r.scroll_to_me(None);
                    }
                    ui.indent(("visor-grupo", n), |ui| {
                        for &i in &g.files {
                            action = file_row(ui, diffs, i, file, t, &shown(&diffs[i]), theme, review).or(action.take());
                        }
                    });
                }
            }
        }
    });
    if let Some(text) = t.lost.notice() {
        ui.add(Label::new(RichText::new(text).color(rgb(theme.ansi[3]))).wrap());
    }
    if let Some(a) = other_findings(ui, diffs, number, cwd, theme, review) {
        action = Some(a);
    }
    if review.has_footer(views.is_some()) {
        let sent = egui::Panel::bottom("visor-pie").frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, S1 as i8))).show(ui, |ui| review.footer(ui, (theme, &look), views.is_some()));
        if let Some(text) = sent.inner {
            action = Some(ViewerAction::SendReview(text));
        }
    }
    ui.separator();
    let Some(d) = diffs.get(*file) else { return action };
    review.see(number, d.path());
    review.ui(ui, number, d.path());
    let toks = toks.get(*turn).and_then(|t| t.get(*file)).map_or(&[][..], |t| &t[..]);
    let blocks: Vec<&[DiffLine]> = match d {
        FileDiff::Whole { lines, .. } => vec![&lines[..]],
        FileDiff::Separate { edits, .. } => edits.iter().map(|e| &e[..]).collect(),
        FileDiff::Unsaved { lines, .. } => vec![&lines[..]],
    };
    let findings = review.findings_of(d.path()).to_vec();
    if matches!(d, FileDiff::Whole { lines, .. } if lines.is_empty()) {
        ui.weak("Sin diferencias");
        if findings.is_empty() {
            return action;
        }
    }
    if let FileDiff::Unsaved { lines, .. } = d {
        ui.weak("Claude Code no guardó el diff de este fichero.");
        if lines.is_empty() && findings.is_empty() {
            return action;
        }
        if !lines.is_empty() {
            ui.weak("Lo que cambia desde el último commit, también en otros turnos (no lo dice el transcript):");
        }
    }
    if matches!(d, FileDiff::Separate { .. }) {
        ui.colored_label(rgb(theme.ansi[3]), "Sin copia de antes del turno: cambios por separado");
    }
    // La captura espera a la carpeta de la sesión (la pone `App` cuando la barra lateral la conoce).
    if !cwd.as_os_str().is_empty() && let Some(b) = blocks.first() {
        review.run_demo(shown(d), number, b);
    }
    // Cada aviso, bajo la última de sus líneas que está en el diff; los demás, arriba del todo. Si un turno posterior cambió el
    // fichero, las líneas del aviso no son las de este diff: van todos arriba.
    let changed_later = !findings.is_empty() && turns[*turn + 1..].iter().any(|(_, ds)| ds.iter().any(|x| x.path() == d.path()));
    let (indent, width) = crate::review::card_x(ui.available_width());
    let row_h = ui.fonts_mut(|f| f.row_height(font));
    let mut cards: Vec<_> = findings
        .iter()
        .map(|f| {
            let at = f.lines.filter(|_| !changed_later).and_then(|l| crate::review::anchor(&blocks, l));
            let rows = ((review.card_height(ui, skin, f, width, at.is_some()) + 2.0 * S1) / row_h).ceil() as usize;
            (at, f, Slot { at: at.map_or(0, |a| row_of(&blocks, a) + 1), rows })
        })
        .collect();
    cards.sort_by_key(|(_, _, s)| s.at);
    let slots: Vec<Slot> = cards.iter().map(|(_, _, s)| *s).collect();
    let mut chosen = None;
    let spacing = ui.spacing().clone();
    let clicked = diff_rows(ui, &blocks, toks, (*turn, *file), keys, font, theme, &slots, |ui, k, top| {
        let (at, f, slot) = &cards[k];
        let rect = egui::Rect::from_min_size(egui::pos2(ui.clip_rect().left() + indent, top + S1), vec2(width, slot.rows as f32 * row_h));
        // Con su propio id: al desplazar, la tarjeta puede empezar a pintarse desde otra de sus filas.
        let id = egui::Id::unique(("visor-aviso", &f.key));
        let mut child = ui.new_child(egui::UiBuilder::new().scope_id(id).max_rect(rect).layout(Layout::top_down(egui::Align::Min)));
        *child.spacing_mut() = spacing.clone();
        if let Some(c) = crate::review::finding_card(&mut child, skin, f, review.state_of(f), at.is_some()) {
            chosen = Some((c, k));
        }
    });
    // Un clic en una línea abre su comentario (`review::Review::start`).
    if let Some((b, i)) = clicked {
        review.start(shown(d), number, blocks[b], i);
    }
    if let Some((choice, k)) = chosen {
        let (at, f, _) = &cards[k];
        let snippet = at.map(|(b, i)| crate::review::snippet(blocks[b], i)).unwrap_or_default();
        review.choose(choice, f, shown(d), number, snippet);
    }
    action
}

/// «Agrupar los cambios (≈0,06 $)», con más de un fichero y sin grupos (o con ficheros sin agrupar). Devuelve la
/// pregunta que hay que hacer a la sesión.
fn group_button(ui: &mut egui::Ui, t: &Turn, diffs: &[FileDiff], views: Option<&[crate::groups::View]>, cwd: &Path, review: &mut Review) -> Option<ViewerAction> {
    let loose = views.is_none_or(|v| v.last().is_some_and(|g| g.title == crate::groups::LOOSE));
    if diffs.len() < 2 || !loose {
        return None;
    }
    let mut ask = std::mem::take(&mut review.groups.demo);
    if review.groups.waiting == Some(t.number) {
        ui.weak("Claude está agrupando los cambios…");
        return None;
    }
    let what = if views.is_some() { "Agrupar otra vez" } else { "Agrupar los cambios" };
    let label = review.groups.cost.map_or_else(|| what.to_string(), |c| format!("{what} ({})", crate::savings::approx(c)));
    let help = "Pregunta a Claude al margen qué ficheros cambian por el mismo motivo y cuáles hay que mirar con calma. No entra en la conversación.";
    ask |= ui.add_enabled(review.groups.waiting.is_none(), egui::Button::new(label)).on_hover_text(help).clicked();
    if let Some(e) = &review.groups.error {
        ui.colored_label(ui.visuals().error_fg_color, e.as_str());
    }
    if !ask {
        return None;
    }
    (review.groups.waiting, review.groups.error) = (Some(t.number), None);
    let files: Vec<_> = diffs.iter().map(|d| (crate::review::shown_path(d.path(), cwd), d.counts())).collect();
    Some(ViewerAction::Group(crate::groups::question(&t.prompt, &files)))
}

/// Fila del fichero `i`: su ruta (`shown`, tachada si está revisado), cuántos avisos tiene y sus líneas. Un clic lo elige.
#[allow(clippy::too_many_arguments)]
fn file_row(ui: &mut egui::Ui, diffs: &[FileDiff], i: usize, file: &mut usize, turn: &Turn, shown: &str, theme: &Theme, review: &Review) -> Option<ViewerAction> {
    let d = &diffs[i];
    // De derecha a izquierda: los contadores se ven siempre y la ruta se corta con «…».
    let resp = ui
        .horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                // Un fichero sin diff guardado no tiene cifras.
                if let Some((a, r)) = d.counts() {
                    ui.colored_label(rgb(theme.ansi[1]), format!("−{r}"));
                    ui.colored_label(rgb(theme.ansi[2]), format!("+{a}"));
                }
                if turn.by_bash(d.path()) {
                    ui.weak("con Bash");
                }
                let n = review.findings_of(d.path()).len();
                if n > 0 {
                    ui.colored_label(rgb(theme.ansi[3]), count(n, "aviso"));
                }
                // Un fichero revisado en este turno sale tachado.
                let mut name = RichText::new(shown);
                if review.is_reviewed(turn.number, d.path()) {
                    name = name.strikethrough().weak();
                }
                ui.with_layout(Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Button::selectable(i == *file, name).truncate())).inner
            })
            .inner
        })
        .inner
        .on_hover_text(format!("{}\nDoble clic: abrir", d.path().display()));
    if resp.clicked() {
        *file = i;
    }
    resp.double_clicked().then(|| ViewerAction::OpenFile(d.path().to_path_buf(), None))
}

/// «1 aviso», «3 avisos».
pub(crate) fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// «N avisos en otros ficheros», los que el turno no cambió: se despliega, y un clic en uno abre su fichero en su línea.
fn other_findings(ui: &mut egui::Ui, diffs: &[FileDiff], turn: usize, cwd: &Path, theme: &Theme, review: &mut Review) -> Option<ViewerAction> {
    let here: usize = diffs.iter().map(|d| review.findings_of(d.path()).len()).sum();
    let n = review.finding_count() - here;
    if n == 0 {
        return None;
    }
    let mut action = None;
    let title = RichText::new(format!("{} en otros ficheros", count(n, "aviso"))).color(rgb(theme.ansi[3]));
    let open = std::mem::take(&mut review.demo_others).then_some(true);
    egui::CollapsingHeader::new(title).id_salt("visor-otros-avisos").open(open).show(ui, |ui| {
        let others = review.findings_outside(diffs.iter().map(FileDiff::path).collect());
        let mut chosen = None;
        ScrollArea::vertical().id_salt("visor-otros").max_height(crate::review::LIST_MAX_H).show(ui, |ui| {
            for f in &others {
                let path = crate::review::shown_path(&f.path, cwd);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Descartar").clicked() {
                            chosen = Some((crate::review::Choice::Dismiss, f, path.clone()));
                        }
                        let open = review.state_of(f) == crate::review::State::Open;
                        if ui.add_enabled(open, egui::Button::new(if open { "Arreglar" } else { "En la lista" }).small()).clicked() {
                            chosen = Some((crate::review::Choice::Fix, f, path.clone()));
                        }
                        ui.with_layout(Layout::left_to_right(egui::Align::Center), |ui| {
                            let at = f.lines.map(|(a, _)| format!(":{a}")).unwrap_or_default();
                            let r = ui.add(egui::Button::selectable(false, format!("{path}{at} · {}", f.title)).truncate());
                            if r.on_hover_text(format!("{}: {}\n{}\n{}", f.severity.label(), f.title, f.detail, f.source)).clicked() {
                                action = Some(ViewerAction::OpenFile(f.path.clone(), f.lines.map(|(a, _)| a)));
                            }
                        });
                    });
                });
            }
        });
        if let Some((choice, f, path)) = chosen {
            review.choose(choice, f, path, turn, String::new());
        }
    });
    action
}

/// Fila de la línea `(bloque, línea)` en el diff. Con más de un bloque, cada uno lleva delante la de su título.
fn row_of(blocks: &[&[DiffLine]], (b, i): (usize, usize)) -> usize {
    let titled = (blocks.len() > 1) as usize;
    blocks[..b].iter().map(|l| l.len() + titled).sum::<usize>() + titled + i
}

/// Número (en el fichero de después) de la primera línea añadida del diff.
fn first_added(d: &FileDiff) -> Option<u32> {
    let lines: Box<dyn Iterator<Item = &DiffLine>> = match d {
        FileDiff::Whole { lines, .. } => Box::new(lines.iter()),
        FileDiff::Separate { edits, .. } => Box::new(edits.iter().flatten()),
        FileDiff::Unsaved { lines, .. } => Box::new(lines.iter()),
    };
    lines.filter(|l| l.kind == LineKind::Add).find_map(|l| l.new)
}

/// Filas de un diff: dos columnas de números (antigua y nueva), la marca `+`/`-` y el texto resaltado.
/// Con más de un bloque (`Separate`), cada uno lleva antes la fila «cambio i de n». `toks` va por línea,
/// con los bloques seguidos. Solo se maquetan las filas visibles. Devuelve la línea pulsada: (bloque, línea).
/// `slots`: filas reservadas para tarjetas; `card(ui, k, y)` pinta la `k` desde la altura `y`, que queda por encima de
/// la vista si su primera fila ya ha salido de ella.
#[allow(clippy::too_many_arguments)]
fn diff_rows(ui: &mut egui::Ui, blocks: &[&[DiffLine]], toks: &[Toks], salt: (usize, usize), keys: Vec2, font: &FontId, theme: &Theme, slots: &[Slot], mut card: impl FnMut(&mut egui::Ui, usize, f32)) -> Option<(usize, usize)> {
    let mut clicked = None;
    let row_h = ui.fonts_mut(|f| f.row_height(font));
    let titled = blocks.len() > 1;
    let rows = blocks.iter().map(|b| b.len() + titled as usize).sum::<usize>() + slots.iter().map(|s| s.rows).sum::<usize>();
    // La última tarjeta pintada en este frame: sus demás filas solo ocupan su sitio.
    let mut painted = None;
    let number = rgb(mix(theme.background, theme.foreground, 0.4));
    let num = |n: Option<u32>| n.map_or_else(|| " ".repeat(5), |n| format!("{n:>5}"));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.spacing_mut().interact_size.y = row_h;
        let area = ScrollArea::both().id_salt(("visor-diff", salt)).auto_shrink(false);
        selectable_rows(ui, area, row_h, rows, keys, |ui, row| {
            let row = match crate::review::row_at(row, slots) {
                Row::Diff(row) => row,
                Row::Card(k, i) => {
                    let top = ui.cursor().min.y - i as f32 * row_h;
                    ui.horizontal(|ui| {
                        ui.allocate_space(vec2(0.0, row_h));
                        if painted.replace(k) != Some(k) {
                            card(ui, k, top);
                        }
                    });
                    return;
                }
            };
            // Fila → (bloque, línea dentro del bloque; `None` en la fila del título) e índice en `toks`.
            let (mut rest, mut first) = (row, 0);
            let mut at = None;
            for (b, lines) in blocks.iter().enumerate() {
                let n = lines.len() + titled as usize;
                if rest < n {
                    at = Some((b, rest.checked_sub(titled as usize)));
                    break;
                }
                rest -= n;
                first += lines.len();
            }
            let Some((b, i)) = at else { return };
            let Some(i) = i else {
                ui.add(Label::new(RichText::new(format!("cambio {} de {}", b + 1, blocks.len())).font(font.clone()).color(rgb(theme.ansi[4]))).selectable(false));
                return;
            };
            let line = &blocks[b][i];
            if let Some(bg) = diff_bg(line.kind, theme) {
                let clip = ui.clip_rect();
                ui.painter().rect_filled(egui::Rect::from_min_size(egui::pos2(clip.left(), ui.cursor().min.y), vec2(clip.width(), row_h)), 0.0, bg);
            }
            ui.horizontal(|ui| {
                if line.kind == LineKind::Gap {
                    ui.add(Label::new(RichText::new(format!("{:>11}", "…")).font(font.clone()).color(number)).selectable(false));
                    return;
                }
                let mark = match line.kind {
                    LineKind::Add => '+',
                    LineKind::Del => '-',
                    _ => ' ',
                };
                let n = RichText::new(format!("{} {} {mark} ", num(line.old), num(line.new))).font(font.clone()).color(number);
                let gutter = ui.add(Label::new(n).selectable(false).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                let mut job = LayoutJob::default();
                append_line(&mut job, &line.text, toks.get(first + i), font, theme);
                // Un clic sin arrastrar en el texto también comenta: arrastrar sigue seleccionando.
                if gutter.clicked() || ui.add(Label::new(job).extend()).clicked() {
                    clicked = Some((b, i));
                }
            });
        });
    });
    clicked
}

/// El visor toma el teclado con un clic dentro de él y lo suelta con un clic fuera (o con `Esc`, que
/// egui ya trata así). Devuelve si tiene el foco.
fn take_focus(ui: &egui::Ui) -> bool {
    let (id, rect) = (focus_id(), ui.max_rect());
    // Registrarlo cada frame hace que egui le conserve el foco.
    ui.interact(rect, id, Sense::focusable_noninteractive());
    let (pressed, pos) = ui.input(|i| (i.pointer.any_pressed(), i.pointer.interact_pos()));
    // Un clic sobre otra ventana de egui encima del visor (el mapa de agentes) no es un clic en el visor.
    let inside = pos.is_some_and(|p| rect.contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id()));
    ui.memory_mut(|m| {
        if pressed {
            if inside {
                m.request_focus(id);
            } else {
                m.surrender_focus(id);
            }
        }
        // Las flechas desplazan el visor en vez de pasar el foco a otro widget.
        m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() });
        m.has_focus(id)
    })
}

/// Desplazamiento pedido con el teclado, en puntos (positivo: hacia el principio).
fn key_scroll(ui: &egui::Ui, row_h: f32, page: f32) -> Vec2 {
    use egui::Key::*;
    let moves = [
        (ArrowDown, vec2(0.0, -row_h)),
        (ArrowUp, vec2(0.0, row_h)),
        (PageDown, vec2(0.0, -page)),
        (PageUp, vec2(0.0, page)),
        (End, vec2(0.0, -1e9)),
        (Home, vec2(0.0, 1e9)),
        (ArrowRight, vec2(-4.0 * row_h, 0.0)),
        (ArrowLeft, vec2(4.0 * row_h, 0.0)),
    ];
    ui.input(|i| moves.iter().filter(|(k, _)| i.key_pressed(*k)).fold(Vec2::ZERO, |a, (_, v)| a + *v))
}

/// `ScrollArea::show_rows` (filas de alto fijo `row_h` sin espacio entre ellas) con una selección de texto que sigue
/// al ratón aunque salga de la vista (`sidebar::follow_selection`). La fila donde empezó se guarda en la memoria de
/// egui, con el id del contenido.
fn selectable_rows(ui: &mut egui::Ui, area: ScrollArea, row_h: f32, total: usize, keys: Vec2, mut row: impl FnMut(&mut egui::Ui, usize)) {
    area.show_viewport(ui, |ui, viewport| {
        scroll_by(ui, keys);
        ui.set_height(row_h * total as f32);
        let first = ((viewport.min.y / row_h).floor() as usize).min(total);
        let last = ((viewport.max.y / row_h).ceil() as usize + 1).min(total);
        let id = ui.scope_id().with("ancla-seleccion");
        let mut anchor = ui.data(|d| d.get_temp::<usize>(id));
        let row_at = |y: f32| (y >= 0.0 && y < row_h * total as f32).then(|| (y / row_h) as usize);
        crate::sidebar::track_anchor(ui, row_at, &mut anchor);
        crate::sidebar::drag_scroll(ui, anchor);
        let range = crate::sidebar::with_anchor(first..last, anchor);
        let top = ui.max_rect().top();
        let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top + range.start as f32 * row_h..=top + range.end as f32 * row_h);
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            let opened = anchor.is_some().then(|| crate::sidebar::open_clip(ui));
            ui.skip_ahead_auto_ids(range.start);
            for i in range {
                row(ui, i);
            }
            if let Some(opened) = opened {
                crate::sidebar::close_clip(ui, opened);
            }
        });
        ui.data_mut(|d| match anchor {
            Some(a) => {
                d.insert_temp(id, a);
            }
            None => d.remove::<usize>(id),
        });
    });
}

fn scroll_by(ui: &egui::Ui, keys: Vec2) {
    if keys != Vec2::ZERO {
        ui.scroll_with_delta_animation(keys, egui::style::ScrollAnimation::none());
    }
}

pub(crate) fn rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Añade una línea ya preparada (`prepare`) a `job` con el color de cada tramo. Lo que no cubren los
/// tramos (todo, si no hay) va en el color del texto.
fn append_line(job: &mut LayoutJob, line: &str, toks: Option<&Toks>, font: &FontId, theme: &Theme) {
    let fmt = |tok| TextFormat::simple(font.clone(), highlight::color(tok, theme));
    let mut end = 0;
    for (r, tok) in toks.into_iter().flatten() {
        if let Some(text) = line.get(r.clone()) {
            job.append(text, 0.0, fmt(*tok));
            end = r.end;
        }
    }
    if end < line.len() || line.is_empty() {
        job.append(line.get(end..).unwrap_or_default(), 0.0, fmt(Tok::Plain));
    }
}

/// La imagen del modo Fichero a su tamaño real o, si no cabe, ajustada al ancho del visor; una alta se desplaza.
fn image_ui(ui: &mut egui::Ui, pixels: &mut Option<egui::ColorImage>, tex: &mut Option<egui::TextureHandle>, path: &Path) {
    if let Some(img) = pixels.take() {
        *tex = Some(ui.ctx().load_texture(format!("visor:{}", path.display()), img, egui::TextureOptions::LINEAR));
    }
    let Some(tex) = tex else { return };
    let real = tex.resolution_vec2() / ui.pixels_per_point();
    let w = real.x.min(ui.available_width()).max(1.0);
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.add(egui::Image::new(&*tex).fit_to_exact_size(vec2(w, real.y * w / real.x)));
    });
}

/// Líneas con su número; solo se maquetan las visibles. `mark` es la línea marcada (desde 1).
#[allow(clippy::too_many_arguments)]
fn code_rows(ui: &mut egui::Ui, lines: &[String], toks: &[Toks], mark: Option<u32>, jump: Option<u32>, keys: Vec2, font: &FontId, theme: &Theme) {
    let row_h = ui.fonts_mut(|f| f.row_height(font));
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let (bg, fg) = (theme.background, theme.foreground);
    let number = rgb(mix(bg, fg, 0.4));
    let mark_bg = rgb(mix(bg, theme.ansi[3], 0.2));
    let mut area = ScrollArea::both().id_salt("visor-codigo").auto_shrink(false);
    if let Some(line) = jump {
        // La línea pedida queda a un tercio de la altura.
        area = area.vertical_scroll_offset((line.saturating_sub(1) as f32 * row_h - ui.available_height() / 3.0).max(0.0));
    }
    ui.scope(|ui| {
        // Filas pegadas y de alto fijo: `show_rows` calcula qué filas se ven con ese alto.
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.spacing_mut().interact_size.y = row_h;
        selectable_rows(ui, area, row_h, lines.len(), keys, |ui, i| {
            if mark == Some(i as u32 + 1) {
                let clip = ui.clip_rect();
                let row = egui::Rect::from_min_size(egui::pos2(clip.left(), ui.cursor().min.y), vec2(clip.width(), row_h));
                ui.painter().rect_filled(row, 0.0, mark_bg);
            }
            ui.horizontal(|ui| {
                let n = RichText::new(format!("{:>digits$}", i + 1)).font(font.clone()).color(number);
                ui.add(Label::new(n).selectable(false));
                let mut job = LayoutJob::default();
                append_line(&mut job, &lines[i], toks.get(i), font, theme);
                ui.add(Label::new(job).extend());
            });
        });
    });
}

/// Pinta los tramos de un párrafo seguidos; con `wrap`, parte líneas donde haga falta. Devuelve el enlace pulsado.
pub(crate) fn spans_ui(ui: &mut egui::Ui, spans: &[Span], size: f32, strong: bool, wrap: bool, theme: &Theme) -> Option<String> {
    let (job, links) = spans_job(ui, spans, size, strong, theme);
    let label = egui::Label::new(job).sense(egui::Sense::click());
    let (pos, galley, response) = if wrap { label.wrap() } else { label.extend() }.layout_in_ui(ui);
    let link_at = |p: egui::Pos2| {
        let c = galley.cursor_from_pos(p - pos).index.0;
        links.iter().find(|(r, _)| r.contains(&c)).map(|(_, url)| url.to_string())
    };
    let hovered = response.hover_pos().and_then(link_at);
    egui::text_selection::LabelSelectionState::label_text_selection(ui, &response, pos, galley.clone(), rgb(theme.foreground), egui::Stroke::NONE);
    let clicked = response.clicked().then(|| response.interact_pointer_pos().and_then(link_at)).flatten();
    if let Some(url) = hovered {
        response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url);
    }
    clicked
}

/// El texto con formato de un párrafo y los caracteres que ocupa cada enlace en él, para saber cuál hay bajo el ratón.
#[allow(clippy::type_complexity)]
pub(crate) fn spans_job<'a>(ui: &egui::Ui, spans: &'a [Span], size: f32, strong: bool, theme: &Theme) -> (LayoutJob, Vec<(Range<usize>, &'a str)>) {
    // Una sola etiqueta para todo el párrafo, con un formato por trozo. Con una etiqueta por trozo, soltar el arrastre
    // pasado el final de una ruta copiaba el trozo de antes: egui daba el puntero a otra etiqueta.
    let (bg, fg) = (theme.background, theme.foreground);
    let family = egui::TextStyle::Body.resolve(ui.style()).family;
    let link_color = ui.visuals().hyperlink_color;
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let mut at = 0;
    for s in spans {
        let font = if s.code { egui::FontId::monospace(size) } else { egui::FontId::new(size, family.clone()) };
        // egui no tiene fuente negrita: la negrita va en el color del texto y el resto, algo más tenue.
        let color = if s.link.is_some() { link_color } else { rgb(if s.bold || strong { fg } else { mix(bg, fg, 0.8) }) };
        let mut format = egui::TextFormat::simple(font, color);
        if s.code {
            format.background = rgb(mix(bg, fg, 0.1));
        }
        format.line_height = crate::skins::line_height(ui, size);
        format.italics = s.italic;
        if s.strike {
            format.strikethrough = egui::Stroke::new(1.0, color);
        }
        let n = s.text.chars().count();
        if let Some(url) = &s.link {
            links.push((at..at + n, url.as_str()));
        }
        job.append(&s.text, 0.0, format);
        at += n;
    }
    (job, links)
}

/// Alto aproximado de un bloque antes de pintarlo por primera vez, en puntos, con su separación.
fn estimate_height(block: &Block, size: f32, width: f32) -> f32 {
    let row = size * 1.3;
    let chars = |spans: &[Span]| spans.iter().map(|s| s.text.chars().count()).sum::<usize>() as f32;
    // Un carácter de la fuente proporcional mide algo más de medio tamaño de letra.
    let wrapped = |n: f32| (n * size * 0.55 / width.max(50.0)).ceil().max(1.0);
    let h = match block {
        Block::Heading(..) => row * 2.0,
        Block::Para(s) | Block::Quote(s) | Block::Item { spans: s, .. } => row * wrapped(chars(s)),
        // Una fila más: la del lenguaje y el botón de copiar.
        Block::Code { text, .. } => row * (text.lines().count() + 1) as f32 + S2 * 2.0,
        // Cada fila, la de su celda más larga en su parte del ancho; debajo, los botones de copiar.
        Block::Table { header, rows } => {
            let col = |s: &[Span]| (chars(s) * size * 0.55 * header.len().max(1) as f32 / width.max(50.0)).ceil().max(1.0);
            rows.iter().map(|r| row * r.iter().map(|c| col(c)).fold(1.0, f32::max) + size * 0.4).sum::<f32>() + row * 3.0
        }
        Block::Details { .. } | Block::Rule => row,
    };
    h + size * 0.4
}

/// Segundos que «Copiar» dice «Copiado» tras el clic.
const COPIED_SECS: f64 = 1.5;

/// `label` como lo escribe la skin en un botón: `[copiar]` en «Terminal», `[COPIAR]` en «Retro CRT» y `COPIAR` en «Píxel».
fn skin_label(label: &str, skin: Option<Skin>) -> String {
    match skin {
        Some(Skin::Terminal) => format!("[{}]", label.to_lowercase()),
        Some(Skin::Retro) => format!("[{}]", label.to_uppercase()),
        _ => label.to_string(),
    }
}

/// Botón pequeño y discreto de los mensajes («Copiar tabla», «ver código», «Sí»), con la letra y el borde de la skin.
/// `tint`: color de lo que contesta (el relleno en «Píxel», el texto en las demás). `on`: es lo elegido, en vídeo inverso o
/// con el borde claro. `min`: texto más ancho que va a llevar, para que no cambie de tamaño.
#[allow(clippy::too_many_arguments)]
pub(crate) fn small_button(ui: &mut egui::Ui, label: &str, min: &str, size: f32, theme: &Theme, skin: Option<Skin>, tint: Option<Color32>, on: bool) -> egui::Response {
    let (bg, fg) = (rgb(theme.background), rgb(theme.foreground));
    let font = if skin.is_some() { FontId::monospace(size) } else { FontId::proportional(size) };
    let width = |ui: &egui::Ui, t: &str| ui.fonts_mut(|f| f.layout_no_wrap(skin_label(t, skin), font.clone(), fg).size());
    let text = width(ui, label).max(width(ui, min));
    let brackets = matches!(skin, Some(Skin::Terminal | Skin::Retro));
    let pad = if brackets { vec2(2.0, 2.0) } else if skin.is_some_and(crate::skins::Skin::is_pixel) { vec2(S2 + 2.0, S1 + 2.0) } else { vec2(S2, S1) };
    let size = text + pad * 2.0;
    let (rect, r) = ui.allocate_exact_size(if skin.is_some_and(crate::skins::Skin::is_pixel) { size.round() } else { size }, Sense::click());
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    let weak = rgb(mix(theme.background, theme.foreground, 0.75));
    let line = rgb(mix(theme.background, theme.foreground, 0.3));
    let p = ui.painter();
    let color = if skin.is_some_and(crate::skins::Skin::is_pixel) {
        use crate::conversation_view::pix;
        let border = if on { Color32::WHITE } else { tint.map_or(pix::tool_border(), |t| crate::pixel_art::blend(t, Color32::WHITE, 0.3)) };
        let fill = tint.unwrap_or(pix::BUTTON_DIM);
        let mut c = crate::pixel_art::Canvas::default();
        let face = crate::pixel_art::button_edge(&mut c, rect, fill, border, &r, true, 2.0);
        c.paint(p);
        p.text(face.center().round(), egui::Align2::CENTER_CENTER, label, font, crate::pixel_art::ink(fill));
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label));
        return r;
    } else {
        let color = tint.unwrap_or(weak);
        let radius = if skin.is_none() { RADIUS } else { 0.0 };
        if on {
            p.rect_filled(rect, radius, color);
        } else if r.hovered() {
            p.rect_filled(rect, radius, fg.gamma_multiply(0.12));
        }
        if !brackets {
            p.rect_stroke(rect, radius, Stroke::new(1.0, if on { color } else { line }), egui::StrokeKind::Inside);
        }
        if on { bg } else { color }
    };
    p.text(rect.center(), egui::Align2::CENTER_CENTER, skin_label(label, skin), font, color);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label));
    r
}

/// Un `small_button` que copia lo que da `text` y dice «Copiado» un rato. `id` tiene que ser estable.
pub(crate) fn small_copy_button(ui: &mut egui::Ui, id: egui::Id, label: &str, text: impl FnOnce() -> String, size: f32, theme: &Theme, skin: Option<Skin>) {
    let copied = just_copied(ui, id);
    if small_button(ui, if copied { "Copiado" } else { label }, label, size, theme, skin, None, false).clicked() {
        ui.ctx().copy_text(text());
        ui.ctx().data_mut(|d| d.insert_temp(id, ui.input(|i| i.time)));
        ui.ctx().request_repaint();
    }
}

/// Se copió con el botón `id` hace menos de `COPIED_SECS`. Pide un solo repintado, al acabar el aviso.
fn just_copied(ui: &egui::Ui, id: egui::Id) -> bool {
    let now = ui.input(|i| i.time);
    let left = ui.ctx().data(|d| d.get_temp::<f64>(id)).map_or(0.0, |t| COPIED_SECS - (now - t));
    if left > 0.0 {
        ui.ctx().request_repaint_after(Duration::from_secs_f64(left));
    }
    left > 0.0
}

/// Texto del botón de copiar con la skin del chat (`None`: el visor), como en los bocetos: «Copiar», `[copiar]`
/// («Terminal») o `[COPIAR]` («Retro»); dice «Copiado» durante `COPIED_SECS` desde el clic
/// (`clicked_at`, segundos de egui).
fn copy_label(clicked_at: Option<f64>, now: f64, skin: Option<Skin>) -> &'static str {
    let copied = clicked_at.is_some_and(|t| now - t < COPIED_SECS);
    match (skin, copied) {
        (Some(Skin::Terminal), false) => "[copiar]",
        (Some(Skin::Terminal), true) => "[copiado]",
        (Some(Skin::Retro), false) => "[COPIAR]",
        (Some(Skin::Retro), true) => "[COPIADO]",
        (_, false) => "Copiar",
        (_, true) => "Copiado",
    }
}

/// Botón de copiar de un bloque de código: texto con clic, sin marco (no cambia de tamaño al pasar el ratón; un botón
/// sí, y la fila temblaba), monoespaciado con una skin del chat y, en «Píxel», un `small_button`. Tras el
/// clic copia `text` y dice «Copiado» un rato. `id` tiene que ser estable para ese bloque.
fn copy_button(ui: &mut egui::Ui, id: egui::Id, text: &str, size: f32, color: Color32, theme: &Theme, skin: Option<Skin>) -> egui::Response {
    let now = ui.input(|i| i.time);
    let at = ui.ctx().data(|d| d.get_temp::<f64>(id));
    let label = copy_label(at, now, skin);
    let r = if skin.is_some_and(crate::skins::Skin::is_pixel) {
        small_button(ui, label, "Copiado", size, theme, skin, None, false)
    } else {
        let t = RichText::new(label).size(size).color(color);
        ui.add(Label::new(if skin.is_some() { t.monospace() } else { t }).sense(Sense::click()).selectable(false))
    };
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Copiar al portapapeles");
    if r.clicked() {
        ui.ctx().copy_text(text.to_string());
        ui.ctx().data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(COPIED_SECS));
    } else if let Some(t) = at.filter(|t| now - t < COPIED_SECS) {
        // Un solo repintado más, al acabar el aviso.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(COPIED_SECS - (now - t)));
    }
    r
}

/// Un bloque de Markdown. `code` son las líneas preparadas de un `Block::Code`; sin ellas se pintan las del
/// propio bloque, sin resaltar. Con `wrap`, un bloque de código parte las líneas largas al ancho de la vista
/// (la conversación no tiene desplazamiento horizontal). Devuelve el enlace pulsado.
/// `skin`: la del chat (`None` en el visor). En «Clásico» y «Retro» los bloques de código van con un borde fino y sin
/// fondo; el botón de copiar lleva el texto y la letra de la skin (`copy_label`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn block_ui(ui: &mut egui::Ui, i: usize, block: &Block, code: Option<&(Vec<String>, Vec<Toks>)>, size: f32, theme: &Theme, wrap: bool, skin: Option<Skin>) -> Option<String> {
    let mono = FontId::monospace(size);
    let (bg, fg) = (theme.background, theme.foreground);
    match block {
        Block::Heading(level, spans) => {
            ui.add_space(size * 0.6);
            let k = match level {
                1 => 1.6,
                2 => 1.35,
                3 => 1.15,
                _ => 1.0,
            };
            spans_ui(ui, spans, size * k, true, true, theme)
        }
        Block::Para(spans) => spans_ui(ui, spans, size, false, true, theme),
        Block::Item { depth, marker, spans } if skin == Some(Skin::Pixel) => crate::conversation_view::pixel_item(ui, *depth, marker, spans, size, theme),
        Block::Item { depth, marker, spans } => {
            ui.horizontal(|ui| {
                ui.add_space(*depth as f32 * size * 1.5);
                // Las fuentes de egui no tienen `☐` ni `☑`: las tareas se pintan con una casilla.
                match marker.as_str() {
                    m @ ("☐" | "☑") => {
                        ui.add_enabled(false, egui::Checkbox::without_text(&mut (m == "☑")));
                    }
                    m => {
                        ui.label(RichText::new(format!("{m} ")).size(size));
                    }
                }
                spans_ui(ui, spans, size, false, true, theme)
            })
            .inner
        }
        Block::Quote(spans) => {
            let r = egui::Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, ..Default::default() }).show(ui, |ui| spans_ui(ui, spans, size, false, true, theme));
            ui.painter().vline(r.response.rect.left() + 2.0, r.response.rect.y_range(), Stroke::new(3.0, rgb(mix(bg, fg, 0.3))));
            r.inner
        }
        Block::Code { lang, text } => {
            let id = ui.scope_id().with(("copiar-bloque", i));
            let pixel = skin.is_some_and(crate::skins::Skin::is_pixel);
            // «Píxel»: la caja de la skin, pintada detrás del código cuando se sabe su alto.
            let back = pixel.then(|| ui.painter().add(egui::Shape::Noop));
            let base = egui::Frame::NONE.inner_margin(S2 as i8);
            let (base, fill) = match skin {
                Some(Skin::Pixel | Skin::Cosmic) => (base, crate::conversation_view::pix::INK),
                Some(Skin::Clasico | Skin::Retro) => (base.stroke(Stroke::new(1.0, rgb(mix(bg, fg, 0.25)))), rgb(bg)),
                _ => {
                    let fill = rgb(mix(bg, fg, 0.06));
                    (base.fill(fill).corner_radius(RADIUS), fill)
                }
            };
            let weak = ui.visuals().weak_text_color();
            let r = base.show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let see = id.with("ver-codigo");
                let mut source = ui.data(|d| d.get_temp::<bool>(see)).unwrap_or(false);
                let diagram = if lang == "mermaid" { crate::diagram::cached(ui, id.with("diagrama"), text, size * 0.92) } else { None };
                // En su propia fila, encima del código: el lenguaje a la izquierda y los botones a la derecha.
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        copy_button(ui, id, text, size * 0.85, weak, theme, skin);
                        if diagram.is_some() {
                            let (code, drawn) = ("ver código", "ver diagrama");
                            if small_button(ui, if source { drawn } else { code }, drawn, size * 0.85, theme, skin, None, false).clicked() {
                                source = !source;
                                ui.data_mut(|d| d.insert_temp(see, source));
                                ui.ctx().request_repaint();
                            }
                        }
                        // El lenguaje, en lo que dejan los botones: en un panel estrecho se corta él.
                        if !lang.is_empty() {
                            ui.with_layout(Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(Label::new(RichText::new(lang).monospace().size(size * 0.85).color(weak)).truncate().selectable(false));
                            });
                        }
                    });
                });
                if let Some(d) = diagram.filter(|_| !source) {
                    ui.add_space(S1);
                    d.show(ui, id.with("ancho"), theme, skin, fill);
                    return;
                }
                let mut job = LayoutJob::default();
                let plain;
                let (lines, toks) = match code {
                    Some((lines, toks)) => (lines, &toks[..]),
                    None => {
                        plain = text.lines().map(str::to_string).collect::<Vec<_>>();
                        (&plain, &[][..])
                    }
                };
                for (n, line) in lines.iter().enumerate() {
                    if n > 0 {
                        job.append("\n", 0.0, TextFormat::simple(mono.clone(), rgb(fg)));
                    }
                    append_line(&mut job, line, toks.get(n), &mono, theme);
                }
                if wrap {
                    job.wrap.break_anywhere = true;
                    ui.add(Label::new(job).wrap());
                } else {
                    ui.label(job);
                }
            });
            if let Some(back) = back {
                ui.painter().set(back, crate::skins::pixel_box(r.response.rect, fill, crate::conversation_view::pix::tool_border(), false));
            }
            None
        }
        Block::Table { header, rows } => crate::table::table_ui(ui, i, header, rows, size, theme, skin),
        Block::Details { summary, blocks } => details_ui(ui, i, summary, blocks, size, theme, wrap, skin),
        Block::Rule => {
            ui.separator();
            None
        }

    }
}

/// Pruebas: `ARUSTY_DETALLES=1` enseña abiertos los `<details>` y lo que Claude pensó, para capturarlos.
pub(crate) static DETAILS_OPEN: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("ARUSTY_DETALLES").is_some());

/// Un `<details>`: una línea con su flecha y su título, que un clic en cualquier punto pliega y despliega, y debajo sus
/// bloques. Empieza plegado. Devuelve el enlace pulsado dentro.
#[allow(clippy::too_many_arguments)]
fn details_ui(ui: &mut egui::Ui, i: usize, summary: &[Span], blocks: &[Block], size: f32, theme: &Theme, wrap: bool, skin: Option<Skin>) -> Option<String> {
    let id = ui.scope_id().with(("detalles", i));
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(*DETAILS_OPEN);
    let width = ui.available_width();
    let back = ui.painter().add(egui::Shape::Noop);
    let line = ui
        .horizontal_top(|ui| {
            ui.set_min_width(width);
            ui.spacing_mut().item_spacing.x = S1;
            if skin == Some(Skin::Pixel) {
                crate::conversation_view::pixel_chevron(ui, open, size, rgb(theme.foreground));
            } else {
                // La fuente monoespaciada es la única de egui con `▸` y `▾`.
                ui.add(Label::new(RichText::new(if open { "▾" } else { "▸" }).monospace().size(size).color(rgb(theme.foreground))).selectable(false));
            }
            spans_ui(ui, summary, size, true, true, theme);
        })
        .response
        .rect;
    // Encima del título solo pide el clic: arrastrar sigue seleccionando su texto.
    let hit = ui.interact(line, id.with("plegar"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if hit.hovered() {
        ui.painter().set(back, egui::Shape::rect_filled(line, 0.0, rgb(theme.foreground).gamma_multiply(0.08)));
    }
    if hit.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
        ui.ctx().request_repaint();
    }
    if !open {
        return None;
    }
    let mut link = None;
    let r = egui::Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, top: S1 as i8, ..Default::default() }).show(ui, |ui| {
        ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| {
            for (k, block) in blocks.iter().enumerate() {
                if k > 0 {
                    ui.add_space(S1);
                }
                link = block_ui(ui, k, block, None, size, theme, wrap, skin).or(link.take());
            }
        });
    });
    let rect = r.response.rect;
    ui.painter().vline(rect.left() + 3.0, rect.y_range(), Stroke::new(2.0, rgb(mix(theme.background, theme.foreground, 0.3))));
    link
}

/// Markdown formateado. Solo pinta los bloques que se ven: los demás ocupan su alto de `heights`
/// (estimado con `estimate_height` hasta que se pintan y se mide). `doc` es la ruta del fichero,
/// para resolver los enlaces relativos.
#[allow(clippy::too_many_arguments)]
fn markdown_ui(ui: &mut egui::Ui, blocks: &[Block], code: &[(Vec<String>, Vec<Toks>)], heights: &mut Vec<f32>, doc: &Path, top: bool, keys: Vec2, font_pt: f32, theme: &Theme) -> Option<ViewerAction> {
    let size = font_pt * 4.0 / 3.0;
    if heights.len() != blocks.len() {
        let width = ui.available_width();
        *heights = blocks.iter().map(|b| estimate_height(b, size, width)).collect();
    }
    let mut link = None;
    let mut area = ScrollArea::vertical().id_salt("visor-markdown").auto_shrink(false);
    if top {
        area = area.vertical_scroll_offset(0.0);
    }
    area.show_viewport(ui, |ui, viewport| {
        scroll_by(ui, keys);
        let mut y = 0.0;
        for (i, block) in blocks.iter().enumerate() {
            if y + heights[i] < viewport.min.y || y > viewport.max.y {
                ui.add_space(heights[i]);
                y += heights[i];
                continue;
            }
            let top = ui.cursor().min.y;
            let clicked = block_ui(ui, i, block, code.get(i), size, theme, false, None);
            if let Some(url) = clicked {
                link = link_action(&url, doc);
            }
            ui.add_space(size * 0.4);
            heights[i] = ui.cursor().min.y - top;
            y += heights[i];
        }
    });
    link
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seleccionar_un_enlace_copia_solo_el_enlace() {
        let theme = Theme::default();
        let span = |t: &str, link: Option<&str>| Span { text: t.into(), bold: false, italic: false, strike: false, code: false, link: link.map(String::from) };
        let ruta = "/home/u/Escritorio/Artefactos/optimizacion/PROMPT-seguir.md";
        // Arrastres que empiezan justo antes de la ruta y que acaban unos puntos después de su final, como al soltar
        // a mano, con la ruta normal y entre comillas de código.
        for (code, before, after) in [(false, 0.0, 0.0), (true, 0.0, 0.0), (false, 4.0, 0.0), (true, 4.0, 0.0), (false, 0.0, 6.0), (true, 3.0, 6.0)] {
        let mut l = span(ruta, Some(ruta));
        l.code = code;
        let spans = [span("He apuntado el estado en ", None), l];
        let ctx = egui::Context::default();
        let run = |events: Vec<egui::Event>| {
            let mut shapes = vec![];
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 200.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                spans_ui(ui, &spans, 14.0, false, true, &theme);
            });
            out.textures_delta.clear();
            for c in out.shapes {
                if let egui::Shape::Text(t) = c.shape {
                    shapes.push((t.galley, t.pos));
                }
            }
            let copied = out.platform_output.commands.into_iter().find_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t),
                _ => None,
            });
            (shapes, copied)
        };
        run(vec![]);
        let (shapes, _) = run(vec![]);
        let (g, pos) = shapes.iter().find(|(g, _)| g.text().contains("PROMPT")).cloned().unwrap();
        let start = g.text().find(ruta).unwrap();
        let at = |c: usize| pos + g.pos_from_cursor(egui::text::CCursor::new(c)).center().to_vec2();
        // Del principio al final de la ruta.
        let (a, b) = (at(g.text()[..start].chars().count()) - egui::vec2(before + 4.0, 0.0), at(g.text()[..start].chars().count() + ruta.chars().count()) + egui::vec2(after, 0.0));
        let press = |p, d| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: d, modifiers: Default::default() };
        run(vec![egui::Event::PointerMoved(a), press(a, true)]);
        run(vec![egui::Event::PointerMoved(b)]);
        run(vec![egui::Event::PointerMoved(b), press(b, false)]);
        let (_, copied) = run(vec![egui::Event::Copy]);
        // Lo copiado es la ruta entera, con como mucho un trozo del final del texto de antes si el arrastre empezó en él.
        let full = format!("He apuntado el estado en {ruta}");
        assert!(copied.as_deref().is_some_and(|c| c.ends_with(ruta) && full.ends_with(c)), "código {code}, antes {before}, después {after}: {copied:?}");
        }
    }

    #[test]
    fn clic_en_un_enlace_de_un_parrafo() {
        let theme = Theme::default();
        let span = |t: &str, link: Option<&str>| Span { text: t.into(), bold: false, italic: false, strike: false, code: false, link: link.map(String::from) };
        let spans = [span("ver ", None), span("aquí", Some("https://example.com")), span(" ya", None)];
        let ctx = egui::Context::default();
        let run = |events: Vec<egui::Event>| {
            let mut clicked = None;
            let mut shapes = vec![];
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| clicked = spans_ui(ui, &spans, 14.0, false, true, &theme));
            out.textures_delta.clear();
            for c in out.shapes {
                if let egui::Shape::Text(t) = c.shape {
                    shapes.push((t.galley, t.pos));
                }
            }
            (clicked, shapes)
        };
        let (_, shapes) = run(vec![]);
        let (_, shapes) = if shapes.is_empty() { run(vec![]) } else { (None, shapes) };
        // El centro de la letra `n` del texto pintado, buscando en todos los galleys.
        let at = |word: &str| {
            let (g, pos) = shapes.iter().find(|(g, _)| g.text().contains(word)).unwrap();
            let c = g.text()[..g.text().find(word).unwrap()].chars().count() + 1;
            *pos + g.pos_from_cursor(egui::text::CCursor::new(c)).center().to_vec2()
        };
        let click = |p: egui::Pos2| {
            let b = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            run(vec![egui::Event::PointerMoved(p), b(true)]);
            run(vec![b(false)]).0
        };
        assert_eq!(click(at("aquí")), Some("https://example.com".to_string()));
        assert_eq!(click(at("ver")), None);
    }

    /// Arrastrar una selección por debajo del código lo desplaza, y la selección sigue viva aunque la línea donde
    /// empezó ya no se vea.
    #[test]
    fn arrastrar_bajo_el_codigo_lo_desplaza() {
        use egui::{Event, OutputCommand, PointerButton, Pos2, RawInput, Rect};
        let theme = Theme::default();
        let lines: Vec<String> = (0..300).map(|n| format!("linea {n:03} con texto")).collect();
        let font = FontId::monospace(14.0);
        let ctx = egui::Context::default();
        let frame = |events: Vec<Event>| -> Option<String> {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 800.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                let list = egui::UiBuilder::new().max_rect(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 600.0)));
                ui.scope_builder(list, |ui| code_rows(ui, &lines, &[], None, None, Vec2::ZERO, &font, &theme));
            });
            out.textures_delta.clear();
            out.platform_output.commands.into_iter().find_map(|c| match c {
                OutputCommand::CopyText(t) => Some(t),
                _ => None,
            })
        };
        for _ in 0..3 {
            frame(vec![]);
        }
        let (from, below) = (Pos2::new(60.0, 5.0), Pos2::new(200.0, 700.0));
        let press = Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Default::default() };
        frame(vec![Event::PointerMoved(from), press]);
        frame(vec![Event::PointerMoved(below)]);
        for _ in 0..120 {
            frame(vec![]);
        }
        let copied = frame(vec![Event::Copy]).expect("la selección sigue viva");
        assert!(copied.contains("000 con texto"), "empieza en la primera línea: {}", &copied[..30.min(copied.len())]);
        assert!(copied.contains("linea 080"), "llega más allá de lo que se veía al pulsar");
    }

    #[test]
    fn copiar_avisa_un_rato() {
        assert_eq!(copy_label(None, 10.0, None), "Copiar");
        assert_eq!(copy_label(Some(10.0), 10.5, None), "Copiado");
        assert_eq!(copy_label(Some(10.0), 10.0 + COPIED_SECS, None), "Copiar");
        assert_eq!(copy_label(None, 10.0, Some(Skin::Retro)), "[COPIAR]");
        assert_eq!(copy_label(Some(10.0), 10.5, Some(Skin::Pixel)), "Copiado");
    }

    /// El botón de copiar de un bloque de código va en su fila, encima del código, en el visor y en todas las skins:
    /// una línea que ocupa todo el ancho (y una de varias líneas) no pasa por debajo de él.
    #[test]
    fn copiar_de_un_bloque_no_tapa_el_codigo() {
        let theme = Theme::default();
        let long = "npm run dev -- --port 5173 --host 0.0.0.0 --open --strictPort --clearScreen false --logLevel info";
        for text in [long.to_string(), "fn main() {\n    let total = 3;\n}".to_string()] {
            let block = Block::Code { lang: "sh".into(), text: text.clone() };
            for skin in [None, Some(Skin::Clasico), Some(Skin::Terminal), Some(Skin::Retro), Some(Skin::Pixel), Some(Skin::Cosmic)] {
                let ctx = egui::Context::default();
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 300.0))), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    block_ui(ui, 0, &block, None, 14.0, &theme, true, skin);
                });
                out.textures_delta.clear();
                let (mut copy, mut code) = (None, None);
                for s in &out.shapes {
                    match &s.shape {
                        egui::Shape::Text(t) if t.galley.text().to_lowercase().contains("copiar") => copy = Some(s.shape.visual_bounding_rect()),
                        egui::Shape::Text(t) if t.galley.text() == text => code = Some(s.shape.visual_bounding_rect()),
                        _ => {}
                    }
                }
                let (copy, code) = (copy.expect("pinta el botón de copiar"), code.expect("pinta el código"));
                assert!(code.height() > 14.0 * 1.5, "{skin:?}: el código ocupa varias líneas (la larga, partida): {code:?}");
                assert!(copy.max.y <= code.min.y, "{skin:?}: el botón ({copy:?}) queda encima del código ({code:?})");
            }
        }
    }

    /// Un `<details>` empieza plegado, un clic en cualquier punto de su línea lo abre y otro lo cierra. Un `mermaid` que se
    /// entiende sale dibujado y «ver código» enseña su texto; uno que no se entiende sale como código.
    #[test]
    fn detalles_y_diagramas_con_un_clic() {
        let theme = Theme::default();
        let blocks = markdown::parse("<details><summary>Título</summary>\n\ndentro\n\n</details>\n\n```mermaid\ngraph LR\nA[uno] --> B[dos]\n```\n\n```mermaid\npie\n```\n");
        for skin in [None, Some(Skin::Clasico), Some(Skin::Terminal), Some(Skin::Retro), Some(Skin::Pixel), Some(Skin::Cosmic)] {
            let ctx = egui::Context::default();
            let run = |events: Vec<egui::Event>| {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(500.0, 600.0))), events, ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| blocks.iter().enumerate().for_each(|(i, b)| drop(block_ui(ui, i, b, None, 13.0, &theme, true, skin))));
                out.textures_delta.clear();
                out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_string(), s.shape.visual_bounding_rect())),
                    _ => None,
                }).collect::<Vec<_>>()
            };
            let find = |texts: &[(String, egui::Rect)], t: &str| texts.iter().find(|x| x.0.to_lowercase().contains(t)).map(|x| x.1);
            let click = |pos: egui::Pos2| {
                let b = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                run(vec![egui::Event::PointerMoved(pos), b(true)]);
                run(vec![b(false)]);
                run(vec![])
            };
            run(vec![]);
            let t = run(vec![]);
            assert!(find(&t, "dentro").is_none() && find(&t, "uno").is_some() && find(&t, "graph lr").is_none() && find(&t, "pie").is_some(), "{skin:?}: {t:?}");
            let line = egui::pos2(480.0, find(&t, "título").unwrap().center().y);
            assert!(find(&click(line), "dentro").is_some(), "{skin:?}: se abre");
            let t = click(line);
            assert!(find(&t, "dentro").is_none(), "{skin:?}: se cierra");
            let t = click(find(&t, "ver código").unwrap().center());
            assert!(find(&t, "graph lr").is_some() && find(&t, "ver diagrama").is_some(), "{skin:?}: {t:?}");
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arusty-visor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn detecta_binarios() {
        assert!(is_binary(b"abc\0d"));
        assert!(!is_binary("año, canción y ñandú".as_bytes()));
    }

    #[test]
    fn una_imagen_se_ve_y_una_rota_es_binaria() {
        let png = tmp("foto.png");
        image::RgbaImage::from_pixel(40, 20, image::Rgba([1, 2, 3, 255])).save(&png).unwrap();
        assert!(matches!(load(&png, None), Content::Image { pixels: Some(i), .. } if i.resolution() == [40, 20]));
        let jpg = tmp("foto.jpg");
        image::RgbImage::from_pixel(3000, 1000, image::Rgb([9, 9, 9])).save(&jpg).unwrap();
        let side = IMAGE_MAX as usize;
        assert!(matches!(load(&jpg, None), Content::Image { pixels: Some(i), .. } if i.resolution() == [side, side / 3]), "se reduce a IMAGE_MAX");
        let rota = tmp("rota.png");
        std::fs::write(&rota, b"\x89PNG\r\n\x1a\n\0\0basura").unwrap();
        assert!(matches!(load(&rota, None), Content::Binary));
        for p in [png, jpg, rota] {
            std::fs::remove_file(p).unwrap();
        }
    }

    #[test]
    fn carga_corta_a_5mb() {
        let p = tmp("grande.rs");
        std::fs::write(&p, "fn x() {}\n".repeat(600_000)).unwrap();
        let hl = Highlighter::load();
        match load(&p, Some(&hl)) {
            Content::Code { lines, toks, cut } => {
                assert!(cut);
                assert!(toks.is_empty());
                assert_eq!(lines.len(), MAX_BYTES as usize / 10);
            }
            _ => panic!("se esperaba Code"),
        }
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn fichero_que_no_existe() {
        match load(Path::new("/no/existe/x.rs"), None) {
            Content::Error(e) => assert!(e.contains("/no/existe/x.rs"), "{e}"),
            _ => panic!("se esperaba Error"),
        }
    }

    #[test]
    fn prepara_tabuladores_y_lineas_largas() {
        let hl = Highlighter::load();
        let (lines, toks) = prepare("\tlet x = 1; // a\n", Path::new("x.rs"), Some(&hl));
        assert_eq!(lines, ["    let x = 1; // a"]);
        let comentario = toks[0].iter().find(|(_, t)| *t == Tok::Comment).unwrap();
        assert_eq!(&lines[0][comentario.0.clone()], "// a", "los tramos se mueven con los tabuladores");
        // Una línea minificada: el corte no deja abierta ninguna cadena ni comentario.
        let larga = format!("let s = ñ{};\nfn f() {{}}\n", " + ñ".repeat(2000));
        let (lines, toks) = prepare(&larga, Path::new("x.rs"), Some(&hl));
        assert_eq!(lines[0].chars().count(), MAX_LINE + 1);
        assert!(lines[0].ends_with('…'));
        assert!(toks[1].contains(&(0..2, Tok::Keyword)), "la línea siguiente se sigue resaltando: {:?}", toks[1]);
    }

    /// Espera a que llegue la carga en marcha.
    fn esperar(v: &mut Viewer) {
        for _ in 0..500 {
            v.poll();
            if v.loaded == v.generation {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("la carga no llegó");
    }

    #[test]
    fn no_relee_con_una_carga_pendiente() {
        let p = tmp("vigilado.txt");
        std::fs::write(&p, "uno\n").unwrap();
        let mut v = Viewer::new(|| {});
        v.open_file(p.clone(), None);
        v.check_file();
        assert_eq!(v.generation, 1, "con la carga en marcha no se lanza otra");
        esperar(&mut v);
        v.check_file();
        assert_eq!(v.generation, 1, "sin cambios no se relee");
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
        v.check_file();
        assert_eq!(v.generation, 2, "una mtime nueva relee");
        v.check_file();
        assert_eq!(v.generation, 2);
        esperar(&mut v);
        std::fs::remove_file(p).unwrap();
    }

    /// En Windows, un enlace del Markdown a una ruta de red no se abre: el visor la leería con `metadata()`.
    #[cfg(windows)]
    #[test]
    fn en_windows_un_enlace_a_una_ruta_de_red_no_se_abre() {
        let doc = Path::new(r"C:\r\docs\plan.md");
        for url in [r"\\servidor\x\a.md", "//servidor/x/a.md", "file:////servidor/x/a.md", r"\\?\UNC\s\x\a.md"] {
            assert!(link_action(url, doc).is_none(), "{url}");
        }
        assert!(matches!(link_action("spec.md", doc), Some(ViewerAction::OpenFile(..))), "una relativa al documento sí");
    }

    #[test]
    fn enlaces_del_markdown() {
        let doc = Path::new("/r/docs/plan.md");
        let file = |url: &str| match link_action(url, doc) {
            Some(ViewerAction::OpenFile(p, None)) => Some(p),
            _ => None,
        };
        assert!(matches!(link_action("https://a.b/c", doc), Some(ViewerAction::OpenUrl(u)) if u == "https://a.b/c"));
        assert!(matches!(link_action("HTTP://a.b", doc), Some(ViewerAction::OpenUrl(_))));
        assert_eq!(file("spec.md#uno").as_deref(), Some(Path::new("/r/docs/spec.md")));
        assert_eq!(file("mi%20plan.md?v=2").as_deref(), Some(Path::new("/r/docs/mi plan.md")));
        // En Windows, una ruta sin letra de unidad no se abre (`plataforma::may_check_on_disk`).
        let tmp = cfg!(unix).then_some(Path::new("/tmp/a b/x.rs"));
        assert_eq!(file("file:///tmp/a%20b/x.rs#L3").as_deref(), tmp);
        // Ni otros esquemas ni `file://` con host: con `xdg-open` podrían lanzar un programa.
        for nada in ["#uno", "mailto:a@b.c", "steam://run/1", "file://host/x", "javascript:alert(1)", ""] {
            assert!(link_action(nada, doc).is_none(), "{nada}");
        }
    }

    #[test]
    fn color_de_fondo_del_diff() {
        let t = Theme::default();
        assert_eq!(diff_bg(LineKind::Ctx, &t), None);
        assert_eq!(diff_bg(LineKind::Gap, &t), None);
        // Noctalia: fondo (40, 42, 54), verde (80, 250, 123) y rojo (255, 85, 85), al 18 %.
        assert_eq!(diff_bg(LineKind::Add, &t), Some(Color32::from_rgb(47, 79, 66)));
        assert_eq!(diff_bg(LineKind::Del, &t), Some(Color32::from_rgb(79, 50, 60)));
    }

    fn turno(number: usize, paths: &[&str]) -> (Turn, Vec<FileDiff>) {
        let t = Turn { number, ..Turn::default() };
        (t, paths.iter().map(|p| FileDiff::Whole { path: PathBuf::from(p), added: 0, removed: 0, lines: vec![] }).collect())
    }

    #[test]
    fn turno_de_cambios() {
        let edit = |id: &str, path: &str| crate::changes::Edit { path: PathBuf::from(path), tool_use_id: id.into(), ..Default::default() };
        let mut turns = vec![turno(1, &["a.rs"]), turno(2, &["b.rs", "c.rs"]), turno(3, &[])];
        turns[0].0.edits = vec![edit("toolu_1", "a.rs")];
        turns[1].0.edits = vec![edit("toolu_2", "b.rs"), edit("toolu_3", "c.rs")];
        assert_eq!(turn_of(&turns, "toolu_2"), Some(1));
        assert_eq!(turn_of(&turns, "toolu_1"), Some(0));
        assert_eq!(turn_of(&turns, "toolu_9"), None);
        assert_eq!(file_of(&turns[1], "toolu_3"), Some(1));
    }

    #[test]
    fn solo_releen_los_cambios_de_ficheros_y_el_fin_del_turno() {
        let e = |kind, tool: Option<&str>| crate::live::HookEvent {
            agent: stats::Agent::Claude,
            session: "s".into(),
            kind,
            detail: tool.map(String::from),
            cwd: "/r".into(),
            pid: None,
            at: 0,
            transcript: None,
            agent_id: None,
            file: None,
        };
        use crate::live::Kind::*;
        for tool in ["Edit", "MultiEdit", "Write", "Bash"] {
            assert!(rereads_changes(&e(ToolDone, Some(tool))), "{tool}");
        }
        assert!(rereads_changes(&e(Stop, None)));
        for (kind, tool) in [(ToolDone, Some("Read")), (ToolDone, None), (Tool, Some("Edit")), (Prompt, None)] {
            assert!(!rereads_changes(&e(kind, tool)), "{kind:?} {tool:?}");
        }
    }

    #[test]
    fn seguir_al_agente_abre_el_fichero_de_su_herramienta() {
        let hook = |name: &str, tool: &str, input: &str| {
            let json = format!(r#"{{"session_id":"s1","hook_event_name":"{name}","tool_name":"{tool}","tool_input":{input},"cwd":"/repo"}}"#);
            crate::live::parse_hook(stats::Agent::Claude, &json, None, 0).unwrap()
        };
        // En Windows, una ruta absoluta lleva letra de unidad (`plataforma::may_check_on_disk`).
        let abs = if cfg!(windows) { "C:/repo/src/a.rs" } else { "/repo/src/a.rs" };
        let read = hook("PreToolUse", "Read", &format!(r#"{{"file_path":"{abs}","offset":120,"limit":40}}"#));
        assert_eq!(follow_target(&read, Some("s1")), Some((PathBuf::from(abs), Some(120))));
        assert_eq!(follow_target(&read, Some("otra")), None, "solo la sesión del panel con foco");
        assert_eq!(follow_target(&read, None), None);
        for tool in ["Edit", "MultiEdit", "Write"] {
            let e = hook("PreToolUse", tool, r#"{"file_path":"b.rs","old_string":"x"}"#);
            assert_eq!(follow_target(&e, Some("s1")), Some((PathBuf::from("/repo/b.rs"), None)), "{tool}: relativa al cwd");
        }
        assert_eq!(follow_target(&hook("PreToolUse", "Bash", r#"{"command":"cat a.rs"}"#), Some("s1")), None);
        assert_eq!(follow_target(&hook("PreToolUse", "Grep", r#"{"pattern":"x","path":"/repo"}"#), Some("s1")), None);
        assert_eq!(follow_target(&hook("PostToolUse", "Read", r#"{"file_path":"/repo/a.rs"}"#), Some("s1")), None, "solo antes de usarla");
        assert_eq!(follow_target(&hook("PreToolUse", "Read", &format!(r#"{{"file_path":"{abs}","offset":0}}"#)), Some("s1")).unwrap().1, None);
        // En Windows, «Seguir al agente» no abre una ruta de red: el visor la leería sin que nadie haga clic.
        if cfg!(windows) {
            for path in [r"\\\\servidor\\x\\a.rs", "//servidor/x/a.rs", r"\\\\?\\UNC\\s\\x\\a.rs"] {
                let e = hook("PreToolUse", "Read", &format!(r#"{{"file_path":"{path}"}}"#));
                assert_eq!(follow_target(&e, Some("s1")), None, "{path}");
            }
        }
    }

    #[test]
    fn el_aviso_no_deja_flecha_atras() {
        let p = tmp("tras-aviso.txt");
        std::fs::write(&p, "uno\n").unwrap();
        let mut v = Viewer::new(|| {});
        v.show_notice("Este panel no tiene una sesión de Claude");
        v.open_file(p.clone(), None);
        assert!(v.back.is_none(), "sin sesión no hay cambios a los que volver");
        esperar(&mut v);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn dos_mensajes_de_la_misma_carga() {
        let mut v = Viewer::new(|| {});
        v.generation = 3;
        let code = |toks: Vec<Toks>| Content::Code { lines: vec!["fn f() {}".into()], toks, cut: false };
        v.tx.send((3, code(vec![]), None, false)).unwrap();
        v.poll();
        assert!(matches!(&v.content, Content::Code { toks, .. } if toks.is_empty()), "el texto plano se enseña ya");
        assert_ne!(v.loaded, v.generation, "la carga sigue en marcha hasta el resaltado");
        v.tx.send((3, code(vec![vec![(0..2, Tok::Keyword)]]), None, true)).unwrap();
        v.poll();
        assert!(matches!(&v.content, Content::Code { toks, .. } if toks.len() == 1), "el resaltado sustituye al texto plano");
        assert_eq!(v.loaded, 3);
    }

    #[test]
    fn mas_de_un_mega_no_se_resalta() {
        let p = tmp("enorme.rs");
        let text: String = (0..80_000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        assert!(text.len() as u64 > HIGHLIGHT_MAX);
        std::fs::write(&p, text).unwrap();
        let mut v = Viewer::new(|| {});
        v.open_file(p.clone(), None);
        for _ in 0..3000 {
            v.poll();
            if v.loaded == v.generation {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(v.loaded, v.generation, "una sola carga, sin esperar al resaltado");
        assert!(matches!(&v.content, Content::Code { toks, .. } if toks.iter().all(Vec::is_empty)), "sin tramos de color");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn fichero_grande_llega_resaltado() {
        let p = tmp("grande-resaltado.rs");
        let text: String = (0..20_000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        assert!(text.len() as u64 > PLAIN_FIRST);
        std::fs::write(&p, text).unwrap();
        let mut v = Viewer::new(|| {});
        v.open_file(p.clone(), None);
        // syntect tarda segundos con este tamaño: antes llega el texto plano.
        let mut plain = false;
        for _ in 0..3000 {
            v.poll();
            plain |= matches!(&v.content, Content::Code { toks, .. } if toks.iter().all(Vec::is_empty)) && v.loaded != v.generation;
            if v.loaded == v.generation {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(plain, "el texto plano llega antes que el resaltado");
        assert!(matches!(&v.content, Content::Code { toks, .. } if toks.iter().any(|t| !t.is_empty())), "el último mensaje trae el resaltado");
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn recargar_grande_no_vuelve_a_texto_plano() {
        let p = tmp("grande-recarga.rs");
        let text: String = (0..20_000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        std::fs::write(&p, text).unwrap();
        let mut v = Viewer::new(|| {});
        v.open_file(p.clone(), None);
        let wait = |v: &mut Viewer, check_plain: bool| {
            for _ in 0..3000 {
                v.poll();
                assert!(
                    !(check_plain && matches!(&v.content, Content::Code { toks, .. } if toks.iter().all(Vec::is_empty))),
                    "la recarga no enseña el texto sin resaltar"
                );
                if v.loaded == v.generation {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("la carga no termina");
        };
        wait(&mut v, false);
        v.mtime = None;
        v.check_file();
        assert_ne!(v.loaded, v.generation, "check_file lanza la recarga");
        wait(&mut v, true);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn cerrar_olvida_los_cambios() {
        let mut v = Viewer::new(|| {});
        v.show_notice("Este panel no tiene una sesión de Claude");
        assert!(v.is_changes());
        v.close();
        assert!(!v.is_changes());
        v.back = Some(Content::Loading);
        v.changes = true;
        v.close();
        assert!(v.back.is_none() && !v.is_changes(), "un Ctrl+clic posterior no enseña «←»");
    }

    #[test]
    fn rotulo_del_turno() {
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let mut t = turno(14, &["a"]).0;
        t.at_ms = (1_000_000 - 120) * 1000;
        assert_eq!(turn_label(&t, 1, now), "Turno 14 · hace 2 min · 1 fichero");
        t.at_ms = 1_000_000 * 1000;
        assert_eq!(turn_label(&t, 3, now), "Turno 14 · ahora · 3 ficheros");
    }

    #[test]
    fn releer_conserva_turno_y_fichero() {
        let old = vec![turno(2, &["a", "b"]), turno(5, &["c"]), turno(7, &["d"])];
        // Un turno anterior: se queda, y su fichero por ruta aunque cambie de sitio.
        let new = vec![turno(2, &["x", "a", "b"]), turno(5, &["c"]), turno(7, &["d"]), turno(9, &["e"])];
        assert_eq!(keep_selection(&old, 0, 1, &new), (0, 2));
        // El último: se pasa al nuevo último.
        assert_eq!(keep_selection(&old, 2, 0, &new), (3, 0));
        // El turno ya no está o el fichero tampoco: el último turno, o el primer fichero.
        let sin_2 = vec![turno(5, &["c"]), turno(7, &["z"])];
        assert_eq!(keep_selection(&old, 0, 1, &sin_2), (1, 0));
        assert_eq!(keep_selection(&old, 2, 0, &sin_2), (1, 0));
        assert_eq!(keep_selection(&old, 0, 0, &[]), (0, 0));
    }

    /// La tarjeta de un aviso se pinta una vez, desde su primera fila, aunque esa fila ya haya salido de la vista, y las
    /// líneas de detrás bajan lo que ocupa.
    #[test]
    fn la_tarjeta_se_pinta_con_su_primera_fila_fuera_de_la_vista() {
        let (theme, font) = (Theme::default(), FontId::monospace(14.0));
        let lines: Vec<DiffLine> = (1..=40).map(|n| DiffLine { kind: LineKind::Ctx, old: Some(n), new: Some(n), text: format!("linea{n}") }).collect();
        let slots = [Slot { at: 2, rows: 6 }];
        let ctx = egui::Context::default();
        let run = |down: f32| {
            let (mut cards, mut row_h) = (vec![], 0.0);
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                row_h = ui.fonts_mut(|f| f.row_height(&font));
                diff_rows(ui, &[&lines], &[], (0, 0), vec2(0.0, -down * row_h), &font, &theme, &slots, |ui, k, y| cards.push((k, y - ui.clip_rect().top())));
            });
            out.textures_delta.clear();
            let mut ys = std::collections::HashMap::new();
            for c in out.shapes {
                if let egui::Shape::Text(t) = c.shape {
                    ys.insert(t.galley.text().to_string(), t.pos.y);
                }
            }
            (cards, row_h, ys)
        };
        let (cards, row_h, ys) = run(0.0);
        assert!(matches!(cards[..], [(0, y)] if (y - 2.0 * row_h).abs() < 1.0), "{cards:?}");
        assert!((ys["linea3"] - ys["linea2"] - 7.0 * row_h).abs() < 1.0, "la línea 3 va detrás de las 6 filas");
        // Cuatro filas más abajo: las dos primeras líneas y las dos primeras filas de la tarjeta ya no se ven.
        run(4.0);
        run(0.0);
        let (cards, row_h, ys) = run(0.0);
        assert!(matches!(cards[..], [(0, y)] if (y + 2.0 * row_h).abs() < 1.0), "{cards:?}");
        assert!(!ys.contains_key("linea2") && ys.contains_key("linea3"));
    }

    #[test]
    fn carga_los_cambios_de_una_sesion() {
        use serde_json::json;
        let root = tmp("raiz");
        let proj = root.join("-tmp-p");
        std::fs::create_dir_all(&proj).unwrap();
        let edit = |ts: &str, id: &str, path: &str, original: Option<&str>, old: &str, new: &str| {
            json!({"type":"user","timestamp":ts,
                "message":{"role":"user","content":[{"tool_use_id":id,"type":"tool_result","content":"ok"}]},
                "toolUseResult":{"filePath":path,"originalFile":original,
                    "structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":[format!("-{old}"),format!("+{new}")]}]}})
            .to_string()
        };
        let lines = [
            json!({"type":"user","timestamp":"2026-12-03T10:00:00Z","message":{"role":"user","content":"cambia a.rs"}}).to_string(),
            edit("2026-12-03T10:00:01Z", "t1", "/p/a.rs", Some("\tlet a = 1;\n"), "  let a = 1;", "  let a = 2;"),
            edit("2026-12-03T10:00:02Z", "t2", "/p/a.rs", None, "  let a = 2;", "  let a = 3;"),
            edit("2026-12-03T10:00:03Z", "t3", "/p/b.rs", None, "x", "y"),
        ];
        std::fs::write(proj.join("s1.jsonl"), lines.join("\n") + "\n").unwrap();
        let hl = Highlighter::load();
        let Content::Changes { turns, toks, turn, file } = load_changes("s1", std::slice::from_ref(&root), Some(&root.join("antes")), Some(&hl)) else {
            panic!("se esperaba Changes");
        };
        assert_eq!((turns.len(), turn, file), (1, 0, 0));
        let diffs = &turns[0].1;
        // a.rs: dos cambios con `originalFile` en el primero → un solo diff, con el tabulador ya cambiado.
        let FileDiff::Whole { lines, added: 1, removed: 1, .. } = &diffs[0] else { panic!("{:?}", diffs[0]) };
        assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["    let a = 1;", "  let a = 3;"]);
        assert!(toks[0][0][0].iter().any(|(_, t)| *t == Tok::Keyword), "resaltado por la extensión: {:?}", toks[0][0]);
        // b.rs: sin contenido de antes → por separado.
        assert!(matches!(&diffs[1], FileDiff::Separate { edits, .. } if edits.len() == 1));
        assert!(matches!(load_changes("otra", std::slice::from_ref(&root), Some(&root), None), Content::Notice(e) if e == "Aún no hay transcript de esta sesión"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn markdown_resalta_sus_bloques_de_codigo() {
        let p = tmp("plan.md");
        std::fs::write(&p, "# Plan\n\n```rust\nfn main() {}\n```\n").unwrap();
        let hl = Highlighter::load();
        match load(&p, Some(&hl)) {
            Content::Markdown { blocks, source, code } => {
                assert_eq!(blocks.len(), 2);
                assert_eq!(source.len(), 5);
                assert!(code[0].0.is_empty());
                assert_eq!(code[1].0, ["fn main() {}"]);
                assert!(code[1].1[0].contains(&(0..2, Tok::Keyword)), "{:?}", code[1]);
            }
            _ => panic!("se esperaba Markdown"),
        }
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn cambios_desde_la_conversacion_la_guardan() {
        let mut v = Viewer::new(|| {});
        v.open_conversation(ConversationView::new("sesion-x".into(), String::new(), None, || {}));
        assert_eq!(v.conversation_session(), Some("sesion-x"));
        v.open_changes_at("sesion-x".into(), String::new(), "t1".into());
        assert!(v.is_changes());
        assert_eq!(v.conversation_session(), None);
        assert_eq!(v.parked_session(), Some("sesion-x"));
        assert!(v.conversation_mut().is_some(), "la guardada sigue recibiendo lo nuevo");
        assert!(v.restore_conversation());
        assert_eq!(v.conversation_session(), Some("sesion-x"));
        assert!(!v.is_changes());
        assert_eq!(v.parked_session(), None);
        // Cambios abierto por otro camino no guarda nada.
        v.open_changes("sesion-x".into(), String::new());
        assert_eq!(v.parked_session(), None);
        assert!(!v.restore_conversation());
    }

    /// Lo que se lee en el modo Cambios con un aviso en la línea 3 de `/p/a.rs` y los `diffs` de cada turno, con el turno `turn` a la vista.
    fn textos_de_cambios(turns: Vec<(Turn, Vec<FileDiff>)>, mut turn: usize) -> Vec<String> {
        let (theme, font) = (Theme::default(), FontId::monospace(14.0));
        let pal = crate::themes::palette(&theme);
        let mut review = Review::default();
        review.put_finding(crate::findings::Finding {
            key: "k".into(),
            severity: crate::findings::Severity::Critical,
            title: "Se pierde".into(),
            detail: String::new(),
            fix: String::new(),
            source: "revisor".into(),
            path: "/p/a.rs".into(),
            lines: Some((3, 3)),
        });
        let toks: Vec<Vec<Vec<Toks>>> = turns.iter().map(|(_, d)| d.iter().map(|_| vec![]).collect()).collect();
        let ctx = egui::Context::default();
        let mut texts = vec![];
        for _ in 0..2 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(700.0, 600.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                changes_ui(ui, &turns, &toks, &mut turn, &mut 0, Path::new("/p"), Vec2::ZERO, false, &font, (&theme, &pal), &mut review);
            });
            out.textures_delta.clear();
            texts = out.shapes.iter().filter_map(|s| if let egui::Shape::Text(t) = &s.shape { Some(t.galley.text().to_string()) } else { None }).collect();
        }
        texts
    }

    #[test]
    fn un_aviso_se_lee_aunque_no_haya_diff() {
        let texts = textos_de_cambios(vec![(Turn { number: 1, ..Turn::default() }, vec![FileDiff::Unsaved { path: "/p/a.rs".into(), lines: vec![] }])], 0);
        assert!(texts.iter().any(|t| t.contains("Se pierde")), "{texts:?}");
    }

    #[test]
    fn un_aviso_solo_va_bajo_su_linea_en_el_ultimo_turno_que_toca_el_fichero() {
        let diff = || FileDiff::Whole { path: "/p/a.rs".into(), added: 1, removed: 0, lines: vec![DiffLine { kind: LineKind::Add, old: None, new: Some(3), text: "x".into() }] };
        let turns = || vec![(Turn { number: 1, ..Turn::default() }, vec![diff()]), (Turn { number: 2, ..Turn::default() }, vec![diff()])];
        // Fuera de su línea, la tarjeta dice cuál es.
        let loose = |turn| textos_de_cambios(turns(), turn).iter().any(|t| t.contains("línea 3 · revisor"));
        assert_eq!((loose(0), loose(1)), (true, false));
    }

    #[test]
    fn un_turno_del_que_solo_se_sabe_que_falta_algo() {
        let lost = crate::changes::Lost { orders: true, ..Default::default() };
        let texts = textos_de_cambios(vec![(Turn { number: 1, lost, ..Turn::default() }, vec![])], 0);
        assert!(texts.iter().any(|t| t == "Puede faltar lo que cambió una orden de Bash") && !texts.iter().any(|t| t.contains("comprobado")), "{texts:?}");
    }
}
