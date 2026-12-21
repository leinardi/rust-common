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

//! How a CI workflow skips what a change cannot affect, through gh-composite-actions'
//! `ci-changes` (the decision) and `ci-result` (the one required check). GitHub counts a skipped
//! required check as passing, so each way a job could be skipped, or fail unseen, without the
//! verdict noticing is a problem here.
//!
//! - [`CiWiring`]: the jobs of a workflow that gates whole jobs.
//! - [`GatedSteps`]: one required job that always reports and gates its later steps.
//! - [`AuditSplit`]: cargo-deny offline in the per-change job, the advisories in the audit job;
//!   [`fetch_problems`]: that job fetches every workspace first, where a repository has several.
//! - [`command_problems`]: a job runs the command it stands in for.
//! - [`cache_problems`] and [`python_problems`]: the caches those jobs share.
//!
//! No check reads an action's version: the pins are Dependabot's to move.
//!
//! Extracted from awtrix-controller/meta/tests/ci_gates.rs at 49bd38e00650 and
//! swarm-device-access/meta/tests/ci_gates.rs at c2741ca63b7d (the wiring checks).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::mem;
use std::sync::LazyLock;

use regex::Regex;

use super::CiGates;
use super::rules::Output;
use crate::toolchain::{PinValue, one_value};
use crate::yaml::{Value, jobs, one_spaced, scalar_text};
use crate::{Problem, regex};

/// The action that decides what a change can affect.
const CI_CHANGES: &str = "leinardi/gh-composite-actions/ci-changes";
/// The action that judges the needed jobs.
const CI_RESULT: &str = "leinardi/gh-composite-actions/ci-result";
const CHECKOUT: &str = "actions/checkout";
const RUST_CACHE: &str = "Swatinem/rust-cache";
const SETUP_PYTHON: &str = "actions/setup-python";
/// The actions that restore a cache by a key.
const CACHES: &[&str] = &["actions/cache", "actions/cache/restore"];
/// The repository of the actions that run one pre-commit hook on a pull request's files. Each sets up
/// Python itself, a floating release when it is given none, and restores the warm-up's cache.
const HOOK_ACTIONS: &str = "leinardi/gha-pre-commit-reviewdog-actions/";
const WARM_UP: &str = "leinardi/gh-reusable-workflows/.github/workflows/pre-commit-warmup.yaml";

/// Why a job may be skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipWhen {
    /// The changes job decided that nothing changed needs this output.
    Unneeded(Output),
    /// The run is not for a pull request.
    NonPr,
}

impl fmt::Display for SkipWhen {
    /// The condition of a `ci-result` rule.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unneeded(output) => output.fmt(formatter),
            Self::NonPr => formatter.write_str("non-pr"),
        }
    }
}

/// A job that may be skipped, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobSkip<'wiring> {
    /// The job.
    pub job: &'wiring str,
    /// Why it may be skipped.
    pub when: SkipWhen,
    /// What else its `if:` asks for, such as a credential another job looked for. A job skipped
    /// for it fails the verdict.
    pub and: Option<&'wiring str>,
}

impl<'wiring> JobSkip<'wiring> {
    /// `job` is skipped on a pull request that changes nothing `output` stands for.
    #[must_use]
    pub const fn unneeded(job: &'wiring str, output: Output) -> Self {
        Self {
            job,
            when: SkipWhen::Unneeded(output),
            and: None,
        }
    }

    /// `job` runs only on a pull request.
    #[must_use]
    pub const fn non_pr(job: &'wiring str) -> Self {
        Self {
            job,
            when: SkipWhen::NonPr,
            and: None,
        }
    }

    /// The same skip, with `condition` added to the job's `if:`.
    #[must_use]
    pub const fn and(self, condition: &'wiring str) -> Self {
        Self {
            and: Some(condition),
            ..self
        }
    }

    /// The `if:` the job must have. `!cancelled()` keeps it running when the changes job failed,
    /// and only an explicit `false` skips it.
    fn condition(&self, changes_job: &str) -> String {
        let mut condition = match self.when {
            SkipWhen::Unneeded(output) => {
                format!("!cancelled() && needs.{changes_job}.outputs.{output} != 'false'")
            }
            SkipWhen::NonPr => "github.event_name == 'pull_request'".to_owned(),
        };
        if let Some(and) = self.and {
            condition.push_str(" && ");
            condition.push_str(&grouped(and));
        }
        condition
    }
}

/// A workflow whose jobs are skipped on the changes job's decision and judged by one required job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CiWiring<'wiring> {
    /// The workflow file, for the problems.
    pub file: &'wiring str,
    /// The required job, such as `ci-result`.
    pub result_job: &'wiring str,
    /// The job that decides the skips, such as `changes`.
    pub changes_job: &'wiring str,
    /// The jobs that only annotate a pull request; the result job does not need them.
    pub annotate_only: &'wiring [&'wiring str],
    /// Every job that may be skipped.
    pub skips: &'wiring [JobSkip<'wiring>],
}

impl CiWiring<'_> {
    /// Everything wrong with the wiring of `workflow`: a gate the result job does not need, a
    /// result job that can be skipped, that expects other jobs than it needs or that accepts other
    /// skips than [`Self::skips`], a changes job that cannot decide, a skippable job with another
    /// condition, a condition on any other job, and a job whose failure counts as success.
    #[must_use]
    pub fn problems(&self, workflow: &Value) -> Vec<Problem> {
        let gates = CiGates {
            result_job: self.result_job,
            pre_commit_job: "",
            annotate_only: self.annotate_only,
            skipped_hook_runners: &[],
        };
        let mut problems: Vec<Problem> = gates
            .result_problems(&jobs(workflow))
            .into_iter()
            .map(|problem| Problem::at(self.file, problem.message))
            .collect();
        problems.extend(self.result_job_problems(workflow));
        problems.extend(self.changes_job_problems(workflow));
        for skip in self.skips {
            problems.extend(self.skip_problems(workflow, skip));
        }
        let decides = |name: &str| name == self.changes_job && !self.outputs().is_empty();
        for name in jobs(workflow).keys() {
            let Some(job) = job(workflow, name) else {
                continue;
            };
            if job.get("continue-on-error").is_some() {
                problems.push(self.problem(format!(
                    "{name} has continue-on-error: its failure would count as success"
                )));
            }
            if job.get("if").is_some()
                && name != self.result_job
                && !decides(name)
                && !self.annotate_only.contains(&name.as_str())
                && !self.skips.iter().any(|skip| skip.job == name)
            {
                problems.push(self.problem(format!(
                    "{name} has an if, but is not one of the jobs that may be skipped"
                )));
            }
        }
        problems
    }

    fn problem(&self, message: impl Into<String>) -> Problem {
        Problem::at(self.file, message)
    }

    fn result_job_problems(&self, workflow: &Value) -> Vec<Problem> {
        let name = self.result_job;
        // CiGates reports a missing one.
        let Some(result) = job(workflow, name) else {
            return Vec::new();
        };
        let mut problems = Vec::new();
        if condition(result).as_deref() != Some("always()") {
            problems.push(self.problem(format!(
                "{name} does not run if: always(), so a failed job skips it and it counts as passing"
            )));
        }
        let verdicts: Vec<&Value> = steps(result)
            .iter()
            .filter(|step| uses(step, CI_RESULT))
            .collect();
        let [verdict] = verdicts[..] else {
            problems.push(self.problem(format!(
                "{name} has {} steps that use {CI_RESULT}, not one",
                verdicts.len()
            )));
            return problems;
        };
        problems.extend(unconditional_problem(self.file, name, CI_RESULT, verdict));
        if input(verdict, "needs").as_deref().and_then(delimited) != Some("toJSON(needs)") {
            problems.push(self.problem(format!(
                "{name} does not pass needs as ${{{{ toJSON(needs) }}}}"
            )));
        }
        let needed: BTreeSet<String> = jobs(workflow)
            .get(name)
            .map(|job| job.needs.iter().cloned().collect())
            .unwrap_or_default();
        let expected = words(&input(verdict, "jobs").unwrap_or_default());
        if expected != needed {
            problems.push(self.problem(format!(
                "{name} needs {} but expects {}",
                list(&needed),
                list(&expected)
            )));
        }
        let accepted: BTreeSet<String> = words(&input(verdict, "skips").unwrap_or_default())
            .iter()
            .flat_map(|rule| {
                let (names, when) = rule.split_once(':').unwrap_or((rule, ""));
                names
                    .split(',')
                    .map(|job| format!("{job}:{when}"))
                    .collect::<Vec<_>>()
            })
            .collect();
        let declared: BTreeSet<String> = self
            .skips
            .iter()
            .map(|skip| format!("{}:{}", skip.job, skip.when))
            .collect();
        if accepted != declared {
            problems.push(self.problem(format!(
                "{name} accepts the skips {}, not {}",
                list(&accepted),
                list(&declared)
            )));
        }
        if input(verdict, "changes-job").unwrap_or_else(|| "changes".to_owned()) != self.changes_job
        {
            problems.push(self.problem(format!(
                "{name} does not read the decision of the {} job",
                self.changes_job
            )));
        }
        problems
    }

    /// The outputs the skips read, each once.
    fn outputs(&self) -> Vec<Output> {
        let mut outputs: Vec<Output> = self
            .skips
            .iter()
            .filter_map(|skip| match skip.when {
                SkipWhen::Unneeded(output) => Some(output),
                SkipWhen::NonPr => None,
            })
            .collect();
        outputs.sort_unstable();
        outputs.dedup();
        outputs
    }

    fn changes_job_problems(&self, workflow: &Value) -> Vec<Problem> {
        let name = self.changes_job;
        let outputs = self.outputs();
        if outputs.is_empty() {
            return Vec::new();
        }
        let Some(changes) = job(workflow, name) else {
            return vec![self.problem(format!("has no {name} job"))];
        };
        let mut problems = Vec::new();
        for key in ["if", "needs"] {
            if changes.get(key).is_some() {
                problems.push(self.problem(format!(
                    "{name} has {key}: it must decide on every run, before any other job"
                )));
            }
        }
        problems.extend(decision_problems(self.file, name, steps(changes), None));
        for output in outputs {
            let declared = changes
                .get("outputs")
                .and_then(|declared| declared.get(output.to_string()))
                .map(scalar_text)
                .unwrap_or_default();
            let wanted = format!("steps.changes.outputs.{output}");
            if delimited(&declared) != Some(wanted.as_str()) {
                problems.push(self.problem(format!(
                    "{name} does not declare its {output} output as ${{{{ {wanted} }}}}"
                )));
            }
        }
        problems
    }

    fn skip_problems(&self, workflow: &Value, skip: &JobSkip<'_>) -> Vec<Problem> {
        let name = skip.job;
        let Some(skipped) = job(workflow, name) else {
            return vec![self.problem(format!("has no {name} job"))];
        };
        let mut problems = Vec::new();
        let needs_changes = jobs(workflow)
            .get(name)
            .is_some_and(|job| job.needs.iter().any(|need| need == self.changes_job));
        if matches!(skip.when, SkipWhen::Unneeded(_)) && !needs_changes {
            problems.push(self.problem(format!(
                "{name} does not need {}, so it reads no decision",
                self.changes_job
            )));
        }
        let wanted = skip.condition(self.changes_job);
        if condition(skipped).as_deref() != Some(wanted.as_str()) {
            problems.push(self.problem(format!("{name} does not run if: {wanted}")));
        }
        problems
    }
}

