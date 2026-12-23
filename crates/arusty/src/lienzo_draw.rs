//! Lo que el Lienzo pinta con la skin: botones de su barra, el marco de lo señalado, sus números y sus globos. Sin estado.

use egui::{Color32, FontId, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};

use crate::conversation_view::pix;
use crate::lienzo_marks::Side;
use crate::module_view::{caption, style};
use crate::pixel_art::{self as art, Canvas, Sprite};
use crate::pixel_balloon::{self as balloon, Balloon, Tail};
use crate::skins::{Chrome, Look, PIXEL_PX, Skin};
use crate::themes::scale::{ACCENT, LINE, S1, S2, S3, SMALL, TEXT};
use crate::viewer::rgb;

pub const BACK: Sprite = &["...#...", "..##...", ".######", "#######", ".######", "..##...", "...#..."];
pub const RELOAD: Sprite = &["..####.#", ".#....##", "#....###", "#.......", "#......#", ".#....#.", "..####.."];
pub const HAND: Sprite = &["#........", "##.......", "#o#......", "#oo#.....", "#ooo#....", "#oooo#...", "#oo###...", "#.#o#....", "...##...."];
pub const DESKTOP: Sprite = &["#########", "#ooooooo#", "#ooooooo#", "#ooooooo#", "#########", "...###...", "..#####.."];
pub const TABLET: Sprite = &["########", "#oooooo#", "#oooooo#", "#oooooo#", "#oooooo#", "#oooooo#", "#oooooo#", "#oooooo#", "###++###"];
pub const PHONE: Sprite = &["#####", "#ooo#", "#ooo#", "#ooo#", "#ooo#", "#ooo#", "#ooo#", "#ooo#", "##+##"];
pub const FIT: Sprite = &["##.....##", "#.......#", "...###...", "...#o#...", "...###...", "#.......#", "##.....##"];
pub const WARN: Sprite = &["....#....", "...###...", "...#o#...", "..##o##..", "..##o##..", ".#######.", ".###o###.", "#########"];
pub const MINUS: Sprite = &["......", "######", "######", "......"];
pub const PLUS: Sprite = &["..##..", "..##..", "######", "######", "..##..", "..##.."];

/// Lado de un botón de la barra.
pub const BUTTON: f32 = 28.0;

/// El color con el que se señala: no puede confundirse con los de la página, así que el marco lleva además un borde oscuro.
pub fn mark_color(look: &Look) -> Color32 {
    if look.skin.is_pixel() { pix::AMBER } else { rgb(look.accent) }
}

fn ink_on(fill: Color32) -> Color32 {
    if crate::themes::contrast([fill.r(), fill.g(), fill.b()], [0x14, 0x14, 0x18]) >= 4.5 { Color32::from_rgb(0x14, 0x14, 0x18) } else { Color32::WHITE }
}

/// Un botón de la barra: un dibujo y, si hay sitio, su nombre. `on`: encendido, relleno.
pub fn tool(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, icon: Sprite, label: &str, on: bool, enabled: bool) -> Response {
    let font = FontId::monospace(TEXT);
    let text = match (label.is_empty(), look.skin.is_pixel()) {
        (true, _) => 0.0,
        (_, true) => crate::pixel_font::width(label, PIXEL_PX) + S2,
        _ => ui.painter().layout_no_wrap(caption(look, label), font.clone(), Color32::WHITE).size().x + S2,
    };
    let width = if label.is_empty() { BUTTON } else { S2 + art::sprite_size(icon).x + text + S2 };
    let (rect, r) = ui.allocate_exact_size(vec2(width.round(), BUTTON), if enabled { Sense::click() } else { Sense::hover() });
    let (face, fg) = if look.skin.is_pixel() {
        let (bg, border) = if on { (pix::BUTTON, pix::USER_BORDER) } else { (pix::BUTTON_DIM, pix::tool_border()) };
        (art::button_box(ui.painter(), rect, bg, border, &r, enabled), if on { Color32::WHITE } else { rgb(look.fg) })
    } else {
        let hover = enabled && r.hovered();
        let (bg, fg) = match look.skin {
            _ if on => (rgb(look.accent), ink_on(rgb(look.accent))),
            _ if hover => (rgb(chrome.focus_bg), rgb(chrome.focus_fg)),
            _ => (Color32::TRANSPARENT, rgb(look.fg)),
        };
        ui.painter().rect_filled(rect, look.radius, bg);
        ui.painter().rect_stroke(rect, look.radius, Stroke::new(LINE, if hover || on { rgb(look.accent) } else { rgb(look.weak).gamma_multiply(0.5) }), StrokeKind::Inside);
        (rect, fg)
    };
    let fg = if enabled { fg } else { fg.gamma_multiply(0.35) };
    let mut c = Canvas::default();
    let middle = if label.is_empty() { face.center() } else { pos2(rect.left() + S2 + art::sprite_size(icon).x / 2.0, face.center().y) };
    art::icon(&mut c, middle, icon, fg);
    c.paint(ui.painter());
    if !label.is_empty() {
        let x = rect.left() + S2 + art::sprite_size(icon).x + S2;
        if look.skin.is_pixel() {
            art::text_in(ui.painter(), face, x, label, fg, None);
        } else {
            ui.painter().text(pos2(x, face.center().y), egui::Align2::LEFT_CENTER, caption(look, label), font, fg);
        }
    }
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, on, label));
    if enabled { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r }
}

