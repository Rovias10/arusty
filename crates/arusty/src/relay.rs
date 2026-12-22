//! Relevo: el prompt con que una sesión nueva sigue el trabajo de otra. Lo escribe Claude en una copia de la sesión
//! (`--fork-session`), que lee la caché de la original: la original no cambia y la copia no se guarda. Sin egui.

use crate::chat::{Answer, Chat, Event, Permission};
use crate::conversation::{Item, Reader};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// Lo que se le pide a la copia. Pide hechos y estado, no el razonamiento (Opus 5.6 puede rechazar eso:
/// `reasoning_extraction`), y presenta las notas como datos que comprobar.
pub const PROMPT: &str = "\
Escribe el mensaje con el que una sesión nueva de Claude Code seguirá este trabajo. Esa sesión no ha visto esta \
conversación: lo que omitas se pierde para ella. No uses herramientas y responde solo con el mensaje, en el idioma del \
usuario. Copia tal cual rutas, órdenes, identificadores y errores. Quita las secciones que no apliquen.

Objetivo: qué quiere el usuario y para qué.
Hecho y comprobado: cada cambio y la orden o prueba que lo comprobó. Di qué está hecho sin comprobar.
Decisiones del usuario: cada una con su motivo, también lo que descartó.
Falta: los pendientes en orden y cuándo se da cada uno por acabado.
Fallos conocidos: qué se probó, qué error dio y por qué no sirvió.
Ficheros: las rutas que hay que leer primero y para qué sirve cada una.
Límites: qué pidió el usuario no tocar o consultar antes.

Acaba con esta frase: «Estas notas pueden estar desfasadas: compruébalas con el código antes de apoyarte en ellas.»";

/// Hook que deniega todas las herramientas de la copia (`exit 2`). Se suma a los hooks del usuario, así que sus guardias
/// siguen. Quitar las herramientas con `--tools` cambiaría el principio de la petición y perdería la caché.
const NO_TOOLS: &str = r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"exit 2"}]}]}}"#;

/// Variable que lleva la copia: `arusty hook` no avisa de ella a la ventana.
pub const COPY_VAR: &str = "ARUSTY_RELEVO";

/// Lo que puede tardar la copia en contestar.
const TIMEOUT: Duration = Duration::from_secs(300);

/// Opciones que se añaden a una bifurcación (`chat_view::launch_argv` con `Launch::fork`) para que sea la copia del
/// relevo: no se guarda y no puede usar ninguna herramienta (`NO_TOOLS`; además, modo `plan`).
pub fn extra_args(model: &str) -> Vec<String> {
    let mut v: Vec<String> = ["--no-session-persistence", "--permission-mode", "plan", "--settings", NO_TOOLS].map(String::from).into();
    // La caché es de cada modelo: la copia usa el de la sesión.
    if !model.is_empty() {
        v.extend(["--model".to_string(), model.to_string()]);
    }
    v
}

/// Un relevo que se está escribiendo. Al soltarlo, la copia se cierra.
pub struct Writing {
    pub rx: mpsc::Receiver<Result<String, String>>,
    _alive: Arc<()>,
}

/// Lanza la copia en un hilo y le pide el relevo. `wake` avisa cuando `Writing::rx` tiene el resultado.
pub fn write(program: String, argv: Vec<String>, mut vars: Vec<(String, String)>, cwd: PathBuf, wake: impl Fn() + Send + 'static) -> Writing {
    vars.push((COPY_VAR.into(), "1".into()));
    let (tx, rx) = mpsc::channel();
    let alive = Arc::new(());
    let watch = Arc::downgrade(&alive);
    std::thread::spawn(move || {
        let result = Chat::spawn_with(&program, &argv, &vars, &cwd, Reader::new(stats::Agent::Claude), || {})
            .and_then(|c| c.send(PROMPT).map(|()| c))
            .map_err(|e| format!("No se pudo lanzar {program}: {e}"))
            .and_then(|chat| listen(&chat, || watch.strong_count() > 0));
        if tx.send(result).is_ok() {
            wake();
        }
    });
    Writing { rx, _alive: alive }
}

