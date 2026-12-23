//! Lo que el explorador sabe de una carpeta, sin egui: sus entradas y su orden, lo que dice git, lo que ha cambiado la
//! sesión y las partes de su ruta. Todo lo que toca el disco va en los hilos de `watch` y `load_touched`.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use crate::repo::Marks;

/// Entradas que se leen de una carpeta como mucho.
const MAX_ENTRIES: usize = 200_000;
/// Cada cuánto se mira si ha cambiado la carpeta que se ve, y la parte del tiempo que se puede ir en releerla.
const POLL: Duration = Duration::from_secs(2);
const POLL_SHARE: u32 = 200;
/// Lo mismo para git, y cada cuánto se le pregunta aunque nada diga que algo ha cambiado.
const GIT_SHARE: u32 = 20;
const GIT_EVERY: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub name: String,
    /// El nombre en el disco, si no es UTF-8.
    raw: Option<OsString>,
    /// `fold` del nombre: con esto se ordena y se filtra.
    pub key: String,
    /// Es una carpeta o un enlace a una.
    pub dir: bool,
    pub link: bool,
    pub exec: bool,
    pub hidden: bool,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

impl Entry {
    pub fn path(&self, dir: &Path) -> PathBuf {
        match &self.raw {
            Some(raw) => dir.join(raw),
            None => dir.join(&self.name),
        }
    }

    pub fn ext(&self) -> &str {
        ext_of(&self.key)
    }

    #[cfg(test)]
    pub fn test(name: &str, dir: bool) -> Entry {
        Entry { name: name.into(), raw: None, key: fold(name), dir, link: false, exec: false, hidden: name.starts_with('.'), size: 0, mtime: None }
    }
}

/// La extensión de un nombre, sin el punto; vacía si no tiene.
pub fn ext_of(name: &str) -> &str {
    name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or("", |(_, e)| e)
}

/// `s` en minúsculas y sin tildes: «Canción» se encuentra con `cancion` y va con la `c`, no detrás de la `z`.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ç' => 'c',
            c => c,
        })
        // macOS escribe la tilde como un carácter aparte.
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect()
}

/// Orden de dos nombres (ya con `fold`) con las cifras por su valor: `foto2` va antes que `foto10`.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    loop {
        let (Some(&p), Some(&q)) = (x.first(), y.first()) else { return x.len().cmp(&y.len()) };
        if p.is_ascii_digit() && q.is_ascii_digit() {
            let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
            let ((m, xs), (n, ys)) = (x.split_at(digits(x)), y.split_at(digits(y)));
            let value = |s: &'_ [u8]| s.iter().take_while(|&&c| c == b'0').count();
            let (m0, n0) = (&m[value(m)..], &n[value(n)..]);
            let by = m0.len().cmp(&n0.len()).then_with(|| m0.cmp(n0)).then_with(|| m.len().cmp(&n.len()));
            if by != Ordering::Equal {
                return by;
            }
            (x, y) = (xs, ys);
        } else if p != q {
            return p.cmp(&q);
        } else {
            (x, y) = (&x[1..], &y[1..]);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum By {
    Name,
    Kind,
    Size,
    Date,
}

/// Por qué se ordena. Sin `rev`: nombres de la A a la Z, lo más grande y lo más reciente primero.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sort {
    pub by: By,
    pub rev: bool,
}

/// Las carpetas van siempre delante. A igualdad, por nombre.
pub fn sort_entries(entries: &mut [Entry], sort: Sort) {
    entries.sort_by(|a, b| {
        let name = || natural(&a.key, &b.key).then_with(|| a.name.cmp(&b.name));
        let by = match sort.by {
            By::Name => Ordering::Equal,
            By::Kind => a.ext().cmp(b.ext()),
            // El tamaño de una carpeta no es el de lo que lleva dentro: por tamaño, las carpetas van por nombre.
            By::Size if a.dir => Ordering::Equal,
            By::Size => b.size.cmp(&a.size),
            By::Date => b.mtime.cmp(&a.mtime),
        };
        let by = if by == Ordering::Equal && sort.by != By::Name { return b.dir.cmp(&a.dir).then_with(name) } else { by.then_with(name) };
        b.dir.cmp(&a.dir).then(if sort.rev { by.reverse() } else { by })
    });
}

#[derive(PartialEq, Debug)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Hay más de `MAX_ENTRIES`.
    pub cut: bool,
}

