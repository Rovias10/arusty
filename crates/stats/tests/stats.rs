use stats::{Agent, Filter, Pricing, load, load_cached, parse_codex_file, resolve_project, summarize};
use std::fs;
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("arusty-stats-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn claude_dedup_por_mensaje_y_peticion() {
    // `msg_A` aparece en 3 líneas, `msg_B` en el transcript y en el del subagente,
    // y el mensaje `<synthetic>` llega con todo a cero.
    let data = load(&[(Agent::Claude, fixtures().join("claude"))]);
    let s = summarize(&data, &Filter::default());
    let t = &s.totals;
    assert_eq!(t.requests, 3);
    assert_eq!(
        (t.input, t.cache_read, t.cache_write, t.output, t.reasoning),
        (14, 300, 80, 16, 2)
    );
    assert_eq!(s.sessions, 1, "el subagente cuenta en la sesión del padre");
    // Huecos de 10+50+60+60 s; el de 17 min hasta el `system` no cuenta.
    assert_eq!(s.active_secs, 180);
    // `msg_B` se escribió con `cwd: /tmp` y el subagente arrancó en `repo/memory`,
    // pero el proyecto sale del `cwd` con el que arrancó el padre.
    assert_eq!(s.by_project.len(), 1);
    assert_eq!(s.by_project[0].key, "repo");
}

#[test]
fn codex_deltas_del_acumulado() {
    // Acumulados: 100 → 100 (repetido) → 250 → 40 (reinicio).
    let d = parse_codex_file(&fixtures().join("codex/rollout-2026-11-01T10-00-00-cx1.jsonl")).unwrap();
    assert_eq!(d.records.len(), 3);
    let sum = |f: fn(&stats::Record) -> u64| d.records.iter().map(f).sum::<u64>();
    assert_eq!(sum(|r| r.input), 40 + 60 + 40, "input sin caché");
    assert_eq!(sum(|r| r.cache_read), 60 + 90);
    assert_eq!(sum(|r| r.output), 10 + 20 + 5);
    assert_eq!(sum(|r| r.reasoning), 4);
    assert!(
        d.records
            .iter()
            .all(|r| r.model == "gpt-6.1-sol" && r.branch == "main" && r.session_id == "cx1")
    );

    // El último evento trae `rate_limits` sin ventanas: se queda el anterior.
    let l = d.limits.unwrap();
    assert_eq!(l.limit_id.as_deref(), Some("codex"));
    assert_eq!(l.primary.unwrap().used_percent, 37.0);
    assert_eq!(l.secondary.unwrap().window_minutes, 10080);
}

#[test]
fn codex_zst_prefiere_token_usage_record() {
    let lines = [
        r#"{"timestamp":"2026-11-02T10:00:00Z","type":"session_meta","payload":{"id":"cx2","cwd":"/nonexistent/p"}}"#,
        r#"{"timestamp":"2026-11-02T10:00:01Z","type":"token_usage_record","payload":{"response_id":"r1","usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":10,"reasoning_output_tokens":3}}}"#,
        r#"{"timestamp":"2026-11-02T10:00:01Z","type":"token_usage_record","payload":{"response_id":"r1","usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":10,"reasoning_output_tokens":3}}}"#,
        r#"{"timestamp":"2026-11-02T10:00:02Z","type":"token_usage_record","payload":{"response_id":"r2","usage":{"input_tokens":50,"cached_input_tokens":50,"output_tokens":5,"reasoning_output_tokens":0}}}"#,
        r#"{"timestamp":"2026-11-02T10:00:03Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":999,"cached_input_tokens":0,"output_tokens":999,"reasoning_output_tokens":0}},"rate_limits":null}}"#,
    ];
    let path = temp_dir("zst").join("rollout-x.jsonl.zst");
    fs::write(&path, zstd::encode_all(lines.join("\n").as_bytes(), 3).unwrap()).unwrap();

    let d = parse_codex_file(&path).unwrap();
    assert_eq!(d.records.len(), 2);
    let sum = |f: fn(&stats::Record) -> u64| d.records.iter().map(f).sum::<u64>();
    assert_eq!(
        (sum(|r| r.input), sum(|r| r.cache_read), sum(|r| r.output)),
        (60, 90, 15)
    );
    assert_eq!(d.events.len(), 5);
}

