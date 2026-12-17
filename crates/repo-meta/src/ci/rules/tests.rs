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

//! The rules file reader: the action's grammar, and each gap in a repository's rules.

use super::{ChangeRules, Output};
use crate::strings;

const RULES: &str = "# The dependency inputs first.
code,deps  Cargo.lock
code,deps  */Cargo.toml
code,deps  Makefile

none       docs/*
none       *.md
code       src/*
code       a dir/with space
";

fn parse(content: &str) -> ChangeRules {
    ChangeRules::parse("r", content).unwrap()
}

fn tracked(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

#[test]
fn the_first_matching_rule_decides() {
    let rules = parse(RULES);
    let code_deps: &[Output] = &[Output::Code, Output::Deps];
    for (path, want) in [
        ("Cargo.lock", Some(code_deps)),
        ("crates/a/Cargo.toml", Some(code_deps)),
        ("docs/Cargo.toml", Some(code_deps)),
        ("docs/a/b.rs", Some(&[][..])),
        ("docs/a\nb", Some(&[][..])),
        ("src/README.md", Some(&[][..])),
        ("src/lib.rs", Some(&[Output::Code][..])),
        ("a dir/with space", Some(&[Output::Code][..])),
        ("Cargo.toml", None),
        ("cargo.lock", None),
        ("xdocs/a", None),
        ("Cargo.lock.bak", None),
        // A dot is a dot.
        ("Cargo_lock", None),
    ] {
        assert_eq!(rules.outputs(path), want, "{path:?}");
    }
}

#[test]
fn what_the_action_refuses_is_refused() {
    for (content, want) in [
        ("", "r: has no rule"),
        ("# only a comment\n\n", "r: has no rule"),
        (
            "code src/*\ncode\n",
            "r: line 2 is not `<outputs> <glob>`: \"code\"",
        ),
        (
            "Code src/*\n",
            "r: line 1 is not `<outputs> <glob>`: \"Code src/*\"",
        ),
        (
            "code src/[ab]\n",
            "r: line 1 is not `<outputs> <glob>`: \"code src/[ab]\"",
        ),
        (
            "code src/* \n",
            "r: line 1 is not `<outputs> <glob>`: \"code src/* \"",
        ),
        (
            "code src/*\r\n",
            "r: line 1 is not `<outputs> <glob>`: \"code src/*\\r\"",
        ),
        (
            "core src/*\n",
            "r: line 1 names an unknown output: \"core src/*\"",
        ),
        (
            "code,none src/*\n",
            "r: line 1 names an unknown output: \"code,none src/*\"",
        ),
        (
            "code,,deps src/*\n",
            "r: line 1 names an unknown output: \"code,,deps src/*\"",
        ),
        ("none **\n", "r: line 1 matches every path: \"none **\""),
    ] {
        let problem = ChangeRules::parse("r", content).unwrap_err();
        assert_eq!(problem.to_string(), want, "{content:?}");
    }
    let endless = format!("code src/{}x\n", "*".repeat(100_000));
    let problem = ChangeRules::parse("r", &endless).unwrap_err().to_string();
    assert!(
        problem.starts_with("r: line 1 holds a glob too large to compile"),
        "{}",
        &problem[..80]
    );
}

#[test]
fn every_gap_in_a_repositorys_rules_is_found() {
    let rules = parse(RULES);
    let good = tracked(&[
        "Cargo.lock",
        "Makefile",
        "a/Cargo.toml",
        "docs/a.md",
        "src/lib.rs",
    ]);
    assert_eq!(rules.problems(&good, &[]), []);
    assert_eq!(
        strings(&rules.problems(&tracked(&[".dockerignore", "docs/example.rs"]), &[])),
        [
            "r: no rule matches \".dockerignore\"",
            "r: a change to \"docs/example.rs\" does not need code",
        ]
    );
    assert_eq!(
        strings(&rules.problems(&[], &[])),
        ["r: no tracked file to judge; the check would pass on nothing"]
    );

    // Each dependency input under a rule that forgets it.
    let hidden = parse("code src/*\ndeps x\nnone *.*\nnone *a*\nnone Makefile\n");
    for path in [
        "Makefile",
        "deny.toml",
        "deny-shipped-agent.toml",
        ".deny.toml",
        "rust-toolchain.toml",
        "rust-toolchain",
        ".mk/rust.mk",
        ".cargo/config.toml",
        "crates/a/.cargo/config.toml",
        "a\nb/Cargo.toml",
        "scripts/bootstrap-mk-common.sh",
        "Cargo.toml",
        "crates/a/Cargo.toml",
        "Cargo.lock",
    ] {
        assert_eq!(
            strings(&hidden.problems(&tracked(&[path]), &[])),
            [
                format!("r: a change to {path:?} does not need deps"),
                format!("r: a change to {path:?} does not need code"),
            ]
        );
    }
    assert_eq!(hidden.problems(&tracked(&["docs/Makefile.md"]), &[]), []);
}

/// An output no rule names is always on, so a repository that skips only its audit says nothing
/// about code.
#[test]
fn an_output_no_rule_names_is_not_asked_for() {
    let rules = parse("deps Cargo.lock\nnone src/*\n");
    assert_eq!(
        rules.problems(&tracked(&["Cargo.lock", "src/lib.rs"]), &[]),
        []
    );
}

/// What another tool's audit reads is the repository's to name.
#[test]
fn an_audit_input_of_the_repositorys_own_is_held_to_the_audit() {
    let rules = parse("code,deps Cargo.lock\ncode,deps web/package-lock.json\ncode web/*\n");
    let files = tracked(&["Cargo.lock", "web/package-lock.json", "web/.npmrc"]);
    assert_eq!(rules.problems(&files, &["web/package-lock.json"]), []);
    assert_eq!(
        strings(&rules.problems(&files, &["web/.npmrc", "web/package.json"])),
        [
            "r: the audit input \"web/package.json\" is no tracked file",
            "r: a change to \"web/.npmrc\" does not need deps",
        ]
    );
}
