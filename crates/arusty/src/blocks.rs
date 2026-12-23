//! Los bloques propios de Arusty en los mensajes: avisos (`> [!NOTE]`), `pasos`, `arbol` y `comparar`. Cada uno se lee con
//! tolerancia (lo que Claude suele escribir en vez de lo pedido) y, si no se entiende, sale el código. Las gráficas van en
//! `chart.rs` y los diagramas en `mermaid.rs`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use egui::{Align, Color32, Pos2, Rect, Shape, Vec2, pos2, vec2};

use crate::config::Theme;
use crate::figure::{Hit, Ink, Pen, Prim, SMALLER, Scene, Sign, Tone, ink, key, label, unpipe};
use crate::markdown::{Block, InChat, Notice, Span};
use crate::pixel_art::{Canvas, P};
use crate::skins::Skin;
use crate::themes::scale::{S1, S2, S3};
use crate::viewer::rgb;

/// Pasos, líneas de una comparación y ficheros de un árbol: con más, sale el código.
const MAX_ROWS: usize = 60;
const MAX_FILES: usize = 300;

/// `titulo: x` o `# x`: el título de un bloque.
fn heading(line: &str) -> Option<String> {
    if let Some(t) = line.strip_prefix('#') {
        return Some(label(t.trim_start_matches('#')));
    }
    let (k, v) = line.split_once(':')?;
    matches!(key(k).as_str(), "titulo" | "title").then(|| label(v))
}

/// Quita la viñeta o el número de una línea de lista.
pub fn unbullet(line: &str) -> &str {
    let t = line.trim_start();
    if let Some(r) = ["- ", "* ", "• "].iter().find_map(|b| t.strip_prefix(b)) {
        return r.trim_start();
    }
    let digits = t.len() - t.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits > 0 && let Some(r) = t[digits..].strip_prefix(". ").or_else(|| t[digits..].strip_prefix(") ")) {
        return r.trim_start();
    }
    t
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Done,
    Now,
    Todo,
    Failed,
}

#[derive(Debug, PartialEq)]
struct Step {
    /// `None`: el bloque no dice cómo va; el paso lleva su número.
    state: Option<State>,
    text: String,
    note: String,
}

/// El estado con el que empieza una línea y lo que sigue.
fn state(t: &str) -> (Option<State>, &str) {
    use State::*;
    if let Some((mark, rest)) = t.strip_prefix('[').and_then(|r| r.split_once(']')) {
        let s = match key(mark).as_str() {
            "x" | "✓" | "✔" | "✅" | "ok" | "hecho" | "listo" | "done" => Some(Done),
            ">" | "~" | "*" | "-" | "/" | "…" | "..." | "→" | "▶" | "en curso" | "en marcha" | "ahora" | "wip" => Some(Now),
            "" | "pendiente" | "todo" => Some(Todo),
            "!" | "✗" | "×" | "❌" | "e" | "error" | "falla" | "fallo" | "bloqueado" => Some(Failed),
            _ => None,
        };
        if s.is_some() {
            return (s, rest.trim_start());
        }
    }
    for (marks, s) in [(&["✅", "✔", "✓", "☑"][..], Done), (&["▶", "🔄", "⏳", "→"][..], Now), (&["⬜", "☐", "○", "◯"][..], Todo), (&["❌", "✗", "✘", "⛔"][..], Failed)] {
        if let Some(rest) = marks.iter().find_map(|m| t.strip_prefix(m)) {
            return (Some(s), rest.trim_start_matches('\u{fe0f}').trim_start());
        }
    }
    (None, t)
}

/// Lee `[x] texto | detalle`, un paso por línea. Una línea con sangría y sin marca es más detalle del paso de antes.
fn parse_steps(text: &str) -> Option<(String, Vec<Step>)> {
    let (mut title, mut out): (String, Vec<Step>) = (String::new(), vec![]);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        if out.is_empty() && let Some(t) = heading(line.trim()) {
            title = t;
            continue;
        }
        let inside = line.starts_with([' ', '\t']);
        let bare = unbullet(line);
        let (s, t) = state(bare);
        if inside && s.is_none() && let Some(last) = out.last_mut() {
            last.note = label(&format!("{} {bare}", last.note));
            continue;
        }
        let (t, note) = [" | ", " — ", " -- ", " :: "].iter().find_map(|sep| t.split_once(sep)).unwrap_or((t, ""));
        out.push(Step { state: s, text: label(t), note: label(note) });
        if out.len() > MAX_ROWS {
            return None;
        }
    }
    // Con alguno marcado, los demás están por hacer.
    if out.iter().any(|s| s.state.is_some()) {
        out.iter_mut().for_each(|s| s.state = s.state.or(Some(State::Todo)));
    }
    (!out.is_empty() && out.iter().all(|s| !s.text.is_empty())).then_some((title, out))
}

/// Lado de la casilla de un paso.
const DOT: f32 = 22.0;

