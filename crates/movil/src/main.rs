//! `oxido-movil`: página web para seguir y escribir a las sesiones de Óxido desde el móvil (por Tailscale o la red
//! local). Cada ruta de `/api` se traduce a una petición de la API local de Óxido (`$XDG_RUNTIME_DIR/oxido-ctl.sock`).
//! Solo Linux: la API local aún no existe en Windows.

#![cfg_attr(not(unix), allow(dead_code))]

mod http;
mod puente;

#[cfg(not(unix))]
fn main() {
    eprintln!("oxido-movil solo funciona en Linux por ahora");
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
    use std::io::{self, BufRead, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    const PAGE: &str = include_str!("pagina.html");
    /// Conexiones HTTP atendidas a la vez; la siguiente recibe un 503.
    const MAX_CONNECTIONS: usize = 16;
    /// Lo que puede tardar en llegar una petición entera, y en salir su respuesta.
    const REQUEST_TIME: Duration = Duration::from_secs(10);
    /// Bytes de la respuesta de Óxido (una conversación larga pedida desde el principio).
    const MAX_REPLY: u64 = 16 * 1024 * 1024;
    const USAGE: &str = "Uso: oxido-movil [--escuchar <ip:puerto>] [--permitir-cualquier-red]\n\
        \n  --escuchar <ip:puerto>     dónde escuchar (por defecto 127.0.0.1:8765; con Tailscale, su IP 100.x)\
        \n  --permitir-cualquier-red   deja escuchar en IP que no son el PC ni Tailscale, también en redes privadas\
        \n                             (sin cifrar: cualquiera en esa red podría ver el token)";

    pub struct Ctx {
        pub token: String,
        pub socket: PathBuf,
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
        let addr = puente::listen_addr(&listen, any).unwrap_or_else(|e| exit(&e));
        if !puente::safe_ip(addr.ip()) {
            eprintln!("oxido-movil: {}", puente::UNSAFE_NETWORK);
        }
        let token_path = config_dir().join("movil.token");
        let token = load_or_create_token(&token_path).unwrap_or_else(|e| exit(&format!("{}: {e}", token_path.display())));
        let listener = TcpListener::bind(addr).unwrap_or_else(|e| exit(&format!("no se pudo escuchar en {addr}: {e}")));
        println!("oxido-movil escucha en http://{addr}");
        println!("Abre esta URL en el móvil una vez (guarda una cookie y quita el token de la barra):");
        println!("http://{addr}/?t={token}");
        let _ = io::stdout().flush();
        serve(listener, Arc::new(Ctx { token, socket: ctl_socket_path() }));
    }

    fn exit(msg: &str) -> ! {
        eprintln!("oxido-movil: {msg}");
        std::process::exit(2);
    }

    fn home() -> PathBuf {
        std::env::home_dir().unwrap_or_default()
    }

    /// `$XDG_CONFIG_HOME/oxido` (por defecto, o si está vacía, `~/.config/oxido`), como el resto de ficheros de Óxido.
    fn config_dir() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("oxido")
    }

    /// El socket de la API local (`live::ctl_socket_path`): `$XDG_RUNTIME_DIR` o, sin él, `~/.cache`.
    fn ctl_socket_path() -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".cache")).join("oxido-ctl.sock")
    }

    fn is_token(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// Lee el token de `path` o, si no existe, lo crea: 32 bytes de `/dev/urandom` en hexadecimal, fichero 0600.
    pub fn load_or_create_token(path: &Path) -> io::Result<String> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        match std::fs::read_to_string(path) {
            Ok(t) if is_token(t.trim()) => {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
                return Ok(t.trim().to_string());
            }
            Ok(_) => return Err(io::Error::other("no es un token de 64 caracteres hexadecimales; bórralo y se creará otro")),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Err(_) => {}
        }
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        f.write_all(format!("{token}\n").as_bytes())?;
        Ok(token)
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
                connection(stream, &ctx);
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

    fn connection(mut stream: TcpStream, ctx: &Ctx) {
        let _ = stream.set_write_timeout(Some(REQUEST_TIME));
        let read = http::read_request(&mut Deadline { stream: &stream, until: Instant::now() + REQUEST_TIME });
        let (line, response) = match read {
            Err(e) => ("-".to_string(), puente::error_json(e.status, e.msg)),
            // Solo método y ruta: la consulta puede llevar el token (`/?t=`).
            Ok(req) => (format!("{} {}", req.method, req.path), respond(&req, ctx)),
        };
        eprintln!("{line} {}", response.status);
        let _ = http::write_response(&mut stream, &response);
    }

    fn respond(req: &http::Request, ctx: &Ctx) -> Response {
        match puente::route(req, &ctx.token) {
            Action::Page => Response::html(200, PAGE),
            Action::Login => {
                let mut r = Response::html(303, "");
                r.headers.push(("Location", "/".into()));
                r.headers.push(("Set-Cookie", puente::login_cookie(&ctx.token)));
                r
            }
            Action::Ctl { req, wait } => puente::ctl_response(call(&ctx.socket, &req, wait)),
            Action::Fail { status, msg } if req.path.starts_with("/api/") => puente::error_json(status, &msg),
            Action::Fail { status, msg } => Response::html(status, &fail_page(&msg)),
        }
    }

    fn fail_page(msg: &str) -> String {
        let msg = msg.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><meta name=color-scheme content=\"light dark\">\
             <title>Óxido móvil</title><p style=\"font:1.1rem sans-serif;margin:2rem\">{msg}</p>"
        )
    }

    /// Manda `req` en una línea JSON a la Óxido que escucha en `socket` y lee su respuesta en otra.
    pub fn call(socket: &Path, req: &Value, wait: Duration) -> Result<Value, CallError> {
        let mut s = UnixStream::connect(socket).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => CallError::NotRunning,
            _ => CallError::Io(e.to_string()),
        })?;
        let fail = |e: io::Error| match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => CallError::NoAnswer,
            _ => CallError::Io(e.to_string()),
        };
        s.set_read_timeout(Some(wait)).map_err(fail)?;
        s.set_write_timeout(Some(Duration::from_secs(2))).map_err(fail)?;
        s.write_all(format!("{req}\n").as_bytes()).map_err(fail)?;
        let mut line = String::new();
        io::BufReader::new(s.take(MAX_REPLY)).read_line(&mut line).map_err(fail)?;
        if line.is_empty() {
            return Err(CallError::Io("Óxido cerró la conexión sin contestar".into()));
        }
        serde_json::from_str(line.trim_end()).map_err(|e| CallError::Io(format!("respuesta que no es JSON: {e}")))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::sync::Mutex;

        fn temp(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("oxido-movil-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        #[test]
        fn crea_el_token_una_vez_con_permisos_0600() {
            let dir = temp("token");
            let path = dir.join("oxido/movil.token");
            let a = load_or_create_token(&path).unwrap();
            assert!(is_token(&a));
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(load_or_create_token(&path).unwrap(), a);
            assert_ne!(load_or_create_token(&dir.join("otro")).unwrap(), a);
            std::fs::write(&path, "corto").unwrap();
            assert!(load_or_create_token(&path).is_err());
            let _ = std::fs::remove_dir_all(dir);
        }

        /// API local falsa: contesta como Óxido y guarda cada petición que recibe.
        fn fake_oxido(socket: &Path) -> Arc<Mutex<Vec<Value>>> {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let listener = UnixListener::bind(socket).unwrap();
            let log = seen.clone();
            std::thread::spawn(move || {
                for s in listener.incoming().flatten() {
                    let mut line = String::new();
                    io::BufReader::new(&s).read_line(&mut line).unwrap();
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let reply = match req["op"].as_str() {
                        Some("sesiones") => json!({"ok": true, "datos": [{"id": "s1", "titulo": "Arreglar", "estado": "tu-turno"}]}),
                        Some("conversacion") => json!({"ok": true, "datos": {"items": [{"tipo": "usuario", "texto": "hola", "at_ms": 1}], "total": 4}}),
                        Some("enviar") => json!({"ok": true, "datos": {"modo": "auto"}}),
                        _ => json!({"ok": false, "error": "operación desconocida"}),
                    };
                    log.lock().unwrap().push(req);
                    (&s).write_all(format!("{reply}\n").as_bytes()).unwrap();
                }
            });
            seen
        }

        fn http(addr: std::net::SocketAddr, raw: &str) -> (u16, String) {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            (out[9..12].parse().unwrap(), out)
        }

        fn start(socket: PathBuf, token: &str) -> std::net::SocketAddr {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let ctx = Arc::new(Ctx { token: token.into(), socket });
            std::thread::spawn(move || serve(listener, ctx));
            addr
        }

        #[test]
        fn de_extremo_a_extremo_con_una_api_local_falsa() {
            let dir = temp("e2e");
            let socket = dir.join("oxido-ctl.sock");
            let seen = fake_oxido(&socket);
            let token = "ab".repeat(32);
            let addr = start(socket, &token);
            let auth = format!("Authorization: Bearer {token}\r\n");

            let (status, _) = http(addr, "GET /api/sesiones HTTP/1.1\r\n\r\n");
            assert_eq!(status, 401);

            let (status, body) = http(addr, &format!("GET /api/sesiones HTTP/1.1\r\n{auth}\r\n"));
            assert_eq!(status, 200);
            let datos: Value = serde_json::from_str(body.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(datos, json!({"ok": true, "datos": [{"id": "s1", "titulo": "Arreglar", "estado": "tu-turno"}]}));

            let (status, login) = http(addr, &format!("GET /?t={token} HTTP/1.1\r\n\r\n"));
            assert_eq!(status, 303);
            assert!(login.contains("Location: /\r\n"));
            let cookie = login.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap();
            assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
            let cookie = cookie.split(';').next().unwrap();

            let (status, page) = http(addr, &format!("GET / HTTP/1.1\r\nCookie: {cookie}\r\n\r\n"));
            assert_eq!(status, 200);
            assert!(page.contains("text/html") && page.contains("/api/conversacion"));

            let (status, body) = http(addr, &format!("GET /api/conversacion?sesion=s1&desde=3 HTTP/1.1\r\nCookie: {cookie}\r\n\r\n"));
            assert_eq!(status, 200);
            assert!(body.contains(r#""total":4"#), "{body}");

            let json = r#"{"sesion":"s1","texto":"sigue"}"#;
            let (status, body) = http(
                addr,
                &format!("POST /api/enviar HTTP/1.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{json}", json.len()),
            );
            assert_eq!(status, 200);
            assert!(body.contains(r#""modo":"auto""#), "{body}");

            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 3);
            assert_eq!(seen[0], json!({"v": 1, "op": "sesiones", "args": {}}));
            assert_eq!(seen[1], json!({"v": 1, "op": "conversacion", "args": {"sesion": "s1", "desde": 3}}));
            assert_eq!(seen[2], json!({"v": 1, "op": "enviar", "args": {"sesion": "s1", "texto": "sigue", "token": token}}));
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        fn sin_oxido_abierto_contesta_503() {
            let dir = temp("cerrado");
            let addr = start(dir.join("oxido-ctl.sock"), &"cd".repeat(32));
            let (status, body) = http(addr, &format!("GET /api/sesiones HTTP/1.1\r\nAuthorization: Bearer {}\r\n\r\n", "cd".repeat(32)));
            assert_eq!(status, 503);
            assert!(body.contains("no está abierto"), "{body}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
