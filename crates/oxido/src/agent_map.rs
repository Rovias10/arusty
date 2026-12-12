//! Ventana «Mapa de agentes»: un carril por agente sobre una línea de tiempo, con la sesión principal arriba.
//! Los datos llegan de `agents::watch`; la ventana solo pinta la última lista recibida.

use crate::agents::{self, Feed, Run, Status};
use crate::config::{Rgb, Theme};
use crate::sidebar::tokens;
use crate::themes::Palette;
use crate::themes::scale::{FIGURE, RADIUS, S1, S2, S3, SMALL, TEXT};
use egui::{Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use std::time::Duration;

const LANE_H: f32 = 30.0;
const BAR_H: f32 = 22.0;
const AXIS_H: f32 = 22.0;
/// Separación mínima entre dos marcas del eje, en puntos.
const TICK_GAP: f32 = 90.0;
/// Pasos posibles del eje, en segundos.
const STEPS: [i64; 16] = [10, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800];

/// Resumen de la cabecera. Se calcula al recibir datos, no en cada frame.
#[derive(Default)]
struct Summary {
    agents: usize,
    tokens: u64,
    span_ms: i64,
    max_concurrent: usize,
    /// Tipos de agente con su número, en orden de aparición.
    kinds: Vec<(String, usize)>,
    working: bool,
    /// Coste de la sesión y parte de los subagentes (`agents::cost_split`).
    cost: Option<(f64, f64)>,
    /// Subagentes reanudados con la caché caducada.
    cold: usize,
}

pub struct AgentMap {
    pub session: String,
    /// Título de la sesión; vacío hasta que la barra lateral lo conozca.
    pub title: String,
    feed: Feed,
    runs: Vec<Run>,
    summary: Summary,
    loaded: bool,
}

impl AgentMap {
    pub fn new(session: String, title: String, wake: impl Fn() + Send + 'static) -> AgentMap {
        let feed = agents::watch(session.clone(), wake);
        AgentMap { session, title, feed, runs: vec![], summary: Summary::default(), loaded: false }
    }

    /// Pinta la ventana. Devuelve `false` cuando el usuario la cierra.
    /// `pal`: colores de texto de la interfaz; `pal.weak` se lee también en los temas claros.
    pub fn show(&mut self, ctx: &egui::Context, theme: &Theme, pal: &Palette) -> bool {
        while let Ok(runs) = self.feed.rx.try_recv() {
            self.summary = summarize(&runs);
            self.runs = runs;
            self.loaded = true;
        }
        let screen = ctx.content_rect();
        let bg = rgb(theme.background);
        let fg = rgb(theme.foreground);
        let mut open = true;
        // Sin la barra de título de egui, que es gris y no sigue el tema: la cabecera la pinta `header`.
        egui::Window::new("Mapa de agentes")
            .id(egui::Id::unique("mapa-agentes"))
            .title_bar(false)
            .collapsible(false)
            .resizable(true)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(screen.center())
            .default_size(vec2((screen.width() * 0.86).min(1500.0), (screen.height() * 0.8).min(900.0)))
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(mix(bg, fg, 0.03))
                    .stroke(Stroke::new(1.0, mix(bg, fg, 0.14)))
                    .corner_radius(RADIUS * 2.0)
                    .inner_margin(egui::Margin::symmetric((S3 * 2.0) as i8, (S2 * 2.0) as i8)),
            )
            .show(ctx, |ui| {
                ui.visuals_mut().override_text_color = Some(fg);
                open = self.header(ui, fg);
                self.body(ui, theme, pal);
            });
        if open && self.summary.working {
            // El borde de los agentes que trabajan cambia de intensidad dos veces por segundo, no en cada vsync.
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        open
    }

    /// Título y botón de cerrar. Devuelve `false` si se pulsa cerrar.
    fn header(&self, ui: &mut egui::Ui, fg: Color32) -> bool {
        let mut open = true;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Mapa de agentes").size(FIGURE).strong().color(fg));
            if !self.title.is_empty() {
                ui.label(RichText::new(format!("·  {}", self.title)).size(FIGURE).color(fg.gamma_multiply(0.6)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Una cruz dibujada: las fuentes de egui no garantizan el glifo.
                let (rect, r) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                if r.hovered() {
                    ui.painter().rect_filled(rect, RADIUS, fg.gamma_multiply(0.1));
                }
                let c = rect.center();
                let stroke = Stroke::new(1.5, fg.gamma_multiply(if r.hovered() { 0.9 } else { 0.5 }));
                for d in [vec2(5.0, 5.0), vec2(5.0, -5.0)] {
                    ui.painter().line_segment([c - d, c + d], stroke);
                }
                open = !r.on_hover_text("Cerrar (Ctrl+Shift+M)").clicked();
            });
        });
        ui.add_space(S3);
        open
    }

    fn body(&self, ui: &mut egui::Ui, theme: &Theme, pal: &Palette) {
        let fg = rgb(theme.foreground);
        let weak = pal.weak;
        if self.runs.is_empty() {
            let text = if self.loaded { "No hay transcripts de esta sesión." } else { "Leyendo los transcripts…" };
            ui.centered_and_justified(|ui| ui.label(RichText::new(text).color(weak).size(TEXT)));
            return;
        }
        let s = &self.summary;
        ui.add_space(S2);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = S3 * 3.0;
            stat(ui, &s.agents.to_string(), if s.agents == 1 { "subagente" } else { "subagentes" }, fg, weak);
            stat(ui, &tokens(s.tokens), "tokens", fg, weak);
            stat(ui, &duration_text(s.span_ms), "duración", fg, weak);
            stat(ui, &s.max_concurrent.to_string(), "a la vez como máximo", fg, weak);
            if let Some((usd, share)) = s.cost {
                stat(ui, &crate::savings::approx(usd), &format!("subagentes: {:.0} % de la sesión", share * 100.0), fg, weak);
            }
            if s.cold > 0 {
                stat(ui, &s.cold.to_string(), "reanudados en frío", rgb(theme.ansi[3]), weak);
            }
        });
        ui.add_space(S3);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = S2 * 2.0;
            for (kind, n) in &s.kinds {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.5, kind_color(theme, kind));
                ui.add_space(-S3);
                ui.label(RichText::new(format!("{kind}  {n}")).size(SMALL).color(weak));
            }
        });
        ui.add_space(S3);
        let line = ui.available_rect_before_wrap();
        ui.painter().hline(line.x_range(), line.top(), Stroke::new(1.0, fg.gamma_multiply(0.1)));
        ui.add_space(S2);
        self.timeline(ui, theme, pal);
    }

    fn timeline(&self, ui: &mut egui::Ui, theme: &Theme, pal: &Palette) {
        let fg = rgb(theme.foreground);
        let bg = rgb(theme.background);
        let now = chrono::Utc::now().timestamp_millis();
        // Un agente que trabaja llega hasta ahora aunque su última línea sea anterior.
        let end_of = |r: &Run| if r.status == Status::Working { r.end.max(now) } else { r.end };
        let t0 = self.runs.iter().map(|r| r.start).min().unwrap_or(0);
        let t1 = self.runs.iter().map(end_of).max().unwrap_or(t0).max(t0 + 1000);

        let width = ui.available_width();
        // Hueco a la derecha para las etiquetas que no caben en su barra.
        let (axis, _) = ui.allocate_exact_size(vec2(width, AXIS_H), Sense::hover());
        let plot = axis.x_range().shrink(S2);
        let x_of = |t: i64| plot.min + (t - t0) as f32 / (t1 - t0) as f32 * plot.span();
        let offset = chrono::Local::now().offset().local_minus_utc() as i64 * 1000;
        let (step, marks) = ticks(t0, t1, plot.span(), TICK_GAP, offset);
        let fmt = if t1 - t0 > 86_400_000 { "%d/%m %H:%M" } else if step < 60_000 { "%H:%M:%S" } else { "%H:%M" };
        for &t in &marks {
            let label = chrono::DateTime::from_timestamp_millis(t).map(|d| d.with_timezone(&chrono::Local).format(fmt).to_string());
            ui.painter().text(pos2(x_of(t), axis.center().y), Align2::CENTER_CENTER, label.unwrap_or_default(), FontId::proportional(SMALL), pal.weak);
        }

        let breath = if self.summary.working { 0.5 + 0.5 * (ui.input(|i| i.time) * std::f64::consts::PI).sin() as f32 } else { 0.0 };
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let (area, _) = ui.allocate_exact_size(vec2(width, LANE_H * self.runs.len() as f32 + S2), Sense::hover());
            let painter = ui.painter_at(area.expand2(vec2(0.0, S1)));
            for &t in &marks {
                painter.vline(x_of(t), area.y_range(), Stroke::new(1.0, fg.gamma_multiply(0.06)));
            }
            let lane = |i: usize| Rect::from_min_size(pos2(area.min.x, area.min.y + S1 + i as f32 * LANE_H), vec2(width, LANE_H));
            let bar = |i: usize| {
                let r = &self.runs[i];
                let (a, b) = (x_of(r.start), x_of(end_of(r)).max(x_of(r.start) + 4.0));
                Rect::from_min_max(pos2(a, lane(i).center().y - BAR_H / 2.0), pos2(b, lane(i).center().y + BAR_H / 2.0))
            };
            let color = |r: &Run| if r.parent.is_none() { mix(bg, fg, 0.22) } else { kind_color(theme, &r.kind) };

            // Las uniones van debajo de las barras: del padre, a la hora de inicio del hijo, hasta el centro del hijo.
            for (i, r) in self.runs.iter().enumerate() {
                let Some(p) = r.parent else { continue };
                let (pb, cb) = (bar(p), bar(i));
                let x = cb.min.x;
                painter.line_segment([pos2(x, pb.bottom()), pos2(x, cb.center().y)], Stroke::new(1.0, fg.gamma_multiply(0.28)));
                painter.circle_filled(pos2(x, pb.bottom()), 2.5, color(r));
            }

            for (i, r) in self.runs.iter().enumerate() {
                let rect = bar(i);
                let c = color(r);
                let response = ui.interact(lane(i), ui.scope_id().with(("agente", i)), Sense::hover());
                let hovered = response.hovered();
                if hovered {
                    painter.rect_filled(lane(i), RADIUS, fg.gamma_multiply(0.04));
                }
                let round = CornerRadius::same((RADIUS * 2.0) as u8);
                let text_on_bar = match r.status {
                    Status::Idle if r.parent.is_some() => {
                        painter.rect_filled(rect, round, c.gamma_multiply(0.22));
                        painter.rect_stroke(rect, round, Stroke::new(1.0, c.gamma_multiply(0.7)), StrokeKind::Inside);
                        fg
                    }
                    _ => {
                        painter.rect_filled(rect, round, if hovered { mix(c, fg, 0.15) } else { c });
                        if r.parent.is_none() { fg } else { bg }
                    }
                };
                if r.status == Status::Working {
                    let ring = Stroke::new(2.0, c.gamma_multiply(0.25 + 0.75 * breath));
                    painter.rect_stroke(rect.expand(3.0), CornerRadius::same((RADIUS * 3.0) as u8), ring, StrokeKind::Inside);
                }
                label(&painter, rect, &lane_text(r, &self.title), text_on_bar, fg, area.right());
                if let Some(p) = response.hover_pos() {
                    // Tarjeta propia en vez del tooltip de egui, que es gris y no sigue el tema.
                    // En la mitad inferior de la pantalla se abre hacia arriba para no salirse.
                    let below = p.y < ui.ctx().content_rect().center().y;
                    let (pivot, offset) = if below { (Align2::LEFT_TOP, vec2(S2 * 2.0, S2 * 2.0)) } else { (Align2::LEFT_BOTTOM, vec2(S2 * 2.0, -S3)) };
                    egui::Area::new(ui.scope_id().with("tarjeta"))
                        .order(egui::Order::Tooltip)
                        .pivot(pivot)
                        .fixed_pos(p + offset)
                        .constrain(true)
                        .show(ui.ctx(), |ui| {
                            egui::Frame::new()
                                .fill(mix(bg, fg, 0.07))
                                .stroke(Stroke::new(1.0, mix(bg, fg, 0.18)))
                                .corner_radius(RADIUS * 2.0)
                                .inner_margin(S3 as i8)
                                .shadow(ui.visuals().popup_shadow)
                                .show(ui, |ui| card(ui, r, c, theme, pal));
                        });
                }
            }
        });
    }
}

