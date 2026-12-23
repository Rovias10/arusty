//! Recibo de un turno del modo Cambios: qué órdenes se ejecutaron después de su último cambio, con qué resultado, y qué
//! comprobaciones de la sesión no se han repetido. Sale del transcript, sin tokens: lo llena `changes::read_turns`.

use crate::changes::{Edit, Turn};
use crate::config::Theme;
use crate::themes::readable;
use egui::{Color32, Label, RichText};
use serde_json::Value;
use std::path::Path;
use std::sync::LazyLock;

/// Cómo acabó una orden.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Ok,
    Bad,
    /// Se ejecutó, pero el transcript no dice cómo acabó: `cargo test | tail` da el código de salida de `tail`.
    Unknown,
    /// En segundo plano, sin aviso de su final todavía.
    Background,
}

/// Una orden que ejecutó el agente. Una llamada a Bash puede llevar varias.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// `tool_use_id` de su llamada a Bash.
    id: String,
    /// Nombre corto: «cargo test», «npm run lint», «pytest».
    name: String,
    /// La orden como se escribió.
    command: String,
    outcome: Outcome,
    /// Lo que tardó, si la llamada a Bash solo llevaba esta orden.
    ms: Option<u64>,
    /// Es una comprobación (tests, lint, compilación), según su nombre.
    check: bool,
    /// Ejecuta un fichero de la carpeta temporal: no se echa en falta.
    temp: bool,
    /// Un código de salida 0 de la llamada a Bash dice que esta orden acabó bien.
    shown: bool,
    /// En la misma llamada, delante o detrás de esta, va una orden que puede cambiar ficheros.
    write_before: bool,
    write_after: bool,
    start: u64,
}

/// Lo que se enseña de un turno.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Receipt {
    /// Comprobaciones ejecutadas entre el último cambio del turno y el siguiente cambio de la sesión: una por nombre.
    after: Vec<Run>,
    /// Comprobaciones que la sesión había ejecutado antes y que no están en `after`, la más reciente delante.
    missing: Vec<String>,
    /// Después del último cambio de código, el turno solo cambió texto o ficheros temporales.
    code: bool,
    /// Hay un cambio posterior en otro turno.
    closed: bool,
}

/// Programas que solo leen, buscan, esperan o editan, órdenes de git y palabras de la shell.
const PLAIN: &[&str] = &[
    ".", ":", "[", "[[", "alias", "awk", "basename", "break", "case", "cat", "cd", "chmod", "chown", "cmp", "column", "comm", "continue", "cp", "cut", "date",
    "declare", "df", "diff", "dirname", "done", "du", "echo", "egrep", "esac", "eval", "exit", "export", "false", "fgrep", "fi", "file", "find", "fold", "for",
    "free", "function", "gawk", "gh", "git", "graphify", "grep", "head", "hexdump", "id", "in", "jq", "kill", "less", "ln", "local", "ls", "lsof", "md5sum",
    "mkdir", "more", "mv", "nl", "nproc", "od", "paste", "patch", "pgrep", "pkill", "printf", "ps", "pwd", "read", "readlink", "realpath", "return", "rev", "rg",
    "rm", "rmdir", "sed", "select", "seq", "set", "sha256sum", "shift", "sleep", "sort", "source", "split", "ss", "stat", "strings", "tac", "tail", "tar", "tee",
    "test", "touch", "tr", "trap", "tree", "true", "type", "ugrep", "uname", "uniq", "unset", "unzip", "uptime", "wait", "wc", "which", "whoami", "wl-copy",
    "wl-paste", "xargs", "xxd", "yq", "zip",
];
/// Lo que va delante de la orden de verdad.
const PREFIX: &[&str] = &[
    "!", "command", "do", "elif", "else", "env", "exec", "if", "ionice", "nice", "nohup", "proxy", "rtk", "setsid", "stdbuf", "sudo", "systemd-run", "then",
    "time", "timeout", "unshare", "until", "while", "xvfb-run",
];
/// De los de `PLAIN`, los que cambian ficheros; `sed` solo con `-i` y `git` solo con lo de `GIT_WRITES`.
const WRITERS: &[&str] = &["cp", "ln", "mv", "patch", "rm", "split", "tar", "tee", "touch", "unzip"];
const GIT_WRITES: &[&str] = &["am", "apply", "checkout", "cherry-pick", "clean", "merge", "mv", "pull", "rebase", "reset", "restore", "revert", "rm", "stash", "switch"];
/// Programas que no están en `PLAIN` ni son comprobaciones y tampoco cambian los ficheros del proyecto.
const READERS: &[&str] = &["aws", "curl", "docker", "journalctl", "kubectl", "psql", "ssh", "systemctl"];
/// Opciones que no cambian qué se comprueba: `cargo test -q` y `cargo test` son la misma comprobación.
const QUIET: &[&str] = &["-q", "-qq", "--quiet", "-v", "-vv", "--verbose", "--nocapture", "--no-fail-fast", "--"];
/// Programas que ejecutan un fichero: el nombre es el del fichero.
const SCRIPT: &[&str] = &["bash", "bun", "deno", "fish", "node", "perl", "pwsh", "python", "python2", "python3", "ruby", "sh", "ts-node", "tsx", "zsh"];
/// Lanzadores: cuenta lo que lanzan (`uv run pytest`, `npx vitest`).
const LAUNCHER: &[&str] = &["bunx", "npx", "pnpx", "poetry", "uv", "uvx"];
/// Programas con órdenes propias: el nombre lleva también la primera palabra sin guion.
const WITH_COMMAND: &[&str] = &[
    "aws", "bundle", "cargo", "composer", "docker", "dotnet", "go", "gradle", "gradlew", "just", "kubectl", "make", "mix", "mvn", "npm", "nx", "pnpm", "podman",
    "rake", "swift", "systemctl", "terraform", "turbo", "yarn",
];

fn regex(s: &str) -> fancy_regex::Regex {
    fancy_regex::Regex::new(s).expect("expresión de receipt.rs")
}

