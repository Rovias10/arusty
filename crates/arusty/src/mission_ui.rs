//! Lo que se ve de una misión en el chat: la tarjeta «Sigue hasta que…», la franja que dice por dónde va, el parte y la lista de
//! «Deshacer». Va entre la conversación y el cuadro de escribir. Hijo de `mission_view.rs`.

use super::*;
use crate::missions::{End, dollars, minutes};
use crate::snapshot::Change;
use egui::{Align, Color32, Layout, Sense};

type Parts<'a> = (&'a Theme, &'a Palette, &'a Look);

/// Parte del alto del chat que ocupan como mucho la tarjeta y el parte.
const MAX_SHARE: f32 = 0.7;
/// Líneas de la salida de la comprobación que se enseñan.
const OUTPUT_LINES: usize = 10;
/// Ficheros del parte que salen sin pulsar «y N más».
const FILES: usize = 6;
/// En un panel más estrecho, los botones de la franja bajan a su propia línea.
const NARROW: f32 = 560.0;

/// Rótulo del botón que abre la tarjeta: el único sitio para entrar, con la paleta.
pub(crate) const LABEL: &str = "sigue hasta que…";
pub(crate) const TIP: &str = "Claude trabaja solo hasta que una comprobación pase. Arusty la ejecuta, contesta los «¿sigo?» y te deja un parte.";
/// Bandera de la pastilla de «Píxel».
pub(crate) const FLAG: crate::pixel_art::Sprite = &["##.....", "#####..", "#######", "#####..", "##.....", "#......", "#......"];

/// Clic en la franja o en el parte.
enum Act {
    Stop,
    Resume,
    Toggle,
    Output,
    AllFiles,
    Accept,
    Again,
    SendAgain(String),
    AgainText(String),
    Undo,
    Mark(usize, bool),
    ConfirmUndo,
    UndoOne(String),
    Back,
    Changes,
    Open(String),
}

/// Colores de la misión en la skin.
struct Ink {
    fg: Color32,
    weak: Color32,
    title: Color32,
    good: Color32,
    bad: Color32,
    wait: Color32,
    main: (Color32, Color32),
    danger: (Color32, Color32),
}

fn ink((theme, pal, look): Parts) -> Ink {
    use crate::conversation_view::pix;
    let c = crate::skins::chrome(look.skin, theme, pal);
    let title = match look.skin {
        Skin::Clasico => rgb(crate::skins::blue(theme)),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => pix::USER_BORDER,
        Skin::Terminal | Skin::Retro => rgb(look.accent),
    };
    let main = match look.skin {
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => (pix::GREEN, Color32::WHITE),
        Skin::Retro => (rgb(look.accent), crate::skins::retro::ON_AMBER),
        _ => (rgb(c.focus_bg), rgb(c.focus_fg)),
    };
    let red = c.env_color(crate::envs::Color::Rojo);
    let danger = if look.skin.is_pixel() { (pix::RED, Color32::WHITE) } else { (rgb(red), rgb(c.on_env(red))) };
    Ink { fg: rgb(look.fg), weak: rgb(look.weak), title, good: rgb(c.env_color(crate::envs::Color::Verde)), bad: rgb(look.error), wait: rgb(c.wait), main, danger }
}

fn para(ui: &mut egui::Ui, text: impl Into<String>, size: f32, color: Color32) {
    ui.add(Label::new(RichText::new(text.into()).size(size).color(color)).wrap());
}

/// Rótulo de un apartado de la tarjeta o del parte.
fn head(ui: &mut egui::Ui, (_, _, look): Parts, text: &str, color: Color32) {
    ui.add_space(S1);
    ui.add(Label::new(RichText::new(crate::module_view::caption(look, text)).size(SMALL).strong().color(color)).wrap());
}

fn mono(ui: &mut egui::Ui, parts: Parts, text: &str) {
    let add = |ui: &mut egui::Ui| ui.add(Label::new(RichText::new(text).monospace().size(SMALL).color(rgb(parts.2.fg))).wrap());
    if parts.2.skin.is_pixel() {
        crate::conversation_view::pixel_inset(ui, add);
    } else {
        Frame::NONE.stroke(Stroke::new(LINE, rgb(parts.2.weak).gamma_multiply(0.4))).corner_radius(parts.2.radius).inner_margin(S2 as i8).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui);
        });
    }
}

