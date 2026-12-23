//! El muñeco de «Píxel», el de los bocetos, tal como lo pintaba la 0.4.1. «Píxel New» y «Cosmic» llevan el de `mascot.rs`.

use crate::mascot::{Family, Pose, family, strength};

/// Fila de arriba del sombrero de Fable (5 filas sobre la cabeza); sin sombrero, la cabeza (0).
fn hat(f: Family) -> f32 {
    if f == Family::Fable { -5.0 } else { 0.0 }
}

/// La barra sobre la cabeza (desde «high»): su fila, el ancho de cada disco y la mitad de su alto.
fn bar(f: Family, level: u8) -> Option<(f32, f32, f32)> {
    match level {
        2 => Some((hat(f) - 3.0, 2.0, 2.0)),
        3 => Some((hat(f) - 3.0, 2.0, 3.0)),
        4 => Some((hat(f) - 3.0, 3.0, 4.0)),
        _ => None,
    }
}

/// Fila más alta (en píxeles del muñeco; el cuerpo empieza en 0) que ocupa el dibujo.
fn top(f: Family, effort: &str) -> f32 {
    let accessory = match f {
        Family::Sonnet => -3.0,
        Family::Opus => -2.0,
        _ => 0.0,
    };
    let mut t = hat(f).min(accessory);
    if !effort.is_empty()
        && let Some((y, _, half)) = bar(f, strength(effort))
    {
        // «max» echa vapor por encima de los discos.
        t = t.min(y - half - if strength(effort) >= 4 { 3.0 } else { 0.0 });
    }
    t
}

/// Columnas que ocupa cualquier muñeco: de -6 (rayas de Haiku) a 19 (discos de «max»).
const LEFT: f32 = -6.0;
const WIDTH: f32 = 25.0;

/// El muñeco de «Píxel» de un modelo y un esfuerzo, encajado en `rect` (centrado, con los pies abajo).
/// Modelo: Haiku pequeño, con zapatillas y rayas de velocidad; Sonnet con gafas y pluma; Opus con pajarita y
/// batuta; Fable con sombrero de mago y libro. Esfuerzo (vacío: sin pesa): `low` mancuerna pequeña; `medium` una
/// más grande; `high` barra sobre la cabeza y una gota de sudor; `xhigh` discos mayores, colorado y temblando;
/// `max` la barra se dobla y echa vapor. Con `t = 0` no se mueve nada (para no redibujar).
pub fn paint_character(p: &egui::Painter, rect: egui::Rect, model: &str, effort: &str, pose: Pose, t: f64) {
    let f = family(model);
    let level = if effort.is_empty() { None } else { Some(strength(effort)) };
    let high = 10.0 - top(f, effort);
    let mut s = (rect.width() / WIDTH).min(rect.height() / high);
    if f == Family::Haiku {
        s *= 0.85;
    }
    let shake = if t != 0.0 && level >= Some(3) { (t * 40.0).sin() as f32 * 0.4 * s } else { 0.0 };
    let o = egui::pos2(rect.center().x - (LEFT + WIDTH / 2.0) * s + shake, rect.bottom() - 10.0 * s);
    let c = |r, g, b| egui::Color32::from_rgb(r, g, b);
    let (white, black, gray, dark, red, blue) =
        (c(0xf4, 0xf0, 0xe8), c(0x16, 0x13, 0x20), c(0x9a, 0x98, 0xb0), c(0x55, 0x53, 0x6e), c(0xd9, 0x45, 0x5a), c(0x6c, 0xc6, 0xff));
    let px = |x: f32, y: f32, w: f32, h: f32, col| p.rect_filled(egui::Rect::from_min_size(o + egui::vec2(x * s, y * s), egui::vec2(w * s, h * s)), 0.0, col);
    let wave = if t != 0.0 { (t * 6.0).sin() as f32 } else { 0.0 };

    paint_sprite(p, o, s, pose, t);
    match f {
        Family::Haiku => {
            for x in [1.0, 8.0] {
                px(x, 9.0, 4.0, 1.0, white);
                px(x + 3.0, 9.0, 1.0, 1.0, red);
            }
            for (y, x, w) in [(3.0, -6.0, 4.0), (5.0, -5.0, 3.0), (7.0, -6.0, 4.0)] {
                px(x - wave.abs(), y, w, 1.0, gray);
            }
        }
        Family::Sonnet => {
            for x in [3.0, 8.0] {
                px(x, 1.0, 3.0, 1.0, black);
                px(x, 3.0, 3.0, 1.0, black);
                px(x, 1.0, 1.0, 3.0, black);
                px(x + 2.0, 1.0, 1.0, 3.0, black);
            }
            px(6.0, 2.0, 2.0, 1.0, black);
            px(15.0, -3.0, 1.0, 1.0, white);
            px(14.0, -2.0, 2.0, 3.0, white);
            px(14.0, 1.0, 1.0, 3.0, dark);
        }
        Family::Opus => {
            px(5.0, 3.0, 1.0, 2.0, black);
            px(6.0, 3.5, 2.0, 1.0, red);
            px(8.0, 3.0, 1.0, 2.0, black);
            // Batuta: se mueve dirigiendo mientras Claude piensa.
            px(14.0, 3.0, 1.0, 1.0, c(0xd9, 0x77, 0x57));
            px(15.0 + wave * 0.5, -2.0, 1.0, 5.0, white);
        }
        Family::Fable => {
            let purple = c(0x7d, 0x5f, 0xff);
            for (y, x, w) in [(-1.0, 2.0, 10.0), (-2.0, 4.0, 6.0), (-3.0, 5.0, 4.0), (-4.0, 6.0, 2.0), (-5.0, 7.0, 1.0)] {
                px(x, y, w, 1.0, purple);
            }
            px(6.0, -3.0, 1.0, 1.0, c(0xff, 0xd3, 0x5c));
            px(14.0, 3.0, 3.0, 4.0, c(0x8a, 0x5a, 0x2b));
            px(15.0, 4.0, 1.0, 2.0, white);
        }
        Family::Other => {}
    }
    match level.map(|l| (l, bar(f, l))) {
        // Mancuerna en las manos, a la altura de la cadera.
        Some((0, _)) => {
            let bar = c(0xd8, 0xd6, 0xe8);
            px(3.0, 5.0, 8.0, 1.0, bar);
            px(2.0, 4.0, 2.0, 3.0, black);
            px(10.0, 4.0, 2.0, 3.0, black);
        }
        Some((1, _)) => {
            let bar = c(0xd8, 0xd6, 0xe8);
            px(1.0, 5.0, 12.0, 1.0, bar);
            px(-1.0, 3.0, 3.0, 5.0, dark);
            px(12.0, 3.0, 3.0, 5.0, dark);
            px(-1.0, 3.0, 3.0, 1.0, gray);
            px(12.0, 3.0, 3.0, 1.0, gray);
        }
        Some((l, Some((by, dw, half)))) => {
            // Brazos arriba, de los hombros a la barra.
            px(0.0, by + 1.0, 1.0, 2.0 - by, c(0xd9, 0x77, 0x57));
            px(13.0, by + 1.0, 1.0, 2.0 - by, c(0xd9, 0x77, 0x57));
            // En «max» la barra se dobla: las puntas caen una fila.
            let sag = if l >= 4 { 1.0 } else { 0.0 };
            px(2.0, by, 10.0, 1.0, gray);
            px(-2.0, by + sag, 4.0, 1.0, gray);
            px(12.0, by + sag, 4.0, 1.0, gray);
            let cy = by + sag;
            for x in [-2.0 - dw, 16.0] {
                px(x, cy - half, dw, 2.0 * half + 1.0, dark);
                px(x, cy - half, dw, 1.0, gray);
            }
            px(-2.0, 1.0, 1.0, 2.0, blue);
            if l >= 3 {
                px(-3.0, 4.0, 1.0, 1.0, blue);
                px(2.0, 4.0, 2.0, 1.0, red);
                px(10.0, 4.0, 2.0, 1.0, red);
            }
            if l >= 4 {
                let up = wave.abs();
                for x in [-2.0 - dw, 16.0] {
                    px(x + 0.5, cy - half - 2.0 - up, 1.0, 1.0, gray);
                    px(x + 1.5, cy - half - 3.0 - up, 1.0, 1.0, gray);
                }
            }
        }
        _ => {}
    }
}

