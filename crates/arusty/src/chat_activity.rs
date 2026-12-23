//! Franja «En marcha» del chat: agentes y órdenes en segundo plano (`activity::Activity`), con su botón de parar, y las
//! pruebas de GitHub de lo que Claude sube (`ci::Watch`).

use super::*;
use crate::activity::{Kind, State, clock};
use crate::ci;
use crate::module_view::row_button;
use egui::{Align, Color32, FontId, Layout, Rect, Sense};
use std::time::{Duration, Instant};

type Parts<'a> = (&'a Theme, &'a Palette, &'a Look);

/// Filas que salen sin pulsar «y N más».
const ROWS: usize = 4;
/// Líneas de la salida de la orden desplegada.
const OUTPUT_LINES: usize = 8;
/// Hueco del muñeco de «Píxel» y del punto de las demás skins, y alto del nombre con su línea de estado.
const SPRITE: Vec2 = vec2(40.0, 30.0);
const DOT_W: f32 = 14.0;
const ROW_H: f32 = 32.0;
/// En una franja más estrecha, «Parar» es un cuadrado y los demás botones llevan el texto corto.
const NARROW: f32 = 340.0;

/// Clic en la franja.
enum Act {
    Fold,
    All,
    Open(String),
    Stop(String),
    /// Quita una tarea que falló.
    Close(String),
    CloseCi,
    /// «Pasárselo a Claude».
    Send,
    Map,
}

/// Lo que pinta la izquierda de una fila de «Píxel».
#[derive(Clone, Copy)]
enum Icon<'a> {
    /// El muñeco del modelo del agente.
    Agent(&'a str),
    Shell,
    Github,
}

/// Una fila: icono, nombre, estado (en `color`) y detalle.
struct Row<'a> {
    icon: Icon<'a>,
    state: State,
    name: &'a str,
    head: String,
    rest: String,
    hover: &'a str,
}

impl ChatPane {
    /// Claude o un subagente ha subido algo a GitHub: se vigilan sus pruebas.
    pub(super) fn activity_pushed(&mut self, what: ci::Pushed) {
        let w = self.wake.clone();
        self.activity.ci = Some(ci::Watch::start(&self.launch.cwd, &self.launch.env, what, ci::Pace::new(), move || w()));
    }

    /// Una línea sobre una tarea en segundo plano (`chat::TASK_EVENTS`, `activity::agent_line`).
    pub(super) fn activity_event(&mut self, line: &serde_json::Value) {
        self.activity.feed(line, Instant::now());
        // Depuración: `ARUSTY_MARCHA_ABRIR=<id de tarea>` despliega su fila al empezar (capturas).
        if line["subtype"] == "task_started" && self.activity.open.is_none() && std::env::var("ARUSTY_MARCHA_ABRIR").is_ok_and(|id| line["task_id"] == id.as_str()) {
            self.activity.toggle(line["task_id"].as_str().unwrap_or_default());
        }
    }

    /// Lo que ha dicho el hilo que vigila GitHub.
    pub(super) fn activity_poll(&mut self, out: &mut Vec<ChatAction>) {
        if let Some(w) = self.activity.ci.as_mut()
            && w.poll(Instant::now())
            && let Some(r) = &w.report
        {
            out.push(ChatAction::Notify(format!("GitHub: {}", r.title())));
        }
    }

    /// El final de la salida de una tarea (`Ask::Output`).
    pub(super) fn activity_output(&mut self, task: &str, result: Result<serde_json::Value, String>) {
        self.activity.set_output(task, result);
    }

