#!/usr/bin/env python3
"""Arusty falso para ver la página del móvil sin Arusty ni Claude: lanza `target/debug/arusty-movil` como lo hace Arusty (un
extremo de un `socketpair` en el descriptor 3), acepta el acceso y enseña sesiones inventadas y una conversación con de todo.

Uso: scripts/movil-falso.py [skin] [ip:puerto]     skin: pixel (por defecto), cosmic, clasico, terminal, retro o claro
Escribe la URL de acceso en la salida. Lo que se envía desde la página sale en la conversación y recibe una respuesta. Una
línea en la entrada estándar cambia de skin (`cosmic`) o añade un mensaje de Claude (cualquier otro texto).
"""
import json
import os
import pathlib
import secrets
import socket
import subprocess
import sys
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
skin = sys.argv[1] if len(sys.argv) > 1 else "pixel"
listen = sys.argv[2] if len(sys.argv) > 2 else "127.0.0.1:8799"
now = lambda: int(time.time() * 1000)

K = "fondo texto suave acento error tu-fondo tu-texto barra franja franja-texto foco foco-texto espera corre cerrada bien info".split()
# Los de `phone_feed::look_json` con el tema por defecto; «claro» es «Clásico» con un tema claro.
LOOKS = {
    "pixel": "1d1b2f e8e6ff ada8da e8834a ff6b6b 4b3aa8 ffffff 1d1b2f 24223a b4a6ff 2b2945 e8e6ff ffd34a e8834a 3d3a5c 2fbf6a 4a9ee8",
    "clasico": "282a36 f8f8f2 c4c5c3 e9b8a5 ff5555 282a36 f5f9bf 30323e 5a4f76 f8f8f2 44475a f8f8f2 f1fa8c e8ad9a b8b9ba 50fa7b dbc4fc",
    "terminal": "282a36 f8f8f2 c4c5c3 e9b8a5 ff5555 3d3f49 f8f8f2 282a36 282a36 f8f8f2 3d3f49 f8f8f2 f1fa8c e39981 a9aaac 50fa7b c098f9",
    "retro": "070b08 8dffb0 3f8f5c ffb347 ff6b6b 142418 ffb347 070b08 8dffb0 07110a 142418 ffb347 ffb347 8dffb0 4aa56b 8dffb0 7fd4ff",
    "claro": "eff1f5 4c4f69 5c5f77 b04a26 b80d31 eff1f5 6a4b10 e8eaef c3d0ee 4c4f69 acb0be 3a3c50 8a5a0a b04a26 5c5f77 2b7419 1a56d6",
}


def look(name):
    colors = LOOKS.get(name, LOOKS["pixel"]).split()
    return {"skin": "clasico" if name == "claro" else name, "claro": name == "claro", "colores": dict(zip(K, ("#" + c for c in colors)))}


def session(i, title, project, state, detail=None, ago=0, opened=True, agent="claude"):
    return {"id": f"{i:08d}-demo", "titulo": title, "proyecto": project, "agente": agent, "estado": state, "detalle": detail, "desde": now() - ago * 60000, "cuenta": None, "abierta": opened}


SESSIONS = [
    session(1, "El aviso de la caché sale dos veces", "arusty", "corriendo", "Bash", 0),
    session(2, "Migrar la tabla de facturas sin parar el servicio", "facturas", "permiso", "Bash psql -f migrar.sql", 4),
    session(3, "Revisar el PR del buscador", "tienda", "tu-turno", None, 11),
    session(4, "Subir los tests de Windows", "arusty", "fallo", "rate_limit", 25),
    session(5, "Ordenar las notas del sprint", "notas", "sin-datos", None, 190),
    session(6, "Resumen de la reunión del lunes", "notas", "cerrada", None, 1500, False),
    session(7, "Probar otra consulta para el panel de ventas por país", "facturas", "cerrada", None, 4000, False, "codex"),
]

RICO = """## Arreglado

El aviso sale **una vez** por petición. El cambio está en `crates/arusty/src/app_savings.rs`:

- Guarda el id de la petición avisada.
- Lo borra al cerrar el turno.
  - También si se corta con `Esc`.

> [!NOTE]
> El test `avisa_una_vez` fallaba antes del cambio y ahora pasa.

| Opción | Riesgo | Minutos |
|---|---|---:|
| A: guardar el id | Ninguno | 10 |
| B: mirar cada 10 s | Llega tarde | 2 |

```rust
fn check_cache(&mut self) {
    // Una vez por petición, aunque se mire cada 2 s.
    for s in self.sessions.iter().filter(|s| expiring(s, 600)) {
        self.notify("La caché caduca");
    }
}
```

```mermaid
flowchart LR
  A[Mirar cada 2 s] --> B{¿Caduca pronto?}
  B -->|sí| C[Avisar]
  B -->|no| A
  C --> D[Guardar el id]
```

```mermaid
pie title Tiempo por paso
  "Compilar" : 62
  "Tests" : 21
  "Clippy" : 9
```

### Qué falta

1. Pasar los tests en Windows.
2. [x] Subir la versión.

| Fichero | Qué cambia | Líneas | Test | Riesgo |
|---|---|---|---|---|
| `app_savings.rs` | Guarda el id | +12 −3 | `avisa_una_vez` | Ninguno |
| `live.rs` | Lo borra al acabar | +4 | `fin_de_turno` | Bajo |

<details><summary>Cómo lo he comprobado</summary>

Con dos avisos seguidos en [la guía](https://example.com/guia). Sale <b>uno</b>.

</details>

¿Lo subo?"""

DIFF = "  fn check_cache(&mut self) {\n-     self.notify(\"La caché caduca\");\n+     if self.warned.insert(s.request) {\n+         self.notify(\"La caché caduca\");\n+     }\n  }\n"


