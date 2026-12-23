//! Globos de cómic de «Píxel». Lo que dice un mensaje se reconoce por la forma del suyo (`Balloon`): se pinta entero en un
//! `Canvas`, detrás del texto, en la rejilla de `pixel_art::P`.

use egui::{Color32, Pos2, Rect, Vec2, pos2, vec2};

use crate::conversation_view::pix;
use crate::pixel_art::{Canvas, P, blend, flat_box, ring, snap};

/// Qué es un mensaje.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Balloon {
    /// Lo que dice Claude o el usuario: esquinas muy redondas, borde de dos píxeles y pico grande.
    Speech,
    /// Un comentario de Claude a mitad de trabajo: borde fino y pico pequeño.
    Aside,
    /// Lo que piensa: una nube, con circulitos en vez de pico.
    Thought,
    /// Un mensaje que Claude aún no ha leído: borde a trazos, sin pico ni sombra.
    Unread,
    /// Pide permiso o avisa de un fallo: esquinas en punta hacia fuera.
    Alert,
}

/// Hacia dónde apunta el pico: al muñeco, a la izquierda del globo, o abajo a la derecha, a quien escribe.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tail {
    None,
    /// A cuántos puntos de lo alto del globo.
    Left(f32),
    Down,
}

impl Balloon {
    /// Aire entre el borde del rectángulo del globo y su contenido.
    pub fn margin(self) -> egui::Margin {
        let m = |x, top, bottom| egui::Margin { left: x, right: x, top, bottom };
        if pix::flat() {
            return m(15, 14, 14);
        }
        match self {
            Balloon::Speech => m(18, 13, 15),
            Balloon::Aside => m(14, 8, 9),
            Balloon::Thought => m(20, 15, 15),
            Balloon::Unread => m(14, 9, 9),
            Balloon::Alert => m(24, 19, 20),
        }
    }

    /// Cuántos píxeles se mete cada fila desde la esquina, por fuera del borde.
    fn stairs(self) -> &'static [f32] {
        match self {
            Balloon::Speech => &[5.0, 3.0, 2.0, 1.0, 1.0],
            Balloon::Aside | Balloon::Unread => &[3.0, 1.0, 1.0],
            Balloon::Thought | Balloon::Alert => &[],
        }
    }
}

/// Dónde sale el pico de la izquierda, y lo que hay desde ahí hasta los pies del muñeco.
pub const TAIL_Y: f32 = 22.0;
pub const FEET: f32 = 22.0;
/// Lo que el pico de `Speech` sale del globo.
pub const TAIL: f32 = 14.0;
/// Desplazamiento de la sombra dura.
pub const SHADOW: f32 = 4.0;

// Los picos: `b` borde, `l` su filo claro, `d` su canto oscuro y `f` relleno. Las columnas o filas de dentro tapan el borde.
const LEFT: [&str; 8] = ["lllllllll", ".bbbbbbbb", "..bbbffff", "...bbbfff", "....bbbff", ".....bbbf", "......dbb", ".......bb"];
const LEFT_SMALL: [&str; 5] = ["llllll", ".bffff", "..bfff", "...bff", "....bf"];
const DOWN: [&str; 9] = ["bbffffbb", "bbbfffbb", ".bbbffbb", "..bbbfbb", "...bbbbb", "....bbbb", ".....dbb", "......db", ".......d"];
/// Una esquina en punta de `Alert`, la de arriba a la izquierda; las demás son sus reflejos.
const SPIKE: [&str; 13] = [
    "bb...........",
    "bbbb.........",
    ".bbbbbb......",
    ".bbfbbbbbbb..",
    "..bbfffbbbbbb",
    "..bbfffffffbb",
    "..bbfffffffff",
    "...bbffffffff",
    "...bbffffffff",
    "...bbffffffff",
    "...bbffffffff",
    "....bbfffffff",
    "....bbfffffff",
];

