//! Comentarios del modo Cambios del visor: un clic en una línea del diff abre un campo de comentario; los
//! comentarios se acumulan y «Enviar» los manda juntos a la sesión (`message`). «Marcar revisado» tacha un fichero
//! de un turno y se guarda en la tabla `reviewed` de `store.rs`. El visor sigue siendo de solo lectura: nada de aquí
//! toca los ficheros.
//!
//! También los avisos de revisión (`findings.rs`): su tarjeta va bajo su línea del diff. «Arreglar» añade un comentario
//! con lo que hay que arreglar y «Descartar» la oculta para siempre (tabla `dismissed`). Y las filas de los grupos por
//! intención (`groups.rs`).

use crate::changes::{DiffLine, LineKind};
use crate::config::Theme;
use crate::findings::{ByPath, Finding, Severity};
use crate::groups::{Groups, View};
use crate::module_view::button_with;
use crate::skins::{Look, Skin};
use crate::themes::{Palette, scale::{LINE, RADIUS, S1, S2, SMALL, TEXT}};
use crate::viewer::rgb;
use egui::{Align, Label, Layout, RichText, ScrollArea, Sense, Stroke, TextEdit, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

/// Líneas del diff que acompañan, por cada lado, a la línea comentada en el fragmento.
const SNIPPET_CONTEXT: usize = 2;
/// Filas del campo de comentario.
const DRAFT_ROWS: usize = 3;
/// Alto máximo de la lista de comentarios por enviar y de la de avisos en otros ficheros: el resto se desplaza.
pub const LIST_MAX_H: f32 = 110.0;
/// Sangría de la tarjeta de un aviso respecto al borde izquierdo del diff.
const CARD_INDENT: f32 = 44.0;

/// Un comentario sobre una línea del diff de un turno.
#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    /// Ruta como se enseña: relativa a la carpeta de la sesión si está dentro.
    pub path: String,
    /// Línea en el fichero de después (en el de antes si la línea se quitó). 0: el fichero entero (un aviso sin línea).
    pub line: u32,
    /// Número del turno (`changes::Turn::number`).
    pub turn: usize,
    /// Vacío si la línea no está en el diff (un aviso).
    pub snippet: String,
    pub text: String,
    /// El aviso del que salió con «Arreglar» (`Finding::key`).
    pub finding: Option<String>,
}

impl Comment {
    fn place(&self) -> String {
        if self.line == 0 { self.path.clone() } else { format!("{}:{}", self.path, self.line) }
    }
}

