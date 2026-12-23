//! Explorador de carpetas del visor: la ruta por partes, con historial; la lista o la cuadrícula con miniaturas; el
//! filtro que se escribe sin pulsar nada antes, y lo que dicen git y la sesión de cada entrada. El disco lo leen los hilos de
//! `folder.rs`: aquí solo se pinta. Es también quien sabe qué fichero se está viendo (`file`), porque el historial pasa por
//! carpetas y ficheros; su contenido lo pinta `viewer.rs`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use egui::{Align2, Key, Rect, ScrollArea, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};

use crate::config::Theme;
use crate::conversation_view::pix;
use crate::file_icons::{self as icons, Icon};
use crate::folder::{self, By, Entry, Listing, News, Sort, Watch};
use crate::links::Target;
use crate::pixel_art::{self as art, Canvas, Level};
use crate::repo::{Git, Marks};
use crate::skins::{Chrome, Look, Skin};
use crate::themes::{mix, scale::{LINE, S1, S2, S3, SMALL}};
use crate::thumbs::Thumbs;
use crate::viewer::{ViewerAction, rgb};
use crate::viewer_kit::{self as kit, TOOL_H, Tool};

/// Cómo se ven las carpetas. Vale para todas y se guarda (`ViewerAction::Prefs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Prefs {
    pub grid: bool,
    /// Los ocultos y los ignorados por git se ven, atenuados.
    pub hidden: bool,
    pub sort: Sort,
}

const NAMES: [(By, &str); 4] = [(By::Name, "nombre"), (By::Kind, "tipo"), (By::Size, "tamano"), (By::Date, "fecha")];

impl Default for Prefs {
    fn default() -> Self {
        Prefs { grid: false, hidden: true, sort: Sort { by: By::Name, rev: false } }
    }
}

impl Prefs {
    /// `cuadricula sin-ocultos fecha al-reves`: solo lo que no es lo de siempre.
    pub fn to_setting(self) -> String {
        let by = NAMES.iter().find(|(b, _)| *b == self.sort.by).map_or("nombre", |(_, n)| n);
        [self.grid.then_some("cuadricula"), (!self.hidden).then_some("sin-ocultos"), Some(by), self.sort.rev.then_some("al-reves")].into_iter().flatten().collect::<Vec<_>>().join(" ")
    }

    pub fn from_setting(s: &str) -> Prefs {
        let has = |w: &str| s.split(' ').any(|x| x == w);
        let by = NAMES.iter().find(|(_, n)| has(n)).map_or(By::Name, |(b, _)| *b);
        Prefs { grid: has("cuadricula"), hidden: !has("sin-ocultos"), sort: Sort { by, rev: has("al-reves") } }
    }
}

/// Un sitio del historial: una carpeta o un fichero de ella.
#[derive(Clone, Default, Debug)]
struct Spot {
    dir: PathBuf,
    file: Option<(PathBuf, Option<u32>)>,
    /// Lo elegido, por su nombre, y cuánto se había desplazado la lista o el fichero.
    sel: Option<String>,
    top: f32,
}

/// Pasos del historial que se guardan.
const HISTORY: usize = 100;

enum State {
    Loading(Instant),
    Ready,
    Error(String),
    /// Una ruta de red: no se toca hasta que se pulse «Abrir».
    Network,
}

pub struct Explorer {
    wake: Arc<dyn Fn() + Send + Sync>,
    home: PathBuf,
    spots: Vec<Spot>,
    at: usize,
    pub prefs: Prefs,
    state: State,
    watch: Option<Watch>,
    /// Número de la carpeta que se mira: lo que llega de otra se tira.
    generation: u64,
    tx: Sender<(u64, News)>,
    rx: Receiver<(u64, News)>,
    listing: Option<Arc<Listing>>,
    /// Lo último que ha dicho `image_place`, y de qué lista: buscarlo en cada frame entre miles de ficheros se nota.
    placed: Option<(PathBuf, Arc<Listing>, Place)>,
    marks: Arc<Marks>,
    /// Entradas de esta carpeta que ha cambiado la sesión.
    touched: HashSet<String>,
    filter: String,
    /// Índices de `listing` que se ven, tras el filtro y los ocultos.
    view: Vec<u32>,
    hidden: usize,
    sel: Option<usize>,
    /// Lo pintado en el último frame: la primera entrada a la vista, ancho de la lista (sin su barra), columnas y
    /// alto de una fila.
    first: usize,
    width: f32,
    cols: usize,
    pitch: f32,
    /// Desplazamiento que hay que poner en el próximo frame, y si hay que llevar a la vista lo elegido.
    scroll_to: Option<f32>,
    reveal: bool,
    /// La red en la que ya se ha dicho que sí.
    allowed: Option<PathBuf>,
    /// La carpeta de la sesión, si la hay (`repo::open`).
    pub session: Option<PathBuf>,
    thumbs: Option<Thumbs>,
    /// Lo que se acaba de hacer, unos segundos al pie, y si salió mal.
    note: Option<(String, bool, Instant)>,
    /// Con `ARUSTY_PROFILE`: cuándo se pidió la carpeta.
    asked: Option<Instant>,
    /// Depuración: `ARUSTY_VISOR_DESPLAZAR=1` baja una fila por frame.
    demo_scroll: bool,
}

/// Qué puesto ocupa una imagen entre las de su carpeta, y cuántas hay.
type Place = Option<(usize, usize)>;

const NOTE_FOR: Duration = Duration::from_secs(4);
/// Antes de esto no se dice «Leyendo…»: casi todas las carpetas llegan antes y el aviso sería un parpadeo.
pub const QUIET: Duration = Duration::from_millis(200);

/// Los colores con los que se pinta un frame.
#[derive(Clone, Copy)]
pub struct Paint<'a> {
    pub look: &'a Look,
    pub chrome: &'a Chrome,
    /// El de `viewer_kit::body`.
    pub theme: &'a Theme,
}

/// Lo que se puede hacer con un fichero o una carpeta.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Do {
    Attach,
    Copy,
    Editor,
    Reveal,
}

/// Los botones del pie: siempre los mismos y en su sitio. Una carpeta no se abre en el editor.
pub fn file_tools(dir: bool) -> Vec<Tool<Do>> {
    vec![
        Tool::new(Do::Attach, kit::CLIP, "Al chat", "Adjuntarlo al próximo mensaje del panel con foco"),
        Tool::new(Do::Copy, kit::COPY, "Copiar ruta", "Copiar la ruta completa"),
        Tool::new(Do::Editor, art::PENCIL, "Editor", if dir { "Solo para ficheros" } else { "Abrirlo en tu editor" }).enabled(!dir),
        Tool::new(Do::Reveal, kit::OUT, "Gestor", "Enseñarlo en el gestor de ficheros"),
    ]
}

#[derive(Clone, Copy, PartialEq)]
enum Nav {
    Back,
    Forward,
    Up,
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    List,
    Grid,
    Hidden,
}

