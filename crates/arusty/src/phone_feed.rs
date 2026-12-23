//! Lo que ve cambiar el móvil: la lista de sesiones, el aspecto y la conversación abierta. El hilo principal publica en
//! `Board`; cada petición `cambios` del puente espera ahí, en su hilo, hasta que hay algo más nuevo de lo que el móvil ya
//! tiene. Todo lleva un número (`rev`) que solo crece: tras un corte, el móvil manda el último que vio y recibe justo lo que
//! falta. Sin egui.

use crate::conversation::{Item, Reader, Update};
use crate::ctl::{Reply, cut};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Lo que espera `cambios` como mucho aunque el puente pida más.
pub const WAIT_MAX: Duration = Duration::from_secs(20);
/// Cada cuánto se mira si el transcript de la sesión abierta ha crecido (un `stat`), solo con el móvil mirándola.
const POLL: Duration = Duration::from_millis(200);
/// Mensajes de una página: los últimos al abrir y los anteriores al subir.
const PAGE: usize = 40;
/// Con más cambios que estos desde la última vez, el móvil recibe la última página y no todos.
const BURST: usize = 80;
/// Sin peticiones durante este tiempo, nadie mira: el hilo principal deja de publicar.
const IDLE: Duration = Duration::from_secs(30);
/// Una conversación leída que nadie mira se suelta pasado este tiempo.
const KEEP: Duration = Duration::from_secs(90);
/// Conversaciones leídas a la vez.
const MAX_FOLLOWS: usize = 3;
/// Caracteres del resultado y del cambio de una herramienta.
const RESULT_MAX: usize = 1500;
const DIFF_MAX: usize = 4000;

/// Lo que el móvil ya tiene, en una petición `cambios`.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    /// `rev` de la lista de sesiones; 0, ninguna.
    pub list: u64,
    /// La conversación abierta y su `rev` (`None`: aún no tiene nada de ella).
    pub open: Option<(String, Option<u64>)>,
    pub wait: Duration,
}

#[derive(Default)]
struct State {
    rev: u64,
    /// Con una `rev` menor que esta hace falta la lista entera: alguna sesión salió de ella.
    base: u64,
    sessions: HashMap<String, (u64, Value)>,
    look: (u64, Value),
    asked: Option<Instant>,
    published: Option<Instant>,
}

