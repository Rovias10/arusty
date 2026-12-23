//! Piezas del cuerpo del visor que pinta cada skin: el fondo y los colores de sus cinco modos (`dress`), la caja donde va
//! un contenido (`well`), los botones con dibujo (`tool`, `tools`) y la línea del pie (`foot`).

use egui::{Color32, FontId, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::config::{Rgb, Theme};
use crate::conversation_view::pix;
use crate::module_view::{caption, style};
use crate::pixel_art::{self as art, Canvas, Level, Sprite};
use crate::skins::{Chrome, Look, PIXEL_PX, Skin};
use crate::themes::{Palette, mix, scale::{LINE, S1, S2, S3, SMALL, TEXT}};
use crate::viewer::rgb;

// Dibujos de los botones: `#` color, `+` más oscuro, `o` más claro.
pub const BACK: Sprite = &["...#...", "..##...", ".######", "#######", ".######", "..##...", "...#..."];
pub const FORWARD: Sprite = art::ARROW;
pub const UP: Sprite = &["...#...", "..###..", ".#####.", "#######", "..###..", "..###..", "..###.."];
pub const LIST: Sprite = &["#.######", "........", "#.######", "........", "#.######", "........", "#.######"];
pub const GRID: Sprite = &["###.###", "#o#.#o#", "###.###", ".......", "###.###", "#o#.#o#", "###.###"];
pub const EYE: Sprite = &["..#####..", ".#.....#.", "#..###..#", "#..#o#..#", "#..###..#", ".#.....#.", "..#####.."];
pub const CLIP: Sprite = &["..####.", ".#....#", ".#.##.#", ".#.##.#", ".#.##.#", ".#..#.#", "..##..#", ".....#.", "..###.."];
pub const COPY: Sprite = &["#####...", "#ooo#...", "#o######", "#o#oooo#", "###oooo#", "..#oooo#", "..#oooo#", "..######"];
pub const OUT: Sprite = &["...#####", "......##", ".....#.#", "####.#..", "#...#...", "#..#..#.", "#.....#.", "#######."];
pub const PLUS: Sprite = &["..##..", "..##..", "######", "######", "..##..", "..##.."];
pub const MINUS: Sprite = &["######", "######"];
pub const FIT: Sprite = &["##...##", "#.....#", "..###..", "..###..", "..###..", "#.....#", "##...##"];
pub const TARGET: Sprite = &["...#...", "..###..", ".#...#.", "##.#.##", ".#...#.", "..###..", "...#..."];
pub const LINES: Sprite = &["########", "........", "#####...", "........", "#######.", "........", "####...."];

/// El tema con el que se pinta el cuerpo del visor (código, Markdown, diffs, conversación) y su paleta. «Clásico» y
/// «Terminal» son el tema del usuario. En las de fondo fijo, los colores son los de la skin: los de un tema claro no se
/// leerían sobre él.
pub fn body(look: &Look, theme: &Theme) -> (Theme, Palette) {
    let mut t = theme.clone();
    (t.background, t.foreground) = (look.bg, look.fg);
    let ansi: [u32; 9] = match look.skin {
        Skin::Clasico | Skin::Terminal => {
            let pal = crate::themes::palette(&t);
            return (t, pal);
        }
        // Fósforo: verdes y ámbares, y un azul frío para distinguir.
        Skin::Retro => [0x0b140e, 0xff6b6b, 0x8dffb0, 0xffb347, 0x7fd4ff, 0xffd08a, 0xb6f5d8, 0x8dffb0, 0x55a874],
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => [0x17132a, 0xff7b7b, 0x5fd98a, 0xffd34a, 0x7ab8ff, 0xc4a6ff, 0x6fe0e8, 0xe8e6ff, 0x9a95c8],
    };
    for (i, v) in ansi.into_iter().enumerate() {
        t.ansi[i] = [(v >> 16) as u8, (v >> 8) as u8, v as u8];
    }
    for i in 9..15 {
        t.ansi[i] = t.ansi[i - 8];
    }
    t.ansi[15] = look.fg;
    t.cursor = look.accent;
    let c = crate::skins::chrome(look.skin, theme, &crate::themes::palette(theme));
    t.selection_bg = if look.skin.is_pixel() { arr(pix::BUTTON) } else { mix(look.bg, look.fg, 0.28) };
    let mut pal = crate::themes::palette(&t);
    pal.weak = rgb(look.weak);
    pal.claude = rgb(look.accent);
    pal.codex = rgb(c.codex);
    if look.skin.is_pixel() {
        (pal.bar_bg, pal.border) = (pix::INK, pix::tool_border());
        (pal.alert, pal.wait, pal.ok) = (pix::BAD, pix::AMBER, pix::GOOD);
    }
    (t, pal)
}

fn arr(c: Color32) -> Rgb {
    [c.r(), c.g(), c.b()]
}

/// Pinta el fondo de la skin en `rect` y deja en `ui` sus colores, su letra y sus barras de desplazamiento. `theme` es el
/// de `body`.
pub fn dress(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, theme: &Theme, rect: Rect) {
    let p = ui.painter();
    p.rect_filled(rect, 0.0, rgb(look.bg));
    match look.skin {
        Skin::Retro => crate::skins::paint_scanlines(p, rect),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::skins::paint_dots(look.skin, ui.ctx(), p, rect),
        _ => {}
    }
    // La raya que lo separa de los paneles.
    p.vline(rect.left(), p.clip_rect().y_range(), Stroke::new(LINE, if look.skin.is_pixel() { pix::tool_border() } else { rgb(mix(look.bg, look.fg, 0.2)) }));
    *ui.visuals_mut() = crate::skins::visuals(look.skin, theme);
    style(ui, look, chrome);
    let v = ui.visuals_mut();
    v.weak_text_color = Some(rgb(look.weak));
    v.hyperlink_color = rgb(theme.ansi[4]);
    v.selection.bg_fill = rgb(theme.selection_bg);
    // El texto de lo elegido, sobre ese relleno.
    v.selection.stroke.color = rgb(look.fg);
    // Las barras: rectas, siempre del mismo ancho, con el tirador del color del texto atenuado.
    let handle = rgb(mix(look.bg, look.fg, 0.32));
    v.widgets.inactive.bg_fill = if look.skin.is_pixel() { pix::INPUT_BORDER } else { handle };
    (v.widgets.hovered.bg_fill, v.widgets.active.bg_fill) = (rgb(look.accent), rgb(look.accent));
    ui.spacing_mut().scroll = egui::style::ScrollStyle { bar_width: S2, handle_min_length: 28.0, bar_inner_margin: S1, bar_outer_margin: 0.0, foreground_color: false, fade: egui::style::ScrollFadeStyle { strength: 0.0, ..Default::default() }, ..egui::style::ScrollStyle::solid() };
}

/// La caja de un contenido (la lista de ficheros, el código, una imagen) en todo el hueco que queda: hundida y con su borde
/// en «Píxel», con una línea en «Clásico» y «Retro», y sin nada en «Terminal».
pub fn well<R>(ui: &mut egui::Ui, look: &Look, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let rect = art::snap(ui.available_rect_before_wrap());
    let p = ui.painter();
    let inset = match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
            let mut c = Canvas::default();
            art::boxed(&mut c, rect, pix::INK, pix::tool_border(), Level::Low);
            c.paint(p);
            S1 + 2.0
        }
        Skin::Clasico | Skin::Retro => {
            let line = if look.skin == Skin::Retro { crate::skins::retro::RULE } else { rgb(mix(look.bg, look.fg, 0.22)) };
            p.rect_stroke(rect, 0.0, Stroke::new(LINE, line), StrokeKind::Inside);
            S1
        }
        Skin::Terminal => 0.0,
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(inset)));
    child.set_clip_rect(rect.shrink(inset.min(3.0)).intersect(ui.clip_rect()));
    let r = add(&mut child);
    ui.allocate_rect(rect, Sense::hover());
    r
}

