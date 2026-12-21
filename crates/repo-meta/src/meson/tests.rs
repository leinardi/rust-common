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

//! The negative controls of the test split.
//!
//! Extracted from `gx52/meta/tests/ci_gates.rs` at c7b82adf0584 (`cargo_test_split_rules`).

use std::collections::BTreeSet;

use super::{CargoTestSplit, meson_packages, tested_packages};
use crate::strings;
use crate::yaml::{Value, parse};

const SPLIT: CargoTestSplit<'static> = CargoTestSplit {
    file: "ci.yaml",
    meson: Some(("flatpak", "src/meson.build")),
    jobs: &["meta"],
};

const CI: &str = "jobs:
  flatpak:
    steps:
      - uses: flatpak/flatpak-github-actions/flatpak-builder@0123456789abcdef0123456789abcdef01234567
        with:
          run-tests: true
  meta:
    steps:
      - run: |
          set -eux
          cargo test --locked -p meta
";

const MESON: &str = "cargo_options = [
    '--manifest-path',
    meson.project_source_root() / 'Cargo.toml', # '--no-run'
    '--locked',
]
if release
    cargo_options += ['--release']
endif

run_target(
    'cargo-clippy',
    command: [cargo, 'clippy', '-p', 'unrelated'],
)

test(
    'cargo-test',
    cargo,
    # Not meta: '-p', 'meta'
    args: ['test', cargo_options, '-p', 'app', '-p', 'device'],
    timeout: 600,
)
";

fn ci(text: &str) -> Value {
    parse("ci.yaml", text).unwrap()
}

