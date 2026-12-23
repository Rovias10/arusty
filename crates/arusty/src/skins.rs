//! Skins del chat: una para todos los chats, elegida en «Apariencia» (`settings.chat_skin`). `look` da lo que cambia
//! entre skins; el chat (`chat_view`, `conversation_view` con `bubbles`) pinta con eso y no con colores sueltos.

use crate::config::{Rgb, Theme};
use crate::themes::{Palette, mix};
use crate::viewer::rgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skin {
    /// Como htop o Midnight Commander: franjas de color, texto monoespaciado. Mensajes a todo el ancho, con la
    /// cabecera «TÚ» para el usuario. Colores del tema.
    Clasico,
    /// El aspecto de la consola de Claude Code: letra monoespaciada, `>` con fondo gris para el usuario, `●` para
    /// Claude. Colores del tema.
    Terminal,
    /// Fósforo verde y ámbar, líneas de barrido y marco de monitor. Colores propios.
    Retro,
    /// Pixel art plano: cajas lisas de esquinas escalonadas y rótulos en letra de píxeles sobre una trama de puntos. Es la de la
    /// 0.4.1; solo cambian las filas de herramientas y pensamientos. Colores propios.
    Pixel,
    /// «Píxel» con volumen: globos de cómic con pico, botones que se hunden, iconos y pastillas con dibujo. Colores propios.
    PixelNew,
    /// «Píxel» con escenario: cielo con estrellas, colinas y suelo por el que anda el muñeco, retratos y un hilo de puntos
    /// entre lo que hace Claude. Colores propios.
    Cosmic,
}

/// Fondo de «Píxel» y «Cosmic» (barra, pestañas y chat), bajo su trama o su cielo.
const PIXEL_BG: Rgb = [0x1d, 0x1b, 0x2f];

pub const ALL: [Skin; 6] = [Skin::Clasico, Skin::Terminal, Skin::Retro, Skin::Pixel, Skin::PixelNew, Skin::Cosmic];

impl Skin {
    /// «Píxel», «Píxel New» o «Cosmic»: comparten la letra de píxeles, las cajas, los botones, los iconos y las pastillas. Lo que solo es de
    /// una pregunta por ella.
    pub fn is_pixel(self) -> bool {
        matches!(self, Skin::Pixel | Skin::PixelNew | Skin::Cosmic)
    }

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
            Skin::PixelNew => "pixel-new",
            Skin::Cosmic => "cosmic",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Skin::Clasico => "Clásico",
            Skin::Terminal => "Terminal de siempre",
            Skin::Retro => "Retro CRT",
            Skin::Pixel => "Píxel",
            Skin::PixelNew => "Píxel New",
            Skin::Cosmic => "Cosmic",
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
    /// Color de Codex, legible sobre la barra.
    pub codex: Rgb,
    pub wait: Rgb,
    pub run: Rgb,
    pub closed: Rgb,
    /// Alto de una fila de sesión y de una cabecera de sección.
    pub row_h: f32,
    pub header_h: f32,
    /// Colores de los entornos (`envs::Color`: rojo, ámbar, verde y azul), en ese orden (`env_color`).
    pub env: [Rgb; 4],
}

impl Chrome {
    /// Tono de la skin para el color de un entorno.
    pub fn env_color(&self, c: crate::envs::Color) -> Rgb {
        use crate::envs::Color;
        self.env[match c {
            Color::Rojo => 0,
            Color::Ambar => 1,
            Color::Verde => 2,
            Color::Azul => 3,
        }]
    }

    /// Texto legible sobre un relleno de entorno: el de la barra, el normal, negro o blanco.
    pub fn on_env(&self, fill: Rgb) -> Rgb {
        [self.side_bg, self.fg, [0, 0, 0], [255, 255, 255]].into_iter().find(|&c| crate::themes::contrast(c, fill) >= 4.5).unwrap_or([255, 255, 255])
    }
}

