//! `marcas`: flechas, recuadros y números sobre una captura, con su leyenda. La imagen es una que ya está en la conversación (la
//! última, si no se dice cuál) o un fichero de la carpeta de la sesión; se busca y se lee en un hilo (`load`), y en la GPU quedan
//! `KEEP`. Las coordenadas van en tanto por ciento o en píxeles y se recortan a la imagen.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use egui::{Align, Pos2, Rect, Vec2, pos2, vec2};

use crate::figure::{Hit, Ink, Pen, Prim, SMALLER, Scene, Tone, key, label};

const MAX_MARKS: usize = 30;
/// Texturas que se guardan, de `W`×`H` píxeles como mucho: unos 15 MB en total.
const KEEP: usize = 4;
const W: u32 = 1200;
const H: u32 = 800;
/// Alto en pantalla.
const MAX_H: f32 = 420.0;
/// Lo que puede ocupar una imagen al leerla.
const MAX_ALLOC: u64 = 200 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    Point(Pos2),
    Zone(Rect),
    Arrow(Pos2, Pos2),
}

/// En qué van los números de una marca.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Unit {
    Percent,
    /// De 0 a 1.
    Share,
    Pixels,
}

#[derive(Clone, Debug, PartialEq)]
struct Mark {
    place: Place,
    unit: Unit,
    text: String,
}

#[derive(Debug, Default, PartialEq)]
struct Sheet {
    title: String,
    /// La ruta o el número; vacío, la última imagen de la conversación.
    image: String,
    marks: Vec<Mark>,
}

/// Los números de `t`, sin contar lo que no lo es.
fn numbers(t: &str) -> Vec<f32> {
    t.split(|c: char| !c.is_ascii_digit() && c != '.').filter_map(|n| n.trim_matches('.').parse().ok()).collect()
}

/// Dónde va una marca: `40%,20%`, `10%,10% 30%x15%` (esquina y tamaño), `10,10 200,80` (dos esquinas) o `10%,80% > 50%,40%`.
fn placed(t: &str) -> Option<(Place, Unit)> {
    let t = key(t).replace('×', "x");
    // `1.`, `caja` o `flecha` delante no dicen nada que no digan los números.
    let t = t.trim_start_matches(|c: char| c.is_alphabetic() || c.is_whitespace() || c == ':');
    let t = match t.split_once(['.', ')']) {
        Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && rest.starts_with(' ') => rest,
        _ => t,
    };
    let n = numbers(t);
    let arrow = t.contains(['>', '→']);
    let unit = if t.contains('%') {
        Unit::Percent
    } else if t.contains('.') && n.iter().all(|v| *v <= 1.0) {
        Unit::Share
    } else {
        Unit::Pixels
    };
    let place = match n[..] {
        [x, y] if !arrow => Place::Point(pos2(x, y)),
        [x, y, a, b] if arrow => Place::Arrow(pos2(x, y), pos2(a, b)),
        [x, y, w, h] if t.contains('x') => Place::Zone(Rect::from_min_size(pos2(x, y), vec2(w, h))),
        [x, y, a, b] => Place::Zone(Rect::from_two_pos(pos2(x, y), pos2(a, b))),
        _ => return None,
    };
    n.iter().all(|v| v.is_finite()).then_some((place, unit))
}

fn parse(text: &str) -> Option<Sheet> {
    let mut out = Sheet::default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some((k, v)) = line.split_once(':') {
            match key(k).as_str() {
                "titulo" | "title" => {
                    out.title = label(v);
                    continue;
                }
                "imagen" | "image" | "captura" | "img" => {
                    out.image = v.trim().trim_matches(['`', '"', '<', '>']).to_string();
                    continue;
                }
                _ => {}
            }
        }
        if let Some(t) = line.strip_prefix('#') {
            out.title = label(t.trim_start_matches('#'));
            continue;
        }
        let bare = line.trim_start_matches(['-', '*', '•', ' ']);
        let (at, said) = [" | ", "|", " — ", " - ", ": "].iter().find_map(|s| bare.split_once(s))?;
        let (place, unit) = placed(at)?;
        // Claude suele escribir también el número: ya lo lleva la marca.
        let said = said.trim_start_matches(['|', ' ']);
        let said = said.strip_prefix(&format!("{}. ", out.marks.len() + 1)).unwrap_or(said);
        out.marks.push(Mark { place, unit, text: label(said) });
        if out.marks.len() > MAX_MARKS {
            return None;
        }
    }
    (!out.marks.is_empty() && out.image.len() < 1024).then_some(out)
}

