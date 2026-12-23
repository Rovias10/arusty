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

/// Una maqueta, sin WebRTC: ni siquiera pregunta por el nombre de un servidor.
const NO_WEBRTC: &str = "delete self.RTCPeerConnection; delete self.webkitRTCPeerConnection;";

/// El error de lo que se preguntó a un documento que ya no está.
const MOVED: &str = "la página ha cambiado";

const PAGE_JS: &str = include_str!("lienzo_page.js");
/// `lienzo_inspect.js` es una expresión: un objeto con `inspect`, `describe`, `locate`, `zone`, `source` y `original`.
pub const INSPECT_JS: &str = include_str!("lienzo_inspect.js");
/// Lo que usa Claude (`lienzo_hands.rs`) y las versiones (`lienzo_versions.rs`).
const HANDS_JS: &str = include_str!("lienzo_hands.js");

/// Sin internet, todo va a un proxy que no existe menos lo de este equipo. `<-loopback>` quita las excepciones que Chrome añade por su
/// cuenta, que incluyen `169.254.0.0/16`: ahí contestan las credenciales de una máquina de la nube.
const NOWHERE: &str = "http://127.0.0.1:1";
const HERE: &str = "<-loopback>;localhost;*.localhost;127.0.0.0/8;[::1]";

/// Dónde vive una maqueta de un mensaje (`Page::open_sealed`). `.invalid` no existe en ninguna red: la contesta Arusty.
pub const SEALED_URL: &str = "http://maqueta-del-chat.invalid/";

/// Lo que puede hacer una maqueta: pintarse y ejecutar sus guiones. El origen es opaco (`sandbox` sin `allow-same-origin`), y sin
/// los demás permisos de `sandbox` no abre ventanas, diálogos ni descargas. `allow-forms` es para que sus formularios avisen a su
/// guion; mandarlos lo impide `form-action`. Chrome 159 no conoce `webrtc 'block'` y lo dice en la consola: está por si lo aprende, y
/// mientras tanto WebRTC se quita (`NO_WEBRTC`). Sin `worker-src`, todo lo que ejecuta va en el hilo que se mide (`Meter`).
const SEALED_CSP: &str = "sandbox allow-scripts allow-forms; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; worker-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'; webrtc 'block'";
const SEALED_PERMISSIONS: &str = "accelerometer=(), autoplay=(), camera=(), clipboard-read=(), clipboard-write=(), display-capture=(), fullscreen=(), gamepad=(), geolocation=(), gyroscope=(), hid=(), idle-detection=(), local-fonts=(), magnetometer=(), microphone=(), midi=(), payment=(), picture-in-picture=(), screen-wake-lock=(), serial=(), usb=(), window-management=(), xr-spatial-tracking=()";
/// Cada cuánto se mira lo que gasta una maqueta a la vista, qué parte de un núcleo puede usar, cuántas veces seguidas puede pasarse
/// y cuánta memoria pueden ocupar sus guiones.
const METER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 2 });
const CPU_MAX: f64 = 0.6;
/// Lo mismo, escondida: si se ha congelado de verdad, no gasta nada.
const CPU_HIDDEN: f64 = 0.05;
const CPU_TIMES: u8 = 3;
/// Memoria de su proceso entero: con la de Chrome para una página en blanco (unos 130 MB), y también sus lienzos y sus `ArrayBuffer`,
/// que las cuentas de los guiones no ven.
const MEMORY_MAX: u64 = 500 << 20;
/// Veces que se vuelve a abrir una que se recarga sola.
const REOPEN_MAX: u8 = 3;
/// Por qué se cierra una de la que no se sabe el proceso: sin medir lo que gasta, no se deja correr.
pub const UNMEASURED: &str = "No se puede medir lo que gasta.";
/// Pruebas: abrir sin CSP, o como si Chrome no dijera sus procesos.
#[cfg(test)]
static NO_CSP: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static NO_PIDS: AtomicBool = AtomicBool::new(false);
/// Maquetas con página a la vez en todo Arusty: las del chat (`mockup::LIVE_MAX`), la del Lienzo y sus versiones.
const SEALED_MAX: usize = 8;
/// Una maqueta a la vista que nadie toca en este tiempo se para: ni sus animaciones ni sus temporizadores gastan para nadie.
const DOZE: Duration = Duration::from_secs(20);

/// Con quién comparte una página cookies y almacenamiento, y a qué red llega.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reach {
    Shared,
    /// En un contexto propio.
    Isolated,
    /// En un contexto propio y sin internet: solo llega a los servidores de este equipo.
    Offline,
    /// Una maqueta: ni internet, ni este equipo, ni ficheros.
    Sealed,
}

/// Los retoques (`lienzo_touch.rs`): queda en `arustyTouch`, en el mundo aislado.
const TOUCH_JS: &str = include_str!("lienzo_touch.js");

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
    /// Una maqueta parada por `DOZE`; `true`, si se estaba moviendo. `Page::show(true)` la despierta.
    pub dozing: Option<bool>,
    /// Se llegó enviando un formulario: recargarla lo enviaría otra vez.
    pub by_form: bool,
    /// Quién eligió esta dirección. Arusty solo la pide otra vez por su cuenta si fue el usuario.
    pub chosen: Chosen,
    /// No se ha podido abrir, y se puede volver a intentar sin preguntar (`Page::retry`).
    pub retry: bool,
    /// El navegador ha vuelto y esta dirección no la eligió el usuario: no se pide hasta que él lo diga (`Page::go`).
    pub asks: bool,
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
    offline: bool,
    html: Option<Arc<str>>,
}

/// Lo que el motor sabe de una página, con el navegador abierto o cerrado.
struct Live {
    shared: Arc<Shared>,
    url: String,
    view: View,
    reach: Reach,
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
    /// Lo que ejecuta en cada documento antes que la página, en su mundo. Solo la lleva una copia (`Page::copy`).
    boot: Option<String>,
    /// Quién ha pedido la navegación que viene, y lo que dice la red de las que están en marcha, por su `requestId`.
    cause: Option<Cause>,
    trips: HashMap<String, Trip>,
    /// La navegación que trajo el documento de ahora: lo que dice la red puede llegar después que él.
    came: Option<Came>,
    /// De quién son las direcciones ya vistas: para «atrás» y «recargar», que no dicen de dónde salieron.
    own: HashMap<String, Chosen>,
    guard: Option<Guarded>,
    /// El documento entero de una maqueta.
    html: Option<Arc<str>>,
    /// Lo que gasta una maqueta: a la vista, siempre; escondida, hasta ver que ha parado.
    meter: Option<Meter>,
    /// Su proceso (`Engine::caging`), y los que había antes de abrirla.
    pids: HashSet<u32>,
    others: HashSet<u32>,
    /// Ya se le ha dado su documento, y las veces que se ha vuelto a abrir sin que nadie lo pida.
    served: bool,
    reopened: u8,
    /// Qué vez es: lo que se preguntó por una anterior ya no vale.
    life: u64,
    /// Cuándo llegó su última imagen.
    moved: Instant,
    /// Su dirección no se pudo abrir, y quién la había pedido (`Came::retry`).
    retry: Option<Cause>,
}

struct Meter {
    /// Cuándo se vuelve a mirar.
    next: Instant,
    /// Los segundos de CPU que llevaba y cuándo se miró.
    last: Option<(Instant, f64)>,
    /// Veces seguidas que se ha pasado de `CPU_MAX`.
    over: u8,
}

/// Quién eligió la dirección en la que está una página.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Chosen {
    /// El usuario la escribió o la eligió, o llevó a ella la web que él había elegido.
    User,
    /// Claude, con `abrir`, o la web que él abrió.
    Claude,
    /// Otra web, un formulario, o no se sabe.
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cause {
    /// El usuario escribió o eligió la dirección (`Page::go`).
    User,
    /// Claude abrió la dirección (`Page::go_for_claude`). Lo que pulsa o escribe en la página es cosa de la página.
    Claude,
    /// La página, o un marco suyo; con `true`, enviando un formulario.
    Page(bool),
}

/// Con qué se decide de quién es la página de ahora.
struct Came {
    url: String,
    request: String,
    cause: Option<Cause>,
    /// De quién era la de antes, y si esta es de su mismo origen.
    was: Chosen,
    same: bool,
    known: Option<Chosen>,
    failed: bool,
    trip: Trip,
}

/// Una navegación vista desde la red.
#[derive(Clone, Debug, Default)]
struct Trip {
    /// Pasos: la petición y cada redirección.
    steps: u32,
    /// Algún paso no es un GET.
    posted: bool,
    /// Una redirección cambia de origen: la dirección final la eligió otro.
    crossed: bool,
    /// Pasos de los que el navegador ha dicho quién los inició (`Sec-Fetch-Site`), y si alguno fue otro origen.
    told: u32,
    foreign: bool,
}

impl Trip {
    /// Un GET que inició el usuario o el mismo origen, de principio a fin. Sin saberlo, no.
    fn clean(&self) -> bool {
        self.steps > 0 && self.told >= self.steps && !self.foreign && !self.posted && !self.crossed
    }
}

