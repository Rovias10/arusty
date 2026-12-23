//! La guardia de una misión: el hook `PreToolUse` que lleva su `claude` (`isolate::settings`). Deja pasar solo lo que entiende; lo
//! demás pide permiso, y ese permiso lo contesta el usuario. Con sandbox, los límites de las órdenes los pone él: la guardia
//! solo reconoce lo que sube, publica o despliega, para decirlo en claro. Lo que no va en el sandbox (`Edit`, `Write`, `Read`,
//! los conectores) lo decide ella. Sin sandbox, cada orden que no solo lea pregunta.
//!
//! Falla cerrada: si no puede leer sus reglas o la petición, o tarda más de `LIMIT`, la herramienta no se usa.

use crate::guard::{BASH, PS, inners, join_lines, split, words};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Fichero de la carpeta de la misión con sus reglas, y el que escribe el saludo de cada arranque.
const RULES: &str = "guardia.json";
pub const GREETING: &str = "saludo";
/// Muy por debajo del `timeout` del hook (30 s): pasado ese, Claude Code usaría la herramienta sin respuesta.
const LIMIT: Duration = Duration::from_secs(5);

const UNCHECKED: &str = "no se puede comprobar qué hace";
const SETTINGS: &str = "cambia git, los ajustes de Claude Code o del editor, o un fichero con claves";
const OUTSIDE: &str = "escribe fuera del proyecto";

/// Lo que vigila la guardia. Lo escribe Arusty al empezar; la sesión no llega a esa carpeta.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub root: PathBuf,
    /// Las órdenes van en el sandbox.
    pub boxed: bool,
    /// La comprobación.
    pub check: Vec<String>,
    /// Lo que no se lee (`isolate::secrets`).
    pub secrets: Vec<PathBuf>,
    /// Rutas en las que no se escribe: las mismas que cierra el sandbox, por el que no pasan `Edit` ni `Write`.
    pub closed: Vec<PathBuf>,
}

