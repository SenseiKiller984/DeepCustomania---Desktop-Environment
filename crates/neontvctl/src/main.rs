//! `neontvctl`: command-line control for NeonTV.

use clap::{Args, Parser, Subcommand};
use neontv_ipc::proto::code;
use neontv_ipc::{Client, Error};
use serde_json::{Value, json};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(name = "neontvctl", version, about = "Control a running NeonTV session", propagate_version = true)]
struct Cli {
    /// Socket path (default: $NEONTV_SOCKET or $XDG_RUNTIME_DIR/neontv/neontv.sock).
    #[arg(long, global = true, value_name = "PATH", env = "NEONTV_SOCKET")]
    socket: Option<PathBuf>,
    /// Print raw JSON results.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Check that neontvd answers.
    Ping,
    /// Daemon and protocol version.
    Version,
    /// Connections, counters and job queue.
    Stats,
    /// Methods the daemon and connected components provide.
    Methods,
    /// Read and change configuration live.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Show or switch the active mode.
    #[command(subcommand)]
    Mode(ModeCmd),
    /// Show or hot-swap the theme pack.
    #[command(subcommand)]
    Theme(PackCmd),
    /// Show or hot-swap the icon pack.
    #[command(subcommand, name = "icon-pack", alias = "icons")]
    IconPack(PackCmd),
    /// Homebrew Store: search, install, remove and upgrade packages.
    #[command(subcommand)]
    Pkg(PkgCmd),
    /// System telemetry from the compositor (CPU, GPU, memory, temperatures…).
    Telemetry {
        /// Follow `telemetry.sample` events (needs `telemetry.enabled`, e.g. the advanced mode).
        #[arg(long)]
        watch: bool,
        /// Include the recorded history (JSON output only).
        #[arg(long)]
        history: bool,
    },
    /// Print events as they happen (all topics by default).
    Subscribe {
        /// Topic globs such as `config.changed`, `pkg.job.*` or `mode`.
        topics: Vec<String>,
        /// Only config changes under these paths.
        #[arg(long = "path", value_name = "GLOB")]
        paths: Vec<String>,
    },
    /// Call any method: `neontvctl call grid.page '{"delta": 1}'`.
    Call {
        method: String,
        /// Parameters as JSON.
        params: Option<String>,
    },
    /// Interactive JSON-RPC console: type requests, see responses and events.
    Raw,
    /// Start a program in the session.
    Spawn {
        /// Run inside the configured terminal (`session.terminal`).
        #[arg(long)]
        terminal: bool,
        /// Command and arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },
    /// Stop neontvd.
    Shutdown,
}

#[derive(Debug, Subcommand)]
enum ConfigCmd {
    /// Print a value (the whole configuration without PATH).
    Get {
        path: Option<String>,
        /// effective, defaults, files, mode or runtime.
        #[arg(long, default_value = "effective")]
        layer: String,
    },
    /// Set a value. VALUE is parsed as JSON, falling back to a plain string.
    Set {
        path: String,
        value: String,
        /// Only while the current mode is active.
        #[arg(long)]
        mode_scope: bool,
        /// Also write it to the configuration file.
        #[arg(long)]
        persist: bool,
    },
    /// Drop runtime overrides (all of them without PATH).
    Reset {
        path: Option<String>,
        #[arg(long)]
        mode_scope: bool,
    },
    /// Re-read configuration files now.
    Reload,
    /// Write runtime overrides into the configuration file.
    Save { paths: Vec<String> },
    /// Print a whole layer.
    Dump {
        #[arg(long, default_value = "effective")]
        layer: String,
        /// json, toml or annotated (the commented defaults file).
        #[arg(long, default_value = "toml")]
        format: String,
    },
    /// List configuration keys with types, defaults and descriptions.
    Keys { prefix: Option<String> },
    /// Print the JSON Schema of the configuration.
    Schema,
    /// Show which files are loaded and watched.
    Files,
    /// Show warnings and errors from the last load.
    Diagnostics,
}

#[derive(Debug, Subcommand)]
enum ModeCmd {
    Get,
    List,
    Set {
        mode: String,
    },
    /// Next mode in `general.mode_cycle`.
    Cycle {
        #[arg(long)]
        reverse: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PackCmd {
    /// The active pack.
    Get,
    /// Switch to an installed pack (applies live).
    Set {
        pack: String,
        #[arg(long)]
        persist: bool,
    },
    /// Installed packs.
    List,
    /// Install a pack from a directory, .tar, .tar.gz or .tar.zst.
    Install {
        path: std::path::PathBuf,
        /// Switch to it after installing.
        #[arg(long)]
        activate: bool,
    },
}

#[derive(Debug, Args)]
struct JobFlags {
    /// Show the plan without running it.
    #[arg(long)]
    dry_run: bool,
    /// Queue the job and return immediately.
    #[arg(long)]
    no_wait: bool,
    /// Print the tool's output while waiting.
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Debug, Subcommand)]
enum PkgCmd {
    /// Enabled backends and whether their tools are installed.
    Backends,
    /// Store categories.
    Categories,
    Search {
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long = "backend", value_name = "ID")]
        backends: Vec<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Details for `<backend>:<name>`.
    Info {
        id: String,
    },
    /// Print an AUR package's PKGBUILD.
    Review {
        id: String,
    },
    Installed {
        #[arg(long)]
        backend: Option<String>,
    },
    Updates {
        #[arg(long)]
        backend: Option<String>,
    },
    Install {
        #[arg(required = true)]
        ids: Vec<String>,
        /// Confirm you have read the PKGBUILD of AUR packages.
        #[arg(long)]
        reviewed: bool,
        #[command(flatten)]
        flags: JobFlags,
    },
    Remove {
        #[arg(required = true)]
        ids: Vec<String>,
        #[command(flatten)]
        flags: JobFlags,
    },
    /// Upgrade everything, one backend, or specific packages.
    Upgrade {
        ids: Vec<String>,
        #[arg(long)]
        backend: Option<String>,
        #[command(flatten)]
        flags: JobFlags,
    },
    /// List jobs, or show one job with its log.
    Jobs {
        job: Option<u64>,
    },
    Cancel {
        job: u64,
    },
}

/// Parse a CLI value: JSON when it parses, otherwise a plain string.
fn parse_value(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_owned()))
}

