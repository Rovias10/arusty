//! Mensajes propuestos a un panel, o chats nuevos, que esperan un clic del usuario («Enviar», «Escribir», «Abrir» o
//! «Descartar»). Los crean las reglas (`rules.rs`) y la API local (`ctl.rs`: `enviar` y `abrir_chat`). Módulo puro,
//! sin egui: las tarjetas las pintan `chat_view::proposal_card`, `App::proposal_bar` y `App::proposal_area`.

use crate::ctl::Reply;
use crate::layout::PaneId;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Como mucho estas propuestas pendientes en total; la siguiente de una regla descarta la más antigua y la de la API
/// se rechaza.
pub const MAX: usize = 10;
/// Una propuesta de la API se quita a este tiempo de llegar. Es algo menos que `ctl::CONFIRM_TIMEOUT`, lo que espera
/// el hilo de la conexión: un clic justo antes del final no envía un mensaje que la conexión ya dio por perdido.
pub const TTL: Duration = Duration::from_secs(crate::ctl::CONFIRM_TIMEOUT.as_secs() - 5);

/// Chat que pide abrir `abrir_chat` (ya validado por `ctl::parse_op`).
#[derive(Clone, Debug, PartialEq)]
pub struct NewChat {
    pub dir: PathBuf,
    pub account: Option<u32>,
    pub model: Option<String>,
    /// Primer mensaje, ya con la línea «Mensaje de <origen>, vía Arusty:».
    pub message: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Proposal {
    /// Quién propone, tal como lo enseña la tarjeta: «Regla «Revisor al acabar»».
    pub origin: String,
    /// Panel de destino. Las reglas siempre dan `Some`.
    pub pane: Option<PaneId>,
    /// Texto entero que se envía, ya con la línea que dice de dónde viene.
    pub text: String,
    /// Disparos que se juntaron en esta propuesta.
    pub count: u32,
    /// Cuándo se pintó por primera vez: los botones esperan `chat_state::CARD_KEYS_DELAY` desde ahí.
    pub shown_at: Option<Instant>,
    /// `abrir_chat`: el chat que se abre con «Abrir» (`pane` es `None`).
    pub new_chat: Option<NewChat>,
    /// API local: por dónde va la respuesta a la conexión que espera, y cuándo caduca (`TTL`). Las reglas, `None`.
    pub reply: Option<(mpsc::Sender<Reply>, Instant)>,
}

impl Proposal {
    /// Propuesta de una regla: sin respuesta que esperar.
    pub fn new(origin: String, pane: Option<PaneId>, text: String) -> Proposal {
        Proposal { origin, pane, text, count: 1, shown_at: None, new_chat: None, reply: None }
    }

    /// Contesta a la conexión de la API que espera, si la hay. Sin respuesta (propuesta quitada sin contestar), la
    /// conexión recibe `ctl::NO_ANSWER` al soltarse el `Sender`.
    pub fn answer(&self, r: Reply) {
        if let Some((tx, _)) = &self.reply {
            let _ = tx.send(r);
        }
    }
}

/// Propuestas pendientes, de la más antigua a la más reciente.
#[derive(Default)]
pub struct Proposals {
    list: Vec<Proposal>,
}

impl Proposals {
    /// Añade `p`. Si ya hay una del mismo origen para el mismo panel, no crea otra: sube su `count` y conserva su
    /// texto (el que el usuario quizá está leyendo). Si pasa de `MAX`, quita la más antigua y la devuelve.
    pub fn push(&mut self, p: Proposal) -> Option<Proposal> {
        if let Some(old) = self.list.iter_mut().find(|o| o.origin == p.origin && o.pane == p.pane) {
            old.count += p.count.max(1);
            return None;
        }
        self.list.push(p);
        (self.list.len() > MAX).then(|| self.list.remove(0))
    }

    /// La más antigua para `pane`: la que se enseña.
    pub fn first_for(&mut self, pane: Option<PaneId>) -> Option<&mut Proposal> {
        self.list.iter_mut().find(|p| p.pane == pane)
    }

    /// Cuántas hay para `pane` («1 de 3»).
    pub fn count_for(&self, pane: Option<PaneId>) -> usize {
        self.list.iter().filter(|p| p.pane == pane).count()
    }

    /// Quita la que se enseña en `pane` (la más antigua) y la devuelve.
    pub fn take(&mut self, pane: Option<PaneId>) -> Option<Proposal> {
        let i = self.list.iter().position(|p| p.pane == pane)?;
        Some(self.list.remove(i))
    }

