//! Dibujo de «Píxel» y «Cosmic»: rectángulos sin suavizar en una sola malla (`Canvas`), cajas con volumen, botones, iconos y,
//! solo de «Cosmic», el escenario (cielo, colinas y suelo). Todo va en una rejilla de `P` puntos.

use egui::{Color32, Pos2, Rect, Vec2, pos2, vec2};

use crate::conversation_view::pix;

/// Lado de un píxel del dibujo, en puntos.
pub const P: f32 = 2.0;

/// Mezcla de `a` y `b` (`t`: cuánto de `b`), opaca.
pub fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Texto legible sobre `fill`: el que más contrasta de la tinta oscura de la skin y el blanco.
pub fn ink(fill: Color32) -> Color32 {
    let c = |x: Color32| crate::themes::contrast([x.r(), x.g(), x.b()], [fill.r(), fill.g(), fill.b()]);
    if c(pix::INK) >= c(Color32::WHITE) { pix::INK } else { Color32::WHITE }
}

/// «Píxel» escribe en blanco sobre sus rellenos macizos («ENVIAR», «PERMITIR»), como en sus bocetos: la sombra de esas letras,
/// que es lo que las separa del verde. `None` en «Cosmic», que las pone en `ink`.
pub fn fill_shadow(fill: Color32) -> Option<Color32> {
    match pix::skin() {
        crate::skins::Skin::PixelNew => Some(blend(fill, pix::INK, 0.75)),
        // En blanco y sin sombra: del color del relleno, no se ve.
        crate::skins::Skin::Pixel => Some(fill),
        _ => None,
    }
}

/// Rectángulos de color sin suavizado, en una sola malla: egui difumina los bordes de `rect_filled` y casi no pinta los de
/// 1×1; además, un dibujo entero cuesta una forma y no cientos.
#[derive(Default)]
pub struct Canvas(egui::Mesh);

impl Canvas {
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color32) {
        self.0.add_colored_rect(Rect::from_min_size(pos2(x, y), vec2(w, h)), color);
    }

    /// Pinta `rows` desde `at` con píxeles de `s` puntos; `color` da el color de cada letra (`None`: transparente). Cada
    /// tramo seguido de la misma letra es un rectángulo.
    pub fn sprite(&mut self, at: Pos2, s: f32, rows: &[&str], color: impl Fn(u8) -> Option<Color32>) {
        for (y, row) in rows.iter().enumerate() {
            let row = row.as_bytes();
            let mut x = 0;
            while x < row.len() {
                let run = row[x..].iter().take_while(|&&b| b == row[x]).count();
                if let Some(c) = color(row[x]) {
                    self.rect(at.x + x as f32 * s, at.y + y as f32 * s, run as f32 * s, s, c);
                }
                x += run;
            }
        }
    }

    pub fn shape(self) -> egui::Shape {
        egui::Shape::mesh(self.0)
    }

    pub fn paint(self, p: &egui::Painter) {
        p.add(self.shape());
    }
}

/// Alto de una caja sobre el fondo: burbuja y tarjeta importante, panel, y pastilla.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    High,
    Mid,
    Low,
}

/// `r` con las coordenadas en puntos enteros: así los bordes caen en la rejilla de la pantalla.
pub fn snap(r: Rect) -> Rect {
    Rect::from_min_max(r.min.round(), r.max.round())
}

/// El borde de un píxel de grosor de `r` con las esquinas en escalera: `stairs` da cuántos píxeles se mete cada fila
/// desde la esquina. Cada lado con su color (`None`: no se pinta); las esquinas de abajo a la izquierda y de arriba a la
/// derecha llevan el de la izquierda y el de la derecha.
pub fn ring(c: &mut Canvas, r: Rect, stairs: &[f32], [top, right, bottom, left]: [Option<Color32>; 4]) {
    let first = stairs.first().copied().unwrap_or(0.0) * P;
    let side = stairs.len().max(1) as f32 * P;
    for (color, y) in [(top, r.top()), (bottom, r.bottom() - P)] {
        if let Some(color) = color {
            c.rect(r.left() + first, y, r.width() - first * 2.0, P, color);
        }
    }
    for (color, x) in [(left, r.left()), (right, r.right() - P)] {
        if let Some(color) = color {
            c.rect(x, r.top() + side, P, r.height() - side * 2.0, color);
        }
    }
    for k in 1..stairs.len() {
        let (inset, w) = (stairs[k] * P, (stairs[k - 1] - stairs[k]).max(1.0) * P);
        for (color, x, y) in [
            (top, r.left() + inset, r.top() + k as f32 * P),
            (right, r.right() - inset - w, r.top() + k as f32 * P),
            (left, r.left() + inset, r.bottom() - (k + 1) as f32 * P),
            (bottom, r.right() - inset - w, r.bottom() - (k + 1) as f32 * P),
        ] {
            if let Some(color) = color {
                c.rect(x, y, w, P, color);
            }
        }
    }
}

