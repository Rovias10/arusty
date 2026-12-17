//! Mascotas de las skins «Retro CRT» (un sol low poly) y «Píxel» (el muñeco de los bocetos). Se animan solo con un
//! turno en marcha, un permiso pendiente o un turno recién acabado; quietas no piden redibujar.

use std::time::{Duration, Instant};

/// Cuánto dura la celebración al acabar un turno.
pub const DONE_FOR: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pose {
    Idle,
    /// Turno en marcha: el sol gira, el muñeco mueve las patas.
    Thinking,
    /// Espera al usuario (permiso o pregunta): salta.
    Waiting,
    /// Acaba de terminar el turno: celebra durante `DONE_FOR`.
    Done,
}

pub fn pose(busy: bool, permission: bool, ended_at: Option<Instant>, now: Instant) -> Pose {
    if permission {
        Pose::Waiting
    } else if busy {
        Pose::Thinking
    } else if ended_at.is_some_and(|t| now.saturating_duration_since(t) < DONE_FOR) {
        Pose::Done
    } else {
        Pose::Idle
    }
}

/// El rótulo de la pose bajo el sol de «Retro CRT».
pub fn pose_label(pose: Pose) -> &'static str {
    match pose {
        Pose::Idle => "EN ESPERA",
        Pose::Thinking => "PENSANDO",
        Pose::Waiting => "ESPERANDO",
        Pose::Done => "HECHO",
    }
}

/// Repintado mientras la mascota se mueve (unos 30 por segundo).
pub const FRAME: Duration = Duration::from_millis(33);

/// Cada cuánto se redibuja una mascota en `pose`; `None`: quieta. Esperando un permiso, que puede durar horas, salta
/// a 2 por segundo, como el punto de la pestaña, y no a 30.
pub fn repaint_after(pose: Pose) -> Option<Duration> {
    match pose {
        Pose::Thinking | Pose::Done => Some(FRAME),
        Pose::Waiting => Some(Duration::from_millis(500)),
        Pose::Idle => None,
    }
}

/// Fuerza del muñeco de «Píxel» para un nivel de esfuerzo (`/effort`): 0 (`low`) a 4 (`max`). `auto` y uno
/// desconocido, como `medium`.
pub fn strength(effort: &str) -> u8 {
    match effort {
        "low" => 0,
        "high" => 2,
        "xhigh" => 3,
        "max" => 4,
        _ => 1,
    }
}


/// Modelo del muñeco: cada uno lleva su accesorio (`paint_character`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Haiku,
    Sonnet,
    Opus,
    Fable,
    Other,
}

pub fn family(model: &str) -> Family {
    let m = model.to_ascii_lowercase();
    [("haiku", Family::Haiku), ("sonnet", Family::Sonnet), ("opus", Family::Opus), ("fable", Family::Fable)]
        .into_iter()
        .find(|(k, _)| m.contains(k))
        .map_or(Family::Other, |(_, f)| f)
}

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

/// Todos los muñecos (modelo × esfuerzo) en una ventana, quietos y pensando. Solo para `ARUSTY_MUNECOS`.
pub fn gallery(ctx: &egui::Context) {
    egui::Area::new(egui::Id::unique("galeria-munecos")).fixed_pos(egui::pos2(20.0, 40.0)).order(egui::Order::Foreground).show(ctx, |ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(7.0 * 90.0, 5.0 * 80.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 0.0, egui::Color32::from_rgb(0x1d, 0x1b, 0x2e));
        for (row, model) in ["haiku", "sonnet", "opus", "fable", "default"].iter().enumerate() {
            for (col, effort) in ["", "low", "medium", "high", "xhigh", "max"].iter().enumerate() {
                let cell = egui::Rect::from_min_size(rect.min + egui::vec2(col as f32 * 90.0 + 8.0, row as f32 * 80.0 + 8.0), egui::vec2(80.0, 64.0));
                paint_character(ui.painter(), cell, model, effort, Pose::Idle, 0.0);
            }
            let cell = egui::Rect::from_min_size(rect.min + egui::vec2(6.0 * 90.0 + 8.0, row as f32 * 80.0 + 8.0), egui::vec2(80.0, 64.0));
            paint_character(ui.painter(), cell, model, "max", Pose::Thinking, 0.4);
        }
    });
}

