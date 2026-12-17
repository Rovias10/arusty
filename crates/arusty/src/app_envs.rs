//! Entornos por panel en la ventana (`envs.rs`): con qué entorno arranca un proceso nuevo, el menú de la pestaña, la
//! paleta, el aviso «se aplica a los paneles nuevos» y «aws sso login». Va aparte de `app.rs` (es un hijo suyo y ve sus
//! campos) para que no se mezcle con el resto de cambios de la ventana.

use super::*;
use crate::envs::{self, Env, Envs, Tag};
use egui::RichText;

/// Cuánto se ve el aviso al cambiar el entorno de una pestaña.
const NOTICE_FOR: Duration = Duration::from_secs(4);

/// Lo que se pide desde el menú de la pestaña o desde la paleta.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum EnvChoice {
    /// Entorno de los paneles nuevos de la pestaña `usize` (`None`: sin entorno).
    Set(usize, Option<String>),
    /// Panel nuevo con `aws sso login --profile <perfil>`.
    Login(String),
    /// Crear (con un ejemplo) y abrir `entornos.toml`.
    Edit,
}

impl App {
    pub(super) fn envs(&self) -> std::sync::MutexGuard<'_, Envs> {
        self.envs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// El entorno `name` según el fichero de ahora; `None` sin nombre o si ya no está.
    pub(super) fn env_named(&self, name: Option<&str>) -> Option<Env> {
        self.envs().get(name?).cloned()
    }

    /// Entorno de un proceso nuevo en la pestaña `i`: el que se eligió para ella, si sigue en el fichero.
    pub(super) fn tab_env(&self, i: usize) -> Option<Env> {
        self.env_named(self.tabs.get(i)?.env.as_deref())
    }

