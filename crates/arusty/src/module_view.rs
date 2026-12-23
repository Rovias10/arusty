//! Panel de un módulo personal: un hilo ejecuta su `leer` cada `cada` segundos y deja los bloques en `Shared`.

use crate::modules::{Block, Button, FieldKind, Module, State, StepState};
use crate::skins::{Look, Skin};
use crate::viewer::rgb;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Lo que puede tardar `leer` si el módulo no dice otra cosa (`limite`).
pub const LEER_TIMEOUT: Duration = Duration::from_secs(30);
/// Paso de las esperas del hilo: lo que tarda en ver la parada o `refresh`.
const STEP: Duration = Duration::from_millis(100);

/// Ejecuta `leer` en `module.dir` y lee sus bloques. Lo corta si pasa de `timeout`.
#[cfg(all(test, unix))]
pub fn read_once(module: &Module, timeout: Duration) -> Result<Vec<Block>, String> {
    read_until(module, timeout, || false, &[])
}

/// `read_once` que además corta `leer` en cuanto `cut` devuelve `true`.
fn read_until(module: &Module, timeout: Duration, cut: impl Fn() -> bool, vars: &[(String, String)]) -> Result<Vec<Block>, String> {
    let argv = module.read.as_deref().ok_or("el módulo no tiene `leer`")?;
    let run = crate::bang::spawn_argv_env(argv, &module.dir, vars, || {}).map_err(|e| format!("no se pudo lanzar `{}`: {e}", argv[0]))?;
    let start = Instant::now();
    // ponytail: sondeo cada 20 ms mientras corre `leer`; un canal en `wake` si llega a importar.
    while !run.done() {
        if cut() {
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
    let home = std::env::home_dir().map(std::path::PathBuf::into_os_string).map_or_else(|| std::path::PathBuf::from("/"), std::path::PathBuf::from);
    match s.code {
        Some(0) => crate::modules::parse_output(&s.out, &home),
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
    /// Bloques que entraron en un estado (`modules::transitions`): nombre del módulo, bloque y estado nuevo. Los
    /// guarda el hilo en cada lectura y los vacía la interfaz (reglas de `rules.rs`).
    pub transitions: Vec<(String, String, crate::modules::State)>,
}

/// Un botón del panel: el `[[boton]]` de ese índice del `.toml` o el del paso `step` del bloque `block` de `leer`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ButtonRef {
    Toml(usize),
    Step { block: usize, step: usize },
}

/// Botón pulsado que espera sus campos o la confirmación. Los valores de los secretos solo viven aquí hasta lanzar o
/// cancelar.
enum Form {
    /// Campos del botón: dónde está, el botón tal como se abrió y los valores. Si en ese sitio aparece otro botón (una
    /// lectura nueva), el formulario se cierra y sus valores se tiran.
    Fields(ButtonRef, Button, HashMap<String, String>),
    /// Confirmación: etiqueta, argv, carpeta y secretos (`env`) que se ejecutan tal cual, aunque el `.toml` o los pasos
    /// cambien. Con `text`, «Ejecutar» espera a que `typed` coincida con él.
    Confirm { label: String, argv: Vec<String>, dir: PathBuf, env: Vec<(String, String)>, text: Option<String>, typed: String },
}

/// `(variable, valor)` de los secretos de un botón (`modules::secret_env`).
type Secrets = Vec<(String, String)>;

/// Lo escrito en la confirmación deja ejecutar: sin texto que escribir, siempre; con él, si coincide exactamente.
fn typed_ok(text: &Option<String>, typed: &str) -> bool {
    text.as_deref().is_none_or(|t| t == typed)
}

pub struct ModulePane {
    /// Se pulsó la «×» de la cabecera: `App` cierra el panel tras pintarlo.
    pub close: bool,
    path: PathBuf,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    now: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// Salida del último botón de este panel (su argv y su `Run`) o el error al lanzarlo. Se queda hasta el siguiente.
    output: Option<Result<(Vec<String>, crate::bang::Run), String>>,
    /// Este panel tiene la reserva del módulo (`modules::claim`).
    held: bool,
    form: Option<Form>,
    /// Variables del entorno del panel; las lleva cada botón.
    vars: Vec<(String, String)>,
    /// Alto de la consola de salida elegido arrastrando su borde; `None`, la mitad del panel. No se guarda en disco.
    out_h: Option<f32>,
    /// La consola de salida está desplegada.
    out_open: bool,
    /// Cuándo se pulsó «Copiar» de la consola: dice «Copiado» un rato.
    copied_at: Option<Instant>,
}

impl ModulePane {
    #[cfg(test)]
    pub fn new(path: PathBuf, wake: impl Fn() + Send + Sync + Clone + 'static) -> ModulePane {
        ModulePane::with_env(path, vec![], wake)
    }

    /// `new` con las variables del entorno del panel (`envs::Env::process_vars`): las llevan `leer` y los botones.
    pub fn with_env(path: PathBuf, vars: Vec<(String, String)>, wake: impl Fn() + Send + Sync + Clone + 'static) -> ModulePane {
        let mut pane = ModulePane::idle(path);
        pane.wake = Arc::new(wake.clone());
        pane.vars = vars.clone();
        let (path, shared, stop, now) = (pane.path.clone(), pane.shared.clone(), pane.stop.clone(), pane.now.clone());
        std::thread::Builder::new()
            .name("arusty-modulo".into())
            .spawn(move || run(&path, &shared, &stop, &now, &vars, wake))
            .expect("hilo del módulo");
        pane
    }

    /// Panel sin hilo: el estado inicial.
    fn idle(path: PathBuf) -> ModulePane {
        let shared = Shared { module: Err(String::new()), blocks: vec![], error: None, read_at: None, reading: true, transitions: vec![] };
        ModulePane {
            path,
            shared: Arc::new(Mutex::new(shared)),
            stop: Default::default(),
            now: Default::default(),
            wake: Arc::new(|| {}),
            output: None,
            held: false,
            close: false,
            form: None,
            vars: vec![],
            out_h: None,
            out_open: true,
            copied_at: None,
        }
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

    /// El botón `r`. Uno de paso solo si la última lectura fue buena (`error` vacío) y su paso lo enseña.
    fn button_at(&self, r: ButtonRef) -> Option<Button> {
        let s = self.shared();
        match r {
            ButtonRef::Toml(i) => s.module.as_ref().ok()?.buttons.get(i).cloned(),
            ButtonRef::Step { block, step } => match s.blocks.get(block)? {
                Block::Steps { steps: Ok(steps), .. } if s.error.is_none() => steps.get(step).filter(|st| st.shows_button())?.button.clone(),
                _ => None,
            },
        }
    }

    /// Un clic en el botón `r`: con campos, los abre (cada uno con su `defecto`; una lista sin un `defecto` válido, con
    /// su primera opción); sin campos, `press`.
    fn open(&mut self, r: ButtonRef) {
        self.form = None;
        let Some(b) = self.button_at(r) else { return };
        if b.fields.is_empty() {
            if let Err(e) = self.press(b, HashMap::new()) {
                self.output = Some(Err(e));
            }
            return;
        }
        let values = b
            .fields
            .iter()
            .map(|f| {
                let v = match &f.kind {
                    FieldKind::List(opts) if !opts.contains(&f.default) => opts[0].clone(),
                    _ => f.default.clone(),
                };
                (f.id.clone(), v)
            })
            .collect();
        self.form = Some(Form::Fields(r, b, values));
    }

    /// El botón `b` con esos valores: con `confirm`, abre la confirmación; si no, lo lanza.
    fn press(&mut self, b: Button, values: HashMap<String, String>) -> Result<(), String> {
        let (argv, dir, env) = self.prepare(&b, &values)?;
        if !b.confirm {
            return self.launch(&b.label, argv, &dir, env);
        }
        self.form = Some(Form::Confirm { label: b.label, argv, dir, env, text: b.confirm_text, typed: String::new() });
        Ok(())
    }

    /// Lanza el botón `r` con esos valores de campo, sin confirmar.
    #[cfg(all(test, unix))]
    pub fn start(&mut self, r: ButtonRef, values: &HashMap<String, String>) -> Result<(), String> {
        let b = self.button_at(r).ok_or("el botón ya no existe")?;
        let (argv, dir, env) = self.prepare(&b, values)?;
        self.launch(&b.label, argv, &dir, env)
    }

    /// Argv final, carpeta del módulo y secretos (`modules::secret_env`) del botón `b` con esos valores.
    fn prepare(&self, b: &Button, values: &HashMap<String, String>) -> Result<(Vec<String>, PathBuf, Secrets), String> {
        let dir = self.shared().module.as_ref().map_err(|e| e.clone())?.dir.clone();
        Ok((crate::modules::argv(b, values)?, dir, crate::modules::secret_env(b, values)?))
    }

    /// Hay una confirmación abierta y lo escrito deja ejecutar (`typed_ok`).
    fn can_run(&self) -> bool {
        matches!(&self.form, Some(Form::Confirm { text, typed, .. }) if typed_ok(text, typed))
    }

    /// Respuesta a la confirmación: `true` la lanza si `can_run` (si no, la deja abierta); `false` la cierra.
    fn answer(&mut self, yes: bool) {
        if yes && !self.can_run() {
            return;
        }
        if let Some(Form::Confirm { label, argv, dir, env, .. }) = self.form.take()
            && yes
            && let Err(e) = self.launch(&label, argv, &dir, env)
        {
            self.output = Some(Err(e));
        }
    }

    /// Ejecuta `argv` tal cual en `dir`, con el entorno del panel más `env` (los secretos), si el módulo no tiene otro
    /// botón en marcha.
    fn launch(&mut self, label: &str, argv: Vec<String>, dir: &Path, env: Vec<(String, String)>) -> Result<(), String> {
        if !crate::modules::claim(&self.path, label) {
            return Err(format!("«{}» ya está en marcha", crate::modules::running(&self.path).unwrap_or_default()));
        }
        let wake = self.wake.clone();
        let vars: Vec<(String, String)> = self.vars.iter().chain(&env).cloned().collect();
        match crate::bang::spawn_argv_env(&argv, dir, &vars, move || wake()) {
            Ok(run) => {
                (self.held, self.output) = (true, Some(Ok((argv, run))));
                Ok(())
            }
            Err(e) => {
                crate::modules::release(&self.path);
                // El error sale en pantalla: si citara un secreto, se oculta.
                let e = e.to_string();
                let e = if env.iter().any(|(_, v)| e.contains(v.as_str())) { "el error citaba un secreto y se oculta".to_string() } else { e };
                Err(format!("no se pudo lanzar `{}`: {e}", argv[0]))
            }
        }
    }

    /// Si el botón de este panel acabó, suelta la reserva y lee ya. Lo llaman `ui` y `UserEvent::Module`.
    pub fn poll(&mut self) {
        if self.held && matches!(&self.output, Some(Ok((_, run))) if run.done()) {
            self.held = false;
            crate::modules::release(&self.path);
            self.refresh();
        }
    }

    /// stdout y stderr del último botón, para «Copiar la salida» (`Ctrl+Shift+S`). `None` sin salida.
    pub fn last_output(&self) -> Option<String> {
        let Some(Ok((_, run))) = &self.output else { return None };
        let s = run.state.lock().unwrap_or_else(|e| e.into_inner());
        let text = [s.out.trim_end(), s.err.trim_end()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// `Esc`: corta el botón en marcha (SIGTERM y, la segunda vez, SIGKILL). `false` si no hay ninguno.
    pub fn escape(&mut self) -> bool {
        // Con una confirmación abierta, `Esc` la cierra y no corta nada.
        if self.form.take().is_some() {
            return true;
        }
        match &self.output {
            Some(Ok((_, run))) if self.held && !run.done() => {
                run.kill();
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    fn with_shared(path: PathBuf, shared: Shared) -> ModulePane {
        let pane = ModulePane::idle(path);
        *pane.shared() = shared;
        pane
    }

    /// Pinta el panel: cabecera con el nombre y la antigüedad, la línea de error y los bloques. Sin E/S.
    pub fn ui(&mut self, ui: &mut egui::Ui, look: &crate::skins::Look, chrome: &crate::skins::Chrome, focused: bool) {
        use crate::themes::scale::{S1, S2};
        use egui::RichText;
        let name = self.name();
        let s = self.shared();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, rgb(look.bg));
        match look.skin {
            Skin::Retro => crate::skins::paint_scanlines(ui.painter(), rect),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::skins::paint_dots(look.skin, ui.ctx(), ui.painter(), rect),
            _ => {}
        }
        let border = if focused { look.accent } else { look.weak };
        let width = if look.skin.is_pixel() { crate::skins::PIXEL_BORDER } else { 1.0 };
        ui.painter().rect_stroke(rect.shrink(S1 / 2.0), look.radius, egui::Stroke::new(width, rgb(border)), egui::StrokeKind::Inside);
        style(ui, look, chrome);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(S2)));
        let mut close = false;
        let mut reload = false;
        ui.horizontal(|ui| {
            let color = if look.skin == Skin::Retro { look.accent } else { look.fg };
            let age = match s.read_at {
                // También al recargar o en cada lectura lenta, no solo la primera.
                _ if s.reading => "leyendo…".to_string(),
                None => String::new(),
                Some(t) => format!("hace {} s", t.elapsed().as_secs()),
            };
            let age = RichText::new(caption(look, &age)).color(rgb(look.weak));
            let age_w = egui::WidgetText::from(age.clone()).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body).size().x;
            // «Recargar» solo si hay `leer` (o el `.toml` está roto: al releer se vuelve a mirar).
            let can_reload = s.module.as_ref().map_or(true, |m| m.read.is_some());
            // El nombre se recorta para dejar sitio a «hace N s», a «Recargar» y a la «×».
            let reload_w = if can_reload { RELOAD_W + S2 } else { 0.0 };
            let title_w = (ui.available_width() - age_w - CLOSE_W - reload_w - 2.0 * S2).max(0.0);
            ui.allocate_ui(egui::vec2(title_w, 0.0), |ui| {
                if look.skin.is_pixel() {
                    title_ui(ui, look, &name, rgb(color));
                } else {
                    ui.add(egui::Label::new(RichText::new(caption(look, &name)).color(rgb(color)).strong()).truncate());
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = close_button(ui, look);
                ui.label(age);
                // Lee ya, sin esperar a `cada` (por ejemplo tras `aws sso login`). No con una lectura en curso.
                reload = can_reload && button(ui, look, "Recargar", !s.reading).on_hover_text("Leer ya, sin esperar").clicked();
            });
        });
        if s.read_at.is_some() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        ui.separator();
        // Con el `.toml` roto se ve el error y los últimos bloques buenos, atenuados.
        let broken = s.module.is_err();
        if let Err(e) = &s.module {
            ui.label(RichText::new(e).color(rgb(look.error)));
        }
        drop(s);
        let panel_h = rect.height();
        // Sin `resizable`: sin `[[boton]]`, el borde de egui cae encima del de la consola y se come el arrastre.
        egui::Panel::bottom("modulo-botones").resizable(false).frame(egui::Frame::NONE).show(&mut ui, |ui| self.buttons_ui(ui, look, chrome, panel_h));
        let s = self.shared();
        if let Some(e) = &s.error {
            ui.label(RichText::new(e).color(rgb(look.error)));
        }
        // Un botón de paso solo se pulsa sin otro botón en marcha y con la última lectura buena.
        let enabled = crate::modules::running(&self.path).is_none() && s.error.is_none();
        let mut pressed = None;
        let tone = |c: crate::config::Rgb| if broken || s.error.is_some() { rgb(c).gamma_multiply(0.5) } else { rgb(c) };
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
                            if let Some(r) = ui.vertical(|ui| block_ui(ui, &s.blocks[i], i, look, enabled, &tone, &state)).inner {
                                pressed = Some(r);
                            }
                        });
                    }
                });
                ui.add_space(S2);
            }
        });
        drop(s);
        self.close |= close;
        if reload {
            self.refresh();
        }
        // Los campos o la confirmación salen en el frame siguiente, en `buttons_ui`.
        if let Some(r) = pressed {
            self.open(r);
            ui.ctx().request_repaint();
        }
    }

    /// Campos del botón pulsado, fila de botones, salida del último y ventana de confirmación. `panel_h`: alto del
    /// panel, del que sale el de la consola (la mitad, o lo que se elija arrastrando su borde).
    fn buttons_ui(&mut self, ui: &mut egui::Ui, look: &crate::skins::Look, chrome: &crate::skins::Chrome, panel_h: f32) {
        use crate::conversation_view::{Mark, tool_mark};
        use crate::themes::scale::{S1, S2};
        use egui::RichText;
        self.poll();
        let buttons = match &self.shared().module {
            Ok(m) => m.buttons.clone(),
            Err(_) => vec![],
        };
        // Sin botones (`.toml` roto) aún se pinta la salida del último; sin botones del `.toml`, los campos o la
        // confirmación de un botón de paso.
        if buttons.is_empty() && self.output.is_none() && self.form.is_none() {
            return;
        }
        let busy = crate::modules::running(&self.path);
        enum Next {
            Open(ButtonRef),
            Go(Button, HashMap<String, String>),
            Close,
        }
        let mut next = None;
        ui.separator();
        // Campos del botón pulsado, sobre la fila de botones.
        let fields_of = match &self.form {
            Some(Form::Fields(r, abierto, _)) => self.button_at(*r).filter(|b| b == abierto),
            _ => None,
        };
        // Si su botón ya no está o es otro (otra lectura, o una que falló), el formulario se cierra: no guarda
        // secretos oculto ni lanza un botón distinto del que se abrió.
        if fields_of.is_none() && matches!(self.form, Some(Form::Fields(..))) {
            self.form = None;
        }
        if let (Some(b), Some(Form::Fields(_, _, values))) = (&fields_of, &mut self.form) {
            egui::Grid::new("campos").num_columns(2).spacing(egui::vec2(S2, S1)).show(ui, |ui| {
                for f in &b.fields {
                    ui.label(RichText::new(caption(look, &f.label)).color(rgb(look.weak)));
                    let v = values.entry(f.id.clone()).or_default();
                    match &f.kind {
                        FieldKind::Text => {
                            ui.text_edit_singleline(v);
                        }
                        FieldKind::Secret { .. } => {
                            let mut out = egui::TextEdit::singleline(v).password(true).show(ui);
                            // egui guarda el texto en el historial de deshacer del campo: se vacía en cada frame para
                            // que el secreto no se quede en su memoria al cerrar el formulario.
                            out.state.clear_undoer();
                            out.state.store(ui.ctx(), out.response.id);
                        }
                        FieldKind::List(opts) => {
                            egui::ComboBox::from_id_salt(("campo", &f.id)).selected_text(v.as_str()).show_ui(ui, |ui| {
                                for o in opts {
                                    ui.selectable_value(v, o.clone(), o);
                                }
                            });
                        }
                    }
                    ui.end_row();
                }
            });
            let built = crate::modules::argv(b, values).and_then(|_| crate::modules::secret_env(b, values).map(|_| ()));
            ui.horizontal(|ui| {
                if button(ui, look, "Ejecutar", built.is_ok() && busy.is_none()).clicked() {
                    next = Some(Next::Go(b.clone(), values.clone()));
                }
                if button(ui, look, "Cancelar", true).clicked() {
                    next = Some(Next::Close);
                }
                if let Err(e) = &built {
                    ui.label(RichText::new(e).color(rgb(look.error)));
                }
            });
            ui.add_space(S1);
        }
        let held = self.held;
        if !buttons.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for (i, b) in buttons.iter().enumerate() {
                    if button(ui, look, &b.label, busy.is_none()).clicked() {
                        next = Some(Next::Open(ButtonRef::Toml(i)));
                    }
                }
                if let Some(label) = &busy
                    && !held
                {
                    ui.label(RichText::new(caption(look, &format!("{label} corre en otro panel"))).color(rgb(look.weak)));
                }
            });
        }
        match next {
            Some(Next::Open(r)) => self.open(r),
            Some(Next::Go(b, values)) => {
                self.form = None;
                if let Err(e) = self.press(b, values) {
                    self.output = Some(Err(e));
                }
            }
            Some(Next::Close) => self.form = None,
            None => {}
        }
        // Confirmación con el argv final, un elemento por línea, y una línea `NOMBRE=••••` por secreto.
        if let Some(Form::Confirm { label, argv, env, text, typed, .. }) = &mut self.form {
            let mut answer = None;
            let (fill, stroke) = match look.skin {
                Skin::Pixel | Skin::PixelNew | Skin::Cosmic => (crate::conversation_view::pix::CLAUDE_BG, egui::Stroke::new(crate::skins::PIXEL_BORDER, crate::conversation_view::pix::USER_BORDER)),
                _ => (rgb(look.bg), egui::Stroke::new(crate::themes::scale::LINE, rgb(look.accent))),
            };
            let frame = egui::Frame::NONE.fill(fill).stroke(stroke).corner_radius(look.radius).inner_margin(S2 * 2.0);
            let modal = egui::Modal::new(ui.scope_id().with("confirmar")).frame(frame).show(ui.ctx(), |ui| {
                style(ui, look, chrome);
                if look.skin.is_pixel() {
                    title_ui(ui, look, label, rgb(look.accent));
                } else {
                    ui.label(RichText::new(caption(look, label)).color(rgb(if look.skin == Skin::Retro { look.accent } else { look.fg })).strong());
                }
                ui.add_space(S1);
                for a in argv.iter() {
                    ui.label(RichText::new(a).monospace().color(rgb(look.fg)));
                }
                for (name, _) in env.iter() {
                    ui.label(RichText::new(format!("{name}=••••")).monospace().color(rgb(look.weak)));
                }
                if let Some(t) = text.as_deref() {
                    ui.add_space(S2);
                    // Sin `caption` en `t`: en «Retro» saldría en mayúsculas y no sería lo que hay que escribir.
                    ui.label(RichText::new(format!("{} `{t}` {}", caption(look, "Escribe"), caption(look, "para confirmar"))).color(rgb(look.fg)));
                    ui.text_edit_singleline(typed);
                }
                ui.add_space(S2);
                ui.horizontal(|ui| {
                    if button(ui, look, "Ejecutar", typed_ok(text, typed)).clicked() {
                        answer = Some(true);
                    }
                    if button(ui, look, "Cancelar", true).clicked() {
                        answer = Some(false);
                    }
                });
            });
            if modal.should_close() && answer.is_none() {
                answer = Some(false);
            }
            if let Some(yes) = answer {
                self.answer(yes);
            }
        }
        // Salida del último botón: argv, marca y stdout y stderr.
        match &self.output {
            None => {}
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(rgb(look.error)));
            }
            Some(Ok((argv, run))) => {
                let s = run.state.lock().unwrap_or_else(|e| e.into_inner());
                let (mark, color, code) = match s.code {
                    None => (Mark::Pending, look.weak, String::new()),
                    Some(0) => (Mark::Ok, chrome.run, String::new()),
                    Some(c) => (Mark::Err, look.error, format!(" {c}")),
                };
                let (mut out_h, mut open, mut copy) = (self.out_h.unwrap_or(panel_h / 2.0), self.out_open, false);
                // Borde de arriba: se arrastra para cambiar el alto de la consola.
                if open {
                    let (strip, drag) = ui.allocate_exact_size(egui::vec2(ui.available_width(), RESIZE_H), egui::Sense::drag());
                    let drag = drag.on_hover_cursor(egui::CursorIcon::ResizeVertical);
                    let c = if drag.hovered() || drag.dragged() { look.accent } else { look.weak };
                    ui.painter().hline(strip.x_range(), strip.center().y, egui::Stroke::new(crate::themes::scale::LINE, rgb(c)));
                    if drag.dragged() {
                        out_h = (out_h - drag.drag_delta().y).clamp(OUT_MIN_H, (panel_h - OUT_FREE_H).max(OUT_MIN_H));
                        self.out_h = Some(out_h);
                    }
                }
                let copied = self.copied_at.is_some_and(|t| t.elapsed() < COPIED_FOR);
                ui.horizontal(|ui| {
                    let fold = RichText::new(caption(look, if open { "▾ Salida" } else { "▸ Salida" })).monospace().color(rgb(look.weak));
                    if ui.add(egui::Button::new(fold).frame(false)).on_hover_text(if open { "Plegar la salida" } else { "Ver la salida" }).clicked() {
                        open = !open;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        copy = button(ui, look, if copied { "Copiado" } else { "Copiar" }, true).on_hover_text("Copiar la orden y toda su salida").clicked();
                        ui.label(RichText::new(format!("{}{code}", tool_mark(mark))).monospace().color(rgb(color)));
                        if s.code.is_none() {
                            ui.label(RichText::new("Esc").color(rgb(look.weak)));
                        }
                        ui.add(egui::Label::new(RichText::new(format!("$ {}", argv.join(" "))).monospace().color(rgb(look.fg))).truncate());
                    });
                });
                if copy {
                    ui.ctx().copy_text(output_text(argv, &s.out, &s.err));
                    self.copied_at = Some(Instant::now());
                }
                if copied {
                    ui.ctx().request_repaint_after(COPIED_FOR);
                }
                self.out_open = open;
                if open {
                    // Una sola etiqueta para stdout y stderr: la selección pasa de uno a otro sin saltos.
                    let mono = egui::TextStyle::Monospace.resolve(ui.style());
                    let mut job = egui::text::LayoutJob::default();
                    for (text, c) in [(s.out.trim_end(), look.fg), (s.err.trim_end(), look.weak)] {
                        if text.is_empty() {
                            continue;
                        }
                        if !job.text.is_empty() {
                            job.append("\n", 0.0, egui::TextFormat::simple(mono.clone(), rgb(c)));
                        }
                        job.append(text, 0.0, egui::TextFormat::simple(mono.clone(), rgb(c)));
                    }
                    egui::ScrollArea::vertical().min_scrolled_height(out_h).max_height(out_h).stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                        if !job.text.is_empty() {
                            ui.add(egui::Label::new(job).wrap());
                        }
                    });
                }
            }
        }
    }
}

