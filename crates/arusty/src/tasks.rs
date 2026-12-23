//! Tareas en worktree: los proyectos de `~/.config/arusty/proyectos/*.toml`, la tarea (`Task`), las órdenes de git de
//! cada acción (funciones puras) y las comprobaciones previas. Sin egui. Lo que ejecuta git o lee ficheros (`list`,
//! `git`, `merge_problems`, `archive_problems`, `write_diff`) se llama desde hilos, nunca desde el hilo principal.

use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Comprobaciones a la vez en todo Arusty si el proyecto no pone `max_compilando`.
pub const DEFAULT_MAX_BUILDING: usize = 2;
/// Prefijo de la rama de cada tarea: `tarea/<nombre>`.
pub const BRANCH_PREFIX: &str = "tarea/";
/// Largo máximo del nombre corto de una tarea, en caracteres.
pub const NAME_MAX: usize = 40;

/// Un proyecto de tareas: un `.toml` de la carpeta `proyectos`.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// Nombre del fichero sin `.toml`: lo que guarda cada tarea para encontrar su proyecto.
    pub stem: String,
    /// Repo principal (ruta absoluta).
    pub repo: PathBuf,
    /// Rama de la que sale cada tarea y en la que se fusiona.
    pub base: String,
    /// Se ejecuta en el worktree nuevo, antes de abrir el chat.
    pub prepare: Option<Vec<String>>,
    /// «Comprobar» ejecuta estas órdenes en orden, en el worktree.
    pub check: Vec<Vec<String>>,
    /// Comprobaciones a la vez en todo Arusty: una de este proyecto solo arranca si hay menos en marcha.
    pub max_building: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProject {
    repo: Option<String>,
    base: Option<String>,
    preparar: Option<Vec<String>>,
    #[serde(default)]
    comprobar: Vec<Vec<String>>,
    max_compilando: Option<i64>,
}

/// `~/` al principio se cambia por la carpeta personal; nada más se expande.
fn expand(s: &str, home: &Path) -> String {
    match s.strip_prefix("~/") {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None => s.to_string(),
    }
}

fn argv_of(v: Vec<String>, what: &str, home: &Path) -> Result<Vec<String>, String> {
    if v.first().is_none_or(String::is_empty) {
        return Err(format!("{what} no puede estar vacío"));
    }
    Ok(v.iter().map(|s| expand(s, home)).collect())
}

/// Lee el `.toml` de un proyecto. `stem`: nombre del fichero sin extensión.
pub fn parse(text: &str, stem: &str, home: &Path) -> Result<Project, String> {
    let raw: RawProject = toml::from_str(text).map_err(|e| e.to_string())?;
    let repo = raw.repo.ok_or("falta `repo`: la ruta del repo principal, por ejemplo \"~/dev/mi-repo\"")?;
    let repo = PathBuf::from(expand(&repo, home));
    if !repo.is_absolute() {
        return Err(format!("`repo` tiene que ser una ruta absoluta o empezar por ~/, no «{}»", repo.display()));
    }
    let base = raw.base.ok_or("falta `base`: la rama de la que salen las tareas, por ejemplo \"main\"")?;
    if base.is_empty() || base.starts_with('-') {
        return Err(format!("`base` no es un nombre de rama válido: «{base}»"));
    }
    let max_building = match raw.max_compilando {
        None => DEFAULT_MAX_BUILDING,
        Some(n) if n >= 1 => n as usize,
        Some(n) => return Err(format!("`max_compilando` es 1 como mínimo, no {n}")),
    };
    let prepare = raw.preparar.map(|v| argv_of(v, "`preparar`", home)).transpose()?;
    let check = raw
        .comprobar
        .into_iter()
        .enumerate()
        .map(|(i, v)| argv_of(v, &format!("la orden {} de `comprobar`", i + 1), home))
        .collect::<Result<_, _>>()?;
    Ok(Project { stem: stem.to_string(), repo, base, prepare, check, max_building })
}

/// Carpeta de proyectos: `$XDG_CONFIG_HOME/arusty/proyectos` (por defecto `~/.config/arusty/proyectos`).
pub fn dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".config"))
        .join("arusty/proyectos")
}

/// Cada `.toml` de `dir`, ordenado por nombre: el proyecto o `(fichero, error)`. E/S: en un hilo.
pub fn list(dir: &Path, home: &Path) -> Vec<Result<Project, (String, String)>> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml")).collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let file = format!("{stem}.toml");
            std::fs::read_to_string(&p)
                .map_err(|e| e.to_string())
                .and_then(|t| parse(&t, &stem, home))
                .map_err(|e| (file, e))
        })
        .collect()
}

