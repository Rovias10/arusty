//! Ventana «Carga inicial»: lo que Claude Code carga en cada petición, ordenado por tokens estimados, con la última
//! vez de uso y la primera petición real de las sesiones recientes para comparar. `inventory::scan` corre en un
//! hilo al abrir y al pulsar «Releer»; la ventana solo pinta el último resultado. Arusty no escribe nada: un clic en
//! un nombre abre su fichero con `links::open`.

use crate::config::Theme;
use crate::inventory::{Inventory, Item, Kind};
use crate::module_view::{button_with, caption, title_ui};
use crate::sidebar::tokens;
use crate::skins::{Look, Skin};
use crate::themes::Palette;
use crate::themes::scale::{LINE, S1, S2, S3, SMALL};
use crate::viewer::rgb;
use egui::{Align2, RichText, Stroke, Vec2};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

/// Celdas del medidor de cada fila.
const METER: usize = 12;
/// Ancho de la ventana, en puntos.
const WIDTH: f32 = 720.0;
/// Alto máximo de la tabla antes de desplazarse.
const TABLE_H: f32 = 420.0;

pub struct InventoryView {
    cwd: PathBuf,
    editor: Option<String>,
    data: Option<Inventory>,
    loading: bool,
    tx: mpsc::Sender<Inventory>,
    rx: mpsc::Receiver<Inventory>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl InventoryView {
    /// Abre la ventana sobre la carpeta `cwd` (la del panel con foco) y lanza la primera lectura.
    /// `editor`: la plantilla de `config.toml` para `links::open`. `wake` pide un frame al llegar los datos.
    pub fn open(cwd: PathBuf, editor: Option<String>, wake: impl Fn() + Send + Sync + 'static) -> InventoryView {
        let (tx, rx) = mpsc::channel();
        let mut v = InventoryView { cwd, editor, data: None, loading: false, tx, rx, wake: Arc::new(wake) };
        v.load();
        v
    }

    fn load(&mut self) {
        self.loading = true;
        let (cwd, tx, wake) = (self.cwd.clone(), self.tx.clone(), self.wake.clone());
        let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
        let spawned = std::thread::Builder::new().name("arusty-inventario".into()).spawn(move || {
            if tx.send(crate::inventory::scan(&home, &cwd, crate::context_view::recent(&cwd).as_deref())).is_ok() {
                wake();
            }
        });
        if spawned.is_err() {
            self.loading = false;
        }
    }

    /// Pinta la ventana con la skin. Devuelve `false` cuando el usuario la cierra.
    pub fn ui(&mut self, ctx: &egui::Context, theme: &Theme, pal: &Palette, skin: Skin) -> bool {
        while let Ok(d) = self.rx.try_recv() {
            self.data = Some(d);
            self.loading = false;
        }
        let look = crate::skins::look(skin, theme, pal);
        let chrome = crate::skins::chrome(skin, theme, pal);
        let mut open = true;
        egui::Window::new("Carga inicial")
            .id(egui::Id::unique("inventario"))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let mut body = |ui: &mut egui::Ui| open = self.body(ui, &look);
                // Como «Estadísticas de uso»: la tarjeta del chat en «Retro» y «Píxel»; un marco fino en las demás.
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

    fn body(&mut self, ui: &mut egui::Ui, look: &Look) -> bool {
        let (fg, weak) = (rgb(look.fg), rgb(look.weak));
        ui.set_width(WIDTH);
        ui.visuals_mut().override_text_color = Some(fg);
        let mut open = true;
        let mut reload = false;
        ui.horizontal(|ui| {
            let title = if look.skin == Skin::Retro { look.accent } else { look.fg };
            title_ui(ui, look, "Carga inicial", rgb(title));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                open = !button_with(ui, look, "Cerrar", true, None).clicked();
                reload = button_with(ui, look, "Releer", !self.loading, None).clicked();
                if self.loading {
                    ui.label(RichText::new(caption(look, "Cargando…")).color(weak));
                }
            });
        });
        if reload {
            self.load();
        }
        ui.add_space(S2);
        let Some(inv) = &self.data else { return open };
        let how = if inv.items.iter().any(|i| i.exact) { "sin «≈», contado por Claude Code; el resto, estimado por bytes" } else { "estimado por bytes" };
        let mut summary = format!("≈ {} tokens en cada petición ({how})", tokens(inv.per_turn()));
        if let Some(real) = inv.median_first() {
            summary += &format!(" · primera petición real: {} (mediana de {} sesiones)", tokens(real), inv.first_requests.len());
        }
        ui.label(RichText::new(caption(look, &summary)).size(SMALL).color(weak));
        ui.separator();
        let max = inv.items.iter().filter_map(|i| i.tokens).max().unwrap_or(1).max(1);
        let now = chrono::Utc::now().timestamp_millis();
        let mut clicked = None;
        egui::ScrollArea::vertical().max_height(TABLE_H).show(ui, |ui| {
            egui::Grid::new("inventario-filas").num_columns(5).spacing([S3, S1]).striped(false).show(ui, |ui| {
                for h in ["tipo", "nombre", "tokens", "", "último uso"] {
                    ui.label(RichText::new(caption(look, h)).size(SMALL).color(weak));
                }
                ui.end_row();
                for item in &inv.items {
                    if row(ui, look, item, max, now) {
                        clicked = item.path.clone();
                    }
                    ui.end_row();
                }
            });
        });
        if let Some(path) = clicked {
            crate::links::open(crate::links::Target::File { path, line: None, col: None }, self.editor.clone());
        }
        ui.add_space(S1);
        let note = "Los CLAUDE.md de subcarpetas solo entran al leer ficheros de ellas. Los tokens de cada servidor MCP salen en la ventana «Contexto» del chat (pastilla «ctx»). MCP y plugins: solo los de la cuenta por defecto (~/.claude.json); cada cuenta de cswap tiene los suyos.";
        ui.label(RichText::new(caption(look, note)).size(SMALL).color(weak));
        open
    }
}

