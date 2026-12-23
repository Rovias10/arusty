//! Tareas en worktree en la interfaz: la lista (`Tasks`), las órdenes en marcha de cada tarea (`Job`), el formulario
//! «Nueva tarea» y la tarjeta de una tarea, pintados con la skin. Lo que lee git va en hilos
//! (`tasks::merge_problems`, `archive_problems`, `write_diff`); cada paso se lanza con `bang::spawn_argv` y `poll`
//! los encadena cuando el anterior acaba (el hilo de salida del paso avisa con `wake`).

use crate::bang::Run;
use crate::config::Theme;
use crate::conversation_view::{Mark, tool_mark};
use crate::module_view::{button, caption, style, title_ui};
use crate::sidebar::Tone;
use crate::skins::{Look, Skin};
use crate::store::Store;
use crate::tasks::{self, Project, Step, Task};
use crate::themes::Palette;
use crate::themes::scale::{LINE, S1, S2, S3};
use crate::viewer::rgb;
use egui::{RichText, Stroke};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Ancho de la tarjeta y del formulario.
const CARD_W: f32 = S2 * 70.0;
/// Alto máximo de la salida de las órdenes en la tarjeta.
const OUTPUT_H: f32 = S2 * 36.0;
/// Líneas visibles del campo «Encargo».
const PROMPT_ROWS: usize = 4;
/// Ancho del campo «Nombre corto».
const NAME_W: f32 = S2 * 24.0;
/// Hueco de la marca (`[ .. ]`) de una orden que aún no se ha lanzado.
const PENDING: &str = "      ";
/// Ejemplo que enseña el formulario si no hay ningún proyecto.
const EXAMPLE: &str = "repo = \"~/dev/mi-repo\"\nbase = \"main\"\npreparar = [\"npm\", \"ci\"]\ncomprobar = [[\"npm\", \"test\"], [\"npm\", \"run\", \"lint\"]]\nmax_compilando = 2";

/// Lo que rellena un hilo y lee la interfaz: `None` mientras trabaja.
type Shared<T> = Arc<Mutex<Option<T>>>;
type Wake = Arc<dyn Fn() + Send + Sync>;
type Vars = Vec<(String, String)>;

fn take<T>(s: &Shared<T>) -> Option<T> {
    s.lock().ok()?.take()
}

/// Un proyecto leído con el grupo de la barra lateral de su repo (`stats::resolve_project`), o `(fichero, error)`.
type Loaded = Vec<Result<(Project, String), (String, String)>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JobKind {
    Create,
    Check,
    Merge,
    Archive,
}

/// Las órdenes de una acción, una tras otra; para en la primera que falla.
pub struct Job {
    kind: JobKind,
    steps: Vec<Step>,
    /// Pasos lanzados, en orden: su `Run` o el error al lanzarlo.
    runs: Vec<Result<Run, String>>,
    /// `Some(true)`: todos acabaron con 0. `Some(false)`: uno falló o se cortó.
    done: Option<bool>,
    /// Variables del entorno de la pestaña activa al pedir la acción (`envs::Env::process_vars`).
    vars: Vars,
}

impl Job {
    fn new(kind: JobKind, steps: Vec<Step>, vars: Vars, wake: &Wake) -> Job {
        let mut job = Job { kind, steps, runs: vec![], done: None, vars };
        job.advance(wake);
        job
    }

    /// Lanza el paso siguiente si el anterior acabó bien, o da el trabajo por acabado. `true` si cambió algo.
    fn advance(&mut self, wake: &Wake) -> bool {
        let mut changed = false;
        while self.done.is_none() {
            let last = self.runs.last().map(|r| r.as_ref().map(|run| run.state.lock().map_or(Some(-1), |s| s.code)));
            match last {
                Some(Err(_)) => self.done = Some(false),
                Some(Ok(None)) => break,
                Some(Ok(Some(code))) if code != 0 => self.done = Some(false),
                _ if self.runs.len() == self.steps.len() => self.done = Some(true),
                _ => {
                    let s = &self.steps[self.runs.len()];
                    let w = wake.clone();
                    let run = crate::bang::spawn_argv_env(&s.argv, &s.dir, &self.vars, move || w()).map_err(|e| format!("no se pudo lanzar `{}`: {e}", s.argv[0]));
                    self.runs.push(run);
                }
            }
            changed = true;
        }
        changed
    }

    fn running(&self) -> bool {
        self.done.is_none()
    }

    /// El paso `i` acabó con 0.
    fn step_ok(&self, i: usize) -> bool {
        matches!(self.runs.get(i), Some(Ok(r)) if r.state.lock().is_ok_and(|s| s.code == Some(0)))
    }

    /// `Esc` o «Detener»: corta el paso en marcha (SIGTERM; la segunda vez, SIGKILL).
    fn kill(&self) {
        if let Some(Ok(r)) = self.runs.last() {
            r.kill();
        }
    }
}

/// Qué pide una fila de tarea de la barra lateral o la tarjeta.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TaskOp {
    Card,
    Chat,
    Diff,
    Check,
    Merge,
    Archive,
    /// Corta la comprobación en marcha o la saca de la cola.
    Stop,
}

/// Lo que tiene que hacer `App` por las tareas.
pub enum TaskEvent {
    /// Abrir (o enfocar) el chat de la tarea en su worktree. `prompt`: el encargo, que se envía al abrirlo.
    Chat { key: String, cwd: PathBuf, session: Option<String>, account: Option<u32>, model: Option<String>, prompt: Option<String> },
    /// Abrir en el visor el diff que escribió «Ver diff».
    Diff(PathBuf),
}

/// Una fila de tarea para la barra lateral: grupo (cabecera), nombre, estado y su etiqueta de «Retro».
#[derive(Clone, Debug, PartialEq)]
pub struct TaskRow {
    pub key: String,
    pub group: String,
    pub name: String,
    pub text: String,
    pub tone: Tone,
    /// Etiqueta de cinco caracteres de «Retro», como `sidebar::retro_tag`.
    pub tag: &'static str,
    /// Tiene una orden en marcha: el marcador late.
    pub busy: bool,
}

/// Confirmación de «Fusionar» o «Archivar»: lo que dijo git (`problems`) y, en «Archivar», «borrar igualmente».
struct Confirm {
    kind: JobKind,
    /// Problemas y si existe la carpeta del worktree; `None` mientras mira git.
    check: Shared<Result<(Vec<String>, bool), String>>,
    got: Option<Result<(Vec<String>, bool), String>>,
    force: bool,
}

struct Entry {
    task: Task,
    job: Option<Job>,
    /// Ya está en la base de datos (al crear, cuando `git worktree add` acaba bien).
    stored: bool,
    /// Encargo y modelo que se envían al abrir el chat por primera vez.
    prompt: Option<String>,
    model: Option<String>,
    confirm: Option<Confirm>,
    diff: Option<Shared<Result<PathBuf, String>>>,
    /// Error de la última acción que no es una orden (diff, git).
    notice: Option<String>,
    /// Variables del entorno de la pestaña activa cuando se pidió la última acción: las llevan sus órdenes, también
    /// una comprobación que arranca más tarde desde la cola.
    vars: Vars,
}

impl Entry {
    fn new(task: Task, stored: bool) -> Entry {
        Entry { task, job: None, stored, prompt: None, model: None, confirm: None, diff: None, notice: None, vars: vec![] }
    }
}

