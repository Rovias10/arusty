//! Turnos de una sesión de Claude Code y los ficheros que cambió cada uno, leídos del transcript.
//! Sin GPU ni egui: el visor (pieza 4) solo pinta lo que sale de aquí.
// Aún nada fuera de los tests usa este módulo; la tarea 7 lo conecta al visor.
#![allow(dead_code)]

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
        let d = std::env::temp_dir().join(format!("oxido-changes-{name}-{}", std::process::id()));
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
}