/// Un script comprueba algo solo si lo dice su nombre (`latest.sh` no es un test).
fn script_checks(name: &str) -> bool {
    static CHECK: LazyLock<fancy_regex::Regex> = LazyLock::new(|| regex(r"(?i)(?<!la)test|check|verif|comprob|valid|lint"));
    CHECK.is_match(name).unwrap_or(false)
}

/// El nombre de la orden (no de un script) es el de una comprobación: tests, compilar, linter o tipos.
fn is_check(name: &str) -> bool {
    static CHECK: LazyLock<fancy_regex::Regex> =
        LazyLock::new(|| regex(r"(?i)test|lint|clippy|check|vitest|jest|mocha|\btsc\b|mypy|pyright|ruff|\bvet\b|build|compil|prob|verif|perf|bench|e2e|smoke"));
    CHECK.is_match(name).unwrap_or(false)
}

/// La comprobación `name` ejecuta tests; si no, compila o analiza.
fn is_test(name: &str) -> bool {
    static TEST: LazyLock<fancy_regex::Regex> = LazyLock::new(|| regex(r"(?i)test|jest|mocha|prob|verif|e2e|smoke"));
    TEST.is_match(name).unwrap_or(false)
}

/// Lo que dice la salida de una comprobación de cómo acabó, para cuando el código de salida es de otra orden. `same`: las
/// comprobaciones del mismo tipo que comparten la salida; si hay menos resultados buenos que comprobaciones, no se sabe de cuál son.
fn evidence(name: &str, out: &str, same: usize) -> Option<bool> {
    static BROKEN: LazyLock<fancy_regex::Regex> =
        LazyLock::new(|| regex(r"(?m)error: could not compile|error: aborting due to|^npm (ERR!|error)|^✖ \d+ problems? \([1-9]|error TS\d+:|^make: \*\*\*"));
    static FAILED: LazyLock<fancy_regex::Regex> =
        LazyLock::new(|| regex(r"(?m)test result: FAILED|error: test failed|^(--- )?FAIL\b|^FAILED\b|\b[1-9]\d* (tests? )?failed\b|^(#|ℹ) fail [1-9]"));
    // pytest: «3 passed, 1 error in 0.50s» es un fallo, aunque no diga «failed».
    static ERRORS: LazyLock<fancy_regex::Regex> = LazyLock::new(|| regex(r"\b[1-9]\d* passed\b.*\b[1-9]\d* errors?\b|\b[1-9]\d* errors? in [\d.]+s"));
    static PASSED: LazyLock<fancy_regex::Regex> =
        LazyLock::new(|| regex(r"(?m)test result: ok|^ok\s+\S+\s+(\(cached\)|[\d.]+s)|\b[1-9]\d* passed\b|^(#|ℹ) fail 0\b|^OK\b"));
    static BUILT: LazyLock<fancy_regex::Regex> = LazyLock::new(|| regex(r"(?m)^\s*Finished `|All checks passed|✓ built in|no issues found"));
    let is = |r: &fancy_regex::Regex| r.is_match(out).unwrap_or(false);
    let test = is_test(name);
    if is(&BROKEN) || test && (is(&FAILED) || is(&ERRORS)) {
        return Some(false);
    }
    let good: &fancy_regex::Regex = if test { &PASSED } else { &BUILT };
    let enough = if same > 1 { out.lines().filter(|l| good.is_match(l).unwrap_or(false)).take(same).count() == same } else { is(good) };
    enough.then_some(true)
}