/// Lee `dir`. En Windows, la ruta vacía es la lista de unidades.
pub fn read(dir: &Path, sort: Sort) -> Result<Listing, String> {
    #[cfg(windows)]
    if dir.as_os_str().is_empty() {
        return Ok(Listing { entries: drives(), cut: false });
    }
    let mut out = Listing { entries: vec![], cut: false };
    for e in std::fs::read_dir(dir).map_err(|e| why(&e))?.flatten() {
        if out.entries.len() == MAX_ENTRIES {
            out.cut = true;
            break;
        }
        out.entries.push(entry(&e));
    }
    sort_entries(&mut out.entries, sort);
    Ok(out)
}

/// Por qué no se puede leer una carpeta o un fichero.
pub fn why(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "Ya no existe.".into(),
        std::io::ErrorKind::PermissionDenied => "No tienes permiso para leerlo.".into(),
        std::io::ErrorKind::NotADirectory => "No es una carpeta.".into(),
        _ => e.to_string(),
    }
}

fn entry(e: &std::fs::DirEntry) -> Entry {
    let os = e.file_name();
    let name = os.to_string_lossy().into_owned();
    let raw = (os.to_str().is_none()).then_some(os);
    let link = e.file_type().is_ok_and(|t| t.is_symlink());
    // Un enlace cuenta como lo que hay al otro lado; uno roto, como un fichero.
    let meta = if link { followed(e) } else { e.metadata().ok() };
    let dir = meta.as_ref().is_some_and(|m| m.is_dir()) || (link && link_to_dir(e));
    Entry {
        key: fold(&name),
        hidden: name.starts_with('.') || meta.as_ref().is_some_and(hidden),
        exec: !dir && meta.as_ref().is_some_and(exec),
        size: meta.as_ref().map_or(0, |m| m.len()),
        mtime: meta.and_then(|m| m.modified().ok()),
        name,
        raw,
        dir,
        link,
    }
}

#[cfg(unix)]
fn followed(e: &std::fs::DirEntry) -> Option<std::fs::Metadata> {
    std::fs::metadata(e.path()).ok()
}

/// En Windows un enlace no se sigue sin un clic: puede llevar a otra máquina (`plataforma::may_check_on_disk`).
#[cfg(windows)]
fn followed(e: &std::fs::DirEntry) -> Option<std::fs::Metadata> {
    e.metadata().ok()
}

#[cfg(unix)]
fn link_to_dir(_: &std::fs::DirEntry) -> bool {
    false
}

#[cfg(windows)]
fn link_to_dir(e: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::FileTypeExt;
    e.file_type().is_ok_and(|t| t.is_symlink_dir())
}

#[cfg(unix)]
fn exec(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.is_file() && m.permissions().mode() & 0o111 != 0
}

#[cfg(windows)]
fn exec(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn hidden(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn hidden(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 2;
    m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

/// Las unidades que hay, sin mirar dentro: una de red que no contesta no para la lista.
#[cfg(windows)]
fn drives() -> Vec<Entry> {
    // SAFETY: no recibe punteros; devuelve un bit por letra.
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let name = format!("{}:\\", (b'A' + i) as char);
            Entry { key: fold(&name), name, raw: None, dir: true, link: false, exec: false, hidden: false, size: 0, mtime: None }
        })
        .collect()
}

/// La carpeta de encima. En Windows, la de una unidad es la lista de unidades (la ruta vacía).
pub fn parent(dir: &Path) -> Option<PathBuf> {
    match dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => Some(p.to_path_buf()),
        _ if cfg!(windows) && !dir.as_os_str().is_empty() => Some(PathBuf::new()),
        _ => None,
    }
}

/// Una parte pulsable de una ruta.
#[derive(Clone, PartialEq, Debug)]
pub struct Crumb {
    pub label: String,
    pub path: PathBuf,
}

/// Las partes de `path`: primero las que quedan por encima de `root` (la carpeta de la sesión) o, fuera de ella, de la
/// carpeta personal, que se guardan en el «…»; después las que se enseñan.
pub fn crumbs(path: &Path, root: &Path, home: &Path) -> (Vec<Crumb>, Vec<Crumb>) {
    let mut all: Vec<Crumb> = path
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| Crumb { label: p.file_name().map_or_else(|| shown(p), |n| n.to_string_lossy().into_owned()), path: p.to_path_buf() })
        .collect();
    if cfg!(windows) {
        all.push(Crumb { label: "Este equipo".into(), path: PathBuf::new() });
    }
    all.reverse();
    let at = |base: &Path| all.iter().position(|c| !base.as_os_str().is_empty() && c.path == base);
    let from = match (at(root), at(home)) {
        (Some(i), _) => i,
        (None, Some(i)) => {
            all[i].label = "~".into();
            i
        }
        _ => 0,
    };
    let rest = all.split_off(from);
    (all, rest)
}

