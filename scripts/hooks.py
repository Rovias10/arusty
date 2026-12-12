#!/usr/bin/env python3
"""Añade (o quita con --quitar) los hooks de Óxido en Claude Code y en Codex.

Cada hook ejecuta `oxido hook <agente>`, que solo observa: sale siempre con 0 y sin escribir nada.
En Claude Code añade además dos órdenes que sí responden: `oxido guardia` (`PreToolUse` de `Bash`: pide preguntar
antes de las órdenes de `guardia.toml`) y `oxido contexto` (`SessionStart`: dice a Claude en qué entorno trabaja).
Los hooks que ya hubiera (aws_guard, rtk…) no se tocan. La primera vez guarda una copia
`<fichero>.antes-de-oxido` de cada configuración. Se puede ejecutar varias veces: no duplica nada.

Uso: python3 -I scripts/hooks.py [--quitar]
"""

import json
import os
import shutil
import sys
import tempfile

HOME = os.path.expanduser("~")
OXIDO = os.path.join(HOME, ".local/bin/oxido")

TARGETS = {
    "claude": (
        os.path.join(HOME, ".claude/settings.json"),
        ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure", "PermissionRequest", "Notification", "Stop", "StopFailure", "SessionEnd", "PreCompact", "SubagentStart", "SubagentStop"],
    ),
    "codex": (
        os.path.join(HOME, ".codex/hooks.json"),
        ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "Stop", "SessionEnd"],
    ),
}


# Órdenes de Óxido que responden: (evento, matcher o None, subcomando). Solo Claude Code.
EXTRA = {
    "claude": [("PreToolUse", "Bash", "guardia"), ("SessionStart", None, "contexto")],
    "codex": [],
}

OURS = ("oxido hook", "oxido guardia", "oxido contexto")


def is_ours(group):
    return any(o in h.get("command", "") for h in group.get("hooks", []) for o in OURS)


def group(command, matcher=None):
    g = {"matcher": matcher} if matcher else {}
    g["hooks"] = [{"type": "command", "command": command, "timeout": 5}]
    return g


def update(path, agent, events, remove):
    data = json.load(open(path)) if os.path.exists(path) else {}
    backup = path + ".antes-de-oxido"
    if os.path.exists(path) and not os.path.exists(backup):
        shutil.copy2(path, backup)
    hooks = data.setdefault("hooks", {})
    changed = 0
    extra = EXTRA[agent]
    for event in dict.fromkeys(events + [e for e, _, _ in extra]):
        groups = [g for g in hooks.get(event, []) if not is_ours(g)]
        if not remove:
            if event in events:
                # Sin `matcher`: se aplica a todas las herramientas.
                groups.append(group(f"{OXIDO} hook {agent}"))
            groups += [group(f"{OXIDO} {sub}", matcher) for e, matcher, sub in extra if e == event]
        if groups != hooks.get(event, []):
            changed += 1
        if groups:
            hooks[event] = groups
        else:
            hooks.pop(event, None)
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path))
    with os.fdopen(fd, "w") as f:
        json.dump(data, f, indent=2, ensure_ascii=False)
        f.write("\n")
    if os.path.exists(path):
        os.chmod(tmp, os.stat(path).st_mode)
    os.replace(tmp, path)
    return changed


def main():
    remove = "--quitar" in sys.argv
    for agent, (path, events) in TARGETS.items():
        if not os.path.isdir(os.path.dirname(path)):
            print(f"{agent}: no está instalado, se omite")
            continue
        n = update(path, agent, events, remove)
        verb = "quitados de" if remove else "añadidos a"
        print(f"{agent}: hooks de Óxido {verb} {n} eventos en {path}")


if __name__ == "__main__":
    main()
