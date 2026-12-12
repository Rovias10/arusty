//! Modo «Conversación» del visor: pinta los `Item` de una sesión (`conversation.rs`) con un estilo por parte.
//! Solo se maquetan las filas visibles; la altura de cada una se mide al pintarla (antes, se estima) y las
//! posiciones se recalculan solo cuando cambia alguna altura. Los textos en Markdown se parsean al pintar la
//! fila por primera vez y se guardan.

use std::collections::HashSet;
use std::ops::Range;

use egui::text::LayoutJob;
use egui::{Align2, CursorIcon, FontId, Frame, Label, RichText, ScrollArea, Sense, Stroke, Vec2, vec2};

use crate::config::Theme;
use crate::conversation::{self, Feed, Item, ToolKind, Update};
use crate::markdown::{self, Block};
use crate::themes::{Palette, mix, scale::{ACCENT, ICON, LINE, RADIUS, S1, S2, S3, SMALL, TEXT}};
use crate::viewer::{block_ui, rgb};

pub enum ConvAction {
    /// Abre el modo Cambios en la edición con este `tool_use_id`.
    OpenChanges { tool_use_id: String },
    /// Abre el mapa de agentes de la sesión.
    AgentMap,
    /// Enlace `http` o `https` de un texto en Markdown.
    OpenUrl(String),
    /// `Shift+clic` en una ruta de un mensaje: su carpeta, con el fichero seleccionado.
    ShowInFolder(std::path::PathBuf),
    /// Clic o `Ctrl+clic` en una ruta: el fichero en el visor, en la línea si la trae.
    OpenFile(std::path::PathBuf, Option<u32>),
}

/// Lo que la vista sabe de cada `Item`, en el mismo orden.
struct Row {
    /// Alto en puntos: el medido al pintar la fila o, hasta entonces, una estimación.
    h: f32,
    measured: bool,
    /// Líneas y bytes del texto, para estimar el alto sin recorrerlo.
    lines: usize,
    len: usize,
    /// Markdown ya parseado (`User` y `Reply`); `None` hasta pintar la fila.
    blocks: Option<Vec<Block>>,
    /// Imágenes enlazadas en el mensaje (`image_paths`); se calculan con `blocks`.
    images: Vec<std::path::PathBuf>,
}

pub struct ConversationView {
    session: String,
    /// Título de la sesión; lo completa `App` si llega vacío.
    pub title: String,
    /// Agente de la sesión: lo completa `App` con la barra lateral y lo fija el transcript al encontrarlo.
    pub agent: Option<stats::Agent>,
    /// Llegó el primer `Update` del hilo lector. Hasta entonces se ve «Cargando…».
    loaded: bool,
    /// El hilo encontró el transcript de la sesión.
    found: bool,
    /// Hilo lector del transcript; `None` en el chat, que recibe los mensajes con `push`.
    feed: Option<Feed>,
    /// Texto que el modelo está escribiendo (chat). Se pinta tras el último ítem si no está vacío.
    pub draft: String,
    /// Mensajes del usuario enviados que Claude aún no ha devuelto (chat): se pintan tras los ítems.
    pub pending: Vec<String>,
    /// Comandos `!` del chat, cada uno delante del ítem `RunRow::before` (o al final si aún no hay ninguno después).
    pub runs: Vec<RunRow>,
    /// Alto de `pending` y `draft` en el último frame que se pintó.
    draft_h: f32,
    /// Chat: el mensaje del usuario del turno queda fijo arriba al bajar, hay «Exploró» y línea de fin de turno; los
    /// mensajes del usuario van en burbuja a la derecha si `Look::user_right` (hoy solo «Píxel»).
    pub bubbles: bool,
    /// El chat tiene un turno en curso: el último turno no se da por acabado (`turn_ends`).
    pub busy: bool,
    /// Filas que no se pintan: la salida de una orden que el chat enseña en su ventana (`/usage`, `/config`…).
    hidden: HashSet<usize>,
    /// Miniaturas de las imágenes de los mensajes (chat).
    pub images: std::cell::RefCell<ImageCache>,
    /// Pose de la mascota del turno en curso (la pone el chat).
    pub pose: crate::mascot::Pose,
    /// Modelo y esfuerzo del chat: el muñeco de «Píxel» de las respuestas (`mascot::paint_character`).
    pub character: (String, String),
    /// Skin del chat (`skins::look`): colores y forma de los mensajes del usuario. Solo con `bubbles`.
    pub look: Option<crate::skins::Look>,
    /// Carpeta contra la que se resuelven las rutas relativas de los mensajes (chat). Sin ella, no hay enlaces a rutas.
    pub cwd: Option<std::path::PathBuf>,
    /// Desplazamiento y primera fila visible del último frame, para el mensaje fijo y los saltos.
    scroll_top: f32,
    first_visible: usize,
    /// Fila donde empezó la selección de texto en curso (`sidebar::track_anchor`).
    sel_anchor: Option<usize>,
    /// El próximo frame sube o baja hasta esta fila (clic en el mensaje fijo, `Alt+↑`/`Alt+↓`).
    jump_to: Option<usize>,
    /// Último salto, la posición a la que fue y los frames que quedan por mirar: las filas se miden al pintarse
    /// (unas en cada frame), y si esa posición cambia se salta otra vez.
    settle: Option<(usize, f32, u8)>,
    items: Vec<Item>,
    rows: Vec<Row>,
    /// Dónde empieza cada fila (n + 1 valores); se recalcula con `dirty`.
    offsets: Vec<f32>,
    dirty: bool,
    /// Filas desplegadas (herramientas con su resultado, razonamiento con texto).
    open: HashSet<usize>,
    /// Tramos de lecturas seguidas (`conversation::explored`); en el chat se pintan como una línea «Exploró».
    /// Se recalculan al llegar ítems. `open_groups` guarda el primer índice de los desplegados.
    groups: Vec<Range<usize>>,
    open_groups: HashSet<usize>,
    /// La vista enseñaba el final en el último frame.
    at_end: bool,
    /// Llegó algo mientras la vista no estaba al final: se ofrece «↓ nuevo».
    unseen: bool,
    /// El próximo frame baja al final (clic en «↓ nuevo»).
    to_end: bool,
    width: f32,
}

/// Frames tras un salto en los que se vuelve a saltar si la posición del ítem cambia al medir las filas.
const SETTLE_FRAMES: u8 = 4;

/// Índice del último mensaje del usuario que ha quedado entero por encima de `scroll_top`: el del turno que se está
/// leyendo, que se fija arriba. `None` si se ve (aunque sea una parte) o si no hay ninguno arriba.
pub fn pinned(items: &[Item], offsets: &[f32], scroll_top: f32) -> Option<usize> {
    // Desde la última fila que empieza arriba, no desde el final: no recorre todo el historial en cada frame.
    let top = offsets.partition_point(|&o| o <= scroll_top).min(items.len());
    let i = (0..top).rev().find(|&i| matches!(items[i], Item::User { .. }))?;
    (offsets[i + 1] <= scroll_top).then_some(i)
}

/// El mensaje del usuario anterior (`up`) o siguiente a `from`.
pub fn user_jump(items: &[Item], from: usize, up: bool) -> Option<usize> {
    let user = |i: &usize| matches!(items[*i], Item::User { .. });
    if up { (0..from.min(items.len())).rev().find(user) } else { (from + 1..items.len()).find(user) }
}

/// Fin de cada turno acabado: el índice de su último ítem visible y los segundos entre el mensaje del usuario y la
/// última respuesta o nota del turno. El último turno solo cuenta con `last_closed` (Claude ya no trabaja en él).
/// Los ítems de `hidden` (la salida de `/usage`, `/config`…) no abren, cierran ni alargan un turno.
pub fn turn_ends(items: &[Item], hidden: &HashSet<usize>, last_closed: bool) -> Vec<(usize, u64)> {
    let secs = |from: u64, to: u64| if from == 0 { 0 } else { to.saturating_sub(from) / 1000 };
    let mut out = vec![];
    // `at_ms` del mensaje que abrió el turno, el último `at_ms` visto en él y su último ítem visible.
    let mut turn: Option<(u64, u64, usize)> = None;
    for (i, item) in items.iter().enumerate().filter(|(i, _)| !hidden.contains(i)) {
        match item {
            Item::User { at_ms, .. } => {
                if let Some((from, to, last)) = turn {
                    out.push((last, secs(from, to)));
                }
                turn = Some((*at_ms, *at_ms, i));
                continue;
            }
            Item::Reply { at_ms, .. } | Item::Note { at_ms, .. } if *at_ms > 0 => {
                if let Some((_, to, _)) = turn.as_mut() {
                    *to = *at_ms;
                }
            }
            _ => {}
        }
        if let Some((_, _, last)) = turn.as_mut() {
            *last = i;
        }
    }
    if let (true, Some((from, to, last))) = (last_closed, turn) {
        out.push((last, secs(from, to)));
    }
    out
}

/// La marca de una herramienta en «Clásico», como la de un arranque de Linux.
pub fn tool_mark(mark: Mark) -> &'static str {
    match mark {
        Mark::Ok => "[ OK ]",
        Mark::Pending => "[ .. ]",
        Mark::Err => "[FAIL]",
    }
}

/// El ítem `i` es el primer texto de Claude (`Reply` o `Note` sin autor) de su turno: el que lleva la cabecera
/// «CLAUDE» en «Clásico». Los siguientes del mismo turno, tras una herramienta, no la repiten.
pub fn first_claude_text(items: &[Item], i: usize) -> bool {
    let text = |item: &Item| matches!(item, Item::Reply { .. } | Item::Note { author: None, .. });
    items.get(i).is_some_and(text) && !items[..i].iter().rev().take_while(|it| !matches!(it, Item::User { .. })).any(text)
}

/// Dónde empieza cada fila: n + 1 valores, de 0 al alto total.
fn offsets(heights: &[f32]) -> Vec<f32> {
    std::iter::once(0.0)
        .chain(heights.iter().scan(0.0, |y, h| {
            *y += h;
            Some(*y)
        }))
        .collect()
}

/// La vista enseña el final: lo que queda por debajo de la ventana es menos de `S2`.
fn follows(scroll_y: f32, content_h: f32, view_h: f32) -> bool {
    scroll_y + view_h >= content_h - S2
}

/// Alto aproximado de una fila antes de pintarla, para `width` puntos de ancho.
fn estimate(item: &Item, lines: usize, len: usize, width: f32) -> f32 {
    let line = TEXT * 1.4;
    let wrapped = lines.max((len as f32 * TEXT * 0.55 / width.max(50.0)).ceil() as usize).max(1) as f32;
    match item {
        Item::Thinking { text } if text.is_empty() => 0.0,
        Item::User { .. } | Item::Reply { .. } => line + wrapped * line + S2 * 3.0,
        Item::Note { .. } => wrapped * line + S2,
        Item::Tool { .. } | Item::Thinking { .. } | Item::Interrupted => line + S2,
    }
}

fn size_of(item: &Item) -> (usize, usize) {
    let text = match item {
        Item::User { text, .. } | Item::Reply { text, .. } | Item::Note { text, .. } | Item::Thinking { text } => text,
        Item::Tool { .. } | Item::Interrupted => return (1, 0),
    };
    (text.bytes().filter(|&b| b == b'\n').count() + 1, text.len())
}

fn new_row(item: &Item, width: f32) -> Row {
    let (lines, len) = size_of(item);
    Row { h: estimate(item, lines, len, width), measured: false, lines, len, blocks: None, images: vec![] }
}

/// «HH:MM» en hora local; vacío sin fecha.
fn clock(at_ms: u64) -> String {
    match chrono::DateTime::from_timestamp_millis(at_ms as i64) {
        Some(t) if at_ms > 0 => t.with_timezone(&chrono::Local).format("%H:%M").to_string(),
        _ => String::new(),
    }
}

impl ConversationView {
    /// Abre la vista de `session` y lanza el hilo que lee su transcript. `wake` avisa a la interfaz.
    pub fn new(session: String, title: String, agent: Option<stats::Agent>, wake: impl Fn() + Send + 'static) -> ConversationView {
        let mut v = ConversationView::detached(session.clone(), title);
        v.agent = agent;
        v.feed = Some(conversation::watch(session, wake));
        v
    }

