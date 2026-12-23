//! Barra lateral: sesiones de Claude Code y Codex agrupadas por proyecto, con buscador y archivo.
//! Un hilo aparte relee los transcripts cada 2 s; la interfaz solo pinta la última lista recibida.

use crate::config::Rgb;
use crate::sessions::{CacheInfo, Discovery, Roots, Session};
use crate::live::{LiveStates, Status, WaitReason};
use crate::store::Store;
use crate::conversation_view::pix;
use crate::pixel_art as art;
use crate::skins::{Chrome, Skin, PIXEL_BORDER, PIXEL_PX, PIXEL_SHADOW};
use crate::themes::scale::{DOT, LINE, RADIUS, S1, S2, S3, SMALL, TEXT};
use crate::themes::Palette;
use crate::usage::PlanUsage;
use crate::viewer::rgb;
use egui::RichText;
use stats::Agent;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

/// Una sesión con actividad más reciente que esto puede seguir abierta en otra parte.
const RECENT: Duration = Duration::from_secs(120);
const REFRESH: Duration = Duration::from_secs(2);
/// Grupos abiertos al arrancar; el resto empieza plegado.
const OPEN_GROUPS: usize = 6;
/// «Archivar las de más de 5 días» en el menú de cada proyecto.
const OLD_DAYS: u64 = 5;
/// Radio del anillo alrededor del punto de una sesión «sin ver» (`row_ui`).
const UNSEEN_RING: f32 = DOT + S1 / 2.0 + LINE;
/// Ancho de la barra del color del agente en la fila del panel con foco.
const FOCUS_BAR: f32 = 3.0;
/// Alto del pie de «Clásico»: botones, «Proyectos» y la línea de teclas.
const CLASSIC_FOOTER_H: f32 = 76.0;
/// Alto de la línea de teclas del pie de «Clásico».
const KEYS_H: f32 = 18.0;
/// Alto del pie de «Terminal»: una línea con los tres lanzadores y los proyectos.
const TERMINAL_FOOTER_H: f32 = 36.0;
/// Alto de la primera línea de una fila de sesión (título y hora).
const FIRST_LINE_H: f32 = S3 + S2;
/// Ancho máximo del tooltip de una sesión.
const TOOLTIP_W: f32 = 420.0;
/// Ancho del campo «Busca o escribe una ruta…» del menú «Nueva», y las carpetas que se ven sin desplazar la lista.
const FOLDER_W: f32 = 170.0;
const NEW_ROWS: f32 = 12.0;
/// Ancho máximo de la ventana «¿Abrir esta sesión?».
const CONFIRM_W: f32 = 380.0;
/// Alto de la barra de un límite en «Cuenta y uso» desplegada.
const BAR_H: f32 = S1 + LINE;
/// Media anchura de la flecha de plegado (`arrow_in`).
const ARROW: f32 = S1;

/// Una fila de la lista plana: la cabecera de «Abiertas» (sesiones), la cabecera de un proyecto (nombre,
/// sesiones activas, abierto), la cabecera de las archivadas (sesiones, abierta) o una sesión.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Open(usize),
    Header(String, usize, bool),
    Archived(usize, bool),
    /// Índice en `Sidebar::sessions`.
    Row(usize),
    /// Cabecera de lo encontrado en las conversaciones (búsqueda global), con el número de sesiones.
    Found(usize),
    /// Índice en `Sidebar::hits`: una sesión con un mensaje que coincide.
    Hit(usize),
    /// Índice en `Sidebar::tasks`: una tarea en worktree, bajo la cabecera de su proyecto (`with_tasks`).
    Task(usize),
}

/// Lo que lee el hilo de uso: Claude (`~/.claude.json`), Codex y las cuentas de `cswap`.
#[derive(Clone, Default)]
struct UsageData {
    claude: Option<PlanUsage>,
    codex: Option<PlanUsage>,
    accounts: Option<Vec<crate::accounts::Account>>,
}

pub enum SidebarAction {
    Open(Session),
    OpenSplit(Session),
    /// Reanudar la sesión con una cuenta concreta de `cswap`.
    OpenAs(Session, u32),
    /// Seguir con otra cuenta de `cswap` una sesión parada por el límite o por `/login` (pregunta antes).
    Continue(Session, u32),
    /// Sesión nueva de un agente en `cwd`. `account`: cuenta de `cswap`; `None`, la global.
    New { cwd: PathBuf, agent: Agent, account: Option<u32> },
    /// Chat nuevo con Codex en `cwd` (menú «Nueva»).
    NewCodexChat { cwd: PathBuf },
    /// Shell en `cwd`.
    Shell { cwd: PathBuf },
    /// Ventana «Mapa de agentes» de la sesión.
    AgentMap(Session),
    /// Visor en modo Cambios con los cambios de la sesión (solo Claude).
    Changes(Session),
    Conversation(Session),
    /// Copia la sesión de Claude en una nueva (`--fork-session`) en un panel que divide el suyo.
    Fork(Session),
    /// La sesión pasa a ser la sesión base de su carpeta y cuenta (`App::set_base`), o deja de serlo.
    Base(Session),
    /// Modo Conversación de la sesión `session`, en su ítem `item` (búsqueda global).
    Found { session: String, item: usize },
    /// Ocultar la barra lateral (la tecla `⇧^B` del pie de «Clásico»).
    Hide,
    /// Ventana «Estadísticas de uso» (enlace al final de «Cuenta y uso» o su menú contextual).
    Stats,
    /// Formulario «Nueva tarea» con el proyecto de esa cabecera.
    NewTask(String),
    /// Una acción sobre la tarea de esa clave (`tasks::Task::key`).
    Task(String, crate::task_view::TaskOp),
}

pub struct Sidebar {
    /// Uso del plan que trajo el último turno de un chat, por número de cuenta de `cswap`: manda sobre el de
    /// `cswap list`, que puede llegar viejo («dato viejo») o sin la sesión de 5 h.
    live_usage: HashMap<u32, Vec<crate::usage::Limit>>,
    sessions: Vec<Session>,
    rx: mpsc::Receiver<Vec<Session>>,
    store: Option<Store>,
    archived: HashSet<String>,
    /// `session_id → alias` puesto por el usuario.
    aliases: HashMap<String, String>,
    /// `session_id → «1,2 GB · 35 %»`: consumo del panel de cada sesión abierta, ya formateado.
    resources: HashMap<String, String>,
    /// `session_id → textos de coste` (contexto y reescritura), calculados al llegar la lista, no en cada frame.
    costs: HashMap<String, CostText>,
    /// `session_id → número de cuenta de cswap` de los paneles abiertos con una cuenta (`Pane.account_number`).
    pane_accounts: HashMap<String, u32>,
    /// `session_id → entorno` con el que arrancó el panel de cada sesión abierta (`Pane.env`), para su etiqueta.
    pane_envs: HashMap<String, crate::envs::Tag>,
    /// Misión de cada sesión: lo que enseña su segunda línea y si espera al usuario (`missions::Mission::badge`).
    missions: HashMap<String, (String, bool)>,
    /// Sesión que se está renombrando y el texto del campo.
    renaming: Option<(String, String)>,
    /// El campo de renombrar pide el foco en su primer frame.
    rename_focus: bool,
    /// Proyectos elegidos en «Proyectos»; vacío, todos.
    shown: HashSet<String>,
    /// La lista muestra las casillas de «Proyectos» en vez de las sesiones.
    choosing_projects: bool,
    query: String,
    /// Búsqueda en las conversaciones: el hilo (se crea con la primera búsqueda de `MIN_CHARS` o más), su último
    /// estado con su versión y las sesiones encontradas que la barra conoce.
    finder: Option<crate::global_search::Searcher>,
    found: (u64, crate::global_search::State),
    hits: Vec<crate::global_search::Hit>,
    /// Lo mismo que avisa de una lista nueva; el hilo de búsqueda lo llama con cada resultado.
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
    /// Sección «Archivadas» al final de la lista desplegada. Empieza desplegada.
    archived_open: bool,
    /// Sesiones que esperan al usuario: van primero en su grupo. Cambiar este conjunto reconstruye la lista.
    waiting: HashSet<String>,
    /// Sesiones corriendo o esperando (`is_active`): su número va en la cabecera del proyecto. Cambiar este conjunto reconstruye la lista.
    active: HashSet<String>,
    /// Estado en vivo de cada sesión en este frame (pieza 3).
    status: HashMap<String, Status>,
    /// Sesiones «sin ver» (`LiveStates::is_unseen`); se calcula con `status`.
    unseen: HashSet<String>,
    /// Texto de la herramienta colgada de cada sesión que tiene una («Bash lleva 12 min: npm run dev»); se calcula con `status`.
    stuck: HashMap<String, String>,
    /// Con qué se calculó `status`: versión de `LiveStates`, lista de sesiones y tramo de 30 s.
    status_key: (u64, u64, u64),
    /// Sube con cada lista de sesiones nueva.
    sessions_version: u64,
    /// Uso del plan de Claude y de Codex; lo lee un hilo aparte.
    usage: UsageData,
    usage_rx: mpsc::Receiver<UsageData>,
    /// Pide al hilo de uso que relea ya (tras `cswap switch`).
    usage_ctl: mpsc::Sender<()>,
    /// Cuenta de `cswap` para las sesiones de Claude que abre Arusty; `None`, la global.
    default_account: Option<u32>,
    usage_open: bool,
    new_menu: bool,
    /// El menú «Nueva» abre chats con Codex en vez de con Claude.
    new_codex: bool,
    folder: String,
    /// Lo que ofrece el menú «Nueva» (`new_folders`) para el texto de `folder` con el que se calculó: mira el disco, así que
    /// no se repite en cada frame. `None` con el menú cerrado o si han cambiado las sesiones o los proyectos visibles.
    new_list: Option<(String, Vec<(String, PathBuf)>)>,
    /// Proyecto de la última sesión pulsada: los botones del pie lanzan ahí.
    selected_cwd: Option<PathBuf>,
    confirm: Option<Session>,
    pub focus_search: bool,
    /// Proyectos desplegados. `None` hasta recibir la primera lista.
    expanded: Option<HashSet<String>>,
    /// Sesiones con panel abierto, con la del panel con foco primero. Cambiarlas reconstruye la lista.
    open: Vec<String>,
    /// Lista plana ya filtrada; se reconstruye solo cuando `dirty`.
    items: Vec<Item>,
    /// `offsets(&items)`: se reconstruye junto a `items`.
    offsets: Vec<f32>,
    /// Alto de una fila de sesión y de una cabecera (`Chrome::row_h`, `header_h`); `offsets` los suma. Cambiarlos reconstruye la lista.
    heights: (f32, f32),
    /// Los colores y medidas de la skin en este frame (hasta el primer `ui`, los de «Clásico» con el tema por defecto).
    chrome: Chrome,
    dirty: bool,
    /// Tareas en worktree (`task_view::Tasks::rows`) y grupos con un proyecto de tareas. Cambiarlas reconstruye la lista.
    tasks: Vec<crate::task_view::TaskRow>,
    task_groups: Vec<String>,
}

