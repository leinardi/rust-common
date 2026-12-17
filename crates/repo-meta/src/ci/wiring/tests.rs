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

//! The wiring checks on a whole workflow: it passes as it is, and each alteration that would let a
//! job be skipped or fail unseen is refused for its own reason.

use super::{AuditSplit, CiWiring, GatedSteps, JobSkip, cache_problems, python_problems};
use crate::ci::Output;
use crate::strings;
use crate::yaml::{Value, parse};

const WIRING: CiWiring<'static> = CiWiring {
    file: "ci",
    result_job: "ci-result",
    changes_job: "changes",
    annotate_only: &["yamllint"],
    skips: &[
        JobSkip::unneeded("rust", Output::Code),
        JobSkip::unneeded("image", Output::Heavy).and("needs.credentials.outputs.pull == 'true'"),
        JobSkip::unneeded("audit", Output::Deps),
        JobSkip::non_pr("conventional-commits"),
    ],
};

const AUDIT: AuditSplit<'static> = AuditSplit {
    file: "ci",
    offline_job: "rust",
    audit_job: "audit",
    audit_command: "make rust-deny",
};

const WORKFLOW: &str = "jobs:
  pre-commit-all:
    steps:
      - run: pre-commit run
  yamllint:
    if: github.event_name == 'pull_request'
    steps: []
  conventional-commits:
    if: github.event_name == 'pull_request'
    steps: []
  credentials:
    steps: []
  changes:
    outputs:
      code: ${{ steps.changes.outputs.code }}
      deps: ${{ steps.changes.outputs.deps }}
      heavy: ${{ steps.changes.outputs.heavy }}
    steps:
      - name: Checkout
        uses: actions/checkout@v7
        with:
          fetch-depth: 2
          persist-credentials: false
      - name: Decide
        id: changes
        uses: leinardi/gh-composite-actions/ci-changes@v1
  rust:
    needs: changes
    if: ${{ !cancelled() && needs.changes.outputs.code != 'false' }}
    steps:
      - run: cargo fetch --locked
      - run: |
          set -euo pipefail
          make rust-deny-offline
  image:
    needs: [changes, credentials]
    if: ${{ !cancelled() && needs.changes.outputs.heavy != 'false' && needs.credentials.outputs.pull == 'true' }}
    steps: []
  audit:
    needs: changes
    if: ${{ !cancelled() && needs.changes.outputs.deps != 'false' }}
    steps:
      - run: make rust-deny
  ci-result:
    if: always()
    needs:
      - pre-commit-all
      - conventional-commits
      - credentials
      - changes
      - rust
      - image
      - audit
    steps:
      - name: Check the needed jobs
        uses: leinardi/gh-composite-actions/ci-result@v1
        with:
          needs: ${{ toJSON(needs) }}
          jobs: >-
            pre-commit-all conventional-commits credentials changes
            rust image audit
          skips: rust:code image:heavy audit:deps conventional-commits:non-pr
";

fn document(text: &str) -> Value {
    parse("ci", text).unwrap()
}

/// `text` with `from` replaced once, which it must contain.
fn altered(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "the workflow no longer holds {from:?}");
    text.replacen(from, to, 1)
}

/// Each alteration of `text` is refused with exactly the given problems.
fn refused(
    text: &str,
    check: impl Fn(&Value) -> Vec<crate::Problem>,
    cases: &[(&str, &str, &[&str])],
) {
    assert_eq!(strings(&check(&document(text))), Vec::<String>::new());
    for (from, to, want) in cases {
        assert_eq!(
            strings(&check(&document(&altered(text, from, to)))),
            *want,
            "{from:?} -> {to:?}"
        );
    }
}

const CHECKOUT_PROBLEM: &str = "ci: changes's first step is not a checkout of the run's own commit \
                                with fetch-depth: 2 and persist-credentials: false";
const DECISION_PROBLEM: &str = "ci: changes's second step is not \
                                leinardi/gh-composite-actions/ci-changes with the id changes and \
                                no input of its own";

