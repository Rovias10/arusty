//! Qué zonas cambian entre dos capturas de la misma vista (`compare`) y cuáles se mueven solas entre dos capturas seguidas de la
//! misma página (`restless`): una animación, la hora o un cursor no son cambios. Funciones puras sobre imágenes.

use egui::{Rect, pos2, vec2};
use image::RgbImage;
use similar::{Algorithm, DiffOp};
use std::time::{Duration, Instant};

/// Lado, en píxeles, de los cuadros en los que se busca.
const TILE: u32 = 8;
/// Menos diferencia que esta en un canal no se ve.
const SEEN: u8 = 10;
/// Zonas que se enseñan como mucho: las más grandes.
const ZONES_MAX: usize = 12;

/// Una zona distinta: dónde está antes y dónde después. Algo que se añade no tiene alto antes; algo que se quita, después.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zone {
    pub before: Rect,
    pub after: Rect,
}

impl Zone {
    fn area(&self) -> f32 {
        self.before.area().max(self.after.area())
    }
}

fn width_of(a: &RgbImage, b: &RgbImage) -> u32 {
    a.width().min(b.width())
}

/// Los píxeles de la fila `y`.
fn row(img: &RgbImage, y: u32) -> &[u8] {
    let w = img.width() as usize * 3;
    &img.as_raw()[y as usize * w..(y as usize + 1) * w]
}

fn hashes(img: &RgbImage) -> Vec<u64> {
    use std::hash::{DefaultHasher, Hasher};
    (0..img.height()).map(|y| {
        let mut h = DefaultHasher::new();
        h.write(row(img, y));
        h.finish()
    }).collect()
}

/// El píxel `(x, y)` de `a` cae entre los colores que hay alrededor de ese sitio en `b`: es el mismo borde, suavizado de otra
/// forma porque ha bajado una fracción de píxel.
fn blended(a: &RgbImage, x: u32, y: u32, b: &RgbImage, yb: u32) -> bool {
    let p = a.get_pixel(x, y).0;
    let (mut lo, mut hi) = ([255u8; 3], [0u8; 3]);
    for yy in yb.saturating_sub(1)..=(yb + 1).min(b.height() - 1) {
        for xx in x.saturating_sub(1)..=(x + 1).min(b.width() - 1) {
            for (c, v) in b.get_pixel(xx, yy).0.into_iter().enumerate() {
                (lo[c], hi[c]) = (lo[c].min(v), hi[c].max(v));
            }
        }
    }
    (0..3).all(|c| p[c] >= lo[c].saturating_sub(SEEN) && p[c] <= hi[c].saturating_add(SEEN))
}

/// Los cuadros distintos de dos bandas de `h` filas, la de `a` desde `ya` y la de `b` desde `yb`: `(columna, fila)`.
fn tiles(a: &RgbImage, b: &RgbImage, ya: u32, yb: u32, h: u32) -> Vec<(u32, u32)> {
    let w = width_of(a, b);
    // Lo que se ha desplazado puede no caer en un píxel entero. En su sitio, un píxel de más en un borde sí es un cambio.
    let moved = ya != yb;
    let mut out = vec![];
    for ty in 0..h.div_ceil(TILE) {
        let rows = ty * TILE..((ty + 1) * TILE).min(h);
        let mut hits = vec![0u8; w.div_ceil(TILE) as usize];
        for y in rows {
            let (ra, rb) = (row(a, ya + y), row(b, yb + y));
            if ra[..w as usize * 3] == rb[..w as usize * 3] {
                continue;
            }
            for (x, (p, q)) in ra.as_chunks::<3>().0.iter().zip(rb.as_chunks::<3>().0).take(w as usize).enumerate() {
                let same = || moved && blended(a, x as u32, ya + y, b, yb + y) && blended(b, x as u32, yb + y, a, ya + y);
                if p.iter().zip(q).any(|(m, n)| m.abs_diff(*n) > SEEN) && !same() {
                    let hit = &mut hits[x / TILE as usize];
                    *hit = hit.saturating_add(1);
                }
            }
        }
        out.extend(hits.iter().enumerate().filter(|(_, n)| **n >= 3).map(|(tx, _)| (tx as u32, ty)));
    }
    out
}

