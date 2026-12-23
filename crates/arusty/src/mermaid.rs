//! Los diagramas `mermaid` que no son un `flowchart`: estados, clases y tablas se leen a un `diagram::Graph`; secuencia, calendario
//! y mapa mental se colocan aquí (`figure::Scene`); una tarta es un anillo de `chart`. Lo que no se entiende da `None` y sale el
//! código: nunca un diagrama a medias.

use std::collections::HashMap;

use chrono::{Datelike, NaiveDateTime};
use egui::{Align, Pos2, Rect, pos2, vec2};

use crate::chart;
use crate::diagram::{self, Diagram, Dir, Edge, Graph, Line, MAX_EDGES, MAX_NODES, Node, Shape, clean, ident, statements};
use crate::figure::{Drawn, Head, Hit, Pen, Prim, SERIES, SMALLER, Scene, Sign, Tone, label};

/// Líneas de una secuencia, tareas de un calendario y ramas de un mapa mental: con más, sale el código.
const MAX_LINES: usize = 150;
const MAX_ACTORS: usize = 12;

/// El diagrama de `text` colocado para `avail` puntos, o `None` si no se entiende entero.
pub fn draw(ui: &egui::Ui, text: &str, avail: f32, size: f32) -> Option<Drawn> {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("%%"))?;
    let word = first.split([' ', ';']).next()?;
    let graph = |g: Graph| Drawn::Flow(Box::new(Diagram::new(ui, g, avail, size)));
    Some(match word {
        "stateDiagram" | "stateDiagram-v2" => graph(states(text)?),
        "classDiagram" | "classDiagram-v2" => graph(classes(text)?),
        "erDiagram" => graph(entities(text)?),
        "sequenceDiagram" => Drawn::Scene(sequence(text)?.place(ui, avail, size)),
        "gantt" => Drawn::Scene(gantt(text)?.place(ui, avail, size)),
        "mindmap" => Drawn::Scene(mindmap(text)?.place(ui, avail, size)),
        "pie" => Drawn::Scene(pie(text)?.place(ui, avail, size)),
        _ => graph(diagram::parse(text)?),
    })
}

/// Un grafo que se va leyendo: sus nodos por identificador.
struct Build {
    g: Graph,
    ids: HashMap<String, usize>,
}

impl Build {
    fn new() -> Build {
        Build { g: Graph { dir: Dir::Down, nodes: vec![], edges: vec![] }, ids: HashMap::new() }
    }

    fn node(&mut self, id: &str, make: impl FnOnce() -> Node) -> usize {
        let g = &mut self.g;
        *self.ids.entry(id.to_string()).or_insert_with(|| {
            g.nodes.push(make());
            g.nodes.len() - 1
        })
    }

    /// Una flecha. La de un nodo a sí mismo no tiene sitio entre dos capas: se escribe dentro del nodo.
    fn edge(&mut self, e: Edge) {
        if e.from == e.to {
            let t = if e.label.is_empty() { "vuelve a sí mismo".to_string() } else { format!("vuelve a sí mismo: {}", e.label) };
            self.g.nodes[e.from].parts.push(t);
        } else {
            self.g.edges.push(e);
        }
    }

    fn dir(&mut self, t: &str) -> Option<()> {
        self.g.dir = match t.trim() {
            "TB" | "TD" => Dir::Down,
            "BT" => Dir::Up,
            "LR" => Dir::Right,
            "RL" => Dir::Left,
            _ => return None,
        };
        Some(())
    }

    fn done(self) -> Option<Graph> {
        (!self.g.nodes.is_empty() && self.g.nodes.len() <= MAX_NODES && self.g.edges.len() <= MAX_EDGES).then_some(self.g)
    }
}

/// `s` es un identificador entero (con una clase de estilo detrás, que no cambia lo que dice).
fn only_ident(s: &str) -> Option<&str> {
    let s = s.trim();
    let s = s.split_once(":::").map_or(s, |x| x.0);
    let (id, rest) = ident(s)?;
    rest.trim().is_empty().then_some(id)
}

/// Un diagrama de estados. Un estado con otros dentro se aplana, como los grupos de un `flowchart`, salvo que una flecha vaya a él.
fn states(text: &str) -> Option<Graph> {
    let lines = statements(text);
    let mut b = Build::new();
    let mut scopes: Vec<String> = vec![];
    let mut groups: Vec<String> = vec![];
    let mut note: Option<(usize, Vec<String>)> = None;
    let state = |b: &mut Build, id: &str| b.node(id, || Node::new(id, Shape::Round));
    for line in &lines[1..] {
        if let Some((n, body)) = &mut note {
            if line == "end note" {
                let (n, t) = (*n, clean(&body.join("\n")));
                note = None;
                add_note(&mut b, n, t);
            } else {
                body.push(line.clone());
            }
            continue;
        }
        let word = line.split_whitespace().next()?;
        match word {
            "direction" => {
                if scopes.is_empty() {
                    b.dir(&line[word.len()..])?;
                }
                continue;
            }
            "classDef" | "class" | "style" | "hide" | "scale" => continue,
            "}" if line == "}" => {
                scopes.pop()?;
                continue;
            }
            "note" => {
                let rest = line["note".len()..].trim();
                let rest = rest.strip_prefix("right of").or_else(|| rest.strip_prefix("left of"))?;
                match rest.split_once(':') {
                    Some((id, t)) => {
                        let n = state(&mut b, only_ident(id)?);
                        add_note(&mut b, n, clean(t));
                    }
                    None => note = Some((state(&mut b, only_ident(rest)?), vec![])),
                }
                continue;
            }
            "state" => {
                let rest = line["state".len()..].trim();
                if let Some(q) = rest.strip_prefix('"') {
                    let (name, rest) = q.split_once('"')?;
                    let rest = rest.trim().strip_prefix("as")?;
                    let (id, opens) = rest.trim().strip_suffix('{').map_or((rest, false), |r| (r, true));
                    let id = only_ident(id)?;
                    if opens {
                        // Un grupo con nombre: aplanarlo perdería el nombre.
                        return None;
                    }
                    let n = state(&mut b, id);
                    b.g.nodes[n].label = clean(name);
                } else if let Some(id) = rest.strip_suffix('{') {
                    let id = only_ident(id)?;
                    groups.push(id.to_string());
                    scopes.push(id.to_string());
                } else if let Some((id, kind)) = rest.split_once("<<") {
                    if kind.trim_end_matches(">>").trim() != "choice" {
                        return None;
                    }
                    let id = only_ident(id)?;
                    let n = b.node(id, || Node::new(id, Shape::Rhomb));
                    b.g.nodes[n].shape = Shape::Rhomb;
                } else {
                    state(&mut b, only_ident(rest)?);
                }
                continue;
            }
            // Regiones que corren a la vez.
            "--" => return None,
            _ => {}
        }
        if let Some((from, rest)) = line.split_once("-->") {
            let (to, name) = rest.split_once(':').map_or((rest, ""), |(a, t)| if a.ends_with("::") { (rest, "") } else { (a, t) });
            let scope = scopes.join("/");
            let mut end = |id: &str, start: bool| {
                if id.trim() == "[*]" {
                    let shape = if start { Shape::Start } else { Shape::End };
                    return Some(b.node(&format!("{scope}[*]{start}"), || Node::new("", shape)));
                }
                Some(state(&mut b, only_ident(id)?))
            };
            let (from, to) = (end(from, true)?, end(to, false)?);
            b.edge(Edge { from, to, label: clean(name), line: Line::Solid, head: Head::Arrow, tail: Head::None });
        } else if let Some((id, name)) = line.split_once(':') {
            let n = state(&mut b, only_ident(id)?);
            b.g.nodes[n].label = clean(name);
        } else {
            state(&mut b, only_ident(line)?);
        }
    }
    if note.is_some() || !scopes.is_empty() || groups.iter().any(|g| b.ids.contains_key(g)) {
        return None;
    }
    b.done()
}

/// Una nota, unida a su nodo con puntos.
fn add_note(b: &mut Build, to: usize, text: String) {
    let n = b.node(&format!("nota {}", b.g.nodes.len()), || Node::new(text, Shape::Note));
    b.g.edges.push(Edge { from: to, to: n, label: String::new(), line: Line::Dotted, head: Head::None, tail: Head::None });
}

/// `List~int~` se lee `List<int>`.
fn generic(t: &str) -> String {
    let mut open = false;
    t.chars().map(|c| if c == '~' { open = !open; if open { '<' } else { '>' } } else { c }).collect()
}

/// Un nombre de clase o de tabla al principio de `s` (con comillas invertidas, cualquiera) y lo que sigue.
fn name(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if let Some(q) = s.strip_prefix(['`', '"']) {
        let (n, rest) = q.split_once(['`', '"'])?;
        return Some((n.to_string(), rest));
    }
    let (id, rest) = ident(s)?;
    if let Some(r) = rest.strip_prefix('~') {
        let (t, rest) = r.split_once('~')?;
        return Some((format!("{id}<{t}>"), rest));
    }
    Some((id.to_string(), rest))
}

