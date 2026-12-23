#![cfg_attr(windows, windows_subsystem = "windows")]
mod agent_map;
mod acp;
mod accounts;
#[cfg(unix)]
mod activate;
mod plataforma;
mod actions;
mod activity;
mod agents;
mod answers;
mod app;
mod changes;
mod checks;
mod attach;
mod bang;
mod blocks;
mod callouts;
mod chart;
mod chat;
mod chat_state;
mod chat_view;
mod chrome;
mod ci;
mod config;
mod context;
mod context_view;
mod ctl;
mod conversation;
mod conversation_view;
mod explorer;
mod figure;
mod findings;
mod global_search;
mod groups;
mod grid;
mod guard;
mod mission_guard;
mod mockup;
mod mission_run;
mod missions;
mod highlight;
mod input;
mod install;
mod inventory;
mod isolate;
mod inventory_view;
mod layout;
mod lienzo;
mod lienzo_curtain;
mod lienzo_desk;
mod lienzo_desk_ui;
mod lienzo_diff;
mod lienzo_draw;
mod lienzo_input;
mod lienzo_marks;
mod lienzo_servers;
mod lienzo_tools;
mod lienzo_touch;
mod lienzo_views;
mod links;
mod markdown;
mod margin;
mod marks;
mod mermaid;
mod mcp;
mod mascot;
mod mascot_flat;
mod modules;
mod module_view;
mod module_list;
mod live;
mod diagram;
mod envs;
mod pane;
mod phone;
mod phone_feed;
mod receipt;
mod recipes;
mod relay;
mod recipe_view;
mod pixel_art;
mod pixel_balloon;
mod pixel_font;
mod qr;
mod quick_copy;
mod quick_select;
mod profile;
mod render;
mod resources;
mod restore;
mod review;
mod savings;
mod search;
mod sessions;
mod sidebar;
mod skins;
mod snapshot;
mod stats_view;
mod store;
mod task_view;
mod table;
mod tasks;
mod usage;
mod file_icons;
mod finder;
mod folder;
mod picture;
mod repo;
mod sheet;
mod thumbs;
mod viewer_kit;
mod viewer;
mod viewer_head;
mod themes;
mod tour;
// Reglas «cuando X, entonces Y» y la tarjeta de mensaje propuesto.
mod proposal;
mod rules;

use std::path::PathBuf;

fn data_dir() -> PathBuf {
    or_old_name(new_data_dir())
}

fn new_data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".local/share"))
        .join("arusty")
}

/// `dir` o, si aún no existe y sí la de antes del cambio de nombre, la carpeta `oxido`. Solo la ventana traslada las
/// carpetas (`migrate_old_names`): los hooks (`guardia`, `contexto`) corren mientras puede seguir abierto un Óxido que
/// las usa, y hasta entonces leen las de `oxido`.
fn or_old_name(dir: PathBuf) -> PathBuf {
    let old = dir.with_file_name("oxido");
    if !dir.exists() && old.is_dir() { old } else { dir }
}

fn config_path() -> PathBuf {
    or_old_name(new_config_dir()).join("config.toml")
}

fn new_config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".config"))
        .join("arusty")
}

/// La aplicación se llamó `tuterm` hasta el 2026-12-03 y `oxido` hasta el 2026-12-17: traslada los datos y la
/// configuración de esos nombres a las carpetas nuevas la primera vez que arranca Arusty. No toca nada si la
/// carpeta nueva ya existe.
fn migrate_old_names() {
    let (data, config) = (new_data_dir(), new_config_dir());
    for old in ["oxido", "tuterm"] {
        for (new, old) in [(&data, data.with_file_name(old)), (&config, config.with_file_name(old))] {
            // Varios hooks pueden arrancar a la vez: si otro ya lo trasladó, `old` ya no está y no se avisa.
            if !new.exists()
                && old.is_dir()
                && let Err(e) = std::fs::rename(&old, new)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("aviso: no se pudo trasladar {} a {}: {e}", old.display(), new.display());
            }
        }
        // SQLite deja junto a la base sus ficheros `-wal` y `-shm`: van con ella.
        for ext in ["db", "db-wal", "db-shm"] {
            let (old_db, new_db) = (data.join(format!("{old}.{ext}")), data.join(format!("arusty.{ext}")));
            if old_db.exists() && !new_db.exists() {
                let _ = std::fs::rename(old_db, new_db);
            }
        }
    }
}

