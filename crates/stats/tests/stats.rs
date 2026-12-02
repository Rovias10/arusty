use stats::{Agent, Filter, load, parse_codex_file, resolve_project, summarize};
use std::fs;
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tuterm-stats-{}-{name}", std::process::id()));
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
