//! Servidores web que el Lienzo propone: los puertos de la sesión (los abre un proceso suyo, o uno que corre en su carpeta) que
//! contestan con una página. A los demás no se les pregunta nada: un `GET /` puede gastar el único intento de quien espera la
//! vuelta de un inicio de sesión, o ensuciar el registro de una base de datos. Un hilo los mira cada `EVERY` mientras hacen falta.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::plataforma::Listening;

const EVERY: Duration = Duration::from_secs(2);
/// Lo que se espera a un puerto. Un servidor local contesta en milisegundos; el primero de uno de desarrollo, en más.
const PATIENCE: Duration = Duration::from_millis(1500);
/// A uno que no contesta con una página se le pregunta otra vez, por si está arrancando: a los 2, 6, 14 y 30 segundos, y ya está.
const TRIES: u32 = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub port: u16,
    pub title: String,
    pub name: String,
    /// Lo ha arrancado la sesión, o corre en su carpeta.
    pub mine: bool,
}

/// Quién es la sesión: su carpeta y sus procesos.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub cwd: PathBuf,
    pub pids: Vec<u32>,
}

#[derive(Default)]
struct Shared {
    list: Vec<Server>,
    /// Todos los puertos que escuchan, de quien sean.
    ports: Vec<Listening>,
    session: Session,
    /// Ya se ha mirado una vez.
    looked: bool,
}

#[derive(Default)]
pub struct Servers {
    shared: Arc<Mutex<Shared>>,
    /// El hilo en marcha, si lo hay: sale cuando se pone a `false`.
    on: Option<Arc<AtomicBool>>,
}

impl Servers {
    /// Empieza o deja de mirar. `wake` avisa cuando cambia la lista.
    pub fn watch(&mut self, on: bool, session: &Session, wake: &Arc<dyn Fn() + Send + Sync>) {
        {
            let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if s.session != *session {
                s.session = session.clone();
            }
        }
        if !on {
            if let Some(f) = self.on.take() {
                f.store(false, Ordering::Relaxed);
            }
            return;
        }
        if self.on.is_some() {
            return;
        }
        let (flag, shared, wake) = (Arc::new(AtomicBool::new(true)), self.shared.clone(), wake.clone());
        self.on = Some(flag.clone());
        let _ = std::thread::Builder::new().name("arusty-lienzo-puertos".into()).spawn(move || {
            // Lo que contestó cada puerto: no se le vuelve a preguntar mientras sea del mismo proceso.
            let mut known = Known::new();
            while flag.load(Ordering::Relaxed) {
                let session = shared.lock().unwrap_or_else(|e| e.into_inner()).session.clone();
                let ports = crate::plataforma::listening();
                let list = look(&session, &ports, &mut known, Instant::now(), probe);
                let changed = {
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let changed = !s.looked || s.list != list || s.ports != ports;
                    (s.list, s.ports, s.looked) = (list, ports, true);
                    changed
                };
                if changed {
                    wake();
                }
                std::thread::sleep(EVERY);
            }
        });
    }

    /// Los servidores, los de la sesión delante; `None` mientras se miran por primera vez.
    pub fn list(&self) -> Option<Vec<Server>> {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.looked.then(|| s.list.clone())
    }

    /// La carpeta del servidor de `port`, si se sabe.
    pub fn cwd_of(&self, port: u16) -> Option<PathBuf> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).ports.iter().find(|s| s.port == port)?.cwd.clone()
    }

    /// Alguien escucha en `port`.
    pub fn is_up(&self, port: u16) -> bool {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).ports.iter().any(|s| s.port == port)
    }
}

impl Drop for Servers {
    fn drop(&mut self) {
        if let Some(f) = &self.on {
            f.store(false, Ordering::Relaxed);
        }
    }
}

/// Lo que contestó cada puerto de cada proceso, cuántas veces se le ha preguntado y cuándo toca otra vez.
type Known = HashMap<(u16, u32), (Option<String>, u32, Instant)>;

fn look(session: &Session, ports: &[Listening], known: &mut Known, now: Instant, probe: impl Fn(u16) -> Option<String>) -> Vec<Server> {
    known.retain(|k, _| ports.iter().any(|p| (p.port, p.pid) == *k));
    let me = std::process::id();
    let mut out: Vec<Server> = vec![];
    // Un navegador abierto para depurarlo también escucha y contesta: no es la web de nadie.
    let browser = |name: &str| ["chrome", "chromium", "msedge", "brave", "firefox"].iter().any(|b| name.starts_with(b));
    // El propio Claude (`pids`) también escucha, para su inicio de sesión: no es una web.
    for p in ports.iter().filter(|p| p.pid != me && !browser(&p.name) && !session.pids.contains(&p.pid)) {
        let mine = belongs(p, session, crate::plataforma::parent);
        // En Windows no se sabe de quién es ninguno (`pid` 0), y la lista ya es solo de puertos de desarrollo.
        if !mine && p.pid != 0 {
            continue;
        }
        let (title, tries, next) = known.entry((p.port, p.pid)).or_insert((None, 0, now));
        if title.is_none() && *tries < TRIES && *next <= now {
            *title = probe(p.port);
            *next = now + EVERY * 2u32.pow(*tries);
            *tries += 1;
        }
        if let Some(title) = title {
            out.push(Server { mine, port: p.port, title: title.clone(), name: p.name.clone() });
        }
    }
    out.sort_by_key(|s| (!s.mine, s.port));
    out
}

