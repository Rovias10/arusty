//! Uso del plan: límites de Claude Code (lo que guarda en `~/.claude.json`) y de Codex (su último `rate_limits`).
//! Todo se lee en local; nada llama a ninguna API.

use serde_json::Value;
use std::path::Path;
use std::time::{Duration, SystemTime};

pub const SESSION_5H: &str = "Sesión (5 h)";
pub const WEEKLY: &str = "Semanal (7 días)";

/// Un límite del plan: «Sesión (5 h)», «Semanal (7 días)», «Fable (7 días)»…
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub label: String,
    /// De 0 a 100.
    pub percent: f32,
    pub resets_at: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanUsage {
    /// Cuándo obtuvo el agente estos datos. Claude Code los refresca mientras se usa.
    pub fetched_at: SystemTime,
    pub plan: Option<String>,
    pub email: Option<String>,
    pub limits: Vec<Limit>,
}

/// «default_claude_max_5x» → «Max 5x».
pub fn plan_name(tier: &str) -> String {
    for (key, name) in [("max_20x", "Max 20x"), ("max_5x", "Max 5x"), ("pro", "Pro"), ("team", "Team"), ("enterprise", "Enterprise")] {
        if tier.contains(key) {
            return name.into();
        }
    }
    tier.into()
}

fn time(v: &Value) -> Option<SystemTime> {
    v.as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(SystemTime::from)
}

/// Lee el uso de `~/.claude.json`. `None` si el fichero no tiene `cachedUsageUtilization`.
pub fn parse_claude(json: &str) -> Option<PlanUsage> {
    let root: Value = serde_json::from_str(json).ok()?;
    let cached = root.get("cachedUsageUtilization")?;
    let u = &cached["utilization"];
    let percent = |l: &Value| l["percent_precise"].as_f64().or_else(|| l["percent"].as_f64()).unwrap_or(0.0) as f32;
    let limits: Vec<Limit> = match u["limits"].as_array() {
        Some(list) => list
            .iter()
            .map(|l| {
                let label = match l["kind"].as_str().unwrap_or("") {
                    "session" => SESSION_5H.to_string(),
                    "weekly_all" => WEEKLY.to_string(),
                    kind => match l["scope"]["model"]["display_name"].as_str() {
                        Some(model) => format!("{model} (7 días)"),
                        None => kind.replace('_', " "),
                    },
                };
                Limit { label, percent: percent(l), resets_at: time(&l["resets_at"]) }
            })
            .collect(),
        // Versiones anteriores de Claude Code solo traen `five_hour` y `seven_day`.
        None => [("five_hour", SESSION_5H), ("seven_day", WEEKLY)]
            .into_iter()
            .filter(|(k, _)| u[*k].is_object())
            .map(|(k, label)| Limit {
                label: label.into(),
                percent: u[k]["utilization_precise"].as_f64().or_else(|| u[k]["utilization"].as_f64()).unwrap_or(0.0) as f32,
                resets_at: time(&u[k]["resets_at"]),
            })
            .collect(),
    };
    let account = &root["oauthAccount"];
    Some(PlanUsage {
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_millis(cached["fetchedAtMs"].as_u64().unwrap_or(0)),
        plan: account["userRateLimitTier"].as_str().map(plan_name),
        email: account["emailAddress"].as_str().map(String::from),
        limits,
    })
}

pub fn read_claude(path: &Path) -> Option<PlanUsage> {
    parse_claude(&std::fs::read_to_string(path).ok()?)
}

/// Límites de Codex a partir del último `rate_limits` que guardó en un rollout.
pub fn from_codex(rl: &stats::RateLimits) -> PlanUsage {
    let window = |w: &stats::Window| Limit {
        label: match w.window_minutes {
            300 => SESSION_5H.into(),
            10080 => WEEKLY.into(),
            m => format!("{m} min"),
        },
        percent: w.used_percent as f32,
        resets_at: w.resets_at.map(SystemTime::from),
    };
    PlanUsage {
        fetched_at: SystemTime::from(rl.at),
        plan: rl.plan_type.clone(),
        email: None,
        limits: [&rl.primary, &rl.secondary].into_iter().flatten().map(window).collect(),
    }
}

/// Los límites que enseña «Cuenta y uso» plegado: el de 5 h y el semanal, en ese orden.
pub fn summary_limits(limits: &[Limit]) -> (Option<&Limit>, Option<&Limit>) {
    (limits.iter().find(|l| l.label == SESSION_5H), limits.iter().find(|l| l.label == WEEKLY))
}

