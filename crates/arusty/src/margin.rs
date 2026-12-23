//! Al margen: notas con preguntas que no entran en la conversación (`side_question` de Claude Code), sin egui.
//! Claude Code contesta con todo el contexto de la sesión, también con un turno en marcha, y no guarda nada. La petición
//! no está documentada: si no existe, las notas dejan de ofrecerse (`Margin::offered`). Se manda una cada vez.

use crate::markdown::{self, Block, Span};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Botones sobre el texto marcado: rótulo y encargo.
pub const ABOUT: [(&str, &str); 4] = [
    ("¿Qué es esto?", "¿Qué es esto? Contesta en dos o tres frases y solo con lo que hace falta para entenderlo aquí."),
    ("Para tontos", "Explícamelo sin jerga, como a alguien que no programa, con un ejemplo cotidiano. Cuatro frases como mucho."),
    ("¿Seguro?", "¿Seguro? Separa lo que has comprobado de lo que estás suponiendo. En cada cosa comprobada, di el fichero o la orden que lo demuestra. Sé breve."),
    ("Dibújalo", "Explícamelo con un dibujo: el bloque que mejor lo enseñe y, como mucho, dos frases sin jerga."),
];

/// Botones bajo la última respuesta: rótulo y encargo. El último pide el formato de Slack (`SLACK`).
pub const REWRITE: [(&str, &str); 4] = [
    ("Más corto", "Reescríbela en la mitad de texto o menos. Conserva las cifras, las rutas y lo que tengo que decidir."),
    ("Para tontos", "Reescríbela sin jerga, como a alguien que no programa, con un ejemplo cotidiano."),
    ("Para Slack", "Reescríbela como un mensaje corto de Slack para mi equipo. Formato de Slack: *negrita* con un solo asterisco, viñetas con • y `código` entre comillas invertidas. Sin tablas ni encabezados."),
    ("Dibújalo", "Explica lo mismo con un dibujo: el bloque que mejor lo enseñe y, como mucho, dos frases sin jerga."),
];
const SLACK: usize = 2;
/// «Dibújalo» en `ABOUT` y en `REWRITE`: su encargo lleva detrás la lista de bloques, por si la sesión no la conoce.
pub const DRAW: usize = 3;

/// Caracteres del texto marcado que van en la pregunta: de uno más largo, el principio y el final.
const QUOTE_MAX: usize = 2000;
/// Caracteres del texto marcado en el título de la nota.
const TITLE_MAX: usize = 28;
/// Espera antes de repetir una pregunta que encontró a Claude Code con otra (`side_question_busy`).
const BUSY_WAIT: Duration = Duration::from_secs(2);
/// Texto de la nota cuando `side_question` no existe.
const MISSING: &str = "Este Claude Code no admite preguntas al margen. No se vuelven a ofrecer en este chat.";

/// Una contestación y sus bloques de Markdown.
pub struct Answer {
    pub text: String,
    pub blocks: Vec<Block>,
}

/// Una pregunta de una nota.
pub struct Turn {
    /// Lo que se enseña de la pregunta.
    pub label: String,
    /// Lo que recibe Claude.
    prompt: String,
    /// La contestación se enseña tal cual, línea a línea: en el formato de Slack, `*negrita*` no es Markdown.
    raw: bool,
    /// Coste estimado de la pregunta en $; `None` si no se conoce el precio del modelo o el contexto.
    cost: Option<f64>,
    /// `None` mientras llega; `Err`, por qué no hay contestación.
    pub answer: Option<Result<Answer, String>>,
}

pub struct Note {
    pub id: u64,
    /// Ítem de la conversación tras el que va.
    pub after: usize,
    pub turns: Vec<Turn>,
    /// Lo escrito en «Sigue preguntando».
    pub draft: String,
    /// Se ha visto en pantalla tal como está ahora. Si no, la lista ofrece «Ver la nota».
    pub seen: bool,
    /// Hora de egui del último clic en «Copiar».
    pub copied_at: Option<f64>,
}

