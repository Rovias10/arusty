//! `oxido guardia` de extremo a extremo: el binario recibe el JSON del hook `PreToolUse` por stdin, con un `HOME` y un
//! `XDG_RUNTIME_DIR` temporales.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};

fn run(dir: &Path, stdin: &str, entorno: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oxido"));
    cmd.arg("guardia")
        .env("HOME", dir.join("home"))
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("OXIDO_ENTORNO")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(e) = entorno {
        cmd.env("OXIDO_ENTORNO", e);
    }
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn hook(command: &str) -> String {
    serde_json::json!({
        "session_id": "s1", "cwd": "/tmp", "hook_event_name": "PreToolUse", "tool_name": "Bash",
        "tool_input": {"command": command, "description": "x"}, "tool_use_id": "t1"
    })
    .to_string()
}

#[track_caller]
fn silent(out: &std::process::Output) {
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.stdout.is_empty(), "sin salida: {}", String::from_utf8_lossy(&out.stdout));
}

#[test]
fn guardia_pregunta_solo_si_una_regla_casa() {
    let dir = std::env::temp_dir().join(format!("oxido-guardia-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("run")).unwrap();
    let rules = dir.join("home/.config/oxido/guardia.toml");

    silent(&run(&dir, &hook("terraform apply"), None)); // sin fichero

    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    std::fs::write(&rules, "[[regla]]\nnombre = \"ECS\"\norden = 'aws ecs (update-service|delete-)'\nsolo_entorno = \"prod\"\n").unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.join("run/oxido.sock")).unwrap();
    let out = run(&dir, &hook("cd infra && aws ecs update-service --cluster c"), Some("prod"));
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "ask");
    assert_eq!(v["hookSpecificOutput"]["permissionDecisionReason"], "Guardia: ECS");
    // Avisa a Óxido para que la fila de la sesión enseñe el motivo.
    let (conn, _) = listener.accept().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(conn).read_line(&mut line).unwrap();
    let e: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!((e["kind"].as_str(), e["detail"].as_str(), e["session"].as_str()), (Some("Guard"), Some("Guardia: ECS"), Some("s1")));

    silent(&run(&dir, &hook("aws ecs update-service --cluster c"), Some("dev"))); // otro entorno
    silent(&run(&dir, &hook("aws ecs update-service --cluster c"), None)); // sin entorno
    silent(&run(&dir, &hook("aws ecs describe-services --cluster c | jq ."), Some("prod"))); // solo lee
    silent(&run(&dir, "no es json", Some("prod")));
    silent(&run(&dir, "", Some("prod")));
    std::fs::write(&rules, "[[regla]\nnombre = ").unwrap();
    silent(&run(&dir, &hook("aws ecs update-service"), Some("prod"))); // fichero roto
    let _ = std::fs::remove_dir_all(&dir);
}
