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
    /// Alto de línea como múltiplo del tamaño de letra (`font.line_height`).
    line_height: f32,
    /// Tamaño de letra y alto de línea en píxeles físicos.
    metrics: Metrics,
    /// Ancho y alto de una celda en píxeles físicos.
    pub cell_px: (f32, f32),
    /// Caracteres de la fuente principal, ordenados. Estos se maquetan juntos con `Shaping::Basic`.
    coverage: Vec<u32>,
}

impl TermResources {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, family: &str, font_px: f32, line_height: f32) -> Self {
        let cache = Cache::new(device);
        let mut r = TermResources {
            font_system: FontSystem::new(),
            swash: SwashCache::new(),
            viewport: Viewport::new(device, &cache),
            atlas: TextAtlas::new(device, queue, &cache, format),
            _cache: cache,
            panes: HashMap::new(),
            family: family.to_string(),
            line_height,
            metrics: Metrics::new(font_px, font_px),
            cell_px: (1.0, 1.0),
            coverage: vec![],
        };
        // Windows: la monoespaciada por defecto de fontdb es Courier New; Cascadia Mono (Windows 11) y Consolas se leen
        // mejor.
        #[cfg(windows)]
        {
            let db = r.font_system.db_mut();
            let has = |f: &str| db.faces().any(|i| i.families.iter().any(|(n, _)| n == f));
            if let Some(f) = ["Cascadia Mono", "Consolas"].into_iter().find(|f| has(f)) {
                db.set_monospace_family(f);
            }
        }
        r.set_font_px(font_px);
        r
    }

    fn attrs(&self) -> Attrs<'_> {
        let family = if self.family == "monospace" { Family::Monospace } else { Family::Name(&self.family) };
        Attrs::new().family(family)
    }

    /// Familias monoespaciadas instaladas, ordenadas y sin repetir.
    pub fn monospace_families(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .font_system
            .db()
            .faces()
            .filter(|f| f.monospaced)
            .filter_map(|f| f.families.first().map(|(name, _)| name.clone()))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Cambia la familia de letra (`monospace`: la que elija fontconfig) y vuelve a medir la celda.
    pub fn set_family(&mut self, family: &str) {
        self.family = family.to_string();
        self.set_font_px(self.metrics.font_size);
    }

    /// Cambia el tamaño de letra, mide la celda con la `M` y vacía las filas maquetadas.
    pub fn set_font_px(&mut self, font_px: f32) {
        let line = (font_px * self.line_height).ceil();
        self.metrics = Metrics::new(font_px, line);
        let mut probe = Buffer::new(&mut self.font_system, self.metrics);
        let attrs = self.attrs();
        probe.set_text("M", &attrs, Shaping::Advanced, None);
        probe.shape_until_scroll(&mut self.font_system, false);
        let glyph = probe.layout_runs().flat_map(|r| r.glyphs.iter()).next().map(|g| (g.w, g.font_id));
        self.cell_px = (glyph.map_or(font_px * 0.6, |g| g.0), line);
        self.coverage = glyph
            .and_then(|(_, id)| self.font_system.get_font(id, glyphon::Weight::NORMAL))
            .map(|f| {
                // `Font::unicode_codepoints` solo se rellena con la feature `monospace_fallback`: se lee el `cmap`.
                let mut cps = vec![];
                f.as_swash().charmap().enumerate(|cp, _| cps.push(cp));
                cps.sort_unstable();
                cps
            })
            .unwrap_or_default();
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
        // Los caracteres de la fuente principal van juntos (ver `split_runs`); cualquier otro va solo en su
        // columna, porque la fuente de respaldo que lo dibuja puede tener otro ancho que la principal.
        // Se saca de `self` mientras se maqueta: `shape` necesita `&mut self`.
        let coverage = std::mem::take(&mut self.coverage);
        let simple = |c: &Cell| {
            c.extra.is_none() && !c.wide && (c.ch.is_ascii() || coverage.binary_search(&(c.ch as u32)).is_ok())
        };
        let mut out = vec![];
        for (start, end) in split_runs(cells, simple) {
            // Lo que cubre la fuente principal va con `Shaping::Basic`: 20 µs por fila de ASCII frente a 545 µs
            // con `Advanced` (cosmic-text 0.19). Basic no busca fuentes de respaldo, y aquí no hace falta.
            let shaping = if simple(&cells[start]) { Shaping::Basic } else { Shaping::Advanced };
            out.push(Segment { col: cells[start].col, buffer: self.shape(&cells[start..=end], shaping) });
        }
        self.coverage = coverage;
        out
    }

    fn shape(&mut self, cells: &[Cell], shaping: Shaping) -> Buffer {
        let base = self.attrs();
        let mut next_col = cells.first().map_or(0, |c| c.col);
        let text: Vec<String> = cells
            .iter()
            .map(|c| {
                let gap = " ".repeat(c.col.saturating_sub(next_col) as usize);
                next_col = c.col + 1;
                format!("{gap}{}{}", c.ch, c.extra.as_deref().unwrap_or(""))
            })
            .collect();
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
        b.set_rich_text(spans, &base, shaping, None);
        b.shape_until_scroll(&mut self.font_system, false);
        b
    }
}

/// Tramos `(primera, última)` de índices de `cells` que se maquetan juntos. Las celdas `simple` seguidas van
/// en un tramo aunque haya huecos de columnas entre ellas (los espacios vacíos no vienen en el `Snapshot`);
/// cualquier otra celda va sola.
fn split_runs(cells: &[Cell], simple: impl Fn(&Cell) -> bool) -> Vec<(usize, usize)> {
    let mut runs = vec![];
    let mut i = 0;
    while i < cells.len() {
        let start = i;
        if simple(&cells[i]) {
            while i + 1 < cells.len() && simple(&cells[i + 1]) {
                i += 1;
            }
        }
        runs.push((start, i));
        i += 1;
    }
    runs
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(col: u16, ch: char) -> Cell {
        Cell { col, ch, extra: None, fg: [0; 3], bg: [0; 3], bold: false, italic: false, underline: false, wide: false }
    }

    #[test]
    fn tramos_cruzan_huecos_y_cortan_en_caracteres_de_respaldo() {
        // «ls  -la ⏺ ok»: los espacios no vienen en el Snapshot; `⏺` no está en la fuente principal.
        let cells = [cell(0, 'l'), cell(1, 's'), cell(4, '-'), cell(5, 'l'), cell(6, 'a'), cell(8, '⏺'), cell(10, 'o'), cell(11, 'k')];
        let covered = |c: &Cell| c.ch != '⏺';
        assert_eq!(split_runs(&cells, covered), [(0, 4), (5, 5), (6, 7)]);
    }

    #[test]
    fn ancho_doble_va_solo() {
        let mut wide = cell(2, '漢');
        wide.wide = true;
        let cells = [cell(0, 'a'), wide, cell(4, 'b')];
        assert_eq!(split_runs(&cells, |c| !c.wide), [(0, 0), (1, 1), (2, 2)]);
    }
}