/// `cmd` sin el contenido de sus heredocs (`<<EOF … EOF`): es texto, no órdenes.
pub(crate) fn without_heredocs(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut end: Option<String> = None;
    for line in cmd.lines() {
        if let Some(e) = &end {
            if line.trim() == e {
                end = None;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if let Some((_, rest)) = line.split_once("<<").filter(|(_, r)| !r.starts_with('<')) {
            let word: String = rest.trim_start_matches(['-', ' ', '\'', '"', '\\']).chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            end = Some(word).filter(|w| w.starts_with(|c: char| c.is_alphabetic() || c == '_'));
        }
    }
    out
}

fn temporary(path: &str) -> bool {
    path.starts_with("/tmp/") || Path::new(path).starts_with(std::env::temp_dir())
}

/// La orden sin lo que va delante de ella: `PREFIX`, variables y las opciones de `timeout` y los demás.
pub(crate) fn bare(words: &[String]) -> &[String] {
    let assign = |w: &str| w.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_'));
    let duration = |w: &str| w.trim_end_matches(['s', 'm', 'h']).parse::<f32>().is_ok();
    let mut w = words;
    let mut wrapped = false;
    while let Some(first) = w.first() {
        if PREFIX.contains(&first.as_str()) {
            wrapped = true;
        } else if !(assign(first) || wrapped && (duration(first) || first.starts_with('-'))) {
            break;
        }
        w = &w[1..];
    }
    w
}

/// Los ficheros a los que `part` manda su salida (`> x`, `>> x`), sin contar los de unas comillas ni `2>&1`.
pub(crate) fn redirects(part: &str) -> Vec<&str> {
    let mut out = vec![];
    let (mut quote, mut skip) = (None, false);
    for (i, c) in part.char_indices() {
        match (quote, c) {
            _ if std::mem::take(&mut skip) => {}
            (None, '\\') => skip = true,
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => {
                let to = part[i + 1..].trim_start_matches(['>', '|']).trim_start();
                if !to.starts_with('&') && !part[i + 1..].starts_with('>') {
                    out.push(to.split(char::is_whitespace).next().unwrap_or_default().trim_matches(['"', '\'']));
                }
            }
            _ => {}
        }
    }
    out
}

/// La orden puede cambiar un fichero que no es temporal. Una comprobación no cuenta; un programa desconocido, sí.
fn writes(part: &str, words: &[String]) -> bool {
    let kept = |p: &str| !p.is_empty() && !p.starts_with("/dev/") && !temporary(p);
    if redirects(part).into_iter().any(kept) {
        return true;
    }
    let w = bare(words);
    let Some(program) = w.first() else { return false };
    let base = program.rsplit('/').next().unwrap_or(program);
    let files = || w[1..].iter().filter(|a| !a.starts_with(['-', '>', '<']) && !a.starts_with("2>"));
    match base {
        "sed" => w.iter().any(|a| a.starts_with("-i") || a == "--in-place") && files().next_back().is_some_and(|f| kept(f)),
        "git" => files().any(|a| GIT_WRITES.contains(&a.as_str())),
        "cp" | "ln" => files().next_back().is_some_and(|f| kept(f)),
        "xargs" | "find" => w[1..].iter().any(|a| WRITERS.contains(&a.as_str()) || a == "-delete" || a.starts_with("-i") && w.iter().any(|x| x == "sed")),
        _ if WRITERS.contains(&base) => files().any(|f| kept(f)),
        _ => !READERS.contains(&base) && name_of(words).is_some_and(|n| !n.check),
    }
}

/// Lo que dice `name_of` de una orden: su nombre corto, si es una comprobación y si ejecuta un fichero temporal.
#[derive(Clone, Debug)]
struct Named {
    name: String,
    check: bool,
    temp: bool,
}

/// `None` si la orden solo lee, busca, edita o es de git.
fn name_of(words: &[String]) -> Option<Named> {
    let w = bare(words);
    // `ip=$(timeout 90 python3 …)`: lo de dentro da el valor de una variable.
    if words[..words.len() - w.len()].iter().any(|a| a.contains("=$(") && !a.ends_with(')') || a.contains("=`") && !a.ends_with('`')) {
        return None;
    }
    let program = w.first()?;
    let base = program.rsplit('/').next().unwrap_or(program);
    // Lo que no parece un programa (`$x`, un trozo de texto) no se cuenta.
    if base.is_empty() || base.starts_with('-') || PLAIN.contains(&base) || !program.chars().all(|c| c.is_alphanumeric() || "./~_-+".contains(c)) {
        return None;
    }
    let args = &w[1..];
    if args.iter().any(|a| matches!(a.as_str(), "--version" | "--help" | "-V" | "--no-run")) {
        return None;
    }
    if LAUNCHER.contains(&base) {
        let rest = args.iter().position(|a| !a.starts_with('-') && a != "run").map_or(&[][..], |i| &args[i..]);
        return name_of(rest).or(Some(Named { name: base.to_string(), check: false, temp: false }));
    }
    if SCRIPT.contains(&base) {
        let at = args.iter().position(|a| !a.starts_with('-') || matches!(a.as_str(), "-m" | "-c" | "-e" | "-" | "--test"));
        let other = |name: String| Named { check: is_check(&name), name, temp: false };
        return Some(match at.map(|i| (args[i].as_str(), i)) {
            Some(("-m", i)) => other(args.get(i + 1)?.clone()),
            Some(("--test", _)) => other(format!("{base} --test")),
            Some((file, _)) if !file.starts_with('-') => {
                let name = file.rsplit('/').next().unwrap_or(file).to_string();
                Named { check: script_checks(&name), name, temp: temporary(file) }
            }
            _ => other(base.to_string()),
        });
    }
    // `cargo +nightly test`, `npm run lint`, `docker compose up`. En otro programa, la primera palabra solo si dice que
    // comprueba algo (`ruff check`).
    let mut sub = args.iter().filter(|a| !a.starts_with(['-', '+']) && a.chars().all(|c| c.is_alphanumeric() || "_-:.".contains(c)));
    let mut name = base.to_string();
    if let Some(a) = sub.next().filter(|a| WITH_COMMAND.contains(&base) || is_check(a) && !a.contains('.')) {
        name = format!("{name} {a}");
        if matches!((base, a.as_str()), ("npm" | "pnpm" | "yarn", "run") | ("docker", "compose"))
            && let Some(b) = sub.next()
        {
            name = format!("{name} {b}");
        }
    }
    let script = !WITH_COMMAND.contains(&base) && program.contains(['/', '.']);
    Some(Named { check: if script { script_checks(&name) } else { is_check(&name) }, name, temp: temporary(program) })
}

/// `cmd` ejecuta tests, según el nombre de sus órdenes.
pub fn runs_tests(cmd: &str) -> bool {
    pieces(cmd).iter().any(|p| p.check && is_test(&p.name))
}

/// Una orden de una llamada a Bash (`pieces`): los campos de `Run` del mismo nombre.
struct Piece {
    name: String,
    command: String,
    check: bool,
    temp: bool,
    shown: bool,
    write_before: bool,
    write_after: bool,
}

/// La orden que va entre comillas en `bash -lc '…'`.
fn inner(words: &[String]) -> Option<&String> {
    let shell = words.first().is_some_and(|w| matches!(w.rsplit('/').next(), Some("sh" | "bash" | "zsh" | "fish")));
    let at = words.iter().position(|w| w.starts_with('-') && !w.starts_with("--") && w.ends_with('c'))?;
    words.get(at + 1).filter(|_| shell)
}

/// La llamada a Bash puede cambiar ficheros que no son temporales.
pub fn may_write(cmd: &str) -> bool {
    let cmd = without_heredocs(cmd);
    crate::guard::split(&cmd, '\\').into_iter().any(|p| {
        let words = crate::guard::words(p, '\\');
        inner(&words).map_or_else(|| writes(p, &words), |c| may_write(c))
    })
}

/// Las órdenes de `cmd` que ejecutan algo.
fn pieces(cmd: &str) -> Vec<Piece> {
    let cmd = without_heredocs(cmd);
    let parts = crate::guard::split(&cmd, '\\');
    let words: Vec<Vec<String>> = parts.iter().map(|p| crate::guard::words(p, '\\')).collect();
    let writes: Vec<bool> = parts.iter().zip(&words).map(|(p, w)| inner(w).map_or_else(|| writes(p, w), |c| may_write(c))).collect();
    let pipefail = cmd.contains("pipefail");
    // `set -e`, `set -euo pipefail`: detrás de él, un fallo corta la llamada. No con `set +e`, ni con un `if`, un bucle o un
    // grupo: ahí una orden puede fallar sin cortarla, o no ejecutarse.
    let sets = |p: &str, sign: &str| p.strip_prefix("set ").is_some_and(|o| o.split_whitespace().any(|o| o.starts_with(sign) && o.contains('e') || o == "errexit"));
    let control = |w: &[String]| w.first().is_some_and(|w| matches!(w.as_str(), "if" | "while" | "until" | "for" | "case" | "select" | "function"));
    let loose = cmd.contains('(') || cmd.contains('{') || parts.iter().any(|p| sets(p, "+")) || words.iter().any(|w| control(w));
    let stops = parts.iter().position(|p| sets(p, "-")).filter(|_| !loose);
    let offset = |p: &str| p.as_ptr() as usize - cmd.as_ptr() as usize;
    let end = |i: usize| offset(parts[i]) + parts[i].len();
    // Lo que separa la orden `i` de la siguiente, y si lleva un `&` que la manda a segundo plano.
    let sep = |i: usize| &cmd[end(i)..parts.get(i + 1).map_or(cmd.len(), |n| offset(n))];
    let background = |i: usize| sep(i).replace("&&", "").replace("|&", "|").contains('&');
    let mut out = vec![];
    // De atrás adelante. `chain`: el código de salida enseña el final de la lista (`a && b | c`) en la que va la orden.
    let mut chain = true;
    // La orden va en la última lista: ahí `a && b` enseña también `a`. Con `set -e`, en las demás solo se ve la última.
    let mut last = true;
    for i in (0..parts.len()).rev() {
        if background(i) {
            chain = false;
        } else if i + 1 < parts.len() {
            let s = sep(i);
            if s.contains("&&") {
                chain &= last;
            } else if s.contains("||") {
                chain = false;
            } else if s.contains('|') {
                chain &= pipefail;
            } else {
                (chain, last) = (stops.is_some_and(|at| i > at), false);
            }
        }
        // `a || b` no dice si `b` se ejecutó, y `! a` acaba bien si `a` falla.
        let skipped = i > 0 && !sep(i - 1).contains("&&") && sep(i - 1).contains("||");
        let shown = chain && !skipped && !words[i].first().is_some_and(|w| w.starts_with('!'));
        let (write_before, write_after) = (writes[..i].contains(&true), writes[i + 1..].contains(&true));
        if let Some(cmd) = inner(&words[i]) {
            out.extend(pieces(cmd).into_iter().rev().map(|x| Piece { shown: x.shown && shown, write_before: x.write_before || write_before, write_after: x.write_after || write_after, ..x }));
        } else if let Some(Named { name, check, temp }) = name_of(&words[i]) {
            out.push(Piece { name: name.chars().take(40).collect(), command: parts[i].chars().take(300).collect(), check, temp, shown, write_before, write_after });
        }
    }
    out.reverse();
    out
}

/// La llamada a Bash llegó a ejecutarse: no la denegó el usuario, un hook ni el modo automático.
pub fn ran(block: &Value) -> bool {
    let text = crate::conversation::result_text(&block["content"]);
    block["is_error"] != true || text.starts_with("Exit code") || text.starts_with("Command timed out")
}

/// Las órdenes que ejecutó la llamada a Bash `id`. `block` es su `tool_result` y `result`, su `toolUseResult`. Vacío si no
/// llegó a ejecutarse: la denegó el usuario, un hook o el modo automático.
pub fn runs(id: &str, cmd: &str, start: u64, end: u64, block: &Value, result: &Value) -> Vec<Run> {
    let error = block["is_error"] == true;
    let text = crate::conversation::result_text(&block["content"]);
    if !ran(block) {
        return vec![];
    }
    let background = result["backgroundTaskId"].is_string();
    // Claude Code avisa de unos tests que fallaron aunque el código de salida fuera 0 (`cargo test | tail`).
    let hidden = result["hiddenRunFailure"].is_string();
    let found = pieces(cmd);
    let ms = (found.len() == 1 && !background && start > 0).then(|| end.saturating_sub(start));
    let known = |shown: bool| !error && shown && result["interrupted"] != true;
    // Las comprobaciones cuyo resultado solo puede salir de la salida, que es de todas.
    let shared = |test: bool| found.iter().filter(|p| p.check && is_test(&p.name) == test && !known(p.shown)).count();
    let shared = [shared(false), shared(true)];
    let mut out: Vec<Run> = found
        .into_iter()
        .map(|Piece { name, command, check, temp, shown, write_before, write_after }| {
            let said = check.then(|| evidence(&name, &text, shared[is_test(&name) as usize])).flatten();
            let outcome = match said {
                _ if background => Outcome::Background,
                // El código de salida dice que acabó bien y la salida, que no: no se sabe.
                Some(false) if known(shown) => Outcome::Unknown,
                _ if known(shown) => Outcome::Ok,
                Some(true) => Outcome::Ok,
                Some(false) => Outcome::Bad,
                None => Outcome::Unknown,
            };
            Run { id: id.to_string(), name, command, outcome, ms, check, temp, shown, write_before, write_after, start }
        })
        .collect();
    // Claude Code dice que algo falló y ninguna comprobación sale mal: las que salen bien tampoco son seguras.
    if hidden && !out.iter().any(|r| r.outcome == Outcome::Bad) {
        out.iter_mut().filter(|r| r.check && r.outcome == Outcome::Ok).for_each(|r| r.outcome = Outcome::Unknown);
    }
    // El fallo de la llamada es de la única orden que pudo darlo; con dos o más, no se sabe de cuál.
    let mut suspects = out.iter_mut().filter(|r| r.outcome == Outcome::Unknown && if hidden { r.check } else { r.shown });
    if let (true, Some(r), None) = (error || hidden, suspects.next(), suspects.next()) {
        r.outcome = Outcome::Bad;
    }
    out
}

/// Pone el resultado de una orden en segundo plano con el aviso `<task-notification>` de su final.
pub fn finished(runs: &mut [Run], notice: &str, at: u64) {
    let Some(id) = notice.split_once("<tool-use-id>").and_then(|(_, r)| r.split_once('<')).map(|(id, _)| id) else { return };
    let code = notice.split_once("exit code ").and_then(|(_, r)| r.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u32>().ok());
    let sole = runs.iter().filter(|r| r.id == id).count() == 1;
    for r in runs.iter_mut().filter(|r| r.id == id && r.outcome == Outcome::Background) {
        r.outcome = match code {
            Some(0) if r.shown => Outcome::Ok,
            Some(n) if n > 0 && r.shown && sole => Outcome::Bad,
            _ => Outcome::Unknown,
        };
        r.ms = sole.then(|| at.saturating_sub(r.start));
    }
}

/// Un cambio que puede romper algo: ni texto ni un fichero de la carpeta temporal.
fn counts(e: &Edit) -> bool {
    !e.path.starts_with(std::env::temp_dir()) && !matches!(e.path.extension().and_then(|x| x.to_str()), Some("md" | "txt")) || project_file(&e.path)
}

/// Un `.txt` que cambia lo que se compila o se instala.
fn project_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    !path.starts_with(std::env::temp_dir()) && (name == "CMakeLists.txt" || name.starts_with("requirements") && name.ends_with(".txt"))
}

/// Pone el recibo de cada turno. `turns` va en orden y los cambios de cada uno, por hora.
pub fn fill(turns: &mut [Turn], mut runs: Vec<Run>) {
    // Las demás órdenes solo sirven para saber de cuál es un código de salida.
    runs.retain(|r| r.check);
    runs.sort_by_key(|r| r.start);
    // Primer cambio que cuenta de los turnos siguientes: hora y `tool_use_id`.
    let mut next: Option<(u64, String)> = None;
    for t in turns.iter_mut().rev() {
        let Some(last) = t.edits.iter().rfind(|e| counts(e)).or(t.edits.last()) else { continue };
        t.receipt = receipt(&runs, last, next.as_ref());
        t.receipt.code = counts(last) && t.edits.last().is_some_and(|e| !counts(e));
        if let Some(e) = t.edits.iter().find(|e| counts(e)) {
            next = Some((e.at_ms, e.tool_use_id.clone()));
        }
    }
}

/// Las palabras que dicen qué comprueba una orden: sin variables delante, sin adónde va su salida ni las opciones de `QUIET`.
/// De un script (`verifica.py 10.0.0.1`), solo su nombre: sus argumentos no dicen si comprueba menos.
fn scope(r: &Run) -> Vec<String> {
    if r.name.contains('.') {
        return vec![r.name.clone()];
    }
    let words = crate::guard::words(&r.command, '\\');
    let words = bare(&words);
    // El fichero de `> salida.txt` va suelto detrás de su signo.
    let target = |i: usize| i > 0 && words[i - 1].ends_with(['<', '>']);
    words.iter().enumerate().filter(|(i, w)| !target(*i) && !w.contains(['<', '>']) && !QUIET.contains(&w.as_str())).map(|(_, w)| w.clone()).collect()
}

fn receipt(runs: &[Run], last: &Edit, next: Option<&(u64, String)>) -> Receipt {
    let same = |r: &Run| !r.id.is_empty() && r.id == last.tool_use_id;
    // En la orden de Bash del propio cambio, solo valen las comprobaciones que van detrás de él: `sed -i … && cargo test`.
    let early = |r: &Run| same(r) && r.write_after && !r.write_before;
    let is_after = |r: &Run| (if same(r) { !early(r) } else { r.start >= last.at_ms }) && next.is_none_or(|(at, id)| r.start < *at && r.id != *id);
    // Entre dos órdenes que pueden haber hecho el cambio, no se sabe si la comprobación lo vio.
    let after: Vec<Run> = runs.iter().filter(|r| is_after(r)).map(|r| if same(r) && r.write_after { Run { outcome: Outcome::Unknown, ..r.clone() } } else { r.clone() }).collect();
    // La misma orden repetida deja su último resultado conocido.
    let mut by_command: Vec<&Run> = vec![];
    for r in &after {
        match by_command.iter_mut().find(|o| o.command == r.command) {
            Some(_) if r.outcome == Outcome::Unknown => {}
            Some(o) => *o = r,
            None => by_command.push(r),
        }
    }
    let earlier: Vec<&Run> = runs.iter().filter(|r| !r.temp && if same(r) { early(r) } else { r.start < last.at_ms }).collect();
    // `cargo test una_cosa` no repite el `cargo test` de antes: cuenta la más amplia que se ejecutó antes, la de menos palabras.
    let repeats = |name: &str| {
        let before: Vec<Vec<String>> = earlier.iter().filter(|r| r.name == name).map(|r| scope(r)).collect();
        let least = before.iter().map(Vec::len).min();
        after.iter().filter(|r| r.name == name).map(scope).any(|now| match least {
            Some(n) => before.iter().any(|b| b.len() == n && now.iter().all(|w| b.contains(w))),
            None => now.len() <= name.split(' ').count(),
        })
    };
    // Una por nombre, con el peor resultado: `cargo test`, mal, sigue mal aunque `cargo test una_cosa` acabe bien.
    let rank = |r: &Run| [Outcome::Bad, Outcome::Background, Outcome::Unknown, Outcome::Ok].iter().position(|x| *x == r.outcome);
    let mut named: Vec<Run> = vec![];
    for r in by_command {
        match named.iter_mut().find(|o| o.name == r.name) {
            Some(o) if rank(r) < rank(o) => *o = r.clone(),
            Some(_) => {}
            None => named.push(r.clone()),
        }
    }
    let mut missing: Vec<String> = vec![];
    for r in earlier.iter().rev() {
        if !missing.contains(&r.name) && !repeats(&r.name) {
            missing.push(r.name.clone());
        }
    }
    // Una comprobación más estrecha que la de antes se nombra con su orden.
    for r in &mut named {
        if !repeats(&r.name) {
            r.name = scope(r).join(" ").chars().take(LABEL).collect();
        }
    }
    Receipt { after: named, missing, code: false, closed: next.is_some() }
}

/// Caracteres de una orden cuando se enseña en lugar de su nombre.
const LABEL: usize = 60;

/// Comprobaciones sin repetir que se nombran como mucho.
const NAMED: usize = 4;

/// «12 s», «2 min 5 s».
fn took(ms: u64) -> String {
    match ms / 1000 {
        0 => "menos de 1 s".into(),
        s if s < 60 => format!("{s} s"),
        s if s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{} min {} s", s / 60, s % 60),
    }
}

/// «cargo test, bien, 12 s».
fn sentence(r: &Run) -> String {
    let ms = r.ms.map_or_else(String::new, |ms| format!(", {}", took(ms)));
    match r.outcome {
        Outcome::Ok => format!("{}, bien{ms}", r.name),
        Outcome::Bad => format!("{}, mal{ms}", r.name),
        Outcome::Unknown => format!("{}, sin resultado claro", r.name),
        Outcome::Background => format!("{}, en segundo plano", r.name),
    }
}

/// Qué es cada trozo del recibo: decide su color.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Title,
    Plain,
    Ok,
    Bad,
    Missing,
}