/// Lo que se desplaza en la tarjeta y en el parte. El alto mínimo es el mismo que el máximo: si no, egui lo limita al alto del panel
/// en el frame anterior, y al crecer la tarjeta sus botones quedan tapados hasta que algo vuelve a pintar.
fn scroll(id: &str, max_h: f32) -> ScrollArea {
    ScrollArea::vertical().id_salt(id).max_height(max_h).min_scrolled_height(max_h)
}

/// Barra de lo gastado con su cifra.
fn meter(ui: &mut egui::Ui, parts: Parts, k: &Ink, value: f32, text: &str) {
    let color = if value >= 0.8 { k.wait } else { k.good };
    ui.horizontal(|ui| {
        let w = (ui.available_width() * 0.25).clamp(48.0, 160.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, 12.0), Sense::hover());
        if parts.2.skin.is_pixel() {
            let mut c = crate::pixel_art::Canvas::default();
            crate::pixel_art::bar(&mut c, r.min, r.size(), 12, value.clamp(0.0, 1.0), color);
            c.paint(ui.painter());
        } else {
            let (r, round) = (r.shrink2(vec2(0.0, 3.0)), parts.2.radius.min(3.0));
            ui.painter().rect_filled(r, round, k.weak.gamma_multiply(0.3));
            ui.painter().rect_filled(r.with_max_x(r.left() + r.width() * value.clamp(0.0, 1.0)), round, color);
        }
        ui.add(Label::new(RichText::new(text).size(SMALL).color(k.weak)).truncate());
    });
}

