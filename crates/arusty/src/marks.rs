//! Integración con la shell: marcas de orden (OSC 133) y directorio actual (OSC 7).
//!
//! `alacritty_terminal` ignora las dos secuencias. `MarkedPty` envuelve el PTY y su lector (`Scanner`) mira los
//! bytes antes de que lleguen al parser. Tras cada `OSC 133;A/B/C/D` inserta un hipervínculo OSC 8 con un URI
//! `arusty:` (`PROMPT`, `CMD`, `END`; `C` lo cierra): alacritty lo guarda en cada celda que se escribe después,
//! así que las marcas viven en la rejilla y sobreviven al historial, al redimensionado y al borrado de pantalla.
//! Las secuencias originales siguen su camino: alacritty no hace nada con ellas. El `cwd` de OSC 7 va a
//! `TermPane::shell_cwd`. `prompt_lines`, `jump` y `last_output` leen las marcas de la rejilla.
//!
//! El URI de cada prompt lleva el código de salida de la orden anterior (`arusty:prompt:1`): la marca verde o roja de
//! una orden (`exits`) sale del prompt que la sigue. Al acabar una orden (`133;D` tras `133;C`) el lector avisa con
//! un `Finished` (orden, código y duración) para el aviso de orden larga.

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::tty;
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite};
use polling::{Event, PollMode, Poller};
#[cfg(unix)]
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// URIs de las marcas. Ninguno se trata como enlace (`grid::snapshot` los descarta).
pub const PROMPT: &str = "arusty:prompt";
pub const CMD: &str = "arusty:cmd";
pub const END: &str = "arusty:end";
pub const SCHEME: &str = "arusty:";

/// Guion que da a PowerShell (`pwsh` y `powershell.exe` 5.1) las marcas que fish manda de serie. Corre tras el perfil
/// del usuario (`pane::command`) y envuelve su `prompt` (también el de oh-my-posh o starship): antes de su texto
/// escribe `133;D;<código>` (desde la segunda orden), OSC 7 y `133;A`; tras él, `133;B`. El OSC 7 lleva la marca
/// secreta del panel, que llega en `$argv[0]` (`pane::shell`); el guion la guarda y borra `$argv`. El `prompt` del usuario ve
/// el `$?` de la orden (`Write-Error` lo vuelve a poner en falso, como la integración de VS Code). Con PSReadLine,
/// `PSConsoleHostReadLine` escribe `133;C` con la orden (`cmdline_url`) al aceptar la línea: se envuelve esa función
/// y no la tecla Enter, para no pisar los manejadores de Enter del perfil.
#[cfg(windows)]
pub const PWSH_PROMPT: &str = r#"$global:__arusty_prompt = $function:prompt
$global:__arusty_started = $false
$global:__arusty_mark = $argv[0]
Remove-Variable argv -ErrorAction Ignore
function global:prompt {
    $ok = $global:?
    $e = [char]27; $a = [char]7
    $out = ''
    if ($global:__arusty_started) {
        $c = $global:LASTEXITCODE
        $code = if ($ok) { 0 } elseif ($c -is [int] -and $c -gt 0 -and $c -le 255) { $c } else { 1 }
        $out += "$e]133;D;$code$a"
    }
    $global:__arusty_started = $true
    if ($PWD.Provider.Name -eq 'FileSystem') {
        $path = ($PWD.ProviderPath -replace '\\', '/').Split('/') | ForEach-Object { [Uri]::EscapeDataString($_) }
        $out += "$e]7;file://$env:COMPUTERNAME/$($path -join '/')?arusty=$global:__arusty_mark$a"
    }
    [Console]::Write("$out$e]133;A$a")
    if (-not $ok) { Write-Error 'arusty' -ErrorAction Ignore }
    $text = (& $global:__arusty_prompt) -join ''
    if (-not $text) { $text = 'PS> ' }
    "$text$e]133;B$a"
}
if ($function:PSConsoleHostReadLine) {
    $global:__arusty_readline = $function:PSConsoleHostReadLine
    function global:PSConsoleHostReadLine {
        $line = & $global:__arusty_readline
        [Console]::Write("$([char]27)]133;C;cmdline_url=$([Uri]::EscapeDataString("$line"))$([char]7)")
        $line
    }
}
"#;

/// Directorio que la shell anuncia con OSC 7. `None` si no lo ha anunciado nunca.
pub type ShellCwd = Arc<Mutex<Option<PathBuf>>>;

const OPEN_PROMPT: &[u8] = b"\x1b]8;;arusty:prompt\x1b\\";
/// Lo que se añade al URI del prompt con el código de la orden anterior: `:` y hasta tres cifras.
const CODE_MAX: usize = ":255".len();
const OPEN_CMD: &[u8] = b"\x1b]8;;arusty:cmd\x1b\\";
const OPEN_END: &[u8] = b"\x1b]8;;arusty:end\x1b\\";
const CLOSE: &[u8] = b"\x1b]8;;\x1b\\";
/// La inserción más larga: el prompt con código.
const MAX_INSERT: usize = OPEN_PROMPT.len() + CODE_MAX;
/// Cuerpo de OSC que se guarda: basta para OSC 7 con una ruta de 4096 bytes escrita entera con `%XX`.
const MAX_PAYLOAD: usize = 16 * 1024;

/// Una marca OSC 133 por su letra y lo que va tras ella (`;cmdline_url=…`, `;0`).
fn osc133(payload: &[u8]) -> Option<(u8, &[u8])> {
    let (&kind, rest) = payload.strip_prefix(b"133;")?.split_first()?;
    matches!(rest.first(), None | Some(b';')).then_some((kind, rest))
}

/// Qué se inserta tras la marca `kind`. Un prompt lleva el código de la orden anterior, si se sabe.
fn insertion(kind: u8, code: Option<u8>) -> Option<Vec<u8>> {
    match kind {
        b'A' => Some(match code {
            None => OPEN_PROMPT.to_vec(),
            Some(c) => format!("\x1b]8;;{PROMPT}:{c}\x1b\\").into_bytes(),
        }),
        b'B' => Some(OPEN_CMD.to_vec()),
        b'C' => Some(CLOSE.to_vec()),
        b'D' => Some(OPEN_END.to_vec()),
        _ => None,
    }
}

