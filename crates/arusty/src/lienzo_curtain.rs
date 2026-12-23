//! El antes y el después en «Cambios»: qué pantallas cambiaron en el turno (`strip`) y, al elegir una, sus dos capturas con una
//! cortina que se arrastra entre ellas (`curtain`). Las capturas y sus zonas las hace `lienzo_views.rs`; aquí se leen en un hilo,
//! reducidas al ancho en el que se ven, y se sueltan al cerrar.

use egui::{Color32, FontId, Label, Rect, RichText, Sense, Vec2, pos2, vec2};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use crate::conversation_view::pix;
use crate::lienzo_draw as draw;
use crate::lienzo_views::{self as views, Device, Pair, screen_name};
use crate::module_view::row_button;
use crate::pixel_art::{self as art, Canvas};
use crate::skins::{Chrome, Look};
use crate::themes::scale::{S1, S2, SMALL, TEXT};
use crate::viewer::{ViewerAction, count, rgb};

const PREV: art::Sprite = &["...#", "..##", ".###", "####", ".###", "..##", "...#"];
const NEXT: art::Sprite = &["#...", "##..", "###.", "####", "###.", "##..", "#..."];

type Images = Result<[egui::ColorImage; 2], String>;

/// Lo que se está viendo.
struct Open {
    pair: Pair,
    /// Ancho en píxeles con el que se leyeron.
    width: u32,
    rx: Option<Receiver<Images>>,
    tex: Option<[egui::TextureHandle; 2]>,
    error: Option<String>,
    zone: usize,
    /// Hay que llevar a la vista la zona elegida.
    go: bool,
}