    /// Vista sin hilo lector, para el chat: los mensajes llegan con `push`.
    pub fn detached(session: String, title: String) -> ConversationView {
        ConversationView {
            session,
            title,
            agent: Some(stats::Agent::Claude),
            loaded: false,
            found: false,
            feed: None,
            draft: String::new(),
            pending: vec![],
            runs: vec![],
            draft_h: 0.0,
            bubbles: false,
            busy: false,
            images: Default::default(),
            hidden: HashSet::new(),
            pose: crate::mascot::Pose::Idle,
            character: Default::default(),
            look: None,
            cwd: None,
            scroll_top: 0.0,
            first_visible: 0,
            sel_anchor: None,
            jump_to: None,
            settle: None,
            items: vec![],
            rows: vec![],
            offsets: vec![0.0],
            dirty: false,
            open: HashSet::new(),
            groups: vec![],
            open_groups: HashSet::new(),
            at_end: true,
            unseen: false,
            to_end: false,
            width: 400.0,
        }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// Ítems de la conversación: el índice delante del que va un comando `!` que se lanza ahora.
    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    /// No pinta la fila `i` (ocupa 0): su contenido sale en una ventana del chat. No se quita para no descuadrar
    /// los índices de `Update::changed`.
    pub fn hide(&mut self, i: usize) {
        if self.hidden.insert(i)
            && let Some(r) = self.rows.get_mut(i)
        {
            r.measured = false;
            self.dirty = true;
        }
    }

    #[cfg(test)]
    pub fn is_hidden(&self, i: usize) -> bool {
        self.hidden.contains(&i)
    }

    /// Texto de un mensaje del usuario o de Claude.
    pub fn item_text(&self, i: usize) -> Option<&str> {
        match self.items.get(i)? {
            Item::User { text, .. } | Item::Reply { text, .. } | Item::Note { text, .. } => Some(text),
            _ => None,
        }
    }

    pub fn set_session(&mut self, session: String) {
        self.session = session;
    }

    #[cfg(test)]
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Aplica lo que llegó del hilo lector. Devuelve si llegó algo.
    pub fn poll(&mut self) -> bool {
        let mut got = false;
        while let Some(update) = self.feed.as_ref().and_then(|f| f.rx.try_recv().ok()) {
            got = true;
            self.push(update);
        }
        got
    }

    /// Aplica un `Update` (del hilo lector o del chat).
    pub fn push(&mut self, update: Update) {
        // Un `!` lanzado antes de llegar el historial va detrás de él, no delante del primer mensaje.
        let first = !std::mem::replace(&mut self.loaded, true);
        if let Some(a) = update.agent {
            self.agent = Some(a);
            self.found = true;
        }
        let before = self.items.len();
        let changed: Vec<usize> = update.changed.iter().map(|(i, _)| *i).collect();
        conversation::apply(&mut self.items, update);
        // Un ítem que cambia vuelve a parsearse al pintarlo; su alto se vuelve a medir.
        for i in changed {
            if let Some(r) = self.rows.get_mut(i) {
                r.blocks = None;
                r.measured = false;
            }
        }
        self.rows.extend(self.items[before..].iter().map(|i| new_row(i, self.width)));
        if first {
            self.runs.iter_mut().for_each(|r| r.before = self.items.len());
        }
        self.groups = conversation::explored(&self.items);
        self.dirty = true;
        if !self.at_end {
            self.unseen = true;
        }
    }

    /// Vacía la conversación (`/clear` en el chat).
    pub fn clear(&mut self) {
        self.items.clear();
        self.rows.clear();
        self.open.clear();
        self.groups.clear();
        self.open_groups.clear();
        self.runs.clear();
        self.hidden.clear();
        self.offsets = vec![0.0];
        (self.first_visible, self.scroll_top, self.jump_to, self.settle) = (0, 0.0, None, None);
        self.draft.clear();
        self.dirty = false;
    }

    /// Pasa a respuesta el último comentario del turno (ver `conversation::close_turn`). Solo para Claude:
    /// en Codex la respuesta sale de `phase`. Devuelve si cambió algo.
    pub fn close_turn(&mut self) -> bool {
        if self.agent != Some(stats::Agent::Claude) || !conversation::close_turn(&mut self.items) {
            return false;
        }
        let from = self.items.iter().rposition(|i| matches!(i, Item::User { .. } | Item::Interrupted)).map_or(0, |p| p + 1);
        for r in &mut self.rows[from..] {
            r.blocks = None;
            r.measured = false;
        }
        self.dirty = true;
        true
    }

    /// `keys`: desplazamiento pedido con el teclado (lo calcula el visor).
    pub fn ui(&mut self, ui: &mut egui::Ui, theme: &Theme, pal: &Palette, keys: Vec2) -> Option<ConvAction> {
        let width = ui.available_width();
        if (width - self.width).abs() > 1.0 {
            self.width = width;
            for (r, item) in self.rows.iter_mut().zip(&self.items) {
                r.measured = false;
                r.h = estimate(item, r.lines, r.len, width);
            }
            self.dirty = true;
        }
        if self.items.is_empty() && self.draft.is_empty() && self.pending.is_empty() && self.runs.is_empty() {
            ui.weak(match (self.loaded, self.found, self.feed.is_none()) {
                (false, ..) => "Cargando…",
                (true, _, true) => "Escribe un mensaje para empezar",
                (true, false, false) => "Esta sesión aún no tiene transcript",
                (true, true, false) => "Aún no hay mensajes en esta sesión",
            });
            return None;
        }
        self.refresh_offsets();
        // Con un salto en curso no se pega al final: al crecer la lista (filas recién medidas), egui bajaría al final.
        let stick = self.jump_to.is_none() && self.settle.is_none();
        let mut area = ScrollArea::vertical().id_salt("visor-conversacion").auto_shrink(false).stick_to_bottom(stick);
        if std::mem::take(&mut self.to_end) {
            area = area.vertical_scroll_offset((self.offsets[self.items.len()] - ui.available_height()).max(0.0));
        } else if let Some(i) = self.jump_to.filter(|_| !self.items.is_empty()) {
            // Un salto pedido antes de que llegue el transcript (la búsqueda global abre la vista antes de leerlo)
            // espera a tener ítems. El hilo lector manda el transcript entero en el primer lote.
            self.jump_to = None;
            let i = i.min(self.items.len() - 1);
            area = area.vertical_scroll_offset(self.offsets[i]);
            self.settle = Some((i, self.offsets[i], SETTLE_FRAMES));
            ui.ctx().request_repaint();
        } else if let Some((i, at, left)) = self.settle.take()
            && let Some(&now) = self.offsets.get(i)
        {
            if (now - at).abs() > 0.5 || left > 1 {
                area = area.vertical_scroll_offset(now);
            }
            if left > 1 {
                self.settle = Some((i, now, left - 1));
                ui.ctx().request_repaint();
            }
        }
        let mut action = None;
        let mut remeasured = false;
        let (agent, bubbles, cwd, look) = (self.agent, self.bubbles, self.cwd.as_deref(), self.look);
        let images = bubbles.then_some(&self.images);
        let (pose, last, time) = (self.pose, self.items.len().saturating_sub(1), ui.input(|i| i.time));
        let character = (self.character.0.as_str(), self.character.1.as_str());
        let Self { items, rows, offsets, open, draft, pending, runs, draft_h, first_visible, groups, open_groups, hidden, sel_anchor, .. } = self;
        let mut toggled = None;
        // «Clásico» y «Retro CRT»: una línea tras el último ítem de cada turno acabado.
        let ends = if bubbles && look.is_some_and(|l| matches!(l.skin, crate::skins::Skin::Clasico | crate::skins::Skin::Retro)) { turn_ends(items, hidden, !self.busy || !pending.is_empty()) } else { vec![] };
        let out = area.show_viewport(ui, |ui, viewport| {
            if keys != Vec2::ZERO {
                ui.scroll_with_delta_animation(keys, egui::style::ScrollAnimation::none());
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            let range = rows_in_view(offsets, viewport.min.y, viewport.max.y);
            *first_visible = range.start;
            let (range, opened) = crate::sidebar::follow_selection(ui, sel_anchor, |y| crate::sidebar::row_at(offsets, y), range);
            ui.add_space(offsets[range.start]);
            for i in range.clone() {
                let top = ui.cursor().min.y;
                let ctx = Ctx { theme, pal, agent, bubbles, cwd, look, images, pose, character, last, time };
                // Cada fila con un id fijo por ítem: egui guarda la selección de texto por el id de cada etiqueta, y
                // los ids automáticos (también los de `push_id`) dependen de qué fila se pinta primero, que cambia al
                // desplazar la lista. Con ellos, la selección saltaba de fila o se borraba al arrastrar.
                let row = egui::UiBuilder::new().scope_id(ui.scope_id().with(("fila", i)));
                ui.scope_builder(row, |ui| {
                    // Los comandos `!` lanzados antes del ítem `i` van delante de él, dentro de su fila (y de su alto).
                    for run in runs.iter_mut().filter(|r| r.before == i) {
                        paint_run(ui, &ctx, run);
                    }
                    // En el chat, un tramo de lecturas es una línea «Exploró»: la primera fila la pinta y, plegado,
                    // las demás no ocupan nada.
                    let group = bubbles.then(|| groups.get(groups.partition_point(|g| g.start <= i).checked_sub(1)?).filter(|g| g.contains(&i))).flatten();
                    // Claude Code guarda el pensamiento sin texto: esa fila no tendría nada que abrir y no se pinta.
                    let empty = matches!(&items[i], Item::Thinking { text } if text.is_empty());
                    let folded = group.is_some_and(|g| !open_groups.contains(&g.start)) || hidden.contains(&i) || empty;
                    if let Some(g) = group.filter(|g| g.start == i && !hidden.contains(&i)) {
                        let label = format!("{} lecturas y búsquedas", g.len());
                        if tool_box(ui, &ctx, |ui| line_row(ui, &ctx, false, "Exploró", &label, None, Some(!folded), true, "")) != Click::None {
                            toggled = Some(g.clone());
                        }
                        ui.add_space(S2);
                    }
                    if !folded {
                        if let Some(a) = paint_row(ui, &ctx, i, &items[i], first_claude_text(items, i), &mut rows[i], open) {
                            action = Some(a);
                        }
                        ui.add_space(S2);
                    }
                    if let Some(k) = ends.binary_search_by_key(&i, |e| e.0).ok().filter(|_| !hidden.contains(&i)) {
                        end_of_turn(ui, &ctx, ends[k].1);
                    }
                });
                let h = ui.cursor().min.y - top;
                remeasured |= (h - rows[i].h).abs() > 0.5;
                rows[i].h = h;
                rows[i].measured = true;
            }
            ui.add_space(offsets[offsets.len() - 1] - offsets[range.end]);
            // Los mensajes por confirmar y el texto en curso van al final y se pintan solo si el final se ve; si no,
            // ocupan su último alto.
            let tail_runs = runs.iter().any(|r| r.before >= items.len());
            if draft.is_empty() && pending.is_empty() && !tail_runs {
                *draft_h = 0.0;
            } else if range.end == items.len() {
                let before = *draft_h;
                let top = ui.cursor().min.y;
                let ctx = Ctx { theme, pal, agent, bubbles, cwd, look, images, pose, character, last, time };
                for run in runs.iter_mut().filter(|r| r.before >= items.len()) {
                    paint_run(ui, &ctx, run);
                }
                for text in pending.iter() {
                    paint_pending(ui, &ctx, text);
                }
                if !draft.is_empty() {
                    paint_draft(ui, &ctx, draft);
                }
                *draft_h = ui.cursor().min.y - top;
                // `stick_to_bottom` baja la lista en el frame siguiente: sin pedirlo, el mensaje recién enviado queda
                // bajo el borde hasta que Claude manda algo.
                if (*draft_h - before).abs() > 0.5 {
                    ui.ctx().request_repaint();
                }
            } else {
                ui.add_space(*draft_h);
            }
            if let Some(opened) = opened {
                crate::sidebar::close_clip(ui, opened);
            }
        });
        if let Some(g) = toggled {
            if !self.open_groups.remove(&g.start) {
                self.open_groups.insert(g.start);
            }
            for r in &mut self.rows[g] {
                r.measured = false;
            }
            remeasured = true;
        }
        if remeasured {
            self.dirty = true;
            ui.ctx().request_repaint();
        }
        self.at_end = follows(out.state.clamped_offset().y, out.content_size.y, out.inner_rect.height());
        self.scroll_top = out.state.clamped_offset().y;
        if self.bubbles
            && let Some(i) = pinned(&self.items, &self.offsets, self.scroll_top)
        {
            self.pinned_line(ui, out.inner_rect, i, pal);
        }
        self.images.borrow_mut().zoom_ui(ui.ctx());
        if self.at_end {
            self.unseen = false;
        } else if self.unseen {
            let pos = out.inner_rect.right_bottom() - vec2(S3, S3);
            let clicked = egui::Area::new(ui.scope_id().with("nuevo"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .pivot(Align2::RIGHT_BOTTOM)
                .show(ui.ctx(), |ui| ui.button("↓ nuevo").on_hover_cursor(CursorIcon::PointingHand).clicked())
                .inner;
            if clicked {
                self.to_end = true;
                self.unseen = false;
                ui.ctx().request_repaint();
            }
        }
        action
    }

    /// Lleva la lista al ítem `i` en cuanto exista (la búsqueda global).
    pub fn jump_to_item(&mut self, i: usize) {
        self.jump_to = Some(i);
    }

    /// `Alt+↑` y `Alt+↓`: sube o baja al mensaje del usuario anterior o siguiente al primero que se ve.
    pub fn jump_user(&mut self, up: bool) {
        let first = self.first_visible.min(self.items.len());
        // Hacia arriba, un mensaje cortado arriba cuenta: se sube a su principio.
        let cut = self.offsets.get(first).is_some_and(|&o| o < self.scroll_top);
        let from = if up && cut { first + 1 } else { first };
        if let Some(i) = user_jump(&self.items, from, up) {
            self.jump_to = Some(i);
        }
    }

    /// Una línea sobre la lista con el mensaje del usuario del turno que se está leyendo. Clic: sube a él entero;
    /// `↑`/`↓` con el ratón encima: al anterior o al siguiente.
    fn pinned_line(&mut self, ui: &mut egui::Ui, list: egui::Rect, i: usize, pal: &Palette) {
        let Item::User { text, .. } = &self.items[i] else { return };
        let pixel = self.look.is_some_and(|l| l.skin == crate::skins::Skin::Pixel);
        let retro = self.look.filter(|l| l.skin == crate::skins::Skin::Retro);
        let first = crate::chat_state::plain(text).lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        // «Retro CRT»: dónde quedaron `[↑]` y `[↓]` (el clic en ellos salta; en el resto de la línea, sube a este mensaje).
        let mut nav: Option<[egui::Rect; 2]> = None;
        let r = egui::Area::new(ui.scope_id().with("fijo"))
            .order(egui::Order::Foreground)
            .fixed_pos(list.left_top())
            .show(ui.ctx(), |ui| {
                // «Píxel»: barra morada con borde, como el boceto. «Retro CRT»: raya ámbar debajo.
                let frame = if pixel {
                    Frame::NONE.fill(pix::PIN_BG).stroke(Stroke::new(crate::skins::PIXEL_BORDER, pix::USER_BORDER)).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8))
                } else if retro.is_some() {
                    Frame::NONE.fill(crate::skins::retro::PIN_BG).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8))
                } else {
                    Frame::NONE.fill(pal.bar_bg).stroke(Stroke::new(LINE, pal.border)).corner_radius(if self.look.is_some_and(|l| l.skin == crate::skins::Skin::Clasico) { 0.0 } else { RADIUS }).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8))
                };
                let shown = frame.show(ui, |ui| {
                    ui.set_width(list.width() - S2 * 2.0);
                    let Some(l) = retro else {
                        ui.add(Label::new(RichText::new(format!("Tú: {first}")).size(SMALL).color(pal.weak)).truncate().selectable(false));
                        return;
                    };
                    let (amber, dim) = (rgb(l.accent), rgb(l.weak));
                    let mono = |t: &str, c| RichText::new(t.to_string()).monospace().size(SMALL).color(c);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let down = ui.add(Label::new(mono("[↓]", dim)).selectable(false)).rect;
                        let up = ui.add(Label::new(mono("[↑]", dim)).selectable(false)).rect;
                        nav = Some([up, down]);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(Label::new(mono("▌TÚ", amber)).selectable(false));
                            ui.add(Label::new(mono(&first, amber)).truncate().selectable(false));
                        });
                    });
                });
                if let Some(l) = retro {
                    let rect = shown.response.rect;
                    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(LINE, rgb(l.accent)));
                }
                shown
                    .response
                    .interact(Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Clic: subir a tu mensaje · ↑/↓: anterior o siguiente")
            })
            .inner;
        if r.clicked() {
            // `[↑]` y `[↓]` llaman a lo mismo que `Alt+↑` y `Alt+↓`.
            let at = r.interact_pointer_pos();
            match nav.and_then(|[up, down]| at.map(|p| (up.contains(p), down.contains(p)))) {
                Some((true, _)) => self.jump_user(true),
                Some((_, true)) => self.jump_user(false),
                _ => self.jump_to = Some(i),
            }
        } else if r.hovered() {
            for (key, up) in [(egui::Key::ArrowUp, true), (egui::Key::ArrowDown, false)] {
                if ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, key))
                    && let Some(j) = user_jump(&self.items, i, up)
                {
                    self.jump_to = Some(j);
                }
            }
        }
        if self.jump_to.is_some() {
            ui.ctx().request_repaint();
        }
    }

    fn refresh_offsets(&mut self) {
        if self.dirty {
            self.offsets = offsets(&self.rows.iter().map(|r| r.h).collect::<Vec<_>>());
            self.dirty = false;
        }
    }
}