/// Fragmento del diff alrededor de la línea `i` de `lines`, con `SNIPPET_CONTEXT` líneas por lado y la marca de cada
/// una (`+`, `-` o espacio), como un diff unificado. No cruza un salto entre trozos (`LineKind::Gap`).
pub fn snippet(lines: &[DiffLine], i: usize) -> String {
    let gap = |l: &DiffLine| l.kind == LineKind::Gap;
    let start = (i.saturating_sub(SNIPPET_CONTEXT)..i).rev().take_while(|&j| !gap(&lines[j])).last().unwrap_or(i);
    let end = (i + 1..lines.len().min(i + 1 + SNIPPET_CONTEXT)).take_while(|&j| !gap(&lines[j])).last().unwrap_or(i);
    lines[start..=end]
        .iter()
        .map(|l| {
            let mark = match l.kind {
                LineKind::Add => '+',
                LineKind::Del => '-',
                _ => ' ',
            };
            format!("{mark}{}", l.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Lo que se envía a la sesión: por comentario, «En `ruta:línea` (turno N): texto» y su fragmento en un bloque `diff`.
/// Sin fragmento (un aviso sobre una línea que no está en el diff), solo «En `ruta:línea`: texto».
pub fn message(comments: &[Comment]) -> String {
    comments
        .iter()
        .map(|c| match c.snippet.as_str() {
            "" => format!("En `{}`: {}", c.place(), c.text.trim()),
            s => format!("En `{}` (turno {}): {}\n```diff\n{s}\n```", c.place(), c.turn, c.text.trim()),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Bytes para escribir `text` en la consola de la sesión sin enviarlo: pegado entre corchetes (bracketed paste) si el
/// programa lo admite; si no, cada carácter de control (salto de línea incluido, que sería un Enter) pasa a espacio.
pub fn pty_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        crate::input::paste_bytes(text, true)
    } else {
        text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().into_bytes()
    }
}

/// Ruta que se enseña de `path`: relativa a `cwd` si está dentro.
pub fn shown_path(path: &Path, cwd: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).to_string_lossy().into_owned()
}

/// Dónde va la tarjeta de un aviso de las líneas `a` a `b`: (bloque, línea) de la última de ellas que está en el diff,
/// por su número de después. `None`: ninguna está, y la tarjeta sale arriba del diff.
pub fn anchor(blocks: &[&[DiffLine]], (a, b): (u32, u32)) -> Option<(usize, usize)> {
    let hit = |l: &DiffLine| l.new.is_some_and(|n| (a..=b).contains(&n));
    blocks.iter().enumerate().rev().find_map(|(i, lines)| Some((i, lines.iter().rposition(hit)?)))
}

/// Tarjeta entre las filas del diff: ocupa `rows` filas enteras detrás de las `at` primeras.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub at: usize,
    pub rows: usize,
}

/// Qué hay en una fila de la vista del diff.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    /// Esa fila del diff.
    Diff(usize),
    /// La fila `1` (desde 0) de la tarjeta `0`.
    Card(usize, usize),
}

/// La fila `row` de la vista, con `slots` ordenados por `at`.
pub fn row_at(row: usize, slots: &[Slot]) -> Row {
    let (mut left, mut from) = (row, 0);
    for (k, s) in slots.iter().enumerate() {
        if left < s.at - from {
            break;
        }
        left -= s.at - from;
        from = s.at;
        if left < s.rows {
            return Row::Card(k, left);
        }
        left -= s.rows;
    }
    Row::Diff(from + left)
}

/// Lo pulsado en la tarjeta de un aviso.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    Fix,
    Dismiss,
}

/// En qué quedó un aviso tras pulsar «Arreglar».
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Open,
    /// Está entre los comentarios por enviar.
    Queued,
    Sent,
}

/// Ficheros revisados de una sesión: (turno, ruta).
type Reviewed = HashSet<(usize, PathBuf)>;

/// Comentarios y ficheros revisados de la sesión del modo Cambios.
#[derive(Default)]
pub struct Review {
    session: String,
    /// Base de datos de Arusty (`store.rs`); sin ella, «revisado» no se guarda (tests).
    pub db: Option<PathBuf>,
    pub comments: Vec<Comment>,
    /// Comentario que se está escribiendo; `bool`: el campo pide el foco en el próximo frame.
    draft: Option<(Comment, bool)>,
    reviewed: Reviewed,
    rx: Option<Receiver<Reviewed>>,
    /// Resultado del último envío: texto y si es un error.
    pub status: Option<(String, bool)>,
    /// Capturas (`ARUSTY_VISOR_COMENTARIO=<línea>:<texto>`): al pintar el primer diff, abre el comentario en esa
    /// línea del diff (desde 0) con ese texto y deja otro igual en la lista.
    pub demo: Option<(usize, String)>,
    /// Carpeta de los `review.json` (`[revision] avisos`). La pone `App`.
    pub dir: Option<PathBuf>,
    /// Skin de la ventana para las tarjetas y los grupos. La pone `App` en cada frame.
    pub look: Option<Look>,
    findings: ByPath,
    findings_rx: Option<Receiver<ByPath>>,
    /// Avisos descartados desde que se abrió la sesión: una lectura que empezó antes no los trae de vuelta.
    dismissed: HashSet<String>,
    /// Avisos cuyo arreglo ya se envió a la sesión.
    fixes_sent: HashSet<String>,
    /// Alto medido de cada tarjeta con el ancho y la skin de `heights_for`.
    heights: HashMap<(String, State, bool), f32>,
    heights_for: Option<(i32, Skin)>,
    /// Ficheros cuyo diff se ha visto: el grupo con todos los suyos vistos lleva «visto».
    seen: Reviewed,
    pub groups: Groups,
    /// Las pantallas que cambiaron en cada turno (`lienzo_views.rs`).
    pub screens: crate::lienzo_curtain::Screens,
    /// Capturas (`ARUSTY_VISOR_AGRUPAR=1`): despliega «N avisos en otros ficheros».
    pub demo_others: bool,
}

