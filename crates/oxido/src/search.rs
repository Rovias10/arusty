//! Búsqueda en el historial de un panel (`Ctrl+Shift+F`): expresión regular de `alacritty_terminal`
//! sobre toda la pantalla y el historial, con las coincidencias visibles para resaltarlas.

use crate::layout::PaneId;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};

/// Identificador del campo de texto de la barra en la memoria de egui.
pub fn focus_id() -> egui::Id {
    egui::Id::unique("busqueda")
}

/// Tramo de una fila: `(fila de la pantalla, primera columna, última columna)`.
pub type Span = (u16, u16, u16);

/// Reescribe `^` y `$` de la expresión para que casen por filas en la rejilla. Alacritty los trata mal:
/// un `^` inicial solo casa en la primera fila de la búsqueda (la expresión queda anclada al principio
/// del texto), y la rejilla rellena el final de cada fila con espacios que no recorta, así que `7$` nunca
/// casaría con una fila que acaba en «7». `^` pasa a `(?:^|\n)` (ninguna celda contiene `\n`, pero la
/// alternativa evita el anclaje) y `$` a `[ ]*$`. Respeta `\^`, `\$` y las clases `[…]`.
fn anchors(query: &str) -> String {
    let (mut out, mut chars, mut class) = (String::new(), query.chars(), false);
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                out.extend(chars.next());
                continue;
            }
            '[' => class = true,
            ']' => class = false,
            '^' if !class => {
                out.push_str(r"(?:^|\n)");
                continue;
            }
            '$' if !class => out.push_str("[ ]*"),
            _ => {}
        }
        out.push(c);
    }
    out
}

/// Filas que se buscan de una vez al subir por el historial.
const WINDOW: i32 = 64;

/// Última coincidencia que empieza antes de `before` (sin `before`, la última del historial). Busca por
/// ventanas de `WINDOW` filas que suben desde ahí y se para en la primera que tiene alguna.
/// ponytail: una coincidencia de filas partidas que cruza el borde de una ventana puede salir cortada.
fn last_before<T>(term: &Term<T>, regex: &mut RegexSearch, before: Option<Point>) -> Option<Match> {
    let (top, last) = (term.topmost_line(), term.last_column());
    let mut bottom = before.map_or(term.bottommost_line(), |p| p.line);
    loop {
        let first = Line((bottom.0 - WINDOW + 1).max(top.0));
        let window = RegexIter::new(Point::new(first, Column(0)), Point::new(bottom, last), Direction::Right, term, regex);
        if let Some(m) = window.filter(|m| before.is_none_or(|b| *m.start() < b)).last() {
            return Some(m);
        }
        if first <= top {
            return None;
        }
        bottom = first - 1;
    }
}

pub struct Search {
    pub pane: PaneId,
    pub query: String,
    /// La expresión no compila.
    pub error: bool,
    /// La barra pide el foco en el próximo frame (al abrirla y al volver a pulsar `Ctrl+Shift+F`).
    pub want_focus: bool,
    regex: Option<RegexSearch>,
    current: Option<Match>,
}

impl Search {
    pub fn new(pane: PaneId) -> Search {
        Search { pane, query: String::new(), error: false, want_focus: true, regex: None, current: None }
    }

    /// Hay una coincidencia actual.
    pub fn found(&self) -> bool {
        self.current.is_some()
    }

    /// Compila `query` y salta a la coincidencia más reciente (la más cercana al final de la pantalla).
    pub fn set_query<T: EventListener>(&mut self, term: &mut Term<T>, query: &str) {
        self.current = None;
        self.error = false;
        self.regex = None;
        if query.is_empty() {
            return;
        }
        match RegexSearch::new(&anchors(query)) {
            Ok(r) => self.regex = Some(r),
            Err(_) => {
                self.error = true;
                return;
            }
        }
        self.jump(term, None, true);
    }

    /// Salta a la coincidencia anterior (`older`: más arriba) o a la siguiente (más abajo).
    pub fn step<T: EventListener>(&mut self, term: &mut Term<T>, older: bool) {
        let from = self.current.clone();
        self.jump(term, from, older);
    }

    /// Lleva la vista a la coincidencia anterior (`older`) o siguiente a `from`; sin `from`, a la última
    /// del historial. Da la vuelta al llegar a un extremo.
    ///
    /// Solo busca hacia abajo con `RegexIter`, no con `search_next` hacia arriba: la búsqueda hacia la
    /// izquierda de alacritty no casa con `$` y devuelve rangos distintos de `RegexIter` (la actual no se
    /// reconocería al resaltar). El coste depende de la distancia a la coincidencia, no del historial.
    fn jump<T: EventListener>(&mut self, term: &mut Term<T>, from: Option<Match>, older: bool) {
        let Some(regex) = self.regex.as_mut() else { return };
        let end = Point::new(term.bottommost_line(), term.last_column());
        let found = match from {
            None => last_before(term, regex, None),
            Some(f) if older => last_before(term, regex, Some(*f.start())).or_else(|| last_before(term, regex, None)),
            Some(f) => {
                let after = (*f.end() < end).then(|| f.end().add(term, Boundary::None, 1));
                after.and_then(|p| RegexIter::new(p, end, Direction::Right, term, regex).next()).or_else(|| {
                    RegexIter::new(Point::new(term.topmost_line(), Column(0)), end, Direction::Right, term, regex).next()
                })
            }
        };
        self.current = found;
        if let Some(m) = &self.current {
            term.scroll_to_point(*m.start());
        }
    }

