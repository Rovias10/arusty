#!/bin/sh
# Escenarios de rendimiento de Arusty. Cada uno abre una ventana sin foco 8 s e imprime el perfil.
# Se lanzan con scripts/probar.sh (instancia aislada): no tocan el Arusty del usuario.
# Uso: scripts/perfil.sh [A|C|D|V|W|X|Y|M|R]   (sin argumento: todos). Con MEM=1 imprime también la RAM a los 6 s:
# PSS (/proc/<pid>/smaps_rollup) más la memoria DRM residente (drm-resident-system0, una vez por drm-client-id).
set -e
cd "$(dirname "$0")/.."
# probar.sh usa wayland-0 por defecto; en esta máquina el socket es wayland-1.
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-/run/user/$(id -u)/wayland-1}
OUT=/tmp/claude-1000/arusty-prueba/perfil.ppm
LOG=/tmp/claude-1000/arusty-prueba/arusty.log
mkdir -p "$(dirname "$OUT")"
# El perfil sale por stderr, que probar.sh guarda en $LOG: se imprime sin los avisos ni los cambios de estado.
mem() {
  pss=$(awk '/^Pss:/ {print $2}' "/proc/$1/smaps_rollup")
  drm=$(for f in /proc/"$1"/fdinfo/*; do awk '/^drm-client-id:/ {id=$2} /^drm-resident-system0:/ {print id, $2}' "$f" 2>/dev/null; done | sort -u | awk '{s += $2} END {print s + 0}')
  echo "  RAM          PSS $((pss / 1024)) MB + DRM $((drm / 1024)) MB = $(((pss + drm) / 1024)) MB"
}
run() {
  echo "=== $1"; shift
  env ARUSTY_PROFILE=1 ARUSTY_SCREENSHOT=$OUT:8000 "$@" >/dev/null &
  pid=$!
  if [ -n "$MEM" ]; then sleep 6; mem "$pid"; fi
  wait "$pid"
  grep -av -e aviso -e '^live:' "$LOG"
}
case "${1:-ACDVWXYMR}" in *A*) run "A: eco de tecla (20/s), barra visible" scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
case "${1:-ACDVWXYMR}" in *C*) run "C: avalancha de salida, 4 paneles" env ARUSTY_BENCH_PANES=4 scripts/probar.sh -e sh -c 'while :; do ls -lR /usr/share/doc; done';; esac
case "${1:-ACDVWXYMR}" in *D*) run "D: salida tipo Claude Code (bordes, tildes, símbolos)" scripts/probar.sh -e sh scripts/salida-tipo-claude.sh;; esac
case "${1:-ACDVWXYMR}" in *V*) run "V: eco de tecla con el visor abierto en app.rs" env ARUSTY_VISOR=crates/arusty/src/app.rs scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
# W usa el transcript de Claude más grande: es el peor caso de la vista «Conversación».
BIG=$(ls -S ~/.claude/projects/*/*.jsonl | head -1); BIG=$(basename "$BIG" .jsonl)
case "${1:-ACDVWXYMR}" in *W*) run "W: eco de tecla con la conversación abierta ($BIG)" env ARUSTY_VISOR_CONVERSACION=$BIG scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
# X: el chat abierto sobre el mismo transcript, sin proceso claude (no se envía nada). Se compara con A y W.
case "${1:-ACDVWXYMR}" in *X*) run "X: eco de tecla con un chat abierto ($BIG)" env ARUSTY_CHAT=$BIG scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
# Y: el chat recibe texto letra a letra (33 trozos por segundo) de scripts/claude-falso.sh.
case "${1:-ACDVWXYMR}" in *Y*) run "Y: eco de tecla con un chat recibiendo texto" env ARUSTY_CLAUDE="$PWD/scripts/claude-falso.sh" ARUSTY_CHAT="$(cat /proc/sys/kernel/random/uuid)" ARUSTY_CHAT_ENVIAR=hola scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
# M: un módulo abierto cuyo `leer` (scripts/modulo-falso.sh) cambia los datos cada segundo. Se compara con A.
MOD=/tmp/claude-1000/arusty-prueba/modulo-perfil.toml
case "${1:-ACDVWXYMR}" in *M*)
  printf 'nombre = "Prueba"\ncada = 1\nleer = ["%s/scripts/modulo-falso.sh"]\n' "$PWD" > "$MOD"
  run "M: eco de tecla con un módulo abierto (cada 1 s)" env ARUSTY_MODULO="$MOD" scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';;
esac
# R: la receta de ejemplo abierta con su paso 2 en marcha (una línea cada 50 ms durante 10 s). Se compara con A.
case "${1:-ACDVWXYMR}" in *R*) run "R: eco de tecla con una receta escribiendo una línea cada 50 ms" env ARUSTY_RECETA=scripts/receta-ejemplo.md ARUSTY_RECETA_PULSAR=2 scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
