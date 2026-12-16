//! Estado de restauración: pestañas, árbol de paneles y sesión de cada panel. Solo tipos y funciones puras:
//! no conoce `App`, egui ni el PTY.
use crate::accounts;
use crate::layout::{PaneId, Tab};
use crate::live::{Status, WaitReason};
use crate::sidebar;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use stats::Agent;

pub const VERSION: u32 = 1;

/// Un panel guardado: dónde estaba y qué sesión tenía abierta.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedPane {
    pub id: PaneId,
    pub cwd: PathBuf,
    pub session: Option<String>,
    pub agent: Agent,
    pub account: Option<u32>,
    pub account_name: Option<String>,
    /// El panel era un chat. Falta en los estados guardados antes del chat: entonces es un terminal.
    #[serde(default)]
    pub chat: bool,
    /// Nombre del `.toml` (sin extensión) si el panel era un módulo. Falta en los estados de antes.
    #[serde(default)]
    pub module: Option<String>,
    /// Nombre del `.md` (sin extensión) si el panel era una receta. Falta en los estados de antes.
    #[serde(default)]
    pub recipe: Option<String>,
    /// Entorno con el que arrancó el panel (solo el nombre). Falta en los estados de antes: sin entorno.
    #[serde(default)]
    pub env: Option<String>,
}

/// Todo lo que Óxido guarda al cerrar: las pestañas con su árbol, la activa y los datos de cada panel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    pub version: u32,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub panes: Vec<SavedPane>,
}

/// `None` si el JSON no se lee, es de otra versión o no tiene pestañas.
pub fn parse(json: &str) -> Option<Saved> {
    serde_json::from_str::<Saved>(json).ok().filter(|s| s.version == VERSION && !s.tabs.is_empty())
}

/// Se restaura salvo que lo desactive la configuración, haya `-e` o haya alguna variable `OXIDO_*`
/// (las de prueba y captura); `OXIDO_DEBUG_LIVE` y `OXIDO_DEBUG_FRAMES` solo registran y no cuentan.
pub fn enabled(config_restore: bool, first_command: &[String], mut env: impl Iterator<Item = String>) -> bool {
    config_restore
        && first_command.is_empty()
        && !env.any(|k| k.starts_with("OXIDO_") && k != "OXIDO_DEBUG_LIVE" && k != "OXIDO_DEBUG_FRAMES")
}

/// Pregunta antes de reanudar una sesión que puede seguir abierta en otra parte.
const QUESTION: &str =
    "Esta sesión tuvo actividad hace menos de 2 minutos y puede seguir abierta en otra parte. Enter: reanudarla · Ctrl+C: abrir una shell";

/// Orden del panel. Sin sesión, vacía (la shell). Con `confirm`, pregunta antes de reanudar: el comando va como
/// argumentos posicionales de `sh -c` (`"$@"`), nunca dentro del texto del script; en Windows, con PowerShell
/// (`confirm_powershell`). Un id que no sea `[A-Za-z0-9-]{1,64}` tampoco se reanuda: sale del nombre del transcript, y en
/// Windows `cmd.exe` ejecutaría lo que vaya tras un `&` al lanzar `claude.cmd`.
pub fn pane_argv(p: &SavedPane, confirm: bool) -> Vec<String> {
    let Some(id) = p.session.as_ref().filter(|id| valid_session_id(id)) else {
        return vec![];
    };
    let argv = match p.agent {
        Agent::Claude => accounts::claude_argv(p.account, &["--resume", id]),
        Agent::Codex => vec!["codex".into(), "resume".into(), id.clone()],
    };
    if !confirm {
        return argv;
    }
    #[cfg(windows)]
    return confirm_powershell(&crate::plataforma::default_shell(), argv);
    #[cfg(unix)]
    {
        let script = format!("trap 'exec \"${{SHELL:-fish}}\"' INT\nprintf '%s\\n' '{QUESTION}'\nread -r _\nexec \"$@\"");
        ["sh", "-c", &script, "oxido"].iter().map(|s| s.to_string()).chain(argv).collect()
    }
}

