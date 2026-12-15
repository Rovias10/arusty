//! Windows.

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::path::Path;

/// En Windows el perfil del usuario ya es privado por la ACL que hereda: no hace falta nada.
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o
}

pub fn private_dir(b: &mut DirBuilder) -> &mut DirBuilder {
    b
}

pub fn make_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Las rutas de Windows no son bytes arbitrarios: los bytes se leen como UTF-8.
pub fn os_string_from_bytes(b: Vec<u8>) -> OsString {
    String::from_utf8_lossy(&b).into_owned().into()
}

/// Lanza `c` en su propio grupo de procesos (`CREATE_NEW_PROCESS_GROUP`).
pub fn new_group(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0000_0200)
}

/// Corta `pid` y sus descendientes con `taskkill /T` (`/F` con `hard`). Sin `/F`, Windows pide cerrar solo a los
/// programas con ventana.
// ponytail: taskkill mata el árbol por PID padre; Job Object cuando la fase 3 ofrezca !comando en Windows.
pub fn kill_group(pid: u32, hard: bool) {
    let pid = pid.to_string();
    let mut args = vec!["/T", "/PID", pid.as_str()];
    if hard {
        args.insert(0, "/F");
    }
    let _ = std::process::Command::new("taskkill")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// `explorer` abre una URL en el navegador y un fichero o una carpeta con su programa, sin pasar por `cmd` (que
/// interpretaría el `&` de una URL).
pub const OPENER: &str = "explorer";

/// Ruta de `name` en el `PATH`, probando también las extensiones de `PATHEXT` (`code` es `code.cmd`).
pub fn find_program(name: &str) -> Option<std::path::PathBuf> {
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let exts: Vec<&str> = exts.split(';').filter(|e| !e.is_empty()).collect();
    super::find_in(name, &std::env::var_os("PATH")?, &exts)
}

/// `pwsh` si está en el `PATH`; si no, `powershell.exe`.
pub fn default_shell() -> String {
    super::default_shell_with(find_program("pwsh"))
}

/// AUMID con el que salen las notificaciones si `oxido instalar` lo registró, y su clave bajo `HKEY_CURRENT_USER`.
pub const AUMID: &str = "Oxido";
pub const AUMID_KEY: &str = r"Software\Classes\AppUserModelId\Oxido";

/// `AUMID` si está registrado; si no, el de PowerShell, que todo Windows trae (la notificación sale a su nombre).
fn app_id() -> &'static str {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW};
    let key: Vec<u16> = AUMID_KEY.encode_utf16().chain([0]).collect();
    let mut h = std::ptr::null_mut();
    // SAFETY: `key` acaba en 0 y `h` solo se cierra si se abrió.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_READ, &mut h) } == 0 {
        unsafe { RegCloseKey(h) };
        AUMID
    } else {
        tauri_winrt_notification::Toast::POWERSHELL_APP_ID
    }
}

/// Toast de Windows con `title` y `body` (vacío: sin cuerpo), mostrado desde su propio hilo. Con `go`, lleva el botón
/// «Ir», y `go` se llama al pulsarlo o al pulsar la notificación. Solo mientras está en pantalla: sin servidor COM,
/// desde el Centro de actividades el clic no llega (decisión del usuario).
pub fn notify(title: String, body: String, go: Option<super::OnGo>) {
    std::thread::spawn(move || {
        use tauri_winrt_notification::Toast;
        let mut toast = Toast::new(app_id()).title(&title);
        if !body.is_empty() {
            toast = toast.text1(&body);
        }
        if let Some(go) = go {
            // `on_activated` pide `Fn`: el `FnOnce` se saca una sola vez.
            let go = std::sync::Mutex::new(Some(go));
            toast = toast.add_button("Ir", "ir").on_activated(move |_| {
                if let Some(f) = go.lock().ok().and_then(|mut g| g.take()) {
                    f(None);
                }
                Ok(())
            });
        }
        if let Err(e) = toast.show() {
            eprintln!("aviso: no se pudo mostrar la notificación: {e}");
        }
    });
}