    /// La franja, sobre el cuadro de escribir, de `max_h` de alto como mucho. Con un permiso en pantalla solo sale su
    /// cabecera: los dos a la vez no dejarían sitio para la conversación.
    pub(super) fn activity_ui(&mut self, ui: &mut egui::Ui, parts: Parts, max_h: f32, out: &mut Vec<ChatAction>) {
        let now = Instant::now();
        self.activity.expire(now);
        if self.activity.ci.as_ref().is_some_and(|w| w.expired(now) && self.activity.open.as_deref() != Some(ci::ROW)) {
            self.activity.ci = None;
        }
        if self.activity.tasks.is_empty() && self.activity.ci.as_ref().is_none_or(|w| w.report.is_none()) {
            return;
        }
        let pixel = parts.2.skin.is_pixel();
        if self.activity.ticking() {
            // El muñeco de un agente da dos pasos por segundo; los relojes, uno.
            let walks = pixel && !self.activity.folded && self.activity.tasks.iter().any(|t| t.running() && t.kind == Kind::Agent);
            ui.ctx().request_repaint_after(Duration::from_millis(if walks { 500 } else { 1000 }));
        }
        let folded = self.activity.folded || self.state.permission.is_some();
        if !folded && self.engine.is_some() && let Some(id) = self.activity.output_due(now) {
            self.ask(Ask::Output(id.clone()), serde_json::json!({"subtype": "get_task_output", "task_id": id}), out);
        }
        let (mut act, mut stop) = (None, None);
        header(ui, parts, self.activity.running(), folded, &mut act);
        if !folded {
            ScrollArea::vertical().id_salt("en-marcha").max_height((max_h - ROW_H).max(ROW_H)).show(ui, |ui| self.activity_rows(ui, parts, now, &mut act));
        }
        ui.add_space(S1);
        match act {
            None => {}
            Some(Act::Fold) => self.activity.folded = !self.activity.folded,
            Some(Act::All) => self.activity.all = !self.activity.all,
            Some(Act::Open(id)) => self.activity.toggle(&id),
            Some(Act::Stop(id)) => stop = self.activity.stop_clicked(&id, now).then_some(id),
            Some(Act::Close(id)) => self.activity.tasks.retain(|t| t.id != id),
            Some(Act::CloseCi) => self.activity.ci = None,
            Some(Act::Send) => {
                if let Some(r) = self.activity.ci.take().and_then(|w| w.report) {
                    out.extend(self.send_external(&r.message()));
                }
            }
            Some(Act::Map) => out.push(ChatAction::Conv(ConvAction::AgentMap)),
        }
        if let Some(id) = stop {
            self.ask(Ask::Plain, serde_json::json!({"subtype": "stop_task", "task_id": id}), out);
        }
    }

