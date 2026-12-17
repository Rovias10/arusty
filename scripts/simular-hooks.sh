#!/usr/bin/env bash
# Simula los hooks de Claude Code y Codex contra una instancia aislada de Arusty y comprueba el estado
# en vivo de cada fila de la tabla de estados. Uso: scripts/simular-hooks.sh [caso…]
# Casos: permiso-arusty permiso-fuera esc subagentes permiso-subagente stop-fondo clear compactar codex limite (sin argumentos: todos).
# Imprime OK o FALLO por caso y sale con 1 si alguno falla. Solo mata el PID de la instancia que lanza.
set -u
cd "$(dirname "$0")/.."
ROOT=$PWD
ARUSTY=$ROOT/target/release/arusty
BASE=/tmp/claude-1000/arusty-prueba
RT=/tmp/claude-1000/rt
LOG=$BASE/arusty.log
# probar.sh pone XDG_DATA_HOME=$BASE/data: ahí deja Arusty su base de datos y `login.log`.
LOGIN=$BASE/data/arusty/login.log
# probar.sh usa wayland-0 por defecto; en esta máquina el socket es wayland-1.
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-/run/user/$(id -u)/wayland-1}
mkdir -p "$BASE/cache"

rm -f "$RT/arusty.sock"
ARUSTY_SCREENSHOT=$BASE/sim.ppm:90000 scripts/probar.sh -e sh -c 'sleep 600' >/dev/null &
PID=$!
trap 'kill "$PID" 2>/dev/null' EXIT

for _ in $(seq 100); do
  [ -S "$RT/arusty.sock" ] && break
  kill -0 "$PID" 2>/dev/null || { echo "Arusty se cerró al arrancar; mira $LOG"; exit 1; }
  sleep 0.1
done
[ -S "$RT/arusty.sock" ] || { echo "Arusty no abrió $RT/arusty.sock en 10 s"; exit 1; }

# Envía el JSON a `arusty hook <agente>` con el entorno de la instancia de prueba. El hook no puede
# escribir nada ni salir con error. La pausa deja que Arusty procese el evento antes de leer el registro.
# La salida va a un fichero y se cuenta con `wc -c`: `$(…)` quitaría un salto de línea final.
hook() {
  local rc bytes
  printf '%s' "$2" | env XDG_RUNTIME_DIR=$RT XDG_CACHE_HOME=$BASE/cache "$ARUSTY" hook "$1" >"$BASE/hook.out" 2>&1
  rc=$?
  bytes=$(wc -c <"$BASE/hook.out")
  if [ "$bytes" -ne 0 ] || [ $rc -ne 0 ]; then
    echo "  el hook escribió $bytes bytes y salió con $rc: $(cat "$BASE/hook.out")"
    return 1
  fi
  sleep 0.15
}

# Última etiqueta de estado de una sesión en el registro, o vacío.
ultimo() {
  grep -a "^live: $1 " "$LOG" | tail -1 | sed -n 's/^live: [^ ]* .* -> \(.*\) ([^()]*)$/\1/p'
}

# espera <sesión> <patrón> <ms>: sondea cada 100 ms hasta que el estado actual case con el patrón
# (glob: `corriendo` exacto, `corriendo*`, `permiso:*`).
espera() {
  local fin=$(( $(date +%s%N) / 1000000 + $3 )) ahora
  while :; do
    ahora=$(ultimo "$1")
    # shellcheck disable=SC2254
    case "$ahora" in $2) return 0 ;; esac
    [ $(( $(date +%s%N) / 1000000 )) -ge $fin ] && break
    sleep 0.1
  done
  echo "  esperaba '$2' en '$1' y el estado es '${ahora:-sin registro}'"
  return 1
}

# transicion <sesión> <antes> <después> <ms>: espera a que la última transición registrada de la sesión sea
# exactamente `<antes> -> <después>`. Sirve de centinela: tras eventos que no deben cambiar el estado, un evento
# que sí lo cambia demuestra, por su `<antes>`, que el estado seguía siendo el esperado.
transicion() {
  local fin=$(( $(date +%s%N) / 1000000 + $4 )) ult
  while :; do
    ult=$(grep -a "^live: $1 " "$LOG" | tail -1 | sed -n 's/^live: [^ ]* \(.*\) ([^()]*)$/\1/p')
    [ "$ult" = "$2 -> $3" ] && return 0
    [ $(( $(date +%s%N) / 1000000 )) -ge $fin ] && break
    sleep 0.1
  done
  echo "  esperaba la transición '$2 -> $3' en '$1' y la última es '${ult:-sin registro}'"
  return 1
}

