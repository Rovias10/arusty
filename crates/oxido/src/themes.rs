//! Temas predefinidos y colores de egui derivados del tema.
//! Los valores salen de la paleta oficial de cada tema para terminal (kitty o alacritty).
//! Excepciones, para que el texto se lea: la selección usa un gris de la paleta en vez del color de
//! acento (aquí la selección no cambia el color del texto), y alguna pestaña usa otro color de la paleta.

use crate::config::{Rgb, Theme};

/// Nombres de los temas, en el orden del menú. El primero es el de por defecto.
pub const NAMES: [&str; 8] =
    ["Noctalia", "Nord", "Tokyo Night", "Catppuccin Mocha", "Gruvbox Dark", "One Dark", "Catppuccin Latte", "Solarized Light"];

const fn hex(v: u32) -> Rgb {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// `ansi`, fondo, texto, cursor, selección y pestañas (activa fondo/texto, inactiva fondo/texto).
fn build(ansi: [u32; 16], bg: u32, fg: u32, cursor: u32, sel: u32, tabs: [u32; 4]) -> Theme {
    Theme {
        ansi: ansi.map(hex),
        background: hex(bg),
        foreground: hex(fg),
        cursor: hex(cursor),
        selection_bg: hex(sel),
        active_tab_bg: hex(tabs[0]),
        active_tab_fg: hex(tabs[1]),
        inactive_tab_bg: hex(tabs[2]),
        inactive_tab_fg: hex(tabs[3]),
    }
}

/// Tema por nombre, sin distinguir mayúsculas. `None` si no existe.
pub fn by_name(name: &str) -> Option<Theme> {
    let name = NAMES.iter().find(|n| n.eq_ignore_ascii_case(name))?;
    Some(match *name {
        "Noctalia" => Theme::default(),
        "Nord" => build(
            [
                0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0, //
                0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
            ],
            0x2e3440,
            0xd8dee9,
            0xd8dee9,
            0x434c5e,
            [0x88c0d0, 0x2e3440, 0x3b4252, 0xd8dee9],
        ),
        // Pestaña inactiva: el texto oficial (#545c7e) no llega a 4,5:1; se usa `color7`.
        "Tokyo Night" => build(
            [
                0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6, //
                0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
            ],
            0x1a1b26,
            0xc0caf5,
            0xc0caf5,
            0x283457,
            [0x7aa2f7, 0x16161e, 0x292e42, 0xa9b1d6],
        ),
        // Selección: `surface2` en vez de `rosewater`.
        "Catppuccin Mocha" => build(
            [
                0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de, //
                0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
            ],
            0x1e1e2e,
            0xcdd6f4,
            0xf5e0dc,
            0x585b70,
            [0xcba6f7, 0x11111b, 0x181825, 0xcdd6f4],
        ),
        "Gruvbox Dark" => build(
            [
                0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984, //
                0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
            ],
            0x282828,
            0xebdbb2,
            0xebdbb2,
            0x504945,
            [0xfabd2f, 0x282828, 0x3c3836, 0xebdbb2],
        ),
        "One Dark" => build(
            [
                0x282c34, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf, //
                0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff,
            ],
            0x282c34,
            0xabb2bf,
            0x528bff,
            0x3e4451,
            [0x61afef, 0x282c34, 0x3e4451, 0xabb2bf],
        ),
        // Selección: `surface2`. Pestaña inactiva: `crust`, porque `overlay0` no llega a 4,5:1.
        "Catppuccin Latte" => build(
            [
                0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be, //
                0x6c6f85, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc,
            ],
            0xeff1f5,
            0x4c4f69,
            0xdc8a78,
            0xacb0be,
            [0x8839ef, 0xeff1f5, 0xdce0e8, 0x4c4f69],
        ),
        // Texto: `base01`. El oficial, `base00`, se queda en 4,1:1 sobre `base3`.
        "Solarized Light" => build(
            [
                0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5, //
                0x002b36, 0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
            ],
            0xfdf6e3,
            0x586e75,
            0x586e75,
            0xeee8d5,
            [0x586e75, 0xfdf6e3, 0xeee8d5, 0x073642],
        ),
        _ => return None,
    })
}

/// Luminancia relativa de WCAG 2.
fn luminance(c: Rgb) -> f64 {
    let lin = |v: u8| {
        let v = v as f64 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

/// Relación de contraste de WCAG 2, de 1 a 21.
pub(crate) fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub fn is_light(t: &Theme) -> bool {
    luminance(t.background) > 0.5
}

/// `a` mezclado con `b` en proporción `k` (0: `a`, 1: `b`).
pub fn mix(a: Rgb, b: Rgb, k: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * k).round() as u8)
}

fn c32(c: Rgb) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

/// Naranja de Claude y verde de Codex: los colores de marca de cada agente.
pub const CLAUDE: Rgb = [0xd9, 0x77, 0x57];
pub const CODEX: Rgb = [0x50, 0xfa, 0x7b];

/// Colores de la interfaz derivados del tema. Todos los textos llegan a 4,5:1 sobre los fondos de fila
/// (`row_backgrounds`): `bar_bg`, la fila abierta y la fila bajo el ratón.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub bar_bg: egui::Color32,
    pub viewer_bg: egui::Color32,
    pub border: egui::Color32,
    pub selection: egui::Color32,
    pub weak: egui::Color32,
    pub alert: egui::Color32,
    pub wait: egui::Color32,
    pub ok: egui::Color32,
    pub claude: egui::Color32,
    pub codex: egui::Color32,
}

