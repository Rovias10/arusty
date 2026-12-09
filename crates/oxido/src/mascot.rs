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

/// El muñeco de un nivel de esfuerzo, cada vez más fuerte: `low` pequeño; `medium` normal; `high` con cinta en la
/// cabeza; `xhigh` con brazos; `max` con brazos y un aura que se mueve (`t`). Esquina de arriba a la izquierda en `pos`.
pub fn paint_strong_sprite(p: &egui::Painter, pos: egui::Pos2, s: f32, effort: &str, t: f64) {
    let level = strength(effort);
    let s = s * (0.75 + 0.125 * level as f32);
    let c = |r, g, b| egui::Color32::from_rgb(r, g, b);
    let px = |x: f32, y: f32, w: f32, h: f32, col| p.rect_filled(egui::Rect::from_min_size(pos + egui::vec2(x * s, y * s), egui::vec2(w * s, h * s)), 0.0, col);
    if level >= 4 {
        // Aura: llamas alrededor que suben y bajan.
        let flick = |k: f32| ((t * 8.0 + k as f64).sin() * 0.5 + 0.5) as f32;
        for (k, x) in [0.0, 3.0, 6.0, 9.0, 12.0].into_iter().enumerate() {
            let h = 1.0 + flick(k as f32);
            px(x + 0.5, -h - 0.5, 1.0, h, c(0xff, 0xd3, 0x5c));
        }
        px(-2.5, 3.0 - flick(7.0), 1.0, 2.0, c(0xff, 0x9a, 0x55));
        px(15.5, 3.0 - flick(9.0), 1.0, 2.0, c(0xff, 0x9a, 0x55));
    }
    if level >= 3 {
        // Brazos flexionados: hombro, bíceps y puño a cada lado.
        for (x, dir) in [(-2.0, -1.0), (14.0, 1.0)] {
            px(x, 3.0, 2.0, 2.0, c(0xd9, 0x77, 0x57));
            px(x + if dir < 0.0 { 0.0 } else { 1.0 }, 1.0, 1.0, 2.0, c(0xd9, 0x77, 0x57));
            px(x + if dir < 0.0 { -1.0 } else { 1.0 }, 1.0, 2.0, 1.0, c(0xb4, 0x58, 0x3a));
        }
    }
    paint_sprite(p, pos, s, if level >= 4 { Pose::Thinking } else { Pose::Idle }, t);
    if level >= 2 {
        // Cinta roja en la frente, con las puntas al lado.
        px(2.0, 0.0, 10.0, 1.0, c(0xd9, 0x45, 0x5a));
        px(12.0, 0.0, 1.0, 1.0, c(0xd9, 0x45, 0x5a));
        px(13.0, 1.0, 1.0, 1.0, c(0xd9, 0x45, 0x5a));
    }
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
