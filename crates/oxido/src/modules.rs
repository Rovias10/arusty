//! Módulos personales: lectura del `.toml` de un módulo y de la salida JSON de su `leer`.
//! Módulo puro, sin egui.
// TODO(tarea 5): quitar cuando app.rs use el módulo
#![allow(dead_code)]

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    pub name: String,
    pub every: Duration,
    pub read: Option<Vec<String>>,
    pub dir: PathBuf,
    pub buttons: Vec<Button>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    pub label: String,
    pub command: Vec<String>,
    pub confirm: bool,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
    pub default: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text,
    List(Vec<String>),
}

// Formas del fichero. `deny_unknown_fields`: una errata (`confirmr`) no apaga la confirmación sin avisar.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModule {
    nombre: Option<String>,
    cada: Option<i64>,
    leer: Option<Vec<String>>,
    carpeta: Option<String>,
    #[serde(default)]
    boton: Vec<RawButton>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawButton {
    etiqueta: String,
    comando: Vec<String>,
    #[serde(default)]
    confirmar: bool,
    #[serde(default)]
    campo: Vec<RawField>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawField {
    id: String,
    etiqueta: String,
    tipo: String,
    opciones: Option<Vec<String>>,
    defecto: Option<String>,
}

/// `~/` al principio se cambia por la carpeta personal; nada más se expande.
fn expand(s: &str, home: &Path) -> String {
    match s.strip_prefix("~/") {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None => s.to_string(),
    }
}

fn argv_of(v: Vec<String>, what: &str, home: &Path) -> Result<Vec<String>, String> {
    if v.is_empty() || v[0].is_empty() {
        return Err(format!("{what} no puede estar vacío"));
    }
    Ok(v.iter().map(|s| expand(s, home)).collect())
}

fn field_of(raw: RawField) -> Result<Field, String> {
    if raw.id.is_empty() || !raw.id.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_')) {
        return Err(format!("el id de campo `{}` solo admite [a-z0-9_]", raw.id));
    }
    let kind = match raw.tipo.as_str() {
        "texto" => FieldKind::Text,
        "lista" => match raw.opciones {
            Some(o) if !o.is_empty() => FieldKind::List(o),
            _ => return Err(format!("el campo `{}` es una lista y necesita `opciones`", raw.id)),
        },
        t => return Err(format!("el campo `{}` tiene un tipo desconocido: `{t}` (texto o lista)", raw.id)),
    };
    Ok(Field { id: raw.id, label: raw.etiqueta, kind, default: raw.defecto.unwrap_or_default() })
}

/// Lee el `.toml` de un módulo. `stem` (nombre del fichero sin extensión) es el nombre si falta `nombre`.
pub fn parse(text: &str, stem: &str, home: &Path) -> Result<Module, String> {
    let raw: RawModule = toml::from_str(text).map_err(|e| e.to_string())?;
    let every = match raw.cada {
        None => 10,
        Some(n) if n >= 1 => n as u64,
        Some(_) => return Err("`cada` es de 1 segundo como mínimo".into()),
    };
    let read = raw.leer.map(|v| argv_of(v, "`leer`", home)).transpose()?;
    let mut buttons = Vec::new();
    for b in raw.boton {
        buttons.push(Button {
            command: argv_of(b.comando, &format!("el `comando` de «{}»", b.etiqueta), home)?,
            label: b.etiqueta,
            confirm: b.confirmar,
            fields: b.campo.into_iter().map(field_of).collect::<Result<_, _>>()?,
        });
    }
    if read.is_none() && buttons.is_empty() {
        return Err("falta `leer` o algún `[[boton]]`".into());
    }
    let dir = match raw.carpeta.as_deref() {
        None | Some("~") => home.to_path_buf(),
        Some(c) => PathBuf::from(expand(c, home)),
    };
    Ok(Module { name: raw.nombre.unwrap_or_else(|| stem.to_string()), every: Duration::from_secs(every), read, dir, buttons })
}

/// Carpeta de módulos: `$XDG_CONFIG_HOME/oxido/modulos` (por defecto `~/.config/oxido/modulos`).
pub fn dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("oxido/modulos")
}

