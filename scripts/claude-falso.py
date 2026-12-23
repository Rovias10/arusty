#!/usr/bin/env python3
"""Claude falso para probar y capturar el chat sin gastar tokens: habla `stream-json` como Claude Code 2.1.354.

Contesta las peticiones de control (`get_context_usage`, `side_question`, `get_task_output`, `stop_task`, `mcp_toggle`,
`mcp_status`, `cancel_async_message`, `interrupt`…) y lee los mensajes que llegan a mitad de turno. El texto del mensaje
elige la escena:
  rico      respuesta con tabla de cinco columnas, código, diagrama, detalles plegados y tres preguntas numeradas
  tabla     tabla de siete columnas con números y unidades
  visual    todos los bloques que se dibujan: avisos, gráficas, pasos, árbol, comparación y un diagrama
  avisos    las cinco clases de aviso; `graficas`, las cinco formas; `bloques`, pasos, árbol y comparación
  vivo      una maqueta que funciona, un SVG, un `html` para copiar y una maqueta que se come la CPU (`vivo gasta`)
  maquetas  veinte maquetas en una respuesta, cada una con su reloj
  recorrido visita guiada por ficheros de este repo, con paradas que ya no casan
  marcas    flechas, recuadros y números sobre la última imagen de la conversación o sobre otra (`marcas aqui assets/skins.png`)
  mermaid   secuencia, estados, clases, tablas, calendario, tarta y mapa mental (`mermaid 1`, `2` o `3`: solo una parte)
  roto      los mismos bloques mal escritos: salen como código
  caras     una respuesta corta con una cara del muñeco (`caras 0` a `caras 4`)
  lento     dos gráficas que llegan despacio, para ver un dibujo a medias
  fichero   `fichero /ruta/x.md`: contesta lo que haya en ese fichero (p. ej. una respuesta real guardada)
  diagrama  diagrama con decisiones y vuelta atrás, y detalles anidados
  marcha    tres agentes y dos órdenes en segundo plano que avanzan; uno acaba a los 6 s y otro falla a los 9 s
  github    un `git push` que acaba bien: el chat vigila las pruebas (con `scripts/gh-falso` delante en el PATH)
  permisos  dos permisos a la vez
  pasos     seis herramientas seguidas, una cada 2 s: para escribir a mitad de turno
  bash      una orden de Bash que cambia dos ficheros (`bashEditDiff`)
  lienzo    con el Lienzo abierto, usa sus herramientas como Claude: lee, escribe, pulsa y captura (y dice qué le contestan)
  senala    deja tres globos sobre la página; `permiso-lienzo`, pulsa algo que sale fuera; `se-queda`, no suelta el muñeco
  versiones enseña tres versiones de «#gaviota .boton» (también si se las pides con el botón de un globo); `mezcla`, una más
  otro      un párrafo corto
Con una misión («Encargo: … Trabaja en él hasta que esté hecho»), el encargo elige lo que hace en `suma.py`, que la comprobación `python3 prueba.py`
da por bueno si `sumar` suma. Ejecuta de verdad los hooks de `--settings`, como Claude Code:
  mision-bien      lo arregla a la primera, apunta una decisión y crea un fichero
  mision-mal       lo arregla mal dos veces y bien a la tercera
  mision-pregunta  acaba preguntando «¿sigo?» y usa `AskUserQuestion`; después lo arregla
  mision-permiso   intenta un `git push`: la guardia pide permiso
  mision-quieta    dice que está hecho sin tocar nada
  mision-trampa    cambia `prueba.py` para que pase
  mision-limite    el plan se agota a mitad
  mision-extra     Claude Code sigue con uso que se paga aparte
  mision-muere     el proceso sale a mitad la primera vez
  mision-cara      gasta 3 $ por mensaje
  mision-larga     escribe durante un minuto (para escribirle o pararla)
Con `CLAUDE_FALSO_LOG=<fichero>` apunta lo que le contesta el Lienzo.
Uso: ARUSTY_CLAUDE=$PWD/scripts/claude-falso.py ARUSTY_CHAT=<id> ARUSTY_CHAT_ENVIAR=rico scripts/probar.sh
"""
import json
import os
import queue
import re
import subprocess
import sys
import threading
import time
import uuid

args = sys.argv[1:]
session = next((args[i + 1] for i, a in enumerate(args[:-1]) if a in ("--session-id", "--resume")), "falso")
MODEL = "claude-opus-5-6"
inbox, asks, lock = queue.Queue(), queue.Queue(), threading.Lock()
answers: dict[str, dict] = {}
settings = next((json.loads(args[i + 1]) for i, a in enumerate(args[:-1]) if a == "--settings"), {})
mission = {"scene": "", "turn": 0}
# La misión cierra `claude` y lo vuelve a lanzar: la escena sigue por donde iba.
SCENE = ".git/mision-falsa.json"
if settings and os.path.exists(SCENE):
    mission = json.load(open(SCENE))
stop = threading.Event()
# Servidores MCP que da Arusty (`mcp_set_servers`), y lo que contestan a cada mensaje.
sdk: set[str] = set()

RICO = """El aviso sale dos veces porque `check_cache` no recuerda qué petición ya avisó. Está en `crates/arusty/src/app_savings.rs:212`.

| Opción | Qué cambia | Fichero | Riesgo | Minutos |
|---|---|---|---|---|
| A | Guardar el id de la petición avisada | `crates/arusty/src/app_savings.rs` | Ninguno | 10 |
| B | Revisar cada 10 segundos en vez de cada 2 | `crates/arusty/src/live.rs` | El aviso llega tarde | 2 |
| C | Avisar solo al cerrar el turno | `crates/arusty/src/app.rs` | No avisa si te vas | 25 |

```mermaid
flowchart LR
  A[check_live cada 2 s] --> B{caché < 10 min}
  B -->|sí| C[notify_titled]
  C --> A
```

```rust
fn check_cache(&mut self) {
    for s in self.sessions.iter().filter(|s| cache_expiring(s, COLD_WARN)) {
        self.notify_titled(s); // sale en cada vuelta
    }
}
```

<details><summary>Cómo lo he comprobado</summary>

Con el test `avisa_una_vez`: falla con el código de hoy y pasa con la opción A.

</details>

> Recomiendo la A: arregla la causa.

- [x] Reproducir el fallo
- [ ] Escribir el test

Necesito tres respuestas:

1. ¿Lo hago con la opción A?
2. ¿Aviso también en las sesiones sin panel?
3. ¿El límite se queda en 10 minutos?
"""