fn print(value: &Value, raw_json: bool) {
    match value {
        Value::String(s) if !raw_json => println!("{s}"),
        Value::Null if !raw_json => {}
        v if raw_json => println!("{v}"),
        v => println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()),
    }
}

struct Ctl {
    client: Client,
    json: bool,
}

impl Ctl {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        self.client.call(method, params)
    }

    fn show(&mut self, method: &str, params: Value) -> Result<(), Error> {
        let v = self.call(method, params)?;
        print(&v, self.json);
        Ok(())
    }

    fn config(&mut self, cmd: ConfigCmd) -> Result<(), Error> {
        match cmd {
            ConfigCmd::Get { path, layer } => {
                self.show("config.get", json!({"path": path.unwrap_or_default(), "layer": layer}))
            }
            ConfigCmd::Set { path, value, mode_scope, persist } => {
                let r = self.call(
                    "config.set",
                    json!({
                        "path": path, "value": parse_value(&value),
                        "scope": if mode_scope { "mode" } else { "global" }, "persist": persist,
                    }),
                )?;
                if self.json {
                    print(&r, true);
                } else {
                    self.print_changes(&r);
                }
                Ok(())
            }
            ConfigCmd::Reset { path, mode_scope } => {
                let mut p = json!({"path": path});
                if mode_scope {
                    p["scope"] = json!("mode");
                }
                let r = self.call("config.reset", p)?;
                if self.json {
                    print(&r, true)
                } else {
                    self.print_changes(&r)
                }
                Ok(())
            }
            ConfigCmd::Reload => {
                let r = self.call("config.reload", Value::Null)?;
                if self.json {
                    print(&r, true)
                } else {
                    self.print_changes(&r)
                }
                Ok(())
            }
            ConfigCmd::Save { paths } => {
                let p = if paths.is_empty() { json!({}) } else { json!({"paths": paths}) };
                let r = self.call("config.save", p)?;
                if self.json {
                    print(&r, true);
                } else {
                    let n = r["written"].as_array().map_or(0, Vec::len);
                    println!("wrote {n} key(s) to {}", r["file"].as_str().unwrap_or("?"));
                }
                Ok(())
            }
            ConfigCmd::Dump { layer, format } => self.show("config.dump", json!({"layer": layer, "format": format})),
            ConfigCmd::Keys { prefix } => {
                let keys = self.call("config.keys", json!({"prefix": prefix.unwrap_or_default()}))?;
                if self.json {
                    print(&keys, true);
                    return Ok(());
                }
                for k in keys.as_array().into_iter().flatten() {
                    if k["section"] == true {
                        continue;
                    }
                    let default = k.get("default").map(|d| d.to_string()).unwrap_or_default();
                    let default = if default.chars().count() > 40 {
                        format!("{}…", default.chars().take(39).collect::<String>())
                    } else {
                        default
                    };
                    println!(
                        "{:<48} {:<22} {:<42} {}",
                        k["path"].as_str().unwrap_or_default(),
                        k["type"].as_str().unwrap_or_default(),
                        default,
                        k["description"].as_str().unwrap_or_default()
                    );
                }
                Ok(())
            }
            ConfigCmd::Schema => self.show("config.schema", Value::Null),
            ConfigCmd::Files => self.show("config.files", Value::Null),
            ConfigCmd::Diagnostics => {
                let d = self.call("config.diagnostics", Value::Null)?;
                if self.json {
                    print(&d, true);
                } else if d.as_array().is_none_or(Vec::is_empty) {
                    println!("no problems");
                } else {
                    for x in d.as_array().into_iter().flatten() {
                        println!(
                            "{}: {}{}: {}",
                            x["severity"].as_str().unwrap_or("?"),
                            x["source"].as_str().unwrap_or("?"),
                            x["path"].as_str().map(|p| format!(" [{p}]")).unwrap_or_default(),
                            x["message"].as_str().unwrap_or("?")
                        );
                    }
                }
                Ok(())
            }
        }
    }

    fn print_changes(&self, r: &Value) {
        let changes = r["changes"].as_array().cloned().unwrap_or_default();
        if changes.is_empty() {
            println!("no change (generation {})", r["generation"]);
        }
        for c in changes {
            println!("{}: {} → {}", c["path"].as_str().unwrap_or("?"), c["old"], c["new"]);
        }
        for w in r["warnings"].as_array().into_iter().flatten() {
            eprintln!("warning: {}", w["message"].as_str().unwrap_or_default());
        }
        if let Some(f) = r.get("persisted").and_then(Value::as_str) {
            println!("saved to {f}");
        }
    }

    fn mode(&mut self, cmd: ModeCmd) -> Result<(), Error> {
        let r = match cmd {
            ModeCmd::Get => self.call("mode.get", Value::Null)?,
            ModeCmd::List => {
                let list = self.call("mode.list", Value::Null)?;
                if !self.json {
                    for m in list.as_array().into_iter().flatten() {
                        let mark = if m["active"] == true { "*" } else { " " };
                        println!(
                            "{mark} {:<10} {}",
                            m["name"].as_str().unwrap_or_default(),
                            m["description"].as_str().unwrap_or_default()
                        );
                    }
                    return Ok(());
                }
                list
            }
            ModeCmd::Set { mode } => self.call("mode.set", json!({"mode": mode}))?,
            ModeCmd::Cycle { reverse } => self.call("mode.cycle", json!({"delta": if reverse { -1 } else { 1 }}))?,
        };
        if self.json {
            print(&r, true);
        } else {
            println!("{}", r["mode"].as_str().unwrap_or_default());
        }
        Ok(())
    }

    fn pack(&mut self, kind: &str, cmd: PackCmd) -> Result<(), Error> {
        match cmd {
            PackCmd::Get => {
                let r = self.call(&format!("{kind}.get"), Value::Null)?;
                if self.json { print(&r, true) } else { println!("{}", r["pack"].as_str().unwrap_or_default()) }
            }
            PackCmd::Set { pack, persist } => {
                let r = self.call(&format!("{kind}.set"), json!({"pack": pack, "persist": persist}))?;
                if self.json { print(&r, true) } else { self.print_changes(&r) }
            }
            PackCmd::List => {
                let r = self.call(&format!("{kind}.list"), Value::Null)?;
                if self.json {
                    print(&r, true);
                } else {
                    for p in r.as_array().into_iter().flatten() {
                        let mark = if p["active"] == true { "*" } else { " " };
                        let origin = if p["builtin"] == true { " (built in)" } else { "" };
                        println!(
                            "{mark} {:<20} {:<24} {}{origin}",
                            p["id"].as_str().unwrap_or_default(),
                            p["name"].as_str().unwrap_or_default(),
                            p["version"].as_str().unwrap_or_default()
                        );
                        for w in p["warnings"].as_array().into_iter().flatten() {
                            println!("      warning: {}", w.as_str().unwrap_or_default());
                        }
                    }
                }
            }
            PackCmd::Install { path, activate } => {
                let abs = std::fs::canonicalize(&path).unwrap_or(path);
                let r = self.call(&format!("{kind}.install"), json!({"path": abs, "activate": activate}))?;
                if self.json {
                    print(&r, true);
                } else {
                    println!(
                        "installed {} ({}) at {}",
                        r["installed"]["id"].as_str().unwrap_or_default(),
                        r["installed"]["name"].as_str().unwrap_or_default(),
                        r["installed"]["path"].as_str().unwrap_or_default()
                    );
                    if activate {
                        println!("now active");
                    }
                }
            }
        }
        Ok(())
    }

    fn pkg(&mut self, cmd: PkgCmd) -> Result<bool, Error> {
        match cmd {
            PkgCmd::Backends => {
                let r = self.call("pkg.backends", Value::Null)?;
                if self.json {
                    print(&r, true);
                } else {
                    for b in r.as_array().into_iter().flatten() {
                        let state = match (b["available"] == true, b["can_modify"] == true) {
                            (true, true) => "ready",
                            (true, false) => "search only",
                            _ => "unavailable",
                        };
                        println!(
                            "{:<8} {:<12} {}",
                            b["id"].as_str().unwrap_or_default(),
                            state,
                            b["detail"].as_str().unwrap_or_default()
                        );
                    }
                }
            }
            PkgCmd::Categories => self.show("pkg.categories", Value::Null)?,
            PkgCmd::Search { query, backends, limit } => {
                let r =
                    self.call("pkg.search", json!({"query": query.join(" "), "backends": backends, "limit": limit}))?;
                self.print_packages(&r);
            }
            PkgCmd::Info { id } => self.show("pkg.info", json!({"id": id}))?,
            PkgCmd::Review { id } => {
                let r = self.call("pkg.review", json!({"id": id}))?;
                if self.json { print(&r, true) } else { print!("{}", r["pkgbuild"].as_str().unwrap_or_default()) }
            }
            PkgCmd::Installed { backend } => {
                let r = self.call("pkg.installed", json!({"backend": backend}))?;
                self.print_packages(&r);
            }
            PkgCmd::Updates { backend } => {
                let r = self.call("pkg.updates", json!({"backend": backend}))?;
                if self.json {
                    print(&r, true);
                } else {
                    for u in r["results"].as_array().into_iter().flatten() {
                        println!(
                            "{:<40} {} → {}",
                            u["id"].as_str().unwrap_or_default(),
                            u["from"].as_str().unwrap_or_default(),
                            u["to"].as_str().unwrap_or_default()
                        );
                    }
                    print_backend_errors(&r);
                }
            }
            PkgCmd::Install { ids, reviewed, flags } => {
                return self.run_job("pkg.install", json!({"packages": ids, "reviewed": reviewed}), &flags);
            }
            PkgCmd::Remove { ids, flags } => return self.run_job("pkg.remove", json!({"packages": ids}), &flags),
            PkgCmd::Upgrade { ids, backend, flags } => {
                return self.run_job("pkg.upgrade", json!({"packages": ids, "backend": backend}), &flags);
            }
            PkgCmd::Jobs { job } => {
                let r = self.call("pkg.jobs", json!({"job": job}))?;
                if self.json || job.is_some() {
                    print(&r, self.json);
                } else {
                    for j in r.as_array().into_iter().flatten() {
                        let pct = j["progress"]["percent"]
                            .as_f64()
                            .map(|p| format!("{p:>3.0}%"))
                            .unwrap_or_else(|| "   -".into());
                        println!(
                            "#{:<4} {:<10} {} {:<8} {}",
                            j["job"],
                            j["state"].as_str().unwrap_or_default(),
                            pct,
                            j["backend"].as_str().unwrap_or_default(),
                            j["progress"]["message"].as_str().unwrap_or_default()
                        );
                    }
                }
            }
            PkgCmd::Cancel { job } => self.show("pkg.cancel", json!({"job": job}))?,
        }
        Ok(true)
    }

    fn print_packages(&self, r: &Value) {
        if self.json {
            print(r, true);
            return;
        }
        for p in r["results"].as_array().into_iter().flatten() {
            let installed = if p["installed"] == true { " [installed]" } else { "" };
            println!(
                "{:<44} {:<16} {:<12}{installed}",
                p["id"].as_str().unwrap_or_default(),
                p["version"].as_str().unwrap_or_default(),
                p["category"].as_str().unwrap_or_default()
            );
            if let Some(d) = p["description"].as_str().filter(|d| !d.is_empty()) {
                println!("    {d}");
            }
        }
        print_backend_errors(r);
    }

    /// Queue a job and, unless told not to, follow it to completion.
    fn run_job(&mut self, method: &str, mut params: Value, flags: &JobFlags) -> Result<bool, Error> {
        params["dry_run"] = json!(flags.dry_run);
        let wait = !flags.dry_run && !flags.no_wait;
        if wait {
            self.client.subscribe(&["pkg.job"], &[])?;
        }
        let r = match self.call(method, params.clone()) {
            Err(Error::Rpc(e)) if e.code == code::PKG_REVIEW_REQUIRED && std::io::stdin().is_terminal() => {
                let pkgs: Vec<String> = e
                    .data
                    .as_ref()
                    .and_then(|d| d["packages"].as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p.as_str().map(str::to_owned))
                    .collect();
                let backend = e.data.as_ref().and_then(|d| d["backend"].as_str()).unwrap_or("aur").to_owned();
                for name in &pkgs {
                    let review = self.call("pkg.review", json!({"id": format!("{backend}:{name}")}))?;
                    println!("──── PKGBUILD for {name} ({}) ────", review["url"].as_str().unwrap_or_default());
                    print!("{}", review["pkgbuild"].as_str().unwrap_or_default());
                    println!("──── end of PKGBUILD ────");
                }
                print!("Build and install {}? [y/N] ", pkgs.join(", "));
                std::io::stdout().flush().ok();
                let mut answer = String::new();
                std::io::stdin().lock().read_line(&mut answer).ok();
                if !matches!(answer.trim(), "y" | "Y" | "yes") {
                    eprintln!("cancelled");
                    return Ok(false);
                }
                params["reviewed"] = json!(true);
                self.call(method, params)?
            }
            other => other?,
        };
        if flags.dry_run || !wait {
            print(&r, self.json);
            return Ok(true);
        }
        let mut pending: Vec<u64> =
            r["jobs"].as_array().into_iter().flatten().filter_map(|j| j["job"].as_u64()).collect();
        for j in r["jobs"].as_array().into_iter().flatten() {
            eprintln!(
                "job #{} queued: {}",
                j["job"],
                j["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")
            );
        }
        let mut ok = true;
        while !pending.is_empty() {
            let ev = self.client.next_event()?;
            let Some(job) = ev.data["job"].as_u64() else { continue };
            if !pending.contains(&job) {
                continue;
            }
            if self.json {
                println!("{}", json!({"topic": ev.topic, "data": ev.data}));
            }
            match ev.topic.as_str() {
                "pkg.job.progress" if !self.json => {
                    let pct =
                        ev.data["percent"].as_f64().map(|p| format!("{p:>3.0}%")).unwrap_or_else(|| "    ".into());
                    eprintln!("[#{job} {pct}] {}", ev.data["message"].as_str().unwrap_or_default());
                }
                "pkg.job.log" if flags.verbose && !self.json => {
                    println!("{}", ev.data["line"].as_str().unwrap_or_default())
                }
                "pkg.job.finished" => {
                    pending.retain(|j| *j != job);
                    if ev.data["outcome"]["success"] != true {
                        ok = false;
                    }
                }
                _ => {}
            }
        }
        Ok(ok)
    }
}

