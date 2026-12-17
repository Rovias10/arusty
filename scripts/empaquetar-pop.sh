#!/usr/bin/env bash
# Genera dist/arusty-instalador-pop.sh: un solo fichero con el código de Arusty (git archive HEAD en
# base64) y el instalador para Pop!_OS 24.04. Hay que compilar allí: el binario de CachyOS necesita glibc 2.44.
# Solo empaqueta lo que está en el último commit.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p dist
OUT=dist/arusty-instalador-pop.sh
{
  cat scripts/instalador-pop.cabecera.sh
  echo "__ARCHIVO__"
  git archive HEAD -- . ':!graphify-out' ':!docs' | gzip -9 | base64
} > "$OUT"
chmod +x "$OUT"
echo "Generado $OUT ($(wc -c < "$OUT") bytes)"
