//! Reglas «cuando X, entonces Y» de `~/.config/arusty/reglas.toml`: un hecho de una sesión (cambio de estado o
//! herramienta) o de un módulo (bloque que cambia de estado) lanza una notificación o propone un mensaje a una sesión.
//! Módulo puro, sin egui: `parse` lee el fichero, `matches` y `render` deciden y escriben, `Limiter` frena los bucles.

use crate::modules::State;
use serde::Deserialize;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use toml::Spanned;

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub name: String,
    /// Tiempo mínimo entre dos disparos de esta regla para la misma sesión (o el mismo bloque).
    pub every: Duration,
    pub when: When,
    pub then: Then,
}

#[derive(Clone, Debug, PartialEq)]
pub enum When {
    /// La sesión entra en `state`. `failure`: subcadena del tipo de error (`live::failure_kind`), solo con `Failed`.
    Status { state: SessionState, filter: Filter, failure: Option<String> },
    /// El agente va a usar una herramienta cuyo detalle («Bash aws elbv2 …») contiene `text`.
    Tool { text: String, filter: Filter },
    /// Un bloque del módulo cuyo `nombre` contiene `module` (y cuyo título contiene `block`, si hay) entra en `state`.
    Block { module: String, block: Option<String>, state: State },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionState {
    YourTurn,
    Permission,
    Failed,
    Closed,
    Running,
    /// Una herramienta colgada (`LiveStates::check_stuck`). No es un estado de `live::Status`: llega como hecho suelto.
    Stuck,
}

/// Filtros de sesión: subcadenas sin distinguir mayúsculas. `None`: cualquiera.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    pub project: Option<String>,
    pub title: Option<String>,
    pub account: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Then {
    pub notify: Option<String>,
    pub message: Option<String>,
    /// Sesión que recibe `message`; `None`: la misma que disparó.
    pub target: Option<Filter>,
}

/// Un hecho que Arusty ya conoce. `project`, `title` y `account` son los de la barra lateral y del panel: `None` si no
/// se saben (una sesión sin panel no tiene cuenta).
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// `detail`: el motivo del permiso, el texto del error o la herramienta colgada, si lo hay.
    Status {
        session: String,
        state: SessionState,
        project: Option<String>,
        title: Option<String>,
        account: Option<String>,
        failure: Option<String>,
        detail: Option<String>,
    },
    Tool { session: String, detail: String, project: Option<String>, title: Option<String>, account: Option<String> },
    Block { module: String, block: String, state: State },
}

impl Fact {
    /// Sesión del hecho; `None` en un bloque de módulo.
    pub fn session(&self) -> Option<&str> {
        match self {
            Fact::Status { session, .. } | Fact::Tool { session, .. } => Some(session),
            Fact::Block { .. } => None,
        }
    }

    /// Lo que frena `Limiter`: la sesión o, en un módulo, el módulo y el bloque.
    pub fn key(&self) -> String {
        match self {
            Fact::Block { module, block, .. } => format!("{module}\u{0}{block}"),
            _ => self.session().unwrap_or_default().to_string(),
        }
    }
}

/// `espera` por defecto y mínima, en segundos.
const EVERY_DEFAULT: u64 = 60;
const EVERY_MIN: i64 = 10;
/// Una notificación o un mensaje se cortan a estos caracteres.
pub const MAX_TEXT: usize = 2000;

const SESSION_WORDS: [(&str, SessionState); 6] = [
    ("tu-turno", SessionState::YourTurn),
    ("permiso", SessionState::Permission),
    ("fallo", SessionState::Failed),
    ("cerrada", SessionState::Closed),
    ("corriendo", SessionState::Running),
    ("colgada", SessionState::Stuck),
];
const BLOCK_WORDS: [(&str, State); 3] = [("ok", State::Ok), ("aviso", State::Warn), ("error", State::Error)];

fn session_word(s: SessionState) -> &'static str {
    SESSION_WORDS.iter().find(|(_, v)| *v == s).map_or("", |(w, _)| w)
}

fn block_word(s: State) -> &'static str {
    BLOCK_WORDS.iter().find(|(_, v)| *v == s).map_or("", |(w, _)| w)
}