fn members(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn the_split_covers_the_members() {
    let all = members(&["app", "device", "meta"]);
    assert_eq!(meson_packages(MESON), members(&["app", "device"]));
    assert_eq!(SPLIT.problems(&ci(CI), MESON, &all), []);

    // Every alteration of one side, and the one problem it raises.
    for (workflow, build, want) in [
        (
            CI.to_owned(),
            MESON.replace(", '-p', 'device'", ""),
            "ci.yaml: no job runs the tests of the workspace member device",
        ),
        (
            CI.to_owned(),
            MESON.replace("'device'", "'device', '-p', 'ghost'"),
            "ci.yaml: a job tests ghost, which is no workspace member",
        ),
        (
            CI.replace("-p meta", "-p meta -p ghost"),
            MESON.to_owned(),
            "ci.yaml: a job tests ghost, which is no workspace member",
        ),
    ] {
        assert_eq!(
            strings(&SPLIT.problems(&ci(&workflow), &build, &all)),
            [want]
        );
    }
    // A job that tests nothing is named, beside the members it leaves out.
    let narrowed = "ci.yaml: meta runs no cargo test -p <package>";
    let disabled = "ci.yaml: flatpak has no flatpak/flatpak-github-actions/flatpak-builder step with \
                    run-tests: true";
    for (from, to, want) in [
        ("run-tests: true", "run-tests: false", disabled),
        (
            "        with:\n",
            "        if: inputs.x\n        with:\n",
            disabled,
        ),
        ("  flatpak:\n", "  other:\n", disabled),
        (
            "  meta:\n",
            "  meta:\n    defaults:\n      run:\n        working-directory: x\n",
            narrowed,
        ),
        (
            "jobs:\n",
            "defaults:\n  run:\n    working-directory: x\njobs:\n",
            narrowed,
        ),
        ("-p meta", "-p meta --test docs", narrowed),
        ("-p meta", "-p meta -- --skip slow", narrowed),
        ("-p meta", "--manifest-path x/Cargo.toml -p meta", narrowed),
        ("cargo test", "echo cargo test", narrowed),
        ("set -eux", "set -eux\n          exit 0", narrowed),
        (
            "      - run: |",
            "      - working-directory: x\n        run: |",
            narrowed,
        ),
        (
            "      - run: |",
            "      - continue-on-error: true\n        run: |",
            narrowed,
        ),
    ] {
        let altered = CI.replace(from, to);
        assert_ne!(altered, CI, "{from:?} is gone");
        let problems = strings(&SPLIT.problems(&ci(&altered), MESON, &all));
        assert!(problems.contains(&want.to_owned()), "{to:?}: {problems:#?}");
    }
    let problems = strings(&SPLIT.problems(&ci(CI), "project('x')\n", &all));
    assert_eq!(
        problems,
        [
            "src/meson.build: has no cargo-test, always registered, naming its packages with -p",
            "ci.yaml: no job runs the tests of the workspace member app",
            "ci.yaml: no job runs the tests of the workspace member device",
        ]
    );
    assert_eq!(
        strings(&SPLIT.problems(&ci(CI), MESON, &BTreeSet::new())),
        ["no workspace member to look for; the check would pass on nothing"]
    );
}

/// A project whose jobs test everything themselves needs no Meson test.
#[test]
fn jobs_alone_can_cover_the_members() {
    let split = CargoTestSplit {
        meson: None,
        ..SPLIT
    };
    assert_eq!(split.problems(&ci(CI), "", &members(&["meta"])), []);
}

#[test]
fn only_a_whole_package_counts() {
    assert_eq!(
        meson_packages(MESON),
        ["app", "device"].map(str::to_owned).into()
    );
    for narrowed in [
        "'--lib'",
        "'--test', 'x'",
        "'a_test'",
        "'--', '--skip', 'slow'",
    ] {
        let build = MESON.replace("'device'", &format!("'device', {narrowed}"));
        assert_ne!(build, MESON);
        assert_eq!(meson_packages(&build), BTreeSet::new(), "{narrowed}");
    }
    assert_eq!(
        tested_packages("  BACKEND=memory cargo test --locked --package a --package=b -p c"),
        Some(["a", "b", "c"].map(str::to_owned).to_vec())
    );
    for line in [
        "cargo test name -p a",
        "cargo test -p",
        "make rust-test",
        "cargo test --lib -p a",
    ] {
        assert_eq!(tested_packages(line), None, "{line:?}");
    }
}

/// What Meson ignores, or may never register, tests nothing.
#[test]
fn only_what_meson_runs_counts() {
    let both = members(&["app", "device"]);
    for (from, to) in [
        (
            ", '-p', 'device']",
            ", # '-p', 'ghost']\n        '-p', 'device']",
        ),
        ("'app', '-p'", "'app', '-p', # it's a comment\n        "),
        ("    timeout: 600,\n)", "    timeout: 600)"),
        ("'cargo-test',\n    cargo,", "'cargo-test', cargo,"),
    ] {
        let build = MESON.replace(from, to);
        assert_ne!(build, MESON, "{from:?} is gone");
        assert_eq!(meson_packages(&build), both, "{to:?}");
    }
    for block in ["if false", "foreach x : []"] {
        let end = if block.starts_with("if") {
            "endif"
        } else {
            "endforeach"
        };
        let build = format!("{block}\n{MESON}\n{end}\n");
        assert_eq!(meson_packages(&build), BTreeSet::new(), "{block}");
        assert_eq!(meson_packages(&format!("{block}\n{end}\n{MESON}")), both);
    }
}

/// Another program, or cargo in another directory, tests none of the packages the arguments name.
#[test]
fn only_cargo_in_the_build_directory_counts() {
    let both = members(&["app", "device"]);
    let altered = |from: &str, to: &str| {
        let build = MESON.replace(from, to);
        assert_ne!(build, MESON, "{from:?} is gone");
        meson_packages(&build)
    };
    let test = "'cargo-test',\n    cargo,";
    for program in [
        "find_program('cargo')",
        "find_program('cargo', version: '>= 1.85')",
    ] {
        let to = format!("'cargo-test',\n    {program},");
        assert_eq!(altered(test, &to), both, "{program}");
    }
    let found = "cargo = find_program('cargo')\nset_variable('other', 1)\nrun_target(";
    assert_eq!(altered("run_target(", found), both);
    for (from, to) in [
        (test, "'cargo-test',\n    true_program,"),
        (test, "'cargo-test',\n    find_program('true'),"),
        (test, "'cargo-test',"),
        ("run_target(", "cargo = find_program('true')\nrun_target("),
        (
            "run_target(",
            "set_variable('cargo', true_program)\nrun_target(",
        ),
        ("timeout: 600", "workdir: meson.current_source_dir()"),
        ("timeout: 600", "kwargs: {'workdir': '/tmp'}"),
    ] {
        assert_eq!(altered(from, to), BTreeSet::new(), "{to:?}");
    }
}

/// A variable counts only when every value the file gives it changes nothing the test covers.
#[test]
fn a_variable_that_could_narrow_the_test_is_refused() {
    for (from, to) in [
        ("'--locked',", "'--locked', '--no-run',"),
        ("['--release']", "['--lib']"),
        ("['--release']", "extra"),
        ("'Cargo.toml', #", "'meta' / 'Cargo.toml', #"),
        ("'test', cargo_options", "'test', undefined"),
        (
            "'test', cargo_options, '-p',",
            "'test', '-p', cargo_options,",
        ),
        (
            "run_target(",
            "set_variable('cargo_options', ['--no-run'])\nrun_target(",
        ),
        (
            "run_target(",
            "set_variable(name, ['--no-run'])\nrun_target(",
        ),
        (
            "if release",
            "foreach cargo_options : [['--no-run']]\nendforeach\nif release",
        ),
        ("'test', cargo_options", "'test', cargo_options + ['--lib']"),
    ] {
        let build = MESON.replace(from, to);
        assert_ne!(build, MESON, "{from:?} is gone");
        assert_eq!(meson_packages(&build), BTreeSet::new(), "{to:?}");
    }
}
