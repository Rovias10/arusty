//! Lanza las pruebas de la página (`pagina.test.js`) con `node`. Sin él se saltan, salvo en el CI.

#[test]
fn la_pagina_pasa_sus_pruebas() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pagina.test.js");
    match std::process::Command::new("node").args(["--test", file]).output() {
        Ok(o) => assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
        Err(e) => assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "falta node: {e}"),
    }
}
