//! Shared `reqwest` client settings for the HTTP and S3 origins.
//!
//! Both origins talk to servers through the same transport: `reqwest` 0.12 with rustls and the
//! **ring** provider. Keeping the timeouts, the `[origin_config.tls]` trust settings and the
//! client construction here means a fix or a new trust option reaches both origins, and there is
//! exactly one TLS stack in the process. The S3 origin's [`object_store`] integration wraps this
//! client in its own `HttpConnector` (see `origin::s3::connector`), because `object_store`'s
//! `reqwest` feature would pull in `aws-lc-rs` and a second TLS provider.

use std::time::Duration;

use crate::VaultResult;
use crate::origin::tls::ServerTrust;

/// How long to wait for a connection to the server before giving up.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a request may go without receiving *any* bytes. An idle timeout, not a total one,
/// so a large transfer that keeps moving is never cut off. A stalled server, though, no longer
/// hangs the CLI/TUI forever.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Everything the HTTP client is built from. Kept as one value so every `with_*` builder
/// rebuilds the client from all of it: setting timeouts after TLS (or the reverse) can't drop
/// the other.
#[derive(Clone)]
pub(crate) struct ClientSettings {
    pub(crate) connect_timeout: Duration,
    pub(crate) read_timeout: Duration,
    pub(crate) trust: Option<ServerTrust>,
}

impl Default for ClientSettings {
    fn default() -> Self {
        ClientSettings {
            connect_timeout: CONNECT_TIMEOUT,
            read_timeout: READ_TIMEOUT,
            trust: None,
        }
    }
}

/// Builds a client with [`ClientSettings`], allowing plain HTTP as before. The HTTP origin's TLS
/// table is checked separately with [`crate::origin::tls::require_https`].
pub(crate) fn build_client(settings: &ClientSettings) -> VaultResult<reqwest::Client> {
    build_client_with(settings, false)
}

/// [`build_client`], optionally refusing plain `http://` URLs at the transport. The S3 origin
/// passes `https_only = true` unless its endpoint was explicitly configured as `http://` (see
/// `origin::s3`), which is what makes the `object_store` `allow_http` switch meaningful even
/// though its own `reqwest` transport is not compiled in.
pub(crate) fn build_client_with(
    settings: &ClientSettings,
    https_only: bool,
) -> VaultResult<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(settings.connect_timeout)
        .read_timeout(settings.read_timeout);
    if https_only {
        builder = builder.https_only(true);
    }
    match &settings.trust {
        None => {}
        Some(ServerTrust::Ca(certificates)) => {
            builder = builder.tls_built_in_root_certs(false);
            for certificate in certificates {
                builder = builder.add_root_certificate(certificate.clone());
            }
        }
        Some(ServerTrust::Pin(pin)) => {
            builder =
                builder.use_preconfigured_tls(crate::origin::tls::pinned_client_config(*pin)?);
        }
    }
    Ok(builder.build()?)
}
