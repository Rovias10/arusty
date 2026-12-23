//! Adjuntos del chat: imágenes pegadas (`Ctrl+V`) y ficheros arrastrados. Sin egui salvo `ColorImage`.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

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

/// Una imagen adjunta, ya codificada: los bytes que se envían, su tipo (`image/png`, `image/jpeg`) y su miniatura.
pub struct Pasted {
    pub data: Vec<u8>,
    pub media_type: &'static str,
    pub thumb: egui::ColorImage,
}

/// Carpeta donde se guardan las imágenes de los transcripts para pintarlas en el chat: `~/.cache/arusty/imagenes`.
pub fn image_cache_dir() -> Option<PathBuf> {
    crate::live::before_dir().and_then(|d| Some(d.parent()?.join("imagenes")))
}

/// Guarda en `dir` una imagen en base64 de un mensaje (`media_type` `image/png`, `image/jpeg`…) y devuelve su ruta.
/// El nombre sale de su contenido: la misma imagen no se escribe dos veces. `None` si no es base64 o no se escribe.
pub fn cache_image(dir: &std::path::Path, b64: &str, media_type: &str) -> Option<PathBuf> {
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    // FNV-1a de 64 bits: el mismo contenido da el mismo nombre siempre, también tras cambiar de versión de Rust
    // (el algoritmo de `DefaultHasher` no está garantizado).
    let h = data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3));
    let ext = match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "img",
    };
    let path = dir.join(format!("{h:016x}.{ext}"));
    if !path.exists() {
        std::fs::create_dir_all(dir).ok()?;
        // A un temporal y después `rename`: un cierre a mitad no deja una imagen a medias con el nombre final.
        let tmp = dir.join(format!("{h:016x}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, &data).ok()?;
        std::fs::rename(&tmp, &path).ok()?;
    }
    Some(path)
}

/// Borra de `dir` las imágenes de más de `max_age`: se vuelven a copiar si se abre otra vez su sesión.
pub fn prune_images(dir: &std::path::Path, max_age: std::time::Duration, now: std::time::SystemTime) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > max_age));
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Rutas de ficheros que existen si todo `text` son ficheros, uno por línea: URIs `file://` (lo que pega Dolphin al
/// copiar ficheros) o rutas absolutas. Si alguna línea no lo es, `text` es texto normal y no hay rutas.
pub fn pasted_paths(text: &str) -> Vec<PathBuf> {
    let mut paths = vec![];
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let path = match line.strip_prefix("file://") {
            Some(uri) => {
PathBuf::from(crate::plataforma::os_string_from_bytes(percent_decode(uri)))
            }
            None if Path::new(line).is_absolute() => PathBuf::from(line),
            None => return vec![],
        };
        // Lo pegado puede venir de un programa (OSC 52): una ruta de red no se mira en disco.
        if !crate::plataforma::may_check_on_disk(&path) || !path.exists() {
            return vec![];
        }
        paths.push(path);
    }
    paths
}

/// `%20` y demás escapes de una URI, a bytes.
fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// El tipo de imagen que se envía tal cual a Claude según la extensión: PNG o JPEG. Otro fichero va como `@ruta`.
pub fn image_media(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        _ => None,
    }
}

/// Una imagen PNG o JPEG desde un fichero, con su miniatura. `None` si no se lee o no es una de esas. Lee disco: va
/// en un hilo.
pub fn load_image_file(path: &std::path::Path) -> Option<Pasted> {
    let media_type = image_media(path)?;
    // Una imagen de más de `IMAGE_FILE_MAX` no se carga: no cabría en un mensaje y ocuparía memoria.
    let data = crate::viewer::read_up_to(path, IMAGE_FILE_MAX).ok()?;
    let thumb = thumbnail(&image::load_from_memory(&data).ok()?.to_rgba8());
    Some(Pasted { data, media_type, thumb })
}

/// Tamaño máximo de una imagen adjunta desde un fichero.
const IMAGE_FILE_MAX: u64 = 30 * 1024 * 1024;

