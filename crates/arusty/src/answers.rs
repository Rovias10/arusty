//! Contestar por puntos: qué puntos numerados de una respuesta son preguntas y cómo se escribe cada contestación en el cuadro
//! del chat (`1: sí · 2: no · 3: …`). Sin egui: los botones los pinta `conversation_view`.

use crate::markdown::{Block, Span};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Yes,
    No,
    /// «Otra cosa»: el usuario escribe su contestación.
    Other,
}

/// Entre dos contestaciones.
const SEP: &str = " · ";

/// Los puntos numerados que acaban en «?»: su número y el bloque que lleva la pregunta. Vacío si hay menos de dos. Con
/// varias listas, los de la última que tenga dos: dos puntos «1» no se podrían distinguir en la contestación.
pub fn questions(blocks: &[Block]) -> Vec<(usize, u64)> {
    let asks = |spans: &[Span]| {
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        text.trim_end().trim_end_matches([')', '»', '"', '”', '*']).ends_with('?')
    };
    let mut lists: Vec<Vec<(usize, u64)>> = vec![];
    let mut point = 0;
    for (b, block) in blocks.iter().enumerate() {
        let Block::Item { depth: 0, marker, spans } = block else { continue };
        if !marker.is_empty() {
            let Some(n) = marker.strip_suffix('.').and_then(|n| n.parse().ok()) else {
                point = 0;
                continue;
            };
            if n <= point || lists.is_empty() {
                lists.push(vec![]);
            }
            point = n;
        }
        // Un punto de varios párrafos sigue en bloques sin número: vale el último que pregunta.
        if point > 0 && asks(spans) && let Some(list) = lists.last_mut() {
            list.retain(|q| q.1 != point);
            list.push((b, point));
        }
    }
    lists.into_iter().rev().find(|l| l.len() > 1).unwrap_or_default()
}

/// `n: …` al principio de `s`: el número y lo que sigue.
fn point(s: &str) -> Option<(u64, &str)> {
    let (n, rest) = s.split_once(':')?;
    let n = n.parse().ok()?;
    (rest.is_empty() || rest.starts_with(' ')).then(|| (n, rest.strip_prefix(' ').unwrap_or(rest)))
}

/// Una contestación del cuadro: lo que la separa de la anterior (`SEP`, o un salto si el usuario las escribió por líneas), su
/// número y su texto.
struct Given {
    sep: &'static str,
    n: u64,
    text: String,
}

/// Las contestaciones que ya hay en el cuadro y dónde empiezan: desde la primera línea con la forma `n: …`. Lo que hay antes
/// lo ha escrito el usuario y no se toca.
fn read(input: &str) -> (usize, Vec<Given>) {
    let mut at = 0;
    let mut out: Vec<Given> = vec![];
    for line in input.split_inclusive('\n') {
        if out.is_empty() && point(line).is_none() {
            at += line.len();
            continue;
        }
        for (i, part) in line.trim_end_matches('\n').split(SEP).enumerate() {
            let sep = if i == 0 { "\n" } else { SEP };
            match (point(part), out.last_mut()) {
                (Some((n, text)), _) => out.push(Given { sep, n, text: text.to_string() }),
                // Un `·` o un salto dentro de lo que escribió el usuario.
                (None, Some(last)) => last.text += &format!("{sep}{part}"),
                (None, None) => {}
            }
        }
    }
    (at, out)
}

/// Lo que hay detrás de un «sí» o un «no»: `sí, pero…` da `Some("pero…")`, `sí`, `Some("")`, y con otra línea debajo, el salto y esa
/// línea. `None` si no empieza así.
fn after_yes_no(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("sí").or_else(|| text.strip_prefix("no"))?;
    if rest.trim().is_empty() {
        Some("")
    } else if rest.trim_start_matches(' ').starts_with('\n') {
        Some(rest.trim_start_matches(' '))
    } else {
        rest.strip_prefix(", ")
    }
}

/// Lo que dice el cuadro de cada punto con «sí», «no» u otra cosa, para marcar su botón.
pub fn given(input: &str) -> Vec<(u64, Answer)> {
    let kind = |t: &str| match after_yes_no(t) {
        Some(_) if t.starts_with("sí") => Answer::Yes,
        Some(_) => Answer::No,
        None => Answer::Other,
    };
    read(input).1.iter().map(|g| (g.n, kind(&g.text))).collect()
}

