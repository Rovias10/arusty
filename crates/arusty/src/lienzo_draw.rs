//! Lo que el Lienzo pinta con la skin: botones de su barra, el marco de lo señalado, sus números y sus globos. Sin estado.

use egui::{Color32, FontId, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};

use crate::conversation_view::pix;
use crate::lienzo_marks::Side;
use crate::mascot::Pose;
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

/// Relleno y letra del botón que manda algo a Claude.
pub fn go_colors(look: &Look) -> (Color32, Color32) {
    if look.skin.is_pixel() { (pix::GREEN, Color32::WHITE) } else { (rgb(look.accent), art::ink(rgb(look.accent))) }
}

/// Un rótulo con su precio. La letra de píxeles no tiene «≈».
pub fn priced(look: &Look, label: &str, price: &str) -> String {
    format!("{label} · {}", if look.skin.is_pixel() { price.replace('≈', "~") } else { price.to_string() })
}

/// Lo que mide un botón de la skin con `label`.
pub fn button_width(ui: &egui::Ui, look: &Look, label: &str) -> f32 {
    if look.skin.is_pixel() {
        return crate::pixel_font::width(label, PIXEL_PX) + S3 * 2.0;
    }
    ui.painter().layout_no_wrap(caption(look, label), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x + ui.spacing().button_padding.x * 2.0 + 2.0
}

// --- Claude sobre la página -------------------------------------------------------------------------------------------------

/// La flecha del muñeco: la punta, en la esquina, es donde actúa.
const ARROW: Sprite = &["#.......", "##......", "#o#.....", "#oo#....", "#ooo#...", "#oooo#..", "#ooooo#.", "#ooo####", "#o#oo#..", "##.#oo#.", "#...##.."];

/// El color de lo que hace o dice Claude. El del usuario es `mark_color`: en las skins de un solo acento, los suyos van huecos.
fn claude_color(look: &Look) -> Color32 {
    if look.skin.is_pixel() { pix::ACCENT } else { rgb(look.accent) }
}

/// Claude en la página: su flecha con la punta en `at`, él al lado y lo que hace en pocas palabras. En «Píxel» y «Cosmic» es el
/// muñeco de su modelo y su esfuerzo; en «Retro», el sol; en las demás, su nombre como en el chat. `wave`: de 0 a 1, la onda de un
/// clic. `flip`: va hacia la izquierda.
#[allow(clippy::too_many_arguments)]
pub fn hand(p: &egui::Painter, look: &Look, at: Pos2, area: Rect, says: &str, who: (&str, &str), pose: Pose, flip: bool, wave: Option<f32>, t: f64) {
    let (color, at) = (claude_color(look), at.round());
    if let Some(k) = wave {
        let (r, c) = (6.0 + 22.0 * k, color.gamma_multiply(1.0 - k));
        if look.skin.is_pixel() {
            p.rect_stroke(Rect::from_center_size(at, Vec2::splat(r * 2.0)), 0.0, Stroke::new(4.0, c), StrokeKind::Middle);
        } else {
            p.circle_stroke(at, r, Stroke::new(3.0, c));
        }
    }
    let mut c = Canvas::default();
    // Con borde claro y oscuro: se ve sobre cualquier web.
    c.sprite(at + vec2(2.0, 2.0), art::P, ARROW, |b| (b != b'.').then_some(Color32::from_black_alpha(90)));
    c.sprite(at, art::P, ARROW, |b| match b {
        b'#' => Some(if look.skin == Skin::Retro { crate::skins::retro::ON_AMBER } else { pix::OUTLINE }),
        b'o' => Some(color),
        _ => None,
    });
    // Él y su rótulo, donde quepan: abajo a la derecha de la flecha o, junto a un borde, al otro lado.
    let body = match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => vec2(48.0, crate::mascot::height(who.0, who.1, 2.0)),
        Skin::Retro => Vec2::splat(30.0),
        _ => Vec2::ZERO,
    };
    let font = FontId::monospace(SMALL + 1.0);
    let text = |s: &str, color: Color32| {
        let mut job = egui::text::LayoutJob::simple_format(caption(look, s), egui::TextFormat::simple(font.clone(), color));
        job.wrap = egui::text::TextWrapping { max_width: (area.width() - body.x - S3 * 3.0).clamp(40.0, 320.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        p.layout_job(job)
    };
    let (fill, fg) = match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => (pix::CLAUDE_BG, pix::TEXT),
        Skin::Retro => (rgb(look.bg), rgb(look.accent)),
        _ => (color, ink_on(color)),
    };
    let label = match look.skin {
        Skin::Clasico if says.is_empty() => "Claude".to_string(),
        Skin::Clasico => format!("Claude · {says}"),
        Skin::Terminal if says.is_empty() => "claude".into(),
        Skin::Terminal => format!("claude> {}", says.to_lowercase()),
        _ => says.to_string(),
    };
    let g = (!label.is_empty()).then(|| text(&label, fg));
    let tag = g.as_ref().map_or(Vec2::ZERO, |g| g.size() + vec2(S2 * 2.0, S1 * 2.0 + 2.0));
    let whole = vec2(body.x + if body.x > 0.0 && tag.x > 0.0 { S2 } else { 0.0 } + tag.x, body.y.max(tag.y));
    let mut o = at + vec2(16.0, 20.0);
    if o.x + whole.x > area.right() - S1 {
        o.x = (at.x - S2 - whole.x).max(area.left() + S1).min((area.right() - S1 - whole.x).max(area.left()));
    }
    if o.y + whole.y > area.bottom() - S1 {
        o.y = (at.y - S2 - whole.y).max(area.top() + S1);
    }
    let o = o.round();
    match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
            let feet = pos2(o.x + body.x / 2.0, o.y + whole.y);
            c.rect(feet.x - 13.0, feet.y - 1.0, 26.0, 3.0, Color32::from_black_alpha(90));
            crate::mascot::character(&mut c, feet, 2.0, flip, who, pose, t);
        }
        Skin::Retro => {
            let center = pos2(o.x + body.x / 2.0, o.y + whole.y / 2.0);
            p.circle_filled(center, body.x / 2.0 + 2.0, rgb(look.bg));
            crate::mascot::paint_sun(p, center, body.x / 2.0, pose, t);
        }
        _ => {}
    }
    if let Some(g) = g {
        let r = art::snap(Rect::from_min_size(pos2(o.x + whole.x - tag.x, o.y + (whole.y - tag.y) / 2.0), tag));
        if look.skin.is_pixel() {
            balloon::paint(&mut c, Balloon::Aside, r, fill, color, Tail::None, r.expand(20.0));
        } else {
            p.rect_filled(r, look.radius, fill);
            p.rect_stroke(r, look.radius, Stroke::new(LINE, if look.skin == Skin::Retro { color } else { Color32::from_black_alpha(140) }), StrokeKind::Outside);
        }
        c.paint(p);
        p.galley(r.center() - g.size() / 2.0, g, fg);
    } else {
        c.paint(p);
    }
}