#[test]
fn each_hole_in_the_result_job_is_refused() {
    let needed = "audit changes conventional-commits credentials image pre-commit-all rust";
    let skips = "audit:deps conventional-commits:non-pr image:heavy rust:code";
    let drop_rust = format!(
        "ci: ci-result needs audit changes conventional-commits credentials image pre-commit-all \
         but expects {needed}"
    );
    let not_expected = format!(
        "ci: ci-result needs {needed} but expects audit changes conventional-commits credentials \
         image rust"
    );
    let more_skips = format!(
        "ci: ci-result accepts the skips audit:deps conventional-commits:non-pr image:heavy \
         pre-commit-all:code rust:code, not {skips}"
    );
    let no_skips = format!("ci: ci-result accepts the skips nothing, not {skips}");
    let always = "ci: ci-result does not run if: always(), so a failed job skips it and it counts \
                  as passing";
    let under_condition = "ci: ci-result runs leinardi/gh-composite-actions/ci-result only under \
                           a condition, or lets it fail";
    let verdict = "      - name: Check the needed jobs\n";
    refused(
        WORKFLOW,
        |workflow| WIRING.problems(workflow),
        &[
            ("    if: always()\n", "", &[always]),
            ("if: always()", "if: success()", &[always]),
            (
                "      - rust\n",
                "",
                &["ci: ci-result does not need the rust job", &drop_rust],
            ),
            (
                "            pre-commit-all conventional-commits",
                "            conventional-commits",
                &[&not_expected],
            ),
            (
                "skips: rust:code",
                "skips: rust,pre-commit-all:code",
                &[&more_skips],
            ),
            (
                "          skips: rust:code image:heavy audit:deps conventional-commits:non-pr\n",
                "",
                &[&no_skips],
            ),
            (
                verdict,
                "      - name: Check the needed jobs\n        if: success()\n",
                &[under_condition],
            ),
            (
                verdict,
                "      - name: Check the needed jobs\n        continue-on-error: true\n",
                &[under_condition],
            ),
            (
                "needs: ${{ toJSON(needs) }}",
                "needs: toJSON(needs)",
                &["ci: ci-result does not pass needs as ${{ toJSON(needs) }}"],
            ),
            (
                "needs: ${{ toJSON(needs) }}",
                "needs: '{}'",
                &["ci: ci-result does not pass needs as ${{ toJSON(needs) }}"],
            ),
            (
                "          skips:",
                "          changes-job: other\n          skips:",
                &["ci: ci-result does not read the decision of the changes job"],
            ),
            (
                "uses: leinardi/gh-composite-actions/ci-result@v1",
                "uses: someone/ci-result@v1",
                &[
                    "ci: ci-result has 0 steps that use leinardi/gh-composite-actions/ci-result, \
                     not one",
                ],
            ),
            (
                "  ci-result:\n",
                "  renamed:\n",
                &[
                    "ci: the CI workflow has no ci-result job",
                    "ci: renamed has an if, but is not one of the jobs that may be skipped",
                ],
            ),
        ],
    );
}

#[test]
fn each_hole_in_the_decision_is_refused() {
    let every_run = |key: &str| {
        format!("ci: changes has {key}: it must decide on every run, before any other job")
    };
    let (with_if, with_needs) = (every_run("if"), every_run("needs"));
    refused(
        WORKFLOW,
        |workflow| WIRING.problems(workflow),
        &[
            ("          fetch-depth: 2\n", "", &[CHECKOUT_PROBLEM]),
            (
                "          fetch-depth: 2\n",
                "          fetch-depth: 2\n          ref: main\n",
                &[CHECKOUT_PROBLEM],
            ),
            (
                "          persist-credentials: false\n",
                "",
                &[CHECKOUT_PROBLEM],
            ),
            ("        id: changes\n", "", &[DECISION_PROBLEM]),
            (
                "ci-changes@v1\n",
                "ci-changes@v1\n        with:\n          rules-file: other\n",
                &[DECISION_PROBLEM],
            ),
            (
                "        uses: leinardi/gh-composite-actions/ci-changes@v1\n",
                "        run: echo code=false >>\"$GITHUB_OUTPUT\"\n",
                &[DECISION_PROBLEM],
            ),
            (
                "        id: changes\n",
                "        id: changes\n        if: success()\n",
                &[
                    "ci: changes: \"Decide\" does not run unconditionally, or its failure counts \
                     as success",
                ],
            ),
            (
                "      deps: ${{ steps.changes.outputs.deps }}\n",
                "",
                &["ci: changes does not declare its deps output as \
                     ${{ steps.changes.outputs.deps }}"],
            ),
            (
                "code: ${{ steps.changes.outputs.code }}",
                "code: ${{ steps.changes.outputs.deps }}",
                &["ci: changes does not declare its code output as \
                     ${{ steps.changes.outputs.code }}"],
            ),
            (
                "  changes:\n",
                "  changes:\n    if: github.event_name == 'pull_request'\n",
                &[&with_if],
            ),
            (
                "  changes:\n",
                "  changes:\n    needs: pre-commit-all\n",
                &[&with_needs],
            ),
        ],
    );
}