/// A required job that always reports: it decides in a step, and every later step either runs
/// unless `code` is exactly `false`, or only prints a message. The condition is on the steps
/// because GitHub counts a skipped required job as passing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GatedSteps<'wiring> {
    /// The workflow file, for the problems.
    pub file: &'wiring str,
    /// The job.
    pub job: &'wiring str,
    /// A condition every step but the messages has besides, such as `env.FROM_FORK != 'true'`
    /// where a fork's pull request cannot run the job.
    pub guard: Option<&'wiring str>,
}

impl GatedSteps<'_> {
    /// Everything that could skip the job, or a step of it, without an explicit `code=false`; and
    /// a job with no step under the decision, or none that says so when the others are skipped.
    #[must_use]
    pub fn problems(&self, workflow: &Value) -> Vec<Problem> {
        let name = self.job;
        let at = |message: String| Problem::at(self.file, message);
        let Some(gated) = job(workflow, name) else {
            return vec![at(format!("has no {name} job"))];
        };
        let mut problems = Vec::new();
        for key in ["if", "needs", "continue-on-error"] {
            if gated.get(key).is_some() {
                problems.push(at(format!(
                    "{name} has {key}: the required job must always run and report its own result"
                )));
            }
        }
        let all = steps(gated);
        problems.extend(decision_problems(self.file, name, all, self.guard));
        let decided = "steps.changes.outputs.code != 'false'";
        let wanted = self.guard.map_or_else(
            || decided.to_owned(),
            |guard| format!("{} && {decided}", grouped(guard)),
        );
        let decision = all.iter().position(|step| uses(step, CI_CHANGES));
        let later = all
            .get(decision.map_or(0, |index| index + 1)..)
            .unwrap_or(&[]);
        let mut under = 0;
        for step in later {
            if step.get("continue-on-error").is_some() {
                problems.push(at(format!(
                    "{name}: {} has continue-on-error: its failure would count as success",
                    step_name(step)
                )));
            }
            if condition(step).as_deref() == Some(wanted.as_str()) {
                // A message is not the work the job is required for.
                under += usize::from(!only_prints(step));
            } else if !only_prints(step) {
                problems.push(at(format!(
                    "{name}: {} does not run if: {wanted}",
                    step_name(step)
                )));
            }
        }
        if under == 0 {
            problems.push(at(format!(
                "{name} has no step under the decision; the check would pass on nothing"
            )));
        }
        let skipped = "steps.changes.outputs.code == 'false'";
        let guarded = self
            .guard
            .map(|guard| format!("{} && {skipped}", grouped(guard)));
        if !later.iter().any(|step| {
            let condition = condition(step);
            only_prints(step)
                && (condition.as_deref() == Some(skipped)
                    || (guarded.is_some() && condition == guarded))
        }) {
            problems.push(at(format!(
                "{name} has no step that says it skipped the others, with if: {skipped}"
            )));
        }
        problems
    }
}

/// cargo-deny's two halves: the checks no new advisory can change run with every change, offline,
/// and the advisories run in a job of their own, so an advisory published against a crate nobody
/// touched never fails an unrelated change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditSplit<'wiring> {
    /// The workflow file, for the problems.
    pub file: &'wiring str,
    /// The job that runs `make rust-deny-offline`, such as `rust`.
    pub offline_job: &'wiring str,
    /// The job that runs the advisories, such as `audit`.
    pub audit_job: &'wiring str,
    /// What the audit job runs, such as `make rust-deny`.
    pub audit_command: &'wiring str,
}

impl AuditSplit<'_> {
    /// An offline job with no step that runs `make rust-deny-offline` after one that runs
    /// `cargo fetch --locked`, an audit job with none that runs its command (a step under an `if:`
    /// of its own, one allowed to fail or one whose script does more does not count), and any other
    /// job that reads the advisories. The jobs' own conditions are [`CiWiring`]'s to check.
    #[must_use]
    pub fn problems(&self, workflow: &Value) -> Vec<Problem> {
        let at = |message: String| Problem::at(self.file, message);
        let mut problems = Vec::new();
        let place = |name: &str, command: &str| {
            job(workflow, name)
                .and_then(|job| steps(job).iter().position(|step| runs(step, command)))
        };
        let fetch = place(self.offline_job, "cargo fetch --locked");
        let offline = place(self.offline_job, "make rust-deny-offline");
        if offline.is_none() {
            problems.push(at(format!(
                "{} does not run make rust-deny-offline unconditionally",
                self.offline_job
            )));
        } else if fetch.is_none_or(|fetch| offline.is_some_and(|offline| offline < fetch)) {
            problems.push(at(format!(
                "{} does not run cargo fetch --locked unconditionally before make \
                 rust-deny-offline, which fetches nothing",
                self.offline_job
            )));
        }
        if place(self.audit_job, self.audit_command).is_none() {
            problems.push(at(format!(
                "{} does not run {} unconditionally",
                self.audit_job, self.audit_command
            )));
        }
        for name in jobs(workflow).keys().filter(|name| *name != self.audit_job) {
            if job(workflow, name).is_some_and(|job| {
                steps(job)
                    .iter()
                    .any(|step| reads_advisories(step, self.audit_command))
            }) {
                problems.push(at(format!(
                    "{name} reads the advisories, which only {} may",
                    self.audit_job
                )));
            }
        }
        problems
    }
}

