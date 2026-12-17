//! Selección rápida por teclado (`Ctrl+Shift+Q`): etiquetas de una o dos letras sobre lo que se ve en el panel con
//! foco y que suele hacer falta copiar: URLs, rutas que existen, hashes de git, ARNs de AWS, IDs de AWS (`i-…`,
//! `sg-…`), grupos de destino (`tg/…`), direcciones IP y UUIDs. Teclear la etiqueta copia el texto; con mayúscula, lo
//! pega en el panel. Sin egui: `app.rs` pinta las etiquetas encima de la rejilla y le pasa las teclas.

use crate::layout::PaneId;
use crate::links;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;

/// Letras de las etiquetas, primero las de la fila central del teclado.
const ALPHABET: &str = "asdfghjklqwertyuiopzxcvbnm";

/// Un texto de la pantalla con su etiqueta: fila, primera y última columna (incluida).
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub row: u16,
    pub first: u16,
    pub last: u16,
    pub text: String,
    pub label: String,
}

/// Selección rápida abierta sobre `pane`. `typed`: lo tecleado de una etiqueta de dos letras.
// ponytail: las etiquetas se calculan al abrir y no siguen a la salida nueva; un texto partido entre dos filas no se
// reconoce. Si molesta, recalcular con cada `Wakeup` y unir las filas con `WRAPLINE`.
pub struct QuickSelect {
    pub pane: PaneId,
    pub hints: Vec<Hint>,
    pub typed: String,
}

#[derive(Debug, PartialEq)]
pub enum Step {
    /// La letra empieza una etiqueta de dos: falta la segunda.
    Wait,
    /// Etiqueta completa: copiar `text` o, si alguna letra iba en mayúscula, pegarlo.
    Pick { text: String, paste: bool },
    /// Ninguna etiqueta empieza así: la letra no cuenta.
    Miss,
}

impl QuickSelect {
    /// `found`: fila, primera y última columna y texto de cada resultado. La etiqueta más corta de teclear va al de
    /// más abajo (el más cerca del prompt). Más de 26 × 26 resultados no llevan etiqueta.
    pub fn new(pane: PaneId, mut found: Vec<(u16, u16, u16, String)>) -> QuickSelect {
        found.sort_by_key(|f| (std::cmp::Reverse(f.0), f.1));
        found.truncate(ALPHABET.len().pow(2));
        let hints = labels(found.len())
            .into_iter()
            .zip(found)
            .map(|(label, (row, first, last, text))| Hint { row, first, last, text, label })
            .collect();
        QuickSelect { pane, hints, typed: String::new() }
    }

    /// Una letra tecleada.
    pub fn press(&mut self, c: char) -> Step {
        self.typed.push(c);
        let typed = self.typed.to_lowercase();
        if let Some(h) = self.hints.iter().find(|h| h.label == typed) {
            return Step::Pick { text: h.text.clone(), paste: self.typed.chars().any(char::is_uppercase) };
        }
        if self.hints.iter().any(|h| h.label.starts_with(&typed)) {
            return Step::Wait;
        }
        self.typed.pop();
        Step::Miss
    }

    /// Las etiquetas que aún se pueden teclear con lo ya tecleado.
    pub fn visible(&self) -> impl Iterator<Item = &Hint> {
        let typed = self.typed.to_lowercase();
        self.hints.iter().filter(move |h| h.label.starts_with(&typed))
    }
}

/// `n` etiquetas sin que ninguna empiece por otra: una letra si caben, si no dos.
pub fn labels(n: usize) -> Vec<String> {
    let letters: Vec<char> = ALPHABET.chars().collect();
    if n <= letters.len() {
        return letters[..n].iter().map(char::to_string).collect();
    }
    letters.iter().flat_map(|a| letters.iter().map(move |b| format!("{a}{b}"))).take(n).collect()
}

