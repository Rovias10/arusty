//! «Copiar rápido»: textos propios (contraseñas, tokens…) que se copian con un clic desde la barra de pestañas. Se
//! guardan en `~/.config/arusty/copiar.toml`, solo legible por el usuario (0600). Se editan a mano o se añaden desde la
//! lista («+ Nuevo»).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub nombre: String,
    pub valor: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    copiar: Vec<Item>,
}

/// Resultado de leer el fichero (`load`).
pub type Loaded = Result<Vec<Item>, String>;

/// Lo que se escribe la primera vez que se abre el fichero desde Arusty.
const EXAMPLE: &str = "# Textos para «Copiar rápido» (Ctrl+Shift+Y). Un clic en el nombre copia el valor.\n\
# Este fichero solo lo puede leer tu usuario. No lo subas a ningún repo.\n\
\n\
# [[copiar]]\n\
# nombre = \"Ejemplo\"\n\
# valor = \"texto que se copia\"\n";

/// `$XDG_CONFIG_HOME/arusty/copiar.toml` (por defecto `~/.config/arusty/copiar.toml`).
pub fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".config"))
        .join("arusty/copiar.toml")
}

/// Los elementos de `text`, en su orden. El error trae el número de línea pero no su texto, que podría llevar un valor.
pub fn parse(text: &str) -> Result<Vec<Item>, String> {
    toml::from_str::<File>(text).map(|f| f.copiar).map_err(|e| match e.span() {
        Some(s) => {
            let line = text.as_bytes()[..s.start.min(text.len())].iter().filter(|&&b| b == b'\n').count() + 1;
            format!("línea {line}: {}", e.message())
        }
        None => e.message().to_string(),
    })
}

