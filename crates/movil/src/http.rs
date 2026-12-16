//! HTTP/1.1 mínimo sobre cualquier `Read`/`Write`: leer una petición con límites y escribir una respuesta.
//! Una petición por conexión (`Connection: close`); sin `Transfer-Encoding`.

use std::io::{self, Read, Write};

/// Bytes de la línea de petición y las cabeceras juntas.
pub const MAX_HEAD: usize = 8 * 1024;
/// Bytes del cuerpo: un `texto` de 8.000 caracteres escapado en JSON cabe de sobra.
pub const MAX_BODY: usize = 64 * 1024;

#[derive(Debug, PartialEq)]
pub struct Request {
    pub method: String,
    /// Ruta sin la consulta, tal como llega.
    pub path: String,
    /// Pares de la consulta ya decodificados.
    pub query: Vec<(String, String)>,
    /// Nombres en minúsculas.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// Petición que no se puede atender: código HTTP y explicación.
#[derive(Debug, PartialEq)]
pub struct Error {
    pub status: u16,
    pub msg: &'static str,
}

fn err(status: u16, msg: &'static str) -> Error {
    Error { status, msg }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn io_err(e: &io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => err(408, "la petición tardó demasiado"),
        _ => err(400, "no se pudo leer la petición"),
    }
}

/// Lee una petición de `r`: cabeceras hasta `MAX_HEAD` (si no, 431) y cuerpo de `Content-Length` hasta `MAX_BODY`
/// (si no, 413). Lo que no es HTTP/1.x bien formado es un 400.
pub fn read_request(r: &mut impl Read) -> Result<Request, Error> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(err(431, "cabeceras demasiado largas"));
        }
        match r.read(&mut chunk) {
            Ok(0) => return Err(err(400, "la petición llegó cortada")),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_err(&e)),
        }
    };
    if end > MAX_HEAD {
        return Err(err(431, "cabeceras demasiado largas"));
    }
    let head = std::str::from_utf8(&buf[..end]).map_err(|_| err(400, "cabeceras que no son UTF-8"))?;
    let mut lines = head.split("\r\n");
    let start: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
    let [method, target, version] = start[..] else { return Err(err(400, "línea de petición mal formada")) };
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) || !target.starts_with('/') || !version.starts_with("HTTP/1.") {
        return Err(err(400, "línea de petición mal formada"));
    }
    let mut headers = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { return Err(err(400, "cabecera mal formada")) };
        if name.is_empty() || name.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
            return Err(err(400, "cabecera mal formada"));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    if headers.iter().any(|(n, _)| n == "transfer-encoding") {
        return Err(err(501, "no se admite Transfer-Encoding"));
    }
    let lengths: Vec<&str> = headers.iter().filter(|(n, _)| n == "content-length").map(|(_, v)| v.as_str()).collect();
    let len = match lengths[..] {
        [] => 0,
        [l] => l.parse::<usize>().map_err(|_| err(400, "Content-Length no es un número"))?,
        _ => return Err(err(400, "Content-Length repetido")),
    };
    if len > MAX_BODY {
        return Err(err(413, "cuerpo demasiado grande"));
    }
    let mut body = buf[end + 4..].to_vec();
    if body.len() > len {
        return Err(err(400, "sobran bytes tras el cuerpo"));
    }
    let missing = len - body.len();
    r.take(missing as u64).read_to_end(&mut body).map_err(|e| io_err(&e))?;
    if body.len() < len {
        return Err(err(400, "el cuerpo llegó cortado"));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_query(query).ok_or(err(400, "consulta mal codificada"))?;
    Ok(Request { method: method.into(), path: path.into(), query, headers, body })
}

/// `a=1&b=x%20y` → pares decodificados (`+` es un espacio). `None` si algún `%` está mal o no sale UTF-8.
pub fn parse_query(q: &str) -> Option<Vec<(String, String)>> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            Some((decode(k)?, decode(v)?))
        })
        .collect()
}

fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[derive(Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(status: u16, v: &serde_json::Value) -> Response {
        Response { status, content_type: "application/json; charset=utf-8", headers: Vec::new(), body: v.to_string().into_bytes() }
    }

    pub fn html(status: u16, text: &str) -> Response {
        Response { status, content_type: "text/html; charset=utf-8", headers: Vec::new(), body: text.as_bytes().to_vec() }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// La página solo carga su propio HTML: sin recursos de fuera, sin marcos y sin `Referer` (la URL puede llevar el token).
const SECURITY: &str = "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; \
base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n";

pub fn write_response(w: &mut impl Write, r: &Response) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n{SECURITY}",
        r.status,
        reason(r.status),
        r.content_type,
        r.body.len()
    );
    for (n, v) in &r.headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    w.write_all(&r.body)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &[u8]) -> Result<Request, Error> {
        read_request(&mut &raw[..])
    }

    #[test]
    fn lee_un_get_con_consulta_y_cabeceras() {
        let r = parse(b"GET /api/conversacion?sesion=ab%2Dc&desde=3&x=a+b HTTP/1.1\r\nHost: pc\r\nAuthorization:  Bearer t \r\n\r\n").unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.path, "/api/conversacion");
        assert_eq!(r.param("sesion"), Some("ab-c"));
        assert_eq!(r.param("desde"), Some("3"));
        assert_eq!(r.param("x"), Some("a b"));
        assert_eq!(r.header("authorization"), Some("Bearer t"));
        assert!(r.body.is_empty());
    }

    #[test]
    fn lee_el_cuerpo_de_un_post_aunque_llegue_en_trozos() {
        struct Trozos(Vec<Vec<u8>>);
        impl Read for Trozos {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let t = self.0.remove(0);
                buf[..t.len()].copy_from_slice(&t);
                Ok(t.len())
            }
        }
        let mut r = Trozos(vec![b"POST /api/enviar HTTP/1.1\r\nContent-Le".to_vec(), b"ngth: 10\r\n\r\n{\"a\"".to_vec(), b":\"bc\"}".to_vec()]);
        let req = read_request(&mut r).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.body, b"{\"a\":\"bc\"}");
    }

    #[test]
    fn rechaza_peticiones_mal_formadas() {
        for raw in [
            &b"GET /\r\n\r\n"[..],
            b"GET / HTTP/1.1 extra\r\n\r\n",
            b"get / HTTP/1.1\r\n\r\n",
            b"GET sin-barra HTTP/1.1\r\n\r\n",
            b"GET / SPDY/3\r\n\r\n",
            b"GET / HTTP/1.1\r\nsin dos puntos\r\n\r\n",
            b"GET / HTTP/1.1\r\nCon espacio: x\r\n\r\n",
            b"GET /?a=%zz HTTP/1.1\r\n\r\n",
            b"GET /?a=%ff HTTP/1.1\r\n\r\n",
            b"POST / HTTP/1.1\r\nContent-Length: diez\r\n\r\n",
            b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx",
            b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab",
            b"POST / HTTP/1.1\r\nContent-Length: 1\r\n\r\nabc",
            b"GET / HTTP/1.1\r\nHost: a",
            b"",
        ] {
            assert_eq!(parse(raw).map_err(|e| e.status), Err(400), "{}", String::from_utf8_lossy(raw));
        }
        assert_eq!(parse(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap_err().status, 501);
    }

    #[test]
    fn corta_cabeceras_y_cuerpos_demasiado_largos() {
        let largas = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert_eq!(parse(largas.as_bytes()).unwrap_err().status, 431);
        // Sin fin de cabeceras: no se queda leyendo para siempre.
        assert_eq!(parse("a".repeat(MAX_HEAD * 4).as_bytes()).unwrap_err().status, 431);
        let grande = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1);
        assert_eq!(parse(grande.as_bytes()).unwrap_err().status, 413);
    }

    #[test]
    fn un_timeout_de_lectura_es_un_408() {
        struct Lento;
        impl Read for Lento {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::WouldBlock.into())
            }
        }
        assert_eq!(read_request(&mut Lento).unwrap_err().status, 408);
    }

    #[test]
    fn escribe_la_respuesta_con_longitud_y_cabeceras() {
        let mut r = Response::json(200, &serde_json::json!({"ok": true}));
        r.headers.push(("Location", "/".into()));
        let mut out = Vec::new();
        write_response(&mut out, &r).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(text.contains("Content-Length: 11\r\n"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(text.contains("Location: /\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"ok\":true}"));
    }
}