fn print_backend_errors(r: &Value) {
    if let Some(errs) = r["errors"].as_object() {
        for (backend, msg) in errs {
            eprintln!("{backend}: {}", msg.as_str().unwrap_or_default());
        }
    }
}

/// Line-oriented JSON-RPC console over a raw socket.
fn raw_console(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;
    let stream = UnixStream::connect(path)?;
    let reader = std::io::BufReader::new(stream.try_clone()?);
    std::thread::spawn(move || {
        for line in reader.lines().map_while(Result::ok) {
            println!("← {line}");
        }
        eprintln!("(connection closed)");
        std::process::exit(0);
    });
    let mut writer = stream;
    let interactive = std::io::stdin().is_terminal();
    let mut next_id = 1u64;
    if interactive {
        eprintln!("Type JSON-RPC messages, or `method {{params}}` shorthand. Ctrl-D quits.");
    }
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let msg = if t.starts_with('{') || t.starts_with('[') {
            t.to_owned()
        } else {
            let (method, params) = t.split_once(char::is_whitespace).unwrap_or((t, "null"));
            let params: Value = serde_json::from_str(params.trim()).unwrap_or(Value::Null);
            next_id += 1;
            json!({"jsonrpc": "2.0", "id": next_id - 1, "method": method, "params": params}).to_string()
        };
        writer.write_all(msg.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
}

fn run(cli: Cli) -> Result<bool, Error> {
    let path = cli.socket.clone().unwrap_or_else(neontv_ipc::default_socket_path);
    if let Cmd::Raw = cli.command {
        raw_console(&path).map_err(|source| Error::Connect { path, source })?;
        return Ok(true);
    }
    let mut client = Client::connect(&path)?;
    client.hello("neontvctl")?;
    let mut ctl = Ctl { client, json: cli.json };
    match cli.command {
        Cmd::Ping => ctl.show("neontv.ping", Value::Null)?,
        Cmd::Version => ctl.show("neontv.version", Value::Null)?,
        Cmd::Stats => ctl.show("neontv.stats", Value::Null)?,
        Cmd::Methods => ctl.show("neontv.methods", Value::Null)?,
        Cmd::Config(c) => ctl.config(c)?,
        Cmd::Mode(c) => ctl.mode(c)?,
        Cmd::Theme(c) => ctl.pack("theme", c)?,
        Cmd::IconPack(c) => ctl.pack("icons", c)?,
        Cmd::Pkg(c) => return ctl.pkg(c),
        Cmd::Telemetry { watch, history } => {
            let v = ctl.call("telemetry.get", json!({"history": history}))?;
            if ctl.json {
                println!("{v}");
            } else {
                println!("{}", telemetry_line(&v));
            }
            if watch {
                if !v["enabled"].as_bool().unwrap_or(false) {
                    eprintln!("neontvctl: telemetry.enabled is off; switch to the advanced mode to stream samples");
                }
                ctl.client.subscribe(&["telemetry.sample"], &[])?;
                loop {
                    let ev = ctl.client.next_event()?;
                    if ctl.json {
                        println!("{}", ev.data);
                    } else {
                        println!("{}", telemetry_line(&ev.data));
                    }
                    std::io::stdout().flush().ok();
                }
            }
        }
        Cmd::Subscribe { topics, paths } => {
            let topics: Vec<&str> =
                if topics.is_empty() { vec!["**"] } else { topics.iter().map(String::as_str).collect() };
            let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
            ctl.client.subscribe(&topics, &paths)?;
            loop {
                let ev = ctl.client.next_event()?;
                if ctl.json {
                    println!("{}", json!({"seq": ev.seq, "topic": ev.topic, "time_ms": ev.time_ms, "data": ev.data}));
                } else {
                    println!("{:<22} {}", ev.topic, ev.data);
                }
                std::io::stdout().flush().ok();
            }
        }
        Cmd::Call { method, params } => {
            let params = match params {
                Some(p) => {
                    serde_json::from_str(&p).map_err(|e| Error::Protocol(format!("params are not valid JSON: {e}")))?
                }
                None => Value::Null,
            };
            ctl.show(&method, params)?;
        }
        Cmd::Raw => unreachable!("handled above"),
        Cmd::Spawn { terminal, cmd } => ctl.show("process.spawn", json!({"cmd": cmd, "terminal": terminal}))?,
        Cmd::Shutdown => ctl.show("neontv.shutdown", Value::Null)?,
    }
    Ok(true)
}

fn main() -> ExitCode {
    // Exit quietly when stdout is closed early (`neontvctl config keys | head`).
    // SAFETY: restoring the default SIGPIPE disposition before any threads start.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(Error::Rpc(e)) => {
            eprintln!("neontvctl: {}", e.message);
            if let Some(d) = e.data.as_ref().and_then(|d| d.get("diagnostics")).and_then(Value::as_array) {
                for x in d {
                    eprintln!(
                        "  {}: {}",
                        x["path"].as_str().unwrap_or(x["source"].as_str().unwrap_or("?")),
                        x["message"].as_str().unwrap_or_default()
                    );
                }
            }
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("neontvctl: {e}");
            ExitCode::from(2)
        }
    }
}