/// El proceso cuelga de la sesión, o corre en su carpeta.
fn belongs(p: &Listening, session: &Session, parent: impl Fn(u32) -> Option<u32>) -> bool {
    let home = std::env::home_dir();
    let root = |d: &Path| d.parent().is_none() || home.as_deref() == Some(d);
    // Una sesión abierta en la carpeta personal no se queda con todo lo que hay en ella.
    if p.cwd.as_ref().is_some_and(|c| !root(&session.cwd) && c.starts_with(&session.cwd)) {
        return true;
    }
    let mut pid = p.pid;
    for _ in 0..32 {
        if pid <= 1 {
            return false;
        }
        if session.pids.contains(&pid) {
            return true;
        }
        let Some(up) = parent(pid) else { return false };
        pid = up;
    }
    false
}

/// El título de la página que sirve `port` (vacío si no tiene), o `None` si lo que contesta no es una página.
fn probe(port: u16) -> Option<String> {
    let hosts: [IpAddr; 2] = [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()];
    let mut s = hosts.iter().find_map(|h| TcpStream::connect_timeout(&(*h, port).into(), Duration::from_millis(300)).ok())?;
    s.set_write_timeout(Some(PATIENCE)).ok()?;
    s.write_all(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nUser-Agent: Arusty\r\nAccept: text/html\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
    let (end, mut got, mut buf) = (Instant::now() + PATIENCE, Vec::new(), [0; 4096]);
    while got.len() < 32 << 10 && !got.windows(8).any(|w| w.eq_ignore_ascii_case(b"</title>")) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || s.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match s.read(&mut buf) {
            Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
            _ => break,
        }
    }
    page_title(&String::from_utf8_lossy(&got))
}

fn page_title(answer: &str) -> Option<String> {
    let (head, body) = answer.split_once("\r\n\r\n")?;
    let head = head.to_ascii_lowercase();
    let status = head.strip_prefix("http/")?.split(' ').nth(1)?.trim().parse::<u16>().ok()?;
    let html = head.lines().any(|l| l.starts_with("content-type:") && l.contains("text/html"));
    // Una redirección (a `/login`, a `/es`) también es de una web.
    if !(html && status < 500 || (300..400).contains(&status)) {
        return None;
    }
    // Solo cambia las letras ASCII: los índices valen en `body`.
    let low = body.to_ascii_lowercase();
    let title = low.find("<title").and_then(|i| Some(i + low[i..].find('>')? + 1)).and_then(|i| Some(&body[i..i + low[i..].find("</title")?]));
    Some(crate::lienzo_marks::clean(title.unwrap_or_default(), 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_lo_que_sirve_una_pagina() {
        let t = |s: &str| page_title(s);
        assert_eq!(t("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<!doctype html><TITLE lang=es>Cometas\n Ñandú</TITLE>").as_deref(), Some("Cometas Ñandú"));
        assert_eq!(t("HTTP/1.1 302 Found\r\nLocation: /es\r\n\r\n").as_deref(), Some(""));
        assert_eq!(t("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}"), None);
        assert_eq!(t("SSH-2.0-OpenSSH\r\n"), None);
        assert_eq!(t("HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n\r\n<title>sin cerrar"), Some(String::new()));
    }

    #[test]
    fn de_quien_es_un_servidor() {
        let session = Session { cwd: "/w/tienda".into(), pids: vec![50] };
        let p = |pid: u32, cwd: &str| Listening { port: 1, pid, name: String::new(), cwd: Some(cwd.into()) };
        let parent = |pid: u32| match pid {
            70 => Some(60),
            60 => Some(50),
            _ => Some(1),
        };
        assert!(belongs(&p(9, "/w/tienda/web"), &session, parent), "por su carpeta");
        assert!(belongs(&p(70, "/otra"), &session, parent), "por su proceso");
        assert!(!belongs(&p(9, "/w/tienda-vieja"), &session, parent));
        let home = std::env::home_dir().unwrap();
        assert!(!belongs(&p(9, home.join("x").to_str().unwrap()), &Session { cwd: home, pids: vec![] }, parent));
    }

    #[test]
    fn solo_se_pregunta_a_los_de_la_sesion_y_pocas_veces() {
        let session = Session { cwd: "/w/tienda".into(), pids: vec![50] };
        let p = |port: u16, pid: u32, cwd: &str| Listening { port, pid, name: "node".into(), cwd: Some(cwd.into()) };
        let ports = [p(1, 999_999_901, "/w/tienda"), p(2, 999_999_902, "/otra"), p(3, 999_999_903, "/w/tienda/api"), p(4, 50, "/w/tienda")];
        let asked = std::cell::RefCell::new(vec![]);
        let probe = |port: u16| {
            asked.borrow_mut().push(port);
            (port == 1).then(|| "Tienda".to_string())
        };
        let (mut known, start) = (Known::new(), Instant::now());
        for s in (0..200).step_by(2) {
            let list = look(&session, &ports, &mut known, start + Duration::from_secs(s), probe);
            assert_eq!(list.iter().map(|s| s.port).collect::<Vec<_>>(), [1]);
        }
        let n = |port: u16| asked.borrow().iter().filter(|p| **p == port).count();
        assert_eq!((n(1), n(2), n(3), n(4)), (1, 0, 5, 0), "ni a los de fuera ni al propio Claude");
    }

    #[test]
    fn encuentra_uno_de_verdad() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let _ = c.read(&mut [0; 1024]);
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<title>Mi web</title>");
        });
        assert_eq!(probe(port).as_deref(), Some("Mi web"));
    }
}