impl Came {
    /// De quién es la página a la que se acaba de llegar. Desde una a la que llevó otra web, nada vale hasta que el usuario o
    /// Claude elijan una dirección.
    fn chosen(&self) -> Chosen {
        // Un fichero no pasa por la red ni recibe cookies, y ninguna web puede llevar a él.
        let clean = self.trip.clean() || self.url.starts_with("file:");
        match self.cause {
            _ if self.failed => Chosen::Other,
            Some(Cause::User) if clean => Chosen::User,
            // Para el navegador, la dirección que abre Claude es como escrita: que sea la misma web se mira aquí.
            Some(Cause::Claude) if clean => if self.same && self.was == Chosen::User { Chosen::User } else { Chosen::Claude },
            Some(Cause::Page(false)) if clean => self.was,
            // «Atrás», «adelante» o recargar: pueden no pasar por la red.
            None if self.trip.steps == 0 || clean => self.known.unwrap_or_default(),
            _ => Chosen::Other,
        }
    }

    /// Quién pidió esta dirección si no se ha podido abrir (el servidor aún no contesta): con eso se puede volver a pedir sola.
    fn retry(&self) -> Option<Cause> {
        let whole = !self.trip.posted && !self.trip.crossed;
        match self.cause {
            Some(c @ (Cause::User | Cause::Claude)) => Some(c),
            // Un enlace de su propia web, o recargarla.
            Some(Cause::Page(false)) if self.same && !self.trip.foreign => self.was.cause(),
            None => self.known.and_then(Chosen::cause),
            _ => None,
        }.filter(|_| self.failed && whole)
    }
}

impl Chosen {
    fn cause(self) -> Option<Cause> {
        match self {
            Chosen::User => Some(Cause::User),
            Chosen::Claude => Some(Cause::Claude),
            Chosen::Other => None,
        }
    }
}

/// `esquema://servidor:puerto` de una dirección.
fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or_default();
    format!("{scheme}://{}", rest.split(['/', '?', '#']).next().unwrap_or_default()).to_ascii_lowercase()
}

impl Live {
    /// Decide con lo que se sabe de quién es la página de ahora.
    fn trust(&mut self) {
        let Some(c) = &self.came else { return };
        self.retry = c.retry();
        let (chosen, retry, url) = (c.chosen(), self.retry.is_some(), c.url.clone());
        // La dirección con la que llegó, no la que se haya puesto ella después. Un servidor apagado no la cambia de dueño.
        if chosen != Chosen::Other && self.own.len() < 500 {
            self.own.insert(url, chosen);
        } else if !retry {
            self.own.remove(&url);
        }
        let shared = self.shared.clone();
        let now = { let s = shared.state(); (s.chosen, s.retry) };
        if now != (chosen, retry) {
            shared.update(|s| (s.chosen, s.retry) = (chosen, retry));
        }
    }

    /// Con qué se puede pedir otra vez su dirección sin que nadie lo diga, al volver el navegador: lo que estaba a medias, o una
    /// del usuario. `None`: la eligió otro, y pedirla con las cookies del usuario se saltaría `SameSite`.
    fn again(&self) -> Option<Cause> {
        // El documento de una maqueta lo pone Arusty: volver a abrirla no pide nada a ninguna web.
        if self.html.is_some() {
            return Some(Cause::User);
        }
        let asked = self.cause.filter(|c| !matches!(c, Cause::Page(_)));
        // Como un enlace de la propia web: sigue siendo del usuario solo si ya lo era.
        asked.or(self.retry).or((self.shared.state().chosen == Chosen::User).then_some(Cause::Page(false)))
    }
}

/// Una petición de documento parada mientras actúa Claude (`Page::guard`): la página se va, o manda un formulario.
pub struct Departure {
    pub url: String,
    /// Es de un marco de dentro, no de la página entera.
    pub frame: bool,
    /// La empezó un formulario (GET o POST), y si esta petición ya no lo manda: viene de una redirección.
    pub form: bool,
    pub redirect: bool,
    answer: Box<dyn FnOnce(bool) + Send>,
}

impl Departure {
    /// `true`, sigue; `false`, se cancela y la página se queda donde está.
    pub fn answer(self, go: bool) {
        (self.answer)(go);
    }
}

/// La barrera de una página. Al soltarla se quita, y lo que siga parado se cancela.
pub struct Guard {
    id: u64,
    n: u64,
    pub departures: Receiver<Departure>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        tell(Msg::Unguard(self.id, Some(self.n)));
    }
}