pub struct Screens {
    open: Option<Open>,
    /// Dónde está la cortina, de 0 (todo es el después) a 1.
    cut: f32,
    /// Capturas (`ARUSTY_VISOR_PANTALLA=<n>`): abre la pantalla n.
    demo: Option<usize>,
    pub wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for Screens {
    fn default() -> Self {
        Screens { open: None, cut: 0.5, demo: std::env::var("ARUSTY_VISOR_PANTALLA").ok().and_then(|n| n.parse().ok()), wake: None }
    }
}

fn amber(look: &Look, ui: &egui::Ui) -> Color32 {
    if look.skin.is_pixel() { pix::AMBER } else { ui.visuals().warn_fg_color }
}

fn small(text: impl Into<String>, color: Color32) -> RichText {
    RichText::new(text).size(SMALL).color(color)
}

impl Screens {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    /// Las pantallas que cambiaron en el turno que empezó en `from`; `to`: cuándo empezó el siguiente.
    pub fn strip(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &Chrome, session: &str, from: u64, to: Option<u64>) -> Option<ViewerAction> {
        let inside = |at: u64| at >= from && to.is_none_or(|t| at < t);
        let (pairs, working, same, off) = {
            let b = views::board();
            let pairs: Vec<Pair> = views::of_turn(&b.pairs, session, from, to).into_iter().cloned().collect();
            (pairs, b.working.as_ref().is_some_and(|(s, at)| s == session && inside(*at)), b.same.iter().find(|(s, at, _)| s == session && inside(*at)).map(|x| x.2), b.off)
        };
        // Otro turno: lo que se veía ya no es de aquí.
        if self.open.as_ref().is_some_and(|o| !pairs.contains(&o.pair)) {
            self.open = None;
        }
        if let Some(p) = self.demo.and_then(|n| pairs.get(n.saturating_sub(1))) {
            self.demo = None;
            self.show(p.clone());
        }
        let weak = rgb(look.weak);
        if off {
            // Solo se recuerda en el último turno: en los demás no aporta nada.
            if to.is_some() {
                return None;
            }
            return ui.horizontal(|ui| {
                ui.label(small("El antes y después está apagado.", weak));
                row_button(ui, look, "Encender", true, None).on_hover_text("Guarda las pantallas que visitas en el Lienzo y las compara al acabar cada turno").clicked().then_some(ViewerAction::Views(true))
            }).inner;
        }
        if working {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                let mut c = Canvas::default();
                art::hourglass(&mut c, r.center(), amber(look, ui), ui.input(|i| i.time));
                c.paint(ui.painter());
                ui.label(small("Comparando las pantallas que has visitado…", weak));
            });
            ui.ctx().request_repaint_after(Duration::from_millis(400));
        }
        if pairs.is_empty() {
            if let Some(n) = same.filter(|_| !working) {
                ui.label(small(if n == 1 { "Antes y después: la pantalla que has visitado se ve igual.".to_string() } else { format!("Antes y después: las {n} pantallas que has visitado se ven igual.") }, weak));
            }
            return None;
        }
        let mut action = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Antes y después").color(rgb(look.fg)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if row_button(ui, look, "Apagar", true, None).on_hover_text("Deja de guardar las pantallas que visitas y borra las guardadas").clicked() {
                    action = Some(ViewerAction::Views(false));
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(S1);
            for p in &pairs {
                let on = self.open.as_ref().is_some_and(|o| o.pair == *p);
                let icon = if p.surprise { draw::WARN } else if p.device == Device::Phone { draw::PHONE } else { draw::DESKTOP };
                let name = format!("{} · {}", screen_name(&p.title, &p.url), p.device.name());
                let r = tab(ui, look, chrome, icon, &name, on, p.surprise);
                let tip = format!("{}\n{} {}{}", p.url, count(p.zones.len(), "zona"), if p.zones.len() == 1 { "distinta" } else { "distintas" }, if p.surprise { "\nNadie habló de esta pantalla en el turno" } else { "" });
                if r.on_hover_text(tip).clicked() {
                    if on { self.open = None } else { self.show(p.clone()) }
                }
            }
        });
        let mut names: Vec<String> = pairs.iter().filter(|p| p.surprise).map(|p| screen_name(&p.title, &p.url)).collect();
        names.dedup();
        if !names.is_empty() {
            let text = if names.len() == 1 { format!("También ha cambiado {}, y nadie habló de ella en este turno.", names[0]) } else { format!("También han cambiado {}, y nadie habló de ellas en este turno.", names.join(", ")) };
            ui.add(Label::new(small(text, amber(look, ui))).wrap());
        }
        action
    }

    fn show(&mut self, pair: Pair) {
        self.cut = 0.5;
        self.open = Some(Open { pair, width: 0, rx: None, tex: None, error: None, zone: 0, go: true });
    }

    /// Las dos capturas de la pantalla elegida, en todo el hueco que queda.
    pub fn curtain(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &Chrome) {
        let mut close = false;
        let Some(o) = &mut self.open else { return };
        let total = o.pair.zones.len();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = S1;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if draw::tool(ui, look, chrome, art::CROSS, "", false, true).on_hover_text("Volver al código").clicked() {
                    close = true;
                }
                if total > 1 {
                    if draw::tool(ui, look, chrome, NEXT, "", false, true).on_hover_text("Zona siguiente").clicked() {
                        (o.zone, o.go) = ((o.zone + 1) % total, true);
                    }
                    if draw::tool(ui, look, chrome, PREV, "", false, true).on_hover_text("Zona anterior").clicked() {
                        (o.zone, o.go) = ((o.zone + total - 1) % total, true);
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let text = if total > 1 { format!("Zona {} de {total}", o.zone + 1) } else { "Una zona distinta".to_string() };
                    ui.label(RichText::new(text).color(draw::mark_color(look)));
                    ui.add(Label::new(small("Arrastra la cortina", rgb(look.weak))).truncate());
                });
            });
        });
        let real = if o.pair.device == Device::Phone { 390.0 } else { 1280.0 };
        crate::viewer_kit::well(ui, look, |ui| {
            let width = (ui.available_width() - 10.0).clamp(60.0, real);
            let px = (width * ui.ctx().pixels_per_point()).round() as u32;
            // Con otro ancho se leen otra vez; un par de puntos arriba o abajo no se notan.
            if o.rx.is_none() && o.error.is_none() && o.width.abs_diff(px) > 48 {
                o.width = px;
                o.rx = Some(read(&o.pair, px, self.wake.clone()));
            }
            if let Some(got) = o.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                o.rx = None;
                match got {
                    Ok(imgs) => o.tex = Some(imgs.map(|i| ui.ctx().load_texture("antes-y-despues", i, egui::TextureOptions::LINEAR))),
                    Err(e) => o.error = Some(e),
                }
            }
            if let Some(e) = &o.error {
                return drop(ui.label(small(e.as_str(), rgb(look.error))));
            }
            let Some(tex) = &o.tex else { return drop(ui.label(small("Cargando las capturas…", rgb(look.weak)))) };
            let area = ui.max_rect();
            let scale = width / real;
            let tall = tex.iter().map(|t| width * t.resolution_vec2().y / t.resolution_vec2().x).fold(0.0, f32::max);
            let mut scroll = egui::ScrollArea::vertical().id_salt("lienzo-cortina").auto_shrink(false);
            if std::mem::take(&mut o.go) && let Some(z) = o.pair.zones.get(o.zone) {
                let y = z.after.top().min(z.before.top()) * scale;
                scroll = scroll.vertical_scroll_offset((y - area.height() / 3.0).clamp(0.0, (tall - area.height()).max(0.0)));
                // La cortina, por la mitad de la zona: se ven sus dos lados.
                self.cut = (z.after.union(z.before).center().x / real).clamp(0.05, 0.95);
            }
            let cut = &mut self.cut;
            scroll.show_viewport(ui, |ui, _| {
                let (whole, _) = ui.allocate_exact_size(vec2(ui.available_width(), tall), Sense::hover());
                let left = (whole.center().x - width / 2.0).round();
                let r = Rect::from_min_size(pos2(left, whole.top()), vec2(width, tall));
                let x = (r.left() + width * *cut).round();
                let clip = ui.clip_rect();
                for (i, t) in tex.iter().enumerate() {
                    let side = if i == 0 { Rect::everything_left_of(x) } else { Rect::everything_right_of(x) };
                    let img = Rect::from_min_size(r.min, vec2(width, width * t.resolution_vec2().y / t.resolution_vec2().x));
                    ui.painter().with_clip_rect(clip.intersect(side)).image(t.id(), img, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    // Cada lado marca la zona donde está en su captura.
                    let p = ui.painter().with_clip_rect(clip.intersect(side).intersect(r.expand(4.0)));
                    for (n, z) in o.pair.zones.iter().enumerate() {
                        let z = if i == 0 { z.before } else { z.after };
                        let z = Rect::from_min_max(r.min + z.min.to_vec2() * scale, r.min + z.max.to_vec2() * scale);
                        if z.height() < 2.0 {
                            // Aquí se añade o se quita algo: una raya donde iría.
                            p.rect_filled(Rect::from_min_size(z.min - vec2(0.0, 1.0), vec2(z.width(), 3.0)), 0.0, draw::mark_color(look));
                        } else {
                            draw::outline(&p, look, z.expand(3.0), false);
                            if n == o.zone {
                                draw::outline(&p, look, z.expand(3.0), false);
                            }
                        }
                    }
                }
                let drag = ui.interact(r.intersect(clip), ui.scope_id().with("cortina"), Sense::click_and_drag());
                if let Some(at) = drag.interact_pointer_pos() {
                    *cut = ((at.x - r.left()) / width).clamp(0.0, 1.0);
                }
                if drag.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                let seen = clip.intersect(r);
                blade(ui.painter(), look, x, seen, drag.dragged());
                for (text, on_left) in [("Antes", true), ("Después", false)] {
                    label(ui.painter(), look, text, seen, x, on_left);
                }
            });
        });
        if close {
            self.open = None;
        }
    }
}

