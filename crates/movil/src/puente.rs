//! Lógica del puente sin E/S: token, enrutado, traducción de cada ruta a una petición de la API local de Óxido
//! (`crates/oxido/src/ctl.rs`) y validación de `--escuchar`.

use crate::http::{Request, Response};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};

/// Versión del protocolo de la API local (`ctl::VERSION`).
pub const CTL_VERSION: u32 = 1;
pub const COOKIE: &str = "oxido_movil";
pub const NOT_RUNNING: &str = "Óxido no está abierto en el PC: ábrelo y vuelve a intentarlo";
pub const NO_TOKEN: &str = "falta el token o ya no vale: abre la URL de la tarjeta «Puente del móvil» de Óxido";
pub const LINK_USED: &str = "este enlace ya se usó y vale una sola vez. Si no fuiste tú, para el puente en Óxido \
    (paleta → Puente del móvil): alguien más tiene la URL";

/// Petición con otra cabecera `Host`: una web con un dominio que apunta a la IP del puente (DNS rebinding) la manda
/// con su dominio.
pub const WRONG_HOST: &str = "la cabecera Host no es la dirección donde escucha el puente";

/// Quién entra. El token de la URL que enseña Óxido vale una vez: ese primer `/?t=` crea `session`, y desde ahí solo
/// vale ese secreto (cookie o `Authorization: Bearer`).
pub struct Auth {
    pub token: String,
    /// Secreto de la sesión del móvil; `None` mientras el token no se ha usado.
    pub session: Option<String>,
    /// `Host` que se atiende: la dirección de `--escuchar` (`SocketAddr` en texto; IPv6 entre corchetes).
    pub host: String,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    /// La página.
    Page,
    /// `/?t=<token>` válido: pone la cookie y redirige a `/`.
    Login,
    /// Una petición para Óxido, por el descriptor.
    Ctl(Value),
    Fail { status: u16, msg: String },
}

fn fail(status: u16, msg: impl Into<String>) -> Action {
    Action::Fail { status, msg: msg.into() }
}

/// Compara sin salir antes en el primer byte distinto: el tiempo no dice cuántos bytes acierta un intento.
pub fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y))) == 0
}

/// El secreto de la sesión llega en `Authorization: Bearer <secreto>` o en la cookie `oxido_movil`.
pub fn authorized(req: &Request, token: &str) -> bool {
    let bearer = req.header("authorization").and_then(|h| h.strip_prefix("Bearer ")).is_some_and(|t| same(t.trim(), token));
    let cookie = req.header("cookie").is_some_and(|c| {
        c.split(';').filter_map(|p| p.trim().split_once('=')).any(|(n, v)| n == COOKIE && same(v, token))
    });
    bearer || cookie
}

/// Cabecera `Set-Cookie` de `Login` con el secreto de la sesión: solo la ve el servidor (`HttpOnly`) y no viaja desde
/// otras webs (`SameSite`). Vale lo que dura este arranque del puente.
pub fn login_cookie(token: &str) -> String {
    format!("{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000")
}

fn ctl(op: &str, args: Value) -> Action {
    Action::Ctl(json!({"v": CTL_VERSION, "op": op, "args": args}))
}

/// Qué hacer con una petición ya leída.
pub fn route(req: &Request, auth: &Auth) -> Action {
    if !req.header("host").is_some_and(|h| h.eq_ignore_ascii_case(&auth.host)) {
        return fail(421, WRONG_HOST);
    }
    if req.method == "GET"
        && req.path == "/"
        && let Some(t) = req.param("t")
    {
        return match (same(t, &auth.token), &auth.session) {
            (true, None) => Action::Login,
            (true, Some(_)) => fail(401, LINK_USED),
            (false, _) => fail(401, NO_TOKEN),
        };
    }
    if !auth.session.as_deref().is_some_and(|s| authorized(req, s)) {
        return fail(401, NO_TOKEN);
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => Action::Page,
        ("GET", "/api/sesiones") => ctl("sesiones", json!({})),
        ("GET", "/api/conversacion") => {
            let Some(sesion) = req.param("sesion").filter(|s| !s.trim().is_empty()) else { return fail(400, "falta `sesion`") };
            let mut args = json!({ "sesion": sesion });
            if let Some(d) = req.param("desde") {
                let Ok(d) = d.parse::<u64>() else { return fail(400, "`desde` tiene que ser un número") };
                args["desde"] = json!(d);
            }
            ctl("conversacion", args)
        }
        ("POST", "/api/enviar") => {
            // Una web ajena solo puede mandar JSON con una petición previa (CORS), que este servidor no contesta.
            if !req.header("content-type").is_some_and(|c| c.starts_with("application/json")) {
                return fail(415, "el cuerpo tiene que ser application/json");
            }
            let Ok(body) = serde_json::from_slice::<Value>(&req.body) else { return fail(400, "el cuerpo no es JSON válido") };
            let text = |k: &str| body.get(k).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string);
            let (Some(sesion), Some(texto)) = (text("sesion"), text("texto")) else {
                return fail(400, "faltan `sesion` o `texto`");
            };
            ctl("enviar", json!({ "sesion": sesion, "texto": texto }))
        }
        (_, "/" | "/api/sesiones" | "/api/conversacion" | "/api/enviar") => fail(405, "método no permitido"),
        _ => fail(404, "no existe"),
    }
}

