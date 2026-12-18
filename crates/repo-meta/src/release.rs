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

//! What keeps a release's write access away from a build: `release.yaml` compiles the binaries in
//! a job that can write nothing and holds no secret, and the one job that publishes runs no build
//! of its own. A build runs the dependencies' build scripts, procedural macros and install scripts,
//! so whatever they carry would otherwise hold the release's token, its OIDC identity and its
//! registry logins.
//!
//! - [`ReleaseSplit`]: the rules on the parsed workflow, for one project's jobs and steps:
//!   [`ReleaseSplit::build_step_problems`], [`ReleaseSplit::build_job_problems`],
//!   [`ReleaseSplit::condition_problems`] and [`ReleaseSplit::order_problems`].
//! - [`Assembly`]: the hand-over of the built binaries, run as the workflow writes it in a
//!   [`ScratchRepo`]: the build job's record of their digests, then the publisher's assembling step.
//!   [`Assembly::plan_problems`] runs a `release-mode` plan's hand-over in every recovery state.
//! - [`ReleaseSplit::script_scan_problems`]: the repository scripts a privileged job runs, read and
//!   scanned however deep; [`commands`], [`repository_scripts`] and [`privileged`] are its parts.
//!
//! Extracted from swarm-scheduler-exporter/meta/tests/release.rs at f37392751afd (the four rules
//! and the assembling harness with the plan's recovery states; swarm-device-access/meta/tests/
//! release.rs at f8e5f0e597a3 and awtrix-controller/meta/tests/release.rs at 1f736e0c88f0 are
//! copies of it), with the fixes of bitgauge/meta/tests/release.rs at 031111b89b22 (`rustup` and
//! the toolchain actions refused in the publisher; no condition but the publisher's, whose is
//! `!cancelled()`) and runhold/meta/tests/release.rs at c4a5df1796ab (continued lines joined, every
//! tool of a line found, the image build of the copying target allowed, the repository scripts a
//! privileged job runs read and scanned, the jobs after any skippable one, the audit's wait named and checked, the
//! tag gate right after it and, where it is the push, publishing; the extra publishing commands;
//! and the harness for a fixed list of binaries, which the tests run in runhold's recovery states).
//! Each project keeps what is its own: bitgauge's toolchain reading; runhold's toolchain hand-over,
//! asset lists, image-test tier rule, packaging-script tag gate, checksum order, reused-image match
//! and the trust of published binaries. swarm-rootless-docker/meta/tests/release.rs at 8770720b52ae
//! is adapted from swarm-scheduler-exporter's too, for its launcher, and keeps its own rules: it
//! does not use this module.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::scratch::ScratchRepo;
use crate::yaml::{Job, Value, jobs, scalar_text};
use crate::{Problem, regex};

/// The compilers and build tools a privileged job's command may not name, as whole words.
const BUILD_TOOLS: &str = r"cargo(?:-\w+)*|rustc|cross|zig|make|npm|npx|pnpm|yarn";
/// The image builds, of which only the copying target's is allowed.
const IMAGE_BUILDS: &str = r"docker\s+(?:buildx\s+|compose\s+)?(?:build|bake)";

/// A build tool as a whole word, a path before it included.
static BUILD_TOOL: LazyLock<Regex> = LazyLock::new(|| tool_pattern(""));
/// The same, with `rustup`, for a publisher that may not set up the toolchain.
static BUILD_TOOL_OR_RUSTUP: LazyLock<Regex> = LazyLock::new(|| tool_pattern("|rustup"));

fn tool_pattern(extra: &str) -> Regex {
    regex(&format!(
        r"(?:^|[^\w.-])((?:{BUILD_TOOLS}{extra})|{IMAGE_BUILDS})(?:$|[^\w-])"
    ))
}

/// The text of a privileged job, or of a script it runs, that names a build tool and runs none: the
/// release note every project's publisher writes. A project adds its own in
/// [`ReleaseSplit::extra_tool_text`].
const BUILD_TOOL_TEXT: &[&str] = &["zig and cargo-zigbuild as the repository pins them"];
/// The image target that compiles nothing: it COPYs the binaries.
const COPYING_TARGET: &str = "prebuilt";
/// The actions a build needs and a publisher does not; one that starts with `/` matches any owner.
const BUILD_ACTIONS: &[&str] = &[
    "/setup-zigbuild@",
    "swatinem/rust-cache@",
    "actions/cache@",
    "actions/cache/",
    "actions/setup-node@",
    "actions/setup-go@",
    "dtolnay/rust-toolchain@",
];
/// The actions that set up and record the toolchain, a build's own unless the publisher may.
const TOOLCHAIN_ACTIONS: &[&str] = &["/toolchain-recover@", "/toolchain-record@"];
/// The actions that restore from the Actions cache unless an input turns it off, with that input. A
/// job that runs third-party code can write the cache, so a privileged job restores nothing.
const DEFAULT_CACHES: &[(&str, &str)] = &[
    ("docker/setup-qemu-action@", "cache-image"),
    ("docker/setup-buildx-action@", "cache-binary"),
];
/// The inputs that turn a cache on.
const CACHE_INPUTS: &[&str] = &["cache", "cache-from", "cache-to"];
/// The commands that change something outside the run, beside an `actions/attest*` step.
const PUBLISH_COMMANDS: &[&str] = &[
    "push origin",
    "cosign sign",
    "imagetools create",
    "gh release create",
    "gh release upload",
    "gh release edit",
];

/// `git push`, whatever options come before the remote.
static GIT_PUSH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?m)(?:^|[\s;&|(])git\s+(?:-\S+\s+(?:[^-\s]\S*\s+)?)*push(?:\s|$)"));

/// What makes the jobs before the publisher skippable, so that each job after one must write its
/// own condition instead of the implicit `success()`, which a skipped job it needs fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConditionModel<'split> {
    /// The named job (a Dependabot gate) is skipped on a dispatch: every job after it writes
    /// `always()` or `!cancelled()`.
    DependabotRoot(&'split str),
    /// The build, and any job with a condition of its own, can be skipped or fail without stopping
    /// the release: every job after one of them writes `always()` or `!cancelled()`.
    AfterSkippable,
    /// Every run needs every job, so no job but the publisher has a condition, and the publisher's
    /// requires `!cancelled()`.
    OnlyPublisher,
}

/// One project's release workflow: the job that builds, the one that publishes, and the steps the
/// rules read by name. The rules are the same for every project; what differs is a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseSplit<'split> {
    /// The workflow, as the problems name it, such as `.github/workflows/release.yaml`.
    pub file: &'split str,
    /// The job that compiles the binaries, such as `build`.
    pub build: &'split str,
    /// What it compiles them with, such as `make rust-release-binaries `: text its steps run.
    pub build_command: &'split str,
    /// The one job that publishes, such as `release`.
    pub publisher: &'split str,
    /// The jobs whose success the publisher's condition requires, such as `guard` and `ci-green`.
    pub gates: &'split [&'split str],
    /// The publisher's step that downloads the build's artifact.
    pub download: &'split str,
    /// The job that checks the advisories.
    pub audit_job: &'split str,
    /// The publisher's step that waits for that job's success, before anything is published.
    pub audit_wait: &'split str,
    /// The publisher's step that reads the remote's tags last, right after the wait for the audit:
    /// a check of its own, or the step that pushes the tag when the push checks first.
    pub tag_gate: &'split str,
    /// Whether the tag gate is the step that pushes the tag (its script reads the remote's tags
    /// first), so it must publish and be the first to; otherwise it is a check of its own and
    /// publishes nothing.
    pub tag_gate_pushes: bool,
    /// More actions only a build needs, lowercase, beside the shared list (the zigbuild, cache,
    /// Node, Go and toolchain setups).
    pub extra_build_actions: &'split [&'split str],
    /// More text that names a build tool and runs none, such as a message, beside the release
    /// note's `zig and cargo-zigbuild as the repository pins them`.
    pub extra_tool_text: &'split [&'split str],
    /// More text of a command that publishes, beside `push origin`, `cosign sign`,
    /// `imagetools create`, `gh release create`, `gh release upload`, `gh release edit` and an
    /// `actions/attest*` step.
    pub extra_publish_commands: &'split [&'split str],
    /// Which jobs can be skipped, and so which must write their own condition.
    pub conditions: ConditionModel<'split>,
    /// Whether the publisher may set up and record the toolchain (`rustup`, `toolchain-recover`,
    /// `toolchain-record`), for a release note that names it. Without it, those are a build's.
    pub publisher_toolchain: bool,
}

