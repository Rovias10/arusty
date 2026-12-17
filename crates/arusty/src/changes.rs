//! Turnos de una sesión de Claude Code y los ficheros que cambió cada uno, leídos del transcript.
//! Sin GPU ni egui: el visor (pieza 4) solo pinta lo que sale de aquí.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Un bloque de `structuredPatch`: líneas con prefijo ` `, `-` o `+`.
#[derive(Clone, Debug, PartialEq)]
pub struct Hunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<String>,
}

/// Un cambio de fichero hecho por Edit, MultiEdit o Write.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub path: PathBuf,
    pub tool_use_id: String,
    /// `timestamp` de la línea del resultado.
    pub at_ms: u64,
    /// `structuredPatch`.
    pub hunks: Vec<Hunk>,
    /// `originalFile`.
    pub original: Option<String>,
    /// `content`, si `type == "create"`.
    pub created: Option<String>,
}

/// Un prompt del usuario y lo que cambió el agente (y sus subagentes) hasta el siguiente prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    /// Desde 1, contando también los turnos sin cambios.
    pub number: usize,
    pub at_ms: u64,
    /// Primera línea del prompt, 80 caracteres como máximo.
    pub prompt: String,
    pub edits: Vec<Edit>,
}

const PROMPT_CHARS: usize = 80;

/// `<raíz>/<cwd codificado>/<sesión>.jsonl`, igual que `agents::Loader::load`.
pub fn transcript_path(roots: &[PathBuf], session: &str) -> Option<PathBuf> {
    let file = format!("{session}.jsonl");
    roots
        .iter()
        .flat_map(|r| std::fs::read_dir(r).into_iter().flatten().flatten().map(|e| e.path()))
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
}

/// Turnos con cambios del transcript `main`, con los cambios de `<main sin .jsonl>/subagents/agent-*.jsonl`
/// en el turno cuyo intervalo `[at_ms, siguiente at_ms)` los contiene. Los anteriores al primer turno van al primero.
pub fn read_turns(main: &Path) -> Vec<Turn> {
    let mut turns: Vec<Turn> = vec![];
    let mut edits = vec![];
    each_line(main, |v| {
        if is_prompt(&v) {
            let text = prompt_text(&v);
            // Primera línea con texto; un prompt que es solo una imagen se titula «[imagen]».
            let first = text.lines().map(str::trim_start).find(|l| !l.is_empty()).unwrap_or("[imagen]");
            turns.push(Turn {
                number: turns.len() + 1,
                at_ms: at_ms(&v),
                prompt: first.chars().take(PROMPT_CHARS).collect(),
                edits: vec![],
            });
        } else if let Some(e) = edit_of(&v) {
            edits.push(e);
        }
    });
    let mut subs: Vec<PathBuf> = std::fs::read_dir(main.with_extension("").join("subagents"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            n.starts_with("agent-") && n.ends_with(".jsonl")
        })
        .collect();
    subs.sort();
    for sub in subs {
        each_line(&sub, |v| edits.extend(edit_of(&v)));
    }
    if turns.is_empty() {
        return vec![];
    }
    // Estable: a igual hora, el cambio del principal va antes que el de un subagente.
    edits.sort_by_key(|e| e.at_ms);
    for e in edits {
        let i = turns.partition_point(|t| t.at_ms <= e.at_ms).saturating_sub(1);
        turns[i].edits.push(e);
    }
    turns.retain(|t| !t.edits.is_empty());
    turns
}

/// Llama a `f` con cada línea de interés ya parseada. Las líneas rotas (la última, si se está escribiendo) se saltan.
fn each_line(path: &Path, mut f: impl FnMut(Value)) {
    let Ok(file) = std::fs::File::open(path) else { return };
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if !line.contains("structuredPatch") && !line.contains("\"type\":\"user\"") {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            f(v);
        }
    }
}

