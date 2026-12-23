//! La tarjeta de la mesa de retoques (`lienzo_desk.rs`): sus cinco pestañas (caja, color, borde, letra y texto), los valores que
//! ya usa la web, el selector de color y la lista de cambios. Solo pinta y llama a `Desk::set`.

use egui::{Color32, FontId, Label, Rect, RichText, Sense, Stroke, StrokeKind, UiBuilder, Vec2, pos2, vec2};

use crate::conversation_view::pix;
use crate::lienzo_desk::{Act, Desk, Stage, Tab, band_color};
use crate::lienzo_draw::{self as draw, Card};
use crate::lienzo_touch::{Rgba, css_px, from_hsv, hex, label, parse_hex, parse_rgb, pretty, spoken, to_hsv};
use crate::module_view::{button, button_with, row_button};
use crate::pixel_art::{self as art, Canvas, Level, Sprite};
use crate::skins::{Chrome, Look};
use crate::themes::scale::{LINE, S1, S2, SMALL, TEXT};
use crate::viewer::rgb;

pub const TOUCH: Sprite = &["......##", ".....###", "....###.", "...###..", ".o###...", ".oo#....", "o+oo....", "+++....."];
const BOX: Sprite = &["#########", "#.......#", "#.ooooo.#", "#.o...o.#", "#.o...o.#", "#.ooooo.#", "#.......#", "#########"];
const DROP: Sprite = &["...#...", "...#...", "..###..", ".#####.", "#o#####", "#o#####", "#oo###+", ".####+."];
const CORNER: Sprite = &["..#######", ".##......", "##.......", "#...oooo.", "#..o.....", "#..o.....", "#..o.....", "#........"];
const LETTER: Sprite = &["..##...", "..##...", ".#..#..", ".#..#..", ".####..", "#....#.", "#....#."];
const LINES: Sprite = &["#######", "", "#####..", "", "#######", "", "###...."];
const UNDO: Sprite = &["..#.....", ".##.....", "######..", ".##...#.", "..#...#.", "......#.", "..####.."];
const REDO: Sprite = &[".....#..", ".....##.", "..######", ".#...##.", ".#...#..", ".#......", "..####.."];
const UP: Sprite = &["...#...", "..###..", ".#####.", "...#...", "...#...", "...####"];

/// Alto de los controles de una pestaña: el mismo en todas, para que la tarjeta no salte al cambiar.
const BODY: f32 = 128.0;
const ROW: f32 = 26.0;
/// Con menos ancho, dos columnas no dejan sitio a los valores de la web.
const NARROW: f32 = 420.0;

fn note(ui: &mut egui::Ui, look: &Look, text: &str) {
    ui.add(Label::new(RichText::new(text).size(SMALL).color(rgb(look.weak))).wrap());
}

/// Un hueco de la tarjeta con su propia disposición.
fn within<R>(ui: &mut egui::Ui, r: Rect, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let mut child = ui.new_child(UiBuilder::new().max_rect(r));
    child.set_clip_rect(r.expand(3.0).intersect(ui.clip_rect()));
    add(&mut child)
}

/// Un cuadro de color, con el damero de debajo si deja ver lo de detrás.
fn swatch(p: &egui::Painter, look: &Look, r: Rect, c: Rgba, on: bool) {
    let r = art::snap(r);
    if c[3] < 255 {
        p.rect_filled(r, 0.0, Color32::WHITE);
        let half = r.size() / 2.0;
        for at in [r.min, r.center()] {
            p.rect_filled(Rect::from_min_size(at, half), 0.0, Color32::from_gray(0xb0));
        }
    }
    p.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]));
    if look.skin.is_pixel() {
        let mut m = Canvas::default();
        art::ring(&mut m, r.expand(2.0), &[1.0, 0.0], [Some(if on { pix::AMBER } else { pix::OUTLINE }); 4]);
        if !on {
            art::ring(&mut m, r, &[0.0], [Some(Color32::from_white_alpha(50)), None, None, Some(Color32::from_white_alpha(50))]);
        }
        m.paint(p);
    } else {
        p.rect_stroke(r, 0.0, Stroke::new(LINE, Color32::from_black_alpha(150)), StrokeKind::Outside);
        if on {
            p.rect_stroke(r.expand(1.0), 0.0, Stroke::new(2.0, rgb(look.accent)), StrokeKind::Outside);
        }
    }
}