/// Alto de los botones con dibujo y de las filas de herramientas.
pub const TOOL_H: f32 = 28.0;

/// Un botón con dibujo. `on`: `Some` si es un interruptor.
pub struct Tool<A> {
    pub id: A,
    pub icon: Sprite,
    pub label: &'static str,
    pub tip: &'static str,
    pub on: Option<bool>,
    pub enabled: bool,
}

impl<A> Tool<A> {
    pub fn new(id: A, icon: Sprite, label: &'static str, tip: &'static str) -> Tool<A> {
        Tool { id, icon, label, tip, on: None, enabled: true }
    }

    pub fn on(self, on: bool) -> Tool<A> {
        Tool { on: Some(on), ..self }
    }

    pub fn enabled(self, enabled: bool) -> Tool<A> {
        Tool { enabled, ..self }
    }
}

fn text_width(ui: &egui::Ui, look: &Look, t: &str) -> f32 {
    if look.skin.is_pixel() {
        crate::pixel_font::width(t, PIXEL_PX)
    } else {
        ui.painter().layout_no_wrap(caption(look, t), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x
    }
}

fn tool_width<A>(ui: &egui::Ui, look: &Look, t: &Tool<A>, named: bool) -> f32 {
    if named { (TOOL_H + text_width(ui, look, t.label) + S2 + S1).round() } else { TOOL_H }
}

/// Lo que ocupan `list` seguidos, con nombre o sin él.
pub fn tools_width<A>(ui: &egui::Ui, look: &Look, list: &[Tool<A>], named: bool) -> f32 {
    list.iter().map(|t| tool_width(ui, look, t, named)).sum::<f32>() + S1 * list.len().saturating_sub(1) as f32
}

/// Los botones de `list` seguidos. Devuelve el pulsado.
pub fn tools<A: Copy>(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, list: &[Tool<A>], named: bool) -> Option<A> {
    ui.spacing_mut().item_spacing.x = S1;
    let mut pick = None;
    for t in list {
        if tool(ui, look, chrome, t, named).clicked() {
            pick = Some(t.id);
        }
    }
    pick
}

/// Un botón: su dibujo y, con `named`, su nombre. Encendido va relleno.
pub fn tool<A>(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, t: &Tool<A>, named: bool) -> egui::Response {
    let size = vec2(tool_width(ui, look, t, named), TOOL_H);
    let (rect, r) = ui.allocate_exact_size(size, if t.enabled { Sense::click() } else { Sense::hover() });
    let r = if t.enabled { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r };
    let (on, over) = (t.on == Some(true), t.enabled && r.hovered());
    let mut fg = rgb(if on || over { look.fg } else { look.weak });
    let p = ui.painter();
    let face = if look.skin.is_pixel() {
        let (fill, border) = if on { (pix::BUTTON, pix::USER_BORDER) } else { (pix::BUTTON_DIM, pix::tool_border()) };
        fg = if t.enabled { rgb(look.fg) } else { fg };
        art::button_box(p, rect, if t.enabled { fill } else { pix::TOOL_BG }, border, &r, t.enabled)
    } else {
        let inner = rect.shrink(LINE);
        if on {
            let (bg, text) = if look.skin == Skin::Retro { (chrome.band_bg, chrome.band_fg) } else { (chrome.focus_bg, chrome.focus_fg) };
            p.rect_filled(inner, look.radius, rgb(bg));
            fg = rgb(text);
        } else if over {
            p.rect_filled(inner, look.radius, rgb(chrome.focus_bg).gamma_multiply(crate::skins::HOVER_DIM));
        }
        p.rect_stroke(inner, look.radius, Stroke::new(LINE, rgb(if on || over { look.accent } else { look.weak }).gamma_multiply(if t.enabled { 0.6 } else { 0.25 })), StrokeKind::Inside);
        rect
    };
    if !t.enabled {
        fg = fg.gamma_multiply(0.45);
    }
    let mut c = Canvas::default();
    let middle = pos2(rect.left() + TOOL_H / 2.0, face.center().y);
    art::icon(&mut c, middle.round(), t.icon, fg);
    c.paint(p);
    if named {
        let x = rect.left() + TOOL_H;
        if look.skin.is_pixel() {
            art::text_in(p, face, x, t.label, fg, None);
        } else {
            p.text(pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, caption(look, t.label), egui::TextStyle::Button.resolve(ui.style()), fg);
        }
    }
    r.widget_info(|| match t.on {
        Some(on) => egui::WidgetInfo::selected(egui::Role::Button, t.enabled, on, t.label),
        None => egui::WidgetInfo::labeled(egui::Role::Button, t.enabled, t.label),
    });
    let tip = if named || t.label == t.tip { t.tip.to_string() } else { format!("{}: {}", t.label, t.tip) };
    r.on_hover_text(tip)
}

/// La caja de un campo (la ruta, el filtro): hundida, con el borde claro si tiene el foco.
pub fn field(p: &egui::Painter, look: &Look, rect: Rect, focused: bool) {
    if look.skin.is_pixel() {
        let mut c = Canvas::default();
        art::boxed(&mut c, rect, pix::INK, if focused { pix::USER_BORDER } else { pix::tool_border() }, Level::Low);
        c.paint(p);
    } else {
        let line = if focused { rgb(look.accent) } else { rgb(look.weak).gamma_multiply(0.45) };
        p.rect_filled(rect, look.radius, rgb(mix(look.bg, look.fg, 0.05)));
        p.rect_stroke(rect, look.radius, Stroke::new(LINE, line), StrokeKind::Inside);
    }
}

/// Lo que se le deja como poco al texto del pie para que los botones lleven su nombre.
const FOOT_TEXT: f32 = 220.0;

/// La línea del pie: a la izquierda, lo que se dice (`error`: en rojo); a la derecha, los botones. Si no caben, el texto
/// va encima. Devuelve el botón pulsado.
pub fn foot<A: Copy>(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, (text, error): (&str, bool), list: &[Tool<A>]) -> Option<A> {
    let frame = egui::Frame::NONE.inner_margin(egui::Margin { top: S2 as i8, bottom: S1 as i8, ..Default::default() });
    let color = rgb(if error { look.error } else { look.weak });
    let font = FontId::monospace(SMALL);
    let says = ui.painter().layout_no_wrap(text.to_string(), font.clone(), color).size();
    let (wide, room) = (says.x, ui.available_width());
    // Según el sitio y no según el texto: al pasar de un fichero a otro, los botones no cambian de tamaño.
    let named = FOOT_TEXT + S3 + tools_width(ui, look, list, true) <= room;
    let stacked = !text.is_empty() && !named && wide.min(160.0) + S3 + tools_width(ui, look, list, false) > room;
    // Con el alto dicho de antemano: egui lo mediría en el primer frame, que saldría con los botones cortados.
    let high = TOOL_H + S2 + S1 + if stacked { says.y + ui.spacing().item_spacing.y } else { 0.0 };
    egui::Panel::bottom("visor-pie-ficheros").frame(frame).show_separator_line(false).resizable(false).exact_size(high).show(ui, |ui| {
        let says = |ui: &mut egui::Ui| {
            let r = ui.add(egui::Label::new(egui::RichText::new(text).font(font.clone()).color(color)).truncate());
            if r.rect.width() < wide {
                r.on_hover_text(text);
            }
        };
        if stacked {
            says(ui);
        }
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let w = tools_width(ui, look, list, named);
                let pick = ui.allocate_ui_with_layout(vec2(w, TOOL_H), egui::Layout::left_to_right(egui::Align::Center), |ui| tools(ui, look, chrome, list, named)).inner;
                if !stacked {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), says);
                }
                pick
            })
            .inner
        })
        .inner
    }).inner
}

