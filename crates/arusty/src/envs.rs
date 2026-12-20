//! Entornos por panel: `entornos.toml` (`[[entorno]]` con `nombre`, `color`, `env` y `sso`), las variables con que se
//! lanza un proceso nuevo y la caducidad de la sesión SSO de AWS (`~/.aws/sso/cache/*.json`). Sin egui.
//! Arusty solo guarda nombres de entorno, nunca credenciales: el token de la caché de AWS no sale de `sso_expiry`.

use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime};

/// Variable que Arusty pone siempre en los procesos de un entorno.
pub const VAR: &str = "ARUSTY_ENTORNO";

/// El entorno del proceso: `VAR` o, en los paneles abiertos antes del cambio de nombre, `OXIDO_ENTORNO`.
pub fn current() -> Option<String> {
    [VAR, "OXIDO_ENTORNO"].into_iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}
/// Cada cuánto relee el hilo `watch` el fichero y la caché SSO si nadie le avisa antes.
pub const EVERY: Duration = Duration::from_secs(60);

/// Color del entorno. El tono lo pone la skin (`skins::Chrome::env`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Color {
    Rojo,
    #[serde(alias = "ámbar")]
    Ambar,
    Verde,
    Azul,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Env {
    pub name: String,
    pub color: Color,
    /// Variables del fichero, en orden de nombre.
    pub vars: Vec<(String, String)>,
    /// Perfil de AWS cuya sesión SSO se vigila (`aws sso login --profile <sso>`).
    pub sso: Option<String>,
}

/// La etiqueta de un panel: nombre y color del entorno con que arrancó. No cambia mientras vive el proceso.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub color: Color,
}

impl Env {
    /// Las variables del proceso: las del fichero y `ARUSTY_ENTORNO=<nombre>`.
    pub fn process_vars(&self) -> Vec<(String, String)> {
        let mut v = self.vars.clone();
        v.push((VAR.into(), self.name.clone()));
        v
    }

    pub fn tag(&self) -> Tag {
        Tag { name: self.name.clone(), color: self.color }
    }
}

impl Tag {
    /// Texto de la etiqueta: el nombre en mayúsculas («PROD»).
    pub fn label(&self) -> String {
        self.name.to_uppercase()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    entorno: Vec<RawEnv>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEnv {
    nombre: String,
    color: Color,
    #[serde(default)]
    env: BTreeMap<String, String>,
    sso: Option<String>,
}

/// Nombre de variable de entorno válido: `[A-Za-z_][A-Za-z0-9_]*`.
fn valid_var(name: &str) -> bool {
    let mut b = name.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_') && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Lee `entornos.toml`. Una clave desconocida o un color que no existe da el error de `toml`, con su línea.
pub fn parse(text: &str) -> Result<Vec<Env>, String> {
    let raw: RawFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out: Vec<Env> = Vec::new();
    for e in raw.entorno {
        let name = e.nombre.trim().to_string();
        if name.is_empty() {
            return Err("un `[[entorno]]` tiene el `nombre` vacío".into());
        }
        if out.iter().any(|o| o.name == name) {
            return Err(format!("el entorno «{name}» está repetido"));
        }
        if let Some(k) = e.env.keys().find(|k| !valid_var(k)) {
            return Err(format!("«{name}»: `{k}` no es un nombre de variable válido"));
        }
        if e.env.contains_key(VAR) {
            return Err(format!("«{name}»: `{VAR}` la pone Arusty, no se escribe en `env`"));
        }
        let sso = match e.sso.map(|s| s.trim().to_string()) {
            Some(s) if s.is_empty() || s.starts_with('-') || s.contains(char::is_whitespace) => {
                return Err(format!("«{name}»: `sso` es el nombre de un perfil de AWS, no «{s}»"));
            }
            s => s,
        };
        out.push(Env { name, color: e.color, vars: e.env.into_iter().collect(), sso });
    }
    Ok(out)
}

/// `$XDG_CONFIG_HOME/arusty/entornos.toml` (por defecto `~/.config/arusty/entornos.toml`).
pub fn path() -> PathBuf {
    crate::modules::dir().with_file_name("entornos.toml")
}

/// Carpeta de AWS: `~/.aws` o, para pruebas y capturas, la de `ARUSTY_AWS_DIR`.
pub fn aws_dir() -> PathBuf {
    std::env::var_os("ARUSTY_AWS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".aws"))
}


/// Lo que se sabe de los entornos: la última lista buena del fichero, su error si ahora no se lee y la caducidad SSO
/// de cada perfil (solo los que se pudieron determinar con seguridad).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Envs {
    pub list: Vec<Env>,
    pub error: Option<String>,
    pub sso: HashMap<String, SystemTime>,
}

impl Envs {
    pub fn get(&self, name: &str) -> Option<&Env> {
        self.list.iter().find(|e| e.name == name)
    }

    /// Aplica una lectura del fichero: con error se queda la lista anterior (un fichero a medio editar no quita los
    /// entornos de las pestañas) y se guarda el error.
    pub fn apply(&mut self, read: Result<Vec<Env>, String>) {
        match read {
            Ok(list) => (self.list, self.error) = (list, None),
            Err(e) => self.error = Some(e),
        }
    }
}

/// Lee el fichero. Si no existe, ningún entorno.
pub fn load(path: &Path) -> Result<Vec<Env>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("no se puede leer {}: {e}", path.display())),
    }
}