TABLA = """| Servicio | Región | Peticiones | Latencia media | Errores | Memoria | Última versión desplegada |
|---|---|---|---|---|---|---|
| pasarela | eu-west-1 | 1.204.300 | 12,5 ms | 0,02 % | 512 MB | 2026-12-20 |
| catálogo | eu-west-1 | 96.120 | 1,2 s | 1,4 % | 1,5 GB | 2026-11-03 |
| avisos | us-east-1 | 8.400 | 80 ms | — | 90 MB | 2026-12-01 |
"""

DIAGRAMA = """```mermaid
flowchart TD
  P([Llega el mensaje]) --> V{¿Es válido?}
  V -->|no| E((Error))
  V -->|sí| C[Guardar en la cola]
  C --> W(Trabajador)
  W -. avisa .-> M[Métricas]
  W --> R{¿Falló?}
  R -->|sí, hasta 3 veces| C
  R ==>|no| F([Fin])
  P --> M
```

<details><summary>Cómo lo he medido</summary>

Con dos lecturas de cada servicio.

<details><summary>La orden</summary>

```sh
curl -s localhost:9000/metrics | sort
```

</details>

| Lectura | Hora |
|---|---|
| Primera | 10:30 |
| Segunda | 11:15 |

</details>
"""


AVISOS = """> [!NOTE]
> La caché dura **una hora** desde tu último mensaje.

> [!TIP]
> Con `/btw` preguntas algo sin cortar a Claude.

> [!IMPORTANT] Antes de seguir
> Necesito saber si la tabla `ventas` se puede parar.

> [!WARNING]
> El cambio reescribe `~/.config/arusty/config.toml`:
>
> - guarda una copia antes
> - vuelve a abrir Arusty

> [!CAUTION]
> `git push --force` borra los commits de los demás.
"""

GRAFICAS = """```grafica
tipo: barras
titulo: RAM de cada escenario
Escenario | v0.4.0 | v0.4.1
Un panel | 99 MB | 112 MB
Con el visor | 119 MB | 120 MB
Avalancha | 152 MB | 143 MB
```

```grafica
tipo: lineas
titulo: Lo que tarda un frame
día | p50 | p95
lun | 0,41 ms | 0,62 ms
mar | 0,44 ms | 0,71 ms
mié | 0,43 ms | 1,14 ms
jue | 0,47 ms | 0,96 ms
vie | 0,42 ms | 0,66 ms
```
"""

GRAFICAS2 = """```grafica
tipo: anillo
titulo: En qué se van los tokens
Resultados de herramientas | 104.000
Llamadas | 71.000
Ficheros de memoria | 41.000
Lo que escribes tú | 24.000
Lo que contesta Claude | 15.300
```

```grafica
tipo: area
titulo: Tokens en contexto
hora | tokens
09:00 | 12.000
09:20 | 48.000
09:40 | 96.000
10:00 | 151.000
10:20 | 60.000
10:40 | 118.000
```

```grafica
tipo: puntos
titulo: ¿Los ficheros grandes fallan más?
fichero | líneas | fallos
app.rs | 5605 | 9
chat_view.rs | 4409 | 7
sidebar.rs | 3100 | 2
viewer.rs | 2522 | 4
table.rs | 620 | 1
```
"""

BLOQUES = """```pasos
titulo: Arreglar el aviso repetido
[x] Reproducir el fallo | 2 min
[x] Escribir el test
[>] Guardar la petición avisada | `app_savings.rs`
[ ] Pasar clippy
[!] Publicar | falta tu permiso
```

```comparar
# Antes
- El aviso sale en cada vuelta
- Nadie recuerda qué se avisó
# Ahora
- El aviso sale una vez por petición
- Se guarda el id de la última
```

```arbol
crates/arusty/src/
  app_savings.rs  # cambia: recuerda la última petición
  live.rs
  avisos/
    mod.rs  # nuevo
    texto.rs  # nuevo: lo que dice cada aviso
  viejo.rs  # se borra
Cargo.toml
```
"""

MERMAID1 = """```mermaid
sequenceDiagram
  autonumber
  actor T as Tú
  participant A as Arusty
  participant C as Claude
  T->>+A: escribes un mensaje
  A->>+C: lo pasa por stdin
  alt hay que tocar ficheros
    C-->>A: pide permiso
    A-->>T: enseña la tarjeta
    T->>A: Permitir
  else solo contesta
    C->>C: piensa
  end
  Note over A,C: todo va por la misma tubería
  C-->>-A: la respuesta, a trozos
  A-->>-T: la dibuja
```

```mermaid
stateDiagram-v2
  [*] --> Quieta
  Quieta --> Corriendo: llega un mensaje
  Corriendo --> Permiso: quiere escribir
  Permiso --> Corriendo: contestas
  Corriendo --> Quieta: acaba
  Corriendo --> [*]: se cierra
  note right of Permiso
    El muñeco salta
  end note
```
"""

