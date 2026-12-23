//! Del teclado y el ratón de egui a los eventos que entiende el navegador (dominio `Input` de CDP). Sin GPU ni navegador.

use egui::{CursorIcon, Event, ImeEvent, Key, Modifiers, PointerButton, Pos2, Vec2};
use serde_json::{Value, json};

/// Lo que hay que hacer en la página con lo que se ha tecleado.
#[derive(Clone, Debug, PartialEq)]
pub enum Typed {
    /// Una orden de CDP con sus parámetros.
    Send(&'static str, Value),
    /// Copiar lo seleccionado en la página; con `true`, y quitarlo (cortar).
    Copy(bool),
    Paste(String),
}

fn modifiers(m: Modifiers) -> u32 {
    u32::from(m.alt) | u32::from(m.ctrl) << 1 | u32::from(m.mac_cmd) << 2 | u32::from(m.shift) << 3
}

/// `(key, code, keyCode)` de una tecla con nombre o de una de las que escriben (su `key` sale del texto).
fn named(k: Key) -> Option<(&'static str, &'static str, u32)> {
    Some(match k {
        Key::Enter => ("Enter", "Enter", 13),
        Key::Tab => ("Tab", "Tab", 9),
        Key::Backspace => ("Backspace", "Backspace", 8),
        Key::Escape => ("Escape", "Escape", 27),
        Key::Delete => ("Delete", "Delete", 46),
        Key::Insert => ("Insert", "Insert", 45),
        Key::Home => ("Home", "Home", 36),
        Key::End => ("End", "End", 35),
        Key::PageUp => ("PageUp", "PageUp", 33),
        Key::PageDown => ("PageDown", "PageDown", 34),
        Key::ArrowLeft => ("ArrowLeft", "ArrowLeft", 37),
        Key::ArrowUp => ("ArrowUp", "ArrowUp", 38),
        Key::ArrowRight => ("ArrowRight", "ArrowRight", 39),
        Key::ArrowDown => ("ArrowDown", "ArrowDown", 40),
        Key::Space => (" ", "Space", 32),
        Key::Minus => ("-", "Minus", 189),
        Key::Equals => ("=", "Equal", 187),
        Key::Plus => ("+", "Equal", 187),
        Key::Comma => (",", "Comma", 188),
        Key::Period => (".", "Period", 190),
        Key::Slash => ("/", "Slash", 191),
        Key::Backslash => ("\\", "Backslash", 220),
        Key::Semicolon => (";", "Semicolon", 186),
        Key::Colon => (":", "Semicolon", 186),
        Key::Quote => ("'", "Quote", 222),
        Key::Backtick => ("`", "Backquote", 192),
        Key::OpenBracket => ("[", "BracketLeft", 219),
        Key::CloseBracket => ("]", "BracketRight", 221),
        Key::ShiftLeft => ("Shift", "ShiftLeft", 16),
        Key::ShiftRight => ("Shift", "ShiftRight", 16),
        Key::ControlLeft => ("Control", "ControlLeft", 17),
        Key::ControlRight => ("Control", "ControlRight", 17),
        Key::AltLeft => ("Alt", "AltLeft", 18),
        Key::AltRight => ("AltGraph", "AltRight", 18),
        _ => return None,
    })
}

/// `key`, `code` y `keyCode` de `key`; `code` es la tecla física si se sabe.
fn code(key: Key, physical: Option<Key>) -> (String, String, u32) {
    let one = |k: Key| {
        let n = k.name();
        if let Some((key, code, vk)) = named(k) {
            return (key.to_string(), code.to_string(), vk);
        }
        match n.as_bytes() {
            [c @ b'A'..=b'Z'] => (n.to_lowercase(), format!("Key{n}"), u32::from(*c)),
            [c @ b'0'..=b'9'] => (n.to_string(), format!("Digit{n}"), u32::from(*c)),
            // F1 a F24.
            [b'F', rest @ ..] => (n.to_string(), n.to_string(), std::str::from_utf8(rest).ok().and_then(|d| d.parse::<u32>().ok()).map_or(0, |d| 111 + d)),
            _ => (n.to_string(), n.to_string(), 0),
        }
    };
    let (name, own, vk) = one(key);
    (name, physical.map_or(own, |p| one(p).1), vk)
}

/// Lo que se ha tecleado en este frame, en orden. Una tecla que escribe llega como `Key` y, detrás, su `Text`; una tecla muerta
/// y las compuestas, como un `Text` con la letra ya hecha.
pub fn typed(events: &[Event]) -> Vec<Typed> {
    let mut out = vec![];
    let mut events = events.iter().peekable();
    while let Some(e) = events.next() {
        match e {
            Event::Key { key, physical_key, pressed, repeat, modifiers: m } => {
                let (mut name, code, vk) = code(*key, *physical_key);
                let mut p = json!({ "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers(*m) });
                if !pressed {
                    (p["type"], p["key"]) = ("keyUp".into(), name.into());
                    out.push(Typed::Send("Input.dispatchKeyEvent", p));
                    continue;
                }
                let text = match events.peek() {
                    Some(Event::Text(t)) => {
                        let t = t.clone();
                        events.next();
                        name.clone_from(&t);
                        Some(t)
                    }
                    _ if *key == Key::Enter && !m.ctrl && !m.alt => Some("\r".into()),
                    _ => None,
                };
                (p["key"], p["autoRepeat"]) = (name.into(), (*repeat).into());
                p["type"] = if text.is_some() { "keyDown" } else { "rawKeyDown" }.into();
                if let Some(t) = text {
                    p["text"] = t.into();
                }
                out.push(Typed::Send("Input.dispatchKeyEvent", p));
            }
            Event::Text(t) | Event::Ime(ImeEvent::Commit(t)) if !t.is_empty() => out.push(Typed::Send("Input.insertText", json!({ "text": t }))),
            Event::Copy => out.push(Typed::Copy(false)),
            Event::Cut => out.push(Typed::Copy(true)),
            Event::Paste(t) => out.push(Typed::Paste(t.clone())),
            _ => {}
        }
    }
    out
}

/// Un evento de ratón en `at` (puntos CSS). `held`: el botón que sigue pulsado; `clicks`: 2 en un doble clic.
pub fn mouse(kind: &str, at: Pos2, button: Option<PointerButton>, held: Option<PointerButton>, clicks: u32, m: Modifiers) -> Value {
    let name = |b: Option<PointerButton>| match b {
        Some(PointerButton::Primary) => "left",
        Some(PointerButton::Secondary) => "right",
        Some(PointerButton::Middle) => "middle",
        _ => "none",
    };
    let bits = match held {
        Some(PointerButton::Primary) => 1,
        Some(PointerButton::Secondary) => 2,
        Some(PointerButton::Middle) => 4,
        _ => 0,
    };
    json!({ "type": kind, "x": at.x, "y": at.y, "button": name(button.or(held)), "buttons": bits, "clickCount": clicks, "modifiers": modifiers(m) })
}

/// Un paso de rueda. egui cuenta hacia dónde se mueve el contenido; el navegador, hacia dónde se desplaza la página.
pub fn wheel(at: Pos2, delta: Vec2, m: Modifiers) -> Value {
    json!({ "type": "mouseWheel", "x": at.x, "y": at.y, "deltaX": -delta.x, "deltaY": -delta.y, "modifiers": modifiers(m) })
}

/// El cursor de egui para el `cursor` de CSS.
pub fn cursor(css: &str) -> CursorIcon {
    match css {
        "pointer" => CursorIcon::PointingHand,
        "text" => CursorIcon::Text,
        "vertical-text" => CursorIcon::VerticalText,
        "wait" => CursorIcon::Wait,
        "progress" => CursorIcon::Progress,
        "help" => CursorIcon::Help,
        "crosshair" => CursorIcon::Crosshair,
        "cell" => CursorIcon::Cell,
        "move" => CursorIcon::Move,
        "all-scroll" => CursorIcon::AllScroll,
        "grab" => CursorIcon::Grab,
        "grabbing" => CursorIcon::Grabbing,
        "copy" => CursorIcon::Copy,
        "alias" => CursorIcon::Alias,
        "context-menu" => CursorIcon::ContextMenu,
        "no-drop" => CursorIcon::NoDrop,
        "not-allowed" => CursorIcon::NotAllowed,
        "zoom-in" => CursorIcon::ZoomIn,
        "zoom-out" => CursorIcon::ZoomOut,
        "col-resize" => CursorIcon::ResizeColumn,
        "row-resize" => CursorIcon::ResizeRow,
        "ew-resize" | "e-resize" | "w-resize" => CursorIcon::ResizeHorizontal,
        "ns-resize" | "n-resize" | "s-resize" => CursorIcon::ResizeVertical,
        "nesw-resize" | "ne-resize" | "sw-resize" => CursorIcon::ResizeNeSw,
        "nwse-resize" | "nw-resize" | "se-resize" => CursorIcon::ResizeNwSe,
        "none" => CursorIcon::None,
        _ => CursorIcon::Default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: Key, physical: Option<Key>, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: physical, pressed, repeat: false, modifiers }
    }

    fn sent(e: &[Event]) -> Vec<(String, String, String, String)> {
        let s = |v: &Value| v.as_str().unwrap_or("-").to_string();
        typed(e).into_iter().map(|t| if let Typed::Send(_, p) = t { (s(&p["type"]), s(&p["key"]), s(&p["code"]), s(&p["text"])) } else { panic!("{t:?}") }).collect()
    }

    #[test]
    fn letras_tildes_y_teclas_muertas() {
        let no = Modifiers::NONE;
        let t = |s: &str| Event::Text(s.into());
        let own = |a: &str, b: &str, c: &str, d: &str| (a.to_string(), b.to_string(), c.to_string(), d.to_string());
        assert_eq!(sent(&[key(Key::A, Some(Key::A), true, no), t("a"), key(Key::A, Some(Key::A), false, no)]), [own("keyDown", "a", "KeyA", "a"), own("keyUp", "a", "KeyA", "-")]);
        // Tecla muerta y después la vocal: egui-winit da la tecla física y la letra ya compuesta.
        assert_eq!(sent(&[key(Key::A, Some(Key::A), true, no), t("á")]), [own("keyDown", "á", "KeyA", "á")]);
        assert_eq!(sent(&[key(Key::Semicolon, Some(Key::Semicolon), true, no), t("ñ")]), [own("keyDown", "ñ", "Semicolon", "ñ")]);
        assert_eq!(sent(&[key(Key::Num2, Some(Key::Num2), true, no), t("@")]), [own("keyDown", "@", "Digit2", "@")], "AltGr");
        // Una letra que llega sola, sin tecla.
        assert_eq!(typed(&[t("ü")]), [Typed::Send("Input.insertText", json!({ "text": "ü" }))]);
    }

    #[test]
    fn teclas_con_nombre_y_combinaciones() {
        let ctrl = Modifiers { ctrl: true, command: true, ..Default::default() };
        assert_eq!(sent(&[key(Key::Enter, None, true, Modifiers::NONE)])[0].3, "\r");
        assert_eq!(sent(&[key(Key::Tab, None, true, Modifiers::NONE)])[0].0, "rawKeyDown");
        let Typed::Send(_, p) = &typed(&[key(Key::A, Some(Key::A), true, ctrl)])[0] else { panic!() };
        assert_eq!((p["type"].as_str(), p["key"].as_str(), p["modifiers"].as_u64(), p["windowsVirtualKeyCode"].as_u64()), (Some("rawKeyDown"), Some("a"), Some(2), Some(65)));
        assert_eq!(code(Key::F5, None), ("F5".into(), "F5".into(), 116));
        assert_eq!(typed(&[Event::Copy, Event::Cut, Event::Paste("x".into())]), [Typed::Copy(false), Typed::Copy(true), Typed::Paste("x".into())]);
    }

    #[test]
    fn raton() {
        let p = mouse("mouseMoved", Pos2::new(3.0, 4.5), None, Some(PointerButton::Primary), 0, Modifiers::SHIFT);
        assert_eq!((p["button"].as_str(), p["buttons"].as_u64(), p["y"].as_f64(), p["modifiers"].as_u64()), (Some("left"), Some(1), Some(4.5), Some(8)));
        assert_eq!(wheel(Pos2::ZERO, Vec2::new(0.0, -40.0), Modifiers::NONE)["deltaY"], 40.0);
        assert_eq!((cursor("pointer"), cursor("url(x.png), auto")), (CursorIcon::PointingHand, CursorIcon::Default));
    }
}
