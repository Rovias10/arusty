//! Un panel: su sesión, su proceso y su cuerpo. El cuerpo es un terminal (`TermPane`: un `Term` de
//! `alacritty_terminal` con su proceso en un PTY y su hilo de E/S), un chat (`chat_view::ChatPane`) o un
//! módulo (`module_view::ModulePane`).

use crate::config::{Rgb, Theme};
use crate::layout::PaneId;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

#[derive(Clone, Debug, PartialEq)]
pub enum PaneEvent {
    /// Hay salida nueva que pintar.
    Wakeup(PaneId),
    /// El proceso cambió el título con OSC 0/2. Cadena vacía: volver al título por defecto.
    Title(PaneId, String),
    /// El proceso terminó.
    Exit(PaneId),
    /// El proceso pidió copiar texto al portapapeles (OSC 52).
    ClipboardStore(PaneId, String),
    /// Acabó una orden de la shell (OSC 133 `C` y `D`), para el aviso de orden larga.
    Finished(PaneId, crate::marks::Finished),
}

/// Recibe los eventos de `alacritty_terminal`. Responde al proceso cuando pregunta (colores, atributos)
/// y reenvía el resto a la aplicación.
#[derive(Clone)]
pub struct Listener {
    id: PaneId,
    notify: Arc<dyn Fn(PaneEvent) + Send + Sync>,
    /// Canal al hilo de E/S. Se rellena después de crear el `Term`, que necesita el `Listener` antes.
    pty: Arc<OnceLock<EventLoopSender>>,
    /// Índices de alacritty: 0..=255 paleta, 256 texto, 257 fondo, 258 cursor. `Pane::set_theme` la cambia.
    colors: Arc<RwLock<Vec<Rgb>>>,
}

