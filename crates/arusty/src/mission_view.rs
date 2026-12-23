//! «Sigue hasta que…» en el chat: lleva la misión de un `ChatPane`. Aquí se ejecuta lo que decide `missions::Mission::step`:
//! enviar a Claude, lanzar la comprobación, cerrar `claude`. El disco va en `mission_run::Worker` y lo que se ve, en
//! `mission_ui.rs`.

use super::*;
use crate::mission_run::{Found, Job, Kit, Reply, Worker, look as look_at};
use crate::missions::{self, Checked, Limits, Mission, Order, Phase};
use crate::snapshot::Step;
use std::time::{Duration, Instant};

#[path = "mission_ui.rs"]
mod mission_ui;
pub(super) use mission_ui::{FLAG, LABEL, TIP};

/// Cada cuánto se mira el reloj con la misión en marcha.
const TICK: Duration = Duration::from_secs(5);

/// Lo que se escribe en la tarjeta antes de «Empezar».
#[derive(Clone, Default)]
pub(super) struct Form {
    goal: String,
    line: String,
    criterion: String,
    red: String,
    usd: String,
    hours: String,
    /// Carpeta en la que se ejecuta la orden elegida.
    dir: Option<PathBuf>,
    found: Option<Found>,
    error: Option<String>,
}

/// Una comprobación en marcha.
struct Check {
    run: bang::Run,
    since: Instant,
}

/// «Deshacer» abierto en el parte.
struct Undo {
    steps: Option<Result<Vec<Step>, String>>,
    shown: Instant,
    working: bool,
}

/// La misión de este chat, y lo que hace falta para llevarla.
struct Live {
    m: Mission,
    worker: Worker,
    /// Con qué se lanza su `claude`. `None` hasta que el hilo lo prepara.
    kit: Option<Kit>,
    check: Option<Check>,
    /// Hay que comprobar o enviar en cuanto se pueda.
    want_check: bool,
    outgoing: Option<String>,
    /// La tarjeta con la que se empezó, por si no puede empezar.
    form: Option<Form>,
    /// Vive mientras la misión anda sola: su hilo despierta al chat cada `TICK`.
    ticker: Option<Arc<()>>,
    ticked: Instant,
    /// Lo último que se guardó en `arusty.db`.
    saved: Option<Mission>,
    /// El parte y la salida de la comprobación, abiertos.
    open: bool,
    output: bool,
    all_files: bool,
    /// «Pedir cambios», con lo que se lleva escrito.
    again: Option<String>,
    undo: Option<Undo>,
    /// Lo que dijo Claude al acabar, ya leído como Markdown.
    summary: Vec<crate::markdown::Block>,
}

#[derive(Default)]
pub(super) struct Missions {
    form: Option<Form>,
    looking: Option<mpsc::Receiver<Found>>,
    live: Option<Box<Live>>,
    /// El `claude` que cerró la misión aún no ha salido: no se lanza otro sobre la misma sesión.
    pub(super) closing: Option<mpsc::Receiver<()>>,
    inbox: Vec<missions::Event>,
    /// El último texto del turno.
    text: String,
    /// Lo gastado por el proceso en marcha que ya se ha contado.
    meter: f64,
    /// Cuándo vuelve el plan, si está agotado.
    plan_back: Option<u64>,
    /// El `claude` en marcha lleva la guardia de la misión.
    guarded: bool,
    /// Permiso que había en pantalla, y si el último que se contestó se permitió.
    permission: Option<String>,
    pub(super) answered: Option<bool>,
}

impl Live {
    fn new(m: Mission, launch: &Launch, wake: Arc<dyn Fn() + Send + Sync>) -> Live {
        let worker = Worker::new(&m.id, m.root.clone(), launch.cwd.clone(), launch.account, move || wake());
        let summary = crate::markdown::parse(&m.card().summary);
        Live {
            m,
            worker,
            kit: None,
            check: None,
            want_check: false,
            outgoing: None,
            form: None,
            ticker: None,
            ticked: Instant::now(),
            saved: None,
            open: true,
            output: false,
            all_files: false,
            again: None,
            undo: None,
            summary,
        }
    }