impl Desk {
    pub(super) fn card(&mut self, ui: &egui::Ui, look: &Look, chrome: &Chrome, s: &Stage, price: Option<f64>, to: bool) -> Option<Act> {
        if self.touch.current.is_none() || self.writing {
            return None;
        }
        let id = egui::Id::unique("lienzo-mesa");
        let width = (s.area.width() - S2 * 2.0).min(600.0);
        let size = draw::card_size(ui.ctx(), id, width);
        // Donde no tape lo que se retoca. Con el ratón pulsado no se mueve.
        if let Some(el) = self.place(s).filter(|_| !ui.input(|i| i.pointer.any_down())) {
            let (over_low, over_high) = (el.bottom() + 24.0 > s.area.bottom() - size.y, el.top() - 24.0 < s.area.top() + size.y);
            if over_low != over_high {
                self.low = !over_low;
            }
        }
        let y = if self.low { s.area.bottom() - size.y - S2 } else { s.area.top() + S2 };
        let at = pos2(s.area.center().x - width / 2.0, y);
        let mut act = None;
        draw::card(ui.ctx(), id, look, chrome, Card::Note, at, width, None, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(S1);
            act = self.head(ui, look, chrome);
            if !self.list {
                self.tabs(ui, look, chrome);
            }
            // En un panel estrecho, los valores de la web van debajo de los controles.
            let tall = if ui.available_width() < NARROW { BODY + 66.0 } else { BODY };
            let (body, _) = ui.allocate_exact_size(vec2(ui.available_width(), if self.list { tall + draw::BUTTON + S1 } else { tall }), Sense::hover());
            within(ui, body, |ui| {
                if self.list {
                    self.changes(ui, look);
                } else {
                    match self.tab {
                        Tab::Box => self.box_tab(ui, look),
                        Tab::Color => self.color_tab(ui, look),
                        Tab::Border => self.border_tab(ui, look, chrome),
                        Tab::Letter => self.letter_tab(ui, look, chrome),
                        Tab::Text => self.text_tab(ui, look, s),
                    }
                }
            });
            act = self.bottom(ui, look, price, to).or(act.take());
        });
        act
    }

    fn head(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &Chrome) -> Option<Act> {
        let mut act = None;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if draw::tool(ui, look, chrome, art::CROSS, "", false, true).on_hover_text("Cerrar. Los retoques se quedan puestos").clicked() {
                    act = Some(Act::Close);
                }
                if draw::tool(ui, look, chrome, REDO, "", false, self.touch.can_redo()).on_hover_text("Rehacer (Ctrl+Shift+Z)").clicked() {
                    self.step(false);
                }
                if draw::tool(ui, look, chrome, UNDO, "", false, self.touch.can_undo()).on_hover_text("Deshacer (Ctrl+Z)").clicked() {
                    self.step(true);
                }
                if draw::tool(ui, look, chrome, UP, "", false, true).on_hover_text("Elegir el elemento que contiene a este").clicked() {
                    act = Some(Act::Up);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if self.list {
                        crate::module_view::title_ui(ui, look, "Tus retoques", draw::mark_color(look));
                        return;
                    }
                    let Some(t) = self.touch.target() else { return };
                    ui.spacing_mut().item_spacing.x = S2;
                    ui.add(Label::new(RichText::new(t.name.as_str()).monospace().size(TEXT).strong().color(draw::mark_color(look))).truncate());
                    if let Some(place) = t.origin.as_ref().and_then(crate::lienzo_marks::Origin::place) {
                        ui.add(Label::new(RichText::new(place).monospace().size(SMALL).color(rgb(look.weak))).truncate());
                    }
                });
            });
        });
        act
    }

    pub fn step(&mut self, back: bool) {
        if back {
            self.touch.undo();
        } else {
            self.touch.redo();
        }
        self.changed();
        self.tint();
    }

    fn tabs(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &Chrome) {
        let text = self.touch.target().is_some_and(|t| t.facts.text.is_some());
        let list = [(Tab::Box, BOX, "Caja"), (Tab::Color, DROP, "Color"), (Tab::Border, CORNER, "Borde"), (Tab::Letter, LETTER, "Letra"), (Tab::Text, LINES, "Texto")];
        let named = ui.available_width() >= if look.skin.is_pixel() { 500.0 } else { 440.0 };
        ui.horizontal(|ui| {
            for (tab, icon, name) in list {
                let on = self.tab == tab;
                let enabled = tab != Tab::Text || text;
                let r = draw::tool(ui, look, chrome, icon, if named || on { name } else { "" }, on, enabled);
                let r = r.on_hover_text(if enabled { name } else { "Este elemento no tiene texto propio: señala el texto que quieras cambiar" });
                if r.clicked() {
                    self.tab = tab;
                    self.active = match tab {
                        Tab::Border => "border-radius",
                        Tab::Letter => "font-size",
                        _ => "padding-top",
                    };
                    if tab == Tab::Color {
                        self.tint();
                    }
                }
            }
        });
    }

    /// Un número que se arrastra o se escribe. `None`: el valor es `normal` o algo que no es un número.
    #[allow(clippy::too_many_arguments)]
    fn figure_at(&mut self, ui: &mut egui::Ui, look: &Look, r: Rect, prop: &'static str, (min, max): (f32, f32), step: f32, framed: bool) {
        let mut v = self.px(prop);
        let was = v;
        let changed = self.touch.change(prop).is_some();
        let on = self.active == prop;
        if framed {
            crate::viewer_kit::field(ui.painter(), look, r, on);
        }
        let response = ui.scope(|ui| {
            let color = if changed { draw::mark_color(look) } else { rgb(look.fg) };
            let w = &mut ui.visuals_mut().widgets;
            for s in [&mut w.inactive, &mut w.hovered, &mut w.active] {
                (s.bg_stroke, s.weak_bg_fill, s.fg_stroke.color, s.expansion) = (Stroke::NONE, Color32::TRANSPARENT, color, 0.0);
            }
            w.hovered.fg_stroke.color = if look.skin.is_pixel() { Color32::WHITE } else { rgb(look.accent) };
            ui.spacing_mut().button_padding = vec2(2.0, 0.0);
            ui.spacing_mut().interact_size = r.size();
            let drag = egui::DragValue::new(&mut v).speed(step * 0.35).range(min..=max).update_while_editing(false);
            ui.put(r, drag.custom_formatter(|n, _| spoken(n as f32)).custom_parser(|s| s.trim().trim_end_matches("px").trim().replace(',', ".").parse().ok()))
        });
        let response = response.inner.on_hover_cursor(egui::CursorIcon::ResizeHorizontal).on_hover_text(format!("{}. Arrastra a los lados o escribe la cifra", capital(label(prop))));
        if response.clicked() || response.drag_started() || response.gained_focus() {
            self.active = prop;
        }
        if (v - was).abs() < 0.001 {
            return;
        }
        let held = response.dragged() || response.drag_stopped();
        if step < 1.0 {
            self.set(&[(prop, css_px((v / step).round() * step, None))], held);
        } else {
            let mods = ui.input(|i| i.modifiers);
            // Escrita, la cifra va tal cual; arrastrando, los valores de la web tiran de ella.
            self.slide(prop, v, if held && !mods.alt { 1.6 } else { 0.0 }, mods.shift, held);
        }
    }

    /// Una fila: el nombre y su número.
    fn row(&mut self, ui: &mut egui::Ui, look: &Look, name: &str, prop: &'static str, range: (f32, f32), step: f32) {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, name, FontId::monospace(SMALL), rgb(look.weak));
        let field = Rect::from_min_max(pos2(r.right() - 62.0, r.top() + 1.0), r.max - vec2(0.0, 1.0));
        self.figure_at(ui, look, field, prop, range, step, true);
    }

    /// Los valores que ya usa la web para la propiedad activa. Un clic lo pone.
    fn suggestions(&mut self, ui: &mut egui::Ui, look: &Look) {
        let Some(kind) = Desk::kind(self.active) else { return };
        let now = self.px(self.active);
        let mut steps = self.scale.list(kind).to_vec();
        steps.sort_by(|a, b| a.value.total_cmp(&b.value));
        steps.dedup_by(|a, b| (a.value - b.value).abs() < 0.3 && a.var.is_none() && b.var.is_none());
        let head = if steps.is_empty() { "Esta web no repite ninguna medida".to_string() } else { format!("Valores de la web para {}", label(self.active)) };
        note(ui, look, &head);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(S1);
            for s in steps.iter().take(16) {
                let on = (s.value - now).abs() < 0.3;
                let r = chip(ui, look, &spoken(s.value), s.var.as_deref(), on);
                if r.clicked() {
                    self.set(&[(self.active, css_px(s.value, s.var.as_deref()))], false);
                }
            }
        });
    }

    // --- Caja --------------------------------------------------------------------------------------------------------------

    fn box_tab(&mut self, ui: &mut egui::Ui, look: &Look) {
        let all = ui.max_rect();
        let left = Rect::from_min_size(all.min, vec2(206.0_f32.min(all.width() * 0.52), BODY));
        self.diagram(ui, look, left);
        let narrow = all.width() < NARROW;
        if narrow {
            within(ui, Rect::from_min_max(pos2(all.left(), left.bottom() + S1), all.max), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                self.suggestions(ui, look);
            });
        }
        let right = Rect::from_min_max(pos2(left.right() + S2 * 1.5, all.top()), pos2(all.right(), left.bottom()));
        within(ui, right, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let (inline, flow) = self.touch.target().map_or((false, false), |t| (t.facts.inline, t.facts.flow));
            if inline {
                note(ui, look, "Va dentro de una línea: no tiene ancho ni alto propios.");
            } else {
                let two = ui.available_width() >= 200.0;
                let wide = ui.available_width();
                let pair = |ui: &mut egui::Ui, me: &mut Desk, a: (&str, &'static str), b: (&str, &'static str)| {
                    if two {
                        ui.horizontal(|ui| {
                            for (n, p) in [a, b] {
                                ui.allocate_ui(vec2((wide - S2) / 2.0, ROW), |ui| me.row(ui, look, n, p, (0.0, 4000.0), 1.0));
                                ui.add_space(S1);
                            }
                        });
                    } else {
                        me.row(ui, look, a.0, a.1, (0.0, 4000.0), 1.0);
                        me.row(ui, look, b.0, b.1, (0.0, 4000.0), 1.0);
                    }
                };
                pair(ui, self, ("Ancho", "width"), ("Alto", "height"));
                if flow {
                    pair(ui, self, (if two { "Filas" } else { "Hueco filas" }, "row-gap"), (if two { "Columnas" } else { "Hueco cols." }, "column-gap"));
                }
            }
            if !narrow {
                ui.add_space(2.0);
                self.suggestions(ui, look);
            }
        });
    }

    /// El margen y el relleno, uno dentro de otro, con un número en cada lado.
    fn diagram(&mut self, ui: &mut egui::Ui, look: &Look, r: Rect) {
        let r = art::snap(r.shrink(1.0));
        let inner = art::snap(Rect::from_min_max(r.min + vec2(38.0, 25.0), r.max - vec2(38.0, 25.0)));
        let core = art::snap(Rect::from_min_max(inner.min + vec2(34.0, 23.0), inner.max - vec2(34.0, 23.0)));
        let p = ui.painter().clone();
        for (rect, inside, name) in [(r, false, "margen"), (inner, true, "relleno")] {
            let color = band_color(look, inside);
            let fill = art::blend(rgb(look.bg), color, 0.2);
            if look.skin.is_pixel() {
                let mut c = Canvas::default();
                art::boxed(&mut c, rect, fill, art::blend(fill, color, 0.6), Level::Low);
                c.paint(&p);
            } else {
                p.rect_filled(rect, look.radius, fill);
                p.rect_stroke(rect, look.radius, Stroke::new(LINE, color.gamma_multiply(0.7)), StrokeKind::Inside);
            }
            p.text(rect.min + vec2(5.0, 3.0), egui::Align2::LEFT_TOP, name, FontId::monospace(SMALL - 2.0), art::blend(rgb(look.fg), color, 0.4));
        }
        p.rect_filled(core, 0.0, if look.skin.is_pixel() { pix::INK } else { rgb(look.bg) });
        for (outer, hole, sides) in [(r, inner, ["margin-top", "margin-right", "margin-bottom", "margin-left"]), (inner, core, ["padding-top", "padding-right", "padding-bottom", "padding-left"])] {
            let (cx, cy, w) = (outer.center().x, outer.center().y, 34.0);
            let spots = [
                Rect::from_center_size(pos2(cx, (outer.top() + hole.top()) / 2.0), vec2(w, 20.0)),
                Rect::from_center_size(pos2((hole.right() + outer.right()) / 2.0, cy), vec2(w, 20.0)),
                Rect::from_center_size(pos2(cx, (hole.bottom() + outer.bottom()) / 2.0), vec2(w, 20.0)),
                Rect::from_center_size(pos2((outer.left() + hole.left()) / 2.0, cy), vec2(w, 20.0)),
            ];
            for (spot, prop) in spots.into_iter().zip(sides) {
                if self.active == prop {
                    // El lado del que se sugieren valores.
                    let line = if spot.width() > 0.0 { draw::mark_color(look) } else { Color32::TRANSPARENT };
                    p.rect_filled(Rect::from_min_max(pos2(spot.left() + 4.0, spot.bottom() - 1.0), pos2(spot.right() - 4.0, spot.bottom() + 1.0)), 0.0, line);
                }
                let min = if prop.starts_with("margin") { -999.0 } else { 0.0 };
                self.figure_at(ui, look, spot, prop, (min, 2000.0), 1.0, false);
            }
        }
    }

    // --- Color -------------------------------------------------------------------------------------------------------------

    fn color_tab(&mut self, ui: &mut egui::Ui, look: &Look) {
        let all = ui.max_rect();
        let square = 116.0_f32.min(all.width() * 0.3);
        let right = Rect::from_min_max(pos2(all.right() - square - 44.0, all.top() + 2.0), all.max - vec2(2.0, 0.0));
        let left = Rect::from_min_max(all.min, pos2(right.left() - S2 * 1.5, all.bottom()));
        within(ui, left, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(S1);
            ui.horizontal(|ui| {
                for (prop, name) in [("color", "Texto"), ("background-color", "Fondo"), ("border-color", "Borde")] {
                    if self.ink_button(ui, look, prop, name).clicked() {
                        self.ink = prop;
                        self.tint();
                    }
                }
            });
            self.verdict(ui, look);
            let steps = self.scale.colors.clone();
            let now = self.touch.color(self.ink);
            egui::ScrollArea::vertical().id_salt("lienzo-colores").auto_shrink([false, false]).show(ui, |ui| {
                // Aire para el borde de cada cuadro.
                egui::Frame::NONE.inner_margin(2.0).show(ui, |ui| ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(6.0);
                    for s in &steps {
                        let (r, resp) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                        swatch(ui.painter(), look, if resp.hovered() { r.expand(1.0) } else { r }, s.value, s.value == now);
                        let tip = match &s.var {
                            Some(v) => format!("{}\n{v}", hex(s.value)),
                            None => format!("{}\nYa se usa en esta página", hex(s.value)),
                        };
                        if resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.paint(s.value, s.var.as_deref(), false);
                            self.tint();
                        }
                    }
                }));
            });
        });
        self.picker(ui, look, right, square);
    }

    fn ink_button(&self, ui: &mut egui::Ui, look: &Look, prop: &'static str, name: &str) -> egui::Response {
        let on = self.ink == prop;
        let g = ui.painter().layout_no_wrap(name.into(), FontId::monospace(SMALL), rgb(if on { look.fg } else { look.weak }));
        let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 32.0, 24.0), Sense::click());
        if on || resp.hovered() {
            crate::viewer_kit::field(ui.painter(), look, r, on);
        }
        swatch(ui.painter(), look, Rect::from_center_size(pos2(r.left() + 13.0, r.center().y), Vec2::splat(12.0)), self.touch.color(prop), false);
        let at = pos2(r.left() + 25.0, r.center().y - g.size().y / 2.0);
        ui.painter().galley(at, g, rgb(look.fg));
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    /// Lo que conviene saber del color que se cambia: si el texto se lee, o si el fondo no se vería.
    fn verdict(&self, ui: &mut egui::Ui, look: &Look) {
        let f = |p: &str| self.touch.color(p);
        let solid = |c: Rgba| [c[0], c[1], c[2]];
        if self.ink == "background-color" && self.touch.target().is_some_and(|t| t.facts.image) {
            return note(ui, look, "Lleva una imagen o un degradado encima del fondo.");
        }
        if self.ink == "border-color" && self.px("border-width") == 0.0 {
            return note(ui, look, "No tiene borde: ponle grosor en «Borde».");
        }
        let Some(back) = self.behind().filter(|_| self.touch.target().is_some_and(|t| t.facts.text.is_some())) else { return note(ui, look, "Colores que ya usa la página:") };
        let ratio = crate::themes::contrast(solid(f("color")), back);
        let large = self.px("font-size") >= 24.0 || (self.px("font-size") >= 18.6 && self.px("font-weight") >= 700.0);
        let good = ratio >= if large { 3.0 } else { 4.5 };
        let text = format!("Contraste {}:1, {}", spoken(((ratio * 10.0).floor() / 10.0) as f32), if good { "se lee bien" } else { "cuesta leerlo" });
        let color = match (good, look.skin.is_pixel()) {
            (true, _) => rgb(look.weak),
            (false, true) => pix::AMBER,
            (false, false) => rgb(look.error),
        };
        ui.add(Label::new(RichText::new(text).size(SMALL).color(color)).truncate());
    }

    fn paint(&mut self, c: Rgba, var: Option<&str>, held: bool) {
        let css = var.map_or_else(|| hex(c), |v| format!("var({v})"));
        self.set(&[(self.ink, css)], held);
    }

    /// El selector: saturación y brillo en el cuadro, matiz y opacidad en las barras, y el código para escribirlo.
    fn picker(&mut self, ui: &mut egui::Ui, look: &Look, r: Rect, square: f32) {
        let c = self.touch.color(self.ink);
        let [_, s, v] = to_hsv(c);
        let alpha = c[3];
        let tall = BODY - 32.0;
        let field = Rect::from_min_size(r.min + vec2(2.0, 0.0), vec2(square, tall));
        let bar = |i: f32| Rect::from_min_size(pos2(field.right() + 8.0 + i * 18.0, field.top()), vec2(12.0, tall));
        let (hues, clear) = (bar(0.0), bar(1.0));
        let id = |n: &str| egui::Id::unique(("lienzo-color", n));
        let p = ui.painter().clone();
        let cells = if look.skin.is_pixel() { 12 } else { 24 };
        // Por celdas: en «Píxel» se ven; en las demás se funden.
        let grid = |rect: Rect, nx: usize, ny: usize, color: &dyn Fn(f32, f32) -> Color32| {
            let mut m = egui::Mesh::default();
            for y in 0..=ny {
                for x in 0..=nx {
                    let (u, w) = (x as f32 / nx as f32, y as f32 / ny as f32);
                    m.colored_vertex(rect.lerp_inside(vec2(u, w)), color(u, w));
                }
            }
            for y in 0..ny {
                for x in 0..nx {
                    let i = (y * (nx + 1) + x) as u32;
                    let n = nx as u32 + 1;
                    m.add_triangle(i, i + 1, i + n);
                    m.add_triangle(i + 1, i + n + 1, i + n);
                }
            }
            p.add(egui::Shape::mesh(m));
        };
        let solid = |[r, g, b, _]: Rgba| Color32::from_rgb(r, g, b);
        let hue = self.hue;
        if look.skin.is_pixel() {
            let mut m = Canvas::default();
            let size = vec2(field.width() / cells as f32, field.height() / 10.0);
            for y in 0..10 {
                for x in 0..cells {
                    let at = field.min + vec2(x as f32 * size.x, y as f32 * size.y);
                    m.rect(at.x, at.y, size.x + 0.5, size.y + 0.5, solid(from_hsv([hue, x as f32 / (cells - 1) as f32, 1.0 - y as f32 / 9.0], 255)));
                }
            }
            for y in 0..16 {
                let h = tall / 16.0;
                m.rect(hues.left(), hues.top() + y as f32 * h, hues.width(), h + 0.5, solid(from_hsv([y as f32 / 16.0, 0.9, 1.0], 255)));
            }
            for r in [field, hues, clear] {
                art::ring(&mut m, r.expand(2.0), &[1.0, 0.0], [Some(pix::OUTLINE); 4]);
            }
            m.paint(&p);
        } else {
            grid(field, cells, cells, &|u, w| solid(from_hsv([hue, u, 1.0 - w], 255)));
            grid(hues, 1, 24, &|_, w| solid(from_hsv([w.min(0.9999), 0.9, 1.0], 255)));
            for r in [field, hues, clear] {
                p.rect_stroke(r, 0.0, Stroke::new(LINE, Color32::from_black_alpha(160)), StrokeKind::Outside);
            }
        }
        let checks = (tall / 6.0) as usize;
        for y in 0..checks {
            for x in 0..2 {
                let dark = (x + y) % 2 == 0;
                p.rect_filled(Rect::from_min_size(clear.min + vec2(x as f32 * 6.0, y as f32 * 6.0), Vec2::splat(6.0)).intersect(clear), 0.0, Color32::from_gray(if dark { 0x9a } else { 0xdd }));
            }
        }
        grid(clear, 1, 1, &|_, w| Color32::from_rgba_unmultiplied(c[0], c[1], c[2], ((1.0 - w) * 255.0) as u8));
        let at = |r: Rect, resp: &egui::Response| resp.interact_pointer_pos().map(|p| ((p - r.min) / r.size()).clamp(Vec2::ZERO, Vec2::splat(1.0)));
        let sense = Sense::click_and_drag();
        let r1 = ui.interact(field, id("cuadro"), sense).on_hover_cursor(egui::CursorIcon::Crosshair);
        let r2 = ui.interact(hues.expand(3.0), id("matiz"), sense).on_hover_text("Matiz");
        let r3 = ui.interact(clear.expand(3.0), id("opacidad"), sense).on_hover_text("Opacidad");
        // Un color transparente que se empieza a elegir se hace opaco: si no, no se vería nada.
        let full = if alpha == 0 { 255 } else { alpha };
        if let Some(t) = at(field, &r1) {
            self.paint(from_hsv([self.hue, t.x, 1.0 - t.y], full), None, r1.dragged() || r1.drag_stopped());
            self.hex = None;
        }
        if let Some(t) = at(hues, &r2) {
            self.hue = t.y.min(0.9999);
            let (s, v) = if s < 0.02 || v < 0.02 { (0.8, 0.8) } else { (s, v) };
            self.paint(from_hsv([self.hue, s, v], full), None, r2.dragged() || r2.drag_stopped());
            self.hex = None;
        }
        if let Some(t) = at(clear, &r3) {
            self.paint([c[0], c[1], c[2], ((1.0 - t.y) * 255.0).round() as u8], None, r3.dragged() || r3.drag_stopped());
            self.hex = None;
        }
        // Las marcas de dónde está el color.
        let spot = field.lerp_inside(vec2(s, 1.0 - v));
        let ring = |r: Rect| {
            p.rect_stroke(r, 0.0, Stroke::new(4.0, Color32::from_black_alpha(190)), StrokeKind::Middle);
            p.rect_stroke(r, 0.0, Stroke::new(2.0, Color32::WHITE), StrokeKind::Middle);
        };
        ring(art::snap(Rect::from_center_size(spot, Vec2::splat(9.0))));
        for (b, t) in [(hues, self.hue), (clear, 1.0 - f32::from(alpha) / 255.0)] {
            ring(art::snap(Rect::from_center_size(pos2(b.center().x, b.top() + b.height() * t), vec2(14.0, 5.0))));
        }
        let line = Rect::from_min_max(pos2(r.left(), r.bottom() - 25.0), pos2(clear.right() + 2.0, r.bottom() - 1.0));
        let mut typed = self.hex.clone().unwrap_or_else(|| hex(c));
        let edit = egui::TextEdit::singleline(&mut typed).font(FontId::monospace(TEXT)).margin(egui::Margin::symmetric(6, 3)).text_color(rgb(look.fg)).id(id("codigo"));
        let resp = ui.put(line, edit);
        if resp.changed() {
            if let Some(c) = parse_hex(&typed) {
                self.paint(c, None, false);
                self.hue = to_hsv(c)[0];
            }
            self.hex = Some(typed);
        }
        if resp.lost_focus() {
            self.hex = None;
        }
    }

    // --- Borde -------------------------------------------------------------------------------------------------------------

    fn border_tab(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &Chrome) {
        let all = ui.max_rect();
        let left = Rect::from_min_size(all.min, vec2((all.width() * 0.42).min(200.0), BODY));
        within(ui, left, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let was = self.px("border-width");
            self.row(ui, look, "Grosor", "border-width", (0.0, 60.0), 1.0);
            // Sin estilo, un borde con grosor no se ve.
            if self.px("border-width") > 0.0 && was == 0.0 && self.now_value("border-style") == "none" {
                let width = css_px(self.px("border-width"), None);
                self.set(&[("border-width", width), ("border-style", "solid".into())], true);
            }
            self.row(ui, look, "Esquinas", "border-radius", (0.0, 400.0), 1.0);
            ui.add_space(S1);
            if self.ink_button(ui, look, "border-color", "Color del borde").clicked() {
                (self.tab, self.ink) = (Tab::Color, "border-color");
                self.tint();
            }
            let mixed = self.now.values.get("border-radius").is_some_and(|v| v.contains(' '));
            if mixed {
                note(ui, look, "Cada esquina es distinta: aquí se igualan.");
            }
        });
        let right = Rect::from_min_max(pos2(left.right() + S2 * 2.0, all.top()), all.max);
        within(ui, right, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(S1);
            let style = self.now_value("border-style").split(' ').next().unwrap_or_default().to_string();
            ui.horizontal(|ui| {
                for (css, name) in [("none", "Sin borde"), ("solid", "Continuo"), ("dashed", "A trazos"), ("dotted", "De puntos")] {
                    if line_button(ui, look, chrome, css, style == css).on_hover_text(name).clicked() {
                        let mut edits = vec![("border-style", css.to_string())];
                        if css != "none" && self.px("border-width") == 0.0 {
                            edits.push(("border-width", "2px".into()));
                        }
                        self.set(&edits, false);
                    }
                }
            });
            self.active = "border-radius";
            self.suggestions(ui, look);
        });
    }

    // --- Letra -------------------------------------------------------------------------------------------------------------

    fn letter_tab(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &Chrome) {
        let all = ui.max_rect();
        let left = Rect::from_min_size(all.min, vec2((all.width() * 0.42).min(200.0), BODY));
        within(ui, left, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            self.row(ui, look, "Tamaño", "font-size", (4.0, 300.0), 1.0);
            if self.now_value("line-height") == "normal" {
                let name = "Alto de línea";
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, name, FontId::monospace(SMALL), rgb(look.weak));
                ui.painter().text(r.right_center() - vec2(6.0, 0.0), egui::Align2::RIGHT_CENTER, "auto", FontId::monospace(TEXT), rgb(look.fg));
                if resp.on_hover_text("Lo decide la letra. Pulsa para ponerlo tú").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.set(&[("line-height", css_px((self.px("font-size") * 1.3).round(), None))], false);
                }
            } else {
                self.row(ui, look, "Alto de línea", "line-height", (4.0, 400.0), 1.0);
            }
            self.row(ui, look, "Separación", "letter-spacing", (-5.0, 40.0), 0.1);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = S1;
                let now = self.now_value("text-align").to_string();
                for (css, icon, name) in [("left", ALIGN[0], "A la izquierda"), ("center", ALIGN[1], "Centrado"), ("right", ALIGN[2], "A la derecha")] {
                    let on = now == css || (css == "left" && now == "start") || (css == "right" && now == "end");
                    if draw::tool(ui, look, chrome, icon, "", on, true).on_hover_text(name).clicked() {
                        self.set(&[("text-align", css.into())], false);
                    }
                }
            });
        });
        let right = Rect::from_min_max(pos2(left.right() + S2 * 2.0, all.top()), all.max);
        within(ui, right, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(S1);
            let now = self.px("font-weight") as u32;
            let mut weights = self.scale.weights.clone();
            weights.extend([400, 700, now]);
            weights.sort_unstable();
            weights.dedup();
            ui.horizontal_wrapped(|ui| {
                for w in weights {
                    if chip(ui, look, weight_name(w), None, w == now).on_hover_text(format!("Grosor {w}")).clicked() {
                        self.set(&[("font-weight", w.to_string())], false);
                    }
                }
            });
            if self.scale.families.len() > 1 {
                let now = self.now_value("font-family").to_string();
                let families = self.scale.families.clone();
                egui::ComboBox::from_id_salt("lienzo-letra").width(ui.available_width() - S1).selected_text(pretty("font-family", &now)).show_ui(ui, |ui| {
                    for f in &families {
                        if ui.selectable_label(*f == now, pretty("font-family", f)).clicked() {
                            self.set(&[("font-family", f.clone())], false);
                        }
                    }
                });
            }
            self.active = "font-size";
            self.suggestions(ui, look);
        });
    }

    // --- Texto -------------------------------------------------------------------------------------------------------------

    fn text_tab(&mut self, ui: &mut egui::Ui, look: &Look, s: &Stage) {
        ui.spacing_mut().item_spacing = Vec2::splat(S1);
        let Some(alone) = self.touch.target().filter(|t| t.facts.text.is_some()).map(|t| t.facts.alone) else {
            return note(ui, look, "Este elemento no tiene texto propio. Señala el texto que quieras cambiar.");
        };
        let mut text = self.touch.value("text").to_string();
        let edit = egui::TextEdit::multiline(&mut text).desired_rows(3).desired_width(f32::INFINITY).margin(egui::Margin::symmetric(8, 6)).text_color(rgb(look.fg)).id(egui::Id::unique("lienzo-texto"));
        egui::ScrollArea::vertical().id_salt("lienzo-texto-caja").max_height(74.0).show(ui, |ui| {
            ui.add(edit).changed()
        }).inner.then(|| self.set(&[("text", text.replace(['\n', '\r'], " "))], false));
        ui.horizontal_wrapped(|ui| {
            if alone {
                if button(ui, look, "Escribir encima", true).on_hover_text("Escribe en la propia página (o doble clic en el texto)").clicked() {
                    self.write(&s.page);
                }
                note(ui, look, "o haz doble clic en el texto de la página");
            } else {
                note(ui, look, "Tiene más cosas dentro: su texto se cambia aquí.");
            }
        });
    }

    // --- Lista de cambios ----------------------------------------------------------------------------------------------------

    fn changes(&mut self, ui: &mut egui::Ui, look: &Look) {
        let mut remove = None;
        let mut go = None;
        if self.touch.changes.is_empty() {
            return note(ui, look, "Todavía no has cambiado nada.");
        }
        egui::ScrollArea::vertical().id_salt("lienzo-retoques").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(S1, 2.0);
            let mut last = None;
            for (i, c) in self.touch.changes.iter().enumerate() {
                if last != Some(c.target) {
                    last = Some(c.target);
                    let name = self.touch.targets[c.target].name.as_str();
                    ui.add(Label::new(RichText::new(name).monospace().size(SMALL).strong().color(draw::mark_color(look))).truncate());
                }
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let quit = if c.differs.is_some() { "Dejar el del código" } else { "Quitar" };
                        if row_button(ui, look, quit, true, None).on_hover_text(if c.differs.is_some() { "Quita el retoque y deja la página como la ha dejado Claude" } else { "Vuelve al valor de antes" }).clicked() {
                            remove = Some(i);
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            if c.sent && c.differs.is_none() {
                                let (r, resp) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                                let mut m = Canvas::default();
                                art::hourglass(&mut m, r.center(), draw::mark_color(look), 0.0);
                                m.paint(ui.painter());
                                resp.on_hover_text("Lo tiene Claude. Se quita solo cuando esté en el código");
                            }
                            let mono = |t: String, c: Color32| RichText::new(t).monospace().size(SMALL + 1.0).color(c);
                            let r = ui.add(Label::new(mono(format!("{} ", capital(label(c.prop))), rgb(look.fg))).sense(Sense::click()).truncate());
                            if r.clicked() {
                                go = Some(c.target);
                            }
                            let ink = |ui: &mut egui::Ui, value: &str| {
                                if let Some(c) = parse_rgb(value).or_else(|| parse_hex(value).filter(|_| value.starts_with('#'))) {
                                    let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                    swatch(ui.painter(), look, r.shrink(1.0), c, false);
                                }
                            };
                            ink(ui, &c.before);
                            ui.label(mono(pretty(c.prop, &c.before), rgb(look.weak)));
                            ui.label(mono("→".into(), rgb(look.weak)));
                            ink(ui, if c.real.is_empty() { &c.after } else { &c.real });
                            ui.add(Label::new(mono(c.shown(), if look.skin.is_pixel() { pix::GOOD } else { rgb(look.accent) })).truncate());
                        });
                    });
                });
                let state = match &c.differs {
                    Some(d) if d.is_empty() => Some("El elemento ya no está en la página".to_string()),
                    Some(d) => Some(format!("En el código ha quedado {}", pretty(c.prop, d))),
                    _ => None,
                };
                if let Some(text) = state {
                    ui.label(RichText::new(text).size(SMALL).color(rgb(look.error)));
                }
            }
        });
        if let Some(i) = remove {
            self.touch.remove(Some(i));
            self.changed();
            self.tint();
        }
        if let Some(t) = go {
            self.touch.current = Some(t);
            self.list = false;
            self.changed();
        }
    }

    fn bottom(&mut self, ui: &mut egui::Ui, look: &Look, price: Option<f64>, to: bool) -> Option<Act> {
        if self.missing() && self.said.is_none() {
            note(ui, look, "Este elemento no se ve ahora en la página.");
        }
        if let Some((text, bad)) = &self.said {
            let color = if *bad { rgb(look.error) } else if look.skin.is_pixel() { pix::GOOD } else { rgb(look.accent) };
            ui.add(Label::new(RichText::new(text).size(SMALL).color(color)).wrap());
        }
        let mut act = None;
        let (n, left) = (self.touch.changes.len(), self.touch.unsent());
        ui.horizontal_wrapped(|ui| {
            let text = match (self.list, n) {
                (true, _) => "Controles".to_string(),
                (_, 0) => "Sin cambios".to_string(),
                (_, 1) => "1 cambio".to_string(),
                _ => format!("{n} cambios"),
            };
            if button(ui, look, &text, n > 0 || self.list).on_hover_text(if self.list { "Volver a los controles" } else { "Cada cambio, con lo que había antes" }).clicked() {
                self.list = !self.list;
            }
            if self.list && n > 1 && button(ui, look, "Quitar todos", true).on_hover_text("Deja la página como estaba. Se puede deshacer").clicked() {
                self.touch.remove(None);
                self.changed();
            }
            act = send_button(ui, look, left, price, to);
        });
        act
    }

    pub(super) fn changed(&mut self) {
        self.dirty = true;
        self.hex = None;
    }

    /// Con la mesa cerrada y retoques puestos, la línea que lo recuerda debajo de la página.
    pub fn line(&mut self, ui: &mut egui::Ui, look: &Look, price: Option<f64>, to: bool) -> Option<Act> {
        if self.on || self.touch.changes.is_empty() {
            return None;
        }
        let mut act = None;
        ui.horizontal_wrapped(|ui| {
            let n = self.touch.changes.len();
            ui.label(RichText::new(if n == 1 { "1 retoque puesto".to_string() } else { format!("{n} retoques puestos") }).color(rgb(look.fg)));
            if button(ui, look, "Verlos", true).clicked() {
                (self.on, self.list) = (true, true);
                self.touch.current = self.touch.changes.last().map(|c| c.target);
                self.changed();
            }
            if button(ui, look, "Quitar todos", true).clicked() {
                self.touch.remove(None);
                self.changed();
            }
            act = send_button(ui, look, self.touch.unsent(), price, to);
        });
        act
    }
}

