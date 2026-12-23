//! Ventana de Arusty: bucle de winit, wgpu, egui y los paneles de terminal.

use crate::actions::{self, Action};
use crate::config::{Config, Rgb};
use crate::grid::{self, Snapshot};
use crate::input::{self, Mods};
use crate::layout::{self, Dir, PaneId, Tab};
use crate::links;
use crate::chat_view::{ChatAction, ChatPane, Launch};
use crate::conversation_view::{pix, ConvAction};
use crate::skins::PIXEL_BORDER;
use crate::pane::{Body, Pane, PaneEvent};
use crate::render::{TermCallback, TermResources};
use crate::restore::{self, SavedPane};
use crate::search::{self, Search};
use crate::sessions::{self, Session};
use crate::sidebar::{self, Sidebar, SidebarAction};
use crate::store::Store;
use crate::themes::{self, scale::{LINE, RADIUS, S1, S2, S3, SMALL, TEXT}};
use crate::viewer::{Viewer, ViewerAction};
use crate::viewer_head::Mode;
use stats::Agent;
// Entornos por panel: sus métodos de `App` van en `app_envs.rs`.
#[path = "app_envs.rs"]
mod app_envs;
use app_envs::EnvChoice;
// Recetas: sus métodos de `App` van en `app_recipes.rs`.
#[path = "app_recipes.rs"]
mod app_recipes;
// Ahorro de tokens: «Carga inicial», tarjeta de sesión fría y «Compactar la sesión…» van en `app_savings.rs`.
#[path = "app_savings.rs"]
mod app_savings;
// Puente del móvil: arrancarlo, pararlo y su tarjeta van en `app_phone.rs`.
#[path = "app_phone.rs"]
mod app_phone;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::CursorShape;
use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use winit::application::ApplicationHandler;
use std::time::{Duration, Instant, SystemTime};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
#[cfg(unix)]
use winit::platform::wayland::WindowAttributesExtWayland;
use winit::window::{Window, WindowId};

#[derive(Debug)]
pub enum UserEvent {
    Pane(PaneEvent),
    /// La barra lateral tiene una lista de sesiones nueva.
    Sessions,
    /// Evento de un hook de Claude Code o de Codex, recibido por el socket.
    // En Windows no llega ninguno hasta la fase 2 (sin canal de hooks).
    #[cfg_attr(windows, allow(dead_code))]
    Hook(Box<crate::live::HookEvent>),
    /// «Ir» pulsado en la notificación: sesión y token de xdg-activation, si `notify-send` lo dio.
    Focus(String, Option<String>),
    /// El hilo de lectura de transcripts encontró sesiones interrumpidas con Esc: `(sesión, since)`.
    Interrupted(Vec<(String, u64)>),
    /// El hilo de recursos leyó el consumo de los paneles que tienen scope.
    Resources(Vec<(PaneId, crate::resources::Usage)>),
    /// Un chat tiene algo nuevo (historial o eventos de su `claude`).
    Chat(PaneId),
    /// El proceso anterior de un panel entre chat y consola ya salió: se lanza el nuevo.
    Switch(PaneId),
    /// El hilo de «Copiar rápido» leyó `copiar.toml`.
    QuickCopy,
    /// El Lienzo tiene una imagen o una respuesta nueva: solo se redibuja.
    Lienzo,
    /// Un módulo tiene datos nuevos. Con 0 (ningún panel), el hilo de la paleta leyó la lista de módulos.
    Module(PaneId),
    /// El hijo `arusty --stats-json` de la ventana «Estadísticas de uso» acabó.
    Stats,
    /// El hilo de los entornos (`envs::watch`) releyó `entornos.toml` o la caducidad SSO y algo cambió.
    Envs,
    /// Una tarea en worktree tiene algo nuevo: salida de una orden, una orden acabada o lo que leyó un hilo de git.
    Tasks,
    /// Petición de la API local (`arusty ctl`, `arusty mcp`) por `arusty-ctl.sock` (`ctl.rs`).
    Ctl(Box<crate::ctl::CtlCall>),
    /// Una receta tiene algo nuevo (salida de un paso o el fichero releído). Con 0, el hilo de la paleta leyó la lista.
    Recipe(PaneId),
    /// El hilo `arusty-reglas` leyó `reglas.toml`: las reglas buenas y un error por regla rota (`rules::parse`).
    Rules(Vec<crate::rules::Rule>, Vec<String>),
    /// El puente del móvil de esa vez (`App::phone_gen`) salió, con la última línea de su stderr.
    PhoneEnded(u64, Option<String>),
}

/// Lo elegido en la paleta: una acción o un módulo (su `.toml`).
#[derive(Clone)]
enum PaletteChoice {
    Action(Action),
    Module(PathBuf),
    /// Entorno de la pestaña, «aws sso login» o editar `entornos.toml` (`app_envs.rs`).
    Env(EnvChoice),
    /// Receta (su `.md`).
    Recipe(PathBuf),
}

/// La lista de «Copiar rápido» abierta. `items` lo rellena un hilo al abrirla: `None` mientras lee.
struct QuickCopy {
    items: Arc<Mutex<Option<crate::quick_copy::Loaded>>>,
    /// Guardado de una entrada nueva; lo actualiza el hilo que escribe.
    saving: Arc<Mutex<Saving>>,
    /// Formulario de «+ Nuevo» abierto: nombre y valor. Sigue abierto hasta que el hilo escribe bien.
    form: Option<(String, String)>,
    /// Panel junto al que se abre: sobre su botón 📋 si es un chat.
    pane: Option<PaneId>,
}

/// Estado del guardado de «+ Nuevo». Con `Busy`, «Guardar» está desactivado: dos guardados seguidos con el mismo
/// nombre escribirían dos bloques.
#[derive(Clone, Default, PartialEq)]
enum Saving {
    #[default]
    Idle,
    Busy,
    Failed(String),
    Done,
}

/// Lee `copiar.toml` en un hilo (el hilo principal no hace E/S), deja el resultado en `items` y avisa con `UserEvent::QuickCopy`.
fn load_quick_copy(items: Arc<Mutex<Option<crate::quick_copy::Loaded>>>, proxy: EventLoopProxy<UserEvent>) {
    let proxy = Mutex::new(proxy);
    std::thread::spawn(move || {
        let loaded = crate::quick_copy::load(&crate::quick_copy::path());
        if let Ok(mut d) = items.lock() {
            *d = Some(loaded);
        }
        let _ = proxy.lock().map(|p| p.send_event(UserEvent::QuickCopy));
    });
}

/// Lo pulsado en la lista de «Copiar rápido» en un frame: el valor elegido y el formulario de «+ Nuevo».
#[derive(Default)]
struct QuickCopyClicks {
    chosen: Option<String>,
    save: bool,
    cancel: bool,
}

/// La lista de «Copiar rápido» y, con `form`, el formulario de «+ Nuevo», con la skin de `look`: en «Clásico» y
/// «Terminal», un marco fino y recto con letra monoespaciada (en «Clásico» la fila bajo el ratón va en vídeo inverso,
/// por `skins::visuals`); en «Retro» y «Píxel», la tarjeta del chat (`chat_view::card`). Nunca enseña los valores.
fn quick_copy_ui(
    ui: &mut egui::Ui,
    (theme, pal, look): (&crate::config::Theme, &themes::Palette, &crate::skins::Look),
    items: &Option<crate::quick_copy::Loaded>,
    error: Option<&str>,
    busy: bool,
    form: &mut Option<(String, String)>,
) -> QuickCopyClicks {
    use crate::module_view::{button, caption};
    use crate::skins::Skin;
    let mut out = QuickCopyClicks::default();
    let (name_id, value_id) = (egui::Id::unique("copiar-nombre"), egui::Id::unique("copiar-valor"));
    let pixel = look.skin.is_pixel();
    // En «Píxel» los rótulos van en mayúsculas, como el resto de su letra de píxeles; en «Retro» los pone `caption`.
    let label = |t: &str| if pixel { t.to_uppercase() } else { t.to_string() };
    let red = crate::viewer::rgb(look.error);
    let mut body = |ui: &mut egui::Ui| {
        // Ancho fijo: las filas ocupan `available_width`, y sin tope la lista crecía hasta el borde.
        // En «Píxel» un poco más ancho: su letra es más ancha.
        ui.set_width(if pixel { QUICK_COPY_PIXEL_W } else { QUICK_COPY_W });
        match items {
            None => {
                ui.weak(caption(look, "Leyendo…"));
            }
            Some(Err(e)) => {
                ui.colored_label(red, e);
            }
            Some(Ok(list)) if list.is_empty() => {
                ui.weak(caption(look, "Aún no hay nada en copiar.toml"));
            }
            Some(Ok(list)) => {
                for item in list {
                    let row = if pixel {
                        pixel_row(ui, &item.nombre, crate::viewer::rgb(look.fg))
                    } else {
                        ui.add(egui::Button::selectable(false, caption(look, &item.nombre)).min_size(egui::vec2(ui.available_width(), TEXT + 2.0 * S1)))
                    };
                    if row.clicked() {
                        out.chosen = Some(item.valor.clone());
                    }
                }
            }
        }
        if let Some(e) = error {
            ui.colored_label(red, e);
        }
        ui.separator();
        let Some((name, value)) = form else {
            // Las entradas se añaden aquí; `copiar.toml` se puede seguir editando a mano.
            if button(ui, look, &label("+ Nuevo"), true).clicked() {
                *form = Some(Default::default());
                ui.memory_mut(|m| m.request_focus(name_id));
            }
            return;
        };
        let enter = |ui: &egui::Ui, r: &egui::Response| r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let w = ui.available_width();
        let r = ui.add(egui::TextEdit::singleline(name).id(name_id).hint_text(caption(look, &label("Nombre"))).desired_width(w));
        if enter(ui, &r) {
            ui.memory_mut(|m| m.request_focus(value_id));
        }
        let exists = matches!(items, Some(Ok(list)) if list.iter().any(|i| i.nombre == name.trim()));
        if exists {
            ui.colored_label(red, caption(look, "Ya existe"));
        }
        let r = ui.add(egui::TextEdit::singleline(value).id(value_id).password(true).hint_text(caption(look, &label("Valor"))).desired_width(w));
        let ready = !busy && !name.trim().is_empty() && !value.is_empty() && !exists;
        let enter = enter(ui, &r);
        ui.horizontal(|ui| {
            out.save = button(ui, look, &label("Guardar"), ready).clicked() || (enter && ready);
            out.cancel = button(ui, look, &label("Cancelar"), true).clicked();
        });
    };
    match look.skin {
        Skin::Retro => crate::chat_view::card(ui, (theme, pal, look), crate::viewer::rgb(look.accent), body),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::chat_view::card(ui, (theme, pal, look), pix::USER_BORDER, body),
        Skin::Clasico | Skin::Terminal => {
            let border = if look.skin == Skin::Clasico { crate::viewer::rgb(crate::skins::blue(theme)) } else { pal.border };
            egui::Frame::NONE.fill(crate::viewer::rgb(look.bg)).stroke(Stroke::new(LINE, border)).inner_margin(egui::Margin::same(S1 as i8)).show(ui, |ui| {
                ui.style_mut().override_text_style = Some(egui::TextStyle::Monospace);
                body(ui)
            });
        }
    }
    out
}

/// Fila de «Píxel» de la lista de «Copiar rápido»: el nombre en letra de píxeles y, bajo el ratón, el fondo de la fila
/// elegida de sus menús.
fn pixel_row(ui: &mut egui::Ui, text: &str, fg: Color32) -> egui::Response {
    use crate::skins::PIXEL_PX;
    let h = crate::pixel_font::height(PIXEL_PX) + S2;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 0.0, pix::PIN_BG);
    }
    crate::pixel_font::paint(&ui.painter().with_clip_rect(rect), rect.min + egui::vec2(S1, S1), text, PIXEL_PX, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

struct Gfx {
    /// Portapapeles de Wayland con selección primaria; `None` fuera de Wayland. Va antes que `window`
    /// para soltarse antes: usa la conexión de Wayland de la ventana.
    #[cfg(unix)]
    clipboard: Option<smithay_clipboard::Clipboard>,
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    egui: egui::Context,
    egui_state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
}

pub struct App {
    config: Config,
    proxy: EventLoopProxy<UserEvent>,
    gfx: Option<Gfx>,
    panes: HashMap<PaneId, Pane>,
    /// Columnas y filas con las que se redimensionó cada panel la última vez.
    sizes: HashMap<PaneId, (u16, u16)>,
    tabs: Vec<Tab>,
    active: usize,
    /// Índice de la pestaña que se está arrastrando en la barra de pestañas.
    tab_drag: Option<usize>,
    /// Pestaña activa que la barra ya desplazó a la vista; si `active` cambia, la barra la trae otra vez.
    tab_scrolled: Option<usize>,
    next_id: PaneId,
    mods: Mods,
    font_pt: f32,
    /// Celda en píxeles físicos y factor de escala de la ventana. Se guardan aquí porque
    /// `frame` saca `gfx` de `App` mientras pinta.
    cell_px: (f32, f32),
    scale: f32,
    /// Zoom de egui (menú «Apariencia» → «Interfaz», `settings.ui_zoom`): chat, barra lateral y menús. La consola
    /// no crece con él; su letra es `font_pt`.
    zoom: f32,
    focused: bool,
    first_command: Vec<String>,
    /// Depuración: `ARUSTY_SCREENSHOT=fichero.ppm:ms` guarda el contenido de la ventana pasados `ms`
    /// milisegundos y cierra. Solo lee la propia ventana, nunca la pantalla.
    screenshot: Option<(PathBuf, std::time::Instant)>,
    exit_requested: bool,
    /// Posición del ratón en puntos de egui.
    cursor: Pos2,
    /// Zona de los paneles y rectángulo de cada panel en el último frame, en puntos.
    term_area: Rect,
    pane_rects: Vec<(PaneId, Rect)>,
    drag: Drag,
    /// Último clic: cuándo, dónde y cuántos seguidos (1, 2 o 3).
    last_click: (Instant, Pos2, u8),
    /// Fracción de línea acumulada de la rueda (los touchpads envían píxeles).
    wheel: f32,
    pub sidebar_visible: bool,
    /// Panel con foco y sesión que pidió la última pulsación de `Ctrl+Shift+Espacio` sin llegar a tener panel.
    last_waiting: Option<(Option<PaneId>, String)>,
    sidebar: Option<Sidebar>,
    db: PathBuf,
    profile: crate::profile::Profile,
    /// Redibujo diferido que pidió egui (por ejemplo, la cuenta atrás de la caché en la barra lateral).
    next_repaint: Option<Instant>,
    /// Estado en vivo de las sesiones (pieza 3).
    pub live: crate::live::LiveStates,
    /// Próxima comprobación de PID vivos y de interrupciones.
    next_live_check: Instant,
    /// Lista de sesiones vigiladas hacia el hilo que lee sus transcripts (se crea en `resumed`).
    tail_tx: Option<std::sync::mpsc::Sender<Vec<(String, PathBuf, u64)>>>,
    /// Última notificación de cada sesión, para no mandar más de una cada 30 s.
    notified: HashMap<String, Instant>,
    /// Sesiones base (`app_savings::base_key` → id de sesión), del ajuste `bases`.
    bases: HashMap<String, String>,
    /// Claves de `bases` cuyas sesiones nuevas parten de la base (ajuste `bases_auto`).
    bases_auto: HashSet<String>,
    /// Última petición de cada sesión de la que ya se avisó que su caché caduca (`check_cache`).
    cache_warned: HashMap<String, SystemTime>,
    /// Colores de la interfaz derivados del tema (incluye las claves `[theme]`). Se recalcula en `set_theme`.
    palette: themes::Palette,
    /// Tiempos de la barra lateral, de los paneles y del mapa de agentes en el frame en curso, para el perfil.
    stage_ms: [f32; 3],
    /// Ajustes del menú «Apariencia» (tabla `settings`). `None` si la base de datos no se abrió.
    settings: Option<Store>,
    /// Familias monoespaciadas instaladas, para el menú «Apariencia».
    font_families: Vec<String>,
    /// Ventana «Mapa de agentes»; `None` cerrada, y entonces no cuesta nada.
    agent_map: Option<crate::agent_map::AgentMap>,
    /// Ventana «Estadísticas de uso»; `None` cerrada, y entonces no cuesta nada.
    stats: Option<crate::stats_view::StatsView>,
    /// Depuración: `ARUSTY_ESTADISTICAS=<s>` cierra la ventana a los `s` segundos (para medir la RAM después).
    stats_close: Option<Instant>,
    /// Puente del móvil en marcha (`app_phone.rs`); `None` parado. Soltarlo lo para.
    phone: Option<crate::phone::Bridge>,
    /// Cuántas veces se arrancó el puente: `UserEvent::PhoneEnded` de uno ya parado no toca al nuevo.
    phone_gen: u64,
    /// Tarjeta del puente del móvil (URL o error); `None` cerrada.
    phone_card: Option<app_phone::PhoneCard>,
    /// Primer acceso de un móvil al puente, esperando «Aceptar» o «Rechazar»; `None` sin ninguno.
    phone_login: Option<app_phone::PhoneLogin>,
    /// Lo que el móvil ve cambiar; lo publica `publish_phone`.
    phone_board: Arc<crate::phone_feed::Board>,
    /// El móvil con sesión en el puente; `None` si no hay ninguno.
    phone_session: Option<app_phone::PhoneSession>,
    /// Ventana «Carga inicial» (`app_savings.rs`); `None` cerrada.
    inventory: Option<crate::inventory_view::InventoryView>,
    /// Chats que esperan a que la barra conozca su sesión para decidir la tarjeta de sesión fría
    /// (`App::check_cold`): panel, sesión y si se fuerza (`ARUSTY_FRIA`).
    cold_pending: Vec<(PaneId, String, bool)>,
    /// Lo que leen los hilos de la tarjeta de sesión fría; `App::poll_cold` lo pasa al chat.
    cold: (std::sync::mpsc::Sender<app_savings::Cold>, std::sync::mpsc::Receiver<app_savings::Cold>),
    /// Enlace bajo el ratón con `Ctrl` pulsado: panel, fila y enlace. Se calcula al pintar.
    link_hover: Option<(PaneId, u16, links::Link)>,
    /// Última fila analizada y sus enlaces. Solo se vuelve a analizar si cambia su contenido.
    link_row: Option<(PaneId, u16, Vec<grid::Cell>, Vec<links::Link>)>,
    /// Depuración: `ARUSTY_DEBUG_LINK=x,y` simula `Ctrl` pulsado con el ratón en ese punto (en puntos).
    debug_link: bool,
    /// Visor de ficheros (pieza 4). Se crea al abrirlo por primera vez y no se suelta al cerrarlo:
    /// así no se vuelven a cargar las sintaxis.
    viewer: Option<Viewer>,
    visor_visible: bool,
    /// Búsqueda en el historial de un panel (`Ctrl+Shift+F`); `None` con la barra cerrada, y entonces no cuesta nada.
    search: Option<Search>,
    /// Depuración: `ARUSTY_BUSCAR=<texto>` abre la búsqueda con ese texto 1,5 s después de arrancar
    /// (cuando el panel ya tiene salida).
    debug_search: Option<(Instant, String)>,
    /// Depuración: `ARUSTY_MARCAS=<órdenes>`. Cuándo toca el paso siguiente y las órdenes que escribir (`None`: ya
    /// escritas; toca saltar e imprimir).
    debug_marks: Option<(Instant, Option<String>)>,
    /// «Seguir al agente» (`settings.follow_agent`, empieza apagado): con el visor en modo Fichero, cada `Read`,
    /// `Edit`, `MultiEdit` o `Write` de la sesión del panel con foco abre su fichero en el visor (`on_hook`).
    follow_agent: bool,
    /// Selección rápida (`Ctrl+Shift+Q`) sobre un panel; `None` cerrada.
    quick_select: Option<crate::quick_select::QuickSelect>,
    /// Depuración: `ARUSTY_SELECCION=<ms>` abre la selección rápida en el panel con foco a esos milisegundos del arranque.
    debug_quick_select: Option<Instant>,
    /// Paleta de órdenes (`Ctrl+Shift+P`): texto escrito y fila elegida. `None` con la paleta cerrada.
    palette_open: Option<(String, usize)>,
    /// Acción elegida en la paleta: se ejecuta al acabar el frame, con la ventana ya devuelta a `gfx`.
    palette_run: Option<PaletteChoice>,
    /// Módulos de la carpeta (`modules::list`), para la paleta. Los rellena un hilo (`load_modules`).
    modules: Arc<Mutex<Vec<(String, PathBuf)>>>,
    /// Recetas de la carpeta (`recipes::list`), para la paleta. Las rellena un hilo (`load_recipes`).
    recipes: Arc<Mutex<Vec<(String, PathBuf)>>>,
    /// «Copiar rápido» (`Ctrl+Shift+Y`, botón 📋 del chat). `None` con la lista cerrada.
    quick_copy: Option<QuickCopy>,
    /// Cuándo copió algo «Copiar rápido» por última vez: durante `COPIED_FOR` el botón del chat enseña ✓.
    quick_copied: Option<Instant>,
    /// Esta instancia creó `arusty.sock` (ver `listen_hooks`) y lo borra al cerrarse.
    hook_socket: bool,
    /// Tope de `notificar` de la API local por origen (`ctl::NOTIFY_PER_MIN`).
    ctl_notify: crate::ctl::RateLimit,
    /// Hilo que guarda el estado de restauración en `settings.restore`: recibe el JSON de `saved` y los
    /// `(panel, child_pid)` de los paneles sin sesión. `None` si esta instancia no restaura (ni guarda).
    saver: Option<(std::sync::mpsc::Sender<SaveMsg>, std::thread::JoinHandle<()>)>,
    /// Misiones sin cerrar por su sesión, y el hilo que las guarda (`spawn_mission_saver`).
    missions: HashMap<String, crate::missions::Mission>,
    mission_saver: Option<(std::sync::mpsc::Sender<crate::missions::Mission>, std::thread::JoinHandle<()>)>,
    /// Comprobación de `systemd-run` en curso; `resumed` la une antes de abrir el primer panel.
    scope_check: Option<std::sync::mpsc::Receiver<bool>>,
    /// Los paneles se lanzan en su scope de systemd (`systemd-run` funciona aquí).
    scope: bool,
    /// Último consumo leído de cada panel con scope.
    resources: HashMap<PaneId, crate::resources::Usage>,
    /// Paneles hacia el hilo que lee sus cgroups (solo con `scope`).
    res_tx: Option<std::sync::mpsc::Sender<Vec<(PaneId, u32)>>>,
    /// Skin de todos los chats (menú «Apariencia», `settings.chat_skin`).
    chat_skin: crate::skins::Skin,
    /// «Respuestas visuales» (menú «Apariencia», `settings.visual`): los chats le dicen a Claude qué bloques se pintan.
    visual: bool,
    /// Panel que espera la confirmación de `Ctrl+Shift+J` (Claude trabaja: cambiar corta el turno).
    confirm_switch: Option<PaneId>,
    /// «Seguir con la cuenta»: la sesión y la cuenta pedidas, mientras se pregunta si enviar «continúa».
    confirm_continue: Option<(Session, u32)>,
    /// Paneles que, al relanzarse con otra cuenta (`finish_switch`), envían «continúa».
    continue_after: HashSet<PaneId>,
    /// Paneles entre chat y consola: a qué pasan cuando salga el proceso anterior (`UserEvent::Switch`).
    switching: HashMap<PaneId, Switch>,
    /// Entornos de `entornos.toml` y su caducidad SSO (`envs::Envs`). Se leen al arrancar y los relee el hilo
    /// `envs::watch` (`app_envs.rs`).
    envs: Arc<Mutex<crate::envs::Envs>>,
    /// Pide al hilo de los entornos que relea ya.
    envs_tx: Option<std::sync::mpsc::Sender<()>>,
    /// Aviso «se aplica a los paneles nuevos» al cambiar el entorno de una pestaña, y cuándo salió.
    env_notice: Option<(String, Instant)>,
    /// Tareas en worktree: lista, órdenes en marcha, formulario «Nueva tarea» y tarjeta (`task_view.rs`).
    tasks: crate::task_view::Tasks,
    /// Reglas de `reglas.toml` (las lee el hilo `watch_rules`) y los errores de las rotas, para la paleta.
    rules: Vec<crate::rules::Rule>,
    rule_errors: Vec<String>,
    /// Frenos de las reglas: espera por regla y sesión, tope global y pausa.
    limiter: crate::rules::Limiter,
    /// Mensajes propuestos que esperan un clic en su panel.
    proposals: crate::proposal::Proposals,
    /// Último estado de regla visto de cada sesión: una regla dispara solo al entrar en un estado.
    rule_status: HashMap<String, crate::rules::SessionState>,
}

/// A qué pasa un panel con `Ctrl+Shift+J`.
#[derive(Clone, Copy, PartialEq)]
enum Switch {
    /// El chat del agente de la sesión.
    Chat(Agent),
    /// `exists`: la sesión tiene transcript. Si no, la consola de Claude la abre con su id y no con `--resume`.
    Console { exists: bool, agent: Agent },
}

/// Mensaje al hilo de guardado: JSON de `App::saved` y `(panel, child_pid)` de los paneles sin sesión.
type SaveMsg = (String, Vec<(PaneId, u32)>);

/// Margen interior de cada panel, en puntos: el texto no toca los bordes.
const PANE_PAD: f32 = S2;
/// Lo que «Seguir con la cuenta» envía a la sesión reabierta, si el usuario lo confirma.
const CONTINUE: &str = "continúa";
/// Radio del anillo que marca una pestaña con una sesión «sin ver» alrededor de su punto (de radio `S2 / 2`).
const UNSEEN_RING: f32 = S2 / 2.0 + S1 / 2.0;
/// Ancho de la raya de salida de una orden, centrada en el margen izquierdo del panel (`paint_exits`).
const EXIT_MARK_W: f32 = 2.0 * LINE;
/// Letra de las etiquetas de la selección rápida, como fracción del alto de la celda.
const HINT_FONT: f32 = 0.75;
/// Ancho de la paleta de órdenes.
const PALETTE_W: f32 = 420.0;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    /// Arrastrando un separador; guarda la posición anterior del ratón.
    Separator(Pos2),
    Select(PaneId),
    /// `Ctrl+clic` abrió un enlace: al soltar no se envía nada al programa.
    Link,
}

/// Hay texto seleccionado en una etiqueta de egui (en la práctica, en el visor).
fn viewer_selection(ctx: &egui::Context) -> bool {
    ctx.with_plugin(|s: &mut egui::text_selection::LabelSelectionState| s.has_selection()).unwrap_or(false)
}

fn layout_rect(r: Rect) -> layout::Rect {
    layout::Rect { x: r.min.x, y: r.min.y, w: r.width(), h: r.height() }
}

/// Zoom de la interfaz entre 80 % y 200 %, redondeado a décimas (los botones suman 0,1).
fn clamp_zoom(z: f32) -> f32 {
    if z.is_finite() { ((z * 10.0).round() / 10.0).clamp(0.8, 2.0) } else { 1.0 }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max - 1).chain(['…']).collect() }
}

/// Rótulo de una pestaña de «Clásico», como la ventana de la barra de tmux: `1:título`, con `*` si es la activa.
fn tmux_label(index: usize, title: &str, active: bool) -> String {
    format!("{index}:{}{}", cut(title, 28), if active { "*" } else { "" })
}

/// Contexto máximo con el que se calcula el porcentaje: 1 M para todos los modelos.
pub(crate) const CONTEXT_MAX: u64 = 1_000_000;

/// `<modelo> · <modo> · ctx <n>%` de un chat, con el nombre corto del modelo (`chat_state::model_label`).
/// Solo trae las partes que se conocen; `None` si no se conoce ninguna.
fn chat_summary(model: &str, mode: &str, context: Option<u64>) -> Option<String> {
    let name = crate::chat_state::model_label(model);
    let ctx = context.map(|c| format!("ctx {}%", (c * 100 / CONTEXT_MAX).min(100)));
    let parts: Vec<String> = [Some(name), Some(mode.to_string()), ctx].into_iter().flatten().filter(|p| !p.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `first_command`: comando de la primera pestaña (`Arusty -e …`). Vacío: la shell del usuario.
/// `db`: base de datos de Arusty (sesiones archivadas y caché de títulos).
pub fn run(mut config: Config, first_command: Vec<String>, db: PathBuf) -> Result<(), String> {
    let profile = crate::profile::Profile::new();
    // Tema y fuente elegidos en el menú «Apariencia» mandan sobre `config.toml`; las claves `[theme]`, no.
    let settings = Store::open(&db).map_err(|e| eprintln!("aviso: no se pudo abrir {}: {e}", db.display())).ok();
    if let Some(s) = &settings {
        if let Some(name) = s.get_setting("theme") {
            config.set_theme(&name);
        }
        if let Some(family) = s.get_setting("font_family") {
            config.font_family = family;
        }
    }
    // El tamaño de «Apariencia» es el de arranque, pero no pisa `config.font_size`: Ctrl+0 vuelve a ese.
    let font_pt = settings.as_ref().and_then(|s| s.get_setting("font_size")?.parse().ok()).unwrap_or(config.font_size);
    let zoom = settings.as_ref().and_then(|s| s.get_setting("ui_zoom")?.parse().ok()).map_or(1.0, clamp_zoom);
    let visual = settings.as_ref().and_then(|s| s.get_setting("visual")).as_deref() != Some("0");
    let chat_skin = crate::skins::Skin::from_setting(&settings.as_ref().and_then(|s| s.get_setting("chat_skin")).unwrap_or_default());
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().map_err(|e| e.to_string())?;
    let palette = themes::palette(&config.theme);
    let stuck_after = (config.stuck_tool_minutes * 60_000.0) as u64;
    let tasks = {
        let proxy = Mutex::new(event_loop.create_proxy());
        crate::task_view::Tasks::new(&db, move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Tasks));
        })
    };
    let mut app = App {
        tasks,
        chat_skin,
        visual,
        zoom,
        font_pt,
        config,
        proxy: event_loop.create_proxy(),
        gfx: None,
        panes: HashMap::new(),
        sizes: HashMap::new(),
        tabs: vec![],
        active: 0,
        tab_drag: None,
        tab_scrolled: None,
        next_id: 1,
        mods: Mods::default(),
        cell_px: (8.0, 16.0),
        scale: 1.0,
        focused: true,
        first_command,
        screenshot: None,
        exit_requested: false,
        cursor: Pos2::ZERO,
        term_area: Rect::NOTHING,
        pane_rects: vec![],
        drag: Drag::None,
        last_click: (Instant::now(), Pos2::ZERO, 0),
        wheel: 0.0,
        // Medición: `ARUSTY_SIDEBAR=0` arranca con la barra lateral oculta.
        sidebar_visible: std::env::var("ARUSTY_SIDEBAR").map_or(true, |v| v != "0"),
        sidebar: None,
        last_waiting: None,
        db,
        profile,
        next_repaint: None,
        live: {
            let mut live = crate::live::LiveStates::default();
            live.debug = std::env::var_os("ARUSTY_DEBUG_LIVE").is_some();
            live.stuck_after = stuck_after;
            live
        },
        search: None,
        debug_search: None,
        follow_agent: settings.as_ref().and_then(|s| s.get_setting("follow_agent")).as_deref() == Some("1"),
        quick_select: None,
        debug_quick_select: None,
        debug_marks: None,
        palette_open: None,
        palette_run: None,
        modules: Default::default(),
        recipes: Default::default(),
        quick_copy: None,
        quick_copied: None,
        next_live_check: Instant::now(),
        tail_tx: None,
        notified: HashMap::new(),
        bases: settings.as_ref().and_then(|s| serde_json::from_str(&s.get_setting("bases")?).ok()).unwrap_or_default(),
        bases_auto: settings.as_ref().and_then(|s| serde_json::from_str(&s.get_setting("bases_auto")?).ok()).unwrap_or_default(),
        cache_warned: HashMap::new(),
        palette,
        stage_ms: [0.0; 3],
        settings,
        font_families: vec![],
        agent_map: None,
        stats: None,
        stats_close: None,
        phone: None,
        phone_gen: 0,
        phone_card: None,
        phone_login: None,
        phone_board: Arc::default(),
        phone_session: None,
        inventory: None,
        cold_pending: vec![],
        cold: std::sync::mpsc::channel(),
        link_hover: None,
        link_row: None,
        debug_link: false,
        viewer: None,
        visor_visible: false,
        hook_socket: false,
        ctl_notify: Default::default(),
        saver: None,
        missions: HashMap::new(),
        mission_saver: None,
        scope_check: Some({
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(crate::resources::scope_works("systemd-run"));
            });
            rx
        }),
        scope: false,
        resources: HashMap::new(),
        res_tx: None,
        confirm_switch: None,
        confirm_continue: None,
        continue_after: HashSet::new(),
        switching: HashMap::new(),
        // Al arrancar se lee aquí, como `config.toml`: los paneles restaurados necesitan ya sus variables.
        envs: {
            let mut envs = crate::envs::Envs::default();
            envs.apply(crate::envs::load(&crate::envs::path()));
            if let Some(e) = &envs.error {
                eprintln!("aviso: {e}");
            }
            Arc::new(Mutex::new(envs))
        },
        envs_tx: None,
        env_notice: None,
        rules: vec![],
        rule_errors: vec![],
        limiter: Default::default(),
        proposals: Default::default(),
        rule_status: HashMap::new(),
    };
    if let Some((x, y)) = std::env::var("ARUSTY_DEBUG_LINK").ok().as_deref().and_then(|v| v.split_once(','))
        && let (Ok(x), Ok(y)) = (x.parse(), y.parse())
    {
        app.cursor = Pos2::new(x, y);
        app.debug_link = true;
    }
    if let Some(spec) = std::env::var_os("ARUSTY_SCREENSHOT") {
        let spec = spec.to_string_lossy().into_owned();
        let (path, ms) = spec.rsplit_once(':').unwrap_or((&spec, "3000"));
        let delay = std::time::Duration::from_millis(ms.parse().unwrap_or(3000));
        app.screenshot = Some((PathBuf::from(path), std::time::Instant::now() + delay));
        let proxy = Mutex::new(app.proxy.clone());
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Pane(PaneEvent::Wakeup(0))));
        });
    }
    event_loop.run_app(&mut app).map_err(|e| e.to_string())
}

/// Shell que imprime `msg` antes de arrancar (`$1` de `sh -c`, nunca dentro del script). En Windows, PowerShell con
/// `msg` como datos (`notice_powershell`).
fn notice_argv(msg: &str) -> Vec<String> {
    #[cfg(windows)]
    return notice_powershell(&crate::plataforma::default_shell(), msg);
    #[cfg(unix)]
    {
        let script = r#"printf '%s\n\n' "$1"; exec "${SHELL:-fish}""#;
        ["sh", "-c", script, "Arusty", msg].map(String::from).to_vec()
    }
}

/// `notice_argv` en PowerShell: escribe `msg` y una línea en blanco y se queda en el prompt (`-NoExit`).
#[cfg(any(windows, test))]
fn notice_powershell(shell: &str, msg: &str) -> Vec<String> {
    crate::plataforma::powershell_argv(shell, "Write-Host $argv[0]\nWrite-Host ''", &[msg.to_string()])
}

/// JSON que guarda el hilo de `saver`: el de `saved` con el directorio actual de cada shell (`/proc/<pid>/cwd`).
/// Sin pestañas, vacío: el próximo arranque abre la pestaña normal.
fn state_to_write(json: &str, shells: &[(PaneId, u32)]) -> String {
    let cwds = shells.iter().filter_map(|(id, pid)| Some((*id, std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?))).collect();
    restore::parse(json).and_then(|s| serde_json::to_string(&restore::with_cwds(s, &cwds)).ok()).unwrap_or_default()
}

