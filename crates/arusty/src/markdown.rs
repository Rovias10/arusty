//! Markdown a bloques para el visor: `parse` convierte el texto en `Vec<Block>` sin tocar la GPU
//! (se ejecuta en un hilo). Del HTML solo se leen los `<details>` con su `<summary>`; el resto se descarta.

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
    /// Un `arbol` con el enlace de cada fichero que existe (`blocks::tree_links`): lo pone el chat, que sabe la carpeta.
    Tree { text: String, files: Vec<Option<String>> },
    /// Uno de los que solo salen en el chat: lo pone él (`conversation_view::link_paths`).
    Chat(InChat),
    /// `> [!NOTE]` y los suyos: lo que sigue en su misma línea y lo de dentro.
    Notice { kind: Notice, title: Vec<Span>, blocks: Vec<Block> },
    /// `<details>`: el título de su `<summary>` y lo de dentro, que se pinta plegado.
    Details { summary: Vec<Span>, blocks: Vec<Block> },
    Rule,
}

/// Los bloques que necesitan algo del chat: su carpeta, sus imágenes o el navegador. En los demás sitios son código.
#[derive(Debug, Clone, PartialEq)]
pub enum InChat {
    /// `html` o `svg`. `runs`: se ve vivo sin pedirlo; si no, es código con un botón.
    Mockup { text: String, svg: bool, runs: bool },
    /// `at_ms`: cuándo se escribió el mensaje.
    Tour { text: String, at_ms: u64 },
    /// `shown`: las imágenes que había en la conversación.
    Marks { text: String, cwd: std::path::PathBuf, shown: Vec<std::path::PathBuf> },
}

impl InChat {
    pub fn text(&self) -> &str {
        match self {
            InChat::Mockup { text, .. } | InChat::Tour { text, .. } | InChat::Marks { text, .. } => text,
        }
    }

    pub fn lang(&self) -> &'static str {
        match self {
            InChat::Mockup { svg: false, .. } => "html",
            InChat::Mockup { .. } => "svg",
            InChat::Tour { .. } => "recorrido",
            InChat::Marks { .. } => "marcas",
        }
    }
}

/// Las cinco clases de aviso de GitHub.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Notice {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

/// La clase de `[!…]`, también en español y con los nombres que usan otros programas.
fn notice(word: &str) -> Option<Notice> {
    Some(match word.trim().to_lowercase().as_str() {
        "note" | "nota" | "info" => Notice::Note,
        "tip" | "consejo" | "truco" | "hint" | "success" => Notice::Tip,
        "important" | "importante" => Notice::Important,
        "warning" | "aviso" | "atención" | "atencion" | "cuidado" | "ojo" => Notice::Warning,
        "caution" | "peligro" | "danger" | "error" => Notice::Caution,
        _ => return None,
    })
}

/// `<details>` y avisos unos dentro de otros. Los de más adentro no abren nivel: analizarlos, pintarlos y soltarlos es recursivo, y un
/// texto con miles desbordaría la pila.
const MAX_DETAILS: usize = 16;