impl Review {
    /// Pasa a `session`: si es otra, olvida los comentarios. Lee sus ficheros revisados en un hilo.
    pub fn open(&mut self, session: &str, wake: Arc<dyn Fn() + Send + Sync>) {
        if self.session != session {
            *self = Review { session: session.to_string(), db: self.db.take(), demo: self.demo.take(), dir: self.dir.take(), look: self.look, ..Review::default() };
        }
        self.screens.wake = Some(wake.clone());
        let Some(db) = self.db.clone() else { return };
        let (tx, rx) = channel();
        let session = session.to_string();
        std::thread::spawn(move || {
            if let Ok(store) = crate::store::Store::open(&db)
                && tx.send(store.reviewed(&session)).is_ok()
            {
                wake();
            }
        });
        self.rx = Some(rx);
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn poll(&mut self) {
        if let Some(set) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            (self.reviewed, self.rx) = (set, None);
        }
        if let Some(mut found) = self.findings_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            found.values_mut().for_each(|l| l.retain(|f| !self.dismissed.contains(&f.key)));
            (self.findings, self.findings_rx) = (found, None);
        }
    }

    /// Llegaron los cambios de la sesión: lee sus avisos en un hilo. `files`: los ficheros de todos sus turnos.
    pub fn load_findings(&mut self, files: Vec<PathBuf>, wake: Arc<dyn Fn() + Send + Sync>) {
        self.groups.refresh();
        let (tx, rx) = channel();
        let (db, dir, session) = (self.db.clone(), self.dir.clone(), self.session.clone());
        std::thread::spawn(move || {
            let dismissed = db.and_then(|db| crate::store::Store::open(&db).ok()).map(|s| s.dismissed()).unwrap_or_default();
            let transcript = crate::changes::transcript_path(&crate::sessions::Roots::default_for_home().claude, &session);
            if tx.send(crate::findings::load(dir.as_deref(), transcript.as_deref(), &files, &dismissed)).is_ok() {
                wake();
            }
        });
        self.findings_rx = Some(rx);
    }

    /// Pruebas: pone un aviso como si se hubiera leído.
    #[cfg(test)]
    pub fn put_finding(&mut self, f: Finding) {
        self.findings.entry(f.path.clone()).or_default().push(f);
    }

    /// Los avisos de `path`, por línea.
    pub fn findings_of(&self, path: &Path) -> &[Finding] {
        self.findings.get(path).map_or(&[], |l| &l[..])
    }

    pub fn finding_count(&self) -> usize {
        self.findings.values().map(Vec::len).sum()
    }

    /// Los avisos de los ficheros que no están en `paths`, por ruta.
    pub fn findings_outside(&self, paths: HashSet<&Path>) -> Vec<Finding> {
        let mut out: Vec<Finding> = self.findings.iter().filter(|(p, _)| !paths.contains(p.as_path())).flat_map(|(_, l)| l.clone()).collect();
        out.sort_by(|a, b| (&a.path, a.lines).cmp(&(&b.path, b.lines)));
        out
    }

    pub fn state_of(&self, f: &Finding) -> State {
        match &f.key {
            k if self.comments.iter().any(|c| c.finding.as_ref() == Some(k)) => State::Queued,
            k if self.fixes_sent.contains(k) => State::Sent,
            _ => State::Open,
        }
    }

    /// «Arreglar» o «Descartar» sobre el aviso `f`. `path` y `snippet`: los de su comentario.
    pub fn choose(&mut self, choice: Choice, f: &Finding, path: String, turn: usize, snippet: String) {
        match choice {
            Choice::Fix => {
                let line = f.lines.map_or(0, |l| l.0);
                self.comments.push(Comment { path, line, turn, snippet, text: f.request(), finding: Some(f.key.clone()) });
                self.status = None;
            }
            Choice::Dismiss => {
                if let Some(l) = self.findings.get_mut(&f.path) {
                    l.retain(|x| x.key != f.key);
                }
                self.dismissed.insert(f.key.clone());
                let (Some(db), key) = (self.db.clone(), f.key.clone()) else { return };
                std::thread::spawn(move || match crate::store::Store::open(&db) {
                    Ok(store) => store.dismiss(&key),
                    Err(e) => eprintln!("aviso: no se pudo guardar «Descartar»: {e}"),
                });
            }
        }
    }

    /// Claude contestó cómo agrupar los cambios de `session`.
    pub fn on_groups(&mut self, session: &str, result: Result<serde_json::Value, String>) {
        if self.session == session {
            self.groups.answered(result);
        }
    }

    /// El diff de `path` en el turno `turn` está a la vista.
    pub fn see(&mut self, turn: usize, path: &Path) {
        self.seen.insert((turn, path.to_path_buf()));
    }

    pub fn is_seen(&self, turn: usize, path: &Path) -> bool {
        self.seen.contains(&(turn, path.to_path_buf()))
    }

    /// Alto de la tarjeta de `f` con `width` de ancho: el medido o, la primera vez, el que ocupa pintada invisible.
    pub fn card_height(&mut self, ui: &mut egui::Ui, skin: (&Theme, &Palette, &Look), f: &Finding, width: f32, inside: bool) -> f32 {
        let now = Some((width as i32, skin.2.skin));
        if self.heights_for != now {
            self.heights.clear();
            self.heights_for = now;
        }
        let state = self.state_of(f);
        *self.heights.entry((f.key.clone(), state, inside)).or_insert_with(|| {
            let rect = egui::Rect::from_min_size(ui.cursor().min, vec2(width, 1e5));
            let mut hidden = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)).invisible());
            finding_card(&mut hidden, skin, f, state, inside);
            hidden.min_rect().height()
        })
    }

    pub fn is_reviewed(&self, turn: usize, path: &Path) -> bool {
        self.reviewed.contains(&(turn, path.to_path_buf()))
    }

    /// Marca o desmarca el fichero `path` del turno `turn`. La escritura va en un hilo.
    fn set_reviewed(&mut self, turn: usize, path: &Path, on: bool) {
        let key = (turn, path.to_path_buf());
        if on {
            self.reviewed.insert(key);
        } else {
            self.reviewed.remove(&key);
        }
        let Some(db) = self.db.clone() else { return };
        let (session, path) = (self.session.clone(), path.to_path_buf());
        std::thread::spawn(move || match crate::store::Store::open(&db) {
            Ok(store) => store.set_reviewed(&session, turn, &path, on),
            Err(e) => eprintln!("aviso: no se pudo guardar «revisado»: {e}"),
        });
    }

    /// Clic en la línea `i` de `lines`: abre el campo de comentario sobre ella. Un salto (`Gap`) no se comenta.
    pub fn start(&mut self, path: String, turn: usize, lines: &[DiffLine], i: usize) {
        let Some(l) = lines.get(i).filter(|l| l.kind != LineKind::Gap) else { return };
        let Some(line) = l.new.or(l.old) else { return };
        let comment = Comment { path, line, turn, snippet: snippet(lines, i), text: String::new(), finding: None };
        (self.draft, self.status) = (Some((comment, true)), None);
    }

    /// `demo`: abre el comentario de la captura sobre `lines`.
    pub fn run_demo(&mut self, path: String, turn: usize, lines: &[DiffLine]) {
        let Some((i, text)) = self.demo.take() else { return };
        self.start(path, turn, lines, i);
        if let Some((c, _)) = self.draft.as_mut() {
            c.text = text;
            self.comments.push(c.clone());
        }
    }

    /// Los comentarios se enviaron: se vacía la lista y se enseña `status`.
    pub fn sent(&mut self, status: String) {
        self.fixes_sent.extend(self.comments.drain(..).filter_map(|c| c.finding));
        self.status = Some((status, false));
    }

    /// Caja sobre el diff del fichero `path` del turno `turn`: «Marcar revisado» y el comentario en curso.
    pub fn ui(&mut self, ui: &mut egui::Ui, turn: usize, path: &Path) {
        ui.horizontal(|ui| {
            let done = self.is_reviewed(turn, path);
            if ui.selectable_label(done, if done { "Revisado" } else { "Marcar revisado" }).on_hover_text("Tacha este fichero en este turno").clicked() {
                self.set_reviewed(turn, path, !done);
            }
            if self.draft.is_none() {
                ui.weak("Clic en una línea: comentarla");
            }
        });
        let mut close = false;
        if let Some((c, focus)) = self.draft.as_mut() {
            ui.label(RichText::new(format!("Comentario en {} (turno {})", c.place(), c.turn)).strong());
            let r = ui.add(TextEdit::multiline(&mut c.text).id(draft_id()).desired_rows(DRAFT_ROWS).desired_width(f32::INFINITY).hint_text("Qué quieres que cambie"));
            if std::mem::take(focus) {
                r.request_focus();
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(!c.text.trim().is_empty(), egui::Button::new("Añadir")).clicked() {
                    self.comments.push(c.clone());
                    close = true;
                }
                if ui.button("Cancelar").clicked() {
                    close = true;
                }
            });
        }
        if close {
            self.draft = None;
        }
    }

    /// Hay algo que enseñar en `footer`.
    pub fn has_footer(&self, grouped: bool) -> bool {
        grouped || !self.comments.is_empty() || self.status.is_some()
    }

    /// Pie del modo Cambios: los comentarios acumulados con «Enviar» y, con los grupos a la vista (`grouped`), sus
    /// teclas. Devuelve el mensaje que hay que enviar a la sesión.
    pub fn footer(&mut self, ui: &mut egui::Ui, (theme, look): (&Theme, &Look), grouped: bool) -> Option<String> {
        let mut send = None;
        let mut remove = None;
        ScrollArea::vertical().id_salt("visor-comentarios").max_height(LIST_MAX_H).show(ui, |ui| {
            for (i, c) in self.comments.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("×").on_hover_text("Quitar este comentario").clicked() {
                        remove = Some(i);
                    }
                    let text = c.text.lines().next().unwrap_or_default();
                    ui.add(Label::new(format!("{} · {text}", c.place())).truncate()).on_hover_text(&c.text);
                });
            }
        });
        if let Some(i) = remove {
            self.comments.remove(i);
        }
        if let Some((text, failed)) = &self.status {
            if *failed {
                ui.colored_label(rgb(theme.ansi[1]), text.as_str());
            } else {
                ui.weak(text.as_str());
            }
        }
        ui.horizontal(|ui| {
            if !self.comments.is_empty() {
                let label = send_label(&self.comments);
                if button_with(ui, look, &label, true, Some(main_fill(look, theme))).clicked() {
                    send = Some(message(&self.comments));
                }
            }
            if grouped {
                ui.weak("J y K: grupo siguiente y anterior");
            }
        });
        send
    }
}