impl ReleaseSplit<'_> {
    /// Every problem of the four rules.
    #[must_use]
    pub fn problems(&self, workflow: &Value) -> Vec<Problem> {
        let mut problems = self.build_step_problems(workflow);
        problems.extend(self.build_job_problems(workflow));
        problems.extend(self.condition_problems(workflow));
        problems.extend(self.order_problems(workflow));
        problems
    }

    /// Every build step in a privileged job of `workflow`: a command that names a build tool
    /// ([`Self::script_problems`]), an action only a build needs, an image build of any target but
    /// the one that COPYs the binaries, or a cache, which would hand it what another job's build
    /// wrote. A publisher that is not read as privileged is a problem too: the scan would check
    /// nothing.
    #[must_use]
    pub fn build_step_problems(&self, workflow: &Value) -> Vec<Problem> {
        let mut problems = Vec::new();
        if !privileged(workflow, &workflow["jobs"][self.publisher]) {
            problems.push(self.problem(format!(
                "the {} job is not read as privileged; the scan would check nothing",
                self.publisher
            )));
        }
        for (job_name, job) in workflow["jobs"].as_object().into_iter().flatten() {
            if !privileged(workflow, job) {
                continue;
            }
            for step in steps(job) {
                let at = format!("the privileged {job_name} job's step {:?}", name_of(step));
                problems
                    .extend(self.script_problems(&at, step["run"].as_str().unwrap_or_default()));
                problems.extend(self.action_problems(&at, step));
            }
        }
        problems
    }

    /// Every build tool a command of the shell `script` names, `at` saying where it is: comments
    /// dropped, continued lines joined, every tool of a line found, and an image build of the
    /// target that COPYs the binaries (its one `--target`) allowed. For a repository script a
    /// privileged job runs, which the workflow alone does not show.
    #[must_use]
    pub fn script_problems(&self, at: &str, script: &str) -> Vec<Problem> {
        let tool = if self.publisher_toolchain {
            &*BUILD_TOOL
        } else {
            &*BUILD_TOOL_OR_RUSTUP
        };
        let mut problems = Vec::new();
        for command in commands(script) {
            let code = BUILD_TOOL_TEXT
                .iter()
                .chain(self.extra_tool_text)
                .fold(command, |code, text| code.replace(text, ""));
            // Each search starts at the end of the last name, not of its match, which holds the
            // separator the next name may need.
            let mut from = 0;
            while let Some(found) = tool.captures_at(&code, from).and_then(|all| all.get(1)) {
                let name = found.as_str();
                if !(name.starts_with("docker")
                    && name.ends_with("build")
                    && copies_only(&code[found.start()..]))
                {
                    problems.push(self.problem(format!("{at} runs {name}")));
                }
                from = found.end();
            }
        }
        problems
    }

    /// Every build tool in the repository scripts (`scripts/<path>.sh`) a privileged job of
    /// `workflow` runs, and in the scripts those run, however deep, as [`Self::script_problems`]
    /// reads them: what the workflow alone does not show. `read` gives a script's text, or `None`
    /// when it cannot, which is a problem (`runs X, unread`): a script no one read could run
    /// anything. The scripts in `exempt` are not read, for a project that holds them to a rule of
    /// its own (runhold's `scripts/image-test.sh`, whose tiers build).
    ///
    /// A script named after a variable's directory (`"${repo_root}/scripts/x.sh"`,
    /// `$ROOT/scripts/x.sh`) is read from the repository root, whatever the variable holds: the
    /// consumers name the root so, and this check does not follow the variable.
    #[must_use]
    pub fn script_scan_problems(
        &self,
        workflow: &Value,
        read: &dyn Fn(&str) -> Option<String>,
        exempt: &[&str],
    ) -> Vec<Problem> {
        let mut problems = Vec::new();
        for (job_name, job) in workflow["jobs"].as_object().into_iter().flatten() {
            if !privileged(workflow, job) {
                continue;
            }
            // Each script with the directory it runs in and what runs it.
            let mut queue: Vec<(String, String, String)> = Vec::new();
            for step in steps(job) {
                let by = format!("the privileged {job_name} job's step {:?}", name_of(step));
                for script in expression_scripts(step["run"].as_str().unwrap_or_default()) {
                    problems.push(self.problem(format!(
                        "{by} runs {script} under an expression, which this check cannot resolve"
                    )));
                }
                let references = script_references(step["run"].as_str().unwrap_or_default());
                if references.is_empty() {
                    continue;
                }
                let directory = match working_directory(workflow, job, step) {
                    Ok(directory) => directory,
                    Err(written) => {
                        problems.push(self.problem(format!(
                            "{by} runs in the working directory {written:?}, so the scripts it \
                             runs cannot be established"
                        )));
                        continue;
                    }
                };
                queue.extend(
                    references
                        .into_iter()
                        .map(|(rooted, script)| (rooted, script, directory.clone()))
                        .map(|(rooted, script, directory)| {
                            let path = if rooted {
                                script
                            } else {
                                format!("{directory}{script}")
                            };
                            (path, directory, by.clone())
                        }),
                );
            }
            let mut seen = BTreeSet::new();
            while let Some((script, directory, by)) = queue.pop() {
                // Once per directory: a script it runs is found from there.
                if exempt.contains(&script.as_str())
                    || !seen.insert((script.clone(), directory.clone()))
                {
                    continue;
                }
                let Some(text) = read(&script) else {
                    problems.push(self.problem(format!("{by} runs {script}, unread")));
                    continue;
                };
                let at = format!("the privileged {job_name} job's script {script}");
                problems.extend(self.script_problems(&at, &text));
                for script in expression_scripts(&text) {
                    problems.push(self.problem(format!(
                        "{at} runs {script} under an expression, which this check cannot resolve"
                    )));
                }
                // A script it runs is found from the same working directory.
                queue.extend(
                    script_references(&text)
                        .into_iter()
                        .map(|(rooted, nested)| {
                            let path = if rooted {
                                nested
                            } else {
                                format!("{directory}{nested}")
                            };
                            (path, directory.clone(), at.clone())
                        }),
                );
            }
        }
        problems
    }

    /// What is wrong with the action a privileged `step` uses, if any.
    fn action_problems(&self, at: &str, step: &Value) -> Vec<Problem> {
        let mut problems = Vec::new();
        let uses = step["uses"].as_str().unwrap_or_default().to_lowercase();
        let toolchain: &[&str] = if self.publisher_toolchain {
            &[]
        } else {
            TOOLCHAIN_ACTIONS
        };
        let build_action = BUILD_ACTIONS
            .iter()
            .chain(toolchain)
            .chain(self.extra_build_actions)
            .any(|action| {
                uses.starts_with(action) || (action.starts_with('/') && uses.contains(action))
            });
        if build_action {
            problems.push(self.problem(format!("{at} uses {uses}")));
        }
        if uses.starts_with("docker/build-push-action@")
            && step["with"]["target"].as_str() != Some(COPYING_TARGET)
        {
            problems.push(self.problem(format!(
                "{at} builds the image target {}, want {COPYING_TARGET}, which compiles nothing",
                step["with"]["target"]
            )));
        }
        for (action, input) in DEFAULT_CACHES {
            if uses.starts_with(action) && scalar_text(&step["with"][input]) != "false" {
                problems.push(self.problem(format!("{at} does not set {input}: false")));
            }
        }
        for input in CACHE_INPUTS {
            let value = &step["with"][input];
            if !value.is_null() && scalar_text(value) != "false" {
                problems.push(self.problem(format!("{at} sets {input}")));
            }
        }
        problems
    }

    /// What is wrong with the job that compiles the binaries: it may read the contents and nothing
    /// else, holds no environment, secret or registry login, leaves no token in its checkout, runs
    /// the build command, and its only cache is the release's own.
    #[must_use]
    pub fn build_job_problems(&self, workflow: &Value) -> Vec<Problem> {
        let build = self.build;
        let job = &workflow["jobs"][build];
        if !job.is_object() {
            return vec![self.problem(format!("there is no {build} job"))];
        }
        let mut problems = Vec::new();
        let permissions: Vec<(&str, &str)> = job["permissions"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(scope, access)| (scope.as_str(), access.as_str().unwrap_or_default()))
            .collect();
        if permissions != [("contents", "read")] {
            problems.push(self.problem(format!("{build} has permissions {permissions:?}")));
        }
        if !job["environment"].is_null() {
            problems.push(self.problem(format!("{build} runs in an environment")));
        }
        if holds_a_secret(workflow, job) {
            problems.push(self.problem(format!("{build} holds a secret")));
        }
        let mut compiles = false;
        for step in steps(job) {
            let uses = step["uses"].as_str().unwrap_or_default().to_lowercase();
            let script = step["run"].as_str().unwrap_or_default();
            compiles |= script.contains(self.build_command);
            if uses.starts_with("docker/login-action@") || script.contains("docker login") {
                problems.push(self.problem(format!("{build} logs in to a registry")));
            }
            if uses.starts_with("actions/checkout@")
                && step["with"]["persist-credentials"] != Value::Bool(false)
            {
                problems.push(self.problem(format!("{build} keeps its token in the checkout")));
            }
            if uses.starts_with("actions/cache")
                || (uses.starts_with("swatinem/rust-cache@")
                    && (step["with"]["prefix-key"] != "release"
                        || !step["with"]["shared-key"].is_null()))
            {
                problems.push(self.problem(format!(
                    "{build} uses a cache that is not the release's own"
                )));
            }
        }
        if !compiles {
            problems.push(self.problem(format!("{build} does not run {}", self.build_command)));
        }
        problems
    }

    /// What is wrong with the conditions: every job the [`ConditionModel`] can leave behind a
    /// skipped one writes its own instead of the implicit `success()`; the publisher requires its
    /// gates and waits for the build without requiring its success, which a recovery that rebuilds
    /// nothing does not need; and it downloads only from a build that succeeded, by the attempt
    /// that ran it.
    #[must_use]
    pub fn condition_problems(&self, workflow: &Value) -> Vec<Problem> {
        let (build, publisher_name) = (self.build, self.publisher);
        let jobs = jobs(workflow);
        let mut problems = self.skip_problems(workflow, &jobs);
        let Some(publisher) = jobs.get(publisher_name) else {
            problems.push(self.problem(format!("there is no {publisher_name} job")));
            return problems;
        };
        let publisher_condition = condition(&workflow["jobs"][publisher_name]);
        for gate in self.gates {
            let wanted = format!("needs.{gate}.result == 'success'");
            if !publisher.needs.iter().any(|need| need == gate)
                || !required(&publisher_condition).contains(&wanted.as_str())
            {
                problems.push(self.problem(format!(
                    "{publisher_name} does not require the success of {gate}"
                )));
            }
        }
        if !publisher.needs.iter().any(|need| need == build) {
            problems.push(self.problem(format!("{publisher_name} does not wait for {build}")));
        }
        // GitHub ignores the case of a context's name and of a function's.
        let lowered = publisher_condition.to_lowercase();
        if [
            format!("needs.{}.", build.to_lowercase()),
            "needs.*".to_owned(),
            "needs[".to_owned(),
            "tojson(needs".to_owned(),
        ]
        .iter()
        .any(|reads| lowered.contains(reads.as_str()))
        {
            problems.push(self.problem(format!(
                "{publisher_name} depends on the result of {build}, which a recovery that rebuilds \
                 nothing must survive"
            )));
        }
        // Each reads the result of every job it needs.
        for function in ["success()", "failure()"] {
            if lowered.contains(function) {
                problems.push(self.problem(format!(
                    "{publisher_name} calls {function}, which reads every job it needs, {build} \
                     included, as a recovery that rebuilds nothing must not: if: \
                     {publisher_condition:?}"
                )));
            }
        }
        let download = self.download;
        let Some(step) = find(&workflow["jobs"][publisher_name], download) else {
            problems.push(self.problem(format!("{publisher_name} has no step {download:?}")));
            return problems;
        };
        let wanted = format!("needs.{build}.result == 'success'");
        if !required(&condition(step)).contains(&wanted.as_str()) {
            problems.push(self.problem(format!(
                "{download:?} takes the artifact of a build that failed"
            )));
        }
        problems.extend(self.attempt_problems(workflow, step));
        problems
    }

    /// What is wrong with the artifact the publisher's download `step` takes: it names the
    /// attempt the build exports (`outputs.attempt`, the run attempt that ran it), and the build
    /// uploads it under that name.
    fn attempt_problems(&self, workflow: &Value, step: &Value) -> Vec<Problem> {
        let (build, download) = (self.build, self.download);
        // An expression's spaces do not change it.
        let tight = |text: &str| text.split_whitespace().collect::<String>();
        let text_of = |value: &Value| {
            if value.is_null() {
                String::new()
            } else {
                scalar_text(value)
            }
        };
        let mut problems = Vec::new();
        let attempt = format!("-${{{{needs.{build}.outputs.attempt}}}}");
        let name = tight(
            &step["with"]["name"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_default(),
        );
        let Some(artifact) = name.strip_suffix(&attempt) else {
            problems
                .push(self.problem(format!("{download:?} may take another attempt's artifact")));
            return problems;
        };
        let job = &workflow["jobs"][build];
        if tight(&text_of(&job["outputs"]["attempt"])) != "${{github.run_attempt}}" {
            problems.push(self.problem(format!(
                "{build} does not export the run attempt that ran it as outputs.attempt"
            )));
        }
        let uploaded = format!("{artifact}-${{{{github.run_attempt}}}}");
        let uploads = steps(job).iter().any(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.to_lowercase().starts_with("actions/upload-artifact@"))
                && tight(&text_of(&step["with"]["name"])) == uploaded
        });
        if !uploads {
            problems.push(self.problem(format!(
                "no step of {build} uploads the artifact {download:?} takes"
            )));
        }
        problems
    }

    /// The jobs the [`ConditionModel`] can leave behind a skipped one, each of which must write
    /// `always()` or `!cancelled()` instead of the implicit `success()`; under
    /// [`ConditionModel::OnlyPublisher`], every condition but the publisher's.
    fn skip_problems(&self, workflow: &Value, jobs: &BTreeMap<String, Job>) -> Vec<Problem> {
        let (build, publisher) = (self.build, self.publisher);
        let condition_of = |name: &str| condition(&workflow["jobs"][name]);
        let survives = |name: &str| {
            let condition = condition_of(name);
            let terms = required(&condition);
            terms.contains(&"always()") || terms.contains(&"!cancelled()")
        };
        let mut problems = Vec::new();
        let mut seeds: BTreeSet<&str> = BTreeSet::new();
        let mut reason = "is skipped with a job before it";
        match self.conditions {
            ConditionModel::DependabotRoot(root) => {
                if !jobs.contains_key(root) {
                    problems.push(self.problem(format!(
                        "there is no {root} job, which a dispatch skips; the check would pass on \
                         nothing"
                    )));
                } else if !jobs
                    .values()
                    .any(|job| job.needs.iter().any(|need| need == root))
                {
                    problems.push(self.problem(format!(
                        "no job needs {root}; the check would pass on nothing"
                    )));
                }
                seeds.insert(root);
                reason = "is skipped on a dispatch";
            }
            ConditionModel::AfterSkippable => {
                seeds.extend(
                    jobs.keys()
                        .map(String::as_str)
                        .filter(|name| *name == build || !workflow["jobs"][*name]["if"].is_null()),
                );
            }
            ConditionModel::OnlyPublisher => {
                for name in jobs.keys().filter(|name| *name != publisher) {
                    let condition = &workflow["jobs"][name]["if"];
                    if !condition.is_null() {
                        problems
                            .push(self.problem(format!("{name} can be skipped: if: {condition}")));
                    }
                }
                // !cancelled(), not always(): a cancelled run publishes nothing.
                if !required(&condition_of(publisher)).contains(&"!cancelled()") {
                    problems.push(self.problem(format!(
                        "{publisher} is skipped after a failed {build}, or runs after a \
                         cancellation: if: {:?}, want !cancelled()",
                        condition_of(publisher)
                    )));
                }
            }
        }
        // Every job that needs a seed, or a job that does, however far down.
        let mut after: BTreeSet<&str> = BTreeSet::new();
        loop {
            let before = after.len();
            for (name, job) in jobs {
                if job
                    .needs
                    .iter()
                    .any(|need| seeds.contains(need.as_str()) || after.contains(need.as_str()))
                {
                    after.insert(name);
                }
            }
            if after.len() == before {
                break;
            }
        }
        // A publisher no seed reaches still needs the build, whose failure its implicit
        // success() would skip it on.
        let only_publisher = self.conditions == ConditionModel::OnlyPublisher;
        if !only_publisher
            && jobs.contains_key(publisher)
            && !after.contains(publisher)
            && !survives(publisher)
        {
            problems.push(self.problem(format!(
                "{publisher} is skipped after a failed {build}: if: {:?}, want !cancelled()",
                condition_of(publisher)
            )));
        }
        for name in after {
            if !survives(name) {
                problems
                    .push(self.problem(format!("{name} {reason}: if: {:?}", condition_of(name))));
            }
        }
        problems
    }

    /// Whether `step` changes anything outside the run: an attestation, or a command of its script
    /// ([`commands`], its words single-spaced) that holds a publishing command.
    fn publishes(&self, step: &Value) -> bool {
        let script = commands(step["run"].as_str().unwrap_or_default())
            .iter()
            .map(|command| squeezed(command))
            .collect::<Vec<_>>()
            .join("\n");
        step["uses"]
            .as_str()
            .is_some_and(|uses| uses.to_lowercase().starts_with("actions/attest"))
            || GIT_PUSH.is_match(&script)
            || PUBLISH_COMMANDS
                .iter()
                .chain(self.extra_publish_commands)
                .any(|command| script.contains(&squeezed(command)))
    }

    /// What is wrong with the publisher's last checks: the wait for the audit, which nothing may
    /// skip or let fail, waits for the audit job; the tag gate is the step right after it, and
    /// publishes (the push) or not (a check of its own) as [`Self::tag_gate_pushes`] says; and no
    /// step publishes before both.
    #[must_use]
    pub fn order_problems(&self, workflow: &Value) -> Vec<Problem> {
        let publisher = steps(&workflow["jobs"][self.publisher]);
        let position = |name: &str| publisher.iter().position(|step| name_of(step) == name);
        let (Some(audit), Some(gate)) = (position(self.audit_wait), position(self.tag_gate)) else {
            return [self.audit_wait, self.tag_gate]
                .into_iter()
                .filter(|name| position(name).is_none())
                .map(|name| self.problem(format!("{} has no step {name:?}", self.publisher)))
                .collect();
        };
        let Some(first) = publisher.iter().position(|step| self.publishes(step)) else {
            return vec![self.problem(format!(
                "{} publishes nothing; the check would pass on nothing",
                self.publisher
            ))];
        };
        let mut problems = Vec::new();
        let wait = &publisher[audit];
        if !wait["uses"]
            .as_str()
            .is_some_and(|uses| uses.contains("/require-job-success@"))
            || wait["with"]["job"] != self.audit_job
        {
            problems.push(self.problem(format!(
                "{:?} does not wait for the {} job",
                self.audit_wait, self.audit_job
            )));
        }
        for tolerance in ["if", "continue-on-error"] {
            if !wait[tolerance].is_null() {
                problems.push(self.problem(format!("the wait for the audit has {tolerance}")));
            }
        }
        // A gate that may fail lets the steps after it publish.
        let tolerates = &publisher[gate]["continue-on-error"];
        if !tolerates.is_null() && *tolerates != Value::Bool(false) {
            problems.push(self.problem(format!(
                "{:?} has continue-on-error: {}",
                self.tag_gate,
                scalar_text(tolerates)
            )));
        }
        if first < audit.max(gate) {
            problems.push(self.problem(format!(
                "{:?} publishes before the last checks",
                name_of(&publisher[first])
            )));
        } else if gate < audit {
            problems.push(self.problem(format!(
                "{:?} reads the remote's tags before the wait for the audit",
                self.tag_gate
            )));
        } else if gate != audit + 1 {
            problems.push(self.problem(format!(
                "{:?} is not the step right after the wait for the audit",
                self.tag_gate
            )));
        }
        match (self.tag_gate_pushes, self.publishes(&publisher[gate])) {
            (true, false) => problems.push(self.problem(format!(
                "{:?} publishes nothing, but the tag gate is the push of the tag",
                self.tag_gate
            ))),
            (false, true) => problems.push(self.problem(format!(
                "{:?} is a check of its own and publishes",
                self.tag_gate
            ))),
            _ => {}
        }
        if !self.tag_gate_pushes {
            problems.extend(self.gate_problems(publisher, gate));
        }
        problems
    }

    /// What is wrong when a step after the tag gate that pushes a tag can run where the gate does
    /// not: its `if` must call no status function (`always()`, `success()`, `failure()`,
    /// `cancelled()`), which would let it run after the gate fails, and must be the gate's, or
    /// require one of the terms the gate's `||` joins, so the gate's holds whenever its own does;
    /// a gate with no `if` runs whenever the push does.
    fn gate_problems(&self, publisher: &[Value], gate: usize) -> Vec<Problem> {
        let gate_if = condition(&publisher[gate]);
        // An expression's spaces do not change it.
        let tight = |text: &str| text.split_whitespace().collect::<String>();
        let unwrapped = |text: &str| {
            let text = text.trim();
            text.strip_prefix("${{")
                .and_then(|inner| inner.strip_suffix("}}"))
                .unwrap_or(text)
                .to_owned()
        };
        let gate_terms: Vec<String> = top_level(&gate_if, "||").into_iter().map(tight).collect();
        publisher[gate + 1..]
            .iter()
            .filter(|step| {
                let script = commands(step["run"].as_str().unwrap_or_default()).join("\n");
                script.contains("refs/tags/")
                    && (GIT_PUSH.is_match(&script) || squeezed(&script).contains("push origin"))
            })
            .filter_map(|step| {
                let push_if = condition(step);
                // GitHub ignores the case of a function's name.
                let lowered = tight(&push_if.to_lowercase());
                let status = ["always()", "success()", "failure()", "cancelled()"]
                    .iter()
                    .any(|function| lowered.contains(function));
                let implied = gate_if.trim().is_empty()
                    || tight(&unwrapped(&gate_if)) == tight(&unwrapped(&push_if))
                    || required(&push_if)
                        .iter()
                        .any(|term| gate_terms.contains(&tight(term)));
                let what = if status {
                    "after it fails"
                } else if !implied {
                    "where it does not run"
                } else {
                    return None;
                };
                Some(self.problem(format!(
                    "{:?} can push the tag {what}, {:?}: if: {:?}",
                    name_of(step),
                    self.tag_gate,
                    push_if
                )))
            })
            .collect()
    }

    fn problem(&self, message: String) -> Problem {
        Problem::at(self.file, message)
    }
}