#[test]
fn each_hole_in_a_skippable_job_is_refused() {
    let rust_if = "ci: rust does not run if: !cancelled() && needs.changes.outputs.code != 'false'";
    refused(
        WORKFLOW,
        |workflow| WIRING.problems(workflow),
        &[
            (
                "!cancelled() && needs.changes.outputs.code != 'false'",
                "needs.changes.outputs.code != 'false'",
                &[rust_if],
            ),
            (
                "needs.changes.outputs.code != 'false'",
                "needs.changes.outputs.code == 'true'",
                &[rust_if],
            ),
            (
                "    if: ${{ !cancelled() && needs.changes.outputs.code != 'false' }}\n",
                "",
                &[rust_if],
            ),
            (
                "  rust:\n    needs: changes\n",
                "  rust:\n    needs: credentials\n",
                &["ci: rust does not need changes, so it reads no decision"],
            ),
            (
                " && needs.credentials.outputs.pull == 'true'",
                "",
                &[
                    "ci: image does not run if: !cancelled() && needs.changes.outputs.heavy != \
                     'false' && needs.credentials.outputs.pull == 'true'",
                ],
            ),
            (
                "  conventional-commits:\n    if: github.event_name == 'pull_request'\n",
                "  conventional-commits:\n",
                &[
                    "ci: conventional-commits does not run if: github.event_name == \
                     'pull_request'",
                ],
            ),
            (
                "  credentials:\n",
                "  credentials:\n    continue-on-error: true\n",
                &["ci: credentials has continue-on-error: its failure would count as success"],
            ),
            (
                "  credentials:\n",
                "  credentials:\n    if: github.event_name == 'push'\n",
                &["ci: credentials has an if, but is not one of the jobs that may be skipped"],
            ),
        ],
    );
    let unknown = CiWiring {
        skips: &[JobSkip::unneeded("web", Output::Code)],
        ..WIRING
    };
    assert!(
        strings(&unknown.problems(&document(WORKFLOW))).contains(&"ci: has no web job".to_owned())
    );
}

/// A workflow that skips nothing on a decision needs no changes job.
#[test]
fn a_workflow_without_a_decision_needs_no_changes_job() {
    let wiring = CiWiring {
        annotate_only: &[],
        skips: &[JobSkip::non_pr("lint")],
        ..WIRING
    };
    let text = "jobs:
  lint:
    if: github.event_name == 'pull_request'
    steps: []
  ci-result:
    if: always()
    needs: lint
    steps:
      - uses: leinardi/gh-composite-actions/ci-result@v1
        with:
          needs: ${{ toJSON(needs) }}
          jobs: lint
          skips: lint:non-pr
";
    assert_eq!(
        strings(&wiring.problems(&document(text))),
        Vec::<String>::new()
    );
}

#[test]
fn cargo_deny_is_split_between_the_two_jobs() {
    let no_offline = "ci: rust does not run make rust-deny-offline unconditionally";
    let no_fetch = "ci: rust does not run cargo fetch --locked unconditionally before make \
                    rust-deny-offline, which fetches nothing";
    let no_audit = "ci: audit does not run make rust-deny unconditionally";
    let rust_reads = "ci: rust reads the advisories, which only audit may";
    refused(
        WORKFLOW,
        |workflow| AUDIT.problems(workflow),
        &[
            (
                "make rust-deny-offline",
                "make rust-deny",
                &[no_offline, rust_reads],
            ),
            ("          make rust-deny-offline\n", "", &[no_offline]),
            (
                "      - run: |\n",
                "      - if: github.event_name == 'push'\n        run: |\n",
                &[no_offline],
            ),
            ("      - run: cargo fetch --locked\n", "", &[no_fetch]),
            (
                "      - run: cargo fetch --locked\n      - run: |\n          set -euo pipefail\n          make rust-deny-offline\n",
                "      - run: make rust-deny-offline\n      - run: cargo fetch --locked\n",
                &[no_fetch],
            ),
            (
                "      - run: make rust-deny\n",
                "      - run: make rust-deny-offline\n",
                &[no_audit],
            ),
            (
                "      - run: make rust-deny\n",
                "      - run: make rust-deny\n        continue-on-error: true\n",
                &[no_audit],
            ),
            (
                "      - run: make rust-deny\n",
                "      - run: |\n          if false; then\n            make rust-deny\n          fi\n",
                &[no_audit],
            ),
            (
                "      - run: make rust-deny\n",
                "      - run: make rust-deny || true\n",
                &[no_audit],
            ),
            (
                "          make rust-deny-offline\n",
                "          make rust-deny-offline\n          true\n",
                &[no_offline],
            ),
        ],
    );
}