impl Note {
    pub fn waiting(&self) -> bool {
        self.turns.last().is_some_and(|t| t.answer.is_none())
    }

    /// Lo que cuestan las preguntas de la nota; `None` si falta el precio.
    pub fn cost(&self) -> Option<f64> {
        self.turns.iter().map(|t| t.cost).sum()
    }

    fn answered(&self) -> impl DoubleEndedIterator<Item = (&Turn, &Answer)> {
        self.turns.iter().filter_map(|t| Some((t, t.answer.as_ref()?.as_ref().ok()?)))
    }

    /// La última contestación, para «Copiar».
    pub fn last_answer(&self) -> Option<&str> {
        self.answered().next_back().map(|(_, a)| a.text.as_str())
    }

    /// La nota como texto del cuadro de escribir. Claude no guarda lo que contesta al margen: el texto se lo dice.
    pub fn as_message(&self) -> String {
        let turns: Vec<String> = self.answered().map(|(t, a)| format!("«{}»: {}", t.label, a.text)).collect();
        format!("Te pregunté esto al margen y contestaste lo que sigue.\n\n{}", turns.join("\n\n"))
    }

    /// Petición de la última pregunta, con las anteriores contestadas de la nota en `history`.
    fn request(&self) -> Option<Value> {
        let ask = self.turns.last().filter(|t| t.answer.is_none())?;
        let history: Vec<Value> = self.answered().map(|(t, a)| json!({"question": t.prompt, "response": a.text})).collect();
        Some(json!({"subtype": "side_question", "question": ask.prompt, "history": history}))
    }
}

/// Notas al margen de un chat.
#[derive(Default)]
pub struct Margin {
    pub notes: Vec<Note>,
    last_id: u64,
    /// Notas con una pregunta por mandar, en orden, y la que espera contestación.
    queue: VecDeque<u64>,
    running: Option<u64>,
    /// Hasta cuándo se espera tras `side_question_busy`.
    retry_at: Option<Instant>,
    /// Es un chat con Claude Code (lo pone el chat).
    pub claude: bool,
    /// `side_question` no existe en este Claude Code.
    missing: bool,
    /// Lo que cuesta una pregunta ahora (lo pone el chat en cada frame).
    pub cost: Option<f64>,
    /// Nota que la lista tiene que enseñar en el próximo frame (clic en «Ver la nota»).
    pub reveal: Option<u64>,
    /// Texto de «Pasar a la conversación»: el chat lo pone en el cuadro de escribir.
    pub to_input: Option<String>,
}

/// `text` recortado a `max` caracteres, con `…` si sobra.
fn short(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max { line } else { format!("{}…", line.chars().take(max).collect::<String>().trim_end()) }
}

/// El encargo del botón `k`: «Dibújalo» lleva los bloques que se pueden usar.
fn with_blocks(k: usize, order: &str) -> String {
    if k == DRAW { format!("{order}\n{}\n", crate::context::VISUAL_TEXT) } else { order.to_string() }
}

/// El texto marcado entre `<cita>` y `</cita>`, con `QUOTE_MAX` caracteres como mucho.
fn quoted(text: &str) -> String {
    let (text, n) = (text.trim(), text.trim().chars().count());
    let half = QUOTE_MAX / 2;
    let cut = if n <= QUOTE_MAX {
        text.to_string()
    } else {
        let (head, tail): (String, String) = (text.chars().take(half).collect(), text.chars().skip(n - half).collect());
        format!("{head}\n[…]\n{tail}")
    };
    format!("<cita>\n{cut}\n</cita>")
}

impl Margin {
    /// Se ofrecen las preguntas al margen: la barra sobre el texto marcado y los botones de reescribir.
    pub fn offered(&self) -> bool {
        self.claude && !self.missing
    }

    /// Alguna pregunta ya tuvo contestación: leyó el contexto, que queda en la caché.
    pub fn any_answer(&self) -> bool {
        self.notes.iter().any(|n| n.last_answer().is_some())
    }