const ALIGN: [Sprite; 3] = [
    &["#######", ".......", "####...", ".......", "######.", ".......", "###...."],
    &["#######", ".......", "..###..", ".......", ".#####.", ".......", "..###.."],
    &["#######", ".......", "...####", ".......", ".######", ".......", "....###"],
];

fn send_button(ui: &mut egui::Ui, look: &Look, left: usize, price: Option<f64>, to: bool) -> Option<Act> {
    let text = price.map_or_else(|| "Pasar al código".to_string(), |p| format!("Pasar al código ({})", crate::savings::approx(p)));
    let fill = if look.skin.is_pixel() { pix::GREEN } else { rgb(look.accent) };
    let fg = if look.skin.is_pixel() { Color32::WHITE } else { art::ink(fill) };
    let tip = match (to, price) {
        (false, _) => "Abre un chat con Claude (Ctrl+Shift+N) para pasárselos",
        (true, Some(_)) => "Claude busca la regla de cada retoque y la cambia. Precio estimado: relee la conversación en unos cuatro pasos y escribe el cambio",
        (true, None) => "Claude busca la regla de cada retoque y la cambia",
    };
    let r = button_with(ui, look, &text, left > 0 && to, Some((fill, fg)));
    r.on_hover_text(tip).on_disabled_hover_text(tip).clicked().then_some(Act::Send)
}

