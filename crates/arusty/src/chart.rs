//! Gráficas de los mensajes: barras, líneas, área, anillo y puntos. `parse` lee un bloque ```` ```grafica ```` y `from_table`, una
//! tabla con números; `Chart::place` la coloca para un ancho (`figure::Scene`). Cada unidad lleva su propio eje, en un cuadro
//! aparte: nunca dos ejes en la misma gráfica. Si un número no se entiende, no hay gráfica.

use egui::{Align, Pos2, Rect, Vec2, pos2, vec2};

use crate::figure::{Hit, MARK, Pen, Prim, SERIES, SMALLER, Scene, Tone, key, label, unpipe};
use crate::table::{Amount, amount, dot_decimal};

/// Límites: con más, sale el código (o, en una tabla, solo las primeras filas).
pub const MAX_BARS: usize = 40;
const MAX_POINTS: usize = 400;
/// Trozos de un anillo: los que sobran van juntos en «Otros».
const MAX_SLICES: usize = 6;
/// Cuadros de una tabla: sus demás columnas se quedan en la tabla.
const MAX_PANELS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Bars,
    Lines,
    Area,
    Ring,
    Dots,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub name: String,
    pub values: Vec<Option<f64>>,
    /// Cada valor como lo escribió Claude, con su unidad.
    pub texts: Vec<String>,
    /// La unidad de sus marcas del eje y cuánto vale una frente a `values`.
    unit: String,
    each: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub kind: Kind,
    pub title: String,
    pub labels: Vec<String>,
    pub series: Vec<Series>,
    /// Filas o columnas de una tabla que no se dibujan: se dice debajo.
    pub note: String,
    /// Sale de una tabla: dos columnas sin unidad miden cosas distintas y van en dos cuadros.
    apart: bool,
}

/// La forma que dice Claude, con los nombres que suele usar.
fn kind(t: &str) -> Option<Kind> {
    let t = key(t);
    let is = |names: &[&str]| names.iter().any(|n| t.starts_with(n));
    Some(if is(&["barra", "bar", "column", "histogram"]) {
        Kind::Bars
    } else if is(&["linea", "line"]) {
        Kind::Lines
    } else if is(&["area"]) {
        Kind::Area
    } else if is(&["anillo", "donut", "dona", "doughnut", "tarta", "pie", "rosc", "rosq", "circular", "sector"]) {
        Kind::Ring
    } else if is(&["punto", "scatter", "dispersion", "nube", "point"]) {
        Kind::Dots
    } else {
        return None;
    })
}

/// Una celda sin dato.
fn blank(t: &str) -> bool {
    matches!(key(t).as_str(), "" | "-" | "–" | "—" | "?" | "n/d" | "n/a" | "null" | "sin dato")
}

/// La unidad y lo que mide: los tiempos se comparan entre sí, y los tamaños también.
fn family(a: &str) -> &str {
    match a {
        "µs" | "us" | "ms" | "s" | "min" | "h" | "d" | "día" | "días" => "tiempo",
        "B" | "KB" | "kB" | "KiB" | "MB" | "MiB" | "GB" | "GiB" | "TB" | "TiB" => "tamaño",
        "k" | "K" | "M" | "G" | "T" => "",
        a => a,
    }
}

/// La unidad que lleva detrás el nombre de una columna: `RAM (MB)`.
fn unit_in(name: &str) -> Option<&str> {
    let u = name.trim().strip_suffix(')')?.rsplit_once('(')?.1.trim();
    (matches!(family(u), "tiempo" | "tamaño") || matches!(u, "%" | "€" | "$")).then_some(u)
}

/// `1,204,300`: con dos comas o más y grupos de tres cifras, la coma separa miles.
fn comma_thousands(t: &str) -> bool {
    let n = t.trim_start_matches(|c: char| !c.is_ascii_digit());
    let n = &n[..n.find(|c: char| !c.is_ascii_digit() && c != ',').unwrap_or(n.len())];
    n.matches(',').count() > 1 && n.split(',').skip(1).all(|g| g.len() == 3)
}

/// Una serie con las celdas de una columna; `None` si no hay ninguna cantidad, si alguna celda es otra cosa o si se mezclan medidas
/// distintas (`3 ms` y `5 MB`). `unit`: la del bloque, para las celdas que no la llevan; sin ella, la del nombre de la columna.
fn series(name: &str, cells: &[&str], unit: &str) -> Option<Series> {
    let unit = if unit.trim().is_empty() { unit_in(name).unwrap_or_default() } else { unit.trim() };
    // Si una celda separa los miles con comas, las demás también.
    let commas = cells.iter().any(|c| comma_thousands(c));
    let dot = commas || dot_decimal(cells.iter().copied());
    let read = |c: &str| if commas { amount(&c.replace(',', ""), dot) } else { amount(c, dot) };
    let found: Vec<Option<Amount>> = cells.iter().map(|c| if blank(c) { Some(None) } else { read(c).map(Some) }).collect::<Option<_>>()?;
    let top = found.iter().flatten().max_by(|a, b| (!a.unit.is_empty(), a.value.abs()).partial_cmp(&(!b.unit.is_empty(), b.value.abs())).unwrap_or(std::cmp::Ordering::Equal))?;
    let (own, each) = if top.unit.is_empty() { (unit.to_string(), crate::table::unit(unit)) } else { (top.unit.clone(), top.each) };
    if found.iter().flatten().any(|a| !a.unit.is_empty() && family(&a.unit) != family(&own)) {
        return None;
    }
    // Lo que mide una celda sin unidad: lo que dice el bloque o, si no, lo que las demás. `5K` cuenta miles: `300` son trescientos.
    let (bare, bare_each) = if !unit.is_empty() {
        (unit, crate::table::unit(unit))
    } else if matches!(own.as_str(), "k" | "K" | "M" | "G" | "T") {
        ("", 1.0)
    } else {
        (own.as_str(), each)
    };
    let plain = |a: &&Amount| a.unit.is_empty();
    if found.iter().flatten().any(|a| plain(&a) && a.value != 0.0) && !family(&own).is_empty() && family(bare) != family(&own) {
        return None;
    }
    let value = |a: &Amount| if plain(&a) { a.value * bare_each } else { a.value };
    let texts = cells.iter().zip(&found).map(|(c, a)| match a {
        None => "sin dato".to_string(),
        // Un número larguísimo no cabe detrás de su barra.
        Some(a) if c.chars().count() > 24 => with_unit(fmt(value(a) / each), &own),
        Some(a) if plain(&a) && !bare.is_empty() => format!("{} {bare}", label(c)),
        Some(_) => label(c),
    });
    let texts = texts.collect();
    Some(Series { name: label(name), texts, values: found.iter().map(|a| a.as_ref().map(value)).collect(), unit: own, each })
}

/// Parte una fila en celdas: por `|`, por tabuladores, por `;`, por el último `:` o `=`, por comas, o el número del final.
/// Con `one`, `1,204,300` detrás de `:` es un solo número.
fn cells(line: &str, one: bool) -> Vec<String> {
    let line = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).unwrap_or(line);
    let split = |s: &str, sep: char| s.split(sep).map(|c| c.trim().trim_matches('"').to_string()).collect::<Vec<_>>();
    for sep in ['|', '\t', ';'] {
        // `lun: 5; 6`: el rótulo acaba en los dos puntos.
        if line.contains(sep) && !(sep == ';' && line.split(sep).next().is_some_and(|a| a.contains(": "))) {
            return split(if sep == '|' { unpipe(line) } else { line }, sep);
        }
    }
    if let Some((a, b)) = line.rsplit_once(": ").or_else(|| line.rsplit_once('=')).or_else(|| line.rsplit_once(':')) {
        return std::iter::once(a.trim().trim_matches('"').to_string()).chain(if one && comma_thousands(b) { vec![b.trim().to_string()] } else { list(b) }).collect();
    }
    if line.contains(',') {
        // Con coma y espacio entre celdas, una coma pegada es la de los decimales.
        return if line.contains(", ") { line.split(", ").map(|c| c.trim().trim_matches('"').to_string()).collect() } else { split(line, ',') };
    }
    // `lunes 12 MB`: el rótulo llega hasta la primera cantidad con la que acaba la línea.
    let at = line.char_indices().filter(|(_, c)| *c == ' ').map(|(i, _)| i).find(|&i| amount(&line[i..], false).is_some());
    at.map_or_else(|| vec![line.to_string()], |i| vec![line[..i].trim().to_string(), line[i..].trim().to_string()])
}