/// Hilo de los entornos: relee el fichero si cambia su fecha y la caducidad SSO de los perfiles que usa, cada
/// `EVERY` o cuando llega algo por `nudge`. Avisa con `wake` solo si cambia algo. Acaba al soltarse el emisor.
pub fn watch(path: PathBuf, aws: PathBuf, shared: Arc<Mutex<Envs>>, nudge: mpsc::Receiver<()>, wake: impl Fn()) {
    let mut modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    loop {
        let now_modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let mut next = shared.lock().map(|s| s.clone()).unwrap_or_default();
        if now_modified != modified {
            modified = now_modified;
            next.apply(load(&path));
        }
        next.sso = next.list.iter().filter_map(|e| e.sso.clone()).filter_map(|p| Some((p.clone(), sso_expiry(&aws, &p)?))).collect();
        let changed = shared.lock().is_ok_and(|mut s| {
            let changed = *s != next;
            *s = next;
            changed
        });
        if changed {
            wake();
        }
        match nudge.recv_timeout(EVERY) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Fichero de ejemplo que crea «Editar entornos.toml» si no existe.
pub const EXAMPLE: &str = r#"# Entornos de Arusty. Se elige uno por pestaña (paleta o clic derecho en la pestaña); los paneles nuevos de esa
# pestaña arrancan con sus variables y con ARUSTY_ENTORNO=<nombre>. Arusty no guarda credenciales.
#
# [[entorno]]
# nombre = "prod"
# color = "rojo"        # rojo, ambar, verde o azul
# sso = "prod"          # opcional: perfil de AWS cuya sesión SSO se vigila
# [entorno.env]
# AWS_PROFILE = "prod"
#
# [[entorno]]
# nombre = "staging"
# color = "ambar"
# [entorno.env]
# AWS_PROFILE = "staging"
"#;

/// Crea `path` con `EXAMPLE` si no existe.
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

/// Argv del panel de «aws sso login»: lo lanza el usuario con un clic. Al acabar espera un Enter para que se vea el
/// resultado; el perfil va como argumento posicional, nunca dentro del texto del script.
#[cfg(unix)]
pub fn login_argv(profile: &str) -> Vec<String> {
    const SCRIPT: &str = r#"aws sso login --profile "$1"; printf '\n%s\n' 'Enter: cerrar este panel'; read -r _"#;
    ["sh", "-c", SCRIPT, "arusty", profile].iter().map(|s| s.to_string()).collect()
}

/// En Windows, el mismo panel con PowerShell: el perfil llega en `$argv[0]` (`powershell_argv` lo pasa como dato).
#[cfg(windows)]
pub fn login_argv(profile: &str) -> Vec<String> {
    const SCRIPT: &str = "aws sso login --profile $argv[0]; Write-Host ''; Read-Host 'Enter: cerrar este panel'; exit";
    crate::plataforma::powershell_argv(&crate::plataforma::default_shell(), SCRIPT, &[profile.to_string()])
}

/// `perfil → (url de inicio, región)` de la sesión SSO de cada perfil de `~/.aws/config`: con `sso_session` (bloque
/// `[sso-session x]`) o con `sso_start_url` en el propio perfil (formato antiguo).
fn sso_profile(config: &str, profile: &str) -> Option<(String, Option<String>)> {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = None;
    for line in config.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = name.trim();
            let key = if name == "default" { "profile default".to_string() } else { name.split_whitespace().collect::<Vec<_>>().join(" ") };
            current = Some(key.clone());
            sections.entry(key).or_default();
        } else if let (Some(sec), Some((k, v))) = (&current, line.split_once('=')) {
            sections.entry(sec.clone()).or_default().insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let p = sections.get(&format!("profile {profile}"))?;
    let source = match p.get("sso_session") {
        Some(s) => sections.get(&format!("sso-session {s}"))?,
        None => p,
    };
    Some((source.get("sso_start_url")?.clone(), source.get("sso_region").cloned()))
}

/// Lo que se lee de un fichero de la caché SSO. El resto (el token) se descarta al leer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cached {
    start_url: Option<String>,
    region: Option<String>,
    expires_at: Option<String>,
    access_token: Option<serde::de::IgnoredAny>,
    refresh_token: Option<serde::de::IgnoredAny>,
}

/// `2026-12-12T15:20:00Z` (CLI v2) o `2026-12-12T15:20:00UTC` (CLI v1).
fn parse_time(s: &str) -> Option<SystemTime> {
    let secs = match chrono::DateTime::parse_from_rfc3339(s) {
        Ok(t) => t.timestamp(),
        Err(_) => chrono::NaiveDateTime::parse_from_str(s.strip_suffix("UTC")?, "%Y-%m-%dT%H:%M:%S").ok()?.and_utc().timestamp(),
    };
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(secs).ok()?))
}

