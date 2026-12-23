//! Mascotas de las skins «Retro CRT» (un sol low poly) y «Píxel» (el muñeco de los bocetos). Se animan solo con un
//! turno en marcha, un permiso pendiente o un turno recién acabado; quietas no piden redibujar.

use std::time::{Duration, Instant};

use crate::pixel_art::Canvas;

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

/// Primera columna y ancho del muñeco de `f`: el cuerpo (columnas 0 a 13) y su accesorio o, con pesa, de las rayas de Haiku
/// (-6) a los discos de «max» (19).
fn span(f: Family, effort: &str) -> (f32, f32) {
    match f {
        _ if !effort.is_empty() => (-6.0, 25.0),
        Family::Haiku => (-6.0, 20.0),
        Family::Other => (0.0, 14.0),
        _ => (0.0, 17.0),
    }
}

const fn hex(v: u32) -> egui::Color32 {
    egui::Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

const BODY: egui::Color32 = hex(0xd97757);
const BODY_DARK: egui::Color32 = hex(0xb4583a);
const BODY_LIGHT: egui::Color32 = hex(0xf2a382);
const WHITE: egui::Color32 = hex(0xf4f0e8);
const BLACK: egui::Color32 = hex(0x161320);
const GRAY: egui::Color32 = hex(0x9a98b0);
const DARK: egui::Color32 = hex(0x55536e);
const RED: egui::Color32 = hex(0xd9455a);
const BLUE: egui::Color32 = hex(0x6cc6ff);
const STEEL: egui::Color32 = hex(0xd8d6e8);
/// Pajarita de Opus: en rojo, sobre el naranja, parecía una boca.
const BOW: egui::Color32 = hex(0x3b4fd8);
const BOW_KNOT: egui::Color32 = hex(0x20297c);
const PURPLE: egui::Color32 = hex(0x7d5fff);
const GOLD: egui::Color32 = hex(0xffd35c);

/// Un lienzo con el origen y la escala del muñeco. `flip` lo refleja: mira hacia la izquierda.
struct Pen<'a> {
    c: &'a mut Canvas,
    o: egui::Pos2,
    s: f32,
    flip: bool,
}

impl Pen<'_> {
    fn px(&mut self, x: f32, y: f32, w: f32, h: f32, color: egui::Color32) {
        // El cuerpo ocupa las columnas 0 a 13: ese es el eje del reflejo.
        let x = if self.flip { 14.0 - x - w } else { x };
        self.c.rect(self.o.x + x * self.s, self.o.y + y * self.s, w * self.s, h * self.s, color);
    }
}

/// El muñeco de «Píxel» de un modelo y un esfuerzo, encajado en `rect` (centrado, con los pies abajo).
/// Modelo: Haiku pequeño, con zapatillas y rayas de velocidad; Sonnet con gafas y pluma; Opus con pajarita y
/// batuta; Fable con sombrero de mago y libro. Esfuerzo (vacío: sin pesa): `low` mancuerna pequeña; `medium` una
/// más grande; `high` barra sobre la cabeza y una gota de sudor; `xhigh` discos mayores, colorado y temblando;
/// `max` la barra se dobla y echa vapor. Con `t = 0` no se mueve nada (para no redibujar).
pub fn paint_character(p: &egui::Painter, rect: egui::Rect, model: &str, effort: &str, pose: Pose, t: f64) {
    if crate::conversation_view::pix::flat() {
        return crate::mascot_flat::paint_character(p, rect, model, effort, pose, t);
    }
    // Píxeles de un número entero de puntos: con 1,5 unas columnas saldrían más anchas que otras.
    let f = family(model);
    let (left, width) = span(f, effort);
    let s = (rect.width() / width).min(rect.height() / (10.0 - top(f, effort))).floor().max(1.0);
    let feet = egui::pos2(rect.center().x - (left + width / 2.0 - 7.0) * s, rect.bottom());
    let mut c = Canvas::default();
    character(&mut c, feet.round(), s, false, (model, effort), pose, t);
    c.paint(p);
}

/// Alto en puntos del muñeco con píxeles de `s`, con su pesa y sus accesorios.
pub fn height(model: &str, effort: &str, s: f32) -> f32 {
    (10.0 - top(family(model), effort)) * s
}

