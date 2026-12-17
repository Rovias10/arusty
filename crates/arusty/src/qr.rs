//! Código QR de un texto, sin dependencias: modo byte, corrección M y versiones 1 a 10 (hasta 213 bytes), lo que pide
//! la URL del puente del móvil (`app_phone.rs`). Sigue la norma ISO/IEC 18004 como la hace `qrcodegen` de Nayuki,
//! recortada a ese caso. El test `lo_lee_zbarimg` comprueba con `zbarimg` que los códigos se leen.

/// La matriz de módulos: `dark(x, y)`, de `0` a `size - 1`. Sin el margen blanco de 4 módulos alrededor.
pub struct Qr {
    pub size: usize,
    dark: Vec<bool>,
}

/// Por versión (índice 0 = versión 1), con corrección M: bytes de corrección por bloque y número de bloques.
const ECC_PER_BLOCK: [usize; 10] = [10, 16, 26, 18, 24, 16, 18, 22, 22, 26];
const BLOCKS: [usize; 10] = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5];

impl Qr {
    pub fn dark(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.size + x]
    }

    /// `None` si `data` no cabe en la versión 10.
    pub fn encode(data: &[u8]) -> Option<Qr> {
        let ver = (1..=10).find(|&v| 4 + count_bits(v) + data.len() * 8 <= data_codewords(v) * 8)?;
        // Modo byte (0100), longitud, datos, hasta 4 ceros de cierre, relleno a byte y bytes de relleno 0xEC/0x11.
        let mut bits = Bits::default();
        bits.push(0b0100, 4);
        bits.push(data.len() as u32, count_bits(ver));
        data.iter().for_each(|&b| bits.push(b.into(), 8));
        let cap = data_codewords(ver) * 8;
        bits.push(0, (cap - bits.0.len()).min(4));
        bits.push(0, (8 - bits.0.len() % 8) % 8);
        for pad in [0xEC, 0x11].into_iter().cycle() {
            if bits.0.len() >= cap {
                break;
            }
            bits.push(pad, 8);
        }
        let codewords: Vec<u8> = bits.0.chunks(8).map(|c| c.iter().fold(0, |b, &bit| b << 1 | bit as u8)).collect();
        let mut qr = Grid::new(ver);
        qr.draw_codewords(&interleave(ver, &codewords));
        // La máscara con menos penalización (norma, 8.8.2).
        let mask = (0..8)
            .min_by_key(|&m| {
                qr.apply_mask(m);
                qr.draw_format(m);
                let p = qr.penalty();
                qr.apply_mask(m);
                p
            })
            .unwrap_or(0);
        qr.apply_mask(mask);
        qr.draw_format(mask);
        Some(Qr { size: qr.size, dark: qr.dark })
    }
}

fn count_bits(ver: usize) -> usize {
    if ver < 10 { 8 } else { 16 }
}

/// Módulos de datos y corrección de una versión: todo menos los patrones fijos, el formato y la versión.
fn raw_modules(ver: usize) -> usize {
    let mut n = (16 * ver + 128) * ver + 64;
    if ver >= 2 {
        let align = ver / 7 + 2;
        n -= (25 * align - 10) * align - 55;
        if ver >= 7 {
            n -= 36;
        }
    }
    n
}

fn data_codewords(ver: usize) -> usize {
    raw_modules(ver) / 8 - ECC_PER_BLOCK[ver - 1] * BLOCKS[ver - 1]
}

/// Parte los datos en bloques, añade a cada uno su corrección Reed-Solomon y los intercala byte a byte.
fn interleave(ver: usize, data: &[u8]) -> Vec<u8> {
    let (blocks, ecc_len, raw) = (BLOCKS[ver - 1], ECC_PER_BLOCK[ver - 1], raw_modules(ver) / 8);
    let short = blocks - raw % blocks;
    let short_len = raw / blocks;
    let divisor = rs_divisor(ecc_len);
    let mut out = Vec::with_capacity(raw);
    let mut all = Vec::with_capacity(blocks);
    let mut k = 0;
    for i in 0..blocks {
        let len = short_len - ecc_len + usize::from(i >= short);
        let mut block = data[k..k + len].to_vec();
        k += len;
        let ecc = rs_remainder(&block, &divisor);
        // Hueco en los bloques cortos para que todos midan lo mismo; se salta al intercalar.
        if i < short {
            block.push(0);
        }
        block.extend(ecc);
        all.push(block);
    }
    for i in 0..all[0].len() {
        for (j, block) in all.iter().enumerate() {
            if i != short_len - ecc_len || j >= short {
                out.push(block[i]);
            }
        }
    }
    out
}

/// Producto en GF(2⁸) con el polinomio 0x11D.
fn gf_mul(x: u8, y: u8) -> u8 {
    let mut z: u32 = 0;
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x11D);
        z ^= ((u32::from(y) >> i) & 1) * u32::from(x);
    }
    z as u8
}

