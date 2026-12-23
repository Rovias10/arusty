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

/// Lanza `c` en su propio grupo de procesos y sin ventana de consola (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`).
/// `creation_flags` sustituye las banderas anteriores: no se encadena con `no_window`.
pub fn new_group(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0800_0200)
}

/// Solo hace falta con el asignador de glibc.
pub fn trim_memory() {}

/// Lanza `c` sin ventana de consola (`CREATE_NO_WINDOW`). Arusty usa el subsistema «windows»: sin esto, cada
/// programa de consola que lanza (`claude.cmd`, `cswap`, `git`, `taskkill`) abriría una ventana negra.
pub fn no_window(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0800_0000)
}

/// Job Object con `KILL_ON_JOB_CLOSE`: al soltarlo, Windows mata todos los procesos que contiene. El chat mete en uno
/// a `claude.cmd`, que lanza `node`: matar solo al hijo directo dejaría `node` suelto.
pub struct Job(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: el handle de un Job Object vale en cualquier hilo; solo se cierra una vez, en `drop`.
unsafe impl Send for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: handle propio, abierto en `job_for` y no cerrado antes.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Crea un Job Object y mete en él a `child`. `None` si Windows lo rechaza; el chat funciona igual.
// ponytail: `child` ya corre al entrar en el Job; un nieto lanzado antes de `AssignProcessToJobObject` quedaría
// fuera. Para cerrarlo, lanzar con `CREATE_SUSPENDED` y reanudar el hilo tras asignarlo.
pub fn job_for(child: &std::process::Child) -> Option<Job> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: llamadas a la API de Win32 con punteros a datos locales válidos durante la llamada.
    unsafe {
        let job = Job(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
        if job.0.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        let ok = SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const info).cast(), size) != 0
            && AssignProcessToJobObject(job.0, child.as_raw_handle()) != 0;
        ok.then_some(job)
    }
}

/// Lo que otro programa del mismo usuario puede hacer con un proceso de `close_process`: ver su nombre y sus tiempos
/// (`PROCESS_QUERY_LIMITED_INFORMATION`), esperar a que acabe (`SYNCHRONIZE`) y matarlo (`PROCESS_TERMINATE`).
const CLOSED: u32 = 0x0010_1001;

/// Cierra el proceso `h` a los demás programas del usuario: ya no pueden abrirlo para leer o escribir su memoria, copiar
/// sus handles o crear hilos en él. La entrada `OW` (dueño del objeto) quita además el permiso que todo dueño tiene de
/// cambiar esta misma lista. Es lo que en Linux hacen `ptrace_scope` y `PR_SET_DUMPABLE`.
///
/// No protege de un handle abierto antes (entre que Windows crea el proceso y esta llamada), de un administrador que use `SeDebugPrivilege`, de quien abra un hilo del
/// proceso (tienen su propia lista) ni de una DLL que otro programa meta en la ventana con `SetWindowsHookEx`.
pub fn close_process(h: std::os::windows::io::BorrowedHandle) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SetKernelObjectSecurity};
    let user = pipe::user_sid()?;
    let sd = pipe::Descriptor::parse(&format!("D:P(A;;{CLOSED:#x};;;OW)(A;;{CLOSED:#x};;;{user})(A;;0x1fffff;;;SY)"))?;
    // SAFETY: `h` es un proceso abierto con todos los permisos (el propio o un hijo) y `sd` vive durante la llamada.
    if unsafe { SetKernelObjectSecurity(h.as_raw_handle(), DACL_SECURITY_INFORMATION, sd.0) } == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// Cómo salió `close_self`.
static SELF_CLOSED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();

/// Cierra este proceso (`close_process`). Lo primero de `main`: un panel o un agente lanzado después ya no puede abrirlo.
pub fn close_self() {
    let _ = SELF_CLOSED.set(close_process(this_process()).map_err(|e| e.to_string()));
}

/// Error si `close_self` falló o no se llamó.
pub fn self_closed() -> std::io::Result<()> {
    match SELF_CLOSED.get() {
        Some(Ok(())) => Ok(()),
        Some(Err(e)) => Err(std::io::Error::other(format!("no se pudo cerrar Arusty a los demás programas: {e}"))),
        None => Err(std::io::Error::other("Arusty no está cerrado a los demás programas")),
    }
}

/// Lanza `c` sin ventana y parado, antes de su primera instrucción; `resume` lo pone en marcha.
pub fn spawn_suspended(c: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW | CREATE_SUSPENDED
    c.creation_flags(0x0800_0004).spawn()
}