impl Mark {
    /// Dónde va en una imagen de `full` píxeles, de 0 a 1 y sin salirse. Una zona que queda en nada es un punto.
    fn inside(&self, full: Vec2) -> Place {
        let k = match self.unit {
            Unit::Percent => Vec2::splat(100.0),
            Unit::Share => Vec2::splat(1.0),
            Unit::Pixels => full.max(Vec2::splat(1.0)),
        };
        let p = |q: Pos2| pos2((q.x / k.x).clamp(0.0, 1.0), (q.y / k.y).clamp(0.0, 1.0));
        match self.place {
            Place::Point(a) => Place::Point(p(a)),
            Place::Arrow(a, b) if p(a).distance(p(b)) < 0.01 => Place::Point(p(b)),
            Place::Arrow(a, b) => Place::Arrow(p(a), p(b)),
            Place::Zone(r) => {
                let r = Rect::from_min_max(p(r.min), p(r.max));
                if r.width() < 0.004 || r.height() < 0.004 { Place::Point(r.center()) } else { Place::Zone(r) }
            }
        }
    }
}

/// Las imágenes de `text`, un mensaje del usuario: las rutas de `![…](ruta)`, en orden. No mira el disco: quien las lee comprueba
/// dónde están (`allowed`).
pub fn images_in(text: &str) -> Vec<PathBuf> {
    text.split("](").skip(1).filter_map(|t| t.split_once(')')).map(|(p, _)| PathBuf::from(p)).filter(|p| p.is_absolute() && crate::plataforma::may_check_on_disk(p) && p.extension().is_some_and(|e| crate::picture::is_image(&e.to_string_lossy()))).collect()
}

struct Loaded {
    image: egui::ColorImage,
    full: [u32; 2],
    path: PathBuf,
}

/// Busca y lee la imagen que pide `spec`. `shown`: las de la conversación, de la más vieja a la más nueva. Mira el disco: en un hilo.
/// `kept`: la carpeta donde Arusty guarda las imágenes pegadas (`attach::image_cache_dir`).
fn load(spec: &str, cwd: &Path, kept: &Path, shown: &[PathBuf]) -> Result<Loaded, String> {
    let path = allowed(&find(spec, cwd, shown)?, cwd, kept, shown)?;
    let bytes = crate::viewer::read_up_to(&path, 30 << 20).map_err(|_| "La imagen no se puede leer o pesa demasiado.")?;
    let (image, full) = crate::picture::reduced(&bytes, W, H, MAX_ALLOC)?;
    Ok(Loaded { image, full, path })
}

fn find(spec: &str, cwd: &Path, shown: &[PathBuf]) -> Result<PathBuf, String> {
    let none = "En esta conversación aún no hay ninguna imagen.";
    if spec.is_empty() || matches!(key(spec).as_str(), "ultima" | "la ultima" | "last") {
        return shown.last().cloned().ok_or(none.into());
    }
    if let Ok(n) = spec.parse::<usize>() {
        return n.checked_sub(1).and_then(|n| shown.get(n)).cloned().ok_or(if shown.is_empty() { none.into() } else { format!("En esta conversación hay {} imágenes.", shown.len()) });
    }
    if !crate::plataforma::may_check_on_disk(Path::new(spec)) {
        return Err("Esa ruta es de otro equipo.".into());
    }
    Ok(cwd.join(spec))
}

/// `path` con sus enlaces resueltos, si está en la carpeta de la sesión o es una imagen pegada en esta conversación: que un mensaje
/// nombre una ruta no basta para abrirla.
fn allowed(path: &Path, cwd: &Path, kept: &Path, shown: &[PathBuf]) -> Result<PathBuf, String> {
    let real = path.canonicalize().map_err(|_| format!("No está la imagen {}.", label(&path.file_name().unwrap_or_default().to_string_lossy())))?;
    let inside = |dir: &Path| dir.canonicalize().is_ok_and(|d| real.starts_with(d));
    let pasted = || inside(kept) && shown.iter().any(|s| s.canonicalize().is_ok_and(|s| s == real));
    if inside(cwd) || pasted() {
        Ok(real)
    } else {
        Err("Esa imagen no es de esta conversación ni de la carpeta de la sesión.".into())
    }
}

