//! Recetas ejecutables: un `.md` de `~/.config/arusty/recetas/` con campos arriba (cabecera `+++` en TOML) y pasos
//! (bloques `sh`, `bash` o `fish`) que se ejecutan uno a uno con un clic. Módulo puro, sin egui.

use crate::markdown;
use crate::modules::{Field, FieldKind};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Tamaño máximo de una receta.
pub const MAX_BYTES: usize = 256 * 1024;
/// Bytes de cada flujo que guarda el registro por paso.
pub const LOG_TAIL: usize = 4 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Recipe {
    pub name: String,
    pub dir: PathBuf,
    pub fields: Vec<Field>,
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(Vec<markdown::Block>),
    Step(Step),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub title: String,
    /// Texto entre el encabezado del paso y su bloque: se pinta dentro de la tarjeta.
    pub note: Vec<markdown::Block>,
    pub shell: Shell,
    pub code: String,
    pub confirm: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shell {
    Sh,
    Bash,
    Fish,
    /// Bloques `pwsh`, `powershell` y `ps1`: PowerShell (en Windows la shell por defecto; en Linux, `pwsh` del `PATH`).
    Pwsh,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHeader {
    nombre: Option<String>,
    carpeta: Option<String>,
    #[serde(default)]
    campo: Vec<crate::modules::RawField>,
}

/// `id` de campo que chocan con variables que usan fish o las shells.
const RESERVED: &[&str] = &["status", "argv", "history", "pipestatus", "pwd", "home", "path", "user", "shell", "term", "version"];

fn reserved(id: &str) -> bool {
    RESERVED.contains(&id) || id.starts_with("fish_")
}

/// Número de línea (desde 1) del byte `at` de `text`.
fn line_of(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].matches('\n').count() + 1
}

/// La cabecera TOML y el byte donde empieza dentro del fichero.
type Header<'a> = Option<(&'a str, usize)>;

/// Separa la cabecera (si hay) y devuelve también el byte donde empieza el cuerpo.
fn split_header(text: &str) -> Result<(Header<'_>, usize), String> {
    let first = text.split_inclusive('\n').next().unwrap_or_default();
    if first.trim_end() != "+++" {
        return Ok((None, 0));
    }
    let start = first.len();
    let mut at = start;
    for line in text[start..].split_inclusive('\n') {
        if line.trim_end() == "+++" {
            let body = at + line.len();
            return Ok((Some((&text[start..at], start)), body));
        }
        at += line.len();
    }
    Err("línea 1: falta el `+++` que cierra la cabecera".into())
}

/// Lee una receta. `stem` (nombre del fichero sin `.md`) es el nombre si falta `nombre`.
pub fn parse(text: &str, stem: &str, home: &Path) -> Result<Recipe, String> {
    if text.len() > MAX_BYTES {
        return Err("receta demasiado grande (más de 256 KB)".into());
    }
    let (header, body_at) = split_header(text)?;
    let body = &text[body_at..];
    let raw = match header {
        None => RawHeader { nombre: None, carpeta: None, campo: vec![] },
        Some((toml_text, at)) => toml::from_str::<RawHeader>(toml_text).map_err(|e| match e.span() {
            Some(span) => format!("línea {}: {}", line_of(text, at + span.start), e.message()),
            None => e.message().to_string(),
        })?,
    };
    let mut fields = Vec::new();
    for f in raw.campo {
        let f = crate::modules::field_of(f)?;
        if matches!(f.kind, FieldKind::Secret { .. }) {
            return Err(format!("el campo `{}` es un secreto: solo los botones de módulo los admiten", f.id));
        }
        if reserved(&f.id) {
            return Err(format!("el id de campo `{}` choca con una variable de la shell: usa otro", f.id));
        }
        if fields.iter().any(|g: &Field| g.id == f.id) {
            return Err(format!("el id de campo `{}` está repetido", f.id));
        }
        fields.push(f);
    }
    let dir = match raw.carpeta.as_deref() {
        None | Some("~") => home.to_path_buf(),
        Some(c) => PathBuf::from(crate::modules::expand(c, home)),
    };
    let parts = parts(body, |at| line_of(text, body_at + at))?;
    if !parts.iter().any(|p| matches!(p, Part::Step(_))) {
        return Err("la receta no tiene pasos (bloques sh, bash o fish)".into());
    }
    Ok(Recipe { name: raw.nombre.unwrap_or_else(|| stem.to_string()), dir, fields, parts })
}

