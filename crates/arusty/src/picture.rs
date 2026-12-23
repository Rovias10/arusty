//! Imágenes del visor: se leen en un hilo con límites que se miran antes de decodificar, y se ven con zoom, arrastre y, si
//! son un GIF, animadas. Lo que se guarda en la GPU no pasa de `WHOLE_SIDE` por lado: al ampliar una imagen mayor, el trozo
//! que se ve se vuelve a leer del fichero con todo su detalle.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, channel, sync_channel};
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2, pos2, vec2};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader};

use crate::skins::Look;
use crate::themes::mix;
use crate::viewer::rgb;

/// Un fichero de imagen mayor no se lee.
pub const MAX_FILE: u64 = 64 << 20;
/// Memoria que puede ocupar una imagen al decodificarla: la del visor y la de una miniatura.
pub const MAX_ALLOC: u64 = 256 << 20;
/// Lado máximo de la textura de la imagen entera (9 MB) y de la del trozo con detalle. Con las dos a la vista, el visor no debe
/// pasar de sus 20 MB.
const WHOLE_SIDE: u32 = 1536;
const MAX_SIDE: u32 = 2048;
/// Un GIF solo se anima si su lienzo ocupa como mucho esto, y sus fotogramas se reducen a este lado.
const GIF_ALLOC: u64 = 32 << 20;
const GIF_SIDE: u32 = 1024;
/// Lo que dura un fotograma que no lo dice (o que dice menos de 20 ms), como en los navegadores.
const GIF_DEFAULT: Duration = Duration::from_millis(100);
/// Zoom máximo: píxeles de pantalla por píxel de la imagen.
const MAX_ZOOM: f32 = 32.0;
/// Lado de lo que se trata como un icono.
const ICON: f32 = 128.0;
/// Tiempo sin moverse antes de leer el trozo con detalle.
const DETAIL_REST: Duration = Duration::from_millis(150);

/// Lo que se dice de una imagen al pie.
#[derive(Clone, PartialEq, Debug)]
pub struct Info {
    pub format: &'static str,
    pub size: [u32; 2],
    pub bytes: u64,
    pub alpha: bool,
}

/// La extensión de `name` (en minúsculas) es de una imagen que el visor sabe enseñar.
pub fn is_image(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp")
}

/// `bytes` empieza como uno de los formatos que se leen.
pub fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    use ImageFormat::*;
    image::guess_format(bytes).ok().filter(|f| matches!(f, Png | Jpeg | WebP | Gif | Bmp))
}

/// Decodifica `bytes` si cabe en `max_alloc`. Las medidas salen de la cabecera, así que una imagen que promete miles de
/// millones de píxeles se rechaza sin reservar nada. Con la orientación que apuntó la cámara ya aplicada.
fn decode(bytes: &[u8], max_alloc: u64) -> Result<(DynamicImage, Info), String> {
    let format = format_of(bytes).ok_or("No es una imagen que se sepa leer.")?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| "El fichero está dañado o no se sabe leer.")?;
    let (w, h) = decoder.dimensions();
    if decoder.total_bytes().max(w as u64 * h as u64 * 4) > max_alloc {
        return Err(format!("Mide {w} × {h} píxeles: es demasiado grande para abrirla aquí."));
    }
    let alpha = decoder.color_type().has_alpha();
    let turn = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|_| "El fichero está dañado.")?;
    img.apply_orientation(turn);
    let format = match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::WebP => "WebP",
        ImageFormat::Gif => "GIF",
        _ => "BMP",
    };
    let info = Info { format, size: [img.width(), img.height()], bytes: bytes.len() as u64, alpha };
    Ok((img, info))
}

fn to_egui(img: DynamicImage) -> ColorImage {
    let rgba = img.into_rgba8();
    ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw())
}

/// `img` reducida para caber en `w`×`h`; una más pequeña se queda igual.
fn shrink(img: DynamicImage, w: u32, h: u32) -> DynamicImage {
    if img.width() <= w && img.height() <= h { img } else { img.resize(w, h, image::imageops::FilterType::Triangle) }
}

