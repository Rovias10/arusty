//! «Copiar rápido»: textos propios (contraseñas, tokens…) que se copian con un clic desde la barra de pestañas. Se
//! guardan en `~/.config/oxido/copiar.toml`, solo legible por el usuario (0600), y se editan a mano.

use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Deserialize)]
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

/// Lo que se escribe la primera vez que se abre el fichero desde Óxido.
const EXAMPLE: &str = "# Textos para «Copiar rápido» (Ctrl+Shift+Y). Un clic en el nombre copia el valor.\n\
# Este fichero solo lo puede leer tu usuario. No lo subas a ningún repo.\n\
\n\
# [[copiar]]\n\
# nombre = \"Ejemplo\"\n\
# valor = \"texto que se copia\"\n";

/// `$XDG_CONFIG_HOME/oxido/copiar.toml` (por defecto `~/.config/oxido/copiar.toml`).
pub fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("oxido/copiar.toml")
}

/// Los elementos de `text`, en su orden. El error trae la línea.
pub fn parse(text: &str) -> Result<Vec<Item>, String> {
    toml::from_str::<File>(text).map(|f| f.copiar).map_err(|e| e.to_string())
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
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path) {
        Ok(mut f) => f.write_all(EXAMPLE.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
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
        assert!(parse("[[copiar]]\nnombre = \"a\"\nvalr = \"1\"").unwrap_err().contains("valr"));
    }

    #[test]
    fn crea_el_fichero_solo_para_el_usuario() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("oxido-copiar-{}", std::process::id()));
        let path = dir.join("oxido/copiar.toml");
        assert_eq!(load(&path), Ok(vec![]), "sin fichero, ninguno");
        create(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::write(&path, "[[copiar]]\nnombre = \"a\"\nvalor = \"1\"\n").unwrap();
        create(&path).unwrap();
        assert_eq!(load(&path).unwrap().len(), 1, "no pisa un fichero que ya existe");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
