//! Panel de chat: la conversación con Claude sin consola. La lógica está en `chat_state`; aquí se pinta con egui
//! y se lleva el motor (`chat::Chat`), que arranca con el primer mensaje.

use crate::accounts;
use crate::chat::{self, Answer, Chat, Event, Permission};
use crate::chat_state::{ChatState, Effect, Outgoing, next_mode};
use crate::config::Theme;
use crate::conversation::{self, Reader, Update};
use crate::conversation_view::{ConvAction, ConversationView};
use crate::layout::PaneId;
use crate::resources;
use crate::themes::Palette;
use crate::themes::scale::{RADIUS, S1, S2, S3, SMALL, TEXT};
use crate::viewer::rgb;
use egui::{Frame, Key, Label, Margin, Modifiers, RichText, ScrollArea, Stroke, TextEdit, Vec2};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

/// Cómo lanzar `claude` para este chat. El argv se construye en cada arranque (`launch_argv`).
#[derive(Clone, Debug)]
pub struct Launch {
    /// `claude`, o el de `OXIDO_CLAUDE` (pruebas).
    pub program: String,
    /// Cuenta de `cswap`; `None`: la global.
    pub account: Option<u32>,
    /// Lanzar en su scope de systemd (`resources::scoped`).
    pub scope: bool,
    pub cwd: PathBuf,
}

/// Programa y argumentos de un arranque. `fresh`: sesión nueva (`chat::new_args`); si no, `--resume`.
pub fn launch_argv(l: &Launch, session: &str, fresh: bool) -> (String, Vec<String>) {
    let args = if fresh { chat::new_args(session) } else { chat::args(Some(session)) };
    let mut argv = accounts::claude_argv(l.account, &args.iter().map(String::as_str).collect::<Vec<_>>());
    if l.account.is_none() {
        argv[0] = l.program.clone();
    }
    let (program, args) = argv.split_first().map(|(p, a)| (p.clone(), a.to_vec())).unwrap_or_default();
    if l.scope { resources::scoped(&program, &args) } else { (program, args) }
}

/// Orden de la consola de Claude para la sesión de un chat (`Ctrl+Shift+J`). Sin transcript (`exists` falso), la
/// sesión aún no existe y `--resume` fallaría: se abre con su id.
pub fn console_argv(account: Option<u32>, session: &str, exists: bool) -> Vec<String> {
    accounts::claude_argv(account, &[if exists { "--resume" } else { "--session-id" }, session])
}

/// Lo que `App` tiene que saber de un chat.
pub enum ChatAction {
    /// Clic en la conversación (abrir Cambios, el mapa de agentes, una URL).
    Conv(ConvAction),
    /// Claude pide permiso.
    Asked(Permission),
    /// El usuario contestó el permiso.
    Answered,
    /// El usuario cortó el turno con el botón «Detener».
    Interrupted,
    /// Arrancó el proceso `claude` con este PID.
    Started(u32),
    /// El panel pasa a esta sesión (`/clear`).
    Linked(String),
}

pub struct ChatPane {
    pub state: ChatState,
    /// Aviso fijo sobre el cuadro de escribir (sesión que puede seguir abierta en otra parte).
    pub notice: Option<String>,
    engine: Option<Chat>,
    /// Historial que se está leyendo; al llegar da el `Reader` con que arranca el motor.
    history: Option<mpsc::Receiver<(Update, Reader)>>,
    reader: Option<Reader>,
    /// Mensajes que esperan a que arranque el motor.
    outbox: Vec<Outgoing>,
    /// Modo y modelo elegidos antes de que arranque `claude`: se aplican al arrancar.
    pending_mode: Option<String>,
    pending_model: Option<String>,
    view: ConversationView,
    input: String,
    /// Texto de «Qué hacer en su lugar» de la tarjeta de permiso.
    deny: String,
    launch: Launch,
    /// La sesión no tiene transcript: el arranque usa `--session-id` y no `--resume`. Lo decide el historial.
    fresh: bool,
    /// `claude` arrancó alguna vez desde este panel: la sesión ya existe aunque `fresh` diga que no.
    started: bool,
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// Lo que el panel enseña bajo el cuadro de escribir y no sale de `claude`: la cuenta (`Pane.account`) y el contexto de
/// la última petición (`CacheInfo.context` de la barra lateral).
#[derive(Default)]
pub struct ChatInfo<'a> {
    pub account: Option<&'a str>,
    pub context: Option<u64>,
}