#[derive(Default)]
pub struct Board {
    state: Mutex<State>,
    news: Condvar,
    follows: Mutex<HashMap<String, Arc<Mutex<Follow>>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Board {
    /// Si el móvil mira ahora: solo entonces merece la pena publicar. De paso suelta lo que ya nadie lee.
    pub fn watched(&self) -> bool {
        lock(&self.follows).retain(|_, f| f.try_lock().map_or(true, |f| f.used.elapsed() < KEEP));
        lock(&self.state).asked.is_some_and(|t| t.elapsed() < IDLE)
    }

    /// La lista publicada es de hace rato: antes de contestar hay que pedir otra al hilo principal.
    pub fn stale(&self) -> bool {
        let mut s = lock(&self.state);
        s.asked = Some(Instant::now());
        s.published.is_none_or(|t| t.elapsed() > Duration::from_secs(5))
    }

    /// Lo que hay ahora: las sesiones (`ctl::answer_read`) y el aspecto. Despierta a quien espera si algo cambió.
    pub fn publish(&self, sessions: Vec<Value>, look: Value) {
        let mut s = lock(&self.state);
        let rev = s.rev + 1;
        let mut changed = false;
        let before = s.sessions.len();
        let mut next = HashMap::with_capacity(sessions.len());
        for v in sessions {
            let Some(id) = v["id"].as_str().map(str::to_string) else { continue };
            let entry = match s.sessions.remove(&id) {
                Some((r, old)) if old == v => (r, old),
                _ => {
                    changed = true;
                    (rev, v)
                }
            };
            next.insert(id, entry);
        }
        // Lo que queda sin recoger ya no está en la lista.
        if !s.sessions.is_empty() || (before == 0 && s.published.is_none()) {
            (s.base, changed) = (rev, true);
        }
        s.sessions = next;
        if s.look.1 != look {
            (s.look, changed) = ((rev, look), true);
        }
        s.published = Some(Instant::now());
        if changed {
            s.rev = rev;
            self.news.notify_all();
        }
    }

    /// Lo nuevo de la lista y el aspecto desde `since`.
    fn list_news(s: &State, since: u64) -> Option<Value> {
        // Una `rev` que aún no existe es de otra ventana de Arusty: se empieza de cero.
        let since = if since > s.rev { 0 } else { since };
        if since == s.rev {
            return None;
        }
        let whole = since < s.base;
        let list: Vec<&Value> = s.sessions.values().filter(|(r, _)| whole || *r > since).map(|(_, v)| v).collect();
        let mut out = json!({ "lista": s.rev, "completa": whole, "sesiones": list });
        if s.look.0 > since || whole {
            out["aspecto"] = s.look.1.clone();
        }
        Some(out)
    }

    /// Contesta `cambios`: espera hasta que haya algo que el móvil no tenga o pase `ask.wait`, y entonces solo lleva `lista`.
    pub fn wait(&self, ask: &Ask) -> Reply {
        let until = Instant::now() + ask.wait.min(WAIT_MAX);
        let follow = match &ask.open {
            None => None,
            Some((id, since)) => match self.follow(id) {
                Some(f) => Some((f, *since)),
                None => return Reply::bad(format!("no hay ninguna sesión «{id}»")),
            },
        };
        loop {
            let talk = follow.as_ref().and_then(|(f, since)| lock(f).news(*since));
            let mut s = lock(&self.state);
            s.asked = Some(Instant::now());
            let list = Board::list_news(&s, ask.list);
            let now = Instant::now();
            if talk.is_some() || list.is_some() || now >= until {
                let mut out = list.unwrap_or_else(|| json!({ "lista": s.rev }));
                if let Some(t) = talk {
                    out["conversacion"] = t;
                }
                return Reply::good(out);
            }
            let nap = (until - now).min(if follow.is_some() { POLL } else { Duration::from_secs(5) });
            drop(self.news.wait_timeout(s, nap));
        }
    }

    /// Contesta `anteriores`: los mensajes de `session` de antes del número `before`.
    pub fn older(&self, session: &str, before: usize) -> Reply {
        let Some(f) = self.follow(session) else { return Reply::bad(format!("no hay ninguna sesión «{session}»")) };
        let mut f = lock(&f);
        f.read();
        Reply::good(f.page(before))
    }

    /// La conversación `id`, leída o por leer. Solo de una sesión de la lista: el id llega del móvil.
    fn follow(&self, id: &str) -> Option<Arc<Mutex<Follow>>> {
        if !lock(&self.state).sessions.contains_key(id) {
            return None;
        }
        let mut all = lock(&self.follows);
        if !all.contains_key(id) && all.len() >= MAX_FOLLOWS {
            let oldest = all.iter().filter_map(|(k, f)| Some((f.try_lock().ok()?.used, k.clone()))).min().map(|(_, k)| k);
            oldest.map(|k| all.remove(&k));
        }
        Some(all.entry(id.to_string()).or_insert_with(|| Arc::new(Mutex::new(Follow::new(id)))).clone())
    }
}

/// Una conversación leída del transcript por incrementos. La `rev` de cada mensaje es el número de la línea que lo puso o
/// lo cambió por última vez (el resultado de una herramienta llega líneas después): sale igual aunque se lea otra vez.
struct Follow {
    session: String,
    source: Option<(PathBuf, Reader)>,
    searched: Option<Instant>,
    offset: u64,
    line: u64,
    /// Un mensaje por ítem de la conversación; `None` si no se enseña (el razonamiento).
    rows: Vec<(u64, Option<Value>)>,
    used: Instant,
}

impl Follow {
    fn new(session: &str) -> Follow {
        Follow { session: session.into(), source: None, searched: None, offset: 0, line: 0, rows: vec![], used: Instant::now() }
    }

    /// Lee lo que haya nuevo en el transcript. Si es más corto que lo leído, es otro: se empieza de cero.
    fn read(&mut self) {
        self.used = Instant::now();
        if self.source.is_none() {
            // Una sesión recién abierta aún no tiene transcript: se busca una vez por segundo.
            if self.searched.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
                return;
            }
            self.searched = Some(Instant::now());
            let found = crate::agents::Finder::default().find(&crate::sessions::Roots::default_for_home(), &self.session);
            self.source = found.map(|(agent, path)| (path, Reader::new(agent)));
        }
        let Some((path, reader)) = &mut self.source else { return };
        let zst = path.extension().is_some_and(|e| e == "zst");
        let len = std::fs::metadata(&*path).map_or(0, |m| m.len());
        if (zst && self.line > 0) || len == self.offset {
            return;
        }
        if len < self.offset && !zst {
            *self = Follow::new(&self.session);
            return self.read();
        }
        let (rows, line) = (&mut self.rows, &mut self.line);
        self.offset = crate::agents::read_lines(path, self.offset, |text| {
            *line += 1;
            let u: Update = reader.feed(text);
            for (i, item) in u.changed {
                if let Some(slot) = rows.get_mut(i) {
                    *slot = (*line, row(i, &item));
                }
            }
            for item in u.appended {
                rows.push((*line, row(rows.len(), &item)));
            }
            true
        });
    }