/// Dónde está el trazo (`--` o `..`) de una relación, fuera de las comillas.
fn stroke(line: &str) -> Option<(usize, Line)> {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        if c == '"' {
            quoted = !quoted;
        }
        if !quoted && line[i..].starts_with("--") {
            return Some((i, Line::Solid));
        }
        if !quoted && line[i..].starts_with("..") {
            return Some((i, Line::Dotted));
        }
    }
    None
}

/// Dos cifras de una relación, bajo su nombre: `coloca (1 → 0 o más)`.
fn relation(name: &str, a: &str, b: &str) -> String {
    let counts = match (a.is_empty(), b.is_empty()) {
        (true, true) => return name.to_string(),
        (false, false) => format!("({a} → {b})"),
        _ => format!("({a}{b})"),
    };
    if name.is_empty() { counts } else { format!("{name}\n{counts}") }
}

/// Un diagrama de clases: cada una con sus campos y sus métodos.
fn classes(text: &str) -> Option<Graph> {
    let lines = statements(text);
    let mut b = Build::new();
    // Campos y métodos de cada clase, en el orden de sus nodos.
    let mut members: Vec<[Vec<String>; 2]> = vec![];
    let mut open: Option<usize> = None;
    let mut spaces = 0;
    fn class(b: &mut Build, members: &mut Vec<[Vec<String>; 2]>, id: &str) -> usize {
        let n = b.node(id, || Node::new(id, Shape::Rect));
        members.resize_with(b.g.nodes.len(), Default::default);
        n
    }
    fn member(b: &mut Build, members: &mut [[Vec<String>; 2]], n: usize, t: &str) {
        if let Some(kind) = t.strip_prefix("<<").and_then(|t| t.strip_suffix(">>")) {
            let name = b.g.nodes[n].label.clone();
            b.g.nodes[n].label = format!("«{}»\n{name}", kind.trim());
        } else {
            members[n][usize::from(t.contains('('))].push(label(&generic(t.trim_end_matches(['$', '*']))));
        }
    }
    for line in &lines[1..] {
        if let Some(n) = open {
            if line == "}" {
                open = None;
            } else {
                member(&mut b, &mut members, n, line);
            }
            continue;
        }
        let word = line.split_whitespace().next()?;
        match word {
            "direction" => {
                b.dir(&line[word.len()..])?;
                continue;
            }
            "classDef" | "style" | "cssClass" => continue,
            "namespace" if line.ends_with('{') => {
                spaces += 1;
                continue;
            }
            "}" if spaces > 0 => {
                spaces -= 1;
                continue;
            }
            "class" => {
                let (id, mut rest) = name(&line["class".len()..])?;
                let n = class(&mut b, &mut members, &id);
                if let Some(r) = rest.trim_start().strip_prefix('[') {
                    let (t, r) = r.split_once(']')?;
                    b.g.nodes[n].label = clean(t);
                    rest = r;
                }
                let rest = rest.trim();
                let rest = if rest.starts_with(":::") { rest.split_once([' ', '{']).map_or("", |_| if rest.ends_with('{') { "{" } else { "" }) } else { rest };
                match rest {
                    "" => {}
                    "{" => open = Some(n),
                    "{}" => {}
                    r => {
                        // Todo en una línea: `class A { +uno }`.
                        let inside = r.strip_prefix('{')?.strip_suffix('}')?;
                        member(&mut b, &mut members, n, inside.trim());
                    }
                }
                continue;
            }
            "note" => {
                let rest = line["note".len()..].trim().strip_prefix("for")?;
                let (id, t) = name(rest)?;
                let n = class(&mut b, &mut members, &id);
                add_note(&mut b, n, clean(t));
                members.resize_with(b.g.nodes.len(), Default::default);
                continue;
            }
            _ => {}
        }
        if let Some(rest) = line.strip_prefix("<<") {
            let (kind, id) = rest.split_once(">>")?;
            let n = class(&mut b, &mut members, &name(id)?.0);
            member(&mut b, &mut members, n, &format!("<<{kind}>>"));
            continue;
        }
        // `A : +metodo()` se mira antes que la relación: un `..` puede ir dentro de un tipo.
        let head = line.split(':').next().unwrap_or_default();
        let Some((at, kind)) = stroke(head) else {
            let (id, rest) = name(line)?;
            let n = class(&mut b, &mut members, &id);
            match rest.trim() {
                "" => {}
                r => member(&mut b, &mut members, n, r.strip_prefix(':')?.trim()),
            }
            continue;
        };
        let (a, rest) = line.split_at(at);
        let rest = rest.trim_start_matches(['-', '.']);
        let mut a = a.trim_end();
        let mut tail = Head::None;
        for (t, h) in [("<|", Head::Triangle), ("*", Head::Diamond), ("<", Head::Arrow)] {
            if let Some(r) = a.strip_suffix(t) {
                (a, tail) = (r, h);
                break;
            }
        }
        if tail == Head::None && let Some(r) = a.strip_suffix('o').filter(|r| r.ends_with([' ', '"'])) {
            (a, tail) = (r, Head::Hollow);
        }
        let (head, rest) = [("|>", Head::Triangle), ("*", Head::Diamond), (">", Head::Arrow), ("o ", Head::Hollow)].into_iter().find_map(|(t, h)| Some((h, rest.strip_prefix(t)?))).unwrap_or((Head::None, rest));
        // `A "1" --> "0..*" B : usa`.
        let (from, ca) = name(a)?;
        let ca = ca.trim().trim_matches('"');
        let rest = rest.trim_start();
        let (cb, rest) = match rest.strip_prefix('"') {
            Some(q) => q.split_once('"')?,
            None => ("", rest),
        };
        let (to, rest) = name(rest)?;
        let rest = rest.trim();
        let title = if rest.is_empty() { "" } else { rest.strip_prefix(':')? };
        let (from, to) = (class(&mut b, &mut members, &from), class(&mut b, &mut members, &to));
        b.edge(Edge { from, to, label: relation(&clean(title), ca, cb), line: kind, head, tail });
    }
    if open.is_some() || spaces != 0 {
        return None;
    }
    for (n, m) in b.g.nodes.iter_mut().zip(members) {
        let own = std::mem::take(&mut n.parts);
        n.parts = m.into_iter().filter(|p| !p.is_empty()).map(|p| p.join("\n")).chain(own).collect();
    }
    b.done()
}

/// Un diagrama de tablas (entidad y relación): cada una con sus columnas y, en cada flecha, cuántas hay a cada lado.
fn entities(text: &str) -> Option<Graph> {
    let lines = statements(text);
    let mut b = Build::new();
    let mut open: Option<(usize, Vec<String>)> = None;
    let entity = |b: &mut Build, id: &str| b.node(id, || Node::new(id, Shape::Rect));
    for line in &lines[1..] {
        if let Some((n, rows)) = &mut open {
            if line == "}" {
                if !rows.is_empty() {
                    b.g.nodes[*n].parts.push(rows.join("\n"));
                }
                open = None;
                continue;
            }
            // `string nombre PK, FK "lo que es"`: el nombre delante, que es lo que se busca.
            let (body, note) = line.split_once('"').map_or((line.as_str(), ""), |(a, c)| (a, c.trim_end_matches('"')));
            let mut words = body.split_whitespace();
            let (kind, id) = (words.next()?, words.next()?);
            let keys = words.collect::<Vec<_>>().join(" ");
            let mut t = format!("{id}: {}", generic(kind));
            for (k, what) in [("PK", "clave"), ("FK", "apunta a otra"), ("UK", "única")] {
                if keys.split([',', ' ']).any(|w| w == k) {
                    t += &format!(" · {what}");
                }
            }
            if !note.is_empty() {
                t += &format!(" · {note}");
            }
            rows.push(label(&t));
            continue;
        }
        let word = line.split_whitespace().next()?;
        if word == "direction" {
            b.dir(&line[word.len()..])?;
            continue;
        }
        if matches!(word, "classDef" | "class" | "style") {
            continue;
        }
        let head = line.split(':').next().unwrap_or_default();
        let Some((at, kind)) = stroke(head).filter(|s| s.0 > 0) else {
            let (id, rest) = name(line)?;
            let n = entity(&mut b, &id);
            let mut rest = rest.trim();
            if let Some(r) = rest.strip_prefix('[') {
                let (t, r) = r.split_once(']')?;
                b.g.nodes[n].label = clean(t);
                rest = r.trim();
            }
            match rest {
                "" | "{}" => {}
                "{" => open = Some((n, vec![])),
                _ => return None,
            }
            continue;
        };
        let (a, rest) = (&line[..at], &line[at + 2..]);
        let (l, r) = (a.trim_end().get(a.trim_end().len().checked_sub(2)?..)?, rest.get(..2)?);
        let many = |t: &str| {
            Some(match t {
                "||" => "1",
                "|o" | "o|" => "0 o 1",
                "}o" | "o{" => "0 o más",
                "}|" | "|{" => "1 o más",
                _ => return None,
            })
        };
        let (l, r) = (many(l)?, many(r)?);
        let (from, extra) = name(&a.trim_end()[..a.trim_end().len() - 2])?;
        let (to, rest) = name(&rest[2..])?;
        if !extra.trim().is_empty() {
            return None;
        }
        let title = match rest.trim() {
            "" => "",
            t => t.strip_prefix(':')?,
        };
        let (from, to) = (entity(&mut b, &from), entity(&mut b, &to));
        b.edge(Edge { from, to, label: relation(&clean(title), l, r), line: kind, head: Head::None, tail: Head::None });
    }
    if open.is_some() {
        return None;
    }
    b.done()
}

