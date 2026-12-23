//! Ventana «Estadísticas de uso»: mapa de calor de tokens por día de la semana y hora local, totales del periodo y
//! coste por modelo (con `pricing.toml`).
//!
//! Los transcripts no se leen en este proceso: `stats::load` llega a ~125 MB. `StatsView::load` lanza el propio
//! binario con `--stats-json` (`child_main`) en un hilo; el hijo usa la caché de `stats`, imprime un `Report` en JSON
//! y sale, y la memoria vuelve al sistema con él. Cerrada, la ventana es `None` en `App` y no cuesta nada.

use crate::config::{Rgb, Theme};
use crate::module_view::{button_with, caption, title_ui};
use crate::skins::{Look, Skin};
use crate::themes::Palette;
use crate::themes::scale::{LINE, S1, S2, S3, SMALL, TEXT};
use crate::viewer::rgb;
use egui::{Align2, Color32, FontId, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

/// Opción oculta con la que `main` ejecuta `child_main`: `arusty --stats-json <7d|30d|all> [--project <nombre>]`.
pub const FLAG: &str = "--stats-json";

/// Celda del mapa de calor (ancho y alto) y hueco entre celdas.
const CELL: Vec2 = vec2(18.0, 16.0);
const CELL_GAP: f32 = 2.0;
/// Columna de los días a la izquierda del mapa y fila de las horas encima.
const DAY_W: f32 = 44.0;
const HOURS_H: f32 = 18.0;
/// Cada cuántas horas lleva rótulo el eje.
const HOUR_STEP: usize = 3;
/// Cuánto texto lleva el fondo de una celda sin uso.
const EMPTY_MIX: f32 = 0.08;
/// Niveles de color de una celda con uso: cuartos del máximo, como `arusty-stats --calor`.
const LEVELS: u64 = 4;
/// Parte del ancho de la columna del modelo y de la de tokens en la tabla por modelo; el resto es la del coste.
const MODEL_SHARE: f32 = 0.45;
const TOKENS_SHARE: f32 = 0.25;
/// Cifras por fila en los totales del periodo.
const TOTALS_COLUMNS: usize = 4;
/// Largo máximo del nombre del proyecto en su botón.
const PROJECT_CHARS: usize = 24;

const DAYS: [&str; 7] = ["lunes", "martes", "miércoles", "jueves", "viernes", "sábado", "domingo"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Week,
    Month,
    All,
}

impl Period {
    pub const ALL: [Period; 3] = [Period::Week, Period::Month, Period::All];

    /// Argumento de `--stats-json`, el mismo que `arusty-stats --since`.
    pub fn arg(self) -> &'static str {
        match self {
            Period::Week => "7d",
            Period::Month => "30d",
            Period::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Period::Week => "7 días",
            Period::Month => "30 días",
            Period::All => "Todo",
        }
    }

    fn from_arg(s: &str) -> Option<Period> {
        Period::ALL.into_iter().find(|p| p.arg() == s)
    }

    fn since(self, now: chrono::DateTime<chrono::Utc>) -> Option<chrono::DateTime<chrono::Utc>> {
        match self {
            Period::Week => Some(now - chrono::Duration::days(7)),
            Period::Month => Some(now - chrono::Duration::days(30)),
            Period::All => None,
        }
    }
}

/// Lo que imprime el hijo: solo lo que pinta la ventana (sin la lista de sesiones del `Summary`, que es la parte grande).
#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub totals: stats::Totals,
    pub sessions: usize,
    pub active_secs: u64,
    /// Tokens totales por día de la semana local (0 = lunes) y hora local (`Summary::heatmap`).
    pub heatmap: [[u64; 24]; 7],
    /// De más a menos tokens.
    pub by_model: Vec<stats::Row>,
    /// `None` sin `pricing.toml` o con él roto.
    pub cost: Option<stats::Cost>,
    /// `pricing.toml` existe pero no se pudo leer.
    pub pricing_error: Option<String>,
}

