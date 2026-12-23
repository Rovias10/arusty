//! Panel de una receta (`recipes::Recipe`): un hilo relee el `.md` cuando cambia y la interfaz pinta los campos, el
//! texto y una tarjeta por paso. Cada paso se lanza con un clic (`bang::spawn_argv_env`), uno a la vez por receta.

use crate::config::{Rgb, Theme};
use crate::modules::FieldKind;
use crate::module_view::{button_with, caption, style, title_ui};
use crate::recipes::{Part, Recipe, Shell, Step};
use crate::skins::{Chrome, Look, Skin};
use crate::viewer::rgb;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Cada cuánto mira el hilo la fecha del `.md`.
const CHECK_EVERY: Duration = Duration::from_secs(2);
/// Paso de las esperas del hilo: lo que tarda en ver la parada.
const STEP: Duration = Duration::from_millis(100);
/// Líneas que se pintan de cada flujo de salida («Copiar salida» copia la entera).
pub const OUTPUT_LINES: usize = 200;
/// Ancho de la ventana de confirmación, en fracción del de la ventana.
const CONFIRM_W: f32 = 0.5;

/// Lo que comparten el hilo de lectura y la interfaz.
pub struct Shared {
    pub recipe: Result<Recipe, String>,
}

/// Una ejecución de un paso: lo que se lanzó (para el registro) y su `Run`.
struct Out {
    title: String,
    argv: Vec<String>,
    dir: PathBuf,
    vars: Vec<(String, String)>,
    run: crate::bang::Run,
    /// La salida se ve desplegada. Abierta mientras corre; al acabar, solo si falló. Un clic la cambia.
    open: bool,
    /// Inicio de las últimas `OUTPUT_LINES` líneas de stdout y stderr, con la longitud con que se calculó.
    tails: [(usize, usize); 2],
}

/// Confirmación abierta de un paso `confirmar`: se ejecuta esto tal cual, aunque cambie el fichero.
struct Confirm {
    title: String,
    key: String,
    argv: Vec<String>,
    /// Lo que enseña la ventana (`recipes::shown_argv`).
    seen: Vec<String>,
    dir: PathBuf,
    vars: Vec<(String, String)>,
    shell: Shell,
    shown: Instant,
}

/// Aviso de la confirmación cuando la shell del bloque no para tras una orden que falla. `argv[0]` es el programa que
/// se lanza (`recipes::argv`): Windows PowerShell 5.1 (`powershell.exe`) ignora `$PSNativeCommandUseErrorActionPreference`.
fn warning(shell: Shell, argv: &[String]) -> Option<&'static str> {
    match shell {
        Shell::Fish => Some("fish no para tras una orden que falla"),
        Shell::Pwsh if argv.first().is_some_and(|p| p.to_lowercase().ends_with("powershell.exe")) => {
            Some("PowerShell 5.1 no para tras un programa que falla (instala pwsh 7)")
        }
        _ => None,
    }
}

pub struct RecipePane {
    /// Se pulsó la «×» de la cabecera: `App` cierra el panel tras pintarlo.
    pub close: bool,
    path: PathBuf,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// Variables del entorno de la pestaña (`envs::Env::process_vars`): van delante de las de los campos.
    tab_vars: Vec<(String, String)>,
    /// Etiqueta del entorno del panel («PROD»), para la cabecera.
    tag: Option<crate::envs::Tag>,
    /// Valores de los campos que se están escribiendo.
    values: HashMap<String, String>,
    /// Valores fijos de esta ejecución: se fijan al lanzar el primer paso, hasta «Empezar de nuevo».
    frozen: Option<Vec<(String, String)>>,
    /// Salida de cada paso, por el texto de su código: al releer, un paso que no cambió conserva la suya.
    // ponytail: dos pasos con el mismo código comparten salida; una clave por posición si llega a importar.
    outputs: HashMap<String, Out>,
    /// Código del paso que corre desde este panel (tiene la reserva `modules::claim`).
    held: Option<String>,
    /// Error al lanzar un paso: su código y el texto.
    error: Option<(String, String)>,
    form: Option<Confirm>,
    /// Clics simulados (números de paso desde 1) para las capturas: `ARUSTY_RECETA_PULSAR`, solo con `ARUSTY_SCREENSHOT`.
    pub auto: VecDeque<usize>,
}

