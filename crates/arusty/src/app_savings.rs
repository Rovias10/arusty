//! Ahorro de tokens en la ventana: la ventana «Carga inicial» (`inventory_view.rs`), la tarjeta de sesión fría de los
//! chats abiertos desde la barra o restaurados (`ChatPane::set_cold`) y «Compactar la sesión…» de la paleta. Va aparte
//! de `app.rs` (es un hijo suyo y ve sus campos), como `app_envs.rs`. Todo solo informa: nada compacta, relanza ni
//! cambia de modelo sin un clic.

use super::*;
use crate::sessions::CacheInfo;

/// Lo que lee el hilo de la tarjeta de sesión fría: panel, sesión, contexto, último texto de Claude y ficheros cambiados.
pub(super) type Cold = (PaneId, String, u64, String, Vec<String>);

/// Contexto que enseña la tarjeta de sesión fría, o `None` si no toca: la caché caducó y el contexto llega a
/// `sidebar::COLD_CONTEXT` (el umbral del aviso de la barra; reanudar menos cuesta céntimos). `force`: siempre
/// (`ARUSTY_FRIA`, capturas), con 0 si no hay caché.
pub(super) fn cold_context(cache: Option<&CacheInfo>, now: SystemTime, force: bool) -> Option<u64> {
    if force {
        return Some(cache.map_or(0, |c| c.context));
    }
    let c = cache?;
    (c.remaining(now).is_none() && c.context >= sidebar::COLD_CONTEXT).then_some(c.context)
}