/// `path` como se enseña: sin el `\\?\` de Windows.
pub fn shown(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").filter(|r| r.as_bytes().get(1) == Some(&b':')).map_or_else(|| s.to_string(), str::to_string)
}

/// Lo que mandan los hilos de `watch`.
pub enum News {
    Files(Result<Arc<Listing>, String>),
    Git(Arc<Marks>),
}

/// Una carpeta que se está mirando. Al soltarla, sus hilos acaban.
pub struct Watch {
    files: Sender<Sort>,
    git: Sender<()>,
}

impl Watch {
    pub fn sort(&self, sort: Sort) {
        let _ = self.files.send(sort);
    }

    /// Algo ha podido cambiar en el repo (una herramienta de la sesión): vuelve a preguntar a git.
    pub fn ask_git(&self) {
        let _ = self.git.send(());
    }
}

/// Lee `dir` en un hilo, la manda y la sigue mirando: vuelve a mandarla solo si cambia. En otro hilo, lo que dice git.
/// `session`: la carpeta de la sesión (`repo::open`).
pub fn watch(dir: PathBuf, session: Option<PathBuf>, sort: Sort, send: impl Fn(News) + Send + Clone + 'static) -> Watch {
    let (files, orders) = channel();
    let (git, asked) = channel();
    let (d, s, g) = (dir.clone(), send.clone(), git.clone());
    let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
        let _ = std::thread::Builder::new().name(name.into()).spawn(f);
    };
    spawn("arusty-carpeta", Box::new(move || watch_files(&d, sort, &orders, &g, &s)));
    if !dir.as_os_str().is_empty() {
        spawn("arusty-carpeta-git", Box::new(move || watch_git(&dir, session.as_deref(), &asked, &send)));
    }
    Watch { files, git }
}

