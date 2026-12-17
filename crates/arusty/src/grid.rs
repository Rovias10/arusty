//! Copia de la pantalla visible de un `Term` con los colores ya resueltos, lista para pintar.
//! Se hace con el `Term` bloqueado y después se suelta: el renderer no bloquea al hilo del PTY.

use crate::config::{Rgb, Theme};
use crate::pane::palette;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    pub col: u16,
    pub ch: char,
    /// Caracteres combinados (acentos, modificadores de emoji) que van con `ch`.
    pub extra: Option<String>,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// Ocupa dos columnas.
    pub wide: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub cols: u16,
    pub rows: u16,
    /// Por fila, solo las celdas con algo que pintar: un carácter visible o un fondo distinto del tema.
    pub lines: Vec<Vec<Cell>>,
    /// Fila, columna y forma. `None` si el cursor está oculto o fuera de la vista.
    pub cursor: Option<(u16, u16, CursorShape)>,
    /// Tramos seleccionados: fila, primera columna y última columna (incluida).
    pub selection: Vec<(u16, u16, u16)>,
    /// Hipervínculos OSC 8: fila, primera columna, última columna (incluida) y URI.
    /// Van aparte de `Cell` para no tocar la clave de la caché de maquetación de `render.rs`.
    pub hyperlinks: Vec<(u16, u16, u16, String)>,
    /// Marcas de salida de las órdenes de la shell (`marks::exits`): fila del prompt y código. También van aparte de `Cell`.
    pub exits: Vec<(u16, u8)>,
}

pub fn snapshot<T: EventListener>(term: &Term<T>, theme: &Theme) -> Snapshot {
    let content = term.renderable_content();
    let base = palette(theme);
    // Los colores que el proceso cambió con OSC 4/10/11 mandan sobre los del tema.
    let index = |i: usize| content.colors[i].map(|c| [c.r, c.g, c.b]).unwrap_or(base[i.min(base.len() - 1)]);
    let resolve = |c: Color| match c {
        Color::Spec(rgb) => [rgb.r, rgb.g, rgb.b],
        Color::Indexed(i) => index(i as usize),
        Color::Named(n) => match n {
            NamedColor::Foreground | NamedColor::BrightForeground => index(NamedColor::Foreground as usize),
            NamedColor::Background => index(NamedColor::Background as usize),
            NamedColor::Cursor => index(NamedColor::Cursor as usize),
            NamedColor::DimForeground => dim(index(NamedColor::Foreground as usize)),
            n if (n as usize) < 16 => index(n as usize),
            // DimBlack..DimWhite: el color normal atenuado.
            n => dim(index((n as usize).saturating_sub(NamedColor::DimBlack as usize) % 8)),
        },
    };
    let background = index(NamedColor::Background as usize);
    let cols = term.columns();
    let rows = term.screen_lines();
    let offset = content.display_offset as i32;
    let mut lines = vec![Vec::new(); rows];
    let mut hyperlinks: Vec<(u16, u16, u16, String)> = vec![];
    let mut prompts: Vec<crate::marks::SeenPrompt> = vec![];

    for item in content.display_iter {
        let row = item.point.line.0 + offset;
        if row < 0 || row as usize >= rows {
            continue;
        }
        let cell = item.cell;
        let flags = cell.flags;
        if flags.contains(Flags::WIDE_CHAR_SPACER) || flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let mut fg = resolve(cell.fg);
        let mut bg = resolve(cell.bg);
        if flags.contains(Flags::DIM) {
            fg = dim(fg);
        }
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        // Celdas seguidas de la misma fila con el mismo URI forman un tramo. Las marcas de orden de
        // `marks` (`arusty:`) no son enlaces: dan los prompts de la pantalla.
        let link = cell.hyperlink();
        if let Some(link) = link.as_ref().filter(|l| l.uri().starts_with(crate::marks::SCHEME)) {
            if let Some(code) = crate::marks::prompt_code(link.uri()) {
                if prompts.last().is_none_or(|p| p.id != link.id()) {
                    prompts.push(crate::marks::SeenPrompt { row: row as u16, id: link.id().to_string(), code, cmd: false });
                }
            } else if link.uri() == crate::marks::CMD
                && let Some(p) = prompts.last_mut()
            {
                p.cmd = true;
            }
        } else if let Some(link) = link {
            let (row, col) = (row as u16, item.point.column.0 as u16);
            let last = col + flags.contains(Flags::WIDE_CHAR) as u16;
            match hyperlinks.last_mut() {
                Some((r, _, end, uri)) if *r == row && *end + 1 == col && uri.as_str() == link.uri() => *end = last,
                _ => hyperlinks.push((row, col, last, link.uri().to_string())),
            }
        }
        let underline = flags.intersects(Flags::ALL_UNDERLINES);
        if (cell.c == ' ' || cell.c == '\t') && bg == background && !underline {
            continue;
        }
        lines[row as usize].push(Cell {
            col: item.point.column.0 as u16,
            ch: cell.c,
            extra: cell.zerowidth().map(|z| z.iter().collect()),
            fg,
            bg,
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
            underline,
            wide: flags.contains(Flags::WIDE_CHAR),
        });
    }

    let cursor = (content.cursor.shape != CursorShape::Hidden)
        .then_some(content.cursor.point)
        .map(|p| (p.line.0 + offset, p.column.0))
        .filter(|&(row, _)| row >= 0 && (row as usize) < rows)
        .map(|(row, col)| (row as u16, col as u16, content.cursor.shape));

    let mut selection = vec![];
    if let Some(range) = content.selection {
        for row in 0..rows {
            let line = Line(row as i32 - offset);
            let mut hit = (0..cols).filter(|&c| range.contains(Point::new(line, Column(c))));
            if let Some(first) = hit.next() {
                let last = hit.next_back().unwrap_or(first);
                selection.push((row as u16, first as u16, last as u16));
            }
        }
    }

    // Con la vista desplazada, el código de la última orden de la pantalla lo trae un prompt de más abajo.
    let below = prompts.last().filter(|_| offset > 0).and_then(|p| crate::marks::code_below(term, Line(rows as i32 - offset), &p.id));
    let exits = crate::marks::exits(&prompts, below);
    Snapshot { cols: cols as u16, rows: rows as u16, lines, cursor, selection, hyperlinks, exits }
}