/// Lo que copia «Copiar» de la consola: la orden tras `$ `, stdout y stderr, sin líneas vacías al final.
fn output_text(argv: &[String], out: &str, err: &str) -> String {
    let mut t = format!("$ {}", argv.join(" "));
    for part in [out, err].map(str::trim_end).into_iter().filter(|p| !p.is_empty()) {
        t.push('\n');
        t.push_str(part);
    }
    t
}

/// Alto del borde que se arrastra encima de la consola de salida, y su alto mínimo y lo que deja libre por arriba.
const RESIZE_H: f32 = 6.0;
const OUT_MIN_H: f32 = 60.0;
const OUT_FREE_H: f32 = 120.0;
/// Lo que «Copiar» de la consola dice «Copiado».
const COPIED_FOR: Duration = Duration::from_millis(1500);

/// Ancho que se reserva al botón «Recargar» de la cabecera (el de «Píxel», el más ancho).
const RELOAD_W: f32 = 110.0;

/// Ancho que se reserva a la «×» de la cabecera.
pub(crate) const CLOSE_W: f32 = 16.0;

/// La «×» que cierra el panel de un módulo o de una receta (como `Ctrl+Shift+W`). `true` al pulsarla.
pub(crate) fn close_button(ui: &mut egui::Ui, look: &Look) -> bool {
    let x = egui::RichText::new("×").color(rgb(look.weak));
    ui.add(egui::Button::new(x).frame(false)).on_hover_text("Cerrar el panel (Ctrl+Shift+W)").clicked()
}

