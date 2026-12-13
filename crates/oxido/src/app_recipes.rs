//! Recetas en la ventana (`recipes.rs`, `recipe_view.rs`): la lista de la paleta y abrir una receta en un panel.
//! Va aparte de `app.rs` (es un hijo suyo y ve sus campos) para que no se mezcle con el resto de cambios de la ventana.

use super::*;

impl App {
    /// Lee la lista de recetas en un hilo (el hilo principal no hace E/S) y pide redibujar al acabar.
    pub(super) fn load_recipes(&self) {
        let (recipes, proxy) = (self.recipes.clone(), Mutex::new(self.proxy.clone()));
        std::thread::spawn(move || {
            let list = crate::recipes::list(&crate::recipes::dir());
            if let Ok(mut r) = recipes.lock() {
                *r = list;
            }
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Recipe(0)));
        });
    }

    /// Entradas de la paleta: «Receta: <nombre>».
    pub(super) fn recipe_palette(list: &[(String, PathBuf)], q: &str) -> Vec<(String, String, PaletteChoice)> {
        crate::recipes::filter(list, q).into_iter().map(|(n, p)| (format!("Receta: {n}"), String::new(), PaletteChoice::Recipe(p.clone()))).collect()
    }

    /// Abre la receta de `path` en una pestaña nueva, como un módulo. Si ya está abierta en un panel, le da el foco.
    pub(super) fn open_recipe(&mut self, path: &Path) {
        if self.focus_pane_where(|p| p.recipe().is_some_and(|r| r.path() == path)) {
            return;
        }
        let cwd = self.focused_cwd();
        let env = self.tab_env(self.active);
        let id = self.new_recipe_pane(path, &cwd, env);
        self.tabs.push(Tab::new(id));
        self.active = self.tabs.len() - 1;
        self.redraw();
    }

    /// Crea el panel de la receta de `path`, fuera de las pestañas: lo coloca quien lo llama. `env`: entorno del
    /// panel; sus variables llegan a cada paso.
    pub(super) fn new_recipe_pane(&mut self, path: &Path, cwd: &Path, env: Option<crate::envs::Env>) -> PaneId {
        let id = self.next_id;
        self.next_id += 1;
        let proxy = Arc::new(Mutex::new(self.proxy.clone()));
        let vars = env.as_ref().map(crate::envs::Env::process_vars).unwrap_or_default();
        let mut recipe = crate::recipe_view::RecipePane::new(path.to_path_buf(), vars, env.as_ref().map(crate::envs::Env::tag), move || {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Recipe(id)));
        });
        // Depuración (capturas y `scripts/perfil.sh`): `OXIDO_RECETA_PULSAR=1,3,4` pulsa esos pasos en orden, cada uno
        // al acabar el anterior. Solo con `OXIDO_SCREENSHOT` (ventana de prueba que se cierra sola): una Óxido normal
        // nunca ejecuta un paso sin un clic.
        if std::env::var_os("OXIDO_SCREENSHOT").is_some()
            && let Ok(steps) = std::env::var("OXIDO_RECETA_PULSAR")
        {
            recipe.auto = steps.split(',').filter_map(|n| n.trim().parse().ok()).collect();
        }
        let mut pane = Pane::from_recipe(recipe, cwd);
        pane.env = env;
        self.panes.insert(id, pane);
        id
    }

    /// `UserEvent::Recipe`: un paso escribió o acabó, o se releyó el fichero. Con 0, llegó la lista de la paleta.
    pub(super) fn on_recipe(&mut self, id: PaneId) {
        if let Some(p) = self.panes.get_mut(&id)
            && let Some(r) = p.recipe_mut()
        {
            // Suelta el paso acabado (y lo apunta en el registro) aunque el panel no esté a la vista.
            r.poll();
            p.label = r.name();
        }
        self.redraw();
    }
}