enum Slot {
    Waiting(Receiver<Result<Loaded, String>>),
    Ready(egui::TextureHandle, [u32; 2], PathBuf),
    Failed(String),
}

/// Las imágenes leídas, en la memoria de egui: su clave, cuándo se vieron por última vez y cómo están.
type Shelf = Arc<Mutex<Vec<(u64, u64, Slot)>>>;

/// El dibujo de `text` en el ancho de `ui`, o por qué no se puede. `None`: no se entiende y sale como código.
pub fn cached(ui: &egui::Ui, id: egui::Id, text: &str, cwd: &Path, shown: &[PathBuf], size: f32) -> Option<Result<Arc<Scene>, String>> {
    use std::hash::{Hash, Hasher};
    let image = {
        let sheet = crate::figure::memo(ui, id.with("hoja"), text, 0.0, |_| parse(text))?;
        sheet.image.clone()
    };
    let mut h = std::hash::DefaultHasher::new();
    // Las de detrás no cambian cuál es la suya: la lista es la que había al escribir el mensaje.
    (&image, cwd, shown).hash(&mut h);
    let want = h.finish();
    let shelf = ui.data_mut(|d| d.get_temp_mut_or_default::<Shelf>(egui::Id::unique("marcas")).clone());
    let mut shelf = shelf.lock().unwrap_or_else(|e| e.into_inner());
    let frame = ui.ctx().cumulative_frame_nr();
    let k = shelf.iter().position(|s| s.0 == want).unwrap_or_else(|| {
        let (tx, rx) = channel();
        let (wake, spec, cwd, shown) = (crate::mockup::waker(ui.ctx()), image.clone(), cwd.to_path_buf(), shown.to_vec());
        let run = std::thread::Builder::new().name("arusty-marcas".into()).spawn(move || {
            let kept = crate::attach::image_cache_dir().unwrap_or_default();
            let _ = tx.send(load(&spec, &cwd, &kept, &shown));
            crate::plataforma::trim_memory();
            wake();
        });
        shelf.push((want, frame, if run.is_ok() { Slot::Waiting(rx) } else { Slot::Failed("La imagen no se puede leer.".into()) }));
        shelf.len() - 1
    });
    shelf[k].1 = frame;
    if let Slot::Waiting(rx) = &shelf[k].2
        && let Ok(r) = rx.try_recv()
    {
        shelf[k].2 = match r {
            Ok(l) => Slot::Ready(ui.ctx().load_texture("marcas", l.image, egui::TextureOptions::LINEAR), l.full, l.path),
            Err(e) => Slot::Failed(e),
        };
    }
    let out = match &shelf[k].2 {
        Slot::Waiting(_) => Err("Abriendo la imagen…".to_string()),
        Slot::Failed(e) => Err(e.clone()),
        Slot::Ready(tex, full, path) => {
            let (tex, full, path) = (tex.id(), *full, path.clone());
            Ok(crate::figure::memo(ui, id.with("marcas"), (text, tex), size, |avail| Some(scene(ui, &parse(text)?, (tex, full, &path), avail, size)))?)
        }
    };
    while shelf.len() > KEEP {
        let Some(old) = shelf.iter().enumerate().filter(|(_, s)| s.1 + 1 < frame).min_by_key(|(_, s)| s.1).map(|(i, _)| i) else { break };
        shelf.remove(old);
    }
    Some(out)
}

