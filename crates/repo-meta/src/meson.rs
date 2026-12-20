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

use crate::ci::{certain_commands, runs_elsewhere};
use crate::yaml::{Value, jobs, scalar_text};
use crate::{Problem, regex};

/// The action that builds a Flatpak and, with `run-tests: true`, runs its modules' tests.
const FLATPAK_BUILDER: &str = "flatpak/flatpak-github-actions/flatpak-builder";

/// The root manifest, as a `meson.build` names it.
const ROOT_MANIFEST: &str = "meson.project_source_root()/'Cargo.toml'";
/// The options of `cargo test` that choose neither the packages nor the tests.
const NEUTRAL_OPTIONS: [&str; 5] = [
    "--locked",
    "--offline",
    "--frozen",
    "--all-features",
    "--release",
];

/// A Meson variable.
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| regex(r"^[A-Za-z_]\w*$"));
/// A variable set for one command, before it.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"^[A-Za-z_]\w*="));
/// Cargo itself, as Meson finds it.
static FINDS_CARGO: LazyLock<Regex> = LazyLock::new(|| regex(r"^find_program\(\s*'cargo'\s*[,)]"));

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
                        "has no cargo-test, always registered, naming its packages with -p",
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
/// arguments narrow the run, as a job's `cargo test` line, and none for a test inside an `if` or a
/// `foreach`, which may never be registered. A variable among the arguments must be a list of the same
/// file, every value of which is a lock or profile option or names the root manifest. The test runs
/// `find_program('cargo')`, or the variable `cargo` the project's root file sets to it, and has no
/// `workdir`, nor `kwargs`, which could hold one.
#[must_use]
pub fn meson_packages(meson_build: &str) -> BTreeSet<String> {
    let code = without_comments(meson_build);
    let statements = statements(&code);
    statements
        .iter()
        .filter(|(depth, _)| *depth == 0)
        .filter_map(|(_, statement)| call(statement, "test"))
        .find(|arguments| arguments.first().copied().and_then(literal) == Some("cargo-test"))
        .and_then(|arguments| {
            if !is_cargo(arguments.get(1)?, &statements)
                || arguments.iter().any(|argument| {
                    ["workdir", "kwargs"]
                        .iter()
                        .any(|name| keyword(argument, name).is_some())
                })
            {
                return None;
            }
            let list = arguments
                .iter()
                .find_map(|element| keyword(element, "args"))?;
            tested_packages(&cargo_words(list, &statements)?.join(" "))
        })
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// Whether `program` is cargo: found in place, or the variable `cargo`, which no value the file gives
/// it makes another program.
fn is_cargo(program: &str, statements: &[(usize, &str)]) -> bool {
    FINDS_CARGO.is_match(program)
        || (program == "cargo"
            && values(program, statements)
                .is_some_and(|values| values.iter().all(|value| FINDS_CARGO.is_match(value))))
}

/// Every value the file assigns to the variable `name`; `None` when it may get one another way, from
/// `set_variable` or as the variable of a `foreach`.
fn values<'code>(name: &str, statements: &[(usize, &'code str)]) -> Option<Vec<&'code str>> {
    let mut values = Vec::new();
    for (_, statement) in statements {
        if let Some(arguments) = call(statement, "set_variable") {
            let target = arguments.first().copied().and_then(literal);
            if target.is_none_or(|target| target == name) {
                return None;
            }
        }
        if let Some((names, _)) = statement
            .strip_prefix("foreach ")
            .and_then(|head| head.split_once(':'))
            && names.split(',').any(|variable| variable.trim() == name)
        {
            return None;
        }
        values.extend(statement.strip_prefix(name).and_then(|rest| {
            let rest = rest.trim_start();
            rest.strip_prefix("+=")
                .or_else(|| {
                    rest.strip_prefix('=')
                        .filter(|value| !value.starts_with('='))
                })
                .map(str::trim)
        }));
    }
    Some(values)
}

/// The words of the `cargo` command whose arguments are the Meson list `list`; `None` when one of
/// them is neither a text nor a variable that changes nothing the test covers, or is a variable where
/// `-p` wants its package.
fn cargo_words(list: &str, statements: &[(usize, &str)]) -> Option<Vec<String>> {
    let mut words = vec!["cargo".to_owned()];
    for element in list_elements(list)? {
        if let Some(text) = literal(element) {
            words.push(text.to_owned());
        } else if matches!(words.last().map(String::as_str), Some("-p" | "--package"))
            || !is_neutral(element, statements)
        {
            return None;
        }
    }
    Some(words)
}