/// Lo que se puede seleccionar en una fila: primera y última columna y texto. `cells` como en `links::find` (columna,
/// carácter y si ocupa dos). URLs y rutas que existen salen de `links::find`; el resto, de las palabras de la fila.
pub fn find(cells: &[(u16, char, bool)], cwd: &Path, home: &Path) -> Vec<(u16, u16, String)> {
    // Texto de la fila con la columna de cada carácter y la última que ocupa; las columnas que faltan son espacios.
    let mut text: Vec<(char, u16, u16)> = Vec::with_capacity(cells.len());
    let mut next = 0;
    for &(col, ch, wide) in cells {
        if col > next {
            text.push((' ', next, next));
        }
        let last = col + wide as u16;
        text.push((ch, col, last));
        next = last + 1;
    }
    let chars: Vec<char> = text.iter().map(|t| t.0).collect();
    let slice = |first: u16, last: u16| text.iter().filter(|t| t.1 >= first && t.2 <= last).map(|t| t.0).collect::<String>();
    let mut out: Vec<(u16, u16, String)> = links::find(cells, cwd, home).into_iter().map(|l| (l.first, l.last, slice(l.first, l.last))).collect();
    for (a, b) in words(&chars) {
        let (first, last) = (text[a].1, text[b - 1].2);
        let word: String = chars[a..b].iter().collect();
        if !out.iter().any(|o| o.0 <= last && first <= o.1) && is_match(&word) {
            out.push((first, last, word));
        }
    }
    out.sort_by_key(|o| o.0);
    out
}