fn worked(ms: u64) -> String {
    match ms / 60_000 {
        0 => "menos de 1 min".into(),
        m if m < 60 => format!("{m} min"),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

/// Lo que cuesta que Claude vuelva a leer la conversación y cuántos tokens son; `None` si no se sabe.
fn read_price(model: &str, info: &ChatInfo) -> Option<(f64, u64)> {
    let tokens = info.context.filter(|c| *c > 0)?;
    let hour = Duration::from_secs(3600);
    cost(model, |p| if info.warm { crate::savings::read_cost(tokens, p) } else { crate::savings::rewrite_cost(tokens, hour, p) }).map(|c| (c, tokens))
}

/// La carpeta en corto: `~/dev/x`.
fn short(p: &std::path::Path) -> String {
    let home = std::env::home_dir().unwrap_or_default();
    p.strip_prefix(&home).map_or_else(|_| p.display().to_string(), |r| if r.as_os_str().is_empty() { "~".into() } else { format!("~/{}", r.display()) })
}

impl ChatPane {
    /// La pastilla se ve encendida con la tarjeta abierta o con una misión en este chat.
    pub(crate) fn mission_pill_on(&self) -> bool {
        self.mission.form.is_some() || self.mission.live.is_some()
    }

    /// La tarjeta, o la franja con el parte, entre la conversación y el cuadro de escribir.
    pub(crate) fn mission_ui(&mut self, ui: &mut egui::Ui, parts: Parts, info: &ChatInfo, out: &mut Vec<ChatAction>) {
        if !self.mission_pill_on() {
            return;
        }
        let id = egui::Id::unique(("chat-mision", self.state.session.as_str()));
        let max_h = (ui.available_height() * MAX_SHARE).max(80.0);
        egui::Panel::bottom(id).resizable(false).show_separator_line(false).frame(Frame::NONE.inner_margin(Margin::symmetric(S3 as i8, S1 as i8))).show(ui, |ui| {
            if self.mission.live.is_some() {
                self.mission_strip(ui, parts, info, max_h, out);
            } else {
                self.mission_form(ui, parts, info, max_h, out);
            }
        });
    }

    fn mission_form(&mut self, ui: &mut egui::Ui, parts: Parts, info: &ChatInfo, max_h: f32, out: &mut Vec<ChatAction>) {
        let Some(mut f) = self.mission.form.take() else { return };
        let (k, look) = (ink(parts), parts.2);
        let model = self.cost_model(info);
        let (mut start, mut cancel) = (false, false);
        card(ui, parts, k.title, |ui| {
            crate::module_view::style(ui, look, &crate::skins::chrome(look.skin, parts.0, parts.1));
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                card_title(ui, look, "Sigue hasta que…", k.title);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| cancel |= close_button(ui, parts.1).on_hover_text("Cerrar").clicked());
            });
            // Los botones y el precio quedan siempre a la vista: solo se desplaza lo de encima.
            scroll("mision-tarjeta", (max_h - 130.0).max(60.0)).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                form_fields(ui, parts, &k, &mut f, &self.launch.cwd);
            });
            ui.add_space(S1);
            let read = read_form(&f, &self.launch.cwd);
            let blocked = f.found.as_ref().filter(|x| !x.git || x.blocked.is_some()).is_some();
            if let Some(e) = f.error.as_deref().or(read.as_ref().err().copied().filter(|_| blocked)) {
                para(ui, e, SMALL, k.bad);
            }
            if let Some(b) = f.found.as_ref().and_then(|x| x.blocked.as_ref()) {
                para(ui, format!("{b}."), SMALL, k.weak);
            }
            let cap = super::cap(&f.usd).map(dollars);
            let each = match read_price(&model, info) {
                Some((c, tokens)) if info.warm => format!("Cada paso vuelve a leer esta conversación: {} por {}k tokens. ", crate::savings::approx(c), tokens / 1000),
                Some((c, tokens)) => format!("El primer mensaje cuesta {}: la caché ha caducado y son {}k tokens. ", crate::savings::approx(c), tokens / 1000),
                None => String::new(),
            };
            para(ui, format!("{each}Puede gastar hasta {}.", cap.as_deref().unwrap_or("el tope")), SMALL, k.weak);
            ui.add_space(S1);
            ui.horizontal_wrapped(|ui| {
                let label = match (self.state.busy, &f.found, &cap) {
                    (true, ..) => "Claude está trabajando".to_string(),
                    (_, None, _) => "Mirando el proyecto…".into(),
                    (.., Some(c)) => format!("Empezar · hasta {c}"),
                    _ => "Empezar".into(),
                };
                start = button_with(ui, look, &label, !self.state.busy && f.found.is_some() && !blocked, Some(k.main)).clicked_by(egui::PointerButton::Primary);
                cancel |= button(ui, look, "Cancelar", true).clicked();
            });
        });
        if start {
            f.error = None;
            self.mission_start(f, out);
        } else if !cancel {
            self.mission.form = Some(f);
        }
    }

    fn mission_strip(&mut self, ui: &mut egui::Ui, parts: Parts, info: &ChatInfo, max_h: f32, out: &mut Vec<ChatAction>) {
        let (k, look) = (ink(parts), parts.2);
        let model = self.cost_model(info);
        let mut act = None;
        let Some(l) = &self.mission.live else { return };
        let m = &l.m;
        let color = match &m.phase {
            Phase::Ended(_) if m.card().report.as_ref().is_some_and(|r| !r.broken.is_empty() || !r.unchecked.is_empty()) => k.bad,
            Phase::Ended(End::Passed) => k.good,
            Phase::Ended(End::Stopped(_)) => k.bad,
            Phase::Ended(End::Unchecked) | Phase::NeedsYou(_) | Phase::Confirm(_) | Phase::Paused(_) | Phase::Later { .. } => k.wait,
            _ => k.title,
        };
        let ended = matches!(m.phase, Phase::Ended(_));
        card(ui, parts, color, |ui| {
            crate::module_view::style(ui, look, &crate::skins::chrome(look.skin, parts.0, parts.1));
            ui.set_min_width(ui.available_width());
            let title = match &m.phase {
                Phase::Ended(End::Passed) => "Misión acabada".to_string(),
                Phase::Ended(End::Unchecked) => "Misión sin comprobar".into(),
                Phase::Ended(_) => "Misión sin acabar".into(),
                Phase::NeedsYou(_) | Phase::Confirm(_) => "Misión: te espera".into(),
                Phase::Paused(_) => "Misión en pausa".into(),
                _ => format!("Misión: intento {} de {}", m.card().attempt, missions::ATTEMPTS),
            };
            let narrow = ui.available_width() < NARROW;
            ui.horizontal(|ui| {
                card_title(ui, look, &title, color);
                if !narrow {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| strip_buttons(ui, parts, &k, l, &mut act));
                }
            });
            para(ui, m.doing(), TEXT, k.fg);
            if matches!(m.phase, Phase::NeedsYou(_)) {
                para(ui, "Contesta la tarjeta de abajo y sigue sola.", SMALL, k.weak);
                if m.boxed && self.state.permission.as_ref().is_some_and(|p| p.tool == "Bash") {
                    para(ui, "Aunque la permitas, la orden va sin red y sin tus claves. Lo que haya que subir o publicar, hazlo tú al acabar.", SMALL, k.weak);
                }
            }
            if !m.held().is_empty() && matches!(m.phase, Phase::Paused(_)) {
                ui.horizontal_wrapped(|ui| {
                    for p in m.held() {
                        if ui.link(RichText::new(p).monospace().size(SMALL).color(k.title)).on_hover_text("Verlo").clicked() {
                            act = Some(Act::Open(p.clone()));
                        }
                    }
                });
            }
            if matches!(m.phase, Phase::Paused(_)) {
                let price = read_price(&model, info).map(|(c, _)| format!(" ({})", crate::savings::approx(c))).unwrap_or_default();
                let text = if m.card().order.argv.is_empty() { format!("«Seguir» manda un mensaje a Claude{price}.") } else { format!("«Seguir» ejecuta antes la comprobación, que no gasta. Solo si falla manda un mensaje a Claude{price}.") };
                para(ui, text, SMALL, k.weak);
            }
            meter(ui, parts, &k, (m.spent / m.limits.usd.max(0.01)) as f32, &format!("{} de {} · {} de {}", dollars(m.spent), dollars(m.limits.usd), worked(m.worked_ms), minutes(m.limits.minutes)));
            if narrow {
                ui.add_space(S1);
                ui.horizontal_wrapped(|ui| strip_buttons(ui, parts, &k, l, &mut act));
            }
            if !ended && l.output && let Some(t) = l.tail(OUTPUT_LINES) {
                ui.add_space(S1);
                mono(ui, parts, if t.is_empty() { "Aún no ha escrito nada." } else { &t });
            }
            if ended && l.open {
                report(ui, parts, &k, l, (max_h - 130.0).max(80.0), &mut act);
            }
        });
        if let Some(a) = act {
            self.mission_act(a, out);
        }
    }

    pub(super) fn mission_undo(&mut self) {
        if let Some(l) = &mut self.mission.live {
            l.undo = Some(super::Undo { steps: None, shown: Instant::now(), working: false });
            l.worker.send(Job::Plan(Box::new(l.m.clone())));
        }
    }

    fn mission_act(&mut self, a: Act, out: &mut Vec<ChatAction>) {
        let busy = self.state.busy;
        let Some(l) = &mut self.mission.live else { return };
        match a {
            Act::Stop => self.mission_step(missions::Event::Stop, out),
            // Un turno de un `claude` sin guardia no es de la misión: se corta (`Effect::MarkResume`).
            Act::Resume => {
                let busy = busy && self.mission.guarded;
                self.mission_step(missions::Event::Resume { busy }, out);
            }
            Act::Toggle => l.open = !l.open,
            Act::Output => l.output = !l.output,
            Act::AllFiles => l.all_files = !l.all_files,
            Act::Accept => return self.mission_close(out),
            Act::Again => l.again = Some(String::new()),
            Act::AgainText(t) => l.again = Some(t),
            Act::SendAgain(t) => {
                l.again = None;
                self.mission_step(missions::Event::Again(t), out);
            }
            Act::Undo => self.mission_undo(),
            Act::UndoOne(p) => l.worker.send(Job::UndoOne(p)),
            Act::Mark(i, on) => {
                if let Some(super::Undo { steps: Some(Ok(s)), .. }) = &mut l.undo {
                    s[i].on = on;
                }
            }
            Act::ConfirmUndo => {
                if let Some(u) = l.undo.as_mut().filter(|u| !u.working)
                    && let Some(Ok(steps)) = &u.steps
                {
                    let paths = steps.iter().filter(|s| s.on && s.keep.is_none()).map(|s| s.path.clone()).collect();
                    u.working = true;
                    l.worker.send(Job::Undo(paths));
                }
            }
            Act::Back => (l.again, l.undo) = (None, None),
            Act::Open(p) => out.push(ChatAction::Conv(ConvAction::OpenFile(l.m.root.join(p), None))),
            Act::Changes => out.push(ChatAction::Conv(ConvAction::OpenChanges { tool_use_id: String::new() })),
        }
        self.mission_poll(out);
    }
}