/// Modelos del menú de la pastilla del modelo (los alias que acepta `set_model`).
const MODELS: &[&str] = &["sonnet", "opus", "haiku", "fable", "default"];

/// Lado del botón de enviar o detener, dentro del cuadro de escribir.
const SEND_BUTTON: f32 = 22.0;

/// Botón cuadrado del cuadro de escribir, dibujado con formas (las fuentes de egui no tienen flechas ni `■`):
/// `stop` es un cuadrado relleno; si no, un triángulo de enviar. Sin `enabled`, se pinta apagado.
fn send_button(ui: &mut egui::Ui, pal: &Palette, stop: bool, enabled: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(SEND_BUTTON), egui::Sense::click());
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let color = match (stop, enabled) {
        (_, false) => pal.weak.gamma_multiply(0.5),
        (true, _) => pal.alert,
        (false, _) => pal.claude,
    };
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, RADIUS, color.gamma_multiply(0.15));
    }
    ui.painter().rect_stroke(rect, RADIUS, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    let c = rect.center();
    if stop {
        ui.painter().rect_filled(egui::Rect::from_center_size(c, Vec2::splat(8.0)), 1.0, color);
    } else {
        let s = 5.0;
        let tip = vec![egui::pos2(c.x - s * 0.6, c.y - s), egui::pos2(c.x + s, c.y), egui::pos2(c.x - s * 0.6, c.y + s)];
        ui.painter().add(egui::Shape::convex_polygon(tip, color, Stroke::NONE));
    }
    resp
}

pub fn input_id(pane: PaneId) -> egui::Id {
    egui::Id::unique(("chat-escribir", pane))
}

impl ChatPane {
    /// Lee el historial de `session` en un hilo; el proceso `claude` arranca al enviar el primer mensaje.
    /// Si la sesión no tiene transcript (nueva, o un chat restaurado en el que no se llegó a escribir), arranca con
    /// `--session-id`.
    pub fn new(session: String, title: String, launch: Launch, wake: impl Fn() + Send + Sync + 'static) -> ChatPane {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let w = wake.clone();
        ChatPane {
            history: Some(chat::load_history(session.clone(), move || w())),
            view: {
                let mut v = ConversationView::detached(session.clone(), title);
                v.cwd = Some(launch.cwd.clone());
                v
            },
            state: ChatState::new(session),
            notice: None,
            engine: None,
            reader: None,
            outbox: vec![],
            pending_mode: None,
            pending_model: None,
            input: String::new(),
            deny: String::new(),
            launch,
            fresh: false,
            started: false,
            wake,
        }
    }

    /// La sesión tiene transcript (o `claude` ya arrancó con ella): se puede reanudar con `--resume`.
    pub fn session_exists(&self) -> bool {
        !self.fresh || self.started
    }

    /// Cambia el modo de permisos. Con `claude` vivo, Claude lo confirma con `Event::Mode`; sin él, se aplica al
    /// arrancar.
    pub fn set_mode(&mut self, mode: &str) {
        match self.engine.as_mut() {
            Some(e) => {
                let _ = e.set_mode(mode);
            }
            None => {
                self.pending_mode = Some(mode.to_string());
                self.state.mode = mode.to_string();
            }
        }
    }