/// Pone en marcha los hilos de un proceso de `spawn_suspended` (tiene uno). La biblioteca estándar no da el handle de ese
/// hilo: se busca en una instantánea.
pub fn resume(child: &std::process::Child) -> std::io::Result<()> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    let mut resumed = false;
    // SAFETY: `e` lleva su tamaño en `dwSize`; la instantánea y cada hilo se cierran una vez.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let mut e = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut ok = Thread32First(snap, &mut e) != 0;
        while ok {
            if e.th32OwnerProcessID == child.id() {
                let h = OpenThread(THREAD_SUSPEND_RESUME, 0, e.th32ThreadID);
                if !h.is_null() {
                    resumed |= ResumeThread(h) != u32::MAX;
                    CloseHandle(h);
                }
            }
            ok = Thread32Next(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    if resumed { Ok(()) } else { Err(std::io::Error::other("no se pudo poner en marcha el proceso")) }
}

/// Este mismo proceso, para `close_process` y `give`.
pub fn this_process() -> std::os::windows::io::BorrowedHandle<'static> {
    // SAFETY: es el pseudo-handle del proceso: vale siempre y no se cierra.
    unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(windows_sys::Win32::System::Threading::GetCurrentProcess()) }
}

/// Copia el handle `h` dentro del proceso `child` y devuelve su número allí. La copia no es heredable, y `h` tampoco
/// lo es en ningún momento: ningún otro programa que Arusty lance a la vez puede llevárselo.
pub fn give(child: &std::process::Child, h: std::os::windows::io::BorrowedHandle) -> std::io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    let mut there = std::ptr::null_mut();
    // SAFETY: los dos procesos y `h` son handles abiertos durante la llamada; el que sale es de `child`.
    let ok = unsafe { DuplicateHandle(this_process().as_raw_handle(), h.as_raw_handle(), child.as_raw_handle(), &mut there, 0, 0, DUPLICATE_SAME_ACCESS) };
    if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(there as usize) }
}

/// Llena `buf` con bytes del generador del sistema.
pub fn random(buf: &mut [u8]) -> std::io::Result<()> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    // SAFETY: `buf` tiene los bytes que se dicen; sin algoritmo, la bandera elige el generador del sistema.
    let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status < 0 { Err(std::io::Error::other(format!("BCryptGenRandom: {status:#x}"))) } else { Ok(()) }
}

/// Si el proceso no tiene salida estándar (subsistema «windows» lanzado desde una terminal), escribe en la consola de
/// quien lo lanzó. Con la salida redirigida (un hook, un script) no toca nada.
pub fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
    // SAFETY: llamadas sin punteros.
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Corta `pid` y sus descendientes con `taskkill /F /T`. Sin `/F`, Windows pide cerrar solo a los programas con
/// ventana y un programa de consola (`ping -t`) sigue vivo; por eso `hard` no cuenta aquí.
// ponytail: taskkill mata el árbol por PID padre; Job Object si un nieto se escapa de él.
pub fn kill_group(pid: u32, _hard: bool) {
    let _ = no_window(&mut std::process::Command::new("taskkill"))
        .args(["/F", "/T", "/PID", &pid.to_string()])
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

/// Lanza `c`, un navegador con `--remote-debugging-pipe`, y devuelve los extremos de Arusty de sus dos tuberías: por la
/// primera se le escribe y por la segunda se le lee. En Windows no hay descriptores 3 y 4: Chrome recibe los dos handles en
/// `--remote-debugging-io-pipes`. Quien llama lo mete en un Job Object (`job_for`), que lo mata si muere Arusty.
// ponytail: sin probar en un Windows real; los handles son heredables hasta que arranca el navegador, y otro hijo lanzado en
// ese instante se los llevaría. Con `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` se cerraría.
pub fn spawn_browser(c: &mut std::process::Command, _lock: &std::fs::File) -> std::io::Result<(std::process::Child, std::io::PipeWriter, std::io::PipeReader)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let (theirs_in, ours_out) = std::io::pipe()?;
    let (ours_in, theirs_out) = std::io::pipe()?;
    let (read, write) = (theirs_in.as_raw_handle(), theirs_out.as_raw_handle());
    for h in [read, write] {
        // SAFETY: handles propios y abiertos.
        if unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    c.arg(format!("--remote-debugging-io-pipes={},{}", read as usize, write as usize));
    Ok((no_window(c).spawn()?, ours_out, ours_in))
}

/// En Windows, los programas los abre el sistema y no hay cómo quitárselo a un navegador concreto.
// ponytail: queda la guarda de `lienzo_page.js`, que no llega a un iframe de otro sitio: ahí, un `mailto:` pulsado abre el correo.
pub fn no_launchers(_: &mut std::process::Command, _: &Path) -> std::io::Result<()> {
    Ok(())
}

/// El navegador instalado que usa el Lienzo: Chrome, Edge (viene con Windows) o Chromium, en sus carpetas de siempre.
pub fn find_browser() -> Option<std::path::PathBuf> {
    let places = [r"Google\Chrome\Application\chrome.exe", r"Microsoft\Edge\Application\msedge.exe", r"Chromium\Application\chrome.exe"];
    let roots: Vec<_> = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"].iter().filter_map(std::env::var_os).collect();
    places.iter().find_map(|p| roots.iter().map(|r| Path::new(r).join(p)).find(|p| p.is_file()))
}

/// Cómo instalar un navegador: lo dice el Lienzo si no hay ninguno.
pub const BROWSER_HINT: &str = "Instala Chrome, Edge o Chromium.";

/// Puertos donde suelen escuchar los servidores de desarrollo y contesta alguien. Espera a cada uno: va en un hilo.
// ponytail: una lista fija; `GetExtendedTcpTable` daría todos los puertos con su proceso.
pub fn listening() -> Vec<super::Listening> {
    [3000, 3001, 4200, 4321, 5000, 5173, 5174, 8000, 8080, 8888]
        .into_iter()
        .filter(|&port| std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), std::time::Duration::from_millis(120)).is_ok())
        .map(|port| super::Listening { port, pid: 0, name: String::new(), cwd: None })
        .collect()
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