    fn prepare(&mut self, first: bool, vars: &[(String, String)]) {
        let names = vars.iter().map(|(k, _)| k.clone()).collect();
        self.worker.send(Job::Prepare { order: self.m.card().order.clone(), boxed: self.m.boxed, first, names });
    }

    /// Las últimas `n` líneas de la comprobación en marcha o de la última.
    fn tail(&self, n: usize) -> Option<String> {
        let text = match &self.check {
            Some(c) => c.run.state.lock().map(|s| s.tail.clone()).unwrap_or_default(),
            None => self.m.card().last.as_ref()?.tail.clone(),
        };
        Some(crate::activity::tail(&crate::activity::plain(&text), n))
    }
}

fn number(s: &str) -> Option<f64> {
    s.trim().replace(',', ".").parse::<f64>().ok().filter(|n| n.is_finite())
}

/// El tope de dinero escrito, si vale.
fn cap(usd: &str) -> Option<f64> {
    number(usd).filter(|n| (0.05..=500.0).contains(n))
}

/// Lo que se lee de los campos de la tarjeta: el encargo y sus topes, o qué falta.
fn read_form(f: &Form, cwd: &std::path::Path) -> Result<(Order, Limits), &'static str> {
    let Some(found) = &f.found else { return Err("Arusty aún mira el proyecto.") };
    if !found.git {
        return Err("Esta carpeta no usa git. Sin git no se sabe qué cambia ni se puede deshacer: aquí no hay misiones.");
    }
    if found.blocked.is_some() {
        return Err("Tus ajustes de Claude Code abren algo que Arusty no puede cerrar.");
    }
    if f.goal.trim().is_empty() {
        return Err("Escribe qué tiene que estar hecho.");
    }
    let usd = cap(&f.usd).ok_or("El tope de dinero va de 0,05 a 500 $.")?;
    let hours = number(&f.hours).filter(|h| (0.1..=48.0).contains(h)).ok_or("El tope de tiempo va de 0,1 a 48 horas.")?;
    if crate::checks::always_passes(&f.line) {
        return Err("Esa orden acaba bien siempre, falle lo que falle. Quítale el final (`|| true`, `; echo…`).");
    }
    if crate::mission_guard::command_ships(&f.line) {
        return Err("Esa orden sube, publica o despliega. Una comprobación solo comprueba.");
    }
    let order = Order {
        goal: f.goal.trim().into(),
        argv: crate::checks::argv(&f.line).unwrap_or_default(),
        line: f.line.trim().into(),
        dir: f.dir.clone().unwrap_or_else(|| cwd.to_path_buf()),
        criterion: f.criterion.trim().into(),
        red: f.red.trim().into(),
    };
    Ok((order, Limits { usd, minutes: (hours * 60.0).round() as u32 }))
}

impl ChatPane {
    /// Hay una misión sin acabar en este chat.
    pub(super) fn mission_open(&self) -> bool {
        self.mission.live.as_ref().is_some_and(|l| l.m.open())
    }

    fn mission_active(&self) -> bool {
        self.mission.live.as_ref().is_some_and(|l| l.m.active())
    }

    /// Abre la tarjeta «Sigue hasta que…» o la cierra. Lo que haya en el cuadro de escribir pasa a ser el encargo. Con una
    /// misión en este chat, pliega o despliega su parte.
    pub fn toggle_mission(&mut self) {
        if self.acp() {
            return;
        }
        if let Some(l) = &mut self.mission.live {
            l.open = !l.open;
            return;
        }
        if self.mission.form.take().is_some() {
            return;
        }
        let text = self.input.trim();
        let goal = if text.starts_with(['/', '!']) { String::new() } else { text.to_string() };
        self.mission.form = Some(Form { goal, usd: format!("{:.2}", missions::DEFAULT_USD).replace('.', ","), hours: (missions::DEFAULT_MINUTES / 60).to_string(), ..Form::default() });
        let w = self.wake.clone();
        self.mission.looking = Some(look_at(self.launch.cwd.clone(), self.launch.account, move || w()));
    }

