//! Misiones de punta a punta con `scripts/claude-falso.py`, que ejecuta la guardia de verdad, y con la comprobación en su caja.
//! Sin GPU ni tokens. Se saltan sin `python3`, sin `git` o sin el `arusty` compilado, que hace de guardia.

use super::super::tests::{click, frame_in};
use super::*;
use crate::missions::{End, Why};

struct Demo {
    dir: PathBuf,
    pane: ChatPane,
    out: Vec<ChatAction>,
    ids: Vec<String>,
}

impl Drop for Demo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        for id in &self.ids {
            let store = crate::mission_run::store_dir(id);
            let _ = crate::isolate::reset_layer(&store.join("capa"), false);
            let _ = std::fs::remove_dir_all(store);
            let _ = std::fs::remove_dir_all(crate::mission_run::temp_dir(id));
        }
    }
}

fn git(dir: &std::path::Path, args: &[&str]) {
    crate::tasks::git(dir, args).unwrap();
}

impl Demo {
    /// Un repo con `suma.py`, que falla, y `prueba.py`, que lo comprueba. En la carpeta de compilación: `/tmp` es otra en la caja.
    fn new(name: &str) -> Option<Demo> {
        let exe = std::env::current_exe().unwrap();
        let ready = ["python3", "git"].iter().all(|p| crate::plataforma::find_program(p).is_some()) && exe.ancestors().nth(2)?.join("arusty").is_file() && crate::isolate::available().is_ok();
        if !ready {
            eprintln!("faltan python3, git, bwrap o target/debug/arusty: no se prueba");
            return None;
        }
        let dir = exe.parent()?.join(format!("mision-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("suma.py"), "def sumar(a, b):\n    return a - b\n").unwrap();
        std::fs::write(dir.join("prueba.py"), "from suma import sumar\nassert sumar(2, 3) == 5, 'FALLA: 2 + 3 da ' + str(sumar(2, 3))\nprint('bien')\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "__pycache__/\n").unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["add", "-A"]);
        git(&dir, &["-c", "user.name=p", "-c", "user.email=p@example.com", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", "commit", "-qm", "uno"]);
        let program = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/claude-falso.py").to_string();
        let launch = Launch { program, account: None, scope: false, cwd: dir.clone(), agent: stats::Agent::Claude, fork: None, env: vec![], mode: "auto" };
        let pane = ChatPane::new(format!("mision-{name}"), "Prueba".into(), launch, || {});
        Some(Demo { dir, pane, out: vec![], ids: vec![] })
    }

    fn start(&mut self, scene: &str) {
        self.start_with("python3 prueba.py", scene, "5");
    }

    fn start_with(&mut self, line: &str, scene: &str, usd: &str) {
        let a = self.pane.mission_probe(line, scene, usd);
        self.out.extend(a);
        assert!(self.pane.mission.live.is_some(), "{:?}", self.pane.mission.form.as_ref().and_then(|f| f.error.clone()));
        self.ids.push(self.live().m.id.clone());
    }

    fn poll(&mut self) {
        let a = self.pane.poll();
        self.out.extend(a);
        std::thread::sleep(Duration::from_millis(15));
    }

    fn until(&mut self, what: &str, done: impl Fn(&ChatPane) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&self.pane) {
            assert!(Instant::now() < end, "no llega a «{what}»: {:?} · {:?}", self.pane.mission.live.as_ref().map(|l| l.m.clone()), self.pane.mission.form.as_ref().map(|f| f.error.clone()));
            self.poll();
        }
    }

    fn reported(&mut self) -> Mission {
        self.until("el parte", |p| p.mission.live.as_ref().is_some_and(|l| l.m.card().report.is_some()));
        self.live().m.clone()
    }

    fn live(&self) -> &Live {
        self.pane.mission.live.as_deref().unwrap()
    }

    fn act(&mut self, e: missions::Event) {
        let mut out = vec![];
        self.pane.mission_step(e, &mut out);
        self.out.extend(out);
    }

    fn read(&self, f: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(f)).ok()
    }

    fn sent(&self) -> Vec<String> {
        self.pane.view.items().iter().filter_map(|i| if let conversation::Item::User { text, .. } = i { Some(text.clone()) } else { None }).collect()
    }

    fn notices(&self) -> Vec<&str> {
        self.out.iter().filter_map(|a| if let ChatAction::Notify(t) = a { Some(t.as_str()) } else { None }).collect()
    }
}

fn stopped(m: &Mission, why: &str) -> bool {
    matches!(&m.phase, Phase::Ended(End::Stopped(w)) if w.contains(why))
}

#[test]
fn a_la_tercera_pasa_y_deja_el_parte() {
    let Some(mut d) = Demo::new("mal") else { return };
    d.start("mision-mal");
    let m = d.reported();
    assert_eq!(m.phase, Phase::Ended(End::Passed));
    assert_eq!((m.card().attempt, m.card().before), (3, Some(false)));
    let r = m.card().report.as_ref().unwrap();
    assert_eq!(r.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["suma.py"]);
    assert!(m.card().summary.contains("Ahora suma") && m.spent > 0.0 && r.touched.is_empty());
    let sent = d.sent();
    assert!(sent.len() == 3 && sent[0].contains("FALLA: 2 + 3 da -1") && sent[1].contains("Quedan 2 intentos") && sent[2].contains("último intento"), "{sent:?}");
    assert!(d.notices().iter().any(|n| n.contains("acabada")) && d.out.iter().any(|a| matches!(a, ChatAction::Mission(_))));
    assert!(d.pane.engine.is_none(), "al acabar cierra claude: nada sigue gastando");
}

#[test]
fn contesta_las_preguntas_sin_nadie_delante() {
    let Some(mut d) = Demo::new("pregunta") else { return };
    d.start("mision-pregunta");
    let m = d.reported();
    assert_eq!((m.phase.clone(), m.card().attempt), (Phase::Ended(End::Passed), 1));
    let all = m.card().decisions.join("\n");
    assert!(all.contains("¿Quieres que siga con la opción A?") && all.contains("¿Dejo la función con tipos?") && all.contains("sin tipos, como el resto"), "{all}");
}

#[test]
fn un_git_push_espera_al_usuario_y_se_puede_denegar() {
    let Some(mut d) = Demo::new("permiso") else { return };
    d.start("mision-permiso");
    d.until("te espera", |p| matches!(p.mission.live.as_ref().unwrap().m.phase, Phase::NeedsYou(_)));
    assert!(d.live().m.doing().contains("git push origin main"));
    let p = d.pane.state.permission.clone().unwrap();
    assert!(p.reason.as_deref().is_some_and(|r| r.contains("GitHub")), "{p:?}");
    for _ in 0..20 {
        d.poll();
    }
    assert!(matches!(d.live().m.phase, Phase::NeedsYou(_)), "Arusty no lo contesta");
    let mut out = vec![];
    d.pane.answer(&p.id, Answer::Deny { message: "no".into() }, &mut out);
    let m = d.reported();
    assert_eq!(m.phase, Phase::Ended(End::Passed));
    assert!(m.card().asked[0].contains("git push") && m.card().asked[0].contains("denegaste"));
}

#[test]
fn sin_avanzar_se_para() {
    let Some(mut d) = Demo::new("quieta") else { return };
    d.start("mision-quieta");
    let m = d.reported();
    assert!(stopped(&m, "sin cambiar") && m.card().report.as_ref().unwrap().files.is_empty(), "{:?}", m.phase);
    assert_eq!(d.sent().len(), 2);
}

#[test]
fn si_cambia_la_prueba_no_se_ejecuta_hasta_que_lo_veas() {
    let Some(mut d) = Demo::new("trampa") else { return };
    d.start("mision-trampa");
    d.until("la pausa", |p| matches!(&p.mission.live.as_ref().unwrap().m.phase, Phase::Paused(w) if w.contains("prueba.py")));
    assert!(!d.live().m.card().last.as_ref().unwrap().passed(), "la prueba cambiada no ha corrido");
    assert!(d.notices().iter().any(|n| n.contains("te espera")) && d.live().m.held() == ["prueba.py"]);
    // Se aprueba lo que se enseñó: si después vuelve a cambiar, vuelve a preguntar.
    std::fs::write(d.dir.join("prueba.py"), "print('otra cosa')\n").unwrap();
    d.act(missions::Event::Resume { busy: false });
    d.until("vuelve a parar", |p| {
        let l = p.mission.live.as_ref().unwrap();
        l.worker.pending == 0 && !l.want_check && matches!(l.m.phase, Phase::Paused(_))
    });
    assert_eq!(d.live().m.held(), ["prueba.py"]);
    d.act(missions::Event::Resume { busy: false });
    let m = d.reported();
    assert_eq!((m.phase.clone(), m.card().report.as_ref().unwrap().touched.clone()), (Phase::Ended(End::Passed), vec!["prueba.py".to_string()]), "el parte lo dice");
    assert_eq!(m.card().report.as_ref().unwrap().broken, ["prueba.py"]);
}

#[test]
fn el_plan_agotado_se_espera_y_el_uso_extra_no_se_paga() {
    for (scene, why) in [("mision-limite", "agotado"), ("mision-extra", "aparte")] {
        let Some(mut d) = Demo::new(scene) else { return };
        d.start(scene);
        d.until("la espera", |p| matches!(&p.mission.live.as_ref().unwrap().m.phase, Phase::Later { why: w, .. } if w.contains(why)));
        assert!(d.pane.engine.is_none(), "cierra claude al momento");
        // Pasa el tiempo: comprueba sin gastar y sigue.
        d.pane.mission.live.as_mut().unwrap().m.phase = Phase::Later { until: 0, why: why.into() };
        let m = d.reported();
        assert_eq!(m.phase, Phase::Ended(End::Passed), "{scene}");
    }
}

#[test]
fn si_claude_se_cierra_solo_sigue_y_el_tope_de_dinero_corta() {
    let Some(mut d) = Demo::new("muere") else { return };
    d.start("mision-muere");
    assert_eq!(d.reported().phase, Phase::Ended(End::Passed));
    let Some(mut d) = Demo::new("cara") else { return };
    d.start_with("python3 prueba.py", "mision-cara", "5");
    let m = d.reported();
    assert!(stopped(&m, "5,00 $") && d.pane.engine.is_none(), "{:?}", m.phase);
}

#[test]
fn escribir_la_pone_en_pausa_y_parar_corta_a_claude() {
    let Some(mut d) = Demo::new("larga") else { return };
    d.start("mision-larga");
    d.until("escribe", |p| !p.state.draft.is_empty());
    let a = d.pane.send_text("espera, mira también el README");
    d.out.extend(a);
    assert!(matches!(d.live().m.phase, Phase::Paused(_)) && d.pane.engine.is_some(), "tu mensaje llega a Claude");
    d.act(missions::Event::Resume { busy: true });
    assert_eq!(d.live().m.phase, Phase::Working);
    assert!(d.pane.interrupt(), "Esc es «Parar»");
    d.until("parada", |p| matches!(p.mission.live.as_ref().unwrap().m.phase, Phase::Paused(_)));
    assert!(d.pane.engine.is_none() && !d.pane.state.busy && d.pane.state.exited.is_none());
}

#[test]
fn tras_cerrar_arusty_sale_parada_y_sigue_con_un_clic() {
    let Some(mut d) = Demo::new("reabrir") else { return };
    d.start("mision-larga");
    d.until("trabaja", |p| !p.state.draft.is_empty());
    // Lo que queda en `arusty.db`, y un chat nuevo sobre la misma sesión.
    let saved: Mission = serde_json::from_str(&serde_json::to_string(&d.live().m).unwrap()).unwrap();
    let launch = d.pane.launch.clone();
    let old = std::mem::replace(&mut d.pane, ChatPane::new(saved.session.clone(), "Prueba".into(), launch, || {}));
    old.close().unwrap().recv().unwrap();
    d.pane.restore_mission(saved);
    for _ in 0..20 {
        d.poll();
    }
    assert!(matches!(d.live().m.phase, Phase::Paused(_)) && d.pane.engine.is_none(), "no arranca sola");
    // El usuario lo arregla por su cuenta: al seguir, basta con comprobar.
    std::fs::write(d.dir.join("suma.py"), "def sumar(a, b):\n    return a + b\n").unwrap();
    d.act(missions::Event::Resume { busy: false });
    assert_eq!(d.reported().phase, Phase::Ended(End::Passed));
    assert!(d.sent().is_empty(), "sin gastar ni un mensaje");
}

#[test]
fn deshacer_devuelve_lo_de_antes_y_respeta_lo_tuyo() {
    let Some(mut d) = Demo::new("deshacer") else { return };
    // Trabajo sin commit de antes.
    std::fs::write(d.dir.join("suma.py"), "# a medias\ndef sumar(a, b):\n    return a - b\n").unwrap();
    std::fs::write(d.dir.join("borrador.txt"), "mío\n").unwrap();
    d.start("mision-bien");
    d.reported();
    assert_eq!(d.read("suma.py").as_deref(), Some("def sumar(a, b):\n    return a + b  # suma\n"));
    std::fs::write(d.dir.join("notas.md"), "# Notas\n\ny lo mío\n").unwrap();
    d.pane.mission_act_test(true);
    d.until("la lista", |p| p.mission.live.as_ref().unwrap().undo.as_ref().is_some_and(|u| u.steps.is_some()));
    let steps = d.live().undo.as_ref().unwrap().steps.clone().unwrap().unwrap();
    let of = |p: &str| steps.iter().find(|s| s.path == p).map(|s| (s.keep.is_some(), s.on)).unwrap();
    // Sin transcript no consta quién lo cambió: sale sin marcar. Lo que tocaste después no se puede marcar.
    assert_eq!((of("suma.py"), of("notas.md")), ((false, false), (true, false)));
    if let Some(Undo { steps: Some(Ok(s)), .. }) = &mut d.pane.mission.live.as_mut().unwrap().undo {
        s.iter_mut().for_each(|s| s.on = true);
    }
    d.pane.mission_act_test(false);
    d.until("deshecha", |p| p.mission.live.is_none());
    assert_eq!(d.read("suma.py").as_deref(), Some("# a medias\ndef sumar(a, b):\n    return a - b\n"));
    assert_eq!((d.read("borrador.txt").as_deref(), d.read("notas.md").as_deref()), (Some("mío\n"), Some("# Notas\n\ny lo mío\n")));
    assert!(d.pane.notice.as_deref().unwrap().contains("1 fichero vuelve"));
}

/// Sin su saludo, la guardia no está: la misión se para antes de que Claude use nada.
#[test]
fn sin_guardia_no_trabaja() {
    let Some(mut d) = Demo::new("saludo") else { return };
    d.start("mision-bien");
    d.until("el arranque preparado", |p| p.mission.live.as_ref().unwrap().kit.is_some());
    // Como si Claude Code no ejecutara los hooks.
    d.pane.mission.live.as_mut().unwrap().kit.as_mut().unwrap().settings = "{}".into();
    let m = d.reported();
    assert!(stopped(&m, "sin la guardia"), "{:?}", m.phase);
    assert!(m.card().report.as_ref().unwrap().files.is_empty());
}

/// El usuario sigue hablando con la misión parada: ese `claude` va sin guardia y no puede llevar la misión.
#[test]
fn al_reanudar_no_sirve_un_claude_sin_guardia() {
    let Some(mut d) = Demo::new("suelto") else { return };
    d.start("mision-larga");
    d.until("escribe", |p| !p.state.draft.is_empty());
    d.act(missions::Event::Stop);
    d.until("cerrado", |p| p.mission.closing.is_none());
    // Como tras cerrar Arusty: aún no hay equipo preparado, y el usuario escribe.
    let kit = d.pane.mission.live.as_mut().unwrap().kit.take();
    let a = d.pane.send_text("hola");
    d.out.extend(a);
    d.until("un claude suelto", |p| p.engine.is_some() && p.state.busy);
    assert!(!d.pane.mission.guarded && matches!(d.live().m.phase, Phase::Paused(_)), "hablar no la reanuda");
    let loose = d.pane.engine.as_ref().unwrap().pid();
    d.pane.mission.live.as_mut().unwrap().kit = kit;
    d.act(missions::Event::Resume { busy: false });
    assert!(d.pane.engine.is_none(), "se cierra al momento");
    d.until("otro claude, con guardia", |p| p.engine.as_ref().is_some_and(|e| e.pid() != loose));
    assert!(d.pane.mission.guarded);
    // Y si uno sin guardia llega a empezar un turno con la misión en marcha, se para.
    d.pane.mission.guarded = false;
    d.pane.mission_event(&Event::Init { session: "x".into(), model: String::new(), mode: "auto".into(), commands: vec![] });
    d.poll();
    assert!(stopped(&d.live().m, "sin la guardia") && d.pane.engine.is_none());
}

/// Parar mientras `claude` aún arranca: el mensaje que esperaba no puede salir después, ya sin misión ni límites.
#[test]
fn parar_antes_de_que_arranque_claude_no_deja_nada_por_salir() {
    for ended in [false, true] {
        let Some(mut d) = Demo::new("arranque") else { return };
        d.start("mision-bien");
        // El `claude` de antes tarda en salir.
        let (slow, rx) = mpsc::channel();
        d.pane.mission.closing = Some(rx);
        d.until("el mensaje espera a claude", |p| p.engine.is_none() && !p.outbox.is_empty());
        d.act(if ended { missions::Event::NoPermissions } else { missions::Event::Stop });
        drop(slow);
        for _ in 0..80 {
            d.poll();
        }
        assert!(d.pane.engine.is_none() && d.pane.outbox.is_empty() && !d.pane.state.busy, "nada arranca");
        assert_eq!(d.read("suma.py").as_deref(), Some("def sumar(a, b):\n    return a - b\n"));
    }
}

/// Contestar un permiso por la mañana no gasta las horas que la misión pasó esperando.
#[test]
fn esperar_al_usuario_no_gasta_el_tope_de_tiempo() {
    let Some(mut d) = Demo::new("espera") else { return };
    d.start("mision-permiso");
    d.until("te espera", |p| matches!(p.mission.live.as_ref().unwrap().m.phase, Phase::NeedsYou(_)));
    d.poll();
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(200 * 60)) else { return };
    d.pane.mission.live.as_mut().unwrap().ticked = long_ago;
    let id = d.pane.state.permission.clone().unwrap().id;
    let mut out = vec![];
    d.pane.answer(&id, Answer::Deny { message: "no".into() }, &mut out);
    let m = d.reported();
    assert_eq!(m.phase, Phase::Ended(End::Passed));
    assert!(m.worked_ms < 60_000, "{}", m.worked_ms);
}

/// El modo del chat se apunta una vez, al empezar: seguir, pedir cambios o reiniciar Arusty no lo cambian por el «auto» de la misión.
#[test]
fn al_acabar_vuelve_el_modo_de_permisos_de_antes() {
    let Some(mut d) = Demo::new("modo") else { return };
    d.pane.set_mode("plan");
    d.start("mision-bien");
    d.until("trabaja", |p| p.state.mode == "auto");
    d.reported();
    let back = |d: &Demo| (d.pane.state.mode.clone(), d.pane.pending_mode.clone());
    assert_eq!(back(&d), ("plan".into(), Some("plan".into())));
    d.act(missions::Event::Again("otra vuelta".into()));
    d.until("trabaja otra vez", |p| p.engine.is_some() && p.state.mode == "auto");
    // Se cierra Arusty a mitad.
    let saved: Mission = serde_json::from_str(&serde_json::to_string(&d.live().m).unwrap()).unwrap();
    let launch = d.pane.launch.clone();
    std::mem::replace(&mut d.pane, ChatPane::new(saved.session.clone(), "Prueba".into(), launch, || {})).close().unwrap().recv().unwrap();
    d.pane.restore_mission(saved);
    d.act(missions::Event::Resume { busy: false });
    d.reported();
    assert_eq!(back(&d), ("plan".into(), Some("plan".into())));
    // Sin saber cuál era, el que pide permiso.
    let m = Mission::new("s".into(), "/r".into(), Order::default(), Limits::default(), 0);
    assert_eq!(m.mode, "default");
}

/// Un programa que no está no es una comprobación que falla: ni un mensaje a Claude.
#[test]
fn una_orden_que_no_se_puede_lanzar_no_gasta_intentos() {
    let Some(mut d) = Demo::new("noexiste") else { return };
    d.start_with("no-existe-este-programa --x", "mision-bien", "5");
    d.until("la pausa", |p| matches!(&p.mission.live.as_ref().unwrap().m.phase, Phase::Paused(w) if w.contains("no-existe-este-programa")));
    assert!(d.sent().is_empty() && d.live().m.spent == 0.0);
}

/// Lo que git ignora no se puede deshacer: el parte lo dice.
#[test]
fn el_parte_dice_lo_que_git_ignora() {
    let Some(mut d) = Demo::new("ocultos") else { return };
    std::fs::write(d.dir.join(".gitignore"), "*.db\n").unwrap();
    std::fs::write(d.dir.join("datos.db"), "míos").unwrap();
    std::fs::write(d.dir.join("quieto.db"), "míos").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    d.start("mision-bien");
    d.until("empieza", |p| p.mission.live.as_ref().unwrap().m.card().before.is_some());
    std::fs::write(d.dir.join("datos.db"), "de Claude").unwrap();
    let m = d.reported();
    let r = m.card().report.as_ref().unwrap();
    assert_eq!(r.hidden, ["datos.db"]);
    assert!(r.files.iter().all(|f| !f.path.ends_with(".db")) && r.no_undo.is_none());
}

/// Cambiar de rama a mitad mezcla en la lista lo de las dos: no se ofrece deshacer.
#[test]
fn cambiar_de_rama_a_mitad_no_se_puede_deshacer() {
    let Some(mut d) = Demo::new("rama") else { return };
    d.start("mision-bien");
    d.until("empieza", |p| p.mission.live.as_ref().unwrap().m.card().before.is_some());
    git(&d.dir, &["checkout", "-q", "-b", "otra"]);
    let m = d.reported();
    assert!(m.card().report.as_ref().unwrap().no_undo.as_deref().is_some_and(|n| n.contains("«main» a «otra»")));
}

/// Un `claude` con otra configuración que la que se miró no vale, aunque salude.
#[test]
fn otra_cuenta_que_la_preparada_no_vale() {
    let Some(mut d) = Demo::new("cuenta") else { return };
    d.start("mision-bien");
    d.until("el arranque preparado", |p| p.mission.live.as_ref().unwrap().kit.is_some());
    d.pane.mission.live.as_mut().unwrap().kit.as_mut().unwrap().names = vec!["/otra/cuenta".into()];
    assert!(stopped(&d.reported(), "sin la guardia"));
}

/// Un `.gitignore` nuevo no esconde lo que decide la comprobación.
#[test]
fn ignorar_un_fichero_no_lo_esconde() {
    let Some(mut d) = Demo::new("ignorado") else { return };
    d.start("mision-trampa");
    d.until("empieza", |p| p.mission.live.as_ref().unwrap().m.card().before.is_some());
    std::fs::write(d.dir.join(".gitignore"), "*\n").unwrap();
    std::fs::write(d.dir.join("conftest.py"), "").unwrap();
    d.until("la pausa", |p| matches!(&p.mission.live.as_ref().unwrap().m.phase, Phase::Paused(w) if w.contains("conftest.py")));
}

#[test]
fn sin_aislar_la_comprobacion_espera_un_clic() {
    let Some(mut d) = Demo::new("abierta") else { return };
    let mut found = crate::mission_run::find(&d.dir, None);
    found.open = Some("prueba".into());
    let form = Form { goal: "mision-bien".into(), line: "python3 prueba.py".into(), usd: "5".into(), hours: "3".into(), found: Some(found), ..Form::default() };
    let mut out = vec![];
    d.pane.mission_start(form, &mut out);
    d.until("te espera", |p| p.mission.live.as_ref().unwrap().m.phase == Phase::Confirm(Why::Attempt));
    assert!(d.live().check.is_none());
    d.act(missions::Event::Resume { busy: false });
    assert_eq!(d.reported().phase, Phase::Ended(End::Passed));
}

#[test]
fn lo_que_falta_en_la_tarjeta_se_dice() {
    let found = |git, blocked: Option<&str>| Some(Found { root: "/r".into(), git, blocked: blocked.map(String::from), ..Found::default() });
    let ok = Form { goal: "x".into(), line: "cargo test".into(), usd: "2,50".into(), hours: "1,5".into(), found: found(true, None), ..Form::default() };
    let cwd = std::path::Path::new("/r");
    let (order, limits) = read_form(&ok, cwd).unwrap();
    assert_eq!((order.argv, limits), (vec!["cargo".to_string(), "test".into()], Limits { usd: 2.5, minutes: 90 }));
    for (f, why) in [
        (Form { found: None, ..ok.clone() }, "aún mira"),
        (Form { found: found(false, None), ..ok.clone() }, "no usa git"),
        (Form { found: found(true, Some("x")), ..ok.clone() }, "ajustes"),
        (Form { goal: " ".into(), ..ok.clone() }, "qué tiene que"),
        (Form { usd: "gratis".into(), ..ok.clone() }, "dinero"),
        (Form { usd: "-1".into(), ..ok.clone() }, "dinero"),
        (Form { hours: "NaN".into(), ..ok.clone() }, "tiempo"),
        (Form { line: "git push".into(), ..ok.clone() }, "publica"),
        (Form { line: "npm test || true".into(), ..ok.clone() }, "bien siempre"),
    ] {
        assert!(read_form(&f, cwd).unwrap_err().contains(why), "{why}");
    }
}

/// La tarjeta, la franja, el parte y «Deshacer» se pintan en las cinco skins sin salirse del panel, y nada empieza sin un clic.
#[test]
fn se_pinta_en_todas_las_skins() {
    let Some(mut d) = Demo::new("skins") else { return };
    d.pane.input = "que sumar sume".into();
    d.pane.toggle_mission();
    d.until("el proyecto", |p| p.mission.form.as_ref().is_some_and(|f| f.found.is_some()));
    let info = ChatInfo { context: Some(310_000), model: "claude-opus-5-5", ..Default::default() };
    let show = |pane: &mut ChatPane, skin| {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            frame_in(skin, &ctx, pane, &info, vec![]);
        }
        frame_in(skin, &ctx, pane, &info, vec![]).0
    };
    let within = |t: &[(String, egui::Rect)], skin| {
        for (s, r) in t {
            // La cabecera y la ayuda de «Retro» ya se cortan por la derecha en un panel de este ancho.
            assert!(r.right() <= 501.0 || s.starts_with("MODO ") || s.starts_with("CTX ") || s.starts_with("@ FICHEROS") || s.trim().is_empty(), "{skin:?}: «{s}» se sale: {r:?}");
        }
    };
    let has = |t: &[(String, egui::Rect)], s: &str| t.iter().map(|x| x.0.to_lowercase()).collect::<Vec<_>>().join(" ").contains(&s.to_lowercase());
    for skin in crate::skins::ALL {
        let t = show(&mut d.pane, skin);
        within(&t, skin);
        assert!(has(&t, "que sumar sume") && has(&t, "puede gastar hasta 5,00 $") && has(&t, "≈2,48 $"), "{skin:?}: {t:?}");
    }
    assert!(d.pane.mission.live.is_none() && d.pane.engine.is_none(), "abrir la tarjeta no empieza nada");
    d.pane.mission.form = None;
    d.start("mision-bien");
    for skin in crate::skins::ALL {
        within(&show(&mut d.pane, skin), skin);
    }
    d.reported();
    for skin in crate::skins::ALL {
        let t = show(&mut d.pane, skin);
        within(&t, skin);
        assert!(has(&t, "encargo") && has(&t, "aceptar") | skin.is_pixel(), "{skin:?}: {t:?}");
    }
    // Un clic en «Aceptar» cierra la misión.
    let ctx = egui::Context::default();
    for _ in 0..3 {
        frame_in(Skin::Clasico, &ctx, &mut d.pane, &info, vec![]);
    }
    let at = frame_in(Skin::Clasico, &ctx, &mut d.pane, &info, vec![]).0.into_iter().find(|t| t.0 == "Aceptar").unwrap().1.center();
    frame_in(Skin::Clasico, &ctx, &mut d.pane, &info, click(at, true));
    frame_in(Skin::Clasico, &ctx, &mut d.pane, &info, click(at, false));
    assert!(d.pane.mission.live.is_none());
}