/// Lo que rodea el relleno de una caja: sombra dura abajo a la derecha, contorno oscuro (por fuera de `r`), borde de
/// color, filo claro arriba y a la izquierda y canto oscuro abajo y a la derecha (por dentro). `Low`, sin sombra ni contorno.
pub fn edges(c: &mut Canvas, r: Rect, border: Color32, level: Level) {
    if pix::flat() {
        return flat_edges(c, r, border, crate::skins::PIXEL_THICK, true);
    }
    let all = |color| [Some(color); 4];
    let (outline, line, inner): (&[f32], &[f32], &[f32]) = if level == Level::High { (&[3.0, 2.0, 1.0, 0.0], &[2.0, 1.0, 0.0], &[1.0, 0.0]) } else { (&[2.0, 1.0, 0.0], &[1.0, 0.0], &[]) };
    if level != Level::Low {
        let out = r.expand(P);
        let shadow = [None, Some(pix::SHADOW), Some(pix::SHADOW), Some(pix::SHADOW)];
        for k in 1..=if level == Level::High { 2 } else { 1 } {
            ring(c, out.translate(Vec2::splat(k as f32 * P)), outline, shadow);
        }
        ring(c, out, outline, all(pix::OUTLINE));
    }
    ring(c, r, line, all(border));
    let (light, dark) = (Color32::from_white_alpha(if level == Level::High { 26 } else { 16 }), Color32::from_black_alpha(70));
    ring(c, r.shrink(P), inner, [Some(light), Some(dark), Some(dark), Some(light)]);
}

/// El relleno de una caja con las esquinas de `edges`.
fn fill_box(c: &mut Canvas, r: Rect, fill: Color32, level: Level) {
    let n = if level == Level::High { 2 } else { 1 };
    for k in 0..n {
        let inset = (n - k) as f32 * P;
        c.rect(r.left() + inset, r.top() + k as f32 * P, r.width() - inset * 2.0, P, fill);
        c.rect(r.left() + inset, r.bottom() - (k + 1) as f32 * P, r.width() - inset * 2.0, P, fill);
    }
    let n = n as f32 * P;
    c.rect(r.left(), r.top() + n, r.width(), r.height() - n * 2.0, fill);
}

/// Caja de «Píxel»: relleno liso y borde de `b` puntos por dentro de `r`; con `stairs`, cada esquina en un escalón. Sin filos,
/// contorno ni sombra.
pub fn flat_box(c: &mut Canvas, r: Rect, fill: Color32, border: Color32, b: f32, stairs: bool) {
    let inner = snap(r).shrink(b);
    c.rect(inner.left(), inner.top(), inner.width(), inner.height(), fill);
    flat_edges(c, r, border, b, stairs);
}

/// El borde de `flat_box`.
fn flat_edges(c: &mut Canvas, r: Rect, border: Color32, b: f32, stairs: bool) {
    let r = snap(r);
    let (cut, inner) = (if stairs { b * 2.0 } else { 0.0 }, r.shrink(b));
    for y in [r.top(), r.bottom() - b] {
        c.rect(r.left() + cut, y, r.width() - cut * 2.0, b, border);
    }
    for x in [r.left(), r.right() - b] {
        c.rect(x, r.top() + cut.max(b), b, r.height() - cut.max(b) * 2.0, border);
    }
    if stairs {
        for x in [inner.left(), inner.right() - b] {
            for y in [inner.top(), inner.bottom() - b] {
                c.rect(x, y, b, b, border);
            }
        }
    }
}

/// Una caja entera: relleno y `edges`. El contorno sale 2 puntos de `rect` y la sombra, 4 (6 en `High`).
pub fn boxed(c: &mut Canvas, rect: Rect, fill: Color32, border: Color32, level: Level) {
    let r = snap(rect);
    if pix::flat() {
        return flat_box(c, r, fill, border, if level == Level::High { crate::skins::PIXEL_THICK } else { P }, level != Level::Low);
    }
    fill_box(c, r, fill, level);
    edges(c, r, border, level);
}

/// Alto del canto oscuro de un botón sin pulsar.
const EDGE: f32 = 4.0;

/// La caja de un botón: más clara bajo el ratón y, pulsada, 2 puntos más abajo y sin parte del canto. Devuelve el
/// rectángulo donde va su contenido.
pub fn button_box(p: &egui::Painter, rect: Rect, fill: Color32, border: Color32, r: &egui::Response, enabled: bool) -> Rect {
    let mut c = Canvas::default();
    let face = button(&mut c, rect, fill, border, r, enabled);
    c.paint(p);
    face
}