#[test]
fn worktree_cuenta_como_repo_principal() {
    let root = temp_dir("wt");
    fs::create_dir_all(root.join("repo/.git/worktrees/feat")).unwrap();
    fs::write(root.join("repo/.git/worktrees/feat/commondir"), "../..\n").unwrap();
    fs::create_dir_all(root.join("otro/feat")).unwrap();
    let gitdir = root.join("repo/.git/worktrees/feat");
    fs::write(root.join("otro/feat/.git"), format!("gitdir: {}\n", gitdir.display())).unwrap();

    let project = |p: PathBuf| resolve_project(p.to_str().unwrap());
    assert_eq!(project(root.join("repo/src")), "repo");
    assert_eq!(project(root.join("otro/feat")), "repo");
    assert_eq!(project(root.join("otro/feat/no/existe")), "repo");
    // Worktree ya borrado dentro del repo: al subir aparece el `.git` del repo.
    assert_eq!(project(root.join("repo/.claude/worktrees/borrado")), "repo");
    assert_eq!(resolve_project("/nonexistent/zzz/ultimo"), "ultimo");
}

#[test]
fn filtro_por_proyecto_y_agente() {
    let data = load(&[
        (Agent::Claude, fixtures().join("claude")),
        (Agent::Codex, fixtures().join("codex")),
    ]);
    let count = |f: Filter| summarize(&data, &f).totals.requests;
    assert_eq!(count(Filter::default()), 6);
    assert_eq!(
        count(Filter {
            project: Some("REPO".into()),
            ..Default::default()
        }),
        3
    );
    assert_eq!(
        count(Filter {
            project: Some("proj-a".into()),
            ..Default::default()
        }),
        3
    );
    assert_eq!(
        count(Filter {
            agent: Some(Agent::Codex),
            ..Default::default()
        }),
        3
    );
    let since = "2026-11-01T10:01:30Z".parse().ok();
    assert_eq!(
        count(Filter {
            since,
            ..Default::default()
        }),
        2,
        "quedan msg_B y el delta del reinicio"
    );
}

fn all_fixtures() -> Vec<(Agent, PathBuf)> {
    vec![
        (Agent::Claude, fixtures().join("claude")),
        (Agent::Codex, fixtures().join("codex")),
    ]
}

/// Resumen y registros en JSON, para comparar dos cargas.
fn snapshot(data: &stats::Dataset) -> String {
    let s = summarize(data, &Filter::default());
    serde_json::to_string(&(s, &data.records)).unwrap()
}

#[test]
fn cache_da_lo_mismo_que_sin_cache() {
    let db = temp_dir("cache-igual").join("stats.db");
    let sin = snapshot(&load(&all_fixtures()));
    assert_eq!(snapshot(&load_cached(&all_fixtures(), Some(&db))), sin, "en frío");
    assert!(db.exists());
    assert_eq!(snapshot(&load_cached(&all_fixtures(), Some(&db))), sin, "en caliente");
}

#[test]
fn cache_relee_el_fichero_que_cambia() {
    let dir = temp_dir("cache-cambia");
    let root = dir.join("codex");
    fs::create_dir_all(&root).unwrap();
    let path = root.join("rollout-c.jsonl");
    let meta =
        r#"{"timestamp":"2026-11-02T10:00:00Z","type":"session_meta","payload":{"id":"c","cwd":"/nonexistent/p"}}"#;
    let rec = |id: &str, out: u32| {
        format!(
            r#"{{"timestamp":"2026-11-02T10:00:01Z","type":"token_usage_record","payload":{{"response_id":"{id}","usage":{{"input_tokens":1,"cached_input_tokens":0,"output_tokens":{out},"reasoning_output_tokens":0}}}}}}"#
        )
    };
    let db = dir.join("stats.db");
    let roots = [(Agent::Codex, root.clone())];
    let output = || {
        load_cached(&roots, Some(&db))
            .records
            .iter()
            .map(|r| r.output)
            .sum::<u64>()
    };
    let touch = |t| {
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(t)
            .unwrap()
    };

    fs::write(&path, format!("{meta}\n{}\n", rec("r1", 10))).unwrap();
    assert_eq!(output(), 10);
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();

    // Mismo tamaño y misma fecha: sale de la caché aunque el contenido cambie.
    fs::write(&path, format!("{meta}\n{}\n", rec("r1", 90))).unwrap();
    touch(mtime);
    assert_eq!(output(), 10);

    // Otra fecha: se relee.
    let later = mtime + std::time::Duration::from_secs(1);
    touch(later);
    assert_eq!(output(), 90);

    // Otro tamaño con la misma fecha: se relee.
    fs::write(&path, format!("{meta}\n{}\n{}\n", rec("r1", 90), rec("r2", 5))).unwrap();
    touch(later);
    assert_eq!(output(), 95);

    // Un fichero borrado sale de los resultados.
    fs::remove_file(&path).unwrap();
    assert_eq!(output(), 0);
}