/// Caducidad de la sesión SSO del perfil `profile`, leída de `<aws>/config` y `<aws>/sso/cache/*.json`. `None` si no
/// se sabe con seguridad: el perfil no es SSO, no hay token para su URL, hay varios tokens que no coinciden o el
/// token se renueva solo (`refreshToken`: la CLI lo cambia sin pedir login y su `expiresAt` no es el fin de la sesión).
pub fn sso_expiry(aws: &Path, profile: &str) -> Option<SystemTime> {
    let config = std::fs::read_to_string(aws.join("config")).ok()?;
    let (url, region) = sso_profile(&config, profile)?;
    let mut found: Option<SystemTime> = None;
    for entry in std::fs::read_dir(aws.join("sso/cache")).ok()?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(c) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Cached>(&b).ok()) else { continue };
        let same_url = c.start_url.as_deref().map(|u| u.trim_end_matches('/')) == Some(url.trim_end_matches('/'));
        let same_region = region.is_none() || c.region.is_none() || c.region == region;
        if !same_url || !same_region || c.access_token.is_none() {
            continue;
        }
        if c.refresh_token.is_some() {
            return None;
        }
        let t = parse_time(c.expires_at.as_deref()?)?;
        if found.is_some_and(|f| f != t) {
            return None;
        }
        found = Some(t);
    }
    found
}

/// «SSO 1 h 20 min», «SSO 45 min» o «SSO caducada» (con `true`).
pub fn sso_text(expiry: SystemTime, now: SystemTime) -> (String, bool) {
    match expiry.duration_since(now) {
        Ok(left) if !left.is_zero() => {
            let mins = left.as_secs().div_ceil(60);
            let text = match (mins / 60, mins % 60) {
                (0, m) => format!("SSO {m} min"),
                (h, 0) => format!("SSO {h} h"),
                (h, m) => format!("SSO {h} h {m} min"),
            };
            (text, false)
        }
        _ => ("SSO caducada".into(), true),
    }
}