struct Ctx<'a> {
    theme: &'a Theme,
    pal: &'a Palette,
    agent: Option<stats::Agent>,
    bubbles: bool,
    cwd: Option<&'a std::path::Path>,
    look: Option<crate::skins::Look>,
    /// Miniaturas de las imágenes de los mensajes (solo en el chat).
    images: Option<&'a std::cell::RefCell<ImageCache>>,
    /// Pose del muñeco del turno en curso (skin «Píxel»), el ítem que la lleva (el último) y la hora de egui.
    pose: crate::mascot::Pose,
    character: (&'a str, &'a str),
    last: usize,
    time: f64,
}

/// Una imagen leída en el hilo de `ImageCache`: su ruta, si es la ampliada y la imagen (`None` si no se pudo leer).
type Loaded = (std::path::PathBuf, bool, Option<egui::ColorImage>);
/// Una petición al hilo de `ImageCache`: la ruta y, si es para ampliar, el lado máximo de la textura.
type Request = (std::path::PathBuf, Option<u32>);

/// Miniaturas con textura que guarda `ImageCache` (cada una ocupa hasta 384×96 píxeles, ~150 KB): al pasarse, suelta
/// la más antigua, que se vuelve a leer si se vuelve a ver.
const THUMBS_MAX: usize = 32;

/// Miniaturas de las imágenes de los mensajes del chat, cargadas en un hilo la primera vez que se pintan, y la
/// imagen ampliada. Un solo hilo lee todas, en orden, y acaba al soltar la caché.
#[derive(Default)]
pub struct ImageCache {
    slots: std::collections::HashMap<std::path::PathBuf, Option<egui::TextureHandle>>,
    /// Orden de llegada de `slots`, para soltar la más antigua.
    order: std::collections::VecDeque<std::path::PathBuf>,
    /// Peticiones al hilo lector y sus respuestas.
    worker: Option<(std::sync::mpsc::Sender<Request>, std::sync::mpsc::Receiver<Loaded>)>,
    /// Avisa a la interfaz cuando llega una miniatura.
    pub wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    zoom: Option<egui::TextureHandle>,
}

/// `path` entera, reducida para caber en `max` píxeles de lado (la imagen ampliada).
fn zoom_image(path: &std::path::Path, max: u32) -> Option<egui::ColorImage> {
    let img = image::open(path).ok()?;
    let (w, h) = crate::attach::fit_within(img.width(), img.height(), max);
    let img = if (w, h) == (img.width(), img.height()) { img } else { img.resize(w, h, image::imageops::FilterType::Triangle) };
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

impl ImageCache {
    /// Pide `path` al hilo lector (lo arranca la primera vez): su miniatura o, con `zoom`, la imagen para ampliar.
    fn request(&mut self, path: &std::path::Path, zoom: Option<u32>) {
        let wake = self.wake.clone();
        let (tx, _) = self.worker.get_or_insert_with(|| {
            let (req_tx, req_rx) = std::sync::mpsc::channel::<Request>();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("oxido-imagenes".into())
                .spawn(move || {
                    for (p, zoom) in req_rx {
                        let img = match zoom {
                            Some(max) => zoom_image(&p, max),
                            None => crate::attach::load_image_file(&p).map(|i| i.thumb),
                        };
                        if tx.send((p, zoom.is_some(), img)).is_err() {
                            break;
                        }
                        if let Some(w) = &wake {
                            w();
                        }
                    }
                })
                .expect("hilo de imágenes");
            (req_tx, rx)
        });
        let _ = tx.send((path.to_path_buf(), zoom));
    }

    /// Guarda la textura de `path` y suelta la más antigua si pasa de `THUMBS_MAX`.
    fn insert(&mut self, path: std::path::PathBuf, tex: Option<egui::TextureHandle>) {
        if self.slots.insert(path.clone(), tex).is_none() {
            self.order.push_back(path);
        }
        while self.order.len() > THUMBS_MAX {
            if let Some(old) = self.order.pop_front() {
                self.slots.remove(&old);
            }
        }
    }

    /// Recoge lo que leyó el hilo: miniaturas (si siguen en la caché) y la imagen ampliada.
    fn collect(&mut self, ctx: &egui::Context) {
        while let Some((p, zoom, img)) = self.worker.as_ref().and_then(|(_, rx)| rx.try_recv().ok()) {
            if zoom {
                self.zoom = img.map(|i| ctx.load_texture("imagen-ampliada", i, egui::TextureOptions::LINEAR));
            } else if self.slots.contains_key(&p) {
                let tex = img.map(|i| ctx.load_texture(p.display().to_string(), i, egui::TextureOptions::LINEAR));
                self.insert(p, tex);
            }
        }
    }

    /// La miniatura de `path` (clic: ampliarla) o, mientras se carga, su hueco.
    fn thumb_ui(&mut self, ui: &mut egui::Ui, path: &std::path::Path, pal: &Palette) {
        self.collect(ui.ctx());
        if !self.slots.contains_key(path) {
            self.insert(path.to_path_buf(), None);
            self.request(path, None);
        }
        match self.slots.get(path).cloned().flatten() {
            Some(tex) => {
                let size = tex.resolution_vec2();
                let r = ui.add(egui::Image::new(&tex).fit_to_exact_size(size).corner_radius(RADIUS).sense(Sense::click()));
                if r.on_hover_cursor(CursorIcon::ZoomIn).on_hover_text(path.display().to_string()).clicked() {
                    let max = ui.input(|i| i.max_texture_side) as u32;
                    self.request(path, Some(max));
                }
            }
            None => {
                ui.label(RichText::new("[imagen]").size(SMALL).color(pal.weak)).on_hover_text(path.display().to_string());
            }
        }
    }

    #[cfg(test)]
    pub fn open_zoom(&mut self, tex: egui::TextureHandle) {
        self.zoom = Some(tex);
    }

    #[cfg(test)]
    pub fn has_zoom(&self) -> bool {
        self.zoom.is_some()
    }

    /// Cierra la imagen ampliada (`Esc`). `false` si no había ninguna.
    pub fn close_zoom(&mut self) -> bool {
        self.zoom.take().is_some()
    }

    /// La imagen ampliada, en una ventana sobre todo. Clic o Esc la cierran.
    fn zoom_ui(&mut self, ctx: &egui::Context) {
        self.collect(ctx);
        let Some(tex) = &self.zoom else { return };
        let max = ctx.content_rect().size() * 0.85;
        let r = egui::Modal::new(egui::Id::unique("imagen-del-chat")).show(ctx, |ui| ui.add(egui::Image::new(tex).max_size(max).sense(Sense::click())).clicked());
        if r.inner || r.should_close() {
            self.zoom = None;
        }
    }
}

impl Ctx<'_> {
    /// El chat con la skin «Clásico»: cabeceras en vídeo inverso, mensajes a todo el ancho y `[ OK ]` en las herramientas.
    fn classic(&self) -> bool {
        self.bubbles && self.look.is_some_and(|l| l.skin == crate::skins::Skin::Clasico)
    }

    /// El chat con la skin «Retro CRT»: etiquetas `TÚ`/`CLAUDE›`, herramientas en mayúsculas y `── FIN DEL TURNO ──`.
    fn retro(&self) -> bool {
        self.bubbles && self.look.is_some_and(|l| l.skin == crate::skins::Skin::Retro)
    }

    /// Radio de los recuadros de la lista: recto en «Clásico» y «Retro CRT».
    fn radius(&self) -> f32 {
        if self.classic() || self.retro() { 0.0 } else { RADIUS }
    }

    /// Colores de lo que sale bien y lo que falla: los del tema o, en «Retro CRT», el verde y el rojo de su boceto.
    fn marks(&self) -> (egui::Color32, egui::Color32) {
        match self.look.filter(|_| self.retro()) {
            Some(l) => (rgb(l.fg), crate::skins::retro::BAD),
            None => (self.pal.ok, self.pal.alert),
        }
    }

    /// El tema con el texto del mensaje del usuario de «Clásico» (un tono cálido) en lugar del texto normal.
    fn user_theme(&self) -> Theme {
        let mut t = self.theme.clone();
        if let Some(l) = self.look {
            t.foreground = l.user_fg;
        }
        t
    }

    /// Fondo, texto, radio, si va a la derecha y prefijo del mensaje del usuario en el chat: los de la skin o, sin
    /// ella (el visor), la burbuja a la derecha de antes de las skins.
    fn user_style(&self) -> (egui::Color32, egui::Color32, f32, bool, &'static str) {
        match self.look {
            Some(l) => (rgb(l.user_bg), rgb(l.user_fg), l.radius, l.user_right, l.user_prefix),
            None => (rgb(mix(self.theme.background, self.theme.ansi[5], 0.22)), rgb(self.theme.foreground), RADIUS * 2.0, true, ""),
        }
    }
}

