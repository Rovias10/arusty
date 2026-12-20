#!/usr/bin/env python3
"""Agente ACP falso para probar el chat sin gastar tokens: habla ACP v1 (JSON-RPC 2.0, una línea por mensaje).

- `initialize`: anuncia `loadSession` e imágenes.
- `session/new`: sesión `acp-falso-1` con modos y modelo; después, las órdenes `/`.
- `session/load`: reenvía un historial corto (dos mensajes, una herramienta) como `session/update`.
- `session/prompt`: razonamiento, una herramienta (`tool_call` y `tool_call_update`) y el texto en `--trozos` trozos,
  uno cada `--pausa` segundos. Si el mensaje dice «permiso», antes pide permiso para una edición con `diff`.
  Tras `session/cancel` acaba con `stopReason: "cancelled"`.
Uso: ARUSTY_CODEX_ACP=scripts/acp-falso.py … (o `scripts/acp-falso.py --trozos 300 --pausa 0.03`).
"""
import json
import queue
import sys
import threading
import time

args = sys.argv[1:]
TROZOS = int(args[args.index("--trozos") + 1]) if "--trozos" in args else 300
PAUSA = float(args[args.index("--pausa") + 1]) if "--pausa" in args else 0.03

MODES = {"currentModeId": "auto", "availableModes": [
    {"id": "read-only", "name": "Solo lectura"}, {"id": "auto", "name": "Auto"}, {"id": "full-access", "name": "Acceso total"}]}
model = "falso-1"

inbox = queue.Queue()
answers = {}
next_id = 0


# UTF-8 como el `codex-acp` de node: en Windows, con una tubería, Python usaría la codificación de la consola (cp1252).
sys.stdin.reconfigure(encoding="utf-8")
sys.stdout.reconfigure(encoding="utf-8")


def read_stdin():
    for line in sys.stdin:
        try:
            inbox.put(json.loads(line))
        except ValueError:
            pass
    inbox.put(None)


def send(msg):
    sys.stdout.write(json.dumps(dict(jsonrpc="2.0", **msg), ensure_ascii=False) + "\n")
    sys.stdout.flush()


def config():
    return [{"id": "model", "name": "Modelo", "category": "model", "type": "select", "currentValue": model,
             "options": [{"value": "falso-1", "name": "Falso 1"}, {"value": "falso-2", "name": "Falso 2"}]}]


def update(session, u):
    send({"method": "session/update", "params": {"sessionId": session, "update": u}})


def text(kind, t):
    return {"sessionUpdate": kind, "content": {"type": "text", "text": t}}


def request(method, params):
    global next_id
    next_id += 1
    send({"id": next_id, "method": method, "params": params})
    return next_id


cancelled = False


def pump(block=False):
    """Atiende lo que haya llegado. Devuelve False si se cerró la entrada."""
    global cancelled
    while True:
        try:
            msg = inbox.get(block=block)
        except queue.Empty:
            return True
        if msg is None:
            return False
        if "method" not in msg:
            answers[msg.get("id")] = msg
        elif msg["method"] == "session/cancel":
            cancelled = True
        else:
            handle(msg)
        if not block:
            continue
        return True


def prompt(msg):
    global cancelled
    cancelled = False
    session = msg["params"]["sessionId"]
    said = " ".join(b.get("text", "") for b in msg["params"]["prompt"])
    update(session, text("agent_thought_chunk", "Pienso en el mensaje."))
    if "permiso" in said:
        diff = {"type": "diff", "path": "/tmp/acp-falso.txt", "oldText": "uno\n", "newText": "uno\ndos\n"}
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "t-edit", "title": "Editar /tmp/acp-falso.txt",
                         "kind": "edit", "status": "pending", "content": [diff]})
        rid = request("session/request_permission", {"sessionId": session, "toolCall": {
            "toolCallId": "t-edit", "title": "Editar /tmp/acp-falso.txt", "kind": "edit"}, "options": [
            {"optionId": "si", "name": "Permitir", "kind": "allow_once"},
            {"optionId": "siempre", "name": "Permitir siempre", "kind": "allow_always"},
            {"optionId": "no", "name": "Rechazar", "kind": "reject_once"}]})
        while rid not in answers:
            if not pump(block=True):
                return
        outcome = answers.pop(rid).get("result", {}).get("outcome", {})
        ok = outcome.get("outcome") == "selected" and outcome.get("optionId") in ("si", "siempre")
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "t-edit",
                         "status": "completed" if ok else "failed", "content": [diff]})
        if outcome.get("outcome") == "cancelled":
            send({"id": msg["id"], "result": {"stopReason": "cancelled"}})
            return
    update(session, {"sessionUpdate": "tool_call", "toolCallId": "t-ls", "title": "ls", "kind": "execute",
                     "status": "in_progress", "rawInput": {"command": ["ls"]}})
    update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "t-ls", "status": "completed",
                     "content": [{"type": "content", "content": {"type": "text", "text": "a.txt\nb.txt"}}]})
    for i in range(TROZOS):
        pump()
        if cancelled:
            send({"id": msg["id"], "result": {"stopReason": "cancelled"}})
            return
        update(session, text("agent_message_chunk", f"palabra{i} "))
        time.sleep(PAUSA)
    send({"id": msg["id"], "result": {"stopReason": "end_turn"}})


def handle(msg):
    global model
    method, mid, p = msg["method"], msg.get("id"), msg.get("params", {})
    if method == "initialize":
        send({"id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": True, "promptCapabilities": {"image": True}}, "authMethods": []}})
    elif method == "session/new":
        send({"id": mid, "result": {"sessionId": "acp-falso-1", "modes": MODES, "configOptions": config()}})
        update("acp-falso-1", {"sessionUpdate": "available_commands_update", "availableCommands": [
            {"name": "compact", "description": "Compacta"}, {"name": "review", "description": "Revisa"}]})
    elif method == "session/load":
        s = p["sessionId"]
        update(s, text("user_message_chunk", "hola"))
        update(s, text("agent_message_chunk", "Hola, "))
        update(s, text("agent_message_chunk", "¿qué tal?"))
        update(s, {"sessionUpdate": "tool_call", "toolCallId": "h1", "title": "Leer a.txt", "kind": "read",
                   "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "x"}}]})
        update(s, text("user_message_chunk", "adiós"))
        update(s, text("agent_message_chunk", "Adiós."))
        send({"id": mid, "result": {"modes": MODES, "configOptions": config()}})
    elif method == "session/prompt":
        prompt(msg)
    elif method == "session/set_mode":
        send({"id": mid, "result": {}})
        update(p["sessionId"], {"sessionUpdate": "current_mode_update", "currentModeId": p["modeId"]})
    elif method == "session/set_config_option":
        model = p["value"]
        send({"id": mid, "result": {"configOptions": config()}})
    elif mid is not None:
        send({"id": mid, "error": {"code": -32601, "message": f"Método no encontrado: {method}"}})


threading.Thread(target=read_stdin, daemon=True).start()
while pump(block=True):
    pass
