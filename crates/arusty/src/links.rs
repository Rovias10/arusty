//! Enlaces de una fila: URLs y rutas de fichero que se abren con `Ctrl+clic`.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Url(String),
    File { path: PathBuf, line: Option<u32>, col: Option<u32> },
}

/// Tramo de columnas de un enlace: primera y última (incluida).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub first: u16,
    pub last: u16,
    pub target: Target,
}

/// Busca enlaces en una fila. `cells` es columna, carácter y si ocupa dos columnas, en orden.
/// Las columnas que faltan cuentan como espacios. Las rutas relativas se resuelven contra `cwd`
/// y `~` contra `home`. Una ruta solo cuenta si existe en disco.
pub fn find(cells: &[(u16, char, bool)], cwd: &Path, home: &Path) -> Vec<Link> {
    // Texto de la fila con la columna de cada carácter y la última columna que ocupa.
    let mut text: Vec<(char, u16, u16)> = Vec::with_capacity(cells.len());
    let mut next = 0;
    for &(col, ch, wide) in cells {
        if col > next {
            text.push((' ', next, next));
        }
        let last = col + wide as u16;
        text.push((ch, col, last));
        next = last + 1;
    }
    let chars: Vec<char> = text.iter().map(|t| t.0).collect();
    let span = |a: usize, b: usize, target| Link { first: text[a].1, last: text[b - 1].2, target };

    let mut links = vec![];
    // URLs: desde el esquema hasta un espacio o un delimitador.
    let mut i = 0;
    while i < chars.len() {
        let starts = |s: &str| chars[i..].iter().copied().take(s.len()).eq(s.chars());
        if !["http://", "https://", "file://"].into_iter().any(starts) {
            i += 1;
            continue;
        }
        let mut end = i;
        while end < chars.len() && !chars[end].is_whitespace() && !"<>\"'`«»".contains(chars[end]) {
            end += 1;
        }
        let end = trim_end(&chars[i..end], true) + i;
        links.push(span(i, end, Target::Url(chars[i..end].iter().collect())));
        i = end.max(i + 1);
    }

    // Rutas: palabras separadas por espacios y delimitadores que no tocan una URL.
    let sep = |c: char| c.is_whitespace() || "()[]{}<>\"'`«»,=|".contains(c);
    let mut i = 0;
    while i < chars.len() {
        if sep(chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !sep(chars[i]) {
            i += 1;
        }
        let first = text[start].1;
        if links.iter().any(|l| l.first <= text[i - 1].2 && first <= l.last) {
            continue;
        }
        let end = trim_end(&chars[start..i], false) + start;
        let word: String = chars[start..end].iter().collect();
        if let Some(target) = file_target(&word, cwd, home) {
            links.push(span(start, end, target));
        }
    }
    links.sort_by_key(|l| l.first);
    links
}

/// Longitud de `s` sin la puntuación final. Un `)` final se queda si cierra un `(` del enlace.
fn trim_end(s: &[char], url: bool) -> usize {
    let mut end = s.len();
    while end > 0 {
        let c = s[end - 1];
        let open = s[..end].iter().filter(|&&x| x == '(').count();
        let close = s[..end].iter().filter(|&&x| x == ')').count();
        let strip = ".,;:!?'\"»".contains(c) || (url && c == ')' && close > open);
        if !strip {
            break;
        }
        end -= 1;
    }
    end
}

/// Rutas de fichero que existen dentro de un texto (un mensaje del chat), con su tramo en bytes. Las mismas reglas
/// que `find` para una fila de la terminal.
pub fn paths_in(text: &str, cwd: &Path, home: &Path) -> Vec<(std::ops::Range<usize>, Target)> {
    // Una columna por carácter (los saltos de línea separan como un espacio). Más allá de `u16::MAX` caracteres no se busca.
    let bytes: Vec<usize> = text.char_indices().map(|(b, _)| b).take(u16::MAX as usize).collect();
    let cells: Vec<(u16, char, bool)> = text.chars().take(bytes.len()).enumerate().map(|(i, c)| (i as u16, if c == '\n' { ' ' } else { c }, false)).collect();
    let byte_at = |col: usize| bytes.get(col).copied().unwrap_or(text.len());
    find(&cells, cwd, home)
        .into_iter()
        .filter_map(|l| {
            let target = match l.target {
                // Una URI `file://` de un fichero que existe cuenta como su ruta (la pega el gestor de ficheros).
                Target::Url(u) => {
                    let path = crate::attach::pasted_paths(&u).pop()?;
                    Target::File { path, line: None, col: None }
                }
                t => t,
            };
            Some((byte_at(l.first as usize)..byte_at(l.last as usize + 1), target))
        })
        .collect()
}

/// `ruta`, `ruta:línea` o `ruta:línea:columna`, si la ruta parece de fichero y existe.
fn file_target(word: &str, cwd: &Path, home: &Path) -> Option<Target> {
    let mut path = word;
    let mut nums = vec![];
    while nums.len() < 2
        && let Some((p, n)) = path.rsplit_once(':')
        && let Ok(n) = n.parse::<u32>()
    {
        nums.insert(0, n);
        path = p;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let has_ext = name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && (1..=8).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
    });
    // `/` o `//` sueltos (comentarios, divisiones) no son rutas.
    if path.trim_matches('/').is_empty() || !(path.contains('/') || has_ext) {
        return None;
    }
    let (base, piece) = match path.strip_prefix("~/") {
        Some(rest) => (home, rest),
        None => (cwd, path),
    };
    // Una ruta de red no se mira en disco. Se mira el trozo que se une: si es absoluto, `join` sustituye a la base
    // (`~/\\servidor\x`).
    if !crate::plataforma::may_check_on_disk(Path::new(piece)) {
        return None;
    }
    let full = base.join(piece);
    full.exists().then(|| Target::File { path: full, line: nums.first().copied(), col: nums.get(1).copied() })
}

