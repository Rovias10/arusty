//! Visor: panel de egui a la derecha que enseña un fichero (código resaltado o Markdown formateado).
//! La lectura y el resaltado van en un hilo (`load`); el frame solo pinta lo que ya está cargado.

use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use egui::text::LayoutJob;
use egui::{Color32, FontId, Label, Layout, RichText, ScrollArea, Sense, Stroke, TextFormat, Vec2, vec2};

use crate::config::{Rgb, Theme};
use crate::highlight::{self, Highlighter, Tok};
use crate::links::Target;
use crate::markdown::{self, Block, Span};
use crate::themes::mix;

/// Tramos coloreados de una línea.
pub type Toks = Vec<(Range<usize>, Tok)>;

/// Tamaño máximo que se lee de un fichero; lo que pasa de aquí no se enseña ni se resalta.
pub const MAX_BYTES: u64 = 5 << 20;

/// Caracteres que se enseñan de cada línea; el resto se cambia por `…`. Una línea minificada de
/// varios MB costaría resaltarla y maquetarla en cada frame.
pub const MAX_LINE: usize = 2000;

pub enum Content {
    Loading,
    Error(String),
    Binary,
    /// Líneas listas para pintar (ver `prepare`). `toks` va vacío si el fichero se cortó (`cut`) o no hay resaltador.
    Code { lines: Vec<String>, toks: Vec<Toks>, cut: bool },
    /// `code` tiene una entrada por bloque: las líneas preparadas de los `Block::Code`, vacías en los demás.
    Markdown { blocks: Vec<Block>, source: Vec<String>, code: Vec<(Vec<String>, Vec<Toks>)> },
}

pub enum ViewerAction {
    Close,
    OpenEditor(Target),
    /// URL `http` o `https` de un enlace del Markdown: va al navegador.
    OpenUrl(String),
    OpenFile(PathBuf, Option<u32>),
    ShowInFolder(PathBuf),
}

/// Hay un byte `0` en el principio del fichero.
pub fn is_binary(head: &[u8]) -> bool {
    head.contains(&0)
}

/// Lee y prepara `path`. Se ejecuta en un hilo.
pub fn load(path: &Path, hl: Option<&Highlighter>) -> Content {
    let mut bytes = Vec::new();
    if let Err(e) = std::fs::File::open(path).and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes)) {
        return Content::Error(format!("{}: {e}", path.display()));
    }
    let cut = bytes.len() as u64 > MAX_BYTES;
    bytes.truncate(MAX_BYTES as usize);
    if is_binary(&bytes[..bytes.len().min(8 << 10)]) {
        return Content::Binary;
    }
    // El corte de los 5 MB puede partir un carácter: `from_utf8_lossy` lo cambia por `�`.
    let text = String::from_utf8_lossy(&bytes);
    if cut {
        return Content::Code { lines: prepare(&text, path, None).0, toks: vec![], cut };
    }
    if markdown::is_markdown(path) {
        let blocks = markdown::parse(&text);
        let code = blocks
            .iter()
            .map(|b| match b {
                // La sintaxis sale del lenguaje del bloque como si fuera una extensión (`rust`, `rs`, `sh`…).
                Block::Code { lang, text } => prepare(text, &Path::new("x").with_extension(lang), hl),
                _ => (vec![], vec![]),
            })
            .collect();
        return Content::Markdown { blocks, source: prepare(&text, path, None).0, code };
    }
    let (lines, toks) = prepare(&text, path, hl);
    Content::Code { lines, toks, cut }
}

/// Deja las líneas de `text` listas para pintarlas sin más trabajo en el frame: corta cada una a
/// `MAX_LINE` caracteres (con `…`), la resalta si hay `hl` y cambia los tabuladores por 4 espacios.
fn prepare(text: &str, path: &Path, hl: Option<&Highlighter>) -> (Vec<String>, Vec<Toks>) {
    let mut cut_any = false;
    let lines: Vec<(&str, bool)> = text
        .lines()
        .map(|l| match l.char_indices().nth(MAX_LINE) {
            Some((i, _)) => {
                cut_any = true;
                (&l[..i], true)
            }
            None => (l, false),
        })
        .collect();
    let toks = match hl {
        // Con alguna línea cortada se resalta el texto cortado: syntect no ve la línea entera.
        Some(h) if cut_any => h.lines(&lines.iter().map(|(l, _)| format!("{l}\n")).collect::<String>(), path),
        Some(h) => h.lines(text, path),
        None => vec![],
    };
    lines
        .iter()
        .enumerate()
        .map(|(i, &(line, cut))| {
            let (mut out, toks) = expand_tabs(line, toks.get(i));
            if cut {
                out.push('…');
            }
            (out, toks)
        })
        .unzip()
}