/// La miniatura de `bytes`, de `w`×`h` píxeles como mucho.
pub fn thumbnail(bytes: &[u8], w: u32, h: u32, max_alloc: u64) -> Option<ColorImage> {
    let (img, _) = decode(bytes, max_alloc).ok()?;
    if img.width() <= w && img.height() <= h {
        return Some(to_egui(img));
    }
    // Primero a brocha gorda, que es lo rápido, y el último paso con cuidado.
    let img = if img.width() > w * 4 && img.height() > h * 4 { img.thumbnail(w * 2, h * 2) } else { img };
    Some(to_egui(shrink(img, w, h)))
}

/// La imagen de `bytes` reducida a `w`×`h` píxeles como mucho, y lo que mide de verdad.
pub fn reduced(bytes: &[u8], w: u32, h: u32, max_alloc: u64) -> Result<(ColorImage, [u32; 2]), String> {
    let (img, info) = decode(bytes, max_alloc)?;
    Ok((to_egui(shrink(img, w, h)), info.size))
}

/// Trozo de una imagen con más detalle que su textura: qué rectángulo cubre (en píxeles de la imagen) y sus píxeles.
type Piece = (Rect, ColorImage);

/// Lee otra vez `path` y recorta `rect`, reducido por `scale` si se ve más pequeño que su tamaño real.
fn piece(path: &Path, rect: Rect, scale: f32) -> Option<Piece> {
    let bytes = crate::viewer::read_up_to(path, MAX_FILE).ok()?;
    let (img, _) = decode(&bytes, MAX_ALLOC).ok()?;
    let (x, y) = (rect.left() as u32, rect.top() as u32);
    let (w, h) = ((rect.width() as u32).min(img.width().checked_sub(x)?), (rect.height() as u32).min(img.height().checked_sub(y)?));
    let img = img.crop_imm(x, y, w, h);
    let k = scale.min(1.0).min(MAX_SIDE as f32 / w.max(h) as f32);
    let side = |n: u32| ((n as f32 * k).round() as u32).max(1);
    Some((Rect::from_min_size(pos2(x as f32, y as f32), vec2(w as f32, h as f32)), to_egui(shrink(img, side(w), side(h)))))
}

/// Un GIF en marcha. El hilo decodifica un fotograma por delante y espera a que se pinte: si nadie lo pinta, no gasta nada.
struct Player {
    frames: Receiver<(ColorImage, Duration)>,
    next: Option<Instant>,
}

impl Player {
    /// `None` si no es un GIF de más de un fotograma o si su lienzo es demasiado grande.
    fn new(bytes: Vec<u8>, info: &Info) -> Option<Player> {
        let [w, h] = info.size;
        if info.format != "GIF" || w as u64 * h as u64 * 4 > GIF_ALLOC || !has_two_frames(&bytes) {
            return None;
        }
        let (tx, frames) = sync_channel(1);
        std::thread::Builder::new().name("arusty-gif".into()).spawn(move || while play(&bytes, &tx) {}).ok()?;
        Some(Player { frames, next: None })
    }

    /// El fotograma que toca en `now`, si toca otro. Pide el frame en el que cambia.
    fn tick(&mut self, ctx: &egui::Context, now: Instant) -> Option<ColorImage> {
        let mut shown = None;
        if self.next.is_none_or(|t| now >= t) {
            match self.frames.try_recv() {
                Ok((img, lasts)) => {
                    self.next = Some(now + lasts);
                    shown = Some(img);
                }
                // El hilo va por detrás: se mira otra vez enseguida.
                Err(TryRecvError::Empty) => self.next = Some(now + Duration::from_millis(15)),
                Err(TryRecvError::Disconnected) => return None,
            }
        }
        if let Some(t) = self.next {
            ctx.request_repaint_after(t.saturating_duration_since(now));
        }
        shown
    }
}

