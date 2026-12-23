//! Estado local de Arusty en SQLite: sesiones archivadas, alias, caché de títulos, ajustes de apariencia y ficheros
//! revisados y avisos descartados del modo Cambios y tareas en worktree.

use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        Store::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> rusqlite::Result<Store> {
        Store::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> rusqlite::Result<Store> {
        // La barra lateral escribe títulos desde su hilo mientras la interfaz archiva: esperar al otro.
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS archived (session_id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS titles (path TEXT PRIMARY KEY, size INTEGER NOT NULL, title TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS shown_projects (project TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE IF NOT EXISTS aliases (session_id TEXT PRIMARY KEY, alias TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS reviewed (session_id TEXT NOT NULL, turn INTEGER NOT NULL, path TEXT NOT NULL,
                                                  PRIMARY KEY (session_id, turn, path));
             CREATE TABLE IF NOT EXISTS dismissed (finding TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS tasks (project TEXT NOT NULL, name TEXT NOT NULL, grp TEXT NOT NULL, repo TEXT NOT NULL,
                                               base TEXT NOT NULL, session TEXT, account INTEGER, created INTEGER NOT NULL,
                                               merged INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (project, name));
             CREATE TABLE IF NOT EXISTS missions (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL);",
        )?;
        Ok(Store { db })
    }

    // Los fallos de escritura solo se avisan: perder un archivado o un título cacheado no rompe nada.
    fn exec(&self, sql: &str, p: impl rusqlite::Params) {
        if let Err(e) = self.db.execute(sql, p) {
            eprintln!("aviso: SQLite: {e}");
        }
    }

    pub fn archive(&self, id: &str) {
        self.exec("INSERT OR IGNORE INTO archived VALUES (?1)", params![id]);
    }

    pub fn unarchive(&self, id: &str) {
        self.exec("DELETE FROM archived WHERE session_id = ?1", params![id]);
    }

    pub fn archived(&self) -> HashSet<String> {
        let Ok(mut q) = self.db.prepare("SELECT session_id FROM archived") else { return HashSet::new() };
        q.query_map([], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// Nombre propio de una sesión. Un alias vacío lo borra.
    pub fn set_alias(&self, id: &str, alias: &str) {
        match alias.trim() {
            "" => self.exec("DELETE FROM aliases WHERE session_id = ?1", params![id]),
            a => self.exec("INSERT OR REPLACE INTO aliases VALUES (?1, ?2)", params![id, a]),
        }
    }

    /// `session_id → alias`.
    pub fn aliases(&self) -> HashMap<String, String> {
        let Ok(mut q) = self.db.prepare("SELECT session_id, alias FROM aliases") else { return HashMap::new() };
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// Marca o desmarca como revisado el fichero `path` del turno `turn` de una sesión (modo Cambios del visor).
    pub fn set_reviewed(&self, session: &str, turn: usize, path: &Path, on: bool) {
        let p = params![session, turn as i64, path.to_string_lossy()];
        if on {
            self.exec("INSERT OR IGNORE INTO reviewed VALUES (?1, ?2, ?3)", p);
        } else {
            self.exec("DELETE FROM reviewed WHERE session_id = ?1 AND turn = ?2 AND path = ?3", p);
        }
    }

    /// Ficheros revisados de una sesión: (turno, ruta).
    pub fn reviewed(&self, session: &str) -> HashSet<(usize, std::path::PathBuf)> {
        let Ok(mut q) = self.db.prepare("SELECT turn, path FROM reviewed WHERE session_id = ?1") else { return HashSet::new() };
        q.query_map(params![session], |r| Ok((r.get::<_, i64>(0)? as usize, std::path::PathBuf::from(r.get::<_, String>(1)?))))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// Descarta un aviso de revisión (`findings::Finding::key`): no vuelve a salir en el modo Cambios.
    pub fn dismiss(&self, finding: &str) {
        self.exec("INSERT OR IGNORE INTO dismissed VALUES (?1)", params![finding]);
    }

    pub fn dismissed(&self) -> HashSet<String> {
        let Ok(mut q) = self.db.prepare("SELECT finding FROM dismissed") else { return HashSet::new() };
        q.query_map([], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// Proyectos que la barra lateral enseña. Vacío: todos.
    pub fn shown_projects(&self) -> HashSet<String> {
        let Ok(mut q) = self.db.prepare("SELECT project FROM shown_projects") else { return HashSet::new() };
        q.query_map([], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    pub fn set_project_shown(&self, project: &str, shown: bool) {
        if shown {
            self.exec("INSERT OR IGNORE INTO shown_projects VALUES (?1)", params![project]);
        } else {
            self.exec("DELETE FROM shown_projects WHERE project = ?1", params![project]);
        }
    }

    /// Vuelve a enseñar todos los proyectos.
    pub fn clear_shown_projects(&self) {
        self.exec("DELETE FROM shown_projects", []);
    }

    /// Ajuste guardado: `theme`, `font_family` y `font_size` (menú «Apariencia»), `account` y `usage_open` (barra lateral).
    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.db.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        self.exec("INSERT OR REPLACE INTO settings VALUES (?1, ?2)", params![key, value]);
    }

    /// Guarda una tarea en worktree (o la reemplaza si ya está).
    pub fn save_task(&self, t: &crate::tasks::Task) {
        self.exec(
            "INSERT OR REPLACE INTO tasks VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![t.project, t.name, t.group, t.repo.to_string_lossy(), t.base, t.session, t.account, t.created, t.merged],
        );
    }

    pub fn delete_task(&self, project: &str, name: &str) {
        self.exec("DELETE FROM tasks WHERE project = ?1 AND name = ?2", params![project, name]);
    }

    /// Las tareas guardadas, de la más antigua a la más nueva.
    pub fn tasks(&self) -> Vec<crate::tasks::Task> {
        let sql = "SELECT project, name, grp, repo, base, session, account, created, merged FROM tasks ORDER BY created, name";
        let Ok(mut q) = self.db.prepare(sql) else { return vec![] };
        q.query_map([], |r| {
            Ok(crate::tasks::Task {
                project: r.get(0)?,
                name: r.get(1)?,
                group: r.get(2)?,
                repo: std::path::PathBuf::from(r.get::<_, String>(3)?),
                base: r.get(4)?,
                session: r.get(5)?,
                account: r.get(6)?,
                created: r.get(7)?,
                merged: r.get(8)?,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// Guarda una misión (`missions::Mission`, en JSON) o, si el usuario ya contestó su parte, la borra.
    pub fn save_mission(&self, m: &crate::missions::Mission) {
        if m.phase == crate::missions::Phase::Closed {
            return self.exec("DELETE FROM missions WHERE id = ?1", params![m.id]);
        }
        match serde_json::to_string(m) {
            Ok(json) => self.exec("INSERT OR REPLACE INTO missions VALUES (?1, ?2, ?3)", params![m.id, m.session, json]),
            Err(e) => eprintln!("aviso: no se pudo guardar la misión: {e}"),
        }
    }

    /// Las misiones sin cerrar. Una fila que no se entiende (de otra versión) se salta.
    pub fn missions(&self) -> Vec<crate::missions::Mission> {
        let Ok(mut q) = self.db.prepare("SELECT data FROM missions") else { return vec![] };
        q.query_map([], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().filter_map(|j| serde_json::from_str(&j).ok()).collect()).unwrap_or_default()
    }

    /// Título guardado para `path`, solo si el fichero sigue teniendo `size` bytes.
    pub fn cached_title(&self, path: &Path, size: u64) -> Option<String> {
        self.db
            .query_row(
                "SELECT title FROM titles WHERE path = ?1 AND size = ?2",
                params![path.to_string_lossy(), size as i64],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn put_title(&self, path: &Path, size: u64, title: &str) {
        self.exec(
            "INSERT OR REPLACE INTO titles VALUES (?1, ?2, ?3)",
            params![path.to_string_lossy(), size as i64, title],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn ajustes_sobreviven_al_reabrir() {
        let path = std::env::temp_dir().join(format!("arusty-ajustes-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Store::open(&path).unwrap().set_setting("usage_open", "1");
        assert_eq!(Store::open(&path).unwrap().get_setting("usage_open").as_deref(), Some("1"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn store_archiva_y_desarchiva() {
        let s = Store::open_in_memory().unwrap();
        s.archive("a");
        s.archive("b");
        s.archive("a");
        s.unarchive("b");
        assert_eq!(s.archived(), ["a".to_string()].into());
    }

    #[test]
    fn alias_se_guarda_y_vacio_lo_borra() {
        let s = Store::open_in_memory().unwrap();
        s.set_alias("a", "  Login nuevo ");
        s.set_alias("b", "otro");
        s.set_alias("b", "cambiado");
        assert_eq!(s.aliases(), [("a".to_string(), "Login nuevo".to_string()), ("b".to_string(), "cambiado".to_string())].into());
        s.set_alias("a", "   ");
        assert_eq!(s.aliases(), [("b".to_string(), "cambiado".to_string())].into());
    }

    #[test]
    fn revisados_por_sesion_turno_y_ruta() {
        let s = Store::open_in_memory().unwrap();
        s.set_reviewed("a", 2, Path::new("/p/x.rs"), true);
        s.set_reviewed("a", 3, Path::new("/p/x.rs"), true);
        s.set_reviewed("b", 2, Path::new("/p/x.rs"), true);
        s.set_reviewed("a", 3, Path::new("/p/x.rs"), false);
        assert_eq!(s.reviewed("a"), [(2, std::path::PathBuf::from("/p/x.rs"))].into());
    }

    #[test]
    fn avisos_descartados() {
        let s = Store::open_in_memory().unwrap();
        s.dismiss("demo\nmain\nA");
        s.dismiss("demo\nmain\nA");
        assert_eq!(s.dismissed(), ["demo\nmain\nA".to_string()].into());
    }

    #[test]
    fn proyectos_visibles() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.shown_projects().is_empty(), "sin elegir nada se ven todos");
        s.set_project_shown("mi-proyecto", true);
        s.set_project_shown("otro-proyecto", true);
        s.set_project_shown("otro-proyecto", false);
        assert_eq!(s.shown_projects(), ["mi-proyecto".to_string()].into());
        s.clear_shown_projects();
        assert!(s.shown_projects().is_empty());
    }

    #[test]
    fn ajustes_se_guardan_y_se_reemplazan() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.get_setting("theme"), None);
        s.set_setting("theme", "Nord");
        s.set_setting("theme", "One Dark");
        assert_eq!(s.get_setting("theme").as_deref(), Some("One Dark"));
    }

    #[test]
    fn tareas_se_guardan_reemplazan_y_borran() {
        let s = Store::open_in_memory().unwrap();
        let mut t = crate::tasks::Task {
            project: "web".into(),
            group: "web".into(),
            name: "login".into(),
            repo: "/r".into(),
            base: "main".into(),
            session: None,
            account: Some(2),
            created: 5,
            merged: false,
        };
        s.save_task(&t);
        t.session = Some("s1".into());
        t.merged = true;
        s.save_task(&t);
        assert_eq!(s.tasks(), [t]);
        s.delete_task("web", "login");
        assert!(s.tasks().is_empty());
    }

    #[test]
    fn misiones_se_guardan_y_al_cerrarlas_se_borran() {
        use crate::missions::{Event, Limits, Mission, Order};
        let s = Store::open_in_memory().unwrap();
        let mut m = Mission::new("s1".into(), "/r".into(), Order { goal: "x".into(), ..Order::default() }, Limits::default(), 5);
        s.save_mission(&m);
        m.step(Event::Ready { tree: None }, 6);
        s.save_mission(&m);
        s.exec("INSERT INTO missions VALUES ('rota', 's2', '{}')", []);
        assert_eq!(s.missions(), [m.clone()]);
        m.step(Event::Close, 7);
        s.save_mission(&m);
        assert!(s.missions().is_empty());
    }

    #[test]
    fn store_cache_de_titulo_por_tamano() {
        let s = Store::open_in_memory().unwrap();
        let p = Path::new("/x/s.jsonl");
        s.put_title(p, 10, "a");
        assert_eq!(s.cached_title(p, 10).as_deref(), Some("a"));
        assert_eq!(s.cached_title(p, 11), None);
        s.put_title(p, 11, "b");
        assert_eq!(s.cached_title(p, 11).as_deref(), Some("b"));
    }
}
