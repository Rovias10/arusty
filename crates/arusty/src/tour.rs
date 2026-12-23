//! `recorrido`: una visita guiada por el código. Claude escribe las paradas (`ruta:líneas | explicación`); en el chat salen como una
//! lista, y el visor las recorre con la explicación encima de sus líneas (`Tour`, `Viewer::start_tour`). Cada parada se comprueba al
//! llegar a ella y en un hilo (`check`): el fichero ha podido cambiar desde que Claude la escribió.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime};

use egui::{Align, Color32, Rect, RichText, Vec2, pos2, vec2};

use crate::figure::{Hit, Pen, Prim, SMALLER, Scene, Tone, key, label};
use crate::markdown::{Block, Span};
use crate::module_view::{button, button_with};
use crate::skins::{Chrome, Look};
use crate::themes::scale::{S1, S2, S3, SMALL, TEXT};
use crate::viewer::rgb;

const MAX_STOPS: usize = 40;
/// Letras de una explicación.
const MAX_SAID: usize = 700;
/// Un fichero mayor se abre sin comprobar.
const MAX_FILE: u64 = 5 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    pub path: String,
    /// Primera y última línea, desde 1. `None`: el fichero entero.
    pub lines: Option<(u32, u32)>,
    pub said: String,
}

impl Stop {
    /// `src/a.rs:10-20`.
    pub fn place(&self) -> String {
        match self.lines {
            Some((a, b)) if a == b => format!("{}:{a}", self.path),
            Some((a, b)) => format!("{}:{a}-{b}", self.path),
            None => self.path.clone(),
        }
    }
}

/// `10-20`, `10`, `L10-L20`.
fn range(t: &str) -> Option<(u32, u32)> {
    let n = |t: &str| t.trim().trim_start_matches(['L', 'l']).parse::<u32>().ok().filter(|n| *n > 0);
    let (a, b) = t.split_once(['-', '–', '—']).unwrap_or((t, t));
    let (a, b) = (n(a)?, n(b)?);
    Some((a.min(b), a.max(b)))
}

/// La ruta y las líneas de `src/a.rs:10-20`, `src/a.rs#L10` o `src/a.rs`. `None` si no parece una ruta.
fn place(t: &str) -> Option<(String, Option<(u32, u32)>)> {
    let t = t.trim().trim_end_matches(['`', '*', '"', ']', ':', ',']).trim_start_matches(['`', '*', '"', '[']);
    let (path, lines) = match t.rsplit_once(':').or_else(|| t.rsplit_once('#')).and_then(|(p, r)| Some((p, range(r)?))) {
        Some((p, r)) => (p, Some(r)),
        None => (t, None),
    };
    let ok = !path.is_empty() && path.len() < 1024 && !path.contains("://") && !path.chars().any(char::is_control) && (path.contains(['/', '\\']) || path.trim_start_matches('.').contains('.'));
    ok.then(|| (path.trim_start_matches("./").to_string(), lines))
}

/// La explicación, sin caracteres de control y con un tope. Sus comillas de código se quedan.
fn prose(t: &str) -> String {
    let t: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let t = t.trim().trim_start_matches(['|', '—', '–', '-', ':', '→', ' ']).trim();
    if t.chars().nth(MAX_SAID).is_some() { t.chars().take(MAX_SAID).collect::<String>() + "…" } else { t.to_string() }
}

