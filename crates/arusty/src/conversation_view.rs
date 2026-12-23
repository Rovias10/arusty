//! Modo «Conversación» del visor: pinta los `Item` de una sesión (`conversation.rs`) con un estilo por parte.
//! Solo se maquetan las filas visibles; la altura de cada una se mide al pintarla (antes, se estima) y las
//! posiciones se recalculan solo cuando cambia alguna altura. Los textos en Markdown se parsean al pintar la
//! fila por primera vez y se guardan.

use std::collections::HashSet;
use std::ops::Range;

use egui::text::LayoutJob;
use egui::{Align2, CursorIcon, FontId, Frame, Label, RichText, ScrollArea, Sense, Stroke, Vec2, vec2};

use crate::answers::{self, Answer};
use crate::config::Theme;
use crate::chat_view::chat_margin;
use crate::conversation::{self, Feed, Item, ToolKind, Update};
use crate::markdown::{self, Block};
use crate::mascot::Mood;
use crate::pixel_balloon::{self, Balloon, FEET, TAIL_Y, Tail};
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
    /// «Abrir en el Lienzo» de una maqueta: si es un SVG y su texto.
    OpenMockup(bool, String),
    /// Una parada de un recorrido: por cuál se empieza, su texto y cuándo se escribió.
    Tour { stop: usize, text: String, at_ms: u64 },
    /// Se señaló algo de un mensaje (un nodo, una barra, una celda…): el chat lo cita en su cuadro.
    Quote(String),
    /// «Sí», «No» u «Otra cosa» en un punto numerado de la última respuesta: el chat lo escribe en su cuadro.
    Answer(u64, Answer),
}

/// Una maqueta se ve viva sin pedirlo. Apagado hasta acabar de revisar su jaula: sale el código con «Verla viva».
const AUTORUN: bool = cfg!(test);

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
    /// Lo señalado en el Lienzo, si el mensaje es de eso; se calcula con `blocks`.
    told: Vec<crate::lienzo_marks::Told>,
    /// Puntos numerados que preguntan (`answers::questions`): su bloque y su número. Se calculan con `blocks`.
    questions: Vec<(usize, u64)>,
    /// La cara del muñeco (`mascot::mood`); `None` hasta pintar la fila.
    mood: Option<crate::mascot::Mood>,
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
    /// Notas al margen (chat), cada una tras su mensaje, y la barra que sale al marcar texto de Claude.
    pub margin: crate::margin::Margin,
    pub bar: chat_margin::Bar,
    /// Alto de `pending` y `draft` en el último frame que se pintó.
    draft_h: f32,
    /// Chat: el mensaje del usuario del turno queda fijo arriba al bajar, hay «Exploró» y línea de fin de turno; los
    /// mensajes del usuario van en burbuja a la derecha si `Look::user_right` (hoy solo «Píxel»).
    pub bubbles: bool,
    /// El chat tiene un turno en curso: el último turno no se da por acabado (`turn_ends`).
    pub busy: bool,
    /// Lo contestado por puntos en el cuadro del chat (`answers::given`), para marcar los botones de la última respuesta.
    pub given: Vec<(u64, Answer)>,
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

/// Lo que se hizo en un turno: segundos entre tu mensaje y la última respuesta, herramientas y líneas cambiadas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Done {
    pub secs: u64,
    pub tools: usize,
    pub added: u32,
    pub removed: u32,
}

/// El resumen del turno que acaba en el ítem `i`; `None` si `i` no es el último ítem visible de un turno acabado
/// (`last_closed`, como en `turn_ends`). Solo recorre ese turno.
pub fn turn_done(items: &[Item], hidden: &HashSet<usize>, i: usize, last_closed: bool) -> Option<Done> {
    let next = (i + 1..items.len()).find(|j| !hidden.contains(j));
    if matches!(items.get(i)?, Item::User { .. }) || !next.map_or(last_closed, |j| matches!(items[j], Item::User { .. })) {
        return None;
    }
    let mut done = Done::default();
    let mut end = 0;
    for j in (0..=i).rev().filter(|j| !hidden.contains(j)) {
        match &items[j] {
            Item::User { at_ms, .. } => {
                if *at_ms > 0 {
                    done.secs = end.max(*at_ms).saturating_sub(*at_ms) / 1000;
                }
                return Some(done);
            }
            Item::Reply { at_ms, .. } | Item::Note { at_ms, .. } => end = end.max(*at_ms),
            Item::Tool { edit, .. } => {
                done.tools += 1;
                if let Some(e) = edit {
                    done.added += e.added;
                    done.removed += e.removed;
                }
            }
            _ => {}
        }
    }
    None
}

/// Cómo se une una fila de «Píxel» con sus vecinas visibles: `above` y `below`, si también son de Claude y del mismo
/// turno (el hilo de puntos sigue); `joined_above` y `joined_below`, si las dos son herramientas (van en el mismo panel).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Links {
    above: bool,
    below: bool,
    joined_above: bool,
    joined_below: bool,
}

/// Una herramienta o un pensamiento: «Píxel» pinta las seguidas en un solo panel.
fn is_step(item: &Item) -> bool {
    matches!(item, Item::Tool { .. } | Item::Thinking { .. })
}

/// Los `Links` del ítem `i`. `shown`: el ítem ocupa sitio. `tail`: detrás del último hay texto de Claude a medias.
fn links(items: &[Item], shown: impl Fn(usize) -> bool, i: usize, tail: bool) -> Links {
    let above = (0..i).rev().find(|&j| shown(j)).map(|j| &items[j]);
    let below = (i + 1..items.len()).find(|&j| shown(j)).map(|j| &items[j]);
    let claude = |it: Option<&Item>| it.is_some_and(|it| !matches!(it, Item::User { .. }));
    let step = |it: Option<&Item>| is_step(&items[i]) && it.is_some_and(is_step);
    Links { above: claude(above), below: claude(below) || (below.is_none() && tail), joined_above: step(above), joined_below: step(below) }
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
    items.get(i).is_some_and(text) && !items[..i].iter().rev().take_while(|it| !matches!(it, Item::User { .. } | Item::Steer { .. })).any(text)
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
        Item::User { .. } | Item::Steer { .. } | Item::Reply { .. } => line + wrapped * line + S2 * 3.0,
        Item::Note { .. } => wrapped * line + S2,
        Item::Tool { .. } | Item::Thinking { .. } | Item::Interrupted => line + S2,
    }
}

fn size_of(item: &Item) -> (usize, usize) {
    let text = match item {
        Item::User { text, .. } | Item::Steer { text, .. } | Item::Reply { text, .. } | Item::Note { text, .. } | Item::Thinking { text } => text,
        Item::Tool { .. } | Item::Interrupted => return (1, 0),
    };
    (text.bytes().filter(|&b| b == b'\n').count() + 1, text.len())
}