/// Un menú (el del clic derecho o el de un botón) con los colores de la skin.
pub fn dress_menu(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, theme: &Theme) {
    *ui.visuals_mut() = crate::skins::visuals(look.skin, theme);
    if !matches!(look.skin, Skin::Clasico | Skin::Terminal) {
        crate::sidebar::fixed_visuals(ui.visuals_mut(), chrome);
    }
    for f in ui.style_mut().text_styles.values_mut() {
        f.family = egui::FontFamily::Monospace;
    }
    let w = &mut ui.visuals_mut().widgets;
    for s in [&mut w.inactive, &mut w.hovered, &mut w.active] {
        s.bg_stroke = Stroke::NONE;
        s.expansion = 0.0;
        s.corner_radius = look.radius.into();
    }
    w.inactive.weak_bg_fill = Color32::TRANSPARENT;
    ui.spacing_mut().button_padding = vec2(S2, S1 + 1.0);
}

/// El marco de un menú de la skin.
pub fn menu_frame(look: &Look) -> egui::Frame {
    let (fill, border, width) = match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => (pix::CLAUDE_BG, pix::USER_BORDER, crate::skins::PIXEL_BORDER),
        _ => (rgb(mix(look.bg, look.fg, 0.07)), rgb(look.weak), LINE),
    };
    let shadow = egui::Shadow { offset: [4, 4], blur: 0, spread: 0, color: Color32::from_black_alpha(90) };
    egui::Frame::NONE.fill(fill).stroke(Stroke::new(width, border)).shadow(shadow).inner_margin(S1 as i8)
}

