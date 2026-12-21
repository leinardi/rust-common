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

//! A release made by a merge: one workflow, dispatched, opens a pull request that bumps the version
//! (gh-reusable-workflows' `version-bump-pr`), and another, on the push that merges it, gates, tags and
//! publishes the commit (`release-on-merge`, `simple-tag-and-release`). The work is in reusable
//! workflows, whose own tests check it; what a project can get wrong is how it calls them, and that is
//! what [`BumpRelease`] checks; [`ReleaseAssets`] checks the list of files the release attaches.
//! [`crate::release`] is the other kind of release, one workflow that builds and publishes.
//!
//! Extracted from `cautes/meta/tests/release_workflows.rs` at af4d8863b5cf, itself from gx52's
//! (the version files, the pins, the order of the jobs, the assets, the secrets).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::yaml::{Value, one_spaced, scalar_text};
use crate::{Problem, regex};

/// The reusable workflows every project calls, which must be at one commit.
const REUSABLE: &str = "leinardi/gh-reusable-workflows/.github/workflows/";

/// An action or a reusable workflow at a full commit SHA.
static PINNED: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$"));
/// The reusable workflow that merges a Flatpak application's release assets into one artifact and
/// checks their exact list itself.
const ASSETS_WORKFLOW: &str = "flatpak-release-assets.yaml";
/// The artifact it leaves.
const ASSETS_ARTIFACT: &str = "release-assets";
/// The `secrets` context, whose name Actions reads in any case, and an access to a member of it.
static SECRETS: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\bsecrets\b"));
static SECRET: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\bsecrets\s*[.\[]"));

/// What one job of a release workflow must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobRule<'rule> {
    /// The workflow file.
    pub file: &'rule str,
    /// The job.
    pub job: &'rule str,
    /// Exactly the jobs it needs, in any order.
    pub needs: &'rule [&'rule str],
    /// Its `if:`, without `${{ }}`; `None` for a job that has none.
    pub condition: Option<&'rule str>,
    /// The reusable workflow it calls, without its `@ref`; `None` for a job of steps.
    pub calls: Option<&'rule str>,
    /// Exactly the inputs it passes, as [`scalar_text`]; empty for a job of steps.
    pub with: &'rule [(&'rule str, &'rule str)],
}

/// A project's release workflows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BumpRelease<'release> {
    /// The workflow that opens the bump pull request, on a dispatch.
    pub release: &'release str,
    /// The one that publishes its merge, on a push.
    pub publish: &'release str,
    /// The branch releases are cut from, such as `main`.
    pub trunk: &'release str,
    /// The files the bump writes: the `allowed_files` of every call that takes them, and the paths
    /// that start the publish run.
    pub version_files: &'release [&'release str],
    /// Every job of the workflows checked.
    pub rules: &'release [JobRule<'release>],
}

