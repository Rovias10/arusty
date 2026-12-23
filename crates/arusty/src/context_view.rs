//! Ventana «Contexto» del chat: qué ocupa la sesión, qué cuesta releerlo en cada petición y qué se carga en todas las
//! sesiones de la carpeta. El reparto lo da Claude Code (`get_context_usage`, sin gastar tokens) y el uso de los últimos
//! 30 días sale de los transcripts (`inventory::month`, en un hilo). Aquí van los datos, con tests, y el dibujo; las
//! peticiones las hace `chat_context.rs`. La ventana solo informa: apagar o encender algo exige un clic del usuario.

use crate::config::{Rgb, Theme};
use crate::inventory::{AGENTS, BYTES_PER_TOKEN, Month, SKILLS, mcp_server};
use crate::inventory_view::ago;
use crate::module_view::{button, caption, row_button, title_ui};
use crate::savings::{approx, price, read_cost, rewrite_cost};
use crate::skins::{Look, Skin};
use crate::themes::Palette;
use crate::themes::scale::{LINE, RADIUS, S1, S2, S3, SMALL, TEXT};
use crate::viewer::rgb;
use egui::{Color32, Label, RichText, Sense, vec2};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Cuánto vale el último reparto de una carpeta para «Carga inicial» (`recent`).
const RECENT: Duration = Duration::from_secs(3600);
/// Lo que ocupa menos de esta parte del contexto se suma en «Otros».
const MIN_SHARE: f64 = 0.015;
/// Partes con color propio; las demás van a «Otros». Con «Otros», las que da `colors` sin repetir.
const MAX_PARTS: usize = 9;
/// Alto de la barra del reparto y lado del cuadrado de color de la leyenda.
const BAR_H: f32 = 16.0;
const SWATCH: f32 = 9.0;
/// Desde este ancho, la leyenda va en dos columnas.
const TWO_COLUMNS: f32 = 620.0;
/// Por debajo de este ancho, el botón de una fila va debajo de su texto.
const NARROW: f32 = 380.0;
/// Skills o agentes que se enseñan al desplegar su fila, de más a menos tokens.
const HEAVIEST: usize = 10;
/// Cada cuánto y cuántas veces se vuelve a preguntar mientras los servidores MCP se conectan.
const RETRY: Duration = Duration::from_secs(2);
const RETRIES: u8 = 8;

/// Un servidor MCP en el reparto.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Server {
    pub tools: usize,
    /// Tokens que ocupa en cada petición: sus instrucciones, las herramientas cargadas enteras y el nombre de las demás.
    pub tokens: u64,
    /// Tokens de los esquemas que quedan fuera del contexto hasta que Claude busca la herramienta.
    pub outside: u64,
    /// Alguna de sus herramientas va entera en el prompt.
    pub upfront: bool,
}

/// El reparto del contexto (`SDKControlGetContextUsageResponse`), en lo que usa Arusty.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub total: u64,
    pub max: u64,
    /// Tokens a los que Claude Code compacta solo; `None` si está desactivado.
    pub compact_at: Option<u64>,
    /// Rótulo y tokens, de más a menos.
    pub parts: Vec<(String, u64)>,
    /// Por nombre normalizado (`norm`).
    pub servers: BTreeMap<String, Server>,
    pub skills: Vec<(String, u64)>,
    pub skills_tokens: u64,
    pub agents: Vec<(String, u64)>,
    pub memory: Vec<(PathBuf, u64)>,
}

/// Nombre de un servidor MCP dentro del de sus herramientas (`mcp__<nombre>__…`): lo que no es letra, cifra, `_` ni `-`
/// pasa a `_`. En los conectores de claude.ai, además, no se repite.
pub fn norm(server: &str) -> String {
    let s: String = server.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '_' }).collect();
    if !server.starts_with("claude.ai ") {
        return s;
    }
    s.split('_').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("_")
}

/// Rótulo de una categoría del reparto por su `id`; `None` si es de una versión que no se conoce.
fn category(id: &str) -> Option<&'static str> {
    Some(match id {
        "system_prompt" => "Instrucciones de Claude Code",
        "system_tools" => "Herramientas de Claude Code",
        "mcp_tools" => "Herramientas de servidores MCP",
        "mcp_instructions" => "Instrucciones de servidores MCP",
        "custom_agents" => "Lista de agentes",
        "memory_files" => "CLAUDE.md y memoria",
        "skills" => "Lista de skills",
        "messages" => "Conversación",
        _ => return None,
    })
}

/// Reparte los `total` tokens de la conversación según `messageBreakdown`. Lo que el desglose no explica sale aparte y,
/// si suma más que `total` (son dos cuentas distintas), se reduce en proporción.
fn messages(total: u64, b: &Value) -> Vec<(String, u64)> {
    let n = |k: &str| b[k].as_u64().unwrap_or(0);
    let mcp: u64 = b["toolCallsByType"].as_array().into_iter().flatten().filter(|t| t["name"].as_str().is_some_and(|n| mcp_server(n).is_some())).filter_map(|t| t["resultTokens"].as_u64()).sum();
    let mcp = mcp.min(n("toolResultTokens"));
    let mut parts = vec![
        ("Salidas de órdenes y ficheros leídos", n("toolResultTokens") - mcp),
        ("Órdenes y ediciones que escribe Claude", n("toolCallTokens")),
        ("Resultados de servidores MCP", mcp),
        ("Tus mensajes", n("userMessageTokens")),
        ("Texto de Claude", n("assistantMessageTokens")),
        ("Adjuntos y avisos automáticos", n("attachmentTokens")),
    ];
    let sum: u64 = parts.iter().map(|p| p.1).sum();
    if sum > total {
        for p in &mut parts {
            p.1 = (p.1 as f64 * total as f64 / sum as f64) as u64;
        }
    } else {
        parts.push(("Conversación sin desglosar", total - sum));
    }
    parts.into_iter().map(|(l, t)| (l.to_string(), t)).collect()
}