impl Sidebar {
    /// `wake` se llama desde el hilo de descubrimiento cuando hay una lista nueva.
    pub fn new(db: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Sidebar {
        let wake = std::sync::Arc::new(wake);
        let wake_usage = wake.clone();
        let wake_search: std::sync::Arc<dyn Fn() + Send + Sync> = wake.clone();
        let (tx, rx) = mpsc::channel();
        let thread_db = db.clone();
        std::thread::spawn(move || {
            let store = match Store::open(&thread_db) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("aviso: barra lateral sin caché de títulos: {e}");
                    Store::open_in_memory().expect("SQLite en memoria")
                }
            };
            let roots = Roots::default_for_home();
            let mut disc = Discovery::default();
            let mut last: Vec<(String, String, SystemTime)> = vec![];
            loop {
                let list = disc.refresh(&roots, &store);
                let key: Vec<_> = list.iter().map(|s| (s.id.clone(), s.title.clone(), s.last_activity)).collect();
                if key != last {
                    last = key;
                    if tx.send(list).is_err() {
                        return;
                    }
                    wake();
                }
                std::thread::sleep(REFRESH);
            }
        });
        // Uso del plan: `~/.claude.json` cuando cambia y el último rollout de Codex cada minuto.
        let (usage_tx, usage_rx) = mpsc::channel();
        let (usage_ctl, ctl_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
            let claude_json = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map_or_else(|| home.join(".claude.json"), |d| PathBuf::from(d).join(".claude.json"));
            let codex_roots = Roots::default_for_home().codex;
            let mut seen: Option<SystemTime> = None;
            let mut codex = None;
            let mut accounts = None;
            let mut forced = false;
            for tick in 0u64.. {
                let modified = std::fs::metadata(&claude_json).and_then(|m| m.modified()).ok();
                if forced || tick % 4 == 0 || modified != seen {
                    if forced || tick % 4 == 0 {
                        codex = crate::usage::read_codex(&codex_roots);
                        accounts = crate::accounts::list();
                    }
                    seen = modified;
                    let data = UsageData { claude: crate::usage::read_claude(&claude_json), codex: codex.clone(), accounts: accounts.clone() };
                    if usage_tx.send(data).is_err() {
                        return;
                    }
                    wake_usage();
                }
                // Cada 15 s, o antes si alguien pide releer.
                forced = ctl_rx.recv_timeout(std::time::Duration::from_secs(15)).is_ok();
            }
        });
        let store = Store::open(&db).map_err(|e| eprintln!("aviso: no se podrá archivar: {e}")).ok();
        let mut sidebar = Sidebar::build(store, rx, usage_rx, usage_ctl);
        sidebar.wake = wake_search;
        sidebar
    }

    /// Arma la barra con lo que ya tiene (la base de datos y los canales de los hilos); no lanza hilos.
    fn build(
        store: Option<Store>,
        rx: mpsc::Receiver<Vec<Session>>,
        usage_rx: mpsc::Receiver<UsageData>,
        usage_ctl: mpsc::Sender<()>,
    ) -> Sidebar {
        let default_account = store.as_ref().and_then(|st| st.get_setting("account")).and_then(|v| v.parse().ok());
        let usage_open = store.as_ref().and_then(|st| st.get_setting("usage_open")).as_deref() == Some("1");
        let archived = store.as_ref().map(Store::archived).unwrap_or_default();
        let shown = store.as_ref().map(Store::shown_projects).unwrap_or_default();
        let aliases = store.as_ref().map(Store::aliases).unwrap_or_default();
        Sidebar {
            sessions: vec![],
            rx,
            store,
            archived,
            aliases,
            resources: HashMap::new(),
            costs: HashMap::new(),
            pane_accounts: HashMap::new(),
            pane_envs: HashMap::new(),
            missions: HashMap::new(),
            renaming: None,
            rename_focus: false,
            shown,
            choosing_projects: false,
            query: String::new(),
            archived_open: true,
            waiting: HashSet::new(),
            active: HashSet::new(),
            status: HashMap::new(),
            stuck: HashMap::new(),
            unseen: HashSet::new(),
            status_key: (u64::MAX, 0, 0),
            sessions_version: 0,
            usage: UsageData::default(),
            usage_rx,
            live_usage: HashMap::new(),
            usage_ctl,
            default_account,
            usage_open,
            // Depuración: `ARUSTY_NUEVA=1` arranca con el menú «Nueva» abierto (capturas).
            new_menu: std::env::var_os("ARUSTY_NUEVA").is_some(),
            new_codex: false,
            folder: String::new(),
            new_list: None,
            selected_cwd: None,
            confirm: None,
            focus_search: false,
            finder: None,
            found: Default::default(),
            hits: vec![],
            wake: std::sync::Arc::new(|| {}),
            expanded: None,
            open: vec![],
            items: vec![],
            offsets: vec![0.0],
            // El primer `ui` pone los altos de la skin; `dirty` ya está activo.
            heights: (0.0, 0.0),
            chrome: {
                let theme = crate::config::Theme::default();
                crate::skins::chrome(Skin::Clasico, &theme, &crate::themes::palette(&theme))
            },
            dirty: true,
            tasks: vec![],
            task_groups: vec![],
        }
    }

    /// Sidebar para tests: sin hilos ni base de datos, con los canales desconectados.
    #[cfg(test)]
    fn for_test() -> Sidebar {
        Sidebar::build(None, mpsc::channel().1, mpsc::channel().1, mpsc::channel().0)
    }

    /// Tareas en worktree y grupos con un proyecto de tareas; si cambian, la lista se reconstruye.
    pub fn set_tasks(&mut self, rows: Vec<crate::task_view::TaskRow>, groups: Vec<String>) {
        if self.tasks != rows || self.task_groups != groups {
            (self.tasks, self.task_groups) = (rows, groups);
            self.dirty = true;
        }
    }

    /// Número y nombre de cada cuenta de `cswap` (formulario «Nueva tarea»).
    pub fn accounts(&self) -> Vec<(u32, String)> {
        self.usage.accounts.iter().flatten().map(|a| (a.number, a.name().to_string())).collect()
    }

    /// Fija los altos de la skin; si cambian, la lista se reconstruye.
    fn set_heights(&mut self, row_h: f32, header_h: f32) {
        if self.heights != (row_h, header_h) {
            self.heights = (row_h, header_h);
            self.dirty = true;
        }
    }

    /// Recoge la última lista del hilo de descubrimiento.
    pub fn poll(&mut self) {
        if let Some(finder) = &self.finder
            && let Ok(state) = finder.state.lock()
            && state.0 != self.found.0
        {
            self.found = state.clone();
            self.dirty = true;
        }
        while let Ok(u) = self.usage_rx.try_recv() {
            if let (Some(old), Some(new)) = (&self.usage.accounts, &u.accounts) {
                expire_live_usage(&mut self.live_usage, old, new);
            }
            self.usage = u;
        }
        while let Ok(list) = self.rx.try_recv() {
            self.costs = list.iter().filter_map(|s| Some((s.id.clone(), cost_text(s.cache.as_ref()?)))).collect();
            self.sessions = list;
            self.new_list = None;
            self.sessions_version += 1;
            self.dirty = true;
        }
        if self.expanded.is_none() && !self.sessions.is_empty() {
            let mut open = HashSet::new();
            for s in &self.sessions {
                if open.len() >= OPEN_GROUPS {
                    break;
                }
                open.insert(s.project.clone());
            }
            self.expanded = Some(open);
        }
    }

    /// Lo que hace el clic en una fila sin panel: `Open` si no hace falta confirmar; si hace falta, guarda
    /// la confirmación y devuelve `None`.
    pub fn request_open(&mut self, s: &Session, status: &Status, now: SystemTime) -> Option<SidebarAction> {
        if needs_confirm(now, s.last_activity, status) {
            self.confirm = Some(s.clone());
            None
        } else {
            Some(SidebarAction::Open(s.clone()))
        }
    }

    /// Todas las sesiones que conoce la barra (también las archivadas).
    pub fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// Alias de la sesión o, si no tiene, su título.
    pub fn title_of(&self, id: &str) -> Option<&str> {
        self.sessions.iter().find(|s| s.id == id).map(|s| shown_title(s, &self.aliases))
    }

    /// Guarda el texto de cada sesión. Devuelve si cambió algo, para no redibujar sin motivo.
    /// Uso del plan que trajo un chat de la cuenta `account` (`None`: la global de Claude Code). Devuelve `false` si
    /// aún no se conocen las cuentas y no se sabe cuál es la global.
    pub fn set_live_usage(&mut self, account: Option<u32>, limits: Vec<crate::usage::Limit>) -> bool {
        let number = account.or_else(|| self.usage.accounts.as_ref()?.iter().find(|a| a.active).map(|a| a.number));
        let Some(n) = number else { return false };
        self.live_usage.insert(n, limits);
        true
    }

    /// Cuenta de cswap de cada sesión con panel. Solo la usan las filas de una sesión parada por un error.
    pub fn set_pane_accounts(&mut self, by_session: HashMap<String, u32>) {
        if self.pane_accounts != by_session {
            self.pane_accounts = by_session;
        }
    }

    /// Entorno del panel de cada sesión abierta (`Pane.env`): la fila lleva su etiqueta («PROD»).
    pub fn set_mission(&mut self, session: &str, badge: Option<(String, bool)>) {
        match badge {
            Some(b) => self.missions.insert(session.to_string(), b),
            None => self.missions.remove(session),
        };
    }

    pub fn set_pane_envs(&mut self, by_session: HashMap<String, crate::envs::Tag>) {
        if self.pane_envs != by_session {
            self.pane_envs = by_session;
        }
    }

    /// Cuenta de cswap con que corre `session`: la de su panel o, si no la tiene, la global. `None` sin cswap.
    fn session_account(&self, session: &str) -> Option<u32> {
        self.pane_accounts.get(session).copied().or_else(|| self.usage.accounts.as_ref()?.iter().find(|a| a.active).map(|a| a.number))
    }

    /// Límites de la cuenta `account` (con lo que trajo un chat, como en `account_ui`); sin cswap, los de `~/.claude.json`.
    fn account_limits(&self, account: Option<u32>) -> Vec<crate::usage::Limit> {
        match account.and_then(|n| self.usage.accounts.as_ref()?.iter().find(|a| a.number == n)) {
            Some(a) => self.live_usage.get(&a.number).map_or_else(|| a.limits.clone(), |l| merge_limits(&a.limits, l)),
            None => self.usage.claude.as_ref().map(|u| u.limits.clone()).unwrap_or_default(),
        }
    }

    /// Texto de una sesión parada por un error de la API: «límite hasta 15:40 (cuenta 2)», «pide /login · cuenta 2».
    pub fn failure_text(&self, session: &str, detail: &str, now: SystemTime) -> String {
        let kind = crate::live::failure_kind(detail);
        let account = self.session_account(session);
        let reset = (kind == "rate_limit").then(|| limit_reset_at(&self.account_limits(account), now)).flatten().map(|t| when_short(now, t));
        failure_line(kind, account, reset.as_deref())
    }

    pub fn set_resources(&mut self, by_session: HashMap<String, String>) -> bool {
        let changed = self.resources != by_session;
        self.resources = by_session;
        changed
    }

    fn set_alias(&mut self, id: &str, alias: &str) {
        if let Some(store) = &self.store {
            store.set_alias(id, alias);
        }
        match alias.trim() {
            "" => self.aliases.remove(id),
            a => self.aliases.insert(id.to_string(), a.to_string()),
        };
        self.dirty = true;
    }

    fn set_archived(&mut self, id: &str, archived: bool) {
        if let Some(store) = &self.store {
            if archived { store.archive(id) } else { store.unarchive(id) }
        }
        if archived {
            self.archived.insert(id.to_string());
        } else {
            self.archived.remove(id);
        }
        self.dirty = true;
    }

    /// Pinta la barra. `open`: sesiones que ya tienen un panel en Arusty, con la del panel con foco primero.
    /// `focused`: sesión del panel con foco; su fila lleva la barra del color del agente.
    pub fn ui(&mut self, ui: &mut egui::Ui, open: &[String], focused: Option<&str>, live: &LiveStates, pal: &Palette, chrome: &crate::skins::Chrome) -> Option<SidebarAction> {
        self.poll();
        self.set_heights(chrome.row_h, chrome.header_h);
        self.chrome = *chrome;
        let c = self.chrome;
        for font in ui.style_mut().text_styles.values_mut() {
            font.family = egui::FontFamily::Monospace;
        }
        let retro = Some(c).filter(|c| c.skin == Skin::Retro);
        let pixel = Some(c).filter(|c| c.skin.is_pixel());
        // «Retro» y «Píxel» pintan con sus colores fijos también donde la barra usa la paleta del tema (cuentas, medidores).
        // Codex, en todas, con el color de `Chrome`, legible sobre el fondo de la barra.
        let codex = rgb(c.codex);
        let pal = &match c.skin {
            Skin::Retro => Palette { weak: rgb(c.weak), claude: rgb(c.accent), codex, ok: rgb(c.fg), wait: rgb(c.wait), alert: rgb(c.accent), ..*pal },
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => Palette { weak: rgb(c.weak), claude: rgb(c.accent), codex, ok: pix::GOOD, wait: rgb(c.wait), alert: pix::BAD, ..*pal },
            _ => Palette { codex, ..*pal },
        };
        if let Some(c) = retro.or(pixel) {
            fixed_visuals(ui.visuals_mut(), &c);
            // Debajo de todo lo demás: el pie no lleva fondo para no taparlas.
            let behind = ui.max_rect().expand2(egui::vec2(0.0, S1));
            if retro.is_some() {
                crate::skins::paint_scanlines(ui.painter(), behind);
            } else {
                crate::skins::paint_dots(c.skin, ui.ctx(), ui.painter(), behind);
            }
        }
        if self.open != open {
            self.open = open.to_vec();
            self.dirty = true;
        }
        // El estado de ~1.000 sesiones solo se recalcula si llegó un evento, cambió la lista o pasaron 30 s
        // (una sesión sin datos pasa a cerrada al cumplir 1 h sin actividad). Hacerlo en cada frame costaba 0,2 ms.
        let now_live = SystemTime::now();
        let bucket = now_live.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 30);
        let key = (live.version(), self.sessions_version, bucket);
        if key != self.status_key {
            self.status_key = key;
            self.status = self.sessions.iter().map(|s| (s.id.clone(), live.status(&s.id, s.last_activity, now_live))).collect();
            let now_ms = crate::live::now_ms();
            self.stuck = self.sessions.iter().filter_map(|s| Some((s.id.clone(), live.stuck(&s.id, now_ms)?))).collect();
            self.unseen = self.sessions.iter().filter(|s| live.is_unseen(&s.id)).map(|s| s.id.clone()).collect();
            let waiting: HashSet<String> =
                self.status.iter().filter(|(_, st)| matches!(st, Status::Waiting(_))).map(|(id, _)| id.clone()).collect();
            let active: HashSet<String> = self.status.iter().filter(|(_, st)| is_active(st)).map(|(id, _)| id.clone()).collect();
            if waiting != self.waiting || active != self.active {
                self.waiting = waiting;
                self.active = active;
                self.dirty = true;
            }
        }
        if c.skin == Skin::Clasico {
            self.classic_title_ui(ui, &c);
        }
        ui.add_space(S2);
        if let Some(c) = &retro {
            self.retro_title_ui(ui, c);
        }
        let mut action = self.usage_ui(ui, pal);
        match c.skin {
            // «Píxel»: un botón de borde grueso morado con sombra.
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
                let (slot, response) = pixel_slot(ui, PIXEL_BORDER * 2.0 + S2 * 2.0 + TEXT + S1, egui::Sense::click());
                let r = pixel_rect(slot);
                let face = if pix::flat() {
                    let fill = if response.hovered() { art::blend(pix::BUTTON, egui::Color32::WHITE, 0.1) } else { pix::BUTTON };
                    crate::skins::paint_pixel_box(ui.painter(), r, fill, pix::USER_BORDER, true);
                    r
                } else {
                    art::button_box(ui.painter(), r, pix::BUTTON, pix::USER_BORDER, &response, true)
                };
                let text = "+ NUEVA SESIÓN";
                let x = face.center().x - crate::pixel_font::width(text, PIXEL_PX) / 2.0;
                art::text_in(ui.painter(), face, x, text, egui::Color32::WHITE, (!pix::flat()).then(|| art::blend(pix::BUTTON, pix::INK, 0.75)));
                if response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Claude Code en uno de tus proyectos").clicked() {
                    self.new_menu = !self.new_menu;
                }
            }
            // «Clásico» la tiene en la línea de teclas del pie; «Terminal» y «Retro», arriba como un enlace de texto.
            Skin::Terminal | Skin::Retro => {
                ui.horizontal(|ui| {
                    ui.add_space(S2);
                    let (text, color) = if c.skin == Skin::Retro { ("[+] NUEVA SESIÓN", c.accent) } else { ("+ nueva sesión", c.fg) };
                    if link(ui, text.into(), color, "Claude Code en uno de tus proyectos").clicked() {
                        self.new_menu = !self.new_menu;
                    }
                });
            }
            Skin::Clasico => {}
        }
        if !self.new_menu {
            self.new_list = None;
        }
        // «Clásico» lo abre junto a su tecla del pie (`classic_footer_ui`).
        if self.new_menu && c.skin != Skin::Clasico {
            let margin = egui::Margin::symmetric(S2 as i8, 0);
            action = action.or(egui::Frame::NONE.inner_margin(margin).show(ui, |ui| self.new_menu_ui(ui)).inner);
        }
        let search = match c.skin {
            // «Píxel»: el campo dentro de una caja; el borde claro mientras tiene el foco.
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
                let id = ui.scope_id().with("buscar-pixel");
                let (slot, _) = pixel_slot(ui, PIXEL_BORDER * 2.0 + S1 * 2.0 + ui.spacing().interact_size.y, egui::Sense::hover());
                let r = pixel_rect(slot);
                let border = if ui.memory(|m| m.has_focus(id)) { pix::USER_BORDER } else { pix::tool_border() };
                let flat = pix::flat();
                if flat {
                    crate::skins::paint_pixel_box(ui.painter(), r, rgb(c.band_bg), border, true);
                }
                let mut lens = art::Canvas::default();
                art::boxed(&mut lens, r, if c.skin == Skin::Cosmic { pix::INK } else { rgb(c.band_bg) }, border, art::Level::Mid);
                art::icon(&mut lens, egui::pos2(r.left() + S2 + 11.0, r.center().y), art::LENS, pix::dim());
                let r = if flat {
                    r
                } else {
                    lens.paint(ui.painter());
                    r.with_min_x(r.left() + S2 + S3).translate(egui::vec2(0.0, 2.0))
                };
                let edit = egui::TextEdit::singleline(&mut self.query).id(id).frame(egui::Frame::NONE).hint_text("buscar… ^K").desired_width(f32::INFINITY);
                ui.put(r.shrink2(egui::vec2(PIXEL_BORDER + S2, PIXEL_BORDER + S1)), edit)
            }
            // Sin caja, como el prompt de una terminal: «buscar: » y el campo sin marco. «Retro»: `BUSCAR>` en ámbar
            // y una raya discontinua debajo.
            _ => {
                let (prompt, color) = if c.skin == Skin::Retro { ("BUSCAR>", c.accent) } else { ("buscar:", c.weak) };
                let edit = ui
                    .horizontal(|ui| {
                        ui.add_space(S2);
                        ui.label(RichText::new(prompt).color(rgb(color)));
                        ui.add(egui::TextEdit::singleline(&mut self.query).frame(egui::Frame::NONE).hint_text("^K").desired_width(f32::INFINITY))
                    })
                    .inner;
                if c.skin == Skin::Retro {
                    let x = ui.max_rect().shrink2(egui::vec2(S2, 0.0)).x_range();
                    let y = edit.rect.bottom() + S1 / 2.0;
                    let stroke = egui::Stroke::new(LINE, rgb(c.weak));
                    ui.painter().extend(egui::Shape::dashed_line(&[egui::pos2(x.min, y), egui::pos2(x.max, y)], stroke, S1, S1 / 2.0));
                }
                edit
            }
        };
        if std::mem::take(&mut self.focus_search) {
            search.request_focus();
        }
        if search.changed() {
            self.dirty = true;
            self.search_conversations();
        }
        if search.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.query.clear();
            self.dirty = true;
            search.surrender_focus();
        }
        ui.add_space(S1);

        let footer = egui::Panel::bottom("pie-barra")
            .show_separator_line(c.skin != Skin::Cosmic)
            .exact_size(if c.skin == Skin::Clasico { CLASSIC_FOOTER_H } else { TERMINAL_FOOTER_H })
            // «Retro» y «Píxel» sin fondo: dejan ver las líneas de barrido y los puntos.
            .frame(egui::Frame::NONE.fill(if matches!(c.skin, Skin::Retro | Skin::Pixel | Skin::PixelNew | Skin::Cosmic) { egui::Color32::TRANSPARENT } else { rgb(c.side_bg) }))
            .show(ui, |ui| self.footer_ui(ui));
        action = action.or(footer.inner);

        if self.choosing_projects {
            let margin = egui::Margin::symmetric(S2 as i8, 0);
            egui::Frame::NONE.inner_margin(margin).show(ui, |ui| self.projects_ui(ui));
            return action.or_else(|| self.confirm_ui(ui));
        }
        if self.dirty {
            let none = HashSet::new();
            let expanded = self.expanded.as_ref().unwrap_or(&none);
            self.items =
                build_items(&self.sessions, &self.archived, &self.query, expanded, &self.shown, &self.aliases, &self.status, self.archived_open, &self.open);
            let found = self.found_items();
            self.items.extend(found);
            self.items = with_tasks(std::mem::take(&mut self.items), &self.tasks, &self.query);
            self.offsets = offsets(&self.items, self.heights.0, self.heights.1);
            self.dirty = false;
        }
        let now = SystemTime::now();
        let items = std::mem::take(&mut self.items);
        let offsets = std::mem::take(&mut self.offsets);
        if items.is_empty() {
            let margin = egui::Margin::symmetric(S2 as i8, 0);
            let text = if self.sessions.is_empty() { "Leyendo sesiones…" } else { "Ninguna sesión coincide" };
            egui::Frame::NONE.inner_margin(margin).show(ui, |ui| ui.weak(text));
        }
        // Solo se maquetan los elementos visibles: con cientos de sesiones, pintar todos costaba ~3,5 ms por frame.
        egui::ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, vp| {
            ui.set_height(offsets[offsets.len() - 1]);
            let (top, x) = (ui.max_rect().top(), ui.max_rect().x_range());
            for i in visible(&offsets, vp.min.y, vp.max.y) {
                let rect = egui::Rect::from_x_y_ranges(x, top + offsets[i]..=top + offsets[i + 1]);
                // La sesión (o el nombre de la cabecera) da el id de la fila, no su posición: una fila nueva no mueve el `TextEdit` del renombrado.
                let salt = match &items[i] {
                    Item::Row(r) => self.sessions.get(*r).map(|s| s.id.clone()).unwrap_or_default(),
                    Item::Header(project, ..) => format!("proyecto:{project}"),
                    Item::Open(_) => "abiertas".into(),
                    Item::Archived(..) => "archivadas".into(),
                    Item::Found(_) => "encontradas".into(),
                    Item::Hit(k) => format!("encontrada:{}", self.hits.get(*k).map_or("", |h| h.session.as_str())),
                    Item::Task(k) => format!("tarea:{}", self.tasks.get(*k).map_or("", |t| t.key.as_str())),
                };
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(salt), |ui| match &items[i] {
                    Item::Open(n) => {
                        self.header_ui(ui, "Abiertas", *n, true, false);
                    }
                    Item::Header(project, n, open) => {
                        let response = self.header_ui(ui, project, *n, *open, true);
                        if response.clicked() {
                            let expanded = self.expanded.get_or_insert_with(HashSet::new);
                            if !expanded.remove(project) {
                                expanded.insert(project.clone());
                            }
                            self.dirty = true;
                        }
                        response.context_menu(|ui| {
                            if ui.button("Ocultar este proyecto").clicked() {
                                self.set_shown(project, false);
                                ui.close();
                            }
                            if ui.button(format!("Archivar las de más de {OLD_DAYS} días")).clicked() {
                                for id in older_than(&self.sessions, project, OLD_DAYS, SystemTime::now()) {
                                    self.set_archived(&id, true);
                                }
                                ui.close();
                            }
                            if self.task_groups.contains(project) && crate::actions::available(crate::actions::Action::NewTask) && ui.button("Nueva tarea en worktree…").clicked() {
                                action = Some(SidebarAction::NewTask(project.clone()));
                                ui.close();
                            }
                        });
                    }
                    Item::Archived(n, open) => {
                        if self.header_ui(ui, "Archivadas", *n, *open, false).on_hover_text("Clic derecho en una fila: Recuperar").clicked() {
                            self.archived_open = !self.archived_open;
                            self.dirty = true;
                        }
                    }
                    Item::Row(i) => {
                        let Some(s) = self.sessions.get(*i).cloned() else { return };
                        if let Some(a) = self.row_ui(ui, &s, self.open.contains(&s.id), focused == Some(s.id.as_str()), now, None) {
                            action = Some(a);
                        }
                    }
                    Item::Found(n) => {
                        let label = self.found_label();
                        self.header_ui(ui, &label, *n, true, false);
                    }
                    Item::Task(k) => {
                        let Some(row) = self.tasks.get(*k).cloned() else { return };
                        if let Some(a) = self.task_row_ui(ui, &row) {
                            action = Some(a);
                        }
                    }
                    Item::Hit(k) => {
                        let Some(hit) = self.hits.get(*k).cloned() else { return };
                        let Some(s) = self.sessions.iter().find(|s| s.id == hit.session).cloned() else { return };
                        if let Some(a) = self.row_ui(ui, &s, false, false, now, Some(&hit)) {
                            action = Some(a);
                        }
                    }
                });
            }
        });
        if !self.dirty {
            self.items = items;
            self.offsets = offsets;
        }
        // La cuenta atrás de la caché avanza aunque no llegue nada nuevo.
        if self.sessions.iter().any(|s| s.cache.as_ref().is_some_and(|c| c.remaining(now).is_some())) {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(30));
        }
        action.or_else(|| self.confirm_ui(ui))
    }

    /// Proyectos en el orden de su sesión más reciente.
    fn projects(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.sessions.iter().filter(|s| seen.insert(s.project.clone())).map(|s| s.project.clone()).collect()
    }

    /// Enseña u oculta un proyecto. Ocultar uno con todos visibles deja elegidos todos los demás.
    fn set_shown(&mut self, project: &str, shown: bool) {
        self.new_list = None;
        if !shown && self.shown.is_empty() {
            self.shown = self.projects().into_iter().filter(|p| p != project).collect();
            if let Some(store) = &self.store {
                self.shown.iter().for_each(|p| store.set_project_shown(p, true));
            }
        } else if shown {
            self.shown.insert(project.to_string());
        } else {
            self.shown.remove(project);
        }
        if let Some(store) = &self.store {
            store.set_project_shown(project, shown);
        }
        self.dirty = true;
    }

    fn projects_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Proyectos visibles");
            if ui.small_button("Todos").on_hover_text("Enseñar todos los proyectos").clicked() {
                self.shown.clear();
                self.new_list = None;
                if let Some(store) = &self.store {
                    store.clear_shown_projects();
                }
                self.dirty = true;
            }
        });
        ui.weak("Sin ninguno marcado se ven todos.");
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for project in self.projects() {
                let mut on = self.shown.contains(&project);
                let n = self.sessions.iter().filter(|s| s.project == project).count();
                if ui.checkbox(&mut on, format!("{project}  ({n})")).changed() {
                    self.set_shown(&project, on);
                }
            }
        });
    }

    /// Franja de título de «Clásico», como la de htop: `Arusty` a la izquierda y `n/m sesiones` (paneles con sesión sobre
    /// sesiones listadas) a la derecha.
    fn classic_title_ui(&self, ui: &mut egui::Ui, c: &Chrome) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), c.header_h), egui::Sense::hover());
        let font = egui::FontId::monospace(SMALL);
        let p = ui.painter();
        p.rect_filled(rect, 0.0, rgb(c.band_bg));
        p.text(egui::pos2(rect.min.x + S2, rect.center().y), egui::Align2::LEFT_CENTER, "Arusty", font.clone(), rgb(c.band_fg));
        let count = format!("{}/{} sesiones", self.open.len(), self.sessions.len());
        p.text(egui::pos2(rect.max.x - S2, rect.center().y), egui::Align2::RIGHT_CENTER, count, font, rgb(c.band_fg));
    }

    /// Cabecera de «Retro»: `ARUSTY//OS` en vídeo inverso, a la derecha `SESIONES n/m` (paneles con sesión sobre
    /// sesiones listadas) y una raya debajo.
    fn retro_title_ui(&self, ui: &mut egui::Ui, c: &Chrome) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), c.header_h), egui::Sense::hover());
        let font = egui::FontId::monospace(SMALL);
        let p = ui.painter();
        let name = p.layout_no_wrap("ARUSTY//OS".into(), font.clone(), rgb(c.band_fg));
        let at = egui::pos2(rect.min.x + S2 + S1, rect.center().y - name.size().y / 2.0);
        p.rect_filled(egui::Rect::from_min_size(at, name.size()).expand2(egui::vec2(S1, S1 / 2.0)), 0.0, rgb(c.band_bg));
        p.galley(at, name, rgb(c.band_fg));
        let count = format!("SESIONES {}/{}", self.open.len(), self.sessions.len());
        p.text(egui::pos2(rect.max.x - S2, rect.center().y), egui::Align2::RIGHT_CENTER, count, font, rgb(c.weak));
        let y = rect.bottom();
        p.hline(rect.x_range().shrink(S2), y, egui::Stroke::new(LINE, rgb(c.weak).gamma_multiply(crate::skins::RULE_DIM)));
    }

    /// Cuenta de `cswap` para las sesiones de Claude que abre Arusty; `None`, la global.
    pub fn default_account(&self) -> Option<u32> {
        self.default_account
    }

    /// Nombre corto de una cuenta de `cswap`, para la pestaña.
    pub fn account_short(&self, number: u32) -> Option<String> {
        let accounts = self.usage.accounts.as_ref()?;
        accounts.iter().find(|a| a.number == number).map(|a| a.short().to_string())
    }

    fn set_default_account(&mut self, account: Option<u32>) {
        self.default_account = account;
        if let Some(store) = &self.store {
            store.set_setting("account", &account.map_or_else(String::new, |n| n.to_string()));
        }
    }

    /// «Cuenta y uso»: con `cswap`, cada cuenta con sus límites y un menú para usarla; sin él, el uso de
    /// `~/.claude.json`. Después, Codex.
    fn usage_ui(&mut self, ui: &mut egui::Ui, pal: &Palette) -> Option<SidebarAction> {
        let UsageData { claude, codex, accounts } = self.usage.clone();
        let accounts = accounts.filter(|a| !a.is_empty());
        if claude.is_none() && codex.is_none() && accounts.is_none() {
            return None;
        }
        let now = SystemTime::now();
        let header = if self.usage_open { self.header_ui(ui, "Cuenta y uso", 0, true, false) } else { self.usage_line(ui, now, pal) };
        if header.clicked() {
            self.usage_open = !self.usage_open;
            if let Some(store) = &self.store {
                store.set_setting("usage_open", if self.usage_open { "1" } else { "0" });
            }
        }
        // Plegada, las estadísticas se abren con el clic derecho (o desde la paleta).
        let mut stats = false;
        header.context_menu(|ui| {
            stats = ui.button("Estadísticas de uso").clicked();
            if stats {
                ui.close();
            }
        });
        if stats {
            return Some(SidebarAction::Stats);
        }
        if !self.usage_open {
            return None;
        }
        // «Clásico» no deja margen a la barra (las franjas llegan a los bordes): las cuentas llevan el suyo.
        let margin = egui::Margin::symmetric(S2 as i8, 0);
        let action = egui::Frame::NONE
            .inner_margin(margin)
            .show(ui, |ui| {
                let mut action = None;
                match &accounts {
                    Some(list) => {
                        for a in list {
                            if let Some(act) = self.account_ui(ui, a, now, pal) {
                                action = Some(act);
                            }
                        }
                    }
                    None => {
                        if let Some(u) = &claude {
                            plan_ui(ui, Agent::Claude, u, now, pal);
                        }
                    }
                }
                if let Some(u) = &codex {
                    plan_ui(ui, Agent::Codex, u, now, pal);
                }
                if stats_link(ui, &self.chrome).clicked() {
                    action = Some(SidebarAction::Stats);
                }
                action
            })
            .inner;
        ui.separator();
        action
    }

    /// «Cuenta y uso» plegado: una línea de `Chrome::header_h` con la flecha, el nombre y dos barras (5 h y semanal)
    /// con su porcentaje. Entera responde al clic.
    fn usage_line(&self, ui: &mut egui::Ui, now: SystemTime, pal: &Palette) -> egui::Response {
        let account = self.usage.accounts.as_deref().filter(|a| !a.is_empty()).and_then(|list| {
            let for_new = list.iter().find(|a| self.default_account == Some(a.number));
            for_new.or_else(|| list.iter().find(|a| a.active)).or(list.first())
        });
        // El uso que trajo un chat de esa cuenta manda también en la línea plegada (como en `account_ui`).
        let merged = account.and_then(|a| Some(merge_limits(&a.limits, self.live_usage.get(&a.number)?)));
        let (name, limits): (&str, &[crate::usage::Limit]) = match (account, &self.usage.claude, &self.usage.codex) {
            (Some(a), _, _) => (a.short(), merged.as_deref().unwrap_or(&a.limits)),
            (None, Some(u), _) => ("Claude", &u.limits),
            (None, None, Some(u)) => ("Codex", &u.limits),
            (None, None, None) => ("", &[]),
        };
        let c = &self.chrome;
        let (five, week) = crate::usage::summary_limits(limits);
        let lines = [("5h", five), ("7d", week)];
        let response = match c.skin {
            Skin::Terminal => terminal_usage_line(ui, c, name, lines, now, pal),
            // Sin límites que medir, las demás skins enseñan la cuenta en una línea (como «Terminal»): sin ella, la zona del clic quedaría vacía.
            _ if five.is_none() && week.is_none() => account_line(ui, c, name),
            Skin::Retro => retro_usage_line(ui, c, lines, now),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => pixel_usage_line(ui, c, lines, now, pal),
            Skin::Clasico => classic_usage_line(ui, c, lines, now, pal),
        };
        let tip = resets_tooltip(&[five, week], now);
        if tip.is_empty() { response } else { response.on_hover_text(tip) }
    }

    /// Una cuenta de `cswap`: nombre con su menú, plan, marcas y límites.
    fn account_ui(&mut self, ui: &mut egui::Ui, a: &crate::accounts::Account, now: SystemTime, pal: &Palette) -> Option<SidebarAction> {
        let live;
        let a = match self.live_usage.get(&a.number) {
            Some(l) => {
                live = crate::accounts::Account { limits: merge_limits(&a.limits, l), stale: false, ..a.clone() };
                &live
            }
            None => a,
        };
        let mut action = None;
        let for_new = self.default_account == Some(a.number) || (self.default_account.is_none() && a.active);
        ui.horizontal(|ui| {
            let name = RichText::new(a.short()).color(pal.claude).strong();
            let menu = ui.menu_button(name, |ui| {
                let cwd = self.selected_cwd.clone().filter(|p| p.is_dir()).unwrap_or_else(home);
                if ui.button("Nueva sesión con esta cuenta").on_hover_text(format!("en {}", cwd.display())).clicked() {
                    action = Some(SidebarAction::New { cwd, agent: Agent::Claude, account: Some(a.number) });
                    ui.close();
                }
                if self.default_account == Some(a.number) {
                    if ui.button("Dejar de usarla en Arusty (volver a la global)").clicked() {
                        self.set_default_account(None);
                        ui.close();
                    }
                } else if ui.button("Usarla en las sesiones nuevas de Arusty").clicked() {
                    self.set_default_account(Some(a.number));
                    ui.close();
                }
                if !a.active
                    && ui.button("Hacerla la cuenta global").on_hover_text("cswap switch: cambia también VS Code y `claude` a secas").clicked()
                {
                    let (n, ctl) = (a.number, self.usage_ctl.clone());
                    std::thread::spawn(move || {
                        if let Err(e) = crate::accounts::switch_global(n) {
                            eprintln!("aviso: cswap switch {n} falló: {e}");
                        }
                        let _ = ctl.send(());
                    });
                    ui.close();
                }
            });
            menu.response.on_hover_text(format!("{}\nClic: nueva sesión, usarla en Arusty o hacerla global", a.email));
            if let Some(plan) = &a.plan {
                ui.weak(plan);
            }
            if a.active {
                ui.label(RichText::new("global").small()).on_hover_text("La cuenta de VS Code y de `claude` a secas");
            }
            if for_new {
                ui.label(RichText::new("nuevas").small().strong()).on_hover_text("Arusty abre con ella las sesiones nuevas y las reanudadas");
            }
            if a.stale {
                ui.weak("· dato viejo");
            }
        });
        if a.limits.iter().all(|l| expired(l, now)) {
            ui.label(RichText::new("Sin datos recientes").small().weak());
        } else {
            for l in &a.limits {
                limit_ui(ui, l, now, pal);
            }
        }
        ui.add_space(S1);
        action
    }

    /// Cabecera de un proyecto: flecha, nombre en mayúsculas pequeñas y, si `n > 0`, ese número en texto débil.
    /// Clic: plegar o desplegar. egui no tiene versalitas; mayúsculas en letra pequeña es la aproximación.
    /// En «Clásico» es una franja de `band_bg` con el nombre a la izquierda y la cuenta a la derecha («3», «2 activas»);
    /// `active`: ese número cuenta sesiones activas de un proyecto.
    fn header_ui(&self, ui: &mut egui::Ui, label: &str, n: usize, open: bool, active: bool) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), self.heights.1), egui::Sense::click());
        let c = &self.chrome;
        if c.skin.is_pixel() {
            pixel_header(ui.painter(), rect, c, label, n, open, active);
            return response;
        }
        if c.skin != Skin::Clasico {
            // «Terminal»: `── abiertas (3) ────`: sin franja, la flecha de plegado, el nombre y una línea hasta el borde.
            // Los rótulos fijos (`!active`) van en minúsculas; el nombre de un proyecto, como es.
            // «Retro»: `ABIERTAS [3]`, todo en mayúsculas; los rótulos fijos con el nombre en vídeo inverso, sin línea.
            let retro = c.skin == Skin::Retro;
            let (fg, weak) = (rgb(c.fg), rgb(c.weak));
            let p = ui.painter();
            arrow_in(p, egui::pos2(rect.min.x + S2, rect.center().y), open, weak);
            let name = match (retro, active) {
                (true, _) => label.to_uppercase(),
                (false, true) => label.to_string(),
                (false, false) => label.to_lowercase(),
            };
            let font = egui::FontId::monospace(TEXT);
            let count = match (n, retro, active) {
                (0, ..) => String::new(),
                (n, false, _) => format!(" ({n})"),
                (1, true, true) => " [1 ACTIVA]".into(),
                (n, true, true) => format!(" [{n} ACTIVAS]"),
                (n, true, false) => format!(" [{n}]"),
            };
            let count_color = if retro { weak } else { fg };
            let count_w = p.layout_no_wrap(count.clone(), font.clone(), fg).size().x;
            // El nombre se recorta con «…» para que queden el recuento y un tramo de línea (`S3`).
            let x = rect.min.x + S2 * 2.0;
            let inverted = retro && !active;
            let name_color = if inverted { rgb(c.band_fg) } else { fg };
            let max_width = (rect.max.x - S2 - S3 - count_w - x).max(0.0);
            let galley = cut_to_width(p, name, font.clone(), name_color, max_width);
            let name_end = x + galley.size().x;
            let at = egui::pos2(x, rect.center().y - galley.size().y / 2.0);
            if inverted {
                p.rect_filled(egui::Rect::from_min_size(at, galley.size()).expand2(egui::vec2(S1, 0.0)), 0.0, rgb(c.band_bg));
            }
            p.galley(at, galley, name_color);
            let end = p.text(egui::pos2(name_end + if inverted { S1 } else { 0.0 }, rect.center().y), egui::Align2::LEFT_CENTER, count, font, count_color);
            let line = [egui::pos2(end.max.x + S1, rect.center().y), egui::pos2(rect.max.x - S2, rect.center().y)];
            if !retro && line[0].x < line[1].x {
                p.line_segment(line, egui::Stroke::new(LINE, weak));
            }
            return response;
        }
        let (bg, fg) = (rgb(c.band_bg), rgb(c.band_fg));
        let p = ui.painter();
        p.rect_filled(rect, 0.0, bg);
        arrow_in(p, egui::pos2(rect.min.x + S2, rect.center().y), open, fg);
        let font = egui::FontId::monospace(TEXT);
        let count = match (n, active) {
            (0, _) => String::new(),
            (1, true) => "1 activa".into(),
            (n, true) => format!("{n} activas"),
            (n, false) => n.to_string(),
        };
        // El nombre se recorta con «…» para dejar sitio al recuento (y `S2` entre los dos).
        let count_w = p.layout_no_wrap(count.clone(), font.clone(), fg).size().x;
        let x = rect.min.x + S2 * 2.0;
        let galley = cut_to_width(p, label.to_string(), font.clone(), fg, (rect.max.x - S2 * 2.0 - count_w - x).max(0.0));
        p.galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
        p.text(egui::pos2(rect.max.x - S2, rect.center().y), egui::Align2::RIGHT_CENTER, count, font, fg);
        response
    }

    /// Fila de sesión de dos líneas: punto de estado, título y tiempo; debajo, el estado y la caché en texto.
    /// `focused`: la sesión del panel con foco; lleva una barra del color del agente a la izquierda.
    /// Escribe `text` en el buscador y lo busca (depuración: `ARUSTY_BUSCAR_SESIONES`).
    pub fn set_query(&mut self, text: String) {
        self.query = text;
        self.dirty = true;
        self.search_conversations();
    }

    /// Busca lo escrito en las conversaciones si tiene `MIN_CHARS` o más; la primera vez arranca el hilo.
    fn search_conversations(&mut self) {
        let q = self.query.trim();
        if q.chars().count() < crate::global_search::MIN_CHARS {
            return;
        }
        let wake = self.wake.clone();
        self.finder.get_or_insert_with(|| crate::global_search::Searcher::spawn(wake)).search(q);
    }

    /// Cabecera y filas de lo encontrado en las conversaciones, tras las sesiones. Mientras se busca otra cosa se
    /// quedan los resultados anteriores: la lista no parpadea con cada tecla.
    fn found_items(&mut self) -> Vec<Item> {
        use crate::global_search::{MIN_CHARS, State};
        if self.finder.is_none() || self.query.trim().chars().count() < MIN_CHARS {
            return vec![];
        }
        if let State::Ready { hits, .. } = &self.found.1 {
            self.hits = hits.iter().filter(|h| self.sessions.iter().any(|s| s.id == h.session)).cloned().collect();
        }
        std::iter::once(Item::Found(self.hits.len())).chain((0..self.hits.len()).map(Item::Hit)).collect()
    }

    fn found_label(&self) -> String {
        use crate::global_search::State;
        match &self.found.1 {
            State::Indexing(done, total) => format!("Indexando conversaciones… {done}/{total}"),
            State::Failed(e) => format!("Búsqueda: {e}"),
            State::Ready { query, .. } if query == self.query.trim() && self.hits.is_empty() => "Nada en las conversaciones".into(),
            State::Ready { query, .. } if query == self.query.trim() => "En las conversaciones".into(),
            _ => "Buscando en las conversaciones…".into(),
        }
    }

    /// Fila de una sesión. Con `hit` (búsqueda global), la segunda línea es el fragmento que coincide y el clic abre
    /// la conversación en ese mensaje.
    fn row_ui(&mut self, ui: &mut egui::Ui, s: &Session, open: bool, focused: bool, now: SystemTime, hit: Option<&crate::global_search::Hit>) -> Option<SidebarAction> {
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(egui::vec2(width, self.heights.0), egui::Sense::click());
        // `response.hovered()` se apaga cuando el ratón pasa al botón de la propia fila, y el botón desaparecía
        // antes de recibir el clic. El rectángulo sigue conteniendo el puntero.
        let pointer_in = ui.rect_contains_pointer(rect);
        let archived = self.archived.contains(&s.id);
        let c = self.chrome;
        let retro = c.skin == Skin::Retro;
        let pixel = c.skin.is_pixel();
        // «Píxel»: la fila es una caja de borde grueso con sombra; el contenido va dentro de ella.
        // Bajo el ratón se levanta un píxel.
        let body = if pixel { pixel_rect(rect).translate(egui::vec2(0.0, if pointer_in && !pix::flat() { -art::P } else { 0.0 })) } else { rect };
        if pixel {
            let asks = matches!(self.status.get(&s.id), Some(Status::Waiting(WaitReason::Permission(_) | WaitReason::Failed(_))));
            let border = match (focused, pointer_in || open) {
                (true, _) => pix::USER_BORDER,
                _ if asks && !pix::flat() => art::blend(pix::tool_border(), pix::AMBER, 0.6),
                (_, true) => pix::INPUT_BORDER,
                _ => pix::tool_border(),
            };
            crate::skins::paint_pixel_box(ui.painter(), body, rgb(if focused { c.focus_bg } else { c.band_bg }), border, true);
        } else {
            // Vídeo inverso: la fila con foco lleva `focus_bg` entera; la abierta o con el ratón encima, una parte.
            if focused {
                ui.painter().rect_filled(rect, 0.0, rgb(c.focus_bg));
                // «Terminal» marca el foco con una raya de acento a la izquierda, como el `▌` del boceto; «Retro», ámbar.
                if c.skin != Skin::Clasico {
                    ui.painter().rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(FOCUS_BAR, rect.height())), 0.0, rgb(c.accent));
                }
            } else if pointer_in || open {
                ui.painter().rect_filled(rect, 0.0, rgb(c.focus_bg).gamma_multiply(crate::skins::HOVER_DIM));
            }
        }
        // Primera línea: `FIRST_LINE_H` (20 px) desde arriba; la segunda, el resto. Las dos con margen de `S1 / 2`.
        let (left, right, inner) = if pixel {
            (body.min.x + PIXEL_BORDER + S2, body.max.x - PIXEL_BORDER - S2, body.shrink2(egui::vec2(0.0, PIXEL_BORDER + S1)))
        } else {
            (rect.min.x + S2 * 3.0, rect.max.x - S1 / 2.0, rect.shrink2(egui::vec2(0.0, S1 / 2.0)))
        };
        let mut first = egui::Rect::from_min_max(egui::pos2(left, inner.min.y), egui::pos2(right, inner.min.y + FIRST_LINE_H));
        let mut second = egui::Rect::from_min_max(egui::pos2(first.min.x, first.max.y), egui::pos2(first.max.x, inner.max.y));
        // Punto de estado (las fuentes de egui no traen ✻ ni ◎): corriendo, relleno del color del agente que late;
        // esperando, ámbar; cerrada, círculo hueco; sin datos, relleno del color del agente como antes.
        let status = self.status.get(&s.id).cloned().unwrap_or(Status::NoData);
        let dot = egui::pos2(rect.min.x + S3, first.center().y);
        let unseen = self.unseen.contains(&s.id);
        // «Clásico» pinta los puntos con los colores de estado de su `Chrome`; ● y ○ dibujados, no letras.
        let (running, waiting, closed, no_data) = (rgb(c.run), rgb(c.wait), rgb(c.closed), rgb(c.accent));
        if retro {
            // «Retro»: en vez del punto, la etiqueta `[RUN]`; el título y la segunda línea empiezan después de ella.
            let color = match &status {
                Status::Waiting(_) => rgb(c.wait),
                Status::Running { .. } => rgb(c.run),
                Status::Closed | Status::NoData => rgb(c.weak),
            };
            // «Sin ver»: la etiqueta en vídeo inverso (fondo del color del estado, letra del de la barra).
            let (pos, font) = (egui::pos2(rect.min.x + S2, first.center().y), egui::FontId::monospace(SMALL));
            let tag = if unseen {
                let galley = ui.painter().layout_no_wrap(retro_tag(&status).to_string(), font, rgb(c.side_bg));
                let r = egui::Align2::LEFT_CENTER.anchor_size(pos, galley.size());
                ui.painter().rect_filled(r.expand(LINE), 0.0, color);
                ui.painter().galley(r.min, galley, rgb(c.side_bg));
                r
            } else {
                ui.painter().text(pos, egui::Align2::LEFT_CENTER, retro_tag(&status), font, color)
            };
            first.min.x = tag.max.x + S1;
            second.min.x = first.min.x;
        } else if pixel && pix::flat() {
            // «Píxel»: un cuadrado del color del estado delante del título; el título y la segunda línea empiezan después.
            let square = egui::Rect::from_min_size(egui::pos2(first.min.x, first.center().y - S2 / 2.0), egui::Vec2::splat(S2));
            let color = match &status {
                Status::Running { .. } => {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                    running.gamma_multiply(crate::themes::pulse(ui.input(|i| i.time)))
                }
                Status::Waiting(_) => waiting,
                Status::Closed => closed,
                Status::NoData => no_data,
            };
            ui.painter().rect_filled(square, 0.0, color);
            // «Sin ver»: un marco claro alrededor del cuadrado, el borde de las cajas con foco.
            if unseen {
                ui.painter().rect_stroke(square.expand(S1 / 2.0), 0.0, egui::Stroke::new(LINE, pix::USER_BORDER), egui::StrokeKind::Outside);
            }
            first.min.x = square.max.x + S1;
            second.min.x = first.min.x;
        } else if pixel {
            // «Píxel New» y «Cosmic»: el muñeco en miniatura del color del agente, que hace lo que hace la sesión; los textos empiezan después.
            use crate::mascot::{MINI, Mini, mini};
            let what = match &status {
                Status::Running { .. } => {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                    Mini::Walks { step: (ui.input(|i| i.time) * 2.0) as i64 % 2 == 1 }
                }
                Status::Waiting(WaitReason::YourTurn) => Mini::Ready,
                Status::Waiting(_) => Mini::Asks,
                Status::Closed => Mini::Sleeps,
                Status::NoData => Mini::Still,
            };
            let mut art = art::Canvas::default();
            mini(&mut art, egui::pos2(first.min.x, body.center().y - MINI.y / 2.0 - 2.0), rgb(if s.agent == Agent::Codex { c.codex } else { c.accent }), what);
            // «Sin ver»: una raya clara en el borde de la izquierda.
            if unseen {
                art.rect(body.min.x.round() + 2.0, body.min.y.round() + 4.0, 4.0, body.height().round() - 8.0, pix::USER_BORDER);
            }
            // El contexto usado, en una barra fina al pie.
            if let Some(tokens) = s.cache.as_ref().map(|c| c.context).filter(|&t| t > 0) {
                let at = egui::pos2(first.min.x + MINI.x + S1, body.max.y - S2 - 2.0);
                let cells = ((right - at.x - art::P) / 8.0).max(4.0) as usize;
                art::bar(&mut art, at, egui::vec2(right - at.x, 6.0), cells, tokens as f32 / crate::app::CONTEXT_MAX as f32, art::context_color(tokens));
                second.max.y -= S1;
            }
            art.paint(ui.painter());
            first.min.x += MINI.x + S1;
            second.min.x = first.min.x;
        } else {
            match &status {
                Status::Running { .. } => {
                    let pulse = crate::themes::pulse(ui.input(|i| i.time));
                    ui.painter().circle_filled(dot, DOT, running.gamma_multiply(pulse));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                }
                Status::Waiting(_) => {
                    ui.painter().circle_filled(dot, DOT, waiting);
                }
                Status::Closed => {
                    ui.painter().circle_stroke(dot, DOT - LINE / 2.0, egui::Stroke::new(LINE * 1.2, closed));
                }
                Status::NoData => {
                    ui.painter().circle_filled(dot, DOT, no_data);
                }
            }
            // «Sin ver»: un anillo alrededor del punto, en el color de espera.
            if unseen {
                ui.painter().circle_stroke(dot, UNSEEN_RING, egui::Stroke::new(LINE, waiting));
            }
        }
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(first).layout(egui::Layout::right_to_left(egui::Align::Center)));
        if let Some((_, text)) = self.renaming.as_mut().filter(|(id, _)| *id == s.id) {
            let edit = row.add(egui::TextEdit::singleline(text).hint_text(&s.title).desired_width(f32::INFINITY));
            if std::mem::take(&mut self.rename_focus) {
                edit.request_focus();
            }
            // Enter guarda; Esc o un clic fuera cancelan. Un alias igual al título no se guarda.
            if edit.lost_focus() {
                let enter = row.input(|i| i.key_pressed(egui::Key::Enter));
                let (id, text) = self.renaming.take().unwrap_or_default();
                if enter {
                    self.set_alias(&id, if text.trim() == s.title { "" } else { &text });
                }
            }
            return None;
        }
        let mut archive_clicked = false;
        if pointer_in {
            archive_clicked = row.small_button(if archived { "Recuperar" } else { "Archivar" }).clicked();
        } else if !retro {
            row.label(RichText::new(ago(now, s.last_activity)).color(rgb(c.weak)));
        }
        // Entorno con el que arrancó el panel de la sesión, a la derecha del título, con el estilo de la skin.
        if let Some(tag) = self.pane_envs.get(&s.id) {
            row.add_space(S1);
            row.add(egui::Label::new(crate::skins::env_job(&c, std::slice::from_ref(tag), false, SMALL)).selectable(false));
        }
        row.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let title = RichText::new(shown_title(s, &self.aliases));
            // «Retro»: el título va en verde (el foco lo marca la raya ámbar) y las cerradas, atenuadas.
            let title = title.color(rgb(if focused && !retro {
                c.focus_fg
            } else if archived || (retro && status == Status::Closed) {
                c.weak
            } else {
                c.fg
            }));
            ui.add(egui::Label::new(title).truncate().selectable(false));
        });
        // Segunda línea: el estado en su color y, si la caché sigue viva, «caché N min»; después RAM y CPU del panel.
        let (text, tone) = match &status {
            Status::Waiting(WaitReason::Failed(d)) => (self.failure_text(&s.id, d, now), Tone::Wait),
            _ => second_line(&status, self.stuck.get(&s.id).map(String::as_str)),
        };
        // Con una misión, su estado dice más que el de la sesión, que entre dos turnos parece «tu turno».
        let (text, tone) = match self.missions.get(&s.id) {
            Some((text, waits)) => (text.clone(), if *waits { Tone::Wait } else { Tone::Agent }),
            None => (text, tone),
        };
        let cost = self.costs.get(&s.id);
        let your_turn = status == Status::Waiting(WaitReason::YourTurn);
        let cache = cache_line(s.cache.as_ref().and_then(|c| c.remaining(now)), cost.and_then(|c| c.rewrite.as_deref()), your_turn);
        let ctx = cost.and_then(|c| c.ctx.clone());
        let rewrite = cost.and_then(|c| c.rewrite.as_deref()).map_or_else(String::new, |r| format!(" ({r})"));
        let usage = self.resources.get(&s.id);
        if let Some(hit) = hit {
            let font = egui::TextStyle::Small.resolve(ui.style());
            let mut job = egui::text::LayoutJob::default();
            for (text, matched) in crate::global_search::spans(&hit.snippet) {
                let color = rgb(if matched { c.fg } else { c.weak });
                let underline = if matched { egui::Stroke::new(LINE, color) } else { egui::Stroke::NONE };
                job.append(text, 0.0, egui::TextFormat { font_id: font.clone(), color, underline, ..Default::default() });
            }
            let mut line = ui.new_child(egui::UiBuilder::new().max_rect(second).layout(egui::Layout::left_to_right(egui::Align::Center)));
            line.add(egui::Label::new(job).truncate().selectable(false));
        } else if retro || !text.is_empty() || cache.is_some() || ctx.is_some() || usage.is_some() {
            let font = egui::TextStyle::Small.resolve(ui.style());
            let color = match tone {
                Tone::Agent => rgb(c.run),
                Tone::Wait => rgb(c.wait),
                Tone::Weak => rgb(c.weak),
            };
            let weak = rgb(c.weak);
            let mut job = egui::text::LayoutJob::default();
            job.append(&text, 0.0, egui::TextFormat::simple(font.clone(), color));
            // La caché a punto de caducar y los costes van en el color de espera de la skin; lo demás, atenuado.
            let warn = rgb(c.wait);
            if let Some((cache, after)) = &cache {
                let sep = if text.is_empty() { "" } else { " · " };
                job.append(&format!("{sep}{cache}"), 0.0, egui::TextFormat::simple(font.clone(), if after.is_some() { warn } else { weak }));
            }
            // «Retro» pone la hora en esta línea, no a la derecha del título, antes de RAM y CPU: al recortar, se pierden estos primero.
            if retro {
                let sep = if job.text.is_empty() { "" } else { " · " };
                job.append(&format!("{sep}{}", ago(now, s.last_activity)), 0.0, egui::TextFormat::simple(font.clone(), weak));
            }
            if let Some(usage) = usage {
                let sep = if job.text.is_empty() { "" } else { " · " };
                job.append(&format!("{sep}{usage}"), 0.0, egui::TextFormat::simple(font.clone(), weak));
            }
            // Los costes van al final: si la línea no cabe, se recortan ellos antes que el estado, la caché o RAM y CPU.
            for cost in [ctx, cache.and_then(|(_, after)| after)].into_iter().flatten() {
                let sep = if job.text.is_empty() { "" } else { " · " };
                job.append(&format!("{sep}{cost}"), 0.0, egui::TextFormat::simple(font.clone(), warn));
            }
            let mut line = ui.new_child(egui::UiBuilder::new().max_rect(second).layout(egui::Layout::left_to_right(egui::Align::Center)));
            line.add(egui::Label::new(job).truncate().selectable(false));
        }
        let mut action = None;
        if archive_clicked {
            self.set_archived(&s.id, !archived);
        } else if response.clicked() && let Some(hit) = hit {
            action = Some(SidebarAction::Found { session: s.id.clone(), item: hit.item });
        } else if response.clicked() {
            self.selected_cwd = Some(s.cwd.clone());
            action = if open { Some(SidebarAction::Open(s.clone())) } else { self.request_open(s, &status, now) };
        }
        // El tooltip solo se construye al pasar el ratón.
        let tooltip = |ui: &mut egui::Ui| {
            ui.set_max_width(TOOLTIP_W);
            let cache_line = s.cache.as_ref().map_or_else(String::new, |c| match c.remaining(now) {
                Some(left) => format!(
                    "\nCaché de prompts: quedan {} min. Si reanudas antes, Claude no vuelve a procesar los ~{} tokens del contexto.",
                    left.as_secs().div_ceil(60),
                    tokens(c.context)
                ),
                None => format!(
                    "\nCaché caducada ({}): reanudarla reescribe ~{} tokens{rewrite}",
                    ago(now, c.last_request + c.ttl),
                    tokens(c.context)
                ),
            });
            ui.add(egui::Label::new(format!("{}\n{}{cache_line}", s.title, s.cwd.display())).wrap());
            if let Some(p) = &s.preview {
                ui.separator();
                ui.weak("Último mensaje:");
                ui.add(egui::Label::new(p).wrap());
            }
        };
        response.on_hover_ui(tooltip).context_menu(|ui| {
            // Parada por el límite o por `/login`: seguir la misma sesión con otra cuenta de cswap.
            let accounts = self.usage.accounts.clone().unwrap_or_default();
            if matches!(status, Status::Waiting(WaitReason::Failed(_))) && s.agent == Agent::Claude && accounts.len() > 1 {
                let current = self.session_account(&s.id);
                ui.menu_button("Seguir con la cuenta", |ui| {
                    for a in accounts.iter().filter(|a| Some(a.number) != current) {
                        if ui.button(format!("{} · {}", a.name(), a.plan.as_deref().unwrap_or(""))).clicked() {
                            action = Some(SidebarAction::Continue(s.clone(), a.number));
                            ui.close();
                        }
                    }
                });
            }
            if ui.button("Renombrar…").clicked() {
                let text = self.aliases.get(&s.id).cloned().unwrap_or_else(|| s.title.clone());
                self.renaming = Some((s.id.clone(), text));
                self.rename_focus = true;
                ui.close();
            }
            if ui.button(if archived { "Recuperar" } else { "Archivar" }).clicked() {
                self.set_archived(&s.id, !archived);
                ui.close();
            }
            if ui.button("Copiar id").clicked() {
                ui.ctx().copy_text(s.id.clone());
                ui.close();
            }
            let accounts = self.usage.accounts.clone().unwrap_or_default();
            if s.agent == Agent::Claude && accounts.len() > 1 {
                ui.menu_button("Abrir con la cuenta", |ui| {
                    for a in &accounts {
                        if ui.button(format!("{} · {}", a.name(), a.plan.as_deref().unwrap_or(""))).clicked() {
                            action = Some(SidebarAction::OpenAs(s.clone(), a.number));
                            ui.close();
                        }
                    }
                });
            }
            if ui.button("Abrir en un panel dividido").clicked() {
                action = Some(SidebarAction::OpenSplit(s.clone()));
                ui.close();
            }
            if s.agent == Agent::Claude && ui.button("Bifurcar en un panel nuevo").clicked() {
                action = Some(SidebarAction::Fork(s.clone()));
                ui.close();
            }
            if s.agent == Agent::Claude
                && ui.button("Usar o quitar como sesión base").on_hover_text("El relevo parte de una copia de la sesión base de la carpeta mientras su caché siga viva").clicked()
            {
                action = Some(SidebarAction::Base(s.clone()));
                ui.close();
            }
            if ui.button("Mapa de agentes").clicked() {
                action = Some(SidebarAction::AgentMap(s.clone()));
                ui.close();
            }
            if s.agent == Agent::Claude && ui.button("Ver cambios").clicked() {
                action = Some(SidebarAction::Changes(s.clone()));
                ui.close();
            }
            if ui.button("Conversación").clicked() {
                action = Some(SidebarAction::Conversation(s.clone()));
                ui.close();
            }
        });
        action
    }

    /// Fila de una tarea en worktree, con la forma de la fila de sesión de cada skin: un cuadrado hueco (en «Retro», su
    /// etiqueta) del color de su estado, la rama y debajo el estado. Clic: su tarjeta; menú: sus acciones.
    fn task_row_ui(&mut self, ui: &mut egui::Ui, t: &crate::task_view::TaskRow) -> Option<SidebarAction> {
        use crate::task_view::TaskOp;
        let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), self.heights.0), egui::Sense::click());
        let pointer_in = ui.rect_contains_pointer(rect);
        let c = self.chrome;
        let pixel = c.skin.is_pixel();
        let body = if pixel { pixel_rect(rect) } else { rect };
        if pixel {
            let border = if pointer_in { pix::INPUT_BORDER } else { pix::tool_border() };
            crate::skins::paint_pixel_box(ui.painter(), body, rgb(c.band_bg), border, true);
        } else if pointer_in {
            ui.painter().rect_filled(rect, 0.0, rgb(c.focus_bg).gamma_multiply(crate::skins::HOVER_DIM));
        }
        let (left, right, inner) = if pixel {
            (body.min.x + PIXEL_BORDER + S2, body.max.x - PIXEL_BORDER - S2, body.shrink2(egui::vec2(0.0, PIXEL_BORDER + S1)))
        } else {
            (rect.min.x + S2 * 3.0, rect.max.x - S1 / 2.0, rect.shrink2(egui::vec2(0.0, S1 / 2.0)))
        };
        let mut first = egui::Rect::from_min_max(egui::pos2(left, inner.min.y), egui::pos2(right, inner.min.y + FIRST_LINE_H));
        let mut second = egui::Rect::from_min_max(egui::pos2(first.min.x, first.max.y), egui::pos2(first.max.x, inner.max.y));
        let tone = match t.tone {
            Tone::Agent => rgb(c.run),
            Tone::Wait => rgb(c.wait),
            Tone::Weak => rgb(c.weak),
        };
        // Con una orden en marcha, la marca late como el punto de una sesión que corre.
        let mark = if t.busy {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            tone.gamma_multiply(crate::themes::pulse(ui.input(|i| i.time)))
        } else {
            tone
        };
        if c.skin == Skin::Retro {
            let pos = egui::pos2(rect.min.x + S2, first.center().y);
            let tag = ui.painter().text(pos, egui::Align2::LEFT_CENTER, t.tag, egui::FontId::monospace(SMALL), mark);
            first.min.x = tag.max.x + S1;
        } else {
            let center = if pixel { egui::pos2(first.min.x + S2 / 2.0, first.center().y) } else { egui::pos2(rect.min.x + S3, first.center().y) };
            let square = egui::Rect::from_center_size(center, egui::Vec2::splat(DOT * 2.0));
            ui.painter().rect_stroke(square, 0.0, egui::Stroke::new(LINE * 2.0, mark), egui::StrokeKind::Inside);
            if pixel {
                first.min.x = square.max.x + S1;
            }
        }
        second.min.x = first.min.x;
        let name = if c.skin == Skin::Retro { t.name.to_uppercase() } else { t.name.clone() };
        let mut line = ui.new_child(egui::UiBuilder::new().max_rect(first).layout(egui::Layout::left_to_right(egui::Align::Center)));
        line.add(egui::Label::new(RichText::new(name).color(rgb(c.fg))).truncate().selectable(false));
        let mut line = ui.new_child(egui::UiBuilder::new().max_rect(second).layout(egui::Layout::left_to_right(egui::Align::Center)));
        line.add(egui::Label::new(RichText::new(&t.text).small().color(tone)).truncate().selectable(false));
        let mut action = response.clicked().then(|| SidebarAction::Task(t.key.clone(), TaskOp::Card));
        response.on_hover_text("Tarea en worktree: clic para su tarjeta, clic derecho para sus acciones").context_menu(|ui| {
            for (label, op) in [
                ("Abrir la tarjeta", TaskOp::Card),
                ("Ir al chat", TaskOp::Chat),
                ("Ver diff", TaskOp::Diff),
                ("Comprobar", TaskOp::Check),
                ("Fusionar…", TaskOp::Merge),
                ("Archivar…", TaskOp::Archive),
            ] {
                if ui.button(label).clicked() {
                    action = Some(SidebarAction::Task(t.key.clone(), op));
                    ui.close();
                }
            }
        });
        action
    }

    fn new_menu_ui(&mut self, ui: &mut egui::Ui) -> Option<SidebarAction> {
        let mut action = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.new_codex, false, "Chat con Claude");
                if crate::actions::codex_available() {
                    ui.selectable_value(&mut self.new_codex, true, "Chat con Codex");
                }
            });
            ui.weak("En:");
            let (codex, account) = (self.new_codex, self.default_account);
            let new = |cwd: PathBuf| if codex { SidebarAction::NewCodexChat { cwd } } else { SidebarAction::New { cwd, agent: Agent::Claude, account } };
            if self.new_list.as_ref().is_none_or(|(q, _)| *q != self.folder) {
                self.new_list = Some((self.folder.clone(), new_folders(&self.sessions, &self.shown, &self.folder, Path::is_dir)));
            }
            let list = self.new_list.as_ref().map_or(&[][..], |l| &l.1);
            let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
            egui::ScrollArea::vertical().id_salt("carpetas-nueva").max_height(NEW_ROWS * row).show(ui, |ui| {
                for (project, cwd) in list {
                    if ui.button(project).on_hover_text(cwd.display().to_string()).clicked() {
                        action = Some(new(cwd.clone()));
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.folder).hint_text("Busca o escribe una ruta…").desired_width(FOLDER_W));
                let dir = expand_home(&self.folder);
                if ui.add_enabled(dir.is_dir(), egui::Button::new("Abrir")).clicked() {
                    action = Some(new(dir));
                }
            });
        });
        if action.is_some() {
            self.new_menu = false;
            self.folder.clear();
        }
        action
    }

    fn footer_ui(&mut self, ui: &mut egui::Ui) -> Option<SidebarAction> {
        let cwd = self.selected_cwd.clone().filter(|p| p.is_dir()).unwrap_or_else(home);
        let c = self.chrome;
        if c.skin == Skin::Clasico { self.classic_footer_ui(ui, &c, &cwd) } else { self.terminal_footer_ui(ui, &c, &cwd) }
    }

    /// La acción de un lanzador del pie: Claude con la cuenta de las sesiones nuevas, Codex con la suya y `None`, fish.
    fn launch(&self, agent: Option<Agent>, cwd: &Path) -> SidebarAction {
        let cwd = cwd.to_path_buf();
        match agent {
            Some(Agent::Claude) => SidebarAction::New { cwd, agent: Agent::Claude, account: self.default_account },
            Some(agent) => SidebarAction::New { cwd, agent, account: None },
            None => SidebarAction::Shell { cwd },
        }
    }

    /// `Proyectos (todos 38)` o `Proyectos (3/38)`.
    fn projects_label(&self) -> String {
        let total = self.projects().len();
        if self.shown.is_empty() { format!("Proyectos (todos {total})") } else { format!("Proyectos ({}/{total})", self.shown.len()) }
    }

    /// Pie de «Terminal»: `[claude] [codex] [fish]  3/38` en una línea; `3/38` abre «Proyectos visibles».
    /// «Retro»: `CLAUDE CODEX FISH  3/38`. «Píxel»: lo mismo, cada cosa en una caja pequeña.
    fn terminal_footer_ui(&mut self, ui: &mut egui::Ui, c: &Chrome, cwd: &Path) -> Option<SidebarAction> {
        let mut action = None;
        ui.add_space(S1);
        let hint = format!("en {}", cwd.display());
        let pixel = c.skin.is_pixel();
        // Un lanzador o el recuento: texto clicable, o una caja en «Píxel».
        let item = |ui: &mut egui::Ui, text: String, color: Rgb, hint: &str| if pixel { pixel_chip(ui, text, color, hint) } else { link(ui, text, color, hint) };
        ui.horizontal(|ui| {
            ui.add_space(S2);
            if pixel {
                ui.spacing_mut().item_spacing.x = S1;
            }
            for (name, agent) in launchers() {
                let label = if c.skin == Skin::Terminal { format!("[{}]", name.to_lowercase()) } else { name.to_uppercase() };
                if item(ui, label, launcher_color(c, agent), &hint).clicked() {
                    action = Some(self.launch(agent, cwd));
                }
            }
            let total = self.projects().len();
            let shown = if self.shown.is_empty() { total } else { self.shown.len() };
            let color = if self.choosing_projects { c.accent } else { c.weak };
            if item(ui, format!("{shown}/{total}"), color, &self.projects_label()).clicked() {
                self.choosing_projects = !self.choosing_projects;
            }
        });
        action
    }

    /// Pie de «Clásico»: los botones y «Proyectos» como texto clicable y debajo la línea de teclas de htop.
    fn classic_footer_ui(&mut self, ui: &mut egui::Ui, c: &Chrome, cwd: &Path) -> Option<SidebarAction> {
        let mut action = None;
        ui.add_space(S1);
        let hint = format!("en {}", cwd.display());
        ui.horizontal(|ui| {
            ui.add_space(S2);
            for (name, agent) in launchers() {
                if link(ui, name.into(), launcher_color(c, agent), &hint).clicked() {
                    action = Some(self.launch(agent, cwd));
                }
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(S2);
            let color = if self.choosing_projects { c.accent } else { c.fg };
            if link(ui, self.projects_label(), color, "Elegir qué proyectos se ven").clicked() {
                self.choosing_projects = !self.choosing_projects;
            }
        });
        // Línea de teclas: la tecla en `fg` sobre el fondo de la barra y la palabra en una franja de `band_bg`.
        use crate::actions::Action;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), KEYS_H), egui::Sense::hover());
        let font = egui::FontId::monospace(SMALL);
        let keys = [(Action::NewChat, "Nueva"), (Action::SearchSessions, "Buscar"), (Action::ToggleSidebar, "Ocultar")];
        let text_w = |t: String| ui.painter().layout_no_wrap(t, font.clone(), rgb(c.fg)).size().x;
        let needed = keys.map(|(act, word)| text_w(key_label(act)) + text_w(word.into()) + S1 * 4.0);
        // Si no caben, se quita primero «Ocultar» (el botón `«` de las pestañas hace lo mismo) y después «Buscar».
        let (shown, unit) = fit_keys(&needed, rect.width(), &[2, 1]);
        let mut left = rect.left();
        let mut nueva = None;
        for i in shown {
            let (act, word) = keys[i];
            let cell = egui::Rect::from_min_size(egui::pos2(left, rect.top()), egui::vec2(needed[i] * unit, rect.height()));
            left = cell.right();
            let response = ui.interact(cell, ui.scope_id().with(("tecla", i)), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let p = ui.painter().with_clip_rect(cell);
            let key = p.layout_no_wrap(key_label(act), font.clone(), rgb(c.fg));
            let word_x = cell.min.x + S1 + key.size().x + S1;
            p.rect_filled(egui::Rect::from_x_y_ranges(word_x..=cell.max.x - LINE, cell.y_range()), 0.0, rgb(c.band_bg));
            p.text(egui::pos2(word_x + S1, cell.center().y), egui::Align2::LEFT_CENTER, word, font.clone(), rgb(c.band_fg));
            p.galley(egui::pos2(cell.min.x + S1, cell.center().y - key.size().y / 2.0), key, rgb(c.fg));
            if act == Action::NewChat {
                nueva = Some(response.clone());
            }
            if response.clicked() {
                match act {
                    Action::NewChat => self.new_menu = !self.new_menu,
                    Action::SearchSessions => self.focus_search = true,
                    Action::ToggleSidebar => action = Some(SidebarAction::Hide),
                    // La lista de arriba solo trae estas tres acciones.
                    _ => {}
                }
            }
        }
        // El menú «Nueva» sale junto a su tecla, donde quepa (encima, porque está al pie), como los demás menús.
        if let Some(r) = nueva.filter(|_| self.new_menu) {
            let mut open = true;
            let chosen = egui::Popup::from_response(&r).kind(egui::PopupKind::Menu).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).open_bool(&mut open).show(|ui| self.new_menu_ui(ui));
            action = action.or(chosen.and_then(|c| c.inner));
            self.new_menu &= open;
        }
        action
    }

    fn confirm_ui(&mut self, ui: &mut egui::Ui) -> Option<SidebarAction> {
        let s = self.confirm.clone()?;
        let mut action = None;
        let mut close = false;
        egui::Modal::new(egui::Id::unique("confirmar-sesion")).show(ui.ctx(), |ui| {
            ui.set_max_width(CONFIRM_W);
            ui.heading("¿Abrir esta sesión?");
            ui.label(format!(
                "«{}» tuvo actividad hace {}. Puede seguir abierta en VS Code u otra terminal, \
                 y dos procesos escribirían en el mismo transcript.",
                s.title,
                ago(SystemTime::now(), s.last_activity)
            ));
            ui.add_space(S2);
            ui.horizontal(|ui| {
                if ui.button("Abrir igualmente").clicked() {
                    action = Some(SidebarAction::Open(s.clone()));
                    close = true;
                }
                if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            });
        });
        if close {
            self.confirm = None;
        }
        action
    }
}

