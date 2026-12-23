//! Tablas de los mensajes y del visor: el ancho de cada columna sale de su contenido y las celdas bajan de línea. Un clic
//! en una cabecera ordena las filas sin tocar el Markdown. Dos botones la copian para Slack o para una hoja de cálculo y, si
//! lleva números, otro la enseña como gráfica (`chart::from_table`), sin gastar tokens. En el chat, un clic en una celda la cita.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{ScrollArea, Sense, Shape, Stroke, UiBuilder, Vec2, pos2, vec2};

use crate::config::Theme;
use crate::markdown::Span;
use crate::skins::Skin;
use crate::themes::{mix, scale::{S1, S2, SMALL}};
use crate::viewer::{rgb, small_button, small_copy_button, spans_job, spans_ui};

type Cell = Vec<Span>;

/// Columna por la que se ordena y si va al revés.
type Sort = Option<(usize, bool)>;

/// Lo medido de una tabla, guardado en la memoria de egui: solo se vuelve a medir si cambian el texto o la letra.
#[derive(Clone)]
struct Measured {
    key: u64,
    /// Ancho de cada columna sin partir líneas y el de su palabra más larga.
    natural: Arc<[f32]>,
    min: Arc<[f32]>,
    sort: Sort,
    /// Las filas en el orden en que se pintan.
    order: Arc<[usize]>,
    /// La gráfica de sus números, con las filas en ese orden; `None` si no hay nada que comparar.
    chart: Option<Arc<crate::chart::Chart>>,
    /// Bytes de cada celda, fila a fila, lo que ocupa uno en cada columna y alto de una línea: con ellos se calcula el alto de
    /// una fila sin pintarla.
    bytes: Arc<[u32]>,
    per_byte: Arc<[f32]>,
    line: f32,
    heights: Arc<Mutex<Heights>>,
}

/// Alto de cada fila (en el orden del mensaje) con las columnas de `cols`: el pintado o, si aún no se ha visto, uno calculado.
#[derive(Default)]
struct Heights {
    cols: Vec<f32>,
    rows: Vec<(f32, bool)>,
}

/// Con más filas, solo se miden las celdas más largas de cada columna y las filas que se ven.
const MEASURE_ALL: usize = 200;
/// Celdas de cada columna que se miden entonces: las de más bytes y las de la palabra más larga.
const LONGEST: usize = 6;

/// Bytes de una celda y los de su trozo más largo que no se parte, como `text_widths`.
fn cell_bytes(cell: &[Span]) -> (u32, u32) {
    let (mut all, mut word, mut longest) = (0, 0, 0);
    for b in cell.iter().flat_map(|s| s.text.as_bytes()) {
        (all, word) = (all + 1, word + 1);
        longest = longest.max(word);
        if matches!(b, b' ' | b'\t' | b'\n' | b'/' | b'\\') {
            word = 0;
        }
    }
    (all, longest)
}

/// Las filas cuyas celdas hay que medir en cada columna.
fn sample(sizes: &[(u32, u32)], cols: usize) -> Vec<Vec<usize>> {
    let rows = sizes.len() / cols.max(1);
    (0..cols)
        .map(|c| {
            if rows <= MEASURE_ALL {
                return (0..rows).collect();
            }
            let mut out = vec![];
            for key in [|s: (u32, u32)| s.0, |s: (u32, u32)| s.1] {
                let mut all: Vec<usize> = (0..rows).collect();
                all.select_nth_unstable_by_key(LONGEST, |&r| std::cmp::Reverse(key(sizes[r * cols + c])));
                out.extend(&all[..LONGEST]);
            }
            out
        })
        .collect()
}

