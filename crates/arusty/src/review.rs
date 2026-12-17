//! Comentarios del modo Cambios del visor: un clic en una línea del diff abre un campo de comentario; los
//! comentarios se acumulan y «Enviar» los manda juntos a la sesión (`message`). «Marcar revisado» tacha un fichero
//! de un turno y se guarda en la tabla `reviewed` de `store.rs`. El visor sigue siendo de solo lectura: nada de aquí
//! toca los ficheros.

use crate::changes::{DiffLine, LineKind};
use crate::themes::scale::S1;
use egui::{RichText, TextEdit};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

/// Líneas del diff que acompañan, por cada lado, a la línea comentada en el fragmento.
const SNIPPET_CONTEXT: usize = 2;
/// Filas del campo de comentario.
const DRAFT_ROWS: usize = 3;

/// Un comentario sobre una línea del diff de un turno.
#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    /// Ruta como se enseña: relativa a la carpeta de la sesión si está dentro.
    pub path: String,
    /// Línea en el fichero de después (en el de antes si la línea se quitó).
    pub line: u32,
    /// Número del turno (`changes::Turn::number`).
    pub turn: usize,
    pub snippet: String,
    pub text: String,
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
pub fn message(comments: &[Comment]) -> String {
    comments
        .iter()
        .map(|c| format!("En `{}:{}` (turno {}): {}\n```diff\n{}\n```", c.path, c.line, c.turn, c.text.trim(), c.snippet))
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
}

impl Review {
    /// Pasa a `session`: si es otra, olvida los comentarios. Lee sus ficheros revisados en un hilo.
    pub fn open(&mut self, session: &str, wake: Arc<dyn Fn() + Send + Sync>) {
        if self.session != session {
            *self = Review { session: session.to_string(), db: self.db.take(), demo: self.demo.take(), ..Review::default() };
        }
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

    pub fn poll(&mut self) {
        if let Some(set) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            (self.reviewed, self.rx) = (set, None);
        }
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
        let comment = Comment { path, line, turn, snippet: snippet(lines, i), text: String::new() };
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
        self.comments.clear();
        self.status = Some((status, false));
    }

    /// Caja sobre el diff del fichero `path` del turno `turn`: «Marcar revisado», el comentario en curso y los
    /// acumulados con «Enviar». Devuelve el mensaje que hay que enviar a la sesión.
    pub fn ui(&mut self, ui: &mut egui::Ui, turn: usize, path: &Path, error: egui::Color32) -> Option<String> {
        let mut send = None;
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
            ui.label(RichText::new(format!("Comentario en {}:{} (turno {})", c.path, c.line, c.turn)).strong());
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
        if !self.comments.is_empty() {
            let mut remove = None;
            ui.add_space(S1);
            for (i, c) in self.comments.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("×").on_hover_text("Quitar este comentario").clicked() {
                        remove = Some(i);
                    }
                    ui.add(egui::Label::new(format!("{}:{} · {}", c.path, c.line, c.text.trim())).truncate());
                });
            }
            if let Some(i) = remove {
                self.comments.remove(i);
            }
            let n = self.comments.len();
            let label = if n == 1 { "Enviar el comentario a la sesión".to_string() } else { format!("Enviar los {n} comentarios a la sesión") };
            if ui.button(label).clicked() {
                send = Some(message(&self.comments));
            }
        }
        if let Some((text, failed)) = &self.status {
            if *failed {
                ui.colored_label(error, text.as_str());
            } else {
                ui.weak(text.as_str());
            }
        }
        send
    }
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
        let c = |line, text: &str| Comment { path: "src/a.rs".into(), line, turn: 3, snippet: "+x".into(), text: text.into() };
        assert_eq!(message(&[c(10, " Usa un match ")]), "En `src/a.rs:10` (turno 3): Usa un match\n```diff\n+x\n```");
        let two = message(&[c(10, "uno"), c(12, "dos")]);
        assert!(two.contains("`src/a.rs:10` (turno 3): uno"));
        assert!(two.contains("```\n\nEn `src/a.rs:12` (turno 3): dos"), "separados por una línea en blanco");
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
