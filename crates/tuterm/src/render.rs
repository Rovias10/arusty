//! Texto de los paneles con glyphon, dentro del pase de render de egui (`egui_wgpu::Callback`).
//! Los fondos, la selección y el cursor los pinta `app` con formas de egui; aquí solo va el texto.

use crate::grid::{Cell, Snapshot};
use crate::layout::PaneId;
use egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use glyphon::{
    Attrs, Buffer, Cache, Color, Family, FontSystem, Metrics, Resolution, Shaping, Style, SwashCache, TextArea,
    TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Microsegundos de maquetación (cosmic-text) y de preparación (glyphon) desde la última lectura. Solo para el perfil.
pub static SHAPE_US: AtomicU64 = AtomicU64::new(0);
pub static PREPARE_US: AtomicU64 = AtomicU64::new(0);
pub static ROWS_SHAPED: AtomicU64 = AtomicU64::new(0);

/// Un tramo de una fila: texto que empieza en la columna `col`, ya maquetado.
struct Segment {
    col: u16,
    buffer: Buffer,
}

struct PaneText {
    renderer: TextRenderer,
    /// Maquetación de cada fila visible, por contenido. Una línea que sube con el scroll conserva su
    /// maquetación: solo se maquetan las líneas nuevas. Con caché por posición se rehacían todas.
    rows: HashMap<Vec<Cell>, Vec<Segment>>,
}

/// Estado de glyphon compartido por todos los paneles. Vive en `egui_wgpu::Renderer::callback_resources`.
pub struct TermResources {
    font_system: FontSystem,
    swash: SwashCache,
    _cache: Cache,
    atlas: TextAtlas,
    viewport: Viewport,
    panes: HashMap<PaneId, PaneText>,
    family: String,
    /// Tamaño de letra y alto de línea en píxeles físicos.
    metrics: Metrics,
    /// Ancho y alto de una celda en píxeles físicos.
    pub cell_px: (f32, f32),
}

impl TermResources {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, family: &str, font_px: f32) -> Self {
        let cache = Cache::new(device);
        let mut r = TermResources {
            font_system: FontSystem::new(),
            swash: SwashCache::new(),
            viewport: Viewport::new(device, &cache),
            atlas: TextAtlas::new(device, queue, &cache, format),
            _cache: cache,
            panes: HashMap::new(),
            family: family.to_string(),
            metrics: Metrics::new(font_px, font_px),
            cell_px: (1.0, 1.0),
        };
        r.set_font_px(font_px);
        r
    }

    fn attrs(&self) -> Attrs<'_> {
        let family = if self.family == "monospace" { Family::Monospace } else { Family::Name(&self.family) };
        Attrs::new().family(family)
    }

    /// Cambia el tamaño de letra, mide la celda con la `M` y vacía las filas maquetadas.
    pub fn set_font_px(&mut self, font_px: f32) {
        let line = (font_px * 1.25).ceil();
        self.metrics = Metrics::new(font_px, line);
        let mut probe = Buffer::new(&mut self.font_system, self.metrics);
        let attrs = self.attrs();
        probe.set_text("M", &attrs, Shaping::Advanced, None);
        probe.shape_until_scroll(&mut self.font_system, false);
        let width = probe.layout_runs().flat_map(|r| r.glyphs.iter()).map(|g| g.w).next().unwrap_or(font_px * 0.6);
        self.cell_px = (width, line);
        for p in self.panes.values_mut() {
            p.rows.clear();
        }
    }

    /// Libera los panes que ya no existen y el espacio sin usar del atlas. Una vez por frame, tras pintar.
    pub fn end_frame(&mut self, alive: &HashSet<PaneId>) {
        self.panes.retain(|id, _| alive.contains(id));
        self.atlas.trim();
    }

    fn segments(&mut self, cells: &[Cell]) -> Vec<Segment> {
        // Tramos de ASCII en columnas seguidas van juntos; cualquier otro carácter va solo en su columna,
        // porque la fuente de respaldo que lo dibuja puede tener otro ancho que la principal.
        let simple = |c: &Cell| c.ch.is_ascii() && c.extra.is_none();
        let mut out = vec![];
        let mut i = 0;
        while i < cells.len() {
            let start = i;
            if simple(&cells[i]) {
                while i + 1 < cells.len() && simple(&cells[i + 1]) && cells[i + 1].col == cells[i].col + 1 {
                    i += 1;
                }
            }
            out.push(Segment { col: cells[start].col, buffer: self.shape(&cells[start..=i]) });
            i += 1;
        }
        out
    }

    fn shape(&mut self, cells: &[Cell]) -> Buffer {
        let base = self.attrs();
        let text: Vec<String> =
            cells.iter().map(|c| c.extra.as_ref().map_or_else(|| c.ch.to_string(), |e| format!("{}{e}", c.ch))).collect();
        let spans = cells.iter().zip(&text).map(|(c, t)| {
            let mut a = base.clone().color(Color::rgb(c.fg[0], c.fg[1], c.fg[2]));
            if c.bold {
                a = a.weight(Weight::BOLD);
            }
            if c.italic {
                a = a.style(Style::Italic);
            }
            (t.as_str(), a)
        });
        let mut b = Buffer::new_empty(self.metrics);
        b.set_size(None, Some(self.metrics.line_height));
        b.set_rich_text(spans, &base, Shaping::Advanced, None);
        b.shape_until_scroll(&mut self.font_system, false);
        b
    }
}

