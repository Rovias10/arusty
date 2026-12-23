//! Punto de vuelta de una misión: cómo estaban los ficheros de un repo en un momento (`take`) y cómo devolver los que cambió
//! la misión (`plan`, `undo`) sin perder nada del usuario. Hace E/S y lanza git: siempre en un hilo.
//!
//! No toca el índice, las ramas ni los objetos del repo: el contenido va a una carpeta de Arusty (`GIT_OBJECT_DIRECTORY`), con
//! los objetos del repo solo para leer. `hash-object --no-filters` guarda los bytes tal cual, así que no se ejecuta ningún
//! filtro ni gancho del repo. Los ficheros que git ignoraba al empezar no se guardan, y «Deshacer» no los toca: `hidden` dice
//! cuáles han cambiado.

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
    /// Demasiado grande, sin permiso de lectura o con un nombre que no es UTF-8: se sabe si cambia, pero no se puede devolver.
    Unsaved,
    /// Git ya lo ignoraba al empezar; con `/` al final, una carpeta entera. Aunque cambie `.gitignore`, sigue sin guardarse.
    Ignored,
    /// Otro repo dentro de este (un submódulo): sus ficheros no se guardan.
    Repo,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Kind::File => "f",
            Kind::Exec => "x",
            Kind::Link => "l",
            Kind::Unsaved => "-",
            Kind::Ignored => "i",
            Kind::Repo => "r",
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
        // La ruta va la primera y el id detrás de su tipo: ninguno de los dos puede empezar por un salto tras un `\0`.
        self.0.iter().map(|(p, e)| format!("{p}\0{}{}\0{}\0\n", e.kind.key(), e.id, e.stamp)).collect()
    }

    fn decode(text: &str) -> Manifest {
        let line = |l: &str| {
            let mut f = l.split('\0');
            let (path, what, stamp) = (f.next()?.to_string(), f.next()?, f.next()?.to_string());
            let kind = match what.get(..1)? {
                "f" => Kind::File,
                "x" => Kind::Exec,
                "l" => Kind::Link,
                "-" => Kind::Unsaved,
                "i" => Kind::Ignored,
                "r" => Kind::Repo,
                _ => return None,
            };
            Some((path, Entry { kind, id: what[1..].to_string(), stamp }))
        };
        Manifest(text.split("\0\n").filter_map(line).collect())
    }

    /// Rutas de los repos que hay dentro de este.
    pub fn repos(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter(|(_, e)| e.kind == Kind::Repo).map(|(p, _)| p.trim_end_matches('/'))
    }

    /// `path` es algo que git ya ignoraba, o está dentro.
    fn ignored(&self, path: &str) -> bool {
        let is = |p: &str| self.0.get(p).is_some_and(|e| e.kind == Kind::Ignored);
        is(path) || path.match_indices('/').any(|(i, _)| is(&path[..=i]))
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

/// Ruta para `hash-object --stdin-paths`: entre comillas y con escapes si git la leería mal (quita las comillas de una línea que
/// empieza por ellas, y un `\r` final).
fn quoted(path: &str) -> String {
    if !path.starts_with('"') && !path.contains(|c: char| c.is_ascii_control()) {
        return path.to_string();
    }
    let mut out = String::from('"');
    for c in path.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_ascii_control() => out.push_str(&format!("\\{:03o}", c as u32)),
            c => out.push(c),
        }
    }
    out + "\""
}

/// Una ruta desde la raíz: su nombre en el `Manifest` y dónde está de verdad, si su nombre no es UTF-8.
type Found = (String, Option<PathBuf>);

/// Lo que git escribe con `-z`.
fn names(list: &[u8]) -> Vec<Found> {
    let one = |p: &[u8]| match std::str::from_utf8(p) {
        Ok(p) => (p.to_string(), None),
        Err(_) => (String::from_utf8_lossy(p).into_owned(), raw(p)),
    };
    list.split(|b| *b == 0).filter(|p| !p.is_empty()).map(one).collect()
}

#[cfg(unix)]
fn raw(p: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(p)))
}

