//! El Lienzo en un chat: le da a Claude sus herramientas (un servidor MCP que vive aquí, `lienzo_tools.rs`), pasa cada llamada al
//! panel (`ChatAction::Lienzo`) y enseña sus permisos en la tarjeta de siempre.
//!
//! Se ponen con `mcp_set_servers`, sin configurar nada y sin tocar los servidores del usuario. Entran en cuanto el Lienzo está
//! delante y salen con el primer mensaje después de cerrarlo: abrir y cerrar sin escribir no gasta nada.

use super::*;
use crate::lienzo::{Call, HandsOn, Question};
use crate::lienzo_tools::{self as tools, Rules, SERVER, Served};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

type Asked = (Question, mpsc::Sender<bool>);

pub(super) struct Hands {
    /// El Lienzo está abierto y el usuario se las deja.
    want: bool,
    /// Claude Code ya las tiene.
    on: bool,
    /// Ha salido algún mensaje con ellas: lo que ocupan ya está en el contexto.
    paid: bool,
    /// «Permitir siempre en esta sesión», para las webs de este equipo.
    trusted: bool,
    /// Lo que preguntan los hilos de las herramientas, y los permisos sin contestar por su id.
    asked: (mpsc::Sender<Asked>, mpsc::Receiver<Asked>),
    waiting: HashMap<String, mpsc::Sender<bool>>,
    /// Llamadas en marcha, por su id: Claude Code las puede cancelar.
    calls: HashMap<String, Arc<AtomicBool>>,
    count: u64,
}

impl Default for Hands {
    fn default() -> Hands {
        Hands { want: false, on: false, paid: false, trusted: false, asked: mpsc::channel(), waiting: HashMap::new(), calls: HashMap::new(), count: 0 }
    }
}

impl ChatPane {
    /// `App` lo dice en cada frame. `open`: el visor está abierto y el usuario deja usar el Lienzo; quien ya lo tenía lo conserva.
    /// `front`: el Lienzo se ve, con este chat delante.
    pub fn offer_lienzo(&mut self, open: bool, front: bool) {
        let want = (front || open && self.hands.want) && !self.acp();
        if want != self.hands.want {
            self.set_lienzo(want);
        }
    }

    fn set_lienzo(&mut self, want: bool) {
        self.hands.want = want;
        if want {
            self.lienzo_attach();
        } else {
            self.lienzo_cut();
        }
    }

    /// Lo que tenga a medias no sigue.
    fn lienzo_cut(&mut self) {
        self.hands.calls.drain().for_each(|(_, gone)| gone.store(true, Ordering::Relaxed));
    }

    pub fn lienzo(&self) -> HandsOn {
        match (self.acp(), self.hands.want) {
            (true, _) => HandsOn::No,
            (_, false) => HandsOn::Off,
            _ if self.hands.on && self.hands.paid => HandsOn::On,
            _ => HandsOn::Ready,
        }
    }

    /// Con `claude` en marcha, le da las herramientas. Sin él, van al arrancar (`start`).
    pub(super) fn lienzo_attach(&mut self) {
        if self.hands.on || !self.hands.want {
            return;
        }
        if let Some(Engine::Claude(c)) = self.engine.as_mut()
            && let Ok(id) = c.control(json!({ "subtype": "mcp_set_servers", "servers": { SERVER: { "type": "sdk", "name": SERVER } } }))
        {
            self.asks.insert(id, Ask::Plain);
            self.hands.on = true;
        }
    }

    /// Antes de cada mensaje: si el Lienzo ya no está, Claude lo deja de tener.
    pub(super) fn lienzo_before_send(&mut self) {
        if self.hands.want {
            self.lienzo_attach();
        } else if self.hands.on
            && let Some(Engine::Claude(c)) = self.engine.as_mut()
            && let Ok(id) = c.control(json!({ "subtype": "mcp_set_servers", "servers": {} }))
        {
            self.asks.insert(id, Ask::Plain);
            (self.hands.on, self.hands.paid) = (false, false);
        }
        self.hands.paid |= self.hands.on;
    }

    /// El proceso ya no está: con él se van sus llamadas y sus permisos.
    pub(super) fn lienzo_gone(&mut self) {
        (self.hands.on, self.hands.paid) = (false, false);
        self.hands.waiting.clear();
        self.lienzo_cut();
    }