/// Lo que ocupa el número de un globo de Claude: lleva su cara o su nombre, para no confundirlo con lo que señala el usuario.
const SAID: Vec2 = vec2(46.0, BADGE);

/// Dónde va el número de un globo de Claude: en la esquina de arriba a la derecha de su elemento.
pub fn said_rect(el: Rect, area: Rect) -> Rect {
    let half = SAID / 2.0;
    let c = pos2(el.right().clamp(area.left() + half.x, (area.right() - half.x).max(area.left() + half.x)), el.top().clamp(area.top() + half.y, (area.bottom() - half.y).max(area.top() + half.y)));
    art::snap(Rect::from_center_size(c, SAID))
}

pub fn said_badge(p: &egui::Painter, look: &Look, r: Rect, n: usize, over: bool) {
    let color = claude_color(look);
    let label = n.to_string();
    if look.skin.is_pixel() {
        let fill = if over { art::blend(color, Color32::WHITE, 0.2) } else { color };
        let mut c = Canvas::default();
        art::boxed(&mut c, r, fill, art::blend(fill, Color32::WHITE, 0.45), art::Level::Mid);
        crate::mascot::head(&mut c, pos2(r.left() + 14.0, r.center().y), "");
        c.paint(p);
        art::text_in(p, r, r.right() - 8.0 - crate::pixel_font::width(&label, PIXEL_PX), &label, pix::INK, None);
        return;
    }
    // Hueco: el del usuario es macizo.
    let (bg, round) = (rgb(look.bg), if look.skin == Skin::Clasico { BADGE / 2.0 } else { 0.0 });
    p.rect_filled(r, round, if over { art::blend(bg, color, 0.25) } else { bg });
    p.rect_stroke(r, round, Stroke::new(ACCENT, color), StrokeKind::Inside);
    if look.skin == Skin::Retro {
        crate::mascot::paint_sun(p, pos2(r.left() + 14.0, r.center().y), 9.0, Pose::Idle, 0.0);
        p.text(pos2(r.right() - 9.0, r.center().y), egui::Align2::RIGHT_CENTER, label, FontId::monospace(TEXT), color);
    } else {
        spark(p, pos2(r.left() + 15.0, r.center().y), 6.0, color);
        p.text(pos2(r.right() - 10.0, r.center().y), egui::Align2::RIGHT_CENTER, label, FontId::monospace(TEXT), color);
    }
}

/// La marca de Claude (`✻`), con líneas: las fuentes de egui no la tienen.
fn spark(p: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    for k in 0..3 {
        let a = k as f32 * std::f32::consts::FRAC_PI_3 + std::f32::consts::FRAC_PI_2;
        let d = vec2(a.cos(), a.sin()) * r;
        p.line_segment([c - d, c + d], Stroke::new(1.8, color));
    }
}

