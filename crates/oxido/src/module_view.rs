//! Panel de un módulo personal: un hilo ejecuta su `leer` cada `cada` segundos y deja los bloques en `Shared`.
// TODO(tarea 5): quitar cuando app.rs use el módulo
#![allow(dead_code)]

use crate::modules::{Block, Module, State};
use crate::viewer::rgb;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Tiempo máximo de una lectura de `leer`.
pub const LEER_TIMEOUT: Duration = Duration::from_secs(30);
/// Paso de las esperas del hilo: lo que tarda en ver la parada o `refresh`.
const STEP: Duration = Duration::from_millis(100);

/// Ejecuta `leer` en `module.dir` y lee sus bloques. Lo corta si pasa de `timeout`.
pub fn read_once(module: &Module, timeout: Duration) -> Result<Vec<Block>, String> {
    read_until(module, timeout, &AtomicBool::new(false))
}

/// `read_once` que además corta `leer` en cuanto `stop` vale `true`.
fn read_until(module: &Module, timeout: Duration, stop: &AtomicBool) -> Result<Vec<Block>, String> {
    let argv = module.read.as_deref().ok_or("el módulo no tiene `leer`")?;
    let run = crate::bang::spawn_argv(argv, &module.dir, || {}).map_err(|e| format!("no se pudo lanzar `{}`: {e}", argv[0]))?;
    let start = Instant::now();
    // ponytail: sondeo cada 20 ms mientras corre `leer`; un canal en `wake` si llega a importar.
    while !run.done() {
        if stop.load(Ordering::Relaxed) {
            // Al soltarse, `Run` manda SIGTERM y, a los 2 s, SIGKILL.
            return Err("parado".into());
        }
        if start.elapsed() > timeout {
            // SIGTERM y, si en 0,5 s no ha salido, SIGKILL.
            run.kill();
            for _ in 0..25 {
                if run.done() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            run.kill();
            let s = run.state.lock().map(|s| s.err.clone()).unwrap_or_default();
            return Err(format!("tardó más de {} s{}", timeout.as_secs(), tail(&s)));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let s = run.state.lock().map_err(|_| "estado envenenado")?;
    match s.code {
        Some(0) => crate::modules::parse_output(&s.out),
        code => Err(format!("salió con código {}{}", code.unwrap_or(-1), tail(&s.err))),
    }
}

/// Las últimas 5 líneas de stderr, tras un salto de línea; vacío si no hay.
fn tail(err: &str) -> String {
    let lines: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
    let last = &lines[lines.len().saturating_sub(5)..];
    if last.is_empty() { String::new() } else { format!("\n{}", last.join("\n")) }
}

/// Lo que comparten el hilo de lectura y la interfaz.
pub struct Shared {
    pub module: Result<Module, String>,
    pub blocks: Vec<Block>,
    pub error: Option<String>,
    pub read_at: Option<Instant>,
    pub reading: bool,
}

pub struct ModulePane {
    path: PathBuf,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    now: Arc<AtomicBool>,
}

impl ModulePane {
    pub fn new(path: PathBuf, wake: impl Fn() + Send + Sync + Clone + 'static) -> ModulePane {
        let pane = ModulePane::idle(path);
        let (path, shared, stop, now) = (pane.path.clone(), pane.shared.clone(), pane.stop.clone(), pane.now.clone());
        std::thread::Builder::new()
            .name("oxido-modulo".into())
            .spawn(move || run(&path, &shared, &stop, &now, wake))
            .expect("hilo del módulo");
        pane
    }

    /// Panel sin hilo: el estado inicial.
    fn idle(path: PathBuf) -> ModulePane {
        let shared = Shared { module: Err(String::new()), blocks: vec![], error: None, read_at: None, reading: true };
        ModulePane { path, shared: Arc::new(Mutex::new(shared)), stop: Default::default(), now: Default::default() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// El `nombre` del módulo o, si el fichero falla, el nombre del fichero sin `.toml`.
    pub fn name(&self) -> String {
        self.shared().module.as_ref().map(|m| m.name.clone()).unwrap_or_else(|_| stem(&self.path))
    }

    pub fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Lee ya, sin esperar a `cada`.
    pub fn refresh(&self) {
        self.now.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn with_shared(path: PathBuf, shared: Shared) -> ModulePane {
        let pane = ModulePane::idle(path);
        *pane.shared() = shared;
        pane
    }

    /// Pinta el panel: cabecera con el nombre y la antigüedad, la línea de error y los bloques. Sin E/S.
    pub fn ui(&mut self, ui: &mut egui::Ui, look: &crate::skins::Look, chrome: &crate::skins::Chrome, focused: bool) {
        use crate::themes::scale::{RADIUS, S1, S2};
        use egui::RichText;
        let name = self.name();
        let s = self.shared();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, rgb(look.bg));
        let border = if focused { look.accent } else { look.weak };
        ui.painter().rect_stroke(rect.shrink(S1 / 2.0), RADIUS, egui::Stroke::new(1.0, rgb(border)), egui::StrokeKind::Inside);
        if look.mono {
            for font in ui.style_mut().text_styles.values_mut() {
                font.family = egui::FontFamily::Monospace;
            }
        }
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(S2)));
        ui.horizontal(|ui| {
            ui.label(RichText::new(&name).color(rgb(look.fg)).strong());
            let age = match s.read_at {
                None if s.reading => "leyendo…".to_string(),
                None => String::new(),
                Some(t) => format!("hace {} s", t.elapsed().as_secs()),
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(RichText::new(age).color(rgb(look.weak))));
        });
        if s.read_at.is_some() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        ui.separator();
        if let Err(e) = &s.module {
            ui.label(RichText::new(e).color(rgb(look.error)));
            return;
        }
        if let Some(e) = &s.error {
            ui.label(RichText::new(e).color(rgb(look.error)));
        }
        // Con error, los últimos bloques buenos van atenuados.
        let tone = |c: crate::config::Rgb| if s.error.is_some() { rgb(c).gamma_multiply(0.5) } else { rgb(c) };
        let state = |st: State, normal: crate::config::Rgb| match st {
            State::Normal => tone(normal),
            State::Ok => tone(chrome.run),
            State::Warn => tone(chrome.wait),
            State::Error => tone(look.error),
        };
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut ui, |ui| {
            let per_row = (ui.available_width() / 160.0).max(1.0) as usize;
            for row in crate::modules::layout(&s.blocks, per_row) {
                let w = (ui.available_width() - S2 * (row.len() - 1) as f32) / row.len() as f32;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = S2;
                    for i in row {
                        ui.allocate_ui(egui::vec2(w, 0.0), |ui| {
                            ui.set_width(w);
                            ui.vertical(|ui| block_ui(ui, &s.blocks[i], i, look, &tone, &state));
                        });
                    }
                });
                ui.add_space(S2);
            }
        });
    }
}