/// El marco de un elemento. `strong`: el que está bajo el ratón o con su globo abierto; los demás, más finos.
pub fn outline(p: &egui::Painter, look: &Look, r: Rect, strong: bool) {
    let (r, color) = (art::snap(r), mark_color(look));
    if strong {
        p.rect_filled(r, 0.0, color.gamma_multiply(0.14));
    }
    if look.skin.is_pixel() {
        // Esquinas gruesas y lados a trazos, con su sombra: se ve sobre cualquier fondo.
        let mut c = Canvas::default();
        for (shift, color) in [(2.0, pix::INK.gamma_multiply(0.8)), (0.0, color)] {
            let r = r.expand(2.0).translate(Vec2::splat(shift));
            let arm = 12.0_f32.min(r.width() / 2.0).min(r.height() / 2.0);
            let w = if strong { 4.0 } else { 2.0 };
            for (x, dx) in [(r.left(), 0.0), (r.right(), -1.0)] {
                for (y, dy) in [(r.top(), 0.0), (r.bottom(), -1.0)] {
                    c.rect(x + dx * arm, y + dy * w, arm, w, color);
                    c.rect(x + dx * w, y + dy * arm, w, arm, color);
                }
            }
            let dash = |len: f32| (0..((len - arm * 2.0) / 10.0).floor().max(0.0) as usize).map(move |k| arm + 4.0 + k as f32 * 10.0);
            // Un elemento muy largo no llena la malla: como mucho, los trazos que caben en la pantalla.
            for x in dash(r.width()).take(400) {
                c.rect(r.left() + x, r.top(), 6.0, 2.0, color);
                c.rect(r.left() + x, r.bottom() - 2.0, 6.0, 2.0, color);
            }
            for y in dash(r.height()).take(400) {
                c.rect(r.left(), r.top() + y, 2.0, 6.0, color);
                c.rect(r.right() - 2.0, r.top() + y, 2.0, 6.0, color);
            }
        }
        c.paint(p);
        return;
    }
    p.rect_stroke(r, 0.0, Stroke::new(ACCENT + 2.0, Color32::from_black_alpha(120)), StrokeKind::Outside);
    p.rect_stroke(r, 0.0, Stroke::new(ACCENT, color), StrokeKind::Outside);
    if look.skin == Skin::Retro {
        // Las cuatro mirillas de un visor de cámara.
        for (a, b) in [(r.center_top(), vec2(0.0, -S2)), (r.center_bottom(), vec2(0.0, S2)), (r.left_center(), vec2(-S2, 0.0)), (r.right_center(), vec2(S2, 0.0))] {
            p.line_segment([a, a + b], Stroke::new(ACCENT, color));
        }
    }
}

