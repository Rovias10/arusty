//! Lógica del puente sin E/S: acceso y sesión del móvil, enrutado, traducción de cada ruta a una petición de la API local de
//! Arusty (`crates/arusty/src/ctl.rs`) y validación de `--escuchar`. El reloj llega de fuera (`now`, segundos Unix).

use crate::http::{Request, Response};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

/// Versión del protocolo de la API local (`ctl::VERSION`).
pub const CTL_VERSION: u32 = 1;
pub const COOKIE: &str = "arusty_movil";
/// Cabecera con la clave de la página. La cookie no basta para la API: el navegador la manda también a otro puerto de la misma
/// IP, donde podría escuchar cualquier programa del PC. La clave vive en el `localStorage` del origen, que sí distingue puertos,
/// y una web ajena no puede poner esta cabecera.
pub const KEY_HEADER: &str = "x-arusty-clave";
pub const NOT_RUNNING: &str = "Arusty no está abierto en el PC: ábrelo y vuelve a intentarlo";
pub const NO_TOKEN: &str = "falta el acceso o ya no vale: abre la URL de la tarjeta «Puente del móvil» de Arusty";
pub const LINK_USED: &str = "este enlace ya se usó y vale una sola vez. Si no fuiste tú, pulsa «Móvil» en Arusty y cierra su \
    sesión: alguien más tiene la URL";
pub const TOO_MANY: &str = "demasiados intentos sin acceso: espera un minuto";
/// Petición con otra cabecera `Host`: una web con un dominio que apunta a la IP del puente (DNS rebinding) la manda
/// con su dominio.
pub const WRONG_HOST: &str = "la cabecera Host no es la dirección donde escucha el puente";
/// La pone Tailscale en lo que llega de internet por Funnel; el puente es solo para la red del usuario.
pub const FUNNEL_HEADER: &str = "tailscale-funnel-request";
pub const FUNNEL: &str = "el puente no atiende peticiones de internet (Tailscale Funnel): publícalo solo con `tailscale serve`";
/// Con esto empieza el error de Arusty cuando la sesión abierta ya no está (`phone_feed::Board::wait` en `crates/arusty`).
pub const NO_SESSION: &str = "no hay ninguna sesión";
pub const LOCALHOST: &str = "`tailscale serve` reenvía a «localhost», que puede llevar a otro programa del PC: publícalo con `tailscale serve --bg <puerto>`";
/// Escritura sin `Origin` o con el de otra web: el navegador lo pone siempre en un `POST`.
pub const WRONG_ORIGIN: &str = "la petición no viene de la página del puente";
/// Lo que ve el navegador si el usuario no acepta el acceso en Arusty, o si pasa `LOGIN_WAIT` sin respuesta.
pub const REJECTED: &str = "Acceso rechazado. Para volver a intentarlo, abre la URL nueva de la tarjeta «Puente del móvil» de Arusty";
/// Segundos que espera un login a que el usuario lo acepte en Arusty (`ctl::CONFIRM_TIMEOUT` en `crates/arusty`).
pub const LOGIN_WAIT: u64 = 120;
/// Segundos que tiene el navegador para recoger un acceso ya aceptado.
pub const PICKUP_WAIT: u64 = 60;
/// La sesión del móvil acaba tras un día sin usarla o a los siete días de abrirla.
pub const IDLE_MAX: u64 = 24 * 3600;
pub const SESSION_MAX: u64 = 7 * 24 * 3600;
/// Peticiones sin acceso de una misma IP en `FAIL_WINDOW` segundos; después, 429 sin mirar siquiera el token.
pub const MAX_FAILS: usize = 10;
pub const FAIL_WINDOW: u64 = 60;
/// IP que se recuerdan a la vez en `Fails`.
const MAX_IPS: usize = 256;
/// Caracteres del `User-Agent` que llegan a la tarjeta de Arusty.
pub const AGENT_MAX: usize = 120;