impl Explorer {
    /// `wake` pide un frame cuando llega algo de otro hilo. No lee nada hasta que se pinta.
    pub fn new(dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Explorer {
        let (tx, rx) = channel();
        Explorer {
            wake,
            home: std::env::home_dir().unwrap_or_default(),
            spots: vec![Spot { dir, ..Default::default() }],
            at: 0,
            prefs: Prefs::default(),
            state: State::Loading(Instant::now()),
            watch: None,
            generation: 0,
            tx,
            rx,
            listing: None,
            placed: None,
            marks: Arc::default(),
            touched: HashSet::new(),
            filter: String::new(),
            view: vec![],
            hidden: 0,
            sel: None,
            first: 0,
            width: 0.0,
            cols: 1,
            pitch: 0.0,
            scroll_to: None,
            reveal: false,
            allowed: None,
            session: None,
            thumbs: None,
            note: None,
            asked: None,
            demo_scroll: std::env::var_os("ARUSTY_VISOR_DESPLAZAR").is_some(),
        }
    }

    fn spot(&self) -> &Spot {
        &self.spots[self.at]
    }

    pub fn dir(&self) -> &Path {
        &self.spot().dir
    }

    /// El fichero que se está viendo y su línea; `None` si es la carpeta.
    pub fn file(&self) -> Option<&(PathBuf, Option<u32>)> {
        self.spot().file.as_ref()
    }

    /// Cuánto se había desplazado el fichero que se ve.
    pub fn top(&self) -> f32 {
        self.spot().top
    }

    pub fn set_top(&mut self, top: f32) {
        self.spots[self.at].top = top;
    }

    /// Va a la carpeta `dir`.
    pub fn go(&mut self, dir: PathBuf) {
        if self.file().is_none() && self.dir() == dir {
            return;
        }
        // Al subir, lo elegido es la carpeta de la que se viene.
        let from = self.file().map_or(self.dir(), |(p, _)| p);
        let sel = from.strip_prefix(&dir).ok().and_then(|p| p.components().next()).map(|c| c.as_os_str().to_string_lossy().into_owned());
        self.push(Spot { dir, sel, ..Default::default() });
    }

    /// Enseña el fichero `path`, que queda elegido en su carpeta.
    pub fn open(&mut self, path: PathBuf, line: Option<u32>) {
        if self.file().is_some_and(|(p, l)| *p == path && *l == line) {
            return;
        }
        self.push(Self::file_spot(path, line));
    }

    /// Como `open`, sin añadir un paso al historial si ya se veía un fichero («Seguir al agente», las flechas entre imágenes).
    pub fn swap(&mut self, path: PathBuf, line: Option<u32>) {
        if self.file().is_none() {
            return self.open(path, line);
        }
        let before = self.dir().to_path_buf();
        self.spots[self.at] = Self::file_spot(path, line);
        self.arrive(before);
    }

    fn file_spot(path: PathBuf, line: Option<u32>) -> Spot {
        let dir = folder::parent(&path).unwrap_or_default();
        Spot { dir, sel: path.file_name().map(|n| n.to_string_lossy().into_owned()), file: Some((path, line)), top: 0.0 }
    }

    /// Lo que parecía un fichero es una carpeta.
    pub fn file_is_dir(&mut self) {
        let Some((path, _)) = self.spots[self.at].file.take() else { return };
        let before = std::mem::replace(&mut self.spots[self.at], Spot { dir: path, ..Default::default() }).dir;
        self.arrive(before);
    }

    fn push(&mut self, spot: Spot) {
        let before = self.dir().to_path_buf();
        self.spots.truncate(self.at + 1);
        self.spots.push(spot);
        if self.spots.len() > HISTORY {
            self.spots.remove(0);
        }
        self.at = self.spots.len() - 1;
        self.arrive(before);
    }

    fn step(&mut self, to: usize) {
        let before = self.dir().to_path_buf();
        self.at = to;
        self.arrive(before);
    }

    pub fn back(&mut self) {
        if self.at > 0 {
            self.step(self.at - 1);
        }
    }

    fn forward(&mut self) {
        if self.at + 1 < self.spots.len() {
            self.step(self.at + 1);
        }
    }

    fn up(&mut self) {
        // Desde un fichero, a su carpeta.
        let to = if self.file().is_some() { Some(self.dir().to_path_buf()) } else { folder::parent(self.dir()) };
        if let Some(dir) = to {
            self.go(dir);
        }
    }

    /// Tras cambiar de sitio: la misma carpeta conserva su lista; otra se lee de nuevo.
    fn arrive(&mut self, before: PathBuf) {
        self.filter.clear();
        self.note = None;
        if self.dir() != before {
            self.unload();
        }
        self.rebuild();
        self.scroll_to = Some(self.spot().top);
        // Se llega a una carpeta desde dentro de ella: lo elegido tiene que verse.
        self.reveal = self.spot().top == 0.0;
    }

    fn unload(&mut self) {
        self.generation += 1;
        (self.watch, self.listing, self.placed, self.marks) = (None, None, None, Arc::default());
        self.touched.clear();
        self.state = State::Loading(Instant::now());
    }

    /// Deja de mirar el disco y suelta la lista y las miniaturas. Lo elegido y lo desplazado se guardan.
    pub fn pause(&mut self) {
        self.unload();
        self.thumbs = None;
        self.filter.clear();
        self.scroll_to = Some(self.spot().top);
    }

    fn load(&mut self) {
        let dir = self.dir().to_path_buf();
        if !crate::plataforma::may_check_on_disk(&dir) && !self.allowed.as_ref().is_some_and(|a| dir.starts_with(a)) {
            self.state = State::Network;
            return;
        }
        self.state = State::Loading(Instant::now());
        self.asked = std::env::var_os("ARUSTY_PROFILE").map(|_| Instant::now());
        let (generation, tx, wake) = (self.generation, self.tx.clone(), self.wake.clone());
        self.watch = Some(folder::watch(dir, self.session.clone(), self.prefs.sort, move |n| {
            if tx.send((generation, n)).is_ok() {
                wake();
            }
        }));
    }

    /// Recoge lo que han leído los hilos. Con `want`, empieza a leer la carpeta si no se estaba leyendo.
    pub fn poll(&mut self, want: bool) {
        if want && self.watch.is_none() && matches!(self.state, State::Loading(_)) {
            self.load();
        }
        while let Ok((generation, news)) = self.rx.try_recv() {
            if generation != self.generation {
                continue;
            }
            match news {
                News::Files(Ok(l)) => {
                    let first = self.listing.is_none();
                    let anchor = (!first).then(|| self.anchor()).flatten();
                    self.listing = Some(l);
                    self.state = State::Ready;
                    self.rebuild();
                    if first {
                        self.reveal = self.spot().top == 0.0;
                        if let Some(t) = self.asked.take() {
                            eprintln!("explorador: {} entradas a los {:.1} ms de pedirlas", self.view.len(), crate::profile::ms(t));
                        }
                    } else {
                        self.keep(anchor);
                    }
                }
                News::Files(Err(e)) => {
                    self.listing = None;
                    self.view.clear();
                    self.state = State::Error(e);
                }
                News::Git(m) => {
                    self.marks = m;
                    if !self.prefs.hidden {
                        let anchor = self.anchor();
                        self.rebuild();
                        self.keep(anchor);
                    }
                }
            }
        }
    }

    /// Algo ha podido cambiar en el repo.
    pub fn ask_git(&self) {
        if let Some(w) = &self.watch {
            w.ask_git();
        }
    }

    pub fn set_touched(&mut self, files: &HashSet<PathBuf>) {
        self.touched = folder::touched_in(self.dir(), files);
    }

    pub fn say(&mut self, text: String, error: bool) {
        self.note = Some((text, error, Instant::now()));
    }

    /// Lo que hay que decir al pie en vez de lo de siempre, y si es un error. Pide el frame en el que se quita.
    pub fn note(&mut self, ctx: &egui::Context) -> Option<(String, bool)> {
        let (text, error, at) = self.note.as_ref()?;
        let Some(left) = NOTE_FOR.checked_sub(at.elapsed()) else {
            self.note = None;
            return None;
        };
        ctx.request_repaint_after(left);
        Some((text.clone(), *error))
    }

    fn entry(&self, i: usize) -> Option<&Entry> {
        self.listing.as_ref()?.entries.get(*self.view.get(i)? as usize)
    }

    /// Un fichero oculto o ignorado por git: se atenúa y el interruptor lo quita.
    fn is_dim(marks: &Marks, e: &Entry) -> bool {
        e.hidden || matches!(marks.of(&e.name), Some((Git::Ignored, _)))
    }

    /// Vuelve a calcular lo que se ve. Se llama al cambiar la lista, el filtro o el interruptor, nunca en cada frame.
    fn rebuild(&mut self) {
        let Some(l) = self.listing.clone() else {
            self.view.clear();
            self.sel = None;
            return;
        };
        let q = folder::fold(self.filter.trim());
        self.view.clear();
        self.hidden = 0;
        for (i, e) in l.entries.iter().enumerate() {
            if !self.prefs.hidden && Self::is_dim(&self.marks, e) {
                self.hidden += 1;
            } else if q.is_empty() || e.key.contains(&q) {
                self.view.push(i as u32);
            }
        }
        let name = self.spot().sel.as_deref();
        self.sel = self.view.iter().position(|&i| Some(l.entries[i as usize].name.as_str()) == name);
        if self.sel.is_none() && !q.is_empty() && !self.view.is_empty() {
            self.select(0);
        }
    }

    fn select(&mut self, i: usize) {
        let Some(name) = self.entry(i).map(|e| e.name.clone()) else { return };
        self.sel = Some(i);
        self.spots[self.at].sel = Some(name);
        self.reveal = true;
    }

    /// La primera entrada a la vista y cuánto asoma: al llegar otra lista, la vista se queda en ella.
    fn anchor(&self) -> Option<(String, usize)> {
        let i = self.first;
        self.entry(i).map(|e| (e.name.clone(), i))
    }

    fn keep(&mut self, anchor: Option<(String, usize)>) {
        let Some((name, old)) = anchor.filter(|_| self.spot().top > 0.0) else { return };
        let Some(l) = &self.listing else { return };
        if let Some(new) = self.view.iter().position(|&i| l.entries[i as usize].name == name) {
            let rows = |i: usize| (i / self.cols.max(1)) as f32 * self.pitch;
            self.scroll_to = Some((self.spot().top + rows(new) - rows(old)).max(0.0));
        }
    }

    fn set_filter(&mut self, text: String) {
        if text != self.filter {
            self.filter = text;
            self.rebuild();
            (self.scroll_to, self.reveal) = (Some(0.0), true);
        }
    }

    /// Depuración (`ARUSTY_CARPETA_FILTRO`): lo que se escribiría en el filtro en cuanto llegue la carpeta.
    pub fn demo_filter(&mut self, text: String) {
        self.filter = text;
    }

    fn set_prefs(&mut self, prefs: Prefs) -> ViewerAction {
        let sort = prefs.sort != self.prefs.sort;
        self.prefs = prefs;
        if sort && let Some(w) = &self.watch {
            w.sort(prefs.sort);
        }
        self.rebuild();
        self.reveal = true;
        ViewerAction::Prefs(prefs.to_setting())
    }

    /// Abre la entrada `i`: entra en la carpeta o enseña el fichero.
    fn enter(&mut self, i: usize) {
        self.select(i);
        let Some(e) = self.entry(i) else { return };
        let (path, dir) = (e.path(self.dir()), e.dir);
        if dir { self.go(path) } else { self.open(path, None) }
    }

    /// La imagen que hay `by` puestos más allá de `path` en su carpeta, tal como está ordenada.
    pub fn image_beside(&self, path: &Path, by: isize) -> Option<PathBuf> {
        let images = self.images();
        let at = images.iter().position(|e| e.path(self.dir()) == path)?;
        let to = (at as isize + by).rem_euclid(images.len() as isize) as usize;
        (to != at).then(|| images[to].path(self.dir()))
    }

    /// Qué puesto ocupa `path` entre las imágenes de su carpeta, desde 1, y cuántas hay.
    pub fn image_place(&mut self, path: &Path) -> Option<(usize, usize)> {
        let list = self.listing.clone()?;
        if let Some((p, l, place)) = &self.placed
            && p == path
            && Arc::ptr_eq(l, &list)
        {
            return *place;
        }
        let images = self.images();
        let place = images.iter().position(|e| e.path(self.dir()) == path).map(|i| (i + 1, images.len()));
        self.placed = Some((path.to_path_buf(), list, place));
        place
    }

    fn images(&self) -> Vec<&Entry> {
        self.listing.iter().flat_map(|l| &l.entries).filter(|e| is_thumb(e, cfg!(windows))).collect()
    }

    /// La acción de un botón sobre `path`.
    pub fn act(&mut self, ctx: &egui::Context, what: Do, path: PathBuf, dir: bool, line: Option<u32>) -> Option<ViewerAction> {
        match what {
            Do::Attach => Some(ViewerAction::Attach(path)),
            Do::Copy => {
                ctx.copy_text(folder::shown(&path));
                self.say("Ruta copiada".into(), false);
                None
            }
            Do::Editor => Some(ViewerAction::OpenEditor(Target::File { path, line, col: None })),
            Do::Reveal if dir => Some(ViewerAction::OpenFolder(path)),
            Do::Reveal => Some(ViewerAction::ShowInFolder(path)),
        }
    }

    /// La fila de la ruta: atrás, adelante, subir y las partes. `root`: la carpeta de la sesión. `home`: qué dice «atrás»
    /// si no lleva al historial; devuelve `true` si se pulsa.
    pub fn nav(&mut self, ui: &mut egui::Ui, p: Paint, root: &Path, home: Option<&'static str>) -> bool {
        let can_back = home.is_some() || self.at > 0;
        let can_up = self.file().is_some() || folder::parent(self.dir()).is_some();
        let list = [
            Tool::new(Nav::Back, kit::BACK, "Atrás", home.unwrap_or("Lo que veías antes (Alt+←)")).enabled(can_back),
            Tool::new(Nav::Forward, kit::FORWARD, "Adelante", "Volver a avanzar (Alt+→)").enabled(self.at + 1 < self.spots.len()),
            // Con un fichero, Retroceso es del agente (`input::viewer_keeps`).
            Tool::new(Nav::Up, kit::UP, "Subir", if self.file().is_some() { "La carpeta en la que está" } else { "La carpeta de encima (Retroceso)" }).enabled(can_up),
        ];
        let mut out = false;
        let mut to = None;
        ui.horizontal(|ui| {
            match kit::tools(ui, p.look, p.chrome, &list, false) {
                Some(Nav::Back) if home.is_some() => out = true,
                Some(Nav::Back) => self.back(),
                Some(Nav::Forward) => self.forward(),
                Some(Nav::Up) => self.up(),
                None => {}
            }
            let path = self.file().map_or(self.dir(), |(p, _)| p).to_path_buf();
            to = crumbs_ui(ui, p, &path, root, &self.home, self.file().is_some());
        });
        if let Some(dir) = to {
            self.go(dir);
        }
        out
    }

    /// Pinta la carpeta. `focused`: el visor tiene el teclado.
    pub fn ui(&mut self, ui: &mut egui::Ui, p: Paint, focused: bool, root: &Path) -> Option<ViewerAction> {
        let mut action = None;
        self.nav(ui, p, root, None);
        if self.file().is_some() {
            return None;
        }
        action = self.bar(ui, p, focused).or(action);
        let (text, tools, target) = self.about(ui.ctx());
        if let Some(what) = kit::foot(ui, p.look, p.chrome, (&text.0, text.1), &tools) {
            action = self.act(ui.ctx(), what, target.0, target.1, None).or(action);
        }
        action = self.columns(ui, p).or(action);
        let look = *p.look;
        let body = kit::well(ui, &look, |ui| self.body(ui, p, focused));
        body.or(action)
    }

    /// Lo que se dice al pie y sobre qué actúan sus botones: lo elegido o, sin nada elegido, la carpeta.
    #[allow(clippy::type_complexity)]
    fn about(&mut self, ctx: &egui::Context) -> ((String, bool), Vec<Tool<Do>>, (PathBuf, bool)) {
        let note = self.note(ctx);
        let (says, target) = match self.sel.and_then(|i| self.entry(i)) {
            Some(e) => {
                let mut parts = vec![e.name.clone()];
                if !e.dir {
                    parts.push(folder::size_text(e.size));
                }
                if let Some(t) = e.mtime {
                    parts.push(ago(t));
                }
                match self.marks.of(&e.name) {
                    Some((Git::Changed, true)) => parts.push("con cambios dentro".into()),
                    Some((Git::Changed, false)) => parts.push("cambiado según git".into()),
                    Some((Git::Unsure, _)) => parts.push("puede haber cambiado: no se ha podido comprobar".into()),
                    Some((Git::New, _)) => parts.push("nuevo para git".into()),
                    Some((Git::Conflict, _)) => parts.push("en conflicto".into()),
                    Some((Git::Ignored, _)) => parts.push("ignorado por git".into()),
                    None => {}
                }
                if self.touched.contains(&e.name) {
                    parts.push(if e.dir { "Claude ha cambiado algo dentro".into() } else { "lo ha cambiado Claude en esta sesión".into() });
                }
                (parts.join(" · "), (e.path(self.dir()), e.dir))
            }
            None => {
                let mut parts = vec![count(self.view.len(), "elemento")];
                if self.hidden > 0 {
                    parts.push(count(self.hidden, "oculto"));
                }
                if self.listing.as_ref().is_some_and(|l| l.cut) {
                    parts.push("hay más: solo se leen los primeros 200.000".into());
                }
                if let Some(why) = self.marks.refused {
                    parts.push(format!("sin marcas de git: {why}"));
                }
                let changed = self.marks.changed();
                if changed > 0 {
                    parts.push(format!("{changed} con cambios"));
                }
                (if self.listing.is_some() { parts.join(" · ") } else { String::new() }, (self.dir().to_path_buf(), true))
            }
        };
        (note.unwrap_or((says, false)), file_tools(target.1), target)
    }

    /// El filtro y cómo se ve la carpeta.
    fn bar(&mut self, ui: &mut egui::Ui, p: Paint, focused: bool) -> Option<ViewerAction> {
        let mut prefs = self.prefs;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = S1;
            let list = [
                Tool::new(Show::List, kit::LIST, "Lista", "Una fila por fichero").on(!prefs.grid),
                Tool::new(Show::Grid, kit::GRID, "Cuadrícula", "Con miniaturas de las imágenes").on(prefs.grid),
                Tool::new(Show::Hidden, kit::EYE, "Ocultos", "Enseñar también los ocultos y los que ignora git").on(prefs.hidden),
            ];
            let tools = kit::tools_width(ui, p.look, &list, false);
            let (rect, r) = ui.allocate_exact_size(vec2((ui.available_width() - tools - S2).max(80.0), TOOL_H), Sense::click());
            self.filter_field(ui, p, rect, r, focused);
            ui.add_space(S1);
            match kit::tools(ui, p.look, p.chrome, &list, false) {
                Some(Show::List) => prefs.grid = false,
                Some(Show::Grid) => prefs.grid = true,
                Some(Show::Hidden) => prefs.hidden = !prefs.hidden,
                None => {}
            }
        });
        (prefs != self.prefs).then(|| self.set_prefs(prefs))
    }

    /// El campo del filtro. No es un campo de egui: con el foco en el visor, lo que se escribe va siempre aquí (`keys`).
    fn filter_field(&mut self, ui: &mut egui::Ui, p: Paint, rect: Rect, r: egui::Response, focused: bool) {
        let look = p.look;
        kit::field(ui.painter(), look, rect, focused);
        let mut c = Canvas::default();
        art::icon(&mut c, pos2(rect.left() + 16.0, rect.center().y).round(), art::LENS, rgb(if self.filter.is_empty() { look.weak } else { look.accent }));
        c.paint(ui.painter());
        let (left, mut right) = (rect.left() + 30.0, rect.right() - S2);
        let font = kit::row_font();
        if !self.filter.is_empty() {
            let x = Rect::from_center_size(pos2(rect.right() - 14.0, rect.center().y), Vec2::splat(20.0));
            let clear = ui.interact(x, r.id.with("quitar"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Quitar el filtro (Esc)");
            let mut c = Canvas::default();
            art::icon(&mut c, x.center().round(), art::CROSS, rgb(if clear.hovered() { look.fg } else { look.weak }));
            c.paint(ui.painter());
            right = x.left() - S1;
            // Sin la carpeta leída no hay nada que contar.
            let count = self.listing.as_ref().map_or(String::new(), |l| format!("{} de {}", thousands(self.view.len()), thousands(l.entries.len() - self.hidden)));
            let n = kit::one_line(ui.painter(), &count, egui::FontId::monospace(SMALL), rgb(look.weak), rect.width() / 2.0);
            right -= n.size().x;
            ui.painter().galley(pos2(right, rect.center().y - n.size().y / 2.0), n, rgb(look.weak));
            right -= S2;
            if clear.clicked() {
                self.set_filter(String::new());
            }
        }
        // Lo último que se escribe es lo que se ve si no cabe.
        let clip = Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()));
        let painter = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
        let (text, color) = if self.filter.is_empty() { (if focused { "Escribe para filtrar" } else { "Pulsa aquí y escribe para filtrar" }, look.weak) } else { (self.filter.as_str(), look.fg) };
        let g = painter.layout_no_wrap(text.to_string(), font, rgb(color));
        let over = if self.filter.is_empty() { 0.0 } else { (g.size().x + 3.0 - clip.width()).max(0.0) };
        let at = pos2(left - over, rect.center().y - g.size().y / 2.0);
        let end = if self.filter.is_empty() { at.x } else { at.x + g.size().x + 1.0 };
        painter.galley(at, g, rgb(color));
        if focused {
            let w = if look.skin.is_pixel() { 2.0 } else { 1.0 };
            painter.rect_filled(Rect::from_min_size(pos2(end.round(), rect.center().y.round() - 8.0), vec2(w, 16.0)), 0.0, rgb(look.accent));
        }
        r.widget_info(|| egui::WidgetInfo::text_edit(true, "", &self.filter, "Filtrar"));
        r.on_hover_cursor(egui::CursorIcon::Text);
    }

    /// Los títulos de las columnas, que ordenan. En la cuadrícula, los mismos, seguidos.
    fn columns(&mut self, ui: &mut egui::Ui, p: Paint) -> Option<ViewerAction> {
        let look = p.look;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEAD_H), Sense::hover());
        let room = rect.width() - inset(look) * 2.0;
        let cols = Columns::new(if (room - BAR_W - 1.0..room).contains(&self.width) { self.width } else { room });
        let left = rect.left() + inset(look);
        let mut sort = self.prefs.sort;
        let color = |on: bool, over: bool| rgb(if over { look.fg } else if on { look.accent } else { look.weak });
        let font = egui::FontId::monospace(SMALL);
        let mut x = left + S2;
        for (by, label) in [(By::Name, "Nombre"), (By::Kind, "Tipo"), (By::Size, "Tamaño"), (By::Date, "Cambiado")] {
            let on = sort.by == by;
            let label = crate::module_view::caption(look, label);
            let w = ui.painter().layout_no_wrap(label.clone(), font.clone(), rgb(look.fg)).size().x;
            // En la lista, cada título sobre su columna; las cifras van a la derecha.
            let at = if self.prefs.grid {
                x
            } else {
                match by {
                    By::Name => x,
                    By::Kind if cols.kind == 0.0 => continue,
                    By::Kind => left + cols.name,
                    By::Size => left + cols.name + cols.kind + cols.marks + cols.size - w - ARROW_W,
                    By::Date => left + cols.name + cols.kind + cols.marks + cols.size + cols.date - w - ARROW_W,
                }
            };
            let hit = Rect::from_min_size(pos2(at - S1, rect.top()), vec2(w + ARROW_W + S1, rect.height()));
            let r = ui.interact(hit, ui.scope_id().with(("orden", label.as_str())), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let fg = color(on, r.hovered());
            ui.painter().text(pos2(at, rect.center().y), Align2::LEFT_CENTER, &label, font.clone(), fg);
            if on {
                // Hacia abajo, lo mayor, lo último o la Z primero.
                let down = matches!(by, By::Size | By::Date) != sort.rev;
                kit::triangle(ui.painter(), pos2(at + w + ARROW_W / 2.0 + 1.0, rect.center().y), down, fg);
            }
            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &label));
            if r.on_hover_text("Ordenar así; otra vez, al revés").clicked() {
                sort = Sort { by, rev: on && !sort.rev };
            }
            x = at + w + ARROW_W + S3;
        }
        (sort != self.prefs.sort).then(|| self.set_prefs(Prefs { sort, ..self.prefs }))
    }

    fn body(&mut self, ui: &mut egui::Ui, p: Paint, focused: bool) -> Option<ViewerAction> {
        let look = p.look;
        let folder = crate::viewer_head::Mode::Files.icon();
        match &self.state {
            State::Loading(since) => {
                match QUIET.checked_sub(since.elapsed()) {
                    Some(left) => ui.ctx().request_repaint_after(left),
                    None => crate::viewer_head::empty(ui, look, folder, "Leyendo la carpeta…", "Un disco lento o de red puede tardar."),
                }
                if focused {
                    self.keys(ui, 1, 1);
                }
                return None;
            }
            State::Error(e) => {
                crate::viewer_head::empty(ui, look, art::CROSS, "No se puede abrir", &format!("{}\n{e}", folder::shown(self.dir())));
                if focused {
                    self.keys(ui, 1, 1);
                }
                return None;
            }
            State::Network => {
                let text = format!("{}\nEs una carpeta de otra máquina. Al abrirla, Windows le manda tu usuario.", folder::shown(self.dir()));
                crate::viewer_head::empty(ui, look, art::PLUG, "Carpeta de red", &text);
                ui.add_space(S2);
                if ui.vertical_centered(|ui| crate::module_view::button(ui, look, "Abrir", true)).inner.clicked() {
                    self.allowed = Some(self.dir().to_path_buf());
                    self.load();
                }
                return None;
            }
            State::Ready => {}
        }
        if self.view.is_empty() {
            let all = self.listing.as_ref().is_some_and(|l| l.entries.is_empty());
            let (title, text) = match () {
                _ if all => ("Carpeta vacía", "Aquí no hay nada todavía. Si aparece algo, sale solo.".to_string()),
                _ if !self.filter.is_empty() => ("Nada con ese nombre", format!("Ningún nombre lleva «{}». Esc quita el filtro.", self.filter)),
                _ => ("Solo hay ocultos", "Enciende «Ocultos» para verlos.".into()),
            };
            crate::viewer_head::empty(ui, look, if all { folder } else { art::LENS }, title, &text);
            if focused {
                self.keys(ui, 1, 1);
            }
            return None;
        }
        let (cols, pitch) = if self.prefs.grid {
            let n = ((ui.available_width() - S2) / CELL_W).floor().max(1.0) as usize;
            (n, CELL_H)
        } else {
            (1, row_h(look))
        };
        (self.cols, self.pitch) = (cols, pitch);
        let page = ((ui.available_height() / pitch) as usize).max(1);
        let mut open = if focused { self.keys(ui, cols, page) } else { None };
        // La carpeta ha cambiado con una tecla: lo nuevo se pinta en el frame siguiente.
        if self.listing.is_none() || self.file().is_some() {
            ui.ctx().request_repaint();
            return None;
        }
        let rows = self.view.len().div_ceil(cols);
        let room = ui.available_height();
        let content = rows as f32 * pitch + S1;
        if std::mem::take(&mut self.reveal)
            && let Some(i) = self.sel
        {
            let (top, now) = ((i / cols) as f32 * pitch, self.scroll_to.unwrap_or(self.spot().top));
            if top < now || top + pitch > now + room {
                // Llegar a algo lejano lo deja en el centro; con las flechas, en el borde.
                let near = (top - now).abs() < room + pitch;
                self.scroll_to = Some(if !near { top - room / 2.0 } else if top < now { top } else { top + pitch - room + S1 });
            }
        }
        if self.demo_scroll {
            self.scroll_to = Some(if self.spot().top + room >= content - 1.0 { 0.0 } else { self.spot().top + pitch });
            ui.ctx().request_repaint();
        }
        let mut area = ScrollArea::vertical().id_salt("visor-carpeta").auto_shrink(false);
        if let Some(y) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(y.clamp(0.0, (content - room).max(0.0)));
        }
        let mut action = None;
        let out = area.show_viewport(ui, |ui, view| {
            ui.set_height(content);
            let first = ((view.min.y / pitch).floor().max(0.0) as usize).min(rows);
            let last = ((view.max.y / pitch).ceil().max(0.0) as usize).min(rows);
            self.first = first * cols;
            let area = ui.max_rect();
            self.width = area.width();
            let mut seen = vec![];
            for i in first * cols..(last * cols).min(self.view.len()) {
                let rect = if self.prefs.grid {
                    let w = (area.width() / cols as f32).floor();
                    Rect::from_min_size(pos2(area.left() + (i % cols) as f32 * w, area.top() + (i / cols) as f32 * pitch), vec2(w, pitch))
                } else {
                    Rect::from_min_size(pos2(area.left(), area.top() + i as f32 * pitch), vec2(area.width(), pitch))
                };
                let r = ui.interact(rect, ui.scope_id().with(("entrada", i)), Sense::click());
                if r.clicked() || r.secondary_clicked() {
                    self.select(i);
                    self.reveal = false;
                }
                if r.double_clicked() {
                    open = Some(i);
                }
                if self.prefs.grid {
                    self.cell(ui, p, i, rect, &r, focused, &mut seen);
                } else {
                    self.row(ui, p, i, rect, &r, focused);
                }
                action = self.menu(p, i, &r, &mut open).or(action.take());
            }
            seen
        });
        self.spots[self.at].top = out.state.clamped_offset().y;
        if self.prefs.grid {
            let wake = self.wake.clone();
            self.thumbs.get_or_insert_with(|| Thumbs::new(wake)).frame(ui.ctx(), out.inner);
        } else {
            self.thumbs = None;
        }
        if let Some(i) = open {
            self.enter(i);
            ui.ctx().request_repaint();
        }
        action
    }

    /// El menú del clic derecho sobre la entrada `i`.
    fn menu(&mut self, p: Paint, i: usize, r: &egui::Response, open: &mut Option<usize>) -> Option<ViewerAction> {
        let e = self.entry(i)?;
        let (path, dir) = (e.path(self.dir()), e.dir);
        let ctx = r.ctx.clone();
        egui::Popup::context_menu(r)
            .frame(kit::menu_frame(p.look))
            .show(|ui| {
                kit::dress_menu(ui, p.look, p.chrome, p.theme);
                let mut out = None;
                if ui.button(if dir { "Entrar" } else { "Ver" }).clicked() {
                    *open = Some(i);
                    ui.close();
                }
                for (what, label) in [(Do::Attach, "Adjuntar al chat"), (Do::Copy, "Copiar la ruta"), (Do::Editor, "Abrir en el editor"), (Do::Reveal, "Abrir en el gestor de ficheros")] {
                    if !(dir && what == Do::Editor) && ui.button(label).clicked() {
                        out = self.act(&ctx, what, path.clone(), dir, None);
                        ui.close();
                    }
                }
                out
            })?
            .inner
    }

    /// Las teclas de la lista: flechas, Enter, Retroceso, Esc, `Alt` con las flechas y escribir. Devuelve la entrada que se abre.
    fn keys(&mut self, ui: &egui::Ui, cols: usize, page: usize) -> Option<usize> {
        let events = ui.input(|i| i.events.clone());
        let mut open = None;
        for e in events {
            match e {
                egui::Event::Text(t) => {
                    let t: String = t.chars().filter(|c| !c.is_control()).collect();
                    // Un espacio suelto no filtra nada.
                    if !(self.filter.is_empty() && t.trim().is_empty()) {
                        self.set_filter(format!("{}{t}", self.filter));
                    }
                }
                egui::Event::Copy => {
                    if let Some(e) = self.sel.and_then(|i| self.entry(i)) {
                        let (path, dir) = (e.path(self.dir()), e.dir);
                        self.act(ui.ctx(), Do::Copy, path, dir, None);
                    }
                }
                egui::Event::Key { key, pressed: true, modifiers, .. } if modifiers.alt => match key {
                    Key::ArrowLeft => self.back(),
                    Key::ArrowRight => self.forward(),
                    Key::ArrowUp => self.up(),
                    _ => {}
                },
                egui::Event::Key { key, pressed: true, modifiers, .. } if !modifiers.command => {
                    let last = self.view.len().saturating_sub(1);
                    let now = self.sel;
                    let to = match key {
                        Key::ArrowDown => now.map_or(0, |i| i + cols),
                        Key::ArrowUp => now.map_or(0, |i| i.saturating_sub(cols)),
                        Key::ArrowRight if cols > 1 => now.map_or(0, |i| i + 1),
                        Key::ArrowLeft if cols > 1 => now.map_or(0, |i| i.saturating_sub(1)),
                        Key::PageDown => now.unwrap_or(0) + cols * page,
                        Key::PageUp => now.unwrap_or(0).saturating_sub(cols * page),
                        Key::Home => 0,
                        Key::End => last,
                        Key::Enter => {
                            open = now.or((!self.view.is_empty()).then_some(0));
                            continue;
                        }
                        // En la lista, a la derecha se entra en una carpeta y a la izquierda se sale.
                        Key::ArrowRight => {
                            open = now.filter(|&i| self.entry(i).is_some_and(|e| e.dir));
                            continue;
                        }
                        Key::ArrowLeft => {
                            self.up();
                            continue;
                        }
                        Key::Backspace => {
                            let mut text = self.filter.clone();
                            if text.pop().is_none() { self.up() } else { self.set_filter(text) }
                            continue;
                        }
                        Key::Escape => {
                            self.set_filter(String::new());
                            continue;
                        }
                        _ => continue,
                    };
                    self.select(to.min(last));
                }
                _ => {}
            }
        }
        open
    }

    /// Hay algo escrito en el filtro: `Esc` lo quita en vez de soltar el foco.
    pub fn filtering(&self) -> bool {
        !self.filter.is_empty()
    }

    /// El fondo de una entrada y el color de su texto: elegida, bajo el ratón o normal.
    fn back_of(&self, ui: &egui::Ui, p: Paint, rect: Rect, on: bool, over: bool, focused: bool) -> egui::Color32 {
        let (look, c) = (p.look, p.chrome);
        let painter = ui.painter();
        if on {
            match look.skin {
                Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
                    let mut c = Canvas::default();
                    let (fill, border) = if focused { (pix::PIN_BG, pix::USER_BORDER) } else { (pix::TOOL_BG, pix::INPUT_BORDER) };
                    art::boxed(&mut c, rect.shrink(1.0), fill, border, Level::Low);
                    c.paint(painter);
                    return egui::Color32::WHITE;
                }
                // Vídeo inverso, como su pestaña activa.
                Skin::Retro if focused => {
                    painter.rect_filled(rect, 0.0, rgb(c.band_bg));
                    return rgb(c.band_fg);
                }
                _ => {
                    painter.rect_filled(rect, look.radius, rgb(c.focus_bg));
                    if focused {
                        painter.rect_filled(Rect::from_min_size(rect.min, vec2(2.0, rect.height())), 0.0, rgb(look.accent));
                    }
                    return rgb(c.focus_fg);
                }
            }
        }
        if over {
            painter.rect_filled(rect, look.radius, rgb(c.focus_bg).gamma_multiply(if look.skin.is_pixel() { 0.7 } else { crate::skins::HOVER_DIM }));
        }
        rgb(look.fg)
    }

    /// Una fila de la lista.
    fn row(&self, ui: &egui::Ui, p: Paint, i: usize, rect: Rect, r: &egui::Response, focused: bool) {
        let Some(e) = self.entry(i) else { return };
        let look = p.look;
        let on = self.sel == Some(i);
        let fg = self.back_of(ui, p, rect, on, r.hovered(), focused);
        let dim = Self::is_dim(&self.marks, e);
        let inverse = on && focused && look.skin == Skin::Retro;
        let weak = if inverse { fg } else if on { rgb(mix(look.weak, look.fg, 0.4)) } else { rgb(look.weak) };
        let name = if dim && !on { rgb(look.weak) } else { fg };
        let painter = ui.painter();
        let cols = Columns::new(rect.width());
        let mid = rect.center().y;
        let side = if look.skin.is_pixel() { 24.0 } else { 16.0 };
        let (kind, tint) = icons::kind_of(&e.key, e.dir, e.exec);
        let mut color = if inverse { fg } else { icons::color(tint, look, p.theme) };
        if dim {
            color = art::blend(color, rgb(look.bg), 0.5);
        }
        let at = Rect::from_center_size(pos2(rect.left() + S2 + side / 2.0, mid), Vec2::splat(side));
        icons::paint(painter, at, Icon { kind, color, ext: e.ext() }, look);
        if e.link {
            link_mark(painter, at.right_bottom(), fg, rgb(look.bg));
        }
        let text = at.right() + S2;
        let g = kit::one_line(painter, &e.name, kit::row_font(), name, rect.left() + cols.name - text - S2);
        painter.galley(pos2(text, mid - g.size().y / 2.0), g, name);
        let small = egui::FontId::monospace(SMALL);
        let mut x = rect.left() + cols.name;
        if cols.kind > 0.0 {
            let what = if e.dir { "carpeta" } else { e.ext() };
            let g = kit::one_line(painter, what, small.clone(), weak, cols.kind - S2);
            painter.galley(pos2(x, mid - g.size().y / 2.0), g, weak);
            x += cols.kind;
        }
        self.marks_ui(painter, p, e, pos2(x + cols.marks - S2, mid), if inverse { Some(fg) } else { None });
        x += cols.marks + cols.size - ARROW_W;
        if !e.dir {
            painter.text(pos2(x, mid), Align2::RIGHT_CENTER, folder::size_text(e.size), small.clone(), weak);
        }
        if let Some(t) = e.mtime {
            painter.text(pos2(x + cols.date, mid), Align2::RIGHT_CENTER, crate::sidebar::ago(SystemTime::now(), t), small, weak);
        }
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &e.name));
    }

    /// Las marcas de una entrada, de derecha a izquierda desde `right`: la letra de git (`N`, nuevo; `M`, cambiado; `?`, sin
    /// comprobar; `!`, en conflicto; un punto si el cambio está dentro) y el rombo de Claude si la ha cambiado la sesión.
    fn marks_ui(&self, painter: &egui::Painter, p: Paint, e: &Entry, right: egui::Pos2, only: Option<egui::Color32>) {
        let t = p.theme;
        let mut x = right.x;
        if let Some((git, inside)) = self.marks.of(&e.name).filter(|(g, _)| *g != Git::Ignored) {
            let (letter, color) = match git {
                Git::New => ("N", t.ansi[2]),
                Git::Conflict => ("!", t.ansi[1]),
                Git::Unsure => ("?", t.ansi[8]),
                _ => ("M", t.ansi[3]),
            };
            let color = only.unwrap_or(rgb(color));
            if inside {
                painter.rect_filled(Rect::from_center_size(pos2(x - 4.0, right.y).round(), Vec2::splat(6.0)), 0.0, color);
            } else {
                painter.text(pos2(x, right.y), Align2::RIGHT_CENTER, letter, kit::row_font(), color);
            }
            x -= 14.0;
        }
        if self.touched.contains(&e.name) {
            let mut c = Canvas::default();
            art::icon(&mut c, pos2(x - 5.0, right.y).round(), SPARK, only.unwrap_or(rgb(p.look.accent)));
            c.paint(painter);
        }
    }

    /// Una celda de la cuadrícula. Apunta en `seen` la miniatura que quiere.
    #[allow(clippy::too_many_arguments)]
    fn cell(&mut self, ui: &egui::Ui, p: Paint, i: usize, rect: Rect, r: &egui::Response, focused: bool, seen: &mut Vec<crate::thumbs::Key>) {
        let Some(l) = self.listing.clone() else { return };
        let Some(e) = self.view.get(i).and_then(|&k| l.entries.get(k as usize)) else { return };
        let look = p.look;
        let on = self.sel == Some(i);
        let cell = art::snap(rect.shrink(S1));
        let fg = self.back_of(ui, p, cell, on, r.hovered(), focused);
        let dim = Self::is_dim(&self.marks, e);
        let inverse = on && focused && look.skin == Skin::Retro;
        let painter = ui.painter().with_clip_rect(cell.intersect(ui.clip_rect()));
        let art_box = Rect::from_min_size(cell.min + vec2(S2, S2), vec2(cell.width() - S2 * 2.0, THUMB_H));
        let thumb = is_thumb(e, cfg!(windows)).then(|| {
            let key = (e.path(self.dir()), e.mtime);
            let tex = self.thumbs.as_mut().and_then(|t| t.get(&key));
            seen.push(key);
            tex
        });
        if let Some(tex) = thumb.flatten() {
            let size = tex.resolution_vec2();
            // Una imagen pequeña no se estira más del doble.
            let k = (art_box.width() / size.x).min(art_box.height() / size.y).min(if size.max_elem() <= 48.0 { 2.0 } else { 1.0 });
            let at = art::snap(Rect::from_center_size(art_box.center(), size * k));
            crate::picture::checker(ui.ctx(), &painter, at, look);
            painter.image(tex.id(), at, Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), if dim { egui::Color32::from_white_alpha(130) } else { egui::Color32::WHITE });
            painter.rect_stroke(at, 0.0, Stroke::new(LINE, rgb(mix(look.bg, look.fg, 0.25))), StrokeKind::Outside);
        } else {
            let (kind, tint) = icons::kind_of(&e.key, e.dir, e.exec);
            let mut color = if inverse { fg } else { icons::color(tint, look, p.theme) };
            if dim {
                color = art::blend(color, rgb(look.bg), 0.5);
            }
            let side = if look.skin.is_pixel() { 60.0 } else { 52.0 };
            let at = Rect::from_center_size(art_box.center(), Vec2::splat(side));
            icons::paint(&painter, at, Icon { kind, color, ext: e.ext() }, look);
            if e.link {
                link_mark(&painter, at.right_bottom(), fg, rgb(look.bg));
            }
        }
        let name = if dim && !on { rgb(look.weak) } else { fg };
        let g = kit::lines(&painter, &e.name, egui::FontId::monospace(SMALL), name, cell.width() - 2.0, 2);
        // Cada línea, centrada.
        let y = art_box.bottom() + S1;
        painter.galley(pos2(cell.center().x, y).round(), g, name);
        self.marks_ui(&painter, p, e, pos2(cell.right() - S1 - 2.0, cell.top() + S2 + 2.0), inverse.then_some(fg));
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &e.name));
    }
}