    fn activity_rows(&self, ui: &mut egui::Ui, parts: Parts, now: Instant, act: &mut Option<Act>) {
        let a = &self.activity;
        let (rows, open, narrow) = (a.rows(), a.open.as_deref(), ui.available_width() < NARROW);
        let watch = a.ci.as_ref().and_then(|w| Some((w, w.report.as_ref()?)));
        // Las pruebas de GitHub van las primeras y cuentan como una de las filas.
        let room = if a.all { usize::MAX } else { ROWS - usize::from(watch.is_some()) };
        if let Some((w, r)) = watch {
            let state = match r.phase {
                ci::Phase::Running => State::Running,
                ci::Phase::Done if r.failed() => State::Failed,
                ci::Phase::Done => State::Done,
                ci::Phase::GaveUp => State::Gone,
            };
            let (head, rest) = match state {
                State::Running => (String::new(), "lo vigila Arusty sin gastar tokens".to_string()),
                State::Failed => (String::new(), String::new()),
                _ => ("ha acabado".into(), String::new()),
            };
            let rest = [rest, format!("rama {}", r.branch), clock(w.secs(now))].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            let name = format!("GitHub: {}", r.title());
            let row = Row { icon: Icon::Github, state, name: &name, head, rest, hover: "Ver las pruebas una a una" };
            let buttons = |ui: &mut egui::Ui| {
                if close_button(ui, parts.1).on_hover_text(if w.running() { "Dejar de vigilar" } else { "Quitar" }).clicked() {
                    return Some(Act::CloseCi);
                }
                let send = r.failed() && row_button(ui, parts.2, if narrow { "A Claude" } else { "Pasárselo a Claude" }, true, Some(accent(parts))).on_hover_text("Envía al chat las pruebas que fallan y el final de su registro").clicked();
                send.then_some(Act::Send)
            };
            let detail = |ui: &mut egui::Ui| -> Option<Act> {
                mono(ui, parts, &r.list());
                None
            };
            if row_ui(ui, parts, &row, buttons, (open == Some(ci::ROW)).then_some(detail), act) {
                *act = Some(Act::Open(ci::ROW.into()));
            }
        }
        for t in rows.iter().take(room) {
            let (head, rest) = t.status(now);
            let icon = if t.kind == Kind::Agent { Icon::Agent(&t.model) } else { Icon::Shell };
            let hover = if t.kind == Kind::Shell { "Ver las últimas líneas" } else { "Ver qué ha hecho" };
            let row = Row { icon, state: t.state, name: &t.name, head, rest, hover };
            let buttons = |ui: &mut egui::Ui| {
                if t.running() && narrow && !a.confirming(&t.id) {
                    return send_button(ui, parts.1, true, true).on_hover_text("Parar").clicked().then(|| Act::Stop(t.id.clone()));
                }
                if t.running() {
                    // En «Píxel», «Parar» es el botón rojo y la pregunta, ámbar; en las demás, el rojo sale al preguntar.
                    use crate::conversation_view::pix;
                    let red_fill = if parts.2.skin == Skin::PixelNew { pix::NO } else { pix::RED };
                    let (text, fill) = match (a.confirming(&t.id), parts.2.skin.is_pixel()) {
                        (true, false) => ("¿Seguro?", Some((red(parts), Color32::WHITE))),
                        (true, true) => ("¿Seguro?", Some((pix::AMBER, pix::INK))),
                        (false, true) => ("Parar", Some((red_fill, Color32::WHITE))),
                        (false, false) => ("Parar", None),
                    };
                    return row_button(ui, parts.2, text, true, fill).clicked().then(|| Act::Stop(t.id.clone()));
                }
                close_button(ui, parts.1).on_hover_text("Quitar").clicked().then(|| Act::Close(t.id.clone()))
            };
            let detail = |ui: &mut egui::Ui| -> Option<Act> {
                if t.kind == Kind::Shell {
                    let text = a.output_tail(OUTPUT_LINES);
                    mono(ui, parts, match text.as_deref() {
                        None => "Leyendo la salida…",
                        Some("") => "Aún no ha escrito nada.",
                        Some(t) => t,
                    });
                    return None;
                }
                mono(ui, parts, &if t.tools.is_empty() { "Aún no ha usado ninguna herramienta.".to_string() } else { t.tools.join("\n") });
                let map = t.kind == Kind::Agent && ui.link(RichText::new("Ver el mapa de agentes").size(SMALL).color(title_color(parts))).clicked();
                map.then_some(Act::Map)
            };
            if row_ui(ui, parts, &row, buttons, (open == Some(&t.id)).then_some(detail), act) {
                *act = Some(Act::Open(t.id.clone()));
            }
        }
        let more = rows.len().saturating_sub(room);
        let text = if more > 0 { format!("y {more} más") } else { "ver menos".into() };
        if (more > 0 || (a.all && rows.len() > ROWS)) && ui.link(RichText::new(text).size(SMALL).color(rgb(parts.2.weak))).clicked() {
            *act = Some(Act::All);
        }
    }
}

/// Color del título y de los enlaces: el de las tarjetas de propuesta de cada skin.
fn title_color((theme, _, look): Parts) -> Color32 {
    match look.skin {
        Skin::Clasico => rgb(crate::skins::blue(theme)),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::conversation_view::pix::USER_BORDER,
        Skin::Terminal | Skin::Retro => rgb(look.accent),
    }
}

/// Relleno y texto del botón principal.
fn accent((theme, pal, look): Parts) -> (Color32, Color32) {
    let c = crate::skins::chrome(look.skin, theme, pal);
    match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => (crate::conversation_view::pix::BUTTON, Color32::WHITE),
        Skin::Retro => (rgb(look.accent), crate::skins::retro::ON_AMBER),
        _ => (rgb(c.focus_bg), rgb(c.focus_fg)),
    }
}

