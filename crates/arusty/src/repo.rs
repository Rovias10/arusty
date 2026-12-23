//! Lo que dice git de las entradas de una carpeta, sin que pueda ejecutar nada de su repo, que puede ser un clon ajeno.
//!
//! No se usa `git status`: para saber si un fichero ha cambiado, lo pasa por los filtros de la configuración del repo
//! (`filter.*.clean`), que son programas. Aquí git solo lista su índice (`ls-files`) y lo compara con el último commit
//! (`diff-index --cached`), que no abre ningún fichero del disco. Si uno ha cambiado se ve por su tamaño y su fecha y, en la
//! duda, por la suma de su contenido tal cual (`hash-object --no-filters`). Los finales de línea que git cambia al guardar se
//! deshacen aquí; lo que pasaría por un programa queda como `Git::Unsure`.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Lo que dice git de una entrada, de menos a más importante.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Git {
    Ignored,
    New,
    /// Puede haber cambiado: no se ha podido comprobar.
    Unsure,
    Changed,
    Conflict,
}

/// Lo que dice git de las entradas de una carpeta.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Marks {
    /// La carpeta entera es nueva o está ignorada.
    all: Option<Git>,
    /// Por nombre. `true`: lo cambiado está dentro de esa carpeta.
    names: HashMap<String, (Git, bool)>,
    /// Hay un repo y no se le ha preguntado: por qué.
    pub refused: Option<&'static str>,
}

impl Marks {
    pub fn refused(why: &'static str) -> Marks {
        Marks { refused: Some(why), ..Default::default() }
    }

    pub fn of(&self, name: &str) -> Option<(Git, bool)> {
        self.names.get(name).copied().or(self.all.map(|g| (g, false)))
    }

    /// Entradas cambiadas, nuevas o en conflicto.
    pub fn changed(&self) -> usize {
        self.names.values().filter(|(g, _)| *g > Git::Ignored).count()
    }

    /// Apunta `git` en la entrada de la carpeta que lleva a `path` (con `/`; una carpeta entera acaba en `/`).
    fn add(&mut self, path: &[u8], git: Git) {
        if matches!(path, b"./" | b"") {
            self.all = Some(git);
            return;
        }
        let end = path.iter().position(|b| *b == b'/').unwrap_or(path.len());
        let inside = end + 1 < path.len();
        if inside && git == Git::Ignored {
            return;
        }
        // Algo nuevo dentro de una carpeta que git ya conoce la cambia.
        let git = if inside && git == Git::New { Git::Changed } else { git };
        let e = self.names.entry(String::from_utf8_lossy(&path[..end]).into_owned()).or_insert((git, inside));
        *e = (*e).max((git, inside));
    }
}

const LINKED: &str = "su .git no es una carpeta normal";
const FOREIGN: &str = "no es el repo de la sesión";
const UNREADABLE: &str = "git no ha contestado";

/// La carpeta del repo de `dir`: la primera hacia arriba que tiene un `.git`, que no se abre ni se sigue.
fn root_of(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|p| !p.as_os_str().is_empty() && std::fs::symlink_metadata(p.join(".git")).is_ok())
}

/// En Windows, un repo puede llevar a otra máquina por muchos caminos (`gitdir:`, `alternates`, `include.path`,
/// `core.worktree`…), y con ella irían las credenciales del usuario. Solo se mira el de la sesión, en el que su agente ya usa
/// git, y solo si su `.git` es una carpeta normal que no apunta a otra. En ese orden: de un repo ajeno no se lee nada.
fn check_windows(root: &Path, session: Option<&Path>) -> Result<(), &'static str> {
    if !session.is_some_and(|s| s.starts_with(root)) {
        return Err(FOREIGN);
    }
    let dot = root.join(".git");
    let there = |p: &str| std::fs::symlink_metadata(dot.join(p)).ok();
    if !std::fs::symlink_metadata(&dot).is_ok_and(|m| is_plain_dir(&m)) || there("commondir").is_some() || there("objects/info/alternates").is_some_and(|m| m.len() > 0 || !m.is_file()) {
        return Err(LINKED);
    }
    Ok(())
}

/// Una carpeta de verdad: ni un enlace ni, en Windows, otro punto de reanálisis.
fn is_plain_dir(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    m.is_dir()
}

/// La carpeta `.git` del repo de `dir`; `Ok(None)` si no hay repo. `session`: la carpeta de la sesión. E/S: en un hilo.
pub fn open(dir: &Path, session: Option<&Path>) -> Result<Option<PathBuf>, &'static str> {
    let Some(root) = root_of(dir) else { return Ok(None) };
    if cfg!(windows) {
        check_windows(root, session)?;
    }
    let out = crate::tasks::git_bytes(dir, &["rev-parse", "--absolute-git-dir"], None).map_err(|_| UNREADABLE)?;
    let line = out.strip_suffix(b"\n").unwrap_or(&out);
    Ok(Some(PathBuf::from(crate::plataforma::os_string_from_bytes(line.to_vec()))))
}

