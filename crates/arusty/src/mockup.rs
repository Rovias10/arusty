//! Maquetas vivas dentro de un mensaje: un bloque `html vivo` o `svg` de Claude, pintado por el navegador del Lienzo en una página
//! encerrada (`chrome::Page::open_sealed`: ahí está la barrera, no aquí). Se toca con el ratón; el teclado solo es suyo tras un clic
//! en un campo, y la rueda, tras un clic dentro y mientras el ratón no salga.
//!
//! Todas están en un `Stage`, en la memoria de egui. Solo `LIVE_MAX` tienen página a la vez, las que se ven primero; las demás enseñan
//! su última imagen. `App` llama a `end_frame` tras cada frame: lo que no se ha pintado en él se para. Sin nadie tocándola, una se para
//! a los `chrome::DOZE`. Un SVG sin guiones se dibuja una vez y suelta su página.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use egui::{Color32, Event, Pos2, Rect, Sense, Vec2, pos2, vec2};
use serde_json::{Value, json};

use crate::chrome::{Page, Phase, View, World};
use crate::config::Theme;
use crate::figure::ink;
use crate::lienzo_input::{self as input, Typed};
use crate::skins::Skin;
use crate::themes::scale::{S1, S2, SMALL, TEXT};
use crate::viewer::rgb;

/// Maquetas con página a la vez: cada una es un proceso del navegador.
const LIVE_MAX: usize = 3;
/// Imágenes que se guardan de las que ya no se ven.
const IMAGES_MAX: usize = 8;
/// Maquetas de las que se recuerda el alto.
const KNOWN_MAX: usize = 100;
/// Alto mientras no se sabe el suyo, y sus límites. Una más alta se desplaza por dentro.
const START_H: f32 = 200.0;
const MIN_H: f32 = 32.0;
const MAX_H: f32 = 480.0;
/// Lo que tiene que llevar a la vista para abrirse: al pasar de largo por veinte no se abre ninguna.
const SETTLE: Duration = Duration::from_millis(150);
/// Un bloque mayor sale como código.
pub const MAX_BYTES: usize = 256 << 10;

/// El teclado es de la maqueta que tiene un campo elegido.
pub fn keys_id() -> egui::Id {
    egui::Id::unique("maqueta-teclado")
}

/// Un SVG que hace algo más que estar: guiones, animaciones o HTML dentro.
pub fn moves(svg: &str) -> bool {
    let t = svg.to_ascii_lowercase();
    // Un manejador: ` onclick=`.
    let handler = |(i, _): (usize, &str)| {
        // Primero lo de delante: en `ononon…` solo se mira la primera, y el recorrido no se dispara.
        t[..i].ends_with(|c: char| c.is_whitespace() || "/\"'".contains(c)) && {
            let rest = t[i + 2..].trim_start_matches(|c: char| c.is_ascii_lowercase());
            rest.len() + 2 < t.len() - i && rest.trim_start().starts_with('=')
        }
    };
    ["<script", "<animate", "<set", "@keyframes", "animation:", "<foreignobject"].iter().any(|w| t.contains(w)) || t.match_indices("on").any(handler)
}

/// El documento de una maqueta: lo de Claude con los colores del mensaje de partida. Lo que ella diga manda (`:where` no pesa nada).
fn document(text: &str, svg: bool, light: bool, [bg, fg, accent]: [Color32; 3]) -> String {
    let hex = |c: Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
    let scheme = if light { "light" } else { "dark" };
    let own = if svg { "body{margin:0;text-align:center}body>svg{max-width:100%;max-height:480px;height:auto}" } else { "" };
    format!(
        "<!doctype html><meta charset=utf-8><style>:where(html){{color-scheme:{scheme};background:{};color:{};accent-color:{};font:14px system-ui,sans-serif}}:where(body){{margin:8px}}{own}</style>{text}",
        hex(bg),
        hex(fg),
        hex(accent),
    )
}

/// El documento de una maqueta para el Lienzo, con los colores de la skin.
pub fn for_lienzo(text: &str, svg: bool, theme: &Theme, skin: Skin) -> String {
    let look = crate::skins::look(skin, theme, &crate::themes::palette(theme));
    let bg = if skin.is_pixel() { crate::conversation_view::pix::INK } else { rgb(look.bg) };
    let ink = ink(theme, Some(skin), bg);
    document(text, svg, crate::themes::is_light(theme) && !skin.is_pixel(), [bg, rgb(look.fg), ink.accent])
}

/// Lo que contesta la página.
enum In {
    Height(f32),
    Typing(bool),
    Copied(String),
}