fn form_fields(ui: &mut egui::Ui, parts: Parts, k: &Ink, f: &mut Form, cwd: &std::path::Path) {
    let open = f.found.as_ref().and_then(|x| x.open.clone());
    match &open {
        None => para(ui, "Claude trabaja solo, sin que estés delante, hasta que la comprobación pase.", SMALL, k.weak),
        // Se dice antes de empezar: así no sirve para dejarla de noche.
        Some(why) => para(ui, format!("Aquí no puede trabajar sola: {why}. Claude te preguntará antes de cada orden que no solo lea, y Arusty antes de cada comprobación."), SMALL, k.wait),
    }
    head(ui, parts, "1. Qué tiene que estar hecho", k.fg);
    ui.add(TextEdit::multiline(&mut f.goal).desired_rows(2).desired_width(f32::INFINITY).hint_text("Por ejemplo: que el buscador encuentre palabras sin tilde"));
    head(ui, parts, "2. Qué orden lo comprueba", k.fg);
    let hint = if f.found.is_none() { "Mirando el proyecto…" } else { "Por ejemplo: npm test" };
    ui.add(TextEdit::singleline(&mut f.line).font(egui::FontId::monospace(TEXT)).desired_width(f32::INFINITY).hint_text(hint));
    form_check(ui, parts, k, f, cwd, open.is_none());
    ui.add(TextEdit::singleline(&mut f.criterion).desired_width(f32::INFINITY).hint_text("¿Algo más, que mirarás tú? (opcional)"));
    head(ui, parts, "3. Líneas rojas", k.fg);
    ui.add(TextEdit::multiline(&mut f.red).desired_rows(1).desired_width(f32::INFINITY).hint_text("Lo que no debe tocar (opcional). Se lo pide a Claude"));
    let walls = if open.is_none() {
        "Esto no puede hacerlo aunque quiera: sus órdenes van sin red, sin tus claves y sin escribir fuera del proyecto ni en git. Los commits los haces tú."
    } else {
        "Subir a GitHub, publicar, desplegar o escribir fuera del proyecto te lo pregunta siempre."
    };
    para(ui, walls, SMALL, k.weak);
    head(ui, parts, "Se para sola al llegar a", k.fg);
    ui.horizontal_wrapped(|ui| {
        ui.add(TextEdit::singleline(&mut f.usd).desired_width(TEXT * 3.5));
        ui.label(RichText::new("$ a precio de API,").size(SMALL).color(k.weak));
        ui.add(TextEdit::singleline(&mut f.hours).desired_width(TEXT * 2.5));
        ui.label(RichText::new(format!("horas o {} intentos", missions::ATTEMPTS)).size(SMALL).color(k.weak));
    });
}