/// «Enviar 2 arreglos a la sesión» si todos salen de un aviso; si no, «comentarios».
fn send_label(comments: &[Comment]) -> String {
    let what = if comments.iter().all(|c| c.finding.is_some()) { "arreglo" } else { "comentario" };
    let n = comments.len();
    format!("Enviar {n} {what}{} a la sesión", if n == 1 { "" } else { "s" })
}

/// Relleno y texto del botón principal.
fn main_fill(look: &Look, theme: &Theme) -> (egui::Color32, egui::Color32) {
    match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => (crate::conversation_view::pix::BUTTON, egui::Color32::WHITE),
        _ => (rgb(look.accent), rgb(crate::skins::on_fill(look.accent, theme))),
    }
}

fn severity_color((theme, pal, look): (&Theme, &Palette, &Look), s: Severity) -> egui::Color32 {
    let chrome = crate::skins::chrome(look.skin, theme, pal);
    match s {
        Severity::Critical => rgb(look.error),
        Severity::Warning => rgb(chrome.wait),
        Severity::Suggestion if look.skin.is_pixel() => crate::conversation_view::pix::USER_BORDER,
        Severity::Suggestion => rgb(chrome.weak),
    }
}

/// Dónde va la tarjeta de un aviso, con `width` de ancho disponible para el diff: sangría y ancho.
pub fn card_x(width: f32) -> (f32, f32) {
    (CARD_INDENT, (width - CARD_INDENT - S2 * 2.0).max(CARD_INDENT))
}

