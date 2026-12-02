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
    Headless(Vec<smithay::output::Output>),
    Winit(Box<winit::WinitData>),
    Udev(Box<udev::UdevData>),
}

impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Backend::None => "none",
            Backend::Headless(_) => "headless",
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

/// Apply `display.*` after a configuration change.
pub fn reconfigure(neon: &mut crate::state::Neon) {
    match &neon.backend {
        Backend::Udev(_) => udev::reconfigure(neon),
        Backend::Headless(_) => headless::arrange(neon),
        Backend::Winit(w) => {
            let output = w.output().clone();
            let screens = crate::outputs::arrange(&[output], &neon.cfg.display);
            neon.set_screens(screens);
        }
        Backend::None => {}
    }
}

/// Screens the backend can drive, enabled or not.
pub fn known_outputs(neon: &crate::state::Neon) -> Vec<crate::displays::KnownOutput> {
    match &neon.backend {
        Backend::Udev(u) => u.known_outputs(),
        Backend::Headless(all) => all.iter().map(crate::displays::KnownOutput::from_output).collect(),
        Backend::Winit(w) => vec![crate::displays::KnownOutput::from_output(w.output())],
        Backend::None => neon.all_outputs().iter().map(crate::displays::KnownOutput::from_output).collect(),
    }
}

/// Gamma ramp size of a screen: the CRTC's on DRM; the headless backend
/// records ramps (256) without showing them; none when nested.
pub fn gamma_size(neon: &crate::state::Neon, output: &smithay::output::Output) -> Option<u32> {
    match &neon.backend {
        Backend::Udev(u) => u.gamma_size(output),
        Backend::Headless(_) => Some(256),
        _ => None,
    }
}

pub fn set_gamma(
    neon: &mut crate::state::Neon,
    output: &smithay::output::Output,
    ramps: &[u16],
    source: &str,
) -> Result<(), String> {
    match &neon.backend {
        Backend::Udev(u) => u.set_gamma(output, ramps)?,
        Backend::Headless(_) => {}
        _ => return Err("no gamma ramps on this backend".into()),
    }
    neon.displays.recorded.insert(output.name(), (source.to_owned(), ramps.to_vec()));
    Ok(())
}

/// Open an input device for reading (non-blocking): directly when the user
/// may (the NeonRemote udev rule grants it), else through the seat session
/// on the DRM backend.
pub fn open_input(neon: &mut crate::state::Neon, path: &std::path::Path) -> Option<std::os::fd::OwnedFd> {
    use std::os::unix::fs::OpenOptionsExt;
    let direct = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()
        .map(std::os::fd::OwnedFd::from);
    match (direct, &mut neon.backend) {
        (Some(fd), _) => Some(fd),
        (None, Backend::Udev(u)) => u.open_input(path),
        (None, _) => None,
    }
}
