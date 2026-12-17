//! Puente del móvil en la ventana (solo Linux): arrancarlo y pararlo (`Action::PhoneBridge`), la tarjeta con la URL de
//! acceso y el aviso si el puente sale solo. El proceso y el descriptor viven en `phone.rs`. Va aparte de `app.rs` (es
//! un hijo suyo y ve sus campos), como `app_envs.rs`.

use super::*;

/// Tarjeta del puente: la URL de acceso si corre o, con `error`, por qué no arrancó o se paró.
pub(super) struct PhoneCard {
    pub error: Option<String>,
    pub shown: Instant,
    /// El QR de la URL, calculado una vez al abrir la tarjeta.
    pub qr: Option<crate::qr::Qr>,
}

/// Primer acceso de un móvil (`ctl::Op::PhoneLogin`): lo que enseña la tarjeta y a quién se contesta.
pub(super) struct PhoneLogin {
    ip: String,
    agent: String,
    reply: std::sync::mpsc::Sender<crate::ctl::Reply>,
    shown: Instant,
}

/// Texto de la tarjeta «¿Dar acceso al móvil?».
fn login_text(ip: &str, agent: &str) -> String {
    let unknown = |s: &str| if s.is_empty() { "desconocido".to_string() } else { s.to_string() };
    format!(
        "Alguien ha abierto la URL del puente del móvil.\nIP: {}\nNavegador: {}\n\nSi no eres tú, rechaza y para el puente: quien entre puede escribir en tus sesiones sin confirmar.",
        unknown(ip),
        unknown(agent)
    )
}

impl App {
    /// `login_movil` (solo por el descriptor del puente): deja la tarjeta y contesta al pulsar. Devuelve la respuesta si
    /// es inmediata: ya hay otro acceso esperando, o `ARUSTY_MOVIL_ACEPTAR=1` (solo para pruebas) acepta sin tarjeta.
    pub(super) fn phone_login(&mut self, ip: String, agent: String, reply: std::sync::mpsc::Sender<crate::ctl::Reply>) -> Option<crate::ctl::Reply> {
        if std::env::var_os("ARUSTY_MOVIL_ACEPTAR").is_some_and(|v| v == "1") {
            return Some(crate::ctl::Reply::good(serde_json::json!({"aceptado": true})));
        }
        if self.phone_login.as_ref().is_some_and(|l| l.shown.elapsed() < crate::ctl::CONFIRM_TIMEOUT) {
            return Some(crate::ctl::Reply::bad("ya hay otro acceso esperando en Arusty"));
        }
        self.phone_login = Some(PhoneLogin { ip, agent, reply, shown: Instant::now() });
        // La URL ya no vale (es de un solo uso) y su tarjeta ocupa el mismo sitio: se cierra.
        self.phone_card = None;
        self.redraw();
        None
    }

