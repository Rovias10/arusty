//! Motor del Lienzo: el navegador instalado (Chrome, Chromium o Edge) sin ventana, hablado por sus dos tuberías con CDP (Chrome
//! DevTools Protocol: un JSON por mensaje, acabado en `\0`). Un solo proceso para todas las páginas, con un perfil propio en los
//! datos de Arusty. De egui solo usa sus tipos (`Rect`, `Vec2`, `ColorImage`).
//!
//! Dos hilos fijos: `arusty-lienzo` (`Engine`) es el dueño del navegador y de lo que falta por contestar, y
//! `arusty-lienzo-imagen` decodifica. La interfaz solo toca `Page`: manda órdenes sin esperar y lee `State`.
//! El navegador arranca con la primera página a la vista y se cierra a los `IDLE` sin ninguna.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Sin ninguna página a la vista durante este tiempo, el navegador se cierra.
const IDLE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 * 60 });
/// Quieta este tiempo, la página se pide otra vez sin pérdida.
const STILL: Duration = Duration::from_millis(160);
/// Calidad de las imágenes en movimiento.
const QUALITY: u32 = 85;
/// Con una animación sin fin y nadie tocando la página desde hace `REST`, las imágenes se piden cada `PACE`: a 60 por segundo,
/// mirar un cargando costaría el doble de CPU.
const REST: Duration = Duration::from_millis(1500);
const PACE: Duration = Duration::from_millis(33);
/// Una página que no contesta en este tiempo a lo que hace el usuario está bloqueada (un bucle sin fin, por ejemplo).
const PATIENCE: Duration = Duration::from_secs(5);
/// Lo que tarda como mucho en dar señales un navegador recién lanzado, y en cerrarse uno al que se le ha dicho que se cierre.
const START: Duration = Duration::from_secs(40);
const CLOSE: Duration = Duration::from_secs(4);
/// Caracteres de una dirección que se guardan: una con todo su estado detrás de `#` pasa de 2.000, y cortada es otra.
const URL_MAX: usize = 32_000;
/// Errores de consola que se guardan, y caracteres de cada uno.
const ERRORS_MAX: usize = 50;
const ERROR_CHARS: usize = 600;
/// Lado, en píxeles, de los cuadros con los que se busca qué cambió entre dos imágenes (el de un bloque JPEG).
const TILE: usize = 16;

/// Depuración: `ARUSTY_DEBUG_LIENZO=1` escribe en stderr lo que se dicen Arusty y el navegador.
static DEBUG: LazyLock<Option<std::ffi::OsString>> = LazyLock::new(|| std::env::var_os("ARUSTY_DEBUG_LIENZO"));

/// Navega desde la propia página, si sigue siendo del origen que se espera.
const LEAVE: &str = "(url, origin) => { if (location.origin === origin) location.href = url; }";

/// Compartir la pantalla abriría un diálogo que nadie ve y que deja la página sin ratón: se contesta que no.
const NO_SCREEN: &str = "if (self.MediaDevices) MediaDevices.prototype.getDisplayMedia = async function getDisplayMedia() { throw new DOMException('Permission denied', 'NotAllowedError'); };";

/// El error de lo que se preguntó a un documento que ya no está.
const MOVED: &str = "la página ha cambiado";

const PAGE_JS: &str = include_str!("lienzo_page.js");
/// `lienzo_inspect.js` es una expresión: un objeto con `inspect`, `describe`, `locate`, `zone`, `source` y `original`.
pub const INSPECT_JS: &str = include_str!("lienzo_inspect.js");

/// Lo que recibe quien pide algo: el `result` de CDP o el error en texto. Se llama en el hilo del motor: no puede tardar.
pub type Reply = Box<dyn FnOnce(Result<Value, String>) + Send>;

/// Cómo se ve la página: tamaño en puntos CSS, píxeles de pantalla por punto y si es un móvil.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub w: u32,
    pub h: u32,
    pub density: f32,
    pub mobile: bool,
}

impl View {
    /// Tamaño de la imagen sin pérdida, en píxeles.
    pub fn pixels(&self) -> (u32, u32) {
        let px = |n: u32| ((n as f32 * self.density).round() as u32).max(1);
        (px(self.w), px(self.h))
    }
}

/// Qué JavaScript: el de la página, que ve sus variables, o el mundo aislado de Arusty (`lienzo_page.js`), que la página no ve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum World {
    Main,
    Arusty,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Phase {
    /// Sin navegador todavía, o cerrado por no usarse: arranca al enseñar la página.
    #[default]
    Asleep,
    Starting,
    Ready,
    /// No hay ningún navegador instalado.
    Missing,
    /// El navegador no arrancó, se cerró o la página se bloqueó. `Page::show(true)` lo intenta otra vez.
    Down(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConsoleError {
    pub text: String,
    /// Dónde: `app.js:12`, o vacío.
    pub place: String,
    pub count: u32,
}

/// `alert`, `confirm` o `prompt`: la página espera hasta `Page::answer_dialog`.
#[derive(Clone, Debug, PartialEq)]
pub struct Dialog {
    pub kind: String,
    /// Quién lo abre (`site`): puede ser un iframe de otro sitio y no la página.
    pub site: String,
    pub message: String,
    /// El texto propuesto de un `prompt`.
    pub text: String,
}

/// Un `<select>` abierto: dónde está, sus opciones `(texto, grupo, desactivada)` y la elegida.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub rect: egui::Rect,
    pub items: Vec<(String, String, bool)>,
    pub index: i64,
}

/// Un trozo de imagen nuevo. Con `whole`, es la imagen entera, y `size`, su tamaño: la textura puede cambiar de tamaño.
pub struct Patch {
    pub at: [usize; 2],
    pub image: egui::ColorImage,
    pub size: [usize; 2],
    pub whole: bool,
    /// Número del frame que hay que confirmar a Chrome cuando se pinte; una sin pérdida no lleva.
    ack: Option<i64>,
}

/// Lo que se sabe de una página. Lo escribe el motor y lo lee la interfaz en cada frame.
#[derive(Default)]
pub struct State {
    pub phase: Phase,
    pub url: String,
    pub title: String,
    pub loading: bool,
    /// Entradas del historial a las que van «atrás» y «adelante».
    pub back: Option<i64>,
    pub forward: Option<i64>,
    /// La dirección no se pudo abrir: el error de Chrome (`net::ERR_CONNECTION_REFUSED`).
    pub error: Option<String>,
    pub console: Vec<ConsoleError>,
    pub dialog: Option<Dialog>,
    pub menu: Option<Menu>,
    /// Algo que la página quiso hacer y no se deja (una descarga), y cuándo.
    pub notice: Option<(String, Instant)>,
    /// El `cursor` de CSS bajo el ratón.
    pub cursor: String,
    /// Desplazamiento de la página en la última imagen, en puntos CSS.
    pub scroll: egui::Vec2,
    /// Sube con cada imagen que cambia algo.
    pub version: u64,
    /// El documento de ahora; vacío mientras se cambia de uno a otro. Lo que se pregunta en varios pasos lo lleva siempre: la
    /// página puede haber navegado entre dos.
    pub document: String,
    /// No contesta desde hace `PATIENCE`. `Page::renew` la abre otra vez.
    pub stuck: bool,
    /// La última imagen es la sin pérdida.
    pub sharp: bool,
    /// Píxeles por punto con los que Chrome dibuja (`View::density`).
    density: f32,
    patches: Vec<Patch>,
}

struct Shared {
    state: Mutex<State>,
    /// La imagen que espera a decodificarse. Solo la última: una nueva sustituye a la anterior.
    raw: Mutex<Option<Raw>>,
    /// La última imagen JPEG decodificada, para saber qué trozo cambia con la siguiente, y el tamaño de la que se ve si es la
    /// sin pérdida. Solo lo usa el hilo que decodifica.
    base: Mutex<Option<(image::RgbImage, Option<[usize; 2]>)>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state());
        (self.wake)();
    }
}

struct Raw {
    data: String,
    still: bool,
    ack: Option<i64>,
    seq: u64,
    /// Igual a la penúltima: algo que va y viene, como el cursor de un campo de texto.
    again: bool,
    scroll: egui::Vec2,
}

/// Una página del navegador. Al soltar su última copia, se cierra.
#[derive(Clone)]
pub struct Page(Arc<Open>);

struct Open {
    id: u64,
    shared: Arc<Shared>,
}

/// Lo que el motor sabe de una página, con el navegador abierto o cerrado.
struct Live {
    shared: Arc<Shared>,
    url: String,
    view: View,
    isolated: bool,
    shown: bool,
    target: String,
    /// Sesión de CDP; vacía hasta que la página está lista.
    session: String,
    /// Ya tiene los guiones de Arusty: puede navegar.
    ready: bool,
    window: Option<i64>,
    context: Option<String>,
    /// Los dos mundos del documento de ahora, por su `uniqueId`: uno de un documento anterior ya no vale para nada.
    main: Option<String>,
    arusty: Option<String>,
    /// La última imagen de Chrome: hacer una captura repite la misma, y no hay que volver a pintarla.
    last: String,
    before: String,
    seq: u64,
    still_at: Option<Instant>,
    /// Capturas pedidas; la primera está en marcha.
    shots: std::collections::VecDeque<(Value, Then)>,
    /// Cambió de tamaño con una captura en marcha: se aplica al acabar.
    resized: bool,
    /// La última vez que el usuario la tocó.
    touched: Instant,
    /// Imágenes pintadas que faltan por confirmar, y cuándo se confirmó la última (`PACE`).
    acks: std::collections::VecDeque<i64>,
    acked: Instant,
    /// Se le ha preguntado algo para saber si contesta, y desde cuándo se espera.
    ping: Option<Instant>,
    origin: String,
    /// La ventana que ha pedido la página, hasta que Chrome la crea.
    popup: Option<Popup>,
}

struct Popup {
    url: String,
    /// El documento que la pidió y su origen.
    document: String,
    origin: String,
}

enum Msg {
    Open(u64, Box<Live>),
    Close(u64),
    Show(u64, bool),
    Look(u64, View),
    Go(u64, String),
    Reload(u64),
    Renew(u64),
    /// Arusty se cierra.
    Quit(Sender<()>),
    Ack(u64, i64),
    /// La imagen `seq` cambió algo más que un cursor de texto: cuando la página se quede quieta, una sin pérdida.
    Changed(u64, u64),
    Call(u64, String, Value, Reply),
    /// Con un documento (`State::document`), la respuesta solo vale si es de él.
    Shot(u64, String, Value, Reply),
    Js(u64, World, String, String, Vec<Value>, Reply),
    /// Una línea del navegador, y el número del proceso que la escribió.
    Line(u64, Value),
    Eof(u64),
}

static ENGINE: LazyLock<Mutex<Sender<Msg>>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    let (images, todo) = channel::<(u64, Arc<Shared>)>();
    let back = tx.clone();
    std::thread::Builder::new().name("arusty-lienzo-imagen".into()).spawn(move || decoder(&todo, &back)).expect("hilo del Lienzo");
    let mine = tx.clone();
    // Este hilo dura lo que Arusty: en Linux, el navegador recibe una señal cuando muere quien lo lanzó.
    std::thread::Builder::new()
        .name("arusty-lienzo".into())
        .spawn(move || Engine { tx: mine, images, proc: None, closing: None, starts: 0, pages: HashMap::new(), next: 0, pending: HashMap::new(), closed: HashSet::new(), idle_since: None }.run(&rx))
        .expect("hilo del Lienzo");
    Mutex::new(tx)
});

fn tell(m: Msg) {
    let _ = ENGINE.lock().unwrap_or_else(|e| e.into_inner()).send(m);
}