impl BumpRelease<'_> {
    /// Everything wrong with `workflows` (each a file and its document, [`Self::release`] and
    /// [`Self::publish`] among them):
    ///
    /// - a trigger other than the dispatch of the one and the push of the version files to the trunk
    ///   of the other, or `allowed_files` that are not the version files;
    /// - a job that breaks its rule, has none, or is gone;
    /// - an action or a workflow not at a full SHA, gh-reusable-workflows at more than one, or given a
    ///   `base_branch`, which would release another branch than the default one;
    /// - a job with no `permissions:`, a job of steps with no `timeout-minutes:`, and one that reaches
    ///   a secret or an environment: what a release publishes elsewhere, the maintainer does.
    #[must_use]
    pub fn problems(&self, workflows: &[(&str, &Value)]) -> Vec<Problem> {
        let mut problems = Vec::new();
        for file in [self.release, self.publish] {
            if !workflows.iter().any(|(name, _)| *name == file) {
                problems.push(Problem::at(file, "is not among the workflows checked"));
            }
        }
        let mut commits = BTreeSet::new();
        let mut allowed = 0;
        for (file, workflow) in workflows {
            if *file == self.release {
                problems.extend(dispatch_problem(file, workflow));
            }
            if *file == self.publish {
                problems.extend(self.push_problems(file, workflow));
            }
            if reads_secrets(&strings_of(workflow.get("env").unwrap_or(&Value::Null))) {
                problems.push(Problem::at(*file, "gives every job a secret"));
            }
            for (name, job) in jobs(workflow) {
                problems.extend(safety_problems(file, name, job));
                problems.extend(pin_problems(file, name, job, &mut commits));
                if let Some(files) = input(job, "allowed_files") {
                    allowed += 1;
                    problems.extend(self.files_problem(file, name, &files));
                }
                if !self.rules.iter().any(|rule| rule.is_for(file, name)) {
                    problems.push(Problem::at(*file, format!("{name} has no rule")));
                }
            }
        }
        if allowed == 0 {
            problems.push(Problem::new(
                "no job passes allowed_files; the check would pass on nothing",
            ));
        }
        if commits.len() > 1 {
            let commits: Vec<String> = commits.into_iter().collect();
            problems.push(Problem::new(format!(
                "gh-reusable-workflows is called at {}, not at one commit",
                commits.join(" and ")
            )));
        }
        for rule in self.rules {
            problems.extend(rule.problems(workflows));
        }
        problems
    }

    /// The publish workflow runs on a push of a version file to the trunk, and on nothing else.
    fn push_problems(&self, file: &str, workflow: &Value) -> Vec<Problem> {
        let mut problems = Vec::new();
        let push = workflow.get("on").and_then(|on| on.get("push"));
        if triggers(workflow) != ["push"] {
            problems.push(Problem::at(file, "runs on more, or less, than a push"));
        }
        // A `tags:` would start a run for every tag, whatever its paths.
        for key in push
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|push| push.keys())
            .filter(|key| !["branches", "paths"].contains(&key.as_str()))
        {
            problems.push(Problem::at(file, format!("filters its pushes by {key}")));
        }
        for (key, want) in [
            ("branches", BTreeSet::from([self.trunk.to_owned()])),
            ("paths", self.files()),
        ] {
            let found: BTreeSet<String> = push
                .and_then(|push| push.get(key))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(scalar_text)
                .collect();
            if found != want {
                problems.push(Problem::at(
                    file,
                    format!(
                        "runs on pushes of the {key} {}, not {}",
                        list(&found),
                        list(&want)
                    ),
                ));
            }
        }
        problems
    }

    fn files(&self) -> BTreeSet<String> {
        self.version_files
            .iter()
            .map(|file| (*file).to_owned())
            .collect()
    }

    fn files_problem(&self, file: &str, job: &str, found: &str) -> Option<Problem> {
        let found: BTreeSet<String> = found.split_whitespace().map(str::to_owned).collect();
        let want = self.files();
        (found != want).then(|| {
            Problem::at(
                file,
                format!("{job} allows {}, not {}", list(&found), list(&want)),
            )
        })
    }
}

impl JobRule<'_> {
    fn is_for(&self, file: &str, job: &str) -> bool {
        self.file == file && self.job == job
    }

    fn problems(&self, workflows: &[(&str, &Value)]) -> Vec<Problem> {
        let name = self.job;
        let at = |message: String| Problem::at(self.file, message);
        let job = workflows
            .iter()
            .find(|(file, _)| *file == self.file)
            .and_then(|(_, workflow)| workflow.get("jobs")?.get(name));
        let Some(job) = job else {
            return vec![at(format!("has no {name} job"))];
        };
        let mut problems = Vec::new();
        let needs = needs(job);
        let want: BTreeSet<String> = self.needs.iter().map(|need| (*need).to_owned()).collect();
        if needs != want {
            problems.push(at(format!(
                "{name} needs {}, not {}",
                list(&needs),
                list(&want)
            )));
        }
        let condition = job
            .get("if")
            .map(|condition| plain(&scalar_text(condition)));
        if condition.as_deref() != self.condition {
            problems.push(at(format!(
                "{name} runs if {:?}, not {:?}",
                condition.unwrap_or_default(),
                self.condition.unwrap_or_default()
            )));
        }
        let called = job
            .get("uses")
            .map(scalar_text)
            .map(|uses| uses.split('@').next().unwrap_or_default().to_owned());
        if called.as_deref() != self.calls {
            problems.push(at(format!(
                "{name} calls {}, not {}",
                called.as_deref().unwrap_or("nothing"),
                self.calls.unwrap_or("nothing")
            )));
        }
        let inputs: BTreeMap<String, String> = job
            .get("with")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), scalar_text(value)))
            .collect();
        for (key, want) in self.with {
            if inputs.get(*key).map(String::as_str) != Some(*want) {
                problems.push(at(format!(
                    "{name}'s {key} is {:?}, not {want:?}",
                    inputs.get(*key).map_or("", String::as_str)
                )));
            }
        }
        for key in inputs.keys() {
            if !self.with.iter().any(|(wanted, _)| wanted == key) {
                problems.push(at(format!("{name} passes {key}, which its rule does not")));
            }
        }
        problems
    }
}

