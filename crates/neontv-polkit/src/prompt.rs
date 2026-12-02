//! `neontv-polkit prompt`: the password window for one request. The agent
//! drives it over stdin/stdout ([`crate::wire`]); the `polkit` namespace on
//! the bus drives it from scripts and tests (`polkit.state`,
//! `polkit.respond`, `polkit.identity`, `polkit.cancel`).

mod ui {
    slint::slint! {
        #[edition = "1.19"]
        export { PromptWindow, Palette } from "../ui/prompt.slint";
    }
}

use crate::wire::{FromPrompt, ToPrompt};
use neontv_config::Config;
use neontv_ipc::BridgeEvent;
use neontv_ipc::proto::{RpcError, code};
use neontv_ui::{App, Calls, UiTheme, params, with_app};
use serde::Deserialize;
use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::rc::Rc;
use ui::PromptWindow;

/// Wayland app id; `windows.prompt_apps` lists it by default.
pub const APP_ID: &str = "org.neontv.Polkit";

#[derive(Debug)]
enum Pending {
    Config,
    Ignore,
}

/// What the window shows.
#[derive(Debug, Default)]
struct View {
    action: String,
    message: String,
    identities: Vec<String>,
    identity: usize,
    prompt: String,
    echo: bool,
    ready: bool,
    busy: bool,
    error: String,
    info: String,
}

struct Prompt {
    ui: slint::Weak<PromptWindow>,
    calls: Calls<Pending>,
    view: View,
}

impl std::fmt::Debug for Prompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prompt").field("view", &self.view).finish_non_exhaustive()
    }
}

/// Tell the agent.
fn tell(m: &FromPrompt) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(m).expect("serializes"));
    let _ = out.flush();
}

impl Prompt {
    fn refresh(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let v = &self.view;
        ui.set_action(v.action.as_str().into());
        if !v.message.is_empty() {
            ui.set_message(v.message.as_str().into());
        }
        let names: Vec<SharedString> = v.identities.iter().map(|n| n.as_str().into()).collect();
        ui.set_identities(ModelRc::from(Rc::new(VecModel::from(names))));
        ui.set_identity_index(v.identity as i32);
        ui.set_prompt_text(if v.prompt.is_empty() { "Password:".into() } else { v.prompt.as_str().into() });
        ui.set_echo(v.echo);
        ui.set_ready(v.ready);
        ui.set_busy(v.busy);
        ui.set_error(v.error.as_str().into());
        ui.set_info(v.info.as_str().into());
    }

    /// A message from the agent.
    fn on_agent(&mut self, m: ToPrompt) {
        let v = &mut self.view;
        match m {
            ToPrompt::Show { action, message, icon: _, identities, identity } => {
                v.identity = identities.iter().position(|n| *n == identity).unwrap_or(0);
                v.identities = identities;
                v.action = action;
                v.message = message;
            }
            ToPrompt::Prompt { text, echo } => {
                v.prompt = text;
                v.echo = echo;
                v.ready = true;
                v.busy = false;
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_answer(SharedString::new());
                    ui.invoke_focus_answer();
                }
            }
            ToPrompt::Info { text } => v.info = text,
            ToPrompt::Error { text } => {
                v.error = text;
                v.busy = false;
                v.ready = false;
            }
            ToPrompt::Busy => {
                v.busy = true;
                v.error.clear();
            }
            ToPrompt::Close => {
                let _ = slint::quit_event_loop();
                return;
            }
        }
        self.refresh();
    }

    fn submit(&mut self, text: &str) {
        if !self.view.ready || self.view.busy {
            return;
        }
        self.view.ready = false;
        self.view.busy = true;
        self.view.error.clear();
        tell(&FromPrompt::Answer { text: text.to_owned() });
        if let Some(ui) = self.ui.upgrade() {
            ui.set_answer(SharedString::new());
        }
        self.refresh();
    }

    fn pick(&mut self, i: usize) {
        let Some(name) = self.view.identities.get(i).cloned() else { return };
        if i == self.view.identity {
            return;
        }
        self.view.identity = i;
        self.view.ready = false;
        self.view.error.clear();
        tell(&FromPrompt::Identity { name });
        self.refresh();
    }

    fn cancel(&mut self) {
        tell(&FromPrompt::Cancel);
        // The agent answers with `Close`; quit anyway if it is gone.
        let _ = slint::quit_event_loop();
    }

    fn state(&self) -> Value {
        let v = &self.view;
        json!({
            "action": v.action, "message": v.message, "identities": v.identities,
            "identity": v.identities.get(v.identity), "prompt": v.prompt, "echo": v.echo,
            "ready": v.ready, "busy": v.busy, "error": v.error, "info": v.info,
        })
    }

    fn provide(&mut self, method: &str, p: &Value) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Respond {
            text: String,
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Pick {
            name: String,
        }
        match method {
            "polkit.state" => {}
            "polkit.respond" => {
                let Respond { text } = params(p)?;
                if !self.view.ready {
                    return Err(RpcError::new(code::INVALID_PARAMS, "no question is waiting for an answer"));
                }
                self.submit(&text);
            }
            "polkit.identity" => {
                let Pick { name } = params(p)?;
                let i = self
                    .view
                    .identities
                    .iter()
                    .position(|n| *n == name)
                    .ok_or_else(|| RpcError::invalid_params(format!("{name:?} cannot authenticate this")))?;
                self.pick(i);
            }
            "polkit.cancel" => {
                self.cancel();
                return Ok(json!({"cancelled": true}));
            }
            _ => return Err(RpcError::new(code::METHOD_NOT_FOUND, format!("unknown method {method}"))),
        }
        Ok(self.state())
    }
}