/// Los argumentos que siguen a `--stats-json`: el periodo y, con `--project`, el proyecto.
pub fn parse_args(args: &[String]) -> Result<(Period, Option<String>), String> {
    let usage = || format!("uso: arusty {FLAG} <7d|30d|all> [--project <nombre>]");
    let period = args.first().and_then(|a| Period::from_arg(a)).ok_or_else(usage)?;
    match &args[1..] {
        [] => Ok((period, None)),
        [flag, name] if flag == "--project" && !name.is_empty() => Ok((period, Some(name.clone()))),
        _ => Err(usage()),
    }
}

/// `arusty --stats-json …`: lee los transcripts con la caché de `stats`, imprime el `Report` en una línea y sale.
pub fn child_main(args: &[String]) -> ! {
    let (period, project) = parse_args(args).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2)
    });
    let filter = stats::Filter { since: period.since(chrono::Utc::now()), project, agent: None };
    let data = stats::load_cached(&stats::default_roots(), Some(&stats::default_cache()));
    let s = stats::summarize(&data, &filter);
    let (cost, pricing_error) = match stats::Pricing::load(&stats::default_pricing()) {
        Ok(p) => (p.map(|p| p.cost(&s)), None),
        Err(e) => (None, Some(e)),
    };
    let report = Report {
        totals: s.totals,
        sessions: s.sessions,
        active_secs: s.active_secs,
        heatmap: s.heatmap,
        by_model: s.by_model,
        cost,
        pricing_error,
    };
    println!("{}", serde_json::to_string(&report).expect("Report siempre serializa"));
    std::process::exit(0)
}