impl Page {
    /// Abre `url` (de `address`). No arranca nada hasta `show(true)`. `isolated`: sin compartir cookies ni almacenamiento con
    /// las demás. `wake` avisa de que hay algo nuevo en `state`.
    pub fn open(url: &str, view: View, isolated: bool, wake: impl Fn() + Send + Sync + 'static) -> Page {
        static IDS: AtomicU64 = AtomicU64::new(1);
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        let state = State { url: url.into(), loading: true, density: view.density, ..Default::default() };
        let shared = Arc::new(Shared { state: Mutex::new(state), raw: Mutex::default(), base: Mutex::default(), wake: Box::new(wake) });
        let live = Live {
            shared: shared.clone(),
            url: url.into(),
            view,
            isolated,
            shown: false,
            target: String::new(),
            session: String::new(),
            ready: false,
            window: None,
            context: None,
            main: None,
            arusty: None,
            last: String::new(),
            before: String::new(),
            seq: 0,
            still_at: None,
            shots: Default::default(),
            resized: false,
            touched: Instant::now(),
            acks: Default::default(),
            acked: Instant::now(),
            ping: None,
            origin: String::new(),
            popup: None,
        };
        tell(Msg::Open(id, Box::new(live)));
        Page(Arc::new(Open { id, shared }))
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.shared.state()
    }

    /// Los trozos de imagen que faltan por pintar, en orden. Cogerlos deja que Chrome mande más: si nadie pinta, se para.
    pub fn take_patches(&self) -> Vec<Patch> {
        let patches = std::mem::take(&mut self.state().patches);
        for n in patches.iter().filter_map(|p| p.ack) {
            tell(Msg::Ack(self.0.id, n));
        }
        patches
    }

    /// A la vista o no. Oculta, el navegador no la dibuja ni ejecuta sus animaciones.
    pub fn show(&self, on: bool) {
        tell(Msg::Show(self.0.id, on));
    }

    pub fn look(&self, view: View) {
        self.state().density = view.density;
        tell(Msg::Look(self.0.id, view));
    }

    pub fn go(&self, url: &str) {
        self.state().loading = true;
        tell(Msg::Go(self.0.id, url.into()));
    }

    pub fn reload(&self) {
        self.state().loading = true;
        tell(Msg::Reload(self.0.id));
    }

    /// Cierra su pestaña, aunque no conteste, y la abre otra vez en la misma dirección.
    pub fn renew(&self) {
        self.state().loading = true;
        tell(Msg::Renew(self.0.id));
    }

    /// Va a una entrada del historial (`State::back`, `State::forward`).
    pub fn travel(&self, entry: i64) {
        self.state().loading = true;
        self.send("Page.navigateToHistoryEntry", json!({ "entryId": entry }));
    }

    pub fn answer_dialog(&self, accept: bool, text: &str) {
        self.state().dialog = None;
        self.send("Page.handleJavaScriptDialog", json!({ "accept": accept, "promptText": text }));
    }

    /// Elige la opción `i` del `<select>` abierto; `None` lo cierra sin cambiar nada.
    pub fn choose(&self, i: Option<usize>) {
        self.state().menu = None;
        self.js(World::Arusty, "", "i => arustyChoose(i)", vec![i.map_or(-1, |i| i as i64).into()], Box::new(|_| {}));
    }

    /// Una orden de CDP a esta página, sin esperar respuesta.
    pub fn send(&self, method: &str, params: Value) {
        self.call(method, params, Box::new(|_| {}));
    }

    pub fn call(&self, method: &str, params: Value, reply: Reply) {
        tell(Msg::Call(self.0.id, method.into(), params, reply));
    }

    /// Llama a `function` (una función de JavaScript) con `args`. `reply` recibe lo que devuelve, ya como JSON. Con `document`
    /// (`State::document`), falla si la página ya es otra al preguntar o al contestar; vacío, vale cualquiera.
    pub fn js(&self, world: World, document: &str, function: &str, args: Vec<Value>, reply: Reply) {
        tell(Msg::Js(self.0.id, world, document.into(), function.into(), args, reply));
    }

    /// Como `js`, esperando la respuesta 5 s como mucho. Nunca en el hilo de la interfaz ni en el del motor.
    pub fn js_wait(&self, world: World, document: &str, function: &str, args: Vec<Value>) -> Result<Value, String> {
        let (tx, rx) = channel();
        self.js(world, document, function, args, Box::new(move |r| drop(tx.send(r))));
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| Err("la página no contesta".into()))
    }

    /// Captura en PNG la zona `clip` de `document` (puntos CSS desde su principio), a `density` píxeles por punto.
    pub fn shot(&self, document: &str, clip: egui::Rect, density: f32, reply: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static) {
        let own = self.state().density;
        let clip = json!({ "x": clip.left(), "y": clip.top(), "width": clip.width(), "height": clip.height(), "scale": density / own });
        let reply = move |r: Result<Value, String>| reply(r.and_then(|v| bytes(v["data"].as_str().unwrap_or_default())));
        tell(Msg::Shot(self.0.id, document.into(), json!({ "format": "png", "clip": clip }), Box::new(reply)));
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        tell(Msg::Close(self.id));
    }
}

/// Cierra el navegador al acabar Arusty y espera a que guarde lo suyo (una cookie recién puesta), como mucho un segundo y medio.
/// Sin esto muere igual con Arusty, pero de golpe.
pub fn quit() {
    if STARTED.load(Ordering::Relaxed) {
        let (tx, rx) = channel();
        tell(Msg::Quit(tx));
        let _ = rx.recv_timeout(Duration::from_millis(1500));
    }
}

/// Se ha lanzado algún navegador.
static STARTED: AtomicBool = AtomicBool::new(false);

/// Lo que se hace con la respuesta a una orden.
type Then = Box<dyn FnOnce(&mut Engine, Result<Value, String>) + Send>;

struct Proc {
    n: u64,
    child: std::process::Child,
    out: std::io::PipeWriter,
    /// Windows: mata al navegador y a sus hijos si muere Arusty.
    _job: Option<crate::plataforma::Job>,
    /// El perfil es de este proceso mientras tenga su cerrojo.
    _lock: std::fs::File,
    /// Hasta cuándo se espera a que diga algo; `None`, ya lo ha dicho.
    quiet: Option<Instant>,
}

struct Engine {
    tx: Sender<Msg>,
    images: Sender<(u64, Arc<Shared>)>,
    proc: Option<Proc>,
    /// El hilo que espera a que acabe de cerrarse el anterior: hasta entonces, su perfil no se puede usar.
    closing: Option<std::thread::JoinHandle<()>>,
    /// Navegadores lanzados: las líneas de uno anterior no cuentan.
    starts: u64,
    pages: HashMap<u64, Live>,
    next: u64,
    /// Lo que falta por contestar, con su sesión.
    pending: HashMap<u64, (String, Then)>,
    /// Pestañas que ha cerrado Arusty en este navegador.
    closed: HashSet<String>,
    /// Desde cuándo no hay ninguna página a la vista.
    idle_since: Option<Instant>,
}