fn main() {
    // Antes que nada: desde aquí ningún otro programa del usuario puede abrir este proceso para leerlo. Si falla, el
    // puente del móvil no arranca (`phone.rs`); lo demás funciona igual.
    #[cfg(windows)]
    plataforma::close_self();
    // Windows: con el subsistema «windows» (arriba), un doble clic y cada hook no abren consola. Las órdenes de texto
    // escriben en la consola de quien las lanzó.
    #[cfg(windows)]
    if std::env::args().nth(1).is_some_and(|a| ["instalar", "desinstalar", "ctl", "--list-sessions"].contains(&a.as_str())) {
        plataforma::attach_parent_console();
    }
    // Modo hook: lo ejecutan los hooks de Claude Code y de Codex. Va antes que nada y no vuelve.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("hook") {
        let agent = if args.get(2).map(String::as_str) == Some("codex") { stats::Agent::Codex } else { stats::Agent::Claude };
        live::run_hook(agent);
    }
    // API local: `arusty ctl …` (scripts) y `arusty mcp` (servidor MCP por stdio). No abren ventana y no vuelven.
    match args.get(1).map(String::as_str) {
        Some("ctl") => std::process::exit(ctl::main(&args[2..])),
        Some("mcp") => std::process::exit(mcp::main()),
        // Solo Windows; en Linux dice qué script usar y sale con 1.
        Some("instalar") => std::process::exit(install::main(false)),
        Some("desinstalar") => std::process::exit(install::main(true)),
        _ => {}
    }
    // Guardia de producción: hook `PreToolUse` de Claude Code. A diferencia de `hook`, sí responde. No vuelve.
    if args.get(1).map(String::as_str) == Some("guardia") {
        // La de una misión solo la lleva su `claude` (`isolate::settings`).
        match (args.get(2).map(String::as_str), args.get(3)) {
            (Some("mision"), Some(store)) => mission_guard::run(store),
            (Some("saludo"), Some(store)) => mission_guard::greet(store),
            _ => {}
        }
        guard::run();
    }
    // Contexto del entorno: hook `SessionStart` de Claude Code. También responde. No vuelve.
    if args.get(1).map(String::as_str) == Some("contexto") {
        context::run();
    }
    // Lo lanza la ventana «Estadísticas de uso» (`stats_view`): lee los transcripts en otro proceso y no vuelve.
    if args.get(1).map(String::as_str) == Some(stats_view::FLAG) {
        stats_view::child_main(&args[2..]);
    }
    migrate_old_names();
    #[cfg(windows)]
    install::clean_old();
    if !std::env::args().any(|a| a == "--list-sessions") {
        // `Arusty -e programa args…` abre la primera pestaña con ese comando.
        let first: Vec<String> = std::env::args().skip_while(|a| a != "-e").skip(1).collect();
        if let Err(e) = app::run(config::Config::load(&config_path()), first, data_dir().join("arusty.db")) {
            eprintln!("Arusty: {e}");
            std::process::exit(1);
        }
        return;
    }
    let store = store::Store::open(&data_dir().join("arusty.db")).expect("no se pudo abrir la base de datos de Arusty");
    if std::env::args().any(|a| a == "--list-sessions") {
        let t = std::time::Instant::now();
        let roots = sessions::Roots::default_for_home();
        let mut disc = sessions::Discovery::default();
        let all = disc.refresh(&roots, &store);
        let first = t.elapsed();
        let t2 = std::time::Instant::now();
        disc.refresh(&roots, &store);
        eprintln!("primera pasada {first:?}, refresco sin cambios {:?}", t2.elapsed());
        for (project, list) in sessions::group_by_project(&all).iter().take(6) {
            println!("{project}");
            for s in list.iter().take(25) {
                let cache = s.cache.as_ref().map_or("sin caché".to_string(), |c| {
                    let left = c.remaining(std::time::SystemTime::now()).map_or("caducada".into(), |d| format!("{} min", d.as_secs() / 60));
                    format!("{left}, {} tokens", c.context)
                });
                println!("  {:<6} {:<62} {} · {cache}", s.agent.name(), s.title, &s.id[..8.min(s.id.len())]);
            }
        }
        eprintln!("{} sesiones en {:?}", all.len(), t.elapsed());
    }
}