    /// Hilo que relee `entornos.toml` y la caducidad SSO (`envs::watch`).
    pub(super) fn spawn_env_watch(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = self.envs.clone();
        let proxy = Mutex::new(self.proxy.clone());
        let wake = move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Envs));
        };
        if std::thread::Builder::new().name("arusty-entornos".into()).spawn(move || envs::watch(envs::path(), envs::aws_dir(), shared, rx, wake)).is_ok() {
            self.envs_tx = Some(tx);
        }
    }

    /// Pide al hilo de los entornos que relea ya (al abrir la paleta o el menú, o al acabar un panel).
    pub(super) fn nudge_envs(&self) {
        if let Some(tx) = &self.envs_tx {
            let _ = tx.send(());
        }
    }

    /// Cambia el entorno de los paneles nuevos de la pestaña `i`. Un proceso no cambia en marcha: si algún panel vivo
    /// no lleva el entorno nuevo, se avisa de que solo se aplica a los nuevos (y cada uno sigue con su etiqueta).
    fn set_tab_env(&mut self, i: usize, name: Option<String>) {
        let Some(tab) = self.tabs.get_mut(i) else { return };
        if tab.env == name {
            return;
        }
        tab.env = name.clone();
        let ids = tab.panes();
        let differs = ids.iter().any(|id| self.panes.get(id).is_some_and(|p| p.env.as_ref().map(|e| &e.name) != name.as_ref()));
        if differs {
            let what = name.map_or_else(|| "Sin entorno".to_string(), |n| format!("Entorno «{n}»"));
            self.env_notice = Some((format!("{what}: se aplica a los paneles nuevos de esta pestaña; los abiertos siguen con el suyo"), Instant::now()));
        }
        self.redraw();
    }

    pub(super) fn run_env_choice(&mut self, c: EnvChoice) {
        match c {
            EnvChoice::Set(i, name) => self.set_tab_env(i, name),
            EnvChoice::Login(profile) => {
                // Un panel nuevo más de la pestaña: divide el del foco y arranca con el entorno de la pestaña.
                let cwd = self.focused_cwd();
                if let Some(id) = self.spawn_pane(&cwd, &envs::login_argv(&profile))
                    && let Some(tab) = self.tabs.get_mut(self.active)
                {
                    tab.split(Dir::Horizontal, id);
                }
                self.redraw();
            }
            EnvChoice::Edit => {
                let editor = self.config.editor.clone();
                std::thread::spawn(move || {
                    let path = envs::path();
                    match envs::create(&path) {
                        Ok(()) => links::open(links::Target::File { path, line: None, col: None }, editor),
                        Err(e) => eprintln!("aviso: no se pudo crear {}: {e}", path.display()),
                    }
                });
            }
        }
    }

    /// Etiquetas de los paneles vivos de `tab`: el entorno con el que arrancó cada uno, sin repetir.
    pub(super) fn tab_tags(&self, tab: &Tab) -> Vec<Tag> {
        envs::distinct(tab.panes().iter().filter_map(|id| Some(self.panes.get(id)?.env.as_ref()?.tag())))
    }

    /// Caducidad SSO del entorno `name` (con su definición de ahora): perfil y, si se sabe, cuándo caduca.
    fn sso_of(&self, name: &str) -> Option<(String, Option<SystemTime>)> {
        let envs = self.envs();
        let profile = envs.get(name)?.sso.clone()?;
        let at = envs.sso.get(&profile).copied();
        Some((profile, at))
    }

    /// Alguna de las etiquetas tiene la sesión SSO caducada. Pide redibujar cuando caduque la siguiente.
    pub(super) fn tags_expired(&self, ctx: &egui::Context, tags: &[Tag]) -> bool {
        let now = SystemTime::now();
        let mut expired = false;
        for at in tags.iter().filter_map(|t| self.sso_of(&t.name)?.1) {
            match at.duration_since(now) {
                Ok(left) if !left.is_zero() => ctx.request_repaint_after(left),
                _ => expired = true,
            }
        }
        expired
    }

    /// Líneas del tooltip de la pestaña sobre el entorno de sus paneles y su SSO.
    pub(super) fn tags_tooltip(&self, ui: &mut egui::Ui, tags: &[Tag]) {
        let now = SystemTime::now();
        for t in tags {
            let sso = match self.sso_of(&t.name) {
                Some((_, Some(at))) => format!(" · {}", envs::sso_text(at, now).0),
                Some((_, None)) => " · SSO: caducidad desconocida".into(),
                None => String::new(),
            };
            ui.label(format!("Entorno {}{sso}", t.name));
        }
    }

    /// Menú de la pestaña `i` (clic derecho): entorno de sus paneles nuevos, SSO y el fichero.
    pub(super) fn tab_env_menu(&self, ui: &mut egui::Ui, i: usize, chrome: &crate::skins::Chrome) -> Option<EnvChoice> {
        let current = self.tabs.get(i)?.env.clone();
        let envs = self.envs().clone();
        let red = color(chrome.env_color(envs::Color::Rojo));
        let mut out = None;
        ui.label(RichText::new("Entorno de los paneles nuevos").small());
        if ui.radio(current.is_none(), "Sin entorno").clicked() {
            out = Some(EnvChoice::Set(i, None));
        }
        for e in &envs.list {
            let text = RichText::new(&e.name).color(color(chrome.env_color(e.color)));
            if ui.radio(current.as_deref() == Some(e.name.as_str()), text).clicked() {
                out = Some(EnvChoice::Set(i, Some(e.name.clone())));
            }
        }
        match current.as_deref() {
            Some(name) if envs.get(name).is_none() => {
                ui.colored_label(red, format!("«{name}» ya no está en entornos.toml: los paneles nuevos arrancan sin entorno"));
            }
            Some(name) => {
                if let Some((profile, at)) = self.sso_of(name) {
                    match at.map(|t| envs::sso_text(t, SystemTime::now())) {
                        Some((text, true)) => ui.colored_label(red, text),
                        Some((text, false)) => ui.label(text),
                        None => ui.label(RichText::new("SSO: caducidad desconocida").small()),
                    };
                    if ui.button(format!("aws sso login --profile {profile}")).clicked() {
                        out = Some(EnvChoice::Login(profile));
                    }
                }
            }
            None => {}
        }
        if envs.list.is_empty() && envs.error.is_none() {
            ui.label(RichText::new("Sin entornos: «Editar entornos.toml» crea el fichero con un ejemplo").small());
        }
        if let Some(e) = &envs.error {
            ui.colored_label(red, e);
        }
        ui.separator();
        if ui.button("Editar entornos.toml").clicked() {
            out = Some(EnvChoice::Edit);
        }
        if out.is_some() {
            ui.close();
        }
        out
    }

    /// Aviso breve bajo la barra de pestañas («se aplica a los paneles nuevos»). Desaparece solo a los `NOTICE_FOR`.
    pub(super) fn env_notice_bar(&mut self, ctx: &egui::Context) {
        let Some((text, at)) = &self.env_notice else { return };
        let Some(left) = NOTICE_FOR.checked_sub(at.elapsed()) else {
            self.env_notice = None;
            return;
        };
        ctx.request_repaint_after(left);
        let pal = &self.palette;
        egui::Area::new(egui::Id::unique("aviso-entorno"))
            .order(egui::Order::Foreground)
            .interactable(false)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(Pos2::new(self.term_area.center().x, self.term_area.min.y + S3))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(pal.bar_bg)
                    .stroke(Stroke::new(LINE, pal.border))
                    .corner_radius(RADIUS)
                    .inner_margin(egui::Margin::same(S2 as i8))
                    .show(ui, |ui| ui.label(text.as_str()));
            });
    }
}

/// Entradas de la paleta que cumplen `q`: «Entorno: <nombre>» y «Sin entorno» para la pestaña `active` (cuyo entorno es
/// `tab_env`), «aws sso login» si ese entorno tiene `sso` y «Editar entornos.toml».
pub(super) fn env_palette(envs: &Envs, active: usize, tab_env: Option<&str>, q: &str) -> Vec<(String, String, EnvChoice)> {
    let q = q.to_lowercase();
    let mut out: Vec<(String, String, EnvChoice)> = envs.list.iter().map(|e| (format!("Entorno: {}", e.name), String::new(), EnvChoice::Set(active, Some(e.name.clone())))).collect();
    if !envs.list.is_empty() {
        out.push(("Sin entorno".into(), String::new(), EnvChoice::Set(active, None)));
    }
    if let Some(p) = tab_env.and_then(|n| envs.get(n)?.sso.clone()) {
        out.push((format!("aws sso login ({p})"), String::new(), EnvChoice::Login(p)));
    }
    out.push(("Editar entornos.toml".into(), String::new(), EnvChoice::Edit));
    out.retain(|(label, ..)| label.to_lowercase().contains(&q));
    out
}