/// Miniatura de una imagen: cabe en `THUMB_W_MAX`×`THUMB_H` (una captura muy ancha y baja también se reduce).
fn thumbnail(rgba: &image::RgbaImage) -> egui::ColorImage {
    let (w, h) = (rgba.width(), rgba.height());
    let scale = (THUMB_W_MAX as f32 / w.max(1) as f32).min(THUMB_H as f32 / h.max(1) as f32).min(1.0);
    let small = image::imageops::thumbnail(rgba, ((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
    egui::ColorImage::from_rgba_unmultiplied([small.width() as usize, small.height() as usize], small.as_raw())
}

/// Codifica en PNG una imagen del portapapeles y hace su miniatura (`THUMB_H` de alto como mucho). Tarda: va en un hilo.
pub fn encode(img: &egui::ColorImage) -> Option<Pasted> {
    let [w, h] = img.resolution();
    // Los píxeles de egui van premultiplicados; una captura es opaca y queda igual.
    let rgba = image::RgbaImage::from_raw(w as u32, h as u32, img.as_raw().to_vec())?;
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(Pasted { thumb: thumbnail(&rgba), data: png, media_type: "image/png" })
}

/// `@ruta` para Claude Code; con espacios, `@"ruta"`, que es como la reconoce (sin comillas cortaría en el espacio).
pub fn mention(path: &str) -> String {
    if path.contains(char::is_whitespace) { format!("@\"{path}\"") } else { format!("@{path}") }
}

/// Contenido de un mensaje con adjuntos: primero el texto, con una línea `@ruta` por fichero delante, y después un
/// bloque `image` en base64 por imagen.
pub fn blocks(text: &str, images: &[(Vec<u8>, &str)], files: &[PathBuf]) -> Value {
    use base64::Engine;
    let mut lines: Vec<String> = files.iter().map(|f| mention(&f.display().to_string())).collect();
    if !text.trim().is_empty() {
        lines.push(text.to_string());
    }
    let mut out = vec![json!({"type": "text", "text": lines.join("\n")})];
    for (bytes, media_type) in images {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        out.push(json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}));
    }
    Value::Array(out)
}

/// Ficheros del proyecto para el menú `@`, relativos a `root`: los de `git ls-files` (seguidos y sin seguir, sin los
/// ignorados) o, fuera de git, un recorrido que salta `.git`, `target` y `node_modules`. Como mucho `limit`. Lee disco:
/// va en un hilo.
pub fn project_files(root: &std::path::Path, limit: usize) -> Vec<String> {
    // La config del repo puede venir de otro (un clon): `core.fsmonitor` ejecutaría un programa suyo con `ls-files`.
    // Se anula en la línea de órdenes, que manda sobre la del repo.
    let git = crate::plataforma::no_window(&mut std::process::Command::new("git"))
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

    #[cfg(unix)]
    #[test]
    fn la_config_del_repo_no_ejecuta_nada() {
        // Un repo clonado de otro puede traer en .git/config un fsmonitor: git lo ejecutaría con ls-files.
        let dir = std::env::temp_dir().join(format!("arusty-fsmonitor-{}", std::process::id()));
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
        let items: Vec<String> = ["src/mapa.rs", "docs/app.md", "crates/arusty/src/app.rs", "README"].map(String::from).into();
        assert_eq!(filter(&items, "ap", 10), ["docs/app.md", "crates/arusty/src/app.rs", "src/mapa.rs"], "primero los nombres que empiezan así");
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
    fn imagen_del_transcript_a_la_cache() {
        let dir = std::env::temp_dir().join(format!("arusty-cache-img-{}", std::process::id()));
        let p = cache_image(&dir, "AQI=", "image/png").unwrap();
        assert_eq!(p.extension().unwrap(), "png");
        assert_eq!(std::fs::read(&p).unwrap(), [1, 2]);
        assert_eq!(cache_image(&dir, "AQI=", "image/png").unwrap(), p, "la misma imagen, el mismo fichero");
        assert_eq!(p.file_name().unwrap(), "082f2407b4e8902a.png", "nombre estable entre versiones de Rust (FNV-1a de 64 bits)");
        assert_eq!(cache_image(&dir, "AQI=", "image/jpeg").unwrap().extension().unwrap(), "jpg");
        assert!(cache_image(&dir, "no es base64!", "image/png").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn la_cache_de_imagenes_se_limpia_por_fecha() {
        let dir = std::env::temp_dir().join(format!("arusty-prune-img-{}", std::process::id()));
        let p = cache_image(&dir, "AQI=", "image/png").unwrap();
        let now = std::time::SystemTime::now();
        prune_images(&dir, std::time::Duration::from_secs(3600), now);
        assert!(p.exists(), "reciente: se queda");
        prune_images(&dir, std::time::Duration::from_secs(3600), now + std::time::Duration::from_secs(7200));
        assert!(!p.exists(), "vieja: se borra");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// En Windows, un texto pegado con una ruta de red no llega a `exists()` (ver `plataforma::may_check_on_disk`).
    #[cfg(windows)]
    #[test]
    fn en_windows_no_mira_rutas_de_red_pegadas() {
        let device = crate::plataforma::tests::device_path(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml").as_path());
        assert!(Path::new(&device).exists(), "{device}");
        for text in [device.as_str(), r"\\servidor\x\a.txt", "file:////servidor/x/a.txt"] {
            assert!(pasted_paths(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn ficheros_copiados_y_pegados() {
        let dir = std::env::temp_dir().join(format!("arusty-pegar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a b.txt"), dir.join("c.png"));
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "x").unwrap();
        let uris = format!("file://{}\r\nfile://{}\n", a.display().to_string().replace(' ', "%20"), b.display());
        assert_eq!(pasted_paths(&uris), [a.clone(), b.clone()], "lo que pega Dolphin: URIs con %20");
        assert_eq!(pasted_paths(&a.display().to_string()), std::slice::from_ref(&a), "una ruta absoluta también");
        assert!(pasted_paths("hola").is_empty());
        assert!(pasted_paths(&format!("file://{}\nhola", b.display())).is_empty(), "si una línea no es un fichero, es texto");
        assert!(pasted_paths("file:///no/existe.txt").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn una_imagen_desde_un_fichero() {
        let dir = std::env::temp_dir().join(format!("arusty-img-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.jpg");
        image::RgbImage::new(300, 200).save(&p).unwrap();
        let img = load_image_file(&p).unwrap();
        assert_eq!(img.media_type, "image/jpeg");
        assert_eq!(img.data, std::fs::read(&p).unwrap(), "se envía el fichero tal cual");
        assert!(img.thumb.resolution()[1] as u32 <= THUMB_H);
        assert!(load_image_file(&dir.join("no-existe.png")).is_none());
        // Una tubería (o `/dev/zero`) con nombre de imagen no se lee: no acabaría nunca.
        #[cfg(unix)]
        {
            let pipe = dir.join("tuberia.png");
            assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || tx.send(load_image_file(&pipe).is_none()));
            assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bloques_de_un_mensaje_con_adjuntos() {
        let b = blocks("hola", &[(vec![1, 2], "image/png")], &[]);
        assert_eq!(b.as_array().unwrap().len(), 2);
        assert_eq!(b[1], json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AQI="}}));
        assert_eq!(blocks("x", &[], &["/a/b.rs".into()])[0]["text"], "@/a/b.rs\nx");
        assert_eq!(blocks("", &[], &["/a/b.rs".into()])[0]["text"], "@/a/b.rs", "sin texto, solo las rutas");
        assert_eq!(blocks("", &[], &["/a/Mi fichero.rs".into()])[0]["text"], "@\"/a/Mi fichero.rs\"", "con espacios, entre comillas");
    }

    #[test]
    fn imagen_pegada_a_png_y_miniatura() {
        let img = egui::ColorImage::new([400, 300], vec![egui::Color32::RED; 400 * 300]);
        let p = encode(&img).unwrap();
        let back = image::load_from_memory(&p.data).unwrap();
        assert_eq!(p.media_type, "image/png");
        assert_eq!((back.width(), back.height()), (400, 300));
        assert!(p.thumb.resolution()[1] as u32 <= THUMB_H && p.thumb.resolution()[0] > 0, "{:?}", p.thumb.resolution());
    }
}
