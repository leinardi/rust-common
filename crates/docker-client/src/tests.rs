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

use std::collections::HashMap;
use std::time::Duration;

use bollard::Docker;
use bollard::errors::Error as BollardError;
use futures_util::stream;
use tokio::net::UnixListener;
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::test_util::{FakeEngine, Reply};
use crate::*;

fn client(engine: &FakeEngine) -> Docker {
    connect(Config::unix(
        engine.socket().to_str().unwrap(),
        crate::config::TEST_LIMITS,
    ))
    .unwrap()
}

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    move |name| map.get(name).cloned()
}

async fn inspect(docker: &Docker, id: &str) -> Result<(), Error> {
    bounded(Duration::from_secs(5), docker.inspect_container(id, None))
        .await
        .map(|_| ())
}

#[tokio::test]
async fn a_404_is_not_found_and_a_409_a_conflict() {
    let engine = FakeEngine::start(&[
        ("/containers/gone/json", Reply::not_found()),
        ("/containers/taken/json", Reply::conflict()),
        ("/containers/broken/json", Reply::error(500, "boom")),
    ])
    .unwrap();
    let docker = client(&engine);
    let gone = inspect(&docker, "gone").await.unwrap_err();
    assert_eq!(gone.kind(), ErrorKind::NotFound);
    assert!(gone.to_string().contains("No such object"), "{gone}");
    let taken = inspect(&docker, "taken").await.unwrap_err();
    assert_eq!(taken.kind(), ErrorKind::Conflict);
    let broken = inspect(&docker, "broken").await.unwrap_err();
    assert_eq!(broken.kind(), ErrorKind::Other);
    // A route the engine does not know is a 404 as well.
    let unknown = inspect(&docker, "other").await.unwrap_err();
    assert_eq!(unknown.kind(), ErrorKind::NotFound);
    assert!(matches!(
        unknown.engine(),
        Some(BollardError::DockerResponseServerError {
            status_code: 404,
            ..
        })
    ));
}

#[tokio::test]
async fn a_refused_connection_is_unavailable() {
    let engine = FakeEngine::start(&[]).unwrap();
    let socket = engine.socket().with_file_name("refused.sock");
    // A socket file nobody listens on: the connection is refused.
    drop(UnixListener::bind(&socket).unwrap());
    let docker = connect(Config::unix(
        socket.to_str().unwrap(),
        crate::config::TEST_LIMITS,
    ))
    .unwrap();
    let error = inspect(&docker, "x").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unavailable, "{error}");
    assert!(std::error::Error::source(&error).is_some());
}

#[tokio::test]
async fn a_missing_socket_is_refused_at_connect() {
    let error = connect(Config::unix(
        "/nonexistent/docker.sock",
        crate::config::TEST_LIMITS,
    ))
    .unwrap_err();
    let ConnectError::Dial { host, source } = &error else {
        panic!("not a dial failure: {error:?}");
    };
    assert_eq!(host, "unix:///nonexistent/docker.sock");
    assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(
        error.to_string(),
        "failed to connect to the docker API at unix:///nonexistent/docker.sock; check if the \
         path is correct and if the daemon is running: dial unix /nonexistent/docker.sock: \
         connect: no such file or directory"
    );
}

#[test]
fn the_daemon_host_is_kept_as_given() {
    assert_eq!(
        Config::unix("/s", crate::config::TEST_LIMITS).daemon_host(),
        "unix:///s"
    );
    assert_eq!(
        Config::unix("unix:///s", crate::config::TEST_LIMITS).daemon_host(),
        "unix:///s"
    );
    let default = Config::from_env(env(&[]), crate::config::TEST_LIMITS).unwrap();
    assert_eq!(default.daemon_host(), "unix:///var/run/docker.sock");
    let unix = Config::from_env(
        env(&[("DOCKER_HOST", "unix:///run/d.sock")]),
        crate::config::TEST_LIMITS,
    )
    .unwrap();
    assert_eq!(unix.daemon_host(), "unix:///run/d.sock");
}

#[cfg(feature = "tcp")]
#[test]
fn a_tcp_or_http_daemon_host_is_kept_as_written() {
    for host in ["tcp://127.0.0.1:2375", "http://127.0.0.1:2375"] {
        let config =
            Config::from_env(env(&[("DOCKER_HOST", host)]), crate::config::TEST_LIMITS).unwrap();
        assert_eq!(config.daemon_host(), host);
    }
}

