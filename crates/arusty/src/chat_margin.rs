//! Preguntas al margen del chat (`margin::Margin`): la nota, la barra sobre el texto marcado y «reescribir».
//! La lista (`ConversationView`) guarda las notas y la barra, y llama aquí para pintarlas tras cada mensaje.

use super::*;
use crate::conversation::Item;
use crate::margin::{ABOUT, DRAW, Margin as Aside, Note, REWRITE};
use crate::module_view::row_button;
use crate::themes::mix;
use egui::{Pos2, Rect, Shape, pos2};

type Parts<'a> = (&'a Theme, &'a Palette, &'a Look);

/// «Píxel»: fondo y texto de una nota, los de la maqueta.
const PIXEL_NOTE_BG: [u8; 3] = [0x3a, 0x34, 0x13];
const PIXEL_NOTE_FG: [u8; 3] = [0xff, 0xf4, 0xcc];
/// Segundos que «Copiar» dice «Copiado».
const COPIED_SECS: f64 = 1.5;
/// Ancho del panel por debajo del cual la nota lo ocupa entero.
const NARROW: f32 = 400.0;
/// Ancho del campo de «Preguntar…».
const FIELD_W: f32 = 260.0;

impl ChatPane {
    /// Lo que las notas necesitan saber en este frame.
    pub(super) fn margin_before(&mut self, info: &ChatInfo) {
        let m = &mut self.view.margin;
        m.claude = !self.state.acp;
        let model = if self.state.model.is_empty() { info.model } else { self.state.model.as_str() };
        // Con la caché caducada, la primera pregunta escribe el contexto entero otra vez. `info.warm` sale del
        // transcript y llega algo después de acabar el turno.
        let just_ended = self.ended_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(300));
        let warm = info.warm || self.state.busy || just_ended || m.any_answer();
        m.cost = info.context.and_then(|c| {
            cost(model, |p| if warm { crate::savings::read_cost(c, p) } else { crate::savings::rewrite_cost(c, std::time::Duration::from_secs(3600), p) })
        });
    }

    /// Lo que se pidió en las notas durante el frame: pasar una al cuadro de escribir y mandar la siguiente pregunta.
    pub(super) fn margin_after(&mut self, ui: &egui::Ui, pane: PaneId, out: &mut Vec<ChatAction>) {
        if let Some(text) = self.view.margin.to_input.take() {
            self.write_input(ui, pane, join_input(&self.input, &text));
        }
        if !self.state.busy && self.history.is_none() {
            self.view.bar.start_probe(ui.ctx());
        }
        self.margin_send(out);
        if let Some(wait) = self.view.margin.wait(std::time::Instant::now()) {
            ui.ctx().request_repaint_after(wait);
        }
    }

    /// Manda la siguiente pregunta de la cola, si ninguna espera contestación.
    pub(super) fn margin_send(&mut self, out: &mut Vec<ChatAction>) {
        while let Some((n, request)) = self.view.margin.next(std::time::Instant::now()) {
            self.ask(Ask::Margin(n), request, out);
        }
    }

    /// `/btw <pregunta>`: una nota tras el último mensaje.
    pub(super) fn margin_btw(&mut self, question: &str, out: &mut Vec<ChatAction>) {
        self.view.margin.btw(self.view.item_count().saturating_sub(1), question);
        self.margin_send(out);
    }

    /// La contestación de la nota `n` (`Ask::Margin`).
    pub(super) fn margin_answer(&mut self, n: u64, result: Result<serde_json::Value, String>) {
        self.view.margin.answer(n, result, std::time::Instant::now());
    }

    /// Depuración (`ARUSTY_CHAT_MARGEN`): marca `text` en la conversación con el ratón y abre su nota.
    pub fn margin_probe(&mut self, text: String) {
        self.view.bar.probe = Some(text);
    }
}

/// El cuadro de escribir con `text` detrás de lo que ya tenía.
fn join_input(input: &str, text: &str) -> String {
    if input.trim().is_empty() { text.to_string() } else { format!("{}\n\n{text}", input.trim_end()) }
}

/// El ítem es texto de Claude.
fn from_claude(item: &Item) -> bool {
    matches!(item, Item::Reply { .. } | Item::Note { author: None, .. })
}

/// La respuesta con la que acaba la conversación, sin contar los ítems de `hidden`: la que se puede reescribir.
pub fn last_reply(items: &[Item], hidden: &std::collections::HashSet<usize>) -> Option<usize> {
    let shown = (0..items.len()).rev().filter(|i| !hidden.contains(i));
    shown.take_while(|&i| !matches!(items[i], Item::User { .. })).find(|&i| matches!(items[i], Item::Reply { .. }))
}

/// Letra y botones de la skin, como en `card`: con fondo fijo, los colores no salen del tema.
fn dress(ui: &mut egui::Ui, (theme, pal, look): Parts) {
    crate::module_view::style(ui, look, &crate::skins::chrome(look.skin, theme, pal));
    if look.skin == Skin::Retro {
        let w = &mut ui.visuals_mut().widgets;
        for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            v.bg_stroke.color = rgb(look.accent);
            v.fg_stroke.color = rgb(look.accent);
        }
    }
}

