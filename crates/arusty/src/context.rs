//! `arusty contexto`: hook `SessionStart` de Claude Code. Si el proceso lleva `ARUSTY_ENTORNO` (el panel usa un entorno
//! de `entornos.toml`), le dice a Claude en qué entorno trabaja (`additionalContext`). Sin entorno, sin salida. Siempre
//! sale con 0.

use serde_json::json;
use std::io::Read;

/// «Este panel usa el entorno prod (AWS_PROFILE=prod-admin, región eu-west-1). <aviso>». `profile` y `region` salen
/// de las variables del proceso (las que valen de verdad); `aviso`, de la clave `aviso` de ese entorno en
/// `entornos.toml`. Lo que falta no se escribe.
pub fn text(name: &str, profile: Option<&str>, region: Option<&str>, aviso: Option<&str>) -> String {
    let vars: Vec<String> = [profile.map(|p| format!("AWS_PROFILE={p}")), region.map(|r| format!("región {r}"))].into_iter().flatten().collect();
    let mut out = format!("Este panel usa el entorno {name}");
    if !vars.is_empty() {
        out += &format!(" ({})", vars.join(", "));
    }
    out.push('.');
    if let Some(a) = aviso.map(str::trim).filter(|a| !a.is_empty()) {
        out += &format!(" {a}");
    }
    out
}

/// La clave `aviso` del `[[entorno]]` con ese `nombre` en el texto de `entornos.toml`. Lectura mínima y tolerante: un
/// fichero roto, sin ese entorno o sin `aviso` da `None`.
pub fn aviso(entornos: &str, name: &str) -> Option<String> {
    let v: toml::Table = toml::from_str(entornos).ok()?;
    v.get("entorno")?
        .as_array()?
        .iter()
        .find(|e| e.get("nombre").and_then(|n| n.as_str()) == Some(name))?
        .get("aviso")?
        .as_str()
        .map(String::from)
}

/// Salida del hook para Claude Code.
pub fn output(text: &str) -> String {
    json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}).to_string()
}

pub fn run() -> ! {
    let _ = std::panic::catch_unwind(|| {
        // El JSON del hook no hace falta, pero se lee para que Claude Code no escriba en una tubería cerrada.
        let _ = std::io::stdin().take(1 << 20).read_to_end(&mut Vec::new());
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let Some(name) = crate::envs::current() else { return };
        let file = std::fs::read_to_string(crate::config_path().with_file_name("entornos.toml")).unwrap_or_default();
        let region = var("AWS_REGION").or_else(|| var("AWS_DEFAULT_REGION"));
        println!("{}", output(&text(&name, var("AWS_PROFILE").as_deref(), region.as_deref(), aviso(&file, &name).as_deref())));
    });
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texto_del_entorno() {
        assert_eq!(
            text("prod", Some("prod-admin"), Some("eu-west-1"), Some("Pregunta antes de cambiar nada. ")),
            "Este panel usa el entorno prod (AWS_PROFILE=prod-admin, región eu-west-1). Pregunta antes de cambiar nada."
        );
        assert_eq!(text("dev", None, Some("eu-west-1"), None), "Este panel usa el entorno dev (región eu-west-1).");
        assert_eq!(text("local", None, None, Some("")), "Este panel usa el entorno local.");
    }

    #[test]
    fn aviso_del_fichero_de_entornos() {
        let f = r#"
[[entorno]]
nombre = "dev"
color = "verde"

[[entorno]]
nombre = "prod"
color = "rojo"
aviso = "Es producción: nada de cambios sin preguntar."
otra_clave = 3
env = { AWS_PROFILE = "prod-admin" }
"#;
        assert_eq!(aviso(f, "prod").as_deref(), Some("Es producción: nada de cambios sin preguntar."));
        assert_eq!(aviso(f, "dev"), None);
        assert_eq!(aviso(f, "otro"), None);
        assert_eq!(aviso("[[entorno]\nroto", "prod"), None);
        assert_eq!(aviso("entorno = 3", "prod"), None);
    }

    #[test]
    fn salida_con_additional_context() {
        let v: serde_json::Value = serde_json::from_str(&output("hola")).unwrap();
        assert_eq!(v, json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "hola"}}));
    }
}