/// La salida del hijo: el `Report` si salió bien; si no, la última línea de su stderr.
pub fn parse_output(ok: bool, stdout: &[u8], stderr: &[u8]) -> Result<Report, String> {
    if !ok {
        let err = String::from_utf8_lossy(stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("salió con error");
        return Err(last.trim().to_string());
    }
    serde_json::from_slice(stdout).map_err(|e| format!("respuesta no válida: {e}"))
}

/// Nivel de color de una celda con `v` tokens si la más alta tiene `max`: 0 sin uso; si no, de 1 a `LEVELS`.
pub fn level(v: u64, max: u64) -> u64 {
    if v == 0 || max == 0 { 0 } else { (v.min(max) * LEVELS).div_ceil(max) }
}

/// Color de una celda: `empty` sin uso; con uso, de un cuarto a todo el camino entre `empty` y `full`.
pub fn cell_color(v: u64, max: u64, empty: Rgb, full: Rgb) -> Rgb {
    crate::themes::mix(empty, full, level(v, max) as f32 / LEVELS as f32)
}

/// Celda (día, hora) en `offset` puntos desde la esquina de arriba a la izquierda de la rejilla. Los huecos cuentan
/// como la celda de su izquierda o de arriba.
fn cell_at(offset: Vec2) -> Option<(usize, usize)> {
    let (d, h) = ((offset.y / (CELL.y + CELL_GAP)).floor(), (offset.x / (CELL.x + CELL_GAP)).floor());
    (offset.x >= 0.0 && offset.y >= 0.0 && d < 7.0 && h < 24.0).then_some((d as usize, h as usize))
}

/// `3h 05m`.
fn duration(secs: u64) -> String {
    format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
}

/// Un resultado del hilo que lanza al hijo. `generation` descarta los de una elección anterior.
struct Loaded {
    generation: u64,
    project: String,
    result: Result<Report, String>,
}

pub struct StatsView {
    period: Period,
    /// Solo el proyecto del panel con foco al abrir la ventana.
    only_project: bool,
    cwd: PathBuf,
    /// Nombre del proyecto de `cwd`; lo resuelve el hilo (sube hasta `.git`), vacío hasta la primera lectura.
    project: String,
    /// Último resultado. `None` hasta el primero; con una lectura en marcha se sigue enseñando el anterior.
    report: Option<Result<Report, String>>,
    loading: bool,
    generation: u64,
    tx: mpsc::Sender<Loaded>,
    rx: mpsc::Receiver<Loaded>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl StatsView {
    /// Abre la ventana sobre los últimos 30 días y lanza la primera lectura. `wake` pide un frame al llegar los datos.
    pub fn new(cwd: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> StatsView {
        let (tx, rx) = mpsc::channel();
        let mut v = StatsView {
            period: Period::Month,
            only_project: false,
            cwd,
            project: String::new(),
            report: None,
            loading: false,
            generation: 0,
            tx,
            rx,
            wake: Arc::new(wake),
        };
        v.load();
        v
    }

    /// Lanza `arusty --stats-json` en un hilo con el periodo y el filtro elegidos.
    fn load(&mut self) {
        self.generation += 1;
        self.loading = true;
        let (generation, period, only, tx, wake) = (self.generation, self.period, self.only_project, self.tx.clone(), self.wake.clone());
        let cwd = self.cwd.to_string_lossy().into_owned();
        let spawned = std::thread::Builder::new().name("arusty-estadisticas".into()).spawn(move || {
            let project = stats::resolve_project(&cwd);
            // En Linux, `/proc/self/exe` y no `current_exe`: sigue valiendo si el binario se reinstala con Arusty abierto.
            // Windows no deja sobrescribir un `.exe` abierto, así que ahí basta `current_exe`.
            let exe = if cfg!(unix) { std::path::PathBuf::from("/proc/self/exe") } else { std::env::current_exe().unwrap_or_default() };
            let mut cmd = std::process::Command::new(exe);
            cmd.arg(FLAG).arg(period.arg()).stdin(std::process::Stdio::null());
            if only {
                cmd.arg("--project").arg(&project);
            }
            let result = match cmd.output() {
                Ok(o) => parse_output(o.status.success(), &o.stdout, &o.stderr),
                Err(e) => Err(format!("no se pudo lanzar Arusty: {e}")),
            };
            if tx.send(Loaded { generation, project, result }).is_ok() {
                wake();
            }
        });
        if let Err(e) = spawned {
            self.report = Some(Err(format!("no se pudo crear el hilo: {e}")));
            self.loading = false;
        }
    }

    /// Pinta la ventana con la skin. Devuelve `false` cuando el usuario la cierra.
    pub fn show(&mut self, ctx: &egui::Context, theme: &Theme, pal: &Palette, skin: Skin) -> bool {
        while let Ok(l) = self.rx.try_recv() {
            if l.generation == self.generation {
                self.project = l.project;
                self.report = Some(l.result);
                self.loading = false;
            }
        }
        let look = crate::skins::look(skin, theme, pal);
        let chrome = crate::skins::chrome(skin, theme, pal);
        let mut open = true;
        egui::Window::new("Estadísticas de uso")
            .id(egui::Id::unique("estadisticas"))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let mut body = |ui: &mut egui::Ui| open = self.body(ui, theme, &look);
                // Como «Copiar rápido»: la tarjeta del chat en «Retro» y «Píxel»; un marco fino y recto en las demás.
                match skin {
                    Skin::Retro => crate::chat_view::card(ui, (theme, pal, &look), rgb(look.accent), body),
                    Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::chat_view::card(ui, (theme, pal, &look), crate::conversation_view::pix::USER_BORDER, body),
                    Skin::Clasico | Skin::Terminal => {
                        let border = if skin == Skin::Clasico { rgb(crate::skins::blue(theme)) } else { pal.border };
                        egui::Frame::NONE
                            .fill(rgb(look.bg))
                            .stroke(Stroke::new(LINE, border))
                            .inner_margin(egui::Margin::same(S3 as i8))
                            .show(ui, |ui| {
                                crate::module_view::style(ui, &look, &chrome);
                                body(ui)
                            });
                    }
                }
            });
        open
    }

    /// Título, periodo, filtro y el informe. Devuelve `false` si se pulsa «Cerrar».
    fn body(&mut self, ui: &mut egui::Ui, theme: &Theme, look: &Look) -> bool {
        let (fg, weak) = (rgb(look.fg), rgb(look.weak));
        ui.set_width(DAY_W + 24.0 * (CELL.x + CELL_GAP));
        ui.visuals_mut().override_text_color = Some(fg);
        let mut open = true;
        ui.horizontal(|ui| {
            let title = if look.skin == Skin::Retro { look.accent } else { look.fg };
            title_ui(ui, look, "Estadísticas de uso", rgb(title));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                open = !button_with(ui, look, "Cerrar", true, None).clicked();
            });
        });
        ui.add_space(S2);
        let selected = (rgb(look.accent), rgb(crate::skins::on_fill(look.accent, theme)));
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            for p in Period::ALL {
                if button_with(ui, look, p.label(), true, (p == self.period).then_some(selected)).clicked() && p != self.period {
                    self.period = p;
                    changed = true;
                }
            }
            ui.add_space(S2);
            let name: String = self.project.chars().take(PROJECT_CHARS).collect();
            let label = if name.is_empty() { "Solo este proyecto".to_string() } else { format!("Solo {name}") };
            let r = button_with(ui, look, &label, true, self.only_project.then_some(selected));
            if r.on_hover_text("Solo el proyecto del panel que tenía el foco al abrir la ventana").clicked() {
                self.only_project = !self.only_project;
                changed = true;
            }
            if self.loading && self.report.is_some() {
                ui.label(RichText::new(caption(look, "Cargando…")).color(weak));
            }
        });
        if changed {
            self.load();
        }
        ui.add_space(S2);
        ui.separator();
        match &self.report {
            None => {
                ui.label(RichText::new(caption(look, "Cargando…")).color(weak));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("No se pudo leer el uso: {e}")).color(rgb(look.error)));
            }
            Some(Ok(r)) if r.totals.requests == 0 => {
                ui.label(RichText::new(caption(look, "No hay peticiones en este periodo.")).color(weak));
            }
            Some(Ok(r)) => {
                totals_ui(ui, look, r);
                ui.add_space(S3);
                title_ui(ui, look, "Tokens por día y hora", weak);
                ui.add_space(S1);
                heatmap_ui(ui, look, theme, &r.heatmap);
                ui.add_space(S3);
                models_ui(ui, look, r);
            }
        }
        open
    }
}