fn watch_files(dir: &Path, mut sort: Sort, orders: &Receiver<Sort>, git: &Sender<()>, send: &impl Fn(News)) {
    let stamp = || std::fs::metadata(dir).and_then(|m| m.modified()).ok();
    let mut seen = stamp();
    let start = Instant::now();
    let mut now = read(dir, sort).map(Arc::new);
    let mut cost = start.elapsed();
    send(News::Files(now.clone()));
    let mut next = Instant::now() + POLL.max(cost * POLL_SHARE);
    loop {
        match orders.recv_timeout(POLL) {
            Err(RecvTimeoutError::Disconnected) => return,
            Ok(s) => {
                sort = orders.try_iter().last().unwrap_or(s);
                if let Ok(l) = &now {
                    let mut entries = l.entries.clone();
                    sort_entries(&mut entries, sort);
                    now = Ok(Arc::new(Listing { entries, cut: l.cut }));
                    send(News::Files(now.clone()));
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                // La fecha de la carpeta dice si entra o sale algo; lo que cambia dentro de un fichero, solo volver a leerla.
                let at = stamp();
                if at == seen && Instant::now() < next {
                    continue;
                }
                seen = at;
                let start = Instant::now();
                let read = read(dir, sort).map(Arc::new);
                cost = start.elapsed();
                next = Instant::now() + POLL.max(cost * POLL_SHARE);
                if read != now {
                    now = read;
                    send(News::Files(now.clone()));
                    let _ = git.send(());
                }
            }
        }
    }
}

fn watch_git(dir: &Path, session: Option<&Path>, asked: &Receiver<()>, send: &impl Fn(News)) {
    let gitdir = match crate::repo::open(dir, session) {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(why) => return send(News::Git(Arc::new(Marks::refused(why)))),
    };
    // Un commit o un `git add` cambian el índice.
    let stamp = || ["index", "HEAD"].map(|f| std::fs::metadata(gitdir.join(f)).and_then(|m| m.modified()).ok());
    let (mut now, mut known) = (Marks::default(), Default::default());
    loop {
        let (start, seen) = (Instant::now(), stamp());
        let marks = crate::repo::marks(dir, &mut known);
        // Un repo de 100.000 ficheros dejaba 50 MB apartados. En uno normal no compensa: para un momento a los demás hilos.
        if start.elapsed() > Duration::from_millis(200) {
            crate::plataforma::trim_memory();
        }
        if marks != now {
            now = marks;
            send(News::Git(Arc::new(now.clone())));
        }
        let rest = POLL.max(start.elapsed() * GIT_SHARE);
        let until = Instant::now() + rest;
        // Lo que se pide mientras descansa espera a que acabe; sin pedirlo, basta con que cambie el índice.
        let mut wanted = false;
        loop {
            match asked.recv_timeout(POLL) {
                Err(RecvTimeoutError::Disconnected) => return,
                Ok(()) => wanted = true,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let t = Instant::now();
            if t >= until && (wanted || t >= start + GIT_EVERY || stamp() != seen) {
                break;
            }
        }
    }
}

/// Ficheros que ha cambiado la sesión `id`, con los de sus subagentes, según su transcript. E/S: en un hilo.
pub fn load_touched(id: &str) -> HashSet<PathBuf> {
    let roots = crate::sessions::Roots::default_for_home().claude;
    let Some(main) = crate::changes::transcript_path(&roots, id) else { return HashSet::new() };
    crate::changes::read_turns(&main).into_iter().flat_map(|t| t.edits).map(|e| e.path).collect()
}

/// Se puede leer `path` sin que nadie haya pulsado en él (una miniatura, la imagen siguiente). En Windows, un enlace no: puede
/// llevar a otra máquina, y abrirlo le mandaría las credenciales del usuario. E/S: en un hilo.
pub fn may_read_alone(path: &Path) -> bool {
    alone(cfg!(windows), || std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_symlink()))
}

/// La regla de `may_read_alone`, y la de una entrada ya leída.
pub fn alone(windows: bool, plain: impl FnOnce() -> bool) -> bool {
    !windows || plain()
}

/// Los nombres de `dir` que están en `touched` o llevan dentro algo que lo está.
pub fn touched_in(dir: &Path, touched: &HashSet<PathBuf>) -> HashSet<String> {
    touched.iter().filter_map(|p| Some(p.strip_prefix(dir).ok()?.components().next()?.as_os_str().to_string_lossy().into_owned())).collect()
}

/// «820 bytes», «1,2 kB», «35 MB».
pub fn size_text(n: u64) -> String {
    let (mut v, mut unit) = (n as f64, "bytes");
    for u in ["kB", "MB", "GB", "TB"] {
        if v < 999.5 {
            break;
        }
        (v, unit) = (v / 1000.0, u);
    }
    if unit == "bytes" {
        return if n == 1 { "1 byte".into() } else { format!("{n} bytes") };
    }
    if v < 9.95 { format!("{v:.1} {unit}").replace('.', ",") } else { format!("{v:.0} {unit}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    const NAME: Sort = Sort { by: By::Name, rev: false };

    #[test]
    fn el_orden_mira_el_valor_de_las_cifras_y_deja_delante_las_carpetas() {
        let mut e: Vec<Entry> = ["foto10.png", "foto2.png", "Árbol.txt", "zeta", "azul", "foto02.png"].map(|n| Entry::test(n, false)).into();
        e.push(Entry::test("src", true));
        sort_entries(&mut e, NAME);
        assert_eq!(names(&e), ["src", "Árbol.txt", "azul", "foto2.png", "foto02.png", "foto10.png", "zeta"]);
        sort_entries(&mut e, Sort { by: By::Name, rev: true });
        assert_eq!(names(&e)[..2], ["src", "zeta"], "al revés, las carpetas siguen delante");
    }

    #[test]
    fn por_tamano_y_por_fecha_lo_mayor_y_lo_reciente_primero() {
        let at = |n: &str, size, secs| Entry { size, mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)), ..Entry::test(n, false) };
        let mut e = vec![at("a", 1, 30), at("b", 300, 10), at("c", 20, 20)];
        sort_entries(&mut e, Sort { by: By::Size, rev: false });
        assert_eq!(names(&e), ["b", "c", "a"]);
        sort_entries(&mut e, Sort { by: By::Date, rev: false });
        assert_eq!(names(&e), ["a", "c", "b"]);
        sort_entries(&mut e, Sort { by: By::Date, rev: true });
        assert_eq!(names(&e), ["b", "c", "a"]);
    }

    #[cfg(unix)]
    #[test]
    fn la_ruta_se_parte_desde_la_sesion_o_la_carpeta_personal() {
        let (root, home) = (Path::new("/home/u/dev/p"), Path::new("/home/u"));
        let labels = |c: &[Crumb]| c.iter().map(|c| c.label.clone()).collect::<Vec<_>>();
        let (above, shown) = crumbs(Path::new("/home/u/dev/p/src/ui"), root, home);
        assert_eq!((labels(&above), labels(&shown)), (["/", "home", "u", "dev"].map(String::from).into(), ["p", "src", "ui"].map(String::from).into()));
        assert_eq!(shown[1].path, Path::new("/home/u/dev/p/src"));
        let (above, shown) = crumbs(Path::new("/home/u/fotos"), root, home);
        assert_eq!((labels(&above), labels(&shown)), (["/", "home"].map(String::from).into(), ["~", "fotos"].map(String::from).into()));
        assert_eq!(labels(&crumbs(Path::new("/etc"), root, home).1), ["/", "etc"]);
        assert_eq!(parent(Path::new("/")), None);
    }

    #[cfg(windows)]
    #[test]
    fn en_windows_encima_de_una_unidad_estan_todas() {
        assert_eq!(parent(Path::new(r"C:\Users")), Some(PathBuf::from(r"C:\")));
        assert_eq!(parent(Path::new(r"C:\")), Some(PathBuf::new()));
        assert_eq!(parent(Path::new("")), None);
        let (_, shown) = crumbs(Path::new(r"\\?\C:\a"), Path::new(""), Path::new(""));
        assert_eq!(shown.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Este equipo", r"C:\", "a"]);
        assert!(!read(Path::new(""), NAME).unwrap().entries.is_empty());
    }

    #[test]
    fn el_prefijo_largo_de_windows_no_se_ensena() {
        assert_eq!(shown(Path::new(r"\\?\C:\a")), r"C:\a");
        assert_eq!(shown(Path::new(r"\\?\UNC\s\x")), r"\\?\UNC\s\x");
    }

    #[test]
    fn lo_tocado_por_la_sesion_sube_a_su_carpeta() {
        let t: HashSet<PathBuf> = ["/r/src/a.rs", "/r/README.md", "/otro/x"].map(PathBuf::from).into();
        assert_eq!(touched_in(Path::new("/r"), &t), ["src", "README.md"].map(String::from).into());
    }

    #[cfg(unix)]
    #[test]
    fn un_enlace_no_se_lee_solo_en_windows() {
        let link = std::env::temp_dir().join(format!("arusty-enlace-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("/no/existe.png", &link).unwrap();
        let plain = || std::fs::symlink_metadata(&link).is_ok_and(|m| !m.is_symlink());
        assert!(!alone(true, plain) && alone(false, plain));
        std::fs::remove_file(&link).unwrap();
        assert!(!alone(true, || std::fs::symlink_metadata(&link).is_ok_and(|m| !m.is_symlink())), "sin saber qué es, tampoco");
    }

    #[test]
    fn tamanos_legibles() {
        let all = [0, 1, 820, 1_234, 35_200_000, 999_600, 9_960].map(size_text);
        assert_eq!(all, ["0 bytes", "1 byte", "820 bytes", "1,2 kB", "35 MB", "1,0 MB", "10 kB"]);
    }

    /// La carpeta llega leída, cambia sola cuando entra un fichero y sus hilos acaban al soltarla.
    #[test]
    fn la_carpeta_que_cambia_se_vuelve_a_mandar() {
        let dir = std::env::temp_dir().join(format!("arusty-carpeta-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "hola").unwrap();
        let (tx, rx) = channel();
        let w = watch(dir.clone(), None, NAME, move |n| {
            let _ = tx.send(n);
        });
        let next = |rx: &Receiver<News>| loop {
            if let News::Files(f) = rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                return f.unwrap();
            }
        };
        assert_eq!(names(&next(&rx).entries), ["sub", "a.txt"]);
        std::fs::write(dir.join("b.txt"), "x").unwrap();
        assert_eq!(names(&next(&rx).entries), ["sub", "a.txt", "b.txt"]);
        w.sort(Sort { by: By::Name, rev: true });
        assert_eq!(names(&next(&rx).entries), ["sub", "b.txt", "a.txt"]);
        drop(w);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(rx.recv_timeout(Duration::from_secs(20)), Err(RecvTimeoutError::Disconnected)));
        assert_eq!(read(&dir, NAME).unwrap_err(), "Ya no existe.");
    }
}