/// Un bloque en el ancho de `ui`. `tone` atenúa un color si hay error y `state` da el color de un estado.
fn block_ui(
    ui: &mut egui::Ui,
    block: &Block,
    id: usize,
    look: &crate::skins::Look,
    tone: &dyn Fn(crate::config::Rgb) -> egui::Color32,
    state: &dyn Fn(State, crate::config::Rgb) -> egui::Color32,
) {
    use crate::themes::scale::{S1, S2, TEXT};
    use egui::RichText;
    let title = |ui: &mut egui::Ui, t: &str| {
        if !t.is_empty() {
            ui.label(RichText::new(t).color(tone(look.weak)));
        }
    };
    match block {
        Block::Figure { title: t, value, state: st } => {
            title(ui, t);
            ui.label(RichText::new(value).size(TEXT * 2.0).color(state(*st, look.fg)));
        }
        Block::Bar { title: t, value, text, state: st } => {
            title(ui, t);
            // `[|||||     ] 62 %` con las celdas que caben antes del texto.
            let font = egui::FontId::monospace(TEXT);
            let char_w = ui.painter().layout_no_wrap("0".into(), font.clone(), tone(look.fg)).size().x;
            let text = text.as_deref().map(|t| format!(" {t}")).unwrap_or_default();
            let cells = ((ui.available_width() / char_w) as usize).saturating_sub(2 + text.chars().count()).max(4);
            let (full, empty) = crate::sidebar::meter(value * 100.0, cells);
            let mut job = egui::text::LayoutJob::default();
            for (part, color) in
                [("[".into(), tone(look.weak)), ("|".repeat(full), state(*st, look.accent)), (" ".repeat(empty), tone(look.weak)), ("]".into(), tone(look.weak)), (text, tone(look.fg))]
            {
                job.append(&part, 0.0, egui::TextFormat::simple(font.clone(), color));
            }
            ui.label(job);
        }
        Block::Parts { title: t, parts, state: _ } => {
            title(ui, t);
            // Franjas seguidas, cada una con su nombre dentro y un color en ciclo.
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), TEXT + S2), egui::Sense::hover());
            // `look.accent`, `chrome.run` y `chrome.wait`.
            let colors = [tone(look.accent), state(State::Ok, look.fg), state(State::Warn, look.fg)];
            let mut x = rect.min.x;
            for (k, (name, v)) in parts.iter().enumerate() {
                let stripe = egui::Rect::from_min_max(egui::pos2(x, rect.min.y), egui::pos2((x + rect.width() * v).min(rect.max.x), rect.max.y));
                x = stripe.max.x;
                let painter = ui.painter().with_clip_rect(stripe);
                painter.rect_filled(stripe, 0.0, colors[k % colors.len()]);
                painter.text(stripe.left_center() + egui::vec2(S1, 0.0), egui::Align2::LEFT_CENTER, name, egui::FontId::monospace(TEXT), tone(look.bg));
            }
        }
        Block::Table { title: t, columns, rows, state: st } => {
            title(ui, t);
            egui::Grid::new(("modulo-tabla", id)).spacing(egui::vec2(S2 * 2.0, S1)).show(ui, |ui| {
                for c in columns {
                    ui.label(RichText::new(c).monospace().color(tone(look.weak)).strong());
                }
                ui.end_row();
                for row in rows {
                    for cell in row {
                        ui.label(RichText::new(cell).monospace().color(state(*st, look.fg)));
                    }
                    ui.end_row();
                }
            });
        }
        Block::Unknown(kind) => {
            ui.label(RichText::new(format!("bloque desconocido: {kind}")).color(tone(look.weak)));
        }
    }
}