#[test]
fn cache_rota_o_sin_permiso_no_falla() {
    let dir = temp_dir("cache-rota");
    let sin = snapshot(&load(&all_fixtures()));

    let rota = dir.join("rota.db");
    fs::write(&rota, b"esto no es una base de datos").unwrap();
    assert_eq!(snapshot(&load_cached(&all_fixtures(), Some(&rota))), sin);
    assert_eq!(snapshot(&load_cached(&all_fixtures(), Some(&rota))), sin);

    // La carpeta de la caché es un fichero: no se puede crear.
    let fichero = dir.join("no-carpeta");
    fs::write(&fichero, b"").unwrap();
    assert_eq!(
        snapshot(&load_cached(&all_fixtures(), Some(&fichero.join("stats.db")))),
        sin
    );
}

#[test]
fn mapa_de_calor_por_dia_y_hora_local() {
    let data = load(&all_fixtures());
    let s = summarize(&data, &Filter::default());
    let sum: u64 = s.heatmap.iter().flatten().sum();
    assert_eq!(sum, s.totals.total(), "el mapa reparte todos los tokens");

    // Todo pasó el domingo 2026-11-01 entre las 10:00 y las 10:03 UTC: domingo en cualquier
    // zona de UTC−10 a UTC+13. La hora sale de la zona local de quien corre el test.
    let ts: chrono::DateTime<chrono::Utc> = "2026-11-01T10:00:10Z".parse().unwrap();
    let hour = chrono::Timelike::hour(&ts.with_timezone(&chrono::Local)) as usize;
    assert_eq!(s.heatmap[6][hour], sum, "fila 6 = domingo");

    // Respeta los filtros: solo Codex.
    let codex = summarize(
        &data,
        &Filter {
            agent: Some(Agent::Codex),
            ..Default::default()
        },
    );
    assert_eq!(codex.heatmap.iter().flatten().sum::<u64>(), codex.totals.total());
    assert!(codex.totals.total() > 0 && codex.totals.total() < sum);
}

#[test]
fn coste_por_modelo_desde_pricing_toml() {
    let pricing = Pricing::load(&fixtures().join("pricing.toml")).unwrap().unwrap();
    let mut s = summarize(&load(&all_fixtures()), &Filter::default());
    let cost = pricing.cost(&s);

    let of = |m: &str| cost.by_model.iter().find(|c| c.model == m).unwrap().usd;
    // Opus, al precio del patrón exacto y no al de `claude-opus-*`.
    let t = &s.by_model.iter().find(|r| r.key == "claude-opus-5-5").unwrap().totals;
    assert!(t.input > 0 && t.cache_read > 0 && t.cache_write > 0 && t.output > 0);
    let opus = (t.input as f64 * 1.0
        + t.cache_read as f64 * 0.5
        + t.cache_write as f64 * 4.0
        + t.output as f64 * 2.0)
        / 1e6;
    assert!((of("claude-opus-5-5").unwrap() - opus).abs() < 1e-12);
    // El subagente usa Haiku y Codex `gpt-6.1-sol`: ninguno tiene precio.
    assert_eq!(of("claude-haiku-5-5"), None, "sin precio, no 0 $");
    assert_eq!(of("gpt-6.1-sol"), None, "sin precio, no 0 $");
    assert!((cost.usd - opus).abs() < 1e-12, "el total solo suma los modelos con precio");

    // El JSON lleva el coste solo si se ha calculado.
    assert!(!serde_json::to_string(&s).unwrap().contains("\"cost\""));
    s.cost = Some(cost);
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!(json["cost"]["by_model"].as_array().unwrap().len(), s.by_model.len());
}

