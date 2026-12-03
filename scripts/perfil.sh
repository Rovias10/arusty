#!/bin/sh
# Escenarios de rendimiento de Óxido. Cada uno abre una ventana sin foco 8 s e imprime el perfil.
# Uso: scripts/perfil.sh [A|C|D|V]   (sin argumento: los cuatro)
set -e
cd "$(dirname "$0")/.."
T=./target/release/oxido
OUT=${TMPDIR:-/tmp}/Óxido-perfil.ppm
run() { echo "=== $1"; shift; OXIDO_PROFILE=1 OXIDO_SCREENSHOT=$OUT:8000 "$@" 2>&1 | grep -v aviso; }
case "${1:-ACDV}" in *A*) run "A: eco de tecla (20/s), barra visible" $T -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
case "${1:-ACDV}" in *C*) run "C: avalancha de salida, 4 paneles" env OXIDO_BENCH_PANES=4 $T -e sh -c 'while :; do ls -lR /usr/share/doc; done';; esac
case "${1:-ACDV}" in *D*) run "D: salida tipo Claude Code (bordes, tildes, símbolos)" $T -e sh scripts/salida-tipo-claude.sh;; esac
case "${1:-ACDV}" in *V*) run "V: eco de tecla con el visor abierto en app.rs" env OXIDO_VISOR=crates/oxido/src/app.rs $T -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