fn rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Mezcla lineal de `a` hacia `b` en la proporción `t`.
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Colores del tema para los tipos de agente: morado, cian, rosa, verde, amarillo, naranja claro y sus variantes brillantes.
const PALETTE: [usize; 10] = [4, 6, 5, 2, 3, 1, 12, 14, 13, 10];

/// Índice estable en `PALETTE`: el mismo tipo da el mismo color en todas las sesiones.
/// Hash FNV-1a con la mezcla final de MurmurHash3: los bits bajos de FNV solo repartían los tipos habituales en dos colores.
pub fn kind_index(kind: &str) -> usize {
    let h = kind.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    let h = (h ^ (h >> 33)).wrapping_mul(0xff51afd7ed558ccd) >> 40;
    (h % PALETTE.len() as u64) as usize
}

fn kind_color(theme: &Theme, kind: &str) -> Color32 {
    rgb(theme.ansi[PALETTE[kind_index(kind)]])
}

fn summarize(runs: &[Run]) -> Summary {
    let subs = runs.get(1..).unwrap_or_default();
    let mut kinds: Vec<(String, usize)> = vec![];
    for r in subs {
        match kinds.iter_mut().find(|(k, _)| *k == r.kind) {
            Some((_, n)) => *n += 1,
            None => kinds.push((r.kind.clone(), 1)),
        }
    }
    let start = runs.iter().map(|r| r.start).min().unwrap_or(0);
    let end = runs.iter().map(|r| r.end).max().unwrap_or(0);
    Summary {
        agents: subs.len(),
        tokens: runs.iter().map(|r| r.tokens.total()).sum(),
        span_ms: end - start,
        max_concurrent: agents::max_concurrent(subs),
        kinds,
        working: runs.iter().any(|r| r.status == Status::Working),
        cost: agents::cost_split(runs),
        cold: subs.iter().filter(|r| r.cold > 0).count(),
    }
}