/// Formulario «Nueva tarea».
#[derive(Default)]
struct Form {
    /// `stem` del proyecto elegido.
    project: String,
    name: String,
    prompt: String,
    account: Option<u32>,
    model: String,
    /// Tarea que se está creando con este formulario: su salida sale aquí.
    creating: Option<String>,
    /// La creación falló antes de existir el worktree: su salida (la tarea ya no está en la lista).
    failed: Option<Job>,
    /// Por qué no se pudo empezar a crear (nombre repetido, sin proyecto).
    error: Option<String>,
}

/// Lo que piden las variables de depuración, para cuando estén leídos los proyectos.
pub enum Debug {
    /// `ARUSTY_TAREA_NUEVA=<nombre>[:<encargo>]`: el formulario relleno.
    Form(String, String),
    /// `ARUSTY_TAREA_CREAR=<nombre>:<encargo>`: crearla en el primer proyecto, como al pulsar «Crear».
    Create(String, String),
    /// `ARUSTY_TAREA=<proyecto>/<nombre>[:<acción>]`: su tarjeta y, si se da, la acción.
    Card(String, Option<TaskOp>),
}

pub struct Tasks {
    store: Option<Store>,
    entries: Vec<Entry>,
    projects: Shared<Loaded>,
    loaded: Loaded,
    /// Ya se leyeron los proyectos una vez: lo que piden las variables de depuración se puede aplicar.
    ready: bool,
    /// Claves de las tareas que esperan para comprobar, en orden de llegada.
    queue: Vec<String>,
    wake: Wake,
    /// Tarea con la tarjeta abierta.
    card: Option<String>,
    form: Option<Form>,
    debug: Vec<Debug>,
    /// Carpeta de los `.toml` de proyecto (`tasks::dir`).
    dir: PathBuf,
    /// Variables del entorno de la pestaña activa (`App` las pone antes de cada acción y de pintar).
    pub vars: Vars,
}

impl Tasks {
    /// Lee las tareas guardadas en `db` y, en un hilo, los proyectos. `wake` despierta a la interfaz.
    pub fn new(db: &Path, wake: impl Fn() + Send + Sync + 'static) -> Tasks {
        let tasks = Tasks::build(db, tasks::dir(), wake);
        tasks.load_projects();
        tasks
    }

    /// Las tareas guardadas, sin leer los proyectos de `dir`.
    fn build(db: &Path, dir: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Tasks {
        let store = Store::open(db).map_err(|e| eprintln!("aviso: las tareas no se guardarán: {e}")).ok();
        let entries = store.as_ref().map(Store::tasks).unwrap_or_default().into_iter().map(|t| Entry::new(t, true)).collect();
        Tasks {
            store,
            entries,
            projects: Arc::default(),
            loaded: vec![],
            ready: false,
            queue: vec![],
            wake: Arc::new(wake),
            card: None,
            form: None,
            debug: vec![],
            dir,
            vars: vec![],
        }
    }

    /// Relee la carpeta de proyectos en un hilo.
    fn load_projects(&self) {
        let (out, wake, dir) = (self.projects.clone(), self.wake.clone(), self.dir.clone());
        std::thread::spawn(move || {
            let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
            let list = tasks::list(&dir, &home)
                .into_iter()
                .map(|r| r.map(|p| {
                    let group = stats::resolve_project(&p.repo.to_string_lossy());
                    (p, group)
                }))
                .collect();
            if let Ok(mut o) = out.lock() {
                *o = Some(list);
            }
            wake();
        });
    }

    fn project(&self, stem: &str) -> Option<&Project> {
        self.loaded.iter().flatten().map(|(p, _)| p).find(|p| p.stem == stem)
    }

    /// Grupos de la barra lateral con un proyecto de tareas: su cabecera tiene «Nueva tarea…».
    pub fn groups(&self) -> Vec<String> {
        self.loaded.iter().flatten().map(|(_, g)| g.clone()).collect()
    }

    pub fn debug(&mut self, d: Debug) {
        self.debug.push(d);
        (self.wake)();
    }

    /// La tarjeta o el formulario están abiertos.
    pub fn visible(&self) -> bool {
        self.card.is_some() || self.form.is_some()
    }

    /// Abre «Nueva tarea» con el proyecto del grupo `group` (cabecera de la barra), si tiene uno.
    pub fn open_form(&mut self, group: Option<&str>) {
        self.load_projects();
        let project = group
            .and_then(|g| self.loaded.iter().flatten().find(|(_, pg)| pg == g))
            .or_else(|| self.loaded.iter().flatten().next())
            .map(|(p, _)| p.stem.clone())
            .unwrap_or_default();
        self.form = Some(Form { project, model: "default".into(), ..Form::default() });
    }

    fn entry(&mut self, key: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.task.key() == key)
    }

    /// El chat de la tarea `key` ya tiene sesión: se guarda para volver a ella.
    pub fn set_session(&mut self, key: &str, session: &str) {
        let Some(e) = self.entries.iter_mut().find(|e| e.task.key() == key) else { return };
        e.task.session = Some(session.to_string());
        if e.stored
            && let Some(s) = &self.store
        {
            s.save_task(&e.task);
        }
    }

    /// Filas de la barra lateral, en el orden en que se crearon.
    pub fn rows(&self) -> Vec<TaskRow> {
        self.entries
            .iter()
            .map(|e| {
                let key = e.task.key();
                let queued = self.queue.contains(&key);
                let (text, tone, tag) = phase(e, queued);
                TaskRow { group: e.task.group.clone(), name: e.task.branch(), text, tone, tag, busy: queued || e.job.as_ref().is_some_and(Job::running), key }
            })
            .collect()
    }

    /// Una acción sobre la tarea `key`. Las que cambian git abren su confirmación en la tarjeta.
    pub fn act(&mut self, key: &str, op: TaskOp) -> Vec<TaskEvent> {
        let wake = self.wake.clone();
        let check = self.entries.iter().find(|e| e.task.key() == key).and_then(|e| Some(tasks::check_steps(self.project(&e.task.project)?, &e.task)));
        let mut events = vec![];
        let queued = self.queue.iter().any(|k| k == key);
        let vars = self.vars.clone();
        let Some(e) = self.entry(key) else { return events };
        let busy = e.job.as_ref().is_some_and(Job::running);
        e.notice = None;
        if !busy && !queued {
            e.vars = vars;
        }
        match op {
            TaskOp::Card => {}
            TaskOp::Chat => events.push(TaskEvent::Chat {
                key: key.to_string(),
                cwd: e.task.worktree(),
                session: e.task.session.clone(),
                account: e.task.account,
                model: e.model.take(),
                prompt: e.prompt.take(),
            }),
            TaskOp::Diff => {
                let (out, task) = (Arc::<Mutex<Option<_>>>::default(), e.task.clone());
                e.diff = Some(out.clone());
                std::thread::spawn(move || {
                    let r = tasks::write_diff(&task, &tasks::diff_dir());
                    if let Ok(mut o) = out.lock() {
                        *o = Some(r);
                    }
                    wake();
                });
            }
            TaskOp::Stop => {
                if let Some(j) = e.job.as_ref().filter(|j| j.running()) {
                    j.kill();
                }
                self.queue.retain(|k| k != key);
            }
            TaskOp::Check if busy || queued => {}
            TaskOp::Check => match check {
                None => e.notice = Some(format!("No encuentro el proyecto «{}» en {}", e.task.project, tasks::dir().display())),
                Some(steps) if steps.is_empty() => e.notice = Some("El proyecto no tiene `comprobar`.".into()),
                Some(_) => self.queue.push(key.to_string()),
            },
            TaskOp::Merge | TaskOp::Archive if busy => e.notice = Some("Espera a que acabe la orden en marcha.".into()),
            TaskOp::Merge | TaskOp::Archive => {
                let kind = if op == TaskOp::Merge { JobKind::Merge } else { JobKind::Archive };
                let (out, task) = (Arc::<Mutex<Option<_>>>::default(), e.task.clone());
                e.confirm = Some(Confirm { kind, check: out.clone(), got: None, force: false });
                std::thread::spawn(move || {
                    let r = if kind == JobKind::Merge { tasks::merge_problems(&task).map(|p| (p, true)) } else { tasks::archive_problems(&task) };
                    if let Ok(mut o) = out.lock() {
                        *o = Some(r);
                    }
                    wake();
                });
            }
        }
        if op != TaskOp::Chat {
            self.card = Some(key.to_string());
        }
        self.poll_queue();
        events
    }