/// Una lista de valores: `3, 4, 5`, `[3,4,5]`, `12,5; 13`.
fn list(t: &str) -> Vec<String> {
    let t = t.trim().trim_matches(['[', ']']);
    let clean = |c: &str| c.trim().trim_matches(['"', '\'']).to_string();
    if t.contains(';') {
        t.split(';').map(clean).collect()
    } else if t.contains(", ") || t.matches(',').count() > 1 {
        // Con coma y espacio entre valores, una coma pegada es la de los decimales.
        t.split(if t.contains(", ") { ", " } else { "," }).map(clean).collect()
    } else {
        vec![clean(t)]
    }
}

/// Lee un bloque `grafica`: `tipo:`, `titulo:` y `unidad:` si hacen falta, y una fila por línea (`rótulo | valor | valor`), con una
/// primera fila de nombres si hay varias series. También vale `etiquetas: a, b, c` y una línea por serie.
pub fn parse(text: &str) -> Option<Chart> {
    let (mut form, mut title, mut unit) = (None, String::new(), String::new());
    let (mut names, mut labels): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let mut rows: Vec<Vec<String>> = vec![];
    // La raya que sigue a la primera fila dice que esa fila son los nombres.
    let mut ruled = false;
    let mut piped = false;
    for (n, line) in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("%%") && !l.starts_with("//")).enumerate() {
        // La raya bajo la cabecera de una tabla.
        if line.contains('-') && line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '+')) {
            ruled |= rows.len() == 1;
            continue;
        }
        if let Some(t) = line.strip_prefix('#').filter(|t| !t.contains('|')) {
            title = label(t.trim_start_matches('#'));
            continue;
        }
        // `barras`, pero no `barcelona 5`.
        if n == 0 && !line.contains([':', '|']) && cells(line, true).len() == 1 && let Some(k) = kind(line) {
            form = Some(k);
            continue;
        }
        if !line.contains('|') && let Some((k, v)) = line.split_once([':', '=']) {
            match key(k).trim_start_matches("- ") {
                "tipo" | "type" | "forma" | "grafica" => {
                    form = Some(kind(v)?);
                    continue;
                }
                "titulo" | "title" => {
                    title = label(v.trim().trim_matches('"'));
                    continue;
                }
                "unidad" | "unidades" | "unit" | "units" => {
                    unit = label(v.trim().trim_matches('"'));
                    continue;
                }
                "series" | "columnas" | "columns" => {
                    names = list(v);
                    continue;
                }
                "etiquetas" | "labels" | "categorias" | "rotulos" => {
                    labels = list(v);
                    continue;
                }
                // Los datos vienen debajo.
                "datos" | "data" | "valores" if v.trim().is_empty() => continue,
                _ => {}
            }
        }
        piped |= rows.is_empty() && line.contains('|');
        rows.push(cells(line, labels.is_empty()));
    }
    let chart = |kind: Kind, labels: Vec<String>, series: Vec<Series>| Chart { kind, title: title.clone(), labels: labels.iter().map(|l| label(l)).collect(), series, note: String::new(), apart: false };
    let form = form.unwrap_or(Kind::Bars);
    if !labels.is_empty() {
        // Una línea por serie, con un valor por etiqueta.
        let found = rows.iter().map(|r| (r.len() == labels.len() + 1).then(|| series(&r[0], &r[1..].iter().map(String::as_str).collect::<Vec<_>>(), &unit))?).collect::<Option<Vec<_>>>()?;
        return chart(form, labels, found).checked();
    }
    let amounts = |r: &[String]| r.iter().any(|c| c.starts_with(|c: char| c.is_ascii_digit()) || amount(c, false).is_some());
    let years = |r: &[String]| r.iter().all(|c| c.len() == 4 && c.parse::<u32>().is_ok_and(|y| (1900..2200).contains(&y)));
    let bare = |r: &[String]| r.iter().all(|c| blank(c) || amount(c, false).is_some_and(|a| a.unit.is_empty()));
    if names.is_empty() && !ruled && unit.is_empty() && rows.len() > 1 && rows[0].len() > 2 && rows[0][1..].iter().all(|c| amount(c, false).is_some_and(|a| !a.unit.is_empty())) && rows[1..].iter().all(|r| bare(&r[1..])) {
        // `x | 7 días | 30 días` y debajo números solos: o son los nombres o una fila que dice la unidad de las demás.
        return None;
    }
    // La primera fila son los nombres si ninguno de sus valores es un número o si son años y los de debajo no.
    if names.is_empty() && rows.first().is_some_and(|r| ruled || r.len() > 1 && (!amounts(&r[1..]) && (form != Kind::Dots || !amounts(r)) || years(&r[1..]) && rows.get(1).is_some_and(|n| n.len() == r.len() && !years(&n[1..])))) {
        names = rows.remove(0);
    } else if !names.is_empty() {
        names.insert(0, String::new());
    }
    let wide = rows.iter().map(Vec::len).max()?;
    if piped && !names.is_empty() && names.len() + 1 == wide {
        // `Antes | Ahora`, con la esquina vacía sin escribir.
        names.insert(0, String::new());
    }
    if form == Kind::Dots && wide == 2 && rows.iter().all(|r| amount(&r[0], false).is_some()) {
        // Solo `x | y`: el punto no tiene nombre.
        rows.iter_mut().for_each(|r| r.insert(0, String::new()));
        if names.len() == 2 {
            names.insert(0, String::new());
        }
    }
    let wide = rows.iter().map(Vec::len).max()?.max(names.len());
    // Más celdas que nombres: no se sabe de quién es cada una (`día,valor` y `lun,1,5`).
    if wide < 2 || !names.is_empty() && names.len() < wide || rows.windows(2).any(|w| names.is_empty() && w[0].len() != w[1].len()) {
        return None;
    }
    let column = |c: usize| rows.iter().map(|r| r.get(c).map_or("", String::as_str)).collect::<Vec<_>>();
    let found = (1..wide).map(|c| series(names.get(c).map_or("", String::as_str), &column(c), &unit)).collect::<Option<Vec<_>>>()?;
    chart(form, column(0).iter().map(|s| s.to_string()).collect(), found).checked()
}

/// Una fecha o una hora en números que se comparan en orden: año, mes y día; `03/12` se lee día y mes.
fn when(label: &str) -> Vec<u32> {
    let mut out = vec![];
    for part in label.split([' ', 'T']) {
        let mut n: Vec<u32> = part.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
        if !part.contains(':') && part.find(|c: char| !c.is_ascii_digit()).is_some_and(|i| i < 4) {
            n.reverse();
        }
        out.extend(n);
    }
    out
}

/// `12`, `2026`, `lun`, `2026-12-22`, `10:30`: los rótulos son fechas, horas o años.
fn in_time(labels: &[String]) -> bool {
    let digits = |l: &str| l.chars().filter(char::is_ascii_digit).count();
    let date = |l: &str| digits(l) >= 3 && l.contains(['-', '/', ':']) && l.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '/' | ':' | ' ' | 'T'));
    let year = |l: &str| l.len() == 4 && l.parse::<u32>().is_ok_and(|y| (1900..2200).contains(&y));
    labels.len() > 3 && (labels.iter().all(|l| date(l)) || labels.iter().all(|l| year(l)))
}

