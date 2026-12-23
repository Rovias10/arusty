//! Primitivas del sistema operativo que se usan desde varios ficheros, con la misma firma en Unix (`unix.rs`) y en
//! Windows (`windows.rs`). Los detalles de una sola línea se quedan con `#[cfg]` en su sitio, no aquí.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

use std::ffi::OsStr;
use std::path::PathBuf;

/// Lo que hace «Ir» en una notificación (`notify`). Recibe el token de xdg-activation si el sistema lo dio.
pub type OnGo = Box<dyn FnOnce(Option<String>) + Send>;

/// Un puerto local donde escucha un proceso (`listening`). En Windows no se sabe cuál: `pid` es 0 y no hay `name` ni `cwd`.
#[derive(Clone, Debug, PartialEq)]
pub struct Listening {
    pub port: u16,
    pub pid: u32,
    pub name: String,
    pub cwd: Option<PathBuf>,
}

/// Primer `name` con una de `exts` (`""` es el nombre tal cual) que es un fichero en alguna carpeta de `path` (con el
/// formato de `PATH`). En Windows no se prueba el nombre sin extensión, como `cmd`: junto a `code.cmd`, VS Code deja un
/// guion `code` para WSL que `CreateProcess` no puede lanzar.
pub(crate) fn find_in(name: &str, path: &OsStr, exts: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| exts.iter().map(|e| dir.join(format!("{name}{e}"))).find(|p| p.is_file()))
}

/// `CreateProcessW` lee el programa del principio de la línea de órdenes, y alacritty lo escribe sin comillas: con un
/// espacio (`C:\Program Files\...`), Windows probaría antes `C:\Program.exe`. Se compila también en Unix para probarla.
#[cfg(any(windows, test))]
pub(crate) fn quote_program(p: &str) -> String {
    if p.contains(' ') && !p.starts_with('"') { format!("\"{p}\"") } else { p.to_string() }
}

/// `explorer` separa sus objetos por comas: cada argumento que no es una opción (`/select,`) va entre comillas, para
/// que `https://x.dev/,C:\malo.exe` siga siendo uno solo. Las URLs con `"` no llegan aquí (`links::allowed_url`).
#[cfg(any(windows, test))]
pub(crate) fn explorer_args(args: &[String]) -> Vec<String> {
    args.iter().map(|a| if a.starts_with('/') { a.clone() } else { format!("\"{a}\"") }).collect()
}

/// Shell por defecto en Windows: PowerShell 7 (`pwsh`) si está instalado; si no, el `powershell.exe` de `System32`, que
/// trae todo Windows. Se compila también en Unix para probarla.
#[cfg(any(windows, test))]
pub(crate) fn default_shell_with(pwsh: Option<PathBuf>) -> String {
    pwsh.map_or_else(|| "powershell.exe".into(), |p| p.to_string_lossy().into_owned())
}

/// Argv que abre PowerShell (`shell`: `pwsh` o `powershell.exe`), ejecuta `script` y deja la shell abierta
/// (`-NoExit`; el guion sale con `exit` si no hace falta). `script` lee `args` en `$argv`.
///
/// PowerShell no tiene una forma segura de pasar argumentos a un guion en línea que sirva en la 5.1 y en la 7:
/// `-Command` junta todo lo que le sigue en el texto del guion, `-CommandWithArgs` es solo de la 7.4 y
/// `-EncodedArguments` no está documentado. Así que `args` viajan en base64 dentro de comillas simples: su alfabeto
/// (`A-Za-z0-9+/=`) no puede cerrar la comilla, y el guion los decodifica como datos. El guion entero va en
/// `-EncodedCommand` (UTF-16LE en base64): así las comillas del guion no pasan por las reglas de la CRT.
#[cfg(any(windows, test))]
pub(crate) fn powershell_argv(shell: &str, script: &str, args: &[String]) -> Vec<String> {
    powershell_with(&[shell, "-NoLogo", "-NoExit"], script, args)
}

/// Como `powershell_argv`, pero la shell sale al acabar el guion: sin perfil (`-NoProfile`) y sin preguntar
/// (`-NonInteractive`), para correr una orden y leer su salida.
///
/// Se compila también en Linux: los bloques `pwsh` de las recetas la usan con `pwsh` del `PATH`.
pub(crate) fn powershell_run_argv(shell: &str, script: &str, args: &[String]) -> Vec<String> {
    powershell_with(&[shell, "-NoLogo", "-NoProfile", "-NonInteractive"], &format!("{RUN_PREFIX}\n{script}"), args)
}