    /// Arranca las comprobaciones de la cola que caben en `max_compilando`.
    fn poll_queue(&mut self) {
        let running = self.entries.iter().filter(|e| e.job.as_ref().is_some_and(|j| j.kind == JobKind::Check && j.running())).count();
        let limits: Vec<usize> = self
            .queue
            .iter()
            .map(|k| self.entries.iter().find(|e| e.task.key() == *k).and_then(|e| self.project(&e.task.project)).map_or(tasks::DEFAULT_MAX_BUILDING, |p| p.max_building))
            .collect();
        let start: Vec<String> = tasks::admit(&limits, running).into_iter().map(|i| self.queue[i].clone()).collect();
        self.queue.retain(|k| !start.contains(k));
        for key in start {
            let steps = self.entries.iter().find(|e| e.task.key() == key).and_then(|e| Some(tasks::check_steps(self.project(&e.task.project)?, &e.task)));
            let wake = self.wake.clone();
            if let (Some(steps), Some(e)) = (steps, self.entry(&key)) {
                e.job = Some(Job::new(JobKind::Check, steps, e.vars.clone(), &wake));
            }
        }
    }

    /// Recoge lo que acabaron los hilos y las órdenes, encadena pasos y arranca la cola. Lo llama `App` con cada
    /// `UserEvent::Tasks` (y en cada frame con la tarjeta abierta).
    pub fn poll(&mut self) -> Vec<TaskEvent> {
        let mut events = vec![];
        if let Some(list) = take(&self.projects) {
            (self.loaded, self.ready) = (list, true);
            // El formulario abierto antes de leer los proyectos (o con uno que ya no está) pasa al primero.
            let first = self.loaded.iter().flatten().next().map(|(p, _)| p.stem.clone()).unwrap_or_default();
            if let Some(f) = self.form.as_mut()
                && !self.loaded.iter().flatten().any(|(p, _)| p.stem == f.project)
            {
                f.project = first;
            }
        }
        if self.ready {
            for d in std::mem::take(&mut self.debug) {
                events.extend(self.apply_debug(d));
            }
        }
        let wake = self.wake.clone();
        let mut removed = vec![];
        for e in &mut self.entries {
            let key = e.task.key();
            if let Some(c) = &mut e.confirm
                && let Some(r) = take(&c.check)
            {
                c.got = Some(r);
            }
            if let Some(d) = &e.diff
                && let Some(r) = take(d)
            {
                e.diff = None;
                match r {
                    Ok(path) => events.push(TaskEvent::Diff(path)),
                    Err(err) => e.notice = Some(err),
                }
            }
            let Some(job) = e.job.as_mut() else { continue };
            let was = job.running();
            job.advance(&wake);
            // El worktree ya existe: desde aquí la tarea se recuerda aunque falle `preparar`.
            if job.kind == JobKind::Create && !e.stored && job.step_ok(0) {
                e.stored = true;
                if let Some(s) = &self.store {
                    s.save_task(&e.task);
                }
            }
            if !was || job.running() {
                continue;
            }
            let ok = job.done == Some(true);
            match job.kind {
                JobKind::Create if ok => {
                    events.push(TaskEvent::Chat {
                        key: key.clone(),
                        cwd: e.task.worktree(),
                        session: None,
                        account: e.task.account,
                        model: e.model.take(),
                        prompt: e.prompt.take(),
                    });
                    if self.form.as_ref().is_some_and(|f| f.creating.as_deref() == Some(key.as_str())) {
                        self.form = None;
                    }
                }
                JobKind::Create if !e.stored => removed.push(key),
                JobKind::Merge if ok => {
                    e.task.merged = true;
                    if let Some(s) = &self.store {
                        s.save_task(&e.task);
                    }
                }
                JobKind::Archive if ok => removed.push(key),
                _ => {}
            }
        }
        for key in removed {
            let Some(i) = self.entries.iter().position(|e| e.task.key() == key) else { continue };
            let e = self.entries.remove(i);
            if e.stored
                && let Some(s) = &self.store
            {
                s.delete_task(&e.task.project, &e.task.name);
            }
            if let Some(f) = self.form.as_mut().filter(|f| f.creating.as_deref() == Some(key.as_str())) {
                f.creating = None;
                f.failed = e.job;
            }
            if self.card.as_deref() == Some(key.as_str()) {
                self.card = None;
            }
        }
        self.poll_queue();
        events
    }

    fn apply_debug(&mut self, d: Debug) -> Vec<TaskEvent> {
        match d {
            Debug::Form(name, prompt) => {
                self.open_form(None);
                if let Some(f) = self.form.as_mut() {
                    (f.name, f.prompt) = (name, prompt);
                }
                vec![]
            }
            Debug::Create(name, prompt) => {
                self.open_form(None);
                if let Some(f) = self.form.as_mut() {
                    (f.name, f.prompt) = (name, prompt);
                }
                if let Err(e) = self.create() {
                    eprintln!("aviso: ARUSTY_TAREA_CREAR: {e}");
                }
                vec![]
            }
            Debug::Card(key, op) => self.act(&key, op.unwrap_or(TaskOp::Card)),
        }
    }

    /// `Esc`: cierra la confirmación; si no hay, corta la orden en marcha de la tarjeta o la saca de la cola; si
    /// tampoco, cierra la tarjeta o el formulario. `false` si no había nada abierto.
    pub fn escape(&mut self) -> bool {
        if let Some(f) = self.form.as_ref() {
            let creating = f.creating.clone();
            match creating.as_deref().and_then(|k| self.entries.iter().find(|e| e.task.key() == k)).and_then(|e| e.job.as_ref()).filter(|j| j.running()) {
                Some(job) => job.kill(),
                None => self.form = None,
            }
            return true;
        }
        let Some(key) = self.card.clone() else { return false };
        let queued = self.queue.iter().position(|k| *k == key);
        let Some(e) = self.entry(&key) else {
            self.card = None;
            return true;
        };
        if e.confirm.take().is_some() {
            return true;
        }
        if let Some(job) = e.job.as_ref().filter(|j| j.running()) {
            job.kill();
            return true;
        }
        match queued {
            Some(i) => {
                self.queue.remove(i);
            }
            None => self.card = None,
        }
        true
    }