/// Whether the variable `name` holds only options that leave the packages and the tests alone, in
/// every assignment of the file.
fn is_neutral(name: &str, statements: &[(usize, &str)]) -> bool {
    if !VARIABLE.is_match(name) {
        return false;
    }
    let Some(values) = values(name, statements).filter(|values| !values.is_empty()) else {
        return false;
    };
    values.into_iter().all(|value| {
        let Some(elements) = list_elements(value) else {
            return false;
        };
        let mut elements = elements.into_iter();
        while let Some(element) = elements.next() {
            let neutral = match literal(element) {
                Some("--manifest-path") => elements.next().is_some_and(|path| {
                    path.split_whitespace().collect::<String>() == ROOT_MANIFEST
                }),
                Some(option) => NEUTRAL_OPTIONS.contains(&option),
                None => false,
            };
            if !neutral {
                return false;
            }
        }
        true
    })
}

/// Where the Meson string that opens `text` ends: `'one line'`, with its escapes, or `'''several'''`.
fn string_end(text: &str) -> usize {
    if let Some(body) = text.strip_prefix("'''") {
        return body.find("'''").map_or(text.len(), |end| end + 6);
    }
    let mut escaped = false;
    for (index, character) in text.char_indices().skip(1) {
        match character {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '\'' => return index + 1,
            _ => {}
        }
    }
    text.len()
}

/// A `meson.build` without its comments; a `#` inside a string is none.
pub(crate) fn without_comments(text: &str) -> String {
    let mut code = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\'', '#']) {
        code.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = if rest.starts_with('#') {
            rest.find('\n').unwrap_or(rest.len())
        } else {
            let end = string_end(rest);
            code.push_str(&rest[..end]);
            end
        };
        rest = &rest[end..];
    }
    code + rest
}

/// `code` cut at every `separator` outside its strings and brackets, trimmed, without the empty
/// parts.
fn split_outside(code: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let (mut start, mut at) = (0, 0);
    while let Some(character) = code[at..].chars().next() {
        match character {
            '\'' => {
                at += string_end(&code[at..]);
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if character == separator && depth == 0 => {
                parts.push(&code[start..at]);
                start = at + character.len_utf8();
            }
            _ => {}
        }
        at += character.len_utf8();
    }
    parts.push(&code[start..]);
    parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect()
}

/// The statements of a `meson.build` without comments, each with the number of `if` and `foreach`
/// blocks around it.
pub(crate) fn statements(code: &str) -> Vec<(usize, &str)> {
    let mut depth = 0_usize;
    split_outside(code, '\n')
        .into_iter()
        .map(|statement| {
            let word = statement
                .split(|end: char| !end.is_alphanumeric() && end != '_')
                .next()
                .unwrap_or_default();
            if matches!(word, "endif" | "endforeach") {
                depth = depth.saturating_sub(1);
            }
            let around = depth;
            if matches!(word, "if" | "foreach") {
                depth += 1;
            }
            (around, statement)
        })
        .collect()
}

/// The arguments of `statement` when it is a call of `function`.
pub(crate) fn call<'code>(statement: &'code str, function: &str) -> Option<Vec<&'code str>> {
    let arguments = statement
        .strip_prefix(function)?
        .trim_start()
        .strip_prefix('(')?
        .strip_suffix(')')?;
    Some(split_outside(arguments, ','))
}

/// The value of `argument` when it is the keyword argument `name`.
pub(crate) fn keyword<'code>(argument: &'code str, name: &str) -> Option<&'code str> {
    let value = argument.strip_prefix(name)?.trim_start();
    value.strip_prefix(':').map(str::trim)
}

/// The text of a Meson expression that is one plain string.
pub(crate) fn literal(expression: &str) -> Option<&str> {
    let text = expression.strip_prefix('\'')?.strip_suffix('\'')?;
    (!text.contains(['\'', '\\'])).then_some(text)
}

/// The elements of a Meson expression that is one list.
fn list_elements(expression: &str) -> Option<Vec<&str>> {
    let inside = expression.trim().strip_prefix('[')?.strip_suffix(']')?;
    Some(split_outside(inside, ','))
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
    let written = workflow.get("jobs").and_then(|jobs| jobs.get(job));
    if written.is_some_and(|job| runs_elsewhere(workflow, job)) {
        return BTreeSet::new();
    }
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
            option if NEUTRAL_OPTIONS.contains(&option) => {}
            _ => packages.push(word.strip_prefix("--package=")?.to_owned()),
        }
    }
    Some(packages)
}

#[cfg(test)]
mod tests;