fn color(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn home() -> PathBuf {
    PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_else(|| "/".into()))
}

impl App {
    fn window(&self) -> Option<&Arc<Window>> {
        self.gfx.as_ref().map(|g| &g.window)
    }

    fn redraw(&self) {
        if let Some(w) = self.window() {
            w.request_redraw();
        }
    }

    /// Tamaño de letra en píxeles físicos: puntos → píxeles a 96 ppp, por el factor de escala de la pantalla.
    fn font_px(&self) -> f32 {
        self.font_pt * 4.0 / 3.0 * self.scale
    }

    fn resources(&mut self) -> Option<&mut TermResources> {
        self.gfx.as_mut()?.renderer.callback_resources.get_mut::<TermResources>()
    }

    /// Píxeles físicos por punto de egui: escala de la pantalla por el zoom de la interfaz.
    fn ppp(&self) -> f32 {
        self.scale * self.zoom
    }

    /// Celda en puntos de egui.
    fn cell_pt(&self) -> (f32, f32) {
        (self.cell_px.0 / self.ppp(), self.cell_px.1 / self.ppp())
    }

    fn set_zoom(&mut self, zoom: f32) {
        self.zoom = clamp_zoom(zoom);
        self.save_setting("ui_zoom", &self.zoom.to_string());
        if let Some(g) = &self.gfx {
            g.egui.set_zoom_factor(self.zoom);
        }
        self.redraw();
    }

    fn focused_pane(&self) -> Option<&Pane> {
        self.panes.get(&self.tabs.get(self.active)?.focus)
    }

    /// Lanza `argv` en `cwd` en un panel nuevo de la pestaña activa, con su entorno. El tamaño real se fija en el
    /// siguiente frame.
    pub fn spawn_pane(&mut self, cwd: &Path, argv: &[String]) -> Option<PaneId> {
        let env = self.tab_env(self.active);
        self.spawn_pane_with(cwd, argv, env)
    }

