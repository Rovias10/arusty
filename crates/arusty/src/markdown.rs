//! Markdown a bloques para el visor: `parse` convierte el texto en `Vec<Block>` sin tocar la GPU
//! (se ejecuta en un hilo). El HTML en línea o en bloque se descarta.

use std::path::Path;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    /// `~~tachado~~`.
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Para(Vec<Span>),
    Item { depth: u8, marker: String, spans: Vec<Span> },
    Quote(Vec<Span>),
    Code { lang: String, text: String },
    Table { header: Vec<Vec<Span>>, rows: Vec<Vec<Vec<Span>>> },
    Rule,
}

/// Estado del recorrido: los eventos de pulldown-cmark llegan en orden y cada `End` cierra un bloque.
#[derive(Default)]
struct State {
    out: Vec<Block>,
    spans: Vec<Span>,
    bold: u32,
    italic: u32,
    strike: u32,
    link: Option<String>,
    /// Una entrada por lista abierta: `Some(n)` es el siguiente número de una lista ordenada.
    lists: Vec<Option<u64>>,
    /// Marcador del ítem abierto hasta que se emite su primer texto; los párrafos siguientes salen sin marcador.
    marker: Option<String>,
    quote: u32,
    code: Option<(String, String)>,
    image: Option<String>,
    /// Destino de la imagen que se está leyendo.
    image_url: Option<String>,
    header: Vec<Vec<Span>>,
    rows: Vec<Vec<Vec<Span>>>,
    row: Vec<Vec<Span>>,
}

impl State {
    fn text(&mut self, t: &str, code: bool) {
        if let Some(c) = &mut self.code {
            c.1.push_str(t);
        } else if let Some(alt) = &mut self.image {
            alt.push_str(t);
        } else {
            let span = Span {
                text: t.to_string(),
                bold: self.bold > 0,
                italic: self.italic > 0,
                strike: self.strike > 0,
                code,
                link: self.link.clone(),
            };
            match self.spans.last_mut() {
                // Une tramos contiguos con el mismo formato: `Text` llega partido en las entidades.
                Some(l) if (l.bold, l.italic, l.strike, l.code, &l.link) == (span.bold, span.italic, span.strike, span.code, &span.link) => {
                    l.text.push_str(t)
                }
                _ => self.spans.push(span),
            }
        }
    }

    /// Cierra el párrafo (o ítem, o cita) que se estaba acumulando.
    fn flush_text(&mut self) {
        let spans = std::mem::take(&mut self.spans);
        if !self.lists.is_empty() {
            if !spans.is_empty() || self.marker.is_some() {
                let marker = self.marker.take().unwrap_or_default();
                self.out.push(Block::Item { depth: (self.lists.len() - 1) as u8, marker, spans });
            }
        } else if !spans.is_empty() {
            self.out.push(if self.quote > 0 { Block::Quote(spans) } else { Block::Para(spans) });
        }
    }
}