struct Mock {
    key: u64,
    /// Se suelta en cuanto está dibujada.
    still: bool,
    page: Option<Page>,
    /// Lo que se le ha dicho a la página (`Page::show`).
    shown: bool,
    tex: Option<egui::TextureHandle>,
    /// Con la que se hizo `tex`: otro ancho u otros colores piden otra imagen.
    made: Option<(View, u64)>,
    view: View,
    /// Alto del contenido, y los cambios de alto sin que nadie la toque: una que crece con su ventana no acaba nunca.
    h: f32,
    grown: u8,
    /// El último frame en el que se ha pintado, y desde cuándo se ve sin parar.
    tick: u64,
    since: Instant,
    /// El usuario la quiere viva: ha pasado el ratón o ha hecho clic.
    wanted: bool,
    /// Se paró sola (`Phase::Down`): hasta que alguien lo pida, no vuelve.
    down: Option<String>,
    measured: u64,
    measured_at: Option<Instant>,
    measuring: Arc<AtomicBool>,
    /// La imagen que había al cambiar el tamaño: hasta la siguiente no se mide nada.
    resized: u64,
    inbox: Arc<Mutex<Vec<In>>>,
    held: Option<egui::PointerButton>,
    clicks: (u32, Option<(Instant, Pos2)>),
    next_move: Option<Value>,
    moving: Arc<AtomicBool>,
    /// Tras un clic dentro y hasta que el ratón sale, la rueda es suya si no cabe entera.
    inside: bool,
    typing: bool,
}

impl Mock {
    fn drop_page(&mut self) {
        (self.page, self.shown, self.typing, self.inside, self.held, self.next_move) = (None, false, false, false, None, None);
        self.moving = Arc::default();
        self.measuring = Arc::default();
        (self.measured, self.measured_at, self.resized) = (0, None, 0);
    }

    fn show(&mut self, on: bool) {
        if let Some(p) = self.page.as_ref().filter(|_| self.shown != on) {
            p.show(on);
            self.shown = on;
        }
    }
}

type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Stage {
    wake: Option<Wake>,
    list: Vec<Mock>,
    tick: u64,
    /// Por qué no se puede poner ninguna a funcionar: sale su código.
    missing: Option<&'static str>,
}

fn stage(ctx: &egui::Context) -> Arc<Mutex<Stage>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Stage>>>(egui::Id::unique("maquetas")).clone())
}

fn lock(s: &Mutex<Stage>) -> MutexGuard<'_, Stage> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

/// `wake` pide un frame desde otro hilo.
pub fn install(ctx: &egui::Context, wake: impl Fn() + Send + Sync + 'static) {
    lock(&stage(ctx)).wake = Some(Arc::new(wake));
}

/// Pide un frame desde otro hilo, con lo que puso `install`.
pub fn waker(ctx: &egui::Context) -> Wake {
    lock(&stage(ctx)).wake.clone().unwrap_or_else(|| Arc::new(|| {}))
}

/// Por qué no se puede ver ninguna viva, si es así.
pub fn missing(ctx: &egui::Context) -> Option<&'static str> {
    lock(&stage(ctx)).missing
}

/// Vuelve a buscar el navegador.
pub fn look_again(ctx: &egui::Context) {
    lock(&stage(ctx)).missing = None;
}

/// Quién se queda con página: de `list` (a la vista, con página, falta su imagen, querida, en uso), a cuál hay que quitársela para
/// dársela a `k`. `Some(None)`: hay sitio. `None`: espera.
fn seat(list: &[Seat], k: usize) -> Option<Option<usize>> {
    if list.iter().filter(|s| s.open).count() < LIVE_MAX {
        return Some(None);
    }
    let me = &list[k];
    // Primero, una que ya no se ve; si no, una ya dibujada que nadie toca, y solo para una que lo necesita más.
    let gone = list.iter().enumerate().filter(|(_, s)| s.open && !s.seen).min_by_key(|(_, s)| s.last).map(|(i, _)| i);
    let idle = || list.iter().enumerate().filter(|(_, s)| s.open && s.seen && !s.empty && !s.busy).min_by_key(|(_, s)| s.last).map(|(i, _)| i);
    gone.or_else(|| if me.empty || me.wanted { idle() } else { None }).map(Some)
}

#[derive(Clone, Debug, Default)]
struct Seat {
    seen: bool,
    open: bool,
    empty: bool,
    wanted: bool,
    busy: bool,
    last: u64,
}

/// Tras cada frame: para las que no se han pintado en él y reparte las páginas.
pub fn end_frame(ctx: &egui::Context) {
    let s = stage(ctx);
    let mut s = lock(&s);
    if s.list.is_empty() {
        return;
    }
    let tick = s.tick;
    s.tick += 1;
    for m in s.list.iter_mut().filter(|m| m.tick != tick) {
        m.show(false);
        (m.wanted, m.typing, m.inside, m.held) = (false, false, false, None);
    }
    // Las imágenes de las que hace más que no se ven.
    let mut old: Vec<(u64, usize)> = s.list.iter().enumerate().filter(|(_, m)| m.tex.is_some() && m.tick != tick).map(|(i, m)| (m.tick, i)).collect();
    old.sort_unstable();
    for (_, i) in old.iter().take(old.len().saturating_sub(IMAGES_MAX)) {
        s.list[*i].tex = None;
        s.list[*i].drop_page();
    }
    while s.list.len() > KNOWN_MAX {
        let Some(i) = s.list.iter().enumerate().filter(|(_, m)| m.tick != tick).min_by_key(|(_, m)| m.tick).map(|(i, _)| i) else { break };
        s.list.remove(i);
    }
}

