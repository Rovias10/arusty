//! CSV y TSV del visor como tabla: se parten en un hilo (`Sheet::parse`) y solo se pintan las filas y las columnas que se
//! ven. Un clic en una cabecera ordena (con las reglas de `table.rs`) y uno en una celda la enseña entera encima.

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use egui::{Align2, Rect, ScrollArea, Sense, Stroke, Vec2, pos2, vec2};

use crate::explorer::Paint;
use crate::finder::Hit;
use crate::themes::{mix, scale::{LINE, S1, S2}};
use crate::viewer::rgb;
use crate::viewer_kit as kit;

/// Las celdas de un fichero, con las comillas ya quitadas. La fila 0 es la cabecera.
pub struct Sheet {
    text: String,
    /// Dónde acaba cada celda en `text`, y cuál es la primera de cada fila (con una más al final).
    ends: Vec<u32>,
    rows: Vec<u32>,
    pub cols: usize,
    /// Caracteres de cada columna, medidos en las primeras filas, y si son cifras.
    chars: Vec<usize>,
    numeric: Vec<bool>,
    /// El fichero es más grande y solo se ha leído el principio.
    pub cut: bool,
}

/// Filas que se miran para el ancho de las columnas, y sus límites en caracteres.
const SAMPLE: usize = 1000;
const MIN_CHARS: usize = 3;
const MAX_CHARS: usize = 42;
/// Columnas que se enseñan como mucho.
const MAX_COLS: usize = 2000;
/// Caracteres de una celda que se maquetan en su fila.
const CELL_CHARS: usize = 120;

/// El separador de `text`: el que más sale en su primera línea, sin contar lo que va entre comillas.
fn delimiter(text: &str, ext: &str) -> u8 {
    if ext == "tsv" {
        return b'\t';
    }
    let mut quoted = false;
    let mut n = [0usize; 4];
    for b in text.trim_start().bytes() {
        match b {
            b'"' => quoted = !quoted,
            b'\n' if !quoted => break,
            _ if !quoted => {
                if let Some(i) = b",;\t|".iter().position(|d| *d == b) {
                    n[i] += 1;
                }
            }
            _ => {}
        }
    }
    let best = (0..4).max_by_key(|&i| (n[i], 4 - i)).unwrap_or(0);
    b",;\t|"[best]
}

impl Sheet {
    /// `ext`: la extensión, que dice el separador de un `.tsv`. Una celda entre comillas puede llevar separadores, saltos de
    /// línea y `""` (unas comillas). Unas comillas que no se cierran son texto.
    pub fn parse(text: &str, ext: &str, cut: bool) -> Sheet {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let sep = delimiter(text, ext);
        let b = text.as_bytes();
        let mut s = Sheet { text: String::with_capacity(text.len()), ends: vec![], rows: vec![0], cols: 0, chars: vec![], numeric: vec![], cut };
        let mut i = 0;
        // Ya no quedan comillas que cierren: no se vuelven a buscar en cada celda.
        let mut open_end = false;
        while i < b.len() {
            if b[i] == b'"' && !open_end {
                let mark = s.text.len();
                let mut j = i + 1;
                let mut from = j;
                loop {
                    match memchr::memchr(b'"', &b[j..]) {
                        Some(k) if b.get(j + k + 1) == Some(&b'"') => {
                            s.text.push_str(&text[from..j + k + 1]);
                            j += k + 2;
                            from = j;
                        }
                        // Cierran si detrás acaba la celda.
                        Some(k) if b.get(j + k + 1).is_none_or(|c| *c == sep || matches!(c, b'\n' | b'\r')) => {
                            s.text.push_str(&text[from..j + k]);
                            i = j + k + 1;
                            break;
                        }
                        other => {
                            open_end = other.is_none();
                            s.text.truncate(mark);
                            break;
                        }
                    }
                }
            }
            // Lo que va sin comillas, o detrás de las que cierran.
            let end = b[i..].iter().position(|c| *c == sep || *c == b'\n').map_or(b.len(), |k| i + k);
            s.text.push_str(text[i..end].trim_end_matches('\r'));
            s.ends.push(s.text.len() as u32);
            let last = end == b.len() || b[end] == b'\n';
            i = end + 1;
            // `a,b,` acaba en una celda vacía.
            if !last && i == b.len() {
                s.ends.push(s.text.len() as u32);
            }
            if last || i >= b.len() {
                let first = s.rows[s.rows.len() - 1] as usize;
                let n = s.ends.len() - first;
                // Una línea en blanco no es una fila.
                if n == 1 && s.span(first).is_empty() {
                    s.ends.pop();
                } else {
                    s.cols = s.cols.max(n);
                    s.rows.push(s.ends.len() as u32);
                }
            }
        }
        s.cols = s.cols.min(MAX_COLS);
        s.measure();
        s
    }

