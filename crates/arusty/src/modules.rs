//! Módulos personales: lectura del `.toml` de un módulo y de la salida JSON de su `leer`.
//! Módulo puro, sin egui.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    pub name: String,
    pub every: Duration,
    /// Lo que puede tardar `leer` antes de cortarlo (clave `limite`; 30 s por defecto).
    pub limit: Duration,
    pub read: Option<Vec<String>>,
    pub dir: PathBuf,
    pub buttons: Vec<Button>,
    pub alert: Alert,
}

/// Qué estados de bloque avisan con una notificación (clave `avisar`): `true` o `"error"`, solo el error;
/// `"aviso"`, también el aviso. Por defecto, ninguno.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Alert {
    #[default]
    Off,
    Error,
    Warn,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    pub label: String,
    pub command: Vec<String>,
    pub confirm: bool,
    pub fields: Vec<Field>,
    /// Texto que hay que escribir para confirmar (`confirmar_texto`); `None` si basta un clic.
    pub confirm_text: Option<String>,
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
    /// Valor que no se enseña y no entra en el argv: viaja en la variable de entorno `env` (`secret_env`).
    Secret { env: String },
}

// Formas del fichero. `deny_unknown_fields`: una errata (`confirmr`) no apaga la confirmación sin avisar.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModule {
    nombre: Option<String>,
    cada: Option<i64>,
    limite: Option<i64>,
    leer: Option<Vec<String>>,
    carpeta: Option<String>,
    avisar: Option<toml::Value>,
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
    confirmar_texto: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawField {
    id: String,
    etiqueta: String,
    tipo: String,
    opciones: Option<Vec<String>>,
    defecto: Option<String>,
    env: Option<String>,
}

/// `~/` al principio se cambia por la carpeta personal; nada más se expande.
pub(crate) fn expand(s: &str, home: &Path) -> String {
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

pub(crate) fn field_of(raw: RawField) -> Result<Field, String> {
    if raw.id.is_empty() || !raw.id.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_')) {
        return Err(format!("el id de campo `{}` solo admite [a-z0-9_]", raw.id));
    }
    if raw.env.is_some() && raw.tipo != "secreto" {
        return Err(format!("el campo `{}` lleva `env` y solo los campos `secreto` lo admiten", raw.id));
    }
    let kind = match raw.tipo.as_str() {
        "texto" => FieldKind::Text,
        // Un `defecto` de un secreto estaría escrito en claro en el `.toml` o en la salida de `leer`.
        "secreto" if raw.defecto.is_some() => return Err(format!("el campo `{}` es un secreto y no admite `defecto`", raw.id)),
        "secreto" => match raw.env {
            Some(e) if is_env_name(&e) => FieldKind::Secret { env: e },
            Some(e) => return Err(format!("el `env` `{e}` del campo `{}` no cumple [A-Z_][A-Z0-9_]*", raw.id)),
            None => return Err(format!("el campo `{}` es un secreto y necesita `env`", raw.id)),
        },
        "lista" => match raw.opciones {
            Some(o) if !o.is_empty() => FieldKind::List(o),
            _ => return Err(format!("el campo `{}` es una lista y necesita `opciones`", raw.id)),
        },
        t => return Err(format!("el campo `{}` tiene un tipo desconocido: `{t}` (texto, lista o secreto)", raw.id)),
    };
    Ok(Field { id: raw.id, label: raw.etiqueta, kind, default: raw.defecto.unwrap_or_default() })
}

fn is_env_name(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
        && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Un botón desde su forma cruda: la comparten los `[[boton]]` del `.toml` y los de los pasos de `leer`.
fn button_of(raw: RawButton, home: &Path) -> Result<Button, String> {
    if raw.confirmar_texto.as_deref() == Some("") {
        return Err(format!("el `confirmar_texto` de «{}» no puede estar vacío", raw.etiqueta));
    }
    let fields: Vec<Field> = raw.campo.into_iter().map(field_of).collect::<Result<_, _>>()?;
    let command = argv_of(raw.comando, &format!("el `comando` de «{}»", raw.etiqueta), home)?;
    for f in fields.iter().filter(|f| matches!(f.kind, FieldKind::Secret { .. })) {
        if command.iter().any(|el| el.contains(&format!("{{{}}}", f.id))) {
            return Err(format!("el secreto `{}` solo va por env: quita `{{{}}}` del `comando` de «{}»", f.id, f.id, raw.etiqueta));
        }
    }
    Ok(Button { command, confirm: raw.confirmar || raw.confirmar_texto.is_some(), fields, label: raw.etiqueta, confirm_text: raw.confirmar_texto })
}

/// Lee el `.toml` de un módulo. `stem` (nombre del fichero sin extensión) es el nombre si falta `nombre`.
pub fn parse(text: &str, stem: &str, home: &Path) -> Result<Module, String> {
    let raw: RawModule = toml::from_str(text).map_err(|e| e.to_string())?;
    let every = match raw.cada {
        None => 10,
        Some(n) if n >= 1 => n as u64,
        Some(_) => return Err("`cada` es de 1 segundo como mínimo".into()),
    };
    let limit = match raw.limite {
        None => crate::module_view::LEER_TIMEOUT,
        Some(n) if n >= 1 => Duration::from_secs(n as u64),
        Some(_) => return Err("`limite` es de 1 segundo como mínimo".into()),
    };
    let read = raw.leer.map(|v| argv_of(v, "`leer`", home)).transpose()?;
    let mut buttons = Vec::new();
    for b in raw.boton {
        buttons.push(button_of(b, home)?);
    }
    if read.is_none() && buttons.is_empty() {
        return Err("falta `leer` o algún `[[boton]]`".into());
    }
    let alert = match raw.avisar {
        None | Some(toml::Value::Boolean(false)) => Alert::Off,
        Some(toml::Value::Boolean(true)) => Alert::Error,
        Some(toml::Value::String(s)) if s == "error" => Alert::Error,
        Some(toml::Value::String(s)) if s == "aviso" => Alert::Warn,
        Some(v) => return Err(format!("`avisar` vale true, false, \"error\" o \"aviso\", no {v}")),
    };
    let dir = match raw.carpeta.as_deref() {
        None | Some("~") => home.to_path_buf(),
        Some(c) => PathBuf::from(expand(c, home)),
    };
    Ok(Module { name: raw.nombre.unwrap_or_else(|| stem.to_string()), every: Duration::from_secs(every), limit, read, dir, buttons, alert })
}

/// Carpeta de módulos: `$XDG_CONFIG_HOME/arusty/modulos` (por defecto `~/.config/arusty/modulos`).
pub fn dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".config"))
        .join("arusty/modulos")
}

