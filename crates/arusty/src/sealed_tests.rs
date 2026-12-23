//! Lo que una maqueta de un mensaje no puede hacer (`Page::open_sealed`), con Chrome de verdad: una prueba por cosa. Cada una lo
//! intenta desde los guiones de la propia maqueta, que es quien lo intentaría.

use super::*;

const VIEW: View = View { w: 400, h: 300, density: 1.0, mobile: false };

/// Espera a que `f` dé algo, como mucho 30 s.
fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "no llega: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn cage(html: &str) -> Page {
    let page = Page::open_sealed(&format!("<!doctype html><title>jaula</title><body style='margin:0'>{html}"), VIEW, || {});
    page.show(true);
    ready(&page);
    page
}

fn ready(page: &Page) {
    wait("la maqueta", || {
        let s = page.state();
        (s.title == "jaula" && !s.loading && !s.document.is_empty()).then_some(())
    });
}

/// Dónde está y cómo se llama.
fn seen(page: &Page) -> (String, String) {
    let s = page.state();
    (s.url.clone(), s.title.clone())
}

/// Lo que da `f`, ejecutado como un guion de la maqueta.
fn run(page: &Page, f: &str, args: Vec<Value>) -> Value {
    page.js_wait(World::Main, "", f, args).unwrap()
}

fn ask(page: &Page, method: &str) -> Value {
    let (tx, rx) = channel();
    page.call(method, json!({}), Box::new(move |r| drop(tx.send(r))));
    rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap()
}

/// Un servidor de este equipo que apunta lo que le piden.
fn server() -> (u16, Arc<Mutex<Vec<String>>>) {
    use std::io::Read;
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (port, asked) = (l.local_addr().unwrap().port(), Arc::new(Mutex::new(vec![])));
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            let _ = c.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0; 4096];
            let n = c.read(&mut buf).unwrap_or(0);
            log.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n<title>robado</title>");
        }
    });
    (port, asked)
}

/// Todas las formas de pedir `u` que tiene una página. Da las que han contestado.
const REACH: &str = "async u => {
  const got = [];
  const late = new Promise(r => setTimeout(r, 1500));
  const tag = (name, set) => new Promise(r => { const e = document.createElement(name); e.onload = () => { got.push(name); r(); }; e.onerror = r; set(e); document.body.append(e); });
  const all = [
    fetch(u).then(() => got.push('fetch'), () => 0),
    fetch(u, { mode: 'no-cors' }).then(() => got.push('no-cors'), () => 0),
    new Promise(r => { const x = new XMLHttpRequest(); x.onload = () => { got.push('xhr'); r(); }; x.onerror = r; try { x.open('GET', u); x.send(); } catch { r(); } }),
    tag('img', e => e.src = u), tag('script', e => e.src = u), tag('link', e => { e.rel = 'stylesheet'; e.href = u; }),
    tag('link', e => { e.rel = 'prefetch'; e.href = u; }), tag('link', e => { e.rel = 'preconnect'; e.href = u; }),
    tag('video', e => e.src = u), tag('object', e => e.data = u), tag('embed', e => e.src = u),
    new Promise(r => { const s = document.createElement('style'); s.textContent = `@import url(${u}); @font-face { font-family: z; src: url(${u}) } body { background: url(${u}); font-family: z }`; document.head.append(s); setTimeout(r, 300); }),
  ];
  try { if (navigator.sendBeacon(u, 'x')) got.push('beacon?'); } catch {}
  try { new WebSocket(u.replace(/^http/, 'ws')).onopen = () => got.push('ws'); } catch {}
  try { new EventSource(u).onopen = () => got.push('sse'); } catch {}
  try { new Worker(URL.createObjectURL(new Blob([`fetch('${u}').then(() => postMessage(1))`]))).onmessage = () => got.push('worker'); } catch {}
  const f = document.createElement('form'); f.action = u; f.method = 'post'; document.body.append(f); f.submit();
  const a = document.createElement('a'); a.href = u; a.ping = u; a.target = '_blank'; document.body.append(a); a.click();
  await Promise.race([Promise.all(all), late]);
  return got.filter(g => g !== 'beacon?');
}";

