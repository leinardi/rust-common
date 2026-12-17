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

//! The CI gates hold together: `ci-result`, the one required check, needs every gating job and
//! accepts only the skips the workflow asks for, every hook `pre-commit-all` skips exists and is run
//! by a job `ci-result` needs, the advisories are read by the audit job alone, the caches have one
//! writer each, and the rules that skip the audit know every file. The checks are
//! `repo_meta::ci`'s, which holds their negative controls; those here show that this repository's
//! own files reach them.
//!
//! Extracted from swarm-device-access/meta/tests/ci_gates.rs at 8b4ab3a3e417.

use repo_meta::ci::{
    AuditSplit, ChangeRules, CiGates, CiWiring, JobSkip, Output, cache_problems, python_problems,
};
use repo_meta::{Problem, report, strings, yaml};

const WORKFLOW: &str = ".github/workflows/ci.yaml";
const WARM_UP: &str = ".github/workflows/pre-commit-warmup.yaml";
const RULES: &str = ".github/ci-changes.rules";
const HOOKS: &str = ".pre-commit-config.yaml";

/// The reviewdog jobs: annotation only, not needed by ci-result.
const ANNOTATE_ONLY: &[&str] = &[
    "actionlint",
    "pre-commit-hooks",
    "markdownlint",
    "shellcheck",
    "yamllint",
];

const GATES: CiGates<'static> = CiGates {
    result_job: "ci-result",
    pre_commit_job: "pre-commit-all",
    annotate_only: ANNOTATE_ONLY,
    skipped_hook_runners: &[("cargo-test", "rust"), ("cargo-deny", "rust")],
};

const WIRING: CiWiring<'static> = CiWiring {
    file: WORKFLOW,
    result_job: "ci-result",
    changes_job: "changes",
    annotate_only: ANNOTATE_ONLY,
    skips: &[
        JobSkip::unneeded("audit", Output::Deps),
        JobSkip::non_pr("conventional-commits"),
    ],
};

const AUDIT: AuditSplit<'static> = AuditSplit {
    file: WORKFLOW,
    offline_job: "rust",
    audit_job: "audit",
    audit_command: "make rust-deny",
};

fn parse(file: &str, content: &str) -> yaml::Value {
    yaml::parse(file, content).unwrap_or_else(|problem| panic!("{problem}"))
}

fn hooks(content: &str) -> Vec<(String, yaml::Value)> {
    yaml::pre_commit_hooks(HOOKS, &parse(HOOKS, content))
        .unwrap_or_else(|problem| panic!("{problem}"))
}

/// The problems of a CI workflow, with this repository's other files.
fn gate_problems(workflow: &str) -> Vec<Problem> {
    let repo = meta::repo();
    let workflow = parse(WORKFLOW, workflow);
    let warm_up = parse(WARM_UP, &repo.read(WARM_UP));
    let mut problems = WIRING.problems(&workflow);
    problems.extend(GATES.skip_problems(&yaml::jobs(&workflow), &hooks(&repo.read(HOOKS))));
    problems.extend(AUDIT.problems(&workflow));
    problems.extend(cache_problems(&[(WORKFLOW, &workflow)]));
    problems.extend(python_problems(&[
        (WORKFLOW, &workflow),
        (WARM_UP, &warm_up),
    ]));
    problems
}

#[test]
fn the_workflow_skips_only_on_the_decision() {
    let problems = gate_problems(&meta::repo().read(WORKFLOW));
    assert!(problems.is_empty(), "{}", report(&problems));
}

#[test]
fn every_tracked_file_has_a_rule() {
    let repo = meta::repo();
    let rules =
        ChangeRules::parse(RULES, &repo.read(RULES)).unwrap_or_else(|problem| panic!("{problem}"));
    let tracked = repo.tracked(&[]);
    // The listing reaches the root, the hidden directories and the crates.
    for path in ["Cargo.lock", WORKFLOW, "crates/repo-meta/src/ci.rs"] {
        assert!(tracked.iter().any(|file| file == path), "no {path} listed");
    }
    let problems = rules.problems(&tracked, &[WORKFLOW]);
    assert!(problems.is_empty(), "{}", report(&problems));
    assert_eq!(rules.outputs("README.md"), Some(&[][..]));
}

/// Negative control: one alteration of the real workflow per check, each found for its own reason.
#[test]
fn the_checks_read_the_real_workflow() {
    let workflow = meta::repo().read(WORKFLOW);
    for (from, to, want) in [
        (
            "      - feature-matrix\n",
            "",
            "ci-result does not need the feature-matrix job",
        ),
        (
            "audit:deps",
            "audit,rust:deps",
            "ci-result accepts the skips audit:deps conventional-commits:non-pr rust:deps",
        ),
        (
            "SKIP: cargo-test,cargo-deny",
            "SKIP: cargo-test,cargo-deny,cargo-nothing",
            "pre-commit-all skips cargo-nothing, which is no hook",
        ),
        (
            "make rust-deny-offline",
            "make rust-deny",
            "rust reads the advisories, which only audit may",
        ),
        (
            "shared-key: ci-feature-matrix",
            "shared-key: ci",
            "the Rust cache ci has more than one writer",
        ),
        (
            "python-version: \"",
            "python-version: \"9",
            "Python is not one value",
        ),
    ] {
        assert!(
            workflow.contains(from),
            "the workflow no longer holds {from:?}"
        );
        let problems = strings(&gate_problems(&workflow.replacen(from, to, 1)));
        assert!(
            problems.iter().any(|problem| problem.contains(want)),
            "{from:?} -> {to:?}: {problems:#?}"
        );
    }
}