/// Una fila; devuelve `true` si se pulsa el nombre.
fn row(ui: &mut egui::Ui, look: &Look, item: &Item, max: u64, now: i64) -> bool {
    let (fg, weak) = (rgb(look.fg), rgb(look.weak));
    let dim = if item.kind == Kind::Sub { weak } else { fg };
    ui.label(RichText::new(caption(look, item.kind.label())).size(SMALL).color(weak));
    let mut name = item.name.clone();
    if item.too_long {
        // Un dato, no una recomendación: Arusty no propone recortar ni quitar nada.
        name += "  (> 200 líneas o 25 KB)";
    }
    let color = if item.too_long { rgb(look.error) } else { dim };
    let label = egui::Label::new(RichText::new(name).color(color).monospace()).selectable(false);
    let clicked = match &item.path {
        Some(p) => ui
            .add(label.sense(egui::Sense::click()))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(p.display().to_string())
            .clicked(),
        None => {
            ui.add(label);
            false
        }
    };
    ui.label(RichText::new(item.tokens.map_or("?".into(), |t| format!("{}{}", if item.exact { "" } else { "≈ " }, tokens(t)))).monospace().color(dim));
    let pct = item.tokens.map_or(0.0, |t| t as f32 / max as f32 * 100.0);
    ui.label(RichText::new(meter_text(look.skin, pct)).monospace().color(rgb(look.accent)));
    ui.label(RichText::new(item.last_used.map_or("—".into(), |t| ago(now - t))).size(SMALL).color(weak));
    clicked
}

/// Medidor de la fila: `[||||    ]` como htop en «Clásico» y «Terminal»; bloques en «Retro» y «Píxel».
pub fn meter_text(skin: Skin, pct: f32) -> String {
    let (full, empty) = crate::sidebar::meter(pct, METER);
    match skin {
        Skin::Clasico | Skin::Terminal => format!("[{}{}]", "|".repeat(full), " ".repeat(empty)),
        Skin::Retro | Skin::Pixel | Skin::PixelNew | Skin::Cosmic => format!("{}{}", "▓".repeat(full), "░".repeat(empty)),
    }
}

/// «hace 5 min», «hace 3 h», «hace 2 d».
pub fn ago(ms: i64) -> String {
    let m = ms.max(0) / 60_000;
    match m {
        0..60 => format!("hace {m} min"),
        60..1440 => format!("hace {} h", m / 60),
        _ => format!("hace {} d", m / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medidor_y_antiguedad() {
        assert_eq!(meter_text(Skin::Clasico, 50.0), "[||||||      ]");
        assert_eq!(meter_text(Skin::Pixel, 100.0), "▓".repeat(METER));
        assert_eq!(ago(5 * 60_000), "hace 5 min");
        assert_eq!(ago(3 * 3_600_000), "hace 3 h");
        assert_eq!(ago(50 * 3_600_000), "hace 2 d");
    }
}