/// Pinta el texto de un panel. `origin_px` es la esquina superior izquierda del panel en píxeles físicos.
pub struct TermCallback {
    pub pane: PaneId,
    pub snapshot: Arc<Snapshot>,
    pub origin_px: (f32, f32),
    pub size_px: (f32, f32),
}

impl CallbackTrait for TermCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = resources.get_mut::<TermResources>() else { return vec![] };
        res.viewport.update(queue, Resolution { width: screen.size_in_pixels[0], height: screen.size_in_pixels[1] });

        // Vuelve a maquetar solo las filas que cambiaron desde el frame anterior.
        let (renderer, mut old) = match res.panes.remove(&self.pane) {
            Some(p) => (Some(p.renderer), p.rows),
            None => (None, HashMap::new()),
        };
        let t = std::time::Instant::now();
        let mut rows = HashMap::with_capacity(self.snapshot.lines.len());
        for cells in &self.snapshot.lines {
            if cells.is_empty() || rows.contains_key(cells) {
                continue;
            }
            let segments = old.remove(cells).unwrap_or_else(|| {
                ROWS_SHAPED.fetch_add(1, Ordering::Relaxed);
                res.segments(cells)
            });
            rows.insert(cells.clone(), segments);
        }
        SHAPE_US.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
        let renderer = renderer
            .unwrap_or_else(|| TextRenderer::new(&mut res.atlas, device, wgpu::MultisampleState::default(), None));
        let mut pane = PaneText { renderer, rows };

        let (cw, ch) = res.cell_px;
        let (x0, y0) = self.origin_px;
        let bounds = TextBounds {
            left: x0 as i32,
            top: y0 as i32,
            right: (x0 + self.size_px.0) as i32,
            bottom: (y0 + self.size_px.1) as i32,
        };
        let lines = &self.snapshot.lines;
        let areas = lines.iter().enumerate().filter_map(|(r, cells)| Some((r, pane.rows.get(cells)?))).flat_map(|(r, segments)| {
            segments.iter().map(move |s| TextArea {
                buffer: &s.buffer,
                left: x0 + s.col as f32 * cw,
                top: y0 + r as f32 * ch,
                scale: 1.0,
                bounds,
                default_color: Color::rgb(255, 255, 255),
                custom_glyphs: &[],
            })
        });
        let TermResources { font_system, swash, atlas, viewport, .. } = res;
        let t = std::time::Instant::now();
        let result = pane.renderer.prepare(device, queue, font_system, atlas, viewport, areas, swash);
        PREPARE_US.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
        if let Err(e) = result {
            eprintln!("aviso: glyphon no pudo preparar el texto: {e}");
        }
        res.panes.insert(self.pane, pane);
        vec![]
    }

    fn paint(&self, info: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, resources: &CallbackResources) {
        let Some(res) = resources.get::<TermResources>() else { return };
        let Some(pane) = res.panes.get(&self.pane) else { return };
        // egui ajusta el viewport al rectángulo del callback; glyphon trabaja en coordenadas de pantalla.
        let [w, h] = info.screen_size_px;
        pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
        if let Err(e) = pane.renderer.render(&res.atlas, &res.viewport, pass) {
            eprintln!("aviso: glyphon no pudo pintar el texto: {e}");
        }
    }
}