/// The files a release attaches: `simple-tag-and-release` takes one artifact, which a job merges from
/// the uploads of the others. The merge fails only when nothing matches, so a renamed or a missing
/// upload would publish without an asset, under a tag that can never move: the merged list is checked
/// before the publisher runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseAssets<'release> {
    /// The publish workflow, for the problems.
    pub file: &'release str,
    /// The job that merges the assets and checks them, such as `assets`: a call of
    /// gh-reusable-workflows' `flatpak-release-assets`, which does both, or a job of steps.
    pub job: &'release str,
    /// The job that publishes them.
    pub publisher: &'release str,
    /// The names of the files attached, which a job of steps must check.
    pub assets: &'release [&'release str],
}

impl ReleaseAssets<'_> {
    /// A publisher that does not need the job or attaches another artifact than the one it merges;
    /// and, for a job of steps, no step that always runs, after the download of the merged artifact,
    /// and names every asset. What that step does with the names is out of this check's sight.
    #[must_use]
    pub fn problems(&self, workflow: &Value) -> Vec<Problem> {
        let at = |message: String| Problem::at(self.file, message);
        let find = |name: &str| workflow.get("jobs").and_then(|jobs| jobs.get(name));
        let (Some(job), Some(publisher)) = (find(self.job), find(self.publisher)) else {
            return vec![at(format!(
                "has no {} job, or no {} job",
                self.job, self.publisher
            ))];
        };
        if self.assets.is_empty() {
            return vec![at(
                "no asset to look for; the check would pass on nothing".to_owned()
            )];
        }
        let mut problems = Vec::new();
        if !needs(publisher).contains(self.job) {
            problems.push(at(format!("{} does not need {}", self.publisher, self.job)));
        }
        let called = job.get("uses").map(scalar_text).unwrap_or_default();
        let shared = called
            .strip_prefix(REUSABLE)
            .and_then(|rest| rest.split('@').next())
            == Some(ASSETS_WORKFLOW);
        let merged = if shared {
            Some(ASSETS_ARTIFACT.to_owned())
        } else {
            self.checked_artifact(job, &mut problems)
        };
        if let Some(merged) = merged
            && input(publisher, "artifact_name").as_ref() != Some(&merged)
        {
            problems.push(at(format!(
                "{} does not attach {merged}, the artifact {} merges",
                self.publisher, self.job
            )));
        }
        problems
    }

    /// The artifact the job of steps `job` merges, `None` without one; a list it does not check goes to
    /// `problems`.
    fn checked_artifact(&self, job: &Value, problems: &mut Vec<Problem>) -> Option<String> {
        let steps: Vec<&Value> = job
            .get("steps")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|step| step.get("if").is_none() && step.get("continue-on-error").is_none())
            .collect();
        let uses = |step: &Value, action: &str| {
            step.get("uses")
                .map(scalar_text)
                .is_some_and(|uses| uses.split('@').next() == Some(action))
        };
        let merged = steps
            .iter()
            .find(|step| uses(step, "actions/upload-artifact/merge"))
            .and_then(|step| input(step, "name"));
        let Some(merged) = merged else {
            problems.push(Problem::at(
                self.file,
                format!("{} always merges no artifact", self.job),
            ));
            return None;
        };
        let checked = steps
            .iter()
            .skip_while(|step| {
                !(uses(step, "actions/download-artifact")
                    && input(step, "name").as_ref() == Some(&merged)
                    // Either fetches the artifact of another run.
                    && input(step, "run-id").is_none()
                    && input(step, "repository").is_none())
            })
            .filter_map(|step| step.get("run")?.as_str())
            .any(|script| {
                let words: BTreeSet<&str> = script
                    .split(|end: char| end.is_whitespace() || ";&|()<>".contains(end))
                    .map(|word| word.trim_matches(['\'', '"']))
                    .collect();
                self.assets.iter().all(|asset| words.contains(asset))
            });
        if !checked {
            problems.push(Problem::at(
                self.file,
                format!(
                    "{} does not check {merged} for {}",
                    self.job,
                    self.assets.join(" ")
                ),
            ));
        }
        Some(merged)
    }
}

/// The jobs a job needs: `needs:` takes a name or a list.
fn needs(job: &Value) -> BTreeSet<String> {
    match job.get("needs") {
        Some(Value::Array(needs)) => needs.iter().map(scalar_text).collect(),
        Some(need) => BTreeSet::from([scalar_text(need)]),
        None => BTreeSet::new(),
    }
}

/// The bump workflow runs on a dispatch, and on nothing else.
fn dispatch_problem(file: &str, workflow: &Value) -> Option<Problem> {
    (triggers(workflow) != ["workflow_dispatch"])
        .then(|| Problem::at(file, "runs on more, or less, than a dispatch"))
}

