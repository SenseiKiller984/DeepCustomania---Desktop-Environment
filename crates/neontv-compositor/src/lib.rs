//! `neontv-compositor`: the NeonTV Wayland compositor (library part; the
//! binary is a thin wrapper around [`run`]).

pub mod autostart;
pub mod backend;
pub mod board;
pub mod boot;
pub mod clipboard;
pub mod console;
pub mod displays;
pub mod gamepad;
pub mod gestures;
pub mod handlers;
pub mod hotkeys;
pub mod ime;
pub mod input;
pub mod ipc;
pub mod keyboard;
pub mod keys;
pub mod osd;
pub mod outputs;
pub mod power;
pub mod profiles;
pub mod protocols;
pub mod remote;
pub mod render;
pub mod screencopy;
pub mod shader;
pub mod state;
pub mod tablets;
pub mod telemetry;

use clap::{Parser, ValueEnum};

/// Parse arguments from the command line and run.
pub fn main_with_args() -> anyhow::Result<()> {
    run(Args::parse())
}
use neontv_config::{ConfigEngine, Sources};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;
use state::{ClientState, Neon};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum BackendKind {
    /// winit inside an existing session, udev on a bare TTY.
    Auto,
    /// Render in memory (testing, CI, screenshots).
    Headless,
    /// A window in an existing Wayland or X11 session.
    Winit,
    /// DRM/KMS on a TTY (a real session).
    Udev,
}

/// NeonTV Wayland compositor.
#[derive(Debug, Parser)]
#[command(name = "neontv-compositor", version, about)]
pub struct Args {
    #[arg(long, value_enum, default_value = "auto")]
    pub backend: BackendKind,
    /// Screen size for the headless backend; several (`1920x1080,1280x1024`) make several screens.
    #[arg(long, default_value = "1920x1080", value_name = "WxH[,WxH…]")]
    pub size: String,
    /// Wayland socket name (default: the first free wayland-N).
    #[arg(long, value_name = "NAME")]
    pub socket_name: Option<String>,
    /// neontvd socket (default: $NEONTV_SOCKET or the runtime directory).
    #[arg(long, value_name = "PATH")]
    pub ipc_socket: Option<PathBuf>,
    /// Run without neontvd (configuration is read from files once).
    #[arg(long)]
    pub no_ipc: bool,
    /// Configuration file used until neontvd answers.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Program to start once the compositor is ready (repeatable).
    #[arg(long = "exec", value_name = "CMD")]
    pub exec: Vec<String>,
    /// Run NeonBoot even on the headless backend (which skips it).
    #[arg(long, conflicts_with = "no_boot")]
    pub boot: bool,
    /// Skip NeonBoot.
    #[arg(long)]
    pub no_boot: bool,
}

fn parse_size(s: &str) -> anyhow::Result<(i32, i32)> {
    let (w, h) = s.split_once('x').ok_or_else(|| anyhow::anyhow!("size must look like 1920x1080"))?;
    Ok((w.trim().parse()?, h.trim().parse()?))
}

/// Run the compositor until `session.exit` or the backend closes.
pub fn run(args: Args) -> anyhow::Result<()> {
    let filter = std::env::var("NEONTV_LOG").unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();

    // Configuration until neontvd provides the live copy.
    let sources = match &args.config {
        Some(f) => Sources::for_user_file(f.clone(), Sources::discover().system_files),
        None => Sources::discover(),
    };
    let cfg = ConfigEngine::load(sources).config().clone();

    let mut event_loop: EventLoop<'static, Neon> = EventLoop::try_new()?;
    let handle = event_loop.handle();
    let display: Display<Neon> = Display::new()?;
    let dh = display.handle();

    let socket = match &args.socket_name {
        Some(name) => ListeningSocketSource::with_name(name)?,
        None => ListeningSocketSource::new_auto()?,
    };
    let socket_name = socket.socket_name().to_os_string();
    handle.insert_source(socket, |stream, _, neon: &mut Neon| {
        if let Err(e) = neon.display_handle.insert_client(stream, Arc::new(ClientState::default())) {
            tracing::warn!("cannot add client: {e}");
        }
    })?;
    handle.insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, neon| {
        // SAFETY: the display is owned by this event source and never dropped while dispatching.
        unsafe {
            display.get_mut().dispatch_clients(neon).map_err(std::io::Error::other)?;
        }
        Ok(PostAction::Continue)
    })?;

    let ipc = if args.no_ipc {
        ipc::Ipc::disabled()
    } else {
        let path = args.ipc_socket.clone().unwrap_or_else(neontv_ipc::default_socket_path);
        let (tx, rx) = smithay::reexports::calloop::channel::channel();
        handle
            .insert_source(rx, |event, _, neon: &mut Neon| {
                if let smithay::reexports::calloop::channel::Event::Msg(ev) = event {
                    neon.on_bridge_event(ev);
                }
            })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        ipc::Ipc::connect(path, tx)
    };

    let mut neon =
        Neon::new(dh, handle.clone(), event_loop.get_signal(), socket_name.clone(), cfg, backend::Backend::None, ipc);

    match args.backend {
        BackendKind::Headless => {
            let sizes = args.size.split(',').map(parse_size).collect::<anyhow::Result<Vec<_>>>()?;
            backend::headless::init(&mut neon, &handle, &sizes)?;
        }
        BackendKind::Winit => backend::winit::init(&mut neon, &handle)?,
        BackendKind::Udev => backend::udev::init(&mut neon, &handle)?,
        BackendKind::Auto => {
            let nested = std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
            if nested { backend::winit::init(&mut neon, &handle)? } else { backend::udev::init(&mut neon, &handle)? }
        }
    }

    // SAFETY: set before any other thread reads the environment for this
    // variable; children inherit it.
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", &socket_name);
    }
    tracing::info!("WAYLAND_DISPLAY={}", socket_name.to_string_lossy());
    println!("WAYLAND_DISPLAY={}", socket_name.to_string_lossy());

    telemetry::start(&handle)?;
    gamepad::start(&handle)?;
    neon.autostart.reconcile(&neon.autostart_specs());
    autostart::start(&handle)?;
    protocols::start(&handle)?;
    displays::start(&handle)?;
    remote::start(&handle)?;
    boot::start(&handle)?;
    board::start(&handle)?;
    power::start(&handle)?;
    let headless = matches!(neon.backend, backend::Backend::Headless(_));
    if neon.cfg.boot.enabled && !args.no_boot && (args.boot || !headless) {
        neon.boot_start();
    } else {
        neon.maybe_ask_who();
    }
    neon.start_xwayland();
    for cmd in &args.exec {
        let argv: Vec<String> = cmd.split_whitespace().map(str::to_owned).collect();
        if let Err(e) = neon.spawn(&argv) {
            tracing::warn!("cannot start {cmd:?}: {e}");
        }
    }

    event_loop.run(None, &mut neon, |neon| {
        let _ = neon.display_handle.flush_clients();
    })?;
    tracing::info!("compositor stopped");
    Ok(())
}