/// Pinta el globo `kind` en `rect`. `view`: lo que se ve de la lista; una nube solo pinta los bultos que caen dentro.
pub fn paint(c: &mut Canvas, kind: Balloon, rect: Rect, fill: Color32, border: Color32, tail: Tail, view: Rect) {
    let r = snap(rect);
    if pix::flat() {
        // «Píxel»: la misma caja lisa para todos, sin pico; la de un permiso, en ángulo recto y con sombra.
        let alert = kind == Balloon::Alert;
        if alert {
            let s = r.translate(Vec2::splat(crate::skins::PIXEL_THICK));
            c.rect(s.left(), s.top(), s.width(), s.height(), pix::SHADOW);
        }
        return flat_box(c, r, fill, border, crate::skins::PIXEL_THICK, !alert);
    }
    match kind {
        Balloon::Speech | Balloon::Aside => speech(c, kind, r, fill, border, tail),
        Balloon::Thought => cloud(c, r, fill, border, tail, view),
        Balloon::Unread => {
            plate(c, r, kind.stairs(), fill);
            dashes(c, r, border);
        }
        Balloon::Alert => {
            spikes(c, r.translate(Vec2::splat(SHADOW)), [pix::SHADOW; 4]);
            spikes(c, r, [border, blend(border, Color32::WHITE, 0.5), blend(border, Color32::BLACK, 0.3), fill]);
        }
    }
}

/// Un rectángulo macizo con las esquinas en escalera.
fn plate(c: &mut Canvas, r: Rect, stairs: &[f32], color: Color32) {
    for (k, inset) in stairs.iter().enumerate() {
        let (x, w, y) = (r.left() + inset * P, r.width() - inset * P * 2.0, k as f32 * P);
        c.rect(x, r.top() + y, w, P, color);
        c.rect(x, r.bottom() - y - P, w, P, color);
    }
    let y = stairs.len() as f32 * P;
    c.rect(r.left(), r.top() + y, r.width(), r.height() - y * 2.0, color);
}

fn speech(c: &mut Canvas, kind: Balloon, r: Rect, fill: Color32, border: Color32, tail: Tail) {
    let big = kind == Balloon::Speech;
    let (light, dark) = (blend(border, Color32::WHITE, 0.45), blend(border, Color32::BLACK, 0.35));
    // El pico, con las filas o columnas de dentro sobre el borde.
    let peak: Option<(Pos2, &[&str])> = match (tail, big) {
        (Tail::None, _) => None,
        (Tail::Left(y), true) => Some((pos2(r.left() - TAIL, (r.top() + y).round()), &LEFT)),
        (Tail::Left(y), false) => Some((pos2(r.left() - 5.0 * P, (r.top() + y).round()), &LEFT_SMALL)),
        (Tail::Down, _) => Some((pos2(r.right() - 22.0 - 8.0 * P, r.bottom() - 2.0 * P), &DOWN)),
    };
    let drop = if big { SHADOW } else { P };
    if let Some((at, rows)) = peak {
        c.sprite(at + Vec2::splat(drop), P, rows, |b| (b != b'.').then_some(pix::SHADOW));
    }
    plate(c, r.translate(Vec2::splat(drop)), kind.stairs(), pix::SHADOW);
    plate(c, r, kind.stairs(), border);
    ring(c, r, kind.stairs(), [Some(light), None, Some(dark), None]);
    let (inside, stairs): (Rect, &[f32]) = if big { (r.shrink(2.0 * P), &[3.0, 1.0, 1.0]) } else { (r.shrink(P), &[2.0, 1.0]) };
    plate(c, inside, stairs, fill);
    // Filo claro arriba y canto oscuro abajo, también por dentro.
    ring(c, inside, stairs, [Some(blend(fill, Color32::WHITE, 0.10)), None, Some(blend(fill, Color32::BLACK, 0.22)), None]);
    if let Some((at, rows)) = peak {
        c.sprite(at, P, rows, |b| match b {
            b'b' => Some(border),
            b'l' => Some(light),
            b'd' => Some(dark),
            b'f' => Some(fill),
            _ => None,
        });
    }
}