fn at_ms(line: &Value) -> u64 {
    let ts = line["timestamp"].as_str().unwrap_or("");
    chrono::DateTime::parse_from_rfc3339(ts).map_or(0, |d| d.timestamp_millis().max(0) as u64)
}

/// Texto del mensaje de usuario: la cadena, o los bloques `text` unidos. `None` si hay un `tool_result`.
fn message_text(line: &Value) -> Option<String> {
    match &line["message"]["content"] {
        Value::String(s) => Some(s.clone()),
        Value::Array(blocks) => {
            let mut out = vec![];
            for b in blocks {
                match b["type"].as_str() {
                    Some("tool_result") => return None,
                    Some("text") => out.extend(b["text"].as_str()),
                    _ => {}
                }
            }
            Some(out.join("\n"))
        }
        _ => None,
    }
}

fn prompt_text(line: &Value) -> String {
    message_text(line).unwrap_or_default()
}

/// Un prompt de verdad: lo escribió la persona, no es un resultado de herramienta ni un aviso del sistema.
fn is_prompt(line: &Value) -> bool {
    if line["type"] != "user" || line["isMeta"] == true || line["isCompactSummary"] == true {
        return false;
    }
    let Some(text) = message_text(line) else { return false };
    let t = text.trim_start();
    if t.is_empty() {
        // Sin texto, solo cuenta si pegó una imagen.
        return line["message"]["content"].as_array().is_some_and(|bs| bs.iter().any(|b| b["type"] == "image"));
    }
    !["<task-notification>", "<command-", "<local-command-", "[Request interrupted"].iter().any(|p| t.starts_with(p))
}