pub fn parse(text: &str) -> Vec<Block> {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let mut st = State::default();
    for ev in Parser::new_ext(text, opts) {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Strong => st.bold += 1,
                Tag::Emphasis => st.italic += 1,
                Tag::Strikethrough => st.strike += 1,
                Tag::Link { dest_url, .. } => st.link = Some(dest_url.to_string()),
                Tag::Image { dest_url, .. } => {
                    st.image = Some(String::new());
                    st.image_url = Some(dest_url.to_string());
                }
                Tag::BlockQuote(_) => st.quote += 1,
                Tag::List(n) => {
                    st.flush_text(); // un ítem con texto y una lista dentro emite primero su texto
                    st.lists.push(n);
                }
                Tag::Item => {
                    st.marker = Some(match st.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "•".to_string(),
                    });
                }
                Tag::CodeBlock(kind) => {
                    st.flush_text(); // en un ítem ajustado, su texto sale antes que el código
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    st.code = Some((lang, String::new()));
                }
                Tag::Table(_) => st.flush_text(),
                Tag::TableRow => st.row.clear(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Strong => st.bold = st.bold.saturating_sub(1),
                TagEnd::Emphasis => st.italic = st.italic.saturating_sub(1),
                TagEnd::Strikethrough => st.strike = st.strike.saturating_sub(1),
                TagEnd::Link => st.link = None,
                TagEnd::Image => {
                    // El texto alternativo, con la ruta de la imagen como enlace: el chat pinta su miniatura.
                    let alt = st.image.take().unwrap_or_default();
                    let outer = std::mem::replace(&mut st.link, st.image_url.take());
                    st.text(&format!("[{alt}]"), false);
                    st.link = outer;
                }
                TagEnd::BlockQuote(_) => st.quote = st.quote.saturating_sub(1),
                TagEnd::List(_) => {
                    st.lists.pop();
                }
                TagEnd::Paragraph | TagEnd::Item => st.flush_text(),
                TagEnd::Heading(level) => {
                    let spans = std::mem::take(&mut st.spans);
                    st.out.push(Block::Heading(level as u8, spans));
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, text)) = st.code.take() {
                        st.out.push(Block::Code { lang, text });
                    }
                }
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut st.spans);
                    st.row.push(cell);
                }
                TagEnd::TableHead => st.header = std::mem::take(&mut st.row),
                TagEnd::TableRow => {
                    let row = std::mem::take(&mut st.row);
                    st.rows.push(row);
                }
                TagEnd::Table => {
                    let (header, rows) = (std::mem::take(&mut st.header), std::mem::take(&mut st.rows));
                    st.out.push(Block::Table { header, rows });
                }
                _ => {}
            },
            Event::Text(t) => st.text(&t, false),
            Event::Code(t) => st.text(&t, true),
            Event::SoftBreak => st.text(" ", false),
            Event::HardBreak => st.text("\n", false),
            Event::Rule => {
                st.flush_text();
                st.out.push(Block::Rule);
            }
            // `<br>` en línea es un salto que se ve como espacio; el resto del HTML se descarta.
            Event::InlineHtml(h) if h.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("<br")) => st.text(" ", false),
            Event::TaskListMarker(done) => st.marker = Some(if done { "☑" } else { "☐" }.to_string()),
            // HTML (en bloque o en línea), notas y fórmulas: se descartan.
            _ => {}
        }
    }
    st.out
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn una_imagen_es_un_enlace_a_su_ruta() {
        let blocks = parse("mira ![captura](/tmp/a.png)");
        let Block::Para(spans) = &blocks[0] else { panic!("{blocks:?}") };
        let img = spans.iter().find(|s| s.text == "[captura]").expect("el texto alternativo");
        assert_eq!(img.link.as_deref(), Some("/tmp/a.png"));
    }

    fn plain(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn titulos_y_parrafos() {
        let b = parse("# Uno\n\nhola\nmundo\n\n## Dos\n\n---\n");
        assert_eq!(b.len(), 4);
        assert!(matches!(&b[0], Block::Heading(1, s) if plain(s) == "Uno"));
        assert!(matches!(&b[1], Block::Para(s) if plain(s) == "hola mundo"));
        assert!(matches!(&b[2], Block::Heading(2, s) if plain(s) == "Dos"));
        assert_eq!(b[3], Block::Rule);
    }

    #[test]
    fn listas_anidadas_y_tareas() {
        let b = parse("- [ ] a\n  - [x] b\n");
        assert_eq!(b.len(), 2);
        assert!(matches!(&b[0], Block::Item { depth: 0, marker, spans } if marker == "☐" && plain(spans) == "a"));
        assert!(matches!(&b[1], Block::Item { depth: 1, marker, spans } if marker == "☑" && plain(spans) == "b"));
        let b = parse("1. x\n2. y\n\n- z\n");
        assert!(matches!(&b[0], Block::Item { marker, .. } if marker == "1."));
        assert!(matches!(&b[1], Block::Item { marker, .. } if marker == "2."));
        assert!(matches!(&b[2], Block::Item { marker, .. } if marker == "•"));
    }

    #[test]
    fn tabla() {
        let b = parse("| a | **b** |\n|---|---|\n| 1 | `2` |\n");
        let Block::Table { header, rows } = &b[0] else { panic!("{b:?}") };
        assert_eq!(header.len(), 2);
        assert!(header[1][0].bold);
        assert_eq!(rows.len(), 1);
        assert_eq!(plain(&rows[0][0]), "1");
        assert!(rows[0][1][0].code);
    }

    #[test]
    fn codigo_con_lenguaje() {
        let b = parse("```rust\nfn main() {}\n```\n\n    sangrado\n");
        assert_eq!(b[0], Block::Code { lang: "rust".into(), text: "fn main() {}\n".into() });
        assert_eq!(b[1], Block::Code { lang: String::new(), text: "sangrado\n".into() });
    }

    #[test]
    fn enlace_y_negrita() {
        let b = parse("**a** [b](https://x)");
        let Block::Para(s) = &b[0] else { panic!() };
        assert!(s[0].bold && s[0].text == "a");
        assert_eq!(s.last().unwrap().link.as_deref(), Some("https://x"));
        assert!(!s.last().unwrap().bold);
    }

    #[test]
    fn citas_imagenes_y_html() {
        let b = parse("> cita *uno*\n\n![logo](a.png) <b>x</b>\n");
        assert!(matches!(&b[0], Block::Quote(s) if plain(s) == "cita uno" && s[1].italic));
        assert!(matches!(&b[1], Block::Para(s) if plain(s) == "[logo] x"));
    }

    #[test]
    fn documento_largo_sin_panico() {
        let t = "# Plan\n\n> **Para agentes:** paso a paso.\n\n## Tarea 1\n\n- [ ] **Paso 1:** test\n\n  ```rust\n  fn f() {}\n  ```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n1. uno\n   - dos\n\n---\n\n<details>x</details>\n".repeat(50);
        let b = parse(&t);
        assert!(matches!(b.first(), Some(Block::Heading(1, _))));
    }

    #[test]
    fn codigo_dentro_de_item_ajustado() {
        let b = parse("- texto
  ```rust
  let x;
  ```
- solo

  ```
  y
  ```
");
        assert_eq!(b.len(), 4, "{b:?}");
        assert!(matches!(&b[0], Block::Item { marker, spans, .. } if marker == "•" && plain(spans) == "texto"));
        assert!(matches!(&b[1], Block::Code { lang, .. } if lang == "rust"));
        assert!(matches!(&b[2], Block::Item { spans, .. } if plain(spans) == "solo"));
        assert!(matches!(&b[3], Block::Code { .. }));
        assert_eq!(b.iter().filter(|x| matches!(x, Block::Item { spans, .. } if spans.is_empty())).count(), 0);
        // Un ítem que solo contiene código: viñeta vacía y después el código, sin un segundo ítem.
        let b = parse("- ```
  y
  ```
");
        assert!(matches!(&b[0], Block::Item { marker, spans, .. } if marker == "•" && spans.is_empty()));
        assert!(matches!(&b[1], Block::Code { .. }));
        assert_eq!(b.len(), 2, "{b:?}");
    }

    #[test]
    fn salto_duro() {
        let b = parse("a  
b
");
        assert!(matches!(&b[0], Block::Para(s) if plain(s) == "a\nb"));
    }

    #[test]
    fn lista_ordenada_desde_3() {
        let b = parse("3. a\n4. b\n");
        assert!(matches!(&b[0], Block::Item { marker, .. } if marker == "3."));
        assert!(matches!(&b[1], Block::Item { marker, .. } if marker == "4."));
    }

    #[test]
    fn enlace_en_celda_de_tabla() {
        let b = parse("| a |\n|---|\n| [x](https://y) |\n");
        let Block::Table { rows, .. } = &b[0] else { panic!("{b:?}") };
        assert_eq!(rows[0][0][0].link.as_deref(), Some("https://y"));
    }

    #[test]
    fn extension() {
        assert!(is_markdown(Path::new("a/B.MD")) && is_markdown(Path::new("x.markdown")));
        assert!(!is_markdown(Path::new("x.rs")));
    }

    #[test]
    fn tachado_y_br() {
        let b = parse("a ~~b~~ c<br>d\n");
        let Block::Para(s) = &b[0] else { panic!("{b:?}") };
        assert_eq!(plain(s), "a b c d");
        assert!(s.iter().any(|x| x.text == "b" && x.strike), "{s:?}");
        assert!(s.iter().all(|x| x.strike == (x.text == "b")), "{s:?}");
        let b = parse("x<BR/>y <span>z</span>\n");
        assert!(matches!(&b[0], Block::Para(s) if plain(s) == "x y z"), "{b:?}");
    }
}
