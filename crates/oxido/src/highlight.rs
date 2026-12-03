//! Resaltado de sintaxis del visor con syntect (solo el analizador, sin sus temas):
//! cada tramo de una línea recibe un `Tok` y `color` lo traduce a un color ANSI del tema.
// El panel del visor (tarea 6) todavía no usa este módulo.
#![allow(dead_code)]

use std::ops::Range;
use std::path::Path;

use egui::Color32;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use crate::config::Theme;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tok {
    Plain,
    Keyword,
    String,
    Comment,
    Number,
    Type,
    Function,
    Punct,
}

pub struct Highlighter {
    set: SyntaxSet,
}

impl Highlighter {
    /// Carga las sintaxis incluidas en syntect. Es caro: se llama en un hilo.
    pub fn load() -> Highlighter {
        Highlighter { set: SyntaxSet::load_defaults_newlines() }
    }

    /// Tramos (rango de bytes dentro de la línea, sin el salto de línea) de cada línea de `text`.
    /// La sintaxis sale de la extensión de `path` o, si no, de la primera línea (`#!`).
    /// Sin sintaxis, cada línea no vacía es un solo tramo `Plain`.
    pub fn lines(&self, text: &str, path: &Path) -> Vec<Vec<(Range<usize>, Tok)>> {
        let Some(syntax) = self.syntax(text, path) else {
            return text.lines().map(|l| if l.is_empty() { vec![] } else { vec![(0..l.len(), Tok::Plain)] }).collect();
        };
        let mut state = ParseState::new(syntax);
        let mut stack = ScopeStack::new();
        let mut out = Vec::new();
        for line in LinesWithEndings::from(text) {
            let len = line.trim_end_matches(['\n', '\r']).len();
            let mut spans: Vec<(Range<usize>, Tok)> = Vec::new();
            let Ok(ops) = state.parse_line(line, &self.set) else {
                out.push(if len == 0 { vec![] } else { vec![(0..len, Tok::Plain)] });
                continue;
            };
            let mut start = 0;
            let mut tok = stack_tok(&stack);
            // Cada operación cambia la pila a partir de su posición: el tramo anterior usa la pila de antes.
            for (pos, op) in ops.into_iter().chain(std::iter::once((line.len(), syntect::parsing::ScopeStackOp::Noop))) {
                let end = pos.min(len);
                if end > start {
                    match spans.last_mut() {
                        Some((r, t)) if *t == tok => r.end = end,
                        _ => spans.push((start..end, tok)),
                    }
                    start = end;
                }
                let _ = stack.apply(&op);
                tok = stack_tok(&stack);
            }
            out.push(spans);
        }
        out
    }

    fn syntax(&self, text: &str, path: &Path) -> Option<&SyntaxReference> {
        let by_ext = path.extension().and_then(|e| e.to_str()).and_then(|e| self.set.find_syntax_by_extension(e));
        by_ext.or_else(|| self.set.find_syntax_by_first_line(text.lines().next().unwrap_or("")))
    }
}

/// Categoría de la pila: el ámbito más interno con categoría. La puntuación solo cuenta si no hay
/// otra categoría, para que el `//` de un comentario siga siendo `Comment`.
fn stack_tok(stack: &ScopeStack) -> Tok {
    let mut punct = false;
    for scope in stack.as_slice().iter().rev() {
        match tok_of(&scope_name(scope)) {
            Tok::Plain => {}
            Tok::Punct => punct = true,
            t => return t,
        }
    }
    if punct { Tok::Punct } else { Tok::Plain }
}

fn scope_name(scope: &Scope) -> String {
    scope.build_string()
}

/// Categoría de un ámbito de syntect (`comment.line.rust`, `keyword.control`…).
pub fn tok_of(scope: &str) -> Tok {
    const TABLA: [(&str, Tok); 11] = [
        ("comment", Tok::Comment),
        ("string", Tok::String),
        ("constant.numeric", Tok::Number),
        ("keyword", Tok::Keyword),
        ("storage", Tok::Keyword),
        ("entity.name.type", Tok::Type),
        ("support.type", Tok::Type),
        ("entity.name.function", Tok::Function),
        ("support.function", Tok::Function),
        ("punctuation", Tok::Punct),
        ("", Tok::Plain),
    ];
    TABLA
        .iter()
        .find(|(prefijo, _)| scope == *prefijo || scope.strip_prefix(prefijo).is_some_and(|r| r.starts_with('.')))
        .map_or(Tok::Plain, |(_, t)| *t)
}

pub fn color(tok: Tok, theme: &Theme) -> Color32 {
    let c = match tok {
        Tok::Keyword => theme.ansi[5],
        Tok::String => theme.ansi[2],
        Tok::Comment => theme.ansi[8],
        Tok::Number => theme.ansi[3],
        Tok::Type => theme.ansi[6],
        Tok::Function => theme.ansi[4],
        Tok::Punct | Tok::Plain => theme.foreground,
    };
    Color32::from_rgb(c[0], c[1], c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resalta_rust() {
        let l = Highlighter::load().lines("fn main() { // hola\n}", Path::new("x.rs"));
        assert_eq!(l.len(), 2);
        assert!(l[0].contains(&(0..2, Tok::Keyword)), "{:?}", l[0]);
        assert!(l[0].contains(&(12..19, Tok::Comment)), "{:?}", l[0]);
    }

    #[test]
    fn fichero_desconocido_es_plano() {
        let l = Highlighter::load().lines("fn main() {}\n\nx", Path::new("x.zzz"));
        assert_eq!(l, vec![vec![(0..12, Tok::Plain)], vec![], vec![(0..1, Tok::Plain)]]);
    }

    #[test]
    fn shebang_elige_sintaxis() {
        let l = Highlighter::load().lines("#!/bin/sh\necho 1 # x", Path::new("script"));
        assert!(l[1].iter().any(|(_, t)| *t == Tok::Comment), "{:?}", l[1]);
    }

    #[test]
    fn tok_de_ambitos() {
        for (scope, esperado) in [
            ("comment.line.double-slash.rust", Tok::Comment),
            ("string.quoted.double", Tok::String),
            ("constant.numeric.integer", Tok::Number),
            ("storage.type.function", Tok::Keyword),
            ("entity.name.function.rust", Tok::Function),
            ("source.rust", Tok::Plain),
        ] {
            assert_eq!(tok_of(scope), esperado, "{scope}");
        }
    }
}