/// Cuerpo en Markdown de un `User` o un `Reply`; se parsea la primera vez.
fn markdown_body(ui: &mut egui::Ui, ctx: &Ctx, i: usize, text: &str, row: &mut Row) -> Option<ConvAction> {
    if row.blocks.is_none() {
        let mut blocks = markdown::parse(text);
        if let Some(cwd) = ctx.cwd {
            link_paths(&mut blocks, cwd);
        }
        row.images = image_paths(&blocks);
        row.blocks = Some(blocks);
    }
    let Some(blocks) = &row.blocks else { return None };
    let mut link = None;
    for (b, block) in blocks.iter().enumerate() {
        // Un bloque de código lleva aire arriba y abajo: si no, el párrafo siguiente se pega a su fondo.
        let code = matches!(block, Block::Code { .. });
        if code {
            ui.add_space(S1);
        }
        // La separación entre bloques va dentro de `block_ui`; el identificador de las tablas no se repite entre filas.
        if let Some(url) = block_ui(ui, i << 16 | b & 0xffff, block, None, TEXT, ctx.theme, true, ctx.classic() || ctx.retro()) {
            link = Some(url);
        }
        ui.add_space(if code { S2 } else { S1 });
    }
    // En el chat, las imágenes del mensaje van debajo, en miniatura; clic las amplía.
    if let Some(cache) = ctx.images.filter(|_| !row.images.is_empty()) {
        ui.horizontal_wrapped(|ui| {
            for path in &row.images {
                cache.borrow_mut().thumb_ui(ui, path, ctx.pal);
            }
        });
        ui.add_space(S1);
    }
    let link = link?;
    let shift = ui.input(|i| i.modifiers.shift);
    // Diagnóstico (`OXIDO_DEBUG_LIVE`, lo pone `scripts/probar.sh`): qué enlace y si llegó el Shift.
    if std::env::var_os("OXIDO_DEBUG_LIVE").is_some() {
        eprintln!("chat: clic en el enlace {link:?} con shift={shift}");
    }
    link_action(&link, shift)
}

/// Qué hace un clic en un enlace de un mensaje. Las URLs `http(s)` van al navegador. Lo demás solo se acepta como
/// ruta (las de `link_paths`: absoluta, que existe, con `:línea` opcional): clic o `Ctrl+clic` la abre en el visor,
/// como en la terminal, y `Shift+clic` abre su carpeta con el fichero seleccionado. Un enlace de Markdown que escribe el modelo (`-rf`, `smb://…`, `javascript:…`) no hace nada.
fn link_action(url: &str, shift: bool) -> Option<ConvAction> {
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(ConvAction::OpenUrl(url.to_string()));
    }
    let (path, line) = match url.rsplit_once(':') {
        Some((p, n)) if n.parse::<u32>().is_ok() => (p, n.parse().ok()),
        _ => (url, None),
    };
    let path = std::path::Path::new(path);
    if !path.is_absolute() || !path.exists() {
        return None;
    }
    let path = path.to_path_buf();
    Some(if shift { ConvAction::ShowInFolder(path) } else { ConvAction::OpenFile(path, line) })
}

/// Convierte en enlaces las rutas de fichero que existen (`links::paths_in`): el enlace es la ruta absoluta, con
/// `:línea` si la traía. Se hace una vez por mensaje, al parsearlo.
fn link_paths(blocks: &mut [Block], cwd: &std::path::Path) {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    let split = |spans: &mut Vec<markdown::Span>| {
        let mut out = Vec::with_capacity(spans.len());
        for s in spans.drain(..) {
            let found = if s.link.is_none() { crate::links::paths_in(&s.text, cwd, &home) } else { vec![] };
            let mut at = 0;
            for (range, target) in found {
                let crate::links::Target::File { path, line, .. } = target else { continue };
                if range.start > at {
                    out.push(markdown::Span { text: s.text[at..range.start].to_string(), ..s.clone() });
                }
                let link = match line {
                    Some(n) => format!("{}:{n}", path.display()),
                    None => path.display().to_string(),
                };
                out.push(markdown::Span { text: s.text[range.clone()].to_string(), link: Some(link), ..s.clone() });
                at = range.end;
            }
            if at == 0 {
                out.push(s);
            } else if at < s.text.len() {
                out.push(markdown::Span { text: s.text[at..].to_string(), ..s });
            }
        }
        *spans = out;
    };
    for b in blocks {
        match b {
            Block::Heading(_, spans) | Block::Para(spans) | Block::Quote(spans) | Block::Item { spans, .. } => split(spans),
            Block::Table { header, rows } => header.iter_mut().chain(rows.iter_mut().flatten()).for_each(split),
            Block::Code { .. } | Block::Rule => {}
        }
    }
}

/// Rutas de las imágenes (PNG o JPEG que existen) enlazadas en un mensaje ya parseado: `![…](ruta)` o una ruta
/// suelta (`link_paths`). El chat pinta su miniatura debajo del mensaje.
fn image_paths(blocks: &[Block]) -> Vec<std::path::PathBuf> {
    let mut out: Vec<std::path::PathBuf> = vec![];
    let mut add = |spans: &[markdown::Span]| {
        for link in spans.iter().filter_map(|s| s.link.as_deref()) {
            // `link_paths` deja `ruta:línea`; una imagen no tiene línea.
            let path = std::path::Path::new(link.rsplit_once(':').filter(|(_, n)| n.parse::<u32>().is_ok()).map_or(link, |(p, _)| p));
            if path.is_absolute() && crate::attach::image_media(path).is_some() && path.exists() && !out.iter().any(|o| o == path) {
                out.push(path.to_path_buf());
            }
        }
    };
    for b in blocks {
        match b {
            Block::Heading(_, spans) | Block::Para(spans) | Block::Quote(spans) | Block::Item { spans, .. } => add(spans),
            Block::Table { header, rows } => header.iter().chain(rows.iter().flatten()).for_each(|c| add(c)),
            Block::Code { .. } | Block::Rule => {}
        }
    }
    out
}

/// «Copiar» de la cabecera del mensaje `i` (`viewer::copy_button`).
fn copy_button(ui: &mut egui::Ui, pal: &Palette, i: usize, text: &str) {
    // Una imagen de un mensaje se copia como `[imagen]`, no como la ruta de la caché.
    let text = if text.contains("![imagen](") { std::borrow::Cow::Owned(crate::chat_state::plain(text)) } else { text.into() };
    crate::viewer::copy_button(ui, ui.scope_id().with(("copiar-mensaje", i)), &text, SMALL, pal.weak);
}

/// Un comando `!` del chat en la lista: delante de qué ítem va, el comando, si Claude lo verá y su salida en marcha.
pub struct RunRow {
    pub before: usize,
    pub cmd: String,
    pub shared: bool,
    pub state: std::sync::Arc<std::sync::Mutex<crate::bang::RunState>>,
    /// Desplegado: con la salida a la vista (al lanzarlo lo está).
    pub open: bool,
}

/// Recuadro de un comando `!`: una línea con el comando, si Claude lo verá y su estado; desplegado, la salida.
fn paint_run(ui: &mut egui::Ui, ctx: &Ctx, run: &mut RunRow) {
    let pal = ctx.pal;
    let Ok(state) = run.state.lock() else { return };
    let (ok, bad) = ctx.marks();
    let mark = match state.code {
        None => (Mark::Pending, pal.weak),
        Some(0) => (Mark::Ok, ok),
        Some(_) => (Mark::Err, bad),
    };
    let who = if run.shared { "fish · Claude lo verá" } else { "fish · solo tú" };
    let click = line_row(ui, ctx, false, who, &run.cmd, Some(mark), Some(run.open), true, "");
    if run.open {
        Frame::NONE.fill(pal.bar_bg).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if state.out.is_empty() && state.err.is_empty() {
                let note = if state.code.is_none() { "(sin salida todavía · Esc lo corta)" } else { "(sin salida)" };
                ui.add(Label::new(RichText::new(note).size(SMALL).color(pal.weak)));
            }
            if !state.out.is_empty() {
                ui.add(Label::new(RichText::new(state.out.trim_end()).monospace().size(SMALL).color(rgb(ctx.theme.foreground))).wrap());
            }
            if !state.err.is_empty() {
                ui.add(Label::new(RichText::new(state.err.trim_end()).monospace().size(SMALL).color(pal.alert)).wrap());
            }
        });
    }
    drop(state);
    if click != Click::None {
        run.open = !run.open;
    }
    ui.add_space(S2);
}

/// Filas que se pintan: las de `sidebar::visible` y, con el final de la lista a la vista, también las del final sin
/// alto (un `Thinking` vacío, las ocultas). `visible` las deja fuera porque empiezan en el borde de abajo, y sin ellas
/// no se pinta lo que va detrás: el mensaje recién enviado ni el fin del turno.
fn rows_in_view(offsets: &[f32], top: f32, bottom: f32) -> Range<usize> {
    let mut range = crate::sidebar::visible(offsets, top, bottom);
    let n = offsets.len() - 1;
    if offsets[n] <= bottom + 0.5 {
        range.end = n;
    }
    range
}

/// Mensaje del usuario ya enviado que Claude aún no ha devuelto: burbuja como la de `User`, sin Markdown y con
/// «enviando…».
fn paint_pending(ui: &mut egui::Ui, ctx: &Ctx, text: &str) {
    if let Some(l) = ctx.look.filter(|l| l.skin == crate::skins::Skin::Pixel) {
        let max = bubble_width(ui, text, ui.available_width() * 0.8);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.set_max_width(max);
            let r = pixel_frame(rgb(l.user_bg), pix::USER_BORDER).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.add(Label::new(RichText::new("enviando…").size(SMALL).color(rgb(l.user_fg).gamma_multiply(0.7))).selectable(false));
                    ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(l.user_fg))).wrap());
                });
            });
            pixel_corners(ui, r.response.rect, rgb(l.bg), pix::USER_BORDER);
        });
        ui.add_space(S2);
        return;
    }
    if ctx.retro() {
        retro_head(ui, ctx, "TÚ", 0, true, "enviando…", None);
        let theme = ctx.user_theme();
        ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(theme.foreground))).wrap());
        ui.add_space(S2);
        return;
    }
    if ctx.classic() {
        classic_head(ui, ctx, "TÚ", ctx.theme.ansi[3], 0, "enviando…", None);
        let theme = ctx.user_theme();
        ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(theme.foreground))).wrap());
        ui.add_space(S2);
        return;
    }
    let (fill, _, radius, right, _) = ctx.user_style();
    let max = if right { ui.available_width() * 0.8 } else { ui.available_width() };
    let layout = if right { egui::Layout::right_to_left(egui::Align::Min) } else { egui::Layout::left_to_right(egui::Align::Min) };
    ui.with_layout(layout, |ui| {
        ui.set_max_width(max);
        Frame::NONE.fill(fill).corner_radius(radius).inner_margin(S2 as i8).show(ui, |ui| {
            if !right {
                ui.set_min_width(max - S2 * 2.0);
            }
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.add(Label::new(RichText::new("enviando…").size(SMALL).color(ctx.pal.weak)).selectable(false));
                ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(ctx.theme.foreground))).wrap());
            });
        });
    });
    ui.add_space(S2);
}

/// Rótulo en mayúsculas del autor de las respuestas: `CLAUDE`, `CODEX` o, sin agente, `AGENTE`.
fn agent_tag(agent: Option<stats::Agent>) -> &'static str {
    match agent {
        Some(stats::Agent::Claude) => "CLAUDE",
        Some(stats::Agent::Codex) => "CODEX",
        None => "AGENTE",
    }
}

/// Texto que el modelo está escribiendo: como un `Reply`, sin Markdown (se parsea cuando llega entero).
fn paint_draft(ui: &mut egui::Ui, ctx: &Ctx, text: &str) {
    if let Some(l) = ctx.look.filter(|l| l.skin == crate::skins::Skin::Pixel) {
        let max = ui.available_width() * 0.82;
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
            ui.set_max_width(max);
            let r = pixel_frame(pix::CLAUDE_BG, rgb(l.accent)).show(ui, |ui| {
                ui.vertical(|ui| {
                    pixel_header(ui, ctx, agent_tag(ctx.agent), ctx.pose, 0);
                    ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(ctx.theme.foreground))).wrap());
                });
            });
            pixel_corners(ui, r.response.rect, rgb(l.bg), rgb(l.accent));
        });
        ui.add_space(S2);
        return;
    }
    if ctx.retro() {
        retro_head(ui, ctx, &format!("{}›", agent_tag(ctx.agent)), 0, false, "", None);
        ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(ctx.theme.foreground))).wrap());
        ui.add_space(S2);
        return;
    }
    if ctx.classic() {
        classic_head(ui, ctx, agent_tag(ctx.agent), ctx.look.map_or(ctx.theme.ansi[1], |l| l.accent), 0, &crate::chat_state::model_label(ctx.character.0), None);
        ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(ctx.theme.foreground))).wrap());
        ui.add_space(S2);
        return;
    }
    let color = ctx.agent.map_or(ctx.pal.weak, |a| ctx.pal.agent(a));
    let r = Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, ..Default::default() }).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(ctx.theme.foreground))).wrap());
    });
    ui.painter().vline(r.response.rect.left() + S1 / 2.0, r.response.rect.y_range(), Stroke::new(ACCENT, color));
    ui.add_space(S2);
}