/// Tarjeta de un aviso: gravedad y título, de quién viene, qué pasa y los botones o, si ya se pulsó «Arreglar», en qué
/// quedó. `inside`: va bajo su línea; si no, dice qué línea es.
pub fn finding_card(ui: &mut egui::Ui, skin: (&Theme, &Palette, &Look), f: &Finding, state: State, inside: bool) -> Option<Choice> {
    let color = severity_color(skin, f.severity);
    let look = skin.2;
    let mut choice = None;
    crate::chat_view::card(ui, skin, color, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = S1;
        ui.horizontal_top(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let line = f.lines.filter(|_| !inside).map(|(a, _)| format!("línea {a} · ")).unwrap_or_default();
                ui.add(Label::new(RichText::new(line + &f.source).size(SMALL).weak()));
                ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                    ui.add(Label::new(RichText::new(format!("{}: {}", f.severity.label(), f.title)).size(TEXT).strong().color(color)).wrap());
                });
            });
        });
        if !f.detail.is_empty() {
            ui.add(Label::new(RichText::new(&f.detail).size(TEXT)).wrap());
        }
        // Entera: es parte de lo que se manda con «Arreglar».
        if !f.fix.is_empty() {
            ui.add(Label::new(RichText::new(format!("Corrección propuesta: {}", f.fix)).size(SMALL).weak()).wrap());
        }
        match state {
            State::Open => {
                ui.horizontal(|ui| {
                    if button_with(ui, look, "Arreglar", true, Some(main_fill(look, skin.0))).on_hover_text(f.request()).clicked() {
                        choice = Some(Choice::Fix);
                    }
                    if button_with(ui, look, "Descartar", true, None).on_hover_text("No volver a enseñar este aviso").clicked() {
                        choice = Some(Choice::Dismiss);
                    }
                });
            }
            State::Queued => {
                ui.weak("En la lista de arreglos: se manda con «Enviar»");
            }
            State::Sent => {
                ui.weak("Arreglo enviado a la sesión");
            }
        }
    });
    choice
}