/// The hand-over of the built binaries, run as the workflow writes it in a [`ScratchRepo`]: the
/// build job's step that records the sha256 of each binary (its `sha256sums` output), then the
/// publisher's step that assembles them in `dist/` from the build's artifact, checked against that
/// record, and from what the project fetched as published. A built binary reads `built ASSET`, a
/// published one `published ASSET`.
///
/// Each step runs as GitHub runs it, from its working directory (`bash -e`, or `bash --noprofile --norc -eo pipefail` for
/// `shell: bash`; any other shell is refused) with `bin/` first on the `PATH` (for a fake `gh` or `docker`), `LC_ALL=C`, a
/// `GITHUB_OUTPUT` of its own, the workflow's `env` values named in `settings` and the caller's
/// environment. Like [`ScratchRepo`], the harness panics when it cannot run a step at all.
#[derive(Clone, Copy, Debug)]
pub struct Assembly<'assembly> {
    /// The workflow, parsed.
    pub workflow: &'assembly Value,
    /// Its jobs.
    pub split: &'assembly ReleaseSplit<'assembly>,
    /// The build job's step that records the digests of `dist/`.
    pub record: &'assembly str,
    /// The publisher's step that assembles the binaries.
    pub assemble: &'assembly str,
    /// Every asset, in the order `checksums.txt` lists them.
    pub assets: &'assembly [&'assembly str],
    /// The workflow's `env` settings the steps read, such as `APP_NAME` and `PLATFORMS`.
    pub settings: &'assembly [&'assembly str],
}