/// La entrada es una imagen que se puede leer sin pulsar en ella: tiene miniatura y las flechas pasan por ella.
fn is_thumb(e: &Entry, windows: bool) -> bool {
    !e.dir && crate::picture::is_image(e.ext()) && folder::alone(windows, || !e.link)
}

/// La marca de lo que ha cambiado Claude en la sesión.
const SPARK: art::Sprite = &["..#..", ".###.", "#####", ".###.", "..#.."];
const LINK: art::Sprite = &[".####", "...##", "..#.#", ".#..#", "#...."];

/// La flecha de un enlace, abajo a la derecha de su icono.
fn link_mark(p: &egui::Painter, at: egui::Pos2, color: egui::Color32, bg: egui::Color32) {
    let r = Rect::from_center_size((at - vec2(2.0, 3.0)).round(), Vec2::splat(9.0));
    p.rect_filled(r, 0.0, bg);
    let mut c = Canvas::default();
    c.sprite(r.min + Vec2::splat(2.0), 1.0, LINK, |b| (b == b'#').then_some(color));
    c.paint(p);
}

/// Lo que ocupa la barra de desplazamiento (`viewer_kit::dress`).
const BAR_W: f32 = S1 + S2;
/// Alto de los títulos de las columnas y sitio del triángulo del orden.
const HEAD_H: f32 = 24.0;
const ARROW_W: f32 = 14.0;
/// Medidas de una celda de la cuadrícula y de su miniatura.
const CELL_W: f32 = 118.0;
const CELL_H: f32 = 128.0;
const THUMB_H: f32 = 72.0;

