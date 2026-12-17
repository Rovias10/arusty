//! `arusty-movil`: página web para seguir y escribir a las sesiones de Arusty desde el móvil (por Tailscale o la red
//! local). Lo arranca Arusty (`crates/arusty/src/phone.rs`) con un extremo de un `socketpair` como descriptor
//! `ARUSTY_MOVIL_FD`: por él llega primero el token de la URL y después va cada petición de `/api`, en el protocolo de
//! la API local (`crates/arusty/src/ctl.rs`). Ese descriptor es lo que da al móvil su autoridad; el token solo vive en
//! memoria y vale para un solo intento: el primer `/?t=` pide a Arusty la tarjeta «¿Dar acceso al móvil?» (`login_movil`)
//! y, solo si el usuario acepta, el navegador recibe un secreto de sesión (`puente::Auth`). Solo Linux.

#![cfg_attr(not(unix), allow(dead_code))]

mod http;
mod puente;

#[cfg(not(unix))]
fn main() {
    eprintln!("arusty-movil solo funciona en Linux por ahora");
    std::process::exit(1);
}

#[cfg(unix)]
fn main() {
    unix::main();
}

#[cfg(unix)]
mod unix {
    use crate::http::{self, Response};
    use crate::puente::{self, Action, CallError};
    use serde_json::Value;
    use std::ffi::OsString;
    use std::io::{self, BufRead, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::{FromRawFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    const PAGE: &str = include_str!("pagina.html");
    /// Mientras Arusty pregunta: se recarga sola cada 2 s (sin JavaScript) hasta la cookie o el rechazo.
    const WAIT_PAGE: &str = "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\">\
        <meta name=color-scheme content=\"light dark\"><meta http-equiv=refresh content=2><title>Arusty móvil</title>\
        <p style=\"font:1.1rem sans-serif;margin:2rem\">Acepta el acceso en el PC: Arusty enseña la tarjeta «¿Dar acceso al móvil?».\
        Esta página sigue sola.</p>";
    /// Conexiones HTTP atendidas a la vez; la siguiente recibe un 503.
    const MAX_CONNECTIONS: usize = 16;
    /// Lo que puede tardar en llegar una petición entera, y en salir su respuesta.
    const REQUEST_TIME: Duration = Duration::from_secs(10);
    /// Por qué se niega a arrancar sin el descriptor de Arusty.
    pub const NOT_FROM_ARUSTY: &str = "lo arranca Arusty (paleta → Puente del móvil)";
    const USAGE: &str = "Uso: arusty-movil [--escuchar <ip:puerto>] [--permitir-cualquier-red]\n\
        \n  Lo arranca Arusty (paleta → Puente del móvil), que le pasa el descriptor ARUSTY_MOVIL_FD.\
        \n  --escuchar <ip:puerto>     dónde escuchar (por defecto 127.0.0.1:8765; con Tailscale, su IP 100.x)\
        \n  --permitir-cualquier-red   deja escuchar en IP que no son el PC ni Tailscale, también en redes privadas\
        \n                             (sin cifrar: cualquiera en esa red podría ver el token)";

    pub struct Ctx {
        /// Bajo el `Mutex`, `route` y `Auth::begin` van juntos: dos `/?t=` a la vez no empiezan dos intentos.
        pub auth: Mutex<puente::Auth>,
        pub link: Link,
    }

    pub fn main() {
        let mut listen = "127.0.0.1:8765".to_string();
        let mut any = false;
        let mut args = std::env::args().skip(1);
        while let Some(a) = args.next() {
            match a.as_str() {
                "--escuchar" => match args.next() {
                    Some(v) => listen = v,
                    None => exit(&format!("falta la dirección tras --escuchar\n\n{USAGE}")),
                },
                "--permitir-cualquier-red" => any = true,
                "-h" | "--help" | "--ayuda" => {
                    println!("{USAGE}");
                    return;
                }
                other => exit(&format!("argumento desconocido: {other}\n\n{USAGE}")),
            }
        }
        let fd = descriptor(std::env::var_os("ARUSTY_MOVIL_FD")).unwrap_or_else(|e| exit(&e));
        // SAFETY: Arusty deja abierto ese descriptor solo para este proceso (`phone.rs`); nada más lo usa aquí.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        if stream.local_addr().is_err() {
            exit(&format!("ARUSTY_MOVIL_FD={fd} no es un socket: {NOT_FROM_ARUSTY}"));
        }
        // Arusty cerró su extremo (se cerró o paró el puente): el puente sale.
        let (token, link) = link(stream, || std::process::exit(0)).unwrap_or_else(|e| exit(&format!("no llegó el token de Arusty: {e}")));
        let addr = puente::listen_addr(&listen, any).unwrap_or_else(|e| exit(&e));
        if !puente::safe_ip(addr.ip()) {
            eprintln!("arusty-movil: {}", puente::UNSAFE_NETWORK);
        }
        let listener = TcpListener::bind(addr).unwrap_or_else(|e| exit(&format!("no se pudo escuchar en {addr}: {e}")));
        let addr = listener.local_addr().unwrap_or(addr);
        eprintln!("escucha en http://{addr}");
        let auth = puente::Auth::new(token, addr.to_string());
        serve(listener, Arc::new(Ctx { auth: Mutex::new(auth), link }));
    }

    fn exit(msg: &str) -> ! {
        eprintln!("arusty-movil: {msg}");
        std::process::exit(2);
    }

    /// El descriptor que da `ARUSTY_MOVIL_FD`. Sin la variable, o con 0, 1, 2 o algo que no es un número, no lo
    /// arrancó Arusty.
    pub fn descriptor(var: Option<OsString>) -> Result<RawFd, String> {
        let Some(v) = var else { return Err(format!("falta ARUSTY_MOVIL_FD: {NOT_FROM_ARUSTY}")) };
        match v.to_str().and_then(|s| s.parse::<RawFd>().ok()) {
            Some(fd) if fd > 2 => Ok(fd),
            _ => Err(format!("ARUSTY_MOVIL_FD={} no es un descriptor válido: {NOT_FROM_ARUSTY}", v.to_string_lossy())),
        }
    }

    /// Secreto de la sesión del móvil: 32 bytes de `/dev/urandom` en hexadecimal.
    pub fn new_secret() -> io::Result<String> {
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    fn is_token(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// El descriptor de Arusty: una petición y su respuesta cada vez (`Mutex`). Un hilo lee las respuestas; al leer EOF
    /// suelta su lado del canal y `call` devuelve `NotRunning`.
    pub struct Link {
        conn: Mutex<(UnixStream, mpsc::Receiver<String>)>,
    }

    /// Lee el token (la primera línea que manda Arusty) y arranca el hilo que lee las respuestas. `on_eof` se llama
    /// cuando Arusty cierra su extremo.
    pub fn link(stream: UnixStream, on_eof: impl FnOnce() + Send + 'static) -> io::Result<(String, Link)> {
        let writer = stream.try_clone()?;
        let mut lines = io::BufReader::new(stream);
        let mut token = String::new();
        lines.read_line(&mut token)?;
        let token = token.trim().to_string();
        if !is_token(&token) {
            return Err(io::Error::other("no es un token de 64 caracteres hexadecimales"));
        }
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("arusty".into()).spawn(move || {
            for line in lines.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
            drop(tx);
            on_eof();
        })?;
        Ok((token, Link { conn: Mutex::new((writer, rx)) }))
    }

    impl Link {
        /// Manda `req` en una línea JSON y espera su línea de respuesta. Arusty siempre contesta (sus esperas tienen
        /// tope): sin tiempo propio, una respuesta tardía nunca se cruza con la petición siguiente.
        pub fn call(&self, req: &Value) -> Result<Value, CallError> {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let (w, rx) = &mut *conn;
            w.write_all(format!("{req}\n").as_bytes()).map_err(|_| CallError::NotRunning)?;
            let line = rx.recv().map_err(|_| CallError::NotRunning)?;
            serde_json::from_str(&line).map_err(|e| CallError::Io(format!("respuesta que no es JSON: {e}")))
        }
    }

    /// Atiende `listener`: un hilo por conexión, como mucho `MAX_CONNECTIONS` a la vez.
    pub fn serve(listener: TcpListener, ctx: Arc<Ctx>) {
        let open = Arc::new(AtomicUsize::new(0));
        for mut stream in listener.incoming().flatten() {
            if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                open.fetch_sub(1, Ordering::SeqCst);
                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                let _ = http::write_response(&mut stream, &puente::error_json(503, "demasiadas conexiones a la vez"));
                continue;
            }
            let (ctx, open) = (ctx.clone(), open.clone());
            std::thread::spawn(move || {
                connection(stream, ctx);
                open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    }

    /// Lee de un `TcpStream` con un tiempo total: quien manda un byte cada pocos segundos no retiene la conexión.
    struct Deadline<'a> {
        stream: &'a TcpStream,
        until: Instant,
    }

    impl Read for Deadline<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let left = self.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(Some(left))?;
            self.stream.read(buf)
        }
    }

    fn connection(mut stream: TcpStream, ctx: Arc<Ctx>) {
        let _ = stream.set_write_timeout(Some(REQUEST_TIME));
        let read = http::read_request(&mut Deadline { stream: &stream, until: Instant::now() + REQUEST_TIME });
        let (line, response) = match read {
            Err(e) => ("-".to_string(), puente::error_json(e.status, e.msg)),
            // Solo método y ruta: la consulta puede llevar el token (`/?t=`).
            Ok(req) => {
                let ip = stream.peer_addr().map_or_else(|_| "?".into(), |a| a.ip().to_string());
                (format!("{} {}", req.method, req.path), respond(&req, &ip, &ctx))
            }
        };
        eprintln!("{line} {}", response.status);
        let _ = http::write_response(&mut stream, &response);
    }

    fn respond(req: &http::Request, ip: &str, ctx: &Arc<Ctx>) -> Response {
        let mut auth = ctx.auth.lock().unwrap_or_else(|e| e.into_inner());
        match puente::route(req, &auth) {
            Action::Page => Response::html(200, PAGE),
            Action::Login => {
                let Ok(attempt) = new_secret() else { return Response::html(500, &fail_page("no se pudo crear el intento de acceso")) };
                auth.begin(attempt.clone(), Instant::now());
                drop(auth);
                ask_arusty(ctx.clone(), attempt.clone(), puente::login_request(ip, req.header("user-agent").unwrap_or("")));
                see_other(&format!("/login/estado?i={attempt}"))
            }
            Action::LoginStatus(attempt) => match auth.status(&attempt, Instant::now()) {
                puente::LoginStatus::Waiting => Response::html(200, WAIT_PAGE),
                puente::LoginStatus::Cookie(secret) => {
                    let mut r = see_other("/");
                    r.headers.push(("Set-Cookie", puente::login_cookie(&secret)));
                    r
                }
                puente::LoginStatus::Rejected => Response::html(403, &fail_page(puente::REJECTED)),
                puente::LoginStatus::Unknown => Response::html(401, &fail_page(puente::NO_TOKEN)),
            },
            Action::Ctl(call) => {
                drop(auth);
                puente::ctl_response(ctx.link.call(&call))
            }
            Action::Fail { status, msg } if req.path.starts_with("/api/") => puente::error_json(status, &msg),
            Action::Fail { status, msg } => Response::html(status, &fail_page(&msg)),
        }
    }

    /// Pregunta a Arusty por el login del intento `attempt` en un hilo (la tarjeta espera hasta 120 s) y apunta la
    /// respuesta en `ctx.auth`: el secreto de la sesión solo se crea si el usuario acepta.
    fn ask_arusty(ctx: Arc<Ctx>, attempt: String, req: Value) {
        let answer = |ctx: &Ctx, attempt: &str, accepted: bool| {
            let secret = if accepted { new_secret().ok() } else { None };
            ctx.auth.lock().unwrap_or_else(|e| e.into_inner()).resolve(attempt, secret);
        };
        let (c, a) = (ctx.clone(), attempt.clone());
        let asked = std::thread::Builder::new().name("login".into()).spawn(move || {
            let accepted = c.link.call(&req).is_ok_and(|v| v.get("ok").and_then(Value::as_bool) == Some(true));
            answer(&c, &a, accepted);
        });
        if asked.is_err() {
            answer(&ctx, &attempt, false);
        }
    }

    fn see_other(to: &str) -> Response {
        let mut r = Response::html(303, "");
        r.headers.push(("Location", to.into()));
        r
    }

    fn fail_page(msg: &str) -> String {
        let msg = msg.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><meta name=color-scheme content=\"light dark\">\
             <title>Arusty móvil</title><p style=\"font:1.1rem sans-serif;margin:2rem\">{msg}</p>"
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;
        use std::sync::Mutex;
        use std::sync::mpsc;

        const TOKEN: &str = "ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01";

        /// Arusty falso al otro lado del descriptor: manda el token y contesta cada petición; guarda las que recibe.
        /// `login_movil` lo acepta si `accept`.
        fn fake_arusty(stream: UnixStream, accept: bool) -> Arc<Mutex<Vec<Value>>> {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            std::thread::spawn(move || {
                let mut w = stream.try_clone().unwrap();
                w.write_all(format!("{TOKEN}\n").as_bytes()).unwrap();
                for line in io::BufReader::new(stream).lines() {
                    let req: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    let reply = match req["op"].as_str() {
                        Some("sesiones") => json!({"ok": true, "datos": [{"id": "s1", "titulo": "Arreglar", "estado": "tu-turno"}]}),
                        Some("conversacion") => json!({"ok": true, "datos": {"items": [{"tipo": "usuario", "texto": "hola", "at_ms": 1}], "total": 4}}),
                        Some("enviar") => json!({"ok": true, "datos": {"modo": "auto"}}),
                        Some("login_movil") if accept => json!({"ok": true, "datos": {"aceptado": true}}),
                        Some("login_movil") => json!({"ok": false, "error": "rechazado por el usuario"}),
                        _ => json!({"ok": false, "error": "operación desconocida"}),
                    };
                    log.lock().unwrap().push(req);
                    w.write_all(format!("{reply}\n").as_bytes()).unwrap();
                }
            });
            seen
        }

        /// Manda `raw` con `Host: <addr>` tras la línea de petición, como un navegador.
        fn http(addr: std::net::SocketAddr, raw: &str) -> (u16, String) {
            let (line, rest) = raw.split_once("\r\n").unwrap();
            send(addr, &format!("{line}\r\nHost: {addr}\r\n{rest}"))
        }

        fn send(addr: std::net::SocketAddr, raw: &str) -> (u16, String) {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            (out[9..12].parse().unwrap(), out)
        }


        #[test]
        fn el_secreto_de_sesion_es_de_64_hex_y_distinto_cada_vez() {
            let (a, b) = (new_secret().unwrap(), new_secret().unwrap());
            assert!(is_token(&a) && is_token(&b) && a != b);
        }

        fn start(token: String, link: Link) -> std::net::SocketAddr {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let ctx = Ctx { auth: Mutex::new(puente::Auth::new(token, addr.to_string())), link };
            std::thread::spawn(move || serve(listener, Arc::new(ctx)));
            addr
        }

        #[test]
        fn sin_arusty_movil_fd_se_niega() {
            let e = descriptor(None).unwrap_err();
            assert!(e.contains(NOT_FROM_ARUSTY), "{e}");
            assert_eq!(NOT_FROM_ARUSTY, "lo arranca Arusty (paleta → Puente del móvil)");
            for v in ["", "tres", "-1", "0", "1", "2"] {
                assert!(descriptor(Some(v.into())).unwrap_err().contains(NOT_FROM_ARUSTY), "{v}");
            }
            assert_eq!(descriptor(Some("3".into())), Ok(3));
        }

        #[test]
        fn lee_el_token_del_descriptor_y_manda_las_peticiones_por_el() {
            let (puente, arusty) = UnixStream::pair().unwrap();
            let seen = fake_arusty(arusty, true);
            let (token, link) = link(puente, || {}).unwrap();
            assert_eq!(token, TOKEN);
            let addr = start(token, link);
            let token_bearer = format!("Authorization: Bearer {TOKEN}\r\n");

            // Otro `Host` (una web que apunta su dominio a 127.0.0.1) no llega ni al login.
            let (status, _) = send(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\nHost: malo.example:{}\r\n\r\n", addr.port()));
            assert_eq!(status, 421);

            let (status, _) = http(addr, "GET /api/sesiones HTTP/1.1\r\n\r\n");
            assert_eq!(status, 401);
            let (status, _) = http(addr, &format!("GET /api/sesiones HTTP/1.1\r\n{token_bearer}\r\n"));
            assert_eq!(status, 401, "el token de la URL no vale como Bearer");

            let cookie = login_until_answered(addr, "curl/8.11 \u{1b}[31m").expect("aceptado: la cookie llega");
            assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
            let cookie = cookie.split(';').next().unwrap();
            let secret = cookie.strip_prefix("arusty_movil=").unwrap();
            assert!(is_token(secret) && secret != TOKEN, "la cookie lleva un secreto nuevo, no el token: {secret}");

            // El enlace vale una vez: el segundo intento (quien copió la URL) no entra.
            let (status, again) = http(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\n\r\n"));
            assert_eq!(status, 401);
            assert!(again.contains("ya se usó") && !again.contains("Set-Cookie"), "{again}");
            let (status, _) = http(addr, &format!("GET /api/sesiones HTTP/1.1\r\n{token_bearer}\r\n"));
            assert_eq!(status, 401);
            let auth = format!("Authorization: Bearer {secret}\r\n");

            let (status, body) = http(addr, &format!("GET /api/sesiones HTTP/1.1\r\n{auth}\r\n"));
            assert_eq!(status, 200);
            let datos: Value = serde_json::from_str(body.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(datos, json!({"ok": true, "datos": [{"id": "s1", "titulo": "Arreglar", "estado": "tu-turno"}]}));

            let (status, page) = http(addr, &format!("GET / HTTP/1.1\r\nCookie: {cookie}\r\n\r\n"));
            assert_eq!(status, 200);
            assert!(page.contains("text/html") && page.contains("/api/conversacion"));

            // Varias a la vez: el descriptor lleva una petición y su respuesta cada vez, sin mezclarlas.
            let hilos: Vec<_> = (0..8)
                .map(|_| {
                    let cookie = cookie.to_string();
                    std::thread::spawn(move || http(addr, &format!("GET /api/conversacion?sesion=s1&desde=3 HTTP/1.1\r\nCookie: {cookie}\r\n\r\n")))
                })
                .collect();
            for h in hilos {
                let (status, body) = h.join().unwrap();
                assert_eq!(status, 200);
                assert!(body.contains(r#""total":4"#), "{body}");
            }

            let json = r#"{"sesion":"s1","texto":"sigue"}"#;
            let (status, body) = http(
                addr,
                &format!("POST /api/enviar HTTP/1.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{json}", json.len()),
            );
            assert_eq!(status, 200);
            assert!(body.contains(r#""modo":"auto""#), "{body}");

            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 11);
            assert_eq!(seen[0], json!({"v": 1, "op": "login_movil", "args": {"ip": "127.0.0.1", "agente": "curl/8.11 [31m"}}));
            assert_eq!(seen[1], json!({"v": 1, "op": "sesiones", "args": {}}));
            assert_eq!(seen[2], json!({"v": 1, "op": "conversacion", "args": {"sesion": "s1", "desde": 3}}));
            assert_eq!(seen[10], json!({"v": 1, "op": "enviar", "args": {"sesion": "s1", "texto": "sigue"}}), "sin token: la autoridad es el descriptor");
        }


        /// Abre `/?t=` y sigue la página de espera hasta que Arusty contesta: `Some(Set-Cookie)` si aceptó, `None` si no.
        /// Mientras espera, ni la página ni la redirección llevan cookie de sesión.
        fn login_until_answered(addr: std::net::SocketAddr, agent: &str) -> Option<String> {
            let (status, login) = http(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\nUser-Agent: {agent}\r\n\r\n"));
            assert_eq!(status, 303, "{login}");
            assert!(!login.contains("Set-Cookie"), "{login}");
            let wait = login.lines().find_map(|l| l.strip_prefix("Location: ")).unwrap().to_string();
            let id = wait.strip_prefix("/login/estado?i=").unwrap();
            assert!(is_token(id) && id != TOKEN, "{wait}");
            for _ in 0..100 {
                let (status, page) = http(addr, &format!("GET {wait} HTTP/1.1\r\n\r\n"));
                match status {
                    200 => {
                        assert!(page.contains("Acepta el acceso en el PC") && !page.contains("Set-Cookie"), "{page}");
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    303 => {
                        assert!(page.contains("Location: /\r\n"), "{page}");
                        return page.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).map(str::to_string);
                    }
                    403 => {
                        assert!(page.contains("Acceso rechazado") && !page.contains("Set-Cookie"), "{page}");
                        return None;
                    }
                    other => panic!("{other}: {page}"),
                }
            }
            panic!("Arusty no contestó");
        }

        #[test]
        fn rechazado_en_arusty_no_hay_cookie_y_el_token_no_vale_mas() {
            let (puente, arusty) = UnixStream::pair().unwrap();
            let seen = fake_arusty(arusty, false);
            let (token, link) = link(puente, || {}).unwrap();
            let addr = start(token, link);
            assert_eq!(login_until_answered(addr, "Mozilla/5.0"), None);
            let (status, again) = http(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\n\r\n"));
            assert_eq!(status, 401);
            assert!(again.contains("ya se usó") && !again.contains("Set-Cookie"), "{again}");
            assert_eq!(seen.lock().unwrap().len(), 1, "un solo intento llega a Arusty");
        }

        #[test]
        fn sale_al_leer_eof() {
            let (puente, arusty) = UnixStream::pair().unwrap();
            (&arusty).write_all(format!("{TOKEN}\n").as_bytes()).unwrap();
            let (tx, rx) = mpsc::channel();
            let (_, link) = link(puente, move || tx.send(()).unwrap()).unwrap();
            drop(arusty);
            rx.recv_timeout(Duration::from_secs(5)).expect("Arusty cerró: el puente sale");
            assert_eq!(link.call(&json!({"v": 1, "op": "sesiones", "args": {}})), Err(CallError::NotRunning));
        }

        #[test]
        fn un_token_malo_en_el_descriptor_no_arranca() {
            let (puente, arusty) = UnixStream::pair().unwrap();
            (&arusty).write_all(b"corto\n").unwrap();
            assert!(link(puente, || {}).is_err());
        }
    }
}
