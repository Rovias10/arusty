//! `oxido-stats`: pinta en la terminal el `Summary` de la librería `stats`.

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use clap::{Parser, ValueEnum};
use stats::{Agent, Cost, Filter, Row, Summary, Totals, Window};

#[derive(Parser)]
#[command(
    name = "oxido-stats",
    about = "Uso de tokens de Claude Code y Codex CLI, leído de los transcripts locales"
)]
struct Args {
    /// Filtra por proyecto o cwd (subcadena, sin distinguir mayúsculas)
    #[arg(long)]
    project: Option<String>,
    /// Periodo: 7d, 30d, 90d, all o una fecha AAAA-MM-DD
    #[arg(long, default_value = "30d")]
    since: String,
    #[arg(long, value_enum)]
    agent: Option<AgentArg>,
    /// Muestra solo esta tabla, completa
    #[arg(long, value_enum)]
    by: Option<By>,
    /// Muestra solo el mapa de calor de tokens por día de la semana y hora
    #[arg(long)]
    calor: bool,
    /// Imprime el resumen en JSON
    #[arg(long)]
    json: bool,
    /// Lee todos los transcripts sin usar ni tocar la caché
    #[arg(long)]
    sin_cache: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentArg {
    Claude,
    Codex,
}

#[derive(Clone, Copy, ValueEnum)]
enum By {
    Day,
    Model,
    Project,
    Branch,
    Session,
    Hour,
}

fn main() {
    let args = Args::parse();
    let since = parse_since(&args.since).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2)
    });
    let filter = Filter {
        since,
        project: args.project.clone(),
        agent: args.agent.map(|a| match a {
            AgentArg::Claude => Agent::Claude,
            AgentArg::Codex => Agent::Codex,
        }),
    };
    let cache = (!args.sin_cache).then(stats::default_cache);
    let data = stats::load_cached(&stats::default_roots(), cache.as_deref());
    let mut s = stats::summarize(&data, &filter);
    // Sin `pricing.toml` no hay coste; uno roto se avisa y tampoco hay coste.
    match stats::Pricing::load(&stats::default_pricing()) {
        Ok(p) => s.cost = p.map(|p| p.cost(&s)),
        Err(e) => eprintln!("aviso: sin coste: {e}"),
    }

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&s).expect("Summary siempre serializa")
        );
        return;
    }
    if args.calor {
        heatmap(&s.heatmap);
        return;
    }
    match args.by {
        None => print_summary(&s, &args),
        Some(By::Day) => rows_table("Por día", "día", &s.by_day, usize::MAX),
        Some(By::Hour) => rows_table("Por hora (local)", "hora", &s.by_hour, usize::MAX),
        Some(By::Model) => models_table(&s),
        Some(By::Project) => rows_table("Por proyecto", "proyecto", &s.by_project, usize::MAX),
        Some(By::Branch) => rows_table("Por rama", "proyecto · rama", &s.by_branch, usize::MAX),
        Some(By::Session) => sessions_table("Sesiones", &s, usize::MAX),
    }
}

fn parse_since(s: &str) -> Result<Option<DateTime<Utc>>, String> {
    if s == "all" {
        return Ok(None);
    }
    if let Some(days) = s.strip_suffix('d').and_then(|n| n.parse::<i64>().ok()) {
        return Ok(Some(Utc::now() - Duration::days(days)));
    }
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| format!("--since no válido: {s} (usa 7d, 30d, all o AAAA-MM-DD)"))?;
    let midnight = date
        .and_hms_opt(0, 0, 0)
        .expect("medianoche existe")
        .and_local_timezone(Local)
        .earliest();
    Ok(Some(
        midnight.ok_or("medianoche local inexistente")?.with_timezone(&Utc),
    ))
}