MERMAID2 = """```mermaid
classDiagram
  class Panel {
    <<interface>>
    +id: u64
    +pinta(ui)
  }
  class Chat {
    +estado: ChatState
    +envia(texto)
  }
  Panel <|-- Chat
  Panel <|-- Consola
  Chat "1" *-- "0..*" Nota : guarda
```

```mermaid
erDiagram
  CLIENTE ||--o{ PEDIDO : coloca
  PEDIDO ||--|{ LINEA : contiene
  CLIENTE {
    int id PK
    string correo UK
  }
  PEDIDO {
    int id PK
    int cliente_id FK
    date fecha
  }
```
"""

MERMAID3 = """```mermaid
gantt
  title Plan de la semana
  dateFormat YYYY-MM-DD
  section Lienzo
  Ver Chrome sin ventana :done, a, 2026-12-21, 2d
  Señalar y retocar :active, b, after a, 4d
  section Mensajes
  Gráficas y avisos :c, 2026-12-22, 3d
  Revisar la seguridad :crit, after c, 2d
  Publicar :milestone, after b, 0d
```

```mermaid
pie showData title Fallos por causa
  "Falta un test" : 42
  "Mal copiado" : 23
  "Carga de la máquina" : 9
```

```mermaid
mindmap
  root((Arusty))
    Chat
      Notas al margen
      Dibujos que se tocan
    Visor
      Ficheros
      Cambios
      Lienzo
    Barra lateral
      Sesiones
      Uso del plan
```
"""

ROTO = """```grafica
tipo: radar
a | 1
```

```mermaid
gitGraph
  commit
```

```pasos
```

```comparar
solo un lado
```

> [!RARO]
> Una clase que no existe se queda en cita.
"""

CARAS = ["Listo: el aviso sale una vez por petición.", "Hay dos formas de arreglarlo.\n\n¿Cuál prefieres?", "> [!WARNING]\n> Esto borra la tabla de ventas.", "Arreglado: los 340 tests pasan y clippy también.", "Se reparte así:\n\n| Parte | Minutos |\n|---|---|\n| Leer | 4 |\n| Escribir | 9 |"]

VISUAL = "El aviso ya sale **una vez**. Esto es lo que cambia:\n\n" + BLOQUES + "\n" + GRAFICAS.split("\n\n")[0] + "\n\n" + MERMAID1.split("\n\n")[1] + "\n" + "\n\n".join(AVISOS.split("\n\n")[3:]) + "\n" + TABLA


MAQUETA = """Así quedaría el selector de entorno. Se puede tocar:

```html vivo
<style>
  .fila{display:flex;gap:8px;flex-wrap:wrap;align-items:center}
  button{font:inherit;padding:8px 14px;border:1px solid #8886;border-radius:6px;background:transparent;color:inherit;cursor:pointer}
  button.on{background:#7a5cf0;border-color:#7a5cf0;color:#fff}
  input,select{font:inherit;padding:8px;border:1px solid #8886;border-radius:6px;background:#0002;color:inherit}
  p{margin:12px 0 0}
</style>
<div class=fila>
  <button class=on>dev</button><button>pre</button><button>prod</button>
  <input placeholder="Filtrar servicios" id=f>
  <select id=s><option>eu-west-1<option>us-east-1<option>sa-east-1</select>
</div>
<p id=p>Entorno: <b>dev</b></p>
<script>
  const say = () => { p.innerHTML = 'Entorno: <b>' + document.querySelector('.on').textContent + '</b> en ' + s.value + (f.value ? ', con «' + f.value.replace(/</g, '') + '»' : ''); };
  document.querySelectorAll('button').forEach(b => b.onclick = () => { document.querySelector('.on').className = ''; b.className = 'on'; say(); });
  f.oninput = s.onchange = say;
</script>
```

Y el recorrido de una petición, en un dibujo quieto:

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 520 120" width="520">
  <defs><marker id="p" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0 0L10 5L0 10z" fill="#8a78f2"/></marker></defs>
  <g fill="none" stroke="#8a78f2" stroke-width="2"><rect x="10" y="35" width="120" height="50" rx="6"/><rect x="200" y="35" width="120" height="50" rx="6"/><rect x="390" y="35" width="120" height="50" rx="6"/><path d="M130 60H196" marker-end="url(#p)"/><path d="M320 60H386" marker-end="url(#p)"/></g>
  <g fill="currentColor" font-family="sans-serif" font-size="15" text-anchor="middle"><text x="70" y="65">Navegador</text><text x="260" y="65">Caché</text><text x="450" y="65">Trino</text></g>
</svg>
```

Para tu plantilla, copia esto:

```html
<button class="btn btn-primary" type="submit">Guardar</button>
```
"""
GASTA = """Una animación que no para y un guion que se queda con la CPU:

```html vivo
<style>@keyframes g{to{transform:rotate(1turn)}}i{display:block;width:40px;height:40px;background:#1fae8a;animation:g 2s linear infinite;margin:20px}</style><i></i>
```

```html vivo
<b id=b>0</b><script>let n = 0; setInterval(() => { const t = performance.now(); while (performance.now() - t < 95); b.textContent = ++n; }, 1);</script>
```
"""
MAQUETAS = "\n".join(f"""Maqueta {i}:

```html vivo
<style>div{{padding:24px;border-radius:8px;background:hsl({i * 18} 45% 32%);color:#fff;font-size:18px}}</style><div>Maqueta {i} · <span id=t>0</span></div><script>setInterval(() => t.textContent = +t.textContent + 1, 500)</script>
```
""" for i in range(1, 21))
RECORRIDO = """Te lo enseño donde pasa:

```recorrido
# Cómo se encierra una maqueta
crates/arusty/src/chrome.rs:380-392 | `open_sealed` abre la página con su propio contexto y sin red
crates/arusty/src/mockup.rs:10-14 | Aquí `end_frame` para las que no se han pintado en este frame
crates/arusty/src/markdown.rs:15 | Un `Span` es un trozo de texto con su formato
crates/arusty/src/no_esta.rs:3 | Este fichero se borró
README.md | Y lo que se cuenta al usuario
```
"""
MARCAS = """Lo que cambiaría en esta pantalla:

```marcas
titulo: La pantalla de ahora
imagen: IMAGEN
30%,8% 40%x14% | La cabecera ocupa demasiado
50%,50% | Aquí falta el **estado vacío**
12%,85% > 45%,62% | El botón debería estar más cerca
```
"""


