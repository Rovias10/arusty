//! La mesa de retoques del Lienzo: habla con la página (`lienzo_touch.js`), pinta los tiradores sobre el elemento elegido y sigue
//! lo que pasa con cada cambio hasta que está en el código. Los datos y sus reglas son de `lienzo_touch.rs`; la tarjeta con los
//! controles, de `lienzo_desk_ui.rs`. Como el resto del Lienzo, nunca espera a la página: lo que contesta llega a `inbox`.

use egui::{Color32, Pos2, Rect, Response, Sense, Vec2, pos2, vec2};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::chrome::{Page, World};
use crate::conversation_view::pix;
use crate::lienzo_draw as draw;
use crate::lienzo_marks::{Origin, Seen, clean, rect as read_rect};
use crate::lienzo_touch::{Change, Facts, Kind, Scale, Target, Touch, css_px, number, read_behind, read_values, spoken};
use crate::pixel_art::{self as art, Canvas};
use crate::skins::{Chrome, Look, Skin};
use crate::themes::scale::ACCENT;

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Qué se está retocando: decide qué controles salen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Box,
    Color,
    Border,
    Letter,
    Text,
}

/// Dónde está la página en este frame.
pub struct Stage {
    pub page: Page,
    /// Dirección sin `#`.
    pub here: String,
    pub document: String,
    pub width: u32,
    /// Sube con cada imagen nueva.
    pub version: u64,
    pub scroll: Vec2,
    pub loading: bool,
    /// Puntos de pantalla por punto de la página, y dónde empieza.
    pub scale: f32,
    pub origin: Pos2,
    /// Lo que se ve de ella, y el hueco del panel.
    pub seen: Rect,
    pub area: Rect,
}

/// Lo que pide la mesa a quien la pinta.
#[derive(Clone, PartialEq, Debug)]
pub enum Act {
    Send,
    /// Elegir el contenedor de lo elegido.
    Up,
    Close,
}

enum In {
    /// Un elemento recién elegido.
    Read(Box<Target>),
    Scale(Box<Scale>),
    /// De qué fichero sale el elemento, con sus reglas comprobadas en el proyecto.
    Origin(String, String, Box<(Origin, Facts)>),
    Synced { ids: Vec<usize>, document: String, checked: bool, width: u32, says: Box<Value> },
    Wrote(Option<String>),
    Parent(Option<Box<Seen>>),
    /// Zonas de la página que no han quedado como con los retoques.
    Checked(Option<usize>),
}

/// Por dónde va lo que se le ha pasado a Claude.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Code {
    #[default]
    Mine,
    /// Claude está en ello; el documento de entonces.
    Asked,
    /// Ha terminado: desde cuándo, y si ya se ha recargado la página para comprobarlo.
    Done(Instant, bool),
}

/// Un tirador en marcha.
struct Drag {
    prop: &'static str,
    from: Pos2,
    start: Vec2,
    /// En qué ejes se ha movido lo bastante: el alto no cambia por un temblor al cambiar el ancho.
    axes: [bool; 2],
}

/// El elemento elegido como se ve ahora, con sus retoques.
#[derive(Default)]
pub(super) struct Now {
    rect: Option<Rect>,
    pub(super) values: BTreeMap<&'static str, String>,
    behind: Option<[u8; 3]>,
    scroll: Vec2,
}

pub struct Desk {
    wake: Wake,
    inbox: Arc<Mutex<Vec<In>>>,
    /// A la vista. Los retoques siguen puestos con la mesa cerrada.
    pub on: bool,
    pub touch: Touch,
    pub(super) scale: Scale,
    pub(super) now: Now,
    pub(super) tab: Tab,
    pub(super) list: bool,
    /// La propiedad de la que se sugieren valores.
    pub(super) active: &'static str,
    /// Propiedad del color que se elige, y su matiz: en un gris no se puede sacar del color.
    pub(super) ink: &'static str,
    pub(super) hue: f32,
    pub(super) hex: Option<String>,
    /// La tarjeta va abajo o, si taparía el elemento, arriba.
    pub(super) low: bool,
    asking: Arc<AtomicBool>,
    /// Hay cambios que la página aún no tiene.
    pub(super) dirty: bool,
    /// Última imagen y documento con los que se preguntó.
    synced: (u64, String),
    /// La página tiene retoques puestos.
    dressed: bool,
    checked: Option<Instant>,
    code: Code,
    /// Claude ha acabado, pero la página no está donde se retocó: no hay nada que comprobar hasta que vuelva.
    away: bool,
    asked_in: String,
    /// Retoques que ya están en el código desde que se le pasaron, y si falta comprobar la página entera.
    landed: usize,
    check_page: bool,
    drag: Option<Drag>,
    hover: Option<&'static str>,
    pub writing: bool,
    /// Pruebas («mesa tira»): arrastra solo un tirador durante unos segundos, para medir lo que cuesta cada frame.
    pulling: Option<Instant>,
    pub(super) opening: bool,
    /// Lo último que hay que contar, y si es una pega. Se quita con el siguiente retoque.
    pub(super) said: Option<(String, bool)>,
}

pub fn without_hash(url: &str) -> &str {
    url.split('#').next().unwrap_or_default()
}

/// De la página, que contesta con texto, a JSON.
fn parse(r: Result<Value, String>) -> Value {
    r.ok().and_then(|v| serde_json::from_str(v.as_str()?).ok()).unwrap_or_default()
}

const READ: &str = "(s, p) => arustyTouch.read(s, p)";
const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
const MARGINS: [&str; 4] = ["margin-top", "margin-right", "margin-bottom", "margin-left"];
const PADDINGS: [&str; 4] = ["padding-top", "padding-right", "padding-bottom", "padding-left"];
/// Cada cuánto se mira, como mucho, si el código ya tiene los retoques.
const CHECK_EVERY: Duration = Duration::from_millis(400);

