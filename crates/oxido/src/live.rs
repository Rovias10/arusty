//! Estado en vivo de las sesiones. Los hooks de Claude Code y de Codex ejecutan `oxido hook <agente>`,
//! que traduce su entrada a un `HookEvent`; Óxido lo recibe por un socket y mantiene el estado de cada sesión.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stats::Agent;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// La sesión arranca, se reanuda o empieza de nuevo tras `/clear`.
    Start,
    /// El usuario mandó un mensaje.
    Prompt,
    /// El agente va a usar una herramienta.
    Tool,
    ToolDone,
    /// El agente pide permiso.
    Permission,
    /// Claude lleva un rato esperando al usuario.
    Idle,
    /// Fin del turno.
    Stop,
    /// La sesión terminó.
    End,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookEvent {
    pub agent: Agent,
    pub session: String,
    pub kind: Kind,
    /// Herramienta y objetivo («Edit app.rs») o motivo del permiso.
    pub detail: Option<String>,
    pub cwd: String,
    /// PID del proceso del agente.
    pub pid: Option<u32>,
    /// Milisegundos Unix.
    pub at: u64,
}

/// «Edit app.rs», «Bash cargo»: herramienta y, si se puede, a qué afecta.
fn tool_detail(v: &Value) -> Option<String> {
    let tool = v["tool_name"].as_str()?;
    let input = &v["tool_input"];
    let target = input["file_path"]
        .as_str()
        .and_then(|p| Path::new(p).file_name()?.to_str())
        .or_else(|| input["command"].as_str().and_then(|c| c.split_whitespace().next()));
    Some(match target {
        Some(t) => format!("{tool} {t}"),
        None => tool.to_string(),
    })
}

/// Traduce el JSON que el agente pasa a un hook. `None` si no es un evento que interese o si está roto.
pub fn parse_hook(agent: Agent, stdin: &str, pid: Option<u32>, now_ms: u64) -> Option<HookEvent> {
    let v: Value = serde_json::from_str(stdin).ok()?;
    let session = v["session_id"].as_str().filter(|s| !s.is_empty())?.to_string();
    let (kind, detail) = match v["hook_event_name"].as_str()? {
        "SessionStart" => (Kind::Start, None),
        "UserPromptSubmit" => (Kind::Prompt, None),
        "PreToolUse" => (Kind::Tool, tool_detail(&v)),
        "PostToolUse" => (Kind::ToolDone, None),
        "PermissionRequest" => (Kind::Permission, v["tool_name"].as_str().map(String::from)),
        "Notification" => match v["notification_type"].as_str()? {
            "permission_prompt" => (Kind::Permission, v["message"].as_str().map(String::from)),
            "idle_prompt" => (Kind::Idle, None),
            _ => return None,
        },
        "Stop" => (Kind::Stop, None),
        "SessionEnd" => (Kind::End, None),
        _ => return None,
    };
    Some(HookEvent { agent, session, kind, detail, cwd: v["cwd"].as_str().unwrap_or("").to_string(), pid, at: now_ms })
}

/// Padre de un proceso según `<proc_root>/<pid>/stat`. El nombre del proceso va entre paréntesis y puede
/// tener espacios, así que se lee lo que hay después del último `)`.
fn parent(pid: u32, proc_root: &Path) -> Option<u32> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn is_agent(pid: u32, proc_root: &Path) -> bool {
    let Ok(raw) = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")) else { return false };
    let args: Vec<String> = raw.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    let base = |a: &str| Path::new(a).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    match base(args.first().map(String::as_str).unwrap_or("")).as_str() {
        "claude" | "claude.exe" | "codex" => true,
        "node" => args.iter().skip(1).any(|a| a.contains("codex") || a.contains("claude")),
        _ => false,
    }
}

