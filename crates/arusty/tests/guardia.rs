#![cfg(unix)]
//! `arusty guardia` y `arusty contexto` de extremo a extremo: el binario recibe el JSON del hook por stdin, con un `HOME`
//! y un `XDG_RUNTIME_DIR` temporales.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};

fn run(dir: &Path, stdin: &str, entorno: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arusty"));
    cmd.arg("guardia")
        .env("HOME", dir.join("home"))
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("ARUSTY_ENTORNO")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(e) = entorno {
        cmd.env("ARUSTY_ENTORNO", e);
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
    let dir = std::env::temp_dir().join(format!("arusty-guardia-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("run")).unwrap();
    let rules = dir.join("home/.config/arusty/guardia.toml");

    silent(&run(&dir, &hook("terraform apply"), None)); // sin fichero

    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    std::fs::write(&rules, "[[regla]]\nnombre = \"ECS\"\norden = 'aws ecs (update-service|delete-)'\nsolo_entorno = \"prod\"\n").unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.join("run/arusty.sock")).unwrap();
    let out = run(&dir, &hook("cd infra && aws ecs update-service --cluster c"), Some("prod"));
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "ask");
    assert_eq!(v["hookSpecificOutput"]["permissionDecisionReason"], "Guardia: ECS");
    // Avisa a Arusty para que la fila de la sesión enseñe el motivo.
    let (conn, _) = listener.accept().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(conn).read_line(&mut line).unwrap();
    let e: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!((e["kind"].as_str(), e["detail"].as_str(), e["session"].as_str()), (Some("Guard"), Some("Guardia: ECS"), Some("s1")));

    silent(&run(&dir, &hook("aws ecs update-service --cluster c"), Some("dev"))); // otro entorno
    silent(&run(&dir, &hook("aws ecs update-service --cluster c"), None)); // sin entorno
    silent(&run(&dir, &hook("aws ecs describe-services --cluster c | jq ."), Some("prod"))); // solo lee
    // Con reglas que valen en este entorno, una entrada que no se lee pregunta (falla cerrado); sin ellas, nada.
    for bad in ["no es json", ""] {
        let out = run(&dir, bad, Some("prod"));
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["hookSpecificOutput"]["permissionDecisionReason"], "Guardia: no se pudo comprobar la orden");
        silent(&run(&dir, bad, Some("dev")));
    }
    std::fs::write(&rules, "[[regla]\nnombre = ").unwrap();
    silent(&run(&dir, &hook("aws ecs update-service"), Some("prod"))); // fichero roto
    let _ = std::fs::remove_dir_all(&dir);
}

/// `arusty contexto` (hook `SessionStart`): con `ARUSTY_ENTORNO`, el entorno y su aviso; sin él, nada.
#[test]
fn contexto_dice_el_entorno_del_panel() {
    let dir = std::env::temp_dir().join(format!("arusty-contexto-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = dir.join("home/.config/arusty");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("entornos.toml"), "[[entorno]]\nnombre = \"prod\"\ncolor = \"rojo\"\naviso = \"Es producción.\"\nenv = { AWS_PROFILE = \"prod-admin\" }\n").unwrap();
    let run = |vars: &[(&str, &str)]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_arusty"));
        cmd.arg("contexto").env("HOME", dir.join("home")).stdin(Stdio::piped()).stdout(Stdio::piped());
        // Las dos últimas las pone el chat de Arusty: el test puede correr dentro de uno.
        for k in ["XDG_CONFIG_HOME", "ARUSTY_ENTORNO", "AWS_PROFILE", "AWS_REGION", "AWS_DEFAULT_REGION", "ARUSTY_VIGILA", "ARUSTY_VISUAL"] {
            cmd.env_remove(k);
        }
        cmd.envs(vars.iter().copied());
        let mut child = cmd.spawn().unwrap();
        child.stdin.take().unwrap().write_all(br#"{"session_id":"s1","hook_event_name":"SessionStart","source":"startup"}"#).unwrap();
        child.wait_with_output().unwrap()
    };
    let out = run(&[("ARUSTY_ENTORNO", "prod"), ("AWS_PROFILE", "prod-admin"), ("AWS_REGION", "eu-west-1")]);
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert_eq!(v["hookSpecificOutput"]["additionalContext"], "Este panel usa el entorno prod (AWS_PROFILE=prod-admin, región eu-west-1). Es producción.");
    let none = run(&[]);
    assert_eq!(none.status.code(), Some(0));
    assert!(none.stdout.is_empty());
    std::fs::write(config.join("entornos.toml"), "roto [[").unwrap();
    let v: serde_json::Value = serde_json::from_slice(&run(&[("ARUSTY_ENTORNO", "prod")]).stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["additionalContext"], "Este panel usa el entorno prod.", "un fichero roto no quita el entorno");
    let _ = std::fs::remove_dir_all(&dir);
}
