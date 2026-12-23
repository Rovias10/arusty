//! Turnos de una sesión de Claude Code y los ficheros que cambió cada uno, leídos del transcript.
//! Sin GPU ni egui: el visor (pieza 4) solo pinta lo que sale de aquí.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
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

/// Un cambio de fichero hecho por `Edit`, `MultiEdit`, `Write` o una orden de Bash.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    pub path: PathBuf,
    pub tool_use_id: String,
    /// `timestamp` de la línea del resultado.
    pub at_ms: u64,
    /// `structuredPatch` o, si es de Bash, los trozos de `bashEditDiff.files`.
    pub hunks: Vec<Hunk>,
    /// `originalFile`. Vacío en un fichero que creó Bash.
    pub original: Option<String>,
    /// `content`, si `type == "create"`.
    pub created: Option<String>,
    /// Lo hizo una orden de Bash (`bashEditDiff`).
    pub bash: bool,
    /// Textos cambiados (de, a, en todas partes), sacados del `input` de `Edit` y `MultiEdit`: el transcript de un
    /// subagente no guarda `structuredPatch`.
    pub replaced: Vec<(String, String, bool)>,
    /// Se sabe que el fichero cambió, pero el transcript no dice cómo: Bash (`changedFiles` sin su diff) o un `Write` de
    /// un subagente sobre un fichero que ya existía y sin copia.
    pub unsaved: bool,
}

/// Un prompt del usuario y lo que cambió el agente (y sus subagentes) hasta el siguiente prompt.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Turn {
    /// Desde 1, contando también los turnos sin cambios.
    pub number: usize,
    pub at_ms: u64,
    /// Primera línea del prompt, 80 caracteres como máximo.
    pub prompt: String,
    pub edits: Vec<Edit>,
    /// Qué se ejecutó después del último cambio.
    pub receipt: crate::receipt::Receipt,
    /// Lo que cambió en el turno y no sale en `edits`.
    pub lost: Lost,
    /// Los ficheros que cambió una orden de Bash, para no recorrer `edits` en cada frame.
    pub bash: HashSet<PathBuf>,
}

/// Cambios que el transcript no cuenta.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lost {
    /// Un subagente ejecutó con Bash algo que puede cambiar ficheros: su transcript no guarda qué cambió.
    pub subagents: bool,
    /// Claude Code no pudo sacar el diff de una orden de Bash (`unavailable`).
    pub orders: bool,
    /// Ficheros que cambió una orden y que Claude Code solo contó (`moreFiles`; nombra 200 como mucho).
    pub files: usize,
}

impl Lost {
    fn of_bash(d: &Value) -> Lost {
        let named = |k: &str| d[k].as_array().into_iter().flatten();
        let diffs: HashSet<&str> = named("files").filter_map(|f| f["filePath"].as_str()).collect();
        let without = named("changedFiles").filter_map(Value::as_str).filter(|p| !diffs.contains(p)).count();
        let files = (d["moreFiles"].as_u64().unwrap_or(0) as usize).saturating_sub(without);
        Lost { subagents: false, orders: d["unavailable"] == true && files == 0, files }
    }

    fn add(&mut self, o: Lost) {
        *self = Lost { subagents: self.subagents || o.subagents, orders: self.orders || o.orders, files: self.files + o.files };
    }

    /// El aviso que va bajo la lista de ficheros; `None` si no falta nada.
    pub fn notice(&self) -> Option<String> {
        let who = match (self.subagents, self.orders) {
            (true, true) => Some("Puede faltar lo que cambiaron los subagentes con Bash y lo que cambió una orden"),
            (true, false) => Some("Puede faltar lo que cambiaron los subagentes con Bash"),
            (false, true) => Some("Puede faltar lo que cambió una orden de Bash"),
            (false, false) => None,
        };
        let files = match self.files {
            0 => None,
            1 => Some("1 fichero más sin nombre: la orden cambió demasiados".to_string()),
            n => Some(format!("{n} ficheros más sin nombre: la orden cambió demasiados")),
        };
        let all: Vec<String> = who.map(String::from).into_iter().chain(files).collect();
        (!all.is_empty()).then(|| all.join(" · "))
    }
}