    /// Crea la tarea del formulario: la añade a la lista y lanza `git worktree add` y `preparar`.
    fn create(&mut self) -> Result<(), String> {
        let f = self.form.as_ref().ok_or("el formulario está cerrado")?;
        let (p, group) = self.loaded.iter().flatten().find(|(p, _)| p.stem == f.project).cloned().ok_or("elige un proyecto")?;
        let name = f.name.trim().to_string();
        tasks::valid_name(&name)?;
        let task = Task {
            project: p.stem.clone(),
            group,
            name,
            repo: p.repo.clone(),
            base: p.base.clone(),
            session: None,
            account: f.account,
            created: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64),
            merged: false,
        };
        let key = task.key();
        if self.entries.iter().any(|e| e.task.key() == key) {
            return Err(format!("ya hay una tarea «{}» en este proyecto", task.name));
        }
        let mut e = Entry::new(task, false);
        let prompt = f.prompt.trim().to_string();
        e.prompt = Some(prompt).filter(|p| !p.is_empty());
        e.model = Some(f.model.clone()).filter(|m| !m.is_empty() && m != "default");
        e.vars = self.vars.clone();
        e.job = Some(Job::new(JobKind::Create, tasks::create_steps(&p, &e.task), e.vars.clone(), &self.wake));
        self.entries.push(e);
        if let Some(f) = self.form.as_mut() {
            (f.creating, f.failed) = (Some(key), None);
        }
        Ok(())
    }

    /// Pinta el formulario o la tarjeta abiertos. `accounts`: cuentas de `cswap` (número y nombre).
    pub fn ui(&mut self, ctx: &egui::Context, theme: &Theme, pal: &Palette, skin: Skin, accounts: &[(u32, String)]) -> Vec<TaskEvent> {
        if !self.visible() {
            return vec![];
        }
        let look = crate::skins::look(skin, theme, pal);
        let chrome = crate::skins::chrome(skin, theme, pal);
        let mut events = vec![];
        let mut clicks: Vec<TaskOp> = vec![];
        let mut close = false;
        let mut run: Option<bool> = None;
        let mut create = false;
        let mut chat_anyway = false;
        let id = if self.form.is_some() { "tarea-nueva" } else { "tarea" };
        egui::Window::new(id)
            .id(egui::Id::unique(id))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                skinned(ui, theme, pal, &look, &chrome, |ui| {
                    ui.set_width(CARD_W);
                    if self.form.is_some() {
                        (create, close, chat_anyway) = self.form_ui(ui, &look, &chrome, accounts);
                    } else {
                        (clicks, close, run) = self.card_ui(ui, &look, &chrome);
                    }
                });
            });
        if create {
            let result = self.create();
            if let Some(f) = self.form.as_mut() {
                f.error = result.err();
            }
        }
        if chat_anyway
            && let Some(key) = self.form.as_ref().and_then(|f| f.creating.clone())
        {
            self.form = None;
            events.extend(self.act(&key, TaskOp::Chat));
        }
        if close {
            self.form = None;
            self.card = None;
        }
        if let Some(key) = self.card.clone() {
            for op in clicks {
                events.extend(self.act(&key, op));
            }
            if let Some(yes) = run {
                self.run_confirmed(&key, yes);
            }
        }
        events
    }

    /// Ejecuta (`yes`) o descarta la confirmación abierta de la tarea `key`. Solo ejecuta si git no puso problemas o,
    /// en «Archivar», con «borrar igualmente».
    fn run_confirmed(&mut self, key: &str, yes: bool) {
        let wake = self.wake.clone();
        let Some(e) = self.entry(key) else { return };
        let Some(c) = e.confirm.take() else { return };
        if yes && allowed(&c) {
            let steps = planned(&e.task, &c);
            e.job = Some(Job::new(c.kind, steps, e.vars.clone(), &wake));
        }
    }

    /// Tarjeta de la tarea: datos, botones, confirmación y salida de la última orden. Devuelve lo pulsado, si se
    /// cierra y la respuesta a la confirmación.
    fn card_ui(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &crate::skins::Chrome) -> (Vec<TaskOp>, bool, Option<bool>) {
        let (mut ops, mut close, mut run) = (vec![], false, None);
        let Some(key) = self.card.clone() else { return (ops, true, run) };
        let running_checks = self.entries.iter().filter(|e| e.job.as_ref().is_some_and(|j| j.kind == JobKind::Check && j.running())).count();
        let queued = self.queue.contains(&key);
        let limit = self.entries.iter().find(|e| e.task.key() == key).and_then(|e| self.project(&e.task.project)).map_or(tasks::DEFAULT_MAX_BUILDING, |p| p.max_building);
        let Some(e) = self.entries.iter_mut().find(|e| e.task.key() == key) else { return (ops, true, run) };
        let (fg, weak, error) = (rgb(look.fg), rgb(look.weak), rgb(look.error));
        header(ui, look, &format!("Tarea {}", e.task.name), &mut close);
        ui.label(RichText::new(format!("{} · {} desde {}", e.task.project, e.task.branch(), e.task.base)).color(weak));
        ui.label(RichText::new(e.task.worktree().to_string_lossy()).monospace().color(weak));
        ui.add_space(S2);
        let busy = e.job.as_ref().is_some_and(Job::running);
        let checking = queued || e.job.as_ref().is_some_and(|j| j.kind == JobKind::Check && j.running());
        ui.horizontal_wrapped(|ui| {
            let mut b = |label: &str, enabled: bool, op: TaskOp| {
                if button(ui, look, label, enabled).clicked() {
                    ops.push(op);
                }
            };
            b("Ir al chat", true, TaskOp::Chat);
            b("Ver diff", e.diff.is_none(), TaskOp::Diff);
            if checking {
                b("Detener", true, TaskOp::Stop);
            } else {
                b("Comprobar", !busy, TaskOp::Check);
            }
            // Sin «…»: la letra de «Píxel» no lo tiene. Abren su confirmación.
            b("Fusionar", !busy, TaskOp::Merge);
            b("Archivar", !busy, TaskOp::Archive);
        });
        if let Some(n) = &e.notice {
            ui.label(RichText::new(n).color(error));
        }
        if e.diff.is_some() {
            ui.label(RichText::new(caption(look, "Preparando el diff…")).color(weak));
        }
        if queued {
            let what = if running_checks == 1 { "comprobación" } else { "comprobaciones" };
            ui.label(RichText::new(format!("En cola: hay {running_checks} {what} en marcha y caben {limit} a la vez.")).color(rgb(chrome.wait)));
        }
        ui.add_space(S1);
        if let Some(c) = e.confirm.as_mut() {
            confirm_ui(ui, look, &e.task, c, &mut run);
        } else if let Some(job) = &e.job {
            ui.separator();
            job_ui(ui, look, chrome, job, &e.task.worktree());
            if job.running() {
                ui.label(RichText::new(caption(look, "Esc corta la orden en marcha")).color(weak));
            }
        } else if e.task.merged {
            ui.label(RichText::new(format!("Fusionada en {}.", e.task.base)).color(fg));
        }
        (ops, close, run)
    }

    /// Formulario «Nueva tarea». Devuelve si se pulsó «Crear», si se cierra y si se pide el chat aunque falló
    /// `preparar`.
    fn form_ui(&mut self, ui: &mut egui::Ui, look: &Look, chrome: &crate::skins::Chrome, accounts: &[(u32, String)]) -> (bool, bool, bool) {
        let (mut create, mut close, mut chat_anyway) = (false, false, false);
        let Tasks { form, entries, loaded, .. } = self;
        let Some(f) = form.as_mut() else { return (false, true, false) };
        let (fg, weak, error) = (rgb(look.fg), rgb(look.weak), rgb(look.error));
        header(ui, look, "Nueva tarea", &mut close);
        ui.add_space(S1);
        // Creando: solo la salida de `git worktree add` y de `preparar`.
        if let Some(e) = f.creating.as_deref().and_then(|k| entries.iter().find(|e| e.task.key() == k))
            && let Some(job) = &e.job
        {
            ui.label(RichText::new(format!("Creando {} en {}", e.task.branch(), e.task.worktree().display())).color(fg));
            ui.add_space(S1);
            job_ui(ui, look, chrome, job, Path::new(""));
            if job.running() {
                ui.label(RichText::new(caption(look, "Esc corta la orden en marcha")).color(weak));
            } else if job.done == Some(false) {
                ui.label(RichText::new("`preparar` falló: el worktree ya existe y la tarea sale en la barra.").color(error));
                ui.horizontal(|ui| {
                    chat_anyway = button(ui, look, "Abrir el chat igualmente", true).clicked();
                    close |= button(ui, look, "Cerrar", true).clicked();
                });
            }
            return (false, close, chat_anyway);
        }
        if let Some(job) = &f.failed {
            ui.label(RichText::new("No se pudo crear el worktree:").color(error));
            job_ui(ui, look, chrome, job, Path::new(""));
            ui.add_space(S1);
        }
        let projects: Vec<&Project> = loaded.iter().flatten().map(|(p, _)| p).collect();
        egui::Grid::new("tarea-campos").num_columns(2).spacing(egui::vec2(S2, S1)).show(ui, |ui| {
            let label = |ui: &mut egui::Ui, t: &str| ui.label(RichText::new(caption(look, t)).color(weak));
            label(ui, "Proyecto");
            egui::ComboBox::from_id_salt("tarea-proyecto").selected_text(f.project.as_str()).show_ui(ui, |ui| {
                for p in &projects {
                    ui.selectable_value(&mut f.project, p.stem.clone(), &p.stem);
                }
            });
            ui.end_row();
            label(ui, "Nombre corto");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut f.name).hint_text("arreglar-login").desired_width(NAME_W));
                ui.label(RichText::new(format!("rama {}{}", tasks::BRANCH_PREFIX, f.name.trim())).color(weak));
            });
            ui.end_row();
            label(ui, "Encargo");
            ui.add(egui::TextEdit::multiline(&mut f.prompt).hint_text("Lo que tiene que hacer Claude").desired_rows(PROMPT_ROWS).desired_width(f32::INFINITY));
            ui.end_row();
            label(ui, "Cuenta");
            let current = f.account.and_then(|n| accounts.iter().find(|(a, _)| *a == n)).map_or("la global".to_string(), |(n, name)| format!("{n} · {name}"));
            egui::ComboBox::from_id_salt("tarea-cuenta").selected_text(current).show_ui(ui, |ui| {
                ui.selectable_value(&mut f.account, None, "la global");
                for (n, name) in accounts {
                    ui.selectable_value(&mut f.account, Some(*n), format!("{n} · {name}"));
                }
            });
            ui.end_row();
            label(ui, "Modelo");
            egui::ComboBox::from_id_salt("tarea-modelo").selected_text(f.model.as_str()).show_ui(ui, |ui| {
                for m in crate::chat_view::MODELS {
                    ui.selectable_value(&mut f.model, m.to_string(), *m);
                }
            });
            ui.end_row();
        });
        for (file, e) in loaded.iter().filter_map(|r| r.as_ref().err()) {
            ui.label(RichText::new(format!("{file}: {e}")).color(error));
        }
        let project = projects.iter().find(|p| p.stem == f.project);
        let name = f.name.trim();
        let problem = match project {
            None if projects.is_empty() => {
                ui.label(RichText::new(format!("No hay proyectos de tareas. Crea {}/<nombre>.toml, por ejemplo:", tasks::dir().display())).color(fg));
                ui.label(RichText::new(EXAMPLE).monospace().color(weak));
                Some(String::new())
            }
            None => Some("Elige un proyecto.".into()),
            Some(p) => match tasks::valid_name(name) {
                Err(e) => Some(e),
                Ok(()) if entries.iter().any(|e| e.task.key() == format!("{}/{name}", p.stem)) => Some(format!("Ya hay una tarea «{name}» en este proyecto.")),
                Ok(()) => None,
            },
        };
        if let Some(p) = project {
            ui.add_space(S1);
            ui.label(RichText::new(caption(look, "Al crear se ejecuta:")).color(weak));
            let preview = Task { project: p.stem.clone(), group: String::new(), name: name.to_string(), repo: p.repo.clone(), base: p.base.clone(), session: None, account: None, created: 0, merged: false };
            for s in tasks::create_steps(p, &preview) {
                ui.label(RichText::new(step_line(&s, Path::new(""))).monospace().color(fg));
            }
            ui.label(RichText::new(format!("Después se abre un chat en {} con el encargo como primer mensaje.", preview.worktree().display())).color(weak));
        }
        if let Some(p) = problem.as_ref().filter(|p| !p.is_empty() && !name.is_empty()) {
            ui.label(RichText::new(p).color(error));
        }
        if let Some(e) = &f.error {
            ui.label(RichText::new(e).color(error));
        }
        ui.add_space(S2);
        ui.horizontal(|ui| {
            create = button(ui, look, "Crear", problem.is_none()).clicked();
            close |= button(ui, look, "Cancelar", true).clicked();
        });
        (create, close, false)
    }
}