    /// `spawn_pane` con el entorno `env`, que queda como etiqueta del panel.
    fn spawn_pane_with(&mut self, cwd: &Path, argv: &[String], env: Option<crate::envs::Env>) -> Option<PaneId> {
        let id = self.next_id;
        self.next_id += 1;
        let proxy = Mutex::new(self.proxy.clone());
        let notify = move |e: PaneEvent| {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Pane(e)));
        };
        let vars = env.as_ref().map(crate::envs::Env::process_vars).unwrap_or_default();
        match Pane::spawn(id, cwd, argv, (80, 24), self.cell_px, self.config.scrollback, &self.config.theme, self.scope, &vars, notify) {
            Ok(mut p) => {
                p.env = env;
                self.panes.insert(id, p);
                Some(id)
            }
            Err(e) => {
                eprintln!("aviso: no se pudo lanzar {argv:?} en {}: {e}", cwd.display());
                None
            }
        }
    }

    /// Pestaña nueva, sin entorno: se elige en cada pestaña.
    pub fn open_tab(&mut self, cwd: &Path, argv: &[String]) -> Option<PaneId> {
        self.open_tab_with(cwd, argv, None)
    }

    /// Pestaña nueva con el entorno `env` (por nombre) para sus paneles.
    fn open_tab_with(&mut self, cwd: &Path, argv: &[String], env: Option<String>) -> Option<PaneId> {
        let id = self.spawn_pane_with(cwd, argv, self.env_named(env.as_deref()))?;
        let mut tab = Tab::new(id);
        tab.env = env;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.redraw();
        Some(id)
    }

    /// Quita un panel. Si era el último de su pestaña, quita la pestaña; si no quedan pestañas, sale.
    fn close_pane(&mut self, id: PaneId, el: &ActiveEventLoop) {
        if self.panes.remove(&id).is_none() {
            return;
        }
        self.sizes.remove(&id);
        self.proposals.drop_pane(id);
        if self.search.as_ref().is_some_and(|s| s.pane == id) {
            self.search = None;
        }
        if let Some(i) = self.tabs.iter().position(|t| t.panes().contains(&id))
            && self.tabs[i].close(id)
        {
            self.tabs.remove(i);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
        if self.tabs.is_empty() {
            el.exit();
        }
        self.redraw();
    }

    fn set_font_pt(&mut self, pt: f32) {
        self.font_pt = pt.clamp(6.0, 40.0);
        if let Some(w) = self.window() {
            self.scale = w.scale_factor() as f32;
        }
        let px = self.font_px();
        if let Some(r) = self.resources() {
            r.set_font_px(px);
            self.cell_px = r.cell_px;
        }
        self.redraw();
    }

    fn save_setting(&self, key: &str, value: &str) {
        if let Some(s) = &self.settings {
            s.set_setting(key, value);
        }
    }

    /// Aplica el tema `name` a la rejilla, a egui y a las respuestas OSC de los paneles abiertos, y lo guarda.
    fn set_theme(&mut self, name: &str) {
        self.config.set_theme(name);
        for t in self.panes.values().filter_map(Pane::term) {
            t.set_theme(&self.config.theme);
        }
        if let Some(g) = &self.gfx {
            g.egui.set_visuals(crate::skins::visuals(self.chat_skin, &self.config.theme));
        }
        self.palette = themes::palette(&self.config.theme);
        self.save_setting("theme", &self.config.theme_name.clone());
        self.redraw();
    }

    fn set_font_family(&mut self, family: &str) {
        self.config.font_family = family.to_string();
        if let Some(r) = self.resources() {
            r.set_family(family);
            self.cell_px = r.cell_px;
        }
        self.save_setting("font_family", family);
        self.redraw();
    }

    /// Menú «Apariencia»: tema, familia y tamaño de letra. Se queda abierto hasta un clic fuera.
    fn appearance_menu(&mut self, ui: &mut egui::Ui) -> egui::Response {
        use egui::containers::menu::{MenuButton, MenuConfig};
        let mut theme = None;
        let mut family = None;
        let mut size = 0.0;
        let mut zoom = 0.0;
        let config = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let (button, _) = MenuButton::new("Apariencia").config(config).ui(ui, |ui| {
            ui.label(egui::RichText::new("Tema").strong());
            for name in themes::NAMES {
                let Some(t) = themes::by_name(name) else { continue };
                ui.horizontal(|ui| {
                    let swatch = [t.background, t.ansi[1], t.ansi[2], t.ansi[3], t.ansi[4], t.ansi[5], t.ansi[6], t.foreground];
                    let (r, _) = ui.allocate_exact_size(Vec2::new(swatch.len() as f32 * (SWATCH + LINE), S3), egui::Sense::hover());
                    for (i, c) in swatch.into_iter().enumerate() {
                        let sq = Rect::from_min_size(Pos2::new(r.min.x + i as f32 * (SWATCH + LINE), r.min.y), Vec2::splat(SWATCH));
                        ui.painter().rect_filled(sq, RADIUS / 2.0, color(c));
                    }
                    ui.painter().rect_stroke(r.expand(LINE), RADIUS / 2.0, ui.visuals().widgets.noninteractive.bg_stroke, StrokeKind::Outside);
                    if ui.selectable_label(self.config.theme_name == name, name).clicked() {
                        theme = Some(name);
                    }
                });
            }
            ui.separator();
            ui.label(egui::RichText::new("Skin").strong());
            for skin in crate::skins::ALL {
                if ui.selectable_label(self.chat_skin == skin, skin.label()).clicked() {
                    self.chat_skin = skin;
                    ui.ctx().set_visuals(crate::skins::visuals(skin, &self.config.theme));
                    self.save_setting("chat_skin", skin.key());
                }
            }
            ui.separator();
            let tip = "Claude sabe que aquí puede contestar con gráficas, diagramas, pasos, árboles de ficheros, comparaciones y avisos.\nVale para los chats que arranquen a partir de ahora.";
            if ui.checkbox(&mut self.visual, "Respuestas visuales").on_hover_text(tip).changed() {
                self.save_setting("visual", if self.visual { "1" } else { "0" });
                self.panes.values_mut().filter_map(Pane::chat_mut).for_each(|c| c.visual = self.visual);
            }
            ui.weak(format!("Unos {} tokens al arrancar cada chat", crate::context::VISUAL_TOKENS));
            ui.separator();
            ui.label(egui::RichText::new("Fuente").strong());
            ui.menu_button(cut(&self.config.font_family, 30), |ui| {
                egui::ScrollArea::vertical().max_height(FONT_LIST_H).show(ui, |ui| {
                    for f in std::iter::once("monospace").chain(self.font_families.iter().map(String::as_str)) {
                        if ui.selectable_label(self.config.font_family == f, f).clicked() {
                            family = Some(f.to_string());
                        }
                    }
                });
            });
            ui.horizontal(|ui| {
                if ui.button(" - ").clicked() {
                    size = -1.0;
                }
                ui.label(format!("{} pt", self.font_pt));
                if ui.button(" + ").clicked() {
                    size = 1.0;
                }
            });
            ui.separator();
            ui.label(egui::RichText::new("Interfaz").strong()).on_hover_text("Chat, barra lateral y menús");
            ui.horizontal(|ui| {
                if ui.button(" - ").clicked() {
                    zoom = -0.1;
                }
                ui.label(format!("{:.0} %", self.zoom * 100.0));
                if ui.button(" + ").clicked() {
                    zoom = 0.1;
                }
            });
        });
        // Depuración: `ARUSTY_APARIENCIA=1` deja el menú abierto para verlo con `ARUSTY_SCREENSHOT`.
        let popup = egui::Popup::default_response_id(&button);
        if std::env::var_os("ARUSTY_APARIENCIA").is_some() && !egui::Popup::is_id_open(ui.ctx(), popup) {
            egui::Popup::open_id(ui.ctx(), popup);
            ui.ctx().request_repaint();
        }
        // Depuración: `ARUSTY_MUNECOS=1` pinta todos los muñecos de «Píxel» (modelo × esfuerzo) para capturarlos.
        if std::env::var_os("ARUSTY_MUNECOS").is_some() {
            crate::mascot::gallery(ui.ctx());
        }
        if let Some(name) = theme {
            self.set_theme(name);
        }
        if let Some(f) = family {
            self.set_font_family(&f);
        }
        if zoom != 0.0 {
            self.set_zoom(self.zoom + zoom);
        }
        if size != 0.0 {
            self.set_font_pt(self.font_pt + size);
            self.save_setting("font_size", &self.font_pt.to_string());
        }
        button
    }

    fn focused_id(&self) -> Option<PaneId> {
        Some(self.tabs.get(self.active)?.focus)
    }

    /// Directorio del panel con foco (el de OSC 7 si su shell lo anuncia): ahí arrancan las pestañas y divisiones nuevas.
    fn focused_cwd(&self) -> PathBuf {
        self.focused_pane().map_or_else(home, Pane::current_cwd)
    }

    /// Divide el panel con foco y lanza la shell en el panel nuevo, en el mismo directorio.
    fn split(&mut self, dir: Dir) {
        let cwd = self.focused_cwd();
        if let Some(id) = self.spawn_pane(&cwd, &[])
            && let Some(tab) = self.tabs.get_mut(self.active)
        {
            tab.split(dir, id);
        }
    }

    /// Cierra todos los paneles de una pestaña. Si era la última, cierra la ventana.
    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        for id in self.tabs.remove(index).panes() {
            self.panes.remove(&id);
            self.sizes.remove(&id);
            self.proposals.drop_pane(id);
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.exit_requested |= self.tabs.is_empty();
    }

    fn copy(&self, text: String, primary: bool) {
        let Some(g) = &self.gfx else { return };
        #[cfg(unix)]
        if let Some(c) = &g.clipboard {
            return if primary { c.store_primary(text) } else { c.store(text) };
        }
        if !primary {
            g.egui.copy_text(text);
        }
    }

    /// Fuera de Wayland (X11, Windows) no hay selección primaria y el portapapeles normal se lee con `arboard`.
    fn clipboard_text(&self, primary: bool) -> Option<String> {
        #[cfg(unix)]
        if let Some(c) = self.gfx.as_ref()?.clipboard.as_ref() {
            return if primary { c.load_primary() } else { c.load() }.ok().filter(|t| !t.is_empty());
        }
        if primary {
            return None;
        }
        arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok().filter(|t| !t.is_empty())
    }

    fn paste_into(&self, id: PaneId, text: &str) {
        let Some(pane) = self.panes.get(&id).and_then(Pane::term) else { return };
        let bracketed = pane.mode().contains(TermMode::BRACKETED_PASTE);
        pane.term.lock().scroll_display(Scroll::Bottom);
        pane.write(input::paste_bytes(text, bracketed));
    }

    /// Atajos de Arusty. Devuelve `true` si la tecla era un atajo y no debe llegar al panel.
    fn shortcut(&mut self, key: &Key) -> bool {
        let Some(a) = actions::from_key(key, self.mods) else { return false };
        self.run_action(a);
        self.redraw();
        true
    }

    /// Ejecuta una acción de la tabla `actions::ACTIONS` (atajo o paleta).
    fn run_action(&mut self, a: Action) {
        // Escondida en este sistema (`actions::available`): ni el atajo ni un botón la lanzan.
        if !actions::available(a) {
            return;
        }
        let area = layout_rect(self.term_area);
        match a {
            Action::NextTab | Action::PrevTab if !self.tabs.is_empty() => {
                let n = self.tabs.len();
                self.active =
                    if a == Action::PrevTab { (self.active + n - 1) % n } else { (self.active + 1) % n };
            }
            Action::NextTab | Action::PrevTab => {}
            Action::FocusLeft | Action::FocusRight | Action::FocusUp | Action::FocusDown => {
                let (dx, dy) = match a {
                    Action::FocusLeft => (-1, 0),
                    Action::FocusRight => (1, 0),
                    Action::FocusUp => (0, -1),
                    _ => (0, 1),
                };
                if let Some(t) = self.tabs.get_mut(self.active) {
                    t.focus_towards(area, dx, dy);
                }
            }
            Action::NewTab => {
                let cwd = self.focused_cwd();
                self.open_tab(&cwd, &[]);
            }
            Action::ClosePane => {
                if let Some(id) = self.focused_id() {
                    // Soltar el panel cierra su PTY; `close_pane` llega con su `PaneEvent::Exit`.
                    self.panes.remove(&id);
                    self.forget_pane(id);
                }
            }
            Action::SplitVertical => self.split(Dir::Vertical),
            Action::SplitHorizontal => self.split(Dir::Horizontal),
            Action::Copy => {
                // Con el foco en el visor, en un campo de texto o en un panel de módulo o de receta (sin terminal),
                // copia lo seleccionado en él: egui lo hace al recibir `Copy` (egui-winit solo lo genera con `Ctrl+C`
                // sin `Shift`).
                let egui_pane = self.focused_pane().is_some_and(|p| p.module().is_some() || p.recipe().is_some());
                if let Some(g) = self.gfx.as_mut()
                    && (egui_pane || g.egui.memory(|m| m.has_focus(crate::viewer::focus_id()) || m.has_focus(crate::lienzo::page_id()) || m.has_focus(crate::mockup::keys_id())) || g.egui.text_edit_focused())
                {
                    g.egui_state.egui_input_mut().events.push(egui::Event::Copy);
                } else {
                    let text = self.focused_pane().and_then(Pane::term).and_then(|t| t.term.lock().selection_to_string());
                    if let Some(text) = text {
                        self.copy(text, false);
                    }
                }
            }
            // Con un campo de texto enfocado (búsqueda, paleta, buscador de la barra), pega en él y no en el panel:
            // egui-winit solo pega con `Ctrl+V` sin `Shift`.
            Action::Paste => {
                let field = self.gfx.as_ref().is_some_and(|g| g.egui.text_edit_focused() || g.egui.memory(|m| m.has_focus(crate::lienzo::page_id()) || m.has_focus(crate::mockup::keys_id())));
                if let Some(text) = self.clipboard_text(false) {
                    if field {
                        if let Some(g) = self.gfx.as_mut() {
                            g.egui_state.egui_input_mut().events.push(egui::Event::Paste(text));
                        }
                    } else if let Some(id) = self.focused_id() {
                        self.paste_into(id, &text);
                    }
                }
            }
            Action::ToggleSidebar => self.sidebar_visible = !self.sidebar_visible,
            // Pulsarlo con los cambios a la vista cierra el visor.
            Action::Changes => {
                if self.visor_visible && self.viewer.as_ref().is_some_and(Viewer::is_changes) {
                    self.viewer_action(ViewerAction::Close);
                } else {
                    match self.focused_pane().and_then(|p| p.session_id.clone()) {
                        Some(id) => self.open_changes(id),
                        None => self.show_viewer().show_notice("Este panel no tiene una sesión de Claude"),
                    }
                }
            }
            // Con la conversación de esa sesión a la vista, la cierra; con otra, se abre sobre la sesión del panel.
            Action::Conversation => match self.focused_pane().and_then(|p| p.session_id.clone()) {
                // Con los cambios de una edición a la vista, vuelve a la conversación guardada de esa sesión.
                Some(id) if self.visor_visible && self.viewer.as_ref().and_then(Viewer::parked_session) == Some(id.as_str()) => {
                    if let Some(v) = self.viewer.as_mut() {
                        v.restore_conversation();
                    }
                }
                Some(id) if self.visor_visible && self.viewer.as_ref().and_then(Viewer::conversation_session) == Some(id.as_str()) => {
                    self.viewer_action(ViewerAction::Close);
                }
                Some(id) => self.open_conversation(id),
                None => self.show_viewer().show_notice("Este panel no tiene una sesión"),
            },
            Action::AgentMap => match self.agent_map.take() {
                Some(_) => {}
                None => {
                    if let Some(id) = self.focused_pane().and_then(|p| p.session_id.clone()) {
                        self.open_agent_map(id);
                    }
                }
            },
            Action::SearchSessions => {
                self.sidebar_visible = true;
                if let Some(sb) = self.sidebar.as_mut() {
                    sb.focus_search = true;
                }
            }
            Action::FontBigger => self.set_font_pt(self.font_pt + 1.0),
            Action::FontSmaller => self.set_font_pt(self.font_pt - 1.0),
            Action::FontReset => {
                self.set_font_pt(self.config.font_size);
                self.save_setting("font_size", &self.font_pt.to_string());
            }
            // Las rellenan las tareas siguientes de la fase 3; mientras tanto consumen la tecla.
            Action::NextWaiting => self.focus_next_waiting(),
            Action::Palette => self.toggle_palette(),
            Action::SearchHistory => {
                if let Some(id) = self.focused_id() {
                    match self.search.as_mut().filter(|s| s.pane == id) {
                        Some(s) => s.want_focus = true,
                        None => self.search = Some(Search::new(id)),
                    }
                }
            }
            Action::Maximize => {
                if let Some(t) = self.tabs.get_mut(self.active) {
                    t.toggle_zoom();
                    self.redraw();
                }
            }
            Action::ToggleChat => {
                if let Some(id) = self.focused_id() {
                    self.toggle_chat(id, false);
                }
            }
            Action::Fork => match self.focused_claude_session() {
                Some(s) => self.fork_session(&s),
                None => self.show_viewer().show_notice("Este panel no tiene una sesión de Claude"),
            },
            Action::NewChat => {
                let cwd = self.focused_cwd();
                self.new_claude_chat(&cwd, self.default_account());
            }
            Action::NewCodexChat => {
                let cwd = self.focused_cwd();
                self.open_chat(&cwd, None, None, false, Agent::Codex);
            }
            Action::QuickCopy => self.toggle_quick_copy(self.focused_id()),
            Action::EditRules => self.edit_rules(),
            Action::ToggleRules => self.toggle_rules(),
            Action::Stats => match self.stats.take() {
                Some(_) => {}
                None => self.open_stats(),
            },
            Action::Inventory => match self.inventory.take() {
                Some(_) => {}
                None => self.open_inventory(self.focused_cwd()),
            },
            Action::Compact => self.open_compact(),
            Action::Mission => {
                if let Some(c) = self.focused_id().and_then(|id| self.panes.get_mut(&id)).and_then(Pane::chat_mut) {
                    c.toggle_mission();
                    self.redraw();
                }
            }
            Action::PhoneBridge => self.phone_action(),
            Action::Modules => self.toggle_viewer_mode(Mode::Modules),
            Action::Files => {
                self.toggle_viewer_mode(Mode::Files);
                // Con el teclado: lo siguiente que se escribe filtra la carpeta.
                if let Some(g) = self.gfx.as_ref().filter(|_| self.visor_visible) {
                    g.egui.memory_mut(|m| m.request_focus(crate::viewer::focus_id()));
                }
            }
            Action::Lienzo => self.toggle_viewer_mode(Mode::Lienzo),
            Action::PrevPrompt | Action::NextPrompt => {
                if let Some(t) = self.focused_pane().and_then(Pane::term) {
                    crate::marks::jump(&mut t.term.lock(), a == Action::PrevPrompt);
                }
            }
            Action::CopyOutput => {
                // En un panel de módulo, la salida del último botón; en un terminal, la de la última orden.
                let text = self.focused_pane().and_then(|p| match p.module() {
                    Some(m) => m.last_output(),
                    None => p.term().and_then(|t| crate::marks::last_output(&t.term.lock())),
                });
                if let Some(text) = text {
                    self.copy(text, false);
                }
            }
            Action::QuickSelect => {
                if self.quick_select.take().is_none() {
                    self.open_quick_select();
                }
            }
            Action::FollowAgent => self.toggle_follow(),
            Action::NewTask => self.tasks.open_form(None),
            Action::EditGuard => {
                let editor = self.config.editor.clone();
                // Crear el fichero es E/S: fuera del hilo de la interfaz.
                std::thread::spawn(move || {
                    let path = crate::guard::path();
                    match crate::guard::create(&path) {
                        Ok(()) => links::open(links::Target::File { path, line: None, col: None }, editor),
                        Err(e) => eprintln!("aviso: no se pudo crear {}: {e}", path.display()),
                    }
                });
            }
        }
    }

    /// Abre la selección rápida sobre el panel con foco, con lo que se ve ahora. Sin nada que seleccionar no se abre.
    fn open_quick_select(&mut self) {
        let Some(id) = self.focused_id() else { return };
        let Some(pane) = self.panes.get(&id) else { return };
        let Some(term) = pane.term() else { return };
        let snap = grid::snapshot(&term.term.lock(), &self.config.theme);
        let (cwd, home) = (pane.current_cwd(), home());
        let found: Vec<_> = snap
            .lines
            .iter()
            .enumerate()
            .flat_map(|(row, cells)| {
                let cells: Vec<_> = cells.iter().map(|c| (c.col, c.ch, c.wide)).collect();
                crate::quick_select::find(&cells, &cwd, &home).into_iter().map(move |(first, last, text)| (row as u16, first, last, text))
            })
            .collect();
        if !found.is_empty() {
            self.quick_select = Some(crate::quick_select::QuickSelect::new(id, found));
        }
    }

    /// Una tecla con la selección rápida abierta. Una letra elige etiqueta (con mayúscula, pega en el panel); `Esc`
    /// cierra. Otra tecla, o un atajo con `Ctrl` o `Alt`, la cierra y sigue su camino. Devuelve `true` si la consumió.
    fn quick_select_key(&mut self, key: &Key) -> bool {
        if matches!(key, Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super)) {
            return false;
        }
        // Su propio atajo la cierra (si siguiera su camino, `run_action` la volvería a abrir).
        let own = actions::from_key(key, self.mods) == Some(Action::QuickSelect);
        let focused = self.focused_id();
        let Some(q) = self.quick_select.as_mut() else { return false };
        let ch = match key {
            Key::Character(s) if !self.mods.ctrl && !self.mods.alt && Some(q.pane) == focused => s.chars().next(),
            _ => None,
        };
        let esc = matches!(key, Key::Named(NamedKey::Escape));
        let Some(c) = ch else {
            self.quick_select = None;
            self.redraw();
            return esc || own;
        };
        match q.press(c) {
            crate::quick_select::Step::Pick { text, paste } => {
                let pane = q.pane;
                self.quick_select = None;
                if paste {
                    self.paste_into(pane, &text);
                } else {
                    self.copy(text, false);
                }
            }
            crate::quick_select::Step::Wait | crate::quick_select::Step::Miss => {}
        }
        self.redraw();
        true
    }

    /// Abre o cierra la lista de «Copiar rápido» junto a `pane`. Al abrirla, un hilo lee `copiar.toml` (el hilo
    /// principal no hace E/S).
    fn toggle_quick_copy(&mut self, pane: Option<PaneId>) {
        if self.quick_copy.take().is_some() {
            return self.redraw();
        }
        let items = Arc::new(Mutex::new(None));
        load_quick_copy(items.clone(), self.proxy.clone());
        self.quick_copy = Some(QuickCopy { items, saving: Arc::default(), form: None, pane });
        self.redraw();
    }

    /// Lista de «Copiar rápido» sobre el botón 📋 del chat de su panel o, si el panel no es un chat, en su esquina
    /// superior derecha. Un clic en un nombre copia su valor y la cierra. No bloquea nada: un
    /// clic fuera o `Esc` la cierran. Nunca enseña los valores.
    fn quick_copy_bar(&mut self, ctx: &egui::Context) {
        let Some(qc) = self.quick_copy.as_mut() else { return };
        let area_id = egui::Id::unique("copiar-rapido");
        let button = qc.pane.and_then(|id| self.panes.get(&id)?.chat()).map_or(Rect::NOTHING, |c| c.copy_button);
        let pane = qc.pane.and_then(|id| self.pane_rects.iter().find(|(p, _)| *p == id)).map_or(self.term_area, |(_, r)| *r);
        // Encima del botón, con su borde derecho alineado con el del botón.
        let (pos, pivot) = if button.is_positive() {
            (button.right_top(), egui::Align2::RIGHT_BOTTOM)
        } else {
            (pane.right_top() + Vec2::new(-S3, S3), egui::Align2::RIGHT_TOP)
        };
        // Con el formulario abierto, un clic fuera no cierra la lista: se perdería lo escrito.
        let outside = qc.form.is_none()
            && ctx.input(|i| i.pointer.any_pressed())
            && ctx.pointer_interact_pos().is_some_and(|p| !button.contains(p) && !ctx.memory(|m| m.area_rect(area_id)).is_some_and(|r| r.contains(p)));
        let items = qc.items.lock().ok().and_then(|g| g.clone());
        let saving = qc.saving.lock().map(|g| g.clone()).unwrap_or_default();
        if saving == Saving::Done {
            qc.form = None;
            let _ = qc.saving.lock().map(|mut g| *g = Saving::Idle);
        }
        let error = match &saving {
            Saving::Failed(e) => Some(e.as_str()),
            _ => None,
        };
        let look = crate::skins::look(self.chat_skin, &self.config.theme, &self.palette);
        let skin = (&self.config.theme, &self.palette, &look);
        // `constrain`: la lista no sale de la ventana aunque el botón esté en un borde.
        let clicks = egui::Area::new(area_id)
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .pivot(pivot)
            .constrain(true)
            .show(ctx, |ui| quick_copy_ui(ui, skin, &items, error, saving == Saving::Busy, &mut qc.form))
            .inner;
        let QuickCopyClicks { chosen, save, cancel } = clicks;
        if save && let Some((name, value)) = &qc.form {
            // Una copia del valor pasa al hilo y se suelta al escribir; no sale en ningún registro. El formulario
            // conserva lo escrito hasta que el hilo escribe bien: si falla, no hay que volver a teclearlo.
            let item = crate::quick_copy::Item { nombre: name.trim().to_string(), valor: value.clone() };
            let (items, saving, proxy) = (qc.items.clone(), qc.saving.clone(), self.proxy.clone());
            let _ = saving.lock().map(|mut g| *g = Saving::Busy);
            std::thread::spawn(move || {
                let result = crate::quick_copy::add(&crate::quick_copy::path(), &item);
                let _ = saving.lock().map(|mut g| *g = result.clone().map_or_else(Saving::Failed, |()| Saving::Done));
                match result {
                    Ok(()) => load_quick_copy(items, proxy),
                    Err(_) => drop(proxy.send_event(UserEvent::QuickCopy)),
                }
            });
        } else if cancel {
            qc.form = None;
        }
        let copied = chosen.is_some();
        if let Some(value) = chosen {
            // Solo al portapapeles normal: la selección primaria la pega cualquier clic central. En un hilo: en
            // Wayland, copiar habla con el compositor.
            let (ui_ctx, proxy) = (ctx.clone(), self.proxy.clone());
            std::thread::spawn(move || {
                if let Err(e) = crate::quick_copy::copy_secret(&value) {
                    // Sin la marca, Klipper lo guardaría, pero el valor se copia igual. Con `ctx` y no con `App::copy`:
                    // fuera del frame `copy` no tiene `self.gfx`.
                    eprintln!("aviso: «Copiar rápido» copia sin la marca para Klipper: {e}");
                    ui_ctx.copy_text(value);
                    let _ = proxy.send_event(UserEvent::QuickCopy);
                }
            });
            self.quick_copied = Some(Instant::now());
            ctx.request_repaint_after(COPIED_FOR);
        }
        if copied || outside {
            self.quick_copy = None;
        }
    }

    /// Quita un panel ya soltado de su pestaña, y la pestaña si queda vacía.
    fn forget_pane(&mut self, id: PaneId) {
        self.park_missions();
        self.sizes.remove(&id);
        self.proposals.drop_pane(id);
        if self.search.as_ref().is_some_and(|s| s.pane == id) {
            self.search = None;
        }
        if let Some(i) = self.tabs.iter().position(|t| t.panes().contains(&id))
            && self.tabs[i].close(id)
        {
            self.tabs.remove(i);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
        self.exit_requested |= self.tabs.is_empty();
        self.redraw();
    }

    fn pane_at(&self, pos: Pos2) -> Option<(PaneId, Rect)> {
        self.pane_rects.iter().copied().find(|(_, r)| r.contains(pos))
    }

    /// Celda bajo `pos` en un panel: punto de alacritty (con el historial desplazado), lado, columna y fila.
    fn cell_at(&self, id: PaneId, rect: Rect, pos: Pos2) -> Option<(Point, Side, u16, u16)> {
        let pane = self.panes.get(&id)?.term()?;
        let (cols, rows) = *self.sizes.get(&id)?;
        let (cw, ch) = self.cell_pt();
        let rect = rect.shrink(PANE_PAD);
        let x = ((pos.x - rect.min.x) / cw).max(0.0);
        let y = ((pos.y - rect.min.y) / ch).max(0.0);
        let col = (x as u16).min(cols.saturating_sub(1));
        let row = (y as u16).min(rows.saturating_sub(1));
        let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
        let offset = pane.term.lock().grid().display_offset() as i32;
        Some((Point::new(Line(row as i32 - offset), Column(col as usize)), side, col, row))
    }

    fn mouse_button(&mut self, state: ElementState, button: MouseButton, over_term: bool) {
        let pos = self.cursor;
        match (button, state) {
            (MouseButton::Left, ElementState::Pressed) if over_term => {
                let area = layout_rect(self.term_area);
                if let Some(tab) = self.tabs.get_mut(self.active)
                    && tab.drag_separator(area, (pos.x, pos.y), (pos.x, pos.y))
                {
                    self.drag = Drag::Separator(pos);
                    return;
                }
                let Some((id, rect)) = self.pane_at(pos) else { return };
                // En un chat o un módulo, el clic es de egui (texto, botones, el cuadro de escribir): solo le da el foco al panel.
                if self.panes.get(&id).is_some_and(|p| p.term().is_none()) {
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.focus = id;
                    }
                    return;
                }
                // `Ctrl+clic` en un enlace lo abre, también con el informe de ratón del programa activo:
                // un fichero o una carpeta en el visor (con `Shift`, en el gestor de ficheros) y una URL en el navegador.
                if self.mods.ctrl
                    && let Some(target) = self.link_at(pos)
                {
                    match target {
                        links::Target::File { path, .. } if self.mods.shift => links::reveal(path),
                        // Si es una carpeta, la abre el explorador (lo mira el hilo que la lee).
                        links::Target::File { path, line, .. } => self.open_viewer(path, line),
                        url => links::open(url, self.config.editor.clone()),
                    }
                    self.drag = Drag::Link;
                    return;
                }
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.focus = id;
                }
                // Un clic en un panel le devuelve el teclado: el buscador de la barra pierde el foco.
                if let Some(g) = &self.gfx {
                    g.egui.memory_mut(|m| {
                        if let Some(f) = m.focused() {
                            m.surrender_focus(f);
                        }
                    });
                }
                let Some((point, side, col, row)) = self.cell_at(id, rect, pos) else { return };
                let Some(pane) = self.panes.get(&id).and_then(Pane::term) else { return };
                let mode = pane.mode();
                // Con el informe de ratón activo, el clic es del programa (Shift lo fuerza a seleccionar).
                if mode.intersects(TermMode::MOUSE_MODE) && !self.mods.shift {
                    if mode.contains(TermMode::SGR_MOUSE) {
                        pane.write(input::sgr_mouse(0, col, row, true));
                    }
                    return;
                }
                let (t, p, n) = self.last_click;
                let count = if t.elapsed() < Duration::from_millis(400) && p.distance(pos) < 4.0 { n % 3 + 1 } else { 1 };
                self.last_click = (Instant::now(), pos, count);
                let ty = match count {
                    1 => SelectionType::Simple,
                    2 => SelectionType::Semantic,
                    _ => SelectionType::Lines,
                };
                pane.term.lock().selection = Some(Selection::new(ty, point, side));
                self.drag = Drag::Select(id);
            }
            (MouseButton::Left, ElementState::Released) => {
                if let Drag::Select(id) = self.drag
                    && let Some(pane) = self.panes.get(&id).and_then(Pane::term)
                {
                    let text = pane.term.lock().selection_to_string().filter(|t| !t.is_empty());
                    match text {
                        // Al soltar, la selección pasa a la selección primaria; el botón central la pega.
                        Some(t) => self.copy(t, true),
                        None => pane.term.lock().selection = None,
                    }
                } else if self.drag != Drag::Link
                    && over_term
                    && let Some((id, rect)) = self.pane_at(pos)
                    && let Some((_, _, col, row)) = self.cell_at(id, rect, pos)
                    && let Some(pane) = self.panes.get(&id).and_then(Pane::term)
                {
                    let mode = pane.mode();
                    if mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE) && !self.mods.shift {
                        pane.write(input::sgr_mouse(0, col, row, false));
                    }
                }
                self.drag = Drag::None;
            }
            (MouseButton::Middle, ElementState::Pressed) if over_term => {
                if let (Some(text), Some((id, _))) = (self.clipboard_text(true), self.pane_at(pos)) {
                    self.paste_into(id, &text);
                }
            }
            _ => return,
        }
        self.redraw();
    }

    fn mouse_move(&mut self, pos: Pos2) {
        // Con `ARUSTY_DEBUG_LINK` el ratón real no mueve el punto simulado.
        if self.debug_link {
            return;
        }
        self.cursor = pos;
        match self.drag {
            Drag::Separator(last) => {
                let area = layout_rect(self.term_area);
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.drag_separator(area, (last.x, last.y), (pos.x, pos.y));
                }
                self.drag = Drag::Separator(pos);
            }
            Drag::Select(id) => {
                let Some(rect) = self.pane_rects.iter().find(|(p, _)| *p == id).map(|(_, r)| *r) else { return };
                let Some((point, side, _, _)) = self.cell_at(id, rect, pos) else { return };
                let Some(pane) = self.panes.get(&id).and_then(Pane::term) else { return };
                if let Some(sel) = pane.term.lock().selection.as_mut() {
                    sel.update(point, side);
                }
            }
            // Con `Ctrl` pulsado, el subrayado del enlace sigue al ratón.
            Drag::None | Drag::Link if self.mods.ctrl || self.link_hover.is_some() => {}
            Drag::None | Drag::Link => return,
        }
        self.redraw();
    }

    /// Enlace bajo `pos`, según lo que encontró el último frame.
    fn link_at(&self, pos: Pos2) -> Option<links::Target> {
        let (id, row, link) = self.link_hover.as_ref()?;
        let rect = self.pane_at(pos).filter(|(p, _)| p == id)?.1;
        let (_, _, col, r) = self.cell_at(*id, rect, pos)?;
        (r == *row && (link.first..=link.last).contains(&col)).then(|| link.target.clone())
    }

    /// Busca el enlace bajo el ratón si `Ctrl` está pulsado. Solo analiza la fila del ratón, y solo si cambió.
    fn update_link_hover(&mut self, id: PaneId, rect: Rect, snap: &Snapshot) {
        if !(self.mods.ctrl || self.debug_link) || !rect.contains(self.cursor) {
            return;
        }
        let (cw, ch) = self.cell_pt();
        let col = ((self.cursor.x - rect.min.x) / cw) as u16;
        let row = ((self.cursor.y - rect.min.y) / ch) as u16;
        let Some(cells) = snap.lines.get(row as usize) else { return };
        let fresh = matches!(&self.link_row, Some((p, r, c, _)) if *p == id && *r == row && c == cells);
        if !fresh {
            let text: Vec<_> = cells.iter().map(|c| (c.col, c.ch, c.wide)).collect();
            let cwd = self.panes.get(&id).map(Pane::current_cwd).unwrap_or_default();
            self.link_row = Some((id, row, cells.clone(), links::find(&text, &cwd, &home())));
        }
        let osc8 = snap.hyperlinks.iter().find(|h| h.0 == row && (h.1..=h.2).contains(&col));
        let link = match osc8 {
            // Un enlace OSC 8 con un esquema no permitido no se subraya ni se abre.
            Some((_, first, last, uri)) if links::allowed_url(uri) => {
                Some(links::Link { first: *first, last: *last, target: links::Target::Url(uri.clone()) })
            }
            Some(_) => None,
            None => self.link_row.as_ref().and_then(|r| r.3.iter().find(|l| (l.first..=l.last).contains(&col)).cloned()),
        };
        self.link_hover = link.map(|l| (id, row, l));
    }

    fn mouse_wheel(&mut self, delta: MouseScrollDelta) {
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * 3.0,
            MouseScrollDelta::PixelDelta(p) => p.y as f32 / self.cell_px.1,
        };
        self.wheel += lines;
        let steps = self.wheel.trunc() as i32;
        self.wheel -= steps as f32;
        let Some((id, rect)) = self.pane_at(self.cursor) else { return };
        if steps == 0 {
            return;
        }
        let (col, row) = self.cell_at(id, rect, self.cursor).map_or((0, 0), |c| (c.2, c.3));
        let Some(pane) = self.panes.get(&id).and_then(Pane::term) else { return };
        let mode = pane.mode();
        if mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE) {
            let button = if steps > 0 { input::WHEEL_UP } else { input::WHEEL_DOWN };
            for _ in 0..steps.abs() {
                pane.write(input::sgr_mouse(button, col, row, true));
            }
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // Programas a pantalla completa sin ratón (less, man): la rueda se convierte en flechas.
            let key = Key::Named(if steps > 0 { NamedKey::ArrowUp } else { NamedKey::ArrowDown });
            let app_cursor = mode.contains(TermMode::APP_CURSOR);
            for _ in 0..steps.abs() {
                if let Some(b) = input::encode_key(&key, Mods::default(), app_cursor) {
                    pane.write(b);
                }
            }
        } else {
            pane.scroll(steps);
        }
        self.redraw();
    }

    fn key_to_pane(&mut self, event: &KeyEvent) {
        // `Ctrl+C` con texto seleccionado en un panel de módulo o de receta: egui lo copia (una etiqueta no toma el
        // foco, así que egui no se queda la tecla y llega aquí).
        let egui_pane = self.focused_pane().is_some_and(|p| p.module().is_some() || p.recipe().is_some());
        if let Some(g) = self.gfx.as_mut()
            && input::egui_pane_copies(&event.logical_key, self.mods, egui_pane, viewer_selection(&g.egui))
        {
            g.egui_state.egui_input_mut().events.push(egui::Event::Copy);
            self.redraw();
            return;
        }
        // `Esc` en un panel de receta cierra su confirmación o corta el paso en marcha.
        if matches!(event.logical_key, Key::Named(NamedKey::Escape))
            && let Some(id) = self.focused_id()
            && let Some(r) = self.panes.get_mut(&id).and_then(Pane::recipe_mut)
        {
            if r.escape() {
                self.redraw();
            }
            return;
        }
        // `Esc` en un panel de módulo corta su botón en marcha.
        if matches!(event.logical_key, Key::Named(NamedKey::Escape))
            && let Some(id) = self.focused_id()
            && let Some(m) = self.panes.get_mut(&id).and_then(Pane::module_mut)
        {
            if m.escape() {
                self.redraw();
            }
            return;
        }
        let Some(pane) = self.focused_pane() else { return };
        let Some(term) = pane.term() else { return };
        let app_cursor = term.mode().contains(TermMode::APP_CURSOR);
        let bytes = match &event.logical_key {
            // Texto normal: lo que produjo el teclado (incluye teclas muertas: `´` + `e` = `é`).
            Key::Character(_) if !self.mods.ctrl && !self.mods.alt => event.text.as_ref().map(|t| t.as_bytes().to_vec()),
            key => input::encode_key(key, self.mods, app_cursor),
        };
        if let Some(bytes) = bytes {
            term.term.lock().scroll_display(Scroll::Bottom);
            term.write(bytes);
            // `Ctrl+C` en la pregunta de la restauración abre la shell: el panel ya no guarda esa sesión.
            if pane.pending_session.is_some()
                && input::is_ctrl_c(&event.logical_key, self.mods)
                && let Some(id) = self.focused_id()
                && let Some(p) = self.panes.get_mut(&id)
            {
                p.pending_session = None;
            }
            let Some(pane) = self.focused_pane() else { return };
            // Solo observa: los bytes ya salieron y no cambian.
            if let Some(id) = pane.session_id.clone()
                && let Some(k) = input::live_key(&event.logical_key, self.mods)
                && self.live.on_key(&id, k, crate::live::now_ms())
                && let Some(g) = &self.gfx
            {
                g.window.request_redraw();
            }
        }
    }

    /// Título de la sesión del panel con foco; si no es una sesión, el que puso el proceso o su nombre.
    fn tab_title(&self, tab: &Tab) -> String {
        let Some(p) = self.panes.get(&tab.focus) else { return String::new() };
        let session = p.session_id.as_deref().and_then(|id| self.sidebar.as_ref()?.title_of(id));
        let title = match session {
            Some(t) => t.to_string(),
            None if p.title.is_empty() => p.label.clone(),
            None => p.title.clone(),
        };
        let title = match &p.account {
            Some(a) => format!("{title} · {a}"),
            None => title,
        };
        match tab.hidden() {
            0 => title,
            n => format!("{title} (+{n})"),
        }
    }

    /// Resumen del estado de los paneles de una pestaña con sesión, el del foco primero (`live::tab_dot`).
    fn tab_dot(&self, tab: &Tab) -> Option<crate::live::TabDot> {
        let now = SystemTime::now();
        let panes: Vec<_> = std::iter::once(tab.focus)
            .chain(tab.panes().into_iter().filter(|p| *p != tab.focus))
            .filter_map(|id| {
                let session = self.panes.get(&id)?.session_id.as_deref()?;
                let agent = self.live.agent(session).unwrap_or(Agent::Claude);
                Some((agent, self.live.status(session, now, now)))
            })
            .collect();
        crate::live::tab_dot(&panes)
    }

    /// Algún panel de la pestaña tiene una sesión «sin ver».
    fn tab_unseen(&self, tab: &Tab) -> bool {
        tab.panes().into_iter().any(|id| self.panes.get(&id).and_then(|p| p.session_id.as_deref()).is_some_and(|s| self.live.is_unseen(s)))
    }

    /// Ctrl+Shift+Espacio: da el foco a la siguiente sesión que espera (permisos primero). Si no tiene panel,
    /// la reanuda, o muestra la confirmación en la barra lateral.
    fn focus_next_waiting(&mut self) {
        let in_sidebar = |id: &str| self.sidebar.as_ref().is_some_and(|sb| sb.session(id).is_some());
        let has_pane = |id: &str| self.panes.values().any(|p| p.session_id.as_deref() == Some(id));
        let order: Vec<String> = self.live.waiting_order(crate::live::now_ms()).into_iter().filter(|id| in_sidebar(id) || has_pane(id)).collect();
        let pane = self.focused_id();
        let focused_session = self.focused_pane().and_then(|p| p.session_id.as_deref());
        let current = crate::live::waiting_current(pane, focused_session, self.last_waiting.as_ref());
        let Some(next) = crate::live::next_in(&order, current).cloned() else { return };
        if self.focus_session(&next) {
            self.last_waiting = None;
            self.redraw();
            return;
        }
        // Sin panel: queda pedida, para que repetir la tecla pase a la siguiente aunque la confirmación se cancele.
        self.last_waiting = Some((pane, next.clone()));
        let now = SystemTime::now();
        let Some(s) = self.sidebar.as_ref().and_then(|sb| sb.session(&next)).cloned() else { return };
        let status = self.live.status(&s.id, s.last_activity, now);
        match self.sidebar.as_mut().and_then(|sb| sb.request_open(&s, &status, now)) {
            Some(action) => self.sidebar_action(action),
            None => self.sidebar_visible = true, // hay una confirmación guardada: que se vea
        }
        self.redraw();
    }

    /// Da el foco al panel que ejecuta la sesión `id`. Devuelve `false` si no hay ninguno.
    pub fn focus_session(&mut self, id: &str) -> bool {
        self.focus_pane_where(|p| p.session_id.as_deref() == Some(id))
    }

    /// Da el foco al primer panel que cumple `f`, en la pestaña que sea. Devuelve `false` si no hay ninguno.
    fn focus_pane_where(&mut self, f: impl Fn(&Pane) -> bool) -> bool {
        for (ti, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(pid) = tab.panes().into_iter().find(|p| self.panes.get(p).is_some_and(&f)) {
                tab.focus = pid;
                self.active = ti;
                self.redraw();
                return true;
            }
        }
        false
    }

    /// Abre `argv` en `cwd`, en una pestaña nueva o dividiendo el panel con foco, y lo enlaza con `session`.
    fn launch(&mut self, cwd: &Path, argv: &[String], split: bool, session: Option<String>) -> Option<PaneId> {
        let id = if split {
            let id = self.spawn_pane(cwd, argv);
            if let (Some(id), Some(tab)) = (id, self.tabs.get_mut(self.active)) {
                tab.split(Dir::Vertical, id);
            }
            id
        } else {
            self.open_tab(cwd, argv)
        };
        if let Some(p) = id.and_then(|id| self.panes.get_mut(&id)) {
            p.session_id = session;
        }
        self.redraw();
        id
    }

    /// Marca el panel con la cuenta de `cswap` con la que se lanzó, para la pestaña.
    fn tag_account(&mut self, pane: Option<PaneId>, account: Option<u32>) {
        let short = account.and_then(|n| self.sidebar.as_ref()?.account_short(n));
        if let Some(p) = pane.and_then(|id| self.panes.get_mut(&id)) {
            p.account = short;
            p.account_number = account;
        }
    }

    /// Reanuda una sesión. Las de Claude se abren con `account` (cuenta de `cswap`) si hay una.
    fn open_session(&mut self, s: &Session, split: bool, account: Option<u32>) {
        // Una sesión con panel se enfoca, también al pedirla en un panel dividido: nunca dos `claude` sobre ella.
        if self.focus_session(&s.id) {
            return;
        }
        // Las sesiones se abren en chat: las de Claude con su cuenta, las de Codex por ACP (cargan su conversación).
        // Sin `codex-acp` instalado, las de Codex siguen abriéndose en la consola, como antes del chat de Codex.
        let chat = s.agent == Agent::Claude || crate::chat_view::on_path(&crate::acp::program());
        if s.cwd.is_dir() && chat {
            let account = account.filter(|_| s.agent == Agent::Claude);
            if let Some(id) = self.open_chat(&s.cwd, Some(s.id.clone()), account, split, s.agent) {
                let actions = self.panes.get_mut(&id).and_then(Pane::chat_mut).map(ChatPane::load).unwrap_or_default();
                self.chat_actions(id, actions);
                if s.agent == Agent::Claude {
                    self.watch_cold(id, s.id.clone(), false);
                }
            }
            return;
        }
        match sessions::resume_command(s) {
            Ok((cwd, argv)) => {
                let account = account.filter(|_| s.agent == Agent::Claude);
                let argv = match account {
                    Some(_) => crate::accounts::claude_argv(account, &argv[1..].iter().map(String::as_str).collect::<Vec<_>>()),
                    None => argv,
                };
                let pane = self.launch(&cwd, &argv, split, Some(s.id.clone()));
                self.tag_account(pane, account);
            }
            Err(msg) => {
                // El directorio ya no existe o el id no vale: shell en el antepasado más cercano que exista, con el error a la vista.
                let cwd = s.cwd.ancestors().find(|p| p.is_dir()).map_or_else(home, Path::to_path_buf);
                self.launch(&cwd, &notice_argv(&msg), split, None);
            }
        }
    }

    /// Sesión de Claude del panel con foco, si la tiene: la que bifurca la paleta (`Action::Fork`).
    fn focused_claude_session(&self) -> Option<String> {
        let p = self.focused_pane()?;
        let s = p.session_id.clone()?;
        let agent = p.chat().map(ChatPane::agent).or_else(|| self.live.agent(&s)).or_else(|| Some(self.sidebar.as_ref()?.session(&s)?.agent));
        (agent.unwrap_or(Agent::Claude) == Agent::Claude).then_some(s)
    }

    /// Bifurca la sesión de Claude `session` en un panel nuevo que divide el suyo (o el del foco, si no tiene panel):
    /// `claude --resume <session> --fork-session --session-id <nueva>`, con la cuenta del panel original. Si la
    /// original está en la consola, la copia va en la consola; si no, en chat, que arranca al escribir.
    fn fork_session(&mut self, session: &str) {
        let original = self.panes.values().find(|p| p.session_id.as_deref() == Some(session));
        let known = self.sidebar.as_ref().and_then(|sb| sb.session(session));
        // El transcript está en la carpeta del proyecto: la bifurcación arranca donde arrancó la original.
        let cwd = known.map(|k| k.cwd.clone()).or_else(|| original.and_then(|p| p.session_cwd.clone())).or_else(|| original.map(|p| p.cwd.clone()));
        let console = original.is_some_and(|p| p.term().is_some());
        let account = original.map_or_else(|| self.default_account(), |p| p.account_number);
        let Some(cwd) = cwd.filter(|c| c.is_dir()) else {
            return self.show_viewer().show_notice("La carpeta de esta sesión ya no existe: no se puede bifurcar");
        };
        let new = sidebar::new_session_id();
        if new.is_empty() {
            return eprintln!("aviso: sin id para la bifurcación (/proc/sys/kernel/random/uuid)");
        }
        self.focus_session(session);
        let pane = if console {
            self.launch(&cwd, &crate::chat_view::fork_console_argv(account, session, &new), true, Some(new))
        } else {
            let env = self.tab_env(self.active);
            let id = self.new_chat_pane(&cwd, new, account, Agent::Claude, Some(session.to_string()), env);
            if let (Some(id), Some(tab)) = (id, self.tabs.get_mut(self.active)) {
                tab.split(Dir::Vertical, id);
            }
            id
        };
        self.tag_account(pane, account);
        self.redraw();
    }

    /// Estado de restauración: las pestañas, la activa y un `SavedPane` por panel. La sesión y el `cwd` de cada
    /// panel los decide `restore::pane_session`; el directorio de arranque de la sesión sale de la barra lateral o,
    /// si aún no la conoce, del primer hook que enlazó el panel.
    fn saved(&self) -> restore::Saved {
        use crate::live::Status;
        let now = SystemTime::now();
        let panes = self
            .tabs
            .iter()
            .flat_map(Tab::panes)
            .filter_map(|id| {
                let p = self.panes.get(&id)?;
                let s = p.session_id.as_deref().or(p.pending_session.as_deref());
                let known = s.and_then(|s| self.sidebar.as_ref()?.session(s));
                // Una sesión pendiente se guarda aunque se cierre en otra parte: su panel aún no la ha reanudado.
                // Un chat sigue siendo de su sesión aunque su `claude` haya salido: se reanuda al escribir.
                let closed_since = p
                    .session_id
                    .as_deref()
                    .filter(|s| p.chat().is_none() && self.live.status(s, now, now) == Status::Closed)
                    .and_then(|s| self.live.since(s));
                let session_cwd = known.map(|k| k.cwd.as_path()).or(p.session_cwd.as_deref());
                let (session, cwd) = restore::pane_session(s, closed_since, p.started, &p.current_cwd(), session_cwd);
                // Un chat sabe su agente aunque su sesión aún no tenga id (Codex nuevo).
                let agent = p.chat().map(ChatPane::agent).or_else(|| s.and_then(|s| self.live.agent(s))).or(known.map(|k| k.agent));
                Some(SavedPane {
                    id,
                    cwd,
                    session,
                    agent: agent.unwrap_or(Agent::Claude),
                    account: p.account_number,
                    account_name: p.account.clone(),
                    chat: p.chat().is_some(),
                    module: p.module().and_then(|m| Some(m.path().file_stem()?.to_string_lossy().into_owned())),
                    recipe: p.recipe().and_then(|r| Some(r.path().file_stem()?.to_string_lossy().into_owned())),
                    env: p.env.as_ref().map(|e| e.name.clone()),
                })
            })
            .collect();
        restore::Saved { version: restore::VERSION, tabs: self.tabs.clone(), active: self.active, panes }
    }

    /// Serializa el estado y lo manda al hilo de guardado con los `(panel, child_pid)` de los paneles que se
    /// guardan sin sesión y cuya shell no anuncia su directorio con OSC 7 (el de OSC 7 ya va en `saved`). Una vez
    /// por comprobación (1-2 s); el hilo resuelve los `cwd` de `/proc` y decide si escribe.
    fn save_state(&self) {
        let Some((tx, _)) = &self.saver else { return };
        let saved = self.saved();
        let shells = saved
            .panes
            .iter()
            .filter(|p| p.session.is_none())
            .filter_map(|p| self.panes.get(&p.id).filter(|pane| pane.shell_cwd().is_none()).map(|pane| (p.id, pane.child_pid)))
            .collect();
        if let Ok(json) = serde_json::to_string(&saved) {
            let _ = tx.send((json, shells));
        }
    }

    /// Hilo de guardado, con su propia conexión a SQLite. Si se acumulan estados, escribe solo el último.
    fn spawn_saver(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel::<SaveMsg>();
        let db = self.db.clone();
        let handle = std::thread::spawn(move || {
            let store = match Store::open(&db) {
                Ok(s) => s,
                Err(e) => return eprintln!("aviso: no se pudo abrir {} para guardar las pestañas: {e}", db.display()),
            };
            // Se compara el texto final, con los `cwd` de `/proc` ya puestos: un `cd` en una shell también se guarda.
            let mut last = store.get_setting("restore");
            while let Ok(mut msg) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    msg = newer;
                }
                let text = state_to_write(&msg.0, &msg.1);
                if last.as_deref() != Some(text.as_str()) {
                    store.set_setting("restore", &text);
                    last = Some(text);
                }
            }
        });
        self.saver = Some((tx, handle));
    }

    /// Reabre las pestañas de `settings.restore`. `false` si no hay nada que restaurar o no se abrió ningún panel.
    fn restore_saved(&mut self) -> bool {
        // Las sesiones de los paneles del Arusty anterior murieron con él: que salgan «cerradas» y no pidan confirmación.
        self.live.check_pids(crate::plataforma::alive);
        let Some(saved) = self.settings.as_ref().and_then(|s| s.get_setting("restore")).and_then(|j| restore::parse(&j)) else {
            return false;
        };
        // Cada `SavedPane` se usa una sola vez: una hoja repetida o sin datos abre la shell en `$HOME`.
        let mut panes: HashMap<PaneId, SavedPane> = saved.panes.into_iter().map(|p| (p.id, p)).collect();
        let now = SystemTime::now();
        for mut tab in saved.tabs {
            // `remap` da a cada hoja un panel nuevo, corrige un foco que no es hoja y limita las proporciones.
            if !tab.remap(|old| self.restore_pane(panes.remove(&old), now)) {
                self.tabs.push(tab);
            }
        }
        self.active = saved.active.min(self.tabs.len().saturating_sub(1));
        self.redraw();
        !self.tabs.is_empty()
    }

    /// Lanza un panel guardado. Una sesión que puede seguir abierta en otra parte pregunta antes de reanudarse
    /// (`restore::confirm`). Si su directorio ya no existe, abre la shell con el aviso.
    fn restore_pane(&mut self, saved: Option<SavedPane>, now: SystemTime) -> Option<PaneId> {
        let p = saved.unwrap_or_else(|| SavedPane { id: 0, cwd: home(), session: None, agent: Agent::Claude, account: None, account_name: None, chat: false, module: None, env: None, recipe: None });
        let (cwd, notice) = restore::pane_cwd(&p);
        // Cada panel vuelve con el entorno con que arrancó (con su definición de ahora); si ya no está, sin entorno.
        let env = self.env_named(p.env.as_deref());
        // Un módulo vuelve como módulo; si su fichero ya no existe, el panel enseña el error.
        if let Some(name) = &p.module {
            return Some(self.new_module_pane(&crate::modules::dir().join(format!("{name}.toml")), &cwd, env));
        }
        // Una receta vuelve limpia (sin salidas ni valores fijos); si su fichero ya no existe, enseña el error.
        if let Some(name) = &p.recipe {
            return Some(self.new_recipe_pane(&crate::recipes::dir().join(format!("{name}.md")), &cwd, env));
        }
        if let Some(msg) = notice {
            return self.spawn_pane_with(&cwd, &notice_argv(&msg), env);
        }
        let confirm = p.session.as_deref().is_some_and(|s| {
            let last = SystemTime::UNIX_EPOCH + Duration::from_millis(self.live.since(s).unwrap_or(0));
            restore::confirm(now, last, &self.live.status(s, last, now))
        });
        // Un chat vuelve como chat. No pregunta en la consola: su agente no arranca hasta que se escribe. Un chat de
        // Codex sin sesión (no se llegó a escribir) vuelve como chat nuevo.
        if restore::reopens_chat(&p) {
            let codex = p.agent == Agent::Codex;
            let id = self.new_chat_pane(&cwd, p.session.clone().unwrap_or_default(), p.account.filter(|_| !codex), p.agent, None, env)?;
            if let Some(pane) = self.panes.get_mut(&id) {
                pane.account = p.account_name.filter(|_| !codex);
                let notice = if confirm {
                    Some("Esta sesión tuvo actividad hace menos de 2 minutos y puede seguir abierta en otra parte. Escribir aquí la reanuda.")
                } else if codex && p.session.is_some() {
                    // Codex trae la conversación al arrancar (`session/load`), y no arranca hasta que se escribe.
                    Some("La conversación sale al escribir: Codex la carga al arrancar.")
                } else {
                    None
                };
                if let (Some(n), Some(chat)) = (notice, pane.chat_mut()) {
                    chat.notice = Some(n.into());
                }
            }
            if let Some(s) = p.session.filter(|_| !codex) {
                self.watch_cold(id, s, false);
            }
            return Some(id);
        }
        let id = self.spawn_pane_with(&cwd, &restore::pane_argv(&p, confirm), env)?;
        if let Some(pane) = self.panes.get_mut(&id) {
            // Un id que `pane_argv` no reanuda tampoco se enlaza: `Ctrl+Shift+J` lo pasaría a `claude --resume`.
            let session = p.session.filter(|s| sessions::valid_session_id(s));
            pane.session_cwd = session.is_some().then_some(cwd);
            // Con la pregunta en pantalla el panel aún no es de la sesión: si se elige la shell, no debe enlazarse.
            // Si se reanuda, el hook `SessionStart` la enlaza por PID.
            if confirm {
                pane.pending_session = session;
            } else {
                pane.session_id = session;
            }
            pane.account = p.account_name;
            pane.account_number = p.account;
        }
        Some(id)
    }

    /// Abre un chat de `agent` en `cwd`: sobre `session` o, sin ella, una sesión nueva. Con Claude el id lo pone Arusty
    /// (la pestaña queda enlazada a su fila en cuanto aparezca el transcript); con Codex lo da el agente al arrancar
    /// (`ChatAction::Linked`). En una pestaña nueva o dividiendo el panel con foco.
    fn open_chat(&mut self, cwd: &Path, session: Option<String>, account: Option<u32>, split: bool, agent: Agent) -> Option<PaneId> {
        let session = match (session, agent) {
            (Some(s), _) => s,
            (None, Agent::Codex) => String::new(),
            (None, Agent::Claude) => sidebar::new_session_id(),
        };
        if session.is_empty() && agent == Agent::Claude {
            eprintln!("aviso: sin id para la sesión nueva (/proc/sys/kernel/random/uuid)");
            return None;
        }
        // Dividiendo, el chat es un panel más de la pestaña activa y lleva su entorno; en una pestaña nueva, ninguno.
        let env = if split { self.tab_env(self.active) } else { None };
        let id = self.new_chat_pane(cwd, session, account, agent, None, env)?;
        match self.tabs.get_mut(self.active) {
            Some(tab) if split => tab.split(Dir::Vertical, id),
            _ => {
                self.tabs.push(Tab::new(id));
                self.active = self.tabs.len() - 1;
            }
        }
        self.tag_account(Some(id), account);
        self.redraw();
        Some(id)
    }

    /// Crea el panel de chat de `session` en `cwd`, fuera de las pestañas: lo coloca quien lo llama. Una sesión vacía
    /// (Codex nuevo) no enlaza el panel hasta que el agente da su id. `fork`: sesión de la que bifurca (`Launch::fork`).
    /// `env`: entorno del panel (variables de su agente y de sus `!comando`).
    fn new_chat_pane(&mut self, cwd: &Path, session: String, account: Option<u32>, agent: Agent, fork: Option<String>, env: Option<crate::envs::Env>) -> Option<PaneId> {
        let id = self.next_id;
        self.next_id += 1;
        let chat = self.chat_pane(id, cwd, &session, account, agent, fork, env.as_ref());
        let mut pane = Pane::from_chat(chat, cwd, 0);
        pane.env = env;
        pane.session_id = Some(session).filter(|s| !s.is_empty());
        pane.session_cwd = Some(cwd.to_path_buf());
        pane.account_number = account;
        self.panes.insert(id, pane);
        Some(id)
    }

    /// `Ctrl+Shift+J`: cambia el panel `id` entre chat y consola de la misma sesión, en el mismo sitio. Primero cierra
    /// el agente actual y espera a que salga (`UserEvent::Switch`): nunca hay dos sobre la misma sesión. Si el agente
    /// trabaja o espera un permiso, pregunta antes (salvo con `confirmed`). Vale para Claude y para Codex.
    fn toggle_chat(&mut self, id: PaneId, confirmed: bool) {
        use crate::live::{Status, WaitReason};
        let Some(pane) = self.panes.get(&id) else { return };
        let Some(session) = pane.session_id.clone() else {
            self.show_viewer().show_notice("Este panel no tiene una sesión de Claude ni de Codex");
            return;
        };
        // El del chat; en la consola, el de la sesión (hooks o barra lateral).
        let agent = pane.chat().map(ChatPane::agent).or_else(|| self.live.agent(&session)).or_else(|| Some(self.sidebar.as_ref()?.session(&session)?.agent)).unwrap_or(Agent::Claude);
        let now = SystemTime::now();
        if !confirmed && matches!(self.live.status(&session, now, now), Status::Running { .. } | Status::Waiting(WaitReason::Permission(_))) {
            self.confirm_switch = Some(id);
            return self.redraw();
        }
        self.switch_pane(id, agent, false);
    }

    /// Cierra el agente del panel `id`, espera a que salga y lanza en el mismo panel el chat o la consola de su sesión
    /// (`finish_switch`): el otro modo o, con `same`, el mismo (relanzar con otra cuenta).
    fn switch_pane(&mut self, id: PaneId, agent: Agent, same: bool) {
        // El id va a `claude --resume` o `codex resume`: uno raro no se reanuda (`sessions::valid_session_id`).
        if self.panes.get(&id).and_then(|p| p.session_id.as_deref()).is_some_and(|s| !sessions::valid_session_id(s)) {
            self.show_viewer().show_notice("El id de la sesión de este panel no es válido: no se reanuda");
            return;
        }
        let Some(pane) = self.panes.get_mut(&id) else { return };
        let (to, done) = match std::mem::replace(&mut pane.body, crate::pane::Body::Switching) {
            crate::pane::Body::Chat(chat) if same => (Switch::Chat(agent), chat.close()),
            crate::pane::Body::Chat(chat) => (Switch::Console { exists: chat.session_exists(), agent }, chat.close()),
            // Soltar el terminal cierra el PTY: su proceso recibe SIGHUP. Se espera a que desaparezca su PID.
            // En Windows, ConPTY no manda SIGHUP: si a los 5 s sigue vivo, se mata con su árbol.
            crate::pane::Body::Term(term) => {
                drop(term);
                let (tx, rx) = std::sync::mpsc::channel();
                let pid = pane.child_pid;
                std::thread::spawn(move || {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while crate::plataforma::alive(pid) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    #[cfg(windows)]
                    if crate::plataforma::alive(pid) {
                        crate::plataforma::kill_group(pid, true);
                    }
                    let _ = tx.send(());
                });
                (if same { Switch::Console { exists: true, agent } } else { Switch::Chat(agent) }, Some(rx))
            }
            crate::pane::Body::Switching => return,
            // Un módulo no tiene sesión: no llega aquí, pero si llega, se queda como estaba.
            other @ crate::pane::Body::Recipe(_) => {
                pane.body = other;
                return;
            }
            module @ crate::pane::Body::Module(_) => {
                pane.body = module;
                return;
            }
        };
        self.switching.insert(id, to);
        self.park_missions();
        let proxy = Mutex::new(self.proxy.clone());
        std::thread::spawn(move || {
            if let Some(rx) = done {
                let _ = rx.recv();
            }
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Switch(id)));
        });
        self.redraw();
    }

    /// El proceso anterior del panel `id` salió: lanza el chat o la consola de la sesión en el mismo panel.
    fn finish_switch(&mut self, id: PaneId) {
        let Some(to) = self.switching.remove(&id) else { return };
        let Some(pane) = self.panes.get(&id) else { return };
        let (Some(session), account) = (pane.session_id.clone(), pane.account_number) else { return };
        let cwd = pane.session_cwd.clone().unwrap_or_else(|| pane.cwd.clone());
        // El mismo panel relanza con el entorno con que arrancó: su etiqueta sigue siendo verdad.
        let env = pane.env.clone();
        self.sizes.remove(&id);
        let send = self.continue_after.remove(&id);
        match to {
            Switch::Chat(agent) => {
                let mut chat = self.chat_pane(id, &cwd, &session, account, agent, None, env.as_ref());
                // Codex trae la conversación al arrancar: el chat arranca ya, no al escribir.
                let mut actions = chat.load();
                if send {
                    actions.extend(chat.send_text(CONTINUE));
                }
                if let Some(pane) = self.panes.get_mut(&id) {
                    (pane.body, pane.child_pid, pane.label) = (crate::pane::Body::Chat(Box::new(chat)), 0, "chat".into());
                }
                self.chat_actions(id, actions);
            }
            Switch::Console { exists, agent } => {
                let mut argv = match agent {
                    Agent::Claude => crate::chat_view::console_argv(account, &session, exists),
                    Agent::Codex => vec!["codex".into(), "resume".into(), session.clone()],
                };
                // `claude --resume <id> continúa` reanuda la sesión y envía ese primer mensaje.
                if send && agent == Agent::Claude {
                    argv.push(CONTINUE.into());
                }
                let proxy = Mutex::new(self.proxy.clone());
                let notify = move |e: PaneEvent| {
                    let _ = proxy.lock().map(|p| p.send_event(UserEvent::Pane(e)));
                };
                let vars = env.as_ref().map(crate::envs::Env::process_vars).unwrap_or_default();
                match Pane::spawn(id, &cwd, &argv, (80, 24), self.cell_px, self.config.scrollback, &self.config.theme, self.scope, &vars, notify) {
                    Ok(new) => {
                        if let Some(pane) = self.panes.get_mut(&id) {
                            (pane.child_pid, pane.label, pane.started) = (new.child_pid, new.label.clone(), new.started);
                            pane.body = new.body;
                        }
                    }
                    Err(e) => eprintln!("aviso: no se pudo abrir la consola de {session}: {e}"),
                }
            }
        }
        self.redraw();
    }

    /// El chat de `session` con `agent` para el panel `id`; su agente arranca con el primer mensaje (o con
    /// `ChatPane::load`).
    #[allow(clippy::too_many_arguments)]
    fn chat_pane(&self, id: PaneId, cwd: &Path, session: &str, account: Option<u32>, agent: Agent, fork: Option<String>, env: Option<&crate::envs::Env>) -> ChatPane {
        // Una bifurcación lleva el título de la original: su historial es ese.
        let title = self.sidebar.as_ref().and_then(|sb| sb.title_of(fork.as_deref().unwrap_or(session))).unwrap_or("Chat nuevo").to_string();
        let program = match agent {
            Agent::Claude => std::env::var("ARUSTY_CLAUDE").unwrap_or_else(|_| "claude".into()),
            Agent::Codex => crate::acp::program(),
        };
        let env = env.map(crate::envs::Env::process_vars).unwrap_or_default();
        let launch = Launch { program, account, scope: self.scope, cwd: cwd.to_path_buf(), agent, fork, env, mode: "auto" };
        let proxy = Mutex::new(self.proxy.clone());
        let mut chat = ChatPane::new(session.to_string(), title, launch, move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Chat(id)));
        });
        chat.visual = self.visual;
        // Una misión a medias sale parada: se reanuda con un clic.
        if let Some(m) = self.missions.get(session) {
            chat.restore_mission(m.clone());
        }
        chat
    }

    /// Lo que pide un chat: estado en vivo, enlace con su sesión, abrir Cambios o el mapa.
    fn chat_actions(&mut self, id: PaneId, actions: Vec<ChatAction>) {
        for a in actions {
            let Some(pane) = self.panes.get_mut(&id) else { return };
            let session = pane.session_id.clone().unwrap_or_default();
            let agent = pane.chat().map_or(Agent::Claude, ChatPane::agent);
            match a {
                ChatAction::Started(pid) => pane.child_pid = pid,
                // Con ACP el chat cuenta los turnos: se aplican como los hooks `UserPromptSubmit` y `Stop`.
                ChatAction::Turn(running) if !session.is_empty() => {
                    let kind = if running { crate::live::Kind::Prompt } else { crate::live::Kind::Stop };
                    let e = crate::live::HookEvent {
                        agent,
                        session,
                        kind,
                        detail: None,
                        cwd: pane.cwd.to_string_lossy().into_owned(),
                        pid: Some(pane.child_pid).filter(|p| *p != 0),
                        at: crate::live::now_ms(),
                        transcript: None,
                        agent_id: None,
                        file: None,
                    };
                    self.on_hook(e);
                }
                ChatAction::Turn(_) => {}
                ChatAction::Failed(detail) if !session.is_empty() => {
                    let e = crate::live::HookEvent {
                        agent,
                        session,
                        kind: crate::live::Kind::Failure,
                        detail: Some(detail),
                        cwd: pane.cwd.to_string_lossy().into_owned(),
                        pid: Some(pane.child_pid).filter(|p| *p != 0),
                        at: crate::live::now_ms(),
                        transcript: None,
                        agent_id: None,
                        file: None,
                    };
                    self.on_hook(e);
                }
                ChatAction::Failed(_) => {}
                ChatAction::Linked(s) => pane.session_id = Some(s),
                ChatAction::QuickCopy => self.toggle_quick_copy(Some(id)),
                ChatAction::BaseAuto(on) => self.set_base_auto(id, on),
                // El chat ya envió el texto o lo pasó a su cuadro de escribir: la propuesta se quita.
                ChatAction::Proposal(choice) => {
                    use crate::chat_view::ProposalChoice;
                    let Some(p) = self.proposals.take(Some(id)) else { continue };
                    if self.live.debug {
                        eprintln!("propuesta: {choice:?} en el panel {id}: {}", p.origin);
                    }
                    let result = match choice {
                        ProposalChoice::Send => Ok("enviado"),
                        ProposalChoice::Edit => Ok("editado"),
                        ProposalChoice::Drop => Err(crate::ctl::REJECTED),
                    };
                    self.answer_proposal(&p, result.map(|r| serde_json::json!({ "resultado": r })));
                }
                ChatAction::Groups { session, result } => self.on_groups(&session, result),
                ChatAction::Mission(m) => self.on_mission(*m),
                ChatAction::Lienzo(call) => match self.viewer.as_mut().and_then(|v| v.lienzo.as_mut()) {
                    Some(l) => l.hand(*call),
                    None => (call.reply)(Err("El Lienzo está cerrado. Sigue sin él.".into())),
                },
                ChatAction::Notify(text) => {
                    if !self.in_view(&session) {
                        self.notify(&session, text)
                    }
                }
                ChatAction::Answered => {
                    self.live.on_key(&session, crate::live::LiveKey::Answer, crate::live::now_ms());
                }
                ChatAction::Usage(limits) => {
                    let account = pane.account_number;
                    if let Some(sb) = self.sidebar.as_mut() {
                        sb.set_live_usage(account, limits);
                    }
                }
                ChatAction::ToConsole => {
                    self.toggle_chat(id, false);
                    return self.redraw();
                }
                ChatAction::Interrupted => {
                    self.live.on_key(&session, crate::live::LiveKey::Interrupt, crate::live::now_ms());
                }
                // El permiso llega por el protocolo, no por un hook: se aplica como el hook `PermissionRequest`, así
                // salen el estado «permiso», la notificación y `Ctrl+Shift+Espacio`.
                ChatAction::Asked(p) => {
                    let e = crate::live::HookEvent {
                        agent,
                        session,
                        kind: crate::live::Kind::Permission,
                        detail: Some(p.tool),
                        cwd: pane.cwd.to_string_lossy().into_owned(),
                        pid: Some(pane.child_pid).filter(|p| *p != 0),
                        at: crate::live::now_ms(),
                        transcript: None,
                        agent_id: None,
                        file: None,
                    };
                    self.on_hook(e);
                }
                ChatAction::Conv(ConvAction::OpenChanges { .. }) if agent == Agent::Codex => {
                    self.show_viewer().show_notice("Solo hay cambios para sesiones de Claude");
                }
                ChatAction::Conv(ConvAction::OpenChanges { tool_use_id }) => {
                    let title = self.sidebar.as_ref().and_then(|sb| sb.title_of(&session)).unwrap_or_default().to_string();
                    self.show_viewer().open_changes_at(session, title, tool_use_id);
                    self.sync_changes_session();
                }
                ChatAction::Conv(ConvAction::AgentMap) => self.open_agent_map(session),
                ChatAction::Conv(ConvAction::OpenUrl(url)) => links::open(links::Target::Url(url), None),
                ChatAction::Conv(ConvAction::ShowInFolder(path)) => {
                    if std::env::var_os("ARUSTY_DEBUG_LIVE").is_some() {
                        eprintln!("chat: abrir la carpeta de {}", path.display());
                    }
                    links::show_in_folder(path)
                }
                // `ChatPane::ui` ya lo ha escrito en su cuadro.
                ChatAction::Conv(ConvAction::Answer(..) | ConvAction::Quote(_)) => {}
                ChatAction::Conv(ConvAction::OpenMockup(svg, text)) => {
                    let page = crate::mockup::for_lienzo(&text, svg, &self.config.theme, self.chat_skin);
                    self.open_lienzo().open_mockup(&page);
                }
                ChatAction::Conv(ConvAction::Tour { stop, text, at_ms }) => {
                    let cwd = pane.cwd.clone();
                    let (key, root, session) = self.files_place(Some(session).filter(|s| !s.is_empty()));
                    let v = self.show_viewer();
                    v.set_place(&key, root, session);
                    v.start_tour(&text, stop, cwd, at_ms);
                }
                ChatAction::Conv(ConvAction::OpenFile(path, line)) => {
                    if std::env::var_os("ARUSTY_DEBUG_LIVE").is_some() {
                        eprintln!("chat: abrir en el visor {}", path.display());
                    }
                    self.open_viewer(path, line)
                }
            }
        }
        self.redraw();
    }

    /// Una misión ha cambiado: se guarda en su hilo y la fila de su sesión la enseña.
    fn on_mission(&mut self, m: crate::missions::Mission) {
        let badge = m.badge();
        if let Some(sb) = &mut self.sidebar {
            sb.set_mission(&m.session, badge.clone());
        }
        if let Some((tx, _)) = &self.mission_saver {
            let _ = tx.send(m.clone());
        }
        match badge {
            Some(_) => self.missions.insert(m.session.clone(), m),
            None => self.missions.remove(&m.session),
        };
    }

    /// Las misiones en marcha cuyo chat se ha cerrado o ha pasado a la consola quedan paradas: la barra lo dice.
    fn park_missions(&mut self) {
        let open: std::collections::HashSet<&str> = self.panes.values().filter(|p| p.chat().is_some()).filter_map(|p| p.session_id.as_deref()).collect();
        let lost: Vec<_> = self.missions.values().filter(|m| m.active() && !open.contains(m.session.as_str())).cloned().collect();
        for mut m in lost {
            m.step(crate::missions::Event::Reopened, crate::live::now_ms());
            self.on_mission(m);
        }
    }

    /// Lee las misiones sin cerrar y arranca el hilo que las guarda, con su propia conexión a SQLite. Al salir se espera a que
    /// acabe (`exiting`): el tope de dinero cuenta lo gastado hasta el último momento.
    fn spawn_mission_saver(&mut self) {
        for m in self.settings.as_ref().map(Store::missions).unwrap_or_default() {
            if let Some(sb) = &mut self.sidebar {
                let mut parked = m.clone();
                parked.step(crate::missions::Event::Reopened, crate::live::now_ms());
                sb.set_mission(&m.session, parked.badge());
            }
            self.missions.insert(m.session.clone(), m);
        }
        let (tx, rx) = std::sync::mpsc::channel::<crate::missions::Mission>();
        let db = self.db.clone();
        let handle = std::thread::spawn(move || {
            let store = match Store::open(&db) {
                Ok(s) => s,
                Err(e) => return eprintln!("aviso: no se pudo abrir {} para guardar las misiones: {e}", db.display()),
            };
            for m in rx {
                store.save_mission(&m);
            }
        });
        self.mission_saver = Some((tx, handle));
    }

    /// Claude dijo cómo agrupar los cambios de `session` (`chat_view::Ask::Groups`): van al visor.
    fn on_groups(&mut self, session: &str, result: Result<serde_json::Value, String>) {
        if let Some(v) = self.viewer.as_mut() {
            v.review.on_groups(session, result);
        }
        self.redraw();
    }

    /// Pregunta al margen, en el chat de la sesión de los cambios, cómo se agrupan. Sin chat, lo dice en el visor.
    fn ask_groups(&mut self, question: &str) {
        let Some(session) = self.viewer.as_ref().and_then(Viewer::changes_session).map(String::from) else { return };
        let chat = self.panes.iter_mut().filter(|(_, p)| p.session_id.as_deref() == Some(session.as_str())).find_map(|(id, p)| Some((*id, p.chat_mut()?)));
        let Some((id, chat)) = chat else {
            return self.on_groups(&session, Err("abre esta sesión en un chat y prueba otra vez".into()));
        };
        let mut out = vec![];
        chat.ask(crate::chat_view::Ask::Groups(session), serde_json::json!({"subtype": "side_question", "question": question}), &mut out);
        self.chat_actions(id, out);
    }

    fn default_account(&self) -> Option<u32> {
        self.sidebar.as_ref().and_then(Sidebar::default_account)
    }

    fn sidebar_action(&mut self, action: SidebarAction) {
        match action {
            SidebarAction::Open(s) => self.open_session(&s, false, self.default_account()),
            SidebarAction::OpenSplit(s) => self.open_session(&s, true, self.default_account()),
            SidebarAction::OpenAs(s, account) => self.open_session(&s, false, Some(account)),
            SidebarAction::Continue(s, account) => self.confirm_continue = Some((s, account)),
            SidebarAction::New { cwd, agent: Agent::Claude, account } => {
                self.new_claude_chat(&cwd, account);
            }
            SidebarAction::NewCodexChat { cwd } => {
                self.open_chat(&cwd, None, None, false, Agent::Codex);
            }
            SidebarAction::New { cwd, agent: Agent::Codex, .. } => {
                self.launch(&cwd, &["codex".to_string()], false, None);
            }
            SidebarAction::Shell { cwd } => {
                self.launch(&cwd, &[], false, None);
            }
            SidebarAction::AgentMap(s) => self.open_agent_map(s.id),
            SidebarAction::Stats => self.open_stats(),
            SidebarAction::Changes(s) => self.open_changes(s.id),
            SidebarAction::Conversation(s) => self.open_conversation(s.id),
            SidebarAction::Fork(s) => self.fork_session(&s.id),
            SidebarAction::Base(s) => self.toggle_base(&s.id, &s.cwd),
            SidebarAction::Found { session, item } => {
                self.open_conversation(session);
                if let Some(c) = self.viewer.as_mut().and_then(|v| v.conversation_mut()) {
                    c.jump_to_item(item);
                }
            }
            SidebarAction::Hide => self.sidebar_visible = false,
            SidebarAction::NewTask(group) => self.tasks.open_form(Some(&group)),
            SidebarAction::Task(key, op) => {
                self.sync_task_vars();
                let events = self.tasks.act(&key, op);
                self.task_events(events);
            }
        }
    }

    /// Las órdenes de una tarea llevan el entorno de la pestaña activa, como un panel nuevo de esa pestaña.
    fn sync_task_vars(&mut self) {
        self.tasks.vars = self.tab_env(self.active).as_ref().map(crate::envs::Env::process_vars).unwrap_or_default();
    }

    /// Recoge lo nuevo de las tareas (`UserEvent::Tasks`). Redibuja con la tarjeta o el formulario abiertos, o si
    /// cambia alguna fila de la barra: una orden que escribe sin parar con todo cerrado no redibuja.
    fn poll_tasks(&mut self) {
        let before = self.tasks.rows();
        // Lo que crean las variables de depuración (`ARUSTY_TAREA_CREAR`) también lleva el entorno de la pestaña.
        self.sync_task_vars();
        let events = self.tasks.poll();
        let changed = self.tasks.visible() || !events.is_empty() || (self.sidebar_visible && self.tasks.rows() != before);
        self.task_events(events);
        if changed {
            self.redraw();
        }
    }

    /// Lo que piden las tareas: abrir su chat (con el encargo la primera vez) o su diff en el visor.
    fn task_events(&mut self, events: Vec<crate::task_view::TaskEvent>) {
        use crate::task_view::TaskEvent;
        for e in events {
            match e {
                TaskEvent::Diff(path) => self.open_viewer(path, None),
                TaskEvent::Chat { key, cwd, session, account, model, prompt } => {
                    let open = session.as_deref().and_then(|s| self.panes.iter().find(|(_, p)| p.session_id.as_deref() == Some(s)).map(|(id, _)| *id));
                    let id = match open {
                        Some(id) => {
                            self.focus_session(session.as_deref().unwrap_or_default());
                            id
                        }
                        // Divide la pestaña activa: el chat lleva su entorno, como las órdenes de la tarea.
                        None => match self.open_chat(&cwd, session.clone(), account, true, Agent::Claude) {
                            Some(id) => id,
                            None => continue,
                        },
                    };
                    if let Some(chat) = self.panes.get_mut(&id).and_then(Pane::chat_mut) {
                        if let Some(m) = &model {
                            chat.set_model(m);
                        }
                        let actions = prompt.map(|p| chat.send_text(&p)).unwrap_or_default();
                        self.chat_actions(id, actions);
                    }
                    if session.is_none()
                        && let Some(s) = self.panes.get(&id).and_then(|p| p.session_id.clone())
                    {
                        self.tasks.set_session(&key, &s);
                    }
                }
            }
        }
        self.redraw();
    }

    fn open_agent_map(&mut self, session: String) {
        let title = self.sidebar.as_ref().and_then(|sb| sb.title_of(&session)).unwrap_or_default().to_string();
        let proxy = Mutex::new(self.proxy.clone());
        self.agent_map = Some(crate::agent_map::AgentMap::new(session, title, move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Sessions));
        }));
        self.redraw();
    }

    /// Abre «Estadísticas de uso» sobre la carpeta del panel con foco (su proyecto es el del filtro «Solo …»).
    fn open_stats(&mut self) {
        let proxy = Mutex::new(self.proxy.clone());
        self.stats = Some(crate::stats_view::StatsView::new(self.focused_cwd(), move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Stats));
        }));
        self.redraw();
    }

    /// El visor, creado la primera vez que se pide; lo deja visible.
    fn show_viewer(&mut self) -> &mut Viewer {
        let proxy = Mutex::new(self.proxy.clone());
        self.visor_visible = true;
        self.redraw();
        let (db, reviews) = (self.db.clone(), self.config.review_dir.clone());
        let settings = &self.settings;
        self.viewer.get_or_insert_with(|| {
            let mut v = Viewer::new(move || {
                let _ = proxy.lock().map(|p| p.send_event(UserEvent::Sessions));
            });
            (v.review.db, v.review.dir) = (Some(db), reviews);
            crate::lienzo_views::board().off = settings.as_ref().and_then(|s| s.get_setting("lienzo_vistas")).as_deref() == Some("no");
            v.prefs = settings.as_ref().and_then(|s| s.get_setting("explorador")).map(|s| crate::explorer::Prefs::from_setting(&s)).unwrap_or_default();
            v
        })
    }

    /// Modo Lienzo del visor.
    fn open_lienzo(&mut self) -> &mut crate::lienzo::Lienzo {
        let proxy = Mutex::new(self.proxy.clone());
        self.show_viewer().open_lienzo(move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Lienzo));
        })
    }

    /// El panel al que se manda lo señalado en el Lienzo: el del foco si tiene una sesión de Claude; si no, el primer chat con
    /// Claude de la pestaña.
    fn lienzo_target(&self) -> Option<PaneId> {
        let claude = |id: &PaneId| self.panes.get(id).is_some_and(|p| p.chat().is_some_and(|c| c.agent() == Agent::Claude));
        // Una consola solo vale si su sesión de Claude no se ha cerrado: si no, el texto iría a una shell.
        let console = |id: &PaneId| {
            let Some(p) = self.panes.get(id).filter(|p| p.term().is_some()) else { return false };
            let session = p.session_id.as_deref().filter(|s| {
                let now = SystemTime::now();
                self.live.status(s, now, now) != crate::live::Status::Closed
            });
            session.is_some_and(|s| self.sidebar.as_ref().and_then(|sb| sb.session(s)).is_none_or(|s| s.agent == Agent::Claude))
        };
        let tab = self.tabs.get(self.active)?;
        Some(tab.focus).filter(|id| claude(id) || console(id)).or_else(|| layout::pane_order(std::slice::from_ref(tab), 0).into_iter().find(claude))
    }

    /// Lo que el Lienzo sabe de esa sesión. Se llama en cada frame.
    fn feed_lienzo(&mut self) {
        let Some(share) = self.viewer.as_ref().and_then(|v| v.lienzo.as_ref()).map(|l| l.share) else { return };
        use crate::lienzo::{Feed, HandsOn, To};
        let target = self.lienzo_target();
        // Claude lo usa mientras esté abierto, aunque el usuario pase a otra pestaña: quien ya lo tiene, lo conserva.
        // También si mira otro modo del visor un momento; pero ahí no se le da a ninguno más.
        let open = self.visor_visible && share;
        let front = open && self.viewer.as_ref().is_some_and(|v| v.mode() == Mode::Lienzo);
        for (id, p) in &mut self.panes {
            if let Some(c) = p.chat_mut() {
                c.offer_lienzo(open, front && target == Some(*id));
            }
        }
        let pane = target.and_then(|id| self.panes.get(&id));
        let chat = pane.and_then(Pane::chat);
        let cache = pane.and_then(|p| self.sidebar.as_ref()?.session(p.session_id.as_deref()?)?.cache.as_ref());
        // El turno que se sigue es el del chat que tiene lo señalado, aunque el foco esté en otro.
        let work = self.viewer.as_ref().and_then(|v| v.lienzo.as_ref()?.working()).or(target);
        let worker = work.and_then(|id| self.panes.get(&id)?.chat());
        let feed = Feed {
            session: crate::lienzo_servers::Session {
                cwd: pane.map_or_else(|| self.focused_cwd(), |p| p.cwd.clone()),
                pids: pane.map(|p| p.child_pid).filter(|p| *p != 0).into_iter().collect(),
            },
            id: work.and_then(|id| self.panes.get(&id)?.session_id.clone()),
            to: match (pane, chat) {
                (_, Some(_)) => To::Chat,
                (Some(_), None) => To::Console,
                (None, _) => To::Nobody,
            },
            pane: work,
            busy: worker.is_some_and(ChatPane::busy),
            edits: worker.map_or(0, |c| c.edits),
            to_code: {
                let used = chat.is_some_and(ChatPane::just_used).then_some(std::time::Duration::from_secs(1));
                match (cache, chat) {
                    (Some(c), _) => crate::savings::price(&c.model).map(|p| crate::savings::small_task(c.context, c.remaining(SystemTime::now()).or(used), c.ttl, p)),
                    // Un chat sin estrenar: lo que carga Claude Code al empezar, a precio de Opus si aún no ha dicho su modelo.
                    (None, Some(chat)) => {
                        let model = Some(chat.model()).filter(|m| !m.is_empty()).unwrap_or("claude-opus-5-6");
                        crate::savings::price(model).map(|p| crate::savings::small_task(25_000, None, std::time::Duration::from_secs(3600), p))
                    }
                    _ => None,
                }
            },
            hands: chat.map_or(HandsOn::No, ChatPane::lienzo),
            context: cache.map(|c| c.context),
            warm: cache.is_some_and(|c| c.remaining(SystemTime::now()).is_some()) || chat.is_some_and(ChatPane::just_used),
            model: chat.map(ChatPane::model).filter(|m| !m.is_empty()).or(cache.map(|c| c.model.as_str())).unwrap_or_default().to_string(),
        };
        let visible = self.visor_visible;
        if let Some(v) = self.viewer.as_mut() {
            let on = visible && v.mode() == Mode::Lienzo;
            if let Some(l) = v.lienzo.as_mut() {
                l.feed = feed;
                l.visible(on);
                // Con el visor cerrado, la comparación espera: arrancaría el navegador para nadie.
                if visible && l.views.asks() {
                    let said = work.and_then(|id| self.panes.get(&id)?.chat()).map(ChatPane::last_turn_text).unwrap_or_default();
                    l.views.said(said);
                }
            }
        }
    }

    /// Manda lo señalado: al chat, como un mensaje con sus imágenes; a una consola, escrito sin Enter y con las rutas de los
    /// recortes, para que el usuario lo repase y lo envíe él.
    fn send_marks(&mut self, text: &str, images: Vec<Vec<u8>>) {
        let id = self.lienzo_target();
        let result = if let Some((id, chat)) = id.and_then(|id| Some((id, self.panes.get_mut(&id)?.chat_mut()?))) {
            let images: Vec<(Vec<u8>, &str)> = images.into_iter().map(|i| (i, "image/png")).collect();
            let actions = chat.send_blocks(crate::attach::blocks(text, &images, &[]));
            self.chat_actions(id, actions);
            Ok(Some(id))
        } else if let Some(t) = id.and_then(|id| self.panes.get(&id)?.term()) {
            use base64::Engine;
            let dir = crate::attach::image_cache_dir();
            let save = |png: &Vec<u8>| crate::attach::cache_image(dir.as_deref()?, &base64::engine::general_purpose::STANDARD.encode(png), "image/png");
            let mut all: Vec<String> = images.iter().filter_map(save).map(|p| crate::attach::mention(&p.to_string_lossy())).collect();
            all.push(text.to_string());
            t.term.lock().scroll_display(Scroll::Bottom);
            t.write(crate::review::pty_bytes(&all.join("\n"), t.mode().contains(TermMode::BRACKETED_PASTE)));
            Ok(None)
        } else {
            Err("Abre un chat con Claude (Ctrl+Shift+N) para mandárselo. Lo que has señalado sigue aquí.".to_string())
        };
        if let Some(l) = self.viewer.as_mut().and_then(|v| v.lienzo.as_mut()) {
            l.sent(result);
        }
    }

    /// Deja `text` escrito en la sesión del Lienzo, sin enviarlo, y le da el teclado.
    fn draft_from_lienzo(&mut self, text: &str) {
        let Some(id) = self.lienzo_target() else { return };
        if let Some(chat) = self.panes.get_mut(&id).and_then(Pane::chat_mut) {
            chat.add_draft(text);
            if let Some(t) = self.tabs.get_mut(self.active) {
                t.focus = id;
            }
            if let Some(g) = &self.gfx {
                g.egui.memory_mut(|m| m.request_focus(crate::chat_view::input_id(id)));
            }
        } else if let Some(t) = self.panes.get(&id).and_then(Pane::term) {
            t.write(crate::review::pty_bytes(text, t.mode().contains(TermMode::BRACKETED_PASTE)));
        }
        self.redraw();
    }

    fn open_viewer(&mut self, path: PathBuf, line: Option<u32>) {
        let (key, root, session) = self.files_place(None);
        let v = self.show_viewer();
        v.set_place(&key, root, session);
        v.open_file(path, line);
    }

    /// De quién es el modo Ficheros: de `session`, de la del panel con foco o, sin sesión, de su carpeta. Y dónde empieza, y si hay sesión.
    fn files_place(&self, session: Option<String>) -> (String, PathBuf, bool) {
        let session = session.or_else(|| self.focused_pane().and_then(|p| p.session_id.clone()));
        let known = session.as_ref().and_then(|id| Some(self.sidebar.as_ref()?.session(id)?.cwd.clone()));
        let any = known.is_some();
        let dir = known.unwrap_or_else(|| self.focused_cwd());
        (session.unwrap_or_else(|| dir.to_string_lossy().into_owned()), dir, any)
    }

    /// Adjunta un fichero o una carpeta del visor al panel con foco: al próximo mensaje de su chat o, en una consola con una
    /// sesión, como `@ruta` sin Enter.
    fn attach_from_viewer(&mut self, path: &Path) {
        let says = match self.focused_id().and_then(|id| self.panes.get_mut(&id)) {
            Some(p) => {
                let session = p.session_id.is_some();
                if let Some(chat) = p.chat_mut() {
                    chat.attach(path.to_path_buf());
                    Ok("Adjuntado al próximo mensaje del chat")
                } else if let Some(t) = p.term().filter(|_| session) {
                    let text = crate::attach::mention(&path.to_string_lossy()) + " ";
                    t.write(crate::review::pty_bytes(&text, t.mode().contains(TermMode::BRACKETED_PASTE)));
                    Ok("Escrito en la consola de la sesión, sin Enter")
                } else {
                    Err("El panel con foco no es un chat: pulsa en uno y prueba otra vez")
                }
            }
            None => Err("No hay ningún panel abierto"),
        };
        if let Some(v) = self.viewer.as_mut() {
            v.say(says.unwrap_or_else(|e| e), says.is_err());
        }
        self.redraw();
    }

    /// Modo Cambios del visor para `session`. Las sesiones de Codex no tienen cambios que leer.
    fn open_changes(&mut self, session: String) {
        if self.sidebar.as_ref().and_then(|sb| sb.session(&session)).is_some_and(|s| s.agent == Agent::Codex) {
            self.show_viewer().show_notice("Solo hay cambios para sesiones de Claude");
            return;
        }
        self.show_viewer().open_changes(session, String::new());
        self.sync_changes_session();
    }

    /// Modo Conversación del visor para `session`: lee el transcript en un hilo y se actualiza solo.
    fn open_conversation(&mut self, session: String) {
        let (title, agent) = match self.sidebar.as_ref() {
            Some(sb) => (sb.title_of(&session).unwrap_or_default().to_string(), sb.session(&session).map(|s| s.agent)),
            None => (String::new(), None),
        };
        let proxy = Mutex::new(self.proxy.clone());
        let view = crate::conversation_view::ConversationView::new(session, title, agent, move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Sessions));
        });
        self.show_viewer().open_conversation(view);
        self.sync_changes_session();
    }

    /// Título y `cwd` de la sesión del modo Cambios, y título y agente de la del modo Conversación, sacados de la
    /// barra lateral. Se llama al abrirlos y con cada lista nueva de sesiones: con `ARUSTY_VISOR_CAMBIOS` y
    /// `ARUSTY_VISOR_CONVERSACION` el visor se abre antes de que la barra conozca la sesión.
    fn sync_changes_session(&mut self) {
        let (Some(v), Some(sb)) = (self.viewer.as_mut(), self.sidebar.as_ref()) else { return };
        if let Some(c) = v.conversation_mut() {
            if let Some(s) = sb.session(c.session()) {
                c.agent = Some(s.agent);
            }
            if let Some(title) = sb.title_of(c.session()) {
                c.title = title.to_string();
            }
        }
        let Some(s) = v.changes_session().and_then(|id| sb.session(id)) else { return };
        v.title = sb.title_of(&s.id).unwrap_or_default().to_string();
        v.session_cwd = s.cwd.clone();
        // Preguntar al margen lee de caché el contexto de la sesión.
        v.review.groups.cost = s.cache.as_ref().and_then(|c| Some(crate::savings::read_cost(c.context, crate::savings::price(&c.model)?)));
    }

    /// Pasa el visor a `mode`: sobre la sesión que ya enseñaba (cambios o conversación) o, sin ella, la del panel con foco.
    fn viewer_mode(&mut self, mode: Mode) {
        let shown = self.viewer.as_ref().and_then(|v| v.changes_session().or(v.conversation_session()));
        let session = shown.map(String::from).or_else(|| self.focused_pane().and_then(|p| p.session_id.clone()));
        match (mode, session) {
            (Mode::Files, session) => {
                let (key, root, session) = self.files_place(session);
                let v = self.show_viewer();
                v.set_place(&key, root, session);
                v.open_files();
            }
            (Mode::Lienzo, _) => {
                self.open_lienzo();
            }
            (Mode::Modules, _) => self.open_module_list(),
            (Mode::Changes, Some(id)) => self.open_changes(id),
            (Mode::Conversation, Some(id)) => self.open_conversation(id),
            (Mode::Changes | Mode::Conversation, None) => self.show_viewer().show_notice("Este panel no tiene una sesión"),
        }
    }

    /// Un atajo o un botón de un modo: lo abre o, si ya se ve, cierra el visor.
    fn toggle_viewer_mode(&mut self, mode: Mode) {
        if self.visor_visible && self.viewer.as_ref().is_some_and(|v| v.mode() == mode) {
            self.viewer_action(ViewerAction::Close);
        } else {
            self.viewer_mode(mode);
        }
    }

    fn viewer_action(&mut self, action: ViewerAction) {
        match action {
            ViewerAction::Close => {
                if let Some(v) = self.viewer.as_mut() {
                    v.end_tour();
                }
                self.visor_visible = false;
                if let Some(v) = self.viewer.as_mut() {
                    v.close();
                }
                // El clic en «×» le dio el foco al visor: sin soltarlo, el teclado no volvería al terminal.
                if let Some(g) = &self.gfx {
                    g.egui.memory_mut(|m| m.surrender_focus(crate::viewer::focus_id()));
                }
            }
            ViewerAction::Mode(mode) => self.viewer_mode(mode),
            ViewerAction::OpenEditor(target) => links::open(target, self.config.editor.clone()),
            ViewerAction::OpenUrl(url) => links::open(links::Target::Url(url), None),
            ViewerAction::OpenFile(path, line) => self.open_viewer(path, line),
            ViewerAction::ShowInFolder(path) => links::show_in_folder(path),
            ViewerAction::OpenFolder(path) => links::open_folder(path),
            ViewerAction::Attach(path) => self.attach_from_viewer(&path),
            ViewerAction::Prefs(value) => self.save_setting("explorador", &value),
            ViewerAction::Views(on) => {
                crate::lienzo_views::switch(on);
                self.save_setting("lienzo_vistas", if on { "si" } else { "no" });
            }
            ViewerAction::OpenChangesAt(tool_use_id) => {
                if let Some(session) = self.viewer.as_ref().and_then(Viewer::conversation_session).map(String::from) {
                    let title = self.sidebar.as_ref().and_then(|sb| sb.title_of(&session)).unwrap_or_default().to_string();
                    self.show_viewer().open_changes_at(session, title, tool_use_id);
                    self.sync_changes_session();
                }
            }
            ViewerAction::AgentMap => {
                if let Some(session) = self.viewer.as_ref().and_then(Viewer::conversation_session).map(String::from) {
                    self.open_agent_map(session);
                }
            }
            ViewerAction::SendReview(text) => self.send_review(&text),
            ViewerAction::Group(question) => self.ask_groups(&question),
            ViewerAction::ToggleFollow => self.toggle_follow(),
            ViewerAction::Modules(pick) => self.on_module_pick(pick),
            ViewerAction::Draft(text) => self.draft_from_lienzo(&text),
            ViewerAction::SendMarks { text, images } => self.send_marks(&text, images),
        }
    }

    /// Manda los comentarios del modo Cambios a la sesión de los cambios: a su chat, como un mensaje; a su consola,
    /// escritos sin Enter (`review::pty_bytes`), para que el usuario los repase y los envíe él. Sin panel, lo dice.
    fn send_review(&mut self, text: &str) {
        let Some(session) = self.viewer.as_ref().and_then(Viewer::changes_session).map(String::from) else { return };
        let id = self.panes.iter().find(|(_, p)| p.session_id.as_deref() == Some(session.as_str())).map(|(id, _)| *id);
        let pane = id.and_then(|id| Some((id, self.panes.get_mut(&id)?)));
        let status = if let Some((id, p)) = pane
            && let Some(chat) = p.chat_mut()
        {
            // Tal cual: parte del texto puede venir de un revisor, y ni `!` ni `/` son órdenes aquí.
            let actions = chat.send_external(text);
            self.chat_actions(id, actions);
            Ok("Enviado al chat de la sesión")
        } else if let Some(t) = id.and_then(|id| self.panes.get(&id)?.term()) {
            t.term.lock().scroll_display(Scroll::Bottom);
            t.write(crate::review::pty_bytes(text, t.mode().contains(TermMode::BRACKETED_PASTE)));
            Ok("Escrito en la consola de la sesión, sin Enter: repásalo y pulsa Enter allí")
        } else {
            Err("Esta sesión no está abierta en ningún panel: ábrela para mandarle los comentarios")
        };
        if let Some(r) = self.viewer.as_mut().map(|v| &mut v.review) {
            match status {
                Ok(msg) => r.sent(msg.to_string()),
                Err(msg) => r.status = Some((msg.to_string(), true)),
            }
        }
    }

    /// Activa o desactiva «Seguir al agente» y lo guarda en `settings.follow_agent`.
    fn toggle_follow(&mut self) {
        self.follow_agent = !self.follow_agent;
        self.save_setting("follow_agent", if self.follow_agent { "1" } else { "0" });
        self.redraw();
    }

    /// Resumen del chat del panel con foco (`chat_summary`); `None` si ese panel no es un chat.
    fn focused_chat_summary(&self) -> Option<String> {
        let pane = self.focused_pane()?;
        let chat = pane.chat()?;
        let context = pane.session_id.as_deref().and_then(|s| self.sidebar.as_ref()?.session(s)?.cache.as_ref()).map(|c| c.context);
        chat_summary(chat.model(), chat.mode(), context)
    }

    /// El puente del móvil corre: el botón «Móvil» de la barra lleva `●`.
    fn phone_running(&self) -> bool {
        self.phone.is_some()
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui, chrome: &crate::skins::Chrome) {
        // «Clásico» y «Terminal»: pestañas como la barra de estado de tmux. «Clásico» sobre la franja del tema y la
        // activa en vídeo inverso; «Terminal» sobre el fondo del tema y la activa en el color de acento.
        // «Retro»: sobre su fondo, en mayúsculas y con la activa en vídeo inverso verde.
        // «Píxel»: cada pestaña, y también `«` y `+`, es una caja de borde grueso; la activa, con el borde claro.
        let terminal = chrome.skin == crate::skins::Skin::Terminal;
        let retro = chrome.skin == crate::skins::Skin::Retro;
        let pixel = chrome.skin.is_pixel();
        let cosmic = chrome.skin == crate::skins::Skin::Cosmic;
        let htop = chrome.skin == crate::skins::Skin::Clasico;
        let classic = htop || terminal || retro;
        let (band_bg, band_fg) = (color(chrome.band_bg), color(chrome.band_fg));
        // Texto de la barra: en «Retro» la franja es el color del vídeo inverso, no el de la barra.
        let bar_fg = if retro || pixel { color(chrome.fg) } else { band_fg };
        // El resumen del chat solo en «Clásico»: el chat de «Retro» lo lleva en su cabecera y el de «Terminal» no lo pide.
        let summary = if classic && !terminal && !retro { self.focused_chat_summary() } else { None };
        let mut select = None;
        let mut close = None;
        let mut new_tab = false;
        let (mut modules, mut files, mut lienzo) = (false, false, false);
        let mut phone = false;
        let mut drag = self.tab_drag;
        let mut moved = None;
        let mut env_choice = None;
        let mut rects = Vec::with_capacity(self.tabs.len());
        // «Píxel»: la caja con volumen va detrás del botón de egui, en el hueco reservado antes de pintarlo.
        let behind = |ui: &egui::Ui, slot, r: &egui::Response, fill, border| {
            let mut c = crate::pixel_art::Canvas::default();
            crate::pixel_art::button(&mut c, r.rect, fill, border, r, true);
            ui.painter().set(slot, c.shape());
        };
        let press = |ui: &mut egui::Ui, b: egui::Button| {
            let slot = ui.painter().add(egui::Shape::Noop);
            let r = ui.add(b);
            if pixel {
                behind(ui, slot, &r, pix::TOOL_BG, pix::tool_border());
            }
            r
        };
        if pixel {
            crate::skins::paint_dots(chrome.skin, ui.ctx(), &ui.painter().with_clip_rect(ui.max_rect().expand(S2)), ui.max_rect().expand2(egui::vec2(S2, S1)));
        }
        ui.horizontal_centered(|ui| {
            if classic || pixel {
                // Las cajas de «Píxel» ya suman su borde al alto del botón: sin relleno vertical caben en la barra.
                ui.spacing_mut().item_spacing.x = if pixel { S1 } else { 0.0 };
                ui.spacing_mut().button_padding = egui::vec2(S2, if pixel { 0.0 } else { S1 });
                let v = ui.visuals_mut();
                v.override_text_color = Some(bar_fg);
                // Sin botones rellenos: «Apariencia» es texto sobre la franja, con el mismo relleno en todos los estados.
                // «Clásico» deja el relleno de `skins::visuals` bajo el ratón, como htop.
                let states = if htop { 1 } else { 4 };
                for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open].into_iter().take(states) {
                    w.weak_bg_fill = Color32::TRANSPARENT;
                    w.bg_fill = Color32::TRANSPARENT;
                    w.bg_stroke = Stroke::NONE;
                }
            }
            // En «Clásico» `«`, `+` y las pestañas llevan el mismo relleno (`button_padding`) y ningún marco.
            let plain = |text: &str| {
                let b = egui::Button::new(text);
                if pixel {
                    b.fill(Color32::TRANSPARENT).stroke(Stroke::new(PIXEL_BORDER, Color32::TRANSPARENT)).corner_radius(0.0)
                } else if htop {
                    b.stroke(Stroke::NONE).corner_radius(0.0)
                } else {
                    b.fill(Color32::TRANSPARENT).stroke(Stroke::NONE).corner_radius(0.0)
                }
            };
            let (icon, tip) = if self.sidebar_visible { ("«", "Ocultar la barra lateral (Ctrl+Shift+B)") } else { ("»", "Mostrar la barra lateral (Ctrl+Shift+B)") };
            if press(ui, plain(icon)).on_hover_text(tip).clicked() {
                self.sidebar_visible = !self.sidebar_visible;
            }
            // Los botones de la derecha van primero y se quedan siempre a la vista; las pestañas usan lo que dejan, en
            // una franja que se desplaza con la rueda si no caben (antes se metían debajo de «Módulos»).
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let slot = ui.painter().add(egui::Shape::Noop);
                let r = self.appearance_menu(ui);
                if pixel {
                    behind(ui, slot, &r, pix::TOOL_BG, pix::tool_border());
                }
                // Siempre a la vista: abre (o cierra) el modo «Módulos» del visor.
                modules = actions::available(Action::Modules) && press(ui, plain("Módulos")).on_hover_text("Módulos y recetas").clicked();
                // En una ventana estrecha solo quedan en la paleta, en sus atajos y en la cabecera del visor.
                if ui.available_width() > 620.0 {
                    lienzo = press(ui, plain("Lienzo")).on_hover_text("La web que estáis haciendo, para verla y señalar (Ctrl+Shift+L)").clicked();
                    files = press(ui, plain("Ficheros")).on_hover_text("Las carpetas de la sesión (Ctrl+Shift+X)").clicked();
                }
                // El puente del móvil: arrancarlo o, si ya corre (punto verde), ver su tarjeta con la URL y el QR. El punto se
                // pinta: las fuentes de egui no tienen `●`.
                if actions::available(Action::PhoneBridge) {
                    let running = self.phone_running();
                    let tip = if running { "Puente del móvil en marcha: ver la URL y el QR" } else { "Arrancar el puente del móvil" };
                    let r = press(ui, plain(if running { "Móvil   " } else { "Móvil" })).on_hover_text(tip);
                    if running {
                        let text = ui.painter().layout_no_wrap("Móvil".into(), egui::TextStyle::Button.resolve(ui.style()), bar_fg).size().x;
                        let left = r.rect.left() + ui.spacing().button_padding.x + if pixel { PIXEL_BORDER } else { 0.0 };
                        let at = egui::pos2(left + text + S1 + S2 / 2.0, r.rect.center().y);
                        ui.painter().circle_filled(at, S2 / 2.0, self.palette.ok);
                    }
                    phone = r.clicked();
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let plus = ui.painter().layout_no_wrap("+".into(), egui::TextStyle::Button.resolve(ui.style()), bar_fg).size().x;
                    let plus = plus + 2.0 * (ui.spacing().button_padding.x + PIXEL_BORDER) + ui.spacing().item_spacing.x;
                    ui.style_mut().always_scroll_the_only_direction = true;
                    let mut scrolled = None;
                    egui::ScrollArea::horizontal()
                        .id_salt("pestañas")
                        .max_width((ui.available_width() - plus).max(0.0))
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        // Solo la rueda: arrastrar una pestaña la mueve, no desplaza la franja.
                        .scroll_source(egui::scroll_area::ScrollSource::MOUSE_WHEEL)
                        .show(ui, |ui| {
                            ui.horizontal_centered(|ui| {
                        for (i, tab) in self.tabs.iter().enumerate() {
                            let dot_id = egui::IdSalt::new("punto");
                            // Tras el título, el entorno con el que arrancó cada panel de la pestaña («PROD»), con el estilo de la skin.
                            let tags = self.tab_tags(tab);
                            let expired = self.tags_expired(ui.ctx(), &tags);
                            let atoms = |text: egui::RichText| {
                                let mut a = egui::Atoms::new((egui::Atom::custom(dot_id, egui::vec2(S2, S2)), text));
                                if !tags.is_empty() {
                                    a.push_right(crate::skins::env_job(chrome, &tags, expired, SMALL));
                                }
                                a
                            };
                            let (r, fg) = if pixel {
                                let (bg, border, fg) = if i == self.active {
                                    (if cosmic { pix::PIN_BG } else { color(chrome.focus_bg) }, pix::USER_BORDER, color(chrome.fg))
                                } else {
                                    (if cosmic { pix::INK } else { pix::TOOL_BG }, pix::tool_border(), color(chrome.weak))
                                };
                                let slot = ui.painter().add(egui::Shape::Noop);
                                let text = egui::RichText::new(cut(&self.tab_title(tab), 28)).monospace().size(TEXT).color(fg);
                                let button = egui::Button::new(atoms(text)).sense(egui::Sense::click_and_drag());
                                let r = button.fill(Color32::TRANSPARENT).stroke(Stroke::new(PIXEL_BORDER, Color32::TRANSPARENT)).corner_radius(0.0).atom_ui(ui);
                                behind(ui, slot, &r.response, bg, border);
                                (r, fg)
                            } else {
                                // Texto monoespaciado sin marco; la activa, en vídeo inverso.
                                let active = i == self.active;
                                let (bg, fg) = match (active, terminal, retro) {
                                    (true, true, _) => (Color32::TRANSPARENT, color(chrome.accent)),
                                    (true, _, true) => (band_bg, band_fg),
                                    (true, ..) => (band_fg, band_bg),
                                    (false, ..) => (Color32::TRANSPARENT, bar_fg),
                                };
                                let label = tmux_label(i, &self.tab_title(tab), active);
                                let label = if retro { label.to_uppercase() } else { label };
                                let text = egui::RichText::new(label).monospace().size(TEXT).color(fg);
                                let button = egui::Button::new(atoms(text)).sense(egui::Sense::click_and_drag());
                                // En «Clásico», la pestaña inactiva lleva el relleno de `skins::visuals` bajo el ratón.
                                let button = if htop && !active { button } else { button.fill(bg) };
                                let button = button.stroke(Stroke::NONE).corner_radius(0.0);
                                (button.atom_ui(ui), fg)
                            };
                            // Punto de estado de todos los paneles de la pestaña, dentro de ella a la izquierda del texto.
                            if let (Some(dot), Some(rect)) = (self.tab_dot(tab), r.rect(dot_id)) {
                                let c = match dot {
                                    crate::live::TabDot::Waiting => self.palette.wait,
                                    crate::live::TabDot::Running(a) => {
                                        ui.ctx().request_repaint_after(Duration::from_millis(500));
                                        self.palette.agent(a).gamma_multiply(themes::pulse(ui.input(|i| i.time)))
                                    }
                                };
                                if pixel {
                                    // Un cuadrado de la rejilla, con borde oscuro.
                                    let mut art = crate::pixel_art::Canvas::default();
                                    let at = rect.center().round() - Vec2::splat(S1);
                                    art.rect(at.x, at.y, S2, S2, pix::OUTLINE);
                                    art.rect(at.x + 2.0, at.y + 2.0, S1, S1, c);
                                    art.paint(ui.painter());
                                } else {
                                    ui.painter().circle_filled(rect.center(), S2 / 2.0, c);
                                }
                                // Sobre el fondo de la pestaña activa el punto apenas se ve (1,02 a 1,16:1): lleva un borde del texto.
                                if i == self.active && !pixel {
                                    ui.painter().circle_stroke(rect.center(), S2 / 2.0, egui::Stroke::new(LINE, fg));
                                }
                                // «Sin ver»: un anillo alrededor del punto, en el color de espera; en «Píxel», un cuadrado, como sus cajas.
                                if self.tab_unseen(tab) {
                                    let ring = egui::Stroke::new(LINE, self.palette.wait);
                                    if pixel {
                                        ui.painter().rect_stroke(rect.expand(S1 / 2.0), 0.0, ring, egui::StrokeKind::Outside);
                                    } else {
                                        ui.painter().circle_stroke(rect.center(), UNSEEN_RING, ring);
                                    }
                                }
                            }
                            let r = r.response;
                            // Clic derecho: el entorno de los paneles nuevos de la pestaña (`app_envs.rs`). Escondido en Windows.
                            if actions::envs_available() {
                                if r.secondary_clicked() {
                                    self.nudge_envs();
                                }
                                r.context_menu(|ui| {
                                    if let Some(c) = self.tab_env_menu(ui, i, chrome) {
                                        env_choice = Some(c);
                                    }
                                });
                            }
                            rects.push(r.rect);
                // La pestaña activa entra en la franja cuando cambia (atajo, clic, pestaña nueva) y, una vez a la vista,
                // la franja la deja: así la rueda puede llevarla a otra parte.
                if i == self.active && self.tab_scrolled != Some(i) {
                    if ui.clip_rect().contains_rect(r.rect) {
                        scrolled = Some(i);
                    } else {
                        r.scroll_to_me(None);
                        ui.ctx().request_repaint();
                    }
                }
                            if r.clicked() {
                                select = Some(i);
                            }
                            if r.middle_clicked() {
                                close = Some(i);
                            }
                            if r.dragged() {
                                drag = Some(i);
                            }
                            if r.drag_stopped() {
                                moved = Some(i);
                            }
                            if drag.is_none() {
                                r.on_hover_ui(|ui| {
                                    for id in tab.panes() {
                                        if let (Some(p), Some(u)) = (self.panes.get(&id), self.resources.get(&id)) {
                                            ui.label(format!("{}: {}", p.label, crate::resources::format(u)));
                                        }
                                    }
                                    self.tags_tooltip(ui, &tags);
                                    ui.label(if actions::envs_available() { "Clic central: cerrar · clic derecho: entorno" } else { "Clic central: cerrar" });
                                });
                            }
                        }
                        // Arrastre: el destino es la pestaña cuyo centro queda más cerca del puntero en x.
                        if let (Some(from), Some(p)) = (drag, ui.input(|i| i.pointer.latest_pos())) {
                            let to = (0..rects.len()).min_by(|&a, &b| {
                                (rects[a].center().x - p.x).abs().total_cmp(&(rects[b].center().x - p.x).abs())
                            });
                            if let Some(to) = to {
                                if moved.is_some() {
                                    moved = Some(to);
                                } else {
                                    // La pestaña cae en el borde del destino por el que llegó: izquierdo si viene de la derecha, derecho si no.
                                    let r = rects[to];
                                    let x = if to < from { r.left() } else { r.right() };
                                    let w = S1 / 2.0;
                                    let line = egui::Rect::from_min_max(egui::pos2(x - w / 2.0, r.top()), egui::pos2(x + w / 2.0, r.bottom()));
                                    ui.painter().rect_filled(line, 0.0, if pixel { pix::USER_BORDER } else { bar_fg });
                                }
                            }
                        }
                            });
                        });
                    if scrolled.is_some() {
                        self.tab_scrolled = scrolled;
                    }
                    new_tab = press(ui, plain("+")).on_hover_text("Ctrl+Shift+T").clicked();
                    // Solo si cabe en lo que dejan las pestañas: si no, se pintaría encima de ellas.
                    if let Some(text) = &summary {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let galley = ui.painter().layout_no_wrap(text.clone(), egui::FontId::monospace(TEXT), bar_fg);
                            if galley.size().x + S2 <= ui.available_width() {
                                ui.add_space(S2);
                                ui.label(egui::RichText::new(text).monospace().size(TEXT).color(bar_fg));
                            }
                        });
                    }
                });
            });
        });
        // Sin `moved` el arrastre sigue; con `moved` (al soltar) `moved` ya trae el destino.
        self.tab_drag = if moved.is_some() { None } else { drag };
        if let (Some(from), Some(to)) = (drag, moved) {
            self.active = layout::move_tab(&mut self.tabs, self.active, from, to);
            self.redraw();
        } else if let Some(i) = select {
            self.active = i;
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
        if files {
            self.run_action(Action::Files);
        }
        if lienzo {
            self.run_action(Action::Lienzo);
        }
        if modules {
            self.run_action(Action::Modules);
        }
        if phone {
            self.run_action(Action::PhoneBridge);
        }
        if new_tab {
            let cwd = self.focused_cwd();
            self.open_tab(&cwd, &[]);
        }
        if let Some(c) = env_choice {
            self.run_env_choice(c);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        pix::set_skin(self.chat_skin);
        // La sesión del panel con foco, con la ventana activa, ya está a la vista: deja de estar «sin ver».
        let seen = self.focused_pane().and_then(|p| p.session_id.as_deref()).filter(|s| self.focused && self.live.is_unseen(s)).map(String::from);
        if let Some(s) = seen {
            self.live.seen(&s);
        }
        let bg = color(self.config.theme.background);
        let chrome = crate::skins::chrome(self.chat_skin, &self.config.theme, &self.palette);
        if self.sidebar_visible {
            let open: Vec<String> =
                layout::pane_order(&self.tabs, self.active).iter().filter_map(|id| self.panes.get(id)?.session_id.clone()).collect();
            let focused = self.focused_pane().and_then(|p| p.session_id.clone());
            let mut action = None;
            // Todas las skins pintan de borde a borde y su propio fondo: la barra no lleva margen lateral.
            let fill = color(chrome.side_bg);
            let margin = egui::Margin::symmetric(0, S1 as i8);
            let t = Instant::now();
            // La cuenta de cada panel, para la fila de una sesión parada por el límite o por `/login`.
            let accounts = self.panes.values().filter_map(|p| Some((p.session_id.clone()?, p.account_number?))).collect();
            // El entorno con que arrancó el panel de cada sesión, para la etiqueta de su fila.
            let envs = self.panes.values().filter_map(|p| Some((p.session_id.clone()?, p.env.as_ref()?.tag()))).collect();
            if let Some(sb) = self.sidebar.as_mut() {
                sb.set_tasks(self.tasks.rows(), self.tasks.groups());
                sb.set_pane_accounts(accounts);
                sb.set_pane_envs(envs);
                egui::Panel::left("sesiones")
                    .resizable(true)
                    .default_size(*SIDEBAR_START_W)
                    .size_range(SIDEBAR_MIN_W..=SIDEBAR_MAX_W)
                    .frame(egui::Frame::NONE.fill(fill).inner_margin(margin))
                    .show(ui, |ui| action = sb.ui(ui, &open, focused.as_deref(), &self.live, &self.palette, &chrome));
            }
            self.stage_ms[0] = crate::profile::ms(t);
            if let Some(a) = action {
                self.sidebar_action(a);
            }
        }
        self.feed_lienzo();
        if self.visor_visible {
            let cwd = self.focused_cwd();
            let width = ui.ctx().content_rect().width();
            let look = crate::skins::look(self.chat_skin, &self.config.theme, &self.palette);
            let fill = crate::viewer::rgb(look.bg);
            let session = self.focused_pane().and_then(|p| p.session_id.clone());
            let mut action = None;
            if let Some(v) = self.viewer.as_mut() {
                v.poll();
                v.cwd = cwd;
                v.follow = self.follow_agent;
                v.session_focus = session;
                v.review.look = Some(look);
                v.skin = self.chat_skin;
                egui::Panel::right("visor")
                    .resizable(true)
                    .default_size(0.45 * width)
                    .min_size(VIEWER_MIN_W)
                    // La pinta el visor (`viewer_kit::dress`): la de egui sale del tema, y una clara no pega con una skin oscura.
                    .show_separator_line(false)
                    .frame(egui::Frame::NONE.fill(fill).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8)))
                    .show(ui, |ui| action = v.ui(ui, &self.config.theme, &self.palette, self.font_pt));
            }
            if let Some(a) = action {
                self.viewer_action(a);
            }
        }
        // Después de la barra lateral y del visor: así las pestañas solo ocupan el ancho de los paneles y
        // la barra lateral y el visor llegan hasta arriba.
        let tabs_fill = match chrome.skin {
            crate::skins::Skin::Clasico | crate::skins::Skin::Terminal => color(chrome.band_bg),
            crate::skins::Skin::Retro | crate::skins::Skin::Pixel | crate::skins::Skin::PixelNew | crate::skins::Skin::Cosmic => color(chrome.side_bg),
        };
        egui::Panel::top("pestanas")
            .exact_size(TAB_BAR_H)
            .frame(egui::Frame::NONE.fill(tabs_fill).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8)))
            .show(ui, |ui| self.tab_bar(ui, &chrome));
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| {
            let area = ui.max_rect();
            self.term_area = area;
            let t = Instant::now();
            self.paint_tab(ui, area, &chrome);
            self.stage_ms[1] = crate::profile::ms(t);
        });
        let t = Instant::now();
        if let Some(map) = self.agent_map.as_mut() {
            // Con `ARUSTY_AGENT_MAP` la ventana se abre antes de que la barra lateral conozca los títulos.
            if map.title.is_empty()
                && let Some(title) = self.sidebar.as_ref().and_then(|sb| sb.title_of(&map.session))
            {
                map.title = title.to_string();
            }
            if !map.show(ui.ctx(), &self.config.theme, &self.palette) {
                self.agent_map = None;
            }
        }
        self.stage_ms[2] = crate::profile::ms(t);
        if let Some(st) = self.stats.as_mut()
            && (!st.show(ui.ctx(), &self.config.theme, &self.palette, self.chat_skin) || self.stats_close.is_some_and(|t| Instant::now() >= t))
        {
            self.stats = None;
        }
        self.inventory_ui(ui.ctx());
        self.search_bar(ui.ctx());
        self.proposal_bar(ui.ctx());
        self.proposal_area(ui.ctx());
        self.phone_card_ui(ui.ctx());
        self.phone_login_ui(ui.ctx());
        self.palette_bar(ui.ctx());
        self.env_notice_bar(ui.ctx());
        self.quick_copy_bar(ui.ctx());
        if self.tasks.visible() {
            self.sync_task_vars();
            let accounts = self.sidebar.as_ref().map(Sidebar::accounts).unwrap_or_default();
            let events = self.tasks.ui(ui.ctx(), &self.config.theme, &self.palette, self.chat_skin, &accounts);
            self.task_events(events);
        }
        self.confirm_switch_modal(ui.ctx());
        self.confirm_continue_modal(ui.ctx());
    }

    /// «Seguir con la cuenta»: reabre la sesión `s` con la cuenta `account` y, con `send`, le envía «continúa». Con
    /// panel, relanza su agente en ese panel y en el mismo modo; sin panel, la abre como «Abrir con la cuenta».
    fn continue_with(&mut self, s: &Session, account: u32, send: bool) {
        let pane = self.panes.iter().find(|(_, p)| p.session_id.as_deref() == Some(s.id.as_str())).map(|(id, _)| *id);
        if let Some(id) = pane {
            self.tag_account(Some(id), Some(account));
            if send {
                self.continue_after.insert(id);
            }
            self.focus_session(&s.id);
            let agent = self.panes.get(&id).and_then(Pane::chat).map_or(Agent::Claude, ChatPane::agent);
            return self.switch_pane(id, agent, true);
        }
        self.open_session(s, false, Some(account));
        let opened = self.panes.iter().find(|(_, p)| p.session_id.as_deref() == Some(s.id.as_str())).map(|(id, _)| *id);
        if send && let Some(id) = opened {
            let actions = self.panes.get_mut(&id).and_then(Pane::chat_mut).map(|c| c.send_text(CONTINUE)).unwrap_or_default();
            self.chat_actions(id, actions);
        }
    }

    /// Pregunta si enviar «continúa» al seguir una sesión con otra cuenta. Enter o `Esc` no envían nada: `Esc` cancela.
    fn confirm_continue_modal(&mut self, ctx: &egui::Context) {
        let Some((s, account)) = self.confirm_continue.clone() else { return };
        let name = self.sidebar.as_ref().and_then(|sb| sb.account_short(account)).unwrap_or_default();
        let title = self.sidebar.as_ref().and_then(|sb| sb.title_of(&s.id)).unwrap_or(&s.title).to_string();
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("seguir-con-cuenta")).show(ctx, |ui| {
            ui.label(format!("Reabrir «{title}» con la cuenta {account} ({name})."));
            ui.label(format!("¿Envío «{CONTINUE}» para que siga donde lo dejó?"));
            ui.add_space(S2);
            ui.horizontal(|ui| {
                if ui.button(format!("Abrir y enviar «{CONTINUE}»")).clicked() {
                    answer = Some(Some(true));
                }
                if ui.button("Solo abrir").clicked() {
                    answer = Some(Some(false));
                }
                if ui.button("Cancelar").clicked() {
                    answer = Some(None);
                }
            });
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(None);
        }
        if let Some(send) = answer {
            self.confirm_continue = None;
            if let Some(send) = send {
                self.continue_with(&s, account, send);
            }
        }
    }

    /// Pregunta antes de cambiar entre chat y consola un panel cuyo Claude trabaja.
    fn confirm_switch_modal(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_switch else { return };
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("cambiar-chat-consola")).show(ctx, |ui| {
            ui.label("Claude está trabajando. Cambiar entre chat y consola corta el turno en curso.");
            ui.add_space(S2);
            ui.horizontal(|ui| {
                if ui.button("Cambiar").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancelar").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        if let Some(yes) = answer {
            self.confirm_switch = None;
            if yes {
                self.toggle_chat(id, true);
            }
        }
    }

    /// Abre la paleta de órdenes o, si está abierta, la cierra.
    fn toggle_palette(&mut self) {
        if self.palette_open.is_some() {
            self.palette_open = None;
            if let Some(g) = self.gfx.as_ref() {
                g.egui.memory_mut(|m| m.surrender_focus(palette_id()));
            }
        } else {
            self.palette_open = Some((String::new(), 0));
            self.load_modules();
            self.load_recipes();
            self.nudge_envs();
        }
    }

    /// Lee la lista de módulos en un hilo (el hilo principal no hace E/S) y pide redibujar al acabar.
    fn load_modules(&self) {
        let (modules, proxy) = (self.modules.clone(), Mutex::new(self.proxy.clone()));
        std::thread::spawn(move || {
            let list = crate::modules::list(&crate::modules::dir());
            if let Ok(mut m) = modules.lock() {
                *m = list;
            }
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Module(0)));
        });
    }

    /// Modo Módulos del visor: la lista de módulos y recetas, leída en un hilo (`module_list.rs`).
    fn open_module_list(&mut self) {
        let proxy = Mutex::new(self.proxy.clone());
        let list = crate::module_list::ModuleList::new(move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Sessions));
        });
        let v = self.show_viewer();
        v.close();
        v.modules = Some(list);
    }

    /// Un clic en la lista de módulos: abre el módulo o la receta en una pestaña nueva (o les da el foco si ya están abiertos), o su carpeta.
    fn on_module_pick(&mut self, pick: crate::module_list::Pick) {
        use crate::module_list::Pick;
        match pick {
            Pick::Module(path) => self.open_module(&path),
            Pick::Recipe(path) => self.open_recipe(&path),
            // La carpeta se crea si no existe (sin ella no hay nada que abrir); en un hilo: el principal no hace E/S.
            Pick::Folder(dir) => {
                std::thread::spawn(move || {
                    let _ = std::fs::create_dir_all(&dir);
                    links::open_folder(dir);
                });
            }
        }
    }

    /// Añade una pestaña con el panel `id`, le copia el entorno de la pestaña activa (el mismo que lleva el panel)
    /// y la activa.
    pub(super) fn push_tab_like_active(&mut self, id: PaneId) {
        let mut tab = Tab::new(id);
        tab.env = self.tabs.get(self.active).and_then(|t| t.env.clone());
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
    }

    /// Abre el módulo de `path` en una pestaña nueva. Si ya está abierto en un panel, le da el foco: cada clic en la
    /// lista no abre otra pestaña.
    fn open_module(&mut self, path: &Path) {
        if self.focus_pane_where(|p| p.module().is_some_and(|m| m.path() == path)) {
            return;
        }
        let cwd = self.focused_cwd();
        let env = self.tab_env(self.active);
        let id = self.new_module_pane(path, &cwd, env);
        self.push_tab_like_active(id);
        self.redraw();
    }

    /// Crea el panel del módulo de `path`, fuera de las pestañas: lo coloca quien lo llama.
    /// `env`: entorno del panel; lo llevan su `leer` y sus botones.
    fn new_module_pane(&mut self, path: &Path, cwd: &Path, env: Option<crate::envs::Env>) -> PaneId {
        let id = self.next_id;
        self.next_id += 1;
        let proxy = Arc::new(Mutex::new(self.proxy.clone()));
        let vars = env.as_ref().map(crate::envs::Env::process_vars).unwrap_or_default();
        let module = crate::module_view::ModulePane::with_env(path.to_path_buf(), vars, move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Module(id)));
        });
        let mut pane = Pane::from_module(module, cwd);
        pane.env = env;
        self.panes.insert(id, pane);
        id
    }

    /// Paleta de órdenes: campo de texto y, debajo, las acciones que lo cumplen con su atajo.
    fn palette_bar(&mut self, ctx: &egui::Context) {
        if self.palette_open.is_none() {
            return;
        }
        // «Bifurcar» solo sale con una sesión de Claude en el panel con foco.
        let fork = self.focused_claude_session().is_some();
        // «Compactar la sesión…» solo sale con un chat de Claude en el panel con foco.
        let compact = self.focused_claude_chat();
        let (envs, active, tab_env) = (self.envs().clone(), self.active, self.tabs.get(self.active).and_then(|t| t.env.clone()));
        // Las etiquetas de las reglas dicen su estado: la línea del primer error y si están en pausa.
        let edit_rules = match crate::rules::error_line(&self.rule_errors) {
            Some(n) => format!("Editar reglas (error en la línea {n})"),
            None => "Editar reglas".to_string(),
        };
        let toggle_rules = if self.limiter.paused() { "Reanudar reglas" } else { "Pausar reglas" };
        let phone = if self.phone.is_some() { "Puente del móvil: ver la URL o parar" } else { "Puente del móvil: arrancar" };
        let Some((query, sel)) = self.palette_open.as_mut() else { return };
        let id = palette_id();
        // Las flechas y Enter se consumen antes del campo: así no mueven su cursor.
        let (down, up, enter) = ctx.input_mut(|i| {
            let none = egui::Modifiers::NONE;
            (i.consume_key(none, egui::Key::ArrowDown), i.consume_key(none, egui::Key::ArrowUp), i.consume_key(none, egui::Key::Enter))
        });
        // Acciones, módulos y entornos: etiqueta, atajo y lo que se ejecuta.
        let modules = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        let recipes = self.recipes.lock().unwrap_or_else(|e| e.into_inner());
        let env_entries = |q: &str| app_envs::env_palette(&envs, active, tab_env.as_deref(), q).into_iter().map(|(l, c, e)| (l, c, PaletteChoice::Env(e)));
        let list = |q: &str| -> Vec<(String, String, PaletteChoice)> {
            let label = |e: &actions::Entry| match e.action {
                Action::EditRules => edit_rules.clone(),
                Action::ToggleRules => toggle_rules.to_string(),
                Action::PhoneBridge => phone.to_string(),
                _ => e.label.to_string(),
            };
            let acts = actions::filter(q).into_iter().filter(|e| e.action != Action::Fork || fork).filter(|e| !matches!(e.action, Action::Compact | Action::Mission) || compact).map(|e| (label(e), e.chords.first().map(actions::chord_text).unwrap_or_default(), PaletteChoice::Action(e.action)));
            let mods = crate::modules::filter(&modules, q).into_iter().map(|(n, p)| (format!("Módulo: {n}"), String::new(), PaletteChoice::Module(p.clone())));
            // Módulos, recetas y entornos van escondidos en Windows con su acción (`actions`).
            let (show_modules, show_envs) = (actions::available(Action::Modules), actions::envs_available());
            let mods = mods.filter(|_| show_modules);
            let recipes = Self::recipe_palette(&recipes, q).into_iter().filter(|_| show_modules);
            acts.chain(mods).chain(recipes).chain(env_entries(q).filter(|_| show_envs)).collect()
        };
        let mut entries = list(query);
        if down {
            *sel += 1;
        }
        if up {
            *sel = sel.saturating_sub(1);
        }
        *sel = (*sel).min(entries.len().saturating_sub(1));
        let moved = down || up;
        let mut chosen = None;
        let pal = &self.palette;
        // Un clic fuera de la paleta la cierra (el clic sigue su camino). Se decide con el rectángulo del frame
        // anterior y antes de pintar: así el campo no recupera el foco que ese clic le dio a otro widget.
        let area_id = egui::Id::unique("paleta-ventana");
        let outside = ctx.input(|i| i.pointer.any_pressed())
            && ctx.pointer_interact_pos().zip(ctx.memory(|m| m.area_rect(area_id))).is_some_and(|(p, r)| !r.contains(p));
        egui::Area::new(area_id)
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(Pos2::new(self.term_area.center().x, self.term_area.min.y + S3))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(pal.bar_bg)
                    .stroke(Stroke::new(LINE, pal.border))
                    .corner_radius(RADIUS)
                    .inner_margin(egui::Margin::same(S1 as i8))
                    .show(ui, |ui| {
                        ui.set_width(PALETTE_W);
                        let edit = ui.add(
                            egui::TextEdit::singleline(query).id(id).hint_text("Buscar una orden").desired_width(f32::INFINITY),
                        );
                        if !outside {
                            edit.request_focus();
                        }
                        if edit.changed() {
                            entries = list(query);
                            *sel = 0;
                        }
                        // Enter elige de la lista filtrada con el texto de este frame, no con la del anterior.
                        if enter {
                            chosen = entries.get(*sel).map(|e| e.2.clone());
                        }
                        let row_h = TEXT + 2.0 * S1;
                        egui::ScrollArea::vertical().max_height(row_h * 10.0).auto_shrink([false, true]).show(ui, |ui| {
                            for (i, (label, chord, choice)) in entries.iter().enumerate() {
                                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), egui::Sense::click());
                                if i == *sel {
                                    ui.painter().rect_filled(rect, RADIUS, ui.visuals().selection.bg_fill);
                                    if moved {
                                        ui.scroll_to_rect(rect, None);
                                    }
                                }
                                let font = egui::FontId::proportional(TEXT);
                                ui.painter().text(rect.left_center() + Vec2::new(S2, 0.0), egui::Align2::LEFT_CENTER, label, font.clone(), ui.visuals().text_color());
                                ui.painter().text(rect.right_center() - Vec2::new(S2, 0.0), egui::Align2::RIGHT_CENTER, chord, font, pal.weak);
                                if resp.clicked() {
                                    chosen = Some(choice.clone());
                                }
                            }
                        });
                    });
            });
        drop(modules);
        drop(recipes);
        if chosen.is_some() || outside {
            self.palette_run = chosen;
            self.palette_open = None;
            // Con un clic fuera, el foco puede ser ya de otro widget: solo se suelta si sigue en la paleta.
            if ctx.memory(|m| m.has_focus(id)) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
        }
    }

    fn paint_tab(&mut self, ui: &mut egui::Ui, area: Rect, chrome: &crate::skins::Chrome) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let focus = tab.focus;
        let rects = tab.rects(layout::Rect { x: area.min.x, y: area.min.y, w: area.width(), h: area.height() });
        let (cw, ch) = self.cell_pt();
        let ppp = ui.ctx().pixels_per_point();
        self.link_hover = None;
        self.pane_rects = rects.iter().map(|(id, r)| (*id, Rect::from_min_size(Pos2::new(r.x, r.y), Vec2::new(r.w, r.h)))).collect();
        let mut chat_actions = vec![];
        let mut closed = vec![];
        for (id, r) in &rects {
            let outer = Rect::from_min_size(Pos2::new(r.x, r.y), Vec2::new(r.w, r.h));
            let rect = outer.shrink(PANE_PAD);
            let size = layout::cells(layout_rect(rect), cw, ch);
            if let Some(pane) = self.panes.get_mut(id)
                && let Body::Chat(chat) = &mut pane.body
            {
                let (theme, pal) = (&self.config.theme, &self.palette);
                let cache = pane.session_id.as_deref().and_then(|s| self.sidebar.as_ref()?.session(s)?.cache.as_ref());
                let (context, model) = (cache.map(|c| c.context), cache.map_or("", |c| c.model.as_str()));
                let now = SystemTime::now();
                let warm = cache.is_some_and(|c| c.remaining(now).is_some());
                let base_key = app_savings::base_key(pane.session_cwd.as_deref().unwrap_or(&pane.cwd), pane.account_number);
                let base_session = self.bases.get(&base_key).and_then(|b| self.sidebar.as_ref()?.session(b));
                let base = base_session
                    .filter(|b| pane.session_id.as_deref() != Some(b.id.as_str()))
                    .and_then(|s| Some((s.id.as_str(), app_savings::base_context(s.cache.as_ref()?, model, now)?)));
                let base_new = base_session.map(|s| crate::context_view::BaseNew {
                    title: self.sidebar.as_ref().and_then(|sb| sb.title_of(&s.id)).unwrap_or(&s.id),
                    live: s.cache.as_ref().is_some_and(|c| c.remaining(now).is_some()),
                    auto: self.bases_auto.contains(&base_key),
                });
                let copied = self.quick_copied.is_some_and(|t| t.elapsed() < COPIED_FOR);
                // El mensaje propuesto a este panel cuenta su medio segundo desde que se pinta por primera vez.
                let count = self.proposals.count_for(Some(*id));
                let proposal = self.proposals.first_for(Some(*id)).map(|p| {
                    p.shown_at.get_or_insert_with(Instant::now);
                    (&*p, count)
                });
                let info = crate::chat_view::ChatInfo { account: pane.account.as_deref(), context, copied, proposal, base, warm, model, base_new };
                let look = crate::skins::look(self.chat_skin, theme, pal);
                let actions = ui.scope_builder(egui::UiBuilder::new().id_salt(("chat", *id)).max_rect(outer), |ui| chat.ui(ui, *id, theme, &look, *id == focus, &info)).inner;
                chat_actions.push((*id, actions));
                self.pane_frame(ui, outer, area, *id != focus && rects.len() > 1);
                continue;
            }
            if let Some(m) = self.panes.get_mut(id).and_then(Pane::module_mut) {
                let look = crate::skins::look(self.chat_skin, &self.config.theme, &self.palette);
                ui.scope_builder(egui::UiBuilder::new().id_salt(("modulo", *id)).max_rect(outer), |ui| m.ui(ui, &look, chrome, *id == focus));
                if std::mem::take(&mut m.close) {
                    closed.push(*id);
                }
                self.pane_frame(ui, outer, area, *id != focus && rects.len() > 1);
                continue;
            }
            if let Some(r) = self.panes.get_mut(id).and_then(Pane::recipe_mut) {
                let look = crate::skins::look(self.chat_skin, &self.config.theme, &self.palette);
                ui.scope_builder(egui::UiBuilder::new().id_salt(("receta", *id)).max_rect(outer), |ui| r.ui(ui, &self.config.theme, &look, chrome, *id == focus));
                if std::mem::take(&mut r.close) {
                    closed.push(*id);
                }
                self.pane_frame(ui, outer, area, *id != focus && rects.len() > 1);
                continue;
            }
            let Some(pane) = self.panes.get(id).and_then(Pane::term) else {
                ui.painter_at(rect).text(rect.min, egui::Align2::LEFT_TOP, "Cambiando…", egui::FontId::proportional(themes::scale::TEXT), self.palette.weak);
                self.pane_frame(ui, outer, area, rects.len() > 1 && *id != focus);
                continue;
            };
            if self.sizes.get(id) != Some(&size) {
                pane.resize(size.0, size.1, (cw * ppp, ch * ppp));
                self.sizes.insert(*id, size);
            }
            let snap = Arc::new(grid::snapshot(&pane.term.lock(), &self.config.theme));
            let painter = ui.painter_at(rect);
            // Solo con la barra abierta: coincidencias de las filas visibles de este panel.
            let hits = self.search.as_mut().filter(|s| s.pane == *id).map(|s| s.visible(&pane.term.lock()));
            self.paint_cells(&painter, rect, &snap, (cw, ch));
            self.paint_exits(&ui.painter_at(outer), rect, &snap, ch);
            if let Some((all, current)) = &hits {
                self.paint_hits(&painter, rect, all, *current, (cw, ch));
            }
            painter.add(egui_wgpu::Callback::new_paint_callback(
                rect,
                TermCallback {
                    pane: *id,
                    snapshot: snap.clone(),
                    origin_px: (rect.min.x * ppp, rect.min.y * ppp),
                    size_px: (rect.width() * ppp, rect.height() * ppp),
                },
            ));
            // Con el teclado en un widget de egui (visor, buscador), el cursor del panel sale hueco.
            let keyboard = *id == focus && self.focused && !ui.ctx().egui_wants_keyboard_input();
            self.paint_cursor(&painter, rect, &snap, (cw, ch), keyboard);
            if let Some(q) = self.quick_select.as_ref().filter(|q| q.pane == *id) {
                self.paint_quick_select(&painter, rect, q, (cw, ch));
            }
            self.update_link_hover(*id, rect, &snap);
            if let Some((_, row, link)) = self.link_hover.as_ref().filter(|h| h.0 == *id) {
                let x = |col: u16| rect.min.x + col as f32 * cw;
                let y = rect.min.y + (*row as f32 + 1.0) * ch - LINE;
                painter.hline(x(link.first)..=x(link.last + 1), y, Stroke::new(LINE, color(self.config.theme.cursor)));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            self.pane_frame(ui, outer, area, rects.len() > 1 && *id != focus);
        }
        for (id, actions) in chat_actions {
            self.chat_actions(id, actions);
        }
        // La «×» de un módulo o una receta: como `Ctrl+Shift+W` sobre ese panel.
        for id in closed {
            self.panes.remove(&id);
            self.forget_pane(id);
        }
    }

    /// Velo sobre un panel sin foco (`dim_unfocused`) y separador de 1 px en su borde derecho e inferior, salvo en el
    /// borde de la zona de paneles.
    fn pane_frame(&self, ui: &egui::Ui, outer: Rect, area: Rect, dim: bool) {
        let painter = ui.painter_at(outer);
        if let Some(veil) = themes::veil(self.config.theme.background, self.config.dim_unfocused).filter(|_| dim) {
            painter.rect_filled(outer, 0.0, veil);
        }
        let separator = Stroke::new(LINE, self.palette.border);
        if outer.max.x < area.max.x - 0.5 {
            painter.vline(outer.max.x - 0.5, outer.y_range(), separator);
        }
        if outer.max.y < area.max.y - 0.5 {
            painter.hline(outer.x_range(), outer.max.y - 0.5, separator);
        }
    }

    /// Fondos de celda, selección y subrayados. El texto va encima, con glyphon.
    fn paint_cells(&self, painter: &egui::Painter, rect: Rect, snap: &Snapshot, (cw, ch): (f32, f32)) {
        let theme = &self.config.theme;
        let cell_rect = |row: u16, col: u16, cols: u16| {
            Rect::from_min_size(
                Pos2::new(rect.min.x + col as f32 * cw, rect.min.y + row as f32 * ch),
                Vec2::new(cols as f32 * cw, ch),
            )
        };
        for (row, cells) in snap.lines.iter().enumerate() {
            // Une celdas seguidas con el mismo fondo en un solo rectángulo.
            let mut run: Option<(u16, u16, Rgb)> = None;
            for c in cells.iter().filter(|c| c.bg != theme.background) {
                let width = if c.wide { 2 } else { 1 };
                run = match run {
                    Some((start, end, bg)) if bg == c.bg && end == c.col => Some((start, c.col + width, bg)),
                    Some((start, end, bg)) => {
                        painter.rect_filled(cell_rect(row as u16, start, end - start), 0.0, color(bg));
                        Some((c.col, c.col + width, c.bg))
                    }
                    None => Some((c.col, c.col + width, c.bg)),
                };
            }
            if let Some((start, end, bg)) = run {
                painter.rect_filled(cell_rect(row as u16, start, end - start), 0.0, color(bg));
            }
        }
        for &(row, first, last) in &snap.selection {
            painter.rect_filled(cell_rect(row, first, last - first + 1), 0.0, color(theme.selection_bg));
        }
        for (row, cells) in snap.lines.iter().enumerate() {
            for c in cells.iter().filter(|c| c.underline) {
                let r = cell_rect(row as u16, c.col, if c.wide { 2 } else { 1 });
                painter.hline(r.x_range(), r.max.y - LINE, Stroke::new(LINE, color(c.fg)));
            }
        }
    }

    /// Marca de salida de cada orden de la shell (`Snapshot::exits`): una raya en el margen izquierdo, a la altura de su
    /// prompt, verde del tema con código 0 y roja con otro.
    fn paint_exits(&self, painter: &egui::Painter, rect: Rect, snap: &Snapshot, ch: f32) {
        let ansi = &self.config.theme.ansi;
        for &(row, code) in &snap.exits {
            let x = rect.min.x - (PANE_PAD + EXIT_MARK_W) / 2.0;
            let mark = Rect::from_min_size(Pos2::new(x, rect.min.y + row as f32 * ch), Vec2::new(EXIT_MARK_W, ch));
            painter.rect_filled(mark, 0.0, color(if code == 0 { ansi[2] } else { ansi[1] }));
        }
    }

    /// Etiquetas de la selección rápida, encima del texto de la rejilla (van después de su `paint_callback`): el texto
    /// subrayado y la etiqueta en una caja con el color del cursor sobre sus primeras columnas.
    fn paint_quick_select(&self, painter: &egui::Painter, rect: Rect, q: &crate::quick_select::QuickSelect, (cw, ch): (f32, f32)) {
        let theme = &self.config.theme;
        let (bg, fg) = (color(theme.cursor), color(theme.background));
        let font = egui::FontId::monospace(ch * HINT_FONT);
        let x = |col: u16| rect.min.x + col as f32 * cw;
        for h in q.visible() {
            let y = rect.min.y + h.row as f32 * ch;
            painter.hline(x(h.first)..=x(h.last + 1), y + ch - LINE, Stroke::new(LINE, bg));
            let label = Rect::from_min_size(Pos2::new(x(h.first), y), Vec2::new(h.label.chars().count() as f32 * cw, ch));
            painter.rect_filled(label, RADIUS, bg);
            painter.text(label.center(), egui::Align2::CENTER_CENTER, h.label.as_str(), font.clone(), fg);
        }
    }

    /// Coincidencias de la búsqueda: relleno con el color de la selección y, en la actual, un borde de 1 px.
    fn paint_hits(&self, painter: &egui::Painter, rect: Rect, all: &[search::Span], current: Option<search::Span>, (cw, ch): (f32, f32)) {
        let span = |(row, first, last): search::Span| {
            Rect::from_min_size(
                Pos2::new(rect.min.x + first as f32 * cw, rect.min.y + row as f32 * ch),
                Vec2::new((last - first + 1) as f32 * cw, ch),
            )
        };
        for &s in all {
            painter.rect_filled(span(s), 0.0, color(self.config.theme.selection_bg));
        }
        if let Some(s) = current {
            painter.rect_stroke(span(s), 0.0, Stroke::new(LINE, self.palette.wait), StrokeKind::Inside);
        }
    }

    /// Barra de búsqueda arriba a la derecha del panel que se busca.
    fn search_bar(&mut self, ctx: &egui::Context) {
        let Some(search) = self.search.as_mut() else { return };
        let Some(pane) = self.panes.get(&search.pane).and_then(Pane::term) else {
            self.search = None;
            return;
        };
        // El panel está en otra pestaña: la barra espera sin pintarse.
        let Some(&(_, rect)) = self.pane_rects.iter().find(|(id, _)| *id == search.pane) else { return };
        let id = search::focus_id();
        let pal = &self.palette;
        let (mut changed, mut step) = (false, None);
        egui::Area::new(egui::Id::unique("busqueda-barra"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(Pos2::new(rect.max.x - PANE_PAD - S2, rect.min.y + PANE_PAD + S2))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(pal.bar_bg)
                    .stroke(Stroke::new(LINE, pal.border))
                    .corner_radius(RADIUS)
                    .inner_margin(egui::Margin::same(S1 as i8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let edit = ui.add(
                                egui::TextEdit::singleline(&mut search.query)
                                    .id(id)
                                    .hint_text("Buscar en el historial")
                                    .desired_width(SEARCH_W),
                            );
                            if search.want_focus {
                                edit.request_focus();
                                search.want_focus = false;
                            }
                            changed = edit.changed();
                            // Enter quita el foco al campo: se le devuelve para seguir saltando.
                            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                step = Some(!ui.input(|i| i.modifiers.shift));
                                edit.request_focus();
                            }
                            let note = if search.error {
                                Some(("expresión no válida", pal.wait))
                            } else if !search.query.is_empty() && !search.found() {
                                Some(("sin resultados", pal.weak))
                            } else {
                                None
                            };
                            if let Some((text, c)) = note {
                                ui.label(egui::RichText::new(text).size(SMALL).color(c));
                            }
                        });
                    });
            });
        if changed {
            let query = search.query.clone();
            search.set_query(&mut pane.term.lock(), &query);
        } else if let Some(older) = step {
            search.step(&mut pane.term.lock(), older);
        }
        if changed || step.is_some() {
            ctx.request_repaint();
        }
    }

    fn paint_cursor(&self, painter: &egui::Painter, rect: Rect, snap: &Snapshot, (cw, ch): (f32, f32), focused: bool) {
        let Some((row, col, shape)) = snap.cursor else { return };
        let r = Rect::from_min_size(
            Pos2::new(rect.min.x + col as f32 * cw, rect.min.y + row as f32 * ch),
            Vec2::new(cw, ch),
        );
        let c = color(self.config.theme.cursor);
        let _ = match shape {
            _ if !focused => painter.rect_stroke(r, 0.0, Stroke::new(LINE, c), StrokeKind::Inside),
            CursorShape::Beam => painter.rect_filled(Rect::from_min_size(r.min, Vec2::new(LINE * 2.0, ch)), 0.0, c),
            CursorShape::Underline => painter.rect_filled(Rect::from_min_max(Pos2::new(r.min.x, r.max.y - LINE * 2.0), r.max), 0.0, c),
            CursorShape::HollowBlock => painter.rect_stroke(r, 0.0, Stroke::new(LINE, c), StrokeKind::Inside),
            _ => painter.rect_filled(r, 0.0, c.gamma_multiply(0.55)),
        };
    }

    fn frame(&mut self) {
        let Some(mut g) = self.gfx.take() else { return };
        let mut raw = g.egui_state.take_egui_input(&g.window);
        probe_mouse(&mut raw);
        let copied = raw.events.iter().any(|e| matches!(e, egui::Event::Copy));
        let t_frame = Instant::now();
        let mut out = g.egui.clone().run_ui(raw, |ui| self.ui(ui));
        crate::mockup::end_frame(&g.egui);
        // egui copia la selección en `on_end_pass`: se limpia después, para que un segundo `Ctrl+C` no repita la copia.
        if copied {
            g.egui.with_plugin(|s: &mut egui::text_selection::LabelSelectionState| s.clear_selection());
        }
        let t_ui = crate::profile::ms(t_frame);
        let t = Instant::now();
        g.egui_state.handle_platform_output(&g.window, out.platform_output);
        let ppp = out.pixels_per_point;
        let prims = g.egui.tessellate(out.shapes, ppp);
        let t_tess = crate::profile::ms(t);
        let mut t_prep = 0.0;
        let _ = t_prep;
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [g.surface_config.width, g.surface_config.height],
            pixels_per_point: ppp,
        };
        let t_tex = Instant::now();
        for (id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                g.renderer.update_texture(&g.device, &g.queue, *id, delta);
            }
        }

        let t_tex = crate::profile::ms(t_tex);
        let t = Instant::now();
        let got = g.surface.get_current_texture();
        let t_wait = crate::profile::ms(t);
        let frame = match got {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Some(f),
            _ => {
                g.surface.configure(&g.device, &g.surface_config);
                g.window.request_redraw();
                None
            }
        };
        let capture = self.screenshot.as_ref().filter(|(_, at)| std::time::Instant::now() >= *at).map(|(p, _)| p.clone());
        if let Some(frame) = frame {
            let view = frame.texture.create_view(&Default::default());
            let mut enc = g.device.create_command_encoder(&Default::default());
            let t = Instant::now();
            let mut cmds = g.renderer.update_buffers(&g.device, &g.queue, &mut enc, &prims, &screen);
            t_prep = crate::profile::ms(t);
            let [r, gr, b] = self.config.theme.background.map(|v| v as f64 / 255.0);
            let offscreen = capture.as_ref().map(|_| {
                g.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("captura"),
                    size: frame.texture.size(),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: g.surface_config.format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            });
            let offscreen_view = offscreen.as_ref().map(|t| t.create_view(&Default::default()));
            for target in std::iter::once(&view).chain(offscreen_view.as_ref()) {
                let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Arusty"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r, g: gr, b, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                g.renderer.render(&mut pass.forget_lifetime(), &prims, &screen);
            }
            cmds.push(enc.finish());
            g.queue.submit(cmds);
            g.queue.present(frame);
            let [sb, panes, map] = self.stage_ms;
            use std::sync::atomic::Ordering::Relaxed;
            let shape = crate::render::SHAPE_US.swap(0, Relaxed) as f32 / 1000.0;
            let glyphon = crate::render::PREPARE_US.swap(0, Relaxed) as f32 / 1000.0;
            let rows = crate::render::ROWS_SHAPED.swap(0, Relaxed) as f32;
            self.profile.frame([sb, panes, map, t_ui, t_tess, t_prep, shape, glyphon, rows, t_wait, crate::profile::ms(t_frame), t_tex]);
            if let (Some(path), Some(tex)) = (capture, offscreen) {
                save_ppm(&g.device, &g.queue, &tex, g.surface_config.format, &path);
                self.exit_requested = true;
            }
        }
        for id in &out.textures_delta.free {
            g.renderer.free_texture(id);
        }
        // egui 0.38 comprueba (en debug) que cada `TexturesDelta` se vacía antes de soltarse.
        out.textures_delta.clear();
        let alive: HashSet<PaneId> = self.panes.keys().copied().collect();
        if let Some(res) = g.renderer.callback_resources.get_mut::<TermResources>() {
            res.end_frame(&alive);
        }
        if std::env::var_os("ARUSTY_DEBUG_FRAMES").is_some() {
            let delay = out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay);
            // `teclado_egui=true` quiere decir que las teclas no llegan al panel (lo tiene un widget de egui).
            eprintln!("frame: repaint_delay={delay:?} teclado_egui={}", g.egui.egui_wants_keyboard_input());
        }
        match out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay) {
            Some(d) if d.is_zero() => g.window.request_redraw(),
            // egui usa `Duration::MAX` para «no hace falta repintar».
            Some(d) if d < Duration::from_secs(3600) => self.next_repaint = Some(Instant::now() + d),
            _ => {}
        }
        self.gfx = Some(g);
        // La acción elegida en la paleta corre con la paleta cerrada y el foco soltado.
        match self.palette_run.take() {
            Some(PaletteChoice::Action(a)) => self.run_action(a),
            Some(PaletteChoice::Module(path)) => self.open_module(&path),
            Some(PaletteChoice::Recipe(path)) => self.open_recipe(&path),
            Some(PaletteChoice::Env(c)) => self.run_env_choice(c),
            None => return,
        }
        self.redraw();
    }

    /// Escucha la tubería de los hooks (`live::listen`). Devuelve `true` si esta instancia la creó.
    #[cfg(windows)]
    fn listen_hooks(&self) -> bool {
        let proxy = Mutex::new(self.proxy.clone());
        let send = move |e| drop(proxy.lock().map(|p| p.send_event(UserEvent::Hook(Box::new(e)))));
        match crate::live::listen(&crate::live::socket_path(), send) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("aviso: sin estado en vivo ({e}); ¿hay otro Arusty abierto?");
                false
            }
        }
    }

    /// Escucha el socket de los hooks en un hilo y manda cada evento al bucle principal.
    /// Escucha el socket de los hooks. Devuelve `true` si esta instancia lo creó.
    #[cfg(unix)]
    fn listen_hooks(&self) -> bool {
        use std::os::unix::net::{UnixListener, UnixStream};
        let path = crate::live::socket_path();
        // Un socket que queda de un Arusty que se cerró mal: si nadie contesta, se borra.
        if path.exists() && UnixStream::connect(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        }
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("aviso: sin estado en vivo ({}: {e}); ¿hay otro Arusty abierto?", path.display());
                return false;
            }
        };
        let proxy = Mutex::new(self.proxy.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                crate::live::read_events(stream, |e| {
                    let _ = proxy.lock().map(|p| p.send_event(UserEvent::Hook(Box::new(e))));
                });
            }
        });
        true
    }

    /// Aplica un evento de hook y, si su agente corre dentro de un panel, enlaza ese panel con la sesión
    /// (también tras `/clear`, que cambia de sesión en el mismo proceso).
    fn on_hook(&mut self, e: crate::live::HookEvent) {
        let now = SystemTime::now();
        let before = self.live.status(&e.session, now, now);
        self.live.apply(&e);
        if self.visor_visible
            && let Some(v) = self.viewer.as_mut()
        {
            v.on_hook(&e);
        }
        if self.visor_visible
            && let Some(v) = self.viewer.as_mut()
            && v.changes_session() == Some(e.session.as_str())
        {
            // Una sesión que la barra lateral aún no conoce toma el `cwd` del hook.
            if v.session_cwd.as_os_str().is_empty() {
                v.session_cwd = PathBuf::from(&e.cwd);
            }
            if crate::viewer::rereads_changes(&e) {
                v.reload_changes();
            }
        }
        if let Some(pid) = e.pid {
            // Una sola subida por el árbol por evento: en Windows cada salto es una instantánea de Toolhelp32.
            let chain = crate::live::ancestors(pid);
            for pane in self.panes.values_mut() {
                if chain.contains(&pane.child_pid) {
                    // El `cwd` del primer hook de la sesión es su directorio de arranque (el agente aún no hizo `cd`).
                    if pane.session_id.as_deref() != Some(e.session.as_str()) {
                        pane.session_cwd = Some(PathBuf::from(&e.cwd));
                    }
                    pane.session_id = Some(e.session.clone());
                }
            }
        }
        // Acabó su turno o pidió algo sin que su panel estuviera a la vista: queda «sin ver» hasta que el panel reciba el foco.
        let after = self.live.status(&e.session, now, now);
        let has_pane = self.panes.values().any(|p| p.session_id.as_deref() == Some(e.session.as_str()));
        // Cada `/login` pedido se apunta, con hora y cuenta, en `login.log` (junto a la base de datos).
        if e.kind == crate::live::Kind::Failure
            && before != after
            && crate::live::failure_kind(e.detail.as_deref().unwrap_or_default()) == "authentication_failed"
        {
            self.log_login(&e);
        }
        if crate::live::marks_unseen(e.kind, &before, &after, has_pane, self.in_view(&e.session)) {
            self.live.mark_unseen(&e.session);
        }
        self.rules_on_hook(&e, &before, &after);
        // «Seguir al agente» (tras enlazar el panel): el fichero que va a leer o editar la sesión del panel con foco,
        // en el visor. El foco se queda en el panel (abrir un fichero no se lo quita).
        if self.follow_agent
            && self.visor_visible
            && let Some((path, line)) = crate::viewer::follow_target(&e, self.focused_pane().and_then(|p| p.session_id.as_deref()))
            && let Some(v) = self.viewer.as_mut()
        {
            v.follow_file(path, line);
        }
        // Una sesión que corre o espera un permiso puede interrumpirse sin aviso: se vigila pronto.
        use crate::live::{Status, WaitReason};
        if matches!(after, Status::Running { .. } | Status::Waiting(WaitReason::Permission(_))) {
            self.next_live_check = self.next_live_check.min(Instant::now() + Duration::from_secs(1));
        }
        self.notify_if_waiting(&e.session);
        self.publish_phone();
        self.redraw();
    }

    /// Notificación de KDE cuando una sesión con panel en Arusty pasa a esperar al usuario.
    fn notify_if_waiting(&mut self, session: &str) {
        use crate::live::{Status, WaitReason};
        let now = SystemTime::now();
        let Status::Waiting(reason) = self.live.status(session, now, now) else { return };
        // Entre dos turnos de una misión no hay nada que contestar: ella avisa cuando acaba o cuando te espera.
        if reason == WaitReason::YourTurn && self.missions.get(session).is_some_and(crate::missions::Mission::running) {
            return;
        }
        let has_pane = self.panes.values().any(|p| p.session_id.as_deref() == Some(session));
        let at = Instant::now();
        if !crate::live::should_notify(&reason, has_pane, self.focused, self.notified.get(session).copied(), at) {
            return;
        }
        self.notified.insert(session.to_string(), at);
        let body = match &reason {
            WaitReason::Permission(d) => format!("Pide permiso: {}", crate::live::permission_label(d)),
            WaitReason::YourTurn => "Ha terminado su turno".to_string(),
            WaitReason::Failed(d) => {
                let text = self.sidebar.as_ref().map_or_else(|| crate::sidebar::failure_line(crate::live::failure_kind(d), None, None), |sb| sb.failure_text(session, d, now));
                format!("Se ha parado: {text}")
            }
        };
        self.notify(session, body);
    }

    /// Añade a `login.log` la línea de un `authentication_failed` (`live::login_line`), en un hilo.
    fn log_login(&self, e: &crate::live::HookEvent) {
        let number = self.panes.values().find(|p| p.session_id.as_deref() == Some(e.session.as_str())).and_then(|p| p.account_number);
        let name = number.and_then(|n| self.sidebar.as_ref()?.account_short(n)).unwrap_or_default();
        let at = chrono::DateTime::<chrono::Local>::from(SystemTime::UNIX_EPOCH + Duration::from_millis(e.at)).format("%F %T").to_string();
        let line = crate::live::login_line(&at, number.map(|n| (n, name.as_str())), &e.session, &e.cwd, e.detail.as_deref().unwrap_or_default());
        let path = self.db.with_file_name("login.log");
        std::thread::spawn(move || {
            use std::io::Write;
            let written = crate::plataforma::private(std::fs::OpenOptions::new().create(true).append(true)).open(&path).and_then(|mut f| f.write_all(line.as_bytes()));
            if let Err(err) = written {
                eprintln!("aviso: no se pudo apuntar el /login en {}: {err}", path.display());
            }
        });
    }

    /// El panel de `session` está a la vista: la ventana tiene el foco y ese panel es el del foco.
    fn in_view(&self, session: &str) -> bool {
        self.focused && self.focused_pane().and_then(|p| p.session_id.as_deref()) == Some(session)
    }

    /// Notificación de KDE con el título de `session` y `body`. El botón «Ir» lleva a su panel y trae la ventana al frente.
    fn notify(&self, session: &str, body: String) {
        let title = self.sidebar.as_ref().and_then(|sb| sb.title_of(session)).unwrap_or("Sesión").to_string();
        self.notify_titled(title, body, Some(session));
    }

    /// Notificación con `title` y `body` (`plataforma::notify`). Con `session`, el botón «Ir» lleva a su panel y trae
    /// la ventana al frente; sin ella, no lleva botón.
    fn notify_titled(&self, title: String, body: String, session: Option<&str>) {
        let go = session.map(|session| {
            let (proxy, session) = (Mutex::new(self.proxy.clone()), session.to_string());
            Box::new(move |token| drop(proxy.lock().map(|p| p.send_event(UserEvent::Focus(session, token))))) as crate::plataforma::OnGo
        });
        crate::plataforma::notify(title, body, go);
    }

    /// Notificación de una orden de la shell que tardó al menos `long_command` segundos, si su panel o la ventana no
    /// tienen el foco: «cargo build terminó (código 101, 2 min)».
    fn notify_finished(&self, id: PaneId, f: &crate::marks::Finished) {
        if self.focused && self.focused_id() == Some(id) {
            return;
        }
        let min = Duration::from_secs(self.config.long_command);
        // Sin `cmdline_url`, la orden se lee de la rejilla (solo si toca avisar: recorre el historial).
        let cmd = || self.panes.get(&id).and_then(Pane::term).and_then(|t| crate::marks::last_command(&t.term.lock()));
        let Some(text) = crate::marks::long_notice(f, min, cmd) else { return };
        crate::plataforma::notify(text, String::new(), None);
    }

    /// Cierra las sesiones cuyo proceso murió y pide al hilo que lea los transcripts de las vigiladas.
    /// Devuelve `true` si cambió algún estado.
    fn check_live(&mut self) -> bool {
        if self.visor_visible
            && let Some(v) = self.viewer.as_mut()
        {
            v.check_file();
        }
        let mut changed = false;
        // La respuesta de un turno de Claude se decide cuando la sesión deja de correr (ver `conversation::close_turn`).
        // Esperando un permiso, el turno sigue abierto.
        if self.visor_visible
            && let Some(c) = self.viewer.as_mut().and_then(Viewer::conversation_mut)
        {
            use crate::live::{Status, WaitReason};
            let now = SystemTime::now();
            if !matches!(self.live.status(c.session(), now, now), Status::Running { .. } | Status::Waiting(WaitReason::Permission(_))) {
                changed |= c.close_turn();
            }
        }
        changed |= self.live.check_pids(crate::plataforma::alive);
        // Una herramienta colgada se avisa una vez, solo si su sesión tiene panel y ese panel no está a la vista.
        for (session, text) in self.live.check_stuck(crate::live::now_ms()) {
            changed = true;
            self.fire_rules(self.fact(&session, crate::rules::SessionState::Stuck, None, Some(text.clone())));
            if self.panes.values().any(|p| p.session_id.as_deref() == Some(session.as_str())) && !self.in_view(&session) {
                self.notify(&session, text);
            }
        }
        self.check_cache();
        self.rules_on_check();
        let watched = self.live.watched();
        if !watched.is_empty()
            && let Some(tx) = &self.tail_tx
        {
            let _ = tx.send(watched);
        }
        changed
    }

    /// Hilo que lee los transcripts de las sesiones vigiladas. Si se acumulan listas, lee solo la última.
    fn spawn_tail_reader(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<(String, PathBuf, u64)>>();
        self.tail_tx = Some(tx);
        let proxy = Mutex::new(self.proxy.clone());
        std::thread::spawn(move || {
            while let Ok(mut list) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    list = newer;
                }
                let done = crate::live::interrupted_sessions(&list);
                if !done.is_empty() {
                    let _ = proxy.lock().map(|p| p.send_event(UserEvent::Interrupted(done)));
                }
            }
        });
    }

    /// Hilo que lee RAM y CPU de cada panel: en Linux, de su cgroup; en Windows, sumando su árbol de procesos
    /// (`plataforma::tree_usage`). Si se acumulan listas, lee solo la última.
    /// En Linux, cada ruta se calcula la primera vez que se ve el PID; hasta que el proceso pasa a su scope no hay ruta.
    #[cfg(unix)]
    fn spawn_resource_reader(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<(PaneId, u32)>>();
        self.res_tx = Some(tx);
        let proxy = Mutex::new(self.proxy.clone());
        std::thread::spawn(move || {
            let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
            let mut dirs: HashMap<u32, PathBuf> = HashMap::new();
            let mut before: HashMap<u32, (u64, Instant)> = HashMap::new();
            while let Ok(mut list) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    list = newer;
                }
                dirs.retain(|pid, _| list.iter().any(|(_, p)| p == pid));
                before.retain(|pid, _| list.iter().any(|(_, p)| p == pid));
                let mut out = vec![];
                for (id, pid) in list {
                    if !dirs.contains_key(&pid)
                        && let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
                        && let Some(path) = crate::resources::pane_cgroup(&text, &own)
                    {
                        dirs.insert(pid, PathBuf::from("/sys/fs/cgroup").join(path.trim_start_matches('/')));
                    }
                    let Some((anon, usec)) = dirs.get(&pid).and_then(|d| crate::resources::read_usage(d)) else { continue };
                    let now = Instant::now();
                    let cpu = before.get(&pid).map_or(0.0, |(prev, at)| {
                        crate::resources::cpu_percent(*prev, usec, now.duration_since(*at).as_millis() as u64)
                    });
                    before.insert(pid, (usec, now));
                    out.push((id, crate::resources::Usage { anon, cpu }));
                }
                let _ = proxy.lock().map(|p| p.send_event(UserEvent::Resources(out)));
            }
        });
    }

    #[cfg(windows)]
    fn spawn_resource_reader(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<(PaneId, u32)>>();
        self.res_tx = Some(tx);
        let proxy = Mutex::new(self.proxy.clone());
        std::thread::spawn(move || {
            let mut before: HashMap<u32, (u64, Instant)> = HashMap::new();
            while let Ok(mut list) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    list = newer;
                }
                before.retain(|pid, _| list.iter().any(|(_, p)| p == pid));
                let pids: Vec<u32> = list.iter().map(|(_, p)| *p).collect();
                let now = Instant::now();
                let mut out = vec![];
                for ((id, pid), usage) in list.into_iter().zip(crate::plataforma::tree_usage(&pids)) {
                    let Some((anon, usec)) = usage else { continue };
                    let cpu = before.get(&pid).map_or(0.0, |(prev, at)| {
                        crate::resources::cpu_percent(*prev, usec, now.duration_since(*at).as_millis() as u64)
                    });
                    before.insert(pid, (usec, now));
                    out.push((id, crate::resources::Usage { anon, cpu }));
                }
                let _ = proxy.lock().map(|p| p.send_event(UserEvent::Resources(out)));
            }
        });
    }

    /// El ratón está sobre los paneles y no sobre una ventana o menú de egui.
    fn over_term(&self) -> bool {
        let Some(g) = &self.gfx else { return false };
        self.term_area.contains(self.cursor)
            && g.egui.layer_id_at(self.cursor).is_none_or(|l| l.order == egui::Order::Background)
    }

    fn init_gfx(&mut self, el: &ActiveEventLoop) -> Result<(), String> {
        let attrs = Window::default_attributes()
            .with_title("Arusty")
            // Depuración: `ARUSTY_TAMANO=<ancho>x<alto>` fija el tamaño inicial (capturas en anchos estrechos).
            .with_inner_size(
                std::env::var("ARUSTY_TAMANO")
                    .ok()
                    .and_then(|v| v.split_once('x').and_then(|(w, h)| Some(winit::dpi::LogicalSize::new(w.parse::<f64>().ok()?, h.parse().ok()?))))
                    .unwrap_or(winit::dpi::LogicalSize::new(1280.0, 800.0)),
            )
            // Una captura de depuración no debe quitar el foco (ni las teclas) a la ventana del usuario.
            .with_active(self.screenshot.is_none());
        // Identificador de la ventana en Wayland: KDE lo cruza con `arusty.desktop` para ponerle el icono.
        #[cfg(unix)]
        let attrs = attrs.with_name("arusty", "arusty");
        let window = Arc::new(el.create_window(attrs).map_err(|e| e.to_string())?);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            // En Windows, DX12; `WGPU_BACKEND` elige otro (WARP en el CI, Vulkan en wine).
            backends: if cfg!(windows) { wgpu::Backends::from_env().unwrap_or(wgpu::Backends::DX12) } else { wgpu::Backends::VULKAN },
            ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(el.owned_display_handle()))
        });
        let surface = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| format!("no hay adaptador Vulkan: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("Arusty"),
            // Con `Performance`, wgpu reserva unos 240 MB de memoria de GPU en la Intel Iris Xe.
            // `MemoryUsage` pide bloques de 8, 16, 32… MB: una imagen o unas miniaturas en el visor sumaban 20 MB de golpe.
            memory_hints: wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: 4 << 20..8 << 20 },
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&adapter);
        // egui mezcla los colores bien sobre un formato de 8 bits sin sRGB.
        let format = [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm]
            .into_iter()
            .find(|f| caps.formats.contains(f))
            .unwrap_or(caps.formats[0]);
        if std::env::var_os("ARUSTY_DEBUG_FRAMES").is_some() {
            eprintln!("formatos de superficie: {:?}, elegido {format:?}", caps.formats);
        }
        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: Default::default(),
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let egui = egui::Context::default();
        egui.set_visuals(crate::skins::visuals(self.chat_skin, &self.config.theme));
        egui.all_styles_mut(themes::apply_scale);
        // `Ctrl+=` y `Ctrl+-` son de la letra de la consola; el zoom de egui solo lo cambia el menú «Apariencia».
        egui.options_mut(|o| o.zoom_with_keyboard = false);
        egui.set_zoom_factor(self.zoom);
        let proxy = Mutex::new(self.proxy.clone());
        crate::mockup::install(&egui, move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Lienzo));
        });
        let egui_state = egui_winit::State::new(
            egui.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let mut renderer = egui_wgpu::Renderer::new(&device, format, egui_wgpu::RendererOptions::default());
        let font_px = self.font_pt * 4.0 / 3.0 * window.scale_factor() as f32;
        let res = TermResources::new(&device, &queue, format, &self.config.font_family, font_px, self.config.line_height);
        self.cell_px = res.cell_px;
        self.font_families = res.monospace_families();
        self.scale = window.scale_factor() as f32;
        renderer.callback_resources.insert(res);
        #[cfg(unix)]
        use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
        #[cfg(unix)]
        let clipboard = match window.display_handle().map(|h| h.as_raw()) {
            // SAFETY: el `wl_display` vive mientras viva la ventana, y `Gfx` suelta `clipboard` antes que `window`.
            Ok(RawDisplayHandle::Wayland(h)) => Some(unsafe { smithay_clipboard::Clipboard::new(h.display.as_ptr()) }),
            _ => None,
        };
        self.gfx = Some(Gfx {
            #[cfg(unix)]
            clipboard,
            window, surface, device, queue, surface_config, egui, egui_state, renderer });
        Ok(())
    }
}