/// Cambia cada tabulador por 4 espacios y mueve los tramos para que sigan cubriendo el mismo texto.
fn expand_tabs(line: &str, toks: Option<&Toks>) -> (String, Toks) {
    let toks = toks.map_or(&[][..], |t| &t[..]);
    if !line.contains('\t') {
        return (line.to_string(), toks.to_vec());
    }
    let mut out = String::with_capacity(line.len() + 12);
    let mut moved = Vec::with_capacity(toks.len());
    let mut end = 0;
    for (r, tok) in toks {
        let start = out.len();
        out.push_str(&line.get(r.clone()).unwrap_or_default().replace('\t', "    "));
        moved.push((start..out.len(), *tok));
        end = r.end;
    }
    out.push_str(&line.get(end..).unwrap_or_default().replace('\t', "    "));
    (out, moved)
}

/// Qué hace un clic en un enlace del Markdown de `doc`. Solo `http` y `https` van al navegador; una URL
/// `file://` o una ruta (relativa a `doc`) se abre en el visor. Cualquier otro esquema, o un ancla
/// sola (`#título`), no hace nada: un enlace escrito por un agente no puede lanzar programas con `xdg-open`.
fn link_action(url: &str, doc: &Path) -> Option<ViewerAction> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(ViewerAction::OpenUrl(url.to_string()));
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    if lower.starts_with("file://") {
        let path = &path["file://".len()..];
        return path.starts_with('/').then(|| ViewerAction::OpenFile(percent_decode(path), None));
    }
    if path.is_empty() || path.split('/').next().is_some_and(|s| s.contains(':')) {
        return None;
    }
    Some(ViewerAction::OpenFile(doc.parent().unwrap_or(Path::new("/")).join(percent_decode(path)), None))
}

