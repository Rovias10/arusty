//! `arusty contexto` con y sin la variable que pone el chat (`ARUSTY_VIGILA`), con el `gh` de `scripts/gh-falso`.
#![cfg(unix)]

use std::process::{Command, Stdio};

fn run(watch: bool, path: &str) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arusty"));
    c.arg("contexto").env_remove("ARUSTY_ENTORNO").env_remove("OXIDO_ENTORNO").env_remove("ARUSTY_VIGILA").env("PATH", path).stdin(Stdio::null());
    if watch {
        c.env("ARUSTY_VIGILA", "1");
    }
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