impl Palette {
    pub fn agent(&self, a: stats::Agent) -> egui::Color32 {
        match a {
            stats::Agent::Claude => self.claude,
            stats::Agent::Codex => self.codex,
        }
    }
}

/// `c` si ya llega a `min`:1 de contraste sobre todos los `bgs`; si no, `c` mezclado hacia `toward` en pasos
/// de 0,05 hasta el primero que llega. Si ninguno llega, `toward`.
pub(crate) fn readable(c: Rgb, bgs: &[Rgb], toward: Rgb, min: f64) -> Rgb {
    (0..=20).map(|i| mix(c, toward, i as f32 * 0.05)).find(|&m| bgs.iter().all(|&bg| contrast(m, bg) >= min)).unwrap_or(toward)
}

/// Fondo de la barra lateral: el del tema con un 4 % del texto.
fn bar_of(t: &Theme) -> Rgb {
    mix(t.background, t.foreground, 0.04)
}

/// Los tres fondos de una fila de la barra lateral: la barra, la fila abierta (`selection.bg_fill` al 35 % sobre
/// la barra, `sidebar.rs`, `row_ui`) y la fila bajo el ratón (`widgets.hovered.bg_fill` de `visuals`).
pub fn row_backgrounds(t: &Theme) -> [Rgb; 3] {
    let bar = bar_of(t);
    [bar, mix(bar, t.selection_bg, 0.35), mix(t.background, t.foreground, HOVER)]
}

/// Proporción del texto en el fondo de un control bajo el ratón (`visuals`, `widgets.hovered`).
const HOVER: f32 = 0.18;

pub fn palette(t: &Theme) -> Palette {
    let (bg, fg) = (t.background, t.foreground);
    let bar = bar_of(t);
    let rows = row_backgrounds(t);
    // Los acentos se oscurecen hacia negro en los temas claros y se aclaran hacia el texto en los oscuros:
    // así conservan el tono. Mezclar hacia el texto gris de un tema claro dejaba todos los colores iguales.
    let toward = if is_light(t) { [0, 0, 0] } else { fg };
    let text = |c: Rgb| c32(readable(c, &rows, toward, 4.5));
    Palette {
        bar_bg: c32(bar),
        viewer_bg: c32(bg),
        border: c32(mix(bg, fg, 0.18)),
        selection: c32(t.selection_bg),
        weak: c32(readable(mix(bg, fg, 0.55), &rows, toward, 4.5)),
        alert: text(t.ansi[1]),
        wait: text(t.ansi[3]),
        ok: text(t.ansi[2]),
        claude: text(CLAUDE),
        codex: text(CODEX),
    }
}

/// Escala única de la interfaz: espacios, radio y tamaños de letra. Ningún número suelto fuera de aquí.
pub mod scale {
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const RADIUS: f32 = 4.0;
    pub const TEXT: f32 = 13.0;
    pub const SMALL: f32 = 11.0;
    /// Título y cifras grandes del mapa de agentes (`agent_map.rs`). No se usa en otro sitio.
    pub const FIGURE: f32 = 20.0;
}

/// Velo que se pinta sobre un panel sin foco: el fondo del tema con alfa `(1 - dim) * 255`. `dim >= 1.0` lo desactiva.
pub fn veil(bg: Rgb, dim: f32) -> Option<egui::Color32> {
    if dim >= 1.0 {
        return None;
    }
    let [r, g, b] = bg;
    Some(egui::Color32::from_rgba_unmultiplied(r, g, b, ((1.0 - dim) * 255.0).round() as u8))
}

