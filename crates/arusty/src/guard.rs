//! Guardia de producción: `arusty guardia`, hook `PreToolUse` de Claude Code con `matcher: "Bash|PowerShell"` (las
//! dos herramientas mandan la orden en `tool_input.command` y se comparan con las mismas reglas). Lee las reglas de
//! `guardia.toml` y, si una casa con la orden, pide a Claude Code que pregunte al usuario
//! (`permissionDecision: "ask"`). Nunca responde `deny` y siempre sale con 0.
//!
//! Sin fichero, con el fichero roto o sin reglas que valgan en este entorno, no escribe nada. Con reglas, falla cerrado:
//! si no puede leer la orden (entrada de más de `MAX_INPUT`, JSON roto, `Bash` o `PowerShell` sin `command`) o una
//! expresión falla al comparar, pregunta con el motivo `UNCHECKED`. También pregunta si comprobar la orden pasa de
//! `MAX_FORMS` formas, de `MAX_BYTES` o de `TIME_LIMIT`, si la orden lleva una expansión de llaves sin comillas
//! (`{a,b}`) y si no se ve lo que ejecuta (`pwsh -EncodedCommand`, `pwsh -File`, `iex $x`; ver `inners`).
//!
//! Cada regla se compara con varias formas de la orden (`candidates`): los trozos entre operadores, esos trozos sin
//! comillas, lo que va dentro de `sh -c`, `eval`, `$( … )`, comillas invertidas, `pwsh -Command`, `cmd /c` e `iex`,
//! y la orden entera sin comillas.
//! La guardia es una capa más de seguridad, no un sandbox: una orden bastante enrevesada (variables, base64) puede
//! pasar sin que ninguna regla case. Para cerrar el paso de verdad están los permisos de `settings.json`.

use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Motivo cuando hay reglas pero la orden no se pudo comprobar.
pub const UNCHECKED: &str = "Guardia: no se pudo comprobar la orden";

/// Tamaño máximo de la entrada del hook (bytes). Una entrada más larga no se comprueba y se pregunta.
pub(crate) const MAX_INPUT: u64 = 1 << 20;

/// Límites del trabajo de comprobar una orden: formas, bytes de todas las formas y tiempo. Al pasarlos, se pregunta.
pub(crate) const MAX_FORMS: usize = 2000;
const MAX_BYTES: usize = 4 * MAX_INPUT as usize;
/// En los tests, más tiempo: con la máquina cargada, 20 ms de reloj no bastan ni para una orden corta y fallaba uno al azar.
const TIME_LIMIT: std::time::Duration = std::time::Duration::from_millis(if cfg!(test) { 300 } else { 20 });

/// Niveles de `sh -c`, `eval`, `$( … )` y comillas invertidas que se abren.
pub(crate) const DEPTH: usize = 3;

/// Lo que escribe «Editar reglas de la guardia» la primera vez.
const EXAMPLE: &str = r#"# Guardia de producción de Arusty. Antes de cada orden de Bash o de PowerShell, Claude Code ejecuta
# `arusty guardia`: si una regla casa con la orden, Claude pregunta antes de ejecutarla, aunque vaya en modo auto.
# La orden se parte por &&, ||, ;, |, & y saltos de línea (fuera de comillas). Cada regla se compara con cada trozo,
# con el trozo sin comillas, con lo que va dentro de sh -c, eval, $( ), comillas invertidas, pwsh -Command, cmd /c
# e iex, y con la orden entera. Una orden codificada (pwsh -EncodedCommand) o un guion (pwsh -File) siempre pregunta.
# Usa \b y no ^ para que la regla case también tras `env X=1` o dentro de `sh -c "…"`.
# La guardia es una capa más, no un sandbox: una orden muy enrevesada (variables, base64) puede pasar.
#   nombre        lo que sale en la tarjeta de permiso: «Guardia: <nombre>»
#   orden         expresión regular
#   solo_entorno  opcional: la regla solo vale en los paneles con ese entorno (ARUSTY_ENTORNO)
# Quita el # de las reglas que quieras usar.

# [[regla]]
# nombre = "cambiar balanceadores"
# orden = '\baws elbv2 (modify|delete|create)-'
# solo_entorno = "prod"

# [[regla]]
# nombre = "cambiar servicios de ECS"
# orden = '\baws ecs (update-service|delete-)'
# solo_entorno = "prod"

# [[regla]]
# nombre = "terraform apply o destroy"
# orden = '\bterraform (apply|destroy)\b'

# [[regla]]
# nombre = "push forzado"
# orden = '\bgit push\b.*--force'

# [[regla]]
# nombre = "kubectl delete"
# orden = '\bkubectl delete\b'
"#;

/// `$XDG_CONFIG_HOME/arusty/guardia.toml` (por defecto `~/.config/arusty/guardia.toml`).
pub fn path() -> PathBuf {
    crate::config_path().with_file_name("guardia.toml")
}

/// Crea el fichero con las reglas de ejemplo comentadas si no existe. Hace E/S.
pub fn create(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => f.write_all(EXAMPLE.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Carácter de escape de una orden de Bash (y de `sh -c`, `eval`…).
pub(crate) const BASH: char = '\\';
/// Carácter de escape de una orden de PowerShell (herramienta `PowerShell`, `pwsh -c`, `iex`, `cmd /c`): allí `\`
/// separa carpetas (`C:\temp\`) y no escapa nada.
pub(crate) const PS: char = '`';
/// Carácter de escape de cmd (cada orden de `cmd /c`, ya partida con `cmd_split`): `^a` es `a` y `^^` es `^`.
const CMD: char = '^';

/// Trozos de una orden de shell: la parte por `&&`, `||`, `;`, `|`, `|&`, `&` y saltos de línea que no van entre
/// comillas ni escapados con `esc` (`BASH` o `PS`). Un `&` de redirección (`2>&1`, `>&`, `&>`) no parte. Cada trozo va
/// sin espacios a los lados, sin `&`, `|`, `(` ni `{` delante y sin `)` ni `}` detrás (`(cd x && make)` da `cd x` y
/// `make`). Los trozos vacíos se descartan.
pub fn split(cmd: &str, esc: char) -> Vec<&str> {
    let e = esc as u8;
    let b = cmd.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i, mut quote) = (0, 0, None::<u8>);
    let mut push = |from: usize, to: usize| {
        let piece = cmd[from..to]
            .trim_start_matches(|c: char| c.is_whitespace() || "&|({".contains(c))
            .trim_end_matches(|c: char| c.is_whitespace() || ")}".contains(c));
        if !piece.is_empty() {
            out.push(piece);
        }
    };
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(b'"') if c == e => i += 1,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                _ if c == e => i += 1,
                b'\'' | b'"' => quote = Some(c),
                b';' | b'\n' | b'|' | b'&' => {
                    let next = b.get(i + 1).copied();
                    let redirect = c == b'&' && next != Some(b'&') && (i > 0 && matches!(b[i - 1], b'>' | b'<') || next == Some(b'>'));
                    if !redirect {
                        push(start, i);
                        // `&&`, `||` y `|&` son un solo separador.
                        if matches!((c, next), (b'&', Some(b'&')) | (b'|', Some(b'|' | b'&'))) {
                            i += 1;
                        }
                        start = i + 1;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    push(start.min(b.len()), b.len());
    out
}

/// `s` sin comillas y con los escapes (`esc` y un carácter) cambiados por el carácter: `ter'raform' \apply` da
/// `terraform apply` en Bash, y `` a`ws `` da `aws` en PowerShell.
fn unquote(s: &str, esc: char) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {}
            _ if c == esc => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// Palabras de un trozo como las ve la shell: separadas por espacios fuera de comillas, sin comillas ni escapes. `esc`
/// es el carácter de escape: `\` en las shells de Unix y la comilla invertida en PowerShell (allí `\` separa carpetas).
pub fn words(s: &str, esc: char) -> Vec<String> {
    let (mut out, mut cur, mut quote, mut has) = (Vec::new(), String::new(), None::<char>, false);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                has = true;
            }
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), c) if c == esc => {
                cur.extend(chars.next());
                has = true;
            }
            (_, c) => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Nombre en minúsculas del parámetro `arg` de `pwsh`/`powershell`, sin el `-`, `--` o `/` de delante (`-Enc` da
/// `enc`). `None` si `arg` no es un parámetro con nombre (`deploy.ps1`, `-`, `/tmp/x.ps1`).
fn ps_param(arg: &str) -> Option<String> {
    let name = arg.strip_prefix(['-', '/'])?.trim_start_matches('-').to_ascii_lowercase();
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphabetic())).then_some(name)
}