/// Lee la respuesta de `get_context_usage`. `None` si no trae categorías.
pub fn parse(v: &Value) -> Option<Usage> {
    let list = |v: &Value, name: &str| -> Vec<(String, u64)> {
        let mut l: Vec<_> = v.as_array().into_iter().flatten().filter_map(|x| Some((x[name].as_str()?.to_string(), x["tokens"].as_u64()?))).collect();
        l.sort_by_key(|x| std::cmp::Reverse(x.1));
        l
    };
    let mut parts = vec![];
    for c in v["categories"].as_array()?.iter().filter(|c| c["kind"] == "used") {
        let (name, tokens) = (c["name"].as_str().unwrap_or("?"), c["tokens"].as_u64().unwrap_or(0));
        // Un Claude Code anterior no da `id`: su nombre en inglés es el mismo con espacios.
        let id = c["id"].as_str().map_or_else(|| name.to_lowercase().replace(' ', "_"), String::from);
        if id == "messages" {
            parts.extend(messages(tokens, &v["messageBreakdown"]));
        } else {
            parts.push((category(&id).unwrap_or(name).to_string(), tokens));
        }
    }
    parts.retain(|p| p.1 > 0);
    parts.sort_by_key(|p| std::cmp::Reverse(p.1));
    let mut servers: BTreeMap<String, Server> = BTreeMap::new();
    let mut names: HashMap<String, usize> = HashMap::new();
    for t in v["mcpTools"].as_array().into_iter().flatten() {
        let (Some(server), Some(tool), tokens) = (t["serverName"].as_str(), t["name"].as_str(), t["tokens"].as_u64().unwrap_or(0)) else { continue };
        let s = servers.entry(norm(server)).or_default();
        s.tools += 1;
        if t["isLoaded"] == false {
            // De una herramienta diferida, `tokens` mide su esquema, que no está en el contexto. Solo entra su nombre.
            s.outside += tokens;
            *names.entry(norm(server)).or_default() += tool.len() + 1;
        } else {
            s.tokens += tokens;
            s.upfront = true;
        }
    }
    for (server, bytes) in names {
        servers.entry(server).or_default().tokens += (bytes as f64 / BYTES_PER_TOKEN).round() as u64;
    }
    for i in v["mcpInstructions"].as_array().into_iter().flatten() {
        if let (Some(server), Some(tokens)) = (i["serverName"].as_str(), i["tokens"].as_u64()) {
            servers.entry(norm(server)).or_default().tokens += tokens;
        }
    }
    Some(Usage {
        total: v["totalTokens"].as_u64().unwrap_or(0),
        max: v["maxTokens"].as_u64().unwrap_or(0),
        compact_at: v["autoCompactThreshold"].as_u64().filter(|_| v["isAutoCompactEnabled"] == true),
        parts,
        servers,
        skills: list(&v["skills"]["skillFrontmatter"], "name"),
        skills_tokens: v["skills"]["tokens"].as_u64().unwrap_or(0),
        agents: list(&v["agents"], "agentType"),
        memory: list(&v["memoryFiles"], "path").into_iter().map(|(p, t)| (p.into(), t)).collect(),
    })
}

/// Las `MAX_PARTS` primeras partes con al menos `MIN_SHARE` del total y, detrás, la suma de las demás.
fn folded(parts: &[(String, u64)]) -> Vec<(String, u64)> {
    let total: u64 = parts.iter().map(|p| p.1).sum();
    let big = parts.iter().take(MAX_PARTS).take_while(|p| p.1 as f64 >= total as f64 * MIN_SHARE).count();
    let (big, small) = parts.split_at(big);
    let rest: u64 = small.iter().map(|p| p.1).sum();
    let names = small.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(", ");
    // Con una sola parte pequeña, su nombre dice más que «Otros».
    let rest = (rest > 0).then(|| (if small.len() == 1 { names } else { format!("Otros ({names})") }, rest));
    big.iter().cloned().chain(rest).collect()
}

/// El último reparto de cada carpeta, para «Carga inicial».
static LAST: Mutex<BTreeMap<PathBuf, (Instant, Arc<Usage>)>> = Mutex::new(BTreeMap::new());

/// El reparto de `cwd` si lo pidió un chat hace menos de `RECENT`.
pub fn recent(cwd: &Path) -> Option<Arc<Usage>> {
    LAST.lock().ok()?.get(cwd).filter(|(at, _)| at.elapsed() < RECENT).map(|(_, u)| u.clone())
}

/// Un servidor de `mcp_status`.
#[derive(Clone, Debug, PartialEq)]
struct Status {
    name: String,
    /// Vacío: no lo dice Claude Code.
    status: String,
}

impl Status {
    /// Ni conectado, ni conectándose, ni apagado por el usuario: sin sesión iniciada o con un error.
    fn idle(&self) -> bool {
        !matches!(self.status.as_str(), "" | "connected" | "pending" | "disabled")
    }
}

/// Sesión base de la carpeta y la cuenta del chat, para el interruptor de las sesiones nuevas.
#[derive(Clone, Copy, Debug)]
pub struct BaseNew<'a> {
    pub title: &'a str,
    /// Su caché sigue viva.
    pub live: bool,
    /// Las sesiones nuevas parten de ella (ajuste `bases_auto`).
    pub auto: bool,
}

/// Lo que la ventana enseña y no sale de Claude Code.
pub struct Extra<'a> {
    pub model: &'a str,
    /// La caché de la sesión sigue viva.
    pub warm: bool,
    pub can_relay: bool,
    pub relay_tip: String,
    pub base: Option<BaseNew<'a>>,
}

/// Clic del usuario en la ventana.
#[derive(Clone, Debug, PartialEq)]
pub enum Click {
    Close,
    Relay,
    Compact,
    /// Encender (`true`) o apagar un servidor MCP en este proyecto.
    Toggle(String, bool),
    /// Abrir las sesiones nuevas desde la base.
    BaseAuto(bool),
}