/// `button_box` sobre un lienzo, para pintarla detrás de un contenido ya puesto.
pub fn button(c: &mut Canvas, rect: Rect, fill: Color32, border: Color32, r: &egui::Response, enabled: bool) -> Rect {
    button_edge(c, rect, fill, border, r, enabled, EDGE)
}

/// `button` con el canto de `edge` puntos: 2 en los botones pequeños de los mensajes.
pub fn button_edge(c: &mut Canvas, rect: Rect, fill: Color32, border: Color32, r: &egui::Response, enabled: bool, edge: f32) -> Rect {
    let (over, down) = (enabled && r.hovered(), enabled && r.is_pointer_button_down_on());
    if pix::flat() {
        flat_box(c, rect, if over { blend(fill, Color32::WHITE, if down { 0.04 } else { 0.08 }) } else { fill }, border, P, false);
        return snap(rect).shrink(P);
    }
    let sink = if down { P } else { 0.0 };
    let rect = snap(rect);
    let face = Rect::from_min_max(rect.min + vec2(0.0, sink), rect.max);
    let fill = if over && !down { blend(fill, Color32::WHITE, 0.12) } else { fill };
    let border = if over { blend(border, Color32::WHITE, 0.25) } else { border };
    fill_box(c, face, fill, Level::Low);
    let edge = edge - sink;
    c.rect(face.left() + P, face.bottom() - P - edge, face.width() - P * 2.0, edge, blend(fill, Color32::BLACK, 0.35));
    ring(c, face, &[1.0, 0.0], [Some(border); 4]);
    c.rect(face.left() + P, face.top() + P, face.width() - P * 2.0, P, blend(fill, Color32::WHITE, 0.16));
    Rect::from_min_max(face.min + vec2(P, P), face.max - vec2(P, P + edge))
}

/// Pinta `text` en letra de píxeles centrado en vertical en `rect`, desde `x`. Con `shadow`, una copia oscura un píxel
/// abajo a la derecha. Devuelve su ancho.
pub fn text_in(p: &egui::Painter, rect: Rect, x: f32, text: &str, color: Color32, shadow: Option<Color32>) -> f32 {
    // La fila 0 de la letra es la de los acentos: el centro de las siete filas del glifo cae 9 puntos más abajo.
    let at = pos2(x, rect.center().y - 9.0).round();
    if let Some(s) = shadow {
        crate::pixel_font::paint(p, at + Vec2::splat(P), text, P, s);
    }
    crate::pixel_font::paint(p, at, text, P, color)
}

/// Dibujos de pocos píxeles: `#` color principal, `+` su sombra, `o` el claro.
pub type Sprite = &'static [&'static str];

pub const TERMINAL: Sprite = &["#########", "#+++++++#", "#+o+++++#", "#++o++++#", "#+o+++++#", "#+++oo++#", "#+++++++#", "#########", "..#####.."];
pub const BOOK: Sprite = &[".........", ".###.###.", "#ooo#ooo#", "#o+o#o+o#", "#ooo#ooo#", "#o+o#o+o#", "#ooo#ooo#", "####+####", "....+...."];
pub const LENS: Sprite = &[".####....", "#oo++#...", "#o+++#...", "#++++#...", "#++++#...", ".####....", ".....##..", "......##.", ".......##"];
pub const PENCIL: Sprite = &[".......++", "......o++", ".....###o", "....###o.", "...###o..", "..###o...", ".o##o....", ".+oo.....", "++......."];
pub const HEAD: Sprite = &[".........", ".ooooooo.", ".#######.", ".#x###x#.", "#########", "#########", ".+++++++.", ".+.+.+.+.", "........."];
pub const GLOBE: Sprite = &["..#####..", ".#oo+###.", "#ooo++###", "#oo++oo##", "#++++ooo#", "##+++ooo#", "###+++o##", ".###+++#.", "..#####.."];
pub const PLUG: Sprite = &["..o...o..", "..o...o..", ".#######.", ".#o####+.", ".######+.", "..####+..", "...##+...", "....#....", "....####."];
pub const GEAR: Sprite = &["...###...", ".#.###.#.", "..#####..", "###+++###", "###+++###", "###+++###", "..#####..", ".#.###.#.", "...###..."];
pub const THOUGHT: Sprite = &["..#####..", ".#######.", "#########", "##+#+#+##", "#########", ".#######.", "..#####..", ".##......", "#........"];