/// Celdas de una línea de teclas que caben en `avail`: quita las de `drop`, en ese orden, hasta que la suma de lo que
/// necesita cada una (`needed`) quepa. Devuelve los índices que quedan, en orden, y el factor por el que se multiplica
/// lo que necesita cada celda para llenar la línea (menor que 1 solo si no cabe ni lo que no se puede quitar).
pub(crate) fn fit_keys(needed: &[f32], avail: f32, drop: &[usize]) -> (Vec<usize>, f32) {
    let mut shown: Vec<usize> = (0..needed.len()).collect();
    let total = |shown: &[usize]| shown.iter().map(|&i| needed[i]).sum::<f32>();
    for d in drop {
        if total(&shown) <= avail {
            break;
        }
        shown.retain(|i| i != d);
    }
    let unit = avail / total(&shown).max(1.0);
    (shown, unit)
}

/// Los tres lanzadores del pie: su nombre y el agente (`None`: la shell).
/// El tercero abre la shell por defecto (`plataforma::default_shell`): fish aquí, PowerShell en Windows.
/// «Codex» no sale donde Codex está escondido (`actions::codex_available`).
const LAUNCHERS: [(&str, Option<Agent>); 3] =
    [("Claude", Some(Agent::Claude)), ("Codex", Some(Agent::Codex)), (if cfg!(windows) { "PowerShell" } else { "fish" }, None)];

