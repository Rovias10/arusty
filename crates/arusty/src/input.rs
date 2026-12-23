//! Teclas, pegado y ficheros soltados → bytes para el PTY, con las secuencias de xterm.
//! Los atajos propios de Arusty se filtran antes, en `app`.

use std::path::Path;
use winit::keyboard::{Key, NamedKey};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    /// Parámetro de modificadores de xterm: 1 + shift + 2·alt + 4·ctrl.
    fn xterm(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8
    }
}

/// Cómo afecta una tecla al estado en vivo de la sesión del panel. Solo observa: los bytes los da `encode_key`.
pub fn live_key(key: &Key, mods: Mods) -> Option<crate::live::LiveKey> {
    use crate::live::LiveKey;
    match key {
        Key::Named(NamedKey::Escape) if !mods.ctrl && !mods.alt && !mods.shift => Some(LiveKey::Interrupt),
        Key::Named(NamedKey::Enter) if !mods.ctrl && !mods.alt && !mods.shift => Some(LiveKey::Answer),
        Key::Character(_) if !mods.ctrl && !mods.alt => Some(LiveKey::Answer),
        _ => None,
    }
}

/// `None` si la tecla no produce bytes (modificadores sueltos, teclas multimedia…).
/// `app_cursor`: el proceso activó el modo de cursor de aplicación (DECCKM).
pub fn encode_key(key: &Key, mods: Mods, app_cursor: bool) -> Option<Vec<u8>> {
    let m = mods.xterm();
    // Flechas, Inicio y Fin: `ESC [ <c>`, `ESC O <c>` en modo aplicación, `ESC [ 1 ; <m> <c>` con modificadores.
    let cursor = |c: char| {
        Some(match (m, app_cursor) {
            (1, false) => format!("\x1b[{c}"),
            (1, true) => format!("\x1bO{c}"),
            _ => format!("\x1b[1;{m}{c}"),
        }
        .into_bytes())
    };
    // Teclas con tilde: `ESC [ <n> ~` o `ESC [ <n> ; <m> ~`.
    let tilde = |n: u8| Some(if m == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{m}~") }.into_bytes());
    let ss3 = |c: char| Some(if m == 1 { format!("\x1bO{c}") } else { format!("\x1b[1;{m}{c}") }.into_bytes());
    let alt_prefix = |bytes: &[u8]| if mods.alt { [&[0x1b], bytes].concat() } else { bytes.to_vec() };

    match key {
        Key::Named(named) => match named {
            NamedKey::Enter if mods.shift || mods.alt => Some(b"\x1b\r".to_vec()),
            NamedKey::Enter => Some(b"\r".to_vec()),
            NamedKey::Backspace if mods.ctrl => Some(vec![0x08]),
            NamedKey::Backspace => Some(alt_prefix(&[0x7f])),
            NamedKey::Tab if mods.shift => Some(b"\x1b[Z".to_vec()),
            NamedKey::Tab => Some(alt_prefix(b"\t")),
            NamedKey::Escape => Some(vec![0x1b]),
            NamedKey::Space if mods.ctrl => Some(vec![0]),
            NamedKey::Space => Some(alt_prefix(b" ")),
            NamedKey::ArrowUp => cursor('A'),
            NamedKey::ArrowDown => cursor('B'),
            NamedKey::ArrowRight => cursor('C'),
            NamedKey::ArrowLeft => cursor('D'),
            NamedKey::Home => cursor('H'),
            NamedKey::End => cursor('F'),
            NamedKey::Insert => tilde(2),
            NamedKey::Delete => tilde(3),
            NamedKey::PageUp => tilde(5),
            NamedKey::PageDown => tilde(6),
            NamedKey::F1 => ss3('P'),
            NamedKey::F2 => ss3('Q'),
            NamedKey::F3 => ss3('R'),
            NamedKey::F4 => ss3('S'),
            NamedKey::F5 => tilde(15),
            NamedKey::F6 => tilde(17),
            NamedKey::F7 => tilde(18),
            NamedKey::F8 => tilde(19),
            NamedKey::F9 => tilde(20),
            NamedKey::F10 => tilde(21),
            NamedKey::F11 => tilde(23),
            NamedKey::F12 => tilde(24),
            _ => None,
        },
        Key::Character(s) => {
            let mut chars = s.chars();
            if mods.ctrl
                && let (Some(c), None) = (chars.next(), chars.next())
            {
                let code = match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => c as u8 & 0x1f,
                    '@' | '2' | ' ' => 0,
                    '[' | '3' => 0x1b,
                    '\\' | '4' => 0x1c,
                    ']' | '5' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '7' | '-' => 0x1f,
                    '?' | '8' => 0x7f,
                    _ => return Some(alt_prefix(s.as_bytes())),
                };
                return Some(alt_prefix(&[code]));
            }
            Some(alt_prefix(s.as_bytes()))
        }
        _ => None,
    }
}