// Formas del fichero. `deny_unknown_fields`: una errata (`destno`) es un error con su línea, no una regla que no avisa.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    regla: Vec<RawRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    nombre: Spanned<String>,
    espera: Option<Spanned<i64>>,
    cuando: Spanned<RawWhen>,
    entonces: Spanned<RawThen>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWhen {
    estado: Option<Spanned<String>>,
    herramienta: Option<String>,
    modulo: Option<String>,
    bloque: Option<Spanned<String>>,
    fallo: Option<Spanned<String>>,
    proyecto: Option<Spanned<String>>,
    titulo: Option<Spanned<String>>,
    cuenta: Option<Spanned<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawThen {
    notificar: Option<String>,
    mensaje: Option<Spanned<String>>,
    destino: Option<Spanned<RawFilter>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFilter {
    proyecto: Option<String>,
    titulo: Option<String>,
    cuenta: Option<String>,
}

/// Error de una regla: posición en bytes dentro de su trozo de texto y mensaje.
type Bad = (usize, String);

fn bad<T>(at: &Spanned<T>, msg: impl Into<String>) -> Bad {
    (at.span().start, msg.into())
}

fn rule_of(raw: RawRule) -> Result<Rule, Bad> {
    let every = match &raw.espera {
        None => Duration::from_secs(EVERY_DEFAULT),
        Some(e) if *e.get_ref() >= EVERY_MIN => Duration::from_secs(*e.get_ref() as u64),
        Some(e) => return Err(bad(e, format!("`espera` es de {EVERY_MIN} segundos como mínimo"))),
    };
    let when_at = raw.cuando.span().start;
    let w = raw.cuando.into_inner();
    let session_filter = || Filter {
        project: w.proyecto.as_ref().map(|s| s.get_ref().clone()),
        title: w.titulo.as_ref().map(|s| s.get_ref().clone()),
        account: w.cuenta.as_ref().map(|s| s.get_ref().clone()),
    };
    let word = |s: &Spanned<String>| s.get_ref().trim().to_lowercase();
    let triggers = usize::from(w.modulo.is_some()) + usize::from(w.herramienta.is_some()) + usize::from(w.estado.is_some() && w.modulo.is_none());
    if triggers == 0 {
        return Err((when_at, "`cuando` necesita un disparador: `estado`, `herramienta` o `modulo`".into()));
    }
    if triggers > 1 {
        return Err((when_at, "`cuando` lleva más de un disparador: elige uno de `estado`, `herramienta` o `modulo`".into()));
    }
    if let (Some(b), None) = (&w.bloque, &w.modulo) {
        return Err(bad(b, "`bloque` solo vale con `modulo`"));
    }
    if let Some(f) = &w.fallo
        && w.estado.as_ref().map(word).as_deref() != Some("fallo")
    {
        return Err(bad(f, "`fallo` solo vale con `estado = \"fallo\"`"));
    }
    let when = if let Some(module) = w.modulo.clone() {
        if let Some(f) = [&w.proyecto, &w.titulo, &w.cuenta, &w.fallo].into_iter().flatten().next() {
            return Err(bad(f, "`proyecto`, `titulo`, `cuenta` y `fallo` son filtros de sesión: no valen con `modulo`"));
        }
        let Some(e) = &w.estado else { return Err((when_at, "con `modulo` falta `estado`: ok, aviso o error".into())) };
        let Some(&(_, state)) = BLOCK_WORDS.iter().find(|(k, _)| *k == word(e)) else {
            return Err(bad(e, format!("con `modulo`, `estado` es de bloque: ok, aviso o error, no «{}»", e.get_ref())));
        };
        When::Block { module, block: w.bloque.as_ref().map(|b| b.get_ref().clone()), state }
    } else if let Some(text) = w.herramienta.clone() {
        When::Tool { text, filter: session_filter() }
    } else {
        let e = w.estado.as_ref().expect("un disparador: `estado` de sesión");
        let Some(&(_, state)) = SESSION_WORDS.iter().find(|(k, _)| *k == word(e)) else {
            let words: Vec<&str> = SESSION_WORDS.iter().map(|(k, _)| *k).collect();
            return Err(bad(e, format!("sin `modulo`, `estado` es de sesión: {}, no «{}»", words.join(", "), e.get_ref())));
        };
        When::Status { state, filter: session_filter(), failure: w.fallo.as_ref().map(|f| f.get_ref().clone()) }
    };
    let then_at = raw.entonces.span().start;
    let t = raw.entonces.into_inner();
    if t.notificar.is_none() && t.mensaje.is_none() {
        return Err((then_at, "`entonces` necesita `notificar`, `mensaje` o los dos".into()));
    }
    if let Some(m) = &t.mensaje
        && m.get_ref().trim_start().starts_with(['/', '!'])
    {
        return Err(bad(m, "`mensaje` no puede empezar por `/` ni por `!`: una regla no cambia el chat ni ejecuta órdenes"));
    }
    if let (Some(d), None) = (&t.destino, &t.mensaje) {
        return Err(bad(d, "`destino` solo vale con `mensaje`"));
    }
    if t.mensaje.is_some() && t.destino.is_none() && matches!(when, When::Block { .. }) {
        return Err((then_at, "un disparador de `modulo` no tiene sesión: `mensaje` necesita `destino`".into()));
    }
    let target = t.destino.map(|d| {
        let d = d.into_inner();
        Filter { project: d.proyecto, title: d.titulo, account: d.cuenta }
    });
    Ok(Rule { name: raw.nombre.into_inner(), every, when, then: Then { notify: t.notificar, message: t.mensaje.map(Spanned::into_inner), target } })
}

/// Número de línea (desde 1) del byte `at` de `text`.
fn line_at(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())].iter().filter(|&&b| b == b'\n').count() + 1
}