/// El muñeco con los pies en `feet` (el centro del cuerpo).
pub fn character(c: &mut Canvas, feet: egui::Pos2, s: f32, flip: bool, (model, effort): (&str, &str), pose: Pose, t: f64) {
    let f = family(model);
    let level = if effort.is_empty() { None } else { Some(strength(effort)) };
    // «xhigh» y «max» tiemblan un píxel de la pantalla.
    let shake = if t != 0.0 && level >= Some(3) { ((t * 40.0).sin() as f32).round() } else { 0.0 };
    let jump = match pose {
        Pose::Waiting | Pose::Done if t != 0.0 => ((t * 8.0).sin().abs() as f32 * 2.0).round() * s,
        _ => 0.0,
    };
    let o = egui::pos2(feet.x - 7.0 * s + shake, feet.y - 9.0 * s - jump);
    let wave = if t != 0.0 { ((t * 6.0).sin() as f32).round() } else { 0.0 };
    let mut pen = Pen { c, o, s, flip };
    body(&mut pen, pose == Pose::Thinking && (t * 6.0) as i64 % 2 == 1);
    let mut px = |x, y, w, h, color| pen.px(x, y, w, h, color);
    match f {
        Family::Haiku => {
            for x in [1.0, 8.0] {
                px(x, 9.0, 4.0, 1.0, WHITE);
                px(x + 3.0, 9.0, 1.0, 1.0, RED);
            }
            for (y, x, w) in [(3.0, -6.0, 4.0), (5.0, -5.0, 3.0), (7.0, -6.0, 4.0)] {
                px(x - wave.abs(), y, w, 1.0, GRAY);
            }
        }
        Family::Sonnet => {
            for x in [3.0, 8.0] {
                px(x, 1.0, 3.0, 1.0, BLACK);
                px(x, 3.0, 3.0, 1.0, BLACK);
                px(x, 1.0, 1.0, 3.0, BLACK);
                px(x + 2.0, 1.0, 1.0, 3.0, BLACK);
            }
            px(6.0, 2.0, 2.0, 1.0, BLACK);
            px(15.0, -3.0, 1.0, 1.0, WHITE);
            px(14.0, -2.0, 2.0, 3.0, WHITE);
            px(14.0, 1.0, 1.0, 3.0, DARK);
        }
        Family::Opus => {
            px(5.0, 4.0, 1.0, 2.0, BOW);
            px(6.0, 4.0, 2.0, 1.0, BOW_KNOT);
            px(8.0, 4.0, 1.0, 2.0, BOW);
            // Batuta: se mueve dirigiendo mientras Claude piensa.
            px(14.0, 3.0, 1.0, 1.0, BODY);
            px(15.0 + wave.max(0.0), -2.0, 1.0, 5.0, WHITE);
        }
        Family::Fable => {
            for (y, x, w) in [(-1.0, 2.0, 10.0), (-2.0, 4.0, 6.0), (-3.0, 5.0, 4.0), (-4.0, 6.0, 2.0), (-5.0, 7.0, 1.0)] {
                px(x, y, w, 1.0, PURPLE);
            }
            px(6.0, -3.0, 1.0, 1.0, GOLD);
            px(14.0, 3.0, 3.0, 4.0, hex(0x8a5a2b));
            px(15.0, 4.0, 1.0, 2.0, WHITE);
        }
        Family::Other => {}
    }
    match level.map(|l| (l, bar(f, l))) {
        // Mancuerna en las manos, a la altura de la cadera.
        Some((0, _)) => {
            px(3.0, 5.0, 8.0, 1.0, STEEL);
            px(2.0, 4.0, 2.0, 3.0, BLACK);
            px(10.0, 4.0, 2.0, 3.0, BLACK);
        }
        Some((1, _)) => {
            px(1.0, 5.0, 12.0, 1.0, STEEL);
            px(-1.0, 3.0, 3.0, 5.0, DARK);
            px(12.0, 3.0, 3.0, 5.0, DARK);
            px(-1.0, 3.0, 3.0, 1.0, GRAY);
            px(12.0, 3.0, 3.0, 1.0, GRAY);
        }
        Some((l, Some((by, dw, half)))) => {
            // Brazos arriba, de los hombros a la barra.
            px(0.0, by + 1.0, 1.0, 2.0 - by, BODY);
            px(13.0, by + 1.0, 1.0, 2.0 - by, BODY);
            // En «max» la barra se dobla: las puntas caen una fila.
            let sag = if l >= 4 { 1.0 } else { 0.0 };
            px(2.0, by, 10.0, 1.0, STEEL);
            px(-2.0, by + sag, 4.0, 1.0, STEEL);
            px(12.0, by + sag, 4.0, 1.0, STEEL);
            let cy = by + sag;
            for x in [-2.0 - dw, 16.0] {
                px(x, cy - half, dw, 2.0 * half + 1.0, DARK);
                px(x, cy - half, dw, 1.0, GRAY);
            }
            px(-2.0, 1.0, 1.0, 2.0, BLUE);
            if l >= 3 {
                px(-3.0, 4.0, 1.0, 1.0, BLUE);
                px(2.0, 4.0, 2.0, 1.0, RED);
                px(10.0, 4.0, 2.0, 1.0, RED);
            }
            if l >= 4 {
                let up = wave.abs();
                for x in [-2.0 - dw, 16.0] {
                    px(x + 1.0, cy - half - 2.0 - up, 1.0, 1.0, GRAY);
                    px(x + 2.0, cy - half - 3.0 - up, 1.0, 1.0, GRAY);
                }
            }
        }
        _ => {}
    }
    if pose == Pose::Waiting {
        exclamation(c, o + egui::vec2(16.0 * s, -4.0 * s), s);
    }
}