impl Desk {
    pub fn new(wake: Wake) -> Desk {
        Desk {
            wake,
            inbox: Arc::default(),
            on: false,
            touch: Touch::default(),
            scale: Scale::default(),
            now: Now::default(),
            tab: Tab::Box,
            list: false,
            active: "padding-top",
            ink: "color",
            hue: 0.0,
            hex: None,
            low: true,
            asking: Arc::default(),
            dirty: false,
            synced: (0, String::new()),
            dressed: false,
            checked: None,
            code: Code::Mine,
            away: false,
            asked_in: String::new(),
            landed: 0,
            check_page: false,
            drag: None,
            hover: None,
            writing: false,
            pulling: None,
            opening: false,
            said: None,
        }
    }

    fn teller(&self) -> impl Fn(In) + Send + Sync + Clone + 'static {
        let (inbox, wake) = (self.inbox.clone(), self.wake.clone());
        move |m| {
            inbox.lock().unwrap_or_else(|e| e.into_inner()).push(m);
            wake();
        }
    }

    /// Elige el elemento de `seen`. `origin`: de dónde sale, si ya se sabe. Lo demás se pregunta y se busca en un hilo.
    pub fn open(&mut self, page: &Page, document: &str, url: &str, width: u32, seen: &Seen, (root, server): (PathBuf, Option<PathBuf>)) {
        if seen.selector.is_empty() {
            return self.say("Ese elemento no se puede volver a encontrar en la página: prueba con el que lo contiene.", true);
        }
        (self.on, self.opening) = (true, true);
        let fresh = self.touch.targets.last().is_none_or(|t| t.url != without_hash(url)) || self.scale == Scale::default();
        let (page, document, tell) = (page.clone(), document.to_string(), self.teller());
        let mut target = Target { selector: seen.selector.clone(), name: seen.name().to_string(), url: without_hash(url).to_string(), width, ..Default::default() };
        let failed = tell.clone();
        let work = move || {
            let args = || vec![target.selector.as_str().into(), "".into()];
            let Some(facts) = Facts::read(&parse(page.js_wait(World::Arusty, &document, READ, args()))) else { return tell(In::Wrote(None)) };
            target.facts = facts.clone();
            let (selector, url) = (target.selector.clone(), target.url.clone());
            tell(In::Read(Box::new(target.clone())));
            if fresh {
                let v = parse(page.js_wait(World::Arusty, &document, "(s, p) => arustyTouch.scale(s, p)", args()));
                tell(In::Scale(Box::new(Scale::read(&v))));
            }
            let origin = crate::lienzo::origin(&page, &document, &selector, &root, server.as_deref());
            let mut facts = facts;
            facts.check_files(&root, server.as_deref());
            tell(In::Origin(selector, url, Box::new((origin, facts))));
        };
        if std::thread::Builder::new().name("arusty-lienzo-retoque".into()).spawn(work).is_err() {
            failed(In::Wrote(None));
        }
    }

    pub fn say(&mut self, text: &str, bad: bool) {
        self.said = Some((text.into(), bad));
    }

    /// Cierra la mesa. Los retoques se quedan puestos.
    pub fn close(&mut self) {
        (self.on, self.opening, self.touch.current, self.drag, self.list) = (false, false, None, None, false);
        self.now = Now::default();
        self.dirty = true;
    }

    /// Lo contestado desde el frame anterior. Devuelve el contenedor que hay que elegir, si se pidió.
    pub fn collect(&mut self) -> Option<Box<Seen>> {
        let got = std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        let mut parent = None;
        for m in got {
            match m {
                In::Read(t) => {
                    self.opening = false;
                    if self.on {
                        let text = t.facts.text.is_some();
                        self.now = Now { values: t.facts.values.clone(), behind: t.facts.behind, ..Now::default() };
                        self.touch.select(*t);
                        (self.dirty, self.hex) = (true, None);
                        if self.tab == Tab::Text && !text {
                            self.tab = Tab::Box;
                        }
                        self.tint();
                    }
                }
                In::Scale(s) => self.scale = *s,
                In::Origin(selector, url, found) => {
                    if let Some(t) = self.touch.targets.iter_mut().find(|t| t.selector == selector && t.url == url) {
                        t.origin = Some(found.0);
                        t.facts.rules = found.1.rules;
                    }
                }
                In::Synced { ids, document, checked, width, says } => self.synced(&ids, &document, checked, width, &says),
                In::Wrote(None) => {
                    if std::mem::take(&mut self.opening) {
                        self.say("Ese elemento ya no está en la página.", true);
                    }
                }
                In::Wrote(Some(text)) => {
                    if !text.is_empty() {
                        self.touch.set(&[("text", text)], false);
                        self.touch.rest();
                        self.dirty = true;
                    }
                }
                In::Parent(p) => parent = p,
                In::Checked(zones) => {
                    let n = std::mem::take(&mut self.landed);
                    let what = if n == 1 { "El código ya tiene ese retoque".to_string() } else { format!("El código ya tiene los {n} retoques") };
                    match zones {
                        Some(0) => self.say(&format!("{what} y la página ha quedado igual."), false),
                        Some(1) => self.say(&format!("{what}, pero una zona de la página ha quedado distinta. Compárala en «Cambios»."), true),
                        Some(z) => self.say(&format!("{what}, pero {z} zonas de la página han quedado distintas. Compáralas en «Cambios»."), true),
                        None => self.say(&format!("{what}. No se ha podido comparar la página entera."), false),
                    }
                }
            }
        }
        parent
    }

    /// El matiz del selector de color, del color que se va a cambiar.
    pub(super) fn tint(&mut self) {
        let [h, s, _] = crate::lienzo_touch::to_hsv(self.touch.color(self.ink));
        if s > 0.0 {
            self.hue = h;
        }
        self.hex = None;
    }

    fn synced(&mut self, ids: &[usize], document: &str, checked: bool, width: u32, says: &Value) {
        let c = &says["current"];
        let n = |k: &str| says[k].as_f64().unwrap_or_default() as f32;
        self.now = Now { rect: read_rect(&c["rect"]), values: read_values(&c["values"]), behind: read_behind(&c["behind"]), scroll: vec2(n("x"), n("y")) };
        if self.now.values.is_empty() && let Some(t) = self.touch.target() {
            self.now.values = t.facts.values.clone();
        }
        // Claude ha terminado y esta página es posterior: lo que siga distinto, lo es de verdad.
        let last = matches!(self.code, Code::Done(at, again) if checked && at.elapsed() > Duration::from_millis(800) && (again || document != self.asked_in));
        let count = |t: &Touch| t.changes.iter().filter(|c| c.differs.is_some()).count();
        let (had, before) = (self.touch.changes.iter().filter(|c| c.sent).count(), count(&self.touch));
        let done = self.touch.judge(ids, &says["items"], width, last);
        if !done.is_empty() {
            self.landed(&done);
        }
        if checked && matches!(self.code, Code::Done(..)) {
            let mut left = self.touch.changes.iter().filter(|c| c.sent && c.differs.is_none()).peekable();
            let away = left.peek().is_some() && left.all(|c| !ids.contains(&c.target) || self.touch.targets[c.target].width != width);
            if away && !std::mem::replace(&mut self.away, away) {
                self.say("Claude ha terminado. Vuelve a la página y al tamaño en los que retocaste, y lo compruebo.", false);
            }
            self.away = away;
        }
        let wrong = count(&self.touch);
        // Con todo en su sitio, se espera a que Claude acabe para comparar la página entera.
        if had > 0 && !(self.check_page && self.code == Code::Asked) && self.touch.changes.iter().all(|c| !c.sent || c.differs.is_some()) {
            self.code = Code::Mine;
            if wrong > 0 && wrong != before {
                self.say(&if wrong == 1 { "Un retoque no ha quedado en el código como lo pusiste. Míralo en la lista.".into() } else { format!("{wrong} retoques no han quedado en el código como los pusiste. Míralos en la lista.") }, true);
                self.list = true;
            }
        }
    }

    /// El código ya tiene `done`: se quitan de la página, que queda como la deja el código.
    fn landed(&mut self, done: &[Change]) {
        self.dirty = true;
        for c in done {
            if let Some(t) = self.touch.targets.get_mut(c.target) {
                // Lo que ahora pone el código es lo de antes del próximo retoque.
                if c.prop == "text" {
                    t.facts.text = Some(c.after.clone());
                } else {
                    t.facts.values.insert(c.prop, c.real.clone());
                }
                if let Some(color) = t.facts.colors.get_mut(c.prop)
                    && let Some(new) = crate::lienzo_touch::parse_rgb(&c.real)
                {
                    *color = new;
                }
            }
        }
        self.landed += done.len();
        // Nada que enseñar en la lista: vuelven los controles.
        self.list &= !self.touch.changes.is_empty();
        if self.touch.changes.iter().any(|c| c.sent) {
            return;
        }
        // Ya están todos. Cada valor es el que se puso; falta ver que no haya cambiado nada más.
        self.check_page = done.iter().any(|c| c.sent);
        self.say(if self.check_page { "El código ya tiene los retoques. Comprobando que la página queda igual…" } else { "El código ya lo tiene: se ha quitado el retoque." }, false);
        if !self.check_page {
            self.landed = 0;
        }
    }

    /// El código tiene ya todo lo mandado y hay que comparar la página entera.
    pub fn take_landed(&mut self) -> bool {
        // Con Claude aún escribiendo, la página puede cambiar más.
        matches!(self.code, Code::Done(..) | Code::Mine) && std::mem::take(&mut self.check_page)
    }

    pub fn on_checked(&self) -> impl FnOnce(Option<usize>) + Send + 'static {
        let tell = self.teller();
        move |n| tell(In::Checked(n))
    }

    /// Claude tiene los retoques.
    pub fn sent(&mut self, document: &str) {
        self.touch.sent();
        (self.landed, self.check_page, self.away) = (0, false, false);
        (self.code, self.asked_in, self.list) = (Code::Asked, document.to_string(), true);
    }

    /// Cómo va el turno de Claude: al acabar, se comprueba.
    pub fn follow(&mut self, done: bool, page: &Page, loading: bool) {
        match self.code {
            Code::Asked if done => self.code = if self.touch.changes.iter().any(|c| c.sent) { Code::Done(Instant::now(), false) } else { Code::Mine },
            // Lo que haya cambiado sin recargar la página puede ser del retoque y no del código (un texto): se carga otra vez.
            Code::Done(at, false) if at.elapsed() > Duration::from_millis(2500) && !loading && self.can_reload(page) => {
                self.code = Code::Done(Instant::now(), true);
                page.reload();
            }
            _ => {}
        }
    }

    /// La página es la de cuando se mandó, y recargarla no envía ningún formulario.
    fn can_reload(&self, page: &Page) -> bool {
        let s = page.state();
        s.document == self.asked_in && !s.by_form
    }

    /// Falta algo por comprobar: hay que volver a mirar en un rato aunque la página esté quieta.
    pub fn waiting(&self) -> bool {
        self.code != Code::Mine && !self.away
    }

    /// Pone los retoques en la página y pregunta cómo queda: con cada cambio, con cada imagen nueva y en cada documento nuevo.
    pub fn sync(&mut self, s: &Stage) {
        let active = self.dressed || !self.touch.changes.is_empty() || self.touch.current.is_some();
        if !active || s.document.is_empty() {
            return;
        }
        let new = self.synced.1 != s.document;
        let due = self.checked.is_none_or(|t| t.elapsed() >= CHECK_EVERY);
        let check = due && (new || self.code != Code::Mine || self.touch.changes.iter().any(|c| c.sent));
        if !(self.dirty || new || self.synced.0 != s.version || check) || self.asking.swap(true, Ordering::Relaxed) {
            return;
        }
        // Un documento nuevo puede traer otro código: se compara también cuando acaba de cargar.
        if check {
            self.checked = Some(Instant::now());
        }
        self.synced = (s.version, s.document.clone());
        self.dirty = false;
        let (ids, list) = self.touch.for_page(&s.here);
        self.dressed = !ids.is_empty();
        let current = self.touch.target().filter(|t| t.url == s.here).map(|t| json!({ "selector": t.selector, "path": t.facts.path }));
        let (tell, busy, width, document, sent) = (self.teller(), self.asking.clone(), s.width, s.document.clone(), !s.loading);
        s.page.js(World::Arusty, &s.document, "(l, c, k) => arustyTouch.sync(l, c, k)", vec![list, current.into(), check.into()], Box::new(move |r| {
            busy.store(false, Ordering::Relaxed);
            tell(In::Synced { ids, document, checked: check && sent, width, says: Box::new(parse(r)) });
        }));
    }

    pub fn up(&self, page: &Page, document: &str) {
        let Some(t) = self.touch.target() else { return };
        let tell = self.teller();
        page.js(World::Arusty, document, "s => arustyLook.describe(s, 1)", vec![t.selector.as_str().into()], Box::new(move |r| tell(In::Parent(Seen::read(&parse(r)).map(Box::new)))));
    }

    /// `ARUSTY_LIENZO_PRUEBA`: «mesa color», «mesa lista», «mesa padding-top=12px», «mesa arrastra=padding-top».
    pub fn demo(&mut self, what: &str) {
        match what {
            "caja" => self.tab = Tab::Box,
            "color" => self.tab = Tab::Color,
            "borde" => self.tab = Tab::Border,
            "letra" => self.tab = Tab::Letter,
            "texto" => self.tab = Tab::Text,
            "lista" => self.list = true,
            "controles" => self.list = false,
            "deshacer" => self.step(true),
            "cierra" => self.close(),
            "tira" => self.pulling = Some(Instant::now()),
            _ => {
                let (prop, value) = what.split_once('=').unwrap_or_default();
                if let Some((p, _)) = crate::lienzo_touch::PROPS.iter().find(|(p, _)| *p == prop) {
                    self.set(&[(p, value.into())], false);
                } else if prop == "arrastra" && let Some((p, _)) = crate::lienzo_touch::PROPS.iter().find(|(p, _)| *p == value) {
                    self.drag = Some(Drag { prop: p, from: Pos2::ZERO, start: Vec2::ZERO, axes: [false; 2] });
                }
            }
        }
        self.tint();
    }

    // --- Escribir encima -------------------------------------------------------------------------------------------------

    /// Empieza a escribir encima del texto elegido, si es lo único que tiene dentro.
    pub fn write(&mut self, page: &Page) {
        let Some(t) = self.touch.target().filter(|t| t.facts.alone) else { return };
        self.writing = true;
        let args = vec![t.selector.as_str().into(), t.facts.path.as_str().into(), true.into()];
        page.js(World::Arusty, "", "(s, p, on) => arustyTouch.write(s, p, on)", args, Box::new(|_| {}));
    }

    /// El punto `at` de la vista cae en lo elegido.
    pub fn holds(&self, at: Pos2) -> bool {
        self.now.rect.is_some_and(|r| r.expand(2.0).contains(at))
    }

    /// Acaba de escribir. `keep`: con lo escrito; si no, como estaba.
    pub fn wrote(&mut self, page: &Page, keep: bool) {
        self.writing = false;
        let tell = self.teller();
        page.js(World::Arusty, "", "() => arustyTouch.write('', '', false)", vec![], Box::new(move |r| {
            let text = parse(r).as_str().map(|s| clean(s, 2000));
            tell(In::Wrote(Some(text.filter(|_| keep).unwrap_or_default())));
        }));
        self.dirty = true;
    }

    // --- Cambiar valores -------------------------------------------------------------------------------------------------

    /// Cambia propiedades de lo elegido. `held`: el gesto sigue.
    pub(super) fn set(&mut self, edits: &[(&'static str, String)], held: bool) {
        self.touch.set(edits, held);
        (self.dirty, self.said) = (true, None);
    }

    /// El valor que se ve de `prop`: el de la página o, si acaba de cambiar y aún no ha contestado, el puesto.
    pub(super) fn px(&self, prop: &str) -> f32 {
        let written = self.touch.change(prop).filter(|c| c.real.is_empty()).and_then(|c| number(&c.after));
        written.or_else(|| self.now.values.get(prop).and_then(|v| number(v))).unwrap_or(0.0)
    }

    pub(super) fn behind(&self) -> Option<[u8; 3]> {
        self.now.behind
    }

    pub(super) fn now_value(&self, prop: &str) -> &str {
        match self.touch.change(prop) {
            Some(c) if c.real.is_empty() => &c.after,
            _ => self.now.values.get(prop).map_or("", String::as_str),
        }
    }

    /// De qué tipo es una medida, para sugerir los valores de la web.
    pub(super) fn kind(prop: &str) -> Option<Kind> {
        match prop {
            "border-radius" => Some(Kind::Radius),
            "font-size" => Some(Kind::Size),
            p if p.starts_with("margin") || p.starts_with("padding") || p.ends_with("gap") => Some(Kind::Space),
            _ => None,
        }
    }

    /// Lo elegido no se ve ahora en la página: se ha ocultado o ya no existe.
    pub(super) fn missing(&self) -> bool {
        self.now.rect.is_none() && !self.dirty && !self.asking.load(Ordering::Relaxed) && !self.opening
    }

    /// Dónde está lo elegido en la pantalla.
    pub(super) fn place(&self, s: &Stage) -> Option<Rect> {
        // La respuesta de la página llega un poco después que su imagen: se corrige con lo que se ha desplazado.
        let r = self.now.rect?.translate(self.now.scroll - s.scroll);
        Some(Rect::from_min_size(s.origin + r.min.to_vec2() * s.scale, r.size() * s.scale))
    }

    // --- Tiradores ---------------------------------------------------------------------------------------------------------

    /// El elemento elegido con sus tiradores. Van delante de la página: lo que se arrastra no le llega.
    pub fn handles(&mut self, ui: &egui::Ui, look: &Look, s: &Stage) {
        let Some(el) = self.place(s) else { return };
        let p = ui.painter().with_clip_rect(s.seen);
        if self.writing {
            return draw::outline(&p, look, el.expand(3.0), false);
        }
        let box_tab = self.tab == Tab::Box && !self.list;
        let k = s.scale;
        let pad = SIDES.map(|side| self.px(&format!("padding-{side}")) * k);
        let mar = SIDES.map(|side| self.px(&format!("margin-{side}")) * k);
        if box_tab {
            let lit = self.drag.as_ref().map(|d| d.prop).or(self.hover);
            for i in 0..4 {
                band(&p, look, edge_band(el, pad, i, true), true, lit == Some(PADDINGS[i]));
                band(&p, look, edge_band(el, mar, i, false), false, lit == Some(MARGINS[i]));
            }
        }
        draw::outline(&p, look, el, false);
        self.hover = None;
        if box_tab {
            for i in 0..4 {
                // En un elemento muy pequeño los de dentro se pisarían: para él están los números de la tarjeta.
                if el.width() >= 34.0 && el.height() >= 26.0 {
                    self.grip(ui, &p, look, s, PADDINGS[i], grip_at(el, pad, i, true));
                }
                self.grip(ui, &p, look, s, MARGINS[i], grip_at(el, mar, i, false));
            }
            if self.touch.target().is_some_and(|t| !t.facts.inline) {
                self.grip(ui, &p, look, s, "width", Rect::from_center_size(el.max, Vec2::splat(12.0)));
            }
        }
        if self.tab == Tab::Border && !self.list {
            let r = self.px("border-radius") * k;
            let at = el.min + Vec2::splat(r.clamp(9.0, (el.width().min(el.height()) / 2.0).max(9.0)));
            self.grip(ui, &p, look, s, "border-radius", Rect::from_center_size(at, Vec2::splat(12.0)));
        }
        if let Some(d) = &self.drag {
            self.figure(&p, look, s, el, d.prop, mar);
        }
    }

    fn grip(&mut self, ui: &egui::Ui, p: &egui::Painter, look: &Look, s: &Stage, prop: &'static str, at: Rect) {
        let mine = self.drag.as_ref().is_some_and(|d| d.prop == prop);
        // Mientras se arrastra uno, los demás no se pintan: se ve lo que cambia.
        if !mine && (self.drag.is_some() || !s.seen.contains(at.center())) {
            return;
        }
        // Solo arrastrar: con `click_and_drag`, egui espera a que se mueva 6 puntos y los retoques de un píxel no salen.
        let r = ui.interact(at.expand(3.0), egui::Id::unique(("lienzo-tirador", prop)), Sense::drag());
        let cursor = match prop {
            "width" => egui::CursorIcon::ResizeNwSe,
            "border-radius" => egui::CursorIcon::ResizeNwSe,
            p if p.ends_with("top") || p.ends_with("bottom") => egui::CursorIcon::ResizeVertical,
            _ => egui::CursorIcon::ResizeHorizontal,
        };
        if r.hovered() || mine {
            ui.ctx().set_cursor_icon(cursor);
            self.hover = Some(prop);
        }
        if r.drag_started() {
            self.active = if prop == "width" { self.active } else { prop };
        }
        if r.drag_started() {
            let start = if prop == "width" { vec2(self.px("width"), self.px("height")) } else { Vec2::splat(self.px(prop)) };
            self.drag = Some(Drag { prop, from: ui.input(|i| i.pointer.press_origin()).unwrap_or(at.center()), start, axes: [false; 2] });
            self.touch.rest();
        }
        grip_shape(p, look, at, prop, r.hovered() || mine);
        if mine {
            self.pull(ui, &r, s.scale);
        }
        if r.drag_stopped() {
            self.drag = None;
            self.touch.rest();
        }
    }

    /// Arrastra el tirador en marcha: los valores de la web tiran de él (`Alt`: sin imán) y `Shift` mueve también el lado de enfrente.
    fn pull(&mut self, ui: &egui::Ui, r: &Response, scale: f32) {
        let (Some(at), mods) = (r.interact_pointer_pos(), ui.input(|i| i.modifiers)) else { return };
        let Some(d) = &mut self.drag else { return };
        let by = (at - d.from) / scale;
        let (prop, start) = (d.prop, d.start);
        if prop == "width" {
            let raw = at - d.from;
            d.axes = [d.axes[0] || raw.x.abs() > 4.0, d.axes[1] || raw.y.abs() > 4.0];
            let axes = d.axes;
            let mut size = (start + by).max(Vec2::splat(1.0)).round();
            if mods.shift && start.x > 0.0 {
                size.y = (size.x * start.y / start.x).round();
            }
            let mut edits = vec![];
            if axes[0] {
                edits.push(("width", css_px(size.x, None)));
            }
            if axes[1] || (mods.shift && axes[0]) {
                edits.push(("height", css_px(size.y, None)));
            }
            if !edits.is_empty() {
                self.set(&edits, true);
            }
            return;
        }
        let toward = match prop {
            "border-radius" => (by.x + by.y) / 2.0,
            "margin-top" => -by.y,
            "margin-bottom" => by.y,
            "margin-left" => -by.x,
            "margin-right" => by.x,
            "padding-top" => by.y,
            "padding-bottom" => -by.y,
            "padding-left" => by.x,
            _ => -by.x,
        };
        let value = start.x + toward;
        self.slide(prop, value, if mods.alt { 0.0 } else { 4.0 / scale }, mods.shift, true);
    }

    /// Pone `prop` en `value`, o en el valor de la web que tenga a `reach` píxeles. `both`: también el lado de enfrente.
    pub(super) fn slide(&mut self, prop: &'static str, value: f32, reach: f32, both: bool, held: bool) {
        // Solo un margen puede ser negativo.
        let value = if prop.starts_with("margin") { value } else { value.max(0.0) };
        let near = Desk::kind(prop).filter(|_| reach > 0.0).and_then(|k| self.scale.near(k, value, reach)).cloned();
        // Al volver con el ratón a donde estaba, el valor de antes, con sus decimales.
        let was = self.touch.target().and_then(|t| number(t.facts.values.get(prop)?)).filter(|w| held && (w - value).abs() < 0.5);
        let css = near.map_or_else(|| css_px(was.unwrap_or(if held { value.round() } else { value }), None), |s| css_px(s.value, s.var.as_deref()));
        let mut edits = vec![(prop, css.clone())];
        if both && let Some(o) = opposite(prop) {
            edits.push((o, css));
        }
        self.set(&edits, held);
    }

    /// La cifra de lo que se arrastra, encima del elemento y de su margen: no tapa los tiradores.
    fn figure(&self, p: &egui::Painter, look: &Look, s: &Stage, el: Rect, prop: &'static str, margin: [f32; 4]) {
        let (name, more) = if prop == "width" {
            (format!("{} × {}", spoken(self.px("width")), spoken(self.px("height"))), "ancho × alto".to_string())
        } else {
            let var = self.touch.change(prop).and_then(|c| c.after.strip_prefix("var(")?.strip_suffix(')').map(String::from));
            (format!("{} px", spoken(self.px(prop))), var.unwrap_or_else(|| crate::lienzo_touch::label(prop).into()))
        };
        let around = Rect::from_min_max(el.min - vec2(0.0, margin[0].max(18.0)), el.max + vec2(0.0, margin[2].max(18.0)));
        draw::tag(p, look, around.intersect(s.seen), s.seen.shrink(6.0), &name, &more);
    }
}

fn opposite(prop: &str) -> Option<&'static str> {
    [MARGINS, PADDINGS].iter().find_map(|l| Some(l[(l.iter().position(|p| *p == prop)? + 2) % 4]))
}