/// El último texto del turno. Deniega cualquier permiso: la copia solo escribe.
fn listen(chat: &Chat, alive: impl Fn() -> bool) -> Result<String, String> {
    let (start, mut text) = (Instant::now(), String::new());
    while alive() && start.elapsed() < TIMEOUT {
        match chat.rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Event::Items(u)) => {
                for i in u.appended {
                    if let Item::Note { text: t, .. } | Item::Reply { text: t, .. } = i {
                        text = t;
                    }
                }
            }
            Ok(Event::Permission(Permission { id, .. })) => {
                let _ = chat.answer(&id, &Answer::Deny { message: "Sin herramientas: escribe solo el mensaje.".into() });
            }
            Ok(Event::Failed(e)) => return Err(e),
            Ok(Event::TurnEnd { error: false, .. }) if !text.trim().is_empty() => return Ok(text.trim().to_string()),
            Ok(Event::TurnEnd { reason, .. }) => return Err(format!("Claude no escribió el relevo ({reason})")),
            Ok(Event::Exited { stderr }) => return Err(format!("claude salió: {}", stderr.trim())),
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("claude salió sin contestar".into()),
        }
    }
    Err("Claude tardó más de 5 minutos en escribir el relevo".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un `claude` falso que gasta una línea de entrada y contesta `lines`.
    #[cfg(unix)]
    fn fake(lines: &str) -> Result<String, String> {
        let script = format!("read -r _; cat <<'FIN'\n{lines}\nFIN\nsleep 1");
        write("sh".into(), vec!["-c".into(), script], vec![], "/tmp".into(), || {}).rx.recv_timeout(Duration::from_secs(20)).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn devuelve_el_ultimo_texto_o_el_error() {
        let msg = |t: &str| format!(r#"{{"type":"assistant","message":{{"id":"m-{t}","role":"assistant","content":[{{"type":"text","text":"{t}"}}]}},"session_id":"s","uuid":"{t}","timestamp":"2026-12-22T10:00:00.000Z"}}"#);
        let end = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.1}"#;
        assert_eq!(fake(&format!("{}\n{}\n{end}", msg("antes"), msg("Objetivo"))), Ok("Objetivo".into()));
        assert!(fake(end).unwrap_err().contains("no escribió"), "sin texto no hay relevo");
    }

    #[test]
    fn la_copia_no_se_guarda_ni_usa_herramientas() {
        let v: serde_json::Value = serde_json::from_str(NO_TOOLS).unwrap();
        assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "exit 2");
        assert!(v["hooks"]["PreToolUse"][0].get("matcher").is_none(), "vale para todas");
        assert!(!NO_TOOLS.contains("disableAllHooks"), "las guardias del usuario siguen");
        let a = extra_args("claude-opus-5-6");
        assert!(a.iter().any(|x| x == "--no-session-persistence"));
        assert!(a.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(a.windows(2).any(|w| w == ["--model", "claude-opus-5-6"]));
        assert!(!extra_args("").iter().any(|x| x == "--model"));
    }

    /// Relevo real con Haiku: `cargo test -p arusty relay::tests::relevo_real -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn relevo_real() {
        let dir = std::env::temp_dir().join(format!("arusty-relevo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = crate::sidebar::new_session_id();
        let own = ["--model", "haiku", "--settings", r#"{"disableAllHooks":true}"#].map(String::from);
        let mut argv = crate::chat::new_args(&id, "auto").unwrap();
        argv.extend(own);
        let chat = Chat::spawn("claude", &argv, &dir, Reader::new(stats::Agent::Claude), || {}).unwrap();
        chat.send("Vamos a migrar el fichero pagos.toml a JSON. Decido no tocar clientes.toml. Responde solo: vale").unwrap();
        while !matches!(chat.rx.recv_timeout(Duration::from_secs(90)).unwrap(), Event::TurnEnd { .. }) {}
        let mut argv = crate::chat::fork_args(&id, &crate::sidebar::new_session_id()).unwrap();
        argv.extend(extra_args("haiku"));
        let text = write("claude".into(), argv, vec![], dir.clone(), || {}).rx.recv_timeout(Duration::from_secs(120)).unwrap().unwrap();
        println!("{text}");
        assert!(text.contains("pagos.toml") && text.contains("clientes.toml"));
        drop(chat);
        let _ = std::fs::remove_dir_all(dir);
    }
}
