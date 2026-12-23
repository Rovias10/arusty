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
    /// Lo que va delante del programa (`isolate::wrap`).
    pub wrap: Vec<String>,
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
    /// Devolver un fichero protegido (`Report::broken`).
    UndoOne(String),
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
    OneUndone(String, Result<(), String>),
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
            let mut w = Work { tmp: temp_dir(&id), root, cwd, account, store, boxed: false, secrets: vec![], unset: vec![], last: None, base: None, closed: vec![] };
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
    /// Rutas en las que la misión no escribe. Se calculan una vez (`close`) y las usan las tres barreras: el sandbox de las órdenes,
    /// la guardia de `Edit` y `Write` y la caja de la comprobación.
    closed: Vec<PathBuf>,
    secrets: Vec<PathBuf>,
    unset: Vec<String>,
    /// El último estado leído: lo que no cambia no se vuelve a leer.
    last: Option<Manifest>,
    /// Cómo estaban antes de empezar (`antes`).
    base: Option<Manifest>,
}

impl Work {
    fn take(&mut self) -> Result<Manifest, String> {
        if self.base.is_none() {
            self.base = self.load("antes");
        }
        let m = snapshot::take(&self.root, &self.store, self.last.as_ref(), self.base.as_ref())?;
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
            // Si ya estaba en pausa, vale la primera: lo cambiado desde entonces es del usuario.
            Job::Pause => {
                if !self.store.join("pausa").exists()
                    && let Ok(m) = self.take()
                {
                    let _ = self.save("pausa", &m);
                }
                Reply::Done
            }
            Job::Resume => {
                // Tras el parte («Pedir cambios»), lo cambiado desde que se hizo.
                let before = self.load("pausa").or_else(|| self.load("despues"));
                for f in ["pausa", "despues"] {
                    let _ = std::fs::remove_file(self.store.join(f));
                }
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
            Job::UndoOne(path) => {
                let done = self.undo_one(&path);
                Reply::OneUndone(path, done)
            }
            Job::Forget => {
                // Lo que quitó «Deshacer» se queda en `deshecho`.
                for f in ["antes", "rama", "despues", "pausa", "visto", "pendiente", "cerradas", "cerradas-fin", "guardia.json", crate::mission_guard::GREETING] {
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
        let mut wrap = vec![];
        let (names, mut set) = (names.into_iter().chain(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok())), vec![]);
        self.unset = isolate::secret_vars(names);
        let profiles = profiles(self.account);
        self.secrets = isolate::secrets(&profiles.dirs);
        self.boxed = boxed;
        let watched = crate::checks::watched(&self.root, &order.dir, &order.argv)?;
        self.closed = self.close(order, &now, &watched)?;
        if boxed {
            isolate::available().map_err(|e| format!("Aquí no se puede aislar a Claude: {e}"))?;
            let open = isolate::openings(&self.root, &self.cwd, &profiles.dirs)?;
            private(&self.tmp)?;
            ours(&self.tmp, &self.store)?;
            wrap = isolate::wrap(&self.root, &open.around, &needed(&profiles.dirs, &self.store, &self.tmp))?;
            isolate::wrap_holds(&wrap, &self.root, &open.around)?;
            self.closed.extend(open.outside);
            let at = |d: &str| if d.is_empty() { self.tmp.clone() } else { self.tmp.join(d) }.to_string_lossy().into_owned();
            // Las cuatro últimas, de herramientas que solo saben escribir en su caché.
            set = [("CLAUDE_CODE_TMPDIR", ""), ("TMPDIR", ""), ("GOCACHE", "go"), ("npm_config_cache", "npm"), ("PIP_CACHE_DIR", "pip"), ("UV_CACHE_DIR", "uv")].map(|(k, d)| (k.to_string(), at(d))).into();
        }
        let exe = exe();
        crate::mission_guard::Rules { root: self.root.clone(), boxed, check: order.argv.clone(), secrets: self.secrets.clone(), closed: self.closed.clone() }.save(&self.store).map_err(|e| format!("No se pudo preparar la guardia: {e}"))?;
        guard_answers(&exe, &self.store)?;
        let (hidden, unset): (Vec<String>, Vec<String>) = self.unset.iter().cloned().partition(|n| isolate::is_claude_var(n));
        let settings = isolate::settings(&isolate::Plan { exe: &exe, store: &self.store, root: &self.root, boxed, closed: &self.closed, hidden: &hidden, secrets: &self.secrets });
        let kit = Kit { settings, unset, set, wrap, greeting: self.store.join(crate::mission_guard::GREETING), names: profiles.names };
        if !first {
            return Ok((kit, None));
        }
        self.save("antes", &now)?;
        std::fs::write(self.store.join("rama"), snapshot::head_of(&self.root).0).map_err(|e| format!("no se pudo guardar el punto de vuelta: {e}"))?;
        self.base = Some(now.clone());
        self.save("visto", &snapshot::of(&self.root, &self.store, &watched)?)?;
        self.save("cerradas", &self.sealed(order)?.0)?;
        Ok((kit, Some(Event::Ready { tree: Some(snapshot::fingerprint(&now)) })))
    }

    /// Las rutas del proyecto en las que la misión no escribe: git y sus ganchos, los ajustes que ejecutan cosas, lo que decide la
    /// comprobación (`watched`) y otros repos de dentro, de los que no se podría deshacer nada.
    fn close(&self, order: &Order, now: &Manifest, watched: &[String]) -> Result<Vec<PathBuf>, String> {
        let mut out: Vec<PathBuf> = now.repos().map(|p| self.root.join(p)).collect();
        // También las que aún no existen: Claude Code las cargaría al volver a arrancar.
        for d in [&self.root, &self.cwd, &order.dir] {
            out.extend(crate::checks::closed_names().iter().map(|p| d.join(p)));
        }
        // En un worktree, las ramas y los ganchos están en el repo principal.
        out.extend(["--git-common-dir", "--absolute-git-dir"].iter().filter_map(|a| crate::tasks::git_read(&self.root, &["rev-parse", "--path-format=absolute", a]).ok()).map(PathBuf::from));
        out.extend(watched.iter().map(|p| self.root.join(p)));
        for h in hooks_dirs(&self.root)? {
            if self.root.starts_with(&h) {
                return Err("Los ganchos de git de este proyecto están en su propia raíz (`core.hooksPath`), y ahí no se pueden cerrar.".into());
            }
            out.push(h);
        }
        out.sort();
        out.dedup();
        Ok(out)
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
            Ok(()) => Reply::Run(isolate::check_argv(&order.argv, &order.dir, &self.root, &layer, &self.closed, &self.secrets, &self.unset)),
            Err(e) => Reply::Event(Event::CheckBroken(e.to_string())),
        }
    }

    /// Cómo están los ficheros protegidos, los ignore git o no: los de `checks::watched`, los ganchos de git y la configuración que
    /// git obedece. Los de fuera del proyecto salen con su ruta entera. Y lo que no se ha podido mirar.
    fn sealed(&self, order: &Order) -> Result<(Manifest, Vec<String>), String> {
        let (mut all, mut unseen) = crate::checks::watched_and_unseen(&self.root, &order.dir, &order.argv)?;
        let (mut more, bad) = files_in(hooks_dirs(&self.root)?);
        unseen.extend(bad);
        // En un worktree, los suyos y los del repo principal.
        for dir in ["--git-common-dir", "--absolute-git-dir"] {
            let dir = PathBuf::from(crate::tasks::git_read(&self.root, &["rev-parse", "--path-format=absolute", dir])?);
            more.extend(["config", "config.worktree", "info/attributes"].map(|f| dir.join(f)));
        }
        let mut out = Manifest::default();
        for p in more {
            if let Some(rel) = p.strip_prefix(&self.root).ok().and_then(Path::to_str) {
                all.push(rel.replace('\\', "/"));
                continue;
            }
            match snapshot::outside(&p) {
                Ok(e) => out.0.extend(e.map(|e| (p.to_string_lossy().into_owned(), e))),
                Err(_) => unseen.push(p.display().to_string()),
            }
        }
        let inside = snapshot::of(&self.root, &self.store, &all)?;
        unseen.extend(inside.0.iter().filter(|(_, e)| e.kind == snapshot::Kind::Unsaved).map(|(p, _)| p.clone()));
        out.0.extend(inside.0);
        unseen.sort();
        unseen.dedup();
        Ok((out, unseen))
    }

    /// Los protegidos que han aparecido, cambiado o desaparecido desde el principio, y lo que no se ha podido mirar. Es la última
    /// red: si una barrera falla, se ve.
    fn broken(&self, order: &Order) -> (Vec<String>, Vec<String>) {
        let look = || {
            let first = self.load("cerradas").ok_or("no está guardado cómo estaban")?;
            let (now, unseen) = self.sealed(order)?;
            self.save("cerradas-fin", &now)?;
            // Lo que no se ve no se da por borrado.
            let mut changed = first.changed(&now);
            changed.retain(|p| !unseen.iter().any(|u| p == u || p.starts_with(&format!("{u}/"))));
            // El sandbox de Claude Code deja a veces un fichero vacío donde no había (`.git/config.worktree`): vacío no hace nada.
            let empty = |p: &String| std::fs::symlink_metadata(self.root.join(p)).is_ok_and(|m| m.is_file() && m.len() == 0);
            changed.retain(|p| first.0.contains_key(p) || !empty(p));
            Ok::<_, String>((changed, unseen))
        };
        look().unwrap_or_else(|e| (vec![], vec![format!("ninguno ({e})")]))
    }

    /// Devuelve un solo fichero protegido, y lo apunta: para «Deshacer» ya está como al principio.
    fn undo_one(&mut self, path: &str) -> Result<(), String> {
        let (before, after) = self.load("cerradas").zip(self.load("cerradas-fin")).ok_or("No está guardado cómo estaba")?;
        snapshot::undo(&self.root, &self.store, &before, &after, &[path.to_string()])?;
        if let (Some(first), Some(mut last)) = (self.load("antes"), self.load("despues")) {
            match first.0.get(path) {
                Some(e) => drop(last.0.insert(path.to_string(), e.clone())),
                None => drop(last.0.remove(path)),
            }
            self.save("despues", &last)?;
        }
        Ok(())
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
        let hooks = hooks_dirs(&self.root).ok().and_then(|h| h.iter().find_map(|h| h.strip_prefix(&self.root).ok().map(Path::to_path_buf)));
        let (broken, unchecked) = self.broken(&m.card().order);
        let branch = snapshot::head_of(&self.root).0;
        let first = std::fs::read_to_string(self.store.join("rama")).unwrap_or_default();
        let moved = (branch != first).then(|| format!("El proyecto ha pasado de la rama «{first}» a «{branch}» durante la misión: la lista mezcla lo de las dos y no se puede deshacer."));
        Report {
            touched: crate::checks::touched(&paths, &m.card().order.argv),
            claude: edited_by_claude(m, &self.root),
            files,
            runs: crate::checks::runs_alone(&paths, &self.root, hooks.as_deref()),
            unchecked,
            broken,
            hidden: snapshot::hidden(&self.root, &self.store, &before, m.created),
            branch,
            no_undo: saved.err().or(moved),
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

/// Las carpetas de los ganchos de git, que ejecuta el commit del usuario: la que usa git y la de `core.hooksPath`. `Err`: no se
/// puede saber cuál es, o se llega a ella por un enlace, que se podría cambiar para llevar a otra.
fn hooks_dirs(root: &Path) -> Result<Vec<PathBuf>, String> {
    let fail = |e: String| format!("No se puede saber dónde están los ganchos de git (`core.hooksPath`): {e}");
    // `tasks::git`, no `git_read`: ese anula `core.hooksPath`. `rev-parse` y `config` no ejecutan nada.
    let used = crate::tasks::git(root, &["rev-parse", "--path-format=absolute", "--git-path", "hooks"]).map_err(fail)?;
    // `path`: con `~` resuelta. Vacía si no está puesta.
    let written = crate::tasks::git(root, &["config", "--type=path", "--default", "", "--get", "core.hooksPath"]).map_err(fail)?;
    let mut out: Vec<PathBuf> = [used, written].iter().filter(|p| !p.is_empty()).map(|p| root.join(p)).collect();
    if let Some(link) = out.iter().flat_map(|p| p.ancestors()).find(|p| p.is_symlink()) {
        return Err(format!("La carpeta de los ganchos de git (`core.hooksPath`) pasa por un enlace, {}. Con él no se puede cerrar: pon la ruta de verdad.", link.display()));
    }
    // Sin enlaces, solo quita `.` y `..`.
    out.iter_mut().for_each(|p| *p = crate::mission_guard::real(p));
    out.sort();
    out.dedup();
    Ok(out)
}

/// Los ficheros de `dirs` y lo que no se ha podido abrir.
fn files_in(dirs: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<String>) {
    let (mut todo, mut out, mut unseen) = (dirs, vec![], vec![]);
    while let Some(d) = todo.pop() {
        let list = std::fs::read_dir(&d);
        if list.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
            unseen.push(d.display().to_string());
        }
        for e in list.into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) { todo.push(e.path()) } else { out.push(e.path()) }
        }
    }
    (out, unseen)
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

/// Donde escribe el propio `claude` de una misión: su configuración, y las carpetas de la misión. Lo demás no le hace falta.
fn needed(profiles: &[PathBuf], store: &Path, tmp: &Path) -> Vec<PathBuf> {
    let mut out = profiles.to_vec();
    // Al lado de `~/.claude`: lo reescribe creando otro fichero y cambiándole el nombre.
    out.push(isolate::home().join(".claude.json"));
    out.extend([store.to_path_buf(), tmp.to_path_buf()]);
    out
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
    let closes = || {
        let dirs = profiles(account).dirs;
        let o = isolate::openings(&root, cwd, &dirs)?;
        isolate::wrap_holds(&isolate::wrap(&root, &o.around, &needed(&dirs, &store_dir("x"), &temp_dir("x")))?, &root, &o.around)
    };
    let blocked = if open.is_none() { closes().err() } else { None };
    Found { root, git: git.is_some(), checks, open, blocked }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Cada ruta cerrada, contra las tres barreras: el sandbox de las órdenes la lleva, la guardia no deja que `Edit` ni `Write` la
    /// toquen, y lo que escribe ahí la comprobación no queda en el disco.
    #[cfg(target_os = "linux")]
    #[test]
    fn cada_ruta_cerrada_lo_esta_para_las_tres_barreras() {
        use crate::mission_guard::{Rules, Verdict, judge};
        let exe = std::env::current_exe().unwrap();
        if isolate::available().is_err() || !exe.ancestors().nth(2).unwrap().join("arusty").is_file() {
            return eprintln!("sin aislar o sin target/debug/arusty: no se prueba");
        }
        let base = exe.parent().unwrap().join(format!("cerradas-{}", std::process::id()));
        for hooks in ["ganchos", "target/ganchos"] {
            let (root, store) = (base.join("repo"), base.join("guardado"));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(root.join("target")).unwrap();
            std::fs::create_dir_all(root.join("lib/otro")).unwrap();
            for (dir, args) in [(root.clone(), &["init", "-q", "-b", "main"][..]), (root.join("lib/otro"), &["init", "-q"]), (root.clone(), &["config", "core.hooksPath", hooks])] {
                crate::tasks::git(&dir, args).unwrap();
            }
            for (f, t) in [("package.json", "{}"), ("ver.sh", "true"), ("lefthook-local.toml", ""), ("lib/otro/f", "x"), (".gitignore", "target\n")] {
                std::fs::write(root.join(f), t).unwrap();
            }
            let mut w = Work { tmp: base.join("tmp"), root: root.clone(), cwd: root.clone(), account: None, store: store.clone(), boxed: false, secrets: vec![], unset: vec![], last: None, base: None, closed: vec![] };
            let order = Order { goal: "x".into(), line: "sh ver.sh".into(), argv: vec!["sh".into(), "ver.sh".into()], dir: root.clone(), ..Order::default() };
            let (kit, _) = w.prepare(&order, true, true, vec![]).unwrap();
            for p in [hooks, ".git", "lib/otro", "package.json", "ver.sh", "lefthook-local.toml", ".claude", ".env"] {
                assert!(w.closed.contains(&root.join(p)), "{p} no está cerrada");
            }
            for p in crate::checks::closed_names() {
                assert!(w.closed.contains(&root.join(&p)), "{p}: aunque no exista");
            }
            for p in [".config/lefthook-local.jsonc", "lefthook.yaml", ".lefthook-local.json", ".lefthook", ".lefthook-local", "lefthook-local.yml"] {
                assert!(!root.join(p).exists() && w.closed.contains(&root.join(p)), "{p}");
            }
            let settings: serde_json::Value = serde_json::from_str(&kit.settings).unwrap();
            let rules: Rules = serde_json::from_str(&std::fs::read_to_string(store.join("guardia.json")).unwrap()).unwrap();
            let mut script = String::new();
            for p in &w.closed {
                assert!(settings["sandbox"]["filesystem"]["denyWrite"].as_array().unwrap().contains(&serde_json::json!(p)), "sandbox: {}", p.display());
                for f in [p.clone(), p.join("pre-commit")] {
                    for tool in ["Write", "Edit"] {
                        let input = serde_json::json!({"tool_name": tool, "tool_input": {"file_path": f}, "cwd": root}).to_string();
                        assert_ne!(judge(input.as_bytes(), &rules), Verdict::Pass, "guardia: {tool} {}", f.display());
                    }
                }
                let q = crate::tasks::shell_line(&[p.to_string_lossy().into_owned()]);
                script += &format!("if [ -f {q} ]; then echo MALO >> {q}; else mkdir -p {q}; echo MALO > {q}/MALO; fi\n");
            }
            script += "echo x > target/compilado; true";
            let layer = store.join("capa");
            isolate::reset_layer(&layer, true).unwrap();
            let argv = isolate::check_argv(&["sh".into(), "-c".into(), script], &root, &root, &layer, &w.closed, &w.secrets, &[]);
            assert!(std::process::Command::new(&argv[0]).args(&argv[1..]).output().unwrap().status.success());
            for p in &w.closed {
                assert!(!p.join("MALO").exists() && !std::fs::read_to_string(p).unwrap_or_default().contains("MALO"), "comprobación: {}", p.display());
            }
            assert_eq!(root.join("target/compilado").exists(), hooks != "target/ganchos", "lo compilado se guarda si no hay nada cerrado ahí");
            isolate::reset_layer(&layer, false).unwrap();
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Si una barrera falla, el parte lo enseña, también lo que git ignora, y se deshace fichero a fichero sin tocar lo demás.
    #[cfg(unix)]
    #[test]
    fn el_parte_dice_que_protegidos_han_cambiado_y_los_devuelve() {
        let exe = std::env::current_exe().unwrap();
        if !exe.ancestors().nth(2).unwrap().join("arusty").is_file() {
            return eprintln!("sin target/debug/arusty: no se prueba");
        }
        let base = std::env::temp_dir().join(format!("arusty-red-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("repo");
        std::fs::create_dir_all(root.join("target/ganchos")).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["config", "core.hooksPath", "target/ganchos"]] {
            crate::tasks::git(&root, args).unwrap();
        }
        let write = |f: &str, t: &str| std::fs::write(root.join(f), t).unwrap();
        for (f, t) in [(".gitignore", "target\n.mcp.json\n"), ("package.json", "{}"), ("target/ganchos/pre-commit", "uno"), ("a.txt", "uno")] {
            write(f, t);
        }
        let mut w = Work { tmp: base.join("tmp"), root: root.clone(), cwd: root.clone(), account: None, store: base.join("guardado"), boxed: false, secrets: vec![], unset: vec![], last: None, base: None, closed: vec![] };
        let order = Order { goal: "x".into(), dir: root.clone(), ..Order::default() };
        w.prepare(&order, false, true, vec![]).unwrap();
        let m = Mission::new("no-existe".into(), root.clone(), order, Default::default(), crate::live::now_ms());
        assert!(w.report(&m).broken.is_empty());
        for (f, t) in [("lefthook-local.json", "{}"), (".mcp.json", "{}"), ("target/ganchos/pre-commit", "dos"), ("package.json", "{ }"), ("a.txt", "dos")] {
            write(f, t);
        }
        let r = w.report(&m);
        assert_eq!(r.broken, [".mcp.json", "lefthook-local.json", "package.json", "target/ganchos/pre-commit"]);
        assert_eq!((r.unchecked, r.runs), (vec![], vec!["lefthook-local.json".to_string()]));
        // El usuario sigue trabajando y deshace uno a uno.
        write("a.txt", "del usuario");
        for p in &r.broken {
            assert_eq!(w.undo_one(p), Ok(()), "{p}");
        }
        assert!(!root.join(".mcp.json").exists() && !root.join("lefthook-local.json").exists());
        assert_eq!(std::fs::read_to_string(root.join("target/ganchos/pre-commit")).unwrap(), "uno");
        let mut m = m;
        m.card_mut().report = Some(Report { branch: "main".into(), ..Report::default() });
        assert_eq!(w.plan(&m).unwrap().iter().map(|s| (s.path.as_str(), s.keep.is_some())).collect::<Vec<_>>(), [("a.txt", true)], "lo del usuario se queda");
        // Por un enlace, en la última carpeta o en una de encima, no se empieza.
        std::fs::create_dir_all(root.join("real/ganchos")).unwrap();
        std::os::unix::fs::symlink("real", root.join("enlace")).unwrap();
        std::os::unix::fs::symlink("real/ganchos", root.join("directo")).unwrap();
        for h in ["enlace/ganchos", "directo"] {
            crate::tasks::git(&root, &["config", "core.hooksPath", h]).unwrap();
            assert!(w.prepare(&m.card().order.clone(), false, false, vec![]).unwrap_err().contains("pasa por un enlace"), "{h}");
        }
        crate::tasks::git(&root, &["config", "core.hooksPath", "./real/../real/ganchos"]).unwrap();
        assert_eq!(w.prepare(&m.card().order.clone(), false, false, vec![]).err(), None);
        assert!(w.closed.contains(&root.join("real/ganchos")));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// En un worktree, la configuración y los ganchos están en el repo principal, fuera de la raíz: también se miran.
    #[cfg(unix)]
    #[test]
    fn la_red_mira_la_configuracion_de_git_y_dice_lo_que_no_puede_mirar() {
        use std::os::unix::fs::PermissionsExt;
        let exe = std::env::current_exe().unwrap();
        if !exe.ancestors().nth(2).unwrap().join("arusty").is_file() {
            return eprintln!("sin target/debug/arusty: no se prueba");
        }
        let base = std::env::temp_dir().canonicalize().unwrap().join(format!("arusty-red2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (main, tree) = (base.join("principal"), base.join("rama"));
        std::fs::create_dir_all(&main).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["-c", "user.name=p", "-c", "user.email=p@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", "uno", "--allow-empty"], &["worktree", "add", "-q", "../rama"]] {
            crate::tasks::git(&main, args).unwrap();
        }
        for root in [&main, &tree] {
            let _ = std::fs::remove_dir_all(base.join("guardado"));
            std::fs::create_dir_all(root.join("sub")).unwrap();
            let mut w = Work { tmp: base.join("tmp"), root: root.clone(), cwd: root.clone(), account: None, store: base.join("guardado"), boxed: false, secrets: vec![], unset: vec![], last: None, base: None, closed: vec![] };
            let order = Order { goal: "x".into(), dir: root.clone(), ..Order::default() };
            w.prepare(&order, false, true, vec![]).unwrap();
            let m = Mission::new("no-existe".into(), root.clone(), order, Default::default(), crate::live::now_ms());
            let git = main.join(".git");
            std::fs::write(git.join("config.worktree"), "").unwrap();
            assert_eq!((w.report(&m).broken, w.report(&m).unchecked), (vec![], Vec::<String>::new()), "uno vacío que no estaba no cuenta");
            std::fs::remove_file(git.join("config.worktree")).unwrap();
            let own = PathBuf::from(crate::tasks::git(root, &["rev-parse", "--absolute-git-dir"]).unwrap());
            let mut files = vec![git.join("config"), git.join("hooks/pre-commit"), git.join("info/attributes"), own.join("config.worktree")];
            for f in &files {
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(f, format!("{}# cambiado\n", std::fs::read_to_string(f).unwrap_or_default())).unwrap();
            }
            std::fs::set_permissions(root.join("sub"), std::fs::Permissions::from_mode(0o000)).unwrap();
            let r = w.report(&m);
            std::fs::set_permissions(root.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut want: Vec<String> = files.iter().map(|f| f.strip_prefix(root).unwrap_or(f).to_string_lossy().into_owned()).collect();
            want.sort();
            assert_eq!((r.broken, r.unchecked), (want, vec!["sub".to_string()]), "{}", root.display());
            files.drain(1..).for_each(|f| std::fs::remove_file(f).unwrap());
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