/// Pares `(pid, padre)` de todos los procesos, de una sola instantánea Toolhelp32.
fn process_pairs() -> Option<Vec<(u32, u32)>> {
    // SAFETY: como en `entry`: `dwSize` puesto y la instantánea se cierra una vez.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut pairs = vec![];
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            pairs.push((e.th32ProcessID, e.th32ParentProcessID));
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
        Some(pairs)
    }
}

/// `(bytes privados, tiempo de CPU en µs)` de un proceso, o `None` si no se puede abrir o medir.
fn process_usage(pid: u32) -> Option<(u64, u64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    // SAFETY: los punteros son datos locales válidos durante la llamada, `cb` lleva el tamaño de la estructura y el
    // handle se cierra una vez.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut mem: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        mem.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let ft = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (ft(), ft(), ft(), ft());
        let ok = K32GetProcessMemoryInfo(h, (&raw mut mem).cast(), mem.cb) != 0
            && GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        CloseHandle(h);
        let t100ns = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        ok.then(|| (mem.PrivateUsage as u64, (t100ns(kernel) + t100ns(user)) / 10))
    }
}

/// La memoria privada de un proceso, en bytes.
pub fn process_memory(pid: u32) -> Option<u64> {
    process_usage(pid).map(|u| u.0)
}

/// Por cada raíz de `roots`, `(bytes privados, tiempo de CPU en µs)` sumados sobre ella y todos sus descendientes
/// (RAM y CPU de un panel: el cgroup de Linux). `None` si la raíz ya no existe. Una instantánea por llamada.
// ponytail: el árbol sale de los PID padre; un proceso que se desengancha de él (el padre muere antes) deja de
// contar. Un Job Object por panel lo cerraría, pero hay un lanzador de más y la medida no lo pide.
pub fn tree_usage(roots: &[u32]) -> Vec<Option<(u64, u64)>> {
    let Some(pairs) = process_pairs() else { return vec![None; roots.len()] };
    roots
        .iter()
        .map(|&root| {
            if !pairs.iter().any(|(pid, _)| *pid == root) {
                return None;
            }
            Some(super::descendants(&pairs, root).into_iter().filter_map(process_usage).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)))
        })
        .collect()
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

/// AUMID con el que salen las notificaciones si `arusty instalar` lo registró, y su clave bajo `HKEY_CURRENT_USER`.
pub const AUMID: &str = "Arusty";
pub const AUMID_KEY: &str = r"Software\Classes\AppUserModelId\Arusty";

/// `AUMID` si está registrado; si no, el de PowerShell, que todo Windows trae (la notificación sale a su nombre).
fn app_id() -> &'static str {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW};
    let key: Vec<u16> = AUMID_KEY.encode_utf16().chain([0]).collect();
    let mut h = std::ptr::null_mut();
    // SAFETY: `key` acaba en 0 y `h` solo se cierra si se abrió.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_READ, &mut h) } == 0 {
        unsafe { RegCloseKey(h) };
        AUMID
    } else {
        tauri_winrt_notification::Toast::POWERSHELL_APP_ID
    }
}