/// Ancho mínimo de una burbuja.
const BUBBLE_MIN_W: f32 = S2 * 15.0;

/// Ancho de una burbuja para `text`: el de su línea más larga en una sola fila más los márgenes, como mucho `max` (y
/// lo justo para la cabecera con la hora y «Copiar»).
fn bubble_width(ui: &egui::Ui, text: &str, max: f32) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let font = FontId::new(TEXT, font.family);
    let widest = text
        .lines()
        .take(50)
        .map(|l| ui.fonts_mut(|f| f.layout_no_wrap(l.to_string(), font.clone(), egui::Color32::WHITE).size().x))
        .fold(0.0, f32::max);
    (widest + S2 * 2.0 + S3).clamp(BUBBLE_MIN_W, max.max(BUBBLE_MIN_W))
}

/// Caja de la skin «Píxel»: fondo, borde de 3 px y sin redondeo (las esquinas escalonadas las pinta `pixel_corners`).
pub(crate) fn pixel_frame(fill: egui::Color32, border: egui::Color32) -> Frame {
    Frame::NONE.fill(fill).stroke(Stroke::new(crate::skins::PIXEL_BORDER, border)).inner_margin(egui::Margin::symmetric(S3 as i8, S2 as i8))
}

/// Esquinas escalonadas de dos pasos de 3 px, como el boceto: en cada esquina de `rect` se tapa con el fondo un
/// escalón de 6×3 y 3×6 px y se pone un cuadrado del borde en el ángulo de dentro.
pub(crate) fn pixel_corners(ui: &egui::Ui, rect: egui::Rect, bg: egui::Color32, border: egui::Color32) {
    let p = crate::skins::PIXEL_BORDER;
    let r = rect.expand(p / 2.0);
    let sq = |x: f32, y: f32, w: f32, h: f32, c| ui.painter().rect_filled(egui::Rect::from_min_size(egui::pos2(x, y), vec2(w, h)), 0.0, c);
    for (x, y, dx, dy) in [(r.left(), r.top(), 1.0, 1.0), (r.right(), r.top(), -1.0, 1.0), (r.left(), r.bottom(), 1.0, -1.0), (r.right(), r.bottom(), -1.0, -1.0)] {
        // Esquina de arriba a la izquierda vista desde (x, y) hacia dentro (dx, dy).
        let at = |ox: f32, oy: f32, w: f32, h: f32| (if dx > 0.0 { x + ox } else { x - ox - w }, if dy > 0.0 { y + oy } else { y - oy - h }, w, h);
        let (a, b, w, h) = at(0.0, 0.0, 2.0 * p, p);
        sq(a, b, w, h, bg);
        let (a, b, w, h) = at(0.0, 0.0, p, 2.0 * p);
        sq(a, b, w, h, bg);
        let (a, b, w, h) = at(p, p, p, p);
        sq(a, b, w, h, border);
    }
}

/// «Píxel»: lo que ocupa «Copiar» junto a la cabecera «TÚ 12:41» de una burbuja del usuario.
const PIXEL_COPY_W: f32 = 70.0;

/// Colores de la skin «Píxel» que no salen del `Look` (los de los bocetos).
pub(crate) mod pix {
    use egui::Color32;
    pub const USER_BORDER: Color32 = Color32::from_rgb(0xa5, 0x94, 0xff);
    pub const CLAUDE_BG: Color32 = Color32::from_rgb(0x2b, 0x29, 0x45);
    pub const NOTE_BORDER: Color32 = Color32::from_rgb(0x8a, 0x5a, 0x43);
    pub const TOOL_BG: Color32 = Color32::from_rgb(0x24, 0x22, 0x3a);
    pub const TOOL_BORDER: Color32 = Color32::from_rgb(0x3d, 0x3a, 0x5c);
    pub const PIN_BG: Color32 = Color32::from_rgb(0x3a, 0x2f, 0x7a);
    pub const INPUT_BORDER: Color32 = Color32::from_rgb(0x5e, 0x58, 0xa0);
    pub const GREEN: Color32 = Color32::from_rgb(0x2f, 0xbf, 0x6a);
    pub const RED: Color32 = Color32::from_rgb(0xd9, 0x45, 0x5a);
    pub const DOT: Color32 = Color32::from_rgb(0x2e, 0x2b, 0x4a);
    /// Sombra de las cajas de la barra y fondo del botón «Nueva sesión».
    pub const SHADOW: Color32 = Color32::from_rgb(0x0e, 0x0d, 0x18);
    pub const BUTTON: Color32 = Color32::from_rgb(0x5a, 0x45, 0xc4);
}

/// Cabecera de una burbuja de «Píxel»: el muñeco (animado si `pose` no es `Idle`), el nombre en letra de píxeles y la
/// hora.
fn pixel_header(ui: &mut egui::Ui, ctx: &Ctx, name: &str, pose: crate::mascot::Pose, at_ms: u64) {
    let accent = ctx.look.map_or(ctx.pal.claude, |l| rgb(l.accent));
    let s = crate::skins::PIXEL_PX;
    // El muñeco del modelo y el esfuerzo del chat; solo se mueve el del turno en curso (con `pose` distinta de Idle).
    let (sprite, high) = (crate::skins::PIXEL_SPRITE.x, crate::skins::PIXEL_SPRITE.y);
    let (rect, _) = ui.allocate_exact_size(vec2(sprite + S2 + crate::pixel_font::width(name, s) + crate::pixel_font::width("00:00", s) + S2 * 2.0, high), Sense::hover());
    let t = if pose == crate::mascot::Pose::Idle { 0.0 } else { ctx.time };
    crate::mascot::paint_character(ui.painter(), egui::Rect::from_min_size(rect.min, vec2(sprite, high)), ctx.character.0, ctx.character.1, pose, t);
    let top = rect.min + vec2(0.0, high - crate::pixel_font::height(s) - S1);
    let x = crate::pixel_font::paint(ui.painter(), top + vec2(sprite + S2, 0.0), name, s, accent);
    let at = clock(at_ms);
    if !at.is_empty() {
        crate::pixel_font::paint(ui.painter(), top + vec2(sprite + S2 * 2.0 + x, 0.0), &at, s, ctx.pal.weak);
    }
}

/// Cabecera de un mensaje de «Clásico»: el nombre en vídeo inverso sobre `fill`, la hora, `extra` (el modelo, o
/// «enviando…») y «Copiar» si hay texto que copiar.
fn classic_head(ui: &mut egui::Ui, ctx: &Ctx, who: &str, fill: crate::config::Rgb, at_ms: u64, extra: &str, copy: Option<(usize, &str)>) {
    ui.add_space(S1);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = S2;
        let on = rgb(crate::skins::on_fill(fill, ctx.theme));
        ui.add(Label::new(RichText::new(format!(" {who} ")).monospace().size(TEXT).color(on).background_color(rgb(fill))).selectable(false));
        let at = clock(at_ms);
        let line = [at.as_str(), extra].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" · ");
        if !line.is_empty() {
            ui.add(Label::new(RichText::new(line).monospace().size(SMALL).color(ctx.pal.weak)).selectable(false));
        }
        if let Some((i, text)) = copy {
            copy_button(ui, ctx.pal, i, text);
        }
    });
    ui.add_space(S1);
}

/// Cabecera de un mensaje de «Retro CRT»: `TÚ hh:mm` sobre ámbar (`user`) o `CLAUDE› hh:mm` atenuado, `extra`
/// («enviando…») y «Copiar» si hay texto que copiar.
fn retro_head(ui: &mut egui::Ui, ctx: &Ctx, who: &str, at_ms: u64, user: bool, extra: &str, copy: Option<(usize, &str)>) {
    let Some(l) = ctx.look else { return };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = S2;
        let at = clock(at_ms);
        let label = [who, at.as_str(), extra].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" ");
        let text = if user {
            RichText::new(format!(" {label} ")).color(crate::skins::retro::ON_AMBER).background_color(rgb(l.accent))
        } else {
            RichText::new(label).color(rgb(l.weak))
        };
        ui.add(Label::new(text.monospace().size(SMALL)).selectable(false));
        if let Some((i, text)) = copy {
            copy_button(ui, ctx.pal, i, text);
        }
    });
}

/// `── fin del turno · 18 s ──────` a todo el ancho («Clásico» y «Retro CRT», esta en mayúsculas). Se dibuja con
/// líneas: así no depende de que la fuente tenga `─`.
fn end_of_turn(ui: &mut egui::Ui, ctx: &Ctx, secs: u64) {
    let color = if ctx.retro() { ctx.look.map_or(ctx.pal.weak, |l| rgb(l.weak)) } else { ctx.pal.weak };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TEXT * 1.5), Sense::hover());
    let text = if secs == 0 { "fin del turno".to_string() } else { format!("fin del turno · {secs} s") };
    let text = if ctx.retro() { text.to_uppercase() } else { text };
    let g = ui.painter().layout_no_wrap(text, FontId::monospace(SMALL), color);
    let (mid, stroke) = (rect.center().y, Stroke::new(LINE, color.gamma_multiply(0.5)));
    let x = rect.left() + S3 * 2.0 + S1;
    ui.painter().hline(rect.left() + S1..=x - S1, mid, stroke);
    ui.painter().galley(egui::pos2(x, mid - g.size().y / 2.0), g.clone(), color);
    ui.painter().hline(x + g.size().x + S1..=rect.right() - S1, mid, stroke);
}

/// Icono dibujado con la fuente monoespaciada: es la única de egui con `●`, `┊`, `▸` y `▾`.
fn glyph(c: &str, size: f32, color: egui::Color32) -> RichText {
    RichText::new(c).font(FontId::monospace(size)).color(color)
}

