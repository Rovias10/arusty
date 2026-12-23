//! Antes y después: las vistas que el usuario ha visitado en el Lienzo se capturan solas, y al acabar un turno que cambió
//! ficheros se vuelven a capturar y se comparan (`lienzo_diff.rs`). «Cambios» enseña el resultado (`lienzo_curtain.rs`).
//!
//! Todo pasa en un hilo (`run`) y sobre una copia de la página (`chrome::Page::copy`): la que ve el usuario no se toca, y lo que
//! haga la copia no llega a sus cookies ni a su almacenamiento. Solo webs de este equipo, y solo direcciones que escribió o eligió
//! el usuario o a las que llevó su propio servidor con un GET (`chrome::State::chosen`): la copia lleva sus cookies, y
//! repetir una que eligió otra web sería hacerle el trabajo. En el disco quedan las capturas de los cambios (0600), una semana.

use egui::Rect;
use image::RgbImage;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use crate::chrome::{self, Chosen, Page, Phase, View, World};
use crate::lienzo_diff::{self as diff, Zone};
use crate::lienzo_marks::clean;

/// Direcciones de cada sesión que se vuelven a mirar: las últimas visitadas.
const VIEWS_MAX: usize = 6;
/// Alto que se captura de una página, en puntos.
const TALL: u32 = 4000;
const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
const DISK_MAX: u64 = 60 << 20;

/// Los dos tamaños en los que se mira cada dirección.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Device {
    Desktop,
    Phone,
}

impl Device {
    pub const ALL: [Device; 2] = [Device::Desktop, Device::Phone];

    fn view(self) -> View {
        match self {
            Device::Desktop => View { w: 1280, h: 800, density: 1.0, mobile: false },
            Device::Phone => View { w: 390, h: 844, density: 1.0, mobile: true },
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Device::Desktop => "ordenador",
            Device::Phone => "móvil",
        }
    }
}

/// Una pantalla que cambió en un turno, con sus dos capturas en el disco.
#[derive(Clone, Debug, PartialEq)]
pub struct Pair {
    pub session: String,
    /// Cuándo acabó el turno.
    pub at_ms: u64,
    pub url: String,
    pub title: String,
    pub device: Device,
    pub before: PathBuf,
    pub after: PathBuf,
    pub zones: Vec<Zone>,
    /// Nadie habló de ella en el turno.
    pub surprise: bool,
}

/// Lo que se sabe de los turnos: lo llena el hilo y lo lee «Cambios».
#[derive(Default)]
pub struct Board {
    pub pairs: Vec<Pair>,
    /// Turnos comparados sin ninguna diferencia: `(sesión, cuándo, pantallas miradas)`.
    pub same: Vec<(String, u64, usize)>,
    /// La sesión cuyo turno se está comparando, y desde cuándo.
    pub working: Option<(String, u64)>,
    /// Ya se ha leído lo que había en el disco.
    pub loaded: bool,
    /// Apagado por el usuario: no se captura nada.
    pub off: bool,
    /// Sube al apagar. Lo que estaba en marcha con otro número no se guarda ni se apunta.
    turn: u64,
    /// Falta borrar lo guardado.
    wipe: bool,
}

impl Board {
    /// El trabajo que empezó con el número `turn` sigue valiendo.
    fn live(&self, turn: u64) -> bool {
        !self.off && self.turn == turn
    }
}

/// Cierre de la carpeta: escribir, leer y borrar, de uno en uno. La interfaz nunca lo toma. Se toma antes que `board()`.
static DISK: Mutex<()> = Mutex::new(());

/// Con la carpeta cerrada y lo pendiente de borrar ya borrado, hace `f` si el trabajo `turn` sigue valiendo.
fn on_disk<T>(turn: u64, f: impl FnOnce() -> Option<T>) -> Option<T> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    wipe();
    let live = board().live(turn);
    if live { f() } else { None }
}

/// Borra lo guardado, si se ha pedido. Con `DISK` tomado.
fn wipe() {
    if std::mem::take(&mut board().wipe) {
        for e in folder().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Una sola para toda la ventana: el Lienzo la llena y «Cambios» la enseña aunque el Lienzo no se haya abierto.
pub static BOARD: LazyLock<Mutex<Board>> = LazyLock::new(Mutex::default);

pub fn board() -> MutexGuard<'static, Board> {
    BOARD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Con qué se carga la copia: el almacenamiento de la página del usuario y la hora que cree que es.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kit {
    origin: String,
    /// `[[clave, valor]…]` de `localStorage` y de `sessionStorage`.
    local: Value,
    session: Value,
    epoch: u64,
}

/// Lo que hay que leer de la página del usuario para que la copia se vea igual.
const STORAGE: &str = "() => { const all = (s) => { try { return Object.entries(s()); } catch { return []; } }; return JSON.stringify({ origin: location.origin, local: all(() => localStorage), session: all(() => sessionStorage) }); }";

impl Kit {
    pub fn read(v: &Value, now_ms: u64) -> Kit {
        // Más de 2 MB de almacenamiento no se copian: la página se verá como en una visita nueva.
        let v: Value = v.as_str().filter(|s| s.len() < 2 << 20).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        Kit { origin: v["origin"].as_str().unwrap_or_default().into(), local: v["local"].clone(), session: v["session"].clone(), epoch: now_ms }
    }

    /// Lo que se ejecuta antes que la página: el almacenamiento, un reloj que sale siempre de la misma hora y un azar que
    /// siempre es el mismo. Los datos entran como JSON, que en JavaScript es un valor y no código.
    fn boot(&self) -> String {
        let data = json!({ "origin": self.origin, "local": self.local, "session": self.session, "epoch": self.epoch });
        format!("({BOOT})({data});")
    }
}

const BOOT: &str = r"(d) => {
  const real = Date, shift = d.epoch - real.now(), now = () => real.now() + shift;
  globalThis.Date = new Proxy(real, { construct: (t, a, n) => Reflect.construct(t, a.length ? a : [now()], n), apply: () => new real(now()).toString(), get: (t, k) => (k === 'now' ? now : Reflect.get(t, k)) });
  let seed = 1;
  Math.random = () => { seed = (seed + 0x6d2b79f5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  if (location.origin !== d.origin) return;
  for (const [store, list] of [['localStorage', d.local], ['sessionStorage', d.session]])
    try { for (const [k, v] of list ?? []) if (globalThis[store].getItem(k) === null) globalThis[store].setItem(k, v); } catch { /* sin almacenamiento */ }
}";

/// Cómo va de cargada: cuando tres veces seguidas da lo mismo, está quieta.
const STATE: &str = "() => { for (const i of document.images) i.loading = 'eager'; const e = document.documentElement; return { waiting: document.readyState !== 'complete' || document.fonts.status !== 'loaded' || [...document.images].some((i) => !i.complete), n: document.getElementsByTagName('*').length, r: performance.getEntriesByType('resource').length, t: document.body?.innerText.length ?? 0, h: Math.max(e.scrollHeight, document.body?.scrollHeight ?? 0), title: document.title, url: location.href }; }";

/// Deja quieto lo que se mueve: las animaciones acaban (o vuelven a su principio, si no acaban nunca) y los vídeos se paran.
const FREEZE: &str = "() => { const s = new CSSStyleSheet(); s.replaceSync('*, *::before, *::after { transition: none !important; caret-color: transparent !important; scroll-behavior: auto !important; }'); document.adoptedStyleSheets = [...document.adoptedStyleSheets, s]; for (const a of document.getAnimations()) try { if (a.effect?.getComputedTiming().endTime === Infinity) { a.pause(); a.currentTime = 0; } else a.finish(); } catch { /* sin duración */ } for (const v of document.querySelectorAll('video, audio')) try { v.pause(); v.currentTime = 0; } catch { /* sin cargar */ } document.activeElement?.blur?.(); scrollTo(0, 0); }";

/// Una captura quieta de una página.
pub struct Taken {
    pub img: RgbImage,
    png: Vec<u8>,
    /// Lo que se mueve solo.
    noise: Vec<Rect>,
    pub title: String,
}

/// Captura `url` en una copia. `dress`: los retoques que hay que ponerle (`Touch::for_page`). Tarda segundos: va en un hilo.
pub fn take(url: &str, view: View, kit: &Kit, dress: Option<&Value>) -> Result<Taken, String> {
    let page = Page::copy(url, view, kit.boot());
    page.show(true);
    settle(&page, url)?;
    shoot(&page, view, dress)
}

fn settle(page: &Page, url: &str) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let (phase, loading, error, dialog, document) = {
            let s = page.state();
            (s.phase.clone(), s.loading, s.error.clone(), s.dialog.is_some(), s.document.clone())
        };
        if dialog {
            page.answer_dialog(false, "");
        }
        match phase {
            Phase::Missing | Phase::Down(_) => return Err("no hay navegador".into()),
            _ if error.is_some() => return Err("la página no se puede abrir".into()),
            Phase::Ready if !loading && !document.is_empty() => break,
            _ if Instant::now() > end => return Err("la página tarda demasiado".into()),
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    }
    let (mut last, mut calm) = (Value::Null, 0);
    // Una página que no para de cambiar se captura igual: lo que se mueva saldrá como ruido.
    let end = Instant::now() + Duration::from_secs(8);
    while calm < 3 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(150));
        if page.state().dialog.is_some() {
            page.answer_dialog(false, "");
        }
        let now = page.js_wait(World::Arusty, "", STATE, vec![]).unwrap_or_default();
        calm = if now["waiting"] == false && now == last { calm + 1 } else { 0 };
        last = now;
    }
    // Ha acabado en otro sitio (la sesión caducó y pide entrar): no es la misma vista.
    let here = last["url"].as_str().unwrap_or_default();
    if crate::lienzo_desk::without_hash(here) != crate::lienzo_desk::without_hash(url) {
        return Err("la dirección lleva a otra".into());
    }
    Ok(())
}