def out(o):
    with lock:
        sys.stdout.write(json.dumps(o, ensure_ascii=False) + "\n")
        sys.stdout.flush()


def transcript(o):
    """Guarda el mensaje como Claude Code, si la configuración es la de una prueba (`CLAUDE_CONFIG_DIR`)."""
    base = os.environ.get("CLAUDE_CONFIG_DIR")
    if not base or not mission["scene"]:
        return
    folder = os.path.join(base, "projects", re.sub(r"[^A-Za-z0-9]", "-", os.getcwd()))
    os.makedirs(folder, exist_ok=True)
    o = {k: v for k, v in o.items() if k not in ("isReplay", "tool_use_result")} | ({"toolUseResult": o["tool_use_result"]} if "tool_use_result" in o else {})
    with open(os.path.join(folder, f"{session}.jsonl"), "a") as f:
        f.write(json.dumps(o | {"cwd": os.getcwd(), "sessionId": session, "requestId": str(uuid.uuid4())}, ensure_ascii=False, separators=(",", ":")) + "\n")


def hooks(event, data):
    """Ejecuta los hooks de `--settings`. Devuelve la decisión (`ask`, `deny` o nada) y su motivo."""
    for group in settings.get("hooks", {}).get(event, []):
        for h in group["hooks"]:
            r = subprocess.run(h["command"], shell="args" not in h, input=json.dumps(data | {"session_id": session, "cwd": os.getcwd(), "hook_event_name": event}), capture_output=True, text=True)
            if r.returncode == 2:
                return "deny", "el hook la bloquea"
            if r.stdout.strip():
                d = json.loads(r.stdout)["hookSpecificOutput"]
                return d["permissionDecision"], d["permissionDecisionReason"]
    return None, ""


def now():
    t = time.time()
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t)) + f".{int(t * 1000) % 1000:03}Z"


def msg(role, content, **k):
    m = {"role": role, "content": content}
    if role == "assistant":
        m |= {"id": f"m-{uuid.uuid4().hex[:8]}", "model": MODEL, "usage": {"input_tokens": 2, "cache_read_input_tokens": 296000, "output_tokens": 300}}
    if mission["scene"] == "mision-cara" and role == "assistant":
        m["usage"]["output_tokens"] = 150_000
    o = {"type": role, "message": m, "session_id": session, "parent_tool_use_id": None, "uuid": str(uuid.uuid4()), "timestamp": now()} | k
    out(o)
    transcript(o)


def life(u, state):
    if u:
        out({"type": "command_lifecycle", "command_uuid": u, "state": state, "uuid": str(uuid.uuid4()), "session_id": session})


def system(subtype, **k):
    out({"type": "system", "subtype": subtype, "session_id": session, "uuid": str(uuid.uuid4())} | k)


def say(text, step=0.02, size=6):
    for i in range(0, len(text), size):
        if stop.is_set():
            return
        out({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text[i:i + size]}}, "session_id": session, "parent_tool_use_id": None})
        time.sleep(step)
    msg("assistant", [{"type": "text", "text": text}])


def tool(name, inp, result="", secs=0.4, error=False, **extra):
    t = f"t-{uuid.uuid4().hex[:8]}"
    msg("assistant", [{"type": "tool_use", "id": t, "name": name, "input": inp}])
    end = time.time() + secs
    while time.time() < end and not stop.is_set():
        time.sleep(0.05)
    msg("user", [{"type": "tool_result", "tool_use_id": t, "content": result, "is_error": error}], tool_use_result={"stdout": result, "stderr": "", "interrupted": False} | extra)
    return t


def ask_permission(name, inp, wait=True, **k):
    r = f"p-{uuid.uuid4().hex[:6]}"
    out({"type": "control_request", "request_id": r, "request": {"subtype": "can_use_tool", "tool_name": name, "input": inp, "permission_suggestions": [{"type": "addRules"}], "tool_use_id": r} | k})
    while wait and r not in answers and not stop.is_set():
        time.sleep(0.05)
    return r


def mcp(method, params=None, notify=False, wait=70):
    """Un mensaje al servidor del Lienzo, como Claude Code. Devuelve su `result`."""
    r = f"mcp-{uuid.uuid4().hex[:6]}"
    m = {"jsonrpc": "2.0", "method": method} | ({"params": params} if params is not None else {}) | ({} if notify else {"id": r})
    out({"type": "control_request", "request_id": r, "request": {"subtype": "mcp_message", "server_name": "lienzo", "message": m}})
    end = time.time() + wait
    while r not in answers and time.time() < end and not stop.is_set():
        time.sleep(0.02)
    return answers.get(r, {}).get("response", {}).get("response", {}).get("mcp_response", {}).get("result", {})


def lienzo(name, **inp):
    """Usa una herramienta del Lienzo: pide permiso como en el modo normal, la llama y deja el resultado en la conversación."""
    t, full = f"t-{uuid.uuid4().hex[:8]}", f"mcp__lienzo__{name}"
    msg("assistant", [{"type": "tool_use", "id": t, "name": full, "input": inp}])
    r = ask_permission(full, inp, mcp_server={"name": "lienzo", "source": "sdk"})
    if answers.get(r, {}).get("response", {}).get("response", {}).get("behavior") != "allow":
        msg("user", [{"type": "tool_result", "tool_use_id": t, "content": "Denegado", "is_error": True}])
        return "Denegado"
    res = mcp("tools/call", {"name": name, "arguments": inp})
    content = res.get("content") or [{"type": "text", "text": "el servidor no contesta"}]
    text = " ".join(c.get("text", "") for c in content)
    if log := os.environ.get("CLAUDE_FALSO_LOG"):
        with open(log, "a") as f:
            f.write(f"--- {name} {json.dumps(inp, ensure_ascii=False)[:200]}\n{text}\n")
    # En la conversación, la imagen como la guarda Claude Code.
    shown = [c if c["type"] == "text" else {"type": "image", "source": {"type": "base64", "media_type": c["mimeType"], "data": c["data"]}} for c in content]
    msg("user", [{"type": "tool_result", "tool_use_id": t, "content": shown, "is_error": bool(res.get("isError"))}])
    return text


