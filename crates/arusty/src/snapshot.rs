//! Punto de vuelta de una misión: cómo estaban los ficheros de un repo en un momento (`take`) y cómo devolver los que cambió
//! la misión (`plan`, `undo`) sin perder nada del usuario. Hace E/S y lanza git: siempre en un hilo.
//!
//! No toca el índice, las ramas ni los objetos del repo: el contenido va a una carpeta de Arusty (`GIT_OBJECT_DIRECTORY`), con
//! los objetos del repo solo para leer. `hash-object --no-filters` guarda los bytes tal cual, así que no se ejecuta ningún
//! filtro ni gancho del repo. Los ficheros que git ignora no se guardan, y «Deshacer» no los toca.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Un fichero más grande no se guarda: «Deshacer» lo deja como esté y lo dice.
const MAX_FILE: u64 = 50 << 20;

/// Cómo estaba un fichero.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    /// Id de git de su contenido; en un enlace, a dónde apunta; en uno sin guardar, algo que cambia si cambia el fichero.
    pub id: String,
    /// Tamaño y fecha: si no cambian, no se vuelve a leer.
    stamp: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    File,
    /// Con permiso de ejecución.
    Exec,
    Link,
    /// Demasiado grande o sin permiso de lectura: se sabe si cambia, pero no se puede devolver.
    Unsaved,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Kind::File => "f",
            Kind::Exec => "x",
            Kind::Link => "l",
            Kind::Unsaved => "-",
        }
    }
}

/// Los ficheros de un repo por su ruta desde la raíz.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manifest(pub BTreeMap<String, Entry>);

impl Manifest {
    #[cfg(test)]
    fn same(&self, other: &Manifest) -> bool {
        self.changed(other).is_empty()
    }

    /// Rutas que no están igual en los dos.
    pub fn changed(&self, other: &Manifest) -> Vec<String> {
        let mut out: Vec<String> = self.0.iter().filter(|(p, e)| !same(Some(e), other.0.get(*p))).map(|(p, _)| p.clone()).collect();
        out.extend(other.0.keys().filter(|p| !self.0.contains_key(*p)).cloned());
        out.sort();
        out
    }

    fn encode(&self) -> String {
        self.0.iter().map(|(p, e)| [e.kind.key(), &e.id, &e.stamp, p].join("\0") + "\0\n").collect()
    }

    fn decode(text: &str) -> Manifest {
        let line = |l: &str| {
            let mut f = l.split('\0');
            let kind = match f.next()? {
                "f" => Kind::File,
                "x" => Kind::Exec,
                "l" => Kind::Link,
                "-" => Kind::Unsaved,
                _ => return None,
            };
            let (id, stamp, path) = (f.next()?.to_string(), f.next()?.to_string(), f.next()?.to_string());
            Some((path, Entry { kind, id, stamp }))
        };
        Manifest(text.split("\0\n").filter_map(line).collect())
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.encode())
    }

    pub fn load(path: &Path) -> Option<Manifest> {
        std::fs::read_to_string(path).ok().map(|t| Manifest::decode(&t))
    }
}

fn same(a: Option<&Entry>, b: Option<&Entry>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.kind == b.kind && a.id == b.id,
        (None, None) => true,
        _ => false,
    }
}