    fn open(&mut self, after: usize, label: String, prompt: String, raw: bool) {
        self.last_id += 1;
        let turn = Turn { label, prompt, raw, cost: self.cost, answer: None };
        self.notes.push(Note { id: self.last_id, after, turns: vec![turn], draft: String::new(), seen: false, copied_at: None });
        self.queue.push_back(self.last_id);
    }

    /// Pregunta sobre el texto marcado `quote`: el botón `k` de `ABOUT`.
    pub fn about(&mut self, after: usize, quote: &str, k: usize) {
        let (label, order) = ABOUT[k];
        self.about_with(after, quote, label, &with_blocks(k, order));
    }

    /// Pregunta escrita en «Preguntar…» sobre el texto marcado.
    pub fn about_free(&mut self, after: usize, quote: &str, question: &str) {
        self.about_with(after, quote, question.trim(), &format!("{}\nContesta corto.", question.trim()));
    }

    fn about_with(&mut self, after: usize, quote: &str, label: &str, order: &str) {
        let prompt = format!("He marcado este trozo de lo que me has escrito:\n{}\n{order}", quoted(quote));
        self.open(after, format!("{} · {label}", short(quote, TITLE_MAX)), prompt, false);
    }

    /// Reescribe la respuesta `text` (el ítem `after`): el botón `k` de `REWRITE`.
    pub fn rewrite(&mut self, after: usize, text: &str, k: usize) {
        let (label, order) = REWRITE[k];
        let prompt = format!("Coge tu respuesta que empieza por «{}». {} Devuelve solo {}.", short(text, 80), with_blocks(k, order), if k == DRAW { "la explicación" } else { "el texto" });
        self.open(after, label.to_string(), prompt, k == SLACK);
    }

    /// `/btw <pregunta>`.
    pub fn btw(&mut self, after: usize, question: &str) {
        self.open(after, question.to_string(), question.to_string(), false);
    }

    /// Manda lo escrito en «Sigue preguntando» de la nota `id`.
    pub fn follow(&mut self, id: u64) {
        let cost = self.cost;
        let Some(n) = self.notes.iter_mut().find(|n| n.id == id && !n.waiting() && !n.draft.trim().is_empty()) else { return };
        let q = std::mem::take(&mut n.draft).trim().to_string();
        n.turns.push(Turn { label: q.clone(), prompt: q, raw: false, cost, answer: None });
        self.queue.push_back(id);
    }

    pub fn close(&mut self, id: u64) {
        self.notes.retain(|n| n.id != id);
        self.queue.retain(|q| *q != id);
    }

    /// Quita las notas (`/clear`). La pregunta en marcha sigue contando hasta que llegue su contestación.
    pub fn clear(&mut self) {
        self.notes.clear();
        self.queue.clear();
        self.reveal = None;
    }

    /// La siguiente petición, si ninguna espera contestación: el número de su nota y el `request`.
    pub fn next(&mut self, now: Instant) -> Option<(u64, Value)> {
        if self.running.is_some() || self.wait(now).is_some() {
            return None;
        }
        self.retry_at = None;
        let id = self.queue.pop_front()?;
        let request = self.notes.iter().find(|n| n.id == id)?.request()?;
        self.running = Some(id);
        Some((id, request))
    }