/// Cada cuánto mira el hilo `arusty-reglas` la fecha de `reglas.toml`.
const RULES_POLL: Duration = Duration::from_secs(2);
/// Ancho mínimo de la barra de un mensaje propuesto en una consola: con el panel más estrecho, sobresale.
const PROPOSAL_MIN_W: f32 = 240.0;
/// Ancho máximo de la tarjeta de `abrir_chat` (`proposal_area`): con la zona de paneles más estrecha, ocupa toda.
const PROPOSAL_AREA_W: f32 = 520.0;
/// Errores de `reglas.toml` que caben en su notificación; el resto, en la paleta («Editar reglas»).
const RULE_ERRORS_SHOWN: usize = 3;

/// Reglas de `reglas.toml` (`rules.rs`) y sus mensajes propuestos (`proposal.rs`). Todo se evalúa con cada hecho
/// (hook, comprobación de estados, lectura de un módulo), nunca por frame.
impl App {
    /// Hilo `arusty-reglas`: lee `reglas.toml` al arrancar y cada vez que cambia su fecha (la mira cada `RULES_POLL`) y
    /// manda las reglas ya validadas con `UserEvent::Rules`. El hilo principal no lee el fichero.
    fn watch_rules(&self) {
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new().name("arusty-reglas".into()).spawn(move || {
            let path = crate::rules::path();
            let mut seen = None;
            loop {
                let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                if seen != Some(stamp) {
                    seen = Some(stamp);
                    let (rules, errors) = match std::fs::read_to_string(&path) {
                        Ok(text) => crate::rules::parse(&text),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (vec![], vec![]),
                        Err(e) => (vec![], vec![format!("no se puede leer {}: {e}", path.display())]),
                    };
                    // La ventana se cerró: el hilo acaba.
                    if proxy.send_event(UserEvent::Rules(rules, errors)).is_err() {
                        return;
                    }
                }
                std::thread::sleep(RULES_POLL);
            }
        });
        if let Err(e) = spawned {
            eprintln!("aviso: no se pudo lanzar el hilo de las reglas: {e}");
        }
    }

