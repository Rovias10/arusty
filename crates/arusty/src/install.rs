//! `arusty instalar` y `arusty desinstalar`, solo en Windows: en Linux siguen `scripts/instalar.sh` y `scripts/hooks.py`.
//! Instalar copia el `.exe` a `%LOCALAPPDATA%\Programs\Arusty`, registra el AUMID de las notificaciones y añade los
//! hooks de Arusty en `%USERPROFILE%\.claude\settings.json`; desinstalar quita los hooks y el AUMID.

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
const EXTRA: [(&str, Option<&str>, &str); 2] = [("PreToolUse", Some("Bash"), "guardia"), ("SessionStart", None, "contexto")];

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
    let mut data: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text).map_err(|e| format!("settings.json no es JSON válido ({e}); no se toca"))?
    };
    let root = data.as_object_mut().ok_or("settings.json no es un objeto JSON; no se toca")?;
    let had_hooks = root.contains_key("hooks");
    let hooks = root.entry("hooks").or_insert_with(|| json!({})).as_object_mut().ok_or("«hooks» de settings.json no es un objeto; no se toca")?;
    for event in EVENTS {
        let mut groups: Vec<Value> = match hooks.get(event) {
            None => Vec::new(),
            Some(Value::Array(a)) => a.iter().filter(|g| !is_ours(g, exe)).cloned().collect(),
            Some(_) => return Err(format!("«hooks.{event}» de settings.json no es una lista; no se toca")),
        };
        if !remove {
            // Sin `matcher`: se aplica a todas las herramientas.
            groups.push(group(exe, &["hook", "claude"], None));
            groups.extend(EXTRA.iter().filter(|e| e.0 == event).map(|&(_, matcher, sub)| group(exe, &[sub], matcher)));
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
            copy_self(&dir, &exe)?;
            println!("Arusty instalado en {}", exe.display());
        }
        aumid(remove);
        shortcut(&exe, remove);
        hooks(&exe.to_string_lossy(), remove)?;
        if remove {
            println!("Para quitar el programa, borra la carpeta {}", dir.display());
        }
        Ok(())
    }

    /// Copia el `.exe` en uso a `exe`. Windows deja renombrar un `.exe` abierto pero no sobrescribirlo: el instalado
    /// pasa antes a `arusty.old.exe`, que el siguiente arranque borra (`clean_old`).
    fn copy_self(dir: &Path, exe: &Path) -> Result<(), String> {
        let cur = std::env::current_exe().map_err(|e| format!("no se encuentra el .exe en uso: {e}"))?;
        if exe.canonicalize().is_ok_and(|p| cur.canonicalize().is_ok_and(|c| c == p)) {
            return Ok(()); // se lanzó desde el instalado: solo se registra
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("no se pudo crear {}: {e}", dir.display()))?;
        let old = dir.join("arusty.old.exe");
        if exe.exists() {
            let _ = std::fs::remove_file(&old);
            std::fs::rename(exe, &old).map_err(|e| format!("no se pudo apartar el Arusty instalado ({e}); ciérralo y repite"))?;
        }
        if let Err(e) = std::fs::copy(&cur, exe) {
            let _ = std::fs::rename(&old, exe);
            return Err(format!("no se pudo copiar Arusty a {}: {e}", exe.display()));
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

    /// Añade o quita los hooks en `%USERPROFILE%\.claude\settings.json`. La primera vez guarda una copia
    /// `settings.json.antes-de-arusty`, como `scripts/hooks.py`.
    fn hooks(exe: &str, remove: bool) -> Result<(), String> {
        let claude = std::env::home_dir().ok_or("no se encuentra la carpeta del usuario")?.join(".claude");
        if !claude.is_dir() {
            println!("Claude Code: no está instalado ({} no existe), se omite", claude.display());
            return Ok(());
        }
        let path = claude.join("settings.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("no se pudo leer {}: {e}", path.display())),
        };
        let new = super::merge_hooks(&text, exe, remove)?;
        let backup = claude.join("settings.json.antes-de-arusty");
        if path.exists() && !backup.exists() {
            std::fs::copy(&path, &backup).map_err(|e| format!("no se pudo copiar {}: {e}", path.display()))?;
        }
        let tmp = claude.join("settings.json.arusty-tmp");
        std::fs::write(&tmp, new).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| format!("no se pudo escribir {}: {e}", path.display()))?;
        println!("Claude Code: hooks de Arusty {} {}", if remove { "quitados de" } else { "añadidos a" }, path.display());
        Ok(())
    }
}

/// Borra el `arusty.old.exe` que deja `arusty instalar` al actualizar un Arusty que estaba abierto.
#[cfg(windows)]
pub fn clean_old() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_file_name("arusty.old.exe"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(pre[1], json!({"matcher": "Bash", "hooks": [{"type": "command", "command": EXE, "args": ["guardia"], "timeout": 5}]}));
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
}