/// El título y las paradas de un `recorrido`: una por línea, con la explicación detrás de `|` o en las líneas siguientes.
pub fn parse(text: &str) -> Option<(String, Vec<Stop>)> {
    let (mut title, mut out): (String, Vec<Stop>) = (String::new(), vec![]);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let head = line.split_once(':').filter(|(k, _)| matches!(key(k).as_str(), "titulo" | "title")).map(|(_, v)| v).or_else(|| line.strip_prefix('#').map(|t| t.trim_start_matches('#')));
        if let Some(t) = head.filter(|_| out.is_empty() && title.is_empty()) {
            title = label(t);
            continue;
        }
        let bare = crate::blocks::unbullet(line);
        // La ruta puede llevar espacios si detrás hay una `|` o va entre comillas de código.
        let (first, rest) = match bare.split_once('|') {
            Some(p) if place(p.0).is_some() => p,
            _ => match bare.strip_prefix('`').and_then(|t| t.split_once('`')) {
                Some(p) => p,
                None => bare.split_once(char::is_whitespace).unwrap_or((bare, "")),
            },
        };
        match place(first) {
            Some((path, lines)) => out.push(Stop { path, lines, said: prose(rest) }),
            None => {
                let last = out.last_mut()?;
                last.said = prose(&format!("{} {bare}", last.said));
            }
        }
        if out.len() > MAX_STOPS {
            return None;
        }
    }
    (!out.is_empty()).then_some((title, out))
}

/// Lo que se pide al pulsar una parada: el recorrido y por cuál se empieza. Va y vuelve en el «enlace» de un dibujo (`figure::order`).
pub fn order(stop: usize, at_ms: u64, text: &str) -> String {
    crate::figure::order("recorrido", &format!("{stop} {at_ms} {text}"))
}

/// El recorrido en el mensaje: sus paradas numeradas. Un clic en una la enseña en el visor.
pub fn scene(ui: &egui::Ui, text: &str, at_ms: u64, avail: f32, size: f32) -> Option<Scene> {
    let (title, stops) = parse(text)?;
    let small = size * SMALLER;
    const DOT: f32 = 22.0;
    let left = DOT + 12.0;
    let mut pen = Pen::new(ui);
    let mut y = pen.title(&title, size, avail);
    let mut before: Option<f32> = None;
    for (k, s) in stops.iter().enumerate() {
        let top = y;
        let mut ty = y + 3.0;
        if !s.said.is_empty() {
            ty += pen.left(pos2(left, ty), &label_keep(&s.said), size, Tone::Text, avail - left).y + 2.0;
        }
        ty += pen.left(pos2(left, ty), &s.place(), small, Tone::Accent, avail - left).y;
        let c = pos2(DOT / 2.0 + 1.0, y + DOT / 2.0);
        if let Some(from) = before {
            pen.push(Prim::Path { pts: vec![pos2(c.x, from), pos2(c.x, c.y - DOT / 2.0 - 3.0)], width: 2.0, tone: Tone::Line });
        }
        pen.push(Prim::Box { rect: Rect::from_center_size(c, Vec2::splat(DOT)), fill: Tone::Fill, border: Tone::Accent });
        let n = format!("{}", k + 1);
        let h = pen.measure(&n, small, 40.0).y;
        pen.text(c - vec2(0.0, h / 2.0), &n, small, Tone::Text, 40.0, Align::Center);
        before = Some(c.y + DOT / 2.0 + 3.0);
        y = ty.max(top + DOT) + 10.0;
        let hit = Hit::new(Rect::from_min_max(pos2(0.0, top - 3.0), pos2(avail, y - 6.0)), s.place(), "");
        pen.scene.hits.push(hit.goes(order(k, at_ms, text), "Clic: verlo en el visor"));
    }
    let alt = stops.iter().enumerate().map(|(k, s)| format!("{}. {} {}", k + 1, s.place(), s.said)).collect::<Vec<_>>().join("; ");
    Some(pen.done(vec2(avail, y - 4.0), format!("Recorrido. {title} {alt}")))
}

/// Una explicación en un dibujo: sin sus comillas de código.
fn label_keep(t: &str) -> String {
    t.replace(['`'], "").replace("**", "")
}

/// Dónde está de verdad una parada.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// El fichero, las líneas que se marcan y lo que hay que avisar.
    Here { path: PathBuf, lines: Option<(u32, u32)>, note: Option<String> },
    /// No se puede enseñar, y por qué.
    Lost(String),
}