fn gif_frames(bytes: &[u8]) -> Option<impl Iterator<Item = image::Frame>> {
    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
    let mut limits = image::Limits::default();
    // El lienzo, el fotograma y el que se está pintando.
    limits.max_alloc = Some(GIF_ALLOC * 4);
    decoder.set_limits(limits).ok()?;
    // Uno dañado acaba la vuelta: se repite lo que se pudo leer.
    Some(decoder.into_frames().map_while(Result::ok))
}

fn has_two_frames(bytes: &[u8]) -> bool {
    gif_frames(bytes).is_some_and(|f| f.take(2).count() == 2)
}

/// Una vuelta entera del GIF. `false` si ya no lo mira nadie o no hay nada que enseñar.
fn play(bytes: &[u8], tx: &SyncSender<(ColorImage, Duration)>) -> bool {
    let mut any = false;
    for f in gif_frames(bytes).into_iter().flatten() {
        any = true;
        let lasts = Some(Duration::from(f.delay())).filter(|d| *d >= Duration::from_millis(20)).unwrap_or(GIF_DEFAULT);
        let img = DynamicImage::from(f.into_buffer());
        let img = if img.width().max(img.height()) > GIF_SIDE { img.thumbnail(GIF_SIDE, GIF_SIDE) } else { img };
        if tx.send((to_egui(img), lasts)).is_err() {
            return false;
        }
    }
    any
}

/// Cómo se mira la imagen. `scale`: píxeles de pantalla por píxel de la imagen (`None`: ajustada al hueco). `center`: el
/// punto de la imagen que queda en el centro del hueco.
#[derive(Clone, Copy, PartialEq, Debug)]
struct View {
    scale: Option<f32>,
    center: Vec2,
}

/// La escala que ajusta `size` al hueco `room` (en píxeles). Solo amplía un icono, y un número entero de veces: a su tamaño no
/// se distingue.
fn fit(size: Vec2, room: Vec2) -> f32 {
    let k = (room.x / size.x).min(room.y / size.y);
    if size.max_elem() <= ICON && k > 2.0 { (k * 0.6).floor().clamp(1.0, 8.0) } else { k.min(1.0) }
}

/// `center` sin dejar más hueco del necesario: por un lado en el que la imagen cabe, va centrada.
fn keep_inside(center: Vec2, size: Vec2, room: Vec2, scale: f32) -> Vec2 {
    let axis = |c: f32, size: f32, room: f32| {
        let half = room / scale / 2.0;
        if size <= half * 2.0 { size / 2.0 } else { c.clamp(half, size - half) }
    };
    vec2(axis(center.x, size.x, room.x), axis(center.y, size.y, room.y))
}

/// El centro nuevo al pasar de `from` a `to` sin que se mueva el punto que hay bajo el ratón (`at`, desde el centro del hueco).
fn zoom_at(center: Vec2, at: Vec2, from: f32, to: f32) -> Vec2 {
    center + at / from - at / to
}

/// La textura (`tex` puntos de ancho) es una reducción de la imagen (`full`) y a esta escala se le nota.
fn needs_detail(tex: f32, full: f32, scale: f32) -> bool {
    tex < full && scale > tex / full * 1.05
}

pub struct Picture {
    pub info: Info,
    path: PathBuf,
    /// Hasta el primer frame, que los sube a la GPU.
    pixels: Option<ColorImage>,
    tex: Option<TextureHandle>,
    player: Option<Player>,
    view: View,
    /// La escala con la que se ha pintado y la de ajustar.
    shown: f32,
    fitted: f32,
    /// El trozo con detalle, y el hilo que trae otro.
    detail: Option<(Rect, TextureHandle)>,
    asked: Option<Receiver<Option<Piece>>>,
    moved: Instant,
}