/// Límites de Codex del rollout más reciente que los tenga. Los de subagentes no traen `rate_limits`,
/// así que se prueban los diez más recientes.
pub fn read_codex(roots: &[std::path::PathBuf]) -> Option<PlanUsage> {
    let mut files: Vec<(SystemTime, std::path::PathBuf)> = vec![];
    for root in roots {
        stats::walk(root, &mut |p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if let (true, Ok(m)) = (name.starts_with("rollout-"), std::fs::metadata(p).and_then(|m| m.modified())) {
                files.push((m, p.to_path_buf()));
            }
        });
    }
    files.sort_by_key(|(m, _)| std::cmp::Reverse(*m));
    files.iter().take(10).find_map(|(_, p)| stats::parse_codex_file(p).ok()?.limits.as_ref().map(from_codex))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_JSON: &str = r#"{
      "oauthAccount": {"emailAddress": "yo@ejemplo.com", "userRateLimitTier": "default_claude_max_5x"},
      "cachedUsageUtilization": {
        "fetchedAtMs": 1796297896746,
        "utilization": {
          "five_hour": {"utilization": 37, "resets_at": "2026-12-03T12:49:59.623079+00:00"},
          "seven_day": {"utilization": 36, "resets_at": "2026-12-05T17:59:59.623101+00:00"},
          "limits": [
            {"kind": "session", "percent": 37, "percent_precise": 36.4, "severity": "normal", "resets_at": "2026-12-03T12:49:59.623079+00:00", "scope": null},
            {"kind": "weekly_all", "percent": 36, "percent_precise": 35.7, "severity": "normal", "resets_at": "2026-12-05T17:59:59.623101+00:00", "scope": null},
            {"kind": "weekly_scoped", "percent": 0, "percent_precise": 0, "severity": "normal", "resets_at": "2026-12-05T18:00:00+00:00",
             "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}}
          ]
        }
      }
    }"#;

    #[test]
    fn limites_del_resumen() {
        let l = |label: &str, percent| Limit { label: label.into(), percent, resets_at: None };
        let list = [l("Fable (7 días)", 1.0), l(WEEKLY, 71.0), l(SESSION_5H, 36.0)];
        let (five, week) = summary_limits(&list);
        assert_eq!((five.map(|x| x.percent), week.map(|x| x.percent)), (Some(36.0), Some(71.0)));
        assert_eq!(summary_limits(&[]), (None, None));
    }

    #[test]
    fn lee_limites_de_claude() {
        let u = parse_claude(CLAUDE_JSON).unwrap();
        assert_eq!(u.plan.as_deref(), Some("Max 5x"));
        assert_eq!(u.email.as_deref(), Some("yo@ejemplo.com"));
        assert_eq!(u.fetched_at, SystemTime::UNIX_EPOCH + Duration::from_millis(1796297896746));
        let labels: Vec<(&str, f32)> = u.limits.iter().map(|l| (l.label.as_str(), l.percent)).collect();
        assert_eq!(labels, [("Sesión (5 h)", 36.4), ("Semanal (7 días)", 35.7), ("Fable (7 días)", 0.0)]);
        let reset = u.limits[0].resets_at.unwrap();
        assert_eq!(reset.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(), 1796302199);
    }

    #[test]
    fn sin_lista_usa_cinco_horas_y_semanal() {
        let json = CLAUDE_JSON.replace("\"limits\"", "\"otra_cosa\"");
        let labels: Vec<String> = parse_claude(&json).unwrap().limits.into_iter().map(|l| l.label).collect();
        assert_eq!(labels, ["Sesión (5 h)", "Semanal (7 días)"]);
    }

    #[test]
    fn sin_datos_de_uso_no_hay_nada() {
        assert!(parse_claude(r#"{"oauthAccount": {}}"#).is_none());
        assert!(parse_claude("{roto").is_none());
    }

    #[test]
    fn nombres_de_plan() {
        assert_eq!(plan_name("default_claude_max_20x"), "Max 20x");
        assert_eq!(plan_name("default_claude_pro"), "Pro");
        assert_eq!(plan_name("raro"), "raro");
    }

    #[test]
    fn limites_de_codex() {
        let rl = stats::RateLimits {
            at: chrono::DateTime::from_timestamp(1_790_000_000, 0).unwrap(),
            limit_id: Some("codex".into()),
            plan_type: Some("plus".into()),
            primary: Some(stats::Window { used_percent: 37.0, window_minutes: 300, resets_at: chrono::DateTime::from_timestamp(1_790_003_600, 0) }),
            secondary: Some(stats::Window { used_percent: 71.0, window_minutes: 10080, resets_at: None }),
        };
        let u = from_codex(&rl);
        assert_eq!(u.plan.as_deref(), Some("plus"));
        let labels: Vec<(&str, f32)> = u.limits.iter().map(|l| (l.label.as_str(), l.percent)).collect();
        assert_eq!(labels, [("Sesión (5 h)", 37.0), ("Semanal (7 días)", 71.0)]);
    }
}
