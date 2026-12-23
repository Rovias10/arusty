//! `arusty instalar` y `arusty desinstalar`, solo en Windows: en Linux siguen `scripts/instalar.sh` y `scripts/hooks.py`.
//! Instalar copia `arusty.exe` y `arusty-movil.exe` a `%LOCALAPPDATA%\Programs\Arusty`, registra el AUMID de las notificaciones y añade los
//! hooks de Arusty en `%USERPROFILE%\.claude\settings.json` (y en `%USERPROFILE%\.codex\hooks.json` si existe
//! `.codex`); desinstalar quita los hooks y el AUMID.

#[cfg(any(windows, test))]
use serde_json::{Map, Value, json};

#[cfg(any(windows, test))]
/// Eventos de Claude Code con `arusty hook claude`: los mismos que `scripts/hooks.py`.
const EVENTS: [&str; 13] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Notification",
    "Stop",
    "StopFailure",
    "SessionEnd",
    "PreCompact",
    "SubagentStart",
    "SubagentStop",
];

#[cfg(any(windows, test))]
/// Órdenes de Arusty que responden: (evento, matcher, subcomando). Sus eventos están también en `EVENTS`.
const EXTRA: [(&str, Option<&str>, &str); 2] = [("PreToolUse", Some("Bash|PowerShell"), "guardia"), ("SessionStart", None, "contexto")];

pub fn main(remove: bool) -> i32 {
    #[cfg(not(windows))]
    {
        let script = if remove { "scripts/hooks.py --quitar" } else { "scripts/instalar.sh" };
        eprintln!("En Linux, Arusty se instala y desinstala con los scripts del repo: {script}");
        let _ = remove;
        1
    }
    #[cfg(windows)]
    match windows::run(remove) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Arusty: {e}");
            1
        }
    }
}

#[cfg(any(windows, test))]
/// El grupo tiene un hook que lanza `exe`: es de Arusty (como `OURS` en `scripts/hooks.py`).
fn is_ours(group: &Value, exe: &str) -> bool {
    group["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| h["command"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(exe))))
}

#[cfg(any(windows, test))]
/// Un grupo con un hook en forma exec (`command` + `args`, sin shell; code.claude.com/docs/en/hooks).
fn group(exe: &str, args: &[&str], matcher: Option<&str>) -> Value {
    let mut g = Map::new();
    if let Some(m) = matcher {
        g.insert("matcher".into(), m.into());
    }
    g.insert("hooks".into(), json!([{"type": "command", "command": exe, "args": args, "timeout": 5}]));
    Value::Object(g)
}

#[cfg(any(windows, test))]
/// `settings.json` de Claude Code (`text`; vacío si no existe) con los hooks de Arusty (`exe`) añadidos o, con
/// `remove`, quitados. Los demás hooks y el resto del JSON se conservan; las claves salen en orden alfabético
/// (`serde_json` sin `preserve_order`, que cambiaría el tamaño de `Value` en todo el programa). Sin E/S.
pub fn merge_hooks(text: &str, exe: &str, remove: bool) -> Result<String, String> {
    let add = |event: &str| {
        // Sin `matcher`: se aplica a todas las herramientas.
        let mut groups = vec![group(exe, &["hook", "claude"], None)];
        groups.extend(EXTRA.iter().filter(|e| e.0 == event).map(|&(_, matcher, sub)| group(exe, &[sub], matcher)));
        groups
    };
    merge(text, "settings.json", &EVENTS, remove, &|g| is_ours(g, exe), &add)
}

#[cfg(any(windows, test))]
/// Eventos de Codex con `arusty hook codex`: los mismos que `scripts/hooks.py`.
const CODEX_EVENTS: [&str; 7] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "Stop", "SessionEnd"];

