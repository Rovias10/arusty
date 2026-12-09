//! Lógica del panel de chat, sin egui ni procesos: qué hacer con cada `Event` del motor y con cada mensaje que
//! escribe el usuario (cola, permisos, texto en curso, `/clear`). `chat_view` la pinta y ejecuta sus `Effect`.

use crate::chat::{Event, Permission};
use crate::conversation::Update;

/// Lo que se envía a Claude: texto, o bloques (imágenes, la salida de un `!-comando`).
#[derive(Clone, Debug, PartialEq)]
pub enum Outgoing {
    Text(String),
    #[allow(dead_code)] // adjuntos y `!-comando` (tareas 15 y 18 del plan del chat)
    Blocks(serde_json::Value),
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Mensajes para la lista (`ConversationView::push`).
    Show(Update),
    /// `/clear`: vaciar la lista.
    ClearView,
    /// El panel pasa a esta sesión.
    Linked(String),
    /// Claude pide permiso: estado «permiso» y notificación.
    Asked(Permission),
    /// Enviar al motor.
    Send(Outgoing),
    /// Cambió `draft`.
    Draft,
}

#[derive(Debug, Default)]
pub struct ChatState {
    pub session: String,
    pub model: String,
    pub mode: String,
    /// Órdenes `/` de `system/init`.
    pub commands: Vec<String>,
    /// Hay un turno en curso: lo que se escriba va a la cola.
    pub busy: bool,
    pub queue: Vec<Outgoing>,
    pub permission: Option<Permission>,
    /// Texto que el modelo está escribiendo.
    pub draft: String,
    /// El proceso salió: el final de su stderr.
    pub exited: Option<String>,
}

impl ChatState {
    pub fn new(session: String) -> ChatState {
        ChatState { session, ..Default::default() }
    }

    pub fn on_event(&mut self, e: Event) -> Vec<Effect> {
        let mut out = vec![];
        match e {
            Event::Init { session, model, mode, commands } => {
                if session != self.session {
                    self.session = session.clone();
                    out.push(Effect::Linked(session));
                }
                (self.model, self.mode, self.commands) = (model, mode, commands);
            }
            Event::Items(u) => {
                out.push(Effect::Show(u));
                self.clear_draft(&mut out);
            }
            Event::Delta(text) => {
                self.draft.push_str(&text);
                out.push(Effect::Draft);
            }
            Event::Permission(p) => {
                self.permission = Some(p.clone());
                out.push(Effect::Asked(p));
            }
            Event::TurnEnd { .. } => {
                // Un permiso pendiente se pierde con el turno (Esc): su petición ya no existe.
                (self.busy, self.permission) = (false, None);
                self.clear_draft(&mut out);
                if !self.queue.is_empty() {
                    let next = self.queue.remove(0);
                    out.push(self.send(next));
                }
            }
            Event::Reset => out.push(Effect::ClearView),
            Event::Mode(mode) => self.mode = mode,
            Event::Exited { stderr } => {
                self.exited = Some(stderr);
                (self.busy, self.permission) = (false, None);
                self.clear_draft(&mut out);
            }
            Event::Control { .. } | Event::Unsupported(_) => {}
        }
        out
    }

    fn clear_draft(&mut self, out: &mut Vec<Effect>) {
        if !self.draft.is_empty() {
            self.draft.clear();
            out.push(Effect::Draft);
        }
    }

    fn send(&mut self, o: Outgoing) -> Effect {
        (self.busy, self.exited) = (true, None);
        Effect::Send(o)
    }

    /// Texto del cuadro de escribir. Vacío o solo espacios: nada. Libre: `Send`. Trabajando: a la cola.
    /// Con cola y libre (el proceso salió con mensajes en cola), se envía el primero de la cola y el texto espera.
    pub fn submit(&mut self, text: &str) -> Option<Effect> {
        if text.trim().is_empty() {
            return None;
        }
        self.queue.push(Outgoing::Text(text.to_string()));
        if self.busy {
            return None;
        }
        let next = self.queue.remove(0);
        Some(self.send(next))
    }