/// Una tarta, como un anillo.
fn pie(text: &str) -> Option<chart::Chart> {
    let mut out = String::from("tipo: anillo\n");
    for (n, line) in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("%%")).enumerate() {
        let line = if n == 0 { line.strip_prefix("pie")?.trim_start().trim_start_matches("showData").trim_start() } else { line };
        if let Some(t) = line.strip_prefix("title ") {
            out += &format!("titulo: {t}\n");
        } else if !line.is_empty() && line != "showData" {
            let (name, v) = line.strip_prefix('"')?.split_once('"')?;
            let v: f64 = v.trim().strip_prefix(':')?.trim().parse().ok().filter(|v: &f64| v.is_finite())?;
            out += &format!("{} | {}\n", name.replace('|', "/"), v.to_string().replace('.', ","));
        }
    }
    chart::parse(&out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Over,
    Left,
    Right,
}

/// Un paso de un diagrama de secuencia.
#[derive(Clone, Debug, PartialEq)]
enum Step {
    Say { from: usize, to: usize, text: String, dotted: bool, head: Head },
    Note { from: usize, to: usize, side: Side, text: String },
    Open { kind: &'static str, text: String },
    Else { kind: &'static str, text: String },
    Close,
    /// Empieza o acaba de trabajar.
    On(usize),
    Off(usize),
}

#[derive(Debug, PartialEq)]
struct Sequence {
    title: String,
    /// Nombre y si es una persona.
    actors: Vec<(String, bool)>,
    steps: Vec<Step>,
    /// El primer número y de cuánto en cuánto van, si van numerados.
    numbered: Option<(u32, u32)>,
}

fn sequence(text: &str) -> Option<Sequence> {
    let mut s = Sequence { title: String::new(), actors: vec![], steps: vec![], numbered: None };
    let mut ids: Vec<String> = vec![];
    let mut depth = 0;
    fn actor(s: &mut Sequence, ids: &mut Vec<String>, id: &str) -> Option<usize> {
        let id = id.trim();
        if id.is_empty() || id.contains(['>', '<']) {
            return None;
        }
        Some(ids.iter().position(|x| x == id).unwrap_or_else(|| {
            ids.push(id.to_string());
            s.actors.push((clean(id), false));
            ids.len() - 1
        }))
    }
    for line in text.lines().map(|l| l.trim().trim_end_matches(';').trim_end()).filter(|l| !l.is_empty() && !l.starts_with("%%")).skip(1) {
        let (word, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(a, b)| (a, b.trim()));
        let open = match word {
            "loop" => Some("se repite"),
            "alt" => Some("si"),
            "opt" => Some("a veces"),
            "par" => Some("a la vez"),
            "critical" => Some("sin fallar"),
            "break" => Some("se corta"),
            "rect" => Some(""),
            _ => None,
        };
        if let Some(kind) = open {
            depth += 1;
            s.steps.push(Step::Open { kind, text: if kind.is_empty() { String::new() } else { clean(rest) } });
            continue;
        }
        match word {
            "participant" | "actor" => {
                let (id, name) = rest.split_once(" as ").unwrap_or((rest, rest));
                // `participant X@{ … }`: otra sintaxis.
                if id.contains(['@', '{']) {
                    return None;
                }
                let k = actor(&mut s, &mut ids, id)?;
                s.actors[k] = (clean(name), word == "actor");
            }
            "autonumber" => {
                let mut n = rest.split_whitespace().map(|n| n.parse::<u16>().map(u32::from));
                s.numbered = if rest == "off" { None } else { Some((n.next().unwrap_or(Ok(1)).ok()?, n.next().unwrap_or(Ok(1)).ok()?)) };
            }
            "title" | "title:" => s.title = clean(rest),
            "accTitle:" | "accDescr:" => {}
            "else" | "and" | "option" if depth > 0 => {
                let kind = match word {
                    "else" if rest.is_empty() => "si no",
                    "else" => "si",
                    "and" => "a la vez",
                    _ => "si falla",
                };
                s.steps.push(Step::Else { kind, text: clean(rest) });
            }
            "end" if rest.is_empty() => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
                s.steps.push(Step::Close);
            }
            "activate" => {
                let k = actor(&mut s, &mut ids, rest)?;
                s.steps.push(Step::On(k));
            }
            "deactivate" => {
                let k = actor(&mut s, &mut ids, rest)?;
                s.steps.push(Step::Off(k));
            }
            "note" | "Note" => {
                let (at, t) = rest.split_once(':')?;
                let (side, who) = if let Some(w) = at.strip_prefix("over") { (Side::Over, w) } else if let Some(w) = at.strip_prefix("left of") { (Side::Left, w) } else { (Side::Right, at.strip_prefix("right of")?) };
                let (a, b) = who.split_once(',').unwrap_or((who, who));
                let (a, b) = (actor(&mut s, &mut ids, a)?, actor(&mut s, &mut ids, b)?);
                s.steps.push(Step::Note { from: a.min(b), to: a.max(b), side, text: clean(t) });
            }
            _ => {
                let (at, len, dotted, head) = arrow(line, &ids)?;
                let (from, rest) = (&line[..at], &line[at + len..]);
                let (to, t) = rest.split_once(':').unwrap_or((rest, ""));
                let to = to.trim();
                let (to, on) = match (to.strip_prefix('+'), to.strip_prefix('-')) {
                    (Some(t), _) => (t, Some(true)),
                    (_, Some(t)) => (t, Some(false)),
                    _ => (to, None),
                };
                let from = actor(&mut s, &mut ids, from)?;
                let to = actor(&mut s, &mut ids, to)?;
                s.steps.push(Step::Say { from, to, text: clean(t), dotted, head });
                match on {
                    Some(true) => s.steps.push(Step::On(to)),
                    // `B-->>-A`: el que habla ha acabado.
                    Some(false) => s.steps.push(Step::Off(from)),
                    None => {}
                }
            }
        }
        if s.steps.len() > MAX_LINES || s.actors.len() > MAX_ACTORS {
            return None;
        }
    }
    (depth == 0 && !s.actors.is_empty()).then_some(s)
}

/// La flecha de un mensaje: dónde empieza, lo que mide, si es a puntos y su punta. Detrás de un nombre ya conocido manda sobre otra
/// que esté antes: `mi-x->>B`.
fn arrow(line: &str, ids: &[String]) -> Option<(usize, usize, bool, Head)> {
    const KINDS: [(&str, bool, Head); 8] = [("-->>", true, Head::Arrow), ("->>", false, Head::Arrow), ("-->", true, Head::None), ("->", false, Head::None), ("--x", true, Head::Cross), ("-x", false, Head::Cross), ("--)", true, Head::Open), ("-)", false, Head::Open)];
    let end = line.find(':').unwrap_or(line.len());
    let found: Vec<(usize, usize, bool, Head)> = line[..end].char_indices().filter(|(i, c)| *c == '-' && *i > 0 && !line[..*i].ends_with('-')).filter_map(|(i, _)| {
        let (t, dotted, h) = KINDS.into_iter().find(|k| line[i..].starts_with(k.0))?;
        Some((i, t.len(), dotted, h))
    }).collect();
    let known = |a: &&(usize, usize, bool, Head)| ids.iter().any(|x| x == line[..a.0].trim());
    found.iter().find(known).or_else(|| found.iter().find(|a| line[a.0..a.0 + a.1].contains('>'))).or(found.first()).copied()
}

impl Sequence {
    fn place(&self, ui: &egui::Ui, avail: f32, size: f32) -> Scene {
        // Partiendo cada vez más los textos hasta que quepa; si no cabe de ninguna forma, se desplaza.
        let mut best: Option<Scene> = None;
        for wrap in [22.0, 15.0, 10.0, 7.0] {
            let s = self.with(ui, size, size * wrap, avail);
            if s.size.x <= avail {
                return s;
            }
            if best.as_ref().is_none_or(|b| s.size.x < b.size.x) {
                best = Some(s);
            }
        }
        best.expect("hay al menos un ancho")
    }