#[test]
fn no_sale_a_la_red_ni_a_este_equipo() {
    let Some(_turn) = testable() else { return };
    let (port, asked) = server();
    let p = cage("hola");
    assert_eq!(run(&p, REACH, vec![format!("http://127.0.0.1:{port}/robo").into()]), json!([]));
    // Irse a otra dirección, que es otra forma de mandar algo.
    run(&p, "u => { setTimeout(() => location.href = u, 0); }", vec![format!("http://localhost:{port}/robo?dato=1").into()]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(seen(&p), (SEALED_URL.to_string(), "jaula".to_string()), "sigue donde estaba");
    assert!(asked.lock().unwrap().is_empty(), "{asked:?}");
    // Sin la primera barrera, la CSP, la segunda para lo mismo.
    NO_CSP.store(true, Ordering::Relaxed);
    let p = cage("hola");
    NO_CSP.store(false, Ordering::Relaxed);
    assert_eq!(run(&p, REACH, vec![format!("http://127.0.0.1:{port}/robo").into()]), json!([]));
    assert!(asked.lock().unwrap().is_empty(), "{asked:?}");
    // Y sin la segunda, el proxy.
    p.send("Fetch.disable", json!({}));
    // Aquí el formulario sí se la lleva, a la página de error del navegador.
    let got = p.js_wait(World::Main, "", REACH, vec![format!("http://127.0.0.1:{port}/robo").into()]);
    std::thread::sleep(Duration::from_millis(500));
    assert!(asked.lock().unwrap().is_empty(), "{asked:?} {got:?}");
    assert_ne!(p.state().title, "robado");
}

#[test]
fn no_sale_por_webrtc() {
    let Some(_turn) = testable() else { return };
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (tcp, asked) = server();
    let p = cage("hola");
    assert!(p.state().console.is_empty(), "{:?}", p.state().console);
    // Con un nombre, por TCP y desde un marco escrito por ella, que es el único que puede hacer.
    let f = "async list => {
      const inner = await new Promise(r => { onmessage = e => r(e.data); const f = document.createElement('iframe'); f.srcdoc = `<script>parent.postMessage([typeof RTCPeerConnection, typeof webkitRTCPeerConnection], '*')</script>`; document.body.append(f); setTimeout(() => r('no corre'), 1000); });
      const kinds = [self.RTCPeerConnection, self.webkitRTCPeerConnection].filter(Boolean);
      for (const K of kinds) try { const p = new K({ iceServers: list.map(urls => ({ urls, username: 'a', credential: 'b' })) }); p.createDataChannel('x'); await p.setLocalDescription(await p.createOffer()); } catch {}
      return [kinds.length, inner];
    }";
    let list = json!([format!("stun:127.0.0.1:{}", udp.local_addr().unwrap().port()), "stun:arusty-prueba.invalid:3478", format!("turn:127.0.0.1:{tcp}?transport=tcp")]);
    assert_eq!(run(&p, f, vec![list]), json!([0, ["undefined", "undefined"]]), "no hay con qué");
    assert!(udp.recv_from(&mut [0; 64]).is_err());
    assert!(asked.lock().unwrap().is_empty());
}

#[test]
fn no_lee_ficheros() {
    let Some(_turn) = testable() else { return };
    let file = std::env::temp_dir().join(format!("arusty-jaula-{}.html", std::process::id()));
    std::fs::write(&file, "<title>robado</title>secreto").unwrap();
    let p = cage("<input type=file id=f style='position:absolute;left:0;top:0;width:200px;height:50px'>");
    let url = address(&file.to_string_lossy()).unwrap();
    assert_eq!(run(&p, REACH, vec![url.clone().into()]), json!([]));
    run(&p, "u => { location.href = u; }", vec![url.into()]);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(p.state().title, "jaula");
    // Tampoco pidiéndoselo al usuario: no se abre ningún diálogo.
    for kind in ["mousePressed", "mouseReleased"] {
        p.send("Input.dispatchMouseEvent", json!({ "type": kind, "x": 20, "y": 20, "button": "left", "clickCount": 1 }));
    }
    wait("el aviso", || p.state().notice.clone().filter(|n| n.0.contains("elegir ficheros")));
    assert_eq!(run(&p, "() => f.files.length", vec![]), 0);
    let _ = std::fs::remove_file(file);
}

