//! Windows.

pub mod pipe;

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::path::Path;

/// En Windows el perfil del usuario ya es privado por la ACL que hereda: no hace falta nada.
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o
}

pub fn private_dir(b: &mut DirBuilder) -> &mut DirBuilder {
    b
}

pub fn make_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Las rutas de Windows no son bytes arbitrarios: los bytes se leen como UTF-8.
pub fn os_string_from_bytes(b: Vec<u8>) -> OsString {
    String::from_utf8_lossy(&b).into_owned().into()
}

/// Lanza `c` en su propio grupo de procesos (`CREATE_NEW_PROCESS_GROUP`).
pub fn new_group(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0000_0200)
}

/// Corta `pid` y sus descendientes con `taskkill /T` (`/F` con `hard`). Sin `/F`, Windows pide cerrar solo a los
/// programas con ventana.
// ponytail: taskkill mata el árbol por PID padre; Job Object cuando la fase 3 ofrezca !comando en Windows.
pub fn kill_group(pid: u32, hard: bool) {
    let pid = pid.to_string();
    let mut args = vec!["/T", "/PID", pid.as_str()];
    if hard {
        args.insert(0, "/F");
    }
    let _ = std::process::Command::new("taskkill")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// `explorer` abre una URL en el navegador y un fichero o una carpeta con su programa, sin pasar por `cmd` (que
/// interpretaría el `&` de una URL).
pub const OPENER: &str = "explorer";

/// Ruta de `name` en el `PATH`, probando también las extensiones de `PATHEXT` (`code` es `code.cmd`).
pub fn find_program(name: &str) -> Option<std::path::PathBuf> {
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let exts: Vec<&str> = exts.split(';').filter(|e| !e.is_empty()).collect();
    super::find_in(name, &std::env::var_os("PATH")?, &exts)
}

/// `pwsh` si está en el `PATH`; si no, `powershell.exe`.
pub fn default_shell() -> String {
    super::default_shell_with(find_program("pwsh"))
}

use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, INVALID_HANDLE_VALUE, STILL_ACTIVE, UNICODE_STRING};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// Entrada de `pid` en una instantánea de los procesos (Toolhelp32), o `None` si ya no existe.
// ponytail: una instantánea por llamada (~1 ms); `live::ancestors` hace una por salto. Una tabla única si los hooks tardan.
fn entry(pid: u32) -> Option<PROCESSENTRY32W> {
    // SAFETY: `e` lleva su tamaño en `dwSize`, como piden `Process32FirstW`/`NextW`, y la instantánea se cierra una vez.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok && e.th32ProcessID != pid {
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
        ok.then_some(e)
    }
}

fn exe_name(e: &PROCESSENTRY32W) -> String {
    let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
    String::from_utf16_lossy(&e.szExeFile[..n])
}

/// Padre de `pid` (`th32ParentProcessID`). Windows no reasigna los huérfanos: el padre puede haber muerto y su PID
/// estar ya en otro proceso. Los recorridos de `live` tienen un tope de saltos por eso.
pub fn parent(pid: u32) -> Option<u32> {
    entry(pid).map(|e| e.th32ParentProcessID)
}

/// Nombre del ejecutable de `pid` (`node.exe`).
pub fn process_name(pid: u32) -> Option<String> {
    entry(pid).map(|e| exe_name(&e))
}

/// El nombre del exe de `pid` en minúsculas y sin `.exe` y, detrás, su línea de órdenes entera si se puede leer (no se
/// parte en argumentos: `live::is_agent` solo busca `claude` o `codex` en ella). Vacía si `pid` ya no existe.
pub fn command_line(pid: u32) -> Vec<String> {
    let Some(e) = entry(pid) else { return vec![] };
    let mut v = vec![super::exe_stem(&exe_name(&e))];
    v.extend(full_command_line(pid));
    v
}

/// Línea de órdenes de otro proceso con `NtQueryInformationProcess(ProcessCommandLineInformation)` (Windows 8.1+).
fn full_command_line(pid: u32) -> Option<String> {
    // SAFETY: el búfer está alineado a 8 (u64) y cabe la línea más larga (32767 UTF-16) tras el `UNICODE_STRING`, que
    // apunta dentro del mismo búfer; solo se lee si la llamada devolvió éxito. El handle se cierra una vez.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u64; 8200];
        let mut len = 0u32;
        let status = NtQueryInformationProcess(h, ProcessCommandLineInformation, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut len);
        CloseHandle(h);
        if status < 0 {
            return None;
        }
        let us = &*(buf.as_ptr() as *const UNICODE_STRING);
        if us.Buffer.is_null() {
            return None;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(us.Buffer, us.Length as usize / 2)))
    }
}

/// `pid` sigue corriendo. Un proceso de otro usuario o elevado niega el acceso, pero existe: cuenta como vivo.
pub fn alive(pid: u32) -> bool {
    // SAFETY: el handle se comprueba antes de usarlo y se cierra una vez.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok && code == STILL_ACTIVE as u32
    }
}