/// Las cifras del periodo: valor arriba y rótulo debajo, y el coste si hay `pricing.toml`.
fn totals_ui(ui: &mut egui::Ui, look: &Look, r: &Report) {
    let (fg, weak) = (rgb(look.fg), rgb(look.weak));
    let t = &r.totals;
    let cells = [
        (stats::human(t.total()), "tokens"),
        (stats::human(t.input_total()), "entrada"),
        (format!("{:.0} %", t.cache_pct()), "de caché"),
        (stats::human(t.output), "salida"),
        (r.sessions.to_string(), "sesiones"),
        (t.requests.to_string(), "peticiones"),
        (duration(r.active_secs), "activo"),
    ];
    // Columnas de ancho fijo: en una `Grid` o con `horizontal_wrapped` las cifras se estrechaban y partían el rótulo.
    let col_w = ui.available_width() / TOTALS_COLUMNS as f32;
    for row in cells.chunks(TOTALS_COLUMNS) {
        columns(ui, &[col_w; TOTALS_COLUMNS][..row.len()], |ui, i| {
            ui.label(RichText::new(&row[i].0).size(TEXT).strong().color(fg));
            title_ui(ui, look, row[i].1, weak);
        });
        ui.add_space(S2);
    }
    // El coste va en su línea: «12.34 $ + sin precio» no cabe en una columna.
    match (&r.cost, &r.pricing_error) {
        (Some(c), _) => {
            ui.horizontal(|ui| {
                title_ui(ui, look, "coste", weak);
                ui.label(RichText::new(c.text()).size(TEXT).strong().color(fg));
            });
        }
        (None, Some(e)) => {
            ui.label(RichText::new(format!("Sin coste: {e}")).color(rgb(look.error)));
        }
        (None, None) => {
            let path = stats::default_pricing();
            ui.label(RichText::new(format!("Sin coste: falta {}", path.display())).size(SMALL).color(weak));
        }
    }
}

/// Una fila de columnas de los anchos `widths` (con `S2` de hueco entre ellas), de arriba abajo; `add` pinta la columna `i`.
fn columns(ui: &mut egui::Ui, widths: &[f32], mut add: impl FnMut(&mut egui::Ui, usize)) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = S2;
        for (i, &w) in widths.iter().enumerate() {
            let w = w - S2;
            ui.allocate_ui_with_layout(vec2(w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(w);
                add(ui, i);
            });
        }
    });
}