    /// Depuración (`ARUSTY_MISION=<orden>|<encargo>|<$>`): empieza una misión como si se hubiera pulsado «Empezar».
    pub fn mission_probe(&mut self, line: &str, goal: &str, usd: &str) -> Vec<ChatAction> {
        let mut out = vec![];
        let found = Some(crate::mission_run::find(&self.launch.cwd, self.launch.account));
        self.mission_start(Form { goal: goal.into(), line: line.into(), usd: usd.into(), hours: "3".into(), found, ..Form::default() }, &mut out);
        out
    }

    /// Una misión guardada de esta sesión: sale parada, y su parte si ya acabó.
    pub fn restore_mission(&mut self, mut m: Mission) {
        let left = m.active();
        m.step(missions::Event::Reopened, crate::live::now_ms());
        let mut l = Live::new(m, &self.launch, self.wake.clone());
        // Lo que cambie desde aquí hasta «Seguir» es del usuario.
        if left {
            l.worker.send(Job::Pause);
        }
        if matches!(l.m.phase, Phase::Ended(_)) && l.m.card().report.is_none() {
            l.worker.send(Job::Report(Box::new(l.m.clone())));
        }
        self.mission.live = Some(Box::new(l));
    }

    fn mission_start(&mut self, form: Form, out: &mut Vec<ChatAction>) {
        let fail = |e: &str, form: Form| Some(Form { error: Some(e.into()), ..form });
        let (order, limits) = match read_form(&form, &self.launch.cwd) {
            Ok(x) => x,
            Err(e) => return self.mission.form = fail(e, form),
        };
        let found = form.found.clone().unwrap_or_default();
        let mut m = Mission::new(self.state.session.clone(), found.root, order, limits, crate::live::now_ms());
        m.boxed = found.open.is_none();
        if m.id.is_empty() {
            return self.mission.form = fail("No se pudo crear la misión: el sistema no da un id nuevo.", form);
        }
        if self.input.trim() == form.goal.trim() {
            self.input.clear();
        }
        // Una sola vez: después el chat ya está en «auto». Sin saberlo (sesión reabierta sin escribir), queda «default».
        if !self.state.mode.is_empty() {
            m.mode.clone_from(&self.state.mode);
        } else if self.fresh {
            m.mode = self.launch.mode.into();
        }
        let mut l = Live::new(m, &self.launch, self.wake.clone());
        l.prepare(true, &self.launch.env);
        l.form = Some(form);
        self.mission.live = Some(Box::new(l));
        self.mission.form = None;
        // El `claude` que hubiera no lleva la guardia: se cierra, y el primer mensaje arranca otro sobre la misma sesión.
        self.mission_halt(out);
    }

    /// El arranque de `claude` con lo que añade una misión: el sandbox y la guardia, solo para ese proceso, y su entorno sin
    /// credenciales.
    pub(super) fn mission_launch(&mut self, program: String, mut argv: Vec<String>) -> (String, Vec<String>) {
        self.mission.meter = 0.0;
        let kit = self.mission.live.as_ref().filter(|l| l.m.open()).and_then(|l| l.kit.clone());
        self.mission.guarded = kit.is_some();
        let Some(kit) = kit else { return (program, argv) };
        self.pending_mode = Some("auto".into());
        let _ = std::fs::remove_file(&kit.greeting);
        argv.extend(["--settings".to_string(), kit.settings]);
        if cfg!(windows) {
            return (program, argv);
        }
        let unset = kit.unset.into_iter().flat_map(|n| ["-u".to_string(), n]);
        let set = kit.set.into_iter().map(|(k, v)| format!("{k}={v}"));
        ("env".into(), unset.chain(set).chain(kit.wrap).chain([program]).chain(argv).collect())
    }

    /// El usuario manda un mensaje a Claude: la misión se aparta.
    pub(super) fn mission_user_wrote(&mut self, out: &mut Vec<ChatAction>) {
        if self.mission_active() {
            self.mission_step(missions::Event::UserWrote, out);
        }
    }

    /// `Esc` o «Detener» con la misión en marcha: es «Parar». `false` si no había ninguna.
    pub(super) fn mission_interrupted(&mut self) -> bool {
        let active = self.mission_active();
        if active {
            self.mission.inbox.push(missions::Event::Stop);
            (self.wake)();
        }
        active
    }