#[cfg(any(windows, test))]
/// Como `merge_hooks`, para `hooks.json` de Codex. Cada hook es `"<exe>" hook codex` en una sola cadena, como en
/// `scripts/hooks.py`; los suyos se reconocen con `is_codex_hook`.
// ponytail: forma de los hooks de Codex en Windows sin comprobar (el campo commandWindows del diseño no está documentado); revisar cuando alguien con cuenta lo pruebe
pub fn merge_codex_hooks(text: &str, exe: &str, remove: bool) -> Result<String, String> {
    let ours = |g: &Value| g["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| h["command"].as_str().is_some_and(is_codex_hook)));
    let add = |_: &str| vec![json!({"hooks": [{"type": "command", "command": format!("\"{exe}\" hook codex"), "timeout": 5}]})];
    merge(text, "hooks.json", &CODEX_EVENTS, remove, &ours, &add)
}

#[cfg(any(windows, test))]
/// `command` es `<ruta a arusty> hook codex` (con la ruta entre comillas o sin ellas), sea cual sea la carpeta del
/// `.exe`: el nombre del fichero es `arusty` (o `oxido`, el nombre anterior), sin distinguir mayúsculas. Un
/// `mi-herramienta hook codex-notify` ajeno no lo es.
fn is_codex_hook(command: &str) -> bool {
    let Some(exe) = command.trim().strip_suffix(" hook codex") else { return false };
    let name = exe.trim_matches('"').rsplit(['\\', '/']).next().unwrap_or_default();
    matches!(crate::plataforma::exe_stem(name).as_str(), "arusty" | "oxido")
}

#[cfg(any(windows, test))]
/// Lo común de `merge_hooks` y `merge_codex_hooks`: en cada evento de `events` quita los grupos de Arusty (`ours`) y,
/// salvo con `remove`, añade los que da `add(evento)` al final.
fn merge(
    text: &str,
    file: &str,
    events: &[&str],
    remove: bool,
    ours: &dyn Fn(&Value) -> bool,
    add: &dyn Fn(&str) -> Vec<Value>,
) -> Result<String, String> {
    let mut data: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text).map_err(|e| format!("{file} no es JSON válido ({e}); no se toca"))?
    };
    let root = data.as_object_mut().ok_or_else(|| format!("{file} no es un objeto JSON; no se toca"))?;
    let had_hooks = root.contains_key("hooks");
    let hooks = root.entry("hooks").or_insert_with(|| json!({})).as_object_mut().ok_or_else(|| format!("«hooks» de {file} no es un objeto; no se toca"))?;
    for &event in events {
        let mut groups: Vec<Value> = match hooks.get(event) {
            None => Vec::new(),
            Some(Value::Array(a)) => a.iter().filter(|g| !ours(g)).cloned().collect(),
            Some(_) => return Err(format!("«hooks.{event}» de {file} no es una lista; no se toca")),
        };
        if !remove {
            groups.extend(add(event));
        }
        if groups.is_empty() {
            hooks.remove(event);
        } else {
            hooks.insert(event.into(), Value::Array(groups));
        }
    }
    if hooks.is_empty() && (remove || !had_hooks) {
        root.remove("hooks");
    }
    serde_json::to_string_pretty(&data).map(|s| s + "\n").map_err(|e| e.to_string())
}

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    pub fn run(remove: bool) -> Result<(), String> {
        let local = std::env::var_os("LOCALAPPDATA").ok_or("falta la variable LOCALAPPDATA")?;
        let dir = PathBuf::from(local).join("Programs").join("Arusty");
        let exe = dir.join("arusty.exe");
        if !remove {
            let cur = std::env::current_exe().map_err(|e| format!("no se encuentra el .exe en uso: {e}"))?;
            std::fs::create_dir_all(&dir).map_err(|e| format!("no se pudo crear {}: {e}", dir.display()))?;
            super::copy_exe(&cur, &exe)?;
            println!("Arusty instalado en {}", exe.display());
            // Arusty solo lanza el puente del móvil si está junto a él (`phone::program`).
            let movil = cur.with_file_name(crate::phone::PROGRAM);
            if movil.is_file() {
                super::copy_exe(&movil, &dir.join(crate::phone::PROGRAM))?;
                println!("Puente del móvil instalado en {}", dir.join(crate::phone::PROGRAM).display());
            } else {
                eprintln!("aviso: falta {}; el puente del móvil no se instala", movil.display());
            }
        }
        aumid(remove);
        shortcut(&exe, remove);
        hooks(&exe.to_string_lossy(), remove)?;
        if remove {
            println!("Para quitar el programa, borra la carpeta {}", dir.display());
        }
        Ok(())
    }

    /// Registra (o borra) el AUMID con el que salen las notificaciones (`plataforma::notify`).
    // ponytail: sin `IconUri` (el repo solo trae el icono en SVG); añadirlo con un PNG junto al .exe.
    fn aumid(remove: bool) {
        let key = format!(r"HKCU\{}", crate::plataforma::AUMID_KEY);
        let mut cmd = Command::new("reg.exe");
        if remove {
            cmd.args(["delete", &key, "/f"]);
        } else {
            cmd.args(["add", &key, "/v", "DisplayName", "/t", "REG_SZ", "/d", "Arusty", "/f"]);
        }
        match cmd.stdout(Stdio::null()).stderr(Stdio::null()).status() {
            Ok(s) if s.success() => println!("Notificaciones: AUMID «{}» {}", crate::plataforma::AUMID, if remove { "borrado" } else { "registrado" }),
            _ if remove => {} // no estaba registrado
            _ => eprintln!("aviso: no se pudo registrar el AUMID; las notificaciones saldrán a nombre de PowerShell"),
        }
    }

    /// Crea (o borra) `Arusty.lnk` en el menú Inicio del usuario. Sin crates de COM: lo crea `WScript.Shell` desde
    /// `powershell.exe`, que viene con Windows.
    fn shortcut(exe: &Path, remove: bool) {
        let Some(appdata) = std::env::var_os("APPDATA") else { return };
        let lnk = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Arusty.lnk");
        if remove {
            if std::fs::remove_file(&lnk).is_ok() {
                println!("Menú Inicio: acceso directo borrado");
            }
            return;
        }
        let q = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let script = format!(
            "$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath = '{}'; $s.WorkingDirectory = $env:USERPROFILE; $s.Save()",
            q(&lnk),
            q(exe)
        );
        let ok = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            println!("Menú Inicio: acceso directo en {}", lnk.display());
        } else {
            eprintln!("aviso: no se pudo crear el acceso directo del menú Inicio");
        }
    }

    /// Añade o quita los hooks en `%USERPROFILE%\.claude\settings.json` y, si Codex está instalado, en
    /// `%USERPROFILE%\.codex\hooks.json`.
    fn hooks(exe: &str, remove: bool) -> Result<(), String> {
        let home = std::env::home_dir().ok_or("no se encuentra la carpeta del usuario")?;
        update_hooks(&home.join(".claude"), "settings.json", "Claude Code", remove, |t| super::merge_hooks(t, exe, remove))?;
        update_hooks(&home.join(".codex"), "hooks.json", "Codex", remove, |t| super::merge_codex_hooks(t, exe, remove))
    }

    /// Aplica `merge` a `dir\file` si `dir` existe. La primera vez guarda una copia `<file>.antes-de-arusty`, como
    /// `scripts/hooks.py`, y escribe en un temporal que luego renombra.
    fn update_hooks(dir: &Path, file: &str, label: &str, remove: bool, merge: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
        if !dir.is_dir() {
            println!("{label}: no está instalado ({} no existe), se omite", dir.display());
            return Ok(());
        }
        let path = dir.join(file);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("no se pudo leer {}: {e}", path.display())),
        };
        let new = merge(&text)?;
        let backup = dir.join(format!("{file}.antes-de-arusty"));
        if path.exists() && !backup.exists() {
            std::fs::copy(&path, &backup).map_err(|e| format!("no se pudo copiar {}: {e}", path.display()))?;
        }
        let tmp = dir.join(format!("{file}.arusty-tmp"));
        std::fs::write(&tmp, new).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| format!("no se pudo escribir {}: {e}", path.display()))?;
        println!("{label}: hooks de Arusty {} {}", if remove { "quitados de" } else { "añadidos a" }, path.display());
        Ok(())
    }
}