# ev <evento> [campos JSON]: cuerpo de un hook de la sesión $S.
ev() {
  printf '{"session_id":"%s","cwd":"/tmp","hook_event_name":"%s"%s}' "$S" "$1" "${2:+,$2}"
}
herramienta() { ev PreToolUse "\"tool_name\":\"$1\"${2:+,$2}"; }
permiso() { ev Notification '"notification_type":"permission_prompt","message":"Claude needs your permission"'; }

caso_permiso_arusty() {
  hook claude "$(herramienta Bash)" && hook claude "$(permiso)" && espera "$S" 'permiso:*' 2000 || return 1
  echo "  la tecla que concede el permiso se prueba a mano y con fila1_permiso_concedido_desde_arusty"
}

caso_permiso_fuera() {
  hook claude "$(herramienta Bash)" && hook claude "$(permiso)" || return 1
  sleep 2
  espera "$S" 'permiso:*' 500 || return 1
  hook claude "$(ev PostToolUse '"tool_name":"Bash"')" && espera "$S" corriendo 2000
}

caso_esc() {
  local t=$BASE/t-esc.jsonl
  echo '{"type":"assistant","message":{"content":"hola"}}' >"$t"
  hook claude "$(herramienta Bash "\"transcript_path\":\"$t\"")" || return 1
  hook claude "$(ev Notification "\"notification_type\":\"permission_prompt\",\"message\":\"Claude needs your permission\",\"transcript_path\":\"$t\"")" || return 1
  sleep 0.2
  echo '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}' >>"$t"
  espera "$S" tu-turno 1500
}

caso_subagentes() {
  local sub='"agent_id":"a1","agent_type":"general-purpose"'
  hook claude "$(herramienta Agent)" && espera "$S" corriendo:Agent 1000 || return 1
  # Arrancar subagentes no cambia el estado: el centinela (un mensaje del usuario) parte de corriendo:Agent.
  hook claude "$(ev SubagentStart "$sub")" && hook claude "$(ev SubagentStart '"agent_id":"a2","agent_type":"general-purpose"')" || return 1
  hook claude "$(ev UserPromptSubmit)" && transicion "$S" corriendo:Agent corriendo 1000 || return 1
  hook claude "$(herramienta Agent)" && espera "$S" corriendo:Agent 1000 || return 1
  hook claude "$(herramienta Read "$sub,\"tool_input\":{\"file_path\":\"/x/a.rs\"}")" && espera "$S" 'corriendo:Read a.rs' 1000 || return 1
  # Que un subagente termine no cambia el estado: el centinela (Stop del padre) parte de corriendo:Read a.rs.
  hook claude "$(ev SubagentStop "$sub")" || return 1
  hook claude "$(ev Stop)" && transicion "$S" 'corriendo:Read a.rs' tu-turno 1000
}

caso_permiso_subagente() {
  local a1='"agent_id":"a1","agent_type":"general-purpose"' a2='"agent_id":"a2","agent_type":"general-purpose"'
  hook claude "$(herramienta Agent)" && espera "$S" corriendo:Agent 1000 || return 1
  hook claude "$(ev Notification "\"notification_type\":\"permission_prompt\",\"message\":\"Claude needs your permission\",$a1")" || return 1
  espera "$S" 'permiso:*' 1000 || return 1
  # Las herramientas del otro subagente no cierran el diálogo: el centinela (PostToolUse del que pidió el
  # permiso) tiene que partir de «permiso».
  hook claude "$(herramienta Read "$a2")" && hook claude "$(ev PostToolUse "\"tool_name\":\"Read\",$a2")" || return 1
  hook claude "$(ev PostToolUse "\"tool_name\":\"Bash\",$a1")" && transicion "$S" 'permiso:Claude needs your permission' corriendo 1000
}

