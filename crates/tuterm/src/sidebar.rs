//! Barra lateral: sesiones de Claude Code y Codex agrupadas por proyecto, con buscador y archivo.
//! Un hilo aparte relee los transcripts cada 2 s; la interfaz solo pinta la última lista recibida.

use crate::sessions::{self, Discovery, Roots, Session};
use crate::store::Store;
use egui::{Color32, RichText};
use stats::Agent;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

/// Una sesión con actividad más reciente que esto puede seguir abierta en otra parte.
const RECENT: Duration = Duration::from_secs(120);
const REFRESH: Duration = Duration::from_secs(2);
/// Grupos abiertos al arrancar; el resto empieza plegado para no maquetar cientos de filas por frame.
const OPEN_GROUPS: usize = 6;

pub enum SidebarAction {
    Open(Session),
    OpenSplit(Session),
    /// Sesión nueva de un agente en `cwd`.
    New { cwd: PathBuf, agent: Agent },
    /// Shell en `cwd`.
    Shell { cwd: PathBuf },
}

pub struct Sidebar {
    sessions: Vec<Session>,
    rx: mpsc::Receiver<Vec<Session>>,
    store: Option<Store>,
    archived: HashSet<String>,
    query: String,
    show_archived: bool,
    new_menu: bool,
    folder: String,
    /// Proyecto de la última sesión pulsada: los botones del pie lanzan ahí.
    selected_cwd: Option<PathBuf>,
    confirm: Option<Session>,
    pub focus_search: bool,
}