/// Un bloque en el ancho de `ui`; `id` es su índice. `tone` atenúa un color si hay error y `state` da el color de un
/// estado. `enabled`: los botones de paso se pueden pulsar. Devuelve el botón de paso pulsado.
pub(crate) fn block_ui(
    ui: &mut egui::Ui,
    block: &Block,
    id: usize,
    look: &crate::skins::Look,
    enabled: bool,
    tone: &dyn Fn(crate::config::Rgb) -> egui::Color32,
    state: &dyn Fn(State, crate::config::Rgb) -> egui::Color32,
) -> Option<ButtonRef> {
    use crate::themes::scale::{S1, S2, TEXT};
    use egui::RichText;
    // Títulos en el atenuado; en «Retro», en ámbar.
    let title_color = tone(if look.skin == Skin::Retro { look.accent } else { look.weak });
    let title = |ui: &mut egui::Ui, t: &str| title_ui(ui, look, t, title_color);
    let mut pressed = None;
    match block {
        Block::Figure { title: t, value, state: st } => {
            title(ui, t);
            ui.label(RichText::new(value).size(TEXT * 2.0).color(state(*st, look.fg)));
        }
        Block::Bar { title: t, value, text, state: st } => {
            title(ui, t);
            bar_ui(ui, look, *value, text.as_deref(), state(*st, look.accent), tone(look.weak), tone(look.fg));
        }
        Block::Parts { title: t, parts, state: _ } => {
            title(ui, t);
            // Franjas seguidas, cada una con su nombre dentro y un color en ciclo.
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), TEXT + S2), egui::Sense::hover());
            // Dos colores alternos: dos franjas seguidas nunca se confunden (`chrome.run` es `look.accent` en algunas skins).
            let colors = [tone(look.accent), tone(look.fg)];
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
                    ui.label(RichText::new(caption(look, c)).monospace().color(tone(look.weak)).strong());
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
        // Cada paso: marca de su estado, título, detalle atenuado y, si lo enseña, su botón.
        Block::Steps { title: t, steps } => {
            title(ui, t);
            match steps {
                Ok(steps) => {
                    for (k, st) in steps.iter().enumerate() {
                        let (mark, color) = match st.state {
                            StepState::Done => ("[OK]", state(State::Ok, look.fg)),
                            StepState::Current => ("[>>]", tone(look.accent)),
                            StepState::Pending => ("[  ]", tone(look.weak)),
                            StepState::Blocked => ("[--]", tone(look.weak)),
                            StepState::Manual => ("[!!]", state(State::Warn, look.fg)),
                            StepState::Error => ("[XX]", state(State::Error, look.fg)),
                        };
                        ui.horizontal_top(|ui| {
                            ui.label(RichText::new(mark).monospace().color(color));
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&st.title).color(tone(look.fg)));
                                if !st.detail.is_empty() {
                                    ui.label(RichText::new(&st.detail).color(tone(look.weak)));
                                }
                                if let Some(b) = st.button.as_ref().filter(|_| st.shows_button())
                                    && button(ui, look, &b.label, enabled).clicked()
                                {
                                    pressed = Some(ButtonRef::Step { block: id, step: k });
                                }
                            });
                        });
                    }
                }
                Err(e) => {
                    ui.label(RichText::new(e).color(state(State::Error, look.fg)));
                }
            }
        }
        Block::Unknown(kind) => {
            ui.label(RichText::new(format!("bloque desconocido: {kind}")).color(tone(look.weak)));
        }
    }
    pressed
}