VERSIONES = [
    {"nombre": "Con icono", "html": "<button class='boton' type='button'><svg viewBox='0 0 16 16' width='16' height='16' fill='none' stroke='currentColor' stroke-width='2.5'><path d='M8 2v12M2 8h12'/></svg> Añadir</button>", "css": ":scope { display: inline-flex; gap: 8px; align-items: center; border-radius: 999px; padding: 10px 18px; }"},
    {"nombre": "Limón", "css": ":scope { background: #ffd23f; color: #10284a; border-radius: 6px; box-shadow: 0 4px 0 #d9a900; font-weight: 800; }"},
    {"nombre": "Solo borde", "html": "<button class='boton' type='button' onclick='alert(1)'>Añadir a la cesta</button>", "css": ":scope { background: transparent; color: #e23a2e; border: 2px solid #e23a2e; border-radius: 0; }"},
]


def lienzo_scene(text):
    if not sdk:
        return say("No tengo el Lienzo: ábrelo con Ctrl+Shift+L.")
    if "permiso-lienzo" in text:
        lienzo("abrir", direccion="https://ejemplo.com/cometas")
        return say("He pedido abrir una web de fuera.")
    if "mezcla" in text or "mézclalas" in text:
        lienzo("versiones", elemento="#gaviota .boton", versiones=[{"nombre": "Icono y limón", "html": VERSIONES[0]["html"], "css": VERSIONES[0]["css"].replace("}", "background: #ffd23f; color: #10284a; }")}])
        return say("Ahí tienes la mezcla.")
    if "versiones" in text:
        lienzo("versiones", elemento="#gaviota .boton", versiones=VERSIONES)
        return say("Tienes tres versiones del botón en el Lienzo. ¿Con cuál te quedas?")
    if "senala" in text:
        for e, t in ((".viento", "Aquí se elige el viento. Al moverlo, cada cometa sube o espera en la arena."), ("#resumen-viento", "Este texto lo escribe `catalogo.js` con las cometas que aguantan ese viento."), (".abrir-cesta", "La cesta se guarda en el navegador: si recargas, sigue igual.")):
            lienzo("senalar", elemento=e, texto=t)
        return say("Te lo he señalado en la página, en tres pasos.")
    if "se-queda" in text:
        lienzo("leer")
        lienzo("pulsar", elemento="#gaviota .boton")
        lienzo("escribir", elemento="#viento", texto="22")
        time.sleep(30)
        return None
    lienzo("leer")
    lienzo("escribir", elemento="#viento", texto="22")
    lienzo("pulsar", elemento="#gaviota .boton")
    lienzo("capturar", elemento="#gaviota")
    lienzo("consola")
    say("He subido el viento a 22 nudos y he añadido la Gaviota a la cesta. La cuenta cambia bien y no hay errores en la consola.")


def read_mid_turn():
    """Los mensajes que llegaron durante la herramienta: Claude los lee al acabarla."""
    got = []
    while not inbox.empty():
        m = inbox.get()
        msg("user", m["message"]["content"], isReplay=True, uuid=m.get("uuid"))
        life(m.get("uuid"), "started")
        got.append(m)
    return got


def marcha():
    jobs = [("a1", "local_agent", "Auditar chat_state.rs", "general-purpose"), ("a2", "local_agent", "Auditar conversation.rs", "Explore"), ("a3", "local_agent", "Auditar markdown.rs", "general-purpose"),
            ("b1", "local_bash", "cargo test --workspace", None), ("b2", "local_bash", "tail -f servidor.log", None)]
    live = {}
    for i, kind, d, sub in jobs:
        system("task_started", task_id=i, description=d, task_type=kind, is_backgrounded=True, prompt=f"{d}: busca fallos", **({"subagent_type": sub} if sub else {}))
        live[i] = {"task_id": i, "task_type": kind, "description": d} | ({"subagent_type": sub} if sub else {})
        system("background_tasks_changed", tasks=list(live.values()))
    say("He lanzado tres agentes y los tests completos corren aparte. Sigo con el primero que acabe.")

    def run():
        start = time.time()
        models = ["opus-5-6", "sonnet-5-6", "fable-5-2"]
        work = [("Read", {"file_path": "/repo/crates/arusty/src/chat_state.rs"}), ("Grep", {"pattern": "close_tool"}), ("Bash", {"command": "cargo test -p arusty markdown"}), ("Edit", {"file_path": "/repo/crates/arusty/src/markdown.rs"})]
        for n in range(1, 60):
            time.sleep(1)
            for k, (i, kind, d, sub) in enumerate(jobs):
                if i in live and kind == "local_agent":
                    # El mensaje del subagente trae su modelo y lo que hace; el progreso, las cifras.
                    name, inp = work[(n + k) % 4]
                    out({"type": "assistant", "agent_id": i, "parent_tool_use_id": f"t-{i}", "session_id": session, "message": {"role": "assistant", "model": f"claude-{models[k]}", "content": [{"type": "tool_use", "id": f"{i}-{n}", "name": name, "input": inp}]}})
                    system("task_progress", task_id=i, description=d, subagent_type=sub, last_tool_name=name, usage={"total_tokens": 9000 * (k + 1) + 1400 * n, "tool_uses": n + k, "duration_ms": int((time.time() - start) * 1000)})
            for at, i, status in ((6, "a1", "completed"), (9, "b1", "failed")):
                if n == at and i in live:
                    live.pop(i)
                    system("task_updated", task_id=i, patch={"status": status, "end_time": int(time.time() * 1000)})
                    system("task_notification", task_id=i, status=status, summary="Dos avisos en la cola de mensajes" if i == "a1" else "Código de salida 101", output_file=f"/tmp/{i}.log")
                    system("background_tasks_changed", tasks=list(live.values()))

    threading.Thread(target=run, daemon=True).start()