/// «!» ámbar con borde oscuro (3×7 píxeles más el borde).
fn exclamation(c: &mut Canvas, at: egui::Pos2, s: f32) {
    c.rect(at.x - s, at.y - s, s * 4.0, s * 9.0, BLACK);
    c.rect(at.x, at.y, s * 2.0, s * 4.0, GOLD);
    c.rect(at.x, at.y + s * 5.0, s * 2.0, s * 2.0, GOLD);
}

/// El cuerpo: 14×9 píxeles. `step`: el paso en que las patas van juntas.
fn body(pen: &mut Pen, step: bool) {
    pen.px(2.0, 0.0, 10.0, 7.0, BODY);
    pen.px(0.0, 3.0, 14.0, 2.0, BODY);
    pen.px(2.0, 0.0, 10.0, 1.0, BODY_LIGHT);
    pen.px(2.0, 1.0, 1.0, 2.0, BODY_LIGHT);
    pen.px(2.0, 5.0, 10.0, 2.0, BODY_DARK);
    pen.px(4.0, 2.0, 1.0, 1.0, BLACK);
    pen.px(9.0, 2.0, 1.0, 1.0, BLACK);
    for x in if step { [3.0, 5.0, 8.0, 10.0] } else { [2.0, 4.0, 9.0, 11.0] } {
        pen.px(x, 7.0, 1.0, 2.0, BODY_DARK);
    }
}