impl Listener {
    fn reply(&self, text: String) {
        if let Some(tx) = self.pty.get() {
            let _ = tx.send(Msg::Input(text.into_bytes().into()));
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let id = self.id;
        match event {
            Event::Wakeup => (self.notify)(PaneEvent::Wakeup(id)),
            Event::Title(t) => (self.notify)(PaneEvent::Title(id, t)),
            Event::ResetTitle => (self.notify)(PaneEvent::Title(id, String::new())),
            // `ChildExit` llega antes de leer la salida pendiente; `Exit`, después. Solo vale el segundo.
            Event::Exit => (self.notify)(PaneEvent::Exit(id)),
            Event::ClipboardStore(_, text) => (self.notify)(PaneEvent::ClipboardStore(id, text)),
            Event::PtyWrite(text) => self.reply(text),
            Event::ColorRequest(index, format) => {
                let rgb = self.colors.read().ok().and_then(|c| c.get(index).copied());
                if let Some([r, g, b]) = rgb {
                    self.reply(format(ansi::Rgb { r, g, b }));
                }
            }
            _ => {}
        }
    }
}

/// Tamaño de la rejilla para `alacritty_terminal`.
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Terminal de un panel: la rejilla, el canal al hilo del PTY y la paleta para OSC 4/10/11/12.
pub struct TermPane {
    pub term: Arc<FairMutex<Term<Listener>>>,
    pty: EventLoopSender,
    /// La misma paleta que tiene el `Listener`.
    colors: Arc<RwLock<Vec<Rgb>>>,
    /// Directorio que anunció la shell con OSC 7 (`marks::MarkedPty`).
    pub shell_cwd: crate::marks::ShellCwd,
}

pub enum Body {
    Term(TermPane),
    Chat(Box<crate::chat_view::ChatPane>),
    /// Módulo personal (`module_view::ModulePane`).
    Module(Box<crate::module_view::ModulePane>),
    /// Receta ejecutable (`recipe_view::RecipePane`).
    Recipe(Box<crate::recipe_view::RecipePane>),
    /// Entre chat y consola (`Ctrl+Shift+J`): el proceso anterior aún no ha salido.
    Switching,
}

pub struct Pane {
    pub body: Body,
    /// Sesión de agente que ejecuta este panel, para enlazarlo con la barra lateral.
    pub session_id: Option<String>,
    /// Título que puso el proceso con OSC 0/2. Vacío si no puso ninguno.
    pub title: String,
    /// Nombre del programa, para la pestaña cuando no hay título.
    pub label: String,
    /// PID del proceso que lanzó el panel. Un evento de hook es de este panel si su agente desciende de él.
    pub child_pid: u32,
    /// Cuenta de `cswap` con la que corre (nombre corto), para la pestaña. `None`: la global.
    pub account: Option<String>,
    /// Número de esa cuenta en `cswap`, para reanudar la sesión con ella al restaurar.
    pub account_number: Option<u32>,
    /// Directorio de arranque de la sesión enlazada, si lo dio un hook o la restauración. Claude busca la sesión
    /// por ese directorio al reanudarla.
    pub session_cwd: Option<PathBuf>,
    /// Sesión restaurada que espera la respuesta a «¿reanudar?» (`restore::confirm`). Sin `session_id` hasta que
    /// el hook la enlace; mientras tanto `saved()` guarda esta. `Ctrl+C` (abrir la shell) la quita.
    pub pending_session: Option<String>,
    /// Milisegundos Unix del arranque del panel: un «cerrada» anterior no es de su agente.
    pub started: u64,
    /// Directorio donde se lanzó. Las pestañas y divisiones nuevas arrancan aquí.
    pub cwd: PathBuf,
    /// Entorno con el que arrancó su proceso (`envs.rs`). No cambia aunque cambie el de la pestaña: la etiqueta del panel
    /// es siempre la de su proceso. Un relanzamiento en el mismo panel (`Ctrl+Shift+J`) usa este.
    pub env: Option<crate::envs::Env>,
}

/// 256 colores de la paleta (16 del tema + cubo 6×6×6 + grises) y luego texto, fondo y cursor.
pub fn palette(theme: &Theme) -> Vec<Rgb> {
    let mut c: Vec<Rgb> = theme.ansi.to_vec();
    let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
    for i in 0..216u8 {
        c.push([level(i / 36), level(i / 6 % 6), level(i % 6)]);
    }
    for i in 0..24u8 {
        let v = 8 + 10 * i;
        c.push([v, v, v]);
    }
    c.extend([theme.foreground, theme.background, theme.cursor]);
    c
}

fn window_size(cols: u16, rows: u16, cell_px: (f32, f32)) -> WindowSize {
    WindowSize { num_cols: cols, num_lines: rows, cell_width: cell_px.0 as u16, cell_height: cell_px.1 as u16 }
}

/// La shell de un panel sin orden: `$SHELL` en Unix. En Windows, PowerShell (`default_shell` no da otra) con el
/// `prompt` de Arusty (`marks::PWSH_PROMPT`) cargado tras el perfil del usuario. `mark`, la marca secreta del OSC 7, va
/// dentro del guion codificado (`$argv[0]`), no en el entorno: así no la hereda lo que lance el perfil.
fn shell(mark: Option<&str>) -> (String, Vec<String>) {
    let shell = crate::plataforma::default_shell();
    #[cfg(windows)]
    {
        let mut argv = crate::plataforma::powershell_argv(&shell, crate::marks::PWSH_PROMPT, &mark.into_iter().map(String::from).collect::<Vec<_>>());
        let program = argv.remove(0);
        (program, argv)
    }
    #[cfg(unix)]
    {
        let _ = mark;
        (shell, vec![])
    }
}

/// Etiqueta, programa y argumentos de un panel. La etiqueta sale del programa original; con `scope`,
/// el programa que se ejecuta es `systemd-run`, que lo lanza en su propio scope. `mark`: ver `shell`.
fn command(argv: &[String], scope: bool, mark: Option<&str>) -> (String, String, Vec<String>) {
    let (mut program, mut args) = match argv.split_first() {
        Some((program, args)) => (program.clone(), args.to_vec()),
        None => shell(mark),
    };
    // `file_name` entiende `\` en Windows; sin `.exe` para que la pestaña diga `pwsh`. `find_program` lo deja con la
    // mayúscula de `PATHEXT` (`pwsh.EXE`).
    let path = std::path::Path::new(&program);
    let exe = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    let label = if exe { path.file_stem() } else { path.file_name() }.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if scope {
        (program, args) = crate::resources::scoped(&program, &args);
    }
    // `claude` es `claude.cmd`: `CreateProcess` no prueba `PATHEXT`, así que se resuelve antes.
    #[cfg(windows)]
    let program = crate::plataforma::quote_program(
        &crate::plataforma::find_program(&program).map_or(program, |p| p.to_string_lossy().into_owned()),
    );
    (label, program, args)
}

impl Pane {
    /// Lanza `argv` en `cwd` dentro de un PTY. Con `argv` vacío lanza la shell (`shell`). `vars`: variables
    /// del entorno del panel (`envs::Env::process_vars`), además de las de Arusty.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        id: PaneId,
        cwd: &Path,
        argv: &[String],
        (cols, rows): (u16, u16),
        cell_px: (f32, f32),
        scrollback: usize,
        theme: &Theme,
        scope: bool,
        vars: &[(String, String)],
        notify: impl Fn(PaneEvent) + Send + Sync + 'static,
    ) -> io::Result<Pane> {
        let listener = Listener {
            id,
            notify: Arc::new(notify),
            pty: Arc::new(OnceLock::new()),
            colors: Arc::new(RwLock::new(palette(theme))),
        };
        let config = Config { scrolling_history: scrollback, ..Default::default() };
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &Size { cols: cols as usize, rows: rows as usize },
            listener.clone(),
        )));

        // Windows: la shell de Arusty (`argv` vacío) firma su OSC 7 con una marca secreta del panel; un panel con una
        // orden no tiene marca y no acepta ninguno (`marks::Scanner::signed`).
        #[cfg(windows)]
        let mark = argv.is_empty().then(crate::sidebar::new_session_id);
        #[cfg(unix)]
        let mark = None;
        let (label, program, args) = command(argv, scope, mark.as_deref());
        let shell = tty::Shell::new(program, args);
        let mut env = HashMap::from([("TERM".into(), "xterm-256color".into()), ("COLORTERM".into(), "truecolor".into())]);
        env.extend(vars.iter().cloned());
        let options = tty::Options { shell: Some(shell), working_directory: Some(cwd.to_path_buf()), drain_on_exit: true, env,
            // Windows: cada argumento con las comillas de la CRT, para que una ruta con espacios siga siendo uno solo.
            #[cfg(windows)]
            escape_args: true,
        };
        let pty = tty::new(&options, window_size(cols, rows, cell_px), id)?;
        #[cfg(unix)]
        let child_pid = pty.child().id();
        #[cfg(windows)]
        let child_pid = pty.child_watcher().pid().map_or(0, std::num::NonZeroU32::get);
        let shell_cwd = crate::marks::ShellCwd::default();
        let notify = listener.notify.clone();
        let pty = crate::marks::wrap(pty, shell_cwd.clone(), mark, move |f| notify(PaneEvent::Finished(id, f)))?;
        let event_loop = EventLoop::new(term.clone(), listener.clone(), pty, true, false)?;
        let tx = event_loop.channel();
        let _ = listener.pty.set(tx.clone());
        event_loop.spawn();
        let colors = listener.colors.clone();
        Ok(Pane::with_body(Body::Term(TermPane { term, pty: tx, colors, shell_cwd }), cwd, child_pid, label))
    }

    /// Panel de chat. `child_pid` es el del proceso `claude` (0 mientras no ha arrancado).
    pub fn from_chat(chat: crate::chat_view::ChatPane, cwd: &Path, child_pid: u32) -> Pane {
        Pane::with_body(Body::Chat(Box::new(chat)), cwd, child_pid, "chat".into())
    }

    /// Panel de un módulo: sin proceso ni sesión.
    pub fn from_module(m: crate::module_view::ModulePane, cwd: &Path) -> Pane {
        let label = m.name();
        Pane::with_body(Body::Module(Box::new(m)), cwd, 0, label)
    }

    /// Panel de una receta: sin proceso ni sesión.
    pub fn from_recipe(r: crate::recipe_view::RecipePane, cwd: &Path) -> Pane {
        let label = r.name();
        Pane::with_body(Body::Recipe(Box::new(r)), cwd, 0, label)
    }

    fn with_body(body: Body, cwd: &Path, child_pid: u32, label: String) -> Pane {
        Pane {
            body,
            child_pid,
            session_id: None,
            title: String::new(),
            label,
            account: None,
            account_number: None,
            session_cwd: None,
            pending_session: None,
            started: crate::live::now_ms(),
            cwd: cwd.to_path_buf(),
            env: None,
        }
    }

    pub fn term(&self) -> Option<&TermPane> {
        match &self.body {
            Body::Term(t) => Some(t),
            _ => None,
        }
    }

    /// Directorio actual: el que anunció la shell con OSC 7 o, sin él, el de arranque.
    pub fn current_cwd(&self) -> PathBuf {
        self.shell_cwd().unwrap_or_else(|| self.cwd.clone())
    }

    /// Directorio que anunció la shell con OSC 7, si lo anunció.
    pub fn shell_cwd(&self) -> Option<PathBuf> {
        self.term()?.shell_cwd.lock().ok()?.clone()
    }

    pub fn chat(&self) -> Option<&crate::chat_view::ChatPane> {
        match &self.body {
            Body::Chat(c) => Some(c),
            _ => None,
        }
    }

    pub fn chat_mut(&mut self) -> Option<&mut crate::chat_view::ChatPane> {
        match &mut self.body {
            Body::Chat(c) => Some(c),
            _ => None,
        }
    }

    pub fn module(&self) -> Option<&crate::module_view::ModulePane> {
        match &self.body {
            Body::Module(m) => Some(m),
            _ => None,
        }
    }

    pub fn recipe(&self) -> Option<&crate::recipe_view::RecipePane> {
        match &self.body {
            Body::Recipe(r) => Some(r),
            _ => None,
        }
    }

    pub fn recipe_mut(&mut self) -> Option<&mut crate::recipe_view::RecipePane> {
        match &mut self.body {
            Body::Recipe(r) => Some(r),
            _ => None,
        }
    }

    pub fn module_mut(&mut self) -> Option<&mut crate::module_view::ModulePane> {
        match &mut self.body {
            Body::Module(m) => Some(m),
            _ => None,
        }
    }
}