fn launchers() -> impl Iterator<Item = (&'static str, Option<Agent>)> {
    LAUNCHERS.into_iter().filter(|(_, a)| *a != Some(Agent::Codex) || crate::actions::codex_available())
}

/// Color del lanzador de `agent` en las barras de texto: el acento de Claude, el de Codex o el texto normal.
fn launcher_color(c: &Chrome, agent: Option<Agent>) -> Rgb {
    match agent {
        Some(Agent::Claude) => c.accent,
        Some(_) => c.codex,
        // «Retro» atenúa la shell.
        None if c.skin == Skin::Retro => c.weak,
        None => c.fg,
    }
}

/// Alto de `pixel_chip`.
const CHIP_H: f32 = 26.0;

/// Caja pequeña de «Píxel» con `text` en `SMALL` mayúsculas y letra monoespaciada (el pie no tiene ancho para la letra de
/// píxeles), con la mano al pasar el ratón. Sin sombra.
fn pixel_chip(ui: &mut egui::Ui, text: String, color: Rgb, hint: &str) -> egui::Response {
    let font = egui::FontId::monospace(SMALL);
    let galley = ui.painter().layout_no_wrap(text, font, rgb(color));
    let (rect, response) = ui.allocate_exact_size(egui::vec2((galley.size().x + S2 * 2.0).round(), CHIP_H), egui::Sense::click());
    let face = art::button_box(ui.painter(), rect, pix::TOOL_BG, pix::tool_border(), &response, true);
    ui.painter().galley((face.center() - galley.size() / 2.0).round(), galley, rgb(color));
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(hint)
}

