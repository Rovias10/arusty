//! Lo que comparten los dibujos de los mensajes (`chart`, `diagram`, `mermaid`, `blocks`): los colores de la skin, las marcas de
//! cada serie, los textos medidos, lo que se guarda entre frames y el gesto de señalar. `cached` elige el dibujo por el lenguaje
//! del bloque; si su texto no se entiende devuelve `None` y sale el código.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::{Color32, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, Vec2, pos2, vec2};

use crate::config::Theme;
use crate::pixel_art::{Canvas, P};
use crate::skins::Skin;
use crate::themes::mix;
use crate::viewer::rgb;

/// Bytes de un bloque que se dibuja: uno mayor sale como código.
pub const MAX_BYTES: usize = 16 << 10;
/// Caracteres de un rótulo: lo que sobra se cambia por `…`.
const MAX_LABEL: usize = 160;
/// Letra pequeña de un dibujo frente a la de sus rótulos.
pub const SMALLER: f32 = 0.88;

/// Colores de un dibujo con la skin del chat (`None`: el visor).
#[derive(Clone)]
pub struct Ink {
    pub skin: Option<Skin>,
    pub pixel: bool,
    /// Fondo sobre el que va el dibujo.
    pub bg: Color32,
    /// Relleno y borde de una caja dentro del dibujo.
    pub fill: Color32,
    pub border: Color32,
    pub text: Color32,
    pub weak: Color32,
    /// Trazos entre cajas y rayas que casi no se ven.
    pub line: Color32,
    pub grid: Color32,
    /// Bien, atención, mal y destacado: siempre con un icono o una palabra al lado.
    pub good: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub accent: Color32,
    /// Lo importante: ni bien ni mal.
    pub special: Color32,
    pub series: [Color32; SERIES],
}

/// Series con color y marca propios. No se inventa un séptimo color: con más, no hay gráfica.
pub const SERIES: usize = 6;

/// Colores de las series, en orden fijo. Comprobados con el validador de `dataviz` (luminosidad, croma, contraste y distancia entre
/// vecinos con visión normal, protanopia y deuteranopia) sobre los fondos oscuros de los temas, los claros, `pix::INK` y el de
/// «Retro CRT». Cada serie lleva además su marca (`mark`): el color nunca va solo.
const DARK: [u32; SERIES] = [0x338ced, 0xe76624, 0x00a888, 0xd28e05, 0xe24d8b, 0x0aac23];
const LIGHT: [u32; SERIES] = [0x257de0, 0xf47230, 0x00b894, 0xf2a600, 0xee7fac, 0x008a17];
const PIXEL: [u32; SERIES] = [0x8a78f2, 0xe0702f, 0x1fae8a, 0xca8f12, 0xdd5490, 0x3d97e6];
const RETRO: [u32; SERIES] = [0x1f8f4a, 0xd08c22, 0x3a8fd6, 0xe85f5f, 0x17a3a3, 0xb07ae0];

pub fn ink(theme: &Theme, skin: Option<Skin>, bg: Color32) -> Ink {
    use crate::conversation_view::pix;
    let (tb, fg) = (theme.background, theme.foreground);
    let light = crate::themes::is_light(theme);
    let on = |c| rgb(crate::themes::readable(c, &[[bg.r(), bg.g(), bg.b()], tb], if light { [0, 0, 0] } else { [255, 255, 255] }, 4.5));
    let series = |s: [u32; SERIES]| s.map(|v| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
    let base = Ink {
        skin,
        pixel: false,
        bg,
        fill: rgb(mix(tb, fg, 0.1)),
        border: rgb(mix(tb, fg, 0.38)),
        text: rgb(fg),
        weak: on(mix(tb, fg, 0.7)),
        line: rgb(mix(tb, fg, 0.55)),
        grid: rgb(mix(tb, fg, 0.16)),
        good: on(theme.ansi[2]),
        warn: on(theme.ansi[3]),
        bad: on(theme.ansi[1]),
        accent: on(theme.ansi[4]),
        special: on(theme.ansi[5]),
        series: series(if light { LIGHT } else { DARK }),
    };
    match skin {
        Some(Skin::Retro) => {
            let c = crate::skins::chrome(Skin::Retro, theme, &crate::themes::palette(theme));
            Ink { weak: rgb(mix(tb, fg, 0.68)), good: rgb(fg), warn: rgb(c.accent), bad: crate::skins::retro::BAD, accent: rgb(c.env[3]), special: rgb(fg), series: series(RETRO), ..base }
        }
        Some(Skin::Pixel | Skin::PixelNew | Skin::Cosmic) => Ink {
            pixel: true,
            fill: pix::TOOL_BG,
            border: pix::tool_border(),
            weak: pix::dim(),
            line: pix::THREAD,
            grid: pix::EMPTY,
            good: pix::GOOD,
            warn: pix::AMBER,
            bad: pix::BAD,
            accent: pix::USER_BORDER,
            special: pix::TITLE,
            series: series(PIXEL),
            ..base
        },
        _ => base,
    }
}

/// Texto que se lee sobre `fill`: blanco o casi negro, el que más contrasta.
pub fn over(fill: Color32) -> Color32 {
    let l = crate::themes::luminance([fill.r(), fill.g(), fill.b()]);
    if l > 0.179 { Color32::from_rgb(0x12, 0x10, 0x1c) } else { Color32::WHITE }
}

/// Una caja del dibujo: la de la skin o un rectángulo con su borde.
pub fn boxed(p: &egui::Painter, ink: &Ink, r: Rect, fill: Color32, border: Color32) {
    if ink.pixel {
        crate::skins::paint_pixel_box(p, r, fill, border, false);
    } else {
        p.rect(r, 0.0, fill, Stroke::new(1.0, border), egui::StrokeKind::Inside);
    }
}

/// La marca de la serie `k`, de unos 9 puntos: cuadrado, círculo, triángulo, rombo, cruz y raya. Con ella se distinguen sin el
/// color.
pub fn mark(p: &egui::Painter, ink: &Ink, c: Pos2, k: usize, color: Color32) {
    if ink.pixel {
        const M: [&[&str]; SERIES] = [
            &["#####", "#####", "#####", "#####", "#####"],
            &[".###.", "#####", "#####", "#####", ".###."],
            &["..#..", ".###.", ".###.", "#####", "#####"],
            &["..#..", ".###.", "#####", ".###.", "..#.."],
            &["..#..", "..#..", "#####", "..#..", "..#.."],
            &[".....", "#####", "#####", "#####", "....."],
        ];
        let mut cv = Canvas::default();
        cv.sprite((c - Vec2::splat(5.0)).round(), P, M[k % SERIES], |b| (b == b'#').then_some(color));
        cv.paint(p);
        return;
    }
    let r = 4.0;
    let poly = |pts: Vec<Pos2>| Shape::convex_polygon(pts, color, Stroke::NONE);
    p.add(match k % SERIES {
        0 => Shape::rect_filled(Rect::from_center_size(c, Vec2::splat(r * 1.9)), 0.0, color),
        1 => Shape::circle_filled(c, r * 1.05, color),
        2 => poly(vec![c + vec2(0.0, -r * 1.15), c + vec2(r * 1.15, r * 0.9), c + vec2(-r * 1.15, r * 0.9)]),
        3 => poly(vec![c + vec2(0.0, -r * 1.3), c + vec2(r * 1.3, 0.0), c + vec2(0.0, r * 1.3), c + vec2(-r * 1.3, 0.0)]),
        4 => Shape::Vec(vec![Shape::rect_filled(Rect::from_center_size(c, vec2(r * 2.4, r * 0.8)), 0.0, color), Shape::rect_filled(Rect::from_center_size(c, vec2(r * 0.8, r * 2.4)), 0.0, color)]),
        _ => Shape::rect_filled(Rect::from_center_size(c, vec2(r * 2.4, r)), 0.0, color),
    });
}

/// Lado de una marca con su aire.
pub const MARK: f32 = 16.0;

/// Un signo de unos 12 puntos: ✓, ▶, ×, !, un punto o una persona. Se dibuja con formas: las fuentes de egui no los tienen todos.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sign {
    Check,
    Play,
    Cross,
    /// Una «!»: importa mucho, no que haya fallado.
    Bang,
    Dot,
    /// Una persona.
    Person,
}

