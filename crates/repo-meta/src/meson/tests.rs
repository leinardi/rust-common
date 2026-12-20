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

const MESON: &str = "run_target(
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
            "src/meson.build: has no cargo-test naming its packages with -p",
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