impl Assembly<'_> {
    /// Runs the step `step` of the job `job` in `dir` with `environment`: what it wrote to
    /// `GITHUB_OUTPUT`.
    ///
    /// # Errors
    ///
    /// The step failed, there is no such step with a script, or it names a shell other than bash
    /// (its own, or its job's or the workflow's default): its output, or what is missing.
    ///
    /// # Panics
    ///
    /// bash cannot be started, or a file of the harness cannot be written or read.
    pub fn run_step(
        &self,
        dir: &ScratchRepo,
        job: &str,
        step: &str,
        environment: &[(&str, &str)],
    ) -> Result<String, String> {
        let Some((node, script)) = find(&self.workflow["jobs"][job], step)
            .and_then(|node| Some((node, node["run"].as_str()?)))
        else {
            return Err(format!(
                "the {job} job has no step {step:?} that runs a script"
            ));
        };
        // GitHub's own command lines: bash -e when no shell is named, and this one for bash.
        let shell = [
            &node["shell"],
            &self.workflow["jobs"][job]["defaults"]["run"]["shell"],
            &self.workflow["defaults"]["run"]["shell"],
        ]
        .into_iter()
        .find(|shell| !shell.is_null())
        .map(scalar_text);
        let flags: &[&str] = match shell.as_deref() {
            None => &["-e"],
            Some("bash") => &["--noprofile", "--norc", "-eo", "pipefail"],
            Some(other) => {
                return Err(format!(
                    "the {job} job's step {step:?} runs in the shell {other:?}, which this \
                     harness does not run"
                ));
            }
        };
        // From its working directory, as the scanner finds its scripts.
        let directory = working_directory(self.workflow, &self.workflow["jobs"][job], node)
            .map_err(|written| {
                format!(
                    "the {job} job's step {step:?} runs in the working directory {written:?}, \
                     which this harness cannot place"
                )
            })?;
        let mut exports = String::from("export PATH=\"$PWD/bin:$PATH\" LC_ALL=C\n");
        exports.push_str("export GITHUB_OUTPUT=\"$PWD/github-output\"\n");
        let settings = self.settings.iter().map(|name| {
            let value = &self.workflow["env"][*name];
            let value = if value.is_null() {
                String::new()
            } else {
                scalar_text(value)
            };
            ((*name).to_owned(), value)
        });
        let given = environment
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        exports.extend(
            settings
                .chain(given)
                .map(|(name, value)| format!("export {name}={}\n", quoted(&value))),
        );
        dir.write("github-output", "");
        if !directory.is_empty() {
            // GitHub fails a step whose working directory is missing.
            if !dir.path().join(&directory).is_dir() {
                return Err(format!(
                    "the {job} job's step {step:?} runs in the working directory {directory:?}, \
                     which does not exist"
                ));
            }
            // An absolute path, which CDPATH never redirects.
            let directory = quoted(&dir.path().join(&directory).to_string_lossy());
            exports.push_str(&["cd -- ", &directory, "\n"].concat());
        }
        dir.write("step.sh", &format!("{exports}{script}"));
        let mut arguments = flags.to_vec();
        arguments.push("step.sh");
        let (passed, output) = dir.run(Path::new("bash"), &arguments);
        if passed {
            Ok(dir.read("github-output"))
        } else {
            Err(output)
        }
    }

    /// Writes every asset as built in `dist/`, runs the record step over them and moves them to
    /// `built/`, the artifact the publisher downloads: the digests it recorded.
    ///
    /// # Errors
    ///
    /// The record step failed, left no `dist/` to move, or wrote no single `sha256sums` value.
    ///
    /// # Panics
    ///
    /// The files cannot be written.
    pub fn record(&self, dir: &ScratchRepo) -> Result<String, String> {
        // mv would move dist/ into a built/ already there.
        if dir.path().join("built").exists() {
            return Err("built/ is already there: record runs once in a ScratchRepo".to_owned());
        }
        for asset in self.assets {
            dir.write(&format!("dist/{asset}"), &format!("built {asset}\n"));
        }
        let output = self.run_step(dir, self.split.build, self.record, &[])?;
        let digests = output
            .strip_prefix("sha256sums<<EOF\n")
            .and_then(|text| text.strip_suffix("\nEOF\n"))
            // One value: no second delimiter or heredoc inside it.
            .filter(|text| {
                !text
                    .lines()
                    .any(|line| line == "EOF" || line.contains("<<"))
            })
            .map(str::to_owned)
            .ok_or_else(|| format!("the output is not one sha256sums value: {output:?}"))?;
        // mv would hand over a file as the artifact.
        if !dir.path().join("dist").is_dir() {
            return Err("the record step left no dist/ to hand over: not a directory".to_owned());
        }
        let (moved, error) = dir.run(Path::new("mv"), &["dist", "built"]);
        if !moved {
            return Err(format!(
                "the record step left no dist/ to hand over: {error}"
            ));
        }
        Ok(digests)
    }

    /// Runs the assembling step after a build that ended `build_result` and handed over `digests`
    /// (empty unless it succeeded), with the project's `environment` (what it chose to rebuild,
    /// where the published binaries are).
    ///
    /// # Errors
    ///
    /// The step refused: its output.
    ///
    /// # Panics
    ///
    /// As [`Self::run_step`].
    pub fn assemble(
        &self,
        dir: &ScratchRepo,
        build_result: &str,
        digests: &str,
        environment: &[(&str, &str)],
    ) -> Result<(), String> {
        let mut all = vec![
            ("BUILD_RESULT", build_result),
            ("BUILT", "built"),
            ("BUILT_SHA256SUMS", digests),
        ];
        all.extend_from_slice(environment);
        self.run_step(dir, self.split.publisher, self.assemble, &all)
            .map(drop)
    }

    /// What is wrong with the hand-over of a publisher that assembles from `release-mode`'s plan
    /// (swarm-scheduler-exporter's, bitgauge's and their copies'), run on the project's live
    /// workflow in every state a run can publish from: a fresh release; a recovery that rebuilds
    /// each single asset, whose other published binaries win; and one that rebuilds nothing, after
    /// a build that ended `success`, `failure`, `cancelled` or `skipped`. Each must assemble
    /// ([`Self::dist_problems`]), pass with the published `checksums.txt` it writes and stop with
    /// another (`it needs a human`). A rebuild after a build that did not succeed must be refused
    /// (`which ended '<result>'`), as must a built binary that is not the one the build recorded
    /// or is missing.
    ///
    /// `entries` are the `release-mode` names of the assets, in their order (such as
    /// `swarm-scheduler-exporter@linux/amd64`). The step reads `REBUILD`, `PLAN` (`plan/plan.json`,
    /// beside `published-checksums.txt`), `CHECKSUMS` (`upload` or `verify`) and what
    /// [`Self::assemble`] sets.
    ///
    /// # Panics
    ///
    /// As [`Self::run_step`].
    #[must_use]
    pub fn plan_problems(&self, entries: &[&str]) -> Vec<Problem> {
        let file = self.split.file;
        let count = self.assets.len();
        if count == 0 || entries.len() != count {
            return vec![Problem::at(
                file,
                format!(
                    "{} release-mode entries for {count} assets; the check would pass on nothing",
                    entries.len()
                ),
            )];
        }
        let none: &dyn Fn(&ScratchRepo) = &|_| ();
        let mut problems = self.binding_problems();
        let mut states: Vec<(Vec<usize>, &str)> = vec![((0..count).collect(), "success")];
        states.extend((0..count).map(|one| (vec![one], "success")));
        states.extend(
            ["success", "failure", "cancelled", "skipped"].map(|result| (Vec::new(), result)),
        );
        for (rebuild, result) in &states {
            problems.extend(self.state_problems(entries, rebuild, result));
        }
        problems.extend(self.unbuilt_problems(entries));
        let last = count - 1;
        for result in ["failure", "cancelled", "skipped", ""] {
            let asset = self.assets[last];
            match self.plan_run(entries, &[last], result, None, none) {
                Ok(_) => problems.push(Problem::at(
                    file,
                    format!("{asset} is rebuilt after a build that ended {result:?}"),
                )),
                Err(output) if !output.contains(&format!("which ended '{result}'")) => {
                    problems.push(Problem::at(
                        file,
                        format!("a rebuild of {asset} after a build that ended {result:?} is refused for another reason: {output}"),
                    ));
                }
                Err(_) => {}
            }
        }
        let all: Vec<usize> = (0..count).collect();
        for asset in self.assets {
            let built = format!("built/{asset}");
            let tampers: [(&str, &str, Tamper); 2] = [
                ("another", "is not the one the build job recorded", &|dir| {
                    dir.write(&built, "other\n");
                }),
                ("a missing", "No such file or directory", &|dir| {
                    // A file already gone is as missing.
                    drop(std::fs::remove_file(dir.path().join(&built)));
                }),
            ];
            for (what, wanted, tamper) in tampers {
                match self.plan_run(entries, &all, "success", None, tamper) {
                    Ok(_) => {
                        problems.push(Problem::at(file, format!("{what} built {asset} passes")));
                    }
                    Err(output) if !output.contains(wanted) => problems.push(Problem::at(
                        file,
                        format!("{what} built {asset} is refused for another reason: {output}"),
                    )),
                    Err(_) => {}
                }
            }
        }
        problems
    }

    /// What is wrong with how the digests reach the assembling step: its `BUILT_SHA256SUMS` is the
    /// build's `sha256sums` output, which is the record step's, as [`Self::assemble`] hands them
    /// over.
    fn binding_problems(&self) -> Vec<Problem> {
        let (file, build) = (self.split.file, self.split.build);
        // An expression's spaces do not change it.
        let tight = |value: &Value| {
            if value.is_null() {
                String::new()
            } else {
                scalar_text(value).split_whitespace().collect::<String>()
            }
        };
        let mut problems = Vec::new();
        let wanted = format!("${{{{needs.{build}.outputs.sha256sums}}}}");
        if find(&self.workflow["jobs"][self.split.publisher], self.assemble)
            .is_none_or(|step| tight(&step["env"]["BUILT_SHA256SUMS"]) != wanted)
        {
            problems.push(Problem::at(
                file,
                format!(
                    "{:?} does not read BUILT_SHA256SUMS from {wanted}",
                    self.assemble
                ),
            ));
        }
        let publisher = &self.workflow["jobs"][self.split.publisher];
        let assemble = find(publisher, self.assemble);
        let plan = steps(publisher)
            .iter()
            .find(|step| {
                step["uses"]
                    .as_str()
                    .is_some_and(|uses| uses.contains("/release-mode@"))
            })
            .map(|step| tight(&step["id"]))
            .unwrap_or_default();
        for (variable, output) in [
            ("REBUILD", "rebuild"),
            ("PLAN", "plan-file"),
            ("CHECKSUMS", "checksums"),
        ] {
            let wanted = format!("${{{{steps.{plan}.outputs.{output}}}}}");
            if plan.is_empty()
                || assemble.is_none_or(|step| tight(&step["env"][variable]) != wanted)
            {
                problems.push(Problem::at(
                    file,
                    format!(
                        "{:?} does not read {variable} from the {output} output of release-mode",
                        self.assemble
                    ),
                ));
            }
        }
        let reads = assemble
            .map(|step| tight(&step["env"]["BUILT"]))
            .unwrap_or_default();
        let downloaded = find(publisher, self.split.download)
            .map(|step| tight(&step["with"]["path"]))
            .unwrap_or_default();
        if reads.is_empty() || reads != downloaded {
            problems.push(Problem::at(
                file,
                format!(
                    "{:?} does not download to the BUILT {:?} reads",
                    self.split.download, self.assemble
                ),
            ));
        }
        let id = find(&self.workflow["jobs"][build], self.record)
            .map(|step| tight(&step["id"]))
            .unwrap_or_default();
        let wanted = format!("${{{{steps.{id}.outputs.sha256sums}}}}");
        if id.is_empty() || tight(&self.workflow["jobs"][build]["outputs"]["sha256sums"]) != wanted
        {
            problems.push(Problem::at(
                file,
                format!(
                    "{build} does not export the sha256sums output of {:?}",
                    self.record
                ),
            ));
        }
        problems
    }

    /// What is wrong with a recovery that rebuilds nothing, whose run downloads no artifact: with
    /// no `built/`, after a build that ended any way, it must assemble the published binaries.
    fn unbuilt_problems(&self, entries: &[&str]) -> Vec<Problem> {
        let file = self.split.file;
        let unbuilt: &dyn Fn(&ScratchRepo) = &|dir| {
            drop(std::fs::remove_dir_all(dir.path().join("built")));
        };
        let mut problems = Vec::new();
        for result in ["success", "failure", "cancelled", "skipped"] {
            let state =
                format!("rebuilding nothing after a build that ended {result:?}, with no built/");
            let dir = match self.plan_run(entries, &[], result, None, unbuilt) {
                Ok(dir) => dir,
                Err(output) => {
                    problems.push(Problem::at(file, format!("{state}: refused: {output}")));
                    continue;
                }
            };
            problems.extend(
                self.dist_problems(&dir, &[])
                    .into_iter()
                    .map(|problem| Problem::at(file, format!("{state}: {problem}"))),
            );
            let checksums =
                std::fs::read_to_string(dir.path().join("dist/checksums.txt")).unwrap_or_default();
            if let Err(output) = self.plan_run(entries, &[], result, Some(&checksums), unbuilt) {
                problems.push(Problem::at(
                    file,
                    format!(
                        "{state}: the published checksums.txt that matches is refused: {output}"
                    ),
                ));
            }
            match self.plan_run(entries, &[], result, Some(&reordered(&checksums)), unbuilt) {
                Ok(_) => problems.push(Problem::at(
                    file,
                    format!("{state}: a published checksums.txt that differs passes"),
                )),
                Err(output) if !output.contains("it needs a human") => problems.push(Problem::at(
                    file,
                    format!("{state}: a published checksums.txt that differs is refused for another reason: {output}"),
                )),
                Err(_) => {}
            }
        }
        problems
    }

    /// What is wrong with the hand-over of a run that rebuilds the assets at `rebuild` after a
    /// build that ended `result`: it must assemble, pass with the published `checksums.txt` it
    /// writes, assembling the same, and stop with another.
    fn state_problems(&self, entries: &[&str], rebuild: &[usize], result: &str) -> Vec<Problem> {
        let file = self.split.file;
        let none: &dyn Fn(&ScratchRepo) = &|_| ();
        let mut problems = Vec::new();
        let from_build: Vec<&str> = rebuild.iter().map(|at| self.assets[*at]).collect();
        let state = format!("rebuilding {from_build:?} after a build that ended {result:?}");
        let dir = match self.plan_run(entries, rebuild, result, None, none) {
            Ok(dir) => dir,
            Err(output) => {
                problems.push(Problem::at(file, format!("{state}: refused: {output}")));
                return problems;
            }
        };
        for problem in self.dist_problems(&dir, &from_build) {
            problems.push(Problem::at(file, format!("{state}: {problem}")));
        }
        let checksums =
            std::fs::read_to_string(dir.path().join("dist/checksums.txt")).unwrap_or_default();
        match self.plan_run(entries, rebuild, result, Some(&checksums), none) {
            Ok(verified) => {
                for problem in self.dist_problems(&verified, &from_build) {
                    problems.push(Problem::at(
                        file,
                        format!("{state}, verifying the published checksums.txt: {problem}"),
                    ));
                }
            }
            Err(output) => problems.push(Problem::at(
                file,
                format!("{state}: the published checksums.txt that matches is refused: {output}"),
            )),
        }
        match self.plan_run(entries, rebuild, result, Some(&reordered(&checksums)), none) {
            Ok(_) => problems.push(Problem::at(
                file,
                format!("{state}: a published checksums.txt that differs passes"),
            )),
            Err(output) if !output.contains("it needs a human") => problems.push(Problem::at(
                file,
                format!("{state}: a published checksums.txt that differs is refused for another reason: {output}"),
            )),
            Err(_) => {}
        }
        problems
    }

    /// Runs the hand-over of the assets at `rebuild` from the build, every other from the plan,
    /// after a build that ended `result` and `tamper` changed the built files, with a published
    /// `checksums.txt` to verify when there is one.
    fn plan_run(
        &self,
        entries: &[&str],
        rebuild: &[usize],
        result: &str,
        checksums: Option<&str>,
        tamper: &dyn Fn(&ScratchRepo),
    ) -> Result<ScratchRepo, String> {
        let dir = ScratchRepo::new();
        // The built binaries are there however the build ended, as an earlier attempt's could
        // be; its digests only when it succeeded.
        let digests = self
            .record(&dir)
            .map_err(|output| format!("the record step failed: {output}"))?;
        let digests = if result == "success" {
            digests
        } else {
            String::new()
        };
        tamper(&dir);
        let binaries: Vec<Value> = self
            .assets
            .iter()
            .enumerate()
            .map(|(at, asset)| {
                let built = rebuild.contains(&at);
                if !built {
                    dir.write(&format!("plan/{at}"), &format!("published {asset}\n"));
                }
                serde_json::json!({
                    "asset": asset,
                    "source": if built { "rebuild" } else { "asset" },
                    "file": format!("plan/{at}"),
                })
            })
            .collect();
        dir.write(
            "plan/plan.json",
            &serde_json::json!({ "binaries": binaries }).to_string(),
        );
        if let Some(checksums) = checksums {
            dir.write("plan/published-checksums.txt", checksums);
        }
        let names: Vec<&str> = rebuild.iter().map(|at| entries[*at]).collect();
        let names = names.join(" ");
        let environment = [
            ("REBUILD", names.as_str()),
            ("PLAN", "plan/plan.json"),
            (
                "CHECKSUMS",
                if checksums.is_some() {
                    "verify"
                } else {
                    "upload"
                },
            ),
        ];
        self.assemble(&dir, result, &digests, &environment)
            .map(|()| dir)
    }

    /// What is wrong with `dist/` in `dir` once assembled: each asset of `from_build` reads as
    /// built and every other as published, each is executable, and `checksums.txt` is their
    /// `sha256sum` in the assets' order.
    ///
    /// # Panics
    ///
    /// bash cannot be started.
    #[must_use]
    pub fn dist_problems(&self, dir: &ScratchRepo, from_build: &[&str]) -> Vec<Problem> {
        let mut problems = Vec::new();
        for asset in self.assets {
            let path = format!("dist/{asset}");
            let source = if from_build.contains(asset) {
                "built"
            } else {
                "published"
            };
            let wanted = format!("{source} {asset}\n");
            match std::fs::read_to_string(dir.path().join(&path)) {
                Ok(text) if text == wanted => {}
                Ok(text) => {
                    problems.push(Problem::at(
                        &path,
                        format!("reads {text:?}, want {wanted:?}"),
                    ));
                }
                Err(error) => problems.push(Problem::at(&path, format!("read: {error}"))),
            }
            if let Ok(metadata) = std::fs::metadata(dir.path().join(&path)) {
                let mode = metadata.permissions().mode() & 0o777;
                if mode != 0o755 {
                    problems.push(Problem::at(&path, format!("has mode {mode:o}, want 755")));
                }
            }
        }
        // Each asset an argument of its own, whatever it holds.
        // ./dist, which CDPATH never redirects.
        let mut arguments = vec!["-c", "cd -- ./dist && sha256sum -- \"$@\"", "bash"];
        arguments.extend_from_slice(self.assets);
        let (passed, checksums) = dir.run(Path::new("bash"), &arguments);
        let written =
            std::fs::read_to_string(dir.path().join("dist/checksums.txt")).unwrap_or_default();
        if !passed || written != checksums {
            problems.push(Problem::at(
                "dist/checksums.txt",
                format!("reads {written:?}, want {checksums:?}"),
            ));
        }
        problems
    }
}