pub fn sign(p: &egui::Painter, ink: &Ink, c: Pos2, s: Sign, color: Color32) {
    use crate::pixel_art::{CHECK, CROSS, PERSON, PLAY, icon};
    if ink.pixel {
        let mut cv = Canvas::default();
        match s {
            Sign::Check => icon(&mut cv, c, CHECK, color),
            Sign::Play => icon(&mut cv, c + vec2(1.0, 0.0), PLAY, color),
            Sign::Cross => icon(&mut cv, c, CROSS, color),
            Sign::Person => icon(&mut cv, c, PERSON, color),
            Sign::Bang => {
                cv.rect(c.x.round() - 2.0, c.y.round() - 6.0, 4.0, 8.0, color);
                cv.rect(c.x.round() - 2.0, c.y.round() + 4.0, 4.0, 2.0, color);
            }
            Sign::Dot => cv.rect(c.x.round() - 2.0, c.y.round() - 2.0, 4.0, 4.0, color),
        }
        cv.paint(p);
        return;
    }
    let pen = Stroke::new(2.0, color);
    match s {
        Sign::Check => drop(p.line(vec![c + vec2(-4.5, 0.0), c + vec2(-1.5, 3.5), c + vec2(4.5, -3.5)], pen)),
        Sign::Play => drop(p.add(Shape::convex_polygon(vec![c + vec2(-3.0, -4.5), c + vec2(4.5, 0.0), c + vec2(-3.0, 4.5)], color, Stroke::NONE))),
        Sign::Cross => {
            p.line_segment([c + vec2(-3.5, -3.5), c + vec2(3.5, 3.5)], pen);
            p.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], pen);
        }
        Sign::Dot => drop(p.circle_filled(c, 2.0, color)),
        Sign::Bang => {
            p.rect_filled(Rect::from_min_max(c + vec2(-1.25, -5.0), c + vec2(1.25, 1.5)), 0.0, color);
            p.rect_filled(Rect::from_min_max(c + vec2(-1.25, 3.0), c + vec2(1.25, 5.5)), 0.0, color);
        }
        Sign::Person => {
            p.circle_filled(c - vec2(0.0, 4.5), 3.5, color);
            p.rect_filled(Rect::from_min_max(c + vec2(-6.0, 0.5), c + vec2(6.0, 7.0)), egui::CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 }, color);
        }
    }
}

