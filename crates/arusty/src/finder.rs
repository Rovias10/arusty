//! Buscar dentro del fichero que enseña el visor: el campo, cuántas veces sale y saltar de una a otra. Se busca en un hilo,
//! sin distinguir mayúsculas ni tildes.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use crate::explorer::{Paint, thousands};
use crate::pixel_art as art;
use crate::sheet::Sheet;
use crate::themes::scale::{S1, S2, SMALL};
use crate::viewer::rgb;
use crate::viewer_kit::{self as kit, Tool};

/// Dónde se busca.
#[derive(Clone)]
pub enum Source {
    Lines(Arc<Vec<String>>),
    Sheet(Arc<Sheet>),
}

/// Una vez que sale: en un texto, la línea y sus bytes; en una tabla, la fila y la columna (`a`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hit {
    pub line: u32,
    pub a: u32,
    pub b: u32,
}

/// Veces que se cuentan como mucho.
const MAX_HITS: usize = 100_000;

fn fold(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { crate::folder::fold(c.encode_utf8(&mut [0; 4])).chars().next().unwrap_or(c) }
}

/// Los trozos de `text` que son `needle` (ya con `fold`), en bytes.
fn matches(text: &str, needle: &[char], mut found: impl FnMut(usize, usize) -> bool) {
    let Some(&first) = needle.first() else { return };
    let mut from = 0;
    for (i, c) in text.char_indices() {
        if i < from || fold(c) != first {
            continue;
        }
        let mut rest = text[i..].char_indices();
        if needle.iter().all(|&n| rest.next().is_some_and(|(_, c)| fold(c) == n)) {
            let end = rest.next().map_or(text.len(), |(k, _)| i + k);
            from = end;
            if !found(i, end) {
                return;
            }
        }
    }
}

pub fn search(source: &Source, text: &str) -> Vec<Hit> {
    let needle: Vec<char> = text.chars().map(fold).collect();
    let mut out = vec![];
    match source {
        Source::Lines(lines) => {
            for (n, l) in lines.iter().enumerate() {
                matches(l, &needle, |a, b| {
                    out.push(Hit { line: n as u32, a: a as u32, b: b as u32 });
                    out.len() < MAX_HITS
                });
                if out.len() >= MAX_HITS {
                    break;
                }
            }
        }
        Source::Sheet(s) => {
            for row in 0..s.len() {
                for col in 0..s.cols {
                    matches(s.cell(row, col), &needle, |_, _| {
                        out.push(Hit { line: row as u32, a: col as u32, b: col as u32 });
                        false
                    });
                }
                if out.len() >= MAX_HITS {
                    break;
                }
            }
        }
    }
    out
}

pub struct Finder {
    pub open: bool,
    text: String,
    hits: Arc<Vec<Hit>>,
    at: usize,
    /// Lo que se busca ahora: lo que llega de una búsqueda anterior se tira.
    generation: u64,
    busy: bool,
    tx: Sender<(u64, Vec<Hit>)>,
    rx: Receiver<(u64, Vec<Hit>)>,
    focus: bool,
    /// Hay que llevar a la vista lo encontrado.
    jump: bool,
}

#[derive(Clone, Copy)]
enum Go {
    Prev,
    Next,
    Close,
}

impl Default for Finder {
    fn default() -> Self {
        let (tx, rx) = channel();
        Finder { open: false, text: String::new(), hits: Arc::default(), at: 0, generation: 0, busy: false, tx, rx, focus: false, jump: false }
    }
}

impl Finder {
    /// Abre el campo (o le devuelve el teclado) y busca lo que tenía escrito.
    pub fn start(&mut self, source: Option<Source>, wake: &Arc<dyn Fn() + Send + Sync>) {
        (self.open, self.focus) = (true, true);
        self.run(source, wake, true);
    }

    /// Depuración (`ARUSTY_VISOR_BUSCAR`): abierto con `text` escrito.
    pub fn demo(&mut self, text: String) {
        (self.open, self.text) = (true, text);
    }

    /// Ha llegado otro contenido: lo encontrado ya no vale. `jump`: llevar la vista a lo primero.
    pub fn run(&mut self, source: Option<Source>, wake: &Arc<dyn Fn() + Send + Sync>, jump: bool) {
        self.generation += 1;
        let Some(source) = source.filter(|_| self.open && !self.text.is_empty()) else {
            (self.hits, self.busy) = (Arc::default(), false);
            return;
        };
        (self.busy, self.jump) = (true, jump);
        let (generation, text, tx, wake) = (self.generation, self.text.clone(), self.tx.clone(), wake.clone());
        std::thread::spawn(move || {
            if tx.send((generation, search(&source, &text))).is_ok() {
                wake();
            }
        });
    }