fn shoot(page: &Page, view: View, dress: Option<&Value>) -> Result<Taken, String> {
    page.js_wait(World::Arusty, "", FREEZE, vec![])?;
    if let Some(list) = dress {
        page.js_wait(World::Arusty, "", "l => arustyTouch.sync(l, null, false)", vec![list.clone()])?;
    }
    let state = page.js_wait(World::Arusty, "", STATE, vec![])?;
    let tall = state["h"].as_f64().unwrap_or(0.0).clamp(f64::from(view.h), f64::from(TALL)) as u32;
    let shot = || {
        let clip = json!({ "x": 0, "y": 0, "width": view.w, "height": tall, "scale": 1 });
        let (tx, rx) = channel();
        page.call("Page.captureScreenshot", json!({ "format": "png", "clip": clip, "captureBeyondViewport": true }), Box::new(move |r| drop(tx.send(r))));
        let v = rx.recv_timeout(Duration::from_secs(15)).map_err(|_| "la captura tarda demasiado")??;
        let png = chrome::bytes(v["data"].as_str().unwrap_or_default())?;
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).map_err(|e| e.to_string())?.into_rgb8();
        Ok::<_, String>((png, img))
    };
    let first = shot()?;
    std::thread::sleep(Duration::from_millis(700));
    let second = shot()?;
    let noise = diff::restless(&first.1, &second.1).ok_or("la página no se está quieta")?;
    Ok(Taken { png: second.0, img: second.1, noise, title: clean(state["title"].as_str().unwrap_or_default(), 100) })
}

/// Lo distinto entre `before` y la página `url` de ahora. Si hay algo, la página se carga otra vez: lo que cambie entre dos cargas
/// (un anuncio, el azar del servidor) tampoco es un cambio del código.
pub fn compare_with(before: &Taken, url: &str, view: View, kit: &Kit) -> Result<(Taken, Vec<Zone>), String> {
    let after = take(url, view, kit, None)?;
    let zones = diff::compare(&before.img, &after.img, &before.noise, &after.noise);
    if zones.is_empty() {
        return Ok((after, zones));
    }
    let mut again = take(url, view, kit, None)?;
    again.noise.extend(after.noise.iter().copied());
    if let Some(more) = diff::restless(&after.img, &again.img) {
        again.noise.extend(more);
    }
    let mut zones = diff::compare(&before.img, &again.img, &before.noise, &again.noise);
    // En una página más larga que la captura, lo que asoma o se esconde por debajo al moverse lo demás no es un cambio.
    let cut = TALL as f32 - 1.0;
    zones.retain(|z| before.img.height() < TALL || again.img.height() < TALL || z.before.bottom().max(z.after.bottom()) < cut || z.before.height().max(z.after.height()) > 100.0);
    Ok((again, zones))
}

/// La vista de un aparato, para enseñarla con su nombre: «Pedidos · móvil».
pub fn screen_name(title: &str, url: &str) -> String {
    let path = url.split_once("://").and_then(|(_, r)| r.split_once('/')).map_or("", |(_, p)| p);
    let last = path.split(['?', '#']).next().unwrap_or_default().trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    match (last, title) {
        ("" | "index.html", "") => "Inicio".into(),
        ("" | "index.html", t) => clean(t, 32),
        (l, _) => clean(l, 32),
    }
}

/// Se habló de la pantalla `url` en el turno: sale su dirección o su título en lo que se dijo (`said`), o era la que se veía.
pub fn mentioned(url: &str, title: &str, looking: &str, said: &str) -> bool {
    let plain = |s: &str| s.to_lowercase().chars().map(|c| match c {
        'á' => 'a',
        'é' => 'e',
        'í' => 'i',
        'ó' => 'o',
        'ú' | 'ü' => 'u',
        c if c.is_alphanumeric() => c,
        _ => ' ',
    }).collect::<String>();
    if crate::lienzo_desk::without_hash(url) == crate::lienzo_desk::without_hash(looking) {
        return true;
    }
    let said: Vec<String> = plain(said).split_whitespace().map(String::from).collect();
    let has = |w: &str| w.len() > 3 && said.iter().any(|s| s == w || s.strip_suffix('s') == Some(w) || w.strip_suffix('s') == Some(s));
    let path = url.split_once("://").and_then(|(_, r)| r.split_once('/')).map_or("", |(_, p)| p).split(['?', '#']).next().unwrap_or_default();
    let words = |s: &str| plain(s).split_whitespace().filter(|w| !matches!(*w, "html" | "index" | "para" | "como" | "este" | "esta" | "page")).map(String::from).collect::<Vec<_>>();
    let home = path.is_empty() || path == "index.html";
    if home && ["inicio", "portada", "home", "principal"].iter().any(|w| said.iter().any(|s| s == w)) {
        return true;
    }
    let (path, title) = (words(path), words(title));
    path.iter().any(|w| has(w)) || (!title.is_empty() && title.iter().filter(|w| w.len() > 3).all(|w| has(w)) && title.iter().any(|w| w.len() > 3))
}