#[cfg(not(unix))]
fn raw(_: &[u8]) -> Option<PathBuf> {
    None
}

/// Lo que git ignora ahora en `root`; una carpeta ignorada entera sale una vez, con `/` al final.
fn ignored(root: &Path, objects: &Path) -> Result<Vec<String>, String> {
    let list = git(root, objects, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"], b"")?;
    let all: Vec<String> = names(&list).into_iter().map(|n| n.0).collect();
    // Una carpeta que solo tiene ficheros ignorados también sale, seguida de ellos: en esa sí cuenta un fichero nuevo.
    let whole = |i: usize| !all[i].ends_with('/') || all.get(i + 1).is_none_or(|n| !n.starts_with(&all[i]));
    Ok((0..all.len()).filter(|&i| whole(i)).map(|i| all[i].clone()).collect())
}

fn objects_in(store: &Path) -> Result<PathBuf, String> {
    let objects = store.join("objects");
    let mut b = std::fs::DirBuilder::new();
    crate::plataforma::private_dir(b.recursive(true)).create(&objects).map_err(|e| format!("no se pudo crear {}: {e}", objects.display()))?;
    Ok(objects)
}

/// Cómo están ahora los ficheros de `root` que git no ignora. Su contenido queda en `store` (carpeta privada de Arusty).
/// `last`: un estado anterior del mismo repo; lo que tiene el mismo tamaño y fecha no se vuelve a leer. `base`: el de antes de
/// empezar. Lo que tenía se mira aunque ahora git lo ignore, y lo que ignoraba sigue fuera aunque `.gitignore` haya cambiado.
pub fn take(root: &Path, store: &Path, last: Option<&Manifest>, base: Option<&Manifest>) -> Result<Manifest, String> {
    let objects = objects_in(store)?;
    let list = git(root, &objects, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], b"")?;
    let mut paths = names(&list);
    let mut apart = vec![];
    match base {
        Some(b) => {
            paths.retain(|(p, _)| !b.ignored(p));
            let seen: std::collections::HashSet<String> = paths.iter().map(|p| p.0.clone()).collect();
            paths.extend(b.0.iter().filter(|(p, e)| matches!(e.kind, Kind::File | Kind::Exec | Kind::Link | Kind::Unsaved) && !seen.contains(*p)).map(|(p, _)| (p.clone(), None)));
            apart.extend(b.0.iter().filter(|(_, e)| e.kind == Kind::Ignored).map(|(p, _)| p.clone()));
        }
        None => apart = ignored(root, &objects)?,
    }
    let mut out = read(root, &objects, paths, last)?;
    out.0.extend(apart.into_iter().map(|p| (p, Entry { kind: Kind::Ignored, id: String::new(), stamp: String::new() })));
    Ok(out)
}

/// Cómo están ahora los ficheros `paths` de `root`, los ignore git o no. Los que no existen no salen.
pub fn of(root: &Path, store: &Path, paths: &[String]) -> Result<Manifest, String> {
    read(root, &objects_in(store)?, paths.iter().map(|p| (p.clone(), None)).collect(), None)
}

