//! El trabajo de una misión que toca el disco, en un solo hilo y en orden (`Worker`): guardar cómo están los ficheros, preparar
//! el aislamiento, comprobar que la guardia contesta, medir si un intento cambió algo, preparar el parte y deshacer.

use crate::isolate;
use crate::missions::{Changed, Checked, Event, Mission, Order, Report};
use crate::snapshot::{self, Manifest, Step};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// Carpeta privada de la misión `id`: el punto de vuelta, las reglas de la guardia y lo que quite «Deshacer».
pub fn store_dir(id: &str) -> PathBuf {
    // Los tests no escriben en los datos del usuario.
    let base = if cfg!(test) { std::env::temp_dir().join(format!("arusty-misiones-{}", std::process::id())) } else { crate::data_dir().join("misiones") };
    base.join(safe(id))
}

/// El id sale de `arusty.db`: solo letras, números y guiones llegan a una ruta.
fn safe(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect()
}

/// Carpeta temporal de las órdenes de Claude. Corta y fuera de `/tmp`: con una ruta larga, Claude Code vuelve a la de todas
/// sus sesiones (visto en la 2.1.354).
pub fn temp_dir(id: &str) -> PathBuf {
    let base = if cfg!(test) { std::env::temp_dir() } else { "/var/tmp".into() };
    base.join(format!("am-{}", safe(id).chars().take(8).collect::<String>()))
}

/// Con qué se lanza el `claude` de la misión.
#[derive(Clone, Debug, Default)]
pub struct Kit {
    pub settings: String,
    /// Variables que se le quitan y que se le ponen.
    pub unset: Vec<String>,
    pub set: Vec<(String, String)>,
    /// Fichero que escribe la guardia al arrancar `claude`, y lo que puede decir: las configuraciones que se han mirado.
    pub greeting: PathBuf,
    pub names: Vec<String>,
}

impl Kit {
    /// La guardia ha saludado y este `claude` usa una configuración de las que se prepararon.
    pub fn greeted(&self) -> bool {
        std::fs::read_to_string(&self.greeting).is_ok_and(|t| self.names.contains(&t))
    }
}

pub enum Job {
    /// Antes de empezar o de reanudar tras cerrar Arusty: el aislamiento está listo y la guardia contesta. Con `first`, queda
    /// guardado además cómo están los ficheros. `names`: variables del entorno del panel.
    Prepare { order: Order, boxed: bool, first: bool, names: Vec<String> },
    /// Se puede comprobar, y con qué orden: no ha cambiado nada de lo que decide la comprobación.
    Gate(Order),
    /// Tras una comprobación: la huella de los ficheros.
    Tree(Checked),
    /// La misión se pone en pausa; al reanudar, lo que haya cambiado es del usuario.
    Pause,
    Resume,
    /// El usuario da por buenos los ficheros que deciden la comprobación.
    Approve,
    Report(Box<Mission>),
    /// La lista de «Deshacer».
    Plan(Box<Mission>),
    Undo(Vec<String>),
    /// El usuario ha contestado el parte: el punto de vuelta sobra.
    Forget,
}

pub enum Reply {
    Event(Event),
    Ready(Kit, Option<Event>),
    /// La misión no puede empezar.
    Broken(String),
    /// Lanzar la comprobación con este argv.
    Run(Vec<String>),
    Yours(Vec<String>),
    Report(Report),
    Plan(Result<Vec<Step>, String>),
    Undone(Result<usize, String>),
    Done,
}

/// El hilo de una misión. Al soltarlo acaba lo que tenga pendiente y sale.
pub struct Worker {
    tx: mpsc::Sender<Job>,
    rx: mpsc::Receiver<Reply>,
    /// Trabajos sin contestar.
    pub pending: usize,
}

impl Worker {
    /// `root`: raíz del repo. `cwd`: carpeta de la sesión. `account`: su cuenta de `cswap`.
    pub fn new(id: &str, root: PathBuf, cwd: PathBuf, account: Option<u32>, wake: impl Fn() + Send + 'static) -> Worker {
        let (tx, jobs) = mpsc::channel::<Job>();
        let (out, rx) = mpsc::channel();
        let (id, store) = (id.to_string(), store_dir(id));
        std::thread::spawn(move || {
            let mut w = Work { tmp: temp_dir(&id), root, cwd, account, store, boxed: false, secrets: vec![], unset: vec![], last: None };
            while let Ok(job) = jobs.recv() {
                if out.send(w.run(job)).is_err() {
                    return;
                }
                wake();
            }
        });
        Worker { tx, rx, pending: 0 }
    }

    pub fn send(&mut self, job: Job) {
        self.pending += 1;
        let _ = self.tx.send(job);
    }