/// Una tarea: una rama `tarea/<nombre>` con su worktree en `<repo>/.claude/worktrees/<nombre>`.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    /// `stem` de su proyecto.
    pub project: String,
    /// Nombre del grupo de la barra lateral (`stats::resolve_project` del repo): la cabecera bajo la que sale.
    pub group: String,
    pub name: String,
    pub repo: PathBuf,
    pub base: String,
    /// Sesión de Claude del chat de la tarea, cuando ya se abrió.
    pub session: Option<String>,
    /// Cuenta de `cswap` con la que se abrió el chat.
    pub account: Option<u32>,
    /// Segundos desde 1970 al crearla.
    pub created: i64,
    /// Ya se fusionó en `base`.
    pub merged: bool,
}

impl Task {
    /// `<proyecto>/<nombre>`: único en Arusty.
    pub fn key(&self) -> String {
        format!("{}/{}", self.project, self.name)
    }

    pub fn branch(&self) -> String {
        format!("{BRANCH_PREFIX}{}", self.name)
    }

    pub fn worktree(&self) -> PathBuf {
        worktree_dir(&self.repo, &self.name)
    }
}

/// Carpeta del worktree de la tarea `name`, donde la pone Claude Code: `<repo>/.claude/worktrees/<name>`.
pub fn worktree_dir(repo: &Path, name: &str) -> PathBuf {
    repo.join(".claude/worktrees").join(name)
}

/// Un nombre corto vale para rama y carpeta: `[a-z0-9_-]`, sin `-` delante, hasta `NAME_MAX` caracteres.
pub fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("escribe un nombre corto".into());
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("el nombre tiene más de {NAME_MAX} caracteres"));
    }
    if name.starts_with('-') {
        return Err("el nombre no puede empezar por -".into());
    }
    if !name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_')) {
        return Err("el nombre solo admite minúsculas sin tilde, cifras, - y _".into());
    }
    Ok(())
}

/// Una orden de una acción: su argv, que se ejecuta tal cual (sin shell), y su carpeta.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub argv: Vec<String>,
    pub dir: PathBuf,
}

fn git_step(dir: &Path, args: &[&str]) -> Step {
    let mut argv = vec!["git".to_string(), "-C".into(), dir.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|a| a.to_string()));
    Step { argv, dir: dir.to_path_buf() }
}

/// Crear: `git worktree add -b tarea/<nombre> <worktree> <base>` en el repo y, si hay, `preparar` en el worktree.
pub fn create_steps(p: &Project, t: &Task) -> Vec<Step> {
    let wt = t.worktree().to_string_lossy().into_owned();
    let mut steps = vec![git_step(&t.repo, &["worktree", "add", "-b", &t.branch(), &wt, &t.base])];
    if let Some(argv) = &p.prepare {
        steps.push(Step { argv: argv.clone(), dir: t.worktree() });
    }
    steps
}

/// Comprobar: cada orden de `comprobar` en el worktree, con `nice` en Unix (Windows no lo tiene).
pub fn check_steps(p: &Project, t: &Task) -> Vec<Step> {
    p.check
        .iter()
        .map(|argv| Step { argv: if cfg!(unix) { std::iter::once("nice".to_string()).chain(argv.iter().cloned()).collect() } else { argv.clone() }, dir: t.worktree() })
        .collect()
}

/// Fusionar: `git merge --ff-only tarea/<nombre>` en el repo principal, que tiene `base` sacada.
pub fn merge_steps(t: &Task) -> Vec<Step> {
    vec![git_step(&t.repo, &["merge", "--ff-only", &t.branch()])]
}

/// Archivar: `git worktree remove` y `git branch -d`. `force` («borrar igualmente») pasa a `--force` y `-D`.
/// Si la carpeta del worktree ya no existe, `git worktree prune` en vez de `remove`.
pub fn archive_steps(t: &Task, force: bool, worktree_exists: bool) -> Vec<Step> {
    let wt = t.worktree().to_string_lossy().into_owned();
    let remove = match (worktree_exists, force) {
        (false, _) => git_step(&t.repo, &["worktree", "prune"]),
        (true, false) => git_step(&t.repo, &["worktree", "remove", &wt]),
        (true, true) => git_step(&t.repo, &["worktree", "remove", "--force", &wt]),
    };
    let branch = git_step(&t.repo, &["branch", if force { "-D" } else { "-d" }, &t.branch()]);
    vec![remove, branch]
}