fn new_row(item: &Item, width: f32) -> Row {
    let (lines, len) = size_of(item);
    Row { h: estimate(item, lines, len, width), measured: false, lines, len, blocks: None, images: vec![], told: vec![], questions: vec![], mood: None }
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

    /// Lo que se ha dicho y tocado desde el último mensaje del usuario, para saber de qué se habló: textos y resúmenes de las
    /// herramientas, 20.000 caracteres como mucho.
    pub fn last_turn_text(&self) -> String {
        let from = self.items.iter().rposition(|i| matches!(i, Item::User { .. })).unwrap_or(0);
        let mut out = String::new();
        for i in &self.items[from..] {
            if let Item::User { text, .. } | Item::Steer { text, .. } | Item::Reply { text, .. } | Item::Note { text, .. } | Item::Tool { summary: text, .. } = i {
                out.extend(text.chars().take(20_000_usize.saturating_sub(out.len())));
                out.push(' ');
            }
        }
        out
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
            margin: Default::default(),
            bar: Default::default(),
            draft_h: 0.0,
            bubbles: false,
            busy: false,
            given: vec![],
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
            Item::User { text, .. } | Item::Steer { text, .. } | Item::Reply { text, .. } | Item::Note { text, .. } => Some(text),
            _ => None,
        }
    }

    pub fn set_session(&mut self, session: String) {
        self.session = session;
    }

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
                (r.blocks, r.mood) = (None, None);
                r.measured = false;
            }
        }
        self.rows.extend(self.items[before..].iter().map(|i| new_row(i, self.width)));
        if first {
            self.runs.iter_mut().for_each(|r| r.before = self.items.len());
            self.margin.notes.iter_mut().for_each(|n| n.after = self.items.len().saturating_sub(1));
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
            (r.blocks, r.mood) = (None, None);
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
        if self.items.is_empty() && self.draft.is_empty() && self.pending.is_empty() && self.runs.is_empty() && self.margin.notes.is_empty() {
            let text = match (self.loaded, self.found, self.feed.is_none()) {
                (false, ..) => "Cargando…",
                (true, _, true) => "Escribe un mensaje para empezar",
                (true, false, false) => "Esta sesión aún no tiene transcript",
                (true, true, false) => "Aún no hay mensajes en esta sesión",
            };
            match self.look.filter(|l| self.bubbles && l.skin.is_pixel()) {
                Some(l) if l.skin == crate::skins::Skin::Cosmic => welcome(ui, &l, (&self.character.0, &self.character.1), text),
                Some(l) => greeting(ui, &l, (&self.character.0, &self.character.1), text),
                None => {
                    ui.weak(text);
                }
            }
            return None;
        }
        self.refresh_offsets();
        // Con un salto en curso no se pega al final: al crecer la lista (filas recién medidas), egui bajaría al final.
        let stick = self.jump_to.is_none() && self.settle.is_none() && self.margin.reveal.is_none();
        let mut area = ScrollArea::vertical().id_salt("visor-conversacion").auto_shrink(false).stick_to_bottom(stick);
        if std::mem::take(&mut self.to_end) {
            area = area.vertical_scroll_offset((self.offsets[self.items.len()] - ui.available_height()).max(0.0));
        } else if let Some(after) = self.margin.reveal.and_then(|id| self.margin.notes.iter().find(|n| n.id == id)).map(|n| n.after) {
            // La nota va al final de su fila; al pintarla, `notes_ui` acaba de ajustar el desplazamiento.
            area = area.vertical_scroll_offset((self.offsets[(after + 1).min(self.items.len())] - ui.available_height()).max(0.0));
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
        let (pose, time) = (self.pose, ui.input(|i| i.time));
        let character = (self.character.0.as_str(), self.character.1.as_str());
        let Self { items, rows, offsets, open, draft, pending, runs, margin, bar, draft_h, first_visible, groups, open_groups, hidden, sel_anchor, .. } = self;
        let mut toggled = None;
        // La última respuesta, sin turno en marcha ni mensaje enviado detrás: sus preguntas numeradas llevan botones.
        let open_reply = bubbles && !self.busy && pending.is_empty() && draft.is_empty();
        let ask = items.iter().rposition(|i| open_reply && matches!(i, Item::Reply { .. } | Item::User { .. })).filter(|&i| matches!(items[i], Item::Reply { .. })).map(|i| (i, self.given.as_slice()));
        let closed = !self.busy || !pending.is_empty();
        let last = items.iter().rposition(|i| matches!(i, Item::Reply { .. }));
        // «Clásico» y «Retro CRT»: una línea tras el último ítem de cada turno acabado.
        let ends = if bubbles && look.is_some_and(|l| matches!(l.skin, crate::skins::Skin::Clasico | crate::skins::Skin::Retro)) { turn_ends(items, hidden, closed) } else { vec![] };
        // Las notas al margen solo salen en el chat, que siempre tiene skin.
        let aside = look.as_ref().filter(|_| bubbles).map(|l| (theme, pal, l));
        let rewrite = if margin.offered() && !self.busy && draft.is_empty() && pending.is_empty() { chat_margin::last_reply(items, hidden) } else { None };
        let out = area.show_viewport(ui, |ui, viewport| {
            if keys != Vec2::ZERO {
                ui.scroll_with_delta_animation(keys, egui::style::ScrollAnimation::none());
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            let range = rows_in_view(offsets, viewport.min.y, viewport.max.y);
            *first_visible = range.start;
            // Antes de `follow_selection`, que quita el recorte mientras se marca texto.
            let list = ui.clip_rect();
            if margin.offered() {
                bar.track(ui, offsets, items);
            }
            let (range, opened) = crate::sidebar::follow_selection(ui, sel_anchor, |y| crate::sidebar::row_at(offsets, y), range);
            ui.add_space(offsets[range.start]);
            for i in range.clone() {
                let top = ui.cursor().min.y;
                let ctx = Ctx { theme, pal, agent, bubbles, cwd, look, images, pose, character, time, ask, last, items };
                // Cada fila con un id fijo por ítem: egui guarda la selección de texto por el id de cada etiqueta, y
                // los ids automáticos (también los de `push_id`) dependen de qué fila se pinta primero, que cambia al
                // desplazar la lista. Con ellos, la selección saltaba de fila o se borraba al arrastrar.
                let row = egui::UiBuilder::new().scope_id(ui.scope_id().with(("fila", i)));
                let pixel = look.filter(|l| bubbles && l.skin.is_pixel());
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
                    if pixel.is_some() && !matches!(items[i], Item::User { .. }) {
                        let head = group.filter(|g| g.start == i && !hidden.contains(&i));
                        if folded && head.is_none() {
                            return;
                        }
                        let shown = |j: usize| {
                            let g = groups.partition_point(|g| g.start <= j).checked_sub(1).map(|k| &groups[k]).filter(|g| g.contains(&j));
                            !hidden.contains(&j) && !matches!(&items[j], Item::Thinking { text } if text.is_empty()) && g.is_none_or(|g| g.start == j || open_groups.contains(&g.start))
                        };
                        let l = links(items, shown, i, !draft.is_empty());
                        // El último ítem visible de un grupo plegado es su cabecera, pero el turno acaba en el último de verdad.
                        let end = if folded { group.map_or(i, |g| g.end - 1) } else { i };
                        let done = if l.below { None } else { turn_done(items, hidden, end, closed) };
                        let kind = match &items[i] {
                            it if is_step(it) => RowKind::Step,
                            Item::Steer { .. } => RowKind::Yours,
                            _ => RowKind::Text,
                        };
                        claude_row(ui, &ctx, kind, l, done, |ui| {
                            if let Some(g) = head {
                                let label = format!("{} lecturas y búsquedas", g.len());
                                let busy = g.clone().any(|j| matches!(&items[j], Item::Tool { result: None, .. }));
                                let mark = if busy { (Mark::Pending, pal.wait) } else { (Mark::Ok, pal.ok) };
                                if step_row(ui, &ctx, ("Exploró", "Exploró", &label), None, Some(mark), Some(!folded), "") != Click::None {
                                    toggled = Some(g.clone());
                                }
                            }
                            if !folded && let Some(a) = paint_row(ui, &ctx, i, &items[i], first_claude_text(items, i), &mut rows[i], open) {
                                action = Some(a);
                            }
                            if let Some(parts) = aside {
                                action = aside_ui(ui, parts, margin, list, &items[i], i, rewrite).or(action.take());
                            }
                        });
                        return;
                    }
                    if let Some(g) = group.filter(|g| g.start == i && !hidden.contains(&i)) {
                        let label = format!("{} lecturas y búsquedas", g.len());
                        if line_row(ui, &ctx, false, "Exploró", &label, None, Some(!folded), true, "") != Click::None {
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
                    if let Some(parts) = aside {
                        action = aside_ui(ui, parts, margin, list, &items[i], i, rewrite).or(action.take());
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
            let tail_runs = runs.iter().any(|r| r.before >= items.len()) || margin.notes.iter().any(|n| n.after >= items.len());
            if draft.is_empty() && pending.is_empty() && !tail_runs {
                *draft_h = 0.0;
            } else if range.end == items.len() {
                let before = *draft_h;
                let top = ui.cursor().min.y;
                let ctx = Ctx { theme, pal, agent, bubbles, cwd, look, images, pose, character, time, ask, last, items };
                for run in runs.iter_mut().filter(|r| r.before >= items.len()) {
                    paint_run(ui, &ctx, run);
                }
                // Una pregunta al margen en un chat sin mensajes.
                if let Some(url) = aside.and_then(|parts| chat_margin::notes_ui(ui, parts, margin, list, |after| after >= items.len())) {
                    action = link_action(&url, false);
                }
                for text in pending.iter() {
                    paint_pending(ui, &ctx, text);
                }
                if !draft.is_empty() {
                    let above = pending.is_empty() && items.last().is_some_and(|it| !matches!(it, Item::User { .. }));
                    paint_draft(ui, &ctx, draft, above);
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
        if let Some(zone) = self.images.borrow_mut().zoom_ui(ui.ctx()) {
            action = Some(ConvAction::Quote(zone));
        }
        // El clic que quita un texto marcado o cierra su barra no cita lo que tenga debajo.
        if self.bar.dismissed && matches!(action, Some(ConvAction::Quote(_))) {
            action = None;
        }
        if let Some(parts) = self.look.as_ref().filter(|_| self.bubbles).map(|l| (theme, pal, l)) {
            self.bar.ui(ui, parts, out.inner_rect, &mut self.margin);
            chat_margin::unseen_ui(ui, parts, out.inner_rect, if self.unseen && !self.at_end { S3 * 3.0 } else { 0.0 }, &mut self.margin);
        }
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

    /// La contestación al margen que acaba de llegar («Dibújalo»): sus maquetas, recorridos y marcas funcionan como en una respuesta.
    pub fn live_note(&mut self, id: u64) {
        let Some(cwd) = self.cwd.as_deref().filter(|_| self.bubbles) else { return };
        let turn = self.margin.notes.iter_mut().find(|n| n.id == id).and_then(|n| n.turns.last_mut());
        if let Some(Ok(a)) = turn.and_then(|t| t.answer.as_mut()) {
            in_chat(&mut a.blocks, cwd, crate::live::now_ms(), &self.items);
        }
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
        let pixel = self.look.is_some_and(|l| l.skin.is_pixel());
        let cosmic = self.look.is_some_and(|l| l.skin == crate::skins::Skin::Cosmic);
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
                    Frame::NONE.inner_margin(egui::Margin::symmetric(S2 as i8, if pix::flat() { S1 + 3.0 } else { S2 } as i8))
                } else if retro.is_some() {
                    Frame::NONE.fill(crate::skins::retro::PIN_BG).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8))
                } else {
                    Frame::NONE.fill(pal.bar_bg).stroke(Stroke::new(LINE, pal.border)).corner_radius(if self.look.is_some_and(|l| l.skin == crate::skins::Skin::Clasico) { 0.0 } else { RADIUS }).inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8))
                };
                let bg = ui.painter().add(egui::Shape::Noop);
                let shown = frame.show(ui, |ui| {
                    ui.set_width((list.width() - S2 * 2.0 - if pixel && !pix::flat() { crate::skins::PIXEL_SHADOW } else { 0.0 }).max(0.0));
                    if pixel && pix::flat() {
                        ui.add(Label::new(RichText::new(format!("Tú: {first}")).size(SMALL).color(pal.weak)).truncate().selectable(false));
                        return;
                    }
                    if pixel {
                        ui.horizontal(|ui| {
                            let w = crate::pixel_font::width("TÚ", crate::skins::PIXEL_PX);
                            let (r, _) = ui.allocate_exact_size(vec2(w, SMALL + S1), Sense::hover());
                            crate::pixel_art::text_in(ui.painter(), r, r.left(), "TÚ", if cosmic { pix::TITLE } else { egui::Color32::WHITE }, None);
                            ui.add(Label::new(RichText::new(&first).monospace().size(SMALL).color(egui::Color32::WHITE)).truncate().selectable(false));
                        });
                        return;
                    }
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
                if pixel {
                    ui.painter().set(bg, crate::skins::pixel_box(shown.response.rect, pix::PIN_BG, pix::USER_BORDER, !pix::flat()));
                }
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
    /// Pose del muñeco del turno en curso (skin «Píxel») y la hora de egui.
    pose: crate::mascot::Pose,
    character: (&'a str, &'a str),
    time: f64,
    /// La respuesta que lleva botones en sus preguntas numeradas y lo ya contestado.
    ask: Option<(usize, &'a [(u64, Answer)])>,
    /// La última respuesta: en «Píxel», la única cuyo muñeco se mueve.
    last: Option<usize>,
    /// Todos los mensajes: un bloque `marcas` habla de una imagen de los de antes.
    items: &'a [Item],
}

/// Una imagen leída en el hilo de `ImageCache`: su ruta, el tamaño de verdad si es la ampliada y la imagen (`None` si no se pudo leer).
type Loaded = (std::path::PathBuf, Option<[u32; 2]>, Option<egui::ColorImage>);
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
    zoom: Option<Zoom>,
}

/// La imagen ampliada: de qué fichero es, su tamaño en píxeles y dónde empezó la zona que se está marcando.
struct Zoom {
    tex: egui::TextureHandle,
    path: std::path::PathBuf,
    full: [u32; 2],
    from: Option<egui::Pos2>,
}

/// La zona de la imagen entre dos puntos de la pantalla, en píxeles del fichero: `x,y` de cada esquina. `None` si es tan pequeña que
/// fue un clic con temblor.
fn zone(a: egui::Pos2, b: egui::Pos2, shown: egui::Rect, full: [u32; 2]) -> Option<[u32; 4]> {
    let r = egui::Rect::from_two_pos(a, b).intersect(shown);
    if r.width() < 6.0 || r.height() < 6.0 || !shown.is_positive() {
        return None;
    }
    let px = |v: f32, from: f32, size: f32, n: u32| (((v - from) / size * n as f32).round() as u32).min(n);
    let (x, y) = (|v| px(v, shown.left(), shown.width(), full[0]), |v| px(v, shown.top(), shown.height(), full[1]));
    Some([x(r.left()), y(r.top()), x(r.right()), y(r.bottom())])
}

/// `path` entera, reducida para caber en `max` píxeles de lado (la imagen ampliada), y su tamaño de verdad.
fn zoom_image(path: &std::path::Path, max: u32) -> Option<(egui::ColorImage, [u32; 2])> {
    let img = image::open(path).ok()?;
    let full = [img.width(), img.height()];
    let (w, h) = crate::attach::fit_within(img.width(), img.height(), max);
    let img = if (w, h) == (img.width(), img.height()) { img } else { img.resize(w, h, image::imageops::FilterType::Triangle) };
    let rgba = img.to_rgba8();
    Some((egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()), full))
}

impl ImageCache {
    /// Pide `path` al hilo lector (lo arranca la primera vez): su miniatura o, con `zoom`, la imagen para ampliar.
    fn request(&mut self, path: &std::path::Path, zoom: Option<u32>) {
        let wake = self.wake.clone();
        let (tx, _) = self.worker.get_or_insert_with(|| {
            let (req_tx, req_rx) = std::sync::mpsc::channel::<Request>();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("arusty-imagenes".into())
                .spawn(move || {
                    for (p, zoom) in req_rx {
                        let read = match zoom {
                            Some(max) => match zoom_image(&p, max) {
                                Some((img, full)) => (p, Some(full), Some(img)),
                                None => (p, Some([0, 0]), None),
                            },
                            None => {
                                let thumb = crate::attach::load_image_file(&p).map(|i| i.thumb);
                                (p, None, thumb)
                            }
                        };
                        if tx.send(read).is_err() {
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
            if let Some(full) = zoom {
                self.zoom = img.map(|i| Zoom { tex: ctx.load_texture("imagen-ampliada", i, egui::TextureOptions::LINEAR), path: p, full, from: None });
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
        self.zoom = Some(Zoom { tex, path: "/tmp/x.png".into(), full: [800, 600], from: None });
    }

    #[cfg(test)]
    pub fn has_zoom(&self) -> bool {
        self.zoom.is_some()
    }

    /// Cierra la imagen ampliada (`Esc`). `false` si no había ninguna.
    pub fn close_zoom(&mut self) -> bool {
        self.zoom.take().is_some()
    }

    /// La imagen ampliada, en una ventana sobre todo. Clic o Esc la cierran; arrastrar marca una zona, que se devuelve para citarla.
    fn zoom_ui(&mut self, ctx: &egui::Context) -> Option<String> {
        self.collect(ctx);
        let z = self.zoom.as_mut()?;
        let max = ctx.content_rect().size() * 0.85;
        let r = egui::Modal::new(egui::Id::unique("imagen-del-chat")).show(ctx, |ui| {
            let r = ui.add(egui::Image::new(&z.tex).max_size(max).sense(Sense::click_and_drag())).on_hover_cursor(CursorIcon::Crosshair);
            ui.add(Label::new(RichText::new("Arrastra para señalar una zona · un clic o Esc la cierra").size(SMALL)).selectable(false));
            if r.drag_started() {
                z.from = ui.input(|i| i.pointer.press_origin());
            }
            let end = z.from.zip(r.interact_pointer_pos());
            if let Some((a, b)) = end {
                let zone = egui::Rect::from_two_pos(a, b).intersect(r.rect);
                // Claro por dentro y oscuro por fuera: se ve sobre cualquier imagen.
                ui.painter().rect_stroke(zone, 0.0, Stroke::new(4.0, egui::Color32::BLACK), egui::StrokeKind::Outside);
                ui.painter().rect_stroke(zone, 0.0, Stroke::new(2.0, egui::Color32::WHITE), egui::StrokeKind::Outside);
            }
            let marked = if r.drag_stopped() { end.and_then(|(a, b)| zone(a, b, r.rect, z.full)) } else { None };
            if r.drag_stopped() {
                z.from = None;
            }
            (r.clicked(), marked)
        });
        let (clicked, marked) = r.inner;
        let quote = marked.map(|[x, y, x2, y2]| format!("la zona de {x},{y} a {x2},{y2} (de {}×{} píxeles) de {}", z.full[0], z.full[1], z.path.display()));
        if clicked || quote.is_some() || r.response.should_close() {
            self.zoom = None;
        }
        quote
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

    /// El chat con la skin «Cosmic»: hilo de puntos, retratos y placas.
    fn cosmic(&self) -> bool {
        self.pixel().is_some_and(|l| l.skin == crate::skins::Skin::Cosmic)
    }

    /// El `Look` del chat con la skin «Píxel» o «Cosmic».
    fn pixel(&self) -> Option<crate::skins::Look> {
        self.look.filter(|l| self.bubbles && l.skin.is_pixel())
    }

    /// Radio de los recuadros de la lista: recto en «Clásico», «Retro CRT» y «Píxel».
    fn radius(&self) -> f32 {
        if self.classic() || self.retro() || self.pixel().is_some() { 0.0 } else { RADIUS }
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
            // Solo lo que escribe Claude: un `html vivo` que pega el usuario es texto.
            if let (Some(Item::Reply { at_ms, .. }), true) = (ctx.items.get(i), ctx.bubbles) {
                in_chat(&mut blocks, cwd, *at_ms, &ctx.items[..i]);
            }
        }
        row.images = image_paths(&blocks);
        // Lo señalado en el Lienzo: una tarjeta, y debajo solo los datos de la página, plegados.
        if let Some((list, data)) = crate::lienzo_marks::told(text) {
            blocks = markdown::parse(data);
            row.told = list;
        }
        row.questions = answers::questions(&blocks);
        row.blocks = Some(blocks);
    }
    let Some(blocks) = &row.blocks else { return None };
    let mut link = None;
    let mut answer = None;
    let pixel = ctx.pixel().is_some();
    if !row.told.is_empty() {
        told_ui(ui, ctx, &row.told, &row.images);
    }
    for (b, block) in blocks.iter().enumerate() {
        let id = i << 16 | b & 0xffff;
        if pixel {
            link = pixel_block(ui, ctx, id, block).or(link);
            // También tras el último, si detrás van los botones de su pregunta.
            if b + 1 < blocks.len() || ctx.ask.is_some_and(|a| a.0 == i) && row.questions.iter().any(|q| q.0 == b) {
                ui.add_space(S2);
            }
        } else {
            // Un bloque de código lleva aire arriba y abajo: si no, el párrafo siguiente se pega a su fondo.
            let code = matches!(block, Block::Code { .. } | Block::Tree { .. } | Block::Chat(_) | Block::Notice { .. });
            if code {
                ui.add_space(S1);
            }
            // La separación entre bloques va dentro de `block_ui`; el identificador de las tablas no se repite entre filas.
            let skin = ctx.look.map(|l| l.skin);
            link = block_ui(ui, id, block, None, TEXT, ctx.theme, true, skin).or(link);
            ui.add_space(if code { S2 } else { S1 });
        }
        if let Some((_, given)) = ctx.ask.filter(|a| a.0 == i)
            && let Some(&(_, n)) = row.questions.iter().find(|q| q.0 == b)
        {
            let on = given.iter().find(|g| g.0 == n).map(|g| g.1);
            answer = answer_buttons(ui, ctx, on).map(|a| ConvAction::Answer(n, a)).or(answer);
        }
    }
    // En el chat, las imágenes del mensaje van debajo, en miniatura; clic las amplía.
    if let Some(cache) = ctx.images.filter(|_| !row.images.is_empty() && row.told.is_empty()) {
        ui.horizontal_wrapped(|ui| {
            for path in &row.images {
                cache.borrow_mut().thumb_ui(ui, path, ctx.pal);
            }
        });
        ui.add_space(S1);
    }
    if answer.is_some() {
        return answer;
    }
    let link = link?;
    let shift = ui.input(|i| i.modifiers.shift);
    // Diagnóstico (`ARUSTY_DEBUG_LIVE`, lo pone `scripts/probar.sh`): qué enlace y si llegó el Shift.
    if std::env::var_os("ARUSTY_DEBUG_LIVE").is_some() {
        eprintln!("chat: clic en el enlace {link:?} con shift={shift}");
    }
    link_action(&link, shift)
}

/// «Sí», «No» y «Otra cosa» bajo una pregunta numerada, con lo ya elegido (`on`) marcado. Devuelve el pulsado.
fn answer_buttons(ui: &mut egui::Ui, ctx: &Ctx, on: Option<Answer>) -> Option<Answer> {
    let skin = ctx.look.map(|l| l.skin);
    let (ok, bad) = if skin.is_some_and(crate::skins::Skin::is_pixel) { (pix::YES, pix::NO) } else { ctx.marks() };
    let mut out = None;
    ui.horizontal(|ui| {
        // Bajo el texto del punto, no bajo su número.
        ui.add_space(if skin == Some(crate::skins::Skin::PixelNew) { ITEM_COLUMN } else { TEXT * 2.4 });
        ui.spacing_mut().item_spacing.x = S2;
        for (label, a, tint) in [("Sí", Answer::Yes, Some(ok)), ("No", Answer::No, Some(bad)), ("Otra cosa", Answer::Other, None)] {
            if crate::viewer::small_button(ui, label, label, SMALL, ctx.theme, skin, tint, on == Some(a)).clicked() {
                out = Some(a);
            }
        }
    });
    ui.add_space(S2);
    out
}

/// Un bloque de Markdown en «Píxel» y «Cosmic»: los títulos (en «Cosmic», en su color y los dos primeros niveles con una raya de
/// puntos debajo) y las casillas de las tareas a la vista.
fn pixel_block(ui: &mut egui::Ui, ctx: &Ctx, id: usize, block: &Block) -> Option<String> {
    let arr = |c: egui::Color32| [c.r(), c.g(), c.b()];
    let skin = ctx.look.map(|l| l.skin);
    let mut theme = ctx.theme.clone();
    match block {
        Block::Heading(level, _) => {
            if ctx.cosmic() {
                theme.foreground = arr(pix::TITLE);
            }
            let link = block_ui(ui, id, block, None, TEXT, &theme, true, skin);
            if *level <= 2 && ctx.cosmic() {
                let y = (ui.min_rect().bottom() + S1).round();
                let (left, right) = (ui.max_rect().left().round(), ui.min_rect().right());
                ui.add_space(S1 + 2.0);
                let mut c = crate::pixel_art::Canvas::default();
                dots_h(&mut c, left, right, y, pix::NOTE_BORDER);
                c.paint(ui.painter());
            }
            link
        }
        // Una tarea: la casilla, del color de los bordes y sin apagar (egui la pinta desactivada).
        Block::Item { marker, .. } if ctx.cosmic() && matches!(marker.as_str(), "☐" | "☑") => {
            ui.scope(|ui| {
                let v = ui.visuals_mut();
                v.disabled_alpha = 1.0;
                v.widgets.inactive.bg_fill = pix::tool_border();
                v.widgets.inactive.corner_radius = egui::CornerRadius::ZERO;
                v.widgets.inactive.fg_stroke = Stroke::new(crate::skins::PIXEL_BORDER, pix::GOOD);
                v.widgets.noninteractive.bg_fill = pix::tool_border();
                block_ui(ui, id, block, None, TEXT, &theme, true, skin)
            })
            .inner
        }
        _ => block_ui(ui, id, block, None, TEXT, &theme, true, skin),
    }
}

/// Columna de la viñeta, la casilla o el número de un punto de lista de «Píxel»: el texto empieza siempre a la misma distancia.
const ITEM_COLUMN: f32 = 28.0;

/// Un punto de lista de «Píxel»: viñeta cuadrada (hueca en los niveles de dentro), casilla con su ✓ o número, todos acabados en
/// la misma vertical y a la altura de la primera línea. Devuelve el enlace pulsado.
pub(crate) fn pixel_item(ui: &mut egui::Ui, depth: u8, marker: &str, spans: &[markdown::Span], size: f32, theme: &Theme) -> Option<String> {
    use crate::pixel_art as art;
    let line = crate::skins::line_height(ui, size).unwrap_or(size * 1.4);
    let color = rgb(mix(theme.foreground, theme.background, 0.25));
    let done = marker == "☑";
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(depth as f32 * ITEM_COLUMN * 0.8);
        let number = (!matches!(marker, "☐" | "☑" | "•")).then(|| ui.painter().layout_no_wrap(marker.to_string(), FontId::monospace(size), color));
        let column = number.as_ref().map_or(ITEM_COLUMN, |g| ITEM_COLUMN.max((g.size().x + S1).ceil()));
        let (rect, _) = ui.allocate_exact_size(vec2(column, line), Sense::hover());
        let (right, mid) = (rect.right() - S2, rect.center().y);
        let mut c = art::Canvas::default();
        match number {
            Some(g) => { ui.painter().galley(egui::pos2(rect.right() - S1 - g.size().x, mid - g.size().y / 2.0).round(), g, color); }
            None if marker == "•" => {
                let r = art::snap(egui::Rect::from_center_size(egui::pos2(right - 5.0, mid), egui::Vec2::splat(if depth == 0 { 6.0 } else { 8.0 })));
                if depth == 0 { c.rect(r.left(), r.top(), r.width(), r.height(), color) } else { art::ring(&mut c, r, &[0.0], [Some(color); 4]) }
            }
            None => {
                let r = art::snap(egui::Rect::from_center_size(egui::pos2(right - 8.0, mid), egui::Vec2::splat(16.0)));
                let (fill, border) = if done { (pix::YES, pix::GOOD) } else { (pix::INK, pix::INPUT_BORDER) };
                art::boxed(&mut c, r, fill, border, art::Level::Low);
                if done {
                    art::icon(&mut c, r.center(), art::TICK, egui::Color32::WHITE);
                }
            }
        }
        c.paint(ui.painter());
        // Lo ya hecho se lee menos que lo que falta.
        let faded = done.then(|| Theme { foreground: mix(theme.foreground, theme.background, 0.25), ..theme.clone() });
        ui.vertical(|ui| crate::viewer::spans_ui(ui, spans, size, false, true, faded.as_ref().unwrap_or(theme))).inner
    })
    .inner
}

/// La flecha de desplegar de «Píxel» en una línea de texto de `size` puntos.
pub(crate) fn pixel_chevron(ui: &mut egui::Ui, open: bool, size: f32, color: egui::Color32) -> egui::Response {
    let h = crate::skins::line_height(ui, size).unwrap_or(size * 1.3);
    let (r, resp) = ui.allocate_exact_size(vec2(12.0, h), Sense::click());
    let mut c = crate::pixel_art::Canvas::default();
    crate::pixel_art::chevron(&mut c, r.center(), open, color);
    c.paint(ui.painter());
    resp
}

/// Una raya de puntos de lado a lado, entre dos secciones de «Píxel».
pub(crate) fn pixel_rule(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), S2), Sense::hover());
    let mut c = crate::pixel_art::Canvas::default();
    dots_h(&mut c, r.left(), r.right(), r.center().y - 1.0, pix::INPUT_BORDER);
    c.paint(ui.painter());
}

/// Un hueco hundido a todo el ancho, como el de un bloque de código, con `add` dentro.
pub(crate) fn pixel_inset<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let bg = ui.painter().add(egui::Shape::Noop);
    let r = Frame::NONE.inner_margin(egui::Margin::symmetric(S2 as i8 + 2, S2 as i8)).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        add(ui)
    });
    ui.painter().set(bg, crate::skins::pixel_box(r.response.rect, pix::INK, pix::tool_border(), false));
    r.inner
}

/// Lo que va bajo el ítem `i` en el chat: los botones de reescribir, si es la última respuesta (`rewrite`), y sus notas al
/// margen.
fn aside_ui(ui: &mut egui::Ui, parts: (&Theme, &Palette, &crate::skins::Look), margin: &mut crate::margin::Margin, list: egui::Rect, item: &Item, i: usize, rewrite: Option<usize>) -> Option<ConvAction> {
    if let (true, Item::Reply { text, .. }) = (rewrite == Some(i), item) {
        chat_margin::rewrite_ui(ui, parts, margin, i, text);
    }
    chat_margin::notes_ui(ui, parts, margin, list, |after| after == i).and_then(|url| link_action(&url, false))
}

/// Raya de puntos horizontal de «Píxel», de `left` a `right`.
pub(crate) fn dots_h(c: &mut crate::pixel_art::Canvas, left: f32, right: f32, y: f32, color: egui::Color32) {
    let mut x = left.round();
    while x + 2.0 <= right {
        c.rect(x, y.round(), 2.0, 2.0, color);
        x += 6.0;
    }
}

/// Qué hace un clic en un enlace de un mensaje. Las URLs `http(s)` van al navegador. Lo demás solo se acepta como
/// ruta (las de `link_paths`: absoluta, que existe, con `:línea` opcional): clic o `Ctrl+clic` la abre en el visor,
/// como en la terminal, y `Shift+clic` abre su carpeta con el fichero seleccionado. Un enlace de Markdown que escribe el modelo (`-rf`, `smb://…`, `javascript:…`) no hace nada.
fn link_action(url: &str, shift: bool) -> Option<ConvAction> {
    if let Some((what, with)) = crate::figure::ordered(url) {
        return match what {
            "lienzo" => with.split_once(' ').map(|(kind, text)| ConvAction::OpenMockup(kind == "svg", text.to_string())),
            "recorrido" => {
                let (stop, rest) = with.split_once(' ')?;
                let (at, text) = rest.split_once(' ')?;
                Some(ConvAction::Tour { stop: stop.parse().ok()?, text: text.to_string(), at_ms: at.parse().ok()? })
            }
            _ => None,
        };
    }
    if let Some(what) = crate::figure::cited(url) {
        return Some(ConvAction::Quote(what.to_string()));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(ConvAction::OpenUrl(url.to_string()));
    }
    let (path, line) = match url.rsplit_once(':') {
        Some((p, n)) if n.parse::<u32>().is_ok() => (p, n.parse().ok()),
        _ => (url, None),
    };
    let path = std::path::Path::new(path);
    if !path.is_absolute() || !crate::plataforma::may_check_on_disk(path) || !path.exists() {
        return None;
    }
    let path = path.to_path_buf();
    Some(if shift { ConvAction::ShowInFolder(path) } else { ConvAction::OpenFile(path, line) })
}

/// Los bloques de una respuesta que necesitan algo del chat (`markdown::InChat`). `before`: los mensajes de antes.
pub(crate) fn in_chat(blocks: &mut [Block], cwd: &std::path::Path, at_ms: u64, before: &[Item]) {
    use crate::markdown::InChat;
    let shown = || before.iter().filter_map(|i| if let Item::User { text, .. } | Item::Steer { text, .. } = i { Some(crate::callouts::images_in(text)) } else { None }).flatten().collect();
    for b in blocks {
        match b {
            Block::Details { blocks, .. } | Block::Notice { blocks, .. } => in_chat(blocks, cwd, at_ms, before),
            Block::Code { lang, text } => {
                let html = lang.eq_ignore_ascii_case("html");
                let kind = crate::figure::kind(lang);
                if text.len() > crate::mockup::MAX_BYTES || !html && !crate::figure::in_chat(lang) {
                    continue;
                }
                let text = std::mem::take(text);
                *b = Block::Chat(match kind {
                    Some("recorrido") => InChat::Tour { text, at_ms },
                    Some("marcas") => InChat::Marks { text, cwd: cwd.to_path_buf(), shown: shown() },
                    kind => InChat::Mockup { text, svg: kind == Some("dibujo"), runs: kind.is_some() && AUTORUN },
                });
            }
            _ => {}
        }
    }
}

/// Convierte en enlaces las rutas de fichero que existen (`links::paths_in`): el enlace es la ruta absoluta, con
/// `:línea` si la traía. Se hace una vez por mensaje, al parsearlo.
fn link_paths(blocks: &mut [Block], cwd: &std::path::Path) {
    let home = std::env::home_dir().map(std::path::PathBuf::into_os_string).map(std::path::PathBuf::from).unwrap_or_default();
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
            // El título no: un clic en él pliega y despliega.
            Block::Details { blocks, .. } => link_paths(blocks, cwd),
            Block::Notice { title, blocks, .. } => {
                split(title);
                link_paths(blocks, cwd);
            }
            Block::Code { lang, text } if crate::figure::kind(lang) == Some("ficheros") => {
                let files = crate::blocks::tree_links(text, cwd);
                *b = Block::Tree { text: std::mem::take(text), files };
            }
            Block::Code { .. } | Block::Tree { .. } | Block::Chat(_) | Block::Rule => {}
        }
    }
}

/// Lo señalado en el Lienzo: de cada cosa, su número, lo que pidió el usuario, su recorte y de dónde sale.
fn told_ui(ui: &mut egui::Ui, ctx: &Ctx, list: &[crate::lienzo_marks::Told], images: &[std::path::PathBuf]) {
    let fg = rgb(ctx.theme.foreground);
    let weak = crate::pixel_art::blend(fg, rgb(ctx.theme.background), 0.3);
    let mut images = images.iter().peekable();
    let title = if list.len() == 1 { "Señalado en el Lienzo".to_string() } else { format!("{} cosas señaladas en el Lienzo", list.len()) };
    ui.add(Label::new(RichText::new(title).size(SMALL).color(weak)).wrap());
    ui.add_space(S1);
    for (i, t) in list.iter().enumerate() {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = S2;
            let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(crate::lienzo_draw::BADGE), Sense::hover());
            match &ctx.look {
                Some(l) => crate::lienzo_draw::badge(ui.painter(), l, r.shrink(1.0), i + 1, false, false),
                None => drop(ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, i + 1, egui::FontId::monospace(TEXT), fg)),
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = S1;
                // Sin nada escrito, el recorte habla solo.
                if !t.note.is_empty() {
                    ui.add(Label::new(RichText::new(&t.note).size(TEXT).line_height(Some(LINE_H)).color(fg)).wrap());
                }
                if let (Some(cache), Some(path)) = (ctx.images, images.next_if(|_| t.crop)) {
                    cache.borrow_mut().thumb_ui(ui, path, ctx.pal);
                }
                let from = if t.place.is_empty() { &t.name } else { &t.place };
                ui.add(Label::new(RichText::new(from).monospace().size(SMALL).color(weak)).truncate()).on_hover_text(&t.name);
            });
        });
        ui.add_space(S2);
    }
}

