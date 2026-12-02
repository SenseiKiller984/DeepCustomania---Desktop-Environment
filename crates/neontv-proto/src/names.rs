//! Well-known method names, namespaces and event topics.

/// Method used for server → client event notifications.
pub const EVENT_METHOD: &str = "event";

/// Namespaces owned by `neontvd`. Clients may not register providers for these
/// and may not emit events whose topic starts with one of them.
pub const RESERVED_NAMESPACES: &[&str] = &[
    "neontv", "config", "mode", "events", "provider", "pkg", "process", "theme", "icons", "client", "ipc", "board",
    "profile",
];

pub mod method {
    pub const HELLO: &str = "neontv.hello";
    pub const PING: &str = "neontv.ping";
    pub const VERSION: &str = "neontv.version";
    pub const METHODS: &str = "neontv.methods";
    pub const STATS: &str = "neontv.stats";
    pub const SHUTDOWN: &str = "neontv.shutdown";

    pub const CONFIG_GET: &str = "config.get";
    pub const CONFIG_SET: &str = "config.set";
    pub const CONFIG_APPLY: &str = "config.apply";
    pub const CONFIG_RESET: &str = "config.reset";
    pub const CONFIG_RELOAD: &str = "config.reload";
    pub const CONFIG_SAVE: &str = "config.save";
    pub const CONFIG_DUMP: &str = "config.dump";
    pub const CONFIG_SCHEMA: &str = "config.schema";
    pub const CONFIG_KEYS: &str = "config.keys";
    pub const CONFIG_FILES: &str = "config.files";
    pub const CONFIG_DIAGNOSTICS: &str = "config.diagnostics";

    pub const MODE_GET: &str = "mode.get";
    pub const MODE_SET: &str = "mode.set";
    pub const MODE_CYCLE: &str = "mode.cycle";
    pub const MODE_LIST: &str = "mode.list";

    pub const THEME_GET: &str = "theme.get";
    pub const THEME_SET: &str = "theme.set";
    pub const THEME_LIST: &str = "theme.list";
    pub const THEME_INSTALL: &str = "theme.install";
    pub const ICONS_GET: &str = "icons.get";
    pub const ICONS_SET: &str = "icons.set";
    pub const ICONS_LIST: &str = "icons.list";
    pub const ICONS_INSTALL: &str = "icons.install";

    pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";
    pub const EVENTS_UNSUBSCRIBE: &str = "events.unsubscribe";
    pub const EVENTS_EMIT: &str = "events.emit";
    pub const EVENTS_TOPICS: &str = "events.topics";

    pub const PROVIDER_REGISTER: &str = "provider.register";
    pub const PROVIDER_UNREGISTER: &str = "provider.unregister";
    pub const PROVIDER_LIST: &str = "provider.list";

    pub const PROCESS_SPAWN: &str = "process.spawn";

    pub const PKG_BACKENDS: &str = "pkg.backends";
    pub const PKG_CATEGORIES: &str = "pkg.categories";
    pub const PKG_SEARCH: &str = "pkg.search";
    pub const PKG_INFO: &str = "pkg.info";
    pub const PKG_REVIEW: &str = "pkg.review";
    pub const PKG_INSTALLED: &str = "pkg.installed";
    pub const PKG_UPDATES: &str = "pkg.updates";
    pub const PKG_INSTALL: &str = "pkg.install";
    pub const PKG_REMOVE: &str = "pkg.remove";
    pub const PKG_UPGRADE: &str = "pkg.upgrade";
    pub const PKG_JOBS: &str = "pkg.jobs";
    pub const PKG_CANCEL: &str = "pkg.cancel";
}

pub mod topic {
    pub const CONFIG_CHANGED: &str = "config.changed";
    pub const CONFIG_RELOADED: &str = "config.reloaded";
    pub const CONFIG_ERROR: &str = "config.error";
    pub const MODE_CHANGED: &str = "mode.changed";
    pub const THEME_CHANGED: &str = "theme.changed";
    pub const ICONS_CHANGED: &str = "icons.changed";
    pub const CLIENT_CONNECTED: &str = "client.connected";
    pub const CLIENT_DISCONNECTED: &str = "client.disconnected";
    pub const PROVIDER_REGISTERED: &str = "provider.registered";
    pub const PROVIDER_UNREGISTERED: &str = "provider.unregistered";
    pub const IPC_TRAFFIC: &str = "ipc.traffic";
    pub const IPC_OVERFLOW: &str = "ipc.overflow";
    pub const PROCESS_EXITED: &str = "process.exited";
    pub const PKG_JOB_QUEUED: &str = "pkg.job.queued";
    pub const PKG_JOB_STARTED: &str = "pkg.job.started";
    pub const PKG_JOB_PROGRESS: &str = "pkg.job.progress";
    pub const PKG_JOB_LOG: &str = "pkg.job.log";
    pub const PKG_JOB_FINISHED: &str = "pkg.job.finished";
}

/// Returns the namespace (text before the first `.`) of a method or topic.
pub fn namespace_of(name: &str) -> &str {
    name.split_once('.').map_or(name, |(ns, _)| ns)
}

/// True if `name` belongs to a namespace reserved for the daemon.
pub fn is_reserved(name: &str) -> bool {
    RESERVED_NAMESPACES.contains(&namespace_of(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaces() {
        assert_eq!(namespace_of("config.set"), "config");
        assert_eq!(namespace_of("solo"), "solo");
        assert!(is_reserved("pkg.install"));
        assert!(!is_reserved("compositor.focus"));
    }
}
