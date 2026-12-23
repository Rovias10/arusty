//! El aislamiento de una misión, que es lo que de verdad pone sus límites en Linux:
//! - Las órdenes de Claude van en el sandbox de Claude Code (`settings`, que solo vale para ese proceso): sin red, sin
//!   credenciales y sin poder escribir fuera del proyecto, en `.git`, en `.claude` ni en lo que decide la comprobación.
//! - La comprobación ejecuta código que ha escrito Claude: va en su propio `bwrap` (`check_argv`), sin red ni credenciales.
//!
//! Comprobado con Claude Code 2.1.354: lo que `--settings` niega manda sobre lo que abren los ajustes del usuario
//! (`denyWrite` gana a `additionalDirectories`), pero sus listas se suman. Por eso `openings` las lee antes de empezar.
//! - Si abren una carpeta que contiene el proyecto, cerrarla con `denyWrite` cerraría también el proyecto. Entonces el `claude`
//!   entero va además en otro `bwrap` (`wrap`): esa carpeta, de solo lectura, y el proyecto, con escritura. Lo impone el núcleo, y
//!   el sandbox de sus órdenes va dentro y no lo puede quitar.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Credenciales y datos de Arusty, desde la carpeta personal: ni Claude ni la comprobación los leen.
pub const SECRETS: [&str; 25] = [
    ".ssh", ".aws", ".gnupg", ".kube", ".docker", ".azure", ".config/gh", ".config/glab-cli", ".config/gcloud", ".config/arusty", ".config/oxido", ".local/share/arusty", ".local/share/oxido",
    ".local/share/claude-swap", ".local/share/keyrings", ".password-store", ".netrc", ".git-credentials", ".npmrc", ".pypirc", ".vault-token", ".cargo/credentials.toml", ".claude/.credentials.json", ".claude.json", ".codex/auth.json",
];

/// Cachés que las herramientas leen y escriben: la comprobación ve las de verdad y lo que escriba en ellas se tira.
const CACHES: [&str; 6] = [".cache", ".cargo", ".npm", "go", ".gradle", ".m2"];

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// Prueba el aislamiento de verdad: lanza algo dentro, con una capa de escritura desechable. `Err`: por qué no se puede. E/S:
/// en un hilo.
pub fn available() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("en este sistema no hay sandbox".into());
    }
    for p in ["bwrap", "socat"] {
        if crate::plataforma::find_program(p).is_none() {
            return Err(format!("falta el programa «{p}»"));
        }
    }
    let run = |extra: &[&str]| {
        let mut c = std::process::Command::new("bwrap");
        c.args(["--unshare-pid", "--unshare-net", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]).args(extra).args(["--", "true"]);
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
    };
    if !run(&[]) {
        return Err("el sistema no deja usar «bwrap»".into());
    }
    if run(&["--overlay-src", "/usr", "--tmp-overlay", "/usr"]) { Ok(()) } else { Err("hace falta «bwrap» 0.11 o más nuevo".into()) }
}

/// Las carpetas de configuración que puede usar el `claude` de una cuenta: la de siempre y, con una cuenta de `cswap`, la suya.
/// `cswap run N` usa la de siempre si esa cuenta ya es la global. Cuál fue de verdad lo dice el saludo de la guardia.
pub struct Profiles {
    pub dirs: Vec<PathBuf>,
    /// Lo que puede traer `CLAUDE_CONFIG_DIR` en el proceso.
    pub names: Vec<String>,
}

pub fn profiles(account: Option<u32>) -> Profiles {
    let set = std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default();
    let mut p = Profiles { dirs: vec![if set.is_empty() { home().join(".claude") } else { PathBuf::from(&set) }], names: vec![set] };
    if let Some(n) = account {
        for e in std::fs::read_dir(swap_dir().join("sessions")).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(&format!("{n}-")) {
                p.names.push(e.path().to_string_lossy().into_owned());
                p.dirs.push(e.path());
            }
        }
    }
    p
}

/// Datos de `cswap`: las credenciales de todas las cuentas.
fn swap_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".local/share")).join("claude-swap")
}