/// Primer antepasado de `start` (incluido) que es el proceso de un agente. Los hooks corren dentro de una
/// shell, así que el padre directo no sirve. Como mucho 16 saltos.
pub fn agent_pid(start: u32, proc_root: &Path) -> Option<u32> {
    let mut pid = start;
    for _ in 0..16 {
        if is_agent(pid, proc_root) {
            return Some(pid);
        }
        pid = parent(pid, proc_root).filter(|p| *p > 1)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use stats::Agent;

    fn ev(agent: Agent, json: &str) -> Option<HookEvent> {
        parse_hook(agent, json, Some(42), 1_000)
    }

    #[test]
    fn traduce_eventos_claude() {
        let base = |name: &str, extra: &str| format!(r#"{{"session_id":"s1","cwd":"/r","transcript_path":"/t.jsonl","hook_event_name":"{name}"{extra}}}"#);
        let kind = |name: &str, extra: &str| ev(Agent::Claude, &base(name, extra)).map(|e| (e.kind, e.detail));
        assert_eq!(kind("SessionStart", r#","source":"startup""#), Some((Kind::Start, None)));
        assert_eq!(kind("UserPromptSubmit", r#","prompt":"hola""#), Some((Kind::Prompt, None)));
        assert_eq!(kind("PreToolUse", r#","tool_name":"Edit","tool_input":{"file_path":"/r/crates/x/app.rs"}"#), Some((Kind::Tool, Some("Edit app.rs".into()))));
        assert_eq!(kind("PreToolUse", r#","tool_name":"Bash","tool_input":{"command":"cargo test -p oxido"}"#), Some((Kind::Tool, Some("Bash cargo".into()))));
        assert_eq!(kind("PostToolUse", r#","tool_name":"Bash""#), Some((Kind::ToolDone, None)));
        assert_eq!(kind("PermissionRequest", r#","tool_name":"Bash""#), Some((Kind::Permission, Some("Bash".into()))));
        assert_eq!(kind("Notification", r#","notification_type":"permission_prompt","message":"Claude needs your permission to use Bash""#), Some((Kind::Permission, Some("Claude needs your permission to use Bash".into()))));
        assert_eq!(kind("Notification", r#","notification_type":"idle_prompt","message":"waiting""#), Some((Kind::Idle, None)));
        assert_eq!(kind("Notification", r#","notification_type":"auth_success""#), None);
        assert_eq!(kind("Stop", ""), Some((Kind::Stop, None)));
        assert_eq!(kind("SessionEnd", r#","reason":"exit""#), Some((Kind::End, None)));
        let e = ev(Agent::Claude, &base("Stop", "")).unwrap();
        assert_eq!((e.session.as_str(), e.cwd.as_str(), e.pid, e.at, e.agent), ("s1", "/r", Some(42), 1_000, Agent::Claude));
    }

    #[test]
    fn traduce_eventos_codex() {
        let e = ev(Agent::Codex, r#"{"session_id":"c1","cwd":"/r","hook_event_name":"PermissionRequest","tool_name":"shell"}"#).unwrap();
        assert_eq!((e.kind, e.detail.as_deref(), e.agent), (Kind::Permission, Some("shell"), Agent::Codex));
        assert_eq!(ev(Agent::Codex, r#"{"session_id":"c1","hook_event_name":"Stop"}"#).unwrap().kind, Kind::Stop);
    }

    #[test]
    fn entrada_rota_no_da_evento() {
        for bad in ["", "{", "[]", r#"{"hook_event_name":"Stop"}"#, r#"{"session_id":"s","hook_event_name":"Inventado"}"#] {
            assert!(ev(Agent::Claude, bad).is_none(), "{bad:?}");
        }
    }

    /// Crea un `/proc` falso: cada proceso con su `stat` (ppid en el 4.º campo) y su `cmdline`.
    fn fake_proc(name: &str, procs: &[(u32, u32, &str)]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("oxido-proc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (pid, ppid, cmd) in procs {
            let d = root.join(pid.to_string());
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("stat"), format!("{pid} (x y) S {ppid} 1 1 0")).unwrap();
            std::fs::write(d.join("cmdline"), cmd.replace(' ', "\0")).unwrap();
        }
        root
    }

    #[test]
    fn pid_del_agente() {
        let root = fake_proc("arbol", &[(10, 1, "/usr/bin/fish"), (20, 10, "/home/u/.local/bin/claude --resume x"), (30, 20, "/bin/sh -c oxido hook claude"), (40, 30, "oxido hook claude")]);
        assert_eq!(agent_pid(40, &root), Some(20));
        let root = fake_proc("codex", &[(5, 1, "node /x/@openai/codex/bin/codex.js"), (6, 5, "/x/vendor/bin/codex"), (7, 6, "sh -c hook")]);
        assert_eq!(agent_pid(7, &root), Some(6), "el primer antepasado que es codex");
        let root = fake_proc("sin", &[(3, 1, "bash"), (4, 3, "sh")]);
        assert_eq!(agent_pid(4, &root), None);
    }
}