    pub fn close(&mut self) {
        (self.open, self.busy, self.hits) = (false, false, Arc::default());
        self.generation += 1;
    }

    pub fn poll(&mut self) {
        while let Ok((generation, hits)) = self.rx.try_recv() {
            if generation == self.generation {
                self.at = self.at.min(hits.len().saturating_sub(1));
                (self.hits, self.busy) = (Arc::new(hits), false);
            }
        }
    }

    /// Lo encontrado, para resaltarlo, y cuál es el elegido.
    pub fn hits(&self) -> (&[Hit], usize) {
        (&self.hits, self.at)
    }

    /// A lo que hay que llevar la vista, una sola vez.
    pub fn take_jump(&mut self) -> Option<Hit> {
        if self.busy || !std::mem::take(&mut self.jump) {
            return None;
        }
        self.hits.get(self.at).copied()
    }

    fn step(&mut self, by: isize) {
        let n = self.hits.len();
        if n > 0 {
            self.at = (self.at as isize + by).rem_euclid(n as isize) as usize;
            self.jump = true;
        }
    }

    /// La fila del campo. `source`: dónde se busca al cambiar lo escrito.
    pub fn ui(&mut self, ui: &mut egui::Ui, p: Paint, source: Option<Source>, wake: &Arc<dyn Fn() + Send + Sync>) {
        let look = p.look;
        let id = egui::Id::unique("visor-buscar");
        let any = !self.hits.is_empty();
        let list = [
            Tool::new(Go::Prev, kit::UP, "Anterior", "La vez anterior (Mayús+Enter)").enabled(any),
            Tool::new(Go::Next, DOWN, "Siguiente", "La vez siguiente (Enter)").enabled(any),
            Tool::new(Go::Close, art::CROSS, "Cerrar", "Dejar de buscar (Esc)"),
        ];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = S1;
            let w = kit::tools_width(ui, look, &list, false);
            let (rect, _) = ui.allocate_exact_size(egui::vec2((ui.available_width() - w - S2).max(80.0), kit::TOOL_H), egui::Sense::hover());
            let focused = ui.memory(|m| m.has_focus(id));
            kit::field(ui.painter(), look, rect, focused);
            let mut c = art::Canvas::default();
            art::icon(&mut c, egui::pos2(rect.left() + 16.0, rect.center().y).round(), art::LENS, rgb(if focused { look.accent } else { look.weak }));
            c.paint(ui.painter());
            let says = if self.text.is_empty() {
                String::new()
            } else if self.busy && !any {
                "buscando…".into()
            } else if !any {
                "no está".into()
            } else {
                let more = if self.hits.len() >= MAX_HITS { "más de " } else { "" };
                format!("{} de {more}{}", thousands(self.at + 1), thousands(self.hits.len()))
            };
            let color = rgb(if says == "no está" { look.error } else { look.weak });
            let g = ui.painter().layout_no_wrap(says, egui::FontId::monospace(SMALL), color);
            let right = rect.right() - S2 - g.size().x;
            ui.painter().galley(egui::pos2(right, rect.center().y - g.size().y / 2.0), g, color);
            let inner = egui::Rect::from_min_max(egui::pos2(rect.left() + 28.0, rect.top() + 2.0), egui::pos2(right - S2, rect.bottom() - 2.0));
            let hint = egui::RichText::new("Buscar en el fichero").color(rgb(look.weak));
            let edit = egui::TextEdit::singleline(&mut self.text).id(id).frame(egui::Frame::NONE).font(kit::row_font()).text_color(rgb(look.fg)).hint_text(hint).margin(egui::Margin::symmetric(2, 0)).align(egui::Align2::LEFT_CENTER);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
            let r = child.add_sized(inner.size(), edit);
            if std::mem::take(&mut self.focus) {
                r.request_focus();
            }
            if r.changed() {
                self.at = 0;
                self.run(source, wake, true);
            }
            let (enter, shift, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.modifiers.shift, i.key_pressed(egui::Key::Escape)));
            let mut go = None;
            if (r.has_focus() || r.lost_focus()) && enter {
                go = Some(if shift { Go::Prev } else { Go::Next });
                r.request_focus();
            } else if r.lost_focus() && esc {
                go = Some(Go::Close);
            }
            ui.add_space(S1);
            match kit::tools(ui, look, p.chrome, &list, false).or(go) {
                Some(Go::Prev) => self.step(-1),
                Some(Go::Next) => self.step(1),
                Some(Go::Close) => {
                    self.close();
                    ui.memory_mut(|m| m.request_focus(crate::viewer::focus_id()));
                }
                None => {}
            }
        });
    }
}