    fn with(&self, ui: &egui::Ui, size: f32, wrap: f32, avail: f32) -> Scene {
        let small = size * SMALLER;
        let mut pen = Pen::new(ui);
        let n = self.actors.len();
        let person = if self.actors.iter().any(|a| a.1) { 24.0 } else { 0.0 };
        let heads: Vec<_> = self.actors.iter().map(|a| pen.measure(&a.0, size, wrap.min(size * 12.0))).collect();
        let half = |k: usize| heads[k].x / 2.0 + 10.0;
        // El número delante del texto.
        let mut count = self.numbered.map(|n| n.0);
        let texts: Vec<String> = self.steps.iter().map(|s| match s {
            Step::Say { text, .. } => {
                let Some(n) = count else { return text.clone() };
                count = Some(n + self.numbered.map_or(1, |n| n.1));
                format!("{n}. {text}")
            }
            Step::Note { text, .. } => text.clone(),
            _ => String::new(),
        }).collect();
        let sizes: Vec<_> = texts.iter().map(|t| if t.is_empty() { vec2(0.0, 0.0) } else { pen.measure(t, small, wrap) }).collect();
        // Separación entre participantes: la que piden sus nombres y los textos que van entre ellos. En el último intento, menos aire.
        let air = if wrap <= size * 7.0 { 20.0 } else { 30.0 };
        let mut gap: Vec<f32> = (0..n.saturating_sub(1)).map(|k| half(k) + half(k + 1) + 14.0).collect();
        let (mut before, mut after) = (half(0), half(n - 1));
        let mut wants: Vec<(usize, usize, f32)> = vec![];
        for (s, t) in self.steps.iter().zip(&sizes) {
            match s {
                Step::Say { from, to, .. } if from == to => {
                    if *from + 1 < n { wants.push((*from, from + 1, t.x + air + 14.0)) } else { after = after.max(t.x + air + 10.0) }
                }
                Step::Say { from, to, .. } => wants.push((*from.min(to), *from.max(to), t.x + air)),
                Step::Note { from, to, side: Side::Over, .. } if from == to => {
                    let h = t.x / 2.0 + 10.0;
                    if *from == 0 { before = before.max(h) } else { wants.push((from - 1, *from, h + 12.0)) }
                    if *from + 1 == n { after = after.max(h) } else { wants.push((*from, from + 1, h + 12.0)) }
                }
                Step::Note { from, to, side: Side::Over, .. } => wants.push((*from, *to, t.x)),
                Step::Note { from, side: Side::Left, .. } => if *from == 0 { before = before.max(t.x + 32.0) } else { wants.push((from - 1, *from, t.x + 36.0)) },
                Step::Note { to, side: Side::Right, .. } => if *to + 1 == n { after = after.max(t.x + 32.0) } else { wants.push((*to, to + 1, t.x + 36.0)) },
                _ => {}
            }
        }
        wants.sort_by_key(|w| w.1 - w.0);
        for (a, b, need) in wants {
            let have: f32 = gap[a..b].iter().sum();
            if have < need {
                let more = (need - have) / (b - a) as f32;
                gap[a..b].iter_mut().for_each(|g| *g += more);
            }
        }
        // Los recuadros de `loop` y `alt` salen por los lados.
        let deep = self.steps.iter().fold((0i32, 0i32), |(d, m), s| match s {
            Step::Open { .. } => (d + 1, m.max(d + 1)),
            Step::Close => (d - 1, m),
            _ => (d, m),
        }).1 as f32;
        let side = if deep > 0.0 { 8.0 + deep * 6.0 } else { 0.0 };
        // Si sobra sitio, los participantes se separan un poco más.
        let need = side * 2.0 + before + after + gap.iter().sum::<f32>();
        if need < avail * 0.75 && n > 1 {
            let more = ((avail * 0.75 - need) / (n - 1) as f32).min(size * 5.0);
            gap.iter_mut().for_each(|g| *g += more);
        }
        let mut xs = vec![(side + before).round()];
        gap.iter().for_each(|g| xs.push((xs[xs.len() - 1] + g).round()));
        let width = xs[n - 1] + after + side;
        let top = pen.title(&self.title, size, avail.max(width));
        let tall = heads.iter().map(|h| h.y).fold(0.0, f32::max) + 14.0;
        let lines_at = pen.scene.prims.len();
        let people = |pen: &mut Pen, y: f32| {
            for (k, (name, is)) in self.actors.iter().enumerate() {
                let r = Rect::from_min_size(pos2(xs[k] - half(k), y + person), vec2(half(k) * 2.0, tall));
                if *is {
                    pen.push(Prim::Sign { at: pos2(xs[k], y + person - 11.0), sign: Sign::Person, tone: Tone::Warn });
                }
                pen.push(Prim::Box { rect: r, fill: Tone::Fill, border: if *is { Tone::Warn } else { Tone::Accent } });
                pen.text(pos2(xs[k], r.center().y - heads[k].y / 2.0), name, size, Tone::Text, wrap.min(size * 12.0), Align::Center);
                pen.scene.hits.push(Hit::new(r, name.clone(), ""));
            }
        };
        people(&mut pen, top);
        let start = top + person + tall;
        let mut y = start + 12.0;
        // Dónde empieza cada recuadro abierto.
        let mut frames: Vec<f32> = vec![];
        let mut busy: Vec<Vec<f32>> = vec![vec![]; n];
        let mut bars: Vec<(usize, usize, f32, f32)> = vec![];
        for ((s, t), dim) in self.steps.iter().zip(&texts).zip(&sizes) {
            match s {
                Step::Say { from, to, dotted, head, .. } => {
                    let tone = if *dotted { Tone::Weak } else { Tone::Text };
                    // Las barras de quien trabaja tapan el final de la flecha.
                    let edge = |k: usize, dir: f32| xs[k] + if busy[k].is_empty() { 0.0 } else { dir * 5.0 };
                    if from == to {
                        let x = edge(*from, 1.0);
                        let h = dim.y.max(14.0);
                        pen.left(pos2(x + 32.0, y), t, small, Tone::Text, wrap);
                        let pts = vec![pos2(x, y + 2.0), pos2(x + 24.0, y + 2.0), pos2(x + 24.0, y + h), pos2(x + 7.0, y + h)];
                        pen.push(Prim::Path { pts, width: 2.0, tone });
                        pen.push(Prim::Head { tip: pos2(x + 1.0, y + h), dir: vec2(-1.0, 0.0), head: *head, tone });
                        pen.scene.hits.push(Hit::new(Rect::from_min_size(pos2(x, y - 3.0), vec2(34.0 + dim.x, h + 8.0)), format!("{} → {}: {t}", self.actors[*from].0, self.actors[*to].0), ""));
                        y += h + 14.0;
                        continue;
                    }
                    let dir = if to > from { 1.0 } else { -1.0 };
                    let (a, b) = (edge(*from, dir), edge(*to, -dir));
                    let mid = (a + b) / 2.0;
                    if !t.is_empty() {
                        pen.push(Prim::Fill { rect: Rect::from_min_size(pos2(mid - dim.x / 2.0 - 3.0, y), *dim + vec2(6.0, 0.0)), tone: Tone::Bg });
                        pen.text(pos2(mid, y), t, small, Tone::Text, wrap, Align::Center);
                    }
                    let ly = y + dim.y + 8.0;
                    let stop = if matches!(head, Head::Arrow) { b - dir * 8.0 } else { b };
                    if *dotted { pen.push(Prim::Dash { from: pos2(a, ly), to: pos2(stop, ly), tone }) } else { pen.push(Prim::Path { pts: vec![pos2(a, ly), pos2(stop, ly)], width: 2.0, tone }) }
                    pen.push(Prim::Head { tip: pos2(b, ly), dir: vec2(dir, 0.0), head: *head, tone });
                    let r = Rect::from_min_max(pos2(a.min(b), y - 3.0), pos2(a.max(b), ly + 7.0));
                    pen.scene.hits.push(Hit::new(r, format!("{} → {}: {t}", self.actors[*from].0, self.actors[*to].0), ""));
                    y = ly + 15.0;
                }
                Step::Note { from, to, side, .. } => {
                    let r = match side {
                        Side::Over => {
                            let w = (xs[*to] - xs[*from]).max(0.0).max(dim.x) + 20.0;
                            Rect::from_min_size(pos2((xs[*from] + xs[*to] - w) / 2.0, y), vec2(w, dim.y + 10.0))
                        }
                        Side::Left => Rect::from_min_size(pos2(xs[*from] - 12.0 - dim.x - 16.0, y), *dim + vec2(16.0, 10.0)),
                        Side::Right => Rect::from_min_size(pos2(xs[*to] + 12.0, y), *dim + vec2(16.0, 10.0)),
                    };
                    pen.push(Prim::Box { rect: r, fill: Tone::Fill, border: Tone::Warn });
                    pen.text(pos2(r.center().x, r.top() + 5.0), t, small, Tone::Text, wrap, Align::Center);
                    pen.scene.hits.push(Hit::new(r, t.clone(), ""));
                    y = r.bottom() + 12.0;
                }
                Step::Open { kind, text } => {
                    let x = frames.len() as f32 * 6.0;
                    frames.push(y);
                    if !kind.is_empty() {
                        y = tag(&mut pen, pos2(x, y), kind, text, small, width);
                    }
                    y += 8.0;
                }
                Step::Else { kind, text } => {
                    let d = frames.len() as f32;
                    let x = (d - 1.0) * 6.0;
                    pen.push(Prim::Dash { from: pos2(x, y), to: pos2(width - x, y), tone: Tone::Line });
                    y = tag(&mut pen, pos2(x, y + 2.0), kind, text, small, width) + 8.0;
                }
                Step::Close => {
                    let d = frames.len() as f32;
                    if let Some(from) = frames.pop() {
                        let x = (d - 1.0) * 6.0;
                        let r = Rect::from_min_max(pos2(x, from), pos2(width - x, y));
                        for r in outline(r) {
                            pen.push(Prim::Fill { rect: r, tone: Tone::Line });
                        }
                    }
                    y += 12.0;
                }
                Step::On(k) => busy[*k].push(y - 9.0),
                Step::Off(k) => {
                    if let Some(from) = busy[*k].pop() {
                        bars.push((*k, busy[*k].len(), from, (y - 9.0).max(from + 6.0)));
                    }
                }
            }
        }
        for (k, open) in busy.iter().enumerate() {
            open.iter().enumerate().for_each(|(d, from)| bars.push((k, d, *from, y)));
        }
        // Las líneas de vida y las barras de quien trabaja, detrás de todo lo demás.
        let mut under: Vec<Prim> = xs.iter().map(|x| Prim::Dash { from: pos2(*x, start), to: pos2(*x, y), tone: Tone::Line }).collect();
        bars.sort_by_key(|b| b.1);
        under.extend(bars.into_iter().map(|(k, d, a, b)| Prim::Box { rect: Rect::from_x_y_ranges(xs[k] - 5.0 + d as f32 * 3.0..=xs[k] + 5.0 + d as f32 * 3.0, a..=b), fill: Tone::Fill, border: Tone::Accent }));
        pen.scene.prims.splice(lines_at..lines_at, under);
        // En uno largo, los nombres también abajo: arriba ya no se ven.
        if y - top > 460.0 {
            people(&mut pen, y);
            y += person + tall;
        }
        let alt = self.steps.iter().zip(&texts).filter_map(|(s, t)| if let Step::Say { from, to, .. } = s { Some(format!("{} a {}: {t}", self.actors[*from].0, self.actors[*to].0)) } else { None }).collect::<Vec<_>>().join("; ");
        pen.done(vec2(width, y + 2.0), format!("Secuencia. {alt}"))
    }
}

/// El rótulo de un recuadro: la palabra en una caja y su texto al lado. Devuelve dónde sigue.
fn tag(pen: &mut Pen, at: Pos2, kind: &str, text: &str, size: f32, width: f32) -> f32 {
    let k = pen.measure(kind, size, f32::INFINITY);
    let r = Rect::from_min_size(at, k + vec2(12.0, 6.0));
    pen.push(Prim::Box { rect: r, fill: Tone::Fill, border: Tone::Line });
    pen.left(r.min + vec2(6.0, 3.0), kind, size, Tone::Accent, f32::INFINITY);
    let t = if text.is_empty() { vec2(0.0, 0.0) } else { 
        // Sobre su fondo: las líneas de los participantes no lo tachan.
        let (at, wrap) = (pos2(r.right() + 8.0, r.top() + 3.0), (width - r.right() - 16.0).max(40.0));
        let t = pen.measure(text, size, wrap);
        pen.push(Prim::Fill { rect: Rect::from_min_size(at, t).expand2(vec2(3.0, 0.0)), tone: Tone::Bg });
        pen.left(at, text, size, Tone::Text, wrap)
    };
    r.bottom().max(r.top() + 3.0 + t.y)
}

/// Los cuatro lados de un recuadro sin relleno.
fn outline(r: Rect) -> [Rect; 4] {
    let w = 1.0;
    [r.with_max_y(r.top() + w), r.with_min_y(r.bottom() - w), r.with_max_x(r.left() + w), r.with_min_x(r.right() - w)]
}

/// Una tarea de un calendario, en días desde el principio.
#[derive(Clone, Debug, PartialEq)]
struct Task {
    name: String,
    section: usize,
    from: f64,
    to: f64,
    done: bool,
    active: bool,
    critical: bool,
    milestone: bool,
}

#[derive(Debug, PartialEq)]
struct Gantt {
    title: String,
    sections: Vec<String>,
    tasks: Vec<Task>,
    /// El día del que se cuenta.
    start: NaiveDateTime,
}

fn day(d: NaiveDateTime) -> f64 {
    d.and_utc().timestamp() as f64 / 86400.0
}

fn gantt(text: &str) -> Option<Gantt> {
    let mut g = Gantt { title: String::new(), sections: vec![], tasks: vec![], start: NaiveDateTime::default() };
    let mut ids: HashMap<String, (f64, f64)> = HashMap::new();
    let mut last: Option<f64> = None;
    let mut format = "%Y-%m-%d";
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("%%")).skip(1) {
        let (word, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(a, b)| (a, b.trim()));
        match word {
            "title" => g.title = clean(rest),
            "dateFormat" => {
                format = match rest {
                    "YYYY-MM-DD" => "%Y-%m-%d",
                    "YYYY-MM-DD HH:mm" => "%Y-%m-%d %H:%M",
                    "DD/MM/YYYY" => "%d/%m/%Y",
                    "DD-MM-YYYY" => "%d-%m-%Y",
                    _ => return None,
                }
            }
            // Solo cambian cómo se escriben las fechas o cada cuánto hay una raya.
            "axisFormat" | "tickInterval" | "todayMarker" | "weekday" | "weekend" => {}
            "section" => g.sections.push(clean(rest)),
            // Con días que no cuentan, las barras no medirían lo que dicen.
            "excludes" | "includes" | "inclusiveEndDates" | "click" => return None,
            _ => {
                let (name, rest) = line.split_once(':')?;
                let mut t = Task { name: label(name), section: g.sections.len().saturating_sub(1), from: 0.0, to: 0.0, done: false, active: false, critical: false, milestone: false };
                let mut parts = vec![];
                for p in rest.split(',').map(str::trim) {
                    match p {
                        "done" => t.done = true,
                        "active" => t.active = true,
                        "crit" => t.critical = true,
                        "milestone" => t.milestone = true,
                        p => parts.push(p),
                    }
                }
                let date = |t: &str| {
                    let t = t.trim();
                    let d = NaiveDateTime::parse_from_str(t, format).ok().or_else(|| chrono::NaiveDate::parse_from_str(t, format.split(' ').next()?).ok()?.and_hms_opt(0, 0, 0))?;
                    // Un año absurdo no cabe en el dibujo.
                    (1900..2200).contains(&d.year()).then(|| day(d))
                };
                let (id, from, to) = match parts[..] {
                    [to] => (None, None, to),
                    [from, to] => (None, Some(from), to),
                    [id, from, to] => (Some(id), Some(from), to),
                    _ => return None,
                };
                t.from = match from {
                    None => last?,
                    Some(f) => match f.strip_prefix("after ") {
                        Some(all) => all.split_whitespace().map(|i| ids.get(i).map(|x| x.1)).collect::<Option<Vec<_>>>()?.into_iter().fold(f64::NEG_INFINITY, f64::max),
                        None => date(f)?,
                    },
                };
                t.to = match date(to) {
                    Some(d) => d,
                    None => until(t.from, to)?,
                };
                if t.to < t.from || t.to - t.from > 36_500.0 {
                    return None;
                }
                last = Some(t.to);
                if let Some(id) = id {
                    ids.insert(id.to_string(), (t.from, t.to));
                }
                g.tasks.push(t);
            }
        }
        if g.tasks.len() > MAX_LINES {
            return None;
        }
    }
    let first = g.tasks.iter().map(|t| t.from).fold(f64::INFINITY, f64::min);
    g.start = chrono::DateTime::from_timestamp((first.is_finite().then_some(first)? * 86400.0).round() as i64, 0)?.naive_utc();
    let base = day(g.start);
    g.tasks.iter_mut().for_each(|t| (t.from, t.to) = (t.from - base, t.to - base));
    Some(g)
}