/// La cortina: una raya con su tirador en el centro de lo que se ve.
fn blade(p: &egui::Painter, look: &Look, x: f32, seen: Rect, held: bool) {
    let color = if held { Color32::WHITE } else { draw::mark_color(look) };
    let dark = if look.skin.is_pixel() { pix::OUTLINE } else { Color32::from_black_alpha(170) };
    p.rect_filled(Rect::from_min_max(pos2(x - 3.0, seen.top()), pos2(x + 3.0, seen.bottom())), 0.0, dark);
    p.rect_filled(Rect::from_min_max(pos2(x - 1.0, seen.top()), pos2(x + 1.0, seen.bottom())), 0.0, color);
    let grip = Rect::from_center_size(pos2(x, seen.center().y), vec2(34.0, 24.0));
    let ink = art::ink(color);
    let mut c = Canvas::default();
    if look.skin.is_pixel() {
        art::boxed(&mut c, grip, color, art::blend(color, Color32::WHITE, 0.4), art::Level::Mid);
    } else {
        p.rect_filled(grip.expand(1.5), look.radius, dark);
        p.rect_filled(grip, look.radius, color);
    }
    art::icon(&mut c, grip.center() - vec2(8.0, 0.0), PREV, ink);
    art::icon(&mut c, grip.center() + vec2(8.0, 0.0), NEXT, ink);
    c.paint(p);
}