/// URLs que `Ctrl+clic` puede abrir: solo `http`, `https` y `file`, sin caracteres de control ni `-` inicial.
/// Un programa del panel puede emitir un enlace OSC 8 con cualquier esquema (`steam://`, `smb://`…), y
/// `xdg-open` se lo pasaría a la aplicación que lo maneje. En Windows tampoco `file`: `explorer` ejecuta un `.exe`,
/// un `.bat` o un `.lnk` en vez de abrirlo.
pub fn allowed_url(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    let schemes: &[&str] = if cfg!(windows) { &["http://", "https://"] } else { &["http://", "https://", "file://"] };
    // En Windows tampoco `"`: `explorer` recibe la URL entre comillas (`plataforma::explorer_args`).
    schemes.iter().any(|p| lower.starts_with(p)) && !uri.chars().any(char::is_control) && !(cfg!(windows) && uri.contains('"'))
}

/// Orden que abre `target`. Vacía si es una URL no permitida (ver `allowed_url`). `editor` es la plantilla de `config.toml` con `{path}`, `{line}` y `{col}`.
/// Sin plantilla se usa `code -g` si `code` está en el PATH, y si no `plataforma::OPENER`.
pub fn command(target: &Target, editor: Option<&str>, code_available: bool) -> Vec<String> {
    let (path, line, col) = match target {
        Target::Url(url) if allowed_url(url) => return vec![crate::plataforma::OPENER.into(), url.clone()],
        Target::Url(_) => return vec![],
        Target::File { path, line, col } => (path.to_string_lossy(), line.unwrap_or(1), col.unwrap_or(1)),
    };
    let template = match editor {
        Some(t) => t,
        None if code_available => "code -g {path}:{line}:{col}",
        None => FILE_FALLBACK,
    };
    // Se parte antes de sustituir: una ruta con espacios sigue siendo un solo argumento.
    template
        .split_whitespace()
        .map(|a| a.replace("{path}", &path).replace("{line}", &line.to_string()).replace("{col}", &col.to_string()))
        .collect()
}