/// `checksums` in another order, or another list when it holds one line: a valid list that is
/// not the one written.
fn reordered(checksums: &str) -> String {
    let lines: Vec<&str> = checksums.lines().rev().collect();
    if lines.len() < 2 {
        return "0  another\n".to_owned();
    }
    lines.join("\n") + "\n"
}

/// A change of the files a step finds.
type Tamper<'tamper> = &'tamper dyn Fn(&ScratchRepo);

/// `text` with each run of whitespace one space, as a command and a configured command compare.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A value as one single-quoted shell word.
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn steps(job: &Value) -> &[Value] {
    job["steps"].as_array().map_or(&[], Vec::as_slice)
}

fn name_of(step: &Value) -> &str {
    step["name"].as_str().unwrap_or("a step with no name")
}

/// The step `name` of `job`.
fn find<'job>(job: &'job Value, name: &str) -> Option<&'job Value> {
    steps(job).iter().find(|step| name_of(step) == name)
}

/// The `if:` of a job or a step as text, empty when it has none.
fn condition(node: &Value) -> String {
    if node["if"].is_null() {
        String::new()
    } else {
        scalar_text(&node["if"])
    }
}

/// Whether `job` of `workflow` holds anything worth stealing: a token that can write or mint an
/// identity (its own permissions, else the workflow's, else a default that may be either), an
/// environment, or a secret. The jobs [`ReleaseSplit::build_step_problems`] scans, for a project
/// that also reads the repository scripts they run ([`repository_scripts`]).
#[must_use]
pub fn privileged(workflow: &Value, job: &Value) -> bool {
    let permissions = match (&job["permissions"], &workflow["permissions"]) {
        (Value::Null, inherited) => inherited,
        (own, _) => own,
    };
    let writes = match permissions {
        Value::Object(scopes) => scopes.values().any(|access| access == "write"),
        Value::String(all) => all != "read-all",
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => true,
    };
    writes || !job["environment"].is_null() || holds_a_secret(workflow, job)
}

