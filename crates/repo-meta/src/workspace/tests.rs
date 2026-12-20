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

//! The workspace checks on scratch manifests: each way to break them is found, and a workspace
//! that keeps them passes.
//!
//! Extracted from swarm-device-access/meta/tests/workspace_lints.rs at 8b4ab3a3e417 and
//! `bitgauge/meta/tests/lint_inheritance.rs` at 600fc3905200 (the negative controls).

use std::fs;
use std::path::Path;

use toml::Table;

use super::{
    lint_copy_problems, lint_opt_in, member_opt_in_problems, packages, root_lint_problems,
};
use crate::{Problem, Repo, strings};

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn table(text: &str) -> Table {
    text.parse().unwrap()
}

#[test]
fn lint_check_is_not_blind() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"meta\", \"crates/alpha\", \"crates/*\", \"crates/gone\"]\n\n\
         [workspace.lints.rust]\nunsafe_code = \"forbid\"\n",
    );
    write(
        root,
        "meta/Cargo.toml",
        "[package]\nname = \"meta\"\n\n[lints]\nworkspace = true\n",
    );
    write(
        root,
        "crates/alpha/Cargo.toml",
        "[package]\nname = \"alpha\"\n\n[lints.clippy]\npedantic = \"warn\"\n",
    );
    let problems = strings(&lint_opt_in(&Repo::scratch(root), None));
    assert_eq!(problems.len(), 4, "{problems:#?}");
    assert_eq!(problems[0], "[workspace.lints.clippy] is missing");
    assert_eq!(
        problems[1],
        "crates/alpha/Cargo.toml does not declare [lints] workspace = true"
    );
    assert_eq!(
        problems[2],
        r#"member "crates/*" is a glob; list members explicitly so this check sees each one"#
    );
    assert!(
        problems[3].starts_with("crates/gone/Cargo.toml: cannot be read"),
        "{problems:?}"
    );
}

#[test]
fn a_workspace_whose_members_opt_in_passes() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\".\", \"crates/alpha\"]\n\n[workspace.lints.rust]\n\
         [workspace.lints.clippy]\n\n[package]\nname = \"root\"\n\n[lints]\nworkspace = true\n",
    );
    write(
        root,
        "crates/alpha/Cargo.toml",
        "[package]\nname = \"alpha\"\n\n[lints]\nworkspace = true\n",
    );
    let repo = Repo::scratch(root);
    assert_eq!(lint_opt_in(&repo, None), []);
    assert_eq!(lint_opt_in(&repo, Some(&[".", "crates/alpha"])), []);
    assert_eq!(
        strings(&lint_opt_in(&repo, Some(&[".", "meta", "crates/alpha"]))),
        [
            r#"the workspace members are [".", "crates/alpha"]; want exactly [".", "meta", "crates/alpha"]"#
        ]
    );
}

/// A root without the lint tables, and a member that does not opt in or opts out.
#[test]
fn roots_and_members_without_the_opt_in_are_refused() {
    assert_eq!(
        strings(&root_lint_problems(&table(
            "[workspace]\nmembers = [\".\"]\n"
        ))),
        ["the root Cargo.toml has no [workspace.lints] table"]
    );
    assert_eq!(
        strings(&root_lint_problems(&table(
            "[workspace.lints.clippy]\npedantic = \"warn\"\n"
        ))),
        ["[workspace.lints.rust] is missing"]
    );
    let root = table("[workspace]\nmembers = [\".\", \"silent\", \"opted-out\"]\n");
    let problems = member_opt_in_problems(
        &root,
        |member| {
            Ok(match member {
                "." => table("[lints]\nworkspace = true\n"),
                "opted-out" => table("[lints]\nworkspace = false\n"),
                _ => table("[package]\nname = \"silent\"\n"),
            })
        },
        None,
    );
    assert_eq!(
        strings(&problems),
        [
            "silent/Cargo.toml does not declare [lints] workspace = true",
            "opted-out/Cargo.toml does not declare [lints] workspace = true",
        ]
    );
    let read_nothing = |_: &str| -> Result<Table, Problem> { Ok(Table::new()) };
    for (manifest, want) in [
        (
            "[package]\nname = \"x\"\n",
            "the root Cargo.toml lists no [workspace] members",
        ),
        (
            "[workspace]\nmembers = []\n",
            "the workspace lists no members",
        ),
        (
            "[workspace]\nmembers = [1]\n",
            "workspace member 1 is not a path string",
        ),
    ] {
        assert_eq!(
            strings(&member_opt_in_problems(
                &table(manifest),
                read_nothing,
                None
            )),
            [want]
        );
    }
}