/// Junta los cuadros cercanos en rectángulos, en píxeles.
fn cluster(tiles: &[(u32, u32)]) -> Vec<Rect> {
    const NEAR: i64 = 3;
    let mut left: std::collections::HashSet<(i64, i64)> = tiles.iter().map(|(x, y)| (i64::from(*x), i64::from(*y))).collect();
    let mut out: Vec<Rect> = vec![];
    while let Some(first) = left.iter().next().copied() {
        left.remove(&first);
        let (mut todo, mut lo, mut hi) = (vec![first], first, first);
        while let Some((x, y)) = todo.pop() {
            (lo, hi) = ((lo.0.min(x), lo.1.min(y)), (hi.0.max(x), hi.1.max(y)));
            for dy in -NEAR..=NEAR {
                for dx in -NEAR..=NEAR {
                    if left.remove(&(x + dx, y + dy)) {
                        todo.push((x + dx, y + dy));
                    }
                }
            }
        }
        let t = TILE as f32;
        out.push(Rect::from_min_max(pos2(lo.0 as f32 * t, lo.1 as f32 * t), pos2((hi.0 + 1) as f32 * t, (hi.1 + 1) as f32 * t)));
    }
    // Dos rectángulos que se pisan son la misma zona.
    let mut i = 0;
    while i < out.len() {
        match (i + 1..out.len()).find(|j| out[i].expand(1.0).intersects(out[*j])) {
            Some(j) => {
                out[i] = out[i].union(out[j]);
                out.swap_remove(j);
                i = 0;
            }
            None => i += 1,
        }
    }
    out
}

/// Zonas que cambian solas entre dos capturas seguidas de la misma página, con un margen. `None`: cambia hasta de alto, y no se
/// puede comparar con nada.
pub fn restless(a: &RgbImage, b: &RgbImage) -> Option<Vec<Rect>> {
    if a.dimensions() != b.dimensions() {
        return None;
    }
    Some(cluster(&tiles(a, b, 0, 0, a.height())).into_iter().map(|r| r.expand(TILE as f32)).collect())
}

/// Lo distinto entre `a` (antes) y `b` (después), de arriba abajo. `skip_a` y `skip_b` son sus zonas inquietas: lo que cae en
/// ellas no cuenta. Si algo nuevo empuja lo de debajo, lo empujado no es un cambio.
pub fn compare(a: &RgbImage, b: &RgbImage, skip_a: &[Rect], skip_b: &[Rect]) -> Vec<Zone> {
    if a == b || a.width() == 0 || b.width() == 0 {
        return vec![];
    }
    let direct = bands(a, b, &[DiffOp::Replace { old_index: 0, old_len: a.height() as usize, new_index: 0, new_len: b.height() as usize }], skip_a, skip_b);
    let ops = similar::capture_diff_slices_deadline(Algorithm::Myers, &hashes(a), &hashes(b), Some(Instant::now() + Duration::from_millis(500)));
    let shifted = bands(a, b, &ops, skip_a, skip_b);
    let area = |z: &[Zone]| z.iter().map(Zone::area).sum::<f32>();
    let mut best = if area(&shifted) < area(&direct) { shifted } else { direct };
    best.sort_by(|x, y| y.area().total_cmp(&x.area()));
    best.truncate(ZONES_MAX);
    best.sort_by(|x, y| x.after.top().total_cmp(&y.after.top()).then(x.after.left().total_cmp(&y.after.left())));
    best
}