    /// La tarjeta «¿Dar acceso al móvil?», arriba en el centro de la zona de paneles. Desaparece si se para el puente o
    /// pasan `CONFIRM_TIMEOUT` (el puente ya habrá dado el intento por perdido).
    pub(super) fn phone_login_ui(&mut self, ctx: &egui::Context) {
        let Some(login) = &self.phone_login else { return };
        if self.phone.is_none() || login.shown.elapsed() >= crate::ctl::CONFIRM_TIMEOUT {
            self.phone_login = None;
            return;
        }
        let (text, shown) = (login_text(&login.ip, &login.agent), login.shown);
        let buttons: &[&str] = &["Aceptar", "Rechazar"];
        let (theme, pal) = (&self.config.theme, &self.palette);
        let look = crate::skins::look(self.chat_skin, theme, pal);
        let area = self.term_area;
        let w = area.width().min(PROPOSAL_AREA_W);
        let mut choice = None;
        egui::Area::new(egui::Id::unique("acceso-del-movil"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(area.center().x - w / 2.0, area.min.y + PANE_PAD + S2))
            .show(ctx, |ui| {
                ui.set_width(w);
                egui::Frame::NONE.fill(crate::viewer::rgb(look.bg)).corner_radius(RADIUS).show(ui, |ui| {
                    choice = crate::chat_view::proposal_card(ui, (theme, pal, &look), "¿Dar acceso al móvil?", None, "", &text, area.height() / 2.0, buttons, Some(shown));
                });
            });
        let Some(i) = choice else {
            // La cuenta atrás de la tarjeta necesita frames; uno por segundo basta.
            ctx.request_repaint_after(Duration::from_secs(1));
            return;
        };
        let login = self.phone_login.take().expect("comprobado arriba");
        let reply = if buttons[i] == "Aceptar" {
            crate::ctl::Reply::good(serde_json::json!({"aceptado": true}))
        } else {
            crate::ctl::Reply::bad(crate::ctl::REJECTED)
        };
        let _ = login.reply.send(reply);
        ctx.request_repaint();
    }

    /// `Action::PhoneBridge`: sin puente, lo arranca y enseña la tarjeta; con él en marcha, solo la tarjeta.
    pub(super) fn phone_action(&mut self) {
        let error = if self.phone.is_none() { self.start_phone().err() } else { None };
        let qr = self.phone.as_ref().filter(|_| error.is_none()).and_then(|b| crate::qr::Qr::encode(b.url.as_bytes()));
        self.phone_card = Some(PhoneCard { error, shown: Instant::now(), qr });
        self.redraw();
    }

    /// Lanza `arusty-movil` (junto a Arusty, `phone::program`) en `[movil] escuchar`. Sus peticiones llegan al bucle
    /// principal como las de la API local (`UserEvent::Ctl`), con autoridad de móvil.
    fn start_phone(&mut self) -> Result<(), String> {
        let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
        let program = crate::phone::program(exe_dir.as_deref())?;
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

    /// El puente de la vez `generation` salió. Si es el que está en marcha, no lo paró Arusty: la tarjeta dice por qué.
    pub(super) fn phone_ended(&mut self, generation: u64, last: Option<String>) {
        if generation != self.phone_gen {
            return;
        }
        let Some(mut bridge) = self.phone.take() else { return };
        let code = bridge.wait().and_then(|s| s.code()).map_or_else(|| "sin código de salida".to_string(), |c| format!("código {c}"));
        let why = last.map(|l| format!(": {l}")).unwrap_or_default();
        self.phone_card = Some(PhoneCard { error: Some(format!("El puente del móvil se paró ({code}){why}")), shown: Instant::now(), qr: None });
        self.redraw();
    }

    /// La tarjeta, arriba en el centro de la zona de paneles: la URL con «Copiar», «Cerrar» y «Parar» y su QR, o el error.
    pub(super) fn phone_card_ui(&mut self, ctx: &egui::Context) {
        let Some(card) = &self.phone_card else { return };
        let (text, buttons): (String, &[&str]) = match (&card.error, &self.phone) {
            (Some(e), _) => (e.clone(), &["Cerrar"]),
            (None, Some(b)) => (
                format!(
                    "Escanea el QR con el móvil o abre esta URL. Vale una sola vez: guarda una cookie y quita el token de la barra.\nSi al abrirla dice que ya se usó, alguien más la tiene: para el puente.\n\n{}\n\nCambia cada vez que arranca el puente. Quien la abra primero puede escribir en tus sesiones sin confirmar.",
                    b.url
                ),
                &["Copiar", "Cerrar", "Parar"],
            ),
            (None, None) => {
                self.phone_card = None;
                return;
            }
        };
        let (shown, qr) = (card.shown, card.qr.as_ref());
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
                    if let Some(qr) = qr.filter(|_| card.error.is_none()) {
                        ui.add_space(S2);
                        ui.vertical_centered(|ui| paint_qr(ui, qr));
                        ui.add_space(S2);
                    }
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

/// Módulos negros sobre blanco con el margen de 4 módulos que pide la norma, también en los temas oscuros: los lectores
/// esperan oscuro sobre claro. Cada módulo mide un número entero de píxeles para que no salgan rayas entre ellos.
fn paint_qr(ui: &mut egui::Ui, qr: &crate::qr::Qr) {
    const MODULE: f32 = 4.0;
    const BORDER: usize = 4;
    let ppp = ui.ctx().pixels_per_point();
    let m = (MODULE * ppp).round().max(1.0) / ppp;
    let side = (qr.size + 2 * BORDER) as f32 * m;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let origin = ((rect.min.to_vec2() * ppp).round() / ppp).to_pos2();
    let painter = ui.painter();
    painter.rect_filled(egui::Rect::from_min_size(origin, rect.size()), 0.0, Color32::WHITE);
    for y in 0..qr.size {
        for x in 0..qr.size {
            if qr.dark(x, y) {
                let at = origin + egui::vec2((x + BORDER) as f32 * m, (y + BORDER) as f32 * m);
                painter.rect_filled(egui::Rect::from_min_size(at, egui::vec2(m, m)), 0.0, Color32::BLACK);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn la_tarjeta_de_acceso_dice_quien_entra() {
        let t = super::login_text("100.64.0.7", "Mozilla/5.0 (Android)");
        assert!(t.contains("IP: 100.64.0.7") && t.contains("Navegador: Mozilla/5.0 (Android)"), "{t}");
        assert!(super::login_text("", "").contains("IP: desconocido\nNavegador: desconocido"));
    }
}
