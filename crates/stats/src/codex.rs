//! Sesiones de Codex CLI: `~/.codex/sessions/AAAA/MM/DD/rollout-*.jsonl[.zst]`.
//! Cada línea es `{"timestamp", "type", "payload"}`.
//!
//! Hay dos fuentes de tokens por fichero:
//! - `token_usage_record`: una línea por respuesta del modelo. Solo en versiones recientes.
//! - `event_msg` con `payload.type == "token_count"`: acumulado de la sesión, a veces repetido.
//!   Se cuenta la diferencia con el acumulado anterior. Si el acumulado baja, se ha
//!   reiniciado y se cuenta desde cero.
//!
//! Si el fichero tiene `token_usage_record`, se usan esos y se ignoran los `token_count`.
//! En los ficheros reales los `token_count` se quedan hasta un 3 % por debajo.

use crate::{Agent, FileData, RateLimits, Record, Window, for_each_line, line_ts};
use chrono::{DateTime, Utc};
use memchr::memmem;
use serde::Deserialize;
use std::collections::HashSet;
use std::io;
use std::path::Path;

#[derive(Deserialize)]
struct Line {
    timestamp: DateTime<Utc>,
    #[serde(rename = "type")]
    kind: String,
    payload: Payload,
}

/// Todos los payloads que interesan en un solo struct; cada tipo rellena sus campos.
#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    // session_meta
    id: Option<String>,
    cwd: Option<String>,
    git: Option<Git>,
    // turn_context
    model: Option<String>,
    // token_count
    info: Option<Info>,
    rate_limits: Option<RawLimits>,
    // token_usage_record
    response_id: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Git {
    branch: Option<String>,
}

#[derive(Deserialize)]
struct Info {
    total_token_usage: Option<Usage>,
}

/// `input_tokens` de OpenAI incluye `cached_input_tokens`.
/// `output_tokens` incluye `reasoning_output_tokens`.
#[derive(Deserialize, Clone, Copy, Default, PartialEq)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cached_input_tokens: u64,
    #[serde(default)]
    cache_write_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    reasoning_output_tokens: u64,
}

impl Usage {
    fn sum(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }
    fn minus(&self, prev: &Usage) -> Usage {
        Usage {
            input_tokens: self.input_tokens.saturating_sub(prev.input_tokens),
            cached_input_tokens: self.cached_input_tokens.saturating_sub(prev.cached_input_tokens),
            cache_write_input_tokens: self
                .cache_write_input_tokens
                .saturating_sub(prev.cache_write_input_tokens),
            output_tokens: self.output_tokens.saturating_sub(prev.output_tokens),
            reasoning_output_tokens: self
                .reasoning_output_tokens
                .saturating_sub(prev.reasoning_output_tokens),
        }
    }
}

#[derive(Deserialize)]
struct RawLimits {
    limit_id: Option<String>,
    plan_type: Option<String>,
    primary: Option<RawWindow>,
    secondary: Option<RawWindow>,
}

#[derive(Deserialize)]
struct RawWindow {
    used_percent: f64,
    #[serde(default)]
    window_minutes: u64,
    resets_at: Option<i64>,
    resets_in_seconds: Option<i64>,
}

impl RawWindow {
    fn normalize(self, now: DateTime<Utc>) -> Window {
        let resets_at = match (self.resets_at, self.resets_in_seconds) {
            (Some(at), _) => DateTime::from_timestamp(at, 0),
            (None, Some(secs)) => Some(now + chrono::Duration::seconds(secs)),
            _ => None,
        };
        Window {
            used_percent: self.used_percent,
            window_minutes: self.window_minutes,
            resets_at,
        }
    }
}

pub fn parse_file(path: &Path) -> io::Result<FileData> {
    let mut d = FileData::new(Agent::Codex);
    let finders = [
        b"token_count".as_slice(),
        b"session_meta",
        b"turn_context",
        b"token_usage_record",
    ]
    .map(memmem::Finder::new);

    let mut branch = String::new();
    let mut model = String::from("unknown");
    let mut prev_total = Usage::default();
    let mut from_totals = vec![];
    let mut from_records = vec![];
    let mut seen_responses = HashSet::new();

    for_each_line(path, |line| {
        d.events.extend(line_ts(line));
        if !finders.iter().any(|f| f.find(line).is_some()) {
            return;
        }
        let Ok(l) = serde_json::from_slice::<Line>(line) else {
            return;
        };
        let p = l.payload;
        let record = |u: Usage, session_id: &str| Record {
            agent: Agent::Codex,
            session_id: session_id.to_string(),
            timestamp: l.timestamp,
            project: String::new(),
            cwd: String::new(),
            branch: branch.clone(),
            model: model.clone(),
            input: u.input_tokens.saturating_sub(u.cached_input_tokens),
            cache_read: u.cached_input_tokens,
            cache_write: u.cache_write_input_tokens,
            output: u.output_tokens,
            reasoning: u.reasoning_output_tokens,
            dedup_key: None,
        };
        match (l.kind.as_str(), p.kind.as_deref()) {
            ("session_meta", _) if d.session_id.is_empty() => {
                d.session_id = p.id.unwrap_or_default();
                d.cwd = p.cwd.unwrap_or_default();
                branch = p.git.and_then(|g| g.branch).unwrap_or_default();
            }
            ("turn_context", _) => {
                if let Some(m) = p.model {
                    model = m;
                }
            }
            ("token_usage_record", _) => {
                let (Some(u), Some(id)) = (p.usage, p.response_id) else {
                    return;
                };
                if seen_responses.insert(id) {
                    from_records.push(record(u, &d.session_id));
                }
            }
            ("event_msg", Some("token_count")) => {
                if let Some(total) = p.info.and_then(|i| i.total_token_usage) {
                    let delta = if total.sum() < prev_total.sum() {
                        total
                    } else {
                        total.minus(&prev_total)
                    };
                    prev_total = total;
                    if delta != Usage::default() {
                        from_totals.push(record(delta, &d.session_id));
                    }
                }
                // Algunos eventos (`limit_id: "premium"`) llegan sin ventanas: no dicen nada.
                if let Some(rl) = p
                    .rate_limits
                    .filter(|rl| rl.primary.is_some() || rl.secondary.is_some())
                {
                    d.limits = Some(RateLimits {
                        at: l.timestamp,
                        limit_id: rl.limit_id,
                        plan_type: rl.plan_type,
                        primary: rl.primary.map(|w| w.normalize(l.timestamp)),
                        secondary: rl.secondary.map(|w| w.normalize(l.timestamp)),
                    });
                }
            }
            _ => {}
        }
    })?;
    d.records = if from_records.is_empty() {
        from_totals
    } else {
        from_records
    };
    Ok(d)
}