    /// Un evento que es del Lienzo y de nadie más. `true`: no sigue.
    pub(super) fn lienzo_event(&mut self, e: &Event, out: &mut Vec<ChatAction>) -> bool {
        match e {
            Event::Mcp { id, message } => {
                self.lienzo_message(id, message, out);
                true
            }
            // Claude Code pregunta antes de usar cada herramienta. Las de aquí las decide Arusty al ir a actuar, con la dirección que la
            // página tenga entonces (`lienzo_tools::gate`): preguntar ahora sería preguntar dos veces, y sobre un sitio que puede
            // cambiar. Si quien pregunta es un hook (la guardia), su tarjeta sale como siempre.
            Event::Permission(p) if p.lienzo && self.hands.on && p.reason.is_none() => {
                if let Some(e) = &self.engine {
                    let _ = e.answer(&p.id, &Answer::Allow { input: p.input.clone(), permissions: None });
                }
                true
            }
            _ => false,
        }
    }

    fn lienzo_message(&mut self, request: &str, message: &Value, out: &mut Vec<ChatAction>) {
        let Some(Engine::Claude(c)) = &self.engine else { return };
        let reply = c.mcp_replier(request);
        match tools::serve(message) {
            Served::Reply(r) => reply(r),
            Served::Cancel(id) => {
                if let Some(gone) = self.hands.calls.remove(&id.to_string()) {
                    gone.store(true, Ordering::Relaxed);
                }
                reply(json!({ "jsonrpc": "2.0", "id": 0, "result": {} }));
            }
            Served::Call { id, .. } if !self.hands.want => reply(tools::answer(&id, Err("El usuario ha cerrado el Lienzo. Sigue sin él.".into()))),
            Served::Call { id, tool, args } => {
                let gone = Arc::new(AtomicBool::new(false));
                self.hands.calls.retain(|_, g| Arc::strong_count(g) > 1);
                self.hands.calls.insert(id.to_string(), gone.clone());
                let (asked, wake) = (std::sync::Mutex::new(self.hands.asked.0.clone()), self.wake.clone());
                out.push(ChatAction::Lienzo(Box::new(Call {
                    tool,
                    args,
                    rules: Rules { mode: self.state.mode.clone(), mission: self.mission_open(), trusted: self.hands.trusted },
                    root: self.launch.cwd.clone(),
                    who: (self.state.model.clone(), self.effort.clone()),
                    ask: Arc::new(move |q| {
                        let (tx, rx) = mpsc::channel();
                        let _ = asked.lock().unwrap_or_else(|e| e.into_inner()).send((q, tx));
                        wake();
                        rx
                    }),
                    gone,
                    reply: Box::new(move |r| reply(tools::answer(&id, r))),
                })));
            }
        }
    }

    /// Enseña lo que preguntan las herramientas y olvida lo que ya no tiene tarjeta (se cortó el turno).
    pub(super) fn lienzo_poll(&mut self, out: &mut Vec<ChatAction>) {
        while let Ok((q, tx)) = self.hands.asked.1.try_recv() {
            self.hands.count += 1;
            let id = format!("arusty-lienzo-{}", self.hands.count);
            self.hands.waiting.insert(id.clone(), tx);
            // Al abrir, el sitio ya es lo que se pregunta.
            let place = (q.place != q.what).then(|| format!("En {}", q.place));
            let p = Permission {
                id,
                tool: "el Lienzo".into(),
                input: q.what.into(),
                description: place,
                suggestions: if q.always { json!([SERVER]) } else { Value::Null },
                reason: Some(q.why),
                no_always: !q.always,
                lienzo: true,
                ..Default::default()
            };
            for e in self.state.on_event(Event::Permission(p)) {
                self.apply(e, out);
            }
        }
        let s = &self.state;
        self.hands.waiting.retain(|id, _| s.permission.iter().chain(&s.waiting).any(|p| p.id == *id));
    }