/// Los elementos del fichero; sin fichero, ninguno. Hace E/S: fuera del hilo de la interfaz.
pub fn load(path: &Path) -> Loaded {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Crea el fichero con el ejemplo si no existe, con permisos 0600. Hace E/S.
pub fn create(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match crate::plataforma::private(std::fs::OpenOptions::new().write(true).create_new(true)).open(path) {
        Ok(mut f) => f.write_all(EXAMPLE.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Texto que hay que añadir al final de `text` para que tenga `item` como último elemento. Error si `text` no se lee,
/// si ya hay un elemento con ese nombre (no se pisa ninguno) o si el resultado no se leería (`copiar = [...]` escrito
/// a mano no admite un `[[copiar]]` detrás).
pub fn addition(text: &str, item: &Item) -> Result<String, String> {
    if parse(text)?.iter().any(|i| i.nombre == item.nombre) {
        return Err("Ya existe".into());
    }
    #[derive(Serialize)]
    struct One<'a> {
        copiar: [&'a Item; 1],
    }
    // `toml` escapa comillas, barras y saltos de línea.
    let block = toml::to_string(&One { copiar: [item] }).map_err(|e| e.to_string())?;
    let sep = match text {
        "" => "",
        t if t.ends_with('\n') => "\n",
        _ => "\n\n",
    };
    let extra = format!("{sep}{block}");
    parse(&format!("{text}{extra}"))?;
    Ok(extra)
}

/// Añade `item` al final del fichero sin tocar lo que ya tiene; sin fichero, lo crea antes (`create`, 0600). Los
/// permisos de un fichero que ya existe no cambian. Hace E/S. El error nunca lleva el valor.
pub fn add(path: &Path, item: &Item) -> Result<(), String> {
    use std::io::Write;
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    create(path).map_err(fail)?;
    let text = std::fs::read_to_string(path).map_err(fail)?;
    let extra = addition(&text, item)?;
    std::fs::OpenOptions::new().append(true).open(path).and_then(|mut f| f.write_all(extra.as_bytes())).map_err(fail)
}

/// Copia `value` al portapapeles normal con la marca `x-kde-passwordManagerHint: secret` (`exclude_from_history` de
/// `arboard`): Klipper y otros historiales no lo guardan. El proceso sirve el valor hasta que otro copia algo. Hace E/S.
pub fn copy_secret(value: &str) -> Result<(), arboard::Error> {
    #[cfg(unix)]
    use arboard::SetExtLinux;
    #[cfg(windows)]
    use arboard::SetExtWindows;
    arboard::Clipboard::new()?.set().exclude_from_history().text(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elementos_en_su_orden() {
        let items = parse("[[copiar]]\nnombre = \"b\"\nvalor = \"2\"\n[[copiar]]\nnombre = \"a\"\nvalor = \"1 ' \\\" $x\"\n").unwrap();
        assert_eq!(items.iter().map(|i| i.nombre.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(items[1].valor, "1 ' \" $x");
        assert_eq!(parse(EXAMPLE).unwrap(), vec![], "el ejemplo no tiene elementos");
        let e = parse("[[copiar]]\nnombre = \"a\"\nvalr = \"s3cr3t\"").unwrap_err();
        assert!(e.starts_with("línea 3:") && e.contains("valr"), "{e}");
        assert!(!e.contains("s3cr3t"), "el error no enseña el valor: {e}");
    }

    /// Copia de verdad al portapapeles de la sesión (lo deja como estaba): `cargo test -p arusty
    /// quick_copy::tests::copia_marcada_para_klipper -- --ignored`. Necesita `wl-paste`.
    #[test]
    #[ignore]
    fn copia_marcada_para_klipper() {
        let paste = |args: &[&str]| std::process::Command::new("wl-paste").args(args).output().unwrap().stdout;
        let before = paste(&["--no-newline"]);
        copy_secret("valor-de-prueba").unwrap();
        let types = String::from_utf8(paste(&["--list-types"])).unwrap();
        let text = String::from_utf8(paste(&["--no-newline"])).unwrap();
        // `wl-copy` se queda sirviendo el valor: sin `null`, heredaría la salida del test y la dejaría abierta.
        let null = std::process::Stdio::null;
        let _ = std::process::Command::new("wl-copy").arg("--").arg(String::from_utf8_lossy(&before).as_ref()).stdout(null()).stderr(null()).status();
        assert!(types.contains("x-kde-passwordManagerHint"), "{types}");
        assert_eq!(text, "valor-de-prueba");
    }

    #[cfg(unix)]
    #[test]
    fn crea_el_fichero_solo_para_el_usuario() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("arusty-copiar-{}", std::process::id()));
        let path = dir.join("arusty/copiar.toml");
        assert_eq!(load(&path), Ok(vec![]), "sin fichero, ninguno");
        create(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::write(&path, "[[copiar]]\nnombre = \"a\"\nvalor = \"1\"\n").unwrap();
        create(&path).unwrap();
        assert_eq!(load(&path).unwrap().len(), 1, "no pisa un fichero que ya existe");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn un_elemento_nuevo_vuelve_igual() {
        let raros = ["a \"b\" c", "C:\\ruta\\x", "línea 1\nlínea 2\n", "]]\n[[copiar]]\nnombre = \"x\"", "'''\"\"\"'", ""];
        let mut text = "# mis textos\n[[copiar]]\nnombre = \"viejo\" # comentario\nvalor = \"1\"".to_string();
        for (n, valor) in raros.iter().enumerate() {
            let item = Item { nombre: format!("n{n} \"{valor}\""), valor: valor.to_string() };
            text += &addition(&text, &item).unwrap();
            assert_eq!(parse(&text).unwrap().last(), Some(&item));
        }
        assert!(text.starts_with("# mis textos\n[[copiar]]\nnombre = \"viejo\" # comentario\n"), "conserva lo que había");
        assert_eq!(parse(&text).unwrap().len(), raros.len() + 1);
        let dup = Item { nombre: "viejo".into(), valor: "2".into() };
        assert_eq!(addition(&text, &dup), Err("Ya existe".into()));
        assert!(addition("[[copiar]]\nnombre = 1", &dup).is_err(), "no añade a un fichero roto");
        assert!(addition("copiar = [{ nombre = \"a\", valor = \"1\" }]\n", &dup).is_err(), "no rompe un fichero que se leía");
        assert_eq!(parse(&addition("", &dup).unwrap()).unwrap(), vec![dup]);
    }

    #[test]
    fn anade_al_fichero() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("arusty-copiar-add-{}", std::process::id()));
        let path = dir.join("arusty/copiar.toml");
        let item = |n: &str| Item { nombre: n.into(), valor: "s\"e\\c\nreto".into() };
        add(&path, &item("a")).unwrap();
        #[cfg(unix)]
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "nuevo: solo el usuario");
        assert!(std::fs::read_to_string(&path).unwrap().starts_with(EXAMPLE), "nuevo: con el ejemplo");
        add(&path, &item("b")).unwrap();
        #[cfg(unix)]
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "no cambian los permisos");
        assert_eq!(add(&path, &item("a")), Err("Ya existe".into()));
        assert_eq!(load(&path).unwrap(), vec![item("a"), item("b")]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
