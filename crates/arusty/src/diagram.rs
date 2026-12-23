//! Diagramas `mermaid` de cajas y flechas: `parse` entiende los `flowchart` sencillos (los de estados, clases y tablas los lee
//! `mermaid.rs`), `layout` los coloca por capas con flechas en ángulo recto y `Diagram::paint` los dibuja con los colores de la
//! skin. Si una línea no se entiende no hay diagrama y sale el código. Se coloca una vez por texto, ancho y letra
//! (`figure::cached`), no en cada frame.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, FontId, Pos2, Rect, Shape as Paint, Stroke, Vec2, pos2, vec2};

use crate::config::Theme;
use crate::figure::{Head, Hit, Ink, SMALLER, head_len};
use crate::skins::Skin;
use crate::themes::mix;
use crate::viewer::rgb;

/// Límites de un diagrama: por encima, sale el código. Colocarlo cuesta más que lineal.
const MAX_BYTES: usize = 8 << 10;
pub(crate) const MAX_NODES: usize = 60;
pub(crate) const MAX_EDGES: usize = 90;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Dir {
    Down,
    Up,
    Right,
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Shape {
    /// `[x]` y un nodo sin forma.
    Rect,
    /// `(x)`.
    Round,
    /// `([x])`.
    Pill,
    /// `((x))`.
    Circle,
    /// `{x}`.
    Rhomb,
    /// El principio y el final de un diagrama de estados.
    Start,
    End,
    /// Una nota: con una esquina doblada.
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Line {
    Solid,
    Dotted,
    Thick,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Node {
    pub label: String,
    pub shape: Shape,
    /// Lo que va debajo del nombre, cada parte tras una raya: los campos y los métodos de una clase, las columnas de una tabla.
    pub parts: Vec<String>,
}

impl Node {
    pub fn new(label: impl Into<String>, shape: Shape) -> Node {
        Node { label: label.into(), shape, parts: vec![] }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Edge {
    pub from: usize,
    pub to: usize,
    pub label: String,
    pub line: Line,
    /// La punta al llegar y la de la salida.
    pub head: Head,
    pub tail: Head,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Graph {
    pub dir: Dir,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

/// Rótulo sin comillas, con los `<br>` como saltos de línea y las entidades que usa mermaid.
pub(crate) fn clean(label: &str) -> String {
    let t = label.trim();
    let t = t.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(t);
    let t = t.strip_prefix('`').and_then(|t| t.strip_suffix('`')).unwrap_or(t);
    let mut out = t.to_string();
    for (from, to) in [("<br/>", "\n"), ("<br />", "\n"), ("<br>", "\n"), ("\\n", "\n"), ("<b>", ""), ("</b>", ""), ("<i>", ""), ("</i>", ""), ("#quot;", "\""), ("&quot;", "\""), ("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&")] {
        out = out.replace(from, to);
    }
    out.lines().map(str::trim).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// Parte `text` en órdenes: una por línea o por `;`, sin los comentarios `%%`. Lo que va entre comillas no se mira.
pub(crate) fn statements(text: &str) -> Vec<String> {
    let mut out = vec![];
    for line in text.lines() {
        let (mut quoted, mut cur) = (false, String::new());
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => quoted = !quoted,
                '%' if !quoted && chars.peek() == Some(&'%') => break,
                // El `;` de una entidad (`#quot;`, `&lt;`) no acaba la orden.
                ';' if !quoted && !["#quot", "&quot", "&lt", "&gt", "&amp"].iter().any(|e| cur.ends_with(e)) => {
                    out.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
            cur.push(c);
        }
        out.push(cur);
    }
    out.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

/// El identificador con el que empieza `s` y lo que sigue. Un `-` o un `.` solo cuentan entre dos letras: `a-b` es un
/// nombre y `a-->b` y `a-.->b` son flechas.
pub(crate) fn ident(s: &str) -> Option<(&str, &str)> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut end = 0;
    for (k, &(at, c)) in chars.iter().enumerate() {
        let joined = matches!(c, '-' | '.') && k > 0 && word(chars[k - 1].1) && chars.get(k + 1).is_some_and(|n| word(n.1));
        if !word(c) && !joined {
            break;
        }
        end = at + c.len_utf8();
    }
    (end > 0).then(|| s.split_at(end))
}

/// La forma y el rótulo que siguen a un identificador. `Some(None)`: no lleva; `None`: no se entiende.
#[allow(clippy::type_complexity)]
fn shape(s: &str) -> Option<(Option<(Shape, String)>, &str)> {
    // De la más larga a la más corta: `([` no es un `(` con un rótulo que empieza por `[`.
    const SHAPES: [(&str, &str, Shape); 6] = [("([", "])", Shape::Pill), ("((", "))", Shape::Circle), ("[(", ")]", Shape::Pill), ("[", "]", Shape::Rect), ("(", ")", Shape::Round), ("{", "}", Shape::Rhomb)];
    let Some((open, close, shape)) = SHAPES.into_iter().find(|x| s.starts_with(x.0)) else { return Some((None, s)) };
    let rest = &s[open.len()..];
    // `[/x/]`, `[[x]]`, `{{x}}` y `(((x)))` son otras formas.
    if rest.starts_with(['/', '\\', '[', '(', '{']) {
        return None;
    }
    let (label, rest) = if let Some(q) = rest.trim_start().strip_prefix('"') {
        let (label, rest) = q.split_once('"')?;
        (label, rest.trim_start().strip_prefix(close)?)
    } else {
        rest.split_once(close)?
    };
    Some((Some((shape, clean(label))), rest))
}

/// Una flecha y su rótulo, y lo que sigue.
fn link(s: &str) -> Option<(Line, bool, String, &str)> {
    let run = |s: &str, c: char| s.len() - s.trim_start_matches(c).len();
    // Tras el trazo: la punta, o nada si es una línea.
    let head = |rest: &'_ str| rest.starts_with('>');
    let (line, arrow, label, rest) = if s.starts_with("-.") {
        let after = s[1..].trim_start_matches('.');
        if let Some(rest) = after.strip_prefix('-') {
            (Line::Dotted, head(rest), "", rest)
        } else {
            let at = after.find(".-")?;
            let rest = after[at..].trim_start_matches('.').strip_prefix('-')?;
            (Line::Dotted, head(rest), &after[..at], rest)
        }
    } else {
        let (c, line) = if s.starts_with("--") { ('-', Line::Solid) } else if s.starts_with("==") { ('=', Line::Thick) } else { return None };
        let n = run(s, c);
        let rest = &s[n..];
        if head(rest) || n > 2 {
            (line, head(rest), "", rest)
        } else {
            // `--x B` y `--o B` son otras puntas, no un rótulo.
            let mut start = rest.chars();
            if matches!(start.next(), Some('x' | 'o')) && start.next().is_none_or(char::is_whitespace) {
                return None;
            }
            let at = rest.find(&c.to_string().repeat(2))?;
            let tail = &rest[at..];
            let n = run(tail, c);
            let end = &tail[n..];
            if !head(end) && n < 3 {
                return None;
            }
            (line, head(end), &rest[..at], end)
        }
    };
    let rest = if arrow { &rest[1..] } else { rest };
    // `A ---o B`, `A <--> B`: puntas que no se dibujan.
    if !arrow && (rest.starts_with("o ") || rest.starts_with("x ")) {
        return None;
    }
    match rest.trim_start().strip_prefix('|') {
        Some(r) => {
            let (label, rest) = r.split_once('|')?;
            Some((line, arrow, clean(label), rest))
        }
        None => Some((line, arrow, clean(label), rest)),
    }
}

/// El diagrama de `text`, o `None` si no es un `flowchart`, si alguna línea no se entiende o si pasa de los límites.
pub(crate) fn parse(text: &str) -> Option<Graph> {
    if text.len() > MAX_BYTES {
        return None;
    }
    let lines = statements(text);
    let mut lines = lines.iter().map(String::as_str);
    let mut head = lines.next()?.split_whitespace();
    if !matches!(head.next(), Some("flowchart" | "graph")) {
        return None;
    }
    let dir = match head.next() {
        None | Some("TD" | "TB") => Dir::Down,
        Some("BT") => Dir::Up,
        Some("LR") => Dir::Right,
        Some("RL") => Dir::Left,
        _ => return None,
    };
    if head.next().is_some() {
        return None;
    }
    let mut g = Graph { dir, nodes: vec![], edges: vec![] };
    let mut ids: HashMap<String, usize> = HashMap::new();
    let (mut groups, mut open) = (vec![], 0);
    for line in lines {
        match line.split_whitespace().next()? {
            // Un grupo se aplana: sus nodos quedan con los demás.
            "subgraph" => {
                groups.push(ident(line["subgraph".len()..].trim_start()).map_or(String::new(), |x| x.0.to_string()));
                open += 1;
                continue;
            }
            "end" if line == "end" => {
                open -= 1;
                if open < 0 {
                    return None;
                }
                continue;
            }
            // La dirección de un grupo y los colores no cambian lo que dice el diagrama.
            "direction" if open > 0 => continue,
            "style" | "classDef" | "class" | "linkStyle" => continue,
            _ => {}
        }
        // `A & B --> C`: cada nodo de un lado con cada uno del otro.
        let mut rest = line;
        let mut before: Option<(Vec<usize>, (Line, bool, String))> = None;
        loop {
            let mut side = vec![];
            loop {
                let (id, after) = ident(rest.trim_start())?;
                let (form, after) = shape(after)?;
                let n = *ids.entry(id.to_string()).or_insert_with(|| {
                    g.nodes.push(Node::new(id, Shape::Rect));
                    g.nodes.len() - 1
                });
                if let Some((shape, label)) = form {
                    g.nodes[n] = Node::new(if label.is_empty() { id.to_string() } else { label }, shape);
                }
                side.push(n);
                rest = after;
                if let Some(class) = rest.strip_prefix(":::") {
                    rest = ident(class)?.1;
                }
                rest = rest.trim_start();
                match rest.strip_prefix('&') {
                    Some(r) => rest = r,
                    None => break,
                }
            }
            if let Some((from, (line, arrow, label))) = before.take() {
                for &from in &from {
                    for &to in &side {
                        // Una flecha de un nodo a sí mismo no tiene sitio entre dos capas.
                        if from == to {
                            return None;
                        }
                        g.edges.push(Edge { from, to, label: label.clone(), line, head: if arrow { Head::Arrow } else { Head::None }, tail: Head::None });
                    }
                }
            }
            if g.nodes.len() > MAX_NODES || g.edges.len() > MAX_EDGES {
                return None;
            }
            if rest.is_empty() {
                break;
            }
            let (line, arrow, label, after) = link(rest)?;
            before = Some((side, (line, arrow, label)));
            rest = after;
        }
    }
    // Una flecha a un grupo entero no se puede aplanar.
    if open != 0 || g.nodes.is_empty() || groups.iter().any(|id| ids.contains_key(id)) {
        return None;
    }
    Some(g)
}

/// Separación entre dos nodos de una capa, entre dos trazos paralelos y de una capa a la siguiente.
const GAP: f32 = 18.0;
const TRACK: f32 = 10.0;
const HEAD: f32 = 16.0;
/// Entre las salidas de un mismo nodo.
const PORT: f32 = 14.0;

/// Un diagrama ya colocado, con el origen en su esquina de arriba a la izquierda.
struct Layout {
    size: Vec2,
    nodes: Vec<Rect>,
    /// Un trazo por flecha, del origen al destino, solo con tramos horizontales y verticales.
    paths: Vec<Vec<Pos2>>,
    /// La flecha va contra el sentido del diagrama: vuelve a un paso anterior.
    back: Vec<bool>,
    /// Caja del rótulo de cada flecha que lo lleva.
    labels: Vec<Option<Rect>>,
}

/// Las flechas que cierran un ciclo: las que llegan a un nodo del camino que se está recorriendo.
fn back_edges(g: &Graph) -> Vec<bool> {
    fn visit(g: &Graph, out: &[Vec<usize>], n: usize, state: &mut [u8], back: &mut [bool]) {
        state[n] = 1;
        for &e in &out[n] {
            match state[g.edges[e].to] {
                0 => visit(g, out, g.edges[e].to, state, back),
                1 => back[e] = true,
                _ => {}
            }
        }
        state[n] = 2;
    }
    let mut out = vec![vec![]; g.nodes.len()];
    let mut entries = vec![0; g.nodes.len()];
    for (k, e) in g.edges.iter().enumerate() {
        out[e.from].push(k);
        entries[e.to] += 1;
    }
    let (mut state, mut back) = (vec![0u8; g.nodes.len()], vec![false; g.edges.len()]);
    let (roots, rest): (Vec<usize>, Vec<usize>) = (0..g.nodes.len()).partition(|&n| entries[n] == 0);
    for n in roots.into_iter().chain(rest) {
        if state[n] == 0 {
            visit(g, &out, n, &mut state, &mut back);
        }
    }
    back
}

/// Coloca una fila de elementos (centro deseado y media anchura) sin que se pisen y sin cambiar su orden, moviendo lo mínimo;
/// los de más `weight` se mueven menos. Regresión isotónica: los que se pisan forman un grupo que va a su media.
fn place(want: &[f32], half: &[f32], weight: &[f32]) -> Vec<f32> {
    let mut shift = 0.0;
    let mut shifts = vec![];
    // Grupos seguidos: cuántos son, su peso y su centro sin las separaciones.
    let mut groups: Vec<(usize, f32, f32)> = vec![];
    for k in 0..want.len() {
        if k > 0 {
            shift += half[k - 1] + GAP + half[k];
        }
        shifts.push(shift);
        let mut g = (1, weight[k], want[k] - shift);
        while let Some(&last) = groups.last().filter(|l| l.2 > g.2) {
            groups.pop();
            let w = last.1 + g.1;
            g = (last.0 + g.0, w, (last.2 * last.1 + g.2 * g.1) / w);
        }
        groups.push(g);
    }
    groups.iter().flat_map(|g| std::iter::repeat_n(g.2, g.0)).zip(shifts).map(|(c, s)| c + s).collect()
}

/// Cuánto baja el borde de una forma a `dx` de su centro, de 0 a 1: en un rombo, las flechas llegan a su lado inclinado.
fn edge_at(shape: Shape, dx: f32, half: f32) -> f32 {
    let t = (dx.abs() / half.max(1.0)).min(1.0);
    match shape {
        Shape::Rhomb => 1.0 - t,
        Shape::Circle | Shape::Start | Shape::End => (1.0 - t * t).sqrt(),
        _ => 1.0,
    }
}

/// Tamaño de un nodo para un rótulo de `text`; `line` es el alto de una línea.
fn node_size(shape: Shape, text: Vec2, line: f32) -> Vec2 {
    let v = match shape {
        Shape::Rect => text + vec2(20.0, 14.0),
        Shape::Round | Shape::Pill => text + vec2(28.0, 14.0),
        Shape::Circle if text.x <= line * 4.0 => Vec2::splat(text.length() + 10.0),
        Shape::Circle => text * 1.42 + Vec2::splat(10.0),
        // El texto cabe en un rombo si su ancho y su alto, en proporción a los del rombo, suman 1.
        Shape::Rhomb if text.y < line * 1.5 => vec2(text.x * 1.5 + 24.0, text.y * 3.0 + 8.0),
        Shape::Rhomb => vec2(text.x * 1.8 + 12.0, text.y * 2.25 + 8.0),
        Shape::Start => Vec2::splat(line),
        Shape::End => Vec2::splat(line * 1.3),
        Shape::Note => text + vec2(24.0, 12.0),
    };
    // Pares: la mitad es un número entero y el centro cae en un píxel.
    vec2((v.x / 2.0).ceil() * 2.0, (v.y / 2.0).ceil() * 2.0)
}

/// Un tramo entre dos capas seguidas: de `up` a `down` (índices de `Vertex`), con los puntos donde sale y llega.
struct Seg {
    up: usize,
    down: usize,
    a: f32,
    b: f32,
    track: usize,
    /// Es de una flecha que vuelve atrás.
    back: bool,
}

/// Un nodo o el hueco por donde pasa una flecha larga (y el rótulo de una flecha).
struct Vertex {
    /// Media medida a lo ancho de la capa y a lo largo del diagrama.
    half: Vec2,
    layer: usize,
    c: f32,
}

/// Coloca `g` en la dirección `dir`. `sizes` y `labels`: lo que ocupan cada nodo y cada rótulo de flecha.
///
/// Por capas: una flecha va siempre a una capa posterior (las que vuelven se colocan al revés) y, si se salta capas, reserva
/// un hueco en cada una. Entre dos capas no hay nodos: ahí van los tramos cruzados, cada uno en su carril. Así ninguna
/// flecha pasa por encima de un nodo.
fn layout(g: &Graph, dir: Dir, sizes: &[Vec2], labels: &[Vec2]) -> Layout {
    let across = matches!(dir, Dir::Down | Dir::Up);
    // En coordenadas del diagrama: `x` a lo ancho de la capa, `y` a lo largo.
    let turn = |v: Vec2| if across { v } else { vec2(v.y, v.x) };
    let back = back_edges(g);
    let ends: Vec<(usize, usize)> = g.edges.iter().zip(&back).map(|(e, b)| if *b { (e.to, e.from) } else { (e.from, e.to) }).collect();
    let len = |e: usize| if g.edges[e].label.is_empty() { 1 } else { 2 };
    // Capa de cada nodo: la del camino más largo hasta él.
    let mut layer = vec![0usize; g.nodes.len()];
    for _ in 0..g.nodes.len() {
        let mut moved = false;
        for (e, &(u, v)) in ends.iter().enumerate() {
            if layer[v] < layer[u] + len(e) {
                layer[v] = layer[u] + len(e);
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    // Un nodo al que no llega nada va junto a lo que alimenta, no en la primera capa.
    for n in 0..g.nodes.len() {
        if ends.iter().all(|&(_, v)| v != n)
            && let Some(l) = ends.iter().enumerate().filter(|(_, x)| x.0 == n).map(|(e, x)| layer[x.1] - len(e)).min()
        {
            layer[n] = l;
        }
    }
    let mut vs: Vec<Vertex> = sizes.iter().zip(&layer).map(|(&s, &layer)| Vertex { half: turn(s) / 2.0, layer, c: 0.0 }).collect();
    let mut segs: Vec<Seg> = vec![];
    // Los tramos de cada flecha, en orden, y el hueco de su rótulo.
    let mut chains: Vec<Vec<usize>> = vec![];
    let mut tags: Vec<Option<usize>> = vec![];
    for (e, &(u, v)) in ends.iter().enumerate() {
        let (mut prev, mut chain, mut tag) = (u, vec![], None);
        for l in layer[u] + 1..layer[v] {
            // El rótulo, en la capa siguiente al nodo de donde sale la flecha: junto a la decisión que lo explica.
            let named = !g.edges[e].label.is_empty() && l == if back[e] { layer[v] - 1 } else { layer[u] + 1 };
            vs.push(Vertex { half: if named { turn(labels[e]) / 2.0 + vec2(2.0, 2.0) } else { vec2(1.0, 0.0) }, layer: l, c: 0.0 });
            if named {
                tag = Some(vs.len() - 1);
            }
            chain.push(segs.len());
            segs.push(Seg { up: prev, down: vs.len() - 1, a: 0.0, b: 0.0, track: 0, back: back[e] });
            prev = vs.len() - 1;
        }
        chain.push(segs.len());
        segs.push(Seg { up: prev, down: v, a: 0.0, b: 0.0, track: 0, back: back[e] });
        chains.push(chain);
        tags.push(tag);
    }
    let count = vs.iter().map(|v| v.layer).max().unwrap_or(0) + 1;
    let mut layers: Vec<Vec<usize>> = vec![vec![]; count];
    for (k, v) in vs.iter().enumerate() {
        layers[v.layer].push(k);
    }
    let (mut ups, mut downs) = (vec![vec![]; vs.len()], vec![vec![]; vs.len()]);
    for s in &segs {
        ups[s.down].push(s.up);
        downs[s.up].push(s.down);
    }
    let mut by_layer = vec![vec![]; count];
    segs.iter().enumerate().for_each(|(k, s)| by_layer[vs[s.up].layer].push(k));
    // Orden dentro de cada capa: cada elemento, a la altura media de sus vecinos; se queda el orden con menos cruces.
    let crossings = |layers: &[Vec<usize>]| {
        let mut at = vec![0usize; vs.len()];
        layers.iter().for_each(|l| l.iter().enumerate().for_each(|(k, &v)| at[v] = k));
        let cross = |s: &Seg, t: &Seg| (at[s.up] as i32 - at[t.up] as i32) * (at[s.down] as i32 - at[t.down] as i32) < 0;
        by_layer.iter().map(|l| l.iter().enumerate().map(|(i, &s)| l[i + 1..].iter().filter(|&&t| cross(&segs[s], &segs[t])).count()).sum::<usize>()).sum::<usize>()
    };
    let mut best = (crossings(&layers), layers.clone());
    for round in 0..8 {
        if best.0 == 0 {
            break;
        }
        let down = round % 2 == 0;
        for k in 0..count {
            let l = if down { k } else { count - 1 - k };
            let mut at = vec![0f32; vs.len()];
            layers.iter().for_each(|l| l.iter().enumerate().for_each(|(k, &v)| at[v] = k as f32));
            let near = if down { &ups } else { &downs };
            let key = |v: usize| if near[v].is_empty() { at[v] } else { near[v].iter().map(|&u| at[u]).sum::<f32>() / near[v].len() as f32 };
            layers[l].sort_by(|&a, &b| key(a).total_cmp(&key(b)));
        }
        let n = crossings(&layers);
        if n < best.0 {
            best = (n, layers.clone());
        }
    }
    let layers = best.1;
    // Centro de cada elemento: el de sus vecinos, sin pisar a los de al lado. Las flechas que vuelven atrás no cuentan si hay
    // otras: así el camino principal queda recto y la vuelta va por un lado.
    let only = |s: &&Seg, v: usize, down: bool| !s.back || !segs.iter().any(|t| !t.back && if down { t.down == v } else { t.up == v });
    let main_ups: Vec<Vec<usize>> = (0..vs.len()).map(|v| segs.iter().filter(|s| s.down == v && only(s, v, true)).map(|s| s.up).collect()).collect();
    let main_downs: Vec<Vec<usize>> = (0..vs.len()).map(|v| segs.iter().filter(|s| s.up == v && only(s, v, false)).map(|s| s.down).collect()).collect();
    let halves: Vec<Vec<f32>> = layers.iter().map(|l| l.iter().map(|&v| vs[v].half.x).collect()).collect();
    for (l, half) in layers.iter().zip(&halves) {
        let c = place(&vec![0.0; l.len()], half, &vec![1.0; l.len()]);
        l.iter().zip(c).for_each(|(&v, c)| vs[v].c = c);
    }
    let mut weight = vec![1.0; vs.len()];
    segs.iter().filter(|s| s.back && s.down >= g.nodes.len()).for_each(|s| weight[s.down] = 0.01);
    for round in 0..11 {
        for k in 0..count {
            let l = if round % 2 == 0 { k } else { count - 1 - k };
            let near = if round % 2 == 0 { &main_ups } else { &main_downs };
            let want: Vec<f32> = layers[l].iter().map(|&v| if near[v].is_empty() { vs[v].c } else { near[v].iter().map(|&u| vs[u].c).sum::<f32>() / near[v].len() as f32 }).collect();
            let c = place(&want, &halves[l], &layers[l].iter().map(|&v| weight[v]).collect::<Vec<_>>());
            layers[l].iter().zip(c).for_each(|(&v, c)| vs[v].c = c);
        }
    }
    // Una flecha larga baja recta si alguno de sus huecos está en un sitio que deja libre a todos.
    for (chain, &(u, v)) in chains.iter().zip(&ends).filter(|(c, _)| c.len() > 2) {
        let holes: Vec<usize> = chain[1..].iter().map(|&s| segs[s].up).collect();
        let free = |c: f32| holes.iter().all(|&h| layers[vs[h].layer].iter().all(|&o| o == h || (vs[o].c - c).abs() >= vs[o].half.x + vs[h].half.x + GAP / 2.0));
        let far = |c: f32| (c - vs[u].c).abs() + (c - vs[v].c).abs();
        if let Some(c) = holes.iter().map(|&h| vs[h].c).filter(|&c| free(c)).min_by(|a, b| far(*a).total_cmp(&far(*b))) {
            holes.iter().for_each(|&h| vs[h].c = c);
        }
    }
    let low = vs.iter().map(|v| v.c - v.half.x).fold(f32::INFINITY, f32::min);
    vs.iter_mut().for_each(|v| v.c = (v.c - low).round());
    // Una punta en la salida necesita su sitio.
    let tails = g.edges.iter().any(|e| e.tail != Head::None);
    // Salidas y llegadas de cada nodo, repartidas en su lado en el orden de lo que tienen enfrente.
    for v in 0..g.nodes.len() {
        for out in [true, false] {
            let mut mine: Vec<usize> = (0..segs.len()).filter(|&s| if out { segs[s].up == v } else { segs[s].down == v }).collect();
            let other = |s: usize| vs[if out { segs[s].down } else { segs[s].up }].c;
            mine.sort_by(|&a, &b| other(a).total_cmp(&other(b)));
            // La única que avanza va en el centro, y las que vuelven, a sus lados.
            let mut main = mine.iter().enumerate().filter(|(_, s)| !segs[**s].back).map(|(k, _)| k as f32);
            let mid = match (main.next(), main.next()) {
                (Some(k), None) => k,
                _ => (mine.len() as f32 - 1.0) / 2.0,
            };
            // Dos triángulos o dos rombos necesitan más sitio que dos trazos.
            let port = if out && tails { PORT + 8.0 } else { PORT };
            let step = port.min(vs[v].half.x * 0.6 / mid.max(mine.len() as f32 - 1.0 - mid).max(1.0));
            for (k, &s) in mine.iter().enumerate() {
                let c = (vs[v].c + (k as f32 - mid) * step).round();
                if out { segs[s].a = c } else { segs[s].b = c }
            }
        }
    }
    for s in &mut segs {
        if s.up >= g.nodes.len() {
            s.a = vs[s.up].c;
        }
        if s.down >= g.nodes.len() {
            s.b = vs[s.down].c;
        }
    }
    // Un escalón de pocos píxeles se quita moviendo la única flecha de ese lado del nodo.
    for s in &mut segs {
        let Seg { up, down, a, b, .. } = *s;
        if (a - b).abs() >= PORT || a == b {
            continue;
        }
        if down < g.nodes.len() && ups[down].len() == 1 && (a - vs[down].c).abs() < vs[down].half.x * 0.6 {
            s.b = a;
        } else if up < g.nodes.len() && downs[up].len() == 1 && (b - vs[up].c).abs() < vs[up].half.x * 0.6 {
            s.a = b;
        }
    }
    // Carril de cada tramo cruzado, y con ellos el alto de cada hueco entre capas.
    let mut at = vec![0f32; count];
    let mut starts = vec![0f32; count];
    let mut y = 0.0;
    for l in 0..count {
        let half = layers[l].iter().map(|&v| vs[v].half.y).fold(0.0, f32::max);
        at[l] = y + half;
        y += half * 2.0;
        // La punta de una flecha que vuelve cae al principio del hueco.
        let lead = if tails || by_layer[l].iter().any(|&s| segs[s].back) { HEAD } else { TRACK };
        starts[l] = y + lead;
        let mut left: Vec<usize> = by_layer[l].iter().copied().filter(|&s| segs[s].a != segs[s].b).collect();
        // Si `p` sale por donde `q` llega, el carril de `p` va antes: si no, los dos trazos se montarían.
        let before = |p: usize, q: usize| p != q && (segs[p].a - segs[q].b).abs() < TRACK;
        let mut done: Vec<(usize, usize)> = vec![];
        while !left.is_empty() {
            let k = left.iter().position(|&q| !left.iter().any(|&p| before(p, q))).unwrap_or(0);
            let q = left.remove(k);
            let span = |s: usize| (segs[s].a.min(segs[s].b) - 6.0, segs[s].a.max(segs[s].b) + 6.0);
            let mut t = done.iter().filter(|(p, _)| before(*p, q)).map(|(_, t)| t + 1).max().unwrap_or(0);
            while done.iter().any(|&(p, u)| u == t && span(p).0 < span(q).1 && span(q).0 < span(p).1) {
                t += 1;
            }
            done.push((q, t));
        }
        let tracks = done.iter().map(|d| d.1 + 1).max().unwrap_or(0);
        for (s, t) in done {
            segs[s].track = t;
        }
        if l + 1 < count {
            y += lead + tracks.saturating_sub(1) as f32 * TRACK + HEAD;
        }
    }
    let wide = vs.iter().map(|v| v.c + v.half.x).fold(0.0, f32::max);
    // Los trazos pueden salir de la caja de los nodos solo por redondeo: dos puntos de margen.
    let total = vec2(wide + 2.0, y + 2.0);
    let point = |c: f32, m: f32| match dir {
        Dir::Down => pos2(c, m),
        Dir::Up => pos2(c, total.y - m),
        Dir::Right => pos2(m, c),
        Dir::Left => pos2(total.y - m, c),
    };
    let boxed = |v: usize, grow: f32| {
        let (c, m, h) = (vs[v].c, at[vs[v].layer], vs[v].half + Vec2::splat(grow));
        Rect::from_two_pos(point(c - h.x, m - h.y), point(c + h.x, m + h.y))
    };
    let paths = chains
        .iter()
        .zip(&back)
        .zip(&ends)
        .map(|((chain, &back), &(u, v))| {
            let (first, last) = (&segs[chain[0]], &segs[chain[chain.len() - 1]]);
            let reach = |n: usize, c: f32| vs[n].half.y * edge_at(g.nodes[n].shape, c - vs[n].c, vs[n].half.x);
            let mut pts = vec![point(first.a, at[layer[u]] + reach(u, first.a))];
            for &s in chain {
                let s = &segs[s];
                if s.a != s.b {
                    let m = starts[vs[s.up].layer] + s.track as f32 * TRACK;
                    pts.extend([point(s.a, m), point(s.b, m)]);
                }
            }
            pts.push(point(last.b, at[layer[v]] - reach(v, last.b)));
            if back {
                pts.reverse();
            }
            pts
        })
        .collect();
    Layout {
        size: if across { total } else { vec2(total.y, total.x) },
        nodes: (0..g.nodes.len()).map(|n| boxed(n, 0.0)).collect(),
        paths,
        back,
        labels: tags.iter().map(|t| t.map(|v| boxed(v, -2.0))).collect(),
    }
}

/// Coloca `g` para un ancho de `avail`: en su dirección o, si no cabe, de arriba abajo, partiendo cada vez más los rótulos.
/// Si no cabe de ninguna forma, la más estrecha. `measure(rótulo, ancho máximo, es de una flecha)` da lo que ocupa un texto.
/// Devuelve también el ancho con el que se parten los rótulos.
fn fit(g: &Graph, avail: f32, size: f32, measure: &mut dyn FnMut(&str, f32, bool) -> Vec2) -> (Layout, f32) {
    let mut best: Option<(Layout, f32)> = None;
    let sideways = matches!(g.dir, Dir::Right | Dir::Left);
    for dir in [Some(g.dir), sideways.then_some(Dir::Down)].into_iter().flatten() {
        for wrap in [size * 14.0, size * 9.0, size * 6.0] {
            let line = size * 1.2;
            let sizes: Vec<Vec2> = g.nodes.iter().map(|n| {
                let name = node_size(n.shape, measure(&n.label, wrap, false), line);
                n.parts.iter().fold(name, |s, p| {
                    let p = measure(p, wrap * PART_WRAP, true) + vec2(20.0, PART_PAD * 2.0);
                    ((vec2(s.x.max(p.x), s.y + p.y)) / 2.0).ceil() * 2.0
                })
            }).collect();
            let labels: Vec<Vec2> = g.edges.iter().map(|e| if e.label.is_empty() { Vec2::ZERO } else { ((measure(&e.label, wrap, true) + vec2(6.0, 2.0)) / 2.0).ceil() * 2.0 }).collect();
            let l = layout(g, dir, &sizes, &labels);
            if l.size.x <= avail {
                return (l, wrap);
            }
            if best.as_ref().is_none_or(|b| l.size.x < b.0.size.x) {
                best = Some((l, wrap));
            }
        }
    }
    best.expect("hay al menos una dirección")
}

/// Aire de cada parte de un nodo, y cuánto más ancha que un rótulo puede ser.
const PART_PAD: f32 = 6.0;
const PART_WRAP: f32 = 2.0;

/// Un diagrama leído y colocado.
pub struct Diagram {
    graph: Graph,
    layout: Layout,
    hits: Vec<Hit>,
    /// Ancho con el que se parten los rótulos y tamaño de su letra.
    wrap: f32,
    size: f32,
}

/// El texto centrado y partido a `wrap`, sin partir palabras (ni los trozos de una ruta).
fn label(ui: &egui::Ui, text: &str, wrap: f32, size: f32, color: Color32) -> Arc<egui::Galley> {
    let font = FontId::new(size, egui::TextStyle::Body.resolve(ui.style()).family);
    let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, f32::INFINITY);
    let (line, word) = crate::table::text_widths(&ui.fonts_mut(|f| f.layout_job(job.clone())));
    if line > wrap {
        job.wrap.max_width = wrap.max(word.ceil() + 1.0);
    }
    job.halign = egui::Align::Center;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Una parte de un nodo: a la izquierda, cada línea entera si cabe.
fn part(ui: &egui::Ui, text: &str, wrap: f32, size: f32, color: Color32) -> Arc<egui::Galley> {
    crate::figure::left(ui, text, size, color, wrap * PART_WRAP)
}

impl Diagram {
    /// Coloca `graph` para `avail` puntos de ancho.
    pub(crate) fn new(ui: &egui::Ui, graph: Graph, avail: f32, size: f32) -> Diagram {
        let parts: std::collections::HashSet<&str> = graph.nodes.iter().flat_map(|n| n.parts.iter().map(String::as_str)).collect();
        let mut measure = |t: &str, wrap: f32, small: bool| {
            if small && parts.contains(t) {
                return part(ui, t, wrap / PART_WRAP, size * SMALLER, Color32::WHITE).size();
            }
            label(ui, t, wrap, if small { size * SMALLER } else { size }, Color32::WHITE).size()
        };
        let (layout, wrap) = fit(&graph, avail, size, &mut measure);
        let name = |n: usize| graph.nodes[n].label.replace('\n', " ");
        let mut hits: Vec<Hit> = layout.nodes.iter().enumerate().filter(|(n, _)| !graph.nodes[*n].label.is_empty()).map(|(n, r)| Hit::new(*r, name(n), "")).collect();
        for (e, r) in graph.edges.iter().zip(&layout.labels) {
            if let Some(r) = r {
                let end = |n: usize| if graph.nodes[n].label.is_empty() { if graph.nodes[n].shape == Shape::End { "fin".to_string() } else { "inicio".to_string() } } else { name(n) };
                hits.push(Hit::new(*r, format!("{} → {}: {}", end(e.from), end(e.to), e.label.replace('\n', " ")), ""));
            }
        }
        Diagram { hits, graph, layout, wrap, size }
    }

    /// Lo dibuja y devuelve el nodo señalado. Con una barra si no cabe.
    pub fn show(&self, ui: &mut egui::Ui, id: egui::Id, theme: &Theme, ink: &Ink) -> Option<String> {
        if self.layout.size.x > ui.available_width() {
            crate::table::wide(ui, id, theme, |ui| self.paint(ui, theme, ink))
        } else {
            self.paint(ui, theme, ink)
        }
    }

    fn paint(&self, ui: &mut egui::Ui, theme: &Theme, ink: &Ink) -> Option<String> {
        let chat = ink.skin.is_some();
        let (rect, r) = crate::figure::canvas(ui, self.layout.size, chat);
        if !ui.is_rect_visible(rect) {
            return None;
        }
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, format!("Diagrama. {}", self.graph.nodes.iter().map(|n| n.label.as_str()).collect::<Vec<_>>().join(", "))));
        let origin = crate::figure::origin(ui, rect);
        let c = colors(theme, ink.skin);
        let pixel = ink.pixel;
        let p = ui.painter();
        // Las que vuelven atrás, al final: si se cruzan con otra, su color queda encima.
        let mut order: Vec<usize> = (0..self.graph.edges.len()).collect();
        order.sort_by_key(|&e| self.layout.back[e]);
        for &e in &order {
            let edge = &self.graph.edges[e];
            let color = if self.layout.back[e] { c.back } else { c.edge };
            let pts: Vec<Pos2> = self.layout.paths[e].iter().map(|&q| q + origin).collect();
            paint_path(p, ink, &pts, edge, color);
        }
        for (e, r) in self.layout.labels.iter().enumerate().filter_map(|(e, r)| Some((e, (*r)?))) {
            let r = r.translate(origin);
            p.rect_filled(r, 0.0, ink.bg);
            let color = if self.layout.back[e] { c.back_text } else { c.weak };
            let g = label(ui, &self.graph.edges[e].label, self.wrap, self.size * SMALLER, color);
            p.galley(pos2(r.center().x, r.center().y - g.size().y / 2.0), g, color);
        }
        for (n, r) in self.graph.nodes.iter().zip(&self.layout.nodes) {
            let r = r.translate(origin);
            let border = match n.shape {
                Shape::Rhomb => c.decision,
                Shape::Note => ink.warn,
                Shape::Start | Shape::End => c.text,
                _ => c.border,
            };
            if pixel { paint_pixel_node(p, r, n.shape, c.fill, border) } else { paint_node(p, r, n.shape, c.fill, border) }
            let g = label(ui, &n.label, self.wrap, self.size, c.text);
            if n.parts.is_empty() {
                p.galley(pos2(r.center().x, r.center().y - g.size().y / 2.0), g, c.text);
                continue;
            }
            // El nombre arriba, sobre una franja del color del borde, y cada parte tras una raya.
            let mut y = r.top() + 7.0;
            let edge = if pixel { crate::skins::PIXEL_BORDER } else { 1.5 };
            let head = Rect::from_min_max(r.min + Vec2::splat(edge), pos2(r.right() - edge, y + g.size().y + 7.0));
            p.rect_filled(head, 0.0, border.gamma_multiply(0.22));
            let h = g.size().y;
            p.galley(pos2(r.center().x, y), g, c.text);
            y += h + 7.0;
            for t in &n.parts {
                p.rect_filled(Rect::from_x_y_ranges(r.left() + edge..=r.right() - edge, y..=y + if pixel { 2.0 } else { 1.0 }), 0.0, border);
                let g = part(ui, t, self.wrap, self.size * SMALLER, c.text);
                let h = g.size().y;
                p.galley(pos2(r.left() + 10.0, y + PART_PAD), g, c.text);
                y += h + PART_PAD * 2.0;
            }
        }
        let over = crate::figure::under(&r, origin, &self.hits);
        if let Some(k) = over {
            crate::figure::halo(p, ink, self.hits[k].rect.translate(origin).expand(2.0));
        }
        crate::figure::point(r, over.map(|k| &self.hits[k]), chat)
    }
}

struct Colors {
    fill: Color32,
    border: Color32,
    /// Borde de un rombo.
    decision: Color32,
    text: Color32,
    weak: Color32,
    edge: Color32,
    /// Flecha que vuelve atrás y su rótulo.
    back: Color32,
    back_text: Color32,
}

/// Los colores de la skin: los del tema o, en «Retro CRT» y «Píxel», los de sus bocetos.
fn colors(theme: &Theme, skin: Option<Skin>) -> Colors {
    use crate::conversation_view::pix;
    let (bg, fg) = (theme.background, theme.foreground);
    let toward = if crate::themes::is_light(theme) { [0, 0, 0] } else { [255, 255, 255] };
    let on = |c| rgb(crate::themes::readable(c, &[bg], toward, 4.5));
    let base = Colors {
        fill: rgb(mix(bg, fg, 0.1)),
        border: on(theme.ansi[4]),
        decision: on(theme.ansi[3]),
        text: rgb(fg),
        weak: rgb(mix(bg, fg, 0.8)),
        edge: rgb(mix(bg, fg, 0.55)),
        back: on(theme.ansi[1]),
        back_text: on(theme.ansi[1]),
    };
    match skin {
        Some(Skin::Retro) => {
            let amber = rgb(crate::skins::chrome(Skin::Retro, theme, &crate::themes::palette(theme)).accent);
            Colors { border: rgb(fg), decision: rgb(fg), back: amber, back_text: amber, ..base }
        }
        Some(skin @ (Skin::Pixel | Skin::PixelNew | Skin::Cosmic)) => {
            let c = crate::skins::chrome(skin, theme, &crate::themes::palette(theme));
            Colors { fill: rgb(bg), border: pix::USER_BORDER, decision: rgb(c.wait), edge: rgb(c.weak), back: pix::RED, back_text: Color32::from_rgb(0xff, 0x8f, 0x9c), ..base }
        }
        _ => base,
    }
}

/// Un trazo con tramos rectos (rectángulos: nítidos en cualquier escala) y sus puntas. Punteado o grueso según la flecha.
fn paint_path(p: &egui::Painter, ink: &Ink, pts: &[Pos2], edge: &Edge, color: Color32) {
    let w = match (edge.line, ink.pixel) {
        (Line::Thick, true) => 5.0,
        (Line::Thick, false) => 4.0,
        (_, true) => 3.0,
        _ => 2.0,
    };
    let (Some(&[from, tip]), Some(&[start, next])) = (pts.last_chunk::<2>(), pts.first_chunk::<2>()) else { return };
    let (dir, out) = ((tip - from).normalized(), (start - next).normalized());
    let (head, tail) = (head_len(ink, edge.head), head_len(ink, edge.tail));
    for (k, s) in pts.windows(2).enumerate() {
        // El primer y el último tramo acaban en la base de su punta.
        let begin = if k == 0 { s[0] - out * tail.min((start - next).length()) } else { s[0] };
        let end = if k + 2 == pts.len() { s[1] - dir * head.min((tip - from).length()) } else { s[1] };
        let along = (s[1] - s[0]).normalized();
        let len = (end - begin).dot(along).max(0.0);
        let bar = |a: f32, b: f32, cap: f32| {
            let r = Rect::from_two_pos(begin + along * (a - cap), begin + along * (b + cap)).expand2(vec2(along.y.abs(), along.x.abs()) * w / 2.0);
            let r = Rect::from_min_max((r.min + Vec2::splat(0.01)).floor(), (r.max + Vec2::splat(0.01)).floor());
            p.rect_filled(r, 0.0, color);
        };
        if edge.line == Line::Dotted {
            let mut a = 0.0;
            while a < len {
                bar(a, (a + 5.0).min(len), 0.0);
                a += 9.0;
            }
        } else {
            // En las esquinas, cada tramo se alarga medio grosor para cerrarlas.
            let cap = if k + 2 == pts.len() { 0.0 } else { w / 2.0 };
            bar(0.0, len, cap);
        }
    }
    crate::figure::head(p, ink, tip, dir, edge.head, color);
    crate::figure::head(p, ink, start, out, edge.tail, color);
}

fn paint_node(p: &egui::Painter, r: Rect, shape: Shape, fill: Color32, border: Color32) {
    let stroke = Stroke::new(1.5, border);
    let radius = match shape {
        Shape::Rhomb => {
            p.add(Paint::convex_polygon(vec![r.center_top(), r.right_center(), r.center_bottom(), r.left_center()], fill, stroke));
            return;
        }
        Shape::Circle => {
            p.add(Paint::Ellipse(egui::epaint::EllipseShape { center: r.center(), radius: r.size() / 2.0, fill, stroke, angle: 0.0 }));
            return;
        }
        Shape::Start => {
            p.circle_filled(r.center(), r.width() / 2.0, border);
            return;
        }
        Shape::End => {
            p.circle(r.center(), r.width() / 2.0 - 1.0, Color32::TRANSPARENT, stroke);
            p.circle_filled(r.center(), r.width() * 0.28, border);
            return;
        }
        Shape::Note => {
            let fold = 9.0;
            p.add(Paint::convex_polygon(vec![r.min, r.right_top() - vec2(fold, 0.0), r.right_top() + vec2(0.0, fold), r.max, r.left_bottom()], fill, stroke));
            p.line(vec![r.right_top() - vec2(fold, 0.0), r.right_top() + vec2(-fold, fold), r.right_top() + vec2(0.0, fold)], stroke);
            return;
        }
        Shape::Rect => 0.0,
        Shape::Round => 6.0,
        Shape::Pill => r.height() / 2.0,
    };
    p.rect(r, radius, fill, stroke, egui::StrokeKind::Inside);
}

/// Nodo de «Píxel»: la caja escalonada de la skin o, si no es un rectángulo, la forma en franjas de 3 píxeles.
fn paint_pixel_node(p: &egui::Painter, r: Rect, shape: Shape, fill: Color32, border: Color32) {
    const PX: f32 = 3.0;
    match shape {
        Shape::Rect | Shape::Round => return crate::skins::paint_pixel_box(p, r, fill, border, false),
        Shape::Start => return paint_pixel_node(p, r, Shape::Circle, border, border),
        Shape::End => {
            paint_pixel_node(p, r, Shape::Circle, fill, border);
            return paint_pixel_node(p, r.shrink(5.0), Shape::Circle, border, border);
        }
        Shape::Note => {
            crate::skins::paint_pixel_box(p, r, fill, border, false);
            // La esquina doblada, en escalones.
            for k in 0..4 {
                let k = k as f32 * PX;
                p.rect_filled(Rect::from_min_size(r.right_top() + vec2(-4.0 * PX + k, 0.0), vec2(4.0 * PX - k, PX)).translate(vec2(0.0, k)), 0.0, border);
            }
            return;
        }
        _ => {}
    }
    let half = r.size() / 2.0;
    // Media anchura de la forma a `y` del centro, en pasos enteros.
    let at = |y: f32| {
        let t = (y.abs() / half.y).min(1.0);
        let w = match shape {
            Shape::Rhomb => half.x * (1.0 - t),
            Shape::Circle => half.x * (1.0 - t * t).sqrt(),
            _ => half.x - half.y + half.y * (1.0 - t * t).sqrt(),
        };
        (w / PX).ceil() * PX
    };
    let bands = (r.height() / PX).ceil() as i32;
    let width = |k: i32| if k < 0 || k >= bands { 0.0 } else { at((k as f32 + 0.5) * PX - half.y).min(half.x) };
    let c = r.center().x;
    for k in 0..bands {
        let y = r.top() + k as f32 * PX;
        let bar = |w: f32, color| {
            if w > 0.0 {
                p.rect_filled(Rect::from_min_max(pos2(c - w, y), pos2(c + w, (y + PX).min(r.bottom()))), 0.0, color);
            }
        };
        bar(width(k), border);
        // El relleno deja un paso de borde en las tres franjas: así el borde de una toca el de la siguiente.
        bar(width(k).min(width(k - 1)).min(width(k + 1)) - PX, fill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mide como una letra monoespaciada de 7×16 que parte por palabras.
    fn measure(t: &str, wrap: f32, _: bool) -> Vec2 {
        let max = (wrap / 7.0) as usize;
        let (mut lines, mut widest) = (0, 0);
        for l in t.lines() {
            let mut cur = 0;
            lines += 1;
            for w in l.split(' ').map(|w| w.chars().count()) {
                if cur > 0 && cur + 1 + w > max {
                    lines += 1;
                    cur = w;
                } else {
                    cur += w + usize::from(cur > 0);
                }
                widest = widest.max(cur);
            }
        }
        vec2(widest as f32 * 7.0, lines as f32 * 16.0)
    }

    /// Comprueba un diagrama colocado: los nodos no se pisan, las flechas van en ángulo recto, no cruzan ningún nodo ni un
    /// rótulo ajeno, no se montan una sobre otra y salen y llegan a los suyos.
    fn check(g: &Graph, l: &Layout) {
        let all = Rect::from_min_size(Pos2::ZERO, l.size);
        for (i, a) in l.nodes.iter().enumerate() {
            assert!(all.contains_rect(*a), "el nodo {i} se sale: {a:?} de {:?}", l.size);
            for b in &l.nodes[i + 1..] {
                assert!(!a.expand(4.0).intersects(*b), "dos nodos se pisan: {a:?} {b:?}");
            }
        }
        for (e, pts) in l.paths.iter().enumerate() {
            let edge = &g.edges[e];
            assert!(l.nodes[edge.from].expand(1.0).contains(pts[0]), "la flecha {e} sale de su nodo");
            assert!(l.nodes[edge.to].expand(1.0).contains(pts[pts.len() - 1]), "la flecha {e} llega a su nodo");
            for s in pts.windows(2) {
                assert!(s[0].x == s[1].x || s[0].y == s[1].y, "ángulo recto: {s:?}");
                let r = Rect::from_two_pos(s[0], s[1]);
                assert!(all.expand(1.0).contains_rect(r), "la flecha {e} se sale: {r:?} de {:?}", l.size);
                for (n, node) in l.nodes.iter().enumerate() {
                    let inside = node.shrink(1.0);
                    let hits = r.min.x < inside.max.x && r.max.x > inside.min.x && r.min.y < inside.max.y && r.max.y > inside.min.y;
                    assert!(!hits || n == edge.from || n == edge.to, "la flecha {e} cruza el nodo {n}");
                }
                for (o, label) in l.labels.iter().enumerate().filter_map(|(o, r)| Some((o, (*r)?))) {
                    let hits = r.min.x < label.max.x && r.max.x > label.min.x && r.min.y < label.max.y && r.max.y > label.min.y;
                    assert!(!hits || o == e, "la flecha {e} cruza el rótulo de la {o}");
                }
            }
        }
    }

    /// Trozos de dos flechas distintas que van uno encima de otro.
    fn overlaps(l: &Layout) -> usize {
        let segs: Vec<(usize, Rect)> = l.paths.iter().enumerate().flat_map(|(e, p)| p.windows(2).map(move |s| (e, Rect::from_two_pos(s[0], s[1])))).collect();
        let along = |a: Rect, b: Rect| {
            let tall = |r: Rect| r.width() == 0.0 && r.height() > 0.0;
            let x = tall(a) && tall(b) && (a.min.x - b.min.x).abs() < 3.0 && a.min.y < b.max.y - 1.0 && b.min.y < a.max.y - 1.0;
            let flat = |r: Rect| r.height() == 0.0 && r.width() > 0.0;
            x || flat(a) && flat(b) && (a.min.y - b.min.y).abs() < 3.0 && a.min.x < b.max.x - 1.0 && b.min.x < a.max.x - 1.0
        };
        segs.iter().enumerate().map(|(i, a)| segs[i + 1..].iter().filter(|b| a.0 != b.0 && along(a.1, b.1)).count()).sum()
    }

    fn placed(text: &str, avail: f32) -> (Graph, Layout) {
        let g = parse(text).unwrap_or_else(|| panic!("no se entiende: {text}"));
        let l = fit(&g, avail, 12.0, &mut measure).0;
        check(&g, &l);
        (g, l)
    }

    const LOOP: &str = "flowchart LR\n  A[check_live cada 2 s] --> B{caché < 10 min}\n  B -->|sí| C[notify_titled]\n  C --> A\n";

    #[test]
    fn lee_nodos_flechas_y_rotulos() {
        let g = parse(LOOP).unwrap();
        assert_eq!(g.dir, Dir::Right);
        assert_eq!(g.nodes.iter().map(|n| (n.label.as_str(), n.shape)).collect::<Vec<_>>(), [("check_live cada 2 s", Shape::Rect), ("caché < 10 min", Shape::Rhomb), ("notify_titled", Shape::Rect)]);
        assert_eq!(g.edges[1], Edge { from: 1, to: 2, label: "sí".into(), line: Line::Solid, head: Head::Arrow, tail: Head::None });
        let g = parse("graph TD; %% nota\n%%{init: {}}%%\nA(uno)-->B((dos))-.->C([tres])==>D --- E\nE -- con texto --> F\nF -. a veces .-> G\nG == fuerte ==> A & B\n").unwrap();
        assert_eq!(g.nodes.iter().map(|n| n.shape).collect::<Vec<_>>()[..4], [Shape::Round, Shape::Circle, Shape::Pill, Shape::Rect]);
        let edges: Vec<_> = g.edges.iter().map(|e| (e.from, e.to, e.label.as_str(), e.line, e.head == Head::Arrow)).collect();
        use Line::*;
        assert_eq!(edges, [(0, 1, "", Solid, true), (1, 2, "", Dotted, true), (2, 3, "", Thick, true), (3, 4, "", Solid, false), (4, 5, "con texto", Solid, true), (5, 6, "a veces", Dotted, true), (6, 0, "fuerte", Thick, true), (6, 1, "fuerte", Thick, true)]);
    }

    #[test]
    fn lee_grupos_comillas_y_nombres_con_guion() {
        let g = parse("flowchart TB\nsubgraph api [La API]\n  direction LR\n  mi-nodo[\"lee [x] y\n sigue\"]\nend\n").is_none();
        assert!(g, "una cadena no salta de línea");
        let g = parse("flowchart TB\nsubgraph api [La API]\n  direction LR\n  mi-nodo[\"lee [x] y (z); fin<br/>dos\"] --> b.c\nend\nstyle b.c fill:#f00\nb.c-->mi-nodo:::rojo\n").unwrap();
        assert_eq!(g.nodes[0].label, "lee [x] y (z); fin\ndos");
        assert_eq!((g.nodes[1].label.as_str(), g.edges.len()), ("b.c", 2));
    }

    #[test]
    fn lo_que_no_entiende_sale_como_codigo() {
        for bad in [
            "sequenceDiagram\nA->>B: hola",
            "flowchart LR\nA --> B\nesto no es nada",
            "flowchart LR\nA --x B",
            "flowchart LR\nA <--> B",
            "flowchart LR\nA[/x/] --> B",
            "flowchart LR\nA[[x]] --> B",
            "flowchart LR\nA --> ",
            "flowchart LR\nA --> A",
            "flowchart XX\nA --> B",
            "flowchart LR\nsubgraph s\nA --> B\nend\nC --> s",
            "flowchart LR\nsubgraph s\nA --> B",
            "flowchart LR",
            "",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        let big: String = (0..MAX_NODES + 1).map(|n| format!("n{n} --> n{}\n", n + 1)).collect();
        assert_eq!(parse(&format!("graph TD\n{big}")), None, "pasa del límite");
    }

    #[test]
    fn la_vuelta_atras_se_marca_y_no_cruza_nodos() {
        for avail in [2000.0, 420.0, 200.0] {
            let (_, l) = placed(LOOP, avail);
            assert_eq!((&l.back[..], overlaps(&l)), (&[false, false, true][..], 0));
            assert!(l.nodes[0].center() != l.nodes[1].center());
        }
        let (_, l) = placed(LOOP, 2000.0);
        assert!(l.nodes[0].right() < l.nodes[1].left() && l.nodes[1].right() < l.nodes[2].left(), "de izquierda a derecha");
        let (_, l) = placed(LOOP, 300.0);
        assert!(l.size.x <= 300.0 && l.nodes[0].bottom() < l.nodes[1].top(), "si no cabe, de arriba abajo: {:?}", l.size);
    }

    #[test]
    fn coloca_moviendo_lo_minimo() {
        assert_eq!(place(&[0.0, 100.0], &[10.0, 10.0], &[1.0, 1.0]), [0.0, 100.0], "ya caben");
        assert_eq!(place(&[50.0, 50.0], &[10.0, 10.0], &[1.0, 1.0]), [31.0, 69.0], "se reparten");
        let c = place(&[50.0, 50.0], &[10.0, 1.0], &[1.0, 0.01]);
        assert!((c[0] - 50.0).abs() < 1.0 && c[1] - c[0] >= 28.9, "el nodo se queda y el hueco se aparta: {c:?}");
    }

    #[test]
    fn las_cuatro_direcciones() {
        for (dir, a, b) in [("TD", 0.0, 1.0), ("BT", 0.0, -1.0), ("LR", 1.0, 0.0), ("RL", -1.0, 0.0)] {
            let (_, l) = placed(&format!("graph {dir}\nA --> B\nA --> C\nB --> D\nC --> D\nA --> D\n"), 2000.0);
            let d = l.nodes[3].center() - l.nodes[0].center();
            assert!(d.x * a >= 0.0 && d.y * b >= 0.0 && (d.x * a + d.y * b) > 0.0, "{dir}: {d:?}");
        }
    }

    /// Grafos al azar (con una semilla fija) de hasta 14 nodos: ninguna flecha cruza un nodo ni un rótulo ajeno, ni va encima de
    /// otra.
    #[test]
    fn ninguna_flecha_cruza_un_nodo() {
        let mut seed = 7u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..150 {
            let n = 3 + rnd(12);
            let mut t = format!("graph {}\n", ["TD", "LR", "BT", "RL"][rnd(4) as usize]);
            for k in 1..n + rnd(8) {
                let (a, b) = (rnd(n), if k < n { k } else { rnd(n) });
                if a != b {
                    let (o, c) = [("[", "]"), ("{", "}"), ("((", "))"), ("(", ")")][(b % 4) as usize];
                    t += &format!("n{a} -->{} n{b}{o}nodo {b} con texto{c}\n", if rnd(3) == 0 { "|a veces|" } else { "" });
                }
            }
            if t.lines().count() > 1 {
                assert_eq!(overlaps(&placed(&t, 300.0 + rnd(900) as f32).1), 0, "{t}");
            }
        }
    }

    #[test]
    fn el_mayor_se_coloca_rapido() {
        let mut t = String::from("graph TD\n");
        for k in 0..MAX_EDGES {
            t += &format!("n{} -->|paso {k}| n{}\n", k * 7 % MAX_NODES, (k * 11 + 3) % MAX_NODES);
        }
        let g = parse(&t).expect("cabe en los límites");
        let start = std::time::Instant::now();
        fit(&g, 500.0, 12.0, &mut measure);
        // Holgado: también corre sin optimizar y con la máquina cargada.
        assert!(start.elapsed() < std::time::Duration::from_secs(2), "{:?}", start.elapsed());
    }

    /// Al arrastrar el divisor de los paneles, el ancho cambia en cada frame: solo se vuelve a colocar al cambiar de tramo.
    #[test]
    fn no_se_recoloca_por_unos_puntos_de_ancho() {
        let ctx = egui::Context::default();
        let at = |width: f32| {
            let mut found = None;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                ui.set_max_width(width);
                found = crate::figure::cached(ui, egui::Id::unique("d"), "mermaid", "graph LR\nA --> B", &[], 13.0);
            });
            out.textures_delta.clear();
            found.unwrap()
        };
        let first = at(650.0);
        assert!(Arc::ptr_eq(&first, &at(660.0)) && !Arc::ptr_eq(&first, &at(700.0)));
    }
}