/// Lo que se ha pulsado en una maqueta parada o rota.
fn cover(ui: &egui::Ui, rect: Rect, ink: &crate::figure::Ink, title: &str, text: &str) {
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let font = egui::FontId::new(TEXT, egui::TextStyle::Body.resolve(ui.style()).family);
    let small = egui::FontId::new(SMALL, font.family.clone());
    let a = p.layout(title.into(), font, ink.text, rect.width() - S2 * 4.0);
    let b = p.layout(text.into(), small, ink.weak, rect.width() - S2 * 4.0);
    let size = vec2(a.size().x.max(b.size().x), a.size().y + S1 + b.size().y);
    let card = Rect::from_center_size(rect.center(), size + Vec2::splat(S2 * 2.0));
    crate::figure::boxed(&p, ink, card, ink.fill, ink.border);
    p.galley(pos2(card.center().x - a.size().x / 2.0, card.top() + S2).round(), a.clone(), ink.text);
    p.galley(pos2(card.center().x - b.size().x / 2.0, card.top() + S2 + a.size().y + S1).round(), b, ink.weak);
}

/// Pinta la maqueta de `text` en el ancho que queda. `svg`: es un SVG. `fill`: el fondo del mensaje.
#[allow(clippy::too_many_arguments)]
pub fn show(ui: &mut egui::Ui, id: egui::Id, text: &str, svg: bool, theme: &Theme, skin: Option<Skin>, fill: Color32) {
    let stage = stage(ui.ctx());
    let mut stage = lock(&stage);
    let stage = &mut *stage;
    let ink = ink(theme, skin, fill);
    let ppp = ui.ctx().pixels_per_point();
    let hash = |v: &dyn Fn(&mut std::hash::DefaultHasher)| {
        let mut h = std::hash::DefaultHasher::new();
        v(&mut h);
        h.finish()
    };
    let key = hash(&|h| (id, text).hash(h));
    let colors = hash(&|h| (fill, ink.text, ink.accent).hash(h));
    let (tick, k) = (stage.tick, stage.list.iter().position(|m| m.key == key));
    let k = k.unwrap_or_else(|| {
        let view = View { w: 0, h: START_H as u32, density: ppp, mobile: false };
        stage.list.push(Mock { key, still: svg && !moves(text), page: None, shown: false, tex: None, made: None, view, h: START_H, grown: 0, tick: 0, since: Instant::now(), wanted: false, down: None, measured: 0, measured_at: None, measuring: Arc::default(), resized: 0, inbox: Arc::default(), held: None, clicks: (0, None), next_move: None, moving: Arc::default(), inside: false, typing: false });
        stage.list.len() - 1
    });
    let h = stage.list[k].h.clamp(MIN_H, MAX_H).round();
    // El aviso de que se ha parado necesita su sitio.
    let tall = if stage.list[k].down.is_some() { h.max(84.0) } else { h };
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width().floor().max(1.0), tall), Sense::click_and_drag());
    if !ui.is_rect_visible(rect) || rect.width() < 40.0 {
        return;
    }
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, if svg { "Dibujo" } else { "Maqueta" }));
    let rect = Rect::from_min_size((rect.min.to_vec2() * ppp).round().to_pos2() / ppp, rect.size());
    let wake = stage.wake.clone().unwrap_or_else(|| Arc::new(|| {}));
    let now = Instant::now();
    {
        let m = &mut stage.list[k];
        // Lleva un frame sin pintarse: empieza a verse ahora.
        if m.tick + 1 < tick || m.tick == 0 {
            m.since = now;
            m.wanted = m.page.is_some();
        }
        m.tick = tick;
        m.view = View { w: rect.width() as u32, h: h as u32, density: ppp, mobile: false };
        m.wanted |= r.clicked() || r.hovered() && ui.input(|i| i.pointer.is_moving() && i.smooth_scroll_delta == Vec2::ZERO) && m.down.is_none();
        if r.clicked() {
            m.down = None;
        }
        collect(ui, m, &wake);
    }
    // La página: la que tiene, o una nueva si hay sitio.
    let fresh = |m: &Mock| m.tex.is_some() && m.made.is_some_and(|(v, c)| c == colors && v.w == m.view.w && v.density == m.view.density);
    if stage.list[k].page.is_none() && stage.list[k].down.is_none() && stage.missing.is_none() && !(stage.list[k].still && fresh(&stage.list[k])) {
        let seats: Vec<Seat> = stage.list.iter().map(|m| Seat { seen: m.tick + 1 >= tick, open: m.page.is_some(), empty: !fresh(m) || m.page.as_ref().is_some_and(|p| p.state().version == 0), wanted: m.wanted, busy: m.typing || m.held.is_some() || m.inside || m.wanted, last: m.tick }).collect();
        let left = SETTLE.saturating_sub(now.duration_since(stage.list[k].since));
        if !left.is_zero() {
            ui.ctx().request_repaint_after(left);
        } else if let Some(out) = seat(&seats, k) {
            if let Some(out) = out {
                stage.list[out].drop_page();
            }
            let m = &mut stage.list[k];
            let doc = document(text, svg, crate::themes::is_light(theme), [fill, ink.text, ink.accent]);
            let w = wake.clone();
            m.page = Some(Page::open_sealed(&doc, m.view, move || w()));
            (m.made, m.grown) = (Some((m.view, colors)), 0);
        }
    }
    let m = &mut stage.list[k];
    if m.page.is_some() && m.made.is_some_and(|(_, c)| c != colors) {
        // Ha cambiado la skin o el tema: con sus colores nuevos, en el frame siguiente.
        m.drop_page();
        ui.ctx().request_repaint();
    }
    let (mut phase, mut dozing, mut version, mut sharp, mut document, mut loading) = (Phase::Asleep, None, 0, false, String::new(), true);
    if let Some(p) = &m.page {
        let s = p.state();
        (phase, dozing, version, sharp, document, loading) = (s.phase.clone(), s.dozing, s.version, s.sharp, s.document.clone(), s.loading);
    }
    match phase {
        Phase::Missing | Phase::Down(_) if phase == Phase::Missing || phase == Phase::Down(crate::chrome::UNMEASURED.into()) => {
            m.drop_page();
            stage.missing = Some(if phase == Phase::Missing { crate::plataforma::BROWSER_HINT } else { crate::chrome::UNMEASURED });
            ui.ctx().request_repaint();
            return;
        }
        Phase::Down(ref why) => {
            m.down = Some(why.clone());
            m.drop_page();
        }
        // Nadie ha usado el navegador en un rato y se ha cerrado: arranca otra vez con un clic, no por pasar por encima.
        Phase::Asleep if version > 0 && m.tex.is_some() => {
            if r.clicked() {
                m.shown = false;
                m.show(true);
            }
        }
        // Parada por no tocarla: vuelve al pasar el ratón.
        _ if dozing.is_some() => {
            if std::mem::take(&mut m.wanted) {
                m.shown = false;
                m.show(true);
            }
        }
        _ => {
            m.wanted = false;
            m.show(true);
        }
    }
    if let Some((v, _)) = m.made.as_mut().filter(|(v, _)| *v != m.view) {
        *v = m.view;
        if let Some(p) = &m.page {
            p.look(m.view);
            m.resized = version;
        }
    }
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    match &m.tex {
        Some(t) => {
            let [w, h] = t.resolution();
            let img = Rect::from_min_size(rect.min, vec2(rect.width(), rect.width() * h as f32 / w.max(1) as f32));
            p.image(t.id(), img, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        }
        None if m.down.is_none() => {
            crate::figure::boxed(&p, &ink, rect, fill, ink.border);
            p.text(rect.center(), egui::Align2::CENTER_CENTER, if svg { "Dibujando…" } else { "Preparando la maqueta…" }, egui::FontId::new(TEXT, egui::TextStyle::Body.resolve(ui.style()).family), ink.weak);
        }
        None => {}
    }
    if let Some(why) = &m.down {
        p.rect_filled(rect, 0.0, fill.gamma_multiply(0.7));
        cover(ui, rect, &ink, "La maqueta se ha parado", &format!("{why} Un clic la vuelve a poner."));
        r.on_hover_cursor(egui::CursorIcon::PointingHand);
        return;
    }
    if dozing == Some(true) {
        // Se movía: que se vea que la pausa no es suya.
        let g = p.layout_no_wrap("En pausa · pasa el ratón".into(), egui::FontId::new(SMALL, egui::TextStyle::Body.resolve(ui.style()).family), ink.weak);
        let tag = Rect::from_min_size(rect.right_bottom() - g.size() - Vec2::splat(S2 + S1), g.size() + Vec2::splat(S1 * 2.0));
        crate::figure::boxed(&p, &ink, tag, ink.fill, ink.border);
        p.galley(tag.min + Vec2::splat(S1), g, ink.weak);
    }
    let Some(page) = m.page.clone() else { return };
    // El alto, con cada imagen quieta; una que no para de moverse, cada medio segundo.
    let due = sharp || m.measured_at.is_none_or(|t| now.duration_since(t) > Duration::from_millis(500));
    let settled = version > m.resized && !loading && !document.is_empty();
    if settled && due && m.measured != version && !m.measuring.swap(true, Ordering::Relaxed) {
        (m.measured, m.measured_at) = (version, Some(now));
        let (busy, inbox, wake) = (m.measuring.clone(), m.inbox.clone(), wake.clone());
        // Lo que mide el documento; `scrollHeight` nunca baja del alto de la vista, y solo cuenta si se sale de ella.
        let f = "() => { const e = document.documentElement, h = e.scrollHeight > innerHeight ? e.scrollHeight : e.getBoundingClientRect().height; return h > 8 ? h : innerHeight; }";
        page.js(World::Arusty, &document, f, vec![], Box::new(move |r| {
            busy.store(false, Ordering::Relaxed);
            if let Some(h) = r.ok().and_then(|v| v.as_f64()) {
                inbox.lock().unwrap_or_else(|e| e.into_inner()).push(In::Height(h as f32));
                wake();
            }
        }));
    } else if settled && sharp && m.still && m.measured == version && !m.measuring.load(Ordering::Relaxed) && m.h.clamp(MIN_H, MAX_H).round() == h && m.inbox.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        // Dibujado y a su alto: no hace falta más.
        return m.drop_page();
    }
    if m.still || phase_blocks(&page) {
        return menu(ui, m, &page, rect, theme, skin);
    }
    let full = m.h > MAX_H + 1.0;
    mouse(ui, m, &page, &r, rect, &wake);
    wheel(ui, m, &page, &r, rect, full);
    typing(ui, m, &page, rect, &wake);
    if m.typing || m.inside && full {
        crate::figure::halo(&p.with_clip_rect(ui.clip_rect()), &ink, rect);
    }
}