/// Prepara la imagen de `bytes`. Va en un hilo.
pub fn load(path: &Path, bytes: Vec<u8>) -> Result<Picture, String> {
    let (img, info) = decode(&bytes, MAX_ALLOC)?;
    let pixels = to_egui(shrink(img, WHOLE_SIDE, WHOLE_SIDE));
    let player = Player::new(bytes, &info);
    Ok(Picture {
        path: path.to_path_buf(),
        pixels: Some(pixels),
        tex: None,
        player,
        view: View { scale: None, center: vec2(info.size[0] as f32, info.size[1] as f32) / 2.0 },
        shown: 1.0,
        fitted: 1.0,
        detail: None,
        asked: None,
        moved: Instant::now(),
        info,
    })
}

impl Picture {
    fn size(&self) -> Vec2 {
        vec2(self.info.size[0] as f32, self.info.size[1] as f32)
    }

    /// Sigue con el tamaño y el sitio de `old`, una versión anterior de la misma imagen, si mide lo mismo.
    pub fn keep_view(&mut self, old: &Picture) {
        if self.info.size == old.info.size {
            self.view = old.view;
        }
    }

    /// Tanto por ciento del tamaño real al que se ve.
    pub fn percent(&self) -> u32 {
        (self.shown * 100.0).round().max(1.0) as u32
    }

    pub fn is_fit(&self) -> bool {
        self.view.scale.is_none()
    }

    pub fn is_real(&self) -> bool {
        self.view.scale == Some(1.0)
    }

    pub fn fit(&mut self) {
        self.view.scale = None;
        self.moved = Instant::now();
    }

    /// Un píxel de la imagen, un píxel de la pantalla.
    pub fn real(&mut self) {
        self.scale_to(1.0, Vec2::ZERO);
    }

    pub fn zoom_by(&mut self, k: f32) {
        self.scale_to(self.shown * k, Vec2::ZERO);
    }

    /// `at`: el punto que no se mueve, en píxeles desde el centro del hueco.
    fn scale_to(&mut self, to: f32, at: Vec2) {
        let to = to.clamp((self.fitted / 4.0).min(0.1), MAX_ZOOM);
        self.view.center = zoom_at(self.view.center, at, self.shown, to);
        (self.view.scale, self.shown) = (Some(to), to);
        self.moved = Instant::now();
    }

    /// Pinta la imagen en todo el hueco de `ui`. `wake` pide un frame cuando llega el detalle.
    pub fn ui(&mut self, ui: &mut egui::Ui, look: &Look, wake: &Arc<dyn Fn() + Send + Sync>) {
        let ctx = ui.ctx().clone();
        // Un icono se amplía con sus píxeles a la vista; lo demás, suavizado.
        let options = if self.size().max_elem() <= ICON { TextureOptions::NEAREST } else { TextureOptions::LINEAR };
        if let Some(img) = self.pixels.take() {
            self.tex = Some(ctx.load_texture("visor-imagen", img, options));
        }
        if let (Some(p), Some(tex)) = (self.player.as_mut(), self.tex.as_mut())
            && let Some(img) = p.tick(&ctx, Instant::now())
        {
            tex.set(img, options);
        }
        let Some(tex) = self.tex.clone() else { return };
        let ppp = ctx.pixels_per_point();
        let (rect, r) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let (size, room) = (self.size(), rect.size() * ppp);
        self.fitted = fit(size, room);
        self.shown = self.view.scale.unwrap_or(self.fitted);
        if r.hovered() {
            let (wheel, pinch, at) = ui.input(|i| (i.smooth_scroll_delta().y, i.zoom_delta(), i.pointer.hover_pos()));
            // Con `Ctrl`, egui ya cuenta la rueda como zoom.
            let k = pinch * (wheel / 240.0).exp();
            if k != 1.0 {
                self.scale_to(self.shown * k, at.map_or(Vec2::ZERO, |p| (p - rect.center()) * ppp));
            }
        }
        if r.double_clicked() {
            if self.is_fit() {
                let at = r.interact_pointer_pos().map_or(Vec2::ZERO, |p| (p - rect.center()) * ppp);
                self.scale_to(1.0, at);
            } else {
                self.fit();
                self.shown = self.fitted;
            }
        }
        if r.dragged() && self.shown > self.fitted {
            // Al arrastrar una imagen ajustada que no cabe, se queda a esta escala.
            self.view.center -= r.drag_delta() * ppp / self.shown;
            self.moved = Instant::now();
        }
        let movable = size.x * self.shown > room.x + 0.5 || size.y * self.shown > room.y + 0.5;
        if movable {
            ui.ctx().set_cursor_icon(if r.dragged() { egui::CursorIcon::Grabbing } else if r.hovered() { egui::CursorIcon::Grab } else { egui::CursorIcon::Default });
        }
        self.view.center = keep_inside(self.view.center, size, room, self.shown);
        // De un punto de la imagen a la pantalla.
        let k = self.shown / ppp;
        let origin = (rect.center() - self.view.center * k) * ppp;
        let origin = pos2(origin.x.round(), origin.y.round()) / ppp;
        let place = |r: Rect| Rect::from_min_max(origin + r.min.to_vec2() * k, origin + r.max.to_vec2() * k);
        let all = Rect::from_min_size(Pos2::ZERO, size);
        let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let on = place(all);
        if self.info.alpha {
            checker(&ctx, &p, on.intersect(rect), look);
        }
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        p.image(tex.id(), on, uv, Color32::WHITE);
        // Con la textura reducida y la imagen ampliada, el trozo que se ve va encima con todo su detalle.
        if !needs_detail(tex.resolution_vec2().x, size.x, self.shown) || self.player.is_some() {
            self.detail = None;
            return;
        }
        let seen = Rect::from_min_max(((rect.min - origin) / k).to_pos2(), ((rect.max - origin) / k).to_pos2()).intersect(all);
        self.refine(ui, seen, wake);
        if let Some((r, tex)) = &self.detail {
            p.image(tex.id(), place(*r), uv, Color32::WHITE);
        }
    }