/// Un rótulo fijo con la skin: en mayúsculas en «Retro».
pub(crate) fn caption(look: &Look, t: &str) -> String {
    if look.skin == Skin::Retro { t.to_uppercase() } else { t.to_string() }
}

/// Un título: en «Píxel», en la letra de píxeles (recortado al ancho); en las demás, texto con `caption`.
pub(crate) fn title_ui(ui: &mut egui::Ui, look: &Look, t: &str, color: egui::Color32) {
    use crate::skins::PIXEL_PX;
    if t.is_empty() {
        return;
    }
    if look.skin.is_pixel() {
        let w = crate::pixel_font::width(t, PIXEL_PX).min(ui.available_width());
        let (r, _) = ui.allocate_exact_size(egui::vec2(w, crate::pixel_font::height(PIXEL_PX)), egui::Sense::hover());
        let p = ui.painter().with_clip_rect(r.expand(PIXEL_PX));
        crate::pixel_font::paint(&p, r.min + egui::Vec2::splat(PIXEL_PX), t, PIXEL_PX, crate::conversation_view::pix::INK);
        crate::pixel_font::paint(&p, r.min, t, PIXEL_PX, color);
    } else {
        ui.label(egui::RichText::new(caption(look, t)).color(color));
    }
}

/// Letra y widgets del panel con la skin: monoespaciada, botones y campos sin relleno con borde fino del atenuado y,
/// en «Retro» y «Píxel» (fondo fijo), los colores de su barra lateral para que un tema claro no deje texto oscuro.
pub(crate) fn style(ui: &mut egui::Ui, look: &Look, chrome: &crate::skins::Chrome) {
    if look.mono {
        for font in ui.style_mut().text_styles.values_mut() {
            font.family = egui::FontFamily::Monospace;
        }
    }
    let v = ui.visuals_mut();
    if matches!(look.skin, Skin::Retro | Skin::Pixel | Skin::PixelNew | Skin::Cosmic) {
        crate::sidebar::fixed_visuals(v, chrome);
    }
    if look.skin == Skin::Retro {
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(crate::themes::scale::LINE, crate::skins::retro::RULE);
    }
    for (w, color) in [(&mut v.widgets.inactive, look.weak), (&mut v.widgets.hovered, look.accent), (&mut v.widgets.active, look.accent)] {
        w.weak_bg_fill = egui::Color32::TRANSPARENT;
        w.bg_stroke = egui::Stroke::new(crate::themes::scale::LINE, rgb(color));
        w.corner_radius = look.radius.into();
    }
    if look.skin.is_pixel() {
        // Campos hundidos con el borde de las cajas.
        use crate::conversation_view::pix;
        v.extreme_bg_color = pix::INK;
        for (w, color) in [(&mut v.widgets.inactive, pix::tool_border()), (&mut v.widgets.hovered, pix::INPUT_BORDER), (&mut v.widgets.active, pix::USER_BORDER)] {
            w.bg_stroke = egui::Stroke::new(crate::skins::PIXEL_LINE, color);
        }
        v.selection.stroke = egui::Stroke::new(crate::skins::PIXEL_BORDER, pix::USER_BORDER);
        v.selection.bg_fill = pix::BUTTON;
    }
}

/// Un botón con la skin: en «Píxel», una caja `paint_pixel_box` con la etiqueta en letra de píxeles; en las demás, un
/// botón de egui (con `style`) con `caption`.
pub(crate) fn button(ui: &mut egui::Ui, look: &Look, label: &str, enabled: bool) -> egui::Response {
    button_with(ui, look, label, enabled, None)
}

/// `button_with` para lo que se repite fila tras fila (parar un agente, apagar un servidor, una nota): en «Píxel», el botón
/// pequeño de los mensajes, que deja leer la fila.
pub(crate) fn row_button(ui: &mut egui::Ui, look: &Look, label: &str, enabled: bool, fill: Option<(egui::Color32, egui::Color32)>) -> egui::Response {
    if !look.skin.is_pixel() {
        return button_with(ui, look, label, enabled, fill);
    }
    let theme = crate::config::Theme::default();
    ui.add_enabled_ui(enabled, |ui| crate::viewer::small_button(ui, label, label, crate::themes::scale::SMALL, &theme, Some(look.skin), fill.map(|f| f.0), false)).inner
}

/// `button` con un relleno y un color de texto propios (`fill`), como «Permitir» en las tarjetas de permiso.
pub(crate) fn button_with(ui: &mut egui::Ui, look: &Look, label: &str, enabled: bool, fill: Option<(egui::Color32, egui::Color32)>) -> egui::Response {
    use crate::conversation_view::pix;
    use crate::skins::{PIXEL_BORDER, PIXEL_PX};
    use crate::themes::scale::{S1, S2};
    if !look.skin.is_pixel() {
        let button = match fill {
            Some((bg, fg)) => egui::Button::new(egui::RichText::new(caption(look, label)).color(fg)).fill(bg),
            None => egui::Button::new(caption(look, label)),
        };
        return ui.add_enabled(enabled, button);
    }
    use crate::pixel_art as art;
    let flat = pix::flat();
    let (bg, fg) = match fill {
        // «Píxel»: rellenos lisos con sombra maciza y el borde de las cajas.
        Some((bg, _)) if flat && bg == pix::RED => (if enabled { pix::RED_FLAT } else { art::blend(pix::RED_FLAT, pix::TOOL_BG, 0.5) }, egui::Color32::WHITE),
        None if flat => (pix::TOOL_BG, rgb(if enabled { look.fg } else { look.weak })),
        // El texto, el que se lea sobre el relleno: el blanco no llega a 4,5:1 sobre el verde. Desactivado, se apaga.
        Some((bg, _)) if !enabled => (art::blend(bg, pix::TOOL_BG, 0.72), rgb(look.weak)),
        Some((bg, _)) if art::fill_shadow(bg).is_some() => (bg, egui::Color32::WHITE),
        Some((bg, _)) => (bg, art::ink(bg)),
        None => (pix::BUTTON_DIM, rgb(if enabled { look.fg } else { look.weak })),
    };
    let pad = PIXEL_BORDER + S2 + 1.0;
    // Un rótulo que no cabe en la letra de píxeles va en la monoespaciada, más estrecha, y cortado si aun así no cabe: un botón
    // más ancho que el panel ensancharía todo lo que hay debajo.
    let room = (ui.max_rect().width() - pad * 2.0).max(0.0);
    let small = (crate::pixel_font::width(label, PIXEL_PX) > room).then(|| {
        let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), egui::FontId::monospace(crate::themes::scale::TEXT), fg);
        job.wrap = egui::text::TextWrapping { max_width: room, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        ui.painter().layout_job(job)
    });
    let text_w = small.as_ref().map_or_else(|| crate::pixel_font::width(label, PIXEL_PX), |g| g.size().x);
    let size = egui::vec2((text_w + pad * 2.0).round(), BUTTON_H);
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (slot, response) = ui.allocate_exact_size(size + egui::vec2(0.0, S1), sense);
    let rect = egui::Rect::from_min_size(slot.min, size);
    let border = if fill.is_some() { art::blend(bg, egui::Color32::WHITE, 0.3) } else { pix::tool_border() };
    let face = if flat {
        let border = if enabled && response.hovered() { pix::USER_BORDER } else { pix::tool_border() };
        crate::skins::paint_pixel_box(ui.painter(), rect, bg, border, true);
        rect
    } else {
        art::button_box(ui.painter(), rect, bg, border, &response, enabled)
    };
    match small {
        Some(g) => ui.painter().galley(egui::pos2(rect.left() + pad, face.center().y - g.size().y / 2.0).round(), g, fg),
        None => {
            art::text_in(ui.painter(), face, rect.left() + pad, label, fg, fill.filter(|_| enabled).and_then(|_| art::fill_shadow(bg)));
        }
    }
    if enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response }
}

