//! Skins del chat: una para todos los chats, elegida en «Apariencia» (`settings.chat_skin`). `look` da lo que cambia
//! entre skins; el chat (`chat_view`, `conversation_view` con `bubbles`) pinta con eso y no con colores sueltos.

use crate::config::{Rgb, Theme};
use crate::themes::{Palette, mix};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skin {
    /// Como htop o Midnight Commander: franjas de color, texto monoespaciado. Burbujas a la derecha para el usuario
    /// en el chat; Claude a todo el ancho. Colores del tema.
    Clasico,
    /// El aspecto de la consola de Claude Code: letra monoespaciada, `>` con fondo gris para el usuario, `●` para
    /// Claude. Colores del tema.
    Terminal,
    /// Fósforo verde y ámbar, líneas de barrido y marco de monitor. Colores propios.
    Retro,
    /// Pixel art: esquinas escalonadas y rótulos en letra de píxeles. Colores propios.
    Pixel,
}

pub const ALL: [Skin; 4] = [Skin::Clasico, Skin::Terminal, Skin::Retro, Skin::Pixel];

impl Skin {
    /// La skin guardada en `settings`; una desconocida (también `moderno`, el nombre antiguo) es «Clásico».
    pub fn from_setting(key: &str) -> Skin {
        ALL.into_iter().find(|s| s.key() == key).unwrap_or(Skin::Clasico)
    }

    pub fn key(self) -> &'static str {
        match self {
            Skin::Clasico => "clasico",
            Skin::Terminal => "terminal",
            Skin::Retro => "retro",
            Skin::Pixel => "pixel",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Skin::Clasico => "Clásico",
            Skin::Terminal => "Terminal de siempre",
            Skin::Retro => "Retro CRT",
            Skin::Pixel => "Píxel",
        }
    }
}

/// Colores y medidas de la barra lateral y de la barra de pestañas de cada skin. Colores en `Rgb`, como `Look`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chrome {
    pub skin: Skin,
    /// Fondo de la barra lateral y texto normal.
    pub side_bg: Rgb,
    pub fg: Rgb,
    /// Texto secundario (horas, estado, caché).
    pub weak: Rgb,
    /// Franjas de sección y de la barra de pestañas: fondo y texto.
    pub band_bg: Rgb,
    pub band_fg: Rgb,
    /// Fila o pestaña con el foco: fondo y texto.
    pub focus_bg: Rgb,
    pub focus_fg: Rgb,
    /// Color de Claude y estados de sesión (esperando, corriendo, cerrada).
    pub accent: Rgb,
    pub wait: Rgb,
    pub run: Rgb,
    pub closed: Rgb,
    /// Alto de una fila de sesión y de una cabecera de sección.
    pub row_h: f32,
    pub header_h: f32,
    /// Todo el texto de la barra en letra monoespaciada.
    pub mono: bool,
}

/// El `Chrome` de `skin` con el tema `theme`. «Clásico» y «Terminal de siempre» salen del tema; «Retro CRT» y
/// «Píxel» llevan los colores de sus bocetos.
pub fn chrome(skin: Skin, theme: &Theme, _pal: &Palette) -> Chrome {
    match skin {
        Skin::Clasico | Skin::Terminal => {
            let toward = if crate::themes::is_light(theme) { [0, 0, 0] } else { [255, 255, 255] };
            let (bg, fg, blue) = (theme.background, theme.foreground, theme.ansi[4]);
            let classic = skin == Skin::Clasico;
            let side_bg = if classic { mix(bg, fg, 0.04) } else { bg };
            // Fila con el foco en vídeo inverso: el color de selección del tema (Clásico) o un 10 % de texto (Terminal).
            let focus_bg = if classic { theme.selection_bg } else { mix(bg, fg, 0.10) };
            // Franja de Clásico: el azul del tema mezclado con el fondo; el texto se aclara u oscurece hasta ser legible.
            let band_bg = if classic { mix(side_bg, blue, 0.30) } else { side_bg };
            let on = |c: Rgb, bgs: &[Rgb]| crate::themes::readable(c, bgs, toward, 4.5);
            let both = [side_bg, focus_bg];
            Chrome {
                skin,
                side_bg,
                fg: on(fg, &both),
                weak: on(mix(bg, fg, 0.55), &both),
                band_bg,
                band_fg: on(fg, &[band_bg]),
                focus_bg,
                focus_fg: on(fg, &[focus_bg]),
                accent: on(crate::themes::CLAUDE, &both),
                wait: on(theme.ansi[3], &both),
                run: on(crate::themes::CLAUDE, &both),
                closed: on(mix(bg, fg, 0.55), &both),
                row_h: if classic { 44.0 } else { 46.0 },
                header_h: if classic { 22.0 } else { 28.0 },
                mono: true,
            }
        }
        Skin::Retro => Chrome {
            skin,
            side_bg: [0x07, 0x0b, 0x08],
            fg: [0x8d, 0xff, 0xb0],
            weak: [0x4a, 0xa5, 0x6b],
            band_bg: [0x8d, 0xff, 0xb0],
            band_fg: [0x07, 0x11, 0x0a],
            focus_bg: [0x14, 0x24, 0x18],
            focus_fg: [0xff, 0xb3, 0x47],
            accent: [0xff, 0xb3, 0x47],
            wait: [0xff, 0xb3, 0x47],
            run: [0x8d, 0xff, 0xb0],
            closed: [0x4a, 0xa5, 0x6b],
            row_h: 46.0,
            header_h: 30.0,
            mono: true,
        },
        Skin::Pixel => Chrome {
            skin,
            side_bg: [0x1d, 0x1b, 0x2f],
            fg: [0xe8, 0xe6, 0xff],
            weak: [0x9a, 0x95, 0xc8],
            band_bg: [0x24, 0x22, 0x3a],
            band_fg: [0xa5, 0x94, 0xff],
            focus_bg: [0x2b, 0x29, 0x45],
            focus_fg: [0xe8, 0xe6, 0xff],
            accent: [0xe8, 0x83, 0x4a],
            wait: [0xff, 0xd3, 0x4a],
            run: [0xe8, 0x83, 0x4a],
            closed: [0x3d, 0x3a, 0x5c],
            row_h: 60.0,
            header_h: 30.0,
            mono: true,
        },
    }
}