fn bands(a: &RgbImage, b: &RgbImage, ops: &[DiffOp], skip_a: &[Rect], skip_b: &[Rect]) -> Vec<Zone> {
    let mut out: Vec<Zone> = vec![];
    let (wa, wb) = (a.width() as f32, b.width() as f32);
    let extra = |img: &RgbImage, y: usize, h: usize, skip: &[Rect]| -> Option<Rect> {
        let r = inked(img, y as u32, h as u32)?;
        // Una banda que se mueve sola entera no es algo añadido.
        (!skip.iter().any(|s| s.contains_rect(r))).then_some(r)
    };
    for op in ops {
        let (old, new) = (op.old_range(), op.new_range());
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        let same = old.len().min(new.len());
        let found: Vec<(u32, u32)> = tiles(a, b, old.start as u32, new.start as u32, same as u32).into_iter().filter(|(x, y)| {
            let t = |top: usize| Rect::from_min_size(pos2((x * TILE) as f32, (y * TILE) as f32 + top as f32), vec2(TILE as f32, TILE as f32));
            !skip_a.iter().any(|s| s.intersects(t(old.start))) && !skip_b.iter().any(|s| s.intersects(t(new.start)))
        }).collect();
        for r in cluster(&found) {
            let max = same as f32;
            let r = Rect::from_min_max(r.min, pos2(r.right().min(wa.min(wb)), r.bottom().min(max)));
            out.push(Zone { before: r.translate(vec2(0.0, old.start as f32)), after: r.translate(vec2(0.0, new.start as f32)) });
        }
        let (ya, yb) = ((old.start + same) as f32, (new.start + same) as f32);
        if old.len() > same && let Some(r) = extra(a, old.start + same, old.len() - same, skip_a) {
            out.push(Zone { before: r, after: Rect::from_min_size(pos2(r.left(), yb), vec2(r.width(), 0.0)) });
        }
        if new.len() > same && let Some(r) = extra(b, new.start + same, new.len() - same, skip_b) {
            out.push(Zone { before: Rect::from_min_size(pos2(r.left(), ya), vec2(r.width(), 0.0)), after: r });
        }
    }
    // Las bandas de un mismo cambio (las líneas de un texto) son una sola zona.
    let mut i = 0;
    while i < out.len() {
        let near = |x: &Zone, y: &Zone| x.after.expand(24.0).intersects(y.after) && x.before.expand(24.0).intersects(y.before);
        match (i + 1..out.len()).find(|j| near(&out[i], &out[*j])) {
            Some(j) => {
                let z = out.swap_remove(j);
                out[i] = Zone { before: out[i].before.union(z.before), after: out[i].after.union(z.after) };
                i = 0;
            }
            None => i += 1,
        }
    }
    out
}