/// Un círculo de `radius` píxeles, por filas.
fn disc(c: &mut Canvas, center: Pos2, radius: i32, color: Color32) {
    for dy in -radius..radius {
        let y = dy as f32 + 0.5;
        let half = ((radius * radius) as f32 - y * y).sqrt().round();
        c.rect(center.x - half * P, center.y + dy as f32 * P, half * 2.0 * P, P, color);
    }
}

/// Radio de los bultos de una nube, en píxeles.
const PUFF: i32 = 8;

/// Los centros de los bultos de una nube: por el borde de `r`, a la misma distancia unos de otros.
fn puffs(r: Rect) -> Vec<Pos2> {
    let core = r.shrink(PUFF as f32 * P);
    let split = |from: f32, to: f32| {
        // Hacia arriba: más separados, los bultos no se tocan y el borde se abre.
        let n = ((to - from) / 28.0).ceil().max(1.0) as usize;
        (0..=n).map(move |k| from + (to - from) * k as f32 / n as f32)
    };
    let mut out: Vec<Pos2> = split(core.left(), core.right()).flat_map(|x| [pos2(x, core.top()), pos2(x, core.bottom())]).collect();
    if core.height() > 0.0 {
        out.extend(split(core.top(), core.bottom()).flat_map(|y| [pos2(core.left(), y), pos2(core.right(), y)]));
    }
    out.iter().map(|p| (*p / P).round() * P).collect()
}

fn cloud(c: &mut Canvas, r: Rect, fill: Color32, border: Color32, tail: Tail, view: Rect) {
    let seen = view.expand(PUFF as f32 * P * 2.0);
    let puffs: Vec<Pos2> = puffs(r).into_iter().filter(|p| seen.y_range().contains(p.y)).collect();
    let (shade, light) = (Vec2::splat(P), blend(border, Color32::WHITE, 0.35));
    // Sombra, borde y relleno son la misma nube, cada una un píxel más pequeña que la anterior.
    for (dx, radius, color) in [(shade, PUFF, pix::SHADOW), (Vec2::ZERO, PUFF, border)] {
        for p in &puffs {
            disc(c, *p + dx, radius, color);
        }
    }
    for p in puffs.iter().filter(|p| p.y < r.top() + PUFF as f32 * P + 1.0) {
        c.rect(p.x - 2.0 * P, p.y - PUFF as f32 * P, 4.0 * P, P, light);
    }
    for p in &puffs {
        disc(c, *p, PUFF - 1, fill);
    }
    let core = r.shrink(PUFF as f32 * P);
    if core.is_positive() {
        c.rect(core.left(), core.top(), core.width(), core.height(), fill);
    }
    if let Tail::Left(y) = tail {
        for (at, radius) in [(vec2(-5.0, 4.0), 3), (vec2(-14.0, -2.0), 2)] {
            let at = pos2(r.left(), r.top() + y) + at;
            disc(c, (at / P).round() * P, radius, border);
            disc(c, (at / P).round() * P, radius - 1, fill);
        }
    }
}