/// El hueco de una caja de «Píxel» de alto `h`: el ancho de la barra y debajo el sitio de la sombra y del espacio hasta la siguiente.
fn pixel_slot(ui: &mut egui::Ui, h: f32, sense: egui::Sense) -> (egui::Rect, egui::Response) {
    ui.allocate_exact_size(egui::vec2(ui.available_width(), h + PIXEL_SHADOW + S1), sense)
}

/// La caja dentro de su hueco (`pixel_slot`, o la fila de la lista): con un margen de `S2` a los lados y sitio abajo
/// para la sombra y el espacio entre cajas.
fn pixel_rect(slot: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(slot.min + egui::vec2(S2, 0.0), slot.max - egui::vec2(S2 + PIXEL_SHADOW, PIXEL_SHADOW + S1))
}

/// Cabecera de sección de «Píxel»: flecha, rótulo, cuántas hay y una raya de puntos. Los rótulos fijos van en la letra de
/// píxeles; el nombre de un proyecto (`active`), que puede llevar cualquier carácter, en monoespaciada y recortado con «…»,
/// sobre un letrero.
fn pixel_header(p: &egui::Painter, rect: egui::Rect, c: &Chrome, label: &str, n: usize, open: bool, active: bool) {
    let color = rgb(c.band_fg);
    let count = if n == 0 { String::new() } else { n.to_string() };
    let count_w = crate::pixel_font::width(&count, PIXEL_PX);
    let mut canvas = art::Canvas::default();
    if active && c.skin == Skin::Cosmic {
        // Un proyecto: letrero de madera con su poste.
        let ink = rgb(SIGN_TEXT);
        let left = rect.min.x + S2;
        let room = rect.width() - S2 * 5.0 - PIXEL_SHADOW - S3 - if n == 0 { 0.0 } else { count_w + S2 };
        let galley = cut_to_width(p, label.to_string(), egui::FontId::monospace(TEXT), ink, room.max(0.0));
        let board = egui::Rect::from_min_size(egui::pos2(left, rect.min.y + 1.0).round(), egui::vec2((galley.size().x + S2 * 2.0 + S3).round(), rect.height() - S2));
        canvas.rect(board.left() + S3, board.bottom(), 4.0, S2 - 1.0, rgb(SIGN_POST));
        art::boxed(&mut canvas, board, rgb(SIGN), rgb(SIGN_EDGE), art::Level::Mid);
        art::chevron(&mut canvas, egui::pos2(board.left() + S2 + 3.0, board.center().y), open, ink);
        canvas.paint(p);
        p.galley(egui::pos2(board.left() + S2 + S3, board.center().y - galley.size().y / 2.0).round(), galley, ink);
        art::text_in(p, board, board.right() + S2 + 2.0, &count, rgb(c.weak), None);
        return;
    }
    let flat = pix::flat();
    let x = rect.min.x + if flat { S3 + S2 } else { S3 * 2.0 };
    if flat {
        arrow_in(p, egui::pos2(rect.min.x + S3, rect.center().y), open, color);
    } else {
        art::chevron(&mut canvas, egui::pos2(rect.min.x + S3 + 1.0, rect.center().y), open, color);
    }
    let shadow = (!flat).then_some(pix::INK);
    if c.skin != Skin::Cosmic {
        let count = if n == 0 { count } else { format!("· {count}") };
        let count_w = crate::pixel_font::width(&count, PIXEL_PX);
        let end = if active {
            let galley = cut_to_width(p, label.to_string(), egui::FontId::monospace(TEXT), color, (rect.max.x - S2 * 2.0 - count_w - x).max(0.0));
            p.galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0).round(), galley.clone(), color);
            x + galley.size().x
        } else {
            x + art::text_in(p, rect, x, label, color, shadow)
        };
        art::text_in(p, rect, end + S2, &count, rgb(c.weak), shadow);
        canvas.paint(p);
        return;
    }
    let end = x + art::text_in(p, rect, x, label, color, Some(pix::INK));
    let end = end + S2 + art::text_in(p, rect, end + S2, &count, rgb(c.weak), Some(pix::INK));
    crate::conversation_view::dots_h(&mut canvas, end + S2, rect.max.x - S3, rect.center().y - 1.0, pix::tool_border());
    canvas.paint(p);
}

/// Madera del letrero de un proyecto en «Píxel»: tabla, borde, poste y letras.
const SIGN: Rgb = [0x4b, 0x33, 0x30];
const SIGN_EDGE: Rgb = [0x96, 0x63, 0x48];
const SIGN_POST: Rgb = [0x5e, 0x3f, 0x36];
const SIGN_TEXT: Rgb = [0xff, 0xe3, 0xbd];

/// Enlace discreto a «Estadísticas de uso» al final de «Cuenta y uso», en el estilo del pie de cada skin: texto en
/// «Clásico», `[estadísticas]` en «Terminal», mayúsculas en «Retro» y una caja pequeña en «Píxel».
fn stats_link(ui: &mut egui::Ui, c: &Chrome) -> egui::Response {
    let hint = "Mapa de calor por día y hora, totales y coste";
    match c.skin {
        Skin::Clasico => link(ui, "Estadísticas de uso".into(), c.weak, hint),
        Skin::Terminal => link(ui, "[estadísticas]".into(), c.weak, hint),
        Skin::Retro => link(ui, "ESTADÍSTICAS".into(), c.weak, hint),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => pixel_chip(ui, "ESTADÍSTICAS".into(), c.weak, hint),
    }
}

/// Texto clicable de las barras de texto (sin botón ni marco), con la mano al pasar el ratón.
fn link(ui: &mut egui::Ui, text: String, color: Rgb, hint: &str) -> egui::Response {
    ui.add(egui::Label::new(RichText::new(text).color(rgb(color))).sense(egui::Sense::click()).selectable(false))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
}

/// Celdas llenas y vacías de un medidor de `cells` celdas al `percent` % (0–100), redondeado a la celda más cercana.
pub fn meter(percent: f32, cells: usize) -> (usize, usize) {
    let full = ((percent.clamp(0.0, 100.0) / 100.0 * cells as f32).round() as usize).min(cells);
    (full, cells - full)
}

/// El primer atajo de `action` como en htop: `Ctrl+Shift+N` → `⇧^N`, `Ctrl+K` → `^K`. Vacío si la acción no tiene.
pub fn key_label(action: crate::actions::Action) -> String {
    use crate::actions::{chord_text, ACTIONS};
    let Some(c) = ACTIONS.iter().find(|e| e.action == action).and_then(|e| e.chords.first()) else { return String::new() };
    let text = chord_text(c);
    let key = text.rsplit('+').next().unwrap_or_default();
    format!("{}{}{key}", if c.shift { "⇧" } else { "" }, if c.ctrl { "^" } else { "" })
}

/// «Cuenta y uso» plegado de «Clásico»: un medidor de htop por límite, `5h [||||      48%]`, en dos líneas.
/// El porcentaje va dentro de los corchetes, a la derecha, y las barras tienen el color de gravedad.
fn classic_usage_line(
    ui: &mut egui::Ui,
    c: &Chrome,
    lines: [(&str, Option<&crate::usage::Limit>); 2],
    now: SystemTime,
    pal: &Palette,
) -> egui::Response {
    let (weak, fg) = (rgb(c.weak), rgb(c.fg));
    let font = egui::FontId::monospace(TEXT);
    let line_h = c.header_h;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), line_h * 2.0 + S1), egui::Sense::click());
    let char_w = ui.painter().layout_no_wrap("0".into(), font.clone(), fg).size().x;
    // «5h [» delante y «]» detrás son 5 caracteres; el resto del ancho son las celdas.
    let cells = (((rect.width() - S2 * 2.0) / char_w) as usize).saturating_sub(5).max(4);
    for (i, (name, limit)) in lines.into_iter().enumerate() {
        let Some(l) = limit else { continue };
        let percent = limit_percent(l, now).replace(' ', "");
        let (full, _) = meter(if expired(l, now) { 0.0 } else { l.percent }, cells);
        let text_from = cells.saturating_sub(percent.chars().count());
        let bar = gravity(l.percent, pal);
        let mut runs: Vec<(String, egui::Color32)> = vec![(format!("{name} "), fg), ("[".into(), weak)];
        let digits: Vec<char> = percent.chars().collect();
        for cell in 0..cells {
            let (ch, color) = match cell {
                k if k >= text_from => (digits[k - text_from], fg),
                k if k < full => ('|', bar),
                _ => (' ', weak),
            };
            match runs.last_mut() {
                Some((text, last)) if *last == color => text.push(ch),
                _ => runs.push((ch.to_string(), color)),
            }
        }
        runs.push(("]".into(), weak));
        let mut job = egui::text::LayoutJob::default();
        for (text, color) in runs {
            job.append(&text, 0.0, egui::TextFormat::simple(font.clone(), color));
        }
        let galley = ui.painter().layout_job(job);
        let y = rect.min.y + S1 / 2.0 + line_h * i as f32 + (line_h - galley.size().y) / 2.0;
        ui.painter().galley(egui::pos2(rect.min.x + S2, y), galley, fg);
    }
    response
}

/// «Cuenta y uso» plegado cuando la cuenta no tiene límites que medir: `cuenta <nombre>` en una línea (en «Píxel», dentro
/// de una caja), como «Terminal». Responde al clic como las demás.
fn account_line(ui: &mut egui::Ui, c: &Chrome, name: &str) -> egui::Response {
    let (weak, fg) = (rgb(c.weak), rgb(c.fg));
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::monospace(if c.skin == Skin::Clasico { TEXT } else { SMALL });
    let label = if c.skin == Skin::Retro { "CUENTA " } else { "cuenta " };
    job.append(label, 0.0, egui::TextFormat::simple(font.clone(), weak));
    job.append(name, 0.0, egui::TextFormat::simple(font, fg));
    let galley = ui.painter().layout_job(job);
    let (rect, response) = if c.skin.is_pixel() {
        let (slot, response) = pixel_slot(ui, PIXEL_BORDER * 2.0 + S2 * 2.0 + galley.size().y, egui::Sense::click());
        let r = pixel_rect(slot);
        crate::skins::paint_pixel_box(ui.painter(), r, rgb(c.band_bg), pix::tool_border(), true);
        (r.shrink(PIXEL_BORDER + S2), response)
    } else {
        ui.allocate_exact_size(egui::vec2(ui.available_width(), c.header_h), egui::Sense::click())
    };
    let x = if c.skin.is_pixel() { rect.min.x } else { rect.min.x + S2 };
    ui.painter().with_clip_rect(rect).galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
    response
}

/// Celdas del medidor de «Terminal».
const TERMINAL_CELLS: usize = 10;

/// «Cuenta y uso» plegado de «Terminal»: `cuenta <nombre>` y, por límite, `5h ▮▮▮▮▮▯▯▯▯▯ 48%`. Las celdas llenas
/// llevan el color de gravedad y las vacías el atenuado.
fn terminal_usage_line(
    ui: &mut egui::Ui,
    c: &Chrome,
    name: &str,
    lines: [(&str, Option<&crate::usage::Limit>); 2],
    now: SystemTime,
    pal: &Palette,
) -> egui::Response {
    let (weak, fg) = (rgb(c.weak), rgb(c.fg));
    let font = egui::FontId::monospace(TEXT);
    let line_h = TEXT + S2;
    let rows = lines.iter().filter(|(_, l)| l.is_some()).count() + usize::from(!name.is_empty());
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), line_h * rows as f32 + S1), egui::Sense::click());
    let mut y = rect.min.y + S1 / 2.0;
    let mut paint = |ui: &egui::Ui, runs: Vec<(String, egui::Color32)>| {
        let mut job = egui::text::LayoutJob::default();
        for (text, color) in runs {
            job.append(&text, 0.0, egui::TextFormat::simple(font.clone(), color));
        }
        let galley = ui.painter().layout_job(job);
        ui.painter().galley(egui::pos2(rect.min.x + S2, y + (line_h - galley.size().y) / 2.0), galley, fg);
        y += line_h;
    };
    if !name.is_empty() {
        paint(ui, vec![("cuenta ".into(), weak), (name.into(), fg)]);
    }
    for (label, limit) in lines {
        let Some(l) = limit else { continue };
        let (full, empty) = meter(if expired(l, now) { 0.0 } else { l.percent }, TERMINAL_CELLS);
        paint(
            ui,
            vec![
                (format!("{label} "), weak),
                ("▮".repeat(full), gravity(l.percent, pal)),
                ("▯".repeat(empty), weak),
                (format!(" {}", limit_percent(l, now).replace(' ', "")), fg),
            ],
        );
    }
    response
}

