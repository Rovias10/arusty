//! Mensajes propuestos a un panel que esperan un clic del usuario («Enviar», «Escribir» o «Descartar»). Los crean
//! las reglas (`rules.rs`). Módulo puro, sin egui: la tarjeta la pintan `chat_view` y `App::proposal_bar`.

use crate::layout::PaneId;
use std::time::Instant;

/// Como mucho estas propuestas pendientes en total; la siguiente descarta la más antigua.
pub const MAX: usize = 10;

#[derive(Clone, Debug, PartialEq)]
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
        Proposal { origin: origin.into(), pane: Some(pane), text: text.into(), count: 1, shown_at: None }
    }

    #[test]
    fn un_segundo_disparo_sube_el_contador_y_no_cambia_el_texto() {
        let mut ps = Proposals::default();
        assert_eq!(ps.push(p("Regla «A»", 1, "primero")), None);
        assert_eq!(ps.push(p("Regla «A»", 1, "segundo")), None);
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
            assert_eq!(ps.push(p(&format!("Regla «{i}»"), 1, "x")), None);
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
        assert_eq!(ps.take(None), None);
    }
}