/// Lo que el motor sabe de una barrera.
struct Guarded {
    n: u64,
    tx: Sender<Departure>,
    /// Peticiones paradas, con la sesión de CDP en la que lo están.
    paused: Vec<(String, String)>,
    /// Ventanas que ha abierto la página con la barrera puesta: sesión y pestaña.
    windows: Vec<(String, String)>,
    /// Marcos (también el principal) cuya última navegación la pidió un formulario.
    forms: std::collections::HashSet<String>,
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
    Go(u64, String, Cause),
    Retry(u64),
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
    /// Varias órdenes seguidas, solo si la página sigue en ese documento.
    Act(u64, String, Vec<(&'static str, Value)>, Reply),
    Js(u64, World, String, String, Vec<Value>, Reply),
    /// Pone la barrera `n`; avisa cuando ya para.
    Guard(u64, u64, Sender<Departure>, Sender<()>),
    /// Quita la barrera; con un número, solo si sigue siendo esa.
    Unguard(u64, Option<u64>),
    /// Sigue o se cancela una petición parada: su sesión y su id.
    Depart(u64, String, String, bool),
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
        .spawn(move || Engine { tx: mine, images, proc: None, closing: None, starts: 0, pages: HashMap::new(), next: 0, pending: HashMap::new(), closed: HashSet::new(), creating: 0, caging: None, waiting: Default::default(), strangers: vec![], idle_since: None }.run(&rx))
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
        Page::open_in(url, view, if isolated { Reach::Isolated } else { Reach::Shared }, None, None, wake)
    }

    /// Como `open`, sin internet: ni la página ni nada de lo que cargue sale de este equipo.
    pub fn open_offline(url: &str, view: View, wake: impl Fn() + Send + Sync + 'static) -> Page {
        Page::open_in(url, view, Reach::Offline, None, None, wake)
    }

    /// Una maqueta: `html` es un documento entero que no es de fiar. No se limpia; se encierra. Tres barreras, y cada una basta para la
    /// red: la CSP con la que se sirve (`SEALED_CSP`), que Arusty contesta o cancela todo lo que pide (`Fetch`), y un proxy que no
    /// existe, también para este equipo. Si gasta demasiada CPU o memoria, o no contesta, se cierra (`Phase::Down`). Oculta, se congela.
    pub fn open_sealed(html: &str, view: View, wake: impl Fn() + Send + Sync + 'static) -> Page {
        Page::open_in(SEALED_URL, view, Reach::Sealed, Some(html.into()), None, wake)
    }

    /// Una copia de `url` para capturarla sin que se note: aparte de las demás, con las cookies de los servidores locales
    /// copiadas (lo que haga no toca la sesión del usuario), sin imágenes en directo y con menos movimiento. `boot` se ejecuta
    /// antes que la página.
    pub fn copy(url: &str, view: View, boot: String) -> Page {
        Page::open_in(url, view, Reach::Isolated, None, Some(boot), || {})
    }

    #[allow(clippy::too_many_arguments)]
    fn open_in(url: &str, view: View, reach: Reach, html: Option<Arc<str>>, boot: Option<String>, wake: impl Fn() + Send + Sync + 'static) -> Page {
        static IDS: AtomicU64 = AtomicU64::new(1);
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        let state = State { url: url.into(), loading: true, density: view.density, ..Default::default() };
        let shared = Arc::new(Shared { state: Mutex::new(state), raw: Mutex::default(), base: Mutex::default(), wake: Box::new(wake) });
        let live = Live {
            shared: shared.clone(),
            url: url.into(),
            view,
            reach,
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
            guard: None,
            html: html.clone(),
            meter: None,
            pids: HashSet::new(),
            others: HashSet::new(),
            served: false,
            reopened: 0,
            life: 0,
            moved: Instant::now(),
            boot,
            // La primera la elige quien abre la página. Si el navegador se cierra y vuelve, manda lo que ya se sabía de ella.
            cause: Some(Cause::User),
            trips: HashMap::new(),
            came: None,
            own: HashMap::new(),
            retry: None,
        };
        tell(Msg::Open(id, Box::new(live)));
        Page(Arc::new(Open { id, shared, offline: matches!(reach, Reach::Offline | Reach::Sealed), html }))
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.shared.state()
    }

    /// Abierta con `open_offline` o con `open_sealed`.
    pub fn offline(&self) -> bool {
        self.0.offline
    }

    /// El documento de una maqueta (`open_sealed`).
    pub fn sealed(&self) -> Option<&str> {
        self.0.html.as_deref()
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

    /// El usuario ha escrito o elegido `url`.
    pub fn go(&self, url: &str) {
        self.go_as(url, Cause::User);
    }

    /// Claude abre `url`: no cuenta como elegida por el usuario.
    pub fn go_for_claude(&self, url: &str) {
        self.go_as(url, Cause::Claude);
    }

    fn go_as(&self, url: &str, cause: Cause) {
        self.unguard();
        self.state().loading = true;
        tell(Msg::Go(self.0.id, url.into(), cause));
    }

    /// Vuelve a pedir una dirección que no se pudo abrir (`State::retry`), en nombre de quien la pidió.
    pub fn retry(&self) {
        tell(Msg::Retry(self.0.id));
    }

    pub fn reload(&self) {
        self.unguard();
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
        self.unguard();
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

    /// Para todo lo que saque a la página de donde está (un enlace, un formulario, una redirección, una ventana nueva) y lo entrega
    /// para que se decida, con la dirección de verdad y antes de que salga nada. Vuelve cuando ya para. La quita soltarla, o el
    /// usuario al usar la página o navegar (`unguard`). Espera al navegador: va en un hilo.
    pub fn guard(&self) -> Result<Guard, String> {
        static COUNT: AtomicU64 = AtomicU64::new(1);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let ((tx, departures), (ready, on)) = (channel(), channel());
        tell(Msg::Guard(self.0.id, n, tx, ready));
        let guard = Guard { id: self.0.id, n, departures };
        on.recv_timeout(Duration::from_secs(5)).map(|()| guard).map_err(|_| "la página no contesta".into())
    }

    /// El usuario usa la página: lo que haga no se para.
    pub fn unguard(&self) {
        tell(Msg::Unguard(self.0.id, None));
    }

    /// Las órdenes de `list`, seguidas, solo si la página sigue en `document`. `reply` recibe la respuesta de la última.
    pub fn act(&self, document: &str, list: Vec<(&'static str, Value)>, reply: Reply) {
        tell(Msg::Act(self.0.id, document.into(), list, reply));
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
    /// Pestañas pedidas al navegador que aún no se sabe cuáles son, y las que han aparecido con una barrera puesta y sin dueño:
    /// sesión y pestaña.
    creating: usize,
    /// Chrome no dice qué proceso lleva cada página: el de una maqueta es el que no estaba antes de abrirla. Por eso se abren de una en
    /// una: la que se está abriendo con los procesos que había, y las que esperan.
    caging: Option<u64>,
    waiting: std::collections::VecDeque<u64>,
    strangers: Vec<(String, String)>,
    /// Desde cuándo no hay ninguna página a la vista.
    idle_since: Option<Instant>,
}

impl Engine {
    fn run(mut self, rx: &Receiver<Msg>) {
        loop {
            // Sin nada pendiente, el hilo duerme hasta que llegue algo.
            let next = self.pages.values().flat_map(|p| [p.still_at, p.next_ack(), p.ping.map(|t| t + PATIENCE), p.meter.as_ref().map(|m| m.next)]).flatten();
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
        let (mut acks, mut dead, mut due) = (vec![], vec![], vec![]);
        for (id, p) in &mut self.pages {
            if let Some(m) = p.meter.as_mut().filter(|m| m.next <= now) {
                m.next = now + METER;
                due.push(*id);
            }
            if p.next_ack().is_some_and(|t| t <= now) {
                p.acked = now;
                acks.extend(p.acks.pop_front().map(|n| (*id, n)));
            }
            if p.ping.is_some_and(|t| now.duration_since(t) >= PATIENCE) {
                // Con un diálogo suyo abierto, espera al usuario.
                let waits = p.shared.state().dialog.is_some();
                p.ping = waits.then_some(now);
                if !waits && p.html.is_some() {
                    dead.push(*id);
                } else if !waits {
                    p.shared.update(|s| s.stuck = true);
                }
            }
        }
        for id in dead {
            self.kill(id, "Ha dejado de responder.");
        }
        for id in due {
            match self.pages.get(&id) {
                Some(p) if p.ready && p.shown && p.touched.elapsed() > DOZE => {
                    let moving = p.moved.elapsed() < Duration::from_secs(2);
                    p.shared.update(|s| s.dozing = Some(moving));
                    self.show(id, false);
                }
                _ => self.measure(id),
            }
        }
        for (id, n) in acks {
            self.ack(id, n);
        }
        if self.proc.as_ref().and_then(|p| p.quiet).is_some_and(|t| t <= now) {
            self.gone("El navegador no contesta.");
        }
    }

    /// Cierra una maqueta que se pasa. No vuelve hasta que alguien la enseñe otra vez.
    fn kill(&mut self, id: u64, why: &str) {
        self.leave(id);
        if let Some(p) = self.pages.get_mut(&id) {
            p.shown = false;
            p.shared.update(|s| s.phase = Phase::Down(why.into()));
        }
        self.count_idle();
    }

    /// Mira cuánta CPU y memoria lleva gastadas una maqueta. Que no conteste también cuenta (`PATIENCE`).
    fn measure(&mut self, id: u64) {
        let Some(p) = self.pages.get_mut(&id).filter(|p| p.ready && p.ping.is_none()) else { return };
        if p.pids.iter().filter_map(|p| crate::plataforma::process_memory(*p)).any(|m| m > MEMORY_MAX) {
            return self.kill(id, "Gastaba demasiada memoria.");
        }
        p.ping = Some(Instant::now());
        self.page_call(id, "Performance.getMetrics", json!({}), move |e, r| {
            let Some(p) = e.pages.get_mut(&id) else { return };
            p.ping = None;
            let (Ok(v), Some(m)) = (r, p.meter.as_mut()) else { return };
            // `ProcessTime` da siempre cero. Sin `Worker`, lo que ejecuta está en este hilo.
            let get = |k: &str| v["metrics"].as_array().and_then(|l| l.iter().find(|m| m["name"] == k)?["value"].as_f64()).unwrap_or_default();
            let spent = get("ThreadTime");
            let (now, max) = (Instant::now(), if p.shown { CPU_MAX } else { CPU_HIDDEN });
            if let Some((t, before)) = m.last.replace((now, spent)) {
                let share = (spent - before) / now.duration_since(t).as_secs_f64().max(0.001);
                m.over = if share > max { m.over + 1 } else { 0 };
                // Escondida y sin gastar: está congelada, y no hay más que mirar. Hasta verlo, se sigue mirando.
                if !p.shown && m.over == 0 {
                    p.meter = None;
                    return;
                }
            }
            if m.over >= CPU_TIMES {
                e.kill(id, "Gastaba demasiada CPU.");
            }
        });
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
                self.lift(id);
                self.caged(id);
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
            Msg::Retry(id) => {
                let Some(p) = self.pages.get(&id) else { return };
                if let Some(cause) = p.retry {
                    let url = p.url.clone();
                    self.on(Msg::Go(id, url, cause));
                }
            }
            Msg::Go(id, url, cause) => {
                let Some(p) = self.pages.get_mut(&id) else { return };
                p.url = url;
                p.cause = Some(cause);
                p.shared.update(|s| (s.dialog, s.menu, s.error, s.asks) = (None, None, None, false));
                if p.ready {
                    self.go(id);
                    self.touch(id);
                } else if p.target.is_empty() && p.shown && self.proc.is_some() {
                    self.create(id);
                }
            }
            Msg::Reload(id) => {
                if self.pages.get(&id).is_some_and(|p| p.target.is_empty() || p.html.is_some()) {
                    return self.on(Msg::Renew(id));
                }
                // Lo que hay es una página en blanco: la suya la abre `Page::go`.
                if let Some(p) = self.pages.get(&id).filter(|p| p.shared.state().asks) {
                    return p.shared.update(|s| s.loading = false);
                }
                self.page_send(id, "Page.reload", json!({}));
                self.touch(id);
            }
            Msg::Renew(id) => {
                self.lift(id);
                if let Some(p) = self.pages.get_mut(&id) {
                    p.reopened = 0;
                }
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
                // Tocar una parada la despierta, también en el Lienzo.
                if method.starts_with("Input.") && self.pages.get(&id).is_some_and(|p| p.shared.state().dozing.is_some()) {
                    self.show(id, true);
                }
                self.page_call(id, &method, params, move |_, r| reply(r));
                if method.starts_with("Input.") {
                    self.touch(id);
                }
            }
            Msg::Shot(id, document, params, reply) => {
                let then: Then = Box::new(move |e, r| reply(if e.still_in(id, &document) { r } else { Err(MOVED.into()) }));
                self.capture(id, params, then);
            }
            Msg::Guard(id, n, tx, ready) => {
                self.lift(id);
                let Some(p) = self.pages.get_mut(&id).filter(|p| !p.session.is_empty()) else { return };
                let session = p.session.clone();
                p.guard = Some(Guarded { n, tx, paused: vec![], windows: vec![], forms: Default::default() });
                if p.html.is_some() {
                    // De una maqueta no sale nada, con barrera o sin ella.
                    let _ = ready.send(());
                    return;
                }
                // Una ventana nueva es otra pestaña: el navegador la deja esperando hasta que también se le ponga la barrera.
                self.auto_attach(true);
                self.send(&session, "Fetch.enable", stop_documents(), Some(Box::new(move |_, r| {
                    if r.is_ok() {
                        let _ = ready.send(());
                    }
                })));
            }
            Msg::Unguard(id, n) => {
                if self.pages.get(&id).and_then(|p| p.guard.as_ref()).is_some_and(|g| n.is_none_or(|n| n == g.n)) {
                    self.lift(id);
                }
            }
            Msg::Depart(id, session, request, go) => {
                let Some(g) = self.pages.get_mut(&id).and_then(|p| p.guard.as_mut()) else { return };
                let Some(i) = g.paused.iter().position(|(s, r)| *s == session && *r == request) else { return };
                g.paused.remove(i);
                self.depart(&session, &request, go);
            }
            Msg::Act(id, document, mut list, reply) => {
                let Some((last, params)) = list.pop().filter(|_| self.still_in(id, &document)) else { return reply(Err(MOVED.into())) };
                for (method, params) in list {
                    self.page_send(id, method, params);
                }
                self.page_call(id, last, params, move |_, r| reply(r));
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

    fn auto_attach(&mut self, on: bool) {
        self.send("", "Target.setAutoAttach", json!({ "autoAttach": on, "waitForDebuggerOnStart": on, "flatten": true, "filter": [{ "type": "page" }] }), None);
    }

    fn depart(&mut self, session: &str, request: &str, go: bool) {
        let (method, mut params) = (if go { "Fetch.continueRequest" } else { "Fetch.failRequest" }, json!({ "requestId": request }));
        if !go {
            params["errorReason"] = "Aborted".into();
        }
        self.send(session, method, params, None);
    }

    /// Quita la barrera de `id`. Lo parado se cancela: quitarla sin más lo dejaría salir.
    fn lift(&mut self, id: u64) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        let (Some(g), session) = (p.guard.take(), p.session.clone()) else { return };
        if p.html.is_some() {
            return;
        }
        for (session, request) in g.paused {
            self.depart(&session, &request, false);
        }
        for (_, target) in g.windows {
            self.send("", "Target.closeTarget", json!({ "targetId": target }), None);
        }
        self.send(&session, "Fetch.disable", json!({}), None);
        if !self.pages.values().any(|p| p.guard.is_some()) {
            self.auto_attach(false);
        }
    }

    /// La página `id` sigue en `document` (vacío: en cualquiera).
    fn still_in(&self, id: u64, document: &str) -> bool {
        document.is_empty() || self.pages.get(&id).is_some_and(|p| p.arusty.as_deref() == Some(document))
    }

    fn show(&mut self, id: u64, on: bool) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        let was = std::mem::replace(&mut p.shown, on);
        if on && p.html.is_some() {
            p.reopened = if was { p.reopened } else { 0 };
            p.touched = Instant::now();
            p.shared.state().dozing = None;
        }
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
            self.freeze(id, !on);
            self.cast(id);
        }
        self.count_idle();
    }

    /// Una maqueta oculta no ejecuta nada, tampoco sus temporizadores. Lo que gasta se mira a la vista y, al esconderla, hasta ver que
    /// de verdad ha parado: Chrome dice que la congela aunque esté en un bucle sin fin.
    fn freeze(&mut self, id: u64, on: bool) {
        let Some(p) = self.pages.get_mut(&id).filter(|p| p.html.is_some()) else { return };
        p.meter = Some(Meter { next: Instant::now(), last: None, over: 0 });
        self.page_send(id, "Page.setWebLifecycleState", json!({ "state": if on { "frozen" } else { "active" } }));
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
        self.caging = None;
        self.waiting.clear();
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
        self.strangers.clear();
        for p in self.pages.values_mut() {
            p.reset();
            // La que se cerró por gastar de más sigue contándolo aunque después se cierre el navegador.
            let keep = *phase == Phase::Asleep && p.html.is_some() && matches!(p.shared.state().phase, Phase::Down(_));
            if !keep {
                p.shared.update(|s| s.phase = phase.clone());
            }
        }
        for (_, (_, then)) in std::mem::take(&mut self.pending) {
            then(self, Err("el navegador se ha cerrado".into()));
        }
    }

    /// Cierra la pestaña de `id`, que se ha caído o no contesta. Lo que esperaba respuesta falla: Chrome no la da siempre.
    fn drop_tab(&mut self, id: u64) {
        self.caged(id);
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
        let open = self.pages.values().filter(|p| p.html.is_some() && !p.target.is_empty()).count();
        let Some(p) = self.pages.get_mut(&id) else { return };
        if p.html.is_some() && open >= SEALED_MAX {
            return p.shared.update(|s| s.phase = Phase::Down("Hay demasiadas maquetas abiertas a la vez.".into()));
        }
        let sealed = p.html.is_some();
        if sealed && self.caging.is_some() {
            if !self.waiting.contains(&id) {
                self.waiting.push_back(id);
            }
            return;
        }
        // Hasta saber cuál es, para no pedirla dos veces.
        p.target = "…".into();
        if sealed {
            self.caging = Some(id);
            p.life += 1;
            let life = p.life;
            self.processes(move |e, all| {
                if let Some(p) = e.pages.get_mut(&id).filter(|p| p.life == life) {
                    p.others = all;
                }
            });
        }
        let Some(p) = self.pages.get_mut(&id) else { return };
        let copy = p.boot.is_some();
        if p.reach != Reach::Shared {
            let mut own = json!({ "disposeOnDetach": true });
            if matches!(p.reach, Reach::Offline | Reach::Sealed) {
                own["proxyServer"] = NOWHERE.into();
                own["proxyBypassList"] = if p.reach == Reach::Sealed { "<-loopback>" } else { HERE }.into();
            }
            self.send("", "Target.createBrowserContext", own, Some(Box::new(move |e, r| {
                let context = r.ok().and_then(|v| v["browserContextId"].as_str().map(String::from));
                // Sin contexto propio no se abre: compartiría las cookies de las demás.
                let Some(c) = context else { return e.page_failed(id) };
                e.send("", "Browser.setDownloadBehavior", json!({ "behavior": "deny", "browserContextId": c }), None);
                if let Some(p) = e.pages.get_mut(&id) {
                    p.context = Some(c.clone());
                }
                if !copy {
                    return e.create_target(id);
                }
                e.send("", "Storage.getCookies", json!({}), Some(Box::new(move |e, r| {
                    let list = local_cookies(r.unwrap_or_default());
                    e.send("", "Storage.setCookies", json!({ "cookies": list, "browserContextId": c }), Some(Box::new(move |e, _| e.create_target(id))));
                })));
            })));
        } else {
            self.create_target(id);
        }
    }

    /// Una maqueta que se recarga o navega se cierra y se abre por el mismo camino que la primera vez: así se sabe siempre su proceso.
    /// Con `why`, se para si no deja de hacerlo.
    fn reopen(&mut self, id: u64, why: &str) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        if p.reopened >= REOPEN_MAX {
            return self.kill(id, why);
        }
        p.reopened += 1;
        self.leave(id);
        self.create(id);
    }

    /// Cierra la pestaña de una maqueta con su contexto.
    fn leave(&mut self, id: u64) {
        let context = self.pages.get_mut(&id).and_then(|p| {
            // Vuelve a lo suyo, no a donde se haya ido.
            p.url = SEALED_URL.into();
            p.context.take()
        });
        self.drop_tab(id);
        if let Some(c) = context {
            self.send("", "Target.disposeBrowserContext", json!({ "browserContextId": c }), None);
        }
    }

    /// Los procesos que pintan páginas ahora.
    fn processes(&mut self, then: impl FnOnce(&mut Engine, HashSet<u32>) + Send + 'static) {
        self.send("", "SystemInfo.getProcessInfo", json!({}), Some(Box::new(move |e, r| {
            let v = r.unwrap_or_default();
            #[cfg(test)]
            let v = if NO_PIDS.load(Ordering::Relaxed) { Value::Null } else { v };
            let all = v["processInfo"].as_array().into_iter().flatten().filter(|p| p["type"] == "renderer").filter_map(|p| p["id"].as_u64()?.try_into().ok());
            then(e, all.collect());
        })));
    }

    /// La maqueta `id` ya tiene su proceso, o ya no se abre: le toca a la siguiente que siga a la vista.
    fn caged(&mut self, id: u64) {
        self.waiting.retain(|w| *w != id);
        if self.caging.take_if(|c| *c == id).is_none() {
            return;
        }
        while let Some(next) = self.waiting.pop_front() {
            if self.pages.get(&next).is_some_and(|p| p.shown && p.target.is_empty()) {
                return self.create(next);
            }
        }
    }

    fn create_target(&mut self, id: u64) {
        let Some(p) = self.pages.get(&id) else { return };
        let mut params = json!({ "url": "about:blank", "newWindow": true });
        if let Some(c) = &p.context {
            params["browserContextId"] = c.as_str().into();
        }
        self.creating += 1;
        self.send("", "Target.createTarget", params, Some(Box::new(move |e, r| {
            e.creating -= 1;
            if let (Some(t), Some(p)) = (r.as_ref().ok().and_then(|v| v["targetId"].as_str()), e.pages.get_mut(&id)) {
                p.target = t.into();
            }
            e.sort_strangers();
            let Some(target) = r.ok().and_then(|v| v["targetId"].as_str().map(String::from)) else { return e.page_failed(id) };
            let Some(p) = e.pages.get_mut(&id) else {
                // Se soltó mientras se abría.
                e.closed.insert(target.clone());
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
        self.caged(id);
        if let Some(p) = self.pages.get_mut(&id).filter(|_| self.proc.is_some()) {
            p.target.clear();
            p.shared.update(|s| s.phase = Phase::Down("El navegador no ha podido abrir la página.".into()));
        }
    }

    fn attached(&mut self, id: u64, session: &str) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        p.session = session.into();
        let target = p.target.clone();
        if p.html.is_some() {
            self.page_send(id, "Fetch.enable", json!({ "patterns": [{ "urlPattern": "*" }] }));
            self.page_send(id, "Performance.enable", json!({}));
            self.page_send(id, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": NO_WEBRTC }));
        }
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Runtime.addBinding", json!({ "name": "arusty", "executionContextName": "arusty" })),
            ("Runtime.enable", json!({})),
            ("Log.enable", json!({})),
            // Solo para saber quién inicia cada navegación: sin guardar el contenido de nada.
            ("Network.enable", json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0, "maxPostDataSize": 0 })),
            ("Inspector.enable", json!({})),
            // Un inicio de sesión con huella o llave abriría un diálogo que nadie ve. Sin nada con que contestar, la web dice que no.
            ("WebAuthn.enable", json!({ "enableUI": false })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": NO_SCREEN })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": PAGE_JS, "worldName": "arusty" })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": format!("globalThis.arustyLook = {INSPECT_JS}"), "worldName": "arusty" })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": TOUCH_JS, "worldName": "arusty" })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": HANDS_JS, "worldName": "arusty" })),
            // Un `<input type=file>` abriría un diálogo que nadie ve.
            ("Page.setInterceptFileChooserDialog", json!({ "enabled": true })),
            // Sin esto, solo la última página abierta cree tener el foco.
            ("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })),
        ] {
            self.page_send(id, method, params);
        }
        if let Some(boot) = self.pages.get(&id).and_then(|p| p.boot.clone()) {
            self.page_send(id, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": boot }));
            self.page_send(id, "Fetch.enable", json!({ "patterns": [{ "resourceType": "Document" }] }));
            self.page_send(id, "Emulation.setEmulatedMedia", json!({ "features": [{ "name": "prefers-reduced-motion", "value": "reduce" }] }));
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
            let hide = e.pages.get(&id).is_some_and(|p| !p.shown);
            e.freeze(id, hide);
        })));
        self.look(id);
        // Navegar cambia de proceso la página: lo que aún no hubiera contestado (los guiones de Arusty) se perdería.
        self.send(session, "Runtime.evaluate", json!({ "expression": "0" }), Some(Box::new(move |e, _| {
            let Some(p) = e.pages.get_mut(&id) else { return };
            p.ready = true;
            let again = p.again();
            p.shared.update(|s| {
                s.phase = Phase::Ready;
                s.asks = again.is_none();
                s.loading &= again.is_some();
            });
            if again.is_some() {
                p.cause = again;
                e.go(id);
            }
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
        // De una copia solo interesan las capturas.
        if p.boot.is_some() {
            return;
        }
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
        } else if method == "Fetch.requestPaused" {
            self.window_leaves(&session, &params);
        }
    }

    /// Una ventana que ha abierto la página con la barrera puesta pide su dirección. No sale: se cierra, y es la propia página la que va
    /// ahí, donde se para y se decide. Un formulario no se puede repetir en otra pestaña: se cancela.
    fn window_leaves(&mut self, session: &str, v: &Value) {
        self.depart(session, v["requestId"].as_str().unwrap_or_default(), false);
        let found = self.pages.iter_mut().find_map(|(id, p)| {
            let g = p.guard.as_mut()?;
            let i = g.windows.iter().position(|(s, _)| s == session)?;
            Some((*id, g.windows.remove(i).1))
        });
        let Some((id, target)) = found else { return };
        self.send("", "Target.closeTarget", json!({ "targetId": target }), None);
        let (url, get) = (v["request"]["url"].as_str().unwrap_or_default().to_string(), v["request"]["method"] == "GET");
        self.bring_popup(id, get.then_some(url));
    }

    /// Una pestaña que abre la página (`target=_blank`, `window.open`) se cierra, y su dirección se ve aquí. Navega la propia
    /// página, no `Page.navigate`: para el navegador, eso sería el usuario escribiendo la dirección, y una web de fuera podría
    /// pedir algo a un servidor local con las cookies `SameSite=Strict` del usuario.
    fn browser_event(&mut self, method: &str, v: &Value) {
        let (info, opener) = (&v["targetInfo"], v["targetInfo"]["openerId"].as_str().unwrap_or_default());
        if self.creating == 0 && info["type"] == "page" && opener.is_empty() && !self.pages.values().any(|p| p.target == "…" || info["targetId"] == p.target.as_str()) {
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
        let id = self.pages.iter().find(|(_, p)| !opener.is_empty() && p.target == opener).map(|(id, _)| *id);
        let guarded = id.and_then(|id| self.pages.get_mut(&id)).and_then(|p| p.guard.as_mut());
        match (method, guarded) {
            // Con la barrera, la ventana espera: se le pone también y se la deja pedir su dirección (`window_leaves`).
            ("Target.attachedToTarget", Some(g)) => {
                let (session, target) = (text(&v["sessionId"], 100), text(&info["targetId"], 100));
                if g.windows.iter().any(|(_, t)| *t == target) {
                    return;
                }
                g.windows.push((session.clone(), target));
                self.send(&session, "Fetch.enable", stop_documents(), None);
                self.send(&session, "Runtime.runIfWaitingForDebugger", json!({}), None);
            }
            ("Target.attachedToTarget", None) if v["waitingForDebugger"] == true => {
                let (session, target) = (text(&v["sessionId"], 100), text(&info["targetId"], 100));
                if id.is_some() || self.pages.values().any(|p| p.target == target) {
                    self.send(&session, "Runtime.runIfWaitingForDebugger", json!({}), None);
                } else {
                    // Puede ser una pestaña que se está abriendo aquí, si aún no se sabe cuál es.
                    self.strangers.push((session, target));
                    self.sort_strangers();
                }
            }
            ("Target.targetCreated", None) => {
                let Some(id) = id else { return };
                self.send("", "Target.closeTarget", json!({ "targetId": info["targetId"] }), None);
                let url = self.pages.get(&id).and_then(|p| Some(p.popup.as_ref()?.url.clone()));
                self.bring_popup(id, url);
            }
            _ => {}
        }
    }

    /// Con la barrera puesta, una pestaña nueva que nadie de aquí ha pedido se cierra sin dejarla empezar.
    fn sort_strangers(&mut self) {
        for (session, target) in std::mem::take(&mut self.strangers) {
            if self.pages.values().any(|p| p.target == target) {
                self.send(&session, "Runtime.runIfWaitingForDebugger", json!({}), None);
            } else if self.creating > 0 {
                self.strangers.push((session, target));
            } else {
                self.send("", "Target.closeTarget", json!({ "targetId": target }), None);
            }
        }
    }

    /// La ventana que pidió la página se ve en ella misma. `None`: no se puede.
    fn bring_popup(&mut self, id: u64, url: Option<String>) {
        let Some(p) = self.pages.get_mut(&id) else { return };
        // Si la página ha navegado desde que la pidió, ya no está aquí.
        let Some(asked) = p.popup.take() else { return };
        let url = url.and_then(|u| allowed(&u)).filter(|u| !u.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")));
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
                p.moved = Instant::now();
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
                let request = text(&v["frame"]["loaderId"], 100);
                let trip = p.trips.remove(&request).unwrap_or_default();
                p.trips.clear();
                let (was, same) = { let s = shared.state(); (s.chosen, origin_of(&s.url) == origin_of(&url)) };
                let came = Came { url: url.clone(), cause: p.cause.take(), was, same, known: p.own.get(&url).copied(), failed: failed.is_some(), request, trip };
                let by_form = came.cause == Some(Cause::Page(true)) || came.trip.posted;
                p.came = Some(came);
                let caged = p.html.is_some() && url != "about:blank";
                if caged && self.caging != Some(id) {
                    // Se ha ido a otro sitio (un `blob:` suyo): puede ser otro proceso.
                    return self.reopen(id, "No paraba de recargarse.");
                }
                shared.update(|s| {
                    s.by_form = by_form;
                    if url != "about:blank" {
                        s.url = url;
                    }
                    s.title.clear();
                    s.console.clear();
                    s.cursor.clear();
                    s.menu = None;
                    s.error = failed.map(|_| s.error.take().unwrap_or_else(|| "net::ERR_FAILED".into()));
                });
                p.trust();
                if caged {
                    // Ya está en su proceso. Si sale más de uno, cuentan todos.
                    let life = p.life;
                    self.processes(move |e, all| {
                        let Some(p) = e.pages.get_mut(&id).filter(|p| p.life == life && e.caging == Some(id)) else { return };
                        p.pids = all.difference(&p.others).copied().collect();
                        if p.pids.is_empty() {
                            // Un intento más; si no, no corre.
                            p.reopened = p.reopened.max(REOPEN_MAX - 1);
                            return e.reopen(id, UNMEASURED);
                        }
                        e.caged(id);
                    });
                }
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
            "Network.requestWillBeSent" if v["type"] == "Document" && v["frameId"] == p.target.as_str() => {
                let (from, to) = (v["redirectResponse"]["url"].as_str(), v["request"]["url"].as_str().unwrap_or_default());
                let t = p.trips.entry(text(&v["requestId"], 100)).or_default();
                t.steps += 1;
                t.posted |= v["request"]["method"] != "GET";
                t.crossed |= from.is_some_and(|f| origin_of(f) != origin_of(to));
            }
            // Llega aparte, y a veces antes. Lo escribe el navegador: la página no lo puede fingir.
            "Network.requestWillBeSentExtraInfo" => {
                let head = |k: &str| v["headers"].as_object().into_iter().flatten().find(|(n, _)| n.eq_ignore_ascii_case(k)).and_then(|(_, v)| v.as_str());
                if head("sec-fetch-dest") == Some("document") && p.trips.len() < 50 {
                    let foreign = !matches!(head("sec-fetch-site"), Some("none" | "same-origin"));
                    let request = text(&v["requestId"], 100);
                    let late = p.came.as_mut().filter(|c| c.request == request).map(|c| &mut c.trip);
                    let here = late.is_some();
                    let t = match late {
                        Some(t) => t,
                        None => p.trips.entry(request).or_default(),
                    };
                    t.told += 1;
                    t.foreign |= foreign;
                    if here {
                        p.trust();
                    }
                }
            }
            // Una copia pide páginas con GET, y ella misma no se va a otra web.
            "Fetch.requestPaused" if p.boot.is_some() => {
                let (request, main) = (&v["request"], v["frameId"] == p.target.as_str());
                let ok = request["method"] == "GET" && (!main || is_local(request["url"].as_str().unwrap_or_default()));
                let id_of = v["requestId"].clone();
                if ok {
                    self.page_send(id, "Fetch.continueRequest", json!({ "requestId": id_of }));
                } else {
                    self.page_send(id, "Fetch.failRequest", json!({ "requestId": id_of, "errorReason": "BlockedByClient" }));
                }
            }
            "Page.windowOpen" => {
                p.popup = p.arusty.clone().map(|document| Popup { url: text(&v["url"], URL_MAX), document, origin: p.origin.clone() });
            }
            "Page.frameRequestedNavigation" => {
                let form = v["reason"].as_str().is_some_and(|r| r.starts_with("formSubmission"));
                // Una recarga que pide la página deja las cosas como estaban.
                if v["frameId"] == p.target.as_str() && v["reason"] != "reload" {
                    p.cause = Some(Cause::Page(form));
                }
                if let Some(g) = p.guard.as_mut() {
                    let frame = text(&v["frameId"], 100);
                    if form { g.forms.insert(frame) } else { g.forms.remove(&frame) };
                }
            }
            "Fetch.requestPaused" if p.html.is_some() => self.sealed_request(id, v),
            "Fetch.requestPaused" => {
                let (request, frame) = (text(&v["requestId"], 200), v["frameId"] != p.target.as_str());
                let session = p.session.clone();
                let Some(g) = p.guard.as_mut() else { return self.depart(&session, &request, false) };
                g.paused.push((session.clone(), request.clone()));
                // La dirección, entera: con un trozo no se puede decidir. Quien la enseña, la recorta.
                let (url, key) = (take(&mut v["request"]["url"]), request.clone());
                let form = v["request"]["method"] != "GET" || v["frameId"].as_str().is_some_and(|f| g.forms.contains(f));
                let redirect = v["redirectedRequestId"].is_string() && v["request"]["method"] == "GET";
                let answer = Box::new(move |go| tell(Msg::Depart(id, session, key, go)));
                if g.tx.send(Departure { url, frame, form, redirect, answer }).is_err() {
                    let session = p.session.clone();
                    self.on(Msg::Depart(id, session, request, false));
                }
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
                let ours = p.html.is_some() && v["entry"]["text"].as_str().is_some_and(|t| t.contains("directive 'webrtc'"));
                if let Some((text, place)) = console_error(method, v).filter(|_| !ours) {
                    shared.update(|s| note_error(&mut s.console, text, place));
                }
            }
        }
    }

    /// Lo que pide una maqueta: su documento lo contesta Arusty y lo demás se cancela.
    fn sealed_request(&mut self, id: u64, v: &Value) {
        let Some((session, html)) = self.pages.get(&id).and_then(|p| Some((p.session.clone(), p.html.clone()?))) else { return };
        let request = text(&v["requestId"], 200);
        let own = v["request"]["url"] == SEALED_URL && v["request"]["method"] == "GET" && v["resourceType"] == "Document" && self.pages.get(&id).is_some_and(|p| v["frameId"] == p.target.as_str());
        let again = own && self.pages.get_mut(&id).is_some_and(|p| std::mem::replace(&mut p.served, true));
        if !own || again {
            self.depart(&session, &request, false);
            if again {
                self.reopen(id, "No paraba de recargarse.");
            }
            return;
        }
        use base64::Engine as _;
        let header = |n: &str, v: &str| json!({ "name": n, "value": v });
        let headers = [
            header("Content-Type", "text/html; charset=utf-8"),
            #[cfg(test)]
            header("Content-Security-Policy", if NO_CSP.load(Ordering::Relaxed) { "sandbox allow-scripts allow-forms" } else { SEALED_CSP }),
            #[cfg(not(test))]
            header("Content-Security-Policy", SEALED_CSP),
            header("Permissions-Policy", SEALED_PERMISSIONS),
            header("Referrer-Policy", "no-referrer"),
            // Que ni siquiera se pregunte por un nombre.
            header("X-DNS-Prefetch-Control", "off"),
            header("Cache-Control", "no-store"),
        ];
        let body = base64::engine::general_purpose::STANDARD.encode(html.as_bytes());
        self.send(&session, "Fetch.fulfillRequest", json!({ "requestId": request, "responseCode": 200, "responseHeaders": headers, "body": body }), None);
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

/// Que se paren las peticiones de documento, antes de salir. Cada salto de una redirección es una.
fn stop_documents() -> Value {
    json!({ "patterns": [{ "resourceType": "Document", "requestStage": "Request" }] })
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
        (self.window, self.context, self.main, self.arusty, self.popup, self.still_at, self.guard) = (None, None, None, None, None, None, None);
        self.meter = None;
        self.pids.clear();
        self.served = false;
        self.acks.clear();
        self.trips.clear();
        self.came = None;
        // Lo que iba a hacer la página ya no va; lo que ha pedido el usuario o Claude, sí.
        self.cause.take_if(|c| matches!(c, Cause::Page(_)));
        self.shared.update(|s| {
            (s.loading, s.dialog, s.menu, s.stuck, s.dozing) = (true, None, None, false, None);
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

/// De las cookies del navegador, las de los servidores de este equipo, como las quiere `Storage.setCookies`.
fn local_cookies(mut v: Value) -> Vec<Value> {
    let Value::Array(list) = v["cookies"].take() else { return vec![] };
    let ours = list.into_iter().filter(|c| is_local_host(c["domain"].as_str().unwrap_or_default().trim_start_matches('.')));
    ours.map(|mut c| {
        // Una de sesión trae `expires: -1`, que al ponerla sería una caducada.
        if c["session"] == true && let Some(o) = c.as_object_mut() {
            o.remove("expires");
        }
        c
    }).collect()
}

pub fn bytes(b64: &str) -> Result<Vec<u8>, String> {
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

/// Letras de un dominio en pantalla.
pub const SITE_MAX: usize = 40;

/// Quién habla en `url`, para enseñarlo. Uno muy largo se corta por la izquierda: de quién es el dominio lo dice su final.
pub fn site(url: &str) -> String {
    if url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
        return "Un fichero de tu equipo".into();
    }
    let web = url.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("http"));
    let name = crate::lienzo_marks::clean(host(url).filter(|_| web).unwrap_or_default(), URL_MAX);
    match name.chars().count() {
        0 => "Una página sin dirección".into(),
        n if n > SITE_MAX => format!("…{}", name.chars().skip(n - SITE_MAX).collect::<String>()),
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

/// Se puede probar con el navegador de verdad: hay uno, y no es el CI, donde arrancarlo depende de la máquina. Las pruebas comparten
/// navegador y van de una en una: quien tiene el turno lo suelta al acabar.
#[cfg(all(test, unix))]
pub fn testable() -> Option<MutexGuard<'static, ()>> {
    static TURN: Mutex<()> = Mutex::new(());
    (browser().is_some() && std::env::var_os("GITHUB_ACTIONS").is_none()).then(|| TURN.lock().unwrap_or_else(|e| e.into_inner()))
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

/// Una dirección que no es la de ninguna web del usuario, con un puerto al que Chrome se niega a ir: lo que se le pide no sale.
const NOBODY: &str = "http://127.0.0.2:1";
/// Pruebas: el fichero donde Chrome apunta todo lo que hace en la red.
#[cfg(test)]
static NET_LOG: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Apaga en las preferencias del perfil lo que Chrome consulta a Google por su cuenta y no tiene bandera.
fn quiet(profile: &Path) -> std::io::Result<()> {
    let file = profile.join("Default").join("Preferences");
    let old = match std::fs::read(&file) {
        // Un perfil nuevo. Con cualquier otro fallo (en Windows, otro programa lo tiene cogido) no se sigue: se perdería lo que hay.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        r => r?,
    };
    let mut all: Value = serde_json::from_slice(&old).unwrap_or_default();
    let before = all.clone();
    let object = |v: &mut Value| if !v.is_object() { *v = json!({}) };
    for (group, key, value) in [
        // Al entrar en una web, si esa contraseña se ha filtrado: manda su huella y la del usuario.
        ("profile", "password_manager_leak_detection", json!(false)),
        // Con una dirección que no existe o un certificado malo, si hay red.
        ("alternate_error_pages", "enabled", json!(false)),
        // El diccionario del corrector, que baja al escribir en un campo. Sin vaciar `dictionary`, elige otra vez el del idioma.
        ("spellcheck", "dictionaries", json!([])),
        ("spellcheck", "dictionary", json!("")),
    ] {
        object(&mut all);
        object(&mut all[group]);
        all[group][key] = value;
    }
    if all == before {
        return Ok(());
    }
    std::fs::create_dir_all(profile.join("Default"))?;
    // De una vez: a medias, el navegador tiraría todos los ajustes. Y si es un enlace, no se escribe al otro lado.
    let new = file.with_extension("nuevo");
    std::fs::write(&new, all.to_string())?;
    std::fs::rename(new, file)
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
    cmd.args(["--disable-extensions", "--disable-default-apps", "--disable-component-extensions-with-background-pages", "--disable-features=Translate,MediaRouter,OptimizationHints,WebPayments,AutofillServerCommunication,NetworkTimeServiceQuerying,PreconnectToSearch,SafeBrowsingHashPrefixRealTimeLookups,DnsOverHttpsUpgrade"]);
    // Ni hablar con Google. Las cuentas y la búsqueda las pide a estas direcciones; una web que use Google va a Google, como siempre.
    cmd.arg(format!("--gaia-url={NOBODY}")).arg(format!("--google-base-url={NOBODY}/"));
    quiet(&profile).map_err(|e| std::io::Error::other(format!("sus ajustes no se pueden leer o escribir en {}: {e}", profile.display())))?;
    #[cfg(test)]
    cmd.args(NET_LOG.lock().unwrap().iter().map(|f| format!("--log-net-log={}", f.display())));
    // WebRTC no pasa por el proxy de una página sin internet: sin UDP directo, no sale por ahí ni desde un marco de otro sitio.
    // El nombre con `force-` es el de los Chrome de antes: el 159 no lo reconoce.
    cmd.args(["--webrtc-ip-handling-policy=disable_non_proxied_udp", "--force-webrtc-ip-handling-policy=disable_non_proxied_udp"]);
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

#[cfg(all(test, unix))]
#[path = "sealed_tests.rs"]
mod sealed_tests;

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

    /// Los ajustes que ya había se quedan, también si no se pueden leer; un fichero roto se rehace y lo que hay detrás de un enlace no se
    /// toca.
    #[test]
    fn los_ajustes_del_navegador_no_pierden_lo_que_habia() {
        let dir = std::env::temp_dir().join(format!("arusty-ajustes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("Default/Preferences");
        let read = || serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap();
        let off = |v: &Value| v["profile"]["password_manager_leak_detection"] == json!(false) && v["alternate_error_pages"]["enabled"] == json!(false);
        quiet(&dir).unwrap();
        assert!(off(&read()), "con un perfil nuevo");
        std::fs::write(&file, r#"{"profile":{"name":"Ana","password_manager_leak_detection":true},"spellcheck":3}"#).unwrap();
        quiet(&dir).unwrap();
        assert!(off(&read()) && read()["profile"]["name"] == "Ana", "{}", read());
        std::fs::write(&file, r#"{"profile":{"na"#).unwrap();
        quiet(&dir).unwrap();
        assert!(off(&read()), "a medio escribir");
        #[cfg(unix)]
        {
            let other = dir.join("ajeno.txt");
            std::fs::write(&other, "del usuario").unwrap();
            std::fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(&other, &file).unwrap();
            quiet(&dir).unwrap();
            assert!(off(&read()) && std::fs::read_to_string(&other).unwrap() == "del usuario");
        }
        // Si no se puede leer (aquí, porque es una carpeta), no se escribe nada: se perdería lo que hay.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(quiet(&dir).is_err() && !file.with_extension("nuevo").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Chrome habla con Google por su cuenta: al arrancar, al escribir en un campo, al entrar con una contraseña y con una dirección que no
    /// existe. Aquí no. Se mira en su registro de red, que apunta cada intento: vale sin internet.
    #[cfg(unix)]
    #[test]
    fn el_navegador_no_llama_a_nadie_por_su_cuenta() {
        let Some(_turn) = testable() else { return };
        // Con un perfil nuevo, que es cuando más pide.
        quit();
        let (profile, lock) = profile_dir(&std::env::temp_dir().join("arusty-lienzo-test")).unwrap();
        std::fs::remove_dir_all(&profile).unwrap();
        drop(lock);
        let file = std::env::temp_dir().join(format!("arusty-red-{}.json", std::process::id()));
        *NET_LOG.lock().unwrap() = Some(file.clone());
        let (port, _) = server(|_| "<title>casa</title><style>body{margin:0}input,button,textarea{display:block;height:40px;box-sizing:border-box}</style><script>if (location.pathname === '/') document.write('<form action=/dentro method=post><input name=usuario autocomplete=username><input name=clave type=password autocomplete=current-password><button>Entrar</button></form><textarea></textarea>')</script><p>hola".into());
        let page = Page::open(&format!("http://localhost:{port}/"), View { w: 400, h: 300, density: 1.0, mobile: false }, false, || {});
        page.show(true);
        wait("la web", || { let s = page.state(); (s.title == "casa" && !s.loading && !s.document.is_empty()).then_some(()) });
        for (y, text) in [(140.0, "una prueva"), (20.0, "ana"), (60.0, "secreto-1234")] {
            click_at(&page, y, "left");
            for c in text.chars().map(String::from) {
                page.send("Input.dispatchKeyEvent", json!({ "type": "keyDown", "text": c, "key": c }));
                page.send("Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": c }));
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        click_at(&page, 100.0, "left");
        wait("entrar", || page.state().url.ends_with("/dentro").then_some(()));
        std::thread::sleep(Duration::from_secs(2));
        page.go("http://arusty-prueba.invalid/");
        wait("que no existe", || page.state().error.clone());
        std::thread::sleep(Duration::from_secs(3));
        drop(page);
        *NET_LOG.lock().unwrap() = None;
        quit();
        let log = wait("el registro entero", || std::fs::read_to_string(&file).ok().filter(|t| t.contains("\"polledData\":")));
        // Los nombres que ha buscado y las direcciones que ha pedido.
        let mut seen: Vec<&str> = ["\"host\":\"", "\"url\":\""].iter().flat_map(|k| log.split(k).skip(1)).filter_map(|t| t.split('"').next()).collect();
        seen.sort_unstable();
        seen.dedup();
        assert!(seen.contains(&format!("http://localhost:{port}/dentro").as_str()) && seen.contains(&"http://arusty-prueba.invalid"), "el registro no dice lo que hace: {seen:#?}");
        seen.retain(|t| !["localhost", "127.0.0.", "arusty-prueba.invalid"].iter().any(|k| t.split("://").last().unwrap_or_default().starts_with(k)));
        assert!(seen.is_empty(), "Chrome ha llamado a {seen:#?}");
        let _ = std::fs::remove_file(file);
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

    /// Una página que se cierra cuando su pestaña aún se está abriendo (unas versiones que se descartan enseguida) no es una ventana ajena.
    #[cfg(unix)]
    #[test]
    fn cerrar_antes_de_que_se_abra_no_da_un_aviso() {
        let Some(_turn) = testable() else { return };
        let (port, _) = server(|_| "<title>casa</title>".into());
        let view = View { w: 400, h: 300, density: 1.0, mobile: false };
        let page = Page::open(&format!("http://localhost:{port}/"), view, false, || {});
        page.show(true);
        wait("la primera", || (page.state().title == "casa").then_some(()));
        for ms in [0, 5, 15, 30, 60] {
            let other = Page::open("about:blank", view, true, || {});
            other.show(true);
            std::thread::sleep(Duration::from_millis(ms));
            drop(other);
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(page.state().notice.as_ref().map(|n| n.0.clone()), None, "{ms} ms");
        }
    }

    /// Con la barrera puesta, lo que abre Arusty arranca y una pestaña de la que no sabe nada se cierra. Las que abre una página, que
    /// además esperan sin pedir nada, están en `lienzo_hands_tests.rs`.
    #[cfg(unix)]
    #[test]
    fn con_la_barrera_una_pestana_sin_dueno_se_cierra() {
        let Some(_turn) = testable() else { return };
        let (port, asked) = server(|_| "<title>casa</title>".into());
        let view = View { w: 400, h: 300, density: 1.0, mobile: false };
        let page = Page::open(&format!("http://localhost:{port}/"), view, false, || {});
        page.show(true);
        wait("la primera", || (page.state().title == "casa" && !page.state().loading).then_some(()));
        let guard = page.guard().unwrap();
        let (tx, rx) = channel();
        page.call("Target.createTarget", json!({ "url": "about:blank" }), Box::new(move |r| drop(tx.send(r))));
        let stranger = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap()["targetId"].clone();
        let other = Page::open(&format!("http://localhost:{port}/otra"), view, true, || {});
        other.show(true);
        wait("la que abre Arusty", || (other.state().title == "casa").then_some(()));
        wait("que se cierre", || {
            let (tx, rx) = channel();
            page.call("Target.getTargets", json!({}), Box::new(move |r| drop(tx.send(r))));
            let list = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap()["targetInfos"].as_array().unwrap().clone();
            assert!(!list.is_empty());
            (!list.iter().any(|t| t["targetId"] == stranger)).then_some(())
        });
        drop(guard);
        page.go(&format!("http://localhost:{port}/fin"));
        wait("lo del usuario", || asked.lock().unwrap().iter().any(|r| r.contains("/fin")).then_some(()));
    }

    /// `abrir` de Claude no cuenta como elegida por el usuario, tampoco si es lo primero que se ve; dentro de la web del usuario, sigue
    /// siendo suya, como un enlace.
    #[cfg(unix)]
    #[test]
    fn lo_que_abre_claude_no_lo_ha_elegido_el_usuario() {
        let Some(_turn) = testable() else { return };
        let web = |_: u16| "<title>una</title><a id=a href=/enlace>a</a>".to_string();
        let ((mine, _), (other, _)) = (server(web), server(web));
        let (home, away) = (format!("http://localhost:{mine}"), format!("http://127.0.0.1:{other}"));
        let page = Page::open(&format!("{home}/uno"), View { w: 400, h: 300, density: 1.0, mobile: false }, false, || {});
        page.go_for_claude(&format!("{home}/uno"));
        page.show(true);
        let at = |path: &str| {
            wait(path, || { let s = page.state(); (s.url.ends_with(path) && !s.loading && !s.document.is_empty()).then_some(()) });
            // Lo que cuenta la red puede llegar después que el documento.
            std::thread::sleep(Duration::from_millis(200));
            page.state().chosen
        };
        let click = || page.send("Runtime.evaluate", json!({ "expression": "document.querySelector('#a').click()" }));
        assert_eq!(at("/uno"), Chosen::Claude, "lo primero lo abrió Claude");
        page.go(&format!("{home}/dos"));
        assert_eq!(at("/dos"), Chosen::User);
        page.go_for_claude(&format!("{home}/tres"));
        assert_eq!(at("/tres"), Chosen::User, "la web del usuario");
        page.go_for_claude(&format!("{away}/cuatro"));
        assert_eq!(at("/cuatro"), Chosen::Claude, "otra web");
        click();
        assert_eq!(at("/enlace"), Chosen::Claude, "lo que sigue desde ella");
        page.go_for_claude(&format!("{home}/cinco"));
        assert_eq!(at("/cinco"), Chosen::Claude, "volver a la del usuario tampoco lo elige él");
        page.go(&format!("{home}/seis"));
        assert_eq!(at("/seis"), Chosen::User);
    }

    /// Al volver el navegador, solo se pide sola la página del usuario. La que eligió otra web espera a su clic.
    #[cfg(unix)]
    #[test]
    fn al_volver_el_navegador_solo_se_pide_lo_del_usuario() {
        let Some(_turn) = testable() else { return };
        let (mine, asked) = server(|_| "<title>mia</title>".into());
        let (other, _) = server(move |_| format!("<title>otra</title><a id=a href='http://localhost:{mine}/borrar'>a</a>"));
        let home = format!("http://localhost:{mine}");
        let page = Page::open(&format!("{home}/lista"), View { w: 400, h: 300, density: 1.0, mobile: false }, false, || {});
        let count = |what: &str| asked.lock().unwrap().iter().filter(|r| r.starts_with(&format!("get {what} "))).count();
        let loaded = |title: &str| {
            wait(title, || { let s = page.state(); (s.title == title && !s.loading && s.phase == Phase::Ready).then_some(()) });
            std::thread::sleep(Duration::from_millis(200));
        };
        let who = || { let s = page.state(); (s.chosen, s.asks) };
        let sleep = || {
            page.show(false);
            wait("que se duerma", || (page.state().phase == Phase::Asleep).then_some(()));
            page.show(true);
        };
        page.show(true);
        loaded("mia");
        // La dirección que se pone ella misma también es de su web.
        page.js_wait(World::Main, "", "() => history.pushState(null, '', '/lista/7')", vec![]).unwrap();
        sleep();
        wait("otra vez", || (count("/lista/7") == 1).then_some(()));
        loaded("mia");
        assert_eq!(who(), (Chosen::User, false));

        page.go(&format!("http://127.0.0.1:{other}/"));
        loaded("otra");
        page.send("Runtime.evaluate", json!({ "expression": "document.querySelector('#a').click()" }));
        loaded("mia");
        assert_eq!((page.state().chosen, count("/borrar")), (Chosen::Other, 1));
        for renew in [false, true] {
            if renew { page.renew() } else { sleep() }
            wait("que pregunte", || page.state().asks.then_some(()));
            page.reload();
            std::thread::sleep(Duration::from_millis(500));
            let s = page.state();
            assert_eq!((count("/borrar"), s.url.as_str(), s.loading, s.asks), (1, format!("{home}/borrar").as_str(), false, true), "{renew}");
        }
        page.go(&format!("{home}/borrar"));
        wait("el clic", || (count("/borrar") == 2).then_some(()));
        loaded("mia");
        assert_eq!(who(), (Chosen::User, false));
    }

    /// Con el servidor apagado, al arrancar se abre sola la dirección que eligió el usuario, y no la que eligió otra web.
    #[cfg(unix)]
    #[test]
    fn un_servidor_que_arranca_abre_solo_lo_del_usuario() {
        let Some(_turn) = testable() else { return };
        let late = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = late.local_addr().unwrap().port();
        drop(late);
        let (other, _) = server(move |_| format!("<title>otra</title><script>location = 'http://localhost:{port}/borrar'</script>"));
        let page = Page::open(&format!("http://127.0.0.1:{other}/"), View { w: 400, h: 300, density: 1.0, mobile: false }, false, || {});
        page.show(true);
        let refused = |path: &str| wait(path, || { let s = page.state(); (s.url.ends_with(path) && s.error.is_some()).then_some(s.retry) });
        assert!(!refused("/borrar"), "la eligió otra web");
        page.go(&format!("http://localhost:{port}/mia"));
        assert!(refused("/mia"));
        page.retry();
        std::thread::sleep(Duration::from_millis(300));
        assert!(refused("/mia"), "sigue apagado");
        let up = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for mut c in up.incoming().flatten() {
                let _ = c.read(&mut [0; 4096]);
                let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 20\r\nConnection: close\r\n\r\n<title>mia</title>  ");
            }
        });
        page.retry();
        wait("la suya", || (page.state().title == "mia" && !page.state().loading).then_some(()));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(page.state().chosen, Chosen::User);
    }

    /// Espera a que `f` dé algo, como mucho 30 s.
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

    /// Sin internet, solo se llega a los servidores de este equipo: ni a la red local, ni a `169.254.169.254`, ni por WebRTC desde un
    /// marco de otro sitio.
    #[cfg(unix)]
    #[test]
    fn sin_internet_no_sale_nada() {
        let Some(_turn) = testable() else { return };
        let udp = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        // La dirección de este equipo en su red; no manda nada.
        let lan = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").and_then(|()| s.local_addr())).map(|a| a.ip()).ok();
        let (port, asked) = server(|_| "<title>casa</title>".into());
        let view = View { w: 400, h: 300, density: 1.0, mobile: false };
        let page = Page::open_offline(&format!("http://localhost:{port}/"), view, || {});
        page.show(true);
        wait("la de casa", || (page.state().title == "casa").then_some(()));
        for out in ["169.254.169.254".to_string(), "192.168.1.1".into(), "example.com".into()].into_iter().chain(lan.map(|l| format!("{l}:{port}"))) {
            page.go(&format!("http://{out}/robo"));
            let e = wait(&out, || page.state().error.clone());
            assert_eq!(e, "net::ERR_PROXY_CONNECTION_FAILED", "{out}");
        }
        assert!(!asked.lock().unwrap().iter().any(|r| r.contains("/robo")));
        page.go(&format!("http://127.0.0.1:{port}/"));
        wait("la vuelta", || (page.state().title == "casa" && !page.state().loading).then_some(()));
        let Some(lan) = lan else { return };
        // `localhost` dentro de `127.0.0.1` es otro sitio, con su propio proceso.
        let stun = format!("stun:{lan}:{}", udp.local_addr().unwrap().port());
        let ice = format!("<script>const p = new RTCPeerConnection({{ iceServers: [{{ urls: '{stun}' }}] }}); p.createDataChannel('x'); p.createOffer().then(o => p.setLocalDescription(o)).then(() => parent.postMessage('listo', '*'));</script>");
        let (inner, _) = server(move |_| ice.clone());
        let f = "u => new Promise(r => { addEventListener('message', e => r(e.data)); const f = document.createElement('iframe'); f.src = u; document.body.append(f); })";
        assert_eq!(page.js_wait(World::Main, "", f, vec![format!("http://localhost:{inner}/").into()]), Ok("listo".into()));
        assert!(udp.recv_from(&mut [0; 64]).is_err(), "WebRTC ha salido por UDP");
    }

    /// Una web de fuera que abre pestañas hacia un servidor local no hace peticiones en nombre del usuario.
    #[cfg(unix)]
    #[test]
    fn una_pestana_nueva_la_pide_la_pagina_y_no_el_usuario() {
        let Some(_turn) = testable() else { return };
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
        let Some(_turn) = testable() else { return };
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
        let Some(_turn) = testable() else { return };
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
        let Some(_turn) = testable() else { return };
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
        let Some(_turn) = testable() else { return };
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
        let Some(_turn) = testable() else { return };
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
        let Some(_turn) = testable() else { return };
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