/// La franja del lado `i` (arriba, derecha, abajo, izquierda) de `el`: el relleno, por dentro, o el margen, por fuera.
fn edge_band(el: Rect, size: [f32; 4], i: usize, inside: bool) -> Rect {
    let [t, r, b, l] = size.map(|v| v.max(0.0));
    if inside {
        let (t, b) = (t.min(el.height()), b.min(el.height()));
        match i {
            0 => Rect::from_min_max(el.min, pos2(el.right(), el.top() + t)),
            1 => Rect::from_min_max(pos2(el.right() - r, el.top() + t), pos2(el.right(), el.bottom() - b)),
            2 => Rect::from_min_max(pos2(el.left(), el.bottom() - b), el.max),
            _ => Rect::from_min_max(pos2(el.left(), el.top() + t), pos2(el.left() + l, el.bottom() - b)),
        }
    } else {
        match i {
            0 => Rect::from_min_max(pos2(el.left() - l, el.top() - t), pos2(el.right() + r, el.top())),
            1 => Rect::from_min_max(pos2(el.right(), el.top()), pos2(el.right() + r, el.bottom())),
            2 => Rect::from_min_max(pos2(el.left() - l, el.bottom()), pos2(el.right() + r, el.bottom() + b)),
            _ => Rect::from_min_max(pos2(el.left() - l, el.top()), pos2(el.left(), el.bottom())),
        }
    }
}