impl Drop for ModulePane {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// El bucle del hilo: relee el `.toml` si cambia, ejecuta `leer` y espera `cada`.
fn run(path: &Path, shared: &Mutex<Shared>, stop: &AtomicBool, now: &AtomicBool, wake: impl Fn()) {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    let mut modified: Option<SystemTime> = None;
    while !stop.load(Ordering::Relaxed) {
        now.store(false, Ordering::Relaxed);
        let changed = match std::fs::metadata(path).and_then(|m| m.modified()) {
            Err(e) => {
                modified = None;
                Some(Err(format!("no se puede leer {}: {e}", path.display())))
            }
            Ok(t) if modified != Some(t) => {
                modified = Some(t);
                Some(
                    std::fs::read_to_string(path)
                        .map_err(|e| format!("no se puede leer {}: {e}", path.display()))
                        .and_then(|text| crate::modules::parse(&text, &stem(path), &home)),
                )
            }
            Ok(_) => None,
        };
        let module = {
            let mut s = lock();
            if let Some(m) = changed
                && m != s.module
            {
                s.module = m;
                drop(s);
                wake();
                s = lock();
            }
            s.module.clone()
        };
        if let Ok(m) = &module
            && m.read.is_some()
        {
            lock().reading = true;
            let result = read_until(m, LEER_TIMEOUT, stop);
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let mut s = lock();
            let before = (s.blocks.clone(), s.error.clone());
            match result {
                Ok(blocks) => (s.blocks, s.error) = (blocks, None),
                Err(e) => s.error = Some(e),
            }
            (s.read_at, s.reading) = (Some(Instant::now()), false);
            let changed = before != (s.blocks.clone(), s.error.clone());
            drop(s);
            if changed {
                wake();
            }
        } else {
            lock().reading = false;
        }
        // Con el fichero roto se vuelve a mirar cada segundo: arreglarlo se ve enseguida.
        let every = module.as_ref().map_or(Duration::from_secs(1), |m| m.every);
        let until = Instant::now() + every;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) && !now.load(Ordering::Relaxed) {
            std::thread::sleep(STEP);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::parse;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn espera(cond: impl Fn() -> bool, plazo: Duration) {
        let t = Instant::now();
        while !cond() {
            assert!(t.elapsed() < plazo, "no se cumplió en {plazo:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn carpeta(nombre: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oxido-module-view-{nombre}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const UN_BLOQUE: &str = r#"echo '{"bloques":[{"tipo":"cifra","valor":"3"}]}'"#;

    fn modulo(dir: &Path, sh: &str) -> PathBuf {
        let path = dir.join("modulo.toml");
        let sh = sh.replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(&path, format!("cada = 1\nleer = [\"sh\", \"-c\", \"{sh}\"]\n")).unwrap();
        path
    }

    #[test]
    fn lee_y_pinta_los_bloques() {
        let path = modulo(&carpeta("lee"), UN_BLOQUE);
        let pane = ModulePane::new(path, || {});
        espera(|| !pane.shared().blocks.is_empty(), Duration::from_secs(3));
        assert_eq!(pane.name(), "modulo");
        assert!(pane.shared().error.is_none());
    }

    #[test]
    fn leer_que_falla_conserva_los_bloques() {
        let dir = carpeta("falla");
        let marca = dir.join("marca");
        let sh = format!("if [ -e {m} ]; then echo roto >&2; exit 3; fi; touch {m}; {UN_BLOQUE}", m = marca.display());
        let pane = ModulePane::new(modulo(&dir, &sh), || {});
        espera(
            || pane.shared().error.as_deref().is_some_and(|e| e.contains("código 3") && e.contains("roto")),
            Duration::from_secs(4),
        );
        assert_eq!(pane.shared().blocks.len(), 1);
    }

    #[test]
    fn leer_que_no_acaba_se_corta() {
        let m = parse("leer = [\"sh\", \"-c\", \"yes\"]", "m", Path::new("/")).unwrap();
        let t = Instant::now();
        let err = read_once(&m, Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("tardó") && t.elapsed() < Duration::from_secs(3), "{err} {:?}", t.elapsed());
    }

    #[test]
    fn toml_roto_conserva_los_bloques() {
        let path = modulo(&carpeta("roto"), UN_BLOQUE);
        let pane = ModulePane::new(path.clone(), || {});
        espera(|| !pane.shared().blocks.is_empty(), Duration::from_secs(3));
        let texto = std::fs::read_to_string(&path).unwrap();
        // Otra fecha de modificación aunque el sistema de ficheros redondee.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, format!("{texto}confirmr = true\n")).unwrap();
        espera(|| pane.shared().module.as_ref().is_err_and(|e| e.contains("confirmr")), Duration::from_secs(4));
        assert_eq!(pane.shared().blocks.len(), 1);
    }

    fn textos(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| textos(s, out)),
            _ => {}
        }
    }

    #[test]
    fn pinta_sin_errores_con_todos_los_bloques() {
        let json = r#"{"bloques": [
          {"tipo": "cifra", "titulo": "En marcha", "valor": "3", "estado": "ok"},
          {"tipo": "barra", "titulo": "Disco", "valor": 0.62, "texto": "62 %", "estado": "aviso"},
          {"tipo": "barra", "titulo": "Reparto", "partes": [{"nombre": "A", "valor": 0.9}, {"nombre": "B", "valor": 0.1}]},
          {"tipo": "tabla", "columnas": ["Nombre", "Estado"], "filas": [["web", "arriba"], ["cola", "parado"]]},
          {"tipo": "grafico"}
        ]}"#;
        let module = parse("leer = [\"true\"]", "modulo", Path::new("/"));
        let shared = Shared {
            module,
            blocks: crate::modules::parse_output(json).unwrap(),
            error: Some("salió con código 1".into()),
            read_at: Some(Instant::now()),
            reading: false,
        };
        let mut pane = ModulePane::with_shared(PathBuf::from("/x/modulo.toml"), shared);
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let skin = crate::skins::Skin::Clasico;
        let (look, chrome) = (crate::skins::look(skin, &theme, &pal), crate::skins::chrome(skin, &theme, &pal));
        let ctx = egui::Context::default();
        let mut text = String::new();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| pane.ui(ui, &look, &chrome, true));
            out.textures_delta.clear();
            text.clear();
            out.shapes.iter().for_each(|c| textos(&c.shape, &mut text));
        }
        for want in ["En marcha", "62 %", "web", "bloque desconocido: grafico", "código 1"] {
            assert!(text.contains(want), "falta «{want}» en:\n{text}");
        }
    }

    #[test]
    fn fichero_borrado_da_error() {
        let pane = ModulePane::new(carpeta("borrado").join("no-existe.toml"), || {});
        espera(|| pane.shared().module.as_ref().is_err_and(|e| e.contains("no-existe.toml")), Duration::from_secs(2));
        assert_eq!(pane.name(), "no-existe");
    }
}
