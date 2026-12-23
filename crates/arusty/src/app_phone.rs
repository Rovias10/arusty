//! Puente del móvil en la ventana: arrancarlo y pararlo (`Action::PhoneBridge`), la tarjeta con la URL de
//! acceso y el aviso si el puente sale solo. El proceso y el canal viven en `phone.rs`. Va aparte de `app.rs` (es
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

/// El móvil que tiene la sesión del puente: quién dijo ser al entrar y cuándo.
pub(super) struct PhoneSession {
    ip: String,
    agent: String,
    since: Instant,
}

/// Pruebas sin ratón, solo en una compilación de depuración: `ARUSTY_MOVIL_ACEPTAR=1` da acceso sin tarjeta.
pub(super) fn auto_accept() -> bool {
    cfg!(debug_assertions) && std::env::var_os("ARUSTY_MOVIL_ACEPTAR").is_some_and(|v| v == "1")
}

/// Texto de la tarjeta del puente con un móvil dentro.
fn session_text(ip: &str, agent: &str, secs: u64) -> String {
    let ago = match secs / 60 {
        0 => "hace un momento".to_string(),
        m @ 1..=59 => format!("hace {m} min"),
        m @ 60..=1439 => format!("hace {} h", m / 60),
        m => format!("hace {} d", m / 1440),
    };
    format!(
        "Un móvil tiene acceso desde {ago}.\nIP: {ip}\nNavegador: {agent}\n\nPuede leer tus conversaciones y escribir en tus sesiones sin confirmar. Su sesión acaba tras un día sin usarla o a los siete días.\nPara dar acceso a otro móvil, cierra antes esta sesión."
    )
}

/// Texto de la tarjeta «¿Dar acceso al móvil?».
fn login_text(ip: &str, agent: &str) -> String {
    let unknown = |s: &str| if s.is_empty() { "desconocido".to_string() } else { s.to_string() };
    format!(
        "Alguien ha abierto la URL del puente del móvil.\nIP: {}\nNavegador: {}\n\nSi no eres tú, rechaza: Arusty cambiará la URL. Quien entre puede leer tus conversaciones y escribir en tus sesiones sin confirmar.",
        unknown(ip),
        unknown(agent)
    )
}

impl App {
    /// `login_movil` (solo por el descriptor del puente): deja la tarjeta y contesta al pulsar. Devuelve la respuesta si
    /// es inmediata: ya hay otro acceso esperando, o `ARUSTY_MOVIL_ACEPTAR=1` acepta sin tarjeta
    /// (pruebas: solo en una compilación de depuración, para que una variable de entorno no abra el Arusty instalado).
    pub(super) fn phone_login(&mut self, ip: String, agent: String, reply: std::sync::mpsc::Sender<crate::ctl::Reply>) -> Option<crate::ctl::Reply> {
        if auto_accept() {
            self.phone_session = Some(PhoneSession { ip, agent, since: Instant::now() });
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
            self.phone_session = Some(PhoneSession { ip: login.ip, agent: login.agent, since: Instant::now() });
            crate::ctl::Reply::good(serde_json::json!({"aceptado": true}))
        } else {
            crate::ctl::Reply::bad(crate::ctl::REJECTED)
        };
        let _ = login.reply.send(reply);
        ctx.request_repaint();
    }

    /// Publica la lista de sesiones y el aspecto para el móvil (`phone_feed::Board`). Solo con alguien mirando: sin móvil no
    /// cuesta nada.
    pub(super) fn publish_phone(&self) {
        if self.phone.is_none() || !self.phone_board.watched() {
            return;
        }
        let list = crate::ctl::answer_read(&crate::ctl::Op::Sessions { project: None, open_only: false }, &self.ctl_snapshot());
        let Some(serde_json::Value::Array(sessions)) = list.datos else { return };
        let (theme, pal) = (&self.config.theme, &self.palette);
        let look = crate::phone_feed::look_json(&crate::skins::look(self.chat_skin, theme, pal), &crate::skins::chrome(self.chat_skin, theme, pal));
        self.phone_board.publish(sessions, look);
    }