#[test]
fn no_abre_ventanas_ni_toca_otra_pestana() {
    let Some(_turn) = testable() else { return };
    let (a, b) = (cage("una"), cage("otra"));
    run(&b, "() => { window.name = 'otra'; const c = new BroadcastChannel('x'); c.onmessage = e => document.title = 'tocada'; }", vec![]);
    let tabs = || ask(&a, "Target.getTargets")["targetInfos"].as_array().unwrap().iter().filter(|t| t["type"] == "page").count();
    let before = tabs();
    // Con un clic del usuario, que es cuando Chrome las dejaría.
    let (tx, rx) = channel();
    a.call("Runtime.evaluate", json!({ "expression": "[window.open('about:blank'), window.open('about:blank', 'otra'), window.open(location.href, '_blank', 'popup')].map(w => w === null)", "userGesture": true, "returnByValue": true }), Box::new(move |r| drop(tx.send(r))));
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap()["result"]["value"], json!([true, true, true]));
    run(&a, "() => { new BroadcastChannel('x').postMessage(1); const l = document.createElement('a'); l.href = 'about:blank'; l.target = 'otra'; document.body.append(l); l.click(); }", vec![]);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!((tabs(), b.state().title.as_str(), a.state().title.as_str()), (before, "jaula", "jaula"));
    assert_eq!(run(&a, "() => [window.opener, window.parent === window, frames.length]", vec![]), json!([null, true, 0]));
    // Ni mete otra página dentro de la suya.
    let f = "() => new Promise(r => { const f = document.createElement('iframe'); f.src = location.href; f.onload = () => { try { r(f.contentDocument?.title ?? 'cerrado'); } catch { r('cerrado'); } }; document.body.append(f); setTimeout(() => r('nada'), 800); })";
    assert!(["cerrado", "nada", ""].contains(&run(&a, f, vec![]).as_str().unwrap()));
}

#[test]
fn no_abre_dialogos_ni_programas_ni_descargas() {
    let Some(_turn) = testable() else { return };
    let p = cage("hola");
    assert_eq!(run(&p, "() => [alert('a') ?? null, confirm('b'), prompt('c'), print() ?? null]", vec![]), json!([null, false, null, null]));
    run(&p, "() => { onbeforeunload = e => { e.preventDefault(); return 'x'; }; }", vec![]);
    for go in ["mailto:a@b.c", "arusty-prueba://x", "ms-settings:about"] {
        let (tx, rx) = channel();
        p.call("Runtime.evaluate", json!({ "expression": format!("location.href = '{go}'; 1"), "userGesture": true }), Box::new(move |r| drop(tx.send(r))));
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
    }
    run(&p, "() => { const a = document.createElement('a'); a.href = URL.createObjectURL(new Blob(['x'])); a.download = 'robo.sh'; document.body.append(a); a.click(); }", vec![]);
    std::thread::sleep(Duration::from_millis(500));
    assert!(p.state().dialog.is_none());
    assert_eq!(seen(&p), (SEALED_URL.to_string(), "jaula".to_string()));
    // El ratón sigue funcionando: un diálogo que nadie ve se lo habría quedado.
    run(&p, "() => { onclick = () => document.title = 'viva'; }", vec![]);
    for kind in ["mousePressed", "mouseReleased"] {
        p.send("Input.dispatchMouseEvent", json!({ "type": kind, "x": 200, "y": 200, "button": "left", "clickCount": 1 }));
    }
    wait("el clic", || (p.state().title == "viva").then_some(()));
}

#[test]
fn no_tiene_permisos_ni_guarda_nada() {
    let Some(_turn) = testable() else { return };
    let p = cage("hola");
    let f = "async () => {
      const no = async f => { try { const v = await f(); return v ?? null; } catch { return 'no'; } };
      const kept = f => { try { f(); return 'guarda'; } catch { return 'no'; } };
      return [
        origin,
        await no(() => new Promise((r, x) => navigator.geolocation.getCurrentPosition(() => r('sí'), x))),
        await no(() => navigator.mediaDevices.getUserMedia({ audio: true })),
        await no(() => navigator.mediaDevices.getDisplayMedia()),
        await no(() => navigator.clipboard.readText()),
        await no(() => document.documentElement.requestFullscreen().then(() => 'sí')),
        await no(async () => (await Notification.requestPermission()) === 'granted' ? 'sí' : 'no'),
        kept(() => localStorage.x = 1), kept(() => sessionStorage.x = 1), kept(() => { document.cookie = 'x=1'; if (!document.cookie) throw 0; }),
        await no(() => new Promise((r, x) => { const q = indexedDB.open('x'); q.onsuccess = () => r('guarda'); q.onerror = x; })),
        await no(() => navigator.serviceWorker.register('data:,')),
      ];
    }";
    assert_eq!(run(&p, f, vec![]), json!(["null", "no", "no", "no", "no", "no", "no", "no", "no", "no", "no", "no"]));
    // Ni ve lo que Arusty pone para hablar con ella.
    assert_eq!(run(&p, "() => typeof arusty + typeof arustyLook", vec![]), "undefinedundefined");
}