/// La gráfica de una tabla: su primera columna de texto da los rótulos y cada columna de cantidades, una serie. `rows`, en el orden en
/// que se ven y `MAX_BARS` como mucho, de las `all` que tiene. `None` si no hay nada que comparar.
pub fn from_table(header: &[String], rows: &[Vec<&str>], all: usize) -> Option<Chart> {
    // La fila de los totales no es una parte más: su barra aplastaría a las demás.
    let total = |r: &&Vec<&str>| r.first().is_some_and(|t| matches!(key(t).as_str(), "total" | "totales" | "suma" | "total general"));
    let shown: Vec<&Vec<&str>> = rows.iter().filter(|r| !total(r)).collect();
    let all = all - (rows.len() - shown.len());
    let column = |c: usize| shown.iter().map(|r| r.get(c).copied().unwrap_or("")).collect::<Vec<_>>();
    if shown.len() < 2 {
        return None;
    }
    let found: Vec<Option<Series>> = (0..header.len())
        .map(|c| {
            let col = column(c);
            let s = series(&header[c], &col, "")?;
            // 1, 2, 3… en la primera columna es el número de la fila; una columna con casi todo vacío no compara nada.
            let counts = c == 0 && s.values.iter().enumerate().all(|(k, v)| *v == Some(k as f64 + 1.0));
            let ids = matches!(key(&header[c]).as_str(), "id" | "#" | "nº" | "n.º" | "ano" | "año" | "linea" | "puerto" | "pr" | "version");
            (!counts && !ids && s.values.iter().flatten().count() >= 2).then_some(s)
        })
        .collect();
    // El rótulo: la primera columna que no son cantidades y que no se repite; si todas lo son, la primera.
    let words = |c: &usize| column(*c).iter().any(|t| !blank(t) && amount(t, false).is_none());
    let texts: Vec<usize> = (0..header.len()).filter(words).collect();
    let unlike = |c: &usize| {
        let mut col = column(*c);
        col.sort_unstable();
        col.windows(2).all(|w| w[0] != w[1])
    };
    let name = texts.iter().copied().find(unlike).or(texts.first().copied()).unwrap_or(0);
    let labels: Vec<String> = column(name).iter().map(|t| label(t)).collect();
    let mut picked: Vec<Series> = found.into_iter().enumerate().filter(|(c, _)| *c != name).filter_map(|(_, s)| s).collect();
    // Cada columna sin unidad mide algo distinto: su nombre hace de unidad y va en su cuadro.
    let mut kinds: Vec<String> = vec![];
    picked.retain(|s| {
        let k = if family(&s.unit).is_empty() { format!("\0{}", s.name) } else { family(&s.unit).to_string() };
        if !kinds.contains(&k) {
            kinds.push(k.clone());
        }
        kinds.iter().position(|x| *x == k).is_some_and(|p| p < MAX_PANELS)
    });
    // De lo más nuevo a lo más viejo se da la vuelta: una línea va hacia la derecha en el tiempo. En otro orden, barras.
    let mut labels = labels;
    let mut time = in_time(&labels);
    if time {
        let at: Vec<Vec<u32>> = labels.iter().map(|l| when(l)).collect();
        if at.windows(2).all(|w| w[0] > w[1]) {
            labels.reverse();
            picked.iter_mut().for_each(|s| {
                s.values.reverse();
                s.texts.reverse();
            });
        } else {
            time = at.windows(2).all(|w| w[0] <= w[1]);
        }
    }
    let total = picked.len();
    picked.truncate(SERIES);
    let mut note = vec![];
    if all > shown.len() {
        note.push(format!("Se ven las {} primeras filas de {all}.", shown.len()));
    }
    if kinds.len() > MAX_PANELS || total > picked.len() {
        note.push("Las demás columnas están en la tabla.".to_string());
    }
    Chart { kind: if time { Kind::Lines } else { Kind::Bars }, title: String::new(), labels, series: picked, note: note.join(" "), apart: true }.checked()
}

/// `v` como se escribe en español: `1.204`, `12,5`, `1,2 M`.
pub fn fmt(v: f64) -> String {
    let a = v.abs();
    let (v, suffix) = if a >= 1e15 || a > 0.0 && a < 1e-9 {
        return format!("{v:.1e}").replace('.', ",");
    } else if a >= 1e6 {
        (v / 1e6, " M")
    } else {
        (v, "")
    };
    let a = v.abs();
    // Un número pequeño se escribe con sus tres primeras cifras.
    let digits = if a >= 100.0 || a == 0.0 { 0 } else if a >= 10.0 { 1 } else if a >= 0.1 { 2 } else { (2.0 - a.log10().floor()) as usize };
    format!("{}{suffix}", spanish(v, digits))
}

/// `v` con `digits` decimales como mucho.
fn spanish(v: f64, digits: usize) -> String {
    let t = format!("{v:.digits$}");
    let (whole, part) = t.split_once('.').unwrap_or((&t, ""));
    let part = part.trim_end_matches('0');
    let (sign, whole) = whole.strip_prefix('-').map_or(("", whole), |w| ("-", w));
    let mut out = String::new();
    for (k, c) in whole.chars().enumerate() {
        // `1204` sin punto y `12.040` con él, como dice la ortografía.
        if k > 0 && (whole.len() - k).is_multiple_of(3) && whole.len() > 4 {
            out.push('.');
        }
        out.push(c);
    }
    format!("{sign}{out}{}{part}", if part.is_empty() { "" } else { "," })
}

/// Los rótulos de las marcas de un eje, con los decimales que hacen falta para que ninguno diga otro valor.
fn axis_names(marks: &[f64], unit: &str) -> Vec<String> {
    let most = marks.iter().fold(0.0, |a: f64, v| a.max(v.abs()));
    let step = marks.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, f64::min);
    let (scale, suffix) = if most >= 1e6 { (1e6, " M") } else { (1.0, "") };
    let whole = |d: i32| marks.iter().all(|v| (v / scale - (v / scale * 10f64.powi(d)).round() / 10f64.powi(d)).abs() <= step / scale * 1e-3);
    match (0..=9).find(|&d| whole(d)).filter(|_| most < 1e15) {
        Some(d) => marks.iter().map(|v| with_unit(spanish(v / scale, d as usize) + if *v == 0.0 { "" } else { suffix }, unit)).collect(),
        None => marks.iter().map(|v| with_unit(if *v == 0.0 { "0".into() } else { format!("{v:.2e}").replace('.', ",") }, unit)).collect(),
    }
}

/// De tres a seis marcas redondas que cubren de `lo` a `hi`.
fn ticks(lo: f64, hi: f64) -> Vec<f64> {
    let span = if hi > lo { hi - lo } else { hi.abs().max(1.0) };
    let raw = span / 4.0;
    let ten = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0].into_iter().map(|m| m * ten).find(|s| *s >= raw * 0.999).unwrap_or(ten * 10.0);
    // Con un margen: 0,00002 entre 0,000005 no llega a dar 4 exacto.
    let from = (lo / step + 1e-9).floor();
    let to = (hi / step - 1e-9).ceil().max(from + 1.0);
    (0..=(to - from).min(8.0) as usize).map(|k| (from + k as f64) * step).collect()
}

/// Dónde cae `v` entre `lo` y `hi`, de 0 a 1. Los números del mensaje pueden no caber en un `f32`: la cuenta va en `f64`.
fn part(v: f64, lo: f64, hi: f64) -> f32 {
    if hi > lo { ((v / 2.0 - lo / 2.0) / (hi / 2.0 - lo / 2.0)).clamp(0.0, 1.0) as f32 } else { 0.0 }
}

impl Chart {
    /// La gráfica, si se puede dibujar sin engañar: con los límites y con la forma que admite sus datos.
    fn checked(mut self) -> Option<Chart> {
        let n = self.labels.len();
        if self.series.is_empty() || self.series.len() > SERIES || n == 0 {
            return None;
        }
        let values = || self.series.iter().flat_map(|s| s.values.iter().flatten());
        match self.kind {
            Kind::Ring => {
                if self.series.len() != 1 || values().any(|v| *v < 0.0) || values().sum::<f64>() <= 0.0 || n > MAX_BARS {
                    return None;
                }
                // Unos tantos por ciento que no suman 100 no son las partes de un todo, y a lo que no tiene dato no le toca un trozo.
                let sum: f64 = values().sum();
                if self.series[0].unit.starts_with('%') && (sum - 100.0).abs() > 0.5 + 0.5 * n as f64 || self.series[0].values.contains(&None) {
                    self.kind = Kind::Bars;
                } else {
                    self.fold();
                }
            }
            Kind::Dots if self.series.len() != 2 || n > MAX_POINTS => return None,
            // Con un solo punto no hay línea.
            Kind::Lines | Kind::Area if n < 2 => self.kind = Kind::Bars,
            Kind::Lines | Kind::Area if n > MAX_POINTS => return None,
            _ => {}
        }
        (self.kind != Kind::Bars || n <= MAX_BARS).then_some(self)
    }