/// `%20` → espacio, y así con cada `%XX`; lo demás se queda igual.
fn percent_decode(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// Identificador del visor en la memoria de egui: con el foco en él, el teclado va al visor.
pub fn focus_id() -> egui::Id {
    egui::Id::unique("visor")
}

type Loaded = (u64, Content, Option<SystemTime>);

pub struct Viewer {
    /// Se crea en el hilo de la primera carga y se queda cargado hasta cerrar Óxido.
    hl: Arc<OnceLock<Highlighter>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    /// Número de la última carga pedida: los resultados de cargas anteriores se tiran.
    generation: u64,
    /// Número de la última carga recibida. Si no es `generation`, hay una carga en marcha.
    loaded: u64,
    /// Alto de cada bloque del Markdown formateado: estimado al llegar y medido al pintarlo.
    md_heights: Vec<f32>,
    path: PathBuf,
    line: Option<u32>,
    content: Content,
    /// Fecha de modificación del fichero cuando se leyó.
    mtime: Option<SystemTime>,
    /// Línea a la que desplazarse (0: el principio) en cuanto llegue el contenido de `open_file`.
    jump: Option<u32>,
    /// Markdown: enseña el texto tal cual en vez de formateado.
    source: bool,
    /// `cwd` del panel con foco: la cabecera enseña la ruta relativa a él. Lo pone `App` en cada frame.
    pub cwd: PathBuf,
}

impl Viewer {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Viewer {
        let (tx, rx) = channel();
        Viewer {
            hl: Arc::default(),
            wake: Arc::new(wake),
            tx,
            rx,
            generation: 0,
            loaded: 0,
            md_heights: vec![],
            path: PathBuf::new(),
            line: None,
            content: Content::Loading,
            mtime: None,
            jump: None,
            source: false,
            cwd: PathBuf::new(),
        }
    }

    /// Enseña `path` y, con `line`, marca esa línea. Un Markdown con línea se abre como fuente.
    pub fn open_file(&mut self, path: PathBuf, line: Option<u32>) {
        self.path = path;
        self.line = line;
        self.source = line.is_some();
        self.content = Content::Loading;
        self.mtime = None;
        self.jump = Some(line.unwrap_or(0));
        self.spawn_load();
    }

    /// Lee el fichero en un hilo. El contenido anterior se queda a la vista hasta que llega el nuevo.
    fn spawn_load(&mut self) {
        self.generation += 1;
        let (generation, path, hl, tx, wake) = (self.generation, self.path.clone(), self.hl.clone(), self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            let content = load(&path, Some(hl.get_or_init(Highlighter::load)));
            if tx.send((generation, content, mtime)).is_ok() {
                wake();
            }
        });
    }

    pub fn poll(&mut self) {
        while let Ok((generation, content, mtime)) = self.rx.try_recv() {
            if generation == self.generation {
                self.content = content;
                self.mtime = mtime;
                self.loaded = generation;
                self.md_heights.clear();
            }
        }
    }

    /// Vuelve a leer el fichero si cambió su fecha de modificación. Lo llama `App::check_live` cada 2 s.
    /// Con una carga en marcha no hace nada: una carga nueva tiraría la anterior, y un fichero que tarda
    /// más de 2 s en cargarse no se actualizaría nunca.
    pub fn check_file(&mut self) {
        if self.loaded != self.generation || self.path.as_os_str().is_empty() {
            return;
        }
        if std::fs::metadata(&self.path).and_then(|m| m.modified()).ok() != self.mtime {
            self.spawn_load();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, theme: &Theme, font_pt: f32) -> Option<ViewerAction> {
        let focused = take_focus(ui);
        let mut action = self.header(ui);
        ui.separator();
        let font = FontId::monospace(font_pt * 4.0 / 3.0);
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let page = (ui.available_height() - 2.0 * row_h).max(row_h);
        let keys = if focused { key_scroll(ui, row_h, page) } else { Vec2::ZERO };
        let jump = if matches!(self.content, Content::Loading) { None } else { self.jump.take() };
        match &self.content {
            Content::Loading => {
                ui.weak("Cargando…");
            }
            Content::Error(e) => {
                ui.colored_label(rgb(theme.ansi[1]), e);
            }
            Content::Binary => {
                ui.label("Fichero binario");
            }
            Content::Code { lines, toks, cut } => {
                if *cut {
                    ui.colored_label(rgb(theme.ansi[3]), "El fichero pasa de 5 MB: se ven los primeros 5 MB, sin resaltado.");
                }
                code_rows(ui, lines, toks, self.line, jump, keys, &font, theme);
            }
            Content::Markdown { source, .. } if self.source => code_rows(ui, source, &[], self.line, jump, keys, &font, theme),
            Content::Markdown { blocks, code, .. } => {
                if let Some(a) = markdown_ui(ui, blocks, code, &mut self.md_heights, &self.path, jump.is_some(), keys, font_pt, theme) {
                    action = Some(a);
                }
            }
        }
        action
    }

    fn header(&mut self, ui: &mut egui::Ui) -> Option<ViewerAction> {
        let mut action = None;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("×").on_hover_text("Cerrar el visor").clicked() {
                    action = Some(ViewerAction::Close);
                }
                if ui.button("Abrir en editor").clicked() {
                    action = Some(ViewerAction::OpenEditor(Target::File { path: self.path.clone(), line: self.line, col: None }));
                }
                if ui.button("Abrir carpeta").clicked() {
                    action = Some(ViewerAction::ShowInFolder(self.path.clone()));
                }
                if matches!(self.content, Content::Markdown { .. }) && ui.button(if self.source { "Formateado" } else { "Fuente" }).clicked() {
                    self.source = !self.source;
                }
                let shown = self.path.strip_prefix(&self.cwd).unwrap_or(&self.path);
                ui.add(Label::new(RichText::new(shown.to_string_lossy()).strong()).truncate()).on_hover_text(self.path.to_string_lossy());
            });
        });
        action
    }
}

