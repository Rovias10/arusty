#!/bin/sh
# Claude falso para probar y medir el chat sin gastar tokens: habla `stream-json` como `claude`.
# Por cada mensaje de usuario que llega por stdin escribe un `system/init`, el mensaje con `isReplay`,
# 300 trozos de texto (uno cada 30 ms), el mensaje entero y el `result`. Si el mensaje dice «permiso», antes pide
# permiso para Write y espera la respuesta. Si dice «contexto», la respuesta trae un `usage` de 310.000 tokens y, con
# CLAUDE_CONFIG_DIR (nunca en ~/.claude), lo apunta en el transcript de la sesión para que salga el aviso de contexto alto.
# Uso: ARUSTY_CLAUDE=scripts/claude-falso.sh ARUSTY_CHAT=<id> ARUSTY_CHAT_ENVIAR=hola scripts/probar.sh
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
    # Con «contexto», un modelo con precio: la pastilla de contexto enseña el coste por petición.
    model=falso
    case "$line" in *contexto*) model=claude-opus-5-5 ;; esac
    printf '{"type":"system","subtype":"init","session_id":"%s","model":"%s","permissionMode":"auto","slash_commands":["compact","clear"]}\n' "$session" "$model"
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
    usage=""
    case "$line" in *contexto*)
        usage=',"model":"claude-opus-5-5","usage":{"input_tokens":1000,"cache_read_input_tokens":309000,"output_tokens":300}'
        if [ -n "$CLAUDE_CONFIG_DIR" ]; then
            dir="$CLAUDE_CONFIG_DIR/projects/$(printf '%s' "$PWD" | sed 's/[^A-Za-z0-9]/-/g')"
            now=$(date -u +%FT%T.000Z)
            mkdir -p "$dir"
            printf '{"type":"user","cwd":"%s","timestamp":"%s","message":{"role":"user","content":"contexto"}}\n' "$PWD" "$now" >>"$dir/$session.jsonl"
            printf '{"type":"assistant","cwd":"%s","timestamp":"%s","requestId":"r-ctx%s","message":{"id":"m-ctx%s","role":"assistant","content":[{"type":"text","text":"Contexto alto."}]%s}}\n' "$PWD" "$now" "$n" "$n" "$usage" >>"$dir/$session.jsonl"
        fi ;;
    esac
    text=""
    i=0
    while [ $i -lt 300 ]; do
        printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"palabra%s "}},"session_id":"%s","parent_tool_use_id":null}\n' "$i" "$session"
        text="${text}palabra$i "
        i=$((i + 1))
        sleep 0.03
    done
    printf '{"type":"assistant","message":{"id":"m%s","role":"assistant","content":[{"type":"text","text":"%s"}]%s},"session_id":"%s","parent_tool_use_id":null,"uuid":"a%s","timestamp":"2026-12-09T10:00:10.000Z"}\n' "$n" "$text" "$usage" "$session" "$n"
    printf '{"type":"result","subtype":"success","is_error":false,"session_id":"%s","total_cost_usd":0,"terminal_reason":"completed"}\n' "$session"
done