/// Código de salida de `133;D;<código>`. Sin código o fuera de 0–255, `None`.
fn exit_code(rest: &[u8]) -> Option<u8> {
    std::str::from_utf8(rest.strip_prefix(b";")?).ok()?.split(';').next()?.parse().ok()
}

/// La orden de `133;C;cmdline_url=<orden con %XX>`, decodificada.
fn cmdline(rest: &[u8]) -> Option<String> {
    let url = rest.split(|&b| b == b';').find_map(|p| p.strip_prefix(b"cmdline_url="))?;
    let text = String::from_utf8(percent_decode(url)).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// `%XX` decodificados. Un `%` suelto se queda.
fn percent_decode(text: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        match (text[i], text.get(i + 1).copied().and_then(hex), text.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(a), Some(b)) => {
                out.push(a << 4 | b);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

/// Una orden de la shell que acabó: entre su `133;C` y su `133;D`.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    /// La orden, si la shell la mandó en `cmdline_url` (fish lo hace).
    pub cmd: Option<String>,
    pub code: Option<u8>,
    pub took: Duration,
}

/// Ruta de un OSC 7 (`file://host/ruta`, sin el `7;`), con los `%XX` decodificados. `None` si el host no es este
/// equipo (una shell remota por ssh), si no es una ruta absoluta o si lleva un byte nulo. En Windows, solo rutas con
/// letra de unidad.
pub fn parse_osc7(uri: &[u8], host: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix(b"file://")?;
    let (h, path) = rest.split_at(rest.iter().position(|&b| b == b'/')?);
    if !(h.is_empty() || h == b"localhost" || h.eq_ignore_ascii_case(host.as_bytes())) {
        return None;
    }
    let mut out = percent_decode(path);
    // Windows: solo `/C:/Users/x`, que es `C:\Users\x`. Una ruta UNC (`//servidor/x`, `\\?\`, `\\.\`) se descarta antes
    // de tocar el disco: el `is_dir` de `is_shell_cwd` abriría una conexión SMB y mandaría el hash NTLM del usuario.
    if cfg!(windows) {
        if !matches!(out.as_slice(), [b'/', d, b':', b'/', ..] if d.is_ascii_alphabetic()) {
            return None;
        }
        out.remove(0);
        out.iter_mut().filter(|b| **b == b'/').for_each(|b| *b = b'\\');
    }
    (!out.contains(&0)).then(|| PathBuf::from(crate::plataforma::os_string_from_bytes(out)))
}

fn hostname() -> &'static str {
    static HOST: OnceLock<String> = OnceLock::new();
    #[cfg(unix)]
    let host = || std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    #[cfg(windows)]
    let host = || std::env::var("COMPUTERNAME").unwrap_or_default();
    HOST.get_or_init(|| host().trim().to_string())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Ground,
    Esc,
    Osc,
    /// `ESC` dentro de un OSC: con `\` lo termina (ST).
    OscEsc,
}

/// Lee el flujo del PTY trozo a trozo y sigue el estado de los OSC entre trozos. Termina un OSC donde lo termina
/// el parser de alacritty (`vte`): con BEL o con `ESC \`. `ESC` seguido de otra cosa, CAN o SUB lo abortan sin marca.
pub struct Scanner {
    state: State,
    payload: Vec<u8>,
    /// El cuerpo pasó de `MAX_PAYLOAD`: un OSC 7 así no se usa.
    overflow: bool,
    /// Último `cwd` de OSC 7 aún no recogido.
    pub cwd: Option<PathBuf>,
    /// Código de la última orden (`133;D`), para el URI del prompt siguiente. Una orden nueva (`133;C`) lo borra; un
    /// prompt repintado (fish con `Ctrl+L`) lo repite.
    code: Option<u8>,
    /// Cuándo empezó la orden en marcha y cuál es.
    running: Option<(Instant, Option<String>)>,
    /// Última orden acabada aún no recogida.
    pub finished: Option<Finished>,
    /// Zona donde `PWSH_PROMPT` manda el OSC 7: antes del primer prompt o tras `133;D`, hasta `133;A` o `133;C`. En
    /// Windows, un OSC 7 fuera de ella no cuenta (ver `is_shell_cwd`).
    prompt_zone: bool,
    /// Marca secreta del panel (`pane::shell` la pasa a `PWSH_PROMPT`). En Windows, un OSC 7 sin ella no cuenta; sin marca, ninguno.
    mark: Option<String>,
}

impl Scanner {
    pub fn new() -> Scanner {
        Scanner { state: State::Ground, payload: Vec::new(), overflow: false, cwd: None, code: None, running: None, finished: None, prompt_zone: true, mark: None }
    }

    /// Los bytes con las marcas insertadas, o `None` si no hay que insertar nada en este trozo.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut inserts: Vec<(usize, Vec<u8>)> = vec![];
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            match self.state {
                // Solo importa `ESC ]`: el resto de secuencias (colores, cursor) se salta de una vez.
                State::Ground => match memchr::memmem::find(&bytes[i..], b"\x1b]") {
                    Some(p) => {
                        i += p + 1;
                        self.start_osc();
                    }
                    None => {
                        if bytes.last() == Some(&0x1b) {
                            self.state = State::Esc;
                        }
                        break;
                    }
                },
                State::Esc | State::OscEsc if b == b']' => self.start_osc(),
                State::Esc if b == 0x1b => {}
                State::OscEsc if b == b'\\' => self.end_osc(i + 1, &mut inserts),
                State::Esc | State::OscEsc => self.state = if b == 0x1b { State::Esc } else { State::Ground },
                State::Osc => match b {
                    0x07 => self.end_osc(i + 1, &mut inserts),
                    0x1b => self.state = State::OscEsc,
                    0x18 | 0x1a => self.state = State::Ground,
                    _ if self.payload.len() < MAX_PAYLOAD => self.payload.push(b),
                    _ => self.overflow = true,
                },
            }
            i += 1;
        }
        if inserts.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(bytes.len() + inserts.len() * MAX_INSERT);
        let mut from = 0;
        for (at, ins) in inserts {
            out.extend_from_slice(&bytes[from..at]);
            out.extend_from_slice(&ins);
            from = at;
        }
        out.extend_from_slice(&bytes[from..]);
        Some(out)
    }

    fn start_osc(&mut self) {
        self.state = State::Osc;
        self.payload.clear();
        self.overflow = false;
    }

    fn end_osc(&mut self, at: usize, inserts: &mut Vec<(usize, Vec<u8>)>) {
        self.state = State::Ground;
        if let Some((kind, rest)) = osc133(&self.payload) {
            match kind {
                b'A' => self.prompt_zone = false,
                b'C' => {
                    self.prompt_zone = false;
                    self.code = None;
                    self.running = Some((Instant::now(), cmdline(rest)));
                }
                b'D' => {
                    self.prompt_zone = true;
                    self.code = exit_code(rest);
                    if let Some((at, cmd)) = self.running.take() {
                        self.finished = Some(Finished { cmd, code: self.code, took: at.elapsed() });
                    }
                }
                _ => {}
            }
            if let Some(ins) = insertion(kind, self.code) {
                inserts.push((at, ins));
            }
        } else if let Some(uri) = self.payload.strip_prefix(b"7;").filter(|_| !self.overflow)
            && let Some(uri) = self.signed(uri)
            && let Some(cwd) = parse_osc7(uri, hostname())
        {
            self.cwd = Some(cwd);
        }
    }
}