/// Every one of `commands` (a job and a command) no step of its job runs unconditionally. It holds a
/// job to the command of the hook it stands in for, beside [`CiGates::skipped_hook_runners`], which
/// only names the job. No command is a problem.
///
/// The command is the whole script of a step with no `if:`, `continue-on-error:` or
/// `working-directory:`, or one line of a longer one, as in a script piped into an SDK shell: then
/// after a `set -e`, outside every block, and with no line before it that could end the script with
/// success or excuse what follows (`exit 0`, `exec`, `set +e`, a function). What a heredoc is piped
/// into, and a `cd`, are out of this check's sight.
#[must_use]
pub fn command_problems(file: &str, workflow: &Value, commands: &[(&str, &str)]) -> Vec<Problem> {
    if commands.is_empty() {
        return vec![Problem::at(
            file,
            "no command to look for; the check would pass on nothing",
        )];
    }
    commands
        .iter()
        .filter(|(name, command)| {
            !job(workflow, name).is_some_and(|job| {
                !runs_elsewhere(workflow, job)
                    && steps(job)
                        .iter()
                        .any(|step| certain_commands(step).iter().any(|line| line == command))
            })
        })
        .map(|(name, command)| {
            Problem::at(
                file,
                format!("{name} does not run {command} unconditionally"),
            )
        })
        .collect()
}

/// Every one of `manifests`, the root manifest of each workspace of the repository, whose locked
/// dependencies the offline job `name` does not fetch, each in a step of its own, before it runs
/// `make rust-deny-offline`: `cargo fetch --locked` for `Cargo.toml`, the same with
/// `--manifest-path <manifest>` for another. [`AuditSplit`] reads the first fetch alone, so a
/// repository with a second workspace needs both checks: without its fetch, the offline check of that
/// workspace passes or fails by what the runner's cache holds. No manifest is a problem.
#[must_use]
pub fn fetch_problems(
    file: &str,
    workflow: &Value,
    name: &str,
    manifests: &[&str],
) -> Vec<Problem> {
    if manifests.is_empty() {
        return vec![Problem::at(
            file,
            "no manifest to fetch; the check would pass on nothing",
        )];
    }
    let place = |command: &str| {
        job(workflow, name)
            .filter(|job| !runs_elsewhere(workflow, job))
            .and_then(|job| steps(job).iter().position(|step| runs(step, command)))
    };
    let Some(offline) = place("make rust-deny-offline") else {
        return vec![Problem::at(
            file,
            format!("{name} does not run make rust-deny-offline unconditionally"),
        )];
    };
    manifests
        .iter()
        .map(|manifest| match *manifest {
            "Cargo.toml" => "cargo fetch --locked".to_owned(),
            other => format!("cargo fetch --locked --manifest-path {other}"),
        })
        .filter(|fetch| place(fetch).is_none_or(|fetched| offline < fetched))
        .map(|fetch| {
            Problem::at(
                file,
                format!(
                    "{name} does not run {fetch} unconditionally before make rust-deny-offline"
                ),
            )
        })
        .collect()
}

/// Whether a step reads the advisories: the audit's own command, a make target that does, the
/// action, cargo-deny itself or cargo-audit. It reads words, not shell, so it finds a command
/// behind `time`, `if !`, a subshell, a substitution or `bash -c`; a script that runs one is out of
/// its sight.
fn reads_advisories(step: &Value, audit_command: &str) -> bool {
    /// A message that substitutes nothing: what it names, it does not run.
    static MESSAGE: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"\b(?:echo|printf)(?: (?:"[^"`$\\]*"|'[^']*'))+"#));
    if uses(step, "EmbarkStudios/cargo-deny-action") {
        return true;
    }
    let script = step
        .get("run")
        .map(scalar_text)
        .unwrap_or_default()
        .replace("\\\n", " ");
    MESSAGE
        .replace_all(&script, "echo")
        .lines()
        .map(|line| line.split(" #").next().unwrap_or_default().trim())
        .filter(|line| !line.starts_with('#'))
        .flat_map(|line| line.split(['&', '|', ';', '(', ')', '`']))
        .filter(|command| {
            let command = command.trim();
            !command.starts_with("echo ") && !command.starts_with("printf ")
        })
        .any(|command| {
            let words: Vec<&str> = command
                .split_whitespace()
                .map(|word| word.trim_matches(['{', '}', '"', '\'']))
                .filter(|word| !word.contains(['<', '>']))
                .collect();
            command_reads_advisories(&words, audit_command)
        })
}

fn command_reads_advisories(words: &[&str], audit_command: &str) -> bool {
    let after = |program: &str| {
        words
            .iter()
            .position(|word| *word == program)
            .map_or(&[][..], |index| &words[index + 1..])
    };
    if words.join(" ").ends_with(audit_command)
        || after("make")
            .iter()
            .any(|word| matches!(*word, "rust-deny" | "audit-deps"))
        || after("cargo").contains(&"audit")
    {
        return true;
    }
    let deny = after("cargo").contains(&"deny") || words.contains(&"cargo-deny");
    // Only `check` reads them: not `--version`, nor what installs or looks for the program.
    if !deny || !words.contains(&"check") {
        return false;
    }
    let sections: Vec<&str> = after("check")
        .iter()
        .copied()
        .filter(|word| !word.starts_with('-'))
        .collect();
    let without_advisories = !sections.is_empty()
        && sections
            .iter()
            .all(|section| matches!(*section, "bans" | "licenses" | "sources"));
    !without_advisories
}

/// A context a `save-if` term or a `shared-key` expression may read a leg by.
static LEGGED: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\b(?:matrix|strategy)\b"));

/// A quoted text in an expression, its `''` escapes included.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| regex(r"'(?:[^']|'')*'"));

/// An expression inside a `shared-key`.
static KEY_EXPRESSION: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)\$\{\{(.*?)\}\}"));

/// One term of a `save-if` this check reads: a matrix value or the leg's index compared with
/// `==` to a literal it decodes whole, on either side.
static TERM: LazyLock<Regex> = LazyLock::new(|| {
    let literal = r"'(?:[^']|'')*'|[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?|true|false|null";
    let what = r"(?i:matrix)(?:\.[A-Za-z_][\w-]*)+|(?i:strategy\.job-index)";
    regex(&format!(
        r"^(?:(?P<what>{what})\s*==\s*(?P<literal>{literal})|(?P<first>{literal})\s*==\s*(?P<last>{what}))$"
    ))
});

/// What is wrong with the Rust build caches of `workflows` (each a file and its document): a step
/// with a `key` beside its `shared-key`, which rust-cache ignores, so two caches share one entry;
/// a shared key saved by more than one step, or by more than one leg of a matrix, which race to
/// write it; and one no step saves, which nothing ever restores. Workflows without a Rust cache are
/// a problem too: the check would pass on nothing.
///
/// A step of a matrix job is one writer only when it is unique across the matrix as GitHub expands
/// it (the axes crossed, `exclude` removed, `include` added): its `shared-key`, rendered for each
/// leg that saves (`${{ matrix.<path> }}` and `${{ strategy.job-index }}` alone), differs from leg
/// to leg. A leg saves unless its `save-if` rules it out, which this check reads only as a plain
/// top-level `&&` of terms: each that reads a leg compares a matrix value or
/// `strategy.job-index` with a literal (`==`, either side), and the others, which read no leg, are
/// ignored; `false` or `${{ false }}` saves nothing. It declines, with a problem, to certify any
/// other `save-if` that reads a leg, a key it cannot render, or a comparison it cannot evaluate on a
/// leg no other term rules out. A matrix given as an expression has legs no one can read here, so
/// only `strategy.job-index` tells them apart; and a `save-if` that selects no leg saves nothing.
#[must_use]
pub fn cache_problems(workflows: &[(&str, &Value)]) -> Vec<Problem> {
    let mut problems = Vec::new();
    // By rust-cache's prefix-key and the key each leg that saves renders.
    let mut writers: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut caches = 0;
    for (file, workflow) in workflows {
        for name in jobs(workflow).keys() {
            let Some(job) = job(workflow, name) else {
                continue;
            };
            let matrix = job
                .get("strategy")
                .and_then(|strategy| strategy.get("matrix"));
            for step in steps(job).iter().filter(|step| uses(step, RUST_CACHE)) {
                caches += 1;
                // rust-cache trims its inputs; an empty shared-key keys by the job.
                let Some(shared) =
                    input(step, "shared-key").filter(|shared| !shared.trim().is_empty())
                else {
                    continue;
                };
                if let Some(key) = input(step, "key") {
                    problems.push(Problem::at(
                        *file,
                        format!(
                            "{name} gives rust-cache key {key} beside shared-key {shared}, which \
                             ignores it; make it one shared-key"
                        ),
                    ));
                }
                let saving = saving(input(step, "save-if").as_deref());
                let saves = saving != Ok(Saving::Never);
                let (problem, rendered) = match (&saving, matrix) {
                    (Err(why), Some(_)) => (
                        Some(format!(
                            "{name}'s {why}; it declines to count the writers of the Rust cache \
                             {shared}"
                        )),
                        Vec::new(),
                    ),
                    (Ok(Saving::When(pins)), Some(matrix)) => {
                        leg_problem(name, &shared, pins, matrix)
                    }
                    (Ok(Saving::Never), Some(matrix)) => (None, every_key(&shared, matrix)),
                    _ => (None, Vec::new()),
                };
                if let Some(problem) = problem {
                    problems.push(Problem::at(*file, problem));
                }
                let prefix = input(step, "prefix-key")
                    .map(|prefix| prefix.trim().to_owned())
                    .filter(|prefix| !prefix.is_empty())
                    .unwrap_or_else(|| "v0-rust".to_owned());
                let keys = if rendered.is_empty() {
                    vec![shared.trim().to_owned()]
                } else {
                    rendered
                };
                for key in keys {
                    let writing = writers.entry((prefix.clone(), key)).or_default();
                    if saves {
                        writing.push(format!("{name} ({file})"));
                    }
                }
            }
        }
    }
    if caches == 0 {
        problems.push(Problem::new(
            "no workflow uses rust-cache; the check would pass on nothing",
        ));
    }
    for ((_, shared), writing) in writers {
        match writing.len() {
            1 => {}
            0 => problems.push(Problem::new(format!(
                "no step saves the Rust cache {shared}, so nothing restores it"
            ))),
            _ => problems.push(Problem::new(format!(
                "the Rust cache {shared} has more than one writer: {}",
                writing.join(", ")
            ))),
        }
    }
    problems
}

