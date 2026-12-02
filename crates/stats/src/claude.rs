//! Transcripts de Claude Code: `~/.claude/projects/<cwd codificado>/<sesión>.jsonl`.
//! Los subagentes van en `<sesión>/subagents/agent-*.jsonl` con el `sessionId` del padre.

use crate::{Agent, FileData, Record, for_each_line, line_ts};
use chrono::{DateTime, Utc};
use memchr::memmem;
use serde::Deserialize;
use std::io;
use std::path::Path;

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "sessionId", default)]
    session_id: String,
    timestamp: Option<DateTime<Utc>>,
    #[serde(default)]
    cwd: String,
    #[serde(rename = "gitBranch", default)]
    git_branch: String,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    #[serde(default)]
    model: String,
    usage: Option<Usage>,
}

/// `input_tokens` no incluye la caché.
#[derive(Deserialize)]
struct Usage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    output_tokens_details: Option<OutputDetails>,
}

#[derive(Deserialize)]
struct OutputDetails {
    thinking_tokens: Option<u64>,
}

pub fn parse_file(path: &Path) -> io::Result<FileData> {
    let mut d = FileData::new(Agent::Claude);
    let usage_key = memmem::Finder::new(b"\"usage\"");
    for_each_line(path, |line| {
        d.events.extend(line_ts(line));
        if usage_key.find(line).is_none() {
            return;
        }
        let Ok(l) = serde_json::from_slice::<Line>(line) else {
            return;
        };
        let (Some(ts), Some(msg)) = (l.timestamp, l.message) else {
            return;
        };
        let Some(u) = msg.usage else { return };
        if l.kind != "assistant" {
            return;
        }
        let r = Record {
            agent: Agent::Claude,
            session_id: l.session_id,
            timestamp: ts,
            project: String::new(),
            cwd: l.cwd,
            branch: l.git_branch,
            model: msg.model,
            input: u.input_tokens.unwrap_or(0),
            cache_read: u.cache_read_input_tokens.unwrap_or(0),
            cache_write: u.cache_creation_input_tokens.unwrap_or(0),
            output: u.output_tokens.unwrap_or(0),
            reasoning: u.output_tokens_details.and_then(|o| o.thinking_tokens).unwrap_or(0),
            dedup_key: msg.id.zip(l.request_id).map(|(m, r)| format!("{m}:{r}")),
        };
        // Los mensajes `<synthetic>` (errores locales) llegan con todo a cero.
        if r.input + r.cache_read + r.cache_write + r.output == 0 {
            return;
        }
        if d.session_id.is_empty() {
            d.session_id = r.session_id.clone();
            d.cwd = r.cwd.clone();
        }
        d.records.push(r);
    })?;
    Ok(d)
}