/// Dónde va el tirador de un lado: en medio de su franja, sin pegarse al borde aunque la franja sea estrecha.
fn grip_at(el: Rect, size: [f32; 4], i: usize, inside: bool) -> Rect {
    let mut off = (size[i].max(0.0) / 2.0).max(if inside { 7.0 } else { 9.0 });
    let across = if i.is_multiple_of(2) { el.width() } else { el.height() };
    if inside {
        off = off.min((if i.is_multiple_of(2) { el.height() } else { el.width() }) / 2.0 - 4.0);
    }
    let long = (across * 0.4).clamp(8.0, 24.0);
    let out = if inside { -off } else { off };
    let c = el.center();
    match i {
        0 => Rect::from_center_size(pos2(c.x, el.top() - out), vec2(long, 6.0)),
        1 => Rect::from_center_size(pos2(el.right() + out, c.y), vec2(6.0, long)),
        2 => Rect::from_center_size(pos2(c.x, el.bottom() + out), vec2(long, 6.0)),
        _ => Rect::from_center_size(pos2(el.left() - out, c.y), vec2(6.0, long)),
    }
}

/// Verde el relleno, naranja el margen, como en las herramientas de los navegadores.
pub(super) fn band_color(look: &Look, inside: bool) -> Color32 {
    match (look.skin, inside) {
        (Skin::Pixel | Skin::PixelNew | Skin::Cosmic, true) => pix::GOOD,
        (Skin::Pixel | Skin::PixelNew | Skin::Cosmic, false) => pix::ACCENT,
        (_, true) => Color32::from_rgb(0x4c, 0xc3, 0x8a),
        (_, false) => Color32::from_rgb(0xf0, 0x96, 0x4a),
    }
}

