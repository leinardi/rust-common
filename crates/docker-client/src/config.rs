/*
 * Copyright (c) 2026 Roberto Leinardi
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

//! The engine's address and client settings, and the connection built from them.
//!
//! Extracted from swarm-rootless-docker/src/docker/mod.rs at e0961f77655f (`Bollard::with_timeout`,
//! the unix connection with a whole-second header timeout).

use std::num::NonZeroUsize;
use std::time::Duration;

use bollard::errors::Error as BollardError;
use bollard::{ClientVersion, Docker};
use http::HeaderValue;
use http::header::USER_AGENT;

use crate::error::Error;

/// The socket `DOCKER_HOST` defaults to.
const DEFAULT_HOST: &str = "unix:///var/run/docker.sock";
/// bollard's own default for the response-header timeout, in seconds.
const DEFAULT_HEADER_SECS: u64 = 120;

/// Why a client could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// A setting no engine could be reached with: the text says which.
    #[error("{0}")]
    Invalid(String),
    /// The setting needs a cargo feature this build lacks (`tcp`, `tls`).
    #[error("{0} is not supported by this build")]
    Unsupported(&'static str),
    /// The client was refused: a `ca.pem`, `cert.pem` or `key.pem` that is missing or cannot be
    /// read, named in the text.
    #[error(transparent)]
    Client(#[from] BollardError),
    /// The unix socket of the daemon at `host` does not exist or cannot be reached through its
    /// directories, worded as moby's client words that dial; `source` is the I/O error, its kind
    /// the path's lookup's (`NotFound`, `PermissionDenied`).
    #[error("{}", crate::error::DialText(.host, .source))]
    Dial {
        /// The daemon host as configured, [`Config::daemon_host`].
        host: String,
        /// Why the dial failed.
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Endpoint {
    Unix(String),
    #[cfg(feature = "tcp")]
    Tcp(String),
    #[cfg(feature = "tls")]
    Tls {
        addr: String,
        certs: std::path::PathBuf,
    },
}

/// The most this crate's own calls buffer from an engine, chosen by the consumer: there is no
/// default, because how much output or JSON is reasonable is the program's policy.
///
/// The limits do not cover:
///
/// * calls made through bollard, [`negotiate`]'s `/version` and streams given to
///   [`pump_stream`](crate::pump_stream) included: bollard collects whole bodies and has no limit
///   option;
/// * direct reads of an [`ExecStream`](crate::exec::ExecStream), which buffers nothing itself: a
///   caller that decodes one passes [`Limits::output_frame`] to its
///   [`Demuxer`](crate::demux::Demuxer);
/// * the transport and queued data: hyper's read buffers, and output waiting in a channel, which
///   its `capacity` bounds in frames and where each `Bytes` can keep its parent allocation alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// A whole response body read by this crate: a refusal, the `wait` answer, and the `exec`,
    /// `stats`, `raw_get`, `raw_request` and `raw_spec` answers.
    pub response_body: NonZeroUsize,
    /// One newline-delimited `/events` record, every byte before its newline counted.
    pub event_record: NonZeroUsize,
    /// The payload of one multiplexed output frame, without its 8-byte header. Not a buffer size.
    pub output_frame: NonZeroUsize,
}

/// The limits of the crate's own tests, far above anything they send.
#[cfg(test)]
pub(crate) const TEST_LIMITS: Limits = Limits {
    response_body: NonZeroUsize::new(16 * 1024 * 1024).unwrap(),
    event_record: NonZeroUsize::new(1024 * 1024).unwrap(),
    output_frame: NonZeroUsize::new(16 * 1024 * 1024).unwrap(),
};

/// How to reach an engine and how the client behaves; build it with [`Config::unix`] or
/// [`Config::from_env`], then [`connect`] it.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub(crate) endpoint: Endpoint,
    /// The daemon host as given, moby's `DaemonHost`.
    host: String,
    pub(crate) api_version: Option<ClientVersion>,
    /// The version [`negotiate`] settled on, in the `Config` it returns for that client.
    pub(crate) negotiated: Option<ClientVersion>,
    pub(crate) user_agent: Option<String>,
    header_timeout: Option<Duration>,
    limits: Limits,
}

impl Config {
    /// The unix socket at `path`; a leading `unix://` is dropped, as bollard does. `limits` bounds
    /// what this crate's calls buffer from the engine.
    #[must_use]
    pub fn unix(path: impl Into<String>, limits: Limits) -> Self {
        let path = path.into();
        let (path, host) = match path.strip_prefix("unix://") {
            Some(stripped) => (stripped.to_owned(), path.clone()),
            None => (path.clone(), format!("unix://{path}")),
        };
        Self::new(Endpoint::Unix(path), host, limits)
    }

    /// The engine `DOCKER_HOST` names (`unix://`, and with `tcp` also `tcp://` and `http://`, with
    /// `tls` also `https://`), `/var/run/docker.sock` when unset, and `DOCKER_API_VERSION`.
    ///
    /// A `tcp://` host is spoken to over TLS when `DOCKER_TLS_VERIFY` is set to anything
    /// non-empty, `0` included, as moby does; TLS then reads its `key.pem`, `cert.pem` and
    /// `ca.pem` from `DOCKER_CERT_PATH`, or `$HOME/.docker` when that is unset, as moby does, and
    /// trusts `ca.pem` alone, not the system's roots: [`connect`] refuses a directory without one. A
    /// unix host ignores both. Without `DOCKER_TLS_VERIFY`, a `tcp://` host is plain TCP and
    /// `DOCKER_CERT_PATH` is ignored, as moby does. An `http://` host with `DOCKER_TLS_VERIFY`
    /// set is refused, the two contradicting each other; `https://` is always TLS. An empty variable counts as unset.
    /// `DOCKER_TLS` (TLS without verification) is not supported and is refused rather than
    /// ignored.
    ///
    /// `getenv` is the caller's lookup, `|name| std::env::var(name).ok()` for the process.
    /// `limits` bounds what this crate's calls buffer from the engine.
    ///
    /// # Errors
    ///
    /// [`ConnectError::Invalid`] for an unknown scheme, an empty address, TLS with
    /// neither `DOCKER_CERT_PATH` nor `HOME` set, or a `DOCKER_API_VERSION` that is not
    /// `<major>.<minor>`; [`ConnectError::Unsupported`] for TCP or TLS this build lacks, or
    /// `DOCKER_TLS` set.
    pub fn from_env(
        getenv: impl Fn(&str) -> Option<String>,
        limits: Limits,
    ) -> Result<Self, ConnectError> {
        let var = |name: &str| getenv(name).filter(|value| !value.is_empty());
        if var("DOCKER_TLS").is_some() {
            return Err(ConnectError::Unsupported("DOCKER_TLS (unverified TLS)"));
        }
        let host = var("DOCKER_HOST").unwrap_or_else(|| DEFAULT_HOST.to_owned());
        let endpoint = if let Some(path) = host.strip_prefix("unix://") {
            if path.is_empty() {
                return Err(invalid(format!("DOCKER_HOST {host:?} names no socket")));
            }
            Endpoint::Unix(path.to_owned())
        } else if let Some((address, tls)) = host
            .strip_prefix("tcp://")
            .map(|rest| (rest, var("DOCKER_TLS_VERIFY").is_some()))
            .or_else(|| host.strip_prefix("http://").map(|rest| (rest, false)))
            .or_else(|| host.strip_prefix("https://").map(|rest| (rest, true)))
        {
            if address.is_empty() {
                return Err(invalid(format!("DOCKER_HOST {host:?} names no address")));
            }
            if host.starts_with("http://") && var("DOCKER_TLS_VERIFY").is_some() {
                return Err(invalid(format!(
                    "DOCKER_HOST {host:?} says plain HTTP but DOCKER_TLS_VERIFY asks for TLS: \
                     use tcp:// or https://, or unset DOCKER_TLS_VERIFY"
                )));
            }
            let certs = var("DOCKER_CERT_PATH")
                .or_else(|| var("HOME").map(|home| format!("{home}/.docker")));
            remote(address, tls, certs)?
        } else {
            return Err(invalid(format!(
                "DOCKER_HOST {host:?} has an unknown scheme"
            )));
        };
        let mut config = Self::new(endpoint, host, limits);
        config.api_version = var("DOCKER_API_VERSION")
            .map(|version| parse_version(&version))
            .transpose()?;
        Ok(config)
    }

    /// The API version to speak, fixed: every request goes to `/v<major>.<minor>/...`, and
    /// [`negotiate`] leaves it alone, as `DOCKER_API_VERSION` does for the docker CLI. Without it
    /// requests are sent unversioned (the engine answers at its newest API) until [`negotiate`]
    /// settles one, the engine's or bollard's default when that is lower.
    ///
    /// # Errors
    ///
    /// [`ConnectError::Invalid`] unless `version` is `<major>.<minor>`.
    pub fn api_version(mut self, version: &str) -> Result<Self, ConnectError> {
        self.api_version = Some(parse_version(version)?);
        Ok(self)
    }

    /// The `User-Agent` of every request, through bollard's request modifier (which bollard's
    /// builders have no setter for). bollard keeps one modifier per client, so a program that
    /// installs its own replaces this one.
    #[must_use]
    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    /// bollard's timeout for the response headers, in whole seconds (at least one): the body is
    /// outside it, which is what [`bounded`](crate::bounded) is for. 120 seconds when unset, as
    /// bollard's.
    #[must_use]
    pub fn response_header_timeout(mut self, timeout: Duration) -> Self {
        self.header_timeout = Some(timeout);
        self
    }

    /// The daemon host as configured, moby's `DaemonHost`: `DOCKER_HOST` as written (an
    /// `http://` host stays `http://`), `unix:///var/run/docker.sock` when unset, or
    /// `unix://<path>` for [`Config::unix`]. The dial failures name it.
    #[must_use]
    pub fn daemon_host(&self) -> &str {
        &self.host
    }

    /// The limits this client's calls buffer under.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    fn new(endpoint: Endpoint, host: String, limits: Limits) -> Self {
        Self {
            endpoint,
            host,
            api_version: None,
            negotiated: None,
            user_agent: None,
            header_timeout: None,
            limits,
        }
    }
}

/// Builds the client for `config`. Nothing is sent until the first call.
///
/// The requests carry the version `config` fixes or [`negotiate`] recorded in it, else none. Settle
/// one with [`negotiate`], not with bollard's `negotiate_version` on this client: over TCP and TLS
/// that one leaves the requests unversioned when it settles on bollard's default.
///
/// # Errors
///
/// [`ConnectError::Invalid`] for a `User-Agent` no header can carry, [`ConnectError::Dial`] for a
/// unix socket that does not exist or sits behind a closed directory (worded as moby's client words that dial, naming
/// [`Config::daemon_host`]), [`ConnectError::Client`] for a TLS file that is
/// missing or cannot be read.
pub fn connect(config: Config) -> Result<Docker, ConnectError> {
    let seconds = config
        .header_timeout
        .map_or(DEFAULT_HEADER_SECS, |timeout| timeout.as_secs().max(1));
    let version = sent_version(&config);
    let docker = match config.endpoint {
        Endpoint::Unix(path) => unix(&path, seconds, version).map_err(|error| {
            if !matches!(error, BollardError::SocketNotFoundError(_)) {
                return ConnectError::Client(error);
            }
            // bollard checks that the path exists; moby dials it at the first call, which
            // fails as the path's lookup does (permission denied behind a closed directory).
            ConnectError::Dial {
                host: config.host.clone(),
                source: std::io::Error::new(
                    std::fs::metadata(&path)
                        .err()
                        .map_or(std::io::ErrorKind::NotFound, |lookup| lookup.kind()),
                    error,
                ),
            }
        })?,
        #[cfg(feature = "tcp")]
        Endpoint::Tcp(addr) => crate::transport::tcp(&addr, seconds, version)?,
        #[cfg(feature = "tls")]
        Endpoint::Tls { addr, certs } => crate::transport::tls(&addr, certs, seconds, version)?,
    };
    let Some(user_agent) = parse_user_agent(config.user_agent.as_deref())? else {
        return Ok(docker);
    };
    Ok(docker.with_request_modifier(move |mut request| {
        request.headers_mut().insert(USER_AGENT, user_agent.clone());
        request
    }))
}

/// bollard's client for the socket at `path`, its requests under `version`, or unversioned for
/// `None`: bollard pins any version a constructor is given, and `connect_with_host` is the one
/// that takes a path and no version (it reads nothing from the environment for a unix host).
fn unix(path: &str, seconds: u64, version: Option<ClientVersion>) -> Result<Docker, BollardError> {
    match version {
        Some(version) => Docker::connect_with_unix(path, seconds, &version),
        None => Docker::connect_with_host(&format!("unix://{path}"))
            .map(|docker| docker.with_timeout(Duration::from_secs(seconds))),
    }
}

/// The API version the requests of a client carry, the one rule for bollard's calls (the version
/// [`connect`] pins) and for the header-awaiting streaming calls: the version `config` fixes; else
/// the version [`negotiate`] settled on, even when it is bollard's default; else none (before any
/// negotiation), the engine's newest API.
pub(crate) fn sent_version(config: &Config) -> Option<ClientVersion> {
    config.api_version.or(config.negotiated)
}

/// Settles the API version: left as it is when `config` fixed one, else lowered to the engine's
/// (bollard's `negotiate_version`, one `GET /version`, sent unversioned) and sent on every request
/// of the returned client after it, whether or not the engine had to lower it (a newer engine is
/// then spoken to at bollard's default, not at its own newest). `config` must be the one `docker`
/// was connected from (or a clone).
///
/// Unless the version is fixed, the negotiation runs on a fresh client built from `config` and
/// `docker` is dropped: a client (or `Config`) from an earlier negotiation carries that version,
/// and asking `/version` through it would fail once an upgraded engine no longer supports it. So
/// renegotiating with the pair an earlier call returned starts over, from bollard's default.
///
/// Returns the client and the [`Config`] that goes with it: that one records the negotiated
/// version, so the streaming calls ([`wait`](crate::attach::wait),
/// [`events_established`](crate::events_established)) send the prefix the client's own calls do.
/// Pass it to them, not the one given here; the version belongs to that pair, so other clients and
/// clones of the original `Config` are not affected.
///
/// # Errors
///
/// The `GET /version` failure, sorted into its kind; the call is not bounded, wrap it in
/// [`bounded`](crate::bounded) for a whole-call timeout (`negotiate_version` takes `docker` by
/// value, so it cannot be wrapped here without losing the client on a timeout).
pub async fn negotiate(docker: Docker, config: &Config) -> Result<(Docker, Config), Error> {
    if config.api_version.is_some() {
        return Ok((docker, config.clone()));
    }
    drop(docker);
    let mut config = config.clone();
    config.negotiated = None;
    let fresh = connect(config.clone()).map_err(Error::connect)?;
    let settled = fresh.negotiate_version().await.map_err(Error::from)?;
    config.negotiated = Some(settled.client_version());
    // Connected again rather than `settled` returned: over TCP and TLS `fresh`'s transport is the
    // one for a client with no version. Nothing is sent, and `connect` stays the one place where a
    // config becomes a client.
    let docker = connect(config.clone()).map_err(Error::connect)?;
    Ok((docker, config))
}

fn parse_user_agent(text: Option<&str>) -> Result<Option<HeaderValue>, ConnectError> {
    text.map(|text| {
        HeaderValue::from_str(text)
            .map_err(|error| invalid(format!("user agent {text:?}: {error}")))
    })
    .transpose()
}

fn invalid(message: String) -> ConnectError {
    ConnectError::Invalid(message)
}

pub(crate) fn parse_version(version: &str) -> Result<ClientVersion, ConnectError> {
    let number = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<usize>().ok())
            .flatten()
    };
    version
        .split_once('.')
        .and_then(|(major, minor)| {
            Some(ClientVersion {
                major_version: number(major)?,
                minor_version: number(minor)?,
            })
        })
        .ok_or_else(|| invalid(format!("API version {version:?} is not <major>.<minor>")))
}

#[cfg(feature = "tls")]
fn remote(address: &str, tls: bool, certs: Option<String>) -> Result<Endpoint, ConnectError> {
    if !tls {
        return Ok(Endpoint::Tcp(format!("tcp://{address}")));
    }
    let certs = certs.ok_or_else(|| invalid("neither DOCKER_CERT_PATH nor HOME is set, so there is nowhere to read the TLS certificates from".to_owned()))?;
    Ok(Endpoint::Tls {
        addr: format!("tcp://{address}"),
        certs: certs.into(),
    })
}

#[cfg(all(feature = "tcp", not(feature = "tls")))]
fn remote(address: &str, tls: bool, _certs: Option<String>) -> Result<Endpoint, ConnectError> {
    if tls {
        return Err(ConnectError::Unsupported("TLS"));
    }
    Ok(Endpoint::Tcp(format!("tcp://{address}")))
}

#[cfg(not(feature = "tcp"))]
fn remote(_address: &str, _tls: bool, _certs: Option<String>) -> Result<Endpoint, ConnectError> {
    Err(ConnectError::Unsupported("TCP"))
}