/// Texto de una celda en una sola línea.
fn plain(cell: &[Span]) -> String {
    cell.iter().map(|s| s.text.as_str()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Ancho de la línea más larga y el del trozo más largo que no se parte: una palabra o, en una ruta, lo que hay entre dos `/`.
pub fn text_widths(galley: &egui::Galley) -> (f32, f32) {
    let (mut line, mut word) = (0f32, 0f32);
    for row in &galley.rows {
        let mut from = 0.0;
        for g in &row.glyphs {
            let end = g.pos.x + g.advance_width;
            line = line.max(end);
            // Con el espacio de detrás: si no cabe, egui parte la palabra por un signo en vez de por él.
            word = word.max(end - from);
            if g.chr.is_whitespace() || matches!(g.chr, '/' | '\\') {
                from = end;
            }
        }
    }
    (line, word)
}

/// Reparte `avail` entre las columnas: cada una recibe su palabra más larga (`min`) y lo que sobra va según lo que le
/// falta para no partir líneas (`natural`). `false` si ni las palabras más largas caben: la tabla se desplaza.
pub fn widths(natural: &[f32], min: &[f32], avail: f32) -> (Vec<f32>, bool) {
    let (need, least): (f32, f32) = (natural.iter().sum(), min.iter().sum());
    if need <= avail {
        return (natural.to_vec(), true);
    }
    if least > avail {
        // Desplazándose, una columna de texto no crece más que media vista.
        return (natural.iter().zip(min).map(|(n, m)| m.max(n.min(avail / 2.0))).collect(), false);
    }
    let k = (avail - least) / (need - least);
    (natural.iter().zip(min).map(|(n, m)| m + (n - m) * k).collect(), true)
}

/// Cuánto vale una unidad frente a la menor de las suyas: así 1,5 GB va detrás de 512 MB.
pub fn unit(u: &str) -> f64 {
    match u {
        "µs" | "us" => 1e-6,
        "ms" => 1e-3,
        "min" => 60.0,
        "h" => 3600.0,
        "d" | "día" | "días" => 86400.0,
        "k" | "K" | "KB" | "kB" | "KiB" => 1e3,
        "M" | "MB" | "MiB" => 1e6,
        "G" | "GB" | "GiB" => 1e9,
        "T" | "TB" | "TiB" => 1e12,
        _ => 1.0,
    }
}

/// Caracteres de una celda a partir de los que no se busca un número, y cantidades que se suman (`1 d 2 h 5 min`).
const MAX_NUMBER: usize = 64;
const MAX_PARTS: usize = 3;

/// El número con el que empieza `s`, con su unidad: `12,5 ms`, `-3`, `~1.239`, `4,20 $`, `45 %`, `1 h 20 min`. `None` si no
/// es una cantidad (una fecha, una versión, una ruta). `dot_decimal`: en `1.239` el punto separa decimales, no miles.
fn number(s: &str, dot_decimal: bool) -> Option<f64> {
    if s.chars().nth(MAX_NUMBER).is_some() {
        return None;
    }
    let (sign, s) = signed(s);
    let (mut total, mut last, mut rest) = quantity(s, dot_decimal)?;
    // `1 h 20 min`: se suma lo que sigue mientras cada unidad de tiempo sea menor que la anterior.
    let rank = |u: &str| ["d", "h", "min", "s"].iter().position(|x| *x == u);
    for _ in 1..MAX_PARTS {
        let Some((value, unit, after)) = quantity(rest, dot_decimal) else { break };
        if !matches!((rank(last), rank(unit)), (Some(a), Some(b)) if a < b) {
            break;
        }
        total += value;
        (last, rest) = (unit, after);
    }
    Some(sign * total)
}

/// Una cantidad de una celda: su valor en la unidad menor, el nombre de su unidad y cuánto vale una.
#[derive(Clone, Debug, PartialEq)]
pub struct Amount {
    pub value: f64,
    pub unit: String,
    pub each: f64,
}

/// La cantidad de una celda, si no lleva nada más: `3 de 5`, `1e5` y `12 y 14` no lo son; `12 ms (p95)`, sí.
pub fn amount(s: &str, dot_decimal: bool) -> Option<Amount> {
    let value = number(s.trim(), dot_decimal)?;
    let (_, u, rest) = quantity(signed(s).1, dot_decimal)?;
    let symbol = s.chars().find(|c| matches!(c, '%' | '$' | '€'));
    let rest = rest.trim_start_matches(['%', '$', '€', ' ']).split('(').next().unwrap_or_default().trim();
    // `1 h 20 min`, pero no `2 h - 3 h` ni `2 h / 5`.
    let time = matches!(u, "d" | "h" | "min") && rest.split_whitespace().all(|w| {
        let w = w.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ','));
        matches!(w, "" | "h" | "min" | "s")
    });
    if matches!(u, "de" | "of" | "a" | "y" | "x" | "e" | "E") || (!time && rest.contains(|c: char| c.is_ascii_digit())) || rest.chars().count() > 24 {
        return None;
    }
    let mut name = u.to_string();
    name.extend(symbol);
    if !rest.is_empty() && !time {
        name = format!("{name} {rest}").trim().to_string();
    }
    Some(Amount { value, unit: name, each: unit(u) })
}

/// En estas celdas, un punto separa decimales y no miles: una es como `1.5` y ninguna lleva coma decimal.
pub fn dot_decimal<'a>(texts: impl Iterator<Item = &'a str> + Clone) -> bool {
    let has = |sep: char| {
        texts.clone().any(|t| {
            let n: String = t.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || matches!(c, '.' | ',')).collect();
            let n = n.trim_end_matches(['.', ',']);
            n.matches(['.', ',']).count() == 1 && n.contains(sep) && !thousands(n, sep)
        })
    };
    has('.') && !has(',')
}

/// El signo de `s` y lo que sigue, sin lo que va delante de una cifra (`~`, `<`, `$`…).
fn signed(s: &str) -> (f64, &str) {
    let s = s.trim().trim_start_matches(['~', '≈', '<', '>', '≤', '≥', '$', '€', '#', ' ']);
    let (sign, s) = match s.strip_prefix(['-', '−', '–']) {
        Some(rest) => (-1.0, rest),
        None => (1.0, s.strip_prefix('+').unwrap_or(s)),
    };
    (sign, s.trim_start_matches(['$', '€', ' ']))
}

/// La cantidad con la que empieza `s` (ya multiplicada por su unidad), el nombre de la unidad y lo que sigue.
fn quantity(s: &str, dot_decimal: bool) -> Option<(f64, &str, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',').unwrap_or(s.len());
    let digits = s[..end].trim_end_matches(['.', ',']);
    if !digits.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let (dots, commas) = (digits.matches('.').count(), digits.matches(',').count());
    // Separador de los decimales; el otro, si lo hay, separa miles.
    let decimal = match (dots, commas) {
        (0, 1) => Some(','),
        (0, _) => None,
        (1, 0) if dot_decimal || digits.starts_with("0.") || !thousands(digits, '.') => Some('.'),
        (_, 0) => None,
        _ if digits.rfind('.') > digits.rfind(',') => Some('.'),
        _ => Some(','),
    };
    let (whole, fraction) = decimal.and_then(|d| digits.rsplit_once(d)).unwrap_or((digits, ""));
    let sep = if decimal == Some('.') { ',' } else { '.' };
    // `2.1.354` no agrupa los miles de tres en tres: es una versión.
    let other = if decimal.is_none() && commas > 0 { ',' } else { sep };
    if whole.contains(other) && !thousands(whole, other) {
        return None;
    }
    let value: f64 = format!("{}.{fraction}0", whole.replace(other, "")).parse().ok()?;
    let rest = &s[digits.len()..];
    // Detrás solo puede venir el final, un espacio, un signo de cierre o una unidad pegada: `2026-12-22` y `3/4` no son cantidades.
    if rest.starts_with(['-', '/', ':', '_']) {
        return None;
    }
    let rest = rest.trim_start();
    let u = &rest[..rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len())];
    Some((value * unit(u), u, rest[u.len()..].trim_start()))
}

