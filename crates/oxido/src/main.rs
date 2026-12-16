mod agent_map;
mod acp;
mod accounts;
#[cfg(unix)]
mod activate;
mod plataforma;
mod actions;
mod agents;
mod app;
mod changes;
mod attach;
mod bang;
mod chat;
mod chat_state;
mod chat_view;
mod config;
mod context;
mod ctl;
mod conversation;
mod conversation_view;
mod global_search;
mod grid;
mod guard;
mod highlight;
mod input;
mod install;
mod inventory;
mod inventory_view;
mod layout;
mod links;
mod markdown;
mod marks;
mod mcp;
mod mascot;
mod modules;
mod module_view;
mod module_list;
mod live;
mod envs;
mod pane;
#[cfg(unix)]
mod phone;
mod recipes;
mod recipe_view;
mod pixel_font;
#[cfg(unix)]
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
mod stats_view;
mod store;
mod task_view;
mod tasks;
mod usage;
mod viewer;
mod themes;
// Reglas «cuando X, entonces Y» y la tarjeta de mensaje propuesto.
mod proposal;
mod rules;

use std::path::{Path, PathBuf};

fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".local/share"))
        .join("oxido")
}

fn config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".config"))
        .join("oxido/config.toml")
}

/// Hasta diciembre de 2026 la aplicación se llamaba `tuterm`: traslada sus datos y su configuración
/// a las carpetas nuevas la primera vez que arranca Óxido. No toca nada si la carpeta nueva ya existe.
fn migrate_from_tuterm() {
    let data = data_dir();
    let config = config_path().parent().map(Path::to_path_buf).unwrap_or_default();
    for (new, old) in [(&data, data.with_file_name("tuterm")), (&config, config.with_file_name("tuterm"))] {
        if !new.exists()
            && old.is_dir()
            && let Err(e) = std::fs::rename(&old, new)
        {
            eprintln!("aviso: no se pudo trasladar {} a {}: {e}", old.display(), new.display());
        }
    }
    let (old_db, new_db) = (data.join("tuterm.db"), data.join("oxido.db"));
    if old_db.exists() && !new_db.exists() {
        let _ = std::fs::rename(old_db, new_db);
    }
}

fn main() {
    // Modo hook: lo ejecutan los hooks de Claude Code y de Codex. Va antes que nada y no vuelve.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("hook") {
        let agent = if args.get(2).map(String::as_str) == Some("codex") { stats::Agent::Codex } else { stats::Agent::Claude };
        live::run_hook(agent);
    }
    // API local: `oxido ctl …` (scripts) y `oxido mcp` (servidor MCP por stdio). No abren ventana y no vuelven.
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
    migrate_from_tuterm();
    #[cfg(windows)]
    install::clean_old();
    if !std::env::args().any(|a| a == "--list-sessions") {
        // `Óxido -e programa args…` abre la primera pestaña con ese comando.
        let first: Vec<String> = std::env::args().skip_while(|a| a != "-e").skip(1).collect();
        if let Err(e) = app::run(config::Config::load(&config_path()), first, data_dir().join("oxido.db")) {
            eprintln!("Óxido: {e}");
            std::process::exit(1);
        }
        return;
    }
    let store = store::Store::open(&data_dir().join("oxido.db")).expect("no se pudo abrir la base de datos de Óxido");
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