/// Los nombres de código que la explicación pone entre comillas: con ellos se sabe si las líneas siguen siendo las que eran.
fn names(said: &str) -> Vec<String> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out: Vec<String> = vec![];
    for (k, t) in said.split('`').enumerate() {
        // De `Engine::show(id)`, `show`.
        let head = t.split(['(', '<', ' ', '=']).next().unwrap_or_default();
        let name = head.rsplit(|c| !word(c)).next().unwrap_or_default();
        if k % 2 == 1 && name.chars().count() >= 3 && !name.starts_with(|c: char| c.is_ascii_digit()) && !out.iter().any(|o| o == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// `name` sale en `line` como palabra entera.
fn says(line: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(name).any(|(i, _)| !line[..i].ends_with(word) && !line[i + name.len()..].starts_with(word))
}

/// Busca la parada dentro de `root`, la carpeta de la sesión. `since`: cuándo se escribió el mensaje. Mira el disco: en un hilo.
pub fn check(stop: &Stop, root: &Path, since: Option<SystemTime>) -> Found {
    let lost = |t: &str| Found::Lost(t.to_string());
    let asked = root.join(&stop.path);
    if !crate::plataforma::may_check_on_disk(Path::new(&stop.path)) {
        return lost("Esa ruta es de otro equipo.");
    }
    let Ok(home) = root.canonicalize() else { return lost("La carpeta de la sesión ya no existe.") };
    // Con los enlaces resueltos: uno de dentro puede llevar fuera.
    let Ok(path) = asked.canonicalize() else { return lost("Ese fichero ya no existe.") };
    if !path.starts_with(&home) {
        return lost("Ese fichero está fuera de la carpeta de la sesión: el recorrido no lo abre.");
    }
    if !path.is_file() {
        return lost("No es un fichero.");
    }
    // La ruta sin resolver, que es la que conoce el usuario, si es la misma.
    let shown = if asked.components().any(|c| c == std::path::Component::ParentDir) { path.clone() } else { asked };
    let changed = std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| since.is_some_and(|s| t > s + Duration::from_secs(2)));
    let here = |lines, note: Option<String>| Found::Here { path: shown.clone(), lines, note };
    let Some((a, b)) = stop.lines else { return here(None, None) };
    let Ok(bytes) = crate::viewer::read_up_to(&path, MAX_FILE) else { return here(Some((a, b)), None) };
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    let names = names(&stop.said);
    // Unas líneas de margen: contar mal por una o dos no es haber cambiado.
    let near = all.iter().skip((a as usize).saturating_sub(3)).take((b - a) as usize + 5);
    let fits = near.clone().any(|l| names.iter().any(|n| says(l, n)));
    if !names.is_empty() && !fits {
        // Lo más cerca posible de donde estaba, y mejor donde se define.
        let found = names.iter().find_map(|n| {
            let at = all.iter().enumerate().filter(|(_, l)| says(l, n));
            let far = |i: usize| (i as i64 + 1 - a as i64).unsigned_abs();
            at.min_by_key(|(i, l)| (!defines(l, n), far(*i))).map(|(i, _)| (n, i as u32 + 1))
        });
        if let Some((n, at)) = found {
            let to = (at + (b - a).min(60)).min(all.len() as u32);
            return here(Some((at, to)), Some(format!("«{n}» no está en las líneas {a}-{b}, sino en la {at}: se enseña ahí.")));
        }
    }
    let len = all.len() as u32;
    if a > len {
        return here(None, Some(format!("El fichero tiene {len} líneas y esta parada habla de la {a}. Ya no casa con él.")));
    }
    let note = if changed && !fits { Some("El fichero ha cambiado después de este mensaje: puede que estas ya no sean sus líneas.".to_string()) } else { None };
    here(Some((a, b.min(len))), note)
}

fn defines(line: &str, name: &str) -> bool {
    let before = line.split(name).next().unwrap_or_default().trim_end();
    ["fn", "def", "class", "struct", "enum", "trait", "impl", "function", "const", "let", "var", "type", "static", "mod", "interface", "func"].iter().any(|k| before.rsplit(char::is_whitespace).next() == Some(*k))
}

/// Un recorrido en marcha en el visor.
pub struct Tour {
    title: String,
    stops: Vec<Stop>,
    /// Las explicaciones, ya leídas.
    said: Vec<Vec<Span>>,
    pub at: usize,
    root: PathBuf,
    since: Option<SystemTime>,
    wait: Option<Receiver<Found>>,
    found: Option<Found>,
    /// Alto de la tarjeta en el último frame, para el hueco que deja el código.
    pub card_h: f32,
}

/// Lo que se ha pulsado en la tarjeta.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    To(usize),
    Close,
}

