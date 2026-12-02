//! Ventana de `tuterm`: bucle de winit, wgpu, egui y los paneles de terminal.

use crate::config::{Config, Rgb};
use crate::grid::{self, Snapshot};
use crate::input::{self, Mods};
use crate::layout::{self, PaneId, Tab};
use crate::pane::{Pane, PaneEvent};
use crate::render::{TermCallback, TermResources};
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::CursorShape;
use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

#[derive(Debug)]
pub enum UserEvent {
    Pane(PaneEvent),
}

struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    egui: egui::Context,
    egui_state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
}

pub struct App {
    config: Config,
    proxy: EventLoopProxy<UserEvent>,
    gfx: Option<Gfx>,
    panes: HashMap<PaneId, Pane>,
    /// Columnas y filas con las que se redimensionó cada panel la última vez.
    sizes: HashMap<PaneId, (u16, u16)>,
    tabs: Vec<Tab>,
    active: usize,
    next_id: PaneId,
    mods: Mods,
    font_pt: f32,
    /// Celda en píxeles físicos y factor de escala de la ventana. Se guardan aquí porque
    /// `frame` saca `gfx` de `App` mientras pinta.
    cell_px: (f32, f32),
    scale: f32,
    focused: bool,
    first_command: Vec<String>,
    /// Depuración: `TUTERM_SCREENSHOT=fichero.ppm:ms` guarda el contenido de la ventana pasados `ms`
    /// milisegundos y cierra. Solo lee la propia ventana, nunca la pantalla.
    screenshot: Option<(PathBuf, std::time::Instant)>,
    exit_requested: bool,
}

/// `first_command`: comando de la primera pestaña (`tuterm -e …`). Vacío: la shell del usuario.
pub fn run(config: Config, first_command: Vec<String>) -> Result<(), String> {
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().map_err(|e| e.to_string())?;
    let mut app = App {
        font_pt: config.font_size,
        config,
        proxy: event_loop.create_proxy(),
        gfx: None,
        panes: HashMap::new(),
        sizes: HashMap::new(),
        tabs: vec![],
        active: 0,
        next_id: 1,
        mods: Mods::default(),
        cell_px: (8.0, 16.0),
        scale: 1.0,
        focused: true,
        first_command,
        screenshot: None,
        exit_requested: false,
    };
    if let Some(spec) = std::env::var_os("TUTERM_SCREENSHOT") {
        let spec = spec.to_string_lossy().into_owned();
        let (path, ms) = spec.rsplit_once(':').unwrap_or((&spec, "3000"));
        let delay = std::time::Duration::from_millis(ms.parse().unwrap_or(3000));
        app.screenshot = Some((PathBuf::from(path), std::time::Instant::now() + delay));
        let proxy = Mutex::new(app.proxy.clone());
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Pane(PaneEvent::Wakeup(0))));
        });
    }
    event_loop.run_app(&mut app).map_err(|e| e.to_string())
}