/// El borde a trazos de `Unread`: tres píxeles sí y dos no, con las esquinas enteras.
fn dashes(c: &mut Canvas, r: Rect, color: Color32) {
    const STEP: f32 = 5.0 * P;
    let corner = 5.0 * P;
    let run = |len: f32| {
        // Trazos enteros y repartidos: los dos extremos acaban en trazo.
        let n = ((len + 2.0 * P) / STEP).floor().max(1.0);
        let gap = if n > 1.0 { (len - n * 3.0 * P) / (n - 1.0) } else { 0.0 };
        (0..n as usize).map(move |k| ((k as f32 * (3.0 * P + gap)) / P).round() * P)
    };
    let (w, h) = (r.width() - corner * 2.0, r.height() - corner * 2.0);
    for x in run(w) {
        for y in [r.top(), r.bottom() - P] {
            c.rect(r.left() + corner + x, y, 3.0 * P, P, color);
        }
    }
    if h >= 3.0 * P {
        for y in run(h) {
            for x in [r.left(), r.right() - P] {
                c.rect(x, r.top() + corner + y, P, 3.0 * P, color);
            }
        }
    }
    for (x, sx) in [(r.left(), 1.0), (r.right() - P, -1.0)] {
        for (y, sy) in [(r.top(), 1.0), (r.bottom() - P, -1.0)] {
            c.rect(x + sx * P, y + sy * 2.0 * P, P, P, color);
            c.rect(x + sx * P, y + sy * P, P, P, color);
            c.rect(x + sx * 2.0 * P, y + sy * P, P, P, color);
        }
    }
}

