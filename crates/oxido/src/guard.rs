//! Guardia de producción: `oxido guardia`, hook `PreToolUse` de Claude Code con `matcher: "Bash"`. Lee las reglas de
//! `guardia.toml` y, si una casa con la orden, pide a Claude Code que pregunte al usuario
//! (`permissionDecision: "ask"`). Nunca responde `deny` y siempre sale con 0.
//!
//! Sin fichero, con el fichero roto o sin reglas que valgan en este entorno, no escribe nada. Con reglas, falla cerrado:
//! si no puede leer la orden (entrada de más de `MAX_INPUT`, JSON roto, `Bash` sin `command`) o una expresión falla al
//! comparar, pregunta con el motivo `UNCHECKED`. También pregunta si comprobar la orden pasa de `MAX_FORMS` formas, de
//! `MAX_BYTES` o de `TIME_LIMIT`, y si la orden lleva una expansión de llaves sin comillas (`{a,b}`).
//!
//! Cada regla se compara con varias formas de la orden (`candidates`): los trozos entre operadores, esos trozos sin
//! comillas, lo que va dentro de `sh -c`, `eval`, `$( … )` y comillas invertidas, y la orden entera sin comillas.
//! La guardia es una capa más de seguridad, no un sandbox: una orden bastante enrevesada (variables, base64) puede
//! pasar sin que ninguna regla case. Para cerrar el paso de verdad están los permisos de `settings.json`.

use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Motivo cuando hay reglas pero la orden no se pudo comprobar.
pub const UNCHECKED: &str = "Guardia: no se pudo comprobar la orden";

/// Tamaño máximo de la entrada del hook (bytes). Una entrada más larga no se comprueba y se pregunta.
const MAX_INPUT: u64 = 1 << 20;

/// Límites del trabajo de comprobar una orden: formas, bytes de todas las formas y tiempo. Al pasarlos, se pregunta.
const MAX_FORMS: usize = 2000;
const MAX_BYTES: usize = 4 * MAX_INPUT as usize;
const TIME_LIMIT: std::time::Duration = std::time::Duration::from_millis(20);

/// Niveles de `sh -c`, `eval`, `$( … )` y comillas invertidas que se abren.
const DEPTH: usize = 3;

/// Lo que escribe «Editar reglas de la guardia» la primera vez.
const EXAMPLE: &str = r#"# Guardia de producción de Óxido. Antes de cada orden de Bash, Claude Code ejecuta `oxido guardia`: si una regla
# casa con la orden, Claude pregunta antes de ejecutarla, aunque vaya en modo auto.
# La orden se parte por &&, ||, ;, |, & y saltos de línea (fuera de comillas). Cada regla se compara con cada trozo,
# con el trozo sin comillas, con lo que va dentro de sh -c, eval, $( ) y comillas invertidas, y con la orden entera.
# Usa \b y no ^ para que la regla case también tras `env X=1` o dentro de `sh -c "…"`.
# La guardia es una capa más, no un sandbox: una orden muy enrevesada (variables, base64) puede pasar.
#   nombre        lo que sale en la tarjeta de permiso: «Guardia: <nombre>»
#   orden         expresión regular
#   solo_entorno  opcional: la regla solo vale en los paneles con ese entorno (OXIDO_ENTORNO)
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

/// `$XDG_CONFIG_HOME/oxido/guardia.toml` (por defecto `~/.config/oxido/guardia.toml`).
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