/// Los trozos del recibo en orden: texto, qué es y lo que se lee al pasar el ratón.
fn parts(r: &Receipt) -> Vec<(String, Kind, String)> {
    let last = if r.code { "último cambio de código" } else { "último cambio" };
    let mut out = vec![];
    if r.after.is_empty() {
        out.push((format!("Nada comprobado después del {last}."), Kind::Title, String::new()));
    } else {
        out.push((format!("Después del {last}:"), Kind::Title, String::new()));
        for run in &r.after {
            let (kind, why) = match run.outcome {
                Outcome::Ok => (Kind::Ok, ""),
                Outcome::Bad => (Kind::Bad, ""),
                Outcome::Unknown => (Kind::Plain, "\nEl transcript no dice cómo acabó: la llamada lleva detrás otra orden o un filtro."),
                Outcome::Background => (Kind::Plain, ""),
            };
            out.push((sentence(run), kind, format!("{}{why}", run.command)));
        }
    }
    if !r.missing.is_empty() {
        let names = r.missing[..r.missing.len().min(NAMED)].join(", ");
        let more = if r.missing.len() > NAMED { format!(" y {} más", r.missing.len() - NAMED) } else { String::new() };
        let until = if r.closed { "sin ejecutar hasta el siguiente cambio" } else { "sin ejecutar desde el último cambio" };
        out.push((format!("{names}{more}: {until}"), Kind::Missing, format!("La sesión lo había ejecutado antes:\n{}", r.missing.join("\n"))));
    }
    out
}