    pub fn set_model(&mut self, model: &str) {
        match self.engine.as_mut() {
            Some(e) => {
                let _ = e.set_model(model);
            }
            None => self.pending_model = Some(model.to_string()),
        }
        // `set_model` no se confirma con un evento: la pastilla cambia ya y el `init` del turno siguiente trae el nombre completo.
        self.state.model = model.to_string();
    }

    /// Cierra el proceso `claude`; el canal avisa cuando ha salido. `None` si no había ninguno.
    pub fn close(self) -> Option<mpsc::Receiver<()>> {
        self.engine.map(Chat::close)
    }

    /// Corta el turno en curso. `false` si no había ninguno.
    pub fn interrupt(&mut self) -> bool {
        match self.engine.as_mut() {
            Some(e) if self.state.busy => e.interrupt().is_ok(),
            _ => false,
        }
    }

    /// Aplica lo que llegó del historial y del motor.
    pub fn poll(&mut self) -> Vec<ChatAction> {
        let mut out = vec![];
        if let Some(rx) = &self.history
            && let Ok((update, reader)) = rx.try_recv()
        {
            self.history = None;
            self.fresh = update.agent.is_none();
            self.state.remember(&update);
            self.view.push(update);
            self.reader = Some(reader);
            if !self.outbox.is_empty() {
                self.start(&mut out);
            }
        }
        let (mut effects, mut ended) = (vec![], false);
        while let Some(e) = self.engine.as_ref().and_then(|c| c.rx.try_recv().ok()) {
            if matches!(e, Event::Exited { .. }) {
                // El proceso ya salió: soltarlo solo cierra su entrada.
                self.engine = None;
            }
            ended |= matches!(e, Event::TurnEnd { .. } | Event::Exited { .. });
            effects.extend(self.state.on_event(e));
        }
        for e in effects {
            self.apply(e, &mut out);
        }
        // El último texto del turno pasa a respuesta (`conversation::close_turn`), como en la vista «Conversación».
        if ended {
            self.view.close_turn();
        }
        self.view.pending.clone_from(&self.state.pending);
        out
    }

    fn apply(&mut self, e: Effect, out: &mut Vec<ChatAction>) {
        match e {
            Effect::Show(u) => self.view.push(u),
            Effect::ClearView => self.view.clear(),
            Effect::Linked(id) => {
                self.view.set_session(id.clone());
                out.push(ChatAction::Linked(id));
            }
            Effect::Asked(p) => out.push(ChatAction::Asked(p)),
            Effect::Send(o) => self.deliver(o, out),
            Effect::Draft => self.view.draft.clone_from(&self.state.draft),
        }
    }

    fn deliver(&mut self, o: Outgoing, out: &mut Vec<ChatAction>) {
        let Some(engine) = &self.engine else {
            self.outbox.push(o);
            self.start(out);
            return;
        };
        let sent = match &o {
            Outgoing::Text(t) => engine.send(t),
            Outgoing::Blocks(b) => engine.send_blocks(b),
        };
        if let Err(e) = sent {
            let effects = self.state.on_event(Event::Exited { stderr: e.to_string() });
            self.engine = None;
            for e in effects {
                self.apply(e, out);
            }
        }
    }

    /// Arranca el motor con el `Reader` del historial y le pasa lo que espera en `outbox`. Sin `Reader` (el proceso
    /// anterior salió y se llevó el suyo), vuelve a leer el historial y arranca al llegar.
    fn start(&mut self, out: &mut Vec<ChatAction>) {
        if self.engine.is_some() || self.history.is_some() {
            return;
        }
        let Some(reader) = self.reader.take() else {
            self.view.clear();
            let w = self.wake.clone();
            self.history = Some(chat::load_history(self.state.session.clone(), move || w()));
            return;
        };
        let (program, argv) = launch_argv(&self.launch, &self.state.session, self.fresh);
        let w = self.wake.clone();
        match Chat::spawn(&program, &argv, &self.launch.cwd, reader, move || w()) {
            Ok(engine) => {
                (self.notice, self.started) = (None, true);
                out.push(ChatAction::Started(engine.pid()));
                self.engine = Some(engine);
                if let Some(m) = self.pending_mode.take() {
                    self.set_mode(&m);
                }
                if let Some(m) = self.pending_model.take() {
                    self.set_model(&m);
                }
                for o in std::mem::take(&mut self.outbox) {
                    self.deliver(o, out);
                }
            }
            Err(e) => {
                self.outbox.clear();
                let effects = self.state.on_event(Event::Exited { stderr: format!("No se pudo lanzar {program}: {e}") });
                for e in effects {
                    self.apply(e, out);
                }
            }
        }
    }