/// An engine that sends the response headers at once and then stalls in the body: the call fails
/// with a timeout after the bound, not whenever the body ends. bollard's own timeout stops at the
/// headers.
#[tokio::test]
async fn a_stalled_body_times_out() {
    let engine = FakeEngine::start(&[("/containers/json", Reply::Stalled)]).unwrap();
    let docker = client(&engine);
    let timeout = Duration::from_millis(300);
    let started = Instant::now();
    let error = bounded(timeout, docker.list_containers(None))
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(error.kind(), ErrorKind::Timeout);
    assert!(error.engine().is_none());
    assert!(elapsed >= timeout, "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}

/// A stream that never yields and tells when it is dropped, which is when the pump's task ended.
fn idle_stream() -> (
    impl futures_util::Stream<Item = Result<u8, BollardError>> + Send,
    oneshot::Receiver<()>,
) {
    struct Guard(Option<oneshot::Sender<()>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }
    let (sender, dropped) = oneshot::channel();
    let items = stream::unfold(Guard(Some(sender)), |guard| async move {
        std::future::pending::<()>().await;
        Some((Ok(0), guard))
    });
    (items, dropped)
}

async fn ended(dropped: oneshot::Receiver<()>) {
    tokio::time::timeout(Duration::from_secs(5), dropped)
        .await
        .expect("the pump's task did not end")
        .unwrap();
}

#[tokio::test]
async fn the_pump_stops_when_the_receiver_is_dropped() {
    let (items, dropped) = idle_stream();
    let receiver = pump_stream(items, 4, CancellationToken::new());
    drop(receiver);
    ended(dropped).await;
}

#[tokio::test]
async fn the_pump_stops_when_cancelled() {
    let (items, dropped) = idle_stream();
    let cancel = CancellationToken::new();
    let mut receiver = pump_stream(items, 4, cancel.clone());
    cancel.cancel();
    ended(dropped).await;
    assert!(receiver.recv().await.is_none());
}

#[tokio::test]
async fn the_pump_stops_when_cancelled_with_a_full_unread_channel() {
    let items = stream::repeat_with(|| Ok::<_, BollardError>(1_u8));
    let cancel = CancellationToken::new();
    let mut receiver = pump_stream(items, 1, cancel.clone());
    // Let the task fill the channel and block on the send, then cancel.
    tokio::task::yield_now().await;
    cancel.cancel();
    while receiver.recv().await.is_some() {}
}

#[tokio::test]
async fn the_pump_sorts_errors_and_goes_on() {
    let items = stream::iter([Ok(1_u8), Err(BollardError::RequestTimeoutError), Ok(2)]);
    let mut receiver = pump_stream(items, 0, CancellationToken::new());
    assert_eq!(receiver.recv().await.unwrap().unwrap(), 1);
    assert_eq!(
        receiver.recv().await.unwrap().unwrap_err().kind(),
        ErrorKind::Timeout
    );
    assert_eq!(receiver.recv().await.unwrap().unwrap(), 2);
    assert!(receiver.recv().await.is_none());
}

#[tokio::test]
async fn an_event_stream_that_closes_ends_the_pump() {
    let engine = FakeEngine::start(&[(
        "/events",
        Reply::events(&[
            r#"{"Type":"container","Action":"start"}"#,
            r#"{"Type":"container","Action":"die"}"#,
        ]),
    )])
    .unwrap();
    let docker = client(&engine);
    let mut receiver = pump_stream(docker.events(None), 4, CancellationToken::new());
    let mut actions = Vec::new();
    while let Some(event) = receiver.recv().await {
        actions.push(event.unwrap().action.unwrap());
    }
    assert_eq!(actions, ["start", "die"]);
}

#[tokio::test]
async fn event_parameters_reach_the_engine() {
    let engine = FakeEngine::start(&[("/events", Reply::events(&[]))]).unwrap();
    let docker = client(&engine);
    let filters = HashMap::from([("type", vec!["container"])]);
    let options = bollard::query_parameters::EventsOptionsBuilder::new()
        .since("1700000000")
        .filters(&filters)
        .build();
    let mut receiver = pump_stream(docker.events(Some(options)), 4, CancellationToken::new());
    assert!(receiver.recv().await.is_none());
    let requests = engine.requests();
    let query = requests[0].query();
    assert!(query.contains("since=1700000000"), "{query}");
    assert!(
        query.contains("filters=%7B%22type%22%3A%5B%22container%22%5D%7D"),
        "{query}"
    );
}

#[tokio::test]
async fn a_304_is_a_success_not_an_error() {
    // bollard counts 304 Not Modified as a success: a start of a running container, a stop of a
    // stopped one, return Ok, so there is no error kind for it.
    let engine = FakeEngine::start(&[
        ("/containers/c/start", Reply::status(304)),
        ("/containers/c/stop", Reply::status(304)),
    ])
    .unwrap();
    let docker = client(&engine);
    bounded(Duration::from_secs(5), docker.start_container("c", None))
        .await
        .unwrap();
    let options = bollard::query_parameters::StopContainerOptionsBuilder::new()
        .t(7)
        .build();
    bounded(
        Duration::from_secs(5),
        docker.stop_container("c", Some(options)),
    )
    .await
    .unwrap();
    let requests = engine.requests();
    assert_eq!(requests[1].query(), "t=7");
}

#[tokio::test]
async fn the_user_agent_is_sent_and_a_bad_one_refused() {
    let engine = FakeEngine::start(&[("/_ping", Reply::ok("OK"))]).unwrap();
    let socket = engine.socket().to_str().unwrap();
    let docker =
        connect(Config::unix(socket, crate::config::TEST_LIMITS).user_agent("tool/1.2")).unwrap();
    docker.ping().await.unwrap();
    let requests = engine.requests();
    assert_eq!(requests[0].header("user-agent"), Some("tool/1.2"));
    let bad =
        connect(Config::unix(socket, crate::config::TEST_LIMITS).user_agent("a\nb")).unwrap_err();
    assert!(matches!(bad, ConnectError::Invalid(_)), "{bad}");
}

#[tokio::test]
async fn a_fixed_version_is_kept_and_otherwise_negotiated() {
    let engine = FakeEngine::start(&[("/version", Reply::ok(r#"{"ApiVersion":"1.41"}"#))]).unwrap();
    let socket = engine.socket().to_str().unwrap();

    let fixed = Config::unix(socket, crate::config::TEST_LIMITS)
        .api_version("1.44")
        .unwrap();
    let (docker, _) = negotiate(connect(fixed.clone()).unwrap(), &fixed)
        .await
        .unwrap();
    assert_eq!(docker.client_version().to_string(), "1.44");
    assert!(engine.requests().is_empty());

    let open = Config::unix(socket, crate::config::TEST_LIMITS);
    let (docker, _) = negotiate(connect(open.clone()).unwrap(), &open)
        .await
        .unwrap();
    assert_eq!(docker.client_version().to_string(), "1.41");
    assert_eq!(engine.requests().len(), 1);
}

#[test]
fn from_env_defaults_to_the_standard_socket_and_ignores_empty_variables() {
    let config = Config::from_env(
        env(&[("DOCKER_HOST", ""), ("DOCKER_API_VERSION", "")]),
        crate::config::TEST_LIMITS,
    )
    .unwrap();
    assert_eq!(
        config.endpoint,
        crate::config::Endpoint::Unix("/var/run/docker.sock".to_owned())
    );
    assert!(config.api_version.is_none());
}

#[test]
fn from_env_reads_a_unix_host_and_the_api_version() {
    let config = Config::from_env(
        env(&[
            ("DOCKER_HOST", "unix:///run/user/1000/docker.sock"),
            ("DOCKER_API_VERSION", "1.43"),
            // A unix host needs no TLS.
            ("DOCKER_TLS_VERIFY", "1"),
        ]),
        crate::config::TEST_LIMITS,
    )
    .unwrap();
    assert_eq!(
        config.endpoint,
        crate::config::Endpoint::Unix("/run/user/1000/docker.sock".to_owned())
    );
    let version = config.api_version.unwrap();
    assert_eq!((version.major_version, version.minor_version), (1, 43));
}

#[test]
fn from_env_refuses_what_is_not_an_address_or_a_version() {
    for host in ["unix://", "tcp://", "ftp://x", "/var/run/docker.sock"] {
        let error = Config::from_env(env(&[("DOCKER_HOST", host)]), crate::config::TEST_LIMITS)
            .unwrap_err();
        assert!(matches!(error, ConnectError::Invalid(_)), "{host}: {error}");
    }
    for version in ["1", "1.", ".43", "1.x", "1.2.3", "v1.43", "-1.43", "+1.43"] {
        let error = Config::from_env(
            env(&[("DOCKER_API_VERSION", version)]),
            crate::config::TEST_LIMITS,
        )
        .unwrap_err();
        assert!(
            matches!(error, ConnectError::Invalid(_)),
            "{version}: {error}"
        );
    }
    assert!(
        Config::unix("/s", crate::config::TEST_LIMITS)
            .api_version("1.43")
            .is_ok()
    );
    assert!(
        Config::unix("/s", crate::config::TEST_LIMITS)
            .api_version("x")
            .is_err()
    );
}

#[cfg(not(feature = "tcp"))]
#[test]
fn from_env_needs_the_tcp_feature_for_a_tcp_host() {
    for host in ["tcp://127.0.0.1:2375", "http://h:1", "https://h:2376"] {
        let error = Config::from_env(env(&[("DOCKER_HOST", host)]), crate::config::TEST_LIMITS)
            .unwrap_err();
        assert!(
            matches!(error, ConnectError::Unsupported(_)),
            "{host}: {error}"
        );
    }
}

#[test]
fn from_env_refuses_a_plain_http_host_with_tls_verify() {
    for verify in ["1", "0"] {
        let error = Config::from_env(
            env(&[
                ("DOCKER_HOST", "http://h:2375"),
                ("DOCKER_TLS_VERIFY", verify),
            ]),
            crate::config::TEST_LIMITS,
        )
        .unwrap_err();
        let ConnectError::Invalid(text) = &error else {
            panic!("{error:?}");
        };
        assert!(
            text.contains("http://") && text.contains("DOCKER_TLS_VERIFY"),
            "{text}"
        );
    }
}

#[cfg(feature = "tcp")]
#[test]
fn from_env_reads_a_tcp_host() {
    for host in ["tcp://127.0.0.1:2375", "http://127.0.0.1:2375"] {
        let config =
            Config::from_env(env(&[("DOCKER_HOST", host)]), crate::config::TEST_LIMITS).unwrap();
        assert_eq!(
            config.endpoint,
            crate::config::Endpoint::Tcp("tcp://127.0.0.1:2375".to_owned())
        );
        connect(config).unwrap();
    }
}

#[cfg(all(feature = "tcp", not(feature = "tls")))]
#[test]
fn from_env_needs_the_tls_feature_for_tls() {
    for pairs in [
        &[("DOCKER_HOST", "https://h:2376")][..],
        &[("DOCKER_HOST", "tcp://h:2376"), ("DOCKER_TLS_VERIFY", "1")][..],
    ] {
        let error = Config::from_env(env(pairs), crate::config::TEST_LIMITS).unwrap_err();
        assert!(matches!(error, ConnectError::Unsupported(_)), "{error}");
    }
}

#[cfg(feature = "tls")]
#[test]
fn from_env_reads_tls_from_the_cert_path() {
    let expected = crate::config::Endpoint::Tls {
        addr: "tcp://h:2376".to_owned(),
        certs: "/certs".into(),
    };
    for pairs in [
        &[
            ("DOCKER_HOST", "tcp://h:2376"),
            ("DOCKER_TLS_VERIFY", "1"),
            ("DOCKER_CERT_PATH", "/certs"),
        ][..],
        &[
            ("DOCKER_HOST", "https://h:2376"),
            ("DOCKER_CERT_PATH", "/certs"),
        ][..],
    ] {
        assert_eq!(
            Config::from_env(env(pairs), crate::config::TEST_LIMITS)
                .unwrap()
                .endpoint,
            expected
        );
    }
    // An unset or empty DOCKER_CERT_PATH falls back to $HOME/.docker, as moby does; with no HOME
    // either, there is nowhere to read from. Any non-empty DOCKER_TLS_VERIFY counts, `0` too.
    let home = crate::config::Endpoint::Tls {
        addr: "tcp://h:2376".to_owned(),
        certs: "/home/u/.docker".into(),
    };
    for pairs in [
        &[
            ("DOCKER_HOST", "tcp://h:2376"),
            ("DOCKER_TLS_VERIFY", "0"),
            ("HOME", "/home/u"),
        ][..],
        &[
            ("DOCKER_HOST", "https://h:2376"),
            ("DOCKER_CERT_PATH", ""),
            ("HOME", "/home/u"),
        ][..],
    ] {
        assert_eq!(
            Config::from_env(env(pairs), crate::config::TEST_LIMITS)
                .unwrap()
                .endpoint,
            home
        );
    }
    for pairs in [
        &[("DOCKER_HOST", "tcp://h:2376"), ("DOCKER_TLS_VERIFY", "1")][..],
        &[("DOCKER_HOST", "https://h:2376"), ("DOCKER_CERT_PATH", "")][..],
    ] {
        let error = Config::from_env(env(pairs), crate::config::TEST_LIMITS).unwrap_err();
        assert!(matches!(error, ConnectError::Invalid(_)), "{error}");
    }
    // Without DOCKER_TLS_VERIFY a tcp host stays plain, certificates or not.
    let plain = Config::from_env(
        env(&[
            ("DOCKER_HOST", "tcp://h:2375"),
            ("DOCKER_CERT_PATH", "/certs"),
        ]),
        crate::config::TEST_LIMITS,
    )
    .unwrap();
    assert_eq!(
        plain.endpoint,
        crate::config::Endpoint::Tcp("tcp://h:2375".to_owned())
    );
}

#[cfg(feature = "attach")]
mod attach_tests {
    use super::*;
    use crate::attach::{Output, WaitCondition, attach, wait};
    use crate::demux::Framing;

    const SECS: Duration = Duration::from_secs(5);

    fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![kind, 0, 0, 0];
        bytes.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    async fn attached(
        engine: &FakeEngine,
        id: &str,
        framing: Framing,
        cancel: CancellationToken,
    ) -> Result<tokio::sync::mpsc::Receiver<Result<Output, Error>>, Error> {
        attach(&config_of(engine), id, framing, SECS, 4, cancel).await
    }

    /// The next output, failing the test rather than hanging when none comes.
    async fn next(
        receiver: &mut tokio::sync::mpsc::Receiver<Result<Output, Error>>,
    ) -> Option<Result<Output, Error>> {
        tokio::time::timeout(SECS, receiver.recv())
            .await
            .expect("the output came in time")
    }

    #[tokio::test]
    async fn attach_splits_stdout_from_stderr_and_closes_with_the_stream() {
        let mut stream = frame(1, b"out");
        stream.extend(frame(2, b"err"));
        let engine =
            FakeEngine::start(&[("/containers/c/attach", Reply::upgrade(&stream))]).unwrap();
        let mut receiver = attached(&engine, "c", Framing::Multiplexed, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            next(&mut receiver).await.unwrap().unwrap(),
            Output::Stdout(b"out".to_vec())
        );
        assert_eq!(
            next(&mut receiver).await.unwrap().unwrap(),
            Output::Stderr(b"err".to_vec())
        );
        assert!(next(&mut receiver).await.is_none());
    }

    /// The request is moby client v0.6.2's `ContainerAttach` with `Stream`, `Stdout` and
    /// `Stderr`: the query's keys sorted as `url.Values.Encode` sorts them, `text/plain`, no body,
    /// and the connection asked to be taken over.
    #[tokio::test]
    async fn attach_sends_moby_s_request() {
        let engine =
            FakeEngine::start(&[("/containers/c/attach", Reply::upgrade(&frame(1, b"x")))])
                .unwrap();
        let mut receiver = attached(
            &engine,
            " c\n",
            Framing::Multiplexed,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let _ = next(&mut receiver).await;
        let requests = engine.requests();
        let request = &requests[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.path(), "/containers/c/attach");
        assert_eq!(request.query(), "stderr=1&stdout=1&stream=1");
        assert_eq!(request.header("content-type"), Some("text/plain"));
        assert_eq!(request.header("connection"), Some("Upgrade"));
        assert_eq!(request.header("upgrade"), Some("tcp"));
        // hyper sends no length for an empty body (moby's Go request says 0; see the module doc).
        assert_eq!(request.header("content-length"), None);
        assert!(request.body.is_empty());
    }

    /// A TTY stream is raw: chunks that start with a multiplexing stream byte arrive byte for
    /// byte, as stdout, and each as soon as it is in (the session stays open after it, so a
    /// reader waiting for a frame's worth of bytes would hang).
    #[tokio::test]
    async fn attach_reads_a_raw_stream_byte_for_byte_and_unbuffered() {
        for output in [
            b"\x01\x00\x00\x00\x00\x00\x00\x09raw".as_slice(),
            b"\x02err?",
        ] {
            let engine = FakeEngine::start(&[(
                "/containers/t/attach",
                Reply::Session {
                    output: output.to_vec(),
                    echo: false,
                },
            )])
            .unwrap();
            let mut receiver = attached(&engine, "t", Framing::Raw, CancellationToken::new())
                .await
                .unwrap();
            let mut read = Vec::new();
            while read.len() < output.len() {
                match next(&mut receiver).await.unwrap().unwrap() {
                    Output::Stdout(bytes) => read.extend(bytes),
                    Output::Stderr(bytes) => panic!("a raw stream has no stderr: {bytes:?}"),
                }
            }
            assert_eq!(read, output);
        }
    }

    /// A multiplexed frame whose payload starts with `\x01` is one stdout piece, intact.
    #[tokio::test]
    async fn attach_keeps_a_multiplexed_line_starting_with_a_stream_byte() {
        let engine = FakeEngine::start(&[(
            "/containers/c/attach",
            Reply::upgrade(&frame(1, b"\x01line\n")),
        )])
        .unwrap();
        let mut receiver = attached(&engine, "c", Framing::Multiplexed, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            next(&mut receiver).await.unwrap().unwrap(),
            Output::Stdout(b"\x01line\n".to_vec())
        );
        assert!(next(&mut receiver).await.is_none());
    }

    /// An error the engine sends in the stream is the last item.
    #[tokio::test]
    async fn attach_ends_with_an_error_from_the_engine() {
        let mut stream = frame(1, b"out");
        stream.extend(frame(3, b"boom"));
        stream.extend(frame(1, b"never"));
        let engine =
            FakeEngine::start(&[("/containers/c/attach", Reply::upgrade(&stream))]).unwrap();
        let mut receiver = attached(&engine, "c", Framing::Multiplexed, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            next(&mut receiver).await.unwrap().unwrap(),
            Output::Stdout(b"out".to_vec())
        );
        let error = next(&mut receiver).await.unwrap().unwrap_err();
        assert!(
            error
                .to_string()
                .ends_with("error from daemon in stream: boom"),
            "{error}"
        );
        assert!(next(&mut receiver).await.is_none());
    }

    /// An oversized frame ends the stream from its header, while the peer stays open.
    #[tokio::test]
    async fn attach_refuses_an_oversized_frame_while_the_peer_stays_open() {
        let engine = FakeEngine::start(&[(
            "/containers/c/attach",
            Reply::Session {
                output: vec![1, 0, 0, 0, 0, 0, 0, 5],
                echo: false,
            },
        )])
        .unwrap();
        let limits = Limits {
            output_frame: std::num::NonZeroUsize::new(4).unwrap(),
            ..crate::config::TEST_LIMITS
        };
        let config = Config::unix(engine.socket().to_str().unwrap(), limits);
        let mut receiver = attach(
            &config,
            "c",
            Framing::Multiplexed,
            SECS,
            4,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let error = next(&mut receiver).await.unwrap().unwrap_err();
        assert!(
            error
                .to_string()
                .ends_with("output frame of 5 bytes exceeds 4 bytes"),
            "{error}"
        );
        assert!(next(&mut receiver).await.is_none());
    }

    /// A wait has no timeout after its headers, so an endless answer must end at the limit.
    #[tokio::test]
    async fn wait_ends_an_endless_answer_at_the_limit() {
        let endless =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabcde\r\n".to_vec();
        let engine = FakeEngine::start(&[("/containers/c/wait", Reply::Held(endless))]).unwrap();
        let limits = Limits {
            response_body: std::num::NonZeroUsize::new(4).unwrap(),
            ..crate::config::TEST_LIMITS
        };
        let config = Config::unix(engine.socket().to_str().unwrap(), limits);
        let receiver = wait(
            &config,
            "c",
            WaitCondition::NextExit,
            SECS,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let error = tokio::time::timeout(SECS, receiver)
            .await
            .expect("the limit ended the wait")
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Other, "{error:?}");
        assert!(
            error
                .to_string()
                .contains("the engine's answer exceeds 4 bytes"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn attach_to_a_missing_container_is_not_found() {
        let engine = FakeEngine::start(&[]).unwrap();
        let error = attached(&engine, "c", Framing::Multiplexed, CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }

    /// The ID is trimmed and escaped in the path as moby's client does; an empty one is refused
    /// before sending.
    #[tokio::test]
    async fn attach_escapes_the_id_and_refuses_an_empty_one() {
        let engine = FakeEngine::start(&[]).unwrap();
        let _ = attached(
            &engine,
            " a?b%c ",
            Framing::Multiplexed,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(engine.requests()[0].path(), "/containers/a%3Fb%25c/attach");
        let error = attached(
            &engine,
            "  ",
            Framing::Multiplexed,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Other);
        assert!(
            error
                .to_string()
                .ends_with("invalid container name or ID: value is empty"),
            "{error}"
        );
        assert_eq!(engine.requests().len(), 1);
    }

    /// Cancelling ends the stream while the container is quiet: what was sent comes through, then
    /// the receiver closes.
    #[tokio::test]
    async fn attach_ends_when_cancelled() {
        let engine = FakeEngine::start(&[(
            "/containers/c/attach",
            Reply::Session {
                output: frame(1, b"first"),
                echo: false,
            },
        )])
        .unwrap();
        let cancel = CancellationToken::new();
        let mut receiver = attached(&engine, "c", Framing::Multiplexed, cancel.clone())
            .await
            .unwrap();
        assert_eq!(
            next(&mut receiver).await.unwrap().unwrap(),
            Output::Stdout(b"first".to_vec())
        );
        cancel.cancel();
        assert!(next(&mut receiver).await.is_none());
    }

    /// The wait escapes the ID in the path as moby's client does.
    #[tokio::test]
    async fn wait_escapes_the_id() {
        let engine = FakeEngine::start(&[]).unwrap();
        let config = config_of(&engine);
        let _ = wait(
            &config,
            "a?b",
            WaitCondition::NotRunning,
            SECS,
            CancellationToken::new(),
        )
        .await;
        let requests = engine.requests();
        assert_eq!(requests[0].path(), "/containers/a%3Fb/wait");
    }

    #[tokio::test]
    async fn wait_answers_an_exit_code_zero_or_not() {
        let engine = FakeEngine::start(&[
            ("/containers/ok/wait", Reply::ok(r#"{"StatusCode":0}"#)),
            ("/containers/bad/wait", Reply::ok(r#"{"StatusCode":3}"#)),
            (
                "/containers/err/wait",
                Reply::ok(r#"{"StatusCode":137,"Error":{"Message":"oom"}}"#),
            ),
        ])
        .unwrap();
        let config = config_of(&engine);
        for (id, code) in [("ok", 0), ("bad", 3), ("err", 137)] {
            let answer = wait(
                &config,
                id,
                WaitCondition::NotRunning,
                SECS,
                CancellationToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(answer.await.unwrap().unwrap(), code, "{id}");
        }
    }

    #[tokio::test]
    async fn wait_sends_the_condition_asked_for() {
        let engine =
            FakeEngine::start(&[("/containers/c/wait", Reply::ok(r#"{"StatusCode":0}"#))]).unwrap();
        let config = config_of(&engine);
        for (condition, query) in [
            (WaitCondition::NotRunning, "condition=not-running"),
            (WaitCondition::NextExit, "condition=next-exit"),
            (WaitCondition::Removed, "condition=removed"),
        ] {
            wait(&config, "c", condition, SECS, CancellationToken::new())
                .await
                .unwrap()
                .await
                .unwrap()
                .unwrap();
            let requests = engine.requests();
            assert_eq!(requests.last().unwrap().query(), query);
            assert_eq!(requests.last().unwrap().method, "POST");
        }
    }

    /// A wait that reaches the engine after the container is gone is a 404: the call itself fails
    /// as `NotFound`, which a `Removed` caller reads as "already removed".
    #[tokio::test]
    async fn wait_removed_on_a_missing_container_delivers_not_found() {
        let engine = FakeEngine::start(&[("/containers/gone/wait", Reply::not_found())]).unwrap();
        let config = config_of(&engine);
        let error = wait(
            &config,
            "gone",
            WaitCondition::Removed,
            SECS,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert_eq!(engine.requests()[0].query(), "condition=removed");
    }

    /// Cancelling ends the task that reads the exit code.
    #[tokio::test]
    async fn wait_ends_when_cancelled() {
        let engine = FakeEngine::start(&[("/containers/c/wait", Reply::Stalled)]).unwrap();
        let config = config_of(&engine);
        let cancel = CancellationToken::new();
        let receiver = wait(&config, "c", WaitCondition::NextExit, SECS, cancel.clone())
            .await
            .unwrap();
        cancel.cancel();
        assert!(receiver.await.is_err());
    }

    /// The call returns once the engine answered the headers, and not before: the engine has the
    /// request by then, so a start made next cannot overtake it. The exit code, sent later, still
    /// arrives; the User-Agent and the version prefix are the client's.
    #[tokio::test]
    async fn wait_returns_after_the_headers_and_before_the_exit() {
        let engine = FakeEngine::start(&[
            (
                "/containers/slow/wait",
                Reply::Delayed {
                    delay: Duration::from_millis(300),
                    reply: Box::new(Reply::HeadersThenBody {
                        body_delay: Duration::from_millis(300),
                        body: r#"{"StatusCode":7}"#.to_owned(),
                    }),
                },
            ),
            ("/containers/slow/start", Reply::status(204)),
        ])
        .unwrap();
        let config = Config::unix(
            engine.socket().to_str().unwrap(),
            crate::config::TEST_LIMITS,
        )
        .api_version("1.41")
        .unwrap()
        .user_agent("tool/1.2");
        let docker = connect(config.clone()).unwrap();
        let begun = Instant::now();
        let receiver = wait(
            &config,
            "slow",
            WaitCondition::NextExit,
            SECS,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let headers_after = begun.elapsed();
        assert!(
            headers_after >= Duration::from_millis(250),
            "{headers_after:?}"
        );
        assert!(
            headers_after < Duration::from_millis(550),
            "{headers_after:?}"
        );
        docker
            .start_container(
                "slow",
                None::<bollard::query_parameters::StartContainerOptions>,
            )
            .await
            .unwrap();
        assert_eq!(receiver.await.unwrap().unwrap(), 7);
        let requests = engine.requests();
        let order: Vec<&str> = requests
            .iter()
            .map(crate::test_util::Request::path)
            .collect();
        assert_eq!(order, ["/containers/slow/wait", "/containers/slow/start"]);
        assert_eq!(
            requests[0].raw_path(),
            "/v1.41/containers/slow/wait?condition=next-exit"
        );
        assert_eq!(requests[0].header("user-agent"), Some("tool/1.2"));
    }

    /// bollard's calls and the header-awaiting ones carry the same prefix after `negotiate`:
    /// the engine's version when it is lower, and bollard's default when the engine answers
    /// exactly that or something newer. Before any negotiation neither carries one.
    #[tokio::test]
    async fn streaming_calls_carry_the_prefix_bollard_calls_do_after_negotiating() {
        let default = bollard::API_DEFAULT_VERSION.to_string();
        let default_prefix = format!("/v{default}");
        for (api, prefix) in [
            (default.as_str(), default_prefix.as_str()),
            ("99.0", default_prefix.as_str()),
            ("1.41", "/v1.41"),
        ] {
            let engine = FakeEngine::start(&[
                (
                    "/version",
                    Reply::ok(&format!(r#"{{"ApiVersion":"{api}"}}"#)),
                ),
                ("/containers/json", Reply::ok("[]")),
                ("/containers/c/wait", Reply::ok(r#"{"StatusCode":0}"#)),
                ("/events", Reply::events(&[])),
            ])
            .unwrap();
            let config = config_of(&engine);
            let (docker, config) = negotiate(connect(config.clone()).unwrap(), &config)
                .await
                .unwrap();
            docker
                .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
                .await
                .unwrap();
            wait(
                &config,
                "c",
                WaitCondition::NextExit,
                SECS,
                CancellationToken::new(),
            )
            .await
            .unwrap();
            let _events = events_established(&config, None, SECS, &CancellationToken::new())
                .await
                .unwrap();
            let paths: Vec<String> = engine
                .requests()
                .iter()
                .skip(1)
                .map(|request| request.raw_path().split('?').next().unwrap().to_owned())
                .collect();
            assert_eq!(
                paths,
                [
                    format!("{prefix}/containers/json"),
                    format!("{prefix}/containers/c/wait"),
                    format!("{prefix}/events"),
                ],
                "{api}"
            );
        }
    }

    /// `Config::unix` takes a `unix://` path as bollard does, and the streaming calls connect to it.
    #[tokio::test]
    async fn a_unix_scheme_path_works_for_streaming_calls() {
        let engine =
            FakeEngine::start(&[("/containers/c/wait", Reply::ok(r#"{"StatusCode":4}"#))]).unwrap();
        let config = Config::unix(
            format!("unix://{}", engine.socket().to_str().unwrap()),
            crate::config::TEST_LIMITS,
        );
        let receiver = wait(
            &config,
            "c",
            WaitCondition::NextExit,
            SECS,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(receiver.await.unwrap().unwrap(), 4);
    }

    /// A token that fired before the call, or fires while it waits for silent headers, ends the
    /// call at once with `Cancelled`, not after the establishment timeout.
    #[tokio::test]
    async fn cancelling_interrupts_the_establishment_of_wait_and_events() {
        let engine = FakeEngine::start(&[
            ("/containers/c/wait", Reply::Silent),
            ("/events", Reply::Silent),
        ])
        .unwrap();
        let config = config_of(&engine);
        let long = Duration::from_secs(30);
        let begun = Instant::now();

        let before = CancellationToken::new();
        before.cancel();
        let error = wait(&config, "c", WaitCondition::NextExit, long, before.clone())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Cancelled);
        let Err(error) = events_established(&config, None, long, &before).await else {
            panic!("established under a cancelled token");
        };
        assert_eq!(error.kind(), ErrorKind::Cancelled);

        let during = CancellationToken::new();
        let canceller = {
            let during = during.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                during.cancel();
            })
        };
        let error = wait(&config, "c", WaitCondition::NextExit, long, during.clone())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Cancelled);
        canceller.await.unwrap();
        assert!(
            begun.elapsed() < Duration::from_secs(5),
            "{:?}",
            begun.elapsed()
        );
    }

    #[tokio::test]
    async fn wait_times_out_when_the_headers_never_come() {
        let engine = FakeEngine::start(&[("/containers/c/wait", Reply::Silent)]).unwrap();
        let config = config_of(&engine);
        let begun = Instant::now();
        let error = wait(
            &config,
            "c",
            WaitCondition::NextExit,
            Duration::from_millis(200),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Timeout);
        assert!(begun.elapsed() < Duration::from_secs(2));
    }
}

#[tokio::test]
async fn requests_carry_the_fixed_api_version() {
    let engine = FakeEngine::start(&[("/containers/json", Reply::ok("[]"))]).unwrap();
    let socket = engine.socket().to_str().unwrap();
    let config = Config::from_env(
        env(&[
            ("DOCKER_HOST", &format!("unix://{socket}")),
            ("DOCKER_API_VERSION", "1.43"),
        ]),
        crate::config::TEST_LIMITS,
    )
    .unwrap();
    let (docker, _) = negotiate(connect(config.clone()).unwrap(), &config)
        .await
        .unwrap();
    docker
        .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
        .await
        .unwrap();
    let requests = engine.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].raw_path(), "/v1.43/containers/json");
    assert_eq!(requests[0].path(), "/containers/json");
}

#[tokio::test]
async fn requests_carry_the_negotiated_version_and_negotiation_itself_is_unversioned() {
    let engine = FakeEngine::start(&[
        ("/version", Reply::ok(r#"{"ApiVersion":"1.41"}"#)),
        ("/containers/json", Reply::ok("[]")),
    ])
    .unwrap();
    let socket = engine.socket().to_str().unwrap();
    let config = Config::unix(socket, crate::config::TEST_LIMITS).user_agent("tool/1.2");
    let docker = connect(config.clone()).unwrap();

    // Before negotiation: unversioned, as bollard has always sent it.
    docker
        .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
        .await
        .unwrap();
    let (docker, negotiated) = negotiate(docker, &config).await.unwrap();
    docker
        .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
        .await
        .unwrap();
    // A client rebuilt from the negotiated config (a reconnect) keeps the negotiated version.
    connect(negotiated)
        .unwrap()
        .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
        .await
        .unwrap();

    let targets: Vec<String> = engine
        .requests()
        .iter()
        .map(|request| request.raw_path().to_owned())
        .collect();
    assert_eq!(
        targets,
        [
            "/containers/json",
            "/version",
            "/v1.41/containers/json",
            "/v1.41/containers/json"
        ]
    );
    // The other modifier duty survives.
    assert_eq!(engine.requests()[2].header("user-agent"), Some("tool/1.2"));
}

#[tokio::test]
async fn renegotiating_asks_the_version_unversioned_again() {
    let engine = FakeEngine::start(&[("/version", Reply::ok(r#"{"ApiVersion":"1.41"}"#))]).unwrap();
    let config = Config::unix(
        engine.socket().to_str().unwrap(),
        crate::config::TEST_LIMITS,
    );
    let (docker, negotiated) = negotiate(connect(config.clone()).unwrap(), &config)
        .await
        .unwrap();
    // Renegotiating with the returned pair, and with a client rebuilt from that config (after an
    // engine upgrade that dropped 1.41, a versioned `/v1.41/version` would be refused).
    let (_, again) = negotiate(docker, &negotiated).await.unwrap();
    negotiate(connect(negotiated.clone()).unwrap(), &negotiated)
        .await
        .unwrap();

    let targets: Vec<String> = engine
        .requests()
        .iter()
        .map(|request| request.raw_path().to_owned())
        .collect();
    assert_eq!(targets, ["/version", "/version", "/version"]);
    assert_eq!(again, negotiated);
}

/// Two clones of one client, negotiated at different engine versions: a clone taken before a
/// negotiation stays unversioned, one taken after it keeps the version it was cloned with, and a
/// later negotiation moves only the client it returns.
#[tokio::test]
async fn clones_of_a_client_keep_the_version_they_were_cloned_with() {
    let engine = |api: &str| {
        FakeEngine::start(&[
            (
                "/version",
                Reply::ok(&format!(r#"{{"ApiVersion":"{api}"}}"#)),
            ),
            ("/containers/json", Reply::ok("[]")),
        ])
        .unwrap()
    };
    let older = engine("1.41");
    let config = config_of(&older);
    let open = connect(config.clone()).unwrap();
    let (docker, negotiated) = negotiate(open.clone(), &config).await.unwrap();
    let clone = docker.clone();

    // The engine at the same path is upgraded, and the client negotiates again.
    let socket = older.socket().to_owned();
    let newer = engine("1.44");
    std::fs::remove_file(&socket).unwrap();
    std::os::unix::fs::symlink(newer.socket(), &socket).unwrap();
    let (again, _) = negotiate(docker, &negotiated).await.unwrap();
    for docker in [&open, &clone, &again] {
        docker
            .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
            .await
            .unwrap();
    }
    assert_eq!(
        targets(&newer),
        [
            "/version",
            "/containers/json",
            "/v1.41/containers/json",
            "/v1.44/containers/json"
        ]
    );
}

/// A program's own request modifier replaces the `User-Agent`'s, not the version.
#[tokio::test]
async fn a_request_modifier_of_the_caller_s_leaves_the_version_alone() {
    let engine = FakeEngine::start(&[("/containers/json", Reply::ok("[]"))]).unwrap();
    for config in [
        config_of(&engine),
        config_of(&engine).api_version("1.44").unwrap(),
    ] {
        connect(config)
            .unwrap()
            .with_request_modifier(|request| request)
            .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
            .await
            .unwrap();
    }
    assert_eq!(
        targets(&engine),
        ["/containers/json", "/v1.44/containers/json"]
    );
}

/// The ID is escaped once on each path: by bollard for its own calls, by this crate for the
/// streaming ones.
#[cfg(feature = "attach")]
#[tokio::test]
async fn an_id_is_escaped_once_by_bollard_s_calls_and_by_the_streaming_ones() {
    let engine = FakeEngine::start(&[]).unwrap();
    let config = config_of(&engine).api_version("1.44").unwrap();
    let docker = connect(config.clone()).unwrap();
    inspect(&docker, "a b%3F").await.unwrap_err();
    crate::attach::wait(
        &config,
        "a b%3F",
        crate::attach::WaitCondition::NextExit,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    let targets = targets(&engine);
    assert!(
        targets[0].starts_with("/v1.44/containers/a%20b%253F/json"),
        "{targets:?}"
    );
    assert!(
        targets[1].starts_with("/v1.44/containers/a%20b%253F/wait"),
        "{targets:?}"
    );
}

fn targets(engine: &FakeEngine) -> Vec<String> {
    engine
        .requests()
        .iter()
        .map(|request| request.raw_path().to_owned())
        .collect()
}

#[tokio::test]
async fn dropping_the_engine_closes_the_connections_it_is_stalling() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::UnixStream;

    let engine = FakeEngine::start(&[("/containers/json", Reply::Stalled)]).unwrap();
    let mut stream = UnixStream::connect(engine.socket()).await.unwrap();
    stream
        .write_all(b"GET /containers/json HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut seen = Vec::new();
    while !seen.ends_with(b"[") {
        let mut chunk = [0_u8; 256];
        let read = stream.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "closed before the stall");
        seen.extend_from_slice(&chunk[..read]);
    }
    drop(engine);
    let mut rest = [0_u8; 16];
    let closed = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut rest))
        .await
        .expect("the stalled connection stays open after the engine is dropped");
    assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
}

#[tokio::test]
async fn clients_from_clones_of_one_config_keep_their_own_version() {
    let engine = FakeEngine::start(&[
        ("/version", Reply::ok(r#"{"ApiVersion":"1.41"}"#)),
        ("/containers/json", Reply::ok("[]")),
    ])
    .unwrap();
    let socket = engine.socket().to_str().unwrap();
    let base = Config::unix(socket, crate::config::TEST_LIMITS);
    let old_config = base.clone().api_version("1.41").unwrap();
    let new_config = base.clone().api_version("1.44").unwrap();
    let old = connect(old_config).unwrap();
    let new = connect(new_config).unwrap();
    // A client negotiated from the shared base must not move the pinned ones.
    let (open, _) = negotiate(connect(base.clone()).unwrap(), &base)
        .await
        .unwrap();
    for docker in [&old, &new, &open] {
        docker
            .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
            .await
            .unwrap();
    }
    let targets: Vec<String> = engine
        .requests()
        .iter()
        .map(|request| request.raw_path().to_owned())
        .collect();
    assert_eq!(
        targets,
        [
            "/version",
            "/v1.41/containers/json",
            "/v1.44/containers/json",
            "/v1.41/containers/json"
        ]
    );
}

#[tokio::test]
async fn a_clone_of_the_config_shares_no_negotiated_version() {
    let engine = FakeEngine::start(&[
        ("/version", Reply::ok(r#"{"ApiVersion":"1.41"}"#)),
        ("/containers/json", Reply::ok("[]")),
    ])
    .unwrap();
    let config = Config::unix(
        engine.socket().to_str().unwrap(),
        crate::config::TEST_LIMITS,
    );
    let first = connect(config.clone()).unwrap();
    let second = connect(config.clone()).unwrap();
    let (_negotiated, _) = negotiate(first, &config).await.unwrap();
    second
        .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
        .await
        .unwrap();
    let requests = engine.requests();
    assert_eq!(requests[1].raw_path(), "/containers/json");
}

const EVENT_A: &str = r#"{"Type":"container","Action":"start","Actor":{"ID":"a","Attributes":{}}}"#;

fn config_of(engine: &FakeEngine) -> Config {
    Config::unix(
        engine.socket().to_str().unwrap(),
        crate::config::TEST_LIMITS,
    )
}

#[tokio::test]
async fn events_established_streams_lines_and_survives_an_undecodable_one() {
    use futures_util::StreamExt as _;

    let engine =
        FakeEngine::start(&[("/events", Reply::events(&[EVENT_A, "not json", EVENT_A]))]).unwrap();
    let config = config_of(&engine);
    let mut events = events_established(
        &config,
        None,
        Duration::from_secs(5),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let first = events.next().await.unwrap().unwrap();
    assert_eq!(first.action.as_deref(), Some("start"));
    assert!(events.next().await.unwrap().is_err());
    assert!(events.next().await.unwrap().is_ok());
    assert!(events.next().await.is_none());
}

/// A refusal past the limit, through `establish`, keeps its kind.
#[tokio::test]
async fn an_oversized_refusal_of_the_events_keeps_its_kind() {
    for (status, kind) in [(404, ErrorKind::NotFound), (409, ErrorKind::Conflict)] {
        let reply = Reply::error(status, "a refusal longer than the limit");
        let engine = FakeEngine::start(&[("/events", reply)]).unwrap();
        let limits = Limits {
            response_body: std::num::NonZeroUsize::new(4).unwrap(),
            ..crate::config::TEST_LIMITS
        };
        let config = Config::unix(engine.socket().to_str().unwrap(), limits);
        let Err(error) = events_established(
            &config,
            None,
            Duration::from_secs(5),
            &CancellationToken::new(),
        )
        .await
        else {
            panic!("a refusal is an error");
        };
        assert_eq!(error.kind(), kind, "{error:?}");
        assert!(
            error
                .to_string()
                .contains("the engine's refusal exceeds 4 bytes"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn an_over_long_record_ends_the_stream_while_the_peer_stays_open() {
    use futures_util::StreamExt as _;

    let max = std::num::NonZeroUsize::new(EVENT_A.len()).unwrap();
    let mut response =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n"
            .to_vec();
    let first = format!("{EVENT_A}\n");
    let over = "x".repeat(EVENT_A.len() / 2 + 1);
    // Two chunks of one record that passes the limit only in the second, with no newline at all.
    for chunk in [first.as_str(), over.as_str(), over.as_str()] {
        response.extend_from_slice(format!("{:x}\r\n{chunk}\r\n", chunk.len()).as_bytes());
    }
    let engine = FakeEngine::start(&[("/events", Reply::Held(response))]).unwrap();
    let limits = Limits {
        event_record: max,
        ..crate::config::TEST_LIMITS
    };
    let config = Config::unix(engine.socket().to_str().unwrap(), limits);
    let mut events = events_established(
        &config,
        None,
        Duration::from_secs(5),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let within = Duration::from_secs(5);
    let first = tokio::time::timeout(within, events.next()).await.unwrap();
    assert_eq!(first.unwrap().unwrap().action.as_deref(), Some("start"));
    let refused = tokio::time::timeout(within, events.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Other);
    let expected = format!("event record exceeds {max} bytes");
    assert!(
        matches!(
            refused.engine(),
            Some(bollard::errors::Error::DockerStreamError { error }) if *error == expected
        ),
        "{refused:?}"
    );
    // The peer never closes: only the client's own refusal can end the stream here.
    assert!(
        tokio::time::timeout(within, events.next())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn events_established_sends_the_options_the_agent_and_the_version() {
    use bollard::query_parameters::EventsOptionsBuilder;

    let engine = FakeEngine::start(&[("/events", Reply::events(&[]))]).unwrap();
    let config = Config::unix(
        engine.socket().to_str().unwrap(),
        crate::config::TEST_LIMITS,
    )
    .api_version("1.43")
    .unwrap()
    .user_agent("tool/1.2");
    let options = EventsOptionsBuilder::new()
        .since("100")
        .filters(&HashMap::from([("type", vec!["container"])]))
        .build();
    let _events = events_established(
        &config,
        Some(options),
        Duration::from_secs(5),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let requests = engine.requests();
    assert!(requests[0].raw_path().starts_with("/v1.43/events?"));
    assert!(
        requests[0].query().contains("since=100"),
        "{}",
        requests[0].query()
    );
    assert!(
        requests[0].query().contains("filters="),
        "{}",
        requests[0].query()
    );
    assert_eq!(requests[0].header("user-agent"), Some("tool/1.2"));
}

#[tokio::test]
async fn events_established_times_out_on_stalled_headers_and_fails_fast_on_a_refusal() {
    let engine = FakeEngine::start(&[("/events", Reply::Silent)]).unwrap();
    let config = config_of(&engine);
    let begun = Instant::now();
    let Err(error) = events_established(
        &config,
        None,
        Duration::from_millis(200),
        &CancellationToken::new(),
    )
    .await
    else {
        panic!("a subscription nobody answered was established");
    };
    assert_eq!(error.kind(), ErrorKind::Timeout);
    assert!(begun.elapsed() < Duration::from_secs(2));

    let engine = FakeEngine::start(&[("/events", Reply::error(400, "bad filter"))]).unwrap();
    let config = config_of(&engine);
    let begun = Instant::now();
    let Err(error) = events_established(
        &config,
        None,
        Duration::from_secs(30),
        &CancellationToken::new(),
    )
    .await
    else {
        panic!("a refused subscription was established");
    };
    assert_eq!(error.kind(), ErrorKind::Other);
    assert!(error.to_string().contains("bad filter"), "{error}");
    assert!(begun.elapsed() < Duration::from_secs(2));

    let engine = FakeEngine::start(&[("/events", Reply::not_found())]).unwrap();
    let config = config_of(&engine);
    let Err(error) = events_established(
        &config,
        None,
        Duration::from_secs(30),
        &CancellationToken::new(),
    )
    .await
    else {
        panic!("a refused subscription was established");
    };
    assert_eq!(error.kind(), ErrorKind::NotFound);
}

#[cfg(all(feature = "tcp", target_os = "linux"))]
#[tokio::test]
async fn the_streaming_tcp_connection_has_keepalive_on() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stream =
        crate::stream::connect_tcp("tcp://test", &listener.local_addr().unwrap().to_string())
            .await
            .unwrap();
    let socket = socket2::SockRef::from(&stream);
    assert!(socket.keepalive().unwrap());
    assert_eq!(
        socket.tcp_keepalive_time().unwrap(),
        Duration::from_secs(15)
    );
    assert_eq!(
        socket.tcp_keepalive_interval().unwrap(),
        Duration::from_secs(15)
    );
    assert_eq!(socket.tcp_keepalive_retries().unwrap(), 9);
}

/// bollard's calls over TCP, on the crate's transport.
#[cfg(feature = "tcp")]
mod tcp_tests {
    use std::sync::{Arc, Mutex};

    use futures_util::StreamExt as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    type Targets = Arc<Mutex<Vec<String>>>;

    fn json(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    /// An engine on TCP that records each request's target and answers it with what `answer`
    /// gives for the target.
    async fn engine(answer: impl Fn(&str) -> Vec<u8> + Send + 'static) -> (Config, Targets) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("tcp://{}", listener.local_addr().unwrap());
        let targets = Targets::default();
        let seen = Arc::clone(&targets);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    let mut chunk = [0_u8; 512];
                    let read = stream.read(&mut chunk).await.unwrap();
                    assert_ne!(read, 0, "closed inside the request's head");
                    head.extend_from_slice(&chunk[..read]);
                }
                let head = String::from_utf8_lossy(&head);
                let target = head.split(' ').nth(1).unwrap().to_owned();
                let answer = answer(&target);
                seen.lock().unwrap().push(target);
                stream.write_all(&answer).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        let config =
            Config::from_env(env(&[("DOCKER_HOST", &host)]), crate::config::TEST_LIMITS).unwrap();
        (config, targets)
    }

    async fn list(docker: &Docker) {
        docker
            .list_containers(None::<bollard::query_parameters::ListContainersOptions>)
            .await
            .unwrap();
    }

    /// The rule of the unix socket, whether the engine is older or newer than bollard's default.
    #[tokio::test]
    async fn requests_are_unversioned_until_a_version_is_settled() {
        let default = bollard::API_DEFAULT_VERSION;
        for (api, settled) in [("1.41", "1.41".to_owned()), ("99.0", default.to_string())] {
            let (config, targets) = engine(move |target| {
                if target.ends_with("/version") {
                    json(&format!(r#"{{"ApiVersion":"{api}"}}"#))
                } else {
                    json("[]")
                }
            })
            .await;
            let open = connect(config.clone()).unwrap();
            let clone = open.clone();
            list(&open).await;
            let (docker, negotiated) = negotiate(open, &config).await.unwrap();
            assert_eq!(docker.client_version().to_string(), settled);
            list(&docker).await;
            list(&docker.clone()).await;
            // The clone taken before the negotiation, with a modifier of the caller's.
            list(&clone.with_request_modifier(|request| request)).await;
            let _ = negotiate(docker, &negotiated).await.unwrap();
            let fixed = config.api_version(&default.to_string()).unwrap();
            list(&connect(fixed).unwrap()).await;

            let versioned = format!("/v{settled}/containers/json");
            assert_eq!(
                *targets.lock().unwrap(),
                [
                    "/containers/json".to_owned(),
                    "/version".to_owned(),
                    versioned.clone(),
                    versioned,
                    "/containers/json".to_owned(),
                    "/version".to_owned(),
                    format!("/v{default}/containers/json"),
                ],
                "{api}"
            );
        }
    }

    /// An engine before API 1.42 announces a multiplexed exec as a raw stream. The version bollard
    /// pinned, which an unversioned request does not carry, must not vouch for it.
    #[tokio::test]
    async fn an_unversioned_exec_on_an_old_engine_is_split_into_its_streams() {
        for version in ["Api-Version: 1.41\r\n", ""] {
            let (config, _) = engine(move |_| {
                let mut answer = format!(
                    "HTTP/1.1 101 UPGRADED\r\nContent-Type: application/vnd.docker.raw-stream\r\n\
                     {version}Connection: Upgrade\r\nUpgrade: tcp\r\n\r\n"
                )
                .into_bytes();
                answer.extend_from_slice(b"\x02\0\0\0\0\0\0\x03err");
                answer
            })
            .await;
            let started = connect(config)
                .unwrap()
                .start_exec("e", Some(bollard::exec::StartExecOptions::default()))
                .await
                .unwrap();
            let bollard::exec::StartExecResults::Attached { mut output, .. } = started else {
                panic!("the exec was started detached");
            };
            let first = output.next().await.unwrap().unwrap();
            assert_eq!(
                first,
                bollard::container::LogOutput::StdErr {
                    message: "err".into()
                }
            );
        }
    }

    /// bollard's response-header timeout covers the transport.
    #[tokio::test]
    async fn a_silent_engine_times_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("tcp://{}", listener.local_addr().unwrap());
        let config = Config::from_env(env(&[("DOCKER_HOST", &host)]), crate::config::TEST_LIMITS)
            .unwrap()
            .response_header_timeout(Duration::from_secs(1));
        let error = inspect(&connect(config).unwrap(), "c").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Timeout, "{error}");
    }
}

#[cfg(feature = "tls")]
mod tls_tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use futures_util::StreamExt as _;
    use rustls::pki_types::pem::PemObject as _;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    fn certs() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/tls")
    }

    fn config(port: u16, certs: &std::path::Path) -> Config {
        Config::from_env(
            env(&[
                ("DOCKER_HOST", &format!("tcp://127.0.0.1:{port}")),
                ("DOCKER_TLS_VERIFY", "1"),
                ("DOCKER_CERT_PATH", certs.to_str().unwrap()),
            ]),
            crate::config::TEST_LIMITS,
        )
        .unwrap()
    }

    /// A TLS engine that requires a client certificate signed by the test CA and answers `/events`
    /// with one event, or accepts TCP and says nothing when `silent`.
    async fn engine(silent: bool) -> u16 {
        let dir = certs();
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(
            CertificateDer::pem_file_iter(dir.join("ca.pem"))
                .unwrap()
                .map(Result::unwrap),
        );
        let provider = Arc::new(crate::transport::provider());
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::clone(&provider),
        )
        .build()
        .unwrap();
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                CertificateDer::pem_file_iter(dir.join("server.pem"))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect(),
                PrivateKeyDer::from_pem_file(dir.join("server-key.pem")).unwrap(),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if silent {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        drop(tcp);
                        return;
                    }
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut seen = Vec::new();
                    while !seen.ends_with(b"\r\n\r\n") {
                        let mut chunk = [0_u8; 512];
                        match tls.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => seen.extend_from_slice(&chunk[..read]),
                        }
                    }
                    assert!(seen.starts_with(b"GET /events"), "{seen:?}");
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
                    let _ = tls.write_all(format!("{head}{EVENT_A}\n").as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn events_established_speaks_tls_with_the_client_certificate() {
        let port = engine(false).await;
        let config = config(port, &certs());
        let mut events = events_established(
            &config,
            None,
            Duration::from_secs(10),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let event = events.next().await.unwrap().unwrap();
        assert_eq!(event.action.as_deref(), Some("start"));
    }

    #[tokio::test]
    async fn a_tls_engine_that_never_answers_times_out_instead_of_looking_established() {
        let port = engine(true).await;
        let config = config(port, &certs());
        let Err(error) = events_established(
            &config,
            None,
            Duration::from_millis(300),
            &CancellationToken::new(),
        )
        .await
        else {
            panic!("a silent TLS engine was reported established");
        };
        assert_eq!(error.kind(), ErrorKind::Timeout);
    }

    #[tokio::test]
    async fn unreadable_certificates_are_an_error_naming_the_file() {
        let port = engine(false).await;
        let nowhere = PathBuf::from("/nonexistent/certs");
        let config = config(port, &nowhere);
        let Err(error) = events_established(
            &config,
            None,
            Duration::from_secs(5),
            &CancellationToken::new(),
        )
        .await
        else {
            panic!("established without certificates");
        };
        assert!(error.to_string().contains("ca.pem"), "{error}");
    }

    /// A copy of the test certificates, `name` replaced by `content`, or left out for `None`.
    fn certs_with(name: &str, content: Option<&[u8]>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for file in ["ca.pem", "cert.pem", "key.pem"] {
            std::fs::copy(certs().join(file), dir.path().join(file)).unwrap();
        }
        let path = dir.path().join(name);
        match content {
            Some(content) => std::fs::write(path, content).unwrap(),
            None => std::fs::remove_file(path).unwrap(),
        }
        dir
    }

    /// The first event through bollard's own call, and through this crate's.
    async fn both_first_events(config: &Config, docker: &Docker) -> [Result<(), Error>; 2] {
        let bollard_s = docker
            .events(None::<bollard::query_parameters::EventsOptions>)
            .next()
            .await
            .expect("bollard's stream ended without an item")
            .map(|_| ())
            .map_err(Error::from);
        let own = events_established(
            config,
            None,
            Duration::from_secs(10),
            &CancellationToken::new(),
        )
        .await
        .map(|_| ());
        [bollard_s, own]
    }

    #[tokio::test]
    async fn both_kinds_of_call_reach_an_engine_of_ca_pem() {
        let port = engine(false).await;
        let config = config(port, &certs());
        let docker = connect(config.clone()).unwrap();
        for answer in both_first_events(&config, &docker).await {
            answer.unwrap();
        }
    }

    /// The provider is named on both paths: no call reads the process's default, which nothing here
    /// installs, or leaves one behind. Its first choice of key exchange is the post-quantum one.
    #[tokio::test]
    async fn no_call_depends_on_a_process_default_provider() {
        let groups = crate::transport::provider().kx_groups;
        assert_eq!(groups[0].name(), rustls::NamedGroup::X25519MLKEM768);

        let port = engine(false).await;
        let config = config(port, &certs());
        let docker = connect(config.clone()).unwrap();
        for answer in both_first_events(&config, &docker).await {
            answer.unwrap();
        }
        assert!(rustls::crypto::CryptoProvider::get_default().is_none());
    }

    /// Both trust the same set, `ca.pem`'s, as it is at the time of the call.
    #[tokio::test]
    async fn both_kinds_of_call_refuse_an_engine_outside_ca_pem() {
        let port = engine(false).await;
        // A valid certificate that did not sign the engine's.
        let other = std::fs::read(certs().join("cert.pem")).unwrap();
        let dir = certs_with("ca.pem", Some(&other));
        let config = config(port, dir.path());
        let docker = connect(config.clone()).unwrap();
        for answer in both_first_events(&config, &docker).await {
            let error = answer.unwrap_err();
            let mut text = error.to_string();
            let mut cause = std::error::Error::source(&error);
            while let Some(current) = cause {
                text = format!("{text}: {current}");
                cause = current.source();
            }
            assert!(text.contains("UnknownIssuer"), "{text}");
        }

        // The engine's own CA put in place: the same client accepts it, on both paths.
        std::fs::copy(certs().join("ca.pem"), dir.path().join("ca.pem")).unwrap();
        for answer in both_first_events(&config, &docker).await {
            answer.unwrap();
        }
    }

    /// As bollard's `connect_with_ssl`: no `ca.pem`, an empty one and a broken one are refused at
    /// once, never replaced by the system's roots. A missing client certificate is, too.
    #[test]
    fn connect_refuses_unusable_tls_files_naming_them() {
        let broken: &[u8] = b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        let ca = std::fs::read(certs().join("ca.pem")).unwrap();
        let mixed = [ca.as_slice(), broken].concat();
        for (name, content) in [
            ("ca.pem", None),
            ("ca.pem", Some(&b""[..])),
            ("ca.pem", Some(broken)),
            ("ca.pem", Some(&mixed)),
            ("cert.pem", None),
            ("key.pem", None),
        ] {
            let dir = certs_with(name, content);
            let error = connect(config(1, dir.path())).unwrap_err();
            assert!(matches!(error, ConnectError::Client(_)), "{error}");
            assert!(error.to_string().contains(name), "{error}");
        }
    }
}