/// Un valor de la web. `var`: su nombre, si lo tiene.
fn chip(ui: &mut egui::Ui, look: &Look, text: &str, var: Option<&str>, on: bool) -> egui::Response {
    let font = FontId::monospace(SMALL);
    let accent = draw::mark_color(look);
    let fg = if on { if look.skin.is_pixel() { pix::INK } else { art::ink(accent) } } else { rgb(look.fg) };
    let g = ui.painter().layout_no_wrap(text.into(), font.clone(), fg);
    let v = var.map(|v| crate::viewer_kit::one_line(ui.painter(), v.trim_start_matches('-'), font, if on { fg } else if look.skin.is_pixel() { pix::GOOD } else { rgb(look.accent) }, 90.0));
    let w = g.size().x + v.as_ref().map_or(0.0, |v| v.size().x + 5.0) + 12.0;
    let (r, resp) = ui.allocate_exact_size(vec2(w.round(), 20.0), Sense::click());
    let over = resp.hovered();
    if look.skin.is_pixel() {
        let fill = if on { accent } else if over { pix::BUTTON } else { pix::BUTTON_DIM };
        let mut c = Canvas::default();
        art::boxed(&mut c, r, fill, art::blend(fill, Color32::WHITE, 0.2), Level::Low);
        c.paint(ui.painter());
    } else {
        ui.painter().rect_filled(r, look.radius, if on { accent } else { Color32::TRANSPARENT });
        ui.painter().rect_stroke(r, look.radius, Stroke::new(LINE, if on || over { accent } else { rgb(look.weak).gamma_multiply(0.5) }), StrokeKind::Inside);
    }
    let at = pos2(r.left() + 6.0, r.center().y - g.size().y / 2.0);
    let next = at.x + g.size().x + 5.0;
    ui.painter().galley(at, g, fg);
    if let Some(v) = v {
        ui.painter().galley(pos2(next, at.y), v, fg);
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if let Some(v) = var { resp.on_hover_text(v) } else { resp }
}

/// Un estilo de borde, dibujado.
fn line_button(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, css: &str, on: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(40.0, 26.0), Sense::click());
    let accent = draw::mark_color(look);
    let fg = if on { accent } else { rgb(look.fg) };
    crate::viewer_kit::field(ui.painter(), look, r, on);
    if resp.hovered() && !look.skin.is_pixel() {
        ui.painter().rect_filled(r, look.radius, rgb(chrome.focus_bg).gamma_multiply(0.3));
    }
    let (p, y) = (ui.painter(), r.center().y);
    let dash = |from: f32, len: f32| {
        p.rect_filled(Rect::from_min_size(pos2((r.left() + from).round(), y.round() - 1.0), vec2(len, 2.0)), 0.0, fg);
    };
    match css {
        "solid" => dash(8.0, 24.0),
        "dashed" => (0..3).for_each(|i| dash(8.0 + i as f32 * 9.0, 6.0)),
        "dotted" => (0..5).for_each(|i| dash(8.0 + i as f32 * 5.5, 2.0)),
        _ => {
            let mut c = Canvas::default();
            art::icon(&mut c, r.center(), art::CROSS, fg);
            c.paint(p);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn weight_name(w: u32) -> &'static str {
    match w {
        0..=250 => "Fina",
        251..=350 => "Ligera",
        351..=450 => "Normal",
        451..=550 => "Media",
        551..=650 => "Seminegra",
        651..=750 => "Negrita",
        751..=850 => "Extranegra",
        _ => "Gruesa",
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

#[cfg(test)]
#[test]
fn nombres_de_los_valores() {
    assert_eq!((weight_name(400), weight_name(700)), ("Normal", "Negrita"));
    assert_eq!((capital("ángulo"), capital("")), ("Ángulo".to_string(), String::new()));
}