/// Bajo la orden de la tarjeta: lo que se ejecuta exactamente, de dónde sale y las demás propuestas.
fn form_check(ui: &mut egui::Ui, parts: Parts, k: &Ink, f: &mut Form, cwd: &std::path::Path, boxed: bool) {
    let found = f.found.clone().unwrap_or_default();
    let dir = f.dir.clone().unwrap_or_else(|| cwd.to_path_buf());
    match crate::checks::argv(&f.line) {
        Some(argv) => {
            let from = found.checks.iter().find(|c| c.line == f.line.trim()).map(|c| format!("Sale de {}. ", c.from)).unwrap_or_default();
            let how = if boxed { ", sin red y sin tus claves" } else { "" };
            let exact = crate::tasks::shell_line(&argv);
            let same = exact == f.line.trim();
            let end = if same { "Se ejecuta tal cual." } else { "Se ejecuta exactamente esto:" };
            para(ui, format!("{from}Arusty la ejecuta al acabar cada turno en {}{how}, con {} min como mucho. {end}", short(&dir), missions::CHECK_MINUTES), SMALL, k.weak);
            if !same {
                mono(ui, parts, &exact);
            }
        }
        None if f.found.is_some() => para(ui, "Sin orden, nadie comprueba nada: la misión acaba cuando Claude diga que ha acabado.", SMALL, k.wait),
        None => {}
    }
    let others: Vec<_> = found.checks.iter().filter(|c| c.line != f.line.trim()).collect();
    if !others.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("También:").size(SMALL).color(k.weak));
            for c in others {
                if ui.link(RichText::new(&c.line).monospace().size(SMALL).color(k.title)).on_hover_text(format!("Sale de {}", c.from)).clicked() {
                    (f.line, f.dir) = (c.line.clone(), Some(c.dir.clone()));
                }
            }
        });
    }
}