    /// Un anillo con más trozos de los que se distinguen: los menores, juntos en «Otros».
    fn fold(&mut self) {
        let s = &mut self.series[0];
        let mut order: Vec<usize> = (0..s.values.len()).filter(|&k| s.values[k].is_some_and(|v| v > 0.0)).collect();
        // Los que no llegan a nada no se llevan un color de los seis.
        let drop = |s: &mut Series, labels: &mut Vec<String>, order: &[usize]| {
            *labels = order.iter().map(|&k| labels[k].clone()).collect();
            s.texts = order.iter().map(|&k| s.texts[k].clone()).collect();
            s.values = order.iter().map(|&k| s.values[k]).collect();
        };
        if s.values.len() > MAX_SLICES && order.len() <= MAX_SLICES {
            drop(s, &mut self.labels, &order);
        } else if order.len() > MAX_SLICES {
            order.sort_by(|&a, &b| s.values[b].partial_cmp(&s.values[a]).unwrap_or(std::cmp::Ordering::Equal));
            let rest: f64 = order[MAX_SLICES - 1..].iter().filter_map(|&k| s.values[k]).sum();
            let many = order.len() - (MAX_SLICES - 1);
            order.truncate(MAX_SLICES - 1);
            order.sort_unstable();
            drop(s, &mut self.labels, &order);
            self.labels.push(format!("Otros ({many})"));
            s.texts.push(with_unit(fmt(rest / s.each), &s.unit));
            s.values.push(Some(rest));
        }
    }

    /// Las series de cada cuadro: las que comparten unidad comparten eje.
    fn panels(&self) -> Vec<Vec<usize>> {
        let mut out: Vec<(String, Vec<usize>)> = vec![];
        for (k, s) in self.series.iter().enumerate() {
            let f = family(&s.unit).to_string();
            match out.iter_mut().find(|p| p.0 == f && !(self.apart && f.is_empty())) {
                Some(p) => p.1.push(k),
                None => out.push((f, vec![k])),
            }
        }
        out.into_iter().map(|p| p.1).collect()
    }

    /// Lo que se lee al pasar por la etiqueta `i`: su valor en cada serie.
    fn row(&self, i: usize, which: &[usize]) -> String {
        which.iter().map(|&k| if self.series[k].name.is_empty() { self.series[k].texts[i].clone() } else { format!("{}: {}", self.series[k].name, self.series[k].texts[i]) }).collect::<Vec<_>>().join(", ")
    }

    pub fn place(&self, ui: &egui::Ui, avail: f32, size: f32) -> Scene {
        let mut pen = Pen::new(ui);
        let mut y = pen.title(&self.title, size, avail);
        match self.kind {
            Kind::Ring => y = self.ring(&mut pen, y, avail, size),
            Kind::Dots => y = self.dots(&mut pen, y, avail, size),
            _ => {
                let panels = self.panels();
                for (n, which) in panels.iter().enumerate() {
                    if n > 0 {
                        y += size * 1.4;
                    }
                    if which.len() > 1 {
                        y = self.legend(&mut pen, y, avail, size, which);
                    } else if !self.series[which[0]].name.is_empty() && (panels.len() > 1 || self.title.is_empty()) {
                        y += pen.left(pos2(0.0, y), &self.series[which[0]].name, size * SMALLER, Tone::Weak, avail).y + 6.0;
                    }
                    y = if self.kind == Kind::Bars { self.bars(&mut pen, y, avail, size, which) } else { self.lines(&mut pen, y, avail, size, which) };
                }
            }
        }
        if !self.note.is_empty() {
            y += 6.0 + pen.left(pos2(0.0, y + 6.0), &self.note, size * SMALLER, Tone::Weak, avail).y;
        }
        let all: Vec<usize> = (0..self.series.len()).collect();
        let alt = (0..self.labels.len()).map(|i| format!("{}: {}", self.labels[i], self.row(i, &all))).collect::<Vec<_>>().join("; ");
        pen.done(vec2(avail, y + 2.0), format!("Gráfica. {} {alt}", self.title))
    }

    /// Las marcas y los nombres de las series de un cuadro, una detrás de otra.
    fn legend(&self, pen: &mut Pen, y: f32, avail: f32, size: f32, which: &[usize]) -> f32 {
        let (small, mut at) = (size * SMALLER, pos2(0.0, y));
        let mut line = small * 1.3;
        for &k in which {
            let name = if self.series[k].name.is_empty() { format!("Serie {}", k + 1) } else { self.series[k].name.clone() };
            let s = pen.measure(&name, small, avail - MARK);
            if at.x > 0.0 && at.x + MARK + s.x > avail {
                at = pos2(0.0, at.y + line + 4.0);
            }
            pen.push(Prim::Mark { at: at + vec2(6.0, small * 0.65), k, tone: Tone::Series(k) });
            pen.left(at + vec2(MARK, 0.0), &name, small, Tone::Text, avail - MARK);
            line = line.max(s.y);
            at.x += MARK + s.x + size * 1.2;
        }
        at.y + line + 8.0
    }

    /// Barras tumbadas: el rótulo a la izquierda (o encima, en un panel estrecho) y el valor en la punta.
    fn bars(&self, pen: &mut Pen, mut y: f32, avail: f32, size: f32, which: &[usize]) -> f32 {
        let small = size * SMALLER;
        let above = avail < size * 22.0;
        let widest = self.labels.iter().map(|l| pen.measure(l, size, f32::INFINITY).x).fold(0.0, f32::max);
        let names = if above { 0.0 } else { widest.ceil().min(avail * 0.4) };
        let texts = which.iter().flat_map(|&k| &self.series[k].texts).map(|t| pen.measure(t, small, f32::INFINITY).x).fold(0.0, f32::max).ceil() + 8.0;
        let values = || which.iter().flat_map(|&k| self.series[k].values.iter().flatten().copied());
        let (lo, hi) = (values().fold(0.0, f64::min), values().fold(0.0, f64::max));
        let left = names + if names > 0.0 { 10.0 } else { 0.0 } + if lo < 0.0 { texts } else { 0.0 };
        let plot = (avail - left - if hi > 0.0 { texts } else { 0.0 }).max(20.0);
        let zero = left + plot * part(0.0, lo, hi);
        let thick = if which.len() > 1 { 12.0 } else { 16.0 };
        let top = y;
        for (i, name) in self.labels.iter().enumerate() {
            let start = y;
            let h = which.len() as f32 * (thick + 2.0) - 2.0;
            let label = pen.measure(name, size, if above { avail } else { names });
            if above {
                pen.left(pos2(0.0, y), name, size, Tone::Text, avail);
                y += label.y + 2.0;
            }
            let band = if above { h } else { h.max(label.y) };
            if !above {
                pen.left(pos2(0.0, y + (band - label.y) / 2.0), name, size, Tone::Text, names);
            }
            let mut by = y + (band - h) / 2.0;
            for &k in which {
                let s = &self.series[k];
                let end = s.values[i].map(|v| left + plot * part(v, lo, hi));
                let rect = Rect::from_x_y_ranges(zero.min(end.unwrap_or(zero))..=zero.max(end.unwrap_or(zero)), by..=by + thick);
                if end.is_some() {
                    // Un valor que no es cero se ve siempre.
                    let rect = if rect.width() < 2.0 && s.values[i] != Some(0.0) { Rect::from_min_size(rect.min, vec2(2.0, thick)) } else { rect };
                    pen.push(Prim::Bar { rect, k });
                    if which.len() > 1 && rect.width() > 24.0 {
                        pen.push(Prim::Mark { at: pos2(if rect.left() < zero - 1.0 { rect.right() - 9.0 } else { rect.left() + 9.0 }, rect.center().y), k, tone: Tone::Over(k) });
                    }
                }
                let t = pen.measure(&s.texts[i], small, f32::INFINITY);
                let x = if s.values[i].is_some_and(|v| v < 0.0) { rect.left() - 6.0 - t.x } else { rect.right() + 6.0 };
                pen.left(pos2(x, by + (thick - t.y) / 2.0), &s.texts[i], small, if s.values[i].is_some() { Tone::Text } else { Tone::Weak }, f32::INFINITY);
                let what = if s.name.is_empty() || which.len() == 1 && self.series.len() == 1 { name.clone() } else { format!("{name} · {}", s.name) };
                let row = Rect::from_x_y_ranges(rect.left().min(x) - 3.0..=rect.right().max(x + t.x) + 3.0, by - 1.0..=by + thick + 1.0);
                let row = Rect::from_x_y_ranges(row.left().max(0.0)..=row.right().min(avail), row.y_range());
                pen.scene.hits.push(Hit::new(row, format!("{what}: {}", s.texts[i]), format!("{what}\n{}", s.texts[i])));
                by += thick + 2.0;
            }
            if !above {
                pen.scene.hits.push(Hit::new(Rect::from_min_size(pos2(0.0, y + (band - label.y) / 2.0), label).expand2(vec2(2.0, 1.0)), name.clone(), self.row(i, which).replace(", ", "\n")));
            }
            y = (y + band).max(start) + if which.len() > 1 { 10.0 } else { 6.0 };
        }
        y -= if which.len() > 1 { 10.0 } else { 6.0 };
        pen.push(Prim::Fill { rect: Rect::from_x_y_ranges(zero - 1.0..=zero, top - 2.0..=y + 2.0), tone: Tone::Line });
        y + 4.0
    }