/// Etiquetas de entorno con el estilo de la skin, en letra monoespaciada de `size`: «Terminal» `[prod]` en el color
/// del entorno; las demás en vídeo inverso (` PROD ` sobre el color, como las etiquetas de htop, de «Retro» y las cajas
/// de «Píxel»). Con `expired`, detrás va «SSO caducada» en el rojo de la skin.
pub fn env_job(c: &Chrome, tags: &[crate::envs::Tag], expired: bool, size: f32) -> egui::text::LayoutJob {
    let font = egui::FontId::monospace(size);
    let mut job = egui::text::LayoutJob::default();
    for (i, t) in tags.iter().enumerate() {
        let fill = c.env_color(t.color);
        if i > 0 {
            job.append(" ", 0.0, egui::TextFormat::simple(font.clone(), rgb(c.fg)));
        }
        if c.skin == Skin::Terminal {
            job.append(&format!("[{}]", t.name.to_lowercase()), 0.0, egui::TextFormat::simple(font.clone(), rgb(fill)));
        } else {
            let format = egui::TextFormat { background: rgb(fill), ..egui::TextFormat::simple(font.clone(), rgb(c.on_env(fill))) };
            job.append(&format!(" {} ", t.label()), 0.0, format);
        }
    }
    if expired {
        let red = c.env_color(crate::envs::Color::Rojo);
        let text = if c.skin == Skin::Retro { " SSO CADUCADA" } else { " SSO caducada" };
        let format = if c.skin == Skin::Terminal {
            egui::TextFormat::simple(font, rgb(red))
        } else {
            egui::TextFormat { background: rgb(red), ..egui::TextFormat::simple(font, rgb(c.on_env(red))) }
        };
        job.append(text, 0.0, format);
    }
    job
}

/// Colores de egui con la skin. En «Clásico», como htop: el botón, la entrada de menú o la pestaña bajo el ratón va en
/// el color de foco de la skin (`focus_bg`, `focus_fg`), sin borde ni esquinas.
pub fn visuals(skin: Skin, theme: &Theme) -> egui::Visuals {
    let mut v = crate::themes::visuals(theme);
    if skin == Skin::Clasico {
        let c = chrome(skin, theme, &crate::themes::palette(theme));
        for w in [&mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.weak_bg_fill = rgb(c.focus_bg);
            w.bg_fill = rgb(c.focus_bg);
            w.fg_stroke.color = rgb(c.focus_fg);
            w.bg_stroke = egui::Stroke::NONE;
            w.expansion = 0.0;
        }
        for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = egui::CornerRadius::ZERO;
        }
        v.menu_corner_radius = egui::CornerRadius::ZERO;
        v.window_corner_radius = egui::CornerRadius::ZERO;
    }
    v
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
            // Los entornos salen del ANSI del tema, legibles sobre la barra, el foco y la franja de las pestañas.
            let env = [1, 3, 2, 4].map(|i| on(theme.ansi[i], &[side_bg, focus_bg, band_bg]));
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
                codex: on(crate::themes::CODEX, &both),
                wait: on(theme.ansi[3], &both),
                run: on(crate::themes::CLAUDE, &both),
                closed: on(mix(bg, fg, 0.55), &both),
                row_h: if classic { 44.0 } else { 46.0 },
                header_h: if classic { 22.0 } else { 28.0 },
                env,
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
            codex: [0x8d, 0xff, 0xb0],
            wait: [0xff, 0xb3, 0x47],
            run: [0x8d, 0xff, 0xb0],
            closed: [0x4a, 0xa5, 0x6b],
            row_h: 46.0,
            header_h: 30.0,
            env: [[0xff, 0x5f, 0x56], [0xff, 0xb3, 0x47], [0x8d, 0xff, 0xb0], [0x7f, 0xd4, 0xff]],
        },
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => Chrome {
            skin,
            side_bg: PIXEL_BG,
            fg: [0xe8, 0xe6, 0xff],
            weak: pixel_weak(skin),
            band_bg: [0x24, 0x22, 0x3a],
            band_fg: if skin == Skin::Cosmic { [0xb4, 0xa6, 0xff] } else { [0xa5, 0x94, 0xff] },
            focus_bg: [0x2b, 0x29, 0x45],
            focus_fg: [0xe8, 0xe6, 0xff],
            accent: [0xe8, 0x83, 0x4a],
            codex: [0x2f, 0xbf, 0x6a],
            wait: [0xff, 0xd3, 0x4a],
            run: [0xe8, 0x83, 0x4a],
            closed: [0x3d, 0x3a, 0x5c],
            // La caja de la fila (`sidebar::pixel_rect`) mide esto menos la sombra y el hueco entre filas.
            row_h: 64.0,
            header_h: 32.0,
            env: [[0xe8, 0x4a, 0x5f], [0xff, 0xd3, 0x4a], [0x2f, 0xbf, 0x6a], [0x4a, 0x9e, 0xe8]],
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
    /// Texto secundario (horas y notas).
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
    /// Lo que falla: el rojo del tema, legible sobre `bg`.
    pub error: Rgb,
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
            Look { skin, bg, fg, weak: rgb(pal.weak), accent: rgb(pal.claude), user_bg: bg, user_fg: readable(warm, bg), user_right: false, user_prefix: "", mono: true, radius: 0.0, error: readable(theme.ansi[1], bg) }
        }
        Skin::Terminal => {
            let user_bg = mix(bg, fg, 0.10);
            Look { skin, bg, fg, weak: rgb(pal.weak), accent: rgb(pal.claude), user_bg, user_fg: readable(fg, user_bg), user_right: false, user_prefix: ">", mono: true, radius: 0.0, error: readable(theme.ansi[1], bg) }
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
            error: [0xff, 0x6b, 0x6b],
        },
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => Look {
            skin,
            bg: PIXEL_BG,
            fg: [0xe8, 0xe6, 0xff],
            weak: pixel_weak(skin),
            accent: [0xe8, 0x83, 0x4a],
            user_bg: if skin == Skin::Cosmic { [0x4b, 0x3a, 0xa8] } else { [0x5a, 0x45, 0xc4] },
            user_fg: [0xff, 0xff, 0xff],
            user_right: true,
            user_prefix: "",
            mono: true,
            radius: 0.0,
            error: [0xff, 0x6b, 0x6b],
        },
    }
}

