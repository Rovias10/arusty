//! Cabecera común del visor: arriba, sus cinco modos (`Mode`) y la «×»; debajo, el título de lo que se ve y sus botones.
//! La pinta la skin elegida. Cada modo describe la suya con un `Head`; esta pieza no sabe nada de sus contenidos.

use egui::{Color32, Label, Layout, Rect, RichText, Sense, Stroke, pos2, vec2};

use crate::conversation_view::pix;
use crate::module_view::{button, caption, style};
use crate::pixel_art::{self as art, Canvas, Sprite};
use crate::skins::{Chrome, Look, PIXEL_PX, Skin};
use crate::themes::scale::{LINE, S1, S2, TEXT};
use crate::viewer::rgb;

/// Lo que enseña el visor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Files,
    Lienzo,
    Changes,
    Conversation,
    Modules,
}

const FOLDER: Sprite = &["####.....", "#ooo#####", "#o######+", "#o######+", "#o######+", "#o######+", "#########", "........."];
const EASEL: Sprite = &["#########", "#ooooooo#", "#oo+oo+o#", "#o+o++o+#", "#+ooooo+#", "#########", "..#.#.#..", ".#..#..#."];
const DIFF: Sprite = &["...#.....", "...#.....", ".#####...", "...#.....", "...#.....", ".........", "...#####.", "........."];
const TALK: Sprite = &["#########", "#ooooooo#", "#o+++++o#", "#ooooooo#", "#o+++ooo#", "#########", "..##.....", "..#......"];
const BLOCKS: Sprite = &["####.####", "#oo#.#oo#", "#oo#.#oo#", "####.####", ".........", "####.####", "#oo#.#oo#", "####.####"];

impl Mode {
    pub const ALL: [Mode; 5] = [Mode::Files, Mode::Lienzo, Mode::Changes, Mode::Conversation, Mode::Modules];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Files => "Ficheros",
            Mode::Lienzo => "Lienzo",
            Mode::Changes => "Cambios",
            Mode::Conversation => "Conversación",
            Mode::Modules => "Módulos",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Mode::Files => "Las carpetas y los ficheros de la sesión",
            Mode::Lienzo => "La web que estáis haciendo, para verla y señalar",
            Mode::Changes => "Lo que ha cambiado Claude en cada turno",
            Mode::Conversation => "La conversación entera de la sesión",
            Mode::Modules => "Tus módulos y recetas",
        }
    }

    pub fn icon(self) -> Sprite {
        match self {
            Mode::Files => FOLDER,
            Mode::Lienzo => EASEL,
            Mode::Changes => DIFF,
            Mode::Conversation => TALK,
            Mode::Modules => BLOCKS,
        }
    }
}

/// Un botón de la segunda fila. `on`: `Some` si es un interruptor, con su estado.
pub struct Act<A> {
    pub id: A,
    pub label: &'static str,
    pub tip: &'static str,
    pub on: Option<bool>,
}

impl<A> Act<A> {
    pub fn new(id: A, label: &'static str, tip: &'static str) -> Act<A> {
        Act { id, label, tip, on: None }
    }
}

/// La cabecera de un modo. `back`: qué dice la flecha «←», si la hay. Con `title` vacío y sin botones no hay segunda fila.
pub struct Head<'a, A> {
    pub mode: Mode,
    pub title: &'a str,
    pub tip: &'a str,
    pub back: Option<&'a str>,
    pub acts: Vec<Act<A>>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick<A> {
    Mode(Mode),
    Back,
    Close,
    Act(A),
}

/// Cómo se escriben los modos según el sitio: todos con su nombre, solo el elegido con nombre, o solo los iconos.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fit {
    Names,
    Chosen,
    Icons,
}

/// `names`: lo que mide cada modo con su nombre; `icon`: lo que mide uno sin él; `chosen`: el índice del elegido.
fn fit(names: &[f32], icon: f32, chosen: usize, room: f32) -> Fit {
    if names.iter().sum::<f32>() <= room {
        Fit::Names
    } else if names[chosen] + icon * (names.len() - 1) as f32 <= room {
        Fit::Chosen
    } else {
        Fit::Icons
    }
}