/// Parte el cuerpo en texto y pasos. `line` da la línea del fichero de un byte del cuerpo (para los errores).
fn parts(body: &str, line: impl Fn(usize) -> usize) -> Result<Vec<Part>, String> {
    let opts = pulldown_cmark::Options::ENABLE_TABLES | pulldown_cmark::Options::ENABLE_TASKLISTS | pulldown_cmark::Options::ENABLE_STRIKETHROUGH;
    let mut out = Vec::new();
    // Inicio del texto aún sin emitir; encabezado abierto (texto e inicio); último encabezado (texto, inicio, fin).
    let mut from = 0;
    let mut heading: Option<(String, usize)> = None;
    let mut last: Option<(String, usize, usize)> = None;
    let mut step: Option<(Shell, bool, String, usize)> = None;
    let mut steps = 0;
    let text = |out: &mut Vec<Part>, s: &str| {
        if !s.trim().is_empty() {
            out.push(Part::Text(markdown::parse(s)));
        }
    };
    for (ev, range) in Parser::new_ext(body, opts).into_offset_iter() {
        match ev {
            Event::Start(Tag::Heading { .. }) if step.is_none() => heading = Some((String::new(), range.start)),
            Event::End(TagEnd::Heading(_)) if step.is_none() => {
                if let Some((t, start)) = heading.take() {
                    last = Some((t.trim().to_string(), start, range.end));
                }
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let mut words = info.split_whitespace();
                let shell = match words.next() {
                    Some("sh") => Shell::Sh,
                    Some("bash") => Shell::Bash,
                    Some("fish") => Shell::Fish,
                    Some("pwsh" | "powershell" | "ps1") => Shell::Pwsh,
                    _ => continue,
                };
                let mut confirm = false;
                for w in words {
                    if w != "confirmar" {
                        return Err(format!("línea {}: palabra desconocida `{w}` en el bloque (solo vale `confirmar`)", line(range.start)));
                    }
                    confirm = true;
                }
                step = Some((shell, confirm, String::new(), range.start));
            }
            Event::Text(t) | Event::Code(t) => {
                if let Some((_, _, code, _)) = &mut step {
                    code.push_str(&t);
                } else if let Some((h, _)) = &mut heading {
                    h.push_str(&t);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                let Some((shell, confirm, code, start)) = step.take() else { continue };
                steps += 1;
                // El encabezado del paso, si está en el texto que aún no se ha emitido, pasa a ser su título; lo que
                // haya entre él y el bloque va dentro de la tarjeta.
                let (title, note) = match &last {
                    Some((t, h_start, h_end)) if *h_start >= from => {
                        text(&mut out, &body[from..*h_start]);
                        (t.clone(), markdown::parse(&body[*h_end..start]))
                    }
                    other => {
                        text(&mut out, &body[from..start]);
                        (other.as_ref().map_or_else(|| format!("Paso {steps}"), |(t, ..)| t.clone()), vec![])
                    }
                };
                let title = if title.is_empty() { format!("Paso {steps}") } else { title };
                out.push(Part::Step(Step { title, note, shell, code, confirm }));
                from = range.end;
            }
            _ => {}
        }
    }
    text(&mut out, &body[from..]);
    Ok(out)
}

/// Argv fijo de un paso: no depende de ningún valor. `sh` y `bash` paran en la primera orden que falla; `pwsh`, también
/// (`$ErrorActionPreference = 'Stop'`). El guion de `pwsh` va en base64: para mostrarlo, `shown_argv`.
pub fn argv(step: &Step) -> Vec<String> {
    match step.shell {
        Shell::Pwsh => crate::plataforma::powershell_run_argv(&pwsh_program(), &pwsh_script(&step.code), &[]),
        _ => shown_argv(step),
    }
}

/// Lo que se enseña de `argv` (la confirmación y el registro): igual, salvo en `pwsh`, donde el guion va en claro.
pub fn shown_argv(step: &Step) -> Vec<String> {
    let head: &[&str] = match step.shell {
        Shell::Sh => &["sh", "-e", "-c"],
        Shell::Bash => &["bash", "-e", "-o", "pipefail", "-c"],
        Shell::Fish => &["fish", "-c"],
        Shell::Pwsh => return vec![pwsh_program(), "-NoProfile".into(), "-Command".into(), pwsh_script(&step.code)],
    };
    head.iter().map(|s| s.to_string()).chain([step.code.clone()]).collect()
}

/// `$ErrorActionPreference = 'Stop'` para los errores de PowerShell y `$PSNativeCommandUseErrorActionPreference` para los
/// programas (`git`, `aws`) que salen con código distinto de 0 (la 7.3 o posterior; la 5.1 la ignora).
fn pwsh_script(code: &str) -> String {
    format!("$ErrorActionPreference = 'Stop'\n$PSNativeCommandUseErrorActionPreference = $true\n{code}")
}

#[cfg(windows)]
fn pwsh_program() -> String {
    crate::plataforma::default_shell()
}

/// En Linux, `$SHELL` no sirve (es fish o zsh): un bloque `pwsh` quiere `pwsh`.
#[cfg(not(windows))]
fn pwsh_program() -> String {
    "pwsh".into()
}

/// Variables de entorno de los campos (`id=valor`), en el orden de los campos, tras validar cada valor como
/// `modules::argv`; además, un valor con un salto de línea o un carácter de control se rechaza.
pub fn env(fields: &[Field], values: &HashMap<String, String>) -> Result<Vec<(String, String)>, String> {
    fields
        .iter()
        .map(|f| {
            let v = values.get(&f.id).ok_or_else(|| format!("falta el valor de «{}»", f.label))?;
            if reserved(&f.id) {
                return Err(format!("el id de campo `{}` choca con una variable de la shell", f.id));
            }
            match &f.kind {
                FieldKind::Text if v.trim().is_empty() => return Err(format!("«{}» está vacío", f.label)),
                FieldKind::Text if v.starts_with('-') => return Err(format!("«{}» no puede empezar por `-`", f.label)),
                FieldKind::List(opts) if !opts.contains(v) => return Err(format!("«{}»: `{v}` no es una opción", f.label)),
                _ if v.chars().any(char::is_control) => {
                    return Err(format!("«{}» no puede llevar saltos de línea ni caracteres de control", f.label));
                }
                _ => {}
            }
            Ok((f.id.clone(), v.clone()))
        })
        .collect()
}

/// Lee el fichero de una receta sin pasar de `MAX_BYTES` (más un byte, para saber que se pasa).
pub fn read(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("no se puede leer {}: {e}", path.display()))?;
    if bytes.len() > MAX_BYTES {
        return Err("receta demasiado grande (más de 256 KB)".into());
    }
    String::from_utf8(bytes).map_err(|_| format!("{} no es UTF-8", path.display()))
}