/// Texto secundario de «Píxel»; en «Cosmic», más claro, porque va también sobre el cielo.
fn pixel_weak(skin: Skin) -> Rgb {
    if skin == Skin::Cosmic { [0xad, 0xa8, 0xda] } else { [0x9a, 0x95, 0xc8] }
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
    /// Tarjeta de permiso: la orden y el motivo.
    pub const CMD: Color32 = Color32::from_rgb(0xff, 0xe0, 0xb0);
    pub const WHY: Color32 = Color32::from_rgb(0xc9, 0x8a, 0x3a);
    /// Marco del monitor alrededor del chat.
    pub const BEZEL: Color32 = Color32::from_rgb(0x1c, 0x2b, 0x20);
    /// Líneas de barrido: verde casi transparente.
    pub const SCAN: Color32 = Color32::from_rgba_unmultiplied_const(0x8d, 0xff, 0xb0, 10);
}

/// Opacidad de las rayas atenuadas de la barra lateral (separadores sobre `weak`).
pub const RULE_DIM: f32 = 0.4;
/// Opacidad de `focus_bg` en la fila abierta o bajo el ratón de la barra lateral.
pub const HOVER_DIM: f32 = 0.35;

/// Grosor del borde de las cajas de «Píxel» y lo que su contorno y su sombra salen por abajo y por la derecha.
pub const PIXEL_BORDER: f32 = 2.0;
pub const PIXEL_SHADOW: f32 = 4.0;
/// Borde de los globos y del cuadro de escribir de «Píxel».
pub const PIXEL_THICK: f32 = 3.0;
/// Líneas finas de «Píxel»: rayas entre filas, bordes de tabla, de los campos y de los cuadros pequeños.
pub const PIXEL_LINE: f32 = 2.0;
/// Bloque de las barras de vida de los módulos de «Píxel», con su hueco (ancho y alto).
pub const PIXEL_BLOCK: egui::Vec2 = egui::vec2(10.0, 12.0);
/// Tamaño de cada punto de la letra de píxeles en los rótulos (barra, pestañas, chat y módulos).
pub const PIXEL_PX: f32 = 2.0;

/// Caja de «Píxel» con volumen (`pixel_art::boxed`): con `shadow`, la de un panel (contorno, borde, filo claro, canto
/// oscuro y sombra); sin ella, la plana de una pastilla.
pub fn paint_pixel_box(p: &egui::Painter, rect: egui::Rect, fill: egui::Color32, border: egui::Color32, shadow: bool) {
    p.add(pixel_box(rect, fill, border, shadow));
}

/// La caja de `paint_pixel_box` como una forma, para pintarla detrás de un contenido ya puesto (`Painter::set`).
pub fn pixel_box(rect: egui::Rect, fill: egui::Color32, border: egui::Color32, shadow: bool) -> egui::Shape {
    use crate::pixel_art::{Canvas, Level, boxed};
    let mut c = Canvas::default();
    if crate::conversation_view::pix::flat() {
        // «Píxel»: rectángulo liso de borde grueso y, con `shadow`, una sombra maciza.
        if shadow {
            let s = crate::pixel_art::snap(rect).translate(egui::Vec2::splat(PIXEL_THICK));
            c.rect(s.left(), s.top(), s.width(), s.height(), crate::conversation_view::pix::SHADOW);
        }
        crate::pixel_art::flat_box(&mut c, rect, fill, border, PIXEL_THICK, false);
        return c.shape();
    }
    boxed(&mut c, rect, fill, border, if shadow { Level::Mid } else { Level::Low });
    c.shape()
}

/// Nombre del estilo de texto con el que el chat de «Píxel» guarda el alto de línea del texto de lectura.
pub fn line_height_style() -> egui::TextStyle {
    egui::TextStyle::Name("interlineado".into())
}

