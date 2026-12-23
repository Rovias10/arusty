#!/usr/bin/env python3
"""Sirve la web de prueba del Lienzo («Cometas Levante») y recarga la página al cambiar un fichero.

    python3 scripts/web-prueba/servidor.py [puerto]      # 4173 por defecto; 0 elige uno libre

Solo escucha en 127.0.0.1, no usa la red ni necesita instalar nada. Escribe su dirección en la primera línea.

La web trae dos defectos de diseño a propósito, para tener algo que señalar: en el catálogo, la franja
«Reparamos cometas» (texto sin contraste y botón torcido) y el botón de la «Ñandú», distinto a los demás.
En «Pedidos», «Calcular portes» falla a propósito y deja un error en la consola.
"""
import sys
import time
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

CARPETA = Path(__file__).resolve().parent
# La página recarga cuando la versión que llega no es la primera que vio.
RECARGA = b"""<script>(() => { let vista; new EventSource('/__cambios').onmessage = e => {
  if (vista && vista !== e.data) location.reload(); vista = e.data; }; })()</script>"""


def version():
    marcas = []
    for f in CARPETA.iterdir():
        try:
            marcas.append(f.stat().st_mtime_ns)
        except OSError:  # un editor puede borrar y crear el fichero al guardar
            pass
    return f"{len(marcas)}-{max(marcas, default=0)}"


class Web(SimpleHTTPRequestHandler):
    # Windows saca los tipos del registro y a veces sirve el .js como texto.
    extensions_map = {"": "application/octet-stream", ".html": "text/html; charset=utf-8", ".css": "text/css; charset=utf-8",
                      ".js": "text/javascript; charset=utf-8", ".svg": "image/svg+xml; charset=utf-8"}

    def do_GET(self):
        ruta = self.path.split("?")[0]
        if ruta == "/__cambios":
            return self.cambios()
        fichero = CARPETA / ("index.html" if ruta == "/" else ruta.lstrip("/"))
        if fichero.suffix == ".html" and fichero.parent == CARPETA and fichero.is_file():
            cuerpo = fichero.read_bytes().replace(b"</body>", RECARGA + b"</body>")
            self.send_response(200)
            self.send_header("Content-Type", self.extensions_map[".html"])
            self.send_header("Content-Length", str(len(cuerpo)))
            self.end_headers()
            return self.wfile.write(cuerpo)
        super().do_GET()

    def cambios(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        enviada, turno = None, 0
        try:
            while True:
                actual = version()
                if actual != enviada:
                    self.wfile.write(f"data: {actual}\n\n".encode())
                elif turno % 50 == 0:
                    self.wfile.write(b": sigo\n\n")  # descubre las páginas que ya se cerraron
                self.wfile.flush()
                enviada, turno = actual, turno + 1
                time.sleep(0.2)
        except OSError:
            pass

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def log_message(self, *_):
        pass


if __name__ == "__main__":
    puerto = int(sys.argv[1]) if len(sys.argv) > 1 else 4173
    servidor = ThreadingHTTPServer(("127.0.0.1", puerto), partial(Web, directory=str(CARPETA)))
    servidor.daemon_threads = True
    print(f"http://127.0.0.1:{servidor.server_port}/", flush=True)
    try:
        servidor.serve_forever()
    except KeyboardInterrupt:
        pass