/// La dirección se puede guardar y volver a pedir: de un servidor de este equipo y sin claves dentro, que suelen valer una vez.
pub fn keepable(url: &str) -> bool {
    let http = url.starts_with("http://") || url.starts_with("https://");
    let query = url.split_once('?').map_or("", |(_, q)| q).to_lowercase();
    let secret = query.split('&').filter_map(|p| p.split('=').next()).any(|k| ["token", "code", "key", "password", "secret", "sig", "otp", "ticket", "auth"].iter().any(|w| k.contains(w)));
    http && chrome::is_local(url) && !secret && url.len() < 2000
}

struct Base {
    turn: u64,
    session: String,
    url: String,
    device: Device,
    kit: Kit,
    taken: PathBuf,
    noise: Vec<Rect>,
    title: String,
    /// La carpeta del servidor que contestó.
    home: Option<PathBuf>,
}

/// La carpeta en la que corre el servidor de `url`, si se sabe. Recorre `/proc`: va en un hilo.
fn home_of(url: &str) -> Option<PathBuf> {
    let port = crate::lienzo::port_of(url)?;
    crate::plataforma::listening().into_iter().find(|l| l.port == port)?.cwd
}

enum Job {
    /// Solo para arrancar el hilo.
    Start,
    /// Una vista recién visitada.
    Visit { session: String, url: String, kit: Kit },
    /// Ha acabado un turno que cambió ficheros.
    Turn { session: String, at_ms: u64, looking: String, said: String },
    /// Cómo se ve la página con los retoques puestos, y cómo ha quedado el código.
    Expect { url: String, view: View, kit: Kit, dress: Value },
    Verify { reply: Box<dyn FnOnce(Option<usize>) + Send> },
}

/// Lo que ve la interfaz: apunta visitas y turnos, y le pasa el trabajo al hilo.
pub struct Views {
    /// Cada trabajo, con el número de `Board::turn` que había al pedirlo.
    jobs: Option<Sender<(u64, Job)>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// El documento que se está viendo, desde cuándo, y si ya se ha guardado.
    seen: (String, Option<Instant>, bool),
    /// Sesiones con vistas guardadas, con las ediciones que llevaban al mirarlas por última vez.
    turns: Vec<(String, u64)>,
    /// La página que se veía al empezar el turno.
    looking: String,
    /// Acabó un turno y falta saber qué se dijo en él.
    asks: Option<(String, u64)>,
    /// Las ediciones con las que empezó el turno en marcha, y si ya hay alguna más: lo que se ve no es el «antes».
    start: (String, u64),
    dirty: bool,
    /// Lo guardado: sesión y dirección, con qué ediciones y cuándo.
    taken: Vec<(String, u64, Instant)>,
}

impl Views {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Views {
        Views { jobs: None, wake, seen: Default::default(), turns: vec![], looking: String::new(), asks: None, start: Default::default(), dirty: false, taken: vec![] }
    }

    fn send(&mut self, job: Job) {
        let wake = self.wake.clone();
        let tx = self.jobs.get_or_insert_with(|| {
            let (tx, rx) = channel();
            // También borra lo caducado, aunque nadie mire «Cambios».
            load_once(wake.clone());
            let _ = std::thread::Builder::new().name("arusty-lienzo-vistas".into()).spawn(move || run(&rx, &*wake));
            tx
        });
        let _ = tx.send((board().turn, job));
    }

    /// En cada frame con el Lienzo a la vista. Una página que lleva un momento quieta se guarda. Devuelve cuánto falta para mirar
    /// otra vez.
    pub fn visit(&mut self, page: &Page, session: Option<&str>) -> Option<Duration> {
        const CALM: Duration = Duration::from_millis(1200);
        let turn = { let b = board(); (!b.off).then_some(b.turn)? };
        let session = session?;
        let (document, url, ok) = {
            let s = page.state();
            (s.document.clone(), s.url.clone(), s.phase == Phase::Ready && !s.loading && s.error.is_none() && s.chosen == Chosen::User && !s.document.is_empty())
        };
        let key = format!("{session} {document} {}", crate::lienzo_desk::without_hash(&url));
        if self.seen.0 != key {
            self.seen = (key, None, false);
        }
        if !ok || self.seen.2 || self.dirty || !keepable(&url) {
            return None;
        }
        let since = *self.seen.1.get_or_insert_with(Instant::now);
        if let Some(left) = CALM.checked_sub(since.elapsed()).filter(|l| !l.is_zero()) {
            return Some(left);
        }
        // Una página que se recarga sola cada poco no se captura cada vez.
        const AGAIN: Duration = Duration::from_secs(60);
        let what = format!("{session} {}", crate::lienzo_desk::without_hash(&url));
        self.taken.retain(|(_, edits, at)| *edits == self.start.1 && at.elapsed() < AGAIN);
        if let Some((.., at)) = self.taken.iter().find(|(w, ..)| *w == what) {
            return Some(AGAIN.saturating_sub(at.elapsed()));
        }
        self.taken.push((what, self.start.1, Instant::now()));
        self.seen.2 = true;
        if !self.turns.iter().any(|(s, _)| s == session) {
            self.turns.push((session.to_string(), u64::MAX));
        }
        self.looking.clone_from(&url);
        let (session, url) = (session.to_string(), crate::lienzo_desk::without_hash(&url).to_string());
        self.send(Job::Start);
        let jobs = self.jobs.clone()?;
        page.js(World::Arusty, &document, STORAGE, vec![], Box::new(move |r| {
            let _ = jobs.send((turn, Job::Visit { session, url, kit: Kit::read(&r.unwrap_or_default(), crate::live::now_ms()) }));
        }));
        None
    }

    /// Cómo va la sesión a la que mira el Lienzo, en cada frame: al acabar un turno con ediciones nuevas, hay que comparar.
    pub fn follow(&mut self, session: Option<&str>, busy: bool, edits: u64) {
        if let Some(s) = session {
            if !busy || self.start.0 != s {
                self.start = (s.to_string(), edits);
            }
            self.dirty = edits > self.start.1;
        }
        let Some((id, last)) = session.and_then(|s| self.turns.iter_mut().find(|(id, _)| id == s)) else { return };
        if *last == u64::MAX || edits < *last {
            *last = edits;
        }
        if !busy && edits > *last {
            *last = edits;
            self.asks = Some((id.clone(), crate::live::now_ms()));
        }
    }

    /// Hay que saber qué se dijo en el turno que acaba de acabar.
    pub fn asks(&self) -> bool {
        self.asks.is_some()
    }

    /// Lo que se dijo: con eso se empieza a comparar.
    pub fn said(&mut self, said: String) {
        if let Some((session, at_ms)) = self.asks.take().filter(|_| !board().off) {
            let looking = self.looking.clone();
            self.send(Job::Turn { session, at_ms, looking, said });
        }
    }