/// Lo que cambia entre skins. Colores en `Rgb` (los tests miran su contraste); se pintan con `viewer::rgb`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub skin: Skin,
    /// Fondo del panel de chat y texto normal.
    pub bg: Rgb,
    pub fg: Rgb,
    /// Texto secundario (horas, notas, «Copiar»).
    pub weak: Rgb,
    /// Color de Claude: su marca, su nombre, el borde de su respuesta.
    pub accent: Rgb,
    /// Mensaje del usuario: fondo y texto.
    pub user_bg: Rgb,
    pub user_fg: Rgb,
    /// El mensaje del usuario va en burbuja a la derecha; si no, en una línea a todo el ancho con `user_prefix`.
    pub user_right: bool,
    pub user_prefix: &'static str,
    /// Texto de los mensajes en letra monoespaciada.
    pub mono: bool,
    /// Radio de las esquinas de burbujas y recuadros (0: rectos o escalonados).
    pub radius: f32,
}

/// El `Look` de `skin` con el tema `theme`. «Clásico» y «Terminal de siempre» salen del tema; «Retro CRT» y
/// «Píxel» llevan sus propios colores.
pub fn look(skin: Skin, theme: &Theme, pal: &Palette) -> Look {
    let rgb = |c: egui::Color32| [c.r(), c.g(), c.b()];
    let (bg, fg) = (theme.background, theme.foreground);
    // Hacia dónde se aclara u oscurece un texto que no llega a 4,5:1 sobre su fondo.
    let toward = if crate::themes::is_light(theme) { [0, 0, 0] } else { [255, 255, 255] };
    let readable = |c: Rgb, on: Rgb| crate::themes::readable(c, &[on], toward, 4.5);
    match skin {
        Skin::Clasico => {
            // Mensajes a todo el ancho sobre el fondo del chat; el del usuario, en un tono cálido (el amarillo del
            // tema mezclado con el texto). `user_bg` es el fondo del chat: la cabecera «TÚ» lleva `ansi[3]`.
            let warm = mix(theme.ansi[3], fg, 0.5);
            Look { skin, bg, fg, weak: rgb(pal.weak), accent: rgb(pal.claude), user_bg: bg, user_fg: readable(warm, bg), user_right: false, user_prefix: "", mono: true, radius: 0.0 }
        }
        Skin::Terminal => {
            let user_bg = mix(bg, fg, 0.10);
            Look { skin, bg, fg, weak: rgb(pal.weak), accent: rgb(pal.claude), user_bg, user_fg: readable(fg, user_bg), user_right: false, user_prefix: ">", mono: true, radius: 0.0 }
        }
        Skin::Retro => Look {
            skin,
            bg: [0x07, 0x0b, 0x08],
            fg: [0x8d, 0xff, 0xb0],
            weak: [0x3f, 0x8f, 0x5c],
            accent: [0xff, 0xb3, 0x47],
            user_bg: [0x14, 0x24, 0x18],
            user_fg: [0xff, 0xb3, 0x47],
            user_right: false,
            user_prefix: ">",
            mono: true,
            radius: 0.0,
        },
        Skin::Pixel => Look {
            skin,
            bg: [0x1d, 0x1b, 0x2f],
            fg: [0xe8, 0xe6, 0xff],
            weak: [0x9a, 0x95, 0xc8],
            accent: [0xe8, 0x83, 0x4a],
            user_bg: [0x5a, 0x45, 0xc4],
            user_fg: [0xff, 0xff, 0xff],
            user_right: true,
            user_prefix: "",
            mono: true,
            radius: 0.0,
        },
    }
}