/// Lo que rodea a un `<details>` o a un aviso abierto: se repone al cerrarlo.
struct Outer {
    /// Es un aviso: su clase y a qué profundidad de citas se abrió.
    notice: Option<(Notice, u32)>,
    out: Vec<Block>,
    summary: Vec<Span>,
    lists: usize,
    quote: u32,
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
    table: bool,
    /// Se acaba de abrir una cita: su primera línea puede ser `[!NOTE]`.
    quote_start: bool,
    /// Los `<details>` y los avisos abiertos, del de fuera al de dentro.
    details: Vec<Outer>,
    /// Los abiertos por encima de `MAX_DETAILS`: sus cierres también se saltan.
    skipped: usize,
    /// Listas y citas que ya estaban abiertas al empezar el `<details>`: lo de dentro no es suyo.
    lists_out: usize,
    quote_out: u32,
    /// Texto de un bloque de HTML que se está leyendo.
    html: Option<String>,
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
        let depth = self.lists.len().saturating_sub(self.lists_out);
        if depth > 0 {
            if !spans.is_empty() || self.marker.is_some() {
                let marker = self.marker.take().unwrap_or_default();
                self.out.push(Block::Item { depth: (depth - 1) as u8, marker, spans });
            }
        } else if !spans.is_empty() {
            self.out.push(if self.quote > self.quote_out { Block::Quote(spans) } else { Block::Para(spans) });
        }
    }

    /// Guarda lo de fuera y empieza un nivel.
    fn open(&mut self, notice: Option<(Notice, u32)>, summary: Vec<Span>) {
        self.details.push(Outer { notice, out: std::mem::take(&mut self.out), summary, lists: self.lists_out, quote: self.quote_out });
        (self.lists_out, self.quote_out) = (self.lists.len(), self.quote);
    }

    /// Si la primera línea de la cita es `[!NOTE]` o parecida, abre el aviso con lo que lleve detrás como título.
    fn notice_head(&mut self) {
        if !std::mem::take(&mut self.quote_start) || self.details.len() >= MAX_DETAILS {
            return;
        }
        let Some(first) = self.spans.first().filter(|s| !s.code && s.link.is_none()) else { return };
        let Some((word, rest)) = first.text.strip_prefix("[!").and_then(|t| t.split_once(']')) else { return };
        let Some(kind) = notice(word) else { return };
        let rest = rest.trim_start_matches(['+', '-', ' ']).to_string();
        let mut title = std::mem::take(&mut self.spans);
        title[0].text = rest;
        title.retain(|s| !s.text.is_empty());
        self.open(Some((kind, self.quote)), title);
    }

    /// Acaba una cita: cierra su aviso, si lo tiene, y lo que quede abierto dentro.
    fn end_quote(&mut self) {
        self.quote_start = false;
        if self.details.iter().any(|o| o.notice.is_some_and(|n| n.1 == self.quote)) {
            self.flush_text();
            while let Some(o) = self.details.last() {
                if o.notice.is_none() {
                    self.skipped = 0;
                    self.tag(DetailsTag::Close);
                    continue;
                }
                self.close_notice();
                break;
            }
        }
        self.quote = self.quote.saturating_sub(1);
    }

    fn close_notice(&mut self) {
        let Some(o) = self.details.pop() else { return };
        let blocks = std::mem::replace(&mut self.out, o.out);
        (self.lists_out, self.quote_out) = (o.lists, o.quote);
        if let Some((kind, _)) = o.notice {
            self.out.push(Block::Notice { kind, title: o.summary, blocks });
        }
    }

    /// Una etiqueta de `<details>` o `<summary>`.
    fn tag(&mut self, tag: DetailsTag) {
        match tag {
            // Pasado el tope, el título y lo de dentro se quedan en el nivel actual.
            DetailsTag::Open if self.details.len() >= MAX_DETAILS => {
                self.flush_text();
                self.skipped += 1;
            }
            DetailsTag::Close if self.skipped > 0 => {
                self.flush_text();
                self.skipped -= 1;
            }
            DetailsTag::SummaryEnd if self.skipped > 0 => self.flush_text(),
            DetailsTag::Open => {
                self.flush_text();
                self.open(None, vec![]);
            }
            DetailsTag::Close => {
                self.flush_text();
                // Dentro de un aviso, un `</details>` suelto no cierra el aviso.
                let Some(o) = self.details.pop_if(|o| o.notice.is_none()) else { return };
                let blocks = std::mem::replace(&mut self.out, o.out);
                (self.lists_out, self.quote_out) = (o.lists, o.quote);
                let summary = if o.summary.is_empty() { vec![Span { text: "Detalles".into(), ..Default::default() }] } else { o.summary };
                self.out.push(Block::Details { summary, blocks });
            }
            DetailsTag::Summary => self.flush_text(),
            DetailsTag::SummaryEnd => {
                let spans = std::mem::take(&mut self.spans);
                if let Some(o) = self.details.last_mut().filter(|o| o.notice.is_none()) {
                    o.summary = spans;
                }
            }
        }
    }

    /// Un bloque de HTML: se descarta salvo que abra o cierre un `<details>`. Lo que va entre sus etiquetas es Markdown
    /// (sin una línea en blanco delante, pulldown-cmark lo da como HTML).
    fn html_block(&mut self, html: &str) {
        if html.trim_start().starts_with("<!--") || details_tag(html).is_none() {
            return;
        }
        self.flush_text(); // en un ítem ajustado, su texto sale antes
        let (mut rest, mut in_summary) = (html, false);
        loop {
            let found = details_tag(rest);
            let text = &rest[..found.as_ref().map_or(rest.len(), |f| f.0.start)];
            if in_summary {
                self.spans = inline(text);
            } else if !text.trim().is_empty() {
                self.out.extend(parse(text.trim()));
            }
            let Some((range, tag)) = found else { break };
            in_summary = tag == DetailsTag::Summary;
            self.tag(tag);
            rest = &rest[range.end..];
        }
        // Un `<summary>` que aún está llegando.
        if in_summary {
            self.tag(DetailsTag::SummaryEnd);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DetailsTag {
    Open,
    Close,
    Summary,
    SummaryEnd,
}

/// La primera etiqueta de `<details>` o `<summary>` de `html` y dónde está.
fn details_tag(html: &str) -> Option<(std::ops::Range<usize>, DetailsTag)> {
    const TAGS: [(&str, DetailsTag); 4] = [("<details", DetailsTag::Open), ("</details", DetailsTag::Close), ("<summary", DetailsTag::Summary), ("</summary", DetailsTag::SummaryEnd)];
    for (at, _) in html.match_indices('<') {
        let rest = &html[at..];
        let found = TAGS.into_iter().find(|(name, _)| {
            rest.get(..name.len()).is_some_and(|r| r.eq_ignore_ascii_case(name)) && rest[name.len()..].starts_with(|c: char| c == '>' || c.is_whitespace())
        });
        if let Some((_, tag)) = found {
            // Sin un `>` detrás de esta, tampoco lo hay detrás de las siguientes.
            return rest.find('>').map(|end| (at..at + end + 1, tag));
        }
    }
    None
}

/// El texto de un `<summary>` en una línea. Un título en HTML (`<h3>x</h3>`) se queda sin sus etiquetas.
fn inline(text: &str) -> Vec<Span> {
    let spans = |t: &str| match parse(t.trim()).into_iter().next() {
        Some(Block::Para(s) | Block::Heading(_, s) | Block::Quote(s) | Block::Item { spans: s, .. }) => s,
        _ => vec![],
    };
    let found = spans(text);
    if !found.is_empty() {
        return found;
    }
    let mut out = String::new();
    let mut tag = false;
    for c in text.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    spans(&out)
}

/// El destino de un enlace sin el carácter que distingue una cita (`figure::cite`): un mensaje no puede escribir una.
fn target(url: &str) -> String {
    url.replace('\0', "\u{fffd}")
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
                Tag::Link { dest_url, .. } => st.link = Some(target(&dest_url)),
                Tag::Image { dest_url, .. } => {
                    st.image = Some(String::new());
                    st.image_url = Some(target(&dest_url));
                }
                Tag::BlockQuote(_) => {
                    st.quote += 1;
                    st.quote_start = true;
                }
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
                        CodeBlockKind::Fenced(info) => {
                            let (lang, rest) = info.trim().split_once(char::is_whitespace).unwrap_or((info.trim(), ""));
                            // ```` ```grafica barras ````: el tipo, detrás del lenguaje en vez de en su línea.
                            let chart = !rest.is_empty() && crate::figure::kind(lang) == Some("gráfica");
                            // Y `html vivo` es una maqueta: se queda con las dos palabras.
                            let lang = if crate::figure::kind(info.trim()) == Some("maqueta") { "html vivo" } else { lang };
                            st.code = Some((lang.to_string(), if chart { format!("tipo: {}\n", rest.trim_start_matches("tipo:").trim()) } else { String::new() }));
                            continue;
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    st.code = Some((lang, String::new()));
                }
                Tag::Table(_) => {
                    st.flush_text();
                    st.table = true;
                }
                Tag::HtmlBlock => st.html = Some(String::new()),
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
                TagEnd::BlockQuote(_) => st.end_quote(),
                TagEnd::List(_) => {
                    st.lists.pop();
                }
                TagEnd::Paragraph => {
                    st.notice_head();
                    st.flush_text();
                }
                TagEnd::Item => st.flush_text(),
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
                    st.table = false;
                }
                TagEnd::HtmlBlock => {
                    if let Some(html) = st.html.take() {
                        st.html_block(&html);
                    }
                }
                _ => {}
            },
            Event::Text(t) => st.text(&t, false),
            Event::Code(t) => st.text(&t, true),
            Event::SoftBreak | Event::HardBreak => {
                let open = st.details.len();
                st.notice_head();
                // El salto tras `[!NOTE]` separa la marca del texto.
                if st.details.len() == open {
                    st.text(if ev == Event::SoftBreak { " " } else { "\n" }, false);
                }
            }
            Event::Rule => {
                st.flush_text();
                st.out.push(Block::Rule);
            }
            // `<br>` en línea es un salto que se ve como espacio; el resto del HTML se descarta.
            Event::InlineHtml(h) if h.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("<br")) => st.text(" ", false),
            Event::TaskListMarker(done) => st.marker = Some(if done { "☑" } else { "☐" }.to_string()),
            Event::Html(h) => {
                if let Some(html) = &mut st.html {
                    html.push_str(&h);
                }
            }
            Event::InlineHtml(h) if !st.table && st.image.is_none() => {
                if let Some((_, tag)) = details_tag(&h) {
                    st.tag(tag);
                }
            }
            // El resto del HTML, notas y fórmulas: se descartan.
            _ => {}
        }
    }
    // Sin su `</details>` (el texto aún está llegando), se cierra al final.
    st.skipped = 0;
    while let Some(o) = st.details.last() {
        if o.notice.is_some() { st.close_notice() } else { st.tag(DetailsTag::Close) }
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
    fn avisos_con_su_clase_y_lo_de_dentro() {
        let b = parse("antes\n\n> [!WARNING]\n> Cuidado con **esto**.\n>\n> - uno\n> - dos\n\ndespués\n");
        let Block::Notice { kind: Notice::Warning, title, blocks } = &b[1] else { panic!("{b:?}") };
        assert!(title.is_empty() && matches!(&blocks[..], [Block::Para(s), Block::Item { depth: 0, .. }, Block::Item { .. }] if plain(s) == "Cuidado con esto."), "{blocks:?}");
        assert!(matches!(&b[2], Block::Para(s) if plain(s) == "después") && b.len() == 3);
        for (md, kind) in [("> [!note]\n>\n> x", Notice::Note), ("> [!TIP] x", Notice::Tip), ("> [!IMPORTANTE]\n> x", Notice::Important), ("> [!Caution]\n> x", Notice::Caution), ("> [!aviso]  \n> x", Notice::Warning)] {
            assert!(matches!(&parse(md)[..], [Block::Notice { kind: k, .. }] if *k == kind), "{md:?}: {:?}", parse(md));
        }
        let b = parse("> [!NOTE] Lee `esto`\n> x");
        assert!(matches!(&b[0], Block::Notice { title, blocks, .. } if plain(title) == "Lee esto" && blocks.len() == 1), "{b:?}");
        // Una cita normal, y una clase que no existe, siguen siendo citas.
        assert!(matches!(&parse("> [!RARO]\n> x")[..], [Block::Quote(_)]) && matches!(&parse("> hola [!NOTE]")[..], [Block::Quote(_)]));
    }

    #[test]
    fn avisos_dentro_de_listas_detalles_y_a_medias() {
        let b = parse("- uno\n\n  > [!TIP]\n  > dentro\n\n- dos\n");
        assert!(matches!(&b[..], [Block::Item { .. }, Block::Notice { .. }, Block::Item { .. }]), "{b:?}");
        let b = parse("> [!NOTE]\n> <details><summary>T</summary>\n>\n> x\n\nfuera\n");
        assert!(matches!(&b[..], [Block::Notice { blocks, .. }, Block::Para(_)] if matches!(&blocks[..], [Block::Details { .. }])), "{b:?}");
        assert!(matches!(&parse("> [!NOTE]\n> </details>\n> x\n")[..], [Block::Notice { .. }]));
        assert!(matches!(&parse("> [!NOTE]")[..], [Block::Notice { blocks, .. }] if blocks.is_empty()));
        // Miles, unos dentro de otros, no desbordan la pila.
        let deep: String = (1..400).map(|n| format!("{}[!NOTE]\n", "> ".repeat(n))).collect();
        fn depth(b: &[Block]) -> usize {
            b.iter().map(|b| if let Block::Notice { blocks, .. } = b { 1 + depth(blocks) } else { 0 }).max().unwrap_or(0)
        }
        assert!(depth(&parse(&deep)) <= MAX_DETAILS);
    }

    #[test]
    fn el_tipo_de_una_grafica_detras_del_lenguaje() {
        assert_eq!(parse("```grafica anillo\na | 1\n```")[0], Block::Code { lang: "grafica".into(), text: "tipo: anillo\na | 1\n".into() });
        assert_eq!(parse("```rust ignore\nx\n```")[0], Block::Code { lang: "rust".into(), text: "x\n".into() });
    }

    /// El título y los bloques del `<details>` que va en `b[i]`.
    fn details(b: &[Block], i: usize) -> (String, &[Block]) {
        match &b[i] {
            Block::Details { summary, blocks } => (plain(summary), blocks),
            x => panic!("{x:?}"),
        }
    }

    #[test]
    fn detalles_con_markdown_dentro() {
        let b = parse("antes\n\n<details><summary>Cómo <b>lo</b> hice</summary>\n\nCon `x`.\n\n| a |\n|---|\n| 1 |\n\n```rust\nlet x;\n```\n\n- uno\n\n</details>\n\ndespués\n");
        assert_eq!(b.len(), 3, "{b:?}");
        let (title, inside) = details(&b, 1);
        assert_eq!(title, "Cómo lo hice");
        assert!(matches!(inside, [Block::Para(_), Block::Table { .. }, Block::Code { .. }, Block::Item { depth: 0, .. }]), "{inside:?}");
        assert!(matches!(&b[2], Block::Para(s) if plain(s) == "después"));
    }

    #[test]
    fn detalles_sin_lineas_en_blanco() {
        let b = parse("<details>\n<summary><h3>Título</h3></summary>\ntexto **fuerte**\n</details>\nsigue\n");
        assert_eq!(b.len(), 2, "{b:?}");
        let (title, inside) = details(&b, 0);
        assert_eq!(title, "Título");
        assert!(matches!(inside, [Block::Para(s)] if plain(s) == "texto fuerte"), "{inside:?}");
        assert!(matches!(&b[1], Block::Para(s) if plain(s) == "sigue"));
    }

    #[test]
    fn detalles_anidados_y_sin_cerrar() {
        let b = parse("<details><summary>A</summary>\n\nuno\n\n<details>\n<summary>B</summary>\n\ndos\n\n</details>\n\ntres\n\n</details>\n");
        let (title, a) = details(&b, 0);
        assert_eq!((title.as_str(), a.len(), b.len()), ("A", 3, 1), "{b:?}");
        assert_eq!(details(a, 1).0, "B");
        let b = parse("<details><summary>A</summary>\n\nuno\n\n<details><summary>B");
        let (_, a) = details(&b, 0);
        assert_eq!(details(a, 1), ("B".to_string(), &[][..]), "sin cerrar, se cierra al final: {b:?}");
        assert_eq!(details(&parse("<details>\n\nx\n\n</details>"), 0).0, "Detalles", "sin título");
    }

    #[test]
    fn detalles_sin_fin_no_desbordan_la_pila() {
        fn depth(b: &[Block]) -> usize {
            b.iter().map(|b| if let Block::Details { blocks, .. } = b { 1 + depth(blocks) } else { 0 }).max().unwrap_or(0)
        }
        for t in ["<details>", "<details>\n\n", "x <details> y ", "<details><summary>T</summary>"] {
            assert_eq!(depth(&parse(&t.repeat(500_000 / t.len()))), MAX_DETAILS, "{t:?}");
        }
        assert_eq!(depth(&parse(&"<details>".repeat(500_000))), MAX_DETAILS);
        assert_eq!(parse(&"<details ".repeat(500_000)).len(), 0, "sin cerrar la etiqueta");
        // Los cierres de los ignorados no cierran los de fuera, y su contenido no se pierde.
        let n = MAX_DETAILS + 3;
        let b = parse(&format!("{}fondo\n\n{}fuera\n", "<details><summary>T</summary>\n\n".repeat(n), "</details>\n\n".repeat(n)));
        assert_eq!((b.len(), depth(&b)), (2, MAX_DETAILS), "{b:?}");
        let mut inside = &b[..];
        for _ in 0..MAX_DETAILS {
            inside = details(inside, 0).1;
        }
        let texts: Vec<_> = inside.iter().map(|b| if let Block::Para(s) = b { plain(s) } else { panic!("{b:?}") }).collect();
        assert_eq!(texts, ["T", "T", "T", "fondo"]);
    }

    #[test]
    fn detalles_en_una_lista_y_en_linea() {
        let b = parse("- uno\n\n  <details><summary>T</summary>\n\n  - dentro\n\n  </details>\n\n- dos\n");
        assert_eq!(b.len(), 3, "{b:?}");
        let (title, inside) = details(&b, 1);
        assert!(title == "T" && matches!(inside, [Block::Item { depth: 0, .. }]), "{inside:?}");
        assert!(matches!(&b[2], Block::Item { depth: 0, spans, .. } if plain(spans) == "dos"));
        let b = parse("ver <details><summary>T</summary>x</details> fin\n");
        assert_eq!(details(&b, 1).0, "T");
        // Lo que no es un `<details>` sigue como estaba: código, comentarios y otras etiquetas.
        assert!(matches!(&parse("`<details>`")[..], [Block::Para(_)]));
        assert!(parse("<!-- <details> -->\n").is_empty() && parse("<div>\nx\n</div>\n").is_empty());
        assert_eq!(parse("</details>\n"), []);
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