    /// Lo que falta para repetir una pregunta que encontró a Claude Code ocupado.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.retry_at?.checked_duration_since(now).filter(|d| !d.is_zero() && !self.queue.is_empty())
    }

    /// La contestación de la nota `id`.
    pub fn answer(&mut self, id: u64, result: Result<Value, String>, now: Instant) {
        self.running = None;
        let text = match result {
            Err(e) if e.contains("busy") => {
                if self.notes.iter().any(|n| n.id == id) {
                    self.queue.push_front(id);
                    self.retry_at = Some(now + BUSY_WAIT);
                }
                return;
            }
            Err(e) if e.contains("nsupported") || e.contains("not supported") => {
                self.missing = true;
                Err(MISSING.to_string())
            }
            Err(e) => Err(format!("No hay contestación: {e}")),
            // `synthetic`: el texto es un aviso de Claude Code, no lo ha escrito el modelo.
            Ok(v) => match v["response"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                Some(t) if v["synthetic"] != true => Ok(t.to_string()),
                t => Err(t.unwrap_or("Claude no ha contestado nada.").to_string()),
            },
        };
        // Sin `side_question`, las que esperan su turno tampoco tendrán contestación.
        let rest = if self.missing { std::mem::take(&mut self.queue) } else { VecDeque::new() };
        for n in self.notes.iter_mut().filter(|n| n.id == id || rest.contains(&n.id)) {
            let Some(turn) = n.turns.last_mut().filter(|t| t.answer.is_none()) else { continue };
            let blocks = |t: &String| if turn.raw { raw_blocks(t) } else { markdown::parse(t) };
            turn.answer = Some(text.as_ref().map(|t| Answer { blocks: blocks(t), text: t.clone() }).map_err(String::clone));
            n.seen = false;
        }
    }
}