/// `1.239` y `12.000.000`: grupos de tres cifras separados por `sep`, con un primer grupo de una a tres.
fn thousands(s: &str, sep: char) -> bool {
    let mut groups = s.split(sep);
    groups.next().is_some_and(|g| (1..=3).contains(&g.len())) && groups.all(|g| g.len() == 3)
}

/// Orden de las filas por la columna de `sort`: los números, por su valor; después los textos, sin mirar mayúsculas; las
/// celdas vacías (o con una raya) van siempre al final. Las filas iguales se quedan en el orden del mensaje.
fn order(rows: &[Vec<Cell>], sort: Sort) -> Vec<usize> {
    let Some((col, desc)) = sort else { return (0..rows.len()).collect() };
    order_texts(rows.iter().map(|r| r.get(col).map(|c| plain(c)).unwrap_or_default()).collect(), desc)
}

/// `t` es solo una cantidad, con su unidad si la lleva (para ponerla a la derecha).
pub(crate) fn is_amount(t: &str) -> bool {
    number(t, false).is_some() && t.chars().filter(|c| c.is_alphabetic()).count() <= 3
}

/// El orden de `order` para los textos de una columna.
pub(crate) fn order_texts(texts: Vec<String>, desc: bool) -> Vec<usize> {
    let mut out: Vec<usize> = (0..texts.len()).collect();
    let dot = dot_decimal(texts.iter().map(String::as_str));
    let keys: Vec<(u8, f64, String)> = texts
        .into_iter()
        .map(|t| match number(&t, dot) {
            _ if t.is_empty() || matches!(t.as_str(), "-" | "–" | "—") => (2, 0.0, String::new()),
            Some(n) => (0, n, String::new()),
            None => (1, 0.0, t.to_lowercase()),
        })
        .collect();
    out.sort_by(|&a, &b| {
        let (a, b) = (&keys[a], &keys[b]);
        let by = a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then_with(|| a.2.cmp(&b.2));
        if desc && a.0 < 2 && b.0 < 2 { by.reverse() } else { by }
    });
    out
}

/// Ancho máximo de una columna de `slack`, en caracteres: una celda más larga se sale en vez de ensanchar las demás.
const MAX_PAD: usize = 200;

/// La tabla alineada con espacios dentro de una valla: Slack no tiene tablas y así las columnas cuadran.
fn slack(header: &[Cell], rows: &[Vec<Cell>], order: &[usize]) -> String {
    let line = |r: &[Cell]| -> Vec<String> { (0..header.len()).map(|c| r.get(c).map(|c| plain(c).replace("```", "'''")).unwrap_or_default()).collect() };
    let lines: Vec<Vec<String>> = std::iter::once(line(header)).chain(order.iter().map(|&r| line(&rows[r]))).collect();
    let width: Vec<usize> = (0..header.len()).map(|c| lines.iter().map(|l| l[c].chars().count()).max().unwrap_or(0).min(MAX_PAD)).collect();
    let mut out = String::from("```\n");
    for (n, l) in lines.iter().enumerate() {
        // A mano: `format!("{t:<w$}")` entra en pánico con anchos de más de 65.535.
        let text = l.iter().zip(&width).map(|(t, &w)| t.clone() + &" ".repeat(w.saturating_sub(t.chars().count()))).collect::<Vec<_>>().join("  ");
        out.push_str(text.trim_end());
        out.push('\n');
        if n == 0 {
            out.push_str(&width.iter().map(|&w| "-".repeat(w)).collect::<Vec<_>>().join("  "));
            out.push('\n');
        }
    }
    out + "```"
}

/// `text` para una hoja de cálculo: con `'` delante si al pegarla sería una fórmula. Un número con signo (`-3`, `+2 %`) no lo es,
/// ni una raya sola. Con comillas va entera entre comillas y las suyas, dobles: la hoja las quitaría al leerla, y
/// `"=1+1"` quedaría como una fórmula.
fn no_formula(text: String) -> String {
    // `-3+A1` empieza por un número y es una fórmula: detrás del signo solo valen cifras, letras y símbolos de unidad.
    let amount = |t: &str| number(t, false).is_some() && t.chars().skip(1).all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | ',' | '%' | '$' | '€'));
    let first = text.trim_start_matches(|c: char| c == '"' || c.is_whitespace());
    let text = if first.starts_with(['=', '@', '+', '-']) && first != "-" && !amount(first) { format!("'{text}") } else { text };
    if text.contains('"') { format!("\"{}\"", text.replace('"', "\"\"")) } else { text }
}

/// La tabla con un tabulador entre columnas: una hoja de cálculo la pega en celdas.
fn tabs(header: &[Cell], rows: &[Vec<Cell>], order: &[usize]) -> String {
    let line = |r: &[Cell]| r.iter().map(|c| no_formula(plain(c))).collect::<Vec<_>>().join("\t");
    std::iter::once(line(header)).chain(order.iter().map(|&r| line(&rows[r]))).collect::<Vec<_>>().join("\n")
}

