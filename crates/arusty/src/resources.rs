#[cfg(unix)]
use std::path::Path;
use std::process::{Command, Stdio};

/// Consumo de un panel: memoria anónima en bytes y CPU en % de un núcleo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    pub anon: u64,
    pub cpu: f32,
}

/// Valor de la línea `anon <n>` de un `memory.stat` (cgroup v2). `anon_thp` no cuenta.
#[cfg(unix)]
pub fn parse_memory_stat(text: &str) -> Option<u64> {
    stat_value(text, "anon")
}

/// Valor de la línea `usage_usec <n>` de un `cpu.stat` (cgroup v2), en microsegundos.
#[cfg(unix)]
pub fn parse_cpu_stat(text: &str) -> Option<u64> {
    stat_value(text, "usage_usec")
}

#[cfg(unix)]
fn stat_value(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        (name == key).then(|| value.trim().parse().ok()).flatten()
    })
}

/// Porcentaje de un núcleo entre dos lecturas de `usage_usec` (100 = un núcleo entero).
pub fn cpu_percent(before_usec: u64, after_usec: u64, elapsed_ms: u64) -> f32 {
    if after_usec < before_usec || elapsed_ms == 0 {
        return 0.0;
    }
    let used = (after_usec - before_usec) as f64 * 100.0;
    (used / (elapsed_ms as f64 * 1000.0)) as f32
}

/// Texto de la barra de un panel, por ejemplo `1,2 GB · 35 %`. Por debajo de 1 GiB, MB enteros.
pub fn format(u: &Usage) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    let mem = if u.anon >= GIB {
        format!("{:.1} GB", u.anon as f64 / GIB as f64).replace('.', ",")
    } else {
        format!("{} MB", u.anon / MIB)
    };
    format!("{mem} · {} %", u.cpu.round() as u32)
}

/// Ruta de la línea `0::<ruta>` de un `/proc/<pid>/cgroup` (cgroup v2).
#[cfg(unix)]
fn cgroup_path(text: &str) -> Option<&str> {
    text.lines().find_map(|line| line.strip_prefix("0::"))
}

/// Ruta cgroup del panel, si es un `.scope` distinto del cgroup propio de Arusty (`own`).
#[cfg(unix)]
pub fn pane_cgroup(pane: &str, own: &str) -> Option<String> {
    let path = cgroup_path(pane)?;
    (path.ends_with(".scope") && Some(path) != cgroup_path(own)).then(|| path.to_string())
}

/// Lee `anon` de `dir/memory.stat` y `usage_usec` de `dir/cpu.stat`. `None` si falta cualquiera.
#[cfg(unix)]
pub fn read_usage(dir: &Path) -> Option<(u64, u64)> {
    let mem = parse_memory_stat(&std::fs::read_to_string(dir.join("memory.stat")).ok()?)?;
    let cpu = parse_cpu_stat(&std::fs::read_to_string(dir.join("cpu.stat")).ok()?)?;
    Some((mem, cpu))
}

/// Envuelve un comando en un scope de systemd de usuario. Devuelve el programa y sus argumentos
/// para `tty::Shell::new`.
pub fn scoped(program: &str, args: &[String]) -> (String, Vec<String>) {
    let mut v: Vec<String> = ["--user", "--scope", "--quiet", "--collect", "--", program]
        .into_iter()
        .map(String::from)
        .collect();
    v.extend_from_slice(args);
    ("systemd-run".to_string(), v)
}

/// Si `systemd-run --user --scope` funciona aquí: ejecuta `true` y mira si sale con éxito.
/// Si el programa no existe, `false`.
pub fn scope_works(systemd_run: &str) -> bool {
    Command::new(systemd_run)
        .args(["--user", "--scope", "--quiet", "--collect", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn leer_memoria_y_cpu() {
        assert_eq!(parse_memory_stat("anon 1262579712\nfile 810106880\n"), Some(1262579712));
        assert_eq!(parse_memory_stat("file 1\nanon_thp 5\n"), None, "anon_thp no es anon");
        assert_eq!(
            parse_cpu_stat("usage_usec 12477277181\nuser_usec 1\n"),
            Some(12477277181)
        );
        assert_eq!(parse_cpu_stat(""), None);
    }

    #[test]
    fn porcentaje_de_cpu() {
        assert_eq!(cpu_percent(1_000_000, 1_700_000, 2000), 35.0);
        assert_eq!(cpu_percent(0, 4_000_000, 2000), 200.0, "dos núcleos");
        assert_eq!(cpu_percent(5, 3, 2000), 0.0, "el contador bajó");
        assert_eq!(cpu_percent(0, 100, 0), 0.0, "sin tiempo transcurrido");
    }

    #[test]
    fn formato() {
        assert_eq!(
            format(&Usage {
                anon: 1_288_490_189,
                cpu: 35.4
            }),
            "1,2 GB · 35 %"
        );
        assert_eq!(
            format(&Usage {
                anon: 850 * 1024 * 1024,
                cpu: 0.4
            }),
            "850 MB · 0 %"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cgroup_propio_del_panel() {
        let own = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-arusty@1.service\n";
        let pane = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/run-p5-i6.scope\n";
        assert_eq!(
            pane_cgroup(pane, own).as_deref(),
            Some("/user.slice/user-1000.slice/user@1000.service/app.slice/run-p5-i6.scope")
        );
        assert_eq!(pane_cgroup(own, own), None, "el cgroup de Arusty no es del panel");
        assert_eq!(pane_cgroup("", own), None);
    }

    #[cfg(unix)]
    #[test]
    fn lectura_de_cgroup_que_no_existe() {
        assert_eq!(read_usage(Path::new("/sys/fs/cgroup/no-existe-arusty")), None);
    }

    #[test]
    fn orden_con_envoltorio() {
        let (p, a) = scoped("claude", &["--resume".into(), "s1".into()]);
        assert_eq!(p, "systemd-run");
        assert_eq!(
            a,
            [
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--",
                "claude",
                "--resume",
                "s1"
            ]
        );
    }

    #[test]
    fn scope_no_funciona() {
        assert!(!scope_works("/no-existe/systemd-run"));
    }
}