fn red((theme, pal, look): Parts) -> Color32 {
    rgb(crate::skins::chrome(look.skin, theme, pal).env_color(crate::envs::Color::Rojo))
}

/// Color de un estado: el acento de «corriendo», verde, rojo o gris.
fn state_color((theme, pal, look): Parts, s: State) -> Color32 {
    let c = crate::skins::chrome(look.skin, theme, pal);
    rgb(match s {
        State::Running => c.run,
        State::Paused => c.wait,
        State::Done => c.env_color(crate::envs::Color::Verde),
        State::Failed => c.env_color(crate::envs::Color::Rojo),
        State::Stopped | State::Gone => c.weak,
    })
}

/// «En marcha · N» con su flecha: un clic pliega o despliega la franja.
fn header(ui: &mut egui::Ui, parts: Parts, n: usize, folded: bool, act: &mut Option<Act>) {
    let color = title_color(parts);
    let r = ui.horizontal(|ui| {
        if parts.2.skin == Skin::PixelNew {
            crate::conversation_view::pixel_chevron(ui, !folded, TEXT, color);
            return card_title(ui, parts.2, &format!("EN MARCHA · {n}"), color);
        }
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(SMALL), Sense::hover());
        let (c, d) = (rect.center(), S1);
        let tip = if folded { [vec2(-d * 0.6, -d), vec2(d, 0.0), vec2(-d * 0.6, d)] } else { [vec2(-d, -d * 0.6), vec2(d, -d * 0.6), vec2(0.0, d)] };
        ui.painter().add(egui::Shape::convex_polygon(tip.map(|v| c + v).to_vec(), color, Stroke::NONE));
        card_title(ui, parts.2, &if parts.2.skin.is_pixel() { format!("EN MARCHA · {n}") } else { format!("En marcha · {n}") }, color);
    });
    let r = ui.interact(r.response.rect, ui.scope_id().with("en-marcha"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.clicked() {
        *act = Some(Act::Fold);
    }
}

/// Pinta una fila: icono, nombre y estado a la izquierda, `buttons` a la derecha y, si está desplegada, `detail` debajo.
/// En «Píxel», dentro de una caja con el borde del color de su final. `true` si se pulsó el nombre.
fn row_ui(ui: &mut egui::Ui, parts: Parts, row: &Row, buttons: impl FnOnce(&mut egui::Ui) -> Option<Act>, detail: Option<impl FnOnce(&mut egui::Ui) -> Option<Act>>, act: &mut Option<Act>) -> bool {
    use crate::conversation_view::pix;
    let look = parts.2;
    let pixel = look.skin.is_pixel();
    let color = state_color(parts, row.state);
    let bg = ui.painter().add(egui::Shape::Noop);
    let margin = if pixel { Margin::symmetric(S2 as i8, S1 as i8) } else { Margin::symmetric(0, 1) };
    let mut clicked = false;
    let r = Frame::NONE.inner_margin(margin).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        // Botones y enlaces con los colores de la skin, como en las tarjetas.
        crate::module_view::style(ui, look, &crate::skins::chrome(look.skin, parts.0, parts.1));
        ui.allocate_ui_with_layout(vec2(ui.available_width(), ROW_H), Layout::left_to_right(Align::Center), |ui| {
            let (at, _) = ui.allocate_exact_size(if pixel { SPRITE } else { vec2(DOT_W, SPRITE.y) }, Sense::hover());
            if pixel {
                paint_icon(ui, at, row.icon, row.state, color);
            } else {
                ui.painter().circle_filled(at.center(), S1, color);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(a) = buttons(ui) {
                    *act = Some(a);
                }
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let name = RichText::new(row.name).size(TEXT).color(rgb(look.fg));
                    clicked = ui.add(Label::new(name).truncate().selectable(false).sense(Sense::click())).on_hover_text(row.hover).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                    let font = FontId::new(SMALL, if look.mono { egui::FontFamily::Monospace } else { egui::FontFamily::Proportional });
                    let mut job = egui::text::LayoutJob::default();
                    job.append(&row.head, 0.0, egui::TextFormat::simple(font.clone(), color));
                    let sep = if row.head.is_empty() || row.rest.is_empty() { "" } else { " · " };
                    job.append(&format!("{sep}{}", row.rest), 0.0, egui::TextFormat::simple(font, rgb(look.weak)));
                    ui.add(Label::new(job).truncate().selectable(false));
                });
            });
        });
        if let Some(a) = detail.and_then(|d| d(ui)) {
            *act = Some(a);
        }
    });
    if pixel {
        let border = if matches!(row.state, State::Done | State::Failed) { color } else { pix::tool_border() };
        ui.painter().set(bg, crate::skins::pixel_box(r.response.rect, pix::TOOL_BG, border, true));
        ui.add_space(S1);
    }
    clicked
}