/// Estado de la ventana.
pub struct ContextWindow {
    usage: Option<Result<Arc<Usage>, String>>,
    servers: Option<Vec<Status>>,
    /// Lo último que ocupó cada servidor: al apagarlo sale del reparto y su fila lo sigue diciendo.
    seen: HashMap<String, Server>,
    month: Option<Month>,
    month_rx: mpsc::Receiver<Month>,
    /// Servidor cuyo cambio espera respuesta.
    pub waiting: Option<String>,
    pub error: Option<String>,
    /// Próxima vez que se pregunta por los servidores que se están conectando, y cuántas quedan.
    retry: Option<Instant>,
    left: u8,
    /// Había un turno en marcha en el último frame: al acabar, se vuelve a preguntar.
    busy: bool,
}

impl ContextWindow {
    /// Lanza la lectura de los transcripts de `cwd`. `wake` pide un frame al acabar.
    pub fn new(cwd: PathBuf, wake: impl Fn() + Send + 'static) -> ContextWindow {
        let (tx, month_rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("arusty-contexto".into()).spawn(move || {
            if tx.send(crate::inventory::month(&crate::sessions::Roots::default_for_home().claude, &cwd)).is_ok() {
                wake();
            }
        });
        ContextWindow { usage: None, servers: None, seen: HashMap::new(), month: None, month_rx, waiting: None, error: None, retry: None, left: RETRIES, busy: false }
    }

    /// Respuesta de `get_context_usage` de un chat en `cwd`.
    pub fn set_usage(&mut self, cwd: &Path, result: Result<Value, String>) {
        let usage = result.and_then(|v| parse(&v).map(Arc::new).ok_or_else(|| "Claude Code no ha dado el reparto del contexto".to_string()));
        if let Ok(u) = &usage {
            self.seen.extend(u.servers.iter().filter(|(_, s)| s.tokens > 0).map(|(k, s)| (k.clone(), s.clone())));
            if let Ok(mut last) = LAST.lock() {
                last.insert(cwd.to_path_buf(), (Instant::now(), u.clone()));
            }
        }
        self.usage = Some(usage);
    }

    /// Respuesta de `mcp_status`. Mientras alguno se conecta (o el proceso acaba de arrancar y la lista está vacía), se
    /// vuelve a preguntar cada `RETRY`, como mucho `RETRIES` veces.
    pub fn set_servers(&mut self, result: Result<Value, String>) {
        self.waiting = None;
        match result {
            Ok(v) => {
                let text = |x: &Value, k: &str| x[k].as_str().unwrap_or_default().to_string();
                let list: Vec<Status> = v["mcpServers"].as_array().into_iter().flatten().map(|x| Status { name: text(x, "name"), status: text(x, "status") }).collect();
                let settling = list.is_empty() || list.iter().any(|s| s.status == "pending");
                self.retry = (settling && self.left > 0).then(|| Instant::now() + RETRY);
                self.servers = Some(list);
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Respuesta de `mcp_toggle`, con su error si lo hubo. Un servidor recién encendido tarda en conectarse.
    pub fn toggled(&mut self, error: Option<String>) {
        (self.error, self.left) = (error, RETRIES);
    }

    /// Toca volver a preguntar a Claude Code: acabó un turno o pasó `RETRY`.
    pub fn due(&mut self, busy: bool, ctx: &egui::Context) -> bool {
        let ended = std::mem::replace(&mut self.busy, busy) && !busy;
        let Some(at) = self.retry else { return ended };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return ended;
        }
        self.retry = None;
        self.left -= 1;
        true
    }

    /// Pinta la ventana en el ancho de `ui`, dentro de una tarjeta del chat. `max_h`: alto antes de desplazarse.
    pub fn ui(&mut self, ui: &mut egui::Ui, (theme, pal, look): (&Theme, &Palette, &Look), max_h: f32, x: &Extra) -> Option<Click> {
        if let Ok(m) = self.month_rx.try_recv() {
            self.month = Some(m);
        }
        let mut click = None;
        let border = match look.skin {
            Skin::Retro => rgb(look.accent),
            Skin::Pixel | Skin::PixelNew | Skin::Cosmic => crate::conversation_view::pix::USER_BORDER,
            _ => pal.border,
        };
        crate::chat_view::card(ui, (theme, pal, look), border, |ui| {
            ui.set_width(ui.available_width());
            ui.visuals_mut().override_text_color = Some(rgb(look.fg));
            let title = match &self.usage {
                Some(Ok(u)) => format!("Contexto · {} de {}", short(u.total), short(u.max)),
                _ => "Contexto".to_string(),
            };
            // Primero la ✕, a la derecha: con el panel estrecho se recorta el título y no ella.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                if crate::chat_view::close_button(ui, pal).on_hover_text("Cerrar (Esc)").clicked() {
                    click = Some(Click::Close);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::TOP), |ui| {
                    let color = if look.skin == Skin::Retro { rgb(look.accent) } else { rgb(look.fg) };
                    // La letra de «Píxel» va en mayúsculas en los títulos, como sus pastillas.
                    title_ui(ui, look, &if look.skin.is_pixel() { title.to_uppercase() } else { title }, color);
                });
            });
            ui.add_space(S1);
            // Con el fondo de la tarjeta: egui funde con él el borde del contenido que se puede desplazar.
            let bg = if look.skin.is_pixel() { crate::conversation_view::pix::CLAUDE_BG } else { rgb(look.bg) };
            egui::Frame::NONE.fill(bg).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("contexto").max_height(max_h).min_scrolled_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                    // Hueco para la barra de desplazamiento, que egui pinta encima del contenido.
                    ui.set_width(ui.available_width() - S2);
                    click = click.take().or(self.body(ui, (theme, look), x));
                });
            });
        });
        click
    }

    fn body(&self, ui: &mut egui::Ui, (theme, look): (&Theme, &Look), x: &Extra) -> Option<Click> {
        let mut click = None;
        let usage = match &self.usage {
            None => return note(ui, look, "Preguntando a Claude Code (no gasta tokens)…"),
            Some(Err(e)) => return note(ui, look, &format!("Claude Code no ha contestado: {e}")),
            Some(Ok(u)) => u,
        };
        let parts = folded(&usage.parts);
        let colors = colors(theme, look);
        bar(ui, look, &parts, &colors);
        ui.add_space(S1);
        legend(ui, look, &parts, &colors);
        ui.add_space(S2);
        note(ui, look, &cost_line(usage, x));
        ui.add_space(S1);
        ui.horizontal_wrapped(|ui| {
            if button(ui, look, "Relevo", x.can_relay).on_hover_text(&x.relay_tip).clicked() && x.can_relay {
                click = Some(Click::Relay);
            }
            if button(ui, look, "Compactar", true).on_hover_text("Compactar con instrucciones (/compact)").clicked() {
                click = Some(Click::Compact);
            }
        });

        section(ui, look, "Se carga en cada sesión");
        if let Some(e) = &self.error {
            ui.add(Label::new(RichText::new(e).size(SMALL).color(rgb(look.error))).wrap());
        }
        let now = chrono::Utc::now().timestamp_millis();
        let (rows, idle) = self.rows(usage);
        if self.servers.is_none() {
            note(ui, look, "Preguntando por los servidores MCP…");
        } else if rows.is_empty() && idle.is_empty() {
            note(ui, look, "Sin servidores MCP en esta carpeta.");
        }
        let server_row = |ui: &mut egui::Ui, s: &Status| {
            let key = norm(&s.name);
            let data = self.seen.get(&key).cloned().unwrap_or_default();
            let on = s.status != "disabled";
            let text = server_text(&s.status, data.tokens, self.month.as_ref(), &format!("mcp:{key}"), now);
            let label = if self.waiting.as_ref() == Some(&s.name) { "Un momento…" } else if on { "Apagar aquí" } else { "Encender" };
            let clicked = row(ui, look, &s.name, &text, &server_tip(&data, usage.total, x), (!s.status.is_empty()).then_some((label, self.waiting.is_none())));
            clicked.then(|| Click::Toggle(s.name.clone(), !on))
        };
        for s in &rows {
            click = click.take().or(server_row(ui, s));
        }
        if !idle.is_empty() {
            let title = format!("{} sin sesión iniciada o con error", plural(idle.len(), "servidor", "servidores"));
            fold(ui, look, "contexto-parados", &title, |ui| {
                for s in &idle {
                    click = click.take().or(server_row(ui, s));
                }
            });
        }
        let agents_tokens = usage.agents.iter().map(|a| a.1).sum();
        for (name, names, list, tokens, key, prefix) in [
            ("Lista de skills", ("skill", "skills"), &usage.skills, usage.skills_tokens, SKILLS, "skill:"),
            ("Lista de agentes propios", ("agente", "agentes"), &usage.agents, agents_tokens, AGENTS, "agent:"),
        ] {
            if list.is_empty() {
                continue;
            }
            row(ui, look, name, &list_text(list, names, tokens, self.month.as_ref(), key, prefix), "", None);
            let heaviest = if list.len() > HEAVIEST { format!("Ver {} {} que más ocupan", if prefix == "skill:" { "las" } else { "los" }, HEAVIEST) } else { "Ver la lista".into() };
            fold(ui, look, key, &heaviest, |ui| {
                for (n, t) in list.iter().take(HEAVIEST) {
                    let used = self.month.as_ref().map(|m| used_in(m, prefix, n).map_or("sin uso en 30 días".into(), |(c, at)| format!("{}, {}", plural(c, "conversación", "conversaciones"), ago(now - at))));
                    note(ui, look, &format!("{n} · {} tokens · {}", short(*t), used.unwrap_or_else(|| "calculando…".into())));
                }
            });
        }
        note(ui, look, "Datos de esta carpeta en los últimos 30 días, a precio de la API. Claude Code guarda para este proyecto lo que apagues o enciendas.");

        section(ui, look, "Sesiones nuevas");
        match &x.base {
            None => {
                note(ui, look, "Esta carpeta no tiene sesión base con esta cuenta. Para elegirla: clic derecho en una sesión de la barra lateral y «Usar o quitar como sesión base».");
            }
            Some(b) => {
                let state = match (b.auto, b.live) {
                    (true, true) => "Encendido: una sesión nueva empieza como copia de la base, si usa el mismo modelo.",
                    (true, false) => "Encendido, pero la caché de la base ha caducado: las sesiones nuevas empiezan vacías.",
                    (false, true) => "Apagado. Su caché sigue viva: una copia la leería en vez de escribirla.",
                    (false, false) => "Apagado. Su caché ha caducado.",
                };
                let text = format!("Base: «{}». {state}", b.title);
                if row(ui, look, "Abrir cada sesión nueva desde la sesión base", &text, "Para esta carpeta y esta cuenta", Some((if b.auto { "Apagar" } else { "Encender" }, true))) {
                    click = Some(Click::BaseAuto(!b.auto));
                }
            }
        }
        click
    }

    /// Los servidores con su fila (de más a menos tokens) y, aparte, los que no están conectados ni apagados.
    fn rows(&self, usage: &Usage) -> (Vec<Status>, Vec<Status>) {
        let mut all = self.servers.clone().unwrap_or_default();
        // Uno que ocupa contexto y `mcp_status` no nombra: sale con el nombre normalizado y sin botón, porque
        // `mcp_toggle` pide el real.
        if self.servers.is_some() {
            let missing: Vec<_> = usage.servers.keys().filter(|k| !all.iter().any(|s| norm(&s.name) == **k)).cloned().collect();
            all.extend(missing.into_iter().map(|name| Status { name, status: String::new() }));
        }
        let (idle, mut rows): (Vec<_>, Vec<_>) = all.into_iter().partition(Status::idle);
        rows.sort_by_key(|s| std::cmp::Reverse(self.seen.get(&norm(&s.name)).map_or(0, |d| d.tokens)));
        (rows, idle)
    }
}

