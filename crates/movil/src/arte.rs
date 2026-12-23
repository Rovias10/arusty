//! Las cajas de «Píxel» y «Cosmic» para la página: globos, paneles, pastillas y botones como SVG de nueve trozos
//! (`border-image`), con las esquinas en escalera de `pixel_art.rs` y `pixel_balloon.rs` de Arusty. Los colores llegan en la URL
//! y son lo único que cambia; no llevan texto ni datos.

type Rgb = [u8; 3];

/// Puntos de la página por píxel del dibujo (`pixel_art::P`).
const P: usize = 2;
const SHADOW: Rgb = [0x0b, 0x0a, 0x14];
const OUTLINE: Rgb = [0x0f, 0x0d, 0x1b];

/// Una forma: `corner`, el lado de la esquina, y `drop`, lo que sale la sombra, en píxeles del dibujo. El CSS corta la imagen
/// por ahí (`border-image-slice`).
struct Shape {
    corner: usize,
    middle: usize,
    drop: usize,
}

struct Grid {
    side: usize,
    px: Vec<Option<Rgb>>,
}

fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8)
}

const WHITE: Rgb = [255; 3];
const BLACK: Rgb = [0; 3];

impl Grid {
    fn set(&mut self, x: usize, y: usize, c: Rgb) {
        if x < self.side && y < self.side {
            self.px[y * self.side + x] = Some(c);
        }
    }

    /// Cuadrado macizo de lado `n` desde `(at, at)`; `stairs`, cuántos píxeles se mete cada fila desde la esquina.
    fn plate(&mut self, at: usize, n: usize, stairs: &[usize], c: Rgb) {
        for y in 0..n {
            let inset = stairs.get(y.min(n - 1 - y)).copied().unwrap_or(0);
            for x in inset..n - inset {
                self.set(at + x, at + y, c);
            }
        }
    }

    /// La fila de arriba (`top`) y la de abajo (`bottom`) de un `plate`, con su escalera.
    fn rim(&mut self, at: usize, n: usize, stairs: &[usize], top: Rgb, bottom: Rgb) {
        let mut before = n / 2;
        for (y, &inset) in stairs.iter().chain([&0]).enumerate() {
            for x in (0..n).filter(|x| (inset..before.max(inset + 1)).contains(&(*x).min(n - 1 - x))) {
                self.set(at + x, at + y, top);
                self.set(at + x, at + n - 1 - y, bottom);
            }
            if inset == 0 {
                break;
            }
            before = inset;
        }
    }
}

/// El SVG de `/arte/caja.svg?f=<forma>&b=<borde>&r=<relleno>`; `None` si la forma o un color no valen.
pub fn svg(form: &str, border: &str, fill: &str) -> Option<String> {
    let (b, f) = (hex(border)?, hex(fill)?);
    let shape = match form {
        "habla" => Shape { corner: 7, middle: 4, drop: 2 },
        "aparte" => Shape { corner: 5, middle: 4, drop: 1 },
        "sin-leer" => Shape { corner: 5, middle: 5, drop: 0 },
        "caja" => Shape { corner: 5, middle: 4, drop: 1 },
        "ficha" => Shape { corner: 3, middle: 4, drop: 0 },
        "boton" => Shape { corner: 4, middle: 4, drop: 0 },
        _ => return None,
    };
    let n = shape.corner * 2 + shape.middle;
    let side = n + shape.drop;
    let mut g = Grid { side, px: vec![None; side * side] };
    match form {
        "habla" => {
            let (out, inside) = ([5, 3, 2, 1, 1], [3, 1, 1]);
            g.plate(2, n, &out, SHADOW);
            g.plate(0, n, &out, b);
            g.rim(0, n, &out, blend(b, WHITE, 0.45), blend(b, BLACK, 0.35));
            g.plate(2, n - 4, &inside, f);
            g.rim(2, n - 4, &inside, blend(f, WHITE, 0.10), blend(f, BLACK, 0.22));
        }
        "aparte" => {
            g.plate(1, n, &[3, 1, 1], SHADOW);
            g.plate(0, n, &[3, 1, 1], b);
            g.plate(1, n - 2, &[2, 1], f);
        }
        "sin-leer" => {
            g.plate(0, n, &[3, 1, 1], f);
            for k in (0..n).filter(|k| k % 5 != 3 && k % 5 != 4 && (3..n - 3).contains(k)) {
                for (x, y) in [(k, 0), (k, n - 1), (0, k), (n - 1, k)] {
                    g.set(x, y, b);
                }
            }
            for (x, y) in [(1, 1), (2, 1), (1, 2)] {
                for (x, y) in [(x, y), (n - 1 - x, y), (x, n - 1 - y), (n - 1 - x, n - 1 - y)] {
                    g.set(x, y, b);
                }
            }
        }
        "caja" => {
            g.plate(1, n, &[2, 1], SHADOW);
            g.plate(0, n, &[2, 1], OUTLINE);
            g.plate(1, n - 2, &[1], b);
            g.plate(2, n - 4, &[], f);
            g.rim(2, n - 4, &[], blend(f, WHITE, 0.08), blend(f, BLACK, 0.28));
        }
        "ficha" => {
            g.plate(0, n, &[1], b);
            g.plate(1, n - 2, &[], f);
            g.rim(1, n - 2, &[], blend(f, WHITE, 0.08), blend(f, BLACK, 0.28));
        }
        _ => {
            g.plate(0, n, &[1], b);
            g.plate(1, n - 2, &[], f);
            g.rim(1, n - 2, &[], blend(f, WHITE, 0.22), blend(f, BLACK, 0.35));
            // El canto del botón: dos filas.
            for x in 1..n - 1 {
                g.set(x, n - 3, blend(f, BLACK, 0.35));
            }
        }
    }
    let mut out = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{w}\" viewBox=\"0 0 {side} {side}\" shape-rendering=\"crispEdges\">", w = side * P);
    for y in 0..side {
        let row = &g.px[y * side..(y + 1) * side];
        let mut x = 0;
        while x < side {
            let run = row[x..].iter().take_while(|c| **c == row[x]).count();
            if let Some([r, gr, bl]) = row[x] {
                out.push_str(&format!("<path fill=\"#{r:02x}{gr:02x}{bl:02x}\" d=\"M{x} {y}h{run}v1h-{run}z\"/>"));
            }
            x += run;
        }
    }
    out.push_str("</svg>");
    Some(out)
}

fn hex(s: &str) -> Option<Rgb> {
    let n = u32::from_str_radix(s, 16).ok().filter(|_| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_forma_sale_con_sus_colores() {
        for f in ["habla", "aparte", "sin-leer", "caja", "ficha", "boton"] {
            let s = svg(f, "e8834a", "2a2748").unwrap();
            assert!(s.contains("#e8834a") && s.contains("#2a2748") && s.starts_with("<svg") && s.ends_with("</svg>"), "{f}");
        }
    }

    /// Lo de la URL solo llega al SVG como número: nada de lo escrito ahí sale en él.
    #[test]
    fn un_color_o_una_forma_que_no_valen_no_dan_imagen() {
        for bad in ["", "fff", "e8834", "+e8834", "e8834a\"", "\"><script>", "gggggg", "e8834aa"] {
            assert_eq!(svg("habla", bad, "000000"), None, "{bad}");
            assert_eq!(svg("habla", "000000", bad), None, "{bad}");
        }
        assert_eq!(svg("otra", "000000", "000000"), None);
    }
}
