#!/bin/sh
# Módulo falso para probar y medir los módulos personales sin depender de nada: escribe el JSON de `leer` con los
# cuatro tipos de bloque (cifra, barra, barra con partes y tabla) y números que cambian en cada llamada.
# Uso: `leer = ["<repo>/scripts/modulo-falso.sh"]` en un .toml; scripts/perfil.sh (escenario M) lo genera solo.
# Con el argumento `alerta`, «En marcha» pasa de ok a error y vuelve cada 10 s: sirve para probar `avisar = true`.
t=$(date +%s)
n=$((t % 7 + 1))
d=$((t % 100))
a=$((t % 90 + 5))
estado=ok
[ "$1" = alerta ] && [ $((t / 10 % 2)) = 1 ] && estado=error
cat <<JSON
{"bloques": [
  {"tipo": "cifra", "titulo": "En marcha", "valor": "$n", "estado": "$estado"},
  {"tipo": "barra", "titulo": "Disco", "valor": 0.$(printf %02d "$d"), "texto": "$d %", "estado": "aviso"},
  {"tipo": "barra", "titulo": "Reparto", "partes": [{"nombre": "A", "valor": 0.$(printf %02d "$a")}, {"nombre": "B", "valor": 0.$(printf %02d $((100 - a)))}]},
  {"tipo": "tabla", "columnas": ["Nombre", "Estado"], "filas": [["web", "arriba $n"], ["cola", "parado"], ["base", "$d"]]}
]}
JSON