fn print_summary(s: &Summary, args: &Args) {
    let mut scope = format!("desde {}", args.since);
    if let Some(p) = &args.project {
        scope += &format!(" · proyecto «{p}»");
    }
    if let Some(a) = args.agent {
        scope += &format!(
            " · agente {}",
            if matches!(a, AgentArg::Claude) {
                "claude"
            } else {
                "codex"
            }
        );
    }
    println!("oxido-stats · {scope}");

    let t = &s.totals;
    let mut head = vec![
        "input total",
        "desde caché",
        "output",
        "sesiones",
        "peticiones",
        "tiempo activo",
    ];
    let mut cells = vec![
        human(t.input_total()),
        format!("{:.0} %", t.cache_pct()),
        human(t.output),
        s.sessions.to_string(),
        t.requests.to_string(),
        duration(s.active_secs),
    ];
    if let Some(c) = &s.cost {
        head.push("coste");
        cells.push(total_cost(c));
    }
    table("", &head, &[cells]);
    if t.requests == 0 {
        println!("\nNo hay peticiones en este periodo.");
    } else {
        day_bars(&s.by_day);
        models_table(s);
        rows_table("Por agente", "agente", &s.by_agent, usize::MAX);
        rows_table("Por proyecto", "proyecto", &s.by_project, 10);
        rows_table("Por rama", "proyecto · rama", &s.by_branch, 10);
        sessions_table("Las 10 sesiones con más tokens", s, 10);
    }
    if let Some(l) = &s.codex_limits {
        let plan = l
            .plan_type
            .as_deref()
            .map(|p| format!("plan {p}, "))
            .unwrap_or_default();
        println!(
            "\nLímites de Codex ({plan}leídos el {})",
            l.at.with_timezone(&Local).format("%d/%m %H:%M")
        );
        for w in [&l.primary, &l.secondary].into_iter().flatten() {
            println!("  {}", window_line(w));
        }
    }
}

/// Una barra por día, desde el primer día con datos hasta hoy. Los días sin uso quedan en blanco.
fn day_bars(days: &[Row]) {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let Some(first) = days
        .first()
        .and_then(|r| NaiveDate::parse_from_str(&r.key, "%Y-%m-%d").ok())
    else {
        return;
    };
    let max = days.iter().map(|r| r.totals.total()).max().unwrap_or(1).max(1);
    let today = Local::now().date_naive();
    let bars: String = first
        .iter_days()
        .take_while(|d| *d <= today)
        .map(|d| {
            let key = d.format("%Y-%m-%d").to_string();
            match days.iter().find(|r| r.key == key).map(|r| r.totals.total()) {
                Some(v) if v > 0 => BARS[((v as f64 / max as f64) * 7.0).round() as usize],
                _ => ' ',
            }
        })
        .collect();
    println!(
        "\nTokens totales por día ({first} → {today}, máximo {} en un día)",
        human(max)
    );
    println!("  {bars}");
}

/// Una fila por día de la semana y dos columnas por hora. Cada celda, en cuartos del máximo.
fn heatmap(cells: &[[u64; 24]; 7]) {
    const DAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
    const SHADES: [&str; 5] = ["  ", "░░", "▒▒", "▓▓", "██"];
    let max = cells.iter().flatten().copied().max().unwrap_or(0);
    if max == 0 {
        println!("No hay peticiones en este periodo.");
        return;
    }
    println!("Tokens totales por día de la semana y hora local (máximo {} en una celda)", human(max));
    let hours: String = (0..24).step_by(3).map(|h| format!("{h:<6}")).collect();
    println!("      {}", hours.trim_end());
    for (day, row) in DAYS.iter().zip(cells) {
        let line: String = row
            .iter()
            .map(|&v| SHADES[(v * 4).div_ceil(max) as usize])
            .collect();
        println!("  {day} {line}  {}", human(row.iter().sum()));
    }
    println!("  ░ hasta el 25 %  ▒ hasta el 50 %  ▓ hasta el 75 %  █ hasta el máximo");
}

/// La tabla por modelo, con una columna de coste si hay `pricing.toml`.
fn models_table(s: &Summary) {
    let mut head = vec![
        "modelo",
        "peticiones",
        "input",
        "caché leída",
        "caché escrita",
        "output",
        "total",
    ];
    let mut body: Vec<Vec<String>> = s
        .by_model
        .iter()
        .map(|r| totals_cells(cut(&r.key, 48), &r.totals))
        .collect();
    if let Some(c) = &s.cost {
        head.push("coste");
        for (row, m) in body.iter_mut().zip(&c.by_model) {
            row.push(m.usd.map_or("sin precio".into(), usd));
        }
    }
    table("Por modelo", &head, &body);
}