/// El icono de una fila de «Píxel». El muñeco solo anda mientras su agente corre; al acabar bien, celebra en su sitio.
fn paint_icon(ui: &egui::Ui, at: Rect, icon: Icon, state: State, color: Color32) {
    use crate::conversation_view::pix;
    use crate::mascot::{Pose, paint_character};
    let p = ui.painter();
    match icon {
        Icon::Agent(model) => {
            let (pose, t) = if state == State::Running { (Pose::Thinking, ui.input(|i| i.time)) } else { (Pose::Idle, 0.0) };
            paint_character(p, at, model, "", pose, t);
        }
        Icon::Shell => {
            let mut c = crate::pixel_art::Canvas::default();
            crate::pixel_art::tool_slot(&mut c, at.center(), "Bash");
            c.paint(p);
        }
        // Tres pruebas en columna, unidas como los commits de una rama.
        Icon::Github => {
            let mut canvas = crate::pixel_art::Canvas::default();
            let c = at.center().round();
            canvas.rect(c.x - 1.0, c.y - 10.0, crate::skins::PIXEL_LINE, 20.0, pix::tool_border());
            for y in [-13.0, -3.0, 7.0] {
                canvas.rect(c.x - 3.0, c.y + y, 6.0, 6.0, color);
            }
            canvas.paint(p);
        }
    }
}

/// El detalle de una fila desplegada, en letra monoespaciada.
fn mono(ui: &mut egui::Ui, (_, _, look): Parts, text: &str) {
    ui.add(Label::new(RichText::new(text).monospace().size(SMALL).color(rgb(look.fg))).wrap());
    ui.add_space(S1);
}

#[cfg(test)]
mod tests {
    use super::super::tests::{click, frame_in, pane_with_history};
    use super::*;
    use serde_json::json;

    fn start(pane: &mut ChatPane, n: usize) {
        for i in 0..n {
            pane.activity_event(&json!({"subtype": "task_started", "task_id": format!("a{i}"), "description": format!("Agente {i}"), "task_type": "local_agent", "is_backgrounded": true}));
        }
    }

    type Texts = Vec<(String, Rect)>;

    /// Los textos de un frame de 500 × 600 tras los que tarda el panel de abajo en coger su alto.
    fn show(skin: Skin, ctx: &egui::Context, pane: &mut ChatPane) -> Texts {
        for _ in 0..5 {
            frame_in(skin, ctx, pane, &ChatInfo::default(), vec![]);
        }
        frame_in(skin, ctx, pane, &ChatInfo::default(), vec![]).0
    }

    fn find(texts: &Texts, want: &str) -> Option<Rect> {
        texts.iter().find(|(t, _)| t.eq_ignore_ascii_case(want)).map(|(_, r)| *r)
    }

    fn press(ctx: &egui::Context, pane: &mut ChatPane, at: egui::Pos2) -> Vec<ChatAction> {
        let mut acts = frame_in(Skin::Clasico, ctx, pane, &ChatInfo::default(), click(at, true)).1;
        acts.extend(frame_in(Skin::Clasico, ctx, pane, &ChatInfo::default(), click(at, false)).1);
        acts
    }