/// De una banda, las columnas con algo dibujado: las que no son del color de su fila en el borde. `None` si está vacía.
fn inked(img: &RgbImage, y: u32, h: u32) -> Option<Rect> {
    let (mut lo, mut hi, mut top, mut bottom) = (u32::MAX, 0, u32::MAX, 0);
    for y in y..y + h {
        let r = row(img, y);
        let edge = &r[..3];
        for (x, p) in r.as_chunks::<3>().0.iter().enumerate() {
            if p.iter().zip(edge).any(|(m, n)| m.abs_diff(*n) > SEEN) {
                (lo, hi, top, bottom) = (lo.min(x as u32), hi.max(x as u32 + 1), top.min(y), bottom.max(y + 1));
            }
        }
    }
    (lo < hi).then(|| Rect::from_min_max(pos2(lo as f32, top as f32), pos2(hi as f32, bottom as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    /// Una página con una línea distinta en cada fila (para que las filas no se confundan) y cuadros encima.
    fn page(h: u32, boxes: &[(u32, u32, u32, u32, [u8; 3])]) -> RgbImage {
        let mut img = RgbImage::from_pixel(400, h, Rgb([250; 3]));
        for (x, y, w, h, c) in boxes {
            for yy in *y..y + h {
                for xx in *x..x + w {
                    img.put_pixel(xx, yy, Rgb(*c));
                }
            }
        }
        img
    }

    fn text(y: u32, seed: u32) -> Vec<(u32, u32, u32, u32, [u8; 3])> {
        (0..12).map(|i| (20 + i * 14, y + (i * 7 + seed) % 5, 3 + (i * 5 + seed) % 9, 9, [30, 30, 40])).collect()
    }

    #[test]
    fn dos_iguales_no_tienen_zonas() {
        let a = page(300, &text(20, 1));
        assert_eq!(compare(&a, &a.clone(), &[], &[]), []);
        // Un tono que no se ve tampoco cuenta.
        let mut b = a.clone();
        b.pixels_mut().for_each(|p| p.0[0] = p.0[0].saturating_sub(3));
        assert_eq!(compare(&a, &b, &[], &[]), []);
    }

    #[test]
    fn un_boton_que_cambia_de_color() {
        let a = page(300, &[(200, 100, 80, 32, [150, 200, 70])]);
        let b = page(300, &[(200, 100, 80, 32, [16, 40, 74])]);
        let z = compare(&a, &b, &[], &[]);
        assert_eq!(z.len(), 1, "{z:?}");
        assert!(z[0].after.contains_rect(Rect::from_min_size(pos2(200.0, 100.0), vec2(80.0, 32.0))) && z[0].after.width() <= 96.0 && z[0].before == z[0].after);
    }

    #[test]
    fn dos_cambios_lejanos_son_dos_zonas() {
        let a = page(600, &[(20, 20, 40, 40, [0; 3]), (300, 500, 40, 40, [0; 3])]);
        let b = page(600, &[(20, 20, 40, 40, [255, 0, 0]), (300, 500, 40, 40, [0, 0, 255])]);
        assert_eq!(compare(&a, &b, &[], &[]).len(), 2);
    }

    #[test]
    fn lo_empujado_hacia_abajo_no_cambia() {
        let (mut old, mut new) = (text(20, 1), text(20, 1));
        for k in 0..6 {
            old.extend(text(60 + k * 30, 2 + k));
            new.extend(text(100 + k * 30, 2 + k));
        }
        new.push((20, 50, 200, 24, [226, 58, 46]));
        let (a, b) = (page(300, &old), page(340, &new));
        let z = compare(&a, &b, &[], &[]);
        assert_eq!(z.len(), 1, "{z:?}");
        assert!((z[0].after.top() - 50.0).abs() <= 1.0 && z[0].after.height() <= 26.0 && z[0].before.height() == 0.0, "{z:?}");
        let z = compare(&b, &a, &[], &[]);
        assert!(z.len() == 1 && z[0].after.height() == 0.0 && z[0].before.height() >= 24.0, "al revés, algo que se quita: {z:?}");
    }

    #[test]
    fn un_borde_suavizado_que_baja_no_cambia() {
        // Una pendiente suave, dibujada media fila más abajo.
        let slope = |h: u32, down: f32| RgbImage::from_fn(400, h, |x, y| {
            let edge = 100.0 + down + x as f32 * 0.3;
            Rgb([(((y as f32 - edge).clamp(0.0, 1.0)) * 200.0) as u8 + 20; 3])
        });
        let (a, b) = (slope(330, 0.0), slope(350, 20.5));
        assert_eq!(tiles(&a, &b, 0, 20, 330), [], "movido veinte filas y media");
        assert!(!tiles(&a, &slope(350, 24.0), 0, 20, 330).is_empty(), "cuatro filas más abajo sí es otra cosa");
    }

    #[test]
    fn un_borde_un_pixel_mas_ancho_si_cambia() {
        let (a, b) = (page(300, &[(50, 50, 100, 1, [0; 3])]), page(300, &[(50, 50, 100, 2, [0; 3])]));
        assert_eq!(compare(&a, &b, &[], &[]).len(), 1);
    }

    #[test]
    fn lo_que_se_mueve_solo_no_es_un_cambio() {
        let spin = |x: u32, c: [u8; 3]| page(300, &[(x, 40, 20, 20, [0; 3]), (200, 200, 80, 30, c)]);
        let noise = restless(&spin(40, [9; 3]), &spin(52, [9; 3])).unwrap();
        assert_eq!(noise.len(), 1);
        assert_eq!(compare(&spin(40, [9; 3]), &spin(48, [9; 3]), &noise, &[]), [], "la rueda sigue girando");
        let z = compare(&spin(40, [9; 3]), &spin(48, [200, 9, 9]), &noise, &noise);
        assert!(z.len() == 1 && z[0].after.top() >= 192.0, "y el botón sí ha cambiado: {z:?}");
        assert_eq!(restless(&page(300, &[]), &page(310, &[])), None);
    }

    #[test]
    fn una_pagina_larga_se_compara_en_poco_tiempo() {
        let a = RgbImage::from_fn(1280, 4000, |x, y| Rgb([(x * y % 251) as u8, (x + y) as u8, y as u8]));
        let b = RgbImage::from_fn(1280, 4000, |x, y| Rgb([(x * y % 241) as u8, (x + y * 3) as u8, y as u8]));
        let t = Instant::now();
        assert!(!compare(&a, &b, &[], &[]).is_empty());
        assert!(t.elapsed() < Duration::from_secs(if cfg!(debug_assertions) { 20 } else { 2 }), "{:?}", t.elapsed());
    }
}
