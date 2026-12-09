#!/bin/sh
# Claude falso para probar y medir el chat sin gastar tokens: habla `stream-json` como `claude`.
# Por cada mensaje de usuario que llega por stdin escribe un `system/init`, el mensaje con `isReplay`,
# 300 trozos de texto (uno cada 30 ms), el mensaje entero y el `result`. Si el mensaje dice «permiso», antes pide
# permiso para Write y espera la respuesta.
# Uso: OXIDO_CLAUDE=scripts/claude-falso.sh OXIDO_CHAT=<id> OXIDO_CHAT_ENVIAR=hola scripts/probar.sh
session=falso
while [ $# -gt 0 ]; do
    case "$1" in
        --session-id|--resume) session=$2; shift ;;
    esac
    shift
done
n=0
while IFS= read -r line; do
    case "$line" in *'"type":"user"'*) ;; *) continue ;; esac
    n=$((n + 1))
    printf '{"type":"system","subtype":"init","session_id":"%s","model":"falso","permissionMode":"auto","slash_commands":["compact","clear"]}\n' "$session"
    printf '{"type":"user","message":{"role":"user","content":"mensaje %s"},"session_id":"%s","parent_tool_use_id":null,"isReplay":true,"uuid":"u%s","timestamp":"2026-12-09T10:00:00.000Z"}\n' "$n" "$session" "$n"
    # Con «pregunta» en el mensaje, hace una pregunta (AskUserQuestion) y espera la respuesta.
    case "$line" in *pregunta*)
        printf '{"type":"control_request","request_id":"q%s","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"¿Qué tema usamos?","header":"Tema","multiSelect":false,"options":[{"label":"Claro","description":"Fondo blanco","preview":"**Claro**: texto `negro` sobre blanco"},{"label":"Oscuro","description":"Fondo negro"}]}]},"permission_suggestions":[],"tool_use_id":"q%s"}}\n' "$n" "$n"
        while IFS= read -r answer; do
            case "$answer" in *control_response*) break ;; esac
        done ;;
    esac
    # Con «permiso» en el mensaje, pide permiso para Write y espera la respuesta antes de seguir.
    case "$line" in *permiso*)
        printf '{"type":"control_request","request_id":"p%s","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"/tmp/prueba.txt","content":"x"},"description":"Crear prueba.txt","permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}],"tool_use_id":"t%s"}}\n' "$n" "$n"
        while IFS= read -r answer; do
            case "$answer" in *control_response*) break ;; esac
        done ;;
    esac
    text=""
    i=0
    while [ $i -lt 300 ]; do
        printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"palabra%s "}},"session_id":"%s","parent_tool_use_id":null}\n' "$i" "$session"
        text="${text}palabra$i "
        i=$((i + 1))
        sleep 0.03
    done
    printf '{"type":"assistant","message":{"id":"m%s","role":"assistant","content":[{"type":"text","text":"%s"}]},"session_id":"%s","parent_tool_use_id":null,"uuid":"a%s","timestamp":"2026-12-09T10:00:10.000Z"}\n' "$n" "$text" "$session" "$n"
    printf '{"type":"result","subtype":"success","is_error":false,"session_id":"%s","total_cost_usd":0,"terminal_reason":"completed"}\n' "$session"
done