impl Sidebar {
    /// `wake` se llama desde el hilo de descubrimiento cuando hay una lista nueva.
    pub fn new(db: PathBuf, wake: impl Fn() + Send + 'static) -> Sidebar {
        let (tx, rx) = mpsc::channel();
        let thread_db = db.clone();
        std::thread::spawn(move || {
            let store = match Store::open(&thread_db) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("aviso: barra lateral sin caché de títulos: {e}");
                    Store::open_in_memory().expect("SQLite en memoria")
                }
            };
            let roots = Roots::default_for_home();
            let mut disc = Discovery::default();
            let mut last: Vec<(String, String, SystemTime)> = vec![];
            loop {
                let list = disc.refresh(&roots, &store);
                let key: Vec<_> = list.iter().map(|s| (s.id.clone(), s.title.clone(), s.last_activity)).collect();
                if key != last {
                    last = key;
                    if tx.send(list).is_err() {
                        return;
                    }
                    wake();
                }
                std::thread::sleep(REFRESH);
            }
        });
        let store = Store::open(&db).map_err(|e| eprintln!("aviso: no se podrá archivar: {e}")).ok();
        let archived = store.as_ref().map(Store::archived).unwrap_or_default();
        Sidebar {
            sessions: vec![],
            rx,
            store,
            archived,
            query: String::new(),
            show_archived: false,
            new_menu: false,
            folder: String::new(),
            selected_cwd: None,
            confirm: None,
            focus_search: false,
        }
    }

    /// Recoge la última lista del hilo de descubrimiento.
    pub fn poll(&mut self) {
        while let Ok(list) = self.rx.try_recv() {
            self.sessions = list;
        }
    }

    pub fn title_of(&self, id: &str) -> Option<&str> {
        self.sessions.iter().find(|s| s.id == id).map(|s| s.title.as_str())
    }

    fn set_archived(&mut self, id: &str, archived: bool) {
        if let Some(store) = &self.store {
            if archived { store.archive(id) } else { store.unarchive(id) }
        }
        if archived {
            self.archived.insert(id.to_string());
        } else {
            self.archived.remove(id);
        }
    }

    /// Pinta la barra. `open_ids`: sesiones que ya tienen un panel en `tuterm`.
    pub fn ui(&mut self, ui: &mut egui::Ui, open_ids: &HashSet<String>) -> Option<SidebarAction> {
        self.poll();
        let mut action = None;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("+ Nueva sesión").clicked() {
                self.new_menu = !self.new_menu;
            }
        });
        if self.new_menu {
            action = action.or(self.new_menu_ui(ui));
        }
        let search = ui.add(egui::TextEdit::singleline(&mut self.query).hint_text("Buscar sesiones (Ctrl+K)").desired_width(f32::INFINITY));
        if std::mem::take(&mut self.focus_search) {
            search.request_focus();
        }
        if search.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.query.clear();
            search.surrender_focus();
        }
        ui.add_space(4.0);

        let footer = egui::Panel::bottom("pie-barra").exact_size(64.0).show(ui, |ui| self.footer_ui(ui));
        action = action.or(footer.inner);

        let now = SystemTime::now();
        let visible: Vec<Session> = self
            .sessions
            .iter()
            .filter(|s| self.archived.contains(&s.id) == self.show_archived && matches_query(s, &self.query))
            .cloned()
            .collect();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if visible.is_empty() {
                ui.weak(if self.sessions.is_empty() { "Leyendo sesiones…" } else { "Ninguna sesión coincide" });
            }
            let searching = !self.query.is_empty();
            for (i, (project, list)) in sessions::group_by_project(&visible).into_iter().enumerate() {
                let header = egui::CollapsingHeader::new(RichText::new(&project).strong())
                    .id_salt(("grupo", &project))
                    .default_open(i < OPEN_GROUPS)
                    .open(searching.then_some(true));
                header.show(ui, |ui| {
                    for s in list {
                        if let Some(a) = self.row_ui(ui, s, open_ids.contains(&s.id), now) {
                            action = Some(a);
                        }
                    }
                });
            }
        });
        action.or_else(|| self.confirm_ui(ui))
    }

    fn row_ui(&mut self, ui: &mut egui::Ui, s: &Session, open: bool, now: SystemTime) -> Option<SidebarAction> {
        let tint = agent_color(s.agent);
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::click());
        if response.hovered() || open {
            let fill = if open { ui.visuals().selection.bg_fill.gamma_multiply(0.35) } else { ui.visuals().widgets.hovered.bg_fill };
            ui.painter().rect_filled(rect, 4.0, fill);
        }
        // Icono del agente: un círculo con su color (las fuentes de egui no traen ✻ ni ◎).
        ui.painter().circle_filled(egui::pos2(rect.min.x + 10.0, rect.center().y), 4.5, tint);
        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_max(egui::pos2(rect.min.x + 20.0, rect.min.y), rect.max).shrink2(egui::vec2(2.0, 2.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        let mut archive_clicked = false;
        if response.hovered() {
            let label = if self.show_archived { "Recuperar" } else { "Archivar" };
            archive_clicked = row.small_button(label).clicked();
        } else {
            row.weak(ago(now, s.last_activity));
        }
        row.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let title = RichText::new(&s.title);
            let title = if open { title.strong() } else { title };
            ui.add(egui::Label::new(title).truncate().selectable(false));
        });
        let mut action = None;
        if archive_clicked {
            self.set_archived(&s.id, !self.show_archived);
        } else if response.clicked() {
            self.selected_cwd = Some(s.cwd.clone());
            if open || !needs_confirm(now, s.last_activity) {
                action = Some(SidebarAction::Open(s.clone()));
            } else {
                self.confirm = Some(s.clone());
            }
        }
        response.on_hover_text(format!("{}\n{}", s.title, s.cwd.display())).context_menu(|ui| {
            if ui.button(if self.show_archived { "Recuperar" } else { "Archivar" }).clicked() {
                self.set_archived(&s.id, !self.show_archived);
                ui.close();
            }
            if ui.button("Copiar id").clicked() {
                ui.ctx().copy_text(s.id.clone());
                ui.close();
            }
            if ui.button("Abrir en un panel dividido").clicked() {
                action = Some(SidebarAction::OpenSplit(s.clone()));
                ui.close();
            }
        });
        action
    }

    fn new_menu_ui(&mut self, ui: &mut egui::Ui) -> Option<SidebarAction> {
        let mut action = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.weak("Claude Code en:");
            // Proyectos conocidos con el `cwd` de su sesión más reciente que todavía exista.
            let mut seen = HashSet::new();
            for s in self.sessions.iter().filter(|s| s.cwd.is_dir()) {
                if seen.len() >= 12 || !seen.insert(s.project.clone()) {
                    continue;
                }
                if ui.button(&s.project).on_hover_text(s.cwd.display().to_string()).clicked() {
                    action = Some(SidebarAction::New { cwd: s.cwd.clone(), agent: Agent::Claude });
                }
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.folder).hint_text("Otra carpeta…").desired_width(170.0));
                let dir = expand_home(&self.folder);
                if ui.add_enabled(dir.is_dir(), egui::Button::new("Abrir")).clicked() {
                    action = Some(SidebarAction::New { cwd: dir, agent: Agent::Claude });
                }
            });
        });
        if action.is_some() {
            self.new_menu = false;
            self.folder.clear();
        }
        action
    }

    fn footer_ui(&mut self, ui: &mut egui::Ui) -> Option<SidebarAction> {
        let cwd = self.selected_cwd.clone().filter(|p| p.is_dir()).unwrap_or_else(home);
        let mut action = None;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let hint = format!("en {}", cwd.display());
            if ui.button(RichText::new("Claude").color(agent_color(Agent::Claude))).on_hover_text(&hint).clicked() {
                action = Some(SidebarAction::New { cwd: cwd.clone(), agent: Agent::Claude });
            }
            if ui.button(RichText::new("Codex").color(agent_color(Agent::Codex))).on_hover_text(&hint).clicked() {
                action = Some(SidebarAction::New { cwd: cwd.clone(), agent: Agent::Codex });
            }
            if ui.button("fish").on_hover_text(&hint).clicked() {
                action = Some(SidebarAction::Shell { cwd: cwd.clone() });
            }
        });
        let n = self.sessions.iter().filter(|s| self.archived.contains(&s.id)).count();
        let label = if self.show_archived { "← Volver a las sesiones".to_string() } else { format!("Archivadas ({n})") };
        if ui.selectable_label(self.show_archived, label).clicked() {
            self.show_archived = !self.show_archived;
        }
        action
    }

    fn confirm_ui(&mut self, ui: &mut egui::Ui) -> Option<SidebarAction> {
        let s = self.confirm.clone()?;
        let mut action = None;
        let mut close = false;
        egui::Modal::new(egui::Id::unique("confirmar-sesion")).show(ui.ctx(), |ui| {
            ui.set_max_width(380.0);
            ui.heading("¿Abrir esta sesión?");
            ui.label(format!(
                "«{}» tuvo actividad hace {}. Puede seguir abierta en VS Code u otra terminal, \
                 y dos procesos escribirían en el mismo transcript.",
                s.title,
                ago(SystemTime::now(), s.last_activity)
            ));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Abrir igualmente").clicked() {
                    action = Some(SidebarAction::Open(s.clone()));
                    close = true;
                }
                if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            });
        });
        if close {
            self.confirm = None;
        }
        action
    }
}