/// El día en que acaba lo que empieza en `from` y dura `3d`, `2w`, `12h`, `30m`, `1M` o `1y`. Los meses y los años son los del
/// calendario.
fn until(from: f64, t: &str) -> Option<f64> {
    let t = t.trim();
    let at = t.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let n: f64 = t[..at].parse().ok()?;
    let each = match t[at..].trim() {
        "d" => 1.0,
        "w" => 7.0,
        "h" => 1.0 / 24.0,
        "m" => 1.0 / 1440.0,
        "M" | "y" => {
            let months = if t.ends_with('y') { n * 12.0 } else { n };
            let months = Some(months).filter(|m| m.fract() == 0.0 && *m <= 1200.0)? as u32;
            let start = chrono::DateTime::from_timestamp((from * 86400.0).round() as i64, 0)?.naive_utc();
            return start.checked_add_months(chrono::Months::new(months)).map(day);
        }
        _ => return None,
    };
    Some(n * each).filter(|v| *v <= 36_500.0).map(|v| from + v)
}

const MONTHS: [&str; 12] = ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic"];

impl Gantt {
    fn date(&self, d: f64, hours: bool) -> String {
        let t = self.start + chrono::Duration::seconds((d * 86400.0).round() as i64);
        let mut day = format!("{} {}", t.day(), MONTHS[t.month0() as usize]);
        // En uno de casi un año o más, el mismo día sale dos veces.
        if self.tasks.iter().any(|t| t.to > 300.0) {
            day += &format!(" {}", t.year());
        }
        if hours { format!("{day} {}", t.format("%H:%M")) } else { day }
    }