/// El muñeco sin nada que hacer, sentado con la pesa al lado o, con `asleep`, tumbado y con «z». No se mueve.
pub fn resting(c: &mut Canvas, feet: egui::Pos2, s: f32, (model, effort): (&str, &str), asleep: bool) {
    let f = family(model);
    let down = if asleep { 4.0 } else { 2.0 };
    let mut pen = Pen { c, o: egui::pos2(feet.x - 7.0 * s, feet.y - (9.0 - down) * s), s, flip: false };
    let mut px = |x, y, w, h, color| pen.px(x, y, w, h, color);
    let rows = 7.0 - (down - 2.0);
    px(2.0, 0.0, 10.0, rows, BODY);
    px(2.0, 0.0, 10.0, 1.0, BODY_LIGHT);
    px(2.0, rows - 2.0, 10.0, 2.0, BODY_DARK);
    px(0.0, rows - 2.0, 2.0, 2.0, BODY);
    px(12.0, rows - 2.0, 2.0, 2.0, BODY);
    if asleep {
        px(4.0, 2.0, 2.0, 1.0, BLACK);
        px(8.0, 2.0, 2.0, 1.0, BLACK);
    } else {
        // Sentado: las patas por delante.
        for x in [3.0, 5.0, 8.0, 10.0] {
            px(x, rows - 1.0, 1.0, 1.0, BODY_LIGHT);
        }
        px(4.0, 2.0, 1.0, 1.0, BLACK);
        px(9.0, 2.0, 1.0, 1.0, BLACK);
    }
    match f {
        Family::Sonnet if !asleep => {
            for x in [3.0, 8.0] {
                px(x, 1.0, 3.0, 1.0, BLACK);
                px(x, 3.0, 3.0, 1.0, BLACK);
                px(x, 2.0, 1.0, 1.0, BLACK);
                px(x + 2.0, 2.0, 1.0, 1.0, BLACK);
            }
            px(6.0, 2.0, 2.0, 1.0, BLACK);
        }
        Family::Opus if !asleep => {
            px(5.0, 4.0, 1.0, 1.0, BOW);
            px(6.0, 4.0, 2.0, 1.0, BOW_KNOT);
            px(8.0, 4.0, 1.0, 1.0, BOW);
        }
        Family::Fable => {
            for (y, x, w) in [(-1.0, 2.0, 10.0), (-2.0, 4.0, 6.0), (-3.0, 5.0, 4.0), (-4.0, 6.0, 2.0), (-5.0, 7.0, 1.0)] {
                px(x, y, w, 1.0, PURPLE);
            }
            px(6.0, -3.0, 1.0, 1.0, GOLD);
        }
        _ => {}
    }
    // La pesa en el suelo, tan grande como el esfuerzo.
    if !effort.is_empty() {
        let half = 2.0 + (strength(effort) as f32 / 2.0).floor();
        let base = 9.0 - down;
        px(18.0, base - half - 1.0, 7.0, 1.0, STEEL);
        for x in [17.0, 24.0] {
            px(x, base - half * 2.0 - 1.0, 2.0, half * 2.0 + 1.0, DARK);
            px(x, base - half * 2.0 - 1.0, 2.0, 1.0, GRAY);
        }
    }
    if asleep {
        zeds(c, egui::pos2(feet.x + 6.0 * s, feet.y - 9.0 * s), s, hex(0xb4a6ff));
    }
}

/// Una «z» pequeña y otra mayor más arriba.
fn zeds(c: &mut Canvas, at: egui::Pos2, s: f32, color: egui::Color32) {
    c.sprite(at, s, &["###", ".#.", "###"], |b| (b == b'#').then_some(color));
    c.sprite(at + egui::vec2(4.0 * s, -5.0 * s), s, &["####", "..#.", ".#..", "####"], |b| (b == b'#').then_some(color));
}

/// Lo que hace el muñeco en miniatura de una fila de la barra lateral.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mini {
    /// Corre: anda (`step` cambia dos veces por segundo).
    Walks { step: bool },
    /// Pide permiso o falló: «!».
    Asks,
    /// Tu turno: quieto con un punto verde.
    Ready,
    /// Cerrada: duerme, en gris.
    Sleeps,
    /// Sin datos.
    Still,
}

/// Tamaño de `mini` en puntos, con el hueco de su marca a la derecha y arriba.
pub const MINI: egui::Vec2 = egui::vec2(26.0, 22.0);

