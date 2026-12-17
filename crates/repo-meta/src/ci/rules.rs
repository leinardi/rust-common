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

//! The rules file of gh-composite-actions' `ci-changes`, read as the action reads it, so a path no
//! rule knows or a rule that hides a dependency input is found before a pull request meets it.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use crate::{Problem, regex};

/// An output of `ci-changes`: what a changed path can need.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Output {
    /// The build and test jobs.
    Code,
    /// The dependency audit.
    Deps,
    /// The jobs kept for heavier changes, such as image builds.
    Heavy,
}

impl fmt::Display for Output {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Code => "code",
            Self::Deps => "deps",
            Self::Heavy => "heavy",
        })
    }
}

/// A comment or a blank line.
static IGNORED: LazyLock<Regex> = LazyLock::new(|| regex(r"^[ \t]*(#.*)?$"));
/// `<outputs> <glob>`, with the characters the action accepts.
static RULE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^([a-z,]+)[ \t]+([A-Za-z0-9._/@+*-](?:[A-Za-z0-9._/@+* -]*[A-Za-z0-9._/@+*-])?)$")
});
/// The files that decide what cargo-deny reports: the graph, its policies, the make targets that run
/// it and the toolchain that reads the graph.
static DENY_INPUT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?s)^(Makefile|\.?deny[^/]*\.toml|rust-toolchain(\.toml)?|\.mk/.*|(.*/)?\.cargo/.*|scripts/bootstrap-mk-common\.sh|(.*/)?Cargo\.(toml|lock))$",
    )
});

#[derive(Clone, Debug)]
struct Rule {
    outputs: Vec<Output>,
    glob: Regex,
}

/// A parsed rules file.
#[derive(Clone, Debug)]
pub struct ChangeRules {
    file: String,
    rules: Vec<Rule>,
}

impl ChangeRules {
    /// Parses the rules file `file`, whose text is `content`.
    ///
    /// # Errors
    ///
    /// The action would refuse it, and so run every check: a line that is no rule, an unknown
    /// output, a glob that matches every path, or no rule at all.
    pub fn parse(file: &str, content: &str) -> Result<Self, Problem> {
        let mut rules = Vec::new();
        for (index, line) in content.split('\n').enumerate() {
            if IGNORED.is_match(line) {
                continue;
            }
            let refused =
                |why: &str| Problem::at(file, format!("line {} {why}: {line:?}", index + 1));
            let parts = RULE
                .captures(line)
                .ok_or_else(|| refused("is not `<outputs> <glob>`"))?;
            if parts[2].chars().all(|character| character == '*') {
                return Err(refused("matches every path"));
            }
            let outputs = if &parts[1] == "none" {
                Vec::new()
            } else {
                parts[1]
                    .split(',')
                    .map(|name| match name {
                        "code" => Ok(Output::Code),
                        "deps" => Ok(Output::Deps),
                        "heavy" => Ok(Output::Heavy),
                        _ => Err(refused("names an unknown output")),
                    })
                    .collect::<Result<_, _>>()?
            };
            let glob = regex::escape(&parts[2]).replace(r"\*", ".*");
            let glob = Regex::new(&format!("(?s)^{glob}$"))
                .map_err(|_| refused("holds a glob too large to compile"))?;
            rules.push(Rule { outputs, glob });
        }
        if rules.is_empty() {
            return Err(Problem::at(file, "has no rule"));
        }
        Ok(Self {
            file: file.to_owned(),
            rules,
        })
    }

    /// What a change to `path` needs, by the first rule that matches it; `None` when none does, on
    /// which the action runs every check.
    #[must_use]
    pub fn outputs(&self, path: &str) -> Option<&[Output]> {
        self.rules
            .iter()
            .find(|rule| rule.glob.is_match(path))
            .map(|rule| rule.outputs.as_slice())
    }

    /// Everything wrong with the rules for the `tracked` files of a repository: a file no rule
    /// matches, which would make every pull request that touches it run everything without saying
    /// the rules are out of date; a dependency input whose change would not run the audit; and Rust
    /// code or a dependency input whose change would not run the build and test jobs. An output no
    /// rule names is always on, so nothing is asked of it. No tracked file is a problem too.
    ///
    /// The dependency inputs are cargo-deny's (the manifests, the lock file, every `deny*.toml`, the
    /// make files, the toolchain) and `audit_inputs`: the paths this repository's audit reads
    /// besides, such as npm's lock file and the workflow that runs the audit. One that is not
    /// tracked is a problem.
    #[must_use]
    pub fn problems(&self, tracked: &[String], audit_inputs: &[&str]) -> Vec<Problem> {
        if tracked.is_empty() {
            return vec![Problem::at(
                &self.file,
                "no tracked file to judge; the check would pass on nothing",
            )];
        }
        let named = |output: Output| self.rules.iter().any(|rule| rule.outputs.contains(&output));
        let mut problems: Vec<Problem> = audit_inputs
            .iter()
            .filter(|input| !tracked.iter().any(|path| path == *input))
            .map(|input| {
                Problem::at(
                    &self.file,
                    format!("the audit input {input:?} is no tracked file"),
                )
            })
            .collect();
        for path in tracked {
            let Some(outputs) = self.outputs(path) else {
                problems.push(Problem::at(&self.file, format!("no rule matches {path:?}")));
                continue;
            };
            let audit_input = DENY_INPUT.is_match(path) || audit_inputs.contains(&path.as_str());
            let mut needed = Vec::new();
            if audit_input {
                needed.push(Output::Deps);
            }
            if audit_input || path.strip_suffix(".rs").is_some() {
                needed.push(Output::Code);
            }
            for output in needed {
                if named(output) && !outputs.contains(&output) {
                    problems.push(Problem::at(
                        &self.file,
                        format!("a change to {path:?} does not need {output}"),
                    ));
                }
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests;