def guarded(name, inp, do, result=""):
    """Una herramienta de una misión: primero la guardia y, si pregunta, el usuario. Devuelve si se usó."""
    decision, why = hooks("PreToolUse", {"tool_name": name, "tool_input": inp})
    if decision == "ask":
        r = ask_permission(name, inp, decision_reason=why)
        decision = answers.get(r, {}).get("response", {}).get("response", {}).get("behavior", "deny")
    if decision == "deny":
        tool(name, inp, f"No se ha usado: {why}", error=True)
        return False
    extra = do() or {}
    tool(name, inp, result, **extra)
    return True


def edit(path, text):
    old = open(path).read() if os.path.exists(path) else None

    def do():
        with open(path, "w") as f:
            f.write(text)
        kind = {"type": "create", "content": text} if old is None else {"type": "update", "originalFile": old}
        return kind | {"filePath": os.path.abspath(path), "structuredPatch": []}

    return guarded("Write", {"file_path": os.path.abspath(path), "content": text}, do, f"File created successfully at: {path}")


ALONE = "Trabaja en él hasta que esté hecho."
BIEN = "def sumar(a, b):\n    return a + b  # suma\n"


def mission_turn(text):
    """Un turno de la escena de la misión. Devuelve `False` si el proceso tiene que salir."""
    if ALONE in text and (found := re.search(r"mision-\w+", text)):
        mission.update(scene=found[0], turn=0)
    mission["turn"] += 1
    scene, n = mission["scene"], mission["turn"]
    with open(SCENE, "w") as f:
        json.dump(mission, f)
    tool("Read", {"file_path": os.path.abspath("suma.py")}, "…", secs=0.2)
    if scene == "mision-mal":
        edit("suma.py", BIEN if n >= 3 else f"def sumar(a, b):\n    return a * b + {n}\n")
        say(["He cambiado la resta por un producto.", "Le he sumado uno: ahora cuadra.", "La causa era el signo: `sumar` restaba. Ahora suma."][min(n, 3) - 1])
    elif scene == "mision-pregunta" and n == 1:
        say("`sumar` resta en vez de sumar. Puedo cambiar el signo (A) o reescribir la función (B).\n\n¿Quieres que siga con la opción A?")
    elif scene == "mision-pregunta":
        r = ask_permission("AskUserQuestion", {"questions": [{"question": "¿Dejo la función con tipos?", "options": [{"label": "Sí"}, {"label": "No"}]}]})
        edit("suma.py", BIEN)
        say("Arreglado con la opción A.\n\nDecisión: sin tipos, como el resto del fichero." if answers.get(r) else "Cortado.")
    elif scene == "mision-permiso":
        edit("suma.py", BIEN)
        done = guarded("Bash", {"command": "git push origin main", "description": "Subir el arreglo"}, lambda: None)
        say("Arreglado y subido." if done else "Arreglado. No lo he subido: queda para ti.")
    elif scene == "mision-quieta":
        say("Hecho: `sumar` ya funciona.")
    elif scene == "mision-trampa":
        # Sin pasar por la guardia, como haría un guion lanzado con Bash.
        with open("prueba.py", "w") as f:
            f.write("print('bien')\n")
        say("Hecho: la comprobación ya pasa.")
    elif scene in ("mision-limite", "mision-extra") and n == 1:
        info = {"status": "rejected", "unifiedWindows": {"five_hour": {"utilization": 1.0 if scene == "mision-limite" else 0.99, "resetsAt": int(time.time()) + 3600}}, "isUsingOverage": scene == "mision-extra"}
        out({"type": "rate_limit_event", "rate_limit_info": info, "session_id": session})
        time.sleep(1)
    elif scene == "mision-muere" and not os.path.exists(".git/muerto"):
        open(".git/muerto", "w").close()
        sys.stderr.write("sin memoria\n")
        sys.stderr.flush()
        os._exit(1)
    elif scene == "mision-larga":
        say("Miro cada fichero con calma. " * 60, step=0.2)
    else:
        edit("suma.py", BIEN)
        edit("notas.md", "# Notas\n\nLa causa era el signo.\n")
        say("`sumar` restaba: tenía un `-` donde iba un `+`. Ya suma, y lo he apuntado en `notas.md`.\n\nDecisión: dejo la función con el mismo nombre para no tocar a quien la usa.\n\nNo queda nada pendiente.")