/// How a `save-if` saves: never, or on the legs every pinned value (a matrix path or
/// `strategy.job-index`, with the literal it is compared to) selects.
#[derive(Clone, Debug, PartialEq)]
enum Saving {
    Never,
    When(Vec<(String, Literal)>),
}

/// How `save` saves, as this check reads it: `false` (in any case) or `${{ false }}` never,
/// nothing or anything that reads no leg always, and a `&&` of terms otherwise, where a term that
/// reads no leg is ignored and each other one must be a [`TERM`]. `Err` for what reads a leg in
/// any other way (`||`, `!`, a group, another comparison, a literal it cannot decode whole).
fn saving(save: Option<&str>) -> Result<Saving, String> {
    let Some(save) = save.map(str::trim) else {
        return Ok(Saving::When(Vec::new()));
    };
    let legged = |text: &str| LEGGED.is_match(&QUOTED.replace_all(text, "''"));
    let whole = save
        .strip_prefix("${{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .map(str::trim)
        .filter(|inner| !inner.contains("${{") && !inner.contains("}}"));
    let Some(inner) = whole else {
        if legged(save) {
            return Err(format!("save-if {save} reads a leg inside a longer text"));
        }
        // rust-cache saves on an empty input or true, whatever its case, and on nothing else;
        // a text around an expression may render either.
        return Ok(
            if save.contains("${{") || save.is_empty() || save.eq_ignore_ascii_case("true") {
                Saving::When(Vec::new())
            } else {
                Saving::Never
            },
        );
    };
    if inner == "false" {
        return Ok(Saving::Never);
    }
    if !legged(inner) {
        return Ok(Saving::When(Vec::new()));
    }
    let unread = || {
        format!(
            "save-if {save} is not a plain && of comparisons of a matrix value or \
             strategy.job-index with a literal"
        )
    };
    let mut pins = Vec::new();
    for term in conjuncts(inner).ok_or_else(unread)? {
        if !legged(term) {
            continue;
        }
        let found = TERM.captures(term).ok_or_else(unread)?;
        let (Some(what), Some(raw)) = (
            found.name("what").or_else(|| found.name("last")),
            found.name("literal").or_else(|| found.name("first")),
        ) else {
            return Err(unread());
        };
        let literal = Literal::read(raw.as_str()).ok_or_else(unread)?;
        pins.push((what.as_str().to_lowercase(), literal));
    }
    Ok(Saving::When(pins))
}

/// The terms of the top-level `&&` of `expression` outside quotes and parentheses; `None` when it
/// holds `||` or a `!` that negates (not `!=`) outside quotes, or its quotes or parentheses do not
/// close.
fn conjuncts(expression: &str) -> Option<Vec<&str>> {
    let bytes = expression.as_bytes();
    let (mut depth, mut quoted, mut start, mut at) = (0_i32, false, 0, 0);
    let mut terms = Vec::new();
    while at < bytes.len() {
        let byte = bytes[at];
        // A '' escape closes the text and opens it again.
        if quoted {
            quoted = byte != b'\'';
        } else {
            match byte {
                b'\'' => quoted = true,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth < 0 {
                        return None;
                    }
                }
                b'|' => return None,
                b'!' if bytes.get(at + 1) != Some(&b'=') => return None,
                b'&' if bytes.get(at + 1) == Some(&b'&') => {
                    if depth == 0 {
                        terms.push(expression[start..at].trim());
                        start = at + 2;
                    }
                    at += 1;
                }
                _ => {}
            }
        }
        at += 1;
    }
    if quoted || depth != 0 {
        return None;
    }
    terms.push(expression[start..].trim());
    Some(terms)
}