/// Órdenes que enseñan `path` en el gestor de ficheros: primero `ShowItems` de FileManager1 por D-Bus,
/// que lo deja seleccionado; si esa falla, `xdg-open` sobre su carpeta.
#[cfg(unix)]
pub fn folder_command(path: &Path) -> [Vec<String>; 2] {
    // `ShowItems` espera URIs: todo byte fuera de los no reservados va con `%`. La coma también,
    // porque `dbus-send` separa con ella los elementos de `array:string:`.
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    let dbus = ["dbus-send", "--session", "--print-reply", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"];
    let mut first: Vec<String> = dbus.iter().map(|s| s.to_string()).collect();
    first.push(format!("array:string:{uri}"));
    first.push("string:".into());
    let folder = path.parent().unwrap_or(Path::new("/"));
    [first, vec!["xdg-open".into(), folder.to_string_lossy().into_owned()]]
}

/// En Windows, `explorer /select,` deja el fichero seleccionado. `explorer` sale con código 1 aunque funcione: el
/// segundo `argv`, vacío, hace que `show_in_folder` no abra nada más.
#[cfg(windows)]
pub fn folder_command(path: &Path) -> [Vec<String>; 2] {
    [vec!["explorer".into(), "/select,".into(), path.to_string_lossy().into_owned()], vec![]]
}

/// Enseña `path` en el gestor de ficheros (ver `folder_command`), en un hilo aparte.
/// `path` llega ya resuelto: `find` une las rutas relativas al `cwd` del panel.
pub fn show_in_folder(path: PathBuf) {
    std::thread::spawn(move || {
        let [dbus, xdg] = folder_command(&path);
        if !run(&dbus) {
            run(&xdg);
        }
    });
}

/// `Ctrl+Shift+clic` en una ruta: una carpeta se abre ella misma en el gestor de ficheros; un fichero, seleccionado en la suya.
pub fn reveal(path: PathBuf) {
    std::thread::spawn(move || if path.is_dir() { open_folder(path) } else { show_in_folder(path) });
}

/// Orden de `command` para un fichero sin plantilla ni `code`. En Windows, `explorer` lo enseña seleccionado en su
/// carpeta: abrirlo con `explorer` ejecutaría un programa.
const FILE_FALLBACK: &str = if cfg!(windows) { "explorer /select, {path}" } else { "xdg-open {path}" };

/// Plantilla que abre una carpeta en el gestor de ficheros. Va fija: ni el `editor` de `config.toml`
/// ni `code -g` deben recibir una carpeta.
const OPEN_FOLDER: &str = if cfg!(windows) { "explorer {path}" } else { "xdg-open {path}" };

/// Abre la carpeta `path` en el gestor de ficheros, en un hilo aparte.
pub fn open_folder(path: PathBuf) {
    open(Target::File { path, line: None, col: None }, Some(OPEN_FOLDER.into()));
}

/// Ejecuta `argv` sin entrada ni salida, en su propio grupo de procesos, y espera a que acabe para
/// no dejar zombis. Devuelve `true` si salió con 0.
fn run(argv: &[String]) -> bool {
    let Some((prog, args)) = argv.split_first() else { return false };
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(prog);
    #[cfg(windows)]
    if prog == "explorer" {
        use std::os::windows::process::CommandExt;
        for a in crate::plataforma::explorer_args(args) {
            cmd.raw_arg(a);
        }
    } else {
        cmd.args(args);
    }
    #[cfg(unix)]
    cmd.args(args);
    let child = crate::plataforma::new_group(&mut cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut c) => c.wait().is_ok_and(|s| s.success()),
        Err(e) => {
            eprintln!("aviso: no se pudo lanzar {prog}: {e}");
            false
        }
    }
}

