//! Panel de un módulo personal: un hilo ejecuta su `leer` cada `cada` segundos y deja los bloques en `Shared`.
// TODO(tarea 5): quitar cuando app.rs use el módulo
#![allow(dead_code)]

use crate::modules::{Block, Module};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Tiempo máximo de una lectura de `leer`.
pub const LEER_TIMEOUT: Duration = Duration::from_secs(30);
/// Paso de las esperas del hilo: lo que tarda en ver la parada o `refresh`.
const STEP: Duration = Duration::from_millis(100);

/// Ejecuta `leer` en `module.dir` y lee sus bloques. Lo corta si pasa de `timeout`.
pub fn read_once(module: &Module, timeout: Duration) -> Result<Vec<Block>, String> {
    read_until(module, timeout, &AtomicBool::new(false))
}

/// `read_once` que además corta `leer` en cuanto `stop` vale `true`.
fn read_until(module: &Module, timeout: Duration, stop: &AtomicBool) -> Result<Vec<Block>, String> {
    let argv = module.read.as_deref().ok_or("el módulo no tiene `leer`")?;
    let run = crate::bang::spawn_argv(argv, &module.dir, || {}).map_err(|e| format!("no se pudo lanzar `{}`: {e}", argv[0]))?;
    let start = Instant::now();
    // ponytail: sondeo cada 20 ms mientras corre `leer`; un canal en `wake` si llega a importar.
    while !run.done() {
        if stop.load(Ordering::Relaxed) {
            // Al soltarse, `Run` manda SIGTERM y, a los 2 s, SIGKILL.
            return Err("parado".into());
        }
        if start.elapsed() > timeout {
            // SIGTERM y, si en 0,5 s no ha salido, SIGKILL.
            run.kill();
            for _ in 0..25 {
                if run.done() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            run.kill();
            let s = run.state.lock().map(|s| s.err.clone()).unwrap_or_default();
            return Err(format!("tardó más de {} s{}", timeout.as_secs(), tail(&s)));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let s = run.state.lock().map_err(|_| "estado envenenado")?;
    match s.code {
        Some(0) => crate::modules::parse_output(&s.out),
        code => Err(format!("salió con código {}{}", code.unwrap_or(-1), tail(&s.err))),
    }
}

/// Las últimas 5 líneas de stderr, tras un salto de línea; vacío si no hay.
fn tail(err: &str) -> String {
    let lines: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
    let last = &lines[lines.len().saturating_sub(5)..];
    if last.is_empty() { String::new() } else { format!("\n{}", last.join("\n")) }
}

/// Lo que comparten el hilo de lectura y la interfaz.
pub struct Shared {
    pub module: Result<Module, String>,
    pub blocks: Vec<Block>,
    pub error: Option<String>,
    pub read_at: Option<Instant>,
    pub reading: bool,
}

pub struct ModulePane {
    path: PathBuf,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    now: Arc<AtomicBool>,
}

impl ModulePane {
    pub fn new(path: PathBuf, wake: impl Fn() + Send + Sync + Clone + 'static) -> ModulePane {
        let pane = ModulePane::idle(path);
        let (path, shared, stop, now) = (pane.path.clone(), pane.shared.clone(), pane.stop.clone(), pane.now.clone());
        std::thread::Builder::new()
            .name("oxido-modulo".into())
            .spawn(move || run(&path, &shared, &stop, &now, wake))
            .expect("hilo del módulo");
        pane
    }

    /// Panel sin hilo: el estado inicial.
    fn idle(path: PathBuf) -> ModulePane {
        let shared = Shared { module: Err(String::new()), blocks: vec![], error: None, read_at: None, reading: true };
        ModulePane { path, shared: Arc::new(Mutex::new(shared)), stop: Default::default(), now: Default::default() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// El `nombre` del módulo o, si el fichero falla, el nombre del fichero sin `.toml`.
    pub fn name(&self) -> String {
        self.shared().module.as_ref().map(|m| m.name.clone()).unwrap_or_else(|_| stem(&self.path))
    }

    pub fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Lee ya, sin esperar a `cada`.
    pub fn refresh(&self) {
        self.now.store(true, Ordering::Relaxed);
    }
}

impl Drop for ModulePane {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// El bucle del hilo: relee el `.toml` si cambia, ejecuta `leer` y espera `cada`.
fn run(path: &Path, shared: &Mutex<Shared>, stop: &AtomicBool, now: &AtomicBool, wake: impl Fn()) {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    let mut modified: Option<SystemTime> = None;
    while !stop.load(Ordering::Relaxed) {
        now.store(false, Ordering::Relaxed);
        let changed = match std::fs::metadata(path).and_then(|m| m.modified()) {
            Err(e) => {
                modified = None;
                Some(Err(format!("no se puede leer {}: {e}", path.display())))
            }
            Ok(t) if modified != Some(t) => {
                modified = Some(t);
                Some(
                    std::fs::read_to_string(path)
                        .map_err(|e| format!("no se puede leer {}: {e}", path.display()))
                        .and_then(|text| crate::modules::parse(&text, &stem(path), &home)),
                )
            }
            Ok(_) => None,
        };
        let module = {
            let mut s = lock();
            if let Some(m) = changed
                && m != s.module
            {
                s.module = m;
                drop(s);
                wake();
                s = lock();
            }
            s.module.clone()
        };
        if let Ok(m) = &module
            && m.read.is_some()
        {
            lock().reading = true;
            let result = read_until(m, LEER_TIMEOUT, stop);
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let mut s = lock();
            let before = (s.blocks.clone(), s.error.clone());
            match result {
                Ok(blocks) => (s.blocks, s.error) = (blocks, None),
                Err(e) => s.error = Some(e),
            }
            (s.read_at, s.reading) = (Some(Instant::now()), false);
            let changed = before != (s.blocks.clone(), s.error.clone());
            drop(s);
            if changed {
                wake();
            }
        } else {
            lock().reading = false;
        }
        // Con el fichero roto se vuelve a mirar cada segundo: arreglarlo se ve enseguida.
        let every = module.as_ref().map_or(Duration::from_secs(1), |m| m.every);
        let until = Instant::now() + every;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) && !now.load(Ordering::Relaxed) {
            std::thread::sleep(STEP);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::parse;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn espera(cond: impl Fn() -> bool, plazo: Duration) {
        let t = Instant::now();
        while !cond() {
            assert!(t.elapsed() < plazo, "no se cumplió en {plazo:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn carpeta(nombre: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oxido-module-view-{nombre}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const UN_BLOQUE: &str = r#"echo '{"bloques":[{"tipo":"cifra","valor":"3"}]}'"#;

    fn modulo(dir: &Path, sh: &str) -> PathBuf {
        let path = dir.join("modulo.toml");
        let sh = sh.replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(&path, format!("cada = 1\nleer = [\"sh\", \"-c\", \"{sh}\"]\n")).unwrap();
        path
    }

    #[test]
    fn lee_y_pinta_los_bloques() {
        let path = modulo(&carpeta("lee"), UN_BLOQUE);
        let pane = ModulePane::new(path, || {});
        espera(|| !pane.shared().blocks.is_empty(), Duration::from_secs(3));
        assert_eq!(pane.name(), "modulo");
        assert!(pane.shared().error.is_none());
    }

    #[test]
    fn leer_que_falla_conserva_los_bloques() {
        let dir = carpeta("falla");
        let marca = dir.join("marca");
        let sh = format!("if [ -e {m} ]; then echo roto >&2; exit 3; fi; touch {m}; {UN_BLOQUE}", m = marca.display());
        let pane = ModulePane::new(modulo(&dir, &sh), || {});
        espera(
            || pane.shared().error.as_deref().is_some_and(|e| e.contains("código 3") && e.contains("roto")),
            Duration::from_secs(4),
        );
        assert_eq!(pane.shared().blocks.len(), 1);
    }

    #[test]
    fn leer_que_no_acaba_se_corta() {
        let m = parse("leer = [\"sh\", \"-c\", \"yes\"]", "m", Path::new("/")).unwrap();
        let t = Instant::now();
        let err = read_once(&m, Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("tardó") && t.elapsed() < Duration::from_secs(3), "{err} {:?}", t.elapsed());
    }

    #[test]
    fn toml_roto_conserva_los_bloques() {
        let path = modulo(&carpeta("roto"), UN_BLOQUE);
        let pane = ModulePane::new(path.clone(), || {});
        espera(|| !pane.shared().blocks.is_empty(), Duration::from_secs(3));
        let texto = std::fs::read_to_string(&path).unwrap();
        // Otra fecha de modificación aunque el sistema de ficheros redondee.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, format!("{texto}confirmr = true\n")).unwrap();
        espera(|| pane.shared().module.as_ref().is_err_and(|e| e.contains("confirmr")), Duration::from_secs(4));
        assert_eq!(pane.shared().blocks.len(), 1);
    }

    #[test]
    fn fichero_borrado_da_error() {
        let pane = ModulePane::new(carpeta("borrado").join("no-existe.toml"), || {});
        espera(|| pane.shared().module.as_ref().is_err_and(|e| e.contains("no-existe.toml")), Duration::from_secs(2));
        assert_eq!(pane.name(), "no-existe");
    }
}
