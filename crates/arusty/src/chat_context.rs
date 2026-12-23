//! Ventana «Contexto» del chat (`context_view::ContextWindow`), que abre y cierra la pastilla del contexto, y el aviso de
//! una sesión nueva que parte de la sesión base. Ninguna petición de aquí gasta tokens.

use super::*;
use crate::context_view::{Click, ContextWindow, Extra};

type Parts<'a> = (&'a Theme, &'a Palette, &'a Look);

/// Parte del alto del chat que ocupa como mucho el contenido de la ventana.
const MAX_SHARE: f32 = 0.6;

impl ChatPane {
    /// La pastilla del contexto, ya pintada (`r`): un clic abre o cierra la ventana.
    pub(super) fn context_pill(&mut self, r: egui::Response, out: &mut Vec<ChatAction>) {
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Qué ocupa el contexto y qué se carga en cada sesión").clicked() {
            out.extend(self.toggle_context());
        }
    }

    /// Abre la ventana «Contexto» y pide sus datos, o la cierra.
    pub fn toggle_context(&mut self) -> Vec<ChatAction> {
        let mut out = vec![];
        if self.context_window.take().is_none() {
            let w = self.wake.clone();
            self.context_window = Some(ContextWindow::new(self.launch.cwd.clone(), move || w()));
            self.ask_context(&mut out);
        }
        out
    }

    fn ask_context(&mut self, out: &mut Vec<ChatAction>) {
        self.ask(Ask::Servers, serde_json::json!({"subtype": "mcp_status"}), out);
        self.ask(Ask::Context, serde_json::json!({"subtype": "get_context_usage"}), out);
    }

    /// El reparto del contexto (`Ask::Context`).
    pub(super) fn context_answer(&mut self, result: Result<serde_json::Value, String>) {
        if let Some(w) = &mut self.context_window {
            w.set_usage(&self.launch.cwd, result);
        }
    }

    /// Los servidores MCP y su estado (`Ask::Servers`).
    pub(super) fn servers_answer(&mut self, result: Result<serde_json::Value, String>) {
        if let Some(w) = &mut self.context_window {
            w.set_servers(result);
        }
    }

    /// Claude Code apagó o encendió un servidor, o no pudo (`Ask::ServerToggled`): se vuelve a leer el estado real.
    pub(super) fn server_toggled(&mut self, result: Result<serde_json::Value, String>, out: &mut Vec<ChatAction>) {
        let Some(w) = &mut self.context_window else { return };
        w.toggled(result.err());
        // Si `claude` ha salido no se arranca solo para leerlo.
        if self.engine.is_some() {
            self.ask_context(out);
        }
    }

    /// La sesión nueva de este chat empieza como copia de `base`, cuya caché es de `model` y ocupa `context` tokens.
    pub fn start_from_base(&mut self, base: String, model: &str, context: u64) {
        self.reload(Some(base));
        self.set_model(model);
        // Una copia hereda el modo de permisos de la original, que puede ser `bypassPermissions`: se pone el de una sesión
        // nueva, y Claude Code lo recibe antes que el primer mensaje.
        self.set_mode(self.launch.mode);
        self.base_copy = Some((context, model.to_string()));
    }

    /// «Empezar de cero»: la sesión nueva vuelve a estar vacía. Antes de arrancar `claude`, la copia no existe aún.
    fn start_empty(&mut self) {
        // El modo se queda: es el de una sesión nueva o el que ha elegido el usuario. El modelo, si ya no es el de la base.
        if let Some((_, model)) = self.base_copy.take()
            && self.pending_model.as_deref() == Some(model.as_str())
        {
            self.pending_model = None;
            self.state.model.clear();
        }
        self.reload(None);
    }

    /// Vuelve a leer el historial de una sesión sin arrancar: el de `fork`, de la que será copia, o el suyo.
    fn reload(&mut self, fork: Option<String>) {
        self.view.clear();
        self.reader = None;
        let w = self.wake.clone();
        self.history = Some(chat::load_history(fork.clone().unwrap_or_else(|| self.state.session.clone()), move || w()));
        self.launch.fork = fork;
    }

    /// Entre la conversación y el cuadro de escribir: el aviso de la copia de la base y la ventana, si está abierta.
    pub(super) fn context_ui(&mut self, ui: &mut egui::Ui, (theme, pal, look): Parts, info: &ChatInfo, out: &mut Vec<ChatAction>) {
        let copy = self.base_copy.as_ref().filter(|_| !self.started).map(|b| b.0);
        if copy.is_none() && self.context_window.is_none() {
            return;
        }
        let model = self.cost_model(info);
        let id = egui::Id::unique(("chat-contexto", self.state.session.as_str()));
        let max_h = ui.available_height() * MAX_SHARE;
        egui::Panel::bottom(id).resizable(false).show_separator_line(false).frame(Frame::NONE.inner_margin(Margin::symmetric(S3 as i8, S1 as i8))).show(ui, |ui| {
            if let Some(tokens) = copy {
                let read = cost(&model, |p| crate::savings::read_cost(tokens, p)).map(|c| format!(" ({} por petición)", crate::savings::approx(c))).unwrap_or_default();
                let text = format!("Esta sesión nueva es una copia de la sesión base: lee sus {}k tokens de la caché{read}.", tokens / 1000);
                ui.horizontal_wrapped(|ui| {
                    ui.add(Label::new(RichText::new(text).size(SMALL).color(rgb(look.weak))).wrap());
                    if ui.link(RichText::new("empezar de cero").size(SMALL).color(rgb(look.accent))).clicked() {
                        self.start_empty();
                    }
                });
            }
            let Some(mut w) = self.context_window.take() else { return };
            if w.due(self.state.busy, ui.ctx()) {
                self.context_window = Some(w);
                self.ask_context(out);
                let Some(back) = self.context_window.take() else { return };
                w = back;
            }
            let extra = Extra { model: &model, warm: info.warm, can_relay: self.can_relay(), relay_tip: self.relay_tip(info), base: info.base_new };
            let click = w.ui(ui, (theme, pal, look), max_h, &extra);
            if let Some(Click::Toggle(name, on)) = &click {
                w.waiting = Some(name.clone());
                w.error = None;
                self.context_window = Some(w);
                self.ask(Ask::ServerToggled, serde_json::json!({"subtype": "mcp_toggle", "serverName": name, "enabled": on}), out);
                return;
            }
            // El relevo y «Compactar…» siguen en sus tarjetas, sobre el cuadro de escribir.
            match click {
                Some(Click::Close) => return,
                Some(Click::Relay) => return self.start_relay(&model),
                Some(Click::Compact) => return self.open_compact(),
                Some(Click::BaseAuto(on)) => out.push(ChatAction::BaseAuto(on)),
                Some(Click::Toggle(..)) | None => {}
            }
            self.context_window = Some(w);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane() -> ChatPane {
        let launch = Launch { program: "claude-falso".into(), account: None, scope: false, cwd: "/tmp".into(), agent: stats::Agent::Claude, fork: None, env: vec![], mode: "auto" };
        ChatPane::new("s1".into(), "Prueba".into(), launch, || {})
    }

    #[test]
    fn la_copia_de_la_base_se_lanza_con_su_modelo_y_se_puede_empezar_de_cero() {
        let mut p = pane();
        p.start_from_base("base-1".into(), "claude-opus-5-6", 90_000);
        assert_eq!(p.pending_mode.as_deref(), Some(p.launch.mode), "no hereda el modo de permisos de la base");
        assert_eq!((p.launch.fork.as_deref(), p.pending_model.as_deref()), (Some("base-1"), Some("claude-opus-5-6")));
        assert_eq!(p.state.session, "s1", "la sesión nueva conserva su id");
        assert!(p.engine.is_none(), "no arranca nada");
        p.input = "a medias".into();
        p.start_empty();
        assert_eq!((p.launch.fork.as_deref(), p.pending_model.as_deref(), &p.base_copy), (None, None, &None));
        assert_eq!((p.state.session.as_str(), p.input.as_str()), ("s1", "a medias"), "no pierde lo escrito");
    }

    #[test]
    fn empezar_de_cero_conserva_el_modo_y_el_modelo_que_eligio_el_usuario() {
        let mut p = pane();
        p.start_from_base("base-1".into(), "claude-opus-5-6", 90_000);
        p.set_mode("default");
        p.set_model("claude-haiku-5-5");
        p.start_empty();
        assert_eq!((p.pending_mode.as_deref(), p.state.mode.as_str()), (Some("default"), "default"), "no aprueba más de lo que pidió");
        assert_eq!((p.pending_model.as_deref(), p.state.model.as_str()), (Some("claude-haiku-5-5"), "claude-haiku-5-5"));
    }

    #[test]
    fn la_pastilla_abre_y_cierra_y_esc_tambien() {
        let mut p = pane();
        p.toggle_context();
        assert_eq!(p.ask_box.iter().map(|a| a.0.clone()).collect::<Vec<_>>(), [Ask::Servers, Ask::Context], "esperan al historial");
        p.toggle_context();
        assert!(p.context_window.is_none());
        p.toggle_context();
        assert!(!p.escape() && p.context_window.is_none());
    }
}
