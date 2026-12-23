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

/// Modelo con que Claude Code abriría una sesión nueva: `configured` (el `model` de `settings.json`) si es un id
/// completo; si es un alias (`opus`, `sonnet`…) o no hay, el de la petición más reciente de esa familia. `recent`: los
/// modelos de las sesiones, del más reciente al más antiguo. `None` si no se puede saber.
/// ponytail: no mira el `settings.json` del proyecto ni `ANTHROPIC_MODEL`; con ellos, la sesión puede abrirse normal.
pub(super) fn new_session_model<'a>(configured: &'a str, mut recent: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let name = configured.split('[').next().unwrap_or("");
    if name.starts_with("claude-") {
        return Some(name);
    }
    recent.find(|m| matches!(name, "" | "default") || m.contains(name))
}

/// Avisar de que la caché caduca: queda menos de `COLD_WARN` y reescribirla cuesta (`COLD_CONTEXT`). Con el TTL de 5 min
/// no se avisa: siempre quedaría menos.
pub(super) fn cache_expiring(c: &CacheInfo, now: SystemTime) -> bool {
    c.ttl > sidebar::COLD_WARN && c.context >= sidebar::COLD_CONTEXT && c.remaining(now).is_some_and(|d| d < sidebar::COLD_WARN)
}

impl App {
    /// «+ Nueva sesión», `Ctrl+Shift+N` y «Nueva sesión con esta cuenta»: un chat nuevo de Claude en `cwd`. Con el
    /// interruptor de la ventana «Contexto» encendido y la caché de la sesión base viva, empieza como copia suya.
    pub(super) fn new_claude_chat(&mut self, cwd: &Path, account: Option<u32>) {
        let base = self.base_for_new(cwd, account);
        if let Some(id) = self.open_chat(cwd, None, account, false, Agent::Claude)
            && let Some((session, model, context)) = base
            && let Some(chat) = self.panes.get_mut(&id).and_then(Pane::chat_mut)
        {
            chat.start_from_base(session, &model, context);
        }
    }

    /// Sesión base de la que parte una sesión nueva de `cwd` y `account`, con su modelo y su contexto. `None` si el
    /// interruptor está apagado, no hay base, su caché caducó o la sesión nueva usaría otro modelo.
    fn base_for_new(&self, cwd: &Path, account: Option<u32>) -> Option<(String, String, u64)> {
        let key = base_key(cwd, account);
        let session = self.bases_auto.contains(&key).then(|| self.bases.get(&key))??;
        let sb = self.sidebar.as_ref()?;
        let cache = sb.session(session)?.cache.as_ref()?;
        // Un fichero pequeño, leído una vez por clic.
        let settings = std::env::home_dir().and_then(|h| std::fs::read_to_string(h.join(".claude/settings.json")).ok()).unwrap_or_default();
        let configured = serde_json::from_str::<serde_json::Value>(&settings).ok().and_then(|v| v["model"].as_str().map(String::from)).unwrap_or_default();
        let mut recent: Vec<_> = sb.sessions().iter().filter_map(|s| s.cache.as_ref()).collect();
        recent.sort_by_key(|c| std::cmp::Reverse(c.last_request));
        let model = new_session_model(&configured, recent.iter().map(|c| c.model.as_str()))?;
        Some((session.clone(), cache.model.clone(), base_context(cache, model, SystemTime::now())?))
    }

    /// El interruptor de la ventana «Contexto» del panel `id`: las sesiones nuevas de su carpeta y su cuenta parten (o no)
    /// de la sesión base.
    pub(super) fn set_base_auto(&mut self, id: PaneId, on: bool) {
        let Some(p) = self.panes.get(&id) else { return };
        let key = base_key(p.session_cwd.as_deref().unwrap_or(&p.cwd), p.account_number);
        if on {
            self.bases_auto.insert(key);
        } else {
            self.bases_auto.remove(&key);
        }
        self.save_setting("bases_auto", &serde_json::to_string(&self.bases_auto).unwrap_or_default());
    }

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
    fn modelo_de_una_sesion_nueva() {
        let recent = || ["claude-haiku-4-5", "claude-opus-5-6", "claude-opus-5-5"].into_iter();
        assert_eq!(new_session_model("opus[1m]", recent()), Some("claude-opus-5-6"), "el alias es el último de su familia");
        assert_eq!(new_session_model("claude-opus-5-5[1m]", recent()), Some("claude-opus-5-5"));
        assert_eq!(new_session_model("", recent()), Some("claude-haiku-4-5"), "sin ajuste, el último usado");
        assert_eq!(new_session_model("opusplan", recent()), None, "un alias desconocido no abre la base");
        // La base se usa solo si además su caché es de ese modelo.
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let base = cache(60, 3600, 90_000);
        assert_eq!(base_context(&base, new_session_model("opus", recent()).unwrap(), now), None, "la base es de otro Opus");
        assert_eq!(base_context(&base, new_session_model("claude-opus-5-5", recent()).unwrap(), now), Some(90_000));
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
        let edit = |p: &str| Edit { path: PathBuf::from(p), ..Edit::default() };
        let turn = |edits| Turn { number: 1, edits, ..Turn::default() };
        let turns = [turn(vec![edit("/repo/src/a.rs"), edit("/otro/b.rs")]), turn(vec![edit("/repo/src/a.rs"), edit("/repo/c.md")])];
        assert_eq!(changed_files(&turns, Path::new("/repo")), ["src/a.rs", "/otro/b.rs", "c.md"]);
    }
}
