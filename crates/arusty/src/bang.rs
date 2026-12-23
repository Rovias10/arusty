//! Comandos con `!` en el chat: `!comando` lo ejecuta fish (en Windows, PowerShell) en la carpeta de la sesión y Claude no lo ve; `!-comando`
//! igual, pero al acabar se le envían el comando y su salida como hace el `!` de la consola (`blocks`).

use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Bytes que se guardan de cada salida (stdout y stderr) de un comando.
pub const OUTPUT_MAX: usize = 64 * 1024;
/// Bytes que se guardan en `RunState::tail`.
pub const TAIL_MAX: usize = 16 * 1024;
/// Se añade una vez al final de una salida que llega a `OUTPUT_MAX` y se recorta: lo ven el chat y Claude.
pub const CUT_NOTICE: &str = "\n[… salida recortada a 64 KB]\n";
/// Tras acabar la shell, espera máxima a la salida que quede por leer.
const OUTPUT_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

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
    /// El final de las dos salidas, en el orden en que llegaron: también lo que ya no cabe en `out` ni en `err`.
    pub tail: String,
    /// `Some` al acabar; `-1` si lo mató una señal (por ejemplo, `Esc`).
    pub code: Option<i32>,
}

impl RunState {
    fn push_tail(&mut self, text: &str) {
        self.tail.push_str(text);
        // Se recorta de tarde en tarde: con una salida enorme, no en cada trozo.
        if self.tail.len() > 2 * TAIL_MAX {
            let cut = (self.tail.len() - TAIL_MAX..).find(|&i| self.tail.is_char_boundary(i)).unwrap_or(0);
            self.tail.drain(..cut);
        }
    }
}

/// Un comando en marcha. `state` lo comparten los hilos que leen su salida y la interfaz.
pub struct Run {
    pub cmd: String,
    pub shared: bool,
    pub state: Arc<Mutex<RunState>>,
    pid: u32,
    /// Ya se envió SIGTERM: el siguiente `kill` usa SIGKILL.
    term_sent: std::sync::atomic::AtomicBool,
}

/// Lanza `fish -c cmd` (o `sh -c` sin fish; en Windows, `cmd` como guion de PowerShell sin perfil) en `cwd`, sin entrada y con las variables `vars` (el entorno del panel,
/// `envs::Env::process_vars`), y lee su salida en hilos. `wake` avisa a la interfaz con cada trozo y al acabar.
pub fn spawn(cmd: &str, shared: bool, cwd: &Path, vars: &[(String, String)], wake: impl Fn() + Send + Sync + Clone + 'static) -> std::io::Result<Run> {
    #[cfg(windows)]
    let mut run = spawn_argv_env(&crate::plataforma::powershell_run_argv(&crate::plataforma::default_shell(), cmd, &[]), cwd, vars, wake)?;
    #[cfg(not(windows))]
    let mut run = {
        let start = |shell: &str| spawn_argv_env(&[shell.to_string(), "-c".into(), cmd.to_string()], cwd, vars, wake.clone());
        match start("fish") {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => start("sh")?,
            other => other?,
        }
    };
    (run.cmd, run.shared) = (cmd.to_string(), shared);
    Ok(run)
}

/// Lanza `argv` sin shell en `cwd`, sin entrada y en su propio grupo de procesos, y lee su salida en hilos. `wake`
/// avisa a la interfaz con cada trozo y al acabar.
pub fn spawn_argv(argv: &[String], cwd: &Path, wake: impl Fn() + Send + Sync + Clone + 'static) -> std::io::Result<Run> {
    spawn_argv_env(argv, cwd, &[], wake)
}