fn strip_buttons(ui: &mut egui::Ui, parts: Parts, k: &Ink, l: &Live, act: &mut Option<Act>) {
    let look = parts.2;
    let mut hit = |ui: &mut egui::Ui, text: &str, fill, a: Act| {
        if button_with(ui, look, text, true, fill).clicked() {
            *act = Some(a);
        }
    };
    match &l.m.phase {
        Phase::Ended(_) => hit(ui, if l.open { "Ocultar el parte" } else { "Ver el parte" }, None, Act::Toggle),
        Phase::Paused(_) => {
            hit(ui, "Seguir", Some(k.main), Act::Resume);
            hit(ui, "Terminar", None, Act::Stop);
        }
        Phase::Confirm(_) => {
            hit(ui, "Comprobar", Some(k.main), Act::Resume);
            hit(ui, "Parar", Some(k.danger), Act::Stop);
        }
        _ => hit(ui, "Parar", Some(k.danger), Act::Stop),
    }
    if !matches!(l.m.phase, Phase::Ended(_)) && (l.check.is_some() || l.m.card().last.is_some()) {
        hit(ui, if l.output { "Ocultar la salida" } else { "Ver la salida" }, None, Act::Output);
    }
}

/// El parte: qué se hizo, cómo se comprobó, qué ha cambiado, qué decidió Claude y cuánto costó.
fn report(ui: &mut egui::Ui, parts: Parts, k: &Ink, l: &Live, max_h: f32, act: &mut Option<Act>) {
    let (m, look) = (&l.m, parts.2);
    let c = m.card();
    let Some(r) = &c.report else {
        ui.add_space(S1);
        para(ui, "Arusty prepara el parte…", SMALL, k.weak);
        return;
    };
    if let Some(u) = &l.undo {
        return undo_ui(ui, parts, k, l, u, max_h, act);
    }
    scroll("mision-parte", max_h).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        if !r.broken.is_empty() {
            head(ui, parts, "Han cambiado ficheros protegidos", k.bad);
            para(ui, "Deciden qué se comprueba o los ejecuta otro programa. Si no lo permitiste tú, deshazlos antes de seguir.", SMALL, k.fg);
            for p in &r.broken {
                ui.horizontal_wrapped(|ui| {
                    if ui.link(RichText::new(p).monospace().size(SMALL).color(k.bad)).on_hover_text("Verlo").clicked() {
                        *act = Some(Act::Open(p.clone()));
                    }
                    // De los de fuera del proyecto solo se sabe que han cambiado.
                    if std::path::Path::new(p).is_absolute() {
                        ui.label(RichText::new("fuera del proyecto: devuélvelo tú").size(SMALL).color(k.weak));
                    } else if button(ui, look, "Deshacer ese fichero", l.worker.pending == 0).on_hover_text("Vuelve a como estaba al empezar. Lo que hay ahora se copia antes").clicked_by(egui::PointerButton::Primary) {
                        *act = Some(Act::UndoOne(p.clone()));
                    }
                });
            }
        }
        if !r.unchecked.is_empty() {
            para(ui, format!("Sin comprobar si han cambiado, porque no se pueden leer: {}. Míralos tú.", r.unchecked.join(", ")), TEXT, k.bad);
        }
        let runs: Vec<&str> = r.runs.iter().filter(|p| !r.broken.contains(p)).map(String::as_str).collect();
        if !runs.is_empty() {
            para(ui, format!("Míralos antes de hacer commit: otros programas (git, npm, el CI, el editor) ejecutan solos estos ficheros, y la misión los ha cambiado: {}.", runs.join(", ")), TEXT, k.bad);
        }
        head(ui, parts, "Encargo", k.title);
        para(ui, &c.order.goal, TEXT, k.fg);
        head(ui, parts, "Comprobación", k.title);
        match (&c.last, c.order.argv.is_empty()) {
            (_, true) => para(ui, "No había ninguna orden: nadie lo ha comprobado.", TEXT, k.wait),
            (None, _) => para(ui, "No llegó a ejecutarse.", TEXT, k.wait),
            (Some(x), _) => {
                para(ui, format!("{}: {}{}", c.order.line, x.text(), if x.secs == 0 { String::new() } else { format!(" · {}", crate::activity::clock(x.secs)) }), TEXT, if !x.passed() { k.bad } else if x.empty { k.wait } else { k.good });
                if x.passed() && c.before == Some(true) {
                    para(ui, "Ya pasaba antes de empezar: no demuestra que el encargo esté hecho. Míralo tú.", SMALL, k.wait);
                }
                if ui.link(RichText::new(if l.output { "Ocultar la salida" } else { "Ver la salida" }).size(SMALL).color(k.title)).clicked() {
                    *act = Some(Act::Output);
                }
                if l.output {
                    mono(ui, parts, &l.tail(OUTPUT_LINES).filter(|t| !t.is_empty()).unwrap_or_else(|| "No escribió nada.".into()));
                }
            }
        }
        if !r.touched.is_empty() {
            para(ui, format!("Ojo: ha cambiado tests, ajustes o ficheros que usa la comprobación: {}.", r.touched.join(", ")), SMALL, k.wait);
        }
        if !c.order.criterion.is_empty() {
            para(ui, format!("Te toca mirar: {}", c.order.criterion), SMALL, k.wait);
        }
        head(ui, parts, "Lo que dice Claude", k.title);
        if l.summary.is_empty() {
            para(ui, "No llegó a decir nada.", SMALL, k.weak);
        }
        for (i, b) in l.summary.iter().enumerate() {
            crate::viewer::block_ui(ui, (1 << 30) | i, b, None, TEXT, parts.0, true, Some(look.skin));
        }
        head(ui, parts, &if r.files.is_empty() { "Ficheros".to_string() } else { format!("Ficheros ({})", r.files.len()) }, k.title);
        if r.files.is_empty() {
            para(ui, r.no_undo.as_deref().unwrap_or("No ha cambiado ninguno."), SMALL, k.weak);
        }
        for f in r.files.iter().take(if l.all_files { usize::MAX } else { FILES }) {
            file_line(ui, parts, k, &f.path, f.change, None);
        }
        if !r.hidden.is_empty() {
            para(ui, format!("Además ha cambiado algo en lo que git ignora: {}. Eso no se puede deshacer desde aquí.", r.hidden.join(", ")), SMALL, k.wait);
        }
        ui.horizontal_wrapped(|ui| {
            if r.files.len() > FILES {
                let text = if l.all_files { "Ver menos".to_string() } else { format!("y {} más", r.files.len() - FILES) };
                if ui.link(RichText::new(text).size(SMALL).color(k.title)).clicked() {
                    *act = Some(Act::AllFiles);
                }
            }
            if !r.files.is_empty() && ui.link(RichText::new("Ver los cambios línea a línea").size(SMALL).color(k.title)).clicked() {
                *act = Some(Act::Changes);
            }
        });
        for (title, list) in [("Decisiones tomadas en tu nombre", &c.decisions), ("Lo que contestaste tú", &c.asked)] {
            if !list.is_empty() {
                head(ui, parts, title, k.title);
                for d in list {
                    para(ui, format!("– {d}"), SMALL, k.fg);
                }
            }
        }
        head(ui, parts, "Coste", k.title);
        para(ui, format!("{} a precio de API · {} · {}", dollars(m.spent), worked(m.worked_ms), if c.attempt == 1 { "1 intento".into() } else { format!("{} intentos", c.attempt) }), SMALL, k.fg);
    });
    ui.add_space(S1);
    if let Some(text) = &l.again {
        let mut t = text.clone();
        if ui.add(TextEdit::multiline(&mut t).desired_rows(2).desired_width(f32::INFINITY).hint_text("Qué hay que cambiar")).changed() {
            *act = Some(Act::AgainText(t.clone()));
        }
        ui.horizontal_wrapped(|ui| {
            if button_with(ui, look, &format!("Enviar · hasta {} más", dollars(m.budget())), !t.trim().is_empty(), Some(k.main)).on_hover_text(format!("Vuelve a trabajar con el mismo tope y {} intentos", missions::ATTEMPTS)).clicked() {
                *act = Some(Act::SendAgain(t));
            }
            if button(ui, look, "Volver", true).clicked() {
                *act = Some(Act::Back);
            }
        });
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if button_with(ui, look, "Aceptar", true, Some(k.main)).on_hover_text("Los cambios se quedan. Después ya no se podrán deshacer desde aquí").clicked() {
            *act = Some(Act::Accept);
        }
        if button(ui, look, "Pedir cambios", true).clicked() {
            *act = Some(Act::Again);
        }
        let can = r.no_undo.is_none() && !r.files.is_empty();
        let tip = r.no_undo.clone().unwrap_or_else(|| if r.files.is_empty() { "No hay nada que deshacer".into() } else { "Antes te enseña qué ficheros vuelven a como estaban".into() });
        if button_with(ui, look, "Deshacer…", can, Some(k.danger).filter(|_| look.skin.is_pixel())).on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
            *act = Some(Act::Undo);
        }
    });
}