/// Carpeta de recetas: `$XDG_CONFIG_HOME/arusty/recetas` (por defecto `~/.config/arusty/recetas`).
pub fn dir() -> PathBuf {
    crate::modules::dir().with_file_name("recetas")
}

/// Nombre y ruta de cada `.md` de la carpeta, ordenados por nombre. Si un fichero no se lee bien, su nombre es el `stem`.
pub fn list(dir: &Path) -> Vec<(String, PathBuf)> {
    let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .filter_map(|p| {
            let stem = p.file_stem()?.to_string_lossy().into_owned();
            let name = read(&p).ok().and_then(|t| parse(&t, &stem, &home).ok()).map_or(stem, |r| r.name);
            Some((name, p))
        })
        .collect();
    out.sort();
    out
}

/// Recetas de la paleta: las que contienen `query` en «Receta: <nombre>», sin distinguir mayúsculas.
pub fn filter<'a>(list: &'a [(String, PathBuf)], query: &str) -> Vec<&'a (String, PathBuf)> {
    let q = crate::actions::fold(query);
    list.iter().filter(|(name, _)| crate::actions::fold(&format!("receta: {name}")).contains(&q)).collect()
}

/// El «siguiente» paso: el primero sin `[ OK ]` tras el último que acabó bien. `done[i]`: código del paso `i` si acabó.
pub fn next_step(done: &[Option<i32>]) -> Option<usize> {
    let from = done.iter().rposition(|d| *d == Some(0)).map_or(0, |i| i + 1);
    (from..done.len()).find(|&i| done[i] != Some(0))
}

