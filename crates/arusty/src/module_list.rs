//! Modo «Módulos» del visor: los módulos de `~/.config/arusty/modulos/*.toml` (`modules.rs`) y las recetas de
//! `~/.config/arusty/recetas/*.md` (`recipes.rs`), en dos grupos. Cada fila lleva el nombre y, debajo, un resumen
//! (`module_detail`, `recipe_detail`) o la primera línea del error del fichero. Un clic abre el módulo o la receta en
//! un panel que divide el panel con foco (`App::open_module`, `App::open_recipe`). Las carpetas se leen en un hilo al
//! abrir la lista y con «Releer»; el frame solo pinta lo ya leído. Nunca ejecuta nada de un módulo: solo lo lee.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Label, Layout, RichText, Sense};

use crate::module_view::{caption, style, title_ui};
use crate::recipes::{Part, Recipe};
use crate::skins::{Chrome, Look, Skin};
use crate::themes::scale::{S1, S2, SMALL};
use crate::viewer::{ViewerAction, rgb};

/// Un fichero de la carpeta: el nombre (su `nombre` o, si no se lee bien, el del fichero) y el resumen o el error.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub detail: Result<String, String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Lists {
    pub modules: Vec<Entry>,
    pub recipes: Vec<Entry>,
}

/// Lo que pide la lista (va dentro de `ViewerAction::Modules`).
#[derive(Debug, PartialEq)]
pub enum Pick {
    /// Botón «Módulos» de la cabecera de los otros modos: abre la lista.
    Show,
    Module(PathBuf),
    Recipe(PathBuf),
    /// Enlace «Abrir carpeta» de un grupo: la abre en el gestor de ficheros (y la crea si no existe).
    Folder(PathBuf),
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// «cada 10 s · 2 botones»: cada cuánto lee y cuántos botones tiene.
pub fn module_detail(m: &crate::modules::Module) -> String {
    let mut parts = vec![];
    if m.read.is_some() {
        parts.push(format!("cada {} s", m.every.as_secs()));
    }
    if !m.buttons.is_empty() {
        parts.push(plural(m.buttons.len(), "botón", "botones"));
    }
    parts.join(" · ")
}

/// «3 pasos · 1 campo».
pub fn recipe_detail(r: &Recipe) -> String {
    let steps = r.parts.iter().filter(|p| matches!(p, Part::Step(_))).count();
    let mut out = plural(steps, "paso", "pasos");
    if !r.fields.is_empty() {
        out = format!("{out} · {}", plural(r.fields.len(), "campo", "campos"));
    }
    out
}

/// Un error en una línea. Los de `toml` traen la posición en la primera línea, el trozo del fichero en medio y el
/// motivo en la última: quedan la primera y la última.
fn one_line(e: &str) -> String {
    let mut lines = e.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default();
    match lines.next_back() {
        Some(last) => format!("{first}: {last}"),
        None => first.to_string(),
    }
}

/// Ficheros de `dir` con extensión `ext`, ordenados por nombre sin distinguir mayúsculas. `read(ruta, stem)` da el
/// nombre y el resumen; si falla, la fila lleva el `stem` y el error en una línea (`one_line`).
fn entries(dir: &Path, ext: &str, read: impl Fn(&Path, &str) -> Result<(String, String), String>) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<Entry> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .filter_map(|path| {
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            Some(match read(&path, &stem) {
                Ok((name, detail)) => Entry { name, path, detail: Ok(detail) },
                Err(e) => Entry { name: stem, path, detail: Err(one_line(&e)) },
            })
        })
        .collect();
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

/// Lee las dos carpetas. Solo lee y analiza los ficheros: no ejecuta `leer` ni ningún paso.
pub fn read_lists(modules_dir: &Path, recipes_dir: &Path, home: &Path) -> Lists {
    Lists {
        modules: entries(modules_dir, "toml", |p, stem| {
            let text = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
            crate::modules::parse(&text, stem, home).map(|m| (m.name.clone(), module_detail(&m)))
        }),
        recipes: entries(recipes_dir, "md", |p, stem| {
            let text = crate::recipes::read(p)?;
            crate::recipes::parse(&text, stem, home).map(|r| (r.name.clone(), recipe_detail(&r)))
        }),
    }
}

/// `path` con la carpeta personal como `~`, para el texto de un grupo vacío.
fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

/// Botón «Módulos» de la cabecera de los modos Fichero, Cambios y Conversación del visor.
pub fn header_button(ui: &mut egui::Ui) -> bool {
    // Escondido en Windows con `Action::Modules`.
    crate::actions::available(crate::actions::Action::Modules) && ui.button("Módulos").on_hover_text("Módulos y recetas: abrir uno en un panel").clicked()
}

/// Un grupo de la lista: título, filas, carpeta, comienzo del texto sin filas y lo que pide un clic en una fila.
type Group<'a> = (&'a str, &'a [Entry], PathBuf, &'a str, fn(PathBuf) -> Pick);

