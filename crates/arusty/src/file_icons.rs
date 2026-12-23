//! Iconos de fichero y de carpeta del explorador: en «Píxel» y «Cosmic», pixel art; en las demás skins, dibujos de línea
//! sobrios. El color sale del tema con el que se pinta el visor (`skins::body`), así que también es legible en uno claro.

use egui::{Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

use crate::config::Theme;
use crate::conversation_view::pix;
use crate::folder::ext_of;
use crate::pixel_art::{Canvas, Sprite, blend};
use crate::skins::{Look, Skin};
use crate::themes::{mix, scale::{ICON, LINE}};
use crate::viewer::rgb;

/// Qué es una entrada, para dibujarla.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Folder,
    Code,
    Script,
    Data,
    Config,
    Text,
    Table,
    Image,
    Audio,
    Video,
    Archive,
    Pdf,
    Font,
    Secret,
    Other,
}

/// De dónde sale el color: uno de los del terminal o el de la skin.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tint {
    Ansi(usize),
    Accent,
    Weak,
}

const RED: Tint = Tint::Ansi(1);
const GREEN: Tint = Tint::Ansi(2);
const YELLOW: Tint = Tint::Ansi(3);
const BLUE: Tint = Tint::Ansi(4);
const PURPLE: Tint = Tint::Ansi(5);
const CYAN: Tint = Tint::Ansi(6);

/// Por el nombre (en minúsculas) y, si no dice nada, por si se puede ejecutar.
pub fn kind_of(name: &str, dir: bool, exec: bool) -> (Kind, Tint) {
    use Kind::*;
    if dir {
        return (Folder, BLUE);
    }
    match name {
        "makefile" | "justfile" | "dockerfile" | "containerfile" | "cmakelists.txt" => return (Config, CYAN),
        "license" | "licence" | "notice" | "readme" | "copying" | "authors" | "changelog" => return (Text, Tint::Weak),
        n if n.starts_with(".env") => return (Secret, YELLOW),
        n if n.starts_with(".git") || n.starts_with(".editorconfig") => return (Config, Tint::Weak),
        _ => {}
    }
    match ext_of(name) {
        "rs" => (Code, Tint::Accent),
        "py" | "pyi" | "ts" | "tsx" | "c" | "h" | "lua" | "sql" | "dart" => (Code, BLUE),
        "js" | "jsx" | "mjs" | "cjs" => (Code, YELLOW),
        "go" | "vue" | "swift" | "zig" => (Code, CYAN),
        "cpp" | "cc" | "hpp" | "cs" | "php" | "kt" | "java" | "rb" | "scala" | "ex" | "exs" | "hs" | "wgsl" | "glsl" => (Code, PURPLE),
        "html" | "htm" | "xml" | "svg" | "svelte" => (Code, RED),
        "css" | "scss" | "sass" | "less" => (Code, PURPLE),
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" => (Script, GREEN),
        "json" | "jsonl" | "yaml" | "yml" | "toml" | "ron" => (Data, YELLOW),
        "ini" | "cfg" | "conf" | "desktop" | "service" | "properties" => (Config, Tint::Weak),
        "lock" => (Secret, Tint::Weak),
        "pem" | "key" | "crt" | "asc" | "gpg" | "p12" => (Secret, YELLOW),
        "md" | "markdown" | "rst" | "adoc" => (Text, BLUE),
        "txt" | "log" | "diff" | "patch" | "tex" => (Text, Tint::Weak),
        "csv" | "tsv" | "xlsx" | "xls" | "ods" | "parquet" | "db" | "sqlite" => (Table, GREEN),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "avif" | "tiff" | "psd" | "heic" | "ppm" => (Image, PURPLE),
        "mp3" | "ogg" | "flac" | "wav" | "opus" | "m4a" => (Audio, CYAN),
        "mp4" | "mkv" | "webm" | "mov" | "avi" => (Video, RED),
        "zip" | "gz" | "xz" | "zst" | "tar" | "7z" | "rar" | "bz2" | "tgz" | "deb" | "rpm" | "jar" => (Archive, YELLOW),
        "pdf" | "epub" => (Pdf, RED),
        "docx" | "doc" | "odt" | "rtf" | "pptx" => (Text, CYAN),
        "ttf" | "otf" | "woff" | "woff2" => (Font, CYAN),
        _ if exec => (Script, GREEN),
        _ => (Other, Tint::Weak),
    }
}

