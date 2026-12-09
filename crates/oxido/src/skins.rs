//! Skins del chat: una para todos los chats, elegida en «Apariencia» (`settings.chat_skin`). `look` da lo que cambia
//! entre skins; el chat (`chat_view`, `conversation_view` con `bubbles`) pinta con eso y no con colores sueltos.

use crate::config::{Rgb, Theme};
use crate::themes::{Palette, mix};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skin {
    /// Burbujas a la derecha para el usuario; Claude a todo el ancho. Colores del tema.
    Moderno,
    /// El aspecto de la consola de Claude Code: letra monoespaciada, `>` con fondo gris para el usuario, `●` para
    /// Claude. Colores del tema.
    Terminal,
    /// Fósforo verde y ámbar, líneas de barrido y marco de monitor. Colores propios.
    Retro,
    /// Pixel art: esquinas escalonadas y rótulos en letra de píxeles. Colores propios.
    Pixel,
}

pub const ALL: [Skin; 4] = [Skin::Moderno, Skin::Terminal, Skin::Retro, Skin::Pixel];

impl Skin {
    /// La skin guardada en `settings`; una desconocida es «Óxido moderno».
    pub fn from_setting(key: &str) -> Skin {
        ALL.into_iter().find(|s| s.key() == key).unwrap_or(Skin::Moderno)
    }

    pub fn key(self) -> &'static str {
        match self {
            Skin::Moderno => "moderno",
            Skin::Terminal => "terminal",
            Skin::Retro => "retro",
            Skin::Pixel => "pixel",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Skin::Moderno => "Óxido moderno",
            Skin::Terminal => "Terminal de siempre",
            Skin::Retro => "Retro CRT",
            Skin::Pixel => "Píxel",
        }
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

/// El `Look` de `skin` con el tema `theme`. «Óxido moderno» y «Terminal de siempre» salen del tema; «Retro CRT» y
/// «Píxel» llevan sus colores (los de los bocetos, `docs/superpowers/specs/2026-12-09-modo-chat-skins.html`).
pub fn look(skin: Skin, theme: &Theme, pal: &Palette) -> Look {
    let rgb = |c: egui::Color32| [c.r(), c.g(), c.b()];
    let (bg, fg) = (theme.background, theme.foreground);
    // Hacia dónde se aclara u oscurece un texto que no llega a 4,5:1 sobre su fondo.
    let toward = if crate::themes::is_light(theme) { [0, 0, 0] } else { [255, 255, 255] };
    let readable = |c: Rgb, on: Rgb| crate::themes::readable(c, &[on], toward, 4.5);
    match skin {
        Skin::Moderno => {
            let user_bg = mix(bg, theme.ansi[5], 0.22);
            Look { skin, bg, fg, weak: rgb(pal.weak), accent: rgb(pal.claude), user_bg, user_fg: readable(fg, user_bg), user_right: true, user_prefix: "", mono: false, radius: 8.0 }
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
            mono: false,
            radius: 0.0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skin_guardada() {
        assert_eq!(Skin::from_setting("retro"), Skin::Retro);
        assert_eq!(Skin::from_setting("x"), Skin::Moderno);
        for s in ALL {
            assert_eq!(Skin::from_setting(s.key()), s);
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
}
