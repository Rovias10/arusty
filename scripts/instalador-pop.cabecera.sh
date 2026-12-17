#!/usr/bin/env bash
# Instalador de Arusty para Pop!_OS 24.04. Un solo fichero: lleva el código dentro (tar.gz en base64
# tras la línea __ARCHIVO__). Generado por scripts/empaquetar-pop.sh: no lo edites a mano.
set -euo pipefail

AZUL=$'\033[1;34m'; ROJO=$'\033[1;31m'; FIN=$'\033[0m'
msg() { printf '%s==>%s %s\n' "$AZUL" "$FIN" "$*"; }
fallo() { printf '%sError:%s %s\n' "$ROJO" "$FIN" "$*" >&2; exit 1; }

[ -f "$0" ] || fallo "Guarda el instalador en un fichero y ejecútalo con: bash arusty-instalador-pop.sh"
[ "$(id -u)" -ne 0 ] || fallo "No lo ejecutes como root ni con sudo. Pedirá la contraseña él solo cuando haga falta."
command -v apt-get >/dev/null || fallo "Este instalador es para Pop!_OS o Ubuntu: no encuentro apt-get."

# Paquetes. Compilar: build-essential (gcc para SQLite embebido), pkg-config y libzstd-dev (enlazar zstd).
# Ejecutar: libvulkan1 y mesa-vulkan-drivers (Vulkan), libwayland-client0 y libxkbcommon0 (se cargan en
# tiempo de ejecución, no al compilar). librsvg2-bin: icono. wl-clipboard: pegar imágenes en Claude Code.
# libnotify-bin: avisos. curl y ca-certificates: descargar rustup.
PAQUETES=(build-essential pkg-config libzstd-dev librsvg2-bin wl-clipboard libnotify-bin
          curl ca-certificates python3 libvulkan1 mesa-vulkan-drivers libwayland-client0 libxkbcommon0)

cat <<TXT

Arusty es una terminal para supervisar agentes de IA (Claude Code y Codex CLI).
Este instalador hace cinco cosas:

  1. Instala paquetes con apt (te pedirá tu contraseña de sudo):
     ${PAQUETES[*]}
  2. Instala Rust con rustup, solo si no tienes cargo.
  3. Compila Arusty desde el código que lleva dentro. Tarda unos minutos.
  4. Copia el binario a ~/.local/bin/arusty, el icono y la entrada del lanzador.
  5. Añade hooks de Arusty a ~/.claude/settings.json y a ~/.codex/hooks.json.
     Sirven para ver el estado de cada sesión. No tocan tus otros hooks.
     Antes de cambiar cada fichero guarda una copia: <fichero>.antes-de-arusty.

Se puede ejecutar varias veces sin duplicar nada.
TXT
if [ -r /dev/tty ]; then
  read -r -p "¿Seguir? [s/N] " resp < /dev/tty
  case "$resp" in s|S|si|SI|sí|Sí) ;; *) echo "Cancelado. No se ha cambiado nada."; exit 0;; esac
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

msg "Voy a pedir la contraseña de sudo para instalar paquetes."
sudo apt-get update
sudo apt-get install -y "${PAQUETES[@]}"

if ! command -v cargo >/dev/null && [ ! -x "$HOME/.cargo/bin/cargo" ]; then
  msg "Instalando Rust con rustup."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
fi
export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null || fallo "No encuentro cargo después de instalar Rust."

msg "Extrayendo el código."
mkdir "$TMP/src"
sed '1,/^__ARCHIVO__$/d' "$0" | base64 -d | tar -xz -C "$TMP/src"

msg "Compilando e instalando Arusty (unos minutos)."
sh "$TMP/src/scripts/instalar.sh"

# Copia de hooks.py para poder quitar los hooks sin el código fuente.
mkdir -p "$HOME/.local/share/arusty"
install -m 644 "$TMP/src/scripts/hooks.py" "$HOME/.local/share/arusty/hooks.py"

cat <<TXT

Arusty está instalado.

  Binario:   ~/.local/bin/arusty
  Lanzador:  búscalo como «Arusty» en el lanzador de aplicaciones (puede tardar unos segundos en salir).
  Terminal:  también puedes ejecutar «arusty» (si no lo encuentra, abre una terminal nueva).

Requisitos al ejecutarlo:
  - Vulkan. Hace falta un driver: Mesa (Intel, AMD) o el driver propietario de NVIDIA.
    Para comprobarlo: vulkaninfo --summary (paquete vulkan-tools).
  - El portapapeles solo funciona en Wayland. COSMIC, el escritorio de Pop!_OS 24.04, usa Wayland.
    En una sesión X11 no podrás copiar ni pegar.

Para desinstalar:
  1. Quita los hooks de Claude Code y Codex:
       python3 -I ~/.local/share/arusty/hooks.py --quitar
     Esto deja intactos tus demás hooks. Tus copias de seguridad siguen en
     ~/.claude/settings.json.antes-de-arusty y ~/.codex/hooks.json.antes-de-arusty.
  2. Borra los ficheros instalados:
       rm ~/.local/bin/arusty \\
          ~/.local/share/icons/hicolor/scalable/apps/arusty.svg \\
          ~/.local/share/icons/hicolor/256x256/apps/arusty.png \\
          ~/.local/share/applications/arusty.desktop
  3. Borra sus datos si quieres: rm -r ~/.local/share/arusty ~/.config/arusty
TXT
exit 0