    /// Reglas nuevas. Las rotas se avisan con una notificación cada vez que cambia el fichero; las demás funcionan.
    fn set_rules(&mut self, rules: Vec<crate::rules::Rule>, errors: Vec<String>) {
        if self.live.debug {
            eprintln!("reglas: {} leídas, {} con error", rules.len(), errors.len());
            errors.iter().for_each(|e| eprintln!("reglas: {e}"));
        }
        if !errors.is_empty() {
            let count = if errors.len() == 1 { "una regla".to_string() } else { format!("{} reglas", errors.len()) };
            let mut body = format!("reglas.toml: {count} con error; las demás funcionan.");
            for e in errors.iter().take(RULE_ERRORS_SHOWN) {
                body.push('\n');
                body.push_str(e);
            }
            self.notify_titled("Arusty · Reglas".into(), body, None);
        }
        (self.rules, self.rule_errors) = (rules, errors);
        self.redraw();
    }

    /// «Editar reglas»: crea `reglas.toml` con el ejemplo si no existe y lo abre en el editor, en la línea del primer
    /// error si lo hay. En un hilo: crear el fichero es E/S.
    fn edit_rules(&self) {
        let (editor, line) = (self.config.editor.clone(), crate::rules::error_line(&self.rule_errors));
        std::thread::spawn(move || {
            let path = crate::rules::path();
            match crate::rules::create(&path) {
                Ok(()) => links::open(links::Target::File { path, line, col: None }, editor),
                Err(e) => {
                    let body = format!("No se pudo crear {}: {e}", path.display());
                    crate::plataforma::notify("Arusty · Reglas".into(), body, None);
                }
            }
        });
    }