    /// Quita el permiso pendiente y devuelve su id; `None` si no había.
    pub fn answered(&mut self) -> Option<String> {
        self.permission.take().map(|p| p.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Item;
    use serde_json::json;

    fn turn_end(error: bool) -> Event {
        Event::TurnEnd { error, reason: if error { "aborted_streaming".into() } else { "completed".into() }, cost_usd: 0.0 }
    }

    fn perm() -> Permission {
        Permission { id: "r1".into(), tool: "Write".into(), input: json!({}), description: None, suggestions: json!([]), tool_use_id: None }
    }

    #[test]
    fn no_envia_vacio() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.submit("  \n"), None);
        assert!(s.queue.is_empty() && !s.busy);
    }

    #[test]
    fn envia_si_esta_libre() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.submit("hola"), Some(Effect::Send(Outgoing::Text("hola".into()))));
        assert!(s.busy);
    }

    #[test]
    fn encola_si_trabaja() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        assert_eq!(s.submit("b"), None);
        assert_eq!(s.queue.len(), 1);
        assert!(s.on_event(turn_end(false)).contains(&Effect::Send(Outgoing::Text("b".into()))));
        assert!(s.queue.is_empty() && s.busy);
    }

    #[test]
    fn la_cola_sigue_tras_interrumpir() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.submit("b");
        assert!(s.on_event(turn_end(true)).contains(&Effect::Send(Outgoing::Text("b".into()))));
        assert!(s.queue.is_empty() && s.busy);
        assert!(!s.on_event(turn_end(false)).iter().any(|e| matches!(e, Effect::Send(_))));
        assert!(!s.busy);
    }

    #[test]
    fn delta_y_mensaje() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.on_event(Event::Delta("Ho".into())), [Effect::Draft]);
        s.on_event(Event::Delta("la".into()));
        assert_eq!(s.draft, "Hola");
        let u = Update { appended: vec![Item::Note { text: "Hola".into(), author: None, at_ms: 0 }], ..Default::default() };
        let effects = s.on_event(Event::Items(u));
        assert!(matches!(&effects[..], [Effect::Show(_), Effect::Draft]));
        assert!(s.draft.is_empty());
    }

    #[test]
    fn clear_cambia_de_sesion() {
        let mut s = ChatState::new("s1".into());
        assert_eq!(s.on_event(Event::Reset), [Effect::ClearView]);
        let init = Event::Init { session: "s2".into(), model: "m".into(), mode: "auto".into(), commands: vec!["clear".into()] };
        assert!(s.on_event(init).contains(&Effect::Linked("s2".into())));
        assert_eq!((s.session.as_str(), s.model.as_str(), s.mode.as_str()), ("s2", "m", "auto"));
        assert_eq!(s.commands, ["clear"]);
        let again = Event::Init { session: "s2".into(), model: "m".into(), mode: "auto".into(), commands: vec![] };
        assert!(!s.on_event(again).iter().any(|e| matches!(e, Effect::Linked(_))), "la misma sesión no se vuelve a enlazar");
    }

    #[test]
    fn permiso_y_respuesta() {
        let mut s = ChatState::new("s".into());
        assert_eq!(s.on_event(Event::Permission(perm())), [Effect::Asked(perm())]);
        assert_eq!(s.answered(), Some("r1".into()));
        assert_eq!(s.answered(), None);
    }

    #[test]
    fn el_fin_del_turno_quita_el_permiso() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.on_event(Event::Permission(perm()));
        s.on_event(turn_end(true));
        assert!(s.permission.is_none(), "tras Esc la tarjeta no puede seguir");
    }

    #[test]
    fn modo_nuevo() {
        let mut s = ChatState::new("s".into());
        assert!(s.on_event(Event::Mode("plan".into())).is_empty());
        assert_eq!(s.mode, "plan");
    }

    #[test]
    fn sale_el_proceso_y_avisa() {
        let mut s = ChatState::new("s".into());
        s.submit("a");
        s.on_event(Event::Permission(perm()));
        s.on_event(Event::Exited { stderr: "x".into() });
        assert!(!s.busy && s.permission.is_none());
        assert_eq!(s.exited.as_deref(), Some("x"));
        assert_eq!(s.submit("otra"), Some(Effect::Send(Outgoing::Text("otra".into()))), "tras salir se puede volver a enviar");
        assert_eq!(s.exited, None);
    }
}