/// What is wrong with the legs of `job`'s `matrix` that save the Rust cache `shared` on the legs
/// `pins` select, if anything: more than one of them under one rendered key, none at all, or a
/// matrix this check cannot expand, a comparison it cannot evaluate as GitHub would or a key it
/// cannot render, where it declines to certify; and the keys the saving legs render, none when it
/// declines.
fn leg_problem(
    job: &str,
    shared: &str,
    pins: &[(String, Literal)],
    matrix: &Value,
) -> (Option<String>, Vec<String>) {
    let declined = |problem: String| (Some(problem), Vec::new());
    let legs = match legs(matrix) {
        Ok(legs) => legs,
        Err(Unexpanded::TooLarge) => {
            return declined(format!(
                "{job}'s matrix has more than {MAX_LEGS} legs before exclude, too large to check \
                 the writers of the Rust cache {shared}"
            ));
        }
        Err(Unexpanded::Expression) => return (expression_problem(job, shared, pins), Vec::new()),
    };
    if let Some(problem) = order_problem(job, shared, matrix, pins) {
        return declined(problem);
    }
    let mut saving = Vec::new();
    for (index, leg) in legs.iter().enumerate() {
        // A term that rules the leg out wins over one this check cannot compare, in any order.
        let mut ruled_out = false;
        let mut unknown = None;
        for (what, literal) in pins {
            let value = if what == "strategy.job-index" {
                Value::from(index)
            } else {
                what.strip_prefix("matrix.")
                    .and_then(|path| value_at(leg, path))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            match literal.equals(&value) {
                Some(true) => {}
                Some(false) => ruled_out = true,
                None => unknown = unknown.or(Some(what)),
            }
        }
        if ruled_out {
            continue;
        }
        if let Some(what) = unknown {
            return declined(format!(
                "{job}'s save-if compares {what} with a value this check cannot compare on the leg \
                 {}; it declines to count the writers of the Rust cache {shared}",
                describe(leg)
            ));
        }
        saving.push((index, leg));
    }
    if saving.is_empty() {
        return declined(format!(
            "the save-if of {job} selects no leg of its matrix, so it never saves the Rust cache \
             {shared}"
        ));
    }
    let mut keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (index, leg) in saving {
        match render(shared, index, leg) {
            Ok(key) => keys.entry(key).or_default().push(describe(leg)),
            Err(why) => {
                return declined(format!(
                    "the shared-key {shared} of {job} {why}; it declines to count the writers of \
                     that Rust cache"
                ));
            }
        }
    }
    let rendered = keys.keys().cloned().collect();
    (sharing_problem(job, shared, legs.len(), keys), rendered)
}

/// What is wrong when legs of `job`'s matrix of `count` legs save under one key of `keys`.
fn sharing_problem(
    job: &str,
    shared: &str,
    count: usize,
    keys: BTreeMap<String, Vec<String>>,
) -> Option<String> {
    // The first of the largest groups.
    let sharing = keys
        .into_values()
        .reduce(|largest, group| {
            if group.len() > largest.len() {
                group
            } else {
                largest
            }
        })
        .unwrap_or_default();
    if sharing.len() < 2 {
        None
    } else if sharing.len() == count {
        Some(format!(
            "every leg of {job}'s matrix saves the Rust cache {shared}; name the leg in shared-key, \
             or compare it with one value in save-if"
        ))
    } else {
        Some(format!(
            "{} legs of {job}'s matrix save the Rust cache {shared} under one key ({}); name what \
             tells them apart in shared-key, or compare it with one value in save-if",
            sharing.len(),
            sharing.join("; ")
        ))
    }
}

/// The key `shared` renders for the leg at `index`, trimmed as rust-cache reads it: each
/// `${{ matrix.<path> }}` its value (a text as it is, nothing for a missing one), each
/// `${{ strategy.job-index }}` the index. `Err` with why this check does not render it: any other
/// expression or one left open, a matrix value that is a list or a map, the index beside a matrix
/// value (whose leg order this check does not keep), or a key that renders empty (where rust-cache
/// keys by the job instead).
fn render(shared: &str, index: usize, leg: &Leg) -> Result<String, String> {
    static PATH: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^(?i:matrix)\.([A-Za-z_][\w-]*(?:\.[A-Za-z_][\w-]*)*)$"));
    let unrendered =
        |what: &str| format!("holds {what}, which this check does not render for each leg");
    let mut key = String::new();
    let mut last = 0;
    let (mut by_index, mut by_value) = (false, false);
    for found in KEY_EXPRESSION.captures_iter(shared) {
        let (Some(whole), Some(inner)) = (found.get(0), found.get(1)) else {
            continue;
        };
        key.push_str(&shared[last..whole.start()]);
        last = whole.end();
        let inner = inner.as_str().trim();
        if inner.eq_ignore_ascii_case("strategy.job-index") {
            by_index = true;
            key.push_str(&index.to_string());
            continue;
        }
        let path = PATH
            .captures(inner)
            .and_then(|path| path.get(1))
            .ok_or_else(|| unrendered(whole.as_str()))?;
        by_value = true;
        match value_at(leg, path.as_str()) {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) => key.push_str(text),
            Some(value @ (Value::Bool(_) | Value::Number(_))) => key.push_str(&scalar_text(value)),
            Some(Value::Array(_) | Value::Object(_)) => return Err(unrendered(whole.as_str())),
        }
    }
    let rest = &shared[last..];
    if rest.contains("${{") {
        return Err(unrendered("an expression left open"));
    }
    key.push_str(rest);
    if by_index && by_value {
        return Err(
            "names strategy.job-index beside a matrix value, whose leg order this check does not \
             keep"
                .to_owned(),
        );
    }
    let key = key.trim();
    if key.is_empty() {
        return Err(format!(
            "renders empty on the leg {}, where rust-cache keys by the job instead",
            describe(leg)
        ));
    }
    Ok(key.to_owned())
}

/// The keys every leg of `matrix` renders `shared` to; none when this check cannot render one.
fn every_key(shared: &str, matrix: &Value) -> Vec<String> {
    let Ok(legs) = legs(matrix) else {
        return Vec::new();
    };
    let keys: Result<BTreeSet<String>, String> = legs
        .iter()
        .enumerate()
        .map(|(index, leg)| render(shared, index, leg))
        .collect();
    keys.map(|keys| keys.into_iter().collect())
        .unwrap_or_default()
}

/// Why `job`'s `pins` name no leg this check can find, if they do not: the legs cross their
/// axes in key order, not as written, so an index names a leg here only on a matrix of one axis.
fn order_problem(
    job: &str,
    shared: &str,
    matrix: &Value,
    pins: &[(String, Literal)],
) -> Option<String> {
    let axes = matrix.as_object().map_or(0, |matrix| {
        matrix
            .keys()
            .filter(|key| *key != "include" && *key != "exclude")
            .count()
    });
    let pinned = |index: bool| {
        pins.iter()
            .any(|(what, _)| (what == "strategy.job-index") == index)
    };
    (axes > 1 && pinned(true) && pinned(false)).then(|| {
        format!(
            "{job}'s save-if compares strategy.job-index and a matrix value on a matrix of \
             {axes} axes, whose leg order this check does not keep; it declines to count the \
             writers of the Rust cache {shared}"
        )
    })
}

/// What is wrong with a cache of a job whose matrix is an expression: only `strategy.job-index`
/// tells its legs apart, and only its first leg, index 0, is sure to exist.
fn expression_problem(job: &str, shared: &str, pins: &[(String, Literal)]) -> Option<String> {
    // Only an expression that is the index alone gives each leg a key of its own.
    let mut by_index = false;
    let mut other = None;
    for found in KEY_EXPRESSION.captures_iter(shared) {
        let inner = found.get(1).map_or("", |inner| inner.as_str().trim());
        if inner.eq_ignore_ascii_case("strategy.job-index") {
            by_index = true;
        } else {
            other = other.or(Some(inner));
        }
    }
    let open = KEY_EXPRESSION.replace_all(shared, "").contains("${{");
    let indexed = pins.iter().any(|(what, _)| what == "strategy.job-index");
    if !by_index && !indexed {
        return Some(format!(
            "{job}'s matrix is an expression, so only strategy.job-index tells its legs apart; name \
             it in the shared-key of the Rust cache {shared}, or compare it with one value in save-if"
        ));
    }
    if let Some(what) = other
        .map(|inner| format!("${{{{ {inner} }}}}"))
        .or_else(|| open.then(|| "an expression left open".to_owned()))
    {
        return Some(format!(
            "the shared-key {shared} of {job} holds {what}, which this check does not render for \
             a matrix given as an expression; it declines to count the writers of that Rust cache"
        ));
    }
    let first = Value::from(0);
    let sure = pins.iter().all(|(what, literal)| {
        what == "strategy.job-index" && literal.equals(&first) == Some(true)
    });
    (!sure).then(|| {
        format!(
            "{job}'s matrix is an expression, so this check cannot tell whether its save-if \
             selects a leg that exists; compare strategy.job-index with 0 alone, for the Rust \
             cache {shared}"
        )
    })
}

/// A literal a `save-if` compares with, decoded.
#[derive(Clone, Debug, PartialEq)]
enum Literal {
    Text(String),
    Number(f64),
    Bool(bool),
    Null,
}

impl Literal {
    /// A quoted text (`''` an escaped quote), a plain decimal number, a boolean or `null`; `None`
    /// for anything else.
    fn read(raw: &str) -> Option<Self> {
        if let Some(text) = raw
            .strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
        {
            return Some(Self::Text(text.replace("''", "'")));
        }
        match raw {
            "true" => Some(Self::Bool(true)),
            "false" => Some(Self::Bool(false)),
            "null" => Some(Self::Null),
            _ => text_number(raw)
                .filter(|_| !raw.is_empty())
                .map(Self::Number),
        }
    }

    /// Whether GitHub finds `value` equal to this literal: texts compared case-insensitively,
    /// anything else as numbers (null and false 0, true 1, a text as [`text_number`] reads it);
    /// `None` for an array, an object or a text this check does not read as a number.
    fn equals(&self, value: &Value) -> Option<bool> {
        if let (Value::String(found), Self::Text(wanted)) = (value, self) {
            return Some(found.to_lowercase() == wanted.to_lowercase());
        }
        let found = match value {
            Value::Null => 0.0,
            Value::Bool(flag) => f64::from(u8::from(*flag)),
            Value::Number(number) => number.as_f64()?,
            Value::String(text) => text_number(text)?,
            Value::Array(_) | Value::Object(_) => return None,
        };
        let wanted = match self {
            Self::Text(text) => text_number(text)?,
            Self::Number(number) => *number,
            Self::Bool(flag) => f64::from(u8::from(*flag)),
            Self::Null => 0.0,
        };
        #[expect(clippy::float_cmp, reason = "GitHub compares the numbers exactly")]
        Some(found == wanted)
    }
}

/// A text as a number, where this check reads it as GitHub does: empty is 0, a plain decimal
/// (an optional sign, digits, an optional fraction and exponent) its value; `None` for anything
/// else (`0x10`, `Infinity`, a space around it, a word), which this check does not compare.
fn text_number(text: &str) -> Option<f64> {
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?$"));
    if text.is_empty() {
        Some(0.0)
    } else if NUMBER.is_match(text) {
        text.parse().ok()
    } else {
        None
    }
}