    pub fn poll(&mut self) -> Option<Reply> {
        let r = self.rx.try_recv().ok()?;
        self.pending = self.pending.saturating_sub(1);
        Some(r)
    }
}

struct Work {
    /// `temp_dir`: solo existe con sandbox.
    tmp: PathBuf,
    root: PathBuf,
    cwd: PathBuf,
    account: Option<u32>,
    store: PathBuf,
    boxed: bool,
    secrets: Vec<PathBuf>,
    unset: Vec<String>,
    /// El último estado leído: lo que no cambia no se vuelve a leer.
    last: Option<Manifest>,
}

impl Work {
    fn take(&mut self) -> Result<Manifest, String> {
        let m = snapshot::take(&self.root, &self.store, self.last.as_ref())?;
        self.last = Some(m.clone());
        Ok(m)
    }

    fn save(&self, name: &str, m: &Manifest) -> Result<(), String> {
        m.save(&self.store.join(name)).map_err(|e| format!("no se pudo guardar el punto de vuelta: {e}"))
    }

    fn load(&self, name: &str) -> Option<Manifest> {
        Manifest::load(&self.store.join(name))
    }

    fn run(&mut self, job: Job) -> Reply {
        match job {
            Job::Prepare { order, boxed, first, names } => match self.prepare(&order, boxed, first, names) {
                Ok((kit, e)) => Reply::Ready(kit, e),
                Err(e) => Reply::Broken(e),
            },
            Job::Gate(order) => self.gate(&order),
            Job::Tree(result) => {
                let _ = isolate::reset_layer(&self.store.join("capa"), false);
                let tree = self.take().ok().map(|m| snapshot::fingerprint(&m));
                Reply::Event(Event::Checked { result, tree })
            }
            Job::Pause => {
                if let Ok(m) = self.take() {
                    let _ = self.save("pausa", &m);
                }
                Reply::Done
            }
            Job::Resume => {
                let before = self.load("pausa");
                let _ = std::fs::remove_file(self.store.join("pausa"));
                let now = self.take().ok();
                Reply::Yours(before.zip(now).map(|(b, n)| b.changed(&n)).unwrap_or_default())
            }
            // Lo que se enseñó, no lo que haya ahora: si ha vuelto a cambiar, `gate` vuelve a parar.
            Job::Approve => {
                let _ = std::fs::rename(self.store.join("pendiente"), self.store.join("visto"));
                Reply::Done
            }
            Job::Report(m) => Reply::Report(self.report(&m)),
            Job::Plan(m) => Reply::Plan(self.plan(&m)),
            Job::Undo(paths) => Reply::Undone(self.undo(&paths)),
            Job::Forget => {
                // Lo que quitó «Deshacer» se queda en `deshecho`.
                for f in ["antes", "despues", "pausa", "visto", "pendiente", "guardia.json", crate::mission_guard::GREETING] {
                    let _ = std::fs::remove_file(self.store.join(f));
                }
                let _ = std::fs::remove_dir_all(self.store.join("objects"));
                let _ = isolate::reset_layer(&self.store.join("capa"), false);
                let _ = std::fs::remove_dir(&self.store);
                let _ = std::fs::remove_dir_all(&self.tmp);
                Reply::Done
            }
        }
    }