/// El cuadro del chat tras contestar al punto `n`, y el carácter donde queda el cursor. No borra nada de lo que escribió el
/// usuario: las contestaciones van en una línea nueva y un «sí» sobre `3: mejor cinco` da `3: sí, mejor cinco`.
pub fn answer(input: &str, n: u64, a: Answer) -> (String, usize) {
    let (at, mut all) = read(input);
    let k = match all.iter().position(|g| g.n == n) {
        Some(k) => k,
        None => {
            let k = all.iter().position(|g| g.n > n).unwrap_or(all.len());
            all.insert(k, Given { sep: SEP, n, text: String::new() });
            // La que era la primera pasa a ir detrás.
            if let Some(next) = all.get_mut(k + 1).filter(|_| k == 0) {
                next.sep = SEP;
            }
            k
        }
    };
    let own = after_yes_no(&all[k].text).unwrap_or(&all[k].text);
    let text = match a {
        Answer::Other => own.to_string(),
        Answer::Yes | Answer::No => {
            let word = if a == Answer::Yes { "sí" } else { "no" };
            match own {
                _ if own.trim().is_empty() => word.to_string(),
                _ if own.starts_with('\n') => format!("{word}{own}"),
                _ => format!("{word}, {own}"),
            }
        }
    };
    all[k].text = text;
    let mut out = input[..at].to_string();
    if !out.trim().is_empty() && !out.ends_with('\n') {
        out.push('\n');
    } else if out.trim().is_empty() {
        out.clear();
    }
    let mut cursor = 0;
    for (i, g) in all.iter().enumerate() {
        out += &format!("{}{}: ", if i > 0 { g.sep } else { "" }, g.n);
        if i == k {
            cursor = out.chars().count() + g.text.split('\n').next().unwrap_or_default().chars().count();
        }
        out += &g.text;
    }
    let end = out.chars().count();
    (out, if a == Answer::Other { cursor } else { end })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse;

    fn points(md: &str) -> Vec<u64> {
        questions(&parse(md)).into_iter().map(|q| q.1).collect()
    }

    #[test]
    fn puntos_que_preguntan() {
        assert_eq!(points("Tres:\n\n1. ¿Uno?\n2. ¿**Dos?**\n3. Esto no\n4. ¿Cuatro? \n"), [1, 2, 4]);
        assert!(points("1. ¿Uno?\n2. No pregunta\n").is_empty(), "un solo punto con pregunta");
        assert!(points("- ¿Uno?\n- ¿Dos?\n").is_empty(), "sin número");
        assert_eq!(points("1. **Título.** Texto.\n\n   ¿Lo hago?\n\n2. ¿Dos?\n   - detalle\n"), [1, 2], "la pregunta en su segundo párrafo");
        assert_eq!(points("1. ¿A?\n2. ¿B?\n\nY además\n\n1. ¿C?\n2. ¿D?\n3. ¿E?\n"), [1, 2, 3], "de dos listas, la última");
        assert_eq!(points("1. ¿A?\n2. ¿B?\n\nPasos\n\n1. Uno\n2. Dos\n"), [1, 2], "la última que pregunta");
    }

    #[test]
    fn contesta_en_orden_y_cambia_de_idea() {
        let (t, c) = answer("", 2, Answer::No);
        assert_eq!((t.as_str(), c), ("2: no", 5));
        let (t, _) = answer(&t, 1, Answer::Yes);
        assert_eq!(t, "1: sí · 2: no");
        let (t, c) = answer(&t, 3, Answer::Other);
        assert_eq!((t.as_str(), c), ("1: sí · 2: no · 3: ", 19));
        let (t, _) = answer(&t, 1, Answer::No);
        assert_eq!(t, "1: no · 2: no · 3: ");
        let (t, c) = answer(&t, 2, Answer::Other);
        assert_eq!((t.as_str(), c), ("1: no · 2:  · 3: ", 11), "el cursor, detrás de «2: »");
        assert_eq!(given(&t), [(1, Answer::No), (2, Answer::Other), (3, Answer::Other)]);
        assert_eq!(answer(&t, 2, Answer::Yes).0, "1: no · 2: sí · 3: ");
    }

    #[test]
    fn no_pisa_lo_escrito() {
        assert_eq!(answer("Antes de nada", 1, Answer::Yes).0, "Antes de nada\n1: sí");
        assert_eq!(answer("Antes de nada\n1: sí", 2, Answer::No).0, "Antes de nada\n1: sí · 2: no");
        let own = "1: sí · 3: mejor cinco · o seis\ny otra línea";
        assert_eq!(answer(own, 2, Answer::No).0, "1: sí · 2: no · 3: mejor cinco · o seis\ny otra línea");
        assert_eq!(answer("3: mejor cinco", 3, Answer::Yes).0, "3: sí, mejor cinco");
        assert_eq!(answer("3: sí, mejor cinco", 3, Answer::No).0, "3: no, mejor cinco");
        assert_eq!(answer("3: sí, mejor cinco", 3, Answer::Other), ("3: mejor cinco".to_string(), 14));
        assert_eq!(answer("nota: esto", 1, Answer::Yes).0, "nota: esto\n1: sí", "`nota:` no es un punto");
        assert!(given("hola").is_empty());
    }

    #[test]
    fn cambiar_de_idea_no_deja_una_contestacion_contradictoria() {
        assert_eq!(answer("1: sí · 2: no\nademás mira X", 2, Answer::Yes).0, "1: sí · 2: sí\nademás mira X");
        assert_eq!(answer("1: sí\n2: no", 2, Answer::Yes).0, "1: sí\n2: sí", "escritas a mano, una por línea");
        assert_eq!(answer("1: sí\n2: no", 1, Answer::No).0, "1: no\n2: no");
        assert_eq!(answer("1: a · 1: b", 1, Answer::Yes).0, "1: sí, a · 1: b", "un número repetido no se pierde");
        assert_eq!(given("1: sí\n2: no"), [(1, Answer::Yes), (2, Answer::No)]);
        let (t, c) = answer("1: no\nademás", 1, Answer::Other);
        assert_eq!((t.as_str(), c), ("1: \nademás", 3), "el cursor, en la línea del punto");
    }
}