impl Rules {
    pub fn save(&self, store: &Path) -> Result<(), String> {
        serde_json::to_string(self).map_err(|e| e.to_string()).and_then(|t| std::fs::write(store.join(RULES), t).map_err(|e| e.to_string()))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Pass,
    /// Lo decide el usuario.
    Ask(&'static str),
    /// No, sin molestar a nadie: Claude sigue por otro camino.
    Deny(&'static str),
}

use Verdict::{Ask, Deny, Pass};

/// `arusty guardia saludo <carpeta>`: hook `SessionStart`. Deja dicho qué configuración usa de verdad este `claude`
/// (`CLAUDE_CONFIG_DIR`; vacía, la de siempre): Arusty para al que no ha saludado y al que usa otra de la que preparó.
pub fn greet(store: &str) -> ! {
    let _ = std::fs::write(Path::new(store).join(GREETING), std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default());
    std::process::exit(0)
}

/// `arusty guardia mision <carpeta>`: hook `PreToolUse`.
pub fn run(store: &str) -> ! {
    let mut input = Vec::new();
    let _ = std::io::stdin().take(crate::guard::MAX_INPUT + 1).read_to_end(&mut input);
    let (tx, rx) = std::sync::mpsc::channel();
    let (store, copy) = (PathBuf::from(store), input.clone());
    std::thread::spawn(move || {
        let rules = std::fs::read_to_string(store.join(RULES)).ok().and_then(|t| serde_json::from_str::<Rules>(&t).ok());
        let _ = tx.send(rules.map_or(Deny("la guardia de la misión no encuentra sus reglas"), |r| judge(&copy, &r)));
    });
    // También si el hilo cae.
    match rx.recv_timeout(LIMIT).unwrap_or(Deny("la guardia de la misión no ha podido mirarlo")) {
        Pass => {}
        Ask(why) => crate::guard::ask(&input, format!("Misión: {why}")),
        Deny(why) => println!("{}", json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": format!("Misión: {why}. Sigue sin ello.")}})),
    }
    std::process::exit(0)
}

pub fn judge(input: &[u8], r: &Rules) -> Verdict {
    if input.len() as u64 > crate::guard::MAX_INPUT {
        return Ask(UNCHECKED);
    }
    let Ok(v) = serde_json::from_slice::<Value>(input) else { return Ask(UNCHECKED) };
    let (tool, i) = (v["tool_name"].as_str().unwrap_or_default(), &v["tool_input"]);
    let cwd = v["cwd"].as_str().map_or_else(|| r.root.clone(), PathBuf::from);
    let path = |k: &str| i[k].as_str().map(|p| real(&cwd.join(p)));
    match tool {
        "Bash" | "PowerShell" | "Monitor" => match i["command"].as_str() {
            Some(c) => command(c, r, if tool == "PowerShell" { PS } else { BASH }),
            None => Ask(UNCHECKED),
        },
        "Edit" | "MultiEdit" | "Write" => path("file_path").map_or(Ask(UNCHECKED), |p| writes(&p, r)),
        "NotebookEdit" => path("notebook_path").map_or(Ask(UNCHECKED), |p| writes(&p, r)),
        "Read" | "Grep" | "Glob" | "LS" | "NotebookRead" => {
            let p = ["file_path", "path", "notebook_path"].iter().find_map(|k| path(k)).unwrap_or(cwd.clone());
            if r.secrets.iter().any(|s| p.starts_with(real(s))) { Deny("ahí hay credenciales") } else { Pass }
        }
        // Un agente en otra máquina o con su propio worktree trabaja fuera de la caja.
        "Agent" | "Task" => if i["isolation"].is_null() { Pass } else { Ask("lanza un agente que trabaja fuera de este proyecto") },
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskGet" | "TaskList" | "TaskOutput" | "TaskStop" | "BashOutput" | "KillShell" | "KillBash" | "ToolSearch" | "Skill" | "WebSearch" | "AskUserQuestion" | "ReportFindings" | "StructuredOutput" => Pass,
        t if t.starts_with(crate::lienzo_tools::PREFIX) => lienzo(&t[crate::lienzo_tools::PREFIX.len()..], i, r),
        t if t.starts_with("mcp__") => if mcp_reads(t) { Pass } else { Ask("usa un conector que puede cambiar o enviar algo") },
        _ => Ask("usa una herramienta que Arusty no conoce"),
    }
}

/// El Lienzo, solo con lo de este equipo. Dónde está la página en cada momento lo mira él mismo (`lienzo_tools::gate`), que en una
/// misión no pregunta: aquí se para lo que ya se ve que sale.
fn lienzo(tool: &str, i: &Value, r: &Rules) -> Verdict {
    use crate::lienzo_tools::{Site, Tool, site, target};
    if !Tool::ALL.iter().any(|t| t.name() == tool) {
        return Ask("usa una herramienta que Arusty no conoce");
    }
    let Some(to) = i["direccion"].as_str().filter(|_| tool == Tool::Open.name()) else { return Pass };
    if target(to, &r.root).is_some_and(|u| matches!(site(&u, &r.root), Site::Local | Site::File)) { Pass } else { Deny("el Lienzo solo abre webs y ficheros de este proyecto y de este equipo") }
}

/// El nombre de una herramienta de un conector dice que solo lee: empieza (quizá tras el nombre del servicio) por un verbo de
/// leer y no lleva ninguno de cambiar.
fn mcp_reads(tool: &str) -> bool {
    const READ: [&str; 8] = ["get", "list", "search", "read", "find", "lookup", "describe", "show"];
    const WRITE: [&str; 22] = [
        "create", "update", "delete", "remove", "send", "post", "write", "add", "set", "run", "execute", "exec", "call", "move", "edit", "save", "upload", "publish", "mark", "reply", "archive", "and",
    ];
    let mut spaced = String::new();
    for c in tool.rsplit("__").next().unwrap_or(tool).chars() {
        if c.is_uppercase() {
            spaced.push('_');
        }
        spaced.extend(c.to_lowercase());
    }
    let w: Vec<&str> = spaced.split(['_', '-', '.']).filter(|w| !w.is_empty()).collect();
    w.iter().take(2).any(|x| READ.contains(x)) && !w.iter().any(|x| WRITE.contains(x))
}

/// Escribir en `p`, ya resuelta. Dentro del proyecto, menos git, los ajustes que ejecutan cosas y lo que decide la comprobación.
fn writes(p: &Path, r: &Rules) -> Verdict {
    if p.starts_with(real(&crate::isolate::home()).join(".claude/projects")) {
        return Deny("en una misión no se guarda memoria");
    }
    let Ok(rel) = p.strip_prefix(real(&r.root)) else { return Ask(OUTSIDE) };
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
    if parts.is_empty() || crate::checks::protected(&parts.join("/")) {
        return Ask(SETTINGS);
    }
    if crate::checks::defines(&parts.join("/"), &r.check) {
        return Ask("cambia un fichero que decide qué se comprueba");
    }
    if r.closed.iter().any(|d| p.starts_with(real(d))) {
        return Ask("cambia los ganchos de git, otro repositorio u otro sitio cerrado en esta misión");
    }
    Pass
}

/// La ruta de verdad: sin `..` y con todos los enlaces resueltos, también el último componente y los que no llevan a nada.
pub(crate) fn real(p: &Path) -> PathBuf {
    let mut todo: Vec<std::ffi::OsString> = p.components().rev().map(|c| c.as_os_str().to_os_string()).collect();
    let mut out = PathBuf::new();
    let mut links = 0;
    while let Some(c) = todo.pop() {
        match Path::new(&c).components().next() {
            Some(Component::ParentDir) => drop(out.pop()),
            Some(Component::CurDir) | None => {}
            _ => {
                out.push(&c);
                if links < 64
                    && crate::plataforma::may_check_on_disk(&out)
                    && let Ok(to) = std::fs::read_link(&out)
                {
                    links += 1;
                    out.pop();
                    todo.extend(to.components().rev().map(|c| c.as_os_str().to_os_string()));
                }
            }
        }
    }
    out
}

fn command(cmd: &str, r: &Rules, esc: char) -> Verdict {
    if !r.boxed {
        return if reads(cmd, esc) || words(cmd, esc) == r.check { Pass } else { Ask("sin sandbox, cada orden la decides tú") };
    }
    ships(cmd, esc, 0).map_or(Pass, Ask)
}

/// Lo mismo con la comprobación que propone un repo o escribe el usuario.
pub fn command_ships(line: &str) -> bool {
    ships(line, if cfg!(windows) { PS } else { BASH }, 0).is_some()
}

/// Solo lee: cada trozo es una orden de esta lista, sin redirecciones ni nada dentro.
fn reads(cmd: &str, esc: char) -> bool {
    const READ: [&str; 12] = ["cat", "ls", "head", "tail", "wc", "grep", "pwd", "echo", "stat", "cut", "nl", "diff"];
    let pieces = split(cmd, esc);
    !cmd.contains(['>', '<', '`', '$', '(', '{']) && !pieces.is_empty() && pieces.iter().all(|p| words(p, esc).first().is_some_and(|w| READ.contains(&w.as_str())))
}

/// Por qué una orden es de las que decide el usuario: sube, publica o despliega. Dentro del sandbox fallaría igual, por falta de
/// red; reconocerla sirve para decirlo en vez de dejar que Claude pelee con el error.
fn ships(cmd: &str, esc: char, depth: usize) -> Option<&'static str> {
    const GITHUB: &str = "sube o cambia algo en GitHub";
    const PUBLISH: &str = "publica algo";
    const DEPLOY: &str = "despliega o cambia un servicio";
    let cmd = crate::receipt::without_heredocs(&join_lines(cmd, esc));
    for piece in split(&cmd, esc) {
        let all = words(piece, esc);
        let w = crate::receipt::bare(&all);
        let base = w.first().map(|p| crate::plataforma::exe_stem(p.rsplit(['/', '\\']).next().unwrap_or(p))).unwrap_or_default();
        let args: Vec<&str> = w.iter().skip(1).map(String::as_str).filter(|a| !a.starts_with('-')).collect();
        let any = |list: &[&str]| args.iter().any(|a| list.contains(a));
        let why = match base.as_str() {
            // `git -C x push`: el valor de `-C` va antes; `git stash push` y `git commit -m push` no suben nada.
            "git" => (any(&["push", "send-pack", "send-email"]) && !any(&["stash", "commit", "log", "grep", "config", "show", "tag", "branch"])).then_some(GITHUB),
            "gh" | "glab" | "hub" => (!any(&["view", "list", "diff", "status", "checks", "search"])).then_some(GITHUB),
            "npm" | "pnpm" | "yarn" | "bun" | "npx" | "cargo" | "uv" | "poetry" | "gem" | "docker" | "podman" | "helm" | "make" | "just" | "task" | "gradle" | "gradlew" | "mvn" | "hatch" | "flit" => {
                args.iter().take(3).any(|a| delivers(a)).then_some(PUBLISH)
            }
            "twine" | "goreleaser" | "vsce" | "semantic-release" => Some(PUBLISH),
            "terraform" | "tofu" | "pulumi" | "kubectl" | "aws" | "gcloud" | "az" | "cdk" | "serverless" | "sls" | "vercel" | "netlify" | "fly" | "flyctl" | "heroku" | "wrangler" | "ansible-playbook" | "ssh" | "scp" => {
                (!any(&["validate", "fmt", "version", "synth", "help"])).then_some(DEPLOY)
            }
            "sh" | "bash" | "zsh" | "fish" | "python" | "python3" | "node" => args.first().is_some_and(|a| a.contains('.') && delivers(a)).then_some(DEPLOY),
            _ => w.first().is_some_and(|p| (p.contains('/') || p.contains('.')) && delivers(p.rsplit('/').next().unwrap_or(p))).then_some(DEPLOY),
        };
        if why.is_some() {
            return why;
        }
        // Lo de dentro de `bash -c`, `$( )`, `eval`… Demasiado hondo o ilegible: pregunta.
        let Some(inner) = inners(piece, esc) else { return Some(UNCHECKED) };
        if depth >= crate::guard::DEPTH && !inner.is_empty() {
            return Some(UNCHECKED);
        }
        if let Some(why) = inner.iter().find_map(|(c, e)| ships(c, *e, depth + 1)) {
            return Some(why);
        }
    }
    None
}

/// Un objetivo o un guion que, por su nombre, publica o despliega: `release:patch`, `deploy.sh`.
fn delivers(name: &str) -> bool {
    name.to_lowercase().split([':', '-', '_', '.', '/']).any(|w| matches!(w, "deploy" | "publish" | "release" | "push" | "upload" | "desplegar" | "publicar"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(root: &Path, boxed: bool) -> Rules {
        Rules { root: root.into(), boxed, check: vec!["sh".into(), "ver.sh".into()], secrets: crate::isolate::secrets(&[]), closed: vec![root.join("lib/otro")] }
    }

    fn ask(r: &Rules, tool: &str, i: Value) -> Verdict {
        judge(json!({"tool_name": tool, "tool_input": i, "cwd": r.root}).to_string().as_bytes(), r)
    }

    fn bash(boxed: bool, c: &str) -> Verdict {
        ask(&rules(Path::new("/srv/x"), boxed), "Bash", json!({"command": c}))
    }

    #[test]
    fn con_sandbox_pasa_todo_menos_lo_que_sube_publica_o_despliega() {
        for c in ["git push", "cargo test && git push -u origin x", "git -C . push --force", "bash -lc 'git push'", "echo $(git push)", "timeout 9 env X=1 git push", "gh pr create", "npm publish", "pnpm run release:patch", "cargo publish", "docker push x", "make deploy", "./scripts/deploy.sh", "bash publicar.sh", "terraform apply", "aws s3 cp a s3://b", "kubectl delete pod x"] {
            assert!(matches!(bash(true, c), Ask(_)), "{c}");
        }
        for c in ["cargo test 2>&1 | tail -40", "cargo build --release && ./target/release/app", "git stash push", "git log --grep push", "cat > n.md <<EOF\nnpm publish\nEOF", "rm -rf target", "mkdir -p src/{a,b}", "\"$PY\" -m pytest tests/test_deploy.py", "gh pr view 3", "terraform validate", "curl https://example.com"] {
            assert_eq!(bash(true, c), Pass, "{c}: el sandbox pone el límite");
        }
    }

    #[test]
    fn sin_sandbox_cada_orden_que_no_solo_lee_pregunta() {
        for c in ["cat a.txt | head -3", "ls -la src", "grep -rn x . && wc -l a", "sh ver.sh"] {
            assert_eq!(bash(false, c), Pass, "{c}");
        }
        for c in ["cargo test", "python3 x.py", "echo x > a", "cat $(rm a)", "ls; rm a", "cat a | sh", "sh ver.sh; rm a", "find . -delete", ""] {
            assert!(matches!(bash(false, c), Ask(_)), "{c}");
        }
    }

    #[test]
    fn conectores_y_herramientas_desconocidas() {
        let r = rules(Path::new("/srv/x"), true);
        for t in ["mcp__signoz__signoz_search_logs", "mcp__a__get_item", "mcp__a__listProjects", "WebSearch", "TodoWrite"] {
            assert_eq!(ask(&r, t, json!({})), Pass, "{t}");
        }
        for t in ["mcp__asana__create_task", "mcp__x__sendMessage", "mcp__db__query", "mcp__x__get_and_delete", "mcp__x__tool", "WebFetch", "CronCreate", "Nueva"] {
            assert!(matches!(ask(&r, t, json!({})), Ask(_)), "{t}");
        }
        for (t, i) in [("abrir", json!({"direccion": "5173"})), ("abrir", json!({"direccion": "http://localhost:3000/x"})), ("pulsar", json!({"elemento": "3"})), ("capturar", json!({}))] {
            assert_eq!(ask(&r, &format!("mcp__lienzo__{t}"), i), Pass, "{t}");
        }
        for to in ["https://x.dev", "http://localhost.x.dev/", "/etc/passwd", "file:///etc/passwd", "x.dev"] {
            assert!(matches!(ask(&r, "mcp__lienzo__abrir", json!({"direccion": to})), Deny(_)), "{to}");
        }
        assert!(matches!(ask(&r, "mcp__lienzo__otra", json!({})), Ask(_)));
        assert!(matches!(ask(&r, "Agent", json!({"isolation": "remote"})), Ask(_)) && ask(&r, "Agent", json!({"prompt": "x"})) == Pass);
        assert!(matches!(judge(b"no es json", &r), Ask(_)) && matches!(ask(&r, "Bash", json!({})), Ask(_)) && matches!(ask(&r, "Write", json!({})), Ask(_)));
        assert!(matches!(ask(&r, "Read", json!({"file_path": crate::isolate::home().join(".ssh/id_rsa")})), Deny(_)));
        assert_eq!(ask(&r, "Read", json!({"file_path": "/etc/hosts"})), Pass);
    }

    #[test]
    fn solo_se_escribe_en_el_proyecto() {
        let dir = std::env::temp_dir().join(format!("arusty-guardia-mision-{}", std::process::id()));
        let root = dir.join("proyecto");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let r = rules(&root, true);
        let write = |p: &str| ask(&r, "Write", json!({"file_path": root.join(p)}));
        assert_eq!((write("src/a.rs"), write("nueva/b.rs"), write("tests/a.rs")), (Pass, Pass, Pass));
        for p in ["../fuera.txt", "src/../../x", ".git/config", "sub/.git/hooks/pre-commit", ".claude/settings.json", ".CLAUDE/settings.json", ".mcp.json", "ver.sh", "package.json", "crate/build.rs", "tests/conftest.py", ".env", "web/.env.local", "lefthook-local.yaml", ".lefthook/pre-commit/x", "lib/otro/a.rs", ""] {
            assert!(matches!(write(p), Ask(_)), "{p}");
        }
        assert!(matches!(ask(&r, "Edit", json!({"file_path": crate::isolate::home().join(".bashrc")})), Ask(_)));
        assert!(matches!(ask(&r, "Write", json!({"file_path": crate::isolate::home().join(".claude/projects/x/memory/a.md")})), Deny(_)));
        // Enlaces: a una carpeta de fuera, a un fichero que aún no existe y a `.git`.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&dir, root.join("carpeta")).unwrap();
            symlink(dir.join("no-existe"), root.join("roto")).unwrap();
            symlink("../proyecto/.git", root.join("src/g")).unwrap();
            symlink("a", root.join("b")).unwrap();
            symlink("b", root.join("a")).unwrap();
            for p in ["carpeta/x", "roto", "src/g/config"] {
                assert!(matches!(write(p), Ask(_)), "{p}");
            }
            write("a");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