/// Rutas de las imágenes (PNG o JPEG que existen) enlazadas en un mensaje ya parseado: `![…](ruta)` o una ruta
/// suelta (`link_paths`). El chat pinta su miniatura debajo del mensaje.
fn image_paths(blocks: &[Block]) -> Vec<std::path::PathBuf> {
    let mut out: Vec<std::path::PathBuf> = vec![];
    // Las de dentro de un `<details>` salen también debajo del mensaje, detrás de las demás.
    let mut inner = vec![];
    let mut add = |spans: &[markdown::Span]| {
        for link in spans.iter().filter_map(|s| s.link.as_deref()) {
            // `link_paths` deja `ruta:línea`; una imagen no tiene línea.
            let path = std::path::Path::new(link.rsplit_once(':').filter(|(_, n)| n.parse::<u32>().is_ok()).map_or(link, |(p, _)| p));
            if path.is_absolute() && crate::attach::image_media(path).is_some() && crate::plataforma::may_check_on_disk(path) && path.exists() && !out.iter().any(|o| o == path) {
                out.push(path.to_path_buf());
            }
        }
    };
    for b in blocks {
        match b {
            Block::Heading(_, spans) | Block::Para(spans) | Block::Quote(spans) | Block::Item { spans, .. } => add(spans),
            Block::Table { header, rows } => header.iter().chain(rows.iter().flatten()).for_each(|c| add(c)),
            Block::Details { blocks, .. } | Block::Notice { blocks, .. } => inner.extend(image_paths(blocks)),
            Block::Code { .. } | Block::Tree { .. } | Block::Chat(_) | Block::Rule => {}
        }
    }
    for path in inner {
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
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
    if ctx.pixel().is_some() {
        claude_row(ui, ctx, RowKind::Step, Links::default(), None, |ui| run_ui(ui, ctx, run));
    } else {
        run_ui(ui, ctx, run);
        ui.add_space(S2);
    }
}

fn run_ui(ui: &mut egui::Ui, ctx: &Ctx, run: &mut RunRow) {
    let pal = ctx.pal;
    let Ok(state) = run.state.lock() else { return };
    let (ok, bad) = ctx.marks();
    let mark = match state.code {
        None => (Mark::Pending, pal.weak),
        Some(0) => (Mark::Ok, ok),
        Some(_) => (Mark::Err, bad),
    };
    let who = if run.shared { "fish · Claude lo verá" } else { "fish · solo tú" };
    let click = if ctx.pixel().is_some() {
        step_row(ui, ctx, ("fish", who, &run.cmd), None, Some(mark), Some(run.open), "")
    } else {
        line_row(ui, ctx, false, who, &run.cmd, Some(mark), Some(run.open), true, "")
    };
    if run.open {
        Frame::NONE.fill(pal.bar_bg).corner_radius(if ctx.pixel().is_some() { 0.0 } else { RADIUS }).inner_margin(S2 as i8).show(ui, |ui| {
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
    let text = crate::lienzo_marks::brief(text);
    // El de una misión, sin Markdown y sin lo plegado: solo su encargo o por qué sigue.
    let short = crate::missions::shown_plain(text);
    let text = short.as_deref().unwrap_or(text);
    if let Some(l) = ctx.pixel() {
        let add = |ui: &mut egui::Ui, _: &Theme| {
            ui.add(Label::new(RichText::new(text).size(TEXT).line_height((!pix::flat()).then_some(LINE_H)).color(rgb(l.user_fg))).wrap());
        };
        if ctx.cosmic() {
            user_bubble(ui, ctx, &l, text, "enviando…", add);
        } else {
            user_balloon(ui, ctx, &l, Balloon::Unread, text, "enviando…", add);
        }
        return;
    }
    if ctx.retro() {
        retro_head(ui, ctx, "TÚ", 0, true, "enviando…");
        let theme = ctx.user_theme();
        ui.add(Label::new(RichText::new(text).size(TEXT).color(rgb(theme.foreground))).wrap());
        ui.add_space(S2);
        return;
    }
    if ctx.classic() {
        classic_head(ui, ctx, "TÚ", ctx.theme.ansi[3], 0, "enviando…");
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
/// `above`: el último ítem de la lista también es de Claude (en «Píxel», el hilo de puntos sigue).
fn paint_draft(ui: &mut egui::Ui, ctx: &Ctx, text: &str, above: bool) {
    if ctx.pixel().is_some() {
        claude_row(ui, ctx, RowKind::Text, Links { above, ..Default::default() }, None, |ui| {
            let add = |ui: &mut egui::Ui| draft_body(ui, ctx, text);
            if ctx.cosmic() {
                claude_bubble(ui, ctx, 0, ctx.time, Mood::Plain, add);
            } else {
                claude_balloon(ui, ctx, 0, ctx.pose, Mood::Plain, add);
            }
        });
        return;
    }
    if ctx.retro() {
        retro_head(ui, ctx, &format!("{}›", agent_tag(ctx.agent)), 0, false, "");
        draft_body(ui, ctx, text);
        ui.add_space(S2);
        return;
    }
    if ctx.classic() {
        classic_head(ui, ctx, agent_tag(ctx.agent), ctx.look.map_or(ctx.theme.ansi[1], |l| l.accent), 0, &crate::chat_state::model_label(ctx.character.0));
        draft_body(ui, ctx, text);
        ui.add_space(S2);
        return;
    }
    let color = ctx.agent.map_or(ctx.pal.weak, |a| ctx.pal.agent(a));
    let r = Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, ..Default::default() }).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        draft_body(ui, ctx, text);
    });
    ui.painter().vline(r.response.rect.left() + S1 / 2.0, r.response.rect.y_range(), Stroke::new(ACCENT, color));
    ui.add_space(S2);
}

/// Alto del hueco de un dibujo que sigue llegando.
const COMING_H: f32 = 56.0;

/// El texto a medias: sin leer su Markdown, salvo los dibujos ya enteros. Uno que sigue llegando es un hueco de alto fijo: no parpadea
/// ni mueve lo que tiene encima.
fn draft_body(ui: &mut egui::Ui, ctx: &Ctx, text: &str) {
    use crate::figure::Piece;
    let fg = rgb(ctx.theme.foreground);
    let skin = ctx.look.filter(|_| ctx.bubbles).map(|l| l.skin);
    for (k, piece) in crate::figure::pieces(text).into_iter().enumerate() {
        if k > 0 {
            ui.add_space(S2);
        }
        match piece {
            Piece::Text(t) => {
                let t = RichText::new(t).size(TEXT).color(fg);
                ui.add(Label::new(if ctx.pixel().is_some() && !pix::flat() { t.line_height(Some(LINE_H)) } else { t }).wrap());
            }
            Piece::Whole(lang, t) => {
                let block = Block::Code { lang: lang.to_string(), text: t.to_string() };
                ui.push_id(("borrador", k), |ui| block_ui(ui, k, &block, None, TEXT, ctx.theme, true, skin));
            }
            Piece::Coming(name) => {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), COMING_H), Sense::hover());
                let ink = crate::figure::ink(ctx.theme, skin, if ctx.pixel().is_some() { pix::INK } else { rgb(ctx.theme.background) });
                crate::figure::boxed(ui.painter(), &ink, r, ink.bg, ink.border);
                ui.painter().text(r.center(), Align2::CENTER_CENTER, format!("Llega un dibujo: {name}…"), FontId::new(TEXT, egui::TextStyle::Body.resolve(ui.style()).family), ink.weak);
            }
        }
    }
}

