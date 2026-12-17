//! Trae la ventana al frente en Wayland con un token de xdg-activation (el de `notify-send
//! --activation-token-fd`). `Window::focus_window` de winit 0.30 no hace nada en Wayland.

use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

struct Estado;

impl Dispatch<WlRegistry, GlobalListContents> for Estado {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

wayland_client::delegate_noop!(Estado: XdgActivationV1);

/// Pide al compositor que active `window` con `token`. Error si la ventana no es de Wayland o si el
/// compositor no ofrece `xdg_activation_v1`.
pub fn activate(window: &Window, token: &str) -> Result<(), String> {
    let display = match window.display_handle().map_err(|e| e.to_string())?.as_raw() {
        RawDisplayHandle::Wayland(h) => h.display,
        _ => return Err("la ventana no es de Wayland".into()),
    };
    let surface = match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
        RawWindowHandle::Wayland(h) => h.surface,
        _ => return Err("la ventana no es de Wayland".into()),
    };
    // SAFETY: el `wl_display` vive tanto como `window`, que sobrevive a esta llamada. El `Backend` es
    // «invitado»: al soltarse no cierra la conexión, solo destruye su cola y los objetos que creó aquí.
    let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.as_ptr().cast()) });
    let (globals, queue) = registry_queue_init::<Estado>(&conn).map_err(|e| e.to_string())?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).map_err(|e| e.to_string())?;
    // SAFETY: el `wl_surface` es el de `window` y vive tanto como ella; solo se usa dentro de esta llamada.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let surface = WlSurface::from_id(&conn, id).map_err(|e| e.to_string())?;
    activation.activate(token.to_string(), &surface);
    activation.destroy();
    conn.flush().map_err(|e| e.to_string())
}