pub const CHECK: Sprite = &["......#", ".....##", "#...##.", "##.##..", ".###...", "..#...."];
/// La ✓ de una casilla.
pub const TICK: Sprite = &[".....#", "#...##", "##.##.", ".###..", "..#..."];
pub const CROSS: Sprite = &["#....#", "##..##", ".####.", ".####.", "##..##", "#....#"];
const SAND: [Sprite; 3] = [
    &["#######", ".#ooo#.", ".#ooo#.", "..#o#..", ".#...#.", ".#...#.", "#######"],
    &["#######", ".#...#.", ".#ooo#.", "..#o#..", ".#.o.#.", ".#.o.#.", "#######"],
    &["#######", ".#...#.", ".#...#.", "..#o#..", ".#.o.#.", ".#ooo#.", "#######"],
];
const RIGHT: Sprite = &["#..", "##.", "###", "##.", "#.."];
const DOWN: Sprite = &["#####", ".###.", "..#.."];

pub const BOLT: Sprite = &["...##..", "..##...", ".##....", ".#####.", "...##..", "..##...", ".##...."];
pub const SHIELD: Sprite = &["#######", "#oo+++#", "#oo+++#", "#oo+++#", ".#o++#.", "..#+#..", "...#..."];
pub const HEART: Sprite = &[".##.##.", "#oo####", "#o#####", "#######", ".#####.", "..###..", "...#..."];
pub const ARROW: Sprite = &["...#...", "...##..", "######.", "#######", "######.", "...##..", "...#..."];
pub const PRESS: Sprite = &["#######", "..###..", "...#...", ".......", "...#...", "..###..", "#######"];
pub const LOOP: Sprite = &[".####.#", "#....##", "#...###", ".......", "###...#", "##....#", "#.####."];
pub const PERSON: Sprite = &["..###..", "..###..", "..###..", ".......", ".#####.", "#######", "#######"];
pub const WEIGHT: Sprite = &[".#.....#.", "##.....##", "##ooooo##", "##.....##", ".#.....#."];
pub const PLAY: Sprite = &["##.....", "####...", "######.", "#######", "######.", "####...", "##....."];
pub const STOP: Sprite = &["######", "######", "######", "######", "######", "######"];
pub const CLIPBOARD: Sprite = &["..###..", "###o###", "#+++++#", "#+ooo+#", "#+++++#", "#+ooo+#", "#+++++#", "#######"];

/// Tamaño de un dibujo con píxeles de `P`.
pub fn sprite_size(s: Sprite) -> Vec2 {
    vec2(s[0].len() as f32, s.len() as f32) * P
}

/// Pinta un dibujo centrado en `center`: `#` en `color`, `+` más oscuro y `o` más claro.
pub fn icon(c: &mut Canvas, center: Pos2, s: Sprite, color: Color32) {
    let (dark, light) = (blend(color, pix::INK, 0.6), blend(color, Color32::WHITE, 0.65));
    c.sprite((center - sprite_size(s) / 2.0).round(), P, s, |b| match b {
        b'#' => Some(color),
        b'+' => Some(dark),
        b'o' => Some(light),
        b'x' => Some(pix::INK),
        _ => None,
    });
}

/// Reloj de arena de una herramienta sin resultado: cae con `t` y con `t = 0` está quieto.
pub fn hourglass(c: &mut Canvas, center: Pos2, color: Color32, t: f64) {
    icon(c, center, SAND[(t * 2.5) as usize % SAND.len()], color);
}

/// Flecha de desplegar: hacia abajo si `open`, hacia la derecha si no.
pub fn chevron(c: &mut Canvas, center: Pos2, open: bool, color: Color32) {
    icon(c, center, if open { DOWN } else { RIGHT }, color);
}

/// Icono y color de la casilla de una herramienta (o de «Exploró» y «Pensó») según su nombre.
pub fn tool(name: &str) -> (Sprite, Color32) {
    let c = Color32::from_rgb;
    match name {
        "Bash" | "BashOutput" | "KillShell" | "TaskOutput" | "PowerShell" | "shell" | "exec_command" => (TERMINAL, c(0x5f, 0xd9, 0x9a)),
        "Read" | "NotebookRead" => (BOOK, c(0x7a, 0xb8, 0xff)),
        "Grep" | "Glob" | "ToolSearch" | "Exploró" => (LENS, c(0x6f, 0xe0, 0xe8)),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "apply_patch" => (PENCIL, c(0xff, 0xc4, 0x5c)),
        "Task" | "Agent" => (HEAD, c(0xe8, 0x83, 0x4a)),
        "WebFetch" | "WebSearch" => (GLOBE, c(0x5f, 0xa8, 0xff)),
        "Pensó" => (THOUGHT, c(0xb4, 0xa6, 0xff)),
        n if n.starts_with("mcp__") => (PLUG, c(0xe6, 0x8c, 0xe0)),
        n if n.starts_with("fish") => (TERMINAL, c(0xb4, 0xa6, 0xff)),
        _ => (GEAR, c(0xb4, 0xb0, 0xd8)),
    }
}