    /// Lo nuevo desde la línea `since`. Sin ella, con una que no existe o con demasiados cambios, la última página
    /// con `reinicio`: el móvil tira lo que tenía.
    fn news(&mut self, since: Option<u64>) -> Option<Value> {
        self.read();
        if let Some(n) = since.filter(|n| *n <= self.line) {
            if n == self.line {
                return None;
            }
            let items: Vec<&Value> = self.rows.iter().filter(|(r, v)| *r > n && v.is_some()).filter_map(|(_, v)| v.as_ref()).collect();
            if items.len() <= BURST {
                return Some(json!({ "sesion": self.session, "rev": self.line, "mensajes": items }));
            }
        }
        let mut out = self.page(self.rows.len());
        (out["reinicio"], out["rev"]) = (json!(true), json!(self.line));
        Some(out)
    }

    /// Los `PAGE` últimos mensajes de antes del número `before`; `mas`, si quedan otros antes.
    fn page(&self, before: usize) -> Value {
        let mut older = self.rows[..before.min(self.rows.len())].iter().filter_map(|(_, v)| v.as_ref()).rev();
        let mut items: Vec<&Value> = older.by_ref().take(PAGE).collect();
        items.reverse();
        json!({ "sesion": self.session, "mensajes": items, "mas": older.next().is_some() })
    }
}

/// Un mensaje para el móvil; `n` es su número en la conversación, que no cambia nunca. El razonamiento no sale.
fn row(n: usize, item: &Item) -> Option<Value> {
    Some(match item {
        Item::User { text, at_ms } => json!({ "n": n, "tipo": "usuario", "texto": text, "at": at_ms }),
        Item::Steer { text, at_ms } => json!({ "n": n, "tipo": "usuario", "texto": text, "at": at_ms, "a_medias": true }),
        Item::Reply { text, at_ms } => json!({ "n": n, "tipo": "respuesta", "texto": text, "at": at_ms }),
        Item::Note { text, author, at_ms } => json!({ "n": n, "tipo": "nota", "texto": text, "at": at_ms, "autor": author }),
        Item::Interrupted => json!({ "n": n, "tipo": "corte" }),
        Item::Tool { name, summary, result, error, edit, .. } => {
            let mut v = json!({ "n": n, "tipo": "herramienta", "nombre": name, "resumen": summary, "acabada": result.is_some(), "error": error });
            if let Some(r) = result.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                v["resultado"] = json!(cut(r, RESULT_MAX));
            }
            if let Some(e) = edit {
                (v["mas"], v["menos"], v["cambio"]) = (json!(e.added), json!(e.removed), json!(cut(&e.diff, DIFF_MAX)));
            }
            v
        }
        Item::Thinking { .. } => return None,
    })
}

