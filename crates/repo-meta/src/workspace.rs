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

//! The workspace's lint set reaches every member: the root manifest declares
//! `[workspace.lints.rust]` and `[workspace.lints.clippy]`, and every member is listed explicitly
//! and declares `[lints] workspace = true` (`[lints]` is not inherited, so a member that forgets
//! it builds and passes clippy with the default lints, silently).
//!
//! Extracted from swarm-device-access/meta/tests/workspace_lints.rs at 8b4ab3a3e417 (the checks as
//! functions of the manifests) and `bitgauge/meta/tests/lint_inheritance.rs` at 600fc3905200 (a `.`
//! member and the expected member list).

use std::collections::BTreeSet;
use std::path::{Component, Path};

use toml::{Table, Value};

use crate::{Problem, Repo};

fn parse(file: &str, text: &str) -> Result<Table, Problem> {
    text.parse::<Table>()
        .map_err(|error| Problem::at(file, format!("parse: {error}")))
}

fn read_manifest(repo: &Repo, file: &str) -> Result<Table, Problem> {
    parse(file, &repo.try_read(file)?)
}

/// The manifest of a member: `Cargo.toml` for `.`, `<member>/Cargo.toml` otherwise.
#[must_use]
pub fn member_manifest(member: &str) -> String {
    if member == "." {
        "Cargo.toml".to_owned()
    } else {
        format!("{member}/Cargo.toml")
    }
}

/// The `[workspace] members` of a root manifest, as written.
///
/// # Errors
///
/// It lists no members, or a member is not a string.
pub fn members(root: &Table) -> Result<Vec<String>, Problem> {
    let members = root
        .get("workspace")
        .and_then(|workspace| workspace.get("members"))
        .and_then(Value::as_array)
        .ok_or_else(|| Problem::new("the root Cargo.toml lists no [workspace] members"))?;
    if members.is_empty() {
        return Err(Problem::new("the workspace lists no members"));
    }
    members
        .iter()
        .map(|member| {
            member.as_str().map(str::to_owned).ok_or_else(|| {
                Problem::new(format!("workspace member {member} is not a path string"))
            })
        })
        .collect()
}

/// The package names of the workspace whose root manifest is `repo`'s `Cargo.toml`. A second workspace
/// of a repository, such as a `meta/` the application's excludes, has its own `Repo` at its directory.
///
/// # Errors
///
/// The members cannot be listed, one is a glob, or its manifest cannot be read or names no package; or
/// a member depends by path on a package of the repository that is neither listed nor excluded, which
/// Cargo makes a member on its own.
pub fn packages(repo: &Repo) -> Result<BTreeSet<String>, Problem> {
    let root = read_manifest(repo, "Cargo.toml")?;
    let mut members = members(&root)?;
    // Cargo counts the root's own package, listed or not.
    if root.contains_key("package") && !members.iter().any(|member| member == ".") {
        members.push(".".to_owned());
    }
    let workspace_paths = |key: &str| -> Vec<String> {
        root.get("workspace")
            .and_then(|workspace| workspace.get(key))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|path| resolved(".", path))
            .collect()
    };
    let (written, excluded) = (workspace_paths("members"), workspace_paths("exclude"));
    // Cargo excludes nothing inside a member the workspace lists.
    let is_excluded = |directory: &str| {
        let inside = |paths: &[String]| {
            paths
                .iter()
                .any(|path| path == "." || Path::new(directory).starts_with(path))
        };
        inside(&excluded) && !inside(&written)
    };
    let listed: BTreeSet<String> = members
        .iter()
        .filter_map(|member| resolved(".", member))
        .collect();
    members
        .iter()
        .map(|member| {
            let file = member_manifest(member);
            if member.contains('*') {
                return Err(Problem::new(format!(
                    "member {member:?} is a glob; list members explicitly"
                )));
            }
            if resolved(".", member).is_none() {
                return Err(Problem::new(format!(
                    "member {member:?} is outside the workspace"
                )));
            }
            let manifest = read_manifest(repo, &file)?;
            for (from, path) in dependency_paths(&manifest, member, &root) {
                if let Some(implicit) = resolved(from, path)
                    && !listed.contains(&implicit)
                    && !is_excluded(&implicit)
                {
                    return Err(Problem::at(
                        file,
                        format!(
                            "depends on {path}, which Cargo makes a member; list it in members"
                        ),
                    ));
                }
            }
            manifest
                .get("package")
                .and_then(|package| package.get("name"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Problem::at(file, "names no package"))
        })
        .collect()
}

