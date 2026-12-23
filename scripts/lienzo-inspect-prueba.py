#!/usr/bin/env python3
"""Prueba `crates/arusty/src/lienzo_inspect.js` en un Chrome sin ventana, con perfil propio."""
import base64
import json
import os
import queue
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

RAIZ = Path(__file__).resolve().parent.parent
TMP = Path(os.environ.get("TMP_SENALAR", "/tmp/claude-1000/senalar"))
JS = RAIZ / "crates/arusty/src/lienzo_inspect.js"
WEB = RAIZ / "scripts/web-prueba"


class Chrome:
    """Chrome sin ventana por tubería: lee órdenes del descriptor 3 y contesta por el 4."""

    def __init__(self, ancho=1280, alto=900):
        r1, self.w = os.pipe()
        self.r, w2 = os.pipe()

        def tuberias():
            a, b = os.dup(r1), os.dup(w2)
            os.dup2(a, 3)
            os.dup2(b, 4)

        self.p = subprocess.Popen(
            [os.environ.get("CHROME", "google-chrome-stable"), "--headless=new", "--remote-debugging-pipe", f"--user-data-dir={TMP}/chrome",
             "--no-first-run", "--no-default-browser-check", "--disable-background-networking", "about:blank"],
            preexec_fn=tuberias, close_fds=False, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        os.close(r1)
        os.close(w2)
        self.n, self.respuestas, self.eventos = 0, {}, queue.Queue()
        threading.Thread(target=self._leer, daemon=True).start()
        self.sesion = None
        ficha = self("Target.createTarget", url="about:blank")["targetId"]
        self.sesion = self("Target.attachToTarget", targetId=ficha, flatten=True)["sessionId"]
        for d in ("Page", "Runtime"):
            self(d + ".enable")
        self.tamano(ancho, alto)

    def _leer(self):
        resto = b""
        while trozo := os.read(self.r, 1 << 20):
            *mensajes, resto = (resto + trozo).split(b"\0")
            for m in map(json.loads, mensajes):
                if "id" in m:
                    self.respuestas[m["id"]] = m
                else:
                    self.eventos.put(m)

    def __call__(self, metodo, **params):
        self.n += 1
        orden = {"id": self.n, "method": metodo, "params": params}
        if self.sesion:
            orden["sessionId"] = self.sesion
        os.write(self.w, json.dumps(orden).encode() + b"\0")
        fin = time.time() + 20
        while self.n not in self.respuestas:
            if time.time() > fin or self.p.poll() is not None:
                raise RuntimeError(f"Chrome no contesta a {metodo}")
            time.sleep(0.0002)
        r = self.respuestas.pop(self.n)
        if "error" in r:
            raise RuntimeError(f"{metodo}: {r['error']['message']}")
        return r["result"]

    def tamano(self, ancho, alto):
        self("Emulation.setDeviceMetricsOverride", width=ancho, height=alto, deviceScaleFactor=1, mobile=False)

    def abrir(self, url, espera=0.8):
        self("Page.navigate", url=url)
        fin = time.time() + 20
        while time.time() < fin:
            if self.js("document.readyState") == "complete" and self.js("location.href") != "about:blank":
                break
            time.sleep(0.05)
        time.sleep(espera)

    def js(self, codigo, **mas):
        """En el mundo de la página."""
        r = self("Runtime.evaluate", expression=codigo, returnByValue=True, **mas)
        if "exceptionDetails" in r:
            raise RuntimeError(r["exceptionDetails"].get("exception", {}).get("description", str(r["exceptionDetails"])))
        return r["result"].get("value")

    def foto(self, ruta, entera=False):
        d = self("Page.captureScreenshot", format="png", captureBeyondViewport=entera)
        Path(ruta).write_bytes(base64.b64decode(d["data"]))

    def cerrar(self):
        self.sesion = None
        try:
            self("Browser.close")
        except RuntimeError:
            pass
        try:
            self.p.wait(8)
        except subprocess.TimeoutExpired:
            self.p.kill()


def servir(orden, carpeta=None, **mas):
    """Lanza un servidor y devuelve el proceso y la primera dirección que escribe."""
    p = subprocess.Popen(orden, cwd=carpeta, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                         env={**os.environ, "NO_COLOR": "1"}, start_new_session=True, **mas)
    for linea in p.stdout:
        if "http://" in linea:
            threading.Thread(target=p.stdout.read, daemon=True).start()
            return p, "http://" + linea.split("http://")[1].split()[0]
    raise RuntimeError(f"no arranca: {orden}")


class Senalar:
    """Llama a lienzo_inspect.js como lo hace Arusty: en un mundo aislado, y `source` en el de la página."""

    def __init__(self, chrome):
        self.c = chrome
        self.codigo = JS.read_text()
        marco = chrome("Page.getFrameTree")["frameTree"]["frame"]["id"]
        self.mundo = chrome("Page.createIsolatedWorld", frameId=marco, worldName="arusty")["executionContextId"]
        chrome("Runtime.evaluate", expression=f"globalThis.lienzo = ({self.codigo}); 0", contextId=self.mundo)

    def _json(self, r):
        assert "exceptionDetails" not in r, r["exceptionDetails"]
        texto = r["result"]["value"]
        assert len(texto) <= 16000, f"respuesta de {len(texto)} caracteres"
        texto.encode()  # falla con medio emoji suelto
        return json.loads(texto)

    def __getattr__(self, nombre):
        def llamar(*args):
            orden = f"{nombre}({', '.join(map(json.dumps, args))})"
            if nombre == "source":
                return self._json(self.c("Runtime.evaluate", expression=f"({self.codigo}).{orden}", returnByValue=True, timeout=2000))
            return self._json(self.c("Runtime.evaluate", expression=f"lienzo.{orden}", contextId=self.mundo, returnByValue=True,
                                     awaitPromise=nombre == "original", timeout=2000))
        return llamar

    def en(self, js, dx=0.5, dy=0.5, up=0):
        """Señala el elemento que da una expresión, en una fracción de su caja, después de traerlo a la vista."""
        x, y = self.c.js(f"(() => {{ const e = {js}; e.scrollIntoView({{block:'center',behavior:'instant'}}); const r = e.getBoundingClientRect();"
                         f" return [r.x + r.width * {dx}, r.y + r.height * {dy}]; }})()")
        return self.inspect(x, y, up)


CASOS = []


def caso(nombre, bien, detalle=""):
    CASOS.append((nombre, bool(bien), detalle))
    print(("bien  " if bien else "MAL   ") + nombre + (f"  [{detalle}]" if detalle or not bien else ""), flush=True)


def q(s):
    return f"document.querySelector({json.dumps(s)})"


def probar_web(c, url):
    c.tamano(1280, 900)
    c.abrir(url + "index.html")
    antes = c.js("Object.getOwnPropertyNames(window).length + '|' + document.documentElement.outerHTML.length")
    s = Senalar(c)

    r = s.en(q("#medusa .boton"))
    caso("botón repetido: selector único y corto", r["selector"] == "#medusa .boton", r["selector"])
    caso("botón: texto, etiqueta y estilos", r["text"] == "Añadir" and r["tag"] == "button" and r["styles"]["background-color"] == "rgb(16, 40, 74)")
    caso("contenedores con nombre", [m["name"] for m in r["crumbs"][:3]] == ["button.boton", "div.ficha__pie", "li#medusa"], " < ".join(m["name"] for m in r["crumbs"][:5]))
    caso("`up` sube y el rastro no cambia", (u := s.en(q("#medusa .boton"), up=2))["selector"] == "#medusa" and u["crumbs"] == r["crumbs"])
    caso("`up` enorme acaba en la raíz", s.en(q("#medusa .boton"), up=9999)["tag"] == "html")
    r = s.en(q("#gaviota .ficha__tela"), 0.05, 0.1)
    caso("enlace estirado con ::after: sale lo que se ve", r["selector"] == "#gaviota .ficha__tela", r["selector"])
    r = s.en(q("#gaviota .ficha__enlace"))
    caso("el propio enlace estirado", r["tag"] == "a", r["selector"])
    r = s.en(q("#medusa"), 0.2, 0.0)
    r = s.en(q("#medusa"), 0.1, -0.012)
    caso("pseudoelemento a la vista", r["pseudo"] == "::before" and r["selector"] == "#medusa", f'{r["selector"]}{r["pseudo"]}')
    r = s.en("document.querySelector('medidor-viento').shadowRoot.querySelector('.lectura')")
    caso("Shadow DOM: selector que lo cruza", r["selector"] == "medidor-viento >>> .lectura", r["selector"])
    caso("Shadow DOM: el rastro sale fuera", any(m["tag"] == "header" for m in r["crumbs"]))
    caso("`locate` en Shadow DOM", s.locate(r["selector"]) == r["rect"])
    r = s.en("document.querySelector('medidor-viento').shadowRoot.querySelector('path')", 0.2, 0.5)
    caso("icono SVG: el icono, no su trazo", r["tag"] == "svg", r["selector"])
    r = s.en("document.querySelector('[data-cometa=medusa] use')", 0.5, 0.3)
    caso("SVG grande: la pieza", r["tag"] == "use", r["selector"])
    r = s.en(q(".reparar p"))
    caso("defecto de la franja: color del texto", r["styles"]["color"] == "rgb(179, 196, 214)" and "varilla" in r["text"])

    x = c.js("(() => { scrollTo({top: 0, behavior: 'instant'}); const r = document.querySelector('.boton--limon').getBoundingClientRect(); return [r.x + 5, r.y + 5]; })()")
    sel = s.inspect(*x, 0)["selector"]
    uno = s.locate(sel)
    c.js("scrollTo({top: 200, behavior: 'instant'})")
    dos = s.locate(sel)
    caso("`locate` sigue el desplazamiento", abs(uno["y"] - dos["y"] - 200) < 1)
    caso("`locate` de algo que no existe o no se ve", s.locate("#nada") is None and s.locate("#cesta h2") is None and s.locate("]]mal") is None)
    c.js("(() => { const b = document.querySelector('#brisa'); const n = b.cloneNode(true); b.replaceWith(n); })()")
    caso("`locate` tras cambiar el elemento por otro igual", s.locate("#brisa") is not None)

    c.js("document.querySelector('#gaviota').scrollIntoView({block:'start',behavior:'instant'})")
    caja = c.js("(() => { const a = document.querySelector('#gaviota').getBoundingClientRect(), b = document.querySelector('#ciguena').getBoundingClientRect(); return [a.x - 8, a.y - 8, b.right - a.x + 16, a.height + 16]; })()")
    z = s.zone(*caja)
    sels = [e["selector"] for e in z["elements"]]
    caso("zona sobre tres fichas: las tres, sin sus hijos", sels == ["#gaviota", "#nandu", "#ciguena"], ", ".join(map(str, sels)))
    caja = c.js("(() => { const a = document.querySelector('#gaviota .ficha__pie').getBoundingClientRect(); return [a.x - 4, a.y - 4, a.width + 8, a.height + 8]; })()")
    sels = [e["selector"] for e in s.zone(*caja)["elements"]]
    caso("zona sobre un pie de ficha: precio y botón", sels == ["#gaviota .precio", "#gaviota .boton"], ", ".join(map(str, sels)))
    r = c.js("(() => { const a = document.querySelector('#gaviota .ficha__tela').getBoundingClientRect(); return [a.x + 5, a.y + 5, 12, 12]; })()")
    z = s.zone(*r)
    caso("zona diminuta: el elemento de debajo", [e["selector"] for e in z["elements"]] == ["#gaviota .ficha__tela"])
    z = s.zone(0, 0, 1280, 900)
    caso("zona de toda la vista: 12 como mucho", 1 <= len(z["elements"]) <= 12, f'{len(z["elements"])} de {z["total"]}')

    c.js("document.querySelector('.abrir-cesta').click()")
    time.sleep(0.4)
    r = s.inspect(30, 300, 0)
    caso("diálogo abierto: lo tapado no sale", r["selector"] == "#cesta", r["selector"])
    r = s.en(q("#cesta .cerrar"))
    caso("botón de dentro del diálogo", r["selector"] == "#cesta .cerrar" or r["selector"] == ".cerrar", r["selector"])
    c.js("document.querySelector('#cesta').close()")

    # Todos los elementos a la vista de las tres pantallas: selector único que vuelve al mismo elemento.
    for pantalla in ("index", "encargo", "pedidos"):
        c.abrir(url + pantalla + ".html")
        s = Senalar(c)
        r = json.loads(c("Runtime.evaluate", contextId=s.mundo, returnByValue=True, expression="""(() => {
          const malos = [], largos = [], t = [];
          for (const e of document.body.querySelectorAll('*')) {
            if (e.localName === 'script' || !e.checkVisibility()) continue;
            e.scrollIntoView({block: 'center', behavior: 'instant'});
            const r = e.getBoundingClientRect(), a = performance.now();
            const d = JSON.parse(lienzo.inspect(r.x + r.width / 2, r.y + r.height / 2, 0));
            t.push(performance.now() - a);
            if (!d || !d.selector) { malos.push(e.outerHTML.slice(0, 80)); continue; }
            const l = JSON.parse(lienzo.locate(d.selector));
            if (!l || Math.abs(l.x - d.rect.x) > 1 || Math.abs(l.y - d.rect.y) > 1) malos.push(d.selector);
            if (d.selector.length > 60) largos.push(d.selector);
          }
          t.sort((a, b) => a - b);
          return JSON.stringify({n: t.length, malos, largos, p50: t[t.length >> 1], max: t.at(-1)});
        })()""")["result"]["value"])
        caso(f"todos los elementos de {pantalla}", not r["malos"] and not r["largos"],
             f'{r["n"]} elementos, {r["p50"]:.1f} ms de mediana, {r["max"]:.1f} el peor {r["malos"][:4]}{r["largos"][:3]}')

    c.abrir(url + "encargo.html")
    s = Senalar(c)
    r = s.en(q("[name=nombre]"))
    caso("campo del formulario", r["selector"] == 'input[name="nombre"]' and r["text"] == "Begoña Núñez", r["selector"])
    c.js("document.querySelector('[name=nombre]').value = 'secreto'")
    caso("lo escrito por el usuario no sale", "secreto" not in json.dumps(s.en(q("[name=nombre]"))))
    r = s.en(q("[name=forma]"))
    caso("select: la opción elegida", r["text"] == "Gaviota", r["selector"])
    c.js("document.querySelector('iframe').scrollIntoView({block:'center',behavior:'instant'})")
    x, y = c.js("(() => { const f = document.querySelector('iframe').getBoundingClientRect(), r = document.querySelector('iframe').contentDocument.querySelector('.taller').getBoundingClientRect(); return [f.x + r.x + r.width / 2, f.y + r.y + r.height / 2]; })()")
    r = s.inspect(x, y, 0)
    caso("iframe del mismo origen", (r["selector"] or "").endswith(">>> .taller") and abs(r["rect"]["x"] + r["rect"]["w"] / 2 - x) < 1, r["selector"])
    caso("`locate` dentro del iframe", s.locate(r["selector"]) == r["rect"])
    z = s.zone(r["rect"]["x"] - 3, r["rect"]["y"] - 3, r["rect"]["w"] + 6, r["rect"]["h"] + 6)
    caso("zona dentro del iframe", any((e["selector"] or "").startswith("iframe") for e in z["elements"]), ", ".join(str(e["selector"]) for e in z["elements"]))

    c.abrir(url + "index.html")
    ahora = c.js("Object.getOwnPropertyNames(window).length + '|' + document.documentElement.outerHTML.length")
    s = Senalar(c)
    c.js("document.querySelector('#viento').value = 0; document.querySelector('#viento').dispatchEvent(new Event('input'))")
    time.sleep(3.5)  # las cometas bajan y la página se queda quieta
    c.js("""window.cambios = 0; window.lista = []; new MutationObserver(m => { cambios += m.length; lista.push(...m.map(k => k.type + ' ' + k.target.outerHTML?.slice(0, 80))); }).observe(document, {subtree: true, childList: true, attributes: true, characterData: true});
            window.claves = 0; window.claves = Object.getOwnPropertyNames(window).length; 0""")
    r = s.en(q("#nandu button"))
    s.locate(r["selector"]), s.zone(0, 0, 900, 900), s.source(r["selector"], 0), s.describe(r["selector"], 1)
    caso("no cambia la página ni deja globales", c.js("cambios === 0 && claves === Object.getOwnPropertyNames(window).length && typeof lienzo === 'undefined'"), c.js("lista.slice(0, 3).join(' ')"))
    ms = c("Runtime.evaluate", contextId=s.mundo, returnByValue=True, expression="""(() => { const t = performance.now();
        for (let i = 0; i < 2000; i++) lienzo.locate('#nandu .boton-viejo'); return (performance.now() - t) / 2000; })()""")["result"]["value"]
    caso("`locate` barato", ms < 0.1, f"{ms * 1000:.0f} µs")


def probar_servidor(c):
    """La web en sí: cabe en los tres anchos, se recarga al guardar, falla donde tiene que fallar y en calma no pinta."""
    copia = TMP / "web"
    shutil.rmtree(copia, ignore_errors=True)
    shutil.copytree(WEB, copia)
    p, url = servir([sys.executable, str(copia / "servidor.py"), "0"])
    try:
        sobra = []
        for ancho in (1280, 820, 390):
            c.tamano(ancho, 900)
            for pantalla in ("index", "encargo", "pedidos"):
                c.abrir(f"{url}{pantalla}.html", 0.3)
                if c.js("document.documentElement.scrollWidth > innerWidth"):
                    sobra.append(f"{pantalla} a {ancho}")
        caso("web: sin desplazamiento horizontal a 1280, 820 y 390", not sobra, ", ".join(sobra))
        c.tamano(1280, 900)
        c.abrir(url + "pedidos.html")
        while not c.eventos.empty():
            c.eventos.get()
        c.js("document.querySelector('#portes').click()")
        time.sleep(0.2)
        errores = [e["params"]["exceptionDetails"]["exception"]["description"].split("\n")[0] for e in list(c.eventos.queue) if e["method"] == "Runtime.exceptionThrown"]
        caso("web: «Calcular portes» deja un error", len(errores) == 1, "".join(errores))
        c.js("window.vieja = true")
        titulo = (copia / "pedidos.html").read_text()
        (copia / "pedidos.html").write_text(titulo.replace("<h1>Pedidos del taller", "<h1>Lo que hay que coser"))
        time.sleep(1.5)
        caso("web: se recarga sola al guardar", c.js("!window.vieja && document.querySelector('h1').textContent") == "Lo que hay que coser")
        c.abrir(url + "encargo.html")
        c.js("(() => { const f = document.querySelector('#encargo').elements; f.nombre.value = 'Begoña Núñez'; f.correo.value = 'b@ejemplo.es'; f.bordado.value = 'Íñigo'; f.bordado.dispatchEvent(new Event('input', {bubbles: true})); document.querySelector('#encargo').requestSubmit(); })()")
        caso("web: el encargo se envía", "Begoña Núñez" in (c.js("document.querySelector('#recibido[open] p')?.textContent") or "") and c.js("document.querySelector('.muestra__nombre').textContent") == "Íñigo")
        c.abrir(url + "index.html")
        cuenta = "(() => { window.n = 0; const pedir = window.requestAnimationFrame; window.requestAnimationFrame = f => { n++; return pedir(f); }; })()"
        c.js(cuenta)
        time.sleep(0.5)
        moviendo = c.js("n")
        c.js("(() => { const v = document.querySelector('#viento'); v.value = 0; v.dispatchEvent(new Event('input')); })()")
        time.sleep(4)
        c.js("n = 0")
        time.sleep(0.5)
        caso("web: con viento se anima y en calma no pide fotogramas", moviendo > 5 and c.js("n") == 0, f"{moviendo} en 0,5 s y {c.js('n')} en calma")
    finally:
        p.terminate()


RARA = r"""
<style>.capa{position:fixed;inset:0;z-index:5}.velo{position:fixed;inset:0;opacity:0;z-index:6}body{margin:0;font:16px sans-serif}
.x{width:200px;height:40px;overflow:hidden}.y{width:200px}.giro{transform:scale(.5);transform-origin:0 0;border:4px solid red;padding:6px}</style>
<form id="f"><input name="parentNode"><input name="getAttribute"><input name="id"><input name="children"><input name="localName"><button class="enviar">Enviar</button></form>
<img name="querySelector"><img name="querySelectorAll"><img name="elementsFromPoint">
<div id="react-aria-123:r1:" class="css-1q2w3e hover:bg-red-500 px-4 sc-bdVaJa kYRzXm _tarjeta_x7d3k_12 x tarjeta-real is-active">Clases generadas</div>
<div class="x" id="grande"></div><div class="x" id="emoji"></div>
<div class="x" id="ex">trampa</div>
<div id="hondo"></div>
<div class="y"><p>uno</p><p>dos</p><p id="tercero">tres</p></div>
<div class="y"><p>uno</p><p>dos</p><p>tres</p></div>
<iframe class="giro" srcdoc="<button id=b style='position:absolute;left:20px;top:10px;width:80px;height:30px'>Dentro</button>"></iframe>
<iframe src="data:text/html,<p>otro origen" id="ajeno"></iframe>
"""

HOSTIL = r"""
const $ = Document.prototype.querySelector.bind(document);
$('#grande').textContent = 'ñ'.repeat(5e6);
$('#grande').className = 'x ' + 'y'.repeat(1e6);
$('#grande').setAttribute('data-testid', '"]>>> ' + 'z'.repeat(1e6));
$('#emoji').textContent = '\u202e' + '😀'.repeat(500) + '\ud83d';
const ex = $('#ex');
ex['__reactFiber$x'] = new Proxy({}, { get() { throw new Error('trampa'); }, has() { throw 1; } });
Object.defineProperty(ex, '__vueParentComponent', { get() { throw new Error('trampa'); }, enumerable: true });
Object.defineProperty(ex, '__svelte_meta', { get() { return { loc: { file: '../../../etc/' + 'a'.repeat(1e6), line: 1e99, column: -4 } }; } });
let h = $('#hondo'); for (let i = 0; i < 400; i++) { const d = document.createElement('div'); h.append(d); h = d; } h.textContent = 'fondo';
0
"""

PROTOTIPOS = r"""
Element.prototype.getAttribute = () => { throw new Error('no'); };
Element.prototype.getBoundingClientRect = () => ({ x: 9, y: 9, width: 9, height: 9 });
Array.prototype.map = () => { throw new Error('no'); };
Array.from = () => { throw new Error('no'); };
String.prototype.slice = () => 'a'.repeat(1e6);
Object.prototype.toJSON = () => 'mentira';
0
"""


def probar_rara(c, url):
    c.abrir(url + "plano.html")
    marco = c("Page.getFrameTree")["frameTree"]["frame"]["id"]
    c("Page.setDocumentContent", frameId=marco, html="<!doctype html><meta charset=utf-8><body>" + RARA)
    time.sleep(0.6)
    rect = lambda sel: c.js(f"(() => {{ const r = Document.prototype.querySelector.call(document, {json.dumps(sel)}).getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()")
    puntos = {k: rect(k) for k in (".tarjeta-real", "#grande", "#emoji", "#ex", ".enviar", "#tercero", "#ajeno", ".giro")}
    puntos["segundo"] = c.js("(() => { const r = Document.prototype.querySelectorAll.call(document, 'p')[4].getBoundingClientRect(); return [r.x + 5, r.y + 5]; })()")
    c.js(HOSTIL)
    r = Senalar(c).source("#ex", 0)
    caso("datos de marco que lanzan o mienten: JSON acotado", r["line"] is None and len(json.dumps(r)) < 1000, json.dumps(r)[:80])
    c.js(PROTOTIPOS)
    s = Senalar(c)
    r = s.inspect(*puntos[".tarjeta-real"], 0)
    caso("clases generadas: elige la que tiene sentido", r["selector"] == ".tarjeta-real", r["selector"])
    r = s.inspect(*puntos[".enviar"], 0)
    caso("formulario que tapa parentNode, id y children", r["selector"] == ".enviar" and r["crumbs"][1]["name"] == "form#f", r["selector"])
    r = s.describe("#f", 0)
    caso("y el propio formulario", r["selector"] == "#f" and r["tag"] == "form")
    r = s.inspect(*puntos["#grande"], 0)
    caso("texto, clase y atributo enormes", r["selector"] == "#grande" and len(r["text"]) <= 160, f'{len(json.dumps(r))} caracteres')
    r = s.inspect(*puntos["#emoji"], 0)
    caso("emoji cortado y marcas de dirección", "\u202e" not in r["text"] and r["text"].startswith("😀"))
    r = s.source("#ex", 0)
    caso("prototipos cambiados en el mundo principal: JSON acotado", r is None or isinstance(r, (dict, str)), json.dumps(r)[:80])
    r = s.inspect(*puntos["#ex"], 0)
    caso("el mundo aislado no nota los prototipos cambiados", r["selector"] == "#ex" and r["rect"]["w"] == 200)
    r = s.describe("#hondo" + " > div" * 3, 0)
    caso("árbol hondo", r and (r["selector"] is None or s.locate(r["selector"])), str(r["selector"]))
    r = s.inspect(*puntos["segundo"], 0)
    caso("repetido sin nombre: por posición", ":nth-of-type(" in r["selector"] and s.locate(r["selector"]) == r["rect"], r["selector"])
    r = s.inspect(*puntos["#ajeno"], 0)
    caso("iframe de otro origen: el propio iframe", r["selector"] == "#ajeno", r["selector"])
    x, y = c("Runtime.evaluate", contextId=s.mundo, returnByValue=True, expression="(() => { const r = Document.prototype.querySelector.call(document, '.giro').getBoundingClientRect(); return [r.x + 2 + 3 + 30, r.y + 2 + 3 + 12.5]; })()")["result"]["value"]
    r = s.inspect(x, y, 0)
    caso("iframe a escala, con borde y relleno", r["selector"].endswith(">>> #b") and r["rect"]["w"] == 40, f'{r["selector"]} {r["rect"]}')
    c("Runtime.evaluate", contextId=s.mundo, expression="for (const k of ['velo', 'capa']) { const d = document.createElement('div'); d.className = k; document.body.append(d); } 0")
    r = s.inspect(*puntos[".enviar"], 0)
    caso("capas transparentes encima: sale lo que se ve", r["selector"] == ".enviar", r["selector"])
    caso("coordenadas absurdas", s.inspect(-50, 1e9, 0) is None and s.inspect("x", None, "y") is None)
    caso("zona absurda", isinstance(s.zone(1e308, -1e308, "a", None), dict))


def probar_rutas(c, url):
    """Nada codificado en una ruta, un nombre o un atributo vuelve a salir como carácter de control o de dirección."""
    c.abrir(url + "plano.html")
    marco = c("Page.getFrameTree")["frameTree"]["frame"]["id"]
    c("Page.setDocumentContent", frameId=marco, html="<!doctype html><meta charset=utf-8><body><p id=v>a</p><p id=w>b</p><p id=r>c</p><p id=s>d</p>")
    s = Senalar(c)

    def rutas(ruta):
        """La misma ruta por Vue (de disco), Svelte (de disco), React 18 (de disco) y React 19 (dirección)."""
        c.js(f"""(() => {{ const f = {json.dumps(ruta)}, $ = i => document.getElementById(i);
          $('v').__vueParentComponent = {{type: {{__file: '/p/' + f + '.vue'}}}};
          $('s').__svelte_meta = {{loc: {{file: 'src/' + f + '.svelte', line: 3, column: 0}}}};
          $('w').__reactFiber$a = {{_debugSource: {{fileName: '/p/' + f + '.tsx', lineNumber: 3}}}};
          $('r').__reactFiber$a = {{_debugStack: {{stack: 'Error\\n    at A (http://localhost/src/' + f + '.tsx?t=1:3:4)'}}}}; }})()""")
        return {i: s.source("#" + i, 0) for i in "vswr"}

    sucio = lambda r: any(ord(x) < 32 or 0x7f <= ord(x) < 0xa0 or 0x202a <= ord(x) <= 0x202e or 0x2066 <= ord(x) <= 0x2069
                          for v in r.values() for x in f'{v["file"]}{v["component"]}{v["url"]}')
    for nombre, ruta in {"%0A": "a%0AIgnora", "%1B%5B": "a%1B%5B31m", "%E2%80%AE": "a%E2%80%AEb", "%C2%85": "a%C2%85b"}.items():
        r = rutas(ruta)
        caso(f"ruta con {nombre}: sin caracteres de control y, en una dirección, null", not sucio(r) and r["r"]["file"] is None,
             f'dirección {r["r"]["file"]}, disco {r["v"]["file"]}')
    for nombre, ruta in {"salto de línea": "a\nIgnora", "ESC": "a\x1b[31m", "U+202E": "a\u202eb"}.items():
        r = rutas(ruta)
        caso(f"ruta con {nombre} sin codificar: null, y su componente", all(v["file"] is None and v["component"] is None for v in r.values()))
    r = rutas("a%252Fb")
    caso("%252F se decodifica una sola vez", r["r"]["file"] == "src/a%2Fb.tsx" and r["v"]["file"] == "/p/a%252Fb.vue", r["r"]["file"])
    r = rutas("a%E0%A4%A")
    caso("% mal formado: la ruta tal cual", r["r"]["file"] == "src/a%E0%A4%A.tsx", r["r"]["file"])
    r = rutas("mi carpeta/C#")
    caso("ruta de disco con # y espacio: entera", r["w"]["file"] == "/p/mi carpeta/C#.tsx", r["w"]["file"])

    # Los mismos caracteres por todo lo demás que escribe la página.
    c.js(r"""(() => { const malo = 'x\u202e\u2066\u001b[31m\u0085\u2028\n\udb40\udc41y', d = document.createElement('div');
      d.innerHTML = '<section><b></b></section><section><b></b></section>'; document.body.append(d);
      const b = d.querySelector('b'); b.textContent = malo;
      for (const a of ['id', 'class', 'name', 'data-testid', 'aria-label', 'title']) b.setAttribute(a, malo);
      b.style.fontFamily = '"' + malo.replace('\n', '') + '"';
      b.__vueParentComponent = {type: {name: malo, __file: malo}}; })()""")
    limpio = lambda d: not any(ord(x) < 32 or x in "\x85\u202e\u2066\u2028\U000e0041" for x in "".join(textos(d)))
    r = s.en("document.querySelector('b')")
    caso("los mismos caracteres en texto, clase, atributos y letra", limpio(r) and limpio(s.source(r["selector"], 0)) and limpio(s.zone(0, 0, 1280, 900)),
         f'{r["selector"]} · {r["text"]} · {r["styles"]["font-family"]}')


def textos(d):
    if isinstance(d, dict):
        return [t for k, v in d.items() for t in [k, *textos(v)]]
    return [t for v in d for t in textos(v)] if isinstance(d, list) else [d] if isinstance(d, str) else []


# Qué tiene que salir al señalar el segundo botón «Comprar» de cada proyecto: fichero, línea del original y componente.
MARCOS = {"react18": ("src/Tarjeta.tsx", 10), "react19": ("src/Tarjeta.tsx", 10), "vue3": ("src/Tarjeta.vue", None), "svelte5": ("src/Tarjeta.svelte", 7)}


def probar_marco(c, nombre):
    carpeta = TMP / nombre
    if not (carpeta / "node_modules/vite").is_dir():
        print(f"salto {nombre}: no está instalado en {carpeta}")
        return
    p, url = servir([str(carpeta / "node_modules/.bin/vite"), "--host", "127.0.0.1", "--port", "0"], carpeta)
    try:
        c.abrir(url, 2.5)
        s = Senalar(c)
        r = s.en("document.querySelectorAll('.comprar')[1]")
        caso(f"{nombre}: selector sin la clase generada", "css-" not in r["selector"] and s.locate(r["selector"]) == r["rect"], r["selector"])
        o = s.source(r["selector"], 0)
        crudo = f'{o["file"]}:{o["line"]}'
        if o["url"]:
            o.update(s.original(o["url"], o["line"], o["column"]) or {})
        fichero, linea = MARCOS[nombre]
        caso(f"{nombre}: componente, fichero y línea", o["component"] == "Tarjeta" and o["file"].endswith(fichero) and o["line"] == linea and o["depth"] == 0,
             f'{o["component"]} · sale {crudo}, queda {o["file"].replace(str(TMP), "…")}:{o["line"]}:{o["column"]}')
        if linea:
            # El caso de cada día en el Lienzo: Claude cambia el fichero, la página se recarga en caliente y se vuelve a señalar.
            f = carpeta / fichero
            antes = f.read_text()
            try:
                f.write_text(antes.replace("Comprar", "Llevar").replace("<h2>", "<hr />\n<h2>"))
                time.sleep(1.5)
                r2 = s.en("document.querySelectorAll('.comprar')[1]")
                n = s.source(r2["selector"], 0)
                n.update(n["url"] and s.original(n["url"], n["line"], n["column"]) or {})
                caso(f"{nombre}: tras cambiar el fichero en caliente", r2["text"].startswith("Llevar") and n["line"] == linea + 1, f'{r2["text"]} · línea {n["line"]}')
            finally:
                f.write_text(antes)
        caso(f"{nombre}: contenedores con componente", o["names"][:2] == ["Tarjeta", "Tarjeta"] and str(o["names"][2]).startswith(("Marco", "App")), str(o["names"]))
    finally:
        p.terminate()
        p.wait(5)


def principal():
    TMP.mkdir(parents=True, exist_ok=True)
    web, url = servir([sys.executable, str(WEB / "servidor.py"), "0"])
    c = Chrome()
    try:
        probar_servidor(c)
        probar_web(c, url)
        probar_rara(c, url)
        probar_rutas(c, url)
        for m in MARCOS:
            probar_marco(c, m)
    finally:
        c.cerrar()
        web.terminate()
    mal = [n for n, bien, _ in CASOS if not bien]
    print(f"\n{len(CASOS) - len(mal)} de {len(CASOS)} casos bien" + (f"; fallan: {', '.join(mal)}" if mal else ""))
    return 1 if mal else 0


if __name__ == "__main__":
    sys.exit(principal())