/// El muñeco de la skin «Píxel» (14×9 píxeles de `s` puntos) con su esquina de arriba a la izquierda en `pos`. Piensa:
/// mueve las patas; espera: salta con un «!»; acaba: da saltos. `t`: segundos de egui.
fn paint_sprite(p: &egui::Painter, pos: egui::Pos2, s: f32, pose: Pose, t: f64) {
    const ROWS: [&str; 7] = ["..hooooooooo..", "..oooooooooo..", "..oooooooooo..", "oooooooooooooo", "oooooooooooooo", "..dddddddddd..", "..dddddddddd.."];
    let c = |r, g, b| egui::Color32::from_rgb(r, g, b);
    let jump = match pose {
        Pose::Waiting | Pose::Done => (t * 8.0).sin().abs() as f32 * 2.0 * s,
        _ => 0.0,
    };
    let at = pos - egui::vec2(0.0, jump);
    let px = |x: f32, y: f32, w: f32, h: f32, col| p.rect_filled(egui::Rect::from_min_size(at + egui::vec2(x * s, y * s), egui::vec2(w * s, h * s)), 0.0, col);
    // Cada tramo seguido del mismo color, un rectángulo: a escala pequeña egui casi no pinta los de 1×1 px.
    for (y, row) in ROWS.iter().enumerate() {
        let row = row.as_bytes();
        let mut x = 0;
        while x < row.len() {
            let run = row[x..].iter().take_while(|&&b| b == row[x]).count();
            let col = match row[x] {
                b'o' => Some(c(0xd9, 0x77, 0x57)),
                b'd' => Some(c(0xb4, 0x58, 0x3a)),
                b'h' => Some(c(0xf2, 0xa3, 0x82)),
                _ => None,
            };
            if let Some(col) = col {
                px(x as f32, y as f32, run as f32, 1.0, col);
            }
            x += run;
        }
    }
    px(4.0, 2.0, 1.0, 1.0, c(0x16, 0x13, 0x20));
    px(9.0, 2.0, 1.0, 1.0, c(0x16, 0x13, 0x20));
    let step = pose == Pose::Thinking && (t * 6.0) as i64 % 2 == 1;
    for x in if step { [3.0, 5.0, 8.0, 10.0] } else { [2.0, 4.0, 9.0, 11.0] } {
        px(x, 7.0, 1.0, 2.0, c(0xb4, 0x58, 0x3a));
    }
    if pose == Pose::Waiting {
        crate::pixel_font::paint(p, at + egui::vec2(14.5 * s, -3.0 * s), "!", s * 0.7, c(0xff, 0xd3, 0x5c));
    }
}