/// Every form a command that reads the advisories takes in another job.
#[test]
fn the_advisories_are_read_by_the_audit_job_alone() {
    let hooks_read = "ci: pre-commit-all reads the advisories, which only audit may";
    let hook = "      - run: pre-commit run\n";
    refused(
        WORKFLOW,
        |workflow| AUDIT.problems(workflow),
        &[
            (hook, "      - run: make audit-deps\n", &[hooks_read]),
            (hook, "      - run: make -s rust-deny\n", &[hooks_read]),
            (hook, "      - run: cargo deny check\n", &[hooks_read]),
            (
                hook,
                "      - run: cargo +1.98.1 --locked deny check\n",
                &[hooks_read],
            ),
            (
                hook,
                "      - run: cd web && FOO=1 make rust-deny\n",
                &[hooks_read],
            ),
            (
                hook,
                "      - run: if ! timeout 60 make rust-deny; then exit 1; fi\n",
                &[hooks_read],
            ),
            (hook, "      - run: (make rust-deny)\n", &[hooks_read]),
            (
                hook,
                "      - run: cargo --color never deny check bans advisories\n",
                &[hooks_read],
            ),
            (hook, "      - run: cargo-deny check\n", &[hooks_read]),
            (hook, "      - run: cargo audit\n", &[hooks_read]),
            (hook, "      - run: cargo-deny --version\n", &[]),
            (hook, "      - run: cargo install cargo-deny\n", &[]),
            (
                hook,
                "      - run: |\n          # make rust-deny runs in audit\n          echo \"see make rust-deny\"\n",
                &[],
            ),
            (
                hook,
                "      - run: bash -c 'make rust-deny'\n",
                &[hooks_read],
            ),
            (hook, "      - run: cargo deny check bans sources\n", &[]),
            (
                hook,
                "      - uses: embarkstudios/cargo-deny-action@v2\n",
                &[hooks_read],
            ),
            (
                hook,
                "      - uses: EmbarkStudios/cargo-deny-action@v2\n",
                &[hooks_read],
            ),
        ],
    );
}

/// An extra condition that allows either of two things must not override the decision.
#[test]
fn an_alternative_in_a_condition_is_grouped() {
    let either = "needs.credentials.outputs.pull == 'true' || github.actor == 'x'";
    let skip = JobSkip::unneeded("image", Output::Heavy).and(either);
    let decided = "!cancelled() && needs.changes.outputs.heavy != 'false'";
    assert_eq!(
        skip.condition("changes"),
        format!("{decided} && ({either})")
    );
    let guard = "env.FROM_FORK != 'true' || env.TRUSTED == 'true'";
    let gated = GatedSteps {
        guard: Some(guard),
        ..GATED
    };
    let grouped = SUITE
        .replace("env.FROM_FORK != 'true' && ", &format!("({guard}) && "))
        .replace("if: env.FROM_FORK != 'true'\n", &format!("if: {guard}\n"));
    assert_eq!(
        strings(&gated.problems(&document(&grouped))),
        Vec::<String>::new()
    );
    let report = "if: steps.changes.outputs.code == 'false'";
    let guarded = format!("if: ({guard}) && steps.changes.outputs.code == 'false'");
    assert_eq!(
        strings(&gated.problems(&document(&altered(&grouped, report, &guarded)))),
        Vec::<String>::new()
    );
    let loose = grouped.replace(&format!("({guard})"), guard);
    assert!(!gated.problems(&document(&loose)).is_empty());
}