fn band(p: &egui::Painter, look: &Look, r: Rect, inside: bool, lit: bool) {
    if r.width() < 0.5 || r.height() < 0.5 {
        return;
    }
    let color = band_color(look, inside);
    p.rect_filled(r, 0.0, color.gamma_multiply(if lit { 0.55 } else { 0.24 }));
}

fn grip_shape(p: &egui::Painter, look: &Look, r: Rect, prop: &str, lit: bool) {
    let color = match prop {
        "width" | "border-radius" => draw::mark_color(look),
        _ => band_color(look, prop.starts_with("padding")),
    };
    let fill = if lit { Color32::WHITE } else { color };
    let r = art::snap(if lit { r.expand(1.0) } else { r });
    if look.skin.is_pixel() {
        let mut c = Canvas::default();
        c.rect(r.left() - 2.0, r.top() - 2.0, r.width() + 4.0, r.height() + 4.0, pix::OUTLINE);
        c.rect(r.left(), r.top(), r.width(), r.height(), fill);
        if !lit {
            c.rect(r.left(), r.bottom() - 2.0, r.width(), 2.0, art::blend(color, Color32::BLACK, 0.35));
        }
        return c.paint(p);
    }
    let round = if prop == "border-radius" { r.width() / 2.0 } else if look.skin == Skin::Clasico { 3.0 } else { 0.0 };
    p.rect_filled(r.expand(1.5), round, Color32::from_black_alpha(170));
    p.rect_filled(r, round, fill);
    if lit {
        p.rect_stroke(r, round, egui::Stroke::new(ACCENT, color), egui::StrokeKind::Outside);
    }
}

