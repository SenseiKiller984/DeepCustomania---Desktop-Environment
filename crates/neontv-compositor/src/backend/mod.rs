//! Output backends.
//!
//! * `headless`: software rendering (pixman) into memory, for tests, CI and
//!   screenshots; no input devices (drive it over IPC).
//! * `winit`: a window inside an existing Wayland/X11 session (development).
//! * `udev`: a real session on DRM/KMS with libinput and libseat.

pub mod headless;
pub mod udev;
pub mod winit;

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::ImportDma;

#[derive(Debug)]
pub enum Backend {
    /// Not initialised, or temporarily taken out while rendering.
    None,
    Headless,
    Winit(Box<winit::WinitData>),
    Udev(Box<udev::UdevData>),
}

impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Backend::None => "none",
            Backend::Headless => "headless",
            Backend::Winit(_) => "winit",
            Backend::Udev(_) => "udev",
        }
    }

    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        match self {
            Backend::Winit(w) => w.backend.renderer().import_dmabuf(dmabuf, None).is_ok(),
            Backend::Udev(u) => u.import_dmabuf(dmabuf),
            _ => false,
        }
    }

    pub fn change_vt(&mut self, vt: i32) {
        if let Backend::Udev(u) = self {
            u.change_vt(vt);
        }
    }
}
