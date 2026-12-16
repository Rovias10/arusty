//! Puente del móvil en la ventana (solo Linux): arrancarlo y pararlo (`Action::PhoneBridge`), la tarjeta con la URL de
//! acceso y el aviso si el puente sale solo. El proceso y el descriptor viven en `phone.rs`. Va aparte de `app.rs` (es
//! un hijo suyo y ve sus campos), como `app_envs.rs`.

use super::*;

/// Tarjeta del puente: la URL de acceso si corre o, con `error`, por qué no arrancó o se paró.
pub(super) struct PhoneCard {
    pub error: Option<String>,
    pub shown: Instant,
}

impl App {
    /// `Action::PhoneBridge`: sin puente, lo arranca y enseña la tarjeta; con él en marcha, solo la tarjeta.
    pub(super) fn phone_action(&mut self) {
        let error = if self.phone.is_none() { self.start_phone().err() } else { None };
        self.phone_card = Some(PhoneCard { error, shown: Instant::now() });
        self.redraw();
    }

    /// Lanza `oxido-movil` (junto a Óxido o en el `PATH`) en `[movil] escuchar`. Sus peticiones llegan al bucle
    /// principal como las de la API local (`UserEvent::Ctl`), con autoridad de móvil.
    fn start_phone(&mut self) -> Result<(), String> {
        let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
        let Some(program) = crate::phone::program(exe_dir.as_deref()) else {
            return Err(format!("No encuentro {} junto a Óxido ni en el PATH (se compila con cargo build --release -p movil).", crate::phone::PROGRAM));
        };
        let proxy = Mutex::new(self.proxy.clone());
        let send = move |call| {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Ctl(Box::new(call))));
        };
        self.phone_gen += 1;
        let (generation, proxy) = (self.phone_gen, self.proxy.clone());
        let ended = move |last| {
            let _ = proxy.send_event(UserEvent::PhoneEnded(generation, last));
        };
        let bridge = crate::phone::Bridge::start(&program, &self.config.movil_listen, send, ended).map_err(|e| format!("No se pudo arrancar {}: {e}", program.display()))?;
        self.phone = Some(bridge);
        Ok(())
    }

    /// El puente de la vez `generation` salió. Si es el que está en marcha, no lo paró Óxido: la tarjeta dice por qué.
    pub(super) fn phone_ended(&mut self, generation: u64, last: Option<String>) {
        if generation != self.phone_gen {
            return;
        }
        let Some(mut bridge) = self.phone.take() else { return };
        let code = bridge.wait().and_then(|s| s.code()).map_or_else(|| "sin código de salida".to_string(), |c| format!("código {c}"));
        let why = last.map(|l| format!(": {l}")).unwrap_or_default();
        self.phone_card = Some(PhoneCard { error: Some(format!("El puente del móvil se paró ({code}){why}")), shown: Instant::now() });
        self.redraw();
    }

    /// La tarjeta, arriba en el centro de la zona de paneles: la URL con «Copiar», «Cerrar» y «Parar», o el error.
    pub(super) fn phone_card_ui(&mut self, ctx: &egui::Context) {
        let Some(card) = &self.phone_card else { return };
        let (text, buttons): (String, &[&str]) = match (&card.error, &self.phone) {
            (Some(e), _) => (e.clone(), &["Cerrar"]),
            (None, Some(b)) => (
                format!(
                    "Abre esta URL en el móvil. Vale una sola vez: guarda una cookie y quita el token de la barra.\nSi al abrirla dice que ya se usó, alguien más la tiene: para el puente.\n\n{}\n\nCambia cada vez que arranca el puente. Quien la abra primero puede escribir en tus sesiones sin confirmar.",
                    b.url
                ),
                &["Copiar", "Cerrar", "Parar"],
            ),
            (None, None) => {
                self.phone_card = None;
                return;
            }
        };
        let shown = card.shown;
        let (theme, pal) = (&self.config.theme, &self.palette);
        let look = crate::skins::look(self.chat_skin, theme, pal);
        let area = self.term_area;
        let w = area.width().min(PROPOSAL_AREA_W);
        let mut choice = None;
        egui::Area::new(egui::Id::unique("puente-del-movil"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(area.center().x - w / 2.0, area.min.y + PANE_PAD + S2))
            .show(ctx, |ui| {
                ui.set_width(w);
                egui::Frame::NONE.fill(crate::viewer::rgb(look.bg)).corner_radius(RADIUS).show(ui, |ui| {
                    choice = crate::chat_view::proposal_card(ui, (theme, pal, &look), "Puente del móvil", None, "", &text, area.height() / 2.0, buttons, Some(shown));
                });
            });
        match choice.map(|i| buttons[i]) {
            Some("Copiar") => {
                if let Some(b) = &self.phone {
                    self.copy(b.url.clone(), false);
                }
            }
            Some("Parar") => {
                self.phone = None;
                self.phone_card = None;
            }
            Some(_) => self.phone_card = None,
            None => return,
        }
        ctx.request_repaint();
    }
}