/// Copia el programa `from` a `to`. Windows deja renombrar un `.exe` abierto pero no sobrescribirlo: el instalado pasa
/// antes a `<nombre>.old.exe`, que el siguiente arranque borra (`clean_old`).
#[cfg(any(windows, test))]
fn copy_exe(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    if to.canonicalize().is_ok_and(|t| from.canonicalize().is_ok_and(|f| f == t)) {
        return Ok(()); // se lanzó desde el instalado: solo se registra
    }
    let old = to.with_extension("old.exe");
    if to.exists() {
        let _ = std::fs::remove_file(&old);
        std::fs::rename(to, &old).map_err(|e| format!("no se pudo apartar {} ({e}); cierra Arusty y repite", to.display()))?;
    }
    if let Err(e) = std::fs::copy(from, to) {
        let _ = std::fs::rename(&old, to);
        return Err(format!("no se pudo copiar {}: {e}", to.display()));
    }
    Ok(())
}

/// Borra los `.old.exe` que deja `arusty instalar` al actualizar un Arusty que estaba abierto.
#[cfg(windows)]
pub fn clean_old() {
    if let Ok(exe) = std::env::current_exe() {
        for name in ["arusty.old.exe", "arusty-movil.old.exe"] {
            let _ = std::fs::remove_file(exe.with_file_name(name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copiar_un_programa_aparta_el_instalado() {
        let dir = std::env::temp_dir().join(format!("arusty-copia-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("inst")).unwrap();
        let (from, to) = (dir.join("arusty-movil.exe"), dir.join("inst").join("arusty-movil.exe"));
        std::fs::write(&from, "uno").unwrap();
        copy_exe(&from, &to).unwrap();
        std::fs::write(&from, "dos").unwrap();
        copy_exe(&from, &to).unwrap();
        copy_exe(&to, &to).unwrap();
        let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap();
        assert_eq!((read(&to), read(&to.with_file_name("arusty-movil.old.exe"))), ("dos".into(), "uno".into()));
        // Sin origen, el instalado vuelve a su sitio.
        std::fs::remove_file(&from).unwrap();
        assert!(copy_exe(&from, &to).is_err());
        assert_eq!(read(&to), "dos");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const EXE: &str = r"C:\Users\José\AppData\Local\Programs\Arusty\arusty.exe";

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn instala_en_un_settings_vacio_o_inexistente() {
        for text in ["", "  \n", "{}"] {
            let v = parse(&merge_hooks(text, EXE, false).unwrap());
            let hooks = v["hooks"].as_object().unwrap();
            assert_eq!(hooks.len(), 13, "los 13 eventos de scripts/hooks.py");
            assert_eq!(v["hooks"]["Stop"], json!([{"hooks": [{"type": "command", "command": EXE, "args": ["hook", "claude"], "timeout": 5}]}]));
            let pre = v["hooks"]["PreToolUse"].as_array().unwrap();
            assert_eq!(pre.len(), 2);
            assert_eq!(pre[1], json!({"matcher": "Bash|PowerShell", "hooks": [{"type": "command", "command": EXE, "args": ["guardia"], "timeout": 5}]}));
            assert_eq!(v["hooks"]["SessionStart"][1]["hooks"][0]["args"], json!(["contexto"]));
            assert!(v["hooks"]["SessionStart"][1].get("matcher").is_none());
        }
    }

    #[test]
    fn instalar_dos_veces_no_duplica() {
        let once = merge_hooks("", EXE, false).unwrap();
        assert_eq!(merge_hooks(&once, EXE, false).unwrap(), once);
        // Windows no distingue mayúsculas en las rutas.
        assert_eq!(merge_hooks(&once, &EXE.to_uppercase(), false).unwrap().matches("\"Stop\"").count(), 1);
    }

    #[test]
    fn instalar_sobre_el_matcher_viejo_lo_sustituye() {
        let old = json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": EXE, "args": ["guardia"], "timeout": 5}]}]}}).to_string();
        let v = parse(&merge_hooks(&old, EXE, false).unwrap());
        let pre = v["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2, "el hook de estado y la guardia, sin el grupo viejo: {pre:?}");
        assert_eq!(pre[1]["matcher"], "Bash|PowerShell");
    }

    #[test]
    fn desinstalar_deja_el_resto_intacto() {
        let user = r#"{"model": "opus", "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "rtk hook"}]}]}, "env": {"A": "1"}}"#;
        let installed = merge_hooks(user, EXE, false).unwrap();
        let v = parse(&installed);
        assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 3, "el de rtk y los dos de Arusty");
        assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "rtk hook", "el del usuario queda primero");
        assert_eq!(parse(&merge_hooks(&installed, EXE, true).unwrap()), parse(user));
        // Sin `hooks` antes de instalar, no queda un `hooks` vacío.
        let plain = r#"{"model": "opus"}"#;
        assert_eq!(parse(&merge_hooks(&merge_hooks(plain, EXE, false).unwrap(), EXE, true).unwrap()), parse(plain));
        assert_eq!(parse(&merge_hooks("", EXE, true).unwrap()), json!({}));
    }

    #[test]
    fn un_settings_que_no_se_entiende_no_se_toca() {
        assert!(merge_hooks("{ roto", EXE, false).is_err());
        assert!(merge_hooks("[1]", EXE, false).is_err());
        assert!(merge_hooks(r#"{"hooks": {"Stop": 3}}"#, EXE, false).is_err());
    }

    #[test]
    fn hooks_de_codex_instala_y_quita() {
        let cmd = format!("\"{EXE}\" hook codex");
        for text in ["", "  \n", "{}"] {
            let v = parse(&merge_codex_hooks(text, EXE, false).unwrap());
            let hooks = v["hooks"].as_object().unwrap();
            assert_eq!(hooks.len(), 7, "los 7 eventos de Codex de scripts/hooks.py");
            assert!(!hooks.contains_key("PostToolUseFailure"), "eso es solo de Claude");
            assert_eq!(v["hooks"]["Stop"], json!([{"hooks": [{"type": "command", "command": cmd, "timeout": 5}]}]), "sin matcher");
        }
        // Dos veces no duplica; Windows no distingue mayúsculas en la ruta del .exe, pero el comando es una cadena: la ruta
        // nueva sustituye a la vieja por llevar `hook codex`.
        let once = merge_codex_hooks("", EXE, false).unwrap();
        assert_eq!(merge_codex_hooks(&once, EXE, false).unwrap(), once);
        assert_eq!(merge_codex_hooks(&once, r"D:\otro\arusty.exe", false).unwrap().matches("\"Stop\"").count(), 1);
        // Hooks ajenos parecidos: ni instalar ni quitar los tocan.
        let foreign = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mi-herramienta hook codex-notify"}]}, {"hooks": [{"type": "command", "command": "otro hook codex"}]}]}}"#;
        let with = merge_codex_hooks(foreign, EXE, false).unwrap();
        assert_eq!(parse(&with)["hooks"]["Stop"].as_array().unwrap().len(), 3);
        assert_eq!(parse(&merge_codex_hooks(&with, EXE, true).unwrap()), parse(foreign));
        // Quitar deja intacto el hook de otro y lo que no es de hooks.
        let user = r#"{"model": "x", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "otro-programa hook", "timeout": 9}]}]}}"#;
        let installed = merge_codex_hooks(user, EXE, false).unwrap();
        let stop = parse(&installed)["hooks"]["Stop"].clone();
        assert_eq!(stop.as_array().unwrap().len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "otro-programa hook", "el del usuario queda primero");
        assert_eq!(parse(&merge_codex_hooks(&installed, EXE, true).unwrap()), parse(user));
        assert_eq!(parse(&merge_codex_hooks("", EXE, true).unwrap()), json!({}));
        assert!(merge_codex_hooks("{ roto", EXE, false).is_err());
    }
}