/// Ayuda de un botón que pregunta al margen, con lo que cuesta ahora.
fn tip(text: &str, cost: Option<f64>) -> String {
    match cost {
        Some(c) => format!("{text}. No entra en la conversación. Cuesta {}", crate::savings::approx(c)),
        None => format!("{text}. No entra en la conversación"),
    }
}

/// Botón de la barra y de «reescribir»: el de la skin y, en «Píxel», el pequeño de los mensajes (la letra de píxeles pesaría
/// más que la respuesta).
fn bar_button(ui: &mut egui::Ui, theme: &Theme, look: &Look, label: &str) -> egui::Response {
    if look.skin.is_pixel() { crate::viewer::small_button(ui, label, label, SMALL, theme, Some(look.skin), None, false) } else { button(ui, look, label, true) }
}

/// «Más corto», «Para tontos» y «Para Slack» bajo la respuesta `text` (el ítem `i`).
pub fn rewrite_ui(ui: &mut egui::Ui, parts: Parts, margin: &mut Aside, i: usize, text: &str) {
    let pixel = parts.2.skin.is_pixel();
    if pixel {
        // La sombra de la burbuja y aire.
        ui.add_space(crate::skins::PIXEL_SHADOW + S2);
    }
    ui.horizontal_wrapped(|ui| {
        dress(ui, parts);
        ui.spacing_mut().item_spacing = Vec2::splat(S2);
        for (k, (label, _)) in REWRITE.iter().enumerate() {
            if bar_button(ui, parts.0, parts.2, label).on_hover_ui(|ui| drop(ui.label(tip(if k == DRAW { "Explica esta respuesta con un dibujo, en una nota" } else { "Reescribe esta respuesta en una nota" }, margin.cost)))).clicked() {
                margin.rewrite(i, text, k);
            }
        }
    });
    // En «Píxel», lo que va detrás ya trae su hueco.
    if !pixel {
        ui.add_space(S2);
    }
}

/// Las notas de los ítems que cumplen `at`; `list` es lo que se ve de la lista. Devuelve el enlace pulsado en una contestación.
pub fn notes_ui(ui: &mut egui::Ui, parts: Parts, margin: &mut Aside, list: Rect, at: impl Fn(usize) -> bool) -> Option<String> {
    let (mut link, mut close, mut follow) = (None, None, None);
    let offered = margin.offered();
    for n in margin.notes.iter_mut().filter(|n| at(n.after)) {
        if parts.2.skin.is_pixel() {
            ui.add_space(S3);
        }
        let r = ui.push_id(("al-margen", n.id), |ui| note_ui(ui, parts, n, offered)).inner;
        if !parts.2.skin.is_pixel() {
            ui.add_space(S2);
        }
        n.seen |= r.rect.top() < list.bottom() - S3 && r.rect.bottom() > list.top() + S3;
        if margin.reveal == Some(n.id) {
            margin.reveal = None;
            ui.scroll_to_rect_animation(r.rect, None, egui::style::ScrollAnimation::none());
        }
        link = r.link.or(link);
        match r.click {
            Some(Click::Close) => close = Some(n.id),
            Some(Click::Follow) => follow = Some(n.id),
            Some(Click::Pass) => margin.to_input = Some(n.as_message()),
            None => {}
        }
    }
    if let Some(id) = close {
        margin.close(id);
    }
    if let Some(id) = follow {
        margin.follow(id);
    }
    link
}

enum Click {
    Close,
    Follow,
    Pass,
}

struct Painted {
    rect: Rect,
    link: Option<String>,
    click: Option<Click>,
}