/// Toast de Windows con `title` y `body` (vacío: sin cuerpo), mostrado desde su propio hilo. Con `go`, lleva el botón
/// «Ir», y `go` se llama al pulsarlo o al pulsar la notificación. Solo mientras está en pantalla: sin servidor COM,
/// desde el Centro de actividades el clic no llega (decisión del usuario).
pub fn notify(title: String, body: String, go: Option<super::OnGo>) {
    std::thread::spawn(move || {
        use tauri_winrt_notification::Toast;
        let mut toast = Toast::new(app_id()).title(&title);
        if !body.is_empty() {
            toast = toast.text1(&body);
        }
        if let Some(go) = go {
            // `on_activated` pide `Fn`: el `FnOnce` se saca una sola vez.
            let go = std::sync::Mutex::new(Some(go));
            toast = toast.add_button("Ir", "ir").on_activated(move |_| {
                if let Some(f) = go.lock().ok().and_then(|mut g| g.take()) {
                    f(None);
                }
                Ok(())
            });
        }
        if let Err(e) = toast.show() {
            eprintln!("aviso: no se pudo mostrar la notificación: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;

    fn open(pid: u32, access: u32) -> Result<(), i32> {
        // SAFETY: el handle se comprueba antes de cerrarlo, una vez.
        unsafe {
            let h = OpenProcess(access, 0, pid);
            if h.is_null() {
                return Err(GetLastError() as i32);
            }
            CloseHandle(h);
        }
        Ok(())
    }

    /// Quita a este proceso el permiso de depurar, que abre cualquier proceso diga lo que diga su lista. Solo lo tiene un administrador, y
    /// PowerShell lo enciende y se lo pasa a lo que lanza: así corren los tests en GitHub.
    fn drop_debug_privilege() {
        use windows_sys::Win32::Security::{AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_REMOVED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let name: Vec<u16> = "SeDebugPrivilege\0".encode_utf16().collect();
        // SAFETY: los punteros son a variables vivas y el token se cierra una vez.
        unsafe {
            let mut token = std::ptr::null_mut();
            assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token), 0);
            let mut list = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: std::mem::zeroed(), Attributes: SE_PRIVILEGE_REMOVED }] };
            assert_ne!(LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut list.Privileges[0].Luid), 0);
            // Sin ese permiso también contesta que sí: no hay nada que quitar.
            AdjustTokenPrivileges(token, 0, &list, 0, std::ptr::null_mut(), std::ptr::null_mut());
            CloseHandle(token);
        }
    }

    /// Tras `close_process`, otro programa del usuario no puede leer la memoria del proceso, copiar sus handles ni
    /// devolverse el permiso; sí verlo y matarlo.
    #[test]
    fn un_proceso_cerrado_no_deja_leer_su_memoria_ni_sus_handles() {
        use windows_sys::Win32::System::Threading::{PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE, PROCESS_TERMINATE, PROCESS_VM_READ, PROCESS_VM_WRITE};
        const WRITE_DAC: u32 = 0x0004_0000;
        drop_debug_privilege();
        let mut child = no_window(std::process::Command::new("cmd").args(["/c", "pause"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null())).spawn().unwrap();
        let pid = child.id();
        let before = open(pid, PROCESS_VM_READ);
        close_process(child.as_handle()).unwrap();
        let after = [PROCESS_VM_READ, PROCESS_VM_WRITE, PROCESS_DUP_HANDLE, PROCESS_CREATE_THREAD].map(|a| open(pid, a));
        let dac = open(pid, WRITE_DAC);
        let allowed = [PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE].map(|a| open(pid, a));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(before, Ok(()), "sin cerrar, se puede");
        assert_eq!(after, [Err(ERROR_ACCESS_DENIED as i32); 4]);
        assert_eq!(allowed, [Ok(()); 2]);
        // Wine no hace caso de `OW` y deja al dueño cambiar la lista: solo se exige en el CI de GitHub, que es Windows.
        if dac.is_ok() && std::env::var_os("GITHUB_ACTIONS").is_none() {
            eprintln!("el dueño puede cambiar la lista (Wine): no se comprueba");
            return;
        }
        assert_eq!(dac, Err(ERROR_ACCESS_DENIED as i32));
    }
}