    /// Quita las de un panel que se cierra.
    pub fn drop_pane(&mut self, pane: PaneId) {
        self.list.retain(|p| p.pane != Some(pane));
    }

    /// ¿Hay una pendiente de `origin`? La API admite una por origen.
    pub fn has_origin(&self, origin: &str) -> bool {
        self.list.iter().any(|p| p.origin == origin)
    }

    /// Quita las de la API que pasaron su `TTL` y las devuelve: su conexión recibe `ctl::NO_ANSWER`.
    pub fn expire(&mut self, now: Instant) -> Vec<Proposal> {
        let (old, keep) = std::mem::take(&mut self.list).into_iter().partition(|p| p.reply.as_ref().is_some_and(|(_, at)| now.saturating_duration_since(*at) >= TTL));
        self.list = keep;
        old
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(origin: &str, pane: PaneId, text: &str) -> Proposal {
        Proposal::new(origin.into(), Some(pane), text.into())
    }

    #[test]
    fn un_segundo_disparo_sube_el_contador_y_no_cambia_el_texto() {
        let mut ps = Proposals::default();
        assert!(ps.push(p("Regla «A»", 1, "primero")).is_none());
        assert!(ps.push(p("Regla «A»", 1, "segundo")).is_none());
        assert_eq!(ps.len(), 1);
        let first = ps.first_for(Some(1)).unwrap();
        assert_eq!((first.count, first.text.as_str()), (2, "primero"));
        ps.push(p("Regla «A»", 2, "a otro panel"));
        ps.push(p("Regla «B»", 1, "otra regla"));
        assert_eq!((ps.len(), ps.count_for(Some(1)), ps.count_for(Some(2))), (3, 2, 1));
    }

    #[test]
    fn la_undecima_descarta_la_mas_antigua() {
        let mut ps = Proposals::default();
        for i in 0..MAX {
            assert!(ps.push(p(&format!("Regla «{i}»"), 1, "x")).is_none());
        }
        let dropped = ps.push(p("Regla «nueva»", 2, "x")).expect("pasa del tope");
        assert_eq!(dropped.origin, "Regla «0»");
        assert_eq!(ps.len(), MAX);
        assert_eq!(ps.first_for(Some(1)).unwrap().origin, "Regla «1»");
    }

    #[test]
    fn se_ve_la_mas_antigua_y_al_cerrar_el_panel_se_quitan() {
        let mut ps = Proposals::default();
        ps.push(p("Regla «A»", 1, "a"));
        ps.push(p("Regla «B»", 1, "b"));
        ps.push(p("Regla «C»", 2, "c"));
        ps.first_for(Some(1)).unwrap().shown_at = Some(Instant::now());
        assert_eq!(ps.take(Some(1)).map(|p| p.text), Some("a".into()));
        assert_eq!(ps.first_for(Some(1)).map(|p| (p.text.clone(), p.shown_at)), Some(("b".into(), None)), "la siguiente aún no se ha visto");
        ps.drop_pane(1);
        assert_eq!((ps.len(), ps.count_for(Some(1))), (1, 0));
        assert!(ps.take(None).is_none());
    }

    #[test]
    fn la_de_la_api_caduca_sin_respuesta_y_una_por_origen() {
        let mut ps = Proposals::default();
        let (tx, rx) = mpsc::channel();
        let t0 = Instant::now();
        let api = Proposal { reply: Some((tx, t0)), ..p("la sesión «x»", 1, "hola") };
        ps.push(api);
        ps.push(p("Regla «A»", 1, "a"));
        assert!(ps.has_origin("la sesión «x»") && !ps.has_origin("la sesión «y»"));
        assert!(ps.expire(t0 + TTL - Duration::from_secs(1)).is_empty());
        let gone = ps.expire(t0 + TTL);
        assert_eq!((gone.len(), ps.len()), (1, 1), "caduca la de la API; la de la regla sigue");
        drop(gone);
        assert!(rx.recv().is_err(), "soltar la propuesta deja la conexión sin respuesta (NO_ANSWER)");
        let (tx, rx) = mpsc::channel();
        Proposal { reply: Some((tx, t0)), ..p("o", 2, "t") }.answer(Reply::bad(crate::ctl::REJECTED));
        assert_eq!(rx.recv().unwrap().error.as_deref(), Some(crate::ctl::REJECTED));
    }
}