/// Hay un `<select>` abierto: lo demás espera.
fn phase_blocks(page: &Page) -> bool {
    page.state().menu.is_some()
}

/// Lo que ha llegado de la página: imágenes y respuestas.
fn collect(ui: &egui::Ui, m: &mut Mock, wake: &Wake) {
    let Some(page) = &m.page else { return };
    for p in page.take_patches() {
        crate::lienzo::put_patch(ui, &mut m.tex, p, "maqueta");
    }
    for i in std::mem::take(&mut *m.inbox.lock().unwrap_or_else(|e| e.into_inner())) {
        match i {
            In::Height(h) if (h - m.h).abs() >= 1.0 && m.grown < 6 => {
                (m.h, m.grown) = (h, m.grown + 1);
                wake();
            }
            In::Height(_) => {}
            In::Typing(on) => {
                m.typing = on;
                if on {
                    ui.memory_mut(|mem| mem.request_focus(keys_id()));
                }
            }
            In::Copied(t) => ui.ctx().copy_text(t),
        }
    }
}

fn mouse(ui: &egui::Ui, m: &mut Mock, page: &Page, r: &egui::Response, rect: Rect, wake: &Wake) {
    let to_page = |p: Pos2| (p - rect.min).to_pos2();
    let (events, mods) = ui.input(|i| (i.events.clone(), i.modifiers));
    let mut released = false;
    for e in &events {
        match e {
            Event::PointerMoved(p) if r.hovered() || m.held.is_some() => m.next_move = Some(input::mouse("mouseMoved", to_page(*p), None, m.held, 0, mods)),
            Event::PointerButton { pos, button, pressed: true, modifiers } if r.contains_pointer() && rect.contains(*pos) => {
                // Lo que falte por mover, antes: el clic cae donde está el ratón.
                let near = input::mouse("mouseMoved", to_page(*pos), None, None, 0, *modifiers);
                m.next_move = None;
                page.send("Input.dispatchMouseEvent", near);
                let now = Instant::now();
                let again = m.clicks.1.is_some_and(|(t, at)| now.duration_since(t) < Duration::from_millis(400) && at.distance(*pos) < 5.0);
                m.clicks = (if again { m.clicks.0 % 3 + 1 } else { 1 }, Some((now, *pos)));
                (m.held, m.inside, m.grown) = (Some(*button), true, 0);
                page.send("Input.dispatchMouseEvent", input::mouse("mousePressed", to_page(*pos), Some(*button), Some(*button), m.clicks.0, *modifiers));
            }
            Event::PointerButton { pos, button, pressed: false, modifiers } if m.held == Some(*button) => {
                m.held = None;
                if let Some(mv) = m.next_move.take() {
                    page.send("Input.dispatchMouseEvent", mv);
                }
                page.send("Input.dispatchMouseEvent", input::mouse("mouseReleased", to_page(*pos), Some(*button), None, m.clicks.0, *modifiers));
                released = true;
            }
            _ => {}
        }
    }
    if released {
        // El teclado solo si el clic ha dejado elegido un campo: con un botón, lo que se escribe sigue yendo al chat.
        let (inbox, wake) = (m.inbox.clone(), wake.clone());
        let f = "() => { let a = document.activeElement; while (a?.shadowRoot?.activeElement) a = a.shadowRoot.activeElement; return !!a && (a.isContentEditable || a.localName === 'textarea' || a.localName === 'input' && !/^(button|checkbox|radio|submit|reset|range|color|file|image)$/.test(a.type)); }";
        page.js(World::Arusty, "", f, vec![], Box::new(move |r| {
            inbox.lock().unwrap_or_else(|e| e.into_inner()).push(In::Typing(r.is_ok_and(|v| v == true)));
            wake();
        }));
    }
    if r.hovered() || m.held.is_some() {
        ui.ctx().set_cursor_icon(input::cursor(&page.state().cursor));
    } else {
        m.inside = false;
    }
    // Un movimiento cada vez: el siguiente sale cuando la página ha atendido el anterior.
    if let Some(mv) = m.next_move.take_if(|_| !m.moving.swap(true, Ordering::Relaxed)) {
        let (busy, wake) = (m.moving.clone(), wake.clone());
        page.call("Input.dispatchMouseEvent", mv, Box::new(move |_| {
            busy.store(false, Ordering::Relaxed);
            wake();
        }));
    }
}