/// Ancho mínimo de una burbuja.
const BUBBLE_MIN_W: f32 = S2 * 15.0;

/// Ancho de una burbuja para `text`: el de su línea más larga en una sola fila más los márgenes, como mucho `max`.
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

/// Caja de la skin «Píxel» para un contenido propio: solo el relleno y los márgenes; el borde, la sombra y las esquinas
/// escalonadas los pinta `pixel_corners` con el rectángulo que resulta. `border` va en los dos.
pub(crate) fn pixel_frame(fill: egui::Color32, _border: egui::Color32) -> Frame {
    // El radio deja sin relleno los píxeles que las esquinas de `pixel_art::edges` no cubren.
    Frame::NONE.fill(fill).corner_radius(8.0).inner_margin(egui::Margin::symmetric(S3 as i8 + 2, S2 as i8 + 2))
}

/// Borde con volumen de una caja de `pixel_frame` ya pintada en `rect` (`pixel_art::edges`).
pub(crate) fn pixel_corners(ui: &egui::Ui, rect: egui::Rect, _bg: egui::Color32, border: egui::Color32) {
    let mut c = crate::pixel_art::Canvas::default();
    crate::pixel_art::edges(&mut c, crate::pixel_art::snap(rect), border, crate::pixel_art::Level::Mid);
    c.paint(ui.painter());
}

/// Alto de línea del texto de lectura de «Píxel», también en `viewer::spans_ui` (`skins::line_height`).
pub(crate) const LINE_H: f32 = 20.0;
/// En «Píxel»: la columna del muñeco y del pico de su globo, el ancho de la lista desde el que hay sitio para ella (con menos, el
/// muñeco va dentro del globo) y el píxel del muñeco.
pub(crate) const STAND_COLUMN: f32 = 70.0;
const STAND_NARROW: f32 = 460.0;
const STAND_PX: f32 = 2.0;
/// Alto de la línea fija con tu mensaje (`pinned_line`), más aire.
const PINNED_H: f32 = 40.0;
/// En «Cosmic»: columna del retrato y del hilo de puntos a la izquierda de lo que dice y hace Claude, y la que queda en un panel estrecho,
/// sin retrato. `THREAD`: el centro del hilo.
const COLUMN: f32 = 56.0;
const COLUMN_NARROW: f32 = 22.0;
const NARROW: f32 = 340.0;
const THREAD: f32 = 22.0;
/// Ancho máximo de lo que dice Claude: unas 85 letras por línea.
const READ_W: f32 = 720.0;
/// Alto de la placa del nombre, montada a medias sobre el borde de la burbuja.
const PLATE_H: f32 = 22.0;

/// Qué lleva una fila de `claude_row`.
#[derive(Clone, Copy, PartialEq)]
enum RowKind {
    /// Una herramienta: va en el panel que comparte con las filas vecinas (`Links`).
    Step,
    /// Texto de Claude.
    Text,
    /// Lo que escribiste con el turno en marcha: el hilo pasa de largo, sin nudo.
    Yours,
}

/// Una fila de Claude: a la izquierda, la columna del muñeco («Píxel») o del retrato y el hilo de puntos («Cosmic»); `add` a su
/// derecha y, si el turno acaba ahí, su resumen.
fn claude_row(ui: &mut egui::Ui, ctx: &Ctx, kind: RowKind, l: Links, done: Option<Done>, add: impl FnOnce(&mut egui::Ui)) {
    use crate::pixel_art::{Canvas, Level, boxed};
    let (left, top) = (ui.max_rect().left(), ui.cursor().min.y);
    let cosmic = ctx.cosmic();
    let narrow = ui.available_width() < if cosmic { NARROW } else { STAND_NARROW };
    let flat = pix::flat();
    let (column, x) = match (cosmic, narrow) {
        // «Píxel»: los globos, pegados a la izquierda; las herramientas, un poco hacia dentro.
        _ if flat => (if kind == RowKind::Step { S3 * 2.0 } else { 0.0 }, left),
        (true, true) => (COLUMN_NARROW, left + 8.0),
        (true, false) => (COLUMN, left + THREAD),
        // Las herramientas, un poco más adentro que los globos.
        (false, _) => (if narrow { 0.0 } else { STAND_COLUMN } + if kind == RowKind::Step { S3 } else { 0.0 }, left),
    };
    let x = x.round();
    let (thread, panel) = (ui.painter().add(egui::Shape::Noop), ui.painter().add(egui::Shape::Noop));
    let (step, yours) = (kind == RowKind::Step, kind == RowKind::Yours);
    let margin = egui::Margin { left: column as i8, right: if yours { 0 } else { crate::skins::PIXEL_SHADOW as i8 + 2 }, ..Default::default() };
    let mut end = None;
    Frame::NONE.inner_margin(margin).show(ui, |ui| {
        if !yours {
            // En «Píxel», el globo deja sitio al otro lado: así se ve de quién es.
            let free = if cosmic || step || narrow { 0.0 } else { S3 * 2.0 };
            let w = ui.available_width();
            ui.set_max_width(if !flat { (w - free).min(READ_W) } else if step { w } else { w * 0.82 });
        }
        if step {
            let pad = |joined: bool| if joined { 0 } else { S1 as i8 };
            let r = Frame::NONE.inner_margin(egui::Margin { left: S1 as i8, right: S1 as i8, top: pad(l.joined_above), bottom: pad(l.joined_below) }).show(ui, add);
            // La caja entera sigue por encima y por debajo de la fila; el recorte deja solo la parte de esta.
            let rect = crate::pixel_art::snap(r.response.rect);
            let (up, down) = (if l.joined_above { S3 } else { 0.0 }, if l.joined_below { S3 } else { 0.0 });
            let whole = egui::Rect::from_min_max(rect.min - vec2(0.0, up), rect.max + vec2(0.0, down));
            let clip = egui::Rect::from_min_max(rect.min - vec2(S2, if l.joined_above { 0.0 } else { S2 }), rect.max + vec2(S2, if l.joined_below { 0.0 } else { S2 }));
            let mut c = Canvas::default();
            boxed(&mut c, whole, pix::TOOL_BG, pix::tool_border(), Level::Mid);
            if l.joined_above && !flat {
                dots_h(&mut c, rect.left() + S3, rect.right() - S3, rect.top(), pix::tool_border().gamma_multiply(0.7));
            }
            ui.painter().with_clip_rect(ui.clip_rect().intersect(clip)).set(panel, c.shape());
        } else {
            add(ui);
        }
        // «Píxel» no resume el turno.
        if let Some(d) = done.filter(|_| !flat) {
            ui.add_space(S3);
            end = Some(done_line(ui, d, cosmic));
        }
    });
    let bottom = ui.cursor().min.y;
    if !(l.joined_below || yours && done.is_none()) {
        ui.add_space(if flat { S2 } else if done.is_some() { S3 * 1.5 } else { S3 });
    }
    if !cosmic {
        return;
    }
    // El hilo: puntos a una altura fija del contenido, para que sigan de una fila a otra.
    let node = top + if step { S1 + STEP_H / 2.0 } else { S3 + S2 };
    let from = if l.above { top } else { node };
    let to = match (l.below, end) {
        (true, _) => ui.cursor().min.y,
        (false, Some(y)) => y,
        (false, None) => node.min(bottom),
    };
    let origin = ui.max_rect().top();
    let mut c = Canvas::default();
    // Solo los puntos a la vista: una respuesta larga mide miles de puntos de alto.
    let view = crate::sidebar::view_rect(ui);
    let (from, to) = (from.max(view.top()), to.min(view.bottom()));
    let mut y = origin + ((from - origin) / 6.0).ceil() * 6.0;
    while y < to {
        c.rect(x - 1.0, y.round(), 2.0, 2.0, pix::THREAD);
        y += 6.0;
    }
    // Un nudo donde cuelga cada panel y el resumen, con su ramal.
    let mut knot = |y: f32| {
        let y = y.round();
        c.rect(x - 3.0, y - 1.0, 6.0, 2.0, pix::NOTE_BORDER);
        c.rect(x - 1.0, y - 3.0, 2.0, 6.0, pix::NOTE_BORDER);
        c.rect(x - 1.0, y - 1.0, 2.0, 2.0, pix::TITLE);
        dots_h(&mut c, x + 7.0, left + column - S1, y - 1.0, pix::THREAD);
    };
    if !l.joined_above && !yours {
        knot(node);
    }
    if let Some(y) = end {
        knot(y);
    }
    ui.painter().set(thread, c.shape());
}

