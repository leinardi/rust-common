# rust-common

The Rust code shared by the `leinardi/*` Rust projects: [swarm-scheduler-exporter],
[swarm-device-access], [bitgauge], awtrix-controller and swarm-rootless-docker. Each was ported from
Go or written in Rust on its own, and large parts were copied between them and then drifted: a fix
that reached one copy did not reach the others. This repository is one Cargo workspace of small
library crates that the projects depend on as a git dependency, so a fix lands once.

The crates are not published on crates.io. They are consumed by git tag, and every crate in a tag
shares the workspace version.

[swarm-scheduler-exporter]: https://github.com/leinardi/swarm-scheduler-exporter
[swarm-device-access]: https://github.com/leinardi/swarm-device-access
[bitgauge]: https://github.com/leinardi/bitgauge

## Crates

Each crate lives under `crates/<name>` with its tests; a crate depends only on crates listed above
it. All seven are available.

| Crate | What it is | Features |
| --- | --- | --- |
| `clock` (available) | The injected wall clock: `Clock`, the system's, one that follows tokio's (paused) clock, and a `FakeClock` | – |
| `config-layer` (available) | A layered YAML and environment configuration loader: a spanned untyped tree, an environment overlay checked against the known paths, koanf's merge, typed reads under a profile, `*_file` secrets, every problem with its source | – (the environment rules, the typing profile and the rule texts are parameters) |
| `docker-client` (available) | Small shared plumbing over bollard: the connection from `DOCKER_HOST`, a whole-call timeout, an error with a kind and dial failures worded as moby's, a stream pump, attach with the caller's framing and wait, exec with a bidirectional stream, log streams and the output demultiplexer, one-shot stats, reads answered as raw bytes, changes sent as moby sends them, a raw service spec round trip, a fake engine | `tcp`, `tls`, `attach`, `exec`, `logs`, `stats`, `raw-get`, `raw-request`, `raw-spec`, `test-util` (the `User-Agent`, the API version and the response-header timeout are parameters) |
| `testenv-core` (available) | Test-environment helpers: Go's `-run` filter, environment IDs, the sweep rules, the tool gate, git isolation, the identity rule, Go's `testing` for async and sync runners, a DinD Swarm | `async`, `sync`, `bollard`, `bollard-ssl`, `redact`, `dind` (the labels, variables, tools, runner output and setup step are parameters) |
| `repo-meta` (available) | Repository meta-test checks returning problems: workspace lint opt-in, Dockerfiles and images, toolchain pins, CI gates, vacuous flags, Meson and Flatpak applications, release workflows, one copy of each crate at rust-common's public API | – (each check's strictness is a parameter) |
| `tracing-setup` (available) | A `tracing` subscriber set up the way the projects log: tracing-subscriber's text or flat JSON, no ANSI, to the caller's writer | `log-bridge`, `testing` (the writer, level, format, target and JSON span fields are parameters) |
| `service-kit` (available) | Process plumbing: `buildinfo!` stamps, the runtime and its bounded shutdown, the shutdown and hangup signals, a minimal HTTP server, the `process_*` metrics collector | `runtime`, `http`, `process-metrics` |

Where the projects legitimately differ, the shared code takes a parameter; one project's behaviour
is never forced on another.

### clock

A wall clock behind a trait, so a program reads the time only through a `Clock` it was
handed:

| Item | What it is |
| --- | --- |
| `Clock` | `now() -> jiff::Timestamp`; any `Fn() -> Timestamp + Send + Sync` closure is one |
| `SystemClock` | the system's wall clock, the one real read |
| `TokioClock` | a base time plus the `tokio::time` elapsed since it was made, so it moves with a paused runtime's clock; saturates at `Timestamp::MAX` |
| `FakeClock` | set and advanced by hand; clones share the time |

It depends on `jiff` and on `tokio` with only the `time` feature.

### config-layer

The pieces of a configuration loader that collects every problem instead of stopping at the
first: the YAML file and the environment become one untyped tree whose values remember where they
came from, and the caller walks its own schema over it.

| Item | What it is |
| --- | --- |
| `Raw`, `Node`, `Map`, `Origin`, `Location` | the untyped tree; a node's origin is the file's line and column or the environment variable that set it; `Raw` displays in the shape of Go's `fmt.Sprint` of the decoded YAML (floats as `f64` `Display`) |
| `yaml::parse`, `yaml::read_file`, `MissingFile` | serde-saphyr with strict booleans (yaml.v3's six spellings of `true` and `false`; `tRuE` and `yes` are text), legacy octal (`08` is text), duplicate keys refused and non-finite floats passed through; an empty or null file is an empty map, a non-map root an error; `YamlError` is one line with its location (`location()`); a missing file is an error (`Refused`) or an empty map (`Empty`) |
| `merge`, `insert_path`, `null_keys` | koanf's merge (maps key by key, anything else replaced), a value set at a path, and every null with its path (`a.b`, `a.list[2]`) |
| `EnvOverlay`, `Overlay`, `EnvVar` | `<PREFIX>A<SEP>B` to the path `a.b`, checked against the caller's known paths before insertion; the unknown and ignored variables come back as data. Parameters: `Unseparated` (`Ignored` or `Mapped`), `map_paths` (the next segment keeps its case, as Go's `envKey`), `lists` with a `ListSplit::new` (separator, `ItemTrim`, `EmptyValue`); the predicates are `Send + Sync` |
| `Typing` | `integer`, `number`, `boolean`, `text`, `list`, `duration` on a node, from `Typing::strict()` widened by `QuotedScalars`, `BoolSpelling` (`Exact`, `GoParseBool`), `IntegerSyntax` (`Decimal`, `GoBaseZero`), `IntegerText`, `ScalarLists` and a `DurationSyntax`; `TypeError` |
| `parse_duration`, `DurationSyntax` | jiff's friendly syntax, with an optional bare `0` (`BareZero`) and a leading day unit of exactly 24 hours (`DayUnit`), expanded as koanf does |
| `read_secret_file`, `SecretTrim`, `EmptySecret`, `SecretError` | a `*_file` key's file, trimmed by Go's `TrimRight(" \t\r\n")` or `TrimSpace`; an error names the key and the path, never the content |
| `Problem`, `Source`, `Problems` | a path, its source (file and location, file, variable, secret file, missing) and the caller's message; the collector sorts stably by path |
| `text` | `quote`, `float` and `duration`, how a value is written in a message |