def tool(name, summary, result=None, error=False, **more):
    return {"tipo": "herramienta", "nombre": name, "resumen": summary, "acabada": result is not None, "error": error, "resultado": result, **more}


TALK = [m for k in range(30) for m in (
    {"tipo": "usuario", "texto": f"Pregunta {k + 1}: ¿qué hace el módulo {k + 1}?"},
    {"tipo": "respuesta", "texto": f"El módulo **{k + 1}** lee `datos-{k + 1}.json` y lo ordena por fecha."})]
TALK += [
    {"tipo": "usuario", "texto": "¿Por qué el aviso de la caché sale dos veces? Arréglalo y pasa los tests, por favor."},
    {"tipo": "nota", "texto": "Voy a mirar dónde se llama a `check_cache` antes de tocar nada."},
    tool("Read", "/home/yo/dev/arusty/crates/arusty/src/app_savings.rs", "fn check_cache(&mut self) {"),
    tool("Grep", "check_cache", "app.rs:4401\napp_savings.rs:122"),
    {"tipo": "nota", "texto": "Ya lo tengo: no guarda qué petición avisó."},
    tool("Edit", "/home/yo/dev/arusty/crates/arusty/src/app_savings.rs", "ok", mas=3, menos=1, cambio=DIFF),
    tool("Bash", "cargo test -p arusty avisa_una_vez", "error: could not compile `arusty`\n  --> src/app_savings.rs:125", True),
    tool("WebSearch", "egui request_repaint_after", "3 resultados"),
    tool("Agent", "Revisar los tests", "Sin problemas."),
    tool("mcp__jev__jev_ask", "q=1", "sí 0,91"),
    {"tipo": "respuesta", "texto": RICO},
    {"tipo": "usuario", "texto": "Perfecto, súbelo.\nY mira también la rama `main`."},
    {"tipo": "nota", "texto": "Lanzo la compilación completa."},
    tool("Bash", "cargo build --release -p arusty -p movil"),
]
state = {"rev": 1, "skin": skin, "talk": 1}
changed = threading.Condition()
for i, m in enumerate(TALK):
    m.update(n=i, at=now() - (len(TALK) - i) * 60000)
revs = [1] * len(TALK)


def add(m):
    with changed:
        state["talk"] += 1
        TALK.append({"n": len(TALK), "at": now(), **m})
        revs.append(state["talk"])
        changed.notify_all()


def touch(**kw):
    with changed:
        state.update(kw)
        state["rev"] += 1
        changed.notify_all()


def news(a):
    out = {"lista": state["rev"]}
    if a["lista"] != state["rev"]:
        out.update(completa=True, sesiones=SESSIONS, aspecto=look(state["skin"]))
    if a["sesion"]:
        since = a["rev"]
        if since is None:
            out["conversacion"] = {"sesion": a["sesion"], "rev": state["talk"], "reinicio": True, "mas": len(TALK) > 40, "mensajes": TALK[-40:]}
        elif since < state["talk"]:
            out["conversacion"] = {"sesion": a["sesion"], "rev": state["talk"], "mensajes": [m for m, r in zip(TALK, revs) if r > since]}
    return out


def answer(req, out, lock):
    a, op = req.get("args") or {}, req["op"]
    data, error = None, None
    if op == "login_movil":
        time.sleep(1)
        data = {"aceptado": True}
    elif op == "fin_movil":
        data = {"token": secrets.token_hex(32)}
        print(f"url nueva: http://{listen}/?t={data['token']}", flush=True)
    elif op == "cambios":
        end = time.time() + a["espera_ms"] / 1000
        with changed:
            data = news(a)
            while len(data) == 1 and time.time() < end:
                changed.wait(end - time.time())
                data = news(a)
    elif op == "anteriores":
        page = TALK[max(0, a["antes"] - 40):a["antes"]]
        data = {"sesion": a["sesion"], "mensajes": page, "mas": bool(page) and page[0]["n"] > 0}
    elif op == "enviar":
        if a["texto"].startswith(("/", "!")):
            error = "la API no manda órdenes / ni !"
        else:
            data = {"modo": "auto"}

            def later():
                time.sleep(1.2)
                add({"tipo": "usuario", "texto": a["texto"], "a_medias": True})
                time.sleep(1.5)
                add({"tipo": "nota", "texto": f"Leído: «{a['texto'][:60]}». Sigo con ello."})
            threading.Thread(target=later, daemon=True).start()
    reply = {"id": req["id"], "ok": error is None, **({"datos": data} if error is None else {"error": error})}
    with lock:
        out.sendall((json.dumps(reply, ensure_ascii=False) + "\n").encode())


ours, theirs = socket.socketpair()


def child():
    if theirs.fileno() == 3:
        os.set_inheritable(3, True)
    else:
        os.dup2(theirs.fileno(), 3)


os.set_inheritable(theirs.fileno(), True)
proc = subprocess.Popen([ROOT / "target/debug/arusty-movil", "--escuchar", listen], env={**os.environ, "ARUSTY_MOVIL_FD": "3"},
                        close_fds=False, preexec_fn=child, stderr=subprocess.DEVNULL)
theirs.close()
token = secrets.token_hex(32)
ours.sendall((token + "\n").encode())
print(f"http://{listen}/?t={token}", flush=True)


def orders():
    for line in sys.stdin:
        w = line.strip()
        if w in LOOKS or w == "cosmic":
            touch(skin=w)
        elif w:
            add({"tipo": "nota", "texto": w})


threading.Thread(target=orders, daemon=True).start()
lock = threading.Lock()
for line in ours.makefile("r", encoding="utf-8"):
    threading.Thread(target=answer, args=(json.loads(line), ours, lock), daemon=True).start()
sys.exit(proc.wait())