/// Fila de un grupo: número y título, qué hay que saber y, a la derecha, si ya se vio, sus avisos y sus líneas. Devuelve el clic.
pub fn group_row(ui: &mut egui::Ui, (theme, pal, look): (&Theme, &Palette, &Look), n: usize, g: &View, selected: bool, seen: bool, (warned, lines): (usize, Option<(usize, usize)>)) -> egui::Response {
    let chrome = crate::skins::chrome(look.skin, theme, pal);
    let pixel = look.skin.is_pixel();
    // «Retro» y «Píxel» llevan su propio fondo; en las otras el texto va sobre el del visor.
    let fixed = pixel || look.skin == Skin::Retro;
    let (fg, weak) = if fixed { (rgb(look.fg), rgb(chrome.weak)) } else { (ui.visuals().text_color(), pal.weak) };
    // La misma letra que las tarjetas (`chat_view::card`).
    let family = if fixed { egui::FontFamily::Monospace } else { egui::FontFamily::Proportional };
    let (font, small) = (egui::FontId::new(TEXT, family.clone()), egui::FontId::new(SMALL, family));
    let pad = vec2(S2 + S1, S1 + LINE * 2.0);
    let height = ui.fonts_mut(|f| f.row_height(&font) + f.row_height(&small)) + pad.y * 2.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let hovered = resp.hovered();
    let p = ui.painter().clone();
    if pixel {
        use crate::conversation_view::pix;
        let r = rect.shrink2(vec2(0.0, LINE));
        let (fill, border) = if selected { (pix::CLAUDE_BG, pix::USER_BORDER) } else { (pix::TOOL_BG, if hovered { pix::INPUT_BORDER } else { pix::tool_border() }) };
        crate::skins::paint_pixel_box(&p, r, fill, border, false);
    } else {
        let fill = match (selected, fixed) {
            (true, _) => rgb(chrome.focus_bg),
            (false, true) => rgb(look.bg),
            (false, false) => egui::Color32::TRANSPARENT,
        };
        let border = if selected { rgb(chrome.accent) } else if hovered { weak } else { pal.border };
        p.rect(rect.shrink(LINE), if fixed { 0.0 } else { RADIUS }, fill, Stroke::new(LINE, border), egui::StrokeKind::Inside);
    }
    let inner = rect.shrink2(pad);
    // Las cifras a la derecha; el título se corta antes de llegar a ellas.
    let mut right = egui::text::LayoutJob::default();
    let mut add = |t: String, c| right.append(&t, if right.is_empty() { 0.0 } else { S2 }, egui::TextFormat::simple(font.clone(), c));
    if seen {
        add("visto".into(), weak);
    }
    if warned > 0 {
        add(crate::viewer::count(warned, "aviso"), rgb(chrome.wait));
    }
    let on = |c: crate::config::Rgb| if fixed { crate::themes::readable(c, &[look.bg], [255; 3], 4.5) } else { c };
    if let Some((added, removed)) = lines {
        add(format!("+{added}"), rgb(on(theme.ansi[2])));
        add(format!("−{removed}"), rgb(on(theme.ansi[1])));
    } else {
        add("sin diff".into(), weak);
    }
    let right = p.layout_job(right);
    let right_w = right.size().x;
    p.galley(egui::pos2(inner.right() - right_w, inner.top()), right, fg);
    let line = |job: &mut egui::text::LayoutJob, w: f32| job.wrap = egui::text::TextWrapping::truncate_at_width(w);
    let title_c = if selected && !pixel { rgb(chrome.focus_fg) } else { fg };
    let mut title = egui::text::LayoutJob::simple_singleline(format!("{n}. {}", g.title), font.clone(), title_c);
    line(&mut title, inner.width() - right_w - S2);
    p.galley(inner.min, p.layout_job(title), fg);
    let mut note = egui::text::LayoutJob::default();
    if g.look {
        note.append("Míralo con calma: ", 0.0, egui::TextFormat::simple(small.clone(), rgb(chrome.wait)));
    }
    note.append(&g.note, 0.0, egui::TextFormat::simple(small.clone(), if selected && !pixel { title_c } else { weak }));
    line(&mut note, inner.width());
    let note = p.layout_job(note);
    p.galley(egui::pos2(inner.left(), inner.bottom() - note.size().y), note, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if g.look { format!("Míralo con calma: {}", g.note) } else { g.note.clone() })
}

