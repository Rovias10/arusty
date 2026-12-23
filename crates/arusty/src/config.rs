//! `~/.config/arusty/config.toml`. Todas las claves son opcionales.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

pub type Rgb = [u8; 3];

#[derive(Clone, Debug)]
pub struct Config {
    pub font_family: String,
    pub font_size: f32,
    /// Alto de línea como múltiplo del tamaño de letra (`font.line_height`).
    pub line_height: f32,
    pub scrollback: usize,
    /// Opacidad con la que se ve el panel sin foco, de 0,3 a 1,0 (`dim_unfocused`). 1,0 lo desactiva.
    pub dim_unfocused: f32,
    /// Nombre del tema de `themes::NAMES` en uso, y sus colores con las claves `[theme]` ya aplicadas.
    pub theme_name: String,
    pub theme: Theme,
    /// Colores sueltos de `[theme]`. Mandan sobre cualquier tema elegido.
    overrides: Vec<(String, Rgb)>,
    /// Orden que abre un fichero con `Ctrl+clic`, con `{path}`, `{line}` y `{col}`. `None`: `code -g` o `xdg-open`.
    pub editor: Option<String>,
    /// Reabrir al arrancar las pestañas y paneles de la vez anterior (`restore`).
    pub restore: bool,
    /// Minutos sin eventos con una herramienta en marcha para darla por colgada (`stuck_tool_minutes`). 0 no avisa.
    pub stuck_tool_minutes: f64,
    /// Segundos a partir de los que una orden de la shell avisa al acabar si su panel no tiene el foco
    /// (`long_command`). 0 desactiva el aviso.
    pub long_command: u64,
    /// Notificar cuando a una sesión que te espera le quedan menos de `sidebar::COLD_WARN` de caché
    /// (`[ahorro] aviso_caducidad`). Apagado por defecto.
    pub cache_notice: bool,
    /// Dónde escucha el puente del móvil (`[movil] escuchar`, «ip:puerto»). Lo valida `arusty-movil` al arrancar.
    pub movil_listen: String,
    /// Carpeta con los `review.json` cuyos avisos pinta el modo Cambios (`[revision] avisos`, admite `~/`; ver
    /// `findings.rs`). `None`: no se busca ninguno.
    pub review_dir: Option<std::path::PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub ansi: [Rgb; 16],
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Rgb,
    pub selection_bg: Rgb,
}

/// Paleta de `~/.config/kitty/themes/noctalia.conf`, la que el usuario tenía en kitty.
impl Default for Theme {
    fn default() -> Self {
        Theme {
            ansi: [
                [0x21, 0x22, 0x2c],
                [0xff, 0x55, 0x55],
                [0x50, 0xfa, 0x7b],
                [0xf1, 0xfa, 0x8c],
                [0xbd, 0x93, 0xf9],
                [0xff, 0x79, 0xc6],
                [0x8b, 0xe9, 0xfd],
                [0xf8, 0xf8, 0xf2],
                [0x62, 0x72, 0xa4],
                [0xff, 0x6e, 0x6e],
                [0x69, 0xff, 0x94],
                [0xff, 0xff, 0xa5],
                [0xd6, 0xac, 0xff],
                [0xff, 0x92, 0xdf],
                [0xa4, 0xff, 0xff],
                [0xff, 0xff, 0xff],
            ],
            background: [0x28, 0x2a, 0x36],
            foreground: [0xf8, 0xf8, 0xf2],
            cursor: [0xf8, 0xf8, 0xf2],
            selection_bg: [0x44, 0x47, 0x5a],
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            font_family: "monospace".into(),
            font_size: 12.0,
            line_height: 1.3,
            scrollback: 10_000,
            dim_unfocused: 0.78,
            theme_name: crate::themes::NAMES[0].into(),
            theme: Theme::default(),
            overrides: vec![],
            editor: None,
            restore: true,
            stuck_tool_minutes: 10.0,
            long_command: 10,
            cache_notice: false,
            movil_listen: "127.0.0.1:8765".into(),
            review_dir: None,
        }
    }
}

#[derive(Deserialize, Default)]
struct Raw {
    #[serde(default)]
    font: RawFont,
    scrollback: Option<usize>,
    dim_unfocused: Option<f32>,
    editor: Option<String>,
    restore: Option<bool>,
    stuck_tool_minutes: Option<f64>,
    long_command: Option<u64>,
    #[serde(default)]
    theme: HashMap<String, String>,
    #[serde(default)]
    movil: RawMovil,
    #[serde(default)]
    ahorro: RawAhorro,
    #[serde(default)]
    revision: RawRevision,
}

#[derive(Deserialize, Default)]
struct RawRevision {
    avisos: Option<String>,
}

#[derive(Deserialize, Default)]
struct RawAhorro {
    #[serde(default)]
    aviso_caducidad: bool,
}

#[derive(Deserialize, Default)]
struct RawMovil {
    escuchar: Option<String>,
}