#[test]
fn texto_del_coste() {
    use stats::{Cost, ModelCost, human};
    let m = |usd| ModelCost { model: "m".into(), usd };
    let cost = |by_model: Vec<ModelCost>| Cost { usd: by_model.iter().filter_map(|m| m.usd).sum(), by_model };
    assert_eq!(cost(vec![m(Some(1.5)), m(Some(2.0))]).text(), "3.50 $");
    assert_eq!(cost(vec![m(Some(1.5)), m(None)]).text(), "1.50 $ + sin precio", "uno sin precio no cuenta como 0 $");
    assert_eq!(cost(vec![m(None)]).text(), "sin precio");
    assert_eq!(m(None).text(), "sin precio");
    assert_eq!(m(Some(0.004)).text(), "0.00 $");
    assert_eq!([human(950), human(12_345), human(4_560_000), human(1_200_000_000)], ["950", "12.3k", "4.6M", "1.20B"]);
}

#[test]
fn pricing_sin_fichero_o_roto() {
    let dir = temp_dir("pricing");
    let defaults = Pricing::load(&dir.join("no-existe.toml")).unwrap().unwrap();
    assert_eq!(defaults.find("claude-opus-5-5").unwrap().write_1h(), 8.0, "sin fichero, los precios por defecto");

    let roto = |text: &str| {
        let path = dir.join("roto.toml");
        fs::write(&path, text).unwrap();
        Pricing::load(&path).unwrap_err()
    };
    let precio = "[[precio]]\nmodelo = \"m\"\nentrada = 1\nsalida = 1\ncache_leida = 1\n";
    assert!(roto(precio).contains("cache_escrita"), "falta una clave");
    assert!(roto(&format!("{precio}cache_escrita = 1\nsalda = 2\n")).contains("salda"));
    assert!(roto(&format!("{precio}cache_escrita = -1\n")).contains("no válido"));
    assert!(roto(&format!("{precio}cache_escrita = 1\ncache_escrita_1h = -1\n")).contains("no válido"));
    // Sin `cache_escrita_1h`, la de 1 h vale `cache_escrita`: un fichero antiguo da el mismo coste.
    let p = Pricing::parse(&format!("{precio}cache_escrita = 3\n")).unwrap();
    assert_eq!(p.find("m").unwrap().write_1h(), 3.0);
    let p = Pricing::parse(&format!("{precio}cache_escrita = 3\ncache_escrita_1h = 5\n")).unwrap();
    assert_eq!(p.find("m").unwrap().write_1h(), 5.0);
}

#[test]
fn los_precios_por_defecto_son_los_del_ejemplo() {
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("pricing.example.toml")).unwrap();
    let example = Pricing::parse(&text).unwrap();
    let defaults = Pricing::defaults();
    assert_eq!(defaults.precio.len(), example.precio.len());
    for e in &example.precio {
        let d = defaults.find(&e.modelo).unwrap_or_else(|| panic!("{} sin precio por defecto", e.modelo));
        assert_eq!((d.entrada, d.salida, d.cache_leida), (e.entrada, e.salida, e.cache_leida), "{}", e.modelo);
        // El ejemplo pone en `cache_escrita` la escritura de 1 h.
        assert_eq!(d.write_1h(), e.cache_escrita, "{}", e.modelo);
    }
}

#[test]
fn el_ejemplo_tiene_precio_para_los_ids_reales() {
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("pricing.example.toml")).unwrap();
    let p = Pricing::parse(&text).unwrap();
    for id in [
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-haiku-4-5-20251001",
        "gpt-6.1-sol",
        "gpt-5.6-luna",
    ] {
        assert!(p.find(id).is_some(), "{id} sin precio");
    }
    assert_eq!(p.find("claude-opus-5-5").unwrap().entrada, 4.0);
    assert!(p.find("claude-opus-5").is_none(), "sin `*` el id tiene que ser idéntico");
}