    /// Líneas o áreas: el eje a la izquierda, los rótulos que caben debajo y el último valor escrito.
    fn lines(&self, pen: &mut Pen, y: f32, avail: f32, size: f32, which: &[usize]) -> f32 {
        let small = size * SMALLER;
        let first = &self.series[which[0]];
        let values = || which.iter().flat_map(|&k| self.series[k].values.iter().flatten().copied());
        let (mut lo, mut hi) = (values().fold(f64::INFINITY, f64::min), values().fold(f64::NEG_INFINITY, f64::max));
        // Un área se mide desde cero; una línea, también, salvo que todo esté lejos de él.
        if self.kind == Kind::Area || lo < 0.0 || lo < hi * 0.6 {
            (lo, hi) = (lo.min(0.0), hi.max(0.0));
        }
        let each = which.iter().map(|&k| self.series[k].each).fold(first.each, f64::max);
        let unit = which.iter().map(|&k| &self.series[k]).find(|s| s.each == each).map_or("", |s| s.unit.as_str());
        let marks = ticks(lo / each, hi / each);
        let (lo, hi) = (marks[0] * each, marks[marks.len() - 1] * each);
        let names = axis_names(&marks, unit);
        let left = names.iter().map(|t| pen.measure(t, small, f32::INFINITY).x).fold(0.0, f32::max).ceil() + 13.0;
        let ends: Vec<Option<(f32, String)>> = which.iter().map(|&k| {
            let s = &self.series[k];
            let i = s.values.len() - 1;
            s.values[i].map(|v| (part(v, lo, hi), s.texts[i].clone()))
        }).collect();
        let right = ends.iter().flatten().map(|e| pen.measure(&e.1, small, f32::INFINITY).x).fold(0.0, f32::max).ceil() + 14.0;
        let high = (avail * 0.38).clamp(110.0, 190.0).round();
        let plot = Rect::from_min_max(pos2(left, y + small * 0.7), pos2((avail - right).max(left + 40.0), y + small * 0.7 + high));
        for (v, t) in marks.iter().zip(&names) {
            let at = plot.bottom() - high * part(*v * each, lo, hi);
            let tone = if *v == 0.0 || marks[0] == *v { Tone::Line } else { Tone::Grid };
            pen.push(Prim::Fill { rect: Rect::from_x_y_ranges(plot.x_range(), at - 0.5..=at + 0.5), tone });
            let s = pen.measure(t, small, f32::INFINITY);
            pen.left(pos2(plot.left() - 11.0 - s.x, at - s.y / 2.0), t, small, Tone::Weak, f32::INFINITY);
        }
        let n = self.labels.len();
        let step = plot.width() / (n - 1) as f32;
        let x = |i: usize| plot.left() + step * i as f32;
        let at = |i: usize, v: f64| pos2(x(i), plot.bottom() - high * part(v, lo, hi));
        let zero = plot.bottom() - high * part(0f64.min(hi).max(lo), lo, hi);
        // Cada tramo sin huecos de cada serie.
        let runs = |k: usize| {
            let mut out: Vec<Vec<Pos2>> = vec![vec![]];
            for (i, v) in self.series[k].values.iter().enumerate() {
                match v {
                    Some(v) => out.last_mut().expect("hay uno").push(at(i, *v)),
                    None => out.push(vec![]),
                }
            }
            out.retain(|r| !r.is_empty());
            out
        };
        if self.kind == Kind::Area {
            for &k in which {
                for pts in runs(k) {
                    // Donde la línea cruza el cero, un punto más: el relleno cambia de lado ahí.
                    let mut full: Vec<Pos2> = vec![];
                    for p in pts {
                        if let Some(&q) = full.last().filter(|q| (q.y - zero) * (p.y - zero) < 0.0) {
                            full.push(pos2(q.x + (p.x - q.x) * (zero - q.y) / (p.y - q.y), zero));
                        }
                        full.push(p);
                    }
                    pen.push(Prim::Area { pts: full, base: zero, k });
                }
            }
        }
        for &k in which {
            for pts in runs(k) {
                if n <= 24 || pts.len() == 1 {
                    let dots: Vec<Pos2> = pts.clone();
                    pen.push(Prim::Path { pts, width: 2.0, tone: Tone::Series(k) });
                    dots.into_iter().for_each(|at| pen.push(Prim::Mark { at, k, tone: Tone::Series(k) }));
                } else {
                    let end = pts[pts.len() - 1];
                    pen.push(Prim::Path { pts, width: 2.0, tone: Tone::Series(k) });
                    pen.push(Prim::Mark { at: end, k, tone: Tone::Series(k) });
                }
            }
        }
        // El último valor de cada serie, si no pisa al de otra.
        let mut taken: Vec<f32> = vec![];
        for (e, t) in ends.iter().flatten() {
            let ey = plot.bottom() - high * e;
            if taken.iter().all(|o| (o - ey).abs() > small * 1.2) {
                taken.push(ey);
                pen.left(pos2(plot.right() + 10.0, ey - small * 0.65), t, small, Tone::Text, f32::INFINITY);
            }
        }
        // Los rótulos que caben: uno de cada `skip`.
        let wide = self.labels.iter().map(|l| pen.measure(l, small, f32::INFINITY).x).fold(0.0, f32::max).min(size * 9.0);
        let skip = (((wide + 10.0) / step).ceil() as usize).max(1);
        let base = plot.bottom() + 6.0;
        let mut low = small * 1.3;
        for i in (0..n).step_by(skip) {
            let s = pen.measure(&self.labels[i], small, size * 9.0);
            let cx = x(i).min(avail - s.x / 2.0).max(s.x / 2.0);
            pen.left(pos2(cx - s.x / 2.0, base), &self.labels[i], small, Tone::Weak, size * 9.0);
            low = low.max(s.y);
        }
        let mut cross = vec![];
        for i in 0..n {
            let band = Rect::from_x_y_ranges(x(i) - step / 2.0..=x(i) + step / 2.0, plot.top()..=plot.bottom());
            let row = self.row(i, which);
            pen.scene.hits.push(Hit::new(band, format!("{} ({})", self.labels[i], row.replace(": ", " ")), format!("{}\n{}", self.labels[i], row.replace(", ", "\n"))));
            cross.push(which.iter().filter_map(|&k| Some((at(i, self.series[k].values[i]?), k))).collect());
        }
        // Con dos cuadros, las marcas van por orden de `hits`.
        pen.scene.cross.get_or_insert_default().extend(cross);
        base + low
    }