/// Una línea de pasos: tumbada si caben con sus textos; si no, de arriba abajo.
#[allow(clippy::needless_range_loop)] // el índice también da el sitio, el enlace y el número
pub fn steps(ui: &egui::Ui, text: &str, avail: f32, size: f32) -> Option<Scene> {
    let (title, steps) = parse_steps(text)?;
    let small = size * SMALLER;
    let mut pen = Pen::new(ui);
    let y = pen.title(&title, size, avail);
    let n = steps.len();
    let look = |s: &Step| match s.state {
        Some(State::Done) => (Tone::Good, Tone::Good, Some(Sign::Check), "hecho"),
        Some(State::Now) => (Tone::Accent, Tone::Accent, Some(Sign::Play), "en marcha"),
        Some(State::Failed) => (Tone::Bad, Tone::Bad, Some(Sign::Cross), "falla"),
        Some(State::Todo) => (Tone::Fill, Tone::Line, None, "pendiente"),
        None => (Tone::Fill, Tone::Accent, None, ""),
    };
    let node = |pen: &mut Pen, k: usize, c: Pos2| {
        let (fill, border, sign, _) = look(&steps[k]);
        pen.push(Prim::Box { rect: Rect::from_center_size(c, Vec2::splat(DOT)), fill, border });
        match sign {
            Some(sign) => pen.push(Prim::Sign { at: c, sign, tone: Tone::Bg }),
            None => {
                let t = format!("{}", k + 1);
                let h = pen.measure(&t, small, 40.0).y;
                pen.text(c - vec2(0.0, h / 2.0), &t, small, if steps[k].state.is_none() { Tone::Text } else { Tone::Weak }, 40.0, Align::Center);
            }
        }
    };
    // El tramo hasta el paso siguiente: seguido si ya se ha pasado.
    let link = |pen: &mut Pen, k: usize, a: Pos2, b: Pos2| match steps[k].state {
        Some(State::Done) => pen.push(Prim::Path { pts: vec![a, b], width: 2.0, tone: Tone::Good }),
        None => pen.push(Prim::Path { pts: vec![a, b], width: 2.0, tone: Tone::Line }),
        _ => pen.push(Prim::Dash { from: a, to: b, tone: Tone::Line }),
    };
    let hit = |k: usize, r: Rect| {
        let s = &steps[k];
        let tip = [look(s).3, s.note.as_str()].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" · ");
        Hit::new(r, s.text.clone(), tip)
    };
    let alt = steps.iter().enumerate().map(|(k, s)| format!("{}. {} {}", k + 1, s.text, look(s).3)).collect::<Vec<_>>().join("; ");
    let alt = format!("Pasos. {title} {alt}");
    let col = (avail / n as f32).min(size * 15.0);
    let short = |s: &Step| pen.measure(&s.text, size, col - 12.0).y <= size * 4.2 && pen.measure(&s.note, small, col - 12.0).y <= size * 4.2 && s.text.split_whitespace().all(|w| pen.measure(w, size, f32::INFINITY).x <= col - 12.0);
    if (2..=6).contains(&n) && col >= size * 7.5 && steps.iter().all(short) {
        let x = |k: usize| col * (k as f32 + 0.5);
        let mid = y + DOT / 2.0 + 2.0;
        let mut low = 0f32;
        for k in 0..n {
            if k + 1 < n {
                link(&mut pen, k, pos2(x(k) + DOT / 2.0 + 5.0, mid), pos2(x(k + 1) - DOT / 2.0 - 5.0, mid));
            }
            node(&mut pen, k, pos2(x(k), mid).round());
            let mut ty = mid + DOT / 2.0 + 7.0;
            ty += pen.text(pos2(x(k), ty), &steps[k].text, size, Tone::Text, col - 12.0, Align::Center).y + 2.0;
            let (_, border, _, word) = look(&steps[k]);
            for (t, tone) in [(word, if border == Tone::Line { Tone::Weak } else { border }), (steps[k].note.as_str(), Tone::Weak)] {
                if !t.is_empty() {
                    ty += pen.text(pos2(x(k), ty), t, small, tone, col - 12.0, Align::Center).y + 2.0;
                }
            }
            low = low.max(ty);
        }
        for k in 0..n {
            pen.scene.hits.push(hit(k, Rect::from_x_y_ranges(col * k as f32 + 3.0..=col * (k + 1) as f32 - 3.0, y..=low + 2.0)));
        }
        return Some(pen.done(vec2(col * n as f32, low + 4.0), alt));
    }
    let left = DOT + 12.0;
    let mut y = y;
    let mut before: Option<f32> = None;
    for k in 0..n {
        let s = &steps[k];
        let (_, border, _, word) = look(s);
        let top = y;
        let w = pen.measure(word, small, f32::INFINITY).x;
        // La palabra del estado va detrás del texto si cabe; si no, debajo.
        let t = pen.left(pos2(left, y + 3.0), &s.text, size, Tone::Text, avail - left);
        let tone = if border == Tone::Line { Tone::Weak } else { border };
        let mut ty = y + 3.0 + t.y;
        if !word.is_empty() {
            if t.y < size * 2.0 && left + t.x + 10.0 + w <= avail {
                pen.left(pos2(left + t.x + 10.0, y + 3.0 + (size - small) * 0.8), word, small, tone, f32::INFINITY);
            } else {
                ty += 1.0 + pen.left(pos2(left, ty + 1.0), word, small, tone, f32::INFINITY).y;
            }
        }
        if !s.note.is_empty() {
            ty += 2.0 + pen.left(pos2(left, ty + 2.0), &s.note, small, Tone::Weak, avail - left).y;
        }
        let c = pos2(DOT / 2.0 + 1.0, y + DOT / 2.0);
        if let Some(from) = before {
            link(&mut pen, k - 1, pos2(c.x, from), pos2(c.x, c.y - DOT / 2.0 - 3.0));
        }
        node(&mut pen, k, c);
        before = Some(c.y + DOT / 2.0 + 3.0);
        y = ty.max(top + DOT) + 10.0;
        pen.scene.hits.push(hit(k, Rect::from_min_max(pos2(0.0, top - 3.0), pos2(avail, y - 6.0))));
    }
    Some(pen.done(vec2(avail, y - 4.0), alt))
}

#[derive(Debug, PartialEq)]
struct Item {
    text: String,
    /// A favor o en contra; `None`, una viñeta.
    good: Option<bool>,
}

type Sides = Vec<(String, Vec<Item>)>;