/// Todo lo que ni Claude ni la comprobación leen: `SECRETS` y las credenciales de cada carpeta de configuración.
pub fn secrets(profiles: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = SECRETS.map(|s| home().join(s)).into();
    out.push(swap_dir());
    out.extend(profiles.iter().flat_map(|p| [".credentials.json", ".claude.json"].map(|f| p.join(f))));
    out.extend([crate::data_dir(), crate::config_path().parent().map(Path::to_path_buf).unwrap_or_default()]);
    // Un enlace (a una carpeta de dotfiles, por ejemplo) y a dónde lleva.
    out.extend(out.iter().filter_map(|p| p.canonicalize().ok()).collect::<Vec<_>>());
    out.retain(|p| p.is_absolute());
    out.sort();
    out.dedup();
    out
}

/// Variables de `names` que dan acceso a algo: ni `claude` ni la comprobación las heredan.
pub fn secret_vars(names: impl Iterator<Item = String>) -> Vec<String> {
    const WHOLE: [&str; 4] = ["SSH_AUTH_SOCK", "SSH_AGENT_PID", "DBUS_SESSION_BUS_ADDRESS", "KUBECONFIG"];
    const START: [&str; 9] = ["AWS_", "GH_", "GITHUB_", "GITLAB_", "AZURE_", "GOOGLE_", "CLOUDFLARE_", "NPM_", "DOCKER_"];
    const PART: [&str; 7] = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "API_KEY", "PRIVATE_KEY"];
    let mut out: Vec<String> = names
        .filter(|n| {
            let u = n.to_ascii_uppercase();
            WHOLE.contains(&u.as_str()) || START.iter().any(|s| u.starts_with(s)) || PART.iter().any(|p| u.contains(p))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Las que necesita el propio `claude` para entrar en su cuenta: él las ve; sus órdenes, no.
pub fn is_claude_var(name: &str) -> bool {
    name.starts_with("ANTHROPIC_") || name.starts_with("CLAUDE_")
}

/// Lo que los ajustes de Claude Code abren a la escritura además del proyecto.
#[derive(Debug, Default, PartialEq)]
pub struct Openings {
    /// Fuera del proyecto: se cierra con `denyWrite`.
    pub outside: Vec<PathBuf>,
    /// Contienen el proyecto, ya sin enlaces: las cierra `wrap`.
    pub around: Vec<PathBuf>,
}

/// Lo que los ajustes de Claude Code del usuario y del proyecto abren fuera de `root`, para cerrarlo. `Err`: abren algo que no
/// se puede cerrar desde fuera.
pub fn openings(root: &Path, cwd: &Path, profiles: &[PathBuf]) -> Result<Openings, String> {
    // Los de la empresa mandan sobre `--settings`: si hablan del sandbox o de los hooks, no se sabe qué quedaría.
    let company = profiles.iter().map(|p| p.join("remote-settings.json")).chain([PathBuf::from("/etc/claude-code/managed-settings.json")]);
    let parts = std::fs::read_dir("/etc/claude-code/managed-settings.d").into_iter().flatten().flatten().map(|e| e.path());
    for f in company.chain(parts) {
        if std::fs::read_to_string(&f).is_ok_and(|t| ["\"sandbox\"", "\"disableAllHooks\"", "\"allowManagedHooksOnly\""].iter().any(|k| t.contains(k))) {
            return Err(format!("{} fija el sandbox o los hooks por su cuenta", f.display()));
        }
    }
    let mut files: Vec<(PathBuf, bool)> = profiles.iter().map(|p| (p.join("settings.json"), true)).collect();
    for d in [root, cwd] {
        files.extend(["settings.json", "settings.local.json"].map(|f| (d.join(".claude").join(f), false)));
    }
    let mut out = Openings::default();
    let real = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    for (file, mine) in files {
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("no se puede leer {}: {e}", file.display())),
        };
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("no se entiende {}: {e}", file.display()))?;
        let base = if mine { file.parent().unwrap_or(cwd) } else { cwd };
        for p in opened(&v, mine, base).map_err(|e| format!("{} {e}", file.display()))? {
            let to = p.canonicalize().unwrap_or_else(|_| p.clone());
            if [&p, &to].iter().any(|p| root.starts_with(p) || real.starts_with(p)) {
                // El proyecto mismo ya está abierto, y es lo que se quiere.
                if to != real && !out.around.contains(&to) {
                    out.around.push(to);
                }
                continue;
            }
            // Las dos formas: la escrita y la real, por si pasa por un enlace.
            for p in [to, p] {
                if !p.starts_with(root) && !p.starts_with(&real) && !out.outside.contains(&p) {
                    out.outside.push(p);
                }
            }
        }
    }
    Ok(out)
}

