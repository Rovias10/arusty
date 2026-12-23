//! `arusty contexto` con y sin la variable que pone el chat (`ARUSTY_VIGILA`), con el `gh` de `scripts/gh-falso`.
#![cfg(unix)]

use std::process::{Command, Stdio};

fn run(watch: bool, path: &str) -> String {
    run_with(if watch { &["ARUSTY_VIGILA"] } else { &[] }, path)
}

fn run_with(vars: &[&str], path: &str) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arusty"));
    c.arg("contexto").env_remove("ARUSTY_ENTORNO").env_remove("OXIDO_ENTORNO").env_remove("ARUSTY_VIGILA").env_remove("ARUSTY_VISUAL").env("PATH", path).stdin(Stdio::null());
    c.envs(vars.iter().map(|v| (v, "1")));
    let out = c.output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn dice_que_no_sondee_solo_en_el_chat_y_con_gh() {
    let gh = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/gh-falso");
    let v: serde_json::Value = serde_json::from_str(&run(true, gh)).unwrap();
    assert!(v["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("Arusty vigila las pruebas de GitHub"), "{v}");
    assert_eq!(run(false, gh), "", "sin la variable no cambia nada");
    assert_eq!(run(true, "/no-existe"), "", "sin gh no hay vigilancia");
}

/// Lo que se le cuenta a Claude de los dibujos sale solo con la variable que pone el chat con «Respuestas visuales» encendido.
#[test]
fn los_dibujos_solo_se_cuentan_en_el_chat() {
    let v: serde_json::Value = serde_json::from_str(&run_with(&["ARUSTY_VISUAL"], "/no-existe")).unwrap();
    assert!(v["hookSpecificOutput"]["additionalContext"].as_str().unwrap().starts_with("Este chat dibuja mermaid"), "{v}");
    assert_eq!(run_with(&[], "/no-existe"), "");
}
