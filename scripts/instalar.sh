#!/bin/sh
# Instala Óxido para el usuario actual: binario en ~/.local/bin, icono y entrada del lanzador de KDE.
# No necesita root. Para desinstalar, borra los cinco ficheros que imprime al final.
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
cargo build --release -p oxido -p movil

BIN="$HOME/.local/bin/oxido"
# Óxido solo lanza el puente del móvil si está junto a él.
MOVIL="$HOME/.local/bin/oxido-movil"
ICONS="$HOME/.local/share/icons/hicolor"
DESKTOP="$HOME/.local/share/applications/oxido.desktop"
mkdir -p "$(dirname "$BIN")" "$ICONS/scalable/apps" "$ICONS/256x256/apps" "$(dirname "$DESKTOP")"

install -m 755 target/release/oxido "$BIN"
install -m 755 target/release/oxido-movil "$MOVIL"
install -m 644 assets/oxido.svg "$ICONS/scalable/apps/oxido.svg"
rsvg-convert -w 256 -h 256 assets/oxido.svg -o "$ICONS/256x256/apps/oxido.png"

cat > "$DESKTOP" <<DESK
[Desktop Entry]
Type=Application
Name=Óxido
GenericName=Terminal para agentes
Comment=Terminal para supervisar Claude Code y Codex
Exec=$BIN
Icon=oxido
Terminal=false
Categories=System;TerminalEmulator;Development;
Keywords=terminal;claude;codex;agentes;
StartupWMClass=oxido
DESK

update-desktop-database "$(dirname "$DESKTOP")" 2>/dev/null || true
gtk-update-icon-cache -q "$ICONS" 2>/dev/null || true
kbuildsycoca6 >/dev/null 2>&1 || true

# Hooks de Claude Code y Codex para el estado en vivo (copia de seguridad la primera vez; no duplica).
python3 -I scripts/hooks.py

echo "Instalado:"
echo "  $BIN"
echo "  $MOVIL"
echo "  $ICONS/scalable/apps/oxido.svg"
echo "  $ICONS/256x256/apps/oxido.png"
echo "  $DESKTOP"