/// What a shell can wrap around a command that reads the advisories, and what only looks like one.
#[test]
fn a_command_is_found_wherever_the_shell_runs_it() {
    let found = |script: &str| {
        let script = script.replace('\n', "\n          ");
        let hook = format!("      - run: |\n          {script}\n");
        let workflow = altered(WORKFLOW, "      - run: pre-commit run\n", &hook);
        !AUDIT.problems(&document(&workflow)).is_empty()
    };
    for script in [
        "echo start && make rust-deny",
        "echo \"::group::audit\"; make rust-deny",
        "echo y | cargo deny check",
        "echo \"$(make rust-deny)\"",
        "printf '%s' \"$(make rust-deny)\"",
        "out=$(make rust-deny 2>&1)",
        "out=\"$(cargo deny check)\"",
        "out=`cargo deny check`",
        "make \\\n  rust-deny",
        "cargo deny check bans 2>&1 | tee log && cargo deny check",
        "cargo deny check bans advisories 2>/dev/null",
    ] {
        assert!(found(script), "missed {script:?}");
    }
    for script in [
        "echo \"run make rust-deny; or (make audit-deps)\"",
        "echo 'make rust-deny && cargo audit'",
        "printf '%s\\n' 'make rust-deny'",
        "printf \"%s: make rust-deny\" hint",
        "echo see make rust-deny",
        "cargo binstall --no-confirm cargo-deny",
        "command -v cargo-deny",
        "cargo deny -V",
        "cargo deny check licenses bans sources 2>&1",
        "cargo deny check bans sources # no advisories",
    ] {
        assert!(!found(script), "refused {script:?}");
    }
}

/// The audit's command is its step's whole script, but for comments and the shell's options.
#[test]
fn the_audit_runs_whatever_stands_before_it() {
    let audit = |script: &str| {
        let step = format!("      - run: |\n          {script}\n          make rust-deny\n");
        let workflow = altered(WORKFLOW, "      - run: make rust-deny\n", &step);
        strings(&AUDIT.problems(&document(&workflow)))
    };
    for script in [
        "# The advisories.",
        "set -e",
        "set -euo pipefail",
        "set -eux -o pipefail",
        "set -o pipefail",
    ] {
        assert_eq!(audit(script), Vec::<String>::new(), "{script}");
    }
    let last = altered(
        WORKFLOW,
        "      - run: make rust-deny\n",
        "      - run: |\n          make rust-deny\n          set -u\n",
    );
    assert_eq!(
        strings(&AUDIT.problems(&document(&last))),
        ["ci: audit does not run make rust-deny unconditionally"]
    );
    for script in ["set -e; exit 0", "set -n", "set -e && exit 0", "true"] {
        assert_eq!(
            audit(script),
            ["ci: audit does not run make rust-deny unconditionally"],
            "{script}"
        );
    }
}

const GATED: GatedSteps<'static> = GatedSteps {
    file: "ci",
    job: "integration",
    guard: Some("env.FROM_FORK != 'true'"),
};

const SUITE: &str = "jobs:
  integration:
    steps:
      - name: Checkout
        if: env.FROM_FORK != 'true'
        uses: actions/checkout@v7
        with:
          fetch-depth: 2
          persist-credentials: false
      - name: Decide
        id: changes
        if: env.FROM_FORK != 'true'
        uses: leinardi/gh-composite-actions/ci-changes@v1
      - name: Test
        if: env.FROM_FORK != 'true' && steps.changes.outputs.code != 'false'
        run: make test
      - name: Report
        if: steps.changes.outputs.code == 'false'
        run: |
          echo \"::notice::Not run: documentation alone.\"
";