/// Palabras de la fila (índices de `chars`): separadas por espacios y delimitadores, sin la puntuación final.
fn words(chars: &[char]) -> Vec<(usize, usize)> {
    let sep = |c: char| c.is_whitespace() || "()[]{}<>\"'`«»,;|=".contains(c);
    let mut out = vec![];
    let mut i = 0;
    while i < chars.len() {
        if sep(chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !sep(chars[i]) {
            i += 1;
        }
        let mut end = i;
        while end > start && ".:!?".contains(chars[end - 1]) {
            end -= 1;
        }
        if end > start {
            out.push((start, end));
        }
    }
    out
}

/// Si la palabra es un ARN, un UUID, un ID de AWS, un grupo de destino, una IP o un hash de git.
pub fn is_match(w: &str) -> bool {
    is_arn(w) || is_uuid(w) || is_aws_id(w) || w.strip_prefix("tg/").is_some_and(|r| !r.is_empty()) || is_ip(w) || is_hash(w)
}

/// Cifras y `a`–`f` en minúscula, como escribe git.
fn is_lower_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Hash de git, corto o entero: 7 a 40 cifras hexadecimales con alguna cifra y alguna letra (un número o una
/// palabra como `defaced` no cuentan).
fn is_hash(w: &str) -> bool {
    (7..=40).contains(&w.len()) && is_lower_hex(w) && w.bytes().any(|b| b.is_ascii_digit()) && w.bytes().any(|b| b.is_ascii_alphabetic())
}

/// `8-4-4-4-12` cifras hexadecimales.
fn is_uuid(w: &str) -> bool {
    w.split('-').map(str::len).eq([8, 4, 4, 4, 12]) && w.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
}

/// `arn:<partición>:<servicio>:<región>:<cuenta>:<recurso>`.
fn is_arn(w: &str) -> bool {
    w.starts_with("arn:") && w.matches(':').count() >= 5
}

/// `i-0abc…`, `sg-…`, `vpc-…`, `subnet-…`: un prefijo en minúscula y 8 o 17 cifras hexadecimales.
fn is_aws_id(w: &str) -> bool {
    let Some((prefix, id)) = w.split_once('-') else { return false };
    (1..=8).contains(&prefix.len()) && prefix.bytes().all(|b| b.is_ascii_lowercase()) && matches!(id.len(), 8 | 17) && is_lower_hex(id)
}

/// IPv4 (con `/máscara` o `:puerto`) o IPv6.
fn is_ip(w: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let w = w.split_once('/').filter(|(_, mask)| digits(mask)).map_or(w, |(ip, _)| ip);
    let v4 = |s: &str| s.parse::<Ipv4Addr>().is_ok();
    v4(w)
        || w.rsplit_once(':').is_some_and(|(ip, port)| v4(ip) && digits(port))
        || (w.len() > 2 && w.contains(':') && w.parse::<Ipv6Addr>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(s: &str) -> Vec<(u16, char, bool)> {
        s.chars().enumerate().map(|(i, c)| (i as u16, c, false)).collect()
    }

    fn texts(s: &str) -> Vec<String> {
        let dir = std::env::temp_dir();
        find(&cells(s), &dir, &dir).into_iter().map(|f| f.2).collect()
    }

    #[test]
    fn reconoce_cada_tipo() {
        for w in [
            "3f2a9c1",
            "e83c5163316f89bfbde7d9ab23ca2e25604af290",
            "550e8400-e29b-41d4-a716-446655440000",
            "arn:aws:iam::123456789012:role/Admin",
            "arn:aws:elasticloadbalancing:eu-west-1:123456789012:targetgroup/web/0123456789abcdef",
            "i-0abc1234def567890",
            "i-1a2b3c4d",
            "sg-0123456789abcdef0",
            "subnet-0a1b2c3d",
            "tg/web/abc123",
            "10.0.0.12",
            "10.0.0.0/16",
            "127.0.0.1:8080",
            "fe80::1",
            "2001:db8::ff00:42:8329",
        ] {
            assert!(is_match(w), "{w}");
        }
        for w in ["defaced", "1234567", "abc", "hola", "12:30:45", "::", "v1.2.3", "300.1.1.1", "build-1234", "i-", "tg/", "arn:aws:s3", "Deadbeef1"] {
            assert!(!is_match(w), "{w}");
        }
    }

    #[test]
    fn busca_en_una_fila() {
        assert_eq!(
            texts("commit 3f2a9c1e (HEAD), sg=sg-0123456789abcdef0; ip 10.0.0.12."),
            ["3f2a9c1e", "sg-0123456789abcdef0", "10.0.0.12"]
        );
        // Una URL entera, aunque lleve `=` y `,`; sin la puntuación final.
        assert_eq!(texts("ver https://x.com/a?b=c,d&e=1. y ya"), ["https://x.com/a?b=c,d&e=1"]);
        // Las rutas solo si existen.
        let dir = std::env::temp_dir();
        let file = dir.join(format!("arusty-qs-{}.txt", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let row = format!("ver {} y /no/existe.txt", file.display());
        assert_eq!(texts(&row), [file.display().to_string()]);
        std::fs::remove_file(file).unwrap();
        // Columnas con huecos y caracteres anchos: el tramo cubre las columnas de verdad.
        let row = [(0, '漢', true), (2, ' ', false), (4, 'a', false), (5, 'b', false), (6, 'c', false), (7, '1', false), (8, '2', false), (9, '3', false), (10, '4', false)];
        assert_eq!(find(&row, &dir, &dir), [(4, 10, "abc1234".to_string())]);
    }

    #[test]
    fn etiquetas_sin_prefijos_comunes() {
        assert_eq!(labels(3), ["a", "s", "d"]);
        assert_eq!(labels(26).len(), 26);
        let two = labels(27);
        assert_eq!(two.len(), 27);
        assert!(two.iter().all(|l| l.len() == 2));
        assert_eq!(&two[..2], ["aa", "as"]);
    }

    #[test]
    fn teclear_la_etiqueta_copia_y_con_mayuscula_pega() {
        let found = vec![(0, 0, 6, "3f2a9c1".to_string()), (5, 2, 10, "10.0.0.12".to_string()), (5, 0, 1, "x".to_string())];
        let mut q = QuickSelect::new(1, found);
        // El de más abajo y más a la izquierda lleva la primera etiqueta.
        assert_eq!(q.hints.iter().map(|h| (h.label.as_str(), h.text.as_str())).collect::<Vec<_>>(), [("a", "x"), ("s", "10.0.0.12"), ("d", "3f2a9c1")]);
        assert_eq!(q.press('s'), Step::Pick { text: "10.0.0.12".into(), paste: false });
        let mut q = QuickSelect::new(1, vec![(0, 0, 6, "3f2a9c1".to_string())]);
        assert_eq!(q.press('z'), Step::Miss);
        assert_eq!(q.typed, "", "una letra sin etiqueta no cuenta");
        assert_eq!(q.press('A'), Step::Pick { text: "3f2a9c1".into(), paste: true });

        let many: Vec<_> = (0..30).map(|i| (i as u16, 0, 6, format!("t{i}"))).collect();
        let mut q = QuickSelect::new(1, many);
        assert_eq!(q.press('a'), Step::Wait);
        assert_eq!(q.visible().count(), 26);
        assert_eq!(q.press('S'), Step::Pick { text: "t28".into(), paste: true }, "aa es la fila 29, as la 28");
    }
}
