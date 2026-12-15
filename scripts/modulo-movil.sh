#!/bin/sh
# `leer` y botones del módulo de ejemplo del puente móvil (scripts/modulo-movil.toml).
#   modulo-movil.sh                    JSON de `leer`: si oxido-movil está en marcha y su URL de acceso
#   modulo-movil.sh arrancar [ip:pto]  lo arranca en segundo plano (por defecto 127.0.0.1:8765)
#   modulo-movil.sh parar              lo para
# La salida de oxido-movil (con la URL, que lleva el token) va a $XDG_RUNTIME_DIR/oxido-movil.log, privado del usuario.
BIN=${OXIDO_MOVIL:-oxido-movil}
RUN=${XDG_RUNTIME_DIR:-$HOME/.cache}
LOG=$RUN/oxido-movil.log

pid() { pgrep -u "$(id -u)" -x oxido-movil | head -n 1; }

case "$1" in
arrancar)
    if [ -n "$(pid)" ]; then
        echo "oxido-movil ya está en marcha"
        exit 0
    fi
    umask 077
    setsid "$BIN" --escuchar "${2:-127.0.0.1:8765}" > "$LOG" 2>&1 < /dev/null &
    sleep 1
    if [ -z "$(pid)" ]; then
        echo "oxido-movil no arrancó:" >&2
        tail -n 5 "$LOG" >&2
        exit 1
    fi
    echo "oxido-movil en marcha"
    ;;
parar)
    pkill -u "$(id -u)" -x oxido-movil && echo "oxido-movil parado" || echo "oxido-movil no estaba en marcha"
    ;;
"")
    p=$(pid)
    if [ -z "$p" ]; then
        printf '{"bloques": [{"tipo": "cifra", "titulo": "Puente móvil", "valor": "Parado", "estado": "aviso"}]}\n'
        exit 0
    fi
    # La URL solo lleva [0-9a-f.:/?=[]htp]: se puede poner tal cual dentro de una cadena JSON.
    url=$(grep -m 1 -o 'http://[^ ]*/?t=[0-9a-f]*' "$LOG" 2>/dev/null)
    printf '{"bloques": [{"tipo": "cifra", "titulo": "Puente móvil", "valor": "En marcha", "estado": "ok"},\n'
    printf ' {"tipo": "tabla", "columnas": ["Dato", "Valor"], "filas": [["PID", "%s"], ["URL", "%s"]]}]}\n' "$p" "${url:-sin URL: arrancado fuera del módulo}"
    ;;
*)
    echo "uso: $0 [arrancar [ip:puerto] | parar]" >&2
    exit 2
    ;;
esac