#[test]
fn packages_are_read_from_every_member() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\".\", \"lib\"]\n\n[package]\nname = \"app\"\n",
    );
    write(root, "lib/Cargo.toml", "[package]\nname = \"device\"\n");
    let repo = Repo::scratch(root);
    assert_eq!(
        packages(&repo).unwrap().into_iter().collect::<Vec<_>>(),
        ["app", "device"]
    );
    // Cargo adds the root's own package and the path dependencies to the listed members.
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"lib\"]\nexclude = [\"apart\"]\n\n[package]\nname = \"app\"\n\n\
         [dependencies]\ndevice = { path = \"./lib\" }\nelsewhere = { path = \"../x\" }\n\
         apart = { path = \"apart/y\" }\n",
    );
    assert_eq!(
        packages(&repo).unwrap().into_iter().collect::<Vec<_>>(),
        ["app", "device"]
    );
    for table in [
        "[dependencies]",
        "[dev-dependencies]",
        "[target.'cfg(unix)'.build-dependencies]",
    ] {
        write(
            root,
            "lib/Cargo.toml",
            &format!(
                "[package]\nname = \"device\"\n\n{table}\nextra = {{ path = \"../extra\" }}\n"
            ),
        );
        assert_eq!(
            strings(&[packages(&repo).unwrap_err()]),
            ["lib/Cargo.toml: depends on ../extra, which Cargo makes a member; list it in members"],
            "{table}"
        );
    }
    write(root, "lib/Cargo.toml", "[lib]\n");
    assert_eq!(
        packages(&repo),
        Err(Problem::at("lib/Cargo.toml", "names no package"))
    );
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n",
    );
    assert!(packages(&repo).is_err());
    // A member outside the workspace is refused before its manifest is read.
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"../outside\"]\n",
    );
    assert_eq!(
        packages(&repo),
        Err(Problem::new(
            r#"member "../outside" is outside the workspace"#
        ))
    );
}

/// What cargo itself says of each manifest pair: an exclusion does not reach into a listed member, and
/// a workspace dependency makes a member only where a package inherits it.
#[test]
fn implicit_members_are_the_ones_cargo_adds() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let repo = Repo::scratch(root);
    let read = |workspace: &str, app: &str| {
        write(root, "Cargo.toml", &format!("[workspace]\n{workspace}"));
        write(
            root,
            "app/Cargo.toml",
            &format!("[package]\nname = \"app\"\n\n[dependencies]\n{app}"),
        );
        packages(&repo)
    };
    let listed = "members = [\"app\"]\n";
    let shared = format!("{listed}\n[workspace.dependencies]\nextra = {{ path = \"extra\" }}\n");
    let implicit = |path: &str| {
        Err(Problem::at(
            "app/Cargo.toml",
            format!("depends on {path}, which Cargo makes a member; list it in members"),
        ))
    };
    for (workspace, app, want) in [
        (
            format!("{listed}exclude = [\"app/extra\"]\n"),
            "extra = { path = \"extra\" }\n",
            implicit("extra"),
        ),
        (
            "members = [\".\", \"app\"]\nexclude = [\"extra\"]\n\n[package]\nname = \"app\"\n"
                .to_owned(),
            "extra = { path = \"../extra\" }\n",
            implicit("../extra"),
        ),
        (
            format!("{listed}exclude = [\"extra\"]\n"),
            "extra = { path = \"../extra\" }\n",
            Ok(["app".to_owned()].into()),
        ),
        (shared.clone(), "", Ok(["app".to_owned()].into())),
        (shared, "extra.workspace = true\n", implicit("extra")),
    ] {
        assert_eq!(read(&workspace, app), want, "{workspace}{app}");
    }
}

#[test]
fn a_copied_lint_set_is_the_same() {
    let lints = |text: &str| {
        table(&format!(
            "[workspace.lints.rust]\nunsafe_code = \"deny\"\n{text}"
        ))
    };
    let root = lints("[workspace.lints.clippy]\nunwrap_used = \"deny\"\n");
    let check = |copy: &Table| {
        strings(&lint_copy_problems(
            ("Cargo.toml", &root),
            ("meta/Cargo.toml", copy),
        ))
    };
    assert_eq!(check(&root), Vec::<String>::new());
    let clippy = "meta/Cargo.toml: [workspace.lints.clippy] is not the one of Cargo.toml";
    let rustdoc = "meta/Cargo.toml: [workspace.lints.rustdoc] is not the one of Cargo.toml";
    assert_eq!(
        check(&lints("[workspace.lints.clippy]\nunwrap_used = \"warn\"\n")),
        [clippy]
    );
    assert_eq!(
        check(&lints("[workspace.lints.rustdoc]\nall = \"deny\"\n")),
        [clippy, rustdoc]
    );
    assert_eq!(
        strings(&lint_copy_problems(
            ("Cargo.toml", &table("")),
            ("meta/Cargo.toml", &root)
        )),
        ["Cargo.toml: has no [workspace.lints] to compare"]
    );
}