pub fn color(tint: Tint, look: &Look, theme: &Theme) -> Color32 {
    match tint {
        Tint::Ansi(i) => rgb(theme.ansi[i]),
        Tint::Accent => rgb(look.accent),
        Tint::Weak => rgb(look.weak),
    }
}

// `#` borde, `+` relleno, `o` lo más claro.
const FOLDER: Sprite = &[
    "######......", //
    "#oooo#......",
    "#oooo#######",
    "#oooooooooo#",
    "############",
    "#++++++++++#",
    "#++++++++++#",
    "#++++++++++#",
    "#++++++++++#",
    "############",
];
const SHEET: Sprite = &[
    "#######...", //
    "#+++++##..",
    "#+++++#o#.",
    "#+++++####",
    "#++++++++#",
    "#++++++++#",
    "#++++++++#",
    "#++++++++#",
    "#++++++++#",
    "#++++++++#",
    "#++++++++#",
    "##########",
];
const PICTURE: Sprite = &[
    "############", //
    "#++++++++++#",
    "#+oo+++++++#",
    "#+oo+++x+++#",
    "#+++++xxx++#",
    "#+x++xxxxx+#",
    "#xxxxxxxxxx#",
    "#xxxxxxxxxx#",
    "############",
];

/// El dibujo de dentro de la hoja, de 6×5.
fn emblem(k: Kind) -> Sprite {
    match k {
        Kind::Code => &[".#..#.", "#....#", ".#..#."],
        Kind::Script => &["#.....", ".#....", "#.....", "...###"],
        Kind::Data => &[".#..#.", ".#..#.", "#....#", ".#..#.", ".#..#."],
        Kind::Config => &["#.##.#", ".####.", "##..##", ".####.", "#.##.#"],
        Kind::Text => &["######", "......", "####..", "......", "#####."],
        Kind::Table => &["######", "#.#..#", "######", "#.#..#", "######"],
        Kind::Audio => &["..####", "..#..#", "..#..#", "###.##", "##..##"],
        Kind::Video => &[".#....", ".###..", ".#####", ".###..", ".#...."],
        Kind::Archive => &["..##..", "...##.", "..##..", "...##.", "..##.."],
        Kind::Pdf => &["#####.", "#...#.", "#####.", "#.....", "#....."],
        Kind::Font => &["..##..", ".#..#.", ".####.", ".#..#.", ".#..#."],
        Kind::Secret => &[".####.", ".#..#.", "######", "##..##", "######"],
        Kind::Folder | Kind::Image | Kind::Other => &[],
    }
}

/// Qué se pinta: su tipo, su color y, para la hoja grande, su extensión.
#[derive(Clone, Copy)]
pub struct Icon<'a> {
    pub kind: Kind,
    pub color: Color32,
    pub ext: &'a str,
}

/// Pinta el icono centrado en `rect`. Las skins de píxeles lo hacen con el mayor píxel entero que cabe.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, look: &Look) {
    if look.skin.is_pixel() {
        let mut c = Canvas::default();
        pixel(&mut c, rect, icon);
        c.paint(p);
    } else {
        sober(p, rect, icon, look);
    }
}

fn pixel(c: &mut Canvas, rect: Rect, Icon { kind, color, .. }: Icon) {
    let base = match kind {
        Kind::Folder => FOLDER,
        Kind::Image => PICTURE,
        _ => SHEET,
    };
    let size = vec2(base[0].len() as f32, base.len() as f32);
    let s = (rect.width() / 12.0).min(rect.height() / 12.0).floor().max(1.0);
    let at = (rect.center() - size * s / 2.0).round();
    let (dark, fill, light) = match kind {
        // Una carpeta es de su color; una hoja, oscura con el dibujo de su color.
        Kind::Folder => (blend(color, pix::INK, 0.55), color, blend(color, Color32::WHITE, 0.45)),
        _ => (blend(color, pix::INK, 0.25), blend(pix::INK, color, 0.18), blend(color, Color32::WHITE, 0.5)),
    };
    c.sprite(at, s, base, |b| match b {
        b'#' => Some(dark),
        b'+' => Some(fill),
        b'o' => Some(light),
        b'x' => Some(color),
        _ => None,
    });
    let mark = emblem(kind);
    let rows = mark.len() as f32;
    c.sprite(at + vec2(2.0, 5.0 + ((5.0 - rows) / 2.0).floor()) * s, s, mark, |b| (b == b'#').then_some(light));
}