It depends on `serde-saphyr` (`deserialize`), pinned at `=3.2.0` because it decides what a user's
file reads as (`crates/config-layer/tests/yaml_values.rs` holds the rows), and `granit-parser`, the
parser serde-saphyr reads events from, held exactly at `=3.1.1` so it moves only by a bump of that
pin (runhold's granit-built compose scanner pins the same version), `serde_core`, `jiff` (`std`) and
`thiserror`.

### docker-client

The plumbing around [bollard](https://crates.io/crates/bollard) that programs share, and the few
calls bollard cannot make as a program needs them (`attach::attach`, `attach::wait`,
`events_established`, the `exec` calls, the `logs` streams, `stats::stats_once` and the `raw_spec`
calls); every other call stays the program's, made on the `Docker` that `connect` returns.

| Item | What it is |
| --- | --- |
| `Config`, `Limits`, `Config::unix(path, limits)`, `Config::limits`, `Config::daemon_host` | the engine's socket (a leading `unix://` is dropped, as bollard does) and the consumer's required `Limits` (no default); `daemon_host` is the host as given, moby's `DaemonHost` (`DOCKER_HOST` as written, the default socket, or `unix://<path>`), which the dial failures name; `user_agent` (through bollard's request modifier, as bollard has no setter for it; a program that installs a modifier of its own replaces it; a value no header may carry is refused by `connect`), `response_header_timeout` (whole seconds, at least one; bollard's is 120) and `api_version` (a fixed `<major>.<minor>`, which every request then carries as `/v<major>.<minor>/...`) are the caller's |
| `Config::from_env(getenv, limits)` | `DOCKER_HOST` from the caller's lookup (`unix://`; with `tcp` also `tcp://` and `http://`; with `tls` also `https://`), `/var/run/docker.sock` when unset, and `DOCKER_API_VERSION`, which bollard does not read; any non-empty `DOCKER_TLS_VERIFY` (`0` too, as moby) turns a `tcp://` host into TLS, and an `http://` host with it set is refused as contradictory (`ConnectError::Invalid`); TLS reads `ca.pem`, `cert.pem` and `key.pem` from `DOCKER_CERT_PATH` or `$HOME/.docker`; `DOCKER_TLS` is refused as unsupported; an empty variable is unset, a unix host ignores the TLS ones |
| `connect`, `negotiate`, `ConnectError` | the client from a `Config` (a unix socket that does not exist, or sits behind a closed directory, is `ConnectError::Dial`, worded as moby words that dial); a fixed version is kept, else `negotiate_version` lowers it to the engine's. One rule decides the `/v<major>.<minor>` prefix for bollard's calls and for this crate's own: the version the `Config` fixes; else the one `negotiate` settled on, always sent, bollard's default included; else none before any negotiation (the engine's newest API, so an engine older than bollard's default answers too; bollard's own constructors pin and send the version they are given). `negotiate(docker, &config)` returns `(Docker, Config)`: the returned `Config` records the negotiated version and is the one to give the streaming calls, so the version belongs to that client and its config, not to other clients or clones of the original `Config`; unless the version is fixed, `negotiate` asks `GET /version` on a fresh unversioned client built from the config (the `docker` given is dropped) and connects again with the version it settled, so renegotiating with an earlier pair starts over instead of asking through a version an upgraded engine may refuse. Over TCP and TLS, bollard's own `negotiate_version` on a client from `connect` leaves the requests unversioned when it settles on bollard's default: use `negotiate` |
| `bounded` | a timeout around a whole call, body included; bollard's own covers only the response headers |
| `Error`, `ErrorKind`, `Error::at_host` | `NotFound` (404), `Conflict` (409), `Timeout` (`bounded`'s, or bollard's header timeout), `Cancelled` (a token fired during the establishment of a streaming call), `Unavailable` (I/O, hyper and missing-socket errors) and `Other`; bollard's error stays reachable (`engine()`) and its cause is the `source` (under bollard's `IOError`, the `io::Error` itself). A dial that fails reads as moby client v0.6.2's `doRequest` words it (below); `at_host(host)` words an error from one of bollard's own calls that way |
| `pump_stream` | a bollard stream (events, logs) as a channel, fed by a task that ends when the receiver is dropped, the `CancellationToken` fires or the stream ends |
| `events_established(&config, options, timeout, &cancel)`, `EventStream` | `GET /events` returned only once the engine answered 2xx, so a subscription that is stalled or refused is an error (`Timeout`, `NotFound`, ...) within the caller's timeout instead of a stream that looks live, and a fired `CancellationToken` interrupts the establishment (`ErrorKind::Cancelled`, not `Timeout`); items are `EventMessage`s, and a line that does not decode is an `Err` item that does not end the stream; a line past `config`'s `event_record` limit (every byte before its newline counts) is an `Err` item that ends it, without waiting for the newline, so the caller reconnects. The limit bounds what is buffered for one record of a 2xx answer, capacity included, not hyper's frame allocation; a refusal's body is under `response_body` |
| `attach::attach`, `attach::wait` (`attach`) | a container's stdout and stderr as `Output` pieces through the pump, read with the `Framing` the caller passes from the container's `Tty` (bollard's `attach_container` takes it from the answer's content type, or asks for the `Tty` with one more call once attached): `attach(&config, id, framing, timeout, capacity, cancel)` applies `config`'s `output_frame` and sends moby's `ContainerAttach` (`POST /containers/<id>/attach?stderr=1&stdout=1&stream=1`, `text/plain`, taken over on `101`), the ID trimmed and escaped in the path as moby's client does; and its exit code under a `WaitCondition` (`NotRunning`, `NextExit`, `Removed`); `wait(&config, id, condition, timeout, cancel)` is async and returns only after the engine answered the response headers (or fails with `Timeout`, or `Cancelled` when `cancel` fires first) (it holds the waiter then, so a `start` cannot overtake it), then yields the code through a `oneshot` (a non-zero exit, which bollard reports as an error, is the code, and an answer past `response_body` is an `Other` error) |
| `exec::create`, `exec::start`, `exec::resize`, `exec::inspect`, `ExecOptions`, `ExecStream`, `ExecState` (`exec`) | a command in a running container, with moby's Go client's request bodies byte for byte (no create-time console size; a 409 on create, the container not running, is `Conflict`); `start(&config, id, framing, timeout, &cancel)` returns once the engine answered `101`, the connection then the command's stdin (a write-side shutdown closes it) and output, as raw as the engine sends it; `resize` sends `?h=<rows>&w=<cols>`; `inspect` gives `running` and the exit code once there is one; every call escapes the ID in the path as moby's client does, and `create` and `resize` also trim it and refuse an empty one, as moby's client does (it trims neither in `start` nor in `inspect`). `cancel` ends any call; `timeout` bounds `create`, `resize` and `inspect` whole and `start`'s establishment, not its session; an answer of theirs past `response_body` is `Other` |
| `demux::Demuxer::new(framing, max_frame_payload)`, `Framing`, `Frame`, `Pipe`, `DemuxError` (`attach`, `exec` or `logs`) | an output stream split into stdout and stderr by the framing the caller knows (`Multiplexed` without a TTY, `Raw` with one, all stdout), never guessed from the bytes; it reads as moby's `stdcopy.StdCopy` (a partial frame at the end dropped, stream byte 3 the engine's error, an unknown byte an error) and refuses a frame whose payload passes its limit from the header alone (`FrameTooLarge`, the engine's error frames included); fed chunk by chunk (`push`, `next_frame`, draining after each `push`, which holds its whole chunk until then) or from an `AsyncRead` (`read_frame`, whose read-ahead is bounded on a multiplexed stream) |
| `logs::container_logs`, `logs::service_logs`, `ContainerLogsOptions`, `ServiceLogsOptions`, `LogItem`, `StreamEnd` (`logs`) | a log stream read as the caller's `Framing` (never guessed), returned once the engine answered 2xx: a receiver of `Frame`s followed by exactly one `End`, `Eof` (the body ended, a partial last frame dropped), `Cancelled` (the token fired, sent once there is room) or `Failed(Error)` (the connection cut, an error the engine sent in the stream, a frame past `config`'s `output_frame`); the task ends when the receiver is dropped (or closed, which may skip the `End`). The query is moby's Go client's: flags only when set, `tail` not for empty or `all`, `since` and `until` as given (the conversion of a time is the caller's), the keys sorted and escaped as `url.Values.Encode`, the ID trimmed and escaped in the path as moby's client does; a service has no `until`; a container's `details` is not offered. `timeout` bounds the establishment, not the stream |
| `stats::stats_once` (`stats`) | one sample of a container's usage as bollard's `ContainerStatsResponse`, asked as moby's Go client asks with the previous sample included (`?stream=false`, no `one-shot`), so `precpu_stats` is a real previous sample; the ID trimmed and escaped in the path as moby's client does; the first JSON value of the answer is read, as Go's decoder; no streaming variant; `timeout` bounds the whole call, and an answer past `response_body` is `Other` |
| `raw_get::get`, `raw_get::escape_id` (`raw-get`) | a read answered as the engine's bytes, for a caller that decodes them itself (bollard's models close every enum, so one unknown value fails a whole answer, where moby's Go client takes any string): `GET <path>?<query>` with the client's version prefix and `User-Agent`, the path's IDs escaped as moby's client does, through `escape_id` (never on an ID given to one of bollard's calls: bollard escapes those itself, and an ID escaped twice names another object); a refusal keeps its kind and the engine's message, an answer past `response_body` is `Other`, and `timeout` bounds the whole call |
| `raw_get::ping`, `raw_get::Ping` (`raw-get`) | moby's ping, which its client negotiates the API version with: `HEAD /_ping` without the version prefix, then `GET /_ping` when the `HEAD` fails or answers anything but `200`; the `Api-Version` and `Ostype` headers (empty when absent), and the `GET`'s refusal with its kind and message; a success past `response_body` still succeeds, as only its headers are used; `timeout` bounds both requests |
| `raw_request::post`, `raw_request::delete` (`raw-request`) | a change sent as moby's Go client sends it (bollard's own mutations send every flag, set or not, and write prune filters as lists): `POST` or `DELETE <path>?<query>` with no body, the client's version prefix and `User-Agent`, the path's IDs escaped through `raw_get::escape_id`; any answer below `400` within `response_body` is a success (moby's `checkResponseErr`: a stop answered `304`; a longer one is `Other`), a refusal keeps its kind and the engine's message, and `timeout` bounds the whole call |
| `raw_spec::inspect_service_raw`, `raw_spec::update_service_raw`, `RawService` (`raw-spec`) | a service as the engine's JSON, every field kept (bollard's typed spec drops the fields newer than its model), the ID trimmed and escaped in the path as moby's client does: `GET /services/{id}` (no query, as moby's Go client without `InsertDefaults`) with `Version.Index` (missing or not an unsigned integer is an error), and `POST /services/{id}/update?version=<index>` with the spec as the body, answering the warnings; a 409 is `Conflict`, while Docker 29 answers a stale version with a 500 (`update out of sequence`, `Other`); no registry authentication header. moby's client-side spec checks and its `:latest` on an untagged image are the caller's; `timeout` bounds each whole call, and an answer past `response_body` is `Other` |
| `test_util` (`test-util`) | a fake engine on a unix socket: scripted `Reply`s per path (JSON, 404, 409, an event stream that closes, an attach upgrade, an exec session that records what the client writes and can echo it, raw bytes then a held connection, a body that stalls after the headers, a delayed or silent answer, headers now and body later), and the requests it recorded, bodies included; its connection tasks end with it |

`Limits` does not cover calls made through bollard (`negotiate`'s `/version` and streams given to
`pump_stream` included), direct reads of an `ExecStream` (a caller that decodes one passes
`output_frame` to its `Demuxer`), or the transport and queued data (hyper's read buffers, and output
waiting in a channel, where each `Bytes` can keep its parent allocation alive).

`response_body` bounds every whole body this crate reads itself: a refusal (which keeps its status
and kind), the `wait` answer, and the `exec`, `stats`, `raw_get`, `raw_request` and `raw_spec`
answers. An oversized success is an `Other` error, except for `ping`, which uses only its headers.

`attach`, `wait`, `events_established` and the `exec`, `logs`, `stats` and `raw_spec` calls send
their request themselves, over hyper on the `Config`'s endpoint (unix; `tcp` adds plain TCP with
keepalive on, 15 seconds idle and apart and nine probes on Linux; `tls` adds rustls), because
bollard hides when a streaming call's headers arrive, decides the framing of an attach, an exec
session or a log itself, and its typed models drop or rename fields. They send the config's
`User-Agent` and API version.
Over TLS, bollard's calls and these share one set of rustls settings, read from the certificate
directory at each connection: the engine is trusted through `ca.pem` alone, as bollard's
`connect_with_ssl` does it, never through the system's roots, and `cert.pem` and `key.pem` are
presented. An engine whose certificate comes from a public CA needs that CA in `ca.pem`. `connect`
refuses (`ConnectError::Client`, naming the file) a `ca.pem`, `cert.pem` or `key.pem` that is
missing or unusable; one broken certificate in `ca.pem` is enough.