fn color(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

impl App {
    fn window(&self) -> Option<&Arc<Window>> {
        self.gfx.as_ref().map(|g| &g.window)
    }

    fn redraw(&self) {
        if let Some(w) = self.window() {
            w.request_redraw();
        }
    }

    /// Tamaño de letra en píxeles físicos: puntos → píxeles a 96 ppp, por el factor de escala de la pantalla.
    fn font_px(&self) -> f32 {
        self.font_pt * 4.0 / 3.0 * self.scale
    }

    fn resources(&mut self) -> Option<&mut TermResources> {
        self.gfx.as_mut()?.renderer.callback_resources.get_mut::<TermResources>()
    }

    /// Celda en puntos de egui.
    fn cell_pt(&self) -> (f32, f32) {
        (self.cell_px.0 / self.scale, self.cell_px.1 / self.scale)
    }

    fn focused_pane(&self) -> Option<&Pane> {
        self.panes.get(&self.tabs.get(self.active)?.focus)
    }

    /// Lanza `argv` en `cwd` en un panel nuevo. El tamaño real se fija en el siguiente frame.
    pub fn spawn_pane(&mut self, cwd: &Path, argv: &[String]) -> Option<PaneId> {
        let id = self.next_id;
        self.next_id += 1;
        let proxy = Mutex::new(self.proxy.clone());
        let notify = move |e: PaneEvent| {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Pane(e)));
        };
        let cell = self.cell_pt();
        match Pane::spawn(id, cwd, argv, (80, 24), cell, self.config.scrollback, &self.config.theme, notify) {
            Ok(p) => {
                self.panes.insert(id, p);
                Some(id)
            }
            Err(e) => {
                eprintln!("aviso: no se pudo lanzar {argv:?} en {}: {e}", cwd.display());
                None
            }
        }
    }

    pub fn open_tab(&mut self, cwd: &Path, argv: &[String]) -> Option<PaneId> {
        let id = self.spawn_pane(cwd, argv)?;
        self.tabs.push(Tab::new(id));
        self.active = self.tabs.len() - 1;
        self.redraw();
        Some(id)
    }

    /// Quita un panel. Si era el último de su pestaña, quita la pestaña; si no quedan pestañas, sale.
    fn close_pane(&mut self, id: PaneId, el: &ActiveEventLoop) {
        if self.panes.remove(&id).is_none() {
            return;
        }
        self.sizes.remove(&id);
        if let Some(i) = self.tabs.iter().position(|t| t.panes().contains(&id))
            && self.tabs[i].close(id)
        {
            self.tabs.remove(i);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
        if self.tabs.is_empty() {
            el.exit();
        }
        self.redraw();
    }

    fn set_font_pt(&mut self, pt: f32) {
        self.font_pt = pt.clamp(6.0, 40.0);
        if let Some(w) = self.window() {
            self.scale = w.scale_factor() as f32;
        }
        let px = self.font_px();
        if let Some(r) = self.resources() {
            r.set_font_px(px);
            self.cell_px = r.cell_px;
        }
        self.redraw();
    }

    /// Atajos de `tuterm`. Devuelve `true` si la tecla era un atajo y no debe llegar al panel.
    fn shortcut(&mut self, key: &Key) -> bool {
        let m = self.mods;
        let Key::Character(c) = key else { return false };
        match (m.ctrl, m.shift, c.as_str()) {
            (true, _, "=" | "+") => self.set_font_pt(self.font_pt + 1.0),
            (true, false, "-") => self.set_font_pt(self.font_pt - 1.0),
            (true, false, "0") => self.set_font_pt(self.config.font_size),
            _ => return false,
        }
        true
    }

    fn key_to_pane(&mut self, event: &KeyEvent) {
        let Some(pane) = self.focused_pane() else { return };
        let app_cursor = pane.mode().contains(TermMode::APP_CURSOR);
        let bytes = match &event.logical_key {
            // Texto normal: lo que produjo el teclado (incluye teclas muertas: `´` + `e` = `é`).
            Key::Character(_) if !self.mods.ctrl && !self.mods.alt => event.text.as_ref().map(|t| t.as_bytes().to_vec()),
            key => input::encode_key(key, self.mods, app_cursor),
        };
        if let Some(bytes) = bytes {
            pane.term.lock().scroll_display(Scroll::Bottom);
            pane.write(bytes);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let bg = color(self.config.theme.background);
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| {
            let area = ui.max_rect();
            self.paint_tab(ui, area);
        });
    }

    fn paint_tab(&mut self, ui: &mut egui::Ui, area: Rect) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let focus = tab.focus;
        let rects = tab.rects(layout::Rect { x: area.min.x, y: area.min.y, w: area.width(), h: area.height() });
        let (cw, ch) = self.cell_pt();
        let ppp = ui.ctx().pixels_per_point();
        let mut clicked = None;
        for (id, r) in &rects {
            let rect = Rect::from_min_size(Pos2::new(r.x, r.y), Vec2::new(r.w, r.h));
            let size = layout::cells(*r, cw, ch);
            let Some(pane) = self.panes.get(id) else { continue };
            if self.sizes.get(id) != Some(&size) {
                pane.resize(size.0, size.1, (cw * ppp, ch * ppp));
                self.sizes.insert(*id, size);
            }
            let snap = Arc::new(grid::snapshot(&pane.term.lock(), &self.config.theme));
            let painter = ui.painter_at(rect);
            self.paint_cells(&painter, rect, &snap, (cw, ch));
            painter.add(egui_wgpu::Callback::new_paint_callback(
                rect,
                TermCallback {
                    pane: *id,
                    snapshot: snap.clone(),
                    origin_px: (rect.min.x * ppp, rect.min.y * ppp),
                    size_px: (rect.width() * ppp, rect.height() * ppp),
                },
            ));
            self.paint_cursor(&painter, rect, &snap, (cw, ch), *id == focus && self.focused);
            if rects.len() > 1 && *id == focus {
                painter.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0, color(self.config.theme.active_tab_bg)), StrokeKind::Inside);
            }
            if ui.interact(rect, egui::Id::new(("pane", *id)), egui::Sense::click()).clicked() {
                clicked = Some(*id);
            }
        }
        if let (Some(id), Some(tab)) = (clicked, self.tabs.get_mut(self.active)) {
            tab.focus = id;
        }
    }

    /// Fondos de celda, selección y subrayados. El texto va encima, con glyphon.
    fn paint_cells(&self, painter: &egui::Painter, rect: Rect, snap: &Snapshot, (cw, ch): (f32, f32)) {
        let theme = &self.config.theme;
        let cell_rect = |row: u16, col: u16, cols: u16| {
            Rect::from_min_size(
                Pos2::new(rect.min.x + col as f32 * cw, rect.min.y + row as f32 * ch),
                Vec2::new(cols as f32 * cw, ch),
            )
        };
        for (row, cells) in snap.lines.iter().enumerate() {
            // Une celdas seguidas con el mismo fondo en un solo rectángulo.
            let mut run: Option<(u16, u16, Rgb)> = None;
            for c in cells.iter().filter(|c| c.bg != theme.background) {
                let width = if c.wide { 2 } else { 1 };
                run = match run {
                    Some((start, end, bg)) if bg == c.bg && end == c.col => Some((start, c.col + width, bg)),
                    Some((start, end, bg)) => {
                        painter.rect_filled(cell_rect(row as u16, start, end - start), 0.0, color(bg));
                        Some((c.col, c.col + width, c.bg))
                    }
                    None => Some((c.col, c.col + width, c.bg)),
                };
            }
            if let Some((start, end, bg)) = run {
                painter.rect_filled(cell_rect(row as u16, start, end - start), 0.0, color(bg));
            }
        }
        for &(row, first, last) in &snap.selection {
            painter.rect_filled(cell_rect(row, first, last - first + 1), 0.0, color(theme.selection_bg));
        }
        for (row, cells) in snap.lines.iter().enumerate() {
            for c in cells.iter().filter(|c| c.underline) {
                let r = cell_rect(row as u16, c.col, if c.wide { 2 } else { 1 });
                painter.hline(r.x_range(), r.max.y - 1.0, Stroke::new(1.0, color(c.fg)));
            }
        }
    }

    fn paint_cursor(&self, painter: &egui::Painter, rect: Rect, snap: &Snapshot, (cw, ch): (f32, f32), focused: bool) {
        let Some((row, col, shape)) = snap.cursor else { return };
        let r = Rect::from_min_size(
            Pos2::new(rect.min.x + col as f32 * cw, rect.min.y + row as f32 * ch),
            Vec2::new(cw, ch),
        );
        let c = color(self.config.theme.cursor);
        let _ = match shape {
            _ if !focused => painter.rect_stroke(r, 0.0, Stroke::new(1.0, c), StrokeKind::Inside),
            CursorShape::Beam => painter.rect_filled(Rect::from_min_size(r.min, Vec2::new(2.0, ch)), 0.0, c),
            CursorShape::Underline => painter.rect_filled(Rect::from_min_max(Pos2::new(r.min.x, r.max.y - 2.0), r.max), 0.0, c),
            CursorShape::HollowBlock => painter.rect_stroke(r, 0.0, Stroke::new(1.0, c), StrokeKind::Inside),
            _ => painter.rect_filled(r, 0.0, c.gamma_multiply(0.55)),
        };
    }

    fn frame(&mut self) {
        let Some(mut g) = self.gfx.take() else { return };
        let raw = g.egui_state.take_egui_input(&g.window);
        let out = g.egui.clone().run_ui(raw, |ui| self.ui(ui));
        g.egui_state.handle_platform_output(&g.window, out.platform_output);
        let ppp = out.pixels_per_point;
        let prims = g.egui.tessellate(out.shapes, ppp);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [g.surface_config.width, g.surface_config.height],
            pixels_per_point: ppp,
        };
        for (id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                g.renderer.update_texture(&g.device, &g.queue, *id, delta);
            }
        }

        let frame = match g.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Some(f),
            _ => {
                g.surface.configure(&g.device, &g.surface_config);
                g.window.request_redraw();
                None
            }
        };
        let capture = self.screenshot.as_ref().filter(|(_, at)| std::time::Instant::now() >= *at).map(|(p, _)| p.clone());
        if let Some(frame) = frame {
            let view = frame.texture.create_view(&Default::default());
            let mut enc = g.device.create_command_encoder(&Default::default());
            let mut cmds = g.renderer.update_buffers(&g.device, &g.queue, &mut enc, &prims, &screen);
            let [r, gr, b] = self.config.theme.background.map(|v| v as f64 / 255.0);
            let offscreen = capture.as_ref().map(|_| {
                g.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("captura"),
                    size: frame.texture.size(),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: g.surface_config.format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            });
            let offscreen_view = offscreen.as_ref().map(|t| t.create_view(&Default::default()));
            for target in std::iter::once(&view).chain(offscreen_view.as_ref()) {
                let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("tuterm"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r, g: gr, b, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                g.renderer.render(&mut pass.forget_lifetime(), &prims, &screen);
            }
            cmds.push(enc.finish());
            g.queue.submit(cmds);
            g.queue.present(frame);
            if let (Some(path), Some(tex)) = (capture, offscreen) {
                save_ppm(&g.device, &g.queue, &tex, g.surface_config.format, &path);
                self.exit_requested = true;
            }
        }
        for id in &out.textures_delta.free {
            g.renderer.free_texture(id);
        }
        let alive: HashSet<PaneId> = self.panes.keys().copied().collect();
        if let Some(res) = g.renderer.callback_resources.get_mut::<TermResources>() {
            res.end_frame(&alive);
        }
        if std::env::var_os("TUTERM_DEBUG_FRAMES").is_some() {
            eprintln!("frame: repaint_delay={:?}", out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay));
        }
        if out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.repaint_delay.is_zero()) {
            g.window.request_redraw();
        }
        self.gfx = Some(g);
    }

    fn init_gfx(&mut self, el: &ActiveEventLoop) -> Result<(), String> {
        let attrs = Window::default_attributes()
            .with_title("tuterm")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 800.0));
        let window = Arc::new(el.create_window(attrs).map_err(|e| e.to_string())?);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(el.owned_display_handle()))
        });
        let surface = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| format!("no hay adaptador Vulkan: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("tuterm"),
            // Con `Performance`, wgpu reserva unos 240 MB de memoria de GPU en la Intel Iris Xe.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&adapter);
        // egui mezcla los colores bien sobre un formato de 8 bits sin sRGB.
        let format = [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm]
            .into_iter()
            .find(|f| caps.formats.contains(f))
            .unwrap_or(caps.formats[0]);
        if std::env::var_os("TUTERM_DEBUG_FRAMES").is_some() {
            eprintln!("formatos de superficie: {:?}, elegido {format:?}", caps.formats);
        }
        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: Default::default(),
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let egui = egui::Context::default();
        egui.set_visuals(egui::Visuals::dark());
        let egui_state = egui_winit::State::new(
            egui.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let mut renderer = egui_wgpu::Renderer::new(&device, format, egui_wgpu::RendererOptions::default());
        let font_px = self.font_pt * 4.0 / 3.0 * window.scale_factor() as f32;
        let res = TermResources::new(&device, &queue, format, &self.config.font_family, font_px);
        self.cell_px = res.cell_px;
        self.scale = window.scale_factor() as f32;
        renderer.callback_resources.insert(res);
        self.gfx = Some(Gfx { window, surface, device, queue, surface_config, egui, egui_state, renderer });
        Ok(())
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        if let Err(e) = self.init_gfx(el) {
            eprintln!("tuterm: no se pudo iniciar la ventana: {e}");
            el.exit();
            return;
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| home());
        let argv = std::mem::take(&mut self.first_command);
        if self.open_tab(&cwd, &argv).is_none() {
            el.exit();
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        let UserEvent::Pane(event) = event;
        if std::env::var_os("TUTERM_DEBUG_FRAMES").is_some() {
            eprintln!("evento: {event:?}");
        }
        match event {
            PaneEvent::Wakeup(_) => self.redraw(),
            PaneEvent::Title(id, title) => {
                if let Some(p) = self.panes.get_mut(&id) {
                    p.title = title;
                }
                self.redraw();
            }
            PaneEvent::Exit(id) => self.close_pane(id, el),
            PaneEvent::ClipboardStore(text) => {
                if let Some(g) = &self.gfx {
                    g.egui.copy_text(text);
                }
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(g) = self.gfx.as_mut() else { return };
        let response = g.egui_state.on_window_event(&g.window, &event);
        // egui-winit pide repintar también al recibir `RedrawRequested`: hacerle caso redibuja sin parar.
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            g.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                g.surface_config.width = size.width.max(1);
                g.surface_config.height = size.height.max(1);
                g.surface.configure(&g.device, &g.surface_config);
                g.window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => self.set_font_pt(self.font_pt),
            WindowEvent::Focused(f) => {
                self.focused = f;
                self.redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.mods = Mods { ctrl: s.control_key(), shift: s.shift_key(), alt: s.alt_key() };
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if self.shortcut(&event.logical_key) {
                    return;
                }
                let wants_keyboard = self.gfx.as_ref().is_some_and(|g| g.egui.egui_wants_keyboard_input());
                if !wants_keyboard && !matches!(event.logical_key, Key::Named(NamedKey::Super)) {
                    self.key_to_pane(&event);
                }
            }
            WindowEvent::RedrawRequested => {
                self.frame();
                if self.exit_requested {
                    el.exit();
                }
            }
            _ => {}
        }
    }
}

/// Copia una textura de la ventana a un PPM (RGB sin comprimir). Solo para `TUTERM_SCREENSHOT`.
fn save_ppm(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture, format: wgpu::TextureFormat, path: &Path) {
    let (w, h) = (tex.width(), tex.height());
    let row = (w * 4).div_ceil(256) * 256;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("captura"),
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        tex.size(),
    );
    queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let Ok(data) = buf.slice(..).get_mapped_range() else {
        eprintln!("aviso: no se pudo leer la captura");
        return;
    };
    let bgra = matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            let i = (y * row + x * 4) as usize;
            let px = &data[i..i + 4];
            out.extend(if bgra { [px[2], px[1], px[0]] } else { [px[0], px[1], px[2]] });
        }
    }
    if let Err(e) = std::fs::write(path, out) {
        eprintln!("aviso: no se pudo guardar la captura en {}: {e}", path.display());
    }
}