    fn measure(&mut self) {
        for c in 0..self.cols {
            let sample = (0..self.len().min(SAMPLE)).map(|r| self.cell(r, c));
            let wide = sample.map(|t| t.lines().next().unwrap_or("").chars().take(MAX_CHARS).count()).max().unwrap_or(0);
            let mut numbers = (1..self.len().min(SAMPLE)).map(|r| self.cell(r, c).trim()).filter(|t| !t.is_empty()).peekable();
            let numeric = numbers.peek().is_some() && numbers.all(crate::table::is_amount);
            self.chars.push(wide.clamp(MIN_CHARS, MAX_CHARS));
            self.numeric.push(numeric);
        }
    }

    fn span(&self, i: usize) -> std::ops::Range<usize> {
        (if i == 0 { 0 } else { self.ends[i - 1] as usize })..self.ends[i] as usize
    }

    /// Filas, con la cabecera.
    pub fn len(&self) -> usize {
        self.rows.len() - 1
    }

    /// Una celda; vacía si a la fila le faltan.
    pub fn cell(&self, row: usize, col: usize) -> &str {
        let (from, to) = (self.rows[row] as usize, self.rows[row + 1] as usize);
        if from + col < to { &self.text[self.span(from + col)] } else { "" }
    }
}

type Order = Arc<Vec<u32>>;

/// La tabla en pantalla: su orden y la celda elegida.
pub struct SheetView {
    pub sheet: Arc<Sheet>,
    /// Columna por la que se ordena, si va al revés, y las filas en ese orden (sin la cabecera).
    sort: Option<(usize, bool)>,
    order: Option<Order>,
    sorting: Option<Receiver<Order>>,
    sel: Option<(usize, usize)>,
}

const ROW_H: f32 = 24.0;
const HEAD_H: f32 = 28.0;

impl SheetView {
    pub fn new(sheet: Sheet) -> SheetView {
        SheetView { sheet: Arc::new(sheet), sort: None, order: None, sorting: None, sel: None }
    }

    /// La fila del fichero que va en el puesto `i` (desde 0, sin la cabecera).
    fn row_at(&self, i: usize) -> usize {
        self.order.as_ref().map_or(i + 1, |o| o[i] as usize)
    }

    fn sort_by(&mut self, col: usize, wake: &Arc<dyn Fn() + Send + Sync>) {
        self.sort = match self.sort {
            Some((c, false)) if c == col => Some((c, true)),
            Some((c, true)) if c == col => None,
            _ => Some((col, false)),
        };
        self.start_sort(wake);
    }

    /// Sigue con el orden y la celda de `old`, una versión anterior del mismo fichero.
    pub fn keep_order(&mut self, old: &SheetView, wake: &Arc<dyn Fn() + Send + Sync>) {
        (self.sort, self.sel) = (old.sort.filter(|s| s.0 < self.sheet.cols), old.sel);
        self.start_sort(wake);
    }