/// Etiquetas distintas de una lista de paneles, en su orden.
pub fn distinct(tags: impl IntoIterator<Item = Tag>) -> Vec<Tag> {
    let mut out: Vec<Tag> = Vec::new();
    for t in tags {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EJEMPLO: &str = r#"
[[entorno]]
nombre = "prod"
color = "rojo"
sso = "prod"
[entorno.env]
AWS_PROFILE = "prod"
AWS_REGION = "eu-west-1"

[[entorno]]
nombre = "staging"
color = "ámbar"
[entorno.env]
AWS_PROFILE = "staging"
"#;

    #[test]
    fn lee_el_ejemplo() {
        let e = parse(EJEMPLO).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].name, "prod");
        assert_eq!(e[0].color, Color::Rojo);
        assert_eq!(e[0].sso.as_deref(), Some("prod"));
        assert_eq!(e[1].color, Color::Ambar);
        assert_eq!(e[0].process_vars(), vec![
            ("AWS_PROFILE".into(), "prod".into()),
            ("AWS_REGION".into(), "eu-west-1".into()),
            ("ARUSTY_ENTORNO".into(), "prod".into()),
        ]);
        assert_eq!(e[0].tag().label(), "PROD");
        // El ejemplo que crea «Editar entornos.toml» se lee (todo comentado: ningún entorno).
        assert_eq!(parse(EXAMPLE).unwrap(), vec![]);
        let open: String = EXAMPLE
            .lines()
            .filter_map(|l| l.strip_prefix("# ").filter(|l| l.starts_with('[') || l.contains(" = ")))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(parse(&open).unwrap().len(), 2);
    }

    #[test]
    fn errores_claros() {
        let err = |t: &str| parse(t).unwrap_err();
        let e = err("[[entorno]]\nnombre = \"a\"\ncolor = \"rojo\"\ncolr = 1\n");
        assert!(e.contains("colr") && e.contains("line 4"), "clave desconocida con su línea: {e}");
        let e = err("[[entorno]]\nnombre = \"a\"\ncolor = \"rosa\"\n");
        assert!(e.contains("rosa") && e.contains("line 3"), "{e}");
        assert!(err("[[entorno]]\nnombre = \"a\"\ncolor = \"rojo\"\n[[entorno]]\nnombre = \"a\"\ncolor = \"azul\"\n").contains("repetido"));
        assert!(err("[[entorno]]\nnombre = \" \"\ncolor = \"rojo\"\n").contains("vacío"));
        assert!(err("[[entorno]]\nnombre = \"a\"\ncolor = \"rojo\"\nenv = { \"1X\" = \"b\" }\n").contains("1X"));
        assert!(err("[[entorno]]\nnombre = \"a\"\ncolor = \"rojo\"\nenv = { ARUSTY_ENTORNO = \"b\" }\n").contains("ARUSTY_ENTORNO"));
        assert!(err("[[entorno]]\nnombre = \"a\"\ncolor = \"rojo\"\nsso = \"--x\"\n").contains("perfil"));
        assert!(err("entornos = 1\n").contains("entornos"));
    }

    #[test]
    fn sin_fichero_ningun_entorno_y_un_error_conserva_la_lista() {
        let dir = std::env::temp_dir().join(format!("arusty-entornos-{}", std::process::id()));
        let path = dir.join("entornos.toml");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load(&path), Ok(vec![]));
        create(&path).unwrap();
        assert_eq!(load(&path), Ok(vec![]));
        let mut envs = Envs::default();
        envs.apply(parse(EJEMPLO));
        envs.apply(load(&path).and(Err("roto".into())));
        assert_eq!((envs.list.len(), envs.error.as_deref()), (2, Some("roto")));
        envs.apply(Ok(vec![]));
        assert_eq!((envs.list.len(), envs.error), (0, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn el_proceso_recibe_las_variables() {
        let env = &parse(EJEMPLO).unwrap()[0];
        let out = std::process::Command::new("sh").args(["-c", "echo $ARUSTY_ENTORNO $AWS_PROFILE"]).envs(env.process_vars()).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "prod prod");
    }

    #[test]
    fn el_login_lleva_el_perfil_como_argumento() {
        let a = login_argv("prod; rm -rf ~");
        #[cfg(unix)]
        {
            assert_eq!(a.last().map(String::as_str), Some("prod; rm -rf ~"));
            assert!(!a[2].contains("prod"));
        }
        // En Windows el guion va en `-EncodedCommand` y el perfil en el bloque `$argv` (base64), nunca en el texto.
        #[cfg(windows)]
        {
            assert!(a.contains(&"-NoExit".to_string()), "{a:?}");
            let script = crate::plataforma::tests::decode_powershell(a.last().unwrap());
            assert!(script.contains("aws sso login --profile $argv[0]"), "{script}");
            assert!(!script.contains("prod") && !script.contains("rm -rf"), "{script}");
            assert_eq!(crate::plataforma::tests::powershell_args(&script), ["prod; rm -rf ~"]);
        }
    }

    #[test]
    fn textos_de_caducidad() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let at = |s: u64| now + Duration::from_secs(s);
        assert_eq!(sso_text(at(80 * 60), now), ("SSO 1 h 20 min".into(), false));
        assert_eq!(sso_text(at(45 * 60 - 30), now), ("SSO 45 min".into(), false));
        assert_eq!(sso_text(at(2 * 3600), now), ("SSO 2 h".into(), false));
        assert_eq!(sso_text(now, now), ("SSO caducada".into(), true));
        assert_eq!(sso_text(now - Duration::from_secs(5), now), ("SSO caducada".into(), true));
    }

    #[test]
    fn horas_de_la_cache() {
        let t = parse_time("2026-12-12T15:20:00Z").unwrap();
        assert_eq!(parse_time("2026-12-12T15:20:00UTC"), Some(t));
        assert_eq!(parse_time("2026-12-12T16:20:00+01:00"), Some(t));
        assert_eq!(parse_time("mañana"), None);
    }

    /// Carpeta `.aws` de prueba con `config` y los ficheros de caché dados (nombre, JSON).
    fn aws(name: &str, config: &str, cache: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arusty-aws-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sso/cache")).unwrap();
        std::fs::write(dir.join("config"), config).unwrap();
        for (file, json) in cache {
            std::fs::write(dir.join("sso/cache").join(file), json).unwrap();
        }
        dir
    }

    const CONFIG: &str = "