    /// Guarda cómo se ve `page` con los retoques `dress`, para comprobar luego que el código la deja igual.
    pub fn expect(&mut self, page: &Page, view: View, dress: Value) {
        let (turn, off) = { let b = board(); (b.turn, b.off) };
        let (document, url, ok) = { let s = page.state(); (s.document.clone(), s.url.clone(), s.chosen == Chosen::User) };
        if off || !ok || !keepable(&url) {
            return;
        }
        self.send(Job::Start);
        let Some(jobs) = self.jobs.clone() else { return };
        page.js(World::Arusty, &document, STORAGE, vec![], Box::new(move |r| {
            let _ = jobs.send((turn, Job::Expect { url, view: View { density: 1.0, ..view }, kit: Kit::read(&r.unwrap_or_default(), crate::live::now_ms()), dress }));
        }));
    }

    /// Cuántas zonas han quedado distintas de lo que se guardó con `expect`; `None` si no se puede saber.
    pub fn verify(&mut self, reply: impl FnOnce(Option<usize>) + Send + 'static) {
        if board().off {
            return reply(None);
        }
        self.send(Job::Verify { reply: Box::new(reply) });
    }
}

/// La carpeta de las capturas.
pub fn folder() -> Option<PathBuf> {
    if cfg!(test) {
        return Some(std::env::temp_dir().join(format!("arusty-vistas-test-{}", std::process::id())));
    }
    crate::live::before_dir().and_then(|d| Some(d.parent()?.join("vistas")))
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        crate::plataforma::private_dir(std::fs::DirBuilder::new().recursive(true)).create(dir)?;
    }
    crate::plataforma::private(std::fs::OpenOptions::new().write(true).create(true).truncate(true)).open(path)?.write_all(bytes)
}

fn rect_json(r: Rect) -> Value {
    json!([r.min.x, r.min.y, r.max.x, r.max.y])
}

fn json_rect(v: &Value) -> Option<Rect> {
    let n = |i: usize| v[i].as_f64().filter(|n| n.is_finite()).map(|n| n as f32);
    Some(Rect::from_min_max(egui::pos2(n(0)?, n(1)?), egui::pos2(n(2)?, n(3)?)))
}

impl Pair {
    fn to_json(&self) -> Value {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        json!({ "session": self.session, "at_ms": self.at_ms, "url": self.url, "title": self.title, "phone": self.device == Device::Phone, "before": name(&self.before), "after": name(&self.after),
            "zones": self.zones.iter().map(|z| json!([rect_json(z.before), rect_json(z.after)])).collect::<Vec<_>>(), "surprise": self.surprise })
    }

    fn from_json(v: &Value, dir: &Path) -> Option<Pair> {
        let s = |k: &str| v[k].as_str().map(String::from);
        // Los nombres son los que escribe Arusty; uno con una ruta dentro no se abre.
        let file = |k: &str| s(k).filter(|n| !n.is_empty() && !n.contains(['/', '\\'])).map(|n| dir.join(n));
        Some(Pair {
            session: s("session")?,
            at_ms: v["at_ms"].as_u64()?,
            url: s("url")?,
            title: s("title")?,
            device: if v["phone"] == true { Device::Phone } else { Device::Desktop },
            before: file("before")?,
            after: file("after")?,
            zones: v["zones"].as_array()?.iter().filter_map(|z| Some(Zone { before: json_rect(&z[0])?, after: json_rect(&z[1])? })).collect(),
            surprise: v["surprise"] == true,
        })
    }
}

/// Lee de `dir` las pantallas que cambiaron, y borra lo caducado y lo que pasa del tope, empezando por lo más antiguo.
pub fn load(dir: &Path, now: SystemTime) -> Vec<Pair> {
    let mut pairs: Vec<(PathBuf, Pair)> = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > KEEP));
        if old {
            let _ = std::fs::remove_file(&path);
        } else if path.extension().is_some_and(|x| x == "json")
            && let Some(p) = std::fs::read(&path).ok().and_then(|b| Pair::from_json(&serde_json::from_slice(&b).ok()?, dir)).filter(|p| p.before.is_file() && p.after.is_file())
        {
            pairs.push((path, p));
        }
    }
    // Las de base de un Arusty que ya no está: solo servían con él abierto.
    let kept: std::collections::HashSet<PathBuf> = pairs.iter().flat_map(|(_, p)| [p.before.clone(), p.after.clone()]).collect();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let owner = e.file_name().to_str().and_then(|n| n.split('-').nth(1)?.parse::<u32>().ok());
        if e.path().extension().is_some_and(|x| x == "png") && owner.is_some_and(|p| p != std::process::id() && !crate::plataforma::alive(p)) && !kept.contains(&e.path()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    pairs.sort_by_key(|(_, p)| std::cmp::Reverse(p.at_ms));
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let mut total = 0;
    pairs.retain(|(path, p)| {
        total += size(&p.before) + size(&p.after);
        if total > DISK_MAX {
            for f in [path, &p.before, &p.after] {
                let _ = std::fs::remove_file(f);
            }
        }
        total <= DISK_MAX
    });
    pairs.into_iter().map(|(_, p)| p).collect()
}

/// Apaga o enciende las capturas. Apagadas, se borra lo guardado.
pub fn switch(on: bool) {
    let mut b = board();
    b.off = !on;
    if !on {
        b.turn += 1;
        (b.pairs, b.same, b.working, b.wipe) = (vec![], vec![], None, true);
        drop(b);
        // Espera a quien esté escribiendo; lo que venga detrás ve el número nuevo.
        let _ = std::thread::Builder::new().name("arusty-lienzo-borra".into()).spawn(|| {
            let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
            wipe();
        });
    }
}

/// Lee lo del disco una vez, en un hilo.
pub fn load_once(wake: Arc<dyn Fn() + Send + Sync>) {
    let turn = {
        let mut b = board();
        if std::mem::replace(&mut b.loaded, true) {
            return;
        }
        b.turn
    };
    let _ = std::thread::Builder::new().name("arusty-lienzo-lee-vistas".into()).spawn(move || {
        on_disk(turn, || {
            let found = load(&folder()?, SystemTime::now());
            let mut b = board();
            if b.live(turn) {
                let have: Vec<PathBuf> = b.pairs.iter().map(|p| p.after.clone()).collect();
                b.pairs.extend(found.into_iter().filter(|p| !have.contains(&p.after)));
            }
            Some(())
        });
        wake();
    });
}