/// Whether a secret reaches `job` of `workflow`: one its own text or the workflow's `env` names,
/// or the ones it passes to a reusable workflow. The read-only token a step gets by itself is none.
fn holds_a_secret(workflow: &Value, job: &Value) -> bool {
    !job["secrets"].is_null() || names_secrets(job) || names_secrets(&workflow["env"])
}

/// Whether an expression anywhere in `node` reads the `secrets` context, whole or in part; GitHub
/// ignores the case of a context's name.
fn names_secrets(node: &Value) -> bool {
    static SECRETS: LazyLock<Regex> =
        LazyLock::new(|| regex(r"(?is)\$\{\{(?:[^}]|\}[^}])*?\bsecrets\b"));
    match node {
        Value::Object(map) => map.values().any(names_secrets),
        Value::Array(items) => items.iter().any(names_secrets),
        Value::String(text) => SECRETS.is_match(text),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// The repository scripts (`scripts/<path>.sh`) the commands of a shell `script` run, comments
/// left out: what a project reads and passes to [`ReleaseSplit::script_problems`], since the
/// workflow alone does not show what they run.
#[must_use]
pub fn repository_scripts(script: &str) -> BTreeSet<String> {
    script_references(script)
        .into_iter()
        .map(|(_, script)| script)
        .collect()
}

/// The repository scripts the commands of a shell `script` run, each with whether a variable's
/// directory roots it (`$repo_root/scripts/x.sh`) rather than the working directory.
fn script_references(script: &str) -> BTreeSet<(bool, String)> {
    // At the start of a word, after a quote, `./` or a variable's directory, never inside another
    // directory such as `deployments/scripts/`.
    static SCRIPT: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"(?:^|[\s"'])(\./|\$\w+/|\$\{\w+\}/)?(scripts/[\w./-]+\.sh)\b"#));
    SCRIPT
        .captures_iter(&commands(script).join("\n"))
        .filter_map(|found| {
            let rooted = found.get(1).is_some_and(|prefix| prefix.as_str() != "./");
            Some((rooted, found.get(2)?.as_str().to_owned()))
        })
        .collect()
}

/// The repository scripts the commands of a shell `script` run under an expression's directory
/// (`${{ github.workspace }}/scripts/x.sh`), which no one can place here.
fn expression_scripts(script: &str) -> BTreeSet<String> {
    static SCRIPT: LazyLock<Regex> =
        LazyLock::new(|| regex(r"\$\{\{[^}]*\}\}/(scripts/[\w./-]+\.sh)\b"));
    SCRIPT
        .captures_iter(&commands(script).join("\n"))
        .filter_map(|found| Some(found.get(1)?.as_str().to_owned()))
        .collect()
}

/// The directory `step` of `job` runs its script in, from the repository root and ending in `/`
/// (empty for the root): its own `working-directory`, else its job's `defaults.run`, else the
/// workflow's. `Err` with the directory as written when this check cannot place it: an
/// expression, an absolute path or one that leaves the repository.
fn working_directory(workflow: &Value, job: &Value, step: &Value) -> Result<String, String> {
    let Some(written) = [
        &step["working-directory"],
        &job["defaults"]["run"]["working-directory"],
        &workflow["defaults"]["run"]["working-directory"],
    ]
    .into_iter()
    .find(|directory| !directory.is_null()) else {
        return Ok(String::new());
    };
    let written = scalar_text(written);
    if written.contains("${{") || written.starts_with('/') {
        return Err(written);
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in written.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(written);
                }
            }
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        Ok(String::new())
    } else {
        Ok(parts.join("/") + "/")
    }
}