impl Engine {
    fn run(mut self, rx: &Receiver<Msg>) {
        loop {
            // Sin nada pendiente, el hilo duerme hasta que llegue algo.
            let next = self.pages.values().flat_map(|p| [p.still_at, p.next_ack(), p.ping.map(|t| t + PATIENCE)]).flatten();
            let next = next.chain(self.idle_since.filter(|_| self.proc.is_some()).map(|t| t + IDLE)).chain(self.proc.as_ref().and_then(|p| p.quiet)).min();
            let msg = match next {
                Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match msg {
                Ok(m) => self.on(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            let due: Vec<u64> = self.pages.iter().filter(|(_, p)| p.still_at.is_some_and(|t| t <= now)).map(|(id, _)| *id).collect();
            for id in due {
                self.still(id);
            }
            self.on_time(now);
            if self.idle_since.is_some_and(|t| now.duration_since(t) >= IDLE) && self.proc.is_some() {
                self.stop();
            }
        }
    }

    /// Lo que toca por la hora que es: confirmar imágenes, y ver si una página o el navegador han dejado de contestar.
    fn on_time(&mut self, now: Instant) {
        let mut acks = vec![];
        for (id, p) in &mut self.pages {
            if p.next_ack().is_some_and(|t| t <= now) {
                p.acked = now;
                acks.extend(p.acks.pop_front().map(|n| (*id, n)));
            }
            if p.ping.is_some_and(|t| now.duration_since(t) >= PATIENCE) {
                // Con un diálogo suyo abierto, espera al usuario.
                let waits = p.shared.state().dialog.is_some();
                p.ping = waits.then_some(now);
                if !waits {
                    p.shared.update(|s| s.stuck = true);
                }
            }
        }
        for (id, n) in acks {
            self.ack(id, n);
        }
        if self.proc.as_ref().and_then(|p| p.quiet).is_some_and(|t| t <= now) {
            self.gone("El navegador no contesta.");
        }
    }

    fn ack(&mut self, id: u64, n: i64) {
        self.page_send(id, "Page.screencastFrameAck", json!({ "sessionId": n }));
    }

    /// El usuario ha hecho algo en la página: las imágenes, sin esperas, y se mira si contesta.
    fn touch(&mut self, id: u64) {
        let Some(p) = self.pages.get_mut(&id).filter(|p| p.shown && !p.session.is_empty()) else { return };
        p.touched = Instant::now();
        for n in std::mem::take(&mut p.acks) {
            self.ack(id, n);
        }
        let Some(p) = self.pages.get_mut(&id).filter(|p| p.ping.is_none() && !p.shared.state().stuck) else { return };
        p.ping = Some(Instant::now());
        self.page_call(id, "Runtime.evaluate", json!({ "expression": "0" }), move |e, _| {
            if let Some(p) = e.pages.get_mut(&id) {
                p.ping = None;
                if std::mem::take(&mut p.shared.state().stuck) {
                    (p.shared.wake)();
                }
            }
        });
    }

    fn on(&mut self, m: Msg) {
        match m {
            Msg::Open(id, live) => {
                self.pages.insert(id, *live);
            }
            Msg::Close(id) => {
                if let Some(p) = self.pages.remove(&id).filter(|p| !p.target.is_empty()) {
                    self.send("", "Target.closeTarget", json!({ "targetId": p.target }), None);
                    self.closed.insert(p.target);
                    if let Some(c) = p.context {
                        self.send("", "Target.disposeBrowserContext", json!({ "browserContextId": c }), None);
                    }
                }
                self.count_idle();
            }
            Msg::Show(id, on) => self.show(id, on),
            Msg::Look(id, view) => {
                let Some(p) = self.pages.get_mut(&id).filter(|p| p.view != view) else { return };
                p.view = view;
                // Chrome cambia la vista para recortar: tocarla a la vez sale en la captura.
                p.resized = !p.shots.is_empty();
                if !p.session.is_empty() && !p.resized {
                    self.look(id);
                }
            }
            Msg::Go(id, url) => {
                let Some(p) = self.pages.get_mut(&id) else { return };
                p.url = url;
                p.shared.update(|s| (s.dialog, s.menu, s.error) = (None, None, None));
                if p.ready {
                    self.go(id);
                    self.touch(id);
                } else if p.target.is_empty() && p.shown && self.proc.is_some() {
                    self.create(id);
                }
            }
            Msg::Reload(id) => {
                if self.pages.get(&id).is_some_and(|p| p.target.is_empty()) {
                    return self.on(Msg::Renew(id));
                }
                self.page_send(id, "Page.reload", json!({}));
                self.touch(id);
            }
            Msg::Renew(id) => {
                self.drop_tab(id);
                if let Some(p) = self.pages.get(&id) {
                    p.shared.update(|s| s.phase = Phase::Starting);
                }
                match &mut self.proc {
                    // Si es el navegador entero el que no contesta, se sabrá.
                    Some(p) => p.quiet = Some(Instant::now() + PATIENCE * 2),
                    None => return self.show(id, true),
                }
                self.create(id);
            }
            Msg::Quit(done) => {
                self.stop();
                if let Some(t) = self.closing.take() {
                    let _ = t.join();
                }
                let _ = done.send(());
            }
            Msg::Ack(id, n) => match self.pages.get_mut(&id) {
                Some(p) if p.shown && p.touched.elapsed() > REST => p.acks.push_back(n),
                _ => self.ack(id, n),
            },
            Msg::Changed(id, seq) => {
                if let Some(p) = self.pages.get_mut(&id).filter(|p| p.seq == seq && p.shown) {
                    p.still_at = Some(Instant::now() + STILL);
                }
            }
            Msg::Call(id, method, params, reply) => {
                self.page_call(id, &method, params, move |_, r| reply(r));
                if method.starts_with("Input.") {
                    self.touch(id);
                }
            }
            Msg::Shot(id, document, params, reply) => {
                let then: Then = Box::new(move |e, r| reply(if e.still_in(id, &document) { r } else { Err(MOVED.into()) }));
                self.capture(id, params, then);
            }
            Msg::Js(id, world, document, function, args, reply) => {
                let ctx = self.pages.get(&id).and_then(|p| if world == World::Main { p.main.clone() } else { p.arusty.clone() });
                let Some(ctx) = ctx.filter(|_| self.still_in(id, &document)) else {
                    return reply(Err(MOVED.into()));
                };
                let args: Vec<Value> = args.into_iter().map(|v| json!({ "value": v })).collect();
                let params = json!({ "functionDeclaration": function, "uniqueContextId": ctx, "arguments": args, "returnByValue": true, "awaitPromise": true, "silent": true });
                self.page_call(id, "Runtime.callFunctionOn", params, move |e, r| {
                    if !e.still_in(id, &document) {
                        return reply(Err(MOVED.into()));
                    }
                    reply(r.and_then(|v| match v["exceptionDetails"].as_object() {
                        Some(e) => Err(thrown(&json!(e))),
                        None => Ok(v["result"]["value"].clone()),
                    }));
                });
            }
            Msg::Line(n, v) if self.proc.as_ref().is_some_and(|p| p.n == n) => {
                if let Some(p) = &mut self.proc {
                    p.quiet = None;
                }
                self.line(v);
            }
            Msg::Eof(n) if self.proc.as_ref().is_some_and(|p| p.n == n) => self.gone("Se ha cerrado solo."),
            Msg::Line(..) | Msg::Eof(_) => {}
        }
    }

    /// Escribe una orden. `session` vacía: al navegador y no a una página.
    fn send(&mut self, session: &str, method: &str, params: Value, then: Option<Then>) {
        let Some(proc) = self.proc.as_mut() else {
            if let Some(t) = then {
                t(self, Err("el navegador está cerrado".into()));
            }
            return;
        };
        self.next += 1;
        let mut m = json!({ "id": self.next, "method": method, "params": params });
        if !session.is_empty() {
            m["sessionId"] = session.into();
        }
        if let Some(t) = then {
            self.pending.insert(self.next, (session.into(), t));
        }
        if DEBUG.is_some() {
            eprintln!("lienzo {} > {}", &session[..session.len().min(4)], m.to_string().chars().take(300).collect::<String>());
        }
        let mut line = m.to_string().into_bytes();
        line.push(0);
        // Si falla, el lector verá el final de la tubería: ahí se trata.
        let _ = proc.out.write_all(&line);
    }

    fn page_send(&mut self, id: u64, method: &str, params: Value) {
        if let Some(s) = self.pages.get(&id).map(|p| p.session.clone()).filter(|s| !s.is_empty()) {
            self.send(&s, method, params, None);
        }
    }

    fn page_call(&mut self, id: u64, method: &str, params: Value, then: impl FnOnce(&mut Engine, Result<Value, String>) + Send + 'static) {
        match self.pages.get(&id).map(|p| p.session.clone()).filter(|s| !s.is_empty()) {
            Some(s) => self.send(&s, method, params, Some(Box::new(then))),
            None => then(self, Err("la página aún no está lista".into())),
        }
    }

    /// La página `id` sigue en `document` (vacío: en cualquiera).
    fn still_in(&self, id: u64, document: &str) -> bool {
        document.is_empty() || self.pages.get(&id).is_some_and(|p| p.arusty.as_deref() == Some(document))
    }

    fn show(&mut self, id: u64, on: bool) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        let was = std::mem::replace(&mut p.shown, on);
        let (ready, window) = (!p.session.is_empty(), p.window);
        if on && !ready {
            // También tras un fallo: es lo que hace «Volver a abrir».
            if self.proc.is_none() {
                self.start();
            }
            let started = self.proc.is_some();
            if let Some(p) = self.pages.get_mut(&id).filter(|p| started && p.target.is_empty()) {
                p.shared.update(|s| s.phase = Phase::Starting);
                self.create(id);
            }
        } else if on != was && ready {
            if let Some(w) = window {
                let state = if on { "normal" } else { "minimized" };
                self.send("", "Browser.setWindowBounds", json!({ "windowId": w, "bounds": { "windowState": state } }), None);
            }
            // Con el foco fingido, una página oculta seguiría creyéndose a la vista.
            self.page_send(id, "Emulation.setFocusEmulationEnabled", json!({ "enabled": on }));
            self.cast(id);
        }
        self.count_idle();
    }

    fn count_idle(&mut self) {
        let seen = self.pages.values().any(|p| p.shown);
        self.idle_since = if seen { None } else { self.idle_since.or(Some(Instant::now())) };
    }

    /// Lanza el navegador. Si no puede, lo dice en las páginas a la vista.
    fn start(&mut self) {
        let fail = |e: &Engine, phase: Phase| {
            for p in e.pages.values().filter(|p| p.shown) {
                p.shared.update(|s| s.phase = phase.clone());
            }
        };
        let Some(program) = browser() else { return fail(self, Phase::Missing) };
        if let Some(t) = self.closing.take() {
            let _ = t.join();
        }
        self.starts += 1;
        STARTED.store(true, Ordering::Relaxed);
        match launch(&program, self.starts, &self.tx) {
            Ok(p) => {
                self.proc = Some(p);
                self.send("", "Target.setDiscoverTargets", json!({ "discover": true }), None);
                self.send("", "Browser.setDownloadBehavior", json!({ "behavior": "deny" }), None);
            }
            Err(e) => fail(self, Phase::Down(format!("No se pudo abrir {}: {e}", program.display()))),
        }
    }

    /// Cierra el navegador por no usarse. Las páginas se quedan con su dirección y vuelven a abrirse al enseñarlas.
    fn stop(&mut self) {
        self.send("", "Browser.close", json!({}), None);
        self.forget(&Phase::Asleep);
    }

    /// El navegador ya no está.
    fn gone(&mut self, why: &str) {
        self.forget(&Phase::Down(why.into()));
    }

    fn forget(&mut self, phase: &Phase) {
        self.closed.clear();
        if let Some(mut p) = self.proc.take() {
            drop(p.out);
            // Sale solo al cerrarse su tubería; si en `CLOSE` sigue ahí, se corta.
            self.closing = std::thread::Builder::new().name("arusty-lienzo-cierre".into()).spawn(move || {
                // El perfil y, en Windows, el Job Object se sueltan cuando ya no está.
                let _keep = (p._lock, p._job);
                let end = Instant::now() + CLOSE;
                while Instant::now() < end && matches!(p.child.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = p.child.kill();
                let _ = p.child.wait();
            }).ok();
        }
        for p in self.pages.values_mut() {
            p.reset();
            p.shared.update(|s| s.phase = phase.clone());
        }
        for (_, (_, then)) in std::mem::take(&mut self.pending) {
            then(self, Err("el navegador se ha cerrado".into()));
        }
    }

    /// Cierra la pestaña de `id`, que se ha caído o no contesta. Lo que esperaba respuesta falla: Chrome no la da siempre.
    fn drop_tab(&mut self, id: u64) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        let (target, session) = (std::mem::take(&mut p.target), p.session.clone());
        p.reset();
        if !target.is_empty() {
            self.send("", "Target.closeTarget", json!({ "targetId": target }), None);
            self.closed.insert(target);
        }
        if session.is_empty() {
            return;
        }
        let lost: Vec<u64> = self.pending.iter().filter(|(_, (s, _))| *s == session).map(|(n, _)| *n).collect();
        for n in lost {
            if let Some((_, then)) = self.pending.remove(&n) {
                then(self, Err(MOVED.into()));
            }
        }
    }

    /// Crea la pestaña de `id`, cada una en su ventana: así todas pueden dibujarse a la vez.
    fn create(&mut self, id: u64) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        // Hasta saber cuál es, para no pedirla dos veces.
        p.target = "…".into();
        if p.isolated {
            self.send("", "Target.createBrowserContext", json!({ "disposeOnDetach": true }), Some(Box::new(move |e, r| {
                let context = r.ok().and_then(|v| v["browserContextId"].as_str().map(String::from));
                // Sin contexto propio no se abre: compartiría las cookies de las demás.
                let Some(c) = context else { return e.page_failed(id) };
                e.send("", "Browser.setDownloadBehavior", json!({ "behavior": "deny", "browserContextId": c }), None);
                if let Some(p) = e.pages.get_mut(&id) {
                    p.context = Some(c);
                }
                e.create_target(id);
            })));
        } else {
            self.create_target(id);
        }
    }

    fn create_target(&mut self, id: u64) {
        let Some(p) = self.pages.get(&id) else { return };
        let mut params = json!({ "url": "about:blank", "newWindow": true });
        if let Some(c) = &p.context {
            params["browserContextId"] = c.as_str().into();
        }
        self.send("", "Target.createTarget", params, Some(Box::new(move |e, r| {
            let Some(target) = r.ok().and_then(|v| v["targetId"].as_str().map(String::from)) else { return e.page_failed(id) };
            let Some(p) = e.pages.get_mut(&id) else {
                // Se soltó mientras se abría.
                return e.send("", "Target.closeTarget", json!({ "targetId": target }), None);
            };
            p.target.clone_from(&target);
            e.send("", "Target.attachToTarget", json!({ "targetId": target, "flatten": true }), Some(Box::new(move |e, r| match r {
                Ok(v) => e.attached(id, v["sessionId"].as_str().unwrap_or_default()),
                Err(_) => e.page_failed(id),
            })));
        })));
    }

    fn page_failed(&mut self, id: u64) {
        if let Some(p) = self.pages.get_mut(&id).filter(|_| self.proc.is_some()) {
            p.target.clear();
            p.shared.update(|s| s.phase = Phase::Down("El navegador no ha podido abrir la página.".into()));
        }
    }

    fn attached(&mut self, id: u64, session: &str) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        p.session = session.into();
        let target = p.target.clone();
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Runtime.addBinding", json!({ "name": "arusty", "executionContextName": "arusty" })),
            ("Runtime.enable", json!({})),
            ("Log.enable", json!({})),
            ("Inspector.enable", json!({})),
            // Un inicio de sesión con huella o llave abriría un diálogo que nadie ve. Sin nada con que contestar, la web dice que no.
            ("WebAuthn.enable", json!({ "enableUI": false })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": NO_SCREEN })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": PAGE_JS, "worldName": "arusty" })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": format!("globalThis.arustyLook = {INSPECT_JS}"), "worldName": "arusty" })),
            // Un `<input type=file>` abriría un diálogo que nadie ve.
            ("Page.setInterceptFileChooserDialog", json!({ "enabled": true })),
            // Sin esto, solo la última página abierta cree tener el foco.
            ("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })),
        ] {
            self.page_send(id, method, params);
        }
        self.send("", "Browser.getWindowForTarget", json!({ "targetId": target }), Some(Box::new(move |e, r| {
            let window = r.ok().and_then(|v| v["windowId"].as_i64());
            let Some(p) = e.pages.get_mut(&id) else { return };
            p.window = window;
            // Se ocultó mientras se abría.
            if let Some(w) = window.filter(|_| !p.shown) {
                e.send("", "Browser.setWindowBounds", json!({ "windowId": w, "bounds": { "windowState": "minimized" } }), None);
                e.page_send(id, "Emulation.setFocusEmulationEnabled", json!({ "enabled": false }));
            }
        })));
        self.look(id);
        // Navegar cambia de proceso la página: lo que aún no hubiera contestado (los guiones de Arusty) se perdería.
        self.send(session, "Runtime.evaluate", json!({ "expression": "0" }), Some(Box::new(move |e, _| {
            let Some(p) = e.pages.get_mut(&id) else { return };
            p.ready = true;
            p.shared.update(|s| s.phase = Phase::Ready);
            e.go(id);
        })));
    }

    fn look(&mut self, id: u64) {
        let Some(v) = self.pages.get(&id).map(|p| p.view) else { return };
        let params = json!({ "width": v.w, "height": v.h, "deviceScaleFactor": v.density, "mobile": v.mobile, "screenWidth": v.w, "screenHeight": v.h });
        self.page_send(id, "Emulation.setDeviceMetricsOverride", params);
        self.page_send(id, "Emulation.setTouchEmulationEnabled", json!({ "enabled": false }));
        self.cast(id);
    }

    /// Empieza a recibir imágenes si la página está a la vista; si no, deja de recibirlas.
    fn cast(&mut self, id: u64) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        p.last.clear();
        p.still_at = None;
        let (shown, (w, h)) = (p.shown, p.view.pixels());
        if !shown {
            *p.shared.base.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.page_send(id, "Page.stopScreencast", json!({}));
        if shown {
            self.page_send(id, "Page.startScreencast", json!({ "format": "jpeg", "quality": QUALITY, "maxWidth": w, "maxHeight": h, "everyNthFrame": 1 }));
        }
    }

    fn go(&mut self, id: u64) {
        let Some(p) = self.pages.get(&id) else { return };
        let (url, session) = (p.url.clone(), p.session.clone());
        let asked = url.clone();
        self.send(&session, "Page.navigate", json!({ "url": url }), Some(Box::new(move |e, r| {
            let error = match &r {
                Ok(v) => v["errorText"].as_str().unwrap_or_default().to_string(),
                Err(why) => why.clone(),
            };
            // `ERR_ABORTED`: era una descarga, u otra navegación ocupó su sitio.
            if let Some(p) = e.pages.get(&id).filter(|p| !error.is_empty() && error != "net::ERR_ABORTED" && p.url == asked) {
                p.shared.update(|s| (s.error, s.loading) = (Some(error), false));
            }
        })));
    }

    /// Pide la imagen sin pérdida de una página que se ha quedado quieta.
    fn still(&mut self, id: u64) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        p.still_at = None;
        let seq = p.seq;
        if p.session.is_empty() || !p.shown {
            return;
        }
        self.capture(id, json!({ "format": "png", "optimizeForSpeed": true }), Box::new(move |e, r| {
            let Ok(mut v) = r else { return };
            let Some(p) = e.pages.get(&id).filter(|p| p.seq == seq && p.shown) else { return };
            let scroll = p.shared.state().scroll;
            e.decode(id, Raw { data: take(&mut v["data"]), still: true, ack: None, seq, again: false, scroll });
        }));
    }

    /// Una captura detrás de otra: Chrome cambia el tamaño de la vista para recortar, y dos a la vez salen mezcladas.
    fn capture(&mut self, id: u64, params: Value, then: Then) {
        let Some(p) = self.pages.get_mut(&id) else { return then(self, Err("la página se ha cerrado".into())) };
        p.shots.push_back((params, then));
        if p.shots.len() == 1 {
            self.next_shot(id);
        }
    }

    fn next_shot(&mut self, id: u64) {
        let Some(params) = self.pages.get(&id).and_then(|p| Some(p.shots.front()?.0.clone())) else { return };
        self.page_call(id, "Page.captureScreenshot", params, move |e, r| {
            let Some((_, then)) = e.pages.get_mut(&id).and_then(|p| p.shots.pop_front()) else { return };
            then(e, r);
            if e.pages.get_mut(&id).is_some_and(|p| p.shots.is_empty() && std::mem::take(&mut p.resized)) {
                e.look(id);
            }
            e.next_shot(id);
        });
    }

    fn decode(&mut self, id: u64, raw: Raw) {
        let Some(shared) = self.pages.get(&id).map(|p| p.shared.clone()) else { return };
        let old = shared.raw.lock().unwrap_or_else(|e| e.into_inner()).replace(raw);
        // La que esperaba no se va a pintar nunca.
        if let Some(n) = old.and_then(|o| o.ack) {
            self.ack(id, n);
        }
        let _ = self.images.send((id, shared));
    }

    fn line(&mut self, mut v: Value) {
        if let Some(id) = v["id"].as_u64() {
            if let Some((_, then)) = self.pending.remove(&id) {
                if DEBUG.is_some() {
                    eprintln!("lienzo < {}", v.to_string().chars().take(300).collect::<String>());
                }
                let r = match v["error"]["message"].as_str() {
                    Some(e) => Err(e.to_string()),
                    None => Ok(v["result"].take()),
                };
                then(self, r);
            }
            return;
        }
        let (method, session) = (take(&mut v["method"]), take(&mut v["sessionId"]));
        if DEBUG.is_some() {
            eprintln!("lienzo {} < {method} {}", &session[..session.len().min(4)], v["params"].to_string().chars().take(300).collect::<String>());
        }
        let mut params = v["params"].take();
        if session.is_empty() {
            return self.browser_event(&method, &params);
        }
        if let Some(id) = self.pages.iter().find(|(_, p)| p.session == session).map(|(id, _)| *id) {
            self.page_event(id, &method, &mut params);
        }
    }

    /// Una pestaña que abre la página (`target=_blank`, `window.open`) se cierra, y su dirección se ve aquí. Navega la propia
    /// página, no `Page.navigate`: para el navegador, eso sería el usuario escribiendo la dirección, y una web de fuera podría
    /// pedir algo a un servidor local con las cookies `SameSite=Strict` del usuario.
    fn browser_event(&mut self, method: &str, v: &Value) {
        let (info, opener) = (&v["targetInfo"], v["targetInfo"]["openerId"].as_str().unwrap_or_default());
        if info["type"] == "page" && opener.is_empty() && !self.pages.values().any(|p| p.target == "…" || info["targetId"] == p.target.as_str()) {
            // Con el botón central o con Ctrl, Chrome abre una pestaña que no dice de quién es: correría sin que nadie la viera.
            self.send("", "Target.closeTarget", json!({ "targetId": info["targetId"] }), None);
            // De una que ha cerrado Arusty aún llegan avisos, y de esta, varios.
            if self.closed.insert(info["targetId"].as_str().unwrap_or_default().into()) {
                for p in self.pages.values().filter(|p| p.shown) {
                    p.shared.update(|s| s.notice = Some(("La página quería abrir otra pestaña. El Lienzo solo tiene una.".into(), Instant::now())));
                }
            }
            return;
        }
        if method != "Target.targetCreated" || opener.is_empty() {
            return;
        }
        let Some(id) = self.pages.iter().find(|(_, p)| p.target == opener).map(|(id, _)| *id) else { return };
        self.send("", "Target.closeTarget", json!({ "targetId": info["targetId"] }), None);
        let Some(p) = self.pages.get_mut(&id) else { return };
        // Si la página ha navegado desde que la pidió, ya no está aquí.
        let Some(asked) = p.popup.take() else { return };
        let url = allowed(&asked.url).filter(|u| !u.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")));
        let said = if url.is_some() { "La página quería abrir otra pestaña: se ve aquí." } else { "La página quería abrir otra ventana. El Lienzo solo tiene una." };
        p.shared.update(|s| s.notice = Some((said.into(), Instant::now())));
        if let Some(url) = url {
            // Atada al documento que la pidió: si entre medias la página ya es otra (el servidor del usuario), no navega.
            self.on(Msg::Js(id, World::Arusty, asked.document, LEAVE.into(), vec![url.into(), asked.origin.into()], Box::new(|_| {})));
        }
    }

    fn page_event(&mut self, id: u64, method: &str, v: &mut Value) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        let shared = p.shared.clone();
        match method {
            "Page.screencastFrame" => {
                let (n, meta, data) = (v["sessionId"].as_i64().unwrap_or_default(), v["metadata"].take(), take(&mut v["data"]));
                let num = |k: &str| meta[k].as_f64().unwrap_or_default() as f32;
                // Una de otro tamaño es de antes de cambiarlo, o de una captura de un recorte.
                let ours = (num("deviceWidth") - p.view.w as f32).abs() < 1.5 && (num("deviceHeight") - p.view.h as f32).abs() < 1.5;
                if !p.shown || !ours || data == p.last {
                    return self.ack(id, n);
                }
                let again = data == p.before;
                p.before = std::mem::replace(&mut p.last, data.clone());
                p.seq += 1;
                p.still_at = None;
                let raw = Raw { data, still: false, ack: Some(n), seq: p.seq, again, scroll: egui::vec2(num("scrollOffsetX"), num("scrollOffsetY")) };
                self.decode(id, raw);
            }
            "Page.frameStartedLoading" if v["frameId"] == p.target.as_str() => shared.update(|s| s.loading = true),
            "Page.frameStoppedLoading" if v["frameId"] == p.target.as_str() => {
                shared.update(|s| s.loading = false);
                self.read_history(id);
            }
            "Page.frameNavigated" if v["frame"]["parentId"].is_null() => {
                let failed = v["frame"]["unreachableUrl"].as_str().map(String::from);
                let url = failed.clone().unwrap_or_else(|| text(&v["frame"]["url"], URL_MAX) + v["frame"]["urlFragment"].as_str().unwrap_or_default());
                if url != "about:blank" {
                    p.url.clone_from(&url);
                }
                p.popup = None;
                shared.update(|s| {
                    if url != "about:blank" {
                        s.url = url;
                    }
                    s.title.clear();
                    s.console.clear();
                    s.cursor.clear();
                    s.menu = None;
                    s.error = failed.map(|_| s.error.take().unwrap_or_else(|| "net::ERR_FAILED".into()));
                });
                self.read_history(id);
                // Un bucle sin fin al cargar, antes de la primera imagen, no deja ni mover el ratón: se pregunta aquí.
                self.touch(id);
            }
            "Page.navigatedWithinDocument" if v["frameId"] == p.target.as_str() => {
                let url = text(&v["url"], URL_MAX);
                p.url.clone_from(&url);
                shared.update(|s| s.url = url);
                self.read_history(id);
            }
            "Page.windowOpen" => {
                p.popup = p.arusty.clone().map(|document| Popup { url: text(&v["url"], URL_MAX), document, origin: p.origin.clone() });
            }
            "Page.downloadWillBegin" => {
                let name = text(&v["suggestedFilename"], 80);
                shared.update(|s| s.notice = Some((format!("Descarga bloqueada: {name}. El Lienzo no guarda ficheros."), Instant::now())));
            }
            "Page.fileChooserOpened" => shared.update(|s| s.notice = Some(("El Lienzo no deja elegir ficheros de tu equipo.".into(), Instant::now()))),
            "Page.javascriptDialogOpening" => {
                // «¿Salir de la página?»: quien navega es el usuario, y ya lo ha pedido.
                if v["type"] == "beforeunload" {
                    return self.page_send(id, "Page.handleJavaScriptDialog", json!({ "accept": true }));
                }
                let d = Dialog { kind: text(&v["type"], 20), site: site(v["url"].as_str().unwrap_or_default()), message: text(&v["message"], 2000), text: text(&v["defaultPrompt"], 500) };
                shared.update(|s| s.dialog = Some(d));
            }
            "Page.javascriptDialogClosed" => shared.update(|s| s.dialog = None),
            "Inspector.targetCrashed" => {
                self.drop_tab(id);
                shared.update(|s| (s.error, s.loading) = (Some("bloqueada".into()), false));
            }
            "Runtime.executionContextCreated" => {
                let c = &v["context"];
                let unique = c["uniqueId"].as_str().map(String::from);
                if c["auxData"]["frameId"] != p.target.as_str() {
                } else if c["auxData"]["isDefault"] == true {
                    p.main = unique;
                    p.origin = text(&c["origin"], 300);
                } else if c["name"] == "arusty" {
                    p.arusty.clone_from(&unique);
                    shared.update(|s| s.document = unique.unwrap_or_default());
                }
            }
            "Runtime.executionContextDestroyed" => {
                let gone = v["executionContextUniqueId"].as_str();
                p.main.take_if(|c| Some(c.as_str()) == gone);
                if p.arusty.take_if(|c| Some(c.as_str()) == gone).is_some() {
                    p.popup = None;
                    shared.update(|s| s.document.clear());
                }
            }
            "Runtime.executionContextsCleared" => {
                (p.main, p.arusty, p.popup) = (None, None, None);
                shared.update(|s| s.document.clear());
            }
            "Runtime.bindingCalled" if v["name"] == "arusty" => {
                // Solo existe en el mundo aislado; aun así, lo que trae sale de la página: es texto, y se acota.
                let Ok(said) = serde_json::from_str::<Value>(v["payload"].as_str().unwrap_or_default()) else { return };
                if let Some(c) = said["cursor"].as_str() {
                    shared.update(|s| s.cursor = c.chars().take(40).collect());
                } else if said["title"].is_string() {
                    shared.update(|s| s.title = text(&said["title"], 200));
                } else if let Some(scheme) = said["outside"].as_str() {
                    let scheme: String = scheme.chars().filter(|c| c.is_ascii_alphanumeric() || "+-.".contains(*c)).take(30).collect();
                    shared.update(|s| s.notice = Some((format!("La página quería abrir otro programa ({scheme}). El Lienzo no abre programas."), Instant::now())));
                } else if let Some(m) = menu(&said["select"]) {
                    shared.update(|s| s.menu = Some(m));
                }
            }
            _ => {
                if let Some((text, place)) = console_error(method, v) {
                    shared.update(|s| note_error(&mut s.console, text, place));
                }
            }
        }
    }

    fn read_history(&mut self, id: u64) {
        self.page_call(id, "Page.getNavigationHistory", json!({}), move |e, r| {
            let Ok(v) = r else { return };
            let (back, forward) = history(&v);
            if let Some(p) = e.pages.get(&id) {
                p.shared.update(|s| (s.back, s.forward) = (back, forward));
            }
        });
    }
}

