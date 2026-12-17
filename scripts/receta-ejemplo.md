+++
nombre = "Receta de ejemplo"
carpeta = "/tmp/claude-1000"

[[campo]]
id = "destino"
etiqueta = "Destino"
tipo = "lista"
opciones = ["azul", "verde"]

[[campo]]
id = "entrega"
etiqueta = "Entrega"
tipo = "texto"
defecto = "v1"
+++

# Receta de ejemplo

Receta de prueba de Arusty: sus pasos solo usan `echo`, `sleep` y `false` en `/tmp/claude-1000`.
Cada paso se ejecuta con su botón. Los campos de arriba llegan como `$destino` y `$entrega`.

## 1. Ver los valores

```sh
echo "destino: $destino"
echo "entrega: $entrega"
```

## 2. Esperar 10 s

Escribe una línea cada 50 ms (el escenario R de `scripts/perfil.sh` lo usa).

```bash
i=0
while [ "$i" -lt 200 ]; do i=$((i + 1)); echo "línea $i de 200"; sleep 0.05; done
```

## 3. Un paso que falla

`sh -e` para en el `false`: la última línea no sale.

```sh
echo "esto sale"
false
echo "esto no sale"
```

## 4. Publicar (pide confirmación)

```bash confirmar
echo "publicando $entrega en $destino"
```

## 5. Con fish

fish no para tras una orden que falla.

```fish
echo "antes"; false; echo "después"
```

## Solo texto

```text
echo "esto no es un paso: solo se ejecutan los bloques sh, bash y fish"
```