impl Scanner {
    /// En Windows, la URI de un OSC 7 sin la marca del panel (`?arusty=<marca>` al final, la pone `PWSH_PROMPT`), solo
    /// si la lleva y llega en la zona del prompt (`prompt_zone`). `PWSH_PROMPT` escribe cada trozo de la ruta con `%XX`:
    /// un `?` de la ruta llega como `%3F`. En Unix, la URI tal cual: la filtra `is_shell_cwd`.
    fn signed<'a>(&self, uri: &'a [u8]) -> Option<&'a [u8]> {
        if cfg!(unix) {
            return Some(uri);
        }
        let mark = self.mark.as_deref().filter(|_| self.prompt_zone)?;
        uri.strip_suffix(format!("?arusty={mark}").as_bytes())
    }
}

/// Lector del PTY que pasa los bytes por un `Scanner`. `R` es lo que lee: en Unix, un duplicado del descriptor del
/// PTY; en Windows, el `Pty` entero (`PtyReader`), porque su lector de ConPTY no se puede duplicar.
pub struct MarkReader<R> {
    src: R,
    scanner: Scanner,
    /// Recibe cada orden acabada (`Scanner::finished`).
    done: Box<dyn Fn(Finished) + Send>,
    cwd: ShellCwd,
    /// PID de la shell del panel: solo se cree el OSC 7 que coincide con su directorio (`is_shell_cwd`).
    shell: u32,
}

/// Si `cwd` es el directorio real de la shell (`/proc/<pid>/cwd`). Cualquier programa puede escribir un OSC 7 (un
/// `cat` de un fichero, un trabajo en segundo plano): solo se cree el que coincide, como el que manda fish antes de
/// cada prompt. Si no, el siguiente panel o chat se abriría donde dijera ese programa.
#[cfg(unix)]
fn is_shell_cwd(pid: u32, cwd: &std::path::Path) -> bool {
    std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|real| real == cwd)
}

/// Windows no tiene `/proc`: el `Scanner` solo deja pasar el OSC 7 con la marca del panel y en la zona del prompt
/// (`Scanner::signed`), y aquí basta con que la carpeta exista.
#[cfg(windows)]
fn is_shell_cwd(_pid: u32, cwd: &std::path::Path) -> bool {
    cwd.is_dir()
}

impl<R: Read> Read for MarkReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Cada marca insertada sale de un OSC de al menos 8 bytes (`ESC ]133;A BEL`) y ocupa como mucho
        // `MAX_INSERT` (23 bytes, menos de 3 × 8): leyendo un cuarto del hueco, el texto reescrito siempre cabe en `buf`.
        // ponytail: con menos de ~100 bytes libres no lee y el hilo del PTY reintenta hasta que el render suelta el `Term`.
        let max = buf.len().saturating_sub(MAX_INSERT) / 4;
        if max == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let n = self.src.read(&mut buf[..max])?;
        let out = self.scanner.feed(&buf[..n]);
        if let Some(f) = self.scanner.finished.take() {
            (self.done)(f);
        }
        if let Some(cwd) = self.scanner.cwd.take()
            && is_shell_cwd(self.shell, &cwd)
            && let Ok(mut c) = self.cwd.lock()
        {
            *c = Some(cwd);
        }
        match out {
            None => Ok(n),
            Some(out) => {
                buf[..out.len()].copy_from_slice(&out);
                Ok(out.len())
            }
        }
    }
}

/// El PTY de alacritty con `MarkReader` como lector. Lo demás va al PTY original.
#[cfg(unix)]
pub struct MarkedPty {
    // Antes que `pty`: el duplicado del descriptor se cierra antes de que `Pty::drop` espere al hijo.
    reader: MarkReader<File>,
    pty: tty::Pty,
}

#[cfg(unix)]
impl MarkedPty {
    fn new(pty: tty::Pty, cwd: ShellCwd, mark: Option<String>, done: impl Fn(Finished) + Send + 'static) -> io::Result<MarkedPty> {
        let src = pty.file().try_clone()?;
        let shell = pty.child().id();
        Ok(MarkedPty { reader: MarkReader { src, scanner: Scanner { mark, ..Scanner::new() }, done: Box::new(done), cwd, shell }, pty })
    }

    fn pty(&mut self) -> &mut tty::Pty {
        &mut self.pty
    }
}

/// El `Pty` de Windows como lector: lee de su tubería de ConPTY, que no bloquea (0 bytes = nada todavía).
#[cfg(windows)]
pub struct PtyReader(tty::Pty);

#[cfg(windows)]
impl Read for PtyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.reader().read(buf)
    }
}

/// El PTY de alacritty con `MarkReader` como lector; en Windows el lector lleva el PTY dentro.
#[cfg(windows)]
pub struct MarkedPty {
    reader: MarkReader<PtyReader>,
}

#[cfg(windows)]
impl MarkedPty {
    fn new(pty: tty::Pty, cwd: ShellCwd, mark: Option<String>, done: impl Fn(Finished) + Send + 'static) -> io::Result<MarkedPty> {
        let shell = pty.child_watcher().pid().map_or(0, std::num::NonZeroU32::get);
        let reader = MarkReader { src: PtyReader(pty), scanner: Scanner { mark, ..Scanner::new() }, done: Box::new(done), cwd, shell };
        Ok(MarkedPty { reader })
    }

    fn pty(&mut self) -> &mut tty::Pty {
        &mut self.reader.src.0
    }
}