    /// «Pausar reglas» / «Reanudar reglas».
    fn toggle_rules(&mut self) {
        if self.limiter.paused() {
            self.limiter.resume();
        } else {
            self.limiter.pause();
        }
        if self.live.debug {
            eprintln!("reglas: {}", if self.limiter.paused() { "en pausa" } else { "reanudadas" });
        }
    }

    /// Proyecto y título de la barra lateral y cuenta del panel de `session`: `None` lo que no se sabe.
    fn session_info(&self, session: &str) -> (Option<String>, Option<String>, Option<String>) {
        let sb = self.sidebar.as_ref();
        let project = sb.and_then(|sb| sb.session(session)).map(|s| s.project.clone());
        let title = sb.and_then(|sb| sb.title_of(session)).map(String::from);
        let account = self.panes.values().find(|p| p.session_id.as_deref() == Some(session)).and_then(|p| p.account.clone());
        (project, title, account)
    }

    /// El hecho «`session` entra en `status`»; `None` sin datos.
    fn status_fact(&self, session: &str, status: &crate::live::Status) -> Option<crate::rules::Fact> {
        use crate::live::{Status, WaitReason};
        let state = crate::rules::session_state(status)?;
        let (failure, detail) = match status {
            Status::Waiting(WaitReason::Failed(d)) => (Some(crate::live::failure_kind(d).to_string()), Some(d.clone())),
            Status::Waiting(WaitReason::Permission(d)) => (None, Some(crate::live::permission_label(d).to_string())),
            Status::Running { action } => (None, action.clone()),
            _ => (None, None),
        };
        Some(self.fact(session, state, failure, detail))
    }