/// Un texto colocado, partido a `wrap` puntos (una palabra más larga también se parte). egui guarda lo ya colocado.
pub fn text(ui: &egui::Ui, t: &str, size: f32, color: Color32, wrap: f32, align: egui::Align) -> Arc<egui::Galley> {
    let font = FontId::new(size, egui::TextStyle::Body.resolve(ui.style()).family);
    let mut job = egui::text::LayoutJob::simple(t.to_string(), font, color, wrap.max(size));
    job.halign = align;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// `text` a la izquierda.
pub fn left(ui: &egui::Ui, t: &str, size: f32, color: Color32, wrap: f32) -> Arc<egui::Galley> {
    text(ui, t, size, color, wrap, egui::Align::LEFT)
}

/// `t` en una línea sin las marcas de Markdown que Claude deja dentro de un bloque y sin caracteres de control.
pub fn label(t: &str) -> String {
    let t = t.trim().replace("**", "").replace('`', "");
    let t: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if t.chars().nth(MAX_LABEL).is_some() { t.chars().take(MAX_LABEL).collect::<String>() + "…" } else { t }
}

/// Una fila de tabla sin su raya del principio ni la del final. Solo una de cada: una celda vacía en una punta también cuenta.
pub fn unpipe(line: &str) -> &str {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    t.strip_suffix('|').unwrap_or(t)
}

/// `t` en minúsculas y sin tildes, para reconocer una palabra clave.
pub fn key(t: &str) -> String {
    let plain = |c| match c {
        'á' => 'a',
        'é' => 'e',
        'í' => 'i',
        'ó' => 'o',
        'ú' | 'ü' => 'u',
        c => c,
    };
    t.trim().to_lowercase().chars().map(plain).collect()
}

/// Lo primero de un enlace que no es una dirección: el texto que se cita. `markdown::parse` quita ese carácter de los enlaces, así que
/// un mensaje no puede escribir uno que cite.
const CITE: char = '\0';

/// El «enlace» que devuelve un dibujo cuando se señala una parte.
pub fn cite(t: &str) -> String {
    format!("{CITE}{}", t.replace(ORDER, " ").split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Lo citado, si `link` sale de `cite`.
pub fn cited(link: &str) -> Option<&str> {
    link.strip_prefix(CITE).filter(|t| !t.starts_with(ORDER))
}

/// Detrás de `CITE`, lo que distingue un botón de una cita. Una cita no lo lleva nunca.
const ORDER: char = '\u{1}';

/// El «enlace» de un botón de un dibujo: qué hace (`lienzo`, `recorrido`) y con qué.
pub fn order(what: &str, with: &str) -> String {
    format!("{CITE}{ORDER}{what}{ORDER}{with}")
}

/// Lo que pide `link`, si sale de `order`.
pub fn ordered(link: &str) -> Option<(&str, &str)> {
    link.strip_prefix(CITE)?.strip_prefix(ORDER)?.split_once(ORDER)
}

/// El cuadro de escribir con la cita detrás de lo que ya tenía: `sobre "caché < 10 min": `. Señalar dos veces lo mismo seguido no
/// lo repite.
pub fn quote_into(input: &str, what: &str) -> String {
    let short: String = if what.chars().nth(MAX_LABEL).is_some() { what.chars().take(MAX_LABEL).collect::<String>() + "…" } else { what.to_string() };
    let quote = format!("sobre \"{}\": ", short.replace('"', "'"));
    if input.ends_with(&quote) {
        input.to_string()
    } else if input.trim().is_empty() {
        quote
    } else {
        format!("{}\n{quote}", input.trim_end())
    }
}

/// Una parte del dibujo que se puede señalar: dónde está (desde la esquina del dibujo), lo que se cita y lo que se lee al pasar.
#[derive(Clone, Debug)]
pub struct Hit {
    pub rect: Rect,
    pub cite: String,
    /// Lo que se ve al pasar; vacío, solo el aviso de que se puede citar.
    pub tip: String,
    /// En vez de citar: el enlace que da un clic y lo que dice que hace.
    pub go: Option<(String, &'static str)>,
}

impl Hit {
    pub fn new(rect: Rect, cite: impl Into<String>, tip: impl Into<String>) -> Hit {
        Hit { rect, cite: cite.into(), tip: tip.into(), go: None }
    }

    /// Un clic da `link` y no una cita.
    pub fn goes(self, link: String, says: &'static str) -> Hit {
        Hit { go: Some((link, says)), ..self }
    }
}

/// Reserva el sitio de un dibujo, en el centro si es más estrecho que el mensaje. En el chat acepta clics; arrastrar sigue siendo de
/// la lista y de la selección de texto.
pub fn canvas(ui: &mut egui::Ui, size: Vec2, chat: bool) -> (Rect, Response) {
    let free = ui.available_width() - size.x;
    // Lo que solo no llega por el redondeo del ancho se queda a la izquierda, con su cabecera.
    let free = if free.is_finite() && free > WIDTH_STEP { free } else { 0.0 };
    let (rect, r) = ui.allocate_exact_size(size + vec2(free, 0.0), if chat { Sense::click() } else { Sense::hover() });
    (Rect::from_min_size(rect.min + vec2((free / 2.0).floor(), 0.0), size), r)
}

/// La menor de `hits` bajo el puntero.
pub fn under(r: &Response, origin: Vec2, hits: &[Hit]) -> Option<usize> {
    let p = r.hover_pos()? - origin;
    hits.iter().enumerate().filter(|(_, h)| h.rect.contains(p)).min_by(|a, b| a.1.rect.area().total_cmp(&b.1.rect.area())).map(|(k, _)| k)
}

/// Enseña lo que hay bajo el puntero y, con un clic, lo cita. `over`: lo de `under`.
pub fn point(r: Response, over: Option<&Hit>, chat: bool) -> Option<String> {
    let h = over?;
    let mut tip = h.tip.clone();
    if chat {
        let does = h.go.as_ref().map_or("Clic: citarlo en tu mensaje", |g| g.1);
        tip += &if tip.is_empty() { does.to_string() } else { format!("\n{does}") };
    }
    let clicked = r.clicked();
    if !tip.is_empty() {
        let r = if chat { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r };
        r.on_hover_text_at_pointer(tip);
    }
    (chat && clicked).then(|| h.go.as_ref().map_or_else(|| cite(&h.cite), |g| g.0.clone()))
}

/// El recuadro de lo que se está señalando.
pub fn halo(p: &egui::Painter, ink: &Ink, r: Rect) {
    let c = ink.text;
    if ink.pixel {
        let mut cv = Canvas::default();
        crate::pixel_art::ring(&mut cv, crate::pixel_art::snap(r), &[1.0, 0.0], [Some(c); 4]);
        cv.paint(p);
    } else {
        p.rect_stroke(r, 0.0, Stroke::new(1.5, c), egui::StrokeKind::Outside);
    }
}

/// Un trazo de puntos rectos en la rejilla de «Píxel» o una línea con sus esquinas unidas.
pub fn polyline(p: &egui::Painter, ink: &Ink, pts: &[Pos2], width: f32, color: Color32) {
    if !ink.pixel {
        p.line(pts.to_vec(), Stroke::new(width, color));
        return;
    }
    let mut c = Canvas::default();
    for s in pts.windows(2) {
        let (a, b) = (s[0].round(), s[1].round());
        let d = b - a;
        // Un escalón por columna o por fila, según hacia dónde vaya más.
        let n = (d.x.abs().max(d.y.abs()) / P).ceil().clamp(1.0, 4000.0) as i32;
        let side = ((width / P).round() * P).max(P);
        for k in 0..=n {
            let q = a + d * (k as f32 / n as f32);
            c.rect((q.x / P).round() * P - side / 2.0, (q.y / P).round() * P - side / 2.0, side, side, color);
        }
    }
    c.paint(p);
}

/// Un color por lo que dice, no por su valor: se resuelve al pintar con el `Ink` de la skin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Text,
    Weak,
    Line,
    Grid,
    Good,
    Warn,
    Bad,
    Accent,
    Bg,
    Fill,
    Series(usize),
    /// El color de una serie casi transparente: el relleno de un área.
    Wash(usize),
    /// Lo que se lee sobre el relleno de una serie.
    Over(usize),
    /// Casi negro, sobre un relleno claro en todas las skins.
    Dark,
}

impl Ink {
    pub fn tone(&self, t: Tone) -> Color32 {
        match t {
            Tone::Text => self.text,
            Tone::Weak => self.weak,
            Tone::Line => self.line,
            Tone::Grid => self.grid,
            Tone::Good => self.good,
            Tone::Warn => self.warn,
            Tone::Bad => self.bad,
            Tone::Accent => self.accent,
            Tone::Bg => self.bg,
            Tone::Fill => self.fill,
            Tone::Series(k) => self.series[k % SERIES],
            Tone::Wash(k) => self.series[k % SERIES].gamma_multiply(0.2),
            // En «Píxel» la marca llena la barra: en negro parecería un agujero.
            Tone::Over(k) if self.pixel => crate::pixel_art::blend(self.series[k % SERIES], Color32::BLACK, 0.6),
            Tone::Over(k) => over(self.series[k % SERIES]),
            Tone::Dark => Color32::from_rgb(0x12, 0x10, 0x1c),
        }
    }
}

/// La punta de una flecha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Head {
    None,
    Arrow,
    /// Triángulo hueco: «es un».
    Triangle,
    /// Rombo lleno («está hecho de») y hueco («tiene»).
    Diamond,
    Hollow,
    /// Una × : el mensaje se pierde.
    Cross,
    /// Dos rayas en ángulo: no se espera respuesta.
    Open,
}

/// Lo que ocupa una punta a lo largo de su flecha.
pub fn head_len(ink: &Ink, h: Head) -> f32 {
    match h {
        Head::None | Head::Open | Head::Cross => 0.0,
        Head::Arrow => if ink.pixel { 12.0 } else { 9.0 },
        Head::Triangle | Head::Diamond | Head::Hollow => 14.0,
    }
}

/// Pinta una punta en `tip`; `dir` es hacia dónde mira.
pub fn head(p: &egui::Painter, ink: &Ink, tip: Pos2, dir: Vec2, h: Head, color: Color32) {
    let side = dir.rot90();
    let len = head_len(ink, h);
    let edge = Stroke::new(if ink.pixel { 2.0 } else { 1.5 }, color);
    match h {
        Head::None => {}
        Head::Arrow if ink.pixel => {
            // Escalones de 3 píxeles: cuatro columnas, cada una más corta.
            for (k, h) in [7.5, 5.5, 3.5, 1.5].into_iter().enumerate() {
                let base = tip - dir * (len - 3.0 * k as f32);
                let r = Rect::from_two_pos(base - side * h, base + dir * 3.0 + side * h);
                p.rect_filled(Rect::from_min_max((r.min + Vec2::splat(0.01)).floor(), (r.max + Vec2::splat(0.01)).floor()), 0.0, color);
            }
        }
        Head::Arrow => drop(p.add(Shape::convex_polygon(vec![tip, tip - dir * len + side * 5.0, tip - dir * len - side * 5.0], color, Stroke::NONE))),
        Head::Triangle => drop(p.add(Shape::convex_polygon(vec![tip, tip - dir * len + side * 7.0, tip - dir * len - side * 7.0], ink.bg, edge))),
        Head::Diamond | Head::Hollow => {
            let mid = tip - dir * len / 2.0;
            p.add(Shape::convex_polygon(vec![tip, mid + side * 5.0, tip - dir * len, mid - side * 5.0], if h == Head::Diamond { color } else { ink.bg }, edge));
        }
        Head::Cross => {
            let c = tip - dir * 5.0;
            for s in [1.0, -1.0] {
                p.line_segment([c + (dir + side * s) * 5.0, c - (dir + side * s) * 5.0], Stroke::new(2.0, color));
            }
        }
        Head::Open => {
            for s in [1.0, -1.0] {
                p.line_segment([tip, tip - dir * 8.0 + side * s * 5.0], Stroke::new(2.0, color));
            }
        }
    }
}

/// Una pieza de un dibujo, con las coordenadas desde su esquina de arriba a la izquierda.
#[derive(Clone, Debug)]
pub enum Prim {
    /// `at`: el borde de arriba, a la izquierda o en el centro según `align`.
    Text { at: Pos2, text: String, size: f32, tone: Tone, wrap: f32, align: egui::Align },
    Box { rect: Rect, fill: Tone, border: Tone },
    Fill { rect: Rect, tone: Tone },
    Image { rect: Rect, tex: egui::TextureId },
    /// Una barra de datos: con volumen en «Píxel».
    Bar { rect: Rect, k: usize },
    Mark { at: Pos2, k: usize, tone: Tone },
    Sign { at: Pos2, sign: Sign, tone: Tone },
    Path { pts: Vec<Pos2>, width: f32, tone: Tone },
    /// Una recta a trazos, horizontal o vertical.
    Dash { from: Pos2, to: Pos2, tone: Tone },
    Head { tip: Pos2, dir: Vec2, head: Head, tone: Tone },
    /// Lo que hay entre una línea y la altura `base`.
    Area { pts: Vec<Pos2>, base: f32, k: usize },
    /// Un trozo de anillo, de `from` a `to` vueltas desde arriba y en el sentido del reloj.
    Sector { center: Pos2, inner: f32, outer: f32, from: f32, to: f32, k: usize },
}

/// Un dibujo ya colocado: se calcula una vez por texto y ancho, y en cada frame solo se pintan las piezas que se ven.
#[derive(Default)]
pub struct Scene {
    pub size: Vec2,
    pub prims: Vec<Prim>,
    pub hits: Vec<Hit>,
    /// Lo que lee un lector de pantalla.
    pub alt: String,
    /// Al pasar, una raya vertical en el centro de lo señalado (líneas y áreas) en vez de un recuadro, con estas marcas encima.
    pub cross: Option<Vec<Vec<(Pos2, usize)>>>,
    /// El anillo, para saber sobre qué trozo está el puntero: centro, radios y dónde acaba cada uno, en vueltas.
    pub ring: Option<(Pos2, f32, f32, Vec<f32>)>,
}

/// Coloca un `Scene` midiendo los textos con las letras de `ui`.
pub struct Pen<'a> {
    pub ui: &'a egui::Ui,
    pub scene: Scene,
}

impl<'a> Pen<'a> {
    pub fn new(ui: &'a egui::Ui) -> Pen<'a> {
        Pen { ui, scene: Scene::default() }
    }

    pub fn measure(&self, t: &str, size: f32, wrap: f32) -> Vec2 {
        left(self.ui, t, size, Color32::WHITE, wrap).size()
    }

    /// Añade un texto y devuelve lo que ocupa. Con `Align::Center`, `at` es el centro de su borde de arriba.
    pub fn text(&mut self, at: Pos2, t: &str, size: f32, tone: Tone, wrap: f32, align: egui::Align) -> Vec2 {
        let s = self.measure(t, size, wrap);
        self.push(Prim::Text { at, text: t.to_string(), size, tone, wrap, align });
        s
    }

    pub fn left(&mut self, at: Pos2, t: &str, size: f32, tone: Tone, wrap: f32) -> Vec2 {
        self.text(at, t, size, tone, wrap, egui::Align::LEFT)
    }

    pub fn push(&mut self, p: Prim) {
        self.scene.prims.push(p);
    }

    /// El título, si lo hay, y la altura donde sigue el dibujo.
    pub fn title(&mut self, t: &str, size: f32, wrap: f32) -> f32 {
        if t.is_empty() { 0.0 } else { self.left(Pos2::ZERO, t, size * 1.08, Tone::Text, wrap).y + 8.0 }
    }

    pub fn done(mut self, size: Vec2, alt: String) -> Scene {
        (self.scene.size, self.scene.alt) = (size.ceil(), alt);
        self.scene
    }
}

impl Prim {
    /// Entre qué alturas pinta, más o menos: para saltarse lo que no se ve. Un texto, solo dónde empieza.
    fn rows(&self) -> (f32, f32) {
        match self {
            Prim::Text { at, size, text, wrap, .. } => (at.y, at.y + size * 1.6 * (text.lines().count() as f32 + text.len() as f32 * size * 0.7 / wrap.max(*size))),
            Prim::Box { rect, .. } | Prim::Fill { rect, .. } | Prim::Image { rect, .. } | Prim::Bar { rect, .. } => (rect.top(), rect.bottom()),
            Prim::Mark { at, .. } | Prim::Sign { at, .. } | Prim::Head { tip: at, .. } => (at.y - 14.0, at.y + 14.0),
            Prim::Path { pts, .. } | Prim::Area { pts, .. } => pts.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.y), a.1.max(p.y))),
            Prim::Dash { from, to, .. } => (from.y.min(to.y) - 1.0, from.y.max(to.y) + 1.0),
            Prim::Sector { center, outer, .. } => (center.y - outer, center.y + outer),
        }
    }

    fn paint(&self, ui: &egui::Ui, ink: &Ink, o: Vec2) {
        let p = ui.painter();
        match self {
            Prim::Text { at, text: t, size, tone, wrap, align } => {
                let g = text(ui, t, *size, ink.tone(*tone), *wrap, *align);
                p.galley(*at + o, g, ink.tone(*tone));
            }
            Prim::Box { rect, fill, border } => boxed(p, ink, rect.translate(o), ink.tone(*fill), ink.tone(*border)),
            Prim::Fill { rect, tone } => {
                let r = rect.translate(o);
                p.rect_filled(if ink.pixel { crate::pixel_art::snap(r) } else { r }, 0.0, ink.tone(*tone));
            }
            Prim::Image { rect, tex } => drop(p.image(*tex, rect.translate(o), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE)),
            Prim::Bar { rect, k } => bar(p, ink, rect.translate(o), ink.series[k % SERIES]),
            Prim::Mark { at, k, tone } => mark(p, ink, *at + o, *k, ink.tone(*tone)),
            Prim::Sign { at, sign: s, tone } => sign(p, ink, *at + o, *s, ink.tone(*tone)),
            Prim::Path { pts, width, tone } => {
                let pts: Vec<Pos2> = pts.iter().map(|q| *q + o).collect();
                polyline(p, ink, &pts, *width, ink.tone(*tone));
            }
            Prim::Dash { from, to, tone } => dash(p, ink, *from + o, *to + o, ink.tone(*tone)),
            Prim::Head { tip, dir, head: h, tone } => head(p, ink, *tip + o, *dir, *h, ink.tone(*tone)),
            Prim::Area { pts, base, k } => {
                let color = ink.tone(Tone::Wash(*k));
                let mut m = egui::Mesh::default();
                for q in pts {
                    m.colored_vertex(*q + o, color);
                    m.colored_vertex(pos2(q.x, *base) + o, color);
                }
                for n in 0..pts.len().saturating_sub(1) as u32 * 2 {
                    m.add_triangle(n, n + 1, n + 2);
                }
                // Cada tramo son los vértices 2n, 2n+1, 2n+2 y 2n+3: dos triángulos seguidos.
                p.add(Shape::mesh(m));
            }
            Prim::Sector { center, inner, outer, from, to, k } => sector(p, ink, *center + o, (*inner, *outer), (*from, *to), ink.series[k % SERIES]),
        }
    }
}