/// One line summarising a `telemetry.get` / `telemetry.sample` payload.
fn telemetry_line(v: &Value) -> String {
    use neontv_telemetry::{human_bytes, human_rate};
    let s = &v["sample"];
    if s.is_null() {
        return "no sample yet (nothing shows telemetry: enable it with the advanced mode or show the System Monitor)"
            .into();
    }
    let f = |k: &str| s[k].as_f64();
    let pct = |x: Option<f64>| x.map_or("n/a".to_owned(), |x| format!("{:.0}%", x * 100.0));
    let temp = |x: Option<f64>| x.map_or("n/a".to_owned(), |x| format!("{x:.0}°C"));
    let bytes = |k: &str| human_bytes(s[k].as_u64().unwrap_or(0));
    let mut line = format!(
        "cpu {}  mem {}/{}  gpu {}  cpu-temp {}  gpu-temp {}  net ↓{} ↑{}  disk r {} w {}",
        pct(f("cpu")),
        bytes("mem_used"),
        bytes("mem_total"),
        pct(f("gpu")),
        temp(f("cpu_temp")),
        temp(f("gpu_temp")),
        human_rate(f("net_rx").unwrap_or(0.0)),
        human_rate(f("net_tx").unwrap_or(0.0)),
        human_rate(f("disk_read").unwrap_or(0.0)),
        human_rate(f("disk_write").unwrap_or(0.0)),
    );
    if let Some(fps) = v["fps"].as_f64() {
        line.push_str(&format!("  fps {fps:.0}"));
    }
    if let Some(r) = v["ipc_rate"].as_f64() {
        line.push_str(&format!("  ipc {r:.0}/s"));
    }
    line
}