    fn start_sort(&mut self, wake: &Arc<dyn Fn() + Send + Sync>) {
        let Some((col, desc)) = self.sort else {
            (self.order, self.sorting) = (None, None);
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (sheet, wake) = (self.sheet.clone(), wake.clone());
        std::thread::spawn(move || {
            let texts = (1..sheet.len()).map(|r| sheet.cell(r, col).split_whitespace().collect::<Vec<_>>().join(" ")).collect();
            let order = crate::table::order_texts(texts, desc).into_iter().map(|i| i as u32 + 1).collect();
            if tx.send(Arc::new(order)).is_ok() {
                wake();
            }
        });
        self.sorting = Some(rx);
    }

    /// `hits`: lo que ha encontrado la búsqueda y cuál es el elegido; `jump`: la celda que hay que llevar a la vista.
    pub fn ui(&mut self, ui: &mut egui::Ui, p: Paint, keys: Vec2, (hits, at): (&[Hit], usize), jump: Option<Hit>, wake: &Arc<dyn Fn() + Send + Sync>) {
        let look = p.look;
        if let Some(o) = self.sorting.as_ref().and_then(|rx| rx.try_recv().ok()) {
            (self.order, self.sorting) = (Some(o), None);
        }
        if let Some(h) = jump {
            self.sel = Some((h.line as usize, h.a as usize));
        }
        let sheet = self.sheet.clone();
        let rows = sheet.len().saturating_sub(1);
        let font = kit::row_font();
        let cw = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
        let widths: Vec<f32> = sheet.chars.iter().map(|&c| (c as f32 * cw + S2 * 2.0 + 10.0).round()).collect();
        let mut lefts = Vec::with_capacity(widths.len() + 1);
        lefts.push(0.0);
        for w in &widths {
            lefts.push(lefts[lefts.len() - 1] + w);
        }
        let total = lefts[widths.len()];
        self.selected_ui(ui, p);
        let gutter = ((rows.max(1).ilog10() + 1) as f32 * cw + S2 * 2.0).round();
        let all = ui.available_rect_before_wrap();
        let grid = Rect::from_min_max(all.min + vec2(gutter, HEAD_H), all.max);
        let mut area = ScrollArea::both().id_salt("visor-tabla").auto_shrink(false);
        if let Some(h) = jump {
            // La fila encontrada, a un tercio de la altura; su columna, a la vista.
            let i = match &self.order {
                Some(o) => o.iter().position(|&r| r == h.line).unwrap_or(0),
                None => (h.line as usize).saturating_sub(1),
            };
            let x = (lefts[h.a as usize] - grid.width() / 3.0).min(total - grid.width()).max(0.0);
            area = area.scroll_offset(vec2(x, (i as f32 * ROW_H - grid.height() / 3.0).max(0.0)));
        }
        let line = Stroke::new(LINE, rgb(mix(look.bg, look.fg, 0.14)));
        let zebra = rgb(look.fg).gamma_multiply(0.045);
        let (mark, mark_on) = marks(p);
        let mut clicked = None;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(grid));
        let out = area.show_viewport(&mut child, |ui, view| {
            if keys != Vec2::ZERO {
                ui.scroll_with_delta_animation(keys, egui::style::ScrollAnimation::none());
            }
            ui.set_min_size(vec2(total, rows as f32 * ROW_H));
            let origin = ui.max_rect().min;
            let (r0, r1) = (((view.min.y / ROW_H).max(0.0) as usize).min(rows), ((view.max.y / ROW_H).ceil().max(0.0) as usize).min(rows));
            let c0 = lefts.partition_point(|x| *x <= view.min.x).saturating_sub(1);
            let c1 = lefts.partition_point(|x| *x < view.max.x).min(widths.len());
            let painter = ui.painter().clone();
            for i in r0..r1 {
                let row = self.row_at(i);
                let y = origin.y + i as f32 * ROW_H;
                if i % 2 == 1 {
                    painter.rect_filled(Rect::from_min_size(pos2(ui.clip_rect().left(), y), vec2(ui.clip_rect().width(), ROW_H)), 0.0, zebra);
                }
                for c in c0..c1 {
                    let rect = Rect::from_min_size(pos2(origin.x + lefts[c], y), vec2(widths[c], ROW_H));
                    let hit = crate::finder::on_line(hits, row as u32).find(|(_, h)| h.a as usize == c).map(|(k, _)| k);
                    let mut fg = rgb(look.fg);
                    if let Some(k) = hit {
                        let (bg, ink) = if k == at { mark_on } else { mark };
                        painter.rect_filled(rect.shrink(1.0), 0.0, bg);
                        fg = ink;
                    }
                    if self.sel == Some((row, c)) {
                        painter.rect_stroke(rect, 0.0, Stroke::new(2.0, rgb(look.accent)), egui::StrokeKind::Inside);
                    }
                    cell_text(&painter, rect, sheet.cell(row, c), fg, sheet.numeric[c], &font);
                }
            }
            for x in &lefts[(c0 + 1).min(widths.len())..=c1] {
                painter.vline(origin.x + x, ui.clip_rect().y_range(), line);
            }
            // Un solo hueco para todos los clics: una celda no necesita su propio widget.
            let r = ui.interact(ui.clip_rect(), ui.scope_id().with("celdas"), Sense::click());
            if let Some(at) = r.interact_pointer_pos().filter(|_| r.clicked()) {
                let (x, i) = (at.x - origin.x, ((at.y - origin.y) / ROW_H) as usize);
                let c = lefts.partition_point(|l| *l <= x).saturating_sub(1);
                clicked = (i < rows && c < widths.len()).then(|| (self.row_at(i), c));
            }
        });
        let shift = out.state.clamped_offset();
        // La cabecera y los números de fila no se mueven con la tabla: van encima, con su desplazamiento.
        let head = Rect::from_min_max(pos2(grid.left(), all.top()), pos2(all.right(), grid.top()));
        let c = p.chrome;
        let (band, on_band) = (rgb(c.band_bg), rgb(c.band_fg));
        ui.painter().rect_filled(Rect::from_min_max(all.min, head.max), 0.0, band);
        let painter = ui.painter().with_clip_rect(head.intersect(ui.clip_rect()));
        let mut sort = None;
        for (i, w) in widths.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(grid.left() + lefts[i] - shift.x, head.top()), vec2(*w, HEAD_H));
            if !rect.intersects(head) {
                continue;
            }
            let hit = crate::finder::on_line(hits, 0).any(|(_, h)| h.a as usize == i);
            if hit {
                painter.rect_filled(rect.shrink(2.0), 0.0, mark.0);
            }
            cell_text(&painter, rect.with_max_x(rect.right() - 12.0), sheet.cell(0, i), if hit { mark.1 } else { on_band }, false, &font);
            if let Some((_, desc)) = self.sort.filter(|s| s.0 == i) {
                kit::triangle(&painter, pos2(rect.right() - 10.0, rect.center().y), desc, on_band);
            }
            painter.vline(rect.right(), rect.y_range(), Stroke::new(LINE, on_band.gamma_multiply(0.25)));
            let r = ui.interact(rect.intersect(head), ui.scope_id().with(("columna", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if r.on_hover_text(format!("{}\nOrdenar por esta columna", sheet.cell(0, i).chars().take(400).collect::<String>())).clicked() {
                sort = Some(i);
            }
        }
        // Hasta donde llegan las filas: debajo está la barra de desplazamiento.
        let side = Rect::from_min_max(pos2(all.left(), grid.top()), pos2(grid.left(), out.inner_rect.bottom()));
        let painter = ui.painter().with_clip_rect(side.intersect(ui.clip_rect()));
        let first = (shift.y / ROW_H) as usize;
        for i in first..((shift.y + side.height()) / ROW_H).ceil().max(0.0) as usize {
            if i >= rows {
                break;
            }
            let y = grid.top() + (i as f32 + 0.5) * ROW_H - shift.y;
            painter.text(pos2(side.right() - S2, y), Align2::RIGHT_CENTER, self.row_at(i), font.clone(), rgb(look.weak));
        }
        ui.painter().vline(side.right(), side.y_range(), line);
        ui.allocate_rect(all, Sense::hover());
        if let Some(cell) = clicked {
            self.sel = if self.sel == Some(cell) { None } else { Some(cell) };
        }
        if let Some(col) = sort {
            self.sort_by(col, wake);
        }
    }

    /// La celda elegida, entera, con sus saltos de línea: en la tabla solo se ve su primera línea.
    fn selected_ui(&self, ui: &mut egui::Ui, p: Paint) {
        let Some((row, col)) = self.sel.filter(|(r, c)| *r < self.sheet.len() && *c < self.sheet.cols) else { return };
        let look = p.look;
        let text = self.sheet.cell(row, col);
        let head = self.sheet.cell(0, col);
        let title = format!("{} · fila {row}", if head.is_empty() { format!("columna {}", col + 1) } else { head.chars().take(60).collect() });
        egui::Frame::NONE.inner_margin(egui::Margin { left: S2 as i8, right: S2 as i8, top: S1 as i8, bottom: S2 as i8 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(egui::RichText::new(title).size(crate::themes::scale::SMALL).color(rgb(look.weak))).truncate());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    crate::viewer::small_copy_button(ui, ui.scope_id().with("celda"), "Copiar celda", || text.to_string(), crate::themes::scale::SMALL, p.theme, Some(look.skin));
                });
            });
            ScrollArea::vertical().id_salt("visor-celda").max_height(ROW_H * 4.0).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let shown = if text.is_empty() { "(vacía)" } else { text.char_indices().nth(MAX_CELL).map_or(text, |(i, _)| &text[..i]) };
                ui.add(egui::Label::new(egui::RichText::new(shown).font(kit::row_font()).color(rgb(look.fg))).wrap());
            });
        });
    }
}