/// El aspecto para la página: la skin elegida, si el fondo es claro y los colores de `skins::look` y `skins::chrome`.
pub fn look_json(look: &crate::skins::Look, c: &crate::skins::Chrome) -> Value {
    let hex = |[r, g, b]: crate::config::Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    json!({
        "skin": look.skin.key(),
        "claro": look.bg.iter().map(|&x| u32::from(x)).sum::<u32>() > 384,
        "colores": {
            "fondo": hex(look.bg), "texto": hex(look.fg), "suave": hex(look.weak), "acento": hex(look.accent), "error": hex(look.error),
            "tu-fondo": hex(look.user_bg), "tu-texto": hex(look.user_fg),
            "barra": hex(c.side_bg), "franja": hex(c.band_bg), "franja-texto": hex(c.band_fg), "foco": hex(c.focus_bg), "foco-texto": hex(c.focus_fg),
            "espera": hex(c.wait), "corre": hex(c.run), "cerrada": hex(c.closed), "bien": hex(c.env[2]), "info": hex(c.env[3]),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, state: &str) -> Value {
        json!({ "id": id, "estado": state })
    }

    fn ask(list: u64) -> Ask {
        Ask { list, open: None, wait: Duration::ZERO }
    }

    fn data(r: Reply) -> Value {
        assert!(r.ok, "{r:?}");
        r.datos.unwrap()
    }

    fn ids(v: &Value) -> Vec<&str> {
        let mut l: Vec<&str> = v["sesiones"].as_array().map(|l| l.iter().filter_map(|s| s["id"].as_str()).collect()).unwrap_or_default();
        l.sort();
        l
    }

    #[test]
    fn la_lista_solo_manda_lo_que_cambia() {
        let b = Board::default();
        assert!(b.stale());
        b.publish(vec![session("a", "corriendo"), session("b", "cerrada")], json!({"skin": "pixel"}));
        assert!(!b.stale() && b.watched());
        let all = data(b.wait(&ask(0)));
        assert_eq!((ids(&all), &all["completa"], &all["aspecto"]["skin"]), (vec!["a", "b"], &json!(true), &json!("pixel")));
        let rev = all["lista"].as_u64().unwrap();

        // Lo mismo otra vez: nada.
        b.publish(vec![session("a", "corriendo"), session("b", "cerrada")], json!({"skin": "pixel"}));
        assert_eq!(data(b.wait(&ask(rev))), json!({ "lista": rev }));

        b.publish(vec![session("a", "tu-turno"), session("b", "cerrada")], json!({"skin": "pixel"}));
        let one = data(b.wait(&ask(rev)));
        assert_eq!((ids(&one), &one["completa"], one.get("aspecto")), (vec!["a"], &json!(false), None));

        b.publish(vec![session("a", "tu-turno"), session("b", "cerrada")], json!({"skin": "retro"}));
        let look = data(b.wait(&ask(one["lista"].as_u64().unwrap())));
        assert_eq!((ids(&look).len(), &look["aspecto"]["skin"]), (0, &json!("retro")));

        // Al salir una sesión, la lista entera; también para quien se quedó atrás y para una `rev` de otra ventana.
        b.publish(vec![session("a", "tu-turno")], json!({"skin": "retro"}));
        for since in [rev, look["lista"].as_u64().unwrap(), 9999] {
            let r = data(b.wait(&ask(since)));
            assert_eq!((ids(&r), &r["completa"]), (vec!["a"], &json!(true)), "{since}");
        }
    }

    #[test]
    fn quien_espera_despierta_en_cuanto_algo_cambia() {
        let b = Arc::new(Board::default());
        b.publish(vec![session("a", "corriendo")], Value::Null);
        let rev = data(b.wait(&ask(0)))["lista"].as_u64().unwrap();
        let b2 = b.clone();
        let t = Instant::now();
        let h = std::thread::spawn(move || (data(b2.wait(&Ask { wait: Duration::from_secs(10), ..ask(rev) })), t.elapsed()));
        std::thread::sleep(Duration::from_millis(50));
        b.publish(vec![session("a", "permiso")], Value::Null);
        let (r, took) = h.join().unwrap();
        assert_eq!(r["sesiones"][0]["estado"], "permiso");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn solo_sigue_sesiones_de_la_lista() {
        let b = Board::default();
        b.publish(vec![session("a", "corriendo")], Value::Null);
        for id in ["../../etc/passwd", "-r", "b"] {
            let r = b.wait(&Ask { open: Some((id.into(), None)), ..ask(0) });
            // El puente distingue este error de un fallo pasajero por cómo empieza (`puente::NO_SESSION` en `crates/movil`).
            assert!(!r.ok && r.error.is_some_and(|e| e.starts_with("no hay ninguna sesión")), "{id}");
            assert!(!b.older(id, 10).ok, "{id}");
        }
        assert!(lock(&b.follows).is_empty());
    }

    /// Un transcript en un fichero temporal y la conversación que lo sigue.
    struct Temp(PathBuf, Follow);

    impl Temp {
        fn new(name: &str) -> Temp {
            let path = std::env::temp_dir().join(format!("arusty-movil-{name}-{}.jsonl", std::process::id()));
            std::fs::write(&path, "").unwrap();
            let f = Follow { source: Some((path.clone(), Reader::new(stats::Agent::Claude))), ..Follow::new("s") };
            Temp(path, f)
        }

        fn add(&self, line: Value) {
            use std::io::Write;
            writeln!(std::fs::OpenOptions::new().append(true).open(&self.0).unwrap(), "{line}").unwrap();
        }

        fn reply(&self, id: usize, block: Value) {
            self.add(json!({"type": "assistant", "message": {"id": format!("m{id}"), "content": [block]}}));
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn numbers(v: &Value) -> Vec<u64> {
        v["mensajes"].as_array().unwrap().iter().map(|m| m["n"].as_u64().unwrap()).collect()
    }

    /// Un corte entre la orden y su resultado: al volver con su última `rev`, el móvil recibe el resultado y lo que siguió,
    /// una vez cada cosa, y con el mismo número aunque Arusty haya vuelto a leer el fichero.
    #[test]
    fn tras_un_corte_llega_lo_que_falta_y_nada_dos_veces() {
        let mut t = Temp::new("corte");
        t.add(json!({"type": "user", "message": {"role": "user", "content": "prueba"}}));
        t.reply(1, json!({"type": "thinking", "thinking": "hmm"}));
        t.reply(1, json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}));
        let first = t.1.news(None).unwrap();
        assert_eq!((numbers(&first), &first["reinicio"], &first["mas"]), (vec![0, 2], &json!(true), &json!(false)));
        assert_eq!(first["mensajes"][1]["acabada"], false);
        let rev = first["rev"].as_u64();
        assert_eq!(t.1.news(rev), None);

        t.add(json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "a.txt"}]}}));
        t.reply(2, json!({"type": "text", "text": "Hay un fichero."}));
        let next = t.1.news(rev).unwrap();
        assert_eq!((numbers(&next), next.get("reinicio")), (vec![2, 3], None));
        assert_eq!((&next["mensajes"][0]["resultado"], &next["mensajes"][1]["texto"]), (&json!("a.txt"), &json!("Hay un fichero.")));
        assert_eq!(t.1.news(next["rev"].as_u64()), None);

        let mut again = Follow { source: Some((t.0.clone(), Reader::new(stats::Agent::Claude))), ..Follow::new("s") };
        assert_eq!(again.news(rev).unwrap(), next, "leído otra vez, sale lo mismo");
        // Una `rev` que el fichero no tiene es de otro: página nueva.
        assert_eq!(again.news(Some(999)).unwrap()["reinicio"], true);
    }

    #[test]
    fn los_anteriores_salen_por_paginas_sin_huecos() {
        let mut t = Temp::new("paginas");
        for i in 0..100 {
            t.reply(i, json!({"type": "text", "text": format!("mensaje {i}")}));
        }
        let last = t.1.news(None).unwrap();
        assert_eq!((numbers(&last), &last["mas"]), ((60..100).collect::<Vec<_>>(), &json!(true)));
        let middle = t.1.page(60);
        assert_eq!((numbers(&middle), &middle["mas"]), ((20..60).collect::<Vec<_>>(), &json!(true)));
        let first = t.1.page(20);
        assert_eq!((numbers(&first), &first["mas"]), ((0..20).collect::<Vec<_>>(), &json!(false)));
        assert!(numbers(&t.1.page(0)).is_empty());
        // Muchos cambios de golpe: la última página, no los cien.
        assert_eq!(t.1.news(Some(1)).unwrap()["reinicio"], true);
        assert_eq!(numbers(&t.1.news(Some(95)).unwrap()), (95..100).collect::<Vec<_>>());
    }

    #[test]
    fn un_transcript_mas_corto_se_lee_de_cero() {
        let mut t = Temp::new("corto");
        t.reply(1, json!({"type": "text", "text": "uno muy largo para que el fichero encoja"}));
        t.1.news(None);
        std::fs::write(&t.0, "").unwrap();
        t.reply(2, json!({"type": "text", "text": "dos"}));
        // `read` vuelve a buscar el fichero por su sesión, que aquí no existe: queda vacío y sin el mensaje viejo.
        t.1.read();
        assert!(t.1.rows.is_empty() && t.1.line == 0);
    }

    #[test]
    fn el_aspecto_lleva_los_colores_de_la_skin() {
        let theme = crate::config::Theme::default();
        let pal = crate::themes::palette(&theme);
        for skin in crate::skins::ALL {
            let v = look_json(&crate::skins::look(skin, &theme, &pal), &crate::skins::chrome(skin, &theme, &pal));
            assert_eq!(v["skin"], skin.key());
            let colors = v["colores"].as_object().unwrap();
            assert!(colors.len() == 17 && colors.values().all(|c| c.as_str().is_some_and(|c| c.len() == 7 && c.starts_with('#'))), "{v}");
        }
    }
}