/// Nombre y ruta de cada `.toml` de la carpeta, ordenados por nombre. Si un fichero no se lee bien, su nombre es el `stem`.
pub fn list(dir: &Path) -> Vec<(String, PathBuf)> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .filter_map(|p| {
            let stem = p.file_stem()?.to_string_lossy().into_owned();
            let name = std::fs::read_to_string(&p)
                .ok()
                .and_then(|t| parse(&t, &stem, &home).ok())
                .map_or(stem, |m| m.name);
            Some((name, p))
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const EJEMPLO: &str = r#"
nombre = "Contenedores"
cada = 5
leer = ["~/bin/estado-contenedores"]
carpeta = "~"

[[boton]]
etiqueta = "Reiniciar"
comando = ["docker", "restart", "{contenedor}"]
confirmar = true

[[boton.campo]]
id = "contenedor"
etiqueta = "Contenedor"
tipo = "lista"
opciones = ["web", "base-de-datos", "cola"]

[[boton]]
etiqueta = "Ver registro"
comando = ["docker", "logs", "--tail", "{lineas}", "web"]

[[boton.campo]]
id = "lineas"
etiqueta = "Líneas"
tipo = "texto"
defecto = "100"
"#;

    #[test]
    fn modulo_completo() {
        let m = parse(EJEMPLO, "contenedores", Path::new("/home/u")).unwrap();
        assert_eq!(m.name, "Contenedores");
        assert_eq!(m.every, Duration::from_secs(5));
        assert_eq!(m.read, Some(vec!["/home/u/bin/estado-contenedores".to_string()]));
        assert_eq!(m.dir, PathBuf::from("/home/u"));
        assert_eq!(m.buttons[0].command, ["docker", "restart", "{contenedor}"]);
        assert!(m.buttons[0].confirm);
        assert_eq!(
            m.buttons[0].fields[0].kind,
            FieldKind::List(vec!["web".into(), "base-de-datos".into(), "cola".into()])
        );
        assert!(!m.buttons[1].confirm, "confirmar vale false por defecto");
        assert_eq!(m.buttons[1].fields[0].default, "100");
    }

    #[test]
    fn valores_por_defecto() {
        let m = parse("leer = [\"x\"]", "disco", Path::new("/h")).unwrap();
        assert_eq!((m.name.as_str(), m.every, m.dir.as_path()), ("disco", Duration::from_secs(10), Path::new("/h")));
    }

    #[test]
    fn errores_del_fichero() {
        let err = |t: &str| parse(t, "m", Path::new("/h")).unwrap_err();
        assert!(err("leer = [\"x\"]\nconfirmr = true").contains("confirmr"), "clave desconocida, con su nombre");
        assert!(err("nombre = \"solo\"").contains("leer"), "sin leer ni botones");
        assert!(!err("leer = [\"x\"]\ncada = 0").is_empty(), "cada < 1");
        assert!(!err("leer = []").is_empty(), "argv vacío");
        assert!(
            !err("[[boton]]\netiqueta = \"a\"\ncomando = [\"x\"]\n[[boton.campo]]\nid = \"Mal-Id\"\netiqueta = \"c\"\ntipo = \"texto\"")
                .is_empty(),
            "id fuera de [a-z0-9_]"
        );
        assert!(
            !err("[[boton]]\netiqueta = \"a\"\ncomando = [\"x\"]\n[[boton.campo]]\nid = \"c\"\netiqueta = \"c\"\ntipo = \"lista\"")
                .is_empty(),
            "lista sin opciones"
        );
    }

    #[test]
    fn solo_se_expande_la_tilde_inicial() {
        let m = parse("leer = [\"~/a\", \"x~/b\", \"$HOME\", \"~\"]", "m", Path::new("/h")).unwrap();
        assert_eq!(m.read.unwrap(), ["/h/a", "x~/b", "$HOME", "~"]);
    }

    #[test]
    fn lista_de_la_carpeta() {
        let tmp = std::env::temp_dir().join(format!("oxido-modulos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("b.toml"), "nombre = \"Alfa\"\nleer = [\"x\"]").unwrap();
        std::fs::write(tmp.join("c.toml"), "esto no es toml {").unwrap();
        std::fs::write(tmp.join("nota.txt"), "nada").unwrap();
        assert_eq!(list(&tmp).iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["Alfa", "c"]);
        assert!(list(Path::new("/no/existe")).is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