A dial that fails, on these calls or through `Error::at_host` for bollard's, reads as moby client
v0.6.2's `doRequest` words it, naming `Config::daemon_host`: a refused or timed-out dial is `Cannot
connect to the Docker daemon at <host>. Is the docker daemon running?`, permission denied is
`permission denied while trying to connect to the docker API at <host>`, and a missing unix socket
is `failed to connect to the docker API at <host>; check if the path is correct and if the daemon
is running: dial unix <path>: connect: no such file or directory`. Its kind is `Unavailable` and its
`source` the `io::Error`. A failure after the connection was made keeps its own text, and moby's
texts for a name that does not resolve and its catch-all `error during connect` are not reproduced.

It depends on `bollard` (pinned `=0.22.0`, only `pipe`; `tcp` adds `http`), `http`, `hyper`
(`client`, `http1`), `hyper-util`, `http-body-util`, `bytes`, `serde_json`, `serde_urlencoded`,
`futures-util`, `thiserror`, `tokio` (`rt`, `time`, `sync`, `macros`, `net`; `io-util` with
`attach`, `exec`, `logs` and `test-util`) and `tokio-util`; `tcp` adds `socket2`, and `tls` adds
`rustls` on aws-lc-rs, `tokio-rustls`, `hyper-rustls` and `rustls-pki-types`. `tls` does not turn on
a TLS feature of bollard's, so `docker_client::bollard` has no `connect_with_ssl`.

#### The cryptography provider

`docker-client`'s `tls` and `testenv-core`'s `bollard-ssl` turn on rustls's `aws_lc_rs` feature, and
nothing in this workspace turns on `ring` (`deny.toml` bans it), which rustls deprecates for its lack
of post-quantum key exchange. Features add up over a consumer's whole graph, so what else uses rustls
there matters:

- `docker-client` names its provider. It works with any other provider in the graph, and neither reads
  nor installs the process's default.
- Code that leaves the choice to rustls (`ClientConfig::builder()`, `ServerConfig::builder()`, and
  bollard's `connect_with_ssl` and `connect_with_defaults` over TLS, which a suite reaches through
  `bollard-ssl`) panics once both `aws_lc_rs` and `ring` are on and no default is installed. Turn the
  other crates' `ring` features off, as `cargo tree -i ring -e features` shows them, or else call
  `rustls::crypto::aws_lc_rs::default_provider().install_default()` first thing in `main`.
- `Cargo.lock` may list `ring` even so, as an optional dependency of `rustls-webpki` that is never
  built: `cargo tree -i ring --target all` tells.

`aws-lc-sys` compiles C and assembly: a build needs a C compiler and `ar` for the target (`cc`, or zig
through cargo-zigbuild), but on the usual targets neither CMake nor the network.
`AWS_LC_SYS_CMAKE_BUILDER`, `AWS_LC_SYS_NO_ASM`, a sanitizer or a target without prebuilt bindings
makes it ask for CMake.

### testenv-core

What the projects' test environments share: their Docker suites (`harness = false` runners with
Go's test output) and their meta-tests. With no feature it needs no Docker, network or runtime.
The suites' tests, clusters, images, label names and variables stay theirs; they pass them in.

| Item | What it is |
| --- | --- |
| `run_filter::RunFilter` | Go's `-run` (levels split on `/`, alternatives on a top-level bar, unanchored); a pattern that selects nothing is an error |
| `Error` | a message with Go's `%w` context chain and `errors.Join` |
| `envid::EnvIds` | `{bytes, label, prefix}`: `generate`, `resource_name`, `label_filter` (Engine API), `cli_filter` (`label=…`); `random_hex` |
| `sweep_rules` | `SweepRules::decide` (stale, same host and PID namespace, owner dead), `SweepRules::decide_kept` (a run a failure retained, labelled `<keep label>=true`, is never removed), `Owner`, `parse_owner`, `current_owner`, `hostname`, `current_pid_namespace`, `stale_after_from_env(name, default, getenv)`, `Labels` (`run_labels`, `record`, `record_keeping` into `Listed`), `Resources::cleanup_command` |
| `toolgate::Gate` | `{require_env, tools, locate, note}`: a tool on `PATH` or under the nearest ancestor's directory, a skip with a note or, with the variable at `1`, a failure (`Required`); `lookup`, the testable `lookup_in`; `repo_root!()` |
| `gitenv` | `isolate(&mut Command)`: no `GIT_*` redirection, no user or system config; `REPOSITORY_VARS`, `redirects` |
| `identity` | `IDENTITY_FLAG` (`-help`), `Answer` and `Text` (an implementation's whole answer), `excerpt` (Go or Rust quoting), `is_static_elf` |
| `context` (`async`) | Go's `context.Context` on tokio: `with_timeout`, `with_cancel`, `without_cancel`, `run` |
| `testing` (`async`) | `TestHandle` (`log`, `error`, `fatal`, `skip`, `cleanup`, `run`, and `temp_dir`, Go's `t.TempDir`: a directory removed by a cleanup registered at the call, so it runs in turn with the others), `Fatal`, `OrFatal`, `Outcome`, `Test`, `Suite<S>`, and `Runner` over a `RunnerConfig` (`--run`, the suite deadline, SIGINT and SIGTERM, the tally) |
| `runner` (`sync`) | bitgauge's runner: `TestCase<S>`, `Test`, `main`, `main_selected`, `run`, `run_selected`, each given the prefix of the tests' temporary directories (bitgauge's `bitgauge-test-`); libtest's flags accepted |
| `redact` (`redact`) | no logging crate: `Log` (the trait the sweep logs through), `Logger` (plain `&str` fields to a writer, `secret` fields redacted), `Level`, `Secret`, `redact_env` |
| `host` (`bollard`) | `HostSweep {labels, resources, op_timeout}`: `sweep`, `list_environments`, their keep-aware `sweep_keeping` and `list_environments_keeping` (a keep label), `cleanup`, the removals; `sweep_rules`, `process_alive`, `with_timeout`, `OpError` |
| `dind` (`dind`) | a Docker Swarm of `DinD` nodes on the host daemon: `up(&ctx, Spec, Host, after_swarm)` (a bridge network, one manager and `workers` privileged `docker:dind` nodes on plain TCP 2375, Swarm init and join, every daemon pinged and every node Ready, after a keep-aware sweep with the suite's `SweepRules`) returns the `Cluster` and what the suite's `after_swarm` step made; `Spec {env_id, dind_image, managers (1 only), workers, keep: OnFailure, names: Names, logger}`, `Names {env_ids, labels, keep_label, resources}`; a failed bring-up or step keeps the run labelled `<keep_label>=true` or removes it, and a dropped `up` removes it from a guard; `Cluster` (`down`, `labels`, `workers`, `ensure_host_image`, `pause_node`, `unpause_node`), `Node::client` (plain HTTP, no API version sent), `poll_until` |

Each consumer passes its own: swarm-scheduler-exporter and swarm-device-access build `async`,
`bollard` and `redact` with their envid bytes, labels, stale-after and suite-deadline variables,
resources and tally, swarm-scheduler-exporter and runhold adding `dind` with their environment
reading, keep label and setup step; bitgauge builds `sync` and the default modules;
awtrix-controller, swarm-rootless-docker and `repo-meta` the default features, for the tool gate and
git isolation.
`bollard` builds bollard 0.22.0 with `pipe` only and re-exports it as `testenv_core::bollard`,
`dind` adds `http`, and `bollard-ssl` adds `aws-lc-rs` (TLS with that
[provider](#the-cryptography-provider)), for a suite that speaks TLS to its nodes through
the re-export instead of a bollard dependency of its own.
Give `host` and `dind` a host client that pins no API version (bollard's `*_defaults` constructors,
`connect_with_host` or `docker_client::connect`): an explicit constructor sends the version it is
given, which an older host daemon refuses.

It depends on `jiff` and `regex`; `async` adds `tokio` (`rt`,
`time`, `signal`, `macros`), `tokio-util` and `tempfile`, `sync` adds `tempfile`, `redact` adds
nothing, `bollard` adds `bollard` and `rustix` (`process`), and `dind` adds `docker-client`
(`tcp`, with bollard's `http`) and `futures-util`.

### repo-meta

The checks the projects' meta-tests repeat. Each takes the repository (`Repo::new(root)`, the root
from `testenv_core::repo_root!()`) or the text it checks and returns `Vec<Problem>`, empty when
the repository passes; a check never panics on what it reads, and input on which it would pass
having checked nothing (no file, no rule) is itself a problem. The caller asserts with
`assert!(problems.is_empty(), "{}", report(&problems))`. What differs between the projects (the
members, the pins, the jobs, the hooks) is a parameter; every check is as strict
as the strictest project's.

`repo_root!()` is fixed at compile time: a test binary checks the checkout it was built from. A
scratch copy or a second worktree builds into a target directory of its own (or cleans the
shared one first), or its binary goes on checking the copy it was built from.

What stays in a consumer's own meta-tests: swarm-rootless-docker's exact dind image, last-USER,
single user-rewrite and no-apk rules and its `base.name` label; awtrix-controller's and
swarm-rootless-docker's `label_arguments_are_supplied`; swarm-rootless-docker's
`meta/tests/release.rs`, adapted from swarm-scheduler-exporter's for its launcher, which keeps its
own rules and does not use `release`; beside `release`, bitgauge's toolchain reading
(`the_toolchains_are_the_ones_that_built_the_binaries`) and runhold's `toolchain_problems` (the
Rust and Node toolchain hand-over from the build to the tag), `asset_list_problems` (every
`BINARIES` × `PLATFORMS` binary in the upload, debugging and attestation lists), the
`scripts/image-test.sh` rule (a privileged job runs only `--tier smoke`, never `--source-build`;
the scan exempts that script for it), `tag_gate_problems` (the packaging script's look at the
remote before its push), the checksum order, the reused-image match,
`a_published_binary_that_cannot_be_trusted_is_refused`, `a_tag_the_build_did_not_see_is_refused`
and `the_tag_is_made_only_with_a_readable_record`; and every check that runs a tool, such as
droast.

What upstream tools check instead: relative Markdown links and fragments are
`markdownlint-rule-relative-links`' (in the markdownlint-cli2 hook), and the licence headers are
make-common's `check-license-headers` hook's, from each repository's own `.license-headers.conf`. A
pin outside the Rust presets is a `PinSource` with the project's own pattern, held by `one_value`.

| Module | What it checks |
| --- | --- |
| `Repo`, `Problem`, `report` | the repository under test (`Repo::new`, git with the process's environment, so a commit hook's index) or a scratch one (`Repo::scratch`, git isolated); the tracked files (`tracked`, `tracked_or_new`, `files_under`), reads that become problems (`try_read`); `file:line: message` problems |
| `workspace` | `lint_opt_in` (the root's `[workspace.lints]`, every member's `[lints] workspace = true`, the expected members), `lint_copy_problems` (a second workspace's `[workspace.lints]` is the first one's), `packages` (the package names of a workspace) |
| `dockerfile` | the parser (`parse`, `Stage`, `Instruction`, `syntax`; an `escape` directive other than `\` or a heredoc is `Malformed`), `tag_pinned`, `digest_pinned`, `from_dhi`, `base_pinned`, `repository`, `tag`, `labels` |
| `image` | `dockerfiles` (tracked or new, `Dockerfile.<name>` included), `syntax_problems` (required or optional), `stage_problems` with a `BasePolicy` (`DhiTagElseDigest`, `DhiOnly`, `TagOnly`) |
| `toolchain` | `one_value` (one pin read from several files, over `PinSource`s and `PinValue`s), the `PinSource` presets for the Rust release (`rust_channel`, `rust_channel_line`, `rust_version`, `rust_version_line`, `rust_image_tag`, `rust_version_arg`), `rust_release` and `toolchain_targets` (from `rust-toolchain.toml`), `make_value` (make's value of a variable, `export`, `override`, `?=` and `+=` read as make reads them), `always_run_problems` (a pre-commit hook that reads the whole tree always runs, takes no file names and runs at the given stage alone) |
| `git_pins` | `git_pins` and `root_git_pins` (every dependency on the rust-common git URL, `RUST_COMMON_URL` or the caller's, has a `tag` of the form `vX.Y.Z`, a `version` equal to its `X.Y`, and one tag shared by all; none at all is a problem) |
| `ci` | `CiGates` (the result job needs every gate job; the pre-commit job skips something, and every hook it skips exists and is run by a job the result job needs); `CiWiring` and `GatedSteps` (a job, or a step of a required job, is skipped only on an explicit decision of gh-composite-actions' `ci-changes`, and `ci-result` accepts only the skips declared); `AuditSplit` (cargo-deny's advisories in the audit job alone); `fetch_problems` (the offline job fetches the lock file of every workspace before `make rust-deny-offline`); `command_problems` (a job runs the command of the hook it stands in for, unconditionally); `cache_problems` (one writer per shared Rust cache key across a matrix as GitHub expands it, a literal matrix told apart by the `shared-key` rendered for each leg or by `save-if` pins, a matrix given as an expression only by `strategy.job-index`, and a literal matrix with one saving leg needing neither; a `save-if` is read only as a plain `&&` of `matrix.<path> == <literal>` and `strategy.job-index == <n>` terms beside terms that read no leg, and anything else that reads a leg, a key it cannot render, a `save-if` that selects no leg, a comparison it cannot evaluate as GitHub would and a matrix of more than 4096 legs are reported; and no ignored `key`); `python_problems` (one exact Python in CI, its inline-comment jobs and the pre-commit warm-up, and in the key of the restored cache); `ChangeRules` (the `ci-changes` rules file: every tracked file has a rule, and none hides a dependency input: cargo-deny's, and those the caller names for another audit) |
| `meson` | `CargoTestSplit` (the packages of the `cargo-test` in an application's `meson.build`, run by a Flatpak build with `run-tests: true`, and those the CI jobs test with `cargo test -p`, are together exactly the workspace members) |
| `flatpak` | `VersionFiles` (one version in `Cargo.toml`, `Cargo.lock`, `meson.build` and the newest metainfo `<release>`), `screenshot_problems` (every metainfo `<image>` is a PNG git tracks in one directory, which holds no other), `string_continuation_problems` (no Rust string continued with a backslash, which `xgettext` extracts with its indentation) |
| `bump_release` | `BumpRelease` with a `JobRule` per job (the callers of gh-reusable-workflows' `version-bump-pr`, `release-on-merge` and `simple-tag-and-release`: the triggers, the order, conditions and inputs of the jobs, `allowed_files` equal to the version files, one commit for every call, full SHAs, no secret and no environment), `ReleaseAssets` (the publisher attaches the one merged artifact, whose list of files is checked first, by the job's own step or by gh-reusable-workflows' `flatpak-release-assets`) |
| `boundary` | `check(root, url, exceptions)`: in a consumer's `cargo metadata --locked --all-features`, every crate whose types cross rust-common's API (`TABLE`, active by feature) is one package ID, and no workspace member declares a re-exported one outside an `Exception`; `check_metadata` on parsed output (see [Crates at the boundary](#crates-at-the-boundary)) |
| `vacuous` | `VacuousFlags` (`core`, `with_rust`): what turns a failing gate into a pass (an `or true`, `continue-on-error`, `if: false`, make's `-` prefix, `--cap-lints`, cargo's `--skip`, `--passWithNoTests`, …) and a clippy run without `-D warnings`, with `AllowedFragment` exceptions that must each be used |
| `release` | `ReleaseSplit` (the release workflow's build job holds nothing and runs the build command, no privileged job builds, sets up a cache or, unless `publisher_toolchain`, a toolchain, the jobs a `ConditionModel` (`DependabotRoot`, `AfterSkippable`, `OnlyPublisher`) can leave behind a skipped one write their own condition, the publisher requires its gates and downloads only a successful build's attempt, and nothing publishes before the wait for the audit and the tag gate right after it); `script_scan_problems` (the repository scripts a privileged job runs, read through the caller's reader and scanned however deep, one it cannot read refused unless exempt); `Assembly` (the build's record of the binaries' digests and the publisher's assembling step, run as written in a `ScratchRepo`, `dist_problems` on what they assembled, and `plan_problems`, a `release-mode` plan's hand-over in every recovery state on the live workflow) |
| `yaml` | workflows and the pre-commit configuration as `serde_json::Value`: `action_steps`, `jobs`, `pre_commit_hooks` |
| `scratch` | `ScratchRepo` (a git-isolated temporary repository, `repo()` a `Repo::scratch`), `ScratchRepo::run` (a script run in it) |

It depends on `testenv-core` (default
features: git isolation), `regex`, `serde-saphyr` and `serde_json` (the YAML), `toml` and `tempfile`.

### tracing-setup

The subscriber awtrix-controller, swarm-rootless-docker and bitgauge each built: tracing-subscriber's
fmt layer, no ANSI, RFC 3339 UTC timestamps (optional), text or one flat JSON object per line. The caller
picks the writer (stdout, stderr, a bounded lane), the level, the format and the options; the crate
parses no configuration.

| Item | What it is |
| --- | --- |
| `build(writer, Format, level, Options) -> Dispatch` | the subscriber; `Format::Text` or `Format::Json` (`flatten_event`) |
| `Options::new().target(bool).span_fields(bool).time(bool)` | the target before the message (text) or as `"target"` (JSON), the JSON `"span"`/`"spans"` fields, and the timestamp (`shows_time()`); all shown by default, tracing-subscriber's own default; bitgauge turns the first two off, a process whose supervisor stamps the lines turns `time` off |
| `build_reloadable(writer, Format, level, Options) -> (Dispatch, ReloadHandle)` | the same subscriber with a `reload` layer for the format and another for the level; the writer must be `Clone` |
| `ReloadHandle` | `reconfigure(Format, level)`, `set_level`, `set_format`, each `Result<(), ReloadError>`; `Clone + Send + Sync`, usable after the `Dispatch` is installed globally (a SIGHUP reload); it fails once the subscriber is dropped |
| `install_global(Dispatch)` | the process's global default; `InstallError` when one is installed |
| `install_log_bridge()` (`log-bridge`) | routes the `log` facade in, each record with its own target, file and line (tracing-subscriber's `tracing-log` feature) |
| `testing::Capture` (`testing`) | a writer keeping what a test logged: `bytes`, `text`, `json_lines` |
| `testing::set_default(&Dispatch)` (`testing`) | a scoped default that never loses a record to tracing's interest cache when tests run in parallel |

### service-kit

What a service's `main` repeats. Every message, exit code and default stays the caller's.

| Item | What it is |
| --- | --- |
| `buildinfo!(PREFIX, Defaults)` | the `<PREFIX>_VERSION`, `_COMMIT` and `_DATE` stamps, read with `option_env!` in the calling crate, as a constant `BuildInfo`; `Defaults` gives the value of each unstamped field and whether an empty stamp is kept (`EmptyStamp::Kept`) or counts as unstamped (`EmptyStamp::Unstamped`) |
| `runtime::build_runtime` (`runtime`) | the multi-thread runtime, every driver on, with the caller's worker count or tokio's default |
| `runtime::run_until_exit`, `runtime::Exit` (`runtime`) | runs the program on that runtime, then bounds the runtime's shutdown by what is left of the `Exit`'s deadline; the exit code is the program's own type |
| `signal::shutdown_signal`, `signal::lazy_shutdown_signal` (`runtime`, Unix) | SIGINT or SIGTERM, with the handlers installed when called, or when first polled |
| `signal::hangup_channel` (`runtime`, Unix) | SIGHUP into a channel holding one pending signal |
| `http::serve`, `http::ServerConfig`, `http::Outcome` (`http`) | a minimal HTTP/1 server on hyper: serves a tower service (an `axum::Router`) on a bound `TcpListener`; `TCP_NODELAY`, a header-read timeout, header count and size bounds, a write-stall timeout (a connection whose peer leaves a write pending, with no byte leaving, for that long is closed, a body streamed after the handler returned included), a transient accept-error backoff (5 ms to 1 s), optional `with_upgrades()`; returns `Drained` or `DeadlineExceeded` (`ListenerFailed` for a listener error) |
| `http::Lifecycle`, `http::Peer` (`http`) | the `stop` and `cut` tokens and the tracker of the server's tasks, also put in every request's extensions with the `Peer` address: on `stop` each connection gets `graceful_shutdown`, `serve` waits for the tracker until the drain deadline, then cancels `cut`, which drops the remaining connections; a handler that upgrades `spawn`s the upgraded task on the lifecycle and watches `cut_token()` |
| `process::ProcessCollector` (`process-metrics`) | prometheus-client's `Collector` for the nine `process_*` families of the Prometheus Go client, read from `/proc` on Linux (nothing elsewhere), with the Go client's names, types and help texts: `process_cpu_seconds_total`, `process_open_fds`, `process_max_fds`, `process_virtual_memory_bytes`, `process_virtual_memory_max_bytes`, `process_resident_memory_bytes`, `process_start_time_seconds`, `process_network_receive_bytes_total`, `process_network_transmit_bytes_total` |

Without features it has no dependency; `runtime` adds `tokio` (`rt-multi-thread`, `signal`, `sync`,
`time`, `macros`); `http` adds `hyper` (`http1`, `server`), `hyper-util`, `tokio` (`net`),
`tokio-util`, `tower-service`, `bytes` and `libc` (constants only), re-exporting `tokio_util` and
`tower_service`; `process-metrics` adds `prometheus-client`, re-exported as
`service_kit::prometheus_client`.

## Using a crate

Depend on a crate by tag. The `version` requirement is the tag's `<major>.<minor>` (`"0.1"` for
`v0.1.Z`); Cargo checks it against the crate's own version, and it keeps cargo-deny's
`wildcards = "deny"` satisfied:

```toml
[dependencies]
clock = { git = "https://github.com/leinardi/rust-common", tag = "vX.Y.Z", version = "X.Y" }
```

A consumer's `deny.toml` allows the git source:

```toml
[sources]
allow-git = ["https://github.com/leinardi/rust-common"]
```

`Cargo.lock` records the commit the tag pointed at. Releases are `vX.Y.Z` tags, never moved once
published (see [SECURITY.md](SECURITY.md)).

The workspace's `rust-version` is the language line (`1.98`), so a consumer on any 1.98 patch
release builds it; this repository itself pins its toolchain in `rust-toolchain.toml`.

## Crates at the boundary

A crate whose types appear in a rust-common crate's public API must be one package (the same name,
version and source) everywhere in a consumer's graph: two copies compile apart, and a type of one
does not implement the other's traits (`E0277`) or is not the other's type (`E0308`).

- A pre-1.0 third-party crate in a crate's public API is re-exported at that crate's root and is
  part of its semver, so moving it is a breaking release: `docker_client::bollard`,
  `testenv_core::bollard` (`bollard`), `service_kit::prometheus_client` (`process-metrics`),
  `service_kit::tokio_util` and `service_kit::tower_service` (`http`) and
  `tracing_setup::tracing_subscriber`.
- Three pre-1.0 crates are guarded rather than re-exported: `tracing` 0.1, which consumers keep
  declaring by choice; `futures-core` 0.3, whose `Stream` reaches the API through `futures-util`;
  and `tokio-util` 0.7 under `docker-client` and `testenv-core` (`async`), where only
  `CancellationToken` crosses (re-exported as `docker_client::CancellationToken`) and the crate is
  re-exported by `service-kit` (`http`) alone. A consumer may declare these, at rust-common's
  package.
- A consumer imports a re-exported crate through the re-export and does not declare it, except
  under an exception with a reason.
- Every boundary crate, re-exported or not (`tracing`, `tokio`, `hyper`, `http`, `http-body`,
  `bytes`, `futures-core`, `serde_json`, `jiff`, `toml`, `regex`, `tokio-util` under
  `docker-client` and `testenv-core`), resolves to one package ID in the consumer's graph.

`repo_meta::boundary::TABLE` lists every third-party dependency of every crate with its role, and
a consumer's meta-test runs `repo_meta::boundary::check` with its exceptions (after
`cargo fetch --locked` in CI):

```rust
use repo_meta::boundary::{Exception, check};