/// Lee dos lados (o tres): `# nombre` y sus líneas debajo. `+` es a favor y `-`, en contra, si hay algún `+`; si no, `-` es una
/// viñeta. También vale una tabla `Antes | Ahora`.
fn parse_compare(text: &str) -> Option<(String, Sides)> {
    let mut title = String::new();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| match l.split_once(':') {
            Some((k, v)) if matches!(key(k).as_str(), "titulo" | "title") => {
                title = label(v);
                false
            }
            _ => true,
        })
        .collect();
    if lines.len() > MAX_ROWS {
        return None;
    }
    let rule = |l: &str| l.contains('-') && l.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '='));
    let signed = lines.iter().any(|l| l.starts_with("+ ") || l.contains("| + "));
    let item = |t: &str| {
        let t = t.trim();
        let good = if signed { if t.starts_with("+ ") { Some(true) } else if t.starts_with("- ") { Some(false) } else { None } } else { None };
        Item { text: label(unbullet(t.strip_prefix("+ ").unwrap_or(t))), good }
    };
    let mut sides: Sides = vec![];
    if lines.iter().filter(|l| !rule(l)).all(|l| l.contains('|')) {
        let row = |l: &str| unpipe(l).split('|').map(|c| c.trim().to_string()).collect::<Vec<_>>();
        let mut rows = lines.iter().filter(|l| !rule(l)).map(|l| row(l));
        sides = rows.next()?.into_iter().map(|h| (label(&h), vec![])).collect();
        for r in rows {
            if r.len() > sides.len() {
                return None;
            }
            r.iter().zip(&mut sides).filter(|(c, _)| !c.is_empty()).for_each(|(c, s)| s.1.push(item(c)));
        }
    } else {
        let bullet = |l: &str| ["- ", "* ", "• ", "+ "].iter().any(|b| l.starts_with(b));
        let marked = |l: &str| l.starts_with('#') || l.starts_with("==");
        let any = lines.iter().any(|l| marked(l));
        for (k, l) in lines.iter().enumerate() {
            if rule(l) {
                continue;
            }
            // Sin `#`, es un nombre la línea sin viñeta que va delante de una con ella.
            let names = marked(l) || !any && !bullet(l) && (l.ends_with(':') || lines.get(k + 1).is_some_and(|n| bullet(n)));
            if names {
                sides.push((label(l.trim_matches(['#', '=', ' ']).trim_end_matches(':')), vec![]));
            } else {
                sides.last_mut()?.1.push(item(l));
            }
        }
    }
    ((2..=3).contains(&sides.len()) && sides.iter().all(|s| !s.0.is_empty() && !s.1.is_empty())).then_some((title, sides))
}

/// Los lados, uno al lado de otro; en un panel estrecho, uno encima de otro.
pub fn compare(ui: &egui::Ui, text: &str, avail: f32, size: f32) -> Option<Scene> {
    let (title, sides) = parse_compare(text)?;
    let mut pen = Pen::new(ui);
    let top = pen.title(&title, size, avail);
    let n = sides.len() as f32;
    let gap = 12.0;
    let beside = (avail - gap * (n - 1.0)) / n >= size * 13.0;
    let w = if beside { ((avail - gap * (n - 1.0)) / n).floor() } else { avail };
    let pad = 10.0;
    let sizes = |pen: &Pen, s: &(String, Vec<Item>)| {
        let head = pen.measure(&s.0, size, w - pad * 2.0).y + 12.0;
        let rows: Vec<f32> = s.1.iter().map(|i| pen.measure(&i.text, size, w - pad * 2.0 - 18.0).y + 7.0).collect();
        (head, rows)
    };
    let all: Vec<(f32, Vec<f32>)> = sides.iter().map(|s| sizes(&pen, s)).collect();
    let head = if beside { all.iter().map(|a| a.0).fold(0.0, f32::max) } else { 0.0 };
    let tall = all.iter().map(|a| a.1.iter().sum::<f32>()).fold(0.0, f32::max);
    let (mut x, mut y, mut low) = (0.0, top, top);
    for (k, ((name, items), (own, rows))) in sides.iter().zip(&all).enumerate() {
        let head = head.max(*own);
        let h = head + if beside { tall } else { rows.iter().sum() } + pad;
        let r = Rect::from_min_size(pos2(x, y), vec2(w, h));
        pen.push(Prim::Box { rect: r, fill: Tone::Bg, border: Tone::Series(k) });
        pen.push(Prim::Fill { rect: r.with_max_y(r.top() + head - 4.0).shrink(2.0), tone: Tone::Wash(k) });
        let t = pen.measure(name, size, w - pad * 2.0);
        pen.text(pos2(r.center().x, r.top() + (head - 4.0 - t.y) / 2.0), name, size, Tone::Text, w - pad * 2.0, Align::Center);
        pen.scene.hits.push(Hit::new(r.with_max_y(r.top() + head - 4.0), name.clone(), ""));
        let mut iy = r.top() + head + 4.0;
        for (i, h) in items.iter().zip(rows) {
            let (sign, tone) = match i.good {
                Some(true) => (Sign::Check, Tone::Good),
                Some(false) => (Sign::Cross, Tone::Bad),
                None => (Sign::Dot, Tone::Weak),
            };
            pen.push(Prim::Sign { at: pos2(r.left() + pad + 5.0, iy + size * 0.62), sign, tone });
            pen.left(pos2(r.left() + pad + 18.0, iy), &i.text, size, Tone::Text, w - pad * 2.0 - 18.0);
            let tip = match i.good {
                Some(true) => "a favor",
                Some(false) => "en contra",
                None => "",
            };
            pen.scene.hits.push(Hit::new(Rect::from_min_size(pos2(r.left() + 4.0, iy - 2.0), vec2(w - 8.0, h - 2.0)), format!("{name}: {}", i.text), tip));
            iy += h;
        }
        low = low.max(r.bottom());
        if beside { x += w + gap } else { y = r.bottom() + gap }
    }
    let alt = sides.iter().map(|s| format!("{}: {}", s.0, s.1.iter().map(|i| i.text.as_str()).collect::<Vec<_>>().join(", "))).collect::<Vec<_>>().join(". ");
    Some(pen.done(vec2(avail, low + 2.0), format!("Comparación. {title} {alt}")))
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    depth: usize,
    name: String,
    note: String,
    /// Nuevo, cambiado o borrado.
    change: Option<Change>,
    /// Desde la raíz del árbol.
    path: String,
    dir: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    New,
    Edited,
    Gone,
}

/// Lo que dice una nota de un fichero, y el resto de la nota.
fn change(note: &str) -> (Option<Change>, &str) {
    let t = note.trim().trim_matches(['(', ')', '[', ']']).trim();
    let (word, rest) = t.split_once([' ', ':', ',', ')', ']']).unwrap_or((t, ""));
    // «nueva lógica de caché» habla de la lógica, no del fichero; `(nuevo) lee el uso`, del fichero.
    let about = t[word.len()..].starts_with(' ') && rest.trim_start().starts_with(char::is_alphanumeric);
    let c = match key(word).as_str() {
        "nuevo" | "nueva" | "new" | "cambio" if about => return (None, note.trim()),
        "nuevo" | "nueva" | "new" | "+" | "added" | "anadido" => Change::New,
        "cambia" | "cambiado" | "cambio" | "modificado" | "modificada" | "modified" | "editado" | "m" | "~" => Change::Edited,
        "borrado" | "borrar" | "eliminado" | "deleted" | "removed" | "se" if key(word) != "se" || key(rest).starts_with("borra") => Change::Gone,
        _ => return (None, note.trim()),
    };
    let rest = if key(word) == "se" { rest.trim_start_matches("borra") } else { rest };
    (Some(c), rest.trim_start_matches([':', ',', '-', '—', ' ']).trim())
}