/// «812», «2,1k», «41k», «1M».
fn short(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..10_000 => format!("{:.1}k", n as f64 / 1000.0).replace('.', ","),
        10_000..1_000_000 => format!("{}k", (n as f64 / 1000.0).round()),
        _ => format!("{:.1}M", n as f64 / 1e6).replace('.', ",").replace(",0M", "M"),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Lo que cuesta el contexto en la petición siguiente. Sin precio del modelo, solo lo que ocupa.
fn cost_line(u: &Usage, x: &Extra) -> String {
    let mut text = match price(x.model) {
        None => String::new(),
        Some(p) if x.warm => format!("Cada petición relee el contexto entero: {} con la caché viva. Un mensaje tuyo suele hacer varias.", approx(read_cost(u.total, p))),
        Some(p) => format!(
            "La caché ha caducado: tu próximo mensaje reescribe el contexto, {}. Después, cada petición lo relee: {}.",
            approx(rewrite_cost(u.total, Duration::from_secs(3600), p)),
            approx(read_cost(u.total, p))
        ),
    };
    if let Some(at) = u.compact_at {
        text += &format!(" Claude Code compacta solo al llegar a {}.", short(at));
    }
    text.trim().to_string()
}

/// Uso de `prefix` + `name` en el mes. Una skill de un plugin (`plugin:skill`) también se llama sin el plugin.
fn used_in(m: &Month, prefix: &str, name: &str) -> Option<(usize, i64)> {
    let of = |n: &str| m.used.get(&format!("{prefix}{n}")).copied();
    of(name).or_else(|| of(name.rsplit(':').next()?))
}

/// Coste al mes: «≈9,10 $ al mes», o «menos de 0,01 $ al mes».
fn monthly(usd: f64) -> String {
    format!("{} al mes", approx(usd))
}

/// Los datos de la fila de un servidor. Solo dice lo medido: nunca recomienda apagarlo.
fn server_text(status: &str, tokens: u64, month: Option<&Month>, key: &str, now: i64) -> String {
    let mut out = vec![];
    match status {
        "disabled" => out.push("Apagado en este proyecto".to_string()),
        "pending" => out.push("Conectándose".into()),
        "needs-auth" => out.push("Sin sesión iniciada".into()),
        "failed" => out.push("Con error".into()),
        _ => {}
    }
    if tokens > 0 {
        let verb = if status == "disabled" { "ocupaba " } else { "" };
        out.push(format!("{verb}≈{} tokens en cada petición", short(tokens)));
    }
    let Some(m) = month else {
        out.push("calculando su uso…".into());
        return out.join(" · ");
    };
    let used = m.used.get(key);
    out.push(match (m.loaded.get(key).map(|l| l.0), used.map_or(0, |u| u.0)) {
        (None, _) => "sin conversaciones que lo cargaran".into(),
        (Some(1), 0) => "sin uso en la única conversación que lo cargó".into(),
        (Some(1), _) => "usado en la única conversación que lo cargó".into(),
        (Some(l), u) => format!("usado en {u} de las {l} conversaciones que lo cargaron"),
    });
    if let Some((_, at)) = used {
        out.push(format!("última vez {}", ago(now - at)));
    }
    if let Some(usd) = m.cost(key, tokens).filter(|_| tokens > 0) {
        out.push(monthly(usd));
    }
    out.join(" · ")
}

/// Los datos de la fila de skills o de agentes.
fn list_text(list: &[(String, u64)], (one, many): (&str, &str), tokens: u64, month: Option<&Month>, key: &str, prefix: &str) -> String {
    let head = format!("{} tokens en cada petición", short(tokens));
    let Some(m) = month else { return format!("{head} · calculando su uso…") };
    let used = list.iter().filter(|(n, _)| used_in(m, prefix, n).is_some()).count();
    let cost = m.cost(key, tokens).map(|usd| format!(" · {}", monthly(usd))).unwrap_or_default();
    format!("{head} · {used} de {} con uso en 30 días{cost}", plural(list.len(), one, many))
}

/// Aviso al pasar el ratón por un servidor: lo que queda fuera del contexto y lo que puede costar cambiarlo ahora.
fn server_tip(s: &Server, context: u64, x: &Extra) -> String {
    let mut lines = vec![];
    if s.tools > 0 {
        lines.push(plural(s.tools, "herramienta", "herramientas"));
    }
    if s.outside > 0 {
        lines.push(format!("Sus esquemas ({} tokens) no ocupan el contexto hasta que Claude busca la herramienta. Los tokens de la fila son sus nombres y sus instrucciones.", short(s.outside)));
    }
    if s.upfront {
        let usd = price(x.model).map(|p| format!(": {}", approx(rewrite_cost(context, Duration::from_secs(3600), p)))).unwrap_or_default();
        lines.push(format!("Va entero en el prompt: cambiarlo a mitad de sesión puede reescribir la caché{usd}."));
    }
    lines.join("\n")
}

/// Un texto secundario que se parte. Devuelve `None` para poder acabar `body` con él.
fn note(ui: &mut egui::Ui, look: &Look, text: &str) -> Option<Click> {
    if !text.is_empty() {
        ui.add(Label::new(RichText::new(text).size(SMALL).color(rgb(look.weak))).wrap());
    }
    None
}

/// Raya y título de una sección.
fn section(ui: &mut egui::Ui, look: &Look, title: &str) {
    ui.add_space(S1);
    if look.skin == Skin::PixelNew {
        crate::conversation_view::pixel_rule(ui);
    } else {
        ui.separator();
    }
    if look.skin.is_pixel() {
        title_ui(ui, look, &title.to_uppercase(), rgb(look.fg));
    } else {
        ui.label(RichText::new(caption(look, title)).size(TEXT).strong().color(rgb(if look.skin == Skin::Retro { look.accent } else { look.fg })));
    }
    ui.add_space(S1);
}

/// Un detalle plegado: su título, que se parte (el de `CollapsingHeader` ensancha el panel), y `add` al desplegarlo.
fn fold(ui: &mut egui::Ui, look: &Look, id: &str, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    let id = ui.scope_id().with(id);
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let r = ui.horizontal_top(|ui| {
        let arrow = if look.skin == Skin::PixelNew {
            crate::conversation_view::pixel_chevron(ui, open, SMALL, rgb(look.weak))
        } else {
            let (rect, arrow) = ui.allocate_exact_size(vec2(SWATCH, SMALL * 1.3), Sense::click());
            let (c, h) = (rect.center(), SWATCH / 3.0);
            let tips = if open { [vec2(-h, -h), vec2(h, -h), vec2(0.0, h)] } else { [vec2(-h, -h), vec2(h, 0.0), vec2(-h, h)] };
            ui.painter().add(egui::Shape::convex_polygon(tips.map(|t| c + t).to_vec(), rgb(look.weak), egui::Stroke::NONE));
            arrow
        };
        arrow.union(ui.add(Label::new(RichText::new(caption(look, title)).size(SMALL).color(rgb(look.weak))).selectable(false).sense(Sense::click()).wrap()))
    });
    if r.inner.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
    }
    if open {
        ui.indent(id, add);
    }
    ui.add_space(S1);
}