/// Un modelo sin precio nunca cuenta como 0 $: se dice que falta.
fn total_cost(c: &Cost) -> String {
    let missing = c.by_model.iter().any(|m| m.usd.is_none());
    match (c.by_model.iter().any(|m| m.usd.is_some()), missing) {
        (false, true) => "sin precio".into(),
        (_, true) => format!("{} + sin precio", usd(c.usd)),
        _ => usd(c.usd),
    }
}

fn usd(v: f64) -> String {
    format!("{v:.2} $")
}

fn rows_table(title: &str, key: &str, rows: &[Row], limit: usize) {
    let body: Vec<Vec<String>> = rows
        .iter()
        .take(limit)
        .map(|r| totals_cells(cut(&r.key, 48), &r.totals))
        .collect();
    table(
        title,
        &[
            key,
            "peticiones",
            "input",
            "caché leída",
            "caché escrita",
            "output",
            "total",
        ],
        &body,
    );
}

fn totals_cells(key: String, t: &Totals) -> Vec<String> {
    vec![
        key,
        t.requests.to_string(),
        human(t.input),
        human(t.cache_read),
        human(t.cache_write),
        human(t.output),
        human(t.total()),
    ]
}

fn sessions_table(title: &str, s: &Summary, limit: usize) {
    let body: Vec<Vec<String>> = s
        .by_session
        .iter()
        .take(limit)
        .map(|r| {
            vec![
                r.session_id.chars().take(8).collect(),
                r.agent.name().to_string(),
                cut(&r.project, 24),
                cut(&r.branch, 32),
                r.start.with_timezone(&Local).format("%d/%m %H:%M").to_string(),
                duration(r.active_secs),
                r.totals.requests.to_string(),
                human(r.totals.total()),
            ]
        })
        .collect();
    table(
        title,
        &[
            "sesión",
            "agente",
            "proyecto",
            "rama",
            "inicio",
            "activo",
            "peticiones",
            "total",
        ],
        &body,
    );
}

fn window_line(w: &Window) -> String {
    let name = match w.window_minutes {
        300 => "ventana de 5 h".to_string(),
        10080 => "ventana semanal".to_string(),
        m => format!("ventana de {m} min"),
    };
    let reset = match w.resets_at {
        Some(at) if at <= Utc::now() => "ya se ha reiniciado; el % es de antes".to_string(),
        Some(at) => format!("se reinicia el {}", at.with_timezone(&Local).format("%d/%m %H:%M")),
        None => "sin fecha de reinicio".to_string(),
    };
    format!("{name:<18} {:>3.0} % usado · {reset}", w.used_percent)
}

/// Primera columna a la izquierda, el resto a la derecha.
fn table(title: &str, head: &[&str], rows: &[Vec<String>]) {
    if !title.is_empty() {
        println!("\n{title}");
    }
    let width = |i: usize| {
        rows.iter()
            .map(|r| r[i].chars().count())
            .chain([head[i].chars().count()])
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..head.len()).map(width).collect();
    let print_row = |cells: &[&str]| {
        let line: Vec<String> = cells
            .iter()
            .zip(&widths)
            .enumerate()
            .map(|(i, (c, w))| if i == 0 { format!("{c:<w$}") } else { format!("{c:>w$}") })
            .collect();
        println!("  {}", line.join("  "));
    };
    print_row(head);
    for r in rows {
        print_row(&r.iter().map(String::as_str).collect::<Vec<_>>());
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max - 1).chain(['…']).collect()
    }
}

fn human(n: u64) -> String {
    let f = n as f64;
    match n {
        1_000_000_000.. => format!("{:.2}B", f / 1e9),
        1_000_000.. => format!("{:.1}M", f / 1e6),
        1_000.. => format!("{:.1}k", f / 1e3),
        _ => n.to_string(),
    }
}

fn duration(secs: u64) -> String {
    format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
}