    fn fact(&self, session: &str, state: crate::rules::SessionState, failure: Option<String>, detail: Option<String>) -> crate::rules::Fact {
        let (project, title, account) = self.session_info(session);
        crate::rules::Fact::Status { session: session.to_string(), state, project, title, account, failure, detail }
    }

    /// Reglas de un hook: la herramienta que va a usar y, si la sesión entra en otro estado, ese estado. Una sesión sin
    /// estado anterior no dispara: no se sabe si «entra».
    fn rules_on_hook(&mut self, e: &crate::live::HookEvent, before: &crate::live::Status, after: &crate::live::Status) {
        if e.kind == crate::live::Kind::Tool
            && let Some(detail) = &e.detail
        {
            let (project, title, account) = self.session_info(&e.session);
            self.fire_rules(crate::rules::Fact::Tool { session: e.session.clone(), detail: detail.clone(), project, title, account });
        }
        let Some(now) = crate::rules::session_state(after) else { return };
        let was = self.rule_status.insert(e.session.clone(), now).or_else(|| crate::rules::session_state(before));
        if was.is_some_and(|w| w != now)
            && let Some(f) = self.status_fact(&e.session, after)
        {
            self.fire_rules(f);
        }
    }

    /// Cambios de estado que no llegan por un hook (PID muerto, Esc, una tecla en un permiso): compara las sesiones ya
    /// vistas con su último estado de regla. Lo llama `check_live`.
    fn rules_on_check(&mut self) {
        let now = SystemTime::now();
        let changed: Vec<(String, crate::live::Status)> = self
            .rule_status
            .iter()
            .map(|(s, was)| (s, was, self.live.status(s, now, now)))
            .filter(|(_, was, st)| crate::rules::session_state(st).is_some_and(|n| n != **was))
            .map(|(s, _, st)| (s.clone(), st))
            .collect();
        for (session, status) in changed {
            if let Some(n) = crate::rules::session_state(&status) {
                self.rule_status.insert(session.clone(), n);
            }
            if let Some(f) = self.status_fact(&session, &status) {
                self.fire_rules(f);
            }
        }
    }

    /// Evalúa las reglas con un hecho: las que casan y pasan los frenos (`Limiter`) notifican o proponen su mensaje.
    fn fire_rules(&mut self, fact: crate::rules::Fact) {
        use crate::rules::Verdict;
        if self.rules.is_empty() {
            return;
        }
        let now = Instant::now();
        let key = fact.key();
        let hits: Vec<crate::rules::Rule> = self.rules.iter().filter(|r| crate::rules::matches(r, &fact)).cloned().collect();
        for rule in hits {
            match self.limiter.allow(&rule.name, &key, rule.every, now) {
                Verdict::Wait => continue,
                Verdict::Pause => {
                    if self.live.debug {
                        eprintln!("reglas: en pausa por el tope ({} disparos en un minuto)", crate::rules::MAX_FIRES);
                    }
                    let body = format!("Reglas en pausa: {} disparos en un minuto. ¿Un bucle? Reanúdalas en la paleta", crate::rules::MAX_FIRES);
                    self.notify_titled("Arusty · Reglas".into(), body, None);
                    return;
                }
                Verdict::Fire => {}
            }
            if self.live.debug {
                eprintln!("reglas: «{}» dispara con {fact:?}", rule.name);
            }
            if let Some(t) = &rule.then.notify {
                self.notify_titled(format!("Arusty · {}", rule.name), crate::rules::render(t, &fact), fact.session());
            }
            if let Some(m) = &rule.then.message {
                self.propose(&rule, crate::rules::render(m, &fact), &fact);
            }
        }
    }

    /// Propone `body` al panel de destino de `rule`: el primero en `layout::pane_order` cuya sesión cumple `destino` y
    /// no es la que disparó; sin `destino`, el de la sesión que disparó. Nunca lo envía: sale la tarjeta.
    fn propose(&mut self, rule: &crate::rules::Rule, body: String, fact: &crate::rules::Fact) {
        let from = fact.session();
        let target = layout::pane_order(&self.tabs, self.active).into_iter().find_map(|id| {
            let session = self.panes.get(&id)?.session_id.as_deref()?;
            let ok = match &rule.then.target {
                None => Some(session) == from,
                Some(f) => {
                    let (project, title, account) = self.session_info(session);
                    Some(session) != from && f.accepts(project.as_deref(), title.as_deref(), account.as_deref())
                }
            };
            ok.then(|| (id, session.to_string()))
        });
        let title = format!("Arusty · {}", rule.name);
        let Some((id, session)) = target else {
            self.notify_titled(title, "Ningún panel abierto tiene la sesión de destino: el mensaje no se propone".into(), None);
            return;
        };
        let origin = format!("Regla «{}»", rule.name);
        let text = format!("Mensaje propuesto por la regla «{}» de Arusty:\n{body}", rule.name);
        if self.live.debug {
            eprintln!("reglas: propuesta de «{}» al panel {id} ({session}), {} pendientes antes", rule.name, self.proposals.len());
        }
        let dropped = self.proposals.push(crate::proposal::Proposal::new(origin.clone(), Some(id), text));
        if let Some(old) = dropped {
            let body = format!("Hay {} mensajes propuestos sin contestar: se descarta el más antiguo ({})", crate::proposal::MAX, old.origin);
            self.notify_titled("Arusty · Reglas".into(), body, None);
        }
        if !self.in_view(&session) {
            self.live.mark_unseen(&session);
            let to = self.sidebar.as_ref().and_then(|sb| sb.title_of(&session)).unwrap_or("Sesión").to_string();
            self.notify_titled(title, format!("{origin} propone un mensaje a «{to}»"), Some(&session));
        }
        self.redraw();
    }

    /// Barra del mensaje propuesto en lo alto de cada consola a la vista que tiene uno, con los colores de la barra de
    /// búsqueda: quién lo propone, el texto en una línea (entero en el tooltip), «Escribir» (sin Enter, como
    /// `send_review`) y «Descartar». Los botones solo responden al ratón y esperan `CARD_KEYS_DELAY` desde que se ve.
    fn proposal_bar(&mut self, ctx: &egui::Context) {
        use crate::chat_state::{CARD_KEYS_DELAY, card_keys_ready};
        if self.proposals.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut chosen = None;
        let pal = &self.palette;
        for &(id, rect) in &self.pane_rects {
            if self.panes.get(&id).and_then(Pane::term).is_none() {
                continue;
            }
            let n = self.proposals.count_for(Some(id));
            let Some(p) = self.proposals.first_for(Some(id)) else { continue };
            let shown = *p.shown_at.get_or_insert(now);
            let ready = card_keys_ready(shown, now);
            if !ready {
                ctx.request_repaint_after(CARD_KEYS_DELAY.saturating_sub(now - shown));
            }
            // Deja sitio a la barra de búsqueda, que va arriba a la derecha del mismo panel.
            let search = if self.search.as_ref().is_some_and(|s| s.pane == id) { SEARCH_W + 4.0 * S2 } else { 0.0 };
            let w = (rect.width() - 2.0 * (PANE_PAD + S2) - search).max(PROPOSAL_MIN_W);
            let extra = crate::chat_view::counts(p, n);
            egui::Area::new(egui::Id::unique(("propuesta-barra", id)))
                .order(egui::Order::Foreground)
                .fixed_pos(Pos2::new(rect.min.x + PANE_PAD + S2, rect.min.y + PANE_PAD + S2))
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(pal.bar_bg)
                        .stroke(Stroke::new(LINE, pal.border))
                        .corner_radius(RADIUS)
                        .inner_margin(egui::Margin::same(S1 as i8))
                        .show(ui, |ui| {
                            ui.set_width(w);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let mouse = |r: egui::Response| r.clicked_by(egui::PointerButton::Primary);
                                if mouse(ui.add_enabled(ready, egui::Button::new("Descartar"))) {
                                    chosen = Some((id, false));
                                }
                                let write = ui.add_enabled(ready, egui::Button::new("Escribir")).on_hover_text("Lo escribe en la consola sin Enter: repásalo y pulsa Enter tú");
                                if mouse(write) {
                                    chosen = Some((id, true));
                                }
                                if !extra.is_empty() {
                                    ui.label(egui::RichText::new(extra.as_str()).size(SMALL).color(pal.weak));
                                }
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.label(egui::RichText::new(format!("{} propone:", p.origin)).strong().color(pal.wait));
                                    ui.add(egui::Label::new(p.text.replace('\n', " ")).truncate()).on_hover_text(p.text.as_str());
                                });
                            });
                        });
                });
        }
        let Some((id, write)) = chosen else { return };
        let Some(p) = self.proposals.take(Some(id)) else { return };
        if write && let Some(t) = self.panes.get(&id).and_then(Pane::term) {
            t.term.lock().scroll_display(Scroll::Bottom);
            t.write(crate::review::pty_bytes(&p.text, t.mode().contains(TermMode::BRACKETED_PASTE)));
        }
        let result = if write { Ok(serde_json::json!({ "resultado": "escrito_sin_enter" })) } else { Err(crate::ctl::REJECTED) };
        self.answer_proposal(&p, result);
        ctx.request_repaint();
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        use winit::event_loop::ControlFlow;
        let now = Instant::now();
        if now >= self.next_live_check {
            self.next_live_check = now + Duration::from_secs(if self.live.watched().is_empty() { 2 } else { 1 });
            if self.check_live() {
                self.redraw();
            }
            self.publish_phone();
            self.expire_proposals();
            self.save_state();
            if let Some(tx) = &self.res_tx {
                let _ = tx.send(self.panes.iter().filter(|(_, p)| p.child_pid != 0).map(|(id, p)| (*id, p.child_pid)).collect());
            }
        }
        // Depuración: `ARUSTY_MARCAS` escribe las órdenes en cuanto hay un prompt (antes, la shell las mezclaría con las
        // respuestas a sus consultas) y, 2 s después, salta al prompt anterior e imprime las marcas.
        if self.debug_marks.as_ref().is_some_and(|(at, _)| *at <= now)
            && let Some((_, cmds)) = self.debug_marks.take()
        {
            match (cmds, self.focused_pane().and_then(Pane::term)) {
                (Some(cmds), Some(t)) => {
                    let ready = !crate::marks::prompt_lines(&t.term.lock()).is_empty();
                    if ready {
                        t.write(cmds.replace('\n', "\r").into_bytes());
                    }
                    let at = now + Duration::from_millis(if ready { 2000 } else { 200 });
                    self.debug_marks = Some((at, (!ready).then_some(cmds)));
                    self.next_repaint = Some(at);
                }
                (None, Some(t)) => {
                    let mut term = t.term.lock();
                    crate::marks::jump(&mut term, true);
                    let (n, out) = (crate::marks::prompt_lines(&term).len(), crate::marks::last_output(&term));
                    eprintln!("marcas: {n} prompts, cwd {:?}, salida {out:?}", self.focused_pane().and_then(Pane::shell_cwd));
                }
                _ => {}
            }
            self.redraw();
        }
        if self.debug_quick_select.is_some_and(|at| at <= now) {
            self.debug_quick_select = None;
            self.open_quick_select();
            self.redraw();
        }
        if self.debug_search.as_ref().is_some_and(|(at, _)| *at <= now)
            && let Some((_, query)) = self.debug_search.take()
            && let Some(id) = self.focused_id()
        {
            let mut search = Search::new(id);
            if let Some(pane) = self.panes.get(&id).and_then(Pane::term) {
                search.set_query(&mut pane.term.lock(), &query);
            }
            search.query = query;
            self.search = Some(search);
            self.redraw();
        }
        if self.next_repaint.is_some_and(|t| t <= now) {
            self.next_repaint = None;
            self.redraw();
        }
        let wake = self.next_repaint.map_or(self.next_live_check, |t| t.min(self.next_live_check));
        el.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.profile.report();
        crate::chrome::quit();
        // Estado final, aunque no haya cambiado (el `cwd` de las shells sí puede); se espera a que el hilo lo escriba.
        self.save_state();
        if let Some((tx, handle)) = self.saver.take() {
            drop(tx);
            let _ = handle.join();
        }
        if let Some((tx, handle)) = self.mission_saver.take() {
            drop(tx);
            let _ = handle.join();
        }
        // Sin este socket, los hooks no esperan a nadie; el próximo Arusty lo vuelve a crear.
        // Solo si lo creó esta instancia: el de otro Arusty abierto (o una instancia de prueba) se queda.
        if self.hook_socket {
            let _ = std::fs::remove_file(crate::live::socket_path());
            let _ = std::fs::remove_file(crate::live::ctl_socket_path());
        }
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        if let Err(e) = self.init_gfx(el) {
            eprintln!("Arusty: no se pudo iniciar la ventana: {e}");
            el.exit();
            return;
        }
        // Si el gestor de usuario no contesta en 500 ms, los paneles arrancan sin scope.
        self.scope = self.scope_check.take().is_some_and(|rx| rx.recv_timeout(Duration::from_millis(500)).unwrap_or(false));
        // Windows no tiene cgroups: el lector suma el árbol de procesos de cada panel y no depende de `scope`.
        if self.scope || cfg!(windows) {
            self.spawn_resource_reader();
        }
        self.live.load_dir(&crate::live::state_dir());
        // Las copias de antes de cada cambio que guarda el hook se borran a los 7 días.
        if let Some(dir) = crate::live::before_dir() {
            std::thread::spawn(move || crate::live::prune_before(&dir, Duration::from_secs(7 * 86400), SystemTime::now()));
        }
        // Las imágenes de los transcripts que el chat copió a la caché se borran a los 30 días (vuelven al abrir su sesión).
        if let Some(dir) = crate::attach::image_cache_dir() {
            std::thread::spawn(move || crate::attach::prune_images(&dir, Duration::from_secs(30 * 86400), SystemTime::now()));
        }
        self.hook_socket = self.listen_hooks();
        if self.hook_socket {
            self.listen_ctl();
        }
        self.spawn_tail_reader();
        self.watch_rules();
        self.load_modules();
        self.load_recipes();
        self.spawn_env_watch();
        let proxy = Mutex::new(self.proxy.clone());
        self.sidebar = Some(Sidebar::new(self.db.clone(), move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Sessions));
        }));
        self.spawn_mission_saver();
        let cwd = std::env::current_dir().unwrap_or_else(|_| home());
        let restore_on = restore::enabled(
            self.config.restore,
            &self.first_command,
            std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()),
        ) && self.hook_socket; // sin el socket hay otro Arusty abierto: sus sesiones y su estado guardado son suyos
        let argv = std::mem::take(&mut self.first_command);
        // Depuración: `ARUSTY_ENTORNO_PRUEBA=<nombre>` abre la primera pestaña con ese entorno (capturas).
        let first_env = std::env::var("ARUSTY_ENTORNO_PRUEBA").ok();
        if !(restore_on && self.restore_saved()) && self.open_tab_with(&cwd, &argv, first_env).is_none() {
            el.exit();
            return;
        }
        // Sin restauración no hay guardado: una instancia de prueba o con `-e` nunca pisa el estado guardado.
        if restore_on {
            self.spawn_saver();
        }
        // Depuración: `ARUSTY_AGENT_MAP=<id de sesión>` abre el mapa de agentes al arrancar.
        if let Ok(id) = std::env::var("ARUSTY_AGENT_MAP") {
            self.open_agent_map(id);
        }
        // Depuración: `ARUSTY_ESTADISTICAS=1` abre «Estadísticas de uso» al arrancar; con un número mayor, la cierra a los
        // tantos segundos.
        if let Ok(v) = std::env::var("ARUSTY_ESTADISTICAS") {
            self.open_stats();
            self.stats_close = v.parse::<u64>().ok().filter(|&s| s > 1).map(|s| Instant::now() + Duration::from_secs(s));
        }
        // Prueba: `ARUSTY_MOVIL=1` arranca el puente del móvil al inicio y, solo con esta variable y si stderr es una
        // terminal, escribe su URL (con el token) en stderr para probarlo con curl. En una compilación de depuración con
        // `ARUSTY_MOVIL_ACEPTAR=1`, también si no lo es (Wine no da una terminal a una ventana).
        if std::env::var_os("ARUSTY_MOVIL").is_some() {
            self.phone_action();
            if let Some(b) = &self.phone {
                use std::io::IsTerminal;
                eprintln!("{}", crate::phone::stderr_line(&b.url, std::io::stderr().is_terminal() || app_phone::auto_accept()));
            }
        }
        // Depuración: `ARUSTY_INVENTARIO=<carpeta>` abre «Carga inicial» sobre esa carpeta al arrancar (relativa al cwd).
        if let Ok(dir) = std::env::var("ARUSTY_INVENTARIO") {
            self.open_inventory(cwd.join(dir));
        }
        // Depuración: `ARUSTY_FRIA=<id de sesión>` abre esa sesión en chat dividiendo la primera pestaña, en el cwd
        // actual, con la tarjeta de sesión fría aunque su caché no haya caducado (capturas).
        if let Ok(session) = std::env::var("ARUSTY_FRIA")
            && let Some(id) = self.open_chat(&cwd, Some(session.clone()), None, true, Agent::Claude)
        {
            self.watch_cold(id, session, true);
        }
        // Depuración: `ARUSTY_VISOR_CAMBIOS=<id de sesión>` abre el visor en modo Cambios al arrancar.
        if let Ok(id) = std::env::var("ARUSTY_VISOR_CAMBIOS") {
            self.open_changes(id);
            // `ARUSTY_VISOR_COMENTARIO=<línea>:<texto>`: abre un comentario en esa línea del diff (capturas).
            if let Some((line, text)) = std::env::var("ARUSTY_VISOR_COMENTARIO").ok().as_deref().and_then(|v| v.split_once(':'))
                && let (Ok(line), Some(v)) = (line.parse(), self.viewer.as_mut())
            {
                v.review.demo = Some((line, text.to_string()));
            }
            // `ARUSTY_VISOR_AGRUPAR=1`, con `ARUSTY_CHAT` de la misma sesión: pide los grupos al llegar los cambios y
            // despliega los avisos de otros ficheros (capturas).
            if let Some(v) = self.viewer.as_mut().filter(|_| std::env::var_os("ARUSTY_VISOR_AGRUPAR").is_some()) {
                (v.review.groups.demo, v.review.demo_others) = (true, true);
            }
        }
        // Depuración: `ARUSTY_VISOR_CONVERSACION=<id de sesión>` abre el visor en modo Conversación al arrancar.
        if let Ok(id) = std::env::var("ARUSTY_VISOR_CONVERSACION") {
            self.open_conversation(id);
        }
        // Depuración: `ARUSTY_CARPETA=<carpeta>` abre el visor en esa carpeta (relativa al cwd) y `ARUSTY_LIENZO=<dirección>`, el
        // Lienzo en esa dirección (`1`: sin ninguna; `ARUSTY_LIENZO_PRUEBA`, en `lienzo::Lienzo::play`).
        // Con `ARUSTY_CARPETA_FILTRO=<texto>`, ese texto en el filtro; con `ARUSTY_CARPETA_VISTA=<ajuste>` (`cuadricula`,
        // `sin-ocultos`, `fecha`, `al-reves`…), se ve así.
        if let Ok(dir) = std::env::var("ARUSTY_CARPETA") {
            let v = self.show_viewer();
            if let Ok(prefs) = std::env::var("ARUSTY_CARPETA_VISTA") {
                v.prefs = crate::explorer::Prefs::from_setting(&prefs);
            }
            v.open_folder(cwd.join(dir));
            v.demo(std::env::var("ARUSTY_CARPETA_FILTRO").ok(), None);
        }
        if let Ok(url) = std::env::var("ARUSTY_LIENZO") {
            let lienzo = self.open_lienzo();
            if url != "1" {
                lienzo.open(&url);
            }
        }
        // Depuración: `ARUSTY_MODULOS=1` abre el visor en modo Módulos al arrancar.
        if std::env::var_os("ARUSTY_MODULOS").is_some() {
            self.open_module_list();
        }
        // Depuración: `ARUSTY_VISOR=<ruta>[:línea]` abre el visor al arrancar.
        if let Ok(spec) = std::env::var("ARUSTY_VISOR") {
            let (path, line) = match spec.rsplit_once(':') {
                Some((p, l)) if l.parse::<u32>().is_ok() => (p, l.parse().ok()),
                _ => (spec.as_str(), None),
            };
            self.open_viewer(cwd.join(path), line);
            // `ARUSTY_VISOR_BUSCAR=<texto>`: la búsqueda del fichero, abierta con ese texto.
            if let Some(v) = self.viewer.as_mut() {
                v.demo(None, std::env::var("ARUSTY_VISOR_BUSCAR").ok());
            }
        }
        // Depuración: `ARUSTY_CHAT=<id de sesión>` abre esa sesión en chat dividiendo la primera pestaña, en el `cwd`
        // actual; `ARUSTY_CHAT_ENVIAR=<texto>` le envía ese texto en cuanto carga el historial.
        // Con `ARUSTY_CHAT_MARGEN=<texto>` marca ese texto en la conversación y abre su nota al margen.
        if let Ok(session) = std::env::var("ARUSTY_CHAT")
            && let Some(id) = self.open_chat(&cwd, Some(session), None, true, Agent::Claude)
        {
            if let (Ok(text), Some(chat)) = (std::env::var("ARUSTY_CHAT_MARGEN"), self.panes.get_mut(&id).and_then(Pane::chat_mut)) {
                chat.margin_probe(text);
            }
            // Con `---` en una línea, varios mensajes seguidos: del segundo en adelante entran en el turno en marcha.
            for text in std::env::var("ARUSTY_CHAT_ENVIAR").unwrap_or_default().split("\n---\n") {
                let actions = self.panes.get_mut(&id).and_then(Pane::chat_mut).map(|c| c.send_text(text)).unwrap_or_default();
                self.chat_actions(id, actions);
            }
            // `ARUSTY_MISION=1` abre la tarjeta «Sigue hasta que…»; `ARUSTY_MISION=<orden>|<encargo>|<$>` empieza esa misión.
            if let Ok(spec) = std::env::var("ARUSTY_MISION") {
                let actions = self.panes.get_mut(&id).and_then(Pane::chat_mut).map(|c| {
                    let mut f = spec.splitn(3, '|');
                    let (line, goal) = (f.next().unwrap_or_default(), f.next());
                    match goal {
                        Some(g) => c.mission_probe(line, g, f.next().unwrap_or("5")),
                        None => {
                            c.toggle_mission();
                            vec![]
                        }
                    }
                });
                self.chat_actions(id, actions.unwrap_or_default());
            }
            // `ARUSTY_CONTEXTO=1`: abre su ventana «Contexto» (capturas).
            if std::env::var_os("ARUSTY_CONTEXTO").is_some() {
                let actions = self.panes.get_mut(&id).and_then(Pane::chat_mut).map(ChatPane::toggle_context).unwrap_or_default();
                self.chat_actions(id, actions);
            }
        }
        // Depuración: `ARUSTY_CHAT_CODEX=<id de sesión o vacío>` abre un chat de Codex (esa sesión, que se carga ya, o una
        // nueva) dividiendo la primera pestaña; también con `ARUSTY_CHAT_ENVIAR`. Con `ARUSTY_CODEX_ACP`, otro agente.
        if let Ok(session) = std::env::var("ARUSTY_CHAT_CODEX")
            && let Some(id) = self.open_chat(&cwd, Some(session).filter(|s| !s.is_empty()), None, true, Agent::Codex)
        {
            let text = std::env::var("ARUSTY_CHAT_ENVIAR").ok();
            let actions = self
                .panes
                .get_mut(&id)
                .and_then(Pane::chat_mut)
                .map(|c| {
                    let mut a = c.load();
                    a.extend(text.map(|t| c.send_text(&t)).unwrap_or_default());
                    a
                })
                .unwrap_or_default();
            self.chat_actions(id, actions);
        }
        // Depuración: `ARUSTY_MODULO=<ruta a un .toml>` abre ese módulo en una pestaña nueva.
        if let Ok(path) = std::env::var("ARUSTY_MODULO") {
            self.open_module(&cwd.join(path));
        }
        // Depuración: `ARUSTY_RECETA=<ruta a un .md>` abre esa receta en una pestaña nueva.
        if let Ok(path) = std::env::var("ARUSTY_RECETA") {
            self.open_recipe(&cwd.join(path));
        }
        // Depuración: `ARUSTY_BUSCAR_SESIONES=<texto>` escribe ese texto en el buscador de la barra (y en las conversaciones).
        if let (Ok(q), Some(sb)) = (std::env::var("ARUSTY_BUSCAR_SESIONES"), self.sidebar.as_mut()) {
            sb.set_query(q);
        }
        // Depuración: `ARUSTY_PALETA=<texto>` abre la paleta de órdenes con ese texto.
        if let Ok(q) = std::env::var("ARUSTY_PALETA") {
            self.palette_open = Some((q, 0));
        }
        // Depuración: `ARUSTY_COPIAR=1` abre la lista de «Copiar rápido»; `ARUSTY_COPIAR=nuevo`, con su formulario.
        if let Some(v) = std::env::var_os("ARUSTY_COPIAR") {
            self.toggle_quick_copy(self.focused_id());
            if let Some(qc) = self.quick_copy.as_mut().filter(|_| v == "nuevo") {
                qc.form = Some(Default::default());
            }
        }
        // Depuración de las tareas en worktree, en cuanto estén leídos los proyectos: `ARUSTY_TAREA_NUEVA=<nombre>[:<encargo>]`
        // abre «Nueva tarea» rellena; `ARUSTY_TAREA_CREAR=<nombre>:<encargo>` la crea en el primer proyecto (como «Crear»);
        // `ARUSTY_TAREA=<proyecto>/<nombre>[:<acción>]` abre su tarjeta y, si se da, ejecuta `comprobar`, `diff`,
        // `fusionar` o `archivar` (las dos últimas solo abren su confirmación).
        {
            use crate::task_view::{Debug, TaskOp};
            let pair = |v: String| match v.split_once(':') {
                Some((a, b)) => (a.to_string(), b.to_string()),
                None => (v, String::new()),
            };
            if let Ok(v) = std::env::var("ARUSTY_TAREA_NUEVA") {
                let (name, prompt) = pair(v);
                self.tasks.debug(Debug::Form(name, prompt));
            }
            if let Ok(v) = std::env::var("ARUSTY_TAREA_CREAR") {
                let (name, prompt) = pair(v);
                self.tasks.debug(Debug::Create(name, prompt));
            }
            if let Ok(v) = std::env::var("ARUSTY_TAREA") {
                let (key, op) = pair(v);
                let op = match op.as_str() {
                    "comprobar" => Some(TaskOp::Check),
                    "diff" => Some(TaskOp::Diff),
                    "fusionar" => Some(TaskOp::Merge),
                    "archivar" => Some(TaskOp::Archive),
                    _ => None,
                };
                self.tasks.debug(Debug::Card(key, op));
            }
        }
        // Depuración: `ARUSTY_MARCAS=<órdenes>` las escribe en el panel con foco en cuanto su shell pinta el primer prompt
        // (`\n` es Enter); 2 s más tarde salta al prompt anterior e imprime en stderr los prompts, el `cwd` de OSC 7 y la
        // última salida.
        if let Ok(cmds) = std::env::var("ARUSTY_MARCAS") {
            let at = Instant::now() + Duration::from_secs(1);
            self.debug_marks = Some((at, Some(cmds)));
            self.next_repaint = Some(at);
        }
        // Depuración: `ARUSTY_SELECCION=<ms>` abre la selección rápida en el panel con foco a esos milisegundos.
        if let Some(ms) = std::env::var("ARUSTY_SELECCION").ok().and_then(|v| v.parse().ok()) {
            let at = Instant::now() + Duration::from_millis(ms);
            self.debug_quick_select = Some(at);
            self.next_repaint = Some(at);
        }
        // Depuración: `ARUSTY_BUSCAR=<texto>` abre la búsqueda con ese texto en el panel con foco.
        if let Ok(q) = std::env::var("ARUSTY_BUSCAR") {
            let at = Instant::now() + Duration::from_millis(1500);
            self.debug_search = Some((at, q));
            self.next_repaint = Some(at);
        }
        // Capturas: `ARUSTY_PESTANAS=n` abre `n` pestañas más (barra de pestañas llena).
        let extra: usize = std::env::var("ARUSTY_PESTANAS").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
        for _ in 0..extra {
            self.open_tab(&cwd, &argv);
        }
        // Medición: `ARUSTY_BENCH_PANES=n` abre `n` paneles en total, repartidos en dos pestañas.
        let bench: usize = std::env::var("ARUSTY_BENCH_PANES").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
        for i in 1..bench {
            if i == bench / 2 {
                self.open_tab(&cwd, &argv);
            } else {
                self.split(if i % 2 == 0 { Dir::Vertical } else { Dir::Horizontal });
            }
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        let event = match event {
            UserEvent::Pane(e) => e,
            UserEvent::Sessions => {
                self.sync_changes_session();
                self.check_cold();
                self.poll_cold();
                return self.redraw();
            }
            UserEvent::Hook(e) => return self.on_hook(*e),
            UserEvent::Ctl(c) => return self.on_ctl(*c),
            UserEvent::Switch(id) => return self.finish_switch(id),
            UserEvent::QuickCopy | UserEvent::Stats | UserEvent::Envs => return self.redraw(),
            UserEvent::Lienzo => {
                // Lo que pide Claude se hace aunque la ventana no se esté pintando.
                if let Some(l) = self.viewer.as_mut().and_then(|v| v.lienzo.as_mut()) {
                    l.tend();
                }
                return self.redraw();
            }
            UserEvent::Tasks => return self.poll_tasks(),
            UserEvent::Recipe(id) => return self.on_recipe(id),
            UserEvent::Rules(rules, errors) => return self.set_rules(rules, errors),
            UserEvent::PhoneEnded(generation, last) => return self.phone_ended(generation, last),
            UserEvent::Module(id) => {
                // La pestaña lleva el `nombre` del módulo, que se conoce al leer su fichero.
                let mut entered = vec![];
                if let Some(p) = self.panes.get_mut(&id)
                    && let Some(m) = p.module_mut()
                {
                    // Suelta el botón acabado aunque el panel no esté a la vista.
                    m.poll();
                    entered = std::mem::take(&mut m.shared().transitions);
                    p.label = m.name();
                }
                for (module, block, state) in entered {
                    self.fire_rules(crate::rules::Fact::Block { module, block, state });
                }
                return self.redraw();
            }
            UserEvent::Chat(id) => {
                let actions = self.panes.get_mut(&id).and_then(Pane::chat_mut).map(ChatPane::poll).unwrap_or_default();
                return self.chat_actions(id, actions);
            }
            UserEvent::Resources(list) => {
                if std::env::var_os("ARUSTY_DEBUG_FRAMES").is_some() {
                    eprintln!("recursos: {list:?}");
                }
                self.resources = list.into_iter().collect();
                let by_session = self
                    .panes
                    .iter()
                    .filter_map(|(id, p)| Some((p.session_id.clone()?, crate::resources::format(self.resources.get(id)?))))
                    .collect();
                if self.sidebar.as_mut().is_some_and(|sb| sb.set_resources(by_session)) && self.sidebar_visible {
                    self.redraw();
                }
                return;
            }
            UserEvent::Interrupted(list) => {
                let mut changed = false;
                for (session, since) in list {
                    changed |= self.live.mark_interrupted(&session, since);
                }
                if changed {
                    self.redraw();
                }
                return;
            }
            UserEvent::Focus(session, token) => {
                if let Some(w) = self.window() {
                    #[cfg(windows)]
                    w.set_minimized(false);
                    w.focus_window(); // en Wayland no hace nada: hace falta `activate` con el token
                    #[cfg(unix)]
                    if let Some(t) = token
                        && let Err(e) = crate::activate::activate(w, &t)
                    {
                        eprintln!("aviso: no se pudo activar la ventana: {e}");
                    }
                    #[cfg(windows)]
                    let _ = token;
                }
                self.focus_session(&session);
                return self.redraw();
            }
        };
        if std::env::var_os("ARUSTY_DEBUG_FRAMES").is_some() {
            eprintln!("evento: {event:?}");
        }
        match event {
            PaneEvent::Wakeup(_) => {
                self.profile.output_arrived();
                self.redraw();
            }
            PaneEvent::Title(id, title) => {
                if let Some(p) = self.panes.get_mut(&id) {
                    p.title = title;
                }
                self.redraw();
            }
            // Tras `Ctrl+Shift+J` el terminal anterior también avisa al salir: el panel sigue, ahora con otro cuerpo.
            PaneEvent::Exit(id) if self.panes.get(&id).is_some_and(|p| p.term().is_none()) => {}
            PaneEvent::Exit(id) => {
                // Un `aws sso login` que acaba cambia la caducidad SSO: que el hilo la relea ya.
                self.nudge_envs();
                self.close_pane(id, el)
            }
            PaneEvent::ClipboardStore(id, text) => {
                if input::accept_osc52(id, self.focused_id(), self.focused, text.len()) {
                    self.copy(text, false);
                }
            }
            PaneEvent::Finished(id, f) => self.notify_finished(id, &f),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        // Con la confirmación de `Ctrl+Shift+J` abierta, el teclado es solo suyo: `Esc` cancela, Enter cambia y
        // ninguna tecla llega a un panel (un `Esc` en el chat o en la consola cortaría el turno que se quería salvar).
        if let Some(id) = self.confirm_switch
            && let WindowEvent::KeyboardInput { event: key, .. } = &event
        {
            if key.state == ElementState::Pressed
                && let Some(yes) = input::confirm_key(&key.logical_key)
            {
                self.confirm_switch = None;
                if yes {
                    self.toggle_chat(id, true);
                }
                self.redraw();
            }
            return;
        }
        if self.confirm_switch.is_some() && matches!(event, WindowEvent::Ime(_)) {
            return;
        }
        // Con «Seguir con la cuenta» abierta, ninguna tecla llega a un panel; `Esc` cancela y no envía nada.
        if self.confirm_continue.is_some() && matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_)) {
            if let WindowEvent::KeyboardInput { event: key, .. } = &event
                && key.state == ElementState::Pressed
                && input::confirm_key(&key.logical_key) == Some(false)
            {
                self.confirm_continue = None;
                self.redraw();
            }
            return;
        }
        // Con el foco en la página del Lienzo, el teclado es suyo, menos los atajos de Arusty: no le llegan. `Copiar` y `Pegar`
        // actúan en la página.
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && event.state == ElementState::Pressed
            && self.gfx.as_ref().is_some_and(|g| g.egui.memory(|m| m.has_focus(crate::lienzo::page_id()) || m.has_focus(crate::mockup::keys_id())))
            && self.shortcut(&event.logical_key)
        {
            if self.exit_requested {
                el.exit();
            }
            return;
        }
        let Some(g) = self.gfx.as_mut() else { return };
        // El teclado es del panel salvo que un widget de egui (el buscador) tenga el foco. Si egui recibiera
        // `Tab` con el foco en el panel, lo usaría para mover el foco entre sus widgets.
        let keyboard = matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_));
        // Con el foco en el visor, solo se quedan en él el desplazamiento y copiar (`input::viewer_keeps`).
        // Otra tecla (`Esc` incluido) le quita el foco y va al panel en este mismo evento.
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && event.state == ElementState::Pressed
            // Una tecla que se mantiene pulsada es de quien recibió la primera: el `Enter` que abre un fichero o el `Esc` que
            // quita un filtro no pueden acabar, repetidos, contestando un permiso o parando al agente.
            && !event.repeat
            && g.egui.memory(|m| m.has_focus(crate::viewer::focus_id()))
            && !input::viewer_keeps(&event.logical_key, self.mods, viewer_selection(&g.egui), self.viewer.as_ref().map_or(input::Keeps::Text, Viewer::keeps))
        {
            g.egui.memory_mut(|m| m.surrender_focus(crate::viewer::focus_id()));
            g.window.request_redraw();
        }
        // Con el foco en la barra de búsqueda (o la paleta): `Ctrl+C` la cierra y llega al programa en este
        // mismo evento (`input::overlay_keeps`); `Esc` la cierra y no llega (egui borra el foco al recibir
        // `Esc`, así que solo aquí se sabe que lo tenía); `Tab` no hace nada (no debe sacar el foco del campo).
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && event.state == ElementState::Pressed
            && let Some(id) = overlay_ids().into_iter().find(|id| g.egui.memory(|m| m.has_focus(*id)))
        {
            let key = &event.logical_key;
            let esc = matches!(key, Key::Named(NamedKey::Escape));
            if esc || !input::overlay_keeps(key, self.mods) {
                g.egui.memory_mut(|m| m.surrender_focus(id));
                if id == palette_id() {
                    self.palette_open = None;
                } else {
                    self.search = None;
                }
                g.window.request_redraw();
                if esc {
                    return;
                }
            } else if matches!(key, Key::Named(NamedKey::Tab)) && !self.mods.ctrl && !self.mods.alt {
                return;
            } else if actions::from_key_in_field(key, self.mods).is_some() {
                // Un atajo de Arusty (`Ctrl+Shift+P` cierra la paleta, `Ctrl+Shift+F` vuelve a la búsqueda…) no se escribe en el campo.
                self.shortcut(key);
                if self.exit_requested {
                    el.exit();
                }
                return;
            }
        }
        // `Esc` con la lista de «Copiar rápido» abierta cierra su formulario o, sin él, la lista. No llega al panel.
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && event.state == ElementState::Pressed
            && matches!(event.logical_key, Key::Named(NamedKey::Escape))
            && let Some(qc) = self.quick_copy.as_mut()
        {
            if qc.form.take().is_none() {
                self.quick_copy = None;
            }
            g.egui.memory_mut(|m| m.stop_text_input());
            g.window.request_redraw();
            return;
        }
        // `Esc` con la tarjeta de una tarea o «Nueva tarea» abiertas: cierra la confirmación, corta la orden en marcha
        // o cierra la ventana (`Tasks::escape`). No llega al panel.
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && event.state == ElementState::Pressed
            && matches!(event.logical_key, Key::Named(NamedKey::Escape))
            && self.tasks.escape()
        {
            g.egui.memory_mut(|m| m.stop_text_input());
            g.window.request_redraw();
            return;
        }
        // `Esc` con el cuadro de escribir de un chat enfocado corta el turno; no llega a egui, que soltaría el foco.
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && event.state == ElementState::Pressed
            && matches!(event.logical_key, Key::Named(NamedKey::Escape))
            && !self.mods.ctrl
            && !self.mods.shift
            && !self.mods.alt
            && let Some(id) = self.tabs.get(self.active).map(|t| t.focus)
            && g.egui.memory(|m| m.has_focus(crate::chat_view::input_id(id)))
            && let Some(chat) = self.panes.get_mut(&id).and_then(Pane::chat_mut)
        {
            if chat.escape()
                && let Some(s) = self.panes.get(&id).and_then(|p| p.session_id.clone())
            {
                self.live.on_key(&s, crate::live::LiveKey::Interrupt, crate::live::now_ms());
            }
            self.redraw();
            return;
        }
        if keyboard && !g.egui.egui_wants_keyboard_input() {
            if let WindowEvent::KeyboardInput { event, .. } = &event
                && event.state == ElementState::Pressed
            {
                if self.quick_select_key(&event.logical_key) {
                } else if self.shortcut(&event.logical_key) {
                    if self.exit_requested {
                        el.exit();
                    }
                } else if !matches!(event.logical_key, Key::Named(NamedKey::Super)) {
                    self.key_to_pane(event);
                }
            }
            return;
        }
        let response = g.egui_state.on_window_event(&g.window, &event);
        // egui-winit pide repintar también al recibir `RedrawRequested`: hacerle caso redibuja sin parar.
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            g.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                g.surface_config.width = size.width.max(1);
                g.surface_config.height = size.height.max(1);
                g.surface.configure(&g.device, &g.surface_config);
                g.window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => self.set_font_pt(self.font_pt),
            WindowEvent::Focused(f) => {
                self.focused = f;
                self.redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                // Pulsar o soltar `Ctrl` muestra o quita el subrayado del enlace bajo el ratón.
                if s.control_key() != self.mods.ctrl {
                    self.redraw();
                }
                self.mods = Mods { ctrl: s.control_key(), shift: s.shift_key(), alt: s.alt_key() };
            }
            // Con un widget de egui enfocado, los atajos de Arusty siguen funcionando.
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let exit = self.shortcut(&event.logical_key) && self.exit_requested;
                if exit {
                    el.exit();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let s = self.ppp();
                self.mouse_move(Pos2::new(position.x as f32 / s, position.y as f32 / s));
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let over = self.over_term();
                self.mouse_button(state, button, over);
            }
            WindowEvent::MouseWheel { delta, .. } if self.over_term() => self.mouse_wheel(delta),
            WindowEvent::DroppedFile(path) => {
                let id = self.pane_at(self.cursor).map(|(id, _)| id).or(self.focused_id());
                // Sobre un chat, el fichero se adjunta al próximo mensaje; sobre un terminal, se escribe su ruta.
                if let Some(chat) = id.and_then(|id| self.panes.get_mut(&id)).and_then(Pane::chat_mut) {
                    chat.attach(path);
                    self.redraw();
                } else if let Some(pane) = id.and_then(|id| self.panes.get(&id)).and_then(Pane::term) {
                    pane.write(input::dropped_path(&path).into_bytes());
                }
            }
            WindowEvent::RedrawRequested => {
                self.frame();
                if self.exit_requested {
                    el.exit();
                }
            }
            _ => {}
        }
    }
}

