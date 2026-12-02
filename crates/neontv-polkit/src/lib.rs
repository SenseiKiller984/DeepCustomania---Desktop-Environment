//! `neontv-polkit`: NeonTV's polkit authentication agent.
//!
//! The agent ([`agent`]) registers with polkitd for the login session and
//! stays small while idle. When an application asks for an administrator
//! action it runs polkit's helper for the PAM conversation ([`helper`]) and
//! a short-lived password window ([`prompt`]) that the compositor shows as
//! a system prompt (`windows.prompt_apps`).

pub mod agent;
pub mod helper;
pub mod prompt;
pub mod users;
pub mod wire;

use std::path::PathBuf;

#[derive(clap::Parser, Debug)]
#[command(name = "neontv-polkit", version, about = "NeonTV polkit authentication agent")]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Cmd>,
    /// Use the session bus instead of the system bus (testing).
    #[arg(long)]
    pub session_bus: bool,
    /// Serve the agent object without registering with polkitd (testing).
    #[arg(long)]
    pub no_register: bool,
    /// Also own this bus name (testing, debugging).
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
}

#[derive(clap::Subcommand, Debug)]
pub enum Cmd {
    /// The password window for one request (started by the agent).
    Prompt {
        /// neontvd socket (default: $NEONTV_SOCKET or the runtime directory).
        #[arg(long, value_name = "PATH")]
        socket: Option<PathBuf>,
    },
}

pub fn main_with_args(args: Args) -> anyhow::Result<()> {
    neontv_ui::init_logging();
    match args.command {
        Some(Cmd::Prompt { socket }) => prompt::run(socket),
        None => {
            let settings = agent::Settings::default();
            if settings.helper.is_none() {
                // Without polkit there is nothing to do; don't get restarted.
                tracing::warn!("polkit-agent-helper-1 not found: polkit is not installed, so no agent is needed");
                return Ok(());
            }
            let opts =
                agent::ServeOptions { session_bus: args.session_bus, no_register: args.no_register, name: args.name };
            match agent::serve(settings, &opts) {
                Ok(()) => Ok(()),
                Err(e) if !opts.session_bus && e.downcast_ref::<zbus::Error>().is_some() => {
                    tracing::warn!("no system bus ({e}); not running a polkit agent");
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
    }
}