/// La pregunta de `pane_argv` en PowerShell (`shell`). Enter ejecuta `argv` y sale; Ctrl+C corta `Read-Host` y, por
/// `-NoExit`, deja la shell abierta en su prompt. `argv` va como datos (`plataforma::powershell_argv`). `&` resuelve
/// `claude` con `PATHEXT`, así que también vale el `claude.cmd` de npm.
#[cfg(any(windows, test))]
fn confirm_powershell(shell: &str, argv: Vec<String>) -> Vec<String> {
    let script = format!("Write-Host '{QUESTION}'\n$null = Read-Host\n$rest = @($argv | Select-Object -Skip 1)\n& $argv[0] @rest\nexit");
    crate::plataforma::powershell_argv(shell, &script, &argv)
}

/// Un id de sesión que se puede pasar a `claude --resume` o `codex resume`: `[A-Za-z0-9-]{1,64}`. Sale del nombre de
/// un fichero, y en Windows `cmd.exe` ejecutaría lo que vaya tras un `&` al lanzar `claude.cmd`.
pub fn valid_session_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// El panel guardado vuelve como chat: un chat con sesión o, con Codex, también sin ella (el agente da el id al
/// arrancar). Un chat de Claude sin sesión, o un chat con un id que no es `valid_session_id`, vuelve como shell.
pub fn reopens_chat(p: &SavedPane) -> bool {
    p.chat && p.session.as_deref().map_or(p.agent == Agent::Codex, valid_session_id)
}

/// Preguntar antes de reanudar una sesión restaurada: con actividad de hace menos de 2 min y sin «cerrada»
/// (`sidebar::needs_confirm`) o, aunque la actividad sea antigua, «corriendo» o «permiso». La llamada va después de
/// `check_pids`, que cierra las de PID muerto: esos estados son de un proceso vivo que usa el mismo transcript
/// (una herramienta larga no mueve `since`).
pub fn confirm(now: SystemTime, last_activity: SystemTime, status: &Status) -> bool {
    matches!(status, Status::Running { .. } | Status::Waiting(WaitReason::Permission(_))) || sidebar::needs_confirm(now, last_activity, status)
}

/// El `cwd` guardado si sigue siendo un directorio; si no, su antepasado más cercano que exista (o `$HOME`) y un aviso.
pub fn pane_cwd(p: &SavedPane) -> (PathBuf, Option<String>) {
    if p.cwd.is_dir() {
        return (p.cwd.clone(), None);
    }
    let near = p.cwd.ancestors().find(|a| a.is_dir()).map(PathBuf::from).unwrap_or_else(|| std::env::home_dir().map(std::path::PathBuf::into_os_string).filter(|h| !h.is_empty()).map_or_else(|| "/".into(), PathBuf::from));
    (near, Some(format!("El directorio ya no existe: {}", p.cwd.display())))
}

/// Sesión y `cwd` que se guardan de un panel vivo. Si su sesión se cerró después de arrancar el panel
/// (`closed_since` > `started`), el agente salió y el panel es una shell: sin sesión y con el `cwd` de lanzamiento,
/// que `with_cwds` cambia por el actual. Con sesión, su directorio de arranque (`session_cwd`) o, sin él, el de lanzamiento.
pub fn pane_session(session: Option<&str>, closed_since: Option<u64>, started: u64, launch_cwd: &Path, session_cwd: Option<&Path>) -> (Option<String>, PathBuf) {
    match session {
        Some(s) if closed_since.is_none_or(|t| t <= started) => (Some(s.to_string()), session_cwd.unwrap_or(launch_cwd).to_path_buf()),
        _ => (None, launch_cwd.to_path_buf()),
    }
}