fn run(rx: &Receiver<(u64, Job)>, wake: &(dyn Fn() + Send + Sync)) {
    let mut bases: Vec<Base> = vec![];
    let mut expected: Option<(u64, String, View, Kit, Taken)> = None;
    let mut n = 0u64;
    let Some(dir) = folder() else { return };
    let mut name = |what: &str| {
        n += 1;
        dir.join(format!("{}-{}-{n}-{what}.png", crate::live::now_ms(), std::process::id()))
    };
    while let Ok((turn, job)) = rx.recv() {
        let live = || board().live(turn);
        // Lo que se guardó antes de apagarlo ya no está.
        bases.retain(|b| b.turn == turn);
        expected.take_if(|e| e.0 != turn);
        match job {
            Job::Start => {}
            Job::Visit { session, url, kit } => {
                let home = home_of(&url);
                for device in Device::ALL {
                    if !live() {
                        break;
                    }
                    let Ok(t) = take(&url, device.view(), &kit, None) else { continue };
                    let path = name("base");
                    if on_disk(turn, || write_private(&path, &t.png).ok()).is_none() {
                        continue;
                    }
                    forget(&mut bases, |b| b.session == session && b.url == url && b.device == device);
                    bases.push(Base { turn, session: session.clone(), url: url.clone(), device, kit: kit.clone(), taken: path, noise: t.noise, title: t.title, home: home.clone() });
                }
                // Las últimas visitadas de cada sesión.
                while bases.iter().filter(|b| b.session == session).count() > VIEWS_MAX * 2 {
                    let Some(first) = bases.iter().position(|b| b.session == session) else { break };
                    let _ = std::fs::remove_file(&bases.remove(first).taken);
                }
                // Unos 30 MB de capturas decodificadas.
                crate::plataforma::trim_memory();
            }
            Job::Turn { session, at_ms, looking, said } => {
                if !bases.iter().any(|b| b.session == session) {
                    continue;
                }
                {
                    let mut b = board();
                    if !b.live(turn) {
                        continue;
                    }
                    b.working = Some((session.clone(), at_ms));
                }
                wake();
                // El servidor de desarrollo puede estar compilando aún.
                std::thread::sleep(Duration::from_millis(1200));
                let (mut looked, mut found) = (0, 0);
                // En el mismo puerto puede contestar ahora la web de otro proyecto: no es el después de esta.
                let mut homes: HashMap<String, Option<PathBuf>> = HashMap::new();
                forget(&mut bases, |b| {
                    b.session == session && b.home.is_some() && {
                        let now = homes.entry(b.url.clone()).or_insert_with(|| home_of(&b.url));
                        now.is_some() && *now != b.home
                    }
                });
                for b in bases.iter_mut().filter(|b| b.session == session) {
                    if !live() {
                        break;
                    }
                    let Some(img) = std::fs::read(&b.taken).ok().and_then(|p| image::load_from_memory(&p).ok()) else { continue };
                    let before = Taken { img: img.into_rgb8(), png: vec![], noise: b.noise.clone(), title: b.title.clone() };
                    let Ok((after, zones)) = compare_with(&before, &b.url, b.device.view(), &b.kit) else { continue };
                    looked += 1;
                    if zones.is_empty() {
                        continue;
                    }
                    let (path, base) = (name("despues"), name("base"));
                    let saved = on_disk(turn, || {
                        write_private(&path, &after.png).ok()?;
                        write_private(&base, &after.png).ok()?;
                        let pair = Pair {
                            session: session.clone(),
                            at_ms,
                            url: b.url.clone(),
                            title: after.title.clone(),
                            device: b.device,
                            before: b.taken.clone(),
                            after: path.clone(),
                            zones,
                            surprise: !mentioned(&b.url, &after.title, &looking, &said),
                        };
                        write_private(&path.with_extension("json"), pair.to_json().to_string().as_bytes()).ok()?;
                        // Si se apaga justo ahora, quien borra está esperando a que esto acabe.
                        let mut all = board();
                        all.live(turn).then(|| all.pairs.insert(0, pair))
                    });
                    if saved.is_none() {
                        continue;
                    }
                    found += 1;
                    (b.taken, b.noise, b.title) = (base, after.noise, after.title);
                    wake();
                }
                {
                    let mut b = board();
                    if b.live(turn) {
                        b.working = None;
                        if found == 0 && looked > 0 {
                            b.same.push((session, at_ms, looked));
                        }
                    }
                }
                if found > 0 {
                    // El tope del disco vale también con Arusty abierto días.
                    on_disk(turn, || {
                        let left = load(&dir, SystemTime::now());
                        let mut b = board();
                        b.live(turn).then(|| b.pairs.retain(|p| left.iter().any(|l| l.after == p.after)))
                    });
                }
                wake();
                crate::plataforma::trim_memory();
            }
            Job::Expect { url, view, kit, dress } => {
                expected = if live() { take(&url, view, &kit, Some(&dress)).ok().filter(|_| live()).map(|t| (turn, url, view, kit, t)) } else { None };
            }
            Job::Verify { reply } => {
                let zones = expected.take().filter(|_| live()).and_then(|(_, url, view, kit, t)| compare_with(&t, &url, view, &kit).ok()).map(|(_, z)| z.len());
                reply(zones);
                wake();
                crate::plataforma::trim_memory();
            }
        }
    }
    // Las de base solo sirven con esta ventana abierta.
    forget(&mut bases, |_| true);
}

fn forget(bases: &mut Vec<Base>, mut which: impl FnMut(&Base) -> bool) {
    bases.retain(|b| {
        let out = which(b);
        if out {
            let _ = std::fs::remove_file(&b.taken);
        }
        !out
    });
}