/// `name` (de `ps_param`) es `full` o un prefijo suyo de al menos `min` letras: PowerShell acepta cualquier prefijo
/// sin ambigüedad (`-enc`, `-Comm`).
fn is_param(name: &str, full: &str, min: usize) -> bool {
    name.len() >= min && full.starts_with(name)
}

/// Lo que ejecuta `pwsh` (`pwsh` es `true`) o `powershell` con los argumentos `args`: el resto tras `-Command` (o
/// cualquier prefijo: `-c`, `-Comm`) o, en `powershell`, desde el primer argumento suelto. `Err` si no se puede saber:
/// `-EncodedCommand` (`-e`, `-ec`, `-enc`…; no se decodifica), un guion (`-File`, o en `pwsh` el primer argumento
/// suelto), la entrada estándar (`-Command -`) o un argumento con `-` o `/` delante que no es un parámetro (`-enc X`
/// en una sola palabra). `Ok(None)` si no ejecuta ninguna orden (`pwsh -NoProfile`).
fn ps_command(args: &[String], pwsh: bool) -> Result<Option<String>, ()> {
    // Parámetros que llevan valor: la palabra siguiente es suya. Si falta uno, su valor se lee como argumento suelto,
    // que pregunta (`pwsh`) o se compara como orden (`powershell`).
    const VALUED: [(&str, usize); 10] = [
        ("executionpolicy", 2),
        ("windowstyle", 1),
        ("workingdirectory", 2),
        ("inputformat", 2),
        ("outputformat", 1),
        ("configurationname", 3),
        ("custompipename", 2),
        ("settingsfile", 2),
        ("version", 1),
        ("psconsolefile", 1),
    ];
    let command = |parts: Vec<&str>| match parts.join(" ") {
        c if c.trim() == "-" => Err(()),
        c if c.trim().is_empty() => Ok(None),
        c => Ok(Some(c)),
    };
    let rest = |k: usize| args[k..].iter().map(String::as_str);
    let mut k = 0;
    while k < args.len() {
        let a = args[k].as_str();
        if !a.starts_with(['-', '/']) {
            return if pwsh { Err(()) } else { command(rest(k).collect()) };
        }
        // `-Param:valor` lleva el valor pegado. Un parámetro que no se entiende (`-enc X` en una sola palabra, la
        // lista `-NoP,-enc`) pregunta.
        let (name, value) = a.split_once(':').map_or((a, None), |(n, v)| (n, Some(v)));
        let n = ps_param(name).ok_or(())?;
        if hides(&n) {
            return Err(());
        }
        if is_param(&n, "command", 1) || is_param(&n, "commandwithargs", 1) || n == "cwa" {
            return command(value.into_iter().chain(rest(k + 1)).collect());
        }
        let valued = VALUED.iter().any(|&(full, min)| is_param(&n, full, min)) || matches!(n.as_str(), "ep" | "wd" | "if" | "of");
        k += if valued && value.is_none() { 2 } else { 1 };
    }
    Ok(None)
}

/// El parámetro `n` (de `ps_param`) de `pwsh`/`powershell` esconde lo que se ejecuta: `-EncodedCommand`,
/// `-EncodedArguments` o `-File`, o un prefijo suyo (`-e`, `-enc`, `-f`), y los alias `-ec` y `-ea`.
fn hides(n: &str) -> bool {
    is_param(n, "encodedcommand", 1) || is_param(n, "encodedarguments", 1) || n == "ec" || n == "ea" || is_param(n, "file", 1)
}