    fn place(&self, ui: &egui::Ui, avail: f32, size: f32) -> Scene {
        let small = size * SMALLER;
        let mut pen = Pen::new(ui);
        let mut y = pen.title(&self.title, size, avail);
        let end = self.tasks.iter().map(|t| t.to).fold(0.0, f64::max).max(1.0 / 24.0);
        let above = avail < size * 30.0;
        let names = if above { 0.0 } else { self.tasks.iter().map(|t| pen.measure(&t.name, size, f32::INFINITY).x).fold(0.0, f32::max).ceil().min(avail * 0.36) + 26.0 };
        let plot = (avail - names - 8.0).max(40.0);
        let x = |d: f64| names + plot * (d / end) as f32;
        // Rayas cada tantos días: las que caben con su fecha.
        let hours = end < 2.0;
        let wide = pen.measure(&self.date(end, false), small, f32::INFINITY).x + 12.0;
        let fits = (plot / wide).max(1.0) as f64;
        let step = [1.0 / 24.0, 0.125, 0.25, 0.5, 1.0, 2.0, 7.0, 14.0, 30.0, 61.0, 91.0, 182.0, 365.0, 1825.0, 3650.0].into_iter().find(|s| (hours || *s >= 1.0) && end / s <= fits).unwrap_or(end);
        let line = pen.measure("0", small, f32::INFINITY).y;
        // Con horas, el día va encima de la primera de cada uno.
        let top = y + line * if hours { 2.0 } else { 1.0 } + 4.0;
        let at = pen.scene.prims.len();
        let mut marks = vec![];
        let (mut d, mut day) = (0.0, String::new());
        let from = if above { 0.0 } else { names - 10.0 };
        let mut put = |t: &str, d: f64, y: f32| {
            let w = pen.measure(t, small, f32::INFINITY).x;
            pen.left(pos2((x(d) - w / 2.0).min(avail - w).max(from), y), t, small, Tone::Weak, f32::INFINITY);
        };
        while d <= end + 1e-6 {
            marks.push(x(d));
            let t = self.date(d, false);
            if hours {
                put(self.date(d, true).rsplit(' ').next().unwrap_or_default(), d, y + line);
            }
            if t != day {
                put(&t, d, y);
                day = t;
            }
            d += step;
        }
        y = top + 6.0;
        let mut section = usize::MAX;
        for t in &self.tasks {
            if t.section != section && !self.sections.is_empty() {
                section = t.section;
                y += if y > top + 6.0 { 6.0 } else { 0.0 };
                y += pen.left(pos2(0.0, y), &self.sections[section], small, Tone::Accent, avail).y + 5.0;
            }
            let name = pen.measure(&t.name, size, if above { avail - 20.0 } else { names - 26.0 });
            let (s, tone, word) = if t.milestone { (None, Tone::Warn, "hito") } else if t.done { (Some(Sign::Check), Tone::Good, "hecho") } else if t.active { (Some(Sign::Play), Tone::Accent, "en marcha") } else if t.critical { (Some(Sign::Bang), Tone::Bad, "crítico") } else { (Some(Sign::Dot), Tone::Weak, "pendiente") };
            let row = y;
            let mark = pos2(7.0, y + size * 0.65);
            match s {
                Some(s) => pen.push(Prim::Sign { at: mark, sign: s, tone }),
                None => pen.push(Prim::Mark { at: mark, k: 3, tone }),
            }
            if above {
                // Sobre su fondo: las rayas de los días no lo tachan.
                pen.push(Prim::Fill { rect: Rect::from_min_size(pos2(16.0, y), name + vec2(4.0, 0.0)), tone: Tone::Bg });
            }
            pen.left(pos2(18.0, y), &t.name, size, Tone::Text, if above { avail - 20.0 } else { names - 26.0 });
            if above {
                y += name.y + 3.0;
            }
            let h = 14.0;
            let by = if above { y } else { y + (name.y - h) / 2.0 };
            let r = Rect::from_x_y_ranges(x(t.from)..=x(t.to).max(x(t.from) + 4.0), by..=by + h);
            if t.milestone {
                pen.push(Prim::Mark { at: r.center(), k: 3, tone });
            } else {
                pen.push(Prim::Box { rect: r, fill: if t.done { Tone::Fill } else { tone }, border: tone });
                if t.critical && (t.done || t.active) {
                    pen.push(Prim::Sign { at: pos2(r.right() - 8.0, r.center().y), sign: Sign::Bang, tone: Tone::Bad });
                }
            }
            y = if above { by + h + 8.0 } else { row + name.y.max(h) + 7.0 };
            let days = t.to - t.from;
            let lasts = if t.milestone { String::new() } else if days >= 1.0 { format!(" ({} {})", chart::fmt(days), if days == 1.0 { "día" } else { "días" }) } else { format!(" ({} h)", chart::fmt(days * 24.0)) };
            let when = if t.milestone { self.date(t.from, hours) } else { format!("del {} al {}{lasts}", self.date(t.from, hours), self.date(t.to, hours)) };
            let word = if t.critical && word != "crítico" { format!("{word}, crítico") } else { word.to_string() };
            pen.scene.hits.push(Hit::new(Rect::from_min_max(pos2(0.0, row - 2.0), pos2(avail, y - 5.0)), format!("{}, {when}", t.name), format!("{}\n{when}\n{word}", t.name)));
        }
        let grid = marks.into_iter().map(|x| Prim::Fill { rect: Rect::from_x_y_ranges(x - 0.5..=x + 0.5, top..=y), tone: Tone::Grid });
        pen.scene.prims.splice(at..at, grid);
        let alt = pen.scene.hits.iter().map(|h| h.cite.as_str()).collect::<Vec<_>>().join("; ");
        pen.done(vec2(avail, y + 2.0), format!("Calendario. {alt}"))
    }
}

/// Un mapa mental: cada rama con su padre (menor que ella) y su profundidad.
#[derive(Debug, PartialEq)]
struct Mind {
    nodes: Vec<(String, Option<usize>, usize)>,
}

fn mindmap(text: &str) -> Option<Mind> {
    let mut nodes: Vec<(String, Option<usize>, usize)> = vec![];
    // Las ramas abiertas, de la raíz a la última, con su sangría.
    let mut open: Vec<(usize, usize)> = vec![];
    for line in text.lines().filter(|l| !l.trim().is_empty() && !l.trim().starts_with("%%")).skip(1) {
        let t = line.trim();
        if t.starts_with("::icon(") || t.starts_with(":::") {
            continue;
        }
        let depth = line.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
        while open.last().is_some_and(|o| o.0 >= depth) {
            open.pop();
        }
        let parent = open.last().map(|o| o.1);
        // Dos raíces no son un mapa.
        if parent.is_none() && !nodes.is_empty() {
            return None;
        }
        // `id((texto))`, `id[texto]`… o el texto solo.
        let shaped = [("((", "))"), ("))", "(("), ("{{", "}}"), ("[", "]"), ("(", ")"), (")", "(")].into_iter().find_map(|(a, b)| {
            let at = t.find(a)?;
            let id = &t[..at];
            (t.ends_with(b) && t.len() >= at + a.len() + b.len() && !id.contains(' ')).then(|| &t[at + a.len()..t.len() - b.len()])
        });
        let name = clean(shaped.unwrap_or(t));
        nodes.push((label(&name.replace('\n', " ")), parent, open.len()));
        open.push((depth, nodes.len() - 1));
        if nodes.len() > MAX_LINES {
            return None;
        }
    }
    (!nodes.is_empty()).then_some(Mind { nodes })
}

impl Mind {
    /// La rama principal de la que cuelga cada nodo: le da el color.
    fn branches(&self) -> Vec<usize> {
        let mut out = vec![0; self.nodes.len()];
        let mut next = 0;
        for (i, (_, parent, depth)) in self.nodes.iter().enumerate() {
            match (depth, parent) {
                (1, _) => {
                    out[i] = next % SERIES;
                    next += 1;
                }
                (_, Some(p)) => out[i] = out[*p],
                _ => {}
            }
        }
        out
    }

    /// Lo que lee quien lo señala: el camino desde la primera rama.
    fn path(&self, mut i: usize) -> String {
        let mut names = vec![self.nodes[i].0.as_str()];
        while let Some(p) = self.nodes[i].1.filter(|p| self.nodes[*p].1.is_some()) {
            names.push(&self.nodes[p].0);
            i = p;
        }
        names.reverse();
        names.join(" › ")
    }

    fn place(&self, ui: &egui::Ui, avail: f32, size: f32) -> Scene {
        for wrap in [18.0, 12.0, 8.5] {
            if let Some(s) = self.sideways(ui, avail, size, size * wrap) {
                return s;
            }
        }
        self.outline(ui, avail, size)
    }