/// El globo de `Alert`: `[borde, filo, canto, relleno]`. Las puntas llegan a las esquinas de `r`; los lados se meten cuatro píxeles.
fn spikes(c: &mut Canvas, r: Rect, [border, light, dark, fill]: [Color32; 4]) {
    let side = SPIKE.len() as f32 * P;
    let body = r.shrink(4.0 * P);
    c.rect(r.left() + side, body.top(), r.width() - side * 2.0, body.height(), border);
    c.rect(r.left() + side, body.top(), r.width() - side * 2.0, P, light);
    c.rect(r.left() + side, body.bottom() - P, r.width() - side * 2.0, P, dark);
    c.rect(body.left(), r.top() + side, body.width(), r.height() - side * 2.0, border);
    let inside = body.shrink(2.0 * P);
    c.rect(inside.left(), r.top() + side, inside.width(), r.height() - side * 2.0, fill);
    c.rect(r.left() + side, inside.top(), r.width() - side * 2.0, inside.height(), fill);
    let paint = |b| match b {
        b'b' => Some(border),
        b'f' => Some(fill),
        _ => None,
    };
    let flipped = SPIKE.map(|row| row.chars().rev().collect::<String>());
    let flipped = flipped.each_ref().map(|r| r.as_str());
    for (x, mut rows) in [(r.left(), SPIKE), (r.right() - side, flipped)] {
        c.sprite(pos2(x, r.top()), P, &rows, paint);
        rows.reverse();
        c.sprite(pos2(x, r.bottom() - side), P, &rows, paint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILL: Color32 = Color32::RED;
    const BORDER: Color32 = Color32::GREEN;
    const ALL: [Balloon; 5] = [Balloon::Speech, Balloon::Aside, Balloon::Thought, Balloon::Unread, Balloon::Alert];
    const BOX: Rect = Rect { min: pos2(40.0, 40.0), max: pos2(240.0, 140.0) };

    /// El dibujo como letras, un carácter por píxel: `.` nada, `s` sombra, `f` relleno y `b` lo demás (el borde y sus filos).
    fn raster(kind: Balloon, tail: Tail) -> Vec<String> {
        let mut c = Canvas::default();
        paint(&mut c, kind, BOX, FILL, BORDER, tail, Rect::EVERYTHING);
        let egui::Shape::Mesh(mesh) = c.shape() else { panic!("un lienzo es una malla") };
        let mut grid = vec![vec![b'.'; 150]; 100];
        for q in mesh.vertices.chunks(4) {
            let r = q.iter().fold(Rect::NOTHING, |mut r, v| {
                r.extend_with(v.pos);
                r
            });
            let near = |c: Color32| (0..3).all(|k| c[k].abs_diff(FILL[k]) < 70);
            let ch = if q[0].color == pix::SHADOW { b's' } else if near(q[0].color) { b'f' } else { b'b' };
            let cells = |a: f32, b: f32| (a / P).round() as usize..(b / P).round() as usize;
            for row in &mut grid[cells(r.top(), r.bottom())] {
                row[cells(r.left(), r.right())].fill(ch);
            }
        }
        grid.into_iter().map(|r| String::from_utf8(r).unwrap()).collect()
    }

    /// Con los mismos colores y el mismo rectángulo, cada tipo se reconoce por su borde.
    #[test]
    fn cada_tipo_de_globo_tiene_su_forma() {
        let shapes = ALL.map(|k| raster(k, Tail::None).join("\n").replace('s', "."));
        for (i, a) in shapes.iter().enumerate() {
            assert!(a.contains('b') && a.contains('f'), "{:?} sin borde o sin relleno", ALL[i]);
            for (j, b) in shapes.iter().enumerate().skip(i + 1) {
                assert_ne!(a, b, "{:?} y {:?} salen iguales", ALL[i], ALL[j]);
            }
        }
        // El que Claude no ha leído: a trazos y sin sombra. El de aviso: las puntas llegan a la esquina y los lados no.
        let top = |k| raster(k, Tail::None)[20][20..120].to_string();
        assert!(top(Balloon::Unread).contains("bffb") && !raster(Balloon::Unread, Tail::None).concat().contains('s'));
        assert!(top(Balloon::Alert).starts_with("bb..") && top(Balloon::Alert).ends_with("..bb"));
        assert!(top(Balloon::Speech).starts_with(".....b"));
    }

    /// El borde no deja huecos: desde fuera no se llega al relleno sin cruzarlo (salvo en el de trazos).
    #[test]
    fn el_borde_cierra_el_globo() {
        for (kind, tail) in [(Balloon::Speech, Tail::Left(TAIL_Y)), (Balloon::Speech, Tail::Down), (Balloon::Aside, Tail::Left(TAIL_Y)), (Balloon::Thought, Tail::Left(TAIL_Y)), (Balloon::Alert, Tail::None)] {
            let grid = raster(kind, tail);
            let at = |x: usize, y: usize| grid.get(y).and_then(|r| r.as_bytes().get(x)).copied().unwrap_or(b'.');
            for y in 1..99 {
                for x in 1..149 {
                    if at(x, y) == b'f' {
                        for (a, b) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                            assert!(matches!(at(a, b), b'f' | b'b'), "{kind:?} {tail:?}: relleno al aire en {x},{y}\n{}", grid.join("\n"));
                        }
                    }
                }
            }
        }
    }

    /// El pico sale hacia quien habla y solo si se pide.
    #[test]
    fn el_pico_apunta_a_quien_habla() {
        let left = |k, t| raster(k, t).iter().any(|r| r[..20].contains('b'));
        let below = |t| raster(Balloon::Speech, t)[70..].iter().any(|r| r.contains('b'));
        assert!(left(Balloon::Speech, Tail::Left(TAIL_Y)) && left(Balloon::Aside, Tail::Left(TAIL_Y)) && left(Balloon::Thought, Tail::Left(TAIL_Y)));
        assert!(!left(Balloon::Speech, Tail::None) && !left(Balloon::Speech, Tail::Down));
        assert!(below(Tail::Down) && !below(Tail::Left(TAIL_Y)));
    }

    /// Una nube larga solo pinta los bultos que se ven.
    #[test]
    fn una_nube_larga_pinta_lo_que_se_ve() {
        let count = |view| {
            let mut c = Canvas::default();
            paint(&mut c, Balloon::Thought, Rect::from_min_size(Pos2::ZERO, vec2(300.0, 20_000.0)), FILL, BORDER, Tail::Left(TAIL_Y), view);
            match c.shape() {
                egui::Shape::Mesh(m) => m.vertices.len(),
                _ => 0,
            }
        };
        assert!(count(Rect::from_min_size(pos2(0.0, 5_000.0), vec2(300.0, 600.0))) * 5 < count(Rect::EVERYTHING));
    }
}
