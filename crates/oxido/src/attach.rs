//! Adjuntos del chat: imágenes pegadas (`Ctrl+V`) y ficheros arrastrados. Sin egui salvo `ColorImage`.

use serde_json::{Value, json};
use std::path::PathBuf;

/// Alto máximo de una miniatura, en píxeles.
pub const THUMB_H: u32 = 96;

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
    let tw = (w as u32 * THUMB_H / h.max(1) as u32).max(1);
    let small = if h as u32 > THUMB_H { image::imageops::thumbnail(&rgba, tw, THUMB_H) } else { rgba };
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

#[cfg(test)]
mod tests {
    use super::*;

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