/// Título a la izquierda y «Cerrar» a la derecha.
fn header(ui: &mut egui::Ui, look: &Look, title: &str, close: &mut bool) {
    ui.horizontal(|ui| {
        let color = if look.skin == Skin::Retro { look.accent } else { look.fg };
        title_ui(ui, look, title, rgb(color));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            *close |= button(ui, look, "Cerrar", true).clicked();
        });
    });
}

/// La confirmación de «Fusionar» o «Archivar»: lo que dijo git, «borrar igualmente» y las órdenes exactas.
fn confirm_ui(ui: &mut egui::Ui, look: &Look, task: &Task, c: &mut Confirm, run: &mut Option<bool>) {
    let (fg, weak, error) = (rgb(look.fg), rgb(look.weak), rgb(look.error));
    ui.separator();
    let title = if c.kind == JobKind::Merge { format!("Fusionar en {}", task.base) } else { "Archivar la tarea".to_string() };
    title_ui(ui, look, &title, rgb(look.accent));
    ui.add_space(S1);
    match &c.got {
        None => {
            ui.label(RichText::new(caption(look, "Mirando el estado de git…")).color(weak));
        }
        Some(Err(e)) => {
            ui.label(RichText::new(e).color(error));
        }
        Some(Ok((problems, _))) => {
            for p in problems {
                ui.label(RichText::new(p).color(error));
            }
            if c.kind == JobKind::Merge && !problems.is_empty() {
                ui.label(RichText::new("No se fusiona: arregla lo de arriba y vuelve a probar.").color(weak));
            }
            if c.kind == JobKind::Archive && !problems.is_empty() {
                ui.checkbox(&mut c.force, RichText::new("Borrar igualmente: se pierde lo de arriba").color(fg));
            }
            if c.kind == JobKind::Archive && task.session.is_some() {
                ui.label(RichText::new("Cierra antes el chat de la tarea: su carpeta se borra.").color(weak));
            }
        }
    }
    if c.got.as_ref().is_some_and(Result::is_ok) {
        ui.add_space(S1);
        ui.label(RichText::new(caption(look, "Se ejecuta:")).color(weak));
        for s in planned(task, c) {
            ui.label(RichText::new(step_line(&s, &task.worktree())).monospace().color(fg));
        }
    }
    ui.add_space(S2);
    ui.horizontal(|ui| {
        if button(ui, look, "Ejecutar", allowed(c)).clicked() {
            *run = Some(true);
        }
        if button(ui, look, "Cancelar", true).clicked() {
            *run = Some(false);
        }
    });
}