/// Nombre y ruta de cada `.toml` de la carpeta, ordenados por nombre. Si un fichero no se lee bien, su nombre es el `stem`.
pub fn list(dir: &Path) -> Vec<(String, PathBuf)> {
    let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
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

/// Módulos de la paleta: los que contienen `query` en «Módulo: <nombre>», sin distinguir mayúsculas.
pub fn filter<'a>(list: &'a [(String, PathBuf)], query: &str) -> Vec<&'a (String, PathBuf)> {
    let q = crate::actions::fold(query);
    list.iter().filter(|(name, _)| crate::actions::fold(&format!("módulo: {name}")).contains(&q)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Normal,
    Ok,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Figure { title: String, value: String, state: State },
    Bar { title: String, value: f32, text: Option<String>, state: State },
    Parts { title: String, parts: Vec<(String, f32)>, state: State },
    Table { title: String, columns: Vec<String>, rows: Vec<Vec<String>>, state: State },
    /// Pasos de un proceso. Un paso mal formado deja el bloque entero en `Err` (el motivo, sin botones).
    Steps { title: String, steps: Result<Vec<Step>, String> },
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub title: String,
    pub detail: String,
    pub state: StepState,
    pub button: Option<Button>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StepState {
    Done,
    Current,
    Pending,
    Blocked,
    Manual,
    Error,
}

const STEP_STATES: [(&str, StepState); 6] = [
    ("hecho", StepState::Done),
    ("actual", StepState::Current),
    ("pendiente", StepState::Pending),
    ("bloqueado", StepState::Blocked),
    ("manual", StepState::Manual),
    ("error", StepState::Error),
];

impl Step {
    /// El botón solo se ofrece en el paso actual o en uno manual.
    pub fn shows_button(&self) -> bool {
        matches!(self.state, StepState::Current | StepState::Manual) && self.button.is_some()
    }
}

fn step(v: &serde_json::Value, home: &Path) -> Result<Step, String> {
    let text = |k: &str| v.get(k).map(cell).unwrap_or_default();
    let title = text("titulo");
    let est = v.get("estado").and_then(|s| s.as_str()).unwrap_or_default();
    let state = STEP_STATES
        .iter()
        .find(|(n, _)| *n == est)
        .map(|(_, s)| *s)
        .ok_or_else(|| format!("el paso «{title}» tiene un estado desconocido: `{est}`"))?;
    let button = match v.get("boton") {
        None | Some(serde_json::Value::Null) => None,
        Some(b) => {
            let raw: RawButton =
                serde_json::from_value(b.clone()).map_err(|e| format!("el botón del paso «{title}»: {e}"))?;
            let mut b = button_of(raw, home)?;
            b.confirm = true; // un botón de paso siempre pide confirmación
            Some(b)
        }
    };
    Ok(Step { title, detail: text("detalle"), state, button })
}

/// Texto de una celda o cifra: cadena tal cual, número sin decimales sobrantes.
fn cell(v: &serde_json::Value) -> String {
    use serde_json::Value::*;
    match v {
        String(s) => s.clone(),
        Null => std::string::String::new(),
        Number(n) if n.is_f64() => n.as_f64().unwrap_or_default().to_string(),
        other => other.to_string(),
    }
}

fn unit(v: Option<&serde_json::Value>) -> f32 {
    v.and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 1.0) as f32
}