/// Una nota: lo que se preguntó, la contestación, lo que cuesta, los botones y el campo para seguir preguntando.
fn note_ui(ui: &mut egui::Ui, (theme, pal, look): Parts, n: &mut Note, offered: bool) -> Painted {
    let pixel = look.skin.is_pixel();
    let amber = if matches!(look.skin, Skin::Retro | Skin::Pixel | Skin::Cosmic) { rgb(crate::skins::chrome(look.skin, theme, pal).wait) } else { pal.wait };
    let (fill, fg) = if pixel { (PIXEL_NOTE_BG, PIXEL_NOTE_FG) } else { (mix(theme.background, [amber.r(), amber.g(), amber.b()], 0.12), theme.foreground) };
    // El Markdown mezcla sus colores con el fondo del tema: aquí, con el de la nota.
    let theme = &Theme { background: fill, foreground: fg, ..theme.clone() };
    let weak = rgb(mix(fill, fg, 0.72));
    let small = |t: &str, c| RichText::new(t.to_string()).size(SMALL).color(c);
    let (mut link, mut click) = (None, None);
    let shape = ui.painter().add(Shape::Noop);
    // Hacia dentro, salvo en un panel estrecho: «Pasar a la conversación» en letra de píxeles no cabría.
    let margin = if ui.available_width() > NARROW { Margin { left: (S3 * 2.0) as i8, right: S2 as i8, ..Default::default() } } else { Margin::ZERO };
    let r = Frame::NONE.outer_margin(margin).inner_margin(Margin::symmetric(S3 as i8, S2 as i8)).show(ui, |ui| {
        dress(ui, (theme, pal, look));
        ui.spacing_mut().item_spacing = vec2(S2, S1);
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            card_title(ui, look, if pixel { "AL MARGEN" } else { "Al margen" }, amber);
            if let Some(t) = n.turns.first() {
                ui.add(Label::new(RichText::new(&t.label).size(TEXT).color(rgb(fg))).truncate().selectable(false)).on_hover_text(&t.label);
            }
        });
        for (k, turn) in n.turns.iter().enumerate() {
            if k > 0 {
                ui.add_space(S1);
                ui.add(Label::new(RichText::new(&turn.label).size(TEXT).color(amber)).wrap());
            }
            match &turn.answer {
                None => {
                    ui.add(Label::new(RichText::new("pensando…").size(TEXT).color(weak)).selectable(false));
                }
                Some(Err(e)) => {
                    ui.add(Label::new(RichText::new(e).size(TEXT).color(rgb(look.error))).wrap());
                }
                Some(Ok(a)) => {
                    for (b, block) in a.blocks.iter().enumerate() {
                        link = crate::viewer::block_ui(ui, k << 16 | b & 0xffff, block, None, TEXT, theme, true, Some(look.skin)).or(link.take());
                    }
                }
            }
        }
        ui.add_space(S1);
        let price = n.cost().map(|c| format!(" · {}", crate::savings::approx(c))).unwrap_or_default();
        ui.add(Label::new(small(&format!("No entra en la conversación{price}"), weak)).selectable(false).wrap());
        let now = ui.input(|i| i.time);
        ui.horizontal_wrapped(|ui| {
            if let Some(text) = n.last_answer() {
                let copied = n.copied_at.is_some_and(|t| now - t < COPIED_SECS);
                if row_button(ui, look, if copied { "Copiado" } else { "Copiar" }, true, None).clicked() {
                    ui.ctx().copy_text(text.to_string());
                    n.copied_at = Some(now);
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(COPIED_SECS));
                }
                if row_button(ui, look, "Pasar a la conversación", true, None).on_hover_text("Lo deja en el cuadro de escribir. No lo envía").clicked() {
                    click = Some(Click::Pass);
                }
            }
            if row_button(ui, look, "Cerrar", true, None).clicked() {
                click = Some(Click::Close);
            }
        });
        // Con una pregunta en marcha, o sin `side_question`, no se puede seguir.
        if offered && !n.waiting() {
            ui.add_space(S1);
            let field = TextEdit::singleline(&mut n.draft).desired_width(ui.available_width()).hint_text(small("Sigue preguntando · Enter", weak)).text_color(rgb(fg)).background_color(rgb(mix(fill, theme.ansi[0], 0.25)));
            let field = ui.add(field);
            if enter(ui, &field) {
                click = Some(Click::Follow);
            }
        }
    });
    let rect = r.response.rect - margin;
    let boxed = if pixel {
        crate::skins::pixel_box(rect, rgb(fill), amber, false)
    } else {
        let radius = if look.skin == Skin::Terminal { RADIUS } else { 0.0 };
        Shape::Vec(vec![Shape::rect_filled(rect, radius, rgb(fill)), Shape::rect_stroke(rect, radius, Stroke::new(LINE, amber), egui::StrokeKind::Inside)])
    };
    ui.painter().set(shape, boxed);
    Painted { rect, link, click }
}

/// Enter en un campo de una línea: egui le quita el foco en ese frame.
fn enter(ui: &egui::Ui, r: &egui::Response) -> bool {
    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}

/// Plugin de egui que guarda el texto marcado con el ratón en una etiqueta. egui lo da ya montado (varios párrafos,
/// varias filas) en `OutputCommand::TextSelectionSettled` al soltar el botón, pero solo en la salida del frame.
#[derive(Default)]
struct Selected {
    text: Option<String>,
    /// Depuración: texto que hay que marcar y los eventos de ratón que faltan por meter.
    probe: Option<String>,
    events: std::collections::VecDeque<egui::Event>,
}

impl egui::Plugin for Selected {
    fn debug_name(&self) -> &'static str {
        "texto-marcado"
    }

    fn input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        input.events.extend(self.events.pop_front());
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        let settled = output.platform_output.commands.iter().rev().find_map(|c| match c {
            egui::OutputCommand::TextSelectionSettled(t) => Some(t.clone()),
            _ => None,
        });
        // La última vez que sale: la conversación se pinta detrás de la barra lateral, que puede llevar el mismo texto en un título.
        if let Some((from, to)) = self.probe.as_deref().and_then(|t| output.shapes.iter().rev().find_map(|s| find_text(&s.shape, t))) {
            self.probe = None;
            let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            self.events = [egui::Event::PointerMoved(from), press(from, true), egui::Event::PointerMoved(to), press(to, false)].into();
        }
        if settled.is_some() || !self.events.is_empty() {
            self.text = settled.or(self.text.take());
            // Otro frame, para que la lista lo vea.
            output.viewport_output.values_mut().for_each(|v| v.repaint_delay = std::time::Duration::ZERO);
        }
    }
}

