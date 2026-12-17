#!/bin/sh
# Lanza una instancia de Arusty aislada: base de datos, configuración, caché y socket propios.
# No toca nada del Arusty del usuario. Uso: scripts/probar.sh [args de arusty…]
# `exec` deja el PID de Arusty como `$!` de quien lanza el script. El registro de estados
# en vivo (`ARUSTY_DEBUG_LIVE`) va a stderr, que se guarda en `arusty.log` (se vacía en cada arranque).
# Enlaza `bus` y `systemd` del XDG_RUNTIME_DIR real en el de la prueba, para que `systemd-run --user`
# funcione y cada panel salga en su scope. `SIN_SCOPE=1` quita esos enlaces: prueba sin bus de usuario.
# (No se llama `ARUSTY_*`: cualquier variable así desactiva la restauración.)
set -e
cd "$(dirname "$0")/.."
BASE=/tmp/claude-1000/arusty-prueba
# Con ruta relativa, Wayland la busca en XDG_RUNTIME_DIR: se fija antes de cambiarlo.
case "${WAYLAND_DISPLAY:-wayland-0}" in
  /*) ;;
  *) WAYLAND_DISPLAY=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/${WAYLAND_DISPLAY:-wayland-0} ;;
esac
export WAYLAND_DISPLAY
REAL_RT=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export XDG_RUNTIME_DIR=/tmp/claude-1000/rt
export XDG_DATA_HOME=$BASE/data XDG_CONFIG_HOME=$BASE/config XDG_CACHE_HOME=$BASE/cache
export ARUSTY_DEBUG_LIVE=1
mkdir -p "$BASE/data" "$BASE/config" "$BASE/cache"
install -d -m 0700 "$XDG_RUNTIME_DIR"
for n in bus systemd; do
  if [ -n "$SIN_SCOPE" ]; then
    rm -f "$XDG_RUNTIME_DIR/$n"
  elif [ "$REAL_RT" != "$XDG_RUNTIME_DIR" ] && [ -e "$REAL_RT/$n" ]; then
    ln -sfn "$REAL_RT/$n" "$XDG_RUNTIME_DIR/$n"
  fi
done
echo "registro: $BASE/arusty.log"
exec ./target/release/arusty "$@" 2>"$BASE/arusty.log"