/// Opacidad del punto de una sesión que corre en el instante `t` (s): va de 0,55 a 1 y vuelve cada 0,8 s.
pub fn pulse(t: f64) -> f32 {
    0.55 + 0.45 * (t * std::f64::consts::TAU / 1.6).sin().abs() as f32
}

/// Tamaños de letra y espacios de egui según `scale`. Los radios van en `visuals`.
pub fn apply_scale(style: &mut egui::Style) {
    use scale::*;
    style.text_styles.get_mut(&egui::TextStyle::Body).unwrap().size = TEXT;
    style.text_styles.get_mut(&egui::TextStyle::Button).unwrap().size = TEXT;
    style.text_styles.get_mut(&egui::TextStyle::Small).unwrap().size = SMALL;
    style.spacing.item_spacing = egui::vec2(S2, S1);
    style.spacing.button_padding = egui::vec2(S2, S1);
}

/// Colores de egui (menús, barra lateral, botones) derivados del tema: oscuros o claros según el fondo.
pub fn visuals(t: &Theme) -> egui::Visuals {
    let (bg, fg) = (t.background, t.foreground);
    let p = palette(t);
    let mut v = if is_light(t) { egui::Visuals::light() } else { egui::Visuals::dark() };
    v.panel_fill = p.bar_bg;
    // Sin parpadeo: con un campo enfocado redibujaría dos veces por segundo y la CPU en reposo no sería 0 %.
    v.text_cursor.blink = false;
    v.warn_fg_color = p.wait;
    v.error_fg_color = p.alert;
    v.weak_text_color = Some(p.weak);
    v.window_fill = c32(mix(bg, fg, 0.06));
    v.faint_bg_color = c32(mix(bg, fg, 0.03));
    v.extreme_bg_color = c32(mix(bg, fg, 0.08));
    v.window_stroke.color = p.border;
    v.selection.bg_fill = p.selection;
    v.selection.stroke.color = c32(fg);
    v.hyperlink_color = c32(t.ansi[4]);
    let w = &mut v.widgets;
    w.noninteractive.fg_stroke.color = c32(fg);
    w.noninteractive.bg_stroke.color = p.border;
    for state in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.corner_radius = egui::CornerRadius::same(scale::RADIUS as u8);
    }
    v.window_corner_radius = egui::CornerRadius::same(scale::RADIUS as u8);
    v.menu_corner_radius = egui::CornerRadius::same(scale::RADIUS as u8);
    let w = &mut v.widgets;
    for (state, k) in [(&mut w.inactive, 0.10), (&mut w.hovered, HOVER), (&mut w.active, 0.26), (&mut w.open, 0.14)] {
        state.bg_fill = c32(mix(bg, fg, k));
        state.weak_bg_fill = c32(mix(bg, fg, k));
        state.fg_stroke.color = c32(fg);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_cursor_de_texto_no_parpadea() {
        // El parpadeo redibuja dos veces por segundo con un campo enfocado: la CPU en reposo dejaría de ser 0 %.
        assert!(!visuals(&Theme::default()).text_cursor.blink);
    }

    #[test]
    fn velo_del_panel_sin_foco() {
        let bg = Theme::default().background;
        assert_eq!(veil(bg, 1.0), None, "1,0 lo desactiva");
        assert_eq!(veil(bg, 0.78).unwrap().a(), 56, "el mismo velo que antes de la fase 2");
        assert_eq!(veil(bg, 0.5).unwrap().a(), 128);
    }

    #[test]
    fn todos_los_nombres_tienen_tema_y_noctalia_es_el_de_por_defecto() {
        for n in NAMES {
            assert!(by_name(n).is_some(), "{n}");
        }
        assert_eq!(by_name("noctalia").unwrap().background, Theme::default().background);
        assert!(by_name("no existe").is_none());
    }

    #[test]
    fn texto_y_pestanas_tienen_contraste_wcag_aa() {
        for n in NAMES {
            let t = by_name(n).unwrap();
            // La selección es un fondo de paso: basta con 3:1.
            for (que, a, b, min) in [
                ("texto", t.foreground, t.background, 4.5),
                ("pestaña activa", t.active_tab_fg, t.active_tab_bg, 4.5),
                ("pestaña inactiva", t.inactive_tab_fg, t.inactive_tab_bg, 4.5),
                ("texto sobre selección", t.foreground, t.selection_bg, 3.0),
            ] {
                let r = contrast(a, b);
                assert!(r >= min, "{n}: {que} {r:.2}:1");
            }
        }
    }

    #[test]
    fn escala_en_el_estilo_y_en_los_radios() {
        use scale::*;
        let mut s = egui::Style::default();
        apply_scale(&mut s);
        assert_eq!(s.text_styles[&egui::TextStyle::Body].size, TEXT);
        assert_eq!(s.text_styles[&egui::TextStyle::Small].size, SMALL);
        assert_eq!(s.spacing.item_spacing, egui::vec2(S2, S1));
        let v = visuals(&by_name("Nord").unwrap());
        assert_eq!(v.widgets.inactive.corner_radius, egui::CornerRadius::same(RADIUS as u8));
        assert_eq!(v.window_corner_radius, egui::CornerRadius::same(RADIUS as u8));
    }

    /// Distancia euclidiana mínima en RGB (0 a 441) entre dos colores de estado. Con 30 todavía se distinguen
    /// a primera vista (el par más cercano de los ocho temas, `espera`-`ok` en Solarized Light, mide 38).
    const MIN_DIST: f64 = 30.0;

    fn rgb_of(c: egui::Color32) -> Rgb {
        [c.r(), c.g(), c.b()]
    }

    #[test]
    fn colores_legibles_en_los_ocho_temas() {
        for n in NAMES {
            let t = by_name(n).unwrap();
            let p = palette(&t);
            let [bar, open, hover] = row_backgrounds(&t);
            assert_eq!(bar, rgb_of(p.bar_bg));
            assert_eq!(hover, rgb_of(visuals(&t).widgets.hovered.bg_fill), "{n}: el fondo bajo el ratón es el de egui");
            for (fondo, bg) in [("barra", bar), ("fila abierta", open), ("ratón", hover)] {
                for (que, c) in [("débil", p.weak), ("aviso", p.alert), ("espera", p.wait), ("ok", p.ok), ("claude", p.claude), ("codex", p.codex)] {
                    let r = contrast(rgb_of(c), bg);
                    assert!(r >= 4.5, "{n}: {que} sobre {fondo} {r:.2}:1");
                }
            }
        }
        let t = Theme::default();
        assert_eq!(palette(&t).wait, c32(t.ansi[3]), "un color que ya se lee no cambia");
        let mut t = by_name("Catppuccin Latte").unwrap();
        t.ansi[3] = t.background;
        assert!(contrast(rgb_of(palette(&t).wait), bar_of(&t)) >= 4.5, "[theme] con el amarillo igual que el fondo");
    }

    #[test]
    fn colores_de_estado_distinguibles_en_los_ocho_temas() {
        for n in NAMES {
            let p = palette(&by_name(n).unwrap());
            let all = [("espera", p.wait), ("ok", p.ok), ("aviso", p.alert), ("claude", p.claude), ("codex", p.codex)];
            for (i, (a, ca)) in all.iter().enumerate() {
                for (b, cb) in &all[i + 1..] {
                    // Verde con verde y rojo con naranja son parecidos por diseño: `ok` y `codex` son verdes,
                    // `aviso` y `claude` son rojo y naranja. Nunca aparecen juntos como único dato de un estado.
                    if matches!((*a, *b), ("ok", "codex") | ("aviso", "claude")) {
                        continue;
                    }
                    let d = ((0..3).map(|k| (rgb_of(*ca)[k] as f64 - rgb_of(*cb)[k] as f64).powi(2)).sum::<f64>()).sqrt();
                    assert!(d >= MIN_DIST, "{n}: {a} y {b} se parecen ({d:.0})");
                }
            }
        }
    }

    #[test]
    fn visuals_usan_la_paleta() {
        let t = by_name("Nord").unwrap();
        let (v, p) = (visuals(&t), palette(&t));
        assert_eq!(v.warn_fg_color, p.wait);
        assert_eq!(v.weak_text_color, Some(p.weak));
        assert_eq!(v.panel_fill, p.bar_bg);
        assert_eq!(v.widgets.noninteractive.bg_stroke.color, p.border);
    }

    #[test]
    fn claros_y_oscuros() {
        let claros: Vec<_> = NAMES.into_iter().filter(|n| is_light(&by_name(n).unwrap())).collect();
        assert_eq!(claros, ["Catppuccin Latte", "Solarized Light"]);
        assert!(visuals(&by_name("Nord").unwrap()).dark_mode);
        assert!(!visuals(&by_name("Catppuccin Latte").unwrap()).dark_mode);
    }

    #[test]
    fn contraste_de_referencia() {
        assert!((contrast([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 1e-9);
        assert_eq!(mix([0, 0, 0], [200, 100, 50], 0.5), [100, 50, 25]);
    }
}