/// Un secreto de los del puente: 64 dígitos hexadecimales.
pub fn is_token(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Una dirección por la que se llega al puente: `Host` que se atiende y `Origin` de su página.
#[derive(Clone, Debug, PartialEq)]
pub struct Site {
    pub host: String,
    pub origin: String,
    /// La página llega por HTTPS: la cookie lleva `Secure` y el prefijo `__Host-`.
    pub secure: bool,
}

impl Site {
    /// La dirección de `--escuchar`, por HTTP (IPv6 entre corchetes, como la escribe `SocketAddr`).
    pub fn direct(addr: &str) -> Site {
        Site { host: addr.into(), origin: format!("http://{addr}"), secure: false }
    }

    /// La dirección HTTPS que publica `tailscale serve`: `host`, sin el puerto 443, como lo manda el navegador.
    pub fn public(host: &str) -> Site {
        Site { host: host.into(), origin: format!("https://{host}"), secure: true }
    }

    fn cookie_name(&self) -> String {
        if self.secure { format!("__Host-{COOKIE}") } else { COOKIE.into() }
    }

    /// `Set-Cookie` con el secreto de la sesión: el JavaScript no la ve (`HttpOnly`) y no viaja desde otras webs (`SameSite`).
    pub fn login_cookie(&self, secret: &str) -> String {
        self.cookie(secret, SESSION_MAX)
    }

    /// Borra la cookie al cerrar la sesión.
    pub fn logout_cookie(&self) -> String {
        self.cookie("", 0)
    }

    fn cookie(&self, value: &str, max_age: u64) -> String {
        let secure = if self.secure { "; Secure" } else { "" };
        format!("{}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}", self.cookie_name())
    }
}

/// Los dos secretos de una sesión: el de la cookie y la clave que guarda la página (`KEY_HEADER`).
#[derive(Clone, Debug, PartialEq)]
pub struct Keys {
    pub cookie: String,
    pub page: String,
}

#[derive(Debug, PartialEq)]
enum Answer {
    Waiting,
    Accepted(Keys),
    Rejected,
}

/// Un `/?t=` con el token bueno. `id` (aleatorio) solo lo tiene el navegador que lo abrió.
#[derive(Debug, PartialEq)]
struct Attempt {
    id: String,
    until: u64,
    answer: Answer,
}

#[derive(Debug, PartialEq)]
struct Session {
    keys: Keys,
    since: u64,
    last: u64,
}

/// Respuesta a `/login/estado?i=<intento>`.
#[derive(Debug, PartialEq)]
pub enum LoginStatus {
    Waiting,
    /// Aceptado: los secretos de la sesión; salen una sola vez.
    Accepted(Keys),
    Rejected,
    /// Otro intento, o ninguno.
    Unknown,
}

/// Quién puede entrar. El token de la URL vale para un intento: el primer `/?t=` pregunta en Arusty y, si el usuario acepta,
/// el navegador de ese intento recibe los secretos de la sesión. Hay una sesión como mucho. Cuando acaba (`spent`), Arusty da
/// un token nuevo (`renew`).
pub struct Auth {
    token: String,
    used: bool,
    attempt: Option<Attempt>,
    session: Option<Session>,
    /// Por qué acabó la última sesión o el último intento: lo que se le dice a Arusty al pedir otro token.
    pub ended: &'static str,
    pub sites: Vec<Site>,
    fails: Fails,
}

impl Auth {
    pub fn new(token: String, site: Site) -> Auth {
        Auth { token, used: false, attempt: None, session: None, ended: "", sites: vec![site], fails: Fails::default() }
    }

    /// `/?t=` válido (`Action::Login`): empieza el intento, que caduca en `LOGIN_WAIT`. Solo con el token sin usar.
    pub fn begin(&mut self, id: String, now: u64) {
        if !self.used {
            self.used = true;
            self.attempt = Some(Attempt { id, until: now + LOGIN_WAIT, answer: Answer::Waiting });
        }
    }

    /// Respuesta de Arusty al intento `id`: `Some(secretos)` si el usuario aceptó. Si ya caducó, o es de otro intento,
    /// no cambia nada.
    pub fn resolve(&mut self, id: &str, keys: Option<Keys>, now: u64) {
        self.expire(now);
        let Some(a) = self.attempt.as_mut().filter(|a| a.answer == Answer::Waiting && same(&a.id, id)) else { return };
        match keys {
            Some(k) => (a.answer, a.until) = (Answer::Accepted(k), now + PICKUP_WAIT),
            None => {
                a.answer = Answer::Rejected;
                self.ended = "rechazada";
            }
        }
    }

    /// `/login/estado?i=<id>`. Un intento aceptado entrega sus secretos y pasa a sesión.
    pub fn status(&mut self, id: &str, now: u64) -> LoginStatus {
        self.expire(now);
        let Some(a) = self.attempt.take_if(|a| same(&a.id, id)) else { return LoginStatus::Unknown };
        match a.answer {
            Answer::Accepted(keys) => {
                self.session = Some(Session { keys: keys.clone(), since: now, last: now });
                LoginStatus::Accepted(keys)
            }
            Answer::Waiting | Answer::Rejected => {
                let s = if a.answer == Answer::Waiting { LoginStatus::Waiting } else { LoginStatus::Rejected };
                self.attempt = Some(a);
                s
            }
        }
    }

    /// Da por acabado lo que ha caducado: la sesión, un intento sin respuesta y un acceso aceptado que nadie recogió.
    pub fn expire(&mut self, now: u64) {
        if self.session.as_ref().is_some_and(|s| now.saturating_sub(s.last) >= IDLE_MAX || now.saturating_sub(s.since) >= SESSION_MAX) {
            self.close("caducada");
        }
        if let Some(a) = self.attempt.as_mut().filter(|a| a.answer != Answer::Rejected && now >= a.until) {
            a.answer = Answer::Rejected;
            self.ended = "rechazada";
        }
    }

    /// Acaba la sesión: sus secretos dejan de valer ya.
    pub fn close(&mut self, why: &'static str) {
        self.session = None;
        self.ended = why;
    }

    /// El token está gastado y nadie está dentro ni entrando: hace falta otro para volver a entrar.
    pub fn spent(&self) -> bool {
        self.used && self.session.is_none() && self.attempt.as_ref().is_none_or(|a| a.answer == Answer::Rejected)
    }

    /// Token nuevo de Arusty. El último intento rechazado se queda para que su navegador lea el rechazo.
    pub fn renew(&mut self, token: String) {
        if self.spent() {
            (self.token, self.used) = (token, false);
        }
    }

    /// Los secretos de la sesión que hay, para que una conexión que sigue abierta compruebe luego si es la misma (`alive`).
    pub fn keys(&self) -> Option<Keys> {
        self.session.as_ref().map(|s| s.keys.clone())
    }

    /// Si `keys` siguen siendo las de la sesión: una página abierta la está usando.
    pub fn alive(&mut self, keys: &Keys, now: u64) -> bool {
        self.expire(now);
        let Some(s) = self.session.as_mut().filter(|s| s.keys == *keys) else { return false };
        s.last = now;
        true
    }

    /// La sesión de la petición: con `page`, además de la cookie tiene que traer la clave de la página. Cuenta como uso.
    fn enter(&mut self, req: &Request, site: &Site, page: bool, now: u64) -> bool {
        self.expire(now);
        let Some(s) = self.session.as_mut() else { return false };
        let name = site.cookie_name();
        let cookie = req.header("cookie").is_some_and(|c| {
            c.split(';').filter_map(|p| p.trim().split_once('=')).any(|(n, v)| n == name && same(v, &s.keys.cookie))
        });
        let ok = cookie && (!page || req.header(KEY_HEADER).is_some_and(|k| same(k, &s.keys.page)));
        if ok {
            s.last = now;
        }
        ok
    }
}

/// Peticiones sin acceso de cada IP. Quien ya tiene sesión no pasa por aquí: no se le puede dejar fuera fallando adrede.
#[derive(Default)]
struct Fails(HashMap<IpAddr, Vec<u64>>);

impl Fails {
    fn blocked(&mut self, ip: IpAddr, now: u64) -> bool {
        self.0.retain(|_, at| {
            at.retain(|t| now.saturating_sub(*t) < FAIL_WINDOW);
            !at.is_empty()
        });
        self.0.get(&ip).map_or(self.0.len() >= MAX_IPS, |at| at.len() >= MAX_FAILS)
    }

    fn note(&mut self, ip: IpAddr, now: u64) {
        self.0.entry(ip).or_default().push(now);
    }
}

/// El `User-Agent` tal como lo enseña la tarjeta de Arusty: sin caracteres de control y hasta `AGENT_MAX` caracteres.
pub fn agent_label(ua: &str) -> String {
    ua.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(AGENT_MAX).collect()
}

/// Petición `login_movil` para Arusty: la tarjeta «¿Dar acceso al móvil?» con la IP y el navegador de quien abrió `/?t=`.
pub fn login_request(ip: &str, agent: &str) -> Value {
    json!({"v": CTL_VERSION, "op": "login_movil", "args": {"ip": ip, "agente": agent_label(agent)}})
}

/// Petición `fin_movil`: la sesión o el intento acabó (`why`) y hace falta otro token, que viene en la respuesta.
pub fn end_request(why: &str) -> Value {
    json!({"v": CTL_VERSION, "op": "fin_movil", "args": {"motivo": why}})
}

#[derive(Debug, PartialEq)]
pub enum Action {
    /// La página y lo que carga.
    Page,
    Style,
    Script,
    Icon,
    /// Una caja de `arte::svg`: forma, borde y relleno, sin validar.
    Box([String; 3]),
    /// `/?t=<token>` válido y sin usar: pregunta en Arusty (`login_request`) y redirige a `/login/estado`.
    Login,
    /// `/login/estado?i=<intento>`: espera, acceso o rechazo (`Auth::status`).
    LoginStatus(String),
    /// Una petición para Arusty, por el canal.
    Ctl(Value),
    /// Un mensaje para una sesión. `id` lo pone la página: el mismo dos veces (un reintento tras un corte) se envía una.
    Send { id: String, call: Value },
    /// La conexión por la que Arusty avisa de lo nuevo.
    Live(Live),
    /// Cerrar la sesión desde el móvil.
    Logout,
    Fail { status: u16, msg: String },
}

/// Lo que la página ya tiene, y lo que se pide a Arusty con ello (`cambios`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    list: u64,
    session: Option<String>,
    rev: Option<u64>,
}

