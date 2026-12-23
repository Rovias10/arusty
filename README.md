# Arusty: a terminal for Claude Code and Codex sessions

**[Download for Windows and Linux](https://github.com/Rovias10/arusty/releases/latest)** · [Descargar para Windows y Linux](https://github.com/Rovias10/arusty/releases/latest)

![Four of the six skins: Clásico, Terminal, Retro and Píxel](assets/skins.gif)

*Four of the six skins: Clásico, Terminal, Retro and Píxel ([side by side](assets/skins.png)). Píxel New adds comic balloons and depth, and Cosmic puts them under a starry sky*

[English](#english) · [Español](#español)

## English

When you run many Claude Code and Codex sessions at once, you lose track of which one is waiting for you.
Arusty is a Rust terminal for Linux (Wayland) and Windows that shows every session, its live state, and takes you to the
one that needs you. It runs locally, with no network of its own and no telemetry.

| Feature | What it does |
|---|---|
| Sessions sidebar | Claude Code and Codex sessions by project, with live state (running, asking permission, your turn), prompt cache, RAM and CPU per pane |
| Notifications | A notification when a session asks for permission or ends its turn; its «Ir» (Go) button takes you to it |
| Chat mode | Claude Code without the console, with six skins that also paint the sidebar and the tabs. What you write during a turn reaches Claude at its next step, without interrupting it. Tables, folded details and simple `mermaid` diagrams are drawn |
| Canvas («Lienzo») | Your own web app inside Arusty (needs Chrome, Chromium or Edge): point at an element or an area and tell Claude what to change, let Claude use the same page with you, compare versions side by side, adjust spacing and colours by hand and pass them to the code, and see before and after |
| Keep going until… | «Sigue hasta que…»: a session works on its own in a sandbox until the check you choose passes, with limits of money, time and attempts. No network and no commits: you review and commit. Linux only, with `bwrap` |
| Drawings in answers | Charts, steps, trees, comparisons, `mermaid`, code tours and mock-ups you can touch |
| Side questions | Select a piece of an answer and ask about it, or type `/btw`: the answer goes to a note and never enters the conversation |
| Running strip | Every background agent and command of the session, with a stop button, and the GitHub checks after a push (read with your own `gh`) |
| Context window | What fills the context of the session, and what each MCP server costs, with a button to switch it off in that project |
| Handoff | «relevo» in the chat: Claude writes the prompt that continues the work in a new, smaller session; you review it before sending. The new session can start from a copy of a base session whose prompt cache is still alive |
| Viewers | A file explorer with thumbnails, images and git marks, files, the changes of a session (also the ones made with shell commands, with review findings on their line and which tests ran after them), its conversation, and a map of its subagents |
| Modules | Your own panels: live numbers, bars and tables from a command, and buttons that run commands |
| Terminal | Tabs and split panes, text rendered on the GPU, history search, command palette |
| Phone bridge | Follow and write to your sessions from your phone's browser; off until you turn it on, and the first access is accepted on the computer |
| `arusty-stats` | Token usage of Claude Code and Codex from their local files |

### How it compares

Claude Squad, Conductor and cmux are good at running many agents in parallel. Arusty starts from the other end: it
watches every Claude Code and Codex session on your machine, wherever you started it.

| Tool | What it is | Platforms |
|---|---|---|
| [Claude Squad](https://github.com/smtg-ai/claude-squad) | Terminal UI that runs several agents in tmux, each in its own git worktree | macOS, Linux |
| [Conductor](https://conductor.build) | Desktop app that runs several Claude Code agents in parallel worktrees | macOS |
| [cmux](https://github.com/manaflow-ai/cmux) | Terminal built on Ghostty, with vertical tabs and notifications for coding agents | macOS |
| **Arusty** | Terminal and session dashboard in one window | Linux (Wayland), Windows |

What Arusty adds, as far as we know (December 2026; open an issue if something here is wrong):

- **Sessions started anywhere.** Sessions from VS Code, another terminal or a script show up with their live state,
  because the state comes from Claude Code hooks, not from the process Arusty launched.
- **Chat without the console, with skins.** Six skins (Clásico, Terminal, Retro, Píxel, Píxel New and Cosmic) that paint the chat, the sidebar and the tabs.
- **What each session costs.** Prompt cache state per session, plan usage, and token use per project with `arusty-stats`.
- **Your own panels.** Modules turn any command into live numbers, bars, tables and buttons.

Windows has the same features except «Keep going until…». The canvas builds on Windows but nobody has tried it there yet: tell us how it goes.

### Install

**Windows 10 and 11.** Download `arusty-windows-x86_64.zip` from the [latest release](https://github.com/Rovias10/arusty/releases/latest), unzip it and
double-click `instalar.cmd`. It copies Arusty to your programs folder, adds it to the Start menu, turns notifications on
and adds the live-state hooks of Claude Code. To remove it: `arusty.exe desinstalar | Out-Host` in PowerShell.

**Linux (Wayland), without compiling.** Needs Vulkan and `wl-clipboard`. Download `arusty-linux-x86_64.tar.gz` from the
[latest release](https://github.com/Rovias10/arusty/releases/latest) and run:

```sh
tar -xzf arusty-linux-x86_64.tar.gz
arusty/instalar.sh
```

On Pop!_OS and Ubuntu, install first what it needs: `sudo apt install wl-clipboard mesa-vulkan-drivers`.

**Linux, from source.** Needs also stable Rust.

```sh
scripts/instalar.sh
```

Both install `~/.local/bin/arusty`, the icon and the launcher entry. They also add the live-state hooks to
`~/.claude/settings.json` and `~/.codex/hooks.json`, backing them up the first time. To remove them:
`python3 scripts/hooks.py --quitar`.

### Main shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Shift+P` | Palette with every action and its shortcut |
| `Ctrl+Shift+N` | New chat with Claude |
| `Ctrl+Shift+J` | Switch the pane between chat and console |
| `Ctrl+Shift+Space` | Go to the next session that is waiting |
| `Ctrl+Shift+L` / `Ctrl+Shift+X` | Canvas / file explorer |
| `Ctrl+Shift+T` / `Ctrl+Shift+W` | New tab / close pane |
| `Ctrl+Shift+D` / `Ctrl+Shift+E` | Split vertically / horizontally |

The skin is chosen in «Apariencia» → «Skin». Configuration lives in `~/.config/arusty/config.toml`.

### Modules

A module is a text file that shows live numbers and runs commands from buttons. Nothing is compiled. Put a `.toml`
in `~/.config/arusty/modulos/` and open it from the palette (`Ctrl+Shift+P`, «Módulo: <name>»). It opens in a new
pane, follows the skin, and is restored on startup. Editing the file takes effect without reopening the pane.

```toml
nombre = "Contenedores"            # title of the pane and of the palette entry; default: the file name
cada = 5                           # seconds between reads; minimum 1; default 10
leer = ["~/bin/estado-contenedores"]
limite = 30                        # seconds `leer` may take before it is cut; minimum 1; default 30
carpeta = "~"                      # working folder of every command; default ~
avisar = true                      # notifies when a block turns `error` and when it is back to `ok`; "aviso" also warns

[[boton]]
etiqueta = "Reiniciar"
comando = ["docker", "restart", "{contenedor}"]
confirmar = true                   # shows the exact command before running it

[[boton.campo]]
id = "contenedor"
etiqueta = "Contenedor"
tipo = "lista"                     # only the listed options are accepted
opciones = ["web", "base-de-datos", "cola"]

[[boton]]
etiqueta = "Ver registro"
comando = ["docker", "logs", "--tail", "{lineas}", "web"]

[[boton.campo]]
id = "lineas"
etiqueta = "Líneas"
tipo = "texto"                     # a value starting with «-» is rejected
defecto = "100"
```

- `leer` and `comando` are argv lists, with no shell. Write `["sh", "-c", "…"]` if you want pipes.
- A leading `~/` becomes your home folder. Nothing else is expanded.
- `{id}` becomes the value of the field `id` and stays one single argument. Other braces are left as they are.
- Unknown keys are an error with their line, so a typo such as `confirmr` cannot switch confirmation off.
- Without `leer` the module only has buttons; without buttons it only shows data.
- Only one button runs at a time per module. `Esc` in the pane stops it, and `leer` runs again when it ends.

`leer` prints a JSON object to stdout. Its `bloques` list has four kinds of block, each with an optional `titulo`
and an optional `estado` (`ok`, `aviso` or `error`):

```json
{"bloques": [
  {"tipo": "cifra", "titulo": "En marcha", "valor": "3", "estado": "ok"},
  {"tipo": "barra", "titulo": "Disco", "valor": 0.62, "texto": "62 %", "estado": "aviso"},
  {"tipo": "barra", "titulo": "Reparto", "partes": [{"nombre": "A", "valor": 0.9}, {"nombre": "B", "valor": 0.1}]},
  {"tipo": "tabla", "columnas": ["Nombre", "Estado"], "filas": [["web", "arriba"], ["cola", "parado"]]}
]}
```

If `leer` fails, takes longer than `limite` or prints something else, the pane keeps the last good blocks dimmed and
shows the error on top. `scripts/modulo-falso.sh` prints this format with changing numbers.

With `avisar = true` (or `"error"`), Arusty sends a desktop notification when a block changes to `error`, and another
one when it leaves it. With `avisar = "aviso"`, `aviso` notifies too. It only notifies on a change, never on every
read, and never on the first read. Blocks are matched by `titulo` (by position if they have none).
`scripts/modulo-falso.sh alerta` switches «En marcha» between `ok` and `error` every 10 s to try it.

### Rules

A rule says «when X happens, then Y». Rules live in `~/.config/arusty/reglas.toml`; the palette entry «Editar
reglas» creates it with commented examples and opens it. Saving the file takes effect without restarting.

```toml
[[regla]]
nombre = "Review when done"         # unique name
espera = 300                        # seconds between two firings for the same session; minimum 10; default 60

[regla.cuando]                      # exactly one trigger: estado, herramienta or modulo
estado = "tu-turno"                 # tu-turno, permiso, fallo, cerrada, corriendo or colgada
proyecto = "backend"                # optional filters: proyecto, titulo, cuenta (substrings, any case)
cuenta = "work"

[regla.entonces]                    # notificar, mensaje or both
mensaje = "Session «{titulo}» just finished a turn in {proyecto}. Review the last commit."

[regla.entonces.destino]            # which session gets the message; without it, the one that fired
proyecto = "backend"
cuenta = "reviewer"
```

- `herramienta = "git push"` fires when a session is about to run a tool whose detail contains that text.
  `modulo = "Health"` with `estado = "error"` (and an optional `bloque`) fires when a block of that module turns
  `error`. With `estado = "fallo"`, `fallo = "rate_limit"` filters by error kind.
- `notificar` sends a desktop notification. `mensaje` never sends anything by itself: it shows a card in the target
  pane, and only a mouse click sends it (in a console, «Escribir» types it without Enter). A `mensaje` cannot start
  with `/` or `!`.
- Templates: `{titulo}`, `{proyecto}`, `{sesion}`, `{estado}`, `{detalle}`, `{cuenta}`, `{modulo}` and `{bloque}`.
- A broken rule is skipped and reported with its line; the others keep working. More than 20 firings in a minute
  pause every rule; resume them from the palette.

## Español

Con muchas sesiones de Claude Code y Codex abiertas a la vez, no sabes cuál te está esperando. Arusty es una
terminal en Rust para Linux (Wayland) y Windows que enseña todas las sesiones y su estado en vivo, y te lleva a la que te
necesita. Funciona en local, sin red propia y sin telemetría.

| Función | Qué hace |
|---|---|
| Barra de sesiones | Sesiones de Claude Code y Codex por proyecto, con su estado en vivo (corriendo, pide permiso, tu turno), la caché de prompts y la RAM y CPU de cada panel |
| Notificaciones | Avisa cuando una sesión pide permiso o acaba su turno; «Ir» lleva a ella |
| Modo chat | Claude Code sin consola, con seis skins que pintan también la barra lateral y las pestañas. Lo que escribes durante un turno le llega a Claude en su siguiente paso, sin cortarlo. Las tablas, los detalles plegados y los diagramas `mermaid` sencillos salen dibujados |
| Lienzo | Tu propia web dentro de Arusty (necesita Chrome, Chromium o Edge): señala un elemento o una zona y di a Claude qué cambiar, deja que Claude use la misma página contigo, compara versiones una al lado de otra, ajusta márgenes y colores a mano y pásalos al código, y mira el antes y el después |
| Sigue hasta que… | Una sesión trabaja sola y aislada hasta que pasa la comprobación que elijas, con topes de dinero, tiempo e intentos. Sin red y sin commits: los revisas y los haces tú. Solo en Linux, con `bwrap` |
| Dibujos en las respuestas | Gráficas, pasos, árboles, comparaciones, `mermaid`, visitas al código y maquetas que se tocan |
| Al margen | Marca un trozo de una respuesta y pregunta por él, o escribe `/btw`: la contestación va a una nota y no entra en la conversación |
| En marcha | Los agentes y comandos en segundo plano de la sesión, con un botón para pararlos, y las pruebas de GitHub tras un push (leídas con tu `gh`) |
| Ventana de contexto | Qué ocupa el contexto de la sesión y cuánto cuesta cada servidor MCP, con un botón para apagarlo en ese proyecto |
| Relevo | «relevo» en el chat: Claude escribe el prompt con que una sesión nueva y más pequeña sigue el trabajo, y lo revisas antes de enviarlo. La sesión nueva puede partir de una copia de una sesión base con la caché de prompts viva |
| Visores | Un explorador de carpetas con miniaturas, imágenes y marcas de git, ficheros, los cambios de una sesión (también los hechos con comandos, con los avisos de revisión sobre su línea y qué pruebas se ejecutaron después), su conversación y el mapa de sus subagentes |
| Módulos | Tus propios paneles: cifras, barras y tablas en vivo desde un comando, y botones que ejecutan comandos |
| Terminal | Pestañas y paneles divididos, letra pintada en la GPU, búsqueda en el historial y paleta de órdenes |
| Puente del móvil | Seguir y escribir a tus sesiones desde el navegador del móvil; apagado hasta que lo enciendes, y el primer acceso se acepta en el ordenador |
| `arusty-stats` | Uso de tokens de Claude Code y Codex desde sus ficheros locales |

### Comparación

Claude Squad, Conductor y cmux sirven para lanzar muchos agentes en paralelo. Arusty empieza por el otro lado: vigila
todas las sesiones de Claude Code y Codex de tu máquina, las hayas abierto donde las hayas abierto.

| Herramienta | Qué es | Sistemas |
|---|---|---|
| [Claude Squad](https://github.com/smtg-ai/claude-squad) | Interfaz de terminal que lanza varios agentes en tmux, cada uno en su worktree de git | macOS, Linux |
| [Conductor](https://conductor.build) | Aplicación de escritorio que lanza varios agentes de Claude Code en worktrees en paralelo | macOS |
| [cmux](https://github.com/manaflow-ai/cmux) | Terminal sobre Ghostty, con pestañas verticales y avisos de los agentes | macOS |
| **Arusty** | Terminal y panel de sesiones en una sola ventana | Linux (Wayland), Windows |

Lo que añade Arusty, hasta donde sabemos (diciembre de 2026; abre un issue si algo no es correcto):

- **Sesiones abiertas en cualquier sitio.** Las sesiones de VS Code, de otra terminal o de un script salen con su
  estado en vivo, porque el estado llega por los hooks de Claude Code y no del proceso que lanza Arusty.
- **Chat sin consola, con skins.** Seis skins (Clásico, Terminal, Retro, Píxel, Píxel New y Cosmic) que pintan el chat, la barra lateral y las pestañas.
- **Lo que gasta cada sesión.** Estado de la caché de prompts de cada sesión, uso del plan y tokens por proyecto con
  `arusty-stats`.
- **Tus propios paneles.** Los módulos convierten cualquier comando en cifras, barras, tablas y botones en vivo.

En Windows funciona lo mismo menos «Sigue hasta que…». El Lienzo compila en Windows, pero nadie lo ha probado allí todavía: cuéntanos qué tal va.

### Instalar

**Windows 10 y 11.** Descarga `arusty-windows-x86_64.zip` de la [última release](https://github.com/Rovias10/arusty/releases/latest), descomprímelo y
haz doble clic en `instalar.cmd`. Copia Arusty a tu carpeta de programas, lo añade al menú Inicio, activa las
notificaciones y añade los hooks del estado en vivo de Claude Code. Para quitarlo: `arusty.exe desinstalar | Out-Host`
en PowerShell.

**Linux (Wayland), sin compilar.** Necesita Vulkan y `wl-clipboard`. Descarga `arusty-linux-x86_64.tar.gz` de la
[última release](https://github.com/Rovias10/arusty/releases/latest) y ejecuta:

```sh
tar -xzf arusty-linux-x86_64.tar.gz
arusty/instalar.sh
```

En Pop!_OS y Ubuntu, instala antes lo que necesita: `sudo apt install wl-clipboard mesa-vulkan-drivers`.

**Linux, desde el código.** Necesita además Rust estable.

```sh
scripts/instalar.sh
```

Las dos formas instalan `~/.local/bin/arusty`, el icono y la entrada del lanzador. También añaden los hooks del estado en vivo a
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
| `Ctrl+Shift+L` / `Ctrl+Shift+X` | Lienzo / explorador de ficheros |
| `Ctrl+Shift+T` / `Ctrl+Shift+W` | Pestaña nueva / cerrar panel |
| `Ctrl+Shift+D` / `Ctrl+Shift+E` | Dividir en vertical / en horizontal |

La skin se elige en «Apariencia» → «Skin». La configuración está en `~/.config/arusty/config.toml`
(`font.family`, `font.size`, `scrollback`, `dim_unfocused`, `editor`, `restore` y `[theme]`).

### Módulos

Un módulo es un fichero de texto que enseña datos en vivo y ejecuta comandos desde botones. No se compila nada.
Copia un `.toml` a `~/.config/arusty/modulos/` y ábrelo desde la paleta (`Ctrl+Shift+P`, «Módulo: <nombre>»). Se
abre en un panel nuevo, usa la skin elegida y se restaura al arrancar. Si editas el fichero, el cambio se ve sin
reabrir el panel.

```toml
nombre = "Contenedores"            # título del panel y de la entrada de la paleta; sin él, el nombre del fichero
cada = 5                           # segundos entre lecturas; mínimo 1; por defecto 10
leer = ["~/bin/estado-contenedores"]
limite = 30                        # segundos que puede tardar `leer` antes de cortarlo; mínimo 1; por defecto 30
carpeta = "~"                      # carpeta de trabajo de todos los comandos; por defecto ~
avisar = true                      # notifica cuando un bloque pasa a `error` y cuando vuelve a `ok`; "aviso" también avisa

[[boton]]
etiqueta = "Reiniciar"
comando = ["docker", "restart", "{contenedor}"]
confirmar = true                   # enseña el comando exacto antes de ejecutarlo

[[boton.campo]]
id = "contenedor"
etiqueta = "Contenedor"
tipo = "lista"                     # solo admite sus opciones
opciones = ["web", "base-de-datos", "cola"]

[[boton]]
etiqueta = "Ver registro"
comando = ["docker", "logs", "--tail", "{lineas}", "web"]

[[boton.campo]]
id = "lineas"
etiqueta = "Líneas"
tipo = "texto"                     # un valor que empieza por «-» se rechaza
defecto = "100"
```

- `leer` y `comando` son listas de argumentos (argv), sin shell. Para usar tuberías escribe `["sh", "-c", "…"]`.
- Un `~/` al principio se cambia por tu carpeta personal. No se expande nada más.
- `{id}` se cambia por el valor del campo `id` y sigue siendo un solo argumento. Otras llaves quedan tal cual.
- Una clave desconocida es un error con su línea: así una errata como `confirmr` no apaga la confirmación.
- Sin `leer`, el módulo solo tiene botones; sin botones, solo enseña datos.
- Solo corre un botón a la vez por módulo. `Esc` en el panel lo corta, y al acabar `leer` se ejecuta de nuevo.

`leer` escribe en stdout un objeto JSON. Su lista `bloques` admite cuatro formas de bloque, cada una con un
`titulo` opcional y un `estado` opcional (`ok`, `aviso` o `error`):

```json
{"bloques": [
  {"tipo": "cifra", "titulo": "En marcha", "valor": "3", "estado": "ok"},
  {"tipo": "barra", "titulo": "Disco", "valor": 0.62, "texto": "62 %", "estado": "aviso"},
  {"tipo": "barra", "titulo": "Reparto", "partes": [{"nombre": "A", "valor": 0.9}, {"nombre": "B", "valor": 0.1}]},
  {"tipo": "tabla", "columnas": ["Nombre", "Estado"], "filas": [["web", "arriba"], ["cola", "parado"]]}
]}
```

Si `leer` falla, tarda más de `limite` o escribe otra cosa, el panel conserva los últimos bloques buenos atenuados y
enseña el error arriba. `scripts/modulo-falso.sh` escribe este formato con números que cambian.

Con `avisar = true` (o `"error"`), Arusty manda una notificación cuando un bloque pasa a `error` y otra cuando sale
de él. Con `avisar = "aviso"`, el `aviso` también avisa. Solo avisa al cambiar de estado, nunca en cada lectura ni
en la primera. Los bloques se reconocen por su `titulo` (por su posición si no lo tienen).
`scripts/modulo-falso.sh alerta` cambia «En marcha» entre `ok` y `error` cada 10 s para probarlo.

### Reglas

Una regla dice «cuando pasa X, entonces Y». Las reglas van en `~/.config/arusty/reglas.toml`; la entrada «Editar
reglas» de la paleta lo crea con ejemplos comentados y lo abre. Al guardar el fichero, el cambio se ve sin reiniciar.

```toml
[[regla]]
nombre = "Revisor al acabar"        # nombre único
espera = 300                        # segundos entre dos disparos para la misma sesión; mínimo 10; por defecto 60

[regla.cuando]                      # un solo disparador: estado, herramienta o modulo
estado = "tu-turno"                 # tu-turno, permiso, fallo, cerrada, corriendo o colgada
proyecto = "backend"                # filtros opcionales: proyecto, titulo, cuenta (subcadenas, sin mayúsculas)
cuenta = "trabajo"

[regla.entonces]                    # notificar, mensaje o los dos
mensaje = "La sesión «{titulo}» acaba de terminar un turno en {proyecto}. Revisa el último commit."

[regla.entonces.destino]            # qué sesión recibe el mensaje; sin destino, la que disparó
proyecto = "backend"
cuenta = "revisor"
```

- `herramienta = "git push"` dispara cuando una sesión va a usar una herramienta cuyo detalle contiene ese texto.
  `modulo = "Salud"` con `estado = "error"` (y un `bloque` opcional) dispara cuando un bloque de ese módulo pasa a
  `error`. Con `estado = "fallo"`, `fallo = "rate_limit"` filtra por el tipo de error.
- `notificar` manda una notificación. `mensaje` nunca envía nada solo: sale una tarjeta en el panel de destino y solo
  un clic del ratón lo envía (en una consola, «Escribir» lo escribe sin Enter). Un `mensaje` no puede empezar por `/`
  ni por `!`.
- Plantillas: `{titulo}`, `{proyecto}`, `{sesion}`, `{estado}`, `{detalle}`, `{cuenta}`, `{modulo}` y `{bloque}`.
- Una regla rota se salta y se avisa con su línea; las demás siguen. Más de 20 disparos en un minuto pausan todas
  las reglas; se reanudan desde la paleta.

## Desarrollo / Development

```sh
cargo test
cargo clippy --all-targets
scripts/probar.sh      # instancia aislada / isolated instance
scripts/skins.sh       # capturas de las seis skins / screenshots of the six skins
```

## Licencia / License

Arusty es software libre bajo la [GPL-3.0 o posterior](LICENSE): puedes usarlo, estudiarlo, modificarlo y
redistribuirlo, y quien distribuya una versión modificada debe publicar su código con la misma licencia.
Además, por la sección 7(b) de la GPL, quien lo distribuya o publique una obra basada en él debe conservar el
fichero [NOTICE](NOTICE) y citar «Based on Arusty by Rodrigo Villanueva Asensio - https://github.com/Rovias10/arusty»
en su README.

Arusty is free software under the [GPL-3.0 or later](LICENSE): you can use, study, modify and redistribute it, and
anyone who distributes a modified version must publish its source under the same license.
In addition, under section 7(b) of the GPL, anyone who distributes it or publishes a work based on it must keep the
[NOTICE](NOTICE) file and credit "Based on Arusty by Rodrigo Villanueva Asensio - https://github.com/Rovias10/arusty"
in their README.