/// Colores de una celda sin uso y de la de más uso. «Retro» calienta en el verde del fósforo, «Clásico» en el azul de
/// htop y las demás en el color de Claude; «Píxel» deja las vacías como los bloques vacíos de sus barras.
fn heat_colors(look: &Look, theme: &Theme) -> (Rgb, Rgb) {
    let empty = crate::themes::mix(look.bg, look.fg, EMPTY_MIX);
    match look.skin {
        Skin::Clasico => (empty, crate::skins::blue(theme)),
        Skin::Retro => (empty, look.fg),
        Skin::Terminal => (empty, look.accent),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
            let c = crate::conversation_view::pix::tool_border();
            ([c.r(), c.g(), c.b()], look.accent)
        }
    }
}

/// Un rótulo de los ejes del mapa, monoespaciado en todas las skins: la letra de píxeles no cabe en una celda.
fn paint_label(p: &egui::Painter, look: &Look, at: egui::Pos2, text: &str, color: Color32) {
    p.text(at, Align2::LEFT_CENTER, caption(look, text), FontId::monospace(SMALL), color);
}

/// La rejilla de 7 × 24 celdas, con los días a la izquierda, las horas encima, un tooltip por celda y la leyenda.
fn heatmap_ui(ui: &mut egui::Ui, look: &Look, theme: &Theme, cells: &[[u64; 24]; 7]) {
    let (fg, weak) = (rgb(look.fg), rgb(look.weak));
    let (empty, full) = heat_colors(look, theme);
    let max = cells.iter().flatten().copied().max().unwrap_or(0);
    let step = CELL + Vec2::splat(CELL_GAP);
    let size = vec2(DAY_W + 24.0 * step.x, HOURS_H + 7.0 * step.y);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter_at(rect);
    let grid = rect.min + vec2(DAY_W, HOURS_H);
    for h in (0..24).step_by(HOUR_STEP) {
        paint_label(&p, look, pos2(grid.x + h as f32 * step.x, rect.min.y + HOURS_H / 2.0), &h.to_string(), weak);
    }
    for (d, row) in cells.iter().enumerate() {
        let short: String = DAYS[d].chars().take(3).collect();
        paint_label(&p, look, pos2(rect.min.x, grid.y + d as f32 * step.y + CELL.y / 2.0), &short, weak);
        for (h, &v) in row.iter().enumerate() {
            let cell = Rect::from_min_size(grid + vec2(h as f32 * step.x, d as f32 * step.y), CELL);
            p.rect_filled(cell, look.radius, rgb(cell_color(v, max, empty, full)));
        }
    }
    let hovered = response.hover_pos().and_then(|pos| cell_at(pos - grid));
    if let Some((d, h)) = hovered {
        let cell = Rect::from_min_size(grid + vec2(h as f32 * step.x, d as f32 * step.y), CELL);
        p.rect_stroke(cell, look.radius, Stroke::new(LINE, fg), StrokeKind::Outside);
        let v = cells[d][h];
        response.on_hover_text_at_pointer(format!("{}, {h:02}:00–{:02}:00\n{} tokens", DAYS[d], (h + 1) % 24, stats::human(v)));
    }
    // Leyenda: «menos», una muestra por nivel, «más» y el máximo.
    ui.add_space(S1);
    ui.horizontal(|ui| {
        title_ui(ui, look, "menos", weak);
        for l in 0..=LEVELS {
            let (r, _) = ui.allocate_exact_size(CELL, Sense::hover());
            ui.painter().rect_filled(r, look.radius, rgb(cell_color(l, LEVELS, empty, full)));
        }
        title_ui(ui, look, "más", weak);
        ui.add_space(S2);
        ui.label(RichText::new(format!("máximo {} en una hora", stats::human(max))).size(SMALL).color(weak));
    });
}