/// Una fila: nombre y datos, que se parten, y un botón a la derecha o, en menos de `NARROW`, debajo. `true` si se pulsa.
fn row(ui: &mut egui::Ui, look: &Look, name: &str, text: &str, tip: &str, action: Option<(&str, bool)>) -> bool {
    let press = |ui: &mut egui::Ui| action.is_some_and(|(label, enabled)| ui.push_id(name, |ui| row_button(ui, look, label, enabled, None)).inner.clicked() && enabled);
    let texts = |ui: &mut egui::Ui| {
        ui.spacing_mut().item_spacing.y = LINE;
        let r = ui.add(Label::new(RichText::new(name).size(TEXT).color(rgb(look.fg))).wrap());
        let r = r.union(ui.add(Label::new(RichText::new(text).size(SMALL).color(rgb(look.weak))).wrap()));
        if !tip.is_empty() {
            r.on_hover_text(tip);
        }
    };
    let clicked = if ui.available_width() < NARROW {
        ui.scope(texts);
        press(ui)
    } else {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
            let clicked = press(ui);
            if action.is_some() {
                ui.add_space(S1);
            }
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), texts);
            clicked
        })
        .inner
    };
    ui.add_space(S1);
    clicked
}

/// Colores de las partes, en orden. Del tema en «Clásico» y «Terminal» (la segunda vuelta, a media distancia del fondo,
/// porque en muchos temas los colores brillantes son iguales a los normales); en «Retro», ámbar y verde cada vez más oscuros;
/// en «Píxel», los de su boceto.
fn colors(theme: &Theme, look: &Look) -> Vec<Color32> {
    match look.skin {
        Skin::Clasico | Skin::Terminal => {
            let hues = [3, 4, 6, 2, 5, 1].map(|i| theme.ansi[i]);
            let half = |c: Rgb| std::array::from_fn(|k| c[k].midpoint(theme.background[k]));
            hues.into_iter().chain(hues.map(half)).map(rgb).collect()
        }
        Skin::Retro => [1.0, 0.75, 0.55, 0.4, 0.28].iter().flat_map(|k| [look.accent, look.fg].map(|c| rgb(c.map(|v| (v as f32 * k) as u8)))).collect(),
        Skin::Pixel | Skin::PixelNew | Skin::Cosmic => {
            const PIXEL: [Rgb; 10] = [
                [0xe8, 0x83, 0x4a], [0xa5, 0x94, 0xff], [0x7f, 0xe7, 0xff], [0x2f, 0xbf, 0x6a], [0xff, 0xd3, 0x4a],
                [0xd9, 0x45, 0x5a], [0x4a, 0x7f, 0xe8], [0xff, 0x9f, 0xd0], [0x9a, 0xa0, 0xc8], [0x6d, 0x5a, 0x3a],
            ];
            PIXEL.map(rgb).to_vec()
        }
    }
}