/// La casilla de 22 puntos de una herramienta: su icono sobre un fondo oscuro de su color.
pub fn tool_slot(c: &mut Canvas, center: Pos2, name: &str) {
    let (sprite, color) = tool(name);
    if pix::flat() {
        // Solo la silueta, de un color.
        let at = (center - sprite_size(sprite) / 2.0).round();
        return c.sprite(at, P, sprite, |b| matches!(b, b'#' | b'o').then_some(color));
    }
    let r = Rect::from_center_size(center.round(), Vec2::splat(SLOT));
    boxed(c, r, blend(pix::INK, color, 0.22), blend(pix::TOOL_BG, color, 0.42), Level::Low);
    icon(c, r.center(), sprite, color);
}

/// Lado de la casilla de `tool_slot`.
pub const SLOT: f32 = 24.0;

/// Bloques de una barra de vida: `cells` de ellos en `width` puntos, llenos en proporción a `value` (0–1); lo que no da para un bloque más queda sin pintar. Uno que no
/// llega a lleno pero no es cero enseña al menos un bloque.
pub fn bar(c: &mut Canvas, at: Pos2, size: Vec2, cells: usize, value: f32, color: Color32) {
    let at = at.round();
    if pix::flat() {
        // Bloques lisos y separados, sin marco.
        let step = (size.x / cells as f32).floor();
        let full = ((value.clamp(0.0, 1.0) * cells as f32).round() as usize).max(usize::from(value > 0.0));
        for i in 0..cells {
            c.rect(at.x + step * i as f32, at.y + (size.y - 7.0) / 2.0, step - P, 7.0, if i < full { color } else { pix::tool_border() });
        }
        return;
    }
    let step = ((size.x - P) / cells as f32 / P).floor() * P;
    c.rect(at.x, at.y, step * cells as f32 + P, size.y, pix::OUTLINE);
    let full = ((value.clamp(0.0, 1.0) * cells as f32).round() as usize).max(usize::from(value > 0.0));
    for i in 0..cells {
        let (x, y, w, h) = (at.x + P + step * i as f32, at.y + P, step - P, size.y - P * 2.0);
        if i < full {
            c.rect(x, y, w, h, color);
            if h > P * 2.0 {
                c.rect(x, y, w, P, blend(color, Color32::WHITE, 0.45));
                c.rect(x, y + h - P, w, P, blend(color, Color32::BLACK, 0.3));
            }
        } else {
            c.rect(x, y, w, h, pix::EMPTY);
        }
    }
}

/// Color del contexto usado: verde, ámbar desde `CONTEXT_WARN` (reescribirlo sale caro) y rojo desde el 80 % del modelo.
pub fn context_color(tokens: u64) -> Color32 {
    if tokens * 10 >= crate::app::CONTEXT_MAX * 8 {
        pix::BAD
    } else if tokens >= crate::chat_view::CONTEXT_WARN {
        pix::AMBER
    } else {
        pix::GOOD
    }
}

/// Números que parecen al azar y son siempre los mismos para la misma semilla.
struct Seed(u32);

impl Seed {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

/// Franja del día: cambia los colores del cielo.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Time {
    Small,
    Dawn,
    Day,
    Dusk,
    Night,
}

pub fn time_of(hour: u32) -> Time {
    match hour {
        0..=5 => Time::Small,
        6..=8 => Time::Dawn,
        9..=16 => Time::Day,
        17..=19 => Time::Dusk,
        _ => Time::Night,
    }
}

/// Las bandas del cielo, de arriba al horizonte. Oscuras siempre: encima van textos sin caja (test `cielo_legible`).
fn sky(t: Time) -> [Color32; 5] {
    let c = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
    match t {
        Time::Small => [0x10132a, 0x131731, 0x171c39, 0x1b2342, 0x202b4c],
        Time::Dawn => [0x181631, 0x1f193a, 0x291d42, 0x352246, 0x402848],
        Time::Day => [0x161a37, 0x19203f, 0x1d2648, 0x202b4e, 0x253253],
        Time::Dusk => [0x191531, 0x221839, 0x2e1b3e, 0x3b203e, 0x48283c],
        Time::Night => [0x15132a, 0x191730, 0x1d1b37, 0x231f42, 0x2b244f],
    }
    .map(c)
}

/// Matriz de Bayer 4×4: el umbral de cada píxel del tramado, de 0 a 1.
fn bayer(x: usize, y: usize) -> f32 {
    const M: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    (M[y % 4][x % 4] as f32 + 0.5) / 16.0
}