impl Turn {
    /// Alguno de los cambios de `path` en este turno lo hizo una orden de Bash.
    pub fn by_bash(&self, path: &Path) -> bool {
        self.bash.contains(path)
    }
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
    let mut tools = Tools::default();
    each_line(main, |v| {
        if is_prompt(&v) {
            let text = prompt_text(&v);
            // Primera línea con texto; un prompt que es solo una imagen se titula «[imagen]».
            let first = text.lines().map(str::trim_start).find(|l| !l.is_empty()).unwrap_or("[imagen]");
            turns.push(Turn {
                number: turns.len() + 1,
                at_ms: at_ms(&v),
                prompt: first.chars().take(PROMPT_CHARS).collect(),
                ..Turn::default()
            });
        } else {
            tools.feed(&v);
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
        (tools.last, tools.sub) = (0, true);
        each_line(&sub, |v| tools.feed(&v));
    }
    if turns.is_empty() {
        return vec![];
    }
    let Tools { mut edits, runs, lost, .. } = tools;
    // Estable: a igual hora, el cambio del principal va antes que el de un subagente.
    edits.sort_by_key(|e| e.at_ms);
    let turn_at = |turns: &[Turn], at: u64| turns.partition_point(|t| t.at_ms <= at).saturating_sub(1);
    for e in edits {
        let t = turn_at(&turns, e.at_ms);
        if e.bash {
            turns[t].bash.insert(e.path.clone());
        }
        turns[t].edits.push(e);
    }
    for (at, l) in lost {
        let t = turn_at(&turns, at);
        turns[t].lost.add(l);
    }
    turns.retain(|t| !t.edits.is_empty() || t.lost != Lost::default());
    crate::receipt::fill(&mut turns, runs);
    turns
}

/// Cambios y órdenes de Bash de los transcripts de una sesión, en el orden en que se leen.
#[derive(Default)]
struct Tools {
    edits: Vec<Edit>,
    runs: Vec<crate::receipt::Run>,
    /// Herramientas sin resultado todavía: id → (hora, bloque `tool_use`).
    open: HashMap<String, (u64, Value)>,
    /// Hora del último resultado de este transcript. Claude Code ejecuta una tras otra las herramientas de un mismo
    /// mensaje: la segunda empieza cuando acaba la primera, no a la hora del mensaje.
    last: u64,
    /// Se está leyendo el transcript de un subagente.
    sub: bool,
    /// Lo que falta y a qué hora.
    lost: Vec<(u64, Lost)>,
}

impl Tools {
    fn feed(&mut self, line: &Value) {
        let at = at_ms(line);
        let text = line["content"].as_str().or_else(|| line["message"]["content"].as_str());
        if let Some(t) = text.filter(|t| t.contains("<task-notification>")) {
            crate::receipt::finished(&mut self.runs, t, at);
        }
        let blocks = line["message"]["content"].as_array().into_iter().flatten();
        if line["type"] == "assistant" {
            for b in blocks.filter(|b| b["type"] == "tool_use") {
                if matches!(b["name"].as_str(), Some("Bash" | "PowerShell" | "Edit" | "MultiEdit" | "Write")) {
                    self.open.insert(b["id"].as_str().unwrap_or("").to_string(), (at, b.clone()));
                }
            }
        } else if line["type"] == "user" {
            // `toolUseResult` es del primer resultado de la línea.
            let mut saved = &line["toolUseResult"];
            for b in blocks.filter(|b| b["type"] == "tool_result") {
                let id = b["tool_use_id"].as_str().unwrap_or("");
                let result = std::mem::take(&mut saved);
                let (asked, tool) = self.open.remove(id).unwrap_or_default();
                if let Some(cmd) = tool["input"]["command"].as_str() {
                    self.runs.extend(crate::receipt::runs(id, cmd, asked.max(self.last), at, b, result));
                    let mut lost = Lost::of_bash(&result["bashEditDiff"]);
                    lost.subagents = self.sub && result.is_null() && crate::receipt::ran(b) && crate::receipt::may_write(cmd);
                    if lost != Lost::default() {
                        self.lost.push((at, lost));
                    }
                }
                let edits = edits_of(result);
                let edits = if edits.is_empty() && b["is_error"] != true { edit_of_input(&tool, b).into_iter().collect() } else { edits };
                self.edits.extend(edits.into_iter().map(|e| Edit { tool_use_id: id.to_string(), at_ms: at, ..e }));
                self.last = at;
            }
        }
    }
}

/// Trozos de texto que hacen que `each_line` lea una línea: mensajes de usuario (prompts y resultados), las herramientas
/// que cambian ficheros o ejecutan órdenes, y el aviso del fin de una orden en segundo plano.
const WANTED: [&str; 7] = [
    "\"type\":\"user\"",
    "\"name\":\"Bash\"",
    "\"name\":\"PowerShell\"",
    "\"name\":\"Edit\"",
    "\"name\":\"MultiEdit\"",
    "\"name\":\"Write\"",
    "\"type\":\"queue-operation\"",
];

/// Llama a `f` con cada línea de interés ya parseada. Las líneas rotas (la última, si se está escribiendo) se saltan.
fn each_line(path: &Path, mut f: impl FnMut(Value)) {
    let Ok(file) = std::fs::File::open(path) else { return };
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if !WANTED.iter().any(|w| line.contains(w)) {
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

/// Los trozos de un `structuredPatch` o de `bashEditDiff.files[].hunks`: tienen la misma forma.
fn hunks_of(patch: &Value) -> Vec<Hunk> {
    let n = |h: &Value, k: &str| h[k].as_u64().unwrap_or(0) as u32;
    patch
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| Hunk {
            old_start: n(h, "oldStart"),
            old_lines: n(h, "oldLines"),
            new_start: n(h, "newStart"),
            new_lines: n(h, "newLines"),
            lines: h["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect(),
        })
        .collect()
}

/// Los cambios que cuenta un `toolUseResult`, sin su `tool_use_id` ni su hora: uno de `Edit`, `MultiEdit` y `Write`
/// (`filePath` y `structuredPatch`), o los de una orden de Bash (`bash_edits`).
fn edits_of(r: &Value) -> Vec<Edit> {
    let (Some(path), true) = (r["filePath"].as_str(), r["structuredPatch"].is_array()) else { return bash_edits(&r["bashEditDiff"]) };
    vec![Edit {
        path: PathBuf::from(path),
        hunks: hunks_of(&r["structuredPatch"]),
        original: r["originalFile"].as_str().map(String::from),
        created: if r["type"] == "create" { r["content"].as_str().map(String::from) } else { None },
        ..Edit::default()
    }]
}

/// Los ficheros que cambió una orden de Bash, según `bashEditDiff`: los de `files` traen su diff (5 como mucho) y el
/// resto de `changedFiles` (200 como mucho) solo su nombre.
pub fn bash_edits(d: &Value) -> Vec<Edit> {
    let mut out: Vec<Edit> = vec![];
    for f in d["files"].as_array().into_iter().flatten() {
        let Some(path) = f["filePath"].as_str() else { continue };
        let hunks = hunks_of(&f["hunks"]);
        // Sin trozos, el fichero estaba vacío antes y después (creado o borrado).
        let empty = f["created"] == true || hunks.is_empty();
        out.push(Edit { path: PathBuf::from(path), hunks, original: empty.then(String::new), bash: true, ..Edit::default() });
    }
    for path in d["changedFiles"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !out.iter().any(|e| e.path == Path::new(path)) {
            out.push(Edit { path: PathBuf::from(path), bash: true, unsaved: true, ..Edit::default() });
        }
    }
    out
}

/// El cambio de un `tool_use` de `Edit`, `MultiEdit` o `Write` cuyo resultado `result` llegó sin `toolUseResult`, como en
/// los transcripts de los subagentes.
fn edit_of_input(tool: &Value, result: &Value) -> Option<Edit> {
    let input = &tool["input"];
    let path = PathBuf::from(input["file_path"].as_str()?);
    let swap = |v: &Value| Some((v["old_string"].as_str()?.to_string(), v["new_string"].as_str()?.to_string(), v["replace_all"] == true));
    match tool["name"].as_str()? {
        "Edit" => Some(Edit { path, replaced: vec![swap(input)?], ..Edit::default() }),
        "MultiEdit" => Some(Edit { path, replaced: input["edits"].as_array()?.iter().filter_map(swap).collect(), ..Edit::default() }),
        "Write" => {
            let new = crate::conversation::result_text(&result["content"]).contains("created successfully");
            Some(Edit { path, created: Some(input["content"].as_str()?.to_string()), original: new.then(String::new), unsaved: !new, ..Edit::default() })
        }
        _ => None,
    }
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
    /// El transcript no guardó ningún diff de este fichero. `lines` es lo que cambia desde el último commit (`fill_unsaved`), que puede
    /// llevar cambios de otros turnos; vacío si no hay.
    Unsaved { path: PathBuf, lines: Vec<DiffLine> },
}

impl FileDiff {
    pub fn path(&self) -> &Path {
        match self {
            FileDiff::Whole { path, .. } | FileDiff::Separate { path, .. } | FileDiff::Unsaved { path, .. } => path,
        }
    }

    /// Líneas añadidas y quitadas. `None`: no se saben (`Unsaved`).
    pub fn counts(&self) -> Option<(usize, usize)> {
        match self {
            FileDiff::Whole { added, removed, .. } | FileDiff::Separate { added, removed, .. } => Some((*added, *removed)),
            FileDiff::Unsaved { .. } => None,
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

/// El contenido tras aplicar `e` a `content`. `None` si no encaja o no se sabe qué cambió.
fn after(content: &str, e: &Edit) -> Option<String> {
    if let Some(c) = &e.created {
        return Some(c.clone());
    }
    if e.unsaved {
        return None;
    }
    if e.replaced.is_empty() {
        return apply(content, &e.hunks);
    }
    e.replaced.iter().try_fold(content.to_string(), |c, (old, new, all)| {
        let n = if *all { usize::MAX } else { 1 };
        c.contains(old.as_str()).then(|| c.replacen(old.as_str(), new, n))
    })
}

/// El contenido de antes de `e`, sacado de `content`, el de después: aplica sus trozos al revés. `None` si no encaja.
fn undo(content: &str, e: &Edit) -> Option<String> {
    if e.hunks.is_empty() {
        return None;
    }
    let back: Vec<Hunk> = e
        .hunks
        .iter()
        .map(|h| {
            let turn = |l: &String| match l.as_bytes().first() {
                Some(b'+') => format!("-{}", &l[1..]),
                Some(b'-') => format!("+{}", &l[1..]),
                _ => l.clone(),
            };
            Hunk { old_start: h.new_start, old_lines: h.new_lines, new_start: h.old_start, new_lines: h.old_lines, lines: h.lines.iter().map(turn).collect() }
        })
        .collect();
    apply(content, &back)
}

/// Contenido del fichero de `edit` justo antes del cambio, en cascada: `originalFile`; vacío si `edit` lo
/// crea; la copia del hook `<session_dir>/<tool_use_id>`; y la copia `<path_key>-<ms>` con el mayor
/// `ms <= edit.at_ms`, para agentes que no mandan `tool_use_id`. El hook no copia nada antes de una orden de Bash.
pub fn before_of(edit: &Edit, session_dir: &Path) -> Option<String> {
    if let Some(o) = &edit.original {
        return Some(o.clone());
    }
    if edit.bash {
        return None;
    }
    if edit.created.is_some() && !edit.unsaved {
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
    groups
        .into_iter()
        .map(|(path, edits)| {
            // Sin copia de antes del primer cambio, sale del primero que la trae, deshaciendo los que van delante.
            let start = before(edits[0]).or_else(|| {
                let k = edits.iter().position(|e| e.original.is_some())?;
                edits[..k].iter().rev().try_fold(edits[k].original.clone()?, |c, e| undo(&c, e))
            });
            file_diff(path, &edits, start)
        })
        .collect()
}

fn file_diff(path: &Path, edits: &[&Edit], before: Option<String>) -> FileDiff {
    if before.is_none() && edits.iter().all(|e| e.unsaved) {
        return FileDiff::Unsaved { path: path.to_path_buf(), lines: vec![] };
    }
    if let (None, [e]) = (&before, edits)
        && e.bash
    {
        // Un solo cambio de Bash: sus trozos ya son el diff entero del turno, con tres líneas de contexto.
        let lines = edit_lines(e);
        let (added, removed) = count(&lines);
        return FileDiff::Whole { path: path.to_path_buf(), added, removed, lines };
    }
    let after = before.as_ref().and_then(|b| edits.iter().try_fold(b.clone(), |content, e| after(&content, e)));
    let (Some(before), Some(after)) = (before, after) else {
        let edits: Vec<Vec<DiffLine>> = edits.iter().map(|e| edit_lines(e)).collect();
        let (added, removed) = count(edits.iter().flatten());
        return FileDiff::Separate { path: path.to_path_buf(), added, removed, edits };
    };
    let lines = diff_text(&before, &after);
    let (added, removed) = count(&lines);
    FileDiff::Whole { path: path.to_path_buf(), added, removed, lines }
}

/// Lo que cambia de `before` a `after`, con `CONTEXT` líneas alrededor de cada grupo.
fn diff_text(before: &str, after: &str) -> Vec<DiffLine> {
    // Con el tiempo agotado, `similar` da un diff válido pero más largo de lo necesario.
    let diff = similar::TextDiff::configure().timeout(DIFF_TIMEOUT).diff_lines(before, after);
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
    lines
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

/// Lo que se lee en un cambio del que el transcript no guardó el diff, entre otros que sí lo tienen.
const NOT_SAVED: &str = "Otro cambio, del que Claude Code no guardó el diff";

/// Las líneas de los trozos de un cambio; un fichero creado sin trozos sale entero como añadido.
fn edit_lines(e: &Edit) -> Vec<DiffLine> {
    if e.unsaved {
        return vec![DiffLine { kind: LineKind::Ctx, old: None, new: None, text: NOT_SAVED.into() }];
    }
    if !e.replaced.is_empty() {
        // Sin el fichero de antes no se sabe en qué línea va cada texto: sale sin números.
        let mut out = vec![];
        for (i, (old, new, _)) in e.replaced.iter().enumerate() {
            if i > 0 {
                out.push(gap());
            }
            for c in similar::TextDiff::from_lines(old, new).iter_all_changes() {
                let kind = match c.tag() {
                    similar::ChangeTag::Equal => LineKind::Ctx,
                    similar::ChangeTag::Insert => LineKind::Add,
                    similar::ChangeTag::Delete => LineKind::Del,
                };
                out.push(DiffLine { kind, old: None, new: None, text: strip_eol(c.value()).to_string() });
            }
        }
        return out;
    }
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

/// De un fichero sin diff guardado se enseñan como mucho estas líneas, y solo si ocupa menos de `GIT_BYTES`. Entre todos se
/// leen `GIT_TOTAL` bytes: una orden puede cambiar cientos de ficheros.
const GIT_LINES: usize = 2000;
const GIT_BYTES: usize = 512 << 10;
const GIT_TOTAL: usize = 16 << 20;

/// Pone en cada `Unsaved` lo que cambia su fichero desde el último commit. No llama a `git diff`: ese pasa el fichero del
/// disco por los filtros de la configuración del repo (`filter.*.clean`), que son programas y pueden venir de otro.
/// `tasks::git_blobs` da el contenido del commit tal cual y el diff se calcula aquí. E/S: va en un hilo.
pub fn fill_unsaved<'a>(diffs: impl Iterator<Item = &'a mut FileDiff>) {
    let mut repos: HashMap<PathBuf, Vec<(&Path, &mut Vec<DiffLine>)>> = HashMap::new();
    for d in diffs {
        let FileDiff::Unsaved { path, lines } = d else { continue };
        if !crate::plataforma::may_check_on_disk(path) {
            continue;
        }
        if let Some(root) = path.ancestors().skip(1).find(|p| p.join(".git").exists()).map(Path::to_path_buf) {
            repos.entry(root).or_default().push((path, lines));
        }
    }
    let mut left = GIT_TOTAL;
    for (root, files) in repos {
        let names: Vec<String> = files.iter().map(|(p, _)| p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/")).collect();
        for ((path, lines), old) in files.into_iter().zip(crate::tasks::git_blobs(&root, &names, GIT_BYTES)) {
            let Some(old) = old else { continue };
            // Un fichero que ya no está se quitó entero. Un enlace no se sigue: su destino no es lo que guarda el commit, y puede
            // ser `/dev/zero`.
            let size = match std::fs::symlink_metadata(path) {
                Ok(m) if m.is_file() => m.len() as usize,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                _ => continue,
            };
            if size > GIT_BYTES || size + old.len() > left {
                continue;
            }
            left -= size + old.len();
            let mut new = vec![];
            // Con tope: el fichero puede crecer mientras se lee.
            match std::fs::File::open(path).and_then(|f| f.take(GIT_BYTES as u64).read_to_end(&mut new)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => continue,
                _ => {}
            }
            if crate::viewer::is_binary(&new) || crate::viewer::is_binary(&old) {
                continue;
            }
            *lines = diff_text(&String::from_utf8_lossy(&old), &String::from_utf8_lossy(&new));
            if lines.len() > GIT_LINES {
                lines.truncate(GIT_LINES);
                lines.push(gap());
            }
        }
    }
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
        Edit { path: PathBuf::from(path), tool_use_id: id.into(), at_ms: 1000, hunks, original: original.map(String::from), ..Edit::default() }
    }

    fn turn(edits: Vec<Edit>) -> Turn {
        Turn { number: 1, at_ms: 0, prompt: "p".into(), edits, ..Turn::default() }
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

    fn bash(ts: &str, id: &str, diff: Value) -> String {
        json!({"type":"user","timestamp":ts,
            "message":{"role":"user","content":[{"tool_use_id":id,"type":"tool_result","content":"","is_error":false}]},
            "toolUseResult":{"stdout":"","stderr":"","interrupted":false,"bashEditDiff":diff}})
        .to_string()
    }

    fn patch(old: &str, new: &str) -> Value {
        json!([{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":[format!("-{old}"),format!("+{new}")]}])
    }

    #[test]
    fn cambios_de_una_orden_de_bash() {
        let d = dir("bash");
        let p = write(&d, &[
            prompt(T1, "uno"),
            bash(T2, "toolu_1", json!({"files":[{"filePath":"/r/a.rs","hunks":patch("a", "b")},{"filePath":"/r/n.rs","hunks":[{"oldStart":1,"oldLines":0,"newStart":1,"newLines":1,"lines":["+x"]}],"created":true}],
                "changedFiles":["/r/a.rs","/r/n.rs","/r/c.rs"],"createdFiles":["/r/n.rs"],"moreFiles":1})),
            // Una orden de git que mueve el árbol y otra que no pudo sacar el diff: sin cambios.
            bash(T2, "toolu_2", json!({"files":[],"moreFiles":0,"skipped":true})),
            bash(T2, "toolu_3", json!({"files":[],"moreFiles":0,"unavailable":true})),
        ]);
        let turns = read_turns(&p);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].edits.len(), 3);
        assert!(turns[0].edits.iter().all(|e| e.bash && e.tool_use_id == "toolu_1") && turns[0].by_bash(Path::new("/r/c.rs")));
        let diffs = file_diffs(&turns[0], |e| before_of(e, &d));
        assert!(matches!(&diffs[0], FileDiff::Whole { added: 1, removed: 1, .. }), "{diffs:?}");
        assert!(matches!(&diffs[1], FileDiff::Whole { added: 1, removed: 0, .. }), "{diffs:?}");
        // Sin diff guardado: sale en la lista, sin cifras.
        assert_eq!(diffs[2], FileDiff::Unsaved { path: "/r/c.rs".into(), lines: vec![] });
    }

    #[test]
    fn un_fichero_cambiado_por_edit_y_por_bash_sale_una_vez() {
        let sed = Edit { bash: true, ..change("b1", "x.rs", None, vec![hunk(1, 1, &[" l1", "-l2", "+dos", " l3"])]) };
        let later = change("e1", "x.rs", Some(&DIEZ.replace("l2", "dos")), vec![hunk(8, 8, &[" l8", "-l9", "+nueve", " l10"])]);
        // Bash primero: el contenido de antes sale del `originalFile` del `Edit`, deshaciendo lo de Bash.
        let diffs = file_diffs(&turn(vec![sed.clone(), later.clone()]), |e| before_of(e, Path::new("/nada")));
        let [FileDiff::Whole { added: 2, removed: 2, lines, .. }] = &diffs[..] else { panic!("{diffs:?}") };
        assert_eq!(lines.iter().filter(|l| l.kind == LineKind::Del).map(|l| l.text.as_str()).collect::<Vec<_>>(), ["l2", "l9"]);
        // Con un cambio sin diff en medio no se puede reconstruir: por separado, en orden y diciéndolo.
        let lost = Edit { unsaved: true, bash: true, ..change("b2", "x.rs", None, vec![]) };
        let diffs = file_diffs(&turn(vec![sed, lost, later]), |e| before_of(e, Path::new("/nada")));
        let [FileDiff::Separate { added: 2, removed: 2, edits, .. }] = &diffs[..] else { panic!("{diffs:?}") };
        assert_eq!((edits.len(), edits[1][0].text.as_str()), (3, NOT_SAVED));
    }

    #[test]
    fn cambios_de_un_subagente_sin_tool_use_result() {
        let d = dir("subagente-input");
        let p = write(&d, &[prompt(T1, "uno")]);
        let sub = d.join("s").join("subagents");
        std::fs::create_dir_all(&sub).unwrap();
        let ask = |id: &str, name: &str, input: Value| json!({"type":"assistant","timestamp":T2,"message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}}).to_string();
        let done = |id: &str, text: &str, error: bool| json!({"type":"user","timestamp":T3,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":text,"is_error":error}]}}).to_string();
        let lines = [
            ask("w1", "Write", json!({"file_path":"/r/n.rs","content":"uno\ndos\n"})),
            done("w1", "File created successfully at: /r/n.rs", false),
            ask("e1", "Edit", json!({"file_path":"/r/n.rs","old_string":"dos","new_string":"tres"})),
            done("e1", "The file /r/n.rs has been updated successfully.", false),
            ask("e2", "Edit", json!({"file_path":"/r/v.rs","old_string":"a","new_string":"b"})),
            done("e2", "The file /r/v.rs has been updated successfully.", false),
            ask("e3", "Edit", json!({"file_path":"/r/z.rs","old_string":"a","new_string":"b"})),
            done("e3", "<tool_use_error>File has not been read yet.</tool_use_error>", true),
            ask("w2", "Write", json!({"file_path":"/r/w.rs","content":"x"})),
            done("w2", "The file /r/w.rs has been updated successfully.", false),
        ];
        std::fs::write(sub.join("agent-a.jsonl"), lines.join("\n") + "\n").unwrap();
        let turns = read_turns(&p);
        let diffs = file_diffs(&turns[0], |e| before_of(e, &d));
        assert_eq!(diffs.len(), 3, "el que falló no cuenta: {diffs:?}");
        let FileDiff::Whole { added: 2, removed: 0, lines, .. } = &diffs[0] else { panic!("{diffs:?}") };
        assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["uno", "tres"]);
        assert!(matches!(&diffs[1], FileDiff::Separate { added: 1, removed: 1, .. }), "{diffs:?}");
        assert!(matches!(&diffs[2], FileDiff::Unsaved { .. }), "{diffs:?}");
    }

    #[test]
    fn el_recibo_sale_del_transcript() {
        let d = dir("recibo");
        let ask = |id: &str, name: &str, cmd: &str| json!({"type":"assistant","timestamp":T1,"message":{"content":[{"type":"tool_use","id":id,"name":name,"input":{"command":cmd}}]}}).to_string();
        // El `Edit` y el `cargo test` van en el mismo mensaje: `cargo test` empieza cuando acaba el `Edit`.
        let p = write(&d, &[prompt(T1, "uno"), ask("b1", "Bash", "cargo test"), edit(T2, "toolu_1", "/r/a.rs"), bash(T3, "b1", Value::Null)]);
        let turns = read_turns(&p);
        assert_ne!(turns[0].receipt, crate::receipt::Receipt::default());
        let sin = read_turns(&write(&d, &[prompt(T1, "uno"), edit(T2, "toolu_1", "/r/a.rs")]));
        assert_eq!(sin[0].receipt, crate::receipt::Receipt::default());
    }

    #[test]
    fn lo_que_no_se_guardo_se_compara_con_el_ultimo_commit() {
        let root = dir("git");
        let git = |args: &[&str]| assert!(crate::tasks::git(&root, args).is_ok(), "{args:?}");
        git(&["init", "-q"]);
        std::fs::write(root.join("a b.rs"), "uno\n-- dos\n").unwrap();
        std::fs::write(root.join("fuera.rs"), "x\n").unwrap();
        git(&["add", "."]);
        git(&["-c", "user.name=x", "-c", "user.email=x@x", "commit", "-qm", "x"]);
        std::fs::write(root.join("a b.rs"), "uno\n++ tres\n").unwrap();
        std::fs::remove_file(root.join("fuera.rs")).unwrap();
        std::fs::write(root.join("nuevo.rs"), "y\n").unwrap();
        // Un repo ajeno puede traer un filtro que `git diff` ejecutaría al leer el fichero del disco.
        let mark = root.join("ejecutado");
        std::fs::write(root.join(".gitattributes"), "*.rs filter=x\n").unwrap();
        git(&["config", "filter.x.clean", &format!("touch '{}'; cat", mark.display())]);
        let mut diffs: Vec<_> = ["a b.rs", "fuera.rs", "nuevo.rs"].iter().map(|f| FileDiff::Unsaved { path: root.join(f), lines: vec![] }).collect();
        fill_unsaved(diffs.iter_mut());
        let text = |d: &FileDiff| match d {
            FileDiff::Unsaved { lines, .. } => lines.iter().map(|l| (l.kind, l.text.clone())).collect::<Vec<_>>(),
            _ => panic!("{d:?}"),
        };
        assert_eq!(text(&diffs[0]), [(LineKind::Ctx, "uno".into()), (LineKind::Del, "-- dos".into()), (LineKind::Add, "++ tres".into())]);
        assert_eq!(text(&diffs[1]), [(LineKind::Del, "x".into())]);
        assert_eq!(text(&diffs[2]), [(LineKind::Add, "y".into())], "sin seguir por git: entero");
        assert!(!mark.exists(), "el filtro del repo se ejecutó");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn avisa_de_lo_que_el_transcript_no_guarda() {
        let d = dir("falta");
        let many = json!({"files":[{"filePath":"/r/a.rs","hunks":patch("a","b")}],"changedFiles":["/r/a.rs","/r/b.rs"],"moreFiles":655});
        let ask = |id: &str, cmd: &str| json!({"type":"assistant","timestamp":T1,"message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":cmd}}]}}).to_string();
        let p = write(&d, &[prompt(T1, "uno"), ask("t", "./genera"), bash(T2, "t", many)]);
        let turns = read_turns(&p);
        assert_eq!((turns[0].edits.len(), turns[0].lost.notice().as_deref()), (2, Some("654 ficheros más sin nombre: la orden cambió demasiados")));
        // Sin ningún fichero, el turno sale igual.
        let none = json!({"files":[],"moreFiles":0,"unavailable":true});
        let turns = read_turns(&write(&d, &[prompt(T1, "uno"), ask("t", "./genera"), bash(T2, "t", none)]));
        assert_eq!((turns.len(), turns[0].lost.notice().as_deref()), (1, Some("Puede faltar lo que cambió una orden de Bash")));
        // El resultado de una orden de un subagente llega sin `toolUseResult`: solo avisa si pudo cambiar algo.
        let p = write(&d, &[prompt(T1, "uno"), edit(T2, "e", "/r/a.rs")]);
        let sub = d.join("s").join("subagents");
        std::fs::create_dir_all(&sub).unwrap();
        let done = |error: bool| json!({"type":"user","timestamp":T3,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"b","content":"x","is_error":error}]}}).to_string();
        for (cmd, error, want) in [("sed -i s/a/b/ b.rs", false, Some("Puede faltar lo que cambiaron los subagentes con Bash")), ("cat b.rs | head", false, None), ("rm b.rs", true, None)] {
            std::fs::write(sub.join("agent-a.jsonl"), ask("b", cmd) + "\n" + &done(error) + "\n").unwrap();
            assert_eq!(read_turns(&p)[0].lost.notice().as_deref(), want, "{cmd}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn un_enlace_simbolico_no_se_sigue() {
        let root = dir("enlace");
        let git = |args: &[&str]| assert!(crate::tasks::git(&root, args).is_ok(), "{args:?}");
        git(&["init", "-q"]);
        std::fs::write(root.join("fuera"), "secreto\n").unwrap();
        std::os::unix::fs::symlink("fuera", root.join("l")).unwrap();
        git(&["add", "l"]);
        git(&["-c", "user.name=x", "-c", "user.email=x@x", "-c", "commit.gpgsign=false", "commit", "-qm", "x"]);
        let mut diffs = [FileDiff::Unsaved { path: root.join("l"), lines: vec![] }];
        fill_unsaved(diffs.iter_mut());
        assert_eq!(diffs[0], FileDiff::Unsaved { path: root.join("l"), lines: vec![] });
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Medida con los transcripts de verdad de los últimos 14 días; solo escribe cifras.
    /// `cargo test -p arusty -- --ignored --nocapture mide_los_transcripts`
    #[test]
    #[ignore = "lee ~/.claude/projects"]
    fn mide_los_transcripts() {
        use std::time::{Duration, Instant, SystemTime};
        let since = SystemTime::now() - Duration::from_secs(14 * 86_400);
        let recent = |p: &Path| p.metadata().and_then(|m| m.modified()).is_ok_and(|t| t > since);
        let (mut files, mut bytes, mut now, mut before, mut slowest) = (0, 0, 0, 0, (Duration::ZERO, 0));
        let (mut kinds, mut no_bash, mut ran, mut missing, mut subs, mut lost) = ([0; 3], 0, 0, 0, 0, 0);
        let start = Instant::now();
        let roots = crate::sessions::Roots::default_for_home().claude;
        let dirs = roots.iter().flat_map(|r| std::fs::read_dir(r).into_iter().flatten().flatten());
        for p in dirs.flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten()).map(|e| e.path()) {
            if p.extension().is_none_or(|x| x != "jsonl") || !recent(&p) {
                continue;
            }
            let size = p.metadata().map_or(0, |m| m.len());
            let t0 = Instant::now();
            let turns = read_turns(&p);
            slowest = slowest.max((t0.elapsed(), size));
            (files, bytes, now) = (files + 1, bytes + size, now + turns.len());
            for t in &turns {
                // Lo que veía la versión anterior: solo los cambios con `structuredPatch`.
                before += t.edits.iter().any(|e| !e.bash && !e.unsaved && e.replaced.is_empty() && (e.created.is_none() || e.original.is_none())) as usize;
                no_bash += t.edits.iter().any(|e| !e.bash) as usize;
                subs += t.lost.subagents as usize;
                lost += (t.lost.orders || t.lost.files > 0) as usize;
                let text = format!("{:?}", t.receipt);
                ran += !text.contains("after: []") as usize;
                missing += !text.contains("missing: []") as usize;
                for d in file_diffs(t, |e| before_of(e, Path::new("/nada"))) {
                    kinds[match d {
                        FileDiff::Whole { .. } => 0,
                        FileDiff::Separate { .. } => 1,
                        FileDiff::Unsaved { .. } => 2,
                    }] += 1;
                }
            }
        }
        println!("{files} transcripts, {} MB, {:?} en total; el más lento, {:?} con {} MB", bytes >> 20, start.elapsed(), slowest.0, slowest.1 >> 20);
        println!("turnos con cambios: antes {before}, sin contar Bash {no_bash}, ahora {now}");
        println!("turnos con aviso: {subs} por subagentes, {lost} por órdenes");
        println!("ficheros: {} con diff entero, {} por separado, {} sin diff", kinds[0], kinds[1], kinds[2]);
        println!("recibos: {ran} con algo ejecutado después, {missing} con comprobaciones sin repetir");
    }
}