/// Cada línea de `text` como un párrafo, sin leer Markdown.
fn raw_blocks(text: &str) -> Vec<Block> {
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| Block::Para(vec![Span { text: l.to_string(), ..Default::default() }])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Result<Value, String> {
        Ok(json!({"response": text, "synthetic": false}))
    }

    fn margin() -> Margin {
        Margin { claude: true, cost: Some(0.06), ..Default::default() }
    }

    #[test]
    fn las_preguntas_van_de_una_en_una_y_en_orden() {
        let (mut m, now) = (margin(), Instant::now());
        m.about(3, "TTL", 0);
        m.btw(5, "¿qué fichero era?");
        let (a, req) = m.next(now).unwrap();
        assert_eq!((req["subtype"].as_str(), req["history"].as_array().map(Vec::len)), (Some("side_question"), Some(0)));
        assert!(req["question"].as_str().unwrap().contains("<cita>\nTTL\n</cita>\n¿Qué es esto?"), "{req}");
        assert!(m.next(now).is_none(), "la segunda espera a la primera");
        m.answer(a, ok("Una hora."), now);
        assert_eq!(m.notes[0].last_answer(), Some("Una hora."));
        let (_, req) = m.next(now).unwrap();
        assert_eq!(req["question"], "¿qué fichero era?");
        assert!(m.notes[1].waiting() && m.next(now).is_none());
    }

    #[test]
    fn seguir_preguntando_manda_lo_anterior_de_esa_nota() {
        let (mut m, now) = (margin(), Instant::now());
        m.btw(0, "otra");
        m.about(1, "TTL", 0);
        for text in ["A.", "B."] {
            let (id, _) = m.next(now).unwrap();
            m.answer(id, ok(text), now);
        }
        m.notes[1].draft = " ¿y si caduca? ".into();
        m.follow(2);
        m.notes[1].draft = "otra más".into();
        m.follow(2);
        assert_eq!((m.notes[1].turns.len(), m.notes[1].draft.as_str()), (2, "otra más"), "con una en marcha no sale otra");
        let (_, req) = m.next(now).unwrap();
        assert_eq!((req["question"].as_str(), req["history"].as_array().map(Vec::len)), (Some("¿y si caduca?"), Some(1)), "solo lo de su nota");
        assert_eq!(req["history"][0]["response"], "B.");
        assert_eq!(m.notes[1].cost(), Some(0.12));
    }

    #[test]
    fn ocupado_vuelve_a_la_cola_y_espera() {
        let (mut m, now) = (margin(), Instant::now());
        m.about(0, "TTL", 0);
        let (id, _) = m.next(now).unwrap();
        m.answer(id, Err("side_question_busy".into()), now);
        assert!(m.notes[0].waiting() && m.next(now).is_none() && m.wait(now).is_some());
        assert_eq!(m.next(now + BUSY_WAIT).map(|n| n.0), Some(id));
        m.close(id);
        m.answer(id, Err("side_question_busy".into()), now);
        assert!(m.next(now + BUSY_WAIT * 2).is_none(), "cerrada, no se repite");
    }

    #[test]
    fn sin_la_peticion_deja_de_ofrecerse_y_lo_dice() {
        let (mut m, now) = (margin(), Instant::now());
        m.about(0, "TTL", 0);
        m.about(0, "caché", 1);
        assert!(m.offered());
        let (id, _) = m.next(now).unwrap();
        m.answer(id, Err("Unsupported control request subtype: side_question".into()), now);
        assert!(!m.offered() && m.next(now).is_none());
        assert!(m.notes.iter().all(|n| matches!(&n.turns[0].answer, Some(Err(e)) if e == MISSING)));
        // Otro fallo se dice en su nota y se puede volver a preguntar.
        let mut m = margin();
        m.about(0, "TTL", 0);
        let (id, _) = m.next(now).unwrap();
        m.answer(id, Ok(json!({"response": "(No answer available)", "synthetic": true})), now);
        assert!(m.offered() && matches!(&m.notes[0].turns[0].answer, Some(Err(_))));
    }

    #[test]
    fn clear_quita_las_notas_y_una_contestacion_tardia_no_molesta() {
        let (mut m, now) = (margin(), Instant::now());
        m.about(0, "TTL", 0);
        let (id, _) = m.next(now).unwrap();
        m.clear();
        m.btw(0, "nueva");
        assert!(m.next(now).is_none(), "Claude Code sigue con la anterior");
        m.answer(id, ok("tarde"), now);
        assert!(m.notes.len() == 1 && m.notes[0].waiting());
        assert!(m.next(now).is_some());
    }

    #[test]
    fn la_cita_se_acorta_y_el_titulo_tambien() {
        let long = format!("{}{}", "a".repeat(5000), "z".repeat(5000));
        let q = quoted(&long);
        assert!(q.starts_with("<cita>\naaa") && q.ends_with("zzz\n</cita>") && q.contains("[…]"));
        assert!(q.chars().count() < QUOTE_MAX + 40);
        assert_eq!(short("dos  líneas\nseguidas", 40), "dos líneas seguidas");
        assert_eq!(short("La llama check_live cada 2 segundos", 28), "La llama check_live cada 2 s…");
    }

    #[test]
    fn dibujalo_dice_que_bloques_hay_y_se_pinta() {
        let (mut m, now) = (margin(), Instant::now());
        assert!(ABOUT[DRAW].0 == "Dibújalo" && REWRITE[DRAW].0 == "Dibújalo");
        m.rewrite(0, "El aviso sale dos veces.", DRAW);
        m.about(0, "TTL", DRAW);
        for _ in 0..2 {
            let (id, req) = m.next(now).unwrap();
            assert!(req["question"].as_str().unwrap().contains(crate::context::VISUAL_TEXT), "{req}");
            m.answer(id, ok("Así:\n\n```pasos\n[x] uno\n```"), now);
        }
        assert!(m.notes.iter().all(|n| matches!(&n.turns[0].answer, Some(Ok(a)) if matches!(&a.blocks[1], Block::Code { lang, .. } if lang == "pasos"))));
        assert_eq!(m.notes[0].cost(), Some(0.06), "con su precio, como los demás");
    }

    #[test]
    fn slack_se_ensena_tal_cual_y_se_pasa_entero() {
        let (mut m, now) = (margin(), Instant::now());
        m.rewrite(0, "El aviso sale dos veces.", SLACK);
        let (id, req) = m.next(now).unwrap();
        assert!(req["question"].as_str().unwrap().contains("«El aviso sale dos veces.»"), "{req}");
        m.answer(id, ok("*Aviso arreglado*\n\n• causa\n• cambio"), now);
        let Some(Ok(a)) = &m.notes[0].turns[0].answer else { panic!() };
        let lines: Vec<&str> = a.blocks.iter().map(|b| if let Block::Para(s) = b { s[0].text.as_str() } else { "" }).collect();
        assert_eq!(lines, ["*Aviso arreglado*", "• causa", "• cambio"]);
        assert!(m.notes[0].as_message().contains("«Para Slack»: *Aviso arreglado*\n\n• causa"));
    }
}
