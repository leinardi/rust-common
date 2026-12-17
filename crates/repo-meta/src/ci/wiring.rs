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
//! - [`AuditSplit`]: cargo-deny offline in the per-change job, the advisories in the audit job.
//! - [`cache_problems`] and [`python_problems`]: the caches those jobs share.
//!
//! No check reads an action's version: the pins are Dependabot's to move.
//!
//! Extracted from awtrix-controller/meta/tests/ci_gates.rs at 49bd38e00650 and
//! swarm-device-access/meta/tests/ci_gates.rs at c2741ca63b7d (the wiring checks).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use super::CiGates;
use super::rules::Output;
use crate::toolchain::{PinValue, one_value};
use crate::yaml::{Value, jobs, scalar_text};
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

/// A comparison with one written value, which picks one leg of a matrix.
static ONE_LEG: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?:matrix\.[\w.-]+|strategy\.job-index) == (?:'[^']*'|\d+|true|false)")
});

/// A negated group, which turns one leg into all the others.
static NEGATED: LazyLock<Regex> = LazyLock::new(|| regex(r"!\s*\("));

/// What is wrong with the Rust build caches of `workflows` (each a file and its document): a step
/// with a `key` beside its `shared-key`, which rust-cache ignores, so two caches share one entry;
/// a shared key saved by more than one step, or by every leg of a matrix, which race to write it;
/// and one no step saves, which nothing ever restores. Workflows without a Rust cache are a problem
/// too: the check would pass on nothing.
#[must_use]
pub fn cache_problems(workflows: &[(&str, &Value)]) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut writers: BTreeMap<String, Vec<String>> = BTreeMap::new();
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
                let Some(shared) = input(step, "shared-key") else {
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
                let save = input(step, "save-if");
                // rust-cache reads the input whatever its case.
                let saves = save
                    .as_ref()
                    .is_none_or(|save| !save.eq_ignore_ascii_case("false"));
                let one_leg = ["matrix.", "strategy.job-index"]
                    .iter()
                    .any(|leg| shared.contains(leg))
                    || save.as_ref().is_some_and(|save| {
                        ONE_LEG.is_match(save) && !save.contains("||") && !NEGATED.is_match(save)
                    });
                if matrix.is_some() && saves && !one_leg {
                    problems.push(Problem::at(
                        *file,
                        format!(
                            "every leg of {name}'s matrix saves the Rust cache {shared}; name the leg \
                             in shared-key, or compare it with one value in save-if"
                        ),
                    ));
                }
                let writing = writers.entry(shared).or_default();
                if saves {
                    writing.push(format!("{name} ({file})"));
                }
            }
        }
    }
    if caches == 0 {
        problems.push(Problem::new(
            "no workflow uses rust-cache; the check would pass on nothing",
        ));
    }
    for (shared, writing) in writers {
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

/// The `if:` of a job or a step, without its `${{ }}` and with single spaces.
fn condition(node: &Value) -> Option<String> {
    let written = scalar_text(node.get("if")?);
    Some(
        expression(&written)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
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

/// Whether a step runs `command` whenever its job runs, and fails the job when it fails. The command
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
    lines == [command] && step.get("if").is_none() && step.get("continue-on-error").is_none()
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
