//! Adjuntos del chat: imágenes pegadas (`Ctrl+V`) y ficheros arrastrados. Sin egui salvo `ColorImage`.

use serde_json::{Value, json};
use std::path::PathBuf;

/// Alto máximo de una miniatura, en píxeles.
pub const THUMB_H: u32 = 96;

/// Ancho máximo de una miniatura: una captura muy ancha y baja no puede dar una textura enorme.
pub const THUMB_W_MAX: u32 = 4 * THUMB_H;

/// Tamaño de `w`×`h` reducido para caber en `max` por lado, conservando la proporción (como mínimo 1 px).
pub fn fit_within(w: u32, h: u32, max: u32) -> (u32, u32) {
    if w <= max && h <= max {
        return (w, h);
    }
    let (w64, h64, m) = (w as u64, h as u64, max as u64);
    if w >= h { (max, ((h64 * m) / w64).max(1) as u32) } else { (((w64 * m) / h64).max(1) as u32, max) }
}

/// Una imagen pegada, ya codificada: el PNG que se envía y su miniatura.
pub struct Pasted {
    pub png: Vec<u8>,
    pub thumb: egui::ColorImage,
}

/// Codifica en PNG una imagen del portapapeles y hace su miniatura (`THUMB_H` de alto como mucho). Tarda: va en un hilo.
pub fn encode(img: &egui::ColorImage) -> Option<Pasted> {
    let [w, h] = img.resolution();
    // Los píxeles de egui van premultiplicados; una captura es opaca y queda igual.
    let rgba = image::RgbaImage::from_raw(w as u32, h as u32, img.as_raw().to_vec())?;
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    // Cabe en `THUMB_W_MAX`×`THUMB_H`: una captura muy ancha y baja también se reduce.
    let scale = (THUMB_W_MAX as f32 / w.max(1) as f32).min(THUMB_H as f32 / h.max(1) as f32).min(1.0);
    let (tw, th) = (((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
    let small = if scale < 1.0 { image::imageops::thumbnail(&rgba, tw, th) } else { rgba };
    let thumb = egui::ColorImage::from_rgba_unmultiplied([small.width() as usize, small.height() as usize], small.as_raw());
    Some(Pasted { png, thumb })
}

/// Contenido de un mensaje con adjuntos: primero el texto, con una línea `@ruta` por fichero delante, y después un
/// bloque `image` en base64 por imagen.
pub fn blocks(text: &str, images: &[Vec<u8>], files: &[PathBuf]) -> Value {
    use base64::Engine;
    let mut lines: Vec<String> = files.iter().map(|f| format!("@{}", f.display())).collect();
    if !text.trim().is_empty() {
        lines.push(text.to_string());
    }
    let mut out = vec![json!({"type": "text", "text": lines.join("\n")})];
    for png in images {
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        out.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}}));
    }
    Value::Array(out)
}

/// Ficheros del proyecto para el menú `@`, relativos a `root`: los de `git ls-files` (seguidos y sin seguir, sin los
/// ignorados) o, fuera de git, un recorrido que salta `.git`, `target` y `node_modules`. Como mucho `limit`. Lee disco:
/// va en un hilo.
pub fn project_files(root: &std::path::Path, limit: usize) -> Vec<String> {
    // La config del repo puede venir de otro (un clon): `core.fsmonitor` ejecutaría un programa suyo con `ls-files`.
    // Se anula en la línea de órdenes, que manda sobre la del repo.
    let git = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "ls-files", "-co", "--exclude-standard", "-z"])
        .output();
    if let Some(out) = git.ok().filter(|o| o.status.success()) {
        return out.stdout.split(|&b| b == 0).filter(|f| !f.is_empty()).take(limit).map(|f| String::from_utf8_lossy(f).into_owned()).collect();
    }
    let mut files = vec![];
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if files.len() >= limit {
                return files;
            }
            let path = entry.path();
            let name = entry.file_name();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if !matches!(name.to_str(), Some(".git" | "target" | "node_modules")) {
                    dirs.push(path);
                }
            } else if let Ok(rel) = path.strip_prefix(root) {
                files.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    files
}

/// La palabra que empieza por `@` (o por `/` al principio del mensaje) y acaba en `cursor` (byte): su marca y su tramo.
pub fn word_at(text: &str, cursor: usize) -> Option<(char, std::ops::Range<usize>)> {
    let before = text.get(..cursor)?;
    let start = before.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
    match before[start..].chars().next()? {
        '@' => Some(('@', start..cursor)),
        '/' if start == 0 => Some(('/', 0..cursor)),
        _ => None,
    }
}