/// Lee un árbol de ficheros, con sangría o con `├──`: `nombre  # nota`.
fn parse_tree(text: &str) -> Option<Vec<Entry>> {
    let mut out: Vec<Entry> = vec![];
    // Las carpetas abiertas: su columna y su entrada.
    let mut open: Vec<(usize, usize)> = vec![];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let drawn = |c: char| matches!(c, '│' | '├' | '└' | '─' | '|' | '`' | '┬' | '-' | '*' | '•') || c.is_whitespace();
        let col = line.chars().take_while(|c| drawn(*c)).map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
        let t = line.trim_start_matches(drawn).trim();
        if t.is_empty() {
            continue;
        }
        let cut = [" # ", "  ", " — ", " -- ", " <- ", " ← ", " // ", "\t", " (", " ["].iter().filter_map(|s| t.find(s).map(|i| (i, s.len()))).min();
        let (name, note) = match cut {
            Some((i, n)) => (&t[..i], if t[i..].starts_with([' ']) && t[i + 1..].starts_with(['(', '[']) { &t[i + 1..] } else { &t[i + n..] }),
            // `main.rs punto de entrada`: con pinta de fichero, lo de detrás es la nota.
            None => match t.split_once(' ') {
                Some((a, b)) if a.contains(['.', '/']) => (a, b),
                _ => (t, ""),
            },
        };
        let (change, note) = change(note.trim_start_matches(['#', ' ', '/', '<', '-', '←', '—']));
        while open.last().is_some_and(|o| o.0 >= col) {
            open.pop();
        }
        let name = label(name);
        let parent = open.last().map(|o| &out[o.1]);
        let base = parent.map_or("", |p| p.path.as_str());
        let own = name.trim_end_matches('/').trim_start_matches("./");
        let path = if own == "." || own.is_empty() { base.to_string() } else if base.is_empty() { own.to_string() } else { format!("{base}/{own}") };
        // Una rama que crece con cada línea no puede juntar megas de rutas.
        if path.len() > 4096 {
            return None;
        }
        let entry = Entry { depth: open.len(), dir: name.ends_with('/') || own == ".", name, note: label(note), change, path };
        if let Some(o) = open.last() {
            out[o.1].dir = true;
        }
        out.push(entry);
        open.push((col, out.len() - 1));
        if out.len() > MAX_FILES {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Los enlaces de un `arbol`: la ruta absoluta de cada fichero que existe. La raíz puede ser la carpeta de la sesión o llevar su
/// nombre delante. Mira el disco: se llama una vez, al leer el mensaje.
pub fn tree_links(text: &str, cwd: &Path) -> Vec<Option<String>> {
    let found = |path: &str| {
        let whole = cwd.join(path);
        let inner = path.split_once('/').filter(|p| cwd.file_name().is_some_and(|n| n == p.0)).map(|p| cwd.join(p.1));
        [Some(whole), inner].into_iter().flatten().find(|p| crate::plataforma::may_check_on_disk(p) && p.is_file()).map(|p| p.display().to_string())
    };
    parse_tree(text).unwrap_or_default().iter().map(|e| if e.dir || e.path.is_empty() { None } else { found(&e.path) }).collect()
}

/// Un árbol de ficheros: un clic en una carpeta la pliega y en un fichero que existe lo abre en el visor.
pub struct Tree {
    entries: Vec<Entry>,
    files: Vec<Option<String>>,
    size: f32,
}

impl Tree {
    pub fn new(text: &str, files: &[Option<String>], size: f32) -> Option<Tree> {
        let entries = parse_tree(text)?;
        let mut files = files.to_vec();
        files.resize(entries.len(), None);
        Some(Tree { entries, files, size })
    }

    /// Las entradas que se ven con esas carpetas plegadas.
    fn shown(&self, folded: &HashSet<usize>) -> Vec<usize> {
        let mut hide: Option<usize> = None;
        (0..self.entries.len())
            .filter(|&i| {
                let d = self.entries[i].depth;
                if hide.is_some_and(|h| d > h) {
                    return false;
                }
                hide = folded.contains(&i).then_some(d);
                true
            })
            .collect()
    }

    pub fn show(&self, ui: &mut egui::Ui, id: egui::Id, ink: &Ink) -> Option<String> {
        let chat = ink.skin.is_some();
        let id = id.with("plegadas");
        let mut folded = ui.data(|d| d.get_temp::<Arc<HashSet<usize>>>(id)).unwrap_or_default();
        let shown = self.shown(&folded);
        let (size, small) = (self.size, self.size * SMALLER);
        let row = (size * 1.75).round();
        let (rect, r) = crate::figure::canvas(ui, vec2(ui.available_width(), row * shown.len() as f32), true);
        if !ui.is_rect_visible(rect) {
            return None;
        }
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, format!("Ficheros. {}", self.entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>().join(", "))));
        // Con muchos niveles en un panel estrecho, la sangría se encoge.
        let deep = self.entries.iter().map(|e| e.depth).max().unwrap_or(0).max(1) as f32;
        let step = (size * 1.5).min(rect.width() * 0.4 / deep).round();
        let over = r.hover_pos().map(|p| ((p.y - rect.top()) / row) as usize).filter(|k| *k < shown.len());
        let p = ui.painter();
        let clip = ui.clip_rect();
        for (k, &i) in shown.iter().enumerate() {
            let line = Rect::from_min_size(pos2(rect.left(), rect.top() + row * k as f32).round(), vec2(rect.width(), row));
            if !clip.intersects(line) {
                continue;
            }
            let e = &self.entries[i];
            if over == Some(k) {
                p.rect_filled(line, 0.0, ink.text.gamma_multiply(0.1));
            }
            for d in 0..e.depth {
                let x = line.left() + step * d as f32 + 7.0;
                p.rect_filled(Rect::from_x_y_ranges(x..=x + if ink.pixel { P } else { 1.0 }, line.y_range()), 0.0, ink.grid);
            }
            let x = line.left() + step * e.depth as f32;
            let c = pos2(x + 8.0, line.center().y);
            icon(p, ink, c, e.dir, folded.contains(&i));
            let (word, tone) = match e.change {
                Some(Change::New) => ("nuevo", ink.good),
                Some(Change::Edited) => ("cambia", ink.warn),
                Some(Change::Gone) => ("se borra", ink.bad),
                None => ("", ink.text),
            };
            // Un fichero que se puede abrir, del color de los enlaces.
            let color = if self.files[i].is_some() { ui.visuals().hyperlink_color } else { ink.text };
            let mut x = x + 22.0;
            for (t, s, color) in [(e.name.as_str(), size, color), (word, small, tone), (e.note.as_str(), small, ink.weak)] {
                let room = line.right() - x;
                if t.is_empty() || room < size * 2.0 {
                    continue;
                }
                let g = one_line(ui, t, s, color, room);
                let w = g.size().x;
                p.galley(pos2(x, line.center().y - g.size().y / 2.0), g, color);
                x += w + size * 0.9;
            }
        }
        let i = shown[over?];
        let e = &self.entries[i];
        let mut tip = if e.path.is_empty() { e.name.clone() } else { e.path.clone() };
        if !e.note.is_empty() {
            tip += &format!("\n{}", e.note);
        }
        let clicked = r.clicked();
        if e.dir {
            r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text_at_pointer(format!("{tip}\nClic: {}", if folded.contains(&i) { "desplegar" } else { "plegar" }));
            if clicked {
                let set = Arc::make_mut(&mut folded);
                if !set.remove(&i) {
                    set.insert(i);
                }
                ui.data_mut(|d| d.insert_temp(id, folded));
                ui.ctx().request_repaint();
            }
            return None;
        }
        if let Some(path) = &self.files[i] {
            r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text_at_pointer(format!("{tip}\nClic: abrirlo en el visor"));
            return clicked.then(|| path.clone());
        }
        crate::figure::point(r, Some(&Hit::new(rect, e.path.clone(), tip)), chat)
    }
}