impl RecipePane {
    /// Abre la receta de `path`. `tab_vars` y `tag`: el entorno de la pestaña, si tiene.
    pub fn new(path: PathBuf, tab_vars: Vec<(String, String)>, tag: Option<crate::envs::Tag>, wake: impl Fn() + Send + Sync + Clone + 'static) -> RecipePane {
        let mut pane = RecipePane::idle(path);
        (pane.tab_vars, pane.tag, pane.wake) = (tab_vars, tag, Arc::new(wake.clone()));
        let (path, shared, stop) = (pane.path.clone(), pane.shared.clone(), pane.stop.clone());
        std::thread::Builder::new().name("arusty-receta".into()).spawn(move || run(&path, &shared, &stop, wake)).expect("hilo de la receta");
        pane
    }

    fn idle(path: PathBuf) -> RecipePane {
        RecipePane {
            path,
            shared: Arc::new(Mutex::new(Shared { recipe: Err("leyendo…".into()) })),
            stop: Default::default(),
            wake: Arc::new(|| {}),
            tab_vars: vec![],
            tag: None,
            values: HashMap::new(),
            frozen: None,
            outputs: HashMap::new(),
            held: None,
            close: false,
            error: None,
            form: None,
            auto: VecDeque::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// El `nombre` de la receta o, si el fichero falla, el nombre del fichero sin `.md`.
    pub fn name(&self) -> String {
        self.shared().recipe.as_ref().map(|r| r.name.clone()).unwrap_or_else(|_| stem(&self.path))
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Clic en «Ejecutar» del paso `i` (índice entre los pasos): lo lanza o, con `confirmar`, abre la confirmación.
    fn click(&mut self, i: usize) -> Result<(), String> {
        let (step, dir, vars) = {
            let shared = self.shared.clone();
            let s = shared.lock().unwrap_or_else(|e| e.into_inner());
            let r = s.recipe.as_ref().map_err(|e| e.clone())?;
            let step = steps(r).nth(i).cloned().ok_or("el paso ya no existe")?;
            let vars = match &self.frozen {
                Some(v) if v.iter().map(|(k, _)| k).ne(r.fields.iter().map(|f| &f.id)) => {
                    return Err("los campos de la receta cambiaron: pulsa «Empezar de nuevo»".into());
                }
                Some(v) => v.clone(),
                None => {
                    fill_defaults(&mut self.values, &r.fields);
                    crate::recipes::env(&r.fields, &self.values)?
                }
            };
            (step, r.dir.clone(), vars)
        };
        let (argv, seen) = (crate::recipes::argv(&step), crate::recipes::shown_argv(&step));
        if step.confirm {
            self.form = Some(Confirm { title: step.title, key: step.code, argv, seen, dir, vars, shell: step.shell, shown: Instant::now() });
            return Ok(());
        }
        self.launch(step.title, step.code, (argv, seen), dir, vars)
    }

    /// Ejecuta `argv` en `dir` con `vars` si la receta no tiene otro paso en marcha. Fija los valores de la ejecución.
    /// `argv` es lo que se lanza y `seen`, lo que se enseña y se apunta en el registro (`recipes::shown_argv`).
    fn launch(&mut self, title: String, key: String, (argv, seen): (Vec<String>, Vec<String>), dir: PathBuf, vars: Vec<(String, String)>) -> Result<(), String> {
        if !crate::modules::claim(&self.path, &title) {
            return Err(format!("«{}» ya está en marcha", crate::modules::running(&self.path).unwrap_or_default()));
        }
        let wake = self.wake.clone();
        let all: Vec<(String, String)> = self.tab_vars.iter().chain(&vars).cloned().collect();
        match crate::bang::spawn_argv_env(&argv, &dir, &all, move || wake()) {
            Ok(run) => {
                self.frozen.get_or_insert_with(|| vars.clone());
                self.error = None;
                self.held = Some(key.clone());
                self.outputs.insert(key, Out { title, argv: seen, dir, vars, run, open: true, tails: [(0, 0); 2] });
                Ok(())
            }
            Err(e) => {
                crate::modules::release(&self.path);
                Err(format!("no se pudo lanzar `{}`: {e}", argv[0]))
            }
        }
    }

    /// «Ejecutar» de la confirmación: lanza lo que enseñó.
    fn confirm(&mut self) {
        if let Some(c) = self.form.take()
            && let Err(e) = self.launch(c.title, c.key.clone(), (c.argv, c.seen), c.dir, c.vars)
        {
            self.error = Some((c.key, e));
        }
    }

    /// «Empezar de nuevo»: borra las salidas y desbloquea los campos. No con un paso en marcha.
    fn restart(&mut self) {
        if self.held.is_none() {
            (self.frozen, self.error) = (None, None);
            self.outputs.clear();
        }
    }

    /// Si el paso de este panel acabó: suelta la reserva y apunta la ejecución en el registro (en un hilo). Lo
    /// llaman `ui` y `UserEvent::Recipe`.
    pub fn poll(&mut self) {
        let Some(out) = self.held.as_ref().and_then(|k| self.outputs.get_mut(k)) else { return };
        let s = out.run.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(code) = s.code else { return };
        let entry = crate::recipes::log_line(&crate::recipes::LogEntry {
            when: chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z").to_string(),
            title: &out.title,
            argv: &out.argv,
            dir: &out.dir,
            vars: &out.vars,
            code,
            out: &s.out,
            err: &s.err,
        });
        drop(s);
        out.open = code != 0;
        self.held = None;
        crate::modules::release(&self.path);
        if !cfg!(test) {
            let log = crate::recipes::log_path(&self.path);
            std::thread::spawn(move || {
                if let Err(e) = crate::recipes::append_log(&log, &entry) {
                    eprintln!("aviso: no se pudo escribir {}: {e}", log.display());
                }
            });
        }
    }

    /// `Esc`: cierra la confirmación o corta el paso en marcha (SIGTERM y, la segunda vez, SIGKILL).
    pub fn escape(&mut self) -> bool {
        if self.form.take().is_some() {
            return true;
        }
        match self.held.as_ref().and_then(|k| self.outputs.get(k)) {
            Some(out) => {
                out.run.kill();
                true
            }
            None => false,
        }
    }

    /// Pinta el panel: cabecera, campos, el texto y una tarjeta por paso, y la confirmación. Sin E/S.
    pub fn ui(&mut self, ui: &mut egui::Ui, theme: &Theme, look: &Look, chrome: &Chrome, focused: bool) {
        use crate::themes::scale::{S1, S2, SMALL};
        use egui::RichText;
        self.poll();
        if self.held.is_none() && self.form.is_none() && let Some(n) = self.auto.pop_front() {
            if let Err(e) = self.click(n.saturating_sub(1)) {
                eprintln!("aviso: ARUSTY_RECETA_PULSAR {n}: {e}");
            }
            ui.ctx().request_repaint();
        }
        // Como el chat: tema derivado con el fondo y el texto de la skin, para el Markdown.
        let mut theme = theme.clone();
        (theme.background, theme.foreground) = (look.bg, look.fg);
        let pal = crate::themes::palette(&theme);
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, rgb(look.bg));
        match look.skin {
            Skin::Retro => crate::skins::paint_scanlines(ui.painter(), rect),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::skins::paint_dots(look.skin, ui.ctx(), ui.painter(), rect),
            _ => {}
        }
        let border = if focused { look.accent } else { look.weak };
        let width = if look.skin.is_pixel() { crate::skins::PIXEL_BORDER } else { crate::themes::scale::LINE };
        ui.painter().rect_stroke(rect.shrink(S1 / 2.0), look.radius, egui::Stroke::new(width, rgb(border)), egui::StrokeKind::Inside);
        style(ui, look, chrome);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(S2)));
        let name = self.name();
        let shared = self.shared.clone();
        let s = shared.lock().unwrap_or_else(|e| e.into_inner());
        ui.horizontal(|ui| {
            let color = rgb(if look.skin == Skin::Retro { look.accent } else { look.fg });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.close |= crate::module_view::close_button(ui, look);
                if let Some(tag) = &self.tag {
                    ui.label(crate::skins::env_job(chrome, std::slice::from_ref(tag), false, SMALL));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| title_ui(ui, look, &name, color));
            });
        });
        let recipe = match &s.recipe {
            Ok(r) => r,
            Err(e) => {
                ui.label(RichText::new(e).color(rgb(if e == "leyendo…" { look.weak } else { look.error })));
                return;
            }
        };
        let mut restart = false;
        self.fields_ui(&mut ui, recipe, look, chrome, &mut restart);
        ui.separator();
        let busy = crate::modules::running(&self.path);
        let done: Vec<Option<i32>> = steps(recipe).map(|st| self.outputs.get(&st.code).and_then(|o| o.run.state.lock().ok()?.code)).collect();
        let next = crate::recipes::next_step(&done);
        let max_out = rect.height() / 3.0;
        let mut clicked = None;
        let mut toggled = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut ui, |ui| {
            let mut n = 0;
            for (k, part) in recipe.parts.iter().enumerate() {
                match part {
                    Part::Text(blocks) => {
                        for (j, b) in blocks.iter().enumerate() {
                            crate::viewer::block_ui(ui, k * 1000 + j, b, None, crate::themes::scale::TEXT, &theme, true, Some(look.skin));
                        }
                    }
                    Part::Step(step) => {
                        let ctx = StepCtx { look, chrome, theme: &theme, pal: &pal, next: next == Some(n), busy: busy.is_some(), max_out };
                        let error = self.error.as_ref().filter(|(key, _)| *key == step.code).map(|(_, e)| e.as_str());
                        match step_ui(ui, n, step, self.outputs.get_mut(&step.code), error, &ctx) {
                            Some(StepClick::Run) => clicked = Some(n),
                            Some(StepClick::Toggle) => toggled = Some(step.code.clone()),
                            None => {}
                        }
                        n += 1;
                        ui.add_space(S2);
                    }
                }
            }
        });
        if let Some(label) = &busy
            && self.held.is_none()
        {
            ui.label(RichText::new(caption(look, &format!("«{label}» corre en otro panel"))).color(rgb(look.weak)));
        }
        drop(s);
        if let Some(key) = toggled
            && let Some(o) = self.outputs.get_mut(&key)
        {
            o.open = !o.open;
        }
        if let Some(i) = clicked {
            let key = self.shared().recipe.as_ref().ok().and_then(|r| steps(r).nth(i).map(|s| s.code.clone())).unwrap_or_default();
            if let Err(e) = self.click(i) {
                self.error = Some((key, e));
            }
        }
        if restart {
            self.restart();
        }
        self.confirm_ui(&ui, &theme, &pal, look, chrome);
    }

    /// Los campos (atenuados con los valores fijos de la ejecución) y «Empezar de nuevo».
    fn fields_ui(&mut self, ui: &mut egui::Ui, recipe: &Recipe, look: &Look, chrome: &Chrome, restart: &mut bool) {
        use crate::themes::scale::{S1, S2};
        use egui::RichText;
        fill_defaults(&mut self.values, &recipe.fields);
        let frozen = self.frozen.is_some();
        if !recipe.fields.is_empty() {
            egui::Grid::new("receta-campos").num_columns(2).spacing(egui::vec2(S2, S1)).show(ui, |ui| {
                for f in &recipe.fields {
                    ui.label(RichText::new(caption(look, &f.label)).color(rgb(look.weak)));
                    let fixed = self.frozen.as_ref().and_then(|v| v.iter().find(|(k, _)| *k == f.id)).map(|(_, v)| v.clone());
                    let v = self.values.entry(f.id.clone()).or_default();
                    ui.add_enabled_ui(!frozen, |ui| match (&f.kind, fixed) {
                        (_, Some(fixed)) => {
                            ui.label(RichText::new(fixed).monospace().color(rgb(look.weak)));
                        }
                        (FieldKind::Text | FieldKind::Secret { .. }, None) => {
                            ui.text_edit_singleline(v);
                        }
                        (FieldKind::List(opts), None) => {
                            egui::ComboBox::from_id_salt(("receta-campo", &f.id)).selected_text(v.as_str()).show_ui(ui, |ui| {
                                for o in opts {
                                    ui.selectable_value(v, o.clone(), o);
                                }
                            });
                        }
                    });
                    ui.end_row();
                }
            });
        }
        ui.horizontal(|ui| {
            if (frozen || !self.outputs.is_empty())
                && button_with(ui, look, "Empezar de nuevo", self.held.is_none(), None).clicked_by(egui::PointerButton::Primary)
            {
                *restart = true;
            }
            if !frozen && let Err(e) = crate::recipes::env(&recipe.fields, &self.values) {
                ui.label(RichText::new(e).color(rgb(chrome_warn(chrome))));
            }
        });
    }

    /// Ventana de confirmación con el argv (un elemento por línea), la carpeta y las variables. Sus botones no
    /// aceptan clics hasta `CARD_KEYS_DELAY` después de abrirse, ni teclas nunca.
    fn confirm_ui(&mut self, ui: &egui::Ui, theme: &Theme, pal: &crate::themes::Palette, look: &Look, chrome: &Chrome) {
        use crate::themes::scale::{S1, S2};
        use egui::RichText;
        let Some(c) = &self.form else { return };
        let now = Instant::now();
        let ready = crate::chat_state::card_keys_ready(c.shown, now);
        if !ready {
            ui.ctx().request_repaint_after(crate::chat_state::CARD_KEYS_DELAY.saturating_sub(now - c.shown));
        }
        let border = match look.skin {
            Skin::Clasico => rgb(crate::skins::blue(theme)),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => rgb(look.error),
            _ => rgb(look.accent),
        };
        let mut answer = None;
        let modal = egui::Modal::new(ui.scope_id().with("receta-confirmar")).frame(egui::Frame::NONE).show(ui.ctx(), |ui| {
            // Ancho fijo: así el título y el código parten las líneas en vez de salirse del marco.
            ui.set_width(ui.ctx().content_rect().width() * CONFIRM_W);
            crate::chat_view::card(ui, (theme, pal, look), border, |ui| {
                style(ui, look, chrome);
                title_ui(ui, look, &format!("Confirmar: {}", c.title), border);
                ui.add_space(S1);
                for a in &c.seen {
                    ui.label(RichText::new(a).monospace().color(rgb(look.fg)));
                }
                ui.add_space(S1);
                ui.label(RichText::new(format!("carpeta: {}", c.dir.display())).monospace().color(rgb(look.weak)));
                for (k, v) in &c.vars {
                    ui.label(RichText::new(format!("{k}={v}")).monospace().color(rgb(look.weak)));
                }
                if let Some(w) = warning(c.shell, &c.argv) {
                    ui.label(RichText::new(caption(look, w)).color(rgb(chrome_warn(chrome))));
                }
                ui.add_space(S2);
                ui.horizontal(|ui| {
                    if button_with(ui, look, "Ejecutar", ready, None).clicked_by(egui::PointerButton::Primary) {
                        answer = Some(true);
                    }
                    if button_with(ui, look, "Cancelar", ready, None).clicked_by(egui::PointerButton::Primary) {
                        answer = Some(false);
                    }
                });
            });
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        match answer {
            Some(true) => self.confirm(),
            Some(false) => self.form = None,
            None => {}
        }
    }
}

/// Cada campo sin valor empieza con su `defecto`; una lista sin un `defecto` válido, con su primera opción.
fn fill_defaults(values: &mut HashMap<String, String>, fields: &[crate::modules::Field]) {
    for f in fields {
        values.entry(f.id.clone()).or_insert_with(|| match &f.kind {
            FieldKind::List(opts) if !opts.contains(&f.default) => opts[0].clone(),
            _ => f.default.clone(),
        });
    }
}

/// Color de aviso de la skin (el de «permiso»).
fn chrome_warn(chrome: &Chrome) -> Rgb {
    chrome.wait
}

fn steps(r: &Recipe) -> impl Iterator<Item = &Step> {
    r.parts.iter().filter_map(|p| if let Part::Step(s) = p { Some(s) } else { None })
}

/// Lo que comparte cada tarjeta de paso.
struct StepCtx<'a> {
    look: &'a Look,
    chrome: &'a Chrome,
    theme: &'a Theme,
    pal: &'a crate::themes::Palette,
    /// Es el «siguiente» paso: lleva el borde de acento.
    next: bool,
    /// La receta tiene un paso en marcha (en este panel o en otro).
    busy: bool,
    max_out: f32,
}