/// Delante del guion de `powershell_run_argv`: con la salida redirigida, PowerShell escribe con la página de códigos de
/// la consola (OEM) y quien la lee espera UTF-8. Sin BOM: con él, la primera línea saldría con un carácter de más.
const RUN_PREFIX: &str = "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)";

fn powershell_with(head: &[&str], script: &str, args: &[String]) -> Vec<String> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let list = args.iter().map(|a| format!("'{}'", b64.encode(a))).collect::<Vec<_>>().join(",");
    let full = format!(
        "$argv = @(@({list}) | ForEach-Object {{ [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($_)) }})\n{script}"
    );
    let utf16: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
    head.iter().chain(&["-EncodedCommand"]).map(|s| s.to_string()).chain([b64.encode(utf16)]).collect()
}

/// `root` y todos sus descendientes, a partir de pares `(pid, padre)`. Windows no reasigna los huérfanos y reutiliza
/// los PID: un ciclo (7 → 8 → 7) no cuelga porque cada PID se visita una vez. Se compila también en Unix para probarla.
#[cfg(any(windows, test))]
pub(crate) fn descendants(pairs: &[(u32, u32)], root: u32) -> Vec<u32> {
    let mut seen = vec![root];
    let mut i = 0;
    while i < seen.len() {
        let parent = seen[i];
        for (pid, _) in pairs.iter().filter(|(_, p)| *p == parent) {
            if !seen.contains(pid) {
                seen.push(*pid);
            }
        }
        i += 1;
    }
    seen
}

/// Ruta absoluta del disco local. En Windows, solo con letra de unidad (`is_drive_path`): un `is_dir` sobre una ruta UNC
/// (`\\servidor\x`, `//servidor/x`, `\\?\UNC\…`) abriría una conexión SMB y mandaría el hash NTLM del usuario.
pub fn is_local_absolute(path: &str) -> bool {
    #[cfg(windows)]
    return is_drive_path(path);
    #[cfg(unix)]
    return path.starts_with('/');
}

/// Se puede mirar en disco `path`, una ruta sacada de un texto que no escribió el usuario: la salida de un panel, un
/// transcript o la respuesta de un agente. En Unix, siempre. En Windows, `exists()` o `metadata()` sobre una ruta de
/// red (`\\servidor\x`, `//servidor/x`, `\\?\UNC\…`) abre una conexión SMB y manda el hash NTLM del usuario: ver
/// `windows_may_check_on_disk`. Va antes de cada acceso a disco con una ruta así.
pub fn may_check_on_disk(path: &std::path::Path) -> bool {
    #[cfg(windows)]
    return windows_may_check_on_disk(&path.to_string_lossy());
    #[cfg(unix)]
    {
        let _ = path;
        true
    }
}

/// En Windows, de un texto solo se miran en disco las rutas relativas (las une `cwd` del panel o el documento) y las
/// de una letra de unidad, también con `\\?\` delante. Las que empiezan por `\` o `/` sin letra de unidad (UNC,
/// `\\.\`, `\\?\UNC\`, `\foo`) no. Se compila también en Unix para probarla.
#[cfg(any(windows, test))]
pub(crate) fn windows_may_check_on_disk(path: &str) -> bool {
    match path.strip_prefix(r"\\?\") {
        Some(rest) => is_drive_path(rest),
        None => is_drive_path(path) || !path.starts_with(['\\', '/']),
    }
}

/// `C:\…` o `C:/…`. No valen `C:foo` ni `\foo`, que dependen de la unidad o de la carpeta actual, ni las rutas UNC o de
/// dispositivo (`\\?\`, `\\.\`). Se compila también en Unix para probarla.
#[cfg(any(windows, test))]
pub(crate) fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic())
}