/// Lo que puede salir mal hablando con Óxido.
#[derive(Debug, PartialEq)]
pub enum CallError {
    NotRunning,
    Io(String),
}

/// La respuesta de la API local (`{"ok", "datos" | "error"}`) tal cual al navegador: 200 si `ok`, 400 si Óxido dijo que no.
pub fn ctl_response(r: Result<Value, CallError>) -> Response {
    match r {
        Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => Response::json(200, &v),
        Ok(v) if v.get("ok").is_some() => Response::json(400, &v),
        Ok(_) => error_json(502, "Óxido contestó algo que no se entiende"),
        Err(CallError::NotRunning) => error_json(503, NOT_RUNNING),
        Err(CallError::Io(e)) => error_json(502, &format!("error hablando con Óxido: {e}")),
    }
}

pub fn error_json(status: u16, msg: &str) -> Response {
    Response::json(status, &json!({"ok": false, "error": msg}))
}

/// Direcciones donde escuchar sin `--permitir-cualquier-red`: el propio PC y Tailscale (100.64.0.0/10 y
/// fd7a:115c:a1e0::/48), que cifra el tráfico. Las redes privadas no: la página y el token van por HTTP sin cifrar.
pub fn safe_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback() || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback() || s[..3] == [0xfd7a, 0x115c, 0xa1e0]
        }
    }
}

/// Aviso en stderr al escuchar, con `--permitir-cualquier-red`, en una IP que no es `safe_ip`.
pub const UNSAFE_NETWORK: &str = "aviso: esta red no es el propio PC ni Tailscale. El tráfico va sin cifrar (HTTP): \
    cualquiera en la red puede ver la página y el token, y con el token, escribir en tus sesiones";

