# AGENTS.md

## What this is

A Cargo workspace of small library crates shared by the `leinardi/*` Rust projects
(swarm-scheduler-exporter, swarm-device-access, bitgauge, awtrix-controller, swarm-rootless-docker),
consumed as a git dependency by `vX.Y.Z` tag and never published on crates.io. Most of the code is
extracted from those projects, where copies had drifted apart; here it lands once, with the union of
the fixes. The README is the user-facing contract: the crate list, how to depend on a tag, the
`[patch]` workflow and the licence. Edition 2024, toolchain pinned in `rust-toolchain.toml`,
`rust-version = "1.98"`, licensed MIT OR Apache-2.0.

## Common commands

Build / test / lint use Make wrappers around `cargo`, workspace-wide and `--locked`:

```bash
make verify               # rust-build, rust-fmt-check, rust-clippy, rust-test and rust-doc
make rust-build           # cargo build --workspace --all-targets --all-features
make rust-test            # cargo test --workspace, the meta-tests included
make rust-clippy          # clippy over every target and feature, warnings as errors
make rust-fmt             # cargo fmt --all (rust-fmt-check only checks)
make rust-doc             # cargo doc --workspace --all-features --no-deps, warnings as errors
make rust-feature-matrix  # each crate on its own under every set in feature-sets.toml
make rust-deny            # cargo-deny: advisories, licences, bans and sources (network required)
make rust-deny-offline    # the same without the advisories, offline after cargo fetch --locked
make audit-deps           # cargo-deny advisories only (network required)
make check                # pre-commit on all files: the local gate, as CI's pre-commit-all
make check-stage          # pre-commit on the staged files only
make pre-commit-install   # installs the pre-commit and commit-msg hooks
make help                 # lists every target
```

`rust-run` and `rust-dist` come with make-common's `rust.mk` but do not apply: there is no binary.

Single test: `cargo test -p <crate> <name>`, or `cargo test -p meta --test feature_sets`.

The Makefile pulls shared snippets from `leinardi/make-common@v1` into `.mk/` on first run,
`rust.mk` (the `rust-*` targets and `verify-rust`) among them. To refresh:
`make mk-common-update`. Project targets live in the local `.mk/*.mk` files listed in
`MK_LOCAL_FILES` (`verify`, `audit-deps`, `rust-feature-matrix`), never as recipes in the Makefile.

## Layout