fn block(v: &serde_json::Value, home: &Path) -> Block {
    let text = |k: &str| v.get(k).map(cell).unwrap_or_default();
    let title = text("titulo");
    let state = match v.get("estado").and_then(|s| s.as_str()) {
        Some("ok") => State::Ok,
        Some("aviso") => State::Warn,
        Some("error") => State::Error,
        _ => State::Normal,
    };
    match v.get("tipo").and_then(|t| t.as_str()).unwrap_or_default() {
        "cifra" => Block::Figure { title, value: text("valor"), state },
        "barra" => match v.get("partes").and_then(|p| p.as_array()) {
            Some(p) => Block::Parts {
                title,
                parts: p.iter().map(|x| (x.get("nombre").map(cell).unwrap_or_default(), unit(x.get("valor")))).collect(),
                state,
            },
            None => Block::Bar { title, value: unit(v.get("valor")), text: v.get("texto").map(cell), state },
        },
        "tabla" => {
            let columns: Vec<String> =
                v.get("columnas").and_then(|c| c.as_array()).map(|c| c.iter().map(cell).collect()).unwrap_or_default();
            let rows = v
                .get("filas")
                .and_then(|f| f.as_array())
                .map(|f| {
                    f.iter()
                        .map(|r| {
                            let mut row: Vec<String> =
                                r.as_array().map(|r| r.iter().map(cell).collect()).unwrap_or_default();
                            row.resize(columns.len(), String::new());
                            row
                        })
                        .collect()
                })
                .unwrap_or_default();
            Block::Table { title, columns, rows, state }
        }
        "pasos" => {
            let steps = match v.get("pasos").and_then(|p| p.as_array()) {
                Some(p) => p.iter().map(|s| step(s, home)).collect(),
                None => Err("falta la lista `pasos`".to_string()),
            };
            Block::Steps { title, steps }
        }
        otro => Block::Unknown(otro.to_string()),
    }
}

/// Lee la salida de `leer`: un objeto JSON con la lista `bloques`.
/// `home` expande el `~/` del `comando` de los botones de los pasos.
pub fn parse_output(stdout: &str, home: &Path) -> Result<Vec<Block>, String> {
    let v: serde_json::Value = serde_json::from_str(stdout).map_err(|e| format!("la salida no es JSON: {e}"))?;
    let list = v.get("bloques").and_then(|b| b.as_array()).ok_or("la salida no trae la lista `bloques`")?;
    Ok(list.iter().map(|b| block(b, home)).collect())
}

/// El JSON de `leer` de un bloque: el inverso de `block`. Lo devuelve la API local (`ctl.rs`, `modulos`).
pub fn block_json(b: &Block) -> serde_json::Value {
    use serde_json::json;
    // `0.8f32 as f64` es 0.800000011920929: pasar por el texto deja 0.8.
    let num = |v: &f32| v.to_string().parse::<f64>().unwrap_or(f64::from(*v));
    let with_state = |mut v: serde_json::Value, state: &State| {
        let s = match state {
            State::Normal => return v,
            State::Ok => "ok",
            State::Warn => "aviso",
            State::Error => "error",
        };
        v["estado"] = json!(s);
        v
    };
    match b {
        Block::Figure { title, value, state } => with_state(json!({"tipo": "cifra", "titulo": title, "valor": value}), state),
        Block::Bar { title, value, text, state } => {
            let mut v = json!({"tipo": "barra", "titulo": title, "valor": num(value)});
            if let Some(t) = text {
                v["texto"] = json!(t);
            }
            with_state(v, state)
        }
        Block::Parts { title, parts, state } => {
            let parts: Vec<_> = parts.iter().map(|(n, v)| json!({"nombre": n, "valor": num(v)})).collect();
            with_state(json!({"tipo": "barra", "titulo": title, "partes": parts}), state)
        }
        Block::Table { title, columns, rows, state } => with_state(json!({"tipo": "tabla", "titulo": title, "columnas": columns, "filas": rows}), state),
        Block::Steps { title, steps: Ok(steps) } => {
            let steps: Vec<_> = steps.iter().map(step_json).collect();
            json!({"tipo": "pasos", "titulo": title, "pasos": steps})
        }
        Block::Steps { title, steps: Err(e) } => json!({"tipo": "pasos", "titulo": title, "error": e}),
        Block::Unknown(t) => json!({"tipo": t}),
    }
}

fn step_json(s: &Step) -> serde_json::Value {
    use serde_json::json;
    let estado = STEP_STATES.iter().find(|(_, st)| *st == s.state).map_or("", |(n, _)| n);
    let mut v = json!({"titulo": s.title, "detalle": s.detail, "estado": estado});
    if let Some(b) = &s.button {
        let campos: Vec<_> = b
            .fields
            .iter()
            .map(|f| {
                let mut c = json!({"id": f.id, "etiqueta": f.label, "tipo": "texto", "defecto": f.default});
                match &f.kind {
                    FieldKind::List(o) => {
                        c["tipo"] = json!("lista");
                        c["opciones"] = json!(o);
                    }
                    FieldKind::Secret { env } => {
                        c["tipo"] = json!("secreto");
                        c["env"] = json!(env);
                        c.as_object_mut().map(|o| o.remove("defecto"));
                    }
                    FieldKind::Text => {}
                }
                c
            })
            .collect();
        let mut boton = json!({"etiqueta": b.label, "comando": b.command, "confirmar": b.confirm, "campo": campos});
        if let Some(t) = &b.confirm_text {
            boton["confirmar_texto"] = json!(t);
        }
        v["boton"] = boton;
    }
    v
}

/// Nombre y estado de cada bloque con estado: su `titulo` o, sin él, «bloque N» (su posición, desde 1).
fn states(blocks: &[Block]) -> Vec<(String, State)> {
    blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| match b {
            Block::Figure { title, state, .. }
            | Block::Bar { title, state, .. }
            | Block::Parts { title, state, .. }
            | Block::Table { title, state, .. } => {
                Some((if title.is_empty() { format!("bloque {}", i + 1) } else { title.clone() }, *state))
            }
            Block::Steps { title, steps } => {
                let failed = steps.as_ref().map_or(true, |s| s.iter().any(|s| s.state == StepState::Error));
                Some((if title.is_empty() { format!("bloque {}", i + 1) } else { title.clone() }, if failed { State::Error } else { State::Normal }))
            }
            Block::Unknown(_) => None,
        })
        .collect()
}