#[test]
fn a_gated_job_skips_its_steps_only_on_the_decision() {
    let test_if = "ci: integration: \"Test\" does not run if: env.FROM_FORK != 'true' && \
                   steps.changes.outputs.code != 'false'";
    let nothing = "ci: integration has no step under the decision; the check would pass on nothing";
    let always = "ci: integration has if: the required job must always run and report its own \
                  result";
    let silent = "ci: integration has no step that says it skipped the others, with if: \
                  steps.changes.outputs.code == 'false'";
    let decide = "ci: integration: \"Decide\" does not run if: env.FROM_FORK != 'true', or its \
                  failure counts as success";
    refused(
        SUITE,
        |workflow| GATED.problems(workflow),
        &[
            (
                "  integration:\n",
                "  integration:\n    if: github.actor != 'x'\n",
                &[always],
            ),
            (
                "!= 'true' && steps.changes.outputs.code != 'false'",
                "!= 'true' && steps.changes.outputs.code == 'true'",
                &[test_if, nothing],
            ),
            (
                "        if: env.FROM_FORK != 'true' && steps.changes.outputs.code != 'false'\n",
                "        if: always()\n",
                &[test_if, nothing],
            ),
            (
                "        run: make test\n",
                "        run: make test\n        continue-on-error: true\n",
                &[
                    "ci: integration: \"Test\" has continue-on-error: its failure would count as \
                   success",
                ],
            ),
            (
                "        id: changes\n        if: env.FROM_FORK != 'true'\n",
                "        id: changes\n",
                &[decide],
            ),
            (
                "documentation alone.\"\n",
                "documentation alone.\"\n          make test\n",
                &[
                    "ci: integration: \"Report\" does not run if: env.FROM_FORK != 'true' && \
                   steps.changes.outputs.code != 'false'",
                    silent,
                ],
            ),
            (
                "        run: make test\n",
                "        run: echo \"Tests moved to another job\"\n",
                &[nothing],
            ),
            (
                "if: steps.changes.outputs.code == 'false'",
                "if: steps.changes.outputs.code == 'nope'",
                &[silent],
            ),
            (
                "  integration:\n",
                "  renamed:\n",
                &["ci: has no integration job"],
            ),
        ],
    );
    let report = "if: steps.changes.outputs.code == 'false'";
    let guarded = "if: env.FROM_FORK != 'true' && steps.changes.outputs.code == 'false'";
    assert_eq!(
        strings(&GATED.problems(&document(&altered(SUITE, report, guarded)))),
        Vec::<String>::new()
    );
    let unguarded = GatedSteps {
        guard: None,
        ..GATED
    };
    let text = SUITE
        .replace("env.FROM_FORK != 'true' && ", "")
        .replace("        if: env.FROM_FORK != 'true'\n", "");
    assert_eq!(
        strings(&unguarded.problems(&document(&text))),
        Vec::<String>::new()
    );
}

const CACHES: &str = "jobs:
  hooks:
    steps:
      - uses: Swatinem/rust-cache@v2
        with:
          shared-key: ci
          save-if: false
  rust:
    steps:
      - uses: Swatinem/rust-cache@v2
        with:
          shared-key: ci
          save-if: ${{ github.ref == 'refs/heads/main' }}
  image:
    steps:
      - uses: Swatinem/rust-cache@v2
        with:
          shared-key: ci-static
";

#[test]
fn each_shared_rust_cache_has_one_writer_and_no_ignored_key() {
    refused(
        CACHES,
        |workflow| cache_problems(&[("ci", workflow)]),
        &[
            (
                "shared-key: ci-static\n",
                "shared-key: ci\n          key: static\n",
                &[
                    "ci: image gives rust-cache key static beside shared-key ci, which ignores \
                     it; make it one shared-key",
                    "the Rust cache ci has more than one writer: image (ci), rust (ci)",
                ],
            ),
            (
                "          save-if: false\n",
                "",
                &["the Rust cache ci has more than one writer: hooks (ci), rust (ci)"],
            ),
            (
                "save-if: ${{ github.ref == 'refs/heads/main' }}",
                "save-if: \"False\"",
                &["no step saves the Rust cache ci, so nothing restores it"],
            ),
            (
                "  image:\n",
                "  image:\n    strategy:\n      matrix:\n        arch: [amd64, arm64]\n",
                &[
                    "ci: every leg of image's matrix saves the Rust cache ci-static; name the leg \
                     in shared-key, or compare it with one value in save-if",
                ],
            ),
        ],
    );
    // A matrix whose legs save their own key.
    let legs = altered(
        &altered(
            CACHES,
            "  image:\n",
            "  image:\n    strategy:\n      matrix:\n        arch: [amd64, arm64]\n",
        ),
        "shared-key: ci-static",
        "shared-key: ci-static-${{ matrix.arch }}",
    );
    assert_eq!(cache_problems(&[("ci", &document(&legs))]), []);
    // One of them saves the shared key, or a condition that does not tell them apart.
    for (save, found) in [
        ("matrix.arch == 'amd64'", 0),
        ("strategy.job-index == 0", 0),
        ("matrix.primary == true", 0),
        ("matrix.arch != ''", 1),
        ("matrix.arch == matrix.arch", 1),
        ("!(matrix.arch == 'amd64')", 1),
        ("! (matrix.arch == 'amd64')", 1),
        ("matrix.arch == 'amd64' || matrix.arch == 'arm64'", 1),
    ] {
        let legs = altered(
            &altered(
                CACHES,
                "  image:\n",
                "  image:\n    strategy:\n      matrix:\n        arch: [amd64, arm64]\n",
            ),
            "shared-key: ci-static\n",
            &format!("shared-key: ci-static\n          save-if: ${{{{ {save} }}}}\n"),
        );
        let problems = cache_problems(&[("ci", &document(&legs))]);
        assert_eq!(problems.len(), found, "{save}: {problems:?}");
    }
    // The same key saved by another workflow.
    let document = document(CACHES);
    assert_eq!(
        strings(&cache_problems(&[("one", &document), ("two", &document)])),
        [
            "the Rust cache ci has more than one writer: rust (one), rust (two)",
            "the Rust cache ci-static has more than one writer: image (one), image (two)",
        ]
    );
    assert_eq!(
        strings(&cache_problems(&[])),
        ["no workflow uses rust-cache; the check would pass on nothing"]
    );
}