/// Dónde empieza y dónde acaba `text` en pantalla, si `shape` lo pinta.
fn find_text(shape: &Shape, text: &str) -> Option<(Pos2, Pos2)> {
    match shape {
        Shape::Vec(v) => v.iter().find_map(|s| find_text(s, text)),
        Shape::Text(t) => {
            let at = t.galley.text().find(text)?;
            let from = t.galley.text()[..at].chars().count();
            let pos = |c: usize| t.pos + t.galley.pos_from_cursor(egui::text::CCursor::new(c)).center().to_vec2();
            Some((pos(from), pos(from + text.chars().count())))
        }
        _ => None,
    }
}

/// La barra abierta.
struct Open {
    /// Mensaje tras el que irá la nota.
    after: usize,
    text: String,
    /// Bajo el texto marcado; el alto, desde el principio de la lista.
    at: Pos2,
    /// «Preguntar…»: lo escrito y si ya se le dio el foco.
    field: Option<(String, bool)>,
    rect: Rect,
}

/// La barra que sale al marcar texto de un mensaje de Claude, y lo que hace falta para saber dónde se marcó.
#[derive(Default)]
pub struct Bar {
    /// Fila y punto donde se pulsó y punto donde se soltó, con el alto desde el principio de la lista. Solo de una
    /// pulsación dentro de la lista: el texto marcado en otra parte de la ventana no es de este chat.
    press: Option<(usize, Pos2)>,
    release: Pos2,
    open: Option<Open>,
    /// Alto en pantalla del principio de la lista.
    top: f32,
    /// Depuración (`ARUSTY_CHAT_MARGEN`): texto que hay que marcar, y si la barra que salga abre también la nota.
    probe: Option<String>,
    probing: bool,
    /// La última pulsación quitó un texto marcado o cerró la barra: su clic no cita nada.
    pub dismissed: bool,
    /// Hay un texto marcado en la lista.
    marked: bool,
}

impl Bar {
    fn start_probe(&mut self, ctx: &egui::Context) {
        if let Some(text) = self.probe.take() {
            ctx.add_plugin(Selected::default());
            ctx.with_plugin(|s: &mut Selected| s.probe = Some(text));
            self.probing = true;
        }
    }

    /// Cierra la barra (`Esc`). `false` si no había ninguna.
    pub fn close(&mut self) -> bool {
        self.open.take().is_some()
    }