fn rs_divisor(degree: usize) -> Vec<u8> {
    let mut d = vec![0u8; degree];
    d[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            d[j] = gf_mul(d[j], root);
            if j + 1 < degree {
                d[j] ^= d[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    d
}

fn rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; divisor.len()];
    for &b in data {
        let factor = b ^ r.remove(0);
        r.push(0);
        r.iter_mut().zip(divisor).for_each(|(x, &y)| *x ^= gf_mul(y, factor));
    }
    r
}

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn push(&mut self, value: u32, len: usize) {
        self.0.extend((0..len).rev().map(|i| (value >> i) & 1 == 1));
    }
}

struct Grid {
    size: usize,
    dark: Vec<bool>,
    /// Módulos de patrones fijos, formato y versión: ni llevan datos ni se enmascaran.
    fixed: Vec<bool>,
}

impl Grid {
    fn new(ver: usize) -> Grid {
        let size = ver * 4 + 17;
        let mut g = Grid { size, dark: vec![false; size * size], fixed: vec![false; size * size] };
        for i in 0..size {
            g.set(6, i, i % 2 == 0);
            g.set(i, 6, i % 2 == 0);
        }
        for (x, y) in [(3, 3), (size - 4, 3), (3, size - 4)] {
            for dy in -4i32..=4 {
                for dx in -4i32..=4 {
                    let (xx, yy) = (x as i32 + dx, y as i32 + dy);
                    if (0..size as i32).contains(&xx) && (0..size as i32).contains(&yy) {
                        let d = dx.abs().max(dy.abs());
                        g.set(xx as usize, yy as usize, d != 2 && d != 4);
                    }
                }
            }
        }
        let pos = align_positions(ver);
        let last = pos.len().saturating_sub(1);
        for (i, &x) in pos.iter().enumerate() {
            for (j, &y) in pos.iter().enumerate() {
                // Las tres esquinas con patrón de búsqueda no llevan patrón de alineación.
                if (i, j) == (0, 0) || (i, j) == (0, last) || (i, j) == (last, 0) {
                    continue;
                }
                for dy in -2i32..=2 {
                    for dx in -2i32..=2 {
                        g.set((x as i32 + dx) as usize, (y as i32 + dy) as usize, dx.abs().max(dy.abs()) != 1);
                    }
                }
            }
        }
        g.draw_format(0);
        if ver >= 7 {
            let mut rem = ver as u32;
            for _ in 0..12 {
                rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
            }
            let bits = (ver as u32) << 12 | rem;
            for i in 0..18 {
                let (a, b, on) = (size - 11 + i % 3, i / 3, (bits >> i) & 1 == 1);
                g.set(a, b, on);
                g.set(b, a, on);
            }
        }
        g
    }

    fn set(&mut self, x: usize, y: usize, on: bool) {
        self.dark[y * self.size + x] = on;
        self.fixed[y * self.size + x] = true;
    }

    fn get(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.size + x]
    }

    /// Las dos copias del nivel de corrección (M = 00) y la máscara, con su BCH, y el módulo oscuro fijo.
    fn draw_format(&mut self, mask: u32) {
        let data = mask;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = (data << 10 | rem) ^ 0x5412;
        let bit = |i: usize| (bits >> i) & 1 == 1;
        let size = self.size;
        for i in 0..=5 {
            self.set(8, i, bit(i));
        }
        self.set(8, 7, bit(6));
        self.set(8, 8, bit(7));
        self.set(7, 8, bit(8));
        for i in 9..15 {
            self.set(14 - i, 8, bit(i));
        }
        for i in 0..8 {
            self.set(size - 1 - i, 8, bit(i));
        }
        for i in 8..15 {
            self.set(8, size - 15 + i, bit(i));
        }
        self.set(8, size - 8, true);
    }

    /// Recorre la matriz en zigzag de dos columnas, de abajo a la derecha hacia arriba, saltando la columna 6.
    fn draw_codewords(&mut self, data: &[u8]) {
        let size = self.size;
        let mut i = 0;
        let mut right = size - 1;
        loop {
            if right == 6 {
                right = 5;
            }
            for vert in 0..size {
                for j in 0..2 {
                    let x = right - j;
                    let y = if (right + 1) & 2 == 0 { size - 1 - vert } else { vert };
                    if !self.fixed[y * size + x] && i < data.len() * 8 {
                        self.dark[y * size + x] = (data[i >> 3] >> (7 - (i & 7))) & 1 == 1;
                        i += 1;
                    }
                }
            }
            if right < 2 {
                break;
            }
            right -= 2;
        }
    }

    /// Invierte los módulos de datos donde la máscara lo pide; aplicarla dos veces la quita.
    fn apply_mask(&mut self, mask: u32) {
        for y in 0..self.size {
            for x in 0..self.size {
                let invert = match mask {
                    0 => (x + y) % 2 == 0,
                    1 => y % 2 == 0,
                    2 => x % 3 == 0,
                    3 => (x + y) % 3 == 0,
                    4 => (x / 3 + y / 2) % 2 == 0,
                    5 => x * y % 2 + x * y % 3 == 0,
                    6 => (x * y % 2 + x * y % 3) % 2 == 0,
                    _ => ((x + y) % 2 + x * y % 3) % 2 == 0,
                };
                let k = y * self.size + x;
                if invert && !self.fixed[k] {
                    self.dark[k] = !self.dark[k];
                }
            }
        }
    }

    /// Penalización de la norma: tramos de 5 o más iguales, cuadros de 2×2, patrones parecidos al de búsqueda y
    /// desequilibrio entre claros y oscuros.
    fn penalty(&self) -> usize {
        let n = self.size;
        let mut p = 0;
        const FINDER: [bool; 11] = [true, false, true, true, true, false, true, false, false, false, false];
        for horizontal in [true, false] {
            for a in 0..n {
                let line: Vec<bool> = (0..n).map(|b| if horizontal { self.get(b, a) } else { self.get(a, b) }).collect();
                let mut run = 1;
                for b in 1..=n {
                    if b < n && line[b] == line[b - 1] {
                        run += 1;
                    } else {
                        if run >= 5 {
                            p += run - 2;
                        }
                        run = 1;
                    }
                }
                for w in line.windows(11) {
                    if w == FINDER || w.iter().rev().eq(FINDER.iter()) {
                        p += 40;
                    }
                }
            }
        }
        for y in 0..n - 1 {
            for x in 0..n - 1 {
                let c = self.get(x, y);
                if c == self.get(x + 1, y) && c == self.get(x, y + 1) && c == self.get(x + 1, y + 1) {
                    p += 3;
                }
            }
        }
        let dark = self.dark.iter().filter(|&&d| d).count();
        let total = n * n;
        p + (dark * 20).abs_diff(total * 10).div_ceil(total).saturating_sub(1) * 10
    }
}