/// El resumen de un turno acabado: una ✓, el tiempo, las herramientas y las líneas cambiadas y, con `dots`, una raya de puntos
/// hasta el borde. Devuelve la altura de su centro.
fn done_line(ui: &mut egui::Ui, d: Done, dots: bool) -> f32 {
    use crate::pixel_art::{CHECK, Canvas, Level, boxed, icon};
    let mut job = LayoutJob::default();
    let mut part = |t: String, color| {
        if !t.is_empty() {
            let sep = if t.starts_with('−') && d.added > 0 { " " } else { " · " };
            job.append(if job.text.is_empty() { "" } else { sep }, 0.0, egui::TextFormat::simple(FontId::monospace(SMALL), pix::dim()));
            job.append(&t, 0.0, egui::TextFormat::simple(FontId::monospace(SMALL), color));
        }
    };
    part(took(d.secs), pix::TEXT);
    part(match d.tools {
        0 => String::new(),
        1 => "1 herramienta".into(),
        n => format!("{n} herramientas"),
    }, pix::dim());
    for (n, sign, color) in [(d.added, '+', pix::GOOD), (d.removed, '−', pix::BAD)].into_iter().filter(|c| c.0 > 0) {
        part(format!("{sign}{n}"), color);
    }
    if job.text.is_empty() {
        job.append("hecho", 0.0, egui::TextFormat::simple(FontId::monospace(SMALL), pix::dim()));
    }
    let g = ui.painter().layout_job(job);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), PLATE_H), Sense::hover());
    let plate = egui::Rect::from_min_size(rect.min.round(), vec2((g.size().x + 34.0).round(), PLATE_H));
    let mut c = Canvas::default();
    boxed(&mut c, plate, pix::TOOL_BG, pix::tool_border(), Level::Mid);
    icon(&mut c, plate.left_center() + vec2(15.0, 0.0), CHECK, pix::GOOD);
    if dots {
        dots_h(&mut c, plate.right() + S2, rect.right(), plate.center().y - 1.0, pix::THREAD);
    }
    c.paint(ui.painter());
    ui.painter().galley(egui::pos2(plate.left() + 26.0, plate.center().y - g.size().y / 2.0), g, pix::dim());
    plate.center().y
}

/// «45 s», «2 min 5 s»; vacío si no se sabe.
fn took(secs: u64) -> String {
    match secs {
        0 => String::new(),
        1..=59 => format!("{secs} s"),
        _ if secs.is_multiple_of(60) => format!("{} min", secs / 60),
        _ => format!("{} min {} s", secs / 60, secs % 60),
    }
}

/// Un globo de «Píxel» alrededor de `add`. Devuelve lo que devuelve `add` y el rectángulo del globo.
pub(crate) fn balloon<R>(ui: &mut egui::Ui, kind: Balloon, (fill, border): (egui::Color32, egui::Color32), tail: Tail, add: impl FnOnce(&mut egui::Ui) -> R) -> (R, egui::Rect) {
    let bg = ui.painter().add(egui::Shape::Noop);
    let r = Frame::NONE.inner_margin(kind.margin()).show(ui, |ui| {
        // Con relleno propio, igual al del globo: egui difumina contra él los bordes de una tabla que se desplaza.
        ui.vertical(|ui| Frame::NONE.fill(fill).show(ui, add).inner).inner
    });
    let mut c = crate::pixel_art::Canvas::default();
    let rect = r.response.rect;
    let tail = if let (Tail::Left(_), Balloon::Speech) = (tail, kind) { Tail::Left(stand_y(rect, crate::sidebar::view_rect(ui))) } else { tail };
    pixel_balloon::paint(&mut c, kind, rect, fill, border, tail, ui.clip_rect());
    ui.painter().set(bg, c.shape());
    (r.inner, r.response.rect)
}

/// A qué altura del globo `rect` van el pico y el muñeco: arriba o, si una respuesta larga ha subido y no se ve su principio, lo
/// alto de `view`, bajo tu mensaje fijo. Así siempre se ve quién habla.
fn stand_y(rect: egui::Rect, view: egui::Rect) -> f32 {
    let low = (rect.height() - FEET * 2.0).max(TAIL_Y);
    (view.top() + PINNED_H + TAIL_Y - rect.top()).clamp(TAIL_Y, low).round()
}

/// El globo de una respuesta de «Píxel» (o del texto a medias, `draft`): la cabecera «CLAUDE 03:11» en letra de píxeles y, a su
/// izquierda, el muñeco de pie, al que apunta el pico. Sin sitio (`STAND_NARROW`), el muñeco va en la cabecera.
fn claude_balloon<R>(ui: &mut egui::Ui, ctx: &Ctx, at_ms: u64, pose: crate::mascot::Pose, mood: Mood, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    use crate::mascot;
    use crate::skins::PIXEL_PX;
    let accent = ctx.look.map_or(pix::ACCENT, |l| rgb(l.accent));
    let t = if pose == mascot::Pose::Idle { 0.0 } else { ctx.time };
    if pix::flat() {
        return ui
            .with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                balloon(ui, Balloon::Speech, (pix::CLAUDE_BG, accent), Tail::None, |ui| {
                    flat_header(ui, ctx, pose, t, at_ms);
                    add(ui)
                })
                .0
            })
            .inner;
    }
    ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
        let gutter = ui.max_rect().left() - STAND_COLUMN;
        // Lo que hay a la izquierda del globo queda fuera de la lista si `claude_row` no dejó la columna.
        let stands = !pix::flat() && gutter >= crate::sidebar::view_rect(ui).left() - 1.0;
        let stand = |ui: &egui::Ui, feet: egui::Pos2| {
            let mut c = crate::pixel_art::Canvas::default();
            // Su sombra en el suelo.
            if !pix::flat() {
                c.rect(feet.x - 12.0, feet.y, 24.0, 2.0, pix::OUTLINE);
            }
            mascot::character(&mut c, feet, STAND_PX, false, ctx.character, pose, t);
            // La cara acompaña al mensaje solo quieto: saltando, su signo no iría con él.
            if t == 0.0 && !pix::flat() {
                mascot::character_mood(&mut c, feet, STAND_PX, ctx.character, mood);
            }
            c.paint(ui.painter());
        };
        let (out, rect) = balloon(ui, Balloon::Speech, (pix::CLAUDE_BG, accent), if stands { Tail::Left(TAIL_Y) } else { Tail::None }, |ui| {
            let (name, at) = (agent_tag(ctx.agent), clock(at_ms));
            let w = crate::pixel_font::width(name, PIXEL_PX);
            let label = w + S2 + crate::pixel_font::width("00:00", PIXEL_PX);
            let sprite = vec2(25.0 * STAND_PX + S2, mascot::height(ctx.character.0, ctx.character.1, STAND_PX));
            // En un panel muy estrecho, ni en la cabecera: la ensancharía más que el panel.
            let inside = !stands && ui.available_width() >= sprite.x + label;
            // Con cara, hace falta sitio encima para su signo: el borde del globo pasaría por él.
            let sign = if mood == Mood::Plain || t != 0.0 || pix::flat() { 0.0 } else { mascot::SIGN * STAND_PX };
            let sprite = if inside { sprite + vec2(0.0, sign) } else { Vec2::ZERO };
            let size = vec2(sprite.x + label, sprite.y.max(crate::pixel_font::height(PIXEL_PX)));
            let (head, _) = ui.allocate_exact_size(size, Sense::hover());
            if inside {
                // El eje del cuerpo cae un punto a la derecha del centro de su hueco: a la izquierda sobresale más la pesa.
                stand(ui, (head.left_bottom() + vec2(13.0 * STAND_PX, -2.0)).round());
            }
            let line = head.with_min_y(head.bottom() - crate::pixel_font::height(PIXEL_PX));
            let x = line.left() + sprite.x;
            crate::pixel_art::text_in(ui.painter(), line, x, name, accent, None);
            crate::pixel_art::text_in(ui.painter(), line, x + w + S2, &at, pix::dim(), None);
            ui.add_space(S1 + 2.0);
            add(ui)
        });
        if stands {
            stand(ui, egui::pos2(gutter + 13.0 * STAND_PX, rect.top() + stand_y(rect, crate::sidebar::view_rect(ui)) + FEET).round());
        }
        out
    })
    .inner
}

/// Cabecera de una respuesta de «Píxel»: el muñeco (se mueve si `t` no es 0), el nombre en letra de píxeles y la hora.
fn flat_header(ui: &mut egui::Ui, ctx: &Ctx, pose: crate::mascot::Pose, t: f64, at_ms: u64) {
    use crate::pixel_font::{height, paint, width};
    use crate::skins::PIXEL_PX as PX;
    const SPRITE: Vec2 = vec2(44.0, 34.0);
    let (name, at) = (agent_tag(ctx.agent), clock(at_ms));
    let (rect, _) = ui.allocate_exact_size(vec2(SPRITE.x + S2 * 3.0 + width(name, PX) + width("00:00", PX), SPRITE.y), Sense::hover());
    crate::mascot::paint_character(ui.painter(), egui::Rect::from_min_size(rect.min, SPRITE), ctx.character.0, ctx.character.1, pose, t);
    let top = rect.min + vec2(SPRITE.x + S2, SPRITE.y - height(PX) - S1);
    let x = paint(ui.painter(), top, name, PX, ctx.look.map_or(pix::ACCENT, |l| rgb(l.accent)));
    paint(ui.painter(), top + vec2(x + S2, 0.0), &at, PX, ctx.pal.weak);
}

/// Tu mensaje en «Píxel»: globo morado a la derecha con «TÚ 03:11» y el pico hacia abajo. `kind`: `Speech` o, si Claude aún no
/// lo tiene, `Unread`. `add` recibe el tema con los colores del globo.
fn user_balloon<R>(ui: &mut egui::Ui, ctx: &Ctx, l: &crate::skins::Look, kind: Balloon, text: &str, note: &str, add: impl FnOnce(&mut egui::Ui, &Theme) -> R) -> R {
    use crate::pixel_font::{height, width};
    use crate::skins::PIXEL_PX;
    let margin = kind.margin().sum().x;
    let sent = kind == Balloon::Speech;
    let fill = if sent || pix::flat() { rgb(l.user_bg) } else { crate::pixel_art::blend(rgb(l.user_bg), rgb(l.bg), 0.55) };
    // `bubble_width` cuenta márgenes de 28 puntos.
    let max = (bubble_width(ui, text, (ui.available_width() * 0.8).min(READ_W)) - 28.0 + margin).max(width(&format!("TÚ {note}"), PIXEL_PX) + margin + S1);
    let mut theme = ctx.theme.clone();
    (theme.background, theme.foreground) = ([fill.r(), fill.g(), fill.b()], if pix::flat() { ctx.theme.foreground } else { l.user_fg });
    let right = if pix::flat() { 0 } else { pixel_balloon::SHADOW as i8 + 2 };
    let r = Frame::NONE.inner_margin(egui::Margin { right, ..Default::default() }).show(ui, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.set_max_width(max);
            let tail = if sent { Tail::Down } else { Tail::None };
            balloon(ui, kind, (fill, pix::USER_BORDER), tail, |ui| {
                let (head, _) = ui.allocate_exact_size(vec2(width(&format!("TÚ {note}"), PIXEL_PX), height(PIXEL_PX)), Sense::hover());
                let w = crate::pixel_art::text_in(ui.painter(), head, head.left(), "TÚ", rgb(l.user_fg), None);
                let soft = if pix::flat() { rgb(l.user_fg) } else { crate::pixel_art::blend(rgb(l.user_fg), fill, 0.22) };
                crate::pixel_art::text_in(ui.painter(), head, head.left() + w + S2, note, soft, None);
                if !pix::flat() {
                    ui.add_space(S1 + 2.0);
                }
                add(ui, &theme)
            })
            .0
        })
        .inner
    });
    // Lo que baja el pico.
    ui.add_space(if pix::flat() { 0.0 } else if sent { pixel_balloon::TAIL + S2 } else { S3 });
    r.inner
}

/// Una burbuja de «Cosmic»: caja alta con el pico hacia quien habla y la placa del nombre montada sobre el borde de arriba, con
/// `note` (el modelo y la hora) en pequeño al lado.
struct Bubble<'a> {
    fill: egui::Color32,
    border: egui::Color32,
    name: &'a str,
    note: &'a str,
    /// La habla el usuario: el pico y la placa, a la derecha.
    right: bool,
}

/// Ancho de la placa de `b` y de su nota.
fn plate_w(ui: &egui::Ui, b: &Bubble) -> (f32, f32) {
    let note = if b.note.is_empty() { 0.0 } else { ui.painter().layout_no_wrap(b.note.into(), FontId::monospace(SMALL), pix::dim()).size().x.round() + S2 * 2.0 };
    (crate::pixel_font::width(b.name, crate::skins::PIXEL_PX) + S2 * 2.0 + 2.0, note)
}