fn scene(ui: &egui::Ui, sheet: &Sheet, (tex, full, path): (egui::TextureId, [u32; 2], &Path), avail: f32, size: f32) -> Scene {
    let small = size * SMALLER;
    let color = Tone::Series(1);
    let full = vec2(full[0] as f32, full[1] as f32).max(Vec2::splat(1.0));
    let k = (avail / full.x).min(MAX_H / full.y).min(1.0);
    let mut pen = Pen::new(ui);
    let y = pen.title(&sheet.title, size, avail);
    let shown = (full * k).floor().max(Vec2::splat(1.0));
    let img = Rect::from_min_size(pos2(0.0, y), shown);
    pen.push(Prim::Image { rect: img, tex });
    let at = |p: Pos2| img.min + p.to_vec2() * shown;
    let side = (size * 1.6).round();
    // Los números no se tapan ni se salen de la imagen.
    let mut badges: Vec<Rect> = vec![];
    let mut badge = |want: Pos2| {
        let low = img.min + Vec2::splat(side / 2.0);
        let high = (img.max - Vec2::splat(side / 2.0)).max(low);
        let mut c = want.clamp(low, high);
        for step in 1..=8 {
            if !badges.iter().any(|b| b.intersects(Rect::from_center_size(c, Vec2::splat(side)))) {
                break;
            }
            c = (want + vec2(side * step as f32, 0.0)).clamp(low, high);
        }
        let r = Rect::from_center_size(c.round(), Vec2::splat(side));
        badges.push(r.shrink(1.0));
        r
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let pct = |p: Pos2| format!("{:.0} %, {:.0} %", p.x * 100.0, p.y * 100.0);
    let mut cites = vec![];
    for (n, m) in sheet.marks.iter().enumerate() {
        // Debajo, el mismo trazo más ancho y del fondo: se ve sobre cualquier imagen.
        let trace = |pen: &mut Pen, pts: Vec<Pos2>| {
            pen.push(Prim::Path { pts: pts.clone(), width: 6.0, tone: Tone::Bg });
            pen.push(Prim::Path { pts, width: 2.0, tone: color });
        };
        let (spot, hit, place) = match m.inside(full) {
            Place::Point(p) => (badge(at(p)), None, pct(p)),
            Place::Zone(z) => {
                let r = Rect::from_min_max(at(z.min), at(z.max));
                trace(&mut pen, vec![r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()]);
                (badge(r.left_top()), Some(r), format!("de {} a {}", pct(z.min), pct(z.max)))
            }
            Place::Arrow(a, b) => {
                let (from, to) = (at(a), at(b));
                let dir = (to - from).normalized();
                // La punta, con dos trazos: vale en cualquier dirección, también en la rejilla de «Píxel».
                let wing = |s: f32| to - dir * 11.0 + dir.rot90() * 7.0 * s;
                trace(&mut pen, vec![from, to]);
                trace(&mut pen, vec![wing(1.0), to, wing(-1.0)]);
                (badge(from), None, pct(b))
            }
        };
        pen.push(Prim::Box { rect: spot, fill: color, border: Tone::Bg });
        let t = format!("{}", n + 1);
        let h = pen.measure(&t, small, 60.0).y;
        pen.text(spot.center() - vec2(0.0, h / 2.0), &t, small, Tone::Dark, 60.0, Align::Center);
        let said = if m.text.is_empty() { String::new() } else { format!(": {}", m.text) };
        let cite = format!("marca {} de {name} ({place}){said}", n + 1);
        pen.scene.hits.push(Hit::new(spot, cite.clone(), m.text.clone()));
        if let Some(r) = hit {
            pen.scene.hits.push(Hit::new(r, cite.clone(), m.text.clone()));
        }
        cites.push(cite);
    }
    let mut y = img.bottom() + 10.0;
    let left = side + 10.0;
    for (n, m) in sheet.marks.iter().enumerate() {
        let spot = Rect::from_min_size(pos2(0.0, y), Vec2::splat(side));
        pen.push(Prim::Box { rect: spot, fill: color, border: Tone::Bg });
        let t = format!("{}", n + 1);
        let h = pen.measure(&t, small, 60.0).y;
        pen.text(spot.center() - vec2(0.0, h / 2.0), &t, small, Tone::Dark, 60.0, Align::Center);
        let text = if m.text.is_empty() { "Sin explicación" } else { &m.text };
        let th = pen.left(pos2(left, y + 2.0), text, size, Tone::Text, avail - left).y;
        let row = Rect::from_min_size(pos2(0.0, y), vec2(avail, side.max(th + 4.0)));
        pen.scene.hits.push(Hit::new(row, cites[n].clone(), ""));
        y = row.bottom() + 6.0;
    }
    let th = pen.left(pos2(0.0, y + 2.0), &name, small, Tone::Weak, avail).y;
    pen.scene.hits.push(Hit::new(Rect::from_min_size(pos2(0.0, y), vec2(avail, th + 4.0)), "", "").goes(path.display().to_string(), "Clic: abrir la imagen en el visor"));
    pen.done(vec2(avail, y + th + 4.0), format!("Marcas en {name}. {}", cites.join("; ")))
}

/// Lo que se ve mientras no hay imagen: por qué, con las mismas marcas en texto.
pub fn waiting(ui: &mut egui::Ui, ink: &Ink, why: &str, size: f32) {
    let g = crate::figure::left(ui, why, size, ink.weak, (ui.available_width() - 24.0).max(40.0));
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), (g.size().y + 32.0).max(72.0)), egui::Sense::hover());
    crate::figure::boxed(ui.painter(), ink, r, ink.bg, ink.border);
    ui.painter().galley((r.center() - g.size() / 2.0).round(), g, ink.weak);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &str) -> Place {
        let (place, unit) = placed(t).unwrap_or_else(|| panic!("{t}"));
        Mark { place, unit, text: String::new() }.inside(vec2(200.0, 100.0))
    }

    fn near(a: Place, b: Place) -> bool {
        let p = |a: Pos2, b: Pos2| a.distance(b) < 0.001;
        match (a, b) {
            (Place::Point(a), Place::Point(b)) => p(a, b),
            (Place::Zone(a), Place::Zone(b)) => p(a.min, b.min) && p(a.max, b.max),
            (Place::Arrow(a, c), Place::Arrow(b, d)) => p(a, b) && p(c, d),
            _ => false,
        }
    }

    #[test]
    fn coordenadas_como_las_escribe_claude() {
        let zone = |a: f32, b: f32, c: f32, d: f32| Place::Zone(Rect::from_min_max(pos2(a, b), pos2(c, d)));
        for (t, want) in [
            ("40%,20%", Place::Point(pos2(0.4, 0.2))),
            ("1. 40%, 20%", Place::Point(pos2(0.4, 0.2))),
            ("punto 80,20", Place::Point(pos2(0.4, 0.2))),
            ("0.4, 0.2", Place::Point(pos2(0.4, 0.2))),
            ("10%,10% 30%x20%", zone(0.1, 0.1, 0.4, 0.3)),
            ("caja 10%,10% 30%×20%", zone(0.1, 0.1, 0.4, 0.3)),
            ("20,10 60x20", zone(0.1, 0.1, 0.4, 0.3)),
            ("20,10 a 80,30", zone(0.1, 0.1, 0.4, 0.3)),
            ("flecha 10%,80% -> 50%,40%", Place::Arrow(pos2(0.1, 0.8), pos2(0.5, 0.4))),
            ("10%,80% → 50%,40%", Place::Arrow(pos2(0.1, 0.8), pos2(0.5, 0.4))),
            // Fuera de la imagen, se recorta.
            ("90%,90% 50%x50%", zone(0.9, 0.9, 1.0, 1.0)),
            ("900,900", Place::Point(pos2(1.0, 1.0))),
            ("150%,10% 20%x20%", Place::Point(pos2(1.0, 0.2))),
        ] {
            assert!(near(at(t), want), "{t}: {:?}", at(t));
        }
        for bad in ["", "hola", "40%", "1,2,3", "1,2,3,4,5", "NaN,3"] {
            assert!(placed(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn un_bloque_entero() {
        let s = parse("titulo: La pantalla\nimagen: `docs/a.png`\n10%,10% 30%x20% | La cabecera\n- 40%,50% | 2. **Guardar**\n").unwrap();
        assert_eq!((s.title.as_str(), s.image.as_str(), s.marks.len(), s.marks[1].text.as_str()), ("La pantalla", "docs/a.png", 2, "Guardar"));
        assert!(parse("imagen: a.png").is_none() && parse("hola | y adiós").is_none() && parse(&"1%,1% | x\n".repeat(MAX_MARKS + 1)).is_none());
    }

    #[test]
    fn solo_imagenes_de_la_conversacion_o_de_la_carpeta() {
        let dir = std::env::temp_dir().join(format!("arusty-marcas-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("dentro")).unwrap();
        std::fs::create_dir_all(dir.join("pegadas")).unwrap();
        let png = crate::picture::tests::png(40, 20);
        for f in ["dentro/a.png", "fuera.png", "pegadas/pegada.png", "pegadas/de-otra.png"] {
            std::fs::write(dir.join(f), &png).unwrap();
        }
        let (root, pasted) = (dir.join("dentro"), vec![dir.join("pegadas/pegada.png")]);
        let ok = |spec: &str, shown: &[PathBuf]| load(spec, &root, &dir.join("pegadas"), shown).map(|l| (l.full, l.path.file_name().unwrap().to_string_lossy().into_owned()));
        assert_eq!(ok("a.png", &[]), Ok(([40, 20], "a.png".into())));
        for last in ["", "última", "1"] {
            assert_eq!(ok(last, &pasted), Ok(([40, 20], "pegada.png".into())), "{last}");
        }
        assert!(ok("", &[]).unwrap_err().contains("aún no hay") && ok("2", &pasted).is_err());
        assert_eq!(ok(&pasted[0].display().to_string(), &pasted).unwrap().1, "pegada.png");
        // Una ruta en el texto de un mensaje no abre lo que hay en ella.
        assert!(ok("", &[dir.join("fuera.png")]).unwrap_err().contains("no es de esta conversación"));
        for out in ["../fuera.png".to_string(), dir.join("fuera.png").display().to_string(), dir.join("pegadas/de-otra.png").display().to_string()] {
            assert!(ok(&out, &pasted).unwrap_err().contains("no es de esta conversación"), "{out}");
        }
        assert!(ok("no.png", &[]).unwrap_err().contains("No está"));
        std::fs::write(root.join("mala.png"), "x").unwrap();
        assert!(ok("mala.png", &[]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Con cualquier imagen, ancho y marcas: ni pánico, ni nada fuera del ancho, y cada marca se puede citar.
    #[test]
    fn el_dibujo_cabe_siempre() {
        let long = "palabra-larguísima".repeat(20);
        let many: String = (0..30).map(|_| "50%,50% | x\n").collect();
        for text in ["40%,20% | x\n10%,10% 30%x20% | y\n1%,1% > 90%,90% | z\n5%,5% > 5%,5% | w".to_string(), format!("titulo: {long}\n1,1 9x9 | {long}"), many] {
            let sheet = parse(&text).unwrap();
            for full in [[0, 0], [1, 1], [1, 4000], [4000, 1], [1500, 900]] {
                for width in [160.0, 420.0, 1200.0] {
                    crate::figure::tests::frame(&egui::Context::default(), width, vec![], |ui| {
                        let s = scene(ui, &sheet, (egui::TextureId::User(1), full, Path::new("/tmp/a.png")), width, 12.0);
                        assert!(s.size.x <= width + 1.0 && s.size.y.is_finite(), "{full:?} {width}: {:?}", s.size);
                        assert!((0..sheet.marks.len()).all(|n| s.hits.iter().any(|h| h.cite.starts_with(&format!("marca {} de a.png (", n + 1)))));
                    });
                }
            }
        }
    }

    #[test]
    fn imagenes_de_un_mensaje() {
        if cfg!(unix) {
            assert!(images_in("![x](https://x/a.png) ![x](nada").is_empty());
            assert_eq!(images_in("mira\n\n![imagen](/tmp/a.png) y [x](/tmp/b.rs) ![b](c.png)"), [PathBuf::from("/tmp/a.png")]);
        }
    }

    /// En Windows, abrir una ruta de red manda la contraseña del usuario a ese equipo.
    #[cfg(windows)]
    #[test]
    fn en_windows_una_ruta_de_red_no_se_abre() {
        assert!(images_in("![x](\\\\malo\\c\\a.png) ![x](//malo/c/a.png) ![x](\\\\.\\pipe\\a.png)").is_empty());
        assert_eq!(images_in("![x](C:\\a.png)").len(), 1);
        assert!(find("\\\\malo\\c\\a.png", Path::new("C:\\"), &[]).is_err());
    }
}