/// Centros de los patrones de alineación en cada eje (vacío en la versión 1).
fn align_positions(ver: usize) -> Vec<usize> {
    if ver == 1 {
        return vec![];
    }
    let n = ver / 7 + 2;
    let step = (ver * 8 + n * 3 + 5) / (n * 4 - 4) * 2;
    let size = ver * 4 + 17;
    let mut pos: Vec<usize> = (0..n - 1).map(|i| size - 7 - i * step).collect();
    pos.push(6);
    pos.reverse();
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elige_la_version_mas_pequena_y_rechaza_lo_que_no_cabe() {
        // Capacidad en modo byte con corrección M (tabla 7 de la norma): 14 bytes en la versión 1, 213 en la 10.
        assert_eq!(Qr::encode(&[b'a'; 14]).unwrap().size, 21);
        assert_eq!(Qr::encode(&[b'a'; 15]).unwrap().size, 25);
        assert_eq!(Qr::encode(&[b'a'; 213]).unwrap().size, 57);
        assert!(Qr::encode(&[b'a'; 214]).is_none());
    }

    #[test]
    fn la_alineacion_va_donde_dice_la_norma() {
        // Tabla E.1: versiones 2, 7 y 10.
        assert_eq!(align_positions(2), [6, 18]);
        assert_eq!(align_positions(7), [6, 22, 38]);
        assert_eq!(align_positions(10), [6, 28, 50]);
    }

    #[test]
    fn la_correccion_de_la_version_1_es_la_de_la_norma() {
        // Ejemplo del anexo I de ISO/IEC 18004 («01234567», versión 1-M): sus 16 bytes de datos y sus 10 de corrección.
        let data = [0x10, 0x20, 0x0C, 0x56, 0x61, 0x80, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11];
        assert_eq!(rs_remainder(&data, &rs_divisor(10)), [0xA5, 0x24, 0xD4, 0xC1, 0xED, 0x36, 0xC7, 0x87, 0x2C, 0x55]);
    }

    /// Guarda cada código en PNG y lo lee con `zbarimg`, si está instalado (en el CI no lo está y se salta).
    #[test]
    fn lo_lee_zbarimg() {
        if std::process::Command::new("zbarimg").arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("arusty-qr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("http://100.64.0.9:8765/?t={}", "cfdc9a2d".repeat(8));
        // De la versión 1 a la 10, y un texto que no es ASCII.
        for text in [1, 20, 40, 60, 90, 110, 140, 160, 190, 213].map(|n| "x".repeat(n)).into_iter().chain([url, "ñ€ ".repeat(30)]) {
            let qr = Qr::encode(text.as_bytes()).unwrap();
            let (scale, border) = (4, 4);
            let side = ((qr.size + 2 * border) * scale) as u32;
            let img = image::GrayImage::from_fn(side, side, |px, py| {
                let (x, y) = ((px as usize / scale).wrapping_sub(border), (py as usize / scale).wrapping_sub(border));
                image::Luma([if x < qr.size && y < qr.size && qr.dark(x, y) { 0 } else { 255 }])
            });
            let path = dir.join("qr.png");
            img.save(&path).unwrap();
            let out = std::process::Command::new("zbarimg").args(["--quiet", "--raw", "-Sbinary"]).arg(&path).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n'), text, "versión {}", (qr.size - 17) / 4);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