/// El visor toma el teclado con un clic dentro de él y lo suelta con un clic fuera (o con `Esc`, que
/// egui ya trata así). Devuelve si tiene el foco.
fn take_focus(ui: &egui::Ui) -> bool {
    let (id, rect) = (focus_id(), ui.max_rect());
    // Registrarlo cada frame hace que egui le conserve el foco.
    ui.interact(rect, id, Sense::focusable_noninteractive());
    let (pressed, pos) = ui.input(|i| (i.pointer.any_pressed(), i.pointer.interact_pos()));
    // Un clic sobre otra ventana de egui encima del visor (el mapa de agentes) no es un clic en el visor.
    let inside = pos.is_some_and(|p| rect.contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id()));
    ui.memory_mut(|m| {
        if pressed {
            if inside {
                m.request_focus(id);
            } else {
                m.surrender_focus(id);
            }
        }
        // Las flechas desplazan el visor en vez de pasar el foco a otro widget.
        m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() });
        m.has_focus(id)
    })
}

/// Desplazamiento pedido con el teclado, en puntos (positivo: hacia el principio).
fn key_scroll(ui: &egui::Ui, row_h: f32, page: f32) -> Vec2 {
    use egui::Key::*;
    let moves = [
        (ArrowDown, vec2(0.0, -row_h)),
        (ArrowUp, vec2(0.0, row_h)),
        (PageDown, vec2(0.0, -page)),
        (PageUp, vec2(0.0, page)),
        (End, vec2(0.0, -1e9)),
        (Home, vec2(0.0, 1e9)),
        (ArrowRight, vec2(-4.0 * row_h, 0.0)),
        (ArrowLeft, vec2(4.0 * row_h, 0.0)),
    ];
    ui.input(|i| moves.iter().filter(|(k, _)| i.key_pressed(*k)).fold(Vec2::ZERO, |a, (_, v)| a + *v))
}

fn scroll_by(ui: &egui::Ui, keys: Vec2) {
    if keys != Vec2::ZERO {
        ui.scroll_with_delta_animation(keys, egui::style::ScrollAnimation::none());
    }
}

fn rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Añade una línea ya preparada (`prepare`) a `job` con el color de cada tramo. Lo que no cubren los
/// tramos (todo, si no hay) va en el color del texto.
fn append_line(job: &mut LayoutJob, line: &str, toks: Option<&Toks>, font: &FontId, theme: &Theme) {
    let fmt = |tok| TextFormat::simple(font.clone(), highlight::color(tok, theme));
    let mut end = 0;
    for (r, tok) in toks.into_iter().flatten() {
        if let Some(text) = line.get(r.clone()) {
            job.append(text, 0.0, fmt(*tok));
            end = r.end;
        }
    }
    if end < line.len() || line.is_empty() {
        job.append(line.get(end..).unwrap_or_default(), 0.0, fmt(Tok::Plain));
    }
}

/// Líneas con su número; solo se maquetan las visibles. `mark` es la línea marcada (desde 1).
#[allow(clippy::too_many_arguments)]
fn code_rows(ui: &mut egui::Ui, lines: &[String], toks: &[Toks], mark: Option<u32>, jump: Option<u32>, keys: Vec2, font: &FontId, theme: &Theme) {
    let row_h = ui.fonts_mut(|f| f.row_height(font));
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let (bg, fg) = (theme.background, theme.foreground);
    let number = rgb(mix(bg, fg, 0.4));
    let mark_bg = rgb(mix(bg, theme.ansi[3], 0.2));
    let mut area = ScrollArea::both().id_salt("visor-codigo").auto_shrink(false);
    if let Some(line) = jump {
        // La línea pedida queda a un tercio de la altura.
        area = area.vertical_scroll_offset((line.saturating_sub(1) as f32 * row_h - ui.available_height() / 3.0).max(0.0));
    }
    ui.scope(|ui| {
        // Filas pegadas y de alto fijo: `show_rows` calcula qué filas se ven con ese alto.
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.spacing_mut().interact_size.y = row_h;
        area.show_rows(ui, row_h, lines.len(), |ui, range| {
            scroll_by(ui, keys);
            for i in range {
                if mark == Some(i as u32 + 1) {
                    let clip = ui.clip_rect();
                    let row = egui::Rect::from_min_size(egui::pos2(clip.left(), ui.cursor().min.y), vec2(clip.width(), row_h));
                    ui.painter().rect_filled(row, 0.0, mark_bg);
                }
                ui.horizontal(|ui| {
                    let n = RichText::new(format!("{:>digits$}", i + 1)).font(font.clone()).color(number);
                    ui.add(Label::new(n).selectable(false));
                    let mut job = LayoutJob::default();
                    append_line(&mut job, &lines[i], toks.get(i), font, theme);
                    ui.add(Label::new(job).extend());
                });
            }
        });
    });
}