const TAB_H: f32 = 28.0;
const ICON_W: f32 = 18.0;

pub fn ui<A: Copy>(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, head: &Head<A>) -> Option<Pick<A>> {
    let mut pick = None;
    let slot = ui.painter().add(egui::Shape::Noop);
    let inner = ui.scope(|ui| {
        style(ui, look, chrome);
        ui.spacing_mut().item_spacing.x = S1;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if close(ui, look).clicked() {
                    pick = Some(Pick::Close);
                }
                ui.with_layout(Layout::left_to_right(egui::Align::Center), |ui| {
                    if let Some(m) = modes(ui, look, chrome, head.mode) {
                        pick = Some(Pick::Mode(m));
                    }
                });
            });
        });
        if head.title.is_empty() && head.acts.is_empty() && head.back.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            if let Some(tip) = head.back
                && back(ui, look).on_hover_text(tip).clicked()
            {
                pick = Some(Pick::Back);
            }
            // En un panel estrecho los botones bajan a su propia fila y el título no se queda en nada.
            // Una ruta se escribe tal cual, también en «Retro».
            let shown = if head.mode == Mode::Files { head.title.to_string() } else { caption(look, head.title) };
            let title = |ui: &mut egui::Ui| {
                let r = ui.add(Label::new(RichText::new(shown.as_str()).color(rgb(look.fg)).strong()).truncate());
                if !head.tip.is_empty() {
                    r.on_hover_text(head.tip);
                }
            };
            if ui.available_width() < acts_width(ui, look, &head.acts) + TITLE_MIN {
                title(ui);
            } else {
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    for a in head.acts.iter().rev() {
                        act(ui, look, a, &mut pick);
                    }
                    ui.with_layout(Layout::left_to_right(egui::Align::Center), title);
                });
            }
        });
        if ui.available_width() < acts_width(ui, look, &head.acts) + TITLE_MIN + if head.back.is_some() { TAB_H + S1 } else { 0.0 } {
            ui.horizontal_wrapped(|ui| {
                for a in &head.acts {
                    act(ui, look, a, &mut pick);
                }
            });
        }
        ui.add_space(S1);
    });
    // El fondo de la skin, hasta los bordes del panel del visor (`App` le pone `S2` y `S1` de margen).
    let r = inner.response.rect;
    let r = Rect::from_min_max(r.min - vec2(S2, S1), pos2(ui.max_rect().right() + S2, r.bottom()));
    let line = rgb(if look.skin.is_pixel() { chrome.focus_bg } else { look.weak }).gamma_multiply(if look.skin.is_pixel() { 1.0 } else { 0.5 });
    ui.painter().set(slot, egui::Shape::Vec(vec![
        egui::Shape::rect_filled(r, 0.0, rgb(chrome.side_bg)),
        egui::Shape::hline(r.x_range(), r.bottom(), Stroke::new(if look.skin.is_pixel() { crate::skins::PIXEL_LINE } else { LINE }, line)),
    ]));
    ui.add_space(S1);
    pick
}

/// Lo mínimo que se deja al título antes de bajar los botones a otra fila.
const TITLE_MIN: f32 = 120.0;