/// Color a la altura `v` (0–1) de `bands`: planas, con el paso de una a otra tramado.
fn band(bands: &[Color32], v: f32, x: usize, y: usize) -> Color32 {
    let f = v.clamp(0.0, 1.0) * (bands.len() - 1) as f32;
    let i = (f as usize).min(bands.len() - 2);
    let mixed = ((f - i as f32 - 0.3) / 0.4).clamp(0.0, 1.0);
    bands[i + usize::from(mixed > bayer(x, y))]
}

/// Ancho de las texturas del escenario, en píxeles del dibujo: se repiten a lo ancho.
const TILE: usize = 512;
/// Alto del degradado del cielo desde el horizonte; más arriba, el color de arriba.
const SKY_H: usize = 460;

/// El cielo de `t`: bandas tramadas y estrellas de tres tamaños, siempre en el mismo sitio. El horizonte queda abajo.
fn sky_image(t: Time, h: usize) -> egui::ColorImage {
    let bands = sky(t);
    let mut px = Vec::with_capacity(TILE * h);
    for y in 0..h {
        let v = 1.0 - (h - 1 - y) as f32 / SKY_H as f32;
        px.extend((0..TILE).map(|x| band(&bands, v, x, y)));
    }
    let mut seed = Seed(0x9e37_79b9);
    // De día casi no se ven.
    let stars = TILE * h / if t == Time::Day { 6000 } else { 1100 };
    for _ in 0..stars {
        let (x, up, kind) = (seed.below(TILE), seed.below(h), seed.below(24));
        let tint = [Color32::WHITE, Color32::from_rgb(0xb4, 0xa6, 0xff), Color32::from_rgb(0xff, 0xd9, 0xa0)][seed.below(3)];
        let y = h - 1 - up;
        let mut dot = |dx: usize, dy: usize, a: f32| {
            let k = ((y + dy) % h) * TILE + (x + dx) % TILE;
            px[k] = blend(px[k], tint, a);
        };
        match kind {
            0 => {
                dot(1, 1, 0.75);
                for (dx, dy) in [(1, 0), (0, 1), (2, 1), (1, 2)] {
                    dot(dx, dy, 0.28);
                }
            }
            1..=5 => dot(0, 0, 0.5),
            _ => dot(0, 0, 0.2),
        }
    }
    egui::ColorImage::new([TILE, h], px)
}

/// Filas de las colinas (encima del suelo) y del suelo en la textura de `ground_image`.
const HILLS: usize = 46;
const SOIL: usize = 210;

/// Colinas con pinos, la hierba y la tierra. Encima de las colinas, transparente.
fn ground_image(t: Time) -> egui::ColorImage {
    let s = sky(t);
    let (far, near) = (blend(s[4], s[0], 0.35), blend(s[3], pix::INK, 0.45));
    let grass = [0x6fb08c, 0x3f7a66, 0x2a5550].map(|v: u32| blend(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8), s[4], 0.3));
    let soil = [0x2c2444, 0x241d3a, 0x1d1832, 0x18142b].map(|v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
    let mut px = vec![Color32::TRANSPARENT; TILE * (HILLS + SOIL)];
    let wave = |x: usize, parts: &[(f32, f32, f32)]| parts.iter().map(|(n, a, f)| a * (x as f32 * n * std::f32::consts::TAU / TILE as f32 + f).sin()).sum::<f32>();
    for x in 0..TILE {
        let back = (26.0 + wave(x, &[(3.0, 9.0, 0.4), (7.0, 4.0, 2.0), (17.0, 1.5, 1.0)])) as usize;
        let front = (11.0 + wave(x, &[(2.0, 5.0, 3.0), (5.0, 3.0, 0.0), (13.0, 1.2, 0.5)])) as usize;
        for up in 0..back.max(front) {
            px[(HILLS - 1 - up) * TILE + x] = if up < front { near } else { far };
        }
    }
    let mut seed = Seed(0x1234_5671);
    // Pinos sobre la colina de delante.
    for _ in 0..26 {
        let (x, tall) = (seed.below(TILE), 7 + seed.below(5));
        let base = (9.0 + wave(x, &[(2.0, 5.0, 3.0), (5.0, 3.0, 0.0), (13.0, 1.2, 0.5)])) as usize;
        for k in 0..tall {
            let half = (tall - 1 - k) / 2 - usize::from(k % 3 == 2 && k + 2 < tall);
            for dx in 0..=half * 2 {
                px[(HILLS - 1 - (base + k).min(HILLS - 1)) * TILE + (x + TILE + dx - half) % TILE] = near;
            }
        }
    }
    for y in 0..SOIL {
        for x in 0..TILE {
            px[(HILLS + y) * TILE + x] = match y {
                0 => grass[0],
                1 => if bayer(x, y) < 0.4 { grass[0] } else { grass[1] },
                2 => grass[1],
                // La hierba acaba en dientes sobre la tierra.
                3 => if (x * 7 / 5) % 4 < 2 { grass[1] } else { grass[2] },
                4 => if (x * 7 / 5) % 4 < 2 { grass[2] } else { soil[0] },
                _ => band(&soil, y as f32 / 70.0, x, y),
            };
        }
    }
    // Matas sobre la hierba y piedras en la tierra.
    for _ in 0..70 {
        let x = seed.below(TILE);
        for (dx, up) in [(0, 1), (1, 1), (1, 2), (2, 1)].into_iter().take(1 + seed.below(4)) {
            px[(HILLS - up) * TILE + (x + dx) % TILE] = grass[up - 1];
        }
    }
    for _ in 0..90 {
        let (x, y, w) = (seed.below(TILE), 8 + seed.below(SOIL - 12), 2 + seed.below(3));
        for dx in 0..w {
            px[(HILLS + y) * TILE + (x + dx) % TILE] = blend(soil[0], Color32::WHITE, 0.09);
            px[(HILLS + y + 1) * TILE + (x + dx) % TILE] = blend(soil[3], Color32::BLACK, 0.25);
        }
    }
    egui::ColorImage::new([TILE, HILLS + SOIL], px)
}