fn state_label(s: State) -> &'static str {
    match s {
        State::Normal => "sin estado",
        State::Ok => "ok",
        State::Warn => "aviso",
        State::Error => "error",
    }
}

/// Bloques que entran en un estado entre dos lecturas de `leer`: nombre (`states`) y estado nuevo. Se emparejan por
/// nombre; uno que no estaba antes no cuenta, así que la primera lectura (`before` vacío) no da nada.
pub fn transitions(before: &[Block], after: &[Block]) -> Vec<(String, State)> {
    let old = states(before);
    states(after).into_iter().filter(|(name, now)| old.iter().find(|(n, _)| n == name).is_some_and(|(_, was)| was != now)).collect()
}

/// Notificaciones (título y cuerpo) entre dos lecturas de `leer`: una por bloque que entra en un estado que avisa
/// (o pasa de aviso a error) y otra por bloque que sale de él. Los bloques se emparejan por nombre (`states`); uno
/// que no estaba antes no avisa, así que la primera lectura (`before` vacío) nunca avisa.
pub fn alerts(module: &str, alert: Alert, before: &[Block], after: &[Block]) -> Vec<(String, String)> {
    let alarming = |s: State| match s {
        State::Error => alert != Alert::Off,
        State::Warn => alert == Alert::Warn,
        _ => false,
    };
    let old = states(before);
    let mut out = Vec::new();
    for (name, now) in transitions(before, after) {
        let Some(&(_, was)) = old.iter().find(|(n, _)| *n == name) else { continue };
        let body = if alarming(now) {
            format!("Pasa a {}", state_label(now))
        } else if alarming(was) && now == State::Ok {
            "Vuelve a ok".to_string()
        } else if alarming(was) {
            format!("Ya no está en {}: ahora {}", state_label(was), state_label(now))
        } else {
            continue;
        };
        out.push((format!("{module}: {name}"), body));
    }
    out
}

/// Índices de bloque por fila: `Figure` y `Bar` seguidos comparten fila hasta `per_row`; el resto va solo.
pub fn layout(blocks: &[Block], per_row: usize) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut open = false; // la última fila admite más bloques sueltos
    for (i, b) in blocks.iter().enumerate() {
        if !matches!(b, Block::Figure { .. } | Block::Bar { .. }) {
            rows.push(vec![i]);
            open = false;
        } else if open && rows.last().is_some_and(|r| r.len() < per_row) {
            rows.last_mut().unwrap().push(i);
        } else {
            rows.push(vec![i]);
            open = true;
        }
    }
    rows
}

/// Argv final de un botón: cambia `{id}` por el valor del campo `id` (solo de campos declarados; otras llaves quedan
/// igual). Cada valor entra entero en su elemento, sin shell. Un valor no se vuelve a sustituir. Los campos secretos
/// no se validan aquí ni entran en el argv: `secret_env` los valida y los lleva por variable de entorno.
pub fn argv(button: &Button, values: &HashMap<String, String>) -> Result<Vec<String>, String> {
    for f in &button.fields {
        let v = values.get(&f.id).ok_or_else(|| format!("falta el valor de «{}»", f.label))?;
        match &f.kind {
            FieldKind::Text if v.trim().is_empty() => return Err(format!("«{}» está vacío", f.label)),
            FieldKind::Text if v.starts_with('-') => return Err(format!("«{}» no puede empezar por `-`", f.label)),
            FieldKind::List(opts) if !opts.contains(v) => return Err(format!("«{}»: `{v}` no es una opción", f.label)),
            _ => {}
        }
    }
    Ok(button.command.iter().map(|el| substitute(el, &button.fields, values)).collect())
}

/// `(variable, valor)` de cada campo secreto de un botón. Un secreto vacío es un error: no se ejecuta.
pub fn secret_env(button: &Button, values: &HashMap<String, String>) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for f in &button.fields {
        if let FieldKind::Secret { env } = &f.kind {
            let v = values.get(&f.id).ok_or_else(|| format!("falta el valor de «{}»", f.label))?;
            if v.is_empty() {
                return Err(format!("«{}» está vacío", f.label));
            }
            out.push((env.clone(), v.clone()));
        }
    }
    Ok(out)
}