    /// Lo que la misión tiene que saber de un evento del motor. Lo aplica `mission_poll`.
    pub(super) fn mission_event(&mut self, e: &Event) {
        use missions::Event as M;
        // La salida de `/usage` o `/effort` no es un turno de la misión.
        let silent = self.silent_from.is_some();
        let new = match e {
            Event::Spent(total) => {
                let more = total - self.mission.meter;
                self.mission.meter = *total;
                M::Spent(more)
            }
            Event::Total(all) => M::Total(*all),
            Event::Init { mode, .. } => {
                // Con la misión en marcha, un `claude` que no se lanzó con su equipo o cuya guardia no ha saludado es un fallo. El
                // saludo se escribe al arrancar, antes del primer turno.
                let greeted = self.mission.live.as_ref().is_some_and(|l| l.kit.as_ref().is_some_and(Kit::greeted));
                if self.mission_active() && !(self.mission.guarded && greeted) {
                    self.mission.inbox.push(M::NoGuard);
                }
                if !silent {
                    self.mission.text.clear();
                    self.mission.inbox.push(M::TurnStarted);
                }
                if mode != "bypassPermissions" {
                    return;
                }
                M::NoPermissions
            }
            Event::Mode(m) if m == "bypassPermissions" => M::NoPermissions,
            Event::Items(u) => {
                for i in &u.appended {
                    if let conversation::Item::Note { text, .. } | conversation::Item::Reply { text, .. } = i {
                        self.mission.text.clone_from(text);
                        self.mission.inbox.push(M::Said(text.clone()));
                    }
                }
                return;
            }
            Event::TurnEnd { error, .. } if !silent => M::Turn { text: std::mem::take(&mut self.mission.text), error: *error, running: self.activity.tasks_running() },
            Event::Usage(limits) => {
                let ms = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as u64);
                let full = |l: &&crate::usage::Limit| l.percent >= 100.0 && [crate::usage::SESSION_5H, crate::usage::WEEKLY].contains(&l.label.as_str());
                self.mission.plan_back = limits.iter().filter(full).filter_map(|l| l.resets_at.and_then(ms)).max();
                if !limits.iter().any(|l| full(&l)) {
                    return;
                }
                M::PlanLimit { until: self.mission.plan_back }
            }
            Event::ExtraUsage => M::ExtraUsage { until: self.mission.plan_back },
            Event::Failed(d) if d.starts_with("rate_limit") => M::PlanLimit { until: self.mission.plan_back },
            Event::Failed(d) => M::Failed(d.clone()),
            Event::Exited { stderr } => M::Exited(stderr.clone()),
            _ => return,
        };
        self.mission.inbox.push(new);
    }

    /// Lleva la misión: lo que ha llegado, la comprobación, el reloj y lo que espera para salir.
    pub(super) fn mission_poll(&mut self, out: &mut Vec<ChatAction>) {
        if self.mission.closing.as_ref().is_some_and(|rx| !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))) {
            self.mission.closing = None;
            if !self.outbox.is_empty() || !self.ask_box.is_empty() {
                self.start(out);
            }
        }
        if let Some(f) = self.mission.looking.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.mission.looking = None;
            if let Some(form) = &mut self.mission.form {
                if let Some(c) = f.checks.first().filter(|_| form.line.is_empty()) {
                    (form.line, form.dir) = (c.line.clone(), Some(c.dir.clone()));
                }
                form.found = Some(f);
            }
        }
        let inbox = std::mem::take(&mut self.mission.inbox);
        if self.mission.live.is_none() {
            return;
        }
        // `/clear` o un relevo: la misión se queda, parada, con su sesión.
        if self.mission.live.as_ref().is_some_and(|l| l.m.session != self.state.session) {
            self.mission_step(missions::Event::Reopened, out);
            self.mission_save(out);
            self.mission.live = None;
            return;
        }
        self.mission_replies(out);
        for e in inbox {
            self.mission_step(e, out);
        }
        self.mission_permission(out);
        self.mission_check(out);
        // Sin su hilo, la misión estaba parada o esperando al usuario: ese tiempo no cuenta.
        if let Some(l) = self.mission.live.as_mut().filter(|l| l.ticker.is_some()) {
            let ms = l.ticked.elapsed().as_millis() as u64;
            if ms >= 1000 {
                l.ticked = Instant::now();
                self.mission_step(missions::Event::Tick { ms }, out);
            }
        }
        self.mission_flush(out);
        self.mission_save(out);
        if let Some(l) = &mut self.mission.live {
            if !l.m.running() {
                l.ticker = None;
            } else if l.ticker.is_none() {
                let alive = Arc::new(());
                let (watch, wake) = (Arc::downgrade(&alive), self.wake.clone());
                std::thread::spawn(move || {
                    loop {
                        std::thread::sleep(TICK);
                        if watch.strong_count() == 0 {
                            return;
                        }
                        wake();
                    }
                });
                (l.ticker, l.ticked) = (Some(alive), Instant::now());
            }
        }
    }

    /// Lo que ha acabado el hilo del disco.
    fn mission_replies(&mut self, out: &mut Vec<ChatAction>) {
        while let Some(r) = self.mission.live.as_mut().and_then(|l| l.worker.poll()) {
            let Some(l) = &mut self.mission.live else { return };
            match r {
                Reply::Done => {}
                Reply::Event(e) => self.mission_step(e, out),
                Reply::Ready(kit, e) => {
                    l.kit = Some(kit);
                    if let Some(e) = e {
                        self.mission_step(e, out);
                    }
                }
                Reply::Broken(e) if l.m.phase == Phase::Preparing => {
                    let form = l.form.take().unwrap_or_default();
                    self.mission_close(out);
                    self.mission.form = Some(Form { error: Some(e), ..form });
                    return;
                }
                Reply::Broken(e) => self.mission_step(missions::Event::Broken(e), out),
                Reply::Run(argv) => {
                    // Si mientras tanto se ha parado, no se lanza.
                    if !matches!(l.m.phase, Phase::Checking(_)) {
                        continue;
                    }
                    let (dir, wake) = (l.m.card().order.dir.clone(), self.wake.clone());
                    // Sin las variables del panel: pueden ser las de un entorno de producción.
                    match bang::spawn_argv(&argv, &dir, move || wake()) {
                        Ok(run) => l.check = Some(Check { run, since: Instant::now() }),
                        Err(e) => self.mission_step(missions::Event::CheckBroken(format!("{}: {e}", argv[0])), out),
                    }
                }
                Reply::Yours(paths) => {
                    for p in paths {
                        if !l.m.yours.contains(&p) {
                            l.m.yours.push(p);
                        }
                    }
                }
                Reply::Report(r) => {
                    l.summary = crate::markdown::parse(&l.m.card().summary);
                    l.m.card_mut().report = Some(r);
                    l.open = true;
                    // Depuración: `ARUSTY_MISION_DESHACER=1` abre la lista de «Deshacer» con el parte (capturas).
                    if std::env::var_os("ARUSTY_MISION_DESHACER").is_some() {
                        self.mission_undo();
                    }
                }
                Reply::Plan(p) => {
                    if let Some(u) = &mut l.undo {
                        (u.steps, u.shown) = (Some(p), Instant::now());
                    }
                }
                Reply::OneUndone(path, done) => match (&mut l.m.card_mut().report, done) {
                    (Some(r), Ok(())) => {
                        for list in [&mut r.broken, &mut r.touched, &mut r.runs, &mut r.hidden] {
                            list.retain(|p| *p != path);
                        }
                        r.files.retain(|f| f.path != path);
                    }
                    (_, Err(e)) => self.notice = Some(e),
                    _ => {}
                },
                Reply::Undone(Ok(n)) => {
                    let kept = crate::mission_run::store_dir(&l.m.id).join("deshecho");
                    let files = if n == 1 { "1 fichero vuelve".into() } else { format!("{n} ficheros vuelven") };
                    self.notice = Some(format!("Deshecho: {files} a como estaban antes de la misión. Lo que había queda copiado en {}. Claude no lo sabe: díselo si sigues en este chat.", kept.display()));
                    self.mission_close(out);
                    return;
                }
                Reply::Undone(Err(e)) => {
                    if let Some(u) = &mut l.undo {
                        (u.steps, u.working) = (Some(Err(e)), false);
                    }
                }
            }
        }
    }

    /// El usuario ha contestado el parte, o la misión no llegó a empezar.
    fn mission_close(&mut self, out: &mut Vec<ChatAction>) {
        self.mission_step(missions::Event::Close, out);
        self.mission_save(out);
        if let Some(mut l) = self.mission.live.take() {
            l.worker.send(Job::Forget);
        }
    }

    /// Un permiso que aparece o se va.
    fn mission_permission(&mut self, out: &mut Vec<ChatAction>) {
        let now = self.state.permission.as_ref().map(|p| p.id.clone());
        if now == self.mission.permission {
            return;
        }
        if self.mission.permission.is_some() {
            let allowed = self.mission.answered.take();
            self.mission_step(missions::Event::PermissionGone { allowed }, out);
        }
        self.mission.permission = now;
        let Some(p) = self.state.permission.clone() else { return };
        let e = if p.tool == "AskUserQuestion" {
            let q = p.input["questions"].as_array().into_iter().flatten().filter_map(|q| q["question"].as_str()).collect::<Vec<_>>().join(" · ");
            missions::Event::Question(q)
        } else {
            let what = conversation::summary(&p.tool, &p.input);
            let what = if what.is_empty() { p.tool.clone() } else { format!("{}: {what}", p.tool) };
            missions::Event::Permission { what: crate::activity::line(&what) }
        };
        self.mission_step(e, out);
    }

    /// Pide la comprobación que toca y recoge la que acaba.
    fn mission_check(&mut self, out: &mut Vec<ChatAction>) {
        let Some(l) = &mut self.mission.live else { return };
        if let Some(c) = &l.check {
            let late = c.since.elapsed() >= Duration::from_secs(missions::CHECK_MINUTES * 60);
            if c.run.done() || late {
                let (code, tail, empty) = c
                    .run
                    .state
                    .lock()
                    // Con la salida recortada no se sabe si hubo pruebas en lo que falta.
                    .map(|s| (s.code, s.tail.clone(), ![&s.out, &s.err].iter().any(|o| o.ends_with(bang::CUT_NOTICE)) && crate::checks::no_tests(&crate::activity::plain(&format!("{}\n{}", s.out, s.err)))))
                    .unwrap_or_default();
                let tail = crate::activity::tail(&crate::activity::plain(&tail), 80);
                let result = Checked { code: code.filter(|_| !late), secs: c.since.elapsed().as_secs(), tail, empty: empty && !late };
                l.check = None;
                if l.m.boxed
                    && let Some(why) = crate::isolate::not_started(result.code, &result.tail)
                {
                    return self.mission_step(missions::Event::CheckBroken(why), out);
                }
                l.worker.send(Job::Tree(result));
            }
        }
        if l.want_check && l.worker.pending == 0 && l.kit.is_some() {
            l.want_check = false;
            l.worker.send(Job::Gate(l.m.card().order.clone()));
        }
    }

    /// Envía lo que espera, si Claude está libre.
    fn mission_flush(&mut self, out: &mut Vec<ChatAction>) {
        let ready = self.mission.live.as_ref().is_some_and(|l| l.outgoing.is_some() && l.kit.is_some() && l.worker.pending == 0);
        if !ready || self.state.busy || self.silent_from.is_some() {
            return;
        }
        // Un mensaje del usuario espera en la cola: sale antes, y la misión se aparta.
        if !self.state.queue.is_empty() {
            return self.mission_step(missions::Event::UserWrote, out);
        }
        if self.engine.is_some() && !self.mission.guarded {
            self.mission_halt(out);
        }
        let Some(text) = self.mission.live.as_mut().and_then(|l| l.outgoing.take()) else { return };
        self.ensure_auto();
        self.mission.text.clear();
        if let Some(e) = self.state.submit_blocks(serde_json::json!([{"type": "text", "text": text}])) {
            self.apply(e, out);
        }
        self.view.pending.clone_from(&self.state.pending);
    }

    fn mission_step(&mut self, e: missions::Event, out: &mut Vec<ChatAction>) {
        let Some(l) = &mut self.mission.live else { return };
        let effects = l.m.step(e, crate::live::now_ms());
        for e in effects {
            let Some(l) = &mut self.mission.live else { return };
            match e {
                missions::Effect::Send(t) => l.outgoing = Some(t),
                missions::Effect::Check => l.want_check = true,
                missions::Effect::StopCheck => (l.check, l.want_check, l.outgoing) = (None, false, None),
                missions::Effect::Answer(message) => {
                    if let Some(id) = self.state.permission.as_ref().map(|p| p.id.clone()) {
                        self.answer(&id, Answer::Deny { message }, out);
                        self.mission.answered = None;
                    }
                }
                missions::Effect::Halt => {
                    l.outgoing = None;
                    self.mission_halt(out);
                }
                missions::Effect::MarkPause => l.worker.send(Job::Pause),
                missions::Effect::MarkResume => {
                    // El que hubiera arrancado sin el equipo de la misión (el usuario ha seguido hablando) no sirve.
                    let old = self.engine.is_some() && !self.mission.guarded;
                    if old {
                        self.mission_halt(out);
                    }
                    let Some(l) = &mut self.mission.live else { return };
                    // Tras cerrar Arusty hay que volver a preparar el aislamiento.
                    if l.kit.is_none() {
                        l.prepare(false, &self.launch.env);
                    }
                    l.worker.send(Job::Resume);
                }
                missions::Effect::Approve => l.worker.send(Job::Approve),
                missions::Effect::Report => {
                    l.worker.send(Job::Report(Box::new(l.m.clone())));
                    // El chat vuelve a pedir permisos como antes de la misión.
                    let mode = l.m.mode.clone();
                    (self.pending_mode, self.state.mode) = (Some(mode.clone()), mode);
                }
                missions::Effect::Notify(t) => out.push(ChatAction::Notify(t)),
            }
        }
    }

    /// Corta el turno y cierra `claude` con sus tareas en segundo plano. El siguiente mensaje arranca otro. Si aún no había
    /// arrancado, lo que esperaba para salir se tira: saldría después, sin la misión y sin sus límites.
    fn mission_halt(&mut self, out: &mut Vec<ChatAction>) {
        let engine = self.engine.take();
        if engine.is_none() && self.outbox.is_empty() && self.steer_box.is_empty() {
            return;
        }
        self.outbox.clear();
        self.steer_box.clear();
        if let Some(engine) = engine {
            let done = engine.close();
            let (tx, rx) = mpsc::channel();
            let wake = self.wake.clone();
            std::thread::spawn(move || {
                let _ = done.recv();
                let _ = tx.send(());
                wake();
            });
            self.mission.closing = Some(rx);
        }
        if self.state.busy {
            out.push(ChatAction::Interrupted);
        }
        self.engine_gone("La misión ha cerrado Claude Code", out);
        for e in self.state.on_event(Event::Exited { stderr: String::new() }) {
            self.apply(e, out);
        }
        // No es un fallo: no sale el aviso de que se ha cerrado.
        self.state.exited = None;
        self.view.close_turn();
        self.view.pending.clone_from(&self.state.pending);
        (self.mission.permission, self.mission.answered, self.mission.guarded) = (None, None, false);
    }

    /// Avisa a `App` si hay algo nuevo que guardar o que enseñar en la barra.
    fn mission_save(&mut self, out: &mut Vec<ChatAction>) {
        let Some(l) = &mut self.mission.live else { return };
        let same = |a: &Mission, b: &Mission| a.phase == b.phase && a.cards == b.cards && a.yours == b.yours && a.limits == b.limits && (a.spent - b.spent).abs() < 0.01 && a.worked_ms / 60_000 == b.worked_ms / 60_000;
        if l.saved.as_ref().is_some_and(|s| same(s, &l.m)) {
            return;
        }
        l.saved = Some(l.m.clone());
        out.push(ChatAction::Mission(Box::new(l.m.clone())));
    }
}

#[cfg(test)]
#[path = "mission_tests.rs"]
mod tests;
