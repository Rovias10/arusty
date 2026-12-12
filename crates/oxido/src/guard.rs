//! Guardia de producción: `oxido guardia`, hook `PreToolUse` de Claude Code con `matcher: "Bash"`. Lee las reglas de
//! `guardia.toml` y, si una casa con algún trozo de la orden, pide a Claude Code que pregunte al usuario
//! (`permissionDecision: "ask"`). Nunca bloquea (`deny`) ni falla: sin fichero, con el fichero roto, con un JSON raro
//! o sin ninguna regla que case, sale con 0 y sin escribir nada.

use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Lo que escribe «Editar reglas de la guardia» la primera vez.
const EXAMPLE: &str = r#"# Guardia de producción de Óxido. Antes de cada orden de Bash, Claude Code ejecuta `oxido guardia`: si una regla
# casa con algún trozo de la orden, Claude pregunta antes de ejecutarla, aunque vaya en modo auto.
# La orden se parte por &&, ||, ;, | y saltos de línea (fuera de comillas); cada trozo se compara con `orden`.
#   nombre        lo que sale en la tarjeta de permiso: «Guardia: <nombre>»
#   orden         expresión regular
#   solo_entorno  opcional: la regla solo vale en los paneles con ese entorno (OXIDO_ENTORNO)
# Quita el # de las reglas que quieras usar.

# [[regla]]
# nombre = "cambiar balanceadores"
# orden = 'aws elbv2 (modify|delete|create)-'
# solo_entorno = "prod"

# [[regla]]
# nombre = "cambiar servicios de ECS"
# orden = 'aws ecs (update-service|delete-)'
# solo_entorno = "prod"

# [[regla]]
# nombre = "terraform apply o destroy"
# orden = 'terraform (apply|destroy)'

# [[regla]]
# nombre = "push forzado"
# orden = 'git push .*--force'

# [[regla]]
# nombre = "kubectl delete"
# orden = 'kubectl delete'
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

/// Trozos de una orden de shell: la parte por `&&`, `||`, `;`, `|` y saltos de línea que no van entre comillas ni
/// escapados con `\`. Cada trozo va sin espacios ni paréntesis o llaves a los lados (`(cd x && make)` da `cd x` y
/// `make`). Los trozos vacíos se descartan.
pub fn split(cmd: &str) -> Vec<&str> {
    let b = cmd.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i, mut quote) = (0, 0, None::<u8>);
    let mut push = |from: usize, to: usize| {
        let piece = cmd[from..to].trim_matches(|c: char| c.is_whitespace() || "(){}".contains(c));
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
                    let double = b.get(i + 1) == Some(&c) && c != b';' && c != b'\n';
                    // Un `&` suelto (`2>&1`, `cmd &`) no separa órdenes para la guardia.
                    if c != b'&' || double {
                        push(start, i);
                        i += usize::from(double);
                        start = i + 1;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    push(start, b.len().max(start));
    out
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

/// Motivo de la primera regla de `rules` (texto de `guardia.toml`) que casa con algún trozo de `command` y vale en
/// el entorno `env` (`OXIDO_ENTORNO`): «Guardia: <nombre>». `None` si ninguna casa o el fichero no se lee.
pub fn decide(rules: &str, command: &str, env: Option<&str>) -> Option<String> {
    let file: File = toml::from_str(rules).ok()?;
    let pieces = split(command);
    file.regla.into_iter().find_map(|r| {
        let (nombre, orden) = (r.nombre?, r.orden?);
        if r.solo_entorno.is_some_and(|e| Some(e.as_str()) != env) {
            return None;
        }
        let re = fancy_regex::Regex::new(&orden).ok()?;
        pieces.iter().any(|p| re.is_match(p).unwrap_or(false)).then(|| format!("Guardia: {nombre}"))
    })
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

/// `oxido guardia`: lee el JSON del hook por stdin. Si una regla casa, escribe `output` y avisa a Óxido (`Kind::Guard`)
/// para que la fila de la sesión enseñe el motivo. Siempre sale con 0.
pub fn run() -> ! {
    let _ = std::panic::catch_unwind(|| {
        let mut input = String::new();
        let _ = std::io::stdin().take(1 << 20).read_to_string(&mut input);
        let Ok(v) = serde_json::from_str::<Value>(&input) else { return };
        let Some(command) = v["tool_input"]["command"].as_str() else { return };
        let Ok(rules) = std::fs::read_to_string(path()) else { return };
        let env = std::env::var("OXIDO_ENTORNO").ok().filter(|e| !e.is_empty());
        let Some(reason) = decide(&rules, command, env.as_deref()) else { return };
        println!("{}", output(&reason));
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
        assert_eq!(split("(cd infra && terraform destroy)"), ["cd infra", "terraform destroy"]);
        assert_eq!(split("{ kubectl delete pod x; }"), ["kubectl delete pod x"]);
        assert_eq!(split("  ;; && "), Vec::<&str>::new());
        assert_eq!(split("echo 'sin cerrar && rm"), ["echo 'sin cerrar && rm"]);
        assert_eq!(split("ls ñ;ls"), ["ls ñ", "ls"]);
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
        assert_eq!(decide(RULES, "aws ecs update-service --force", Some("prod")).as_deref(), Some("Guardia: ECS"));
        assert_eq!(decide(RULES, "aws ecs update-service", Some("dev")), None, "solo en prod");
        assert_eq!(decide(RULES, "aws ecs update-service", None), None, "sin entorno");
        assert_eq!(decide(RULES, "cd infra && terraform apply", None).as_deref(), Some("Guardia: terraform"), "^ casa con cada trozo");
        assert_eq!(decide(RULES, "echo 'terraform apply'", None), None, "entre comillas no es una orden");
        assert_eq!(decide(RULES, "ls -la", None), None, "una regla sin nombre se salta");
        assert_eq!(decide("esto no es toml [[", "terraform apply", None), None);
        assert_eq!(decide("", "terraform apply", None), None);
        assert_eq!(decide(EXAMPLE, "terraform apply", None), None, "el ejemplo va comentado");
        let sin_comentar: String = EXAMPLE.lines().map(|l| l.strip_prefix("# ").filter(|l| l.starts_with(['[', 'n', 'o', 's'])).unwrap_or("")).collect::<Vec<_>>().join("\n");
        assert_eq!(decide(&sin_comentar, "git push origin main --force", None).as_deref(), Some("Guardia: push forzado"));
        assert_eq!(decide(&sin_comentar, "aws elbv2 delete-listener --arn x", Some("prod")).as_deref(), Some("Guardia: cambiar balanceadores"));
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
