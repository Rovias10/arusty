//! Pestañas como árbol binario de paneles. Solo geometría: no sabe nada de PTY ni de egui.

use serde::{Deserialize, Serialize};

pub type PaneId = u64;

/// `Vertical`: separador vertical, paneles lado a lado. `Horizontal`: uno encima de otro.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Dir {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    /// Las dos mitades de una división con proporción `ratio` para el primer hijo.
    fn split(&self, dir: Dir, ratio: f32) -> (Rect, Rect) {
        match dir {
            Dir::Vertical => {
                let w = self.w * ratio;
                (Rect { w, ..*self }, Rect { x: self.x + w, w: self.w - w, ..*self })
            }
            Dir::Horizontal => {
                let h = self.h * ratio;
                (Rect { h, ..*self }, Rect { y: self.y + h, h: self.h - h, ..*self })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Node {
    Leaf(PaneId),
    Split { dir: Dir, ratio: f32, a: Box<Node>, b: Box<Node> },
}

impl Node {
    fn leaves(&self, out: &mut Vec<PaneId>) {
        match self {
            Node::Leaf(p) => out.push(*p),
            Node::Split { a, b, .. } => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }

    fn first_leaf(&self) -> PaneId {
        match self {
            Node::Leaf(p) => *p,
            Node::Split { a, .. } => a.first_leaf(),
        }
    }

    fn rects(&self, area: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            Node::Leaf(p) => out.push((*p, area)),
            Node::Split { dir, ratio, a, b } => {
                let (ra, rb) = area.split(*dir, *ratio);
                a.rects(ra, out);
                b.rects(rb, out);
            }
        }
    }

    /// Quita la hoja `pane` sustituyendo su división por el hermano. Devuelve el primer panel del hermano.
    fn remove(&mut self, pane: PaneId) -> Option<PaneId> {
        let Node::Split { a, b, .. } = self else { return None };
        let sibling = match (&**a, &**b) {
            (Node::Leaf(p), _) if *p == pane => std::mem::replace(&mut **b, Node::Leaf(0)),
            (_, Node::Leaf(p)) if *p == pane => std::mem::replace(&mut **a, Node::Leaf(0)),
            _ => return a.remove(pane).or_else(|| b.remove(pane)),
        };
        let first = sibling.first_leaf();
        *self = sibling;
        Some(first)
    }

    /// Sustituye cada hoja, de izquierda a derecha, por el siguiente valor de `new`; una hoja con `None` se quita y su
    /// hermano ocupa su sitio. `None`: no queda ninguna. Cada proporción queda en 0,1–0,9 (0,5 si no es finita): el
    /// árbol puede venir de un JSON guardado.
    fn remap(self, new: &mut impl Iterator<Item = Option<PaneId>>) -> Option<Node> {
        match self {
            Node::Leaf(_) => new.next().flatten().map(Node::Leaf),
            Node::Split { dir, ratio, a, b } => match (a.remap(new), b.remap(new)) {
                (Some(a), Some(b)) => {
                    let ratio = if ratio.is_finite() { ratio.clamp(0.1, 0.9) } else { 0.5 };
                    Some(Node::Split { dir, ratio, a: Box::new(a), b: Box::new(b) })
                }
                (a, b) => a.or(b),
            },
        }
    }

    /// Ajusta la división cuyo separador pasa a menos de `GRAB_PX` de `from` para llevarlo a `to`.
    fn drag(&mut self, area: Rect, from: (f32, f32), to: (f32, f32)) -> bool {
        const GRAB_PX: f32 = 4.0;
        let Node::Split { dir, ratio, a, b } = self else { return false };
        let (ra, rb) = area.split(*dir, *ratio);
        let inside = from.0 >= area.x && from.0 <= area.x + area.w && from.1 >= area.y && from.1 <= area.y + area.h;
        let (edge, pos, start, len) = match dir {
            Dir::Vertical => (ra.x + ra.w, from.0, area.x, area.w),
            Dir::Horizontal => (ra.y + ra.h, from.1, area.y, area.h),
        };
        if inside && (pos - edge).abs() <= GRAB_PX {
            let target = if *dir == Dir::Vertical { to.0 } else { to.1 };
            *ratio = ((target - start) / len).clamp(0.1, 0.9);
            return true;
        }
        a.drag(ra, from, to) || b.drag(rb, from, to)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    root: Node,
    pub focus: PaneId,
    /// El panel con foco ocupa toda la pestaña; el árbol no cambia. No se guarda: una pestaña restaurada arranca sin maximizar.
    #[serde(skip)]
    zoomed: bool,
    /// Entorno (`entornos.toml`) con el que arrancan los procesos nuevos de esta pestaña. Falta en los estados de antes.
    #[serde(default)]
    pub env: Option<String>,
}

impl Tab {
    pub fn new(pane: PaneId) -> Tab {
        Tab { root: Node::Leaf(pane), focus: pane, zoomed: false, env: None }
    }

    pub fn panes(&self) -> Vec<PaneId> {
        let mut v = vec![];
        self.root.leaves(&mut v);
        v
    }

    pub fn rects(&self, area: Rect) -> Vec<(PaneId, Rect)> {
        if self.zoomed {
            return vec![(self.focus, area)];
        }
        let mut v = vec![];
        self.root.rects(area, &mut v);
        v
    }

    /// Maximiza el panel con foco, o restaura el árbol si ya lo estaba. Con un solo panel no hace nada.
    pub fn toggle_zoom(&mut self) {
        self.zoomed = !self.zoomed && self.panes().len() > 1;
    }

    /// Paneles de la pestaña que no se ven por el maximizado.
    pub fn hidden(&self) -> usize {
        if self.zoomed { self.panes().len() - 1 } else { 0 }
    }

    /// Divide el panel con foco al 50 %. El panel nuevo va a la derecha o debajo y recibe el foco.
    pub fn split(&mut self, dir: Dir, new: PaneId) {
        self.zoomed = false;
        fn go(node: &mut Node, target: PaneId, dir: Dir, new: PaneId) -> bool {
            match node {
                Node::Leaf(p) if *p == target => {
                    *node = Node::Split { dir, ratio: 0.5, a: Box::new(Node::Leaf(target)), b: Box::new(Node::Leaf(new)) };
                    true
                }
                Node::Leaf(_) => false,
                Node::Split { a, b, .. } => go(a, target, dir, new) || go(b, target, dir, new),
            }
        }
        if go(&mut self.root, self.focus, dir, new) {
            self.focus = new;
        }
    }

    /// Quita el panel. Devuelve `true` si la pestaña se queda vacía.
    pub fn close(&mut self, pane: PaneId) -> bool {
        self.zoomed = false;
        if matches!(self.root, Node::Leaf(p) if p == pane) {
            return true;
        }
        if let Some(sibling) = self.root.remove(pane)
            && self.focus == pane
        {
            self.focus = sibling;
        }
        false
    }

    /// Cambia cada panel por `f(panel)`. Un panel con `None` se quita como en `close`. El foco sigue a su panel; si
    /// se quita, pasa al siguiente panel que queda (o al anterior). Devuelve `true` si la pestaña queda vacía.
    pub fn remap(&mut self, f: impl FnMut(PaneId) -> Option<PaneId>) -> bool {
        let old = self.panes();
        let mapped: Vec<Option<PaneId>> = old.iter().copied().map(f).collect();
        let Some(root) = self.root.clone().remap(&mut mapped.iter().copied()) else { return true };
        let at = old.iter().position(|p| *p == self.focus).unwrap_or(0);
        if mapped.iter().any(Option::is_none) {
            self.zoomed = false;
        }
        let near = mapped[at..].iter().chain(mapped[..at].iter().rev()).flatten().next();
        self.focus = mapped[at].or(near.copied()).unwrap_or(self.focus);
        self.root = root;
        false
    }

    /// Mueve el foco al panel más cercano en la dirección `(dx, dy)`. Si no hay ninguno, no cambia.
    pub fn focus_towards(&mut self, area: Rect, dx: i32, dy: i32) {
        let rects = self.rects(area);
        let Some((cx, cy)) = rects.iter().find(|(p, _)| *p == self.focus).map(|(_, r)| r.center()) else { return };
        let best = rects
            .iter()
            .filter(|(p, _)| *p != self.focus)
            .filter_map(|(p, r)| {
                let (x, y) = r.center();
                let (along, across) = if dx != 0 { ((x - cx) * dx as f32, (y - cy).abs()) } else { ((y - cy) * dy as f32, (x - cx).abs()) };
                (along > 0.5).then_some((*p, along + across * 2.0))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((p, _)) = best {
            self.focus = p;
        }
    }

    /// Arrastra el separador que está bajo `from` hasta `to`. Devuelve `false` si no había separador.
    pub fn drag_separator(&mut self, area: Rect, from: (f32, f32), to: (f32, f32)) -> bool {
        !self.zoomed && self.root.drag(area, from, to)
    }
}

/// Paneles de todas las pestañas sin repetir: primero el que tiene el foco en la pestaña `active`; después,
/// pestaña por pestaña, en el orden de `Tab::panes`.
pub fn pane_order(tabs: &[Tab], active: usize) -> Vec<PaneId> {
    let mut order: Vec<PaneId> = tabs.get(active).map(|t| t.focus).into_iter().collect();
    for p in tabs.iter().flat_map(Tab::panes) {
        if !order.contains(&p) {
            order.push(p);
        }
    }
    order
}

/// Columnas y filas que caben en `rect`. Nunca menos de 2 × 1, para que el PTY no reciba un tamaño nulo.
pub fn cells(rect: Rect, cell_w: f32, cell_h: f32) -> (u16, u16) {
    let cols = (rect.w / cell_w).floor().clamp(2.0, u16::MAX as f32) as u16;
    let rows = (rect.h / cell_h).floor().clamp(1.0, u16::MAX as f32) as u16;
    (cols, rows)
}

/// Mueve la pestaña `from` a la posición `to` y devuelve el índice nuevo de la pestaña que era `active`.
/// Con `from` o `to` fuera de rango no hace nada.
pub fn move_tab(tabs: &mut Vec<Tab>, active: usize, from: usize, to: usize) -> usize {
    if from >= tabs.len() || to >= tabs.len() {
        return active;
    }
    let tab = tabs.remove(from);
    tabs.insert(to, tab);
    if active == from {
        return to;
    }
    // Las demás pestañas se desplazan: una menos si salió de su izquierda, una más si entró a su izquierda.
    let a = if from < active { active - 1 } else { active };
    if to <= a { a + 1 } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };

    #[test]
    fn mover_pestanas() {
        let mk = || vec![Tab::new(1), Tab::new(2), Tab::new(3)];
        let ids = |t: &Vec<Tab>| t.iter().map(|t| t.focus).collect::<Vec<_>>();
        let mut t = mk();
        assert_eq!(move_tab(&mut t, 0, 0, 2), 2, "la activa se movió con su pestaña");
        assert_eq!(ids(&t), [2, 3, 1]);
        let mut t = mk();
        assert_eq!(move_tab(&mut t, 1, 0, 2), 0, "la activa (2) se desplaza a la izquierda");
        let mut t = mk();
        assert_eq!(move_tab(&mut t, 2, 2, 0), 0);
        assert_eq!(ids(&t), [3, 1, 2]);
        let mut t = mk();
        assert_eq!(move_tab(&mut t, 1, 1, 1), 1);
        assert_eq!(move_tab(&mut t, 1, 0, 9), 1, "fuera de rango no hace nada");
        assert_eq!(ids(&t), [1, 2, 3]);
    }

    #[test]
    fn maximizar_y_restaurar() {
        let mut t = Tab::new(1);
        t.toggle_zoom();
        assert_eq!(t.hidden(), 0, "con un solo panel no se maximiza");
        t.split(Dir::Vertical, 2);
        t.split(Dir::Horizontal, 3);
        t.toggle_zoom();
        assert_eq!(t.rects(AREA), [(3, AREA)]);
        assert_eq!(t.hidden(), 2);
        assert!(!t.drag_separator(AREA, (501.0, 300.0), (700.0, 300.0)));
        t.focus = 1;
        assert_eq!(t.rects(AREA), [(1, AREA)], "el foco manda sobre qué panel se ve");
        t.toggle_zoom();
        assert_eq!(t.rects(AREA).len(), 3);
        t.toggle_zoom();
        t.split(Dir::Vertical, 4);
        assert_eq!(t.hidden(), 0, "dividir quita el maximizado");
        t.toggle_zoom();
        assert!(!t.close(4));
        assert_eq!(t.hidden(), 0, "cerrar un panel quita el maximizado");
    }

    #[test]
    fn dividir_y_cerrar() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2);
        assert_eq!(t.focus, 2);
        t.split(Dir::Horizontal, 3);
        assert_eq!(t.panes(), [1, 2, 3]);
        assert!(!t.close(2));
        assert_eq!(t.panes(), [1, 3]);
        assert_eq!(t.focus, 3, "el foco pasa al hermano del panel cerrado");
    }

    #[test]
    fn orden_de_paneles_con_foco_primero() {
        let mut t0 = Tab::new(1);
        t0.split(Dir::Vertical, 2); // foco en 2
        let t1 = Tab::new(3);
        let tabs = [t0, t1];
        assert_eq!(pane_order(&tabs, 1), [3, 1, 2]);
        assert_eq!(pane_order(&tabs, 0), [2, 1, 3]);
    }

    #[test]
    fn cerrar_ultimo_vacia_pestana() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2);
        assert!(!t.close(1));
        assert_eq!(t.focus, 2);
        assert!(t.close(2));
    }

    #[test]
    fn rects_cubren_area() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2);
        t.split(Dir::Horizontal, 3);
        let r = t.rects(AREA);
        assert_eq!(r.len(), 3);
        let total: f32 = r.iter().map(|(_, r)| r.w * r.h).sum();
        assert!((total - AREA.w * AREA.h).abs() < 1.0);
        assert_eq!(r[0], (1, Rect { x: 0.0, y: 0.0, w: 500.0, h: 600.0 }));
        assert_eq!(r[2], (3, Rect { x: 500.0, y: 300.0, w: 500.0, h: 300.0 }));
    }

    #[test]
    fn foco_por_direccion() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2); // 1 | 2
        t.split(Dir::Horizontal, 3); // 2 encima de 3
        t.focus_towards(AREA, -1, 0);
        assert_eq!(t.focus, 1);
        t.focus_towards(AREA, -1, 0);
        assert_eq!(t.focus, 1, "sin panel a la izquierda, el foco no cambia");
        t.focus_towards(AREA, 1, 0);
        assert!(t.focus == 2 || t.focus == 3);
        t.focus = 2;
        t.focus_towards(AREA, 0, 1);
        assert_eq!(t.focus, 3);
    }

    #[test]
    fn arrastrar_separador() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2);
        assert!(t.drag_separator(AREA, (501.0, 300.0), (700.0, 300.0)));
        assert_eq!(t.rects(AREA)[0].1.w, 700.0);
        assert!(t.drag_separator(AREA, (700.0, 10.0), (990.0, 10.0)));
        assert_eq!(t.rects(AREA)[0].1.w, 900.0, "la proporción se limita a 0.9");
        assert!(!t.drag_separator(AREA, (100.0, 100.0), (200.0, 100.0)), "lejos de un separador no hace nada");
    }

    #[test]
    fn panel_diminuto_minimo_2x1() {
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 40.0 };
        let mut t = Tab::new(0);
        for i in 1..=8 {
            t.split(if i % 2 == 0 { Dir::Vertical } else { Dir::Horizontal }, i);
        }
        for (_, r) in t.rects(area) {
            let (c, l) = cells(r, 8.0, 16.0);
            assert!(c >= 2 && l >= 1, "{c}x{l}");
        }
        assert_eq!(cells(Rect { x: 0.0, y: 0.0, w: 800.0, h: 320.0 }, 8.0, 16.0), (100, 20));
    }

    #[test]
    fn renumerar_paneles() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2);
        t.split(Dir::Horizontal, 3);
        assert!(!t.remap(|p| (p != 2).then_some(p + 10)));
        assert_eq!(t.panes(), [11, 13]);
        assert_eq!(t.focus, 13);
        assert!(t.remap(|_| None), "sin paneles la pestaña queda vacía");
        let mut bad = Tab::new(1);
        bad.split(Dir::Vertical, 2);
        if let Node::Split { ratio, .. } = &mut bad.root {
            *ratio = f32::INFINITY;
        }
        bad.focus = 99;
        assert!(!bad.remap(Some));
        assert_eq!(bad.rects(AREA)[0].1.w, 500.0, "una proporción no finita vuelve a 0,5");
        assert_eq!(bad.focus, 1, "un foco que no es hoja pasa al primer panel");
        if let Node::Split { ratio, .. } = &mut bad.root {
            *ratio = -3.0;
        }
        bad.remap(Some);
        assert_eq!(bad.rects(AREA)[0].1.w, 100.0, "la proporción se limita a 0,1");
    }
}