/// Rótulo del carril: quién es, y detrás modelo, coste y la marca de frío (la columna `$` de cada carril).
pub fn lane_text(r: &Run, title: &str) -> String {
    let mut text = match (r.parent, r.description.is_empty()) {
        (None, _) if title.is_empty() => "Sesión principal".into(),
        (None, _) => format!("Sesión principal · {title}"),
        (_, true) => r.kind.clone(),
        (_, false) => format!("{} · {}", r.kind, r.description),
    };
    if !r.model.is_empty() {
        text += &format!(" · {}", crate::chat_state::model_label(&r.model));
    }
    if let Some(usd) = r.usd {
        text += &format!(" · {}", crate::savings::approx(usd));
    }
    if r.cold > 0 {
        text += " · reanudado en frío";
    }
    text
}

/// Etiqueta dentro de la barra si cabe; si no, a su derecha, o a su izquierda cerca del borde.
fn label(painter: &egui::Painter, bar: Rect, text: &str, on_bar: Color32, outside: Color32, right_edge: f32) {
    let font = FontId::proportional(SMALL);
    let full = painter.layout_no_wrap(text.to_string(), font.clone(), on_bar);
    let pad = S2;
    if full.size().x + 2.0 * pad <= bar.width() {
        painter.galley(pos2(bar.min.x + pad, bar.center().y - full.size().y / 2.0), full, on_bar);
        return;
    }
    // Una barra ancha recorta el texto dentro; una estrecha lo deja fuera, entero si hay sitio.
    if bar.width() >= 140.0 {
        let job = egui::text::LayoutJob {
            wrap: egui::text::TextWrapping::truncate_at_width(bar.width() - 2.0 * pad),
            ..egui::text::LayoutJob::simple_singleline(text.to_string(), font, on_bar)
        };
        let g = painter.layout_job(job);
        painter.galley(pos2(bar.min.x + pad, bar.center().y - g.size().y / 2.0), g, on_bar);
        return;
    }
    let g = painter.layout_no_wrap(text.to_string(), font, outside.gamma_multiply(0.85));
    let y = bar.center().y - g.size().y / 2.0;
    let x = if bar.max.x + S2 + g.size().x <= right_edge { bar.max.x + S2 } else { bar.min.x - S2 - g.size().x };
    painter.galley(pos2(x, y), g, outside);
}