/// `t` en una línea, cortado con `…` si no cabe.
fn one_line(ui: &egui::Ui, t: &str, size: f32, color: Color32, room: f32) -> Arc<egui::Galley> {
    let font = egui::FontId::new(size, egui::TextStyle::Body.resolve(ui.style()).family);
    let mut job = egui::text::LayoutJob::simple_singleline(t.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(room);
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Una carpeta (abierta o plegada) o una hoja con la esquina doblada, de 14 puntos.
fn icon(p: &egui::Painter, ink: &Ink, c: Pos2, dir: bool, closed: bool) {
    const DIR: &[&str] = &["###....", "#######", "#ooooo#", "#ooooo#", "#ooooo#", "#######"];
    const OPEN: &[&str] = &["###....", "#######", "#......", "#.#####", "#.#ooo#", "#######"];
    const FILE: &[&str] = &[".####..", ".#oo##.", ".#ooo#.", ".#ooo#.", ".#ooo#.", ".#####."];
    let (rows, color) = if !dir { (FILE, ink.weak) } else if closed { (DIR, ink.warn) } else { (OPEN, ink.warn) };
    let mut cv = Canvas::default();
    let s = if ink.pixel { P } else { 1.75 };
    cv.sprite(c - vec2(3.5, 3.0) * s, s, rows, |b| match b {
        b'#' => Some(color),
        b'o' => Some(color.gamma_multiply(0.3)),
        _ => None,
    });
    cv.paint(p);
}

impl Notice {
    fn name(self) -> &'static str {
        match self {
            Notice::Note => "Nota",
            Notice::Tip => "Consejo",
            Notice::Important => "Importante",
            Notice::Warning => "Aviso",
            Notice::Caution => "Peligro",
        }
    }

    fn color(self, ink: &Ink) -> Color32 {
        match self {
            Notice::Note => ink.accent,
            Notice::Tip => ink.good,
            Notice::Important => ink.special,
            Notice::Warning => ink.warn,
            Notice::Caution => ink.bad,
        }
    }
}

/// Ancho de la columna del icono de un aviso y el del panel desde el que cabe; con menos, el icono va delante del nombre.
const SIDE: f32 = 34.0;
const SIDE_FROM: f32 = 300.0;

/// Un aviso: cada clase con su icono, su nombre y su forma, para que no dependan del color. Devuelve el enlace pulsado dentro.
#[allow(clippy::too_many_arguments)]
pub fn notice_ui(ui: &mut egui::Ui, i: usize, kind: Notice, title: &[Span], blocks: &[Block], size: f32, theme: &Theme, wrap: bool, skin: Option<Skin>) -> Option<String> {
    let id = ui.scope_id().with(("aviso", i));
    let base = ink(theme, skin, rgb(theme.background));
    let color = kind.color(&base);
    // Un fondo con un poco de su color: el Markdown de dentro mezcla los suyos con él.
    let fill = crate::pixel_art::blend(if base.pixel { base.fill } else { base.bg }, color, 0.1);
    let mut inside = theme.clone();
    inside.background = [fill.r(), fill.g(), fill.b()];
    let back = ui.painter().add(Shape::Noop);
    let mut link = None;
    let narrow = ui.available_width() < SIDE_FROM;
    let margin = egui::Margin { left: if narrow { S2 as i8 + 2 } else { SIDE as i8 + S2 as i8 }, right: if narrow { S2 as i8 } else { S3 as i8 }, top: S2 as i8 + 2, bottom: S2 as i8 + 2 };
    let r = egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| {
            if narrow {
                ui.add_space(22.0);
            }
            let name = if skin == Some(Skin::Retro) || base.pixel { kind.name().to_uppercase() } else { kind.name().to_string() };
            if base.pixel {
                let (r, _) = ui.allocate_exact_size(vec2(crate::pixel_font::width(&name, P), crate::pixel_font::height(P)), egui::Sense::hover());
                crate::pixel_art::text_in(ui.painter(), r, r.left(), &name, color, None);
            } else {
                ui.add(egui::Label::new(egui::RichText::new(name).size(size).strong().color(color)).selectable(false));
            }
            if !title.is_empty() {
                link = crate::viewer::spans_ui(ui, title, size, true, true, &inside);
            }
            for (k, b) in blocks.iter().enumerate() {
                if k > 0 || base.pixel {
                    ui.add_space(S1);
                }
                link = crate::viewer::block_ui(ui, k, b, None, size, &inside, wrap, skin).or(link.take());
            }
        });
    });
    let rect = crate::pixel_art::snap(r.response.rect);
    ui.painter().set(back, frame(&base, kind, rect, fill, color));
    let mut c = Canvas::default();
    glyph(&mut c, kind, pos2(rect.left() + S2 + SIDE / 2.0 - 2.0, rect.top() + S2 + if narrow { 11.0 } else { 13.0 }), color, base.pixel);
    c.paint(ui.painter());
    link
}