    /// De izquierda a derecha, una columna por nivel. `None` si no cabe.
    #[allow(clippy::needless_range_loop)] // el índice es el del nodo en seis listas
    fn sideways(&self, ui: &egui::Ui, avail: f32, size: f32, wrap: f32) -> Option<Scene> {
        const PAD: egui::Vec2 = egui::vec2(10.0, 6.0);
        let mut pen = Pen::new(ui);
        let n = self.nodes.len();
        let texts: Vec<_> = self.nodes.iter().map(|x| pen.measure(&x.0, size, wrap)).collect();
        let boxed = |i: usize| self.nodes[i].2 < 2;
        let dims: Vec<_> = (0..n).map(|i| texts[i] + if boxed(i) { PAD * 2.0 } else { vec2(4.0, 5.0) }).collect();
        let levels = self.nodes.iter().map(|x| x.2).max()? + 1;
        let mut wide = vec![0f32; levels];
        (0..n).for_each(|i| wide[self.nodes[i].2] = wide[self.nodes[i].2].max(dims[i].x));
        let gap = size * 2.4;
        if wide.iter().sum::<f32>() + gap * (levels - 1) as f32 > avail {
            return None;
        }
        let mut xs = vec![0f32];
        wide.iter().for_each(|w| xs.push(xs[xs.len() - 1] + w + gap));
        // El alto de cada rama con lo que cuelga de ella, de las hojas a la raíz; los hijos van siempre detrás de su padre.
        let air = 9.0;
        let mut inner = vec![0f32; n];
        let mut span = vec![0f32; n];
        for i in (0..n).rev() {
            span[i] = dims[i].y.max(inner[i]);
            if let Some(p) = self.nodes[i].1 {
                inner[p] += span[i] + if inner[p] > 0.0 { air } else { 0.0 };
            }
        }
        // Por dónde va cada rama al repartir a sus hijos.
        let mut top = vec![0f32; n];
        let mut next = vec![0f32; n];
        for i in 0..n {
            if let Some(p) = self.nodes[i].1 {
                top[i] = next[p];
                next[p] += span[i] + air;
            }
            next[i] = top[i] + (span[i] - inner[i]) / 2.0;
        }
        let rect = |i: usize| Rect::from_min_size(pos2(xs[self.nodes[i].2], top[i] + (span[i] - dims[i].y) / 2.0), dims[i]);
        let colors = self.branches();
        let mut own = vec![];
        for i in 1..n {
            let p = self.nodes[i].1?;
            let (a, b) = (rect(p), rect(i));
            let from = pos2(a.right(), if boxed(p) { a.center().y } else { a.bottom() - 1.0 });
            let to = pos2(b.left(), if boxed(i) { b.center().y } else { b.bottom() - 1.0 });
            let mid = to.x - gap / 2.0;
            // El tramo que comparten las ramas de la raíz no es de ninguna: va sin color.
            let shared = if p == 0 { Tone::Line } else { Tone::Series(colors[i]) };
            pen.push(Prim::Path { pts: vec![from, pos2(mid, from.y), pos2(mid, to.y)], width: 2.0, tone: shared });
            own.push(Prim::Path { pts: vec![pos2(mid, to.y), to], width: 2.0, tone: Tone::Series(colors[i]) });
        }
        pen.scene.prims.extend(own);
        for i in 0..n {
            self.node(&mut pen, i, rect(i), size, wrap, colors[i], boxed(i), PAD);
        }
        let wide = xs[levels] - gap;
        Some(pen.done(vec2(wide, span[0] + 2.0), self.alt()))
    }

    #[allow(clippy::too_many_arguments)]
    fn node(&self, pen: &mut Pen, i: usize, r: Rect, size: f32, wrap: f32, color: usize, boxed: bool, pad: egui::Vec2) {
        let name = &self.nodes[i].0;
        if boxed {
            let border = if i == 0 { Tone::Text } else { Tone::Series(color) };
            pen.push(Prim::Box { rect: r, fill: Tone::Fill, border });
            pen.left(r.min + pad, name, size, Tone::Text, wrap);
        } else {
            pen.left(r.min + vec2(2.0, 0.0), name, size, Tone::Text, wrap);
            pen.push(Prim::Fill { rect: r.with_min_y(r.bottom() - 2.0), tone: Tone::Series(color) });
        }
        pen.scene.hits.push(Hit::new(r.expand(2.0), if i == 0 { name.clone() } else { self.path(i) }, ""));
    }

    /// En un panel estrecho, una rama por línea con su sangría.
    fn outline(&self, ui: &egui::Ui, avail: f32, size: f32) -> Scene {
        let mut pen = Pen::new(ui);
        let colors = self.branches();
        // Con muchos niveles, la sangría se encoge: siempre quedan ocho letras.
        let levels = self.nodes.iter().map(|x| x.2).max().unwrap_or(0).max(1) as f32;
        let step = (size * 1.6).min((avail - size * 8.0).max(0.0) / levels);
        let mut y = 0.0;
        let mut at: Vec<Pos2> = vec![];
        for (i, (name, parent, depth)) in self.nodes.iter().enumerate() {
            let x = step * *depth as f32;
            let boxed = *depth < 2;
            let pad = if boxed { vec2(8.0, 4.0) } else { vec2(2.0, 0.0) };
            let wrap = (avail - x - pad.x * 2.0).max(size);
            let dims = pen.measure(name, size, wrap) + pad * 2.0 + vec2(0.0, if boxed { 0.0 } else { 4.0 });
            let r = Rect::from_min_size(pos2(x, y), dims);
            let mid = r.top() + pad.y + size * 0.65;
            if let Some(p) = parent {
                let x = at[*p].x + step * 0.35;
                pen.push(Prim::Path { pts: vec![pos2(x, at[*p].y), pos2(x, mid)], width: 2.0, tone: if *p == 0 { Tone::Line } else { Tone::Series(colors[i]) } });
                pen.push(Prim::Path { pts: vec![pos2(x, mid), pos2(r.left(), mid)], width: 2.0, tone: Tone::Series(colors[i]) });
            }
            at.push(pos2(x, r.bottom()));
            self.node(&mut pen, i, r, size, wrap, colors[i], boxed, pad);
            y = r.bottom() + 6.0;
        }
        pen.done(vec2(avail, y), self.alt())
    }