    /// La respuesta a un permiso del Lienzo. `false`: es de otro.
    pub(super) fn lienzo_answer(&mut self, id: &str, answer: &Answer) -> bool {
        let Some(tx) = self.hands.waiting.remove(id) else { return false };
        self.hands.trusted |= matches!(answer, Answer::Allow { permissions: Some(_), .. });
        let _ = tx.send(matches!(answer, Answer::Allow { .. }));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane() -> ChatPane {
        let launch = Launch { program: "claude".into(), account: None, scope: false, cwd: "/tmp".into(), agent: stats::Agent::Claude, fork: None, env: vec![], mode: "default" };
        ChatPane::new("s1".into(), String::new(), launch, || {})
    }

    fn question(always: bool) -> Question {
        Question { tool: tools::Tool::Press, what: "Pulsa «Pagar»".into(), why: "Es una web de fuera: https://x.dev".into(), place: "https://x.dev/a".into(), always }
    }

    #[test]
    fn un_permiso_del_lienzo_sale_en_la_tarjeta_y_vuelve_a_su_hilo() {
        let mut p = pane();
        let mut out = vec![];
        let (tx, rx) = mpsc::channel();
        p.hands.asked.0.send((question(true), tx)).unwrap();
        p.lienzo_poll(&mut out);
        let card = p.state.permission.clone().unwrap();
        assert_eq!((card.tool.as_str(), card.description.as_deref(), card.no_always), ("el Lienzo", Some("En https://x.dev/a"), false));
        assert!(matches!(&out[..], [ChatAction::Asked(_)]));
        p.answer(&card.id, Answer::Allow { input: Value::Null, permissions: Some(json!([])) }, &mut out);
        assert_eq!((rx.try_recv(), p.hands.trusted, p.state.permission.is_none()), (Ok(true), true, true));
        let (tx, rx) = mpsc::channel();
        p.hands.asked.0.send((question(false), tx)).unwrap();
        p.lienzo_poll(&mut out);
        let card = p.state.permission.clone().unwrap();
        assert!(card.no_always, "fuera, cada vez");
        p.answer(&card.id, Answer::Deny { message: String::new() }, &mut out);
        assert_eq!(rx.try_recv(), Ok(false));
    }

    #[test]
    fn al_cortar_el_turno_el_permiso_no_se_queda_esperando() {
        let mut p = pane();
        let (tx, rx) = mpsc::channel();
        p.hands.asked.0.send((question(false), tx)).unwrap();
        p.lienzo_poll(&mut vec![]);
        p.state.on_event(Event::TurnEnd { error: true, reason: String::new(), usage: Value::Null });
        p.lienzo_poll(&mut vec![]);
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn solo_se_da_por_bueno_lo_de_su_servidor_y_sin_un_hook_de_por_medio() {
        let mut p = pane();
        let ask = |lienzo: bool, reason: Option<&str>| Event::Permission(Permission { id: "r".into(), tool: "mcp__lienzo__pulsar".into(), lienzo, reason: reason.map(String::from), ..Default::default() });
        assert!(!p.lienzo_event(&ask(true, None), &mut vec![]), "sin haberlo puesto, se pregunta");
        p.hands.on = true;
        assert!(p.lienzo_event(&ask(true, None), &mut vec![]));
        assert!(!p.lienzo_event(&ask(true, Some("Misión: no")), &mut vec![]), "la guardia manda");
        assert!(!p.lienzo_event(&ask(false, None), &mut vec![]), "otro servidor con el mismo nombre");
    }

    #[test]
    fn sin_el_lienzo_delante_nadie_lo_recibe_y_al_quitarlo_se_corta_lo_que_haya() {
        let mut p = pane();
        p.offer_lienzo(true, false);
        assert_eq!(p.lienzo(), HandsOn::Off, "con el visor en Ficheros, un chat nuevo no lo paga");
        p.offer_lienzo(true, true);
        let gone = Arc::new(AtomicBool::new(false));
        p.hands.calls.insert("1".into(), gone.clone());
        p.offer_lienzo(true, false);
        assert!(p.lienzo() == HandsOn::Ready && !gone.load(Ordering::Relaxed), "mirar otro modo no se lo quita");
        p.offer_lienzo(false, false);
        assert!(p.lienzo() == HandsOn::Off && gone.load(Ordering::Relaxed));
    }

    #[test]
    fn lo_que_dice_el_panel_de_las_herramientas() {
        let mut p = pane();
        assert_eq!(p.lienzo(), HandsOn::Off);
        p.offer_lienzo(true, true);
        assert_eq!(p.lienzo(), HandsOn::Ready);
        (p.hands.on, p.hands.paid) = (true, true);
        assert_eq!(p.lienzo(), HandsOn::On);
        p.lienzo_gone();
        assert_eq!(p.lienzo(), HandsOn::Ready, "un proceso nuevo las vuelve a pedir");
    }
}