impl Live {
    /// Cuándo toca confirmar la siguiente imagen de las que esperan.
    fn next_ack(&self) -> Option<Instant> {
        (!self.acks.is_empty()).then(|| self.acked + PACE)
    }

    /// Su pestaña ya no está. La dirección, el tamaño y las capturas en cola se quedan: a estas las suelta quien las esperaba.
    fn reset(&mut self) {
        (self.target, self.session, self.last) = Default::default();
        (self.ready, self.resized, self.ping) = (false, false, None);
        (self.window, self.context, self.main, self.arusty, self.popup, self.still_at) = (None, None, None, None, None, None);
        self.acks.clear();
        self.shared.update(|s| {
            (s.loading, s.dialog, s.menu, s.stuck) = (true, None, None, false);
            (s.back, s.forward) = (None, None);
            s.document.clear();
        });
    }
}

/// El texto de `v`, sin copiarlo; vacío si no lo es.
fn take(v: &mut Value) -> String {
    match v.take() {
        Value::String(s) => s,
        _ => String::new(),
    }
}

/// Como mucho `max` caracteres del texto de `v`: viene de la página.
fn text(v: &Value, max: usize) -> String {
    v.as_str().unwrap_or_default().chars().take(max).collect()
}

fn bytes(b64: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| e.to_string())
}