/// `text` en una sola fila de a lo sumo `max_width`: lo que no cabe se corta con «…».
fn cut_to_width(p: &egui::Painter, text: String, font: egui::FontId, color: egui::Color32, max_width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
    job.wrap = egui::text::TextWrapping { max_width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    p.layout_job(job)
}

/// Etiqueta de estado de «Retro CRT», siempre de cinco caracteres: `[TÚ ]` tu turno, `[PRM]` permiso, `[RUN]`
/// corriendo, `[OFF]` cerrada y `[ ? ]` sin datos.
pub fn retro_tag(status: &Status) -> &'static str {
    match status {
        Status::Waiting(WaitReason::YourTurn) => "[TÚ ]",
        Status::Waiting(WaitReason::Permission(_)) => "[PRM]",
        Status::Waiting(WaitReason::Failed(d)) => match crate::live::failure_kind(d) {
            "rate_limit" => "[LIM]",
            "authentication_failed" => "[LOG]",
            _ => "[ERR]",
        },
        Status::Running { .. } => "[RUN]",
        Status::Closed => "[OFF]",
        Status::NoData => "[ ? ]",
    }
}

/// Colores de los widgets de la barra de «Retro» y de «Píxel» sobre su fondo fijo, sea cual sea el tema: texto de
/// `fg`, campos y botones sobre `focus_bg`. Sin esto, un tema claro pone texto oscuro sobre el fondo casi negro.
pub(crate) fn fixed_visuals(v: &mut egui::Visuals, c: &Chrome) {
    let (fg, weak, field) = (rgb(c.fg), rgb(c.weak), rgb(c.focus_bg));
    v.weak_text_color = Some(weak);
    v.extreme_bg_color = field;
    v.widgets.noninteractive.bg_stroke.color = weak.gamma_multiply(crate::skins::RULE_DIM);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.fg_stroke.color = fg;
        w.bg_fill = field;
        w.weak_bg_fill = field;
    }
}

/// «Cuenta y uso» plegado de «Retro»: `5H ████░░░░ 48%  7D ██░░░░░░ 26%` en una línea. Las celdas llenas van en verde
/// (ámbar desde el 60 %) y las vacías atenuadas.
fn retro_usage_line(ui: &mut egui::Ui, c: &Chrome, lines: [(&str, Option<&crate::usage::Limit>); 2], now: SystemTime) -> egui::Response {
    let (weak, fg) = (rgb(c.weak), rgb(c.fg));
    let font = egui::FontId::monospace(SMALL);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), c.header_h), egui::Sense::click());
    let mut job = egui::text::LayoutJob::default();
    for (label, limit) in lines {
        let Some(l) = limit else { continue };
        let (full, empty) = meter(if expired(l, now) { 0.0 } else { l.percent }, RETRO_CELLS);
        let bar = if l.percent >= 60.0 { rgb(c.accent) } else { fg };
        let gap = if job.is_empty() { "" } else { "  " };
        for (text, color) in [
            (format!("{gap}{} ", label.to_uppercase()), fg),
            ("█".repeat(full), bar),
            ("░".repeat(empty), weak),
            (format!(" {}", limit_percent(l, now).replace(' ', "")), fg),
        ] {
            job.append(&text, 0.0, egui::TextFormat::simple(font.clone(), color));
        }
    }
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(egui::pos2(rect.min.x + S2, rect.center().y - galley.size().y / 2.0), galley, fg);
    response
}

/// «Cuenta y uso» plegado de «Píxel»: una caja con, por límite, `5H · 48 %` en la letra de píxeles y debajo una barra de
/// vida de `PIXEL_CELLS` bloques. Los llenos llevan el color de gravedad.
fn pixel_usage_line(ui: &mut egui::Ui, c: &Chrome, lines: [(&str, Option<&crate::usage::Limit>); 2], now: SystemTime, pal: &Palette) -> egui::Response {
    let line_h = crate::pixel_font::height(PIXEL_PX) + S1 + USAGE_BAR_H;
    let shown: Vec<_> = lines.into_iter().filter_map(|(label, l)| Some((label, l?))).collect();
    let h = PIXEL_BORDER * 2.0 + S2 * 2.0 + line_h * shown.len() as f32 + S2 * shown.len().saturating_sub(1) as f32;
    let (slot, response) = pixel_slot(ui, h, egui::Sense::click());
    let r = pixel_rect(slot);
    crate::skins::paint_pixel_box(ui.painter(), r, rgb(c.band_bg), pix::tool_border(), true);
    let x = r.min.x + PIXEL_BORDER + S2;
    let mut y = r.min.y + PIXEL_BORDER + S2;
    for (label, l) in shown {
        let text = format!("{label} · {}", limit_percent(l, now).replace('—', "-"));
        crate::pixel_font::paint(ui.painter(), egui::pos2(x, y), &text, PIXEL_PX, rgb(c.weak));
        y += crate::pixel_font::height(PIXEL_PX) + S1;
        let mut canvas = art::Canvas::default();
        let value = if expired(l, now) { 0.0 } else { l.percent / 100.0 };
        art::bar(&mut canvas, egui::pos2(x, y), egui::vec2(r.width() - (PIXEL_BORDER + S2) * 2.0, USAGE_BAR_H), PIXEL_CELLS, value, gravity(l.percent, pal));
        canvas.paint(ui.painter());
        y += USAGE_BAR_H + S2;
    }
    response
}

/// Bloques de cada barra de vida de «Píxel» y su alto.
const PIXEL_CELLS: usize = 10;
const USAGE_BAR_H: f32 = 12.0;

/// Celdas de cada medidor de «Retro».
const RETRO_CELLS: usize = 8;

/// Flecha de plegado centrada en `c`, con el pincel y el color que se le den: hacia abajo si `open`, hacia la derecha si no.
fn arrow_in(p: &egui::Painter, c: egui::Pos2, open: bool, color: egui::Color32) {
    let points = if open {
        vec![c + egui::vec2(-ARROW, -ARROW / 2.0), c + egui::vec2(ARROW, -ARROW / 2.0), c + egui::vec2(0.0, ARROW * 0.75)]
    } else {
        vec![c + egui::vec2(-ARROW / 2.0, -ARROW), c + egui::vec2(ARROW * 0.75, 0.0), c + egui::vec2(-ARROW / 2.0, ARROW)]
    };
    p.add(egui::Shape::convex_polygon(points, color, egui::Stroke::NONE));
}

/// Color de un límite según su porcentaje: rojo desde 85, ámbar desde 60 y verde por debajo.
fn gravity(percent: f32, pal: &Palette) -> egui::Color32 {
    match percent {
        x if x >= 85.0 => pal.alert,
        x if x >= 60.0 => pal.wait,
        _ => pal.ok,
    }
}

/// Barra de un límite en `rect`: fondo `track` y relleno por gravedad. Sin relleno si la ventana ya se reinició.
fn paint_bar(p: &egui::Painter, rect: egui::Rect, l: &crate::usage::Limit, now: SystemTime, pal: &Palette, track: egui::Color32) {
    p.rect_filled(rect, RADIUS / 2.0, track);
    let w = rect.width() * (l.percent / 100.0).clamp(0.0, 1.0);
    if w > 0.0 && !expired(l, now) {
        p.rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(w.min(rect.width()).max(rect.height()), rect.height())), RADIUS / 2.0, gravity(l.percent, pal));
    }
}

fn expired(l: &crate::usage::Limit, now: SystemTime) -> bool {
    l.resets_at.is_some_and(|t| t <= now)
}

/// Uso leído del propio agente (sin `cswap`): nombre, plan, antigüedad del dato y límites.
fn plan_ui(ui: &mut egui::Ui, agent: Agent, u: &PlanUsage, now: SystemTime, pal: &Palette) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(if agent == Agent::Claude { "Claude" } else { "Codex" }).color(pal.agent(agent)).strong());
        if let Some(plan) = &u.plan {
            ui.weak(plan);
        }
        // Dato viejo: Claude Code y Codex solo lo actualizan mientras se usan.
        if now.duration_since(u.fetched_at).unwrap_or_default() > std::time::Duration::from_secs(30 * 60) {
            ui.weak(format!("· dato de {}", ago(now, u.fetched_at)));
        }
    });
    for l in &u.limits {
        limit_ui(ui, l, now, pal);
    }
    ui.add_space(S1);
}

/// Porcentaje redondeado hacia arriba, como en VS Code. «—» si la ventana ya se reinició: el dato es viejo.
fn limit_percent(l: &crate::usage::Limit, now: SystemTime) -> String {
    if expired(l, now) { "—".into() } else { format!("{:.0} %", l.percent.ceil()) }
}

fn limit_reset(l: &crate::usage::Limit, now: SystemTime) -> String {
    match l.resets_at {
        Some(_) if expired(l, now) => "Ya se ha reiniciado; sin datos nuevos".into(),
        Some(at) => format!("Se reinicia {}", when(now, at)),
        None => String::new(),
    }
}

/// Texto del tooltip de la línea plegada: una línea por límite, «<nombre>: Se reinicia …».
fn resets_tooltip(limits: &[Option<&crate::usage::Limit>], now: SystemTime) -> String {
    let lines: Vec<String> = limits
        .iter()
        .flatten()
        .map(|l| (l, limit_reset(l, now)))
        .filter(|(_, r)| !r.is_empty())
        .map(|(l, r)| format!("{}: {r}", l.label))
        .collect();
    lines.join("\n")
}

/// Un límite en dos líneas: nombre, hora de reinicio y porcentaje; debajo, la barra coloreada por gravedad.
/// El texto completo del reinicio va en el tooltip.
fn limit_ui(ui: &mut egui::Ui, l: &crate::usage::Limit, now: SystemTime, pal: &Palette) {
    let row = ui
        .horizontal(|ui| {
            ui.label(&l.label);
            if let Some(at) = l.resets_at.filter(|_| !expired(l, now)) {
                ui.label(RichText::new(when_short(now, at)).small().weak());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(limit_percent(l, now)));
        })
        .response;
    let (rect, bar) = ui.allocate_exact_size(egui::vec2(ui.available_width(), BAR_H), egui::Sense::hover());
    paint_bar(ui.painter(), rect, l, now, pal, ui.visuals().widgets.inactive.bg_fill);
    let reset = limit_reset(l, now);
    if !reset.is_empty() {
        row.on_hover_text(&reset);
        bar.on_hover_text(reset);
    }
    ui.add_space(S1);
}

/// Reinicio en corto para la línea del límite: «13:50», «mañana 09:00» o «sáb 5».
fn when_short(now: SystemTime, at: SystemTime) -> String {
    use chrono::{Datelike, Local};
    const DAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
    let (now, at) = (chrono::DateTime::<Local>::from(now), chrono::DateTime::<Local>::from(at));
    match (at.date_naive() - now.date_naive()).num_days() {
        0 => at.format("%H:%M").to_string(),
        1 => format!("mañana {}", at.format("%H:%M")),
        _ => format!("{} {}", DAYS[at.weekday().num_days_from_monday() as usize], at.day()),
    }
}

/// «hoy a las 13:49», «mañana a las 09:00» o «el sáb 5 dic a las 18:59», en hora local.
fn when(now: SystemTime, at: SystemTime) -> String {
    use chrono::{Datelike, Local};
    const DAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
    const MONTHS: [&str; 12] = ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic"];
    let (now, at) = (chrono::DateTime::<Local>::from(now), chrono::DateTime::<Local>::from(at));
    let hour = at.format("%H:%M");
    match (at.date_naive() - now.date_naive()).num_days() {
        0 => format!("hoy a las {hour}"),
        1 => format!("mañana a las {hour}"),
        _ => format!(
            "el {} {} {} a las {hour}",
            DAYS[at.weekday().num_days_from_monday() as usize],
            at.day(),
            MONTHS[at.month0() as usize]
        ),
    }
}

pub fn tokens(n: u64) -> String {
    match n {
        1_000_000.. => format!("{:.1}M", n as f64 / 1e6),
        1_000.. => format!("{}k", n / 1000),
        _ => n.to_string(),
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_else(|| "/".into()))
}

/// Las carpetas que ofrece «Nueva»: los proyectos visibles, del más reciente al más antiguo, con el `cwd` de su última sesión
/// que todavía exista. Sin ninguno elegido en «Proyectos visibles» son todos menos los de la carpeta temporal, que son
/// pruebas y echaban a los de verdad. `text` filtra por nombre, salvo si es una ruta.
fn new_folders(sessions: &[Session], shown: &HashSet<String>, text: &str, exists: impl Fn(&Path) -> bool) -> Vec<(String, PathBuf)> {
    let query = if text.contains(['/', '\\', '~']) { String::new() } else { text.trim().to_lowercase() };
    let temp = std::env::temp_dir();
    let mut seen = HashSet::new();
    let visible = |s: &&Session| if shown.is_empty() { !s.cwd.starts_with(&temp) } else { shown.contains(&s.project) };
    sessions
        .iter()
        .filter(visible)
        .filter(|s| s.project.to_lowercase().contains(&query) && !seen.contains(&s.project) && exists(&s.cwd) && seen.insert(s.project.clone()))
        .map(|s| (s.project.clone(), s.cwd.clone()))
        .collect()
}

fn expand_home(path: &str) -> PathBuf {
    match path.trim().strip_prefix("~") {
        Some(rest) => home().join(rest.trim_start_matches('/')),
        None => Path::new(path.trim()).to_path_buf(),
    }
}

/// Tiempo desde `t`: «ahora», «3 min», «2 h», «ayer» o la fecha `dd/mm`.
pub fn ago(now: SystemTime, t: SystemTime) -> String {
    let secs = now.duration_since(t).unwrap_or_default().as_secs();
    match secs {
        0..60 => "ahora".into(),
        60..3600 => format!("{} min", secs / 60),
        3600..86400 => format!("{} h", secs / 3600),
        86400..172800 => "ayer".into(),
        _ => chrono::DateTime::<chrono::Local>::from(t).format("%d/%m").to_string(),
    }
}

fn item_height(item: &Item, row_h: f32, header_h: f32) -> f32 {
    match item {
        Item::Row(_) | Item::Hit(_) | Item::Task(_) => row_h,
        Item::Open(_) | Item::Header(..) | Item::Archived(..) | Item::Found(_) => header_h,
    }
}

/// Dónde empieza cada elemento de la lista: n + 1 valores, de 0 al alto total.
pub fn offsets(items: &[Item], row_h: f32, header_h: f32) -> Vec<f32> {
    std::iter::once(0.0)
        .chain(items.iter().scan(0.0, |y, item| {
            *y += item_height(item, row_h, header_h);
            Some(*y)
        }))
        .collect()
}

/// Los elementos que se ven entre `top` y `bottom`: los `i` con `offsets[i + 1] > top` y `offsets[i] < bottom`.
pub fn visible(offsets: &[f32], top: f32, bottom: f32) -> std::ops::Range<usize> {
    let n = offsets.len().saturating_sub(1);
    let start = offsets[1.min(offsets.len())..].partition_point(|&end| end <= top).min(n);
    let end = offsets[..n].partition_point(|&begin| begin < bottom).max(start);
    start..end
}

/// Filas que se pintan: las visibles (`range`) más las que van hasta `anchor`, la fila donde empezó una selección de
/// texto. egui borra la selección en cuanto deja de pintarse la fila donde empezó, y entre las dos tienen que pintarse
/// todas para que «Copiar» lleve el texto entero.
// ponytail: más de `SELECT_MAX` filas entre el ancla y la vista no se pintan y la selección se pierde.
pub fn with_anchor(range: std::ops::Range<usize>, anchor: Option<usize>) -> std::ops::Range<usize> {
    match anchor {
        Some(a) if a < range.start && range.end - a <= SELECT_MAX => a..range.end,
        Some(a) if a >= range.end && a + 1 - range.start <= SELECT_MAX => range.start..a + 1,
        _ => range,
    }
}

/// Abre el recorte de `ui` (el contenido de un `ScrollArea`) mientras dure una selección de texto. egui solo cuenta
/// para la selección las etiquetas dentro del recorte y la borra en cuanto sale de él la etiqueta donde empezó.
/// Devuelve lo que necesita `close_clip`: el recorte real y la primera forma pintada después.
pub fn open_clip(ui: &mut egui::Ui) -> (egui::Rect, egui::layers::ShapeIdx) {
    let clip = ui.clip_rect();
    ui.data_mut(|d| d.insert_temp(egui::Id::unique("recorte-abierto"), clip));
    ui.set_clip_rect(egui::Rect::EVERYTHING);
    (clip, ui.painter().add(egui::Shape::Noop))
}

/// La parte de la lista que se ve: el recorte de `ui` o, con una selección en marcha (`open_clip`), el de verdad. Lo que se coloca
/// según el recorte no se mueve al pulsar.
pub fn view_rect(ui: &egui::Ui) -> egui::Rect {
    let clip = ui.clip_rect();
    if clip.is_finite() { clip } else { ui.data(|d| d.get_temp(egui::Id::unique("recorte-abierto"))).unwrap_or(clip) }
}

/// Recorta a `clip` todas las formas que `ui` pintó desde `first` (`open_clip`) y le devuelve su recorte.
pub fn close_clip(ui: &mut egui::Ui, (clip, first): (egui::Rect, egui::layers::ShapeIdx)) {
    ui.set_clip_rect(clip);
    let layer = ui.layer_id();
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(layer);
        for i in first.0..list.next_idx().0 {
            list.mutate_shape(egui::layers::ShapeIdx(i), |s| s.clip_rect = s.clip_rect.intersect(clip));
        }
    });
}

/// Filas que, como mucho, se pintan de más para no perder una selección de texto (`with_anchor`).
pub const SELECT_MAX: usize = 300;

/// Fila donde empieza una selección de texto: `row_at` de la altura (en las coordenadas del contenido de `ui`) a la
/// que se pulsa dentro de `ui`. Se olvida cuando no hay ni selección ni botón pulsado.
pub fn track_anchor(ui: &egui::Ui, row_at: impl Fn(f32) -> Option<usize>, anchor: &mut Option<usize>) {
    let (pressed, down, pos) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.press_origin()));
    if pressed && let Some(p) = pos.filter(|p| ui.clip_rect().contains(*p)) {
        *anchor = row_at(p.y - ui.max_rect().min.y);
    } else if !down && !ui.ctx().with_plugin::<egui::text_selection::LabelSelectionState, _>(|s| s.has_selection()).unwrap_or(false) {
        *anchor = None;
    }
}

/// Lo que necesita una lista que pinta solo sus filas visibles (`range`) para que una selección de texto siga al
/// ratón: apunta la fila donde empieza (`track_anchor`), desplaza la lista si el ratón sale (`drag_scroll`) y abre el
/// recorte (`open_clip`). Devuelve las filas que hay que pintar y lo que hay que pasar a `close_clip` tras pintarlas.
/// Se llama dentro del `ScrollArea`, en la `ui` donde se pintan las filas.
pub fn follow_selection(
    ui: &mut egui::Ui,
    anchor: &mut Option<usize>,
    row_at: impl Fn(f32) -> Option<usize>,
    range: std::ops::Range<usize>,
) -> (std::ops::Range<usize>, Option<(egui::Rect, egui::layers::ShapeIdx)>) {
    track_anchor(ui, row_at, anchor);
    drag_scroll(ui, *anchor);
    (with_anchor(range, *anchor), anchor.is_some().then(|| open_clip(ui)))
}

/// La fila de `offsets` (inicio de cada fila y fin de la última) que contiene la altura `y`.
pub fn row_at(offsets: &[f32], y: f32) -> Option<usize> {
    offsets.partition_point(|&o| o <= y).checked_sub(1).filter(|&i| i + 1 < offsets.len())
}

/// Con una selección de texto en curso (`anchor`) y el ratón pulsado por encima o por debajo de la lista, la desplaza
/// hacia el ratón y pide otro frame: egui no lo hace solo. Se llama dentro del `ScrollArea`.
pub fn drag_scroll(ui: &egui::Ui, anchor: Option<usize>) {
    let selecting = || ui.ctx().with_plugin::<egui::text_selection::LabelSelectionState, _>(|s| s.has_selection()).unwrap_or(false);
    let Some(p) = ui.input(|i| i.pointer.latest_pos().filter(|_| i.pointer.primary_down())) else { return };
    if anchor.is_none() || !selecting() {
        return;
    }
    let speed = drag_speed(p.y, ui.clip_rect().y_range());
    if speed != 0.0 {
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        ui.scroll_with_delta_animation(egui::Vec2::new(0.0, -speed * dt), egui::style::ScrollAnimation::none());
        ui.ctx().request_repaint();
    }
}