/// Un cambio de fichero sale de una línea con `toolUseResult.filePath` y `toolUseResult.structuredPatch`.
fn edit_of(line: &Value) -> Option<Edit> {
    let r = &line["toolUseResult"];
    let path = r["filePath"].as_str()?;
    let patch = r["structuredPatch"].as_array()?;
    let tool_use_id = line["message"]["content"]
        .as_array()
        .and_then(|bs| bs.iter().find(|b| b["type"] == "tool_result"))
        .and_then(|b| b["tool_use_id"].as_str())
        .unwrap_or("");
    let n = |h: &Value, k: &str| h[k].as_u64().unwrap_or(0) as u32;
    let hunks = patch
        .iter()
        .map(|h| Hunk {
            old_start: n(h, "oldStart"),
            old_lines: n(h, "oldLines"),
            new_start: n(h, "newStart"),
            new_lines: n(h, "newLines"),
            lines: h["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect(),
        })
        .collect();
    Some(Edit {
        path: PathBuf::from(path),
        tool_use_id: tool_use_id.to_string(),
        at_ms: at_ms(line),
        hunks,
        original: r["originalFile"].as_str().map(String::from),
        created: if r["type"] == "create" { r["content"].as_str().map(String::from) } else { None },
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineKind {
    Ctx,
    Add,
    Del,
    /// Salto entre dos trozos: el visor pinta «⋯».
    Gap,
}

/// Una línea de diff, sin su salto de línea. `old` y `new` cuentan desde 1.
#[derive(Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FileDiff {
    /// Del contenido de antes del primer cambio del turno al de después del último.
    Whole { path: PathBuf, added: usize, removed: usize, lines: Vec<DiffLine> },
    /// Sin contenido de antes, o con un parche que no encaja: los trozos de cada cambio, en orden.
    Separate { path: PathBuf, added: usize, removed: usize, edits: Vec<Vec<DiffLine>> },
}

impl FileDiff {
    pub fn path(&self) -> &Path {
        match self {
            FileDiff::Whole { path, .. } | FileDiff::Separate { path, .. } => path,
        }
    }

    /// Líneas añadidas y quitadas.
    pub fn counts(&self) -> (usize, usize) {
        match self {
            FileDiff::Whole { added, removed, .. } | FileDiff::Separate { added, removed, .. } => (*added, *removed),
        }
    }
}

/// Líneas de contexto alrededor de cada grupo de cambios en un `FileDiff::Whole`.
const CONTEXT: usize = 3;

/// Tiempo máximo para calcular un `FileDiff::Whole`.
const DIFF_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

fn strip_eol(line: &str) -> &str {
    let l = line.strip_suffix('\n').unwrap_or(line);
    l.strip_suffix('\r').unwrap_or(l)
}

/// Claude Code escribe cada tabulador como dos espacios en las líneas de `structuredPatch`.
fn same(base: &str, patch: &str) -> bool {
    base == patch || (base.contains('\t') && base.replace('\t', "  ") == patch)
}

/// Aplica en orden los trozos de un `structuredPatch` a `base`. `None` si una línea ` ` o `-` no coincide.
/// Las líneas nuevas usan el salto de `base` (`\r\n` o `\n`) y llevan dos espacios donde el fichero tenía
/// un tabulador, porque así llegan en el parche; `\ No newline at end of file` quita el
/// salto de la línea nueva o de contexto que lo precede.
pub fn apply(base: &str, hunks: &[Hunk]) -> Option<String> {
    let lines: Vec<&str> = base.split_inclusive('\n').collect();
    let eol = if base.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(base.len());
    let mut next = 0; // primera línea de `base` sin copiar
    for h in hunks {
        // Índice desde 0 de la primera línea del trozo en `base`. Al insertar en un fichero vacío,
        // jsdiff escribe `old_start: 1` y git `0`: los dos dan 0.
        let at = h.old_start.saturating_sub(1) as usize;
        if at < next || at > lines.len() {
            return None;
        }
        lines[next..at].iter().for_each(|l| out.push_str(l));
        next = at;
        let mut prev = ' ';
        for l in &h.lines {
            let (kind, text) = l.split_at(l.chars().next().map_or(0, char::len_utf8));
            match kind {
                " " | "-" => {
                    let old = lines.get(next)?;
                    if !same(strip_eol(old), strip_eol(text)) {
                        return None;
                    }
                    if kind == " " {
                        out.push_str(old);
                    }
                    next += 1;
                }
                "+" => {
                    out.push_str(strip_eol(text));
                    out.push_str(eol);
                }
                "\\" if prev != '-' => out.truncate(strip_eol(&out).len()),
                _ => {}
            }
            prev = kind.chars().next().unwrap_or(' ');
        }
    }
    lines[next..].iter().for_each(|l| out.push_str(l));
    Some(out)
}

/// Contenido del fichero de `edit` justo antes del cambio, en cascada: `originalFile`; vacío si `edit` lo
/// crea; la copia del hook `<session_dir>/<tool_use_id>`; y la copia `<path_key>-<ms>` con el mayor
/// `ms <= edit.at_ms`, para agentes que no mandan `tool_use_id`.
pub fn before_of(edit: &Edit, session_dir: &Path) -> Option<String> {
    if let Some(o) = &edit.original {
        return Some(o.clone());
    }
    if edit.created.is_some() {
        return Some(String::new());
    }
    let id = crate::live::sanitize(&edit.tool_use_id);
    if let Some(s) = (!id.is_empty()).then(|| std::fs::read_to_string(session_dir.join(&id)).ok()).flatten() {
        return Some(s);
    }
    let prefix = format!("{}-", crate::live::path_key(&edit.path.to_string_lossy()));
    let best = std::fs::read_dir(session_dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_prefix(&prefix)?.parse::<u64>().ok())
        .filter(|ms| *ms <= edit.at_ms)
        .max()?;
    std::fs::read_to_string(session_dir.join(format!("{prefix}{best}"))).ok()
}

/// Un diff por fichero del turno, en el orden en que aparece cada fichero. `before` da el contenido
/// de antes de un cambio (en el visor, `before_of`).
pub fn file_diffs(turn: &Turn, before: impl Fn(&Edit) -> Option<String>) -> Vec<FileDiff> {
    let mut groups: Vec<(&Path, Vec<&Edit>)> = vec![];
    for e in &turn.edits {
        match groups.iter_mut().find(|(p, _)| *p == e.path) {
            Some((_, g)) => g.push(e),
            None => groups.push((&e.path, vec![e])),
        }
    }
    groups.into_iter().map(|(path, edits)| file_diff(path, &edits, before(edits[0]))).collect()
}

fn file_diff(path: &Path, edits: &[&Edit], before: Option<String>) -> FileDiff {
    let after = before.as_ref().and_then(|b| {
        edits.iter().try_fold(b.clone(), |content, e| match &e.created {
            Some(c) => Some(c.clone()),
            None => apply(&content, &e.hunks),
        })
    });
    let (Some(before), Some(after)) = (before, after) else {
        let edits: Vec<Vec<DiffLine>> = edits.iter().map(|e| edit_lines(e)).collect();
        let (added, removed) = count(edits.iter().flatten());
        return FileDiff::Separate { path: path.to_path_buf(), added, removed, edits };
    };
    // Con el tiempo agotado, `similar` da un diff válido pero más largo de lo necesario.
    let diff = similar::TextDiff::configure().timeout(DIFF_TIMEOUT).diff_lines(&before, &after);
    let mut lines = vec![];
    for (i, group) in diff.grouped_ops(CONTEXT).iter().enumerate() {
        if i > 0 {
            lines.push(gap());
        }
        for c in group.iter().flat_map(|op| diff.iter_changes(op)) {
            let n = |i: Option<usize>| i.map(|i| i as u32 + 1);
            let kind = match c.tag() {
                similar::ChangeTag::Equal => LineKind::Ctx,
                similar::ChangeTag::Insert => LineKind::Add,
                similar::ChangeTag::Delete => LineKind::Del,
            };
            lines.push(DiffLine { kind, old: n(c.old_index()), new: n(c.new_index()), text: strip_eol(c.value()).to_string() });
        }
    }
    let (added, removed) = count(&lines);
    FileDiff::Whole { path: path.to_path_buf(), added, removed, lines }
}

fn gap() -> DiffLine {
    DiffLine { kind: LineKind::Gap, old: None, new: None, text: String::new() }
}

fn count<'a>(lines: impl IntoIterator<Item = &'a DiffLine>) -> (usize, usize) {
    lines.into_iter().fold((0, 0), |(a, r), l| match l.kind {
        LineKind::Add => (a + 1, r),
        LineKind::Del => (a, r + 1),
        _ => (a, r),
    })
}

/// Las líneas de los trozos de un cambio; un fichero creado sin trozos sale entero como añadido.
fn edit_lines(e: &Edit) -> Vec<DiffLine> {
    if let (true, Some(c)) = (e.hunks.is_empty(), &e.created) {
        return c.lines().zip(1..).map(|(t, n)| DiffLine { kind: LineKind::Add, old: None, new: Some(n), text: strip_eol(t).to_string() }).collect();
    }
    let mut out = vec![];
    for (i, h) in e.hunks.iter().enumerate() {
        if i > 0 {
            out.push(gap());
        }
        let (mut old, mut new) = (h.old_start, h.new_start);
        for l in &h.lines {
            let (kind, text) = l.split_at(l.chars().next().map_or(0, char::len_utf8));
            let line = |kind, o, n| DiffLine { kind, old: o, new: n, text: strip_eol(text).to_string() };
            match kind {
                " " => {
                    out.push(line(LineKind::Ctx, Some(old), Some(new)));
                    (old, new) = (old + 1, new + 1);
                }
                "-" => {
                    out.push(line(LineKind::Del, Some(old), None));
                    old += 1;
                }
                "+" => {
                    out.push(line(LineKind::Add, None, Some(new)));
                    new += 1;
                }
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prompt(ts: &str, text: &str) -> String {
        json!({"type":"user","timestamp":ts,"message":{"role":"user","content":text}}).to_string()
    }

    fn edit(ts: &str, id: &str, path: &str) -> String {
        json!({"type":"user","timestamp":ts,
            "message":{"role":"user","content":[{"tool_use_id":id,"type":"tool_result","content":"The file was edited"}]},
            "toolUseResult":{"filePath":path,"oldString":"a","newString":"b","originalFile":"a\n","userModified":false,
                "structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-a","+b"]}]}})
        .to_string()
    }

    fn create(ts: &str, id: &str, path: &str) -> String {
        json!({"type":"user","timestamp":ts,
            "message":{"role":"user","content":[{"tool_use_id":id,"type":"tool_result","content":"File created"}]},
            "toolUseResult":{"type":"create","filePath":path,"content":"# hola\n","structuredPatch":[],"originalFile":null}})
        .to_string()
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("arusty-changes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(d: &Path, lines: &[String]) -> PathBuf {
        let p = d.join("s.jsonl");
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        p
    }

    const T1: &str = "2026-12-03T10:00:00Z";
    const T2: &str = "2026-12-03T10:01:00Z";
    const T3: &str = "2026-12-03T10:02:00Z";
    const T4: &str = "2026-12-03T10:03:00Z";

    #[test]
    fn turnos_con_sus_cambios() {
        let d = dir("turnos");
        let p = write(&d, &[
            prompt(T1, "arregla x\nsegunda línea"),
            edit("2026-12-03T10:00:10Z", "toolu_1", "x.rs"),
            prompt(T3, "crea la doc"),
            create("2026-12-03T10:02:10Z", "toolu_2", "y.md"),
        ]);
        let turns = read_turns(&p);
        assert_eq!(turns.len(), 2);
        assert_eq!((turns[0].number, turns[0].prompt.as_str()), (1, "arregla x"));
        assert_eq!(turns[0].edits[0].path, PathBuf::from("x.rs"));
        assert_eq!(turns[0].edits[0].tool_use_id, "toolu_1");
        assert_eq!(turns[0].edits[0].hunks[0].lines, vec!["-a", "+b"]);
        assert_eq!(turns[0].edits[0].original.as_deref(), Some("a\n"));
        assert_eq!(turns[0].edits[0].created, None);
        assert_eq!(turns[1].number, 2);
        assert_eq!(turns[1].edits[0].created.as_deref(), Some("# hola\n"));
        assert!(turns[1].edits[0].hunks.is_empty());
    }

    #[test]
    fn no_son_turno() {
        let d = dir("no-turno");
        let tool_result = json!({"type":"user","timestamp":T2,
            "message":{"role":"user","content":[{"tool_use_id":"t","type":"tool_result","content":"ok"}]}}).to_string();
        let meta = json!({"type":"user","isMeta":true,"timestamp":T2,"message":{"role":"user","content":"meta"}}).to_string();
        let compact = json!({"type":"user","isCompactSummary":true,"timestamp":T2,"message":{"role":"user","content":"resumen"}}).to_string();
        let p = write(&d, &[
            prompt(T1, "uno"),
            edit(T1, "toolu_1", "a.rs"),
            tool_result,
            meta,
            prompt(T2, "<task-notification>fin</task-notification>"),
            prompt(T2, "[Request interrupted by user]"),
            prompt(T2, "<command-name>/clear</command-name>"),
            prompt(T2, "<local-command-stdout>Set model to opus</local-command-stdout>"),
            compact,
            prompt(T3, "dos"),
            edit(T3, "toolu_2", "b.rs"),
        ]);
        let turns = read_turns(&p);
        assert_eq!(turns.iter().map(|t| (t.number, t.prompt.as_str())).collect::<Vec<_>>(), vec![(1, "uno"), (2, "dos")]);
    }

    #[test]
    fn cambios_de_subagente_en_su_turno() {
        let d = dir("subagente");
        let p = write(&d, &[
            prompt(T1, "uno"),
            edit("2026-12-03T10:00:10Z", "toolu_1", "a.rs"),
            prompt(T3, "dos"),
        ]);
        let sub = d.join("s").join("subagents");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("agent-abc.jsonl"), edit(T4, "toolu_9", "sub.rs") + "\n").unwrap();
        std::fs::write(sub.join("agent-abc.meta.json"), "{}").unwrap();
        let turns = read_turns(&p);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].edits.len(), 1);
        assert_eq!(turns[1].number, 2);
        assert_eq!(turns[1].edits[0].path, PathBuf::from("sub.rs"));
    }

    #[test]
    fn cambio_anterior_al_primer_turno_va_al_primero() {
        let d = dir("antes");
        let p = write(&d, &[edit(T1, "toolu_1", "a.rs"), prompt(T2, "uno")]);
        assert_eq!(read_turns(&p)[0].edits.len(), 1);
    }

    #[test]
    fn linea_rota_al_final() {
        let d = dir("rota");
        let lines = [prompt(T1, "uno"), edit(T2, "toolu_1", "a.rs")];
        let sana = read_turns(&write(&d, &lines));
        let p = d.join("s.jsonl");
        std::fs::write(&p, lines.join("\n") + "\n{\"type\":\"user\",\"mess").unwrap();
        assert_eq!(read_turns(&p), sana);
        assert_eq!(sana.len(), 1);
    }

    #[test]
    fn sin_cambios_no_hay_turnos() {
        let d = dir("sin-cambios");
        let p = write(&d, &[prompt(T1, "hola"), prompt(T2, "adiós")]);
        assert_eq!(read_turns(&p), vec![]);
    }

    #[test]
    fn transcript_path_busca_en_cada_proyecto() {
        let d = dir("path");
        let proj = d.join("-home-x-repo");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("abc.jsonl"), "").unwrap();
        assert_eq!(transcript_path(std::slice::from_ref(&d), "abc"), Some(proj.join("abc.jsonl")));
        assert_eq!(transcript_path(&[d], "otra"), None);
    }

    #[test]
    fn prompt_se_recorta_a_80_caracteres() {
        let d = dir("recorte");
        let p = write(&d, &[prompt(T1, &"é".repeat(200)), edit(T2, "toolu_1", "a.rs")]);
        assert_eq!(read_turns(&p)[0].prompt.chars().count(), 80);
    }

    #[test]
    fn titulo_es_la_primera_linea_con_texto() {
        let d = dir("titulo");
        let p = write(&d, &[prompt(T1, "\n  \n  arregla x\nmás"), edit(T2, "toolu_1", "a.rs")]);
        assert_eq!(read_turns(&p)[0].prompt, "arregla x");
    }

    #[test]
    fn prompt_solo_con_imagen_es_turno() {
        let d = dir("imagen");
        let img = json!({"type":"user","timestamp":T1,"message":{"role":"user","content":[
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]}}).to_string();
        let p = write(&d, &[img, edit(T2, "toolu_1", "a.rs")]);
        let turns = read_turns(&p);
        assert_eq!((turns.len(), turns[0].prompt.as_str()), (1, "[imagen]"));
    }

    fn hunk(old_start: u32, new_start: u32, lines: &[&str]) -> Hunk {
        let count = |c: char| lines.iter().filter(|l| l.starts_with(c) || l.starts_with(' ')).count() as u32;
        Hunk { old_start, old_lines: count('-'), new_start, new_lines: count('+'), lines: lines.iter().map(|l| l.to_string()).collect() }
    }

    fn change(id: &str, path: &str, original: Option<&str>, hunks: Vec<Hunk>) -> Edit {
        Edit { path: PathBuf::from(path), tool_use_id: id.into(), at_ms: 1000, hunks, original: original.map(String::from), created: None }
    }

    fn turn(edits: Vec<Edit>) -> Turn {
        Turn { number: 1, at_ms: 0, prompt: "p".into(), edits }
    }

    const DIEZ: &str = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";

    #[test]
    fn aplica_varios_trozos() {
        // El primer trozo suma dos líneas: el segundo tiene que buscarse por `old_start` en `base`, no por `new_start`.
        let hunks = [hunk(1, 1, &[" l1", "-l2", "+dos", "+dos.1", "+dos.2", " l3"]), hunk(7, 9, &[" l7", " l8", "+nueva", " l9"])];
        assert_eq!(apply(DIEZ, &hunks).as_deref(), Some("l1\ndos\ndos.1\ndos.2\nl3\nl4\nl5\nl6\nl7\nl8\nnueva\nl9\nl10\n"));
    }

    #[test]
    fn diff_enorme_acaba_pronto() {
        // Sin `DIFF_TIMEOUT`, estos dos ficheros sin ninguna línea en común tardan ~38 s en debug.
        let before: String = (0..20_000).map(|i| format!("a{i}\n")).collect();
        let after: String = (0..20_000).map(|i| format!("b{i}\n")).collect();
        let mut e = change("toolu_1", "x.rs", Some(&before), vec![]);
        e.created = Some(after);
        let start = std::time::Instant::now();
        let diffs = file_diffs(&turn(vec![e]), |e| e.original.clone());
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
        assert!(matches!(&diffs[..], [FileDiff::Whole { added: 20_000, removed: 20_000, .. }]));
    }

    #[test]
    fn inserta_en_fichero_vacio() {
        // jsdiff escribe `oldStart: 1` y git `0`, los dos con `oldLines: 0`.
        assert_eq!(apply("", &[hunk(1, 1, &["+x", "+y"])]).as_deref(), Some("x\ny\n"));
        assert_eq!(apply("", &[hunk(0, 1, &["+x"])]).as_deref(), Some("x\n"));
    }

    #[test]
    fn parche_que_no_encaja() {
        assert_eq!(apply(DIEZ, &[hunk(1, 1, &[" l1", "-otra", "+dos"])]), None);
    }

    #[test]
    fn conserva_final_de_fichero() {
        assert_eq!(apply("a\r\nb", &[hunk(1, 1, &["-a", "+z", " b", "\\ No newline at end of file"])]).as_deref(), Some("z\r\nb"));
        // Así marca Claude Code que la última línea antigua no tenía salto y la nueva sí.
        assert_eq!(apply("a\n}", &[hunk(1, 1, &[" a", "-}", "\\ No newline at end of file", "+}"])]).as_deref(), Some("a\n}\n"));
    }

    #[test]
    fn tabulador_como_dos_espacios() {
        assert_eq!(apply("\tx\n\ty\n", &[hunk(1, 1, &["   x", "-  y", "+  z"])]).as_deref(), Some("\tx\n  z\n"));
    }

    #[test]
    fn dos_cambios_un_diff() {
        let t = turn(vec![
            change("toolu_1", "x.rs", Some(DIEZ), vec![hunk(1, 1, &[" l1", "-l2", "+dos", " l3"])]),
            change("toolu_2", "x.rs", None, vec![hunk(8, 8, &[" l8", "-l9", "+nueve", "+más", " l10"])]),
        ]);
        let diffs = file_diffs(&t, |e| e.original.clone());
        assert_eq!(diffs.len(), 1);
        let FileDiff::Whole { path, added, removed, lines } = &diffs[0] else { panic!("{diffs:?}") };
        assert_eq!((path, *added, *removed), (&PathBuf::from("x.rs"), 3, 2));
        let dos = lines.iter().find(|l| l.text == "dos").unwrap();
        assert_eq!((dos.kind, dos.old, dos.new), (LineKind::Add, None, Some(2)));
        let nueve = lines.iter().find(|l| l.text == "l9").unwrap();
        assert_eq!((nueve.kind, nueve.old, nueve.new), (LineKind::Del, Some(9), None));
    }

    #[test]
    fn sin_original_usa_copia() {
        let d = dir("copia");
        std::fs::write(d.join("toolu_1"), DIEZ).unwrap();
        let t = turn(vec![change("toolu_1", "x.rs", None, vec![hunk(1, 1, &[" l1", "-l2", "+dos", " l3"])])]);
        let diffs = file_diffs(&t, |e| before_of(e, &d));
        assert!(matches!(&diffs[..], [FileDiff::Whole { added: 1, removed: 1, .. }]), "{diffs:?}");
    }

    #[test]
    fn copia_por_ruta_y_hora() {
        let d = dir("copia-hora");
        let key = crate::live::path_key("x.rs");
        std::fs::write(d.join(format!("{key}-500")), "vieja").unwrap();
        std::fs::write(d.join(format!("{key}-900")), "buena").unwrap();
        std::fs::write(d.join(format!("{key}-1500")), "futura").unwrap();
        let e = change("", "x.rs", None, vec![]);
        assert_eq!(before_of(&e, &d).as_deref(), Some("buena"));
    }

    #[test]
    fn sin_nada_por_separado() {
        let d = dir("separado");
        let t = turn(vec![
            change("toolu_1", "x.rs", None, vec![hunk(1, 1, &[" l1", "-l2", "+dos", " l3"])]),
            change("toolu_2", "x.rs", None, vec![hunk(8, 8, &[" l8", "-l9", "+nueve", " l10"])]),
        ]);
        let diffs = file_diffs(&t, |e| before_of(e, &d));
        let [FileDiff::Separate { added: 2, removed: 2, edits, .. }] = &diffs[..] else { panic!("{diffs:?}") };
        assert_eq!(edits.len(), 2);
        let kinds: Vec<_> = edits[1].iter().map(|l| (l.kind, l.old, l.new)).collect();
        assert_eq!(kinds, vec![
            (LineKind::Ctx, Some(8), Some(8)),
            (LineKind::Del, Some(9), None),
            (LineKind::Add, None, Some(9)),
            (LineKind::Ctx, Some(10), Some(10)),
        ]);
    }

    #[test]
    fn si_no_encaja_por_separado() {
        let t = turn(vec![
            change("toolu_1", "x.rs", Some(DIEZ), vec![hunk(1, 1, &[" l1", "-l2", "+dos", " l3"])]),
            change("toolu_2", "x.rs", None, vec![hunk(1, 1, &[" l1", "-l2", "+otra", " l3"])]),
        ]);
        let diffs = file_diffs(&t, |e| e.original.clone());
        assert!(matches!(&diffs[..], [FileDiff::Separate { edits, .. }] if edits.len() == 2), "{diffs:?}");
    }

    #[test]
    fn fichero_nuevo() {
        let mut e = change("toolu_1", "y.md", None, vec![]);
        e.created = Some("# hola\n\nfin\n".into());
        let t = turn(vec![change("toolu_0", "x.rs", Some("a\n"), vec![hunk(1, 1, &["-a", "+b"])]), e]);
        let diffs = file_diffs(&t, |e| before_of(e, Path::new("/nada")));
        assert_eq!(diffs.len(), 2);
        let FileDiff::Whole { path, added: 3, removed: 0, lines } = &diffs[1] else { panic!("{diffs:?}") };
        assert_eq!(path, &PathBuf::from("y.md"));
        assert!(lines.iter().all(|l| l.kind == LineKind::Add));
        assert_eq!(lines.iter().map(|l| l.new).collect::<Vec<_>>(), vec![Some(1), Some(2), Some(3)]);
    }
}
