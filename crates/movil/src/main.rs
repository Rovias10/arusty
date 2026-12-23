//! `arusty-movil`: página web para seguir y escribir a las sesiones de Arusty desde el móvil (por Tailscale o la red
//! local). Lo arranca Arusty (`crates/arusty/src/phone.rs`) con un canal heredado (`sistema::channel`): por él llega primero
//! el token de la URL y después va cada petición de `/api`, en el protocolo de la API local (`crates/arusty/src/ctl.rs`). Ese
//! canal es lo que da al móvil su autoridad; los secretos solo viven en memoria. El primer `/?t=` pide a Arusty la tarjeta
//! «¿Dar acceso al móvil?» (`login_movil`) y, solo si el usuario acepta, el navegador recibe los de la sesión
//! (`puente::Auth`). Lo que depende del sistema está en `sistema.rs`.

mod arte;
mod http;
mod puente;
mod sistema;

use http::Response;
use puente::{Action, CallError, Keys, Site};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};

const PAGE: &str = include_str!("pagina/pagina.html");
const STYLE: &str = include_str!("pagina/pagina.css");
/// Un solo guion para la página: el Markdown, los dibujos, el estado y lo demás, en ese orden.
const SCRIPT: &str = concat!(
    "\"use strict\";\n",
    include_str!("pagina/texto.js"),
    include_str!("pagina/dibujo.js"),
    include_str!("pagina/estado.js"),
    include_str!("pagina/pagina.js")
);
const ICON: &str = include_str!("pagina/icono.svg");
/// Conexiones HTTP atendidas a la vez, en total y de una misma IP; la siguiente recibe un 503.
const MAX_CONNECTIONS: usize = 16;
const MAX_PER_IP: usize = 10;
/// Conexiones de avisos (`/api/vivo`) a la vez: al abrir otra se corta la más antigua, que suele ser de antes de una
/// suspensión del móvil. `MAX_LIVE_THREADS` cuenta también las cortadas que aún no han salido.
const MAX_LIVE: usize = 3;
const MAX_LIVE_THREADS: usize = 10;
/// Mensajes enviados que se recuerdan para no repetirlos.
const MAX_SENT: usize = 32;
/// Lo que se espera una respuesta de Arusty; la más larga es la tarjeta de acceso, 120 s.
const ANSWER_TIME: Duration = Duration::from_secs(150);
/// Lo que puede tardar en llegar una petición entera, y en salir su respuesta.
const REQUEST_TIME: Duration = Duration::from_secs(10);
/// Cada cuánto sale un latido por una conexión de avisos sin nada nuevo: la página da por muerta la que calla 40 s.
const BEAT: Duration = Duration::from_secs(15);
/// Cada cuánto se mira si algo caducó (`Auth::expire`).
const SWEEP: Duration = Duration::from_secs(30);
const USAGE: &str = "Uso: arusty-movil [--escuchar <ip:puerto>] [--permitir-cualquier-red]\n\
    \n  Lo arranca Arusty (paleta → Puente del móvil), que le pasa su canal.\
    \n  --escuchar <ip:puerto>     dónde escuchar (por defecto 127.0.0.1:8765; con Tailscale, su IP 100.x)\
    \n  --permitir-cualquier-red   deja escuchar en IP que no son el PC ni Tailscale, también en redes privadas\
    \n                             (sin cifrar: cualquiera en esa red podría ver el token)";

struct Ctx {
    /// Bajo el `Mutex`, `route` y `Auth::begin` van juntos: dos `/?t=` a la vez no empiezan dos intentos.
    auth: Mutex<puente::Auth>,
    link: Link,
    /// Un solo cambio de token a la vez (`renew`).
    renewing: Mutex<()>,
    lives: Mutex<Lives>,
    /// Últimos envíos por su id: la respuesta, o `None` mientras Arusty contesta.
    sent: Mutex<VecDeque<(String, Option<Response>)>>,
}

