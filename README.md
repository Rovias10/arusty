# Óxido

Terminal en Rust para supervisar agentes de código (Claude Code y Codex CLI) en Linux con Wayland.
Funciona en local, sin red propia y sin telemetría.

- Pestañas y paneles divididos, con la letra pintada en la GPU.
- Barra lateral con las sesiones de Claude Code y Codex por proyecto: estado en vivo (corriendo, pide permiso, tu turno), caché de prompts, RAM y CPU de cada panel.
- Notificación cuando una sesión pide permiso o acaba su turno; el botón «Ir» lleva a ella.
- Modo chat para Claude Code, con cuatro skins.
- Visor de ficheros, de los cambios de una sesión y de su conversación, y mapa de los subagentes.
- `oxido-stats`: uso de tokens de Claude Code y Codex desde sus ficheros locales.

## Instalar

Necesita Rust estable, Vulkan y `wl-clipboard`.

```sh
scripts/instalar.sh
```

Instala `~/.local/bin/oxido`, el icono y la entrada del lanzador. También añade los hooks del estado en vivo a
`~/.claude/settings.json` y `~/.codex/hooks.json`, con una copia de seguridad la primera vez. Para quitarlos:
`python3 scripts/hooks.py --quitar`.

Para Pop!_OS 24.04, `scripts/empaquetar-pop.sh` genera un instalador de un solo fichero.

## Atajos

| Atajo | Acción |
|---|---|
| `Ctrl+Shift+P` | Paleta con todas las acciones y sus atajos |
| `Ctrl+Shift+T` / `Ctrl+Shift+W` | Pestaña nueva / cerrar panel |
| `Ctrl+Shift+D` / `Ctrl+Shift+E` | Dividir en vertical / en horizontal |
| `Ctrl+Shift+N` | Chat nuevo con Claude |
| `Ctrl+Shift+J` | Cambiar el panel entre chat y consola |
| `Ctrl+Shift+B` | Mostrar u ocultar la barra lateral |
| `Ctrl+Shift+Espacio` | Ir a la siguiente sesión que espera |
| `Ctrl+Shift+F` | Buscar en el historial del panel |
| `Ctrl+=` / `Ctrl+-` | Letra de la consola |

El tamaño del chat y de la barra lateral se cambia en «Apariencia» → «Interfaz».

## Configuración

`~/.config/oxido/config.toml`: `font.family`, `font.size`, `font.line_height`, `scrollback`, `dim_unfocused`,
`editor`, `restore` y `[theme]`.

## Desarrollo

```sh
cargo test
cargo clippy --all-targets
scripts/probar.sh      # instancia aislada, con su propia base de datos y su propio socket
```