/// La caja del `claude` entero cuando sus ajustes abren carpetas que contienen el proyecto (`Openings::around`): el disco como
/// está, esas carpetas de solo lectura y `root` con escritura. Vacío: no hace falta. `needed`: donde tiene que escribir el propio
/// `claude`. `Err`: lo abierto lo contiene, y cerrarlo lo dejaría sin funcionar.
pub fn wrap(root: &Path, around: &[PathBuf], needed: &[PathBuf]) -> Result<Vec<String>, String> {
    if around.is_empty() {
        return Ok(vec![]);
    }
    // Sirve también para lo que aún no existe.
    let real = crate::mission_guard::real;
    let root = real(root);
    let mut out: Vec<String> = ["bwrap", "--die-with-parent", "--dev-bind", "/", "/"].map(String::from).into();
    let mut around = around.to_vec();
    // La de fuera primero: montarla después taparía lo de dentro.
    around.sort();
    for a in &around {
        if let Some(n) = needed.iter().find(|n| real(n).starts_with(a)) {
            return Err(format!("Tus ajustes de Claude Code (`additionalDirectories`) dejan escribir en {}, que contiene el proyecto y también {}, donde Claude Code necesita escribir. Arusty no puede cerrar una sin la otra", a.display(), n.display()));
        }
        let a = a.to_string_lossy().into_owned();
        out.extend(["--ro-bind".into(), a.clone(), a]);
    }
    let r = root.to_string_lossy().into_owned();
    out.extend(["--bind".into(), r.clone(), r, "--".into()]);
    Ok(out)
}

/// Comprueba con órdenes de verdad que `wrap` cierra: fuera de `root` no se escribe, en `root` sí, y dentro cabe otro `bwrap`, que
/// es el sandbox de Claude Code. E/S: en un hilo.
pub fn wrap_holds(wrap: &[String], root: &Path, around: &[PathBuf]) -> Result<(), String> {
    let Some((program, args)) = wrap.split_first() else { return Ok(()) };
    let run = |argv: &[&str]| {
        let mut c = std::process::Command::new(program);
        c.args(args).args(argv).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        c.status().is_ok_and(|s| s.success())
    };
    // `test -w` pregunta al núcleo sin crear nada.
    let nested = ["bwrap", "--unshare-pid", "--unshare-net", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--", "true"];
    let root = root.to_string_lossy();
    if !run(&nested) || !run(&["test", "-w", &root]) {
        return Err("Tus ajustes de Claude Code (`additionalDirectories`) dejan escribir en una carpeta que contiene el proyecto, y este sistema no deja a Arusty cerrarla".into());
    }
    match around.iter().find(|a| run(&["test", "-w", &a.to_string_lossy()])) {
        Some(a) => Err(format!("Arusty no ha podido cerrar {}, que tus ajustes de Claude Code (`additionalDirectories`) dejan abierta", a.display())),
        None => Ok(()),
    }
}

fn opened(v: &Value, mine: bool, base: &Path) -> Result<Vec<PathBuf>, String> {
    let list = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect() };
    let sandbox = &v["sandbox"];
    // Las de un repositorio las ignora Claude Code cuando `--settings` prohíbe salir del sandbox.
    if mine && !list(&sandbox["excludedCommands"]).is_empty() {
        return Err("saca órdenes del sandbox (`excludedCommands`)".into());
    }
    if mine && !list(&sandbox["network"]["allowUnixSockets"]).is_empty() {
        return Err("abre sockets del equipo al sandbox (`allowUnixSockets`)".into());
    }
    let path = |s: &str, rule: bool| {
        let s = s.trim_end_matches("/**").trim_end_matches("/*");
        match s {
            _ if s == "~" || s.starts_with("~/") => home().join(s.trim_start_matches('~').trim_start_matches('/')),
            _ if s.starts_with("//") => PathBuf::from(&s[1..]),
            // En una regla `Edit(/x)`, `/` es la carpeta de la sesión.
            _ if rule => base.join(s.trim_start_matches('/')),
            _ => base.join(s),
        }
    };
    let mut out: Vec<PathBuf> = [&v["permissions"]["additionalDirectories"], &sandbox["filesystem"]["allowWrite"]].into_iter().flat_map(list).map(|s| path(&s, false)).collect();
    for r in list(&v["permissions"]["allow"]) {
        if let Some(p) = ["Edit(", "Write("].iter().find_map(|t| r.strip_prefix(t)).and_then(|r| r.strip_suffix(')')) {
            if p.trim_end_matches("/**").trim_end_matches("/*").contains('*') {
                return Err(format!("deja escribir en «{p}», y Arusty no sabe hasta dónde llega"));
            }
            out.push(path(p, true));
        }
    }
    Ok(out)
}