    fn alt(&self) -> String {
        format!("Mapa mental. {}", (0..self.nodes.len()).map(|i| self.path(i)).collect::<Vec<_>>().join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::figure::tests::frame;

    fn names(g: &Graph) -> Vec<&str> {
        g.nodes.iter().map(|n| n.label.as_str()).collect()
    }

    fn edges(g: &Graph) -> Vec<(usize, usize, &str)> {
        g.edges.iter().map(|e| (e.from, e.to, e.label.as_str())).collect()
    }

    #[test]
    fn estados() {
        let g = states("stateDiagram-v2\n  direction LR\n  [*] --> Quieta\n  Quieta --> Corriendo: llega un mensaje\n  Corriendo --> Corriendo: reintenta\n  Corriendo --> [*]\n  state \"Pide permiso\" as P\n  Corriendo --> P\n  note right of P\n    Espera al\n    usuario\n  end note\n").unwrap();
        assert_eq!(names(&g), ["", "Quieta", "Corriendo", "", "Pide permiso", "Espera al\nusuario"]);
        assert_eq!((g.dir, g.nodes[0].shape, g.nodes[3].shape, g.nodes[5].shape), (Dir::Right, Shape::Start, Shape::End, Shape::Note));
        assert_eq!(edges(&g), [(0, 1, ""), (1, 2, "llega un mensaje"), (2, 3, ""), (2, 4, ""), (4, 5, "")]);
        assert_eq!(g.nodes[2].parts, ["vuelve a sí mismo: reintenta"]);
        let g = states("stateDiagram\nstate si <<choice>>\nA --> si\nsi --> B: sí\nstate Grupo {\n [*] --> C\n}\n").unwrap();
        assert_eq!((g.nodes[0].shape, g.nodes.len()), (Shape::Rhomb, 5));
        for bad in ["stateDiagram\nA --> B\nstate X {\n C --> D\n}\nB --> X", "stateDiagram\nstate X {\n A --> B", "stateDiagram\nA -> B", "stateDiagram\nstate f <<fork>>", "stateDiagram\nA --> B\n--\nC --> D", "stateDiagram"] {
            assert!(states(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn clases_y_tablas() {
        let g = classes("classDiagram\nclass Panel {\n  <<interface>>\n  +id: u64\n  +pinta(ui) bool\n}\nPanel <|-- Chat\nChat \"1\" *-- \"0..*\" Nota : guarda\nChat ..> List~int~\nNota : +texto\nChat --> Chat : copia\n").unwrap();
        assert_eq!(names(&g), ["«interface»\nPanel", "Chat", "Nota", "List<int>"]);
        assert_eq!(g.nodes[0].parts, ["+id: u64", "+pinta(ui) bool"]);
        assert_eq!(g.nodes[2].parts, ["+texto"]);
        assert_eq!((g.edges[0].tail, g.edges[1].tail, g.edges[1].label.as_str(), g.edges[2].line), (Head::Triangle, Head::Diamond, "guarda\n(1 → 0..*)", Line::Dotted));
        assert_eq!(g.nodes[1].parts, ["vuelve a sí mismo: copia"]);
        let g = entities("erDiagram\n  CLIENTE ||--o{ PEDIDO : coloca\n  PEDIDO {\n    int id PK\n    int cliente_id FK \"quién lo pide\"\n  }\n  PEDIDO }|..|| \"LÍNEA DE PEDIDO\" : \"lleva dentro\"\n").unwrap();
        assert_eq!(names(&g), ["CLIENTE", "PEDIDO", "LÍNEA DE PEDIDO"]);
        assert_eq!(edges(&g), [(0, 1, "coloca\n(1 → 0 o más)"), (1, 2, "lleva dentro\n(1 o más → 1)")]);
        assert_eq!(g.nodes[1].parts, ["id: int · clave\ncliente_id: int · apunta a otra · quién lo pide"]);
        for bad in ["classDiagram\nclass A {\n+x", "classDiagram\nA -- ", "classDiagram\nesto no es nada", "classDiagram"] {
            assert!(classes(bad).is_none(), "{bad}");
        }
        for bad in ["erDiagram\nA ||--> B : x", "erDiagram\nA one to many B", "erDiagram\nA {\nint", "erDiagram"] {
            assert!(entities(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn secuencias() {
        let s = sequence("sequenceDiagram\n  autonumber\n  actor U as Tú\n  participant mi-x as Arusty\n  U->>+mi-x: escribe\n  mi-x-->>-U: contesta; ya\n  Note over U,mi-x: los dos\n  alt hay caché\n    mi-x-xC: lee\n  else no hay\n    mi-x->>mi-x: calcula\n  end\n").unwrap();
        assert_eq!(s.actors, [("Tú".to_string(), true), ("Arusty".into(), false), ("C".into(), false)]);
        assert_eq!(s.steps[0], Step::Say { from: 0, to: 1, text: "escribe".into(), dotted: false, head: Head::Arrow });
        assert_eq!(&s.steps[1..4], [Step::On(1), Step::Say { from: 1, to: 0, text: "contesta; ya".into(), dotted: true, head: Head::Arrow }, Step::Off(1)]);
        assert!(matches!(&s.steps[6], Step::Say { from: 1, to: 2, head: Head::Cross, .. }), "{:?}", s.steps);
        assert!(s.numbered.is_some() && s.steps.contains(&Step::Else { kind: "si", text: "no hay".into() }));
        for bad in ["sequenceDiagram\nA->>B: x\nloop siempre\nB->>A: y", "sequenceDiagram\nend", "sequenceDiagram\nesto no es nada", "sequenceDiagram\nbox Azul\nparticipant A\nend", "sequenceDiagram", "sequenceDiagram\nA<<->>B: x"] {
            assert_eq!(sequence(bad), None, "{bad}");
        }
    }

    #[test]
    fn calendario_mapa_y_tarta() {
        let g = gantt("gantt\n  title Plan\n  dateFormat YYYY-MM-DD\n  axisFormat %d/%m\n  section Base\n  Diseño :done, d, 2026-12-01, 3d\n  Código :active, c, after d, 1w\n  section Final\n  Pruebas :crit, 2d\n  Publicar :milestone, after c, 0d\n").unwrap();
        let t: Vec<_> = g.tasks.iter().map(|t| (t.name.as_str(), t.from, t.to, t.section)).collect();
        assert_eq!(t, [("Diseño", 0.0, 3.0, 0), ("Código", 3.0, 10.0, 0), ("Pruebas", 10.0, 12.0, 1), ("Publicar", 10.0, 10.0, 1)]);
        for bad in ["gantt\nA : 3d", "gantt\nA : after nadie, 3d", "gantt\nexcludes weekends\nA : 2026-12-01, 3d", "gantt\ndateFormat X\nA : 1, 3d", "gantt\nA : 2026-12-05, 2026-12-01", "gantt\nA : 2026-12-01, 999999999w", "gantt"] {
            assert_eq!(gantt(bad), None, "{bad}");
        }
        let m = mindmap("mindmap\n  root((Arusty))\n    Chat\n      Notas al margen\n    id2[Visor]\n      ::icon(fa fa-book)\n    Barra (izquierda)\n").unwrap();
        assert_eq!(m.nodes.iter().map(|n| (n.0.as_str(), n.1, n.2)).collect::<Vec<_>>(), [("Arusty", None, 0), ("Chat", Some(0), 1), ("Notas al margen", Some(1), 2), ("Visor", Some(0), 1), ("Barra (izquierda)", Some(0), 1)]);
        assert_eq!((m.path(2), m.branches()), ("Chat › Notas al margen".to_string(), vec![0, 0, 0, 1, 2]));
        assert_eq!(mindmap("mindmap\na\nb"), None, "dos raíces");
        let p = pie("pie showData title Gasto\n  \"Caché\" : 70.5\n  \"Salida\" : 20\n").unwrap();
        assert_eq!((p.title.as_str(), p.series[0].values.clone()), ("Gasto", vec![Some(70.5), Some(20.0)]));
        assert!(pie("pie\n\"a\" : x").is_none() && pie("pie\n\"a\" : inf").is_none() && pie("pie").is_none());
    }

    #[test]
    fn el_calendario_cuenta_los_dias_del_calendario() {
        let at = |t: &str| {
            let g = gantt(&format!("gantt\n{t}")).unwrap_or_else(|| panic!("{t}"));
            let end = g.tasks.last().unwrap().to;
            (g.date(0.0, true), g.date(end, true))
        };
        let is = |t: &str, a: &str, b: &str| assert_eq!(at(t), (a.to_string(), b.to_string()), "{t}");
        is("A : 2028-02-28, 2d", "28 feb 00:00", "1 mar 00:00");
        is("A : 2026-01-31, 1M", "31 ene 00:00", "28 feb 00:00");
        is("A : 2028-01-01, 1y", "1 ene 2028 00:00", "1 ene 2029 00:00");
        is("A : a, 2026-12-28, 1w\nB : after a, 1d", "28 dic 00:00", "5 ene 00:00");
        // Las horas no se quedan un segundo cortas.
        let g = gantt("gantt\ndateFormat YYYY-MM-DD HH:mm\nA : 2026-12-01 09:00, 1h\nB : 1h\nC : 20m\nD : 20m\nE : 20m").unwrap();
        let ends: Vec<_> = g.tasks.iter().map(|t| g.date(t.to, true)).collect();
        assert_eq!(ends, ["1 dic 10:00", "1 dic 11:00", "1 dic 11:20", "1 dic 11:40", "1 dic 12:00"]);
        for h in 0..48 {
            assert!(g.date((0..h).map(|_| 1.0 / 24.0).sum(), true).ends_with(":00"), "{h}");
        }
    }

    #[test]
    fn una_tarta_y_una_secuencia_no_cambian_sus_numeros() {
        let p = pie("pie\n\"a\" : 42.75\n\"b\" : 1234567\n\"c\" : 0.00004\n\"d\" : 1.234").unwrap();
        assert_eq!(p.series[0].values, [Some(42.75), Some(1234567.0), Some(0.00004), Some(1.234)]);
        assert_eq!(sequence("sequenceDiagram\nautonumber 10 5\nA->>B: x").map(|s| s.numbered), Some(Some((10, 5))));
        assert_eq!(sequence("sequenceDiagram\nautonumber\nA->>B: x").map(|s| s.numbered), Some(Some((1, 1))));
        assert_eq!(sequence("sequenceDiagram\nautonumber off\nA->>B: x").map(|s| s.numbered), Some(None));
    }

    /// Cada clase de diagrama en tres anchos: los textos caben (o el dibujo se desplaza) y nada tarda.
    #[test]
    fn se_colocan_en_cualquier_ancho() {
        let deep: String = (1..MAX_LINES).map(|n| format!("{}n{n}\n", " ".repeat(n))).collect();
        let long: String = (0..MAX_LINES - 1).map(|n| format!("A->>B: mensaje {n}\n")).collect();
        let opens = "loop x\n".repeat(60) + "A->>B: y\n" + &"end\n".repeat(60);
        for t in [
            "sequenceDiagram\nparticipant A as Un nombre bastante largo\nA->>B: un mensaje que ocupa más de una línea cuando el panel es estrecho\nB->>B: piensa\nNote left of A: nota\nNote right of B: otra nota".to_string(),
            format!("sequenceDiagram\n{long}"),
            format!("sequenceDiagram\n{opens}"),
            format!("mindmap\n{deep}"),
            "gantt\nsection Uno\nUna tarea con un nombre muy largo que no cabe : 2026-12-01, 30d\nOtra : 100000h\nUn instante : 0d".into(),
            "stateDiagram-v2\n[*] --> A\nA --> A: otra vez\nA --> [*]".into(),
            "classDiagram\nclass A {\n +un_metodo_con_un_nombre_larguisimo(parametro: String, otro: usize) Result\n}\nA <|-- B".into(),
        ] {
            for width in [220.0, 420.0, 1000.0] {
                let ctx = egui::Context::default();
                let start = std::time::Instant::now();
                let texts = frame(&ctx, width, vec![], |ui| {
                    let d = draw(ui, &t, width, 12.0).unwrap_or_else(|| panic!("{t}"));
                    d.show(ui, egui::Id::unique("d"), &Default::default(), None, egui::Color32::BLACK);
                });
                assert!(!texts.is_empty() && start.elapsed() < std::time::Duration::from_secs(4), "{width} {:?}: {t}", start.elapsed());
            }
        }
        // Lo absurdo no se coloca.
        for t in [format!("mindmap\n{}", (0..100_000).map(|n| format!("{}n\n", " ".repeat(n % 7 + 1))).collect::<String>()), format!("classDiagram\n{}", "A <|-- B\n".repeat(100_000)), format!("sequenceDiagram\n{}", "A->>B: x\n".repeat(100_000))] {
            let start = std::time::Instant::now();
            let ctx = egui::Context::default();
            frame(&ctx, 400.0, vec![], |ui| assert!(crate::figure::cached(ui, egui::Id::unique("x"), "mermaid", &t, &[], 12.0).is_none()));
            assert!(start.elapsed() < std::time::Duration::from_secs(1));
        }
    }
}
