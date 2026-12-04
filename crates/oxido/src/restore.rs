//! Estado de restauración: pestañas, árbol de paneles y sesión de cada panel. Solo tipos y funciones puras:
//! no conoce `App`, egui ni el PTY.
use crate::accounts;
use crate::layout::{PaneId, Tab};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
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

/// Orden del panel. Sin sesión, vacía (la shell). Con `confirm`, pregunta antes de reanudar: el comando va como
/// argumentos posicionales de `sh -c` (`"$@"`), nunca dentro del texto del script.
pub fn pane_argv(p: &SavedPane, confirm: bool) -> Vec<String> {
    let Some(id) = &p.session else { return vec![] };
    let argv = match p.agent {
        Agent::Claude => accounts::claude_argv(p.account, &["--resume", id]),
        Agent::Codex => vec!["codex".into(), "resume".into(), id.clone()],
    };
    if !confirm {
        return argv;
    }
    const SCRIPT: &str = r#"trap 'exec "${SHELL:-fish}"' INT
printf '%s\n' 'Esta sesión tuvo actividad hace menos de 2 minutos y puede seguir abierta en otra parte. Enter: reanudarla · Ctrl+C: abrir una shell'
read -r _
exec "$@""#;
    ["sh", "-c", SCRIPT, "oxido"].iter().map(|s| s.to_string()).chain(argv).collect()
}

/// El `cwd` guardado si sigue siendo un directorio; si no, su antepasado más cercano que exista (o `$HOME`) y un aviso.
pub fn pane_cwd(p: &SavedPane) -> (PathBuf, Option<String>) {
    if p.cwd.is_dir() {
        return (p.cwd.clone(), None);
    }
    let near = p.cwd.ancestors().find(|a| a.is_dir()).map(PathBuf::from).unwrap_or_else(|| std::env::var_os("HOME").filter(|h| !h.is_empty()).map_or_else(|| "/".into(), PathBuf::from));
    (near, Some(format!("El directorio ya no existe: {}", p.cwd.display())))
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
        SavedPane { id, cwd: "/tmp".into(), session: session.map(String::from), agent: Agent::Claude, account: None, account_name: None }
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
        assert_eq!(&asked[..2], ["sh", "-c"]);
        assert!(asked.ends_with(&["claude".into(), "--resume".into(), "s1".into()]));
    }

    #[test]
    fn cwd_que_ya_no_existe() {
        let p = SavedPane { cwd: "/tmp/no-existe-oxido/a/b".into(), ..pane(1, None) };
        let (cwd, notice) = pane_cwd(&p);
        assert_eq!(cwd, std::path::PathBuf::from("/tmp"));
        assert!(notice.unwrap().contains("/tmp/no-existe-oxido/a/b"));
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
    fn cwd_relativo_sin_antepasado() {
        let p = SavedPane { cwd: "no-existe-oxido/a".into(), ..pane(1, None) };
        assert!(!pane_cwd(&p).0.as_os_str().is_empty(), "nunca un cwd vacío");
    }
}