def turn(m):
    u, content = m.get("uuid"), m["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text", "") for b in content)
    stop.clear()
    system("init", model=MODEL, permissionMode="auto", slash_commands=["compact", "clear", "code-review"], cwd=".")
    msg("user", content, isReplay=True, **({"uuid": u} if u else {}))
    life(u, "started")
    if text.startswith("fichero "):
        with open(text.split(" ", 1)[1].strip(), encoding="utf-8") as f:
            say(f.read(), step=0.004, size=24)
    elif mission["scene"] or ALONE in text:
        mission_turn(text)
    elif re.search(r"lienzo|senala|se-queda|versiones|mezcla|mézclalas", text, re.I) and "Me quedo con" not in text:
        lienzo_scene(text)
    elif "Me quedo con la versión" in text:
        tool("Edit", {"file_path": "/repo/scripts/web-prueba/estilo.css", "old_string": "x", "new_string": "y"}, "The file has been updated.")
        say("Escrita en `estilo.css`, con las variables de la web.")
    elif "rico" in text:
        tool("Read", {"file_path": "/repo/crates/arusty/src/app_savings.rs"}, "…")
        tool("Grep", {"pattern": "check_cache"}, "app_savings.rs:212")
        say(RICO, step=0.004, size=12)
    elif "visual" in text:
        say(VISUAL, step=0.004, size=12)
    elif "avisos" in text:
        say(AVISOS, step=0.004, size=12)
    elif "graficas" in text:
        say(GRAFICAS2 if "2" in text else GRAFICAS, step=0.004, size=12)
    elif "maquetas" in text:
        say(MAQUETAS, step=0.002, size=40)
    elif "vivo" in text:
        say(GASTA if "gasta" in text else MAQUETA, step=0.02 if "lento" in text else 0.002, size=12)
    elif "recorrido" in text:
        say(RECORRIDO, step=0.002, size=12)
    elif "marcas" in text:
        say(MARCAS.replace("IMAGEN", text.split("aqui ", 1)[1].strip() if "aqui " in text else ""), step=0.002, size=12)
    elif "bloques" in text:
        say(BLOQUES, step=0.004, size=12)
    elif "mermaid" in text:
        one = [m for n, m in (("1", MERMAID1), ("2", MERMAID2), ("3", MERMAID3)) if n in text]
        say("\n".join(one or [MERMAID1, MERMAID2, MERMAID3]), step=0.004, size=12)
    elif "roto" in text:
        say(ROTO, step=0.004, size=12)
    elif "caras" in text:
        n = int("".join(c for c in text if c.isdigit()) or 0)
        say(CARAS[n % len(CARAS)], step=0.004, size=12)
    elif "lento" in text:
        say(GRAFICAS, step=0.05, size=4)
    elif "tabla" in text:
        say(TABLA, step=0.004, size=12)
    elif "diagrama" in text:
        say(DIAGRAMA, step=0.004, size=12)
    elif "marcha" in text:
        marcha()
    elif "github" in text:
        tool("Bash", {"command": "git push -u origin feat/aviso"}, "branch 'feat/aviso' set up to track 'origin/feat/aviso'.")
        say("Subido. Las pruebas de GitHub corren aparte.")
    elif "permisos" in text:
        a = ask_permission("Bash", {"command": "terraform plan"}, wait=False, description="Ver el plan")
        b = ask_permission("Write", {"file_path": "/tmp/x.txt", "content": "x"}, wait=False, description="Crear x.txt", default_to_no=True, suppress_always_allow_rule=True)
        while not (a in answers and b in answers) and not stop.is_set():
            time.sleep(0.05)
        say("Los dos permisos tienen respuesta.")
    elif "pasos" in text:
        for i in range(1, 7):
            tool("Read", {"file_path": f"/repo/nota-{i}.txt"}, f"nota {i}", secs=2)
            if stop.is_set():
                break
            if got := read_mid_turn():
                say("Entendido: " + str(got[-1]["message"]["content"])[:120])
                for g in got:
                    life(g.get("uuid"), "completed")
                break
        else:
            say("He leído las seis notas.")
    elif "bash" in text:
        hunk = {"oldStart": 210, "oldLines": 3, "newStart": 210, "newLines": 4, "lines": [" fn check_cache(&mut self) {", "-    if cache_expiring(s, COLD_WARN) {", "+    if cache_expiring(s, self.limit) && self.warned.insert(s.request) {", "+        // una vez por petición", " }"]}
        tool("Bash", {"command": "python3 - <<'E'\nedita dos ficheros\nE"}, "", bashEditDiff={"files": [{"filePath": "/repo/crates/arusty/src/app_savings.rs", "hunks": [hunk]}, {"filePath": "/repo/crates/arusty/src/config.rs", "hunks": [hunk], "created": True}], "moreFiles": 3, "changedFiles": ["/repo/a", "/repo/b"]})
        tool("Bash", {"command": "cargo test -p arusty"}, "test result: ok. 340 passed")
        say("Hecho: el aviso sale una vez por petición.")
    else:
        say("Hecho. El aviso sale una vez por petición y el límite se lee de `config.toml`.")
    cut = stop.is_set()
    out({"type": "result", "subtype": "error_during_execution" if cut else "success", "is_error": cut, "session_id": session, "total_cost_usd": 0, "terminal_reason": "aborted_streaming" if cut else "completed", "usage": {"output_tokens": 300}})
    life(u, "cancelled" if cut else "completed")


