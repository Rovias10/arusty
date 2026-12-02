mod config;
mod grid;
mod input;
mod layout;
mod pane;
mod sessions;
mod store;

use std::path::PathBuf;

fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
        .join("tuterm")
}

fn main() {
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
            for s in list.iter().take(4) {
                println!("  {:<6} {:<62} {}", s.agent.name(), s.title, s.id);
            }
        }
        eprintln!("{} sesiones en {:?}", all.len(), t.elapsed());
    }
}