/// Pinta `add` con una barra horizontal que se ve siempre: lo que sigue a la derecha no pasa desapercibido.
pub fn wide<R>(ui: &mut egui::Ui, id: egui::Id, theme: &Theme, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.spacing_mut().scroll = egui::style::ScrollStyle { foreground_color: true, ..egui::style::ScrollStyle::solid() };
        // La barra, del color del texto de la skin y atenuada.
        let bar = rgb(mix(theme.background, theme.foreground, 0.5));
        ui.visuals_mut().widgets.inactive.fg_stroke.color = bar;
        ScrollArea::horizontal().id_salt(id).show(ui, add).inner
    })
    .inner
}

/// La gráfica de la tabla con las filas en el orden de `order`.
fn chart(header: &[Cell], rows: &[Vec<Cell>], order: &[usize]) -> Option<Arc<crate::chart::Chart>> {
    let names: Vec<String> = header.iter().map(|c| plain(c)).collect();
    // Con más filas solo se dibujan las primeras: basta con una de más para decirlo.
    let texts: Vec<Vec<String>> = order.iter().take(crate::chart::MAX_BARS).map(|&r| rows[r].iter().map(|c| plain(c)).collect()).collect();
    let cells: Vec<Vec<&str>> = texts.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
    crate::chart::from_table(&names, &cells, rows.len()).map(Arc::new)
}

/// Lo que se cita al señalar la celda `c` de una fila: la fila, la columna y su texto.
fn cell_quote(header: &[Cell], row: &[Cell], c: usize) -> String {
    let (name, column, text) = (row.first().map(|x| plain(x)).unwrap_or_default(), header.get(c).map(|x| plain(x)).unwrap_or_default(), plain(&row[c]));
    match (c, name.is_empty(), column.is_empty()) {
        (0, ..) | (_, true, true) => text,
        (_, false, true) => format!("{name}: {text}"),
        (_, true, false) => format!("{column}: {text}"),
        _ => format!("{name} · {column}: {text}"),
    }
}