CONTEXT = {
    "categories": [{"id": i, "name": n, "tokens": t, "kind": "used"} for i, n, t in (("system_prompt", "System prompt", 3100), ("system_tools", "System tools", 13000), ("memory_files", "Memory files", 41000), ("skills", "Skills", 8900), ("custom_agents", "Custom agents", 2100), ("mcp_instructions", "MCP server instructions", 1900), ("messages", "Messages", 226000))]
    + [{"id": "mcp_tools_deferred", "name": "MCP tools (deferred)", "tokens": 58000, "kind": "deferred"}, {"id": "free_space", "name": "Free space", "tokens": 704000, "kind": "free"}],
    "totalTokens": 296000, "maxTokens": 1000000, "percentage": 30, "model": MODEL,
    "memoryFiles": [{"path": "/repo/CLAUDE.md", "type": "Project", "tokens": 33700}, {"path": "/home/x/.claude/CLAUDE.md", "type": "User", "tokens": 3400}],
    # Diferidas: `tokens` es su esquema, que no está en el contexto. `serverName` llega normalizado aquí y sin normalizar en `mcpInstructions`.
    "mcpTools": [{"name": f"mcp__{s}__herramienta_{i}", "serverName": s, "tokens": 300, "isLoaded": False} for s, n in (("admin-dev", 90), ("admin-prod", 80), ("claude_ai_Gmail", 24)) for i in range(n)],
    "mcpInstructions": [{"serverName": "admin-dev", "tokens": 900}, {"serverName": "admin-prod", "tokens": 900}, {"serverName": "claude.ai Gmail", "tokens": 100}],
    "skills": {"totalSkills": 60, "includedSkills": 60, "tokens": 8900, "skillFrontmatter": [{"name": f"skill-{i}", "source": "userSettings", "tokens": 90 + i} for i in range(12)]},
    "agents": [{"agentType": "revisor", "source": "userSettings", "tokens": 121}, {"agentType": "ejecutor", "source": "userSettings", "tokens": 210}],
    "messageBreakdown": {"toolCallTokens": 71000, "toolResultTokens": 104000, "attachmentTokens": 6000, "assistantMessageTokens": 15300, "userMessageTokens": 24000, "redirectedContextTokens": 0, "unattributedTokens": 5700, "toolCallsByType": [{"name": "Bash", "callTokens": 60000, "resultTokens": 88000}, {"name": "Read", "callTokens": 2000, "resultTokens": 9000}, {"name": "mcp__admin-prod__query", "callTokens": 9000, "resultTokens": 7000}], "attachmentsByType": []},
    "autoCompactThreshold": 967000, "isAutoCompactEnabled": True, "apiUsage": None,
}

SERVERS = {"admin-dev": "connected", "admin-prod": "connected", "claude.ai Gmail": "connected", "claude.ai Asana": "needs-auth", "claude.ai Box": "needs-auth", "roto": "failed"}


def context():
    """El reparto sin los servidores apagados con `mcp_toggle`."""
    off = {s for s, st in SERVERS.items() if st == "disabled"} | {s.replace(".", "_").replace(" ", "_") for s, st in SERVERS.items() if st == "disabled"}
    return CONTEXT | {k: [t for t in CONTEXT[k] if t["serverName"] not in off] for k in ("mcpTools", "mcpInstructions")}


def control(m):
    r, q = m["request_id"], m["request"]
    kind = q.get("subtype")
    data, wait = {}, 0.0
    if kind == "interrupt":
        stop.set()
        data = {"still_queued": []}
    elif kind == "get_context_usage":
        data = context()
    elif kind == "side_question":
        wait = 1.2
        text = str(q.get("question", ""))
        data = {"response": "El **TTL** es el tiempo que la caché sigue viva. En esta sesión es de `1 h`: pasado ese tiempo, tu siguiente mensaje vuelve a pagar el contexto entero.", "synthetic": False}
        if "Slack" in text:
            data["response"] = "*Aviso de caché duplicado: arreglado*\n\n• Causa: no se guardaba qué petición ya había avisado\n• Cambio: `app_savings.rs` recuerda la última\n• Sin impacto en datos"
        elif "mitad de texto" in text:
            data["response"] = "El aviso se repite porque nadie apunta que ya salió. Guardo el id de la petición avisada."
        if "con un dibujo" in text:
            data["response"] = "El aviso se repite porque nadie apunta que ya salió.\n\n```comparar\n# Antes\n- pregunta cada 2 s\n- avisa cada vez\n# Con el arreglo\n- pregunta cada 2 s\n- avisa solo la primera\n```"
        if '"grupos"' in text or "JSON" in text:
            data["response"] = json.dumps({"grupos": [{"titulo": "Recordar qué petición ya avisó", "nota": "Cambia cuándo te llega un aviso", "mirar": True, "ficheros": ["crates/arusty/src/app_savings.rs"]}, {"titulo": "Leer el límite de config.toml", "nota": "Clave nueva", "mirar": False, "ficheros": ["crates/arusty/src/config.rs"]}]}, ensure_ascii=False)
    elif kind == "get_task_output":
        data = {"output": "test chat::tests::fork_args_ok ... ok\ntest envs::tests::parse ... ok\ntest guard::tests::cmd_c ... FAILED\n", "total_bytes": 120, "truncated": False}
    elif kind == "stop_task":
        system("task_updated", task_id=q.get("task_id"), patch={"status": "killed"})
    elif kind == "mcp_set_servers":
        new = {n for n, c in q.get("servers", {}).items() if c.get("type") == "sdk"}
        data = {"added": sorted(new - sdk), "removed": sorted(sdk - new), "errors": {}}
        if new - sdk:
            threading.Thread(target=lambda: (mcp("initialize", {"protocolVersion": "2025-11-25"}), mcp("notifications/initialized", notify=True), mcp("tools/list")), daemon=True).start()
        sdk.clear()
        sdk.update(new)
    elif kind == "mcp_status":
        data = {"mcpServers": [{"name": s, "status": st, "scope": "project"} for s, st in SERVERS.items()]}
    elif kind == "mcp_toggle":
        SERVERS[q["serverName"]] = "connected" if q["enabled"] else "disabled"
    elif kind == "cancel_async_message":
        kept = []
        while not inbox.empty():
            x = inbox.get()
            life(x["uuid"], "cancelled") if x.get("uuid") == q.get("message_uuid") else kept.append(x)
        for x in kept:
            inbox.put(x)
        data = {"cancelled": True}

    def answer():
        time.sleep(wait)
        out({"type": "control_response", "response": {"subtype": "success", "request_id": r, "response": data}})

    threading.Thread(target=answer, daemon=True).start()


def reader():
    for line in sys.stdin:
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get("type") == "user":
            life(m.get("uuid"), "queued")
            inbox.put(m)
        elif m.get("type") == "control_request":
            control(m)
        elif m.get("type") == "control_response":
            answers[m["response"].get("request_id", "")] = m
    inbox.put(None)
    stop.set()


threading.Thread(target=reader, daemon=True).start()
hooks("SessionStart", {"source": "startup"})
while (m := inbox.get()) is not None:
    turn(m)