/// Lo que espera Arusty a que haya algo nuevo antes de contestar en vacío. Es poco para que una conexión que la página ya dejó
/// (al cambiar de conversación) suelte pronto su hilo, aquí y en Arusty; el móvil no lo nota (`main::BEAT`).
pub const LIVE_WAIT_MS: u64 = 2_000;

impl Live {
    pub fn request(&self) -> Value {
        json!({"v": CTL_VERSION, "op": "cambios", "args": {"lista": self.list, "sesion": self.session, "rev": self.rev, "espera_ms": LIVE_WAIT_MS}})
    }

    /// Apunta lo que trae la respuesta `data`, que la página va a recibir. `false` si no trae nada nuevo.
    pub fn advance(&mut self, data: &Value) -> bool {
        self.list = data["lista"].as_u64().unwrap_or(self.list);
        let talk = &data["conversacion"];
        self.rev = talk["rev"].as_u64().or(self.rev);
        !talk.is_null() || !data["sesiones"].is_null()
    }

    /// Arusty no conoce la sesión abierta: sigue solo con la lista. `false` si no había ninguna abierta.
    pub fn forget_session(&mut self) -> bool {
        self.rev = None;
        self.session.take().is_some()
    }
}

fn fail(status: u16, msg: impl Into<String>) -> Action {
    Action::Fail { status, msg: msg.into() }
}

/// Compara sin salir antes en el primer byte distinto: el tiempo no dice cuántos bytes acierta un intento.
pub fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y))) == 0
}

/// Un número de la consulta; `None` si no está.
fn number(req: &Request, name: &str) -> Result<Option<u64>, std::num::ParseIntError> {
    req.param(name).map(str::parse).transpose()
}

/// Qué hacer con una petición ya leída que llega de `peer` por `site` (`site_of`).
pub fn route(req: &Request, site: &Site, auth: &mut Auth, peer: IpAddr, now: u64) -> Action {
    if req.header(FUNNEL_HEADER).is_some() {
        return fail(403, FUNNEL);
    }
    match (req.method.as_str(), req.path.as_str()) {
        // Sin secretos: son los del programa, iguales para todos.
        ("GET", "/app.css") => return Action::Style,
        ("GET", "/app.js") => return Action::Script,
        ("GET", "/icono.svg") => return Action::Icon,
        ("GET", "/arte/caja.svg") => return Action::Box(["f", "b", "r"].map(|k| req.param(k).unwrap_or_default().to_string())),
        (_, p) if p != "/" && p != "/login/estado" && !p.starts_with("/api/") => return fail(404, "no existe"),
        _ => {}
    }
    let api = req.path.starts_with("/api/");
    let entry = req.path == "/login/estado" || (req.path == "/" && req.param("t").is_some());
    if !entry && auth.enter(req, site, api, now) {
        return inside(req, site);
    }
    if auth.fails.blocked(peer, now) {
        return fail(429, TOO_MANY);
    }
    let action = match (req.method.as_str(), req.param("t"), req.param("i")) {
        ("GET", Some(t), _) if req.path == "/" => match (same(t, &auth.token), auth.used) {
            (true, false) => Action::Login,
            (true, true) => fail(401, LINK_USED),
            (false, _) => fail(401, NO_TOKEN),
        },
        ("GET", _, Some(i)) if req.path == "/login/estado" && auth.attempt.as_ref().is_some_and(|a| same(&a.id, i)) => Action::LoginStatus(i.to_string()),
        _ => fail(401, NO_TOKEN),
    };
    if matches!(action, Action::Fail { .. }) {
        auth.fails.note(peer, now);
    }
    action
}