/// Se puede ejecutar la confirmación: git respondió y no hay problemas o, al archivar, se marcó «borrar igualmente».
fn allowed(c: &Confirm) -> bool {
    match &c.got {
        Some(Ok((problems, _))) => problems.is_empty() || (c.kind == JobKind::Archive && c.force),
        _ => false,
    }
}

/// Las órdenes que ejecuta la confirmación: las mismas que enseña.
fn planned(task: &Task, c: &Confirm) -> Vec<Step> {
    let exists = matches!(&c.got, Some(Ok((_, true))));
    let problems = matches!(&c.got, Some(Ok((p, _))) if !p.is_empty());
    match c.kind {
        JobKind::Merge => tasks::merge_steps(task),
        _ => tasks::archive_steps(task, c.force && problems, exists),
    }
}

/// Una orden como se enseña: las de git llevan su carpeta en `-C`; las demás, «(en <carpeta>)» delante, salvo si
/// es `here` (la tarjeta ya enseña el worktree).
fn step_line(s: &Step, here: &Path) -> String {
    let line = tasks::shell_line(&s.argv);
    if s.argv.first().is_some_and(|a| a == "git") || s.dir == here { line } else { format!("(en {}) {line}", s.dir.display()) }
}

/// Las órdenes de un trabajo con su marca y su salida, la de la última abajo.
/// `here`: la carpeta que ya enseña la ventana (`step_line`).
fn job_ui(ui: &mut egui::Ui, look: &Look, chrome: &crate::skins::Chrome, job: &Job, here: &Path) {
    let (fg, weak, error) = (rgb(look.fg), rgb(look.weak), rgb(look.error));
    let scroll = egui::ScrollArea::vertical().id_salt("tarea-salida").max_height(OUTPUT_H).stick_to_bottom(true).auto_shrink([false, true]);
    scroll.show(ui, |ui| {
        for (i, s) in job.steps.iter().enumerate() {
            let line = step_line(s, here);
            match job.runs.get(i) {
                None => {
                    ui.label(RichText::new(format!("{PENDING} {line}")).monospace().color(weak));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(format!("{} {line}", tool_mark(Mark::Err))).monospace().color(error));
                    ui.label(RichText::new(e).color(error));
                }
                Some(Ok(run)) => {
                    let st = run.state.lock().unwrap_or_else(|e| e.into_inner());
                    let (mark, color, code) = match st.code {
                        None => (Mark::Pending, weak, String::new()),
                        Some(0) => (Mark::Ok, rgb(chrome.run), String::new()),
                        Some(c) => (Mark::Err, error, format!(" (código {c})")),
                    };
                    ui.label(RichText::new(format!("{} {line}{code}", tool_mark(mark))).monospace().color(color));
                    for (text, color) in [(&st.out, fg), (&st.err, weak)] {
                        if !text.trim().is_empty() {
                            ui.label(RichText::new(text.trim_end()).monospace().color(color));
                        }
                    }
                }
            }
        }
    });
}

/// La tarjeta con la skin, como «Estadísticas de uso»: la del chat en «Retro» y «Píxel»; un marco fino y recto en
/// las demás.
fn skinned(ui: &mut egui::Ui, theme: &Theme, pal: &Palette, look: &Look, chrome: &crate::skins::Chrome, body: impl FnOnce(&mut egui::Ui)) {
    match look.skin {
        Skin::Retro => crate::chat_view::card(ui, (theme, pal, look), rgb(look.accent), body),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::chat_view::card(ui, (theme, pal, look), crate::conversation_view::pix::USER_BORDER, body),
        Skin::Clasico | Skin::Terminal => {
            let border = if look.skin == Skin::Clasico { rgb(crate::skins::blue(theme)) } else { pal.border };
            egui::Frame::NONE.fill(rgb(look.bg)).stroke(Stroke::new(LINE, border)).inner_margin(egui::Margin::same(S3 as i8)).show(ui, |ui| {
                style(ui, look, chrome);
                body(ui)
            });
        }
    }
}