/// La etiqueta de un elemento, pegada a él y sin salirse de `area`: `name` y, detrás, `more` más apagado.
pub fn tag(p: &egui::Painter, look: &Look, el: Rect, area: Rect, name: &str, more: &str) {
    let fill = mark_color(look);
    let fg = ink_on(fill);
    let mut job = egui::text::LayoutJob::default();
    job.append(name, 0.0, egui::TextFormat::simple(FontId::monospace(SMALL + 1.0), fg));
    job.append(&format!("  {more}"), 0.0, egui::TextFormat::simple(FontId::monospace(SMALL), fg.gamma_multiply(0.8)));
    job.wrap = egui::text::TextWrapping { max_width: (area.width() - S3 * 2.0).max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let g = p.layout_job(job);
    let size = g.size() + vec2(S2 * 2.0, S1 * 2.0);
    let gap = 6.0;
    let y = if el.top() - gap - size.y >= area.top() { el.top() - gap - size.y } else { (el.bottom() + gap).min(area.bottom() - size.y) };
    let r = art::snap(Rect::from_min_size(pos2(el.left().min(area.right() - size.x).max(area.left()), y.max(area.top())), size));
    if look.skin.is_pixel() {
        let mut c = Canvas::default();
        art::boxed(&mut c, r, fill, art::blend(fill, Color32::WHITE, 0.4), art::Level::Mid);
        c.paint(p);
    } else {
        p.rect_filled(r, look.radius, fill);
        p.rect_stroke(r, look.radius, Stroke::new(LINE, Color32::from_black_alpha(140)), StrokeKind::Outside);
    }
    p.galley(r.min + vec2(S2, S1), g, fg);
}

/// Lado del número de una marca.
pub const BADGE: f32 = 24.0;

/// Dónde va el número de una marca: fuera de su esquina de arriba a la izquierda, para no tapar su texto, y sin salirse de `area`.
pub fn badge_rect(el: Rect, area: Rect) -> Rect {
    let el = el.expand(BADGE / 2.0 - 4.0);
    let c = pos2(el.left().clamp(area.left() + BADGE / 2.0, area.right() - BADGE / 2.0), el.top().clamp(area.top() + BADGE / 2.0, area.bottom() - BADGE / 2.0));
    art::snap(Rect::from_center_size(c, Vec2::splat(BADGE)))
}

/// El número de una marca. `sent`: ya la tiene Claude.
pub fn badge(p: &egui::Painter, look: &Look, r: Rect, n: usize, sent: bool, over: bool) {
    let base = if sent { if look.skin.is_pixel() { pix::GREEN } else { rgb(look.weak) } } else { mark_color(look) };
    let fill = if over { art::blend(base, Color32::WHITE, 0.25) } else { base };
    let (fg, label) = (ink_on(fill), n.to_string());
    if look.skin.is_pixel() {
        let mut c = Canvas::default();
        art::boxed(&mut c, r, fill, art::blend(fill, Color32::WHITE, 0.45), art::Level::Mid);
        c.paint(p);
        art::text_in(p, r, (r.center().x - crate::pixel_font::width(&label, PIXEL_PX) / 2.0 + 1.0).round(), &label, fg, None);
        return;
    }
    let round = if look.skin == Skin::Clasico { BADGE / 2.0 } else { 0.0 };
    p.rect_filled(r, round, fill);
    p.rect_stroke(r, round, Stroke::new(ACCENT, if look.skin == Skin::Clasico { Color32::WHITE } else { Color32::from_black_alpha(160) }), StrokeKind::Outside);
    p.text(r.center(), egui::Align2::CENTER_CENTER, label, FontId::monospace(TEXT), fg);
}

/// De qué va una tarjeta sobre la página: lo que escribe el usuario, un menú, o algo que pide respuesta.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Card {
    Note,
    Menu,
    Alert,
}

/// Una tarjeta de `width` puntos sobre la página, en `at`, con la forma de la skin. `to`: a qué elemento apunta y de qué lado está.
#[allow(clippy::too_many_arguments)]
pub fn card<R>(ctx: &egui::Context, id: egui::Id, look: &Look, chrome: &Chrome, kind: Card, at: Pos2, width: f32, to: Option<(Rect, Side)>, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    let shape = match kind {
        Card::Note => Balloon::Speech,
        Card::Menu => Balloon::Aside,
        Card::Alert => Balloon::Alert,
    };
    let margin = if look.skin.is_pixel() { shape.margin() } else { egui::Margin::same(if kind == Card::Menu { S1 } else { S3 } as i8) };
    egui::Area::new(id).order(egui::Order::Middle).fixed_pos(at.round()).constrain(false).show(ctx, |ui| {
        let slot = ui.painter().add(egui::Shape::Noop);
        let inner = egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
            style(ui, look, chrome);
            ui.set_width(width - margin.sum().x);
            add(ui)
        });
        let r = inner.response.rect;
        ui.painter().set(slot, back(look, shape, kind, r, to));
        inner.inner
    })
}

