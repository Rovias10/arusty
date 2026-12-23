//! Tabla única de acciones de Arusty con su etiqueta y sus atajos. Los atajos (`app::shortcut`)
//! y la paleta de órdenes leen la misma lista.

use crate::input::Mods;
use winit::keyboard::{Key, NamedKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    NewTab,
    ClosePane,
    SplitVertical,
    SplitHorizontal,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    NextTab,
    PrevTab,
    Copy,
    Paste,
    ToggleSidebar,
    Changes,
    Conversation,
    AgentMap,
    SearchSessions,
    FontBigger,
    FontSmaller,
    FontReset,
    NextWaiting,
    Palette,
    SearchHistory,
    Maximize,
    NewChat,
    NewCodexChat,
    ToggleChat,
    Fork,
    QuickCopy,
    PrevPrompt,
    NextPrompt,
    CopyOutput,
    Stats,
    QuickSelect,
    FollowAgent,
    NewTask,
    EditGuard,
    EditRules,
    ToggleRules,
    Inventory,
    Compact,
    Modules,
    PhoneBridge,
    Files,
    Lienzo,
    Mission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum K {
    /// Carácter en minúsculas.
    Char(&'static str),
    Named(NamedKey),
}

/// Combinación de teclas. `Alt` nunca forma parte de un atajo: con `Alt` pulsada la tecla llega al programa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub key: K,
}

pub struct Entry {
    pub action: Action,
    pub label: &'static str,
    pub chords: &'static [Chord],
}

const fn ctrl(key: K) -> Chord {
    Chord { ctrl: true, shift: false, key }
}

const fn cs(key: K) -> Chord {
    Chord { ctrl: true, shift: true, key }
}

const fn ch(s: &'static str) -> K {
    K::Char(s)
}

const fn e(action: Action, label: &'static str, chords: &'static [Chord]) -> Entry {
    Entry { action, label, chords }
}

/// Una entrada por acción, en el orden de `Action`.
pub const ACTIONS: &[Entry] = &[
    e(Action::NewTab, "Pestaña nueva", &[cs(ch("t"))]),
    e(Action::ClosePane, "Cerrar panel", &[cs(ch("w"))]),
    e(Action::SplitVertical, "Dividir en vertical", &[cs(ch("d"))]),
    e(Action::SplitHorizontal, "Dividir en horizontal", &[cs(ch("e"))]),
    e(Action::FocusLeft, "Foco al panel de la izquierda", &[cs(K::Named(NamedKey::ArrowLeft))]),
    e(Action::FocusRight, "Foco al panel de la derecha", &[cs(K::Named(NamedKey::ArrowRight))]),
    e(Action::FocusUp, "Foco al panel de arriba", &[cs(K::Named(NamedKey::ArrowUp))]),
    e(Action::FocusDown, "Foco al panel de abajo", &[cs(K::Named(NamedKey::ArrowDown))]),
    e(Action::NextTab, "Pestaña siguiente", &[ctrl(K::Named(NamedKey::Tab))]),
    e(Action::PrevTab, "Pestaña anterior", &[cs(K::Named(NamedKey::Tab))]),
    e(Action::Copy, "Copiar", &[cs(ch("c"))]),
    e(Action::Paste, "Pegar", &[cs(ch("v"))]),
    e(Action::ToggleSidebar, "Mostrar u ocultar la barra lateral", &[cs(ch("b"))]),
    e(Action::Changes, "Cambios de la sesión", &[cs(ch("g"))]),
    e(Action::Conversation, "Conversación de la sesión", &[cs(ch("o"))]),
    e(Action::AgentMap, "Mapa de agentes", &[cs(ch("m"))]),
    e(Action::SearchSessions, "Buscar sesiones y conversaciones", &[ctrl(ch("k"))]),
    e(Action::FontBigger, "Letra más grande", &[ctrl(ch("=")), ctrl(ch("+")), cs(ch("+"))]),
    e(Action::FontSmaller, "Letra más pequeña", &[ctrl(ch("-"))]),
    e(Action::FontReset, "Tamaño de letra por defecto", &[ctrl(ch("0"))]),
    e(Action::NextWaiting, "Siguiente sesión que espera", &[cs(K::Named(NamedKey::Space))]),
    e(Action::Palette, "Paleta de órdenes", &[cs(ch("p"))]),
    e(Action::SearchHistory, "Buscar en el historial", &[cs(ch("f"))]),
    e(Action::Maximize, "Maximizar el panel", &[cs(ch("z"))]),
    e(Action::NewChat, "Chat nuevo con Claude", &[cs(ch("n"))]),
    // Sin atajo: no queda ninguno libre y natural (`Ctrl+Shift+N` es el de Claude). Sale en la paleta.
    e(Action::NewCodexChat, "Chat nuevo con Codex", &[]),
    e(Action::ToggleChat, "Cambiar el panel entre chat y consola", &[cs(ch("j"))]),
    // Sin atajo: se usa poco. Sale en la paleta solo con una sesión de Claude en el panel con foco.
    e(Action::Fork, "Bifurcar la sesión en un panel nuevo", &[]),
    e(Action::QuickCopy, "Copiar rápido", &[cs(ch("y"))]),
    e(Action::PrevPrompt, "Orden anterior de la shell", &[cs(K::Named(NamedKey::PageUp))]),
    e(Action::NextPrompt, "Orden siguiente de la shell", &[cs(K::Named(NamedKey::PageDown))]),
    e(Action::CopyOutput, "Copiar la salida de la última orden", &[cs(ch("s"))]),
    // Sin atajo: no queda ninguno libre y natural (`Ctrl+Shift+U` es la entrada Unicode de IBus y GTK).
    e(Action::Stats, "Estadísticas de uso", &[]),
    e(Action::QuickSelect, "Selección rápida: copiar o pegar URLs, rutas, hashes e IDs con el teclado", &[cs(ch("q"))]),
    // Sin atajo: es un interruptor que se toca poco. También es el botón «Seguir» de la cabecera del visor.
    e(Action::FollowAgent, "Seguir al agente: sí/no", &[]),
    // Sin atajo: también sale en el menú de la cabecera de cada proyecto con un `.toml` de tareas.
    e(Action::NewTask, "Nueva tarea en worktree", &[]),
    // Sin atajo: se usa poco. Crea `guardia.toml` con reglas de ejemplo comentadas y lo abre.
    e(Action::EditGuard, "Editar reglas de la guardia", &[]),
    // Sin atajo: se usan poco. La paleta cambia sus etiquetas: «Editar reglas (error en la línea N)», «Pausar reglas»
    // o «Reanudar reglas».
    e(Action::EditRules, "Editar reglas", &[]),
    e(Action::ToggleRules, "Pausar o reanudar reglas", &[]),
    // Sin atajo: se abre poco. Lo que Claude Code carga en cada petición, con sus tokens estimados.
    e(Action::Inventory, "Carga inicial de Claude", &[]),
    // Sin atajo, y solo con un chat de Claude con foco: abre el formulario de «Compactar…», que necesita otro clic.
    e(Action::Compact, "Compactar la sesión…", &[]),
    // Sin atajo: no queda ninguno libre y natural (`Ctrl+Shift+M` es el mapa de agentes; libres solo A, H, I, L, R y X).
    // También es el botón «Módulos» de la cabecera del visor.
    e(Action::Modules, "Módulos y recetas", &[]),
    // Sin atajo: se usa poco. Arranca el puente del móvil y enseña su URL; con el puente en marcha, la tarjeta de la URL
    // (con «Parar»). La paleta cambia la etiqueta según si corre.
    e(Action::PhoneBridge, "Puente del móvil", &[]),
    e(Action::Files, "Explorador de ficheros", &[cs(ch("x"))]),
    e(Action::Lienzo, "Lienzo: ver la web y señalar", &[cs(ch("l"))]),
    // Sin atajo, y solo con un chat de Claude con foco: es la misma tarjeta que abre la pastilla «sigue hasta que…».
    e(Action::Mission, "Misión: sigue hasta que…", &[]),
];

/// Acciones que en Windows todavía no funcionan: no salen en la paleta ni responden a su atajo (la tecla llega al
/// programa). Es la única lista; los botones fuera de la tabla preguntan a `available` o
/// `envs_available`. Diseño: «Funciones escondidas en Windows».
/// Hoy no hay ninguna: el puente del móvil, la última, funciona desde que hereda sus tuberías (`phone.rs`).
///
/// Funcionan también: la guardia (`EditGuard`: vigila las herramientas Bash y PowerShell de Claude Code), las tareas en worktree (`NewTask`: `git` sin ventana y las comprobaciones sin `nice`), los módulos y las
/// recetas (sus comandos van por `spawn_argv_env`; los bloques `pwsh` de una receta corren en PowerShell), «Copiar rápido» (`arboard`), las reglas (solo notifican o proponen mensajes), todo lo de Claude y los
/// saltos entre órdenes y «Copiar la salida» (`marks::PWSH_PROMPT` da a pwsh las marcas OSC 133).
pub fn hidden_on_windows(_: Action) -> bool {
    false
}

/// La acción funciona en este sistema. En Linux, siempre.
pub fn available(a: Action) -> bool {
    // «Sigue hasta que…» espera a su revisión: escondida, pero compilada y con sus tests.
    !(cfg!(windows) && hidden_on_windows(a)) && (a != Action::Mission || cfg!(test) || std::env::var_os("ARUSTY_MISION").is_some())
}

/// Codex (sesiones en la barra, lanzador «Codex», «Chat con Codex»): funciona en los dos sistemas, como `NewCodexChat`.
pub fn codex_available() -> bool {
    available(Action::NewCodexChat)
}

/// Entornos por pestaña y `aws sso login` (clic derecho en la pestaña, entradas de la paleta): funcionan en los dos
/// sistemas (`envs::login_argv` usa PowerShell en Windows).
pub fn envs_available() -> bool {
    true
}

/// La acción de una tecla con sus modificadores. `Alt` la descarta; `Ctrl` y `Shift` tienen que coincidir. Una acción
/// escondida (`available`) no responde.
pub fn from_key(key: &Key, mods: Mods) -> Option<Action> {
    if mods.alt {
        return None;
    }
    let lower = match key {
        Key::Character(c) => Some(c.to_lowercase()),
        _ => None,
    };
    ACTIONS.iter().find_map(|en| {
        en.chords
            .iter()
            .any(|c| {
                c.ctrl == mods.ctrl
                    && c.shift == mods.shift
                    && match (c.key, key) {
                        (K::Char(s), Key::Character(_)) => lower.as_deref() == Some(s),
                        (K::Named(n), Key::Named(k)) => n == *k,
                        _ => false,
                    }
            })
            .then_some(en.action)
    })
    .filter(|a| available(*a))
}

/// La acción de una tecla pulsada con el foco en un campo de texto de Arusty (búsqueda o paleta). `Copiar` y `Pegar`
/// quedan fuera: la tecla llega antes a egui y después `run_action` copia o pega en el campo, no en el panel.
pub fn from_key_in_field(key: &Key, mods: Mods) -> Option<Action> {
    from_key(key, mods).filter(|a| !matches!(a, Action::Copy | Action::Paste))
}

/// «Ctrl+Shift+T», «Ctrl+Tab», «Ctrl+Shift+flecha izquierda».
pub fn chord_text(c: &Chord) -> String {
    let mut s = String::from("Ctrl+");
    if c.shift {
        s.push_str("Shift+");
    }
    match c.key {
        K::Char(k) => s.push_str(&k.to_uppercase()),
        K::Named(NamedKey::Tab) => s.push_str("Tab"),
        K::Named(NamedKey::Space) => s.push_str("Espacio"),
        K::Named(NamedKey::ArrowLeft) => s.push_str("flecha izquierda"),
        K::Named(NamedKey::ArrowRight) => s.push_str("flecha derecha"),
        K::Named(NamedKey::ArrowUp) => s.push_str("flecha arriba"),
        K::Named(NamedKey::ArrowDown) => s.push_str("flecha abajo"),
        K::Named(NamedKey::PageUp) => s.push_str("RePág"),
        K::Named(NamedKey::PageDown) => s.push_str("AvPág"),
        K::Named(n) => s.push_str(&format!("{n:?}")),
    }
    s
}

/// Entradas cuya etiqueta contiene `query` (sin mayúsculas). La paleta no se lista a sí misma, ni las escondidas.
pub fn filter(query: &str) -> Vec<&'static Entry> {
    let q = fold(query);
    ACTIONS.iter().filter(|en| en.action != Action::Palette && available(en.action) && fold(en.label).contains(&q)).collect()
}