/// The `path` of every dependency in the manifest of `member`, of any kind and for any target, with
/// the directory it starts from: the root for a dependency the member inherits from the workspace.
fn dependency_paths<'manifest>(
    manifest: &'manifest Table,
    member: &'manifest str,
    root: &'manifest Table,
) -> Vec<(&'manifest str, &'manifest str)> {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let targets = manifest
        .get("target")
        .and_then(Value::as_table)
        .into_iter()
        .flat_map(Table::values)
        .filter_map(Value::as_table);
    [manifest]
        .into_iter()
        .chain(targets)
        .flat_map(|table| KINDS.iter().filter_map(|kind| table.get(*kind)?.as_table()))
        .flatten()
        .filter_map(|(name, dependency)| {
            if dependency.get("workspace").and_then(Value::as_bool) == Some(true) {
                let shared = root.get("workspace")?.get("dependencies")?.get(name)?;
                return Some((".", shared.get("path")?.as_str()?));
            }
            Some((member, dependency.get("path")?.as_str()?))
        })
        .collect()
}

/// The directory `path` names from the directory `from` of the repository, `.` for its root; `None`
/// when it is outside.
fn resolved(from: &str, path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in Path::new(from).join(path).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) => parts.push(name.to_str()?.to_owned()),
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    })
}

/// What differs between the `[workspace.lints]` of two root manifests, `root` and `copy` (each a file
/// and its table), a section per problem: for a second workspace, which cannot inherit the first
/// one's.
#[must_use]
pub fn lint_copy_problems(root: (&str, &Table), copy: (&str, &Table)) -> Vec<Problem> {
    let sections = |manifest: &Table| {
        manifest
            .get("workspace")
            .and_then(|workspace| workspace.get("lints"))
            .and_then(Value::as_table)
            .cloned()
            .unwrap_or_default()
    };
    let (ours, theirs) = (sections(root.1), sections(copy.1));
    if ours.is_empty() {
        return vec![Problem::at(root.0, "has no [workspace.lints] to compare")];
    }
    let names: BTreeSet<&String> = ours.keys().chain(theirs.keys()).collect();
    names
        .into_iter()
        .filter(|name| ours.get(*name) != theirs.get(*name))
        .map(|name| {
            Problem::at(
                copy.0,
                format!("[workspace.lints.{name}] is not the one of {}", root.0),
            )
        })
        .collect()
}

/// Checks the root manifest's `[workspace.lints]` and every member's opt-in, reading the
/// manifests under `repo`; with `expected_members`, the members must be exactly those, in that
/// order (bitgauge's, whose lint boundary is laid out per member).
#[must_use]
pub fn lint_opt_in(repo: &Repo, expected_members: Option<&[&str]>) -> Vec<Problem> {
    let root = match read_manifest(repo, "Cargo.toml") {
        Ok(root) => root,
        Err(problem) => return vec![problem],
    };
    let mut problems = root_lint_problems(&root);
    problems.extend(member_opt_in_problems(
        &root,
        |member| read_manifest(repo, &member_manifest(member)),
        expected_members,
    ));
    problems
}

/// What is wrong with a root manifest's `[workspace.lints]`: the table, and its `rust` and
/// `clippy` sections.
#[must_use]
pub fn root_lint_problems(root: &Table) -> Vec<Problem> {
    let Some(lints) = root
        .get("workspace")
        .and_then(|workspace| workspace.get("lints"))
        .and_then(Value::as_table)
    else {
        return vec![Problem::new(
            "the root Cargo.toml has no [workspace.lints] table",
        )];
    };
    ["rust", "clippy"]
        .into_iter()
        .filter(|section| !lints.contains_key(*section))
        .map(|section| Problem::new(format!("[workspace.lints.{section}] is missing")))
        .collect()
}

/// Every member that is a glob or does not opt into the workspace lints, `read_member` reading a
/// member's manifest by its member path, and with `expected_members` any difference from that
/// list.
pub fn member_opt_in_problems(
    root: &Table,
    read_member: impl Fn(&str) -> Result<Table, Problem>,
    expected_members: Option<&[&str]>,
) -> Vec<Problem> {
    let members = match members(root) {
        Ok(members) => members,
        Err(problem) => return vec![problem],
    };
    let mut problems = Vec::new();
    let mut listed = Vec::new();
    for member in &members {
        if member.contains('*') {
            problems.push(Problem::new(format!(
                "member {member:?} is a glob; list members explicitly so this check sees each one"
            )));
            continue;
        }
        listed.push(member.as_str());
        match read_member(member) {
            Ok(manifest) => {
                let opts_in = manifest
                    .get("lints")
                    .and_then(|lints| lints.get("workspace"))
                    .and_then(Value::as_bool);
                if opts_in != Some(true) {
                    problems.push(Problem::new(format!(
                        "{} does not declare [lints] workspace = true",
                        member_manifest(member)
                    )));
                }
            }
            Err(problem) => problems.push(problem),
        }
    }
    if let Some(expected) = expected_members
        && listed != expected
    {
        problems.push(Problem::new(format!(
            "the workspace members are {listed:?}; want exactly {expected:?}"
        )));
    }
    problems
}

#[cfg(test)]
mod tests;