/// `head`: el ítem es el primer texto de Claude de su turno (`first_claude_text`), que en «Clásico» lleva cabecera.
fn paint_row(ui: &mut egui::Ui, ctx: &Ctx, i: usize, item: &Item, head: bool, row: &mut Row, open: &mut HashSet<usize>) -> Option<ConvAction> {
    let fg = ctx.theme.foreground;
    let pal = ctx.pal;
    match item {
        Item::User { text, at_ms } if ctx.retro() => {
            // «Retro CRT»: etiqueta `TÚ` sobre ámbar, raya ámbar a la izquierda y el texto en ámbar.
            let theme = ctx.user_theme();
            let r = Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, ..Default::default() }).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                retro_head(ui, ctx, "TÚ", *at_ms, true, "", Some((i, text)));
                markdown_body(ui, &Ctx { theme: &theme, ..*ctx }, i, text, row)
            });
            let accent = ctx.look.map_or(pal.claude, |l| rgb(l.accent));
            ui.painter().vline(r.response.rect.left() + S1 / 2.0, r.response.rect.y_range(), Stroke::new(ACCENT, accent));
            r.inner
        }
        Item::User { text, at_ms } if ctx.classic() => {
            classic_head(ui, ctx, "TÚ", ctx.theme.ansi[3], *at_ms, "", Some((i, text)));
            let theme = ctx.user_theme();
            markdown_body(ui, &Ctx { theme: &theme, ..*ctx }, i, text, row)
        }
        Item::Reply { text, at_ms } | Item::Note { text, at_ms, author: None } if ctx.classic() || ctx.retro() => {
            if !head {
                return markdown_body(ui, ctx, i, text, row);
            }
            if ctx.retro() {
                retro_head(ui, ctx, &format!("{}›", agent_tag(ctx.agent)), *at_ms, false, "", Some((i, text)));
                return markdown_body(ui, ctx, i, text, row);
            }
            let name = agent_tag(ctx.agent);
            let fill = ctx.look.map_or(ctx.theme.ansi[1], |l| l.accent);
            classic_head(ui, ctx, name, fill, *at_ms, &crate::chat_state::model_label(ctx.character.0), Some((i, text)));
            markdown_body(ui, ctx, i, text, row)
        }
        Item::User { text, at_ms } if ctx.bubbles && !ctx.user_style().3 => {
            // Skins de consola: una línea a todo el ancho con el prefijo (`>`) y fondo propio.
            let (fill, _, radius, _, prefix) = ctx.user_style();
            Frame::NONE.fill(fill).corner_radius(radius).inner_margin(S2 as i8).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    ui.add(Label::new(RichText::new(prefix).size(TEXT).color(pal.weak)).selectable(false));
                    ui.vertical(|ui| {
                        let r = markdown_body(ui, ctx, i, text, row);
                        ui.horizontal(|ui| {
                            let at = clock(*at_ms);
                            if !at.is_empty() {
                                ui.add(Label::new(RichText::new(at).size(SMALL).color(pal.weak)).selectable(false));
                            }
                            copy_button(ui, pal, i, text);
                        });
                        r
                    })
                    .inner
                })
                .inner
            })
            .inner
        }
        Item::User { text, at_ms } if ctx.bubbles => {
            // Burbuja a la derecha, tan ancha como su texto (como mucho el 80 %), con el fondo de la skin.
            let (fill, _, radius, _, _) = ctx.user_style();
            let pixel = ctx.look.filter(|l| l.skin == crate::skins::Skin::Pixel);
            let mut max = bubble_width(ui, text, ui.available_width() * 0.8);
            // «Píxel»: la cabecera «TÚ 12:41» en letra de píxeles y «Copiar» también tienen que caber.
            if pixel.is_some() {
                let header = crate::pixel_font::width("TÚ 00:00", crate::skins::PIXEL_PX) + PIXEL_COPY_W + S3 * 2.0;
                max = max.max(header.min(ui.available_width() * 0.8));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.set_max_width(max);
                let frame = match pixel {
                    Some(l) => pixel_frame(rgb(l.user_bg), pix::USER_BORDER),
                    None => Frame::NONE.fill(fill).corner_radius(radius).inner_margin(S2 as i8),
                };
                let r = frame.show(ui, |ui| {
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.horizontal(|ui| {
                            let at = clock(*at_ms);
                            match pixel {
                                // «Píxel»: «TÚ 12:41» en letra de píxeles, como el boceto.
                                Some(l) => {
                                    let label = if at.is_empty() { "TÚ".to_string() } else { format!("TÚ {at}") };
                                    let s = crate::skins::PIXEL_PX;
                                    let (r, _) = ui.allocate_exact_size(vec2(crate::pixel_font::width(&label, s), crate::pixel_font::height(s)), Sense::hover());
                                    crate::pixel_font::paint(ui.painter(), r.min, &label, s, rgb(l.user_fg));
                                }
                                None if !at.is_empty() => {
                                    ui.add(Label::new(RichText::new(at).size(SMALL).color(pal.weak)).selectable(false));
                                }
                                None => {}
                            }
                            copy_button(ui, pal, i, text);
                        });
                        markdown_body(ui, ctx, i, text, row)
                    })
                    .inner
                });
                if let Some(l) = pixel {
                    pixel_corners(ui, r.response.rect, rgb(l.bg), pix::USER_BORDER);
                }
                r.inner
            })
            .inner
        }
        Item::User { text, at_ms } => {
            let r = Frame::NONE.fill(pal.bar_bg).corner_radius(RADIUS).inner_margin(S2 as i8).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let at = clock(*at_ms);
                let head = if at.is_empty() { "Tú".to_string() } else { format!("Tú · {at}") };
                ui.add(Label::new(RichText::new(head).size(SMALL).strong().color(pal.weak)).selectable(false));
                markdown_body(ui, ctx, i, text, row)
            });
            r.inner
        }
        Item::Reply { text, at_ms } => {
            let color = ctx.agent.map_or(pal.weak, |a| pal.agent(a));
            let name = match ctx.agent {
                Some(stats::Agent::Claude) => "Claude",
                Some(stats::Agent::Codex) => "Codex",
                None => "Agente",
            };
            let skin = ctx.look.map(|l| l.skin);
            if let Some(l) = ctx.look.filter(|l| l.skin == crate::skins::Skin::Pixel) {
                // «Píxel»: burbuja a la izquierda con borde del color de Claude, el muñeco y «CLAUDE» en letra de píxeles.
                let pose = if i == ctx.last { ctx.pose } else { crate::mascot::Pose::Idle };
                let max = ui.available_width() * 0.82;
                let r = ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    ui.set_max_width(max);
                    let r = pixel_frame(pix::CLAUDE_BG, rgb(l.accent)).show(ui, |ui| {
                        ui.vertical(|ui| {
                            pixel_header(ui, ctx, agent_tag(ctx.agent), pose, *at_ms);
                            ui.horizontal(|ui| copy_button(ui, pal, i, text));
                            markdown_body(ui, ctx, i, text, row)
                        })
                        .inner
                    });
                    pixel_corners(ui, r.response.rect, rgb(l.bg), rgb(l.accent));
                    r.inner
                });
                return r.inner;
            }
            let r = Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, ..Default::default() }).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = S1;
                    ui.add(Label::new(glyph("●", SMALL, color)).selectable(false));
                    // «Terminal de siempre»: solo el `●`, como la consola.
                    if skin != Some(crate::skins::Skin::Terminal) {
                        ui.add(Label::new(RichText::new(name).size(SMALL).strong().color(color)).selectable(false));
                    }
                    let at = clock(*at_ms);
                    if !at.is_empty() {
                        ui.add(Label::new(RichText::new(format!("· {at}")).size(SMALL).color(pal.weak)).selectable(false));
                    }
                    if ctx.bubbles {
                        copy_button(ui, pal, i, text);
                    }
                });
                markdown_body(ui, ctx, i, text, row)
            });
            let rect = r.response.rect;
            ui.painter().vline(rect.left() + S1 / 2.0, rect.y_range(), Stroke::new(ACCENT, color));
            r.inner
        }
        // En el chat, el texto de Claude entre herramientas también lleva formato, como en el plugin.
        // «Píxel»: el texto de Claude entre herramientas va en su burbuja, con el borde más oscuro y sin cabecera.
        Item::Note { text, author: None, .. } if ctx.look.is_some_and(|l| l.skin == crate::skins::Skin::Pixel) => {
            let bg = ctx.look.map_or(ctx.theme.background, |l| l.bg);
            let max = ui.available_width() * 0.82;
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                ui.set_max_width(max);
                let r = pixel_frame(pix::CLAUDE_BG, pix::NOTE_BORDER).show(ui, |ui| ui.vertical(|ui| markdown_body(ui, ctx, i, text, row)).inner);
                pixel_corners(ui, r.response.rect, rgb(bg), pix::NOTE_BORDER);
                r.inner
            })
            .inner
        }
        Item::Note { text, author: None, .. } if ctx.bubbles => {
            Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, ..Default::default() }).show(ui, |ui| markdown_body(ui, ctx, i, text, row)).inner
        }
        Item::Note { text, author, .. } => {
            let shown = match author {
                Some(a) => format!("{a} · {text}"),
                None => text.clone(),
            };
            ui.add(Label::new(RichText::new(shown).size(TEXT).color(pal.weak)).wrap());
            None
        }
        Item::Thinking { text } => {
            let can_open = !text.is_empty();
            let shown = open.contains(&i);
            let clicked = tool_box(ui, ctx, |ui| line_row(ui, ctx, true, "Pensó", "", None, can_open.then_some(shown), can_open, "")) != Click::None;
            if can_open && clicked {
                toggle(open, i);
            }
            if shown && can_open {
                ui.add(Label::new(RichText::new(text.as_str()).size(SMALL).italics().color(pal.weak)).wrap());
            }
            None
        }
        Item::Interrupted => {
            ui.add(Label::new(RichText::new("Interrumpido por el usuario").size(SMALL).italics().color(pal.weak)).selectable(false));
            None
        }
        Item::Tool { id, name, summary, kind, result, error, edit } => {
            let shown = open.contains(&i);
            // Una edición enseña cuántas líneas añade y quita.
            let summary = match edit {
                Some(e) => format!("{summary}  +{} −{}", e.added, e.removed),
                None => summary.clone(),
            };
            let summary = summary.as_str();
            let (ok, bad) = ctx.marks();
            let mark = match (result, error) {
                (None, _) => (Mark::Pending, pal.weak),
                (Some(_), false) => (Mark::Ok, ok),
                (Some(_), true) => (Mark::Err, bad),
            };
            // Todas las herramientas se despliegan. En una edición y en un subagente, el clic en el nombre abre
            // los cambios o el mapa y solo la flecha despliega.
            let hint = match kind {
                ToolKind::Plain => "",
                ToolKind::Edit => "Abrir los cambios de esta edición",
                ToolKind::Subagent => "Abrir el mapa de agentes",
            };
            let click = tool_box(ui, ctx, |ui| line_row(ui, ctx, false, name, summary, Some(mark), Some(shown), true, hint));
            let mut action = None;
            match (click, kind) {
                (Click::None, _) => {}
                (Click::Row, ToolKind::Plain) | (Click::Arrow, _) => toggle(open, i),
                (Click::Row, ToolKind::Edit) => action = Some(ConvAction::OpenChanges { tool_use_id: id.clone() }),
                (Click::Row, ToolKind::Subagent) => action = Some(ConvAction::AgentMap),
            }
            if shown && let Some(e) = edit.as_deref().filter(|_| !*error) {
                // Desplegada, una edición enseña su cambio.
                Frame::NONE.fill(pal.bar_bg).corner_radius(ctx.radius()).inner_margin(S2 as i8).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let mono = FontId::monospace(SMALL);
                    let mut job = LayoutJob::default();
                    for line in e.diff.lines() {
                        let color = match line.as_bytes().first() {
                            Some(b'+') => ok,
                            Some(b'-') => bad,
                            _ => pal.weak,
                        };
                        job.append(line, 0.0, egui::TextFormat::simple(mono.clone(), color));
                        job.append("\n", 0.0, egui::TextFormat::simple(mono.clone(), color));
                    }
                    job.wrap.break_anywhere = true;
                    ui.add(Label::new(job).wrap());
                });
            } else if shown {
                let body = match result.as_deref() {
                    Some("") => "(sin salida)",
                    Some(r) => r,
                    None => "Sin resultado todavía",
                };
                let color = if *error { bad } else { rgb(fg) };
                Frame::NONE.fill(pal.bar_bg).corner_radius(ctx.radius()).inner_margin(S2 as i8).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.add(Label::new(RichText::new(body).monospace().size(SMALL).color(color)).wrap());
                });
            }
            action
        }
    }
}

fn toggle(open: &mut HashSet<usize>, i: usize) {
    if !open.remove(&i) {
        open.insert(i);
    }
}

/// Resultado de una herramienta. Las fuentes de egui no llegan a `✓` ni a `✗` y `✔` y `✖` salen como un
/// cuadrado: se dibujan con líneas.
#[derive(Clone, Copy)]
pub enum Mark {
    Pending,
    Ok,
    Err,
}

/// Dónde se pulsó una línea de `line_row`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Click {
    None,
    /// En la línea, fuera de la flecha.
    Row,
    /// En la flecha de desplegar (y la marca que la precede).
    Arrow,
}

/// Una línea de una herramienta o del razonamiento: `icon name summary … mark chevron`. Devuelve dónde se pulsó.
/// `chevron`: `Some(abierta)` dibuja `▸` o `▾`. `hover`: texto al pasar el ratón.
/// «Píxel»: cada fila de herramienta (y «pensó» y «Exploró») en su caja, un poco hacia dentro, como el boceto.
/// En las demás skins, la fila sin más.
fn tool_box(ui: &mut egui::Ui, ctx: &Ctx, row: impl FnOnce(&mut egui::Ui) -> Click) -> Click {
    let Some(l) = ctx.look.filter(|l| l.skin == crate::skins::Skin::Pixel) else {
        return row(ui);
    };
    ui.horizontal(|ui| {
        ui.add_space(S3 * 2.0);
        let frame = Frame::NONE.fill(pix::TOOL_BG).stroke(Stroke::new(crate::skins::PIXEL_LINE, pix::TOOL_BORDER)).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8));
        let r = frame.show(ui, row);
        pixel_corners(ui, r.response.rect, rgb(l.bg), pix::TOOL_BORDER);
        r.inner
    })
    .inner
}