/// Texto pegado. Con bracketed paste se envuelve y se quitan todos los ESC y CSI de 8 bits (`\u{9b}`),
/// como hacen xterm y alacritty: así el texto no puede cerrar el pegado ni siquiera anidando `\x1b[201~`.
/// Sin bracketed paste, los saltos de línea pasan a `\r`, como si se pulsara Enter.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let clean: String = text.chars().filter(|&c| c != '\x1b' && c != '\u{9b}').collect();
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Ruta de un fichero soltado en un panel, entre comillas simples y con un espacio detrás.
/// Claude Code adjunta una imagen cuando recibe su ruta. Se quitan los caracteres de control del nombre:
/// un salto de línea en el nombre de un fichero ejecutaría el resto como un comando.
pub fn dropped_path(path: &Path) -> String {
    let clean: String = path.to_string_lossy().chars().filter(|c| !c.is_control()).collect();
    format!("'{}' ", clean.replace('\'', r"'\''"))
}

/// Botones de la rueda en el protocolo de ratón de xterm.
pub const WHEEL_UP: u8 = 64;
pub const WHEEL_DOWN: u8 = 65;

/// Evento de ratón en formato SGR (`ESC [ < b ; col ; fila M/m`), con columna y fila desde 0.
pub fn sgr_mouse(button: u8, col: u16, row: u16, pressed: bool) -> Vec<u8> {
    format!("\x1b[<{button};{};{}{}", col + 1, row + 1, if pressed { 'M' } else { 'm' }).into_bytes()
}

/// Tamaño máximo de un texto que un proceso puede copiar al portapapeles con OSC 52.
pub const OSC52_MAX_BYTES: usize = 1 << 20;

/// Un proceso solo puede escribir en el portapapeles (OSC 52) si es el panel con foco, la ventana está
/// activa y el texto no pasa de `OSC52_MAX_BYTES`. Así un panel en segundo plano no cambia lo que vas a pegar.
pub fn accept_osc52(from: u64, focused_pane: Option<u64>, window_focused: bool, len: usize) -> bool {
    focused_pane == Some(from) && window_focused && len <= OSC52_MAX_BYTES
}

/// Qué enseña el visor, para saber qué teclas son suyas.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Keeps {
    /// Algo que solo se desplaza.
    Text,
    /// Los cambios agrupados: `J` y `K` pasan de grupo.
    Groups,
    /// Una carpeta: escribir filtra, Enter abre y Retroceso borra o sube. `Esc` se queda solo si hay un filtro que quitar.
    Folder { filtering: bool },
    /// Un fichero: `Ctrl+F` busca.
    File,
    /// Un recorrido: `Enter` y `J`, la parada siguiente; `K`, la anterior; `Esc` sale.
    Tour,
    /// Una imagen: `+`, `-`, `0` y `1` cambian su tamaño.
    Image,
}

