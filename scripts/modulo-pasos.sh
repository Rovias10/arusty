#!/bin/sh
# `leer` falso con un bloque `pasos` de los seis estados (hecho, actual, pendiente, bloqueado, manual y error) para
# probar y capturar el panel de un módulo. El paso actual lleva un botón con un campo secreto (va en `CLAVE_PRUEBA`) y
# `confirmar_texto`; el manual, un botón sin campos. Los botones solo hacen `echo`.
# Uso: `leer = ["<repo>/scripts/modulo-pasos.sh"]` en un .toml y `MODULO=<ese .toml> scripts/skins.sh`.
cat <<'JSON'
{"bloques": [
  {"tipo": "pasos", "titulo": "Entrega", "pasos": [
    {"titulo": "Construir la imagen", "detalle": "hace 4 min, 1m 20s", "estado": "hecho"},
    {"titulo": "Preparar el entorno", "detalle": "2 tareas en marcha", "estado": "actual",
     "boton": {"etiqueta": "Arrancar", "comando": ["sh", "-c", "echo arrancando; test -n \"$CLAVE_PRUEBA\" && echo con clave"],
               "confirmar_texto": "verde",
               "campo": [{"id": "clave", "etiqueta": "Clave", "tipo": "secreto", "env": "CLAVE_PRUEBA"}]}},
    {"titulo": "Probar el entorno", "estado": "pendiente"},
    {"titulo": "Activar la versión", "detalle": "espera a que responda", "estado": "bloqueado"},
    {"titulo": "Revisar los registros", "detalle": "a mano, antes de apagar", "estado": "manual",
     "boton": {"etiqueta": "Hecho", "comando": ["echo", "revisado"]}},
    {"titulo": "Limpiar la versión anterior", "detalle": "falló la última vez: tiempo agotado", "estado": "error"}
  ]}
]}
JSON