/// The most legs this check expands, counted before `exclude`: far beyond GitHub's 256 jobs per
/// matrix, so only a matrix GitHub refuses meets it.
const MAX_LEGS: usize = 4096;

/// Why a matrix's legs are not known here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unexpanded {
    /// The matrix, an axis, or its `include` or `exclude` list is an expression.
    Expression,
    /// Its axes cross into more than [`MAX_LEGS`] legs.
    TooLarge,
}

/// One leg of a matrix: each axis and `include` key with its value.
type Leg = serde_json::Map<String, Value>;

/// The legs of `matrix` as GitHub expands it: every combination of the axes, less those an
/// `exclude` entry matches, then each `include` entry added to every combination whose axes it
/// does not change, or as a leg of its own when it fits none.
fn legs(matrix: &Value) -> Result<Vec<Leg>, Unexpanded> {
    let Value::Object(matrix) = matrix else {
        return Err(Unexpanded::Expression);
    };
    let entries = |key: &str| -> Result<Vec<&Leg>, Unexpanded> {
        match matrix.get(key) {
            None => Ok(Vec::new()),
            Some(Value::Array(entries)) => entries
                .iter()
                .map(Value::as_object)
                .collect::<Option<_>>()
                .ok_or(Unexpanded::Expression),
            Some(_) => Err(Unexpanded::Expression),
        }
    };
    let mut axes = Vec::new();
    let mut size: usize = 1;
    for (axis, values) in matrix {
        if axis == "include" || axis == "exclude" {
            continue;
        }
        let Value::Array(values) = values else {
            return Err(Unexpanded::Expression);
        };
        size = size
            .checked_mul(values.len())
            .filter(|size| *size <= MAX_LEGS)
            .ok_or(Unexpanded::TooLarge)?;
        axes.push((axis, values));
    }
    let mut legs = vec![Leg::new()];
    for (axis, values) in &axes {
        legs = legs
            .iter()
            .flat_map(|leg| {
                values.iter().map(move |value| {
                    let mut leg = leg.clone();
                    leg.insert((*axis).clone(), value.clone());
                    leg
                })
            })
            .collect();
    }
    if axes.is_empty() {
        legs.clear();
    }
    for exclude in entries("exclude")? {
        legs.retain(|leg| {
            !exclude
                .iter()
                .all(|(key, value)| leg.get(key).is_some_and(|found| contains(found, value)))
        });
    }
    let original = legs.len();
    let is_axis = |key: &str| axes.iter().any(|(axis, _)| axis.as_str() == key);
    for include in entries("include")? {
        let mut added = false;
        for leg in &mut legs[..original] {
            if include
                .iter()
                .all(|(key, value)| !is_axis(key) || leg.get(key) == Some(value))
            {
                leg.extend(
                    include
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone())),
                );
                added = true;
            }
        }
        if !added {
            legs.push(include.clone());
        }
    }
    Ok(legs)
}

/// Whether `found` holds `wanted`: equal, or an object with every key of `wanted` holding its
/// value, as an `exclude` entry matches.
fn contains(found: &Value, wanted: &Value) -> bool {
    match (found, wanted) {
        (Value::Object(found), Value::Object(wanted)) => wanted
            .iter()
            .all(|(key, value)| found.get(key).is_some_and(|inner| contains(inner, value))),
        _ => found == wanted,
    }
}

/// The value at the dotted `path` of a leg, each name matched whatever its case.
fn value_at<'leg>(leg: &'leg Leg, path: &str) -> Option<&'leg Value> {
    // GitHub ignores the case of a property's name.
    let field = |map: &'leg Leg, name: &str| {
        map.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    };
    let mut parts = path.split('.');
    let first = field(leg, parts.next()?)?;
    parts.try_fold(first, |value, part| field(value.as_object()?, part))
}

/// A leg as `axis=value` pairs.
fn describe(leg: &Leg) -> String {
    leg.iter()
        .map(|(key, value)| format!("{key}={}", scalar_text(value)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A Python release with its patch: 3.14.2, never 3.14 or 3.x.
static EXACT_PYTHON: LazyLock<Regex> = LazyLock::new(|| regex(r"^\d+\.\d+\.\d+$"));

/// What is wrong unless every step of `workflows` that sets up Python, with `actions/setup-python` or
/// inside an action of `gha-pre-commit-reviewdog-actions`, and the pre-commit warm-up name one exact
/// Python release, and every job that restores the pre-commit cache has the version it set up in the
/// key, as the warm-up's entry has. The resolved version is part of the pre-commit cache's
/// key, so a floating one changes the key on the day a new Python reaches the runners, and CI then
/// builds every hook environment until the next warm-up.
#[must_use]
pub fn python_problems(workflows: &[(&str, &Value)]) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut found = Vec::new();
    let mut pinned = |file: &str, what: &str, version: Option<String>| match version {
        Some(version) if EXACT_PYTHON.is_match(&version) => {
            found.push(PinValue::new(&version, file));
        }
        Some(version) => problems.push(Problem::at(
            file,
            format!("{what} asks for Python {version}, not an exact X.Y.Z release"),
        )),
        None => problems.push(Problem::at(file, format!("{what} names no Python release"))),
    };
    let (mut steps_found, mut warm_ups) = (0, 0);
    let mut keyless = Vec::new();
    for (file, workflow) in workflows {
        for name in jobs(workflow).keys() {
            let Some(job) = job(workflow, name) else {
                continue;
            };
            if uses(job, WARM_UP) {
                warm_ups += 1;
                pinned(file, name, input(job, "python_version"));
            }
            for step in steps(job).iter().filter(|step| uses(step, SETUP_PYTHON)) {
                steps_found += 1;
                pinned(file, name, input(step, "python-version"));
            }
            keyless.extend(restore_problem(file, name, steps(job)));
            for step in steps(job).iter().filter(|step| runs_a_hook(step)) {
                pinned(file, name, input(step, "python-version"));
            }
        }
    }
    problems.extend(keyless);
    for (count, what) in [
        (steps_found, "sets up Python"),
        (warm_ups, "warms up the pre-commit cache"),
    ] {
        if count == 0 {
            problems.push(Problem::new(format!(
                "no job {what}; the Python check would pass on nothing"
            )));
        }
    }
    if !found.is_empty() {
        problems.extend(one_value("Python", &[], &found));
    }
    problems
}

/// A job with a step that restores the pre-commit cache by a key without the version of a Python set
/// up before it.
fn restore_problem(file: &str, name: &str, steps: &[Value]) -> Option<Problem> {
    /// An expression inside a longer text.
    static EXPRESSION: LazyLock<Regex> = LazyLock::new(|| regex(r"\$\{\{\s*(.*?)\s*\}\}"));
    let lacks_python = |(index, step): (usize, &Value)| {
        if !CACHES.iter().any(|action| uses(step, action)) {
            return false;
        }
        let Some(key) = input(step, "key").filter(|key| key.starts_with("pre-commit")) else {
            return false;
        };
        let resolved: Vec<String> = steps[..index]
            .iter()
            .filter(|step| uses(step, SETUP_PYTHON))
            .filter_map(|step| step.get("id"))
            .map(|id| format!("steps.{}.outputs.python-version", scalar_text(id)))
            .collect();
        !EXPRESSION
            .captures_iter(&key)
            .any(|expression| resolved.iter().any(|version| *version == expression[1]))
    };
    steps.iter().enumerate().any(lacks_python).then(|| {
        Problem::at(
            file,
            format!(
                "{name} restores the pre-commit cache by a key without the Python version it set \
                 up before, so it never finds the warm-up's entry"
            ),
        )
    })
}

/// The checkout and the decision that must open a job: the merge commit with both its parents and
/// no credentials, then `ci-changes` with the id `changes` and its default rules file, each under
/// `guard` alone.
fn decision_problems(file: &str, name: &str, steps: &[Value], guard: Option<&str>) -> Vec<Problem> {
    let mut problems = Vec::new();
    let checkout = steps.first().filter(|step| uses(step, CHECKOUT));
    if checkout.is_none_or(|step| {
        input(step, "fetch-depth").as_deref() != Some("2")
            || input(step, "persist-credentials").as_deref() != Some("false")
            || input(step, "ref").is_some()
    }) {
        problems.push(Problem::at(
            file,
            format!(
                "{name}'s first step is not a checkout of the run's own commit with fetch-depth: 2 \
                 and persist-credentials: false"
            ),
        ));
    }
    let decision = steps.get(1).filter(|step| {
        uses(step, CI_CHANGES)
            && step.get("id").map(scalar_text).as_deref() == Some("changes")
            && step.get("with").is_none()
    });
    if decision.is_none() {
        problems.push(Problem::at(
            file,
            format!(
                "{name}'s second step is not {CI_CHANGES} with the id changes and no input of its own"
            ),
        ));
    }
    for step in [checkout, decision].into_iter().flatten() {
        if condition(step).as_deref() != guard || step.get("continue-on-error").is_some() {
            let wanted = guard.map_or_else(
                || "unconditionally".to_owned(),
                |guard| format!("if: {guard}"),
            );
            problems.push(Problem::at(
                file,
                format!(
                    "{name}: {} does not run {wanted}, or its failure counts as success",
                    step_name(step)
                ),
            ));
        }
    }
    problems
}

/// A step that must run whenever its job does, and fail it.
fn unconditional_problem(file: &str, name: &str, action: &str, step: &Value) -> Option<Problem> {
    (step.get("if").is_some() || step.get("continue-on-error").is_some()).then(|| {
        Problem::at(
            file,
            format!("{name} runs {action} only under a condition, or lets it fail"),
        )
    })
}

fn job<'workflow>(workflow: &'workflow Value, name: &str) -> Option<&'workflow Value> {
    workflow.get("jobs")?.get(name)
}