fn dim([r, g, b]: Rgb) -> Rgb {
    [r, g, b].map(|v| (v as u16 * 2 / 3) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Theme;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line, Point, Side};
    use alacritty_terminal::selection::{Selection, SelectionType};
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    struct Size(usize, usize);
    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    fn term(cols: usize, rows: usize, bytes: &str) -> Term<VoidListener> {
        let mut t = Term::new(Config::default(), &Size(cols, rows), VoidListener);
        let mut p: Processor<StdSyncHandler> = Processor::new();
        p.advance(&mut t, bytes.as_bytes());
        t
    }

    fn cell(s: &Snapshot, row: usize, col: u16) -> &Cell {
        s.lines[row].iter().find(|c| c.col == col).unwrap_or_else(|| panic!("sin celda en {row},{col}"))
    }

    #[test]
    fn colores_indexados() {
        let t = term(10, 2, "\x1b[38;5;196mA\x1b[38;5;244mB\x1b[31mC\x1b[38;2;1;2;3mD\x1b[0mE");
        let s = snapshot(&t, &Theme::default());
        assert_eq!(cell(&s, 0, 0).fg, [255, 0, 0]);
        assert_eq!(cell(&s, 0, 1).fg, [128, 128, 128]);
        assert_eq!(cell(&s, 0, 2).fg, Theme::default().ansi[1]);
        assert_eq!(cell(&s, 0, 3).fg, [1, 2, 3]);
        assert_eq!(cell(&s, 0, 4).fg, Theme::default().foreground);
        assert_eq!(cell(&s, 0, 4).bg, Theme::default().background);
    }

    #[test]
    fn inverse_intercambia() {
        let th = Theme::default();
        let s = snapshot(&term(10, 2, "\x1b[7mX \x1b[0m"), &th);
        assert_eq!((cell(&s, 0, 0).fg, cell(&s, 0, 0).bg), (th.background, th.foreground));
        assert_eq!(cell(&s, 0, 1).bg, th.foreground, "un espacio con fondo propio también se emite");
    }

    #[test]
    fn ancho_doble_conserva_columnas() {
        let s = snapshot(&term(10, 2, "a漢b✻"), &Theme::default());
        let cols: Vec<(u16, char, bool)> = s.lines[0].iter().map(|c| (c.col, c.ch, c.wide)).collect();
        assert_eq!(cols, [(0, 'a', false), (1, '漢', true), (3, 'b', false), (4, '✻', false)]);
        assert!(s.lines[1].is_empty(), "las celdas vacías con el fondo del tema no se emiten");
    }

    #[test]
    fn atributos_y_combinados() {
        let s = snapshot(&term(10, 2, "\x1b[1;3;4mx\x1b[0me\u{301}"), &Theme::default());
        let x = cell(&s, 0, 0);
        assert!(x.bold && x.italic && x.underline);
        assert_eq!(cell(&s, 0, 1).extra.as_deref(), Some("\u{301}"));
    }

    #[test]
    fn hipervinculos_osc8() {
        let osc = |uri: &str| format!("\x1b]8;;{uri}\x1b\\");
        let t = term(20, 2, &format!("a {}ver 漢{} z\r\n{}y{}", osc("https://a.b"), osc(""), osc("file:///x"), osc("")));
        let s = snapshot(&t, &Theme::default());
        assert_eq!(s.hyperlinks, [(0, 2, 7, "https://a.b".to_string()), (1, 0, 0, "file:///x".to_string())]);
    }

    #[test]
    fn las_marcas_de_orden_no_son_enlaces() {
        let s = snapshot(&term(20, 2, "\x1b]8;;arusty:prompt\x1b\\$ \x1b]8;;arusty:cmd\x1b\\ls\x1b]8;;\x1b\\"), &Theme::default());
        assert!(s.hyperlinks.is_empty(), "{:?}", s.hyperlinks);
    }

    #[test]
    fn cursor_y_seleccion() {
        let mut t = term(10, 3, "hola\r\nmundo");
        let s = snapshot(&t, &Theme::default());
        assert_eq!(s.cursor.map(|c| (c.0, c.1)), Some((1, 5)));
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(1)), Side::Left);
        sel.update(Point::new(Line(1), Column(2)), Side::Right);
        t.selection = Some(sel);
        let s = snapshot(&t, &Theme::default());
        assert_eq!(s.selection, [(0, 1, 9), (1, 0, 2)]);
        let t = term(10, 3, "\x1b[?25l");
        assert_eq!(snapshot(&t, &Theme::default()).cursor, None, "cursor oculto");
    }
}
