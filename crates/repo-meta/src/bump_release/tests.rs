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

//! The release callers' checks on a whole pair of workflows: they pass as they are, and each
//! alteration is refused for its own reason.

use super::{BumpRelease, JobRule, ReleaseAssets, plain};
use crate::strings;
use crate::yaml::parse;

const DECIDED: Option<&str> = Some("needs.decide.outputs.release == 'true'");

const RELEASE: BumpRelease<'static> = BumpRelease {
    release: "release.yaml",
    publish: "publish.yaml",
    trunk: "main",
    version_files: &["Cargo.toml", "meson.build"],
    rules: &[
        JobRule {
            file: "release.yaml",
            job: "policy",
            needs: &[],
            condition: None,
            calls: None,
            with: &[],
        },
        JobRule {
            file: "release.yaml",
            job: "bump",
            needs: &["policy"],
            condition: None,
            calls: Some("leinardi/gh-reusable-workflows/.github/workflows/version-bump-pr.yaml"),
            with: &[
                ("allowed_files", "Cargo.toml meson.build"),
                ("dry_run", "${{ inputs.dry_run }}"),
            ],
        },
        JobRule {
            file: "publish.yaml",
            job: "decide",
            needs: &[],
            condition: None,
            calls: Some("leinardi/gh-reusable-workflows/.github/workflows/release-on-merge.yaml"),
            with: &[("allowed_files", "Cargo.toml meson.build")],
        },
        JobRule {
            file: "publish.yaml",
            job: "publish",
            needs: &["decide"],
            condition: DECIDED,
            calls: Some(
                "leinardi/gh-reusable-workflows/.github/workflows/simple-tag-and-release.yaml",
            ),
            with: &[("artifact_name", "release-assets")],
        },
    ],
};

const BUMP: &str = "on:
  workflow_dispatch:
    inputs: {}
jobs:
  policy:
    runs-on: ubuntu-26.04
    timeout-minutes: 5
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@0123456789abcdef0123456789abcdef01234567
      - run: scripts/release-policy.sh
  bump:
    needs: policy
    permissions:
      contents: write
    uses: leinardi/gh-reusable-workflows/.github/workflows/version-bump-pr.yaml@0123456789abcdef0123456789abcdef01234567
    with:
      dry_run: ${{ inputs.dry_run }}
      allowed_files: Cargo.toml meson.build
";

const PUBLISH: &str = "on:
  push:
    branches:
      - main
    paths:
      - Cargo.toml
      - meson.build
jobs:
  decide:
    permissions:
      contents: read
    uses: leinardi/gh-reusable-workflows/.github/workflows/release-on-merge.yaml@0123456789abcdef0123456789abcdef01234567
    with:
      allowed_files: Cargo.toml meson.build
  publish:
    needs: [decide]
    if: ${{ needs.decide.outputs.release == 'true' }}
    permissions:
      contents: write
    uses: leinardi/gh-reusable-workflows/.github/workflows/simple-tag-and-release.yaml@0123456789abcdef0123456789abcdef01234567
    with:
      artifact_name: release-assets
";

fn check(release: &str, publish: &str) -> Vec<String> {
    strings(&RELEASE.problems(&[
        ("release.yaml", &parse("release.yaml", release).unwrap()),
        ("publish.yaml", &parse("publish.yaml", publish).unwrap()),
    ]))
}

#[test]
fn the_callers_as_they_are_pass() {
    assert_eq!(check(BUMP, PUBLISH), Vec::<String>::new());
}

