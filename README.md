# Óxido

![The four skins: Clásico, Terminal, Retro and Píxel](assets/skins.png)

*Clásico · Terminal (top) — Retro · Píxel (bottom)*

[English](#english) · [Español](#español)

## English

When you run many Claude Code and Codex sessions at once, you lose track of which one is waiting for you.
Óxido is a Rust terminal for Linux (Wayland) that shows every session, its live state, and takes you to the
one that needs you. It runs locally, with no network of its own and no telemetry.

| Feature | What it does |
|---|---|
| Sessions sidebar | Claude Code and Codex sessions by project, with live state (running, asking permission, your turn), prompt cache, RAM and CPU per pane |
| Notifications | A notification when a session asks for permission or ends its turn; its «Ir» (Go) button takes you to it |
| Chat mode | Claude Code without the console, with four skins that also paint the sidebar and the tabs |
| Viewers | Files, the changes of a session, its conversation, and a map of its subagents |
| Terminal | Tabs and split panes, text rendered on the GPU, history search, command palette |
| `oxido-stats` | Token usage of Claude Code and Codex from their local files |

### Install

Needs stable Rust, Vulkan and `wl-clipboard`.

```sh
scripts/instalar.sh
```

It installs `~/.local/bin/oxido`, the icon and the launcher entry. It also adds the live-state hooks to
`~/.claude/settings.json` and `~/.codex/hooks.json`, backing them up the first time. To remove them:
`python3 scripts/hooks.py --quitar`.

### Main shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Shift+P` | Palette with every action and its shortcut |
| `Ctrl+Shift+N` | New chat with Claude |
| `Ctrl+Shift+J` | Switch the pane between chat and console |
| `Ctrl+Shift+Space` | Go to the next session that is waiting |
| `Ctrl+Shift+T` / `Ctrl+Shift+W` | New tab / close pane |
| `Ctrl+Shift+D` / `Ctrl+Shift+E` | Split vertically / horizontally |

The skin is chosen in «Apariencia» → «Skin». Configuration lives in `~/.config/oxido/config.toml`.

## Español

Con muchas sesiones de Claude Code y Codex abiertas a la vez, no sabes cuál te está esperando. Óxido es una
terminal en Rust para Linux (Wayland) que enseña todas las sesiones y su estado en vivo, y te lleva a la que te
necesita. Funciona en local, sin red propia y sin telemetría.

| Función | Qué hace |
|---|---|
| Barra de sesiones | Sesiones de Claude Code y Codex por proyecto, con su estado en vivo (corriendo, pide permiso, tu turno), la caché de prompts y la RAM y CPU de cada panel |
| Notificaciones | Avisa cuando una sesión pide permiso o acaba su turno; «Ir» lleva a ella |
| Modo chat | Claude Code sin consola, con cuatro skins que pintan también la barra lateral y las pestañas |
| Visores | Ficheros, los cambios de una sesión, su conversación y el mapa de sus subagentes |
| Terminal | Pestañas y paneles divididos, letra pintada en la GPU, búsqueda en el historial y paleta de órdenes |
| `oxido-stats` | Uso de tokens de Claude Code y Codex desde sus ficheros locales |

### Instalar

Necesita Rust estable, Vulkan y `wl-clipboard`.

```sh
scripts/instalar.sh
```

Instala `~/.local/bin/oxido`, el icono y la entrada del lanzador. También añade los hooks del estado en vivo a
`~/.claude/settings.json` y `~/.codex/hooks.json`, con una copia de seguridad la primera vez. Para quitarlos:
`python3 scripts/hooks.py --quitar`.

Para Pop!_OS 24.04, `scripts/empaquetar-pop.sh` genera un instalador de un solo fichero.

### Atajos principales

| Atajo | Acción |
|---|---|
| `Ctrl+Shift+P` | Paleta con todas las acciones y sus atajos |
| `Ctrl+Shift+N` | Chat nuevo con Claude |
| `Ctrl+Shift+J` | Cambiar el panel entre chat y consola |
| `Ctrl+Shift+Espacio` | Ir a la siguiente sesión que espera |
| `Ctrl+Shift+T` / `Ctrl+Shift+W` | Pestaña nueva / cerrar panel |
| `Ctrl+Shift+D` / `Ctrl+Shift+E` | Dividir en vertical / en horizontal |

La skin se elige en «Apariencia» → «Skin». La configuración está en `~/.config/oxido/config.toml`
(`font.family`, `font.size`, `scrollback`, `dim_unfocused`, `editor`, `restore` y `[theme]`).

## Desarrollo / Development

```sh
cargo test
cargo clippy --all-targets
scripts/probar.sh      # instancia aislada / isolated instance
scripts/skins.sh       # capturas de las cuatro skins / screenshots of the four skins
```