pub struct ModuleList {
    tx: Sender<Lists>,
    rx: Receiver<Lists>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// `None` hasta que llega la primera lectura. Al releer se queda la anterior a la vista.
    lists: Option<Lists>,
    /// Skin de la ventana (`skins::look` y `skins::chrome`). La pone `App` en cada frame.
    pub skin: Option<(Look, Chrome)>,
}

impl ModuleList {
    /// Lista nueva; empieza a leer las carpetas en un hilo. `wake` pide un frame al terminar.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> ModuleList {
        let (tx, rx) = channel();
        let list = ModuleList { tx, rx, wake: Arc::new(wake), lists: None, skin: None };
        list.reload();
        list
    }

    /// Vuelve a leer las dos carpetas en un hilo.
    pub fn reload(&self) {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let _ = std::thread::Builder::new().name("arusty-lista-modulos".into()).spawn(move || {
            let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
            if tx.send(read_lists(&crate::modules::dir(), &crate::recipes::dir(), &home)).is_ok() {
                wake();
            }
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<ViewerAction> {
        while let Ok(lists) = self.rx.try_recv() {
            self.lists = Some(lists);
        }
        let mut action = None;
        // Cabecera como la de los otros modos: título a la izquierda y botones a la derecha, con los widgets de la ventana.
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("×").on_hover_text("Cerrar el visor").clicked() {
                    action = Some(ViewerAction::Close);
                }
                if ui.button("Releer").on_hover_text("Volver a leer las carpetas de módulos y recetas").clicked() {
                    self.reload();
                }
                ui.add(Label::new(RichText::new("Módulos y recetas").strong()).truncate());
            });
        });
        ui.separator();
        let Some((look, chrome)) = self.skin else { return action };
        // El cuerpo, como el panel de un módulo: fondo de la skin (con las líneas de barrido de «Retro» y los puntos de
        // «Píxel») y sus widgets (`module_view::style`).
        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(rect, look.radius, rgb(look.bg));
        match look.skin {
            Skin::Retro => crate::skins::paint_scanlines(ui.painter(), rect),
            Skin::Pixel | Skin::Cosmic => crate::skins::paint_dots(look.skin, ui.ctx(), ui.painter(), rect),
            _ => {}
        }
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(S2)));
        style(&mut body, &look, &chrome);
        let Some(lists) = &self.lists else {
            body.label(RichText::new(caption(&look, "Leyendo…")).color(rgb(look.weak)));
            return action;
        };
        let home = PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default());
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
            let groups: [Group; 2] = [
                ("Módulos", &lists.modules, crate::modules::dir(), "Crea un .toml en", Pick::Module),
                ("Recetas", &lists.recipes, crate::recipes::dir(), "Crea un .md en", Pick::Recipe),
            ];
            for (i, (title, list, dir, hint, open)) in groups.into_iter().enumerate() {
                if i > 0 {
                    ui.add_space(S2);
                }
                if let Some(p) = group_ui(ui, &look, &chrome, (title, list, &dir), &format!("{hint} {}", tilde(&dir, &home)), open) {
                    action = Some(ViewerAction::Modules(p));
                }
            }
        });
        action
    }
}

/// Un grupo: título y «Abrir carpeta» y, debajo, una fila por fichero o, sin ninguno, `hint` (dónde crearlos). Un clic
/// en una fila devuelve `open(ruta)`.
fn group_ui(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, (title, list, dir): (&str, &[Entry], &Path), hint: &str, open: fn(PathBuf) -> Pick) -> Option<Pick> {
    let mut pick = None;
    ui.horizontal(|ui| {
        let color = rgb(if look.skin == Skin::Retro { look.accent } else { look.fg });
        if look.skin.is_pixel() {
            title_ui(ui, look, title, color);
        } else {
            ui.label(RichText::new(caption(look, title)).color(color).strong());
        }
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            // Sobre el fondo fijo de «Retro» y «Píxel», el enlace va en su color de acento (el de egui sale del tema).
            let text = RichText::new(caption(look, "Abrir carpeta")).size(SMALL);
            let text = if matches!(look.skin, Skin::Retro | Skin::Pixel | Skin::Cosmic) { text.color(rgb(look.accent)) } else { text };
            if ui.link(text).on_hover_text(dir.display().to_string()).clicked() {
                pick = Some(Pick::Folder(dir.to_path_buf()));
            }
        });
    });
    ui.add_space(S1);
    if list.is_empty() {
        ui.label(RichText::new(caption(look, hint)).color(rgb(look.weak)));
    }
    for e in list {
        if row_ui(ui, look, chrome, e).clicked() {
            pick = Some(open(e.path.clone()));
        }
    }
    pick
}