/// Pinta `b` alrededor de `add`. Devuelve lo que devuelve `add` y el rectángulo de la caja.
fn bubble<R>(ui: &mut egui::Ui, b: &Bubble, add: impl FnOnce(&mut egui::Ui) -> R) -> (R, egui::Rect) {
    use crate::pixel_art::{Canvas, Level, boxed};
    let (name_w, note_w) = plate_w(ui, b);
    let bg = ui.painter().add(egui::Shape::Noop);
    let margin = egui::Margin { left: 16, right: 16, top: (PLATE_H / 2.0 + S2) as i8, bottom: S3 as i8 };
    let r = Frame::NONE.outer_margin(egui::Margin { top: (PLATE_H / 2.0) as i8, ..Default::default() }).inner_margin(margin).show(ui, |ui| {
        ui.vertical(|ui| {
            ui.set_min_width(name_w + note_w);
            // Con relleno propio, igual al de la caja: egui difumina contra él los bordes de una tabla que se desplaza.
            Frame::NONE.fill(b.fill).show(ui, add).inner
        })
        .inner
    });
    // `Frame` cuenta su margen de fuera, el hueco de la placa, en su rectángulo.
    let rect = r.response.rect;
    let rect = crate::pixel_art::snap(rect.with_min_y(rect.top() + PLATE_H / 2.0));
    let mut c = Canvas::default();
    boxed(&mut c, rect, b.fill, b.border, Level::High);
    // El pico: `k` contorno, `b` borde, `f` relleno.
    const TAIL: [&str; 7] = ["...kb.", "..kbb.", ".kbfff", "kbffff", ".kbfff", "..kbb.", "...kb."];
    let y = rect.top() + 12.0;
    let paint = |ch| match ch {
        b'k' => Some(pix::OUTLINE),
        b'b' => Some(b.border),
        b'f' => Some(b.fill),
        _ => None,
    };
    if b.right {
        let flipped = TAIL.map(|row| row.chars().rev().collect::<String>());
        c.sprite(egui::pos2(rect.right() - 4.0, y), 2.0, &flipped.each_ref().map(|r| r.as_str()), paint);
    } else {
        c.sprite(egui::pos2(rect.left() - 8.0, y), 2.0, &TAIL, paint);
    }
    ui.painter().set(bg, c.shape());
    // La placa: el nombre sobre el color del borde y, detrás, la nota sobre fondo oscuro.
    let total = name_w + note_w;
    let x = if b.right { rect.right() - S3 - total } else { rect.left() + S3 };
    let plate = egui::Rect::from_min_size(egui::pos2(x + if b.right { note_w } else { 0.0 }, rect.top() - PLATE_H / 2.0).round(), vec2(name_w, PLATE_H));
    let mut c = Canvas::default();
    if note_w > 0.0 {
        let at = if b.right { egui::pos2(plate.left() - note_w, plate.top() + 2.0) } else { egui::pos2(plate.right() - 2.0, plate.top() + 2.0) };
        let note = egui::Rect::from_min_size(at, vec2(note_w + 2.0, PLATE_H - 4.0));
        boxed(&mut c, note, pix::INK, crate::pixel_art::blend(b.border, pix::INK, 0.55), Level::Low);
        c.paint(ui.painter());
        c = Canvas::default();
        ui.painter().text(note.center(), Align2::CENTER_CENTER, b.note, FontId::monospace(SMALL), pix::dim());
    }
    boxed(&mut c, plate, b.border, crate::pixel_art::blend(b.border, egui::Color32::WHITE, 0.35), Level::Mid);
    c.paint(ui.painter());
    crate::pixel_art::text_in(ui.painter(), plate, plate.left() + S2 + 1.0, b.name, crate::pixel_art::ink(b.border), None);
    (r.inner, rect)
}

/// En «Cosmic», la burbuja de una respuesta (o del texto a medias, con `t` distinto de 0: el retrato habla) y el retrato en su marco.
fn claude_bubble<R>(ui: &mut egui::Ui, ctx: &Ctx, at_ms: u64, t: f64, mood: Mood, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let accent = ctx.look.map_or(pix::ACCENT, |l| rgb(l.accent));
    let (model, at) = (if ctx.character.0.is_empty() { String::new() } else { crate::chat_state::model_label(ctx.character.0) }, clock(at_ms));
    let note = [model.as_str(), at.as_str()].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" · ");
    let b = Bubble { fill: pix::CLAUDE_BG, border: accent, name: agent_tag(ctx.agent), note: &note, right: false };
    ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
        let gutter = ui.max_rect().left() - COLUMN;
        let (out, rect) = bubble(ui, &b, add);
        // Sin sitio para el retrato (`COLUMN_NARROW`), queda fuera de la lista.
        if gutter >= crate::sidebar::view_rect(ui).left() - 1.0 {
            let frame = egui::Rect::from_min_size(egui::pos2(gutter + THREAD - 20.0, rect.top() - S1).round(), Vec2::splat(crate::mascot::PORTRAIT + 4.0));
            let mut c = crate::pixel_art::Canvas::default();
            crate::pixel_art::boxed(&mut c, frame, pix::CLAUDE_BG, accent, crate::pixel_art::Level::Mid);
            crate::mascot::portrait(&mut c, frame.min + Vec2::splat(2.0), ctx.character, t);
            crate::mascot::portrait_mood(&mut c, frame.min + Vec2::splat(2.0), mood);
            c.paint(ui.painter());
        }
        out
    })
    .inner
}

/// Tu mensaje en «Cosmic»: burbuja a la derecha, tan ancha como su texto (como mucho, `READ_W` o el 85 %). `add` recibe el tema con los
/// colores de la burbuja.
fn user_bubble<R>(ui: &mut egui::Ui, ctx: &Ctx, l: &crate::skins::Look, text: &str, note: &str, add: impl FnOnce(&mut egui::Ui, &Theme) -> R) -> R {
    let b = Bubble { fill: rgb(l.user_bg), border: pix::USER_BORDER, name: "TÚ", note, right: true };
    let (name_w, note_w) = plate_w(ui, &b);
    // `bubble_width` cuenta márgenes de 28 puntos; los de `bubble` son 32.
    let max = (bubble_width(ui, text, (ui.available_width() * 0.85).min(READ_W)) + S1 + 2.0).max(name_w + note_w + 32.0);
    let mut theme = ctx.theme.clone();
    (theme.background, theme.foreground) = (l.user_bg, l.user_fg);
    // A la derecha, el sitio del pico y de la sombra.
    let r = Frame::NONE.inner_margin(egui::Margin { right: S2 as i8 + 2, ..Default::default() }).show(ui, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.set_max_width(max);
            bubble(ui, &b, |ui| add(ui, &theme)).0
        })
        .inner
    });
    ui.add_space(S3 + S1);
    r.inner
}

/// El chat sin mensajes en «Píxel»: el muñeco y lo que dice, en el centro.
fn greeting(ui: &mut egui::Ui, l: &crate::skins::Look, (model, effort): (&str, &str), text: &str) {
    let g = ui.painter().layout(text.to_string(), FontId::monospace(TEXT), rgb(l.fg), (ui.available_width() - STAND_COLUMN - S3 * 4.0).max(80.0));
    let m = Balloon::Speech.margin();
    let size = g.size() + m.sum();
    let rect = egui::Rect::from_center_size(ui.max_rect().center() + vec2(STAND_COLUMN / 2.0, 0.0), vec2(size.x, size.y.max(56.0)));
    let mut c = crate::pixel_art::Canvas::default();
    pixel_balloon::paint(&mut c, Balloon::Speech, rect, pix::CLAUDE_BG, rgb(l.accent), Tail::Left(TAIL_Y), ui.clip_rect());
    let feet = egui::pos2(rect.left() - STAND_COLUMN + 13.0 * STAND_PX, rect.top().round() + TAIL_Y + FEET).round();
    c.rect(feet.x - 12.0, feet.y, 24.0, 2.0, pix::OUTLINE);
    crate::mascot::character(&mut c, feet, STAND_PX, false, (model, effort), crate::mascot::Pose::Idle, 0.0);
    c.paint(ui.painter());
    ui.painter().galley(egui::pos2(rect.left() + m.leftf(), rect.center().y - g.size().y / 2.0).round(), g, rgb(l.fg));
}

/// El chat sin mensajes en «Cosmic»: el retrato y `text` en un cuadro de diálogo, en el centro.
fn welcome(ui: &mut egui::Ui, l: &crate::skins::Look, character: (&str, &str), text: &str) {
    use crate::pixel_art::{Canvas, Level, boxed};
    let g = ui.painter().layout(text.to_string(), FontId::monospace(TEXT), rgb(l.fg), (ui.available_width() - 100.0).max(80.0));
    let size = vec2(g.size().x + crate::mascot::PORTRAIT + S3 * 4.0, crate::mascot::PORTRAIT + S3 * 2.0);
    let rect = egui::Rect::from_center_size(ui.max_rect().center(), size);
    let rect = crate::pixel_art::snap(rect);
    let mut c = Canvas::default();
    boxed(&mut c, rect, pix::CLAUDE_BG, pix::USER_BORDER, Level::High);
    let frame = egui::Rect::from_min_size(rect.min + Vec2::splat(S3 - 2.0), Vec2::splat(crate::mascot::PORTRAIT + 4.0));
    boxed(&mut c, frame, pix::CLAUDE_BG, rgb(l.accent), Level::Low);
    crate::mascot::portrait(&mut c, frame.min + Vec2::splat(2.0), character, 0.0);
    c.paint(ui.painter());
    ui.painter().galley(egui::pos2(frame.right() + S3, rect.center().y - g.size().y / 2.0), g, rgb(l.fg));
}

/// Colores de «Píxel» y «Cosmic» que no salen del `Look` (los de los bocetos).
pub(crate) mod pix {
    use crate::skins::Skin;
    use egui::Color32;

    thread_local! {
        /// La skin que se pinta. Toda la ventana lleva la misma: `App::ui` la apunta al empezar cada frame.
        static SKIN: std::cell::Cell<Skin> = const { std::cell::Cell::new(Skin::PixelNew) };
    }

    /// Elige los tonos de `tool_border` y `dim`.
    pub fn set_skin(skin: Skin) {
        SKIN.set(skin);
    }

    /// «Píxel», «Cosmic» o, con cualquier otra skin apuntada, «Píxel New».
    pub fn skin() -> Skin {
        let skin = SKIN.get();
        if skin.is_pixel() { skin } else { Skin::PixelNew }
    }

    /// Se pinta «Píxel»: cajas planas, sin volumen, picos ni iconos en las pastillas.
    pub fn flat() -> bool {
        skin() == Skin::Pixel
    }

    /// Borde de las cajas y los botones sin color propio; más claro en «Cosmic», que los pinta sobre su cielo.
    pub fn tool_border() -> Color32 {
        if skin() == Skin::Cosmic { Color32::from_rgb(0x4a, 0x46, 0x72) } else { Color32::from_rgb(0x3d, 0x3a, 0x5c) }
    }

    /// Texto atenuado sobre las cajas (`skins::Look::weak`).
    pub fn dim() -> Color32 {
        if skin() == Skin::Cosmic { Color32::from_rgb(0xad, 0xa8, 0xda) } else { Color32::from_rgb(0x9a, 0x95, 0xc8) }
    }

    pub const USER_BORDER: Color32 = Color32::from_rgb(0xa5, 0x94, 0xff);
    pub const CLAUDE_BG: Color32 = Color32::from_rgb(0x2a, 0x27, 0x48);
    /// Texto normal sobre las cajas (el de `skins::look`); el atenuado es `dim`.
    pub const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe6, 0xff);
    /// Hilo de puntos que une lo que Claude hace en un turno.
    pub const THREAD: Color32 = Color32::from_rgb(0x6a, 0x62, 0xa0);
    pub const NOTE_BORDER: Color32 = Color32::from_rgb(0x8a, 0x5a, 0x43);
    pub const TOOL_BG: Color32 = Color32::from_rgb(0x24, 0x22, 0x3a);
    pub const PIN_BG: Color32 = Color32::from_rgb(0x3a, 0x2f, 0x7a);
    pub const INPUT_BORDER: Color32 = Color32::from_rgb(0x5e, 0x58, 0xa0);
    pub const GREEN: Color32 = Color32::from_rgb(0x2f, 0xbf, 0x6a);
    pub const RED: Color32 = Color32::from_rgb(0xc4, 0x35, 0x4e);
    /// El rojo de «Píxel».
    pub const RED_FLAT: Color32 = Color32::from_rgb(0xd9, 0x45, 0x5a);
    /// Texto y marcas de lo que sale bien, avisa o falla, y el naranja de Claude, sobre las cajas.
    pub const GOOD: Color32 = Color32::from_rgb(0x5f, 0xd9, 0x8a);
    pub const AMBER: Color32 = Color32::from_rgb(0xff, 0xd3, 0x4a);
    pub const BAD: Color32 = Color32::from_rgb(0xff, 0x7b, 0x7b);
    pub const ACCENT: Color32 = Color32::from_rgb(0xe8, 0x83, 0x4a);
    /// Títulos de las respuestas.
    pub const TITLE: Color32 = Color32::from_rgb(0xff, 0xd9, 0xa0);
    /// Tinta sobre un relleno claro, contorno de las cajas y bloque vacío de una barra.
    pub const INK: Color32 = Color32::from_rgb(0x17, 0x13, 0x2a);
    pub const OUTLINE: Color32 = Color32::from_rgb(0x0f, 0x0d, 0x1b);
    pub const EMPTY: Color32 = Color32::from_rgb(0x35, 0x31, 0x55);
    /// Puntos de la trama de «Píxel».
    pub const DOT: Color32 = Color32::from_rgb(0x2e, 0x2b, 0x4a);
    /// Sombra de las cajas de la barra y fondo del botón «Nueva sesión».
    pub const SHADOW: Color32 = Color32::from_rgb(0x0b, 0x0a, 0x14);
    pub const BUTTON: Color32 = Color32::from_rgb(0x5a, 0x45, 0xc4);
    /// Botones «Sí» y «No» bajo una pregunta: más oscuros que `GREEN` y `RED`, para que se lea su letra pequeña en blanco.
    pub const YES: Color32 = Color32::from_rgb(0x1a, 0x7f, 0x43);
    pub const NO: Color32 = Color32::from_rgb(0xb5, 0x36, 0x4a);
    /// Fondo del botón «COPIAR» de un bloque de código de «Píxel».
    pub const COPY_BG: Color32 = Color32::from_rgb(0x4a, 0x45, 0x70);
    /// Botón sin relleno propio.
    pub const BUTTON_DIM: Color32 = Color32::from_rgb(0x3a, 0x35, 0x62);
}

/// Cabecera de un mensaje de «Clásico»: el nombre en vídeo inverso sobre `fill`, la hora, `extra` (el modelo, o
/// «enviando…»).
fn classic_head(ui: &mut egui::Ui, ctx: &Ctx, who: &str, fill: crate::config::Rgb, at_ms: u64, extra: &str) {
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
    });
    ui.add_space(S1);
}