/// Pinta el recibo; baja de línea si no cabe.
pub fn ui(ui: &mut egui::Ui, r: &Receipt, theme: &Theme) {
    let color = |c| crate::viewer::rgb(readable(c, &[theme.background], theme.foreground, 4.5));
    ui.horizontal_wrapped(|ui| {
        for (text, kind, hover) in parts(r) {
            let c: Color32 = match kind {
                Kind::Title => ui.visuals().weak_text_color(),
                Kind::Plain => color(theme.foreground),
                Kind::Ok => color(theme.ansi[2]),
                Kind::Bad => color(theme.ansi[1]),
                Kind::Missing => color(theme.ansi[3]),
            };
            let label = ui.add(Label::new(RichText::new(text).color(c)).wrap());
            if !hover.is_empty() {
                label.on_hover_text(hover);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn nombres_cortos_de_lo_que_se_ejecuta() {
        for (cmd, want) in [
            ("cd x && RUST_LOG=1 cargo +nightly test -p arusty 2>&1 | tail -5", &["cargo test"][..]),
            ("npm run lint && npx vitest run a.test.js", &["npm run lint", "vitest"]),
            ("timeout 60 python3 -m pytest -q; uv run pytest", &["pytest", "pytest"]),
            ("cd tests && timeout 900 unshare -rn python3 -m unittest discover -s . -q 2>&1 | grep -E \"^(FAIL|Ran|OK)\" | head", &["unittest"]),
            ("bash -lc 'cargo clippy && cargo build'", &["cargo clippy", "cargo build"]),
            ("scripts/perfil.sh; bash ./scripts/probar.sh a", &["perfil.sh", "probar.sh"]),
            ("/x/c test -p arusty", &["c test"]),
            ("./gradlew test; make docs-check; go vet ./...", &["gradlew test", "make docs-check", "go vet"]),
            // Leer, buscar, editar y git no cuentan; tampoco el texto de un heredoc ni el de unas comillas.
            ("git commit -m 'a\ncargo test\nb' && grep -rn 'cargo test' . | head; sed -i s/a/b/ x", &[]),
            ("cat > x.sh <<'EOF'\ncargo test\nEOF\nls", &[]),
            ("python3 - <<E\nimport x\nE\ncargo test", &["python3", "cargo test"]),
            ("cargo --version; for f in a b; do echo $f; done", &[]),
            ("while ! curl -s localhost; do sleep 1; done", &["curl"]),
        ] {
            assert_eq!(pieces(cmd).into_iter().map(|p| p.name).collect::<Vec<_>>(), want, "{cmd}");
        }
    }

    fn outcomes(cmd: &str, error: bool, out: &str, result: Value) -> Vec<Outcome> {
        let block = json!({"is_error": error, "content": out});
        runs("t", cmd, 1000, 13_000, &block, &result).into_iter().map(|r| r.outcome).collect()
    }

    #[test]
    fn resultado_solo_si_se_sabe() {
        use Outcome::*;
        assert_eq!(outcomes("cargo test", false, "", json!({})), [Ok]);
        assert_eq!(outcomes("cargo test", true, "Exit code 101\nx", json!("Error: Exit code 101")), [Bad]);
        // El código de salida es de `tail`: manda lo que dice la salida.
        assert_eq!(outcomes("cargo test | tail -5", false, "test result: ok. 3 passed; 0 failed", json!({})), [Ok]);
        assert_eq!(outcomes("cargo test | tail -5", false, "test result: FAILED. 2 passed; 1 failed", json!({})), [Bad]);
        assert_eq!(outcomes("cargo test | tail -5", false, "nada", json!({})), [Unknown]);
        assert_eq!(outcomes("cargo test | tail -5", false, "nada", json!({"hiddenRunFailure": "tests"})), [Bad]);
        assert_eq!(outcomes("set -o pipefail && cargo test | tail -5", false, "nada", json!({})), [Ok]);
        assert_eq!(outcomes("cargo test; echo fin", false, "nada", json!({})), [Unknown]);
        assert_eq!(outcomes("cargo test", false, "", json!({"backgroundTaskId": "b1"})), [Background]);
        // Denegada: no se ejecutó.
        assert_eq!(outcomes("cargo test", true, "The user doesn't want to proceed with this tool use", json!("x")), []);
        // Falla una de dos: la que dice la salida, o ninguna si la salida no lo dice.
        let two = "cargo clippy && cargo test";
        assert_eq!(outcomes(two, true, "Exit code 101\n    Finished `dev` profile\ntest result: FAILED. 1 failed", json!("x")), [Ok, Bad]);
        assert_eq!(outcomes(two, true, "Exit code 101", json!("x")), [Unknown, Unknown]);
    }

    #[test]
    fn el_final_de_una_orden_en_segundo_plano() {
        let mut r = runs("t9", "cargo test", 1000, 1100, &json!({"content": "en marcha"}), &json!({"backgroundTaskId": "b1"}));
        let notice = |id: &str| format!("<task-notification><tool-use-id>{id}</tool-use-id><status>failed</status><summary>«cargo test» failed with exit code 101</summary></task-notification>");
        finished(&mut r, &notice("otra"), 9000);
        assert_eq!(r[0].outcome, Outcome::Background);
        finished(&mut r, &notice("t9"), 61_000);
        assert_eq!((r[0].outcome, r[0].ms), (Outcome::Bad, Some(60_000)));
    }

    fn run(id: &str, cmd: &str, start: u64, error: bool) -> Vec<Run> {
        runs(id, cmd, start, start + 4000, &json!({"is_error": error, "content": "Exit code 1"}), &json!({}))
    }

    fn turn(number: usize, edits: &[(&str, &str, u64)]) -> Turn {
        let edits = edits.iter().map(|(id, p, at)| Edit { path: PathBuf::from(p), tool_use_id: id.to_string(), at_ms: *at, ..Edit::default() }).collect();
        Turn { number, edits, ..Turn::default() }
    }

    fn text(r: &Receipt) -> String {
        parts(r).into_iter().map(|p| p.0).collect::<Vec<_>>().join(" | ")
    }

    #[test]
    fn recibo_de_cada_turno() {
        let mut turns = vec![turn(1, &[("e1", "/p/a.rs", 10_000)]), turn(2, &[("e2", "/p/b.rs", 50_000), ("e3", "/p/LEEME.md", 70_000)])];
        let runs = [
            run("r1", "scripts/verifica.sh", 1000, false),
            run("r2", "cargo test", 20_000, true),
            run("r3", "cargo test una_cosa", 25_000, false),
            run("r4", "cargo test", 60_000, false),
            run("r5", "cargo clippy", 65_000, false),
        ]
        .concat();
        fill(&mut turns, runs.clone());
        assert_eq!(text(&turns[0].receipt), "Después del último cambio: | cargo test, mal, 4 s | verifica.sh: sin ejecutar hasta el siguiente cambio");
        // El cambio del LEEME no obliga a repetir los tests.
        assert_eq!(text(&turns[1].receipt), "Después del último cambio de código: | cargo test, bien, 4 s | cargo clippy, bien, 4 s | verifica.sh: sin ejecutar desde el último cambio");
        let mut turns = vec![turn(1, &[("e1", "/p/a.rs", 90_000)])];
        fill(&mut turns, runs);
        assert_eq!(text(&turns[0].receipt), "Nada comprobado después del último cambio. | cargo clippy, cargo test, verifica.sh: sin ejecutar desde el último cambio");
    }

    #[test]
    fn la_orden_que_cambia_y_comprueba() {
        // `edita.py` es el cambio; `cargo test` va detrás en la misma orden.
        let mut turns = vec![turn(1, &[("b1", "/p/a.rs", 10_000)]), turn(2, &[("b2", "/p/a.rs", 30_000)])];
        fill(&mut turns, [run("b1", "python3 edita.py && cargo test", 5000, false), run("b2", "sed -i s/a/b/ a.rs && cargo clippy", 26_000, false)].concat());
        assert_eq!(turns[0].receipt.after.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["cargo test"]);
        assert_eq!(turns[1].receipt.after.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["cargo clippy"]);
        assert_eq!(turns[1].receipt.missing, ["cargo test"]);
    }

    #[test]
    fn duraciones() {
        assert_eq!([400, 12_300, 125_000, 120_000].map(took), ["menos de 1 s", "12 s", "2 min 5 s", "2 min"]);
    }

    /// Órdenes que acaban con código 0 aunque la comprobación falle, siga en marcha o no se ejecute.
    #[test]
    fn ante_la_duda_no_dice_bien() {
        use Outcome::*;
        let hidden = || json!({"hiddenRunFailure": "tests"});
        for (cmd, out, result, want) in [
            ("set -euo pipefail\nset +e\ncargo test\necho \"rc=$?\"", "rc=101", json!({}), &[Unknown][..]),
            ("set -e\nif cargo test; then echo bien; else echo mal; fi", "mal", json!({}), &[Unknown]),
            ("set -e\ncargo test && echo bien\necho fin", "fin", json!({}), &[Unknown]),
            ("! cargo test", "", json!({}), &[Unknown]),
            ("cargo test > l.txt 2>&1 &", "", json!({}), &[Unknown]),
            ("cargo nextest run || cargo test", "", json!({}), &[Unknown, Unknown]),
            ("pytest -q | tail -3", "=== 3 passed, 1 error in 0.50s ===", json!({}), &[Bad]),
            ("pytest -q | tail -3", "=== 3 passed, 1 error in 0.50s ===", hidden(), &[Bad]),
            ("cargo test | head -5", "test result: ok. 3 passed; 0 failed", hidden(), &[Bad]),
            ("npm test", "2 passed, 3 failed", json!({}), &[Unknown]),
            // Un solo resultado para dos comprobaciones: no se sabe de cuál es.
            ("cargo test -p a | grep x; cargo test -p b | tail -1", "test result: ok. 3 passed; 0 failed", json!({}), &[Unknown, Unknown]),
            // Lo que sí se sabe.
            ("set -e\ncargo test\necho fin", "fin", json!({}), &[Ok]),
            ("cargo test && echo bien", "bien", json!({}), &[Ok]),
        ] {
            assert_eq!(outcomes(cmd, false, out, result), want, "{cmd}");
        }
    }

    #[test]
    fn un_test_ejecutado_antes_del_cambio_no_va_detras() {
        let of = |cmd: &str| {
            let mut t = vec![turn(1, &[("b1", "/p/a.rs", 10_000)])];
            fill(&mut t, run("b1", cmd, 5000, false));
            text(&t[0].receipt)
        };
        assert_eq!(of("cargo test && sed -i s/a/b/ a.rs"), "Nada comprobado después del último cambio. | cargo test: sin ejecutar desde el último cambio");
        assert_eq!(of("sed -i s/a/b/ a.rs && cargo test && echo x > b.rs"), "Después del último cambio: | cargo test, sin resultado claro");
        assert_eq!(of("sed -i s/a/b/ a.rs && cargo test > /tmp/salida.txt 2>&1"), "Después del último cambio: | cargo test, bien, 4 s");
    }

    #[test]
    fn un_test_filtrado_no_repite_la_bateria() {
        let of = |before: &str, after: &str| {
            let mut t = vec![turn(1, &[("e", "/p/a.rs", 10_000)])];
            fill(&mut t, [run("x", before, 1000, false), run("y", after, 20_000, false)].concat());
            text(&t[0].receipt)
        };
        let full = "Después del último cambio: | cargo test, bien, 4 s";
        assert_eq!(
            of("cargo test --workspace", "cargo test una_cosa 2>&1"),
            "Después del último cambio: | cargo test una_cosa, bien, 4 s | cargo test: sin ejecutar desde el último cambio"
        );
        assert_eq!(of("cargo test --workspace", "cargo test --workspace -q 2>&1"), full);
        assert_eq!(of("cargo test una_cosa", "cargo test"), full, "la de después es más amplia");
        assert_eq!(of("ls", "cargo test una_cosa"), "Después del último cambio: | cargo test una_cosa, bien, 4 s");
    }

    #[test]
    fn un_txt_que_decide_la_compilacion_es_codigo() {
        let of = |file: &str| {
            let mut t = vec![turn(1, &[("e", "/p/a.c", 10_000), ("f", file, 30_000)])];
            fill(&mut t, run("y", "make test", 20_000, false));
            t[0].receipt.after.len()
        };
        assert_eq!([of("/p/CMakeLists.txt"), of("/p/requirements-dev.txt"), of("/p/notas.txt")], [0, 0, 1]);
    }

    #[test]
    fn que_ordenes_pueden_cambiar_ficheros() {
        for cmd in ["sed -i s/a/b/ x.rs", "cat > x.rs <<'E'\na\nE", "python3 - <<E\nx\nE", "cd /p && git checkout -- a", "bash -c 'cp a b'", "grep -l a | xargs sed -i s/a/b/", "echo x >> a", "cargo fmt", "rm a.rs"] {
            assert!(may_write(cmd), "{cmd}");
        }
        for cmd in ["ls | head", "sed -n 1,5p x", "cargo test 2>&1 | tail -3", "git diff > /tmp/d", "grep 'a > b' x 2>/dev/null", "git log", "cp a /tmp/b", "sed -i s/a/b/ /tmp/x", "awk '$1>3' x", "echo x >&2"] {
            assert!(!may_write(cmd), "{cmd}");
        }
    }

    #[test]
    fn en_el_recibo_solo_salen_comprobaciones() {
        let of = |cmd: &str| {
            let mut t = vec![turn(1, &[("e", "/p/a.rs", 10_000)])];
            fill(&mut t, run("y", cmd, 20_000, false));
            text(&t[0].receipt)
        };
        let none = "Nada comprobado después del último cambio.";
        assert_eq!(
            of("ip=$(timeout 90 python3 -c \"import x; print(1)\") && echo \"$ip\" && cd .. && timeout 300 python3 verificar_stack.py \"$ip\" --muestra 10 2>&1 | tail -25"),
            "Después del último cambio: | verificar_stack.py, sin resultado claro"
        );
        for cmd in [
            "for app in \"web/scripts\" \"api\" \\\n  log; do echo \"$app\"; git log --oneline -3 -- \"$app\"; done",
            "pgrep -af node; git cat-file -t HEAD; git log --oneline | wc -l",
            "[ -f $f ] && python3 -c \"print(1)\"",
            "./despliega.sh && python3 latest.py && curl localhost",
        ] {
            assert_eq!(of(cmd), none, "{cmd}");
        }
        assert_eq!(of("./Validar.sh"), "Después del último cambio: | Validar.sh, bien, 4 s");
    }
}
