#!/bin/sh
# Instala Arusty para el usuario actual: binario en ~/.local/bin, icono y entrada del lanzador de KDE.
# No necesita root. Para desinstalar, borra los cinco ficheros que imprime al final.
set -e
cd "$(dirname "$0")"
if [ -f arusty ]; then
  # Paquete de la release: los binarios ya vienen compilados junto a este script.
  FROM=. SVG=arusty.svg HOOKS=hooks.py
else
  cd ..
  FROM=target/release SVG=assets/arusty.svg HOOKS=scripts/hooks.py
  export PATH="$HOME/.cargo/bin:$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
  cargo build --release -p arusty -p movil
fi

BIN="$HOME/.local/bin/arusty"
# Arusty solo lanza el puente del móvil si está junto a él.
MOVIL="$HOME/.local/bin/arusty-movil"
ICONS="$HOME/.local/share/icons/hicolor"
DESKTOP="$HOME/.local/share/applications/arusty.desktop"
mkdir -p "$(dirname "$BIN")" "$ICONS/scalable/apps" "$ICONS/256x256/apps" "$(dirname "$DESKTOP")"

install -m 755 "$FROM/arusty" "$BIN"
install -m 755 "$FROM/arusty-movil" "$MOVIL"
install -m 644 "$SVG" "$ICONS/scalable/apps/arusty.svg"
# El .png es para los lanzadores que no leen el .svg; sin rsvg-convert basta con el .svg.
if command -v rsvg-convert >/dev/null; then
  rsvg-convert -w 256 -h 256 "$SVG" -o "$ICONS/256x256/apps/arusty.png"
fi

cat > "$DESKTOP" <<DESK
[Desktop Entry]
Type=Application
Name=Arusty
GenericName=Terminal para agentes
Comment=Terminal para supervisar Claude Code y Codex
Exec=$BIN
Icon=arusty
Terminal=false
Categories=System;TerminalEmulator;Development;
Keywords=terminal;claude;codex;agentes;
StartupWMClass=arusty
DESK

# Hasta el 2026-12-17 se llamaba Óxido: `oxido` sigue funcionando (hooks o atajos viejos) y se quitan su icono y su
# entrada del lanzador.
ln -sf arusty "$HOME/.local/bin/oxido"
ln -sf arusty-movil "$HOME/.local/bin/oxido-movil"
rm -f "$HOME/.local/share/applications/oxido.desktop" "$ICONS/scalable/apps/oxido.svg" "$ICONS/256x256/apps/oxido.png"

update-desktop-database "$(dirname "$DESKTOP")" 2>/dev/null || true
gtk-update-icon-cache -q "$ICONS" 2>/dev/null || true
kbuildsycoca6 >/dev/null 2>&1 || true

# Hooks de Claude Code y Codex para el estado en vivo (copia de seguridad la primera vez; no duplica).
python3 -I "$HOOKS"

echo "Instalado:"
echo "  $BIN"
echo "  $MOVIL"
echo "  $ICONS/scalable/apps/arusty.svg"
if [ -f "$ICONS/256x256/apps/arusty.png" ]; then echo "  $ICONS/256x256/apps/arusty.png"; fi
echo "  $DESKTOP"