fn steps(job: &Value) -> &[Value] {
    job.get("steps")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Whether a step or a job uses `action`, at any version. GitHub ignores the case of an owner and a
/// repository.
fn uses(step: &Value, action: &str) -> bool {
    step.get("uses")
        .and_then(Value::as_str)
        .and_then(|uses| uses.split('@').next())
        .is_some_and(|name| name.eq_ignore_ascii_case(action))
}

/// Whether a step uses one of [`HOOK_ACTIONS`].
fn runs_a_hook(step: &Value) -> bool {
    step.get("uses")
        .and_then(Value::as_str)
        .and_then(|uses| uses.get(..HOOK_ACTIONS.len()))
        .is_some_and(|start| start.eq_ignore_ascii_case(HOOK_ACTIONS))
}

fn input(step: &Value, name: &str) -> Option<String> {
    step.get("with")?.get(name).map(scalar_text)
}

/// What `${{ }}` holds, where GitHub takes a bare text literally.
fn delimited(text: &str) -> Option<&str> {
    text.trim()
        .strip_prefix("${{")?
        .strip_suffix("}}")
        .map(str::trim)
}

/// A condition as one operand of `&&`, which binds more tightly than `||`.
fn grouped(condition: &str) -> String {
    if condition.contains("||") {
        format!("({condition})")
    } else {
        condition.to_owned()
    }
}

/// The `if:` of a job or a step, without its `${{ }}` and with single spaces outside its texts.
fn condition(node: &Value) -> Option<String> {
    let written = scalar_text(node.get("if")?);
    Some(one_spaced(expression(&written)))
}

/// The expression in `${{ }}`, or the text as it is.
fn expression(text: &str) -> &str {
    let text = text.trim();
    text.strip_prefix("${{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .map_or(text, str::trim)
}

/// The lines of a step's script, trimmed.
fn commands(step: &Value) -> Vec<&str> {
    step.get("run")
        .and_then(Value::as_str)
        .map(|run| run.lines().map(str::trim).collect())
        .unwrap_or_default()
}

/// Whether the scripts of a job run in another directory than the checkout's root, by its
/// `defaults: run:` or the workflow's: a command there may read another workspace.
pub(crate) fn runs_elsewhere(workflow: &Value, job: &Value) -> bool {
    [workflow, job].iter().any(|node| {
        node.get("defaults")
            .and_then(|defaults| defaults.get("run"))
            .is_some_and(|run| run.get("working-directory").is_some())
    })
}

/// Whether a step runs `command` in the checkout whenever its job runs, and fails the job when it
/// fails. The command
/// is the whole script, but for comments and the shell's options before it: as one line of a longer
/// one it could sit under a shell condition, or before a line that hides its failure, which even
/// `set` does in a shell without `-e`.
fn runs(step: &Value, command: &str) -> bool {
    static OPTIONS: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^set (?:-[eux]+(?: -o pipefail)?|-[eux]*o pipefail)$"));
    let lines: Vec<&str> = commands(step)
        .into_iter()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .skip_while(|line| OPTIONS.is_match(line))
        .collect();
    lines == [command]
        && ["if", "continue-on-error", "working-directory"]
            .iter()
            .all(|key| step.get(key).is_none())
}

/// The commands a step surely runs, in the checkout, whenever its job runs, each failing the job when
/// it fails: the only one of its script, or those after a `set -e`, outside every block, up to the
/// first line that could end the script with success, or excuse or skip what follows. A line continued
/// with a backslash is one command. A block that is closed again, such as a guard that ends in
/// `exit 1`, leaves what follows it alone. A here-document that a shell reads as its script is a
/// script of its own, with its own options, and counts when that shell's failure fails the step.
pub(crate) fn certain_commands(step: &Value) -> Vec<String> {
    if ["if", "continue-on-error", "working-directory"]
        .iter()
        .any(|key| step.get(key).is_some())
    {
        return Vec::new();
    }
    let script = step
        .get("run")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .replace("\\\n", " ");
    certain_lines(&shell_lines(&script))
}

/// The commands a script of `lines` surely runs, each failing the script when it fails.
fn certain_lines(lines: &[ShellLine]) -> Vec<String> {
    static ERREXIT: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^set -[a-z]*e[a-z]*(?: (?:-o )?pipefail)?$"));
    /// What ends the script with success or lets a failure pass, a function or a group, and a list
    /// that goes on in the next line.
    static STOP: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"\b(?:exit|return)(?:\s+0\b|\s*(?:$|[;}]|&&|\|\|)|\s+[^\s\d])|\bexec\b",
            r"|\bset \+[a-z]*e|\bset \+o errexit|^function\b|^[\w-]+\s*\(\)",
            r"|^[{(]|[{(]$|(?:&&|\|)$",
        ))
    });
    static OPENS: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"(?:^|[;&|(]\s*|\b(?:then|do|else)\s+)(?:!\s+)?",
            r"(?:if|for|while|until|case|select)\b",
        ))
    });
    static CLOSES: LazyLock<Regex> = LazyLock::new(|| regex(r"(?:^|;\s*)(?:fi|done|esac)\b"));
    /// A `set` command that turns errexit off, read with its quotes removed: `set "+e"` is
    /// `set +e`.
    static SET_OFF: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"(?:^|[;&|(]\s*|\b(?:then|do|else)\s+)set\s+(?:\S+\s+)*?",
            r"(?:\+[a-z]*e[a-z]*|\+o\s+errexit)\b",
        ))
    });
    if let [only] = lines {
        let mut certain = vec![only.text.clone()];
        if let Some(body) = &only.body {
            certain.extend(certain_lines(body));
        }
        return certain;
    }
    let mut certain = Vec::new();
    let mut errexit = false;
    let mut depth = 0_usize;
    for (index, line) in lines.iter().enumerate() {
        let ShellLine {
            text,
            code,
            bare,
            body,
        } = line;
        if STOP.is_match(code) || SET_OFF.is_match(bare) || (depth == 0 && code.starts_with("exit"))
        {
            break;
        }
        depth += OPENS.find_iter(code).count();
        if depth == 0 {
            if errexit {
                certain.push(text.clone());
            }
            // The shell's status is this script's when it is the last line, or fails it with -e.
            if let Some(body) = body
                && (errexit || index + 1 == lines.len())
            {
                certain.extend(certain_lines(body));
            }
            errexit |= ERREXIT.is_match(code);
        }
        depth = depth.saturating_sub(CLOSES.find_iter(code).count());
    }
    certain
}

/// One logical line of a shell script: as written; as code, where every quoted text, command
/// substitution and escaped character is `''` and the comment is gone; bare, without its comment
/// and quotes; and the lines of the here-document a shell reads from it as its script.
struct ShellLine {
    text: String,
    code: String,
    bare: String,
    body: Option<Vec<ShellLine>>,
}

/// Where a scan of a shell script stands: in a single- or double-quoted text, in a command
/// substitution, or in a parenthesis inside one; the last two hold code again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quoting {
    Single,
    Double,
    Substitution,
    Group,
}