/// El muñeco de la skin «Píxel» (14×9 píxeles de `s` puntos) con su esquina de arriba a la izquierda en `pos`. Piensa:
/// mueve las patas; espera: salta con un «!»; acaba: da saltos. `t`: segundos de egui.
pub fn paint_sprite(p: &egui::Painter, pos: egui::Pos2, s: f32, pose: Pose, t: f64) {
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

/// La mascota de la skin «Retro CRT»: un sol low poly de radio `r` centrado en `center`. Piensa: los rayos giran;
/// espera: bota; acaba: late.
pub fn paint_sun(p: &egui::Painter, center: egui::Pos2, r: f32, pose: Pose, t: f64) {
    let (spin, bounce, scale) = match pose {
        Pose::Thinking => (t as f32 * 1.5, 0.0, 1.0),
        Pose::Waiting => (0.0, (t * 6.0).sin().abs() as f32 * r * 0.15, 1.0),
        Pose::Done => (0.0, 0.0, 1.0 + 0.1 * (t * 10.0).sin() as f32),
        Pose::Idle => (0.0, 0.0, 1.0),
    };
    let k = r / 50.0 * scale;
    let c0 = center - egui::vec2(0.0, bounce);
    let at = |rad: f32, a: f32| c0 + egui::vec2(rad * k * a.cos(), rad * k * a.sin());
    let tri = |pts: [egui::Pos2; 3], col| p.add(egui::Shape::convex_polygon(pts.to_vec(), col, egui::Stroke::NONE));
    let c = |r, g, b| egui::Color32::from_rgb(r, g, b);
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4 - std::f32::consts::FRAC_PI_2 + spin;
        let (light, dark) = if i % 2 == 1 { (c(0xff, 0x9a, 0x55), c(0xd4, 0x62, 0x2a)) } else { (c(0xff, 0xab, 0x6e), c(0xc7, 0x52, 0x20)) };
        tri([at(12.0, a), at(17.0, a - 0.3), at(46.0, a)], light);
        tri([at(12.0, a), at(17.0, a + 0.3), at(46.0, a)], dark);
    }
    let body = [c(0xf0, 0x7a, 0x3a), c(0xe0, 0x6a, 0x2c), c(0xf5, 0x8a, 0x4c), c(0xcf, 0x5c, 0x22)];
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4 - std::f32::consts::FRAC_PI_2;
        tri([c0, at(19.0, a - std::f32::consts::FRAC_PI_8), at(19.0, a + std::f32::consts::FRAC_PI_8)], body[i % 4]);
    }
    for x in [-9.0, 4.0] {
        p.rect_filled(egui::Rect::from_min_size(c0 + egui::vec2(x * k, -6.0 * k), egui::vec2(5.0 * k, 7.0 * k)), 0.0, c(0x1a, 0x0f, 0x00));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_modelo_su_muneco() {
        assert_eq!(family("claude-opus-5-5"), Family::Opus);
        assert_eq!(family("opus"), Family::Opus);
        assert_eq!(family("claude-haiku-5-5"), Family::Haiku);
        assert_eq!(family("claude-sonnet-5-5"), Family::Sonnet);
        assert_eq!(family("claude-fable-5-2"), Family::Fable);
        assert_eq!(family("default"), Family::Other);
        assert_eq!(family(""), Family::Other);
    }

    #[test]
    fn mas_esfuerzo_pesa_mas_alto() {
        // La pesa va sobre la cabeza desde «high»: el dibujo sube; el sombrero de Fable también.
        assert!(top(Family::Opus, "max") < top(Family::Opus, "high"));
        assert!(top(Family::Opus, "high") < top(Family::Opus, "low"));
        assert!(top(Family::Fable, "low") < top(Family::Sonnet, "low"));
        assert!(top(Family::Fable, "high") < top(Family::Opus, "high"), "la barra pasa por encima del sombrero");
    }

    #[test]
    fn cada_esfuerzo_mas_fuerte() {
        let order: Vec<u8> = ["low", "medium", "high", "xhigh", "max"].iter().map(|e| strength(e)).collect();
        assert_eq!(order, [0, 1, 2, 3, 4]);
        assert_eq!(strength("auto"), 1, "auto como medio");
        assert_eq!(strength("raro"), 1);
    }

    #[test]
    fn esperar_un_permiso_no_redibuja_a_30_por_segundo() {
        assert_eq!(repaint_after(Pose::Thinking), Some(FRAME));
        assert_eq!(repaint_after(Pose::Done), Some(FRAME));
        assert_eq!(repaint_after(Pose::Waiting), Some(Duration::from_millis(500)), "un permiso puede esperar horas");
        assert_eq!(repaint_after(Pose::Idle), None);
    }

    #[test]
    fn rotulos_de_pose() {
        assert_eq!(pose_label(Pose::Idle), "EN ESPERA");
        assert_eq!(pose_label(Pose::Thinking), "PENSANDO");
        assert_eq!(pose_label(Pose::Waiting), "ESPERANDO");
        assert_eq!(pose_label(Pose::Done), "HECHO");
    }

    #[test]
    fn la_pose_sale_del_estado() {
        let t = Instant::now() + Duration::from_secs(10);
        assert_eq!(pose(true, false, None, t), Pose::Thinking);
        assert_eq!(pose(false, true, None, t), Pose::Waiting);
        assert_eq!(pose(true, true, None, t), Pose::Waiting, "un permiso pendiente manda");
        assert_eq!(pose(false, false, Some(t - Duration::from_secs(1)), t), Pose::Done);
        assert_eq!(pose(false, false, Some(t - Duration::from_secs(2)), t), Pose::Idle);
        assert_eq!(pose(false, false, None, t), Pose::Idle);
    }
}
