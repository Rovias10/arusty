#!/usr/bin/env bash
# Galería de capturas de Arusty: la barra lateral con el visor («barra») y el mapa de agentes («mapa») de cada
# tema, sobre datos de prueba y una instancia aislada (scripts/probar.sh). Sirve para comparar antes y después
# de un cambio visual. No lee ni escribe en ~/.claude, ~/.codex ni ~/.local/share/arusty.
# Uso: [ETIQUETA=x] scripts/galeria.sh [tema…]   (sin argumentos: los ocho temas de `themes::NAMES`)
# Deja las capturas en /tmp/claude-1000/galeria/<AAAA-MM-DD-HHMMSS>[-ETIQUETA]/<tema>-{barra,mapa}.png.
# La última línea que imprime es esa carpeta. Sale con 1 si falta alguna captura.
set -u
command -v sqlite3 >/dev/null || { echo "falta sqlite3" >&2; exit 1; }
cd "$(dirname "$0")/.."
ROOT=$PWD
ARUSTY=$ROOT/target/release/arusty
BASE=/tmp/claude-1000/arusty-prueba
RT=/tmp/claude-1000/rt
FIX=/tmp/claude-1000/galeria/fixture
DB=$BASE/data/arusty/arusty.db
# probar.sh usa wayland-0 por defecto; en esta máquina el socket es wayland-1.
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-/run/user/$(id -u)/wayland-1}