/// Texto, color y etiqueta de «Retro» del estado de una tarea en la barra lateral.
fn phase(e: &Entry, queued: bool) -> (String, Tone, &'static str) {
    if queued {
        return ("en cola para comprobar".into(), Tone::Wait, "[...]");
    }
    if let Some(j) = &e.job {
        let (step, n) = (j.runs.len(), j.steps.len());
        // La orden que falló, sin el `nice` de `check_steps`: programa y primer argumento.
        let failed = || {
            let argv = j.steps.get(step.saturating_sub(1)).map(|s| s.argv.as_slice()).unwrap_or_default();
            let argv = if argv.first().is_some_and(|a| a == "nice") { &argv[1..] } else { argv };
            argv.iter().take(2).cloned().collect::<Vec<_>>().join(" ")
        };
        let shown = match (j.kind, j.done) {
            (JobKind::Create, None) if step <= 1 => Some(("creando el worktree…".to_string(), Tone::Agent, "[NEW]")),
            (JobKind::Create, None) => Some(("preparando…".into(), Tone::Agent, "[NEW]")),
            (JobKind::Check, None) => Some((format!("comprobando {step}/{n}"), Tone::Agent, "[CHK]")),
            (JobKind::Merge, None) => Some(("fusionando…".into(), Tone::Agent, "[FUS]")),
            (JobKind::Archive, None) => Some(("archivando…".into(), Tone::Agent, "[ARC]")),
            (JobKind::Create, Some(false)) => Some(("preparar falló".into(), Tone::Wait, "[ERR]")),
            (JobKind::Check, Some(true)) => Some(("comprobada".into(), Tone::Agent, "[ OK]")),
            (JobKind::Check, Some(false)) => Some((format!("falló: {}", failed()), Tone::Wait, "[ERR]")),
            (JobKind::Merge, Some(false)) => Some(("no se pudo fusionar".into(), Tone::Wait, "[ERR]")),
            (JobKind::Archive, Some(false)) => Some(("no se pudo archivar".into(), Tone::Wait, "[ERR]")),
            _ => None,
        };
        if let Some(s) = shown {
            return s;
        }
    }
    if e.task.merged { (format!("fusionada en {}", e.task.base), Tone::Weak, "[FUS]") } else { (format!("desde {}", e.task.base), Tone::Weak, "[TAR]") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn task(name: &str) -> Task {
        Task {
            project: "p".into(),
            group: "g".into(),
            name: name.into(),
            repo: "/tmp".into(),
            base: "main".into(),
            session: None,
            account: None,
            created: 0,
            merged: false,
        }
    }

    fn step(cmd: &str) -> Step {
        Step { argv: vec!["sh".into(), "-c".into(), cmd.into()], dir: "/tmp".into() }
    }

    fn noop() -> Wake {
        Arc::new(|| {})
    }

    fn finish(job: &mut Job) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while job.running() && Instant::now() < deadline {
            job.advance(&noop());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn un_trabajo_encadena_pasos_y_para_en_el_que_falla() {
        let mut ok = Job::new(JobKind::Check, vec![step("echo uno"), step("echo dos")], vec![], &noop());
        finish(&mut ok);
        assert_eq!((ok.done, ok.runs.len()), (Some(true), 2));
        let mut bad = Job::new(JobKind::Check, vec![step("exit 3"), step("echo nunca")], vec![], &noop());
        finish(&mut bad);
        assert_eq!((bad.done, bad.runs.len()), (Some(false), 1), "el segundo no se lanza");
        let e = Entry { job: Some(bad), ..Entry::new(task("t"), true) };
        assert_eq!(phase(&e, false), ("falló: sh -c".into(), Tone::Wait, "[ERR]"));
        let mut gone = Job::new(JobKind::Create, vec![Step { argv: vec!["no-existe-arusty".into()], dir: "/tmp".into() }], vec![], &noop());
        finish(&mut gone);
        assert_eq!(gone.done, Some(false), "un programa que no existe falla sin colgar");
        let vars = vec![("ARUSTY_ENTORNO".to_string(), "PROD".to_string())];
        let mut env = Job::new(JobKind::Check, vec![step("test \"$ARUSTY_ENTORNO\" = PROD")], vars, &noop());
        finish(&mut env);
        assert_eq!(env.done, Some(true), "las órdenes llevan el entorno de la pestaña");
        let mut none = Job::new(JobKind::Check, vec![], vec![], &noop());
        finish(&mut none);
        assert_eq!(none.done, Some(true));
    }

    #[test]
    fn esc_corta_la_orden_en_marcha() {
        let mut job = Job::new(JobKind::Check, vec![step("sleep 30"), step("echo nunca")], vec![], &noop());
        job.kill();
        finish(&mut job);
        assert_eq!((job.done, job.runs.len()), (Some(false), 1));
    }

    #[test]
    fn estados_de_la_fila() {
        let mut e = Entry::new(task("t"), true);
        assert_eq!(phase(&e, false), ("desde main".into(), Tone::Weak, "[TAR]"));
        assert_eq!(phase(&e, true).0, "en cola para comprobar");
        e.task.merged = true;
        assert_eq!(phase(&e, false).0, "fusionada en main");
        for (_, _, tag) in [phase(&e, false), phase(&e, true)] {
            assert_eq!(tag.chars().count(), 5, "como las etiquetas de sesión de «Retro»");
        }
    }

    #[cfg(unix)]
    fn sh(dir: &Path, cmd: &str) {
        let ok = std::process::Command::new("sh").args(["-c", cmd]).current_dir(dir).status().unwrap().success();
        assert!(ok, "{cmd}");
    }

    /// Llama a `poll` hasta que `done` se cumple (o pasan 20 s) y devuelve los eventos.
    #[cfg(unix)]
    fn pump(t: &mut Tasks, done: impl Fn(&Tasks) -> bool) -> Vec<TaskEvent> {
        let (mut events, deadline) = (vec![], Instant::now() + Duration::from_secs(20));
        while !done(t) && Instant::now() < deadline {
            events.extend(t.poll());
            std::thread::sleep(Duration::from_millis(10));
        }
        events.extend(t.poll());
        events
    }

    /// Lo que hace la interfaz, sin ella: crear con el formulario, comprobar, ver el diff, fusionar y archivar sobre un
    /// repo de prueba en `/tmp/claude-1000/tareas-prueba`, con la base de datos de verdad.
    #[cfg(unix)]
    #[test]
    fn crear_comprobar_diff_fusionar_y_archivar_con_tasks() {
        const COMMIT: &str = "git -c user.name=p -c user.email=p@p -c core.hooksPath=/dev/null commit -qam";
        let repo = PathBuf::from(format!("/tmp/claude-1000/tareas-prueba/tasks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &format!("git init -q -b main && echo uno > a.txt && git add a.txt && {COMMIT} inicio && echo '.claude/' > .git/info/exclude"));
        let db = repo.with_extension("db");
        let _ = std::fs::remove_file(&db);
        // El `.toml` del proyecto, leído como en Arusty (`load_projects`).
        let dir = repo.with_extension("proyectos");
        std::fs::create_dir_all(&dir).unwrap();
        let toml = format!("repo = \"{}\"\nbase = \"main\"\npreparar = [\"sh\", \"-c\", \"echo preparado\"]\ncomprobar = [[\"sh\", \"-c\", \"grep -q dos a.txt\"]]\n", repo.display());
        std::fs::write(dir.join("prueba.toml"), toml).unwrap();
        let mut t = Tasks::build(&db, dir.clone(), || {});
        t.load_projects();
        // Crear: el encargo sale como primer mensaje del chat, en el worktree.
        t.debug(Debug::Create("login".into(), "Arregla el login".into()));
        let events = pump(&mut t, |t| t.entries.first().is_some_and(|e| e.job.as_ref().is_some_and(|j| !j.running())));
        let key = "prueba/login";
        match events.as_slice() {
            [TaskEvent::Chat { key: k, cwd, prompt, session: None, .. }] => {
                assert_eq!((k.as_str(), cwd, prompt.as_deref()), (key, &repo.join(".claude/worktrees/login"), Some("Arregla el login")));
            }
            _ => panic!("se esperaba el chat de la tarea"),
        }
        assert!(t.form.is_none(), "el formulario se cierra al crear");
        t.set_session(key, "s1");
        assert_eq!(Store::open(&db).unwrap().tasks()[0].session.as_deref(), Some("s1"), "se recuerda entre arranques");
        // Comprobar falla (aún no hay «dos») y, tras un commit del agente, pasa.
        t.act(key, TaskOp::Check);
        pump(&mut t, |t| t.rows()[0].text != "comprobando 1/1");
        assert_eq!(t.rows()[0].text, "falló: sh -c");
        sh(&repo.join(".claude/worktrees/login"), &format!("echo dos >> a.txt && {COMMIT} dos"));
        t.act(key, TaskOp::Check);
        pump(&mut t, |t| t.rows()[0].text == "comprobada");
        assert_eq!(t.rows()[0].text, "comprobada");
        // Ver diff: un fichero con el cambio, para el visor.
        t.act(key, TaskOp::Diff);
        let events = pump(&mut t, |t| t.entries[0].diff.is_none());
        let [TaskEvent::Diff(path)] = events.as_slice() else { panic!("se esperaba el diff") };
        assert!(std::fs::read_to_string(path).unwrap().contains("+dos"));
        // Fusionar: confirma con las órdenes exactas y hace `merge --ff-only`.
        t.act(key, TaskOp::Merge);
        pump(&mut t, |t| t.entries[0].confirm.as_ref().is_some_and(|c| c.got.is_some()));
        let c = t.entries[0].confirm.as_ref().unwrap();
        assert!(allowed(c), "{:?}", c.got);
        assert_eq!(planned(&t.entries[0].task, c).iter().map(|s| step_line(s, Path::new(""))).collect::<Vec<_>>(), [format!("git -C {} merge --ff-only tarea/login", repo.display())]);
        t.run_confirmed(key, true);
        pump(&mut t, |t| t.entries[0].job.as_ref().is_some_and(|j| !j.running()));
        assert!(t.entries[0].task.merged && std::fs::read_to_string(repo.join("a.txt")).unwrap().contains("dos"));
        // Archivar: sin nada que perder, sin forzar; borra worktree, rama y la fila guardada.
        t.act(key, TaskOp::Archive);
        pump(&mut t, |t| t.entries[0].confirm.as_ref().is_some_and(|c| c.got.is_some()));
        assert!(allowed(t.entries[0].confirm.as_ref().unwrap()));
        t.run_confirmed(key, true);
        pump(&mut t, |t| t.entries.is_empty());
        assert!(t.entries.is_empty() && Store::open(&db).unwrap().tasks().is_empty());
        assert!(!repo.join(".claude/worktrees/login").exists());
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// Un nombre de rama que ya existe: `git worktree add` falla, la tarea no se guarda y el formulario enseña la salida.
    #[cfg(unix)]
    #[test]
    fn crear_con_una_rama_que_ya_existe_no_deja_tarea() {
        const COMMIT: &str = "git -c user.name=p -c user.email=p@p -c core.hooksPath=/dev/null commit -qm";
        let repo = PathBuf::from(format!("/tmp/claude-1000/tareas-prueba/repetida-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &format!("git init -q -b main && {COMMIT} inicio --allow-empty && git branch tarea/x"));
        let db = repo.with_extension("db");
        let _ = std::fs::remove_file(&db);
        let mut t = Tasks::build(&db, repo.join("sin-proyectos"), || {});
        let project = Project { stem: "p".into(), repo: repo.clone(), base: "main".into(), prepare: None, check: vec![], max_building: 1 };
        (t.loaded, t.ready) = (vec![Ok((project, "repo".into()))], true);
        t.debug(Debug::Create("x".into(), String::new()));
        let events = pump(&mut t, |t| t.entries.is_empty() && t.form.as_ref().is_some_and(|f| f.failed.is_some()));
        assert!(events.is_empty() && t.entries.is_empty() && Store::open(&db).unwrap().tasks().is_empty());
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_file(&db);
    }

    /// La tarjeta (con una confirmación de «Archivar» con problemas y con la salida de una orden) y el formulario se
    /// pintan en todas las skins y enseñan las órdenes exactas.
    #[cfg(unix)]
    #[test]
    fn tarjeta_y_formulario_en_todas_las_skins() {
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let dir = PathBuf::from(format!("/tmp/claude-1000/tareas-prueba/skins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut t = Tasks::build(&dir.join("arusty.db"), dir.join("sin-proyectos"), || {});
        let project = Project { stem: "p".into(), repo: "/r".into(), base: "main".into(), prepare: None, check: vec![], max_building: 2 };
        (t.loaded, t.ready) = (vec![Ok((project, "g".into()))], true);
        let mut e = Entry::new(Task { repo: "/r".into(), ..task("login") }, true);
        e.confirm = Some(Confirm { kind: JobKind::Archive, check: Arc::default(), got: Some(Ok((vec!["La rama tiene 1 commit sin fusionar en la base.".into()], true))), force: true });
        t.entries.push(e);
        let mut done = Entry::new(task("hecha"), true);
        let mut job = Job::new(JobKind::Check, vec![step("echo salida-de-prueba")], vec![], &noop());
        finish(&mut job);
        done.job = Some(job);
        t.entries.push(done);
        let shapes = |t: &mut Tasks, skin| {
            // Una ventana nueva de egui no pinta en su primer frame (lo usa para medirse): se pintan dos.
            let ctx = egui::Context::default();
            let mut text = String::new();
            for _ in 0..2 {
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    t.ui(ui.ctx(), &theme, &pal, skin, &[(1, "cuenta".into())]);
                });
                out.textures_delta.clear();
                text = format!("{:?}", out.shapes);
            }
            text
        };
        for skin in crate::skins::ALL {
            t.card = Some("p/login".into());
            let s = shapes(&mut t, skin);
            assert!(s.contains("git -C /r worktree remove --force /r/.claude/worktrees/login"), "{skin:?}: las órdenes exactas");
            t.card = Some("p/hecha".into());
            assert!(shapes(&mut t, skin).contains("salida-de-prueba"), "{skin:?}: la salida de la orden");
            t.card = None;
            t.open_form(None);
            t.form.as_mut().unwrap().name = "nueva".into();
            assert!(shapes(&mut t, skin).contains("worktree add -b tarea/nueva"), "{skin:?}: la orden de crear");
            t.form = None;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tres tareas de un proyecto con `max_compilando = 2`: dos comprueban y la tercera espera en la cola; al acabar
    /// una, arranca la tercera.
    #[cfg(unix)]
    #[test]
    fn como_mucho_max_compilando_a_la_vez() {
        let dir = PathBuf::from(format!("/tmp/claude-1000/tareas-prueba/cola-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut t = Tasks::build(&dir.join("arusty.db"), dir.join("sin-proyectos"), || {});
        let check = vec![vec!["sh".into(), "-c".into(), "while [ ! -f fin ]; do sleep 0.02; done".into()]];
        let project = Project { stem: "p".into(), repo: dir.clone(), base: "main".into(), prepare: None, check, max_building: 2 };
        t.loaded = vec![Ok((project, "g".into()))];
        for n in ["a", "b", "c"] {
            let mut x = task(n);
            x.repo = dir.clone();
            std::fs::create_dir_all(x.worktree()).unwrap();
            t.entries.push(Entry::new(x, false));
        }
        for k in ["p/a", "p/b", "p/c"] {
            t.act(k, TaskOp::Check);
        }
        let running = |t: &Tasks| t.entries.iter().filter(|e| e.job.as_ref().is_some_and(Job::running)).count();
        assert_eq!((running(&t), t.queue.clone()), (2, vec!["p/c".to_string()]));
        assert_eq!(t.rows()[2].text, "en cola para comprobar");
        // `a` acaba al aparecer `fin` en su worktree.
        std::fs::write(dir.join(".claude/worktrees/a/fin"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while t.entries[0].job.as_ref().is_some_and(Job::running) && Instant::now() < deadline {
            t.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(t.rows()[0].text, "comprobada");
        assert!(t.queue.is_empty() && t.entries[2].job.as_ref().is_some_and(Job::running), "arranca la tercera");
        t.act("p/b", TaskOp::Stop);
        t.act("p/c", TaskOp::Stop);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