fn stat(ui: &mut egui::Ui, value: &str, label: &str, fg: Color32, weak: Color32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(RichText::new(value).size(FIGURE).strong().color(fg));
        ui.label(RichText::new(label).size(SMALL).color(weak));
    });
}

fn status_text(s: Status) -> &'static str {
    match s {
        Status::Done => "Terminado",
        Status::Working => "Trabajando",
        Status::Idle => "Parado",
    }
}

/// Tarjeta al pasar el ratón por un carril.
fn card(ui: &mut egui::Ui, r: &Run, color: Color32, theme: &Theme, pal: &Palette) {
    let fg = rgb(theme.foreground);
    let weak = pal.weak;
    ui.set_max_width(400.0);
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 4.5, color);
        let kind = if r.parent.is_none() { "Sesión principal" } else { r.kind.as_str() };
        ui.label(RichText::new(kind).strong().color(fg));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let c = match r.status {
                Status::Working => rgb(theme.ansi[2]),
                Status::Done => weak,
                Status::Idle => rgb(theme.ansi[3]),
            };
            ui.label(RichText::new(status_text(r.status)).size(SMALL).color(c));
        });
    });
    if !r.description.is_empty() {
        ui.label(RichText::new(&r.description).size(TEXT).color(fg));
    }
    if !r.task.is_empty() {
        ui.add_space(S2);
        ui.label(RichText::new("ENCARGO").size(SMALL).color(weak));
        let task: String = r.task.chars().take(320).collect();
        let more = if r.task.chars().count() > 320 { "…" } else { "" };
        ui.label(RichText::new(format!("{}{more}", task.trim())).size(SMALL).color(fg.gamma_multiply(0.85)));
    }
    ui.add_space(S2);
    let local = |t: i64| chrono::DateTime::from_timestamp_millis(t).map_or_else(String::new, |d| d.with_timezone(&chrono::Local).format("%H:%M").to_string());
    egui::Grid::new(("tarjeta", &r.id)).num_columns(2).spacing([S2 * 2.0, S1]).show(ui, |ui| {
        let mut row = |k: &str, v: String| {
            ui.label(RichText::new(k).size(SMALL).color(weak));
            ui.label(RichText::new(v).size(SMALL).color(fg));
            ui.end_row();
        };
        if !r.model.is_empty() {
            row("Modelo", crate::chat_state::model_label(&r.model));
        }
        row("Duración", format!("{} · {}–{}", duration_text(r.end - r.start), local(r.start), local(r.end)));
        row("Herramientas", r.tools.to_string());
        if let Some(usd) = r.usd {
            row("Coste", format!("{} a precio de lista", crate::savings::approx(usd)));
        }
        if r.cold > 0 {
            row("Reanudado en frío", format!("{} {} con la caché caducada", r.cold, if r.cold == 1 { "vez" } else { "veces" }));
        }
        let t = &r.tokens;
        row("Tokens", tokens(t.total()));
        row("  entrada", tokens(t.input));
        row("  caché leída", tokens(t.cache_read));
        row("  caché escrita", tokens(t.cache_write));
        row("  salida", tokens(t.output));
    });
}