fn substitute(el: &str, fields: &[Field], values: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = el;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let hit = tail.find('}').and_then(|end| {
            let id = &tail[1..end];
            fields.iter().any(|f| f.id == id && !matches!(f.kind, FieldKind::Secret { .. })).then(|| (values[id].as_str(), end + 1))
        });
        match hit {
            Some((v, used)) => {
                out.push_str(v);
                rest = &tail[used..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// Botón en marcha de cada módulo (por ruta del `.toml`), compartido entre los paneles que lo tienen abierto.
static RUNNING: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

fn running_map() -> std::sync::MutexGuard<'static, HashMap<PathBuf, String>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reserva el botón del módulo; false si ya tiene uno en marcha.
pub fn claim(path: &Path, label: &str) -> bool {
    let mut m = running_map();
    if m.contains_key(path) {
        return false;
    }
    m.insert(path.to_path_buf(), label.to_string());
    true
}

pub fn release(path: &Path) {
    running_map().remove(path);
}

/// Etiqueta del botón en marcha de ese módulo.
pub fn running(path: &Path) -> Option<String> {
    running_map().get(path).cloned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn block_json_vuelve_al_mismo_bloque() {
        let blocks = vec![
            Block::Figure { title: "Servicio web".into(), value: "sano".into(), state: State::Ok },
            Block::Bar { title: "Disco".into(), value: 0.25, text: Some("25 %".into()), state: State::Normal },
            Block::Bar { title: "RAM".into(), value: 0.5, text: None, state: State::Warn },
            Block::Parts { title: "Carga".into(), parts: vec![("azul".into(), 0.75), ("verde".into(), 0.125)], state: State::Error },
            Block::Table { title: "Pods".into(), columns: vec!["nombre".into(), "estado".into()], rows: vec![vec!["a".into(), "ok".into()]], state: State::Normal },
            Block::Unknown("grafica".into()),
        ];
        assert_eq!(block_json(&blocks[2])["valor"], serde_json::json!(0.5));
        assert_eq!(block_json(&Block::Bar { title: String::new(), value: 0.8, text: None, state: State::Normal })["valor"].to_string(), "0.8");
        let json = serde_json::json!({ "bloques": blocks.iter().map(block_json).collect::<Vec<_>>() });
        assert_eq!(parse_output(&json.to_string(), Path::new("/casa")).unwrap(), blocks);
    }

    use super::*;

    #[test]
    fn filtro_de_la_paleta() {
        let l = vec![("Contenedores".to_string(), PathBuf::from("/m/c.toml")), ("Disco".into(), "/m/d.toml".into())];
        assert_eq!(filter(&l, "módulo: con").len(), 1);
        assert_eq!(filter(&l, "").len(), 2);
        assert_eq!(filter(&l, "DISCO")[0].0, "Disco");
    }
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[test]
    fn limite_de_leer() {
        let home = Path::new("/h");
        assert_eq!(parse("leer = [\"x\"]", "m", home).unwrap().limit, Duration::from_secs(30));
        assert_eq!(parse("leer = [\"x\"]\nlimite = 90", "m", home).unwrap().limit, Duration::from_secs(90));
        assert!(parse("leer = [\"x\"]\nlimite = 0", "m", home).unwrap_err().contains("limite"));
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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
    fn clave_avisar() {
        let alerta = |t: &str| parse(&format!("leer = [\"x\"]\n{t}"), "m", Path::new("/h")).map(|m| m.alert);
        assert_eq!(alerta(""), Ok(Alert::Off));
        assert_eq!(alerta("avisar = false"), Ok(Alert::Off));
        assert_eq!(alerta("avisar = true"), Ok(Alert::Error));
        assert_eq!(alerta("avisar = \"error\""), Ok(Alert::Error));
        assert_eq!(alerta("avisar = \"aviso\""), Ok(Alert::Warn));
        assert!(alerta("avisar = \"siempre\"").unwrap_err().contains("avisar"));
        assert!(alerta("avisar = 1").is_err());
    }

    fn cifra(title: &str, state: State) -> Block {
        Block::Figure { title: title.into(), value: "1".into(), state }
    }

    #[test]
    fn alertas_solo_al_cambiar_de_estado() {
        let ok = [cifra("Disco", State::Ok)];
        let error = [cifra("Disco", State::Error)];
        let aviso = [cifra("Disco", State::Warn)];
        let avisos = |a: Alert, antes: &[Block], ahora: &[Block]| alerts("Máquina", a, antes, ahora);
        assert_eq!(avisos(Alert::Error, &ok, &error), [("Máquina: Disco".to_string(), "Pasa a error".to_string())]);
        assert!(avisos(Alert::Error, &error, &error).is_empty(), "sigue en error: no se repite");
        assert_eq!(avisos(Alert::Error, &error, &ok)[0].1, "Vuelve a ok");
        assert!(avisos(Alert::Off, &ok, &error).is_empty(), "sin `avisar`, nada");
        assert!(avisos(Alert::Error, &ok, &aviso).is_empty(), "el aviso solo avisa con avisar = \"aviso\"");
        assert_eq!(avisos(Alert::Warn, &ok, &aviso)[0].1, "Pasa a aviso");
        assert_eq!(avisos(Alert::Warn, &aviso, &error)[0].1, "Pasa a error");
        assert_eq!(avisos(Alert::Error, &error, &aviso)[0].1, "Ya no está en error: ahora aviso");
        assert!(avisos(Alert::Error, &[], &error).is_empty(), "la primera lectura no avisa");
        assert!(avisos(Alert::Error, &ok, &[cifra("Otro", State::Error)]).is_empty(), "un bloque nuevo no avisa");
    }

    #[test]
    fn transiciones_de_bloque() {
        let ok = [cifra("Servicio web", State::Ok), cifra("Servicio api", State::Ok)];
        let error = [cifra("Servicio web", State::Error), cifra("Servicio api", State::Ok)];
        assert!(transitions(&[], &error).is_empty(), "la primera lectura no da nada");
        assert_eq!(transitions(&ok, &error), [("Servicio web".to_string(), State::Error)], "entrar en error sí");
        assert!(transitions(&error, &error).is_empty(), "seguir en error no");
        assert_eq!(transitions(&error, &ok), [("Servicio web".to_string(), State::Ok)]);
    }

    #[test]
    fn alertas_de_bloques_sin_titulo_van_por_posicion() {
        let antes = [Block::Unknown("x".into()), cifra("", State::Ok)];
        let ahora = [Block::Unknown("x".into()), cifra("", State::Error)];
        assert_eq!(alerts("M", Alert::Error, &antes, &ahora)[0].0, "M: bloque 2");
    }

    #[cfg(unix)]
    #[test]
    fn solo_se_expande_la_tilde_inicial() {
        let m = parse("leer = [\"~/a\", \"x~/b\", \"$HOME\", \"~\"]", "m", Path::new("/h")).unwrap();
        assert_eq!(m.read.unwrap(), ["/h/a", "x~/b", "$HOME", "~"]);
    }

    #[test]
    fn lista_de_la_carpeta() {
        let tmp = std::env::temp_dir().join(format!("arusty-modulos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("b.toml"), "nombre = \"Alfa\"\nleer = [\"x\"]").unwrap();
        std::fs::write(tmp.join("c.toml"), "esto no es toml {").unwrap();
        std::fs::write(tmp.join("nota.txt"), "nada").unwrap();
        assert_eq!(list(&tmp).iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["Alfa", "c"]);
        assert!(list(Path::new("/no/existe")).is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    const SALIDA_DEL_SPEC: &str = r#"{"bloques": [
  {"tipo": "cifra", "titulo": "En marcha", "valor": "3", "estado": "ok"},
  {"tipo": "barra", "titulo": "Disco", "valor": 0.62, "texto": "62 %", "estado": "aviso"},
  {"tipo": "barra", "titulo": "Reparto", "partes": [{"nombre": "A", "valor": 0.9}, {"nombre": "B", "valor": 0.1}]},
  {"tipo": "tabla", "columnas": ["Nombre", "Estado"], "filas": [["web", "arriba"], ["cola", "parado"]]}
]}"#;

    #[test]
    fn bloques_del_spec() {
        let b = parse_output(SALIDA_DEL_SPEC, Path::new("/casa")).unwrap();
        assert_eq!(b[0], Block::Figure { title: "En marcha".into(), value: "3".into(), state: State::Ok });
        assert_eq!(
            b[1],
            Block::Bar { title: "Disco".into(), value: 0.62, text: Some("62 %".into()), state: State::Warn }
        );
        assert_eq!(
            b[2],
            Block::Parts {
                title: "Reparto".into(),
                parts: vec![("A".into(), 0.9), ("B".into(), 0.1)],
                state: State::Normal
            }
        );
        assert_eq!(
            b[3],
            Block::Table {
                title: String::new(),
                columns: vec!["Nombre".into(), "Estado".into()],
                rows: vec![vec!["web".into(), "arriba".into()], vec!["cola".into(), "parado".into()]],
                state: State::Normal
            }
        );
    }

    #[test]
    fn valores_raros() {
        let b = parse_output(
            r#"{"bloques":[{"tipo":"cifra","valor":7},{"tipo":"barra","valor":1.5},{"tipo":"grafico"},
            {"tipo":"tabla","columnas":["a","b"],"filas":[["1","2","3"],[4]]}]}"#,
            Path::new("/casa"),
        )
        .unwrap();
        assert_eq!(b[0], Block::Figure { title: String::new(), value: "7".into(), state: State::Normal });
        assert!(matches!(b[1], Block::Bar { value, .. } if value == 1.0), "se recorta a 0–1");
        assert_eq!(b[2], Block::Unknown("grafico".into()));
        assert!(matches!(&b[3], Block::Table { rows, .. }
            if rows == &vec![vec!["1".to_string(), "2".into()], vec!["4".into(), String::new()]]));
    }

    #[test]
    fn salida_que_no_vale() {
        assert!(parse_output("hola", Path::new("/casa")).is_err());
        assert!(parse_output("{\"otra\": 1}", Path::new("/casa")).is_err());
    }

    #[test]
    fn filas_de_bloques() {
        let cifra = || Block::Figure { title: String::new(), value: "1".into(), state: State::Normal };
        let partes = || Block::Parts { title: String::new(), parts: vec![], state: State::Normal };
        let tabla = || Block::Table { title: String::new(), columns: vec![], rows: vec![], state: State::Normal };
        let barra = || Block::Bar { title: String::new(), value: 0.5, text: None, state: State::Normal };
        let bloques = [cifra(), cifra(), barra(), partes(), cifra(), tabla()];
        assert_eq!(layout(&bloques, 2), vec![vec![0, 1], vec![2], vec![3], vec![4], vec![5]]);
        assert_eq!(layout(&bloques, 4), vec![vec![0, 1, 2], vec![3], vec![4], vec![5]]);
    }

    fn boton<const N: usize>(command: [&str; N], field: Field) -> Button {
        Button {
            label: "b".into(),
            command: command.iter().map(|s| s.to_string()).collect(),
            confirm: false,
            fields: vec![field],
            confirm_text: None,
        }
    }
    fn texto(id: &str) -> Field {
        Field { id: id.into(), label: id.into(), kind: FieldKind::Text, default: String::new() }
    }
    fn lista<const N: usize>(id: &str, opts: [&str; N]) -> Field {
        let kind = FieldKind::List(opts.iter().map(|s| s.to_string()).collect());
        Field { id: id.into(), label: id.into(), kind, default: String::new() }
    }
    fn vals(k: &str, v: &str) -> HashMap<String, String> {
        HashMap::from([(k.to_string(), v.to_string())])
    }

    #[test]
    fn valor_con_shell_es_un_solo_argumento() {
        let b = boton(["echo", "hola {x}"], texto("x"));
        assert_eq!(argv(&b, &vals("x", "a b; $(rm -rf ~) 'c'")).unwrap(), ["echo", "hola a b; $(rm -rf ~) 'c'"]);
    }

    #[test]
    fn llaves_que_no_son_campos_quedan_igual() {
        let b = boton(["docker", "inspect", "--format", "{{.State.Status}}", "{c}"], lista("c", ["web"]));
        let a = argv(&b, &vals("c", "web")).unwrap();
        assert_eq!(a[3], "{{.State.Status}}");
        assert_eq!(a[4], "web");
    }

    #[test]
    fn un_valor_no_se_vuelve_a_sustituir() {
        let mut b = boton(["x", "{a}"], texto("a"));
        b.fields.push(texto("b"));
        let v = HashMap::from([("a".to_string(), "{b}".to_string()), ("b".to_string(), "zz".to_string())]);
        assert_eq!(argv(&b, &v).unwrap(), ["x", "{b}"]);
    }

    #[test]
    fn valores_rechazados() {
        assert!(argv(&boton(["x", "{t}"], texto("t")), &vals("t", "")).is_err());
        assert!(argv(&boton(["x", "{t}"], texto("t")), &vals("t", "--force")).is_err());
        assert!(argv(&boton(["x", "{c}"], lista("c", ["web"])), &vals("c", "db")).is_err());
        assert!(argv(&boton(["x", "{t}"], texto("t")), &HashMap::new()).is_err());
    }

    #[test]
    fn un_boton_por_modulo() {
        let p = Path::new("/m/uno.toml");
        assert!(claim(p, "Reiniciar"));
        assert!(!claim(p, "Parar"));
        assert_eq!(running(p).as_deref(), Some("Reiniciar"));
        release(p);
        assert!(claim(p, "Parar"));
        release(p);
        assert_eq!(running(p), None);
    }

    fn pasos(json: &str) -> Block {
        let salida = format!(r#"{{"bloques":[{{"tipo":"pasos","titulo":"Entrega","pasos":{json}}}]}}"#);
        parse_output(&salida, Path::new("/casa")).unwrap().remove(0)
    }

    #[cfg(unix)]
    #[test]
    fn pasos_se_leen_con_estado_y_boton() {
        let b = pasos(
            r#"[{"titulo":"Construir","estado":"hecho"},
            {"titulo":"Arrancar","detalle":"el verde","estado":"actual",
             "boton":{"etiqueta":"Arrancar","comando":["~/x.py","arrancar","verde"]}},
            {"titulo":"Cortar","estado":"bloqueado","boton":{"etiqueta":"Cortar","comando":["c"]}}]"#,
        );
        let Block::Steps { title, steps: Ok(steps) } = b else { panic!("{b:?}") };
        assert_eq!(title, "Entrega");
        assert_eq!(steps[0].state, StepState::Done);
        assert_eq!(steps[1].detail, "el verde");
        assert_eq!(steps[1].button.as_ref().unwrap().command, ["/casa/x.py", "arrancar", "verde"]);
        assert!(steps[1].shows_button());
        assert!(!steps[0].shows_button());
        assert!(!steps[2].shows_button(), "bloqueado no enseña su botón");
    }

    #[test]
    fn un_boton_de_paso_siempre_confirma() {
        let b = pasos(r#"[{"titulo":"a","estado":"actual","boton":{"etiqueta":"A","comando":["a"],"confirmar":false,"confirmar_texto":"verde"}}]"#);
        let Block::Steps { steps: Ok(steps), .. } = b else { panic!("{b:?}") };
        let button = steps[0].button.as_ref().unwrap();
        assert!(button.confirm);
        assert_eq!(button.confirm_text.as_deref(), Some("verde"));
    }

    #[test]
    fn paso_mal_formado_es_error_del_bloque() {
        for malo in [
            r#"[{"titulo":"a","estado":"raro"}]"#,
            r#"[{"titulo":"a","estado":"actual","boton":{"etiqueta":"A","comando":[]}}]"#,
            r#"[{"titulo":"a","estado":"actual","boton":{"etiqueta":"A","comando":["a"],"confirmr":true}}]"#,
        ] {
            assert!(matches!(pasos(malo), Block::Steps { steps: Err(_), .. }), "{malo}");
        }
        let salida = r#"{"bloques":[{"tipo":"pasos","pasos":[{"estado":"raro"}]},{"tipo":"cifra","valor":"1"}]}"#;
        assert_eq!(parse_output(salida, Path::new("/casa")).unwrap().len(), 2);
    }

    #[test]
    fn pasos_ida_y_vuelta() {
        let boton = Button {
            label: "Arrancar".into(),
            command: vec!["/casa/x.py".into(), "verde".into()],
            confirm: true,
            fields: vec![lista("c", ["web", "db"]), texto("t")],
            confirm_text: Some("verde".into()),
        };
        let b = Block::Steps {
            title: "Entrega".into(),
            steps: Ok(vec![
                Step { title: "a".into(), detail: String::new(), state: StepState::Done, button: None },
                Step { title: "b".into(), detail: "d".into(), state: StepState::Current, button: Some(boton) },
                Step { title: "c".into(), detail: String::new(), state: StepState::Manual, button: None },
            ]),
        };
        let json = serde_json::json!({ "bloques": [block_json(&b)] });
        assert_eq!(parse_output(&json.to_string(), Path::new("/casa")).unwrap(), vec![b]);
    }

    #[test]
    fn un_paso_con_error_da_estado_error() {
        let con = pasos(r#"[{"titulo":"a","estado":"hecho"},{"titulo":"b","estado":"error"}]"#);
        let sin = pasos(r#"[{"titulo":"a","estado":"hecho"}]"#);
        assert_eq!(states(&[con]), vec![("Entrega".to_string(), State::Error)]);
        assert_eq!(states(&[sin]), vec![("Entrega".to_string(), State::Normal)]);
    }

    fn secreto(id: &str, env: &str) -> Field {
        Field { id: id.into(), label: "Contraseña".into(), kind: FieldKind::Secret { env: env.into() }, default: String::new() }
    }

    fn boton_secreto() -> Button {
        Button {
            label: "Entrar".into(),
            command: vec!["x".into(), "{u}".into()],
            confirm: false,
            fields: vec![texto("u"), secreto("clave", "CLAVE_DE_PRUEBA")],
            confirm_text: None,
        }
    }

    #[test]
    fn secreto_va_por_env() {
        let b = boton_secreto();
        let valores = HashMap::from([("u".to_string(), "ana".to_string()), ("clave".to_string(), "a b$\"c".to_string())]);
        assert_eq!(secret_env(&b, &valores).unwrap(), vec![("CLAVE_DE_PRUEBA".to_string(), "a b$\"c".to_string())]);
        assert_eq!(argv(&b, &valores).unwrap(), ["x", "ana"]);
        assert!(argv(&b, &valores).unwrap().iter().all(|a| !a.contains("a b")));
    }

    #[test]
    fn secreto_vacio_no_deja_ejecutar() {
        let b = boton_secreto();
        let valores = HashMap::from([("u".to_string(), "ana".to_string()), ("clave".to_string(), String::new())]);
        let e = secret_env(&b, &valores).unwrap_err();
        assert!(e.contains("Contraseña"), "{e}");
    }

    fn con_boton(campos: &str, comando: &str) -> Result<Module, String> {
        let t = format!("[[boton]]\netiqueta = \"B\"\ncomando = {comando}\n{campos}");
        parse(&t, "m", Path::new("/casa"))
    }

    #[test]
    fn secreto_en_el_comando_es_error() {
        let campo = "[[boton.campo]]\nid = \"clave\"\netiqueta = \"M\"\ntipo = \"secreto\"\nenv = \"CLAVE_DE_PRUEBA\"\n";
        let e = con_boton(campo, r#"["x", "{clave}"]"#).unwrap_err();
        assert!(e.contains("solo va por env"), "{e}");
        assert!(con_boton(campo, r#"["x"]"#).is_ok());
    }

    #[test]
    fn env_mal_formado_es_error() {
        let c = |tipo: &str, env: &str| format!("[[boton.campo]]\nid = \"m\"\netiqueta = \"M\"\ntipo = \"{tipo}\"\nenv = \"{env}\"\n");
        assert!(con_boton(&c("secreto", "km-pass"), r#"["x"]"#).is_err());
        assert!(con_boton(&c("secreto", ""), r#"["x"]"#).is_err());
        assert!(con_boton(&c("secreto", "1KM"), r#"["x"]"#).is_err());
        assert!(con_boton(&c("texto", "CLAVE_PASS"), r#"["x"]"#).is_err());
        assert!(con_boton("[[boton.campo]]\nid = \"m\"\netiqueta = \"M\"\ntipo = \"secreto\"\n", r#"["x"]"#).is_err(), "falta env");
        assert!(con_boton(&c("secreto", "_CLAVE_1"), r#"["x"]"#).is_ok());
    }

    #[test]
    fn confirmar_texto_se_lee() {
        let m = parse("[[boton]]\netiqueta = \"B\"\ncomando = [\"x\"]\nconfirmar_texto = \"verde\"\n", "m", Path::new("/casa")).unwrap();
        assert_eq!(m.buttons[0].confirm_text.as_deref(), Some("verde"));
        assert!(m.buttons[0].confirm);
        let vacio = "[[boton]]\netiqueta = \"B\"\ncomando = [\"x\"]\nconfirmar_texto = \"\"\n";
        assert!(parse(vacio, "m", Path::new("/casa")).is_err());
    }

    #[test]
    fn secreto_ida_y_vuelta() {
        let boton = Button { confirm: true, ..boton_secreto() };
        let b = Block::Steps {
            title: "D".into(),
            steps: Ok(vec![Step { title: "a".into(), detail: String::new(), state: StepState::Current, button: Some(Button { command: vec!["x".into()], ..boton }) }]),
        };
        let json = serde_json::json!({ "bloques": [block_json(&b)] });
        assert_eq!(parse_output(&json.to_string(), Path::new("/casa")).unwrap(), vec![b]);
    }

    #[test]
    fn un_secreto_no_lleva_defecto() {
        let campo = "[[boton.campo]]\nid = \"m\"\netiqueta = \"M\"\ntipo = \"secreto\"\nenv = \"CLAVE_PASS\"\ndefecto = \"x\"\n";
        let e = con_boton(campo, r#"["x"]"#).unwrap_err();
        assert!(e.contains("defecto"), "{e}");
        let paso = Step { title: "a".into(), detail: String::new(), state: StepState::Current, button: Some(Button { confirm: true, ..boton_secreto() }) };
        let json = step_json(&paso);
        assert_eq!(json["boton"]["campo"][1]["env"], "CLAVE_DE_PRUEBA", "{json}");
        assert_eq!(json["boton"]["campo"][1].get("defecto"), None, "{json}");
    }

    #[test]
    fn pasos_rotos_dan_estado_error() {
        let roto = pasos(r#"[{"titulo":"a","estado":"raro"}]"#);
        assert_eq!(states(&[roto]), vec![("Entrega".to_string(), State::Error)]);
    }
}