    /// Sigue al ratón dentro de la lista y abre la barra cuando hay texto marcado. Se llama dentro del `ScrollArea`.
    pub fn track(&mut self, ui: &egui::Ui, offsets: &[f32], items: &[Item]) {
        self.top = ui.max_rect().top();
        let (pressed, released, pos, wheel) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.latest_pos(), i.smooth_scroll_delta().y != 0.0));
        let at = |p: Pos2| pos2(p.x, p.y - self.top);
        let inside = ui.rect_contains_pointer(ui.clip_rect());
        if wheel && inside && self.open.as_ref().is_some_and(|o| o.field.is_none()) {
            self.open = None;
        }
        if ui.ctx().with_plugin(|_: &mut Selected| ()).is_none() {
            ui.ctx().add_plugin(Selected::default());
        }
        if let Some(p) = pos.filter(|p| pressed && !self.open.as_ref().is_some_and(|o| o.rect.contains(*p))) {
            // Un clic suelto en un texto también deja una selección, vacía: esa no se quita, y el clic siguiente cita.
            self.dismissed = self.open.is_some() || std::mem::take(&mut self.marked) && ui.ctx().with_plugin(|s: &mut egui::text_selection::LabelSelectionState| s.has_selection()).unwrap_or(false);
            self.open = None;
            ui.ctx().with_plugin(|s: &mut Selected| s.text = None);
            // egui 0.38 solo avisa de un texto marcado si antes no había otro: se quita el viejo, que la pulsación
            // iba a cambiar igual. Con Mayús se alarga el que hay, y no sale la barra.
            if inside && !ui.input(|i| i.modifiers.shift) {
                ui.ctx().with_plugin(|s: &mut egui::text_selection::LabelSelectionState| s.clear_selection());
            }
            self.press = inside.then(|| Some((crate::sidebar::row_at(offsets, at(p).y)?, at(p)))).flatten();
        }
        if let Some(p) = pos.filter(|_| released) {
            self.release = at(p);
            // Un clic no marca nada, pero egui 0.38 lo cuenta como el texto entero: la barra taparía lo que se acaba de citar.
            let again = ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary) || i.pointer.button_triple_clicked(egui::PointerButton::Primary));
            if !again && self.press.is_some_and(|(_, from)| from.distance(self.release) < 3.0) {
                self.press = None;
            }
        }
        let Some((row, from)) = self.press else { return };
        let Some(text) = ui.ctx().with_plugin(|s: &mut Selected| s.text.take()).flatten() else { return };
        self.marked = true;
        // El texto marcado en un campo de escribir también llega aquí: no es una etiqueta.
        let label = ui.ctx().with_plugin(|s: &mut egui::text_selection::LabelSelectionState| s.has_selection()).unwrap_or(false);
        if !label || text.trim().is_empty() || !items.get(row).is_some_and(from_claude) {
            return;
        }
        // Con varios mensajes de Claude marcados, la nota va tras el último.
        let end = crate::sidebar::row_at(offsets, self.release.y).filter(|&e| e > row && from_claude(&items[e]));
        let at = pos2(from.x.min(self.release.x), from.y.max(self.release.y));
        self.open = Some(Open { after: end.unwrap_or(row), text, at, field: None, rect: Rect::NOTHING });
    }

    /// Pinta la barra bajo el texto marcado, dentro de `list`. No toma el foco: `Ctrl+C` sigue copiando.
    pub fn ui(&mut self, ui: &egui::Ui, parts: Parts, list: Rect, margin: &mut Aside) {
        let Some(o) = &mut self.open else { return };
        if std::mem::take(&mut self.probing) {
            margin.about(o.after, &o.text, 0);
        }
        let y = self.top + o.at.y;
        let away = o.field.is_none() && !list.y_range().contains(y);
        if away || !margin.offered() || ui.input(|i| i.key_pressed(Key::Escape)) {
            self.open = None;
            return;
        }
        let (theme, pal, look) = parts;
        let mut done = false;
        let area = egui::Area::new(ui.scope_id().with("barra-al-margen")).order(egui::Order::Foreground).fixed_pos(pos2(o.at.x, y + TEXT)).constrain_to(list);
        let r = area.show(ui.ctx(), |ui| {
            let shape = ui.painter().add(Shape::Noop);
            let r = Frame::NONE.inner_margin(S2 as i8).show(ui, |ui| {
                dress(ui, parts);
                ui.spacing_mut().item_spacing = Vec2::splat(S2);
                ui.set_max_width(list.width() - S3 * 2.0);
                ui.horizontal_wrapped(|ui| {
                    let Some((question, focused)) = &mut o.field else {
                        for (k, (label, _)) in ABOUT.iter().enumerate() {
                            if bar_button(ui, theme, look, label).on_hover_ui(|ui| drop(ui.label(tip("Pregunta por lo marcado", margin.cost)))).clicked() {
                                margin.about(o.after, &o.text, k);
                                done = true;
                            }
                        }
                        if bar_button(ui, theme, look, "Preguntar…").clicked() {
                            o.field = Some(Default::default());
                        }
                        return;
                    };
                    let field = ui.add(TextEdit::singleline(question).desired_width(FIELD_W.min(list.width() / 2.0)).hint_text("Pregunta sobre lo marcado").text_color(rgb(theme.foreground)));
                    if !std::mem::replace(focused, true) {
                        field.request_focus();
                    }
                    if (enter(ui, &field) || bar_button(ui, theme, look, "Preguntar").clicked()) && !question.trim().is_empty() {
                        margin.about_free(o.after, &o.text, question);
                        done = true;
                    }
                });
            });
            let rect = r.response.rect;
            let boxed = if look.skin.is_pixel() {
                crate::skins::pixel_box(rect, crate::conversation_view::pix::CLAUDE_BG, crate::conversation_view::pix::USER_BORDER, true)
            } else {
                let line = if look.skin == Skin::Retro { rgb(look.accent) } else { pal.wait };
                Shape::Vec(vec![Shape::rect_filled(rect, 0.0, rgb(theme.background)), Shape::rect_stroke(rect, 0.0, Stroke::new(LINE, line), egui::StrokeKind::Inside)])
            };
            ui.painter().set(shape, boxed);
        });
        o.rect = r.response.rect;
        if done {
            self.open = None;
            ui.ctx().request_repaint();
        }
    }
}