/// Cambia el `cwd` de cada panel sin sesión por el de `cwds` (el directorio actual de su shell), si lo hay.
pub fn with_cwds(mut saved: Saved, cwds: &HashMap<PaneId, PathBuf>) -> Saved {
    for p in saved.panes.iter_mut().filter(|p| p.session.is_none()) {
        if let Some(cwd) = cwds.get(&p.id) {
            p.cwd = cwd.clone();
        }
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Dir, Tab};
    use stats::Agent;

    fn pane(id: u64, session: Option<&str>) -> SavedPane {
        SavedPane { id, cwd: "/tmp".into(), session: session.map(String::from), agent: Agent::Claude, account: None, account_name: None, chat: false, module: None, env: None, recipe: None }
    }

    #[test]
    fn chat_ida_y_vuelta() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2);
        let chat = SavedPane { chat: true, ..pane(2, Some("s1")) };
        let saved = Saved { version: VERSION, tabs: vec![t], active: 0, panes: vec![pane(1, None), chat.clone()] };
        let back = parse(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(back.panes[1], chat);
        assert!(!back.panes[0].chat);
    }

    #[test]
    fn entorno_de_pestaña_y_de_panel_ida_y_vuelta() {
        let mut t = Tab::new(1);
        t.env = Some("prod".into());
        let p = SavedPane { env: Some("staging".into()), ..pane(1, None) };
        let saved = Saved { version: VERSION, tabs: vec![t], active: 0, panes: vec![p] };
        let back = parse(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!((back.tabs[0].env.as_deref(), back.panes[0].env.as_deref()), (Some("prod"), Some("staging")));
        // Un estado de antes de los entornos se lee sin entorno.
        let json = r#"{"version":1,"tabs":[{"root":{"Leaf":1},"focus":1}],"active":0,
            "panes":[{"id":1,"cwd":"/tmp","session":null,"agent":"claude","account":null,"account_name":null,"chat":false}]}"#;
        let old = parse(json).unwrap();
        assert_eq!((old.tabs[0].env.as_deref(), old.panes[0].env.as_deref()), (None, None));
    }

    #[test]
    fn panel_de_modulo_se_guarda_y_se_lee() {
        let m = SavedPane { module: Some("contenedores".into()), ..pane(1, None) };
        let back: SavedPane = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(back, m);
        let json = r#"{"version":1,"tabs":[{"root":{"Leaf":1},"focus":1}],"active":0,
            "panes":[{"id":1,"cwd":"/tmp","session":null,"agent":"claude","account":null,"account_name":null,"chat":false}]}"#;
        assert_eq!(parse(json).expect("estado guardado antes de los módulos").panes[0].module, None);
    }

    #[test]
    fn panel_de_receta_se_guarda_y_se_lee() {
        let r = SavedPane { recipe: Some("desplegar".into()), ..pane(1, None) };
        let back: SavedPane = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
        let json = r#"{"version":1,"tabs":[{"root":{"Leaf":1},"focus":1}],"active":0,
            "panes":[{"id":1,"cwd":"/tmp","session":null,"agent":"claude","account":null,"account_name":null,"chat":false}]}"#;
        assert_eq!(parse(json).expect("estado guardado antes de las recetas").panes[0].recipe, None);
    }

    #[test]
    fn sin_campo_chat_es_terminal() {
        let json = r#"{"version":1,"tabs":[{"root":{"Leaf":1},"focus":1}],"active":0,
            "panes":[{"id":1,"cwd":"/tmp","session":"s1","agent":"claude","account":null,"account_name":null}]}"#;
        assert!(!parse(json).expect("estado guardado antes del chat").panes[0].chat);
    }

    #[test]
    fn ida_y_vuelta_en_json() {
        let mut t = Tab::new(1);
        t.split(Dir::Vertical, 2);
        let saved = Saved { version: VERSION, tabs: vec![t], active: 0, panes: vec![pane(1, None), pane(2, Some("s1"))] };
        let back = parse(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(back.tabs[0].panes(), [1, 2]);
        assert_eq!(back.tabs[0].focus, 2);
        assert_eq!(back.panes[1].session.as_deref(), Some("s1"));
    }

    #[test]
    fn json_roto_o_de_otra_version() {
        assert!(parse("basura").is_none());
        assert!(parse(r#"{"version":99,"tabs":[],"active":0,"panes":[]}"#).is_none());
        assert!(parse(r#"{"version":1,"tabs":[],"active":0,"panes":[]}"#).is_none(), "sin pestañas no hay nada que restaurar");
    }

    #[test]
    fn cuando_se_restaura() {
        let env = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_iter();
        assert!(enabled(true, &[], env(&["HOME", "OXIDO_DEBUG_LIVE"])));
        assert!(!enabled(false, &[], env(&[])));
        assert!(!enabled(true, &["claude".into()], env(&[])), "-e desactiva");
        assert!(!enabled(true, &[], env(&["OXIDO_SCREENSHOT"])));
    }

    #[test]
    fn orden_de_cada_panel() {
        assert!(pane_argv(&pane(1, None), false).is_empty(), "sin sesión, la shell");
        assert_eq!(pane_argv(&pane(1, Some("s1")), false), ["claude", "--resume", "s1"]);
        let codex = SavedPane { agent: Agent::Codex, ..pane(1, Some("c1")) };
        assert_eq!(pane_argv(&codex, false), ["codex", "resume", "c1"]);
        let with_account = SavedPane { account: Some(2), ..pane(1, Some("s1")) };
        assert_eq!(pane_argv(&with_account, false)[..3], ["cswap", "run", "2"]);
        let asked = pane_argv(&pane(1, Some("s1")), true);
        if cfg!(windows) {
            assert_eq!(asked[0], crate::plataforma::default_shell());
        } else {
            assert_eq!(&asked[..2], ["sh", "-c"]);
            let before = r#"trap 'exec "${SHELL:-fish}"' INT
printf '%s\n' 'Esta sesión tuvo actividad hace menos de 2 minutos y puede seguir abierta en otra parte. Enter: reanudarla · Ctrl+C: abrir una shell'
read -r _
exec "$@""#;
            assert_eq!(asked[2], before, "el guion de Linux no cambia");
            assert!(asked.ends_with(&["claude".into(), "--resume".into(), "s1".into()]));
        }
    }

    #[test]
    fn un_id_de_sesion_raro_no_se_reanuda() {
        let uuid = "4f1c2a9e-7b3d-4e1a-9c2f-0123456789ab";
        assert_eq!(pane_argv(&pane(1, Some(uuid)), false), ["claude", "--resume", uuid]);
        let max = "a".repeat(64);
        assert_eq!(pane_argv(&pane(1, Some(&max)), false).len(), 3);
        // `cmd.exe` ejecutaría lo que va tras `&` al pasarle los argumentos de `claude.cmd`.
        let raros = ["x&calc", "x|calc", "x\"&calc", "s1 --x", "../s1", "s1;calc", "s1'", "s1\n", "ñ", "", &"a".repeat(65)];
        for id in raros {
            for confirm in [false, true] {
                assert!(pane_argv(&pane(1, Some(id)), confirm).is_empty(), "{id:?} {confirm}: la shell, sin reanudar");
                let codex = SavedPane { agent: Agent::Codex, ..pane(1, Some(id)) };
                assert!(pane_argv(&codex, confirm).is_empty(), "codex {id:?} {confirm}");
            }
            assert!(!valid_session_id(id), "{id:?}");
            // Un chat restaurado con ese id tampoco se reanuda: vuelve como shell (`pane_argv` vacío).
            for agent in [Agent::Claude, Agent::Codex] {
                assert!(!reopens_chat(&SavedPane { chat: true, agent, ..pane(1, Some(id)) }), "chat {agent:?} {id:?}");
            }
        }
        assert!(valid_session_id(uuid) && valid_session_id(&max));
    }

    #[test]
    fn pregunta_en_powershell_con_el_comando_como_datos() {
        assert!(!QUESTION.contains(['\'', '‘', '’']), "va entre comillas simples de sh y de PowerShell");
        let id = "s1'; calc; '$(calc)";
        let argv = confirm_powershell("pwsh", accounts::claude_argv(None, &["--resume", id]));
        assert_eq!(argv[..4], ["pwsh", "-NoLogo", "-NoExit", "-EncodedCommand"]);
        let script = crate::plataforma::tests::decode_powershell(&argv[4]);
        assert!(script.contains(QUESTION) && script.contains("Read-Host") && script.contains("exit"), "{script}");
        assert!(!script.contains("calc") && !script.contains("--resume"), "el comando no va como código: {script}");
        assert_eq!(crate::plataforma::tests::powershell_args(&script), ["claude", "--resume", id]);
    }

    #[test]
    fn cwd_que_ya_no_existe() {
        // `temp_dir` y no `/tmp`: en Windows `/tmp` no existe (en wine sí, porque `/` es la raíz de Linux).
        let tmp = std::env::temp_dir();
        let gone = tmp.join("no-existe-oxido").join("a").join("b");
        let p = SavedPane { cwd: gone.clone(), ..pane(1, None) };
        let (cwd, notice) = pane_cwd(&p);
        assert_eq!(cwd, tmp);
        assert!(notice.unwrap().contains(&gone.display().to_string()));
    }

    #[test]
    fn cwd_actual_de_las_shells() {
        let saved = Saved { version: VERSION, tabs: vec![Tab::new(1)], active: 0, panes: vec![pane(1, None), pane(2, Some("s1"))] };
        let cwds = HashMap::from([(1, PathBuf::from("/usr")), (2, PathBuf::from("/usr"))]);
        let out = with_cwds(saved, &cwds);
        assert_eq!(out.panes[0].cwd, PathBuf::from("/usr"));
        assert_eq!(out.panes[1].cwd, PathBuf::from("/tmp"), "un panel con sesión guarda el cwd de lanzamiento");
    }

    #[test]
    fn sesion_y_cwd_de_cada_panel() {
        let (home, proj) = (Path::new("/home/u"), Path::new("/home/u/proj"));
        assert_eq!(pane_session(None, None, 10, home, None), (None, home.into()), "una shell guarda su cwd de lanzamiento");
        assert_eq!(pane_session(Some("s"), None, 10, home, Some(proj)), (Some("s".into()), proj.into()), "con sesión, su directorio de arranque");
        assert_eq!(pane_session(Some("s"), None, 10, home, None), (Some("s".into()), home.into()));
        assert_eq!(pane_session(Some("s"), Some(5), 10, home, Some(proj)).0.as_deref(), Some("s"), "un «cerrada» de antes del panel no cuenta");
        assert_eq!(pane_session(Some("s"), Some(20), 10, home, Some(proj)), (None, home.into()), "el agente salió: vuelve a ser shell");
    }

    #[test]
    fn cuando_preguntar_al_restaurar() {
        use std::time::Duration;
        let now = SystemTime::now();
        let (old, recent) = (now - Duration::from_secs(10 * 60), now - Duration::from_secs(30));
        let running = Status::Running { action: Some("Bash".into()) };
        assert!(confirm(now, old, &running), "una herramienta larga en otra parte: corriendo sin actividad reciente");
        assert!(confirm(now, old, &Status::Waiting(WaitReason::Permission("Bash".into()))));
        assert!(!confirm(now, old, &Status::Waiting(WaitReason::YourTurn)), "tu turno antiguo: se reanuda sin preguntar");
        assert!(confirm(now, recent, &Status::Waiting(WaitReason::YourTurn)), "actividad reciente");
        assert!(!confirm(now, recent, &Status::Closed), "cerrada: ningún proceso la usa");
        assert!(!confirm(now, old, &Status::NoData));
    }

    #[test]
    fn cwd_relativo_sin_antepasado() {
        let p = SavedPane { cwd: "no-existe-oxido/a".into(), ..pane(1, None) };
        assert!(!pane_cwd(&p).0.as_os_str().is_empty(), "nunca un cwd vacío");
    }

    #[test]
    fn un_chat_de_codex_vuelve_como_chat_de_codex() {
        let codex = |session: Option<&str>| SavedPane { agent: Agent::Codex, chat: true, ..pane(1, session) };
        let saved = Saved { version: VERSION, tabs: vec![Tab::new(1)], active: 0, panes: vec![codex(Some("t-1"))] };
        let back = parse(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!((back.panes[0].agent, back.panes[0].chat), (Agent::Codex, true), "el agente se guarda");
        assert!(reopens_chat(&back.panes[0]));
        assert!(reopens_chat(&codex(None)), "Codex sin sesión: chat nuevo");
        assert!(!reopens_chat(&SavedPane { chat: true, ..pane(1, None) }), "Claude sin sesión: shell, como antes");
        assert!(reopens_chat(&SavedPane { chat: true, ..pane(1, Some("s")) }));
        assert!(!reopens_chat(&SavedPane { agent: Agent::Codex, ..pane(1, Some("t-1")) }), "la consola de Codex sigue en consola");
    }
}
