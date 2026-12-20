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

//! The tests Meson runs: an application built by Meson has its `cargo test` in a `cargo-test` test of
//! its `meson.build`, which a Flatpak build runs inside the SDK, so a hook's `cargo test --workspace`
//! is split in CI between that test and the jobs that run the other packages. [`CargoTestSplit`]
//! checks that together they test exactly the workspace members, so a new one cannot fall out of CI.
//!
//! Extracted from `gx52/meta/tests/ci_gates.rs` at c7b82adf0584 (`cargo_test_split_problems`, the
//! reading of `meson.build`) and `cautes/meta/tests/ci_gates.rs` at af4d8863b5cf (the split between
//! several jobs).

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::ci::certain_commands;
use crate::yaml::{Value, jobs, scalar_text};
use crate::{Problem, regex};

/// The action that builds a Flatpak and, with `run-tests: true`, runs its modules' tests.
const FLATPAK_BUILDER: &str = "flatpak/flatpak-github-actions/flatpak-builder";

/// The `test('cargo-test', ...)` call of a `meson.build`, up to its closing parenthesis.
static CARGO_TEST: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?ms)^[ \t]*test\(\s*'cargo-test',(.*?)\n[ \t]*\)"));
/// A comment of a `meson.build`, on a line of its own.
static COMMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^[ \t]*#.*$"));
/// The `args:` list of a Meson call.
static ARGUMENTS: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)\bargs:\s*\[(.*?)\]"));
/// A string of a Meson list.
static MESON_STRING: LazyLock<Regex> = LazyLock::new(|| regex(r"'([^']*)'"));
/// A variable set for one command, before it.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"^[A-Za-z_]\w*="));

/// Where a workspace's packages are tested in CI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CargoTestSplit<'split> {
    /// The CI workflow, for the problems.
    pub file: &'split str,
    /// The job whose Flatpak build runs Meson's tests, and the `meson.build` that holds the
    /// `cargo-test`; `None` where CI builds without it.
    pub meson: Option<(&'split str, &'split str)>,
    /// The jobs that run `cargo test -p <package>` themselves.
    pub jobs: &'split [&'split str],
}

impl CargoTestSplit<'_> {
    /// Every package of `members` ([`crate::workspace::packages`]) no job tests, every package
    /// tested that is no member, and every job that tests nothing. `meson_build` is the text of the
    /// file [`Self::meson`] names, ignored without one.
    ///
    /// A `cargo test` line counts only with package and lock options, and variables set before it:
    /// one that selects tests or targets, or reads another workspace's manifest, tests no package
    /// whole. Its step must run it unconditionally, as
    /// [`command_problems`](crate::ci::command_problems) reads it. Whether the job itself may be
    /// skipped is [`CiWiring`](crate::ci::CiWiring)'s to check.
    #[must_use]
    pub fn problems(
        &self,
        workflow: &Value,
        meson_build: &str,
        members: &BTreeSet<String>,
    ) -> Vec<Problem> {
        if members.is_empty() {
            return vec![Problem::new(
                "no workspace member to look for; the check would pass on nothing",
            )];
        }
        let mut tested = BTreeSet::new();
        let mut problems = Vec::new();
        if let Some((job, build)) = self.meson {
            if runs_flatpak_tests(workflow, job) {
                let packages = meson_packages(meson_build);
                if packages.is_empty() {
                    problems.push(Problem::at(
                        build,
                        "has no cargo-test naming its packages with -p",
                    ));
                }
                tested.extend(packages);
            } else {
                problems.push(Problem::at(
                    self.file,
                    format!("{job} has no {FLATPAK_BUILDER} step with run-tests: true"),
                ));
            }
        }
        for job in self.jobs {
            let packages = job_packages(workflow, job);
            if packages.is_empty() {
                problems.push(Problem::at(
                    self.file,
                    format!("{job} runs no cargo test -p <package>"),
                ));
            }
            tested.extend(packages);
        }
        problems.extend(members.difference(&tested).map(|missing| {
            Problem::at(
                self.file,
                format!("no job runs the tests of the workspace member {missing}"),
            )
        }));
        problems.extend(tested.difference(members).map(|unknown| {
            Problem::at(
                self.file,
                format!("a job tests {unknown}, which is no workspace member"),
            )
        }));
        problems
    }
}

/// The packages the `cargo-test` of a `meson.build` tests whole, named with `-p`: none when its
/// arguments narrow the run, as a job's `cargo test` line. A comment does not count, nor does an
/// argument held in a variable, which Meson files use for the lock and target options.
#[must_use]
pub fn meson_packages(meson_build: &str) -> BTreeSet<String> {
    let code = COMMENT.replace_all(meson_build, "");
    CARGO_TEST
        .captures(&code)
        .and_then(|call| {
            let arguments = ARGUMENTS.captures(call.get(1)?.as_str())?;
            let words: Vec<&str> = MESON_STRING
                .captures_iter(arguments.get(1)?.as_str())
                .filter_map(|word| word.get(1))
                .map(|word| word.as_str())
                .collect();
            tested_packages(&format!("cargo {}", words.join(" ")))
        })
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// Whether `job` always builds a Flatpak with its tests on.
fn runs_flatpak_tests(workflow: &Value, job: &str) -> bool {
    jobs(workflow).get(job).is_some_and(|job| {
        job.steps.iter().filter(|step| counts(step)).any(|step| {
            let action = step.get("uses").and_then(Value::as_str).unwrap_or_default();
            action.split('@').next() == Some(FLATPAK_BUILDER)
                && step
                    .get("with")
                    .and_then(|with| with.get("run-tests"))
                    .map(scalar_text)
                    .as_deref()
                    == Some("true")
        })
    })
}

/// Whether a step runs whenever its job does, and fails it.
fn counts(step: &Value) -> bool {
    step.get("if").is_none() && step.get("continue-on-error").is_none()
}

/// The packages the `cargo test` lines of `job`'s steps test whole.
fn job_packages(workflow: &Value, job: &str) -> BTreeSet<String> {
    jobs(workflow).get(job).map_or_else(BTreeSet::new, |job| {
        job.steps
            .iter()
            .flat_map(certain_commands)
            .filter_map(|line| tested_packages(&line))
            .flatten()
            .collect()
    })
}

/// The packages one line of shell tests whole; `None` when it is no `cargo test`, or one that
/// narrows or redirects what it tests.
fn tested_packages(line: &str) -> Option<Vec<String>> {
    let mut words = line
        .split_whitespace()
        .skip_while(|word| ASSIGNMENT.is_match(word));
    if (words.next(), words.next()) != (Some("cargo"), Some("test")) {
        return None;
    }
    let mut packages = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "-p" | "--package" => packages.push(words.next()?.to_owned()),
            "--locked" | "--offline" | "--frozen" | "--all-features" | "--release" => {}
            _ => packages.push(word.strip_prefix("--package=")?.to_owned()),
        }
    }
    Some(packages)
}

#[cfg(test)]
mod tests;