/// El muñeco en miniatura (10×8 píxeles de 2 puntos) con su esquina de arriba a la izquierda en `at`, del color del agente.
pub fn mini(c: &mut Canvas, at: egui::Pos2, color: egui::Color32, what: Mini) {
    use crate::pixel_art::{P, blend};
    let (at, asleep) = (at.round(), what == Mini::Sleeps);
    let color = if asleep { blend(color, GRAY, 0.75) } else { color };
    let color = if asleep { blend(color, BLACK, 0.35) } else { color };
    let (light, dark) = (blend(color, WHITE, 0.4), blend(color, BLACK, 0.35));
    let legs: &[&str] = match what {
        Mini::Walks { step: true } => &["..d.dd.d..", "..d.dd.d.."],
        Mini::Sleeps => &["..........", ".........."],
        _ => &[".d.d..d.d.", ".d.d..d.d."],
    };
    let feet = at + egui::vec2(0.0, 6.0 + if asleep { P * 2.0 } else { 0.0 });
    let eyes = if asleep { ".hoooooooo." } else { ".oxooooxo." };
    let eyes = if asleep { &eyes[..10] } else { eyes };
    let rows = [".hhhhhhhh.", eyes, if asleep { ".xxooooxx." } else { ".oooooooo." }, "oooooooooo", "oddddddddo", ".dddddddd."];
    let rows = if asleep { rows } else { [rows[0], rows[1], rows[2], rows[3], "oooooooooo", ".dddddddd."] };
    let paint = |b| match b {
        b'h' => Some(light),
        b'o' => Some(color),
        b'd' => Some(dark),
        b'x' => Some(BLACK),
        _ => None,
    };
    c.sprite(feet, P, &rows, paint);
    c.sprite(feet + egui::vec2(0.0, 6.0 * P), P, legs, paint);
    match what {
        Mini::Asks => {
            c.rect(at.x + 18.0, at.y - 2.0, 8.0, 16.0, BLACK);
            c.rect(at.x + 20.0, at.y, 4.0, 6.0, GOLD);
            c.rect(at.x + 20.0, at.y + 8.0, 4.0, 4.0, GOLD);
        }
        Mini::Ready => {
            c.rect(at.x + 16.0, at.y + 2.0, 8.0, 8.0, BLACK);
            c.rect(at.x + 18.0, at.y + 4.0, 4.0, 4.0, crate::conversation_view::pix::GOOD);
        }
        Mini::Sleeps => c.sprite(at + egui::vec2(17.0, 0.0), P, &["####", "..#.", ".#..", "####"], |b| (b == b'#').then_some(hex(0xb4a6ff))),
        Mini::Walks { .. } | Mini::Still => {}
    }
}

/// La cabeza del muñeco (9×9 píxeles de 2 puntos) con el accesorio de `model`, para la pastilla del modelo.
pub fn head(c: &mut Canvas, center: egui::Pos2, model: &str) {
    use crate::pixel_art::{HEAD, P, icon, sprite_size};
    icon(c, center, HEAD, BODY);
    let at = (center - sprite_size(HEAD) / 2.0).round();
    let mut px = |x: f32, y: f32, w: f32, color| c.rect(at.x + x * P, at.y + y * P, w * P, P, color);
    match family(model) {
        Family::Haiku => px(1.0, 2.0, 7.0, RED),
        Family::Sonnet => {
            px(1.0, 3.0, 3.0, BLACK);
            px(5.0, 3.0, 3.0, BLACK);
        }
        Family::Opus => {
            px(3.0, 6.0, 1.0, BOW);
            px(4.0, 6.0, 1.0, BOW_KNOT);
            px(5.0, 6.0, 1.0, BOW);
        }
        Family::Fable => {
            px(3.0, 0.0, 3.0, PURPLE);
            px(0.0, 1.0, 9.0, PURPLE);
        }
        Family::Other => {}
    }
}

/// Lado del dibujo de `portrait`, en puntos (18 píxeles de 2).
pub const PORTRAIT: f32 = 36.0;