/// «Ver la nota»: sale sobre la lista si hay una nota que no se ha visto. La lista no se mueve sola al llegar una
/// contestación.
pub fn unseen_ui(ui: &egui::Ui, parts: Parts, list: Rect, lift: f32, margin: &mut Aside) {
    let Some(id) = margin.notes.iter().find(|n| !n.seen).map(|n| n.id) else { return };
    let area = egui::Area::new(ui.scope_id().with("ver-nota")).order(egui::Order::Foreground).fixed_pos(list.right_bottom() - vec2(S3, S3 + lift)).pivot(egui::Align2::RIGHT_BOTTOM);
    let clicked = area.show(ui.ctx(), |ui| {
        dress(ui, parts);
        button(ui, parts.2, "Ver la nota", true).clicked()
    });
    if clicked.inner {
        margin.reveal = Some(id);
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Reader, Update};
    use egui::{Event as E, OutputCommand};

    const TEXT_A: &str = "La llama check_live cada 2 segundos y solo mira el TTL de la sesión.";
    const TEXT_B: &str = "Voy a guardar el id de la última petición avisada.";

    /// Un chat de Claude sin proceso con `items` como historial, y su egui.
    struct Bench {
        pane: ChatPane,
        ctx: egui::Context,
        /// Textos pintados en el último frame.
        texts: Vec<(Arc<egui::Galley>, Pos2)>,
        copied: Option<String>,
        /// Segundos de egui: cada frame suma 0,2, para que dos arrastres seguidos no cuenten como un doble clic.
        time: f64,
        skin: Skin,
    }

    impl Bench {
        fn new(items: Vec<Item>) -> Bench {
            Bench::with_skin(items, Skin::Clasico)
        }

        fn with_skin(items: Vec<Item>, skin: Skin) -> Bench {
            let launch = Launch { program: "no-existe-claude".into(), account: None, cwd: "/tmp".into(), env: vec![], scope: false, agent: stats::Agent::Claude, fork: None, mode: "auto" };
            let mut pane = ChatPane::new("no-existe-margen".into(), String::new(), launch, || {});
            let (tx, rx) = mpsc::channel();
            pane.history = Some(rx);
            tx.send((Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() }, Reader::new(stats::Agent::Claude))).unwrap();
            pane.poll();
            // Sin `Reader`, el chat vuelve a leer el historial en vez de lanzar el programa: las preguntas se quedan en `ask_box`.
            pane.reader = None;
            let (tx, rx) = mpsc::channel();
            std::mem::forget(tx);
            pane.history = Some(rx);
            let mut b = Bench { pane, ctx: egui::Context::default(), texts: vec![], copied: None, time: 0.0, skin };
            for _ in 0..4 {
                b.frame(vec![]);
            }
            b
        }

        fn frame(&mut self, events: Vec<E>) {
            let theme = Theme::default();
            let look = crate::skins::look(self.skin, &theme, &crate::themes::palette(&theme));
            self.time += 0.2;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 600.0))), time: Some(self.time), events, ..Default::default() };
            let info = ChatInfo { context: Some(296_000), warm: true, model: "claude-opus-5-6", ..Default::default() };
            let mut out = self.ctx.run_ui(input, |ui| {
                self.pane.ui(ui, 0, &theme, &look, true, &info);
            });
            out.textures_delta.clear();
            // Solo lo que se ve: egui también da el texto recortado.
            fn walk(shape: &Shape, clip: Rect, out: &mut Vec<(Arc<egui::Galley>, Pos2)>) {
                match shape {
                    Shape::Text(t) if clip.intersects(shape.visual_bounding_rect()) => out.push((t.galley.clone(), t.pos)),
                    Shape::Vec(v) => v.iter().for_each(|s| walk(s, clip, out)),
                    _ => {}
                }
            }
            self.texts.clear();
            out.shapes.iter().for_each(|c| walk(&c.shape, c.clip_rect, &mut self.texts));
            self.copied = out.platform_output.commands.into_iter().find_map(|c| if let OutputCommand::CopyText(t) = c { Some(t) } else { None });
        }

        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(g, _)| g.text().contains(text))
        }

        /// Principio y final de `word` en pantalla.
        fn at(&self, word: &str) -> (Pos2, Pos2) {
            let found = self.texts.iter().find_map(|(g, pos)| find_text(&Shape::Text(egui::epaint::TextShape::new(*pos, g.clone(), egui::Color32::WHITE)), word));
            found.unwrap_or_else(|| panic!("no se pinta «{word}»"))
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![E::PointerMoved(from), press(from, true)]);
            self.frame(vec![E::PointerMoved(to)]);
            self.frame(vec![press(to, false)]);
            self.frame(vec![]);
            self.frame(vec![]);
        }

        fn click(&mut self, label: &str) {
            let (a, b) = self.at(label);
            let p = a + (b - a) / 2.0;
            self.frame(vec![E::PointerMoved(p)]);
            self.frame(vec![press(p, true)]);
            self.frame(vec![press(p, false)]);
            self.frame(vec![]);
        }

        fn marked(&self) -> Option<&str> {
            self.pane.view.bar.open.as_ref().map(|o| o.text.as_str())
        }
    }

    fn press(pos: Pos2, pressed: bool) -> E {
        E::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
    }

    fn user(t: &str) -> Item {
        Item::User { text: t.into(), at_ms: 0 }
    }

    fn reply(t: &str) -> Item {
        Item::Reply { text: t.into(), at_ms: 0 }
    }

    /// Un clic en una celda la cita y no marca nada, y el siguiente también. Antes salía la barra encima de la tabla, y el clic
    /// siguiente solo la quitaba.
    #[test]
    fn citar_una_celda_no_marca_texto() {
        for skin in crate::figure::tests::SKINS.into_iter().flatten() {
            let mut b = Bench::with_skin(vec![user("tabla"), reply("Antes\n\n| Servicio | Peticiones | Latencia |\n|---|---|---|\n| pasarela | 1.204 | 12 ms |\n| avisos | 84 | 80 ms |\n\nDespués")], skin);
            for dy in [-9.0, -5.0, 0.0, 5.0, 9.0] {
                b.pane.input.clear();
                b.frame(vec![]);
                let (from, to) = b.at("1.204");
                let p = from + (to - from) / 2.0 + vec2(4.0, dy);
                b.frame(vec![E::PointerMoved(p)]);
                b.frame(vec![press(p, true)]);
                b.frame(vec![press(p, false)]);
                (0..3).for_each(|_| b.frame(vec![]));
                assert_eq!(b.marked(), None, "{skin:?} {dy}: {:?}", b.pane.input);
                assert!(b.pane.input.starts_with("sobre \""), "{skin:?} {dy}: {:?}", b.pane.input);
            }
            // Arrastrar por la tabla sí marca, y no cita.
            b.pane.input.clear();
            b.frame(vec![]);
            let (from, to) = (b.at("1.204").0, b.at("12 ms").1);
            b.drag(from + vec2(1.0, 0.0), to - vec2(1.0, 0.0));
            assert!(b.marked().is_some_and(|t| t.contains("1.204") && t.contains("12 ms")) && b.pane.input.is_empty(), "{skin:?}: {:?} {:?}", b.marked(), b.pane.input);
        }
    }

    fn chat() -> Bench {
        Bench::new(vec![user("Arréglalo, por favor"), reply(&format!("{TEXT_A}\n\n{TEXT_B}"))])
    }

    #[test]
    fn marcar_texto_de_claude_abre_la_barra_con_ese_texto() {
        let mut b = chat();
        let (from, to) = b.at("check_live");
        b.drag(from, to);
        assert_eq!(b.marked(), Some("check_live"));
        assert!(b.shows("¿Seguro?") && b.shows("Preguntar…"));
        b.frame(vec![E::Copy]);
        assert_eq!(b.copied.as_deref(), Some("check_live"), "Ctrl+C sigue copiando con la barra abierta");
        // Entre dos párrafos, también al arrastrar hacia arriba.
        let (ttl, end) = (b.at("TTL").0, b.at("Voy a guardar").1);
        for (from, to) in [(ttl, end), (end, ttl)] {
            b.drag(from, to);
            assert_eq!(b.marked(), Some("TTL de la sesión.\nVoy a guardar"));
        }
        // Un mensaje del usuario no abre la barra.
        let (from, to) = b.at("por favor");
        b.drag(from, to);
        assert_eq!(b.marked(), None);
    }

    /// Con las burbujas de «Píxel», marcar texto de Claude también abre la barra; de un mensaje tuyo, no.
    #[test]
    fn marcar_texto_en_una_burbuja_de_pixel_abre_la_barra() {
        let mut b = Bench::with_skin(vec![user("Arréglalo, por favor"), Item::Note { text: TEXT_A.into(), author: None, at_ms: 0 }, reply(TEXT_B)], Skin::Pixel);
        for (word, opens) in [("check_live", true), ("guardar", true), ("por favor", false)] {
            let (from, to) = b.at(word);
            b.drag(from, to);
            assert_eq!(b.marked(), opens.then_some(word));
        }
    }

    #[test]
    fn la_barra_se_cierra_con_esc_un_clic_fuera_o_al_desplazar() {
        let mut b = chat();
        let (from, to) = b.at("check_live");
        b.drag(from, to);
        assert!(!b.pane.escape() && b.marked().is_none(), "Esc cierra la barra y no corta el turno");
        b.drag(from, to);
        assert!(b.marked().is_some());
        let away = pos2(600.0, 350.0);
        b.frame(vec![E::PointerMoved(away), press(away, true)]);
        b.frame(vec![press(away, false)]);
        assert_eq!(b.marked(), None);
        b.drag(from, to);
        assert!(b.marked().is_some());
        b.frame(vec![E::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 30.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() }]);
        b.frame(vec![]);
        assert_eq!(b.marked(), None);
    }

    #[test]
    fn un_boton_de_la_barra_abre_la_nota_tras_su_mensaje() {
        let mut b = Bench::new(vec![user("a"), reply(TEXT_A), user("b"), reply(TEXT_B)]);
        let (from, to) = b.at("TTL");
        b.drag(from, to);
        b.click("¿Qué es esto?");
        let n = &b.pane.view.margin.notes[0];
        assert_eq!((n.after, n.turns[0].label.as_str(), n.waiting()), (1, "TTL · ¿Qué es esto?", true));
        assert_eq!(b.marked(), None);
        assert!(b.shows("pensando…") && b.shows("≈0,06 $"), "{:?}", b.texts.iter().map(|t| t.0.text()).collect::<Vec<_>>());
        let Some((Ask::Margin(id), request)) = b.pane.ask_box.first() else { panic!("no se ha preguntado") };
        assert_eq!(request["subtype"], "side_question");
        b.pane.margin_answer(*id, Ok(serde_json::json!({"response": "Es **una hora**.", "synthetic": false})));
        b.frame(vec![]);
        b.frame(vec![]);
        assert!(b.shows("Es una hora."));
        assert!(b.at("Es una hora.").0.y < b.at("Voy a guardar").0.y, "va tras su mensaje, no al final");
        // «Pasar a la conversación» no pisa lo escrito ni envía nada.
        b.pane.input = "Y además".into();
        b.click("Pasar a la conversación");
        assert!(b.pane.input.starts_with("Y además\n\nTe pregunté") && b.pane.input.ends_with("Es **una hora**."), "{}", b.pane.input);
        assert!(b.pane.outbox.is_empty() && !b.pane.state.busy);
    }

    #[test]
    fn preguntar_abre_un_campo_y_enter_pregunta() {
        let mut b = chat();
        let (from, to) = b.at("TTL");
        b.drag(from, to);
        b.click("Preguntar…");
        b.frame(vec![E::Text("¿cuánto dura?".into())]);
        b.frame(vec![E::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        b.frame(vec![]);
        assert_eq!(b.pane.view.margin.notes[0].turns[0].label, "TTL · ¿cuánto dura?");
        assert!(b.pane.input.is_empty() && !b.pane.state.busy, "no se envía como mensaje");
    }

    #[test]
    fn al_llegar_una_nota_la_lista_no_se_mueve() {
        let long = "Un párrafo de la respuesta.\n\n".repeat(60);
        let mut b = Bench::new(vec![user("a"), reply(&format!("{TEXT_A}\n\n{long}"))]);
        // Con la rueda, hasta el principio de la respuesta.
        for _ in 0..40 {
            b.frame(vec![E::PointerMoved(pos2(300.0, 200.0)), E::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 400.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() }]);
        }
        let before = b.at("check_live").0;
        b.pane.view.margin.about(1, "TTL", 0);
        b.frame(vec![]);
        b.frame(vec![]);
        let Some((Ask::Margin(id), _)) = b.pane.ask_box.first() else { panic!() };
        b.pane.margin_answer(*id, Ok(serde_json::json!({"response": "Una hora. ".repeat(80), "synthetic": false})));
        for _ in 0..4 {
            b.frame(vec![]);
        }
        assert_eq!(b.at("check_live").0, before);
        assert!(!b.shows("Una hora."), "la nota queda más abajo");
        b.click("Ver la nota");
        for _ in 0..4 {
            b.frame(vec![]);
        }
        assert!(b.shows("Una hora.") && !b.shows("Ver la nota"));
    }

    #[test]
    fn los_botones_de_reescribir_solo_en_la_ultima_respuesta_y_sin_turno() {
        let none = Default::default();
        let items = [user("a"), reply("uno"), user("b"), reply("dos"), Item::Interrupted];
        assert_eq!(last_reply(&items, &none), Some(3));
        assert_eq!(last_reply(&items[..3], &none), None, "un mensaje sin contestar");
        assert_eq!(last_reply(&items, &[2, 3].into()), Some(1), "la salida oculta de una orden no cuenta");
        let mut b = chat();
        assert!(b.shows("Para Slack"));
        b.pane.state.busy = true;
        b.frame(vec![]);
        assert!(!b.shows("Para Slack"));
        b.pane.state.busy = false;
        b.frame(vec![]);
        b.click("Más corto");
        assert_eq!(b.pane.view.margin.notes[0].turns[0].label, "Más corto");
        // Si la petición no existe, no vuelven a salir.
        let Some((Ask::Margin(id), _)) = b.pane.ask_box.first() else { panic!() };
        b.pane.margin_answer(*id, Err("Unsupported control request subtype: side_question".into()));
        b.frame(vec![]);
        b.frame(vec![]);
        assert!(!b.shows("Para Slack") && b.shows("Este Claude Code no admite preguntas al margen"));
    }

    #[test]
    fn btw_abre_una_nota_tras_el_ultimo_mensaje_y_clear_la_quita() {
        let mut b = chat();
        b.pane.state.busy = true;
        assert!(b.pane.send_text("/btw ¿qué fichero era?").is_empty());
        assert_eq!((b.pane.view.margin.notes[0].after, b.pane.ask_box.len()), (1, 1), "también con un turno en marcha");
        assert!(b.pane.state.steering.is_empty() && b.pane.state.queue.is_empty());
        b.frame(vec![]);
        assert!(b.shows("¿qué fichero era?"));
        b.pane.apply(Effect::ClearView, &mut vec![]);
        assert!(b.pane.view.margin.notes.is_empty());
        assert!(matches!(b.pane.send_text("/btw")[..], [ChatAction::ToConsole]));
        // En un chat sin mensajes, la nota también sale.
        let mut b = Bench::new(vec![]);
        b.pane.send_text("/btw hola");
        b.frame(vec![]);
        b.frame(vec![]);
        assert!(b.shows("hola") && b.shows("pensando…"));
    }
}