/// La dirección por la que llega la petición, según su `Host`; `Err` si no es ninguna de las del puente.
pub fn site_of(req: &Request, sites: &[Site]) -> Result<Site, Action> {
    let host = req.header("host").unwrap_or_default();
    sites.iter().find(|s| s.host.eq_ignore_ascii_case(host)).cloned().ok_or_else(|| fail(421, WRONG_HOST))
}

/// Las rutas de quien ya tiene sesión.
fn inside(req: &Request, site: &Site) -> Action {
    if req.method != "GET" && !req.header("origin").is_some_and(|o| o.eq_ignore_ascii_case(&site.origin)) {
        return fail(403, WRONG_ORIGIN);
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => Action::Page,
        ("GET", "/api/vivo") => {
            let (Ok(list), Ok(rev)) = (number(req, "lista"), number(req, "rev")) else { return fail(400, "`lista` y `rev` tienen que ser números") };
            Action::Live(Live { list: list.unwrap_or(0), session: req.param("sesion").filter(|s| !s.trim().is_empty()).map(str::to_string), rev })
        }
        ("GET", "/api/anteriores") => {
            let (Some(sesion), Ok(Some(antes))) = (req.param("sesion").filter(|s| !s.trim().is_empty()), number(req, "antes")) else {
                return fail(400, "faltan `sesion` o `antes`");
            };
            Action::Ctl(json!({"v": CTL_VERSION, "op": "anteriores", "args": {"sesion": sesion, "antes": antes}}))
        }
        ("POST", "/api/enviar") => {
            // Una web ajena solo puede mandar JSON con una petición previa (CORS), que este servidor no contesta.
            if !req.header("content-type").is_some_and(|c| c.starts_with("application/json")) {
                return fail(415, "el cuerpo tiene que ser application/json");
            }
            let Ok(body) = serde_json::from_slice::<Value>(&req.body) else { return fail(400, "el cuerpo no es JSON válido") };
            let text = |k: &str| body.get(k).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string);
            let (Some(sesion), Some(texto), Some(id)) = (text("sesion"), text("texto"), text("envio").filter(|i| i.len() <= 64)) else {
                return fail(400, "faltan `sesion`, `texto` o `envio`");
            };
            Action::Send { id, call: json!({"v": CTL_VERSION, "op": "enviar", "args": {"sesion": sesion, "texto": texto}}) }
        }
        ("POST", "/api/salir") => Action::Logout,
        (_, "/" | "/api/vivo" | "/api/anteriores" | "/api/enviar" | "/api/salir") => fail(405, "método no permitido"),
        _ => fail(404, "no existe"),
    }
}

/// Lo que puede salir mal hablando con Arusty.
#[derive(Debug, PartialEq)]
pub enum CallError {
    NotRunning,
    /// No contestó a tiempo: no se sabe si lo hizo.
    NoAnswer,
}

/// La respuesta de la API local (`{"ok", "datos" | "error"}`) tal cual al navegador: 200 si `ok`, 400 si Arusty dijo que no.
pub fn ctl_response(r: Result<Value, CallError>) -> Response {
    match r {
        Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => Response::json(200, &v),
        Ok(v) if v.get("ok").is_some() => Response::json(400, &v),
        Ok(_) => error_json(502, "Arusty contestó algo que no se entiende"),
        Err(CallError::NotRunning) => error_json(503, NOT_RUNNING),
        Err(CallError::NoAnswer) => error_json(504, "Arusty no contestó a tiempo"),
    }
}

pub fn error_json(status: u16, msg: &str) -> Response {
    Response::json(status, &json!({"ok": false, "error": msg}))
}

/// La dirección HTTPS que `tailscale serve` reenvía a `listen`, sacada de `tailscale serve status --json`: `Ok(None)` si no hay
/// ninguna, `Err` si va por «localhost» o está abierta a internet con Funnel. Solo vale si reenvía la raíz: la página pide `/app.js`.
pub fn served(status: &str, listen: &SocketAddr) -> Result<Option<String>, &'static str> {
    let Ok(v) = serde_json::from_str::<Value>(status) else { return Ok(None) };
    let target = |p: &str| p.strip_prefix("http://").unwrap_or(p).trim_end_matches('/') == listen.to_string();
    let localhost = |p: &str| p.contains("localhost:") && target(&p.replace("localhost:", "127.0.0.1:"));
    if v["Web"].as_object().into_iter().flatten().any(|(_, w)| w["Handlers"]["/"]["Proxy"].as_str().is_some_and(localhost)) {
        return Err(LOCALHOST);
    }
    let sites = v["Web"].as_object().into_iter().flatten();
    for (host, _) in sites.filter(|(_, w)| w["Handlers"]["/"]["Proxy"].as_str().is_some_and(target)) {
        let Some((name, port)) = host.rsplit_once(':') else { continue };
        if v["TCP"][port]["HTTPS"] != true || name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
            continue;
        }
        if v["AllowFunnel"][host] == true {
            return Err(FUNNEL);
        }
        return Ok(Some(if port == "443" { name.to_string() } else { host.clone() }));
    }
    Ok(None)
}

/// Petición `direccion_movil`: la dirección HTTPS para la tarjeta de Arusty.
pub fn address_request(site: &Site) -> Value {
    json!({"v": CTL_VERSION, "op": "direccion_movil", "args": {"url": site.origin}})
}