fn text_width(ui: &egui::Ui, look: &Look, t: &str) -> f32 {
    if look.skin.is_pixel() {
        return crate::pixel_font::width(t, PIXEL_PX);
    }
    ui.painter().layout_no_wrap(caption(look, t), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x
}

fn acts_width<A>(ui: &egui::Ui, look: &Look, acts: &[Act<A>]) -> f32 {
    let pad = 2.0 * if look.skin.is_pixel() { crate::skins::PIXEL_BORDER + S2 + 1.0 } else { ui.spacing().button_padding.x };
    acts.iter().map(|a| text_width(ui, look, a.label) + pad + ui.spacing().item_spacing.x).sum()
}

fn act<A: Copy>(ui: &mut egui::Ui, look: &Look, a: &Act<A>, pick: &mut Option<Pick<A>>) {
    let r = match a.on {
        // Encendido: relleno, no solo otro color de letra.
        Some(true) if look.skin.is_pixel() => crate::module_view::button_with(ui, look, a.label, true, Some((pix::BUTTON, Color32::WHITE))),
        Some(true) => ui.add(egui::Button::selectable(true, caption(look, a.label))),
        _ => button(ui, look, a.label, true),
    };
    if r.on_hover_text(a.tip).clicked() {
        *pick = Some(Pick::Act(a.id));
    }
}

/// Los cinco modos. Devuelve el que se pulsa si no es el elegido.
fn modes(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, now: Mode) -> Option<Mode> {
    let modes: Vec<Mode> = Mode::ALL.into_iter().filter(|m| *m != Mode::Modules || crate::actions::available(crate::actions::Action::Modules)).collect();
    let gap = ui.spacing().item_spacing.x;
    let icon = ICON_W + 2.0 * S2 + gap;
    let names: Vec<f32> = modes.iter().map(|m| text_width(ui, look, m.label()) + icon + S1).collect();
    let chosen = modes.iter().position(|m| *m == now).unwrap_or(0);
    let fit = fit(&names, icon, chosen, ui.available_width());
    let mut pick = None;
    for (i, m) in modes.into_iter().enumerate() {
        let on = m == now;
        let named = fit == Fit::Names || (fit == Fit::Chosen && on);
        let w = if named { names[i] } else { icon } - gap;
        let (rect, r) = ui.allocate_exact_size(vec2(w.round(), TAB_H), Sense::click());
        let fg = tab(ui, look, chrome, rect, &r, on);
        let mut c = Canvas::default();
        art::icon(&mut c, pos2(rect.left() + S2 + ICON_W / 2.0, rect.center().y).round(), m.icon(), fg);
        c.paint(ui.painter());
        if named {
            let x = rect.left() + S2 + ICON_W + S1;
            if look.skin.is_pixel() {
                art::text_in(ui.painter(), rect, x, m.label(), fg, None);
            } else {
                ui.painter().text(pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, caption(look, m.label()), egui::TextStyle::Button.resolve(ui.style()), fg);
            }
        }
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, m.label()));
        let tip = if named { m.tip().to_string() } else { format!("{}: {}", m.label(), m.tip()) };
        if r.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
            pick = Some(m);
        }
    }
    pick
}

/// Pinta la caja de un modo y devuelve el color de su texto.
fn tab(ui: &egui::Ui, look: &Look, chrome: &Chrome, rect: Rect, r: &egui::Response, on: bool) -> Color32 {
    let p = ui.painter();
    if look.skin.is_pixel() {
        let (bg, border, fg) = if on { (pix::PIN_BG, pix::USER_BORDER, rgb(chrome.fg)) } else { (pix::INK, pix::tool_border(), rgb(chrome.weak)) };
        art::button_box(p, rect, bg, border, r, !on);
        return if r.hovered() { rgb(chrome.fg) } else { fg };
    }
    match (on, look.skin) {
        // Vídeo inverso, como la pestaña activa de «Retro».
        (true, Skin::Retro) => {
            p.rect_filled(rect, 0.0, rgb(chrome.band_bg));
            rgb(chrome.band_fg)
        }
        (true, _) => {
            p.rect_filled(rect, look.radius, rgb(chrome.focus_bg));
            p.hline(rect.x_range(), rect.bottom() - 1.0, Stroke::new(2.0, rgb(look.accent)));
            rgb(chrome.focus_fg)
        }
        (false, _) => {
            if r.hovered() {
                p.rect_filled(rect, look.radius, rgb(chrome.focus_bg).gamma_multiply(crate::skins::HOVER_DIM));
            }
            rgb(if r.hovered() { chrome.fg } else { chrome.weak })
        }
    }
}

/// Un botón cuadrado de la cabecera sin texto. Devuelve el hueco donde va su dibujo y el color.
fn square(ui: &mut egui::Ui, look: &Look) -> (Rect, egui::Response, Color32) {
    let (rect, r) = ui.allocate_exact_size(vec2(TAB_H, TAB_H), Sense::click());
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    let fg = rgb(if r.hovered() { look.fg } else { look.weak });
    let face = if look.skin.is_pixel() {
        art::button_box(ui.painter(), rect, pix::BUTTON_DIM, pix::tool_border(), &r, true)
    } else {
        ui.painter().rect_stroke(rect.shrink(LINE), look.radius, Stroke::new(LINE, fg.gamma_multiply(0.6)), egui::StrokeKind::Inside);
        rect
    };
    (face, r, fg)
}