    /// Tramos de las coincidencias de las filas visibles y el de la actual. Una coincidencia que cruza
    /// filas da un tramo por fila; de la actual se devuelve el primero visible.
    pub fn visible<T>(&mut self, term: &Term<T>) -> (Vec<Span>, Option<Span>) {
        let Some(regex) = self.regex.as_mut() else { return (vec![], None) };
        let offset = term.grid().display_offset() as i32;
        let (top, bottom) = (Line(-offset), Line(term.screen_lines() as i32 - 1 - offset));
        let last = term.last_column();
        let (mut all, mut current) = (vec![], None);
        for m in RegexIter::new(Point::new(top, Column(0)), Point::new(bottom, last), Direction::Right, term, regex) {
            let (start, end) = (*m.start(), *m.end());
            let is_current = self.current.as_ref() == Some(&m);
            for line in start.line.0.max(top.0)..=end.line.0.min(bottom.0) {
                let first = if line == start.line.0 { start.column } else { Column(0) };
                let mut to = if line == end.line.0 { end.column } else { last };
                // El final de la expresión puede haberse llevado los espacios de relleno de la fila.
                while to > first && term.grid()[Line(line)][to].c == ' ' {
                    to.0 -= 1;
                }
                let span = ((line + offset) as u16, first.0 as u16, to.0 as u16);
                if is_current && current.is_none() {
                    current = Some(span);
                }
                all.push(span);
            }
        }
        (all, current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    fn term_con_lineas(n: usize) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(80, 10), VoidListener);
        let mut p: Processor<StdSyncHandler> = Processor::new();
        for i in 0..n {
            p.advance(&mut term, format!("línea {i}\r\n").as_bytes());
        }
        term
    }

    /// Texto de la fila donde empieza la coincidencia actual, sin espacios finales.
    fn linea_actual(term: &Term<VoidListener>, s: &Search) -> String {
        let line = s.current.as_ref().expect("hay coincidencia").start().line;
        (0..term.columns()).map(|c| term.grid()[line][Column(c)].c).collect::<String>().trim_end().to_string()
    }

    #[test]
    fn busca_desde_abajo_y_salta() {
        let mut term = term_con_lineas(500);
        let mut s = Search::new(1);
        s.set_query(&mut term, "línea 4[0-9]{2}");
        assert!(!s.error);
        assert_eq!(linea_actual(&term, &s), "línea 499", "la primera es la más reciente");
        s.step(&mut term, true);
        assert_eq!(linea_actual(&term, &s), "línea 498");
        s.step(&mut term, false);
        assert_eq!(linea_actual(&term, &s), "línea 499");
    }

    #[test]
    fn salta_al_historial_y_resalta_lo_visible() {
        let mut term = term_con_lineas(500);
        let mut s = Search::new(1);
        s.set_query(&mut term, "línea 7$");
        assert!(term.grid().display_offset() > 0, "la vista sube hasta la coincidencia");
        let (all, current) = s.visible(&term);
        assert_eq!(all.len(), 1);
        assert_eq!(current, all.first().copied());
    }

    #[test]
    fn anclas_casan_por_filas() {
        assert_eq!(anchors(r"^a$ \$ [^$] b$"), r"(?:^|\n)a[ ]*$ \$ [^$] b[ ]*$");
        let mut term = term_con_lineas(500);
        let mut s = Search::new(1);
        s.set_query(&mut term, "^línea 7$");
        assert_eq!(linea_actual(&term, &s), "línea 7", "`^` casa en una fila que no es la primera");
        let (all, current) = s.visible(&term);
        assert_eq!((all.len(), current.map(|c| (c.1, c.2))), (1, Some((0, 6))), "sin el relleno de la fila");
    }

    #[test]
    fn da_la_vuelta_arriba_y_abajo() {
        let mut term = term_con_lineas(500);
        let mut s = Search::new(1);
        s.set_query(&mut term, "línea [01]$");
        assert_eq!(linea_actual(&term, &s), "línea 1");
        s.step(&mut term, true);
        assert_eq!(linea_actual(&term, &s), "línea 0");
        s.step(&mut term, true);
        assert_eq!(linea_actual(&term, &s), "línea 1", "pasada la más antigua vuelve a la más reciente");
        s.step(&mut term, false);
        assert_eq!(linea_actual(&term, &s), "línea 0", "pasada la más reciente vuelve a la más antigua");
        s.set_query(&mut term, "línea 49[89]$");
        assert_eq!(linea_actual(&term, &s), "línea 499");
        s.step(&mut term, false);
        assert_eq!(linea_actual(&term, &s), "línea 498", "la siguiente de la última da la vuelta");
        s.step(&mut term, true);
        assert_eq!(linea_actual(&term, &s), "línea 499");
    }

    #[test]
    fn encuentra_una_coincidencia_lejos_en_el_historial() {
        let mut term = term_con_lineas(500);
        let mut s = Search::new(1);
        s.set_query(&mut term, "línea 3$");
        assert_eq!(linea_actual(&term, &s), "línea 3", "está a casi 500 filas, más de una ventana");
        assert!(term.grid().display_offset() > 400);
        s.set_query(&mut term, "no existe");
        assert!(!s.found());
    }

    #[test]
    fn expresion_invalida_no_rompe() {
        let mut term = term_con_lineas(20);
        let mut s = Search::new(1);
        s.set_query(&mut term, "(");
        assert!(s.error);
        s.step(&mut term, true);
        assert_eq!(s.visible(&term), (vec![], None));
    }
}