#[allow(clippy::too_many_arguments)]
fn line_row(ui: &mut egui::Ui, ctx: &Ctx, weak: bool, name: &str, summary: &str, mark: Option<(Mark, egui::Color32)>, chevron: Option<bool>, clickable: bool, hover: &str) -> Click {
    let (bg, fg) = (ctx.theme.background, ctx.theme.foreground);
    let pal = ctx.pal;
    let h = TEXT * 1.5;
    let sense = if clickable { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), sense);
    if !ui.is_rect_visible(rect) {
        return Click::None;
    }
    let p = ui.painter();
    if resp.hovered() && clickable {
        p.rect_filled(rect, RADIUS, rgb(mix(bg, fg, 0.08)));
    }
    let mid = rect.left_center().y;
    let mut x = rect.left() + S1;
    let text = |p: &egui::Painter, s: &str, font: FontId, color: egui::Color32, x: &mut f32| {
        let g = p.layout_no_wrap(s.to_string(), font, color);
        p.galley(egui::pos2(*x, mid - g.size().y / 2.0), g.clone(), color);
        *x += g.size().x;
    };
    // «Clásico» y «Retro CRT»: sin icono; la marca va delante, como `[ OK ]`, y el nombre en letra monoespaciada (en
    // mayúsculas en «Retro CRT»).
    let retro = ctx.retro();
    let classic = ctx.classic() || retro;
    let name = if retro { name.to_uppercase() } else { name.to_string() };
    let name_color = if weak { pal.weak } else { rgb(fg) };
    let mut mark = mark;
    if classic && let Some((m, color)) = mark.take() {
        let wait = ctx.look.filter(|_| retro).map_or(pal.wait, |l| rgb(l.accent));
        let color = if matches!(m, Mark::Pending) { wait } else { color };
        text(p, tool_mark(m), FontId::monospace(SMALL), color, &mut x);
        x += S2;
    }
    if classic {
        text(p, &format!("{name:<7}"), FontId::monospace(TEXT), name_color, &mut x);
    } else {
        text(p, &name, FontId::proportional(TEXT), name_color, &mut x);
    }
    // De derecha a izquierda: el chevron y la marca, y lo que sobra es para el resumen.
    let mut right = rect.right() - S1;
    // Desde aquí a la derecha cuenta como la flecha: es lo que despliega.
    let mut arrow_from = rect.right();
    if let Some(open) = chevron {
        let g = p.layout_no_wrap(if open { "▾" } else { "▸" }.into(), FontId::monospace(TEXT), pal.weak);
        right -= g.size().x;
        arrow_from = right - S1;
        p.galley(egui::pos2(right, mid - g.size().y / 2.0), g, pal.weak);
        right -= S1;
    }
    if let Some((m, color)) = mark {
        let stroke = Stroke::new(ICON, color);
        let w = SMALL * 0.8;
        right -= w;
        let c = egui::pos2(right + w / 2.0, mid);
        let h = w / 2.0;
        match m {
            Mark::Pending => {
                for dx in [-h, 0.0, h] {
                    p.circle_filled(c + vec2(dx, h * 0.6), LINE, color);
                }
            }
            Mark::Ok => {
                p.add(egui::Shape::line(vec![c + vec2(-h, 0.0), c + vec2(-h * 0.3, h * 0.7), c + vec2(h, -h * 0.7)], stroke));
            }
            Mark::Err => {
                p.line_segment([c + vec2(-h * 0.7, -h * 0.7), c + vec2(h * 0.7, h * 0.7)], stroke);
                p.line_segment([c + vec2(-h * 0.7, h * 0.7), c + vec2(h * 0.7, -h * 0.7)], stroke);
            }
        };
        right -= S1;
    }
    if !summary.is_empty() {
        x += S2;
        let mut job = LayoutJob::simple(summary.to_string(), FontId::monospace(SMALL), pal.weak, f32::INFINITY);
        job.wrap.max_width = (right - x).max(0.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let g = ui.fonts_mut(|f| f.layout_job(job));
        p.galley(egui::pos2(x, mid - g.size().y / 2.0), g, pal.weak);
    }
    let resp = if clickable { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    if !hover.is_empty() {
        resp.clone().on_hover_text(hover);
    }
    if !resp.clicked() {
        return Click::None;
    }
    match resp.interact_pointer_pos() {
        Some(pos) if pos.x >= arrow_from => Click::Arrow,
        _ => Click::Row,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La caché de imágenes no guarda más de `THUMBS_MAX` texturas: suelta las más antiguas.
    #[test]
    fn la_cache_de_imagenes_suelta_las_mas_antiguas() {
        let ctx = egui::Context::default();
        let mut cache = ImageCache::default();
        for n in 0..THUMBS_MAX + 5 {
            let tex = ctx.load_texture("t", egui::ColorImage::new([1, 1], vec![egui::Color32::RED]), Default::default());
            cache.insert(format!("/img/{n}.png").into(), Some(tex));
        }
        assert_eq!((cache.slots.len(), cache.order.len()), (THUMBS_MAX, THUMBS_MAX));
        assert!(!cache.slots.contains_key(std::path::Path::new("/img/0.png")), "la primera se suelta");
        assert!(cache.slots.contains_key(std::path::Path::new(&format!("/img/{}.png", THUMBS_MAX + 4))));
    }

    /// Ampliar una imagen la lee en el hilo de la caché, no en el de la interfaz.
    #[test]
    fn ampliar_una_imagen_la_lee_en_el_hilo() {
        let path = std::env::temp_dir().join(format!("oxido-zoom-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(40, 20, image::Rgba([1, 2, 3, 255])).save(&path).unwrap();
        let ctx = egui::Context::default();
        let mut cache = ImageCache::default();
        cache.request(&path, Some(16));
        let t = std::time::Instant::now();
        while !cache.has_zoom() && t.elapsed() < std::time::Duration::from_secs(10) {
            cache.collect(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = std::fs::remove_file(&path);
        assert_eq!(cache.zoom.map(|t| t.resolution()), Some([16, 8]), "reducida al lado máximo");
    }

    /// Un `!` lanzado mientras se lee el historial sale detrás del historial, no arriba del todo.
    #[test]
    fn un_bang_antes_del_historial_va_detras() {
        let mut view = ConversationView::detached("s".into(), "t".into());
        let state = Default::default();
        view.runs.push(RunRow { before: view.item_count(), cmd: "ls".into(), shared: false, state, open: true });
        let items = vec![Item::Reply { text: "uno".into(), at_ms: 0 }, Item::Reply { text: "dos".into(), at_ms: 0 }];
        view.push(Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() });
        assert_eq!(view.runs[0].before, 2);
        view.push(Update { appended: vec![Item::Reply { text: "tres".into(), at_ms: 0 }], ..Default::default() });
        assert_eq!(view.runs[0].before, 2, "lo que llega después va detrás del comando");
    }

    /// Un pensamiento sin texto (Claude Code no guarda el texto) no ocupa sitio: no tendría nada que abrir.
    #[test]
    fn el_pensamiento_vacio_no_se_pinta() {
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let mut view = ConversationView::detached("s".into(), "t".into());
        let items = vec![Item::Reply { text: "uno".into(), at_ms: 0 }, Item::Thinking { text: String::new() }, Item::Thinking { text: "plan".into() }];
        view.push(Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() });
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                view.ui(ui, &theme, &pal, Vec2::ZERO);
            });
            out.textures_delta.clear();
        }
        assert_eq!(view.rows[1].h, 0.0);
        assert!(view.rows[2].h > 0.0, "con texto sí se pinta");
    }

    /// Con la lista al final, las filas sin alto del final se pintan aunque empiecen en el borde de abajo (también con el
    /// error de redondeo de egui): detrás va el mensaje recién enviado. Antes no salía hasta que Claude lo devolvía.
    #[test]
    fn las_filas_sin_alto_del_final_se_pintan() {
        let offsets = [0.0, 100.0, 200.0, 200.0];
        assert_eq!(rows_in_view(&offsets, 0.0, 200.0), 0..3);
        assert_eq!(rows_in_view(&offsets, 0.0, 199.9998), 0..3);
        assert_eq!(rows_in_view(&offsets, 0.0, 150.0), 0..2, "sin el final a la vista, nada cambia");
    }

    /// Arrastrar una selección por debajo de la lista la desplaza hacia abajo, y la selección sigue viva aunque la
    /// fila donde empezó ya no se vea.
    #[test]
    fn arrastrar_bajo_la_lista_la_desplaza() {
        use egui::{Event, OutputCommand, PointerButton, Pos2, RawInput, Rect};
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let mut view = ConversationView::detached("s".into(), "t".into());
        let items = (0..40).map(|n| Item::Reply { text: format!("respuesta {n} ").repeat(30), at_ms: 0 }).collect();
        view.push(Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() });
        let ctx = egui::Context::default();
        let frame = |view: &mut ConversationView, events: Vec<Event>, keys: Vec2| -> Option<String> {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 800.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                // La lista ocupa los 600 puntos de arriba; el ratón puede quedar debajo sin salir de la ventana.
                let list = egui::UiBuilder::new().max_rect(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 600.0)));
                ui.scope_builder(list, |ui| view.ui(ui, &theme, &pal, keys));
            });
            out.textures_delta.clear();
            out.platform_output.commands.into_iter().find_map(|c| match c {
                OutputCommand::CopyText(t) => Some(t),
                _ => None,
            })
        };
        // Subir hasta arriba como con la rueda: así la lista deja de seguir el final.
        for _ in 0..4 {
            frame(&mut view, vec![], vec2(0.0, 1e6));
        }
        let (from, below) = (Pos2::new(40.0, 40.0), Pos2::new(120.0, 700.0));
        let press = Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Default::default() };
        frame(&mut view, vec![Event::PointerMoved(from), press], Vec2::ZERO);
        frame(&mut view, vec![Event::PointerMoved(below)], Vec2::ZERO);
        // El ratón se queda quieto bajo la lista: sin eventos nuevos, los frames que pide la propia vista.
        for _ in 0..120 {
            frame(&mut view, vec![], Vec2::ZERO);
        }
        assert!(view.first_visible > 0, "la lista no se desplazó: primera fila {}", view.first_visible);
        let copied = frame(&mut view, vec![Event::Copy], Vec2::ZERO).expect("la selección sigue viva");
        // El clic cae a mitad de «respuesta 0»; la selección llega hasta las filas que han subido a la vista.
        assert!(copied.starts_with("uesta 0 "), "la selección empieza donde empezó: {}", &copied[..40.min(copied.len())]);
        assert!(copied.contains(&format!("respuesta {} ", view.first_visible + 1)), "la selección llega hasta la vista");
    }

    /// Arrastrar para seleccionar mientras la lista se desplaza una fila (llega texto, egui sigue al cursor): la
    /// selección sigue viva si la fila donde empezó se sigue viendo.
    #[test]
    fn la_seleccion_sobrevive_si_la_lista_se_desplaza() {
        use egui::{Event, OutputCommand, PointerButton, Pos2, RawInput, Rect};
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        let mut view = ConversationView::detached("s".into(), "t".into());
        let items = (0..40).map(|n| Item::Reply { text: format!("respuesta {n} ").repeat(30), at_ms: 0 }).collect();
        view.push(Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() });
        let ctx = egui::Context::default();
        // Cada frame fija la primera fila visible en `top`, como si la lista se hubiera desplazado hasta ella, y
        // devuelve el texto copiado si `events` trae `Event::Copy`.
        let frame = |view: &mut ConversationView, top: usize, events: Vec<Event>| -> Option<String> {
            view.jump_to = Some(top);
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 800.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                view.ui(ui, &theme, &pal, Vec2::ZERO);
            });
            out.textures_delta.clear();
            assert_eq!(view.first_visible, top);
            out.platform_output.commands.into_iter().find_map(|c| match c {
                OutputCommand::CopyText(t) => Some(t),
                _ => None,
            })
        };
        for _ in 0..4 {
            frame(&mut view, 10, vec![]);
        }
        // Pulsar en la fila 10 y arrastrar hasta la 11, con el botón pulsado.
        let (from, to) = (Pos2::new(40.0, 40.0), Pos2::new(120.0, 200.0));
        let press = Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Default::default() };
        frame(&mut view, 10, vec![Event::PointerMoved(from), press]);
        frame(&mut view, 10, vec![Event::PointerMoved(to)]);
        let before = frame(&mut view, 10, vec![Event::PointerMoved(to), Event::Copy]).expect("el arrastre selecciona texto");
        // La lista sube una fila con el botón aún pulsado: la primera fila pintada pasa a ser la 9, y la 10 y la 11
        // siguen a la vista.
        frame(&mut view, 9, vec![Event::PointerMoved(to)]);
        let moved = frame(&mut view, 9, vec![Event::PointerMoved(to), Event::Copy]);
        assert!(moved.as_deref().is_some_and(|m| m.starts_with(&before[..20])), "la selección empieza donde empezó: {moved:?}");
    }

    #[test]
    fn final_de_cada_turno() {
        let items = vec![
            Item::User { text: "a".into(), at_ms: 1_000 },
            Item::Reply { text: "b".into(), at_ms: 19_000 },
            Item::User { text: "c".into(), at_ms: 30_000 },
            Item::Reply { text: "d".into(), at_ms: 71_000 },
        ];
        let none = HashSet::new();
        assert_eq!(turn_ends(&items, &none, false), vec![(1, 18)]);
        assert_eq!(turn_ends(&items, &none, true), vec![(1, 18), (3, 41)]);
    }

    #[test]
    fn los_items_ocultos_no_tocan_los_turnos() {
        // Turno 1 (0-1); `/usage` oculto (2-3) mucho después; turno 2 (4-5).
        let items = vec![
            Item::User { text: "a".into(), at_ms: 1_000 },
            Item::Reply { text: "b".into(), at_ms: 19_000 },
            Item::User { text: "/usage".into(), at_ms: 1_800_000 },
            Item::Reply { text: "uso".into(), at_ms: 1_801_000 },
            Item::User { text: "c".into(), at_ms: 1_900_000 },
            Item::Reply { text: "d".into(), at_ms: 1_920_000 },
        ];
        let hidden: HashSet<usize> = [2, 3].into();
        assert_eq!(turn_ends(&items, &hidden, true), vec![(1, 18), (5, 20)]);
        // La respuesta oculta tras el último ítem visible no alarga el turno ni mueve su final.
        let hidden: HashSet<usize> = [3].into();
        assert_eq!(turn_ends(&items[..4], &hidden, true), vec![(1, 18), (2, 0)]);
    }

    #[test]
    fn cabecera_de_claude_una_vez_por_turno() {
        let note = |t: &str| Item::Note { text: t.into(), author: None, at_ms: 0 };
        let tool = Item::Tool { id: "t".into(), name: "Read".into(), summary: String::new(), kind: ToolKind::Plain, result: None, error: false, edit: None };
        let items = vec![
            Item::User { text: "a".into(), at_ms: 0 },
            note("primero"),
            tool.clone(),
            Item::Reply { text: "final".into(), at_ms: 0 },
            Item::User { text: "b".into(), at_ms: 0 },
            tool,
            Item::Reply { text: "otro".into(), at_ms: 0 },
        ];
        let heads: Vec<bool> = (0..items.len()).map(|i| first_claude_text(&items, i)).collect();
        assert_eq!(heads, [false, true, false, false, false, false, true]);
    }

    #[test]
    fn marcas_de_herramienta() {
        assert_eq!(tool_mark(Mark::Ok), "[ OK ]");
        assert_eq!(tool_mark(Mark::Pending), "[ .. ]");
        assert_eq!(tool_mark(Mark::Err), "[FAIL]");
    }

    fn user() -> Item {
        Item::User { text: "u".into(), at_ms: 0 }
    }
    fn reply() -> Item {
        Item::Reply { text: "r".into(), at_ms: 0 }
    }

    #[test]
    fn solo_se_abren_urls_web_y_rutas_que_existen() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize().unwrap();
        let file = repo.join("Cargo.toml").display().to_string();
        assert!(matches!(link_action("https://example.com", false), Some(ConvAction::OpenUrl(_))));
        assert!(matches!(link_action(&format!("{file}:3"), false), Some(ConvAction::OpenFile(_, Some(3)))), "clic o Ctrl+clic: el visor");
        assert!(matches!(link_action(&file, true), Some(ConvAction::ShowInFolder(_))), "Shift+clic: su carpeta");
        // Enlaces de Markdown que escribe el modelo: nunca llegan a `xdg-open` ni al gestor de ficheros.
        for bad in ["-rf", "javascript:alert(1)", "smb://servidor/x", "file:///etc/passwd", "relativo/Cargo.toml", "/no/existe/nada.rs"] {
            assert!(link_action(bad, false).is_none(), "{bad}");
        }
    }

    #[test]
    fn rutas_de_un_mensaje_como_enlaces() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut blocks = markdown::parse("mira crates/oxido/src/app.rs:10 y `crates/oxido/Cargo.toml` o https://example.com");
        link_paths(&mut blocks, &repo);
        let Block::Para(spans) = &blocks[0] else { panic!("{blocks:?}") };
        let links: Vec<_> = spans.iter().filter_map(|s| Some((s.text.as_str(), s.link.as_deref()?))).collect();
        assert_eq!(links.len(), 2, "solo las dos rutas; una URL suelta no es una ruta: {spans:?}");
        assert_eq!(links[0].0, "crates/oxido/src/app.rs:10");
        assert!(links[0].1.ends_with("src/app.rs:10"), "con la línea: {}", links[0].1);
        assert!(links[1].1.ends_with("oxido/Cargo.toml"), "también en código");
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "mira crates/oxido/src/app.rs:10 y crates/oxido/Cargo.toml o https://example.com", "no se pierde texto");
    }

    #[test]
    fn imagenes_de_un_mensaje() {
        let dir = std::env::temp_dir().join(format!("oxido-imgs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("a.png");
        std::fs::write(&png, "x").unwrap();
        let text = format!("hola ![imagen]({}) y {} y [x](https://example.com/b.png)", png.display(), dir.join("no-existe.png").display());
        let mut blocks = markdown::parse(&text);
        link_paths(&mut blocks, &dir);
        assert_eq!(image_paths(&blocks), std::slice::from_ref(&png), "solo las imágenes que existen, sin repetir y sin URLs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mensaje_fijo_arriba() {
        let items = [user(), reply(), user()];
        let o = offsets(&[100.0, 100.0, 100.0]);
        assert_eq!(pinned(&items, &o, 150.0), Some(0), "el mensaje del turno ya no se ve");
        assert_eq!(pinned(&items, &o, 0.0), None, "se ve entero");
        assert_eq!(pinned(&items, &o, 50.0), None, "aún se ve una parte");
        assert_eq!(pinned(&items, &o, 250.0), None, "el mensaje del segundo turno empieza a verse arriba");
        assert_eq!(pinned(&items, &o, 300.0), Some(2));
        assert_eq!(pinned(&items, &o, 200.0), None, "tras saltar al mensaje 2 queda arriba del todo: se ve, no se fija el anterior");
        assert_eq!(pinned(&items, &o, 100.0), Some(0));
    }

    #[test]
    fn saltos_con_alt_desde_lo_que_se_ve() {
        let mut v = ConversationView::detached("s".into(), String::new());
        v.push(Update { appended: vec![user(), reply(), user(), reply()], ..Default::default() });
        v.offsets = offsets(&[100.0, 100.0, 100.0, 100.0]);
        (v.first_visible, v.scroll_top) = (2, 200.0);
        v.jump_user(false);
        assert_eq!(v.jump_to, None, "el mensaje 2 está arriba del todo y no hay otro después");
        v.jump_user(true);
        assert_eq!(v.jump_to.take(), Some(0));
        (v.first_visible, v.scroll_top) = (2, 250.0);
        v.jump_user(true);
        assert_eq!(v.jump_to.take(), Some(2), "el mensaje 2 está a medias: Alt+↑ sube a su principio");
        (v.first_visible, v.scroll_top) = (0, 0.0);
        v.jump_user(false);
        assert_eq!(v.jump_to.take(), Some(2), "no se salta el siguiente");
    }

    /// Pinta la vista en un egui sin ventana de 400×300 puntos y devuelve el desplazamiento.
    fn frame(ctx: &egui::Context, v: &mut ConversationView) -> f32 {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))), ..Default::default() };
        let theme = Theme::default();
        let pal = crate::themes::palette(&theme);
        let mut out = ctx.run_ui(input, |ui| {
            v.ui(ui, &theme, &pal, Vec2::ZERO);
        });
        out.textures_delta.clear();
        v.scroll_top
    }

    /// Clic en (`x`, `y`) con `modifiers` sobre un mensaje que es solo `text`, en un egui sin ventana. Devuelve la
    /// acción del frame en que se suelta el botón.
    fn click_message(text: &str, modifiers: egui::Modifiers) -> Option<ConvAction> {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let pal = crate::themes::palette(&theme);
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut row = new_row(&Item::Reply { text: text.into(), at_ms: 0 }, 400.0);
        let pos = egui::pos2(6.0, 8.0);
        let press = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers };
        let mut action = None;
        for events in [vec![egui::Event::ModifiersChanged(modifiers), egui::Event::PointerMoved(pos)], vec![press(true)], vec![press(false)], vec![]] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let c = Ctx { theme: &theme, pal: &pal, agent: None, bubbles: true, cwd: Some(&repo), look: None, images: None, pose: crate::mascot::Pose::Idle, character: ("", ""), last: 0, time: 0.0 };
                if let Some(a) = markdown_body(ui, &c, 0, text, &mut row) {
                    action = Some(a);
                }
            });
            out.textures_delta.clear();
        }
        action
    }

    #[test]
    fn shift_clic_en_una_ruta_abre_su_carpeta() {
        let text = "crates/oxido/Cargo.toml";
        assert!(matches!(click_message(text, egui::Modifiers::NONE), Some(ConvAction::OpenFile(..))), "clic: el visor");
        assert!(matches!(click_message(text, egui::Modifiers::SHIFT), Some(ConvAction::ShowInFolder(_))), "Shift+clic: su carpeta");
    }

    #[test]
    fn un_salto_pedido_antes_del_transcript_espera_a_los_items() {
        let ctx = egui::Context::default();
        let mut v = ConversationView::detached("s".into(), String::new());
        v.bubbles = true;
        v.jump_to_item(2);
        frame(&ctx, &mut v);
        assert_eq!(v.jump_to, Some(2), "sin ítems, el salto espera");
        let long = "línea\n".repeat(30);
        let items: Vec<Item> = (0..20).map(|k| if k % 2 == 0 { Item::User { text: format!("pregunta {k}"), at_ms: 0 } } else { Item::Reply { text: long.clone(), at_ms: 0 } }).collect();
        v.push(Update { appended: items, ..Default::default() });
        for _ in 0..6 {
            frame(&ctx, &mut v);
        }
        assert_eq!(v.jump_to, None);
        assert!((v.scroll_top - v.offsets[2]).abs() < 1.0, "en el mensaje 2 ({}), no al final: {}", v.offsets[2], v.scroll_top);
    }

    #[test]
    fn saltar_desde_el_final_sube_de_verdad() {
        let ctx = egui::Context::default();
        let mut v = ConversationView::detached("s".into(), String::new());
        v.bubbles = true;
        let long = "línea\n".repeat(30);
        let items: Vec<Item> = (0..6).map(|k| if k % 2 == 0 { Item::User { text: format!("pregunta {k}"), at_ms: 0 } } else { Item::Reply { text: long.clone(), at_ms: 0 } }).collect();
        v.push(Update { appended: items, ..Default::default() });
        // Unos frames para medir las filas y quedar pegada al final.
        for _ in 0..6 {
            frame(&ctx, &mut v);
        }
        let bottom = v.scroll_top;
        assert!(bottom > 0.0 && v.at_end, "la vista empieza al final");
        v.jump_to = Some(2);
        frame(&ctx, &mut v);
        frame(&ctx, &mut v);
        assert!((v.scroll_top - v.offsets[2]).abs() < 1.0, "sube al mensaje 2 ({}) y no vuelve al final ({bottom}): {}", v.offsets[2], v.scroll_top);
    }

    #[test]
    fn alt_tras_clear_no_se_sale_de_la_lista() {
        let mut v = ConversationView::detached("s".into(), String::new());
        v.push(Update { appended: vec![user(), reply(), user()], ..Default::default() });
        v.offsets = offsets(&[100.0, 100.0, 100.0]);
        (v.first_visible, v.scroll_top) = (2, 200.0);
        v.clear();
        v.jump_user(false);
        v.jump_user(true);
        assert_eq!(v.jump_to, None);
    }

    #[test]
    fn saltos_entre_mensajes_del_usuario() {
        let items = [user(), reply(), user(), reply()];
        assert_eq!(user_jump(&items, 3, true), Some(2));
        assert_eq!(user_jump(&items, 2, true), Some(0));
        assert_eq!(user_jump(&items, 0, true), None);
        assert_eq!(user_jump(&items, 0, false), Some(2));
        assert_eq!(user_jump(&items, 2, false), None);
    }

    #[test]
    fn push_sin_hilo() {
        use crate::conversation::Update;
        let mut v = ConversationView::detached("s".into(), String::new());
        v.push(Update { appended: vec![Item::User { text: "hola".into(), at_ms: 1 }], ..Default::default() });
        v.push(Update { changed: vec![(0, Item::User { text: "hola!".into(), at_ms: 1 })], ..Default::default() });
        assert_eq!(v.items(), [Item::User { text: "hola!".into(), at_ms: 1 }]);
        v.clear();
        assert!(v.items().is_empty());
    }

    #[test]
    fn filas_visibles() {
        let o = offsets(&[10.0, 50.0, 10.0, 30.0]);
        assert_eq!(o, [0.0, 10.0, 60.0, 70.0, 100.0]);
        assert_eq!(crate::sidebar::visible(&o, 20.0, 70.0), 1..3);
    }

    #[test]
    fn pegado_al_final() {
        use crate::themes::scale::S2;
        assert!(follows(700.0, 1000.0, 300.0));
        assert!(follows(1000.0 - 300.0 - S2, 1000.0, 300.0));
        assert!(!follows(1000.0 - 300.0 - S2 - 1.0, 1000.0, 300.0));
        // Contenido más corto que la vista: siempre se ve el final.
        assert!(follows(0.0, 100.0, 300.0));
    }
}