#[test]
fn each_broken_bump_caller_is_refused() {
    for (from, to, want) in [
        (
            "on:\n",
            "env:\n  TOKEN: ${{ secrets.X }}\non:\n",
            "release.yaml: gives every job a secret",
        ),
        (
            "  workflow_dispatch:\n    inputs: {}\n",
            "  workflow_dispatch:\n  push:\n",
            "release.yaml: runs on more, or less, than a dispatch",
        ),
        (
            "Cargo.toml meson.build",
            "Cargo.toml meson.build src/main.rs",
            "release.yaml: bump allows Cargo.toml meson.build src/main.rs, not Cargo.toml meson.build",
        ),
        (
            "    timeout-minutes: 5\n",
            "",
            "release.yaml: policy has no timeout-minutes",
        ),
        (
            "    permissions:\n      contents: write\n",
            "",
            "release.yaml: bump states no permissions",
        ),
        (
            "    timeout-minutes: 5\n",
            "    timeout-minutes: 5\n    environment: release\n",
            "release.yaml: policy runs in an environment",
        ),
        (
            "      - run: scripts/release-policy.sh\n",
            "      - run: scripts/release-policy.sh\n        env:\n          TOKEN: ${{ secrets['X'] }}\n",
            "release.yaml: policy reaches a secret",
        ),
        (
            "      - run: scripts/release-policy.sh\n",
            "      - run: scripts/release-policy.sh\n        env:\n          TOKEN: ${{ format('Bearer \
             {0}', secrets.X) }}\n",
            "release.yaml: policy reaches a secret",
        ),
        (
            "      - run: scripts/release-policy.sh\n",
            "      - run: scripts/release-policy.sh\n        env:\n          ALL: ${{ toJSON(secrets) }}\n",
            "release.yaml: policy reaches a secret",
        ),
        (
            "on:\n",
            "env:\n  TOKEN: ${{ format('{0}', secrets.X) }}\non:\n",
            "release.yaml: gives every job a secret",
        ),
        (
            "    needs: policy\n",
            "    needs: policy\n    secrets: inherit\n",
            "release.yaml: bump reaches a secret",
        ),
        (
            "actions/checkout@0123456789abcdef0123456789abcdef01234567",
            "actions/checkout@v7",
            "release.yaml: policy: actions/checkout@v7 is not pinned to a full SHA",
        ),
        (
            "version-bump-pr.yaml@0123456789abcdef0123456789abcdef01234567",
            "version-bump-pr.yaml@ffff456789abcdef0123456789abcdef01234567",
            "gh-reusable-workflows is called at 0123456789abcdef0123456789abcdef01234567 and \
             ffff456789abcdef0123456789abcdef01234567, not at one commit",
        ),
        (
            "    with:\n",
            "    with:\n      base_branch: next\n",
            "release.yaml: bump passes base_branch next: the default branch is the trunk",
        ),
        (
            "    needs: policy\n",
            "",
            "release.yaml: bump needs nothing, not policy",
        ),
        ("  policy:\n", "  rule:\n", "release.yaml: rule has no rule"),
        (
            "  policy:\n",
            "  rule:\n",
            "release.yaml: has no policy job",
        ),
        (
            "      dry_run: ${{ inputs.dry_run }}\n",
            "",
            "release.yaml: bump's dry_run is \"\", not \"${{ inputs.dry_run }}\"",
        ),
    ] {
        let altered = BUMP.replace(from, to);
        assert_ne!(altered, BUMP, "{from:?} is gone");
        let problems = check(&altered, PUBLISH);
        assert!(problems.contains(&want.to_owned()), "{want}: {problems:#?}");
    }
}

#[test]
fn each_broken_publish_caller_is_refused() {
    for (from, to, want) in [
        (
            "on:\n",
            "on:\n  workflow_dispatch:\n",
            "publish.yaml: runs on more, or less, than a push",
        ),
        (
            "    paths:\n",
            "    tags: ['v*']\n    paths:\n",
            "publish.yaml: filters its pushes by tags",
        ),
        (
            "      - main\n",
            "      - main\n      - next\n",
            "publish.yaml: runs on pushes of the branches main next, not main",
        ),
        (
            "      - meson.build\n",
            "",
            "publish.yaml: runs on pushes of the paths Cargo.toml, not Cargo.toml meson.build",
        ),
        (
            "    if: ${{ needs.decide.outputs.release == 'true' }}\n",
            "",
            "publish.yaml: publish runs if \"\", not \"needs.decide.outputs.release == 'true'\"",
        ),
        (
            "simple-tag-and-release.yaml",
            "other.yaml",
            "publish.yaml: publish calls leinardi/gh-reusable-workflows/.github/workflows/other.yaml, \
             not leinardi/gh-reusable-workflows/.github/workflows/simple-tag-and-release.yaml",
        ),
        (
            "      artifact_name: release-assets\n",
            "      artifact_name: bundles\n",
            "publish.yaml: publish's artifact_name is \"bundles\", not \"release-assets\"",
        ),
        (
            "      artifact_name: release-assets\n",
            "      artifact_name: release-assets\n      draft: true\n",
            "publish.yaml: publish passes draft, which its rule does not",
        ),
    ] {
        let altered = PUBLISH.replace(from, to);
        assert_ne!(altered, PUBLISH, "{from:?} is gone");
        let problems = check(BUMP, &altered);
        assert!(problems.contains(&want.to_owned()), "{want}: {problems:#?}");
    }
}

/// Workflows that are missing, or that bump nothing, are a problem and not a pass.
#[test]
fn nothing_to_check_is_a_problem() {
    let empty = BumpRelease {
        rules: &[],
        ..RELEASE
    };
    assert_eq!(
        strings(&empty.problems(&[])),
        [
            "release.yaml: is not among the workflows checked",
            "publish.yaml: is not among the workflows checked",
            "no job passes allowed_files; the check would pass on nothing",
        ]
    );
}

const ASSETS: ReleaseAssets<'static> = ReleaseAssets {
    file: "publish.yaml",
    job: "assets",
    publisher: "publish",
    assets: &["payload.tar", "app-x86_64.flatpak"],
};

const MERGE: &str = "jobs:
  assets:
    steps:
      - uses: actions/upload-artifact/merge@0123456789abcdef0123456789abcdef01234567
        with:
          name: merged
          pattern: '{app-bundle-*,flathub-files}'
      - uses: actions/download-artifact@0123456789abcdef0123456789abcdef01234567
        with:
          name: merged
          path: merged
      - run: |
          want=$(printf '%s' payload.tar app-x86_64.flatpak | sort)
          test \"$(ls merged)\" = \"$want\"
  publish:
    needs: [decide, assets]
    uses: leinardi/gh-reusable-workflows/.github/workflows/simple-tag-and-release.yaml@0123456789abcdef0123456789abcdef01234567
    with:
      artifact_name: merged
