//! `~/.config/tuterm/config.toml`. Todas las claves son opcionales.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

pub type Rgb = [u8; 3];

#[derive(Clone, Debug)]
pub struct Config {
    pub font_family: String,
    pub font_size: f32,
    pub scrollback: usize,
    pub theme: Theme,
    /// Orden que abre un fichero con `Ctrl+clic`, con `{path}`, `{line}` y `{col}`. `None`: `code -g` o `xdg-open`.
    pub editor: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub ansi: [Rgb; 16],
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Rgb,
    pub selection_bg: Rgb,
    pub active_tab_bg: Rgb,
    pub active_tab_fg: Rgb,
    pub inactive_tab_bg: Rgb,
    pub inactive_tab_fg: Rgb,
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
            active_tab_bg: [0xbd, 0x93, 0xf9],
            active_tab_fg: [0x28, 0x2a, 0x36],
            inactive_tab_bg: [0x44, 0x47, 0x5a],
            inactive_tab_fg: [0xd6, 0xd8, 0xe0],
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config { font_family: "monospace".into(), font_size: 12.0, scrollback: 10_000, theme: Theme::default(), editor: None }
    }
}

#[derive(Deserialize, Default)]
struct Raw {
    #[serde(default)]
    font: RawFont,
    scrollback: Option<usize>,
    editor: Option<String>,
    #[serde(default)]
    theme: HashMap<String, String>,
}

#[derive(Deserialize, Default)]
struct RawFont {
    family: Option<String>,
    size: Option<f32>,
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
        if let Some(s) = raw.scrollback {
            c.scrollback = s;
        }
        c.editor = raw.editor;
        let t = &mut c.theme;
        for (key, value) in &raw.theme {
            let Some(rgb) = parse_hex(value) else {
                eprintln!("aviso: color no válido en theme.{key}: {value:?} (usa \"#rrggbb\")");
                continue;
            };
            let slot = match key.as_str() {
                "background" => &mut t.background,
                "foreground" => &mut t.foreground,
                "cursor" => &mut t.cursor,
                k => match k.strip_prefix("color").and_then(|n| n.parse::<usize>().ok()).filter(|&n| n < 16) {
                    Some(n) => &mut t.ansi[n],
                    None => {
                        eprintln!("aviso: clave desconocida theme.{key}");
                        continue;
                    }
                },
            };
            *slot = rgb;
        }
        c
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
        let p = std::env::temp_dir().join(format!("tuterm-config-{}-{name}.toml", std::process::id()));
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn config_por_defecto_es_noctalia() {
        let c = Config::load(Path::new("/nonexistent/tuterm/config.toml"));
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
    fn config_rota_usa_defecto() {
        let c = Config::load(&temp_file("rota", "[font\nsize = "));
        assert_eq!(c.font_size, 12.0);
        let c = Config::load(&temp_file("color-malo", "[theme]\nbackground = \"rojo\"\n"));
        assert_eq!(c.theme.background, [0x28, 0x2a, 0x36]);
    }
}