/// Puntos por segundo que baja (positivo) o sube (negativo) la lista con el ratón en `y`: crece con la distancia al
/// borde de `view`, hasta 3000.
fn drag_speed(y: f32, view: egui::Rangef) -> f32 {
    let over = if y > view.max { y - view.max } else if y < view.min { y - view.min } else { 0.0 };
    (over * 10.0).clamp(-3000.0, 3000.0)
}

/// Color de la segunda línea de una fila: el del agente, el de espera o el débil.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Agent,
    Wait,
    Weak,
}

/// Un límite está agotado desde este porcentaje.
const LIMIT_FULL: f32 = 99.0;

/// Cuándo se puede volver a usar una cuenta que llegó al límite: el reinicio más tardío de sus límites agotados
/// (`LIMIT_FULL`) que aún no ha pasado. `None` si ningún límite está agotado (el dato puede ser viejo).
pub fn limit_reset_at(limits: &[crate::usage::Limit], now: SystemTime) -> Option<SystemTime> {
    limits.iter().filter(|l| l.percent >= LIMIT_FULL).filter_map(|l| l.resets_at).filter(|t| *t > now).max()
}

/// Segunda línea de una sesión parada por un error de la API (`kind` es `live::failure_kind`). `account`: cuenta de
/// cswap; `reset`: hora a la que se reinicia el límite, ya formateada.
pub fn failure_line(kind: &str, account: Option<u32>, reset: Option<&str>) -> String {
    let of = |n: u32| format!(" (cuenta {n})");
    let account_of = |text: &str| format!("{text}{}", account.map_or_else(String::new, of));
    match kind {
        "rate_limit" => account_of(&format!("límite{}", reset.map_or_else(String::new, |r| format!(" hasta {r}")))),
        "authentication_failed" => format!("pide /login{}", account.map_or_else(String::new, |n| format!(" · cuenta {n}"))),
        "billing_error" => account_of("error de facturación"),
        "account_on_hold" => account_of("cuenta en espera"),
        "oauth_org_not_allowed" => account_of("organización no permitida"),
        "server_error" => "error del servidor".into(),
        other => format!("error: {other}"),
    }
}

/// Texto de la segunda línea de una fila: la herramienta colgada, si hay una, o el estado en vivo; y su color.
pub fn second_line(status: &Status, stuck: Option<&str>) -> (String, Tone) {
    match stuck {
        Some(text) => (text.to_string(), Tone::Wait),
        None => status_line(status),
    }
}

/// Texto de la segunda línea de una fila según el estado en vivo, y su color.
pub fn status_line(status: &Status) -> (String, Tone) {
    match status {
        Status::Running { action } => (action.clone().unwrap_or_else(|| "corriendo".into()), Tone::Agent),
        Status::Waiting(WaitReason::Permission(d)) => (format!("esperando permiso: {}", crate::live::permission_label(d)), Tone::Wait),
        Status::Waiting(WaitReason::YourTurn) => ("tu turno".into(), Tone::Wait),
        Status::Waiting(WaitReason::Failed(d)) => (failure_line(crate::live::failure_kind(d), None, None), Tone::Wait),
        Status::Closed => ("cerrada".into(), Tone::Weak),
        Status::NoData => (String::new(), Tone::Weak),
    }
}

/// Contexto desde el que la fila enseña «ctx N» en el color de espera.
pub const CONTEXT_WARN: u64 = 200_000;
/// Contexto desde el que la fila avisa de que la caché caduca pronto: por debajo, reescribirla cuesta poco.
pub const COLD_CONTEXT: u64 = 100_000;
/// Caché restante por debajo de la cual se avisa.
pub const COLD_WARN: Duration = Duration::from_secs(10 * 60);

/// Textos de coste de una sesión. Se calculan una vez por lista de sesiones (`cost_text`), no en cada frame.
#[derive(Clone, Debug, PartialEq)]
pub struct CostText {
    /// «ctx 310k»; solo con `CONTEXT_WARN` o más.
    pub ctx: Option<String>,
    /// «≈2,15 $»: reescribir el contexto si la caché caduca; solo con `COLD_CONTEXT` o más.
    pub rewrite: Option<String>,
}

/// Con un modelo sin precio (`savings::price` da `None`), ningún coste.
pub fn cost_text(c: &CacheInfo) -> CostText {
    use crate::savings::{approx, price, rewrite_cost};
    let p = price(&c.model);
    CostText {
        ctx: (c.context >= CONTEXT_WARN).then(|| format!("ctx {}", tokens(c.context))),
        rewrite: p.filter(|_| c.context >= COLD_CONTEXT).map(|p| approx(rewrite_cost(c.context, c.ttl, p))),
    }
}

/// «caché N min» con los minutos que le quedan a la caché de prompts, redondeados hacia arriba, y el aviso.
/// En «tu turno», con menos de `COLD_WARN` y un coste de reescritura (`rewrite`), el aviso es «después ≈2,15 $»:
/// la fila pinta la caché en el color de espera y el aviso al final de la línea. Solo informa.
pub fn cache_line(left: Option<Duration>, rewrite: Option<&str>, your_turn: bool) -> Option<(String, Option<String>)> {
    let d = left?;
    let after = rewrite.filter(|_| your_turn && d < COLD_WARN).map(|r| format!("después {r}"));
    Some((format!("caché {} min", d.as_secs().div_ceil(60)), after))
}

/// Una sesión cuenta en la cabecera de su proyecto si corre o espera al usuario («permiso» o «tu turno»).
pub fn is_active(s: &Status) -> bool {
    matches!(s, Status::Running { .. } | Status::Waiting(_))
}

/// Lista plana: los proyectos con sus sesiones activas y, al final, la sección «Archivadas» con las archivadas
/// de los proyectos elegidos, de la más reciente a la más antigua. Con búsqueda, todos los grupos van abiertos.
/// `shown`: proyectos elegidos; vacío, todos. `archived_open`: sección de archivadas desplegada.
/// `open`: ids de las sesiones con panel. Si alguna coincide con la búsqueda, la lista empieza por «Abiertas»
/// con ellas, en ese orden; esa sección no mira `shown` ni `archived` y las saca de su proyecto y de «Archivadas».
#[allow(clippy::too_many_arguments)]
pub fn build_items(
    sessions: &[Session],
    archived: &HashSet<String>,
    query: &str,
    expanded: &HashSet<String>,
    shown: &HashSet<String>,
    aliases: &HashMap<String, String>,
    status: &HashMap<String, Status>,
    archived_open: bool,
    open: &[String],
) -> Vec<Item> {
    let mut open_rows: Vec<usize> = vec![];
    for id in open {
        if let Some(i) = sessions.iter().position(|s| s.id == *id)
            && !open_rows.contains(&i)
            && matches_query(&sessions[i], aliases.get(id).map(String::as_str), query)
        {
            open_rows.push(i);
        }
    }
    let mut groups: Vec<(&str, Vec<usize>)> = vec![];
    let mut old = vec![];
    for (i, s) in sessions.iter().enumerate() {
        if open_rows.contains(&i) {
            continue;
        }
        let hidden = !shown.is_empty() && !shown.contains(&s.project);
        if hidden || !matches_query(s, aliases.get(&s.id).map(String::as_str), query) {
            continue;
        }
        if archived.contains(&s.id) {
            old.push(i);
            continue;
        }
        match groups.iter_mut().find(|(p, _)| *p == s.project) {
            Some((_, rows)) => rows.push(i),
            None => groups.push((&s.project, vec![i])),
        }
    }
    let searching = !query.trim().is_empty();
    let mut items = vec![];
    if !open_rows.is_empty() {
        items.push(Item::Open(open_rows.len()));
        items.extend(open_rows.into_iter().map(Item::Row));
    }
    for (project, mut rows) in groups {
        // Las sesiones que esperan al usuario van primero dentro de su grupo; el resto mantiene su orden.
        rows.sort_by_key(|i| !matches!(status.get(&sessions[*i].id), Some(Status::Waiting(_))));
        let open = searching || expanded.contains(project);
        let active = rows.iter().filter(|i| status.get(&sessions[**i].id).is_some_and(is_active)).count();
        items.push(Item::Header(project.to_string(), active, open));
        if open {
            items.extend(rows.into_iter().map(Item::Row));
        }
    }
    if !old.is_empty() {
        let open = searching || archived_open;
        items.push(Item::Archived(old.len(), open));
        if open {
            items.extend(old.into_iter().map(Item::Row));
        }
    }
    items
}

/// El buscador compara, sin distinguir mayúsculas, con el alias, el título y el proyecto.
/// Pone las tareas en worktree bajo la cabecera de su grupo, aunque esté plegada. Un grupo sin cabecera (sin sesiones
/// a la vista) la recibe antes de la primera cabecera. Con búsqueda, solo las tareas cuyo nombre o grupo la contienen.
pub fn with_tasks(items: Vec<Item>, tasks: &[crate::task_view::TaskRow], query: &str) -> Vec<Item> {
    let q = query.trim().to_lowercase();
    let shown: Vec<usize> =
        (0..tasks.len()).filter(|&i| q.is_empty() || tasks[i].name.to_lowercase().contains(&q) || tasks[i].group.to_lowercase().contains(&q)).collect();
    if shown.is_empty() {
        return items;
    }
    let of = |group: &str| -> Vec<Item> { shown.iter().copied().filter(|&i| tasks[i].group == group).map(Item::Task).collect() };
    let headed: HashSet<&str> = items.iter().filter_map(|it| if let Item::Header(p, ..) = it { Some(p.as_str()) } else { None }).collect();
    let mut orphan_groups: Vec<&str> = vec![];
    for &i in &shown {
        let g = tasks[i].group.as_str();
        if !headed.contains(g) && !orphan_groups.contains(&g) {
            orphan_groups.push(g);
        }
    }
    let at = items.iter().position(|it| matches!(it, Item::Header(..) | Item::Archived(..) | Item::Found(_))).unwrap_or(items.len());
    let mut rest = items.into_iter();
    let mut out: Vec<Item> = rest.by_ref().take(at).collect();
    for g in &orphan_groups {
        out.push(Item::Header(g.to_string(), 0, true));
        out.extend(of(g));
    }
    for it in rest {
        let header = if let Item::Header(p, ..) = &it { Some(p.clone()) } else { None };
        out.push(it);
        if let Some(p) = header {
            out.extend(of(&p));
        }
    }
    out
}

pub fn matches_query(s: &Session, alias: Option<&str>, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    let has = |t: &str| t.to_lowercase().contains(&q);
    q.is_empty() || alias.is_some_and(has) || has(&s.title) || has(&s.project)
}

/// Alias de la sesión o, si no tiene, su título.
pub fn shown_title<'a>(s: &'a Session, aliases: &'a HashMap<String, String>) -> &'a str {
    aliases.get(&s.id).map_or(&s.title, String::as_str)
}

/// Ids de las sesiones de `project` sin actividad en los últimos `days` días.
pub fn older_than(sessions: &[Session], project: &str, days: u64, now: SystemTime) -> Vec<String> {
    let limit = Duration::from_secs(days * 86400);
    sessions
        .iter()
        .filter(|s| s.project == project && now.duration_since(s.last_activity).unwrap_or_default() > limit)
        .map(|s| s.id.clone())
        .collect()
}

/// Pedir confirmación antes de reanudar una sesión con actividad de hace menos de 2 minutos,
/// salvo si está cerrada (`SessionEnd` o PID muerto): entonces ningún proceso la usa.
pub fn needs_confirm(now: SystemTime, last_activity: SystemTime, status: &Status) -> bool {
    *status != Status::Closed && now.duration_since(last_activity).unwrap_or_default() < RECENT
}

/// Id para `claude --session-id`: un UUID v4 que genera el kernel.
pub fn new_session_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    // Cada `RandomState::new()` trae claves aleatorias del sistema: dos hashes de nada dan 128 bits al azar.
    let half = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    let (a, b) = (half(), half());
    let b = (b & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000; // variante RFC 4122
    let a = (a & 0xffff_ffff_ffff_0fff) | 0x4000; // versión 4
    format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", a >> 32, (a >> 16) & 0xffff, a & 0xffff, b >> 48, b & 0xffff_ffff_ffff)
}

/// Los límites de `base` (de `cswap`) con los de `live` (los que trajo el último turno de un chat) en su lugar, por
/// nombre. Un límite de `live` que no está en `base` se añade.
fn merge_limits(base: &[crate::usage::Limit], live: &[crate::usage::Limit]) -> Vec<crate::usage::Limit> {
    let mut out: Vec<_> = base.iter().map(|b| live.iter().find(|l| l.label == b.label).unwrap_or(b).clone()).collect();
    out.extend(live.iter().filter(|l| !base.iter().any(|b| b.label == l.label)).cloned());
    out
}

