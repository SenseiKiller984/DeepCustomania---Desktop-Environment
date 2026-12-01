//! HTTP GET, abstracted for tests.

use crate::PkgError;
use std::time::Duration;

pub trait Http: Send + Sync {
    fn get(&self, url: &str) -> Result<String, PkgError>;
}

/// Blocking HTTPS client. Uses the system's trust store and honours
/// `HTTPS_PROXY` / `NO_PROXY`.
#[derive(Debug)]
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl UreqHttp {
    pub fn new(timeout_ms: u32) -> Self {
        let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(u64::from(timeout_ms.max(1000)))))
            .user_agent(concat!("neontv-store/", env!("CARGO_PKG_VERSION")))
            .tls_config(tls)
            .build();
        Self { agent: config.into() }
    }
}

impl Http for UreqHttp {
    fn get(&self, url: &str) -> Result<String, PkgError> {
        let mut resp = self.agent.get(url).call().map_err(|e| PkgError::Network(format!("GET {url}: {e}")))?;
        resp.body_mut()
            .with_config()
            .limit(32 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| PkgError::Network(format!("GET {url}: {e}")))
    }
}

/// Canned responses for tests: URL → body.
#[derive(Debug, Default)]
pub struct FixtureHttp {
    pub bodies: std::collections::HashMap<String, String>,
}

impl FixtureHttp {
    pub fn on(mut self, url: &str, body: &str) -> Self {
        self.bodies.insert(url.to_owned(), body.to_owned());
        self
    }
}

impl Http for FixtureHttp {
    fn get(&self, url: &str) -> Result<String, PkgError> {
        self.bodies.get(url).cloned().ok_or_else(|| PkgError::Network(format!("no fixture for {url}")))
    }
}