/// La rueda es del chat, salvo tras un clic dentro de una maqueta que no cabe entera.
fn wheel(ui: &egui::Ui, m: &Mock, page: &Page, r: &egui::Response, rect: Rect, full: bool) {
    if !(m.inside && full) {
        return;
    }
    let (events, at) = ui.input(|i| (i.events.clone(), i.pointer.hover_pos()));
    let Some(at) = at.filter(|_| r.hovered()) else { return };
    let mut by = Vec2::ZERO;
    for e in &events {
        let Event::MouseWheel { unit, delta, modifiers, .. } = e else { continue };
        let lines = match unit {
            egui::MouseWheelUnit::Line => 53.0,
            egui::MouseWheelUnit::Page => rect.height(),
            egui::MouseWheelUnit::Point => 1.0,
        };
        if !modifiers.ctrl {
            by += *delta * lines;
        }
    }
    if by != Vec2::ZERO {
        page.send("Input.dispatchMouseEvent", input::wheel((at - rect.min).to_pos2(), by, egui::Modifiers::NONE));
    }
    // La lista del chat lee la rueda al acabar de pintar sus filas: ya no queda nada.
    ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
}

fn typing(ui: &egui::Ui, m: &mut Mock, page: &Page, rect: Rect, wake: &Wake) {
    if !m.typing {
        return;
    }
    ui.interact(rect, keys_id(), Sense::focusable_noninteractive());
    let outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p)));
    let esc = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let has = ui.memory_mut(|mem| {
        mem.set_focus_lock_filter(keys_id(), egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true });
        if outside || esc {
            mem.surrender_focus(keys_id());
        }
        mem.has_focus(keys_id())
    });
    if !has {
        m.typing = false;
        page.js(World::Arusty, "", "() => { document.activeElement?.blur(); }", vec![], Box::new(|_| {}));
        return;
    }
    m.grown = 0;
    for t in input::typed(&ui.input(|i| i.events.clone())) {
        match t {
            Typed::Send(method, params) => page.send(method, params),
            Typed::Copy(cut) => {
                let (inbox, wake, page2) = (m.inbox.clone(), wake.clone(), page.clone());
                page.js(World::Arusty, "", "() => arustySelection()", vec![], Box::new(move |r| {
                    let Some(t) = r.ok().and_then(|v| v.as_str().map(String::from)).filter(|t| !t.is_empty()) else { return };
                    inbox.lock().unwrap_or_else(|e| e.into_inner()).push(In::Copied(t));
                    if cut {
                        for kind in ["rawKeyDown", "keyUp"] {
                            page2.send("Input.dispatchKeyEvent", json!({ "type": kind, "key": "Delete", "code": "Delete", "windowsVirtualKeyCode": 46 }));
                        }
                    }
                    wake();
                }));
            }
            Typed::Paste(text) => {
                let page2 = page.clone();
                page.js(World::Arusty, "", "t => arustyPaste(t)", vec![text.clone().into()], Box::new(move |r| {
                    if r.is_ok_and(|v| v == true) {
                        page2.send("Input.insertText", json!({ "text": text }));
                    }
                }));
            }
        }
    }
}