/// Pinta los tramos de un párrafo seguidos; con `wrap`, parte líneas donde haga falta. Devuelve el enlace pulsado.
fn spans_ui(ui: &mut egui::Ui, spans: &[Span], size: f32, strong: bool, wrap: bool, theme: &Theme) -> Option<String> {
    let mut clicked = None;
    let (bg, fg) = (theme.background, theme.foreground);
    let add = |ui: &mut egui::Ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for s in spans {
            let mut t = RichText::new(&s.text).size(size);
            if s.code {
                t = t.monospace().background_color(rgb(mix(bg, fg, 0.1)));
            }
            // egui no tiene fuente negrita: la negrita va en el color del texto y el resto, algo más tenue.
            t = t.color(rgb(if s.bold || strong { fg } else { mix(bg, fg, 0.8) }));
            if s.italic {
                t = t.italics();
            }
            match &s.link {
                Some(url) => {
                    if ui.link(t.color(ui.visuals().hyperlink_color)).on_hover_text(url).clicked() {
                        clicked = Some(url.clone());
                    }
                }
                None => {
                    ui.label(t);
                }
            }
        }
    };
    if wrap {
        ui.horizontal_wrapped(add);
    } else {
        ui.horizontal(add);
    }
    clicked
}

/// Alto aproximado de un bloque antes de pintarlo por primera vez, en puntos, con su separación.
fn estimate_height(block: &Block, size: f32, width: f32) -> f32 {
    let row = size * 1.3;
    let chars = |spans: &[Span]| spans.iter().map(|s| s.text.chars().count()).sum::<usize>() as f32;
    // Un carácter de la fuente proporcional mide algo más de medio tamaño de letra.
    let wrapped = |n: f32| (n * size * 0.55 / width.max(50.0)).ceil().max(1.0);
    let h = match block {
        Block::Heading(..) => row * 2.0,
        Block::Para(s) | Block::Quote(s) | Block::Item { spans: s, .. } => row * wrapped(chars(s)),
        Block::Code { text, .. } => row * text.lines().count() as f32 + 16.0,
        Block::Table { rows, .. } => row * (rows.len() + 1) as f32,
        Block::Rule => row,
    };
    h + size * 0.4
}