/// Retrato del muñeco para la columna de las respuestas: la cara de cerca con el accesorio del modelo y, abajo, cinco
/// rayas con el esfuerzo. Con `t` distinto de 0 (Claude escribe) mueve la boca y parpadea.
pub fn portrait(c: &mut Canvas, at: egui::Pos2, (model, effort): (&str, &str), t: f64) {
    use crate::pixel_art::P;
    const FACE: [&str; 14] = [
        "...hhhhhhhhhhhh...",
        "..hhoooooooooood..",
        "..hooooooooooood..",
        "..hoowxoooowxood..",
        "..hooxxooooxxood..",
        "..hooxxooooxxood..",
        "..hooooooooooood..",
        "hhooooooooooooooho",
        "hooooooooooooooood",
        "ddoooooooooooooodd",
        "..oooooooooooodd..",
        "..oooooooooooodd..",
        "..dddddddddddddd..",
        "...ddd......ddd...",
    ];
    let at = at.round();
    let glow = [hex(0x3d3470), hex(0x342c62), hex(0x2c2553)];
    for (k, color) in glow.into_iter().enumerate() {
        c.rect(at.x, at.y + k as f32 * 12.0, PORTRAIT, 12.0, color);
    }
    // El paso entre bandas, tramado.
    for (k, color) in [(1, glow[0]), (2, glow[1])] {
        for x in 0..9 {
            c.rect(at.x + x as f32 * 4.0, at.y + k as f32 * 12.0, P, P, color);
        }
    }
    let blink = t != 0.0 && t % 3.1 < 0.14;
    let face = at + egui::vec2(0.0, 2.0 * P);
    c.sprite(face, P, &FACE, |b| match b {
        b'h' => Some(BODY_LIGHT),
        b'o' => Some(BODY),
        b'd' => Some(BODY_DARK),
        b'x' => Some(if blink { BODY } else { BLACK }),
        b'w' => Some(if blink { BODY } else { WHITE }),
        _ => None,
    });
    let mut px = |x: f32, y: f32, w: f32, h: f32, color| c.rect(at.x + x * P, at.y + y * P, w * P, h * P, color);
    if blink {
        px(5.0, 7.0, 2.0, 1.0, BLACK);
        px(11.0, 7.0, 2.0, 1.0, BLACK);
    }
    // La boca, solo cuando habla.
    if t != 0.0 && (t * 7.0) as i64 % 2 == 0 {
        px(8.0, 9.0, 2.0, 1.0, BLACK);
    }
    match family(model) {
        Family::Haiku => {
            px(2.0, 3.0, 14.0, 1.0, RED);
            px(16.0, 3.0, 2.0, 1.0, RED);
            px(16.0, 4.0, 1.0, 2.0, RED);
        }
        Family::Sonnet => {
            for x in [4.0, 10.0] {
                px(x, 4.0, 4.0, 1.0, BLACK);
                px(x, 8.0, 4.0, 1.0, BLACK);
                px(x, 5.0, 1.0, 3.0, BLACK);
                px(x + 3.0, 5.0, 1.0, 3.0, BLACK);
            }
            px(8.0, 6.0, 2.0, 1.0, BLACK);
        }
        Family::Opus => {
            // Pajarita: dos lazos que se abren hacia fuera y el nudo.
            for (y, half) in [(11.0, 2.0), (12.0, 3.0), (13.0, 3.0), (14.0, 2.0)] {
                px(4.0, y, half, 1.0, BOW);
                px(14.0 - half, y, half, 1.0, BOW);
            }
            px(7.0, 12.0, 4.0, 2.0, BOW_KNOT);
        }
        Family::Fable => {
            for (y, x, w) in [(0.0, 7.0, 4.0), (1.0, 5.0, 8.0), (2.0, 1.0, 16.0)] {
                px(x, y, w, 1.0, PURPLE);
            }
            px(8.0, 1.0, 2.0, 1.0, GOLD);
        }
        Family::Other => {}
    }
    if !effort.is_empty() {
        let level = strength(effort);
        if level >= 2 {
            px(16.0, 4.0, 1.0, 1.0, BLUE);
            px(16.0, 5.0, 1.0, 1.0, BLUE);
        }
        if level >= 3 {
            px(3.0, 8.0, 2.0, 1.0, RED);
            px(13.0, 8.0, 2.0, 1.0, RED);
        }
        px(0.0, 15.0, 18.0, 3.0, BLACK);
        for k in 0..5u8 {
            let color = if k > level { DARK } else if level >= 3 { hex(0xff7b5c) } else { GOLD };
            px(2.0 + k as f32 * 3.0, 16.0, 2.0, 1.0, color);
        }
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
        // Debajo: retratos, sentado, dormido y las miniaturas de la barra.
        let mut c = Canvas::default();
        for (k, (model, effort)) in [("haiku", "low"), ("sonnet", "medium"), ("opus", "high"), ("fable", "xhigh"), ("default", "max")].into_iter().enumerate() {
            let at = rect.left_bottom() + egui::vec2(10.0 + 50.0 * k as f32, 10.0);
            portrait(&mut c, at, (model, effort), 0.0);
            resting(&mut c, at + egui::vec2(20.0 + 40.0 * k as f32, 100.0), 2.0, (model, effort), k % 2 == 1);
        }
        for (k, what) in [Mini::Walks { step: true }, Mini::Walks { step: false }, Mini::Asks, Mini::Ready, Mini::Sleeps, Mini::Still].into_iter().enumerate() {
            mini(&mut c, rect.left_bottom() + egui::vec2(290.0 + 40.0 * k as f32, 14.0), BODY, what);
        }
        ui.painter().rect_filled(egui::Rect::from_min_size(rect.left_bottom(), egui::vec2(rect.width(), 120.0)), 0.0, hex(0x1d1b2e));
        c.paint(ui.painter());
    });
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