/// Las pantallas que cambiaron en el turno que empezó en `from` y acabó antes de `to` (cuando empezó el siguiente).
pub fn of_turn<'a>(pairs: &'a [Pair], session: &str, from: u64, to: Option<u64>) -> Vec<&'a Pair> {
    let mut out: Vec<&Pair> = pairs.iter().filter(|p| p.session == session && p.at_ms >= from && to.is_none_or(|t| p.at_ms < t)).collect();
    // Las que nadie mencionó, delante.
    out.sort_by_key(|p| (!p.surprise, p.url.clone(), p.device == Device::Phone));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn que_direcciones_se_guardan() {
        assert!(keepable("http://localhost:5173/pedidos?hoja=2") && keepable("http://127.0.0.1/"));
        for bad in ["https://example.com/", "file:///home/x/a.html", "http://localhost:3000/entrar?token=abc", "http://localhost:3000/vuelta?code=1&state=2", "http://localhost@evil.com/", "about:blank"] {
            assert!(!keepable(bad), "{bad}");
        }
    }

    #[test]
    fn una_pantalla_que_nadie_menciono() {
        let (cat, ped) = ("http://localhost:4173/", "http://localhost:4173/pedidos.html");
        assert!(mentioned(cat, "Cometas Levante", cat, ""), "es la que se estaba mirando");
        assert!(!mentioned(ped, "Pedidos", cat, "Haz más grande el botón de la Ñandú"));
        assert!(mentioned(ped, "Pedidos", cat, "Cambia la tabla de pedidos"));
        assert!(mentioned("http://localhost/producto/7", "Tienda", cat, "Edité src/Productos.jsx"));
        assert!(mentioned(cat, "Cometas Levante", ped, "arregla la portada"));
        assert!(!mentioned("http://localhost/a", "Mi web", ped, "la web va bien"), "una palabra corta no basta");
        assert_eq!((screen_name("Pedidos", ped), screen_name("Cometas Levante", cat), screen_name("", cat)), ("pedidos.html".into(), "Cometas Levante".into(), "Inicio".into()));
    }

    #[test]
    fn cada_cambio_en_su_turno() {
        let p = |at_ms: u64, session: &str, surprise: bool| Pair { session: session.into(), at_ms, url: "u".into(), title: String::new(), device: Device::Phone, before: "a".into(), after: "b".into(), zones: vec![], surprise };
        let all = [p(50, "s", false), p(150, "s", false), p(160, "s", true), p(150, "otra", false), p(250, "s", false)];
        assert_eq!(of_turn(&all, "s", 100, Some(200)).iter().map(|p| p.at_ms).collect::<Vec<_>>(), [160, 150], "la que nadie mencionó, delante");
        assert_eq!(of_turn(&all, "s", 200, None).len(), 1);
    }

    #[test]
    fn al_disco_y_de_vuelta_con_su_tope() {
        let dir = std::env::temp_dir().join(format!("arusty-vistas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let z = Zone { before: Rect::from_min_max(egui::pos2(1.0, 2.0), egui::pos2(3.0, 4.0)), after: Rect::from_min_max(egui::pos2(1.0, 2.0), egui::pos2(3.0, 9.0)) };
        let mut want = vec![];
        for at_ms in [10, 20] {
            let f = |w: &str| dir.join(format!("{at_ms}-{w}.png"));
            let p = Pair { session: "s".into(), at_ms, url: "http://localhost/".into(), title: "T".into(), device: Device::Phone, before: f("a"), after: f("b"), zones: vec![z], surprise: true };
            write_private(&p.before, b"x").unwrap();
            write_private(&p.after, b"y").unwrap();
            write_private(&p.after.with_extension("json"), p.to_json().to_string().as_bytes()).unwrap();
            want.insert(0, p);
        }
        write_private(&dir.join("malo.json"), br#"{"session":"s","at_ms":1,"url":"u","title":"","before":"../../etc/passwd","after":"20-b.png","zones":[]}"#).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&want[0].before).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(load(&dir, SystemTime::now()), want);
        assert!(load(&dir, SystemTime::now() + KEEP + Duration::from_secs(60)).is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "lo caducado se borra");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Las capturas de base de un Arusty que ya no está no se quedan una semana: solo servían con él abierto.
    #[test]
    fn las_de_base_sueltas_se_borran() {
        let dir = std::env::temp_dir().join(format!("arusty-vistas-sueltas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // El 4194305 pasa del máximo de Linux: no hay ningún proceso con ese número.
        let (gone, mine) = (dir.join("10-4194305-1-base.png"), dir.join(format!("10-{}-1-base.png", std::process::id())));
        let p = Pair { session: "s".into(), at_ms: 1, url: "u".into(), title: String::new(), device: Device::Phone, before: dir.join("9-4194305-1-base.png"), after: dir.join("9-4194305-2-despues.png"), zones: vec![], surprise: false };
        for f in [&gone, &mine, &p.before, &p.after] {
            write_private(f, b"x").unwrap();
        }
        write_private(&p.after.with_extension("json"), p.to_json().to_string().as_bytes()).unwrap();
        assert_eq!(load(&dir, SystemTime::now()), std::slice::from_ref(&p));
        assert_eq!([&gone, &mine, &p.before, &p.after].map(|f| f.exists()), [false, true, true, true]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lo que usan a la vez los tests que tocan la carpeta y `BOARD`.
    static TURN: Mutex<()> = Mutex::new(());

    /// Una página que se recarga sola cada segundo no llena la cola de capturas.
    #[cfg(unix)]
    #[test]
    fn una_que_se_recarga_sola_se_captura_una_vez() {
        let Some(_turn) = chrome::testable() else { return };
        let (port, asked) = server(|_| ("HTTP/1.1 200 OK\r\n".into(), "<!doctype html><title>x</title><meta http-equiv=refresh content=2>hola".into()));
        let page = Page::open(&format!("http://localhost:{port}/"), Device::Phone.view(), false, || {});
        page.show(true);
        let mut v = Views::new(Arc::new(|| {}));
        let (tx, rx) = channel();
        v.jobs = Some(tx);
        let end = Instant::now() + Duration::from_secs(9);
        while Instant::now() < end {
            v.visit(&page, Some("s"));
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(asked.lock().unwrap().len() >= 4, "se ha recargado");
        assert_eq!(rx.try_iter().filter(|(_, j)| matches!(j, Job::Visit { .. })).count(), 1);
    }

    /// Dos proyectos en el mismo puerto: la web del otro no es el «después» de esta. Y un cambio de verdad sí sale.
    #[cfg(target_os = "linux")]
    #[test]
    fn otro_proyecto_en_el_mismo_puerto_no_se_compara() {
        let Some(_turn) = chrome::testable() else { return };
        let _alone = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(python) = crate::plataforma::find_program("python3") else { return };
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let root = std::env::temp_dir().join(format!("arusty-dos-webs-{}", std::process::id()));
        let web = |name: &str, color: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("index.html"), format!("<!doctype html><title>{name}</title><body style='background:{color}'><h1>{name}</h1>")).unwrap();
            dir
        };
        let serve = |dir: &Path| {
            let c = std::process::Command::new(&python).args(["-m", "http.server", "--bind", "127.0.0.1", &port.to_string()]).current_dir(dir).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
            let end = Instant::now() + Duration::from_secs(10);
            while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(30));
            }
            c
        };
        let (tienda, blog) = (web("tienda", "#fff"), web("blog", "#024"));
        let turn = { let mut b = board(); (b.off, b.pairs, b.same) = (false, vec![], vec![]); b.turn };
        let (tx, rx) = channel();
        let (done, finished) = channel();
        let work = std::thread::spawn(move || run(&rx, &move || { let _ = done.send(()); }));
        let wait_turn = || {
            // Avisa al empezar, con cada pantalla y al acabar.
            let end = Instant::now() + Duration::from_secs(60);
            loop {
                finished.recv_timeout(end - Instant::now()).unwrap();
                let b = board();
                if b.working.is_none() {
                    return (b.pairs.len(), b.same.len());
                }
            }
        };
        let url = format!("http://localhost:{port}/");
        let ask = |at_ms: u64| tx.send((turn, Job::Turn { session: "s-dos".into(), at_ms, looking: url.clone(), said: String::new() })).unwrap();
        let mut server = serve(&tienda);
        tx.send((turn, Job::Visit { session: "s-dos".into(), url: url.clone(), kit: Kit::default() })).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        while std::fs::read_dir(folder().unwrap()).map_or(0, |d| d.count()) < 2 {
            assert!(Instant::now() < end, "faltan las de base");
            std::thread::sleep(Duration::from_millis(30));
        }
        std::thread::sleep(Duration::from_millis(100));
        web("tienda", "#fdd");
        ask(1);
        let first = wait_turn();
        let _ = server.kill();
        let _ = server.wait();
        server = serve(&blog);
        ask(2);
        let second = wait_turn();
        let _ = server.kill();
        let _ = server.wait();
        drop(tx);
        work.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(folder().unwrap());
        assert_eq!(first, (2, 0), "en ordenador y en móvil");
        assert_eq!(second, first, "la web de otro proyecto no es un cambio");
    }

    /// Páginas difíciles que no han cambiado: ni un aviso.
    #[cfg(unix)]
    #[test]
    fn paginas_dificiles_sin_cambios_no_avisan() {
        let Some(_turn) = chrome::testable() else { return };
        let (port, asked) = server(|first| {
            static VISITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(7);
            let ok = "HTTP/1.1 200 OK\r\n".to_string();
            match first.split(' ').nth(1).unwrap_or_default() {
                "/visitas" => (ok, format!("<!doctype html><title>v</title><h1>Hola</h1><p>Visitas: {}</p><p>fin</p>", VISITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed))),
                "/sinfin" => (ok, "<!doctype html><title>s</title><div id=l></div><div id=z>más</div><script>let n=0;const mas=()=>{for(let i=0;i<8;i++){const p=document.createElement('p');p.style.height='90px';p.textContent='fila '+(++n);l.append(p)}};mas();new IntersectionObserver(e=>e[0].isIntersecting&&setTimeout(mas,120)).observe(z)</script>".into()),
                "/lenta" => (ok, "<!doctype html><title>l</title><h1>Datos</h1><div id=d>Cargando…</div><script>fetch('/dato').then(r=>r.text()).then(t=>{d.textContent=t;d.style.cssText='background:#fc0;height:200px'})</script>".into()),
                "/dato" => {
                    std::thread::sleep(Duration::from_millis(2500));
                    (ok, "ya están".into())
                }
                _ => (ok, String::new()),
            }
        });
        for path in ["/visitas", "/sinfin", "/lenta"] {
            let (url, view, kit) = (format!("http://localhost:{port}{path}"), Device::Phone.view(), Kit::default());
            let before = match take(&url, view, &kit, None) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{path}: {e}");
                    continue;
                }
            };
            match compare_with(&before, &url, view, &kit) {
                Ok((_, zones)) => assert!(zones.is_empty(), "{path}: {zones:?}"),
                Err(e) => eprintln!("{path}: {e}"),
            }
        }
        eprintln!("{} peticiones", asked.lock().unwrap().len());
    }

    /// Apagar mientras se está guardando: ni queda en el disco ni se apunta, y lo de después de encender sí.
    #[test]
    fn apagar_a_mitad_no_deja_nada() {
        let _alone = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = folder().unwrap();
        let files = || std::fs::read_dir(&dir).map_or(0, |d| d.count());
        let turn = { let mut b = board(); b.off = false; b.turn };
        let (inside, go) = (channel(), channel::<()>());
        let (path, tx, rx) = (dir.join("a.png"), inside.0, go.1);
        let writer = std::thread::spawn(move || {
            on_disk(turn, || {
                write_private(&path, b"x").unwrap();
                tx.send(()).unwrap();
                rx.recv().unwrap();
                // La captura de después, escrita cuando ya se ha apagado.
                write_private(&path.with_file_name("b.png"), b"y").unwrap();
                board().live(turn).then_some(())
            })
        });
        inside.1.recv().unwrap();
        let t = Instant::now();
        switch(false);
        assert!(t.elapsed() < Duration::from_millis(200), "la interfaz no espera al disco");
        go.0.send(()).unwrap();
        assert_eq!(writer.join().unwrap(), None, "no se apunta");
        let end = Instant::now() + Duration::from_secs(5);
        while files() > 0 {
            assert!(Instant::now() < end, "queda algo en el disco");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(on_disk(turn, || write_private(&dir.join("c.png"), b"z").ok()), None);
        switch(true);
        assert_eq!(on_disk(turn, || write_private(&dir.join("c.png"), b"z").ok()), None, "un trabajo de antes de apagarlo tampoco vale al encenderlo");
        // Apagar y encender seguidos: el borrado pendiente no se lleva lo nuevo.
        switch(false);
        switch(true);
        let now = board().turn;
        on_disk(now, || write_private(&dir.join("d.png"), b"z").ok()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(files(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un servidor que contesta con `answer(primera línea, puerto)`, que da cabeceras y cuerpo, y apunta lo que le piden.
    #[cfg(unix)]
    fn server(answer: impl Fn(&str) -> (String, String) + Send + Sync + 'static) -> (u16, Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (asked, answer) = (Arc::new(Mutex::new(Vec::<String>::new())), Arc::new(answer));
        let log = asked.clone();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                let (answer, log) = (answer.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let (mut first, mut rest, mut len) = (String::new(), String::new(), 0);
                    let _ = r.read_line(&mut first);
                    loop {
                        let mut l = String::new();
                        if r.read_line(&mut l).unwrap_or(0) < 3 {
                            break;
                        }
                        let low = l.to_lowercase();
                        if let Some(n) = low.strip_prefix("content-length:") {
                            len = n.trim().parse().unwrap_or(0);
                        }
                        if low.starts_with("cookie:") || low.starts_with("referer:") {
                            rest += &format!(" {}", l.trim());
                        }
                    }
                    let _ = r.read_exact(&mut vec![0; len]);
                    if first.contains("favicon") || first.is_empty() {
                        return;
                    }
                    log.lock().unwrap().push(format!("{}{rest}", first.trim().trim_end_matches(" HTTP/1.1")));
                    let (head, body) = answer(first.trim());
                    let _ = write!(&c, "{head}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        (port, asked)
    }

    /// Dos orígenes: lo que elige la otra web no se vuelve a pedir nunca, llegue como llegue; lo del usuario y su servidor, sí.
    #[cfg(unix)]
    #[test]
    fn lo_que_elige_otra_web_no_se_repite() {
        let Some(_turn) = chrome::testable() else { return };
        let ok = || "HTTP/1.1 200 OK\r\nSet-Cookie: s=1; Path=/; SameSite=Strict\r\n".to_string();
        let (mine, _) = server(move |first| match first.split(' ').nth(1).unwrap_or_default() {
            "/salta" => ("HTTP/1.1 302 Found\r\nLocation: /b\r\n".into(), String::new()),
            path => (ok(), format!("<!doctype html><title>{path}</title><a id=b href=/b>b</a><form id=get action=/b><button>x</button></form><form id=post method=post action=/b><button>x</button></form>")),
        });
        // `127.0.0.1` y `localhost` son dos orígenes: la «otra web» de la prueba.
        let (other, _) = server(move |first| match first.split(' ').nth(1).unwrap_or_default() {
            "/va" => (format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{mine}/borrar?id=3\r\n"), String::new()),
            _ => ("HTTP/1.1 200 OK\r\n".into(), format!("<!doctype html><title>otra</title><a id=b href=http://localhost:{mine}/borrar?id=3>b</a>")),
        });
        let (home, outside) = (format!("http://localhost:{mine}"), format!("http://127.0.0.1:{other}"));
        let view = Device::Phone.view();
        let page = Page::open(&format!("{home}/a"), view, false, || {});
        page.show(true);
        let wait = |title: &str| {
            let end = Instant::now() + Duration::from_secs(20);
            while page.state().title != title || page.state().loading {
                let s = page.state();
                assert!(Instant::now() < end, "no llega a {title}: {} «{}» cargando {} error {:?}", s.url, s.title, s.loading, s.error);
                drop(s);
                std::thread::sleep(Duration::from_millis(10));
            }
            // El título puede ser el de la página de antes si se vuelve a la misma.
            std::thread::sleep(Duration::from_millis(150));
            page.state().chosen == Chosen::User
        };
        let run = |code: &str| page.send("Runtime.evaluate", json!({ "expression": format!("setTimeout(() => {{ {code} }}, 0)") }));
        assert!(wait("/a"), "la escribió el usuario");
        run("document.querySelector('#b').click()");
        assert!(wait("/b"), "un enlace de su propia web");
        page.go(&format!("{home}/salta"));
        assert!(wait("/b"), "su servidor redirige");
        run("document.querySelector('#get button').click()");
        assert!(!wait("/b?"), "un formulario, aunque sea GET");
        page.go(&format!("{home}/a"));
        assert!(wait("/a"));
        run("document.querySelector('#post button').click()");
        assert!(!wait("/b") && page.state().by_form, "un POST");
        page.reload();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!wait("/b"), "y al recargarlo, tampoco");

        // La otra web lleva a la del usuario: con un enlace, con un script, con una redirección y desde un marco.
        let bad = "/borrar?id=3";
        for code in ["document.querySelector('#b').click()".to_string(), format!("location.href = '{home}{bad}'"), format!("location.replace('{home}{bad}')")] {
            page.go(&format!("{outside}/"));
            wait("otra");
            run(&code);
            assert!(!wait(bad), "{code}");
        }
        page.reload();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!wait(bad), "recargar no la limpia");
        run("location.reload()");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!wait(bad), "ni si la recarga ella misma");
        run("document.querySelector('#b').click()");
        assert!(!wait("/b"), "ni lo que siga desde ahí, hasta que el usuario elija");
        let back = page.state().back.unwrap();
        page.travel(back);
        // Puede volver de la memoria del navegador, sin pasar por la red.
        let end = Instant::now() + Duration::from_secs(10);
        while !page.state().url.ends_with(bad) || page.state().document.is_empty() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(page.state().chosen, Chosen::Other, "ni volver atrás");
        page.go(&format!("{outside}/va"));
        assert!(!wait(bad), "el usuario escribió la otra, no esta");
        page.go(&format!("{home}/a"));
        assert!(wait("/a"), "el usuario vuelve a elegir");
        run(&format!("const f = document.createElement('iframe'); f.src = '{outside}/'; f.sandbox = 'allow-scripts allow-top-navigation'; f.srcdoc = `<script>top.location = '{home}{bad}'</script>`; document.body.append(f)"));
        assert!(!wait(bad), "un marco de otro origen");
        page.go(&format!("{home}{bad}"));
        assert!(wait(bad), "si la escribe el usuario, es suya");
    }

    /// Con el navegador de verdad: un reloj, una animación, el azar y una rueda que no para no son cambios; el código, sí. Y la
    /// copia no toca lo del usuario.
    #[cfg(unix)]
    #[test]
    fn el_ruido_no_es_un_cambio() {
        let Some(_turn) = chrome::testable() else { return };
        let html = Arc::new(Mutex::new(String::new()));
        let page_html = html.clone();
        let (port, asked) = server(move |_| ("HTTP/1.1 200 OK\r\nSet-Cookie: s=1; Path=/\r\n".into(), page_html.lock().unwrap().clone()));
        let write = |color: &str| {
            *html.lock().unwrap() = format!("<!doctype html><title>Ruido</title><style>body {{ margin: 0; font: 20px monospace }} div {{ position: absolute; width: 90px; height: 40px }} @keyframes g {{ to {{ transform: translateX(200px) }} }}</style>\
                <div id=hora style='top:20px;left:20px;width:300px'></div><div style='top:100px;left:20px;background:#06c;animation:g 1s infinite alternate'></div><div id=azar style='top:180px;left:20px;width:300px'></div>\
                <div id=rueda style='top:260px;left:20px;background:#c60'></div><div style='top:400px;left:100px;background:{color}'></div><input autofocus style='position:absolute;top:500px'><div id=quien style='top:600px;left:20px;width:300px'></div>\
                <script>hora.textContent = new Date().toLocaleTimeString(); azar.textContent = Math.random(); quien.textContent = localStorage.nombre + ' ' + sessionStorage.cesta; localStorage.nombre = 'copia'; let x = 0; setInterval(() => rueda.style.left = (20 + (x += 7) % 200) + 'px', 40);</script>");
        };
        write("#0a0");
        let url = format!("http://localhost:{port}/");
        let view = Device::Phone.view();
        // La página del usuario, con su cookie y su almacenamiento.
        let mine = Page::open(&url, view, false, || {});
        mine.show(true);
        settle(&mine, &url).unwrap();
        mine.js_wait(World::Main, "", "() => { localStorage.nombre = 'Ana'; sessionStorage.cesta = '3'; }", vec![]).unwrap();
        let kit = Kit::read(&mine.js_wait(World::Arusty, "", STORAGE, vec![]).unwrap(), 1_700_000_000_000);
        let before = take(&url, view, &kit, None).unwrap();
        assert_eq!(before.title, "Ruido");
        std::thread::sleep(Duration::from_millis(1100));
        let (_, zones) = compare_with(&before, &url, view, &kit).unwrap();
        assert_eq!(zones, [], "nada del código ha cambiado");
        write("#a00");
        let (_, zones) = compare_with(&before, &url, view, &kit).unwrap();
        assert_eq!(zones.len(), 1, "{zones:?}");
        assert!(zones[0].after.expand(1.0).contains_rect(Rect::from_min_size(egui::pos2(100.0, 400.0), egui::vec2(90.0, 40.0))) && zones[0].after.height() < 60.0, "{zones:?}");
        assert_eq!(mine.js_wait(World::Main, "", "() => localStorage.nombre", vec![]).unwrap(), "Ana", "la copia escribe en su propio almacenamiento");
        let asked = asked.lock().unwrap().clone();
        assert!(asked.iter().skip(1).all(|a| a.to_lowercase() == "get / cookie: s=1"), "siempre un GET, con la sesión del usuario y sin `Referer`: {asked:?}");
    }

    /// Escribe en `ARUSTY_VISTAS_EN` el antes y el después de dos webs de prueba, para las capturas de «Cambios»:
    /// `ARUSTY_VISTAS_DE="http://localhost:4477/ http://localhost:4478/"`, `ARUSTY_VISTAS_PAGINAS="index.html pedidos.html"`.
    #[test]
    #[ignore = "prepara capturas a mano"]
    fn vistas_para_capturar() {
        let var = |k: &str| std::env::var(k).unwrap_or_default();
        let (dir, sites, pages) = (PathBuf::from(var("ARUSTY_VISTAS_EN")), var("ARUSTY_VISTAS_DE"), var("ARUSTY_VISTAS_PAGINAS"));
        let (from, to) = sites.split_once(' ').unwrap();
        let kit = Kit { epoch: crate::live::now_ms(), ..Default::default() };
        for page in pages.split(' ') {
            for device in Device::ALL {
                let before = take(&format!("{from}{page}"), device.view(), &kit, None).unwrap();
                let (after, zones) = compare_with(&before, &format!("{to}{page}"), device.view(), &kit).unwrap();
                eprintln!("{page} {device:?}: {} zonas {zones:?}", zones.len());
                if zones.is_empty() {
                    continue;
                }
                let f = |w: &str| dir.join(format!("{}-{device:?}-{w}.png", page.replace('.', "-")));
                let p = Pair { session: "demo-1".into(), at_ms: crate::live::now_ms(), url: format!("{from}{page}"), title: after.title.clone(), device, before: f("antes"), after: f("despues"), zones, surprise: page != "index.html" };
                write_private(&p.before, &before.png).unwrap();
                write_private(&p.after, &after.png).unwrap();
                write_private(&p.after.with_extension("json"), p.to_json().to_string().as_bytes()).unwrap();
            }
        }
    }
}