/// Alto de línea del texto de lectura de `size` puntos en este `ui`: solo lo fija el chat de «Píxel»; `None`, el de la letra.
pub fn line_height(ui: &egui::Ui, size: f32) -> Option<f32> {
    let h = ui.style().text_styles.get(&line_height_style())?.size;
    Some((h * size / crate::themes::scale::TEXT).round())
}

/// Lado de la baldosa de la trama de puntos de «Píxel».
const DOT_TILE: usize = 12;

/// La textura de la trama de puntos de «Píxel» (una baldosa que se repite). Se crea una vez por contexto y se guarda en su
/// memoria: pedirla en cada frame no vuelve a subirla a la GPU.
pub fn dots_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::NULL.with("puntos-pixel");
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return tex;
    }
    let (n, bg, dot) = (DOT_TILE, rgb(PIXEL_BG), crate::conversation_view::pix::DOT);
    let pixels = (0..n * n).map(|k| if matches!((k % n, k / n), (5 | 6, 5 | 6)) { dot } else { bg }).collect();
    let options = egui::TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..egui::TextureOptions::NEAREST };
    let tex = ctx.load_texture("puntos-pixel", egui::ColorImage::new([n, n], pixels), options);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}

/// Pinta el fondo de `skin` en `rect`, un solo rectángulo con una textura: la trama de puntos de «Píxel» o el cielo de
/// «Cosmic».
pub fn paint_dots(skin: Skin, ctx: &egui::Context, p: &egui::Painter, rect: egui::Rect) {
    if skin == Skin::Cosmic {
        return crate::pixel_art::paint_sky(ctx, p, rect);
    }
    let tile = DOT_TILE as f32;
    let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(rect.width() / tile, rect.height() / tile));
    p.image(dots_texture(ctx).id(), rect, uv, egui::Color32::WHITE);
}

/// Líneas de barrido de «Retro CRT»: una cada `SCAN_STEP` px, verde casi transparente. Estáticas: no piden redibujar.
pub fn paint_scanlines(p: &egui::Painter, r: egui::Rect) {
    const SCAN_STEP: f32 = 3.0;
    let mut y = r.top();
    while y < r.bottom() {
        p.hline(r.x_range(), y, egui::Stroke::new(crate::themes::scale::LINE, retro::SCAN));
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
        assert_eq!(Skin::from_setting("cosmic"), Skin::Cosmic);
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
    fn la_trama_de_puntos_se_crea_una_vez() {
        let ctx = egui::Context::default();
        assert_eq!(dots_texture(&ctx).id(), dots_texture(&ctx).id());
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
                for (fg, what) in [(c.fg, "texto"), (c.weak, "atenuado"), (c.wait, "espera"), (c.run, "corriendo"), (c.accent, "acento"), (c.codex, "codex")] {
                    pairs.push((fg, c.side_bg, what));
                    pairs.push((fg, c.focus_bg, what));
                }
                // Las cajas de «Píxel» (filas, usuario y pie) llevan `band_bg`.
                if skin.is_pixel() {
                    for fg in [c.fg, c.weak, c.wait, c.run, c.accent, c.codex] {
                        pairs.push((fg, c.band_bg, "caja"));
                    }
                }
                for (fg, bg, what) in pairs {
                    assert!(crate::themes::contrast(fg, bg) >= 4.5, "{name} {skin:?}: {what} sobre {bg:?}");
                }
            }
        }
    }

    #[test]
    fn entornos_legibles_en_todas_las_skins() {
        use crate::envs::Color;
        for name in crate::themes::NAMES {
            let t = crate::themes::by_name(name).unwrap();
            let p = crate::themes::palette(&t);
            for skin in ALL {
                let c = chrome(skin, &t, &p);
                for color in [Color::Rojo, Color::Ambar, Color::Verde, Color::Azul] {
                    let fill = c.env_color(color);
                    assert!(crate::themes::contrast(c.on_env(fill), fill) >= 4.5, "{name} {skin:?}: texto sobre {color:?}");
                    // «Terminal» pinta el nombre en el color, sobre la barra, el foco y la franja.
                    if skin == Skin::Terminal {
                        for bg in [c.side_bg, c.focus_bg, c.band_bg] {
                            assert!(crate::themes::contrast(fill, bg) >= 4.5, "{name}: {color:?} sobre {bg:?}");
                        }
                    }
                }
                let job = env_job(&c, &[crate::envs::Tag { name: "prod".into(), color: Color::Rojo }], true, 10.0);
                assert!(job.text.contains(if skin == Skin::Terminal { "[prod]" } else { " PROD " }), "{skin:?}: {}", job.text);
                assert!(job.text.to_lowercase().contains("sso caducada"));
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
                assert!(crate::themes::contrast(l.error, l.bg) >= 4.5, "{name} {skin:?}: errores");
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