/// Lo que se apunta en el registro de una ejecución de un paso.
pub struct LogEntry<'a> {
    pub when: String,
    pub title: &'a str,
    pub argv: &'a [String],
    pub dir: &'a Path,
    pub vars: &'a [(String, String)],
    pub code: i32,
    pub out: &'a str,
    pub err: &'a str,
}

/// Los últimos `max` bytes de `s`, sin partir una letra.
fn tail(s: &str, max: usize) -> &str {
    let mut at = s.len().saturating_sub(max);
    while !s.is_char_boundary(at) {
        at += 1;
    }
    &s[at..]
}

/// La entrada del registro: fecha, título, carpeta, variables de los campos, argv (un elemento por línea), código y
/// los últimos `LOG_TAIL` bytes de cada flujo. Las líneas de contenido van sangradas con dos espacios.
pub fn log_line(e: &LogEntry) -> String {
    let indent = |s: &str| s.lines().map(|l| format!("  {l}\n")).collect::<String>();
    let vars = e.vars.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
    let mut out = format!("== {} · {} · código {}\ncarpeta: {}\nvariables: {vars}\nargv:\n", e.when, e.title, e.code, e.dir.display());
    for a in e.argv {
        out.push_str(&indent(a));
    }
    for (name, s) in [("stdout", e.out), ("stderr", e.err)] {
        if !s.is_empty() {
            out.push_str(&format!("{name} (últimos {} KB):\n{}", LOG_TAIL / 1024, indent(tail(s, LOG_TAIL))));
        }
    }
    out.push('\n');
    out
}

/// Registro de una receta: `$XDG_DATA_HOME/arusty/recetas/<fichero sin .md>.log`.
pub fn log_path(recipe: &Path) -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".local/share"));
    let stem = recipe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    data.join("arusty/recetas").join(format!("{stem}.log"))
}