/// «45 s», «26 min», «3 h 05 min» o «2 d 4 h».
pub fn duration_text(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        3600..86400 => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86400, s % 86400 / 3600),
    }
}

/// Marcas del eje entre `t0` y `t1` (ms Unix): el paso más corto de `STEPS` que deja `min_gap` puntos
/// entre marcas en `width` puntos. Las marcas caen en múltiplos del paso en la hora local (`offset` ms sobre UTC).
pub fn ticks(t0: i64, t1: i64, width: f32, min_gap: f32, offset: i64) -> (i64, Vec<i64>) {
    let span = (t1 - t0).max(1) as f32;
    let step = STEPS.iter().map(|s| s * 1000).find(|&s| s as f32 / span * width >= min_gap).unwrap_or(STEPS[STEPS.len() - 1] * 1000);
    let first = (t0 + offset).div_euclid(step) * step - offset;
    let first = if first < t0 { first + step } else { first };
    (step, (0..).map(|k| first + k * step).take_while(|&t| t <= t1).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_estable_por_tipo() {
        assert_eq!(kind_index("code-reviewer-opus"), kind_index("code-reviewer-opus"));
        assert!(kind_index("Explore") < PALETTE.len());
        let distintos: std::collections::HashSet<usize> =
            ["plan-executor-opus", "code-reviewer-opus", "general-purpose", "Explore", "Plan"].iter().map(|k| kind_index(k)).collect();
        assert_eq!(distintos.len(), 5, "los tipos habituales tienen colores distintos");
    }

    #[test]
    fn marcas_del_eje() {
        let h = 3_600_000;
        // De 10:20 a 14:50 UTC en 800 puntos: cada hora deja 177 puntos entre marcas.
        let (step, m) = ticks(10 * h + 20 * 60_000, 14 * h + 50 * 60_000, 800.0, 90.0, 0);
        assert_eq!(step, h);
        assert_eq!(m, [11 * h, 12 * h, 13 * h, 14 * h]);
        // Con 1 h 30 de diferencia con UTC, las marcas caen en horas locales en punto.
        let (_, m) = ticks(10 * h, 14 * h, 400.0, 90.0, 90 * 60_000);
        assert_eq!(m[0], 10 * h + 30 * 60_000);
        // Un tramo de 2 min con poco ancho usa pasos de 30 s.
        let (step, m) = ticks(0, 120_000, 400.0, 90.0, 0);
        assert_eq!(step, 30_000);
        assert_eq!(m, [0, 30_000, 60_000, 90_000, 120_000]);
    }

    #[test]
    fn rotulo_con_modelo_coste_y_frio() {
        let mut r = Run {
            id: "a".into(),
            parent: Some(0),
            depth: 1,
            kind: "general-purpose".into(),
            description: "Buscar".into(),
            task: String::new(),
            model: "claude-sonnet-5-5".into(),
            start: 0,
            end: 0,
            tokens: Default::default(),
            tools: 0,
            status: Status::Done,
            usd: Some(1.234),
            cold: 1,
        };
        assert_eq!(lane_text(&r, ""), "general-purpose · Buscar · Sonnet 5.5 · ≈1,23 $ · reanudado en frío");
        (r.usd, r.cold, r.model) = (None, 0, String::new());
        assert_eq!(lane_text(&r, ""), "general-purpose · Buscar");
    }

    #[test]
    fn duraciones() {
        assert_eq!(duration_text(45_000), "45 s");
        assert_eq!(duration_text(26 * 60_000 + 59_000), "26 min");
        assert_eq!(duration_text(3 * 3_600_000 + 5 * 60_000), "3 h 05 min");
        assert_eq!(duration_text(50 * 3_600_000), "2 d 2 h");
    }
}