/// Un fichero de fuera del proyecto: se sabe si cambia, pero no se guarda. `None` si no existe; `Err` si no se puede leer.
pub fn outside(path: &Path) -> std::io::Result<Option<Entry>> {
    use std::hash::{Hash, Hasher};
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut h = std::hash::DefaultHasher::new();
            bytes.hash(&mut h);
            executable(&std::fs::metadata(path)?).hash(&mut h);
            Ok(Some(Entry { kind: Kind::Unsaved, id: format!("{:016x}", h.finish()), stamp: String::new() }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Lo que git ignora (ahora o al empezar, `base`) y ha cambiado desde `since` (ms desde 1970): ni está en la lista de cambios ni
/// se puede devolver. Una carpeta sale una vez.
pub fn hidden(root: &Path, store: &Path, base: &Manifest, since: u64) -> Vec<String> {
    /// Entradas que se miran como mucho: `node_modules` y `target` son enormes.
    const MOST: usize = 400_000;
    let mut all: std::collections::BTreeSet<String> = base.0.iter().filter(|(_, e)| e.kind == Kind::Ignored).map(|(p, _)| p.clone()).collect();
    all.extend(objects_in(store).and_then(|o| ignored(root, &o)).unwrap_or_default());
    let mut left = MOST;
    let mut newer = |p: PathBuf| {
        let mut todo = vec![p];
        while let Some(p) = todo.pop() {
            let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
            if changed_ms(&m) >= since {
                return true;
            }
            if m.is_dir() && left > 0 {
                let before = todo.len();
                todo.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
                left = left.saturating_sub(todo.len() - before);
            }
        }
        false
    };
    all.into_iter().filter(|p| newer(root.join(p))).collect()
}

/// Cuándo cambió por última vez, en ms desde 1970. En Unix, la fecha que ningún programa puede poner a mano.
fn changed_ms(m: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (m.ctime() * 1000 + m.ctime_nsec() / 1_000_000).max(0) as u64
    }
    #[cfg(not(unix))]
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

fn read(root: &Path, objects: &Path, paths: Vec<Found>, last: Option<&Manifest>) -> Result<Manifest, String> {
    // Un fichero que desaparece entre mirarlo y leerlo (el temporal de un editor) hace fallar a git: se vuelve a mirar.
    let mut tries = 0;
    loop {
        match read_once(root, objects, &paths, last) {
            Err(_) if tries < 3 => tries += 1,
            done => return done,
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn read_once(root: &Path, objects: &Path, paths: &[Found], last: Option<&Manifest>) -> Result<Manifest, String> {
    let mut out = Manifest::default();
    let mut read = vec![];
    // Carpetas que se llegan a pisar sin pasar por ningún enlace: lo que hay detrás de uno no es de esa ruta.
    let mut real: std::collections::HashMap<PathBuf, bool> = Default::default();
    for (path, raw) in paths {
        let rel = raw.clone().unwrap_or_else(|| PathBuf::from(path));
        if !rel.parent().is_none_or(|d| real_dir(root, d, &mut real)) {
            continue;
        }
        let full = root.join(&rel);
        let Ok(meta) = std::fs::symlink_metadata(&full) else { continue };
        let stamp = stamp(&meta);
        let unsaved = |stamp: String| Entry { kind: Kind::Unsaved, id: stamp.clone(), stamp };
        let entry = if meta.is_dir() {
            // Un submódulo, o un repo que git no sigue (`x/`). Una carpeta donde había un fichero no: sus ficheros salen solos.
            if !path.ends_with('/') && std::fs::symlink_metadata(full.join(".git")).is_err() {
                continue;
            }
            Entry { kind: Kind::Repo, id: String::new(), stamp: String::new() }
        } else if raw.is_some() {
            unsaved(stamp)
        } else if meta.is_symlink() {
            let to = std::fs::read_link(&full).ok().and_then(|t| t.to_str().map(String::from));
            match to.filter(|t| !t.contains('\0')) {
                Some(id) => Entry { kind: Kind::Link, id, stamp },
                None => unsaved(stamp),
            }
        } else if !meta.is_file() {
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

/// `dir` (desde `root`) y las de encima son carpetas, no enlaces. `known`: las ya miradas.
fn real_dir(root: &Path, dir: &Path, known: &mut std::collections::HashMap<PathBuf, bool>) -> bool {
    if dir.as_os_str().is_empty() {
        return true;
    }
    if let Some(k) = known.get(dir) {
        return *k;
    }
    let is = dir.parent().is_none_or(|p| real_dir(root, p, known)) && std::fs::symlink_metadata(root.join(dir)).is_ok_and(|m| m.is_dir());
    known.insert(dir.to_path_buf(), is);
    is
}

fn stamp(m: &std::fs::Metadata) -> String {
    let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default().as_nanos();
    // Un cambio que conserva la fecha (`cp -p`, `touch -r`) sí cambia esta otra. Al final, los permisos (`mode_of`).
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        format!("{}.{}/{:o}", m.ctime(), m.ctime_nsec(), m.mode() & 0o7777)
    };
    #[cfg(not(unix))]
    let changed = 0;
    format!("{}/{at}/{changed}", m.len())
}

/// Los permisos que apuntó `stamp`.
#[cfg(unix)]
fn mode_of(e: &Entry) -> Option<u32> {
    u32::from_str_radix(e.stamp.rsplit('/').next()?, 8).ok()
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
            } else if [before, after].iter().any(|m| m.0.get(&path).is_some_and(|e| matches!(e.kind, Kind::Unsaved | Kind::Repo))) {
                Some(NOT_SAVED)
            } else {
                None
            };
            let claude = claude.contains(&path);
            Step { path, change, keep, claude, on: keep.is_none() && claude }
        })
        .collect()
}

/// Devuelve a `before` los ficheros de `paths`. Antes de tocar nada comprueba que siguen como los dejó la misión (`after`), que
/// se puede leer el contenido de todos y que cada uno cabe en su sitio; si algo falla ahí, no cambia ninguno. Lo que quita lo
/// copia antes en `store/deshecho`. Devuelve cuántos ha devuelto.
pub fn undo(root: &Path, store: &Path, before: &Manifest, after: &Manifest, paths: &[String]) -> Result<usize, String> {
    let now = of(root, store, paths)?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    // Lo que se va a quitar de en medio.
    let gone: std::collections::HashSet<&str> = paths.iter().filter(|p| !before.0.contains_key(*p)).map(String::as_str).collect();
    let mut ready = vec![];
    for p in paths {
        if !same(after.0.get(p), now.0.get(p)) {
            return Err(format!("«{p}» ha cambiado mientras mirabas la lista. No se ha tocado nada: vuelve a pulsar «Deshacer»."));
        }
        let old = match before.0.get(p) {
            None => None,
            Some(e) if e.kind == Kind::Link => Some((e, vec![])),
            Some(e) if matches!(e.kind, Kind::File | Kind::Exec) => {
                Some((e, git(&root, &store.join("objects"), &["cat-file", "blob", &e.id], b"").map_err(|x| format!("No se puede leer cómo estaba «{p}» ({x}). No se ha tocado nada."))?))
            }
            Some(_) => return Err(format!("De «{p}» {NOT_SAVED}. No se ha tocado nada.")),
        };
        if let Some(what) = blocked(&root, p, old.is_some(), &gone) {
            return Err(format!("«{p}» no se puede devolver: {what}. No se ha tocado nada."));
        }
        ready.push((p, root.join(p), old));
    }
    let undone = store.join("deshecho");
    // La copia de lo que se va a quitar, de todos, antes de cambiar el primero.
    for (p, full, _) in &ready {
        if std::fs::symlink_metadata(full).is_ok_and(|m| m.is_file()) {
            let to = undone.join(p);
            to.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(full, &to)).map_err(|e| format!("No se pudo copiar «{p}» antes de deshacer: {e}. No se ha tocado nada."))?;
        }
    }
    // Primero lo que se borra: puede ocupar el sitio de algo que vuelve.
    ready.sort_by_key(|r| r.2.is_some());
    for (p, full, old) in &ready {
        put(full, old.as_ref().map(|(e, b)| (*e, b.as_slice()))).map_err(|e| format!("No se pudo devolver «{p}»: {e}. Los que faltan siguen en la lista: vuelve a pulsar «Deshacer». Lo que había está en {}", undone.display()))?;
    }
    Ok(ready.len())
}

/// Qué hay en el camino de `path`, si algo impide devolverlo una vez quitado `gone`: un enlace o un fichero donde iba una de sus
/// carpetas (escribir a través de un enlace cambiaría otro sitio) o una carpeta con más cosas en el suyo.
fn blocked(root: &Path, path: &str, back: bool, gone: &std::collections::HashSet<&str>) -> Option<&'static str> {
    let rel = Path::new(path);
    if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Some("queda fuera del proyecto");
    }
    for d in rel.ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()) {
        if std::fs::symlink_metadata(root.join(d)).is_ok_and(|m| !m.is_dir()) && !d.to_str().is_some_and(|d| gone.contains(d)) {
            return Some("donde estaba su carpeta hay ahora otra cosa");
        }
    }
    let mut todo = if back { vec![root.join(rel)] } else { vec![] };
    while let Some(p) = todo.pop() {
        if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for e in std::fs::read_dir(&p).into_iter().flatten().flatten() {
            let dir = e.file_type().is_ok_and(|t| t.is_dir());
            // `gone` lleva las rutas como las da git, con «/»; en Windows, `read_dir` las da con «\».
            let known = |p: &Path| p.to_str().is_some_and(|r| if cfg!(windows) { gone.contains(r.replace('\\', "/").as_str()) } else { gone.contains(r) });
            if !dir && !e.path().strip_prefix(root).is_ok_and(known) {
                return Some("en su sitio hay ahora una carpeta con más cosas");
            }
            if dir {
                todo.push(e.path());
            }
        }
    }
    None
}

/// Quita `dir` si solo tiene carpetas vacías.
fn remove_empty(dir: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)?.flatten() {
        if e.file_type()?.is_dir() {
            remove_empty(&e.path())?;
        }
    }
    std::fs::remove_dir(dir)
}