    /// Pide el trozo `seen` con detalle si el que hay no lo cubre, cuando la imagen lleva un momento quieta.
    fn refine(&mut self, ui: &egui::Ui, seen: Rect, wake: &Arc<dyn Fn() + Send + Sync>) {
        match self.asked.as_ref().map(Receiver::try_recv) {
            Some(Ok(piece)) => {
                self.asked = None;
                self.detail = piece.map(|(r, img)| (r, ui.ctx().load_texture("visor-detalle", img, TextureOptions::LINEAR)));
                if self.detail.is_none() {
                    return;
                }
            }
            Some(Err(TryRecvError::Empty)) => return,
            Some(Err(TryRecvError::Disconnected)) => self.asked = None,
            None => {}
        }
        let sharp = |(r, tex): &(Rect, TextureHandle)| r.expand(1.0).contains_rect(seen) && tex.resolution_vec2().x / r.width() >= self.shown.min(1.0) * 0.95;
        // Un trozo mayor que `MAX_SIDE` nunca llega a su detalle: se deja el que hay si cubre lo mismo.
        let limited = |(r, tex): &(Rect, TextureHandle)| r.expand(1.0).contains_rect(seen) && tex.resolution_vec2().max_elem() >= MAX_SIDE as f32 - 1.0 && r.width() <= seen.width() * 1.6;
        if self.detail.as_ref().is_some_and(|d| sharp(d) || limited(d)) {
            return;
        }
        let rest = self.moved.elapsed();
        if rest < DETAIL_REST {
            ui.ctx().request_repaint_after(DETAIL_REST - rest);
            return;
        }
        let (tx, rx) = channel();
        let margin = seen.size() * 0.2;
        let want = seen.expand2(margin).intersect(Rect::from_min_size(Pos2::ZERO, self.size()));
        let want = Rect::from_min_max(want.min.floor(), want.max.ceil());
        let (path, scale, wake) = (self.path.clone(), self.shown, wake.clone());
        let started = std::thread::Builder::new().name("arusty-detalle".into()).spawn(move || {
            let _ = tx.send(piece(&path, want, scale));
            crate::plataforma::trim_memory();
            wake();
        });
        self.asked = started.is_ok().then_some(rx);
    }