/// La hora local, o la de `ARUSTY_HORA` (capturas).
fn hour() -> u32 {
    use chrono::Timelike;
    static FIXED: std::sync::LazyLock<Option<u32>> = std::sync::LazyLock::new(|| std::env::var("ARUSTY_HORA").ok()?.parse().ok());
    FIXED.unwrap_or_else(|| chrono::Local::now().hour())
}

/// La textura `name` del escenario para `key`: se genera la primera vez y cuando cambia la clave (franja del día o alto),
/// nunca en cada frame.
fn texture(ctx: &egui::Context, name: &'static str, key: (Time, usize), make: impl FnOnce() -> egui::ColorImage) -> egui::TextureHandle {
    let id = egui::Id::NULL.with(name);
    if let Some((k, tex)) = ctx.data(|d| d.get_temp::<((Time, usize), egui::TextureHandle)>(id))
        && k == key
    {
        return tex;
    }
    let options = egui::TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..egui::TextureOptions::NEAREST };
    let tex = ctx.load_texture(name, make(), options);
    ctx.data_mut(|d| d.insert_temp(id, (key, tex.clone())));
    tex
}

/// Textura del cielo para la ventana de `ctx`: su alto, en tramos de 256 píxeles, cubre la ventana.
pub fn sky_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let h = (((ctx.content_rect().height() / P) as usize / 256 + 1) * 256).min(ctx.input(|i| i.max_texture_side));
    let t = time_of(hour());
    texture(ctx, "cielo-pixel", (t, h), || sky_image(t, h))
}

/// Pinta el cielo en `rect`. La posición sale de la ventana, no de `rect`: la barra lateral y el chat enseñan el mismo.
pub fn paint_sky(ctx: &egui::Context, p: &egui::Painter, rect: Rect) {
    let tex = sky_texture(ctx);
    let (w, h) = (TILE as f32 * P, tex.resolution()[1] as f32 * P);
    let top = ctx.content_rect().bottom() - h;
    let uv = Rect::from_min_max(pos2(rect.left() / w, (rect.top() - top) / h), pos2(rect.right() / w, (rect.bottom() - top) / h));
    p.image(tex.id(), rect, uv, Color32::WHITE);
}

/// Las colinas y el suelo como una forma: la hierba empieza en `y` y la tierra llega hasta `bottom`.
pub fn ground(ctx: &egui::Context, x: egui::Rangef, y: f32, bottom: f32) -> egui::Shape {
    let t = time_of(hour());
    let tex = texture(ctx, "suelo-pixel", (t, 0), || ground_image(t));
    let (w, h) = (TILE as f32 * P, (HILLS + SOIL) as f32 * P);
    let top = y.round() - HILLS as f32 * P;
    let bottom = bottom.min(top + h);
    let uv = Rect::from_min_max(pos2(x.min / w, 0.0), pos2(x.max / w, (bottom - top) / h));
    egui::Shape::image(tex.id(), Rect::from_x_y_ranges(x, top..=bottom), uv, Color32::WHITE)
}