/// Lo que se ve de la mesa sobre la página: los tiradores y la tarjeta.
pub fn show(desk: &mut Desk, ui: &egui::Ui, look: &Look, chrome: &Chrome, stage: &Stage, price: Option<f64>, to: bool) -> Option<Act> {
    if let Some(t) = desk.pulling.map(|t| t.elapsed().as_secs_f32()) {
        desk.drag = (t < 6.0).then_some(Drag { prop: "padding-top", from: Pos2::ZERO, start: Vec2::ZERO, axes: [false; 2] });
        desk.slide("padding-top", 30.0 + 20.0 * (t * 3.0).sin(), 0.0, true, true);
        desk.pulling.take_if(|_| t >= 6.0);
        ui.ctx().request_repaint();
    }
    // La página ha pasado a otra dirección: lo elegido no está en ella. Sus retoques siguen en la lista.
    if desk.touch.target().is_some_and(|t| t.url != stage.here) {
        desk.touch.current = None;
        desk.now = Now::default();
    }
    desk.handles(ui, look, stage);
    let act = desk.card(ui, look, chrome, stage, price, to);
    // Al final: en el frame en el que se suelta el ratón aún cambia el valor, y es del mismo gesto.
    if !ui.input(|i| i.pointer.any_down()) {
        desk.touch.rest();
    }
    act
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(100.0, 100.0), vec2(w, h))
    }

    #[test]
    fn los_tiradores_no_se_pisan() {
        for (w, h, pad) in [(75.0, 32.0, 3.0), (34.0, 26.0, 0.0), (600.0, 400.0, 48.0), (120.0, 40.0, 30.0)] {
            let e = el(w, h);
            let inner: Vec<Rect> = (0..4).map(|i| grip_at(e, [pad; 4], i, true)).collect();
            let outer: Vec<Rect> = (0..4).map(|i| grip_at(e, [0.0; 4], i, false)).collect();
            for r in &inner {
                assert!(e.contains_rect(*r), "{w}×{h}: {r:?} se sale");
            }
            for r in &outer {
                assert!(!e.intersects(*r), "{w}×{h}: {r:?} tapa el elemento");
            }
            assert!(!inner[1].intersects(inner[3]) && !inner[0].intersects(inner[2]), "{w}×{h}");
        }
    }

    #[test]
    fn las_franjas_cubren_el_relleno_y_el_margen() {
        let (e, size) = (el(100.0, 50.0), [10.0, 20.0, 5.0, 0.0]);
        assert_eq!(edge_band(e, size, 0, true), Rect::from_min_size(pos2(100.0, 100.0), vec2(100.0, 10.0)));
        assert_eq!(edge_band(e, size, 1, true), Rect::from_min_size(pos2(180.0, 110.0), vec2(20.0, 35.0)));
        assert_eq!(edge_band(e, size, 2, false), Rect::from_min_size(pos2(100.0, 150.0), vec2(120.0, 5.0)));
        assert_eq!(edge_band(e, size, 3, false).width(), 0.0);
        assert_eq!((opposite("margin-top"), opposite("padding-left"), opposite("color")), (Some("margin-bottom"), Some("padding-right"), None));
    }

    #[test]
    fn el_iman_lleva_a_los_valores_de_la_web() {
        let mut d = Desk::new(Arc::new(|| {}));
        d.scale = Scale::read(&json!({ "vars": [{ "name": "--margen", "px": 45 }], "space": [16, 45] }));
        let facts = Facts::read(&json!({ "values": { "padding-top": "3px", "padding-bottom": "3px", "margin-top": "0px" } })).unwrap();
        d.touch.select(Target { selector: "a".into(), facts, ..Default::default() });
        d.slide("padding-top", 43.0, 4.0, true, true);
        assert_eq!(d.touch.changes.iter().map(|c| (c.prop, c.after.as_str())).collect::<Vec<_>>(), [("padding-top", "var(--margen)"), ("padding-bottom", "var(--margen)")]);
        d.slide("padding-top", 43.4, 0.0, false, true);
        assert_eq!(d.touch.change("padding-top").unwrap().after, "43px", "sin imán");
        d.slide("padding-top", 12.5, 0.0, false, false);
        assert_eq!(d.touch.change("padding-top").unwrap().after, "12.5px", "escrita, tal cual");
        d.slide("padding-top", -8.0, 0.0, false, true);
        d.slide("margin-top", -8.0, 4.0, false, false);
        assert_eq!((d.touch.change("padding-top").unwrap().after.as_str(), d.touch.change("margin-top").unwrap().after.as_str()), ("0px", "-8px"));
    }

    /// Claude ha acabado, pero la página está en otro tamaño o en otra dirección: no se puede comprobar, se dice y no se espera
    /// redibujando. Al volver, se comprueba.
    #[test]
    fn sin_poder_comprobar_no_se_queda_esperando() {
        let mut d = Desk::new(Arc::new(|| {}));
        d.touch.select(Target { selector: "a".into(), url: "u".into(), width: 800, facts: Facts::read(&json!({ "values": { "padding-top": "3px" } })).unwrap(), ..Default::default() });
        d.set(&[("padding-top", "12px".into())], false);
        d.sent("doc1");
        let items = |own: &str| json!({ "items": [{ "found": true, "now": { "padding-top": "12px" }, "own": { "padding-top": own } }] });
        d.code = Code::Done(Instant::now() - Duration::from_secs(3), true);
        d.synced(&[0], "doc2", true, 390, &items("3px"));
        assert!(!d.waiting() && d.said.as_ref().is_some_and(|s| s.0.contains("tamaño")), "{:?}", d.said);
        d.synced(&[], "doc3", true, 800, &json!({ "items": [] }));
        assert!(!d.waiting(), "en otra página");
        d.synced(&[0], "doc4", true, 800, &items("12px"));
        assert!(d.touch.changes.is_empty() && d.take_landed(), "al volver, se comprueba");
    }

    /// Con el ratón: el tirador del relleno, el de la esquina y un número de la tarjeta. Sin navegador: la página no contesta.
    #[test]
    fn arrastrar_con_el_raton() {
        use egui::{Event, Modifiers, PointerButton, RawInput};
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        for skin in [Skin::Pixel, Skin::Clasico] {
            let (look, chrome) = (crate::skins::look(skin, &theme, &pal), crate::skins::chrome(skin, &theme, &pal));
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 800.0));
            // Nunca se enseña: no arranca ningún navegador.
            let page = Page::open("http://localhost:1/", crate::chrome::View { w: 640, h: 800, density: 1.0, mobile: false }, false, || {});
            let stage = Stage { page, here: "u".into(), document: String::new(), width: 640, version: 1, scroll: Vec2::ZERO, loading: false, scale: 1.0, origin: Pos2::ZERO, seen: screen, area: screen };
            let values = json!({ "padding-top": "10px", "padding-bottom": "10px", "padding-left": "20px", "margin-top": "0px", "width": "200px", "height": "80px" });
            let mut d = Desk::new(Arc::new(|| {}));
            d.on = true;
            d.scale = Scale::read(&json!({ "space": [24] }));
            d.touch.select(Target { selector: "a".into(), name: "a".into(), url: "u".into(), facts: Facts::read(&json!({ "values": values })).unwrap(), ..Default::default() });
            d.now = Now { rect: Some(Rect::from_min_size(pos2(100.0, 100.0), vec2(200.0, 80.0))), values: read_values(&values), ..Now::default() };
            let ctx = egui::Context::default();
            let frame = |d: &mut Desk, mut events: Vec<Event>, modifiers: Modifiers| {
                events.insert(0, Event::ModifiersChanged(modifiers));
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    show(d, ui, &look, &chrome, &stage, None, true);
                });
                out.textures_delta.clear();
            };
            let drag = |d: &mut Desk, from: Pos2, to: Pos2, m: Modifiers| {
                let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: m };
                for _ in 0..3 {
                    frame(d, vec![Event::PointerMoved(from)], m);
                }
                frame(d, vec![button(from, true)], m);
                for k in 1..=5 {
                    frame(d, vec![Event::PointerMoved(from.lerp(to, k as f32 / 5.0))], m);
                }
                frame(d, vec![button(to, false)], m);
                frame(d, vec![], m);
            };
            let after = |d: &Desk| d.touch.changes.iter().map(|c| (c.prop, c.after.clone())).collect::<Vec<_>>();
            // La franja del relleno de arriba mide 10: su tirador está 7 puntos hacia dentro.
            let top = pos2(200.0, 107.0);
            drag(&mut d, top, top + vec2(0.0, 7.0), Modifiers::NONE);
            assert_eq!(after(&d), [("padding-top", "17px".to_string())], "{skin:?}");
            // Desde 17, y con el imán: a menos de 4 px, el 24 de la web. Con Shift, también el de abajo.
            let top = pos2(200.0, 108.5);
            drag(&mut d, top, top + vec2(0.0, 5.0), Modifiers::SHIFT);
            assert_eq!(after(&d), [("padding-top", "24px".into()), ("padding-bottom", "24px".into())], "{skin:?}");
            d.touch.undo();
            d.touch.undo();
            assert!(after(&d).is_empty(), "cada arrastre es un paso");
            // La esquina: solo el ancho si no se mueve en vertical.
            drag(&mut d, pos2(300.0, 180.0), pos2(340.0, 182.0), Modifiers::NONE);
            assert_eq!(after(&d), [("width", "240px".to_string())], "{skin:?}");
            assert!(d.drag.is_none());
        }
    }
}