/// La forma de cada aviso: banda a un lado (nota), borde a trazos (consejo), doble borde (importante), franja de obra (aviso) y marco
/// grueso (peligro).
fn frame(ink: &Ink, kind: Notice, r: Rect, fill: Color32, color: Color32) -> Shape {
    let mut c = Canvas::default();
    let line = |c: &mut Canvas, r: Rect, w: f32, color| {
        c.rect(r.left(), r.top(), r.width(), w, color);
        c.rect(r.left(), r.bottom() - w, r.width(), w, color);
        c.rect(r.left(), r.top(), w, r.height(), color);
        c.rect(r.right() - w, r.top(), w, r.height(), color);
    };
    let thin = if ink.pixel { P } else { 1.0 };
    c.rect(r.left(), r.top(), r.width(), r.height(), fill);
    match kind {
        Notice::Note => c.rect(r.left(), r.top(), 4.0, r.height(), color),
        Notice::Tip => {
            let (dash, step) = (6f32, 10f32);
            let mut x = r.left();
            while x < r.right() {
                let w = dash.min(r.right() - x);
                c.rect(x, r.top(), w, thin.max(1.5), color);
                c.rect(x, r.bottom() - thin.max(1.5), w, thin.max(1.5), color);
                x += step;
            }
            let mut y = r.top();
            while y < r.bottom() {
                let h = dash.min(r.bottom() - y);
                c.rect(r.left(), y, thin.max(1.5), h, color);
                c.rect(r.right() - thin.max(1.5), y, thin.max(1.5), h, color);
                y += step;
            }
        }
        Notice::Important => {
            line(&mut c, r, thin, color);
            line(&mut c, r.shrink(thin * 2.0 + 1.0), thin, color.gamma_multiply(0.7));
        }
        Notice::Warning => {
            // Franjas en diagonal, en escalones, a la izquierda.
            line(&mut c, r, thin, color.gamma_multiply(0.7));
            let w = 6.0;
            let mut y = r.top();
            while y < r.bottom() {
                for k in 0..3 {
                    let at = y - k as f32 * P;
                    let (a, b) = (at.max(r.top()), (at + 6.0).min(r.bottom()));
                    if b > a {
                        c.rect(r.left() + k as f32 * w / 3.0, a, w / 3.0, b - a, color);
                    }
                }
                y += 12.0;
            }
        }
        Notice::Caution => {
            line(&mut c, r, 3.0, color);
        }
    }
    c.shape()
}

/// El icono de un aviso, de unos 18 puntos: i, bombilla, estrella, triángulo con «!» y octógono con una ×.
fn glyph(c: &mut Canvas, kind: Notice, center: Pos2, color: Color32, pixel: bool) {
    const NOTE: &[&str] = &["..#####..", ".#######.", "####.####", "#########", "###..####", "####.####", "###...###", ".#######.", "..#####.."];
    const TIP: &[&str] = &["..#####..", ".#######.", ".##.#.##.", ".###.###.", ".###.###.", "..##.##..", "...###...", ".........", "...###..."];
    const STAR: &[&str] = &["....#....", "....#....", "...###...", "#########", ".#######.", "..#####..", "..#####..", ".###.###.", ".#.....#."];
    const WARN: &[&str] = &["....#....", "...###...", "...#.#...", "..##.##..", "..##.##..", ".###.###.", ".#######.", "####.####", "#########"];
    const STOP: &[&str] = &["..#####..", ".#######.", "##.###.##", "###.#.###", "####.####", "###.#.###", "##.###.##", ".#######.", "..#####.."];
    let rows = match kind {
        Notice::Note => NOTE,
        Notice::Tip => TIP,
        Notice::Important => STAR,
        Notice::Warning => WARN,
        Notice::Caution => STOP,
    };
    let s = if pixel { P } else { 2.0 };
    c.sprite((center - Vec2::splat(4.5 * s)).round(), s, rows, |b| (b == b'#').then_some(color));
}

/// Lo que se ve en vez del código de un bloque del chat.
pub enum Shown<'a> {
    Drawn(Arc<crate::figure::Drawn>),
    Scene(Arc<Scene>),
    /// No hay dibujo todavía, o por qué no lo hay.
    Waiting(String),
    /// Una maqueta viva: su texto y si es un SVG.
    Mockup(&'a str, bool),
}

/// Lo que se ve de `block`. `None`: su código, porque no se entiende o porque nadie lo ha pedido vivo.
pub fn in_chat<'a>(ui: &egui::Ui, id: egui::Id, block: &'a InChat, size: f32) -> Option<Shown<'a>> {
    match block {
        InChat::Tour { text, at_ms } => crate::figure::memo(ui, id, text, size, |avail| crate::tour::scene(ui, text, *at_ms, avail, size)).map(Shown::Scene),
        InChat::Marks { text, cwd, shown } => Some(match crate::callouts::cached(ui, id, text, cwd, shown, size)? {
            Ok(s) => Shown::Scene(s),
            Err(why) => Shown::Waiting(why),
        }),
        InChat::Mockup { text, svg, runs } => {
            let on = ui.data(|d| d.get_temp::<bool>(id.with("viva"))).unwrap_or(*runs);
            (on && crate::mockup::missing(ui.ctx()).is_none()).then(|| Shown::Mockup(text, *svg))
        }
    }
}