/// `+ src/x.rs`, con el color de lo que le pasó.
fn file_line(ui: &mut egui::Ui, parts: Parts, k: &Ink, path: &str, change: Change, note: Option<&str>) {
    let (sign, color, what) = match change {
        Change::Created => ("+", k.good, "nuevo"),
        Change::Edited => ("~", k.wait, "cambiado"),
        Change::Deleted => ("-", k.bad, "borrado"),
    };
    let font = egui::FontId::monospace(SMALL);
    let mut job = egui::text::LayoutJob::default();
    job.append(&format!("{sign} "), 0.0, egui::TextFormat::simple(font.clone(), color));
    job.append(path, 0.0, egui::TextFormat::simple(font.clone(), rgb(parts.2.fg)));
    job.append(&format!("  {}", note.unwrap_or(what)), 0.0, egui::TextFormat::simple(font, k.weak));
    ui.add(Label::new(job).wrap());
}

/// «Deshacer», antes de tocar nada: qué vuelve a como estaba y qué se queda.
fn undo_ui(ui: &mut egui::Ui, parts: Parts, k: &Ink, l: &Live, u: &super::Undo, max_h: f32, act: &mut Option<Act>) {
    let look = parts.2;
    let back = |ui: &mut egui::Ui, act: &mut Option<Act>| {
        if button(ui, look, "Volver", !u.working).clicked() {
            *act = Some(Act::Back);
        }
    };
    ui.add_space(S1);
    let steps = match &u.steps {
        None => return para(ui, "Arusty mira cómo están ahora los ficheros…", SMALL, k.weak),
        Some(Err(e)) => {
            para(ui, e, TEXT, k.bad);
            ui.add_space(S1);
            return back(ui, act);
        }
        Some(Ok(s)) => s,
    };
    let n = steps.iter().filter(|s| s.on && s.keep.is_none()).count();
    scroll("mision-deshacer", max_h).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let free: Vec<(usize, &Step)> = steps.iter().enumerate().filter(|(_, s)| s.keep.is_none()).collect();
        if free.is_empty() {
            para(ui, "No queda nada que deshacer.", TEXT, k.fg);
        } else {
            head(ui, parts, "Vuelven a como estaban antes de empezar", k.title);
            para(ui, "Lo que tenías sin commit también vuelve tal como lo dejaste.", SMALL, k.weak);
        }
        for (i, s) in free {
            ui.horizontal(|ui| {
                let mut on = s.on;
                if ui.checkbox(&mut on, "").changed() {
                    *act = Some(Act::Mark(i, on));
                }
                let what = match (s.claude, s.change) {
                    (false, _) => "no consta que lo cambiara Claude",
                    (_, Change::Created) => "se borra: es nuevo",
                    (_, Change::Edited) => "vuelve a lo de antes",
                    (_, Change::Deleted) => "se recupera",
                };
                file_line(ui, parts, k, &s.path, s.change, Some(what));
            });
        }
        if steps.iter().any(|s| s.keep.is_some()) {
            head(ui, parts, "Se quedan como están", k.wait);
            for s in steps {
                if let Some(why) = s.keep {
                    file_line(ui, parts, k, &s.path, s.change, Some(why));
                }
            }
        }
        para(ui, format!("Antes se copia lo que hay ahora en {}. Los ficheros que git ignora no se tocan.", short(&crate::mission_run::store_dir(&l.m.id).join("deshecho"))), SMALL, k.weak);
    });
    ui.add_space(S1);
    ui.horizontal_wrapped(|ui| {
        // El botón sale donde estaba «Deshacer…»: un doble clic no puede confirmarlo.
        let ready = chat_state::card_keys_ready(u.shown, Instant::now());
        if !ready {
            ui.ctx().request_repaint_after(chat_state::CARD_KEYS_DELAY);
        }
        let label = match (u.working, n) {
            (true, _) => "Devolviendo…".to_string(),
            (_, 0) => "Marca qué devolver".into(),
            (_, 1) => "Devolver 1 fichero".into(),
            _ => format!("Devolver {n} ficheros"),
        };
        if button_with(ui, look, &label, ready && n > 0 && !u.working, Some(k.danger)).clicked_by(egui::PointerButton::Primary) {
            *act = Some(Act::ConfirmUndo);
        }
        back(ui, act);
    });
}

#[cfg(test)]
impl ChatPane {
    /// «Deshacer…» (`open`) o el botón que lo confirma.
    pub(super) fn mission_act_test(&mut self, open: bool) {
        self.mission_act(if open { Act::Undo } else { Act::ConfirmUndo }, &mut vec![]);
    }
}