/// Un fichero del índice de git: su ruta desde la carpeta, y cómo era cuando git lo miró.
#[derive(PartialEq, Debug)]
struct Tracked<'a> {
    path: &'a [u8],
    hash: &'a [u8],
    file: bool,
    exec: bool,
    conflict: bool,
    /// Segundos y nanosegundos.
    mtime: (u64, u32),
    size: u64,
    /// El usuario le ha dicho a git que no lo mire (`skip-worktree`, `assume-unchanged`).
    skip: bool,
}

/// La salida de `ls-files -z --stage --debug`: `<modo> <suma> <etapa>\t<ruta>\0` y cinco líneas con sus datos. `None` si no
/// tiene esa forma: git avisa de que puede cambiar.
fn parse_index(mut out: &[u8]) -> Option<Vec<Tracked<'_>>> {
    let mut all = vec![];
    while !out.is_empty() {
        let end = memchr::memchr(0, out)?;
        let (head, rest) = (&out[..end], &out[end + 1..]);
        let tab = memchr::memchr(b'\t', head)?;
        let mut parts = head[..tab].split(|b| *b == b' ');
        let (mode, hash, stage) = (parts.next()?, parts.next()?, parts.next()?);
        let mut left = rest;
        let mut field = |name: &str| -> Option<&str> {
            let end = memchr::memchr(b'\n', left)?;
            let line = std::str::from_utf8(&left[..end]).ok()?;
            left = &left[end + 1..];
            line.trim_start().strip_prefix(name)?.strip_prefix(": ")
        };
        field("ctime")?;
        let (secs, nanos) = field("mtime")?.split_once(':')?;
        field("dev")?;
        field("uid")?;
        let (size, flags) = field("size")?.split_once("\tflags: ")?;
        let flags = u32::from_str_radix(flags, 16).ok()?;
        all.push(Tracked {
            path: &head[tab + 1..],
            hash,
            file: mode.starts_with(b"100"),
            exec: mode == b"100755",
            conflict: stage != b"0",
            mtime: (secs.parse().ok()?, nanos.parse().ok()?),
            size: size.parse().ok()?,
            skip: flags & (0x4000_0000 | 0x8000) != 0,
        });
        out = left;
    }
    Some(all)
}

/// Lo que se ve de un fichero sin abrirlo.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Seen {
    Same,
    Changed,
    /// Mismo tamaño y otra fecha: hay que leerlo.
    Unsure,
}