    #[test]
    fn la_franja_ensena_cuatro_y_deja_sitio_en_todas_las_skins() {
        for skin in crate::skins::ALL {
            let (mut pane, _tx) = pane_with_history(vec![]);
            let ctx = egui::Context::default();
            assert!(!show(skin, &ctx, &mut pane).iter().any(|(t, _)| t.to_lowercase().contains("en marcha")), "{skin:?}: sin nada en marcha no sale");
            let input = || ctx.read_response(input_id(0)).expect("cuadro de escribir").rect;
            let before = input();
            start(&mut pane, 6);
            let texts = show(skin, &ctx, &mut pane);
            let rows = texts.iter().filter(|(t, _)| t.starts_with("Agente ")).count();
            assert!((1..=ROWS).contains(&rows), "{skin:?}: {rows} filas");
            assert_eq!(input(), before, "{skin:?}: el cuadro de escribir no se mueve");
            let top = find(&texts, "Agente 0").unwrap().top();
            assert!(before.top() - top <= 600.0 * 0.35, "{skin:?}: ocupa {} puntos", before.top() - top);
            // Con un permiso en pantalla solo queda la cabecera.
            pane.state.permission = Some(Permission { id: "p1".into(), tool: "Bash".into(), ..Default::default() });
            assert!(find(&show(skin, &ctx, &mut pane), "Agente 0").is_none(), "{skin:?}");
        }
    }

    #[test]
    fn parar_pide_dos_clics_y_manda_stop_task() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let ctx = egui::Context::default();
        start(&mut pane, 1);
        let at = find(&show(Skin::Clasico, &ctx, &mut pane), "Parar").expect("botón Parar").center();
        press(&ctx, &mut pane, at);
        assert!(pane.ask_box.is_empty(), "un clic no para nada");
        assert!(find(&show(Skin::Clasico, &ctx, &mut pane), "¿Seguro?").is_some());
        std::thread::sleep(Duration::from_millis(350));
        press(&ctx, &mut pane, at);
        assert_eq!(pane.ask_box, [(Ask::Plain, json!({"subtype": "stop_task", "task_id": "a0"}))]);
    }

    #[test]
    fn un_clic_en_el_nombre_despliega_y_en_la_cabecera_pliega() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let ctx = egui::Context::default();
        start(&mut pane, 1);
        pane.activity_event(&json!({"subtype": "task_progress", "task_id": "a0", "last_tool_name": "Grep", "usage": {}}));
        let name = find(&show(Skin::Clasico, &ctx, &mut pane), "Agente 0").unwrap().center();
        press(&ctx, &mut pane, name);
        let texts = show(Skin::Clasico, &ctx, &mut pane);
        assert!(find(&texts, "Grep").is_some(), "{texts:?}");
        let map = find(&texts, "Ver el mapa de agentes").expect("enlace").center();
        assert!(press(&ctx, &mut pane, map).iter().any(|a| matches!(a, ChatAction::Conv(ConvAction::AgentMap))));
        let head = find(&show(Skin::Clasico, &ctx, &mut pane), "En marcha · 1").unwrap().center();
        press(&ctx, &mut pane, head);
        assert!(find(&show(Skin::Clasico, &ctx, &mut pane), "Agente 0").is_none());
    }

    #[test]
    fn las_pruebas_que_fallan_solo_van_a_claude_con_un_clic() {
        let (mut pane, _tx) = pane_with_history(vec![]);
        let ctx = egui::Context::default();
        let report = ci::finished_report(r#"[{"name":"clippy","bucket":"fail"},{"name":"tests","bucket":"pass"}]"#);
        pane.activity.ci = Some(ci::Watch::finished(report));
        let texts = show(Skin::Clasico, &ctx, &mut pane);
        assert!(find(&texts, "GitHub: falla 1: clippy").is_some(), "{texts:?}");
        assert!(pane.outbox.is_empty());
        let at = find(&texts, "Pasárselo a Claude").expect("botón").center();
        press(&ctx, &mut pane, at);
        assert!(matches!(&pane.outbox[..], [Outgoing::Blocks(b)] if b[0]["text"].as_str().unwrap().contains("falla: clippy")), "{:?}", pane.outbox);
        assert!(pane.activity.ci.is_none(), "la fila se va");
    }
}