/// Una recta a trazos.
fn dash(p: &egui::Painter, ink: &Ink, a: Pos2, b: Pos2, color: Color32) {
    let (len, dir) = ((b - a).length(), (b - a).normalized());
    let w = if ink.pixel { P } else { 1.5 };
    let mut at = 0.0;
    // Una recta no mide más que la vista: lo que no se ve lo recorta egui.
    while at < len && at < 20_000.0 {
        let end = (at + 5.0).min(len);
        p.rect_filled(Rect::from_two_pos(a + dir * at, a + dir * end).expand2(vec2(dir.y.abs(), dir.x.abs()) * w / 2.0), 0.0, color);
        at += 9.0;
    }
}

/// Una barra de datos: plana o, en «Píxel», con su filo claro y su canto oscuro.
fn bar(p: &egui::Painter, ink: &Ink, r: Rect, color: Color32) {
    use crate::pixel_art::blend;
    if !ink.pixel {
        let round = if ink.skin.is_none() { 3 } else { 0 };
        p.rect_filled(r, egui::CornerRadius { ne: round, se: round, ..Default::default() }, color);
        return;
    }
    let r = crate::pixel_art::snap(r);
    let mut c = Canvas::default();
    c.rect(r.left(), r.top(), r.width(), r.height(), color);
    if r.height() > P * 3.0 {
        c.rect(r.left(), r.top(), r.width(), P, blend(color, Color32::WHITE, 0.4));
        c.rect(r.left(), r.bottom() - P, r.width(), P, blend(color, Color32::BLACK, 0.35));
    }
    c.paint(p);
}