/// `spawn_argv` con las variables `vars` (el entorno del panel).
pub fn spawn_argv_env(argv: &[String], cwd: &Path, vars: &[(String, String)], wake: impl Fn() + Send + Sync + Clone + 'static) -> std::io::Result<Run> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let (program, args) = argv.split_first().ok_or_else(|| std::io::Error::other("orden vacía"))?;
    // Su propio grupo: `kill` corta también lo que lance el comando.
    // En Windows `Command` tampoco prueba `PATHEXT` para `claude.cmd` o `codex.cmd`.
    #[cfg(windows)]
    let program = &crate::plataforma::find_program(program).map_or_else(|| program.clone(), |p| p.to_string_lossy().into_owned());
    let mut child = crate::plataforma::new_group(&mut Command::new(program))
        .args(args)
        .current_dir(cwd)
        .envs(vars.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let state = Arc::new(Mutex::new(RunState::default()));
    let reader = |mut pipe: Box<dyn Read + Send>, err: bool| {
        let (state, wake) = (state.clone(), wake.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            // Bytes leídos que aún no se han pasado a texto: el final de una letra partida entre dos lecturas.
            let mut pending = Vec::new();
            loop {
                let n = pipe.read(&mut chunk).unwrap_or(0);
                pending.extend_from_slice(&chunk[..n]);
                // Al acabar la salida, lo que quede incompleto sale como `�`.
                let cut = if n == 0 { pending.len() } else { complete_len(&pending) };
                let text = String::from_utf8_lossy(&pending[..cut]).into_owned();
                pending.drain(..cut);
                // Con la salida llena se sigue leyendo (si no, el comando se bloquearía) pero sin despertar a la
                // interfaz: con `!yes` redibujaría sin parar.
                let grew = !text.is_empty() && state.lock().is_ok_and(|mut s| {
                    s.push_tail(&text);
                    let buf = if err { &mut s.err } else { &mut s.out };
                    let room = buf.len() < OUTPUT_MAX;
                    if room {
                        buf.push_str(&text);
                    } else if !buf.ends_with(CUT_NOTICE) {
                        buf.push_str(CUT_NOTICE);
                        return true;
                    }
                    room
                });
                if grew {
                    wake();
                }
                if n == 0 {
                    break;
                }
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
        // El comando acaba cuando acaba su shell: un hijo que se separa (`setsid … &`) puede dejar la salida abierta
        // para siempre. Se espera a la salida que quede como mucho `OUTPUT_GRACE`.
        let code = child.wait().ok().map_or(-1, |s| s.code().unwrap_or(-1));
        let deadline = std::time::Instant::now() + OUTPUT_GRACE;
        for r in readers {
            while !r.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if let Ok(mut s) = done.lock() {
            s.code = Some(code);
        }
        wake_end();
    });
    Ok(Run { cmd: argv.join(" "), shared: false, state, pid, term_sent: Default::default() })
}

/// Bytes de `bytes` que se pueden pasar ya a texto: todos menos una letra UTF-8 que empieza en los 3 últimos y aún no
/// ha llegado entera. Un byte inválido no se guarda: sale como `�` en esta lectura.
fn complete_len(bytes: &[u8]) -> usize {
    (bytes.len().saturating_sub(3)..bytes.len())
        .find(|&i| matches!(std::str::from_utf8(&bytes[i..]), Err(e) if e.valid_up_to() == 0 && e.error_len().is_none()))
        .unwrap_or(bytes.len())
}

impl Run {
    /// Corta el comando (`Esc`): señal a su grupo de procesos.
    pub fn kill(&self) {
        if !self.done() {
            let first = !self.term_sent.swap(true, std::sync::atomic::Ordering::Relaxed);
            crate::plataforma::kill_group(self.pid, !first);
        }
    }

    pub fn done(&self) -> bool {
        self.state.lock().map(|s| s.code.is_some()).unwrap_or(true)
    }
}

/// Al soltarlo (se cierra el panel, se pasa a la consola o sale Arusty) el comando muere: SIGTERM y, si a los 2 s
/// sigue, SIGKILL. Sin esto quedaría vivo (no tiene terminal que le mande SIGHUP) ocupando, por ejemplo, un puerto.
impl Drop for Run {
    fn drop(&mut self) {
        if self.done() {
            return;
        }
        crate::plataforma::kill_group(self.pid, false);
        let (pid, state) = (self.pid, self.state.clone());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if state.lock().is_ok_and(|s| s.code.is_none()) {
                crate::plataforma::kill_group(pid, true);
            }
        });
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

    #[cfg(unix)]
    #[test]
    fn ejecuta_y_recoge_la_salida() {
        let run = spawn("printf hola; printf mal >&2", false, Path::new("/tmp"), &[], || {}).unwrap();
        wait(&run);
        let s = run.state.lock().unwrap();
        assert_eq!((s.out.as_str(), s.err.as_str(), s.code), ("hola", "mal", Some(0)));
    }

    #[cfg(unix)]
    #[test]
    fn el_final_de_una_salida_enorme_no_se_pierde() {
        let run = spawn_argv(&["sh".into(), "-c".into(), "yes ñandú | head -c 300000; echo; echo FALLO final".into()], Path::new("/tmp"), || {}).unwrap();
        wait(&run);
        let s = run.state.lock().unwrap();
        assert!(s.tail.ends_with("FALLO final\n") && s.tail.len() <= 2 * TAIL_MAX, "{}", s.tail.len());
        assert!(!s.out.contains("FALLO"));
    }

    #[cfg(windows)]
    #[test]
    fn ejecuta_y_recoge_la_salida_en_pwsh() {
        if crate::pane::tests::pwsh().is_none() {
            return;
        }
        let run = spawn("Write-Output hola; [Console]::Error.Write('mal')", false, &std::env::temp_dir(), &[], || {}).unwrap();
        wait(&run);
        let s = run.state.lock().unwrap();
        assert_eq!((s.out.trim_end(), s.err.as_str(), s.code), ("hola", "mal", Some(0)));
    }

    /// Con la salida redirigida, PowerShell escribe en la página de códigos OEM si no se le dice otra cosa.
    #[cfg(windows)]
    #[test]
    fn la_salida_de_pwsh_en_utf8() {
        if crate::pane::tests::pwsh().is_none() {
            return;
        }
        let run = spawn("Write-Output 'José Pérez ñ'", false, &std::env::temp_dir(), &[], || {}).unwrap();
        wait(&run);
        assert_eq!(run.state.lock().unwrap().out.trim_end(), "José Pérez ñ");
    }

    /// `Esc` mata el árbol: `ping -t` no acaba solo y es nieto de la shell del comando.
    #[cfg(windows)]
    #[test]
    fn esc_corta_un_comando_de_windows() {
        if crate::pane::tests::pwsh().is_none() {
            return;
        }
        let script = "$p = Start-Process ping -ArgumentList '-t','127.0.0.1' -NoNewWindow -PassThru; $p.Id; $p.WaitForExit()";
        let run = spawn(script, false, &std::env::temp_dir(), &[], || {}).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let child = loop {
            let pid = run.state.lock().unwrap().out.lines().find_map(|l| l.trim().parse::<u32>().ok());
            if let Some(pid) = pid {
                break pid;
            }
            assert!(Instant::now() < deadline, "el comando no dijo el pid de ping: {:?}", run.state.lock().unwrap());
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(crate::plataforma::alive(child) && !run.done());
        run.kill();
        let deadline = Instant::now() + Duration::from_secs(3);
        while (crate::plataforma::alive(run.pid) || crate::plataforma::alive(child)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!crate::plataforma::alive(run.pid), "la shell sigue viva");
        assert!(!crate::plataforma::alive(child), "ping sigue vivo");
    }

    #[cfg(unix)]
    #[test]
    fn una_tilde_partida_entre_dos_lecturas_no_sale_rota() {
        // `á` es 0xC3 0xA1: el `sleep` hace que cada byte llegue en una lectura distinta. También en un módulo
        // (`spawn_argv`, sin shell de por medio) y en stderr.
        let argv = ["sh", "-c", r"printf '\303'; printf '\342\202' >&2; sleep 0.3; printf '\241ñ'; printf '\254' >&2"].map(String::from);
        let run = spawn_argv(&argv, Path::new("/tmp"), || {}).unwrap();
        wait(&run);
        let s = run.state.lock().unwrap();
        assert_eq!((s.out.as_str(), s.err.as_str()), ("áñ", "€"));
    }

    #[cfg(unix)]
    #[test]
    fn una_secuencia_que_no_acaba_sale_como_reemplazo() {
        let run = spawn_argv(&["sh", "-c", r"printf 'a\303'"].map(String::from), Path::new("/tmp"), || {}).unwrap();
        wait(&run);
        assert_eq!(run.state.lock().unwrap().out, "a\u{FFFD}");
    }

    #[cfg(unix)]
    #[test]
    fn la_salida_se_recorta() {
        let run = spawn("yes x | head -c 200000", false, Path::new("/tmp"), &[], || {}).unwrap();
        wait(&run);
        let out = &run.state.lock().unwrap().out;
        assert!(out.len() <= OUTPUT_MAX + 8192 + CUT_NOTICE.len(), "como mucho un trozo de más");
        assert!(out.ends_with(CUT_NOTICE), "el recorte se avisa una vez al final");
        assert_eq!(out.matches(CUT_NOTICE).count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn soltar_el_comando_lo_mata() {
        let run = spawn("sleep 30", false, Path::new("/tmp"), &[], || {}).unwrap();
        let pid = run.pid;
        drop(run);
        let t = Instant::now();
        while Path::new(&format!("/proc/{pid}")).exists() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "al cerrar el panel el comando no puede seguir vivo");
    }

    #[cfg(unix)]
    #[test]
    fn un_hijo_que_se_separa_no_deja_el_comando_en_marcha() {
        // La shell acaba, pero un hijo en otra sesión hereda stdout y lo deja abierto.
        let run = spawn("setsid sleep 30 &", false, Path::new("/tmp"), &[], || {}).unwrap();
        wait(&run);
        assert!(run.done(), "el comando acaba cuando acaba su shell");
    }

    #[cfg(unix)]
    #[test]
    fn el_segundo_esc_usa_sigkill() {
        // La shell misma (y su `sleep`) ignoran SIGTERM.
        let run = spawn("exec sh -c \"trap '' TERM; echo listo; sleep 30\"", false, Path::new("/tmp"), &[], || {}).unwrap();
        // Antes de poner su `trap`, SIGTERM sí mataría a la shell: se espera a que lo diga, no un tiempo fijo.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !run.state.lock().unwrap().out.contains("listo") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(run.state.lock().unwrap().out.contains("listo"), "la shell no puso su trap en 10 s");
        run.kill();
        // Una señal ignorada se descarta al enviarla: si la shell no la ignorase, ya estaría muriendo.
        std::thread::sleep(Duration::from_millis(300));
        assert!(!run.done(), "SIGTERM no basta");
        run.kill();
        wait(&run);
        assert!(run.done(), "ignora SIGTERM: el segundo Esc lo mata con SIGKILL");
    }

    #[cfg(unix)]
    #[test]
    fn con_la_salida_llena_no_despierta_a_la_interfaz() {
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = wakes.clone();
        let run = spawn("yes | head -c 2000000", false, Path::new("/tmp"), &[], move || {
            w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })
        .unwrap();
        wait(&run);
        // 2 MB en trozos de 8 KB son unos 245 trozos; tras llenar OUTPUT_MAX (8 trozos) no se despierta más.
        assert!(wakes.load(std::sync::atomic::Ordering::Relaxed) < 30, "{}", wakes.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[cfg(unix)]
    #[test]
    fn esc_corta_el_comando() {
        let run = spawn("sleep 30", false, Path::new("/tmp"), &[], || {}).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let t = Instant::now();
        run.kill();
        wait(&run);
        assert!(run.done() && t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    }
}