/// Cabecera de un mensaje de «Retro CRT»: `TÚ hh:mm` sobre ámbar (`user`) o `CLAUDE› hh:mm` atenuado, `extra`
/// («enviando…»).
fn retro_head(ui: &mut egui::Ui, ctx: &Ctx, who: &str, at_ms: u64, user: bool, extra: &str) {
    let Some(l) = ctx.look else { return };
    let at = clock(at_ms);
    let label = [who, at.as_str(), extra].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" ");
    let text = if user {
        RichText::new(format!(" {label} ")).color(crate::skins::retro::ON_AMBER).background_color(rgb(l.accent))
    } else {
        RichText::new(label).color(rgb(l.weak))
    };
    ui.add(Label::new(text.monospace().size(SMALL)).selectable(false));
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
    // Lo que manda Arusty en una misión sale en corto (lo que devuelve `shown` ya no lo es).
    if let Item::User { text, at_ms } | Item::Steer { text, at_ms } = item
        && let Some(short) = crate::missions::shown(text)
    {
        return paint_row(ui, ctx, i, &Item::User { text: short, at_ms: *at_ms }, head, row, open);
    }
    match item {
        // Se pinta como los demás mensajes de la persona; solo cambia que no cierra el turno.
        Item::Steer { text, at_ms } => paint_row(ui, ctx, i, &Item::User { text: text.clone(), at_ms: *at_ms }, head, row, open),
        Item::User { text, at_ms } if ctx.retro() => {
            // «Retro CRT»: etiqueta `TÚ` sobre ámbar, raya ámbar a la izquierda y el texto en ámbar.
            let theme = ctx.user_theme();
            let r = Frame::NONE.inner_margin(egui::Margin { left: S3 as i8, ..Default::default() }).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                retro_head(ui, ctx, "TÚ", *at_ms, true, "");
                markdown_body(ui, &Ctx { theme: &theme, ..*ctx }, i, text, row)
            });
            let accent = ctx.look.map_or(pal.claude, |l| rgb(l.accent));
            ui.painter().vline(r.response.rect.left() + S1 / 2.0, r.response.rect.y_range(), Stroke::new(ACCENT, accent));
            r.inner
        }
        Item::User { text, at_ms } if ctx.classic() => {
            classic_head(ui, ctx, "TÚ", ctx.theme.ansi[3], *at_ms, "");
            let theme = ctx.user_theme();
            markdown_body(ui, &Ctx { theme: &theme, ..*ctx }, i, text, row)
        }
        Item::Reply { text, at_ms } | Item::Note { text, at_ms, author: None } if ctx.classic() || ctx.retro() => {
            if !head {
                return markdown_body(ui, ctx, i, text, row);
            }
            if ctx.retro() {
                retro_head(ui, ctx, &format!("{}›", agent_tag(ctx.agent)), *at_ms, false, "");
                return markdown_body(ui, ctx, i, text, row);
            }
            let name = agent_tag(ctx.agent);
            let fill = ctx.look.map_or(ctx.theme.ansi[1], |l| l.accent);
            classic_head(ui, ctx, name, fill, *at_ms, &crate::chat_state::model_label(ctx.character.0));
            markdown_body(ui, ctx, i, text, row)
        }
        Item::User { text, at_ms } if ctx.pixel().is_some() => {
            let l = ctx.pixel()?;
            let (at, add) = (clock(*at_ms), |ui: &mut egui::Ui, theme: &Theme| markdown_body(ui, &Ctx { theme, ..*ctx }, i, text, row));
            if ctx.cosmic() { user_bubble(ui, ctx, &l, text, &at, add) } else { user_balloon(ui, ctx, &l, Balloon::Speech, text, &at, add) }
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
                        let at = clock(*at_ms);
                        if !at.is_empty() {
                            ui.add(Label::new(RichText::new(at).size(SMALL).color(pal.weak)).selectable(false));
                        }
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
            let max = bubble_width(ui, text, ui.available_width() * 0.8);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.set_max_width(max);
                let r = Frame::NONE.fill(fill).corner_radius(radius).inner_margin(S2 as i8).show(ui, |ui| {
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        let at = clock(*at_ms);
                        if !at.is_empty() {
                            ui.add(Label::new(RichText::new(at).size(SMALL).color(pal.weak)).selectable(false));
                        }
                        markdown_body(ui, ctx, i, text, row)
                    })
                    .inner
                });
                r.inner
            })
            .inner
        }
        Item::User { text, at_ms } => {
            // El visor: a todo el ancho; en las skins de píxeles, en una caja plana con el borde de la persona.
            let pixel = ctx.look.is_some_and(|l| l.skin.is_pixel());
            let back = ui.painter().add(egui::Shape::Noop);
            let frame = Frame::NONE.corner_radius(if ctx.look.is_some() { 0.0 } else { RADIUS }).inner_margin(S2 as i8);
            let r = if pixel { frame } else { frame.fill(pal.bar_bg) }.show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let at = clock(*at_ms);
                let head = if at.is_empty() { "Tú".to_string() } else { format!("Tú · {at}") };
                ui.add(Label::new(RichText::new(head).size(SMALL).strong().color(pal.weak)).selectable(false));
                markdown_body(ui, ctx, i, text, row)
            });
            if pixel {
                ui.painter().set(back, crate::skins::pixel_box(r.response.rect, pix::CLAUDE_BG, pix::USER_BORDER, false));
            }
            r.inner
        }
        // «Píxel»: la respuesta en su globo, con el muñeco al lado; el texto entre herramientas, en uno pequeño y apagado.
        Item::Reply { text, at_ms } if ctx.pixel().is_some() && !ctx.cosmic() => {
            // Con el turno en marcha, el que se mueve es el del texto a medias o el que piensa sobre el cuadro de escribir.
            let pose = if ctx.last == Some(i) && ctx.pose != crate::mascot::Pose::Thinking { ctx.pose } else { crate::mascot::Pose::Idle };
            let mood = *row.mood.get_or_insert_with(|| crate::mascot::mood(text));
            claude_balloon(ui, ctx, *at_ms, pose, mood, |ui| markdown_body(ui, ctx, i, text, row))
        }
        Item::Note { text, author: None, .. } if ctx.pixel().is_some() && !ctx.cosmic() => {
            let mut theme = ctx.theme.clone();
            theme.foreground = mix(theme.foreground, [pix::dim().r(), pix::dim().g(), pix::dim().b()], 0.5);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| balloon(ui, Balloon::Aside, (if pix::flat() { pix::CLAUDE_BG } else { pix::TOOL_BG }, pix::NOTE_BORDER), Tail::Left(14.0), |ui| markdown_body(ui, &Ctx { theme: &theme, ..*ctx }, i, text, row)).0).inner
        }
        // «Cosmic»: la respuesta en su burbuja con el retrato; el texto entre herramientas, en una caja plana del mismo hilo.
        Item::Reply { text, at_ms } if ctx.pixel().is_some() => {
            let mood = *row.mood.get_or_insert_with(|| crate::mascot::mood(text));
            claude_bubble(ui, ctx, *at_ms, 0.0, mood, |ui| markdown_body(ui, ctx, i, text, row))
        }
        Item::Note { text, author: None, .. } if ctx.pixel().is_some() => {
            let bg = ui.painter().add(egui::Shape::Noop);
            let r = ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                Frame::NONE.inner_margin(egui::Margin::symmetric(S3 as i8 + 2, S2 as i8 + 2)).show(ui, |ui| ui.vertical(|ui| markdown_body(ui, ctx, i, text, row)).inner)
            });
            ui.painter().set(bg, crate::skins::pixel_box(r.inner.response.rect, pix::TOOL_BG, pix::NOTE_BORDER, true));
            r.inner.inner
        }
        Item::Reply { text, at_ms } => {
            let color = ctx.agent.map_or(pal.weak, |a| pal.agent(a));
            let name = match ctx.agent {
                Some(stats::Agent::Claude) => "Claude",
                Some(stats::Agent::Codex) => "Codex",
                None => "Agente",
            };
            let skin = ctx.look.map(|l| l.skin);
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
                });
                markdown_body(ui, ctx, i, text, row)
            });
            let rect = r.response.rect;
            ui.painter().vline(rect.left() + S1 / 2.0, rect.y_range(), Stroke::new(ACCENT, color));
            r.inner
        }
        // En el chat, el texto de Claude entre herramientas también lleva formato, como en el plugin.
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
            let shown = open.contains(&i) || *crate::viewer::DETAILS_OPEN;
            let clicked = if ctx.pixel().is_some() {
                step_row(ui, ctx, ("Pensó", "Pensó", ""), None, None, can_open.then_some(shown), "")
            } else {
                line_row(ui, ctx, true, "Pensó", "", None, can_open.then_some(shown), can_open, "")
            } != Click::None;
            if can_open && clicked {
                toggle(open, i);
            }
            if shown && can_open && ctx.pixel().is_some() && !ctx.cosmic() {
                Frame::NONE.inner_margin(egui::Margin::symmetric(S2 as i8, S1 as i8)).show(ui, |ui| {
                    balloon(ui, Balloon::Thought, (pix::CLAUDE_BG, pix::INPUT_BORDER), Tail::None, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(Label::new(RichText::new(text.as_str()).size(SMALL).line_height(Some(LINE_H - 2.0)).color(pal.weak)).wrap());
                    });
                });
                ui.add_space(S1);
            } else if shown && can_open {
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
            let plain = summary;
            // Una edición enseña cuántas líneas añade y quita.
            let summary = match edit {
                Some(e) if e.added + e.removed > 0 => format!("{summary}  +{} −{}", e.added, e.removed),
                _ => summary.clone(),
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
            let click = if ctx.pixel().is_some() {
                step_row(ui, ctx, (name, tool_name(name), plain), edit.as_deref().map(|e| (e.added, e.removed)), Some(mark), Some(shown), hint)
            } else {
                let ours = name.starts_with(crate::lienzo_tools::PREFIX).then(|| format!("Lienzo: {}", tool_name(name)));
                line_row(ui, ctx, false, ours.as_deref().unwrap_or(name), summary, Some(mark), Some(shown), true, hint)
            };
            let mut action = None;
            match (click, kind) {
                (Click::None, _) => {}
                (Click::Row, ToolKind::Plain) | (Click::Arrow, _) => toggle(open, i),
                (Click::Row, ToolKind::Edit) => action = Some(ConvAction::OpenChanges { tool_use_id: id.clone() }),
                (Click::Row, ToolKind::Subagent) => action = Some(ConvAction::AgentMap),
            }
            let change = edit.as_deref().filter(|_| !*error);
            if shown && let Some(e) = change {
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
            }
            // Una orden de Bash que cambió ficheros enseña el cambio y, debajo, su salida.
            if shown && (change.is_none() || matches!(name.as_str(), "Bash" | "PowerShell")) {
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

/// Alto de una herramienta en «Píxel».
const STEP_H: f32 = 32.0;

/// Nombre corto de una herramienta en «Píxel»: de una de MCP (`mcp__servidor__orden`), la orden; las demás, como son.
fn tool_name(name: &str) -> &str {
    // La API no admite la eñe en un nombre.
    if name == "mcp__lienzo__senalar" {
        return "señalar";
    }
    name.strip_prefix("mcp__").and_then(|n| n.split_once("__")).map_or(name, |(_, tool)| tool)
}

/// Una herramienta en «Píxel»: su casilla con icono, `name`, `summary` y, a la derecha, las líneas cambiadas, el estado (✓, ✕
/// o un reloj de arena que cae mientras corre) y la flecha. `key` elige el icono (`pixel_art::tool`).
fn step_row(ui: &mut egui::Ui, ctx: &Ctx, (key, name, summary): (&str, &str, &str), changed: Option<(u32, u32)>, mark: Option<(Mark, egui::Color32)>, chevron: Option<bool>, hover: &str) -> Click {
    use crate::pixel_art as art;
    let clickable = chevron.is_some();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), STEP_H), if clickable { Sense::click() } else { Sense::hover() });
    if !ui.is_rect_visible(rect) {
        return Click::None;
    }
    let mut c = art::Canvas::default();
    let r = art::snap(rect);
    if clickable && resp.hovered() {
        c.rect(r.left(), r.top() + 2.0, r.width(), r.height() - 4.0, art::blend(pix::TOOL_BG, egui::Color32::WHITE, 0.07));
    }
    let mid = r.center().y;
    art::tool_slot(&mut c, egui::pos2(r.left() + S1 + art::SLOT / 2.0, mid), key);
    let mut right = r.right() - S2;
    let mut arrow_from = r.right();
    if let Some(open) = chevron {
        art::chevron(&mut c, egui::pos2(right - 5.0, mid), open, pix::dim());
        right -= 10.0 + S2;
        arrow_from = right;
    }
    if let Some((m, _)) = mark {
        let at = egui::pos2(right - 7.0, mid);
        match m {
            Mark::Ok => art::icon(&mut c, at, art::CHECK, pix::GOOD),
            Mark::Err => art::icon(&mut c, at, art::CROSS, pix::BAD),
            // Sin resultado y sin turno en marcha (se cortó), la arena no cae.
            Mark::Pending => art::hourglass(&mut c, at, pix::AMBER, if ctx.pose == crate::mascot::Pose::Thinking { ctx.time } else { 0.0 }),
        }
        right -= 14.0 + S2;
    }
    c.paint(ui.painter());
    let p = ui.painter();
    let put = |g: std::sync::Arc<egui::Galley>, x: f32| {
        let size = g.size();
        p.galley(egui::pos2(x.round(), (mid - size.y / 2.0).round()), g, pix::TEXT);
        size.x
    };
    if let Some((added, removed)) = changed {
        for (n, sign, color) in [(removed, '−', pix::BAD), (added, '+', pix::GOOD)].into_iter().filter(|c| c.0 > 0) {
            let g = p.layout_no_wrap(format!("{sign}{n}"), FontId::monospace(SMALL), color);
            right -= g.size().x;
            put(g, right);
            right -= S2;
        }
    }
    let cut = |text: &str, size: f32, color, width: f32| {
        let mut job = LayoutJob::simple(text.to_string(), FontId::monospace(size), color, f32::INFINITY);
        job.wrap = egui::text::TextWrapping { max_width: width.max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        p.layout_job(job)
    };
    let mut x = r.left() + S1 + art::SLOT + S2 + 2.0;
    let wide = crate::pixel_font::width(name, crate::skins::PIXEL_PX);
    // «Píxel»: el nombre, en la letra de píxeles de sus rótulos; uno largo (un conector) o en un panel estrecho, en la normal.
    x += S2 + 2.0 + if pix::flat() && r.width() >= 340.0 && wide <= 150.0 { art::text_in(p, r, x, name, pix::TEXT, None) } else { put(cut(name, TEXT, pix::TEXT, right - x), x) };
    if !summary.is_empty() && right - x > S3 {
        put(cut(summary, SMALL, pix::dim(), right - x), x);
    }
    let resp = if clickable { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    if !hover.is_empty() {
        resp.clone().on_hover_text(hover);
    }
    match resp.interact_pointer_pos().filter(|_| resp.clicked()) {
        Some(pos) if pos.x >= arrow_from => Click::Arrow,
        Some(_) => Click::Row,
        None => Click::None,
    }
}

/// Una línea de una herramienta o del razonamiento: `icon name summary … mark chevron`. Devuelve dónde se pulsó.
/// `chevron`: `Some(abierta)` dibuja `▸` o `▾`. `hover`: texto al pasar el ratón. En «Píxel» es `step_row`.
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
        // En el visor, la letra de la skin.
        let font = if ctx.bubbles { FontId::proportional(TEXT) } else { FontId::new(TEXT, egui::TextStyle::Body.resolve(ui.style()).family) };
        text(p, &name, font, name_color, &mut x);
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

    /// El pico y el muñeco van arriba del globo; en uno largo que ha subido bajan con lo que se ve, sin salirse de él.
    #[test]
    fn el_muneco_sigue_a_la_vista_en_una_respuesta_larga() {
        let view = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 500.0));
        let at = |top: f32, h: f32| stand_y(egui::Rect::from_min_size(egui::pos2(70.0, top), vec2(400.0, h)), view);
        assert_eq!(at(100.0, 60.0), TAIL_Y);
        assert_eq!(at(-300.0, 2000.0), 300.0 + PINNED_H + TAIL_Y);
        assert_eq!(at(-1900.0, 2000.0), 2000.0 - FEET * 2.0);
        assert_eq!(at(-50.0, 60.0), TAIL_Y);
    }

    /// En una lista de «Píxel», el texto empieza a la misma distancia con viñeta, casilla o número de una o dos cifras.
    #[test]
    fn los_puntos_de_lista_quedan_alineados() {
        let theme = Theme::default();
        let spans = [markdown::Span { text: "punto".into(), bold: false, italic: false, strike: false, code: false, link: None }];
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for marker in ["•", "☐", "☑", "1.", "10."] {
                pixel_item(ui, 0, marker, &spans, TEXT, &theme);
            }
        });
        out.textures_delta.clear();
        let xs: Vec<f32> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "punto" => Some(t.pos.x),
            _ => None,
        }).collect();
        assert_eq!(xs.len(), 5);
        assert!(xs.iter().all(|x| *x == xs[0]), "{xs:?}");
    }

    /// La zona marcada en una imagen reducida sale en píxeles del fichero, en cualquier sentido del arrastre y sin salirse de ella.
    #[test]
    fn la_zona_de_una_imagen_va_en_sus_pixeles() {
        let shown = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), vec2(400.0, 300.0));
        let (a, b) = (egui::pos2(200.0, 125.0), egui::pos2(300.0, 200.0));
        assert_eq!(zone(a, b, shown, [800, 600]), Some([200, 150, 400, 300]));
        assert_eq!(zone(b, a, shown, [800, 600]), Some([200, 150, 400, 300]));
        assert_eq!(zone(egui::pos2(-50.0, 0.0), egui::pos2(900.0, 900.0), shown, [800, 600]), Some([0, 0, 800, 600]));
        assert_eq!(zone(a, a + vec2(3.0, 40.0), shown, [800, 600]), None, "un clic con temblor");
        assert_eq!(zone(egui::pos2(0.0, 0.0), egui::pos2(50.0, 40.0), shown, [800, 600]), None, "fuera de la imagen");
    }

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
        let path = std::env::temp_dir().join(format!("arusty-zoom-{}.png", std::process::id()));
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
        assert_eq!(cache.zoom.map(|t| t.tex.resolution()), Some([16, 8]), "reducida al lado máximo");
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

    /// Pulsar sobre un mensaje no lo mueve: en un panel estrecho de «Píxel», el muñeco sigue en la cabecera del globo. Antes salía de
    /// ella al pulsar, el texto subía 46 puntos y un clic marcaba dos filas de una tabla.
    #[test]
    fn pulsar_no_mueve_el_mensaje() {
        use crate::figure::tests::{frame, press};
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        for skin in [crate::skins::Skin::Pixel, crate::skins::Skin::Cosmic, crate::skins::Skin::Clasico] {
            for width in [430.0, 900.0] {
                let mut view = ConversationView::detached("s".into(), "t".into());
                (view.bubbles, view.look) = (true, Some(crate::skins::look(skin, &theme, &pal)));
                view.push(Update { appended: vec![Item::Reply { text: "| a | b |\n|---|---|\n| uno | 1 |\n| dos | 2 |".into(), at_ms: 0 }], agent: Some(stats::Agent::Claude), ..Default::default() });
                let ctx = egui::Context::default();
                // El chat va a la derecha de otro panel: a su izquierda hay sitio, pero no es suyo.
                let mut run = |events: Vec<egui::Event>| {
                    let area = egui::Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(width, 900.0));
                    frame(&ctx, 1300.0, events, |ui| drop(ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| { ui.set_clip_rect(area); view.ui(ui, &theme, &pal, Vec2::ZERO) })))
                };
                (0..4).for_each(|_| drop(run(vec![])));
                let at = |t: &[(String, egui::Rect)]| t.iter().find(|t| t.0 == "uno").unwrap().1.center();
                let p = at(&run(vec![]));
                run(vec![egui::Event::PointerMoved(p), press(p, true)]);
                assert_eq!(at(&run(vec![])), p, "{skin:?} {width}");
            }
        }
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
    fn resumen_de_un_turno_acabado() {
        let user = |at_ms| Item::User { text: "u".into(), at_ms };
        let edit = |added, removed| Item::Tool { id: "t".into(), name: "Edit".into(), summary: String::new(), kind: ToolKind::Edit, result: Some("ok".into()), error: false, edit: Some(Box::new(conversation::Edit { added, removed, diff: String::new() })) };
        let items = vec![user(1_000), edit(3, 1), edit(2, 0), Item::Reply { text: "r".into(), at_ms: 19_000 }, user(20_000), edit(1, 1)];
        let none = HashSet::new();
        assert_eq!(turn_done(&items, &none, 3, false), Some(Done { secs: 18, tools: 2, added: 5, removed: 1 }));
        assert_eq!(turn_done(&items, &none, 2, false), None, "no es el último del turno");
        assert_eq!(turn_done(&items, &none, 5, false), None, "Claude sigue trabajando");
        assert_eq!(turn_done(&items, &none, 5, true), Some(Done { secs: 0, tools: 1, added: 1, removed: 1 }));
        assert_eq!(turn_done(&items, &HashSet::from([3]), 2, false).map(|d| d.tools), Some(2), "lo oculto no cuenta como último");
        assert_eq!([0, 45, 120, 125].map(took), ["", "45 s", "2 min", "2 min 5 s"]);
    }

    /// El hilo de «Píxel» une lo de Claude dentro de un turno, y las herramientas seguidas comparten panel.
    #[test]
    fn hilo_y_panel_de_las_filas() {
        let tool = || Item::Tool { id: "t".into(), name: "Read".into(), summary: String::new(), kind: ToolKind::Plain, result: None, error: false, edit: None };
        let items = vec![user(), tool(), Item::Thinking { text: String::new() }, tool(), reply(), user(), reply()];
        let l = |i| links(&items, |j| j != 2, i, false);
        assert_eq!(l(1), Links { above: false, below: true, joined_above: false, joined_below: true }, "salta el pensamiento vacío");
        assert_eq!(l(3), Links { above: true, below: true, joined_above: true, joined_below: false });
        assert_eq!(l(4), Links { above: true, ..Default::default() });
        assert_eq!(l(6), Links::default());
        assert!(links(&items, |_| true, 6, true).below, "detrás va el texto a medias");
    }

    /// Un panel de 420 puntos: nada de «Píxel» se sale de la lista.
    #[test]
    fn pixel_cabe_en_un_panel_estrecho() {
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        for width in [300.0, 420.0, 900.0] {
            let mut view = ConversationView::detached("s".into(), "t".into());
            (view.bubbles, view.look) = (true, Some(crate::skins::look(crate::skins::Skin::Pixel, &theme, &pal)));
            let long = "palabra ".repeat(60);
            let tool = Item::Tool { id: "t".into(), name: "mcp__servidor__orden_larga".into(), summary: long.clone(), kind: ToolKind::Plain, result: Some("ok".into()), error: false, edit: None };
            let items = vec![Item::User { text: long.clone(), at_ms: 1 }, tool, Item::Note { text: long.clone(), author: None, at_ms: 2 }, Item::Reply { text: format!("## Título\n\n{long}"), at_ms: 3 }];
            view.push(Update { appended: items, agent: Some(stats::Agent::Claude), ..Default::default() });
            let ctx = egui::Context::default();
            let mut right = 0.0f32;
            for _ in 0..3 {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 3000.0))), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    view.ui(ui, &theme, &pal, Vec2::ZERO);
                });
                out.textures_delta.clear();
                right = out.shapes.iter().map(|s| s.shape.visual_bounding_rect()).filter(|r| r.is_finite()).map(|r| r.right()).fold(0.0, f32::max);
            }
            assert!(right <= width, "{width}: algo llega a {right}");
        }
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

    /// En Windows, un enlace o una imagen de un mensaje con una ruta de red no llega a `exists()`.
    #[cfg(windows)]
    #[test]
    fn en_windows_no_mira_rutas_de_red_de_un_mensaje() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let device = crate::plataforma::tests::device_path(&repo.join("Cargo.toml"));
        assert!(std::path::Path::new(&device).exists(), "{device}");
        for url in [device.as_str(), r"\\servidor\x\a.txt", "//servidor/x/a.txt"] {
            assert!(link_action(url, false).is_none(), "{url}");
        }
        let png = crate::plataforma::tests::device_path(&repo.join("../../assets/skins.png"));
        assert!(std::path::Path::new(&png).exists(), "{png}");
        // En Markdown, `\\` escribe una `\`.
        let blocks = markdown::parse(&format!("![a]({}) ![b](//servidor/x/b.png)", png.replace('\\', "\\\\")));
        assert!(image_paths(&blocks).is_empty(), "{blocks:?}");
    }

    #[test]
    fn rutas_de_un_mensaje_como_enlaces() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut blocks = markdown::parse("mira crates/arusty/src/app.rs:10 y `crates/arusty/Cargo.toml` o https://example.com");
        link_paths(&mut blocks, &repo);
        let Block::Para(spans) = &blocks[0] else { panic!("{blocks:?}") };
        let links: Vec<_> = spans.iter().filter_map(|s| Some((s.text.as_str(), s.link.as_deref()?))).collect();
        assert_eq!(links.len(), 2, "solo las dos rutas; una URL suelta no es una ruta: {spans:?}");
        assert_eq!(links[0].0, "crates/arusty/src/app.rs:10");
        assert!(links[0].1.ends_with("src/app.rs:10"), "con la línea: {}", links[0].1);
        assert!(links[1].1.ends_with("arusty/Cargo.toml"), "también en código");
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "mira crates/arusty/src/app.rs:10 y crates/arusty/Cargo.toml o https://example.com", "no se pierde texto");
    }

    #[test]
    fn imagenes_de_un_mensaje() {
        let dir = std::env::temp_dir().join(format!("arusty-imgs-{}", std::process::id()));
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
                let c = Ctx { theme: &theme, pal: &pal, agent: None, bubbles: true, cwd: Some(&repo), look: None, images: None, pose: crate::mascot::Pose::Idle, character: ("", ""), time: 0.0, ask: None, last: None, items: &[] };
                if let Some(a) = markdown_body(ui, &c, 0, text, &mut row) {
                    action = Some(a);
                }
            });
            out.textures_delta.clear();
        }
        action
    }

    #[test]
    #[cfg_attr(windows, ignore = "fase 2: una ruta relativa con / sobre la carpeta canonicalizada (\\\\?\\) no se reconoce")]
    fn shift_clic_en_una_ruta_abre_su_carpeta() {
        let text = "crates/arusty/Cargo.toml";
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
        // Párrafos y no líneas sueltas: en Markdown, las líneas seguidas se juntan en una y la respuesta no sería larga.
        let long = "línea\n\n".repeat(30);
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

    /// Solo se pone a funcionar lo que Claude marca como maqueta: ni un `html` para copiar ni lo que pega el usuario.
    #[test]
    fn solo_corre_lo_que_claude_marca_como_maqueta() {
        use crate::conversation::Update;
        use crate::markdown::InChat;
        let text = "```html vivo\n<b>a</b>\n```\n```html\n<b>b</b>\n```\n```svg\n<svg/>\n```\n```recorrido\na.rs:1 | x\n```\n> [!NOTE]\n> ```html vivo\n> c\n> ```";
        let mut v = ConversationView::detached("s".into(), String::new());
        v.cwd = Some("/tmp".into());
        let huge = format!("```html vivo\n{}\n```", "x".repeat(crate::mockup::MAX_BYTES));
        v.push(Update { appended: vec![Item::User { text: text.into(), at_ms: 1 }, Item::Reply { text: text.into(), at_ms: 7 }, Item::Reply { text: huge, at_ms: 7 }], ..Default::default() });
        // En el visor, ni eso.
        frame(&egui::Context::default(), &mut v);
        assert!(v.rows.iter().flat_map(|r| r.blocks.iter().flatten()).all(|b| !matches!(b, Block::Chat(_))));
        v.rows.iter_mut().for_each(|r| r.blocks = None);
        v.bubbles = true;
        let blocks = |v: &ConversationView, i: usize| v.rows[i].blocks.clone().unwrap_or_default();
        let ctx = egui::Context::default();
        for i in 0..3 {
            v.jump_to_item(i);
            for _ in 0..8 {
                frame(&ctx, &mut v);
            }
        }
        assert!(blocks(&v, 0).iter().all(|b| !matches!(b, Block::Chat(_))), "lo del usuario es texto");
        let b = blocks(&v, 1);
        let runs = |b: &Block| if let Block::Chat(InChat::Mockup { runs, svg, .. }) = b { Some((*runs, *svg)) } else { None };
        assert_eq!((runs(&b[0]), runs(&b[1]), runs(&b[2])), (Some((true, false)), Some((false, false)), Some((true, true))));
        assert!(matches!(&b[3], Block::Chat(InChat::Tour { at_ms: 7, .. })));
        assert!(matches!(&b[4], Block::Notice { blocks, .. } if runs(&blocks[0]) == Some((true, false))));
        assert!(matches!(&blocks(&v, 2)[0], Block::Code { .. }), "una enorme es código");
        // Lo de «Dibújalo», al margen, igual.
        v.margin.rewrite(1, "x", crate::margin::REWRITE.len() - 1);
        let id = v.margin.notes[0].id;
        v.margin.answer(id, Ok(serde_json::json!({ "response": text })), std::time::Instant::now());
        v.live_note(id);
        let Some(Ok(a)) = &v.margin.notes[0].turns[0].answer else { panic!() };
        assert_eq!((runs(&a.blocks[0]), runs(&a.blocks[1])), (Some((true, false)), Some((false, false))));
    }

    /// Empezar a marcar texto en un mensaje no borra los dibujos de los demás.
    #[test]
    fn marcar_texto_no_borra_un_dibujo() {
        use crate::conversation::Update;
        let theme = Theme::default();
        let pal = crate::themes::palette(&theme);
        let (ctx, mut v) = (egui::Context::default(), ConversationView::detached("s".into(), String::new()));
        (v.cwd, v.bubbles) = (Some("/tmp".into()), true);
        v.look = Some(crate::skins::look(crate::skins::Skin::Pixel, &theme, &pal));
        let reply = |text: &str| Item::Reply { text: text.into(), at_ms: 7 };
        v.push(Update { appended: vec![reply("Primero"), reply("```recorrido\na.rs:1 | Una parada\nb.rs:2 | Otra parada\n```")], ..Default::default() });
        let mut run = |events: Vec<egui::Event>| crate::figure::tests::frame(&ctx, 600.0, events, |ui| drop(v.ui(ui, &theme, &pal, Vec2::ZERO)));
        let find = |t: &[(String, egui::Rect)], what: &str| t.iter().find(|t| t.0 == what).map(|t| t.1);
        let t = (0..6).map(|_| run(vec![])).last().unwrap();
        let (at, stop) = (find(&t, "Primero").unwrap().center(), find(&t, "Otra parada").unwrap());
        run(vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            run(vec![crate::figure::tests::press(at, pressed)]);
            for _ in 0..3 {
                assert_eq!(find(&run(vec![]), "Otra parada"), Some(stop), "{pressed}");
            }
        }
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