/// Deja `full` como dice `old`; `None`: no existía. Lo escribe aparte y lo pone en su sitio de una vez: con el disco lleno o un
/// corte a mitad, `full` está como antes o como tiene que quedar, nunca a medias.
fn put(full: &Path, old: Option<(&Entry, &[u8])>) -> std::io::Result<()> {
    let gone = |r: std::io::Result<()>| if r.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) { Ok(()) } else { r };
    let Some((e, bytes)) = old else { return gone(std::fs::remove_file(full)) };
    let dir = full.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    if std::fs::symlink_metadata(full).is_ok_and(|m| m.is_dir()) {
        remove_empty(full)?;
    }
    let new = dir.join(format!(".arusty-deshacer-{}", std::process::id()));
    gone(std::fs::remove_file(&new))?;
    let done = fill(&new, e, bytes).and_then(|()| std::fs::rename(&new, full));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// Crea `new` con lo que tenía `e`.
fn fill(new: &Path, e: &Entry, bytes: &[u8]) -> std::io::Result<()> {
    if e.kind == Kind::Link {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(&e.id, new);
        #[cfg(not(unix))]
        return Err(std::io::Error::other("los enlaces no se devuelven en Windows"));
    }
    let mut f = std::fs::File::create_new(new)?;
    f.write_all(bytes)?;
    #[cfg(unix)]
    if let Some(mode) = mode_of(e) {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    f.sync_all()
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
        /// Un repo con un commit (`a.txt`, `b.txt`, `c.txt`). `None` sin git (Wine); en el CI, sin git falla.
        fn new(name: &str) -> Option<Repo> {
            if crate::plataforma::find_program("git").is_none() && std::env::var_os("GITHUB_ACTIONS").is_none() {
                eprintln!("sin git: no se prueba");
                return None;
            }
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
            Some(r)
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
            take(&self.root, &self.store, None, None).unwrap()
        }

        fn again(&self, before: &Manifest) -> Manifest {
            take(&self.root, &self.store, None, Some(before)).unwrap()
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
        let Some(r) = Repo::new("previos") else { return };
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
        let Some(r) = Repo::new("despues") else { return };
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
        let Some(r) = Repo::new("dudosos") else { return };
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
        let Some(r) = Repo::new("filtros") else { return };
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
        let Some(r) = Repo::new("raros") else { return };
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
        assert_eq!(before.0["ignorado.log"].kind, Kind::Ignored);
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
        let Some(r) = Repo::new("disco") else { return };
        let before = r.take();
        let file = r.store.join("antes");
        before.save(&file).unwrap();
        assert_eq!(Manifest::load(&file).unwrap(), before);
        r.write("a.txt", "dos\n");
        let now = take(&r.root, &r.store, Some(&before), Some(&before)).unwrap();
        assert_eq!(before.changed(&now), ["a.txt"]);
        assert_ne!(fingerprint(&before), fingerprint(&now));
        assert_eq!(root_of(&r.root.join("nada")), None);
    }

    /// El usuario tenía `.env` ignorado y un borrador sin añadir; la misión cambia `.gitignore`. Ni el `.env` pasa a ser «nuevo»
    /// (deshacer lo borraría) ni el borrador «borrado» (deshacer pisaría lo que el usuario escribió después).
    #[test]
    fn cambiar_gitignore_no_convierte_lo_tuyo_en_nuevo_ni_en_borrado() {
        let Some(r) = Repo::new("ignora") else { return };
        r.write(".gitignore", ".env\nprivado/\n");
        r.write(".env", "CLAVE=mia\n");
        r.write("privado/notas.txt", "mías\n");
        r.write("borrador.txt", "mío\n");
        let before = r.take();
        r.write(".gitignore", "borrador.txt\n");
        let after = r.again(&before);
        assert_eq!(changes(&before, &after), [(".gitignore".to_string(), Change::Edited)]);
        r.write("borrador.txt", "mío, y sigo\n");
        let steps = plan(&before, &after, &r.again(&before), &[], &[]);
        assert_eq!(all(&steps), [".gitignore"]);
        undo(&r.root, &r.store, &before, &after, &all(&steps)).unwrap();
        assert_eq!((r.read(".env").as_deref(), r.read("privado/notas.txt").as_deref(), r.read("borrador.txt").as_deref()), (Some("CLAVE=mia\n"), Some("mías\n"), Some("mío, y sigo\n")));
    }

    #[test]
    fn un_fichero_que_pasa_a_ser_carpeta_y_al_reves() {
        let Some(r) = Repo::new("carpeta") else { return };
        r.write("d/x.txt", "x\n");
        let before = r.take();
        std::fs::remove_file(r.root.join("a.txt")).unwrap();
        r.write("a.txt/dentro/y.txt", "de Claude\n");
        std::fs::remove_dir_all(r.root.join("d")).unwrap();
        r.write("d", "de Claude\n");
        let after = r.again(&before);
        let paths = all(&plan(&before, &after, &after, &[], &[]));
        assert_eq!(paths, ["a.txt", "a.txt/dentro/y.txt", "d", "d/x.txt"]);
        // Sin borrar lo de dentro, `a.txt` no cabe: se dice antes de tocar nada.
        assert!(undo(&r.root, &r.store, &before, &after, &["a.txt".into(), "d/x.txt".into()]).unwrap_err().contains("No se ha tocado nada"));
        assert_eq!(r.read("d").as_deref(), Some("de Claude\n"));
        assert_eq!(undo(&r.root, &r.store, &before, &after, &paths), Ok(4));
        assert!(r.again(&before).same(&before));
    }

    /// Un disco lleno o un corte a mitad de escribir no puede dejar medio fichero: lo que había antes de la misión solo está en la
    /// copia, y «Deshacer» ya no lo reconocería.
    #[cfg(unix)]
    #[test]
    fn cada_fichero_se_cambia_de_una_vez_y_conserva_sus_permisos() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Some(r) = Repo::new("entero") else { return };
        let mode = |f: &str, m| std::fs::set_permissions(r.root.join(f), std::fs::Permissions::from_mode(m)).unwrap();
        let of = |f: &str| std::fs::metadata(r.root.join(f)).unwrap();
        mode("a.txt", 0o600);
        mode("b.txt", 0o640);
        let before = r.take();
        r.write("a.txt", "de Claude\n");
        std::fs::remove_file(r.root.join("b.txt")).unwrap();
        let (after, ino) = (r.take(), of("a.txt").ino());
        undo(&r.root, &r.store, &before, &after, &["a.txt".into(), "b.txt".into()]).unwrap();
        assert_ne!(of("a.txt").ino(), ino, "se escribe aparte y se pone en su sitio");
        assert_eq!((of("a.txt").mode() & 0o777, of("b.txt").mode() & 0o777), (0o600, 0o640));
        assert!(std::fs::read_dir(&r.root).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains("arusty")), "sin restos");
    }

    #[cfg(unix)]
    #[test]
    fn una_carpeta_cambiada_por_un_enlace_no_lleva_a_otra() {
        let Some(r) = Repo::new("desvio") else { return };
        r.write("dir/x.txt", "dentro\n");
        r.write("otra/x.txt", "otra\n");
        let before = r.take();
        std::fs::remove_dir_all(r.root.join("dir")).unwrap();
        std::os::unix::fs::symlink("otra", r.root.join("dir")).unwrap();
        let after = r.again(&before);
        assert_eq!(changes(&before, &after), [("dir".to_string(), Change::Created), ("dir/x.txt".to_string(), Change::Deleted)]);
        assert!(undo(&r.root, &r.store, &before, &after, &["dir/x.txt".into()]).is_err());
        assert_eq!(r.read("otra/x.txt").as_deref(), Some("otra\n"));
        undo(&r.root, &r.store, &before, &after, &["dir".into(), "dir/x.txt".into()]).unwrap();
        assert_eq!((r.read("dir/x.txt").as_deref(), r.read("otra/x.txt").as_deref()), (Some("dentro\n"), Some("otra\n")));
        assert!(!r.root.join("dir").is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn nombres_con_caracteres_de_control_o_que_no_son_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let Some(r) = Repo::new("control") else { return };
        for f in ["Icon\r", "\nsalto", "tab\ty\\barra"] {
            r.write(f, "uno\n");
        }
        let latin = r.root.join(std::ffi::OsStr::from_bytes(b"a\xf1o.txt"));
        std::fs::write(&latin, "uno\n").unwrap();
        let before = r.take();
        before.save(&r.store.join("antes")).unwrap();
        assert_eq!(Manifest::load(&r.store.join("antes")).unwrap(), before);
        r.write("Icon\r", "dos\n");
        r.write("\nsalto", "dos\n");
        std::fs::remove_file(&latin).unwrap();
        let after = r.again(&before);
        let steps = plan(&before, &after, &after, &[], &[]);
        assert_eq!(steps.len(), 3, "{steps:?}");
        assert!(steps.iter().any(|s| s.path.starts_with('a') && s.keep == Some(NOT_SAVED)), "se dice que no se puede devolver: {steps:?}");
        undo(&r.root, &r.store, &before, &after, &all(&steps)).unwrap();
        assert_eq!((r.read("Icon\r").as_deref(), r.read("\nsalto").as_deref()), (Some("uno\n"), Some("uno\n")));
    }

    #[test]
    fn lo_que_git_ignora_y_ha_cambiado_se_dice() {
        let Some(r) = Repo::new("ocultos") else { return };
        r.write(".gitignore", "*.log\ndist/\nviejo/\n");
        r.write("viejo/x", "x");
        r.write("quieto.log", "x");
        let before = r.take();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(hidden(&r.root, &r.store, &before, since).is_empty());
        r.write("viejo/dentro/y", "y");
        r.write("dist/bin", "x");
        r.write("sub/a.log", "x");
        assert_eq!(hidden(&r.root, &r.store, &before, since), ["dist/", "sub/a.log", "viejo/"]);
        assert!(r.again(&before).same(&before));
        // Junto a un fichero ignorado, uno nuevo que no lo está sí sale.
        r.write("sub/b.txt", "x");
        assert_eq!(before.changed(&r.again(&before)), ["sub/b.txt"]);
    }

    /// Un repo dentro de otro: no se guardan sus ficheros, así que no se ofrece devolverlos.
    #[test]
    fn un_repo_dentro_de_otro_se_conoce() {
        let Some(r) = Repo::new("dentro") else { return };
        r.write("otro/f.txt", "x");
        crate::tasks::git(&r.root.join("otro"), &["init", "-q"]).unwrap();
        let before = r.take();
        assert_eq!(before.repos().collect::<Vec<_>>(), ["otro"]);
        r.write("nuevo/f.txt", "x");
        crate::tasks::git(&r.root.join("nuevo"), &["init", "-q"]).unwrap();
        let after = r.again(&before);
        assert_eq!(plan(&before, &after, &after, &[], &[]).iter().map(|s| (s.path.as_str(), s.keep)).collect::<Vec<_>>(), [("nuevo/", Some(NOT_SAVED))]);
    }
}