let problems = check(
    &root,
    "https://github.com/leinardi/rust-common",
    &[Exception { member: "testenv", package: "tokio-util", reason: "its io feature" }],
);
assert!(problems.is_empty(), "{}", repo_meta::report(&problems));
```

## Working on a crate and a consumer together

To try an unreleased change from a consumer, point the consumer's dependency at a local clone with a
`[patch]` section in the consumer's root `Cargo.toml`, keyed by this repository's URL:

```toml
[patch."https://github.com/leinardi/rust-common"]
clock = { path = "../rust-common/crates/clock" }
```

Every rust-common crate the consumer uses, directly or through another rust-common crate, needs its
own line, or Cargo resolves two copies. Remove the section before committing: CI cannot see the
path.

## Development

`make verify` builds, formats, lints, tests and documents the workspace, and `make check` runs every
pre-commit hook. [CONTRIBUTING.md](CONTRIBUTING.md) lists the prerequisites and the commit
conventions; [AGENTS.md](AGENTS.md) has the layout, the rules the crates keep and the validation
matrix.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Most of the code here is extracted from the author's own projects, which are licensed MIT
(swarm-scheduler-exporter, awtrix-controller, swarm-rootless-docker), Apache-2.0
(swarm-device-access) and GPL-3.0 (bitgauge). As the sole author of that code, Roberto Leinardi
relicenses it here under MIT OR Apache-2.0. The projects themselves keep their own licenses.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this repository by you, as defined in the Apache-2.0 license, shall be dual-licensed as above,
without any additional terms or conditions.
