//! Cuentas de Claude gestionadas con `cswap` (claude-swap). Arusty solo lee `cswap list --json` y lanza
//! `cswap run N -- …`, que aísla cada cuenta con su propio `CLAUDE_CONFIG_DIR` sin tocar el login normal.

use crate::usage::Limit;
use serde_json::Value;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub number: u32,
    pub email: String,
    pub alias: Option<String>,
    pub plan: Option<String>,
    /// La cuenta global de Claude Code (la que usan VS Code y `claude` a secas).
    pub active: bool,
    pub limits: Vec<Limit>,
    /// `true` si `cswap` no pudo leer el uso actual y estos límites son los últimos buenos.
    pub stale: bool,
}

impl Account {
    /// Alias de `cswap` o, si no tiene, el correo.
    pub fn name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.email)
    }

    /// Para la pestaña: el alias o la parte del correo antes de la arroba.
    pub fn short(&self) -> &str {
        self.alias.as_deref().unwrap_or_else(|| self.email.split('@').next().unwrap_or(&self.email))
    }
}

fn time(v: &Value) -> Option<SystemTime> {
    v.as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(SystemTime::from)
}

fn limits(usage: &Value) -> Vec<Limit> {
    let limit = |label: String, w: &Value| Limit { label, percent: w["pct"].as_f64().unwrap_or(0.0) as f32, resets_at: time(&w["resetsAt"]) };
    let mut out = vec![];
    if usage["fiveHour"].is_object() {
        out.push(limit(crate::usage::SESSION_5H.into(), &usage["fiveHour"]));
    }
    if usage["sevenDay"].is_object() {
        out.push(limit(crate::usage::WEEKLY.into(), &usage["sevenDay"]));
    }
    for s in usage["scoped"].as_array().into_iter().flatten() {
        out.push(limit(format!("{} (7 días)", s["name"].as_str().unwrap_or("?")), s));
    }
    out
}

/// Lee la salida de `cswap list --json`.
pub fn parse_list(json: &str) -> Option<Vec<Account>> {
    let root: Value = serde_json::from_str(json).ok()?;
    let accounts = root["accounts"].as_array()?;
    Some(
        accounts
            .iter()
            .map(|a| {
                let mut current = limits(&a["usage"]);
                let stale = current.is_empty() && a["lastGoodUsage"].is_object();
                if stale {
                    current = limits(&a["lastGoodUsage"]);
                }
                Account {
                    number: a["number"].as_u64().unwrap_or(0) as u32,
                    email: a["email"].as_str().unwrap_or("").to_string(),
                    alias: a["alias"].as_str().map(String::from),
                    plan: a["plan"]["label"].as_str().map(String::from),
                    active: a["active"].as_bool().unwrap_or(false),
                    limits: current,
                    stale,
                }
            })
            .collect(),
    )
}

/// Ejecuta `cswap list --json`. `None` si `cswap` no está instalado o falla.
pub fn list() -> Option<Vec<Account>> {
    let out = crate::plataforma::no_window(&mut std::process::Command::new("cswap")).args(["list", "--json"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_list(&String::from_utf8_lossy(&out.stdout))
}

/// Orden para lanzar Claude Code con `args`: con una cuenta, a través de `cswap run N -- …`.
pub fn claude_argv(account: Option<u32>, args: &[&str]) -> Vec<String> {
    let mut argv: Vec<String> = match account {
        None => vec!["claude".into()],
        Some(n) => vec!["cswap".into(), "run".into(), n.to_string()],
    };
    if account.is_some() && !args.is_empty() {
        argv.push("--".into());
    }
    argv.extend(args.iter().map(|a| a.to_string()));
    argv
}

/// Cambia la cuenta global de Claude Code (`cswap switch N`). Afecta también a VS Code.
pub fn switch_global(number: u32) -> Result<(), String> {
    let out = crate::plataforma::no_window(&mut std::process::Command::new("cswap")).args(["switch", &number.to_string()]).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{
      "schemaVersion": 1, "activeAccountNumber": 1,
      "accounts": [
        {"number": 1, "email": "ana@example.com", "organizationName": "Example Org", "active": true, "usageStatus": "ok",
         "plan": {"label": "Team"},
         "usage": {"fiveHour": {"pct": 45.0, "resetsAt": "2026-12-03T12:49:59+00:00"},
                   "sevenDay": {"pct": 37.0, "resetsAt": "2026-12-05T17:59:59+00:00"},
                   "scoped": [{"pct": 0.0, "resetsAt": "2026-12-05T18:00:00+00:00", "name": "Fable"}]}},
        {"number": 2, "email": "yo@gmail.com", "alias": "personal", "active": false, "usageStatus": "ok",
         "plan": {"label": "Pro"},
         "usage": {"fiveHour": {"pct": 100.0, "resetsAt": "2026-12-03T14:29:59+00:00"}}},
        {"number": 3, "email": "otra@hotmail.com", "active": false, "usageStatus": "unavailable", "plan": {"label": "Free"},
         "usage": {}, "lastGoodUsage": {"sevenDay": {"pct": 44.0, "resetsAt": "2026-11-25T22:59:00+00:00"}}}
      ]
    }"#;

    #[test]
    fn lee_cuentas_de_cswap() {
        let a = parse_list(LIST).unwrap();
        assert_eq!(a.len(), 3);
        assert_eq!((a[0].number, a[0].active, a[0].plan.as_deref()), (1, true, Some("Team")));
        assert_eq!(a[0].name(), "ana@example.com");
        assert_eq!(a[1].name(), "personal", "el alias de cswap manda sobre el correo");
        let limits: Vec<(&str, f32)> = a[0].limits.iter().map(|l| (l.label.as_str(), l.percent)).collect();
        assert_eq!(limits, [("Sesión (5 h)", 45.0), ("Semanal (7 días)", 37.0), ("Fable (7 días)", 0.0)]);
        assert!(!a[0].stale);
        assert_eq!(a[2].limits.len(), 1, "sin uso actual, usa el último bueno");
        assert!(a[2].stale);
        assert!(parse_list("{roto").is_none());
    }

    #[test]
    fn orden_de_claude_con_y_sin_cuenta() {
        assert_eq!(claude_argv(None, &["--resume", "abc"]), ["claude", "--resume", "abc"]);
        assert_eq!(claude_argv(Some(2), &["--resume", "abc"]), ["cswap", "run", "2", "--", "--resume", "abc"]);
        assert_eq!(claude_argv(Some(3), &[]), ["cswap", "run", "3"]);
    }

    #[test]
    fn nombre_corto() {
        let a = &parse_list(LIST).unwrap()[0];
        assert_eq!(a.short(), "ana");
    }
}