fn agent_color(agent: Agent) -> Color32 {
    match agent {
        Agent::Claude => Color32::from_rgb(0xd9, 0x77, 0x57),
        Agent::Codex => Color32::from_rgb(0x50, 0xfa, 0x7b),
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

fn expand_home(path: &str) -> PathBuf {
    match path.trim().strip_prefix("~") {
        Some(rest) => home().join(rest.trim_start_matches('/')),
        None => Path::new(path.trim()).to_path_buf(),
    }
}

/// Tiempo desde `t`: «ahora», «3 min», «2 h», «ayer» o la fecha `dd/mm`.
pub fn ago(now: SystemTime, t: SystemTime) -> String {
    let secs = now.duration_since(t).unwrap_or_default().as_secs();
    match secs {
        0..60 => "ahora".into(),
        60..3600 => format!("{} min", secs / 60),
        3600..86400 => format!("{} h", secs / 3600),
        86400..172800 => "ayer".into(),
        _ => chrono::DateTime::<chrono::Local>::from(t).format("%d/%m").to_string(),
    }
}

/// El buscador compara, sin distinguir mayúsculas, con el título y con el proyecto.
pub fn matches_query(s: &Session, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || s.title.to_lowercase().contains(&q) || s.project.to_lowercase().contains(&q)
}

/// Pedir confirmación antes de reanudar una sesión con actividad de hace menos de 2 minutos.
pub fn needs_confirm(now: SystemTime, last_activity: SystemTime) -> bool {
    now.duration_since(last_activity).unwrap_or_default() < RECENT
}

/// Id para `claude --session-id`: un UUID v4 que genera el kernel.
pub fn new_session_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/uuid").map(|s| s.trim().to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn session(title: &str, project: &str) -> Session {
        Session {
            agent: Agent::Claude,
            id: "id".into(),
            cwd: "/x".into(),
            project: project.into(),
            title: title.into(),
            last_activity: SystemTime::now(),
        }
    }

    #[test]
    fn tiempo_relativo() {
        let now = SystemTime::now();
        let before = |s: u64| now - Duration::from_secs(s);
        assert_eq!(ago(now, before(10)), "ahora");
        assert_eq!(ago(now, before(3 * 60)), "3 min");
        assert_eq!(ago(now, before(2 * 3600 + 5)), "2 h");
        assert_eq!(ago(now, before(30 * 3600)), "ayer");
        assert_eq!(ago(now, now + Duration::from_secs(5)), "ahora", "una fecha futura no rompe nada");
        assert_eq!(ago(now, before(5 * 86400)).len(), 5, "más antiguo: dd/mm");
    }

    #[test]
    fn buscador_por_titulo_y_proyecto() {
        let s = session("Métricas de conversión", "mi-proyecto");
        assert!(matches_query(&s, ""));
        assert!(matches_query(&s, "MI-PROYECTO"));
        assert!(matches_query(&s, "métricas"));
        assert!(matches_query(&s, "MÉTRICAS"));
        assert!(!matches_query(&s, "shopify"));
    }

    #[test]
    fn confirmar_si_actividad_reciente() {
        let now = SystemTime::now();
        assert!(needs_confirm(now, now - Duration::from_secs(30)));
        assert!(!needs_confirm(now, now - Duration::from_secs(5 * 60)));
    }

    #[test]
    fn id_de_sesion_nueva() {
        let (a, b) = (new_session_id(), new_session_id());
        assert_eq!(a.len(), 36);
        assert_eq!(a.matches('-').count(), 4);
        assert_ne!(a, b);
    }
}