fn row_h(look: &Look) -> f32 {
    if look.skin.is_pixel() { 32.0 } else { 24.0 }
}

/// Lo que se mete el contenido de una caja (`viewer_kit::well`).
fn inset(look: &Look) -> f32 {
    match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => S1 + 2.0,
        Skin::Terminal => 0.0,
        _ => S1,
    }
}

/// Ancho de las columnas de la lista en `width` puntos. En un panel estrecho no hay columna de tipo.
struct Columns {
    name: f32,
    kind: f32,
    marks: f32,
    size: f32,
    date: f32,
}

impl Columns {
    fn new(width: f32) -> Columns {
        let kind = if width >= 560.0 { 72.0 } else { 0.0 };
        let (marks, size, date) = (36.0, 78.0, 78.0);
        // La barra de desplazamiento no tapa las fechas.
        Columns { name: (width - kind - marks - size - date).max(90.0), kind, marks, size, date }
    }
}

/// «1 elemento», «1.234 elementos».
fn count(n: usize, what: &str) -> String {
    format!("{} {what}{}", thousands(n), if n == 1 { "" } else { "s" })
}

pub fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        // Como en español, cuatro cifras no llevan punto.
        if i > 0 && (s.len() - i).is_multiple_of(3) && s.len() > 4 {
            out.push('.');
        }
        out.push(c);
    }
    out
}