impl TermPane {
    /// Cambia los colores con los que el panel responde a OSC 10/11/12 y a OSC 4.
    pub fn set_theme(&self, theme: &Theme) {
        if let Ok(mut c) = self.colors.write() {
            *c = palette(theme);
        }
    }

    pub fn write(&self, bytes: Vec<u8>) {
        let _ = self.pty.send(Msg::Input(bytes.into()));
    }

    pub fn resize(&self, cols: u16, rows: u16, cell_px: (f32, f32)) {
        self.term.lock().resize(Size { cols: cols as usize, rows: rows as usize });
        let _ = self.pty.send(Msg::Resize(window_size(cols, rows, cell_px)));
    }

    /// Desplaza el historial: positivo hacia arriba.
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// Texto de la pantalla visible, una línea por fila, sin espacios finales.
    #[cfg(test)]
    pub fn visible_text(&self) -> String {
        let term = self.term.lock();
        let grid = term.grid();
        (0..grid.screen_lines() as i32)
            .map(|l| {
                let row = &grid[alacritty_terminal::index::Line(l)];
                (0..grid.columns()).map(|c| row[alacritty_terminal::index::Column(c)].c).collect::<String>().trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Drop for TermPane {
    fn drop(&mut self) {
        let _ = self.pty.send(Msg::Shutdown);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::Theme;
    use std::sync::mpsc;
    use std::time::Duration;

    fn t(p: &Pane) -> &TermPane {
        p.term().expect("panel de terminal")
    }

    fn spawn(argv: &[&str]) -> (Pane, mpsc::Receiver<PaneEvent>) {
        spawn_sized(argv, (40, 5))
    }

    /// `spawn` con `size` columnas y filas.
    fn spawn_sized(argv: &[&str], size: (u16, u16)) -> (Pane, mpsc::Receiver<PaneEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let p = Pane::spawn(7, &std::env::temp_dir(), &argv, size, (8.0, 16.0), 100, &Theme::default(), false, &[], move |e| {
            let _ = tx.lock().unwrap().send(e);
        })
        .unwrap();
        (p, rx)
    }

    fn wait_exit(rx: &mpsc::Receiver<PaneEvent>) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(PaneEvent::Exit(7)) = rx.recv_timeout(Duration::from_millis(100)) {
                return;
            }
        }
        panic!("no llegó PaneEvent::Exit");
    }

    #[cfg(windows)]
    #[test]
    fn panel_de_windows_ejecuta_y_se_cierra_al_salir() {
        let (p, rx) = spawn(&["cmd", "/c", "echo hola"]);
        wait_exit(&rx);
        assert!(t(&p).visible_text().contains("hola"), "{:?}", t(&p).visible_text());
    }

    #[cfg(windows)]
    #[test]
    fn panel_de_windows_arranca_con_las_variables_del_entorno() {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let argv: Vec<String> = ["cmd", "/c", "echo [%ARUSTY_ENTORNO%]"].map(String::from).to_vec();
        let vars = [("ARUSTY_ENTORNO".to_string(), "prod".to_string())];
        let p = Pane::spawn(7, &std::env::temp_dir(), &argv, (40, 5), (8.0, 16.0), 100, &Theme::default(), false, &vars, move |e| {
            let _ = tx.lock().unwrap().send(e);
        })
        .unwrap();
        wait_exit(&rx);
        assert!(t(&p).visible_text().contains("[prod]"), "{:?}", t(&p).visible_text());
    }

    #[test]
    fn etiqueta_sin_envoltorio() {
        let (label, program, args) = command(&["/usr/bin/claude".into(), "--resume".into(), "s1".into()], true, None);
        assert_eq!(label, "claude");
        assert_eq!(program, "systemd-run");
        assert_eq!(args.last().map(String::as_str), Some("s1"));
        let (_, program, _) = command(&["programa-que-no-existe".into()], false, None);
        assert_eq!(program, "programa-que-no-existe");
        // `find_program` de Windows devuelve la extensión con la mayúscula de `PATHEXT`.
        assert_eq!(command(&["herramienta.EXE".into()], false, None).0, "herramienta");
        assert_eq!(command(&["herramienta.exe".into()], false, None).0, "herramienta");
        assert_eq!(command(&["herramienta.cmd".into()], false, None).0, "herramienta.cmd");
    }

    #[cfg(windows)]
    #[test]
    fn el_programa_se_busca_con_pathext() {
        let dir = std::env::temp_dir().join(format!("arusty-pathext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("falso.cmd"), "").unwrap();
        // Al final del `PATH`: otros tests que lo lean en paralelo no notan la carpeta de más.
        let old = std::env::var_os("PATH").unwrap_or_default();
        let mut paths: Vec<_> = std::env::split_paths(&old).collect();
        paths.push(dir.clone());
        // SAFETY: el único test que cambia el entorno; el valor nuevo solo añade una carpeta.
        unsafe { std::env::set_var("PATH", std::env::join_paths(paths).unwrap()) };
        let (_, program, _) = command(&["falso".into()], false, None);
        unsafe { std::env::set_var("PATH", old) };
        std::fs::remove_dir_all(&dir).unwrap();
        // `PATHEXT` de Windows va en mayúsculas: encuentra `falso.CMD`.
        assert!(program.trim_matches('"').to_lowercase().ends_with("falso.cmd"), "{program}");
    }

    /// `pwsh` para los tests que lo lanzan, o `None` para saltarlos (Wine no lo trae). En el CI de GitHub
    /// (`GITHUB_ACTIONS`) no se salta: falla.
    #[cfg(windows)]
    pub(crate) fn pwsh() -> Option<String> {
        let found = crate::plataforma::find_program("pwsh").map(|p| p.to_string_lossy().into_owned());
        if found.is_none() {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "el CI de Windows no encuentra pwsh");
            eprintln!("sin pwsh: no se prueba");
        }
        found
    }

    /// Argv de un panel de pwsh con el `prompt` de Arusty, como el de `command`, pero sin el perfil del usuario.
    /// `before` va antes del guion de Arusty, como un perfil.
    #[cfg(windows)]
    fn pwsh_marcado(pwsh: &str, before: &str) -> Vec<String> {
        let mut argv = crate::plataforma::powershell_argv(pwsh, &format!("{before}\n{}", crate::marks::PWSH_PROMPT), &[]);
        argv.insert(1, "-NoProfile".into());
        argv
    }

    /// Espera hasta 30 s a que `ok` se cumpla; si no, falla con la pantalla. pwsh tarda en arrancar en el CI.
    #[cfg(windows)]
    fn esperar(term: &TermPane, what: &str, ok: &dyn Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !ok() {
            assert!(std::time::Instant::now() < deadline, "{what}: {:?}", term.visible_text());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(windows)]
    #[test]
    fn con_argv_vacio_lanza_powershell_con_el_prompt() {
        let (label, program, args) = command(&[], false, Some("marca-secreta"));
        assert!(["pwsh", "powershell"].contains(&label.to_lowercase().as_str()), "etiqueta {label:?} de {program:?}");
        assert!(program.to_lowercase().contains(&label.to_lowercase()), "{program}");
        assert!(args.contains(&"-NoExit".to_string()), "{args:?}");
        assert!(!args.contains(&"-NoProfile".to_string()), "el perfil del usuario se carga: {args:?}");
        let script = crate::plataforma::tests::decode_powershell(args.last().unwrap());
        assert!(script.ends_with(crate::marks::PWSH_PROMPT), "{script}");
        // La marca va dentro del guion, en `$argv`, y no a la vista en los argumentos.
        assert_eq!(crate::plataforma::tests::powershell_args(&script), ["marca-secreta"]);
        assert!(!args.iter().any(|a| a.contains("marca-secreta")), "{args:?}");
    }

    #[cfg(windows)]
    #[test]
    fn el_prompt_envuelve_el_del_usuario() {
        let Some(pwsh) = pwsh() else { return };
        let profile = std::env::temp_dir().join(format!("arusty-perfil-{}.ps1", std::process::id()));
        std::fs::write(&profile, "function prompt { 'MIO> ' }").unwrap();
        let argv = pwsh_marcado(&pwsh, &format!(". '{}'", profile.display()));
        let (p, _rx) = spawn(&argv.iter().map(String::as_str).collect::<Vec<_>>());
        let term = t(&p);
        esperar(term, "primer prompt", &|| crate::marks::prompt_lines(&term.term.lock()).len() == 1);
        esperar(term, "texto del prompt", &|| term.visible_text().lines().any(|l| l == "MIO>"));
        // Con una orden explícita no hay marca secreta: el OSC 7 del prompt no cuenta.
        assert_eq!(p.shell_cwd(), None);
        drop(p);
        let _ = std::fs::remove_file(&profile);
    }

    #[cfg(windows)]
    #[test]
    fn pwsh_deja_marcas_y_cwd() {
        if pwsh().is_none() {
            return;
        }
        // La shell de Arusty, como un panel nuevo: con la marca secreta en su OSC 7. Ancho para que ninguna orden parta
        // en varias filas: ConPTY repinta entonces la pantalla y borra los hipervínculos de los prompts.
        let (p, rx) = spawn_sized(&[], (200, 12));
        let term = t(&p);
        let prompts = || crate::marks::prompt_lines(&term.term.lock()).len();
        esperar(term, "primer prompt", &|| prompts() == 1);
        for (i, cmd) in ["cd C:\\Windows\r", "echo uno; echo dos\r"].iter().enumerate() {
            term.write(cmd.as_bytes().to_vec());
            esperar(term, cmd, &|| prompts() == i + 2);
        }
        assert_eq!(p.shell_cwd().as_deref().and_then(|c| c.to_str()), Some(r"C:\Windows"));
        assert_eq!(crate::marks::last_output(&term.term.lock()).as_deref(), Some("uno\ndos"), "{:?}", term.visible_text());
        let done: Vec<_> = rx.try_iter().filter_map(|e| if let PaneEvent::Finished(_, f) = e { Some(f) } else { None }).collect();
        assert!(
            done.iter().any(|f| f.cmd.as_deref() == Some("echo uno; echo dos") && f.code == Some(0)),
            "133;C y 133;D de cada orden: {done:?}"
        );
        // Desde aquí se espera a una línea de salida y al prompt debajo, sin contar prompts: no depende de que ConPTY
        // conserve los hipervínculos. Las salidas se arman al ejecutar (`'lis'+'to'`) para no confundirlas con la orden.
        let shown = |out: &str| {
            let text = term.visible_text();
            let mut lines = text.lines().skip_while(|l| *l != out);
            lines.next().is_some() && lines.any(|l| l.starts_with("PS C:\\Windows>"))
        };
        term.write(b"$o = \"$([char]27)]7;file://$env:COMPUTERNAME/C:/Users\"; 'defi'+'nida'\r".to_vec());
        esperar(term, "variable definida", &|| shown("definida"));
        // Una orden que escribe `133;D` y después un OSC 7 sin marca y otro con una marca falsa (como un `type` de un
        // fichero preparado) no cambia la carpeta. Mientras duerme no hay prompt nuevo. Si `Scanner::signed` aceptase el
        // OSC 7 sin marca, `shell_cwd` sería `C:\Users`. El de marca falsa no llegaría a cambiarla aunque pasase el
        // filtro: `parse_osc7` no quita `?arusty=x` y `C:\Users?arusty=x` no es una carpeta.
        term.write(b"Write-Host \"$([char]27)]133;D;0$([char]7)$o$([char]7)${o}?arusty=x$([char]7)lis$('to')\"; Start-Sleep 5\r".to_vec());
        esperar(term, "salida de la orden", &|| term.visible_text().lines().any(|l| l == "listo"));
        assert_eq!(p.shell_cwd().as_deref().and_then(|c| c.to_str()), Some(r"C:\Windows"));
        esperar(term, "prompt tras la orden", &|| shown("listo"));
        // La marca no queda en el entorno ni en `$argv`: no la ven las órdenes.
        term.write(b"Write-Host \"[$env:ARUSTY_MARCA|$argv]\"\r".to_vec());
        esperar(term, "sin marca a la vista", &|| shown("[|]"));
        assert_eq!(p.shell_cwd().as_deref().and_then(|c| c.to_str()), Some(r"C:\Windows"));
    }

    /// Puerta de la fase 3: ConPTY deja pasar el OSC 133 que escribe pwsh. Lee el PTY sin `marks::wrap` (`wrap`
    /// ya envuelve en Windows; aquí solo se prueba lo que deja pasar ConPTY) y pasa lo leído por un `Scanner`, como haría
    /// `MarkReader`. Sin `pwsh` (Wine) no se prueba,
    /// salvo en el CI de GitHub (`GITHUB_ACTIONS`), donde falla.
    #[cfg(windows)]
    #[test]
    fn conpty_deja_pasar_osc_133() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::test::TermSize;
        use alacritty_terminal::tty::EventedReadWrite;
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
        use std::io::Read;

        if pwsh().is_none() {
            return;
        }
        let script = "[Console]::Write([char]27 + ']133;A' + [char]7 + 'PS> '); Start-Sleep 5";
        let argv: Vec<String> = ["pwsh", "-NoProfile", "-NoLogo", "-Command", script].map(String::from).to_vec();
        let (_, program, args) = command(&argv, false, None);
        let options = tty::Options {
            shell: Some(tty::Shell::new(program, args)),
            working_directory: Some(std::env::temp_dir()),
            drain_on_exit: true,
            env: HashMap::new(),
            escape_args: true,
        };
        let mut pty = tty::new(&options, window_size(40, 5, (8.0, 16.0)), 7).unwrap();
        let mut raw = vec![];
        let mut buf = [0u8; 4096];
        // Lee hasta ver el texto del prompt y un segundo más: ConPTY puede reordenar las secuencias que deja pasar.
        let mut deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut seen = false;
        while std::time::Instant::now() < deadline {
            if !seen && raw.windows(3).any(|w| w == b"PS>") {
                seen = true;
                deadline = std::time::Instant::now() + Duration::from_secs(1);
            }
            // El lector de ConPTY no bloquea: 0 bytes = nada todavía.
            match pty.reader().read(&mut buf) {
                Ok(0) => std::thread::sleep(Duration::from_millis(50)),
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) => panic!("leer el PTY: {e}; leído: {:?}", String::from_utf8_lossy(&raw)),
            }
        }
        // Lo que llegó, con los ESC y BEL visibles: el log del CI dice si ConPTY quitó la secuencia o falló otra cosa.
        eprintln!("leído del PTY: {:?}", String::from_utf8_lossy(&raw));
        let mut term = Term::new(Config::default(), &TermSize::new(40, 5), VoidListener);
        let bytes = crate::marks::Scanner::new().feed(&raw).unwrap_or(raw);
        Processor::<StdSyncHandler>::new().advance(&mut term, &bytes);
        assert_eq!(crate::marks::prompt_lines(&term).len(), 1, "sin marca de prompt en lo leído del PTY");
    }

    #[cfg(unix)]
    #[test]
    fn panel_ejecuta_y_muestra_salida() {
        let (p, rx) = spawn(&["sh", "-c", "printf hola"]);
        wait_exit(&rx);
        assert!(t(&p).visible_text().contains("hola"), "{:?}", t(&p).visible_text());
    }

    #[cfg(unix)]
    #[test]
    fn panel_arranca_con_las_variables_del_entorno() {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let argv: Vec<String> = ["sh", "-c", "printf '<%s %s>' \"$ARUSTY_ENTORNO\" \"$AWS_PROFILE\""].map(String::from).to_vec();
        let vars = [("AWS_PROFILE".to_string(), "prod-perfil".to_string()), ("ARUSTY_ENTORNO".to_string(), "prod".to_string())];
        let p = Pane::spawn(7, &std::env::temp_dir(), &argv, (40, 5), (8.0, 16.0), 100, &Theme::default(), false, &vars, move |e| {
            let _ = tx.lock().unwrap().send(e);
        })
        .unwrap();
        wait_exit(&rx);
        assert!(t(&p).visible_text().contains("<prod prod-perfil>"), "{:?}", t(&p).visible_text());
    }

    #[cfg(unix)]
    #[test]
    fn panel_avisa_al_terminar() {
        let (_p, rx) = spawn(&["true"]);
        wait_exit(&rx);
    }

    #[cfg(unix)]
    #[test]
    fn panel_recibe_entrada() {
        let (p, rx) = spawn(&["sh", "-c", "read x; printf \"<$x>\""]);
        t(&p).write(b"abc\r".to_vec());
        wait_exit(&rx);
        assert!(t(&p).visible_text().contains("<abc>"), "{:?}", t(&p).visible_text());
    }

    #[cfg(unix)]
    #[test]
    fn panel_responde_color_de_fondo() {
        // OSC 11 pregunta el color de fondo; la respuesta llega al proceso por el PTY.
        let (p, rx) = spawn(&["sh", "-c", "stty raw -echo; printf '\\033]11;?\\007'; dd bs=1 count=24 2>/dev/null | od -c | head -2"]);
        wait_exit(&rx);
        assert!(t(&p).visible_text().contains("2   8   2   8"), "{:?}", t(&p).visible_text());
    }

    #[cfg(unix)]
    #[test]
    fn panel_abierto_responde_con_el_tema_nuevo() {
        // El tema cambia antes de que el proceso pregunte: la respuesta trae el fondo de Nord (#2e3440).
        let (p, rx) = spawn(&["sh", "-c", "stty raw -echo; sleep 0.5; printf '\\033]11;?\\007'; dd bs=1 count=24 2>/dev/null | od -c | head -2"]);
        t(&p).set_theme(&crate::themes::by_name("Nord").unwrap());
        wait_exit(&rx);
        assert!(t(&p).visible_text().contains("2   e   2   e"), "{:?}", t(&p).visible_text());
    }

    /// fish de verdad en el PTY de Arusty: sus OSC 133 y OSC 7 llegan como marcas y como `shell_cwd`.
    /// Sin fish instalado no se comprueba nada.
    #[test]
    fn fish_deja_marcas_y_cwd() {
        if std::process::Command::new("fish").arg("--version").output().is_err() {
            return eprintln!("sin fish: no se prueba");
        }
        // Configuración vacía y modo privado: ni la configuración ni el historial del usuario.
        let config = std::env::temp_dir().join(format!("arusty-fish-{}", std::process::id()));
        std::fs::create_dir_all(&config).unwrap();
        let env = format!("XDG_CONFIG_HOME={}", config.display());
        let (p, _rx) = spawn(&["env", env.as_str(), "fish", "--private"]);
        let term = t(&p);
        let wait = |what: &str, ok: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !ok() {
                assert!(std::time::Instant::now() < deadline, "{what}: {:?}", term.visible_text());
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let prompts = || crate::marks::prompt_lines(&term.term.lock()).len();
        wait("primer prompt", &|| prompts() == 1);
        for (i, cmd) in ["cd /usr\r", "echo uno; echo dos\r", "printf tres\r"].iter().enumerate() {
            term.write(cmd.as_bytes().to_vec());
            wait(cmd, &|| prompts() == i + 2);
        }
        assert_eq!(p.shell_cwd(), Some(PathBuf::from("/usr")));
        assert_eq!(p.current_cwd(), PathBuf::from("/usr"));
        assert_eq!(crate::marks::last_output(&term.term.lock()).as_deref(), Some("tres"));
        term.write(b"echo uno; echo dos\r".to_vec());
        wait("cuarta orden", &|| prompts() == 5);
        assert_eq!(crate::marks::last_output(&term.term.lock()).as_deref(), Some("uno\ndos"));
        drop(p);
        let _ = std::fs::remove_dir_all(&config);
    }

    #[cfg(unix)]
    #[test]
    fn panel_resize_no_falla() {
        let (p, _rx) = spawn(&["sleep", "1"]);
        t(&p).resize(2, 1, (8.0, 16.0));
        t(&p).resize(300, 100, (8.0, 16.0));
        assert_eq!(t(&p).term.lock().columns(), 300);
    }
}