/// Las entradas de antes y de después de la actual. La página en blanco con la que se abre la pestaña no cuenta.
fn history(v: &Value) -> (Option<i64>, Option<i64>) {
    let now = v["currentIndex"].as_u64().unwrap_or(0) as usize;
    let at = |i: Option<usize>| v["entries"].get(i?).filter(|e| e["url"] != "about:blank")?["id"].as_i64();
    (at(now.checked_sub(1)), at(now.checked_add(1)))
}

fn menu(v: &Value) -> Option<Menu> {
    let n = |k: &str| v["rect"][k].as_f64().map(|n| n as f32);
    let rect = egui::Rect::from_min_size(egui::pos2(n("x")?, n("y")?), egui::vec2(n("w")?, n("h")?));
    let items = v["items"].as_array()?.iter().map(|i| (text(&i["t"], 200), text(&i["g"], 200), i["off"] == true)).collect();
    Some(Menu { rect, items, index: v["index"].as_i64().unwrap_or(-1) })
}

/// El error que cuenta `exceptionDetails`.
fn thrown(e: &Value) -> String {
    let described = e["exception"]["description"].as_str().or(e["exception"]["value"].as_str());
    described.or(e["text"].as_str()).unwrap_or("error de JavaScript").chars().take(ERROR_CHARS).collect()
}

/// `(texto, sitio)` de un aviso de consola que es un error; `None` si es otra cosa.
fn console_error(method: &str, v: &Value) -> Option<(String, String)> {
    let place = |url: &Value, line: &Value| {
        let url = url.as_str().unwrap_or_default();
        let name = url.split(['?', '#']).next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
        // CDP cuenta las líneas desde 0.
        line.as_u64().filter(|_| !name.is_empty()).map_or(name.to_string(), |l| format!("{name}:{}", l + 1))
    };
    let (text, place) = match method {
        "Runtime.exceptionThrown" => {
            let e = &v["exceptionDetails"];
            (thrown(e), place(&e["url"], &e["lineNumber"]))
        }
        "Runtime.consoleAPICalled" if v["type"] == "error" || v["type"] == "assert" => {
            let part = |a: &Value| match &a["value"] {
                Value::Null => a["description"].as_str().or(a["unserializableValue"].as_str()).unwrap_or_default().to_string(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let text: Vec<String> = v["args"].as_array()?.iter().map(part).collect();
            let frame = &v["stackTrace"]["callFrames"][0];
            (text.join(" "), place(&frame["url"], &frame["lineNumber"]))
        }
        "Log.entryAdded" if v["entry"]["level"] == "error" => {
            let e = &v["entry"];
            // Casi ninguna web en desarrollo tiene icono, y no es un error suyo.
            if e["url"].as_str().is_some_and(|u| u.ends_with("/favicon.ico")) {
                return None;
            }
            (e["text"].as_str().unwrap_or_default().to_string(), e["url"].as_str().unwrap_or_default().chars().take(200).collect())
        }
        _ => return None,
    };
    let text: String = text.chars().take(ERROR_CHARS).collect();
    (!text.trim().is_empty()).then_some((text, place))
}

/// Añade un error; uno repetido suma en su fila. Lleno, sale el más antiguo.
fn note_error(list: &mut Vec<ConsoleError>, text: String, place: String) {
    if let Some(e) = list.iter_mut().find(|e| e.text == text && e.place == place) {
        e.count += 1;
        return;
    }
    if list.len() >= ERRORS_MAX {
        list.remove(0);
    }
    list.push(ConsoleError { text, place, count: 1 });
}

/// La dirección que se abre al escribir `typed`: `5173` y `:5173` son un puerto de este equipo; `localhost:3000`, `http`; una ruta
/// absoluta, un fichero; lo demás, `https`. `None` si no se puede abrir (`javascript:`, `chrome:`…).
pub fn address(typed: &str) -> Option<String> {
    let t = typed.trim();
    let port = t.strip_prefix(':').unwrap_or(t);
    if !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()) {
        return port.parse::<u16>().ok().filter(|p| *p > 0).map(|p| format!("http://localhost:{p}/"));
    }
    if Path::new(t).is_absolute() && !t.starts_with("//") {
        // Lo que tiene un sentido propio en una dirección, escapado.
        let path = t.replace('\\', "/").replace('%', "%25").replace(' ', "%20").replace('#', "%23").replace('?', "%3F");
        return Some(format!("file://{}{path}", if path.starts_with('/') { "" } else { "/" }));
    }
    if t.contains("://") {
        return allowed(t);
    }
    let host = t.split(['/', '?', '#']).next()?;
    let name = host.rsplit_once(':').map_or(host, |(n, p)| if p.bytes().all(|b| b.is_ascii_digit()) { n } else { "" });
    if name.is_empty() || name.contains(char::is_whitespace) || t.contains(char::is_whitespace) {
        return None;
    }
    Some(if is_local_host(name) || !name.contains('.') { format!("http://{t}") } else { format!("https://{t}") })
}

/// `url` si es de las que abre el Lienzo: `http`, `https` o `file`.
fn allowed(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let ok = ["http", "https", "file"].iter().any(|s| scheme.eq_ignore_ascii_case(s));
    (ok && !rest.is_empty() && !url.contains(char::is_whitespace) && !url.contains(char::is_control)).then(|| url.to_string())
}

fn is_local_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']);
    h.eq_ignore_ascii_case("localhost") || h.to_ascii_lowercase().ends_with(".localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// El sitio de `url`, con su puerto. Lo de delante de la arroba (`usuario@sitio`) no es el sitio.
fn host(url: &str) -> Option<&str> {
    let host = url.split_once("://")?.1.split(['/', '\\', '?', '#']).next()?;
    host.rsplit('@').next()
}

/// Quién habla en `url`, para enseñarlo. Uno muy largo se corta por la izquierda: de quién es el dominio lo dice su final.
fn site(url: &str) -> String {
    const MAX: usize = 40;
    if url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
        return "Un fichero de tu equipo".into();
    }
    let web = url.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("http"));
    let name = crate::lienzo_marks::clean(host(url).filter(|_| web).unwrap_or_default(), URL_MAX);
    match name.chars().count() {
        0 => "Una página sin dirección".into(),
        n if n > MAX => format!("…{}", name.chars().skip(n - MAX).collect::<String>()),
        _ => name,
    }
}

/// La página es de este equipo: un servidor local o un fichero.
pub fn is_local(url: &str) -> bool {
    match url.split_once("://") {
        Some((s, _)) if s.eq_ignore_ascii_case("file") => true,
        Some(_) => {
            let host = host(url).unwrap_or_default();
            let name = if host.starts_with('[') { host.split_inclusive(']').next().unwrap_or_default() } else { host.split(':').next().unwrap_or_default() };
            is_local_host(name)
        }
        None => false,
    }
}

/// Se puede probar con el navegador de verdad: hay uno, y no es el CI, donde arrancarlo depende de la máquina.
#[cfg(all(test, unix))]
pub fn testable() -> bool {
    browser().is_some() && std::env::var_os("GITHUB_ACTIONS").is_none()
}

/// El navegador que se lanza. Pruebas: `ARUSTY_NAVEGADOR=<programa>`; una ruta que no existe es no tener ninguno.
fn browser() -> Option<PathBuf> {
    match std::env::var_os("ARUSTY_NAVEGADOR") {
        Some(p) => Some(PathBuf::from(p)).filter(|p| p.is_file()),
        None => crate::plataforma::find_browser(),
    }
}

