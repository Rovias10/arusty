#!/bin/sh
# Lanza una instancia de Óxido aislada: base de datos, configuración, caché y socket propios.
# No toca nada del Óxido del usuario. Uso: scripts/probar.sh [args de oxido…]
# `exec` deja el PID de Óxido como `$!` de quien lanza el script. El registro de estados
# en vivo (`OXIDO_DEBUG_LIVE`) va a stderr, que se guarda en `oxido.log` (se vacía en cada arranque).
set -e
cd "$(dirname "$0")/.."
BASE=/tmp/claude-1000/oxido-prueba
# Con ruta relativa, Wayland la busca en XDG_RUNTIME_DIR: se fija antes de cambiarlo.
case "${WAYLAND_DISPLAY:-wayland-0}" in
  /*) ;;
  *) WAYLAND_DISPLAY=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/${WAYLAND_DISPLAY:-wayland-0} ;;
esac
export WAYLAND_DISPLAY
export XDG_RUNTIME_DIR=/tmp/claude-1000/rt
export XDG_DATA_HOME=$BASE/data XDG_CONFIG_HOME=$BASE/config XDG_CACHE_HOME=$BASE/cache
export OXIDO_DEBUG_LIVE=1
mkdir -p "$BASE/data" "$BASE/config" "$BASE/cache"
install -d -m 0700 "$XDG_RUNTIME_DIR"
echo "registro: $BASE/oxido.log"
exec ./target/release/oxido "$@" 2>"$BASE/oxido.log"
