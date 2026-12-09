//! Comandos con `!` en el chat: `!comando` lo ejecuta fish en la carpeta de la sesión y Claude no lo ve; `!-comando`
//! igual, pero al acabar se le envían el comando y su salida como hace el `!` de la consola (`blocks`).

use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Bytes que se guardan de cada salida (stdout y stderr) de un comando.
pub const OUTPUT_MAX: usize = 64 * 1024;

#[derive(Debug, PartialEq)]
pub enum Bang {
    /// `!comando`: Claude no lo ve.
    Hidden(String),
    /// `!-comando`: Claude recibe el comando y su salida al acabar.
    Shared(String),
}

/// El comando de un mensaje que empieza por `!` (o `!-`); `None` si no es un comando o está vacío.
pub fn parse(text: &str) -> Option<Bang> {
    let rest = text.trim().strip_prefix('!')?;
    let (shared, cmd) = match rest.strip_prefix('-') {
        Some(cmd) => (true, cmd.trim()),
        None => (false, rest.trim()),
    };
    (!cmd.is_empty()).then(|| if shared { Bang::Shared(cmd.into()) } else { Bang::Hidden(cmd.into()) })
}

/// Lo que va sabiendo un comando mientras corre: su salida (acotada a `OUTPUT_MAX` por flujo) y, al acabar, su código.
#[derive(Debug, Default)]
pub struct RunState {
    pub out: String,
    pub err: String,
    /// `Some` al acabar; `-1` si lo mató una señal (por ejemplo, `Esc`).
    pub code: Option<i32>,
}

/// Un comando en marcha. `state` lo comparten los hilos que leen su salida y la interfaz.
pub struct Run {
    pub cmd: String,
    pub shared: bool,
    pub state: Arc<Mutex<RunState>>,
    pid: u32,
}

/// Lanza `fish -c cmd` (o `sh -c` sin fish) en `cwd`, sin entrada, y lee su salida en hilos. `wake` avisa a la
/// interfaz con cada trozo y al acabar.
pub fn spawn(cmd: &str, shared: bool, cwd: &Path, wake: impl Fn() + Send + Sync + Clone + 'static) -> std::io::Result<Run> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let start = |shell: &str| {
        Command::new(shell)
            .args(["-c", cmd])
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Su propio grupo: `kill` corta también lo que lance el comando.
            .process_group(0)
            .spawn()
    };
    let mut child = match start("fish") {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => start("sh")?,
        other => other?,
    };
    let state = Arc::new(Mutex::new(RunState::default()));
    let reader = |mut pipe: Box<dyn Read + Send>, err: bool| {
        let (state, wake) = (state.clone(), wake.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                if let Ok(mut s) = state.lock() {
                    let buf = if err { &mut s.err } else { &mut s.out };
                    if buf.len() < OUTPUT_MAX {
                        buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    }
                }
                wake();
            }
        })
    };
    let readers = [
        reader(Box::new(child.stdout.take().expect("stdout con pipe")), false),
        reader(Box::new(child.stderr.take().expect("stderr con pipe")), true),
    ];
    let pid = child.id();
    let (done, wake_end) = (state.clone(), wake);
    std::thread::spawn(move || {
        for r in readers {
            let _ = r.join();
        }
        let code = child.wait().ok().map_or(-1, |s| s.code().unwrap_or(-1));
        if let Ok(mut s) = done.lock() {
            s.code = Some(code);
        }
        wake_end();
    });
    Ok(Run { cmd: cmd.to_string(), shared, state, pid })
}

impl Run {
    /// Corta el comando (`Esc`): señal a su grupo de procesos.
    pub fn kill(&self) {
        if !self.done() {
            // `kill` y no una llamada al sistema: sin dependencia nueva para un caso raro.
            let _ = std::process::Command::new("kill").args(["-TERM", "--", &format!("-{}", self.pid)]).status();
        }
    }

    pub fn done(&self) -> bool {
        self.state.lock().map(|s| s.code.is_some()).unwrap_or(true)
    }
}

/// Lo que recibe Claude de un `!-comando`: los dos bloques que envía la consola con su `!`.
pub fn blocks(cmd: &str, out: &str, err: &str) -> Value {
    json!([
        {"type": "text", "text": format!("<bash-input>{cmd}</bash-input>\n")},
        {"type": "text", "text": format!("<bash-stdout>{out}</bash-stdout><bash-stderr>{err}</bash-stderr>")}
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait(run: &Run) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !run.done() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn mensajes_con_exclamacion() {
        assert_eq!(parse("!ls"), Some(Bang::Hidden("ls".into())));
        assert_eq!(parse("!- git status"), Some(Bang::Shared("git status".into())));
        assert_eq!(parse("  !pwd "), Some(Bang::Hidden("pwd".into())));
        assert_eq!(parse("hola"), None);
        assert_eq!(parse("!"), None);
        assert_eq!(parse("!-"), None);
    }

    #[test]
    fn bloques_como_la_consola() {
        assert_eq!(
            blocks("echo 42", "42\n", ""),
            json!([{"type": "text", "text": "<bash-input>echo 42</bash-input>\n"}, {"type": "text", "text": "<bash-stdout>42\n</bash-stdout><bash-stderr></bash-stderr>"}])
        );
    }

    #[test]
    fn ejecuta_y_recoge_la_salida() {
        let run = spawn("printf hola; printf mal >&2", false, Path::new("/tmp"), || {}).unwrap();
        wait(&run);
        let s = run.state.lock().unwrap();
        assert_eq!((s.out.as_str(), s.err.as_str(), s.code), ("hola", "mal", Some(0)));
    }

    #[test]
    fn la_salida_se_recorta() {
        let run = spawn("yes x | head -c 200000", false, Path::new("/tmp"), || {}).unwrap();
        wait(&run);
        assert!(run.state.lock().unwrap().out.len() <= OUTPUT_MAX + 64);
    }

    #[test]
    fn esc_corta_el_comando() {
        let run = spawn("sleep 30", false, Path::new("/tmp"), || {}).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let t = Instant::now();
        run.kill();
        wait(&run);
        assert!(run.done() && t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    }
}