enum StepClick {
    Run,
    Toggle,
}

/// Inicio de las últimas `n` líneas de `s` (sin contar un salto de línea final).
pub fn tail_start(s: &str, n: usize) -> usize {
    let body = s.trim_end_matches('\n');
    body.rmatch_indices('\n').nth(n.saturating_sub(1)).map_or(0, |(i, _)| i + 1)
}

/// La tarjeta del paso `n`: título, marca y «Ejecutar»; su nota, su código y, debajo, su salida plegable.
fn step_ui(ui: &mut egui::Ui, n: usize, step: &Step, out: Option<&mut Out>, error: Option<&str>, c: &StepCtx) -> Option<StepClick> {
    use crate::conversation_view::{Mark, pix, tool_mark};
    use crate::themes::scale::{S1, S2};
    use egui::RichText;
    let look = c.look;
    let border = match (look.skin, c.next, step.confirm) {
        (Skin::Clasico, true, _) => rgb(crate::skins::blue(c.theme)),
        (Skin::Retro, true, _) => rgb(look.fg),
        (Skin::Pixel | Skin::PixelNew | Skin::Cosmic, true, _) => pix::USER_BORDER,
        (_, true, _) => rgb(look.accent),
        (Skin::Retro, false, true) => rgb(look.accent),
        (Skin::Retro, false, false) => crate::skins::retro::RULE,
        (Skin::Pixel | Skin::PixelNew | Skin::Cosmic, false, true) => rgb(look.error),
        (Skin::Pixel | Skin::PixelNew | Skin::Cosmic, false, false) => pix::tool_border(),
        _ => rgb(look.weak),
    };
    let mut click = None;
    let code = out.as_ref().and_then(|o| o.run.state.lock().ok()?.code);
    let running = out.is_some() && code.is_none();
    ui.push_id(("receta-paso", n), |ui| {
        crate::chat_view::card(ui, (c.theme, c.pal, look), border, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if look.skin == Skin::Retro { "▶ Ejecutar" } else { "Ejecutar" };
                    // «Clásico»: como la palabra de las teclas del pie (`sidebar::classic_footer_ui`).
                    let fill = (look.skin == Skin::Clasico).then(|| (rgb(c.chrome.band_bg), rgb(c.chrome.band_fg)));
                    if button_with(ui, look, label, !c.busy, fill).clicked_by(egui::PointerButton::Primary) {
                        click = Some(StepClick::Run);
                    }
                    if out.is_some() {
                        let (mark, color, num) = match code {
                            None => (Mark::Pending, look.weak, String::new()),
                            Some(0) => (Mark::Ok, c.chrome.run, String::new()),
                            Some(k) => (Mark::Err, look.error, format!(" {k}")),
                        };
                        if running {
                            ui.label(RichText::new("Esc").color(rgb(look.weak)));
                        }
                        ui.label(RichText::new(format!("{}{num}", tool_mark(mark))).monospace().color(rgb(color)));
                    }
                    if step.confirm {
                        ui.label(RichText::new(caption(look, "confirma")).color(rgb(chrome_warn(c.chrome))));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let color = rgb(if look.skin == Skin::Retro { look.accent } else { look.fg });
                        title_ui(ui, look, &step.title, color);
                    });
                });
            });
            for (j, b) in step.note.iter().enumerate() {
                crate::viewer::block_ui(ui, j, b, None, crate::themes::scale::TEXT, c.theme, true, Some(look.skin));
            }
            // El código: en «Terminal», cada línea con `$ ` delante.
            let code_text = if look.skin == Skin::Terminal {
                step.code.trim_end().lines().map(|l| format!("$ {l}")).collect::<Vec<_>>().join("\n")
            } else {
                step.code.trim_end().to_string()
            };
            ui.add(egui::Label::new(RichText::new(code_text).monospace().color(rgb(look.fg))).wrap());
            if let Some(e) = error {
                ui.label(RichText::new(e).color(rgb(look.error)));
            }
            let Some(out) = out else { return };
            ui.add_space(S1);
            let s = out.run.state.lock().unwrap_or_else(|e| e.into_inner());
            let lines = s.out.lines().count() + s.err.lines().count();
            let open = out.open || running;
            let header = egui::CollapsingHeader::new(RichText::new(caption(look, &if lines == 1 { "salida (1 línea)".to_string() } else { format!("salida ({lines} líneas)") })).color(rgb(look.weak)))
                .id_salt(("receta-salida", n))
                .open(Some(open))
                .show(ui, |ui| {
                    for (k, (text, color)) in [(&s.out, look.fg), (&s.err, look.weak)].into_iter().enumerate() {
                        // El inicio de las últimas líneas se calcula solo cuando llega texto, no en cada frame.
                        if out.tails[k].0 != text.len() {
                            out.tails[k] = (text.len(), tail_start(text, OUTPUT_LINES));
                        }
                        let shown = &text[out.tails[k].1..];
                        if !shown.is_empty() {
                            egui::ScrollArea::vertical().id_salt(("receta-flujo", n, k)).max_height(c.max_out).stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
                                ui.add(egui::Label::new(RichText::new(shown.trim_end()).monospace().color(rgb(color))).wrap());
                            });
                        }
                    }
                    ui.add_space(S2);
                    if button_with(ui, look, "Copiar salida", true, None).clicked_by(egui::PointerButton::Primary) {
                        let all = if s.err.is_empty() { s.out.clone() } else { format!("{}{}", s.out, s.err) };
                        ui.ctx().copy_text(all);
                    }
                });
            if header.header_response.clicked_by(egui::PointerButton::Primary) && !running {
                click = Some(StepClick::Toggle);
            }
        });
    });
    click
}