/// Pinta la tabla `i` y sus botones. Devuelve el enlace pulsado o, en el chat, la celda señalada.
pub fn table_ui(ui: &mut egui::Ui, i: usize, header: &[Cell], rows: &[Vec<Cell>], size: f32, theme: &Theme, skin: Option<Skin>) -> Option<String> {
    let id = ui.scope_id().with(("tabla", i));
    let gap = size;
    let arrow = size * 0.9;
    let mut h = std::hash::DefaultHasher::new();
    (size.to_bits(), ui.pixels_per_point().to_bits(), egui::TextStyle::Body.resolve(ui.style()).family).hash(&mut h);
    for cell in header.iter().chain(rows.iter().flatten()) {
        cell.len().hash(&mut h);
        cell.iter().for_each(|s| (&s.text, s.code).hash(&mut h));
    }
    let key = h.finish();
    let before = ui.data(|d| d.get_temp::<Measured>(id));
    let mut m = match before {
        Some(m) if m.key == key => m,
        before => {
            let (mut natural, mut min) = (vec![0f32; header.len()], vec![0f32; header.len()]);
            let sizes: Vec<(u32, u32)> = rows.iter().flat_map(|r| (0..header.len()).map(|c| r.get(c).map_or((0, 0), |cell| cell_bytes(cell)))).collect();
            let mut line = size;
            for (c, picked) in sample(&sizes, header.len()).into_iter().enumerate() {
                for (head, cell) in std::iter::once((true, &header[c])).chain(picked.into_iter().filter_map(|r| Some((false, rows[r].get(c)?)))) {
                    let mut job = spans_job(ui, cell, size, head, theme).0;
                    job.wrap.max_width = f32::INFINITY;
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    line = line.max(galley.size().y);
                    let (all, word) = text_widths(&galley);
                    // Un punto de más: con el ancho justo, el redondeo partiría la línea. La cabecera deja sitio a su flecha.
                    let extra = if head { arrow } else { 1.0 };
                    natural[c] = natural[c].max(all.ceil() + extra);
                    min[c] = min[c].max(word.ceil() + extra);
                }
            }
            let longest = |c: usize| sizes.iter().skip(c).step_by(header.len()).map(|s| s.0).max().unwrap_or(0).max(1);
            let per_byte = natural.iter().enumerate().map(|(c, n)| n / longest(c) as f32).collect();
            let sort = before.and_then(|m| m.sort).filter(|s| s.0 < header.len());
            let order: Arc<[usize]> = order(rows, sort).into();
            let m = Measured { key, natural: natural.into(), min: min.into(), sort, chart: chart(header, rows, &order), order, bytes: sizes.iter().map(|s| s.0).collect(), per_byte, line, heights: Default::default() };
            ui.data_mut(|d| d.insert_temp(id, m.clone()));
            m
        }
    };
    let gaps = gap * header.len().saturating_sub(1) as f32 + S1 * 2.0;
    let (cols, fits) = widths(&m.natural, &m.min, (ui.available_width() - gaps).max(1.0));
    let total = cols.iter().sum::<f32>() + gaps;
    // La cabecera lleva los colores de las franjas de la skin.
    let (band, on_band) = match skin {
        Some(s) => {
            let c = crate::skins::chrome(s, theme, &crate::themes::palette(theme));
            (c.band_bg, c.band_fg)
        }
        None => (mix(theme.background, theme.foreground, 0.12), theme.foreground),
    };
    let mut head_theme = theme.clone();
    (head_theme.background, head_theme.foreground) = (band, on_band);
    let line = rgb(mix(theme.background, theme.foreground, 0.25));
    let mut sorted = None;
    let pad = size * 0.2;
    let heights = m.heights.clone();
    let mut heights = heights.lock().unwrap_or_else(PoisonError::into_inner);
    if heights.cols != cols {
        let lines = |r: usize, c: usize| (m.bytes[r * cols.len() + c] as f32 * m.per_byte[c] / cols[c].max(1.0) - 0.01).ceil();
        let row = |r: usize| (0..cols.len()).map(|c| lines(r, c)).fold(1.0, f32::max);
        *heights = Heights { rows: (0..rows.len()).map(|r| (row(r) * m.line + pad * 2.0, false)).collect(), cols: cols.clone() };
    }
    let mut paint = |ui: &mut egui::Ui| {
        let mut clicked = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        let (start, clip) = (ui.cursor().min, ui.clip_rect());
        let mut y = start.y;
        for r in 0..=rows.len() {
            // Solo se pintan las filas que se ven; en una tabla corta, también las que falta medir.
            if r > 0 {
                let (h, known) = heights.rows[m.order[r - 1]];
                if (known || rows.len() > MEASURE_ALL) && (y + h < clip.top() || y > clip.bottom()) {
                    y += h;
                    continue;
                }
            }
            let (cells, theme) = if r == 0 { (header, &head_theme) } else { (rows[m.order[r - 1]].as_slice(), theme) };
            let top = pos2(start.x, y);
            let back = ui.painter().add(Shape::Noop);
            let (mut x, mut bottom) = (top.x + S1, top.y + pad + size);
            for (c, &w) in cols.iter().enumerate() {
                let rect = egui::Rect::from_min_size(pos2(x, top.y + pad), vec2(if r == 0 { w - arrow } else { w } + 1.0, size));
                let mut cell_ui = ui.new_child(UiBuilder::new().scope_id(id.with(("celda", r, c))).max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
                if let Some(cell) = cells.get(c) {
                    clicked = spans_ui(&mut cell_ui, cell, size, r == 0, true, theme).or(clicked.take());
                }
                bottom = bottom.max(cell_ui.min_rect().bottom());
                x += w + gap;
            }
            let row = egui::Rect::from_min_max(top, pos2(top.x + total, bottom + pad));
            y = row.bottom();
            if r > 0 {
                heights.rows[m.order[r - 1]] = (row.height(), true);
                // Como en la cabecera, solo pide el clic: arrastrar sigue marcando texto, y un enlace se queda con el suyo.
                let mut x = top.x + S1;
                for (c, &w) in cols.iter().enumerate().filter(|_| skin.is_some()) {
                    let rect = egui::Rect::from_min_max(pos2(x - gap * 0.4, row.top()), pos2(x + w + gap * 0.4, row.bottom()));
                    x += w + gap;
                    if cells.get(c).is_none_or(|t| t.iter().all(|s| s.text.trim().is_empty()) || t.iter().any(|s| s.link.is_some())) {
                        continue;
                    }
                    let hit = ui.interact(rect, id.with(("citar", r, c)), Sense::click());
                    if hit.hovered() {
                        ui.painter().rect_stroke(rect.shrink(1.0), 0.0, Stroke::new(1.0, rgb(mix(theme.background, theme.foreground, 0.55))), egui::StrokeKind::Inside);
                    }
                    if hit.on_hover_text("Clic: citarlo en tu mensaje").clicked() {
                        clicked = Some(crate::figure::cite(&cell_quote(header, cells, c)));
                    }
                }
            }
            if r == 0 {
                ui.painter().set(back, Shape::rect_filled(row, 0.0, rgb(band)));
                let mut x = row.left() + S1;
                for (c, &w) in cols.iter().enumerate() {
                    let rect = egui::Rect::from_min_max(pos2(x, row.top()), pos2(x + w, row.bottom()));
                    x += w + gap;
                    if let Some((_, desc)) = m.sort.filter(|s| s.0 == c) {
                        paint_arrow(ui.painter(), pos2(rect.right() - arrow * 0.4, rect.top() + pad + size * 0.6), size * 0.3, desc, rgb(on_band));
                    }
                    // Encima del texto solo pide el clic: arrastrar sigue seleccionando. Un enlace en la cabecera se queda con el suyo.
                    if header[c].iter().any(|s| s.link.is_some()) {
                        continue;
                    }
                    let hit = ui.interact(rect, id.with(("ordenar", c)), Sense::click());
                    if hit.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Ordenar por esta columna").clicked() {
                        sorted = Some(match m.sort {
                            Some((k, false)) if k == c => Some((c, true)),
                            Some((k, true)) if k == c => None,
                            _ => Some((c, false)),
                        });
                    }
                }
            } else {
                if r % 2 == 0 {
                    ui.painter().set(back, Shape::rect_filled(row, 0.0, rgb(theme.foreground).gamma_multiply(0.06)));
                }
                if skin.is_some_and(crate::skins::Skin::is_pixel) {
                    ui.painter().hline(row.x_range(), row.bottom() - 1.0, Stroke::new(crate::skins::PIXEL_LINE, crate::conversation_view::pix::tool_border()));
                } else if r == rows.len() {
                    ui.painter().hline(row.x_range(), row.bottom(), Stroke::new(1.0, line));
                }
            }
        }
        ui.advance_cursor_after_rect(egui::Rect::from_min_max(start, pos2(start.x + total, y)));
        clicked
    };
    let as_chart = id.with("como-grafica");
    let mut drawn = m.chart.is_some() && ui.available_width() >= crate::figure::MIN_W && ui.data(|d| d.get_temp::<bool>(as_chart)).unwrap_or(*CHARTS);
    let clicked = match m.chart.clone().filter(|_| drawn) {
        Some(c) => {
            let scene = crate::figure::memo(ui, id.with("grafica"), (key, m.sort), size, |avail| Some(c.place(ui, avail, size * 0.92)));
            let ink = crate::figure::ink(theme, skin, rgb(theme.background));
            scene.and_then(|s| s.show(ui, id.with("grafica-ancha"), theme, &ink))
        }
        None => ui.vertical(|ui| if fits { paint(ui) } else { wide(ui, id, theme, paint) }).inner,
    };
    if let Some(sort) = sorted {
        m.sort = sort;
        m.order = order(rows, sort).into();
        m.chart = chart(header, rows, &m.order);
        ui.data_mut(|d| d.insert_temp(id, m.clone()));
        ui.ctx().request_repaint();
    }
    ui.add_space(S1);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(S2);
        if m.chart.is_some() {
            let (table, picture) = ("Ver tabla", "Ver como gráfica");
            if small_button(ui, if drawn { table } else { picture }, picture, SMALL, theme, skin, None, false).clicked() {
                drawn = !drawn;
                ui.data_mut(|d| d.insert_temp(as_chart, drawn));
                ui.ctx().request_repaint();
            }
        }
        small_copy_button(ui, id.with("slack"), "Copiar para Slack", || slack(header, rows, &m.order), SMALL, theme, skin);
        small_copy_button(ui, id.with("hoja"), "Copiar tabla", || tabs(header, rows, &m.order), SMALL, theme, skin);
    });
    clicked
}