/// El marco de lo que explica Claude: a trazos cortos, más fino que el del usuario.
pub fn said_outline(p: &egui::Painter, look: &Look, r: Rect, strong: bool) {
    let (r, color) = (art::snap(r), claude_color(look));
    if strong {
        p.rect_filled(r, 0.0, color.gamma_multiply(0.12));
    }
    let edge = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    let (dash, w) = if look.skin.is_pixel() { (8.0, 2.0) } else { (6.0, ACCENT) };
    // Un elemento enorme no llena la malla de trazos.
    if r.width() + r.height() < 6000.0 {
        p.extend(egui::Shape::dashed_line(&edge, Stroke::new(w + 2.0, Color32::from_black_alpha(120)), dash, dash * 0.6));
        p.extend(egui::Shape::dashed_line(&edge, Stroke::new(w, color), dash, dash * 0.6));
    }
}

/// Quién habla en su globo, y por cuál va.
pub fn said_title(ui: &mut egui::Ui, look: &Look, place: String) {
    let color = claude_color(look);
    let (r, _) = ui.allocate_exact_size(vec2(22.0, 20.0), Sense::hover());
    mark_of_claude(ui.painter(), look, r.center());
    ui.label(egui::RichText::new(caption(look, "Claude")).monospace().size(TEXT).color(color).strong());
    if !place.is_empty() {
        ui.label(egui::RichText::new(place).monospace().size(SMALL).color(rgb(look.fg)));
    }
}

fn mark_of_claude(p: &egui::Painter, look: &Look, c: Pos2) {
    match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
            let mut canvas = Canvas::default();
            crate::mascot::head(&mut canvas, c, "");
            canvas.paint(p);
        }
        Skin::Retro => crate::mascot::paint_sun(p, c, 9.0, Pose::Idle, 0.0),
        _ => spark(p, c, 6.0, claude_color(look)),
    }
}

/// La marca de Claude en el pie: apagada si no usa la página.
pub fn claude_dot(ui: &mut egui::Ui, look: &Look, on: bool) {
    let (r, _) = ui.allocate_exact_size(vec2(22.0, 20.0), Sense::hover());
    mark_of_claude(ui.painter(), look, r.center());
    if !on {
        ui.painter().rect_filled(r, 0.0, rgb(look.bg).gamma_multiply(0.65));
    }
}

/// La caja de una versión: cabecera, hueco de la página y sitio para su botón.
pub fn version_box(p: &egui::Painter, look: &Look, r: Rect, hole: Rect, over: bool) {
    if look.skin.is_pixel() {
        let border = if over { pix::USER_BORDER } else { pix::tool_border() };
        let mut c = Canvas::default();
        art::boxed(&mut c, r, pix::TOOL_BG, border, art::Level::Mid);
        c.paint(p);
    } else {
        p.rect_filled(r, look.radius, art::blend(rgb(look.bg), rgb(look.fg), 0.05));
        p.rect_stroke(r, look.radius, Stroke::new(LINE, if over { rgb(look.accent) } else { rgb(look.weak).gamma_multiply(0.6) }), StrokeKind::Inside);
    }
    p.rect_filled(hole, 0.0, if look.skin.is_pixel() { pix::INK } else { rgb(look.bg) });
}

/// Su número (`None`: la página como está) y su nombre.
pub fn version_head(p: &egui::Painter, look: &Look, r: Rect, n: Option<usize>, name: &str) {
    let mid = r.top() + 16.0;
    let mut x = r.left() + S2;
    if let Some(n) = n {
        let b = Rect::from_min_size(pos2(x, mid - 10.0), Vec2::splat(20.0));
        let color = claude_color(look);
        if look.skin.is_pixel() {
            let mut c = Canvas::default();
            art::boxed(&mut c, b, color, art::blend(color, Color32::WHITE, 0.45), art::Level::Mid);
            c.paint(p);
            let t = n.to_string();
            art::text_in(p, b, (b.center().x - crate::pixel_font::width(&t, PIXEL_PX) / 2.0 + 1.0).round(), &t, pix::INK, None);
        } else {
            p.rect_filled(b, if look.skin == Skin::Clasico { 10.0 } else { 0.0 }, color);
            p.text(b.center(), egui::Align2::CENTER_CENTER, n.to_string(), FontId::monospace(TEXT), ink_on(color));
        }
        x += 20.0 + S2;
    }
    let clip = p.with_clip_rect(Rect::from_min_max(pos2(x, r.top()), pos2(r.right() - S2, r.top() + 32.0)).intersect(p.clip_rect()));
    clip.text(pos2(x, mid), egui::Align2::LEFT_CENTER, caption(look, name), FontId::monospace(TEXT), rgb(if n.is_some() { look.fg } else { look.weak }));
}

/// De qué va una tarjeta sobre la página: lo que escribe el usuario, un menú, o algo que pide respuesta.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Card {
    Note,
    /// Lo que explica Claude.
    Said,
    Menu,
    Alert,
}

/// Una tarjeta de `width` puntos sobre la página, en `at`, con la forma de la skin. `to`: a qué elemento apunta y de qué lado está.
#[allow(clippy::too_many_arguments)]
pub fn card<R>(ctx: &egui::Context, id: egui::Id, look: &Look, chrome: &Chrome, kind: Card, at: Pos2, width: f32, to: Option<(Rect, Side)>, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    let shape = match kind {
        Card::Note | Card::Said => Balloon::Speech,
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
            Card::Said => (pix::CLAUDE_BG, pix::ACCENT),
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