fn sober(p: &Painter, rect: Rect, Icon { kind, color, ext }: Icon, look: &Look) {
    let h = rect.height().min(rect.width() * 1.1);
    let big = h > 30.0;
    let line = Stroke::new(if big { ICON } else { LINE }, blend(color, rgb(look.bg), 0.15));
    let faint = rgb(mix(look.bg, [color.r(), color.g(), color.b()], 0.16));
    let c = rect.center();
    let at = |x: f32, y: f32| pos2(c.x + x * h, c.y + y * h);
    let half = |p: Pos2| pos2(p.x.round() + 0.5, p.y.round() + 0.5);
    let shape = |pts: &[(f32, f32)], fill: Color32| Shape::convex_polygon(pts.iter().map(|&(x, y)| half(at(x, y))).collect(), fill, line);
    match kind {
        Kind::Folder => {
            p.add(shape(&[(-0.46, -0.34), (-0.12, -0.34), (-0.04, -0.22), (0.46, -0.22), (0.46, 0.34), (-0.46, 0.34)], faint));
            p.line_segment([half(at(-0.46, -0.1)), half(at(0.46, -0.1))], line);
        }
        Kind::Image => {
            p.add(shape(&[(-0.46, -0.34), (0.46, -0.34), (0.46, 0.34), (-0.46, 0.34)], faint));
            p.circle_filled(at(-0.2, -0.12), h * 0.07, color);
            p.add(Shape::line([(-0.4, 0.24), (-0.12, 0.02), (0.04, 0.14), (0.2, -0.06), (0.4, 0.2)].iter().map(|&(x, y)| at(x, y)).collect(), line));
        }
        _ => {
            p.add(shape(&[(-0.34, -0.46), (0.12, -0.46), (0.34, -0.24), (0.34, 0.46), (-0.34, 0.46)], faint));
            p.add(Shape::line(vec![half(at(0.12, -0.46)), half(at(0.12, -0.24)), half(at(0.34, -0.24))], line));
            let label = if ext.is_empty() || ext.chars().count() > 4 { "" } else { ext };
            if big && !label.is_empty() {
                let text = if look.skin == Skin::Terminal { label.to_string() } else { label.to_uppercase() };
                p.text(at(0.0, 0.16), egui::Align2::CENTER_CENTER, text, FontId::monospace((h * 0.2).round()), color);
            } else if kind != Kind::Other {
                for (y, w) in [(0.02, 0.36), (0.2, 0.24)] {
                    p.line_segment([half(at(-0.18, y)), half(at(-0.18 + w, y))], line);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_tipo_por_su_nombre() {
        let k = |n: &str| kind_of(n, false, false).0;
        assert_eq!([k("a.rs"), k("foto.jpeg"), k("datos.csv"), k("makefile"), k(".env.local"), k("raro")], [Kind::Code, Kind::Image, Kind::Table, Kind::Config, Kind::Secret, Kind::Other]);
        assert_eq!(kind_of("a.rs", true, false).0, Kind::Folder);
        assert_eq!(kind_of("correr", false, true).0, Kind::Script);
        assert_eq!(kind_of("nota.txt", false, true).0, Kind::Text, "un permiso de más no cambia lo que es");
    }

    #[test]
    fn los_dibujos_son_rectangulares() {
        use Kind::*;
        let all = [Code, Script, Data, Config, Text, Table, Audio, Video, Archive, Pdf, Font, Secret].map(emblem);
        for s in all.into_iter().chain([FOLDER, SHEET, PICTURE]) {
            assert!(s.iter().all(|r| r.len() == s[0].len()), "{s:?}");
        }
        assert!(all.iter().all(|s| s[0].len() == 6 && s.len() <= 5));
    }
}