    fn prepare(&mut self, order: &Order, boxed: bool, first: bool, names: Vec<String>) -> Result<(Kit, Option<Event>), String> {
        let private = |d: &Path| crate::plataforma::private_dir(std::fs::DirBuilder::new().recursive(true)).create(d).map_err(|e| format!("No se pudo crear {}: {e}", d.display()));
        private(&self.store)?;
        let now = self.take()?;
        let (names, mut set) = (names.into_iter().chain(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok())), vec![]);
        self.unset = isolate::secret_vars(names);
        let profiles = profiles(self.account);
        self.secrets = isolate::secrets(&profiles.dirs);
        self.boxed = boxed;
        let watched = crate::checks::watched(&self.root, &order.dir, &order.argv)?;
        let mut closed = vec![];
        if boxed {
            isolate::available().map_err(|e| format!("Aquí no se puede aislar a Claude: {e}"))?;
            closed = isolate::openings(&self.root, &self.cwd, &profiles.dirs)?;
            // También las que aún no existen: Claude Code las cargaría al volver a arrancar.
            for d in [&self.root, &self.cwd, &order.dir] {
                closed.extend(crate::checks::PROTECTED.iter().chain(&[".git"]).map(|p| d.join(p)));
            }
            // En un worktree, las ramas y los ganchos están en el repo principal.
            closed.extend(["--git-common-dir", "--absolute-git-dir"].iter().filter_map(|a| crate::tasks::git_read(&self.root, &["rev-parse", "--path-format=absolute", a]).ok()).map(PathBuf::from));
            closed.extend(watched.iter().map(|p| self.root.join(p)));
            closed.sort();
            closed.dedup();
            private(&self.tmp)?;
            ours(&self.tmp, &self.store)?;
            let at = |d: &str| if d.is_empty() { self.tmp.clone() } else { self.tmp.join(d) }.to_string_lossy().into_owned();
            // Las cuatro últimas, de herramientas que solo saben escribir en su caché.
            set = [("CLAUDE_CODE_TMPDIR", ""), ("TMPDIR", ""), ("GOCACHE", "go"), ("npm_config_cache", "npm"), ("PIP_CACHE_DIR", "pip"), ("UV_CACHE_DIR", "uv")].map(|(k, d)| (k.to_string(), at(d))).into();
        }
        let exe = exe();
        crate::mission_guard::Rules { root: self.root.clone(), boxed, check: order.argv.clone(), secrets: self.secrets.clone() }.save(&self.store).map_err(|e| format!("No se pudo preparar la guardia: {e}"))?;
        guard_answers(&exe, &self.store)?;
        let (hidden, unset): (Vec<String>, Vec<String>) = self.unset.iter().cloned().partition(|n| isolate::is_claude_var(n));
        let settings = isolate::settings(&isolate::Plan { exe: &exe, store: &self.store, root: &self.root, boxed, closed: &closed, hidden: &hidden, secrets: &self.secrets });
        let kit = Kit { settings, unset, set, greeting: self.store.join(crate::mission_guard::GREETING), names: profiles.names };
        if !first {
            return Ok((kit, None));
        }
        self.save("antes", &now)?;
        self.save("visto", &snapshot::of(&self.root, &self.store, &watched)?)?;
        Ok((kit, Some(Event::Ready { tree: Some(snapshot::fingerprint(&now)) })))
    }

    /// La comprobación ejecuta lo que dicen sus ficheros: si han cambiado desde que el usuario los dio por buenos, no corre.
    fn gate(&mut self, order: &Order) -> Reply {
        let Some(seen) = self.load("visto") else { return Reply::Event(Event::CheckBroken("no está guardado cómo era al empezar".into())) };
        let now = match crate::checks::watched(&self.root, &order.dir, &order.argv).and_then(|w| snapshot::of(&self.root, &self.store, &w)) {
            Ok(m) => m,
            Err(e) => return Reply::Event(Event::CheckBroken(e)),
        };
        let held = seen.changed(&now);
        if !held.is_empty() {
            return match self.save("pendiente", &now) {
                Ok(()) => Reply::Event(Event::Held(held)),
                Err(e) => Reply::Event(Event::CheckBroken(e)),
            };
        }
        if !self.boxed {
            return Reply::Run(order.argv.clone());
        }
        let layer = self.store.join("capa");
        match isolate::reset_layer(&layer, true) {
            Ok(()) => Reply::Run(isolate::check_argv(&order.argv, &order.dir, &self.root, &layer, &self.secrets, &self.unset)),
            Err(e) => Reply::Event(Event::CheckBroken(e.to_string())),
        }
    }

    fn report(&mut self, m: &Mission) -> Report {
        let after = match self.take() {
            Ok(a) => a,
            Err(e) => return Report { no_undo: Some(format!("No se pudo mirar qué ha cambiado: {e}")), ..Report::default() },
        };
        let saved = self.save("despues", &after);
        let Some(before) = self.load("antes") else { return Report { no_undo: Some("No está guardado cómo estaban los ficheros.".into()), ..Report::default() } };
        let files: Vec<Changed> = snapshot::changes(&before, &after).into_iter().map(|(path, change)| Changed { path, change }).collect();
        let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
        Report {
            touched: crate::checks::touched(&paths, &m.card().order.argv),
            claude: edited_by_claude(m, &self.root),
            files,
            branch: snapshot::head_of(&self.root).0,
            no_undo: saved.err(),
        }
    }

    fn plan(&mut self, m: &Mission) -> Result<Vec<Step>, String> {
        let report = m.card().report.clone().unwrap_or_default();
        let (branch, _) = snapshot::head_of(&self.root);
        if branch != report.branch {
            return Err(format!("La misión acabó en la rama «{}» y ahora estás en «{branch}». Vuelve a esa rama para deshacer.", report.branch));
        }
        let (before, after) = self.load("antes").zip(self.load("despues")).ok_or("No está guardado cómo estaban los ficheros")?;
        // Sin fiarse de tamaños y fechas: esto decide qué se cambia.
        self.last = None;
        let now = self.take()?;
        Ok(snapshot::plan(&before, &after, &now, &m.yours, &report.claude))
    }

    fn undo(&mut self, paths: &[String]) -> Result<usize, String> {
        let (before, after) = self.load("antes").zip(self.load("despues")).ok_or("No está guardado cómo estaban los ficheros")?;
        self.last = None;
        snapshot::undo(&self.root, &self.store, &before, &after, paths)
    }
}

