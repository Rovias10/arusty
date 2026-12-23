#!/usr/bin/env python3
"""Claude falso para probar y capturar el chat sin gastar tokens: habla `stream-json` como Claude Code 2.1.354.

Contesta las peticiones de control (`get_context_usage`, `side_question`, `get_task_output`, `stop_task`, `mcp_toggle`,
`mcp_status`, `cancel_async_message`, `interrupt`…) y lee los mensajes que llegan a mitad de turno. El texto del mensaje
elige la escena:
  rico      respuesta con tabla de cinco columnas, código, diagrama, detalles plegados y tres preguntas numeradas
  tabla     tabla de siete columnas con números y unidades
  diagrama  diagrama con decisiones y vuelta atrás, y detalles anidados
  marcha    tres agentes y dos órdenes en segundo plano que avanzan; uno acaba a los 6 s y otro falla a los 9 s
  github    un `git push` que acaba bien: el chat vigila las pruebas (con `scripts/gh-falso` delante en el PATH)
  permisos  dos permisos a la vez
  pasos     seis herramientas seguidas, una cada 2 s: para escribir a mitad de turno
  bash      una orden de Bash que cambia dos ficheros (`bashEditDiff`)
  otro      un párrafo corto
Uso: ARUSTY_CLAUDE=$PWD/scripts/claude-falso.py ARUSTY_CHAT=<id> ARUSTY_CHAT_ENVIAR=rico scripts/probar.sh
"""
import json
import queue
import sys
import threading
import time
import uuid

args = sys.argv[1:]
session = next((args[i + 1] for i, a in enumerate(args[:-1]) if a in ("--session-id", "--resume")), "falso")
MODEL = "claude-opus-5-6"
inbox, asks, lock = queue.Queue(), queue.Queue(), threading.Lock()
answers: dict[str, dict] = {}
stop = threading.Event()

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


def out(o):
    with lock:
        sys.stdout.write(json.dumps(o, ensure_ascii=False) + "\n")
        sys.stdout.flush()


def now():
    return time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime())


def msg(role, content, **k):
    m = {"role": role, "content": content}
    if role == "assistant":
        m |= {"id": f"m-{uuid.uuid4().hex[:8]}", "model": MODEL, "usage": {"input_tokens": 2, "cache_read_input_tokens": 296000, "output_tokens": 300}}
    out({"type": role, "message": m, "session_id": session, "parent_tool_use_id": None, "uuid": str(uuid.uuid4()), "timestamp": now()} | k)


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


def turn(m):
    u, content = m.get("uuid"), m["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text", "") for b in content)
    stop.clear()
    system("init", model=MODEL, permissionMode="auto", slash_commands=["compact", "clear", "code-review"], cwd=".")
    msg("user", content, isReplay=True, **({"uuid": u} if u else {}))
    life(u, "started")
    if "rico" in text:
        tool("Read", {"file_path": "/repo/crates/arusty/src/app_savings.rs"}, "…")
        tool("Grep", {"pattern": "check_cache"}, "app_savings.rs:212")
        say(RICO, step=0.004, size=12)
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
        if '"grupos"' in text or "JSON" in text:
            data["response"] = json.dumps({"grupos": [{"titulo": "Recordar qué petición ya avisó", "nota": "Cambia cuándo te llega un aviso", "mirar": True, "ficheros": ["crates/arusty/src/app_savings.rs"]}, {"titulo": "Leer el límite de config.toml", "nota": "Clave nueva", "mirar": False, "ficheros": ["crates/arusty/src/config.rs"]}]}, ensure_ascii=False)
    elif kind == "get_task_output":
        data = {"output": "test chat::tests::fork_args_ok ... ok\ntest envs::tests::parse ... ok\ntest guard::tests::cmd_c ... FAILED\n", "total_bytes": 120, "truncated": False}
    elif kind == "stop_task":
        system("task_updated", task_id=q.get("task_id"), patch={"status": "killed"})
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
while (m := inbox.get()) is not None:
    turn(m)