/// Envuelve el PTY del panel para leer sus marcas. `mark`: la marca secreta de su OSC 7 (en Unix, `None`).
pub fn wrap(pty: tty::Pty, cwd: ShellCwd, mark: Option<String>, done: impl Fn(Finished) + Send + 'static) -> io::Result<MarkedPty> {
    MarkedPty::new(pty, cwd, mark, done)
}

#[cfg(unix)]
type Source = File;
#[cfg(windows)]
type Source = PtyReader;

impl EventedReadWrite for MarkedPty {
    type Reader = MarkReader<Source>;
    type Writer = <tty::Pty as EventedReadWrite>::Writer;

    unsafe fn register(&mut self, poll: &Arc<Poller>, interest: Event, mode: PollMode) -> io::Result<()> {
        unsafe { self.pty().register(poll, interest, mode) }
    }

    fn reregister(&mut self, poll: &Arc<Poller>, interest: Event, mode: PollMode) -> io::Result<()> {
        self.pty().reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.pty().deregister(poll)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        &mut self.reader
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.pty().writer()
    }
}

impl EventedPty for MarkedPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty().next_child_event()
    }
}

impl OnResize for MarkedPty {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty().on_resize(size)
    }
}

/// Las marcas de una fila: el id del primer prompt, si tiene orden y la columna de la primera marca `END`.
fn row_marks<T>(term: &Term<T>, line: Line) -> (Option<String>, bool, Option<usize>) {
    let row = &term.grid()[line];
    let (mut prompt, mut cmd, mut end) = (None, false, None);
    for c in 0..term.columns() {
        let cell: &Cell = &row[Column(c)];
        let Some(link) = cell.hyperlink() else { continue };
        match link.uri() {
            u if prompt.is_none() && prompt_code(u).is_some() => prompt = Some(link.id().to_string()),
            CMD => cmd = true,
            END if end.is_none() => end = Some(c),
            _ => {}
        }
    }
    (prompt, cmd, end)
}

/// Líneas de la rejilla (negativas en el historial) donde empieza cada prompt, de arriba abajo. Un prompt de
/// varias filas cuenta una vez: todas sus celdas llevan el mismo id de hipervínculo.
pub fn prompt_lines<T>(term: &Term<T>) -> Vec<Line> {
    let mut out = vec![];
    let mut last: Option<String> = None;
    for l in term.topmost_line().0..=term.bottommost_line().0 {
        if let (Some(id), ..) = row_marks(term, Line(l))
            && last.as_ref() != Some(&id)
        {
            out.push(Line(l));
            last = Some(id);
        }
    }
    out
}

/// El prompt más cercano por encima (`older`) o por debajo de `top`, la línea de arriba de la vista.
pub fn jump_target(prompts: &[Line], top: Line, older: bool) -> Option<Line> {
    if older { prompts.iter().rev().find(|&&l| l < top) } else { prompts.iter().find(|&&l| l > top) }.copied()
}

/// Desplaza la vista para que el prompt anterior (`older`) o el siguiente quede arriba. Un prompt de la última
/// pantalla no puede subir arriba del todo: la vista baja hasta el final.
pub fn jump<T: alacritty_terminal::event::EventListener>(term: &mut Term<T>, older: bool) {
    let offset = term.grid().display_offset() as i32;
    if let Some(line) = jump_target(&prompt_lines(term), Line(-offset), older) {
        term.scroll_display(Scroll::Delta((-line.0).max(0) - offset));
    }
}

/// Salida de la última orden acabada (la última que tiene otro prompt debajo), sin el prompt, sin la línea de la
/// orden y sin lo que la shell escribe tras `133;D` (el `⏎` de fish). `None` si no hay o si no escribió nada.
pub fn last_output<T>(term: &Term<T>) -> Option<String> {
    let (mut prompt, mut cmd_end, mut end_at): (Option<String>, Option<Line>, Option<Point>) = (None, None, None);
    let mut found = None;
    for l in term.topmost_line().0..=term.bottommost_line().0 {
        let (p, cmd, end) = row_marks(term, Line(l));
        if let Some(id) = p
            && prompt.as_ref() != Some(&id)
        {
            if let Some(c) = cmd_end {
                let stop = match end_at {
                    Some(e) if e.column.0 > 0 => Point::new(e.line, Column(e.column.0 - 1)),
                    Some(e) => Point::new(Line(e.line.0 - 1), term.last_column()),
                    None => Point::new(Line(l - 1), term.last_column()),
                };
                found = Some((Point::new(Line(c.0 + 1), Column(0)), stop));
            }
            (prompt, cmd_end, end_at) = (Some(id), None, None);
        }
        if cmd && prompt.is_some() {
            (cmd_end, end_at) = (Some(Line(l)), None);
        }
        if let Some(c) = end
            && cmd_end.is_some()
            && end_at.is_none()
        {
            end_at = Some(Point::new(Line(l), Column(c)));
        }
    }
    let (start, stop) = found.filter(|(a, b)| a <= b)?;
    let text = term.bounds_to_string(start, stop);
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_string())
}

/// Si `uri` es el de un prompt: `Some` con el código de la orden anterior, que puede no saberse.
pub fn prompt_code(uri: &str) -> Option<Option<u8>> {
    let rest = uri.strip_prefix(PROMPT)?;
    match rest.strip_prefix(':') {
        Some(c) => Some(c.parse().ok()),
        None => rest.is_empty().then_some(None),
    }
}

/// Un prompt de la pantalla, de arriba abajo: fila donde empieza, id de su hipervínculo, código de la orden anterior
/// que trae su URI y si tiene orden escrita (celdas `CMD` tras él).
#[derive(Clone, Debug, PartialEq)]
pub struct SeenPrompt {
    pub row: u16,
    pub id: String,
    pub code: Option<u8>,
    pub cmd: bool,
}

/// Marcas de salida de la pantalla: fila del prompt y código de su orden. El código de una orden lo trae el prompt
/// siguiente; el del último prompt de la pantalla, `below` (el primero por debajo de la vista desplazada). Un prompt
/// sin orden (Enter en vacío) o con la orden aún en marcha no lleva marca.
pub fn exits(prompts: &[SeenPrompt], below: Option<u8>) -> Vec<(u16, u8)> {
    let next = |i: usize| prompts.get(i + 1).map_or(below, |p| p.code);
    prompts.iter().enumerate().filter(|(_, p)| p.cmd).filter_map(|(i, p)| Some((p.row, next(i)?))).collect()
}