fn compare(t: &Tracked, meta: Option<&std::fs::Metadata>) -> Seen {
    // Windows deja un enlace como un fichero con su destino dentro.
    let Some(m) = meta.filter(|m| m.is_file() == t.file || cfg!(windows)) else { return Seen::Changed };
    let mtime = m.modified().ok().and_then(|x| x.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
    // Git guarda el tamaño en 32 bits.
    let same_size = m.len() & 0xffff_ffff == t.size;
    // Un git sin nanosegundos apunta un 0.
    if same_size && mtime.0 == t.mtime.0 && (t.mtime.1 == 0 || mtime.1 == t.mtime.1) {
        Seen::Same
    } else if same_size || t.size == 0 {
        // Git apunta un 0 en los ficheros que escribió en el mismo instante que su índice.
        Seen::Unsure
    } else {
        Seen::Changed
    }
}

/// El dueño puede ejecutar `m`, que es lo único que mira git.
fn is_exec(m: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o100 != 0;
    #[cfg(windows)]
    {
        let _ = m;
        false
    }
}

/// Ruta de git (con `/`) dentro de `dir`. `None` si no se queda dentro.
fn inside(dir: &Path, path: &[u8]) -> Option<PathBuf> {
    let rel = PathBuf::from(crate::plataforma::os_string_from_bytes(path.to_vec()));
    rel.components().all(|c| matches!(c, Component::Normal(_))).then(|| dir.join(rel))
}

/// Bytes que se leen como mucho en cada vuelta para salir de dudas. Lo que no cabe queda como `Git::Unsure`.
const HASH_MAX: u64 = 64 << 20;

/// Lo ya leído para salir de dudas: por ruta, con qué fecha y tamaño y qué se vio (`None`: no ha cambiado).
pub type Known = HashMap<Vec<u8>, (Option<SystemTime>, u64, Option<Git>)>;

/// Las marcas de `dir`, una carpeta de un repo que ha dado `open`. E/S: en un hilo.
pub fn marks(dir: &Path, known: &mut Known) -> Marks {
    read(dir, known).unwrap_or(Marks::refused(UNREADABLE))
}

fn read(dir: &Path, known: &mut Known) -> Option<Marks> {
    let git = |args: &[&str]| crate::tasks::git_bytes(dir, args, None);
    let mut marks = Marks::default();
    let index = git(&["ls-files", "-z", "--stage", "--debug", "--", "."]).ok()?;
    let index = parse_index(&index)?;
    // Las carpetas por las que se pasa: detrás de un enlace ya no es el repo, y puede ser otra máquina.
    let mut real: HashMap<PathBuf, bool> = HashMap::from([(dir.to_path_buf(), true)]);
    let (mut unsure, mut modes) = (vec![], vec![]);
    let mut left = HASH_MAX;
    for t in &index {
        if t.conflict {
            marks.add(t.path, Git::Conflict);
            continue;
        }
        let Some(path) = inside(dir, t.path).filter(|_| !t.skip) else { continue };
        let there = path.parent().is_some_and(|p| is_real(p, &mut real));
        let meta = if there { std::fs::symlink_metadata(&path).ok() } else { None };
        // Un submódulo es una carpeta: sus cambios son suyos.
        if meta.as_ref().is_some_and(|m| m.is_dir()) && !t.file {
            continue;
        }
        if cfg!(unix) && t.file && meta.as_ref().is_some_and(|m| m.is_file() && is_exec(m) != t.exec) {
            modes.push(t.path);
        }
        match (compare(t, meta.as_ref()), meta) {
            (Seen::Changed, _) => marks.add(t.path, Git::Changed),
            (Seen::Unsure, Some(m)) => match known.get(t.path) {
                Some((at, size, what)) if *at == m.modified().ok() && *size == m.len() => what.iter().for_each(|&g| marks.add(t.path, g)),
                _ if m.len() <= left => {
                    left -= m.len();
                    unsure.push((t, m));
                }
                _ => marks.add(t.path, Git::Unsure),
            },
            _ => {}
        }
    }
    hash(dir, &unsure, known, &mut marks);
    // En un disco sin permisos de Unix, git apunta que no los mira.
    if !modes.is_empty() && !git(&["config", "--type=bool", "core.fileMode"]).is_ok_and(|v| v.starts_with(b"false")) {
        modes.into_iter().for_each(|p| marks.add(p, Git::Changed));
    }
    // Lo que ya está en el índice y no en el último commit. Sin commits, todo es nuevo.
    match git(&["diff-index", "--cached", "--name-status", "-z", "--no-renames", "--relative", "--ignore-submodules=all", "HEAD", "--", "."]) {
        Ok(out) => {
            let mut parts = out.split(|b| *b == 0).filter(|p| !p.is_empty());
            while let (Some(code), Some(path)) = (parts.next(), parts.next()) {
                marks.add(path, if code == b"A" { Git::New } else { Git::Changed });
            }
        }
        Err(_) if git(&["rev-parse", "-q", "--verify", "HEAD"]).is_ok() => return None,
        Err(_) => index.iter().for_each(|t| marks.add(t.path, Git::New)),
    }
    let others = git(&["ls-files", "-z", "-o", "--exclude-standard", "--directory", "--no-empty-directory", "--", "."]).ok()?;
    others.split(|b| *b == 0).filter(|p| !p.is_empty()).for_each(|p| marks.add(p, Git::New));
    match git(&["ls-files", "-z", "-o", "-i", "--exclude-standard", "--directory", "--", "."]) {
        Ok(out) => out.split(|b| *b == 0).filter(|p| !p.is_empty()).for_each(|p| marks.add(p, Git::Ignored)),
        // Falla dentro de una subcarpeta de una carpeta ignorada.
        Err(_) if git(&["check-ignore", "-q", "--", "."]).is_ok() => marks.all = Some(Git::Ignored),
        Err(_) => {}
    }
    Some(marks)
}

/// Ninguna carpeta desde la que se mira hasta `p` es un enlace.
fn is_real(p: &Path, real: &mut HashMap<PathBuf, bool>) -> bool {
    if let Some(&r) = real.get(p) {
        return r;
    }
    let r = p.parent().is_some_and(|up| is_real(up, real)) && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    real.insert(p.to_path_buf(), r);
    r
}

/// Compara con el índice el contenido de los ficheros dudosos, tal cual está en el disco.
fn hash(dir: &Path, unsure: &[(&Tracked, std::fs::Metadata)], known: &mut Known, marks: &mut Marks) {
    // Rutas enteras: git las cuenta desde la raíz del repo, no desde `dir`.
    let full = |t: &Tracked| inside(dir, t.path).map(|p| p.into_os_string().into_encoded_bytes()).unwrap_or_default();
    // Cada línea de la entrada es una ruta: un salto la parte en dos y git recorta un `\r` final, y abriría otro fichero.
    let mut ask_later = vec![];
    let mut learn = |t: &Tracked, m: &std::fs::Metadata, what: Option<Git>| {
        known.insert(t.path.to_vec(), (m.modified().ok(), m.len(), what));
        what.iter().for_each(|&g| marks.add(t.path, g));
    };
    let (links, files): (Vec<_>, Vec<_>) = unsure.iter().partition(|(t, _)| !t.file);
    let (odd, ask): (Vec<_>, Vec<_>) = files.into_iter().partition(|(t, _)| full(t).iter().any(u8::is_ascii_control));
    odd.iter().for_each(|(t, m)| learn(t, m, Some(Git::Unsure)));
    let mut differ = vec![];
    if !ask.is_empty() {
        let input = ask.iter().flat_map(|(t, _)| [full(t), b"\n".to_vec()].concat()).collect();
        match crate::tasks::git_bytes(dir, &["hash-object", "--no-filters", "--stdin-paths"], Some(input)) {
            Ok(out) => {
                for (f, sum) in ask.into_iter().zip(out.split(|b| *b == b'\n')) {
                    if sum == f.0.hash { learn(f.0, &f.1, None) } else { differ.push(f) }
                }
            }
            // Un fichero que acaba de desaparecer, o uno que no se acaba de leer: hasta la vuelta siguiente no se sabe.
            Err(_) => ask_later = ask,
        }
    }
    // Lo que git guardaría de cada uno: el destino de un enlace, o el texto con sus finales de línea.
    let mut stored = vec![];
    for (t, m) in links {
        let to = inside(dir, t.path).and_then(|p| if m.is_file() { crate::viewer::read_up_to(&p, HASH_MAX).ok() } else { Some(std::fs::read_link(p).ok()?.into_os_string().into_encoded_bytes()) });
        stored.push((t, m, to.unwrap_or_default()));
    }
    for ((t, m), programs) in differ.iter().zip(converted(dir, &differ)) {
        if programs {
            learn(t, m, Some(Git::Unsure));
            continue;
        }
        let text = inside(dir, t.path).and_then(|p| crate::viewer::read_up_to(&p, HASH_MAX).ok()).unwrap_or_default();
        let unix = unix_lines(&text);
        if unix.len() == text.len() { learn(t, m, Some(Git::Changed)) } else { stored.push((t, m, unix)) }
    }
    let same = same_as_stored(dir, &stored.iter().map(|(t, _, c)| (t.hash, c.as_slice())).collect::<Vec<_>>());
    for ((t, m, _), same) in stored.iter().zip(same) {
        // Mismo tamaño que cuando git lo miró y mismo texto sin los `\r`: git los quita. Sin ese tamaño no se sabe si los quita.
        learn(t, m, if !same { Some(Git::Changed) } else if t.size == 0 && t.file { Some(Git::Unsure) } else { None });
    }
    ask_later.iter().for_each(|(t, _)| marks.add(t.path, Git::Unsure));
}

/// `text` con los saltos de línea de Unix.
fn unix_lines(text: &[u8]) -> Vec<u8> {
    text.iter().enumerate().filter(|&(i, b)| *b != b'\r' || text.get(i + 1) != Some(&b'\n')).map(|(_, b)| *b).collect()
}

/// De cada fichero, si git lo cambia al guardarlo con algo más que los finales de línea: un programa del repo (LFS también lo
/// es), que no se ejecuta, u otra codificación.
fn converted(dir: &Path, files: &[&(&Tracked, std::fs::Metadata)]) -> Vec<bool> {
    const ATTRS: [&str; 3] = ["filter", "ident", "working-tree-encoding"];
    if files.is_empty() {
        return vec![];
    }
    let input = files.iter().flat_map(|(t, _)| [t.path, b"\0"].concat()).collect();
    let Ok(out) = crate::tasks::git_bytes(dir, &[&["check-attr", "-z", "--stdin"][..], &ATTRS].concat(), Some(input)) else {
        return vec![true; files.len()];
    };
    // Por cada fichero y atributo, tres campos: ruta, atributo y valor.
    let values: Vec<bool> = out.split(|b| *b == 0).skip(2).step_by(3).map(|v| v != b"unspecified" && v != b"unset").collect();
    (0..files.len()).map(|i| values.get(i * ATTRS.len()..(i + 1) * ATTRS.len()).is_none_or(|v| v.contains(&true))).collect()
}

/// Si cada contenido es el que git tiene guardado con esa suma.
fn same_as_stored(dir: &Path, files: &[(&[u8], &[u8])]) -> Vec<bool> {
    let ask = |which: &[usize], how: &str| {
        let input = which.iter().flat_map(|&i| [files[i].0, b"\n"].concat()).collect();
        if which.is_empty() { Ok(vec![]) } else { crate::tasks::git_bytes(dir, &["cat-file", how], Some(input)) }
    };
    let mut same = vec![false; files.len()];
    // Primero lo que ocupan: solo se trae lo que mide lo mismo.
    let all: Vec<usize> = (0..files.len()).collect();
    let sizes = ask(&all, "--batch-check=%(objectsize)").unwrap_or_default();
    let sizes = sizes.split(|b| *b == b'\n').map(|l| std::str::from_utf8(l).ok()?.parse::<usize>().ok());
    let fit: Vec<usize> = all.into_iter().zip(sizes).filter(|&(i, n)| n == Some(files[i].1.len())).map(|(i, _)| i).collect();
    let out = ask(&fit, "--batch=").unwrap_or_default();
    // Cada uno llega entre dos saltos de línea.
    let mut left = &out[..];
    for i in fit {
        let n = files[i].1.len();
        let Some(body) = left.get(1..n + 1) else { break };
        same[i] = body == files[i].1;
        left = left.get(n + 2..).unwrap_or_default();
    }
    same
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arusty-repo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        crate::tasks::git(dir, args).unwrap()
    }

    const WHO: [&str; 8] = ["-c", "user.name=a", "-c", "user.email=a@example.com", "-c", "commit.gpgsign=false", "commit", "-qm"];

    fn commit(dir: &Path) {
        git(dir, &["add", "-A"]);
        git(dir, &[&WHO[..], &["x"]].concat());
    }

    fn see(dir: &Path) -> Marks {
        assert!(open(dir, Some(dir)).unwrap().is_some());
        marks(dir, &mut Known::new())
    }

    #[test]
    fn dice_lo_mismo_que_git_status() {
        // Wine no tiene git. En el CI, si falta, falla.
        if crate::plataforma::find_program("git").is_none() && std::env::var_os("GITHUB_ACTIONS").is_none() {
            eprintln!("sin git: no se comprueba");
            return;
        }
        let dir = tmp("estado");
        git(&dir, &["init", "-q"]);
        for d in ["src/ui", "docs", "target/debug"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["igual.txt", "tocado.txt", "cambiado.txt", "crece.txt", "borrado.txt", "src/ui/a.rs", "docs/a.md"] {
            std::fs::write(dir.join(f), "uno\n").unwrap();
        }
        assert_eq!(see(&dir).of("igual.txt"), Some((Git::New, false)), "sin ningún commit todo es nuevo");
        std::fs::write(dir.join(".gitignore"), "target/\n*.log\n").unwrap();
        commit(&dir);
        let later = |f: &str| std::fs::File::options().write(true).open(dir.join(f)).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        for (f, text) in [("tocado.txt", "uno\n"), ("cambiado.txt", "dos\n"), ("crece.txt", "uno y dos\n"), ("src/ui/a.rs", "dos\n"), ("docs/nuevo.md", "x"), ("nuevo.txt", "x"), ("x.log", "x"), ("target/debug/x", "x"), ("puesto.txt", "x")] {
            std::fs::write(dir.join(f), text).unwrap();
            later(f);
        }
        std::fs::remove_file(dir.join("borrado.txt")).unwrap();
        git(&dir, &["add", "puesto.txt"]);
        let m = see(&dir);
        assert_eq!((m.of("igual.txt"), m.of("tocado.txt")), (None, None), "otra fecha y el mismo contenido no es un cambio");
        assert_eq!((m.of("cambiado.txt"), m.of("crece.txt")), (Some((Git::Changed, false)), Some((Git::Changed, false))));
        assert_eq!((m.of("src"), m.of("docs")), (Some((Git::Changed, true)), Some((Git::Changed, true))));
        assert_eq!((m.of("nuevo.txt"), m.of("puesto.txt")), (Some((Git::New, false)), Some((Git::New, false))));
        assert_eq!((m.of("x.log"), m.of("target")), (Some((Git::Ignored, false)), Some((Git::Ignored, false))));
        for d in ["target", "target/debug"] {
            assert_eq!(see(&dir.join(d)).of("x"), Some((Git::Ignored, false)), "{d}: dentro de una carpeta ignorada todo lo está");
        }
        assert_eq!(see(&dir.join("src")).of("ui"), Some((Git::Changed, true)));
        // Un conflicto.
        git(&dir, &["checkout", "-q", "-f", "HEAD"]);
        git(&dir, &["checkout", "-q", "-b", "otra"]);
        std::fs::write(dir.join("igual.txt"), "de otra\n").unwrap();
        commit(&dir);
        git(&dir, &["checkout", "-q", "-"]);
        std::fs::write(dir.join("igual.txt"), "de esta rama\n").unwrap();
        commit(&dir);
        assert!(crate::tasks::git(&dir, &["-c", "user.name=a", "-c", "user.email=a@example.com", "merge", "otra"]).is_err());
        assert_eq!(see(&dir).of("igual.txt"), Some((Git::Conflict, false)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Un repo ajeno puede poner en su configuración un filtro, que es un programa, con cualquier nombre y en cualquier sitio.
    /// Cada caso se comprueba también con `git status`, que sí lo ejecuta: así se sabe que la trampa funciona.
    #[cfg(unix)]
    #[test]
    fn mirar_un_repo_ajeno_no_ejecuta_ningun_filtro() {
        let base = tmp("filtros");
        let cases: [(&str, &[u8], bool); 7] = [
            ("normal", b"malo", true),
            ("bytes", b"mal\xff\xfeo", true),
            ("mayusculas", b"MaLo", true),
            ("puntos", b"a.b=c.d", true),
            // No cabe en `.gitattributes`: ningún fichero puede usarlo, y no debe confundir a nadie.
            ("salto", b"a\\nb", false),
            ("incluido", b"malo", true),
            ("worktree", b"malo", true),
        ];
        for (case, name, runs) in cases {
            let dir = base.join(case);
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            let mark = base.join(format!("ejecutado-{case}"));
            git(&dir, &["init", "-q"]);
            for f in ["a.txt", "sub/b.txt"] {
                std::fs::write(dir.join(f), "uno\n").unwrap();
            }
            std::fs::write(dir.join(".gitattributes"), [b"*.txt filter=", name, b"\n"].concat()).unwrap();
            commit(&dir);
            let order = format!("touch {}; cat", mark.display());
            let trap = [b"[filter \"", name, b"\"]\n\tclean = \"", order.as_bytes(), b"\"\n\tprocess = \"", order.as_bytes(), b"\"\n\trequired = true\n"].concat();
            let append = |f: &str, text: &[u8]| {
                let old = std::fs::read(dir.join(".git").join(f)).unwrap_or_default();
                std::fs::write(dir.join(".git").join(f), [old, text.to_vec()].concat()).unwrap();
            };
            match case {
                "incluido" => {
                    append("otra", &trap);
                    append("config", b"[include]\n\tpath = otra\n");
                }
                "worktree" => {
                    append("config", b"[extensions]\n\tworktreeConfig = true\n");
                    append("config.worktree", &trap);
                }
                _ => append("config", &trap),
            }
            // Otro contenido del mismo tamaño y otra fecha: hay que mirar dentro.
            for f in ["a.txt", "sub/b.txt"] {
                std::fs::write(dir.join(f), "dos\n").unwrap();
                std::fs::File::options().write(true).open(dir.join(f)).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
            }
            let m = see(&dir);
            assert_eq!((m.of("a.txt"), m.of("sub")), (Some((Git::Unsure, false)), Some((Git::Unsure, true))), "{case}: sin ejecutarlo no se sabe");
            assert!(!mark.exists(), "{case}: se ejecutó el filtro");
            let _ = crate::tasks::git_read(&dir, &["status", "--porcelain"]);
            assert_eq!(mark.exists(), runs, "{case}: la trampa no es la que se cree");
        }
        let _ = std::fs::remove_dir_all(base);
    }

    /// Un submódulo tiene su propia configuración: ni se entra en él ni se ejecuta lo suyo.
    #[cfg(unix)]
    #[test]
    fn mirar_un_repo_no_ejecuta_los_filtros_de_sus_submodulos() {
        let dir = tmp("submodulo");
        let (sub, mark) = (dir.join("sub"), dir.with_extension("ejecutado"));
        let _ = std::fs::remove_file(&mark);
        std::fs::create_dir_all(&sub).unwrap();
        git(&dir, &["init", "-q"]);
        git(&sub, &["init", "-q"]);
        std::fs::write(sub.join("a.txt"), "uno\n").unwrap();
        std::fs::write(sub.join(".gitattributes"), "* filter=malo\n").unwrap();
        commit(&sub);
        commit(&dir);
        git(&sub, &["config", "filter.malo.clean", &format!("touch {}; cat", mark.display())]);
        std::fs::write(sub.join("a.txt"), "dos\n").unwrap();
        std::fs::File::options().write(true).open(sub.join("a.txt")).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(see(&dir).of("sub"), None);
        assert_eq!(see(&sub).of("a.txt"), Some((Git::Unsure, false)), "y al entrar en él, tampoco");
        assert!(!mark.exists());
        let _ = crate::tasks::git_read(&dir, &["status", "--porcelain"]);
        assert!(mark.exists(), "la trampa no es la que se cree");
        let _ = std::fs::remove_file(mark);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Las reglas de Windows, probadas también aquí. Lo primero es de quién es el repo: del de otro no se mira ni el `.git`.
    #[test]
    fn en_windows_solo_el_repo_de_la_sesion_y_con_un_git_normal() {
        let dir = tmp("windows");
        let (dot, sub) = (dir.join(".git"), dir.join("crates"));
        std::fs::create_dir_all(dot.join("objects/info")).unwrap();
        assert_eq!(root_of(&sub), Some(dir.as_path()));
        let sees = || check_windows(&dir, Some(&sub));
        assert_eq!(sees(), Ok(()));
        assert_eq!((check_windows(&dir, None), check_windows(&dir, Some(Path::new("/otro")))), (Err(FOREIGN), Err(FOREIGN)));
        std::fs::write(dot.join("objects/info/alternates"), "").unwrap();
        assert_eq!(sees(), Ok(()), "vacío no apunta a nada");
        std::fs::write(dot.join("objects/info/alternates"), "//servidor/x\n").unwrap();
        assert_eq!(sees(), Err(LINKED));
        std::fs::remove_file(dot.join("objects/info/alternates")).unwrap();
        std::fs::write(dot.join("commondir"), "..").unwrap();
        assert_eq!(sees(), Err(LINKED));
        std::fs::rename(&dot, dir.join("real")).unwrap();
        std::fs::write(&dot, "gitdir: //servidor/x\n").unwrap();
        assert_eq!(sees(), Err(LINKED), "un .git que es un fichero");
        assert_eq!(check_windows(&dir, None), Err(FOREIGN), "de quién es va antes de cómo es");
        #[cfg(unix)]
        {
            std::fs::remove_file(dir.join("real/commondir")).unwrap();
            std::fs::remove_file(&dot).unwrap();
            std::os::unix::fs::symlink(dir.join("real"), &dot).unwrap();
            assert_eq!(sees(), Err(LINKED));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// En Linux, un worktree (su `.git` es un fichero y tiene `commondir`) se ve como cualquier repo.
    #[cfg(unix)]
    #[test]
    fn un_worktree_tiene_sus_marcas() {
        let base = tmp("worktree");
        let (repo, tree) = (base.join("repo"), base.join("arbol"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "uno\n").unwrap();
        commit(&repo);
        git(&repo, &["worktree", "add", "-q", "-b", "otra", tree.to_str().unwrap()]);
        assert!(tree.join(".git").is_file());
        std::fs::write(tree.join("a.txt"), "uno y dos\n").unwrap();
        std::fs::write(tree.join("nuevo.txt"), "").unwrap();
        // Sin sesión también.
        let gitdir = open(&tree, None).unwrap().unwrap();
        assert!(gitdir.join("index").is_file(), "su índice, para saber cuándo cambia: {gitdir:?}");
        let m = see(&tree);
        assert_eq!((m.of("a.txt"), m.of("nuevo.txt")), (Some((Git::Changed, false)), Some((Git::New, false))));
        assert_eq!(see(&repo).of("a.txt"), None);
        let _ = std::fs::remove_dir_all(base);
    }

    /// Git recorta el `\r` del final de una línea: `a.txt\r` abriría `a.txt`, que aquí es una tubería en la que nadie escribe.
    #[cfg(unix)]
    #[test]
    fn un_nombre_con_caracteres_de_control_no_se_manda_a_git() {
        let dir = tmp("control");
        git(&dir, &["init", "-q"]);
        for f in ["a.txt\r", "b\nc", "d.txt"] {
            std::fs::write(dir.join(f), "uno\n").unwrap();
        }
        commit(&dir);
        assert!(std::process::Command::new("mkfifo").arg(dir.join("a.txt")).status().unwrap().success());
        for f in ["a.txt\r", "b\nc", "d.txt"] {
            std::fs::File::options().write(true).open(dir.join(f)).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        }
        let start = std::time::Instant::now();
        let m = see(&dir);
        assert_eq!((m.of("a.txt\r"), m.of("b\nc"), m.of("d.txt")), (Some((Git::Unsure, false)), Some((Git::Unsure, false)), None));
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Casos en los que el contenido del disco no es, byte a byte, el que guarda git, o en los que cambia otra cosa.
    #[cfg(unix)]
    #[test]
    fn los_casos_raros_dicen_lo_mismo_que_git_status() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tmp("raros");
        git(&dir, &["init", "-q"]);
        git(&dir, &["config", "core.autocrlf", "true"]);
        git(&dir, &["config", "filter.puntero.clean", "echo puntero"]);
        std::fs::write(dir.join(".gitattributes"), "*.bin filter=puntero -text\n").unwrap();
        for f in ["v1", "v2"] {
            symlink("version-1", dir.join(f)).unwrap();
        }
        for f in ["igual.txt", "cambia.txt", "permiso.sh", "nomirar.txt", "aenlace.txt", "acarpeta.txt", "viejo.txt"] {
            std::fs::write(dir.join(f), "uno\r\ndos\r\n").unwrap();
        }
        std::fs::write(dir.join("grande.bin"), "contenido de verdad").unwrap();
        std::fs::write(dir.join("crece.bin"), "contenido de verdad").unwrap();
        commit(&dir);
        // Otra vuelta del índice con los ficheros ya quietos: sin tamaños a 0.
        std::thread::sleep(std::time::Duration::from_millis(20));
        git(&dir, &["update-index", "--refresh"]);
        std::fs::write(dir.join("cambia.txt"), "uno\r\nDOS\r\n").unwrap();
        std::fs::write(dir.join("crece.bin"), "contenido de verdad y más").unwrap();
        std::fs::write(dir.join("nomirar.txt"), "otra cosa").unwrap();
        git(&dir, &["update-index", "--skip-worktree", "nomirar.txt"]);
        for f in ["igual.txt", "cambia.txt", "grande.bin"] {
            std::fs::File::options().write(true).open(dir.join(f)).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        }
        for (f, to) in [("v1", "version-1"), ("v2", "version-2")] {
            std::fs::remove_file(dir.join(f)).unwrap();
            symlink(to, dir.join(f)).unwrap();
        }
        std::fs::set_permissions(dir.join("permiso.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_file(dir.join("aenlace.txt")).unwrap();
        symlink("igual.txt", dir.join("aenlace.txt")).unwrap();
        std::fs::remove_file(dir.join("acarpeta.txt")).unwrap();
        std::fs::create_dir(dir.join("acarpeta.txt")).unwrap();
        git(&dir, &["mv", "viejo.txt", "renombrado.txt"]);
        let m = see(&dir);
        let status = git(&dir, &["status", "--porcelain"]);
        let changed = Some((Git::Changed, false));
        assert_eq!((m.of("igual.txt"), m.of("cambia.txt")), (None, changed), "finales de línea\n{status}");
        assert_eq!((m.of("grande.bin"), m.of("crece.bin")), (Some((Git::Unsure, false)), changed), "con un filtro no se puede saber\n{status}");
        assert_eq!((m.of("permiso.sh"), m.of("nomirar.txt")), (changed, None), "{status}");
        assert_eq!((m.of("aenlace.txt"), m.of("acarpeta.txt")), (changed, changed), "{status}");
        assert_eq!((m.of("v1"), m.of("v2")), (None, changed), "un enlace a otro sitio, del mismo largo\n{status}");
        assert_eq!(m.of("renombrado.txt"), Some((Git::New, false)), "{status}");
        git(&dir, &["config", "core.fileMode", "false"]);
        assert_eq!(see(&dir).of("permiso.sh"), None, "un disco sin permisos");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Sin poder comparar con el último commit no se sabe nada: decir que todo es nuevo es inventárselo.
    #[cfg(unix)]
    #[test]
    fn un_commit_que_no_se_puede_leer_no_hace_nuevo_todo() {
        let dir = tmp("sin-arbol");
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        commit(&dir);
        let tree = git(&dir, &["rev-parse", "HEAD^{tree}"]);
        let tree = tree.trim();
        let object = dir.join(".git/objects").join(&tree[..2]).join(&tree[2..]);
        std::fs::remove_file(object).unwrap();
        let m = see(&dir);
        assert_eq!((m.of("a.txt"), m.refused), (None, Some(UNREADABLE)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Git guarda el tamaño en 32 bits.
    #[cfg(unix)]
    #[test]
    fn un_fichero_de_mas_de_4_gb_no_ha_cambiado() {
        use std::os::unix::fs::MetadataExt;
        let dir = tmp("enorme");
        let f = std::fs::File::create(dir.join("x")).unwrap();
        f.set_len((4 << 30) + 10).unwrap();
        let m = f.metadata().unwrap();
        let t = Tracked { path: b"x", hash: b"", file: true, exec: false, conflict: false, mtime: (m.mtime() as u64, m.mtime_nsec() as u32), size: 10, skip: false };
        assert_eq!(compare(&t, Some(&m)), Seen::Same);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn el_indice_con_otra_forma_no_se_inventa() {
        let ok = b"100644 abc 0\ta b.rs\0  ctime: 1:2\n  mtime: 3:4\n  dev: 5\tino: 6\n  uid: 7\tgid: 8\n  size: 9\tflags: 0\n";
        let all = parse_index(ok).unwrap();
        assert_eq!((all[0].path, all[0].hash, all[0].mtime, all[0].size, all[0].skip), (&b"a b.rs"[..], &b"abc"[..], (3, 4), 9, false));
        assert_eq!(parse_index(b"100644 abc 0\ta.rs\0  otra: 1\n"), None);
        assert_eq!(parse_index(b""), Some(vec![]));
        assert_eq!((inside(Path::new("/r"), b"../x"), inside(Path::new("/r"), b"/etc/x")), (None, None));
    }
}