/// Fila de un fichero: el nombre y, en pequeño, el resumen (atenuado) o el error (en rojo). Bajo el ratón, el fondo de
/// la fila bajo el ratón de la barra lateral.
fn row_ui(ui: &mut egui::Ui, look: &Look, chrome: &Chrome, e: &Entry) -> egui::Response {
    let w = ui.available_width();
    let bg = ui.painter().add(egui::Shape::Noop);
    let r = ui
        .scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8)).show(ui, |ui| {
                ui.set_width(w - 2.0 * S2);
                let fg = rgb(look.fg);
                if look.skin.is_pixel() {
                    title_ui(ui, look, &e.name, fg);
                } else {
                    ui.add(Label::new(RichText::new(caption(look, &e.name)).color(fg)).truncate().selectable(false));
                }
                let (text, color) = match &e.detail {
                    Ok(d) => (d.as_str(), look.weak),
                    Err(err) => (err.as_str(), look.error),
                };
                if !text.is_empty() {
                    ui.add(Label::new(RichText::new(text).size(SMALL).color(rgb(color))).truncate().selectable(false));
                }
            });
        })
        .response;
    if r.hovered() {
        ui.painter().set(bg, egui::Shape::rect_filled(r.rect, look.radius, rgb(chrome.focus_bg).gamma_multiply(crate::skins::HOVER_DIM)));
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(e.path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_los_dos_grupos_con_resumen_y_error() {
        let base = std::env::temp_dir().join(format!("arusty-lista-modulos-{}", std::process::id()));
        let (m, r) = (base.join("modulos"), base.join("recetas"));
        std::fs::create_dir_all(&m).unwrap();
        std::fs::create_dir_all(&r).unwrap();
        std::fs::write(m.join("b.toml"), "nombre = \"Disco\"\nleer = [\"df\"]\ncada = 5\n[[boton]]\netiqueta = \"x\"\ncomando = [\"true\"]\n").unwrap();
        std::fs::write(m.join("a.toml"), "nombre = \"Roto\"\nconfirmr = true\n").unwrap();
        std::fs::write(m.join("nota.txt"), "no es un módulo").unwrap();
        std::fs::write(r.join("deploy.md"), "+++\nnombre = \"Desplegar\"\n[[campo]]\nid = \"rama\"\netiqueta = \"Rama\"\ntipo = \"texto\"\n+++\n# Uno\n```sh\necho 1\n```\n# Dos\n```sh\necho 2\n```\n").unwrap();
        let home = Path::new("/nadie");
        let lists = read_lists(&m, &r, home);
        std::fs::remove_dir_all(&base).unwrap();

        // El roto lleva el nombre del fichero y una sola línea de error; los demás, su nombre y su resumen.
        let names: Vec<_> = lists.modules.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a", "Disco"]);
        let err = lists.modules[0].detail.as_ref().unwrap_err();
        assert!(err.contains("confirmr") && !err.contains('\n'), "{err}");
        assert_eq!(lists.modules[1].detail, Ok("cada 5 s · 1 botón".into()));
        assert_eq!(lists.recipes.len(), 1);
        assert_eq!(lists.recipes[0].name, "Desplegar");
        assert_eq!(lists.recipes[0].detail, Ok("2 pasos · 1 campo".into()));
    }

    #[test]
    fn sin_carpetas_no_hay_filas() {
        let none = Path::new("/no/existe/arusty");
        assert_eq!(read_lists(none, none, none), Lists::default());
    }

    #[test]
    fn un_modulo_solo_de_botones_no_dice_cada() {
        let m = crate::modules::parse("[[boton]]\netiqueta = \"a\"\ncomando = [\"true\"]\n[[boton]]\netiqueta = \"b\"\ncomando = [\"true\"]\n", "x", Path::new("/h")).unwrap();
        assert_eq!(module_detail(&m), "2 botones");
    }

    #[test]
    fn la_carpeta_personal_sale_como_tilde() {
        assert_eq!(tilde(Path::new("/home/u/.config/arusty/modulos"), Path::new("/home/u")), "~/.config/arusty/modulos");
        assert_eq!(tilde(Path::new("/etc/x"), Path::new("/home/u")), "/etc/x");
        assert_eq!(tilde(Path::new("/etc/x"), Path::new("")), "/etc/x");
    }
}