impl Tour {
    pub fn new(text: &str, at: usize, root: PathBuf, since: Option<SystemTime>) -> Option<Tour> {
        let (title, stops) = parse(text)?;
        let said = stops
            .iter()
            .map(|s| match crate::markdown::parse(&s.said).into_iter().next() {
                Some(Block::Para(mut spans)) => {
                    // La explicación no lleva enlaces: el clic es de los botones.
                    spans.iter_mut().for_each(|s| s.link = None);
                    spans
                }
                _ => vec![Span { text: s.said.clone(), ..Default::default() }],
            })
            .collect();
        Some(Tour { at: at.min(stops.len() - 1), title, stops, said, root, since, wait: None, found: None, card_h: 90.0 })
    }

    /// Va a una parada: la comprueba en un hilo y `poll` da el resultado.
    pub fn go(&mut self, to: usize, wake: Arc<dyn Fn() + Send + Sync>) {
        self.at = to.min(self.stops.len() - 1);
        self.found = None;
        let (tx, rx) = channel();
        let (stop, root, since) = (self.stops[self.at].clone(), self.root.clone(), self.since);
        let run = std::thread::Builder::new().name("arusty-recorrido".into()).spawn(move || {
            let _ = tx.send(check(&stop, &root, since));
            wake();
        });
        self.wait = run.is_ok().then_some(rx);
    }

    /// La parada recién comprobada, una vez.
    pub fn poll(&mut self) -> Option<Found> {
        let f = self.wait.as_ref()?.try_recv().ok()?;
        self.wait = None;
        self.found = Some(f.clone());
        Some(f)
    }

    /// Las líneas marcadas, si el visor enseña el fichero de esta parada.
    pub fn lines_in(&self, path: &Path) -> Option<(u32, u32)> {
        match &self.found {
            Some(Found::Here { path: p, lines, .. }) if p == path => *lines,
            _ => None,
        }
    }

    /// El visor enseña el fichero de esta parada (o no hay ninguno que enseñar).
    pub fn is_at(&self, path: &Path) -> bool {
        !matches!(&self.found, Some(Found::Here { path: p, .. }) if p != path)
    }

    /// La tecla pulsada: `Enter` o `J`, siguiente; `K`, anterior; `Esc`, salir.
    pub fn key(&self, ui: &egui::Ui) -> Option<Step> {
        use egui::Key;
        let on = |k: Key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        if on(Key::Escape) {
            Some(Step::Close)
        } else if on(Key::Enter) || on(Key::J) {
            Some(if self.at + 1 < self.stops.len() { Step::To(self.at + 1) } else { Step::Close })
        } else if on(Key::K) && self.at > 0 {
            Some(Step::To(self.at - 1))
        } else {
            None
        }
    }