#[derive(Deserialize, Default)]
struct RawFont {
    family: Option<String>,
    size: Option<f32>,
    line_height: Option<f32>,
}

impl Config {
    /// Fichero ausente → valores por defecto. TOML roto o color mal escrito → aviso por stderr y valor por defecto.
    pub fn load(path: &Path) -> Config {
        let mut c = Config::default();
        let Ok(text) = std::fs::read_to_string(path) else { return c };
        let raw: Raw = match toml::from_str(&text) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("aviso: {} no es TOML válido, uso la configuración por defecto: {e}", path.display());
                return c;
            }
        };
        if let Some(f) = raw.font.family {
            c.font_family = f;
        }
        if let Some(s) = raw.font.size {
            c.font_size = s;
        }
        if let Some(h) = raw.font.line_height {
            c.line_height = h.clamp(1.0, 3.0);
        }
        if let Some(s) = raw.scrollback {
            c.scrollback = s;
        }
        if let Some(d) = raw.dim_unfocused {
            // NaN e infinito no son una opacidad: se queda el valor por defecto.
            if d.is_finite() {
                c.dim_unfocused = d.clamp(0.3, 1.0);
            }
        }
        c.editor = raw.editor;
        if let Some(r) = raw.restore {
            c.restore = r;
        }
        // Un número negativo o no finito no es una duración: se queda el valor por defecto.
        if let Some(m) = raw.stuck_tool_minutes.filter(|m| m.is_finite() && *m >= 0.0) {
            c.stuck_tool_minutes = m;
        }
        if let Some(s) = raw.long_command {
            c.long_command = s;
        }
        c.cache_notice = raw.ahorro.aviso_caducidad;
        if let Some(a) = raw.movil.escuchar.filter(|a| !a.trim().is_empty()) {
            c.movil_listen = a.trim().to_string();
        }
        if let Some(d) = raw.revision.avisos.filter(|d| !d.trim().is_empty()) {
            c.review_dir = Some(crate::modules::expand(d.trim(), &std::env::home_dir().unwrap_or_default()).into());
        }
        for (key, value) in raw.theme {
            let Some(rgb) = parse_hex(&value) else {
                eprintln!("aviso: color no válido en theme.{key}: {value:?} (usa \"#rrggbb\")");
                continue;
            };
            if color_slot(&mut c.theme, &key).is_none() {
                eprintln!("aviso: clave desconocida theme.{key}");
                continue;
            }
            c.overrides.push((key, rgb));
        }
        c.apply_overrides();
        c
    }

    /// Cambia al tema `name` de `themes::NAMES` y vuelve a aplicar las claves `[theme]`.
    /// Un nombre desconocido no cambia nada.
    pub fn set_theme(&mut self, name: &str) {
        let Some(n) = crate::themes::NAMES.iter().find(|n| n.eq_ignore_ascii_case(name)) else { return };
        let Some(theme) = crate::themes::by_name(n) else { return };
        self.theme = theme;
        self.theme_name = n.to_string();
        self.apply_overrides();
    }

    fn apply_overrides(&mut self) {
        for (key, rgb) in &self.overrides {
            if let Some(slot) = color_slot(&mut self.theme, key) {
                *slot = *rgb;
            }
        }
    }
}

/// Color del tema que corresponde a una clave de `[theme]`: `background`, `foreground`, `cursor` o `color0`…`color15`.
fn color_slot<'a>(t: &'a mut Theme, key: &str) -> Option<&'a mut Rgb> {
    match key {
        "background" => Some(&mut t.background),
        "foreground" => Some(&mut t.foreground),
        "cursor" => Some(&mut t.cursor),
        k => k.strip_prefix("color").and_then(|n| n.parse::<usize>().ok()).and_then(|n| t.ansi.get_mut(n)),
    }
}