/// The commands of a shell `script`, one per line: the comments dropped, and each line that ends
/// in a backslash joined to the next, as [`ReleaseSplit::script_problems`] reads them.
#[must_use]
pub fn commands(script: &str) -> Vec<String> {
    let code: Vec<&str> = script
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    // Bash drops a backslash-newline, joining the words around it.
    code.join("\n")
        .replace("\\\n", "")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Whether the docker command `rest` starts with builds the target that COPYs the binaries, and no
/// other: the one `--target` up to the end of the line is its own.
fn copies_only(rest: &str) -> bool {
    let own = rest.split([';', '&', '|', ')', '`']).next().unwrap_or(rest);
    own.contains(&format!("--target {COPYING_TARGET} ")) && rest.matches("--target").count() == 1
}

/// The parts of the GitHub expression `condition` (its `${{ }}` wrapper removed) joined by
/// `operator` outside parentheses and quotes.
fn top_level<'condition>(condition: &'condition str, operator: &str) -> Vec<&'condition str> {
    let expression = condition.trim();
    let expression = expression
        .strip_prefix("${{")
        .and_then(|inner| inner.strip_suffix("}}"))
        .unwrap_or(expression);
    let mut parts = Vec::new();
    let (mut depth, mut quoted, mut start) = (0_i32, false, 0);
    for (at, character) in expression.char_indices() {
        match character {
            '\'' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            _ if !quoted && depth == 0 && expression[at..].starts_with(operator) && at >= start => {
                parts.push(expression[start..at].trim());
                start = at + operator.len();
            }
            _ => {}
        }
    }
    parts.push(expression[start..].trim());
    parts
}

/// The terms `condition` requires all of: none when a top-level `||` lets it pass without them.
fn required(condition: &str) -> Vec<&str> {
    if top_level(condition, "||").len() > 1 {
        return Vec::new();
    }
    top_level(condition, "&&")
}

#[cfg(test)]
mod tests;