impl App for Prompt {
    fn on_bridge(&mut self, ev: BridgeEvent) {
        match ev {
            BridgeEvent::Connected => {
                self.calls.introduce("neontv-polkit", Some("polkit"), &["theme.changed", "config.changed"], |_| {
                    Pending::Ignore
                });
                let _ = self.calls.call("config.get", json!({}), Pending::Config);
            }
            BridgeEvent::Disconnected(_) => self.calls.clear(),
            BridgeEvent::Response(r) => {
                if let Some(Pending::Config) = self.calls.take(r.id.as_ref())
                    && let Ok(v) = r.into_result()
                    && let Ok(cfg) = serde_json::from_value::<Config>(v)
                    && let Some(ui) = self.ui.upgrade()
                {
                    neontv_ui::apply_palette!(ui, ui::Palette, UiTheme::from_config(&cfg));
                }
            }
            BridgeEvent::Event(ev) => {
                if matches!(ev.topic.as_str(), "theme.changed" | "config.changed") {
                    let _ = self.calls.call("config.get", json!({}), Pending::Config);
                }
            }
            BridgeEvent::Call(req) => {
                let result = self.provide(&req.method, req.params());
                if let Some(id) = req.id {
                    self.calls.respond(id, result);
                }
            }
        }
    }
}

fn go(f: impl FnOnce(&mut Prompt)) {
    let _ = with_app::<Prompt, _>(f);
}

/// Run the prompt until the agent closes it or the user cancels.
pub fn run(socket: Option<PathBuf>) -> anyhow::Result<()> {
    let ui = PromptWindow::new()?;
    if let Err(e) = slint::set_xdg_app_id(APP_ID) {
        tracing::warn!("cannot set the app id: {e}");
    }
    let bridge = neontv_ui::connect::<Prompt>(socket);
    neontv_ui::install(Prompt { ui: ui.as_weak(), calls: Calls::new(bridge), view: View::default() });
    ui.on_submit(|t| go(|p| p.submit(&t)));
    ui.on_cancel(|| go(Prompt::cancel));
    ui.on_pick_identity(|i| go(|p| p.pick(i.max(0) as usize)));
    go(|p| p.refresh());

    // The agent's messages, on the event loop.
    std::thread::Builder::new().name("agent".into()).spawn(|| {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<ToPrompt>(&line) {
                Ok(m) => {
                    let _ = slint::invoke_from_event_loop(move || go(|p| p.on_agent(m)));
                }
                Err(e) => tracing::warn!("agent said {line:?}: {e}"),
            }
        }
        // The agent is gone: nothing left to authenticate.
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    })?;

    ui.show()?;
    ui.invoke_focus_answer();
    slint::run_event_loop_until_quit()?;
    let _ = ui.hide();
    if let Some(p) = neontv_ui::take_app::<Prompt>() {
        p.calls.bridge().shutdown();
    }
    Ok(())
}
