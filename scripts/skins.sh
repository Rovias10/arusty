#!/usr/bin/env bash
# Capturas de las cuatro skins de Óxido (barra lateral, pestañas y un chat abierto) sobre una instancia aislada
# (scripts/probar.sh), con el tema que haya en su base de datos. Sirve para comparar antes y después de un cambio.
# No escribe en ~/.claude, ~/.codex ni ~/.local/share/oxido: Óxido usa los XDG_* de probar.sh y el chat el fixture
# de CLAUDE_CONFIG_DIR. Pero la barra lateral de la instancia aislada sí lista las sesiones reales de ~/.claude.
# El chat habla con scripts/claude-falso.sh; con AGENTE=codex, es un chat de Codex que habla con scripts/acp-falso.py
# (carga la sesión acp-falso-1: un historial corto con una herramienta). ENVIAR=permiso abre su tarjeta de permiso.
# Uso: [ETIQUETA=x] [MS=6000] [ENVIAR=texto] [MODULO=ruta.toml] [RECETA=ruta.md [PULSAR=1,3,4]] [ESTADISTICAS=1] [AGENTE=codex] scripts/skins.sh [skin…]   (sin argumentos: las de `skins::ALL`)
# Deja las capturas en /tmp/claude-1000/skins/<AAAA-MM-DD-HHMMSS>[-ETIQUETA]/<skin>.png.
# ENVIAR (por defecto «hola») se envía al chat al abrirlo; ENVIAR= no envía nada y deja solo el historial.
# MODULO abre ese módulo (OXIDO_MODULO) en vez del chat. ESTADISTICAS=1 abre «Estadísticas de uso» (OXIDO_ESTADISTICAS)
# sobre los transcripts del fixture. RECETA abre esa receta (OXIDO_RECETA) y pulsa los pasos de PULSAR (por defecto
# 1,3,4: con scripts/receta-ejemplo.md, uno bien, uno que falla y la ventana de confirmación abierta).
# La última línea que imprime es esa carpeta. Sale con 1 si falta alguna captura.
set -u
command -v sqlite3 >/dev/null || { echo "falta sqlite3" >&2; exit 1; }
# La ruta del módulo se resuelve antes del `cd`, para que valga una relativa al directorio del que se llama.
[ -n "${MODULO:-}" ] && MODULO=$(realpath "$MODULO")
[ -n "${RECETA:-}" ] && RECETA=$(realpath "$RECETA")
cd "$(dirname "$0")/.."
ROOT=$PWD
BASE=/tmp/claude-1000/oxido-prueba
RT=/tmp/claude-1000/rt
FIX=/tmp/claude-1000/galeria/fixture
DB=$BASE/data/oxido/oxido.db
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-/run/user/$(id -u)/wayland-1}

SKINS=("$@")
[ ${#SKINS[@]} -gt 0 ] || SKINS=(clasico terminal retro pixel)
OUT=/tmp/claude-1000/skins/$(date +%F-%H%M%S)${ETIQUETA:+-$ETIQUETA}
mkdir -p "$OUT" "$BASE/cache" "$(dirname "$DB")" "$RT"

PID=
limpiar() {
  sqlite3 "$DB" "DELETE FROM settings WHERE key='chat_skin'" 2>/dev/null
  [ -n "$PID" ] && kill "$PID" 2>/dev/null
  return 0
}
trap limpiar EXIT

# Sesión g-corre del fixture de galeria.sh, en el cwd de este repo (el chat se abre en el cwd de Óxido) y con un
# intercambio para que el historial no salga vacío.
dir=$FIX/claude/projects/$(printf '%s' "$ROOT" | sed 's/[^A-Za-z0-9]/-/g')
mkdir -p "$dir"
iso() { date -u -d "$1 minutes ago" +%FT%TZ; }
{
  printf '{"type":"user","cwd":"%s","timestamp":"%s","message":{"role":"user","content":"Ordena las notas del sprint"}}\n' "$ROOT" "$(iso 5)"
  printf '{"type":"assistant","cwd":"%s","timestamp":"%s","requestId":"r-g1","message":{"id":"m-g1","model":"claude-opus-5-5","content":[{"type":"text","text":"Listo: las **notas** del sprint quedan por fecha."}],"usage":{"input_tokens":2,"output_tokens":20}}}\n' "$ROOT" "$(iso 4)"
  printf '{"type":"user","cwd":"%s","timestamp":"%s","message":{"role":"user","content":"¿Cuántas tareas quedan abiertas?"}}\n' "$ROOT" "$(iso 3)"
  printf '{"type":"assistant","cwd":"%s","timestamp":"%s","requestId":"r-g2","message":{"id":"m-g2","model":"claude-opus-5-5","content":[{"type":"text","text":"Quedan **3** abiertas:\\n\\n- Migrar la tabla de usuarios\\n- Revisar el informe de ventas\\n- Probar el instalador"}],"usage":{"input_tokens":2,"output_tokens":30}}}\n' "$ROOT" "$(iso 2)"
} >"$dir/g-corre.jsonl"

ENVIAR=${ENVIAR-hola}
ABRIR=(OXIDO_CHAT=g-corre)
[ "${AGENTE:-}" = codex ] && ABRIR=(OXIDO_CHAT_CODEX=acp-falso-1 "OXIDO_CODEX_ACP=$ROOT/scripts/acp-falso.py")
[ -n "$ENVIAR" ] && ABRIR+=("OXIDO_CHAT_ENVIAR=$ENVIAR")
[ -n "${MODULO:-}" ] && ABRIR=("OXIDO_MODULO=$MODULO")
[ -n "${RECETA:-}" ] && ABRIR=("OXIDO_RECETA=$RECETA" "OXIDO_RECETA_PULSAR=${PULSAR-1,3,4}")
[ -n "${ESTADISTICAS:-}" ] && ABRIR=(OXIDO_ESTADISTICAS=1)
FALTAN=0
for skin in "${SKINS[@]}"; do
  echo "== $skin"
  ppm=$OUT/$skin.ppm
  sqlite3 "$DB" "CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT); INSERT OR REPLACE INTO settings VALUES ('chat_skin', '$skin')"
  rm -f "$RT/oxido.sock"
  env CLAUDE_CONFIG_DIR="$FIX/claude" CODEX_HOME="$FIX/codex" PATH=/usr/bin:/bin \
    OXIDO_CLAUDE="$ROOT/scripts/claude-falso.sh" "${ABRIR[@]}" \
    OXIDO_SCREENSHOT="$ppm:${MS:-6000}" scripts/probar.sh -e sh -c 'sleep 600' >/dev/null &
  PID=$!
  wait "$PID" 2>/dev/null
  PID=
  if [ ! -s "$ppm" ]; then echo "  falta $skin (mira $BASE/oxido.log)"; FALTAN=1; continue; fi
  if command -v magick >/dev/null; then
    magick "$ppm" "${ppm%.ppm}.png" && rm -f "$ppm"
  elif command -v pnmtopng >/dev/null; then
    pnmtopng "$ppm" >"${ppm%.ppm}.png" && rm -f "$ppm"
  else
    echo "  sin magick ni pnmtopng: se deja $ppm"
  fi
done
echo "$OUT"
exit $FALTAN
