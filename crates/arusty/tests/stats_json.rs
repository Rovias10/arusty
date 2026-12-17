//! `arusty --stats-json`: el hijo que lanza la ventana «Estadísticas de uso» lee los transcripts e imprime el informe.

use std::process::Command;

#[test]
fn stats_json_imprime_el_informe_y_sale() {
    let dir = std::env::temp_dir().join(format!("arusty-stats-json-{}", std::process::id()));
    let project = dir.join("home/.claude/projects/-tmp-demo");
    std::fs::create_dir_all(&project).unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    let line = format!(
        r#"{{"type":"assistant","sessionId":"s1","cwd":"/tmp/demo","timestamp":"{ts}","requestId":"r1","message":{{"id":"m1","model":"claude-opus-5-5","usage":{{"input_tokens":10,"cache_read_input_tokens":20,"cache_creation_input_tokens":30,"output_tokens":40}}}}}}"#
    );
    std::fs::write(project.join("s1.jsonl"), line + "\n").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_arusty"))
            .arg("--stats-json")
            .args(args)
            .env("HOME", dir.join("home"))
            .env("USERPROFILE", dir.join("home")) // el `home_dir` de Windows
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_DATA_HOME", dir.join("data"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .output()
            .unwrap()
    };

    let out = run(&["7d"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["totals"]["requests"], 1);
    let heat: u64 = json["heatmap"].as_array().unwrap().iter().flat_map(|d| d.as_array().unwrap()).map(|v| v.as_u64().unwrap()).sum();
    assert_eq!(heat, 100, "el mapa de calor suma todos los tokens");
    assert_eq!(json["by_model"][0]["key"], "claude-opus-5-5");
    // Sin pricing.toml, los precios por defecto: 10 × 4 + 20 × 0,2 + 30 × 8 (1 h) + 40 × 20 $ por millón.
    let usd = json["cost"]["usd"].as_f64().expect("sin pricing.toml hay coste");
    assert!((usd - 1084e-6).abs() < 1e-12, "{usd}");
    assert!(json["pricing_error"].is_null());
    assert!(!dir.join("data/arusty").exists(), "el hijo no toca los datos de Arusty");

    let other = run(&["7d", "--project", "otro"]);
    let json: serde_json::Value = serde_json::from_slice(&other.stdout).unwrap();
    assert_eq!(json["totals"]["requests"], 0, "el filtro por proyecto deja fuera la sesión de demo");

    let bad = run(&["90d"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