/// Un trozo de anillo, con un hueco fino a cada lado.
fn sector(p: &egui::Painter, ink: &Ink, c: Pos2, (inner, outer): (f32, f32), (from, to): (f32, f32), color: Color32) {
    use std::f32::consts::TAU;
    let whole = to - from > 0.999;
    if ink.pixel {
        // En celdas de 4 puntos: cada fila, un rectángulo por tramo.
        let s = P * 2.0;
        let n = (outer / s).ceil() as i32;
        let mut cv = Canvas::default();
        let c = c.round();
        for y in -n..n {
            let mut run: Option<i32> = None;
            for x in -n..=n {
                let d = vec2((x as f32 + 0.5) * s, (y as f32 + 0.5) * s);
                let (r, turn) = (d.length(), turn(d));
                let gap = if whole { 0.0 } else { s * 0.5 / (r.max(1.0) * TAU) };
                let inside = x < n && r <= outer && r >= inner && turn >= from + gap && turn < to - gap;
                match (inside, run) {
                    (true, None) => run = Some(x),
                    (false, Some(a)) => {
                        cv.rect(c.x + a as f32 * s, c.y + y as f32 * s, (x - a) as f32 * s, s, color);
                        run = None;
                    }
                    _ => {}
                }
            }
        }
        cv.paint(p);
        return;
    }
    let steps = ((to - from) * 96.0).ceil().max(2.0) as u32;
    let mut m = egui::Mesh::default();
    for k in 0..=steps {
        let t = k as f32 / steps as f32;
        for r in [inner, outer] {
            // El hueco mide lo mismo cerca del centro que en el borde.
            let gap = if whole { 0.0 } else { 1.0 / (r * TAU) };
            let (a, b) = (from + gap, (to - gap).max(from + gap));
            let angle = (a + (b - a) * t) * TAU;
            m.colored_vertex(c + vec2(angle.sin(), -angle.cos()) * r, color);
        }
    }
    for n in 0..steps * 2 {
        m.add_triangle(n, n + 1, n + 2);
    }
    p.add(Shape::mesh(m));
}

/// Las vueltas desde arriba, en el sentido del reloj, hasta la dirección `d`: de 0 a 1.
fn turn(d: Vec2) -> f32 {
    (d.x.atan2(-d.y) / std::f32::consts::TAU).rem_euclid(1.0)
}

impl Scene {
    fn over(&self, r: &Response, o: Vec2) -> Option<usize> {
        if let (Some((c, inner, outer, ends)), Some(p)) = (&self.ring, r.hover_pos()) {
            let d = p - o - *c;
            if d.length() >= *inner && d.length() <= *outer {
                let t = turn(d);
                return ends.iter().position(|e| t < *e);
            }
        }
        under(r, o, &self.hits)
    }

    /// Lo pinta y devuelve lo señalado con un clic. Con una barra si no cabe.
    pub fn show(&self, ui: &mut egui::Ui, id: egui::Id, theme: &Theme, ink: &Ink) -> Option<String> {
        if self.size.x > ui.available_width() + 0.5 {
            crate::table::wide(ui, id, theme, |ui| self.paint(ui, ink))
        } else {
            self.paint(ui, ink)
        }
    }

    fn paint(&self, ui: &mut egui::Ui, ink: &Ink) -> Option<String> {
        let chat = ink.skin.is_some();
        let (rect, r) = canvas(ui, self.size, chat);
        if !ui.is_rect_visible(rect) {
            return None;
        }
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &self.alt));
        let o = origin(ui, rect);
        // Mientras se marca texto el recorte es infinito, y moverlo da `NaN`: no se pintaría nada.
        let clip = crate::sidebar::view_rect(ui).translate(-o);
        for p in &self.prims {
            let (top, bottom) = p.rows();
            if bottom >= clip.top() - 2.0 && top <= clip.bottom() + 2.0 {
                p.paint(ui, ink, o);
            }
        }
        let over = self.over(&r, o);
        if let Some(k) = over {
            let h = self.hits[k].rect.translate(o);
            match &self.cross {
                Some(marks) => {
                    let x = h.center().x.round();
                    ui.painter().vline(x, h.y_range(), Stroke::new(1.0, ink.weak));
                    for (at, k) in marks.get(k).into_iter().flatten() {
                        let at = *at + o;
                        ui.painter().circle_filled(at, 8.0, ink.bg);
                        mark(ui.painter(), ink, at, *k, ink.series[k % SERIES]);
                    }
                }
                None => halo(ui.painter(), ink, h),
            }
        }
        point(r, over.map(|k| &self.hits[k]), chat)
    }
}

/// Un dibujo ya leído y colocado para un ancho.
pub enum Drawn {
    Flow(Box<crate::diagram::Diagram>),
    Scene(Scene),
    Tree(crate::blocks::Tree),
}