/// Lo que hace falta para lanzar el `claude` de una misión.
pub struct Plan<'a> {
    pub exe: &'a Path,
    /// Carpeta de la misión: ahí lee la guardia sus reglas (`mission_guard::Rules`).
    pub store: &'a Path,
    pub root: &'a Path,
    /// Con sandbox. Sin él, solo la guardia, que pregunta por cada orden.
    pub boxed: bool,
    /// Rutas en las que no se escribe (`mission_run::Work::closed`).
    pub closed: &'a [PathBuf],
    /// Variables que `claude` conserva y sus órdenes no ven.
    pub hidden: &'a [String],
    /// Lo que no se lee (`secrets`).
    pub secrets: &'a [PathBuf],
}

/// La configuración que lleva el `claude` de una misión (`--settings`). No toca ningún fichero del usuario.
pub fn settings(p: &Plan) -> String {
    let hook = |what: &str| {
        let args = [p.exe.to_string_lossy().into_owned(), "guardia".into(), what.into(), p.store.to_string_lossy().into_owned()];
        if cfg!(windows) {
            // Forma exec: sin shell que se coma las comillas. Si no arranca, lo nota el saludo (`GREETING`).
            return json!([{"hooks": [{"type": "command", "command": args[0], "args": args[1..], "timeout": 30}]}]);
        }
        // `exit 2` bloquea la herramienta: si la guardia no se puede ejecutar, no pasa nada sin mirar.
        json!([{"hooks": [{"type": "command", "command": format!("{} || exit 2", crate::tasks::shell_line(&args)), "timeout": 30}]}])
    };
    // En una regla de permisos, `//` es la raíz del disco.
    let read = |s: &PathBuf| [format!("Read(/{})", s.display()), format!("Read(/{}/**)", s.display())];
    let mut v = json!({
        "disableAllHooks": false,
        // Las skills de un repositorio pueden llevar órdenes que se ejecutan al cargarlas, fuera del sandbox.
        "disableSkillShellExecution": true,
        "hooks": {"SessionStart": hook("saludo"), "PreToolUse": hook("mision")},
        "permissions": {"deny": p.secrets.iter().flat_map(read).collect::<Vec<_>>()},
    });
    if p.boxed {
        v["sandbox"] = json!({
            "enabled": true,
            "failIfUnavailable": true,
            "allowUnsandboxedCommands": false,
            "enableWeakerNestedSandbox": false,
            "allowNestedUserNamespaces": false,
            "network": {"allowedDomains": [], "deniedDomains": ["*"], "strictAllowlist": true, "allowAllUnixSockets": false},
            "filesystem": {"disabled": false, "allowWrite": [p.root], "denyWrite": p.closed, "denyRead": p.secrets},
            "credentials": {"preset": "standard", "envVars": p.hidden.iter().map(|n| json!({"name": n, "mode": "deny"})).collect::<Vec<_>>()},
        });
    }
    v.to_string()
}

/// Carpetas de compilación: la comprobación escribe en las de verdad para no compilar todo cada vez.
const BUILD: [&str; 3] = ["target", ".gradle", "node_modules/.cache"];