/// Alto de un botón de «Píxel», con su canto.
const BUTTON_H: f32 = 30.0;

/// Barra de un `value` (0–1) con `text` detrás, con los caracteres del medidor de uso de la barra lateral de cada skin:
/// `[|||   ]` en «Clásico», `▮▮▯▯` en «Terminal», `██░░` en «Retro» y bloques en «Píxel». Llena el ancho de `ui`.
fn bar_ui(ui: &mut egui::Ui, look: &Look, value: f32, text: Option<&str>, full_color: egui::Color32, weak: egui::Color32, fg: egui::Color32) {
    use crate::skins::PIXEL_BLOCK;
    use crate::themes::scale::{S2, TEXT};
    let font = egui::FontId::monospace(TEXT);
    let text = text.map(|t| format!(" {t}")).unwrap_or_default();
    if look.skin.is_pixel() {
        let galley = ui.painter().layout_no_wrap(text, font, fg);
        let width = (ui.available_width() - galley.size().x - S2).max(PIXEL_BLOCK.x * 4.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), galley.size().y.max(PIXEL_BLOCK.y)), egui::Sense::hover());
        let at = egui::pos2(rect.min.x, rect.center().y - PIXEL_BLOCK.y / 2.0);
        let mut c = crate::pixel_art::Canvas::default();
        crate::pixel_art::bar(&mut c, at, egui::vec2(width, PIXEL_BLOCK.y), (width / PIXEL_BLOCK.x) as usize, value, full_color);
        c.paint(ui.painter());
        let x = rect.min.x + width;
        ui.painter().galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
        return;
    }
    let (open, full_ch, empty_ch, close) = match look.skin {
        Skin::Clasico => ("[", '|', ' ', "]"),
        Skin::Terminal => ("", '▮', '▯', ""),
        _ => ("", '█', '░', ""),
    };
    // Las celdas que caben antes del texto, con el ancho del carácter lleno (los de bloque pueden no ser de la fuente).
    let char_w = ui.painter().layout_no_wrap(full_ch.to_string(), font.clone(), fg).size().x;
    let fixed = open.len() + close.len() + text.chars().count();
    let cells = ((ui.available_width() / char_w) as usize).saturating_sub(fixed).max(4);
    let (full, empty) = crate::sidebar::meter(value * 100.0, cells);
    let mut job = egui::text::LayoutJob::default();
    for (part, color) in [(open.to_string(), weak), (full_ch.to_string().repeat(full), full_color), (empty_ch.to_string().repeat(empty), weak), (close.to_string(), weak), (text, fg)] {
        job.append(&part, 0.0, egui::TextFormat::simple(font.clone(), color));
    }
    ui.label(job);
}