    /// La tarjeta: por dónde va, la explicación, lo que no casa y los botones.
    pub fn card(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &Chrome, theme: &crate::config::Theme, away: bool) -> Option<Step> {
        let mut out = None;
        let (n, at) = (self.stops.len(), self.at);
        let stop = &self.stops[at];
        crate::module_view::style(ui, look, chrome);
        ui.spacing_mut().item_spacing = vec2(S2, S1);
        let weak = rgb(look.weak);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(format!("{} de {n}", at + 1)).size(SMALL).color(weak)).selectable(false));
                ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                    let title = if self.title.is_empty() { "Recorrido" } else { &self.title };
                    ui.add(egui::Label::new(RichText::new(title).size(TEXT).strong().color(rgb(look.fg))).truncate().selectable(false));
                });
            });
        });
        let place = RichText::new(stop.place()).monospace().size(SMALL).color(weak);
        ui.add(egui::Label::new(place).truncate());
        if !stop.said.is_empty() {
            crate::viewer::spans_ui(ui, &self.said[at], TEXT, false, true, theme);
        }
        let warn = |ui: &mut egui::Ui, t: &str| ui.add(egui::Label::new(RichText::new(t).size(SMALL).color(rgb(theme.ansi[3]))).wrap());
        match &self.found {
            Some(Found::Lost(why)) => drop(warn(ui, why)),
            Some(Found::Here { note: Some(t), .. }) => drop(warn(ui, t)),
            _ => {}
        }
        ui.horizontal_wrapped(|ui| {
            if away {
                if button(ui, look, "Volver a la parada", true).clicked() {
                    out = Some(Step::To(at));
                }
            } else {
                if button(ui, look, "Anterior", at > 0).on_hover_text("Tecla K").clicked() {
                    out = Some(Step::To(at - 1));
                }
                let last = at + 1 == n;
                if button_with(ui, look, if last { "Terminar" } else { "Siguiente" }, true, Some(crate::lienzo_draw::go_colors(look))).on_hover_text("Tecla Enter o J").clicked() {
                    out = Some(if last { Step::Close } else { Step::To(at + 1) });
                }
            }
            if button(ui, look, "Salir", true).on_hover_text("Tecla Esc").clicked() {
                out = Some(Step::Close);
            }
        });
        out
    }

    /// La tarjeta flotando sobre `at`, con su caja. Devuelve lo pulsado y guarda su alto.
    pub fn float(&mut self, ui: &mut egui::Ui, at: Rect, look: &Look, chrome: &Chrome, theme: &crate::config::Theme, away: bool) -> Option<Step> {
        let back = ui.painter().add(egui::Shape::Noop);
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(at.shrink2(vec2(S3, S2))).layout(egui::Layout::top_down(Align::Min)));
        inner.set_clip_rect(ui.clip_rect().intersect(at.expand(2.0)));
        let out = self.card(&mut inner, look, chrome, theme, away);
        let h = inner.min_rect().height() + S2 * 2.0;
        let rect = Rect::from_min_size(at.min, vec2(at.width(), h));
        let (fill, border): (Color32, Color32) = if look.skin.is_pixel() {
            (crate::conversation_view::pix::CLAUDE_BG, crate::conversation_view::pix::ACCENT)
        } else {
            (rgb(crate::themes::mix(look.bg, look.fg, 0.1)), rgb(look.accent))
        };
        let shape = if look.skin.is_pixel() {
            crate::skins::pixel_box(rect, fill, border, false)
        } else {
            egui::Shape::Rect(egui::epaint::RectShape::new(rect, look.radius, fill, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside))
        };
        ui.painter().set(back, shape);
        // Un clic en la tarjeta no es un clic en el código de debajo.
        if (h - self.card_h).abs() > 0.5 {
            self.card_h = h;
            ui.ctx().request_repaint();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(path: &str, lines: Option<(u32, u32)>, said: &str) -> Stop {
        Stop { path: path.into(), lines, said: said.into() }
    }

    #[test]
    fn paradas_como_las_escribe_claude() {
        let (title, s) = parse("# Cómo llega un mensaje\nsrc/chat.rs:120-140 | Lee la línea con `on_line`\nsrc/app.rs:30 | Lo pinta").unwrap();
        assert_eq!(title, "Cómo llega un mensaje");
        assert_eq!(s, [stop("src/chat.rs", Some((120, 140)), "Lee la línea con `on_line`"), stop("src/app.rs", Some((30, 30)), "Lo pinta")]);
        // Numeradas, con comillas, con raya, con la explicación debajo o con las líneas al estilo de GitHub.
        let (_, s) = parse("1. `src/a b.rs:3–9` — Uno\n   sigue\n2. **src/c.rs#L5-L7**: dos\n- ./main.py:0 cero\n- LEEME.md").unwrap();
        assert_eq!(s[0], stop("src/a b.rs", Some((3, 9)), "Uno sigue"));
        assert_eq!(s[1], stop("src/c.rs", Some((5, 7)), "dos"));
        assert_eq!((s[3].path.as_str(), s[3].lines), ("LEEME.md", None));
        assert_eq!(parse("src/a.rs:9-3 | al revés").unwrap().1[0].lines, Some((3, 9)));
        // Lo que no es un recorrido sale como código.
        assert!(parse("").is_none() && parse("hola\nadiós").is_none() && parse(&"a.rs:1 | x\n".repeat(MAX_STOPS + 1)).is_none());
        assert!(parse("https://x.com/a.rs | x").is_none());
        assert!(parse(&format!("a.rs:1 | {}", "x".repeat(50_000))).unwrap().1[0].said.len() < 3000);
    }

    /// Una carpeta de sesión con un fichero de 30 líneas, y otro fuera.
    fn place(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arusty-recorrido-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dentro/src")).unwrap();
        let text: String = (1..=30).map(|n| if n == 20 { "fn lee_linea(x: u32) {\n".to_string() } else { format!("// {n}\n") }).collect();
        std::fs::write(dir.join("dentro/src/a.rs"), text).unwrap();
        std::fs::write(dir.join("fuera.rs"), "secreto\n").unwrap();
        dir
    }

    #[test]
    fn una_parada_dice_si_no_casa_con_el_fichero() {
        let dir = place("casa");
        let root = dir.join("dentro");
        let see = |s: Stop, since| check(&s, &root, since);
        let here = |s: Stop| match see(s, None) {
            Found::Here { lines, note, .. } => (lines, note),
            Found::Lost(e) => panic!("{e}"),
        };
        assert_eq!(here(stop("src/a.rs", Some((19, 22)), "Aquí `lee_linea()` empieza")), (Some((19, 22)), None));
        assert_eq!(here(stop("src/a.rs", Some((3, 5)), "sin nombres")), (Some((3, 5)), None));
        // Lo que nombra está en otra línea: se va allí y se dice.
        let (lines, note) = here(stop("src/a.rs", Some((3, 5)), "Aquí `Lector::lee_linea(x)` empieza"));
        assert_eq!(lines, Some((20, 22)));
        assert!(note.unwrap().contains("«lee_linea» no está en las líneas 3-5, sino en la 20"));
        let (lines, note) = here(stop("src/a.rs", Some((300, 310)), "x"));
        assert!(lines.is_none() && note.unwrap().contains("30 líneas"));
        assert_eq!(here(stop("src/a.rs", Some((28, 99)), "x")).0, Some((28, 30)));
        // Cambió después del mensaje y no hay con qué saber si son las mismas.
        let Found::Here { note, .. } = see(stop("src/a.rs", Some((3, 5)), "x"), Some(SystemTime::now() - Duration::from_secs(3600))) else { panic!() };
        assert!(note.unwrap().contains("ha cambiado"));
        assert_eq!(see(stop("src/no.rs", None, ""), None), Found::Lost("Ese fichero ya no existe.".into()));
        assert_eq!(see(stop("src", None, ""), None), Found::Lost("No es un fichero.".into()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn solo_dentro_de_la_carpeta_de_la_sesion() {
        let dir = place("fuera");
        let root = dir.join("dentro");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("fuera.rs"), root.join("enlace.rs")).unwrap();
        let mut out = vec!["../fuera.rs".to_string(), dir.join("fuera.rs").display().to_string(), "src/../../fuera.rs".into()];
        if cfg!(unix) {
            out.extend(["enlace.rs".into(), "/etc/passwd".into()]);
        }
        for p in out {
            assert!(matches!(check(&stop(&p, None, ""), &root, None), Found::Lost(e) if e.contains("fuera de la carpeta")), "{p}");
        }
        // Absoluta, pero de dentro.
        assert!(matches!(check(&stop(&root.join("src/a.rs").display().to_string(), Some((1, 2)), ""), &root, None), Found::Here { .. }));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn que_nombres_se_buscan() {
        assert_eq!(names("El `Engine::show(id, on)` llama a `p.reset()` y `x`, con `90` y `lee_uso`"), ["show", "reset", "lee_uso"]);
        assert!(says("  lee_uso(a)", "lee_uso") && !says("relee_uso(a)", "lee_uso") && !says("lee_usos", "lee_uso"));
    }
}