/// El menú de un `<select>`: el del navegador no sale en sus imágenes.
fn menu(ui: &egui::Ui, m: &mut Mock, page: &Page, rect: Rect, theme: &Theme, skin: Option<Skin>) {
    let Some(menu) = page.state().menu.clone() else { return };
    let (pal, skin) = (crate::themes::palette(theme), skin.unwrap_or(Skin::Clasico));
    let (look, chrome) = (crate::skins::look(skin, theme, &pal), crate::skins::chrome(skin, theme, &pal));
    let el = menu.rect.translate(rect.min.to_vec2());
    let width = el.width().max(140.0);
    let mut choice = None;
    let id = egui::Id::unique("maqueta-menu");
    let r = crate::lienzo_draw::card(ui.ctx(), id, &look, &chrome, crate::lienzo_draw::Card::Menu, pos2(el.left(), el.bottom() + 2.0), width, None, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            for (i, (text, _, off)) in menu.items.iter().enumerate() {
                let over = ui.rect_contains_pointer(Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 24.0)));
                if crate::lienzo::option_row(ui, &look, &chrome, &crate::lienzo_marks::clean(text, 100), over, i as i64 == menu.index, !off).clicked() && !off {
                    choice = Some(i);
                }
            }
        });
    });
    let esc = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let out = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !r.response.rect.contains(p)));
    if choice.is_some() || esc || out {
        page.choose(choice);
        (m.held, m.next_move) = (None, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_svg_quieto_no_es_uno_que_se_mueve() {
        for still in ["<svg><path d='M0 0'/></svg>", "<svg><text>cada uno = 1, on = 2</text></svg>", "<svg style=\"x\"><g id='once' font-size='3'/></svg>"] {
            assert!(!moves(still), "{still}");
        }
        for alive in ["<svg><script>1</script></svg>", "<svg onload=\"x()\"/>", "<svg><g\nonClick = 'x'/></svg>", "<svg><animate/></svg>", "<svg><style>@keyframes a{}</style></svg>", "<svg><foreignObject/></svg>"] {
            assert!(moves(alive), "{alive}");
        }
        // En el hilo de la interfaz: lo peor que cabe en un bloque se mira en nada.
        let start = Instant::now();
        for worst in ["on".repeat(MAX_BYTES / 2), " on".repeat(MAX_BYTES / 3), format!(" on{}", "a".repeat(MAX_BYTES)), " on ".repeat(MAX_BYTES / 4)] {
            assert!(!moves(&worst));
        }
        assert!(start.elapsed() < Duration::from_millis(400), "{:?}", start.elapsed());
    }

    #[test]
    fn el_documento_lleva_los_colores_de_la_skin_y_lo_de_claude_entero() {
        let c = Color32::from_rgb(1, 2, 255);
        let d = document("<body onload='x()'>hola</body>", false, false, [c, c, c]);
        assert!(d.starts_with("<!doctype html>") && d.contains("background:#0102ff") && d.contains("color-scheme:dark") && d.ends_with("<body onload='x()'>hola</body>"));
        assert!(document("", true, true, [c, c, c]).contains("body>svg"));
    }

    #[test]
    fn solo_unas_pocas_tienen_pagina() {
        let s = |seen, open, empty, last| Seat { seen, open, empty, last, ..Default::default() };
        // Con sitio, cualquiera.
        assert_eq!(seat(&[s(true, true, false, 9), s(true, false, true, 9)], 1), Some(None));
        // Llena: antes la que ya no se ve, y de esas la que hace más.
        let full = [s(true, true, false, 9), s(false, true, false, 4), s(false, true, false, 2), s(true, false, true, 9)];
        assert_eq!(seat(&full, 3), Some(Some(2)));
        // Todas a la vista: una sin imagen se la quita a una ya dibujada, y una ya dibujada no se la quita a nadie.
        let all = |empty| [s(true, true, true, 9), s(true, true, false, 9), s(true, true, true, 9), s(true, false, empty, 9)];
        assert_eq!((seat(&all(true), 3), seat(&all(false), 3)), (Some(Some(1)), None));
        // Con el ratón encima, sí; y a la que se está usando no se le quita.
        let mut l = all(false);
        l[3].wanted = true;
        assert_eq!(seat(&l, 3), Some(Some(1)));
        l[1].busy = true;
        assert_eq!(seat(&l, 3), None);
    }

    #[cfg(unix)]
    struct Bench {
        ctx: egui::Context,
        at: f64,
        /// Lo que se ha desplazado la lista, y lo que hay delante de cada maqueta.
        scroll: f32,
        rects: Vec<Rect>,
        copied: Vec<String>,
    }

    #[cfg(unix)]
    impl Bench {
        fn new() -> Bench {
            Bench { ctx: egui::Context::default(), at: 0.0, scroll: 0.0, rects: vec![], copied: vec![] }
        }

        /// Un frame de una lista con estas maquetas, como la del chat.
        fn frame(&mut self, list: &[(&str, bool)], events: Vec<Event>) {
            self.at += 0.016;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 600.0))), time: Some(self.at), events, ..Default::default() };
            let (mut rects, mut scroll) = (vec![], 0.0);
            let mut out = self.ctx.clone().run_ui(input, |ui| {
                rects.clear();
                let r = egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    for (k, (text, svg)) in list.iter().enumerate() {
                        let top = ui.cursor().min;
                        show(ui, egui::Id::unique(k), text, *svg, &Theme::default(), Some(Skin::Pixel), Color32::BLACK);
                        rects.push(Rect::from_min_max(top, pos2(top.x + ui.available_width(), ui.cursor().min.y)));
                        ui.add_space(20.0);
                    }
                    ui.add_space(3000.0);
                });
                scroll = r.state.clamped_offset().y;
            });
            out.textures_delta.clear();
            (self.rects, self.scroll) = (rects, scroll);
            self.copied.extend(out.platform_output.commands.into_iter().filter_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t) } else { None }));
            end_frame(&self.ctx);
        }

        fn until(&mut self, what: &str, list: &[(&str, bool)], mut f: impl FnMut(&Stage) -> bool) {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                self.frame(list, vec![]);
                let s = stage(&self.ctx);
                let ok = f(&lock(&s));
                if ok {
                    return;
                }
                assert!(Instant::now() < end, "no llega: {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn click(&mut self, list: &[(&str, bool)], pos: Pos2) {
            let press = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            self.frame(list, vec![Event::PointerMoved(pos)]);
            self.frame(list, vec![press(true)]);
            self.frame(list, vec![press(false)]);
        }

        fn wheel(&mut self, list: &[(&str, bool)], y: f32) -> f32 {
            let before = self.scroll;
            self.frame(list, vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, y), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() }]);
            for _ in 0..40 {
                self.frame(list, vec![]);
            }
            self.scroll - before
        }
    }

    #[cfg(unix)]
    fn js(s: &Stage, k: usize, f: &str) -> Value {
        s.list[k].page.as_ref().unwrap().js_wait(World::Main, "", f, vec![]).unwrap()
    }

    /// Una conversación con veinte: con página, las de la vista y como mucho `LIVE_MAX`; las demás enseñan su última imagen.
    #[cfg(unix)]
    #[test]
    fn de_veinte_maquetas_solo_viven_las_que_se_ven() {
        let Some(_turn) = crate::chrome::testable() else { return };
        let texts: Vec<String> = (0..20).map(|k| format!("<div style='height:120px'>{k}</div><script>setInterval(() => document.title++, 50)</script>")).collect();
        let list: Vec<(&str, bool)> = texts.iter().map(|t| (t.as_str(), false)).collect();
        let mut b = Bench::new();
        let mut most = 0;
        b.until("las que se ven, dibujadas", &list, |s| {
            most = most.max(s.list.iter().filter(|m| m.page.is_some()).count());
            let seen: Vec<_> = s.list.iter().filter(|m| m.tick + 1 == s.tick && m.since.elapsed().as_millis() < u128::MAX).collect();
            seen.len() >= 3 && s.list.iter().take(4).all(|m| m.tex.is_some() && (100.0..200.0).contains(&m.h))
        });
        assert!(most <= LIVE_MAX, "{most}");
        // Al bajar, las de arriba se paran.
        b.frame(&list, vec![Event::PointerMoved(pos2(410.0, 300.0))]);
        b.wheel(&list, -1500.0);
        b.until("las de abajo", &list, |s| s.list.iter().any(|m| m.tick + 1 == s.tick && m.key != s.list[0].key && m.tex.is_some()));
        let s = stage(&b.ctx);
        let s = lock(&s);
        assert!(s.list.iter().filter(|m| m.page.is_some()).count() <= LIVE_MAX);
        assert!(s.list.iter().filter(|m| m.shown).all(|m| m.tick + 1 == s.tick), "una que no se ve sigue en marcha");
        assert!(!s.list[0].shown && s.list[0].tex.is_some());
    }

    /// El ratón es suyo; el teclado, solo tras elegir un campo; y la rueda, tras un clic dentro si no cabe entera.
    #[cfg(unix)]
    #[test]
    fn se_toca_sin_quitarle_la_rueda_ni_el_teclado_al_chat() {
        let Some(_turn) = crate::chrome::testable() else { return };
        let html = "<body style='margin:0'><button id=b style='display:block;height:40px;width:100%' onclick='window.n=(window.n||0)+1'>b</button><input id=i style='display:block;height:40px;width:100%;box-sizing:border-box'><div style='height:1200px'></div>";
        let list = [(html, false)];
        let mut b = Bench::new();
        b.until("la maqueta", &list, |s| s.list[0].tex.is_some() && s.list[0].h > MAX_H && s.list[0].page.as_ref().is_some_and(|p| p.state().sharp));
        let at = |b: &Bench, y: f32| b.rects[0].min + vec2(60.0, y);
        assert!((MAX_H..MAX_H + 8.0).contains(&b.rects[0].height()), "tiene un tope de alto");
        // Pasar por encima no cambia de quién es la rueda.
        let p = at(&b, 20.0);
        b.frame(&list, vec![Event::PointerMoved(p)]);
        assert!(b.wheel(&list, -30.0) > 20.0, "la lista se desplaza");
        b.wheel(&list, 60.0);
        // Un botón: hace lo suyo y el teclado sigue siendo del chat.
        let p = at(&b, 20.0);
        b.click(&list, p);
        b.until("el clic", &list, |s| js(s, 0, "() => window.n") == 1);
        for _ in 0..10 {
            b.frame(&list, vec![]);
        }
        assert!(!b.ctx.memory(|m| m.has_focus(keys_id())));
        // Tras el clic, la rueda es suya: no cabe entera.
        assert_eq!(b.wheel(&list, -100.0), 0.0);
        b.until("su desplazamiento", &list, |s| js(s, 0, "() => scrollY").as_f64().unwrap() > 50.0);
        assert_eq!(b.wheel(&list, 300.0), 0.0);
        b.until("la vuelta", &list, |s| js(s, 0, "() => scrollY") == 0.0);
        // Al salir el ratón, del chat otra vez.
        b.frame(&list, vec![Event::PointerMoved(pos2(200.0, 590.0))]);
        b.frame(&list, vec![Event::PointerMoved(p)]);
        assert!(b.wheel(&list, -30.0) > 20.0);
        b.wheel(&list, 60.0);
        // Un campo: ahora sí.
        let p = at(&b, 60.0);
        b.click(&list, p);
        b.until("el teclado", &list, |s| s.list[0].typing);
        assert!(b.ctx.memory(|m| m.has_focus(keys_id())));
        let key = |key: egui::Key, pressed| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Default::default() };
        b.frame(&list, vec![key(egui::Key::A, true), Event::Text("á".into()), key(egui::Key::A, false), Event::Paste("ñ!".into())]);
        b.until("lo escrito", &list, |s| js(s, 0, "() => i.value") == "áñ!");
        js(&lock(&stage(&b.ctx)), 0, "() => i.select()");
        b.frame(&list, vec![Event::Copy]);
        for _ in 0..40 {
            b.frame(&list, vec![]);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(b.copied, ["áñ!"]);
        // `Esc` lo suelta y no llega a nadie más.
        b.frame(&list, vec![key(egui::Key::Escape, true)]);
        b.frame(&list, vec![]);
        assert!(!b.ctx.memory(|m| m.has_focus(keys_id())) && !lock(&stage(&b.ctx)).list[0].typing);
    }

    /// Un SVG sin guiones se dibuja a su alto y suelta su página; no vuelve a pedirla.
    #[cfg(unix)]
    #[test]
    fn un_svg_quieto_no_deja_nada_en_marcha() {
        let Some(_turn) = crate::chrome::testable() else { return };
        let list = [("<svg viewBox='0 0 200 100' width='200' height='100'><rect width='200' height='100' fill='red'/></svg>", true)];
        let mut b = Bench::new();
        b.until("el dibujo", &list, |s| s.list[0].tex.is_some() && s.list[0].page.is_none());
        assert!((95.0..=125.0).contains(&b.rects[0].height()), "{:?}", b.rects);
        for _ in 0..30 {
            b.frame(&list, vec![Event::PointerMoved(b.rects[0].center())]);
            assert!(lock(&stage(&b.ctx)).list[0].page.is_none());
        }
        for _ in 0..5 {
            b.frame(&list, vec![]);
        }
        assert!(!b.ctx.has_requested_repaint(), "quieto, no pide otro frame");
    }
}