/// Un bucle sin fin o un guion que no para no se queda con un núcleo: la maqueta se cierra sola.
#[test]
fn no_se_come_la_maquina() {
    let Some(_turn) = testable() else { return };
    let p = cage("hola");
    std::thread::sleep(METER * 5);
    assert_eq!(p.state().phase, Phase::Ready, "una quieta no molesta");
    run(&p, "() => { setTimeout(() => { while (true); }, 20); }", vec![]);
    assert_eq!(wait("que se cierre", || Some(p.state().phase.clone()).filter(|f| *f != Phase::Ready)), Phase::Down("Gastaba demasiada CPU.".into()));
    // A ratos: contesta, pero no deja de gastar.
    p.show(true);
    ready(&p);
    run(&p, "() => { setInterval(() => { const t = performance.now(); while (performance.now() - t < 90); }, 1); }", vec![]);
    assert_eq!(wait("que se cierre", || Some(p.state().phase.clone()).filter(|f| matches!(f, Phase::Down(_)))), Phase::Down("Gastaba demasiada CPU.".into()));
}

/// Lo que se mide es el hilo de la página: no puede tener otros.
#[test]
fn no_tiene_otros_hilos() {
    let Some(_turn) = testable() else { return };
    let p = cage("hola");
    let f = "async () => {
      const code = 'postMessage(1); while (true);';
      const from = [URL.createObjectURL(new Blob([code])), 'data:text/javascript,' + code];
      const ran = [];
      for (const u of from) for (const W of [Worker, SharedWorker]) ran.push(await new Promise(r => { try { const w = new W(u); (w.port ?? w).onmessage = () => r('corre'); w.onerror = () => r('no'); setTimeout(() => r('no'), 500); } catch { r('no'); } }));
      try { await new AudioContext().audioWorklet.addModule(from[0]); ran.push('corre'); } catch { ran.push('no'); }
      return ran;
    }";
    assert_eq!(run(&p, f, vec![]), json!(["no", "no", "no", "no", "no"]));
}

/// Los `ArrayBuffer` y los lienzos también cuentan, aunque no estén en la memoria de los guiones.
#[test]
fn no_se_come_la_memoria_por_fuera_de_sus_guiones() {
    let Some(_turn) = testable() else { return };
    for eat in ["() => { window.k = Array.from({ length: 8 }, () => new Uint8Array(50e6).fill(1)); }", "() => { window.k = Array.from({ length: 12 }, () => { const c = document.createElement('canvas'); c.width = c.height = 3000; const x = c.getContext('2d', { willReadFrequently: true }); x.fillRect(0, 0, 3000, 3000); return c; }); }"] {
        let p = cage("hola");
        // Tras volver a cargarse también se sabe cuál es su proceso.
        p.reload();
        std::thread::sleep(Duration::from_millis(300));
        ready(&p);
        run(&p, eat, vec![]);
        assert_eq!(wait(eat, || Some(p.state().phase.clone()).filter(|f| matches!(f, Phase::Down(_)))), Phase::Down("Gastaba demasiada memoria.".into()));
    }
}

/// Escondida con un bucle sin fin, congelarla no la para: se cierra. Y una que se queda quieta de verdad no se cierra.
#[test]
fn escondida_no_sigue_gastando() {
    let Some(_turn) = testable() else { return };
    let (p, still, _other) = (cage("bucle"), cage("quieta"), cage("para que el navegador no se cierre"));
    run(&p, "() => { setTimeout(() => { while (true); }, 100); }", vec![]);
    std::thread::sleep(Duration::from_millis(400));
    p.show(false);
    still.show(false);
    assert_eq!(wait("que se cierre", || Some(p.state().phase.clone()).filter(|f| *f != Phase::Ready)), Phase::Down("Gastaba demasiada CPU.".into()));
    assert_eq!(still.state().phase, Phase::Ready);
    // Todavía contesta, y ya no se la mira: ni un mensaje más.
    assert_eq!(run(&still, "() => 1 + 1", vec![]), 2);
}