/// `cswap` trae una cifra nueva de una cuenta (otro límite que antes, y no es el último bueno guardado): alguien usó
/// la cuenta después del chat (por ejemplo, desde la consola). Esa cifra deja de taparse con la del chat; los límites
/// que `cswap` no cambió siguen con la del chat.
fn expire_live_usage(live: &mut HashMap<u32, Vec<crate::usage::Limit>>, old: &[crate::accounts::Account], new: &[crate::accounts::Account]) {
    for a in new.iter().filter(|a| !a.stale) {
        let (Some(before), Some(l)) = (old.iter().find(|o| o.number == a.number), live.get_mut(&a.number)) else { continue };
        let moved = |label: &str| {
            let now = a.limits.iter().find(|x| x.label == label);
            now.is_some() && now != before.limits.iter().find(|x| x.label == label)
        };
        l.retain(|x| !moved(&x.label));
        if l.is_empty() {
            live.remove(&a.number);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nueva_ofrece_los_proyectos_visibles_que_existen() {
        let at = |project: &str, cwd: PathBuf| Session { cwd, ..session("t", project) };
        let temp = std::env::temp_dir().join("prueba-1");
        let all = [at("prueba-1", temp.clone()), at("web", "/borrada".into()), at("web", "/w".into()), at("Tienda", "/t".into()), at("web", "/w2".into())];
        let names = |shown: &[&str], text: &str| {
            let shown = shown.iter().map(|s| s.to_string()).collect();
            new_folders(&all, &shown, text, |p| p != Path::new("/borrada")).into_iter().map(|(n, d)| format!("{n} {}", d.display())).collect::<Vec<_>>()
        };
        assert_eq!(names(&[], ""), ["web /w", "Tienda /t"], "sin las carpetas temporales, una vez cada proyecto");
        assert_eq!(names(&["Tienda"], ""), ["Tienda /t"], "solo los visibles");
        assert_eq!(names(&["prueba-1"], ""), [format!("prueba-1 {}", temp.display())], "uno temporal, si se elige");
        assert_eq!(names(&[], "tien"), ["Tienda /t"]);
        assert_eq!(names(&[], "~/dev/x").len(), 2, "una ruta no filtra");
    }

    #[test]
    fn los_lanzadores_llevan_codex_en_los_dos_sistemas() {
        let names: Vec<_> = launchers().map(|(n, _)| n).collect();
        let expected: &[&str] = if cfg!(windows) { &["Claude", "Codex", "PowerShell"] } else { &["Claude", "Codex", "fish"] };
        assert_eq!(names, expected);
    }

    #[test]
    fn new_session_id_es_un_uuid_v4() {
        let a = new_session_id();
        let b = new_session_id();
        assert_ne!(a, b);
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.iter().map(|p| p.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        assert!(parts[2].starts_with('4'));
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
        assert!(a.chars().all(|c| c == '-' || c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn una_cifra_nueva_de_cswap_manda_sobre_la_del_chat() {
        let l = |label: &str, percent| crate::usage::Limit { label: label.into(), percent, resets_at: None };
        let acc = |limits, stale| crate::accounts::Account { number: 1, email: "a".into(), alias: None, plan: None, active: true, limits, stale };
        let old = [acc(vec![l("Semanal (7 días)", 5.0)], false)];
        let mut live = HashMap::from([(1, vec![l("Sesión (5 h)", 4.0), l("Semanal (7 días)", 17.0)])]);
        expire_live_usage(&mut live, &old, &old);
        assert_eq!(live[&1].len(), 2, "sin cifras nuevas de cswap, manda el chat");
        expire_live_usage(&mut live, &old, &[acc(vec![l("Semanal (7 días)", 30.0)], true)]);
        assert_eq!(live[&1].len(), 2, "el último bueno guardado no es una cifra nueva");
        expire_live_usage(&mut live, &old, &[acc(vec![l("Semanal (7 días)", 30.0)], false)]);
        assert_eq!(live[&1], vec![l("Sesión (5 h)", 4.0)], "la semanal la da cswap; la de 5 h, que cswap no trae, el chat");
    }

    #[test]
    fn el_uso_del_chat_manda_sobre_el_de_cswap() {
        let l = |label: &str, percent| crate::usage::Limit { label: label.into(), percent, resets_at: None };
        let base = [l("Sesión (5 h)", 0.0), l("Semanal (7 días)", 5.0), l("Fable (7 días)", 0.0)];
        let merged = merge_limits(&base, &[l("Sesión (5 h)", 4.0), l("Semanal (7 días)", 17.0)]);
        assert_eq!(merged.iter().map(|x| x.percent).collect::<Vec<_>>(), [4.0, 17.0, 0.0], "los del chat sustituyen; el resto se queda");
        assert_eq!(merge_limits(&[], &[l("Sesión (5 h)", 4.0)]).len(), 1, "sin datos de cswap, los del chat");
    }
    use std::time::{Duration, SystemTime};

    fn session(title: &str, project: &str) -> Session {
        Session {
            agent: Agent::Claude,
            id: "id".into(),
            cwd: "/x".into(),
            project: project.into(),
            title: title.into(),
            last_activity: SystemTime::now(),
            cache: None,
            preview: None,
        }
    }

    fn named(id: &str, title: &str, project: &str) -> Session {
        Session { id: id.into(), ..session(title, project) }
    }

    #[test]
    fn teclas_que_caben() {
        assert_eq!(fit_keys(&[10.0, 20.0, 30.0], 120.0, &[2, 1]), (vec![0, 1, 2], 2.0));
        assert_eq!(fit_keys(&[10.0, 20.0, 30.0], 45.0, &[2, 1]), (vec![0, 1], 1.5));
        assert_eq!(fit_keys(&[10.0, 20.0, 30.0], 5.0, &[2, 1]), (vec![0], 0.5));
    }

    #[test]
    fn color_por_gravedad() {
        let p = crate::themes::palette(&crate::config::Theme::default());
        assert_eq!(gravity(85.0, &p), p.alert);
        assert_eq!(gravity(60.0, &p), p.wait);
        assert_eq!(gravity(59.9, &p), p.ok);
    }

    #[test]
    fn alturas_y_rango_visible() {
        let items = [Item::Open(1), Item::Row(0), Item::Header("a".into(), 1, true), Item::Row(1), Item::Row(2)];
        let o = offsets(&items, 40.0, 24.0);
        assert_eq!(o, [0.0, 24.0, 64.0, 88.0, 128.0, 168.0]);
        assert_eq!(visible(&o, 30.0, 90.0), 1..4);
        assert_eq!(visible(&o, 0.0, 24.0), 0..1);
    }

    #[test]
    fn medidor_de_htop() {
        assert_eq!(meter(48.0, 20), (10, 10));
        assert_eq!(meter(0.0, 20), (0, 20));
        assert_eq!(meter(150.0, 20), (20, 0));
    }

    #[test]
    fn la_letra_monoespaciada_trae_los_signos_de_terminal() {
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        let font = egui::FontId::monospace(TEXT);
        for c in ['▮', '▯', '─', '●', '○', '▌', '⇧', '█', '░', 'Ú', 'Ó', '▓', '↑', '↓', '›', '⇥'] {
            assert!(ctx.fonts_mut(|f| f.has_glyph(&font, c)), "falta {c} en la letra monoespaciada");
        }
    }

    #[test]
    fn teclas_con_los_atajos_reales() {
        use crate::actions::Action;
        assert_eq!(key_label(Action::NewChat), "⇧^N");
        assert_eq!(key_label(Action::SearchSessions), "^K");
        assert_eq!(key_label(Action::ToggleSidebar), "⇧^B");
    }

    #[test]
    fn alturas_de_la_skin() {
        let items = vec![Item::Open(1), Item::Row(0), Item::Row(1)];
        assert_eq!(offsets(&items, 60.0, 30.0), vec![0.0, 30.0, 90.0, 150.0]);
    }

    #[test]
    fn la_caja_de_pixel_cabe_en_su_fila() {
        let t = crate::themes::by_name("Noctalia").unwrap();
        let c = crate::skins::chrome(Skin::Pixel, &t, &crate::themes::palette(&t));
        let slot = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(270.0, c.row_h));
        let r = pixel_rect(slot);
        assert!(r.max.y + PIXEL_SHADOW + S1 <= slot.max.y && r.max.x + PIXEL_SHADOW + S2 <= slot.max.x, "la sombra y el hueco caben en la fila");
        // Dos líneas (20 px la primera y 16 la segunda) más el borde y `S1` arriba y abajo.
        assert!(r.height() - 2.0 * (PIXEL_BORDER + S1) >= 36.0, "el contenido cabe en la caja: {}", r.height());
    }

    #[test]
    fn cambiar_las_alturas_marca_dirty() {
        let mut sb = Sidebar::for_test();
        sb.dirty = false;
        sb.set_heights(60.0, 30.0);
        assert!(sb.dirty);
        sb.dirty = false;
        sb.set_heights(60.0, 30.0);
        assert!(!sb.dirty);
    }

    #[test]
    fn rango_visible_en_los_bordes() {
        let o = offsets(&[Item::Row(0), Item::Row(1)], 40.0, 24.0);
        assert_eq!(visible(&o, 500.0, 600.0).len(), 0, "desplazada más allá del final");
        assert_eq!(visible(&offsets(&[], 40.0, 24.0), 0.0, 100.0), 0..0, "lista vacía");
        assert_eq!(visible(&o, -10.0, 1.0), 0..1);
    }

    #[test]
    fn segunda_linea_de_la_fila() {
        use crate::live::WaitReason;
        assert_eq!(status_line(&Status::Running { action: Some("Edit viewer.rs".into()) }), ("Edit viewer.rs".into(), Tone::Agent));
        assert_eq!(status_line(&Status::Running { action: None }), ("corriendo".into(), Tone::Agent));
        assert_eq!(
            status_line(&Status::Waiting(WaitReason::Permission("Claude needs your permission to use Bash".into()))),
            ("esperando permiso: Bash".into(), Tone::Wait)
        );
        assert_eq!(status_line(&Status::Waiting(WaitReason::YourTurn)), ("tu turno".into(), Tone::Wait));
        assert_eq!(status_line(&Status::Closed), ("cerrada".into(), Tone::Weak));
        assert_eq!(status_line(&Status::NoData), (String::new(), Tone::Weak));
    }

    #[test]
    fn linea_de_una_sesion_parada_por_un_error() {
        assert_eq!(failure_line("rate_limit", Some(2), Some("15:40")), "límite hasta 15:40 (cuenta 2)");
        assert_eq!(failure_line("rate_limit", None, None), "límite");
        assert_eq!(failure_line("authentication_failed", Some(3), None), "pide /login · cuenta 3");
        assert_eq!(failure_line("authentication_failed", None, None), "pide /login");
        assert_eq!(failure_line("billing_error", Some(1), None), "error de facturación (cuenta 1)");
        assert_eq!(failure_line("max_output_tokens", Some(1), None), "error: max_output_tokens", "un error que no es de la cuenta no la nombra");
        assert_eq!(status_line(&Status::Waiting(WaitReason::Failed("rate_limit: 429".into()))), ("límite".into(), Tone::Wait));
        assert_eq!(retro_tag(&Status::Waiting(WaitReason::Failed("rate_limit: 429".into()))), "[LIM]");
        assert_eq!(retro_tag(&Status::Waiting(WaitReason::Failed("authentication_failed".into()))), "[LOG]");
        assert_eq!(retro_tag(&Status::Waiting(WaitReason::Failed("server_error".into()))), "[ERR]");
    }

    #[test]
    fn reinicio_del_limite_agotado() {
        use crate::usage::Limit;
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let at = |s: u64| Some(now + Duration::from_secs(s));
        let limit = |percent: f32, resets_at| Limit { label: "x".into(), percent, resets_at };
        assert_eq!(limit_reset_at(&[limit(100.0, at(600)), limit(40.0, at(9_000))], now), at(600), "solo los agotados");
        assert_eq!(limit_reset_at(&[limit(100.0, at(600)), limit(99.5, at(3_600))], now), at(3_600), "el más tardío");
        assert_eq!(limit_reset_at(&[limit(100.0, Some(now - Duration::from_secs(5)))], now), None, "ya se reinició");
        assert_eq!(limit_reset_at(&[limit(80.0, at(600))], now), None, "ninguno agotado");
    }

    #[test]
    fn la_herramienta_colgada_manda_en_la_segunda_linea() {
        let run = Status::Running { action: Some("Bash npm run dev".into()) };
        assert_eq!(second_line(&run, Some("Bash lleva 12 min: npm run dev")), ("Bash lleva 12 min: npm run dev".into(), Tone::Wait));
        assert_eq!(second_line(&run, None), ("Bash npm run dev".into(), Tone::Agent));
    }

    #[test]
    fn etiquetas_de_retro() {
        use crate::live::WaitReason;
        assert_eq!(retro_tag(&Status::Waiting(WaitReason::YourTurn)), "[TÚ ]");
        assert_eq!(retro_tag(&Status::Waiting(WaitReason::Permission("Claude needs your permission to use Bash".into()))), "[PRM]");
        assert_eq!(retro_tag(&Status::Running { action: None }), "[RUN]");
        assert_eq!(retro_tag(&Status::Closed), "[OFF]");
        assert_eq!(retro_tag(&Status::NoData), "[ ? ]");
    }

    #[test]
    fn texto_de_cache() {
        let line = |s, r, t| cache_line(Some(Duration::from_secs(s)), r, t);
        assert_eq!(line(42 * 60, Some("≈2,15 $"), true), Some(("caché 42 min".into(), None)), "quedan más de 10 min");
        assert_eq!(line(59, None, true), Some(("caché 1 min".into(), None)), "contexto pequeño: sin coste, sin aviso");
        assert_eq!(line(8 * 60, Some("≈2,15 $"), true), Some(("caché 8 min".into(), Some("después ≈2,15 $".into()))));
        assert_eq!(line(8 * 60, Some("≈2,15 $"), false), Some(("caché 8 min".into(), None)), "solo en «tu turno»");
        assert_eq!(cache_line(None, Some("≈2,15 $"), true), None);
    }

    #[test]
    fn textos_de_coste() {
        let info = |context, model: &str| CacheInfo {
            last_request: SystemTime::UNIX_EPOCH,
            ttl: Duration::from_secs(3600),
            context,
            model: model.into(),
        };
        let big = cost_text(&info(269_000, "claude-opus-5-5"));
        assert_eq!(big.rewrite.as_deref(), Some("≈2,15 $"));
        assert_eq!(cost_text(&info(300_000, "modelo-inventado")), CostText { ctx: Some("ctx 300k".into()), rewrite: None });
        assert_eq!(big.ctx.as_deref(), Some("ctx 269k"));
        let mid = cost_text(&info(150_000, "claude-opus-5-5"));
        assert_eq!((mid.ctx, mid.rewrite.as_deref()), (None, Some("≈1,20 $")));
        assert_eq!(cost_text(&info(50_000, "claude-opus-5-5")), CostText { ctx: None, rewrite: None });
    }

    #[test]
    fn tareas_bajo_su_proyecto_aunque_este_plegado() {
        let row = |name: &str, group: &str| crate::task_view::TaskRow {
            key: format!("p/{name}"),
            group: group.into(),
            name: format!("tarea/{name}"),
            text: String::new(),
            tone: Tone::Weak,
            tag: "[TAR]",
            busy: false,
        };
        let tasks = [row("a", "web"), row("b", "api"), row("c", "web")];
        let items = vec![Item::Open(1), Item::Row(0), Item::Header("web".into(), 0, false), Item::Archived(1, true), Item::Row(1)];
        assert_eq!(
            with_tasks(items.clone(), &tasks, ""),
            [
                Item::Open(1),
                Item::Row(0),
                Item::Header("api".into(), 0, true),
                Item::Task(1),
                Item::Header("web".into(), 0, false),
                Item::Task(0),
                Item::Task(2),
                Item::Archived(1, true),
                Item::Row(1)
            ]
        );
        assert_eq!(with_tasks(vec![], &tasks[1..2], ""), [Item::Header("api".into(), 0, true), Item::Task(0)], "lista vacía");
        assert_eq!(with_tasks(items.clone(), &tasks, "tarea/c"), [&items[..3], &[Item::Task(2)], &items[3..]].concat(), "búsqueda");
        assert_eq!(with_tasks(items.clone(), &[], ""), items);
    }

    #[test]
    fn lista_plana_con_grupos_plegados() {
        let all = vec![named("a1", "uno", "a"), named("b1", "dos", "b"), named("a2", "tres", "a")];
        let none = HashSet::new();
        let expanded: HashSet<String> = ["a".to_string()].into();
        let items = build_items(&all, &none, "", &expanded, &none, &HashMap::new(), &HashMap::new(), true, &[]);
        assert_eq!(items, [Item::Header("a".into(), 0, true), Item::Row(0), Item::Row(2), Item::Header("b".into(), 0, false)]);
    }

    #[test]
    fn lista_plana_busqueda_abre_todo_y_archivo_filtra() {
        let all = vec![named("a1", "uno", "a"), named("b1", "dos", "b"), named("a2", "tres", "a")];
        let archived: HashSet<String> = ["a1".to_string()].into();
        let none = HashSet::new();
        assert_eq!(
            build_items(&all, &archived, "", &none, &none, &HashMap::new(), &HashMap::new(), true, &[]),
            [Item::Header("b".into(), 0, false), Item::Header("a".into(), 0, false), Item::Archived(1, true), Item::Row(0)],
            "el grupo con la sesión visible más reciente va primero; las archivadas, al final y desplegadas"
        );
        assert_eq!(build_items(&all, &archived, "tres", &none, &none, &HashMap::new(), &HashMap::new(), true, &[]), [Item::Header("a".into(), 0, true), Item::Row(2)]);
        assert_eq!(
            build_items(&all, &archived, "", &none, &none, &HashMap::new(), &HashMap::new(), false, &[]),
            [Item::Header("b".into(), 0, false), Item::Header("a".into(), 0, false), Item::Archived(1, false)],
            "la sección de archivadas se puede plegar"
        );
    }

    #[test]
    fn abiertas_arriba_en_orden_y_sin_repetir() {
        let all = vec![named("a1", "uno", "a"), named("a2", "dos", "a"), named("b1", "tres", "b")];
        let none = HashSet::new();
        let expanded: HashSet<String> = ["a".to_string(), "b".to_string()].into();
        let open = ["b1".to_string(), "a2".to_string(), "b1".to_string(), "fuera".to_string()];
        assert_eq!(
            build_items(&all, &none, "", &expanded, &none, &HashMap::new(), &HashMap::new(), true, &open),
            [Item::Open(2), Item::Row(2), Item::Row(1), Item::Header("a".into(), 0, true), Item::Row(0)],
            "b se queda sin filas y no pinta cabecera; «fuera» no está en la lista y se ignora"
        );
    }

    #[test]
    fn abiertas_se_filtran_con_la_busqueda() {
        let all = vec![named("a1", "uno", "a"), named("a2", "dos", "a"), named("b1", "tres", "b")];
        let none = HashSet::new();
        let open = ["a1".to_string(), "b1".to_string()];
        assert_eq!(
            build_items(&all, &none, "tres", &none, &none, &HashMap::new(), &HashMap::new(), true, &open),
            [Item::Open(1), Item::Row(2)]
        );
    }

    #[test]
    fn abiertas_incluye_archivadas_y_proyectos_ocultos() {
        let all = vec![named("a1", "uno", "a"), named("b1", "dos", "b")];
        let archived: HashSet<String> = ["a1".to_string()].into();
        let shown: HashSet<String> = ["b".to_string()].into();
        let none = HashSet::new();
        let open = ["a1".to_string()];
        assert_eq!(
            build_items(&all, &archived, "", &none, &shown, &HashMap::new(), &HashMap::new(), true, &open),
            [Item::Open(1), Item::Row(0), Item::Header("b".into(), 0, false)],
            "a1 solo sale en «Abiertas»: ni «Archivadas» ni el proyecto oculto la repiten"
        );
    }

    #[test]
    fn solo_los_proyectos_elegidos() {
        let all = vec![named("a1", "uno", "a"), named("b1", "dos", "b"), named("c1", "tres", "c")];
        let none = HashSet::new();
        let shown: HashSet<String> = ["a".to_string(), "c".to_string()].into();
        let items = build_items(&all, &none, "", &none, &shown, &HashMap::new(), &HashMap::new(), true, &[]);
        assert_eq!(items, [Item::Header("a".into(), 0, false), Item::Header("c".into(), 0, false)]);
        let items = build_items(&all, &none, "dos", &none, &shown, &HashMap::new(), &HashMap::new(), true, &[]);
        assert!(items.is_empty(), "la búsqueda tampoco enseña proyectos ocultos");
    }

    #[test]
    fn archivadas_respetan_proyectos_y_busqueda() {
        let all = vec![named("a1", "uno", "a"), named("b1", "dos", "b"), named("a2", "tres", "a")];
        let archived: HashSet<String> = ["a1".to_string(), "b1".to_string()].into();
        let shown: HashSet<String> = ["a".to_string()].into();
        let none = HashSet::new();
        assert_eq!(
            build_items(&all, &archived, "", &none, &shown, &HashMap::new(), &HashMap::new(), true, &[]),
            [Item::Header("a".into(), 0, false), Item::Archived(1, true), Item::Row(0)],
            "una archivada de un proyecto oculto no sale"
        );
        assert_eq!(build_items(&all, &archived, "dos", &none, &none, &HashMap::new(), &HashMap::new(), true, &[]), [Item::Archived(1, true), Item::Row(1)]);
    }

    #[test]
    fn texto_de_un_limite() {
        let now = SystemTime::now();
        let l = |pct: f32, secs: i64| crate::usage::Limit {
            label: "x".into(),
            percent: pct,
            resets_at: Some(if secs >= 0 { now + Duration::from_secs(secs as u64) } else { now - Duration::from_secs((-secs) as u64) }),
        };
        assert_eq!(limit_percent(&l(36.4, 600), now), "37 %", "redondeo hacia arriba, como VS Code");
        assert_eq!(limit_percent(&l(100.0, -60), now), "—", "si la ventana ya se reinició, el porcentaje viejo no vale");
        assert!(limit_reset(&l(10.0, -60), now).contains("reinici"));
    }

    #[test]
    fn tooltip_de_la_linea_plegada() {
        let now = SystemTime::now();
        let l = |label: &str, secs: u64| crate::usage::Limit { label: label.into(), percent: 10.0, resets_at: Some(now + Duration::from_secs(secs)) };
        let (five, week) = (l("Sesión", 600), l("Semanal", 86_400 * 3));
        let tip = resets_tooltip(&[Some(&five), Some(&week)], now);
        assert_eq!(tip.lines().count(), 2, "una línea por límite");
        assert!(tip.starts_with("Sesión: Se reinicia") && tip.contains("\nSemanal: Se reinicia"));
        assert_eq!(resets_tooltip(&[None, None], now), "", "sin límites no hay tooltip");
    }

    #[test]
    fn orden_esperando_primero() {
        let all = vec![named("a1", "uno", "a"), named("a2", "dos", "a"), named("a3", "tres", "a")];
        let none = HashSet::new();
        let expanded: HashSet<String> = ["a".to_string()].into();
        let waiting: HashMap<String, Status> = [("a3".to_string(), Status::Waiting(WaitReason::YourTurn))].into();
        let items = build_items(&all, &none, "", &expanded, &none, &HashMap::new(), &waiting, true, &[]);
        assert_eq!(items, [Item::Header("a".into(), 1, true), Item::Row(2), Item::Row(0), Item::Row(1)]);
    }

    #[test]
    fn cabecera_cuenta_activas() {
        let all = vec![named("a1", "uno", "a"), named("a2", "dos", "a"), named("a3", "tres", "a"), named("b1", "cuatro", "b")];
        let status: HashMap<String, Status> = [
            ("a1".to_string(), Status::Running { action: None }),
            ("a2".to_string(), Status::Waiting(WaitReason::YourTurn)),
            ("a3".to_string(), Status::Closed),
            ("b1".to_string(), Status::NoData),
        ]
        .into();
        let none = HashSet::new();
        let items = build_items(&all, &none, "", &none, &none, &HashMap::new(), &status, true, &[]);
        assert_eq!(items, [Item::Header("a".into(), 2, false), Item::Header("b".into(), 0, false)], "plegados, y cuentan igual");
    }

    #[test]
    fn tiempo_relativo() {
        let now = SystemTime::now();
        let before = |s: u64| now - Duration::from_secs(s);
        assert_eq!(ago(now, before(10)), "ahora");
        assert_eq!(ago(now, before(3 * 60)), "3 min");
        assert_eq!(ago(now, before(2 * 3600 + 5)), "2 h");
        assert_eq!(ago(now, before(30 * 3600)), "ayer");
        assert_eq!(ago(now, now + Duration::from_secs(5)), "ahora", "una fecha futura no rompe nada");
        assert_eq!(ago(now, before(5 * 86400)).len(), 5, "más antiguo: dd/mm");
    }

    #[test]
    fn buscador_por_titulo_y_proyecto() {
        let s = session("Métricas de conversión", "mi-proyecto");
        assert!(matches_query(&s, None, ""));
        assert!(matches_query(&s, None, "MI-PROYECTO"));
        assert!(matches_query(&s, None, "métricas"));
        assert!(matches_query(&s, None, "MÉTRICAS"));
        assert!(!matches_query(&s, None, "shopify"));
    }

    #[test]
    fn alias_sustituye_al_titulo_y_se_busca() {
        let s = named("a1", "título original", "p");
        let aliases: HashMap<String, String> = [("a1".to_string(), "Mi alias".to_string())].into();
        assert_eq!(shown_title(&s, &aliases), "Mi alias");
        assert_eq!(shown_title(&s, &HashMap::new()), "título original");
        assert!(matches_query(&s, Some("Mi alias"), "ALIAS"));
        assert!(matches_query(&s, Some("Mi alias"), "original"), "el título original también se busca");
        assert!(!matches_query(&s, None, "alias"));
        let all = vec![s, named("b1", "otra", "p")];
        let none = HashSet::new();
        assert_eq!(build_items(&all, &none, "mi alias", &none, &none, &aliases, &HashMap::new(), true, &[]), [Item::Header("p".into(), 0, true), Item::Row(0)]);
    }

    #[test]
    fn sesiones_de_mas_de_n_dias_de_un_proyecto() {
        let now = SystemTime::now();
        let at = |id: &str, project: &str, days: u64| Session { last_activity: now - Duration::from_secs(days * 86400 + 60), ..named(id, "t", project) };
        let all = vec![at("nueva", "a", 1), at("vieja", "a", 6), at("otra", "b", 9), at("justo", "a", 5), at("antigua", "a", 30)];
        assert_eq!(older_than(&all, "a", 5, now), ["vieja", "justo", "antigua"]);
        assert!(older_than(&all, "c", 5, now).is_empty());
    }

    #[test]
    fn confirmar_si_actividad_reciente() {
        let now = SystemTime::now();
        let none = Status::NoData;
        assert!(needs_confirm(now, now - Duration::from_secs(30), &none));
        assert!(!needs_confirm(now, now - Duration::from_secs(5 * 60), &none));
        // Cerrada (SessionEnd o PID muerto): ningún proceso la usa, no hay que preguntar.
        assert!(!needs_confirm(now, now - Duration::from_secs(30), &Status::Closed));
        assert!(needs_confirm(now, now - Duration::from_secs(30), &Status::Waiting(WaitReason::YourTurn)));
    }

    #[test]
    fn id_de_sesion_nueva() {
        let (a, b) = (new_session_id(), new_session_id());
        assert_eq!(a.len(), 36);
        assert_eq!(a.matches('-').count(), 4);
        assert_ne!(a, b);
    }
}
