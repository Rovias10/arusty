#![cfg(unix)]
//! API local de extremo a extremo con el binario: `arusty ctl` y `arusty mcp` con un cliente MCP mínimo.
//! Los tests normales usan un socket de control falso; los `#[ignore]` hablan con la Arusty aislada de
//! `scripts/probar.sh` (`XDG_RUNTIME_DIR=/tmp/claude-1000/rt`):
//! `cargo test -p arusty --test api_local -- --ignored`.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("arusty-api-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn arusty(rt: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arusty"));
    c.env("XDG_RUNTIME_DIR", rt);
    c
}

/// Socket de control falso: contesta a cada petición con `datos` = la petición recibida.
fn fake_ctl(rt: &Path) {
    let listener = std::os::unix::net::UnixListener::bind(rt.join("arusty-ctl.sock")).unwrap();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            writeln!(s, "{}", json!({"ok": true, "datos": [{"id": "prueba-0000", "pedido": req}]})).unwrap();
        }
    });
}

/// Cliente MCP mínimo: `initialize`, `notifications/initialized`, `tools/list` y un `tools/call`; cierra stdin y
/// devuelve las respuestas por id y el código de salida.
fn mcp_session(rt: &Path, tool: &str, args: Value) -> (Vec<Value>, i32) {
    let mut child = arusty(rt).arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for m in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"prueba","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":tool,"arguments":args}}),
    ] {
        writeln!(stdin, "{m}").unwrap();
    }
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut replies = vec![Value::Null; 3];
    for _ in 0..3 {
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout con algo que no es JSON-RPC ({e}): {line:?}"));
        let id = v["id"].as_u64().unwrap() as usize;
        replies[id - 1] = v;
    }
    drop(stdin);
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut out, &mut rest).unwrap();
    assert!(rest.is_empty(), "nada más en stdout: {rest:?}");
    (replies, child.wait().unwrap().code().unwrap_or(-1))
}

#[test]
fn ctl_sin_arusty_sale_con_3() {
    let rt = temp("vacio");
    let out = arusty(&rt).args(["ctl", "sesiones"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Arusty no está abierto"));
    let out = arusty(&rt).args(["ctl", "borrar"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn mcp_sin_arusty_contesta_is_error() {
    let rt = temp("mcp-vacio");
    let (r, code) = mcp_session(&rt, "sesiones", json!({}));
    assert_eq!(code, 0);
    assert_eq!(r[0]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(r[1]["result"]["tools"].as_array().unwrap().len(), 7);
    assert_eq!(r[2]["result"]["isError"], true);
    assert_eq!(r[2]["result"]["content"][0]["text"], "Arusty no está abierto");
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn ctl_y_mcp_contra_un_socket_falso() {
    let rt = temp("falso");
    fake_ctl(&rt);
    let out = arusty(&rt).args(["ctl", "sesiones", "--proyecto", "back", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let datos: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(datos[0]["pedido"], json!({"v": 1, "op": "sesiones", "args": {"proyecto": "back", "abiertas": false}}));

    let (r, code) = mcp_session(&rt, "estado", json!({"sesion": "prueba-0000"}));
    assert_eq!(code, 0);
    let call = &r[2]["result"];
    assert!(call.get("isError").is_none(), "{call}");
    assert_eq!(call["structuredContent"]["lista"][0]["pedido"]["op"], "estado");
    std::fs::remove_dir_all(&rt).unwrap();
}

const PRUEBA_RT: &str = "/tmp/claude-1000/rt";

#[test]
#[ignore = "necesita la Arusty aislada de scripts/probar.sh"]
fn contra_la_arusty_de_probar() {
    let rt = Path::new(PRUEBA_RT);
    let out = arusty(rt).args(["ctl", "sesiones", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let list: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(list.is_array());
    let out = arusty(rt).args(["ctl", "modulos", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let out = arusty(rt).args(["ctl", "enviar", "12345678", "hola"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "una sesión sin panel: {}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("abiertas en Arusty"));

    let (r, code) = mcp_session(rt, "sesiones", json!({}));
    assert_eq!(code, 0);
    assert!(r[2]["result"].get("isError").is_none(), "{}", r[2]);
    assert!(r[2]["result"]["structuredContent"]["lista"].is_array());
    let (r, _) = mcp_session(rt, "modulos", json!({}));
    assert!(r[2]["result"].get("isError").is_none(), "{}", r[2]);
}
