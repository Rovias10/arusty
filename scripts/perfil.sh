#!/bin/sh
# Escenarios de rendimiento de tuterm. Cada uno abre una ventana sin foco 8 s e imprime el perfil.
# Uso: scripts/perfil.sh [A|C|D]   (sin argumento: los tres)
set -e
cd "$(dirname "$0")/.."
T=./target/release/tuterm
OUT=${TMPDIR:-/tmp}/tuterm-perfil.ppm
run() { echo "=== $1"; shift; TUTERM_PROFILE=1 TUTERM_SCREENSHOT=$OUT:8000 "$@" 2>&1 | grep -v aviso; }
case "${1:-ACD}" in *A*) run "A: eco de tecla (20/s), barra visible" $T -e sh -c 'while :; do printf x; sleep 0.05; done';; esac
case "${1:-ACD}" in *C*) run "C: avalancha de salida, 4 paneles" env TUTERM_BENCH_PANES=4 $T -e sh -c 'while :; do ls -lR /usr/share/doc; done';; esac
case "${1:-ACD}" in *D*) run "D: salida tipo Claude Code (bordes, tildes, símbolos)" $T -e sh scripts/salida-tipo-claude.sh;; esac