/// La barra apilada. Al pasar el ratón por un trozo, su nombre y sus tokens.
fn bar(ui: &mut egui::Ui, look: &Look, parts: &[(String, u64)], colors: &[Color32]) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), BAR_H), Sense::hover());
    let total = parts.iter().map(|p| p.1).sum::<u64>().max(1) as f32;
    let round = if matches!(look.skin, Skin::Retro | Skin::Pixel | Skin::PixelNew | Skin::Cosmic) { 0.0 } else { RADIUS / 2.0 };
    let inner = if look.skin.is_pixel() {
        crate::skins::paint_pixel_box(ui.painter(), rect, rgb(look.bg), crate::conversation_view::pix::tool_border(), false);
        rect.shrink(crate::skins::PIXEL_BORDER)
    } else {
        rect
    };
    let mut x = inner.left();
    let mut over = None;
    for (k, (label, tokens)) in parts.iter().enumerate() {
        let w = inner.width() * *tokens as f32 / total;
        let r = egui::Rect::from_min_max(egui::pos2(x, inner.top()), egui::pos2(x + w, inner.bottom()));
        ui.painter().rect_filled(r.with_max_x((r.right() - LINE).max(r.left() + LINE)), round, colors[k % colors.len()]);
        if resp.hover_pos().is_some_and(|p| r.x_range().contains(p.x)) {
            over = Some(format!("{label}: {} tokens", short(*tokens)));
        }
        x += w;
    }
    if let Some(t) = over {
        resp.on_hover_text(t);
    }
}