/// Nombre de un ejecutable de Windows tal como lo compara `live::is_agent`: en minúsculas y sin `.exe`.
pub(crate) fn exe_stem(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    name.strip_suffix(".exe").map(str::to_string).unwrap_or(name)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine;

    /// El guion de un `-EncodedCommand`.
    pub(crate) fn decode_powershell(encoded: &str) -> String {
        let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap();
        String::from_utf16(&bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap()
    }

    /// Los argumentos que `powershell_argv` deja en `$argv`, leídos del guion como haría PowerShell.
    pub(crate) fn powershell_args(script: &str) -> Vec<String> {
        let list = script.split_once("@(@(").unwrap().1.split_once(')').unwrap().0;
        list.split(',').filter(|s| !s.is_empty()).map(|s| {
            let b = s.strip_prefix('\'').unwrap().strip_suffix('\'').unwrap();
            assert!(b.chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)), "solo base64 entre comillas: {b}");
            String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b).unwrap()).unwrap()
        }).collect()
    }

    /// `\\.\` + la ruta de `path` (un fichero local que existe), para probar que una ruta que no es de disco no llega
    /// a `exists()`: sin el filtro, `exists()` la encontraría.
    #[cfg(windows)]
    pub(crate) fn device_path(path: &std::path::Path) -> String {
        format!(r"\\.\{}", path.canonicalize().unwrap().display().to_string().trim_start_matches(r"\\?\"))
    }

    #[test]
    fn de_un_texto_solo_se_miran_en_disco_las_rutas_locales_en_windows() {
        for ok in [r"C:\a.txt", "c:/a", r"\\?\C:\x", "src/a.rs", "~/a.rs", "a.txt", "C:foo"] {
            assert!(windows_may_check_on_disk(ok), "{ok}");
        }
        for bad in [r"\\servidor\x\a.txt", "//servidor/x", r"\\?\UNC\s\x", r"\\.\pipe\x", r"\\.\C:\x", r"\foo", "/tmp/x", r"\\?\Volume{1}\a"] {
            assert!(!windows_may_check_on_disk(bad), "{bad}");
        }
    }

    #[test]
    fn solo_rutas_con_letra_de_unidad() {
        for ok in [r"C:\Users\José Pérez", "c:/tmp", r"Z:\"] {
            assert!(is_drive_path(ok), "{ok}");
        }
        for bad in [r"\\host\share", "//host/share", r"\\?\UNC\h\s", r"\\?\C:\x", r"\\.\pipe\x", "C:foo", r"\foo", "/tmp", "1:/x", ""] {
            assert!(!is_drive_path(bad), "{bad}");
        }
    }

    #[test]
    fn powershell_recibe_los_argumentos_como_datos() {
        let args = ["a b".to_string(), "x'; calc; '".into(), "$(calc)".into(), "José ‘’".into()];
        let argv = powershell_argv("powershell.exe", "& $argv[0]", &args);
        assert_eq!(argv[..4], ["powershell.exe", "-NoLogo", "-NoExit", "-EncodedCommand"]);
        assert_eq!(argv.len(), 5);
        let script = decode_powershell(&argv[4]);
        assert!(script.ends_with("\n& $argv[0]"), "{script}");
        assert!(!script.contains("calc") && !script.contains("José"), "{script}");
        assert_eq!(powershell_args(&script), args);
        assert!(powershell_args(&decode_powershell(&powershell_argv("pwsh", "", &[])[4])).is_empty());
    }

    #[test]
    fn powershell_run_argv_no_deja_la_shell_abierta() {
        let args = ["a b".to_string(), "José".into()];
        let argv = powershell_run_argv("pwsh", "& $argv[0]", &args);
        assert!(argv.contains(&"-NoProfile".to_string()) && argv.contains(&"-NonInteractive".to_string()), "{argv:?}");
        assert!(!argv.contains(&"-NoExit".to_string()), "{argv:?}");
        let script = decode_powershell(argv.last().unwrap());
        assert!(script.ends_with("\n& $argv[0]"), "{script}");
        assert!(script.contains("\n[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n"), "salida en UTF-8: {script}");
        assert_eq!(powershell_args(&script), args);
        // La shell interactiva de los paneles no cambia la codificación.
        assert!(!decode_powershell(powershell_argv("pwsh", "x", &[]).last().unwrap()).contains("OutputEncoding"));
    }

    #[test]
    fn descendientes_de_un_arbol() {
        // 1 → 2, 3; 2 → 4, 5; 5 → 6 (nieto); 7 ↔ 8 es un ciclo de PID reutilizados; 9 no tiene que ver.
        let pairs = [(1, 0), (2, 1), (3, 1), (4, 2), (5, 2), (6, 5), (7, 8), (8, 7), (9, 0)];
        let mut d = descendants(&pairs, 1);
        d.sort();
        assert_eq!(d, [1, 2, 3, 4, 5, 6]);
        assert_eq!(descendants(&pairs, 5), [5, 6]);
        assert_eq!(descendants(&pairs, 3), [3]);
        let mut c = descendants(&pairs, 7);
        c.sort();
        assert_eq!(c, [7, 8]);
        assert_eq!(descendants(&pairs, 99), [99]);
    }

    /// Mide un árbol vivo en Windows. Wine devuelve 0 en `PrivateUsage` de `K32GetProcessMemoryInfo`: ahí se salta la
    /// comprobación de los bytes, salvo en el CI de GitHub (`GITHUB_ACTIONS`), donde falla.
    #[cfg(windows)]
    #[test]
    fn uso_de_un_arbol_vivo() {
        let mut child = no_window(std::process::Command::new("ping").args(["-n", "5", "127.0.0.1"]))
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let usage = tree_usage(&[pid, u32::MAX - 1]);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[1], None, "un PID que no existe");
        let Some((bytes, _)) = usage[0] else { panic!("la raíz existe: {usage:?}") };
        if bytes == 0 {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "el CI de Windows no mide la memoria: {usage:?}");
            eprintln!("sin bytes privados (Wine): no se comprueban");
        }
    }

    #[test]
    fn bytes_utf8_a_ruta() {
        assert_eq!(os_string_from_bytes("C:\\Users\\José Pérez".into()), std::ffi::OsString::from("C:\\Users\\José Pérez"));
    }

    #[cfg(unix)]
    #[test]
    fn private_crea_el_fichero_con_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("arusty-plataforma-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x");
        private(std::fs::OpenOptions::new().write(true).create(true)).open(&f).unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn find_in_prueba_las_extensiones() {
        let dir = std::env::temp_dir().join(format!("arusty-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("code.cmd"), "").unwrap();
        std::fs::write(dir.join("code"), "").unwrap(); // el guion sh que VS Code deja junto a `code.cmd`
        assert_eq!(find_in("code", dir.as_os_str(), &[".exe", ".cmd"]), Some(dir.join("code.cmd")));
        assert_eq!(find_in("code", dir.as_os_str(), &[""]), Some(dir.join("code")));
        assert_eq!(find_in("nada", dir.as_os_str(), &[".exe", ".cmd"]), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn el_programa_con_espacios_va_entre_comillas() {
        assert_eq!(quote_program("C:\\Program Files\\PowerShell\\7\\pwsh.exe"), "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\"");
        assert_eq!(quote_program("cmd"), "cmd");
        assert_eq!(quote_program("\"C:\\a b\\x.exe\""), "\"C:\\a b\\x.exe\"");
    }

    #[test]
    fn explorer_recibe_cada_objeto_entre_comillas() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(explorer_args(&a(&["https://x.dev/,C:\\malo.exe"])), a(&["\"https://x.dev/,C:\\malo.exe\""]));
        assert_eq!(explorer_args(&a(&["/select,", "C:\\a,b.rs"])), a(&["/select,", "\"C:\\a,b.rs\""]));
    }

    #[test]
    fn un_hijo_vivo_tiene_padre_y_al_acabar_no_esta_vivo() {
        #[cfg(unix)]
        let (mut child, name) = (std::process::Command::new("sleep").arg("2").spawn().unwrap(), "sleep");
        #[cfg(windows)]
        let (mut child, name) = (
            std::process::Command::new("cmd").args(["/c", "ping -n 2 127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap(),
            "cmd",
        );
        let pid = child.id();
        assert!(alive(pid));
        assert_eq!(parent(pid), Some(std::process::id()));
        // Justo tras `spawn`, el hijo puede no haber llegado al `exec`: su línea de órdenes sale vacía o es la del padre.
        let is_child = |cmd: &[String]| cmd.first().and_then(|c| std::path::Path::new(c).file_name()?.to_str()) == Some(name);
        let mut cmd = command_line(pid);
        for _ in 0..50 {
            if is_child(&cmd) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cmd = command_line(pid);
        }
        assert!(is_child(&cmd), "{cmd:?}");
        child.wait().unwrap();
        assert!(!alive(pid));
        assert_eq!(parent(pid), None);
    }

    #[test]
    fn nombre_del_exe_sin_extension() {
        assert_eq!(exe_stem("node.exe"), "node");
        assert_eq!(exe_stem("Claude.EXE"), "claude");
        assert_eq!(exe_stem("codex-acp"), "codex-acp");
    }

    #[test]
    fn sin_pwsh_la_shell_es_powershell() {
        assert_eq!(default_shell_with(None), "powershell.exe");
        assert_eq!(default_shell_with(Some("C:\\pwsh\\pwsh.exe".into())), "C:\\pwsh\\pwsh.exe");
    }
}