/// Quién entra, para la tarjeta de acceso. Detrás de `tailscale serve` todo llega de 127.0.0.1 y la IP es la que él dice en
/// `X-Forwarded-For`: se enseña como tal, porque un programa del PC también podría escribirla.
pub fn visitor(req: &Request, site: &Site, peer: IpAddr) -> String {
    match req.header("x-forwarded-for").and_then(|h| h.trim().parse::<IpAddr>().ok()) {
        Some(ip) if site.secure && peer.is_loopback() => format!("{ip} (según tailscale serve)"),
        _ => peer.to_string(),
    }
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
    /// Secretos de la sesión, creados al aceptar el primer login.
    const S: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    const K: &str = "aaaabbbbccccddddaaaabbbbccccddddaaaabbbbccccddddaaaabbbbccccdddd";
    /// `Host` que manda el navegador al abrir `http://127.0.0.1:8765`.
    const H: &str = "127.0.0.1:8765";
    const O: &str = "http://127.0.0.1:8765";
    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 7));
    const NOW: u64 = 1_800_000_000;

    fn keys() -> Keys {
        Keys { cookie: S.into(), page: K.into() }
    }

    /// El token sin usar.
    fn fresh() -> Auth {
        Auth::new(T.into(), Site::direct(H))
    }

    /// El token ya usado y una sesión abierta en `NOW`.
    fn used() -> Auth {
        let mut a = fresh();
        a.begin("i".into(), NOW);
        a.resolve("i", Some(keys()), NOW);
        assert_eq!(a.status("i", NOW), LoginStatus::Accepted(keys()));
        a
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

    /// Como la página: cookie, clave, `Origin` y JSON.
    fn mine(method: &str, target: &str, body: &str) -> Request {
        req(method, target, &[("Cookie", &format!("otra=1; {COOKIE}={S}")), (KEY_HEADER, K), ("Origin", O), ("Content-Type", "application/json")], body)
    }

    fn go(r: &Request, auth: &mut Auth) -> Action {
        at(r, auth, IP, NOW)
    }

    fn at(r: &Request, auth: &mut Auth, ip: IpAddr, now: u64) -> Action {
        match site_of(r, &auth.sites) {
            Ok(site) => route(r, &site, auth, ip, now),
            Err(a) => a,
        }
    }

    fn status(a: Action) -> u16 {
        match a {
            Action::Fail { status, .. } => status,
            _ => 200,
        }
    }

    #[test]
    fn compara_tokens_enteros() {
        assert!(same(T, T));
        assert!(!same(T, &T[..63]));
        assert!(!same(T, &format!("{}0", &T[..63])));
        assert!(!same("", T));
    }

    /// La cookie sola abre la página, que no lleva datos; la API pide también la clave. Un programa que escuche en otro
    /// puerto de la misma IP recibe la cookie, pero no la clave.
    #[test]
    fn la_api_pide_la_cookie_y_la_clave_de_la_pagina() {
        let c = format!("{COOKIE}={S}");
        assert_eq!(go(&req("GET", "/", &[("Cookie", &c)], ""), &mut used()), Action::Page);
        assert_eq!(status(go(&mine("GET", "/api/vivo", ""), &mut used())), 200);
        for h in [
            vec![("Cookie", c.as_str())],
            vec![(KEY_HEADER, K)],
            vec![("Cookie", c.as_str()), (KEY_HEADER, S)],
            vec![("Cookie", c.as_str()), (KEY_HEADER, "")],
            vec![("Authorization", "Bearer fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"), (KEY_HEADER, K)],
        ] {
            assert_eq!(go(&req("GET", "/api/vivo", &h, ""), &mut used()), fail(401, NO_TOKEN), "{h:?}");
        }
        for bad in [format!("x{COOKIE}={S}"), format!("{COOKIE}=malo"), format!("{COOKIE}={T}"), S.to_string()] {
            assert_eq!(go(&req("GET", "/", &[("Cookie", &bad)], ""), &mut used()), fail(401, NO_TOKEN), "{bad}");
        }
    }

    #[test]
    fn la_cookie_es_httponly_y_samesite_strict() {
        let c = Site::direct(H).login_cookie(S);
        assert!(c.starts_with(&format!("{COOKIE}={S};")));
        assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.contains("Path=/") && !c.contains("Secure"));
        assert!(Site::direct(H).logout_cookie().contains(&format!("{COOKIE}=;")) && Site::direct(H).logout_cookie().contains("Max-Age=0"));
    }

    #[test]
    fn el_token_de_la_url_vale_una_sola_vez() {
        let login = req("GET", &format!("/?t={T}"), &[], "");
        assert_eq!(go(&login, &mut fresh()), Action::Login);
        assert_eq!(go(&req("GET", "/?t=malo", &[], ""), &mut fresh()), fail(401, NO_TOKEN));
        assert_eq!(go(&login, &mut used()), fail(401, LINK_USED));
        assert!(LINK_USED.contains("ya se usó") && LINK_USED.contains("cierra su sesión"), "{LINK_USED}");
        assert_eq!(go(&req("GET", "/?t=malo", &[], ""), &mut used()), fail(401, NO_TOKEN));
    }

    #[test]
    fn solo_atiende_el_host_donde_escucha() {
        let login = format!("/?t={T}");
        for host in ["evil.example", "evil.example:8765", "localhost:8765", "127.0.0.1:8766", "127.0.0.1", "127.0.0.1:8765.evil.example"] {
            assert_eq!(go(&req("GET", &login, &[("Host", host)], ""), &mut fresh()), fail(421, WRONG_HOST), "{host}");
            assert_eq!(go(&req("GET", "/app.js", &[("Host", host)], ""), &mut used()), fail(421, WRONG_HOST), "{host}");
        }
        let sin_host = crate::http::read_request(&mut format!("GET {login} HTTP/1.1\r\n\r\n").as_bytes()).unwrap();
        assert_eq!(go(&sin_host, &mut fresh()), fail(421, WRONG_HOST));
        // IPv6, entre corchetes como lo escribe `SocketAddr`.
        let v6 = || Auth::new(T.into(), Site::direct("[fd7a:115c:a1e0::1]:8765"));
        assert_eq!(go(&req("GET", &login, &[("Host", "[fd7a:115c:a1e0::1]:8765")], ""), &mut v6()), Action::Login);
        assert_eq!(go(&req("GET", &login, &[("Host", "[FD7A:115C:A1E0::1]:8765")], ""), &mut v6()), Action::Login);
        assert_eq!(go(&req("GET", &login, &[("Host", "fd7a:115c:a1e0::1:8765")], ""), &mut v6()), fail(421, WRONG_HOST));
    }

    /// Una escritura con la sesión buena pero lanzada desde otra web, o sin decir desde dónde, no llega a Arusty.
    #[test]
    fn una_escritura_solo_vale_desde_la_pagina() {
        let c = format!("{COOKIE}={S}");
        let body = r#"{"sesion":"a","texto":"b","envio":"1"}"#;
        for origin in [None, Some("null"), Some("http://evil.example"), Some("https://127.0.0.1:8765"), Some("http://127.0.0.1:9999"), Some("http://127.0.0.1:8765.evil.example")] {
            for path in ["/api/enviar", "/api/salir"] {
                let mut h = vec![("Cookie", c.as_str()), (KEY_HEADER, K), ("Content-Type", "application/json")];
                h.extend(origin.map(|o| ("Origin", o)));
                assert_eq!(go(&req("POST", path, &h, body), &mut used()), fail(403, WRONG_ORIGIN), "{path} {origin:?}");
            }
        }
        assert_eq!(status(go(&mine("POST", "/api/enviar", body), &mut used())), 200);
        assert_eq!(go(&mine("POST", "/api/salir", ""), &mut used()), Action::Logout);
    }

    #[test]
    fn sin_acceso_todo_es_401() {
        for (m, p) in [("GET", "/"), ("GET", "/api/vivo"), ("GET", "/api/anteriores?sesion=a&antes=3"), ("POST", "/api/enviar"), ("POST", "/api/salir"), ("GET", "/login/estado"), ("GET", "/login/estado?i=x")] {
            assert_eq!(go(&req(m, p, &[], ""), &mut used()), fail(401, NO_TOKEN), "{m} {p}");
            assert_eq!(go(&req(m, p, &[], ""), &mut fresh()), fail(401, NO_TOKEN), "{m} {p}");
        }
    }

    /// Tras `MAX_FAILS` fallos, la IP espera: ni el token bueno se mira. Otra IP y quien ya tiene sesión siguen.
    #[test]
    fn demasiados_fallos_de_una_ip_esperan_un_minuto() {
        let (bad, good) = (req("GET", "/?t=malo", &[], ""), req("GET", &format!("/?t={T}"), &[], ""));
        let mut auth = fresh();
        for _ in 0..MAX_FAILS {
            assert_eq!(status(go(&bad, &mut auth)), 401);
        }
        assert_eq!(go(&bad, &mut auth), fail(429, TOO_MANY));
        assert_eq!(go(&good, &mut auth), fail(429, TOO_MANY));
        assert_eq!(at(&good, &mut auth, "100.64.0.8".parse().unwrap(), NOW), Action::Login, "otra IP");
        assert_eq!(at(&good, &mut auth, IP, NOW + FAIL_WINDOW), Action::Login, "al minuto");

        let mut auth = used();
        for _ in 0..MAX_FAILS * 2 {
            go(&bad, &mut auth);
        }
        assert_eq!(status(go(&bad, &mut auth)), 429);
        assert_eq!(status(go(&mine("GET", "/api/vivo", ""), &mut auth)), 200, "la sesión no se queda fuera");
        // Un aluvión de IP distintas no hace crecer la memoria.
        for n in 0..2000u32 {
            at(&bad, &mut auth, IpAddr::V4((0x6440_0000 + n).into()), NOW);
        }
        assert!(auth.fails.0.len() <= MAX_IPS);
    }

    #[test]
    fn la_sesion_caduca_sin_uso_y_a_los_siete_dias() {
        let r = mine("GET", "/api/vivo", "");
        let mut auth = used();
        assert_eq!(status(at(&r, &mut auth, IP, NOW + IDLE_MAX - 1)), 200);
        assert_eq!(status(at(&r, &mut auth, IP, NOW + IDLE_MAX + 10)), 200, "el uso la alarga");
        assert_eq!(status(at(&r, &mut auth, IP, NOW + 2 * IDLE_MAX + 10)), 401, "un día sin usarla");
        assert!(auth.spent() && auth.ended == "caducada");

        let mut auth = used();
        let mut t = NOW;
        while t + 3600 < NOW + SESSION_MAX {
            t += 3600;
            assert_eq!(status(at(&r, &mut auth, IP, t)), 200);
        }
        assert!(auth.alive(&keys(), t));
        assert_eq!(status(at(&r, &mut auth, IP, NOW + SESSION_MAX)), 401, "siete días como mucho");
        assert!(!auth.alive(&keys(), NOW + SESSION_MAX));
    }

    #[test]
    fn al_cerrar_la_sesion_sus_secretos_no_valen_y_hace_falta_otro_token() {
        let mut auth = used();
        assert!(!auth.spent());
        auth.close("cerrada");
        assert_eq!(status(go(&mine("GET", "/api/vivo", ""), &mut auth)), 401);
        assert!(!auth.alive(&keys(), NOW));
        let old = req("GET", &format!("/?t={T}"), &[], "");
        assert_eq!(go(&old, &mut auth), fail(401, LINK_USED));
        assert!(auth.spent());
        auth.renew(K.into());
        assert!(!auth.spent());
        assert_eq!(go(&old, &mut auth), fail(401, NO_TOKEN));
        assert_eq!(go(&req("GET", &format!("/?t={K}"), &[], ""), &mut auth), Action::Login);
        // Con alguien dentro, un token nuevo no cambia nada.
        let mut auth = used();
        auth.renew(K.into());
        assert_eq!(go(&old, &mut auth), fail(401, LINK_USED));
    }

    #[test]
    fn traduce_cada_ruta_a_su_peticion_de_la_api_local() {
        assert_eq!(go(&mine("GET", "/", ""), &mut used()), Action::Page);
        let live = |q: &str| match go(&mine("GET", &format!("/api/vivo{q}"), ""), &mut used()) {
            Action::Live(l) => l.request(),
            a => panic!("{a:?}"),
        };
        assert_eq!(live(""), json!({"v": 1, "op": "cambios", "args": {"lista": 0, "sesion": null, "rev": null, "espera_ms": LIVE_WAIT_MS}}));
        assert_eq!(live("?lista=7&sesion=abc-1&rev=12"), json!({"v": 1, "op": "cambios", "args": {"lista": 7, "sesion": "abc-1", "rev": 12, "espera_ms": LIVE_WAIT_MS}}));
        assert_eq!(
            go(&mine("GET", "/api/anteriores?sesion=abc-1&antes=40", ""), &mut used()),
            Action::Ctl(json!({"v": 1, "op": "anteriores", "args": {"sesion": "abc-1", "antes": 40}}))
        );
        assert_eq!(
            go(&mine("POST", "/api/enviar", r#"{"sesion":"abc-1","texto":"hola\nmundo","envio":"e1"}"#), &mut used()),
            Action::Send { id: "e1".into(), call: json!({"v": 1, "op": "enviar", "args": {"sesion": "abc-1", "texto": "hola\nmundo"}}) }
        );
    }

    #[test]
    fn lo_pedido_avanza_con_lo_recibido() {
        let mut l = Live { list: 3, session: Some("a".into()), rev: Some(5) };
        assert!(!l.advance(&json!({"lista": 3})), "un latido");
        assert!(l.advance(&json!({"lista": 4, "sesiones": [], "aspecto": {}})));
        assert!(l.advance(&json!({"lista": 4, "conversacion": {"rev": 9}})));
        assert_eq!((l.list, l.rev), (4, Some(9)));
        assert!(l.forget_session() && !l.forget_session());
        assert_eq!(l.request()["args"]["rev"], Value::Null);
    }

    #[test]
    fn rechaza_peticiones_de_la_api_incompletas() {
        let code = |m, p, b| status(go(&mine(m, p, b), &mut used()));
        for bad in ["/api/vivo?lista=-1", "/api/vivo?rev=x", "/api/anteriores", "/api/anteriores?sesion=a", "/api/anteriores?sesion=a&antes=-1"] {
            assert_eq!(code("GET", bad, ""), 400, "{bad}");
        }
        for bad in ["no es json", r#"{"sesion":"a","envio":"1"}"#, r#"{"sesion":"a","texto":"  ","envio":"1"}"#, r#"{"sesion":1,"texto":"b","envio":"1"}"#, r#"{"sesion":"a","texto":"b"}"#] {
            assert_eq!(code("POST", "/api/enviar", bad), 400, "{bad}");
        }
        assert_eq!(code("GET", "/api/enviar", ""), 405);
        assert_eq!(code("DELETE", "/api/vivo", ""), 405);
        assert_eq!(code("GET", "/api/otra", ""), 404);
        assert_eq!(code("GET", "/otra", ""), 404);
        let c = format!("{COOKIE}={S}");
        let sin_tipo = req("POST", "/api/enviar", &[("Cookie", &c), (KEY_HEADER, K), ("Origin", O)], r#"{"sesion":"a","texto":"b"}"#);
        assert_eq!(status(go(&sin_tipo, &mut used())), 415);
    }

    #[test]
    fn el_login_espera_a_que_lo_acepten_en_arusty() {
        let mut auth = fresh();
        let login = req("GET", &format!("/?t={T}"), &[], "");
        auth.begin("intento-1".into(), NOW);
        assert_eq!(auth.status("intento-1", NOW), LoginStatus::Waiting);
        assert_eq!(auth.status("otro", NOW), LoginStatus::Unknown);
        assert_eq!(go(&req("GET", "/login/estado?i=intento-1", &[], ""), &mut auth), Action::LoginStatus("intento-1".into()));
        assert_eq!(status(go(&req("GET", "/login/estado?i=otro", &[], ""), &mut auth)), 401);
        // Un solo intento por token: mientras espera, otro `/?t=` da 401.
        assert_eq!(go(&login, &mut auth), fail(401, LINK_USED));
        assert!(!auth.spent());
        auth.resolve("otro", Some(keys()), NOW);
        assert_eq!(auth.status("intento-1", NOW), LoginStatus::Waiting, "la respuesta de otro intento no cuenta");
        auth.resolve("intento-1", Some(keys()), NOW);
        assert!(!auth.alive(&keys(), NOW), "hasta que el navegador los recoge");
        assert_eq!(auth.status("otro", NOW), LoginStatus::Unknown);
        assert_eq!(auth.status("intento-1", NOW), LoginStatus::Accepted(keys()));
        assert!(auth.alive(&keys(), NOW));
        assert_eq!(auth.status("intento-1", NOW), LoginStatus::Unknown, "los secretos salen una sola vez");
        assert_eq!(go(&login, &mut auth), fail(401, LINK_USED));
    }

    #[test]
    fn rechazado_o_caducado_el_token_no_vale_mas() {
        let login = req("GET", &format!("/?t={T}"), &[], "");
        let mut auth = fresh();
        auth.begin("i".into(), NOW);
        auth.resolve("i", None, NOW);
        assert_eq!(auth.status("i", NOW), LoginStatus::Rejected);
        assert_eq!(go(&login, &mut auth), fail(401, LINK_USED));
        assert!(auth.spent() && auth.ended == "rechazada");
        // Con el token nuevo ya puesto, el navegador rechazado aún lee por qué.
        auth.renew(K.into());
        assert_eq!(auth.status("i", NOW), LoginStatus::Rejected);

        let mut auth = fresh();
        auth.begin("i".into(), NOW);
        assert_eq!(auth.status("i", NOW + LOGIN_WAIT - 1), LoginStatus::Waiting);
        assert_eq!(auth.status("i", NOW + LOGIN_WAIT), LoginStatus::Rejected);
        // La respuesta de Arusty que llega tarde ya no da acceso.
        auth.resolve("i", Some(keys()), NOW + LOGIN_WAIT);
        assert_eq!(auth.status("i", NOW + LOGIN_WAIT), LoginStatus::Rejected);
        assert!(!auth.alive(&keys(), NOW + LOGIN_WAIT));

        // Aceptado, pero el navegador no vuelve a por los secretos: caducan.
        let mut auth = fresh();
        auth.begin("i".into(), NOW);
        auth.resolve("i", Some(keys()), NOW + 5);
        assert_eq!(auth.status("i", NOW + 5 + PICKUP_WAIT), LoginStatus::Rejected);
        assert!(auth.spent());
    }

    const PUB: &str = "pc.tail1234.ts.net";

    /// Detrás de `tailscale serve`: `Host` y `Origin` son los de la dirección HTTPS, y la cookie es `Secure`.
    #[test]
    fn por_https_cambian_host_origin_y_cookie() {
        let mut auth = used();
        auth.sites.push(Site::public(PUB));
        let c = format!("__Host-{COOKIE}={S}");
        let page = |host: &str, cookie: &str, origin: &str| req("POST", "/api/salir", &[("Host", host), ("Cookie", cookie), (KEY_HEADER, K), ("Origin", origin)], "");
        assert_eq!(go(&page(PUB, &c, "https://pc.tail1234.ts.net"), &mut auth), Action::Logout);
        for origin in ["http://pc.tail1234.ts.net", O, "https://otro.tail1234.ts.net"] {
            assert_eq!(go(&page(PUB, &c, origin), &mut auth), fail(403, WRONG_ORIGIN), "{origin}");
        }
        assert_eq!(go(&page(H, &format!("{COOKIE}={S}"), O), &mut auth), Action::Logout, "la dirección directa sigue");
        assert_eq!(status(go(&page(PUB, &format!("{COOKIE}={S}"), "https://pc.tail1234.ts.net"), &mut auth)), 401, "sin el prefijo no vale");
        assert_eq!(go(&page("pc.tail1234.ts.net.malo.es", &c, "https://pc.tail1234.ts.net"), &mut auth), fail(421, WRONG_HOST));
        let set = Site::public(PUB).login_cookie(S);
        assert!(set.starts_with(&format!("__Host-{COOKIE}={S};")) && set.ends_with("; Secure") && set.contains("Path=/") && !set.contains("Domain"), "{set}");
        // Lo que entra de internet por Funnel no pasa ni con la sesión buena.
        let funnel = req("GET", "/", &[("Host", PUB), ("Cookie", &c), ("Tailscale-Funnel-Request", "?1")], "");
        assert_eq!(go(&funnel, &mut auth), fail(403, FUNNEL));
    }

    #[test]
    fn encuentra_la_direccion_de_tailscale_serve() {
        let listen: SocketAddr = H.parse().unwrap();
        let web = |host: &str, path: &str, to: &str, funnel: bool| {
            json!({"TCP": {"443": {"HTTPS": true}, "8443": {"HTTPS": true}, "80": {"HTTP": true}}, "Web": {host: {"Handlers": {path: {"Proxy": to}}}}, "AllowFunnel": {host: funnel}}).to_string()
        };
        let ok = |s: String| served(&s, &listen);
        assert_eq!(ok(web("pc.tail1234.ts.net:443", "/", "http://127.0.0.1:8765", false)), Ok(Some(PUB.into())));
        assert_eq!(ok(web("pc.tail1234.ts.net:8443", "/", "http://127.0.0.1:8765/", false)), Ok(Some("pc.tail1234.ts.net:8443".into())));
        // `localhost` puede ser `::1`, donde escucharía otro programa del PC con el puente en marcha.
        assert_eq!(ok(web("pc.tail1234.ts.net:443", "/", "http://localhost:8765", false)), Err(LOCALHOST));
        assert_eq!(ok(web("pc.tail1234.ts.net:443", "/", "http://127.0.0.1:8765", true)), Err(FUNNEL));
        for (host, path, to) in [
            ("pc.tail1234.ts.net:443", "/", "http://127.0.0.1:3000"),
            ("pc.tail1234.ts.net:443", "/arusty", "http://127.0.0.1:8765"),
            ("pc.tail1234.ts.net:80", "/", "http://127.0.0.1:8765"),
            ("pc\"><b>:443", "/", "http://127.0.0.1:8765"),
        ] {
            assert_eq!(ok(web(host, path, to, false)), Ok(None), "{host}{path} {to}");
        }
        assert_eq!((ok("{}".into()), ok("no es json".into())), (Ok(None), Ok(None)));
        assert_eq!(address_request(&Site::public(PUB))["args"], json!({"url": "https://pc.tail1234.ts.net"}));
    }

    #[test]
    fn la_ip_de_un_proxy_se_ensena_como_dicha_por_el() {
        let r = req("GET", "/", &[("X-Forwarded-For", "100.64.0.9")], "");
        let local = "127.0.0.1".parse().unwrap();
        assert_eq!(visitor(&r, &Site::public(PUB), local), "100.64.0.9 (según tailscale serve)");
        assert_eq!(visitor(&r, &Site::direct(H), local), "127.0.0.1", "sin HTTPS no hay proxy");
        assert_eq!(visitor(&r, &Site::public(PUB), IP), "100.64.0.7");
        assert_eq!(visitor(&req("GET", "/", &[("X-Forwarded-For", "<b>")], ""), &Site::public(PUB), local), "127.0.0.1");
    }

    #[test]
    fn pasa_la_respuesta_de_arusty_al_navegador() {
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

    #[test]
    fn pide_el_login_a_arusty_con_ip_y_navegador_saneado() {
        assert_eq!(
            login_request("100.64.0.7", "Mozilla/5.0 (Android)"),
            json!({"v": 1, "op": "login_movil", "args": {"ip": "100.64.0.7", "agente": "Mozilla/5.0 (Android)"}})
        );
        assert_eq!(agent_label("  a\u{1b}[31mb\r\nc\u{7f}\t "), "a[31mbc");
        let largo = "ñ".repeat(500);
        assert_eq!(agent_label(&largo).chars().count(), AGENT_MAX);
        assert_eq!(AGENT_MAX, 120);
    }
}