/// Los `n` primeros de `items` que contienen `query` (sin distinguir mayúsculas); antes los que empiezan por él o cuyo
/// nombre de fichero empieza por él.
pub fn filter<'a>(items: &'a [String], query: &str, n: usize) -> Vec<&'a str> {
    let q = query.to_lowercase();
    let mut found: Vec<(u8, &str)> = items
        .iter()
        .filter_map(|item| {
            let low = item.to_lowercase();
            let name = low.rsplit('/').next().unwrap_or(&low);
            let rank = if name.starts_with(&q) { 0 } else if low.starts_with(&q) { 1 } else if low.contains(&q) { 2 } else { return None };
            Some((rank, item.as_str()))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().take(n).map(|(_, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palabra_bajo_el_cursor() {
        assert_eq!(word_at("mira @src/ap", 12), Some(('@', 5..12)));
        assert_eq!(word_at("a b", 1), None);
        assert_eq!(word_at("/comp", 5), Some(('/', 0..5)));
        assert_eq!(word_at("hola /comp", 10), None, "una orden solo va al principio del mensaje");
        assert_eq!(word_at("ñ @é", 6), Some(('@', 3..6)), "tramos en bytes");
        assert_eq!(word_at("correo@x", 8), None, "la @ tiene que empezar la palabra");
    }

    #[test]
    fn ficheros_del_proyecto() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let files = project_files(&repo, 100_000);
        assert!(files.iter().any(|f| f == "Cargo.toml"), "{:?}", &files[..files.len().min(5)]);
        assert!(!files.iter().any(|f| f.starts_with("target/")), "sin lo ignorado");
        assert_eq!(project_files(&repo, 3).len(), 3);
    }

    #[test]
    fn la_config_del_repo_no_ejecuta_nada() {
        // Un repo clonado de otro puede traer en .git/config un fsmonitor: git lo ejecutaría con ls-files.
        let dir = std::env::temp_dir().join(format!("oxido-fsmonitor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap();
        git(&["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let mark = dir.join("ejecutado");
        git(&["config", "core.fsmonitor", &format!("touch {}; false", mark.display())]);
        let files = project_files(&dir, 100);
        assert!(!mark.exists(), "el fsmonitor del repo se ejecutó");
        assert!(files.iter().any(|f| f == "a.txt"), "{files:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filtrar_ficheros() {
        let items: Vec<String> = ["src/mapa.rs", "docs/app.md", "crates/oxido/src/app.rs", "README"].map(String::from).into();
        assert_eq!(filter(&items, "ap", 10), ["docs/app.md", "crates/oxido/src/app.rs", "src/mapa.rs"], "primero los nombres que empiezan así");
        assert_eq!(filter(&items, "readme", 10), ["README"], "sin distinguir mayúsculas");
        assert_eq!(filter(&items, "a", 1).len(), 1);
    }

    #[test]
    fn una_imagen_muy_ancha_tiene_miniatura_pequena() {
        let img = egui::ColorImage::new([10_000, 50], vec![egui::Color32::RED; 10_000 * 50]);
        let p = encode(&img).unwrap();
        let [w, h] = p.thumb.resolution();
        assert!(w as u32 <= THUMB_W_MAX && h as u32 <= THUMB_H, "{w}x{h}");
    }

    #[test]
    fn cabe_en_la_textura() {
        assert_eq!(fit_within(1920, 15_000, 8192), (1048, 8192));
        assert_eq!(fit_within(800, 600, 8192), (800, 600));
        assert_eq!(fit_within(20_000, 10, 8192), (8192, 4));
    }

    #[test]
    fn bloques_de_un_mensaje_con_adjuntos() {
        let b = blocks("hola", &[vec![1, 2]], &[]);
        assert_eq!(b.as_array().unwrap().len(), 2);
        assert_eq!(b[1], json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AQI="}}));
        assert_eq!(blocks("x", &[], &["/a/b.rs".into()])[0]["text"], "@/a/b.rs\nx");
        assert_eq!(blocks("", &[], &["/a/b.rs".into()])[0]["text"], "@/a/b.rs", "sin texto, solo las rutas");
    }

    #[test]
    fn imagen_pegada_a_png_y_miniatura() {
        let img = egui::ColorImage::new([400, 300], vec![egui::Color32::RED; 400 * 300]);
        let p = encode(&img).unwrap();
        let back = image::load_from_memory(&p.png).unwrap();
        assert_eq!((back.width(), back.height()), (400, 300));
        assert!(p.thumb.resolution()[1] as u32 <= THUMB_H && p.thumb.resolution()[0] > 0, "{:?}", p.thumb.resolution());
    }
}