caso_stop_fondo() {
  local sub='"agent_id":"a1","agent_type":"general-purpose"'
  hook claude "$(ev UserPromptSubmit)" || return 1
  hook claude "$(ev SubagentStart "$sub")" || return 1
  hook claude "$(ev Stop)" && espera "$S" tu-turno 1000 || return 1
  hook claude "$(herramienta Read "$sub")" || return 1
  # El permiso del subagente se ve, y al concederlo fuera de Arusty la sesión vuelve a tu-turno.
  hook claude "$(ev Notification "\"notification_type\":\"permission_prompt\",\"message\":\"Claude needs your permission\",$sub")" || return 1
  espera "$S" 'permiso:*' 1000 || return 1
  hook claude "$(ev PostToolUse "\"tool_name\":\"Bash\",$sub")" && espera "$S" tu-turno 1000 || return 1
  hook claude "$(herramienta Read "$sub")" || return 1
  hook claude "$(ev SubagentStop "$sub")" || return 1
  # Ni las herramientas del subagente ni su fin sacan la sesión de tu-turno: el centinela (un mensaje del usuario)
  # tiene que partir de tu-turno.
  hook claude "$(ev UserPromptSubmit)" && transicion "$S" tu-turno corriendo 1000
}

caso_clear() {
  local a=sim-clear-a-$$ b=sim-clear-b-$$
  printf '{"session_id":"%s","cwd":"/tmp","hook_event_name":"SessionStart","source":"startup"}' "$a" >"$BASE/clear-a.json"
  printf '{"session_id":"%s","cwd":"/tmp","hook_event_name":"SessionStart","source":"clear"}' "$b" >"$BASE/clear-b.json"
  # `is_agent` reconoce el proceso por el nombre de argv[0]. El `true` final evita que bash sustituya
  # el proceso por `sleep`, que ya no se llamaría `claude`.
  local h="env XDG_RUNTIME_DIR=$RT XDG_CACHE_HOME=$BASE/cache $ARUSTY hook claude"
  bash -c "exec -a claude bash -c '$h <$BASE/clear-a.json; sleep 0.5; $h <$BASE/clear-b.json; sleep 3; true'" &
  espera "$a" 'cerrada' 3000 && espera "$b" tu-turno 3000
}

caso_compactar() {
  hook claude "$(ev UserPromptSubmit)" || return 1
  hook claude "$(ev PreCompact '"trigger":"auto"')" && espera "$S" corriendo:compactando 1000 || return 1
  hook claude "$(ev SessionStart '"source":"compact"')" && espera "$S" corriendo 1000 || return 1
  hook claude "$(herramienta Edit)" && espera "$S" corriendo:Edit 1000
}

caso_codex() {
  hook codex "$(ev SessionStart)" && espera "$S" tu-turno 1000 || return 1
  hook codex "$(ev UserPromptSubmit)" && espera "$S" corriendo 1000 || return 1
  hook codex "$(ev PermissionRequest '"tool_name":"shell"')" && espera "$S" permiso:shell 1000 || return 1
  hook codex "$(ev PostToolUse '"tool_name":"shell"')" && espera "$S" corriendo 1000 || return 1
  hook codex "$(ev Stop)" && espera "$S" tu-turno 1000
}

# StopFailure: el límite y el `/login` paran la sesión; cada `/login` deja una línea en login.log.
caso_limite() {
  local antes
  hook claude "$(ev UserPromptSubmit)" || return 1
  hook claude "$(ev StopFailure '"error":"rate_limit","error_details":"429 Too Many Requests","last_assistant_message":"API Error: Rate limit reached"')" && espera "$S" fallo:rate_limit 1000 || return 1
  antes=$(cat "$LOGIN" 2>/dev/null | wc -l)
  hook claude "$(ev SessionStart '"source":"resume"')" && espera "$S" tu-turno 1000 || return 1
  hook claude "$(ev UserPromptSubmit)" || return 1
  hook claude "$(ev StopFailure '"error":"authentication_failed","last_assistant_message":"API Error: 401"')" && espera "$S" fallo:authentication_failed 1000 || return 1
  sleep 0.3
  if [ "$(cat "$LOGIN" 2>/dev/null | wc -l)" -ne $((antes + 1)) ] || ! grep -q "$S" "$LOGIN"; then
    echo "  $LOGIN no tiene la línea del /login de $S"
    return 1
  fi
}

CASOS=("$@")
[ ${#CASOS[@]} -eq 0 ] && CASOS=(permiso-arusty permiso-fuera esc subagentes permiso-subagente stop-fondo clear compactar codex limite)
fallos=0
for c in "${CASOS[@]}"; do
  S=sim-$c-$$
  if ! declare -F "caso_${c//-/_}" >/dev/null; then
    echo "FALLO $c: caso desconocido"; fallos=1; continue
  fi
  if "caso_${c//-/_}"; then echo "OK $c"; else echo "FALLO $c"; fallos=1; fi
done
exit $fallos