impl Drop for ModulePane {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Primero se corta el botón (`Run::drop`) y después se suelta la reserva.
        drop(self.output.take());
        if self.held {
            crate::modules::release(&self.path);
        }
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Notificación de un aviso del módulo (`modules::alerts`), sin botón. En los tests no se lanza.
// ponytail: con el mismo módulo abierto en dos paneles, cada hilo avisa por su cuenta (dos notificaciones iguales).
fn notify(title: &str, body: &str) {
    if cfg!(test) {
        return;
    }
    crate::plataforma::notify(title.into(), body.into(), None);
}

/// El bucle del hilo: relee el `.toml` si cambia, ejecuta `leer` y espera `cada`.
fn run(path: &Path, shared: &Mutex<Shared>, stop: &AtomicBool, now: &AtomicBool, vars: &[(String, String)], wake: impl Fn()) {
    let home = std::env::home_dir().map(std::path::PathBuf::into_os_string).map_or_else(|| PathBuf::from("/"), PathBuf::from);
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
            // La cabecera dice «leyendo…» y «Recargar» se desactiva ya, no al siguiente repintado.
            wake();
            let result = read_until(m, m.limit, || stop.load(Ordering::Relaxed) || now.load(Ordering::Relaxed), vars);
            if stop.load(Ordering::Relaxed) {
                return;
            }
            // Un botón acabó durante la lectura: lo leído puede ser de antes del botón. Se corta y se lee otra vez ya.
            if now.load(Ordering::Relaxed) {
                continue;
            }
            let mut s = lock();
            let before = (s.blocks.clone(), s.error.clone(), s.read_at.is_some());
            let mut alerts = Vec::new();
            match result {
                Ok(blocks) => {
                    alerts = crate::modules::alerts(&m.name, m.alert, &s.blocks, &blocks);
                    let entered = crate::modules::transitions(&s.blocks, &blocks).into_iter().map(|(b, st)| (m.name.clone(), b, st));
                    s.transitions.extend(entered);
                    (s.blocks, s.error) = (blocks, None);
                }
                Err(e) => s.error = Some(e),
            }
            (s.read_at, s.reading) = (Some(Instant::now()), false);
            // La primera lectura despierta aunque no cambie nada: la cabecera deja de decir «leyendo…».
            let changed = before != (s.blocks.clone(), s.error.clone(), true);
            drop(s);
            if changed {
                wake();
            }
            for (title, body) in alerts {
                notify(&title, &body);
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
    #[cfg(unix)]
    use crate::modules::running;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn espera(mut cond: impl FnMut() -> bool, plazo: Duration) {
        let t = Instant::now();
        while !cond() {
            assert!(t.elapsed() < plazo, "no se cumplió en {plazo:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn carpeta(nombre: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("arusty-module-view-{nombre}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    const UN_BLOQUE: &str = r#"echo '{"bloques":[{"tipo":"cifra","valor":"3"}]}'"#;

    #[cfg(unix)]
    fn modulo(dir: &Path, sh: &str) -> PathBuf {
        let path = dir.join("modulo.toml");
        let sh = sh.replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(&path, format!("cada = 1\nleer = [\"sh\", \"-c\", \"{sh}\"]\n")).unwrap();
        path
    }

    /// Un módulo cuyo `leer` es PowerShell (sin `sh`) pinta su bloque.
    #[cfg(windows)]
    #[test]
    fn modulo_lee_en_windows() {
        if crate::pane::tests::pwsh().is_none() {
            return;
        }
        let path = carpeta("lee-windows").join("modulo.toml");
        let json = "@{bloques=@(@{tipo='cifra';valor='3'})} | ConvertTo-Json -Depth 5 -Compress";
        std::fs::write(&path, format!("cada = 1\nleer = [\"pwsh\", \"-NoProfile\", \"-Command\", \"{json}\"]\n")).unwrap();
        let pane = ModulePane::new(path, || {});
        espera(|| !pane.shared().blocks.is_empty() || pane.shared().error.is_some(), Duration::from_secs(30));
        assert!(pane.shared().error.is_none(), "{:?}", pane.shared().error);
        assert_eq!(pane.shared().blocks.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn lee_y_pinta_los_bloques() {
        let path = modulo(&carpeta("lee"), UN_BLOQUE);
        let pane = ModulePane::new(path, || {});
        espera(|| !pane.shared().blocks.is_empty(), Duration::from_secs(3));
        assert_eq!(pane.name(), "modulo");
        assert!(pane.shared().error.is_none());
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn leer_y_botones_llevan_el_entorno_del_panel() {
        let dir = carpeta("entorno");
        let path = modulo(&dir, r#"printf '{"bloques":[{"tipo":"cifra","valor":"%s"}]}' "$ARUSTY_ENTORNO""#);
        let pane = ModulePane::with_env(path, vec![("ARUSTY_ENTORNO".into(), "prod".into())], || {});
        espera(|| pane.shared().blocks.first().is_some_and(|b| format!("{b:?}").contains("prod")), Duration::from_secs(4));
        let mut boton = ModulePane::with_env(con_boton(&carpeta("entorno-boton"), r#"["sh", "-c", "printf $ARUSTY_ENTORNO"]"#), vec![("ARUSTY_ENTORNO".into(), "prod".into())], || {});
        espera(|| boton.shared().module.is_ok(), Duration::from_secs(4));
        boton.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        espera(|| salida_de(&boton) == "prod", Duration::from_secs(4));
    }

    #[cfg(unix)]
    #[test]
    fn el_hilo_guarda_las_transiciones_con_el_nombre_del_modulo() {
        let dir = carpeta("transiciones");
        let marca = dir.join("marca");
        // Primera lectura en ok; las siguientes, en error.
        let sh = format!(
            r#"e=ok; [ -e {m} ] && e=error; touch {m}; echo '{{"bloques":[{{"tipo":"cifra","titulo":"Servicio web","valor":"1","estado":"'$e'"}}]}}'"#,
            m = marca.display()
        );
        let path = modulo(&dir, &sh);
        std::fs::write(&path, format!("nombre = \"Salud\"\n{}", std::fs::read_to_string(&path).unwrap())).unwrap();
        let pane = ModulePane::new(path, || {});
        espera(|| !pane.shared().transitions.is_empty(), Duration::from_secs(4));
        let got = std::mem::take(&mut pane.shared().transitions);
        assert_eq!(got, [("Salud".to_string(), "Servicio web".to_string(), crate::modules::State::Error)]);
    }

    #[cfg(unix)]
    #[test]
    fn leer_que_no_acaba_se_corta() {
        let m = parse("leer = [\"sh\", \"-c\", \"yes\"]", "m", Path::new("/")).unwrap();
        let t = Instant::now();
        let err = read_once(&m, Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("tardó") && t.elapsed() < Duration::from_secs(3), "{err} {:?}", t.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn limite_corta_leer() {
        let dir = carpeta("limite");
        let path = dir.join("modulo.toml");
        std::fs::write(&path, "cada = 1\nlimite = 1\nleer = [\"sh\", \"-c\", \"sleep 5\"]\n").unwrap();
        let pane = ModulePane::new(path, || {});
        espera(|| pane.shared().error.as_deref().is_some_and(|e| e.contains("tardó más de 1 s")), Duration::from_secs(4));
    }

    #[cfg(unix)]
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
        let mut pane = pane;
        let text = pinta(&mut pane, crate::skins::Skin::Clasico);
        assert!(text.contains("confirmr"), "falta el error en:\n{text}");
        assert!(text.contains('3'), "faltan los bloques en:\n{text}");
    }

    fn confirmacion(text: Option<&str>, typed: &str, env: &[(&str, &str)]) -> Form {
        Form::Confirm {
            label: "b".into(),
            argv: vec!["true".into()],
            dir: PathBuf::from("/"),
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            text: text.map(str::to_string),
            typed: typed.into(),
        }
    }

    #[test]
    fn esc_cierra_la_confirmacion() {
        let mut pane = ModulePane::idle(PathBuf::from("/x/m.toml"));
        assert!(!pane.escape());
        pane.form = Some(confirmacion(None, "", &[]));
        assert!(pane.escape());
        assert!(pane.form.is_none());
    }

    const PASOS: &str = r#"{"bloques":[{"tipo":"pasos","titulo":"Entrega","pasos":[{"titulo":"Construir","detalle":"hecho ayer","estado":"hecho"},{"titulo":"Arrancar","estado":"actual","boton":{"etiqueta":"Ir","comando":["true"],"confirmar":false}}]}]}"#;

    #[cfg(unix)]
    #[test]
    fn boton_de_paso_abre_confirmacion() {
        let dir = carpeta("paso");
        let pane_path = modulo(&dir, &format!("echo '{PASOS}'"));
        let mut pane = ModulePane::new(pane_path, || {});
        espera(|| !pane.shared().blocks.is_empty() && pane.shared().module.is_ok(), Duration::from_secs(3));
        let b = pane.button_at(ButtonRef::Step { block: 0, step: 1 }).unwrap();
        pane.press(b, HashMap::new()).unwrap();
        assert!(matches!(&pane.form, Some(Form::Confirm { argv, .. }) if argv == &["true"]));
        assert!(pane.button_at(ButtonRef::Step { block: 0, step: 0 }).is_none(), "un paso hecho no tiene botón");
    }

    #[test]
    fn pasos_viejos_no_tienen_botones() {
        let shared = |error: Option<&str>| Shared {
            module: parse("leer = [\"true\"]", "modulo", Path::new("/")),
            blocks: crate::modules::parse_output(PASOS, Path::new("/")).unwrap(),
            error: error.map(str::to_string),
            read_at: Some(Instant::now()),
            reading: false,
            transitions: vec![],
        };
        let paso = ButtonRef::Step { block: 0, step: 1 };
        assert!(ModulePane::with_shared(PathBuf::from("/x/m.toml"), shared(None)).button_at(paso).is_some());
        let viejo = ModulePane::with_shared(PathBuf::from("/x/m.toml"), shared(Some("salió con código 1")));
        assert!(viejo.button_at(paso).is_none());
    }

    /// Módulo con un botón `comando` = `argv` (TOML) y un campo secreto `x` que va en `CLAVE_X`.
    #[cfg(unix)]
    fn con_secreto(dir: &Path, argv: &str, confirmar: bool) -> PathBuf {
        let path = dir.join("modulo.toml");
        let campo = "[[boton.campo]]\nid = \"x\"\netiqueta = \"Clave\"\ntipo = \"secreto\"\nenv = \"CLAVE_X\"\n";
        std::fs::write(&path, format!("carpeta = \"{}\"\n[[boton]]\netiqueta = \"B\"\nconfirmar = {confirmar}\ncomando = {argv}\n{campo}", dir.display())).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn secreto_llega_por_env_y_no_sale() {
        let dir = carpeta("secreto");
        let fichero = dir.join("valor");
        let argv = format!(r#"["sh", "-c", "printf %s \"$CLAVE_X\" > {}"]"#, fichero.display());
        let mut pane = ModulePane::new(con_secreto(&dir, &argv, false), || {});
        espera(|| pane.shared().module.is_ok(), Duration::from_secs(3));
        pane.start(ButtonRef::Toml(0), &HashMap::from([("x".to_string(), "a b$\"c".to_string())])).unwrap();
        espera(|| acabado(&mut pane), Duration::from_secs(3));
        assert_eq!(std::fs::read_to_string(&fichero).unwrap(), "a b$\"c");
        let Some(Ok((argv, _))) = &pane.output else { panic!("sin salida") };
        assert!(argv.iter().all(|a| !a.contains("a b")), "{argv:?}");
    }

    #[cfg(unix)]
    #[test]
    fn el_error_al_lanzar_no_lleva_el_secreto() {
        let path = con_secreto(&carpeta("secreto-nul"), r#"["true"]"#, false);
        let mut pane = ModulePane::new(path.clone(), || {});
        espera(|| pane.shared().module.is_ok(), Duration::from_secs(3));
        // `Command` no admite un byte NUL en una variable de entorno: falla al lanzar.
        let e = pane.start(ButtonRef::Toml(0), &HashMap::from([("x".to_string(), "s3cr3t\0x".to_string())])).unwrap_err();
        assert!(!e.contains("s3cr3t"), "{e}");
        assert!(running(&path).is_none());
    }

    #[test]
    fn confirmacion_escrita() {
        let mut pane = ModulePane::idle(PathBuf::from("/x/m.toml"));
        assert!(!pane.can_run(), "sin confirmación abierta");
        pane.form = Some(confirmacion(Some("verde"), "verd", &[]));
        assert!(!pane.can_run());
        pane.form = Some(confirmacion(Some("verde"), "verde", &[]));
        assert!(pane.can_run());
        pane.form = Some(confirmacion(None, "", &[]));
        assert!(pane.can_run());
    }

    #[cfg(unix)]
    #[test]
    fn los_secretos_se_borran() {
        let path = con_secreto(&carpeta("borra"), r#"["true"]"#, true);
        let mut pane = ModulePane::new(path, || {});
        espera(|| pane.shared().module.is_ok(), Duration::from_secs(3));
        let valores = HashMap::from([("x".to_string(), "clave".to_string())]);
        pane.press(pane.button_at(ButtonRef::Toml(0)).unwrap(), valores.clone()).unwrap();
        assert!(matches!(&pane.form, Some(Form::Confirm { env, .. }) if env == &[("CLAVE_X".to_string(), "clave".to_string())]));
        pane.answer(true);
        assert!(pane.form.is_none(), "tras lanzar");
        assert!(matches!(&pane.output, Some(Ok(_))));
        pane.form = Some(Form::Fields(ButtonRef::Toml(0), pane.button_at(ButtonRef::Toml(0)).unwrap(), valores));
        assert!(pane.escape());
        assert!(pane.form.is_none(), "tras cancelar");
    }

    #[test]
    fn el_formulario_de_un_paso_viejo_se_cierra() {
        let shared = Shared {
            module: parse("leer = [\"true\"]", "modulo", Path::new("/")),
            blocks: crate::modules::parse_output(PASOS, Path::new("/")).unwrap(),
            error: Some("salió con código 1".into()),
            read_at: Some(Instant::now()),
            reading: false,
            transitions: vec![],
        };
        let mut pane = ModulePane::with_shared(PathBuf::from("/x/m.toml"), shared);
        let r = ButtonRef::Step { block: 0, step: 1 };
        pane.form = Some(Form::Fields(r, boton_de_pasos(), HashMap::from([("x".to_string(), "clave".to_string())])));
        pinta(&mut pane, crate::skins::Skin::Clasico);
        assert!(pane.form.is_none());
    }

    /// El botón del paso «Arrancar» de `PASOS`.
    fn boton_de_pasos() -> Button {
        match crate::modules::parse_output(PASOS, Path::new("/")).unwrap().remove(0) {
            Block::Steps { steps: Ok(mut steps), .. } => steps.remove(1).button.unwrap(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn el_formulario_se_cierra_si_otro_boton_ocupa_su_sitio() {
        let shared = Shared {
            module: parse("leer = [\"true\"]", "modulo", Path::new("/")),
            blocks: crate::modules::parse_output(PASOS, Path::new("/")).unwrap(),
            error: None,
            read_at: Some(Instant::now()),
            reading: false,
            transitions: vec![],
        };
        let mut pane = ModulePane::with_shared(PathBuf::from("/x/m.toml"), shared);
        let r = ButtonRef::Step { block: 0, step: 1 };
        let ahora = pane.button_at(r).unwrap();
        // El formulario se abrió con el botón de antes; una lectura nueva puso otro en el mismo paso.
        let antes = Button { command: vec!["otro".into()], ..ahora.clone() };
        pane.form = Some(Form::Fields(r, antes, HashMap::from([("x".to_string(), "clave".to_string())])));
        pinta(&mut pane, crate::skins::Skin::Clasico);
        assert!(pane.form.is_none(), "el formulario de un botón que cambió se cierra sin sus valores");
        // Con el mismo botón sigue abierto.
        pane.form = Some(Form::Fields(r, ahora, HashMap::new()));
        pinta(&mut pane, crate::skins::Skin::Clasico);
        assert!(matches!(pane.form, Some(Form::Fields(..))));
    }

    #[test]
    fn la_confirmacion_enmascara_el_secreto() {
        let mut pane = ModulePane::idle(PathBuf::from("/x/m.toml"));
        pane.form = Some(confirmacion(Some("verde"), "", &[("CLAVE_X", "clave")]));
        let text = pinta(&mut pane, crate::skins::Skin::Clasico);
        for want in ["CLAVE_X=••••", "Escribe `verde` para confirmar"] {
            assert!(text.contains(want), "falta «{want}» en:\n{text}");
        }
        assert!(!text.contains("clave"), "{text}");
    }

    #[test]
    fn el_campo_secreto_se_enmascara() {
        let toml = "[[boton]]\netiqueta = \"B\"\ncomando = [\"true\"]\n[[boton.campo]]\nid = \"x\"\netiqueta = \"Clave\"\ntipo = \"secreto\"\nenv = \"CLAVE_X\"\n";
        let shared = Shared { module: parse(toml, "m", Path::new("/")), blocks: vec![], error: None, read_at: None, reading: false, transitions: vec![] };
        let mut pane = ModulePane::with_shared(PathBuf::from("/x/m.toml"), shared);
        pane.form = Some(Form::Fields(ButtonRef::Toml(0), pane.button_at(ButtonRef::Toml(0)).unwrap(), HashMap::from([("x".to_string(), "clave".to_string())])));
        let text = pinta(&mut pane, crate::skins::Skin::Clasico);
        assert!(text.contains("Clave"), "{text}");
        assert!(!text.contains("clave"), "{text}");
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
    fn pinta_en_todas_las_skins() {
        let json = r#"{"bloques": [
          {"tipo": "cifra", "titulo": "En marcha", "valor": "3", "estado": "ok"},
          {"tipo": "barra", "titulo": "Disco", "valor": 0.62, "texto": "62 %", "estado": "aviso"},
          {"tipo": "barra", "titulo": "Reparto", "partes": [{"nombre": "A", "valor": 0.9}, {"nombre": "B", "valor": 0.1}]},
          {"tipo": "tabla", "columnas": ["Nombre", "Estado"], "filas": [["web", "arriba"], ["cola", "parado"]]},
          {"tipo": "grafico"},
          {"tipo": "pasos", "titulo": "Entrega", "pasos": [
            {"titulo": "Construir", "detalle": "hecho ayer", "estado": "hecho"},
            {"titulo": "Arrancar", "estado": "actual", "boton": {"etiqueta": "Ir", "comando": ["true"]}},
            {"titulo": "Cortar", "estado": "error"}
          ]}
        ]}"#;
        for skin in crate::skins::ALL {
            let shared = Shared {
                module: parse("leer = [\"true\"]", "modulo", Path::new("/")),
                blocks: crate::modules::parse_output(json, Path::new("/")).unwrap(),
                error: Some("salió con código 1".into()),
                read_at: Some(Instant::now()),
                reading: false,
                transitions: vec![],
            };
            let mut pane = ModulePane::with_shared(PathBuf::from("/x/modulo.toml"), shared);
            let text = pinta(&mut pane, skin);
            // En «Píxel» los títulos van en letra de píxeles (rectángulos, no texto).
            let title = match skin {
                crate::skins::Skin::Retro => "EN MARCHA",
                crate::skins::Skin::Pixel | crate::skins::Skin::PixelNew | crate::skins::Skin::Cosmic => "",
                _ => "En marcha",
            };
            for want in [title, "62 %", "web", "bloque desconocido: grafico", "código 1", "[OK]", "Construir", "hecho ayer", "[>>]", "[XX]"] {
                assert!(text.contains(want), "{skin:?}: falta «{want}» en:\n{text}");
            }
        }
    }

    /// Los textos del panel tras dos frames de 400 × 600.
    fn pinta(pane: &mut ModulePane, skin: crate::skins::Skin) -> String {
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let (look, chrome) = (crate::skins::look(skin, &theme, &pal), crate::skins::chrome(skin, &theme, &pal));
        let ctx = egui::Context::default();
        let mut text = String::new();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 600.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| pane.ui(ui, &look, &chrome, true));
            out.textures_delta.clear();
            text.clear();
            out.shapes.iter().for_each(|c| textos(&c.shape, &mut text));
        }
        text
    }

    #[cfg(unix)]
    /// Un frame del panel en «Clásico» (en «Píxel» los botones no son texto) con `events`: cada texto pintado con su rectángulo, y lo que copió egui.
    fn cuadro(ctx: &egui::Context, pane: &mut ModulePane, events: Vec<egui::Event>) -> (Vec<(String, egui::Rect)>, Option<String>) {
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let skin = crate::skins::Skin::Clasico;
        let (look, chrome) = (crate::skins::look(skin, &theme, &pal), crate::skins::chrome(skin, &theme, &pal));
        // Alto de sobra: egui no pinta lo que queda fuera de la vista.
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 1600.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| pane.ui(ui, &look, &chrome, true));
        out.textures_delta.clear();
        fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), egui::Rect::from_min_size(t.pos, t.galley.size()))),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut texts = vec![];
        out.shapes.iter().for_each(|c| walk(&c.shape, &mut texts));
        let copied = out.platform_output.commands.into_iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t),
            _ => None,
        });
        (texts, copied)
    }

    #[cfg(unix)]
    /// Clic en el centro de `at`: pulsar y soltar en dos frames.
    fn clic(ctx: &egui::Context, pane: &mut ModulePane, at: egui::Pos2) {
        let boton = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        cuadro(ctx, pane, vec![egui::Event::PointerMoved(at), boton(true)]);
        cuadro(ctx, pane, vec![boton(false)]);
    }

    #[cfg(unix)]
    fn sitio(texts: &[(String, egui::Rect)], t: &str) -> egui::Pos2 {
        texts.iter().find(|(x, _)| x == t).unwrap_or_else(|| panic!("no se pinta «{t}»: {texts:?}")).1.center()
    }

    #[cfg(unix)]
    #[test]
    fn recargar_dice_leyendo_mientras_lee() {
        let dir = carpeta("leyendo");
        let marca = dir.join("marca");
        let path = dir.join("modulo.toml");
        // La primera lectura es rápida; las siguientes tardan 2 s.
        let sh = format!("if [ -e {m} ]; then sleep 2; fi; touch {m}; {UN_BLOQUE}", m = marca.display()).replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(&path, format!("cada = 60\nleer = [\"sh\", \"-c\", \"{sh}\"]\n")).unwrap();
        let mut pane = ModulePane::new(path, || {});
        espera(|| !pane.shared().blocks.is_empty() && !pane.shared().reading, Duration::from_secs(3));
        let ctx = egui::Context::default();
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        clic(&ctx, &mut pane, sitio(&texts, "Recargar"));
        espera(|| pane.shared().reading, Duration::from_secs(1));
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        assert!(texts.iter().any(|(t, _)| t == "leyendo…"), "la cabecera no dice «leyendo…»: {texts:?}");
    }

    #[cfg(unix)]
    #[test]
    fn sin_leer_no_hay_recargar() {
        let (mut pane, ctx) = con_salida("sin-recargar");
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        assert!(!texts.iter().any(|(t, _)| t == "Recargar"), "un módulo sin `leer` no tiene nada que recargar: {texts:?}");
    }

    #[cfg(unix)]
    #[test]
    fn recargar_lee_otra_vez() {
        let dir = carpeta("recargar");
        let cuenta = dir.join("cuenta");
        let path = dir.join("modulo.toml");
        let sh = format!("echo x >> {}; {UN_BLOQUE}", cuenta.display()).replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(&path, format!("cada = 60\nleer = [\"sh\", \"-c\", \"{sh}\"]\n")).unwrap();
        let mut pane = ModulePane::new(path, || {});
        let lineas = || std::fs::read_to_string(&cuenta).map_or(0, |t| t.lines().count());
        espera(|| !pane.shared().blocks.is_empty() && !pane.shared().reading, Duration::from_secs(3));
        assert_eq!(lineas(), 1);
        let ctx = egui::Context::default();
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        let at = sitio(&texts, "Recargar");
        clic(&ctx, &mut pane, at);
        espera(|| lineas() == 2, Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn pinta_la_salida_del_boton() {
        let mut pane = ModulePane::new(con_boton(&carpeta("pinta"), r#"["sh", "-c", "echo hecho; echo mal >&2; exit 2"]"#), || {});
        espera(|| pane.shared().module.is_ok(), Duration::from_secs(3));
        assert_eq!(pane.last_output(), None);
        pane.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        espera(|| acabado(&mut pane), Duration::from_secs(3));
        assert_eq!(pane.last_output().as_deref(), Some("hecho\nmal"), "Ctrl+Shift+S copia stdout y stderr");
        let text = pinta(&mut pane, crate::skins::Skin::Clasico);
        for want in ["B\n", "$ sh -c echo hecho; echo mal >&2; exit 2", "[FAIL] 2", "hecho"] {
            assert!(text.contains(want), "falta «{want}» en:\n{text}");
        }
    }

    #[test]
    fn texto_de_la_salida() {
        assert_eq!(output_text(&["echo".into(), "hola".into()], "hola\n", ""), "$ echo hola\nhola");
        assert_eq!(output_text(&["x".into()], "", "mal\n"), "$ x\nmal");
        assert_eq!(output_text(&["x".into()], "a\n", "b"), "$ x\na\nb");
    }

    /// Panel con un botón `echo hola` ya acabado y pintado dos veces.
    #[cfg(unix)]
    fn con_salida(nombre: &str) -> (ModulePane, egui::Context) {
        let mut pane = ModulePane::new(con_boton(&carpeta(nombre), r#"["echo", "hola"]"#), || {});
        espera(|| pane.shared().module.is_ok(), Duration::from_secs(3));
        pane.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        espera(|| acabado(&mut pane), Duration::from_secs(3));
        let ctx = egui::Context::default();
        cuadro(&ctx, &mut pane, vec![]);
        (pane, ctx)
    }

    #[cfg(unix)]
    #[test]
    fn copiar_la_salida() {
        let (mut pane, ctx) = con_salida("copiar");
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        let at = sitio(&texts, "Copiar");
        let boton = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        cuadro(&ctx, &mut pane, vec![egui::Event::PointerMoved(at), boton(true)]);
        let (_, copied) = cuadro(&ctx, &mut pane, vec![boton(false)]);
        assert_eq!(copied.as_deref(), Some("$ echo hola\nhola"));
    }

    #[cfg(unix)]
    #[test]
    fn seleccionar_la_salida() {
        let (mut pane, ctx) = con_salida("seleccionar");
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        let r = texts.iter().find(|(t, _)| t == "hola").unwrap_or_else(|| panic!("no se pinta la salida: {texts:?}")).1;
        let (a, b) = (r.left_center() + egui::vec2(1.0, 0.0), r.right_center() - egui::vec2(1.0, 0.0));
        let boton = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        cuadro(&ctx, &mut pane, vec![egui::Event::PointerMoved(a), boton(a, true)]);
        cuadro(&ctx, &mut pane, vec![egui::Event::PointerMoved(b)]);
        cuadro(&ctx, &mut pane, vec![boton(b, false)]);
        let (_, copied) = cuadro(&ctx, &mut pane, vec![egui::Event::Copy]);
        assert!(copied.as_deref().is_some_and(|c| !c.is_empty() && "hola".contains(c)), "{copied:?}");
    }

    #[cfg(unix)]
    #[test]
    fn plegar_la_salida() {
        let (mut pane, ctx) = con_salida("plegar");
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        clic(&ctx, &mut pane, sitio(&texts, "▾ Salida"));
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        assert!(!texts.iter().any(|(t, _)| t == "hola"), "plegada no enseña la salida: {texts:?}");
        clic(&ctx, &mut pane, sitio(&texts, "▸ Salida"));
        let (texts, _) = cuadro(&ctx, &mut pane, vec![]);
        assert!(texts.iter().any(|(t, _)| t == "hola"), "desplegada la enseña: {texts:?}");
    }

    /// Arrastrar el borde de la consola la agranda y la encoge: la fila «▾ Salida» sigue al puntero en los dos sentidos.
    #[cfg(unix)]
    #[test]
    fn cambiar_el_alto_de_la_salida() {
        let (mut pane, ctx) = con_salida("alto");
        let salida = |pane: &mut ModulePane| sitio(&cuadro(&ctx, pane, vec![]).0, "▾ Salida").y;
        let arrastra = |pane: &mut ModulePane, dy: f32| {
            let y0 = salida(pane);
            // El borde que se arrastra va justo encima de la fila «▾ Salida».
            let (a, b) = (egui::pos2(200.0, y0 - 14.0), egui::pos2(200.0, y0 - 14.0 + dy));
            let boton = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            cuadro(&ctx, pane, vec![egui::Event::PointerMoved(a), boton(a, true)]);
            cuadro(&ctx, pane, vec![egui::Event::PointerMoved(b)]);
            cuadro(&ctx, pane, vec![boton(b, false)]);
            cuadro(&ctx, pane, vec![]);
            salida(pane) - y0
        };
        let sube = arrastra(&mut pane, -200.0);
        assert!((sube + 200.0).abs() < 2.0, "al subir el borde 200, la fila se movió {sube}");
        let baja = arrastra(&mut pane, 300.0);
        assert!((baja - 300.0).abs() < 2.0, "al bajar el borde 300, la fila se movió {baja}");
    }

    /// Módulo de un botón con `comando` = `argv` (en TOML) y `carpeta` = `dir`, sin `leer`.
    #[cfg(unix)]
    fn con_boton(dir: &Path, argv: &str) -> PathBuf {
        let path = dir.join("modulo.toml");
        std::fs::write(&path, format!("carpeta = \"{}\"\n[[boton]]\netiqueta = \"B\"\ncomando = {argv}\n", dir.display())).unwrap();
        path
    }

    #[cfg(unix)]
    fn salida_de(pane: &ModulePane) -> String {
        match &pane.output {
            Some(Ok((_, run))) => run.state.lock().unwrap().out.clone(),
            _ => String::new(),
        }
    }

    #[cfg(unix)]
    fn codigo(pane: &ModulePane) -> Option<i32> {
        match &pane.output {
            Some(Ok((_, run))) => run.state.lock().unwrap().code,
            _ => None,
        }
    }

    /// El botón acabó y el panel soltó la reserva.
    #[cfg(unix)]
    fn acabado(pane: &mut ModulePane) -> bool {
        pane.poll();
        codigo(pane).is_some() && !pane.held
    }

    #[cfg(unix)]
    #[test]
    fn boton_ejecuta_y_relee() {
        let dir = carpeta("boton");
        let cuenta = dir.join("cuenta");
        let path = dir.join("modulo.toml");
        let leer = format!("echo x >> {}; {UN_BLOQUE}", cuenta.display()).replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(
            &path,
            format!("cada = 60\nleer = [\"sh\", \"-c\", \"{leer}\"]\n[[boton]]\netiqueta = \"B\"\ncomando = [\"sh\", \"-c\", \"echo hecho\"]\n"),
        )
        .unwrap();
        let lecturas = || std::fs::read_to_string(&cuenta).map_or(0, |t| t.lines().count());
        let mut pane = ModulePane::new(path, || {});
        espera(|| lecturas() >= 1 && pane.shared().module.is_ok(), Duration::from_secs(3));
        pane.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        espera(|| salida_de(&pane).contains("hecho") && acabado(&mut pane), Duration::from_secs(3));
        espera(|| lecturas() >= 2, Duration::from_secs(3));
    }

    /// Un botón que acaba durante una lectura lenta la corta y lanza otra ya: no espera a que acabe la de antes.
    #[cfg(unix)]
    #[test]
    fn boton_corta_la_lectura_en_curso() {
        let dir = carpeta("corta");
        let cuenta = dir.join("cuenta");
        let path = dir.join("modulo.toml");
        let leer = format!("echo x >> {}; sleep 10; {UN_BLOQUE}", cuenta.display()).replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(
            &path,
            format!("cada = 60\nleer = [\"sh\", \"-c\", \"{leer}\"]\n[[boton]]\netiqueta = \"B\"\ncomando = [\"sh\", \"-c\", \"echo hecho\"]\n"),
        )
        .unwrap();
        let lecturas = || std::fs::read_to_string(&cuenta).map_or(0, |t| t.lines().count());
        let mut pane = ModulePane::new(path, || {});
        espera(|| lecturas() >= 1 && pane.shared().module.is_ok(), Duration::from_secs(3));
        pane.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        espera(|| acabado(&mut pane), Duration::from_secs(3));
        espera(|| lecturas() >= 2, Duration::from_secs(3));
        assert!(pane.shared().error.is_none(), "la lectura cortada no es un error: {:?}", pane.shared().error);
    }

    #[cfg(unix)]
    #[test]
    fn esc_corta_el_boton() {
        let mut pane = ModulePane::new(con_boton(&carpeta("esc"), r#"["sleep", "30"]"#), || {});
        espera(|| pane.shared().module.is_ok(), Duration::from_secs(3));
        pane.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        assert!(pane.escape());
        espera(|| codigo(&pane) == Some(-1), Duration::from_secs(3));
        pane.poll();
        assert!(running(pane.path()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn un_boton_a_la_vez_entre_paneles() {
        let path = con_boton(&carpeta("dos"), r#"["sleep", "30"]"#);
        let (mut primero, mut segundo) = (ModulePane::new(path.clone(), || {}), ModulePane::new(path, || {}));
        espera(|| primero.shared().module.is_ok() && segundo.shared().module.is_ok(), Duration::from_secs(3));
        primero.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        assert!(segundo.start(ButtonRef::Toml(0), &HashMap::new()).is_err());
        // Soltar `primero` mata su `sleep`.
    }

    #[cfg(unix)]
    #[test]
    fn cerrar_el_panel_libera_el_boton() {
        let dir = carpeta("cerrar");
        let path = con_boton(&dir, r#"["sh", "-c", "echo $$ > pid; sleep 30"]"#);
        let mut pane = ModulePane::new(path.clone(), || {});
        espera(|| pane.shared().module.is_ok(), Duration::from_secs(3));
        pane.start(ButtonRef::Toml(0), &HashMap::new()).unwrap();
        let fichero = dir.join("pid");
        espera(|| std::fs::read_to_string(&fichero).is_ok_and(|t| t.ends_with('\n')), Duration::from_secs(3));
        let pid = std::fs::read_to_string(&fichero).unwrap().trim().to_string();
        drop(pane);
        assert!(running(&path).is_none());
        espera(|| !Path::new(&format!("/proc/{pid}")).exists(), Duration::from_secs(4));
    }

    #[test]
    fn fichero_borrado_da_error() {
        let pane = ModulePane::new(carpeta("borrado").join("no-existe.toml"), || {});
        espera(|| pane.shared().module.as_ref().is_err_and(|e| e.contains("no-existe.toml")), Duration::from_secs(2));
        assert_eq!(pane.name(), "no-existe");
    }
}