/// `git` sin nada de la configuración del repo que ejecute programas, con los objetos nuevos en `objects`.
fn git(root: &Path, objects: &Path, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>, String> {
    let repo_objects = crate::tasks::git_read(root, &["rev-parse", "--path-format=absolute", "--git-path", "objects"])?;
    let mut cmd = Command::new("git");
    crate::plataforma::no_window(&mut cmd);
    let mut child = cmd
        .arg("-C")
        .arg(root)
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .envs([("GIT_NO_LAZY_FETCH", "1"), ("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")])
        .env("GIT_OBJECT_DIRECTORY", objects)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", repo_objects)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("no se pudo lanzar git: {e}"))?;
    let (mut pipe, data) = (child.stdin.take().ok_or("git sin entrada")?, stdin.to_vec());
    // En otro hilo: con muchas rutas, git llena su salida antes de leerlas todas.
    let writer = std::thread::spawn(move || pipe.write_all(&data));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = writer.join();
    if out.status.success() { Ok(out.stdout) } else { Err(format!("git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim())) }
}

/// La raíz del repo de `dir`. `None` fuera de un repo.
pub fn root_of(dir: &Path) -> Option<PathBuf> {
    crate::tasks::git_read(dir, &["rev-parse", "--show-toplevel"]).ok().filter(|r| !r.is_empty()).map(PathBuf::from)
}

/// La rama sacada (vacía si no hay) y el commit de `root` (vacío en un repo sin commits).
pub fn head_of(root: &Path) -> (String, String) {
    let ask = |args: &[&str]| crate::tasks::git_read(root, args).unwrap_or_default();
    (ask(&["symbolic-ref", "--short", "-q", "HEAD"]), ask(&["rev-parse", "--verify", "-q", "HEAD"]))
}

/// Ruta para `hash-object --stdin-paths`: git quita las comillas de una línea que empieza por ellas.
fn quoted(path: &str) -> String {
    if path.starts_with('"') || path.contains('\n') { format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")) } else { path.to_string() }
}

/// Cómo están ahora los ficheros de `root` que git no ignora. Su contenido queda en `store` (carpeta privada de Arusty).
/// `last`: un estado anterior del mismo repo; lo que tiene el mismo tamaño y fecha no se vuelve a leer.
pub fn take(root: &Path, store: &Path, last: Option<&Manifest>) -> Result<Manifest, String> {
    let objects = store.join("objects");
    let mut b = std::fs::DirBuilder::new();
    crate::plataforma::private_dir(b.recursive(true)).create(&objects).map_err(|e| format!("no se pudo crear {}: {e}", objects.display()))?;
    let list = git(root, &objects, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], b"")?;
    // Una ruta que no es UTF-8 no se guarda: no se podría nombrar al devolverla.
    let paths: Vec<&str> = list.split(|b| *b == 0).filter_map(|p| std::str::from_utf8(p).ok()).filter(|p| !p.is_empty()).collect();
    read(root, &objects, &paths, last)
}

/// Cómo están ahora los ficheros `paths` de `root`, los ignore git o no. Los que no existen no salen.
pub fn of(root: &Path, store: &Path, paths: &[String]) -> Result<Manifest, String> {
    let objects = store.join("objects");
    let mut b = std::fs::DirBuilder::new();
    crate::plataforma::private_dir(b.recursive(true)).create(&objects).map_err(|e| format!("no se pudo crear {}: {e}", objects.display()))?;
    read(root, &objects, &paths.iter().map(String::as_str).collect::<Vec<_>>(), None)
}

fn read(root: &Path, objects: &Path, paths: &[&str], last: Option<&Manifest>) -> Result<Manifest, String> {
    let mut out = Manifest::default();
    let mut read = vec![];
    for path in paths.iter().copied() {
        let full = root.join(path);
        let Ok(meta) = std::fs::symlink_metadata(&full) else { continue };
        let stamp = stamp(&meta);
        let unsaved = |stamp: String| Entry { kind: Kind::Unsaved, id: stamp.clone(), stamp };
        let entry = if meta.is_symlink() {
            let to = std::fs::read_link(&full).ok().and_then(|t| t.to_str().map(String::from));
            match to.filter(|t| !t.contains('\0')) {
                Some(id) => Entry { kind: Kind::Link, id, stamp },
                None => unsaved(stamp),
            }
        } else if !meta.is_file() {
            // Un submódulo o un repo dentro de otro.
            continue;
        } else if let Some(e) = last.and_then(|l| l.0.get(path)).filter(|e| e.stamp == stamp && matches!(e.kind, Kind::File | Kind::Exec)) {
            e.clone()
        } else if meta.len() > MAX_FILE || std::fs::File::open(&full).is_err() {
            unsaved(stamp)
        } else {
            read.push(path.to_string());
            Entry { kind: if executable(&meta) { Kind::Exec } else { Kind::File }, id: String::new(), stamp }
        };
        out.0.insert(path.to_string(), entry);
    }
    if !read.is_empty() {
        let paths: String = read.iter().map(|p| quoted(p) + "\n").collect();
        let ids = git(root, objects, &["hash-object", "-w", "--no-filters", "--stdin-paths"], paths.as_bytes())?;
        let ids = String::from_utf8_lossy(&ids);
        let ids: Vec<&str> = ids.lines().collect();
        if ids.len() != read.len() {
            return Err("git no ha guardado todos los ficheros".into());
        }
        for (p, id) in read.iter().zip(ids) {
            if let Some(e) = out.0.get_mut(p) {
                e.id = id.to_string();
            }
        }
    }
    Ok(out)
}

fn stamp(m: &std::fs::Metadata) -> String {
    let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default().as_nanos();
    // Un cambio que conserva la fecha (`cp -p`, `touch -r`) sí cambia esta otra.
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        (m.ctime(), m.ctime_nsec(), m.mode())
    };
    #[cfg(not(unix))]
    let changed = 0;
    format!("{}/{at}/{changed:?}", m.len())
}

#[cfg(unix)]
fn executable(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn executable(_: &std::fs::Metadata) -> bool {
    false
}

/// Qué cambió la misión en un fichero.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Change {
    Created,
    Edited,
    Deleted,
}

/// Lo que hizo la misión: los ficheros que no están igual en `before` y en `after`.
pub fn changes(before: &Manifest, after: &Manifest) -> Vec<(String, Change)> {
    before
        .changed(after)
        .into_iter()
        .map(|p| {
            let c = match (before.0.contains_key(&p), after.0.contains_key(&p)) {
                (false, _) => Change::Created,
                (_, false) => Change::Deleted,
                _ => Change::Edited,
            };
            (p, c)
        })
        .collect()
}

/// Un fichero en la lista de «Deshacer».
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub path: String,
    pub change: Change,
    /// Por qué no se puede devolver: se queda como está.
    pub keep: Option<&'static str>,
    /// Consta que lo cambió Claude. Si no, sale sin marcar: pudo cambiarlo el usuario mientras tanto.
    pub claude: bool,
    /// Va a deshacerse.
    pub on: bool,
}

pub const TOUCHED_AFTER: &str = "ha cambiado después de la misión";
pub const TOUCHED_BY_YOU: &str = "cambió mientras la misión estaba en pausa";
pub const NOT_SAVED: &str = "no se pudo guardar cómo estaba";

/// Qué haría «Deshacer»: `now` es cómo están los ficheros en este momento, `yours` los que cambiaron con la misión en pausa y
/// `claude` los que consta que cambió Claude.
pub fn plan(before: &Manifest, after: &Manifest, now: &Manifest, yours: &[String], claude: &[String]) -> Vec<Step> {
    changes(before, after)
        .into_iter()
        // Ya está como antes: nada que hacer.
        .filter(|(p, _)| !same(before.0.get(p), now.0.get(p)))
        .map(|(path, change)| {
            let keep = if yours.contains(&path) {
                Some(TOUCHED_BY_YOU)
            } else if !same(after.0.get(&path), now.0.get(&path)) {
                Some(TOUCHED_AFTER)
            } else if [before, after].iter().any(|m| m.0.get(&path).is_some_and(|e| e.kind == Kind::Unsaved)) {
                Some(NOT_SAVED)
            } else {
                None
            };
            let claude = claude.contains(&path);
            Step { path, change, keep, claude, on: keep.is_none() && claude }
        })
        .collect()
}

/// Devuelve a `before` los ficheros de `paths`. Antes de tocar nada comprueba que siguen como los dejó la misión (`after`) y
/// que se puede leer el contenido de todos; si algo falla ahí, no cambia ninguno. Lo que quita lo copia antes en
/// `store/deshecho`. Devuelve cuántos ha devuelto.
pub fn undo(root: &Path, store: &Path, before: &Manifest, after: &Manifest, paths: &[String]) -> Result<usize, String> {
    let now = take(root, store, None)?;
    let real_root = root.canonicalize().map_err(|e| e.to_string())?;
    let mut ready = vec![];
    for p in paths {
        if !same(after.0.get(p), now.0.get(p)) {
            return Err(format!("«{p}» ha cambiado mientras mirabas la lista. No se ha tocado nada: vuelve a pulsar «Deshacer»."));
        }
        let full = inside(&real_root, p).ok_or_else(|| format!("«{p}» queda fuera del proyecto. No se ha tocado nada."))?;
        let old = match before.0.get(p) {
            None => None,
            Some(e) if e.kind == Kind::Unsaved => return Err(format!("De «{p}» {NOT_SAVED}. No se ha tocado nada.")),
            Some(e) if e.kind == Kind::Link => Some((e, vec![])),
            Some(e) => Some((e, git(root, &store.join("objects"), &["cat-file", "blob", &e.id], b"").map_err(|x| format!("No se puede leer cómo estaba «{p}» ({x}). No se ha tocado nada."))?)),
        };
        ready.push((p, full, old));
    }
    let undone = store.join("deshecho");
    // La copia de lo que se va a quitar, de todos, antes de cambiar el primero.
    for (p, full, _) in &ready {
        if std::fs::symlink_metadata(full).is_ok_and(|m| m.is_file()) {
            let to = undone.join(p);
            to.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(full, &to)).map_err(|e| format!("No se pudo copiar «{p}» antes de deshacer: {e}. No se ha tocado nada."))?;
        }
    }
    for (p, full, old) in &ready {
        put(full, old.as_ref().map(|(e, b)| (*e, b.as_slice()))).map_err(|e| format!("No se pudo devolver «{p}»: {e}. Lo que había está en {}", undone.display()))?;
    }
    Ok(ready.len())
}

/// `path` bajo `root`, sin salir de él por `..` ni por un enlace en alguna de sus carpetas.
fn inside(root: &Path, path: &str) -> Option<PathBuf> {
    let rel = Path::new(path);
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let full = root.join(rel);
    let mut dir = full.parent()?;
    while !dir.exists() {
        dir = dir.parent()?;
    }
    dir.canonicalize().ok()?.starts_with(root).then_some(full)
}

/// Deja `full` como dice `old`; `None`: no existía.
fn put(full: &Path, old: Option<(&Entry, &[u8])>) -> std::io::Result<()> {
    let gone = |r: std::io::Result<()>| if r.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) { Ok(()) } else { r };
    let Some((e, bytes)) = old else { return gone(std::fs::remove_file(full)) };
    if let Some(dir) = full.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if e.kind == Kind::Link {
        gone(std::fs::remove_file(full))?;
        #[cfg(unix)]
        return std::os::unix::fs::symlink(&e.id, full);
        #[cfg(not(unix))]
        return Err(std::io::Error::other("los enlaces no se devuelven en Windows"));
    }
    // Un enlace no se sigue: se escribiría en su destino.
    if std::fs::symlink_metadata(full).is_ok_and(|m| m.is_symlink()) {
        std::fs::remove_file(full)?;
    }
    std::fs::write(full, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(full)?.permissions().mode();
        let mode = if e.kind == Kind::Exec { mode | 0o111 } else { mode & !0o111 };
        std::fs::set_permissions(full, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Id del estado de los ficheros, para saber si un intento cambió algo.
pub fn fingerprint(m: &Manifest) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    for (p, e) in &m.0 {
        (p, e.kind.key(), &e.id).hash(&mut h);
    }
    format!("{:016x}", h.finish())
}

/// Lee como mucho `max` bytes de un fichero de texto. `None` si no se puede o no es texto.
pub fn read_text(path: &Path, max: u64) -> Option<String> {
    let mut s = String::new();
    std::fs::File::open(path).ok()?.take(max).read_to_string(&mut s).ok()?;
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Repo {
        root: PathBuf,
        store: PathBuf,
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.root.parent().unwrap());
        }
    }

    impl Repo {
        /// Un repo con un commit (`a.txt`, `b.txt`, `c.txt`).
        fn new(name: &str) -> Repo {
            let dir = std::env::temp_dir().join(format!("arusty-vuelta-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let r = Repo { root: dir.join("repo"), store: dir.join("guardado") };
            std::fs::create_dir_all(&r.root).unwrap();
            r.git(&["init", "-q", "-b", "main"]);
            for f in ["a.txt", "b.txt", "c.txt"] {
                r.write(f, &format!("{f} uno\n"));
            }
            r.git(&["add", "-A"]);
            r.git(&["-c", "user.name=p", "-c", "user.email=p@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", "uno"]);
            r
        }

        fn git(&self, args: &[&str]) -> String {
            crate::tasks::git(&self.root, args).unwrap()
        }

        fn write(&self, f: &str, text: &str) {
            let p = self.root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }

        fn read(&self, f: &str) -> Option<String> {
            std::fs::read_to_string(self.root.join(f)).ok()
        }

        fn take(&self) -> Manifest {
            take(&self.root, &self.store, None).unwrap()
        }

        /// Lo que dice git de su índice, sus ramas y sus objetos.
        fn state(&self) -> (String, String, Vec<u8>, usize) {
            let objects = std::fs::read_dir(self.root.join(".git/objects")).unwrap().count();
            (self.git(&["show-ref"]), self.git(&["ls-files", "-s"]), std::fs::read(self.root.join(".git/index")).unwrap(), objects)
        }
    }

    fn all(steps: &[Step]) -> Vec<String> {
        steps.iter().filter(|s| s.keep.is_none()).map(|s| s.path.clone()).collect()
    }

    #[test]
    fn deshacer_devuelve_los_cambios_sin_commit_que_ya_habia() {
        let r = Repo::new("previos");
        // El usuario ya tenía: un cambio sin añadir, otro añadido y cambiado otra vez, un fichero nuevo y uno borrado.
        r.write("a.txt", "a del usuario\n");
        r.write("b.txt", "b en el índice\n");
        r.git(&["add", "b.txt"]);
        r.write("b.txt", "b después del índice\n");
        r.write("nuevo del usuario.txt", "mío\n");
        std::fs::remove_file(r.root.join("c.txt")).unwrap();
        let (before, state) = (r.take(), r.state());
        // La misión toca todo eso, crea otro y borra uno del usuario.
        r.write("a.txt", "a de Claude\n");
        r.write("b.txt", "b de Claude\n");
        r.write("c.txt", "c vuelve\n");
        r.write("src/claude.rs", "fn main() {}\n");
        std::fs::remove_file(r.root.join("nuevo del usuario.txt")).unwrap();
        let after = r.take();
        let paths = all(&plan(&before, &after, &r.take(), &[], &[]));
        assert_eq!(paths, ["a.txt", "b.txt", "c.txt", "nuevo del usuario.txt", "src/claude.rs"]);
        assert_eq!(undo(&r.root, &r.store, &before, &after, &paths), Ok(5));
        assert!(r.take().same(&before), "todo como antes de empezar");
        assert_eq!((r.read("a.txt").as_deref(), r.read("b.txt").as_deref(), r.read("c.txt")), (Some("a del usuario\n"), Some("b después del índice\n"), None));
        assert_eq!(r.read("nuevo del usuario.txt").as_deref(), Some("mío\n"));
        assert!(r.state() == state, "ni el índice, ni las ramas, ni los objetos del repo cambian");
        assert_eq!(std::fs::read_to_string(r.store.join("deshecho/src/claude.rs")).unwrap(), "fn main() {}\n", "lo quitado queda copiado");
    }

    #[test]
    fn lo_que_el_usuario_toco_despues_se_queda() {
        let r = Repo::new("despues");
        let before = r.take();
        r.write("a.txt", "a de Claude\n");
        r.write("b.txt", "b de Claude\n");
        r.write("claude.txt", "de Claude\n");
        r.write("c.txt", "c en pausa\n");
        let after = r.take();
        // Después de acabar, el usuario arregla uno, amplía el nuevo y crea otro.
        r.write("b.txt", "b de Claude y mío\n");
        r.write("claude.txt", "de Claude y mío\n");
        r.write("mio.txt", "mío\n");
        let steps = plan(&before, &after, &r.take(), &["c.txt".into()], &["a.txt".into(), "b.txt".into()]);
        let of = |p: &str| steps.iter().find(|s| s.path == p).map(|s| (s.keep, s.on));
        assert_eq!(of("a.txt"), Some((None, true)));
        assert_eq!((of("b.txt"), of("claude.txt")), (Some((Some(TOUCHED_AFTER), false)), Some((Some(TOUCHED_AFTER), false))));
        assert_eq!(of("c.txt"), Some((Some(TOUCHED_BY_YOU), false)));
        assert_eq!(of("mio.txt"), None, "lo que no tocó la misión ni sale");
        assert_eq!(undo(&r.root, &r.store, &before, &after, &all(&steps)), Ok(1));
        assert_eq!((r.read("a.txt").as_deref(), r.read("b.txt").as_deref()), (Some("a.txt uno\n"), Some("b de Claude y mío\n")));
        assert_eq!((r.read("claude.txt").as_deref(), r.read("mio.txt").as_deref()), (Some("de Claude y mío\n"), Some("mío\n")));
        // Cambia entre que se enseña la lista y se pulsa: no se toca nada.
        let r2 = after.clone();
        r.write("a.txt", "otra vez mío\n");
        assert!(undo(&r.root, &r.store, &before, &r2, &["a.txt".into()]).unwrap_err().contains("No se ha tocado nada"));
        assert_eq!(r.read("a.txt").as_deref(), Some("otra vez mío\n"));
    }

    #[test]
    fn lo_que_no_consta_que_cambiara_claude_sale_sin_marcar() {
        let r = Repo::new("dudosos");
        let before = r.take();
        r.write("a.txt", "de Claude\n");
        r.write("b.txt", "¿de quién?\n");
        let after = r.take();
        let steps = plan(&before, &after, &after, &[], &["a.txt".into()]);
        assert_eq!(steps.iter().map(|s| (s.path.as_str(), s.claude, s.on)).collect::<Vec<_>>(), [("a.txt", true, true), ("b.txt", false, false)]);
    }

    /// Un repo clonado de otro puede traer en `.git/config` programas que git lanza al leer o guardar un fichero.
    #[cfg(unix)]
    #[test]
    fn no_ejecuta_filtros_ni_ganchos_del_repo() {
        let r = Repo::new("filtros");
        let mark = r.root.parent().unwrap().join("ejecutado");
        let run = format!("sh -c 'touch {}; cat'", mark.display());
        for key in ["filter.malo.clean", "filter.malo.smudge", "core.fsmonitor"] {
            r.git(&["config", key, &run]);
        }
        std::fs::write(r.root.join(".gitattributes"), "*.txt filter=malo\n").unwrap();
        for hook in ["post-checkout", "post-index-change", "pre-commit"] {
            use std::os::unix::fs::PermissionsExt;
            let p = r.root.join(".git/hooks").join(hook);
            std::fs::write(&p, format!("#!/bin/sh\ntouch {}\n", mark.display())).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let before = r.take();
        r.write("a.txt", "de Claude\r\n");
        let after = r.take();
        undo(&r.root, &r.store, &before, &after, &["a.txt".into()]).unwrap();
        head_of(&r.root);
        assert_eq!(r.read("a.txt").as_deref(), Some("a.txt uno\n"));
        assert!(!mark.exists(), "la configuración del repo se ejecutó");
    }

    #[cfg(unix)]
    #[test]
    fn enlaces_permisos_y_nombres_raros() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let r = Repo::new("raros");
        let outside = r.root.parent().unwrap().join("fuera");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("x.txt"), "fuera\n").unwrap();
        r.write("\"comillas\" ñ.txt", "uno\n");
        r.write("dir/x.txt", "dentro\n");
        r.write("guion.sh", "echo\n");
        std::fs::set_permissions(r.root.join("guion.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink("a.txt", r.root.join("enlace")).unwrap();
        r.write("ignorado.log", "secreto\n");
        r.write(".gitignore", "*.log\n");
        let before = r.take();
        assert!(!before.0.contains_key("ignorado.log"));
        r.write("\"comillas\" ñ.txt", "dos\n");
        std::fs::set_permissions(r.root.join("guion.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::remove_file(r.root.join("enlace")).unwrap();
        r.write("enlace", "ahora es un fichero\n");
        let after = r.take();
        let paths = all(&plan(&before, &after, &after, &[], &[]));
        assert_eq!(paths, ["\"comillas\" ñ.txt", "enlace", "guion.sh"]);
        undo(&r.root, &r.store, &before, &after, &paths).unwrap();
        assert!(r.take().same(&before));
        assert_eq!(std::fs::read_link(r.root.join("enlace")).unwrap(), Path::new("a.txt"));
        // La carpeta pasa a ser un enlace a otra de fuera: devolver `dir/x.txt` escribiría allí.
        std::fs::remove_dir_all(r.root.join("dir")).unwrap();
        symlink(&outside, r.root.join("dir")).unwrap();
        let after = r.take();
        assert!(undo(&r.root, &r.store, &before, &after, &["dir/x.txt".into()]).is_err());
        assert_eq!(std::fs::read_to_string(outside.join("x.txt")).unwrap(), "fuera\n");
    }

    #[test]
    fn lo_guardado_se_vuelve_a_leer_y_lo_que_no_cambia_no_se_relee() {
        let r = Repo::new("disco");
        let before = r.take();
        let file = r.store.join("antes");
        before.save(&file).unwrap();
        assert_eq!(Manifest::load(&file).unwrap(), before);
        r.write("a.txt", "dos\n");
        let now = take(&r.root, &r.store, Some(&before)).unwrap();
        assert_eq!(before.changed(&now), ["a.txt"]);
        assert_ne!(fingerprint(&before), fingerprint(&now));
        assert_eq!(root_of(&r.root.join("nada")), None);
    }
}