/// Con el foco en el visor, las teclas que se quedan en él: flechas, RePág/AvPág, Inicio/Fin, copiar
/// (`Ctrl+Shift+C`, y `Ctrl+C` si hay texto seleccionado: `selection`) y los modificadores sueltos,
/// que se pulsan antes que la tecla. Las demás (`Esc`, `Tab`, letras, `Ctrl+C` sin selección) le quitan
/// el foco al visor y van al panel con foco: así `Esc` y `Ctrl+C` siguen parando al agente.
/// `kind` dice qué se ve: algunos modos usan más teclas (`Keeps`).
pub fn viewer_keeps(key: &Key, mods: Mods, selection: bool, kind: Keeps) -> bool {
    use NamedKey::*;
    match key {
        Key::Named(Escape) => matches!(kind, Keeps::Folder { filtering: true } | Keeps::Tour),
        Key::Named(Enter) if kind == Keeps::Tour => !mods.ctrl && !mods.alt,
        // En una carpeta, escribir filtra: es la única forma de llegar a un fichero sin el ratón.
        Key::Named(Enter | Backspace | Space) if matches!(kind, Keeps::Folder { .. }) => !mods.ctrl,
        Key::Character(_) if matches!(kind, Keeps::Folder { .. }) && !mods.ctrl && !mods.alt => true,
        Key::Character(c) if matches!(kind, Keeps::File | Keeps::Tour) && mods.ctrl && !mods.shift && !mods.alt && c.eq_ignore_ascii_case("f") => true,
        Key::Character(c) if kind == Keeps::Image && !mods.ctrl && !mods.alt && matches!(c.as_str(), "+" | "-" | "=" | "0" | "1") => true,
        Key::Named(n) => matches!(
            n,
            ArrowUp | ArrowDown | ArrowLeft | ArrowRight | PageUp | PageDown | Home | End | Control | Shift | Alt | AltGraph | Super
        ),
        Key::Character(c) if matches!(kind, Keeps::Groups | Keeps::Tour) && !mods.ctrl && !mods.alt && (c.eq_ignore_ascii_case("j") || c.eq_ignore_ascii_case("k")) => true,
        Key::Character(c) => mods.ctrl && !mods.alt && c.eq_ignore_ascii_case("c") && (mods.shift || selection),
        _ => false,
    }
}

/// Con la barra de búsqueda o la paleta enfocadas, las teclas que se quedan en ellas: todas menos
/// `Ctrl+C` sin `Shift`, que las cierra y llega al programa del panel en el mismo evento (el programa
/// sigue pudiendo parar con `Ctrl+C`). `Esc` lo trata la barra o la paleta: la cierra y no llega.
pub fn overlay_keeps(key: &Key, mods: Mods) -> bool {
    !is_ctrl_c(key, mods)
}

/// `Ctrl+C` sin `Shift` ni `Alt`: la interrupción que llega al programa del panel.
pub fn is_ctrl_c(key: &Key, mods: Mods) -> bool {
    mods.ctrl && !mods.shift && !mods.alt && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("c"))
}

/// `Ctrl+C` en un panel sin terminal (módulo o receta: `egui_pane`) con texto seleccionado (`selection`) lo copia,
/// como `Ctrl+Shift+C`. Sin selección no hace nada: el panel no tiene programa al que llegar.
pub fn egui_pane_copies(key: &Key, mods: Mods, egui_pane: bool, selection: bool) -> bool {
    egui_pane && selection && is_ctrl_c(key, mods)
}