/// «Ver diff»: los commits de la tarea (`base...tarea/<nombre>`), lo no commiteado (`diff HEAD`) y los ficheros nuevos
/// sin añadir. Solo leen.
pub fn diff_steps(t: &Task) -> [Step; 3] {
    let wt = t.worktree();
    [
        git_step(&wt, &["diff", &format!("{}...{}", t.base, t.branch())]),
        git_step(&wt, &["diff", "HEAD"]),
        git_step(&wt, &["ls-files", "--others", "--exclude-standard"]),
    ]
}

/// Una orden como se escribiría en la shell: cada elemento con algo raro, entre comillas simples.
pub fn shell_line(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            let plain = !a.is_empty() && a.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=:@+,%~".contains(&b));
            if plain { a.clone() } else { format!("'{}'", a.replace('\'', "'\\''")) }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Por qué no se puede fusionar, con lo que dicen `git status --porcelain` del worktree, la rama sacada en el repo
/// principal (`head`), su `status --porcelain --untracked-files=no` y los commits de la tarea que no están en `base`.
/// Vacío: se puede.
pub fn merge_verdict(worktree_status: &str, head: &str, base: &str, base_status: &str, ahead: usize) -> Vec<String> {
    let mut out = vec![];
    let dirty = worktree_status.lines().filter(|l| !l.trim().is_empty()).count();
    if dirty > 0 {
        out.push(format!("La tarea tiene cambios sin commit ({dirty} {}): haz commit antes.", plural(dirty, "fichero", "ficheros")));
    }
    if head != base {
        out.push(format!("El repo principal está en «{head}», no en «{base}»."));
    } else if !base_status.trim().is_empty() {
        out.push(format!("El repo principal tiene cambios sin commit en «{base}»."));
    }
    if ahead == 0 {
        out.push("La rama de la tarea no tiene commits nuevos: no hay nada que fusionar.".into());
    }
    out
}

/// Lo que se pierde al archivar: los cambios sin commit del worktree (`None`: ya no existe) y los commits de la tarea
/// que no están en `base`. Vacío: se puede archivar sin perder nada.
pub fn archive_verdict(worktree_status: Option<&str>, unmerged: usize) -> Vec<String> {
    let mut out = vec![];
    let dirty = worktree_status.map_or(0, |s| s.lines().filter(|l| !l.trim().is_empty()).count());
    if dirty > 0 {
        out.push(format!("La tarea tiene cambios sin commit ({dirty} {}).", plural(dirty, "fichero", "ficheros")));
    }
    if unmerged > 0 {
        out.push(format!("La rama tiene {unmerged} {} sin fusionar en la base.", plural(unmerged, "commit", "commits")));
    }
    out
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// Cuáles de la cola arrancan ya, en orden: la de índice `i` arranca si hay menos de `limits[i]` en marcha (`running`
/// más las que arrancan antes que ella). `limits`: el `max_compilando` del proyecto de cada una.
pub fn admit(limits: &[usize], mut running: usize) -> Vec<usize> {
    let mut out = vec![];
    for (i, &limit) in limits.iter().enumerate() {
        if running < limit {
            out.push(i);
            running += 1;
        }
    }
    out
}

/// `git` para leer un repositorio que puede venir de otro (un clon) sin que nadie lo pida: su `.git/config` no puede
/// lanzar programas (`core.fsmonitor`, los ganchos, `gpg.program` al comprobar firmas, un diff externo o un `textconv`)
/// ni traer de la red los objetos que falten.
pub fn git_read(dir: &Path, args: &[&str]) -> Result<String, String> {
    let (sub, rest) = args.split_first().map_or((&[][..], args), |(s, r)| (std::slice::from_ref(s), r));
    let plain: &[&str] = if matches!(sub, ["diff" | "show" | "log"]) { &["--no-ext-diff", "--no-textconv"] } else { &[] };
    run_git(dir, &[&SAFE, sub, plain, rest].concat(), &SAFE_ENV)
}

/// `git -C dir args…`: su salida sin el salto final o, si falla, su stderr. E/S: en un hilo.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git(dir, args, &[])
}

fn run_git(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("git");
    // Sin ventana de consola en Windows (Arusty usa el subsistema «windows»).
    crate::plataforma::no_window(&mut cmd);
    let out = cmd
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("no se pudo lanzar git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Lo que puede tardar una orden de `git_bytes` y lo que puede escribir.
const GIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(15);
const GIT_OUT: u64 = 256 << 20;

/// Como `git_read`, con la salida tal cual (una ruta puede no ser UTF-8) y, con `input`, esa entrada. Además, un repo sin
/// carpeta de trabajo escondido dentro de otro no cuenta como repo: su configuración sería otra. Pasado `GIT_LIMIT`, se mata a
/// git y es un error. E/S: en un hilo.
pub fn git_bytes(dir: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(dir).args(SAFE).args(["-c", "safe.bareRepository=explicit", "-c", "submodule.recurse=false"]).args(args).envs(SAFE_ENV);
    run_within(cmd, input, GIT_LIMIT).map_err(|e| format!("git {}: {e}", args.join(" ")))
}

fn run_within(mut cmd: std::process::Command, input: Option<Vec<u8>>, limit: std::time::Duration) -> Result<Vec<u8>, String> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    crate::plataforma::no_window(&mut cmd);
    let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
    let mut child = cmd.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    // Cada extremo en su hilo: con mucha entrada, llenaría su salida antes de leerla entera. Acaban al morir el proceso.
    if let (Some(mut stdin), Some(text)) = (child.stdin.take(), input) {
        std::thread::spawn(move || stdin.write_all(&text));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut all = vec![];
            let read = out.take(GIT_OUT).read_to_end(&mut all);
            let _ = tx.send(read.map(|_| all));
        });
    }
    let out = rx.recv_timeout(limit);
    if !matches!(&out, Ok(Ok(all)) if (all.len() as u64) < GIT_OUT) {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    match out {
        Ok(Ok(all)) if status.success() => Ok(all),
        _ => Err(status.to_string()),
    }
}

/// Opciones de `git_read`.
const SAFE: [&str; 6] = ["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "log.showSignature=false"];
const SAFE_ENV: [(&str, &str); 3] = [("GIT_NO_LAZY_FETCH", "1"), ("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")];

/// El contenido en el último commit de cada fichero de `names` (rutas desde la raíz, con `/`): vacío si no estaba, `None` si
/// ocupa más de `max` o si git falla. `cat-file` no aplica los filtros de la configuración del repo. E/S: en un hilo.
pub fn git_blobs(root: &Path, names: &[String], max: usize) -> Vec<Option<Vec<u8>>> {
    read_blobs(root, names, max).unwrap_or_else(|| vec![None; names.len()])
}

fn read_blobs(root: &Path, names: &[String], max: usize) -> Option<Vec<Option<Vec<u8>>>> {
    use std::io::{BufRead, Read, Write};
    let mut cmd = std::process::Command::new("git");
    crate::plataforma::no_window(&mut cmd);
    let mut child = cmd
        .arg("-C")
        .arg(root)
        .args(["cat-file", "--batch"])
        .envs(SAFE_ENV)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let (mut stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
    // Un nombre con un salto de línea serían dos peticiones: se pide uno que no existe.
    let ask: String = names.iter().map(|n| format!("HEAD:{}\n", if n.contains('\n') { "" } else { n })).collect();
    // En otro hilo: con muchos nombres, git llena su salida antes de leerlos todos.
    let writer = std::thread::spawn(move || stdin.write_all(ask.as_bytes()));
    let mut out = std::io::BufReader::new(stdout);
    let mut blobs = vec![];
    for _ in names {
        let mut head = String::new();
        if out.read_line(&mut head).ok()? == 0 {
            break;
        }
        // `<id> blob <tamaño>` y el contenido con un salto detrás, o `<nombre> missing`.
        let Some(size) = head.trim_end().rsplit_once(" blob ").and_then(|(_, n)| n.parse::<u64>().ok()) else {
            // Una carpeta o un submódulo también traen contenido: no hay nada que comparar.
            if let Some(n) = head.trim_end().rsplit(' ').next().and_then(|n| n.parse::<u64>().ok()) {
                std::io::copy(&mut (&mut out).take(n + 1), &mut std::io::sink()).ok()?;
                blobs.push(None);
            } else {
                blobs.push(Some(vec![]));
            }
            continue;
        };
        let mut body = vec![];
        if size <= max as u64 {
            (&mut out).take(size).read_to_end(&mut body).ok()?;
            std::io::copy(&mut (&mut out).take(1), &mut std::io::sink()).ok()?;
            blobs.push(Some(body));
        } else {
            std::io::copy(&mut (&mut out).take(size + 1), &mut std::io::sink()).ok()?;
            blobs.push(None);
        }
    }
    let _ = (writer.join(), child.wait());
    blobs.resize(names.len(), None);
    Some(blobs)
}

/// Commits de `tarea/<nombre>` que no están en `base`; 0 si la rama ya no existe.
fn ahead(t: &Task) -> Result<usize, String> {
    if git(&t.repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", t.branch())]).is_err() {
        return Ok(0);
    }
    let n = git(&t.repo, &["rev-list", "--count", &format!("{}..{}", t.base, t.branch())])?;
    n.trim().parse().map_err(|_| format!("git rev-list dio «{n}»"))
}

/// `merge_verdict` con lo que dice git. E/S: en un hilo.
pub fn merge_problems(t: &Task) -> Result<Vec<String>, String> {
    let wt = git(&t.worktree(), &["status", "--porcelain"])?;
    let head = git(&t.repo, &["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_else(|_| "HEAD separado".into());
    let base_status = git(&t.repo, &["status", "--porcelain", "--untracked-files=no"])?;
    Ok(merge_verdict(&wt, &head, &t.base, &base_status, ahead(t)?))
}

/// `archive_verdict` con lo que dice git, y si existe la carpeta del worktree. E/S: en un hilo.
pub fn archive_problems(t: &Task) -> Result<(Vec<String>, bool), String> {
    let exists = t.worktree().is_dir();
    let wt = if exists { Some(git(&t.worktree(), &["status", "--porcelain"])?) } else { None };
    Ok((archive_verdict(wt.as_deref(), ahead(t)?), exists))
}

/// Carpeta de los diffs de «Ver diff»: `$XDG_CACHE_HOME/arusty/tareas`.
pub fn diff_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".cache"))
        .join("arusty/tareas")
}

/// Escribe en `dir/<proyecto>-<nombre>.diff` los commits de la tarea, lo no commiteado y los ficheros nuevos, y
/// devuelve la ruta. E/S: en un hilo.
pub fn write_diff(t: &Task, dir: &Path) -> Result<PathBuf, String> {
    let [committed, uncommitted, untracked] = diff_steps(t).map(|s| git(&s.dir, &s.argv[3..].iter().map(String::as_str).collect::<Vec<_>>()));
    let mut text = format!("# Tarea {}: commits de {} desde {}\n", t.name, t.branch(), t.base);
    let committed = committed?;
    text.push_str(if committed.is_empty() { "# (ninguno)\n" } else { "" });
    text.push_str(&committed);
    text.push_str("\n\n# Cambios sin commit en el worktree (git diff HEAD)\n");
    let uncommitted = uncommitted?;
    text.push_str(if uncommitted.is_empty() { "# (ninguno)\n" } else { "" });
    text.push_str(&uncommitted);
    let untracked = untracked?;
    if !untracked.is_empty() {
        text.push_str("\n\n# Ficheros nuevos sin añadir\n");
        for f in untracked.lines() {
            text.push_str(&format!("# {f}\n"));
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("no se pudo crear {}: {e}", dir.display()))?;
    let path = dir.join(format!("{}-{}.diff", t.project, t.name));
    std::fs::write(&path, text).map_err(|e| format!("no se pudo escribir {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn home() -> PathBuf {
        PathBuf::from("/home/u")
    }

    #[cfg(unix)]
    fn err(text: &str) -> String {
        parse(text, "p", &home()).unwrap_err()
    }

    fn task(repo: &Path) -> Task {
        Task {
            project: "p".into(),
            group: "repo".into(),
            name: "login".into(),
            repo: repo.to_path_buf(),
            base: "main".into(),
            session: None,
            account: None,
            created: 0,
            merged: false,
        }
    }

    fn project(repo: &Path) -> Project {
        Project {
            stem: "p".into(),
            repo: repo.to_path_buf(),
            base: "main".into(),
            prepare: Some(vec!["sh".into(), "-c".into(), "echo listo > preparado.txt".into()]),
            check: vec![vec!["sh".into(), "-c".into(), "test -f preparado.txt".into()], vec!["true".into()]],
            max_building: 2,
        }
    }

    /// Un repo clonado de otro puede traer en `.git/config` programas que git lanza al leerlo.
    #[cfg(unix)]
    #[test]
    fn leer_un_repo_ajeno_no_ejecuta_su_configuracion() {
        let dir = std::env::temp_dir().join(format!("arusty-git-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("ejecutado");
        let run = |args: &[&str]| git(&dir, args).unwrap();
        run(&["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["-c", "user.name=a", "-c", "user.email=a@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", "uno"]);
        std::fs::write(dir.join("a.txt"), "dos\n").unwrap();
        for key in ["core.fsmonitor", "diff.external"] {
            run(&["config", key, &format!("touch {}; false", mark.display())]);
        }
        assert!(git_read(&dir, &["status", "--porcelain"]).unwrap().contains("a.txt"));
        assert!(git_read(&dir, &["diff", "HEAD", "--", "a.txt"]).unwrap().contains("+dos"));
        assert!(!mark.exists(), "la configuración del repo se ejecutó");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn una_orden_que_no_acaba_se_mata() {
        let sh = |c: &str| {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", c]);
            cmd
        };
        let start = std::time::Instant::now();
        assert!(run_within(sh("exec sleep 30"), Some(vec![b'x'; 1 << 20]), std::time::Duration::from_millis(50)).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(run_within(sh("cat"), Some(vec![b'x'; 1 << 20]), GIT_LIMIT).unwrap().len(), 1 << 20, "más de lo que cabe en una tubería");
    }

    #[cfg(unix)]
    #[test]
    fn proyecto_completo_con_valores_por_defecto() {
        let p = parse("repo = \"~/dev/web\"\nbase = \"main\"\ncomprobar = [[\"cargo\", \"test\"]]", "web", &home()).unwrap();
        assert_eq!(p.repo, PathBuf::from("/home/u/dev/web"));
        assert_eq!((p.base.as_str(), p.max_building, p.prepare.clone()), ("main", DEFAULT_MAX_BUILDING, None));
        assert_eq!(p.check, vec![vec!["cargo".to_string(), "test".into()]]);
        let p = parse("repo = \"/r\"\nbase = \"dev\"\npreparar = [\"npm\", \"ci\"]\nmax_compilando = 1", "x", &home()).unwrap();
        assert_eq!((p.max_building, p.prepare), (1, Some(vec!["npm".to_string(), "ci".into()])));
        assert!(p.check.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn errores_claros_del_proyecto() {
        assert!(err("base = \"main\"").contains("falta `repo`"));
        assert!(err("repo = \"/r\"").contains("falta `base`"));
        assert!(err("repo = \"rel/r\"\nbase = \"main\"").contains("ruta absoluta"));
        assert!(err("repo = \"/r\"\nbase = \"main\"\nmax_compilando = 0").contains("1 como mínimo"));
        assert!(err("repo = \"/r\"\nbase = \"main\"\ncomprobar = [[]]").contains("la orden 1 de `comprobar`"));
        assert!(err("repo = \"/r\"\nbase = \"main\"\npreparar = []").contains("`preparar` no puede estar vacío"));
        assert!(err("repo = \"/r\"\nbase = \"main\"\ncomprovar = []").contains("comprovar"), "clave desconocida, con su nombre");
        assert!(err("repo = \"/r\"\nbase = \"-x\"").contains("rama"));
    }

    #[test]
    fn nombres_cortos() {
        assert!(valid_name("arreglar-login_2").is_ok());
        for bad in ["", "-x", "Mayus", "con espacio", "tilde-á", "a/b", &"x".repeat(NAME_MAX + 1)] {
            assert!(valid_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ordenes_exactas_de_cada_accion() {
        let (r, t) = (Path::new("/r"), task(Path::new("/r")));
        let lines = |s: Vec<Step>| s.iter().map(|s| shell_line(&s.argv)).collect::<Vec<_>>();
        // Las rutas se citan con `shell_line`: en Windows llevan `\` y salen entre comillas.
        let q = |p: &Path| shell_line(&[p.to_string_lossy().into_owned()]);
        let (repo, wt) = (q(r), q(&t.worktree()));
        assert_eq!(t.worktree(), r.join(".claude/worktrees").join("login"));
        assert_eq!(
            lines(create_steps(&project(r), &t)),
            [format!("git -C {repo} worktree add -b tarea/login {wt} main"), "sh -c 'echo listo > preparado.txt'".to_string()]
        );
        assert_eq!(create_steps(&project(r), &t)[1].dir, t.worktree(), "preparar va en el worktree");
        let nice = if cfg!(unix) { "nice " } else { "" };
        assert_eq!(lines(check_steps(&project(r), &t)), [format!("{nice}sh -c 'test -f preparado.txt'"), format!("{nice}true")]);
        assert_eq!(lines(merge_steps(&t)), [format!("git -C {repo} merge --ff-only tarea/login")]);
        assert_eq!(
            lines(archive_steps(&t, false, true)),
            [format!("git -C {repo} worktree remove {wt}"), format!("git -C {repo} branch -d tarea/login")]
        );
        assert_eq!(
            lines(archive_steps(&t, true, true)),
            [format!("git -C {repo} worktree remove --force {wt}"), format!("git -C {repo} branch -D tarea/login")]
        );
        assert_eq!(lines(archive_steps(&t, false, false))[0], format!("git -C {repo} worktree prune"));
        assert_eq!(shell_line(&diff_steps(&t)[0].argv), format!("git -C {wt} diff main...tarea/login"));
        assert_eq!(shell_line(&["echo".into(), "it's".into(), String::new()]), r"echo 'it'\''s' ''");
    }

    #[test]
    fn cuando_se_niega_a_fusionar() {
        assert!(merge_verdict("", "main", "main", "", 2).is_empty());
        let v = merge_verdict(" M a.rs\n?? b.rs\n", "main", "main", "", 2);
        assert_eq!(v, ["La tarea tiene cambios sin commit (2 ficheros): haz commit antes."]);
        assert_eq!(merge_verdict("", "otra", "main", "", 1), ["El repo principal está en «otra», no en «main»."]);
        assert_eq!(merge_verdict("", "main", "main", " M x\n", 1), ["El repo principal tiene cambios sin commit en «main»."]);
        assert!(merge_verdict("", "main", "main", "", 0)[0].contains("nada que fusionar"));
    }

    #[test]
    fn lo_que_se_pierde_al_archivar() {
        assert!(archive_verdict(Some(""), 0).is_empty());
        assert!(archive_verdict(None, 0).is_empty(), "sin worktree no hay cambios sin commit");
        assert_eq!(archive_verdict(Some("?? x\n"), 3), ["La tarea tiene cambios sin commit (1 fichero).", "La rama tiene 3 commits sin fusionar en la base."]);
    }

    #[test]
    fn cola_de_comprobaciones_con_su_limite() {
        assert_eq!(admit(&[2, 2, 2], 0), [0, 1]);
        assert_eq!(admit(&[2, 2], 2), Vec::<usize>::new());
        // Una de un proyecto con más margen pasa delante de otra que ya no cabe en el suyo.
        assert_eq!(admit(&[1, 3], 1), [1]);
    }

    /// Repo de prueba en `/tmp/claude-1000/tareas-prueba/<nombre>-<pid>` (en Windows, en la carpeta temporal), con un
    /// commit en `main`.
    fn test_repo(name: &str) -> PathBuf {
        let base = if cfg!(unix) { PathBuf::from("/tmp/claude-1000/tareas-prueba") } else { std::env::temp_dir().join("arusty-tareas-prueba") };
        let repo = base.join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        run(&repo, &["git", "init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "uno\n").unwrap();
        commit(&repo, "inicio");
        repo
    }

    fn run(dir: &Path, argv: &[&str]) {
        let s = std::process::Command::new(argv[0]).args(&argv[1..]).current_dir(dir).status().unwrap();
        assert!(s.success(), "{argv:?}");
    }

    fn commit(dir: &Path, msg: &str) {
        run(dir, &["git", "add", "-A"]);
        // Sin los hooks globales del usuario; en Windows no hay `/dev/null` y un repo recién creado no trae hooks.
        let hooks = if cfg!(unix) { ["-c", "core.hooksPath=/dev/null"] } else { ["-c", "advice.detachedHead=false"] };
        run(dir, &["git", "-c", "user.name=p", "-c", "user.email=p@p", hooks[0], hooks[1], "commit", "-qm", msg]);
    }

    /// Ejecuta los pasos como `task_view::Job`: con `bang::spawn_argv`, en orden, parando en el primero que falla.
    fn run_steps(steps: &[Step]) -> Result<(), String> {
        for s in steps {
            let r = crate::bang::spawn_argv(&s.argv, &s.dir, || {}).map_err(|e| e.to_string())?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !r.done() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let st = r.state.lock().unwrap();
            if st.code != Some(0) {
                return Err(format!("{}: {}{}", shell_line(&s.argv), st.out, st.err));
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn crear_comprobar_diff_fusionar_y_archivar_en_un_repo_de_prueba() {
        let repo = test_repo("flujo");
        let (p, t) = (project(&repo), task(&repo));
        run_steps(&create_steps(&p, &t)).unwrap();
        assert!(t.worktree().join("preparado.txt").is_file(), "preparar corre en el worktree");
        assert_eq!(stats::resolve_project(&t.worktree().to_string_lossy()), stats::resolve_project(&repo.to_string_lossy()), "el worktree cae en el grupo del repo");
        run_steps(&check_steps(&p, &t)).unwrap();
        // El agente cambia un fichero y hace commit; deja otro sin commit.
        std::fs::write(t.worktree().join("a.txt"), "uno\ndos\n").unwrap();
        std::fs::remove_file(t.worktree().join("preparado.txt")).unwrap();
        commit(&t.worktree(), "dos");
        std::fs::write(t.worktree().join("nuevo.txt"), "x\n").unwrap();
        let diff = std::fs::read_to_string(write_diff(&t, &repo.join("diffs")).unwrap()).unwrap();
        assert!(diff.contains("+dos") && diff.contains("# nuevo.txt"), "{diff}");
        assert!(run_steps(&check_steps(&p, &t)).is_err(), "falta preparado.txt: la comprobación falla");
        // Con cambios sin commit, ni fusionar ni archivar sin forzar.
        assert!(merge_problems(&t).unwrap()[0].contains("sin commit"));
        let (problems, exists) = archive_problems(&t).unwrap();
        assert!(exists && problems.len() == 2, "{problems:?}");
        std::fs::remove_file(t.worktree().join("nuevo.txt")).unwrap();
        assert_eq!(merge_problems(&t).unwrap(), Vec::<String>::new());
        run_steps(&merge_steps(&t)).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "uno\ndos\n", "fusión sin merge en main");
        assert_eq!(archive_problems(&t).unwrap(), (vec![], true));
        run_steps(&archive_steps(&t, false, true)).unwrap();
        assert!(!t.worktree().exists());
        assert!(git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/tarea/login"]).is_err(), "rama borrada");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[cfg(unix)]
    #[test]
    fn fusionar_se_niega_si_la_base_avanzo_o_esta_sucia_y_archivar_a_la_fuerza() {
        let repo = test_repo("forzar");
        let (p, t) = (project(&repo), task(&repo));
        run_steps(&create_steps(&p, &t)).unwrap();
        std::fs::write(t.worktree().join("b.txt"), "b\n").unwrap();
        commit(&t.worktree(), "b");
        // La base sucia: se niega.
        std::fs::write(repo.join("a.txt"), "cambio\n").unwrap();
        assert!(merge_problems(&t).unwrap()[0].contains("repo principal tiene cambios"));
        run(&repo, &["git", "checkout", "-q", "a.txt"]);
        // La base avanzó: `--ff-only` falla y no hace merge.
        std::fs::write(repo.join("c.txt"), "c\n").unwrap();
        commit(&repo, "c");
        assert!(merge_problems(&t).unwrap().is_empty());
        assert!(run_steps(&merge_steps(&t)).is_err(), "sin avance rápido no se fusiona");
        assert!(!repo.join("b.txt").exists());
        // Archivar pierde el commit «b»: sin forzar se niega; con «borrar igualmente», `--force` y `-D`.
        assert_eq!(archive_problems(&t).unwrap().0, ["La rama tiene 1 commit sin fusionar en la base."]);
        assert!(run_steps(&archive_steps(&t, false, true)).is_err(), "branch -d se niega");
        run_steps(&archive_steps(&t, true, t.worktree().is_dir())).unwrap();
        assert!(git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/tarea/login"]).is_err());
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Crear y archivar una tarea con el `git` de Windows. Sin `git` (Wine) no se prueba, salvo en el CI de GitHub
    /// (`GITHUB_ACTIONS`), donde falla.
    #[cfg(windows)]
    #[test]
    fn crear_y_archivar_una_tarea_en_windows() {
        if crate::plataforma::find_program("git").is_none() {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "el CI de Windows no encuentra git");
            eprintln!("sin git: no se prueba");
            return;
        }
        let repo = test_repo("windows");
        let (p, t) = (Project { prepare: None, check: vec![], ..project(&repo) }, task(&repo));
        let branch_exists = || git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/tarea/login"]).is_ok();
        assert!(!branch_exists());
        run_steps(&create_steps(&p, &t)).unwrap();
        assert!(branch_exists(), "la rama tarea/login existe");
        assert!(t.worktree().join("a.txt").is_file(), "el worktree trae los ficheros de main");
        assert_eq!(archive_problems(&t).unwrap(), (vec![], true));
        run_steps(&archive_steps(&t, false, true)).unwrap();
        assert!(!t.worktree().exists());
        assert!(!branch_exists(), "la rama se borró");
        let _ = std::fs::remove_dir_all(&repo);
    }
}