/// Colores de «Retro CRT» que no salen de `Look` (los de su boceto).
pub mod retro {
    use egui::Color32;
    /// Texto sobre el ámbar y sobre el verde (etiquetas y cabecera en vídeo inverso).
    pub const ON_AMBER: Color32 = Color32::from_rgb(0x1a, 0x0f, 0x00);
    pub const ON_GREEN: Color32 = Color32::from_rgb(0x07, 0x11, 0x0a);
    /// Lo que falla o se borra.
    pub const BAD: Color32 = Color32::from_rgb(0xff, 0x6b, 0x6b);
    /// Rayas entre secciones.
    pub const RULE: Color32 = Color32::from_rgb(0x1f, 0x3a, 0x28);
    /// Fondo de la línea del mensaje fijo.
    pub const PIN_BG: Color32 = Color32::from_rgb(0x0b, 0x14, 0x0e);
}

/// Líneas de barrido de «Retro CRT»: una cada `SCAN_STEP` px, verde casi transparente. Estáticas: no piden redibujar.
pub fn paint_scanlines(p: &egui::Painter, r: egui::Rect) {
    const SCAN_STEP: f32 = 3.0;
    let line = egui::Color32::from_rgba_unmultiplied(0x8d, 0xff, 0xb0, 10);
    let mut y = r.top();
    while y < r.bottom() {
        p.hline(r.x_range(), y, egui::Stroke::new(1.0, line));
        y += SCAN_STEP;
    }
}

/// Texto de una cabecera en vídeo inverso sobre `fill`: el primero de fondo del tema, texto del tema, negro y blanco
/// que llega a 4,5:1.
pub fn on_fill(fill: Rgb, theme: &Theme) -> Rgb {
    [theme.background, theme.foreground, [0, 0, 0], [255, 255, 255]]
        .into_iter()
        .find(|&c| crate::themes::contrast(c, fill) >= 4.5)
        .unwrap_or([255, 255, 255])
}

/// El azul del tema de «Clásico» legible sobre el fondo del chat: borde del cuadro de escribir y prompt `>`.
pub fn blue(theme: &Theme) -> Rgb {
    let toward = if crate::themes::is_light(theme) { [0, 0, 0] } else { [255, 255, 255] };
    crate::themes::readable(theme.ansi[4], &[theme.background], toward, 4.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skin_guardada() {
        assert_eq!(Skin::from_setting("retro"), Skin::Retro);
        assert_eq!(Skin::from_setting("x"), Skin::Clasico);
        for s in ALL {
            assert_eq!(Skin::from_setting(s.key()), s);
        }
    }

    #[test]
    fn moderno_guardado_es_clasico() {
        assert_eq!(Skin::from_setting("moderno"), Skin::Clasico);
        assert_eq!(Skin::from_setting("x"), Skin::Clasico);
        assert_eq!(Skin::Clasico.key(), "clasico");
    }

    #[test]
    fn barra_legible_en_los_ocho_temas() {
        for name in crate::themes::NAMES {
            let t = crate::themes::by_name(name).unwrap();
            let p = crate::themes::palette(&t);
            for skin in ALL {
                let c = chrome(skin, &t, &p);
                let mut pairs = vec![(c.band_fg, c.band_bg, "franja"), (c.focus_fg, c.focus_bg, "foco")];
                // Estos textos se pintan sobre la barra y sobre la fila con el foco.
                for (fg, what) in [(c.fg, "texto"), (c.weak, "atenuado"), (c.wait, "espera"), (c.run, "corriendo"), (c.accent, "acento")] {
                    pairs.push((fg, c.side_bg, what));
                    pairs.push((fg, c.focus_bg, what));
                }
                for (fg, bg, what) in pairs {
                    assert!(crate::themes::contrast(fg, bg) >= 4.5, "{name} {skin:?}: {what} sobre {bg:?}");
                }
            }
        }
    }

    #[test]
    fn texto_legible_en_los_ocho_temas() {
        for name in crate::themes::NAMES {
            let t = crate::themes::by_name(name).unwrap();
            let p = crate::themes::palette(&t);
            for skin in ALL {
                let l = look(skin, &t, &p);
                assert!(crate::themes::contrast(l.fg, l.bg) >= 4.5, "{name} {skin:?}: texto sobre el fondo");
                assert!(crate::themes::contrast(l.user_fg, l.user_bg) >= 4.5, "{name} {skin:?}: mensaje del usuario");
                assert!(crate::themes::contrast(l.weak, l.bg) >= 3.0, "{name} {skin:?}: texto secundario");
            }
        }
    }

    #[test]
    fn cabeceras_de_clasico_legibles_en_los_ocho_temas() {
        for name in crate::themes::NAMES {
            let t = crate::themes::by_name(name).unwrap();
            let p = crate::themes::palette(&t);
            let l = look(Skin::Clasico, &t, &p);
            for fill in [t.ansi[3], l.accent] {
                assert!(crate::themes::contrast(on_fill(fill, &t), fill) >= 4.5, "{name}: cabecera sobre {fill:?}");
            }
            assert!(crate::themes::contrast(blue(&t), l.bg) >= 4.5, "{name}: azul del prompt");
        }
    }
}