/// Ficheros cambiados en los turnos, sin repetir y en el orden del primer cambio; relativos a `cwd` si están dentro.
pub(super) fn changed_files(turns: &[crate::changes::Turn], cwd: &Path) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for e in turns.iter().flat_map(|t| &t.edits) {
        let f = e.path.strip_prefix(cwd).unwrap_or(&e.path).to_string_lossy().into_owned();
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Clave de una sesión base: la caché es de cada carpeta y cuenta.
pub(super) fn base_key(cwd: &Path, account: Option<u32>) -> String {
    format!("{}|{}", account.map_or_else(String::new, |n| n.to_string()), cwd.display())
}

/// Contexto de la sesión base si un relevo puede leer su caché: viva y del modelo `model`.
/// ponytail: `last_request` no cuenta las copias, que también renuevan la caché; peca de darla por caducada.
pub(super) fn base_context(base: &CacheInfo, model: &str, now: SystemTime) -> Option<u64> {
    (base.model == model && base.remaining(now).is_some()).then_some(base.context)
}

/// Avisar de que la caché caduca: queda menos de `COLD_WARN` y reescribirla cuesta (`COLD_CONTEXT`). Con el TTL de 5 min
/// no se avisa: siempre quedaría menos.
pub(super) fn cache_expiring(c: &CacheInfo, now: SystemTime) -> bool {
    c.ttl > sidebar::COLD_WARN && c.context >= sidebar::COLD_CONTEXT && c.remaining(now).is_some_and(|d| d < sidebar::COLD_WARN)
}

impl App {
    /// La sesión pasa a ser la base de su carpeta y cuenta; si ya lo era, deja de serlo.
    pub(super) fn toggle_base(&mut self, session: &str, cwd: &Path) {
        let account = self.panes.values().find(|p| p.session_id.as_deref() == Some(session)).map_or_else(|| self.default_account(), |p| p.account_number);
        let key = base_key(cwd, account);
        let on = self.bases.get(&key).map(String::as_str) != Some(session);
        if on {
            self.bases.insert(key, session.to_string());
        } else {
            self.bases.remove(&key);
        }
        self.save_setting("bases", &serde_json::to_string(&self.bases).unwrap_or_default());
        self.show_viewer().show_notice(if on { "Sesión base puesta: el relevo partirá de una copia suya mientras su caché siga viva" } else { "Esta sesión ya no es la sesión base" });
        self.redraw();
    }

    /// Con `[ahorro] aviso_caducidad`, notifica una vez por cada petición que a una sesión con panel y en «tu turno» le
    /// caduca la caché.
    pub(super) fn check_cache(&mut self) {
        use crate::live::{Status, WaitReason};
        if !self.config.cache_notice {
            return;
        }
        let now = SystemTime::now();
        let mut due = vec![];
        for id in self.panes.values().filter_map(|p| p.session_id.as_deref()) {
            let Some(c) = self.sidebar.as_ref().and_then(|sb| sb.session(id)?.cache.as_ref()) else { continue };
            if cache_expiring(c, now) && self.cache_warned.get(id) != Some(&c.last_request) && matches!(self.live.status(id, now, now), Status::Waiting(WaitReason::YourTurn)) {
                let after = crate::savings::price(&c.model).map(|p| format!(" Después, seguir cuesta {}.", crate::savings::approx(crate::savings::rewrite_cost(c.context, c.ttl, p))));
                let left = c.remaining(now).unwrap_or_default().as_secs().div_ceil(60);
                due.push((id.to_string(), c.last_request, format!("La caché caduca en {left} min.{} Puedes seguir o pulsar «relevo».", after.unwrap_or_default())));
            }
        }
        for (id, at, body) in due {
            self.notify(&id, body);
            self.cache_warned.insert(id, at);
        }
    }

    /// Abre «Carga inicial» sobre `cwd`. `Action::Inventory` y `ARUSTY_INVENTARIO`.
    pub(super) fn open_inventory(&mut self, cwd: PathBuf) {
        let proxy = Mutex::new(self.proxy.clone());
        // `UserEvent::Stats` solo pide un frame: sirve igual para esta ventana.
        self.inventory = Some(crate::inventory_view::InventoryView::open(cwd, self.config.editor.clone(), move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Stats));
        }));
        self.redraw();
    }

    /// Pinta «Carga inicial» si está abierta; la suelta al cerrarla.
    pub(super) fn inventory_ui(&mut self, ctx: &egui::Context) {
        if let Some(v) = self.inventory.as_mut()
            && !v.ui(ctx, &self.config.theme, &self.palette, self.chat_skin)
        {
            self.inventory = None;
        }
    }

    /// El panel con foco es un chat de Claude: «Compactar la sesión…» sale en la paleta.
    pub(super) fn focused_claude_chat(&self) -> bool {
        self.focused_pane().and_then(Pane::chat).is_some_and(|c| c.agent() == Agent::Claude)
    }

    /// «Compactar la sesión…»: abre el formulario de «Compactar…» del chat con foco, con sus instrucciones editables.
    /// No envía nada: hace falta el clic en «Compactar».
    pub(super) fn open_compact(&mut self) {
        if let Some(c) = self.focused_id().and_then(|id| self.panes.get_mut(&id)).and_then(Pane::chat_mut).filter(|c| c.agent() == Agent::Claude) {
            c.open_compact();
            self.redraw();
        }
    }

    /// Apunta el chat `id` de `session` para decidir, en cuanto la barra conozca la sesión, si enseña la tarjeta de
    /// sesión fría (`check_cold`).
    pub(super) fn watch_cold(&mut self, id: PaneId, session: String, force: bool) {
        self.cold_pending.push((id, session, force));
        self.check_cold();
    }

    /// Para cada chat apuntado que la barra ya conoce: si su caché caducó (`cold_context`), lee en un hilo los ficheros
    /// que cambió la sesión (`changes::read_turns`) y después `poll_cold` enseña la tarjeta. Se descarta si el panel
    /// ya no es ese chat o ya arrancó `claude`.
    pub(super) fn check_cold(&mut self) {
        if self.cold_pending.is_empty() {
            return;
        }
        let Some(sb) = self.sidebar.as_mut() else { return };
        sb.poll();
        let now = SystemTime::now();
        for (id, session, force) in std::mem::take(&mut self.cold_pending) {
            let idle = self.panes.get(&id).is_some_and(|p| p.chat().is_some() && p.child_pid == 0 && p.session_id.as_deref() == Some(session.as_str()));
            if !idle {
                continue;
            }
            let Some(s) = sb.session(&session) else {
                self.cold_pending.push((id, session, force));
                continue;
            };
            let Some(context) = cold_context(s.cache.as_ref(), now, force) else { continue };
            let (reply, cwd, tx) = (s.preview.clone().unwrap_or_default(), s.cwd.clone(), self.cold.0.clone());
            let proxy = Mutex::new(self.proxy.clone());
            let _ = std::thread::Builder::new().name("arusty-fria".into()).spawn(move || {
                let roots = sessions::Roots::default_for_home().claude;
                let turns = crate::changes::transcript_path(&roots, &session).map(|p| crate::changes::read_turns(&p)).unwrap_or_default();
                if tx.send((id, session, context, reply, changed_files(&turns, &cwd))).is_ok() {
                    let _ = proxy.lock().map(|p| p.send_event(UserEvent::Sessions));
                }
            });
        }
    }

    /// Enseña las tarjetas de sesión fría que ya tienen sus ficheros, si el chat sigue sin arrancar.
    pub(super) fn poll_cold(&mut self) {
        while let Ok((id, session, context, reply, files)) = self.cold.1.try_recv() {
            if let Some(p) = self.panes.get_mut(&id).filter(|p| p.child_pid == 0 && p.session_id.as_deref() == Some(session.as_str()))
                && let Some(chat) = p.chat_mut()
            {
                chat.set_cold(context, reply, files);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::{Edit, Turn};

    fn cache(ago: u64, ttl: u64, context: u64) -> CacheInfo {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        CacheInfo { last_request: now - Duration::from_secs(ago), ttl: Duration::from_secs(ttl), context, model: "claude-opus-5-5".into() }
    }

    #[test]
    fn aviso_de_cache_y_base_solo_con_cache_viva() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert!(cache_expiring(&cache(3100, 3600, 269_000), now), "quedan 500 s");
        assert!(!cache_expiring(&cache(60, 3600, 269_000), now), "queda casi una hora");
        assert!(!cache_expiring(&cache(3700, 3600, 269_000), now), "ya caducó");
        assert!(!cache_expiring(&cache(3100, 3600, 20_000), now), "contexto pequeño");
        assert!(!cache_expiring(&cache(60, 300, 269_000), now), "TTL de 5 min");
        assert_eq!(base_context(&cache(60, 3600, 90_000), "claude-opus-5-5", now), Some(90_000));
        assert_eq!(base_context(&cache(60, 3600, 90_000), "claude-opus-5-6", now), None, "otro modelo");
        assert_eq!(base_context(&cache(7200, 3600, 90_000), "claude-opus-5-5", now), None, "caducada");
        assert_ne!(base_key(Path::new("/r"), Some(1)), base_key(Path::new("/r"), Some(2)));
    }

    #[test]
    fn tarjeta_fria_solo_con_la_cache_caducada_y_contexto_grande() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert_eq!(cold_context(Some(&cache(7200, 3600, 269_000)), now, false), Some(269_000));
        assert_eq!(cold_context(Some(&cache(60, 3600, 269_000)), now, false), None, "caché viva");
        assert_eq!(cold_context(Some(&cache(7200, 300, 20_000)), now, false), None, "contexto pequeño");
        assert_eq!(cold_context(None, now, false), None);
        assert_eq!(cold_context(Some(&cache(60, 3600, 5_000)), now, true), Some(5_000), "ARUSTY_FRIA la fuerza");
        assert_eq!(cold_context(None, now, true), Some(0));
    }

    #[test]
    fn ficheros_cambiados_sin_repetir_y_relativos() {
        let edit = |p: &str| Edit { path: PathBuf::from(p), tool_use_id: String::new(), at_ms: 0, hunks: vec![], original: None, created: None };
        let turn = |edits| Turn { number: 1, at_ms: 0, prompt: String::new(), edits };
        let turns = [turn(vec![edit("/repo/src/a.rs"), edit("/otro/b.rs")]), turn(vec![edit("/repo/src/a.rs"), edit("/repo/c.md")])];
        assert_eq!(changed_files(&turns, Path::new("/repo")), ["src/a.rs", "/otro/b.rs", "c.md"]);
    }
}