/// Los botones de una maqueta, además de «Copiar» y «ver código»: abrirla en el Lienzo o, si solo se ve su código, ponerla a funcionar.
/// `runs`: se está viendo. Da el enlace de abrirla.
#[allow(clippy::too_many_arguments)]
pub fn mockup_buttons(ui: &mut egui::Ui, id: egui::Id, text: &str, svg: bool, runs: bool, size: f32, theme: &Theme, skin: Option<Skin>) -> Option<String> {
    use crate::viewer::small_button;
    let mut link = None;
    if runs {
        // Los botones van de derecha a izquierda: con lo que queda tras «Copiar» tienen que caber este, «ver código» y el nombre.
        let narrow = ui.available_width() < size * 24.0;
        let tip = "Abrirla en el Lienzo, para verla grande, señalar algo y retocarlo. Allí tampoco tiene red";
        if small_button(ui, if narrow { "Lienzo" } else { "Abrir en el Lienzo" }, "", size, theme, skin, None, false).on_hover_text(tip).clicked() {
            link = Some(crate::figure::order("lienzo", &format!("{} {text}", if svg { "svg" } else { "html" })));
        }
    } else if small_button(ui, if svg { "Ver el dibujo" } else { "Verla viva" }, "", size, theme, skin, None, false).on_hover_text("Funciona aquí mismo, sin red ni acceso a tus ficheros").clicked() {
        crate::mockup::look_again(ui.ctx());
        ui.data_mut(|d| d.insert_temp(id.with("viva"), true));
        ui.ctx().request_repaint();
    }
    link
}