    fn send_input(&mut self, out: &mut Vec<ChatAction>) {
        let text = std::mem::take(&mut self.input);
        if text.trim().is_empty() {
            self.input = text;
        } else {
            out.extend(self.send_text(&text));
        }
    }

    /// Envía `text` como si se hubiera escrito: ahora, a la cola o en cuanto llegue el historial.
    pub fn send_text(&mut self, text: &str) -> Vec<ChatAction> {
        let mut out = vec![];
        if let Some(e) = self.state.submit(text) {
            self.apply(e, &mut out);
        }
        self.view.pending.clone_from(&self.state.pending);
        out
    }

    fn answer(&mut self, answer: Answer, out: &mut Vec<ChatAction>) {
        let Some(id) = self.state.answered() else { return };
        if let Some(e) = &self.engine {
            let _ = e.answer(&id, &answer);
        }
        self.deny.clear();
        out.push(ChatAction::Answered);
    }

    /// Pinta el panel. `focused`: es el panel con foco (el cuadro de escribir toma el teclado).
    pub fn ui(&mut self, ui: &mut egui::Ui, pane: PaneId, theme: &Theme, pal: &Palette, focused: bool, info: &ChatInfo) -> Vec<ChatAction> {
        let mut out = vec![];
        let max_input = ui.available_height() / 3.0;
        egui::Panel::bottom(("chat-abajo", pane))
            .resizable(false)
            .frame(Frame::NONE.inner_margin(Margin::symmetric(S3 as i8, S2 as i8)))
            .show(ui, |ui| self.composer(ui, pane, (theme, pal), focused, max_input, info, &mut out));
        egui::CentralPanel::default().frame(Frame::NONE.inner_margin(Margin::symmetric(S3 as i8, S2 as i8))).show(ui, |ui| {
            self.view.bubbles = true;
            if let Some(a) = self.view.ui(ui, theme, pal, Vec2::ZERO) {
                out.push(ChatAction::Conv(a));
            }
        });
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn composer(&mut self, ui: &mut egui::Ui, pane: PaneId, (theme, pal): (&Theme, &Palette), focused: bool, max_input: f32, info: &ChatInfo, out: &mut Vec<ChatAction>) {
        let fg = rgb(theme.foreground);
        if let Some(stderr) = &self.state.exited {
            let tail: String = stderr.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            Frame::NONE.stroke(Stroke::new(1.0, pal.alert)).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new("Claude se ha cerrado. Escribe para reanudar la sesión.").color(pal.alert).size(TEXT));
                if !tail.trim().is_empty() {
                    ui.label(RichText::new(tail).monospace().size(SMALL).color(pal.weak));
                }
            });
            ui.add_space(S1);
        }
        if let Some(n) = &self.notice {
            ui.label(RichText::new(n.as_str()).size(SMALL).color(pal.wait));
            ui.add_space(S1);
        }
        if let Some(p) = self.state.permission.clone() {
            self.permission_card(ui, &p, pal, out);
            ui.add_space(S1);
        }
        for q in &self.state.queue {
            let text = match q {
                Outgoing::Text(t) => t.as_str(),
                Outgoing::Blocks(_) => "[adjuntos]",
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new("en cola").size(SMALL).color(pal.wait));
                ui.add(Label::new(RichText::new(text).size(SMALL).color(pal.weak)).truncate());
            });
        }
        let id = input_id(pane);
        let has_focus = ui.memory(|m| m.has_focus(id));
        // `Shift+Tab` cambia el modo de permisos, como en la consola.
        if has_focus && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab)) {
            self.set_mode(next_mode(&self.state.mode));
        }
        // `Alt+↑` y `Alt+↓` saltan entre los mensajes del usuario de la lista.
        for (key, up) in [(Key::ArrowUp, true), (Key::ArrowDown, false)] {
            if has_focus && ui.input_mut(|i| i.consume_key(Modifiers::ALT, key)) {
                self.view.jump_user(up);
                ui.ctx().request_repaint();
            }
        }
        // ↑ y ↓ recuperan los mensajes anteriores con el cuadro vacío o con uno ya recuperado; si no, mueven el cursor.
        for (key, up) in [(Key::ArrowUp, true), (Key::ArrowDown, false)] {
            if !has_focus || !ui.input(|i| i.key_pressed(key) && i.modifiers.is_none()) {
                continue;
            }
            let recalled = if up { self.state.history_prev(&self.input) } else { self.state.history_next(&self.input) };
            if let Some(text) = recalled {
                ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
                let end = text.chars().count();
                self.input = text;
                let mut st = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(end))));
                st.store(ui.ctx(), id);
            }
        }
        // Enter envía y Shift+Enter salta de línea: Enter se quita de la entrada antes de que lo vea el campo.
        if has_focus && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
            self.send_input(out);
        }
        let mut action = None;
        let edit = Frame::NONE.fill(pal.bar_bg).stroke(Stroke::new(1.0, if has_focus { pal.claude } else { pal.border })).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let w = ui.available_width() - SEND_BUTTON - S2;
                let resp = ScrollArea::vertical().id_salt(("chat-campo", pane)).max_height(max_input).max_width(w).stick_to_bottom(true).show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(&mut self.input)
                            .id(id)
                            .frame(Frame::NONE)
                            .desired_rows(1)
                            .desired_width(w)
                            // `Tab` no saca el foco del campo.
                            .lock_focus(true)
                            .hint_text("Escribe a Claude · Enter envía · Shift+Enter, otra línea")
                            .text_color(fg),
                    )
                })
                .inner;
                // A la derecha del cuadro: detener mientras Claude trabaja; si no, enviar.
                let (busy, empty) = (self.state.busy, self.input.trim().is_empty());
                if busy {
                    if send_button(ui, pal, true, true).on_hover_text("Detener la respuesta (Esc)").clicked() {
                        action = Some(true);
                    }
                } else if send_button(ui, pal, false, !empty).on_hover_text("Enviar (Enter)").clicked() && !empty {
                    action = Some(false);
                }
                resp
            })
            .inner
        });
        match action {
            Some(true) if self.interrupt() => out.push(ChatAction::Interrupted),
            Some(false) => self.send_input(out),
            _ => {}
        }
        let resp = edit.inner;
        if focused && !has_focus && ui.memory(|m| m.focused().is_none()) {
            resp.request_focus();
        } else if !focused && has_focus {
            ui.memory_mut(|m| m.surrender_focus(id));
        }
        ui.add_space(S1);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = S2;
            let small = |t: &str| RichText::new(t).size(SMALL).color(pal.weak);
            // Pastillas: modelo (clic: elegir otro), modo (clic o Shift+Tab: el siguiente), cuenta y contexto usado.
            let model = if self.state.model.is_empty() { "modelo" } else { self.state.model.as_str() };
            let mut chosen = None;
            ui.menu_button(small(model), |ui| {
                for m in MODELS {
                    if ui.button(*m).clicked() {
                        chosen = Some(*m);
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text("Cambiar el modelo");
            if let Some(m) = chosen {
                self.set_model(m);
            }
            // Hasta el primer `init` el modo no se sabe: una sesión reanudada conserva el suyo, que puede no ser «auto».
            let mode = self.state.mode.clone();
            let (label, color) = match mode.as_str() {
                "" => ("modo".to_string(), pal.weak),
                "auto" => ("modo auto".to_string(), pal.ok),
                m => (format!("modo {m}"), pal.wait),
            };
            if ui.add(egui::Button::new(RichText::new(label).size(SMALL).color(color)).small()).on_hover_text("Cambiar el modo de permisos (Shift+Tab)").clicked() {
                self.set_mode(next_mode(&mode));
            }
            if let Some(a) = info.account {
                ui.label(small(a));
            }
            if let Some(c) = info.context {
                ui.label(small(&format!("{} k de contexto", c / 1000)));
            }
            if self.history.is_some() {
                ui.label(small("cargando…"));
            } else if self.state.busy {
                ui.label(RichText::new("trabajando…").size(SMALL).color(pal.claude));
            }
        });
    }

    fn permission_card(&mut self, ui: &mut egui::Ui, p: &Permission, pal: &Palette, out: &mut Vec<ChatAction>) {
        Frame::NONE.stroke(Stroke::new(1.0, pal.wait)).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(format!("Claude pide permiso: {}", p.tool)).strong().size(TEXT).color(pal.wait));
            let summary = conversation::summary(&p.tool, &p.input);
            if !summary.is_empty() {
                ui.add(Label::new(RichText::new(summary).monospace().size(SMALL)).wrap());
            }
            if let Some(d) = &p.description {
                ui.add(Label::new(RichText::new(d.as_str()).size(SMALL).color(pal.weak)).wrap());
            }
            ui.add_space(S1);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Permitir").clicked() {
                    self.answer(Answer::Allow { input: p.input.clone(), permissions: None }, out);
                }
                let always = p.suggestions.as_array().is_some_and(|a| !a.is_empty());
                if always && ui.button("Permitir siempre en esta sesión").clicked() {
                    self.answer(Answer::Allow { input: p.input.clone(), permissions: Some(p.suggestions.clone()) }, out);
                }
                if ui.button("Denegar").clicked() {
                    let message = if self.deny.trim().is_empty() { "El usuario lo ha denegado".to_string() } else { self.deny.clone() };
                    self.answer(Answer::Deny { message }, out);
                }
            });
            ui.add(TextEdit::singleline(&mut self.deny).hint_text("Qué hacer en su lugar (al denegar)").desired_width(f32::INFINITY));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(account: Option<u32>, scope: bool) -> Launch {
        Launch { program: "claude-falso".into(), account, scope, cwd: "/tmp".into() }
    }

    #[test]
    fn consola_de_una_sesion_sin_transcript() {
        assert_eq!(console_argv(None, "s1", false), ["claude", "--session-id", "s1"]);
        assert_eq!(console_argv(None, "s1", true), ["claude", "--resume", "s1"]);
        assert_eq!(console_argv(Some(3), "s1", true), ["cswap", "run", "3", "--", "--resume", "s1"]);
    }

    #[test]
    fn argv_de_cada_arranque() {
        let (p, a) = launch_argv(&launch(None, false), "s1", true);
        assert_eq!(p, "claude-falso");
        assert!(a.windows(2).any(|w| w == ["--session-id", "s1"]));
        let (p, a) = launch_argv(&launch(None, false), "s1", false);
        assert_eq!(p, "claude-falso");
        assert!(a.ends_with(&["--resume".to_string(), "s1".to_string()]));
        let (p, a) = launch_argv(&launch(Some(2), false), "s1", false);
        assert_eq!(p, "cswap");
        assert_eq!(&a[..3], ["run", "2", "--"]);
        let (p, a) = launch_argv(&launch(None, true), "s1", false);
        assert_eq!(p, "systemd-run");
        assert!(a.iter().any(|x| x == "claude-falso"));
    }
}