/// Una carpeta de perfil libre en los datos de Arusty. Dos Arusty a la vez no pueden compartirla: Chrome le pasaría la página al
/// primero y saldría.
///
/// El cerrojo lo tiene también el navegador (`spawn_browser`): se suelta cuando él sale, no cuando sale Arusty. Si el Arusty que lo
/// puso ya no está, su navegador se está cerrando y se le espera: con otro perfil, el usuario perdería sus sesiones iniciadas.
fn profile_dir(root: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    use std::io::{Read, Seek};
    let end = Instant::now() + CLOSE * 2;
    for n in 1..=9 {
        let dir = root.join(format!("navegador-{n}"));
        crate::plataforma::private_dir(std::fs::DirBuilder::new().recursive(true)).create(&dir)?;
        let mut lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(root.join(format!("navegador-{n}.lock")))?;
        loop {
            if lock.try_lock().is_ok() {
                lock.set_len(0)?;
                lock.rewind()?;
                write!(lock, "{}", std::process::id())?;
                return Ok((dir, lock));
            }
            let mut owner = String::new();
            let _ = lock.rewind().and_then(|()| lock.read_to_string(&mut owner));
            // Sin poder leerlo (Windows no deja), como si siguiera ahí.
            let left = owner.trim().parse::<u32>().is_ok_and(|pid| !crate::plataforma::alive(pid));
            if !left || Instant::now() > end {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Err(std::io::Error::other("hay demasiados Lienzos abiertos"))
}

fn launch(program: &Path, n: u64, tx: &Sender<Msg>) -> std::io::Result<Proc> {
    // Los tests no escriben en los datos del usuario.
    let root = if cfg!(test) { std::env::temp_dir().join("arusty-lienzo-test") } else { crate::data_dir().join("lienzo") };
    let (profile, lock) = profile_dir(&root)?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(["--headless=new", "--remote-debugging-pipe", "--no-first-run", "--no-default-browser-check", "--no-startup-window"]);
    // Nada de lo que un navegador hace por su cuenta: ni sincronizar, ni buscar actualizaciones, ni mandar datos. Tampoco los
    // pagos, que abren un diálogo que nadie ve.
    cmd.args(["--disable-sync", "--disable-background-networking", "--disable-component-update", "--disable-breakpad", "--disable-domain-reliability", "--metrics-recording-only"]);
    cmd.args(["--disable-extensions", "--disable-default-apps", "--disable-component-extensions-with-background-pages", "--disable-features=Translate,MediaRouter,OptimizationHints,WebPayments"]);
    // Sin esto pediría la contraseña de KWallet. Los colores, los del Arusty que los pinta.
    cmd.args(["--password-store=basic", "--force-color-profile=srgb"]);
    crate::plataforma::no_launchers(&mut cmd, &root.join("sin-lanzadores"))?;
    let mut dir = std::ffi::OsString::from("--user-data-dir=");
    dir.push(&profile);
    cmd.arg(dir).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let (child, out, back) = crate::plataforma::spawn_browser(&mut cmd, &lock)?;
    let (job, tx) = (crate::plataforma::job_for(&child), tx.clone());
    std::thread::Builder::new().name("arusty-lienzo-lee".into()).spawn(move || {
        let mut back = BufReader::with_capacity(1 << 16, back);
        let mut line = Vec::new();
        while matches!(back.read_until(0, &mut line), Ok(n) if n > 0) {
            line.pop();
            if let Ok(v) = serde_json::from_slice(&line)
                && tx.send(Msg::Line(n, v)).is_err()
            {
                return;
            }
            line.clear();
            // Una captura enorme no se queda con su memoria.
            line.shrink_to(1 << 20);
        }
        let _ = tx.send(Msg::Eof(n));
    })?;
    Ok(Proc { n, child, out, _job: job, _lock: lock, quiet: Some(Instant::now() + START) })
}

/// El hilo que decodifica. De cada página, solo la última imagen que haya llegado.
fn decoder(todo: &Receiver<(u64, Arc<Shared>)>, engine: &Sender<Msg>) {
    while let Ok((id, shared)) = todo.recv() {
        let Some(raw) = shared.raw.lock().unwrap_or_else(|e| e.into_inner()).take() else { continue };
        let format = if raw.still { image::ImageFormat::Png } else { image::ImageFormat::Jpeg };
        let img = bytes(&raw.data).and_then(|b| image::load_from_memory_with_format(&b, format).map_err(|e| e.to_string()));
        let Ok(img) = img.map(image::DynamicImage::into_rgb8) else {
            raw.ack.into_iter().for_each(|n| drop(engine.send(Msg::Ack(id, n))));
            continue;
        };
        let size = [img.width() as usize, img.height() as usize];
        let mut patches = vec![];
        let mut blink = false;
        {
            let mut base = shared.base.lock().unwrap_or_else(|e| e.into_inner());
            if raw.still {
                patches.push(Patch { at: [0, 0], image: cut(&img, [0, 0, size[0], size[1]]), size, whole: true, ack: None });
                if let Some(b) = base.as_mut() {
                    b.1 = Some(size);
                }
            } else {
                let boxes = changed(base.as_ref().map(|b| &b.0), &img);
                // Un cursor de texto que parpadea no pide otra imagen sin pérdida cada medio segundo.
                blink = raw.again && boxes.iter().all(|b| b[2] <= 2 * TILE && b[3] <= 4 * TILE);
                let area: usize = boxes.iter().map(|b| b[2] * b[3]).sum();
                let seen = base.as_ref().and_then(|b| b.1).filter(|s| *s != size);
                match seen {
                    // Lo que se ve tiene más píxeles que esta imagen (pantalla de alta densidad): un cambio pequeño se amplía y
                    // se pone encima, para no perder la nitidez del resto.
                    Some(seen) if area * 4 < size[0] * size[1] => patches.extend(boxes.iter().map(|b| enlarged(&img, *b, seen))),
                    Some(_) => patches.push(Patch { at: [0, 0], image: cut(&img, [0, 0, size[0], size[1]]), size, whole: true, ack: None }),
                    None => patches.extend(boxes.iter().map(|b| Patch { at: [b[0], b[1]], image: cut(&img, *b), size, whole: b[2] == size[0] && b[3] == size[1], ack: None })),
                }
                let seen = seen.filter(|_| !patches.iter().any(|p| p.whole));
                *base = Some((img, seen));
            }
        }
        match patches.last_mut() {
            Some(p) => p.ack = raw.ack,
            None => raw.ack.into_iter().for_each(|n| drop(engine.send(Msg::Ack(id, n)))),
        }
        if !raw.still && !blink {
            let _ = engine.send(Msg::Changed(id, raw.seq));
        }
        if patches.is_empty() {
            continue;
        }
        shared.update(|s| {
            if patches.iter().any(|p| p.whole) {
                // Tapa todo lo que faltaba por pintar.
                for n in s.patches.drain(..).filter_map(|p| p.ack) {
                    let _ = engine.send(Msg::Ack(id, n));
                }
            }
            s.patches.extend(patches);
            (s.scroll, s.sharp) = (raw.scroll, raw.still);
            s.version += 1;
        });
    }
}

/// Los rectángulos `[x, y, ancho, alto]` que cambian de `old` a `new`, en cuadros de `TILE`. Todo, si no son del mismo tamaño.
fn changed(old: Option<&image::RgbImage>, new: &image::RgbImage) -> Vec<[usize; 4]> {
    let (w, h) = (new.width() as usize, new.height() as usize);
    let Some(old) = old.filter(|o| o.dimensions() == new.dimensions()) else { return vec![[0, 0, w, h]] };
    let (a, b, row) = (old.as_raw(), new.as_raw(), w * 3);
    let mut out: Vec<[usize; 4]> = vec![];
    for y in (0..h).step_by(TILE) {
        let tall = TILE.min(h - y);
        let mut span: Option<(usize, usize)> = None;
        for line in y..y + tall {
            let (p, q) = (&a[line * row..(line + 1) * row], &b[line * row..(line + 1) * row]);
            if p == q {
                continue;
            }
            let differs = |t: &usize| {
                let r = t * TILE * 3..((t + 1) * TILE * 3).min(row);
                p[r.clone()] != q[r]
            };
            let tiles = w.div_ceil(TILE);
            let (Some(first), Some(last)) = ((0..tiles).find(differs), (0..tiles).rev().find(differs)) else { continue };
            span = Some(span.map_or((first, last), |(f, l)| (f.min(first), l.max(last))));
        }
        let Some((f, l)) = span else { continue };
        let (x, wide) = (f * TILE, ((l + 1) * TILE).min(w) - f * TILE);
        match out.last_mut().filter(|o| o[1] + o[3] == y) {
            Some(o) => {
                let right = (o[0] + o[2]).max(x + wide);
                o[0] = o[0].min(x);
                (o[2], o[3]) = (right - o[0], o[3] + tall);
            }
            None => out.push([x, y, wide, tall]),
        }
    }
    out
}

/// El rectángulo `b` de `img` ampliado a su sitio en una imagen de `seen` píxeles.
fn enlarged(img: &image::RgbImage, b: [usize; 4], seen: [usize; 2]) -> Patch {
    let scale = |v: usize, axis: usize| (v * seen[axis]).div_ceil([img.width() as usize, img.height() as usize][axis]).min(seen[axis]);
    let (x, y, right, bottom) = (scale(b[0], 0), scale(b[1], 1), scale(b[0] + b[2], 0), scale(b[1] + b[3], 1));
    let small = image::imageops::crop_imm(img, b[0] as u32, b[1] as u32, b[2] as u32, b[3] as u32).to_image();
    let big = image::imageops::resize(&small, (right - x).max(1) as u32, (bottom - y).max(1) as u32, image::imageops::FilterType::Triangle);
    let size = [big.width() as usize, big.height() as usize];
    Patch { at: [x, y], image: cut(&big, [0, 0, size[0], size[1]]), size: seen, whole: false, ack: None }
}

fn cut(img: &image::RgbImage, [x, y, w, h]: [usize; 4]) -> egui::ColorImage {
    let (raw, row) = (img.as_raw(), img.width() as usize * 3);
    let mut px = Vec::with_capacity(w * h);
    for line in y..y + h {
        px.extend(raw[line * row + x * 3..line * row + (x + w) * 3].as_chunks::<3>().0.iter().map(|c| egui::Color32::from_rgb(c[0], c[1], c[2])));
    }
    egui::ColorImage::new([w, h], px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direcciones() {
        let a = |t: &str| address(t).unwrap_or_default();
        assert_eq!(a("5173"), "http://localhost:5173/");
        assert_eq!(a(" :3000 "), "http://localhost:3000/");
        assert_eq!(a("localhost:3000/tienda?x=1"), "http://localhost:3000/tienda?x=1");
        assert_eq!(a("127.0.0.1:8000"), "http://127.0.0.1:8000");
        assert_eq!(a("ejemplo.com/a"), "https://ejemplo.com/a");
        assert_eq!(a("http://x.dev"), "http://x.dev");
        #[cfg(unix)]
        assert_eq!(a("/tmp/mi web/100%#1.html"), "file:///tmp/mi%20web/100%25%231.html");
        for bad in ["", "0", "javascript:alert(1)", "javascript://x/%0aalert(1)", "chrome://settings", "data:text/html,x", "hola mundo", "https://a b", "view-source:http://x"] {
            assert_eq!(address(bad), None, "{bad}");
        }
    }

    #[test]
    fn que_es_de_este_equipo() {
        for yes in ["http://localhost:5173/", "https://127.0.0.1/x", "http://[::1]:3000/", "http://app.localhost/", "file:///tmp/x.html", "http://0.0.0.0:80"] {
            assert!(is_local(yes), "{yes}");
        }
        for no in ["https://ejemplo.com", "http://localhost.malo.com/", "http://localhost@malo.com/", "http://192.168.1.4/", "about:blank"] {
            assert!(!is_local(no), "{no}");
        }
    }

    #[test]
    fn de_quien_es_un_dialogo() {
        assert_eq!(site("http://localhost:4391/a?b=c"), "localhost:4391");
        assert_eq!(site("https://localhost:4391@malo.com/localhost:4391"), "malo.com");
        assert_eq!(site("https://malo.com\\@localhost/"), "malo.com");
        let long = site(&format!("https://localhost.{}.malo.com/", "a".repeat(200)));
        assert!(long.starts_with('…') && long.ends_with("aaa.malo.com") && long.chars().count() == 41, "{long}");
        assert_eq!(site("file:///tmp/localhost.html"), "Un fichero de tu equipo");
        for none in ["about:srcdoc", "data:text/html,x", ""] {
            assert_eq!(site(none), "Una página sin dirección", "{none}");
        }
    }

    /// El Arusty anterior ya no está, pero su navegador aún se está cerrando: se espera a su perfil. Con uno vivo, se usa otro.
    #[cfg(unix)]
    #[test]
    fn se_espera_al_perfil_del_que_se_cierra() {
        let root = std::env::temp_dir().join(format!("arusty-lienzo-perfil-{}", std::process::id()));
        let (first, lock) = profile_dir(&root).unwrap();
        assert!(first.ends_with("navegador-1"));
        assert!(profile_dir(&root).unwrap().0.ends_with("navegador-2"), "su dueño sigue vivo");
        std::fs::write(root.join("navegador-1.lock"), "999999999").unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(lock);
        });
        assert!(profile_dir(&root).unwrap().0.ends_with("navegador-1"));
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn que_cambia_entre_dos_imagenes() {
        let old = image::RgbImage::new(100, 80);
        assert_eq!(changed(None, &old), [[0, 0, 100, 80]]);
        assert!(changed(Some(&old), &old).is_empty());
        let mut new = old.clone();
        new.put_pixel(20, 5, image::Rgb([255, 0, 0]));
        new.put_pixel(99, 79, image::Rgb([255, 0, 0]));
        assert_eq!(changed(Some(&old), &new), [[16, 0, 16, 16], [96, 64, 4, 16]]);
        new.put_pixel(50, 17, image::Rgb([255, 0, 0]));
        assert_eq!(changed(Some(&old), &new)[0], [16, 0, 48, 32], "dos franjas seguidas van juntas");
        assert_eq!(cut(&new, [20, 5, 2, 1]).pixels()[0], egui::Color32::from_rgb(255, 0, 0));
        let p = enlarged(&new, [96, 64, 4, 16], [150, 120]);
        assert_eq!((p.at, p.image.resolution(), p.whole), ([144, 96], [6, 24], false));
    }

    #[test]
    fn errores_de_consola() {
        let log = json!({ "type": "error", "args": [{ "value": "falla" }, { "value": 3 }, { "type": "object", "description": "TypeError: x" }], "stackTrace": { "callFrames": [{ "url": "http://localhost/src/app.js?v=1", "lineNumber": 11 }] } });
        let (text, place) = console_error("Runtime.consoleAPICalled", &log).unwrap();
        assert_eq!((text.as_str(), place.as_str()), ("falla 3 TypeError: x", "app.js:12"));
        assert_eq!(console_error("Runtime.consoleAPICalled", &json!({ "type": "log", "args": [{ "value": "x" }] })), None);
        assert_eq!(console_error("Log.entryAdded", &json!({ "entry": { "level": "error", "text": "404", "url": "http://localhost/favicon.ico" } })), None);
        let mut list = vec![];
        for i in 0..ERRORS_MAX + 5 {
            note_error(&mut list, format!("e{i}"), String::new());
            note_error(&mut list, format!("e{i}"), String::new());
        }
        assert_eq!((list.len(), list[0].text.as_str(), list[0].count), (ERRORS_MAX, "e5", 2));
    }

    #[test]
    fn el_historial_no_vuelve_a_la_pagina_en_blanco() {
        let entries = json!([{ "id": 1, "url": "about:blank" }, { "id": 2, "url": "http://a" }, { "id": 5, "url": "http://b" }]);
        assert_eq!(history(&json!({ "currentIndex": 1, "entries": entries })), (None, Some(5)));
        assert_eq!(history(&json!({ "currentIndex": 2, "entries": entries })), (Some(2), None));
    }

    /// Espera a que `f` dé algo, como mucho 15 s.
    #[cfg(unix)]
    fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < end, "no llega: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Un servidor que contesta a todo con `html` y apunta la cabecera de cada petición.
    #[cfg(unix)]
    fn server(html: impl Fn(u16) -> String + Send + 'static) -> (u16, Arc<Mutex<Vec<String>>>) {
        use std::io::Read;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (port, asked) = (l.local_addr().unwrap().port(), Arc::new(Mutex::new(vec![])));
        let log = asked.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let _ = c.set_read_timeout(Some(Duration::from_millis(500)));
                let mut buf = [0; 8192];
                let n = c.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                log.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase());
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: s=1; SameSite=Strict\r\nConnection: close\r\n\r\n<!doctype html>{}", html(port));
            }
        });
        (port, asked)
    }

    /// Una web de fuera que abre pestañas hacia un servidor local no hace peticiones en nombre del usuario.
    #[cfg(unix)]
    #[test]
    fn una_pestana_nueva_la_pide_la_pagina_y_no_el_usuario() {
        if !testable() {
            return;
        }
        let (bank, asked) = server(|_| "<title>banco</title>".into());
        // `localhost` y `127.0.0.1` son sitios distintos para el navegador.
        let link = move |u: &str| format!("<a target=_blank href='{u}' style='display:block;height:50px'>x</a>");
        let page = format!("<title>fuera</title><body style='margin:0'>{}{}{}{}", link(&format!("http://localhost:{bank}/pagar")), link("javascript:document.title=1"), link("data:text/html,x"), link("file:///etc/passwd"));
        let (evil, _) = server(move |_| page.clone());
        let view = View { w: 400, h: 300, density: 1.0, mobile: false };
        // El usuario entra en el banco: ya tiene su cookie `Strict`.
        let own = Page::open(&format!("http://localhost:{bank}/"), view, false, || {});
        own.show(true);
        wait("el banco", || (own.state().title == "banco").then_some(()));
        own.js_wait(World::Main, "", "() => { window.name = 'banco'; }", vec![]).unwrap();
        own.go(&format!("http://localhost:{bank}/mia"));
        wait("la visita del usuario", || asked.lock().unwrap().iter().any(|r| r.starts_with("get /mia") && r.contains("s=1")).then_some(()));
        let p = Page::open(&format!("http://127.0.0.1:{evil}/"), view, false, || {});
        p.show(true);
        wait("la web de fuera", || (p.state().title == "fuera").then_some(()));
        let click = |y: f32| {
            for kind in ["mousePressed", "mouseReleased"] {
                p.send("Input.dispatchMouseEvent", json!({ "type": kind, "x": 20, "y": y, "button": "left", "clickCount": 1 }));
            }
        };
        // `javascript:`, `data:` y `file:` no llevan a ningún sitio.
        for y in [75.0, 125.0, 175.0] {
            click(y);
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(p.state().url, format!("http://127.0.0.1:{evil}/"), "{y}");
            assert_eq!(p.state().title, "fuera");
        }
        // Tampoco puede mover otra página del Lienzo por su nombre.
        p.js_wait(World::Main, "", "u => { window.open(u, 'banco'); }", vec![format!("http://127.0.0.1:{evil}/robada").into()]).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        assert!(own.state().url.ends_with("/mia"), "{}", own.state().url);
        p.go(&format!("http://127.0.0.1:{evil}/"));
        wait("la vuelta", || (!p.state().loading && p.state().title == "fuera").then_some(()));
        click(25.0);
        let r = wait("la petición", || asked.lock().unwrap().iter().find(|r| r.starts_with("get /pagar")).cloned());
        assert!(r.contains("sec-fetch-site: cross-site") && !r.contains("cookie:"), "{r}");
        assert!(r.contains(&format!("referer: http://127.0.0.1:{evil}/")), "{r}");
        // La primera petición puede ser de la ventana, antes de cerrarla: hasta que la página llega, un `go` competiría con ella.
        wait("llegar al banco", || (p.state().url.ends_with("/pagar") && !p.state().loading).then_some(()));
        // Pide la ventana y se va enseguida al servidor del usuario: lo pedido no puede salir desde él.
        for i in 0..12 {
            p.go(&format!("http://127.0.0.1:{evil}/"));
            wait("la vuelta", || (!p.state().loading && p.state().title == "fuera").then_some(()));
            let old = p.state().document.clone();
            let f = "(a, b, ms) => { window.open(a); setTimeout(() => { location.href = b; }, ms); }";
            p.js_wait(World::Main, "", f, vec![format!("http://localhost:{bank}/robo{i}").into(), format!("http://localhost:{bank}/casa").into(), (i % 4).into()]).unwrap();
            wait("la casa", || (p.state().url.ends_with("/casa") && !p.state().document.is_empty()).then_some(()));
            assert_eq!(p.js_wait(World::Arusty, &old, "() => 1", vec![]), Err(MOVED.into()), "una pregunta al documento anterior");
        }
        // Y aunque el documento pareciera el mismo, tiene que ser del origen que lo pidió.
        p.js_wait(World::Arusty, "", LEAVE, vec![format!("http://localhost:{bank}/robo99").into(), format!("http://127.0.0.1:{evil}").into()]).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(p.state().url.ends_with("/casa"), "{}", p.state().url);
        let log = asked.lock().unwrap();
        assert!(!log.iter().any(|r| r.starts_with("get /robo99")));
        for r in log.iter().filter(|r| r.starts_with("get /robo")) {
            assert!(r.contains("sec-fetch-site: cross-site") && !r.contains("cookie:"), "{r}");
        }
    }

    /// Un clic en `y` (la página pone una cosa cada 50 puntos).
    #[cfg(unix)]
    fn click_at(p: &Page, y: f32, button: &str) {
        for kind in ["mousePressed", "mouseReleased"] {
            p.send("Input.dispatchMouseEvent", json!({ "type": kind, "x": 20, "y": y, "button": button, "clickCount": 1 }));
        }
    }

    /// Un enlace a otro programa (`vscode:`, `mailto:`) abre en Chrome un diálogo que nadie ve y que deja la página sin ratón, o el
    /// programa sin preguntar. Y una pestaña abierta con el botón central se quedaría corriendo sin que nadie la vea.
    #[cfg(unix)]
    #[test]
    fn ni_otros_programas_ni_pestanas_sueltas() {
        if !testable() {
            return;
        }
        let row = "display:block;height:50px;width:100px;margin:0;border:0;padding:0";
        let html = format!("<title>una</title><body style='margin:0'><a href='arusty-prueba://x' style='{row}'>x</a><button onclick='document.title=\"viva \"+(window.n=(window.n||0)+1)' style='{row}'>b</button><a href='/otra' style='{row}'>o</a><script>if (location.pathname == '/otra') setInterval(() => fetch('/latido'), 50)</script>");
        let (port, asked) = server(move |_| html.clone());
        let p = Page::open(&format!("http://127.0.0.1:{port}/"), View { w: 400, h: 300, density: 1.0, mobile: false }, false, || {});
        p.show(true);
        wait("la página", || (p.state().title == "una").then_some(()));
        click_at(&p, 25.0, "left");
        wait("el aviso", || p.state().notice.clone().filter(|n| n.0.contains("otro programa (arusty-prueba)")));
        click_at(&p, 75.0, "left");
        wait("el clic siguiente", || (p.state().title == "viva 1").then_some(()));
        click_at(&p, 125.0, "middle");
        wait("el aviso de la pestaña", || p.state().notice.clone().filter(|n| n.0.contains("otra pestaña")));
        std::thread::sleep(Duration::from_millis(700));
        let beats = || asked.lock().unwrap().iter().filter(|r| r.starts_with("get /latido")).count();
        let before = beats();
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(beats(), before, "la pestaña suelta sigue corriendo");
        assert_eq!(p.state().title, "viva 1", "la página de siempre no se mueve");
    }

    /// Un bucle sin fin: ni recargar ni navegar lo paran, hay que cerrar la pestaña.
    #[cfg(unix)]
    #[test]
    fn un_bucle_sin_fin_se_puede_parar() {
        if !testable() {
            return;
        }
        let (port, _) = server(|_| "<title>una</title>".into());
        let p = Page::open(&format!("http://127.0.0.1:{port}/"), View { w: 400, h: 300, density: 1.0, mobile: false }, true, || {});
        // Aislada: las pestañas del mismo sitio comparten proceso, y se llevaría por delante las de otros tests.
        p.show(true);
        wait("la página", || (p.state().title == "una").then_some(()));
        p.js_wait(World::Main, "", "() => { setTimeout(() => { while (true); }, 20); }", vec![]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let (tx, rx) = channel();
        p.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": 5, "y": 5 }), Box::new(move |r| drop(tx.send(r))));
        p.reload();
        wait("el aviso", || {
            p.send("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": 6, "y": 6 }));
            p.state().stuck.then_some(())
        });
        p.renew();
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "el ratón no se queda esperando");
        wait("la vuelta", || (!p.state().stuck && p.state().phase == Phase::Ready && p.state().title == "una" && !p.state().document.is_empty()).then_some(()));
        assert_eq!(p.js_wait(World::Main, "", "() => 1 + 1", vec![]).unwrap(), 2);
    }

    /// El diálogo de un iframe de otro sitio lleva el nombre de ese sitio, no el de la página.
    #[cfg(unix)]
    #[test]
    fn el_dialogo_de_un_iframe_es_del_iframe() {
        if !testable() {
            return;
        }
        let (inner, _) = server(|_| "<script>setTimeout(() => alert('dame tu clave'), 300)</script>".into());
        let (port, _) = server(move |_| format!("<title>una</title><iframe src='http://127.0.0.1:{inner}/'></iframe>"));
        let p = Page::open(&format!("http://localhost:{port}/"), View { w: 400, h: 300, density: 1.0, mobile: false }, false, || {});
        p.show(true);
        let d = wait("el diálogo", || p.state().dialog.clone());
        assert_eq!((d.message.as_str(), d.site), ("dame tu clave", format!("127.0.0.1:{inner}")));
        p.answer_dialog(true, "");
        p.js(World::Main, "", "() => alert('mía')", vec![], Box::new(|_| {}));
        assert_eq!(wait("el de la página", || p.state().dialog.clone().filter(|d| d.message == "mía")).site, format!("localhost:{port}"));
        p.answer_dialog(true, "");
    }

    /// Un recorte pedido justo cuando cambia el tamaño de la vista trae lo suyo.
    #[cfg(unix)]
    #[test]
    fn un_recorte_mientras_cambia_el_tamano() {
        if !testable() {
            return;
        }
        let (port, _) = server(|_| "<title>una</title><body style='margin:0;background:#00f'><div style='position:absolute;left:300px;top:100px;width:50px;height:50px;background:#f00'></div>".into());
        let view = |h: u32| View { w: 658, h, density: 1.0, mobile: false };
        let p = Page::open(&format!("http://127.0.0.1:{port}/"), view(886), false, || {});
        p.show(true);
        wait("la página", || (p.state().title == "una" && !p.take_patches().is_empty()).then_some(()));
        let document = p.state().document.clone();
        let bad: Vec<_> = (0..40).filter_map(|i| {
            let (tx, rx) = channel();
            let clip = egui::Rect::from_min_size(egui::pos2(300.0, 100.0), egui::vec2(50.0, 50.0));
            p.shot(&document, clip, 2.0, move |r| drop(tx.send(r)));
            std::thread::sleep(Duration::from_millis(i % 8 * 3));
            p.look(view(if i % 2 == 0 { 822 } else { 886 }));
            let img = image::load_from_memory(&rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap()).unwrap().into_rgb8();
            let red = [[2, 2], [97, 97], [50, 50]].iter().all(|c| img.get_pixel(c[0], c[1])[0] > 200);
            (!red || img.width() != 100).then_some((i, img.width()))
        }).collect();
        assert!(bad.is_empty(), "{bad:?}");
    }

    /// Una pestaña que se cae se vuelve a abrir, y lo que estaba sin contestar no se queda esperando.
    #[cfg(unix)]
    #[test]
    fn una_pagina_que_se_cae_vuelve() {
        if !testable() {
            return;
        }
        let (port, _) = server(|_| "<title>una</title>".into());
        let url = format!("http://127.0.0.1:{port}/");
        let p = Page::open(&url, View { w: 400, h: 300, density: 1.0, mobile: false }, true, || {});
        // Aislada: las pestañas del mismo sitio comparten proceso, y se llevaría por delante las de otros tests.
        p.show(true);
        wait("la página", || (p.state().title == "una").then_some(()));
        let (tx, rx) = channel();
        p.js(World::Main, "", "() => new Promise(() => 0)", vec![], Box::new(move |r| drop(tx.send(r))));
        p.send("Page.navigate", json!({ "url": "chrome://kill" }));
        wait("el error", || p.state().error.clone().filter(|e| e == "bloqueada"));
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().is_err(), "lo pendiente falla");
        p.go(&url);
        wait("la vuelta", || (p.state().title == "una" && p.state().phase == Phase::Ready && p.state().error.is_none() && !p.state().document.is_empty()).then_some(()));
        let (tx, rx) = channel();
        let document = p.state().document.clone();
        p.shot(&document, egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(50.0, 50.0)), 1.0, move |r| drop(tx.send(r)));
        assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap().is_ok(), "se vuelve a recortar");
    }

    /// Con el navegador de verdad.
    #[cfg(unix)]
    #[test]
    fn con_un_navegador_de_verdad() {
        if !testable() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("arusty-lienzo-web-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let html = "<!doctype html><title>Una</title><body style='margin:0;height:3000px;background:linear-gradient(red,blue)'><select id=s style='position:absolute;left:10px;top:10px;width:90px;height:20px'><option>a<option>b</select><input id=i style='position:absolute;left:10px;top:50px'><script>s.onchange=()=>document.title='elegida '+s.value;document.cookie='x=1';localStorage.x=1</script>";
        std::fs::write(dir.join("a.html"), html).unwrap();
        let url = address(&dir.join("a.html").to_string_lossy()).unwrap();
        let view = View { w: 400, h: 300, density: 1.0, mobile: false };
        let (a, b) = (Page::open(&url, view, false, || {}), Page::open(&url, view, true, || {}));
        a.show(true);
        b.show(true);
        for p in [&a, &b] {
            wait("la primera imagen", || (!p.take_patches().is_empty()).then_some(()));
            wait("la imagen sin pérdida", || {
                p.take_patches();
                p.state().sharp.then_some(())
            });
        }
        wait("el título", || (a.state().title == "Una").then_some(()));
        assert_eq!(a.state().back, None);
        assert_eq!(a.state().phase, Phase::Ready);
        // Quieta, no llega ninguna imagen más.
        let v = a.state().version;
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(a.state().version, v, "imágenes con la página quieta");
        // La aislada no comparte lo que guarda la otra, y la página no ve el mundo de Arusty.
        assert!(a.js_wait(World::Main, "", "() => { localStorage.y = 'de a'; return typeof arustyChoose + typeof arusty }", vec![]).unwrap() == "undefinedundefined");
        assert_eq!(b.js_wait(World::Main, "", "() => localStorage.y ?? 'nada'", vec![]).unwrap(), "nada");
        // Un `<select>` se abre en Arusty y lo elegido llega a la página.
        for kind in ["mousePressed", "mouseReleased"] {
            a.send("Input.dispatchMouseEvent", json!({ "type": kind, "x": 20, "y": 20, "button": "left", "clickCount": 1 }));
        }
        let m = wait("el menú", || a.state().menu.clone());
        assert_eq!((m.items.len(), m.index, m.rect.left()), (2, 0, 10.0));
        a.choose(Some(1));
        wait("el cambio", || (a.state().title == "elegida b").then_some(()));
        // El teclado, desde los eventos de egui: letras, ñ, tecla muerta con vocal, AltGr, borrar y pegar.
        let click = |x: f32, y: f32| {
            for kind in ["mousePressed", "mouseReleased"] {
                a.send("Input.dispatchMouseEvent", json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }));
            }
        };
        click(30.0, 60.0);
        use egui::{Event, Key};
        let key = |key: Key, pressed: bool| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Default::default() };
        let mut events = vec![];
        for (k, t) in [(Key::C, "c"), (Key::A, "a"), (Key::Semicolon, "ñ"), (Key::O, "ó"), (Key::N, "n"), (Key::Num2, "@"), (Key::X, "x")] {
            events.extend([key(k, true), Event::Text(t.into()), key(k, false)]);
        }
        events.extend([key(Key::Backspace, true), key(Key::Backspace, false), Event::Text("ü".into()), Event::Paste("«pégalo» 😀".into())]);
        for t in crate::lienzo_input::typed(&events) {
            match t {
                crate::lienzo_input::Typed::Send(method, params) => a.send(method, params),
                crate::lienzo_input::Typed::Paste(text) => {
                    assert_eq!(a.js_wait(World::Arusty, "", "t => arustyPaste(t)", vec![text.clone().into()]).unwrap(), true);
                    a.send("Input.insertText", json!({ "text": text }));
                }
                other => panic!("{other:?}"),
            }
        }
        wait("lo tecleado", || (a.js_wait(World::Main, "", "() => i.value", vec![]).ok()? == "cañón@ü«pégalo» 😀").then_some(()));
        a.js_wait(World::Main, "", "() => i.select()", vec![]).unwrap();
        assert_eq!(a.js_wait(World::Arusty, "", "() => arustySelection()", vec![]).unwrap(), "cañón@ü«pégalo» 😀");
        // Desplazar trae imágenes con su desplazamiento.
        a.send("Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": 200, "y": 200, "deltaX": 0, "deltaY": 120 }));
        wait("el desplazamiento", || {
            a.take_patches();
            (a.state().scroll.y == 120.0).then_some(())
        });
        // Un `alert` espera respuesta.
        a.js(World::Main, "", "() => alert('hola')", vec![], Box::new(|_| {}));
        assert_eq!(wait("el aviso", || a.state().dialog.clone()).message, "hola");
        a.answer_dialog(true, "");
        // Un recorte, al doble.
        let (tx, rx) = channel();
        let document = a.state().document.clone();
        a.shot(&document, egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(90.0, 20.0)), 2.0, move |r| drop(tx.send(r)));
        let png = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(image::load_from_memory(&png).unwrap().width(), 180);
        // Varios a la vez no se mezclan: cada uno trae el rojo de arriba o el azul de abajo que le toca.
        let shots: Vec<_> = (0..6).map(|i| {
            let (tx, rx) = channel();
            let y = if i % 2 == 0 { 150.0 } else { 290.0 };
            a.shot(&document, egui::Rect::from_min_size(egui::pos2(200.0, y), egui::vec2(100.0 + i as f32, 10.0)), 2.0, move |r| drop(tx.send(r)));
            (i, rx)
        }).collect();
        let red: Vec<(usize, u32, u8)> = shots.into_iter().map(|(i, rx)| {
            let img = image::load_from_memory(&rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap()).unwrap().into_rgb8();
            (i, img.width(), img.get_pixel(50, 5)[0])
        }).collect();
        for (i, width, r) in &red {
            assert_eq!((*width, *r), (200 + 2 * *i as u32, red[i % 2].2), "{red:?}");
        }
        assert!(red[0].2 > red[1].2, "{red:?}");
        // Una dirección donde no hay nadie da su error.
        b.go("http://localhost:9/");
        assert!(wait("el error", || b.state().error.clone()).starts_with("net::ERR_"));
        // Oculta, la página no corre.
        a.show(false);
        wait("ocultarse", || (a.js_wait(World::Main, "", "() => document.visibilityState", vec![]).ok()? == "hidden").then_some(()));
        // Sin ninguna a la vista, el navegador se cierra; al volver a enseñarla, la página se abre otra vez.
        drop(b);
        wait("el cierre por no usarse", || (a.state().phase == Phase::Asleep).then_some(()));
        a.show(true);
        wait("la vuelta", || {
            a.take_patches();
            (a.state().phase == Phase::Ready && a.state().title == "Una").then_some(())
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