/// Un trozo de un mensaje que aún está llegando.
#[derive(Debug, PartialEq)]
pub enum Piece<'a> {
    /// Texto, sin leer su Markdown.
    Text(&'a str),
    /// Un bloque que se dibuja y ya está entero: su lenguaje, lo que sigue a él y su texto.
    Whole(&'a str, &'a str),
    /// Uno que sigue llegando: no se dibuja a medias. También uno entero de los que esperan al mensaje acabado (`in_chat`).
    Coming(&'static str),
}

/// Parte un mensaje a medias por los bloques que se dibujan. Lo que ya ha salido no cambia al llegar más texto: solo el último
/// trozo.
pub fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out = vec![];
    // Desde dónde hay texto sin sacar, y el bloque de código abierto: dónde empieza su texto y su lenguaje. Uno que se abre con cuatro
    // comillas no se cierra con tres: lo de dentro es un ejemplo.
    let mut ticks = 3;
    let (mut from, mut open): (usize, Option<(usize, usize, &str)>) = (0, None);
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let (start, t) = (at, line.trim());
        at += line.len();
        let rest = t.trim_start_matches('`');
        let n = t.len() - rest.len();
        if n < if open.is_some() { ticks } else { 3 } {
            continue;
        }
        match open {
            None if !line.ends_with('\n') => {
                // El lenguaje aún se está escribiendo: esa línea espera.
                out.push(Piece::Text(text[from..start].trim_end_matches('\n')));
                from = text.len();
            }
            None => (open, ticks) = (Some((start, at, rest)), n),
            Some((_, body, lang)) if rest.is_empty() => {
                let name = lang.split_whitespace().next().unwrap_or_default();
                if let Some(shown) = kind(lang) {
                    let fence = open.map_or(body, |o| o.0);
                    out.push(Piece::Text(text[from..fence].trim_end_matches('\n')));
                    out.push(if in_chat(lang) { Piece::Coming(shown) } else { Piece::Whole(name, &text[body..start]) });
                    from = at;
                }
                open = None;
            }
            Some(_) => {}
        }
    }
    match open.and_then(|(fence, _, lang)| Some((fence, kind(lang)?))) {
        Some((fence, name)) => {
            out.push(Piece::Text(text[from..fence].trim_end_matches('\n')));
            out.push(Piece::Coming(name));
        }
        None => out.push(Piece::Text(&text[from..])),
    }
    out.retain(|p| !matches!(p, Piece::Text(t) if t.trim().is_empty()));
    out
}

/// Los lenguajes de bloque que se dibujan, con lo que Claude escribe por ellos: el nombre que se enseña. `lang`: todo lo que sigue a
/// las comillas. Un `html` solo es una maqueta si lo dice (`html vivo`): si no, es código para leer o copiar.
pub fn kind(lang: &str) -> Option<&'static str> {
    let lang = key(lang);
    let mut words = lang.split_whitespace();
    let (name, rest) = (words.next()?, words.next().unwrap_or_default());
    Some(match name {
        "html" if matches!(rest, "vivo" | "viva" | "live" | "maqueta") => "maqueta",
        "maqueta" => "maqueta",
        "svg" => "dibujo",
        "recorrido" | "tour" | "visita" => "recorrido",
        "marcas" | "anotaciones" => "marcas",
        "mermaid" => "diagrama",
        "grafica" | "grafico" | "chart" => "gráfica",
        "pasos" | "steps" => "pasos",
        "arbol" | "tree" => "ficheros",
        "comparar" | "comparacion" | "comparativa" | "compare" => "comparar",
        _ => return None,
    })
}

/// Los que solo salen en el chat (`markdown::InChat`): necesitan su carpeta, sus imágenes o el navegador.
pub fn in_chat(lang: &str) -> bool {
    matches!(kind(lang), Some("maqueta" | "dibujo" | "recorrido" | "marcas"))
}

impl Drawn {
    /// Lo dibuja. `bg`: el fondo sobre el que va. Devuelve lo señalado o el enlace pulsado.
    pub fn show(&self, ui: &mut egui::Ui, id: egui::Id, theme: &Theme, skin: Option<Skin>, bg: Color32) -> Option<String> {
        let ink = ink(theme, skin, bg);
        match self {
            Drawn::Flow(d) => d.show(ui, id, theme, &ink),
            Drawn::Scene(s) => s.show(ui, id, theme, &ink),
            Drawn::Tree(t) => t.show(ui, id, &ink),
        }
    }
}

/// Lo guardado en la memoria de egui: la clave de lo que se calculó y el resultado (`None` si el texto no se entiende).
struct Kept<T>(u64, Option<Arc<T>>);

impl<T> Clone for Kept<T> {
    fn clone(&self) -> Self {
        Kept(self.0, self.1.clone())
    }
}

/// El ancho para el que se coloca un dibujo es un múltiplo de estos puntos: al arrastrar el divisor de los paneles no se vuelve a
/// colocar en cada frame. Un diagrama de cajas y flechas cuesta más de colocar que los demás.
const WIDTH_STEP: f32 = 8.0;
const FLOW_STEP: f32 = 32.0;

/// Dibujos que se guardan ya colocados. Con más, se suelta el que lleva más tiempo: si se vuelve a ver, se coloca otra vez.
const KEPT_MAX: usize = 200;

/// Los guardados, del más viejo al más nuevo, y cómo se suelta cada uno.
#[derive(Clone, Default)]
struct Order(std::collections::VecDeque<(egui::Id, Drop)>);
type Drop = fn(&mut egui::util::IdTypeMap, egui::Id);

/// Por debajo de estos puntos un dibujo no se lee: sale el código, que baja de línea en cualquier ancho.
pub const MIN_W: f32 = 160.0;

/// El ancho para el que se coloca un dibujo en `ui`.
fn width(ui: &egui::Ui, step: f32) -> f32 {
    (ui.available_width() / step).floor().max(1.0) * step
}

/// Lo que da `make` para el ancho de `ui`, o `None` si no llega a `MIN_W`. Se vuelve a calcular solo si cambian `what`, el ancho o la
/// letra. Un fallo al leer o colocar un dibujo no puede cerrar la ventana, con todas las sesiones dentro: ese bloque sale como código.
/// En los tests, el pánico se ve.
pub fn memo<T: Send + Sync + 'static>(ui: &egui::Ui, id: egui::Id, what: impl Hash, size: f32, make: impl FnOnce(f32) -> Option<T>) -> Option<Arc<T>> {
    memo_step(ui, id, what, size, WIDTH_STEP, make)
}

fn memo_step<T: Send + Sync + 'static>(ui: &egui::Ui, id: egui::Id, what: impl Hash, size: f32, step: f32, make: impl FnOnce(f32) -> Option<T>) -> Option<Arc<T>> {
    let avail = width(ui, step);
    let mut h = std::hash::DefaultHasher::new();
    what.hash(&mut h);
    (avail.to_bits(), size.to_bits(), ui.pixels_per_point().to_bits(), egui::TextStyle::Body.resolve(ui.style()).family).hash(&mut h);
    let key = h.finish();
    if let Some(Kept(_, d)) = ui.data(|d| d.get_temp::<Kept<T>>(id)).filter(|k| k.0 == key) {
        return d;
    }
    let make = std::panic::AssertUnwindSafe(|| if ui.available_width() < MIN_W { None } else { make(avail) });
    let d = if cfg!(test) { make.0() } else { std::panic::catch_unwind(make).unwrap_or(None) }.map(Arc::new);
    ui.data_mut(|m| {
        m.insert_temp(id, Kept(key, d.clone()));
        let order = &mut m.get_temp_mut_or_default::<Order>(egui::Id::unique("dibujos")).0;
        if !order.iter().any(|o| o.0 == id) {
            order.push_back((id, |m, id| m.remove::<Kept<T>>(id)));
        }
        if order.len() > KEPT_MAX && let Some((old, drop)) = order.pop_front() {
            drop(m, old);
        }
    });
    d
}

/// El dibujo de un bloque ```` ```lang ````, si es de los que se dibujan y su texto se entiende. `files`: los enlaces de un `arbol`.
pub fn cached(ui: &egui::Ui, id: egui::Id, lang: &str, text: &str, files: &[Option<String>], size: f32) -> Option<Arc<Drawn>> {
    let name = kind(lang).filter(|_| !in_chat(lang))?;
    if text.len() > MAX_BYTES {
        return None;
    }
    let light = name != "diagrama" || ["sequenceDiagram", "gantt", "mindmap", "pie"].iter().any(|w| text.trim_start().starts_with(w));
    memo_step(ui, id, (text, files), size, if light { WIDTH_STEP } else { FLOW_STEP }, |avail| {
        Some(match name {
            "diagrama" => crate::mermaid::draw(ui, text, avail, size)?,
            "gráfica" => Drawn::Scene(crate::chart::parse(text)?.place(ui, avail, size)),
            "pasos" => Drawn::Scene(crate::blocks::steps(ui, text, avail, size)?),
            "ficheros" => Drawn::Tree(crate::blocks::Tree::new(text, files, size)?),
            _ => Drawn::Scene(crate::blocks::compare(ui, text, avail, size)?),
        })
    })
}

