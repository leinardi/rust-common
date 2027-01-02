/*
 * Copyright (c) 2027 Roberto Leinardi
 *
 * Licensed under either of
 *
 *  * Apache License, Version 2.0 (LICENSE-APACHE or https://www.apache.org/licenses/LICENSE-2.0)
 *  * MIT license (LICENSE-MIT or https://opensource.org/licenses/MIT)
 *
 * at your option.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! bollard's client over TCP and TLS, on a transport of this crate's.
//!
//! Two things bollard's own constructors do not offer are decided here:
//!
//! * **No version before one is settled.** `connect_with_http` and `connect_with_ssl` pin the
//!   version they are given and send it as the `/v<major>.<minor>` path prefix. Only its
//!   `*_defaults` constructors and `connect_with_host` pin none, and for a TCP host those read the
//!   process's environment. So for a client with no version the transport takes the prefix off
//!   again, below any request modifier the caller installs on the client.
//! * **The TLS settings.** bollard builds its rustls client on the process's default cryptography
//!   provider and panics when the graph leaves that ambiguous. [`client_config`] names the
//!   provider, and is the one source of the trust and the client certificate for bollard's calls
//!   and this crate's own. Both read it at each connection, so they also agree after the files
//!   are replaced.

use std::future::Future;

use bollard::errors::Error as BollardError;
use bollard::{API_DEFAULT_VERSION, BollardRequest, ClientVersion, Docker};
use http::header::{CONTENT_TYPE, HeaderMap};
use http::uri::{PathAndQuery, Uri};
use hyper::body::Incoming;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connect, HttpConnector};
use hyper_util::rt::TokioExecutor;

use crate::config::parse_version;

type Answer = http::Response<Incoming>;

/// The first API version whose engines announce a multiplexed stream as one.
const MULTIPLEXED_SINCE: ClientVersion = ClientVersion {
    major_version: 1,
    minor_version: 42,
};

/// bollard's client for the engine at `addr` (`tcp://<host>:<port>`) over plain HTTP, its requests
/// under `version`, or unversioned for `None`.
pub(crate) fn tcp(
    addr: &str,
    seconds: u64,
    version: Option<ClientVersion>,
) -> Result<Docker, BollardError> {
    let client = client(HttpConnector::new());
    docker("http", addr, seconds, version, move |request| {
        let answer = client.request(request);
        async move { Ok(answer.await?) }
    })
}

/// bollard's client for the engine at `addr` (`tcp://<host>:<port>`) over TLS on the files in
/// `certs`, which are read here once so that unusable ones are refused before the first call.
#[cfg(feature = "tls")]
pub(crate) fn tls(
    addr: &str,
    certs: std::path::PathBuf,
    seconds: u64,
    version: Option<ClientVersion>,
) -> Result<Docker, BollardError> {
    client_config(&certs)?;
    docker("https", addr, seconds, version, move |request| {
        let certs = certs.clone();
        async move {
            let config = load_client_config(certs).await?;
            let mut connector = HttpConnector::new();
            // The scheme is https.
            connector.enforce_http(false);
            let connector = hyper_rustls::HttpsConnector::from((connector, config));
            Ok(client(connector).request(request).await?)
        }
    })
}

/// One connection per request, as bollard's own clients.
fn client<C, B>(connector: C) -> Client<C, B>
where
    C: Connect + Clone,
    B: hyper::body::Body + Send,
    B::Data: Send,
{
    Client::builder(TokioExecutor::new())
        .pool_max_idle_per_host(0)
        .build(connector)
}

fn docker<Answering>(
    scheme: &str,
    addr: &str,
    seconds: u64,
    version: Option<ClientVersion>,
    send: impl Fn(BollardRequest) -> Answering + Send + Sync + 'static,
) -> Result<Docker, BollardError>
where
    Answering: Future<Output = Result<Answer, BollardError>> + Send + 'static,
{
    let unversioned = version.is_none();
    let address = addr.trim_start_matches("tcp://");
    Docker::connect_with_custom_transport(
        move |mut request: BollardRequest| {
            if unversioned && let Some(uri) = without_default_version(request.uri()) {
                *request.uri_mut() = uri;
            }
            let answer = send(request);
            async move {
                let mut answer = answer.await?;
                if unversioned {
                    drop_uncertain_framing(answer.headers_mut());
                }
                Ok(answer)
            }
        },
        Some(format!("{scheme}://{address}")),
        seconds,
        &version.unwrap_or(*API_DEFAULT_VERSION),
    )
}

/// `uri` without the prefix of the version bollard pins when none was settled, or `None` when it
/// has no such prefix (`/version` while negotiating).
fn without_default_version(uri: &Uri) -> Option<Uri> {
    let target = uri
        .path_and_query()?
        .as_str()
        .strip_prefix(&format!("/v{API_DEFAULT_VERSION}"))
        .filter(|rest| rest.starts_with('/'))?;
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse::<PathAndQuery>().ok()?);
    Uri::from_parts(parts).ok()
}

/// Takes an untrustworthy `raw-stream` content type off the answer to an unversioned request.
///
/// An engine before API 1.42 announces a multiplexed stream as raw. bollard knows that and asks for
/// the container's TTY instead, but it judges by the version it pinned, which was not sent here: so
/// the engine's own `Api-Version` decides, and without the header bollard asks.
fn drop_uncertain_framing(headers: &mut HeaderMap) {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let raw = text(CONTENT_TYPE.as_str())
        .is_some_and(|value| value.starts_with("application/vnd.docker.raw-stream"));
    let certain = text("api-version")
        .and_then(|version| parse_version(version).ok())
        .is_some_and(|version| version >= MULTIPLEXED_SINCE);
    if raw && !certain {
        headers.remove(CONTENT_TYPE);
    }
}

/// [`client_config`] off the async threads, as it reads files.
#[cfg(feature = "tls")]
pub(crate) async fn load_client_config(
    certs: std::path::PathBuf,
) -> Result<rustls::ClientConfig, BollardError> {
    tokio::task::spawn_blocking(move || client_config(&certs))
        .await
        .map_err(|error| crate::stream::failure(error.to_string()))?
}

/// The TLS client settings for the files in `certs`: `ca.pem` alone to verify the engine, as
/// bollard's `connect_with_ssl` (the system's roots are not added, and a file with no certificate
/// or an invalid one is refused), and `cert.pem` with `key.pem` to present, required as moby's
/// client requires them.
#[cfg(feature = "tls")]
fn client_config(certs: &std::path::Path) -> Result<rustls::ClientConfig, BollardError> {
    use rustls_pki_types::pem::PemObject as _;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};

    use crate::stream::failure;

    let refused = |name: &str, error: &dyn std::fmt::Display| {
        failure(format!("{}: {error}", certs.join(name).display()))
    };
    let chain = |name: &str| -> Result<Vec<CertificateDer<'static>>, BollardError> {
        let chain: Vec<_> = CertificateDer::pem_file_iter(certs.join(name))
            .and_then(Iterator::collect)
            .map_err(|error| refused(name, &error))?;
        if chain.is_empty() {
            return Err(refused(name, &"no certificate in the file"));
        }
        Ok(chain)
    };
    let mut roots = rustls::RootCertStore::empty();
    for root in chain("ca.pem")? {
        roots.add(root).map_err(|error| refused("ca.pem", &error))?;
    }
    let client_chain = chain("cert.pem")?;
    let key = PrivateKeyDer::from_pem_file(certs.join("key.pem"))
        .map_err(|error| refused("key.pem", &error))?;
    rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .map_err(|error| failure(error.to_string()))?
        .with_root_certificates(roots)
        .with_client_auth_cert(client_chain, key)
        .map_err(|error| refused("key.pem", &error))
}

/// The cryptography provider, always named: a process default may be missing, or another crate's.
#[cfg(feature = "tls")]
pub(crate) fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_unsettled_prefix_is_taken_off_and_the_query_kept() {
        let uri = |text: &str| text.parse::<Uri>().unwrap();
        let default = API_DEFAULT_VERSION;
        assert_eq!(
            without_default_version(&uri(&format!(
                "http://h:1/v{default}/containers/json?all=1"
            ))),
            Some(uri("http://h:1/containers/json?all=1"))
        );
        // Once, whatever follows.
        assert_eq!(
            without_default_version(&uri(&format!("http://h/v{default}/v{default}/x"))),
            Some(uri(&format!("http://h/v{default}/x")))
        );
        for kept in [
            "http://h/version".to_owned(),
            "http://h/v1.41/containers/json".to_owned(),
            format!("http://h/v{default}0/containers/json"),
        ] {
            assert_eq!(without_default_version(&uri(&kept)), None, "{kept}");
        }
    }

    #[test]
    fn a_raw_stream_is_believed_only_from_an_engine_that_tells_them_apart() {
        for (content_type, version, kept) in [
            ("application/vnd.docker.raw-stream", Some("1.41"), false),
            ("application/vnd.docker.raw-stream", None, false),
            ("application/vnd.docker.raw-stream", Some("1.42"), true),
            ("application/vnd.docker.multiplexed-stream", None, true),
            ("application/json", Some("1.41"), true),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, content_type.parse().unwrap());
            if let Some(version) = version {
                headers.insert("api-version", version.parse().unwrap());
            }
            drop_uncertain_framing(&mut headers);
            assert_eq!(
                headers.contains_key(CONTENT_TYPE),
                kept,
                "{content_type} {version:?}"
            );
        }
    }
}