impl Drop for RecipePane {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Primero se corta el paso (`Run::drop`) y después se suelta la reserva.
        self.outputs.clear();
        if self.held.is_some() {
            crate::modules::release(&self.path);
        }
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// El bucle del hilo: cada `CHECK_EVERY` mira la fecha del `.md` y, si cambió, lo relee y lo parte en pasos.
fn run(path: &Path, shared: &Mutex<Shared>, stop: &AtomicBool, wake: impl Fn()) {
    let home = std::env::home_dir().map(std::path::PathBuf::into_os_string).map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let mut modified: Option<SystemTime> = None;
    let mut first = true;
    while !stop.load(Ordering::Relaxed) {
        let read = match std::fs::metadata(path).and_then(|m| m.modified()) {
            Err(e) => {
                modified = None;
                Some(Err(format!("no se puede leer {}: {e}", path.display())))
            }
            Ok(t) if modified != Some(t) => {
                modified = Some(t);
                Some(crate::recipes::read(path).and_then(|text| crate::recipes::parse(&text, &stem(path), &home)))
            }
            Ok(_) => None,
        };
        if let Some(r) = read {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if first || r != s.recipe {
                s.recipe = r;
                drop(s);
                wake();
            }
            first = false;
        }
        let until = Instant::now() + CHECK_EVERY;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(STEP);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipes::parse;

    fn espera(mut cond: impl FnMut() -> bool) {
        let t = Instant::now();
        while !cond() {
            assert!(t.elapsed() < Duration::from_secs(5), "no se cumplió en 5 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn el_aviso_de_shell_que_no_para() {
        let v = |p: &str| vec![p.to_string(), "-NoProfile".into()];
        assert!(warning(Shell::Fish, &v("fish")).is_some());
        assert!(warning(Shell::Pwsh, &v("powershell.exe")).is_some());
        assert!(warning(Shell::Pwsh, &v(r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\POWERSHELL.EXE")).is_some());
        assert!(warning(Shell::Pwsh, &v("pwsh")).is_none());
        assert!(warning(Shell::Pwsh, &v(r"C:\Program Files\PowerShell\7\pwsh.exe")).is_none());
        assert!(warning(Shell::Sh, &v("sh")).is_none());
    }

    const RECETA: &str = "+++\n[[campo]]\nid = \"d\"\netiqueta = \"D\"\ntipo = \"lista\"\nopciones = [\"azul\", \"verde\"]\n+++\n\
        ## Uno\n```sh\nprintf \"uno $d\"\n```\n## Dos\n```sh\nprintf \"dos $d\"\n```\n## Tres\n```sh confirmar\nprintf \"tres $d\"\n```\n";

    fn panel(nombre: &str, texto: &str) -> RecipePane {
        let pane = RecipePane::idle(PathBuf::from(format!("/x/{nombre}-{}.md", std::process::id())));
        pane.shared().recipe = parse(texto, nombre, Path::new("/tmp"));
        pane
    }

    #[cfg(unix)]
    fn salida(pane: &RecipePane, i: usize) -> Option<(String, Option<i32>)> {
        let s = pane.shared();
        let key = steps(s.recipe.as_ref().unwrap()).nth(i)?.code.clone();
        let st = pane.outputs.get(&key)?.run.state.lock().unwrap();
        Some((st.out.clone(), st.code))
    }

    #[cfg(unix)]
    fn acaba(pane: &mut RecipePane, i: usize) {
        espera(|| {
            pane.poll();
            salida(pane, i).is_some_and(|(_, c)| c.is_some()) && pane.held.is_none()
        });
    }

    #[cfg(unix)]
    #[test]
    fn los_valores_quedan_fijos_hasta_empezar_de_nuevo() {
        let mut pane = panel("fijos", RECETA);
        pane.values.insert("d".into(), "verde".into());
        pane.click(0).unwrap();
        acaba(&mut pane, 0);
        pane.values.insert("d".into(), "azul".into());
        pane.click(1).unwrap();
        acaba(&mut pane, 1);
        assert_eq!(salida(&pane, 1).unwrap().0, "dos verde", "el paso 2 corre con los valores del paso 1");
        pane.restart();
        assert!(pane.frozen.is_none() && pane.outputs.is_empty());
        pane.click(1).unwrap();
        acaba(&mut pane, 1);
        assert_eq!(salida(&pane, 1).unwrap().0, "dos azul");
    }

    #[cfg(unix)]
    #[test]
    fn la_confirmacion_ejecuta_lo_que_enseno() {
        let mut pane = panel("confirma", RECETA);
        pane.values.insert("d".into(), "verde".into());
        pane.click(2).unwrap();
        assert!(pane.form.is_some() && pane.outputs.is_empty(), "un paso confirmar no corre sin la confirmación");
        // El fichero cambia con la ventana abierta.
        pane.shared().recipe = parse(&RECETA.replace("tres $d", "otro"), "confirma", Path::new("/tmp"));
        let key = pane.form.as_ref().unwrap().key.clone();
        pane.confirm();
        espera(|| pane.outputs.get(&key).is_some_and(|o| o.run.done()));
        assert_eq!(pane.outputs[&key].run.state.lock().unwrap().out, "tres verde");
    }

    #[test]
    fn esc_cierra_la_confirmacion() {
        let mut pane = panel("esc", RECETA);
        pane.click(2).unwrap();
        assert!(pane.escape());
        assert!(pane.form.is_none());
        assert!(!pane.escape(), "sin nada en marcha");
    }

    #[cfg(unix)]
    #[test]
    fn un_paso_a_la_vez_entre_paneles() {
        let texto = "```sh\nsleep 30\n```\n";
        let mut primero = panel("dos", texto);
        let mut segundo = RecipePane::idle(primero.path.clone());
        segundo.shared().recipe = parse(texto, "dos", Path::new("/tmp"));
        primero.click(0).unwrap();
        assert!(segundo.click(0).unwrap_err().contains("en marcha"));
        assert!(primero.escape(), "Esc corta el paso");
        espera(|| {
            primero.poll();
            primero.held.is_none()
        });
        assert_eq!(salida(&primero, 0).unwrap().1, Some(-1));
        segundo.click(0).unwrap();
        // Soltar `segundo` mata su `sleep` y suelta la reserva.
        drop(segundo);
        assert!(crate::modules::running(&primero.path).is_none());
    }

    #[test]
    fn campos_invalidos_no_lanzan() {
        let texto = "+++\n[[campo]]\nid = \"v\"\netiqueta = \"V\"\ntipo = \"texto\"\n+++\n```sh\necho\n```\n";
        let mut pane = panel("invalido", texto);
        pane.values.insert("v".into(), String::new());
        assert!(pane.click(0).is_err());
        assert!(pane.outputs.is_empty() && pane.frozen.is_none());
    }

    #[test]
    fn ultimas_lineas() {
        assert_eq!(tail_start("a\nb\nc\n", 2), 2);
        assert_eq!(tail_start("a\nb\nc", 5), 0);
        assert_eq!(tail_start("", 3), 0);
        let mucho: String = (0..1000).map(|i| format!("{i}\n")).collect();
        assert_eq!(&mucho[tail_start(&mucho, OUTPUT_LINES)..][..4], "800\n");
    }

    #[test]
    fn hilo_lee_el_fichero() {
        let dir = std::env::temp_dir().join(format!("arusty-recipe-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.md");
        std::fs::write(&path, RECETA).unwrap();
        let pane = RecipePane::new(path.clone(), vec![], None, || {});
        espera(|| pane.shared().recipe.is_ok());
        assert_eq!(pane.name(), "r");
        let borrado = RecipePane::new(dir.join("no.md"), vec![], None, || {});
        espera(|| borrado.shared().recipe.as_ref().is_err_and(|e| e.contains("no.md")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn pinta_en_todas_las_skins() {
        // La receta de ejemplo corre en `/tmp/claude-1000`, que en una máquina limpia (el CI) no existe.
        std::fs::create_dir_all("/tmp/claude-1000").unwrap();
        let mut pane = panel("pinta", include_str!("../../../scripts/receta-ejemplo.md"));
        pane.values.insert("entrega".into(), "v9".into());
        pane.click(0).unwrap();
        acaba(&mut pane, 0);
        pane.click(2).unwrap();
        acaba(&mut pane, 2);
        for skin in crate::skins::ALL {
            let theme = crate::config::Theme::default();
            let pal = crate::themes::palette(&theme);
            let (look, chrome) = (crate::skins::look(skin, &theme, &pal), crate::skins::chrome(skin, &theme, &pal));
            let ctx = egui::Context::default();
            let mut text = String::new();
            for _ in 0..2 {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 2000.0))), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| pane.ui(ui, &theme, &look, &chrome, true));
                out.textures_delta.clear();
                text.clear();
                out.shapes.iter().for_each(|c| textos(&c.shape, &mut text));
            }
            let (ok, fail) = ("[ OK ]", "[FAIL] 1");
            // La salida del paso 1 (bien) sale plegada; la del 3 (falla), desplegada.
            for want in [ok, fail, "salida (2 líneas)", "esto sale", "echo \"esto no sale\""] {
                assert!(text.to_lowercase().contains(&want.to_lowercase()), "{skin:?}: falta «{want}» en:\n{text}");
            }
            assert!(!text.contains("\nesto no sale\n"), "sh -e para en el false");
        }
    }
}