const DOWN: art::Sprite = &["..###..", "..###..", "..###..", "#######", ".#####.", "..###..", "...#..."];

/// Los de `hits` que caen en la línea `line`, con su puesto.
pub fn on_line(hits: &[Hit], line: u32) -> impl Iterator<Item = (usize, &Hit)> {
    let from = hits.partition_point(|h| h.line < line);
    hits[from..].iter().take_while(move |h| h.line == line).enumerate().map(move |(i, h)| (from + i, h))
}

/// Pinta el fondo de los trozos `marks` (en bytes, seguidos y sin pisarse) de una línea ya con sus colores.
pub fn highlight(job: &mut egui::text::LayoutJob, marks: &[(usize, usize, egui::Color32, egui::Color32)]) {
    if marks.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(job.sections.len() + marks.len() * 2);
    for s in std::mem::take(&mut job.sections) {
        let (mut at, end) = (s.byte_range.start.0, s.byte_range.end.0);
        let mut push = |a: usize, b: usize, colors: Option<(egui::Color32, egui::Color32)>| {
            if a < b {
                let mut part = s.clone();
                part.byte_range = egui::text::ByteIndex(a)..egui::text::ByteIndex(b);
                if let Some((bg, fg)) = colors {
                    (part.format.background, part.format.color) = (bg, fg);
                }
                out.push(part);
            }
        };
        for &(a, b, bg, fg) in marks {
            let (a, b) = (a.clamp(at, end), b.clamp(at, end));
            push(at, a, None);
            push(a, b, Some((bg, fg)));
            at = b.max(at);
        }
        push(at, end, None);
    }
    job.sections = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Color32;

    fn lines(text: &str) -> Source {
        Source::Lines(Arc::new(text.lines().map(String::from).collect()))
    }

    #[test]
    fn encuentra_sin_mirar_mayusculas_ni_tildes() {
        let hits = search(&lines("Una canción\ny otra CANCION, cancion\nnada"), "Canción");
        let got: Vec<_> = hits.iter().map(|h| (h.line, h.a, h.b)).collect();
        assert_eq!(got, [(0, 4, 12), (1, 7, 14), (1, 16, 23)], "la ó ocupa dos bytes");
        assert_eq!(search(&lines("aaaa"), "aa").len(), 2, "no se pisan");
        assert!(search(&lines("a"), "").is_empty());
        assert_eq!(on_line(&hits, 1).map(|(i, h)| (i, h.a)).collect::<Vec<_>>(), [(1, 7), (2, 16)]);
        assert_eq!(on_line(&hits, 2).count(), 0);
    }

    #[test]
    fn en_una_tabla_cuenta_celdas() {
        let s = Sheet::parse("a,b\nsol,\"un sol, dos sol\"\n", "csv", false);
        assert_eq!(search(&Source::Sheet(Arc::new(s)), "SOL"), [Hit { line: 1, a: 0, b: 0 }, Hit { line: 1, a: 1, b: 1 }]);
    }

    #[test]
    fn siguiente_y_anterior_dan_la_vuelta() {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let mut f = Finder::default();
        f.demo("x".into());
        f.run(Some(lines("x\nx\nx")), &wake, true);
        while f.hits.is_empty() {
            f.poll();
            std::thread::yield_now();
        }
        assert_eq!(f.take_jump().map(|h| h.line), Some(0));
        assert_eq!(f.take_jump(), None, "una sola vez");
        f.step(-1);
        assert_eq!(f.take_jump().map(|h| h.line), Some(2));
        f.step(1);
        assert_eq!((f.at, f.hits().0.len()), (0, 3));
    }

    #[test]
    fn el_resaltado_parte_los_tramos_de_color() {
        let mut job = egui::text::LayoutJob::default();
        let fmt = |c| egui::TextFormat::simple(egui::FontId::monospace(12.0), c);
        job.append("let ", 0.0, fmt(Color32::RED));
        job.append("valor", 0.0, fmt(Color32::BLUE));
        highlight(&mut job, &[(2, 6, Color32::YELLOW, Color32::BLACK)]);
        let got: Vec<_> = job.sections.iter().map(|s| (s.byte_range.start.0, s.byte_range.end.0, s.format.color, s.format.background)).collect();
        let clear = Color32::TRANSPARENT;
        assert_eq!(got, [(0, 2, Color32::RED, clear), (2, 4, Color32::BLACK, Color32::YELLOW), (4, 6, Color32::BLACK, Color32::YELLOW), (6, 9, Color32::BLUE, clear)]);
    }
}