/// Pruebas: `ARUSTY_GRAFICAS=1` enseña como gráfica las tablas que se pueden dibujar, para capturarlas.
static CHARTS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("ARUSTY_GRAFICAS").is_some());

/// Triángulo del orden: hacia arriba, de menor a mayor. Las fuentes de egui no tienen esas flechas.
fn paint_arrow(p: &egui::Painter, c: egui::Pos2, r: f32, down: bool, color: egui::Color32) {
    let s = if down { 1.0 } else { -1.0 };
    p.add(Shape::convex_polygon(vec![c + vec2(-r, -r * 0.6 * s), c + vec2(r, -r * 0.6 * s), c + vec2(0.0, r * 0.8 * s)], color, Stroke::NONE));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::{Block, parse};

    fn table(md: &str) -> (Vec<Cell>, Vec<Vec<Cell>>) {
        match parse(md).into_iter().next() {
            Some(Block::Table { header, rows }) => (header, rows),
            b => panic!("{b:?}"),
        }
    }

    fn column(cells: &[&str]) -> Vec<Vec<Cell>> {
        cells.iter().map(|t| vec![vec![Span { text: t.to_string(), ..Default::default() }]]).collect()
    }

    /// Las celdas de `cells` ordenadas.
    fn sorted<'a>(cells: &[&'a str], desc: bool) -> Vec<&'a str> {
        order(&column(cells), Some((0, desc))).into_iter().map(|i| cells[i]).collect()
    }

    #[test]
    fn reparto_de_anchos() {
        assert_eq!(widths(&[50.0, 100.0], &[20.0, 30.0], 200.0), (vec![50.0, 100.0], true), "cabe sin partir");
        let (w, fits) = widths(&[50.0, 300.0], &[50.0, 40.0], 200.0);
        assert!(fits && w == [50.0, 150.0], "la columna corta no se parte y la larga se queda el resto: {w:?}");
        let (w, fits) = widths(&[300.0, 300.0], &[150.0, 80.0], 200.0);
        assert!(!fits && w[0] >= 150.0 && w[1] >= 80.0, "ni las palabras más largas caben: {w:?}");
    }

    #[test]
    fn ordena_numeros_como_numeros() {
        assert_eq!(sorted(&["10", "9", "100"], false), ["9", "10", "100"]);
        assert_eq!(sorted(&["10", "9", "100"], true), ["100", "10", "9"]);
        assert_eq!(sorted(&["12,5 ms", "3 ms", "1,2 s", "800 µs"], false), ["800 µs", "3 ms", "12,5 ms", "1,2 s"]);
        assert_eq!(sorted(&["1,5 GB", "512 MB", "90 KB"], false), ["90 KB", "512 MB", "1,5 GB"]);
        assert_eq!(sorted(&["1.239", "96", "12.000.000 tokens"], false), ["96", "1.239", "12.000.000 tokens"], "el punto separa miles");
        assert_eq!(sorted(&["1.239", "2.5", "0.62"], false), ["0.62", "1.239", "2.5"], "con un decimal en la columna, separa decimales");
        assert_eq!(sorted(&["-3 %", "+2 %", "~1 %"], false), ["-3 %", "~1 %", "+2 %"]);
        assert_eq!(sorted(&["1 h 20 min", "50 min", "1 h 5 min"], false), ["50 min", "1 h 5 min", "1 h 20 min"]);
        assert_eq!(sorted(&["1.234,56 €", "1,200.5"], false), ["1,200.5", "1.234,56 €"]);
    }

    #[test]
    fn ordena_textos_fechas_y_vacias() {
        assert_eq!(sorted(&["beta", "—", "Alfa", ""], false), ["Alfa", "beta", "—", ""]);
        assert_eq!(sorted(&["beta", "—", "Alfa"], true), ["beta", "Alfa", "—"], "las vacías, siempre al final");
        assert_eq!(sorted(&["2026-12-22", "2026-02-01"], false), ["2026-02-01", "2026-12-22"]);
        assert_eq!((number("2.1.354", false), number("3/4", false), number("v2", false)), (None, None, None));
        assert_eq!(order(&column(&["b", "a"]), None), [0, 1], "sin orden, el del mensaje");
    }

    #[test]
    fn copia_para_slack_y_para_una_hoja() {
        let (h, r) = table("| Opción | Qué |\n|---|---|\n| A | `uno` y **dos** |\n| Bé | x |\n");
        let o = [1, 0];
        assert_eq!(slack(&h, &r, &o), "```\nOpción  Qué\n------  ---------\nBé      x\nA       uno y dos\n```");
        assert_eq!(tabs(&h, &r, &o), "Opción\tQué\nBé\tx\nA\tuno y dos");
    }

    #[test]
    fn una_celda_no_se_pega_como_formula() {
        let f = |t: &str| no_formula(t.to_string());
        assert_eq!(f("\"=1+1\""), "\"'\"\"=1+1\"\"\"", "entre comillas también es una fórmula al pegarla");
        assert_eq!(f("=HYPERLINK(\"http://x\")"), "\"'=HYPERLINK(\"\"http://x\"\")\"");
        assert_eq!(f("di \"hola\""), "\"di \"\"hola\"\"\"", "las comillas de un texto se conservan");
        for t in ["=1+1", "@SUM(A1)", "+A1", "-A1", "-3+A1", "+2*cmd|' /C x'!A0", "=3"] {
            assert_eq!(f(t), format!("'{t}"));
        }
        for t in ["-3", "+2 %", "-1.234,5 ms", "-4,20 €", "-", "texto", "a=b", "3-2"] {
            assert_eq!(f(t), t);
        }
        let (h, r) = table("| =a | b |\n|---|---|\n| =1+1 | -3 |\n");
        assert_eq!(tabs(&h, &r, &[0]), "'=a\tb\n'=1+1\t-3");
    }

    #[test]
    fn duraciones_compuestas_con_tope() {
        let n = |t: &str| number(t, false);
        assert_eq!((n("1 h 5 min"), n("1 d 2 h 5 min"), n("-1 h 5 min")), (Some(3900.0), Some(93900.0), Some(-3900.0)));
        assert_eq!(n("1 d 1 h 1 min 1 s"), Some(90060.0), "tres partes como mucho");
        assert_eq!((n("5 min 1 h"), n("1 h 1 h"), n("1 h 20")), (Some(300.0), Some(3600.0), Some(3600.0)), "solo unidades menores");
        assert_eq!((n(&"9".repeat(64)).is_some(), n(&"9".repeat(65)), n(&"1 h ".repeat(200_000))), (true, None, None));
    }

    #[test]
    fn slack_con_una_celda_enorme() {
        let long = "x".repeat(100_000);
        let (h, r) = table(&format!("| a | b |\n|---|---|\n| {long} | 1 |\n| y | 2 |\n"));
        let t = slack(&h, &r, &[0, 1]);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[1].len(), MAX_PAD + 3);
        assert_eq!(lines[3], format!("{long}  1"), "la celda larga sale entera");
        assert_eq!(lines[4], format!("y{}2", " ".repeat(MAX_PAD + 1)));
    }

    /// Una tabla de cinco columnas con una ruta cabe en 420 puntos en todas las skins y en el visor, un clic en la cabecera
    /// la ordena y el texto se sigue seleccionando con el ratón.
    #[test]
    fn cabe_ordena_y_se_selecciona() {
        use egui::{Event, PointerButton, RawInput, Rect};
        let (h, r) = table(
            "| Id | Qué cambia | Fichero | Riesgo | Min |\n|---|---|---|---|---|\n| A | Guardar el id de la petición avisada | `crates/arusty/src/app_savings.rs` | Ninguno | 10 |\n| B | Revisar menos | `crates/arusty/src/live.rs` | Llega tarde | 2 |\n",
        );
        let theme = Theme::default();
        for skin in [None, Some(Skin::Clasico), Some(Skin::Terminal), Some(Skin::Retro), Some(Skin::Pixel), Some(Skin::PixelNew), Some(Skin::Cosmic)] {
            let ctx = egui::Context::default();
            let run = |events: Vec<Event>| {
                let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 600.0))), events, ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    table_ui(ui, 0, &h, &r, 13.0, &theme, skin);
                });
                out.textures_delta.clear();
                let texts: Vec<(String, Rect)> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Text(t) => Some((t.galley.text().to_string(), Rect::from_min_size(t.pos, t.galley.size()))),
                    _ => None,
                }).collect();
                let copied = out.platform_output.commands.into_iter().find_map(|c| match c {
                    egui::OutputCommand::CopyText(t) => Some(t),
                    _ => None,
                });
                (texts, copied)
            };
            let at = |texts: &[(String, Rect)], t: &str| texts.iter().find(|x| x.0 == t).unwrap_or_else(|| panic!("{skin:?}: falta {t}")).1;
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            run(vec![]);
            let (texts, _) = run(vec![]);
            assert!(texts.iter().all(|(t, r)| r.right() <= 421.0 || panic!("{skin:?}: «{t}» se sale: {r:?}")));
            assert!(at(&texts, "10").top() < at(&texts, "2").top());
            let p = at(&texts, "Min").center();
            run(vec![Event::PointerMoved(p), button(p, true)]);
            run(vec![button(p, false)]);
            let (texts, _) = run(vec![]);
            assert!(at(&texts, "2").top() < at(&texts, "10").top(), "{skin:?}: ordenada por minutos");
            let w = at(&texts, "Ninguno");
            let (a, b) = (w.left_center() + vec2(1.0, 0.0), w.right_center());
            run(vec![Event::PointerMoved(a), button(a, true)]);
            run(vec![Event::PointerMoved(b)]);
            run(vec![button(b, false)]);
            let (_, copied) = run(vec![Event::Copy]);
            assert_eq!(copied.as_deref(), Some("Ninguno"), "{skin:?}");
            // Los botones de copiar: pulsarlos bloqueaba Arusty.
            for (label, start) in [("Copiar tabla", "Id\tQué cambia"), ("Copiar para Slack", "```")] {
                let (texts, _) = run(vec![]);
                let p = texts.iter().find(|t| t.0.to_lowercase().contains(&label.to_lowercase())).unwrap_or_else(|| panic!("{skin:?}: falta {label}")).1.center();
                run(vec![Event::PointerMoved(p), button(p, true)]);
                let (_, copied) = run(vec![button(p, false)]);
                assert!(copied.as_deref().is_some_and(|c| c.starts_with(start)), "{skin:?}: {label}: {copied:?}");
                assert!(run(vec![]).0.iter().any(|t| t.0.to_lowercase().contains("copiado")), "{skin:?}: {label} dice que se ha copiado");
            }
        }
    }

    /// Una tabla de 10.000 filas abre y se desplaza sin pintar las que no se ven; las que se ven están donde deben.
    #[test]
    fn una_tabla_enorme_solo_pinta_lo_que_se_ve() {
        let md: String = (0..10_000).map(|i| format!("| fila {i} | valor {i} | un texto algo más largo {i} | {i} ms |\n")).collect();
        let (h, r) = table(&format!("| a | b | c | d |\n|---|---|---|---|\n{md}"));
        let theme = Theme::default();
        let ctx = egui::Context::default();
        let frame = |rows: &[Vec<Cell>], scroll: f32| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(700.0, 600.0))), ..Default::default() };
            let start = std::time::Instant::now();
            let mut height = 0.0;
            let mut out = ctx.run_ui(input, |ui| {
                height = ScrollArea::vertical().vertical_scroll_offset(scroll).show(ui, |ui| table_ui(ui, 0, &h, rows, 13.0, &theme, None)).content_size.y;
            });
            let took = start.elapsed();
            out.textures_delta.clear();
            let texts: Vec<String> = out.shapes.iter().filter_map(|s| if let Shape::Text(t) = &s.shape { Some(t.galley.text().to_string()) } else { None }).collect();
            (took, height, texts)
        };
        frame(&r[..3], 0.0); // las fuentes se cargan la primera vez
        let (first, height, texts) = frame(&r, 0.0);
        let (next, _, _) = frame(&r, 0.0);
        eprintln!("10.000 filas: el primer frame, {first:?}; los demás, {next:?}");
        assert!(texts.len() < 400 && texts.iter().any(|t| t == "fila 0"), "{}", texts.len());
        let (_, same, texts) = frame(&r, height / 2.0);
        assert!((same - height).abs() < 40.0 && texts.iter().any(|t| t == "fila 5000"), "{height} {same} {texts:?}");
        // Con margen para una máquina cargada: antes, el primer frame tardaba 15 s y los demás 1 s.
        assert!(first < std::time::Duration::from_secs(2) && next < std::time::Duration::from_millis(500), "{first:?} {next:?}");
    }

    /// Un clic en una celda la cita; en el visor, que no tiene cuadro de escribir, no hace nada. «Ver como gráfica» cambia la tabla por
    /// su dibujo y vuelve.
    #[test]
    fn una_celda_se_cita_y_la_tabla_se_ve_como_grafica() {
        use crate::figure::tests::{frame, press};
        let (h, r) = table("| Opción | Riesgo | Min |\n|---|---|---|\n| A | Ninguno | 10 |\n| B | Llega tarde | 2 |\n");
        for skin in crate::figure::tests::SKINS {
            let ctx = egui::Context::default();
            let run = |events: Vec<egui::Event>| {
                let mut out = None;
                let texts = frame(&ctx, 420.0, events, |ui| out = table_ui(ui, 0, &h, &r, 13.0, &Theme::default(), skin));
                (texts, out)
            };
            let click = |t: &str| {
                run(vec![]);
                let texts = run(vec![]).0;
                let p = texts.iter().find(|x| x.0.to_lowercase().contains(t)).unwrap_or_else(|| panic!("{skin:?}: falta «{t}» en {texts:?}")).1.center();
                run(vec![egui::Event::PointerMoved(p), press(p, true)]);
                run(vec![press(p, false)]).1
            };
            assert_eq!(click("llega tarde"), skin.map(|_| crate::figure::cite("B · Riesgo: Llega tarde")), "{skin:?}");
            click("ver como gráfica");
            let texts = run(vec![]).0;
            assert!(texts.iter().any(|t| t.0 == "10") && texts.iter().all(|t| t.0 != "Ninguno"), "{skin:?}: {texts:?}");
            click("ver tabla");
            assert!(run(vec![]).0.iter().any(|t| t.0 == "Ninguno"), "{skin:?}");
        }
        let (h, r) = table("| a | b |\n|---|---|\n| x | y |\n| z | w |\n");
        assert!(chart(&h, &r, &[0, 1]).is_none(), "sin números no hay gráfica");
    }
}