| Path | What lives there |
| --- | --- |
| `Cargo.toml` | the workspace: members listed explicitly (never a glob), `[workspace.package]`, the one `[workspace.lints]` set |
| `crates/<name>/` | the library crates, one directory each, named as the package; each is a workspace member and has a `feature-sets.toml` entry |
| `meta/` | the meta-tests, which check the repository rather than the crates (`meta/tests/`, on `repo-meta`), the `feature-sets.toml` reader (`meta/src`), and the `feature-matrix` runner (`meta/src/bin`) |
| `feature-sets.toml` | the per-crate feature sets `make rust-feature-matrix` lints (`-D warnings`) and tests; its format is documented at its top |
| `deny.toml`, `clippy.toml`, `rustfmt.toml`, `rust-toolchain.toml` | cargo-deny policy, clippy settings (no application bans), formatting, the pinned toolchain |
| `Makefile`, `.mk/`, `scripts/bootstrap-mk-common.sh` | make-common: shared snippets in `MK_COMMON_FILES`, local ones in `MK_LOCAL_FILES` |
| `.github/workflows/ci.yaml` | `pre-commit-all`, `rust`, `feature-matrix`, `conventional-commits`, `changes`, `audit` (the advisories, skipped when `changes` finds no dependency input changed and off pull requests) and the `ci-result` aggregator; the reviewdog jobs on pull requests |
| `.github/ci-changes.rules` | which paths the `audit` job reads, for gh-composite-actions' `ci-changes`; a pull request is judged by its base's copy |
| `.github/workflows/scheduled-scan.yaml` | the advisories against `main`, weekly |
| `.github/workflows/release.yaml` | the **Release** workflow, on gh-reusable-workflows: a dispatch checks the advisories (`audit`), writes the crates' version (`make release-bump`) on a `release/vX.Y.Z` branch and opens its pull request (`version-bump-pr`); its merge is checked and waited on (`release-on-merge`), audited again and tagged `vX.Y.Z` (`simple-tag-and-release`) |
| `.github/workflows/pre-commit-warmup.yaml` | refreshes the pre-commit cache on `main` (hook config change, weekly) and prunes the older entries |
| `.github/workflows/ai-review.yaml`, `.ai-code-review.yaml` | the review of every pull request by ai-code-review and its settings ([Pull request reviews](#pull-request-reviews)) |
| `.license-headers.conf` | which files carry the licence header and its text, for make-common's `check-license-headers` hook |
| `scripts/` | the make-common bootstrap, the release bump (`release-bump.sh` and its `release-bump.test.sh`, behind `make release-bump` and `make release-bump-test` in `.mk/release.mk`) and the Claude Code `rustfmt` hook (`scripts/hooks/rustfmt-on-edit.sh`, wired in `.claude/settings.json`) |
| `.agents/skills/` | project skills; `.claude/skills` is a symlink to it |

The meta-tests (`cargo test -p meta`) need nothing beyond cargo and git. They run the `repo-meta`
crate's checks on this repository, with its parameters: every workspace member opts into the
workspace lints (`workspace_lints.rs`); the Rust line and one ShellCheck are pinned everywhere
(`toolchain.rs`); no gate passes on nothing (`vacuous_flags.rs`); `ci-result` needs every gate and
accepts only the agreed skips, every skipped hook is run elsewhere, the CI caches have one writer
each and every file has a rule in `ci-changes.rules` (`ci_gates.rs`); `feature-sets.toml` covers
every crate and every feature it declares, while the matrix fails a set that leaves a warning
(`feature_sets.rs`, on `meta/src`); and `repo_meta::boundary::TABLE` classifies every third-party
dependency of every crate and lists exactly the root re-exports, while `boundary::check` reads real
`cargo metadata` (`boundary_table.rs`, on `meta/src`). Each test file also runs its checks on a
scratch tree or an altered copy with a planted violation, so none is trusted on the strength of
having found nothing to check.

### Generated or vendored: never hand-edit

- `.mk/help.mk`, `.mk/password.mk`, `.mk/pre-commit.mk`, `.mk/rust.mk`, `.mk/.mk-common-version`
  and `scripts/bootstrap-mk-common.sh`: fetched from make-common; refresh them with
  `make mk-common-update` and port a change upstream.
- `crates/*/tests/testdata/**`: byte-for-byte captures and golden files (`.gitattributes` marks them
  `-text`; the whitespace hooks skip them).

## Rules for the crates

- **Provenance.** Each extracted file carries, in its module doc, the line
  `Extracted from <repo>/<path> at <sha>` naming the copy it came from (the best one, with the
  other copies' fixes merged in). A file assembled from several copies names each. The reasoning
  behind a merge lives in the commit body.
- **A behaviour difference between consumers is a parameter, never a fork.** Where two projects
  legitimately behave differently (an exposition format version, a log style, a timeout, a user
  agent), the crate takes a parameter or a feature and each project passes its own value. One
  project's behaviour is never forced on another, and a crate never grows a copy per consumer.
- **No application policy.** A crate does not log to the process's output, read the wall clock
  behind the caller's back or pick a consumer's defaults: it takes a writer, a clock and settings.
  The consumers' clippy bans are theirs; `clippy.toml` here bans nothing, and a ban added later
  comes with `disallowed_methods = "deny"` in `[workspace.lints.clippy]`.
- **Dependencies run downward.** A crate depends only on the crates before it in the README's
  table, and adds a dependency only for what it uses, with `default-features = false` where the
  defaults pull in more.
- **Crates at the boundary.** A pre-1.0 third-party crate whose types appear in a crate's public
  API is re-exported at that crate's root (`pub use X;`) and is part of that crate's semver, so
  moving it is a `!`. Three pre-1.0 crates are guarded instead (one package ID, not re-exported):
  `tracing` 0.1, which consumers keep declaring by choice; `futures-core` 0.3, whose `Stream`
  reaches the API through `futures-util`; and `tokio-util` 0.7 under `docker-client` and
  `testenv-core` (`async`), where only `CancellationToken` crosses (re-exported as
  `docker_client::CancellationToken`) and the crate itself is re-exported by `service-kit` (`http`)
  alone. Consumers import a re-exported crate through the re-export and do not declare it, except
  for the exceptions they list. Every boundary crate, re-exported or not, must
  resolve to the same Cargo package ID (name, version and source) everywhere in a consumer's graph
  (`repo_meta::boundary::check`). Every third-party dependency of every crate has an entry in
  `repo_meta::boundary::TABLE` (`Reexport`, `Guarded` or `Internal` with a reason), and the root
  re-exports are exactly its `Reexport` entries (`meta/tests/boundary_table.rs`).
- **Every feature is built alone.** A new crate is added to the workspace `members` and to
  `feature-sets.toml` in the same change, with a `{ no-default-features = true }` set, an
  `{ all-features = true }` set and each exact set a consumer uses.
- **Lints.** Every member opts in with `[lints] workspace = true`. Lints are silenced only with
  `#[expect(lint, reason = "...")]`: `allow_attributes` is denied, the reason is mandatory, and an
  `#[expect]` that stops firing fails clippy with `-D warnings` (`make verify`, the hooks, CI).
- **Versions.** Every crate takes `version.workspace = true`, so a tag carries one version for all
  of them, and `[workspace.package] version` is the version being tagged; a consumer pins the tag
  and requires its `<major>.<minor>` as `version`.

## Licence headers

Every Rust and shell source, the Makefile and every repo-local `.mk` snippet carries the
MIT OR Apache-2.0 header, with the year of the file's first commit (`.license-headers.conf`, read by
make-common's `check-license-headers` hook). Copy it from an existing file of the same kind;
`.idea/copyright/` holds the same text for IntelliJ. A file extracted from a consumer gets this
header in place of its original one, whatever that was (MIT, Apache-2.0 or GPL-3.0): the author
relicenses it here. The make-common files are exempt: they carry make-common's own header.

## Conventions

- Pin every action and reusable workflow by full commit SHA, with the version in a trailing comment
  (`@<sha> # vX.Y.Z`), except ai-code-review in `ai-review.yaml`, at `@v1`. The toolchain step is
  `rustup toolchain install`, which installs what `rust-toolchain.toml` names.
- Give every workflow a top-level `permissions: contents: read`, and widen it only on the job that
  needs more.
- Pass `${{ }}` expressions into `run:` scripts through `env:`, never inline them in the script.
- A new gating CI job is added to `ci-result`'s `needs` and to the `jobs` it passes the action, and
  a file no rule of `.github/ci-changes.rules` matches gets one. A hook that needs a system tool
  gets that tool installed in `pre-commit-all`; a hook that a dedicated job runs instead is listed
  in `pre-commit-all`'s `SKIP`, with the job named in a comment.
- Prose in Markdown wraps at 100 columns (markdownlint `line-length`, `.editorconfig`); tables, code
  blocks and headings may run longer.

## Pull request reviews

[ai-code-review](https://github.com/leinardi/ai-code-review) reviews every pull request with Claude
(`.github/workflows/ai-review.yaml`, settings in `.ai-code-review.yaml`; the versions on `main`
count). The App `leinardi-ai-review-public` posts the results. It replaces CodeRabbit: do not comment
`@coderabbitai` any more.

- **It starts by itself** when a pull request is opened, marked ready or pushed to. Comment `/review`,
  with nothing else in the comment, to get a review again or after a failed one. Every review uses the
  maintainer's Claude plan, so push finished work, not every small step.
- **One comment is the summary**, edited after each round: the result, the open findings and a prompt
  with all of them. New findings on the diff also get inline comments. Older reviews are hidden.
- **Check each finding against the code.** Fix it, or answer in its conversation why it does not hold:
  the next round reads the answer. Conversations about fixed findings are resolved automatically.
- **The required check `ai-code-review (main)`** is green when nothing blocks the merge, yellow while
  there is no result, and red for blocking findings or a failed review; its text gives the reason.
- **Approvals:** the App approves the maintainer's pull requests when nothing blocks them. It never
  approves those of bots, such as Dependabot, or from forks: they get the comment, the check and,
  where something blocks, a request for changes, and the maintainer decides. A fork's pull request
  needs a `/review` from the maintainer for each commit.
- A push makes the approval outdated, and a pull request has to be up to date with `main`: update it
  once, right before the merge.

## Commit messages

All commits MUST be Conventional Commits 1.0.0 **with a scope**:
`<type>(<scope>)[!]: <description>`, optional blank-line body and footers. Enforced by the
`conventional-pre-commit` `commit-msg` hook (`--force-scope`, installed by
`make pre-commit-install`) and by the `conventional-commits` CI job. Types: `feat`, `fix`, `docs`,
`test`, `refactor`, `perf`, `build`, `ci`, `chore`, `style`, `revert`. The scope is the crate
(`fix(service-kit): ...`, `feat(docker-client): ...`) or the area (`ci(rust)`, `build(make)`,
`docs(readme)`). Breaking changes use `!` before `:` or a `BREAKING CHANGE:` footer. Release notes
are not built from these messages: `gh release create --generate-notes` lists the merged pull
requests by title.

A release with no explicit version is derived by `svu` from the commits since the last `vX.Y.Z` tag,
so a wrong type ships a wrong version:

| Release | Commit | Example |
| --- | --- | --- |
| major | any type with `!` before the colon, or a `BREAKING CHANGE:` footer | `feat(tracing-setup)!: take the writer as a parameter` |
| minor | `feat` | `feat(docker-client): add the attach feature` |
| patch | `fix` | `fix(service-kit): enforce an earlier deadline at once` |
| none | everything else: `perf`, `refactor`, `build`, `ci`, `chore`, `docs`, `style`, `test`, `revert` | `docs(readme): fix a link` |

The highest bump among the commits wins; with only "none" commits since the last tag, a release
with no version fails with "nothing to bump".

**Pick the type by whether the change should ship, not by what kind of change it is.** Anything
that changes what a consumer builds when it moves to the next tag, and that it should receive, is
`fix` (or `feat`), even when it is a performance improvement, a refactor or a revert. A change to a
public signature that breaks a consumer is a `!`. Use `perf`, `refactor`, `style` and `revert` only
when the commit is deliberately not meant to trigger a release on its own. A `revert` of a shipped
`feat` or `fix` is itself a `fix`. `svu` matches `feat`/`fix` anywhere in the subject (e.g.
`prefix:` counts as `fix:`), so avoid a word ending in `feat` or `fix` directly before a colon in
other subjects. PRs land as merge commits, so every commit counts, not just the PR title. See
[`CONTRIBUTING.md`](CONTRIBUTING.md#releasing).

## Validation matrix

Run before considering an edit done. `make check` applies to every row.

| You edited | Run |
| --- | --- |
| `**/*.rs`, `Cargo.toml`, `Cargo.lock`, `clippy.toml`, `rustfmt.toml`, `rust-toolchain.toml` | `make verify` |
| a crate's `[features]`, its dependencies, `feature-sets.toml` | `make rust-feature-matrix`, `cargo test -p meta --test feature_sets` |
| `Cargo.toml`, `Cargo.lock`, `deny.toml` | `make rust-deny` (network) |
| `.github/workflows/**`, `.github/dependabot.yml` | `pre-commit run actionlint --all-files`; reason through each trigger the workflow has (pull request, push, dispatch, schedule) |
| `.pre-commit-config.yaml`, `Makefile`, `.mk/*.mk` in `MK_LOCAL_FILES` | `make check`, `make help` |
| `scripts/bootstrap-mk-common.sh`, the make-common `.mk` files | never by hand: port the change to make-common, then `make mk-common-update` and `make help` |
| `.license-headers.conf` | `pre-commit run check-license-headers --all-files`, and see a file without the header fail it |
| `scripts/release-bump.sh`, `scripts/release-bump.test.sh`, `.mk/release.mk` | `make release-bump-test`; `make release-bump VERSION=<higher>` changes only the version lines (then `git checkout Cargo.toml Cargo.lock`) |
| `meta/**` | `cargo test -p meta` |
| `**/*.md`, `.agents/skills/**` | `pre-commit run markdownlint-cli2 --all-files` (relative links and fragments, prose wrapped at 100 columns; without `--all-files`, pre-commit hides unstaged edits from the hook) |

## Project skills

Skills live in `.agents/skills/` (symlinked as `.claude/skills`). Load `adversarial-review` for any
review request ("review my diff", "is this ready to merge").