impl Shown<'_> {
    pub fn show(&self, ui: &mut egui::Ui, id: egui::Id, theme: &Theme, skin: Option<Skin>, bg: Color32) -> Option<String> {
        match self {
            Shown::Drawn(d) => d.show(ui, id, theme, skin, bg),
            Shown::Scene(s) => s.show(ui, id, theme, &ink(theme, skin, bg)),
            Shown::Waiting(why) => {
                crate::callouts::waiting(ui, &ink(theme, skin, bg), why, crate::themes::scale::TEXT);
                None
            }
            Shown::Mockup(text, svg) => {
                crate::mockup::show(ui, id, text, *svg, theme, skin, bg);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::figure::tests::{SKINS, frame, press};

    #[test]
    fn pasos_con_su_estado() {
        use State::*;
        let (t, s) = parse_steps("titulo: Arreglo\n[x] Reproducir | 2 min\n- [>] Escribir el test\n    con dos sesiones\n3. [ ] Arreglar\n[!] Publicar — falta el permiso\n✅ Avisar\nSin marca").unwrap();
        let got: Vec<_> = s.iter().map(|s| (s.state.unwrap(), s.text.as_str(), s.note.as_str())).collect();
        assert_eq!((t.as_str(), got), ("Arreglo", vec![(Done, "Reproducir", "2 min"), (Now, "Escribir el test", "con dos sesiones"), (Todo, "Arreglar", ""), (Failed, "Publicar", "falta el permiso"), (Done, "Avisar", ""), (Todo, "Sin marca", "")]));
        let (_, s) = parse_steps("1. Uno\n2. Dos").unwrap();
        assert!(s.iter().all(|s| s.state.is_none()) && s[1].text == "Dos", "sin marcas, van numerados");
        assert_eq!(parse_steps("[abc] texto").unwrap().1[0].text, "[abc] texto");
        assert!(parse_steps("").is_none() && parse_steps("[x]").is_none() && parse_steps(&"[x] a\n".repeat(100_000)).is_none());
    }

    #[test]
    fn dos_lados_frente_a_frente() {
        let want = |t: &str| {
            let (_, s) = parse_compare(t).unwrap_or_else(|| panic!("{t:?}"));
            s.into_iter().map(|(n, i)| (n, i.into_iter().map(|i| (i.text, i.good)).collect::<Vec<_>>())).collect::<Vec<_>>()
        };
        let plain = vec![("Antes".to_string(), vec![("avisa siempre".to_string(), None)]), ("Ahora".into(), vec![("avisa una vez".into(), None)])];
        for t in ["# Antes\n- avisa siempre\n# Ahora\n- avisa una vez", "Antes:\n- avisa siempre\n\nAhora:\n- avisa una vez", "Antes\n- avisa siempre\n---\nAhora\n- avisa una vez", "| Antes | Ahora |\n|---|---|\n| avisa siempre | avisa una vez |", "== Antes ==\navisa siempre\n== Ahora ==\navisa una vez"] {
            assert_eq!(want(t), plain, "{t:?}");
        }
        let s = want("# A\n+ rápido\n- caro\n# B\n- lento");
        assert_eq!((s[0].1[0].1, s[0].1[1].1, s[1].1[0].1), (Some(true), Some(false), Some(false)));
        for bad in ["# Uno\n- a", "# Uno\n# Dos\n- a", "hola", "", "# A\n- a\n# B\n- b\n# C\n- c\n# D\n- d"] {
            assert_eq!(parse_compare(bad), None, "{bad:?}");
        }
    }

    /// Una celda vacía al principio de una fila no corre las demás de lado.
    #[test]
    fn una_celda_vacia_no_cambia_de_lado_a_las_demas() {
        let (_, s) = parse_compare("| Antes | Ahora |\n|---|---|\n| lento | rápido |\n| | avisa |").unwrap();
        assert_eq!(s.iter().map(|s| s.1.iter().map(|i| i.text.as_str()).collect::<Vec<_>>()).collect::<Vec<_>>(), [vec!["lento"], vec!["rápido", "avisa"]]);
    }

    #[test]
    fn nueva_logica_no_es_un_fichero_nuevo() {
        let t = parse_tree("a.rs # nueva lógica de caché\nb.rs # nuevo\nc.rs (nuevo) lee el uso\nd.rs # nuevo, 20 líneas").unwrap();
        assert_eq!(t.iter().map(|e| (e.change, e.note.as_str())).collect::<Vec<_>>(), [(None, "nueva lógica de caché"), (Some(Change::New), ""), (Some(Change::New), "lee el uso"), (Some(Change::New), "20 líneas")]);
    }

    /// `web/Cargo.toml`, que no existe, no abre el `Cargo.toml` de la carpeta: solo se quita la raíz si es el nombre de la carpeta.
    #[test]
    fn un_fichero_de_otra_carpeta_no_abre_el_de_esta() {
        let cwd = &std::env::current_dir().unwrap(); // la del paquete, con su letra de unidad en Windows
        assert_eq!(tree_links("web/\n  Cargo.toml", cwd), [None, None]);
        assert!(tree_links("arusty/\n  Cargo.toml", cwd)[1].is_some());
    }

    #[test]
    fn arboles_con_sangria_y_con_rayas() {
        let a = parse_tree("src/\n  app.rs  # la ventana\n  chat/\n    vista.rs (nuevo)\nCargo.toml").unwrap();
        let b = parse_tree("src/\n├── app.rs  # la ventana\n├── chat/\n│   └── vista.rs (nuevo)\nCargo.toml").unwrap();
        for t in [&a, &b] {
            assert_eq!(t.iter().map(|e| (e.depth, e.path.as_str(), e.dir)).collect::<Vec<_>>(), [(0, "src", true), (1, "src/app.rs", false), (1, "src/chat", true), (2, "src/chat/vista.rs", false), (0, "Cargo.toml", false)]);
            assert_eq!((t[1].note.as_str(), t[3].change, t[3].note.as_str()), ("la ventana", Some(Change::New), ""));
        }
        let t = parse_tree("app.rs punto de entrada\nviejo.rs # se borra: ya no se usa\nx.rs # cambia, dos líneas\nnotas.md # secciones nuevas").unwrap();
        assert_eq!(t.iter().map(|e| (e.change, e.note.as_str())).collect::<Vec<_>>(), [(None, "punto de entrada"), (Some(Change::Gone), "ya no se usa"), (Some(Change::Edited), "dos líneas"), (None, "secciones nuevas")]);
        // Una rama por línea, cada vez más adentro, y demasiados ficheros: sin colgarse.
        let deep: String = (0..MAX_FILES).map(|n| format!("{}{}\n", " ".repeat(n), "carpeta-larga".repeat(3))).collect();
        assert!(parse_tree(&deep).is_none());
        assert!(parse_tree(&"a\n".repeat(100_000)).is_none() && parse_tree("").is_none());
    }

    #[test]
    fn un_arbol_enlaza_los_ficheros_que_existen_y_se_pliega() {
        let cwd = &std::env::current_dir().unwrap(); // la del paquete, con su letra de unidad en Windows
        let text = "arusty/\n  src/\n    app.rs\n    no-existe.rs\n  Cargo.toml";
        let files = tree_links(text, cwd);
        assert!(files[2].as_deref().is_some_and(|p| p.ends_with("app.rs")) && files[3].is_none() && files[4].is_some() && files[1].is_none(), "{files:?}");
        let tree = Tree::new(text, &files, 12.0).unwrap();
        let ctx = egui::Context::default();
        let run = |events: Vec<egui::Event>| {
            let mut out = None;
            let texts = frame(&ctx, 420.0, events, |ui| out = tree.show(ui, egui::Id::unique("t"), &ink(&Default::default(), Some(Skin::Clasico), Color32::BLACK)));
            (texts, out)
        };
        let click = |name: &str| {
            let (texts, _) = run(vec![]);
            let p = texts.iter().find(|t| t.0 == name).unwrap_or_else(|| panic!("{name}")).1.center();
            run(vec![egui::Event::PointerMoved(p), press(p, true)]);
            run(vec![press(p, false)]).1
        };
        assert_eq!(click("app.rs"), files[2]);
        assert_eq!(click("no-existe.rs"), Some(crate::figure::cite("arusty/src/no-existe.rs")));
        assert_eq!(click("src/"), None);
        assert!(run(vec![]).0.iter().all(|t| t.0 != "app.rs") && run(vec![]).0.iter().any(|t| t.0 == "Cargo.toml"), "plegada");
        click("src/");
        assert!(run(vec![]).0.iter().any(|t| t.0 == "app.rs"));
    }

    /// Los pasos, la comparación y los avisos caben en 220 puntos y se señalan con un clic, en todas las skins.
    #[test]
    fn caben_y_se_senalan() {
        for skin in SKINS {
            for width in [220.0, 420.0, 900.0] {
                let ctx = egui::Context::default();
                let i = ink(&Default::default(), skin, Color32::BLACK);
                let run = |events: Vec<egui::Event>| {
                    let mut out = None;
                    let texts = frame(&ctx, width, events, |ui| {
                        let w = ui.available_width();
                        let a = steps(ui, "[x] Reproducir el fallo | 2 min\n[>] Escribir el test\n[ ] Publicar", w, 12.0).unwrap();
                        let b = compare(ui, "# Antes\n- avisa en cada vuelta de la comprobación\n# Ahora\n- avisa una vez", w, 12.0).unwrap();
                        out = a.show(ui, egui::Id::unique("a"), &Default::default(), &i).or(b.show(ui, egui::Id::unique("b"), &Default::default(), &i));
                        for k in [Notice::Note, Notice::Tip, Notice::Important, Notice::Warning, Notice::Caution] {
                            notice_ui(ui, k as usize, k, &[], &crate::markdown::parse("Un texto con `código` que baja de línea en un panel estrecho."), 12.0, &Default::default(), true, skin);
                        }
                    });
                    (texts, out)
                };
                run(vec![]);
                let (texts, _) = run(vec![]);
                assert!(texts.iter().all(|(t, r)| r.right() <= width + 1.0 && r.left() >= 0.0 || panic!("{skin:?} {width}: «{t}» se sale: {r:?}")));
                let p = texts.iter().find(|t| t.0 == "avisa una vez").unwrap().1.center();
                run(vec![egui::Event::PointerMoved(p), press(p, true)]);
                let got = run(vec![press(p, false)]).1;
                assert_eq!(got, skin.map(|_| crate::figure::cite("Ahora: avisa una vez")), "{skin:?}");
            }
        }
    }
}