/// Triángulo del sentido del orden: hacia abajo, de mayor a menor. Las fuentes de egui no lo tienen.
pub fn triangle(p: &egui::Painter, c: egui::Pos2, down: bool, color: Color32) {
    let s = if down { 1.0 } else { -1.0 };
    p.add(egui::Shape::convex_polygon(vec![c + vec2(-3.5, -2.0 * s), c + vec2(3.5, -2.0 * s), c + vec2(0.0, 2.5 * s)], color, Stroke::NONE));
}

/// `text` en una sola línea de `width` puntos como mucho, con «…» si no cabe.
pub fn one_line(p: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    galley(p, text, font, color, width, 1, egui::Align::Min)
}

/// `text` en `rows` líneas centradas como mucho: se pinta desde el centro.
pub fn lines(p: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32, rows: usize) -> std::sync::Arc<egui::Galley> {
    galley(p, text, font, color, width, rows, egui::Align::Center)
}

fn galley(p: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32, rows: usize, align: egui::Align) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(text.to_string(), egui::TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping { max_width: width.max(1.0), max_rows: rows, break_anywhere: rows == 1, overflow_character: Some('…') };
    job.halign = align;
    p.layout_job(job)
}

/// La letra de las filas del visor.
pub fn row_font() -> FontId {
    FontId::monospace(TEXT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::themes::contrast;

    #[test]
    fn los_dibujos_son_rectangulares() {
        for s in [BACK, FORWARD, UP, LIST, GRID, EYE, CLIP, COPY, OUT, PLUS, MINUS, FIT, TARGET, LINES] {
            assert!(s.iter().all(|r| r.len() == s[0].len()), "{s:?}");
        }
    }

    /// El código, los diffs y la conversación se leen con cualquier tema en las skins de fondo fijo; en las demás no cambia nada.
    #[test]
    fn un_tema_claro_se_lee_en_todas_las_skins() {
        for name in crate::themes::NAMES {
            let theme = crate::themes::by_name(name).unwrap();
            let pal = crate::themes::palette(&theme);
            for skin in crate::skins::ALL {
                let look = crate::skins::look(skin, &theme, &pal);
                let (t, p) = body(&look, &theme);
                if matches!(skin, Skin::Clasico | Skin::Terminal) {
                    assert_eq!((t.ansi, t.background), (theme.ansi, theme.background));
                    continue;
                }
                for (i, c) in t.ansi.iter().enumerate().skip(1) {
                    assert!(contrast(*c, look.bg) >= 4.5, "{name} {skin:?} ansi[{i}]: {}", contrast(*c, look.bg));
                }
                for c in [p.ok, p.alert, p.wait, p.claude] {
                    assert!(contrast(arr(c), look.bg) >= 4.5, "{name} {skin:?}: {c:?}");
                }
            }
        }
    }
}