/// Depuración: `ARUSTY_RATON=x,y[,ms]` pone el ratón de egui en ese punto y, con `ms`, hace un clic ahí a esos milisegundos del
/// arranque. Para capturar lo que sale al pasar por un dibujo o al señalarlo.
fn probe_mouse(raw: &mut egui::RawInput) {
    static AT: std::sync::LazyLock<Option<Vec<f32>>> = std::sync::LazyLock::new(|| std::env::var("ARUSTY_RATON").ok()?.split(',').map(|v| v.trim().parse().ok()).collect());
    static STEP: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let Some([x, y, rest @ ..]) = AT.as_deref() else { return };
    let pos = Pos2::new(*x, *y);
    // Después se deja quieto: el texto de ayuda sale con el ratón parado.
    if raw.time.is_none_or(|t| t * 1000.0 < rest.first().map_or(5000.0, |ms| *ms as f64 + 200.0)) {
        raw.events.push(egui::Event::PointerMoved(pos));
    }
    if rest.first().is_some_and(|ms| raw.time.is_some_and(|t| t * 1000.0 >= *ms as f64)) {
        let step = STEP.fetch_add(1, std::sync::atomic::Ordering::Relaxed).min(2);
        if step < 2 {
            raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: step == 0, modifiers: Default::default() });
        } else {
            STEP.store(2, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Lado de cada color de la muestra de un tema en el menú «Apariencia» (con `LINE` de hueco entre colores).
const SWATCH: f32 = 10.0;
/// Alto máximo de la lista de fuentes del menú «Apariencia».
const FONT_LIST_H: f32 = S2 * 40.0;
/// Ancho de la barra lateral: al arrancar y límites al arrastrar su borde.
const SIDEBAR_W: f32 = 270.0;
const SIDEBAR_MIN_W: f32 = 220.0;
const SIDEBAR_MAX_W: f32 = 560.0;
/// Ancho mínimo del visor.
const VIEWER_MIN_W: f32 = S2 * 30.0;
/// Alto de la barra de pestañas.
const TAB_BAR_H: f32 = 30.0;
/// Ancho del campo de la búsqueda en el historial.
const SEARCH_W: f32 = 220.0;

/// Ancho de la lista de «Copiar rápido».
const QUICK_COPY_W: f32 = S2 * 28.0;
/// Ancho de la lista en «Píxel».
const QUICK_COPY_PIXEL_W: f32 = S2 * 32.0;

/// Ancho inicial de la barra lateral, en puntos. Depuración: `ARUSTY_BARRA=<puntos>` lo fija. Se lee una vez.
static SIDEBAR_START_W: std::sync::LazyLock<f32> =
    std::sync::LazyLock::new(|| std::env::var("ARUSTY_BARRA").ok().and_then(|v| v.parse().ok()).unwrap_or(SIDEBAR_W));
/// Tiempo que el botón de «Copiar rápido» dice «Copiado» tras copiar.
const COPIED_FOR: Duration = Duration::from_millis(1500);

/// Campos de texto de las superposiciones sobre los paneles: la barra de búsqueda y la paleta.
fn overlay_ids() -> Vec<egui::Id> {
    vec![search::focus_id(), palette_id()]
}

/// Identificador del campo de texto de la paleta en la memoria de egui.
fn palette_id() -> egui::Id {
    egui::Id::unique("paleta")
}

/// Copia una textura de la ventana a un PPM (RGB sin comprimir). Solo para `ARUSTY_SCREENSHOT`.
fn save_ppm(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture, format: wgpu::TextureFormat, path: &Path) {
    let (w, h) = (tex.width(), tex.height());
    let row = (w * 4).div_ceil(256) * 256;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("captura"),
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        tex.size(),
    );
    queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let Ok(data) = buf.slice(..).get_mapped_range() else {
        eprintln!("aviso: no se pudo leer la captura");
        return;
    };
    let bgra = matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            let i = (y * row + x * 4) as usize;
            let px = &data[i..i + 4];
            out.extend(if bgra { [px[2], px[1], px[0]] } else { [px[0], px[1], px[2]] });
        }
    }
    if let Err(e) = std::fs::write(path, out) {
        eprintln!("aviso: no se pudo guardar la captura en {}: {e}", path.display());
    }
}

/// API local (`ctl.rs`): el socket de control y las respuestas del hilo principal.
impl App {
    /// Crea `arusty-ctl.sock` (en Windows, su named pipe) y pasa cada petición al bucle principal. Solo lo llama la
    /// instancia que creó el socket de hooks.
    fn listen_ctl(&self) {
        let path = crate::live::ctl_socket_path();
        let proxy = Mutex::new(self.proxy.clone());
        let send = move |call| {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Ctl(Box::new(call))));
        };
        if let Err(e) = crate::ctl::listen(&path, send) {
            eprintln!("aviso: sin API local ({}: {e})", path.display());
        }
    }

    fn on_ctl(&mut self, call: crate::ctl::CtlCall) {
        use crate::ctl::Op;
        let reply = match call.op {
            Op::Sessions { .. } | Op::Status { .. } | Op::Modules { .. } => crate::ctl::answer_read(&call.op, &self.ctl_snapshot()),
            Op::Notify { text, session } => self.ctl_notify(&call.peer, &text, session.as_deref()),
            Op::Conversation { session, from } => match self.ctl_conversation(&session, from, call.reply.clone()) {
                Ok(()) => return,
                Err(r) => r,
            },
            // Escrituras: una tarjeta que espera el clic (salvo lo que llega por el descriptor del puente del móvil). La
            // respuesta sale de `answer_proposal`.
            Op::Send { session, text } => match self.ctl_send(&call.peer, &session, &text, call.phone, call.reply.clone()) {
                Ok(()) => return,
                Err(r) => r,
            },
            Op::PhoneLogin { ip, agent } => match self.phone_login(ip, agent, call.reply.clone()) {
                None => return,
                Some(r) => r,
            },
            // El móvil empieza a mirar: la lista al día. Lo demás lo contesta el hilo del canal (`ctl::dispatch_phone`).
            Op::PhoneWatch { .. } | Op::PhoneOlder { .. } => {
                self.publish_phone();
                crate::ctl::Reply::good(serde_json::Value::Null)
            }
            Op::PhoneEnd => self.phone_session_ended(),
            Op::PhoneAddress { url } => self.phone_address(url),
            Op::OpenChat { dir, account, model, message } => {
                let chat = crate::proposal::NewChat { dir: dir.into(), account, model, message };
                match self.ctl_open_chat(&call.peer, chat, call.reply.clone()) {
                    Ok(()) => return,
                    Err(r) => r,
                }
            }
        };
        let _ = call.reply.send(reply);
    }

    /// Si la API puede dejar otra propuesta de `origin`: una por origen y `proposal::MAX` en total.
    fn ctl_room(&mut self, origin: &str) -> Result<(), crate::ctl::Reply> {
        self.expire_proposals();
        if self.proposals.has_origin(origin) {
            return Err(crate::ctl::Reply::bad("ya hay una propuesta tuya esperando"));
        }
        if self.proposals.len() >= crate::proposal::MAX {
            return Err(crate::ctl::Reply::bad(format!("hay {} propuestas sin contestar en Arusty", crate::proposal::MAX)));
        }
        Ok(())
    }

    /// `conversacion`: resuelve la sesión entre las de la barra lateral y lee su transcript en un hilo, que contesta.
    fn ctl_conversation(&self, prefix: &str, from: usize, reply: std::sync::mpsc::Sender<crate::ctl::Reply>) -> Result<(), crate::ctl::Reply> {
        use crate::live::{Status, WaitReason};
        let ids: Vec<&str> = self.sidebar.as_ref().map(|sb| sb.sessions().iter().map(|s| s.id.as_str()).collect()).unwrap_or_default();
        let id = crate::ctl::resolve_session(prefix, &ids).map_err(crate::ctl::Reply::bad)?;
        // Como la vista «Conversación»: el turno se cierra cuando la sesión deja de correr.
        let now = SystemTime::now();
        let closed = !matches!(self.live.status(&id, now, now), Status::Running { .. } | Status::Waiting(WaitReason::Permission(_)));
        std::thread::spawn(move || {
            let _ = reply.send(crate::ctl::read_conversation(&sessions::Roots::default_for_home(), &id, from, closed));
        });
        Ok(())
    }

    /// `enviar`: tarjeta de propuesta en el panel de la sesión, con «Mensaje de <origen>, vía Arusty:» delante. Solo
    /// llega a sesiones con panel en Arusty. Desde el puente del móvil (`phone`), se envía ya (`ctl_phone_send`).
    fn ctl_send(&mut self, peer: &crate::ctl::Peer, prefix: &str, text: &str, phone: bool, reply: std::sync::mpsc::Sender<crate::ctl::Reply>) -> Result<(), crate::ctl::Reply> {
        use crate::ctl::Reply;
        // Sin repetidos: una sesión en dos paneles haría ambiguo su prefijo.
        let open: Vec<&str> = self.panes.values().filter_map(|p| p.session_id.as_deref()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        let session = crate::ctl::resolve_session(prefix, &open).map_err(|e| Reply::bad(format!("{e} (enviar solo llega a sesiones abiertas en Arusty)")))?;
        let id = layout::pane_order(&self.tabs, self.active).into_iter().find(|id| self.panes.get(id).and_then(|p| p.session_id.as_deref()) == Some(session.as_str()));
        let Some(id) = id else { return Err(Reply::bad("la sesión no tiene panel en Arusty")) };
        if phone {
            let _ = reply.send(self.ctl_phone_send(id, &session, text));
            return Ok(());
        }
        let (origin, _) = self.ctl_origin(peer);
        self.ctl_room(&origin)?;
        let p = crate::proposal::Proposal { reply: Some((reply, Instant::now())), ..crate::proposal::Proposal::new(origin.clone(), Some(id), format!("Mensaje de {origin}, vía Arusty:\n{text}")) };
        self.proposals.push(p);
        if !self.in_view(&session) {
            self.live.mark_unseen(&session);
            let to = self.sidebar.as_ref().and_then(|sb| sb.title_of(&session)).unwrap_or("Sesión").to_string();
            self.notify_titled("Arusty · API local".into(), format!("{origin} propone un mensaje a «{to}»"), Some(&session));
        }
        self.redraw();
        Ok(())
    }

    /// `enviar` desde el puente del móvil: sin tarjeta, tal cual lo escribió el usuario. En un chat de Claude pone antes el
    /// modo `auto` (`ChatPane::ensure_auto`); en una consola escribe el texto y Enter sin tocar el modo, y solo si la
    /// sesión espera su turno (`phone_console_ready`). Lo apunta en `ctl.log` con origen «móvil» y lo avisa con una
    /// notificación.
    fn ctl_phone_send(&mut self, id: PaneId, session: &str, text: &str) -> crate::ctl::Reply {
        use crate::ctl::Reply;
        let Some(pane) = self.panes.get_mut(&id) else { return Reply::bad("la sesión no tiene panel en Arusty") };
        let mode = if let Some(chat) = pane.chat_mut() {
            let mode = if chat.ensure_auto() { "auto" } else { "sin cambiar (codex)" };
            let actions = chat.send_external(text);
            self.chat_actions(id, actions);
            mode
        } else if let Some(t) = pane.term() {
            let now = SystemTime::now();
            if let Err(e) = phone_console_ready(&self.live.status(session, now, now)) {
                return Reply::bad(e);
            }
            t.term.lock().scroll_display(Scroll::Bottom);
            let mut bytes = crate::review::pty_bytes(text, t.mode().contains(TermMode::BRACKETED_PASTE));
            bytes.push(b'\r');
            t.write(bytes);
            "sin cambiar (consola)"
        } else {
            return Reply::bad("el panel de la sesión no es un chat ni una consola");
        };
        self.ctl_log(crate::ctl::PHONE, "enviar", session, text, "enviado");
        let to = self.sidebar.as_ref().and_then(|sb| sb.title_of(session)).unwrap_or(session).to_string();
        self.notify_titled("Arusty · móvil".into(), format!("Desde el móvil: «{to}»"), Some(session));
        self.redraw();
        Reply::good(serde_json::json!({ "resultado": "enviado", "modo": mode }))
    }

    /// `abrir_chat`: tarjeta sin panel en lo alto de la zona de paneles (`proposal_area`).
    fn ctl_open_chat(&mut self, peer: &crate::ctl::Peer, mut chat: crate::proposal::NewChat, reply: std::sync::mpsc::Sender<crate::ctl::Reply>) -> Result<(), crate::ctl::Reply> {
        let (origin, _) = self.ctl_origin(peer);
        self.ctl_room(&origin)?;
        chat.message = chat.message.map(|m| format!("Mensaje de {origin}, vía Arusty:\n{m}"));
        let account = chat.account.map(|n| match self.sidebar.as_ref().and_then(|sb| sb.account_short(n)) {
            Some(name) => format!("{n} ({name})"),
            None => n.to_string(),
        });
        let mut text = format!("Carpeta: {}\nCuenta: {}\nModelo: {}\nModo: default (pide permiso para cada herramienta)", chat.dir.display(), account.as_deref().unwrap_or("la global"), chat.model.as_deref().unwrap_or("el de siempre"));
        if let Some(m) = &chat.message {
            text += &format!("\nPrimer mensaje:\n{m}");
        }
        let p = crate::proposal::Proposal { new_chat: Some(chat), reply: Some((reply, Instant::now())), ..crate::proposal::Proposal::new(origin.clone(), None, text) };
        self.proposals.push(p);
        if !self.focused {
            self.notify_titled("Arusty · API local".into(), format!("{origin} quiere abrir un chat"), None);
        }
        self.redraw();
        Ok(())
    }

    /// Contesta a la conexión de la API que espera `p` (las de las reglas no esperan) y lo apunta en `ctl.log`.
    fn answer_proposal(&self, p: &crate::proposal::Proposal, result: Result<serde_json::Value, &str>) {
        if p.reply.is_none() {
            return;
        }
        let (op, target) = match (&p.new_chat, p.pane) {
            (Some(c), _) => ("abrir_chat", c.dir.display().to_string()),
            (None, pane) => ("enviar", pane.and_then(|id| self.panes.get(&id)?.session_id.clone()).unwrap_or_default()),
        };
        let word = match &result {
            Ok(d) => d.get("resultado").and_then(|r| r.as_str()).unwrap_or("abierto").to_string(),
            Err(e) if *e == crate::ctl::REJECTED => "rechazado".into(),
            Err(e) => e.to_string(),
        };
        self.ctl_log(&p.origin, op, &target, &p.text, &word);
        p.answer(match result {
            Ok(d) => crate::ctl::Reply::good(d),
            Err(e) => crate::ctl::Reply::bad(e),
        });
    }

    /// Quita las propuestas de la API que pasaron su `TTL`: su conexión recibe `ctl::NO_ANSWER`.
    fn expire_proposals(&mut self) {
        let old = self.proposals.expire(Instant::now());
        for p in &old {
            let (op, target) = if p.new_chat.is_some() { ("abrir_chat", "-") } else { ("enviar", "-") };
            self.ctl_log(&p.origin, op, target, &p.text, "sin respuesta");
        }
        if !old.is_empty() {
            self.redraw();
        }
    }

    /// Tarjeta de `abrir_chat` arriba, en el centro de la zona de paneles: «Chat nuevo propuesto», «De <origen>», los datos
    /// del chat y «Abrir» y «Descartar». «Abrir» crea el chat en una pestaña nueva, en modo `default`.
    fn proposal_area(&mut self, ctx: &egui::Context) {
        let n = self.proposals.count_for(None);
        let Some(p) = self.proposals.first_for(None) else { return };
        let shown = *p.shown_at.get_or_insert_with(Instant::now);
        let (title, extra, text) = ("Chat nuevo propuesto".to_string(), crate::chat_view::counts(p, n), p.text.clone());
        let origin = p.origin.clone();
        let (theme, pal) = (&self.config.theme, &self.palette);
        let look = crate::skins::look(self.chat_skin, theme, pal);
        let area = self.term_area;
        let w = area.width().min(PROPOSAL_AREA_W);
        let mut choice = None;
        egui::Area::new(egui::Id::unique("propuesta-chat"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(area.center().x - w / 2.0, area.min.y + PANE_PAD + S2))
            .show(ctx, |ui| {
                ui.set_width(w);
                egui::Frame::NONE.fill(crate::viewer::rgb(look.bg)).corner_radius(RADIUS).show(ui, |ui| {
                    choice = crate::chat_view::proposal_card(ui, (theme, pal, &look), &title, Some(&origin), &extra, &text, area.height() / 2.0, &["Abrir", "Descartar"], Some(shown));
                });
            });
        let Some(i) = choice else { return };
        let Some(p) = self.proposals.take(None) else { return };
        if i == 1 {
            return self.answer_proposal(&p, Err(crate::ctl::REJECTED));
        }
        let Some(c) = p.new_chat.clone() else { return };
        let Some(id) = self.open_chat(&c.dir, None, c.account, false, Agent::Claude) else {
            return self.answer_proposal(&p, Err("no se pudo abrir el chat"));
        };
        let mut actions = vec![];
        let session = self.panes.get(&id).and_then(|p| p.session_id.clone()).unwrap_or_default();
        if let Some(chat) = self.panes.get_mut(&id).and_then(Pane::chat_mut) {
            chat.set_launch_mode("default");
            if let Some(m) = &c.model {
                chat.set_model(m);
            }
            if let Some(m) = &c.message {
                actions = chat.send_external(m);
            }
        }
        self.chat_actions(id, actions);
        self.answer_proposal(&p, Ok(serde_json::json!({ "sesion": session })));
        ctx.request_repaint();
    }

    /// Sesiones de la barra lateral y módulos abiertos, en datos simples. Recorre las sesiones una vez por petición.
    fn ctl_snapshot(&self) -> crate::ctl::Snapshot {
        let now = SystemTime::now();
        let ms = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let sessions = self.sidebar.as_ref().map_or_else(Vec::new, |sb| {
            sb.sessions()
                .iter()
                .map(|s| {
                    let pane = self.panes.values().find(|p| p.session_id.as_deref() == Some(s.id.as_str()));
                    crate::ctl::SessionInfo {
                        id: s.id.clone(),
                        title: sb.title_of(&s.id).unwrap_or(&s.title).to_string(),
                        project: s.project.clone(),
                        agent: s.agent.name().to_string(),
                        status: crate::live::label(&self.live.status(&s.id, s.last_activity, now)),
                        since: self.live.since(&s.id).unwrap_or(0).max(ms(s.last_activity)),
                        account: pane.and_then(|p| p.account.clone()),
                        open: pane.is_some(),
                        preview: s.preview.clone(),
                    }
                })
                .collect()
        });
        let modules = self
            .panes
            .values()
            .filter_map(Pane::module)
            .map(|m| {
                let name = m.name();
                let sh = m.shared();
                crate::ctl::ModuleInfo {
                    name,
                    error: sh.error.clone().or_else(|| sh.module.as_ref().err().filter(|e| !e.is_empty()).cloned()),
                    read_secs: sh.read_at.map(|t| t.elapsed().as_secs()),
                    blocks: sh.blocks.iter().map(crate::modules::block_json).collect(),
                }
            })
            .collect();
        crate::ctl::Snapshot { sessions, modules }
    }

    /// Texto del origen de una petición y su clave para los topes (`ctl::origin`).
    fn ctl_origin(&self, peer: &crate::ctl::Peer) -> (String, u32) {
        let session = peer.agent.and_then(|pid| self.live.pid_session(pid)).and_then(|s| self.sidebar.as_ref()?.title_of(s));
        let pane = self.panes.values().find(|p| peer.chain.contains(&p.child_pid)).map(|p| (p.child_pid, if p.title.is_empty() { p.label.as_str() } else { p.title.as_str() }));
        crate::ctl::origin(peer, session, pane)
    }

    /// `notificar`: título «Arusty · <origen>», con «Ir» si lleva sesión; como mucho `NOTIFY_PER_MIN` por origen.
    fn ctl_notify(&mut self, peer: &crate::ctl::Peer, text: &str, session: Option<&str>) -> crate::ctl::Reply {
        use crate::ctl::Reply;
        let session = match session {
            None => None,
            Some(prefix) => {
                let ids: Vec<&str> = self.sidebar.as_ref().map(|sb| sb.sessions().iter().map(|s| s.id.as_str()).collect()).unwrap_or_default();
                match crate::ctl::resolve_session(prefix, &ids) {
                    Ok(id) => Some(id),
                    Err(e) => return Reply::bad(e),
                }
            }
        };
        let (origin, key) = self.ctl_origin(peer);
        let allowed = self.ctl_notify.allow(key, crate::ctl::NOTIFY_PER_MIN, Duration::from_secs(60), Instant::now());
        self.ctl_log(&origin, "notificar", session.as_deref().unwrap_or("-"), text, if allowed { "enviado" } else { "tope" });
        if !allowed {
            return Reply::bad(format!("tope de {} notificaciones por minuto", crate::ctl::NOTIFY_PER_MIN));
        }
        let title = format!("Arusty · {origin}");
        self.notify_titled(title, text.to_string(), session.as_deref());
        Reply::good(serde_json::json!({}))
    }

    /// Añade una línea a `ctl.log` (junto a la base de datos, 0600) en un hilo.
    fn ctl_log(&self, origin: &str, op: &str, target: &str, text: &str, result: &str) {
        let at = chrono::Local::now().format("%F %T").to_string();
        let line = crate::ctl::log_line(&at, origin, op, target, text, result);
        let path = self.db.with_file_name("ctl.log");
        std::thread::spawn(move || {
            use std::io::Write;
            let written = crate::plataforma::private(std::fs::OpenOptions::new().create(true).append(true)).open(&path).and_then(|mut f| f.write_all(line.as_bytes()));
            if let Err(err) = written {
                eprintln!("aviso: no se pudo apuntar en {}: {err}", path.display());
            }
        });
    }
}

/// Un mensaje del móvil a una consola se escribe con Enter: solo si Claude terminó su turno y espera un mensaje. Con
/// otro estado, el texto caería en la shell (y se ejecutaría) o en un diálogo de permiso (y lo contestaría).
fn phone_console_ready(status: &crate::live::Status) -> Result<(), &'static str> {
    use crate::live::{Status, WaitReason};
    match status {
        Status::Waiting(WaitReason::YourTurn) => Ok(()),
        _ => Err("la sesión no está esperando un mensaje en la consola"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn el_movil_solo_escribe_en_una_consola_que_espera_su_turno() {
        use crate::live::{Status, WaitReason};
        assert_eq!(super::phone_console_ready(&Status::Waiting(WaitReason::YourTurn)), Ok(()));
        let no = [
            Status::Running { action: None },
            Status::Waiting(WaitReason::Permission("Bash".into())),
            Status::Waiting(WaitReason::Failed("límite".into())),
            Status::Closed,
            Status::NoData,
        ];
        for s in no {
            assert_eq!(super::phone_console_ready(&s), Err("la sesión no está esperando un mensaje en la consola"), "{s:?}");
        }
    }

    #[test]
    fn aviso_en_powershell_con_el_texto_como_datos() {
        let msg = "El directorio ya no existe: C:\\x'; calc";
        let argv = super::notice_powershell("pwsh", msg);
        assert_eq!(argv[..4], ["pwsh", "-NoLogo", "-NoExit", "-EncodedCommand"]);
        let script = crate::plataforma::tests::decode_powershell(&argv[4]);
        assert!(script.ends_with("\nWrite-Host $argv[0]\nWrite-Host ''") && !script.contains("calc"), "{script}");
        assert_eq!(crate::plataforma::tests::powershell_args(&script), [msg]);
    }

    #[test]
    fn zoom_acotado_y_en_decimas() {
        use super::clamp_zoom;
        assert_eq!(clamp_zoom(1.0 + 0.1 + 0.1), 1.2);
        assert_eq!(clamp_zoom(0.5), 0.8);
        assert_eq!(clamp_zoom(3.0), 2.0);
        assert_eq!(clamp_zoom(f32::NAN), 1.0);
    }

    #[test]
    fn copiar_rapido_en_todas_las_skins() {
        use crate::quick_copy::Item;
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let items = Some(Ok(vec![Item { nombre: "Token".into(), valor: "secreto".into() }]));
        for skin in crate::skins::ALL {
            let look = crate::skins::look(skin, &theme, &pal);
            for mut form in [None, Some(("Nuevo".to_string(), "otro".to_string()))] {
                let ctx = egui::Context::default();
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    super::quick_copy_ui(ui, (&theme, &pal, &look), &items, Some("fallo"), false, &mut form);
                });
                out.textures_delta.clear();
                assert!(!format!("{:?}", out.shapes).contains("secreto"), "{skin:?}: la lista no enseña los valores");
            }
        }
    }

    #[test]
    fn rotulo_de_tmux() {
        use super::tmux_label;
        assert_eq!(tmux_label(1, "Apariencia", true), "1:Apariencia*");
        assert_eq!(tmux_label(0, "fish", false), "0:fish");
        assert_eq!(tmux_label(2, &"x".repeat(40), false).chars().count(), 2 + 28);
    }

    #[test]
    fn resumen_del_chat() {
        use super::chat_summary;
        assert_eq!(chat_summary("claude-opus-5-5", "auto", Some(410_000)).as_deref(), Some("Opus 5.5 · auto · ctx 41%"));
        assert_eq!(chat_summary("claude-opus-5-5[1m]", "plan", Some(100_000)).as_deref(), Some("Opus 5.5 · plan · ctx 10%"));
        assert_eq!(chat_summary("sonnet", "", None).as_deref(), Some("Sonnet"));
        assert_eq!(chat_summary("sonnet", "", Some(1_250_000)).as_deref(), Some("Sonnet · ctx 100%"), "el porcentaje no pasa de 100");
        assert_eq!(chat_summary("", "", None), None);
    }
}