    /// `fin_movil`: la sesión del móvil acabó (la cerró, caducó o no se aceptó). La URL lleva otro token desde ahora, y la
    /// tarjeta del puente, si está abierta, la enseña.
    pub(super) fn phone_session_ended(&mut self) -> crate::ctl::Reply {
        self.phone_session = None;
        let Some(bridge) = &mut self.phone else { return crate::ctl::Reply::bad("el puente ya no está en marcha") };
        let token = match bridge.renew() {
            Ok(t) => t,
            Err(e) => return crate::ctl::Reply::bad(format!("no se pudo crear otro token: {e}")),
        };
        if self.phone_card.is_some() {
            self.phone_action();
        }
        crate::ctl::Reply::good(serde_json::json!({ "token": token }))
    }

    /// `direccion_movil`: la tarjeta, si está abierta, enseña ya la URL con la dirección HTTPS.
    pub(super) fn phone_address(&mut self, url: String) -> crate::ctl::Reply {
        let Some(bridge) = &mut self.phone else { return crate::ctl::Reply::bad("el puente ya no está en marcha") };
        bridge.set_address(url);
        if self.phone_card.is_some() {
            self.phone_action();
        }
        crate::ctl::Reply::good(serde_json::Value::Null)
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
        let bridge = crate::phone::Bridge::start(&program, &self.config.movil_listen, self.phone_board.clone(), send, ended).map_err(|e| format!("No se pudo arrancar {}: {e}", program.display()))?;
        self.phone = Some(bridge);
        (self.phone_session, self.phone_login) = (None, None);
        Ok(())
    }

    /// El puente de la vez `generation` salió. Si es el que está en marcha, no lo paró Arusty: la tarjeta dice por qué.
    pub(super) fn phone_ended(&mut self, generation: u64, last: Option<String>) {
        if generation != self.phone_gen {
            return;
        }
        let Some(mut bridge) = self.phone.take() else { return };
        self.phone_session = None;
        let code = bridge.wait().and_then(|s| s.code()).map_or_else(|| "sin código de salida".to_string(), |c| format!("código {c}"));
        let why = last.map(|l| format!(": {l}")).unwrap_or_default();
        self.phone_card = Some(PhoneCard { error: Some(format!("El puente del móvil se paró ({code}){why}")), shown: Instant::now(), qr: None });
        self.redraw();
    }

    /// La tarjeta, arriba en el centro de la zona de paneles: la URL con «Copiar», «Cerrar» y «Parar» y su QR, o el error.
    pub(super) fn phone_card_ui(&mut self, ctx: &egui::Context) {
        let Some(card) = &self.phone_card else { return };
        let (text, buttons): (String, &[&str]) = match (&card.error, &self.phone) {
            (Some(e), _) => (e.clone(), &["Ocultar"]),
            (None, Some(_)) if self.phone_session.is_some() => {
                let s = self.phone_session.as_ref().expect("comprobado en la guarda");
                (session_text(&s.ip, &s.agent, s.since.elapsed().as_secs()), &["Ocultar", "Cerrar su sesión", "Parar"])
            }
            (None, Some(b)) => (
                format!(
                    "Escanea el QR con el móvil o abre esta URL. Vale una sola vez: antes de entrar, Arusty te pregunta aquí.\nSi al abrirla dice que ya se usó, alguien más la tiene.{}\n\n{}\n\nCambia cada vez que arranca el puente o acaba la sesión del móvil.",
                    crate::phone::firewall_note(&self.config.movil_listen, cfg!(windows)),
                    b.url
                ),
                &["Copiar", "Ocultar", "Parar"],
            ),
            (None, None) => {
                self.phone_card = None;
                return;
            }
        };
        let (shown, qr) = (card.shown, card.qr.as_ref().filter(|_| self.phone_session.is_none()));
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
            // Un puente nuevo: con el proceso se van los secretos de la sesión y sus conexiones abiertas.
            Some("Cerrar su sesión") => {
                self.phone = None;
                self.phone_action();
            }
            Some("Parar") => {
                self.phone = None;
                self.phone_session = None;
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
        let s = super::session_text("100.64.0.7", "Firefox", 7300);
        assert!(s.contains("desde hace 2 h") && s.contains("IP: 100.64.0.7") && s.contains("Navegador: Firefox"), "{s}");
        assert!(super::login_text("", "").contains("IP: desconocido\nNavegador: desconocido"));
    }
}
