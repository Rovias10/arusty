#!/bin/sh
# Escenarios de rendimiento de Óxido. Cada uno abre una ventana sin foco 8 s e imprime el perfil.
# Se lanzan con scripts/probar.sh (instancia aislada): no tocan el Óxido del usuario.
# Uso: scripts/perfil.sh [A|C|D|V|W]   (sin argumento: los cinco)
set -e
cd "$(dirname "$0")/.."
# probar.sh usa wayland-0 por defecto; en esta máquina el socket es wayland-1.
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-/run/user/$(id -u)/wayland-1}
OUT=/tmp/claude-1000/oxido-prueba/perfil.ppm
LOG=/tmp/claude-1000/oxido-prueba/oxido.log
mkdir -p "$(dirname "$OUT")"
# El perfil sale por stderr, que probar.sh guarda en $LOG: se imprime sin los avisos ni los cambios de estado.
run() { echo "=== $1"; shift; env OXIDO_PROFILE=1 OXIDO_SCREENSHOT=$OUT:8000 "$@" >/dev/null; grep -av -e aviso -e '^live:' "$LOG"; }
case "${1:-ACDVW}" in *A*) run "A: eco de tecla (20/s), barra visible" scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
case "${1:-ACDVW}" in *C*) run "C: avalancha de salida, 4 paneles" env OXIDO_BENCH_PANES=4 scripts/probar.sh -e sh -c 'while :; do ls -lR /usr/share/doc; done';; esac
case "${1:-ACDVW}" in *D*) run "D: salida tipo Claude Code (bordes, tildes, símbolos)" scripts/probar.sh -e sh scripts/salida-tipo-claude.sh;; esac
case "${1:-ACDVW}" in *V*) run "V: eco de tecla con el visor abierto en app.rs" env OXIDO_VISOR=crates/oxido/src/app.rs scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
# W usa el transcript de Claude más grande: es el peor caso de la vista «Conversación».
BIG=$(ls -S ~/.claude/projects/*/*.jsonl | head -1); BIG=$(basename "$BIG" .jsonl)
case "${1:-ACDVW}" in *W*) run "W: eco de tecla con la conversación abierta ($BIG)" env OXIDO_VISOR_CONVERSACION=$BIG scripts/probar.sh -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