/// Lee `reglas.toml`: las reglas buenas, en su orden, y un error por regla rota, que empieza por «línea N: ». Cada
/// `[[regla]]` se lee por separado: una rota no tumba a las demás.
pub fn parse(text: &str) -> (Vec<Rule>, Vec<String>) {
    // Trozos que empiezan en cada línea `[[regla]]`; el primero es lo que va antes (comentarios).
    // ponytail: una cadena multilínea con una línea que empieza por `[[regla]]` se cortaría ahí; nadie lo escribe.
    let mut starts = vec![0];
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if at > 0 && line.trim_start().starts_with("[[regla]]") {
            starts.push(at);
        }
        at += line.len();
    }
    starts.push(text.len());
    let (mut rules, mut errors) = (Vec::<Rule>::new(), Vec::new());
    for w in starts.windows(2) {
        let (start, chunk) = (w[0], &text[w[0]..w[1]]);
        let result = toml::from_str::<RawFile>(chunk)
            .map_err(|e| (e.span().map_or(0, |s| s.start), e.message().trim().to_string()))
            .and_then(|f| {
                let mut out = vec![];
                for raw in f.regla {
                    let name = raw.nombre.clone();
                    if name.get_ref().trim().is_empty() {
                        return Err(bad(&name, "`nombre` no puede estar vacío"));
                    }
                    if rules.iter().chain(&out).any(|r: &Rule| r.name == *name.get_ref()) {
                        return Err(bad(&name, format!("ya hay otra regla «{}»", name.get_ref())));
                    }
                    out.push(rule_of(raw).map_err(|(at, msg)| (at, format!("regla «{}»: {msg}", name.get_ref())))?);
                }
                Ok(out)
            });
        match result {
            Ok(r) => rules.extend(r),
            Err((at, msg)) => errors.push(format!("línea {}: {msg}", line_at(text, start + at))),
        }
    }
    (rules, errors)
}

/// Línea del primer error de `parse` («línea 12: …» → 12).
pub fn error_line(errors: &[String]) -> Option<u32> {
    errors.first()?.strip_prefix("línea ")?.split(':').next()?.parse().ok()
}

fn has(value: Option<&str>, wanted: &Option<String>) -> bool {
    match wanted {
        None => true,
        Some(w) => value.is_some_and(|v| v.to_lowercase().contains(&w.to_lowercase())),
    }
}

impl Filter {
    /// La sesión con ese proyecto, título y cuenta cumple todos los filtros. Uno puesto sobre un valor que no se sabe
    /// (`None`) no casa.
    pub fn accepts(&self, project: Option<&str>, title: Option<&str>, account: Option<&str>) -> bool {
        has(project, &self.project) && has(title, &self.title) && has(account, &self.account)
    }
}

/// La regla dispara con este hecho.
pub fn matches(rule: &Rule, fact: &Fact) -> bool {
    match (&rule.when, fact) {
        (When::Status { state, filter, failure }, Fact::Status { state: s, project, title, account, failure: f, .. }) => {
            state == s && filter.accepts(project.as_deref(), title.as_deref(), account.as_deref()) && has(f.as_deref(), failure)
        }
        (When::Tool { text, filter }, Fact::Tool { detail, project, title, account, .. }) => {
            has(Some(detail.as_str()), &Some(text.clone())) && filter.accepts(project.as_deref(), title.as_deref(), account.as_deref())
        }
        (When::Block { module, block, state }, Fact::Block { module: m, block: b, state: s }) => {
            state == s && has(Some(m.as_str()), &Some(module.clone())) && has(Some(b.as_str()), block)
        }
        _ => false,
    }
}