/// Lo que dice la cara del muñeco al lado de una respuesta. Sale de la forma del mensaje (`mood`), sin preguntar a nadie, y no se
/// mueve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Plain,
    /// Lleva un dibujo, una tabla o varios apartados.
    Explains,
    /// Acaba con una pregunta.
    Doubts,
    /// Empieza con un fallo o lleva un aviso.
    Warns,
    /// Cuenta que las pruebas pasan.
    Cheers,
}

/// La cara para la respuesta `text`. Lo que pide atención manda: un aviso, después una pregunta y después lo demás.
pub fn mood(text: &str) -> Mood {
    // Lo de dentro de un bloque de código no lo dice Claude: un `// ¿por qué?` no es una duda.
    let (mut code, mut drawn) = (false, false);
    let mut said: Vec<&str> = vec![];
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(lang) = line.strip_prefix("```") {
            code = !code;
            drawn |= code && crate::figure::kind(lang).is_some();
        } else if !code {
            said.push(line);
        }
    }
    let lower: Vec<String> = said.iter().map(|l| l.to_lowercase()).collect();
    let warned = lower.iter().any(|l| ["> [!warning]", "> [!caution]", "> [!aviso]", "> [!peligro]"].iter().any(|w| l.starts_with(w)));
    let failed = lower.first().is_some_and(|l| {
        let l = l.trim_start_matches(['*', '#', ' ', '¡']);
        ["error", "ojo", "cuidado", "atención", "no he podido", "no se ha podido", "no puedo", "ha fallado", "han fallado", "falla ", "fallan "].iter().any(|w| l.starts_with(w))
    });
    if warned || failed {
        return Mood::Warns;
    }
    if said.last().is_some_and(|l| l.trim_end_matches(['*', '_', ')', '"', '»', ' ']).ends_with('?')) {
        return Mood::Doubts;
    }
    let green = |s: &str| {
        let tests = ["test", "prueba", "clippy", "suite"].iter().any(|w| s.contains(w));
        let good = ["en verde", "pasan", " pasa ", "passed", "result: ok"].iter().any(|w| s.contains(w));
        let words = || s.split(|c: char| !c.is_alphanumeric());
        let but = words().any(|w| matches!(w, "no" | "si" | "cuando" | "hasta" | "sin" | "falta" | "rojo") || w.starts_with("fall")) || s.contains("failed") && !s.contains(" 0 failed");
        tests && good && !but
    };
    if lower.iter().flat_map(|l| l.split(". ")).any(green) {
        return Mood::Cheers;
    }
    let table = said.iter().any(|l| l.starts_with('|') && l.contains("--"));
    if drawn || table || said.iter().filter(|l| l.starts_with('#')).count() > 1 { Mood::Explains } else { Mood::Plain }
}