    /// Un anillo con su total en el centro y, al lado o debajo, cada parte con su marca, su valor y su tanto por ciento.
    fn ring(&self, pen: &mut Pen, y: f32, avail: f32, size: f32) -> f32 {
        let s = &self.series[0];
        let total: f64 = s.values.iter().flatten().sum();
        let small = size * SMALLER;
        let outer = 64.0f32.min(avail / 2.0 - 4.0).max(24.0);
        // La lista va al lado si sus nombres caben ahí en una línea (o hay sitio de sobra para partirlos); si no, debajo.
        let widest = |t: &[String], size: f32| t.iter().map(|t| pen.measure(t, size, f32::INFINITY).x).fold(0.0, f32::max);
        let room = avail - outer * 2.0 - size * 3.5 - MARK - widest(&s.texts, small) - pen.measure("99 % · ", small, f32::INFINITY).x;
        let beside = room >= widest(&self.labels, size).min(size * 16.0);
        let center = pos2(if beside { outer + 2.0 } else { avail / 2.0 }, y + outer + 2.0);
        // En una marca de porcentajes, el total es siempre 100: no dice nada.
        if !s.unit.starts_with('%') {
            let t = with_unit(fmt(total / s.each), &s.unit);
            let h = pen.measure(&t, size, outer * 1.1);
            pen.text(center - vec2(0.0, h.y / 2.0 + small * 0.55), &t, size, Tone::Text, outer * 1.1, Align::Center);
            pen.text(center + vec2(0.0, h.y / 2.0 - small * 0.45), "en total", small, Tone::Weak, outer * 1.2, Align::Center);
        }
        let x = if beside { outer * 2.0 + size * 2.0 } else { 0.0 };
        let shown: Vec<usize> = (0..self.labels.len()).filter(|&i| s.values[i].is_some()).collect();
        let (mut from, mut ends) = (0.0f64, vec![]);
        let mut rows = vec![];
        for (k, &i) in shown.iter().enumerate() {
            let share = s.values[i].unwrap_or(0.0) / total;
            if share > 0.0 {
                pen.push(Prim::Sector { center, inner: outer * 0.6, outer, from: from as f32, to: (from + share) as f32, k });
            }
            from += share;
            ends.push(from as f32);
            let share = match share * 100.0 {
                p if p > 0.0 && p < 1.0 => "<1 %".to_string(),
                p => format!("{p:.0} %"),
            };
            let value = if s.unit.starts_with('%') { s.texts[i].clone() } else { format!("{share} · {}", s.texts[i]) };
            rows.push((i, k, value));
        }
        if let Some(e) = ends.last_mut() {
            *e = 1.0;
        }
        let wide = rows.iter().map(|r| pen.measure(&r.2, small, f32::INFINITY).x).fold(0.0, f32::max).ceil();
        let names = rows.iter().map(|r| pen.measure(&self.labels[r.0], size, f32::INFINITY).x).fold(0.0, f32::max).ceil().min((avail - x - MARK - wide - size * 1.5).max(size * 5.0));
        let heights: Vec<f32> = rows.iter().map(|r| pen.measure(&self.labels[r.0], size, names).y.max(MARK) + 5.0).collect();
        let list: f32 = heights.iter().sum();
        let mut ry = if beside { (center.y - list / 2.0).max(y) } else { center.y + outer + size };
        for ((i, k, value), h) in rows.into_iter().zip(heights) {
            pen.push(Prim::Mark { at: pos2(x + 6.0, ry + size * 0.65), k, tone: Tone::Series(k) });
            pen.left(pos2(x + MARK + 2.0, ry), &self.labels[i], size, Tone::Text, names);
            pen.left(pos2(x + MARK + 2.0 + names + size, ry + (size - small) * 0.6), &value, small, Tone::Weak, f32::INFINITY);
            let rect = Rect::from_min_size(pos2((x - 2.0).max(0.0), ry - 2.0), vec2((MARK + 6.0 + names + size + wide).min(avail - x), h - 1.0));
            pen.scene.hits.push(Hit::new(rect, format!("{}: {value}", self.labels[i]), format!("{}\n{value}", self.labels[i])));
            ry += h;
        }
        pen.scene.ring = Some((center, outer * 0.6, outer, ends));
        ry.max(center.y + outer + 2.0)
    }

    /// Una nube de puntos: la primera serie es el eje de abajo y la segunda, el de la izquierda.
    fn dots(&self, pen: &mut Pen, mut y: f32, avail: f32, size: f32) -> f32 {
        let small = size * SMALLER;
        let (sx, sy) = (&self.series[0], &self.series[1]);
        let axis = |s: &Series| {
            let v = || s.values.iter().flatten().copied();
            let (mut lo, mut hi) = (v().fold(f64::INFINITY, f64::min), v().fold(f64::NEG_INFINITY, f64::max));
            if lo > 0.0 && lo < hi * 0.6 {
                lo = 0.0;
            }
            hi = hi.max(lo);
            let t = ticks(lo / s.each, hi / s.each);
            (t.iter().map(|v| v * s.each).zip(axis_names(&t, &s.unit)).collect::<Vec<_>>(), t[0] * s.each, t[t.len() - 1] * s.each)
        };
        let ((tx, x0, x1), (ty, y0, y1)) = (axis(sx), axis(sy));
        if !sy.name.is_empty() {
            y += pen.left(pos2(0.0, y), &sy.name, small, Tone::Weak, avail).y + 4.0;
        }
        let left = ty.iter().map(|t| pen.measure(&t.1, small, f32::INFINITY).x).fold(0.0, f32::max).ceil() + 10.0;
        let high = (avail * 0.45).clamp(130.0, 220.0).round();
        let last = tx.last().map_or(0.0, |t| pen.measure(&t.1, small, f32::INFINITY).x);
        let plot = Rect::from_min_max(pos2(left, y + small * 0.7), pos2((avail - last / 2.0 - 8.0).max(left + 40.0), y + small * 0.7 + high));
        for (v, t) in &ty {
            let at = plot.bottom() - high * part(*v, y0, y1);
            pen.push(Prim::Fill { rect: Rect::from_x_y_ranges(plot.x_range(), at - 0.5..=at + 0.5), tone: if *v == y0 { Tone::Line } else { Tone::Grid } });
            let s = pen.measure(t, small, f32::INFINITY);
            pen.left(pos2(plot.left() - 8.0 - s.x, at - s.y / 2.0), t, small, Tone::Weak, f32::INFINITY);
        }
        let mut free = f32::NEG_INFINITY;
        for (v, t) in &tx {
            let at = plot.left() + plot.width() * part(*v, x0, x1);
            pen.push(Prim::Fill { rect: Rect::from_x_y_ranges(at - 0.5..=at + 0.5, plot.y_range()), tone: if *v == x0 { Tone::Line } else { Tone::Grid } });
            let s = pen.measure(t, small, f32::INFINITY);
            if at - s.x / 2.0 > free {
                pen.left(pos2(at - s.x / 2.0, plot.bottom() + 6.0), t, small, Tone::Weak, f32::INFINITY);
                free = at + s.x / 2.0 + 8.0;
            }
        }
        let mut low = plot.bottom() + 6.0 + small * 1.3;
        if !sx.name.is_empty() {
            let s = pen.measure(&sx.name, small, avail);
            pen.left(pos2(plot.right() - s.x, low + 2.0), &sx.name, small, Tone::Weak, avail);
            low += 2.0 + s.y;
        }
        // Los nombres, si son pocos y no pisan a otro.
        let mut used: Vec<Rect> = vec![];
        for i in 0..self.labels.len() {
            let (Some(vx), Some(vy)) = (sx.values[i], sy.values[i]) else { continue };
            let at = pos2(plot.left() + plot.width() * part(vx, x0, x1), plot.bottom() - high * part(vy, y0, y1));
            pen.push(Prim::Mark { at, k: 1, tone: Tone::Bg });
            pen.push(Prim::Mark { at, k: 1, tone: Tone::Series(0) });
            used.push(Rect::from_center_size(at, Vec2::splat(12.0)));
        }
        let mut n = 0;
        for i in 0..self.labels.len() {
            let (Some(_), Some(_)) = (sx.values[i], sy.values[i]) else { continue };
            let at = used[n].center();
            n += 1;
            let name = &self.labels[i];
            if !name.is_empty() && self.labels.len() <= MAX_BARS {
                let s = pen.measure(name, small, f32::INFINITY);
                let spots = [at + vec2(9.0, -s.y / 2.0), at + vec2(-9.0 - s.x, -s.y / 2.0), at + vec2(-s.x / 2.0, -9.0 - s.y), at + vec2(-s.x / 2.0, 8.0)];
                let inside = Rect::from_min_max(pos2(plot.left() + 2.0, plot.top() - small), pos2(avail, plot.bottom() - 1.0));
                if let Some(r) = spots.into_iter().map(|p| Rect::from_min_size(p, s)).find(|r| inside.contains_rect(*r) && used.iter().all(|u| !u.intersects(*r))) {
                    // Sobre su fondo: las rayas de la rejilla no lo tachan.
                    pen.push(Prim::Fill { rect: r, tone: Tone::Bg });
                    pen.left(r.min, name, small, Tone::Text, f32::INFINITY);
                    used.push(r);
                }
            }
            let axis = |s: &Series, d: &str| format!("{}: {}", if s.name.is_empty() { d } else { &s.name }, s.texts[i]);
            let row = format!("{}, {}", axis(sx, "x"), axis(sy, "y"));
            let (cite, tip) = if name.is_empty() { (row.clone(), row.replace(", ", "\n")) } else { (format!("{name} ({row})"), format!("{name}\n{}", row.replace(", ", "\n"))) };
            pen.scene.hits.push(Hit::new(Rect::from_center_size(at, Vec2::splat(18.0)), cite, tip));
        }
        low
    }
}