/// Trozos de una orden de shell: la parte por `&&`, `||`, `;`, `|`, `|&`, `&` y saltos de línea que no van entre
/// comillas ni escapados con `\`. Un `&` de redirección (`2>&1`, `>&`, `&>`) no parte. Cada trozo va sin espacios a los
/// lados, sin `&`, `|`, `(` ni `{` delante y sin `)` ni `}` detrás (`(cd x && make)` da `cd x` y `make`). Los trozos
/// vacíos se descartan.
pub fn split(cmd: &str) -> Vec<&str> {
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
            Some(b'"') if c == b'\\' => i += 1,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                b'\\' => i += 1,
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

/// `s` sin comillas y con los escapes `\x` cambiados por `x`: `ter'raform' \apply` da `terraform apply`.
fn unquote(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {}
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// Palabras de un trozo como las ve la shell: separadas por espacios fuera de comillas, sin comillas ni escapes.
fn words(s: &str) -> Vec<String> {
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
            (None | Some('"'), '\\') => {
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

/// Órdenes que un trozo ejecuta por dentro: lo de `$( … )` y entre comillas invertidas, el guion de `sh -c`,
/// `bash -c`, `zsh -c` y `fish -c` (también `-lc`, `-ec`…) y lo que sigue a `eval`. `None` si pasan de `MAX_FORMS`
/// órdenes o de `MAX_BYTES`: cada `$(` copia hasta el final del trozo y `$($($(…` crecería con el cuadrado.
fn inners(piece: &str) -> Option<Vec<String>> {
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
        out.push(piece[start..j].to_string());
        from = start;
    }
    out.extend(piece.split('`').skip(1).step_by(2).map(String::from));
    let w = words(piece);
    let mut eval = false;
    for (k, word) in w.iter().enumerate() {
        match word.rsplit('/').next().unwrap_or(word) {
            // Un solo `eval` por trozo: los siguientes los abre el nivel de abajo.
            "eval" if !eval => {
                eval = true;
                out.push(w[k + 1..].join(" "));
            }
            "sh" | "bash" | "zsh" | "fish" => {
                let flag = w[k + 1..].iter().position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'));
                out.extend(flag.and_then(|f| w.get(k + 2 + f)).cloned());
            }
            _ => {}
        }
    }
    (out.len() <= MAX_FORMS && out.iter().map(String::len).sum::<usize>() <= MAX_BYTES).then_some(out)
}

/// `cmd` sin las continuaciones de línea (`\` seguida de salto de línea) fuera de comillas y entre comillas dobles,
/// como hace la shell antes de partir la orden.
fn join_lines(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let (mut chars, mut quote) = (cmd.chars(), None::<char>);
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None | Some('"'), '\\') => match chars.next() {
                Some('\n') => {}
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
fn braces(cmd: &str) -> bool {
    // Una entrada por `{` abierta en la palabra: `PARAM` para `${`, `COMMA` si ya lleva una coma sin comillas.
    const OPEN: u8 = 0;
    const COMMA: u8 = 1;
    const PARAM: u8 = 2;
    let b = cmd.as_bytes();
    let (mut i, mut quote, mut open) = (0, None::<u8>, Vec::new());
    while i < b.len() {
        let c = b[i];
        match (quote, c) {
            (None | Some(b'"'), b'\\') => i += 1,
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
/// Antes quita las continuaciones de línea (`join_lines`). `None` si hay que preguntar sin comparar: una expansión de
/// llaves (`braces`) o pasar de `MAX_FORMS`, de `MAX_BYTES` o de `deadline`.
pub fn candidates(cmd: &str, deadline: std::time::Instant) -> Option<Vec<String>> {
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
    fn collect(cmd: &str, depth: usize, w: &mut Work) -> Option<()> {
        let cmd = join_lines(cmd);
        if braces(&cmd) {
            return None;
        }
        w.push(unquote(&cmd))?;
        for piece in split(&cmd) {
            let plain = unquote(piece);
            if plain != piece {
                w.push(plain)?;
            }
            w.push(piece.to_string())?;
            if depth < DEPTH {
                for inner in inners(piece)? {
                    collect(&inner, depth + 1, w)?;
                }
            }
        }
        Some(())
    }
    let mut w = Work { out: Vec::new(), bytes: 0, deadline };
    collect(cmd, 0, &mut w)?;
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

/// Las reglas de `text` (texto de `guardia.toml`) que valen en el entorno `env` (`OXIDO_ENTORNO`). `None` si el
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
/// casa pero alguna expresión falló al comparar, `UNCHECKED`. `None` si nada casa.
pub fn check(rules: &[Rule], command: &str) -> Option<String> {
    check_until(rules, command, std::time::Instant::now() + TIME_LIMIT)
}

/// `check` con un límite de tiempo: pasado `deadline`, `UNCHECKED`.
fn check_until(rules: &[Rule], command: &str, deadline: std::time::Instant) -> Option<String> {
    let Some(forms) = candidates(command, deadline) else { return Some(UNCHECKED.to_string()) };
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
/// entrada demasiado larga, que no es JSON o un `Bash` sin `command` dan `UNCHECKED`. Otra herramienta sin
/// `command` (`Monitor` también pasa por `matcher: "Bash"`) no pregunta.
pub fn from_hook(input: &[u8], rules: &[Rule]) -> Option<String> {
    let unchecked = || Some(UNCHECKED.to_string());
    if input.len() as u64 > MAX_INPUT {
        return unchecked();
    }
    let Ok(v) = serde_json::from_slice::<Value>(input) else { return unchecked() };
    match v["tool_input"]["command"].as_str() {
        Some(command) => check(rules, command),
        None if v["tool_name"].as_str().is_some_and(|t| t != "Bash") => None,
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

/// `oxido guardia`: lee el JSON del hook por stdin. Si hay que preguntar, escribe `output` y avisa a Óxido
/// (`Kind::Guard`) para que la fila de la sesión enseñe el motivo. Siempre sale con 0.
pub fn run() -> ! {
    let _ = std::panic::catch_unwind(|| {
        let mut input = Vec::new();
        let _ = std::io::stdin().take(MAX_INPUT + 1).read_to_end(&mut input);
        let Ok(text) = std::fs::read_to_string(path()) else { return };
        let env = std::env::var("OXIDO_ENTORNO").ok().filter(|e| !e.is_empty());
        let Some(rules) = rules(&text, env.as_deref()).filter(|r| !r.is_empty()) else { return };
        let Some(reason) = from_hook(&input, &rules) else { return };
        println!("{}", output(&reason));
        let v: Value = serde_json::from_slice(&input).unwrap_or_default();
        if let Some(session) = v["session_id"].as_str().filter(|s| !s.is_empty()) {
            let e = crate::live::HookEvent {
                agent: stats::Agent::Claude,
                session: session.to_string(),
                kind: crate::live::Kind::Guard,
                detail: Some(reason),
                cwd: v["cwd"].as_str().unwrap_or_default().to_string(),
                pid: crate::live::agent_pid(std::process::id(), Path::new("/proc")),
                at: crate::live::now_ms(),
                transcript: None,
                agent_id: v["agent_id"].as_str().filter(|id| !id.is_empty()).map(String::from),
                file: None,
            };
            crate::live::send_event(&crate::live::socket_path(), &e);
        }
    });
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parte_por_operadores_fuera_de_comillas() {
        assert_eq!(split("cd x && terraform apply || echo no; ls | wc -l\nmake"), ["cd x", "terraform apply", "echo no", "ls", "wc -l", "make"]);
        assert_eq!(split(r#"echo "a && b; c | d" && rm 'x || y'"#), [r#"echo "a && b; c | d""#, "rm 'x || y'"]);
        assert_eq!(split(r"echo a\;b; ls"), [r"echo a\;b", "ls"]);
        assert_eq!(split(r#"echo "dice \"a;b\"" ; ls"#), [r#"echo "dice \"a;b\"""#, "ls"]);
        assert_eq!(split("terraform apply 2>&1 | tee log"), ["terraform apply 2>&1", "tee log"]);
        assert_eq!(split("make >&2 &>/dev/null &>> log"), ["make >&2 &>/dev/null &>> log"], "un & de redirección no parte");
        assert_eq!(split("sleep 1 & terraform apply"), ["sleep 1", "terraform apply"]);
        assert_eq!(split("make |& terraform apply"), ["make", "terraform apply"]);
        assert_eq!(split("(cd infra && terraform destroy)"), ["cd infra", "terraform destroy"]);
        assert_eq!(split("{ kubectl delete pod x; }"), ["kubectl delete pod x"]);
        assert_eq!(split("  ;; && "), Vec::<&str>::new());
        assert_eq!(split("echo 'sin cerrar && rm"), ["echo 'sin cerrar && rm"]);
        assert_eq!(split("ls ñ;ls"), ["ls ñ", "ls"]);
    }

    fn ask(rules_text: &str, command: &str, env: Option<&str>) -> Option<String> {
        check(&rules(rules_text, env).unwrap(), command)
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
        // Más de `DEPTH` niveles: ya no se abre, y la regla con ^ no casa con la orden entera.
        assert_eq!(ask(r, r#"sh -c "sh -c 'sh -c \"sh -c terraform\\ apply\"'""#, None), None);
        // Con \b en vez de ^, la misma regla casa con la forma del último nivel que se abre.
        let sin_ancla = "[[regla]]\nnombre = \"tf\"\norden = '\\bterraform (apply|destroy)'\n";
        assert_eq!(ask(sin_ancla, r#"sh -c "sh -c 'sh -c \"sh -c terraform\\ apply\"'""#, None).as_deref(), Some("Guardia: tf"));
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
        assert_eq!(check(&failing, &"a".repeat(30)).as_deref(), Some(UNCHECKED));
    }

    #[test]
    fn limite_de_trabajo() {
        let r = "[[regla]]\nnombre = \"tf\"\norden = '^terraform apply'\n";
        let list = rules(r, None).unwrap();
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        // Más de `MAX_FORMS` formas.
        assert!(candidates(&"true;".repeat(MAX_FORMS + 1), far).is_none());
        assert_eq!(ask(r, &"true;".repeat(MAX_FORMS + 1), None).as_deref(), Some(UNCHECKED));
        assert!(candidates(&"true;".repeat(100), far).is_some());
        // Más de `MAX_BYTES`: cada nivel de `bash -c` copia el guion entero.
        let big = format!("bash -c \"bash -c 'echo {}'\"", "x".repeat(MAX_INPUT as usize));
        assert!(candidates(&big, far).is_none());
        // Pasado el tiempo.
        assert_eq!(check_until(&list, "ls", std::time::Instant::now()).as_deref(), Some(UNCHECKED));
        // Un solo `eval` por trozo.
        assert_eq!(inners("eval eval eval terraform apply").unwrap(), ["eval eval terraform apply"]);
        assert_eq!(ask(r, "eval eval terraform apply", None).as_deref(), Some("Guardia: tf"));
        // `$($($(…`: cada `$(` copia hasta el final; se corta antes de crecer con el cuadrado.
        let nested = "echo $(".repeat(MAX_INPUT as usize / 7);
        let start = std::time::Instant::now();
        assert!(inners(&nested).is_none());
        assert_eq!(ask(r, &nested, None).as_deref(), Some(UNCHECKED));
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
    }

    #[test]
    fn continuacion_de_linea() {
        let r = "[[regla]]\nnombre = \"tf\"\norden = '^terraform apply'\n";
        assert_eq!(join_lines("terra\\\nform \\\napply"), "terraform apply");
        assert_eq!(join_lines("echo \"a\\\nb\" 'c\\\nd'"), "echo \"ab\" 'c\\\nd'", "entre comillas simples se queda");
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
    fn salida_pide_preguntar_con_el_motivo() {
        let v: Value = serde_json::from_str(&output("Guardia: ECS")).unwrap();
        assert_eq!(
            v,
            json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "ask", "permissionDecisionReason": "Guardia: ECS"}})
        );
    }
}