fn close(ui: &mut egui::Ui, look: &Look) -> egui::Response {
    let (face, r, fg) = square(ui, look);
    let mut c = Canvas::default();
    art::icon(&mut c, face.center(), art::CROSS, fg);
    c.paint(ui.painter());
    r.on_hover_text("Cerrar el visor")
}

/// La flecha «←», dibujada: las fuentes de egui no la tienen.
fn back(ui: &mut egui::Ui, look: &Look) -> egui::Response {
    let (face, r, fg) = square(ui, look);
    let mut c = Canvas::default();
    art::icon(&mut c, face.center(), &["...#...", "..##...", ".######", "#######", ".######", "..##...", "...#..."], fg);
    c.paint(ui.painter());
    r
}

/// Un aviso centrado para un modo que aún no tiene nada que enseñar: qué pasa y qué se puede hacer.
pub fn empty(ui: &mut egui::Ui, look: &Look, icon: Sprite, title: &str, text: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.28).max(S2));
        let (rect, _) = ui.allocate_exact_size(vec2(64.0, 56.0), Sense::hover());
        let mut c = Canvas::default();
        let (color, scale) = (rgb(look.accent), 6.0);
        let size = vec2(icon[0].len() as f32, icon.len() as f32) * scale;
        c.sprite((rect.center() - size / 2.0).round(), scale, icon, |b| match b {
            b'#' => Some(color),
            b'+' => Some(art::blend(color, rgb(look.bg), 0.6)),
            b'o' => Some(art::blend(color, Color32::WHITE, 0.5)),
            _ => None,
        });
        c.paint(ui.painter());
        ui.add_space(S2);
        ui.label(RichText::new(caption(look, title)).size(TEXT * 1.2).color(rgb(look.fg)).strong());
        ui.set_max_width(360.0);
        ui.label(RichText::new(text).color(rgb(look.weak)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_nombres_se_quitan_segun_el_sitio() {
        let names = [100.0, 80.0, 90.0, 120.0, 90.0];
        assert_eq!(fit(&names, 36.0, 1, 480.0), Fit::Names);
        assert_eq!(fit(&names, 36.0, 1, 479.0), Fit::Chosen);
        assert_eq!(fit(&names, 36.0, 1, 224.0), Fit::Chosen, "80 + 4 × 36");
        assert_eq!(fit(&names, 36.0, 1, 223.0), Fit::Icons);
    }

    #[test]
    fn los_dibujos_son_rectangulares() {
        for m in Mode::ALL {
            let rows = m.icon();
            assert!(rows.iter().all(|r| r.len() == rows[0].len()), "{m:?}");
        }
    }

    /// Pinta la cabecera en `skin` a `width` puntos y devuelve hasta dónde llega lo pintado por la derecha.
    fn ancho(skin: Skin, width: f32) -> f32 {
        let theme = crate::themes::by_name("Catppuccin Mocha").unwrap();
        let pal = crate::themes::palette(&theme);
        let (look, chrome) = (crate::skins::look(skin, &theme, &pal), crate::skins::chrome(skin, &theme, &pal));
        let ctx = egui::Context::default();
        let mut right = 0.0;
        for _ in 0..2 {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 600.0))), ..Default::default() };
            ctx.run_ui(input, |ui| {
                let head = Head { mode: Mode::Files, title: "crates/arusty/src/viewer.rs", tip: "", back: Some("Volver"), acts: vec![Act::new(1, "Abrir en editor", ""), Act::new(2, "Abrir carpeta", "")] };
                super::ui(ui, &look, &chrome, &head);
                right = ui.min_rect().right();
            }).textures_delta.clear();
        }
        right
    }

    #[test]
    fn cabe_en_un_panel_estrecho_en_todas_las_skins() {
        for skin in crate::skins::ALL {
            for w in [320.0, 420.0, 700.0] {
                assert!(ancho(skin, w) <= w + 0.5, "{skin:?} a {w}: {}", ancho(skin, w));
            }
        }
    }
}