/// Id del campo de comentario.
pub fn draft_id() -> egui::Id {
    egui::Id::unique("visor-comentario")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(kind: LineKind, old: Option<u32>, new: Option<u32>, text: &str) -> DiffLine {
        DiffLine { kind, old, new, text: text.into() }
    }

    fn diff() -> Vec<DiffLine> {
        vec![
            l(LineKind::Ctx, Some(1), Some(1), "a"),
            l(LineKind::Gap, None, None, ""),
            l(LineKind::Ctx, Some(9), Some(9), "b"),
            l(LineKind::Del, Some(10), None, "viejo"),
            l(LineKind::Add, None, Some(10), "nuevo"),
            l(LineKind::Ctx, Some(11), Some(11), "c"),
            l(LineKind::Ctx, Some(12), Some(12), "d"),
            l(LineKind::Ctx, Some(13), Some(13), "e"),
        ]
    }

    #[test]
    fn fragmento_con_contexto_sin_cruzar_saltos() {
        let d = diff();
        assert_eq!(snippet(&d, 4), " b\n-viejo\n+nuevo\n c\n d");
        assert_eq!(snippet(&d, 2), " b\n-viejo\n+nuevo", "no cruza el salto de arriba");
        assert_eq!(snippet(&d, 7), " c\n d\n e", "en el final no se sale");
    }

    #[test]
    fn mensaje_de_varios_comentarios() {
        let c = |line, text: &str| Comment { path: "src/a.rs".into(), line, turn: 3, snippet: "+x".into(), text: text.into(), finding: None };
        assert_eq!(message(&[c(10, " Usa un match ")]), "En `src/a.rs:10` (turno 3): Usa un match\n```diff\n+x\n```");
        let two = message(&[c(10, "uno"), c(12, "dos")]);
        assert!(two.contains("`src/a.rs:10` (turno 3): uno"));
        assert!(two.contains("```\n\nEn `src/a.rs:12` (turno 3): dos"), "separados por una línea en blanco");
    }

    fn finding(key: &str, lines: Option<(u32, u32)>) -> Finding {
        Finding { key: key.into(), severity: Severity::Warning, title: "Se pierde".into(), detail: "Al reiniciar.".into(), fix: "Guardarlo".into(), source: "/code-review".into(), path: "/p/a.rs".into(), lines }
    }

    #[test]
    fn la_tarjeta_va_bajo_la_ultima_linea_del_aviso() {
        let d = diff();
        let other = [l(LineKind::Add, None, Some(12), "x")];
        let blocks = [&d[..], &other[..]];
        assert_eq!(anchor(&blocks[..1], (9, 11)), Some((0, 5)));
        assert_eq!(anchor(&blocks[..1], (13, 40)), Some((0, 7)), "el aviso sigue fuera del diff");
        assert_eq!(anchor(&blocks, (12, 12)), Some((1, 0)), "en cambios por separado, el último que la toca");
        assert_eq!(anchor(&blocks, (3, 8)), None);
    }

    #[test]
    fn filas_de_la_vista_con_tarjetas() {
        // Una tarjeta de 2 filas arriba, dos de 1 fila tras la tercera línea.
        let slots = [Slot { at: 0, rows: 2 }, Slot { at: 3, rows: 1 }, Slot { at: 3, rows: 1 }];
        use Row::*;
        let got: Vec<Row> = (0..8).map(|r| row_at(r, &slots)).collect();
        assert_eq!(got, [Card(0, 0), Card(0, 1), Diff(0), Diff(1), Diff(2), Card(1, 0), Card(2, 0), Diff(3)]);
        assert_eq!(row_at(5, &[]), Diff(5));
    }

    #[test]
    fn arreglar_va_con_los_comentarios_y_descartar_lo_quita() {
        let (a, b) = (finding("a", Some((10, 12))), finding("b", None));
        let mut r = Review::default();
        r.findings.insert("/p/a.rs".into(), vec![a.clone(), b.clone()]);
        r.start("a.rs".into(), 2, &diff(), 4);
        r.comments.push(r.draft.take().unwrap().0);
        r.choose(Choice::Fix, &a, "a.rs".into(), 2, "+x".into());
        assert_eq!((r.state_of(&a), send_label(&r.comments).as_str()), (State::Queued, "Enviar 2 comentarios a la sesión"));
        assert!(message(&r.comments).ends_with("Se pierde\nAl reiniciar.\nCorrección propuesta: Guardarlo\n```\n```diff\n+x\n```"));
        r.sent("Enviado".into());
        assert_eq!(r.state_of(&a), State::Sent);
        r.choose(Choice::Fix, &b, "a.rs".into(), 2, String::new());
        assert_eq!(message(&r.comments), format!("En `a.rs`: {}", b.request()), "sin línea ni fragmento");
        assert_eq!(send_label(&r.comments), "Enviar 1 arreglo a la sesión");
        r.choose(Choice::Dismiss, &a, "a.rs".into(), 2, String::new());
        // Una lectura que empezó antes de descartarlo no lo trae de vuelta.
        let (tx, rx) = channel();
        tx.send(ByPath::from([("/p/a.rs".into(), vec![a, b.clone()])])).unwrap();
        r.findings_rx = Some(rx);
        r.poll();
        assert_eq!(r.findings_of(Path::new("/p/a.rs")), [b]);
    }

    #[test]
    fn la_linea_comentada_sale_del_fichero_de_despues_o_del_de_antes() {
        let d = diff();
        let mut r = Review::default();
        r.start("a.rs".into(), 2, &d, 4);
        assert_eq!(r.draft.as_ref().map(|(c, _)| c.line), Some(10));
        r.start("a.rs".into(), 2, &d, 3);
        assert_eq!(r.draft.as_ref().map(|(c, _)| (c.line, c.snippet.lines().count())), Some((10, 4)), "una línea quitada va por su número de antes");
        r.draft = None;
        r.start("a.rs".into(), 2, &d, 1);
        assert!(r.draft.is_none(), "un salto no se comenta");
    }

    #[test]
    fn en_la_consola_sin_enter() {
        assert_eq!(pty_bytes("a\nb\x1b[1m", false), b"a b [1m");
        assert_eq!(pty_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
    }

    #[test]
    fn otra_sesion_olvida_los_comentarios() {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let mut r = Review::default();
        r.open("s1", wake.clone());
        r.start("a.rs".into(), 1, &diff(), 4);
        r.comments.push(r.draft.clone().unwrap().0);
        r.open("s1", wake.clone());
        assert_eq!(r.comments.len(), 1, "la misma sesión los conserva");
        r.open("s2", wake);
        assert!(r.comments.is_empty() && r.draft.is_none());
    }

    #[test]
    fn ruta_relativa_a_la_sesion() {
        assert_eq!(shown_path(Path::new("/p/src/a.rs"), Path::new("/p")), "src/a.rs");
        assert_eq!(shown_path(Path::new("/q/a.rs"), Path::new("/p")), "/q/a.rs");
    }
}