/// Código que trae el primer prompt desde `from` hacia abajo cuyo id no es `id`. Solo mira la columna 0: la shell
/// empieza cada prompt en una línea nueva, y así recorrer todo el historial cuesta una celda por fila.
pub fn code_below<T>(term: &Term<T>, from: Line, id: &str) -> Option<u8> {
    (from.0..=term.bottommost_line().0).find_map(|l| {
        let link = term.grid()[Line(l)][Column(0)].hyperlink()?;
        let code = prompt_code(link.uri())?;
        (link.id() != id).then_some(code)
    })?
}

/// La orden de las últimas celdas `CMD` de la rejilla (las filas seguidas de la más baja), para la shell que no manda
/// `cmdline_url`.
pub fn last_command<T>(term: &Term<T>) -> Option<String> {
    let mut rows: Vec<String> = vec![];
    for l in (term.topmost_line().0..=term.bottommost_line().0).rev() {
        let row = &term.grid()[Line(l)];
        let text: String = (0..term.columns())
            .map(|c| &row[Column(c)])
            .filter(|c| !c.flags.contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER))
            .filter(|c| c.hyperlink().is_some_and(|h| h.uri() == CMD))
            .map(|c| c.c)
            .collect();
        if !text.is_empty() {
            rows.push(text);
        } else if !rows.is_empty() {
            break;
        }
    }
    let text: String = rows.into_iter().rev().collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// «45 s», «2 min», «1 h 5 min».