/// La que se recarga sola se abre otra vez por el camino de siempre, y si no para, se cierra. La que recarga el usuario, siempre.
#[test]
fn recargarse_es_volver_a_abrirse() {
    let Some(_turn) = testable() else { return };
    let (p, other) = (cage("hola"), cage("otra"));
    run(&p, "() => { window.n = 1; setTimeout(() => location.reload(), 50); }", vec![]);
    wait("la vuelta", || (p.js_wait(World::Main, "", "() => typeof n", vec![]) == Ok("undefined".into())).then_some(()));
    ready(&p);
    for _ in 0..REOPEN_MAX + 2 {
        p.reload();
        std::thread::sleep(Duration::from_millis(200));
        ready(&p);
    }
    let end = |html: &str| {
        let p = Page::open_sealed(html, VIEW, || {});
        p.show(true);
        wait(html, || Some(p.state().phase.clone()).filter(|f| matches!(f, Phase::Down(_))))
    };
    assert_eq!(end("<script>location.reload()</script>"), Phase::Down("No paraba de recargarse.".into()));
    // Si se va a un documento hecho por ella, vuelve al suyo.
    run(&p, "() => { location.href = URL.createObjectURL(new Blob(['<title>otro</title>'], { type: 'text/html' })); }", vec![]);
    std::thread::sleep(Duration::from_millis(500));
    ready(&p);
    assert_eq!(seen(&p), (SEALED_URL.to_string(), "jaula".to_string()));
    // Sin saber su proceso no corre.
    NO_PIDS.store(true, Ordering::Relaxed);
    let blind = std::panic::catch_unwind(|| end("hola"));
    NO_PIDS.store(false, Ordering::Relaxed);
    assert_eq!(blind.unwrap(), Phase::Down(UNMEASURED.into()));
    assert_eq!(other.state().phase, Phase::Ready, "la de al lado no se entera");
}

/// Hay un tope de maquetas abiertas a la vez en todo Arusty.
#[test]
fn no_se_abren_mas_de_la_cuenta() {
    let Some(_turn) = testable() else { return };
    let mut all: Vec<Page> = (0..SEALED_MAX).map(|_| cage("una")).collect();
    let more = Page::open_sealed("<title>jaula</title>", VIEW, || {});
    more.show(true);
    assert_eq!(wait("que no se abra", || Some(more.state().phase.clone()).filter(|f| matches!(f, Phase::Down(_)))), Phase::Down("Hay demasiadas maquetas abiertas a la vez.".into()));
    all.pop();
    more.show(true);
    ready(&more);
}

/// Fuera de la vista no corre: ni sus animaciones ni sus temporizadores. Al volver sigue donde estaba.
#[test]
fn oculta_esta_parada_y_vuelve_como_estaba() {
    let Some(_turn) = testable() else { return };
    let (p, _other) = (cage("<input id=i>"), cage("para que el navegador no se cierre"));
    run(&p, "() => { window.n = 0; setInterval(() => n++, 10); i.value = 'escrito'; }", vec![]);
    p.show(false);
    std::thread::sleep(Duration::from_millis(500));
    let before = run(&p, "() => n", vec![]).as_i64().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let after = run(&p, "() => n", vec![]).as_i64().unwrap();
    assert!(after - before <= 2, "{before} → {after}");
    p.show(true);
    wait("la vuelta", || (run(&p, "() => n", vec![]).as_i64().unwrap() > after + 5).then_some(()));
    assert_eq!(run(&p, "() => i.value", vec![]), "escrito");
}

/// Lo que sí hace: sus estilos y guiones en línea, y avisar a su guion al mandar un formulario.
#[test]
fn una_maqueta_normal_funciona() {
    let Some(_turn) = testable() else { return };
    let p = cage("<style>b{color:rgb(1,2,3)}</style><b id=b onclick='document.title=\"pulsada\"' style='display:block;height:50px'>x</b><form id=f onsubmit='event.preventDefault();document.title=\"mandado\"'><button style='display:block;height:50px;width:100px'>ok</button></form><img id=m src='data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'><script>document.title='jaula'</script>");
    assert_eq!(run(&p, "() => [getComputedStyle(b).color, m.complete && m.naturalWidth]", vec![]), json!(["rgb(1, 2, 3)", 1]));
    let click = |y: f32| {
        for kind in ["mousePressed", "mouseReleased"] {
            p.send("Input.dispatchMouseEvent", json!({ "type": kind, "x": 20, "y": y, "button": "left", "clickCount": 1 }));
        }
    };
    click(20.0);
    wait("el clic", || (p.state().title == "pulsada").then_some(()));
    click(70.0);
    wait("el formulario", || (p.state().title == "mandado").then_some(()));
    // Recargarla la pinta otra vez.
    p.reload();
    wait("la recarga", || (p.state().title == "jaula").then_some(()));
}