/// Lo que mide una tarjeta: lo de la última vez o, la primera, un tamaño de partida.
pub fn card_size(ctx: &egui::Context, id: egui::Id, width: f32) -> Vec2 {
    ctx.memory(|m| m.area_rect(id)).map_or(vec2(width, 130.0), |r| vec2(width, r.height()))
}

fn back(look: &Look, shape: Balloon, kind: Card, r: Rect, to: Option<(Rect, Side)>) -> egui::Shape {
    if look.skin.is_pixel() {
        let (fill, border) = match kind {
            Card::Note => (pix::CLAUDE_BG, pix::AMBER),
            Card::Menu => (pix::TOOL_BG, pix::INPUT_BORDER),
            Card::Alert => (pix::CLAUDE_BG, pix::BAD),
        };
        let tail = match to {
            Some((el, Side::Right)) => Tail::Left((el.center().y - r.top() - 8.0).clamp(12.0, (r.height() - 34.0).max(12.0))),
            Some((_, Side::Above)) => Tail::Down,
            _ => Tail::None,
        };
        let mut c = Canvas::default();
        balloon::paint(&mut c, shape, r, fill, border, tail, r.expand(40.0));
        // Los lados para los que el globo no trae pico: una escalera de píxeles.
        if let Some((el, side @ (Side::Below | Side::Left))) = to {
            for k in 0..6 {
                let w = 2.0 * (k as f32 + 1.0);
                if side == Side::Below {
                    let x = el.center().x.clamp(r.left() + 24.0, r.right() - 24.0).round();
                    c.rect(x - w, r.top() - 12.0 + k as f32 * 2.0, w * 2.0, 2.0, border);
                } else {
                    let y = el.center().y.clamp(r.top() + 24.0, r.bottom() - 24.0).round();
                    c.rect(r.right() + 10.0 - k as f32 * 2.0, y - w, 2.0, w * 2.0, border);
                }
            }
        }
        return c.shape();
    }
    let (fill, border) = (rgb(look.bg), if kind == Card::Alert { rgb(look.error) } else { rgb(look.accent) });
    let mut out = vec![
        egui::Shape::rect_filled(r.translate(vec2(3.0, 3.0)), look.radius, Color32::from_black_alpha(110)),
        egui::Shape::rect_filled(r, look.radius, fill),
        egui::Shape::Rect(egui::epaint::RectShape::stroke(r, look.radius, Stroke::new(if kind == Card::Menu { LINE } else { ACCENT }, border), StrokeKind::Inside)),
    ];
    // Un pico de línea fina hacia el elemento.
    let tip = to.and_then(|(el, side)| {
        let (x, y) = (el.center().x.clamp(r.left() + S3, r.right() - S3), el.center().y.clamp(r.top() + S3, r.bottom() - S3));
        Some(match side {
            Side::Right => (pos2(r.left() - 10.0, y), pos2(r.left() + 1.0, y - 7.0), pos2(r.left() + 1.0, y + 7.0)),
            Side::Left => (pos2(r.right() + 10.0, y), pos2(r.right() - 1.0, y - 7.0), pos2(r.right() - 1.0, y + 7.0)),
            Side::Below => (pos2(x, r.top() - 10.0), pos2(x - 7.0, r.top() + 1.0), pos2(x + 7.0, r.top() + 1.0)),
            Side::Above => (pos2(x, r.bottom() + 10.0), pos2(x - 7.0, r.bottom() - 1.0), pos2(x + 7.0, r.bottom() - 1.0)),
            Side::Over => return None,
        })
    });
    if let Some((a, b, c)) = tip {
        out.push(egui::Shape::convex_polygon(vec![a, b, c], border, Stroke::NONE));
    }
    egui::Shape::Vec(out)
}