/// Las conexiones de avisos abiertas, de la más antigua a la más nueva, y cuántos hilos las atienden.
#[derive(Default)]
struct Lives {
    /// Compartidas con su hilo y no duplicadas: `try_clone` falla en Windows, donde este proceso está cerrado y no puede
    /// abrirse a sí mismo.
    open: VecDeque<(u64, Arc<TcpStream>)>,
    next: u64,
    threads: usize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Segundos Unix. Cuenta también el tiempo que el PC pasa suspendido, que `Instant` no cuenta.
fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn main() {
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
    // Antes de leer el token: desde aquí ningún otro programa del usuario puede mirar dentro.
    if let Err(e) = sistema::harden() {
        exit(&format!("no se pudo cerrar el proceso a otros programas: {e}"));
    }
    let channel = sistema::channel().unwrap_or_else(|e| exit(&e));
    // Arusty cerró su extremo (se cerró o paró el puente): el puente sale, haya lo que haya abierto.
    let (token, link) = link(channel, || std::process::exit(0)).unwrap_or_else(|e| exit(&format!("no llegó el token de Arusty: {e}")));
    let addr = puente::listen_addr(&listen, any).unwrap_or_else(|e| exit(&e));
    if !puente::safe_ip(addr.ip()) {
        eprintln!("arusty-movil: {}", puente::UNSAFE_NETWORK);
    }
    let listener = sistema::bind(addr).unwrap_or_else(|e| exit(&format!("no se pudo escuchar en {addr}: {e}")));
    let addr = listener.local_addr().unwrap_or(addr);
    eprintln!("escucha en http://{addr}");
    let ctx = Arc::new(Ctx::new(token, Site::direct(&addr.to_string()), link));
    let c = ctx.clone();
    std::thread::spawn(move || {
        find_https(&c, &addr);
        loop {
            std::thread::sleep(SWEEP);
            lock(&c.auth).expire(now());
            renew(&c);
        }
    });
    serve(listener, ctx);
}

/// Si `tailscale serve` ya reenvía a este puente, atiende también su dirección HTTPS y se la dice a Arusty. Solo mira: la
/// configuración de Tailscale la cambia el usuario.
fn find_https(ctx: &Ctx, listen: &std::net::SocketAddr) {
    let Some(status) = sistema::tailscale_serve() else { return };
    match puente::served(&status, listen) {
        Ok(Some(host)) => {
            let site = Site::public(&host);
            lock(&ctx.auth).sites.push(site.clone());
            let _ = ctx.link.call(&puente::address_request(&site));
        }
        Ok(None) => {}
        Err(why) => eprintln!("arusty-movil: {why}"),
    }
}

fn exit(msg: &str) -> ! {
    eprintln!("arusty-movil: {msg}");
    std::process::exit(2);
}

impl Ctx {
    fn new(token: String, site: Site, link: Link) -> Ctx {
        Ctx { auth: Mutex::new(puente::Auth::new(token, site)), link, renewing: Mutex::new(()), lives: Mutex::default(), sent: Mutex::default() }
    }
}

/// Las peticiones que esperan respuesta, por su `id`; `None` cuando Arusty ya cerró.
type Waiting = Arc<Mutex<Option<HashMap<u64, mpsc::Sender<Value>>>>>;

/// El canal con Arusty. Cada petición lleva un `id` que vuelve en su respuesta: varias esperan a la vez sin estorbarse.
struct Link {
    write: Mutex<Box<dyn Write + Send>>,
    waiting: Waiting,
    next: AtomicU64,
}

/// Lee el token (la primera línea que manda Arusty) y arranca el hilo que reparte las respuestas. `on_eof` se llama cuando
/// Arusty cierra su extremo.
fn link((read, write): sistema::Channel, on_eof: impl FnOnce() + Send + 'static) -> io::Result<(String, Link)> {
    let mut lines = io::BufReader::new(read);
    let mut token = String::new();
    lines.read_line(&mut token)?;
    let token = token.trim().to_string();
    if !puente::is_token(&token) {
        return Err(io::Error::other("no es un token de 64 caracteres hexadecimales"));
    }
    let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
    let w = waiting.clone();
    std::thread::Builder::new().name("arusty".into()).spawn(move || {
        for line in lines.lines().map_while(Result::ok) {
            let Ok(mut reply) = serde_json::from_str::<Value>(&line) else { continue };
            let id = reply.as_object_mut().and_then(|r| r.remove("id")).and_then(|id| id.as_u64());
            let to = id.and_then(|id| lock(&w).as_mut()?.remove(&id));
            if let Some(tx) = to {
                let _ = tx.send(reply);
            }
        }
        // Sin quien conteste, las que esperan reciben `NotRunning` al soltarse su lado.
        *lock(&w) = None;
        on_eof();
    })?;
    Ok((token, Link { write: Mutex::new(write), waiting, next: AtomicU64::new(1) }))
}

impl Link {
    /// Manda `req` en una línea JSON y espera su respuesta.
    fn call(&self, req: &Value) -> Result<Value, CallError> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock(&self.waiting).as_mut().ok_or(CallError::NotRunning)?.insert(id, tx);
        let mut req = req.clone();
        req["id"] = id.into();
        lock(&self.write).write_all(format!("{req}\n").as_bytes()).map_err(|_| CallError::NotRunning)?;
        let reply = rx.recv_timeout(ANSWER_TIME);
        if let Some(w) = lock(&self.waiting).as_mut() {
            w.remove(&id);
        }
        reply.map_err(|e| if e == mpsc::RecvTimeoutError::Timeout { CallError::NoAnswer } else { CallError::NotRunning })
    }
}

/// Conexiones abiertas por IP.
type Open = Arc<Mutex<HashMap<IpAddr, usize>>>;

/// El sitio de una conexión en `Open`: lo deja libre al soltarse, también si su hilo cae.
struct Seat(Open, IpAddr);

impl Seat {
    fn take(open: &Open, ip: IpAddr) -> Option<Seat> {
        let mut o = lock(open);
        if o.values().sum::<usize>() >= MAX_CONNECTIONS || o.get(&ip).is_some_and(|n| *n >= MAX_PER_IP) {
            return None;
        }
        *o.entry(ip).or_default() += 1;
        Some(Seat(open.clone(), ip))
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut o = lock(&self.0);
        if let Some(n) = o.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                o.remove(&self.1);
            }
        }
    }
}