TEMAS=("$@")
[ ${#TEMAS[@]} -gt 0 ] || TEMAS=(Noctalia Nord "Tokyo Night" "Catppuccin Mocha" "Gruvbox Dark" "One Dark" "Catppuccin Latte" "Solarized Light")
OUT=/tmp/claude-1000/galeria/$(date +%F-%H%M%S)${ETIQUETA:+-$ETIQUETA}
mkdir -p "$OUT" "$BASE/cache" "$(dirname "$DB")"

PID=
FALSOS=()
matar_falsos() {
  [ ${#FALSOS[@]} -gt 0 ] && kill "${FALSOS[@]}" 2>/dev/null
  FALSOS=()
  return 0
}
limpiar() {
  sqlite3 "$DB" "DELETE FROM settings WHERE key='theme'" 2>/dev/null
  [ -n "$PID" ] && kill "$PID" 2>/dev/null
  matar_falsos
}
trap limpiar EXIT

# ---- Datos de prueba, con horas relativas a ahora ----
rm -rf "$FIX"
mkdir -p "$FIX/proyectos/alfa" "$FIX/proyectos/beta" "$FIX/codex/sessions"

iso() { date -u -d "$1 minutes ago" +%FT%TZ; }
# sesion <id> <proyecto> <título> <minutos desde la última actividad> <minutos de la última petición>
sesion() {
  local cwd=$FIX/proyectos/$2 dir
  dir=$FIX/claude/projects/$(printf '%s' "$cwd" | sed 's/[^A-Za-z0-9]/-/g')
  mkdir -p "$dir"
  {
    printf '{"type":"user","cwd":"%s","timestamp":"%s","message":{"role":"user","content":"%s"}}\n' "$cwd" "$(iso "$5")" "$3"
    printf '{"type":"assistant","timestamp":"%s","cwd":"%s","message":{"id":"m-%s","usage":{"input_tokens":2,"cache_read_input_tokens":150000,"cache_creation_input_tokens":2000,"cache_creation":{"ephemeral_1h_input_tokens":2000,"ephemeral_5m_input_tokens":0}}}}\n' "$(iso "$5")" "$cwd" "$1"
  } >"$dir/$1.jsonl"
  touch -d "$4 minutes ago" "$dir/$1.jsonl"
}
sesion g-corre alfa "Ordenar las notas del sprint" 0 18
sesion g-permiso alfa "Migrar la tabla de usuarios" 3 3
sesion g-turno beta "Revisar el informe de ventas" 20 20
sesion g-cerrada beta "Probar el instalador" 120 120
sesion g-sin beta "Limpiar los logs viejos" 10 10

# Dos subagentes para el mapa de g-corre (formato de agents.rs).
sub=$FIX/claude/projects/$(printf '%s' "$FIX/proyectos/alfa" | sed 's/[^A-Za-z0-9]/-/g')/g-corre/subagents
mkdir -p "$sub"
linea() { # usuario|asistente <minutos> <texto|id> <msg> <tokens>
  if [ "$1" = u ]; then
    printf '{"type":"user","timestamp":"%s","message":{"role":"user","content":"%s"}}\n' "$(iso "$2")" "$3"
  else
    printf '{"type":"assistant","timestamp":"%s","requestId":"r-%s","message":{"id":"%s","model":"claude-opus-5-5","content":[{"type":"text","text":"hecho"}],"usage":{"input_tokens":10,"cache_read_input_tokens":100,"cache_creation_input_tokens":1000,"output_tokens":%s}}}\n' "$(iso "$2")" "$4" "$4" "$5"
  fi
}
{ linea u 15 "Revisa los últimos commits"; linea a 12 x m-a1 300; linea a 6 x m-a2 450; } >"$sub/agent-a.jsonl"
printf '%s' '{"agentType":"code-reviewer","description":"Revisar commits","toolUseId":"toolu_A","spawnDepth":1,"finished":true}' >"$sub/agent-a.meta.json"
{ linea u 9 "Busca dónde se usa el tema"; linea a 1 x m-b1 200; } >"$sub/agent-b.jsonl"
printf '%s' '{"agentType":"Explore","description":"Buscar usos","toolUseId":"toolu_B","spawnDepth":1}' >"$sub/agent-b.meta.json"
touch "$sub/agent-b.jsonl"

# Uso del plan que enseña la barra lateral (formato de usage.rs).
fut() { date -u -d "$1" +%FT%TZ; }
cat >"$FIX/claude/.claude.json" <<EOF
{"cachedUsageUtilization":{"fetchedAtMs":$(date +%s)000,"utilization":{"limits":[
 {"kind":"session","percent":36,"percent_precise":36.0,"resets_at":"$(fut '+2 hours')","scope":null},
 {"kind":"weekly_all","percent":71,"percent_precise":71.0,"resets_at":"$(fut '+3 days')","scope":null}]}}}
EOF

# Lo que ejecuta el panel: se hace pasar por `claude` y avisa de que g-corre edita notas.md.
cat >"$FIX/panel.sh" <<EOF
#!/usr/bin/env bash
sleep 1
export XDG_RUNTIME_DIR=$RT XDG_CACHE_HOME=$BASE/cache
printf '{"session_id":"g-corre","cwd":"$FIX/proyectos/alfa","hook_event_name":"SessionStart","source":"startup"}' | $ARUSTY hook claude
printf '{"session_id":"g-corre","cwd":"$FIX/proyectos/alfa","hook_event_name":"PreToolUse","tool_name":"Edit","tool_use_id":"tu1","tool_input":{"file_path":"$FIX/proyectos/alfa/notas.md"}}' | $ARUSTY hook claude
exec sleep 600
EOF
chmod +x "$FIX/panel.sh"

# ---- Agentes falsos ----
# Cada sesión sin panel necesita su propio proceso `claude` vivo: con el mismo PID para dos sesiones, Arusty
# lo lee como un /clear y cierra la anterior. `falso.sh` envía los hooks con `arusty hook claude` y espera.
cat >"$FIX/falso.sh" <<EOF
#!/usr/bin/env bash
export XDG_RUNTIME_DIR=$RT XDG_CACHE_HOME=$BASE/cache
for e in "\${@:2}"; do
  printf '{"session_id":"%s","cwd":"$FIX/proyectos/beta","hook_event_name":%s}' "\$1" "\$e" | $ARUSTY hook claude
done
exec sleep 600
EOF
# falso <sesión> <evento JSON>…: la parte del evento después de "hook_event_name":, p. ej. '"Stop"'.
falso() {
  bash -c 'exec -a claude bash "$@"' _ "$FIX/falso.sh" "$@" &
  FALSOS+=($!)
}

# captura <tema> <nombre> <ms> <var=valor…> -- <args de arusty…>: lanza Arusty, envía los hooks de las otras
# sesiones y espera a que guarde la captura.
captura() {
  local tema=$1 nombre=$2 ms=$3 vars=() ppm=$OUT/$1-$2.ppm
  shift 3
  while [ "$1" != -- ]; do vars+=("$1"); shift; done
  shift
  rm -f "$RT/arusty.sock"
  rm -rf "$RT/arusty/estado"
  env "${vars[@]}" CLAUDE_CONFIG_DIR="$FIX/claude" CODEX_HOME="$FIX/codex" PATH=/usr/bin:/bin \
    ARUSTY_SCREENSHOT="$ppm:$ms" scripts/probar.sh "$@" >/dev/null &
  PID=$!
  for _ in $(seq 100); do
    [ -S "$RT/arusty.sock" ] && break
    kill -0 "$PID" 2>/dev/null || break
    sleep 0.1
  done
  if [ -S "$RT/arusty.sock" ]; then
    falso g-permiso '"PreToolUse","tool_name":"Bash"' '"Notification","notification_type":"permission_prompt","message":"Claude needs your permission to use Bash"'
    falso g-turno '"Stop"'
    sleep 0.5
  else
    echo "  Arusty no abrió el socket; mira $BASE/arusty.log"
  fi
  wait "$PID" 2>/dev/null
  PID=
  matar_falsos
  [ -s "$ppm" ] || return 1
  if command -v magick >/dev/null; then
    magick "$ppm" "${ppm%.ppm}.png" && rm -f "$ppm"
  elif command -v pnmtopng >/dev/null; then
    pnmtopng "$ppm" >"${ppm%.ppm}.png" && rm -f "$ppm"
  else
    echo "  sin magick ni pnmtopng: se deja $ppm"
  fi
}

FALTAN=0
for tema in "${TEMAS[@]}"; do
  slug=$(printf '%s' "$tema" | tr 'A-Z ' 'a-z-')
  echo "== $tema"
  sqlite3 "$DB" "CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT); INSERT OR REPLACE INTO settings VALUES ('theme', '$tema')"
  captura "$slug" barra 6000 ARUSTY_VISOR=crates/arusty/src/sidebar.rs:560 -- -e bash -c 'exec -a claude bash "$0"' "$FIX/panel.sh" \
    || { echo "  falta $slug-barra"; FALTAN=1; }
  captura "$slug" mapa 4000 ARUSTY_AGENT_MAP=g-corre -- -e sh -c 'sleep 600' \
    || { echo "  falta $slug-mapa"; FALTAN=1; }
done
echo "$OUT"
exit $FALTAN