/// Tokens y coste por modelo, de más a menos tokens. Un modelo sin precio dice «sin precio», nunca 0 $.
fn models_ui(ui: &mut egui::Ui, look: &Look, r: &Report) {
    let (fg, weak) = (rgb(look.fg), rgb(look.weak));
    let w = ui.available_width();
    let widths = [w * MODEL_SHARE, w * TOKENS_SHARE, w * (1.0 - MODEL_SHARE - TOKENS_SHARE)];
    let n = if r.cost.is_some() { 3 } else { 2 };
    columns(ui, &widths[..n], |ui, i| title_ui(ui, look, ["Modelo", "Tokens", "Coste"][i], weak));
    for (i, row) in r.by_model.iter().enumerate().filter(|(_, row)| row.totals.total() > 0) {
        let cost = r.cost.as_ref().and_then(|c| c.by_model.get(i));
        columns(ui, &widths[..n], |ui, col| match col {
            0 => {
                let name = RichText::new(crate::chat_state::model_label(&row.key)).color(fg);
                ui.add(egui::Label::new(name).truncate()).on_hover_text(&row.key);
            }
            1 => {
                ui.label(RichText::new(stats::human(row.totals.total())).monospace().color(fg));
            }
            _ => {
                if let Some(m) = cost {
                    ui.label(RichText::new(m.text()).monospace().color(if m.usd.is_some() { fg } else { weak }));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn opcion_stats_json() {
        assert_eq!(parse_args(&args(&["7d"])), Ok((Period::Week, None)));
        assert_eq!(parse_args(&args(&["all", "--project", "arusty"])), Ok((Period::All, Some("arusty".into()))));
        for bad in [&[][..], &["90d"], &["30d", "--project"], &["30d", "--project", ""], &["30d", "x", "y"]] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
        for p in Period::ALL {
            assert_eq!(Period::from_arg(p.arg()), Some(p));
        }
        let now = chrono::Utc::now();
        assert_eq!(Period::Week.since(now), Some(now - chrono::Duration::days(7)));
        assert_eq!(Period::All.since(now), None);
    }

    #[test]
    fn nivel_y_color_de_una_celda() {
        assert_eq!(level(0, 100), 0);
        assert_eq!(level(5, 0), 0, "sin máximo no hay color");
        assert_eq!(level(1, 100), 1, "un solo token ya se ve");
        assert_eq!(level(25, 100), 1);
        assert_eq!(level(26, 100), 2);
        assert_eq!(level(100, 100), LEVELS);
        let (empty, full) = ([0, 0, 0], [200, 100, 40]);
        assert_eq!(cell_color(0, 100, empty, full), empty);
        assert_eq!(cell_color(100, 100, empty, full), full);
        assert_eq!(cell_color(50, 100, empty, full), crate::themes::mix(empty, full, 0.5));
    }

    #[test]
    fn celda_bajo_el_raton() {
        let step = CELL + Vec2::splat(CELL_GAP);
        assert_eq!(cell_at(vec2(1.0, 1.0)), Some((0, 0)));
        assert_eq!(cell_at(vec2(step.x * 23.5, step.y * 6.5)), Some((6, 23)));
        assert_eq!(cell_at(vec2(step.x * 24.0, 1.0)), None);
        assert_eq!(cell_at(vec2(1.0, step.y * 7.0)), None);
        assert_eq!(cell_at(vec2(-1.0, 1.0)), None);
    }

    #[test]
    fn salida_del_hijo() {
        let r = Report {
            totals: stats::Totals { requests: 2, input: 10, output: 5, ..Default::default() },
            sessions: 1,
            active_secs: 60,
            heatmap: [[0; 24]; 7],
            by_model: vec![],
            cost: None,
            pricing_error: None,
        };
        let json = serde_json::to_vec(&r).unwrap();
        let back = parse_output(true, &json, b"").unwrap();
        assert_eq!((back.totals.total(), back.sessions, back.active_secs), (15, 1, 60));
        assert_eq!(parse_output(false, b"", b"aviso: x\nuso: arusty --stats-json\n\n").unwrap_err(), "uso: arusty --stats-json");
        assert_eq!(parse_output(false, b"", b"").unwrap_err(), "salió con error");
        assert!(parse_output(true, b"no es json", b"").unwrap_err().starts_with("respuesta no válida"));
    }
}