/// Lanza la orden que abre `target` en un hilo aparte.
pub fn open(target: Target, editor: Option<String>) {
    std::thread::spawn(move || {
        // Con la ruta completa: en Windows `code` es `code.cmd`, que `Command` no encuentra por su nombre.
        let code = crate::plataforma::find_program("code");
        let mut argv = command(&target, editor.as_deref(), code.is_some());
        if let (Some(first), Some(code)) = (argv.first_mut(), code)
            && first == "code"
        {
            *first = code.to_string_lossy().into_owned();
        }
        run(&argv);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `explorer` ejecuta lo que recibe si es un programa (`.exe`, `.bat`, `.lnk`): un enlace `file://` que imprima un
    /// programa del panel no puede llegarle.
    #[cfg(windows)]
    #[test]
    fn en_windows_un_file_url_no_va_a_explorer() {
        assert!(command(&Target::Url("file:///C:/x/malo.bat".into()), None, false).is_empty());
        assert!(!command(&Target::Url("https://x.dev".into()), None, false).is_empty());
    }

    /// Sin editor ni `code`, un fichero se enseña seleccionado en su carpeta; nunca se abre con `explorer`.
    #[cfg(windows)]
    #[test]
    fn en_windows_un_fichero_sin_editor_se_ensena_en_su_carpeta() {
        let f = Target::File { path: "C:\\x\\malo.bat".into(), line: None, col: None };
        assert_eq!(command(&f, None, false), ["explorer", "/select,", "C:\\x\\malo.bat"]);
    }

    /// En Windows, una ruta de red sacada de la salida de un panel o de un mensaje no llega a `exists()`: abriría una
    /// conexión SMB y mandaría el hash NTLM del usuario. La ruta `\\.\` lleva a un fichero que existe: si se mirase el
    /// disco, saldría como enlace.
    #[cfg(windows)]
    #[test]
    fn en_windows_no_mira_rutas_de_red() {
        let device = crate::plataforma::tests::device_path(&root().join("Cargo.toml"));
        assert!(Path::new(&device).exists(), "{device}");
        // Tras `~/`, una ruta absoluta sustituye a la carpeta personal en `join`.
        let (home_device, home_slashes) = (format!("~/{device}"), format!("~/{}", device.replace('\\', "/")));
        for word in [device.as_str(), r"\\servidor\x\a.txt", "//servidor/x/a.txt", &home_device, &home_slashes, r"~/\\servidor\x\a.txt"] {
            let text = format!("mira {word} ya");
            assert!(found(&text).is_empty(), "{word}");
            assert!(paths_in(&text, &root(), Path::new("/no-existe")).is_empty(), "{word}");
        }
        assert_eq!(found("mira Cargo.toml ya").len(), 1, "una ruta relativa al cwd del panel sí");
    }

    #[test]
    fn la_url_va_al_abridor_sin_shell() {
        let url = "https://x.dev/a?a=1&b=2".to_string();
        assert_eq!(command(&Target::Url(url.clone()), None, false), vec![crate::plataforma::OPENER.to_string(), url]);
    }

    #[test]
    fn uri_file_dentro_de_un_texto() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize().unwrap();
        let text = format!("mira file://{} ya", repo.join("Cargo.toml").display());
        let found = paths_in(&text, Path::new("/"), Path::new("/no-existe"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(matches!(&found[0].1, Target::File { path, .. } if path.ends_with("Cargo.toml")));
        assert!(paths_in("file:///no/existe.png", Path::new("/"), Path::new("/")).is_empty());
    }

    #[test]
    fn rutas_dentro_de_un_texto() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let text = "mira crates/arusty/src/app.rs:10 y nada";
        let found = paths_in(text, &repo, Path::new("/no-existe"));
        assert_eq!(found.len(), 1, "{found:?}");
        let (range, Target::File { path, line, .. }) = &found[0] else { panic!("se esperaba un fichero") };
        assert_eq!(&text[range.clone()], "crates/arusty/src/app.rs:10");
        assert!(path.ends_with("app.rs"));
        assert_eq!(*line, Some(10));
        assert!(paths_in("mira no/existe/nada.rs y ya", &repo, Path::new("/no-existe")).is_empty());
        assert_eq!(paths_in("ñandú `crates/arusty/Cargo.toml`", &repo, Path::new("/no-existe"))[0].0, 9..33, "rangos en bytes");
    }

    fn row(s: &str) -> Vec<(u16, char, bool)> {
        let mut col = 0;
        s.chars()
            .map(|c| {
                let wide = matches!(c, '漢' | '字');
                let cell = (col, c, wide);
                col += if wide { 2 } else { 1 };
                cell
            })
            .collect()
    }

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
    }

    fn found(s: &str) -> Vec<(u16, u16, Target)> {
        find(&row(s), &root(), Path::new("/nonexistent")).into_iter().map(|l| (l.first, l.last, l.target)).collect()
    }

    fn file(rel: &str, line: Option<u32>, col: Option<u32>) -> Target {
        Target::File { path: root().join(rel), line, col }
    }

    #[cfg(unix)]
    #[test]
    fn una_carpeta_se_abre_con_xdg_open_aunque_haya_editor() {
        let dir = Target::File { path: "/tmp/mi carpeta".into(), line: None, col: None };
        assert_eq!(command(&dir, Some(OPEN_FOLDER), true), ["xdg-open", "/tmp/mi carpeta"]);
    }

    #[test]
    fn urls_sin_puntuacion_final() {
        assert_eq!(found("ver https://example.com/a?b=1."), [(4, 28, Target::Url("https://example.com/a?b=1".into()))]);
        assert_eq!(found("(http://x.org/y), file:///tmp/z»"), [
            (1, 14, Target::Url("http://x.org/y".into())),
            (18, 30, Target::Url("file:///tmp/z".into())),
        ]);
        let wiki = "https://es.wikipedia.org/wiki/Rust_(lenguaje)";
        assert_eq!(found(&format!("«{wiki}»")), [(1, 45, Target::Url(wiki.into()))], "paréntesis equilibrados se quedan");
        assert_eq!(found("\"https://a.b/c\""), [(1, 13, Target::Url("https://a.b/c".into()))]);
    }

    #[test]
    fn rutas_de_claude_code() {
        let app = "crates/arusty/src/app.rs";
        assert_eq!(found(&format!("  ⎿  Read {app} (120 lines)")), [(10, 33, file(app, None, None))]);
        assert_eq!(found("● Update(crates/arusty/src/app.rs)"), [(9, 32, file(app, None, None))]);
        assert_eq!(found("crates/arusty/src/app.rs:120:7."), [(0, 29, file(app, Some(120), Some(7)))]);
        assert_eq!(found("en Cargo.toml:3, mira"), [(3, 14, file("Cargo.toml", Some(3), None))]);
    }

    #[test]
    fn rutas_absolutas_y_home() {
        let abs = root().join("Cargo.toml");
        let s = format!("> {}", abs.display());
        let last = s.chars().count() as u16 - 1;
        assert_eq!(found(&s), [(2, last, Target::File { path: abs.clone(), line: None, col: None })]);
        let home = root();
        let links = find(&row("~/Cargo.toml:9"), Path::new("/"), &home);
        assert_eq!(links, [Link { first: 0, last: 13, target: Target::File { path: abs, line: Some(9), col: None } }]);
    }

    #[test]
    fn lo_que_no_existe_no_cuenta() {
        assert!(found("crates/no/existe.rs y /no/existe y hola.mundo y a/b").is_empty());
        assert!(found("texto normal: 3 + 4 = 7").is_empty());
        assert!(found("// comentario, a / b").is_empty(), "las barras sueltas no son rutas");
    }

    #[test]
    fn columnas_con_doble_ancho() {
        // `漢字` ocupa las columnas 0 a 3; la ruta empieza en la 5.
        assert_eq!(found("漢字 Cargo.toml"), [(5, 14, file("Cargo.toml", None, None))]);
        // Huecos: las celdas vacías no llegan y cuentan como espacios.
        let cells = [(0, 'x', false), (4, 'C', false)].into_iter().chain(row("argo.toml").into_iter().map(|(c, ch, w)| (c + 5, ch, w)));
        let links = find(&cells.collect::<Vec<_>>(), &root(), Path::new("/"));
        assert_eq!(links.iter().map(|l| (l.first, l.last)).collect::<Vec<_>>(), [(4, 13)]);
    }

    #[cfg(unix)]
    #[test]
    fn ordenes_de_apertura() {
        let url = Target::Url("https://a.b".into());
        assert_eq!(command(&url, Some("vim {path}"), true), ["xdg-open", "https://a.b"]);
        let f = Target::File { path: "/x/mi fichero.rs".into(), line: Some(12), col: None };
        assert_eq!(command(&f, None, true), ["code", "-g", "/x/mi fichero.rs:12:1"]);
        assert_eq!(command(&f, None, false), ["xdg-open", "/x/mi fichero.rs"]);
        assert_eq!(command(&f, Some("nvim +{line} {path}"), false), ["nvim", "+12", "/x/mi fichero.rs"]);
        let sin_linea = Target::File { path: "/x/a.rs".into(), line: None, col: None };
        assert_eq!(command(&sin_linea, None, true), ["code", "-g", "/x/a.rs:1:1"]);
    }

    #[cfg(unix)]
    #[test]
    fn orden_de_carpeta() {
        let [dbus, xdg] = folder_command(Path::new("/tmp/a b/x.rs"));
        assert_eq!(dbus[0], "dbus-send");
        assert!(dbus.contains(&"array:string:file:///tmp/a%20b/x.rs".to_string()), "{dbus:?}");
        assert_eq!(xdg, ["xdg-open", "/tmp/a b"]);
    }

    #[cfg(unix)]
    #[test]
    fn solo_se_abren_esquemas_web_y_file() {
        assert!(allowed_url("https://a.b/c") && allowed_url("HTTP://a.b") && allowed_url("file:///tmp/x"));
        for bad in ["steam://run/1", "smb://host/x", "javascript:alert(1)", "-h", "https://a.b/\x1b[0m", "", "ftp://x"] {
            assert!(!allowed_url(bad), "{bad:?}");
            assert!(command(&Target::Url(bad.into()), None, false).is_empty(), "{bad:?} no se lanza");
        }
    }

}