fn human(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        _ if s % 3600 / 60 == 0 => format!("{} h", s / 3600),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// Texto del aviso de una orden larga: «cargo build terminó (código 101, 2 min)». `None` si tardó menos de `min` o si
/// `min` es cero (aviso apagado). `cmd` da la orden si no vino en `cmdline_url`; solo se llama si toca avisar.
pub fn long_notice(f: &Finished, min: Duration, cmd: impl FnOnce() -> Option<String>) -> Option<String> {
    if min.is_zero() || f.took < min {
        return None;
    }
    let what = f.cmd.clone().or_else(cmd).unwrap_or_else(|| "La orden".into());
    Some(match f.code {
        Some(c) => format!("{what} terminó (código {c}, {})", human(f.took)),
        None => format!("{what} terminó ({})", human(f.took)),
    })
}

#[cfg(test)]
mod tests {

    #[cfg(unix)]
    #[test]
    fn solo_se_cree_el_osc7_con_el_directorio_real_de_la_shell() {
        let (me, here) = (std::process::id(), std::env::current_dir().unwrap());
        assert!(is_shell_cwd(me, &here));
        assert!(!is_shell_cwd(me, &here.join("no-existe")), "un OSC 7 falso no cambia el directorio");
        assert!(!is_shell_cwd(u32::MAX, &here), "sin proceso, nada");
    }
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    /// Pasa `pieces` por un `Scanner` y devuelve lo que llegaría al parser.
    fn scan(s: &mut Scanner, pieces: &[&[u8]]) -> Vec<u8> {
        pieces.iter().flat_map(|p| s.feed(p).unwrap_or_else(|| p.to_vec())).collect()
    }

    #[test]
    fn inserta_las_marcas_tras_cada_osc_133() {
        let mut s = Scanner::new();
        let out = scan(&mut s, &[b"\x1b]133;A;click_events=1\x1b\\$ \x1b]133;B\x07ls\r\n\x1b]133;C;cmdline_url=ls\x1b\\x\r\n\x1b]133;D;0\x1b\\"]);
        let want = [
            &b"\x1b]133;A;click_events=1\x1b\\"[..], OPEN_PROMPT, b"$ \x1b]133;B\x07", OPEN_CMD, b"ls\r\n\x1b]133;C;cmdline_url=ls\x1b\\",
            CLOSE, b"x\r\n\x1b]133;D;0\x1b\\", OPEN_END,
        ]
        .concat();
        assert_eq!(out, want);
    }

    #[test]
    fn secuencias_partidas_entre_lecturas() {
        // En el orden de `PWSH_PROMPT`: OSC 7 (en Windows, con la marca del panel) antes de `133;A`.
        let mark = if cfg!(windows) { "?arusty=m1" } else { "" };
        let whole = format!("a\x1b[1mb\x1b]7;file:///C:/a%20b{mark}\x07c\x1b]133;A\x1b\\d\x1b]133;B\x07e");
        let whole = whole.as_bytes();
        let mut reference = marked();
        let want = scan(&mut reference, &[whole]);
        // Todos los cortes en dos y byte a byte dan lo mismo que el texto entero.
        for cut in 0..=whole.len() {
            let mut s = marked();
            assert_eq!(scan(&mut s, &[&whole[..cut], &whole[cut..]]), want, "corte en {cut}");
            assert_eq!(s.cwd, Some(PathBuf::from(if cfg!(windows) { r"C:\a b" } else { "/C:/a b" })), "corte en {cut}");
        }
        let mut s = marked();
        let bytes: Vec<&[u8]> = whole.chunks(1).collect();
        assert_eq!(scan(&mut s, &bytes), want);
        assert_eq!(want.windows(OPEN_PROMPT.len()).filter(|w| *w == OPEN_PROMPT).count(), 1);
        assert_eq!(want.windows(OPEN_CMD.len()).filter(|w| *w == OPEN_CMD).count(), 1);
    }

    /// En Windows, `is_shell_cwd` no puede leer la carpeta de la shell: solo cuenta el OSC 7 que llega donde lo manda
    /// `PWSH_PROMPT` (tras `133;D` o antes del primer prompt, y antes de `133;A`). El OSC 7 que escribe una orden en
    /// marcha (entre `133;C` y `133;D`) no cambia la carpeta del panel.
    #[cfg(windows)]
    #[test]
    fn en_windows_solo_cuenta_el_osc7_del_prompt() {
        let osc7 = |dir: &str| format!("\x1b]7;file:///C:/{dir}?arusty=m1\x07");
        let mut s = marked();
        scan(&mut s, &[osc7("uno").as_bytes(), b"\x1b]133;A\x07PS> \x1b]133;B\x07"]);
        assert_eq!(s.cwd.take(), Some(PathBuf::from(r"C:\uno")), "primer prompt");
        scan(&mut s, &[b"ls\r\n\x1b]133;C;cmdline_url=ls\x07", osc7("malo").as_bytes(), b"salida\r\n"]);
        assert_eq!(s.cwd.take(), None, "entre 133;C y 133;D");
        scan(&mut s, &[b"\x1b]133;D;0\x07", osc7("dos").as_bytes(), b"\x1b]133;A\x07"]);
        assert_eq!(s.cwd.take(), Some(PathBuf::from(r"C:\dos")), "tras 133;D y antes de 133;A");
        scan(&mut s, &[osc7("tres").as_bytes(), b"PS> \x1b]133;B\x07", osc7("cuatro").as_bytes()]);
        assert_eq!(s.cwd.take(), None, "en el texto del prompt o mientras se escribe la orden");
    }

    /// En Windows, solo cuenta el OSC 7 con la marca secreta del panel (la pone `PWSH_PROMPT`): un fichero
    /// que se lee con `type` puede traer `133;D` y un OSC 7, pero no la marca. Un panel sin marca (lanzado con una
    /// orden, sin `PWSH_PROMPT`) no acepta ninguno.
    #[cfg(windows)]
    #[test]
    fn en_windows_el_osc7_lleva_la_marca_del_panel() {
        let prompt = |uri: &str| format!("\x1b]133;D;0\x07\x1b]7;{uri}\x07\x1b]133;A\x07");
        let mut s = marked();
        for uri in ["file:///C:/x", "file:///C:/x?arusty=otra", "file:///C:/x?arusty=m1x", "file:///C:/x?arusty=", "file:///C:/x%3Farusty=m1"] {
            scan(&mut s, &[prompt(uri).as_bytes()]);
            assert_eq!(s.cwd.take(), None, "{uri}");
        }
        scan(&mut s, &[prompt("file:///C:/a%20b?arusty=m1").as_bytes()]);
        assert_eq!(s.cwd.take(), Some(PathBuf::from(r"C:\a b")), "con la marca");
        let mut sin = Scanner::new();
        scan(&mut sin, &[prompt("file:///C:/x?arusty=m1").as_bytes(), prompt("file:///C:/x?arusty=").as_bytes()]);
        assert_eq!(sin.cwd, None, "un panel sin marca no acepta ningún OSC 7");
    }

    /// Un `Scanner` con la marca `m1`, como el de un panel con `PWSH_PROMPT`.
    fn marked() -> Scanner {
        Scanner { mark: Some("m1".into()), ..Scanner::new() }
    }

    /// En Unix, el OSC 7 de una orden en marcha (fish lo manda al hacer `cd`) sigue llegando: lo filtra `is_shell_cwd`.
    #[cfg(unix)]
    #[test]
    fn en_unix_el_osc7_de_una_orden_llega_a_is_shell_cwd() {
        let mut s = Scanner::new();
        scan(&mut s, &[b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]133;C;cmdline_url=cd\x07\x1b]7;file:///tmp/x\x07"]);
        assert_eq!(s.cwd, Some(PathBuf::from("/tmp/x")));
    }

    #[test]
    fn sin_marcas_no_toca_nada() {
        let mut s = Scanner::new();
        for text in [&b"hola \x1b[31mrojo\x1b[0m"[..], b"\x1b]0;titulo\x07", b"\x1b]1330;A\x07", b"\x1b]133;Z\x07", b"\x1b]133;AB\x07"] {
            assert_eq!(s.feed(text), None, "{text:?}");
        }
        // ESC seguido de otra cosa, CAN y SUB abortan el OSC: no hay marca.
        for text in [&b"\x1b]133;A\x1b[m"[..], b"\x1b]133;A\x18", b"\x1b]133;A\x1a"] {
            assert_eq!(Scanner::new().feed(text), None, "{text:?}");
        }
        // Un OSC que empieza dentro de otro (`ESC ]` en vez de `ESC \`) cuenta.
        assert!(Scanner::new().feed(b"\x1b]0;x\x1b]133;A\x07").is_some());
    }

    #[cfg(windows)]
    #[test]
    fn osc7_de_windows_con_espacios_y_acentos() {
        let p = parse_osc7(b"file://PC/C:/Users/Jos%C3%A9%20P%C3%A9rez", "pc").unwrap();
        assert_eq!(p.to_str(), Some(r"C:\Users\José Pérez"));
        // Lo que manda `PWSH_PROMPT`: cada trozo con `EscapeDataString`, también el `:` de la unidad.
        let p = parse_osc7(b"file://PC/C%3A/Program%20Files", "PC").unwrap();
        assert_eq!(p.to_str(), Some(r"C:\Program Files"));
        assert_eq!(parse_osc7(b"file:///C:/", "x").unwrap().to_str(), Some(r"C:\"));
        assert_eq!(parse_osc7(b"file://otro/C:/x", "PC"), None, "otro equipo");
        // Rutas UNC y de dispositivo: `is_dir` abriría SMB con el hash NTLM del usuario.
        for uri in [
            &b"file://PC//servidor/compartida"[..],
            b"file://PC///servidor/compartida",
            b"file://PC/%5C%5Cservidor%5Ccompartida",
            b"file://PC/%2F%2Fservidor/compartida",
            b"file://PC//?/C:/x",
            b"file://PC/%5C%5C%3F%5CC:%5Cx",
            b"file://PC//./C:/x",
            b"file://PC/%5C%5C.%5CC:%5Cx",
            b"file://PC/C:x",
            b"file://PC/C:",
            b"file://PC/x/C:/y",
            b"file://PC/tmp",
        ] {
            assert_eq!(parse_osc7(uri, "PC"), None, "{}", String::from_utf8_lossy(uri));
        }
    }

    #[test]
    fn osc7_decodifica_y_filtra_el_host() {
        assert_eq!(parse_osc7(b"file://otro/tmp", "x"), None, "una shell remota no da el cwd local");
        assert_eq!(parse_osc7(b"file://x", "x"), None, "sin ruta");
        assert_eq!(parse_osc7(b"kitty-shell-cwd://x/tmp", "x"), None);
        assert_eq!(parse_osc7(b"file:///a%00b", "x"), None, "byte nulo");
        assert_eq!(parse_osc7(b"file:///C:/a%00b", "x"), None, "byte nulo");
        #[cfg(unix)]
        {
            assert_eq!(parse_osc7(b"file://PORTATIL/home/yo/a%20b%C3%B1", "portatil"), Some(PathBuf::from("/home/yo/a bñ")));
            assert_eq!(parse_osc7(b"file:///tmp", "x"), Some(PathBuf::from("/tmp")));
            assert_eq!(parse_osc7(b"file://localhost/tmp", "x"), Some(PathBuf::from("/tmp")));
            assert_eq!(parse_osc7(b"file:///100%", "x"), Some(PathBuf::from("/100%")), "un % suelto se queda");
            use std::os::unix::ffi::OsStringExt;
            assert_eq!(parse_osc7(b"file:///%FF", "x").map(|p| p.into_os_string().into_vec()), Some(b"/\xff".to_vec()));
        }
    }

    #[test]
    fn osc7_demasiado_largo_no_se_usa() {
        let mut s = marked();
        let mark = if cfg!(windows) { "?arusty=m1" } else { "" };
        let long = format!("\x1b]7;file:///{}{mark}\x07", "a".repeat(MAX_PAYLOAD));
        assert_eq!(s.feed(long.as_bytes()), None);
        assert_eq!(s.cwd, None);
        s.feed(format!("\x1b]7;file:///C:/tmp{mark}\x07").as_bytes());
        assert_eq!(s.cwd, Some(PathBuf::from(if cfg!(windows) { r"C:\tmp" } else { "/C:/tmp" })));
    }

    struct Size(usize, usize);
    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    /// Un `Term` de `cols`×`rows` con 100 líneas de historial que recibe `bytes` a través de un `Scanner`.
    fn term(cols: usize, rows: usize, bytes: &[u8]) -> Term<VoidListener> {
        let config = Config { scrolling_history: 100, ..Default::default() };
        let mut t = Term::new(config, &Size(cols, rows), VoidListener);
        let mut p: Processor<StdSyncHandler> = Processor::new();
        p.advance(&mut t, &scan(&mut Scanner::new(), &[bytes]));
        t
    }

    /// Lo que escribe fish 4.9 por cada orden: prompt, orden, salida y el `⏎` que se borra si la salida acaba en
    /// salto de línea (capturado con `script`).
    fn fish(cmd: &str, output: &str) -> String {
        fish_code(cmd, output, 0)
    }

    fn fish_code(cmd: &str, output: &str, code: u8) -> String {
        let eol = if output.is_empty() || output.ends_with('\n') { "\r\x1b[K" } else { "\x1b[2m⏎\x1b[m\r\n\x1b[K" };
        format!("\x1b]133;A;click_events=1\x1b\\$ \x1b]133;B\x1b\\{cmd}\r\n\x1b]133;C;cmdline_url=x\x1b\\{output}\x1b]133;D;{code}\x1b\\{eol}")
    }

    #[test]
    fn el_prompt_lleva_el_codigo_de_la_orden_anterior() {
        let has = |out: &[u8], uri: &str| out.windows(uri.len()).any(|w| w == uri.as_bytes());
        let mut s = Scanner::new();
        let out = scan(&mut s, &[b"\x1b]133;A\x07$ \x1b]133;B\x07"]);
        assert!(has(&out, "arusty:prompt\x1b"), "el primer prompt no sabe de ninguna orden");
        let out = scan(&mut s, &[b"cargo build\r\n\x1b]133;C;cmdline_url=cargo%20build\x07x\x1b]133;D;101\x07\x1b]133;A\x07$ "]);
        assert!(has(&out, "arusty:prompt:101\x1b"));
        let f = s.finished.take().expect("la orden acabó");
        assert_eq!((f.cmd.as_deref(), f.code), (Some("cargo build"), Some(101)));
        // Un prompt repintado (fish con `Ctrl+L`) repite el código; una orden nueva lo borra.
        assert!(has(&scan(&mut s, &[b"\x1b]133;A\x07"]), "arusty:prompt:101\x1b"));
        let out = scan(&mut s, &[b"\x1b]133;C\x07\x1b]133;A\x07"]);
        assert!(has(&out, "arusty:prompt\x1b") && !has(&out, "arusty:prompt:"), "sin `D` no hay código");
        assert_eq!(s.finished, None, "sin `D` la orden no ha acabado");
        // Un `D` sin `C` (la shell arranca) no es una orden acabada; un código raro no se usa.
        let mut s = Scanner::new();
        let out = scan(&mut s, &[b"\x1b]133;D;999\x07\x1b]133;A\x07"]);
        assert!(!has(&out, "arusty:prompt:"));
        assert_eq!(s.finished, None);
        assert_eq!(cmdline(b";cmdline_url=echo%20a%3Bb;x=1"), Some("echo a;b".into()));
        assert_eq!(cmdline(b""), None);
        assert_eq!(prompt_code("arusty:prompt"), Some(None));
        assert_eq!(prompt_code("arusty:prompt:3"), Some(Some(3)));
        assert_eq!(prompt_code("arusty:promptx"), None);
        assert_eq!(prompt_code(CMD), None);
    }

    #[test]
    fn marcas_de_salida_de_la_pantalla() {
        let p = |row, id: &str, code, cmd| SeenPrompt { row, id: id.into(), code, cmd };
        // El código de una orden lo trae el prompt siguiente; sin orden escrita no hay marca.
        let seen = [p(0, "a", None, true), p(2, "b", Some(1), true), p(3, "c", Some(1), false), p(4, "d", Some(1), true)];
        assert_eq!(exits(&seen, None), [(0, 1), (2, 1)]);
        assert_eq!(exits(&seen, Some(0)), [(0, 1), (2, 1), (4, 0)], "el último toma el código de más abajo");
        assert_eq!(exits(&[], Some(0)), []);

        // En una rejilla de verdad: una orden bien, otra mal, un Enter en vacío y el prompt actual.
        let text = [fish("echo uno", "uno\r\n"), fish_code("false", "", 1), prompt().into(), "\r\n".into(), prompt().into()].concat();
        let theme = crate::config::Theme::default();
        let t = term(20, 10, text.as_bytes());
        assert_eq!(crate::grid::snapshot(&t, &theme).exits, [(0, 0), (2, 1)]);

        // Con la vista desplazada, el código de la última orden de la pantalla sale de un prompt de más abajo.
        let out: String = (0..6).map(|i| format!("{i}\r\n")).collect();
        let text = [fish_code("seq", &out, 2), fish("seq", &out), prompt().into()].concat();
        let mut t = term(10, 5, text.as_bytes());
        t.scroll_display(Scroll::Top);
        assert_eq!(crate::grid::snapshot(&t, &theme).exits, [(0, 2)]);
    }

    #[test]
    fn aviso_de_orden_larga() {
        let f = |secs, code| Finished { cmd: Some("cargo build".into()), code, took: Duration::from_secs(secs) };
        let min = Duration::from_secs(10);
        assert_eq!(long_notice(&f(9, Some(0)), min, || None), None, "corta: sin aviso");
        assert_eq!(long_notice(&f(130, Some(101)), min, || None).as_deref(), Some("cargo build terminó (código 101, 2 min)"));
        assert_eq!(long_notice(&f(45, None), min, || None).as_deref(), Some("cargo build terminó (45 s)"));
        assert_eq!(long_notice(&f(3900, Some(0)), Duration::ZERO, || None), None, "0 apaga el aviso");
        let anon = Finished { cmd: None, code: Some(0), took: Duration::from_secs(3900) };
        assert_eq!(long_notice(&anon, min, || Some("make".into())).as_deref(), Some("make terminó (código 0, 1 h 5 min)"));
        assert_eq!(long_notice(&anon, min, || None).as_deref(), Some("La orden terminó (código 0, 1 h 5 min)"));
        assert_eq!(human(Duration::from_secs(7200)), "2 h");
    }

    #[test]
    fn orden_de_las_celdas_sin_cmdline_url() {
        let text = [fish("echo uno", "uno\r\n"), fish("ls -la", "a\r\n"), prompt().into()].concat();
        assert_eq!(last_command(&term(20, 10, text.as_bytes())).as_deref(), Some("ls -la"));
        assert_eq!(last_command(&term(20, 10, b"$ ls\r\n")), None);
    }

    fn prompt() -> &'static str {
        "\x1b]133;A;click_events=1\x1b\\$ \x1b]133;B\x1b\\"
    }

    #[test]
    fn salida_de_la_ultima_orden() {
        let text = [fish("echo uno", "uno\r\n"), fish("seq 3", "1\r\n2\r\n3\r\n"), prompt().into()].concat();
        let t = term(20, 30, text.as_bytes());
        assert_eq!(last_output(&t).as_deref(), Some("1\n2\n3"));
        assert_eq!(prompt_lines(&t).len(), 3);
    }

    #[test]
    fn salida_sin_salto_final_no_lleva_el_simbolo_de_fish() {
        let t = term(20, 10, [fish("printf hola", "hola"), prompt().into()].concat().as_bytes());
        assert_eq!(last_output(&t).as_deref(), Some("hola"));
    }

    #[test]
    fn orden_en_marcha_y_orden_sin_salida() {
        // Con una orden en marcha (sin prompt debajo), la última acabada es la de antes.
        let running = [fish("echo uno", "uno\r\n"), prompt().into(), "sleep 9\r\n\x1b]133;C\x1b\\".into()].concat();
        assert_eq!(last_output(&term(20, 10, running.as_bytes())).as_deref(), Some("uno"));
        // Una orden sin salida no copia la salida de la anterior.
        let quiet = [fish("echo uno", "uno\r\n"), fish("cd /tmp", ""), prompt().into()].concat();
        assert_eq!(last_output(&term(20, 10, quiet.as_bytes())), None);
        // Sin marcas no hay nada.
        assert_eq!(last_output(&term(20, 10, b"$ ls\r\na b\r\n$ ")), None);
    }

    #[test]
    fn salida_con_lineas_partidas_y_en_el_historial() {
        let long = "x".repeat(25);
        let mut text = fish("cat largo", &format!("{long}\r\nfin\r\n"));
        text.push_str(&fish("seq 20", &(1..=20).map(|i| format!("{i}\r\n")).collect::<String>()));
        text.push_str(prompt());
        let t = term(10, 5, text.as_bytes());
        assert_eq!(last_output(&t).unwrap().lines().count(), 20, "la salida sube al historial y se copia entera");
        let first = [fish("cat largo", &format!("{long}\r\nfin\r\n")), prompt().into()].concat();
        assert_eq!(last_output(&term(10, 5, first.as_bytes())), Some(format!("{long}\nfin")), "una línea partida se copia entera");
    }

    #[test]
    fn prompt_de_dos_filas_cuenta_una_vez() {
        let two = "\x1b]133;A\x1b\\~/dev\r\n> \x1b]133;B\x1b\\ls\r\n\x1b]133;C\x1b\\a\r\n\x1b]133;D;0\x1b\\";
        let t = term(20, 10, [two, two, prompt()].concat().as_bytes());
        assert_eq!(prompt_lines(&t), [Line(0), Line(3), Line(6)]);
        assert_eq!(last_output(&t).as_deref(), Some("a"));
    }

    #[test]
    fn saltar_entre_prompts() {
        let prompts = [Line(-30), Line(-12), Line(-2), Line(5)];
        assert_eq!(jump_target(&prompts, Line(0), true), Some(Line(-2)));
        assert_eq!(jump_target(&prompts, Line(-2), true), Some(Line(-12)));
        assert_eq!(jump_target(&prompts, Line(-30), true), None);
        assert_eq!(jump_target(&prompts, Line(-30), false), Some(Line(-12)));
        assert_eq!(jump_target(&prompts, Line(0), false), Some(Line(5)));

        let mut text = String::new();
        for i in 0..4 {
            text.push_str(&fish("seq", &(0..10).map(|j| format!("{i}{j}\r\n")).collect::<String>()));
        }
        text.push_str(prompt());
        let mut t = term(10, 5, text.as_bytes());
        let lines = prompt_lines(&t);
        assert_eq!(lines.len(), 5);
        jump(&mut t, true);
        let top = Line(-(t.grid().display_offset() as i32));
        assert_eq!(top, lines[3], "el prompt anterior queda arriba");
        assert!(t.grid()[top][Column(0)].c == '$');
        jump(&mut t, true);
        assert_eq!(Line(-(t.grid().display_offset() as i32)), lines[2]);
        jump(&mut t, false);
        assert_eq!(Line(-(t.grid().display_offset() as i32)), lines[3]);
        jump(&mut t, false);
        assert_eq!(t.grid().display_offset(), 0, "el último prompt está en la pantalla: la vista baja al final");
    }
}