/// «Antes» y «Después», pegados arriba, cada uno en su lado. Si la cortina no le deja sitio, no sale.
fn label(p: &egui::Painter, look: &Look, text: &str, seen: Rect, x: f32, left: bool) {
    let fg = if look.skin.is_pixel() { pix::TEXT } else { rgb(look.fg) };
    let g = p.layout_no_wrap(text.into(), FontId::monospace(SMALL + 1.0), fg);
    let size = g.size() + vec2(S2 * 2.0, S1 * 2.0);
    let room = if left { x - seen.left() } else { seen.right() - x };
    if room < size.x + S2 * 2.0 {
        return;
    }
    let at = if left { seen.left_top() + Vec2::splat(S2) } else { pos2(seen.right() - size.x - S2, seen.top() + S2) };
    let r = art::snap(Rect::from_min_size(at, size));
    if look.skin.is_pixel() {
        let mut c = Canvas::default();
        art::boxed(&mut c, r, pix::TOOL_BG, pix::INPUT_BORDER, art::Level::Mid);
        c.paint(p);
    } else {
        p.rect_filled(r, look.radius, rgb(look.bg));
        p.rect_stroke(r, look.radius, egui::Stroke::new(1.0, rgb(look.accent)), egui::StrokeKind::Inside);
    }
    p.galley(r.min + vec2(S2, S1), g, fg);
}

/// El botón de una pantalla: su aparato y su nombre. `warn`: nadie habló de ella.
fn tab(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, icon: art::Sprite, name: &str, on: bool, warn: bool) -> egui::Response {
    let fg = if on { if look.skin.is_pixel() { Color32::WHITE } else { art::ink(rgb(look.accent)) } } else { rgb(look.fg) };
    let g = crate::viewer_kit::one_line(ui.painter(), name, FontId::monospace(TEXT - 1.0), fg, (ui.max_rect().width() - 60.0).max(40.0));
    let size = vec2(g.size().x + art::sprite_size(icon).x + S2 * 3.0, 26.0);
    let (r, resp) = ui.allocate_exact_size(size.round(), Sense::click());
    if look.skin.is_pixel() {
        art::button_box(ui.painter(), r, if on { pix::BUTTON } else { pix::BUTTON_DIM }, if on { pix::USER_BORDER } else { pix::tool_border() }, &resp, true);
    } else {
        let over = resp.hovered();
        ui.painter().rect_filled(r, look.radius, if on { rgb(look.accent) } else if over { rgb(chrome.focus_bg) } else { Color32::TRANSPARENT });
        ui.painter().rect_stroke(r, look.radius, egui::Stroke::new(1.0, if on || over { rgb(look.accent) } else { rgb(look.weak).gamma_multiply(0.5) }), egui::StrokeKind::Inside);
    }
    let lift = if look.skin.is_pixel() { 2.0 } else { 0.0 };
    let mut c = Canvas::default();
    art::icon(&mut c, pos2(r.left() + S2 + art::sprite_size(icon).x / 2.0, r.center().y - lift), icon, if warn && !on { amber(look, ui) } else { fg });
    c.paint(ui.painter());
    ui.painter().galley(pos2(r.left() + S2 * 2.0 + art::sprite_size(icon).x, r.center().y - lift - g.size().y / 2.0), g, fg);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Lee las dos capturas en un hilo, con `width` píxeles de ancho como mucho.
fn read(pair: &Pair, width: u32, wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Receiver<Images> {
    let (tx, rx) = channel();
    let files = [pair.before.clone(), pair.after.clone()];
    let _ = std::thread::Builder::new().name("arusty-antes-despues".into()).spawn(move || {
        let one = |f: &PathBuf| {
            let bytes = std::fs::read(f).map_err(|_| "Las capturas de esta pantalla ya no están: se borran a la semana.".to_string())?;
            crate::picture::thumbnail(&bytes, width, 1 << 14, 256 << 20).ok_or_else(|| "La captura está dañada.".to_string())
        };
        let both = one(&files[0]).and_then(|a| Ok([a, one(&files[1])?]));
        let _ = tx.send(both);
        crate::plataforma::trim_memory();
        if let Some(w) = wake {
            w();
        }
    });
    rx
}