/// Coordenadas de pantalla en píxeles enteros para el origen de un dibujo.
pub fn origin(ui: &egui::Ui, rect: Rect) -> Vec2 {
    let ppp = ui.pixels_per_point();
    pos2((rect.min.x * ppp).round() / ppp, (rect.min.y * ppp).round() / ppp).to_vec2()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Pinta `add` en una ventana de `width` puntos y da los textos con su sitio.
    pub fn frame(ctx: &egui::Context, width: f32, events: Vec<egui::Event>, mut add: impl FnMut(&mut egui::Ui)) -> Vec<(String, Rect)> {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 2000.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| add(ui));
        out.textures_delta.clear();
        fn walk(s: &Shape, out: &mut Vec<(String, Rect)>) {
            match s {
                Shape::Text(t) => out.push((t.galley.text().to_string(), t.galley.rect.translate(t.pos.to_vec2()))),
                Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut texts = vec![];
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut texts));
        texts
    }

    /// Un clic en `pos`: los eventos de bajar y de soltar.
    pub fn press(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
    }

    pub const SKINS: [Option<Skin>; 7] = [None, Some(Skin::Clasico), Some(Skin::Terminal), Some(Skin::Retro), Some(Skin::Pixel), Some(Skin::PixelNew), Some(Skin::Cosmic)];

    #[test]
    fn la_cita_va_detras_de_lo_escrito_y_no_se_repite() {
        assert_eq!(quote_into("", "caché < 10 min"), "sobre \"caché < 10 min\": ");
        let twice = quote_into(&quote_into("mira", "V: 120 MB"), "V: 120 MB");
        assert_eq!(twice, "mira\nsobre \"V: 120 MB\": ");
        assert_eq!(quote_into("sobre \"a\": no me cuadra", "di \"hola\""), "sobre \"a\": no me cuadra\nsobre \"di 'hola'\": ");
        assert!(quote_into("", &"x".repeat(100_000)).len() < 400);
    }

    #[test]
    fn un_mensaje_no_puede_escribir_una_cita() {
        assert_eq!(cited(&cite("dos\nlíneas")), Some("dos líneas"));
        assert_eq!(cited("https://x"), None);
        for md in ["[x](\0y)", "[x](&#0;y)", "[x](<\0y>)", "[x](%00y)"] {
            for b in crate::markdown::parse(md) {
                let crate::markdown::Block::Para(s) = b else { panic!() };
                assert!(s.iter().filter_map(|s| s.link.as_deref()).all(|l| cited(l).is_none()), "{md:?}: {s:?}");
            }
        }
    }

    /// Un botón no se puede falsificar citando texto que lleve su marca.
    #[test]
    fn una_cita_no_es_un_boton() {
        let o = order("lienzo", "html <b>dos  espacios</b>\n");
        assert_eq!((ordered(&o), cited(&o)), (Some(("lienzo", "html <b>dos  espacios</b>\n")), None));
        let evil = cite("\u{1}lienzo\u{1}html <b>");
        assert_eq!((ordered(&evil), cited(&evil)), (None, Some("lienzo html <b>")));
    }

    #[test]
    fn que_es_una_maqueta() {
        assert_eq!((kind("html"), kind("html vivo"), kind("HTML Vivo"), kind("html linenums"), kind("svg")), (None, Some("maqueta"), Some("maqueta"), None, Some("dibujo")));
        // Mientras llega, y hasta que el mensaje acaba, un hueco.
        assert_eq!(pieces("a\n```html vivo\n<b>"), [Piece::Text("a"), Piece::Coming("maqueta")]);
        assert_eq!(pieces("```html vivo\n<b>\n```\nb"), [Piece::Coming("maqueta"), Piece::Text("b")]);
        assert_eq!(pieces("```html\n<b>\n```\n").len(), 1);
    }

    #[test]
    fn un_mensaje_a_medias_se_parte_por_sus_dibujos() {
        let all = "Mira:\n\n```grafica\na | 1\nb | 2\n```\n\nY el código:\n\n```rust\nlet x;\n```\n\n```pasos\n[x] uno\n```\nfin";
        assert_eq!(pieces(all), [Piece::Text("Mira:"), Piece::Whole("grafica", "a | 1\nb | 2\n"), Piece::Text("\nY el código:\n\n```rust\nlet x;\n```"), Piece::Whole("pasos", "[x] uno\n"), Piece::Text("fin")]);
        // Letra a letra: lo ya dibujado no se quita ni cambia, y nunca se ve un bloque a medias como código.
        let mut before = 0;
        for (n, _) in all.char_indices() {
            let p = pieces(&all[..n]);
            let whole = p.iter().filter(|p| matches!(p, Piece::Whole(..))).count();
            assert!(whole >= before, "{n}: {p:?}");
            before = whole;
            assert!(p.iter().all(|p| !matches!(p, Piece::Text(t) if t.contains("| 1") || t.contains("```g") || t.contains("```p"))), "{n}: {p:?}");
        }
        assert_eq!(pieces("```mermaid\ngraph LR\n"), [Piece::Coming("diagrama")]);
        // Un ejemplo entre cuatro comillas no se dibuja, ni descoloca lo que va detrás.
        let sample = "````md\n```pasos\n[x] uno\n```\n```pasos\n[x] dos\n```\n````";
        assert_eq!(pieces(&format!("{sample}\n```pasos\n[x] tres\n```\n")), [Piece::Text(sample), Piece::Whole("pasos", "[x] tres\n")]);
    }

    /// Una conversación con miles de dibujos no los guarda todos, y uno que se soltó se vuelve a colocar.
    #[test]
    fn no_se_guardan_todos_los_dibujos() {
        let ctx = egui::Context::default();
        let run = |from: usize, to: usize| {
            let mut all = vec![];
            frame(&ctx, 420.0, vec![], |ui| all = (from..to).map(|k| cached(ui, egui::Id::unique(("n", k)), "grafica", "a | 1\nb | 2", &[], 12.0).unwrap()).collect::<Vec<_>>());
            all
        };
        let first = run(0, KEPT_MAX);
        assert!(run(0, KEPT_MAX).iter().zip(&first).all(|(a, b)| Arc::ptr_eq(a, b)), "los que se ven no se vuelven a colocar");
        run(KEPT_MAX, KEPT_MAX * 3);
        assert!(first.iter().all(|d| Arc::strong_count(d) == 1), "los viejos se sueltan");
        assert!(!Arc::ptr_eq(&run(0, 1)[0], &first[0]));
    }

    /// Lo normal, lo vacío y lo absurdo de cada bloque, en Markdown.
    fn every_block() -> Vec<String> {
        let fence = |lang: &str, t: &str| format!("```{lang}\n{t}\n```");
        let long = "palabra-larguísima-sin-espacios".repeat(20);
        let huge = "9".repeat(60);
        let mut out = vec!["| a | b |\n|---|---|\n| x | 1 |\n| y | 2 |".to_string(), format!("| {long} | {long} |\n|---|---|\n| x | {huge} |\n| {long} | -{huge} |"), "> [!NOTE]".into(), format!("> [!WARNING] {long}\n> {long}")];
        for (lang, texts) in [
            ("grafica", vec!["".to_string(), "a | 1\nb | 2".into(), "tipo: lineas\na | 1\nb | 2".into(), "tipo: area\na | -1\nb | -1".into(), "tipo: anillo\na | 1\nb | 2".into(), "tipo: anillo\na | 0,0000000001".into(), "tipo: puntos\nn | x | y\na | 1 | 2\nb | 1 | 2".into(), "tipo: lineas\na | —\nb | 3".into(), format!("titulo: {long}\n{long} | {huge}\nb | -{huge}"), format!("tipo: lineas\n{long} | {huge}\nb | -{huge}"), format!("tipo: anillo\n{long} | {huge} TB\nb | 1 TB"), format!("tipo: puntos\n{huge} | -{huge}\n1 | 1"), "a | NaN\nb | inf".into(), "tipo: puntos\na | 5\nb | —".into()]),
            ("pasos", vec!["".into(), "[x] uno\n[>] dos\n[!] tres\n[ ] cuatro".into(), format!("[x] {long} | {long}\n[ ] b"), "[".into(), "[x".into(), "1.".into()]),
            ("arbol", vec!["".into(), "src/\n  a.rs  # nuevo\n  b.rs".into(), format!("{long}/\n  {long}  # {long}"), "├──".into(), "..".into(), "/".into(), (0..60).map(|n| format!("{}d/\n", " ".repeat(n))).collect()]),
            ("recorrido", vec!["".into(), "a.rs:1-3 | x\nb.rs | y".into(), format!("{long}/{long}.rs:9 | {long}"), format!("a.rs:{huge} | x"), "a.rs:0".into()]),
            ("marcas", vec!["".into(), "40%,20% | x\n10%,10% 30%x20% | y\n1%,1% > 90%,90% | z".into(), format!("{huge},{huge} {huge}x{huge} | {long}"), format!("imagen: {long}\n1,1 | x")]),
            ("comparar", vec!["".into(), "# a\n- x\n# b\n- y".into(), format!("# {long}\n- {long}\n# b\n+ y"), "|".into(), "# a\n# b".into()]),
            ("mermaid", vec![
                "".into(),
                "graph LR\nA --> B".into(),
                format!("graph LR\nA[{long}] -->|{long}| B"),
                "sequenceDiagram\nA->>B: hola\nB-->>A: y".into(),
                "sequenceDiagram\nA->>A: x\nNote over A: n\ndeactivate A\nactivate A".into(),
                "sequenceDiagram\nparticipant A".into(),
                format!("sequenceDiagram\nA->>B: {long}\nNote left of A: {long}"),
                "sequenceDiagram\n-->>".into(),
                "stateDiagram-v2\n[*] --> A\nA --> [*]".into(),
                "stateDiagram-v2\n-->".into(),
                "classDiagram\nA <|-- B\nA : +x".into(),
                "classDiagram\n--".into(),
                format!("classDiagram\nclass A {{\n{long}\n}}"),
                "erDiagram\nA ||--o{ B : x".into(),
                "erDiagram\n||--||".into(),
                "erDiagram\nñ|--||é".into(),
                "gantt\nA : 2026-12-01, 3d\nB : 5d".into(),
                "gantt\nA : 2026-12-01, 0d".into(),
                "gantt\nA : 1900-01-01, 100y\nB : 100y\nC : 100y".into(),
                "gantt\nA : 2026-02-31, 3d".into(),
                "gantt\nA : 9999-01-01, 3d".into(),
                format!("gantt\nsection {long}\n{long} : 2026-12-01, 1m"),
                format!("gantt\nA : 2026-12-01, {huge}d"),
                "mindmap\n  a\n    b\n    c".into(),
                format!("mindmap\n  {long}\n    {long}"),
                "mindmap\n  ((\n    ))((".into(),
                "pie\n\"a\" : 1\n\"b\" : 0".into(),
                format!("pie title {long}\n\"a\" : {huge}"),
            ]),
        ] {
            out.extend(texts.iter().map(|t| fence(lang, t)));
        }
        out
    }

    /// Un mensaje no puede cerrar la ventana: ningún bloque, solo o dentro de uno o dos avisos, entra en pánico a ningún ancho, y desde
    /// 200 puntos ninguno se sale.
    #[test]
    fn ningun_bloque_entra_en_panico_ni_se_sale() {
        let quote = |t: &str| format!("> [!WARNING]\n{}", t.lines().map(|l| format!("> {l}\n")).collect::<String>());
        for md in every_block() {
            for (deep, md) in [md.clone(), quote(&md), quote(&quote(&md))].into_iter().enumerate() {
                let mut blocks = crate::markdown::parse(&md);
                crate::conversation_view::in_chat(&mut blocks, std::path::Path::new("/tmp"), 0, &[]);
                for skin in [None, Some(Skin::Clasico), Some(Skin::Pixel)] {
                    let ctx = egui::Context::default();
                    for width in [1.0f32, 32.0, 80.0, 200.0, 420.0, 1200.0] {
                        for _ in 0..2 {
                            let mut wide = 0.0;
                            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))), ..Default::default() };
                            let mut out = ctx.run_ui(input, |ui| {
                                let area = egui::UiBuilder::new().max_rect(Rect::from_min_size(Pos2::ZERO, vec2(width, 900.0)));
                                let r = ui.scope_builder(area, |ui| blocks.iter().enumerate().for_each(|(i, b)| drop(crate::viewer::block_ui(ui, i, b, None, 13.0, &Theme::default(), true, skin))));
                                wide = r.response.rect.width();
                            });
                            out.textures_delta.clear();
                            assert!(width < 200.0 || wide <= width + 1.0, "{skin:?}, {deep} avisos, {width}: ocupa {wide}: {:.200}", md);
                        }
                    }
                }
            }
        }
    }

    /// Los textos de un dibujo se leen sobre el fondo de cada skin y las series se distinguen del fondo.
    #[test]
    fn colores_legibles_en_todas_las_skins_y_temas() {
        for name in crate::themes::NAMES {
            let base = crate::themes::by_name(name).unwrap();
            for skin in SKINS {
                let mut t = base.clone();
                if let Some(s) = skin {
                    let l = crate::skins::look(s, &t, &crate::themes::palette(&t));
                    (t.background, t.foreground) = (l.bg, l.fg);
                }
                let bg = if skin.is_some_and(Skin::is_pixel) { crate::conversation_view::pix::INK } else { rgb(t.background) };
                let i = ink(&t, skin, bg);
                let c = |x: Color32| crate::themes::contrast([x.r(), x.g(), x.b()], [bg.r(), bg.g(), bg.b()]);
                for (what, x) in [("texto", i.text), ("atenuado", i.weak), ("bien", i.good), ("atención", i.warn), ("mal", i.bad), ("destacado", i.accent), ("importante", i.special)] {
                    assert!(c(x) >= 4.45, "{name} {skin:?} {what}: {:.2}", c(x));
                }
                // En los temas claros, los colores vivos no llegan a 3:1: por eso cada valor va escrito y cada serie lleva su marca.
                let least = if crate::themes::is_light(&t) { 1.7 } else { 2.9 };
                assert!(i.series.iter().all(|s| c(*s) >= least), "{name} {skin:?}: {:?}", i.series.map(c));
            }
        }
    }
}