";

fn assets(workflow: &str) -> Vec<String> {
    strings(&ASSETS.problems(&parse("publish.yaml", workflow).unwrap()))
}

#[test]
fn the_merged_assets_are_checked() {
    assert_eq!(assets(MERGE), Vec::<String>::new());
    let quoted = MERGE.replace(
        "payload.tar app-x86_64.flatpak",
        "'payload.tar' \"app-x86_64.flatpak\"",
    );
    assert_ne!(quoted, MERGE);
    assert_eq!(assets(&quoted), Vec::<String>::new());
    let unchecked = "publish.yaml: assets does not check merged for payload.tar app-x86_64.flatpak";
    for (from, to, want) in [
        (
            "      - run: |",
            "      - if: inputs.x\n        run: |",
            unchecked,
        ),
        (
            "      - run: |",
            "      - continue-on-error: true\n        run: |",
            unchecked,
        ),
        ("payload.tar app", "app", unchecked),
        (
            "          path: merged\n",
            "          path: merged\n          run-id: 1\n",
            unchecked,
        ),
        (
            "          path: merged\n",
            "          path: merged\n          repository: other/app\n",
            unchecked,
        ),
        (
            "          name: merged\n          path",
            "          name: other\n          path",
            unchecked,
        ),
        (
            "/merge@",
            "@",
            "publish.yaml: assets always merges no artifact",
        ),
        (
            "artifact_name: merged",
            "artifact_name: app-bundle-x86_64",
            "publish.yaml: publish does not attach merged, the artifact assets merges",
        ),
        (
            "[decide, assets]",
            "[decide]",
            "publish.yaml: publish does not need assets",
        ),
        (
            "  assets:\n",
            "  files:\n",
            "publish.yaml: has no assets job, or no publish job",
        ),
    ] {
        let altered = MERGE.replace(from, to);
        assert_ne!(altered, MERGE, "{from:?} is gone");
        assert_eq!(assets(&altered), [want]);
    }
    let nothing = ReleaseAssets {
        assets: &[],
        ..ASSETS
    };
    assert_eq!(
        strings(&nothing.problems(&parse("publish.yaml", MERGE).unwrap())),
        ["publish.yaml: no asset to look for; the check would pass on nothing"]
    );
}

/// The shared workflow checks the list itself; the caller must attach what it leaves, and another
/// workflow is not taken for it.
#[test]
fn the_shared_assets_workflow_checks_its_own_list() {
    const CALL: &str = "jobs:
  assets:
    uses: leinardi/gh-reusable-workflows/.github/workflows/flatpak-release-assets.yaml@0123456789abcdef0123456789abcdef01234567
  publish:
    needs: assets
    with:
      artifact_name: release-assets
";
    assert_eq!(assets(CALL), Vec::<String>::new());
    assert_eq!(
        assets(&CALL.replace("name: release-assets", "name: other")),
        ["publish.yaml: publish does not attach release-assets, the artifact assets merges"]
    );
    assert_eq!(
        assets(&CALL.replace("flatpak-release-assets", "other")),
        ["publish.yaml: assets always merges no artifact"]
    );
}

/// The context counts in any case, and wherever an expression really ends.
#[test]
fn a_secret_is_found_however_it_is_written() {
    for value in [
        "${{ '}}' && toJSON(secrets) }}",
        "${{ '${{' && toJSON(secrets) }}",
        "${{ 'it''s }}' }} ${{ toJSON(secrets) }}",
        "${{ SECRETS.X }}",
        "${{ toJSON(Secrets) }}",
        "${{ inputs.x }} ${{ toJSON(secrets) }}",
    ] {
        let step = "      - run: scripts/release-policy.sh\n";
        let altered = BUMP.replace(step, &format!("{step}        env:\n          X: {value}\n"));
        assert_ne!(altered, BUMP);
        let problems = check(&altered, PUBLISH);
        assert!(
            problems.contains(&"release.yaml: policy reaches a secret".to_owned()),
            "{value}: {problems:#?}"
        );
    }
    for value in [
        "${{ 'no secrets' }}",
        "${{ '${{ secrets' }}",
        "${{ inputs.x }} and no secrets",
    ] {
        assert!(!super::reads_secrets(value), "{value}");
    }
}

/// The spaces of a text are part of it; those between words are not.
#[test]
fn a_condition_keeps_the_spaces_of_its_texts() {
    assert_eq!(
        plain("${{ inputs.note  ==\n 'release  ready' }}"),
        "inputs.note == 'release  ready'"
    );
    assert_eq!(
        plain("inputs.note == 'it''s  here'  && x"),
        "inputs.note == 'it''s  here' && x"
    );
}