/// Minúsculas y sin tildes: la paleta encuentra «Módulo» escribiendo «modulo».
pub fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' => 'a',
            'é' | 'è' | 'ë' => 'e',
            'í' | 'ì' | 'ï' => 'i',
            'ó' | 'ò' | 'ö' => 'o',
            'ú' | 'ù' | 'ü' => 'u',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {

    #[test]
    fn la_paleta_no_mira_las_tildes() {
        assert_eq!(fold("Módulo: Canción"), "modulo: cancion");
        let list = vec![("Canción".to_string(), std::path::PathBuf::from("/x.toml"))];
        assert_eq!(crate::modules::filter(&list, "modulo").len(), 1);
        assert!(!filter("estadisticas").is_empty());
    }
    use super::*;

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn atajos_de_siempre_por_la_tabla() {
        let cs = Mods { ctrl: true, shift: true, alt: false };
        let c = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(from_key(&ch("T"), cs), Some(Action::NewTab), "con Shift winit da la mayúscula");
        assert_eq!(from_key(&ch("w"), cs), Some(Action::ClosePane));
        assert_eq!(from_key(&Key::Named(NamedKey::Tab), c), Some(Action::NextTab));
        assert_eq!(from_key(&Key::Named(NamedKey::Tab), cs), Some(Action::PrevTab));
        assert_eq!(from_key(&Key::Named(NamedKey::ArrowLeft), cs), Some(Action::FocusLeft));
        assert_eq!(from_key(&ch("k"), c), Some(Action::SearchSessions));
        assert_eq!(from_key(&ch("="), c), Some(Action::FontBigger));
        assert_eq!(from_key(&ch("+"), cs), Some(Action::FontBigger));
        assert_eq!(from_key(&ch("0"), c), Some(Action::FontReset));
    }

    #[test]
    fn chat_nuevo() {
        let cs = Mods { ctrl: true, shift: true, alt: false };
        assert_eq!(from_key(&ch("N"), cs), Some(Action::NewChat));
        assert_eq!(from_key(&ch("J"), cs), Some(Action::ToggleChat));
    }

    // En Windows las marcas están escondidas: `escondidas_en_windows`.
    #[cfg(unix)]
    #[test]
    fn marcas_de_la_shell() {
        let cs = Mods { ctrl: true, shift: true, alt: false };
        let s = Mods { shift: true, ..Mods::default() };
        assert_eq!(from_key(&Key::Named(NamedKey::PageUp), cs), Some(Action::PrevPrompt));
        assert_eq!(from_key(&Key::Named(NamedKey::PageDown), cs), Some(Action::NextPrompt));
        assert_eq!(from_key(&ch("S"), cs), Some(Action::CopyOutput));
        assert_eq!(from_key(&ch("Q"), cs), Some(Action::QuickSelect));
        assert_eq!(from_key(&ch("q"), Mods { ctrl: true, ..Mods::default() }), None, "Ctrl+Q llega al programa");
        assert_eq!(from_key(&Key::Named(NamedKey::PageUp), s), None, "Shift+RePág llega al programa");
        assert_eq!(chord_text(&ACTIONS.iter().find(|e| e.action == Action::PrevPrompt).unwrap().chords[0]), "Ctrl+Shift+RePág");
    }

    #[test]
    fn ctrl_espacio_sin_shift_llega_al_programa() {
        let cs = Mods { ctrl: true, shift: true, alt: false };
        let c = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(from_key(&Key::Named(NamedKey::Space), cs), Some(Action::NextWaiting));
        assert_eq!(from_key(&Key::Named(NamedKey::Space), c), None);
        assert_eq!(crate::input::encode_key(&Key::Named(NamedKey::Space), c, false), Some(vec![0]));
    }

    #[test]
    fn teclas_del_programa_no_son_atajos() {
        let c = Mods { ctrl: true, ..Mods::default() };
        for k in ["c", "v", "d", "z", "p", "f"] {
            assert_eq!(from_key(&ch(k), c), None, "Ctrl+{k} es del programa");
        }
        assert_eq!(from_key(&Key::Named(NamedKey::Escape), Mods::default()), None);
        let cas = Mods { ctrl: true, shift: true, alt: true };
        assert_eq!(from_key(&ch("t"), cas), None, "con Alt no es un atajo");
    }

    #[test]
    fn tabla_completa_y_sin_atajos_repetidos() {
        let mut seen = std::collections::HashSet::new();
        for e in ACTIONS {
            assert!(!e.label.is_empty(), "{:?}", e.action);
            assert!(!e.chords.is_empty() || matches!(e.action, Action::NewCodexChat | Action::Stats | Action::Fork | Action::FollowAgent | Action::NewTask | Action::EditGuard | Action::EditRules | Action::ToggleRules | Action::Inventory | Action::Compact | Action::Modules | Action::PhoneBridge | Action::Mission), "{:?} sin atajo", e.action);
            for c in e.chords {
                assert!(seen.insert(chord_text(c)), "atajo repetido: {}", chord_text(c));
            }
        }
        assert_eq!(
            chord_text(&ACTIONS.iter().find(|e| e.action == Action::NextWaiting).unwrap().chords[0]),
            "Ctrl+Shift+Espacio"
        );
    }

    #[test]
    fn una_entrada_por_accion_en_el_orden_del_enum() {
        use Action::*;
        let todas = [
            NewTab, ClosePane, SplitVertical, SplitHorizontal, FocusLeft, FocusRight, FocusUp, FocusDown, NextTab, PrevTab,
            Copy, Paste, ToggleSidebar, Changes, Conversation, AgentMap, SearchSessions, FontBigger, FontSmaller, FontReset, NextWaiting,
            Palette, SearchHistory, Maximize, NewChat, NewCodexChat, ToggleChat, Fork, QuickCopy, PrevPrompt, NextPrompt, CopyOutput, Stats,
            QuickSelect, FollowAgent, NewTask, EditGuard, EditRules, ToggleRules, Inventory, Compact, Modules, PhoneBridge,
            Files, Lienzo, Mission,
        ];
        assert_eq!(ACTIONS.iter().map(|e| e.action).collect::<Vec<_>>(), todas);
    }

    #[test]
    fn atajos_con_el_foco_en_un_campo() {
        let cs = Mods { ctrl: true, shift: true, alt: false };
        let c = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(from_key_in_field(&ch("P"), cs), Some(Action::Palette));
        assert_eq!(from_key_in_field(&ch("F"), cs), Some(Action::SearchHistory));
        assert_eq!(from_key_in_field(&ch("k"), c), Some(Action::SearchSessions));
        assert_eq!(from_key_in_field(&ch("C"), cs), None, "copiar es del campo");
        assert_eq!(from_key_in_field(&ch("V"), cs), None, "pegar es del campo");
        assert_eq!(from_key_in_field(&ch("p"), Mods::default()), None, "una letra se escribe");
        assert_eq!(from_key_in_field(&ch("c"), c), None, "Ctrl+C lo trata overlay_keeps");
    }

    #[test]
    fn escondidas_en_windows() {
        use Action::*;
        let escondidas: Vec<_> = ACTIONS.iter().map(|e| e.action).filter(|a| hidden_on_windows(*a)).collect();
        assert_eq!(escondidas, [], "en Windows funciona todo");
        assert!(available(EditGuard), "la guardia vigila Bash y PowerShell");
        assert!(available(NewTask), "las tareas en worktree funcionan en Windows");
        for a in [PhoneBridge, Modules, QuickCopy, EditRules, ToggleRules, NewChat, Stats, Copy, Paste, PrevPrompt, NextPrompt, CopyOutput] {
            assert!(!hidden_on_windows(a), "{a:?} funciona en Windows");
        }
        assert!(filter("").iter().any(|e| e.action == PhoneBridge), "el puente del móvil sale en la paleta");
        assert!(codex_available(), "Codex funciona en Windows");
        assert!(envs_available(), "los entornos funcionan en Windows");
        let cs = Mods { ctrl: true, shift: true, alt: false };
        assert_eq!(from_key(&Key::Named(NamedKey::PageUp), cs), Some(PrevPrompt));
        assert_eq!(from_key(&ch("S"), cs), Some(CopyOutput));
        assert_eq!(from_key(&ch("Y"), cs), Some(QuickCopy));
    }

    #[test]
    fn filtrar_por_etiqueta() {
        assert!(filter("").iter().all(|e| e.action != Action::Palette));
        assert_eq!(filter("MAXIM").iter().map(|e| e.action).collect::<Vec<_>>(), [Action::Maximize]);
        assert!(filter("zzz").is_empty());
    }
}