/// La comprobación dentro de `bwrap`: ve el disco sin poder escribir en él, sin red, sin sockets y sin credenciales. En `root`
/// escribe sobre una capa que se tira (`layer`, una carpeta nueva y vacía en el mismo disco): nada de lo que cambie o cree queda en
/// el proyecto, salvo en `BUILD`, que nunca guarda nada de `closed`. Si muere quien la lanza, muere con todo lo suyo.
pub fn check_argv(argv: &[String], dir: &Path, root: &Path, layer: &Path, closed: &[PathBuf], secrets: &[PathBuf], unset: &[String]) -> Vec<String> {
    let mut out: Vec<String> = ["bwrap", "--die-with-parent", "--new-session", "--unshare-pid", "--unshare-net", "--unshare-ipc", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run"].map(String::from).into();
    let mut add = |parts: &[&str]| out.extend(parts.iter().map(|s| s.to_string()));
    let s = |p: &Path| p.to_string_lossy().into_owned();
    // `bwrap` no monta nada sobre un enlace: se tapa a dónde lleva.
    let mut caches: Vec<PathBuf> = CACHES.iter().filter_map(|c| home().join(c).canonicalize().ok()).filter(|c| c.is_dir() && !root.starts_with(c)).collect();
    caches.dedup();
    for c in &caches {
        add(&["--overlay-src", &s(c), "--tmp-overlay", &s(c)]);
    }
    add(&["--overlay-src", &s(root), "--overlay", &s(&layer.join("cambios")), &s(&layer.join("trabajo")), &s(root)]);
    let mut build: Vec<PathBuf> = [root, dir].iter().flat_map(|d| BUILD.map(|b| d.join(b))).collect();
    build.dedup();
    // Un enlace podría llevar fuera. Y si dentro hay algo cerrado (`closed`), lo que se compile también se tira.
    for b in build.iter().filter(|b| !closed.iter().any(|c| c.starts_with(b) || b.starts_with(c)) && b.starts_with(root) && b.is_dir() && b.canonicalize().is_ok_and(|r| root.canonicalize().is_ok_and(|root| r.starts_with(root)))) {
        add(&["--bind", &s(b), &s(b)]);
    }
    // Al final: tapan también lo que haya dentro del proyecto y de las cachés.
    for p in secrets.iter().filter(|p| p.canonicalize().is_ok_and(|r| r == **p)) {
        if p.is_dir() && !root.starts_with(p) {
            add(&["--tmpfs", &s(p)]);
        } else if p.is_file() {
            add(&["--ro-bind", "/dev/null", &s(p)]);
        }
    }
    for v in unset.iter().map(String::as_str).chain(["XDG_RUNTIME_DIR", "WAYLAND_DISPLAY", "DISPLAY"]) {
        add(&["--unsetenv", v]);
    }
    add(&["--setenv", "TMPDIR", "/tmp", "--chdir", &s(dir), "--"]);
    out.extend(argv.iter().cloned());
    out
}

/// `bwrap` no ha llegado a lanzar la orden (no existe, o algo no se puede montar): no es que la comprobación falle. Lo que dijo.
pub fn not_started(code: Option<i32>, tail: &str) -> Option<String> {
    let said = tail.trim();
    let missing = said.strip_prefix("bwrap: execvp ").and_then(|r| r.split_once(": ")).map(|(p, _)| format!("no se encuentra el programa «{p}»"));
    (code == Some(1) && said.lines().count() == 1 && said.starts_with("bwrap: ")).then(|| missing.unwrap_or_else(|| said.to_string()))
}

/// Deja vacía la capa de escritura de la comprobación, o la quita (`again` falso). El núcleo deja dentro una carpeta sin permisos.
pub fn reset_layer(layer: &Path, again: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Ok(inner) = std::fs::read_dir(layer.join("trabajo")) {
        use std::os::unix::fs::PermissionsExt;
        for e in inner.flatten() {
            let _ = std::fs::set_permissions(e.path(), std::fs::Permissions::from_mode(0o700));
        }
    }
    match std::fs::remove_dir_all(layer) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    if again {
        std::fs::create_dir_all(layer.join("cambios"))?;
        std::fs::create_dir_all(layer.join("trabajo"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_ajustes_del_usuario_que_abren_carpetas_se_cierran_o_no_se_empieza() {
        let base = Path::new("/casa/.claude");
        let v = json!({"permissions": {"additionalDirectories": ["/tmp", "~/otro"], "allow": ["Edit(//srv/x/**)", "Bash(ls)", "Read(//etc/**)"]}, "sandbox": {"filesystem": {"allowWrite": ["~/.kube", "./sub"]}}});
        assert_eq!(opened(&v, true, base).unwrap(), [PathBuf::from("/tmp"), home().join("otro"), home().join(".kube"), base.join("./sub"), "/srv/x".into()]);
        assert!(opened(&json!({"sandbox": {"excludedCommands": ["docker *"]}}), true, base).is_err());
        assert!(opened(&json!({"sandbox": {"excludedCommands": ["docker *"]}}), false, base).is_ok(), "las de un repo ya las ignora Claude Code");
        assert!(opened(&json!({"permissions": {"allow": ["Edit(//srv/*/x)"]}}), true, base).is_err());
    }

    #[test]
    fn variables_que_dan_acceso_a_algo() {
        let all = ["PATH", "AWS_PROFILE", "GH_TOKEN", "MI_API_KEY", "SSH_AUTH_SOCK", "HOME", "ANTHROPIC_API_KEY", "LANG", "DB_PASSWORD"].map(String::from);
        let s = secret_vars(all.into_iter());
        assert_eq!(s, ["ANTHROPIC_API_KEY", "AWS_PROFILE", "DB_PASSWORD", "GH_TOKEN", "MI_API_KEY", "SSH_AUTH_SOCK"]);
        assert!(is_claude_var(&s[0]) && !is_claude_var(&s[1]));
    }

    // Sus rutas son de Unix, donde hay sandbox.
    #[cfg(unix)]
    #[test]
    fn la_configuracion_cierra_red_salidas_y_ganchos() {
        let p = Plan { exe: Path::new("/opt/mi arusty/arusty"), store: Path::new("/d/m1"), root: Path::new("/r"), boxed: true, closed: &["/r/.git".into(), "/tmp".into()], hidden: &["ANTHROPIC_API_KEY".into()], secrets: &secrets(&["/otra".into()]) };
        let v: Value = serde_json::from_str(&settings(&p)).unwrap();
        assert_eq!(v["disableAllHooks"], false);
        let s = &v["sandbox"];
        for k in ["enabled", "failIfUnavailable"] {
            assert_eq!(s[k], true, "{k}");
        }
        assert_eq!((&s["allowUnsandboxedCommands"], &s["network"]["strictAllowlist"], &s["network"]["deniedDomains"][0]), (&json!(false), &json!(true), &json!("*")));
        assert_eq!(s["filesystem"]["denyWrite"], json!(["/r/.git", "/tmp"]));
        assert!(s["filesystem"]["denyRead"].as_array().unwrap().contains(&json!(home().join(".ssh"))) && s["filesystem"]["denyRead"].as_array().unwrap().contains(&json!("/otra/.credentials.json")));
        let pre = &v["hooks"]["PreToolUse"][0];
        assert!(pre["matcher"].is_null(), "todas las herramientas");
        #[cfg(unix)]
        assert_eq!(pre["hooks"][0]["command"], "'/opt/mi arusty/arusty' guardia mision /d/m1 || exit 2");
        let v: Value = serde_json::from_str(&settings(&Plan { boxed: false, ..p })).unwrap();
        assert!(v["sandbox"].is_null() && v["hooks"]["PreToolUse"].is_array(), "sin sandbox queda la guardia");
    }

    // Sus rutas son de Unix, donde hay sandbox.
    #[cfg(unix)]
    #[test]
    fn cada_cuenta_usa_su_configuracion() {
        let p = profiles(None);
        assert_eq!((p.dirs.len(), p.names.len()), (1, 1));
        let s = secrets(&["/perfil/2-x".into()]);
        for f in ["/perfil/2-x/.credentials.json".into(), "/perfil/2-x/.claude.json".into(), home().join(".ssh"), swap_dir()] {
            assert!(s.contains(&f), "{}", f.display());
        }
        // Los ajustes de esa carpeta también se leen, y los de la empresa cortan el paso.
        let d = std::env::temp_dir().join(format!("arusty-perfil-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let root = Path::new("/srv/x");
        std::fs::write(d.join("settings.json"), r#"{"permissions":{"additionalDirectories":["/srv/otro"]}}"#).unwrap();
        assert_eq!(openings(root, root, std::slice::from_ref(&d)).unwrap(), Openings { outside: vec!["/srv/otro".into()], around: vec![] });
        std::fs::write(d.join("settings.json"), r#"{"permissions":{"additionalDirectories":["/srv"]}}"#).unwrap();
        assert_eq!(openings(root, root, std::slice::from_ref(&d)).unwrap(), Openings { outside: vec![], around: vec!["/srv".into()] });
        std::fs::write(d.join("settings.json"), r#"{"permissions":{"additionalDirectories":["/srv/x","/srv/x/sub"]}}"#).unwrap();
        assert_eq!(openings(root, root, std::slice::from_ref(&d)).unwrap(), Openings::default(), "el proyecto ya está abierto");
        std::fs::write(d.join("settings.json"), "roto").unwrap();
        assert!(openings(root, root, std::slice::from_ref(&d)).is_err(), "lo que no se entiende no se da por bueno");
        std::fs::remove_file(d.join("settings.json")).unwrap();
        std::fs::write(d.join("remote-settings.json"), r#"{"settings":{"sandbox":{"enabled":false}}}"#).unwrap();
        assert!(openings(root, root, std::slice::from_ref(&d)).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// El proyecto dentro de una carpeta abierta: el proceso entero escribe en él y en nada más de ella, ni en lo que ya hay, ni
    /// creando algo nuevo, ni desde un sandbox de dentro, que es donde van las órdenes de Claude. Se salta si no hay `bwrap`.
    #[cfg(target_os = "linux")]
    #[test]
    fn un_proyecto_dentro_de_una_carpeta_abierta_no_deja_escribir_en_ella() {
        if let Err(e) = available() {
            return eprintln!("sin aislar ({e}): no se prueba");
        }
        let base = std::env::current_exe().unwrap().parent().unwrap().join(format!("abierta-{}", std::process::id()));
        let (open, inner) = (base.join("trabajo"), base.join("trabajo/cliente"));
        let (root, other) = (inner.join("proyecto"), inner.join("otro"));
        for d in [&root, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(other.join("a.txt"), "del usuario\n").unwrap();
        std::os::unix::fs::symlink(&open, base.join("enlace")).unwrap();
        let settings = json!({"permissions": {"additionalDirectories": [base.join("enlace"), inner, other]}}).to_string();
        std::fs::create_dir_all(base.join("perfil")).unwrap();
        std::fs::write(base.join("perfil/settings.json"), settings).unwrap();
        let o = openings(&root, &root, &[base.join("perfil")]).unwrap();
        assert_eq!((&o.outside, &o.around), (&vec![other.clone()], &vec![open.clone(), inner.clone()]));
        let w = wrap(&root, &o.around, &[base.join("perfil")]).unwrap();
        assert_eq!(wrap_holds(&w, &root, &o.around), Ok(()));
        assert!(wrap_holds(&w, &root, std::slice::from_ref(&root)).is_err(), "la comprobación ve lo que sigue abierto");
        let ok = |script: String, nested: bool| {
            let mut c = std::process::Command::new(&w[0]);
            c.args(&w[1..]);
            if nested {
                // Como monta Claude Code sus carpetas con escritura.
                let o = open.to_str().unwrap();
                c.args(["bwrap", "--unshare-pid", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--bind", o, o, "--"]);
            }
            c.args(["bash", "-c", &script]).stderr(std::process::Stdio::null()).status().unwrap().success()
        };
        for nested in [false, true] {
            assert!(ok(format!("echo x > {}/dentro.txt", root.display()), nested), "en el proyecto sí");
            for (what, script) in [
                ("crear al lado", format!("echo x > {}/nuevo.txt", inner.display())),
                ("crear encima", format!("mkdir {}/nueva", open.display())),
                ("cambiar otro proyecto", format!("echo x >> {}/a.txt", other.display())),
                ("borrar otro proyecto", format!("rm -f {}/a.txt", other.display())),
                ("por el enlace", format!("echo x > {}/cliente/nuevo.txt", base.join("enlace").display())),
                ("mover el proyecto", format!("mv {} {}/movido", root.display(), inner.display())),
                ("volver a montar", format!("mount -o remount,rw {}", open.display())),
            ] {
                assert!(!ok(script, nested), "{what} ({nested}): tenía que fallar");
            }
        }
        assert_eq!(std::fs::read_to_string(other.join("a.txt")).unwrap(), "del usuario\n");
        assert_eq!(std::fs::read_dir(&inner).unwrap().count(), 2);
        assert!(wrap(&root, &o.around, &[root.join("../.claude")]).unwrap_err().contains("también"), "sin su configuración, Claude Code no funciona");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Ejecuta de verdad, dentro de la caja, lo que tiene que fallar o no dejar rastro. Se salta si aquí no hay `bwrap`.
    #[cfg(target_os = "linux")]
    #[test]
    fn la_caja_de_la_comprobacion_no_deja_salir_ni_rastro() {
        if let Err(e) = available() {
            return eprintln!("sin aislar ({e}): no se prueba");
        }
        // Fuera de /tmp, que en la caja es otra: en la carpeta de compilación.
        let base = std::env::current_exe().unwrap().parent().unwrap().join(format!("caja-{}", std::process::id()));
        let (root, layer, secret) = (base.join("repo"), base.join("capa"), base.join("claves"));
        for d in [root.join(".git/hooks"), root.join("target"), secret.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(root.join("guion.sh"), "exit 1\n").unwrap();
        std::fs::write(root.join(".credentials.json"), "clave\n").unwrap();
        std::fs::write(secret.join("clave"), "clave\n").unwrap();
        std::fs::write(base.join("fuera.txt"), "fuera\n").unwrap();
        // Un servidor y un socket de fuera: dentro no se tiene que llegar a ninguno.
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let sock = std::env::temp_dir().join(format!("caja-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let _unix = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let mut hidden = secrets(std::slice::from_ref(&root));
        hidden.push(secret.clone());
        let ok = |script: &str| {
            reset_layer(&layer, true).unwrap();
            let argv = check_argv(&["bash".into(), "-c".into(), script.into()], &root, &root, &layer, &[], &hidden, &["GH_TOKEN".into()]);
            std::process::Command::new(&argv[0]).args(&argv[1..]).env("GH_TOKEN", "secreto").output().unwrap().status.success()
        };
        // Escribe donde quiera del proyecto y lo ve, pero al acabar no queda nada: ni lo que Claude Code o git cargarían después.
        assert!(ok("mkdir -p .claude .husky .vscode sub/.claude && for f in .claude/settings.json .mcp.json .envrc .husky/pre-commit .gitmodules .vscode/tasks.json .git/hooks/pre-commit .git/config sub/.claude/settings.json guion.sh; do echo x > $f || exit 1; done; rm -r .git/hooks; grep x guion.sh && echo y > $TMPDIR/y"));
        for f in [".claude", ".mcp.json", ".envrc", ".husky", ".gitmodules", ".vscode", ".git/config", ".git/hooks/pre-commit", "sub"] {
            assert!(!root.join(f).exists(), "queda {f}");
        }
        assert!(root.join(".git/hooks").is_dir());
        assert_eq!(std::fs::read_to_string(root.join("guion.sh")).unwrap(), "exit 1\n");
        assert!(ok("echo x > target/compilado") && root.join("target/compilado").exists(), "lo compilado sí se guarda");
        let port = tcp.local_addr().unwrap().port();
        for (what, script) in [
            ("escribir fuera", "echo x > ../fuera.txt".to_string()),
            ("borrar fuera", "rm -f ../fuera.txt".into()),
            ("escribir en casa", format!("echo x > ~/.arusty-caja-{}", std::process::id())),
            ("leer ~/.ssh", "ls ~/.ssh | grep .".into()),
            ("leer los datos de Arusty", "ls ~/.local/share/arusty | grep .".into()),
            ("leer unas claves", "grep . ../claves/clave".into()),
            ("leer una clave del proyecto", "grep . .credentials.json".into()),
            ("ver un token", "test -n \"$GH_TOKEN\"".into()),
            ("la red del equipo", format!("exec 3<>/dev/tcp/127.0.0.1/{port}")),
            ("la red de fuera", "exec 3<>/dev/tcp/1.1.1.1/443".into()),
            ("el socket", format!("test -S {}", sock.display())),
            ("los sockets de la sesión", "ls /run | grep .".into()),
            ("ver procesos de fuera", format!("kill -0 {}", std::process::id())),
        ] {
            assert!(!ok(&script), "{what}: tenía que fallar");
        }
        assert_eq!(std::fs::read_to_string(base.join("fuera.txt")).unwrap(), "fuera\n");
        reset_layer(&layer, false).unwrap();
        assert!(!layer.exists());
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir_all(&base);
    }
}