/// Añade `entry` al registro `log` con permisos 0600 (carpeta 0700). Lo llama un hilo, nunca la interfaz.
pub fn append_log(log: &Path, entry: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = log.parent() {
        crate::plataforma::private_dir(std::fs::DirBuilder::new().recursive(true)).create(parent)?;
    }
    let mut f = crate::plataforma::private(std::fs::OpenOptions::new().create(true).append(true)).open(log)?;
    // Un registro creado antes con otros permisos también queda en 0600.
    crate::plataforma::make_private(log)?;
    f.write_all(entry.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EJEMPLO: &str = include_str!("../../../scripts/receta-ejemplo.md");

    fn pasos(r: &Recipe) -> Vec<&Step> {
        r.parts.iter().filter_map(|p| if let Part::Step(s) = p { Some(s) } else { None }).collect()
    }

    fn receta(body: &str) -> Result<Recipe, String> {
        parse(body, "r", Path::new("/h"))
    }

    #[test]
    fn la_receta_de_ejemplo() {
        let r = parse(EJEMPLO, "receta-ejemplo", Path::new("/h")).unwrap();
        assert_eq!(r.name, "Receta de ejemplo");
        assert_eq!(r.dir, PathBuf::from("/tmp/claude-1000"));
        assert_eq!(r.fields.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["destino", "entrega"]);
        let s = pasos(&r);
        assert!(s.len() >= 4, "{s:?}");
        assert!(s.iter().any(|s| s.confirm), "lleva un paso con confirmar");
        assert!(s.iter().any(|s| s.code.contains("false")), "lleva un paso que falla");
        for p in &s {
            for prohibido in ["aws", "docker", "cswap", "claude"] {
                assert!(!p.code.split_whitespace().any(|w| w == prohibido), "{prohibido} en {:?}", p.code);
            }
        }
    }

    #[test]
    fn cabecera() {
        let r = receta("+++\nnombre = \"N\"\ncarpeta = \"~/p\"\n[[campo]]\nid = \"d\"\netiqueta = \"D\"\ntipo = \"lista\"\nopciones = [\"a\", \"b\"]\n+++\n```sh\necho\n```\n").unwrap();
        assert_eq!((r.name.as_str(), r.dir.as_path()), ("N", Path::new("/h/p")));
        assert_eq!(r.fields[0].kind, FieldKind::List(vec!["a".into(), "b".into()]));
        let r = receta("```sh\necho\n```\n").unwrap();
        assert_eq!((r.name.as_str(), r.dir.as_path(), r.fields.len()), ("r", Path::new("/h"), 0), "sin cabecera");
    }

    #[test]
    fn clave_desconocida_con_su_linea() {
        let e = receta("+++\nnombre = \"N\"\nconfirmr = true\n+++\n```sh\necho\n```\n").unwrap_err();
        assert!(e.contains("línea 3") && e.contains("confirmr"), "{e}");
        assert!(receta("+++\nnombre = \"N\"\n```sh\necho\n```\n").unwrap_err().contains("+++"), "sin cierre");
    }

    #[test]
    fn ids_reservados_y_repetidos() {
        let campo = |id: &str| format!("[[campo]]\nid = \"{id}\"\netiqueta = \"x\"\ntipo = \"texto\"\n");
        for id in ["status", "version", "fish_greeting", "path"] {
            assert!(receta(&format!("+++\n{}+++\n```sh\necho\n```\n", campo(id))).is_err(), "{id}");
        }
        assert!(receta(&format!("+++\n{}{}+++\n```sh\necho\n```\n", campo("a"), campo("a"))).is_err());
    }

    #[test]
    fn solo_sh_bash_y_fish_son_pasos() {
        let r = receta("```json\n{}\n```\n```text\nx\n```\n```\nnada\n```\n```bash\nb\n```\n```fish\nf\n```\n```sh\ns\n```\n").unwrap();
        let s = pasos(&r);
        assert_eq!(s.iter().map(|s| s.shell).collect::<Vec<_>>(), [Shell::Bash, Shell::Fish, Shell::Sh]);
        assert_eq!(s[0].code, "b\n");
        assert!(matches!(&r.parts[0], Part::Text(b) if b.len() == 3), "{:?}", r.parts[0]);
        let e = receta("texto\n\n```bash confirmr\nx\n```\n").unwrap_err();
        assert!(e.contains("línea 3") && e.contains("confirmr"), "{e}");
        assert!(pasos(&receta("```bash confirmar\nx\n```\n").unwrap())[0].confirm);
    }

    #[test]
    fn bloque_pwsh_se_reconoce() {
        let r = receta("```pwsh\na\n```\n```powershell\nb\n```\n```ps1 confirmar\nc\n```\n").unwrap();
        let s = pasos(&r);
        assert_eq!(s.iter().map(|s| s.shell).collect::<Vec<_>>(), [Shell::Pwsh; 3]);
        assert!(s[2].confirm);
    }

    #[test]
    fn argv_de_pwsh_para_en_el_primer_error_y_se_ve_en_claro() {
        let paso = Step { title: String::new(), note: vec![], shell: Shell::Pwsh, code: "Write-Output 'é'\n".into(), confirm: false };
        let a = argv(&paso);
        // En Windows el programa es `pwsh` (o `powershell.exe`) con su ruta; en Linux, `pwsh` del `PATH`.
        assert_eq!(a[1..5], ["-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand"].map(String::from));
        assert_eq!(a[0] == "pwsh", cfg!(unix));
        let script = crate::plataforma::tests::decode_powershell(&a[5]);
        assert!(script.ends_with("\n$ErrorActionPreference = 'Stop'\n$PSNativeCommandUseErrorActionPreference = $true\nWrite-Output 'é'\n"), "{script}");
        // Lo que ve la confirmación y el registro es el guion, no su base64.
        let v = shown_argv(&paso);
        assert_eq!(v[0], a[0]);
        assert_eq!(v[1..], ["-NoProfile", "-Command", "$ErrorActionPreference = 'Stop'\n$PSNativeCommandUseErrorActionPreference = $true\nWrite-Output 'é'\n"].map(String::from));
        assert_eq!(shown_argv(&Step { shell: Shell::Sh, ..paso }), ["sh", "-e", "-c", "Write-Output 'é'\n"]);
    }

    /// Un programa que sale con 3 para el bloque: lo siguiente no se ejecuta. Solo con `pwsh` real (CI de Windows).
    #[cfg(windows)]
    #[test]
    fn un_programa_que_falla_para_el_bloque_pwsh() {
        if crate::pane::tests::pwsh().is_none() {
            return;
        }
        let paso = Step { title: String::new(), note: vec![], shell: Shell::Pwsh, code: "cmd /c exit 3\nWrite-Output despues\n".into(), confirm: false };
        let run = crate::bang::spawn_argv_env(&argv(&paso), &std::env::temp_dir(), &[], || {}).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !run.done() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let s = run.state.lock().unwrap();
        assert!(s.code.is_some_and(|c| c != 0), "debe fallar: {s:?}");
        assert!(!s.out.contains("despues"), "siguió tras el fallo: {s:?}");
    }

    #[test]
    fn titulo_de_cada_paso() {
        let r = receta("# Receta\n\nIntro.\n\n## 1. Uno\n\nNota del uno.\n\n```sh\na\n```\n\n```sh\nb\n```\n\n## Dos\n```sh\nc\n```\n").unwrap();
        let s = pasos(&r);
        assert_eq!(s.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["1. Uno", "1. Uno", "Dos"]);
        assert_eq!(s[0].note, markdown::parse("Nota del uno."));
        assert!(s[2].note.is_empty());
        // El encabezado del paso sale de la tarjeta, no del texto de arriba.
        assert_eq!(r.parts[0], Part::Text(markdown::parse("# Receta\n\nIntro.\n\n")));
        let sin = receta("```sh\na\n```\n```sh\nb\n```\n").unwrap();
        assert_eq!(pasos(&sin).iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Paso 1", "Paso 2"]);
    }

    #[test]
    fn argv_de_cada_shell() {
        let paso = |shell| Step { title: String::new(), note: vec![], shell, code: "x".into(), confirm: false };
        assert_eq!(argv(&paso(Shell::Sh)), ["sh", "-e", "-c", "x"]);
        assert_eq!(argv(&paso(Shell::Bash)), ["bash", "-e", "-o", "pipefail", "-c", "x"]);
        assert_eq!(argv(&paso(Shell::Fish)), ["fish", "-c", "x"]);
    }

    fn campo(id: &str, kind: FieldKind) -> Field {
        Field { id: id.into(), label: id.into(), kind, default: String::new() }
    }

    #[test]
    fn valores_de_los_campos() {
        let fields = [campo("d", FieldKind::List(vec!["azul".into(), "verde".into()])), campo("v", FieldKind::Text)];
        let vals = |d: &str, v: &str| HashMap::from([("d".to_string(), d.to_string()), ("v".to_string(), v.to_string())]);
        assert_eq!(env(&fields, &vals("verde", "$(rm -rf ~)")).unwrap(), [("d".into(), "verde".into()), ("v".into(), "$(rm -rf ~)".into())]);
        assert!(env(&fields, &vals("rojo", "v1")).is_err(), "lista fuera de opciones");
        assert!(env(&fields, &vals("azul", " ")).is_err(), "texto vacío");
        assert!(env(&fields, &vals("azul", "-rf")).is_err(), "texto con - inicial");
        assert!(env(&fields, &vals("azul", "v1\nrm")).is_err(), "salto de línea");
        assert!(env(&fields, &vals("azul", "v1\u{1b}[2J")).is_err(), "carácter de control");
        assert!(env(&fields, &HashMap::new()).is_err(), "falta el valor");
        assert!(env(&[campo("status", FieldKind::Text)], &HashMap::from([("status".into(), "x".into())])).is_err(), "id reservado");
    }

    #[test]
    fn siguiente_paso() {
        assert_eq!(next_step(&[None, None]), Some(0));
        assert_eq!(next_step(&[Some(0), None, None]), Some(1));
        assert_eq!(next_step(&[Some(0), Some(1), None]), Some(1), "un fallo no avanza");
        assert_eq!(next_step(&[None, Some(0), None]), Some(2), "tras el último que acabó bien");
        assert_eq!(next_step(&[Some(0), Some(0)]), None);
        assert_eq!(next_step(&[]), None);
    }

    #[test]
    fn demasiado_grande_y_sin_pasos() {
        let grande = format!("```sh\necho\n```\n{}", "x".repeat(MAX_BYTES));
        assert!(receta(&grande).unwrap_err().contains("demasiado grande"));
        assert!(receta("# Nota\n\n```json\n{}\n```\n").unwrap_err().contains("no tiene pasos"));
        let dir = std::env::temp_dir().join(format!("arusty-recetas-grande-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("g.md"), &grande).unwrap();
        assert!(read(&dir.join("g.md")).unwrap_err().contains("demasiado grande"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn filtro_y_lista() {
        let dir = std::env::temp_dir().join(format!("arusty-recetas-lista-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.md"), "+++\nnombre = \"Alfa\"\n+++\n```sh\nx\n```\n").unwrap();
        std::fs::write(dir.join("c.md"), "sin pasos").unwrap();
        std::fs::write(dir.join("n.toml"), "x").unwrap();
        let l = list(&dir);
        assert_eq!(l.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["Alfa", "c"]);
        assert_eq!(filter(&l, "RECETA: alf").len(), 1);
        assert_eq!(filter(&l, "").len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn registro_con_permisos_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("arusty-recetas-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = dir.join("recetas/r.log");
        let argv = ["sh".to_string(), "-e".into(), "-c".into(), "echo a\necho b".into()];
        let vars = [("destino".to_string(), "verde".to_string())];
        let out = "x".repeat(LOG_TAIL * 2);
        let e = LogEntry { when: "2026-12-12 10:00".into(), title: "1. Uno", argv: &argv, dir: Path::new("/tmp"), vars: &vars, code: 3, out: &out, err: "falló" };
        let line = log_line(&e);
        assert!(line.starts_with("== 2026-12-12 10:00 · 1. Uno · código 3\n"), "{line}");
        assert!(line.contains("variables: destino=verde\n") && line.contains("  echo a\n  echo b\n") && line.contains("  falló\n"));
        assert!(line.len() < LOG_TAIL + 500, "solo los últimos 4 KB de cada flujo");
        append_log(&log, &line).unwrap();
        append_log(&log, &line).unwrap();
        assert_eq!(std::fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&log).unwrap().matches("== ").count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn un_valor_no_se_ejecuta() {
        let marca = std::env::temp_dir().join(format!("arusty-no-debe-existir-{}", std::process::id()));
        let _ = std::fs::remove_file(&marca);
        let valor = format!("$(touch {})", marca.display());
        let step = Step { title: String::new(), note: vec![], shell: Shell::Sh, code: "printf %s \"$v\"".into(), confirm: false };
        let fields = [campo("v", FieldKind::Text)];
        let vars = env(&fields, &HashMap::from([("v".into(), valor.clone())])).unwrap();
        let run = crate::bang::spawn_argv_env(&argv(&step), Path::new("/tmp"), &vars, || {}).unwrap();
        let t = std::time::Instant::now();
        while !run.done() && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(run.state.lock().unwrap().out, valor, "el valor llega como texto literal");
        assert!(!marca.exists(), "el valor no se ejecutó");
    }
}