/// Markdown formateado. Solo pinta los bloques que se ven: los demás ocupan su alto de `heights`
/// (estimado con `estimate_height` hasta que se pintan y se mide). `doc` es la ruta del fichero,
/// para resolver los enlaces relativos.
#[allow(clippy::too_many_arguments)]
fn markdown_ui(ui: &mut egui::Ui, blocks: &[Block], code: &[(Vec<String>, Vec<Toks>)], heights: &mut Vec<f32>, doc: &Path, top: bool, keys: Vec2, font_pt: f32, theme: &Theme) -> Option<ViewerAction> {
    let size = font_pt * 4.0 / 3.0;
    let mono = FontId::monospace(size);
    let (bg, fg) = (theme.background, theme.foreground);
    if heights.len() != blocks.len() {
        let width = ui.available_width();
        *heights = blocks.iter().map(|b| estimate_height(b, size, width)).collect();
    }
    let mut link = None;
    let mut area = ScrollArea::vertical().id_salt("visor-markdown").auto_shrink(false);
    if top {
        area = area.vertical_scroll_offset(0.0);
    }
    area.show_viewport(ui, |ui, viewport| {
        scroll_by(ui, keys);
        let mut y = 0.0;
        for (i, block) in blocks.iter().enumerate() {
            if y + heights[i] < viewport.min.y || y > viewport.max.y {
                ui.add_space(heights[i]);
                y += heights[i];
                continue;
            }
            let top = ui.cursor().min.y;
            let clicked = match block {
                Block::Heading(level, spans) => {
                    ui.add_space(size * 0.6);
                    let k = match level {
                        1 => 1.6,
                        2 => 1.35,
                        3 => 1.15,
                        _ => 1.0,
                    };
                    spans_ui(ui, spans, size * k, true, true, theme)
                }
                Block::Para(spans) => spans_ui(ui, spans, size, false, true, theme),
                Block::Item { depth, marker, spans } => {
                    ui.horizontal(|ui| {
                        ui.add_space(*depth as f32 * size * 1.5);
                        // Las fuentes de egui no tienen `☐` ni `☑`: las tareas se pintan con una casilla.
                        match marker.as_str() {
                            m @ ("☐" | "☑") => {
                                ui.add_enabled(false, egui::Checkbox::without_text(&mut (m == "☑")));
                            }
                            m => {
                                ui.label(RichText::new(format!("{m} ")).size(size));
                            }
                        }
                        spans_ui(ui, spans, size, false, true, theme)
                    })
                    .inner
                }
                Block::Quote(spans) => {
                    let r = egui::Frame::NONE.inner_margin(egui::Margin { left: 12, ..Default::default() }).show(ui, |ui| spans_ui(ui, spans, size, false, true, theme));
                    ui.painter().vline(r.response.rect.left() + 2.0, r.response.rect.y_range(), Stroke::new(3.0, rgb(mix(bg, fg, 0.3))));
                    r.inner
                }
                Block::Code { .. } => {
                    egui::Frame::NONE.fill(rgb(mix(bg, fg, 0.06))).corner_radius(4.0).inner_margin(8).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let mut job = LayoutJob::default();
                        if let Some((lines, toks)) = code.get(i) {
                            for (n, line) in lines.iter().enumerate() {
                                if n > 0 {
                                    job.append("\n", 0.0, TextFormat::simple(mono.clone(), rgb(fg)));
                                }
                                append_line(&mut job, line, toks.get(n), &mono, theme);
                            }
                        }
                        ui.label(job);
                    });
                    None
                }
                Block::Table { header, rows } => {
                    let mut clicked = None;
                    // Las celdas no parten líneas: una tabla más ancha que el visor se desplaza en horizontal.
                    ScrollArea::horizontal().id_salt(("visor-tabla", i)).show(ui, |ui| {
                        egui::Grid::new(("visor-tabla", i)).striped(true).spacing(vec2(size, size * 0.3)).show(ui, |ui| {
                            for (cells, strong) in std::iter::once((header, true)).chain(rows.iter().map(|r| (r, false))) {
                                for cell in cells {
                                    clicked = spans_ui(ui, cell, size, strong, false, theme).or(clicked.take());
                                }
                                ui.end_row();
                            }
                        });
                    });
                    clicked
                }
                Block::Rule => {
                    ui.separator();
                    None
                }
            };
            if let Some(url) = clicked {
                link = link_action(&url, doc);
            }
            ui.add_space(size * 0.4);
            heights[i] = ui.cursor().min.y - top;
            y += heights[i];
        }
    });
    link
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oxido-visor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn detecta_binarios() {
        assert!(is_binary(b"abc\0d"));
        assert!(!is_binary("año, canción y ñandú".as_bytes()));
    }

    #[test]
    fn carga_corta_a_5mb() {
        let p = tmp("grande.rs");
        std::fs::write(&p, "fn x() {}\n".repeat(600_000)).unwrap();
        let hl = Highlighter::load();
        match load(&p, Some(&hl)) {
            Content::Code { lines, toks, cut } => {
                assert!(cut);
                assert!(toks.is_empty());
                assert_eq!(lines.len(), MAX_BYTES as usize / 10);
            }
            _ => panic!("se esperaba Code"),
        }
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn fichero_que_no_existe() {
        match load(Path::new("/no/existe/x.rs"), None) {
            Content::Error(e) => assert!(e.contains("/no/existe/x.rs"), "{e}"),
            _ => panic!("se esperaba Error"),
        }
    }

    #[test]
    fn prepara_tabuladores_y_lineas_largas() {
        let hl = Highlighter::load();
        let (lines, toks) = prepare("\tlet x = 1; // a\n", Path::new("x.rs"), Some(&hl));
        assert_eq!(lines, ["    let x = 1; // a"]);
        let comentario = toks[0].iter().find(|(_, t)| *t == Tok::Comment).unwrap();
        assert_eq!(&lines[0][comentario.0.clone()], "// a", "los tramos se mueven con los tabuladores");
        // Una línea minificada: el corte no deja abierta ninguna cadena ni comentario.
        let larga = format!("let s = ñ{};\nfn f() {{}}\n", " + ñ".repeat(2000));
        let (lines, toks) = prepare(&larga, Path::new("x.rs"), Some(&hl));
        assert_eq!(lines[0].chars().count(), MAX_LINE + 1);
        assert!(lines[0].ends_with('…'));
        assert!(toks[1].contains(&(0..2, Tok::Keyword)), "la línea siguiente se sigue resaltando: {:?}", toks[1]);
    }

    /// Espera a que llegue la carga en marcha.
    fn esperar(v: &mut Viewer) {
        for _ in 0..500 {
            v.poll();
            if v.loaded == v.generation {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("la carga no llegó");
    }

    #[test]
    fn no_relee_con_una_carga_pendiente() {
        let p = tmp("vigilado.txt");
        std::fs::write(&p, "uno\n").unwrap();
        let mut v = Viewer::new(|| {});
        v.open_file(p.clone(), None);
        v.check_file();
        assert_eq!(v.generation, 1, "con la carga en marcha no se lanza otra");
        esperar(&mut v);
        v.check_file();
        assert_eq!(v.generation, 1, "sin cambios no se relee");
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
        v.check_file();
        assert_eq!(v.generation, 2, "una mtime nueva relee");
        v.check_file();
        assert_eq!(v.generation, 2);
        esperar(&mut v);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn enlaces_del_markdown() {
        let doc = Path::new("/r/docs/plan.md");
        let file = |url: &str| match link_action(url, doc) {
            Some(ViewerAction::OpenFile(p, None)) => Some(p),
            _ => None,
        };
        assert!(matches!(link_action("https://a.b/c", doc), Some(ViewerAction::OpenUrl(u)) if u == "https://a.b/c"));
        assert!(matches!(link_action("HTTP://a.b", doc), Some(ViewerAction::OpenUrl(_))));
        assert_eq!(file("spec.md#uno").as_deref(), Some(Path::new("/r/docs/spec.md")));
        assert_eq!(file("mi%20plan.md?v=2").as_deref(), Some(Path::new("/r/docs/mi plan.md")));
        assert_eq!(file("file:///tmp/a%20b/x.rs#L3").as_deref(), Some(Path::new("/tmp/a b/x.rs")));
        // Ni otros esquemas ni `file://` con host: con `xdg-open` podrían lanzar un programa.
        for nada in ["#uno", "mailto:a@b.c", "steam://run/1", "file://host/x", "javascript:alert(1)", ""] {
            assert!(link_action(nada, doc).is_none(), "{nada}");
        }
    }

    #[test]
    fn markdown_resalta_sus_bloques_de_codigo() {
        let p = tmp("plan.md");
        std::fs::write(&p, "# Plan\n\n```rust\nfn main() {}\n```\n").unwrap();
        let hl = Highlighter::load();
        match load(&p, Some(&hl)) {
            Content::Markdown { blocks, source, code } => {
                assert_eq!(blocks.len(), 2);
                assert_eq!(source.len(), 5);
                assert!(code[0].0.is_empty());
                assert_eq!(code[1].0, ["fn main() {}"]);
                assert!(code[1].1[0].contains(&(0..2, Tok::Keyword)), "{:?}", code[1]);
            }
            _ => panic!("se esperaba Markdown"),
        }
        std::fs::remove_file(p).unwrap();
    }
}