/// `/var/tmp` es de todos: si la carpeta ya estaba, tiene que ser nuestra (como `store`) y no un enlace.
fn ours(tmp: &Path, store: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(tmp).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(store).is_ok_and(|s| s.uid() == meta.uid())
    };
    #[cfg(not(unix))]
    let same = store.is_dir();
    if meta.is_dir() && same { Ok(()) } else { Err(format!("{} no es de tu usuario", tmp.display())) }
}

/// Los ficheros que cambió Claude (y sus subagentes) durante la misión, según el transcript de la sesión, desde `root`.
fn edited_by_claude(m: &Mission, root: &Path) -> Vec<String> {
    let roots = crate::sessions::Roots::default_for_home().claude;
    let Some(path) = crate::changes::transcript_path(&roots, &m.session) else { return vec![] };
    let real = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut out: Vec<String> = crate::changes::read_turns(&path)
        .into_iter()
        .flat_map(|t| t.edits)
        .filter(|e| e.at_ms >= m.created)
        .filter_map(|e| Some(e.path.strip_prefix(root).or_else(|_| e.path.strip_prefix(&real)).ok()?.to_string_lossy().replace('\\', "/")))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// La guardia arranca y no deja pasar un `git push`. Si no, la misión no empieza: sus límites serían solo palabras.
fn guard_answers(exe: &Path, store: &Path) -> Result<(), String> {
    let fail = |e: String| format!("La guardia de la misión no contesta ({e}). Sin ella no se empieza.");
    let mut cmd = std::process::Command::new(exe);
    crate::plataforma::no_window(&mut cmd);
    let mut child = cmd
        .args(["guardia", "mision"])
        .arg(store)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| fail(e.to_string()))?;
    if let Some(mut i) = child.stdin.take() {
        use std::io::Write;
        let _ = i.write_all(br#"{"tool_name":"Bash","tool_input":{"command":"git push"}}"#);
    }
    let start = std::time::Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            return Err(fail("tarda más de 10 s".into()));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().map_err(|e| fail(e.to_string()))?;
    if String::from_utf8_lossy(&out.stdout).contains("\"ask\"") { Ok(()) } else { Err(fail("deja pasar un «git push»".into())) }
}

/// El programa de Arusty para la guardia. En Linux, tras reinstalar con Arusty abierto, la ruta lleva « (deleted)» detrás.
fn exe() -> PathBuf {
    let e = std::env::current_exe().unwrap_or_default();
    // El programa de los tests no es Arusty: el de verdad está en la carpeta de encima (`target/debug`).
    if cfg!(test) {
        return e.ancestors().nth(2).unwrap_or(&e).join(if cfg!(windows) { "arusty.exe" } else { "arusty" });
    }
    match e.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(s) => s.into(),
        None => e,
    }
}

/// Lo que se sabe del proyecto al abrir la tarjeta.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub root: PathBuf,
    /// Hay repo. Sin él no se sabe qué cambia ni se puede deshacer: no hay misión.
    pub git: bool,
    pub checks: Vec<crate::checks::Suggestion>,
    /// Por qué no se puede aislar, si no se puede: la misión pregunta por cada orden.
    pub open: Option<String>,
    /// Los ajustes de Claude Code abren algo que Arusty no puede cerrar: no hay misión.
    pub blocked: Option<String>,
}

/// Los tests no dependen de los ajustes de quien los ejecuta.
fn profiles(account: Option<u32>) -> isolate::Profiles {
    let p = isolate::profiles(account);
    if cfg!(test) { isolate::Profiles { dirs: vec!["/no-existe".into()], ..p } } else { p }
}

/// Mira el proyecto de `cwd` en un hilo.
pub fn look(cwd: PathBuf, account: Option<u32>, wake: impl Fn() + Send + 'static) -> mpsc::Receiver<Found> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if tx.send(find(&cwd, account)).is_ok() {
            wake();
        }
    });
    rx
}

pub fn find(cwd: &Path, account: Option<u32>) -> Found {
    let git = snapshot::root_of(cwd);
    let root = git.clone().unwrap_or_else(|| cwd.to_path_buf());
    let checks = crate::checks::suggest(cwd, &root);
    let open = isolate::available().err();
    let blocked = if open.is_none() { isolate::openings(&root, cwd, &profiles(account).dirs).err() } else { None };
    Found { root, git: git.is_some(), checks, open, blocked }
}