/// La leyenda: color, nombre, tokens y tanto por ciento, en una columna o, con sitio, en dos.
fn legend(ui: &mut egui::Ui, look: &Look, parts: &[(String, u64)], colors: &[Color32]) {
    let total = parts.iter().map(|p| p.1).sum::<u64>().max(1);
    let line = |ui: &mut egui::Ui, k: usize| {
        let (label, tokens) = &parts[k];
        ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
            let small = |t: String, c: Rgb| Label::new(RichText::new(t).monospace().size(SMALL).color(rgb(c)));
            // Ancho fijo para que las cifras queden en columna: la letra es monoespaciada.
            ui.add(small(format!("{:>4}", format!("{}%", (tokens * 100 + total / 2) / total)), look.weak));
            ui.add(small(format!("{:>5}", short(*tokens)), look.fg));
            ui.with_layout(egui::Layout::left_to_right(egui::Align::TOP), |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(SWATCH, SMALL * 1.3), Sense::hover());
                ui.painter().rect_filled(egui::Rect::from_center_size(r.center(), vec2(SWATCH, SWATCH)), if look.radius > 0.0 { RADIUS / 2.0 } else { 0.0 }, colors[k % colors.len()]);
                ui.add(Label::new(RichText::new(label).size(SMALL).color(rgb(look.fg))).truncate()).on_hover_text(label);
            });
        });
    };
    if ui.available_width() < TWO_COLUMNS {
        (0..parts.len()).for_each(|k| line(ui, k));
        return;
    }
    let half = parts.len().div_ceil(2);
    ui.spacing_mut().item_spacing.x = S3;
    ui.columns(2, |cols| {
        for k in 0..parts.len() {
            line(&mut cols[k / half], k);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn response() -> Value {
        json!({
            "categories": [
                {"id": "system_prompt", "name": "System prompt", "tokens": 3000, "kind": "used"},
                {"id": "mcp_tools", "name": "MCP tools", "tokens": 500, "kind": "used"},
                {"id": "mcp_tools_deferred", "name": "MCP tools (deferred)", "tokens": 9000, "kind": "deferred"},
                {"name": "Memory files", "tokens": 40000, "kind": "used"},
                {"id": "futura", "name": "Something new", "tokens": 10, "kind": "used"},
                {"id": "messages", "name": "Messages", "tokens": 100000, "kind": "used"},
                {"id": "free_space", "name": "Free space", "tokens": 800000, "kind": "free"}
            ],
            "totalTokens": 143510, "maxTokens": 1000000, "autoCompactThreshold": 967000, "isAutoCompactEnabled": true,
            "mcpTools": [
                {"name": "mcp__db__uno", "serverName": "db", "tokens": 300, "isLoaded": false},
                {"name": "mcp__db__dos", "serverName": "db", "tokens": 400, "isLoaded": false},
                {"name": "mcp__web__abrir", "serverName": "web", "tokens": 500, "isLoaded": true}
            ],
            "mcpInstructions": [{"serverName": "claude.ai Gmail", "tokens": 70}, {"serverName": "db", "tokens": 100}],
            "messageBreakdown": {
                "toolCallTokens": 20000, "toolResultTokens": 50000, "attachmentTokens": 1000, "assistantMessageTokens": 5000, "userMessageTokens": 4000,
                "toolCallsByType": [{"name": "Bash", "callTokens": 1, "resultTokens": 43000}, {"name": "mcp__db__uno", "callTokens": 1, "resultTokens": 7000}]
            }
        })
    }

    #[test]
    fn reparto_de_mas_a_menos_y_sin_lo_que_queda_fuera() {
        let u = parse(&response()).unwrap();
        let parts: Vec<_> = u.parts.iter().map(|(l, t)| (l.as_str(), *t)).collect();
        assert_eq!(parts, [
            ("Salidas de órdenes y ficheros leídos", 43000),
            ("CLAUDE.md y memoria", 40000),
            ("Órdenes y ediciones que escribe Claude", 20000),
            ("Conversación sin desglosar", 20000),
            ("Resultados de servidores MCP", 7000),
            ("Texto de Claude", 5000),
            ("Tus mensajes", 4000),
            ("Instrucciones de Claude Code", 3000),
            ("Adjuntos y avisos automáticos", 1000),
            ("Herramientas de servidores MCP", 500),
            ("Something new", 10),
        ]);
        assert_eq!(parts.iter().map(|p| p.1).sum::<u64>(), 143_510, "suma lo que ocupa la sesión");
        let f = folded(&u.parts);
        assert_eq!(f.last().unwrap(), &("Otros (Adjuntos y avisos automáticos, Herramientas de servidores MCP, Something new)".to_string(), 1510));
        assert!(parse(&json!({})).is_none());
    }

    #[test]
    fn un_desglose_que_suma_de_mas_se_reduce_en_proporcion() {
        let p = messages(100, &json!({"toolResultTokens": 150, "userMessageTokens": 50}));
        assert_eq!((p[0].1, p[3].1), (75, 25));
    }

    #[test]
    fn un_servidor_diferido_solo_cuenta_nombres_e_instrucciones() {
        let u = parse(&response()).unwrap();
        // Dos nombres de 12 bytes más su salto de línea: 26 / 2,2 = 12 tokens, y 100 de instrucciones.
        assert_eq!(u.servers["db"], Server { tools: 2, tokens: 112, outside: 700, upfront: false });
        assert_eq!(u.servers["web"], Server { tools: 1, tokens: 500, outside: 0, upfront: true });
        assert_eq!(u.servers["claude_ai_Gmail"].tokens, 70);
        assert_eq!(norm("plugin:playwright:playwright"), "plugin_playwright_playwright");
        assert_eq!(norm("claude.ai Correo (Admin)"), "claude_ai_Correo_Admin");
    }

    #[test]
    fn la_fila_de_un_servidor_da_datos_y_no_recomienda() {
        let day = 86_400_000;
        let m = Month { used: HashMap::from([("mcp:db".into(), (3, 0))]), loaded: HashMap::from([("mcp:db".into(), (41, 0.005)), ("mcp:web".into(), (1, 1e-9))]) };
        assert_eq!(server_text("connected", 2100, Some(&m), "mcp:db", 2 * day), "≈2,1k tokens en cada petición · usado en 3 de las 41 conversaciones que lo cargaron · última vez hace 2 d · ≈10,50 $ al mes");
        assert_eq!(server_text("connected", 500, Some(&m), "mcp:web", 0), "≈500 tokens en cada petición · sin uso en la única conversación que lo cargó · menos de 0,01 $ al mes");
        assert_eq!(server_text("disabled", 0, Some(&m), "mcp:otro", 0), "Apagado en este proyecto · sin conversaciones que lo cargaran");
        assert_eq!(server_text("connected", 500, None, "mcp:db", 0), "≈500 tokens en cada petición · calculando su uso…");
    }

    #[test]
    fn skills_con_uso_con_y_sin_el_nombre_del_plugin() {
        let m = Month { used: HashMap::from([("skill:jev".into(), (2, 0)), ("skill:revisar".into(), (1, 0))]), loaded: HashMap::from([(SKILLS.into(), (5, 0.001))]) };
        let list = [("jev".to_string(), 90), ("plugin:revisar".into(), 80), ("otra".into(), 10)];
        assert_eq!(list_text(&list, ("skill", "skills"), 8900, Some(&m), SKILLS, "skill:"), "8,9k tokens en cada petición · 2 de 3 skills con uso en 30 días · ≈8,90 $ al mes");
    }

    /// Pinta la ventana y hace clic cada pocos puntos en la columna `x`: devuelve lo que pide cada clic, sin repetir.
    fn clicks(w: &mut ContextWindow, x: f32, extra: &Extra) -> Vec<Click> {
        let (theme, ctx) = (Theme::default(), egui::Context::default());
        let pal = crate::themes::palette(&theme);
        let look = crate::skins::look(Skin::Clasico, &theme, &pal);
        let mut found: Vec<Click> = vec![];
        let mut frame = |events| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(700.0, 900.0))), events, ..Default::default() };
            let mut click = None;
            ctx.run_ui(input, |ui| click = w.ui(ui, (&theme, &pal, &look), 800.0, extra)).textures_delta.clear();
            click
        };
        for y in (0..800).step_by(6) {
            let pos = egui::pos2(x, y as f32);
            let press = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            for events in [vec![egui::Event::PointerMoved(pos)], vec![press(true)], vec![press(false)]] {
                if let Some(c) = frame(events).filter(|c| !found.contains(c)) {
                    found.push(c);
                }
            }
        }
        found
    }

    #[test]
    fn nada_cambia_sin_un_clic_en_su_boton() {
        let mut w = ContextWindow::new("/no-existe".into(), || {});
        w.set_usage(Path::new("/prueba/clics"), Ok(response()));
        w.set_servers(Ok(json!({"mcpServers": [{"name": "db", "status": "connected"}, {"name": "web", "status": "disabled"}]})));
        let base = BaseNew { title: "Base", live: true, auto: false };
        let extra = Extra { model: "claude-opus-5-6", warm: true, can_relay: true, relay_tip: String::new(), base: Some(base) };
        // `web` ocupa más tokens: sale primero. `claude_ai_Gmail` no está en `mcp_status`: sin su nombre real no hay botón.
        let want = [Click::Toggle("web".into(), true), Click::Toggle("db".into(), false), Click::BaseAuto(true)];
        let right = clicks(&mut w, 660.0, &extra);
        assert_eq!(right.iter().filter(|c| **c != Click::Close).collect::<Vec<_>>(), want.iter().collect::<Vec<_>>());
        assert_eq!(clicks(&mut w, 400.0, &extra), [], "en medio de una fila no hay botón");
        // Con un cambio en marcha, los botones de los servidores no responden.
        w.waiting = Some("db".into());
        assert!(!clicks(&mut w, 660.0, &extra).iter().any(|c| matches!(c, Click::Toggle(..))));
    }

    #[test]
    fn se_vuelve_a_preguntar_mientras_un_servidor_se_conecta() {
        let mut w = ContextWindow::new("/no-existe".into(), || {});
        w.set_servers(Ok(json!({"mcpServers": [{"name": "a", "status": "pending"}]})));
        assert!(w.retry.is_some());
        w.left = 0;
        w.set_servers(Ok(json!({"mcpServers": [{"name": "a", "status": "pending"}]})));
        assert!(w.retry.is_none(), "con un límite");
        w.left = RETRIES;
        w.set_servers(Ok(json!({"mcpServers": [{"name": "a", "status": "connected"}, {"name": "b", "status": "needs-auth"}]})));
        assert!(w.retry.is_none());
        let (rows, idle) = w.rows(&Usage::default());
        assert_eq!((rows.len(), idle.len()), (1, 1));
        let ctx = egui::Context::default();
        assert!(!w.due(true, &ctx) && w.due(false, &ctx) && !w.due(false, &ctx), "una vez al acabar el turno");
    }

    #[test]
    fn el_ultimo_reparto_de_una_carpeta() {
        let mut w = ContextWindow::new("/no-existe".into(), || {});
        let cwd = Path::new("/prueba/reparto");
        w.set_usage(cwd, Err("cerrado".into()));
        assert!(recent(cwd).is_none());
        w.set_usage(cwd, Ok(response()));
        assert_eq!(recent(cwd).unwrap().total, 143_510);
        assert_eq!(w.seen["db"].tokens, 112);
    }
}