/// Caracteres que se enseñan de la celda elegida.
const MAX_CELL: usize = 20_000;

/// Fondo y texto de lo encontrado y de lo elegido entre ello.
#[allow(clippy::type_complexity)]
pub fn marks(p: Paint) -> ((egui::Color32, egui::Color32), (egui::Color32, egui::Color32)) {
    let (look, t) = (p.look, p.theme);
    ((rgb(mix(look.bg, t.ansi[3], 0.32)), rgb(look.fg)), (rgb(t.ansi[3]), rgb(crate::skins::on_fill(t.ansi[3], t))))
}

/// Lo que se ve de una celda en su fila: el principio de su primera línea. No recorre el resto, que pueden ser megas.
fn short(text: &str) -> String {
    let mut out: String = text.chars().take(CELL_CHARS).take_while(|c| !matches!(c, '\n' | '\r')).map(|c| if c == '\t' { ' ' } else { c }).collect();
    if out.len() < text.len() {
        out.push_str(" …");
    }
    out
}

fn cell_text(p: &egui::Painter, rect: Rect, text: &str, color: egui::Color32, right: bool, font: &egui::FontId) {
    let short = short(text);
    if short.is_empty() {
        return;
    }
    let g = kit::one_line(p, &short, font.clone(), color, rect.width() - S2 * 2.0 + 2.0);
    let x = if right { rect.right() - S2 - g.size().x } else { rect.left() + S2 };
    p.galley(pos2(x, rect.center().y - g.size().y / 2.0), g, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(s: &Sheet) -> Vec<Vec<&str>> {
        (0..s.len()).map(|r| (0..s.cols).map(|c| s.cell(r, c)).collect()).collect()
    }

    #[test]
    fn comillas_saltos_y_separadores_dentro_de_una_celda() {
        let s = Sheet::parse("nombre,nota\r\n\"Pérez, Ana\",\"dice \"\"hola\"\"\ny se va\"\r\nLuis,\r\n\r\n,x\n", "csv", false);
        assert_eq!(cells(&s), [["nombre", "nota"], ["Pérez, Ana", "dice \"hola\"\ny se va"], ["Luis", ""], ["", "x"]]);
        assert_eq!(cells(&Sheet::parse("a,b,", "csv", false)), [["a", "b", ""]], "acaba en una celda vacía, sin salto");
        assert_eq!(cells(&Sheet::parse("a\nb,c,d", "csv", false)), [["a", "", ""], ["b", "c", "d"]], "filas de distinto largo");
    }

    #[test]
    fn de_una_celda_se_ve_el_principio_de_su_primera_linea() {
        assert_eq!(["a\tb", "uno\ndos", "uno\r\ndos", "\nx", ""].map(short), ["a b", "uno …", "uno …", " …", ""]);
        assert_eq!(short(&"x".repeat(5_000_000)).len(), CELL_CHARS + " …".len());
    }

    #[test]
    fn cada_fichero_con_su_separador() {
        assert_eq!(cells(&Sheet::parse("a;b\n1,5;2", "csv", false)), [["a", "b"], ["1,5", "2"]]);
        assert_eq!(cells(&Sheet::parse("a,b\tc\n1\t2", "tsv", false)), [["a,b", "c"], ["1", "2"]]);
        assert_eq!(cells(&Sheet::parse("\"a;b;c\",d\n", "csv", false)), [["a;b;c", "d"]]);
        assert_eq!(Sheet::parse("", "csv", false).len(), 0);
        assert_eq!(cells(&Sheet::parse("\u{feff}a,b", "csv", false)), [["a", "b"]], "sin la marca de orden de Excel");
    }

    #[test]
    fn unas_comillas_sin_cerrar_no_se_llevan_el_resto() {
        let s = Sheet::parse("a,b\n\"mal,1\nbien,2\n\"otra,3", "csv", false);
        assert_eq!(cells(&s), [["a", "b"], ["\"mal", "1"], ["bien", "2"], ["\"otra", "3"]]);
    }

    #[test]
    fn cifras_a_la_derecha_y_orden_por_su_valor() {
        let s = Sheet::parse("n,t\n10,b\n9,a\n,c", "csv", false);
        assert_eq!(s.numeric, [true, false]);
        let mut v = SheetView::new(s);
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        v.sort_by(0, &wake);
        v.order = Some(v.sorting.take().unwrap().recv().unwrap());
        assert_eq!((0..3).map(|i| v.row_at(i)).collect::<Vec<_>>(), [2, 1, 3], "las vacías, al final");
        v.sort_by(0, &wake);
        assert_eq!(v.sort, Some((0, true)));
        v.sort_by(0, &wake);
        assert_eq!((v.sort, v.row_at(0)), (None, 1));
        // Al releer el fichero, el orden se queda; si su columna ya no está, no.
        v.sort_by(1, &wake);
        let mut new = SheetView::new(Sheet::parse("n,t\n1,z\n2,y", "csv", false));
        new.keep_order(&v, &wake);
        assert_eq!(**new.sorting.take().unwrap().recv().unwrap(), [2, 1]);
        let mut new = SheetView::new(Sheet::parse("n\n1", "csv", false));
        new.keep_order(&v, &wake);
        assert!(new.sort.is_none() && new.sorting.is_none());
    }

    /// 200.000 filas se parten en un momento; el fichero entero son 5 MB.
    #[test]
    fn muchas_filas() {
        let text = (0..200_000).map(|i| format!("{i},\"fila, {i}\",{}\n", i * 7)).collect::<String>();
        let s = Sheet::parse(&text, "csv", false);
        assert_eq!((s.len(), s.cols, s.cell(199_999, 1)), (200_000, 3, "fila, 199999"));
    }
}