/// Respuesta de una ventana de confirmación a una tecla: `Esc` cancela, Enter acepta y el resto no hace nada.
pub fn confirm_key(key: &Key) -> Option<bool> {
    match key {
        Key::Named(NamedKey::Escape) => Some(false),
        Key::Named(NamedKey::Enter) => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use winit::keyboard::{Key, NamedKey};

    #[test]
    fn teclas_de_una_confirmacion() {
        assert_eq!(confirm_key(&Key::Named(NamedKey::Escape)), Some(false));
        assert_eq!(confirm_key(&Key::Named(NamedKey::Enter)), Some(true));
        assert_eq!(confirm_key(&Key::Character("a".into())), None);
    }

    const NONE: Mods = Mods { ctrl: false, shift: false, alt: false };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const SHIFT: Mods = Mods { shift: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    fn enc(key: Key, mods: Mods) -> Vec<u8> {
        encode_key(&key, mods, false).unwrap()
    }

    #[test]
    fn teclas_que_cambian_el_estado() {
        use crate::live::LiveKey;
        assert_eq!(live_key(&Key::Named(NamedKey::Escape), NONE), Some(LiveKey::Interrupt));
        assert_eq!(live_key(&Key::Named(NamedKey::Enter), NONE), Some(LiveKey::Answer));
        assert_eq!(live_key(&ch("1"), NONE), Some(LiveKey::Answer));
        assert_eq!(live_key(&Key::Named(NamedKey::Enter), SHIFT), None, "Shift+Enter inserta un salto de línea");
        assert_eq!(live_key(&Key::Named(NamedKey::Enter), ALT), None, "Alt+Enter inserta un salto de línea");
        for k in [NamedKey::ArrowUp, NamedKey::ArrowDown, NamedKey::Tab, NamedKey::Shift, NamedKey::Control, NamedKey::PageDown] {
            assert_eq!(live_key(&Key::Named(k), NONE), None, "{k:?} solo navega");
        }
        assert_eq!(live_key(&ch("c"), CTRL), None, "Ctrl+C: lo resuelve el transcript");
    }

    #[test]
    fn teclas_de_control() {
        assert_eq!(enc(ch("v"), CTRL), [0x16], "Ctrl+V llega a Claude Code para pegar imágenes");
        assert_eq!(enc(ch("c"), CTRL), [0x03]);
        assert_eq!(enc(ch("C"), CTRL), [0x03]);
        assert_eq!(enc(Key::Named(NamedKey::Enter), SHIFT), b"\x1b\r");
        assert_eq!(enc(Key::Named(NamedKey::Enter), NONE), b"\r");
        assert_eq!(enc(Key::Named(NamedKey::Backspace), NONE), [0x7f]);
        assert_eq!(enc(Key::Named(NamedKey::Tab), NONE), b"\t");
        assert_eq!(enc(Key::Named(NamedKey::Tab), SHIFT), b"\x1b[Z");
        assert_eq!(enc(Key::Named(NamedKey::Escape), NONE), [0x1b]);
        assert_eq!(enc(Key::Named(NamedKey::Space), NONE), b" ");
        assert_eq!(enc(Key::Named(NamedKey::Space), CTRL), [0]);
    }

    #[test]
    fn flechas_normal_y_aplicacion() {
        assert_eq!(enc(Key::Named(NamedKey::ArrowUp), NONE), b"\x1b[A");
        assert_eq!(encode_key(&Key::Named(NamedKey::ArrowUp), NONE, true).unwrap(), b"\x1bOA");
        assert_eq!(enc(Key::Named(NamedKey::ArrowLeft), NONE), b"\x1b[D");
        assert_eq!(enc(Key::Named(NamedKey::Home), NONE), b"\x1b[H");
        assert_eq!(enc(Key::Named(NamedKey::End), NONE), b"\x1b[F");
    }

    #[test]
    fn modificadores_en_teclas_especiales() {
        assert_eq!(enc(Key::Named(NamedKey::ArrowRight), CTRL), b"\x1b[1;5C");
        assert_eq!(enc(Key::Named(NamedKey::ArrowUp), SHIFT), b"\x1b[1;2A");
        assert_eq!(enc(Key::Named(NamedKey::Delete), NONE), b"\x1b[3~");
        assert_eq!(enc(Key::Named(NamedKey::Delete), CTRL), b"\x1b[3;5~");
        assert_eq!(enc(Key::Named(NamedKey::PageUp), NONE), b"\x1b[5~");
        assert_eq!(enc(Key::Named(NamedKey::PageDown), NONE), b"\x1b[6~");
        assert_eq!(enc(Key::Named(NamedKey::Insert), NONE), b"\x1b[2~");
    }

    #[test]
    fn teclas_de_funcion() {
        assert_eq!(enc(Key::Named(NamedKey::F1), NONE), b"\x1bOP");
        assert_eq!(enc(Key::Named(NamedKey::F4), NONE), b"\x1bOS");
        assert_eq!(enc(Key::Named(NamedKey::F5), NONE), b"\x1b[15~");
        assert_eq!(enc(Key::Named(NamedKey::F12), NONE), b"\x1b[24~");
        assert_eq!(enc(Key::Named(NamedKey::F1), SHIFT), b"\x1b[1;2P");
        assert_eq!(enc(Key::Named(NamedKey::F5), CTRL), b"\x1b[15;5~");
    }

    #[test]
    fn alt_y_texto() {
        assert_eq!(enc(ch("b"), ALT), b"\x1bb");
        assert_eq!(enc(ch("ñ"), NONE), "ñ".as_bytes());
        assert_eq!(enc(ch("é"), NONE), "é".as_bytes());
        assert_eq!(encode_key(&Key::Named(NamedKey::Shift), SHIFT, false), None);
    }

    #[test]
    fn pegado() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~x[201~y\x1b[201~", "el texto pegado no puede cerrar el bracketed paste");
    }

    #[test]
    fn pegado_no_se_puede_cerrar_anidando() {
        let out = paste_bytes("x\x1b[20\x1b[201~1~; rm -rf ~\r", true);
        let inner = &out[6..out.len() - 6];
        assert!(!inner.contains(&0x1b), "{:?}", String::from_utf8_lossy(&out));
        assert!(!String::from_utf8_lossy(&paste_bytes("a\u{9b}201~b", true)).contains('\u{9b}'), "C1 CSI también se quita");
    }

    #[test]
    fn ruta_soltada_sin_controles() {
        assert_eq!(dropped_path(Path::new("/tmp/a\nrm -rf ~\r.png")), "'/tmp/arm -rf ~.png' ");
        assert_eq!(dropped_path(Path::new("/tmp/b\x1b[0m\u{9b}.png")), "'/tmp/b[0m.png' ");
    }

    #[test]
    fn raton_sgr() {
        assert_eq!(sgr_mouse(0, 0, 0, true), b"\x1b[<0;1;1M");
        assert_eq!(sgr_mouse(0, 9, 4, false), b"\x1b[<0;10;5m");
        assert_eq!(sgr_mouse(WHEEL_UP, 2, 3, true), b"\x1b[<64;3;4M");
        assert_eq!(sgr_mouse(WHEEL_DOWN, 2, 3, true), b"\x1b[<65;3;4M");
    }

    #[test]
    fn osc52_solo_del_panel_con_foco() {
        assert!(accept_osc52(3, Some(3), true, 10));
        assert!(!accept_osc52(3, Some(4), true, 10), "otro panel no puede escribir en el portapapeles");
        assert!(!accept_osc52(3, Some(3), false, 10), "con la ventana sin foco, tampoco");
        assert!(!accept_osc52(3, Some(3), true, OSC52_MAX_BYTES + 1));
    }

    #[test]
    fn ruta_soltada() {
        assert_eq!(dropped_path(Path::new("/tmp/mi captura.png")), "'/tmp/mi captura.png' ");
        assert_eq!(dropped_path(Path::new("/tmp/it's.png")), r"'/tmp/it'\''s.png' ");
    }

    #[test]
    fn teclas_que_se_quedan_en_el_visor() {
        let ch = |c: &str| Key::Character(c.into());
        for k in [NamedKey::ArrowUp, NamedKey::PageDown, NamedKey::Home, NamedKey::End, NamedKey::Control, NamedKey::Shift] {
            assert!(viewer_keeps(&Key::Named(k), NONE, false, Keeps::Text), "{k:?}");
        }
        assert!(viewer_keeps(&ch("c"), CTRL, true, Keeps::Text), "Ctrl+C con selección la copia");
        assert!(!viewer_keeps(&ch("c"), CTRL, false, Keeps::Text), "Ctrl+C sin selección va al agente");
        assert!(viewer_keeps(&ch("C"), Mods { shift: true, ..CTRL }, false, Keeps::Text), "Ctrl+Shift+C copia siempre");
    }

    /// En una carpeta, escribir filtra. `Esc` sin nada escrito vuelve al panel, y `Ctrl+C` sigue parando al agente.
    #[test]
    fn en_una_carpeta_se_escribe_y_en_un_fichero_no() {
        let folder = |filtering| Keeps::Folder { filtering };
        assert!(viewer_keeps(&ch("a"), NONE, false, folder(false)) && viewer_keeps(&Key::Named(NamedKey::Enter), NONE, false, folder(false)));
        assert!(viewer_keeps(&Key::Named(NamedKey::Escape), NONE, false, folder(true)));
        assert!(!viewer_keeps(&Key::Named(NamedKey::Escape), NONE, false, folder(false)));
        assert!(!viewer_keeps(&ch("c"), CTRL, false, folder(true)));
        assert!(viewer_keeps(&ch("f"), CTRL, false, Keeps::File) && !viewer_keeps(&ch("f"), CTRL, false, Keeps::Text));
        assert!(viewer_keeps(&ch("+"), NONE, false, Keeps::Image) && !viewer_keeps(&ch("a"), NONE, false, Keeps::Image));
    }

    #[test]
    fn ctrl_c_copia_en_un_panel_de_egui_con_seleccion() {
        assert!(egui_pane_copies(&ch("c"), CTRL, true, true), "módulo o receta con texto seleccionado: copia");
        assert!(!egui_pane_copies(&ch("c"), CTRL, true, false), "sin selección no copia");
        assert!(!egui_pane_copies(&ch("c"), CTRL, false, true), "en una consola, Ctrl+C va al programa");
        assert!(!egui_pane_copies(&ch("c"), NONE, true, true), "una «c» suelta no copia");
        for k in [NamedKey::Escape, NamedKey::Tab, NamedKey::Enter, NamedKey::Backspace] {
            assert!(!viewer_keeps(&Key::Named(k), NONE, true, Keeps::File), "{k:?} va al panel");
        }
        assert!(!viewer_keeps(&ch("c"), NONE, true, Keeps::File), "una letra va al panel");
        assert!(!viewer_keeps(&ch("d"), CTRL, true, Keeps::Text));
        assert!(viewer_keeps(&ch("j"), NONE, false, Keeps::Groups) && viewer_keeps(&ch("K"), NONE, false, Keeps::Groups), "J y K pasan de grupo");
        let tour = |k: Key| viewer_keeps(&k, NONE, false, Keeps::Tour);
        assert!(tour(Key::Named(NamedKey::Enter)) && tour(Key::Named(NamedKey::Escape)) && tour(ch("j")) && tour(ch("K")) && !tour(ch("a")) && !tour(Key::Named(NamedKey::Tab)), "un recorrido");
        assert!(!viewer_keeps(&ch("j"), NONE, false, Keeps::Text) && !viewer_keeps(&ch("j"), CTRL, false, Keeps::Groups), "sin grupos o con Ctrl van al panel");
        assert!(!viewer_keeps(&ch("c"), Mods { alt: true, ..CTRL }, true, Keeps::Text));
    }

    #[test]
    fn ctrl_c_sale_de_la_barra() {
        assert!(!overlay_keeps(&ch("c"), CTRL), "Ctrl+C va al programa");
        assert!(overlay_keeps(&ch("c"), Mods { ctrl: true, shift: true, alt: false }));
        assert!(overlay_keeps(&Key::Named(NamedKey::Escape), NONE), "Esc lo trata la barra: la cierra");
        assert!(overlay_keeps(&ch("a"), NONE));
    }
}