/// The word that closes a here-document, with its quotes removed, and whether `<<-` strips the
/// leading tabs of its lines.
struct Delimiter {
    word: String,
    strip_tabs: bool,
}

/// The logical lines of a script that holds no comment or blank line. A text or a command
/// substitution that goes on in the next line keeps it: what it holds is no command. The body of a
/// here-document is no line of the script; it is the script of the line that opens it when a shell
/// reads it, as the only here-document of that line.
fn shell_lines(script: &str) -> Vec<ShellLine> {
    let mut lines = Vec::new();
    let mut line = ShellLine {
        text: String::new(),
        code: String::new(),
        bare: String::new(),
        body: None,
    };
    let mut pending: Vec<Delimiter> = Vec::new();
    let mut stack: Vec<Quoting> = Vec::new();
    let mut chars = script.char_indices().peekable();
    let mut previous = '\n';
    while let Some((at, ch)) = chars.next() {
        let top = stack.last().copied();
        if stack.is_empty() && ch == '\n' {
            let end = end_line(script, at + 1, &mut pending, &mut line, &mut lines);
            while chars.next_if(|&(next, _)| next < end).is_some() {}
            previous = ch;
            continue;
        }
        if stack.is_empty()
            && previous != '<'
            && script[at..].starts_with("<<")
            && !script[at..].starts_with("<<<")
            && let Some(delimiter) = heredoc_delimiter(&script[at + 2..])
        {
            pending.push(delimiter);
        }
        line.text.push(ch);
        let quoted = !stack.is_empty();
        let mut after = ch;
        let mut bare = true;
        match (top, ch) {
            (Some(Quoting::Single), '\'') | (Some(Quoting::Double), '"') => {
                stack.pop();
                bare = false;
            }
            (Some(Quoting::Group), ')') => {
                stack.pop();
            }
            // A substitution goes on as part of the word around it; a group ends a word.
            (Some(Quoting::Substitution), ')') => {
                stack.pop();
                after = 'a';
            }
            (Some(Quoting::Single), _) => {}
            (None | Some(Quoting::Substitution | Quoting::Group), '#')
                if previous.is_whitespace() || ";&|()".contains(previous) =>
            {
                while let Some((_, next)) = chars.next_if(|&(_, next)| next != '\n') {
                    line.text.push(next);
                }
                previous = ch;
                continue;
            }
            (_, '\\') => {
                if let Some((_, next)) = chars.next() {
                    line.text.push(next);
                    line.bare.push(next);
                }
                if !quoted {
                    line.code.push_str("''");
                }
                previous = 'a';
                continue;
            }
            (None | Some(Quoting::Substitution | Quoting::Group), '\'') => {
                stack.push(Quoting::Single);
                bare = false;
            }
            (None | Some(Quoting::Substitution | Quoting::Group), '"') => {
                stack.push(Quoting::Double);
                bare = false;
            }
            (_, '$') if chars.peek().is_some_and(|&(_, next)| next == '(') => {
                line.text.push('(');
                line.bare.push_str("$(");
                bare = false;
                chars.next();
                stack.push(Quoting::Substitution);
                // A word starts again inside.
                after = '(';
            }
            (Some(Quoting::Substitution | Quoting::Group), '(') => stack.push(Quoting::Group),
            _ => {}
        }
        if bare {
            line.bare.push(ch);
        }
        if !quoted && !stack.is_empty() {
            line.code.push_str("''");
        } else if !quoted {
            line.code.push(ch);
        }
        previous = after;
    }
    finish(&mut lines, &mut line);
    lines
}

/// Ends a line at `start`, where the bodies of its `pending` here-documents start, and gives where
/// the script goes on after them. The only body of a line that runs a shell is its script.
fn end_line(
    script: &str,
    start: usize,
    pending: &mut Vec<Delimiter>,
    line: &mut ShellLine,
    lines: &mut Vec<ShellLine>,
) -> usize {
    let mut end = start;
    let mut bodies = Vec::new();
    for delimiter in pending.drain(..) {
        let (body, length) = heredoc(&script[end..], &delimiter);
        bodies.push(body);
        end += length;
    }
    if let [body] = bodies.as_slice()
        && reads_as_script(line.code.trim())
    {
        line.body = Some(shell_lines(body));
    }
    finish(lines, line);
    end
}

/// Adds a line that holds code, trimmed, to `lines`, and starts the next one.
fn finish(lines: &mut Vec<ShellLine>, line: &mut ShellLine) {
    let done = mem::replace(
        line,
        ShellLine {
            text: String::new(),
            code: String::new(),
            bare: String::new(),
            body: None,
        },
    );
    if !done.code.trim().is_empty() {
        lines.push(ShellLine {
            text: done.text.trim().to_owned(),
            code: done.code.trim().to_owned(),
            bare: done.bare.trim().to_owned(),
            body: done.body,
        });
    }
}

/// The body of a here-document at the start of `rest`, up to the line that is its delimiter as
/// written (after its leading tabs, for `<<-`), and the length of the body and that line, which the
/// script skips. A body that is never closed goes on to the end.
fn heredoc<'src>(rest: &'src str, delimiter: &Delimiter) -> (&'src str, usize) {
    let mut length = 0;
    for raw in rest.split_inclusive('\n') {
        let written = raw.strip_suffix('\n').unwrap_or(raw);
        let written = if delimiter.strip_tabs {
            written.trim_start_matches('\t')
        } else {
            written
        };
        if written == delimiter.word {
            return (&rest[..length], length + raw.len());
        }
        length += raw.len();
    }
    (rest, rest.len())
}

/// The delimiter of the here-document whose redirection `rest` follows, after its `<<`: the whole
/// shell word, with its quotes removed. None when there is no word.
fn heredoc_delimiter(rest: &str) -> Option<Delimiter> {
    let (strip_tabs, rest) = rest
        .strip_prefix('-')
        .map_or((false, rest), |after| (true, after));
    let mut chars = rest.trim_start_matches([' ', '\t']).chars().peekable();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut quoted = false;
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some('\''), _) => word.push(ch),
            (Some(_), '\\') => {
                // In double quotes a backslash escapes only these; otherwise it stays.
                match chars.next_if(|next| "$`\"\\".contains(*next)) {
                    Some(next) => word.push(next),
                    None => word.push(ch),
                }
            }
            (None, '\'' | '"') => {
                quote = Some(ch);
                quoted = true;
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            (None, _) if ch.is_whitespace() || ";&|<>()".contains(ch) => break,
            _ => word.push(ch),
        }
    }
    (quoted || !word.is_empty()).then_some(Delimiter { word, strip_tabs })
}

/// Whether the line that opens a here-document (`code`) runs a shell that reads it as its script:
/// a shell as its command, or the command of `flatpak run`, without `-c`, and nothing after the
/// redirection that could change or excuse its result.
fn reads_as_script(code: &str) -> bool {
    static SHELL: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"^(?:\w+=\S*\s+)*(?:\S*/)?(?:ba|da|z)?sh(?:\s|$)",
            r"|^flatpak\s+run\s.*--command=(?:\S*/)?(?:ba|da|z)?sh\s",
        ))
    });
    static INLINE: LazyLock<Regex> = LazyLock::new(|| regex(r"\s-[a-zA-Z]*c[a-zA-Z]*(?:\s|$)"));
    static LAST: LazyLock<Regex> = LazyLock::new(|| regex(r"<<-?\s*\S+$"));
    SHELL.is_match(code) && !INLINE.is_match(code) && LAST.is_match(code)
}

/// Whether a step only prints: every line of its script is one `echo` of a quoted text that
/// substitutes nothing.
fn only_prints(step: &Value) -> bool {
    static ECHO: LazyLock<Regex> = LazyLock::new(|| regex(r#"^echo "[^"`$\\]*"$"#));
    let lines = commands(step);
    !lines.is_empty() && lines.iter().all(|line| ECHO.is_match(line))
}

fn step_name(step: &Value) -> String {
    ["name", "uses", "run"]
        .iter()
        .find_map(|key| step.get(key))
        .map_or_else(
            || "a step".to_owned(),
            |name| format!("{:?}", scalar_text(name)),
        )
}

fn words(text: &str) -> BTreeSet<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

fn list(names: &BTreeSet<String>) -> String {
    if names.is_empty() {
        return "nothing".to_owned();
    }
    names.iter().cloned().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests;
