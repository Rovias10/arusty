mod agent_map;
mod accounts;
mod agents;
mod app;
mod config;
mod grid;
mod input;
mod layout;
mod links;
mod pane;
mod profile;
mod render;
mod sessions;
mod sidebar;
mod store;
mod usage;
mod themes;

use std::path::PathBuf;

fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
        .join("tuterm")
}

fn config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("tuterm/config.toml")
}

fn main() {
    if !std::env::args().any(|a| a == "--list-sessions") {
        // `tuterm -e programa args…` abre la primera pestaña con ese comando.
        let first: Vec<String> = std::env::args().skip_while(|a| a != "-e").skip(1).collect();
        if let Err(e) = app::run(config::Config::load(&config_path()), first, data_dir().join("tuterm.db")) {
            eprintln!("tuterm: {e}");
            std::process::exit(1);
        }
        return;
    }
    let store = store::Store::open(&data_dir().join("tuterm.db")).expect("no se pudo abrir la base de datos de tuterm");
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