/// «hace 3 min», «ayer», «el 12/12».
pub fn ago(t: SystemTime) -> String {
    match crate::sidebar::ago(SystemTime::now(), t) {
        s if s == "ahora" || s == "ayer" => s,
        s if s.contains('/') => format!("el {s}"),
        s => format!("hace {s}"),
    }
}

/// La ruta por partes en una caja. `file`: lo último es un fichero. Las que no caben, y las de encima de la sesión, van en el
/// menú «…». Devuelve la carpeta pulsada.
fn crumbs_ui(ui: &mut egui::Ui, p: Paint, path: &Path, root: &Path, home: &Path, file: bool) -> Option<PathBuf> {
    let look = p.look;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TOOL_H), Sense::hover());
    kit::field(ui.painter(), look, rect, false);
    let (mut above, mut shown) = folder::crumbs(path, root, home);
    let font = kit::row_font();
    let (sep, dots) = (14.0, 22.0);
    let width = |ui: &egui::Ui, t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), egui::Color32::WHITE).size().x;
    let mut widths: Vec<f32> = shown.iter().map(|c| width(ui, &c.label)).collect();
    let room = rect.width() - S2 * 2.0;
    let need = |w: &[f32], above: bool| w.iter().sum::<f32>() + sep * (w.len() - 1) as f32 + if above { dots + sep } else { 0.0 };
    while shown.len() > 1 && need(&widths, !above.is_empty()) > room {
        above.push(shown.remove(0));
        widths.remove(0);
    }
    let mut to = None;
    let mut x = rect.left() + S2;
    let mid = rect.center().y;
    let next = |x: &mut f32| {
        let mut c = Canvas::default();
        art::chevron(&mut c, pos2(*x + sep / 2.0, mid).round(), false, rgb(look.weak).gamma_multiply(0.7));
        c.paint(ui.painter());
        *x += sep;
    };
    if !above.is_empty() {
        let hit = Rect::from_min_size(pos2(x - S1, rect.top()), vec2(dots, rect.height()));
        let r = ui.interact(hit, ui.scope_id().with("ruta-encima"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Las carpetas de encima");
        ui.painter().text(pos2(x, mid), Align2::LEFT_CENTER, "…", font.clone(), rgb(if r.hovered() { look.fg } else { look.weak }));
        egui::Popup::menu(&r).frame(kit::menu_frame(look)).show(|ui| {
            kit::dress_menu(ui, look, p.chrome, p.theme);
            // La más cercana, arriba.
            for c in above.iter().rev() {
                if ui.button(&c.label).clicked() {
                    to = Some(c.path.clone());
                    ui.close();
                }
            }
        });
        x += dots - S1;
        next(&mut x);
    }
    let last = shown.len() - 1;
    for (i, c) in shown.iter().enumerate() {
        let w = widths[i].min(rect.right() - S2 - x);
        let hit = Rect::from_min_size(pos2(x - 2.0, rect.top()), vec2(w + 4.0, rect.height()));
        let clickable = !(file && i == last);
        let r = ui.interact(hit, ui.scope_id().with(("ruta", i)), if clickable { Sense::click() } else { Sense::hover() });
        let color = rgb(if i == last || (clickable && r.hovered()) { look.fg } else { look.weak });
        let g = kit::one_line(ui.painter(), &c.label, font.clone(), color, w + 1.0);
        let at = pos2(x, mid - g.size().y / 2.0);
        if clickable && r.hovered() {
            ui.painter().hline(x..=x + w, at.y + g.size().y, Stroke::new(LINE, color));
        }
        ui.painter().galley(at, g, color);
        let r = r.on_hover_text(folder::shown(&c.path));
        if clickable && r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            to = Some(c.path.clone());
        }
        x += w;
        if i < last {
            next(&mut x);
        }
    }
    to
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers};

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// Un frame de `width` puntos con esos eventos y el foco en el visor. Devuelve hasta dónde llega lo pintado.
    fn frame(ctx: &egui::Context, e: &mut Explorer, skin: Skin, width: f32, events: Vec<Event>) -> f32 {
        let theme = crate::themes::by_name("Catppuccin Latte").unwrap();
        let pal = crate::themes::palette(&theme);
        let (look, chrome) = (crate::skins::look(skin, &theme, &pal), crate::skins::chrome(skin, &theme, &pal));
        let (theme, _) = kit::body(&look, &theme);
        let mut right = 0.0;
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 600.0))), events, ..Default::default() };
        ctx.run_ui(input, |ui| {
            e.poll(e.file().is_none());
            kit::dress(ui, &look, &chrome, &theme, ui.max_rect());
            e.ui(ui, Paint { look: &look, chrome: &chrome, theme: &theme }, true, Path::new(""));
            right = ui.min_rect().right();
        }).textures_delta.clear();
        right
    }

    fn ready(ctx: &egui::Context, e: &mut Explorer) {
        let start = Instant::now();
        while e.listing.is_none() {
            assert!(start.elapsed() < Duration::from_secs(10));
            frame(ctx, e, Skin::Pixel, 500.0, vec![]);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn folder_with(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arusty-explorador-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        dir
    }

    fn chosen(e: &Explorer) -> Option<&str> {
        e.sel.and_then(|i| e.entry(i)).map(|x| x.name.as_str())
    }

    #[test]
    fn solo_con_el_teclado() {
        let dir = folder_with("teclas", &["sub/dentro.txt", "Canción.txt", "otro.rs", ".oculto"]);
        let ctx = egui::Context::default();
        let mut e = Explorer::new(dir.clone(), Arc::new(|| {}));
        ready(&ctx, &mut e);
        let go = |e: &mut Explorer, ev: Vec<Event>| {
            frame(&ctx, e, Skin::Pixel, 500.0, ev);
        };
        let plain = |k: Key| vec![key(k, Modifiers::NONE)];
        go(&mut e, plain(Key::ArrowDown));
        assert_eq!(chosen(&e), Some("sub"));
        go(&mut e, plain(Key::Enter));
        assert_eq!(e.dir(), dir.join("sub"));
        ready(&ctx, &mut e);
        go(&mut e, plain(Key::Backspace));
        assert_eq!(e.dir(), dir, "Retroceso sin filtro sube");
        ready(&ctx, &mut e);
        assert_eq!(chosen(&e), Some("sub"), "y deja elegida la carpeta de la que se viene");
        go(&mut e, vec![Event::Text("canc".into())]);
        assert_eq!((e.view.len(), chosen(&e)), (1, Some("Canción.txt")), "sin tilde también");
        go(&mut e, plain(Key::Backspace));
        assert_eq!(e.filter, "can");
        assert!(e.filtering());
        go(&mut e, plain(Key::Escape));
        assert_eq!((e.view.len(), e.filtering()), (4, false));
        go(&mut e, vec![Event::Text("otro".into())]);
        go(&mut e, plain(Key::Enter));
        assert_eq!(e.file().unwrap().0, dir.join("otro.rs"));
        e.back();
        assert!(e.file().is_none() && e.listing.is_some(), "al volver del fichero no se vuelve a leer la carpeta");
        go(&mut e, vec![key(Key::ArrowLeft, Modifiers::ALT)]);
        assert_eq!(e.dir(), dir.join("sub"), "Alt+← sigue hacia atrás");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Entran ficheros por encima de lo que se ve: la primera fila sigue siendo la misma.
    #[test]
    fn una_carpeta_que_cambia_no_mueve_la_vista() {
        let names: Vec<String> = (0..200).map(|i| format!("m{i:03}")).collect();
        let dir = folder_with("vista", &names.iter().map(String::as_str).collect::<Vec<_>>());
        let ctx = egui::Context::default();
        let mut e = Explorer::new(dir.clone(), Arc::new(|| {}));
        ready(&ctx, &mut e);
        e.scroll_to = Some(e.pitch.max(32.0) * 100.0);
        for _ in 0..2 {
            frame(&ctx, &mut e, Skin::Pixel, 500.0, vec![]);
        }
        let top = e.entry(e.first).unwrap().name.clone();
        assert_ne!(top, "m000");
        for i in 0..7 {
            std::fs::write(dir.join(format!("a{i}")), "").unwrap();
        }
        let start = Instant::now();
        while e.view.len() == 200 {
            assert!(start.elapsed() < Duration::from_secs(20));
            frame(&ctx, &mut e, Skin::Pixel, 500.0, vec![]);
            std::thread::sleep(Duration::from_millis(5));
        }
        frame(&ctx, &mut e, Skin::Pixel, 500.0, vec![]);
        assert_eq!(e.entry(e.first).unwrap().name, top);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cabe_en_un_panel_estrecho_en_todas_las_skins() {
        let dir = folder_with("ancho", &["un nombre larguísimo que no cabe de ninguna manera en una sola fila del visor.txt", "b.png", "c/d"]);
        let ctx = egui::Context::default();
        let mut e = Explorer::new(dir.clone(), Arc::new(|| {}));
        ready(&ctx, &mut e);
        for skin in crate::skins::ALL {
            for grid in [false, true] {
                e.prefs.grid = grid;
                for w in [240.0, 420.0, 900.0] {
                    e.select(1);
                    let right = frame(&ctx, &mut e, skin, w, vec![]);
                    assert!(right <= w + 0.5, "{skin:?} cuadrícula={grid} a {w}: {right}");
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn el_ajuste_se_guarda_y_se_lee() {
        let p = Prefs { grid: true, hidden: false, sort: Sort { by: By::Date, rev: true } };
        assert_eq!(p.to_setting(), "cuadricula sin-ocultos fecha al-reves");
        for p in [p, Prefs::default()] {
            assert_eq!(Prefs::from_setting(&p.to_setting()), p);
        }
        assert_eq!(Prefs::from_setting("basura"), Prefs::default());
    }

    #[test]
    fn las_flechas_pasan_de_imagen_y_dan_la_vuelta() {
        let dir = folder_with("fotos", &["a2.png", "a10.png", "nota.txt", "b.jpg"]);
        let ctx = egui::Context::default();
        let mut e = Explorer::new(dir.clone(), Arc::new(|| {}));
        ready(&ctx, &mut e);
        assert_eq!(e.image_beside(&dir.join("a2.png"), 1), Some(dir.join("a10.png")));
        assert_eq!(e.image_beside(&dir.join("a2.png"), -1), Some(dir.join("b.jpg")));
        assert_eq!(e.image_place(&dir.join("b.jpg")), Some((3, 3)));
        assert_eq!(e.image_beside(&dir.join("nota.txt"), 1), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn en_windows_un_enlace_no_tiene_miniatura() {
        let mut link = Entry::test("a.png", false);
        link.link = true;
        assert!(!is_thumb(&link, true) && is_thumb(&link, false) && is_thumb(&Entry::test("a.png", false), true));
    }

    #[test]
    fn cifras_con_punto_de_miles() {
        assert_eq!([7, 1234, 12345, 1234567].map(thousands), ["7", "1234", "12.345", "1.234.567"]);
    }
}