const PYTHON: &str = "jobs:
  hooks:
    steps:
      - uses: actions/setup-python@v7
        id: python
        with:
          python-version: \"3.15.3\"
      - uses: actions/cache/restore@v6
        with:
          key: pre-commit|${{ runner.os }}|${{ steps.python.outputs.python-version }}|x
  yamllint:
    steps:
      - uses: leinardi/gha-pre-commit-reviewdog-actions/yamllint@v2
        with:
          to-ref: head
          python-version: \"3.15.3\"
  warm-up:
    uses: leinardi/gh-reusable-workflows/.github/workflows/pre-commit-warmup.yaml@v1
    with:
      python_version: \"3.15.3\"
";

#[test]
fn ci_and_the_warm_up_name_one_exact_python() {
    let keyless = "ci: hooks restores the pre-commit cache by a key without the Python version it \
                   set up before, so it never finds the warm-up's entry";
    let setup = "      - uses: actions/setup-python@v7
        id: python
        with:
          python-version: \"3.15.3\"
";
    let restore = "      - uses: actions/cache/restore@v6
        with:
          key: pre-commit|${{ runner.os }}|${{ steps.python.outputs.python-version }}|x
";
    let in_order = format!("{setup}{restore}");
    let restored_first = format!("{restore}{setup}");
    let second_without = format!(
        "{in_order}      - uses: actions/cache@v6\n        with:\n          key: pre-commit|x\n"
    );
    let unspaced = altered(
        PYTHON,
        "${{ steps.python.outputs.python-version }}",
        "${{steps.python.outputs.python-version}}",
    );
    assert_eq!(
        strings(&python_problems(&[("ci", &document(&unspaced))])),
        Vec::<String>::new()
    );
    refused(
        PYTHON,
        |workflow| python_problems(&[("ci", workflow)]),
        &[
            (
                "python-version: \"3.15.3\"",
                "python-version: \"3.x\"",
                &["ci: hooks asks for Python 3.x, not an exact X.Y.Z release"],
            ),
            (
                "python_version: \"3.15.3\"",
                "python_version: \"3.15.4\"",
                &["Python is not one value: 3.15.3 in ci; 3.15.4 in ci"],
            ),
            (
                "          to-ref: head\n          python-version: \"3.15.3\"\n",
                "          to-ref: head\n",
                &["ci: yamllint names no Python release"],
            ),
            (
                "leinardi/gha-pre-commit-reviewdog-actions/yamllint@v2\n        with:\n          to-ref: head\n          python-version: \"3.15.3\"",
                "Leinardi/gha-pre-commit-reviewdog-actions/yamllint@v2\n        with:\n          python-version: \"3.x\"",
                &["ci: yamllint asks for Python 3.x, not an exact X.Y.Z release"],
            ),
            (
                "    with:\n      python_version: \"3.15.3\"\n",
                "",
                &["ci: warm-up names no Python release"],
            ),
            (
                "|${{ steps.python.outputs.python-version }}",
                "",
                &[keyless],
            ),
            ("        id: python\n", "", &[keyless]),
            (&in_order, &restored_first, &[keyless]),
            (&in_order, &second_without, &[keyless]),
            (
                "actions/setup-python@v7",
                "actions/other@v7",
                &[
                    keyless,
                    "no job sets up Python; the Python check would pass on nothing",
                ],
            ),
            (
                "pre-commit-warmup.yaml@v1",
                "other.yaml@v1",
                &["no job warms up the pre-commit cache; the Python check would pass on nothing"],
            ),
        ],
    );
}