/// Chispas de fin de turno desde `from`: suben y caen durante la celebración (`age`, de 0 a 1) sin pasar de `high`.
pub fn sparks(c: &mut Canvas, from: Pos2, high: f32, age: f32) {
    let colors = [pix::AMBER, Color32::from_rgb(0xff, 0x9a, 0x5c), pix::USER_BORDER, pix::GOOD, Color32::WHITE];
    let mut seed = Seed(0x0bad_cafe);
    for k in 0..28 {
        let (vx, up, born, life) = (seed.below(150) as f32 - 75.0, 0.55 + seed.below(45) as f32 / 100.0, seed.below(30) as f32 / 100.0, 0.45 + seed.below(25) as f32 / 100.0);
        let u = (age - born) / life;
        if !(0.0..1.0).contains(&u) {
            continue;
        }
        let at = (from + vec2(vx * u, -high * up * 4.0 * u * (1.0 - u))) / P;
        let s = if u < 0.7 { P * 2.0 } else { P };
        c.rect(at.x.round() * P, at.y.round() * P, s, s, colors[k % colors.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMES: [Time; 5] = [Time::Small, Time::Dawn, Time::Day, Time::Dusk, Time::Night];

    fn contrast(a: Color32, b: Color32) -> f64 {
        crate::themes::contrast([a.r(), a.g(), a.b()], [b.r(), b.g(), b.b()])
    }

    #[test]
    fn cada_hora_su_franja() {
        assert_eq!([3, 7, 12, 18, 23].map(time_of), TIMES);
    }

    /// Los textos sin caja (cabeceras de la barra, notas, verbo del turno) se leen sobre todas las bandas, las colinas y la tierra.
    #[test]
    fn cielo_legible() {
        let t = crate::config::Theme::default();
        let c = crate::skins::chrome(crate::skins::Skin::Cosmic, &t, &crate::themes::palette(&t));
        for time in TIMES {
            let s = sky(time);
            let hills = [blend(s[4], s[0], 0.35), blend(s[3], pix::INK, 0.45), Color32::from_rgb(0x2c, 0x24, 0x44)];
            for bg in s.into_iter().chain(hills) {
                for fg in [c.weak, c.fg, c.band_fg, c.accent, c.wait] {
                    let fg = crate::viewer::rgb(fg);
                    assert!(contrast(fg, bg) >= 4.5, "{time:?}: {fg:?} sobre {bg:?}: {}", contrast(fg, bg));
                }
            }
        }
    }

    #[test]
    fn tinta_legible_sobre_los_rellenos() {
        for fill in [pix::GREEN, pix::RED, pix::BUTTON, pix::USER_BORDER, pix::TOOL_BG, pix::ACCENT, pix::AMBER] {
            assert!(contrast(ink(fill), fill) >= 4.5, "{fill:?}: {}", contrast(ink(fill), fill));
        }
    }

    /// Las filas de cada dibujo miden lo mismo: una de más o de menos lo descuadra.
    #[test]
    fn dibujos_rectangulares() {
        for s in [TERMINAL, LENS, PENCIL, HEAD, GLOBE, PLUG, GEAR, THOUGHT, CHECK, TICK, CROSS, BOLT, SHIELD, HEART, ARROW, PRESS, LOOP, PERSON, WEIGHT, PLAY, STOP, CLIPBOARD, BOOK, SAND[0], SAND[1], SAND[2], RIGHT, DOWN] {
            assert!(s.iter().all(|r| r.len() == s[0].len()), "{s:?}");
        }
    }

    #[test]
    fn el_escenario_se_genera_una_vez() {
        let ctx = egui::Context::default();
        assert_eq!(sky_texture(&ctx).id(), sky_texture(&ctx).id());
    }

    #[test]
    fn el_contexto_cambia_de_color() {
        assert_eq!([10_000, crate::chat_view::CONTEXT_WARN, 900_000].map(context_color), [pix::GOOD, pix::AMBER, pix::BAD]);
    }

    /// «Píxel» es la de la 0.4.1: una caja sin contorno, filos ni sombra.
    #[test]
    fn las_cajas_de_pixel_son_lisas() {
        use crate::skins::Skin;
        let paint = |skin| {
            pix::set_skin(skin);
            let mut c = Canvas::default();
            boxed(&mut c, Rect::from_min_size(pos2(10.0, 10.0), vec2(80.0, 40.0)), pix::TOOL_BG, pix::USER_BORDER, Level::High);
            let mut colors: Vec<_> = c.0.vertices.iter().map(|v| v.color.to_array()).collect();
            colors.sort();
            colors.dedup();
            (colors.len(), c.0.calc_bounds())
        };
        let (flat, volume) = (paint(Skin::Pixel), paint(Skin::PixelNew));
        assert_eq!(flat, (2, Rect::from_min_size(pos2(10.0, 10.0), vec2(80.0, 40.0))), "solo relleno y borde, dentro de su sitio");
        assert!(volume.0 > 2 && volume.1.width() > 80.0);
    }
}