[default]
region = eu-west-1

[profile prod]
sso_start_url = https://prod.awsapps.com/start
sso_region = eu-west-1
sso_account_id = 1

[profile nueva]
sso_session = empresa

[sso-session empresa]
sso_start_url = https://empresa.awsapps.com/start/
sso_region = eu-west-1

[profile clave]
aws_access_key_id = x
";

    fn token(url: &str, expires: &str, refresh: bool) -> String {
        let r = if refresh { r#","refreshToken":"r""# } else { "" };
        format!(r#"{{"startUrl":"{url}","region":"eu-west-1","accessToken":"secreto","expiresAt":"{expires}"{r}}}"#)
    }

    #[test]
    fn caducidad_sso() {
        let t = parse_time("2026-12-12T15:20:00Z");
        let prod = token("https://prod.awsapps.com/start", "2026-12-12T15:20:00Z", false);
        // El registro del cliente no tiene `startUrl`: no cuenta.
        let client = r#"{"clientId":"c","clientSecret":"s","expiresAt":"2027-03-01T00:00:00Z"}"#;
        let dir = aws("una", CONFIG, &[("a.json", &prod), ("botocore-client-id-eu-west-1.json", client), ("roto.json", "{")]);
        assert_eq!(sso_expiry(&dir, "prod"), t);
        assert_eq!(sso_expiry(&dir, "clave"), None, "perfil sin SSO");
        assert_eq!(sso_expiry(&dir, "default"), None);
        assert_eq!(sso_expiry(&dir, "no-existe"), None);
        assert_eq!(sso_expiry(&dir, "nueva"), None, "sin token para su URL");

        // `sso_session`: la URL sale del bloque `[sso-session]` (la barra final no importa).
        let nueva = token("https://empresa.awsapps.com/start", "2026-12-12T18:00:00Z", false);
        let dir = aws("sesion", CONFIG, &[("b.json", &nueva)]);
        assert_eq!(sso_expiry(&dir, "nueva"), parse_time("2026-12-12T18:00:00Z"));

        // Dos tokens de la misma URL que no coinciden: no se sabe cuál usa la CLI.
        let otro = token("https://prod.awsapps.com/start", "2026-12-12T20:00:00Z", false);
        let dir = aws("dos", CONFIG, &[("a.json", &prod), ("c.json", &otro)]);
        assert_eq!(sso_expiry(&dir, "prod"), None);
        let dir = aws("iguales", CONFIG, &[("a.json", &prod), ("c.json", &prod)]);
        assert_eq!(sso_expiry(&dir, "prod"), t);

        // Con `refreshToken` la CLI renueva el token sola: su `expiresAt` no es el fin de la sesión.
        let renovable = token("https://prod.awsapps.com/start", "2026-12-12T15:20:00Z", true);
        let dir = aws("renovable", CONFIG, &[("a.json", &renovable)]);
        assert_eq!(sso_expiry(&dir, "prod"), None);

        // Sin `config`, nada.
        let _ = std::fs::remove_file(dir.join("config"));
        assert_eq!(sso_expiry(&dir, "prod"), None);
    }

    #[test]
    fn etiquetas_distintas_en_orden() {
        let t = |n: &str, c| Tag { name: n.into(), color: c };
        let v = distinct([t("prod", Color::Rojo), t("dev", Color::Verde), t("prod", Color::Rojo)]);
        assert_eq!(v, vec![t("prod", Color::Rojo), t("dev", Color::Verde)]);
    }
}