/// `template` con las plantillas del hecho: `{titulo}`, `{proyecto}`, `{sesion}` (8 primeros caracteres), `{estado}`,
/// `{detalle}`, `{cuenta}`, `{modulo}` y `{bloque}`. Una sin valor queda vacía; otra llave, tal cual. Una sola pasada:
/// un valor que trae llaves no se vuelve a sustituir. Cortado a `MAX_TEXT` caracteres.
pub fn render(template: &str, fact: &Fact) -> String {
    let none = None::<String>;
    let (session, project, title, account) = match fact {
        Fact::Status { session, project, title, account, .. } | Fact::Tool { session, project, title, account, .. } => {
            (Some(session.chars().take(8).collect::<String>()), project, title, account)
        }
        Fact::Block { .. } => (None, &none, &none, &none),
    };
    let value = |key: &str| -> Option<String> {
        Some(match (key, fact) {
            ("titulo", _) => title.clone().unwrap_or_default(),
            ("proyecto", _) => project.clone().unwrap_or_default(),
            ("cuenta", _) => account.clone().unwrap_or_default(),
            ("sesion", _) => session.clone().unwrap_or_default(),
            ("estado", Fact::Status { state, .. }) => session_word(*state).to_string(),
            ("estado", Fact::Block { state, .. }) => block_word(*state).to_string(),
            ("detalle", Fact::Status { detail, .. }) => detail.clone().unwrap_or_default(),
            ("detalle", Fact::Tool { detail, .. }) => detail.clone(),
            ("modulo", Fact::Block { module, .. }) => module.clone(),
            ("bloque", Fact::Block { block, .. }) => block.clone(),
            ("estado" | "detalle" | "modulo" | "bloque", _) => String::new(),
            _ => return None,
        })
    };
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        match tail.find('}').and_then(|end| Some((value(&tail[1..end])?, end + 1))) {
            Some((v, used)) => {
                out.push_str(&v);
                rest = &tail[used..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    match out.char_indices().nth(MAX_TEXT) {
        Some((i, _)) => out[..i].to_string(),
        None => out,
    }
}

/// Estado de regla de un estado en vivo; `None` sin datos.
pub fn session_state(s: &crate::live::Status) -> Option<SessionState> {
    use crate::live::{Status, WaitReason};
    Some(match s {
        Status::Running { .. } => SessionState::Running,
        Status::Waiting(WaitReason::YourTurn) => SessionState::YourTurn,
        Status::Waiting(WaitReason::Permission(_)) => SessionState::Permission,
        Status::Waiting(WaitReason::Failed(_)) => SessionState::Failed,
        Status::Closed => SessionState::Closed,
        Status::NoData => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Fire,
    /// La regla ya disparó para esa sesión hace menos de `every`, o las reglas están en pausa.
    Wait,
    /// Este disparo pasa el tope global: las reglas quedan en pausa desde ahora (solo lo da una vez).
    Pause,
}

/// Disparos permitidos en `WINDOW` antes de pausar todas las reglas.
pub const MAX_FIRES: usize = 20;
pub const WINDOW: Duration = Duration::from_secs(60);

/// Frenos contra bucles: `every` por (regla, sesión) y un tope global de `MAX_FIRES` disparos en `WINDOW`.
#[derive(Default)]
pub struct Limiter {
    last: HashMap<(String, String), Instant>,
    recent: VecDeque<Instant>,
    paused: bool,
}

impl Limiter {
    pub fn allow(&mut self, rule: &str, key: &str, every: Duration, now: Instant) -> Verdict {
        if self.paused {
            return Verdict::Wait;
        }
        let id = (rule.to_string(), key.to_string());
        if self.last.get(&id).is_some_and(|&t| now.saturating_duration_since(t) < every) {
            return Verdict::Wait;
        }
        while self.recent.front().is_some_and(|&t| now.saturating_duration_since(t) >= WINDOW) {
            self.recent.pop_front();
        }
        if self.recent.len() >= MAX_FIRES {
            self.paused = true;
            return Verdict::Pause;
        }
        self.recent.push_back(now);
        self.last.insert(id, now);
        Verdict::Fire
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// «Pausar reglas» de la paleta.
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// «Reanudar reglas»: el tope global empieza de cero; la espera de cada regla se conserva.
    pub fn resume(&mut self) {
        self.paused = false;
        self.recent.clear();
    }
}

/// `$XDG_CONFIG_HOME/arusty/reglas.toml` (por defecto `~/.config/arusty/reglas.toml`).
pub fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".config"))
        .join("arusty/reglas.toml")
}

/// Crea el fichero con `EXAMPLE` si no existe. Hace E/S.
pub fn create(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => f.write_all(EXAMPLE.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// El fichero que crea «Editar reglas»: explicaciones con `##` y reglas de ejemplo comentadas con `# ` (quitar el `# `
/// las activa). No dispara nada hasta que se descomenta.
pub const EXAMPLE: &str = r#"## Reglas de Arusty: «cuando pasa X, entonces Y». Se releen al guardar el fichero.
##
## [[regla]] lleva `nombre` (único), `espera` (segundos entre dos disparos de la regla para la misma sesión;
## 60 por defecto, 10 como mínimo), [regla.cuando] y [regla.entonces].
##
## [regla.cuando] lleva un solo disparador:
##   estado = "tu-turno" | "permiso" | "fallo" | "cerrada" | "corriendo" | "colgada"   (la sesión entra en ese estado)
##   herramienta = "texto"   (el detalle de la herramienta, como «Bash git push …», contiene el texto; el detalle
##                            de una orden se corta a 60 caracteres: una orden más larga solo casa por su principio)
##   modulo = "texto" con estado = "ok" | "aviso" | "error" y, si quieres, bloque = "texto"
##                           (un bloque del módulo entra en ese estado; la primera lectura no cuenta)
## Filtros de sesión (con `estado` o `herramienta`): proyecto, titulo y cuenta. Con estado = "fallo", también
## fallo = "rate_limit" | "authentication_failed" | … Todo son subcadenas, sin distinguir mayúsculas.
##
## [regla.entonces] lleva `notificar` (texto de la notificación), `mensaje` (se propone a una sesión y se envía
## con un clic; no puede empezar por / ni por !) o los dos. [regla.entonces.destino] (proyecto, titulo, cuenta)
## elige la sesión que recibe el mensaje; sin destino, la misma que disparó.
## Plantillas: {titulo} {proyecto} {sesion} {estado} {detalle} {cuenta} {modulo} {bloque}
##
## Frenos: una propuesta pendiente por regla y panel; más de 20 disparos en un minuto pausan todas las reglas
## (se reanudan en la paleta de órdenes: «Reanudar reglas»).

## Cuando una sesión del proyecto «api» con la cuenta «principal» acaba su turno, proponer una revisión a otra
## sesión del mismo proyecto con la cuenta «revisor».
# [[regla]]
# nombre = "Revisión al acabar"
# espera = 300
#
# [regla.cuando]
# estado = "tu-turno"
# proyecto = "api"
# cuenta = "principal"
#
# [regla.entonces]
# mensaje = "La sesión «{titulo}» acaba de terminar un turno en {proyecto}. Revisa el último commit y lista fallos concretos."
#
# [regla.entonces.destino]
# proyecto = "api"
# cuenta = "revisor"

## Una sesión se para por el límite de uso.
# [[regla]]
# nombre = "Límite de uso"
#
# [regla.cuando]
# estado = "fallo"
# fallo = "rate_limit"
#
# [regla.entonces]
# notificar = "«{titulo}» se ha parado por el límite de uso. Cambia de cuenta con cswap."

## Un bloque del módulo «Salud» pasa a error.
# [[regla]]
# nombre = "Servicio caído"
#
# [regla.cuando]
# modulo = "Salud"
# bloque = "Servicio"
# estado = "error"
#
# [regla.entonces]
# notificar = "{bloque} pasa a error en {modulo}"

## Una sesión va a hacer `git push`.
# [[regla]]
# nombre = "Push"
#
# [regla.cuando]
# herramienta = "git push"
#
# [regla.entonces]
# notificar = "«{titulo}» lanza: {detalle}"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// El ejemplo del diseño, tal cual.
    const DISENO: &str = r#"
# Cuando la sesión de «trabajo» en el backend acaba su turno, proponer una revisión a la del revisor.
[[regla]]
nombre = "Revisor al acabar"
espera = 300

[regla.cuando]
estado = "tu-turno"
proyecto = "backend"
cuenta = "trabajo"

[regla.entonces]
mensaje = "La sesión «{titulo}» acaba de terminar un turno en {proyecto}. Revisa el último commit y lista fallos concretos."

[regla.entonces.destino]
proyecto = "backend"
cuenta = "revisor"

[[regla]]
nombre = "Límite de uso"

[regla.cuando]
estado = "fallo"
fallo = "rate_limit"

[regla.entonces]
notificar = "«{titulo}» se ha parado por el límite de uso. Cambia de cuenta con cswap."

[[regla]]
nombre = "Stack caído"

[regla.cuando]
modulo = "Salud backend"
bloque = "Servicio"
estado = "error"

[regla.entonces]
notificar = "{bloque} pasa a error en {modulo}"

[[regla]]
nombre = "Cambio de listener"

[regla.cuando]
herramienta = "aws elbv2 modify-listener"

[regla.entonces]
notificar = "«{titulo}» lanza: {detalle}"
"#;

    fn status(session: &str, state: SessionState) -> Fact {
        Fact::Status { session: session.into(), state, project: None, title: None, account: None, failure: None, detail: None }
    }

    fn with(project: &str, title: &str, account: Option<&str>, state: SessionState) -> Fact {
        Fact::Status {
            session: "s1".into(),
            state,
            project: Some(project.into()),
            title: Some(title.into()),
            account: account.map(String::from),
            failure: None,
            detail: None,
        }
    }

    #[test]
    fn el_ejemplo_del_diseno_da_cuatro_reglas() {
        let (rules, errors) = parse(DISENO);
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(rules.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Revisor al acabar", "Límite de uso", "Stack caído", "Cambio de listener"]);
        assert_eq!(rules[0].every, Duration::from_secs(300));
        assert_eq!(rules[1].every, Duration::from_secs(60), "por defecto");
        assert_eq!(
            rules[0].then.target,
            Some(Filter { project: Some("backend".into()), title: None, account: Some("revisor".into()) })
        );
        assert_eq!(rules[2].when, When::Block { module: "Salud backend".into(), block: Some("Servicio".into()), state: State::Error });
        assert!(matches!(&rules[1].when, When::Status { state: SessionState::Failed, failure: Some(f), .. } if f == "rate_limit"));
    }

    #[test]
    fn el_ejemplo_del_fichero_no_activa_nada_y_descomentado_da_cuatro_reglas() {
        assert_eq!(parse(EXAMPLE), (vec![], vec![]));
        let on: String = EXAMPLE.lines().map(|l| l.strip_prefix("# ").or(l.strip_prefix('#').filter(|r| r.is_empty())).unwrap_or(l)).collect::<Vec<_>>().join("\n");
        let (rules, errors) = parse(&on);
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(rules.len(), 4);
    }

    /// Una regla rota entre dos buenas: el error lleva la línea y las buenas se leen.
    fn rota(cuerpo: &str) -> (Vec<Rule>, Vec<String>) {
        let text = format!(
            "[[regla]]\nnombre = \"A\"\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\nnotificar = \"a\"\n\n{cuerpo}\n[[regla]]\nnombre = \"C\"\n[regla.cuando]\nestado = \"cerrada\"\n[regla.entonces]\nnotificar = \"c\"\n"
        );
        parse(&text)
    }

    #[test]
    fn cada_error_lleva_su_linea_y_no_tumba_a_las_demas() {
        let casos: [(&str, &str, usize); 10] = [
            ("clave desconocida", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\nproyeto = \"x\"\n[regla.entonces]\nnotificar = \"b\"\n", 12),
            ("estado de bloque sin modulo", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"error\"\n[regla.entonces]\nnotificar = \"b\"\n", 11),
            ("estado de sesión con modulo", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nmodulo = \"m\"\nestado = \"tu-turno\"\n[regla.entonces]\nnotificar = \"b\"\n", 12),
            ("dos disparadores", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\nherramienta = \"git\"\n[regla.entonces]\nnotificar = \"b\"\n", 10),
            ("entonces vacío", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\n", 12),
            ("mensaje con /", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\nmensaje = \"  /clear\"\n", 13),
            ("mensaje con !", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\nmensaje = \"!rm -rf x\"\n", 13),
            ("módulo sin destino", "[[regla]]\nnombre = \"B\"\n[regla.cuando]\nmodulo = \"m\"\nestado = \"error\"\n[regla.entonces]\nmensaje = \"mira\"\n", 13),
            ("espera corta", "[[regla]]\nnombre = \"B\"\nespera = 5\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\nnotificar = \"b\"\n", 10),
            ("nombre repetido", "[[regla]]\nnombre = \"A\"\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\nnotificar = \"b\"\n", 9),
        ];
        for (caso, cuerpo, linea) in casos {
            let (rules, errors) = rota(cuerpo);
            assert_eq!(rules.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["A", "C"], "{caso}");
            assert_eq!(errors.len(), 1, "{caso}: {errors:?}");
            assert!(errors[0].starts_with(&format!("línea {linea}: ")), "{caso}: {}", errors[0]);
            assert_eq!(error_line(&errors), Some(linea as u32), "{caso}");
        }
        let (_, errors) = rota("[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\nproyeto = \"x\"\n[regla.entonces]\nnotificar = \"b\"\n");
        assert!(errors[0].contains("proyeto"), "{}", errors[0]);
    }

    #[test]
    fn mas_errores_de_forma() {
        for (cuerpo, trozo) in [
            ("[[regla]]\nnombre = \"B\"\n[regla.cuando]\nbloque = \"x\"\nherramienta = \"git\"\n[regla.entonces]\nnotificar = \"b\"\n", "`bloque` solo vale con `modulo`"),
            ("[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\nfallo = \"rate_limit\"\n[regla.entonces]\nnotificar = \"b\"\n", "`fallo` solo vale"),
            ("[[regla]]\nnombre = \"B\"\n[regla.cuando]\nmodulo = \"m\"\nestado = \"error\"\ncuenta = \"x\"\n[regla.entonces]\nnotificar = \"b\"\n", "no valen con `modulo`"),
            ("[[regla]]\nnombre = \"B\"\n[regla.cuando]\n[regla.entonces]\nnotificar = \"b\"\n", "necesita un disparador"),
            ("[[regla]]\nnombre = \"B\"\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\nnotificar = \"b\"\n[regla.entonces.destino]\ncuenta = \"x\"\n", "`destino` solo vale con `mensaje`"),
            ("[[regla]]\n[regla.cuando]\nestado = \"permiso\"\n[regla.entonces]\nnotificar = \"b\"\n", "nombre"),
            ("[[regla]]\nnombre = \"B\"\n[regla.cuando\n", "línea"),
        ] {
            let (rules, errors) = rota(cuerpo);
            assert_eq!(rules.len(), 2, "{cuerpo}");
            assert!(errors.len() == 1 && errors[0].contains(trozo), "{cuerpo}: {errors:?}");
        }
        let (_, errors) = parse("clave = 1\n");
        assert!(errors.len() == 1 && errors[0].starts_with("línea 1: "), "{errors:?}");
    }

    #[test]
    fn disparador_de_estado_con_y_sin_filtros() {
        let (rules, _) = parse(DISENO);
        let revisor = &rules[0];
        assert!(matches(revisor, &with("mi-BACKEND", "x", Some("Trabajo"), SessionState::YourTurn)), "subcadena sin mayúsculas");
        assert!(!matches(revisor, &with("frontend", "x", Some("trabajo"), SessionState::YourTurn)));
        assert!(!matches(revisor, &with("backend", "x", Some("trabajo"), SessionState::Running)), "otro estado");
        assert!(!matches(revisor, &with("backend", "x", None, SessionState::YourTurn)), "una sesión sin panel no tiene cuenta");
        let any = Rule { name: "x".into(), every: Duration::from_secs(60), when: When::Status { state: SessionState::Closed, filter: Filter::default(), failure: None }, then: rules[1].then.clone() };
        assert!(matches(&any, &status("s", SessionState::Closed)), "sin filtros casa con cualquier sesión");
        assert!(!matches(&any, &Fact::Tool { session: "s".into(), detail: "Bash ls".into(), project: None, title: None, account: None }));
    }

    #[test]
    fn el_fallo_compara_el_tipo_de_error() {
        let (rules, _) = parse(DISENO);
        let fallo = |f: Option<&str>| Fact::Status { session: "s".into(), state: SessionState::Failed, project: None, title: None, account: None, failure: f.map(String::from), detail: None };
        assert!(matches(&rules[1], &fallo(Some("rate_limit"))));
        assert!(!matches(&rules[1], &fallo(Some("authentication_failed"))));
        assert!(!matches(&rules[1], &fallo(None)));
    }

    #[test]
    fn disparador_de_herramienta_y_de_bloque() {
        let (rules, _) = parse(DISENO);
        let tool = |d: &str, title: Option<&str>| Fact::Tool { session: "s".into(), detail: d.into(), project: None, title: title.map(String::from), account: None };
        assert!(matches(&rules[3], &tool("Bash AWS elbv2 modify-listener --listener-arn x", None)));
        assert!(!matches(&rules[3], &tool("Bash aws elbv2 describe-listeners", None)));
        let mut filtered = rules[3].clone();
        filtered.when = When::Tool { text: "git push".into(), filter: Filter { title: Some("deploy".into()), ..Default::default() } };
        assert!(matches(&filtered, &tool("Bash git push origin main", Some("Deploy de hoy"))));
        assert!(!matches(&filtered, &tool("Bash git push origin main", Some("Otra"))));
        let block = |m: &str, b: &str, s: State| Fact::Block { module: m.into(), block: b.into(), state: s };
        assert!(matches(&rules[2], &block("Salud backend", "Servicio web", State::Error)));
        assert!(matches(&rules[2], &block("salud BACKEND prod", "servicio api", State::Error)));
        assert!(!matches(&rules[2], &block("Salud backend", "Servicio web", State::Warn)));
        assert!(!matches(&rules[2], &block("Salud backend", "Base de datos", State::Error)));
        let mut any = rules[2].clone();
        any.when = When::Block { module: "Salud".into(), block: None, state: State::Ok };
        assert!(matches(&any, &block("Salud backend", "lo que sea", State::Ok)), "sin `bloque`, cualquier bloque");
    }

    #[test]
    fn plantillas() {
        let f = Fact::Status {
            session: "0123456789abcdef".into(),
            state: SessionState::Failed,
            project: Some("backend".into()),
            title: Some("Arreglar {proyecto}".into()),
            account: Some("trabajo".into()),
            failure: Some("rate_limit".into()),
            detail: Some("rate_limit: 429".into()),
        };
        assert_eq!(
            render("{titulo}|{proyecto}|{sesion}|{estado}|{detalle}|{cuenta}|{modulo}|{bloque}|{otra}|{|}", &f),
            "Arreglar {proyecto}|backend|01234567|fallo|rate_limit: 429|trabajo|||{otra}|{|}",
            "un valor con llaves no se vuelve a sustituir; una llave desconocida queda tal cual"
        );
        let b = Fact::Block { module: "Salud".into(), block: "Servicio web".into(), state: State::Error };
        assert_eq!(render("{bloque} pasa a {estado} en {modulo}{titulo}{sesion}", &b), "Servicio web pasa a error en Salud");
        let t = Fact::Tool { session: "s".into(), detail: "Bash ls".into(), project: None, title: None, account: None };
        assert_eq!(render("«{titulo}» lanza: {detalle} {estado}", &t), "«» lanza: Bash ls ");
        let largo = "ñ".repeat(MAX_TEXT + 50);
        assert_eq!(render(&largo, &t).chars().count(), MAX_TEXT);
        assert_eq!(render("sin cerrar {titulo", &t), "sin cerrar {titulo");
    }

    #[test]
    fn la_espera_es_por_regla_y_sesion() {
        let mut l = Limiter::default();
        let t = Instant::now();
        let every = Duration::from_secs(60);
        assert_eq!(l.allow("r", "s1", every, t), Verdict::Fire);
        assert_eq!(l.allow("r", "s1", every, t + Duration::from_secs(59)), Verdict::Wait);
        assert_eq!(l.allow("r", "s2", every, t + Duration::from_secs(1)), Verdict::Fire, "otra sesión no se frena");
        assert_eq!(l.allow("otra", "s1", every, t + Duration::from_secs(1)), Verdict::Fire, "otra regla tampoco");
        assert_eq!(l.allow("r", "s1", every, t + every), Verdict::Fire);
    }

    #[test]
    fn mas_de_veinte_disparos_en_un_minuto_pausan() {
        let mut l = Limiter::default();
        let t = Instant::now();
        let every = Duration::from_secs(10);
        for i in 0..MAX_FIRES {
            assert_eq!(l.allow("r", &format!("s{i}"), every, t + Duration::from_secs(i as u64)), Verdict::Fire);
        }
        assert_eq!(l.allow("r", "s99", every, t + Duration::from_secs(30)), Verdict::Pause, "el 21 en 60 s");
        assert!(l.paused());
        assert_eq!(l.allow("r", "s100", every, t + Duration::from_secs(31)), Verdict::Wait, "en pausa no dispara ni repite el aviso");
        l.resume();
        assert!(!l.paused());
        assert_eq!(l.allow("r", "s101", every, t + Duration::from_secs(32)), Verdict::Fire);
        // Fuera de la ventana de 60 s los disparos viejos ya no cuentan.
        let mut l = Limiter::default();
        for i in 0..MAX_FIRES * 3 {
            assert_eq!(l.allow("r", &format!("s{i}"), every, t + Duration::from_secs(4 * i as u64)), Verdict::Fire, "{i}");
        }
        l.pause();
        assert_eq!(l.allow("r", "x", every, t + Duration::from_secs(999)), Verdict::Wait);
    }

    #[test]
    fn del_estado_en_vivo_al_de_regla() {
        use crate::live::{Status, WaitReason};
        assert_eq!(session_state(&Status::Running { action: Some("Bash ls".into()) }), Some(SessionState::Running));
        assert_eq!(session_state(&Status::Waiting(WaitReason::YourTurn)), Some(SessionState::YourTurn));
        assert_eq!(session_state(&Status::Waiting(WaitReason::Permission("Bash".into()))), Some(SessionState::Permission));
        assert_eq!(session_state(&Status::Waiting(WaitReason::Failed("rate_limit".into()))), Some(SessionState::Failed));
        assert_eq!(session_state(&Status::Closed), Some(SessionState::Closed));
        assert_eq!(session_state(&Status::NoData), None);
    }

    /// Dos reglas A→B y B→A: cada hecho de una sesión propone un mensaje a la otra. Con 30 hechos seguidos (más de lo
    /// que nadie leería), cada panel tiene como mucho una propuesta y las reglas acaban en pausa.
    #[test]
    fn un_bucle_simulado_se_frena() {
        use crate::proposal::{Proposal, Proposals};
        let text = r#"
[[regla]]
nombre = "A a B"
espera = 10
[regla.cuando]
estado = "tu-turno"
titulo = "A"
[regla.entonces]
mensaje = "sigue"
[regla.entonces.destino]
titulo = "B"

[[regla]]
nombre = "B a A"
espera = 10
[regla.cuando]
estado = "tu-turno"
titulo = "B"
[regla.entonces]
mensaje = "sigue"
[regla.entonces.destino]
titulo = "A"
"#;
        let (rules, errors) = parse(text);
        assert!(errors.is_empty(), "{errors:?}");
        let (mut limiter, mut props) = (Limiter::default(), Proposals::default());
        let t = Instant::now();
        let mut paused = false;
        for i in 0..30u64 {
            // Cada turno de A acaba, y después el de B, 1 s después; la espera de 10 s frena casi todos.
            let (from, pane) = if i % 2 == 0 { ("A", 2) } else { ("B", 1) };
            let fact = Fact::Status { session: from.into(), state: SessionState::YourTurn, project: None, title: Some(from.into()), account: None, failure: None, detail: None };
            for r in rules.iter().filter(|r| matches(r, &fact)) {
                match limiter.allow(&r.name, &fact.key(), r.every, t + Duration::from_secs(i)) {
                    Verdict::Fire => {
                        props.push(Proposal::new(format!("Regla «{}»", r.name), Some(pane), render(r.then.message.as_deref().unwrap(), &fact)));
                    }
                    Verdict::Pause => paused = true,
                    Verdict::Wait => {}
                }
            }
        }
        assert_eq!(props.len(), 2, "una por panel");
        assert!(props.first_for(Some(1)).unwrap().count > 1, "los disparos siguientes suben el contador");
        // Sin `espera` que frene (otra sesión en cada hecho), el tope global pausa.
        for i in 0..30u64 {
            let fact = status(&format!("s{i}"), SessionState::YourTurn);
            if limiter.allow("A a B", &fact.key(), Duration::from_secs(10), t + Duration::from_secs(40)) == Verdict::Pause {
                paused = true;
            }
        }
        assert!(paused && limiter.paused());
    }
}