    /// Mueve la imagen con el teclado, en puntos.
    pub fn pan(&mut self, by: Vec2) {
        if by != Vec2::ZERO {
            self.view.center -= by / self.shown;
            self.moved = Instant::now();
        }
    }
}

/// Lado de un cuadro del fondo de las imágenes transparentes, en puntos.
const CHECK: f32 = 8.0;

/// El fondo de cuadros en `rect`, con los tonos de la skin.
pub fn checker(ctx: &egui::Context, p: &egui::Painter, rect: Rect, look: &Look) {
    let tones = [mix(look.bg, look.fg, 0.10), mix(look.bg, look.fg, 0.22)].map(rgb);
    let id = egui::Id::NULL.with("cuadros");
    let tex = match ctx.data(|d| d.get_temp::<([Color32; 2], TextureHandle)>(id)) {
        Some((t, tex)) if t == tones => tex,
        _ => {
            let options = TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..TextureOptions::NEAREST };
            let tex = ctx.load_texture("cuadros", ColorImage::new([2, 2], vec![tones[0], tones[1], tones[1], tones[0]]), options);
            ctx.data_mut(|d| d.insert_temp(id, (tones, tex.clone())));
            tex
        }
    };
    p.image(tex.id(), rect, Rect::from_min_size(Pos2::ZERO, rect.size() / (CHECK * 2.0)), Color32::WHITE);
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Un PNG de `w`×`h` de un solo color.
    pub fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![];
        image::RgbaImage::from_pixel(w, h, image::Rgba([200, 80, 40, 255])).write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    /// Un PNG cuya cabecera dice `w`×`h` y que no trae esos píxeles.
    fn bomb(w: u32, h: u32) -> Vec<u8> {
        let mut out = png(1, 1);
        out[16..20].copy_from_slice(&w.to_be_bytes());
        out[20..24].copy_from_slice(&h.to_be_bytes());
        let crc = out[12..29].iter().fold(!0u32, |c, b| (0..8).fold(c ^ *b as u32, |c, _| if c & 1 == 1 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 }));
        out[29..33].copy_from_slice(&(!crc).to_be_bytes());
        out
    }

    fn gif(frames: u32, w: u32, h: u32, ms: u32) -> Vec<u8> {
        let mut out = vec![];
        let mut e = image::codecs::gif::GifEncoder::new(&mut out);
        for i in 0..frames {
            let img = image::RgbaImage::from_pixel(w, h, image::Rgba([i as u8 * 40, 0, 0, 255]));
            e.encode_frame(image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(ms, 1))).unwrap();
        }
        drop(e);
        out
    }

    #[test]
    fn lee_los_cinco_formatos_y_dice_como_son() {
        let img = image::RgbImage::from_pixel(30, 20, image::Rgb([1, 2, 3]));
        for (f, name) in [(ImageFormat::Png, "PNG"), (ImageFormat::Jpeg, "JPEG"), (ImageFormat::WebP, "WebP"), (ImageFormat::Gif, "GIF"), (ImageFormat::Bmp, "BMP")] {
            let mut out = vec![];
            DynamicImage::from(img.clone()).write_to(&mut Cursor::new(&mut out), f).unwrap();
            let p = load(Path::new("x"), out).map_err(|e| format!("{name}: {e}")).unwrap();
            assert_eq!((p.info.format, p.info.size), (name, [30, 20]));
            assert!(p.player.is_none(), "{name}: un solo fotograma no se anima");
        }
    }

    /// 60.000 × 60.000 píxeles serían 14 GB: se rechaza con la cabecera, sin reservar nada.
    #[test]
    fn una_imagen_que_promete_demasiado_no_se_decodifica() {
        let start = Instant::now();
        let e = decode(&bomb(60_000, 60_000), MAX_ALLOC).err().unwrap();
        assert!(e.contains("60000 × 60000"), "{e}");
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(thumbnail(&bomb(60_000, 60_000), 96, 96, 1 << 20).is_none());
        // Dentro del límite del visor y fuera del de las miniaturas.
        assert!(thumbnail(&png(600, 600), 96, 96, 1 << 20).is_none());
        assert_eq!(thumbnail(&png(600, 300), 96, 96, 1 << 20).unwrap().resolution(), [96, 48]);
        // El lienzo de un GIF también sale de su cabecera.
        let mut g = gif(2, 4, 4, 50);
        g[6..10].copy_from_slice(&[0xff; 4]);
        assert!(decode(&g, MAX_ALLOC).is_err());
        assert!(decode(b"\x89PNG\r\n\x1a\nbasura", MAX_ALLOC).is_err());
    }

    #[test]
    fn el_gif_da_vueltas_y_para_cuando_nadie_lo_mira() {
        let bytes = gif(3, 8, 6, 0);
        let info = decode(&bytes, MAX_ALLOC).unwrap().1;
        let (tx, rx) = sync_channel(1);
        let h = std::thread::spawn(move || while play(&bytes, &tx) {});
        // Más fotogramas de los que tiene: vuelve a empezar. Los de duración 0 duran lo de siempre.
        for _ in 0..7 {
            let (img, lasts) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!((img.resolution(), lasts), ([8, 6], GIF_DEFAULT));
        }
        std::thread::sleep(Duration::from_millis(30));
        assert!(!h.is_finished(), "espera a que alguien lo pinte");
        drop(rx);
        h.join().unwrap();
        assert!(Player::new(gif(2, 8, 6, 50), &info).is_some());
        assert!(Player::new(gif(2, 8, 6, 50), &Info { size: [5000, 5000], ..info }).is_none(), "un lienzo enorme no se anima");
    }

    #[test]
    fn el_zoom_no_mueve_lo_que_hay_bajo_el_raton() {
        let (center, at) = (vec2(400.0, 300.0), vec2(120.0, -80.0));
        let under = |c: Vec2, s: f32| c + at / s;
        let to = zoom_at(center, at, 0.5, 2.0);
        assert!((under(center, 0.5) - under(to, 2.0)).length() < 0.01);
    }

    #[test]
    fn la_imagen_no_se_pierde_de_vista() {
        let (size, room) = (vec2(1000.0, 200.0), vec2(500.0, 400.0));
        assert_eq!(keep_inside(vec2(-90.0, 900.0), size, room, 1.0), vec2(250.0, 100.0), "de ancho no cabe, de alto sí");
        assert_eq!(keep_inside(vec2(2000.0, 0.0), size, room, 1.0), vec2(750.0, 100.0));
        assert_eq!(fit(size, room), 0.5);
        assert_eq!(fit(vec2(200.0, 100.0), room), 1.0, "una pequeña no se amplía");
        assert_eq!((fit(vec2(16.0, 16.0), room), fit(vec2(128.0, 90.0), room)), (8.0, 2.0), "un icono, sí");
    }

    #[test]
    fn solo_se_relee_lo_que_esta_reducido() {
        assert!(!needs_detail(16.0, 16.0, 8.0), "ampliada, pero entera: no hay más detalle que traer");
        assert!(needs_detail(2048.0, 4000.0, 1.0) && !needs_detail(2048.0, 4000.0, 0.4));
    }

    #[test]
    fn el_detalle_trae_solo_su_trozo() {
        let path = std::env::temp_dir().join(format!("arusty-detalle-{}.png", std::process::id()));
        std::fs::write(&path, png(3000, 100)).unwrap();
        let (r, img) = piece(&path, Rect::from_min_max(pos2(2500.0, 10.0), pos2(3000.0, 60.0)), 4.0).unwrap();
        assert_eq!((r.size(), img.resolution()), (vec2(500.0, 50.0), [500, 50]));
        assert_eq!(piece(&path, Rect::from_min_max(pos2(0.0, 0.0), pos2(3000.0, 100.0)), 0.5).unwrap().1.resolution(), [1500, 50]);
        std::fs::remove_file(path).unwrap();
    }
}