/// What a job could reach or leave open: a secret, an environment, the default permissions, or a
/// runner for hours.
fn safety_problems(file: &str, name: &str, job: &Value) -> Vec<Problem> {
    let at = |message: &str| Problem::at(file, format!("{name} {message}"));
    let mut problems = Vec::new();
    if job.get("secrets").is_some() || reads_secrets(&strings_of(job)) {
        problems.push(at("reaches a secret"));
    }
    if job.get("environment").is_some() {
        problems.push(at("runs in an environment"));
    }
    if job.get("permissions").is_none() {
        problems.push(at("states no permissions"));
    }
    if job.get("uses").is_none() && job.get("timeout-minutes").is_none() {
        problems.push(at("has no timeout-minutes"));
    }
    problems
}

/// Whether `text` reads the `secrets` context: an access to a member, or any mention inside an
/// expression, outside the expression's own `'texts'`.
fn reads_secrets(text: &str) -> bool {
    if SECRET.is_match(text) {
        return true;
    }
    let mut rest = text;
    while let Some((_, opened)) = rest.split_once("${{") {
        let (code, after) = expression_code(opened);
        if SECRETS.is_match(&code) {
            return true;
        }
        rest = after;
    }
    false
}

/// The expression that opens `opened`, up to the `}}` outside its `'texts'`, without those texts; and
/// what follows it, all of `opened` for an expression that never ends.
fn expression_code(opened: &str) -> (String, &str) {
    let mut code = String::new();
    let mut at = 0;
    for (index, part) in opened.split('\'').enumerate() {
        if index % 2 == 1 {
            code.push(' ');
        } else if let Some((last, _)) = part.split_once("}}") {
            code.push_str(last);
            return (code, &opened[at + last.len() + 2..]);
        } else {
            code.push_str(part);
        }
        at += part.len() + 1;
    }
    (code, opened)
}

/// What is wrong with the pins of a job and its steps; the commit of each gh-reusable-workflows call
/// goes to `commits`.
fn pin_problems(
    file: &str,
    name: &str,
    job: &Value,
    commits: &mut BTreeSet<String>,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    let steps = job.get("steps").and_then(Value::as_array);
    let used = [job]
        .into_iter()
        .chain(steps.into_iter().flatten())
        .filter_map(|node| node.get("uses"))
        .map(scalar_text);
    for uses in used.filter(|uses| !uses.starts_with("./")) {
        if !PINNED.is_match(&uses) {
            problems.push(Problem::at(
                file,
                format!("{name}: {uses} is not pinned to a full SHA"),
            ));
        }
        if let Some((_, commit)) = uses
            .strip_prefix(REUSABLE)
            .and_then(|rest| rest.split_once('@'))
        {
            commits.insert(commit.to_owned());
            if let Some(branch) = input(job, "base_branch") {
                problems.push(Problem::at(
                    file,
                    format!("{name} passes base_branch {branch}: the default branch is the trunk"),
                ));
            }
        }
    }
    problems
}

fn jobs(workflow: &Value) -> impl Iterator<Item = (&String, &Value)> {
    workflow
        .get("jobs")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

fn input(job: &Value, name: &str) -> Option<String> {
    job.get("with")?.get(name).map(scalar_text)
}

/// The events a workflow runs on, sorted: `on:` takes a name, a list or a mapping.
fn triggers(workflow: &Value) -> Vec<String> {
    let mut events = match workflow.get("on") {
        Some(Value::Object(events)) => events.keys().cloned().collect(),
        Some(Value::Array(events)) => events.iter().map(scalar_text).collect(),
        Some(event) => vec![scalar_text(event)],
        None => Vec::new(),
    };
    events.sort();
    events
}

/// Every text in `node`, one per line.
fn strings_of(node: &Value) -> String {
    match node {
        Value::String(text) => text.replace('\n', " "),
        Value::Array(items) => items.iter().map(strings_of).collect::<Vec<_>>().join("\n"),
        Value::Object(map) => map.values().map(strings_of).collect::<Vec<_>>().join("\n"),
        Value::Null | Value::Bool(_) | Value::Number(_) => String::new(),
    }
}

/// A condition without its `${{ }}`, with single spaces outside its texts.
fn plain(condition: &str) -> String {
    let text = condition.trim();
    let code = text
        .strip_prefix("${{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .unwrap_or(text);
    one_spaced(code)
}

fn list(names: &BTreeSet<String>) -> String {
    if names.is_empty() {
        return "nothing".to_owned();
    }
    names.iter().cloned().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests;
