use clap::Parser;
use neontv_config::Sources;
use std::path::PathBuf;

/// NeonTV core daemon: live configuration, IPC hub and package jobs.
#[derive(Debug, Parser)]
#[command(name = "neontvd", version, about)]
struct Args {
    /// Configuration file (default: $NEONTV_CONFIG or $XDG_CONFIG_HOME/neontv/neontv.toml).
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Socket path (default: ipc.socket_path, $NEONTV_SOCKET or $XDG_RUNTIME_DIR/neontv/neontv.sock).
    #[arg(short, long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// Do not watch configuration files for changes.
    #[arg(long)]
    no_watch: bool,
    /// Print the socket path the daemon would use and exit.
    #[arg(long)]
    print_socket: bool,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let mut opts = neontv_daemon::Options::discover();
    if let Some(file) = args.config {
        let system = Sources::discover().system_files;
        opts.sources = Sources::for_user_file(file, system);
    }
    opts.socket = args.socket;
    if args.no_watch {
        opts.watch = Some(false);
    }
    if args.print_socket {
        let engine = neontv_config::ConfigEngine::load(opts.sources.clone());
        println!("{}", neontv_daemon::resolve_socket(opts.socket.as_ref(), &engine.config().ipc.socket_path).display());
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(neontv_daemon::run(opts, std::future::pending(), true))
}