/// Valida `--escuchar`.
pub fn listen_addr(s: &str, any_network: bool) -> Result<SocketAddr, String> {
    let addr: SocketAddr = s.parse().map_err(|_| format!("«{s}» no es una dirección ip:puerto (ejemplo: 127.0.0.1:8765)"))?;
    if any_network || safe_ip(addr.ip()) {
        Ok(addr)
    } else {
        Err(format!(
            "{} no es el propio PC ni Tailscale (100.64.0.0/10, fd7a:115c:a1e0::/48). En otra red, también en una privada \
             como la wifi de casa, el tráfico va sin cifrar y cualquiera en ella podría ver el token. \
             Si es lo que quieres, añade --permitir-cualquier-red",
            addr.ip()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    /// Secreto de la sesión, creado en el primer login.
    const S: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    /// El token sin usar.
    /// `Host` que manda el navegador al abrir `http://127.0.0.1:8765`.
    const H: &str = "127.0.0.1:8765";

    fn fresh() -> Auth {
        Auth { token: T.into(), session: None, host: H.into() }
    }

    /// El token ya usado: solo vale `S`.
    fn used() -> Auth {
        Auth { token: T.into(), session: Some(S.into()), host: H.into() }
    }

    /// Petición con `Host: H` si `headers` no trae otro.
    fn req(method: &str, target: &str, headers: &[(&str, &str)], body: &str) -> Request {
        let mut raw = format!("{method} {target} HTTP/1.1\r\n");
        if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("host")) {
            raw.push_str(&format!("Host: {H}\r\n"));
        }
        for (n, v) in headers {
            raw.push_str(&format!("{n}: {v}\r\n"));
        }
        raw.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        crate::http::read_request(&mut raw.as_bytes()).unwrap()
    }

    fn bearer() -> String {
        format!("Bearer {S}")
    }

    #[test]
    fn compara_tokens_enteros() {
        assert!(same(T, T));
        assert!(!same(T, &T[..63]));
        assert!(!same(T, &format!("{}0", &T[..63])));
        assert!(!same("", T));
    }

    #[test]
    fn acepta_el_secreto_en_la_cabecera_o_en_la_cookie() {
        assert!(authorized(&req("GET", "/", &[("Authorization", &bearer())], ""), S));
        assert!(authorized(&req("GET", "/", &[("Cookie", &format!("otra=1; {COOKIE}={S}"))], ""), S));
        assert!(!authorized(&req("GET", "/", &[], ""), S));
        assert!(!authorized(&req("GET", "/", &[("Authorization", "Bearer malo")], ""), S));
        assert!(!authorized(&req("GET", "/", &[("Authorization", S)], ""), S));
        assert!(!authorized(&req("GET", "/", &[("Cookie", &format!("x{COOKIE}={S}"))], ""), S));
        assert!(!authorized(&req("GET", "/", &[("Cookie", &format!("{COOKIE}=malo"))], ""), S));
    }

    #[test]
    fn la_cookie_es_httponly_y_samesite_strict() {
        let c = login_cookie(S);
        assert!(c.starts_with(&format!("{COOKIE}={S};")));
        assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.contains("Path=/"));
    }

    #[test]
    fn abrir_la_url_con_el_token_pone_la_cookie() {
        assert_eq!(route(&req("GET", &format!("/?t={T}"), &[], ""), &fresh()), Action::Login);
        assert_eq!(route(&req("GET", "/?t=malo", &[], ""), &fresh()), fail(401, NO_TOKEN));
    }

    #[test]
    fn el_token_de_la_url_vale_una_sola_vez() {
        let login = req("GET", &format!("/?t={T}"), &[], "");
        assert_eq!(route(&login, &used()), fail(401, LINK_USED));
        assert!(LINK_USED.contains("ya se usó") && LINK_USED.contains("para el puente"), "{LINK_USED}");
        assert_eq!(route(&req("GET", "/?t=malo", &[], ""), &used()), fail(401, NO_TOKEN));
        // Ni antes ni después del login vale el token de la URL como `Bearer` o como cookie.
        for auth in [fresh(), used()] {
            let t = format!("Bearer {T}");
            assert_eq!(route(&req("GET", "/api/sesiones", &[("Authorization", &t)], ""), &auth), fail(401, NO_TOKEN));
            let c = format!("{COOKIE}={T}");
            assert_eq!(route(&req("GET", "/", &[("Cookie", &c)], ""), &auth), fail(401, NO_TOKEN));
        }
        // Tras el login, el secreto de la sesión vale en la cookie o en `Authorization`.
        let c = format!("{COOKIE}={S}");
        assert_eq!(route(&req("GET", "/", &[("Cookie", &c)], ""), &used()), Action::Page);
        assert_eq!(route(&req("GET", "/", &[("Authorization", &bearer())], ""), &used()), Action::Page);
    }

    #[test]
    fn solo_atiende_el_host_donde_escucha() {
        let login = format!("/?t={T}");
        for host in ["evil.example", "evil.example:8765", "localhost:8765", "127.0.0.1:8766", "127.0.0.1", "127.0.0.1:8765.evil.example"] {
            assert_eq!(route(&req("GET", &login, &[("Host", host)], ""), &fresh()), fail(421, WRONG_HOST), "{host}");
            assert_eq!(route(&req("GET", "/", &[("Host", host), ("Authorization", &bearer())], ""), &used()), fail(421, WRONG_HOST), "{host}");
        }
        let sin_host = crate::http::read_request(&mut format!("GET {login} HTTP/1.1\r\n\r\n").as_bytes()).unwrap();
        assert_eq!(route(&sin_host, &fresh()), fail(421, WRONG_HOST));
        assert_eq!(route(&req("GET", &login, &[("Host", H)], ""), &fresh()), Action::Login);
        // IPv6, entre corchetes como lo escribe `SocketAddr`.
        let v6 = Auth { host: "[fd7a:115c:a1e0::1]:8765".into(), ..fresh() };
        assert_eq!(route(&req("GET", &login, &[("Host", "[fd7a:115c:a1e0::1]:8765")], ""), &v6), Action::Login);
        assert_eq!(route(&req("GET", &login, &[("Host", "[FD7A:115C:A1E0::1]:8765")], ""), &v6), Action::Login);
        assert_eq!(route(&req("GET", &login, &[("Host", "fd7a:115c:a1e0::1:8765")], ""), &v6), fail(421, WRONG_HOST));
    }

    #[test]
    fn sin_token_todo_es_401() {
        for (m, p) in [("GET", "/"), ("GET", "/api/sesiones"), ("GET", "/api/conversacion?sesion=a"), ("POST", "/api/enviar"), ("GET", "/nada")] {
            assert_eq!(route(&req(m, p, &[], ""), &used()), fail(401, NO_TOKEN), "{m} {p}");
        }
    }

    #[test]
    fn traduce_cada_ruta_a_su_peticion_de_la_api_local() {
        let auth = [("Authorization", bearer())];
        let auth: Vec<(&str, &str)> = auth.iter().map(|(n, v)| (*n, v.as_str())).collect();
        assert_eq!(route(&req("GET", "/", &auth, ""), &used()), Action::Page);
        assert_eq!(
            route(&req("GET", "/api/sesiones", &auth, ""), &used()),
            Action::Ctl(json!({"v": 1, "op": "sesiones", "args": {}}))
        );
        assert_eq!(
            route(&req("GET", "/api/conversacion?sesion=abc-1&desde=12", &auth, ""), &used()),
            Action::Ctl(json!({"v": 1, "op": "conversacion", "args": {"sesion": "abc-1", "desde": 12}}))
        );
        assert_eq!(
            route(&req("GET", "/api/conversacion?sesion=abc-1", &auth, ""), &used()),
            Action::Ctl(json!({"v": 1, "op": "conversacion", "args": {"sesion": "abc-1"}}))
        );
        let mut post = auth.clone();
        post.push(("Content-Type", "application/json"));
        assert_eq!(
            route(&req("POST", "/api/enviar", &post, r#"{"sesion":"abc-1","texto":"hola\nmundo"}"#), &used()),
            Action::Ctl(json!({"v": 1, "op": "enviar", "args": {"sesion": "abc-1", "texto": "hola\nmundo"}}))
        );
    }

    #[test]
    fn rechaza_peticiones_de_la_api_incompletas() {
        let b = bearer();
        let json = [("Authorization", b.as_str()), ("Content-Type", "application/json")];
        let status = |r: Request| match route(&r, &used()) {
            Action::Fail { status, .. } => status,
            other => panic!("{other:?}"),
        };
        assert_eq!(status(req("GET", "/api/conversacion", &json[..1], "")), 400);
        assert_eq!(status(req("GET", "/api/conversacion?sesion=a&desde=-1", &json[..1], "")), 400);
        assert_eq!(status(req("POST", "/api/enviar", &json[..1], r#"{"sesion":"a","texto":"b"}"#)), 415);
        assert_eq!(status(req("POST", "/api/enviar", &json, "no es json")), 400);
        assert_eq!(status(req("POST", "/api/enviar", &json, r#"{"sesion":"a"}"#)), 400);
        assert_eq!(status(req("POST", "/api/enviar", &json, r#"{"sesion":"a","texto":"  "}"#)), 400);
        assert_eq!(status(req("POST", "/api/enviar", &json, r#"{"sesion":1,"texto":"b"}"#)), 400);
        assert_eq!(status(req("GET", "/api/enviar", &json[..1], "")), 405);
        assert_eq!(status(req("DELETE", "/api/sesiones", &json[..1], "")), 405);
        assert_eq!(status(req("GET", "/api/otra", &json[..1], "")), 404);
    }

    #[test]
    fn pasa_la_respuesta_de_oxido_al_navegador() {
        assert_eq!(ctl_response(Ok(json!({"ok": true, "datos": []}))).status, 200);
        assert_eq!(ctl_response(Ok(json!({"ok": false, "error": "no hay ninguna sesión «x»"}))).status, 400);
        assert_eq!(ctl_response(Ok(json!("raro"))).status, 502);
        let r = ctl_response(Err(CallError::NotRunning));
        assert_eq!(r.status, 503);
        assert!(String::from_utf8(r.body).unwrap().contains("no está abierto"));
    }

    #[test]
    fn solo_escucha_en_redes_seguras_salvo_que_se_pida() {
        for ok in ["127.0.0.1:8765", "127.8.0.1:1", "[::1]:8765", "100.64.0.1:1", "100.127.255.254:1", "[fd7a:115c:a1e0::1]:80", "[fd7a:115c:a1e0:ffff::9]:80"] {
            assert!(listen_addr(ok, false).is_ok(), "{ok}");
        }
        // Las redes privadas también piden el permiso: la wifi de una cafetería es una de ellas, y el tráfico va sin cifrar.
        let private = ["192.168.1.20:80", "10.0.0.2:80", "172.16.0.1:80", "172.31.255.1:80", "[fc00::1]:80", "[fd7a:115c:a1e1::1]:80"];
        for no in private.into_iter().chain(["0.0.0.0:8765", "100.128.0.1:1", "100.63.0.1:1", "8.8.8.8:80", "[::]:80", "[2001:db8::1]:80"]) {
            assert!(listen_addr(no, false).unwrap_err().contains("--permitir-cualquier-red"), "{no}");
            assert!(listen_addr(no, true).is_ok(), "{no}");
        }
        assert!(listen_addr("localhost:8765", false).unwrap_err().contains("ip:puerto"));
        assert!(listen_addr("127.0.0.1", false).is_err());
    }
}