fn parse_hex(s: &str) -> Option<Rgb> {
    let h = s.strip_prefix('#').filter(|h| h.len() == 6)?;
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn temp_file(name: &str, content: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("arusty-config-{}-{name}.toml", std::process::id()));
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn atenuado_configurable_y_acotado() {
        assert_eq!(Config::default().dim_unfocused, 0.78);
        assert_eq!(Config::load(&temp_file("dim-off", "dim_unfocused = 1.0\n")).dim_unfocused, 1.0);
        assert_eq!(Config::load(&temp_file("dim-bajo", "dim_unfocused = 0.1\n")).dim_unfocused, 0.3);
        assert_eq!(Config::load(&temp_file("dim-alto", "dim_unfocused = 2.0\n")).dim_unfocused, 1.0);
        assert_eq!(Config::load(&temp_file("dim-nan", "dim_unfocused = nan\n")).dim_unfocused, 0.78);
        assert_eq!(Config::load(&temp_file("dim-inf", "dim_unfocused = inf\n")).dim_unfocused, 0.78);
    }

    #[test]
    fn config_por_defecto_es_noctalia() {
        let c = Config::load(Path::new("/nonexistent/Arusty/config.toml"));
        assert_eq!(c.theme.background, [0x28, 0x2a, 0x36]);
        assert_eq!(c.theme.ansi[0], [0x21, 0x22, 0x2c]);
        assert_eq!(c.theme.ansi[15], [0xff, 0xff, 0xff]);
        assert_eq!(c.scrollback, 10_000);
        assert_eq!(c.font_size, 12.0);
        assert_eq!(c.font_family, "monospace");
    }

    #[test]
    fn config_parcial() {
        let c = Config::load(&temp_file("parcial", "editor = \"nvim +{line} {path}\"\n[font]\nsize = 14\n[theme]\ncolor1 = \"#010203\"\n"));
        assert_eq!(c.font_size, 14.0);
        assert_eq!(c.font_family, "monospace");
        assert_eq!(c.editor.as_deref(), Some("nvim +{line} {path}"));
        assert_eq!(c.theme.ansi[1], [1, 2, 3]);
        assert_eq!(c.theme.ansi[2], [0x50, 0xfa, 0x7b]);
    }

    #[test]
    fn aviso_de_cache_apagado_por_defecto() {
        assert!(!Config::default().cache_notice);
        assert!(Config::load(&temp_file("ahorro", "[ahorro]\naviso_caducidad = true\n")).cache_notice);
    }

    #[test]
    fn aviso_de_orden_larga_por_defecto_y_configurable() {
        assert_eq!(Config::default().long_command, 10);
        assert_eq!(Config::load(&temp_file("larga", "long_command = 60\n")).long_command, 60);
        assert_eq!(Config::load(&temp_file("larga-off", "long_command = 0\n")).long_command, 0);
    }

    #[test]
    fn direccion_del_puente_del_movil() {
        assert_eq!(Config::default().movil_listen, "127.0.0.1:8765");
        assert_eq!(Config::load(&temp_file("movil", "[movil]\nescuchar = \"100.64.0.7:9000\"\n")).movil_listen, "100.64.0.7:9000");
        assert_eq!(Config::load(&temp_file("movil-vacia", "[movil]\nescuchar = \"\"\n")).movil_listen, "127.0.0.1:8765");
    }

    #[test]
    fn carpeta_de_avisos_de_revision() {
        assert_eq!(Config::default().review_dir, None);
        assert_eq!(Config::load(&temp_file("avisos", "[revision]\navisos = \"/tmp/avisos\"\n")).review_dir.as_deref(), Some(Path::new("/tmp/avisos")));
        assert_eq!(Config::load(&temp_file("avisos-vacia", "[revision]\navisos = \"\"\n")).review_dir, None);
    }

    #[test]
    fn restaurar_por_defecto_y_configurable() {
        assert!(Config::default().restore);
        assert!(!Config::load(&temp_file("restore-off", "restore = false\n")).restore);
        assert!(Config::load(&temp_file("restore-on", "restore = true\n")).restore);
    }

    #[test]
    fn minutos_de_herramienta_colgada() {
        assert_eq!(Config::default().stuck_tool_minutes, 10.0);
        assert_eq!(Config::load(&temp_file("colgada", "stuck_tool_minutes = 12\n")).stuck_tool_minutes, 12.0, "un entero vale");
        assert_eq!(Config::load(&temp_file("colgada-0", "stuck_tool_minutes = 0\n")).stuck_tool_minutes, 0.0);
        assert_eq!(Config::load(&temp_file("colgada-neg", "stuck_tool_minutes = -3.0\n")).stuck_tool_minutes, 10.0);
    }

    #[test]
    fn interlineado_por_defecto_y_configurable() {
        assert_eq!(Config::default().line_height, 1.3);
        let c = Config::load(&temp_file("interlineado", "[font]\nline_height = 1.5\n"));
        assert_eq!(c.line_height, 1.5);
    }

    #[test]
    fn cambiar_de_tema_conserva_los_colores_de_config_toml() {
        let mut c = Config::load(&temp_file("tema", "[theme]\ncolor1 = \"#010203\"\n"));
        assert_eq!(c.theme_name, "Noctalia");
        c.set_theme("nord");
        assert_eq!(c.theme_name, "Nord");
        assert_eq!(c.theme.background, [0x2e, 0x34, 0x40]);
        assert_eq!(c.theme.ansi[1], [1, 2, 3]);
        c.set_theme("no existe");
        assert_eq!(c.theme_name, "Nord", "un nombre desconocido no cambia el tema");
    }

    #[test]
    fn config_rota_usa_defecto() {
        let c = Config::load(&temp_file("rota", "[font\nsize = "));
        assert_eq!(c.font_size, 12.0);
        let c = Config::load(&temp_file("color-malo", "[theme]\nbackground = \"rojo\"\n"));
        assert_eq!(c.theme.background, [0x28, 0x2a, 0x36]);
    }
}