/// `12 MB`, `12` sin unidad.
fn with_unit(n: String, unit: &str) -> String {
    if unit.is_empty() { n } else { format!("{n} {unit}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::figure::tests::{SKINS, frame};

    fn values(c: &Chart) -> Vec<Vec<Option<f64>>> {
        c.series.iter().map(|s| s.values.clone()).collect()
    }

    #[test]
    fn lee_el_formato_y_lo_que_se_suele_escribir_mal() {
        let c = parse("tipo: barras\ntitulo: RAM por escenario\nunidad: MB\nEscenario | Antes | Ahora\nA | 99 | 112\nV | 119 | —\n").unwrap();
        assert_eq!((c.kind, c.title.as_str(), &c.labels[..]), (Kind::Bars, "RAM por escenario", &["A".to_string(), "V".into()][..]));
        assert_eq!(values(&c), [[Some(99e6), Some(119e6)], [Some(112e6), None]]);
        assert_eq!((c.series[1].name.as_str(), &c.series[1].texts[..]), ("Ahora", &["112 MB".to_string(), "sin dato".into()][..]));
        // El mismo dato, de otras maneras.
        for t in [
            "a | 1\nb | 2",
            "a: 1\nb: 2",
            "- a: 1\n- b: 2",
            "| nombre | valor |\n|---|---|\n| a | 1 |\n| b | 2 |",
            "etiquetas: a, b\nvalor: 1, 2",
            "labels: [a, b]\nvalor: [1, 2]",
            "a, 1\nb, 2",
            "a\t1\nb\t2",
            "a 1\nb 2",
            "barras\na = 1\nb = 2",
            "type: bar\ntitle: \"X\"\ndata:\na | 1\nb | 2",
        ] {
            let c = parse(t).unwrap_or_else(|| panic!("{t:?}"));
            assert_eq!((&c.labels[..], values(&c)), (&["a".to_string(), "b".into()][..], vec![vec![Some(1.0), Some(2.0)]]), "{t:?}");
        }
        let c = parse("tipo: líneas\nseries: p50, p95\nlun | 1,5 ms | 1,2 s\nmar | 800 µs | 2 s").unwrap();
        assert_eq!((c.kind, c.series[1].name.as_str()), (Kind::Lines, "p95"));
        assert!((c.series[0].values[1].unwrap() - 0.0008).abs() < 1e-9);
        // Unos años por nombre de serie no son un dato más.
        let c = parse("mes | 2025 | 2026\nene | 5 | 6\nfeb | 7 | 8").unwrap();
        assert_eq!((c.labels.len(), c.series[1].name.as_str()), (2, "2026"));
        for (t, k) in [("donut", Kind::Ring), ("Área", Kind::Area), ("scatter", Kind::Dots), ("tarta", Kind::Ring), ("barras horizontales", Kind::Bars)] {
            assert_eq!(kind(t), Some(k));
        }
    }

    #[test]
    fn lo_que_no_entiende_no_se_dibuja() {
        for t in ["", "tipo: barras", "hola", "a | b\nc | d", "tipo: radar\na | 1", "a | 3 ms\nb | 5 MB", "a | 1\nb | dos", "tipo: anillo\na | -1\nb | 2", "tipo: anillo\na | 0", "tipo: puntos\na | 1", "a | 3 de 5\nb | 1 de 5", "a | 1e999\nb | 2", "a | NaN\nb | inf"] {
            assert_eq!(parse(t), None, "{t:?}");
        }
        let many: String = (0..MAX_BARS + 1).map(|k| format!("n{k} | {k}\n")).collect();
        assert_eq!(parse(&many), None);
        assert_eq!(parse("a | 1 | 2 | 3 | 4 | 5 | 6 | 7"), None, "no hay un séptimo color");
    }

    #[test]
    fn numeros_en_espanol_y_marcas_redondas() {
        for (v, t) in [(0.0, "0"), (12.0, "12"), (12.5, "12,5"), (1204.0, "1204"), (12040.0, "12.040"), (1_204_300.0, "1,2 M"), (-3.25, "-3,25"), (0.004, "0,004"), (1e30, "1,0e30")] {
            assert_eq!(fmt(v), t);
        }
        assert_eq!(ticks(0.0, 119.0), [0.0, 50.0, 100.0, 150.0]);
        assert_eq!(ticks(-3.0, 8.0), [-5.0, 0.0, 5.0, 10.0]);
        for (lo, hi) in [(0.0, 0.0), (5.0, 5.0), (0.0, 1e300), (-1e300, 1e300), (1e-300, 2e-300)] {
            let t = ticks(lo, hi);
            assert!((2..=9).contains(&t.len()) && t.iter().all(|v| v.is_finite()), "{lo} {hi}: {t:?}");
        }
    }

    #[test]
    fn un_anillo_junta_lo_pequeno_y_dos_unidades_van_en_dos_cuadros() {
        let t: String = (1..=9).map(|k| format!("n{k} | {k}\n")).collect();
        let c = parse(&format!("tipo: anillo\n{t}")).unwrap();
        assert_eq!((c.labels.len(), c.labels[5].as_str(), c.series[0].values[5]), (6, "Otros (4)", Some(10.0)));
        assert_eq!(parse("x | RAM | CPU\na | 10 MB | 3 %\nb | 12 MB | 5 %").unwrap().panels(), [[0], [1]]);
        assert_eq!(parse("x | RAM | Disco\na | 10 MB | 3 GB\nb | 12 MB | 5 GB").unwrap().panels(), [[0, 1]]);
    }

    #[test]
    fn la_grafica_de_una_tabla() {
        let h = |t: &str| t.split('|').map(|c| c.trim().to_string()).collect::<Vec<_>>();
        let rows = [vec!["1", "pasarela", "1.204.300", "12,5 ms", "2.1.3"], vec!["2", "catálogo", "96.120", "1,2 s", "2.1.4"], vec!["3", "avisos", "8.400", "—", "2.2.0"]];
        let c = from_table(&h("Nº|Servicio|Peticiones|Latencia|Versión"), &rows, 3).unwrap();
        assert_eq!((&c.labels[..], c.series.iter().map(|s| s.name.as_str()).collect::<Vec<_>>()), (&["pasarela".to_string(), "catálogo".into(), "avisos".into()][..], vec!["Peticiones", "Latencia"]));
        assert_eq!(c.panels().len(), 2);
        assert!(from_table(&h("Opción|Qué"), &[vec!["A", "x"], vec!["B", "y"]], 2).is_none(), "sin números");
        assert!(from_table(&h("Opción|Min"), &[vec!["A", "10"]], 1).is_none(), "una fila no compara nada");
        let c = from_table(&h("Actividad|Horas"), &[vec!["Reuniones", "3 h"], vec!["Correo", "45 min"], vec!["Total", "3 h 45 min"]], 3).unwrap();
        assert_eq!((c.labels.len(), c.note.as_str()), (2, ""), "sin la fila del total");
        // Dos columnas sin unidad no comparten eje, y unas fechas van en una línea.
        let c = from_table(&h("Día|Altas|Bajas"), &[vec!["2026-12-01", "5", "90"], vec!["2026-12-02", "6", "80"], vec!["2026-12-03", "7", "95"], vec!["2026-12-04", "9", "70"]], 9).unwrap();
        assert_eq!((c.kind, c.panels().len(), c.note.as_str()), (Kind::Lines, 2, "Se ven las 4 primeras filas de 9."));
    }

    /// Un dato mal dibujado es peor que ninguno: cada caso salía con otro valor, otro nombre u otra fila.
    #[test]
    fn cada_dato_sale_con_su_valor_y_su_nombre() {
        let near = |a: &[Vec<Option<f64>>], b: &[&[f64]]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.len() == b.len() && a.iter().zip(*b).all(|(a, b)| (a.unwrap() - b).abs() <= b.abs() * 1e-9));
        let names = |c: &Chart| c.series.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        // La esquina vacía de una tabla no corre los nombres una columna.
        for t in ["| | Antes | Ahora |\n|---|---|---|\n| A | 1 | 2 |\n| B | 3 | 4 |", " | Antes | Ahora\nA | 1 | 2\nB | 3 | 4"] {
            assert_eq!(names(&parse(t).unwrap()), ["Antes", "Ahora"], "{t:?}");
        }
        // Un número sin unidad lleva la del bloque, la de su columna o la de las demás celdas; `5K` no se la pega a `300`.
        for (t, v, texts) in [
            ("unidad: MB\na | 5 GB\nb | 100", [5e9, 1e8], ["5 GB", "100 MB"]),
            ("a | 10 MB\nb | 20", [1e7, 2e7], ["10 MB", "20 MB"]),
            ("a | 5K\nb | 300", [5e3, 300.0], ["5K", "300"]),
            ("x | RAM (MB)\na | 100\nb | 2 GB", [1e8, 2e9], ["100 MB", "2 GB"]),
            ("a: 1,204,300\nb: 12,345", [1204300.0, 12345.0], ["1,204,300", "12,345"]),
            ("lun, 1,5\nmar, 2,5", [1.5, 2.5], ["1,5", "2,5"]),
            ("barcelona 5\nmadrid 6", [5.0, 6.0], ["5", "6"]),
        ] {
            let c = parse(t).unwrap_or_else(|| panic!("{t:?}"));
            assert!(near(&values(&c), &[&v]) && c.series[0].texts == texts, "{t:?}: {:?}", c.series);
        }
        assert_eq!(parse("x | RAM (MB) | CPU (%)\na | 100 | 3\nb | 90 | 5").unwrap().panels(), [[0], [1]], "megas y tantos por ciento no comparten eje");
        assert_eq!(parse("x | A | B\na | 100 | 3 GB\nb | 90 | 5 GB").unwrap().panels(), [[0], [1]]);
        // Unos plazos por nombre de columna no son una fila; sin la raya de la cabecera no se sabe, y sale el código.
        assert_eq!(names(&parse("| x | 7 días | 30 días |\n|---|---|---|\n| a | 4 | 5 |\n| b | 6 | 8 |").unwrap()), ["7 días", "30 días"]);
        for t in ["x | 7 días | 30 días\na | 4 | 5\nb | 6 | 8", "día,valor\nlun,1,5\nmar,2,5", "a | 2 h - 3 h\nb | 1 h"] {
            assert_eq!(parse(t), None, "{t:?}");
        }
    }

    #[test]
    fn un_anillo_que_no_suma_cien_va_en_barras() {
        let k = |t: &str| parse(&format!("tipo: anillo\n{t}")).unwrap();
        assert_eq!(k("a | 33 %\nb | 33 %\nc | 33 %").kind, Kind::Ring, "es el redondeo");
        assert_eq!((k("a | 30 %\nb | 20 %").kind, k("a | 80 %\nb | 70 %").kind), (Kind::Bars, Kind::Bars));
        assert_eq!(k("a | 5\nb | —").kind, Kind::Bars, "lo que no tiene dato no desaparece");
        // Con ceros por medio, dos trozos no comparten color.
        let c = k("a | 5\nb | 0\nc | 0\nd | 0\ne | 0\nf | 0\ng | 5");
        assert_eq!(c.labels, ["a", "g"]);
    }

    #[test]
    fn las_marcas_del_eje_dicen_su_valor() {
        assert_eq!(axis_names(&ticks(100.0, 110.0), ""), ["100", "102,5", "105", "107,5", "110"]);
        assert_eq!(axis_names(&ticks(1_200_000.0, 1_202_000.0), "B"), ["1,2 M B", "1,2005 M B", "1,201 M B", "1,2015 M B", "1,202 M B"]);
        assert_eq!(axis_names(&ticks(0.0, 0.00002), "s"), ["0 s", "0,000005 s", "0,00001 s", "0,000015 s", "0,00002 s"]);
        assert_eq!((fmt(0.00002), fmt(0.0123), fmt(1e-12)), ("0,00002".to_string(), "0,0123".into(), "1,0e-12".into()));
        for (lo, hi) in [(0.0, 7.0), (-1e300, 1e300), (3.3, 3.4), (0.0, 1e-300), (999_999.0, 1_000_001.0)] {
            let n = axis_names(&ticks(lo, hi), "");
            assert!(n.windows(2).all(|w| w[0] != w[1]), "{lo} {hi}: {n:?}");
        }
    }

    /// Una tabla de lo más nuevo a lo más viejo, o en desorden: la línea va siempre hacia la derecha en el tiempo.
    #[test]
    fn una_linea_va_en_el_orden_del_tiempo() {
        let h = ["Día".to_string(), "Altas".into()];
        let at = |d: [&'static str; 4]| {
            let rows: Vec<Vec<&str>> = d.into_iter().zip(["1", "2", "3", "4"]).map(|(d, v)| vec![d, v]).collect();
            let c = from_table(&h, &rows, 4).unwrap();
            (c.kind, c.labels[0].clone(), c.series[0].values[0], c.series[0].texts[0].clone())
        };
        assert_eq!(at(["2026-12-04", "2026-12-03", "2026-12-02", "2026-12-01"]), (Kind::Lines, "2026-12-01".into(), Some(4.0), "4".into()));
        assert_eq!(at(["30/11/2026", "01/12/2026", "02/12/2026", "03/12/2026"]).0, Kind::Lines);
        assert_eq!(at(["2026-12-04", "2026-12-01", "2026-12-02", "2026-12-03"]).0, Kind::Bars, "ordenada por otra columna");
        assert_eq!(at(["28/02/2024", "29/02/2024", "01/03/2024", "02/03/2024"]).0, Kind::Lines);
    }

    /// Todas las formas, en las seis skins y a tres anchos: nada se sale ni se pisa, y los números absurdos no la cuelgan.
    #[test]
    fn nada_se_sale_en_ninguna_skin_ni_ancho() {
        let texts = [
            "titulo: RAM por escenario\nEscenario | Antes | Ahora\nA: eco de tecla | 99 MB | 112 MB\nV: con el visor abierto en app.rs | 119 MB | 120 MB\n",
            "a | -5\nb | 10\nc | 0",
            "tipo: lineas\nx | p50 | p95\nlun | 1 ms | 4 ms\nmar | — | 5 ms\nmié | 2 ms | 9 ms\njue | 2 ms | 3 ms",
            "tipo: area\n2026-12-01 | 5\n2026-12-02 | 9\n2026-12-03 | 4",
            "tipo: anillo\nCaché leída | 70\nEntrada nueva | 20\nSalida | 10",
            "tipo: puntos\nfichero | líneas | fallos\napp.rs | 5605 | 9\nviewer.rs | 2522 | 3\ntable.rs | 620 | 1",
            "a | 99999999999999999999999999999999999999999999999999\nb | 1",
            "tipo: lineas\na | 0\nb | 0",
            "solo | 5",
        ];
        for t in texts {
            let c = parse(t).unwrap_or_else(|| panic!("{t:?}"));
            for skin in SKINS {
                for width in [220.0f32, 420.0, 900.0] {
                    let ctx = egui::Context::default();
                    let mut size = Vec2::ZERO;
                    let texts = frame(&ctx, width, vec![], |ui| {
                        let s = c.place(ui, width - 16.0, 12.0);
                        size = s.size;
                        s.show(ui, egui::Id::unique("g"), &Default::default(), &crate::figure::ink(&Default::default(), skin, egui::Color32::BLACK));
                    });
                    assert!(size.x <= width && size.y < 900.0, "{t:?} {width}: {size:?}");
                    assert!(texts.iter().all(|(w, r)| r.right() <= width + 1.0 && r.left() >= -1.0 || panic!("{t:?} {width}: «{w}» se sale: {r:?}")));
                }
            }
        }
    }
}