/// Atiende `listener`: un hilo por conexión, con los topes de `Seat`.
fn serve(listener: TcpListener, ctx: Arc<Ctx>) {
    let open = Open::default();
    for mut stream in listener.incoming().flatten() {
        let Ok(ip) = stream.peer_addr().map(|a| a.ip()) else { continue };
        let Some(seat) = Seat::take(&open, ip) else {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = http::write_response(&mut stream, &puente::error_json(503, "demasiadas conexiones a la vez"));
            continue;
        };
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            connection(stream, ip, seat, &ctx);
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

fn connection(mut stream: TcpStream, ip: IpAddr, seat: Seat, ctx: &Arc<Ctx>) {
    let _ = stream.set_write_timeout(Some(REQUEST_TIME));
    // Los avisos son pequeños y sueltos: sin esto, el sistema los retiene para juntarlos.
    let _ = stream.set_nodelay(true);
    let read = http::read_request(&mut Deadline { stream: &stream, until: Instant::now() + REQUEST_TIME });
    let (line, answer) = match read {
        Err(e) => ("-".to_string(), Answer::Whole(puente::error_json(e.status, e.msg))),
        // Solo método y ruta: la consulta puede llevar el token (`/?t=`).
        Ok(req) => (format!("{} {}", req.method, req.path), respond(&req, ip, ctx)),
    };
    match answer {
        Answer::Whole(r) => {
            eprintln!("{line} {}", r.status);
            let _ = http::write_response(&mut stream, &r);
        }
        Answer::Live(l, keys) => {
            // Dura lo que la página abierta: no ocupa el sitio de las peticiones cortas.
            drop(seat);
            eprintln!("{line} 200");
            live(stream, l, &keys, ctx);
        }
    }
}

enum Answer {
    Whole(Response),
    /// Avisos mientras la sesión de `Keys` siga viva (`live`).
    Live(puente::Live, Keys),
}

impl From<Response> for Answer {
    fn from(r: Response) -> Answer {
        Answer::Whole(r)
    }
}

/// Manda por `stream` lo que cambia en Arusty hasta que la página se va, la sesión acaba u otra conexión ocupa su sitio. Una
/// página que no lee llena el búfer y su escritura caduca a los `REQUEST_TIME`.
fn live(stream: TcpStream, mut l: puente::Live, keys: &Keys, ctx: &Ctx) {
    let stream = Arc::new(stream);
    let mut out = &*stream;
    let id = {
        let mut lives = lock(&ctx.lives);
        if lives.threads >= MAX_LIVE_THREADS {
            drop(lives);
            let _ = http::write_response(&mut out, &puente::error_json(503, "demasiadas conexiones a la vez"));
            return;
        }
        lives.threads += 1;
        lives.next += 1;
        let id = lives.next;
        lives.open.push_back((id, stream.clone()));
        while lives.open.len() > MAX_LIVE {
            if let Some((_, old)) = lives.open.pop_front() {
                let _ = old.shutdown(Shutdown::Both);
            }
        }
        id
    };
    let mut run = || -> io::Result<()> {
        http::write_stream_head(&mut out)?;
        http::write_event(&mut out, "", None)?;
        let mut last = Instant::now();
        loop {
            if left(&stream) {
                return Ok(());
            }
            if !lock(&ctx.auth).alive(keys, now()) {
                return http::write_event(&mut out, "fin", Some(&serde_json::json!({})));
            }
            let reply = ctx.link.call(&l.request()).map_err(|_| io::Error::other("Arusty no contesta"))?;
            // Quien cerró la sesión mientras tanto ya no recibe lo que llegó.
            if !lock(&ctx.auth).alive(keys, now()) {
                continue;
            }
            let error = reply["error"].as_str().unwrap_or_default();
            match reply.get("datos") {
                Some(d) if l.advance(d) => http::write_event(&mut out, "", Some(d))?,
                Some(_) if last.elapsed() < BEAT => continue,
                Some(_) => http::write_event(&mut out, "", None)?,
                None if error.starts_with(puente::NO_SESSION) && l.forget_session() => http::write_event(&mut out, "sin-sesion", Some(&serde_json::json!({ "error": error })))?,
                None => return Err(io::Error::other("Arusty no contesta a los avisos")),
            }
            last = Instant::now();
        }
    };
    let _ = run();
    let mut lives = lock(&ctx.lives);
    lives.threads -= 1;
    lives.open.retain(|(n, _)| *n != id);
}

/// Si la página ya cerró su lado. Tras la petición no manda nada más: aquí solo puede llegar el cierre.
fn left(stream: &TcpStream) -> bool {
    let _ = stream.set_nonblocking(true);
    let open = matches!(stream.peek(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
    let _ = stream.set_nonblocking(false);
    !open
}

fn respond(req: &http::Request, ip: IpAddr, ctx: &Arc<Ctx>) -> Answer {
    let mut auth = lock(&ctx.auth);
    let site = match puente::site_of(req, &auth.sites) {
        Ok(s) => s,
        Err(a) => return refuse(req, a).into(),
    };
    let r = match puente::route(req, &site, &mut auth, ip, now()) {
        Action::Page => Response::html(200, PAGE),
        Action::Style => Response::text(200, "text/css; charset=utf-8", STYLE),
        Action::Script => Response::text(200, "text/javascript; charset=utf-8", SCRIPT),
        Action::Icon => Response::text(200, SVG, ICON),
        Action::Box([form, border, fill]) => match arte::svg(&form, &border, &fill) {
            Some(s) => Response::text(200, SVG, &s),
            None => note(404, "no existe"),
        },
        Action::Login => {
            let Ok(attempt) = sistema::secret() else { return note(500, "no se pudo crear el intento de acceso").into() };
            auth.begin(attempt.clone(), now());
            drop(auth);
            ask_arusty(ctx.clone(), attempt.clone(), puente::login_request(&puente::visitor(req, &site, ip), req.header("user-agent").unwrap_or("")));
            see_other(&format!("/login/estado?i={attempt}"))
        }
        Action::LoginStatus(attempt) => match auth.status(&attempt, now()) {
            puente::LoginStatus::Waiting => Response::html(
                200,
                &small_page("<meta http-equiv=refresh content=2>", "Acepta el acceso en el PC: Arusty enseña la tarjeta «¿Dar acceso al móvil?». Esta página sigue sola."),
            ),
            puente::LoginStatus::Accepted(keys) => {
                // La clave va en el fragmento, que el navegador no manda a ningún servidor: la página la guarda y lo borra.
                let mut r = see_other(&format!("/#clave={}", keys.page));
                r.headers.push(("Set-Cookie", site.login_cookie(&keys.cookie)));
                r
            }
            puente::LoginStatus::Rejected => note(403, puente::REJECTED),
            puente::LoginStatus::Unknown => note(401, puente::NO_TOKEN),
        },
        Action::Logout => {
            auth.close("cerrada");
            drop(auth);
            // Sus avisos se cortan ya, sin esperar a la siguiente vuelta.
            for (_, s) in lock(&ctx.lives).open.drain(..) {
                let _ = s.shutdown(Shutdown::Both);
            }
            let c = ctx.clone();
            std::thread::spawn(move || renew(&c));
            let mut r = Response::json(200, &serde_json::json!({"ok": true, "datos": null}));
            r.headers.push(("Set-Cookie", site.logout_cookie()));
            r
        }
        Action::Ctl(call) => {
            drop(auth);
            puente::ctl_response(ctx.link.call(&call))
        }
        Action::Send { id, call } => {
            drop(auth);
            send_once(ctx, id, &call)
        }
        Action::Live(l) => {
            return match auth.keys() {
                Some(keys) => Answer::Live(l, keys),
                None => puente::error_json(401, puente::NO_TOKEN).into(),
            };
        }
        a @ Action::Fail { .. } => refuse(req, a),
    };
    r.into()
}

/// Envía un mensaje una sola vez por `id`: si el móvil no recibió la respuesta y lo repite, recibe la misma sin que Arusty lo
/// envíe de nuevo. Uno que Arusty rechazó no cuenta: no llegó a la sesión. Uno sin respuesta sí: pudo llegar.
fn send_once(ctx: &Ctx, id: String, call: &Value) -> Response {
    {
        let mut sent = lock(&ctx.sent);
        if let Some((_, r)) = sent.iter().find(|(i, _)| *i == id) {
            return r.clone().unwrap_or_else(|| puente::error_json(409, "ese mensaje ya se está enviando"));
        }
        if sent.len() >= MAX_SENT {
            sent.pop_front();
        }
        sent.push_back((id.clone(), None));
    }
    let r = puente::ctl_response(ctx.link.call(call));
    let mut sent = lock(&ctx.sent);
    if r.status == 200 {
        if let Some(e) = sent.iter_mut().find(|(i, _)| *i == id) {
            e.1 = Some(r.clone());
        }
    } else if r.status != 504 {
        sent.retain(|(i, _)| *i != id);
    }
    r
}

/// Un `Action::Fail` en JSON para la API y en una página para lo demás.
fn refuse(req: &http::Request, a: Action) -> Response {
    let Action::Fail { status, msg } = a else { return note(500, "no se pudo atender la petición") };
    if req.path.starts_with("/api/") { puente::error_json(status, &msg) } else { note(status, &msg) }
}

/// Pregunta a Arusty por el login del intento `attempt` en un hilo (la tarjeta espera hasta 120 s) y apunta la respuesta en
/// `ctx.auth`: los secretos de la sesión solo se crean si el usuario acepta.
fn ask_arusty(ctx: Arc<Ctx>, attempt: String, req: Value) {
    let (c, a) = (ctx.clone(), attempt.clone());
    let asked = std::thread::Builder::new().name("login".into()).spawn(move || {
        let accepted = c.link.call(&req).is_ok_and(|v| v.get("ok").and_then(Value::as_bool) == Some(true));
        let keys = if accepted { sistema::secret().and_then(|cookie| Ok(Keys { cookie, page: sistema::secret()? })).ok() } else { None };
        lock(&c.auth).resolve(&a, keys, now());
        renew(&c);
    });
    if asked.is_err() {
        lock(&ctx.auth).resolve(&attempt, None, now());
    }
}

/// Si el token está gastado y no hay nadie dentro (`Auth::spent`), pide otro a Arusty, que lo enseña en su tarjeta. Si falla, lo
/// vuelve a intentar el hilo de `SWEEP`.
fn renew(ctx: &Ctx) {
    let _one = lock(&ctx.renewing);
    let why = {
        let auth = lock(&ctx.auth);
        if !auth.spent() {
            return;
        }
        auth.ended
    };
    let Ok(reply) = ctx.link.call(&puente::end_request(why)) else { return };
    if let Some(t) = reply["datos"]["token"].as_str().filter(|t| puente::is_token(t)) {
        lock(&ctx.auth).renew(t.to_string());
    }
}

const SVG: &str = "image/svg+xml";

fn see_other(to: &str) -> Response {
    let mut r = Response::html(303, "");
    r.headers.push(("Location", to.into()));
    r
}

fn note(status: u16, msg: &str) -> Response {
    Response::html(status, &small_page("", msg))
}

/// Página con una sola frase, sin JavaScript: la espera del acceso y los errores.
fn small_page(head: &str, msg: &str) -> String {
    let msg = msg.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        "<!doctype html><html lang=es><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><meta name=color-scheme content=\"light dark\">\
         {head}<title>Arusty</title><link rel=icon href=/icono.svg><link rel=stylesheet href=/app.css><body class=recado><img src=/icono.svg alt=\"\" width=80 height=80><p>{msg}</p>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::SocketAddr;

    const TOKEN: &str = "ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01";
    const TOKEN2: &str = "cd23cd23cd23cd23cd23cd23cd23cd23cd23cd23cd23cd23cd23cd23cd23cd23";

    /// Los dos extremos de un canal que hace de el de Arusty: vale en los dos sistemas.
    fn pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    fn channel(s: TcpStream) -> sistema::Channel {
        (Box::new(s.try_clone().unwrap()), Box::new(s))
    }

    /// Lo que el Arusty falso ha recibido, sin su `id`, y las peticiones `cambios` que siguen esperando (`Fake::news`).
    #[derive(Clone)]
    struct Fake {
        seen: Arc<Mutex<Vec<Value>>>,
        held: Arc<Mutex<Vec<u64>>>,
        out: Arc<Mutex<TcpStream>>,
    }

    impl Fake {
        /// Manda el token y contesta cada petición. `login_movil` lo acepta si `accept`; a `cambios` contesta la primera vez
        /// (`lista` 0) y después la deja esperando.
        fn start(stream: TcpStream, accept: bool) -> Fake {
            let fake = Fake { seen: Arc::default(), held: Arc::default(), out: Arc::new(Mutex::new(stream.try_clone().unwrap())) };
            let f = fake.clone();
            std::thread::spawn(move || {
                lock(&f.out).write_all(format!("{TOKEN}\n").as_bytes()).unwrap();
                for line in io::BufReader::new(stream).lines() {
                    let mut req: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    let id = req.as_object_mut().unwrap().remove("id").unwrap().as_u64().unwrap();
                    let reply = match req["op"].as_str() {
                        Some("cambios") if req["args"]["lista"] == 0 => json!({"ok": true, "datos": {"lista": 1, "sesiones": [{"id": "s1"}]}}),
                        Some("cambios") if req["args"]["sesion"] == "borrada" => json!({"ok": false, "error": "no hay ninguna sesión «borrada»"}),
                        Some("cambios") if req["args"]["sesion"] == "ocupada" => json!({"ok": false, "error": "Arusty no contestó a tiempo"}),
                        Some("cambios") => {
                            lock(&f.held).push(id);
                            lock(&f.seen).push(req);
                            continue;
                        }
                        Some("anteriores") => json!({"ok": true, "datos": {"mensajes": [], "mas": false}}),
                        Some("enviar") if req["args"]["texto"] == "mal" => json!({"ok": false, "error": "la sesión no tiene panel"}),
                        Some("enviar") => json!({"ok": true, "datos": {"modo": "auto"}}),
                        Some("login_movil") if accept => json!({"ok": true, "datos": {"aceptado": true}}),
                        Some("login_movil") => json!({"ok": false, "error": "rechazado por el usuario"}),
                        Some("fin_movil") => json!({"ok": true, "datos": {"token": TOKEN2}}),
                        _ => json!({"ok": false, "error": "operación desconocida"}),
                    };
                    lock(&f.seen).push(req);
                    f.answer(id, reply);
                }
            });
            fake
        }

        fn answer(&self, id: u64, mut reply: Value) {
            reply["id"] = id.into();
            let _ = lock(&self.out).write_all(format!("{reply}\n").as_bytes());
        }

        /// Contesta con `data` a las peticiones `cambios` que esperan, cuando haya `n`.
        fn news(&self, n: usize, data: Value) {
            assert!(until(|| lock(&self.held).len() == n), "esperan {}", lock(&self.held).len());
            for id in std::mem::take(&mut *lock(&self.held)) {
                self.answer(id, json!({"ok": true, "datos": data}));
            }
        }

        fn count(&self, op: &str) -> usize {
            lock(&self.seen).iter().filter(|r| r["op"] == op).count()
        }
    }

    /// Un puente en 127.0.0.1 con un Arusty falso detrás.
    fn start(accept: bool) -> (SocketAddr, Fake) {
        let (puente, arusty) = pair();
        let fake = Fake::start(arusty, accept);
        let (token, link) = link(channel(puente), || {}).unwrap();
        assert_eq!(token, TOKEN);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ctx = Ctx::new(token, Site::direct(&addr.to_string()), link);
        std::thread::spawn(move || serve(listener, Arc::new(ctx)));
        (addr, fake)
    }

    /// Una conexión de avisos: lo que va llegando, por líneas `data:` y `event:`.
    struct Events(io::BufReader<TcpStream>);

    impl Events {
        fn open(addr: SocketAddr, auth: &str, query: &str) -> Events {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s.write_all(format!("GET /api/vivo{query} HTTP/1.1\r\nHost: {addr}\r\n{auth}\r\n").as_bytes()).unwrap();
            Events(io::BufReader::new(s))
        }

        /// La siguiente línea que empieza por `data: ` o `event: `; `None` si el puente cerró.
        fn next(&mut self) -> Option<String> {
            loop {
                let mut line = String::new();
                match self.0.read_line(&mut line) {
                    Ok(0) => return None,
                    Ok(_) if line.starts_with("data: ") || line.starts_with("event: ") || line.starts_with("HTTP/1.1 5") => return Some(line.trim().to_string()),
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return None,
                    Err(e) => panic!("{e}"),
                }
            }
        }
    }

    /// Manda `raw` con `Host: <addr>` tras la línea de petición, como un navegador.
    fn http(addr: SocketAddr, raw: &str) -> (u16, String) {
        let (line, rest) = raw.split_once("\r\n").unwrap();
        send(addr, &format!("{line}\r\nHost: {addr}\r\n{rest}"))
    }

    fn send(addr: SocketAddr, raw: &str) -> (u16, String) {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        (out[9..12].parse().unwrap(), out)
    }

    fn post(addr: SocketAddr, auth: &str, path: &str, json: &str) -> (u16, String) {
        http(addr, &format!("POST {path} HTTP/1.1\r\n{auth}Origin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{json}", json.len()))
    }

    /// Abre `/?t=` y sigue la página de espera hasta que Arusty contesta: `Some` con las cabeceras de la sesión si aceptó.
    /// Mientras espera, ni la página ni la redirección llevan secretos.
    fn login(addr: SocketAddr, agent: &str) -> Option<String> {
        let (status, login) = http(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\nUser-Agent: {agent}\r\n\r\n"));
        assert_eq!(status, 303, "{login}");
        assert!(!login.contains("Set-Cookie"), "{login}");
        let wait = login.lines().find_map(|l| l.strip_prefix("Location: ")).unwrap().to_string();
        let id = wait.strip_prefix("/login/estado?i=").unwrap();
        assert!(puente::is_token(id) && id != TOKEN, "{wait}");
        for _ in 0..100 {
            let (status, page) = http(addr, &format!("GET {wait} HTTP/1.1\r\n\r\n"));
            match status {
                200 => {
                    assert!(page.contains("Acepta el acceso en el PC") && !page.contains("Set-Cookie"), "{page}");
                    std::thread::sleep(Duration::from_millis(20));
                }
                303 => {
                    let key = page.lines().find_map(|l| l.strip_prefix("Location: /#clave=")).unwrap();
                    let cookie = page.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap();
                    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
                    let cookie = cookie.split(';').next().unwrap();
                    let secret = cookie.strip_prefix("arusty_movil=").unwrap();
                    assert!([secret, key].iter().all(|s| puente::is_token(s) && *s != TOKEN) && secret != key, "secretos nuevos: {secret} {key}");
                    return Some(format!("Cookie: {cookie}\r\nX-Arusty-Clave: {key}\r\n"));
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

    /// Espera hasta 5 s a que `f` se cumpla.
    fn until(f: impl Fn() -> bool) -> bool {
        (0..250).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            f()
        })
    }

    #[test]
    fn el_acceso_y_cada_peticion_por_el_canal() {
        let (addr, fake) = start(true);
        // Otro `Host` (una web que apunta su dominio a 127.0.0.1) no llega ni al login.
        let (status, _) = send(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\nHost: malo.example:{}\r\n\r\n", addr.port()));
        assert_eq!(status, 421);
        let (status, _) = http(addr, &format!("GET /api/anteriores?sesion=s1&antes=3 HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"));
        assert_eq!(status, 401, "el token de la URL solo vale para el login");

        let auth = login(addr, "curl/8.11 \u{1b}[31m").expect("aceptado");
        // El enlace vale una vez: el segundo intento (quien copió la URL) no entra.
        let (status, again) = http(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\n\r\n"));
        assert_eq!(status, 401);
        assert!(again.contains("ya se usó") && !again.contains("Set-Cookie"), "{again}");

        for (path, kind) in [("/", "text/html"), ("/app.js", "text/javascript"), ("/app.css", "text/css")] {
            let (status, page) = http(addr, &format!("GET {path} HTTP/1.1\r\n{auth}\r\n"));
            assert!(status == 200 && page.contains(kind) && page.contains("Content-Security-Policy: "), "{path}");
        }

        // Varias a la vez: cada una recibe su respuesta.
        let hilos: Vec<_> = (0..8)
            .map(|_| {
                let auth = auth.clone();
                std::thread::spawn(move || http(addr, &format!("GET /api/anteriores?sesion=s1&antes=3 HTTP/1.1\r\n{auth}\r\n")))
            })
            .collect();
        for h in hilos {
            let (status, body) = h.join().unwrap();
            assert_eq!(status, 200);
            assert!(body.contains(r#""mas":false"#) && !body.contains(r#""id":"#), "{body}");
        }
        let (status, body) = post(addr, &auth, "/api/enviar", r#"{"sesion":"s1","texto":"sigue","envio":"e1"}"#);
        assert_eq!(status, 200);
        assert!(body.contains(r#""modo":"auto""#), "{body}");

        let seen = lock(&fake.seen);
        assert_eq!(seen.len(), 10);
        assert_eq!(seen[0], json!({"v": 1, "op": "login_movil", "args": {"ip": "127.0.0.1", "agente": "curl/8.11 [31m"}}));
        assert_eq!(seen[9], json!({"v": 1, "op": "enviar", "args": {"sesion": "s1", "texto": "sigue"}}), "sin token: la autoridad es el canal");
    }

    /// Los avisos llegan en cuanto Arusty contesta, y mientras espera, las demás peticiones siguen por el mismo canal.
    #[test]
    fn los_avisos_llegan_sin_parar_lo_demas() {
        let (addr, fake) = start(true);
        let auth = login(addr, "Mozilla/5.0").unwrap();
        // Sin nada nuevo que contar, algo llega al conectar: la página quita el aviso de «Sin conexión» con el primer byte.
        let mut quiet = Events::open(addr, &auth, "?lista=1");
        assert!((0..20).any(|_| { let mut l = String::new(); quiet.0.read_line(&mut l).unwrap(); l == ":\n" }));
        assert!(until(|| lock(&fake.held).len() == 1));
        drop(quiet);
        fake.news(1, json!({"lista": 1}));

        let mut ev = Events::open(addr, &auth, "?sesion=s1&rev=4");
        assert_eq!(ev.next().unwrap(), r#"data: {"lista":1,"sesiones":[{"id":"s1"}]}"#);
        assert!(until(|| fake.count("cambios") == 3));
        assert_eq!(post(addr, &auth, "/api/enviar", r#"{"sesion":"s1","texto":"a","envio":"1"}"#).0, 200);
        fake.news(1, json!({"lista": 1, "conversacion": {"rev": 9, "mensajes": []}}));
        assert_eq!(ev.next().unwrap(), r#"data: {"conversacion":{"mensajes":[],"rev":9},"lista":1}"#);
        // La siguiente petición lleva lo último que se mandó: nada llega dos veces.
        assert!(until(|| fake.count("cambios") == 4));
        assert_eq!(lock(&fake.seen).last().unwrap()["args"], json!({"lista": 1, "sesion": "s1", "rev": 9, "espera_ms": puente::LIVE_WAIT_MS}));

        // Una sesión que ya no está: se dice y la lista sigue.
        let mut ev = Events::open(addr, &auth, "?lista=1&sesion=borrada");
        assert_eq!(ev.next().unwrap(), "event: sin-sesion");
        assert!(ev.next().unwrap().contains("no hay ninguna sesión"));
        fake.news(2, json!({"lista": 2, "sesiones": []}));
        assert_eq!(ev.next().unwrap(), r#"data: {"lista":2,"sesiones":[]}"#);
        assert_eq!(http(addr, "GET /api/vivo HTTP/1.1\r\n\r\n").0, 401);
    }

    /// Conexiones que nadie lee (un móvil suspendido): la más antigua se corta al abrir otra, sus hilos tienen tope y las
    /// peticiones cortas siguen entrando.
    #[test]
    fn las_conexiones_de_avisos_colgadas_no_agotan_el_puente() {
        let (addr, fake) = start(true);
        let auth = login(addr, "Mozilla/5.0").unwrap();
        let mut open: Vec<Events> = (0..MAX_LIVE + 1).map(|n| {
            let ev = Events::open(addr, &auth, "?lista=1");
            assert!(until(|| fake.count("cambios") == n + 1));
            ev
        }).collect();
        assert_eq!(open[0].next(), None, "la más antigua se corta");
        for n in open.len()..MAX_LIVE_THREADS {
            open.push(Events::open(addr, &auth, "?lista=1"));
            assert!(until(|| fake.count("cambios") == n + 1));
        }
        assert!(Events::open(addr, &auth, "?lista=1").next().unwrap().starts_with("HTTP/1.1 503"));
        for _ in 0..MAX_CONNECTIONS * 2 {
            assert_eq!(http(addr, &format!("GET /api/anteriores?sesion=s1&antes=3 HTTP/1.1\r\n{auth}\r\n")).0, 200);
        }
        // Al contestar Arusty, los hilos de las cortadas salen y vuelve a haber sitio.
        fake.news(MAX_LIVE_THREADS, json!({"lista": 2, "sesiones": []}));
        assert!(until(|| lock(&fake.held).len() == MAX_LIVE));
        assert!(until(|| Events::open(addr, &auth, "?lista=0").next().is_some_and(|l| l.starts_with("data: "))));
    }

    /// Entrar y salir deprisa de varias conversaciones abre y deja una conexión cada vez: las dejadas no ocupan sitio.
    #[test]
    fn una_conexion_de_avisos_dejada_suelta_su_hilo_sin_esperar_novedades() {
        let (addr, fake) = start(true);
        let auth = login(addr, "Mozilla/5.0").unwrap();
        for n in 0..MAX_LIVE_THREADS {
            // Lee lo que hay y se va, como un navegador: el cierre llega sin error.
            let mut ev = Events::open(addr, &auth, "?lista=1");
            while { let mut l = String::new(); ev.0.read_line(&mut l).unwrap(); l != ":\n" } {}
            ev.0.read_line(&mut String::new()).unwrap();
            assert!(until(|| fake.count("cambios") == n + 1));
        }
        // Arusty contesta que no hay nada nuevo: lo hace a los `LIVE_WAIT_MS`.
        fake.news(MAX_LIVE_THREADS, json!({"lista": 1}));
        assert_eq!(Events::open(addr, &auth, "?lista=0").next().unwrap(), r#"data: {"lista":1,"sesiones":[{"id":"s1"}]}"#);
        assert!(until(|| lock(&fake.held).len() == 1));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(lock(&fake.held).len(), 1, "solo pide novedades la que sigue abierta");
    }

    /// Un fallo de Arusty que no es «no hay ninguna sesión» corta la conexión, y la página vuelve a intentarlo con su sesión.
    #[test]
    fn un_fallo_pasajero_no_da_la_sesion_por_perdida() {
        let (addr, _) = start(true);
        let auth = login(addr, "Mozilla/5.0").unwrap();
        assert_eq!(Events::open(addr, &auth, "?lista=1&sesion=ocupada").next(), None);
    }

    #[test]
    fn un_mensaje_repetido_se_envia_una_vez() {
        let (addr, fake) = start(true);
        let auth = login(addr, "Mozilla/5.0").unwrap();
        let body = r#"{"sesion":"s1","texto":"sigue","envio":"abc"}"#;
        let one = |b: &str| post(addr, &auth, "/api/enviar", b);
        assert_eq!(one(body), one(body), "el reintento recibe la misma respuesta");
        assert_eq!(fake.count("enviar"), 1);
        assert_eq!(one(&body.replace("abc", "abd")).0, 200);
        assert_eq!(fake.count("enviar"), 2, "otro envío con el mismo texto sí va");
        // Uno que Arusty rechazó se puede reintentar.
        let bad = r#"{"sesion":"s1","texto":"mal","envio":"x"}"#;
        assert_eq!((one(bad).0, one(bad).0), (400, 400));
        assert_eq!(fake.count("enviar"), 4);
    }

    /// La página no lleva nada en línea: con la CSP de `http::SECURITY` no se ejecutaría.
    #[test]
    fn la_pagina_no_lleva_codigo_ni_estilo_en_linea() {
        for (name, html) in [("página", PAGE.to_string()), ("recado", small_page("", "x"))] {
            let html = html.to_lowercase();
            assert!(!html.contains("<style") && !html.contains(" style=") && !html.contains("javascript:"), "{name}");
            assert!(html.matches("<script").count() == html.matches("<script src=\"/app.js\"").count(), "{name}");
            assert!(!html.contains(" onclick") && !html.contains("http://") && !html.contains("https://"), "{name}");
        }
        assert!(small_page("", "<b>&").contains("&lt;b&gt;&amp;"));
    }

    #[test]
    fn rechazado_en_arusty_no_hay_acceso_y_arusty_da_otro_token() {
        let (addr, fake) = start(false);
        assert_eq!(login(addr, "Mozilla/5.0"), None);
        assert!(until(|| fake.count("fin_movil") == 1), "pide otro token");
        assert_eq!(lock(&fake.seen)[1], json!({"v": 1, "op": "fin_movil", "args": {"motivo": "rechazada"}}));
        assert!(until(|| http(addr, &format!("GET /?t={TOKEN2} HTTP/1.1\r\n\r\n")).0 == 303), "el nuevo vale");
        assert_eq!(http(addr, &format!("GET /?t={TOKEN} HTTP/1.1\r\n\r\n")).0, 401);
    }

    #[test]
    fn cerrar_la_sesion_desde_el_movil_la_corta_y_pide_otro_token() {
        let (addr, fake) = start(true);
        let auth = login(addr, "Mozilla/5.0").unwrap();
        let mut ev = Events::open(addr, &auth, "?lista=1");
        assert!(until(|| fake.count("cambios") == 1));
        // Desde otra web no se cierra.
        assert_eq!(http(addr, &format!("POST /api/salir HTTP/1.1\r\n{auth}Origin: http://malo.example\r\n\r\n")).0, 403);
        let (status, out) = post(addr, &auth, "/api/salir", "{}");
        assert!(status == 200 && out.contains("Set-Cookie: arusty_movil=; ") && out.contains("Max-Age=0"), "{out}");
        assert_eq!(http(addr, &format!("GET /api/anteriores?sesion=s1&antes=3 HTTP/1.1\r\n{auth}\r\n")).0, 401);
        assert_eq!(ev.next(), None, "los avisos se cortan ya");
        assert!(until(|| lock(&fake.seen).iter().any(|r| *r == json!({"v": 1, "op": "fin_movil", "args": {"motivo": "cerrada"}}))));
        assert!(until(|| http(addr, &format!("GET /?t={TOKEN2} HTTP/1.1\r\n\r\n")).0 == 303));
    }

    #[test]
    fn sale_al_leer_eof() {
        let (puente, arusty) = pair();
        (&arusty).write_all(format!("{TOKEN}\n").as_bytes()).unwrap();
        let (tx, rx) = mpsc::channel();
        let (_, link) = link(channel(puente), move || tx.send(()).unwrap()).unwrap();
        drop(arusty);
        rx.recv_timeout(Duration::from_secs(5)).expect("Arusty cerró: el puente sale");
        assert_eq!(link.call(&json!({"v": 1, "op": "sesiones", "args": {}})), Err(CallError::NotRunning));
    }

    #[test]
    fn un_token_malo_en_el_canal_no_arranca() {
        let (puente, arusty) = pair();
        (&arusty).write_all(b"corto\n").unwrap();
        assert!(link(channel(puente), || {}).is_err());
    }

    /// Las conexiones calladas de una IP no ocupan todos los sitios.
    #[test]
    fn una_ip_no_ocupa_todos_los_sitios() {
        let open = Open::default();
        let (a, b): (IpAddr, IpAddr) = ("100.64.0.1".parse().unwrap(), "100.64.0.2".parse().unwrap());
        let held: Vec<_> = std::iter::from_fn(|| Seat::take(&open, a)).collect();
        assert_eq!(held.len(), MAX_PER_IP);
        let other: Vec<_> = std::iter::from_fn(|| Seat::take(&open, b)).collect();
        assert_eq!(other.len(), MAX_CONNECTIONS - MAX_PER_IP);
        drop(held);
        assert!(Seat::take(&open, a).is_some());
        drop(other);
        assert!(lock(&open).is_empty());
    }
}