/// La marca de `mood` sobre un muñeco ya pintado: el signo encima de `head` (el centro de su cabeza por arriba) y los ojos en `eyes`
/// (la esquina de cada uno), con píxeles de `s`.
fn mood_marks(c: &mut Canvas, mood: Mood, head: egui::Pos2, eyes: [egui::Pos2; 2], s: f32) {
    const ASKS: &[&str] = &[".kkkk.", "k####k", "k#kk#k", ".kk##k", ".k##k.", ".kkkk.", ".k##k.", ".kkkk."];
    const SHOUTS: &[&str] = &[".kkkk.", ".k##k.", ".k##k.", ".k##k.", ".k##k.", ".kkkk.", ".k##k.", ".kkkk."];
    const BULB: &[&str] = &[".kkkk.", "k####k", "k#oo#k", "k####k", ".k##k.", ".kggk.", "..kk.."];
    const STAR: &[&str] = &["..k..", ".k#k.", "k###k", ".k#k.", "..k.."];
    let sprite = |c: &mut Canvas, at: egui::Pos2, rows: &[&str], color: egui::Color32| {
        let size = egui::vec2(rows[0].len() as f32, rows.len() as f32) * s;
        c.sprite(egui::pos2(at.x - size.x / 2.0, at.y - size.y).round(), s, rows, |b| match b {
            b'#' => Some(color),
            b'k' => Some(BLACK),
            b'o' => Some(WHITE),
            b'g' => Some(GRAY),
            _ => None,
        });
    };
    let mut px = |at: egui::Pos2, x: f32, y: f32, w: f32, h: f32, color| c.rect(at.x + x * s, at.y + y * s, w * s, h * s, color);
    match mood {
        Mood::Plain => {}
        Mood::Explains => sprite(c, head, BULB, GOLD),
        Mood::Doubts => {
            // Una ceja levantada.
            px(eyes[1], -1.0, -2.0, 3.0, 1.0, BLACK);
            sprite(c, head, ASKS, BLUE);
        }
        Mood::Warns => {
            // Los ojos, abiertos.
            for e in eyes {
                px(e, 0.0, -1.0, 1.0, 1.0, BLACK);
            }
            sprite(c, head, SHOUTS, hex(0xff7b5c));
        }
        Mood::Cheers => {
            // Ojos de alegría: un arco.
            for e in eyes {
                px(e, 0.0, 0.0, 1.0, 1.0, BODY);
                px(e, 0.0, -1.0, 1.0, 1.0, BLACK);
                px(e, -1.0, 0.0, 1.0, 1.0, BLACK);
                px(e, 1.0, 0.0, 1.0, 1.0, BLACK);
            }
            for x in [-7.0, 0.0, 7.0] {
                sprite(c, head + egui::vec2(x * s, if x == 0.0 { -3.0 * s } else { 0.0 }), STAR, GOLD);
            }
        }
    }
}

/// Píxeles que ocupa el signo de una cara por encima del muñeco.
pub const SIGN: f32 = 9.0;

/// La cara de `character` con los pies en `feet`. Quieta: no pide redibujar.
pub fn character_mood(c: &mut Canvas, feet: egui::Pos2, s: f32, (model, effort): (&str, &str), mood: Mood) {
    let o = egui::pos2(feet.x - 7.0 * s, feet.y - 9.0 * s);
    let up = top(family(model), effort) - 1.0;
    let eye = |x: f32| o + egui::vec2(x, 2.0) * s;
    mood_marks(c, mood, o + egui::vec2(7.0, up) * s, [eye(4.0), eye(9.0)], s);
}

/// La cara de `portrait` con la esquina en `at`: el signo asoma por su esquina de arriba a la derecha.
pub fn portrait_mood(c: &mut Canvas, at: egui::Pos2, mood: Mood) {
    use crate::pixel_art::P;
    let eye = |x: f32| at.round() + egui::vec2(x, 6.0) * P;
    let corner = at.round() + egui::vec2(if mood == Mood::Cheers { 9.0 } else { 17.0 }, if mood == Mood::Cheers { 1.0 } else { 5.0 }) * P;
    mood_marks(c, mood, corner, [eye(5.0), eye(11.0)], P);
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

    #[test]
    fn la_cara_sale_de_la_forma_del_mensaje() {
        for (text, want) in [
            ("Hecho. El aviso sale una vez.", Mood::Plain),
            ("Hay dos formas.\n\n¿Cuál prefieres?", Mood::Doubts),
            ("Listo. 340 tests en verde.\n\n**¿Lo subo?**", Mood::Doubts),
            ("Error: no encuentro el fichero.", Mood::Warns),
            ("Listo.\n\n> [!WARNING]\n> Borra la tabla.\n\n¿Sigo?", Mood::Warns),
            ("Arreglado. Los 340 tests pasan y clippy también.", Mood::Cheers),
            ("test result: ok. 340 passed; 0 failed", Mood::Cheers),
            ("Los tests no pasan todavía.", Mood::Plain),
            ("test result: FAILED. 338 passed; 2 failed", Mood::Plain),
            ("Cuando los tests estén en verde, lo subo.", Mood::Plain),
            ("Así va:\n\n```mermaid\ngraph LR\nA --> B\n```\n", Mood::Explains),
            ("| a | b |\n|---|---|\n| 1 | 2 |", Mood::Explains),
            ("Mira:\n\n```rust\n// ¿por qué?\n```", Mood::Plain),
            ("", Mood::Plain),
        ] {
            assert_eq!(mood(text), want, "{text:?}");
        }
    }
}