/// Órdenes que un trozo ejecuta por dentro: lo de `$( … )` y entre comillas invertidas, el guion de `sh -c`,
/// `bash -c`, `zsh -c` y `fish -c` (también `-lc`, `-ec`…) y lo que sigue a `eval`. De PowerShell y cmd: lo de
/// `pwsh`/`powershell -Command` (`ps_command`), `cmd /c` (o `/k`, `/r`), `iex`/`Invoke-Expression` y `& { … }`/`. { … }`.
/// `None` si pasan de `MAX_FORMS` órdenes o de `MAX_BYTES` (cada `$(` copia hasta el final del trozo y `$($($(…`
/// crecería con el cuadrado) y si no se ve lo que ejecutan: una orden codificada, un guion de PowerShell o un `iex`
/// sin texto literal (`iex $x`, `… | iex`). `esc` es el escape del trozo (`BASH` o `PS`); cada orden de dentro va con
/// el suyo: `BASH` dentro de `sh -c` y `eval`, `PS` dentro de PowerShell y cmd, y el del trozo dentro de `$( … )`.
pub(crate) fn inners(piece: &str, esc: char) -> Option<Vec<(String, char)>> {
    let mut out = Vec::new();
    let b = piece.as_bytes();
    let (mut from, mut bytes) = (0, 0);
    while let Some(k) = piece[from..].find("$(") {
        if out.len() > MAX_FORMS || bytes > MAX_BYTES {
            return None;
        }
        let start = from + k + 2;
        let (mut depth, mut j) = (1, start);
        while j < b.len() {
            match b[j] {
                b'(' => depth += 1,
                b')' if depth == 1 => break,
                b')' => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        bytes += j - start;
        out.push((piece[start..j].to_string(), esc));
        from = start;
    }
    // Las comillas invertidas solo ejecutan en Bash; en PowerShell escapan.
    if esc == BASH {
        out.extend(piece.split('`').skip(1).step_by(2).map(|s| (s.to_string(), BASH)));
    }
    let w = words(piece, esc);
    let mut eval = false;
    for (k, word) in w.iter().enumerate() {
        match word.rsplit('/').next().unwrap_or(word) {
            // Un solo `eval` por trozo: los siguientes los abre el nivel de abajo.
            "eval" if !eval => {
                eval = true;
                out.push((w[k + 1..].join(" "), BASH));
            }
            "sh" | "bash" | "zsh" | "fish" => {
                let flag = w[k + 1..].iter().position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'));
                out.extend(flag.and_then(|f| w.get(k + 2 + f)).map(|s| (s.clone(), BASH)));
            }
            _ => {}
        }
    }
    // Bloque de PowerShell: `. { … }` (`& { … }` ya lo quita `split`).
    if let Some(block) = piece.strip_prefix('.').map(str::trim_start).and_then(|r| r.strip_prefix('{')) {
        out.push((block.trim_end_matches('}').to_string(), PS));
    }
    // PowerShell y cmd: una sola orden por trozo (lo que sigue lo abre el nivel de abajo), así el trozo se copia una vez.
    // Cada búsqueda de parámetros para en el primer argumento suelto: `cmd cmd cmd…` no crece con el cuadrado.
    // Las palabras se leen con el escape del trozo, que decide lo que de verdad reciben `pwsh` y `cmd`. Si leídas como
    // PowerShell salen otras (una ruta `"C:\…\pwsh.exe"` en Bash), se miran también así.
    let other = (esc != PS).then(|| words(piece, PS)).filter(|p| *p != w);
    for w in std::iter::once(w).chain(other) {
        for (k, word) in w.iter().enumerate() {
            let rest = &w[k + 1..];
            match crate::plataforma::exe_stem(word.rsplit(['/', '\\']).next().unwrap_or(word)).as_str() {
                name @ ("pwsh" | "powershell") => {
                    // Como argumento de otra orden (`Start-Process powershell -ArgumentList '-NoP','-enc',…`), sus
                    // argumentos pueden ir juntos en una palabra o en una lista: un `-enc` o un `-File` entre ellos pregunta.
                    let token = |c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '/');
                    if k > 0 && rest.iter().flat_map(|a| a.split(token)).filter_map(ps_param).any(|n| hides(&n)) {
                        return None;
                    }
                    // Sin orden (`Ok(None)`), `ps_command` ya ha leído todos los argumentos que siguen.
                    out.extend(ps_command(rest, name == "pwsh").ok()?.map(|c| (c, PS)));
                    break;
                }
                // `cmd /s /c orden`, `cmd /corden`.
                "cmd" => {
                    let Some(c) = rest.iter().take_while(|a| a.starts_with('/')).position(|a| cmd_switch(a)) else { continue };
                    let line = std::iter::once(&rest[c][2..]).chain(rest[c + 1..].iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
                    out.extend(cmd_lines(&line)?.into_iter().map(|p| (p, CMD)));
                    // Dentro de otro cmd, `words` ya quitó las comillas: al juntar, `"x&y"` partiría en el `&`. Se mira
                    // también el texto tal cual tras el `/c`, que es lo que lee el cmd de dentro.
                    if esc == CMD
                        && let Some(raw) = cmd_line(piece)
                    {
                        out.extend(cmd_lines(raw)?.into_iter().map(|p| (p, CMD)));
                    }
                    // `cmd /c cmd /c "kubectl … "x&y" …"`: el cmd de fuera partiría la línea del de dentro en el `&`. Se
                    // añaden también las órdenes del de dentro, leídas de su texto tal cual.
                    if let Some(raw) = cmd_line(&line) {
                        out.extend(cmd_lines(raw)?.into_iter().map(|p| (p, CMD)));
                    }
                    break;
                }
                "iex" | "invoke-expression" => {
                    let rest = if rest.first().and_then(|a| ps_param(a)).is_some_and(|n| is_param(&n, "command", 1)) { &rest[1..] } else { rest };
                    let text = rest.join(" ");
                    // Sin texto (lo lee de la tubería), con una variable o con una expresión: no se ve qué ejecuta.
                    if text.trim().is_empty() || text.contains(['$', '(']) {
                        return None;
                    }
                    out.push((text, PS));
                    break;
                }
                _ => {}
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    (out.len() <= MAX_FORMS && out.iter().map(|o| o.0.len()).sum::<usize>() <= MAX_BYTES).then_some(out)
}

/// `/c`, `/k` o `/r` (también pegado a la orden: `/corden`): el parámetro de `cmd` tras el que va la orden.
fn cmd_switch(arg: &str) -> bool {
    matches!(arg.as_bytes(), [b'/', b'c' | b'C' | b'k' | b'K' | b'r' | b'R', ..])
}

/// El texto tal cual, con sus comillas, tras el `/c` (`cmd_switch`) del primer `cmd` de `piece`, un trozo de cmd.
/// Las palabras se separan por espacios fuera de comillas dobles, como en cmd. `None` si no hay `cmd` con `/c`.
fn cmd_line(piece: &str) -> Option<&str> {
    let (mut tokens, mut start, mut quote) = (vec![], None, false);
    for (i, c) in piece.char_indices() {
        quote ^= c == '"';
        if c.is_whitespace() && !quote {
            tokens.extend(start.take().map(|s| (s, &piece[s..i])));
        } else if start.is_none() {
            start = Some(i);
        }
    }
    tokens.extend(start.map(|s| (s, &piece[s..])));
    let is_cmd = |(_, t): &(usize, &str)| {
        let t = t.replace('"', "");
        crate::plataforma::exe_stem(t.rsplit(['/', '\\']).next().unwrap_or(&t)) == "cmd"
    };
    let k = tokens.iter().position(is_cmd)?;
    let (at, _) = tokens[k + 1..].iter().take_while(|(_, t)| t.starts_with('/')).find(|(_, t)| cmd_switch(t))?;
    Some(&piece[at + 2..])
}

/// Órdenes de la línea `line` de un `cmd /c` (`cmd_split`). Si empieza por `"`, también las de la línea sin su primera
/// ni su última comilla: cmd las quita así cuando hay más de dos (`/c "kubectl … "x&y" …"`). `None` como `cmd_split`.
fn cmd_lines(line: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = cmd_split(line)?.into_iter().map(str::to_string).collect();
    if let Some(rest) = line.trim_start().strip_prefix('"')
        && let Some(end) = rest.rfind('"')
    {
        let stripped = format!("{}{}", &rest[..end], &rest[end + 1..]);
        out.extend(cmd_split(&stripped)?.into_iter().map(str::to_string));
    }
    Some(out)
}

/// Órdenes de una línea de cmd (`cmd /c …`): la parte por `&`, `|` y saltos de línea fuera de comillas dobles (`&&` y
/// `||` dejan un trozo vacío, que se descarta). Fuera de comillas, `^` escapa el carácter siguiente: `^&` no parte. Los
/// trozos se quedan con sus `^`; `collect` los quita con el escape `CMD`. Las comillas simples y la comilla invertida no
/// son especiales en cmd. Con alguna `"`, añade los trozos de partir sin comillas y, desde cada `&` o `|`, el resto de la
/// línea: al pasar los argumentos, PowerShell y Bash vuelven a poner comillas, y cmd puede recibir otras que las que se
/// reconstruyen aquí (`a" "b & kubectl … "x&y" …"`: la orden va del `&` al final). `None` si pasa de `MAX_FORMS` trozos
/// o de `MAX_BYTES`.
fn cmd_split(line: &str) -> Option<Vec<&str>> {
    fn split<'a>(line: &'a str, quotes: bool, out: &mut Vec<&'a str>) -> Option<()> {
        let b = line.as_bytes();
        let (mut start, mut i, mut quote) = (0, 0, false);
        while i < b.len() {
            match b[i] {
                b'"' if quotes => quote = !quote,
                b'^' if !quote => i += 1,
                b'&' | b'|' | b'\n' if !quote => {
                    out.push(&line[start..i]);
                    if !quotes {
                        out.push(&line[i + 1..]);
                    }
                    start = i + 1;
                }
                _ => {}
            }
            i += 1;
            // Cada resto copia hasta el final de la línea: se corta antes de crecer con el cuadrado.
            if out.len() > 2 * MAX_FORMS {
                return None;
            }
        }
        out.push(&line[start.min(b.len())..]);
        Some(())
    }
    let mut out = Vec::new();
    split(line, true, &mut out)?;
    if line.contains('"') {
        split(line, false, &mut out)?;
    }
    out.retain(|p| !p.trim().is_empty());
    (out.len() <= MAX_FORMS && out.iter().map(|p| p.len()).sum::<usize>() <= MAX_BYTES).then_some(out)
}

/// `cmd` sin las continuaciones de línea (`esc` seguido de salto de línea; en PowerShell también de `\r\n`) fuera de
/// comillas simples, como hace la shell antes de partir la orden.
pub(crate) fn join_lines(cmd: &str, esc: char) -> String {
    let mut out = String::with_capacity(cmd.len());
    let (mut chars, mut quote) = (cmd.chars(), None::<char>);
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None | Some('"'), _) if c == esc => match chars.next() {
                Some('\n') => {}
                Some('\r') if esc == PS && chars.clone().next() == Some('\n') => {
                    chars.next();
                }
                Some(n) => {
                    out.push(c);
                    out.push(n);
                }
                None => out.push(c),
            },
            (None, '\'' | '"') => {
                quote = Some(c);
                out.push(c);
            }
            (Some(q), c) if c == q => {
                quote = None;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// `cmd` lleva una expansión de llaves sin comillas con coma (`{a,b}`): la shell la convierte en palabras que las
/// reglas no ven. Cuenta también `{a,'b c'}` y `{a,{b}}`. No cuentan `${x,,}` ni un grupo `{ a; b; }` (un espacio o un
/// operador sin comillas cierran la palabra).
fn braces(cmd: &str, esc: char) -> bool {
    // Una entrada por `{` abierta en la palabra: `PARAM` para `${`, `COMMA` si ya lleva una coma sin comillas.
    const OPEN: u8 = 0;
    const COMMA: u8 = 1;
    const PARAM: u8 = 2;
    let b = cmd.as_bytes();
    let (mut i, mut quote, mut open) = (0, None::<u8>, Vec::new());
    while i < b.len() {
        let c = b[i];
        match (quote, c) {
            (None | Some(b'"'), _) if c == esc as u8 => i += 1,
            (None, b'\'' | b'"') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, b'{') => open.push(if i > 0 && b[i - 1] == b'$' { PARAM } else { OPEN }),
            (None, b',') => {
                if let Some(top) = open.last_mut().filter(|t| **t == OPEN) {
                    *top = COMMA;
                }
            }
            (None, b'}') if open.pop() == Some(COMMA) => return true,
            (None, _) if c.is_ascii_whitespace() || b";|&<>()".contains(&c) => open.clear(),
            _ => {}
        }
        i += 1;
    }
    false
}

/// Todas las formas de `cmd` con las que se compara cada regla: la orden entera sin comillas y, de cada trozo
/// (`split`), el trozo, el trozo sin comillas y, hasta `DEPTH` niveles, las formas de lo que ejecuta por dentro.
/// Antes quita las continuaciones de línea (`join_lines`). `esc` es el escape de la orden (`BASH` o `PS`). `None` si
/// hay que preguntar sin comparar: una expansión de llaves (`braces`), una orden dentro de otra más allá de `DEPTH`
/// niveles, lo que `inners` no puede ver o pasar de `MAX_FORMS`, de `MAX_BYTES` o de `deadline`.
pub fn candidates(cmd: &str, deadline: std::time::Instant, esc: char) -> Option<Vec<String>> {
    struct Work {
        out: Vec<String>,
        bytes: usize,
        deadline: std::time::Instant,
    }
    impl Work {
        fn push(&mut self, form: String) -> Option<()> {
            self.bytes += form.len();
            self.out.push(form);
            (self.out.len() <= MAX_FORMS && self.bytes <= MAX_BYTES && std::time::Instant::now() < self.deadline).then_some(())
        }
    }
    fn collect(cmd: &str, esc: char, depth: usize, w: &mut Work) -> Option<()> {
        let cmd = join_lines(cmd, esc);
        // Solo Bash expande llaves: en PowerShell `{…}` es un bloque o un hashtable (`@{a=1,2}`) y cmd no las expande.
        if esc == BASH && braces(&cmd, esc) {
            return None;
        }
        w.push(unquote(&cmd, esc))?;
        for piece in split(&cmd, esc) {
            let plain = unquote(piece, esc);
            if plain != piece {
                w.push(plain)?;
            }
            // cmd quita los `^` (también el de `^"`) y el programa, las comillas: `--context ^"prod^"` llega como
            // `--context prod`.
            if esc == CMD && piece.contains(['^', '"']) {
                w.push(piece.replace(['^', '"'], ""))?;
            }
            w.push(piece.to_string())?;
            let inner = inners(piece, esc)?;
            // En el último nivel, una orden dentro de otra ya no se abre: pregunta.
            if depth == DEPTH && !inner.is_empty() {
                return None;
            }
            for (inner, esc) in inner {
                collect(&inner, esc, depth + 1, w)?;
            }
        }
        Some(())
    }
    let mut w = Work { out: Vec::new(), bytes: 0, deadline };
    collect(cmd, esc, 0, &mut w)?;
    let mut out = w.out;
    out.retain(|c| !c.trim().is_empty());
    out.sort_unstable();
    out.dedup();
    Some(out)
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    regla: Vec<RawRule>,
}

/// Una regla tal como viene del fichero: una regla sin `nombre`, sin `orden` o con una expresión mal escrita se
/// salta sin invalidar las demás.
#[derive(Deserialize)]
struct RawRule {
    nombre: Option<String>,
    orden: Option<String>,
    solo_entorno: Option<String>,
}

pub struct Rule {
    name: String,
    re: fancy_regex::Regex,
}

/// Las reglas de `text` (texto de `guardia.toml`) que valen en el entorno `env` (`ARUSTY_ENTORNO`). `None` si el
/// fichero no se lee como TOML.
pub fn rules(text: &str, env: Option<&str>) -> Option<Vec<Rule>> {
    let file: File = toml::from_str(text).ok()?;
    let valid = |r: RawRule| {
        if r.solo_entorno.is_some_and(|e| Some(e.as_str()) != env) {
            return None;
        }
        Some(Rule { name: r.nombre?, re: fancy_regex::Regex::new(&r.orden?).ok()? })
    };
    Some(file.regla.into_iter().filter_map(valid).collect())
}

/// Motivo de la primera regla que casa con alguna forma de `command` (`candidates`): «Guardia: <nombre>». Si ninguna
/// casa pero alguna expresión falló al comparar, `UNCHECKED`. `None` si nada casa. `esc`: `BASH` o `PS`.
pub fn check(rules: &[Rule], command: &str, esc: char) -> Option<String> {
    check_until(rules, command, std::time::Instant::now() + TIME_LIMIT, esc)
}

/// `check` con un límite de tiempo: pasado `deadline`, `UNCHECKED`.
fn check_until(rules: &[Rule], command: &str, deadline: std::time::Instant, esc: char) -> Option<String> {
    let Some(forms) = candidates(command, deadline, esc) else { return Some(UNCHECKED.to_string()) };
    let mut failed = false;
    for r in rules {
        for f in &forms {
            if std::time::Instant::now() >= deadline {
                return Some(UNCHECKED.to_string());
            }
            match r.re.is_match(f) {
                Ok(true) => return Some(format!("Guardia: {}", r.name)),
                Ok(false) => {}
                Err(_) => failed = true,
            }
        }
    }
    failed.then(|| UNCHECKED.to_string())
}

/// Motivo para preguntar a partir de la entrada del hook, con `rules` ya filtradas por entorno y no vacías. Una
/// entrada demasiado larga, que no es JSON o un `Bash` o `PowerShell` sin `command` dan `UNCHECKED`. Otra herramienta
/// sin `command` (`Monitor` también pasa por el matcher de `Bash`) no pregunta.
pub fn from_hook(input: &[u8], rules: &[Rule]) -> Option<String> {
    let unchecked = || Some(UNCHECKED.to_string());
    if input.len() as u64 > MAX_INPUT {
        return unchecked();
    }
    let Ok(v) = serde_json::from_slice::<Value>(input) else { return unchecked() };
    match v["tool_input"]["command"].as_str() {
        Some(command) => check(rules, command, if v["tool_name"] == "PowerShell" { PS } else { BASH }),
        None if v["tool_name"].as_str().is_some_and(|t| t != "Bash" && t != "PowerShell") => None,
        None => unchecked(),
    }
}

/// Salida del hook para Claude Code: pregunta al usuario con `reason` en la tarjeta de permiso.
pub fn output(reason: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "ask",
            "permissionDecisionReason": reason,
        }
    })
    .to_string()
}

/// Escribe la respuesta del hook y avisa a Arusty (`Kind::Guard`) para que la fila de la sesión enseñe el motivo.
pub(crate) fn ask(input: &[u8], reason: String) {
    println!("{}", output(&reason));
    let v: Value = serde_json::from_slice(input).unwrap_or_default();
    if let Some(session) = v["session_id"].as_str().filter(|s| !s.is_empty()) {
        let e = crate::live::HookEvent {
            agent: stats::Agent::Claude,
            session: session.to_string(),
            kind: crate::live::Kind::Guard,
            detail: Some(reason),
            cwd: v["cwd"].as_str().unwrap_or_default().to_string(),
            pid: crate::live::agent_pid(std::process::id()),
            at: crate::live::now_ms(),
            transcript: None,
            agent_id: v["agent_id"].as_str().filter(|id| !id.is_empty()).map(String::from),
            file: None,
        };
        crate::live::send_event(&crate::live::socket_path(), &e);
    }
}

/// `arusty guardia`: lee el JSON del hook por stdin. Si hay que preguntar, escribe `output` y avisa a Arusty
/// (`Kind::Guard`) para que la fila de la sesión enseñe el motivo. Siempre sale con 0.
pub fn run() -> ! {
    let _ = std::panic::catch_unwind(|| {
        let mut input = Vec::new();
        let _ = std::io::stdin().take(MAX_INPUT + 1).read_to_end(&mut input);
        let Ok(text) = std::fs::read_to_string(path()) else { return };
        let env = crate::envs::current();
        let Some(rules) = rules(&text, env.as_deref()).filter(|r| !r.is_empty()) else { return };
        let Some(reason) = from_hook(&input, &rules) else { return };
        ask(&input, reason);
    });
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parte_por_operadores_fuera_de_comillas() {
        assert_eq!(split("cd x && terraform apply || echo no; ls | wc -l\nmake", BASH), ["cd x", "terraform apply", "echo no", "ls", "wc -l", "make"]);
        assert_eq!(split(r#"echo "a && b; c | d" && rm 'x || y'"#, BASH), [r#"echo "a && b; c | d""#, "rm 'x || y'"]);
        assert_eq!(split(r"echo a\;b; ls", BASH), [r"echo a\;b", "ls"]);
        assert_eq!(split(r#"echo "dice \"a;b\"" ; ls"#, BASH), [r#"echo "dice \"a;b\"""#, "ls"]);
        assert_eq!(split("terraform apply 2>&1 | tee log", BASH), ["terraform apply 2>&1", "tee log"]);
        assert_eq!(split("make >&2 &>/dev/null &>> log", BASH), ["make >&2 &>/dev/null &>> log"], "un & de redirección no parte");
        assert_eq!(split("sleep 1 & terraform apply", BASH), ["sleep 1", "terraform apply"]);
        assert_eq!(split("make |& terraform apply", BASH), ["make", "terraform apply"]);
        assert_eq!(split("(cd infra && terraform destroy)", BASH), ["cd infra", "terraform destroy"]);
        assert_eq!(split("{ kubectl delete pod x; }", BASH), ["kubectl delete pod x"]);
        assert_eq!(split("  ;; && ", BASH), Vec::<&str>::new());
        assert_eq!(split("echo 'sin cerrar && rm", BASH), ["echo 'sin cerrar && rm"]);
        assert_eq!(split("ls ñ;ls", BASH), ["ls ñ", "ls"]);
    }

    fn ask(rules_text: &str, command: &str, env: Option<&str>) -> Option<String> {
        check(&rules(rules_text, env).unwrap(), command, BASH)
    }

    const RULES: &str = r#"
[[regla]]
nombre = "ECS"
orden = 'aws ecs (update-service|delete-)'
solo_entorno = "prod"

[[regla]]
nombre = "rota"
orden = '(sin cerrar'

[[regla]]
orden = 'ls'

[[regla]]
nombre = "terraform"
orden = '^terraform (apply|destroy)'
"#;

    #[test]
    fn reglas_y_entornos() {
        assert_eq!(ask(RULES, "aws ecs update-service --force", Some("prod")).as_deref(), Some("Guardia: ECS"));
        assert_eq!(ask(RULES, "aws ecs update-service", Some("dev")), None, "solo en prod");
        assert_eq!(ask(RULES, "aws ecs update-service", None), None, "sin entorno");
        assert_eq!(ask(RULES, "cd infra && terraform apply", None).as_deref(), Some("Guardia: terraform"), "^ casa con cada trozo");
        assert_eq!(ask(RULES, "echo 'terraform apply'", None), None, "un argumento entre comillas no es una orden");
        assert_eq!(ask(RULES, "ls -la", None), None, "una regla sin nombre se salta");
        assert_eq!(rules(RULES, None).unwrap().len(), 1, "sin entorno solo vale «terraform»");
        assert!(rules("esto no es toml [[", None).is_none());
        assert!(rules("", None).unwrap().is_empty());
        assert!(rules(EXAMPLE, None).unwrap().is_empty(), "el ejemplo va comentado");
        let sin_comentar: String = EXAMPLE.lines().map(|l| l.strip_prefix("# ").filter(|l| l.starts_with(['[', 'n', 'o', 's'])).unwrap_or("")).collect::<Vec<_>>().join("\n");
        assert_eq!(rules(&sin_comentar, Some("prod")).unwrap().len(), 5);
        assert_eq!(ask(&sin_comentar, "git push origin main --force", None).as_deref(), Some("Guardia: push forzado"));
        assert_eq!(ask(&sin_comentar, "aws elbv2 delete-listener --arn x", Some("prod")).as_deref(), Some("Guardia: cambiar balanceadores"));
        assert_eq!(ask(&sin_comentar, "env AWS_PROFILE=p aws ecs update-service --cluster c", Some("prod")).as_deref(), Some("Guardia: cambiar servicios de ECS"));
        assert_eq!(ask(&sin_comentar, "aws ecs describe-services | jq . && git push", Some("prod")), None);
    }

    #[test]
    fn ordenes_equivalentes_no_se_escapan() {
        let r = "[[regla]]\nnombre = \"tf\"\norden = '^terraform (apply|destroy)'\n";
        for cmd in [
            "sleep 1 & terraform apply",
            "make |& terraform apply",
            "& terraform apply",
            "ter'raform' apply",
            r"\terraform apply",
            r#"sh -c "terraform apply""#,
            "bash -lc 'cd infra && terraform destroy'",
            "zsh -c 'terraform apply'",
            "/usr/bin/fish -c 'terraform apply'",
            r#"eval "terraform apply""#,
            "echo $(terraform apply)",
            r#"echo "$(cd x; terraform apply -auto-approve)""#,
            "echo `terraform apply`",
            r#"bash -c "sh -c 'eval terraform destroy'""#,
            r#"x=$(echo "$(bash -c 'terraform apply')")"#,
        ] {
            assert_eq!(ask(r, cmd, None).as_deref(), Some("Guardia: tf"), "se escapa: {cmd}");
        }
        assert_eq!(ask(r, "terraform plan 2>&1 | tee log", None), None);
        // Más de `DEPTH` niveles: ya no se abre y pregunta, con ^ o sin él.
        let sin_ancla = "[[regla]]\nnombre = \"tf\"\norden = '\\bterraform (apply|destroy)'\n";
        for r in [r, sin_ancla] {
            assert_eq!(ask(r, r#"sh -c "sh -c 'sh -c \"sh -c terraform\\ apply\"'""#, None).as_deref(), Some(UNCHECKED));
        }
        // `DEPTH` niveles todavía se abren (como `bash -c "sh -c 'eval terraform destroy'"` arriba).
        assert_eq!(ask(r, r#"sh -c "sh -c 'eval terraform apply'""#, None).as_deref(), Some("Guardia: tf"));
    }

    const K: &str = "[[regla]]\nnombre = \"k\"\norden = '^kubectl delete\\b.*--context prod'\n";
    const K_SIN_ANCLA: &str = "[[regla]]\nnombre = \"k\"\norden = '\\bkubectl delete\\b.*--context prod'\n";

    fn ask_ps(rules_text: &str, command: &str) -> Option<String> {
        from_hook(&ps_hook(command), &rules(rules_text, None).unwrap())
    }

    #[test]
    fn powershell_continuacion_de_linea() {
        for r in [K, K_SIN_ANCLA] {
            for cmd in ["kubectl delete ns x `\n  --context prod", "kubectl delete ns x `\r\n  --context prod", "kubectl `\ndelete ns x --context prod"] {
                assert_eq!(ask_ps(r, cmd).as_deref(), Some("Guardia: k"), "{cmd:?}");
            }
        }
    }

    #[test]
    fn powershell_codificada_dentro_de_otra_orden() {
        for cmd in [
            "Start-Process powershell -ArgumentList '-enc ZQBjAGgAbwA='",
            "Start-Process powershell -ArgumentList '-NoP','-enc','ZQBjAGgAbwA='",
            "Start-Process powershell -ArgumentList '-NoP', '-enc', 'ZQBjAGgAbwA='",
            "Start-Process -FilePath pwsh -ArgumentList ('-e','ZQBjAGgAbwA=')",
            "Start-Process pwsh -ArgumentList '-File','x.ps1'",
            "Start-Process pwsh -ArgumentList '-c','kubectl delete ns x --context prod'",
            "powershell -enc:ZQBjAGgAbwA=",
            "powershell -EncodedCommand:ZQBjAGgAbwA=",
        ] {
            assert_eq!(ask_ps(K, cmd).as_deref(), Some(UNCHECKED), "{cmd}");
            assert_eq!(ask(K, cmd, None).as_deref(), Some(UNCHECKED), "por Bash: {cmd}");
        }
        // `-Param:valor` con un parámetro normal sigue leyendo la orden.
        assert_eq!(ask_ps(K, "pwsh -ExecutionPolicy:Bypass -c 'kubectl delete ns x --context prod'").as_deref(), Some("Guardia: k"));
        assert_eq!(ask_ps(K, "pwsh -NoProfile -c Get-Date"), None);
    }

    #[test]
    fn mas_alla_de_depth_pregunta() {
        for r in [K, K_SIN_ANCLA] {
            assert_eq!(ask_ps(r, "cmd /c cmd /c cmd /c cmd /c pwsh -enc ZQBjAGgAbwA=").as_deref(), Some(UNCHECKED));
            assert_eq!(ask_ps(r, "cmd /c cmd /c cmd /c cmd /c kubectl delete ns x --context prod").as_deref(), Some(UNCHECKED));
            assert_eq!(ask_ps(r, "cmd /c cmd /c cmd /c pwsh -enc ZQBjAGgAbwA=").as_deref(), Some(UNCHECKED));
        }
    }

    #[test]
    fn cmd_parte_como_cmd() {
        for r in [K, K_SIN_ANCLA] {
            // La comilla invertida no escapa nada en cmd: el `&` parte.
            assert_eq!(ask_ps(r, "cmd /c 'echo `& kubectl delete ns x --context prod'").as_deref(), Some("Guardia: k"));
            assert_eq!(ask_ps(r, "cmd /c \"echo ``& kubectl delete ns x --context prod\"").as_deref(), Some("Guardia: k"));
            assert_eq!(ask(r, "cmd /c \"echo ``& kubectl delete ns x --context prod\"", None).as_deref(), Some("Guardia: k"));
            // Ni la comilla simple: `'` no abre comillas en cmd.
            assert_eq!(ask_ps(r, "cmd /c \"echo ' & kubectl delete ns x --context prod\"").as_deref(), Some("Guardia: k"));
            // `^^` es un `^`, y el `&` que sigue parte.
            assert_eq!(ask_ps(r, "cmd /c 'echo a ^^& kubectl delete ns x --context prod'").as_deref(), Some("Guardia: k"));
        }
        // `^&` es un `&` que no parte: con `^`, la regla no casa (cmd solo hace echo).
        assert_eq!(ask_ps(K, "cmd /c 'echo a^& kubectl delete ns x --context prod'"), None);
        assert_eq!(cmd_split("echo a^& b & c ^^& d").unwrap(), ["echo a^& b ", " c ^^", " d"]);
        // Con comillas dobles, también los trozos de partir sin ellas y, desde cada `&` o `|`, el resto de la línea.
        assert_eq!(
            cmd_split("echo \"a & b\" && c || d").unwrap(),
            ["echo \"a & b\" ", " c ", " d", "echo \"a ", " b\" && c || d", " b\" ", "& c || d", " c || d", " c ", "| d", " d", " d"]
        );
    }

    #[test]
    fn cmd_comillas_que_no_cuadran() {
        for r in [K, K_SIN_ANCLA] {
            for cmd in [
                // cmd quita `^` y el programa quita las comillas: llega `--context prod`.
                r#"cmd /c 'kubectl delete ns x --context ^"prod^"'"#,
                r#"cmd /c 'kubectl delete ns x --context ^"pr^"od'"#,
                // La guardia reconstruye `a" b & kubectl …`, pero cmd recibe `a" "b & kubectl …"` y el `&` parte.
                r#"cmd /c 'a"' 'b & kubectl delete ns x --context prod'"#,
            ] {
                assert_eq!(ask_ps(r, cmd).as_deref(), Some("Guardia: k"), "PowerShell: {cmd}");
                assert_eq!(ask(r, cmd, None).as_deref(), Some("Guardia: k"), "Bash: {cmd}");
            }
        }
    }

    #[test]
    fn cmd_comillas_con_operadores_dentro() {
        // cmd recibe `a" "b & kubectl delete ns "x&y" --context prod"`: su segunda orden va del `&` al final de la línea.
        for r in [K, K_SIN_ANCLA] {
            for cmd in [
                r#"cmd /c 'a"' 'b & kubectl delete ns "x&y" --context prod'"#,
                r#"cmd /c 'echo a"' 'b & kubectl delete ns "x|y" --context prod'"#,
                r#"cmd /c 'a"' 'b & kubectl delete "--context" "&" ns --context prod'"#,
            ] {
                assert_eq!(ask_ps(r, cmd).as_deref(), Some("Guardia: k"), "PowerShell: {cmd}");
                assert_eq!(ask(r, cmd, None).as_deref(), Some("Guardia: k"), "Bash: {cmd}");
            }
        }
        // Una línea larga con comillas: cada `&` añade la orden hasta el final, y el trabajo sigue acotado.
        let long = format!("cmd /c '{}kubectl delete ns x --context prod'", (0..1000).map(|i| format!("\"a{i}\" & ")).collect::<String>());
        let start = std::time::Instant::now();
        for answer in [ask_ps(K, &long), ask(K, &long, None)] {
            assert!(matches!(answer.as_deref(), Some("Guardia: k" | UNCHECKED)), "{answer:?}");
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
    }

    #[test]
    fn cmd_dentro_de_cmd_conserva_las_comillas() {
        // El `cmd /c` de dentro recibe `kubectl delete ns "x&y" --context prod`: el `&` va entre comillas y no parte.
        for r in [K, K_SIN_ANCLA] {
            for cmd in [
                r#"cmd /c 'cmd /c kubectl delete ns "x&y" --context prod'"#,
                r#"cmd /c 'a"' 'b & cmd /c kubectl delete ns "x&y" --context prod'"#,
            ] {
                assert_eq!(ask_ps(r, cmd).as_deref(), Some("Guardia: k"), "PowerShell: {cmd}");
                assert_eq!(ask(r, cmd, None).as_deref(), Some("Guardia: k"), "Bash: {cmd}");
            }
        }
    }

    #[test]
    fn cmd_quita_la_primera_y_la_ultima_comilla() {
        // Con más de dos comillas, cmd quita la primera y la última de la línea de `/c "…"`: ejecuta
        // `kubectl delete ns "x&y" --context prod`.
        for r in [K, K_SIN_ANCLA] {
            for cmd in [
                r#"cmd /c '"kubectl delete ns "x&y" --context prod"'"#,
                r#"cmd /c 'cmd /c "kubectl delete ns "x&y" --context prod"'"#,
                r#"cmd /c 'cmd /c"kubectl delete ns "x&y" --context prod"'"#,
            ] {
                assert_eq!(ask_ps(r, cmd).as_deref(), Some("Guardia: k"), "PowerShell: {cmd}");
                assert_eq!(ask(r, cmd, None).as_deref(), Some("Guardia: k"), "Bash: {cmd}");
            }
        }
    }

    #[test]
    fn palabras_de_pwsh_y_cmd_con_el_escape_de_bash() {
        for r in [K, K_SIN_ANCLA] {
            for cmd in [
                r"pwsh -c kubectl\ delete ns x --context prod",
                r"cmd /c kubectl\ delete ns x --context prod",
                r#"pwsh -c "kubectl delete ns x \"--context\" prod""#,
                r#"pwsh -c "kubectl\ delete ns x --context prod""#,
            ] {
                assert_eq!(ask(r, cmd, None).as_deref(), Some("Guardia: k"), "{cmd}");
            }
        }
    }

    #[test]
    fn powershell_la_barra_inversa_no_escapa() {
        for r in [K, K_SIN_ANCLA] {
            for cmd in [
                r"dir C:\; kubectl delete ns x --context prod",
                r#"Get-ChildItem "C:\temp\"; kubectl delete ns x --context prod"#,
                r"cd C:\temp\ && kubectl delete ns x --context prod",
                r#"pwsh -c "dir C:\temp\; kubectl delete ns x --context prod""#,
            ] {
                assert_eq!(ask_ps(r, cmd).as_deref(), Some("Guardia: k"), "{cmd}");
            }
        }
        // En Bash, `\;` sigue escapando: no parte la orden.
        assert_eq!(split(r"dir C:\; ls", BASH), [r"dir C:\; ls"]);
        assert_eq!(split(r"dir C:\; ls", PS), [r"dir C:\", "ls"]);
    }

    #[test]
    fn con_reglas_falla_cerrado() {
        let list = rules("[[regla]]\nnombre = \"tf\"\norden = 'terraform apply'\n", None).unwrap();
        let hook = |cmd: &str| json!({"tool_name": "Bash", "tool_input": {"command": cmd}}).to_string().into_bytes();
        assert_eq!(from_hook(&hook("ls"), &list), None);
        assert_eq!(from_hook(&hook("terraform apply"), &list).as_deref(), Some("Guardia: tf"));
        assert_eq!(from_hook(b"no es json", &list).as_deref(), Some(UNCHECKED));
        assert_eq!(from_hook(b"", &list).as_deref(), Some(UNCHECKED));
        assert_eq!(from_hook(br#"{"tool_name":"Bash","tool_input":{"command":3}}"#, &list).as_deref(), Some(UNCHECKED));
        assert_eq!(from_hook(br#"{"tool_input":{}}"#, &list).as_deref(), Some(UNCHECKED));
        assert_eq!(from_hook(br#"{"tool_name":"Monitor","tool_input":{}}"#, &list), None, "otra herramienta sin orden");
        let mut big = hook(&"x".repeat(MAX_INPUT as usize));
        assert_eq!(from_hook(&big, &list).as_deref(), Some(UNCHECKED), "más largo que el límite");
        big.truncate(MAX_INPUT as usize);
        assert_eq!(from_hook(&big, &list).as_deref(), Some(UNCHECKED), "cortado en el límite: JSON roto");
        // Una expresión que falla al comparar (límite de vuelta atrás agotado) pregunta.
        let re = fancy_regex::RegexBuilder::new(r"(?=a)(a+)+\1b").backtrack_limit(10).build().unwrap();
        let failing = [Rule { name: "lenta".into(), re }];
        assert_eq!(check(&failing, &"a".repeat(30), BASH).as_deref(), Some(UNCHECKED));
    }

    #[test]
    fn limite_de_trabajo() {
        let r = "[[regla]]\nnombre = \"tf\"\norden = '^terraform apply'\n";
        let list = rules(r, None).unwrap();
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        // Más de `MAX_FORMS` formas.
        assert!(candidates(&"true;".repeat(MAX_FORMS + 1), far, BASH).is_none());
        assert_eq!(ask(r, &"true;".repeat(MAX_FORMS + 1), None).as_deref(), Some(UNCHECKED));
        assert!(candidates(&"true;".repeat(100), far, BASH).is_some());
        // Más de `MAX_BYTES`: cada nivel de `bash -c` copia el guion entero.
        let big = format!("bash -c \"bash -c 'echo {}'\"", "x".repeat(MAX_INPUT as usize));
        assert!(candidates(&big, far, BASH).is_none());
        // Pasado el tiempo.
        assert_eq!(check_until(&list, "ls", std::time::Instant::now(), BASH).as_deref(), Some(UNCHECKED));
        // Un solo `eval` por trozo.
        assert_eq!(inners("eval eval eval terraform apply", BASH).unwrap(), [("eval eval terraform apply".to_string(), BASH)]);
        assert_eq!(ask(r, "eval eval terraform apply", None).as_deref(), Some("Guardia: tf"));
        // `$($($(…`: cada `$(` copia hasta el final; se corta antes de crecer con el cuadrado.
        let nested = "echo $(".repeat(MAX_INPUT as usize / 7);
        let start = std::time::Instant::now();
        assert!(inners(&nested, BASH).is_none());
        assert_eq!(ask(r, &nested, None).as_deref(), Some(UNCHECKED));
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
        // Muchas veces `cmd` o `pwsh` en un trozo: cada una no vuelve a leer el resto del trozo.
        for many in ["cmd ".repeat(MAX_INPUT as usize / 4), "pwsh -w ".repeat(MAX_INPUT as usize / 8), "iex x ".repeat(MAX_INPUT as usize / 6)] {
            let start = std::time::Instant::now();
            inners(&many, BASH);
            assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
        }
    }

    #[test]
    fn continuacion_de_linea() {
        let r = "[[regla]]\nnombre = \"tf\"\norden = '^terraform apply'\n";
        assert_eq!(join_lines("terra\\\nform \\\napply", BASH), "terraform apply");
        assert_eq!(join_lines("echo \"a\\\nb\" 'c\\\nd'", BASH), "echo \"ab\" 'c\\\nd'", "entre comillas simples se queda");
        assert_eq!(join_lines("a `\r\nb `\nc 'd`\ne'", PS), "a b c 'd`\ne'", "PowerShell: comilla invertida, LF o CRLF");
        assert_eq!(join_lines("a `\nb", BASH), "a `\nb", "en Bash la comilla invertida no continúa la línea");
        assert_eq!(ask(r, "terra\\\nform apply", None).as_deref(), Some("Guardia: tf"));
        assert_eq!(ask(r, "ls && terraform \\\napply -auto-approve", None).as_deref(), Some("Guardia: tf"));
        assert_eq!(ask(r, "sh -c \"terraform \\\napply\"", None).as_deref(), Some("Guardia: tf"));
    }

    #[test]
    fn expansion_de_llaves_pregunta() {
        let r = "[[regla]]\nnombre = \"tf\"\norden = '^terraform apply'\n";
        for cmd in ["terraform {apply,plan}", "echo {a,b}", "ls; sh -c 'terra{form,} apply'", "terraform {apply,'x y'}", "terraform {apply,{y}}", "echo \"$(terraform {apply,x})\""] {
            assert_eq!(ask(r, cmd, None).as_deref(), Some(UNCHECKED), "{cmd}");
        }
        for cmd in ["echo '{a,b}'", "echo \"{a,b}\"", "echo ${x,,}", "{ ls; pwd; }", "awk '{print $1,$2}' f", "find . -exec rm {} \\;", "echo \\{a,b\\}"] {
            assert_eq!(ask(r, cmd, None), None, "{cmd}");
        }
    }

    #[test]
    fn las_llaves_de_powershell_no_son_expansion() {
        let r = "[[regla]]\nnombre = \"tf\"\norden = '^terraform apply'\n";
        for cmd in ["Get-Process | Select-Object {$_.A,$_.B}", "$h = @{a=1,2}"] {
            assert_eq!(ask_ps(r, cmd), None, "{cmd}");
        }
    }

    const PROD: &str = "[[regla]]\nnombre = \"prod\"\norden = '^aws s3 rm\\b.*--profile prod'\n";

    fn ps_hook(cmd: &str) -> Vec<u8> {
        json!({"tool_name": "PowerShell", "tool_input": {"command": cmd}}).to_string().into_bytes()
    }

    #[test]
    fn powershell_con_la_misma_regla() {
        let list = rules("[[regla]]\nnombre = \"prod\"\norden = '--profile prod'\n", None).unwrap();
        assert_eq!(from_hook(&ps_hook("aws s3 rm s3://x --profile prod"), &list).as_deref(), Some("Guardia: prod"));
        assert_eq!(from_hook(&ps_hook("Get-ChildItem"), &list), None);
        let list = rules(PROD, None).unwrap();
        // La comilla invertida escapa en PowerShell: a`ws es aws.
        assert_eq!(from_hook(&ps_hook("a`ws s3 rm s3://x --profile prod"), &list).as_deref(), Some("Guardia: prod"));
    }

    #[test]
    fn pwsh_command_dentro() {
        for cmd in [
            r#"pwsh -Command "aws s3 rm s3://x --profile prod""#,
            r#"pwsh -c 'aws s3 rm s3://x --profile prod'"#,
            r#"pwsh -command "aws s3 rm s3://x --profile prod""#,
            r#"pwsh -Comm "aws s3 rm s3://x --profile prod""#,
            "pwsh -c aws s3 rm s3://x --profile prod",
            r#"powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "aws s3 rm s3://x --profile prod""#,
            r#"powershell /c "aws s3 rm s3://x --profile prod""#,
            r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo -c "aws s3 rm s3://x --profile prod""#,
            r#"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -c "aws s3 rm s3://x --profile prod""#,
            "pwsh -nop -c { aws s3 rm s3://x --profile prod }",
            r#"powershell "aws s3 rm s3://x --profile prod""#,
        ] {
            assert_eq!(ask(PROD, cmd, None).as_deref(), Some("Guardia: prod"), "se escapa: {cmd}");
        }
        for cmd in [r#"pwsh -NoProfile -Command "Get-Date""#, "pwsh", "pwsh -Version", "pwsh -c aws s3 ls --profile prod"] {
            assert_eq!(ask(PROD, cmd, None), None, "{cmd}");
        }
    }

    #[test]
    fn cmd_c_dentro() {
        for cmd in [
            r#"cmd /c "aws s3 rm s3://x --profile prod""#,
            "cmd.exe /C aws s3 rm s3://x --profile prod",
            "cmd /k aws s3 rm s3://x --profile prod",
            r#"C:\Windows\System32\cmd.exe /s /c "aws s3 rm s3://x --profile prod""#,
            "cmd /c a^ws s3 rm s3://x --profile prod",
            "CMD /caws s3 rm s3://x --profile prod",
        ] {
            assert_eq!(ask(PROD, cmd, None).as_deref(), Some("Guardia: prod"), "se escapa: {cmd}");
        }
        assert_eq!(ask(PROD, "cmd /c dir", None), None);
    }

    #[test]
    fn iex_dentro() {
        for cmd in [
            r#"iex "aws s3 rm s3://x --profile prod""#,
            "Invoke-Expression 'aws s3 rm s3://x --profile prod'",
            r#"invoke-expression -Command "aws s3 rm s3://x --profile prod""#,
            "& { aws s3 rm s3://x --profile prod }",
            ". { aws s3 rm s3://x --profile prod }",
            ".{aws s3 rm s3://x --profile prod}",
        ] {
            assert_eq!(ask(PROD, cmd, None).as_deref(), Some("Guardia: prod"), "se escapa: {cmd}");
        }
        assert_eq!(ask(PROD, "iex 'Get-Date'", None), None);
        // Lo que `iex` ejecuta no se ve: pregunta.
        for cmd in [
            "iex $orden",
            "'aws s3 rm s3://x --profile prod' | iex",
            "iex (Get-Content orden.txt)",
            "[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('ZQBjAGgAbwA=')) | Invoke-Expression",
            r#"iex "aws s3 rm $destino --profile prod""#,
        ] {
            assert_eq!(ask(PROD, cmd, None).as_deref(), Some(UNCHECKED), "{cmd}");
        }
    }

    #[test]
    fn codificada_pregunta() {
        let list = rules(PROD, None).unwrap();
        assert_eq!(from_hook(&ps_hook("pwsh -EncodedCommand ZQBjAGgAbwA="), &list).as_deref(), Some(UNCHECKED));
        for cmd in [
            "pwsh -enc ZQBjAGgAbwA=",
            "pwsh -e ZQBjAGgAbwA=",
            "pwsh -ec ZQBjAGgAbwA=",
            "pwsh -En ZQBjAGgAbwA=",
            "pwsh -EncodedC ZQBjAGgAbwA=",
            "powershell /enc ZQBjAGgAbwA=",
            "powershell.exe -NoP -W Hidden -enc ZQBjAGgAbwA=",
            "pwsh -EncodedArguments ZQBjAGgAbwA= -c x",
            "ls; pwsh -enc ZQBjAGgAbwA=",
            "bash -c 'pwsh -enc ZQBjAGgAbwA='",
            // Un guion o la entrada estándar: tampoco se ve lo que ejecuta.
            "pwsh -File deploy.ps1",
            "pwsh -f deploy.ps1",
            "pwsh deploy.ps1",
            "echo x | pwsh -c -",
        ] {
            assert_eq!(ask(PROD, cmd, None).as_deref(), Some(UNCHECKED), "{cmd}");
        }
    }

    #[test]
    fn powershell_sin_command_falla_cerrado() {
        let list = rules(PROD, None).unwrap();
        assert_eq!(from_hook(br#"{"tool_name":"PowerShell","tool_input":{}}"#, &list).as_deref(), Some(UNCHECKED));
        assert_eq!(from_hook(br#"{"tool_name":"PowerShell","tool_input":{"command":3}}"#, &list).as_deref(), Some(UNCHECKED));
    }

    #[test]
    fn salida_pide_preguntar_con_el_motivo() {
        let v: Value = serde_json::from_str(&output("Guardia: ECS")).unwrap();
        assert_eq!(
            v,
            json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "ask", "permissionDecisionReason": "Guardia: ECS"}})
        );
    }
}
