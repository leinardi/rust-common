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

//! The release rules on byte copies of three consumers' workflows (`tests/testdata`), one per
//! condition model: swarm-scheduler-exporter's (a Dependabot root, the toolchain set up in the
//! publisher), bitgauge's (no condition but the publisher's, no toolchain in the publisher, the
//! SPA built beside the binaries) and runhold's (the jobs after a skippable one, the extra
//! publishing commands, a fixed list of binaries). Each passes as it is, and each branch of a
//! [`ReleaseSplit`] is refused on a planted mutation, as is a hand-over of a tampered or missing
//! binary.
//!
//! The controls are those of swarm-scheduler-exporter/meta/tests/release.rs at f37392751afd,
//! bitgauge/meta/tests/release.rs at 031111b89b22 and runhold/meta/tests/release.rs at
//! c4a5df1796ab, run on every fixture they apply to.

use super::{Assembly, ConditionModel, ReleaseSplit, commands, privileged, repository_scripts};
use crate::scratch::ScratchRepo;
use crate::strings;
use crate::yaml::{Value, parse};

const SSE_WORKFLOW: &str = include_str!("../../tests/testdata/sse.release.yaml");
const BITGAUGE_WORKFLOW: &str = include_str!("../../tests/testdata/bitgauge.release.yaml");
const RUNHOLD_WORKFLOW: &str = include_str!("../../tests/testdata/runhold.release.yaml");

const AUDIT_WAIT: &str = "Require the audit to have passed";
/// swarm-scheduler-exporter's copy of the image by digest, which only its skopeo line shows.
const COPY_BY_DIGEST: &str = "\"docker://$LOCAL_IMAGE@$DIGEST\" \"docker://$IMAGE_REPO@$DIGEST\"";

const SSE: ReleaseSplit<'static> = ReleaseSplit {
    file: "release",
    build: "build",
    build_command: "make rust-release-binaries ",
    publisher: "release",
    gates: &["guard", "ci-green"],
    download: "Download the built binaries",
    audit_job: "audit",
    audit_wait: AUDIT_WAIT,
    tag_gate: "Gate the tag",
    tag_gate_pushes: false,
    extra_build_actions: &[],
    extra_tool_text: &[],
    extra_publish_commands: &[COPY_BY_DIGEST],
    conditions: ConditionModel::DependabotRoot("dependabot"),
    publisher_toolchain: true,
};

const BITGAUGE: ReleaseSplit<'static> = ReleaseSplit {
    conditions: ConditionModel::OnlyPublisher,
    publisher_toolchain: false,
    ..SSE
};

const RUNHOLD: ReleaseSplit<'static> = ReleaseSplit {
    tag_gate: "Push the Git tag",
    tag_gate_pushes: true,
    extra_publish_commands: &[
        "release-images.sh git-tag",
        "release-images.sh copy",
        "release-images.sh attest-sign",
        "release-images.sh tag",
    ],
    extra_tool_text: &["does not exist (make rust-release-binaries)"],
    conditions: ConditionModel::AfterSkippable,
    publisher_toolchain: false,
    ..SSE
};

/// An edit of a parsed workflow.
type Edit<'edit> = &'edit dyn Fn(&mut Value);
/// A change of the files a step finds.
type Tamper<'tamper> = &'tamper dyn Fn(&ScratchRepo);

fn workflow(text: &str) -> Value {
    parse("release", text).unwrap_or_else(|problem| panic!("{problem}"))
}

/// Each fixture with its split and a name.
fn fixtures() -> [(&'static str, ReleaseSplit<'static>, Value); 3] {
    [
        ("sse", SSE, workflow(SSE_WORKFLOW)),
        ("bitgauge", BITGAUGE, workflow(BITGAUGE_WORKFLOW)),
        ("runhold", RUNHOLD, workflow(RUNHOLD_WORKFLOW)),
    ]
}

fn position(workflow: &Value, job: &str, name: &str) -> usize {
    workflow["jobs"][job]["steps"]
        .as_array()
        .and_then(|steps| steps.iter().position(|step| step["name"] == name))
        .unwrap_or_else(|| panic!("the {job} job has no step {name:?}"))
}

fn step_list<'workflow>(workflow: &'workflow mut Value, job: &str) -> &'workflow mut Vec<Value> {
    workflow["jobs"][job]["steps"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("the {job} job has no steps"))
}

fn push_step(workflow: &mut Value, job: &str, step: Value) {
    step_list(workflow, job).push(step);
}

/// Inserts `step` right before the step `name` of the publisher.
fn insert_before(workflow: &mut Value, name: &str, step: Value) {
    let at = position(workflow, "release", name);
    step_list(workflow, "release").insert(at, step);
}

/// Moves the publisher's step `name` right before its step `anchor`.
fn move_before(workflow: &mut Value, name: &str, anchor: &str) {
    let at = position(workflow, "release", name);
    let step = step_list(workflow, "release").remove(at);
    let to = position(workflow, "release", anchor);
    step_list(workflow, "release").insert(to, step);
}

fn replace(value: &mut Value, from: &str, to: &str) {
    let text = value.as_str().unwrap_or_default().to_owned();
    assert!(text.contains(from), "{from:?} is gone from {text:?}");
    *value = text.replacen(from, to, 1).into();
}

fn run(script: &str) -> Value {
    Value::from_iter([("run", script)])
}

fn uses(action: &str) -> Value {
    Value::from_iter([("uses", action)])
}

/// `problems` is exactly one problem, which contains `want`.
fn assert_one(what: &str, problems: &[crate::Problem], want: &str) {
    let problems = strings(problems);
    assert_eq!(problems.len(), 1, "{what}: {problems:#?}");
    assert!(
        problems[0].contains(want),
        "{what}: want {want:?}: {problems:#?}"
    );
}

#[test]
fn every_fixture_passes() {
    for (name, split, workflow) in fixtures() {
        assert_eq!(
            strings(&split.problems(&workflow)),
            Vec::<String>::new(),
            "{name}"
        );
    }
}

/// The negative control of the build-step scan: each way to build in the publisher, added to each
/// real workflow, is one problem.
#[test]
fn a_build_step_in_the_publisher_is_refused() {
    let configured = |action: &str, input: &str, value: Value| {
        Value::from_iter([
            ("uses", action.into()),
            ("with", Value::from_iter([(input, value)])),
        ])
    };
    let with = |input: &str, value| configured("docker/setup-qemu-action@0", input, value);
    let with_any = |input: &str, value| configured("owner/action@0", input, value);
    let steps = [
        (run("make rust-release-checksums"), "runs make"),
        (run("set -e\nif true; then make -C . x; fi"), "runs make"),
        (run("/usr/bin/make all"), "runs make"),
        (
            run("CARGO_TERM_COLOR=never cargo build --release"),
            "runs cargo",
        ),
        (run("bash -c 'cargo zigbuild'"), "runs cargo"),
        (run("cargo-zigbuild zigbuild"), "runs cargo-zigbuild"),
        (run("zig cc main.c"), "runs zig"),
        (run("npm ci"), "runs npm"),
        (run("docker build ."), "runs docker build"),
        (run("docker buildx build ."), "runs docker buildx build"),
        (
            run("docker buildx build \\\n  --target runtime ."),
            "runs docker buildx build",
        ),
        (
            run("docker buildx build --target prebuilt . && cargo build"),
            "runs cargo",
        ),
        (
            run("docker buildx build --target prebuilt .;make all"),
            "runs make",
        ),
        (
            run("docker buildx build --target prebuilt --target build ."),
            "runs docker buildx build",
        ),
        (
            run("docker buildx build . && echo --target prebuilt ."),
            "runs docker buildx build",
        ),
        (
            uses("leinardi/gh-composite-actions/setup-zigbuild@0"),
            "uses leinardi/gh-composite-actions/setup-zigbuild@0",
        ),
        (uses("Swatinem/rust-cache@0"), "uses swatinem/rust-cache@0"),
        (
            uses("actions/cache/restore@0"),
            "uses actions/cache/restore@0",
        ),
        (uses("actions/setup-node@0"), "uses actions/setup-node@0"),
        (uses("docker/build-push-action@0"), "want prebuilt"),
        (
            uses("docker/setup-qemu-action@0"),
            "does not set cache-image: false",
        ),
        (
            uses("docker/setup-buildx-action@0"),
            "does not set cache-binary: false",
        ),
        (
            with("cache-image", true.into()),
            "does not set cache-image: false",
        ),
        (with_any("cache-from", "type=gha".into()), "sets cache-from"),
        (with_any("cache", true.into()), "sets cache"),
    ];
    for (name, split, real) in fixtures() {
        for (step, want) in &steps {
            let mut workflow = real.clone();
            push_step(&mut workflow, "release", step.clone());
            assert_one(
                &format!("{name}: {step}"),
                &split.build_step_problems(&workflow),
                want,
            );
        }
        // A comment, a message that only names a tool, and the image build that COPYs.
        let mut workflow = real.clone();
        for script in [
            "# make would fetch code\ndocker buildx imagetools inspect x",
            "docker buildx build --target prebuilt --push .",
        ] {
            push_step(&mut workflow, "release", run(script));
        }
        assert_eq!(
            strings(&split.build_step_problems(&workflow)),
            Vec::<String>::new(),
            "{name}"
        );
    }
}

/// The negative control of `publisher_toolchain`: where the publisher may not set up the
/// toolchain, `rustup` and the toolchain actions in it are refused, and swarm-scheduler-exporter's
/// publisher, which sets it up, fails such a split; where it may, they pass.
#[test]
fn a_toolchain_in_a_publisher_that_may_not_set_one_up_is_refused() {
    let toolchain = [
        (
            run("rustup toolchain install --no-self-update"),
            "runs rustup",
        ),
        (
            uses("leinardi/gh-composite-actions/toolchain-recover@0"),
            "uses leinardi/gh-composite-actions/toolchain-recover@0",
        ),
        (
            uses("leinardi/gh-composite-actions/toolchain-record@0"),
            "uses leinardi/gh-composite-actions/toolchain-record@0",
        ),
    ];
    for (name, split, real) in fixtures() {
        for (step, want) in &toolchain {
            let mut workflow = real.clone();
            push_step(&mut workflow, "release", step.clone());
            let problems = split.build_step_problems(&workflow);
            if split.publisher_toolchain {
                assert_eq!(strings(&problems), Vec::<String>::new(), "{name}: {step}");
            } else {
                assert_one(&format!("{name}: {step}"), &problems, want);
            }
        }
    }
    let forbidding = ReleaseSplit {
        publisher_toolchain: false,
        ..SSE
    };
    let problems = strings(&forbidding.build_step_problems(&workflow(SSE_WORKFLOW)));
    for want in [
        "step \"Set up Rust\" runs rustup",
        "uses leinardi/gh-composite-actions/toolchain-recover@",
        "uses leinardi/gh-composite-actions/toolchain-record@",
    ] {
        assert!(
            problems.iter().any(|problem| problem.contains(want)),
            "{want}: {problems:#?}"
        );
    }
}

/// The negative control of `extra_build_actions`: a project's own build action is refused only
/// where it is listed.
#[test]
fn an_extra_build_action_in_the_publisher_is_refused() {
    let listing = ReleaseSplit {
        extra_build_actions: &["owner/build-web@"],
        ..BITGAUGE
    };
    let mut workflow = workflow(BITGAUGE_WORKFLOW);
    push_step(&mut workflow, "release", uses("Owner/build-web@0"));
    assert_one(
        "listed",
        &listing.build_step_problems(&workflow),
        "uses owner/build-web@0",
    );
    assert_eq!(
        strings(&BITGAUGE.build_step_problems(&workflow)),
        Vec::<String>::new()
    );
}

/// The negative control of what counts as privileged: the build job, given any one thing worth
/// stealing, is refused its own build; and a publisher read as unprivileged is a problem.
#[test]
fn a_build_job_with_access_is_refused() {
    let edits: [(&str, Edit); 5] = [
        ("a write", &|workflow| {
            workflow["jobs"]["build"]["permissions"]["packages"] = "write".into();
        }),
        ("an identity", &|workflow| {
            workflow["jobs"]["build"]["permissions"]["id-token"] = "write".into();
        }),
        ("every write", &|workflow| {
            workflow["jobs"]["build"]["permissions"] = "write-all".into();
        }),
        ("an environment", &|workflow| {
            workflow["jobs"]["build"]["environment"] = "release".into();
        }),
        ("inherited secrets", &|workflow| {
            workflow["jobs"]["build"]["secrets"] = "inherit".into();
        }),
    ];
    let assert_privileged = |what: &str, workflow: &Value| {
        assert!(
            strings(&SSE.build_step_problems(workflow))
                .iter()
                .any(|problem| problem.contains("the privileged build job")
                    && problem.ends_with("runs make")),
            "{what} is not read as privileged"
        );
        assert_eq!(SSE.build_job_problems(workflow).len(), 1, "{what}");
    };
    for (what, edit) in edits {
        let mut workflow = workflow(SSE_WORKFLOW);
        edit(&mut workflow);
        assert_privileged(what, &workflow);
    }
    for expression in [
        "${{ secrets.TOKEN }}",
        "${{ Secrets.TOKEN }}",
        "${{ secrets['TOKEN'] }}",
        "${{ toJSON(secrets) }}",
        "${{ format('{0}',\nsecrets.TOKEN) }}",
    ] {
        let mut workflow = workflow(SSE_WORKFLOW);
        workflow["jobs"]["build"]["env"]["TOKEN"] = expression.into();
        assert_privileged(expression, &workflow);
        let mut workflow = self::workflow(SSE_WORKFLOW);
        workflow["env"]["TOKEN"] = expression.into();
        assert_privileged(&format!("{expression} for every job"), &workflow);
    }
    // Text that only says the word reads no secret.
    let mut workflow = workflow(SSE_WORKFLOW);
    workflow["env"]["NOTE"] = "${{ github.sha }} holds no secrets".into();
    assert_eq!(
        strings(&SSE.build_step_problems(&workflow)),
        Vec::<String>::new()
    );
    // A publisher that holds nothing would leave the scan nothing to check.
    let read_only = self::workflow(
        "permissions:\n  contents: read\njobs:\n  release:\n    steps:\n      - run: make all\n",
    );
    assert_one(
        "read-only",
        &SSE.build_step_problems(&read_only),
        "not read as privileged",
    );
}

/// The negative control of the rest of the build job's rules, on each fixture.
#[test]
fn a_build_job_that_shares_state_is_refused() {
    let at = |workflow: &Value, wanted: &dyn Fn(&Value) -> bool| {
        workflow["jobs"]["build"]["steps"]
            .as_array()
            .and_then(|steps| steps.iter().position(wanted))
            .unwrap_or_else(|| panic!("the build job has no such step"))
    };
    let action = |prefix: &'static str| {
        move |step: &Value| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with(prefix))
        }
    };
    let edits: [(&str, Edit); 7] = [
        ("has permissions []", &|workflow| {
            workflow["jobs"]["build"]["permissions"] = Value::Null;
        }),
        ("logs in to a registry", &|workflow| {
            push_step(workflow, "build", uses("docker/login-action@0"));
        }),
        ("keeps its token in the checkout", &|workflow| {
            let checkout = at(workflow, &action("actions/checkout@"));
            workflow["jobs"]["build"]["steps"][checkout]["with"]["persist-credentials"] =
                Value::Null;
        }),
        ("a cache that is not the release's own", &|workflow| {
            let cache = at(workflow, &action("Swatinem/rust-cache@"));
            workflow["jobs"]["build"]["steps"][cache]["with"]["shared-key"] = "ci-static".into();
        }),
        ("a cache that is not the release's own", &|workflow| {
            let cache = at(workflow, &action("Swatinem/rust-cache@"));
            workflow["jobs"]["build"]["steps"][cache]["with"]["prefix-key"] = "ci".into();
        }),
        ("a cache that is not the release's own", &|workflow| {
            push_step(workflow, "build", uses("actions/cache@0"));
        }),
        ("does not run make rust-release-binaries", &|workflow| {
            let build = at(workflow, &|step| {
                step["run"]
                    .as_str()
                    .is_some_and(|run| run.contains("make rust-release-binaries "))
            });
            workflow["jobs"]["build"]["steps"][build]["run"] = "true".into();
        }),
    ];
    for (name, split, real) in fixtures() {
        for (want, edit) in &edits {
            let mut workflow = real.clone();
            edit(&mut workflow);
            assert_one(name, &split.build_job_problems(&workflow), want);
        }
    }
}

/// The negative control of each condition model, on the fixture that uses it: a job left behind
/// a skippable one, and a condition where `OnlyPublisher` allows none.
#[test]
fn a_job_a_skipped_one_skips_is_refused() {
    let dependabot: [(&str, usize, Edit); 3] = [
        ("build is skipped on a dispatch", 1, &|workflow| {
            replace(&mut workflow["jobs"]["build"]["if"], "!cancelled() && ", "");
        }),
        ("audit is skipped on a dispatch", 1, &|workflow| {
            workflow["jobs"]["audit"]["if"] = Value::Null;
        }),
        ("release is skipped on a dispatch", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                "!cancelled() && ",
                "",
            );
        }),
    ];
    let only_publisher: [(&str, usize, Edit); 3] = [
        ("build can be skipped", 1, &|workflow| {
            workflow["jobs"]["build"]["if"] = "${{ !inputs.dry_run }}".into();
        }),
        ("audit can be skipped", 1, &|workflow| {
            workflow["jobs"]["audit"]["if"] = "${{ !inputs.dry_run }}".into();
        }),
        ("release is skipped after a failed build", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                "!cancelled() && ",
                "",
            );
        }),
    ];
    let after_skippable: [(&str, usize, Edit); 3] = [
        ("build is skipped with a job before it", 1, &|workflow| {
            workflow["jobs"]["ci-green"]["if"] = "inputs.version != ''".into();
        }),
        // Both jobs after it, which have no condition of their own.
        ("ci-green is skipped with a job before it", 2, &|workflow| {
            workflow["jobs"]["guard"]["if"] = "inputs.version != ''".into();
        }),
        ("release is skipped with a job before it", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                "!cancelled() && ",
                "",
            );
        }),
    ];
    for (split, text, edits) in [
        (SSE, SSE_WORKFLOW, &dependabot),
        (BITGAUGE, BITGAUGE_WORKFLOW, &only_publisher),
        (RUNHOLD, RUNHOLD_WORKFLOW, &after_skippable),
    ] {
        for (want, count, edit) in edits {
            let mut workflow = workflow(text);
            edit(&mut workflow);
            let problems = strings(&split.condition_problems(&workflow));
            assert_eq!(problems.len(), *count, "{want}: {problems:#?}");
            assert!(
                problems.iter().any(|problem| problem.contains(want)),
                "{want}: {problems:#?}"
            );
        }
    }
    // The same job under another model: runhold's build has no condition, which a Dependabot
    // root does not reach and OnlyPublisher wants.
    let mut workflow = workflow(RUNHOLD_WORKFLOW);
    workflow["jobs"]["guard"]["if"] = "inputs.version != ''".into();
    let only = ReleaseSplit {
        conditions: ConditionModel::OnlyPublisher,
        ..RUNHOLD
    };
    assert_one(
        "only the publisher",
        &only.condition_problems(&workflow),
        "guard can be skipped",
    );
}

/// The negative control of the publisher's own conditions, on each fixture: each altered condition
/// is one problem, but for the top-level `||`, which voids every term of the publisher's.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of altered conditions, each with the problem it must give"
)]
fn a_condition_that_publishes_too_much_is_refused() {
    let edits: [(&str, usize, Edit); 13] = [
        (
            "build does not export the run attempt that ran it",
            1,
            &|workflow| {
                workflow["jobs"]["build"]["outputs"]["attempt"] = "1".into();
            },
        ),
        ("no step of build uploads the artifact", 1, &|workflow| {
            let steps = step_list(workflow, "build");
            let upload = steps
                .iter()
                .position(|step| {
                    step["uses"]
                        .as_str()
                        .is_some_and(|uses| uses.starts_with("actions/upload-artifact@"))
                })
                .unwrap_or_else(|| panic!("the build job uploads nothing"));
            replace(
                &mut steps[upload]["with"]["name"],
                "release-binaries-",
                "binaries-",
            );
        }),
        ("calls success()", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                "!cancelled()",
                "!cancelled() && success()",
            );
        }),
        ("calls failure()", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                "!cancelled()",
                "!cancelled() && !failure()",
            );
        }),
        ("depends on the result of build", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                " }}",
                " && needs['build'].result != 'failure' }}",
            );
        }),
        ("depends on the result of build", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                " }}",
                " && !contains(toJSON(needs), 'failure') }}",
            );
        }),
        ("depends on the result of build", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                " }}",
                " && !contains(needs.*.result, 'failure') }}",
            );
        }),
        ("does not require the success of ci-green", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                " && needs.ci-green.result == 'success'",
                "",
            );
        }),
        ("does not require the success of guard", 3, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                "${{ ",
                "${{ github.event_name == 'push' || ",
            );
        }),
        ("depends on the result of build", 1, &|workflow| {
            replace(
                &mut workflow["jobs"]["release"]["if"],
                " }}",
                " && needs.build.result == 'success' }}",
            );
        }),
        ("does not wait for build", 1, &|workflow| {
            workflow["jobs"]["release"]["needs"] = Value::from_iter(["guard", "ci-green"]);
        }),
        (
            "takes the artifact of a build that failed",
            1,
            &|workflow| {
                let at = position(workflow, "release", "Download the built binaries");
                replace(
                    &mut workflow["jobs"]["release"]["steps"][at]["if"],
                    " && needs.build.result == 'success'",
                    "",
                );
            },
        ),
        ("may take another attempt's artifact", 1, &|workflow| {
            let at = position(workflow, "release", "Download the built binaries");
            replace(
                &mut workflow["jobs"]["release"]["steps"][at]["with"]["name"],
                "-${{ needs.build.outputs.attempt }}",
                "",
            );
        }),
    ];
    for (name, split, real) in fixtures() {
        for (want, count, edit) in &edits {
            let mut workflow = real.clone();
            edit(&mut workflow);
            let problems = strings(&split.condition_problems(&workflow));
            assert_eq!(problems.len(), *count, "{name}: {want}: {problems:#?}");
            assert!(
                problems.iter().any(|problem| problem.contains(want)),
                "{name}: {want}: {problems:#?}"
            );
        }
    }
}

/// The negative control of the order, on each fixture: every publishing command, the project's
/// extra ones included, and an attestation, each in a step of its own before the wait for the
/// audit and before the tag gate, are refused.
#[test]
fn a_step_that_publishes_before_the_last_checks_is_refused() {
    let shared = [
        "git push origin v1",
        "cosign sign x",
        "docker buildx imagetools create -t a b",
        "gh release create v1",
        "gh release upload v1 x",
        "gh release edit v1 --draft=false",
    ];
    for (name, split, real) in fixtures() {
        let mut publishing: Vec<Value> = shared
            .iter()
            .chain(split.extra_publish_commands)
            .map(|command| run(command))
            .collect();
        publishing.push(uses("actions/attest-build-provenance@0"));
        for step in &publishing {
            for anchor in [AUDIT_WAIT, split.tag_gate] {
                let mut workflow = real.clone();
                insert_before(&mut workflow, anchor, step.clone());
                assert_one(
                    &format!("{name}: {step} before {anchor:?}"),
                    &split.order_problems(&workflow),
                    "publishes before the last checks",
                );
            }
        }
    }
    // An extra command is publishing only for the project that lists it.
    let mut workflow = workflow(SSE_WORKFLOW);
    insert_before(
        &mut workflow,
        AUDIT_WAIT,
        run("scripts/release-images.sh copy"),
    );
    assert_eq!(
        strings(&SSE.order_problems(&workflow)),
        Vec::<String>::new()
    );
}

/// The negative control of the last checks, on each fixture: a wait for the audit that a
/// condition can skip, a failure passes or another job satisfies, a step between it and the tag
/// gate, the tag gate moved before it, and a missing step.
#[test]
fn a_late_or_optional_last_check_is_refused() {
    for (name, split, real) in fixtures() {
        let tag_gate = split.tag_gate;
        let edits: [(&str, Edit); 6] = [
            ("the wait for the audit has if", &|workflow| {
                let at = position(workflow, "release", AUDIT_WAIT);
                workflow["jobs"]["release"]["steps"][at]["if"] = "inputs.dry_run".into();
            }),
            (
                "the wait for the audit has continue-on-error",
                &|workflow| {
                    let at = position(workflow, "release", AUDIT_WAIT);
                    workflow["jobs"]["release"]["steps"][at]["continue-on-error"] = true.into();
                },
            ),
            ("does not wait for the audit job", &|workflow| {
                let at = position(workflow, "release", AUDIT_WAIT);
                workflow["jobs"]["release"]["steps"][at]["with"]["job"] = "guard".into();
            }),
            (
                "is not the step right after the wait for the audit",
                &|workflow| {
                    insert_before(workflow, tag_gate, run("echo between"));
                },
            ),
            ("before", &|workflow| {
                move_before(workflow, tag_gate, AUDIT_WAIT);
            }),
            ("has no step", &|workflow| {
                let at = position(workflow, "release", AUDIT_WAIT);
                step_list(workflow, "release").remove(at);
            }),
        ];
        for (want, edit) in edits {
            let mut workflow = real.clone();
            edit(&mut workflow);
            assert_one(
                &format!("{name}: {want}"),
                &split.order_problems(&workflow),
                want,
            );
        }
    }
    // The tag gate moved before the wait: a check of its own reads the tags too early, a push
    // publishes too early.
    let mut workflow = workflow(SSE_WORKFLOW);
    move_before(&mut workflow, "Gate the tag", AUDIT_WAIT);
    assert_one(
        "sse",
        &SSE.order_problems(&workflow),
        "reads the remote's tags before the wait",
    );
    let mut workflow = self::workflow(RUNHOLD_WORKFLOW);
    move_before(&mut workflow, "Push the Git tag", AUDIT_WAIT);
    assert_one(
        "runhold",
        &RUNHOLD.order_problems(&workflow),
        "publishes before the last checks",
    );
}

/// Each plan fixture: its name, split and text, the assets and their `release-mode` names.
fn plan_fixtures() -> [(&'static str, ReleaseSplit<'static>, &'static str); 2] {
    [
        ("swarm-scheduler-exporter", SSE, SSE_WORKFLOW),
        ("bitgauge", BITGAUGE, BITGAUGE_WORKFLOW),
    ]
}

/// [`Assembly::plan_problems`] of `text`, the workflow of `app` (a binary for each of linux/amd64
/// and linux/arm64).
fn plan_problems(app: &str, split: &ReleaseSplit, text: &str) -> Vec<String> {
    let workflow = workflow(text);
    let amd64 = format!("{app}-linux-amd64");
    let arm64 = format!("{app}-linux-arm64");
    let entries = [format!("{app}@linux/amd64"), format!("{app}@linux/arm64")];
    let assembly = Assembly {
        workflow: &workflow,
        split,
        record: "Record the sha256 of each binary",
        assemble: "Assemble the release binaries",
        assets: &[amd64.as_str(), arm64.as_str()],
        settings: &["APP_NAME", "PLATFORMS"],
    };
    strings(&assembly.plan_problems(&entries.each_ref().map(String::as_str)))
}

/// The hand-over of swarm-scheduler-exporter's and bitgauge's workflows holds in every state a run
/// can publish from, and refuses what it should.
#[test]
fn the_plan_hand_over_holds_in_every_state() {
    for (app, split, text) in plan_fixtures() {
        assert_eq!(
            plan_problems(app, &split, text),
            Vec::<String>::new(),
            "{app}"
        );
    }
}

/// The negative control of [`Assembly::plan_problems`], on altered copies of each fixture: a
/// rebuild after a failed build, a binary the build did not record, a published `checksums.txt`
/// that differs and a binary that lost its mode each pass the step, and each is found; and entries
/// that do not name every asset are a problem of their own.
#[test]
fn a_plan_hand_over_that_lets_a_binary_through_is_refused() {
    for (app, split, text) in plan_fixtures() {
        for (from, to, want) in [
            (
                "  if [ \"$BUILD_RESULT\" != \"success\" ]; then",
                "  if false; then",
                "after a build that ended \"failure\"",
            ),
            (
                "  if [ -z \"$WANT\" ] || [ \"$GOT\" != \"$WANT\" ]; then",
                "  if [ -z \"$WANT\" ]; then",
                "another built",
            ),
            (
                "  if ! cmp -s \"$PUBLISHED\" dist/checksums.txt; then",
                "  if false; then",
                "a published checksums.txt that differs passes",
            ),
            ("  chmod 0755 \"dist/$asset\"", "  true", "has mode"),
            (
                "CHECKSUMS: ${{ steps.mode.outputs.checksums }}",
                "CHECKSUMS: upload",
                "does not read CHECKSUMS from the checksums output of release-mode",
            ),
            (
                "path: ${{ runner.temp }}/built",
                "path: built",
                "does not download to the BUILT",
            ),
            (
                "  if ! cmp -s \"$PUBLISHED\" dist/checksums.txt; then",
                "  if ! cmp -s <(sort \"$PUBLISHED\") <(sort dist/checksums.txt); then",
                "a published checksums.txt that differs passes",
            ),
            (
                "  if ! cmp -s \"$PUBLISHED\" dist/checksums.txt; then",
                "  if ! cmp -s \"$PUBLISHED\" dist/checksums.txt || [ ! -d \"$BUILT\" ]; then",
                "with no built/: the published checksums.txt that matches is refused",
            ),
            (
                "BUILT_SHA256SUMS: ${{ needs.build.outputs.sha256sums }}",
                "BUILT_SHA256SUMS: ''",
                "does not read BUILT_SHA256SUMS",
            ),
            (
                "sha256sums: ${{ steps.digests.outputs.sha256sums }}",
                "sha256sums: ${{ steps.other.outputs.sha256sums }}",
                "does not export the sha256sums output",
            ),
            (
                "  if [ \"$CHECKSUMS\" = \"verify\" ]; then",
                "  test -d \"$BUILT\"; if [ \"$CHECKSUMS\" = \"verify\" ]; then",
                "rebuilding nothing after a build that ended \"success\", with no built/: refused",
            ),
            (
                "  if [ \"$CHECKSUMS\" = \"verify\" ]; then",
                "  if [ \"$CHECKSUMS\" = \"verify\" ]; then chmod 0644 dist/*;",
                "verifying the published checksums.txt: dist/",
            ),
        ] {
            assert_eq!(text.matches(from).count(), 1, "{app}: {from:?}");
            let problems = plan_problems(app, &split, &text.replace(from, to));
            assert!(
                problems.iter().any(|problem| problem.contains(want)),
                "{app}: {to:?}: want {want:?}: {problems:#?}"
            );
        }
        // A record step that takes dist/ away is a problem, not a panic.
        let taken = "SUMS=$(cd dist && sha256sum \"${ASSETS[@]}\")";
        assert_eq!(text.matches(taken).count(), 1, "{app}");
        let problems = plan_problems(
            app,
            &split,
            &text.replace(taken, &format!("{taken} && rm -r dist")),
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("left no dist/ to hand over")),
            "{app}: {problems:#?}"
        );
        // Nor is a file in its place, which mv would hand over.
        let problems = plan_problems(
            app,
            &split,
            &text.replace(taken, &format!("{taken} && rm -r dist && touch dist")),
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("left no dist/ to hand over: not a directory")),
            "{app}: {problems:#?}"
        );
        // Without its digest check too, the step takes an earlier attempt's binary.
        let blind = text
            .replace(
                "  if [ \"$BUILD_RESULT\" != \"success\" ]; then",
                "  if false; then",
            )
            .replace(
                "  if [ -z \"$WANT\" ] || [ \"$GOT\" != \"$WANT\" ]; then",
                "  if false; then",
            );
        let problems = plan_problems(app, &split, &blind);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("is rebuilt after a build that ended \"failure\"")),
            "{app}: {problems:#?}"
        );
        let workflow = workflow(text);
        let assembly = Assembly {
            workflow: &workflow,
            split: &split,
            record: "Record the sha256 of each binary",
            assemble: "Assemble the release binaries",
            assets: &["a", "b"],
            settings: &[],
        };
        assert_one(
            app,
            &assembly.plan_problems(&["a@linux/amd64"]),
            "1 release-mode entries for 2 assets",
        );
    }
}

/// runhold's packaging script, a byte copy of scripts/release-images.sh at c4a5df1796ab.
const RUNHOLD_PACKAGING: &str = include_str!("../../tests/testdata/runhold.release-images.sh.txt");
/// The image tests, held to runhold's own tier rule.
const IMAGE_TEST: &str = "scripts/image-test.sh";

/// The negative control of the repository scripts a privileged job runs, on altered copies of
/// runhold's packaging script: an image build of another target, a build tool, another script the
/// scan cannot read, and one it can, which is scanned in turn. The image tests are read like any
/// script unless exempt, and runhold's own message names make unless its text is listed.
#[test]
fn a_build_in_the_packaging_script_is_refused() {
    let workflow = workflow(RUNHOLD_WORKFLOW);
    let scan = |split: &ReleaseSplit, packaging: &str, nested: Option<&str>, exempt: &[&str]| {
        let read = |file: &str| match file {
            "scripts/release-images.sh" => Some(packaging.to_owned()),
            "scripts/sqlx-prepare.sh" => nested.map(str::to_owned),
            _ => None,
        };
        split.script_scan_problems(&workflow, &read, exempt)
    };
    assert_eq!(
        strings(&scan(&RUNHOLD, RUNHOLD_PACKAGING, None, &[IMAGE_TEST])),
        Vec::<String>::new()
    );
    for (from, to, nested, want) in [
        (
            "--target prebuilt ",
            "--target runtime ",
            None,
            "script scripts/release-images.sh runs docker buildx build",
        ),
        (
            "\nstep_scan() {\n",
            "\nstep_scan() {\n  cargo build --release\n",
            None,
            "script scripts/release-images.sh runs cargo",
        ),
        (
            "\nstep_scan() {\n",
            "\nstep_scan() {\n  scripts/sqlx-prepare.sh\n",
            None,
            "script scripts/release-images.sh runs scripts/sqlx-prepare.sh, unread",
        ),
        (
            "\nstep_scan() {\n",
            "\nstep_scan() {\n  scripts/sqlx-prepare.sh\n",
            Some("#!/usr/bin/env bash\nnpm ci\n"),
            "script scripts/sqlx-prepare.sh runs npm",
        ),
    ] {
        assert_eq!(RUNHOLD_PACKAGING.matches(from).count(), 1, "{from:?}");
        let altered = RUNHOLD_PACKAGING.replacen(from, to, 1);
        assert_one(to, &scan(&RUNHOLD, &altered, nested, &[IMAGE_TEST]), want);
    }
    assert_one(
        "not exempt",
        &scan(&RUNHOLD, RUNHOLD_PACKAGING, None, &[]),
        "runs scripts/image-test.sh, unread",
    );
    let shared = ReleaseSplit {
        extra_tool_text: &[],
        ..RUNHOLD
    };
    assert_one(
        "runhold's message",
        &scan(&shared, RUNHOLD_PACKAGING, None, &[IMAGE_TEST]),
        "script scripts/release-images.sh runs make",
    );
}

/// What publishes is read from the commands of a script: a continued line is one command, a
/// comment that names one publishes nothing, and a configured command's spacing does not matter.
#[test]
fn a_publishing_command_is_read_as_the_shell_runs_it() {
    for (name, split, real) in fixtures() {
        let mut workflow = real.clone();
        insert_before(
            &mut workflow,
            AUDIT_WAIT,
            run("gh release \\\n  create v1 \\\n  dist/*"),
        );
        assert_one(
            name,
            &split.order_problems(&workflow),
            "publishes before the last checks",
        );
        let mut workflow = real.clone();
        insert_before(
            &mut workflow,
            AUDIT_WAIT,
            run("# then git push origin the tag\necho ready"),
        );
        assert_eq!(
            strings(&split.order_problems(&workflow)),
            Vec::<String>::new(),
            "{name}"
        );
    }
    let spaced = ReleaseSplit {
        extra_publish_commands: &["release-images.sh   copy"],
        ..SSE
    };
    let mut workflow = workflow(SSE_WORKFLOW);
    insert_before(
        &mut workflow,
        AUDIT_WAIT,
        run("scripts/release-images.sh copy x"),
    );
    assert_one(
        "spaced",
        &spaced.order_problems(&workflow),
        "publishes before the last checks",
    );
}

const RUNHOLD_ASSETS: [&str; 4] = [
    "controller-linux-amd64",
    "controller-linux-arm64",
    "agent-linux-amd64",
    "agent-linux-arm64",
];

/// The `gh` runhold's steps find: the assets of the release are the files of `assets/`, and no
/// directory is no release. Every attestation verifies: whether one is trusted is runhold's own
/// control (`a_published_binary_that_cannot_be_trusted_is_refused`).
const FAKE_GH: &str = r#"#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> gh-calls
case "$1 $2" in
  "release view")
    if [ ! -d assets ]; then echo "release not found" >&2; exit 1; fi
    ls assets
    ;;
  "release download") cp "assets/$5" "$7/" ;;
  "attestation verify") ;;
  *) exit 2 ;;
esac
"#;

/// What runhold's publisher finds: the mode `release-images.sh` decided, whether this is a dry run,
/// the assets of the GitHub release, when there is one, and how the build job ended.
#[derive(Clone, Copy, Debug)]
struct RunholdState<'state> {
    mode: &'state str,
    dry_run: bool,
    published: Option<&'state [&'state str]>,
    build_result: &'state str,
}

/// Runs runhold's steps that choose and assemble the binaries in `state`, after `tamper` changed
/// the built ones: the directory they ran in, or the output of the one that failed.
fn runhold_hand_over(
    assembly: &Assembly,
    state: &RunholdState,
    tamper: Tamper,
) -> Result<ScratchRepo, String> {
    let dir = ScratchRepo::new();
    dir.write("bin/gh", FAKE_GH);
    let (passed, output) = dir.run(std::path::Path::new("chmod"), &["0755", "bin/gh"]);
    assert!(passed, "{output}");
    if let Some(published) = state.published {
        dir.write("assets/checksums.txt", "");
        for asset in published {
            dir.write(&format!("assets/{asset}"), &format!("published {asset}\n"));
        }
    }
    let digests = assembly
        .record(&dir)
        .unwrap_or_else(|output| panic!("{output}"));
    let digests = if state.build_result == "success" {
        digests
    } else {
        String::new()
    };
    tamper(&dir);
    let dry_run = state.dry_run.to_string();
    let shared = [
        ("PUBLISHED", "published"),
        ("TAG", "v1.2.3"),
        ("GITHUB_SHA", "0123456789abcdef0123456789abcdef01234567"),
    ];
    let mut choose = vec![("MODE", state.mode), ("DRY_RUN", dry_run.as_str())];
    choose.extend(shared);
    let chosen = assembly.run_step(
        &dir,
        "release",
        "Decide which binaries to take from the build",
        &choose,
    )?;
    let rebuild = chosen
        .trim_end()
        .strip_prefix("rebuild=")
        .unwrap_or_else(|| panic!("not one rebuild value: {chosen}"))
        .to_owned();
    let mut environment = vec![("REBUILD", rebuild.as_str())];
    environment.extend(shared);
    assembly
        .assemble(&dir, state.build_result, &digests, &environment)
        .map(|()| dir)
}

fn runhold_assembly(workflow: &Value) -> Assembly<'_> {
    Assembly {
        workflow,
        split: &RUNHOLD,
        record: "Record the sha256 of each binary",
        assemble: "Assemble the release binaries",
        assets: &RUNHOLD_ASSETS,
        settings: &["BINARIES", "PLATFORMS", "SIGNER_WORKFLOW"],
    }
}

/// Every state runhold's run can publish from: a fresh release and a dry run, which take every
/// binary from the build and ask GitHub nothing; a recovery with no release or an empty one; one
/// that lacks any single binary, where the published ones win over those just built; and one that
/// rebuilds nothing, however the build job ended.
#[test]
fn every_recoverable_state_of_the_list_assembles_the_binaries() {
    let workflow = workflow(RUNHOLD_WORKFLOW);
    let assembly = runhold_assembly(&workflow);
    let state = |mode, published, build_result| RunholdState {
        mode,
        dry_run: false,
        published,
        build_result,
    };
    let dry_run = RunholdState {
        dry_run: true,
        ..state("fresh", Some(&RUNHOLD_ASSETS[..]), "success")
    };
    for state in [state("fresh", None, "success"), dry_run] {
        let dir = runhold_hand_over(&assembly, &state, &|_| ())
            .unwrap_or_else(|output| panic!("{state:?}: {output}"));
        assert_eq!(
            strings(&assembly.dist_problems(&dir, &RUNHOLD_ASSETS)),
            Vec::<String>::new(),
            "{state:?}"
        );
        assert!(!dir.path().join("gh-calls").exists(), "{state:?} ran gh");
    }
    let mut cases = vec![
        (state("publish", None, "success"), RUNHOLD_ASSETS.to_vec()),
        (
            state("publish", Some(&[]), "success"),
            RUNHOLD_ASSETS.to_vec(),
        ),
        (state("reuse", None, "success"), RUNHOLD_ASSETS.to_vec()),
    ];
    let others: Vec<Vec<&str>> = RUNHOLD_ASSETS
        .iter()
        .map(|missing| {
            RUNHOLD_ASSETS
                .into_iter()
                .filter(|asset| asset != missing)
                .collect()
        })
        .collect();
    for (missing, published) in RUNHOLD_ASSETS.iter().zip(&others) {
        for mode in ["publish", "reuse"] {
            cases.push((state(mode, Some(published), "success"), vec![*missing]));
        }
    }
    for build_result in ["success", "failure", "cancelled", "skipped"] {
        for mode in ["publish", "reuse"] {
            cases.push((state(mode, Some(&RUNHOLD_ASSETS), build_result), Vec::new()));
        }
    }
    for (state, from_build) in cases {
        let dir = runhold_hand_over(&assembly, &state, &|_| ())
            .unwrap_or_else(|output| panic!("{state:?}: {output}"));
        assert_eq!(
            strings(&assembly.dist_problems(&dir, &from_build)),
            Vec::<String>::new(),
            "{state:?}"
        );
        // A run that rebuilds nothing downloads no artifact.
        if from_build.is_empty() {
            let unbuilt: Tamper = &|dir| {
                std::fs::remove_dir_all(dir.path().join("built"))
                    .unwrap_or_else(|error| panic!("built/: {error}"));
            };
            let dir = runhold_hand_over(&assembly, &state, unbuilt)
                .unwrap_or_else(|output| panic!("{state:?} with no built/: {output}"));
            assert_eq!(
                strings(&assembly.dist_problems(&dir, &[])),
                Vec::<String>::new(),
                "{state:?} with no built/"
            );
        }
    }
}

/// The negative control of runhold's hand-over: a binary that must come from the build stops the
/// run when that job did not succeed, even beside an earlier attempt's, and when it is not the one
/// the job recorded, or is missing.
#[test]
fn a_binary_the_build_did_not_hand_over_is_refused_by_the_list() {
    let workflow = workflow(RUNHOLD_WORKFLOW);
    let assembly = runhold_assembly(&workflow);
    for build_result in ["failure", "cancelled", "skipped", ""] {
        for (mode, published) in [("fresh", None), ("reuse", Some(&RUNHOLD_ASSETS[..3]))] {
            let state = RunholdState {
                mode,
                dry_run: false,
                published,
                build_result,
            };
            let output = runhold_hand_over(&assembly, &state, &|_| ())
                .expect_err("an earlier attempt's binary passed");
            let want = format!("which ended '{build_result}'");
            assert!(output.contains(&want), "{state:?}: {output}");
        }
    }
    let fresh = RunholdState {
        mode: "fresh",
        dry_run: false,
        published: None,
        build_result: "success",
    };
    for asset in RUNHOLD_ASSETS {
        let file = format!("built/{asset}");
        let tampers: [(&str, Tamper); 2] = [
            ("is not the one the build job recorded", &|dir| {
                dir.write(&file, "other\n");
            }),
            ("No such file or directory", &|dir| {
                std::fs::remove_file(dir.path().join(&file))
                    .unwrap_or_else(|error| panic!("{file}: {error}"));
            }),
        ];
        for (want, tamper) in tampers {
            let output =
                runhold_hand_over(&assembly, &fresh, tamper).expect_err("a tampered binary passed");
            assert!(output.contains(want), "{asset}: {want}: {output}");
        }
    }
}

/// The negative control of a Dependabot root that is gone, or that no job needs: the check would
/// find no job behind it and pass on nothing.
#[test]
fn a_dependabot_root_that_reaches_nothing_is_refused() {
    let mut workflow = workflow(SSE_WORKFLOW);
    let jobs = workflow["jobs"]
        .as_object_mut()
        .unwrap_or_else(|| panic!("no jobs"));
    jobs.remove("dependabot");
    let problems = strings(&SSE.condition_problems(&workflow));
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("there is no dependabot job")),
        "{problems:#?}"
    );
    let unneeded = ReleaseSplit {
        conditions: ConditionModel::DependabotRoot("audit"),
        ..SSE
    };
    assert_one(
        "a root nothing needs",
        &unneeded.condition_problems(&self::workflow(SSE_WORKFLOW)),
        "no job needs audit",
    );
}

/// The negative control of the publisher's own condition under `OnlyPublisher`: `always()` in place
/// of `!cancelled()` would publish after a cancelled run.
#[test]
fn an_only_publisher_that_runs_after_a_cancellation_is_refused() {
    let mut workflow = workflow(BITGAUGE_WORKFLOW);
    replace(
        &mut workflow["jobs"]["release"]["if"],
        "!cancelled()",
        "always()",
    );
    assert_one(
        "always()",
        &BITGAUGE.condition_problems(&workflow),
        "release is skipped after a failed build, or runs after a cancellation",
    );
}

/// The negative control of `tag_gate_pushes`: a push that no longer publishes leaves its gate
/// checking nothing, and a check of its own that publishes is the push it should come before.
#[test]
fn a_tag_gate_that_is_not_what_it_claims_is_refused() {
    let mut workflow = workflow(RUNHOLD_WORKFLOW);
    let at = position(&workflow, "release", "Push the Git tag");
    workflow["jobs"]["release"]["steps"][at]["run"] = "echo".into();
    assert_one(
        "runhold",
        &RUNHOLD.order_problems(&workflow),
        "publishes nothing",
    );
    let mut workflow = self::workflow(SSE_WORKFLOW);
    let at = position(&workflow, "release", "Gate the tag");
    workflow["jobs"]["release"]["steps"][at]["run"] = "git push origin v1".into();
    assert_one(
        "sse",
        &SSE.order_problems(&workflow),
        "is a check of its own and publishes",
    );
}

/// The helpers a project uses to run [`ReleaseSplit::script_problems`] over the repository scripts
/// its privileged jobs run: a script named in a comment is none, one on a continued line is one, and
/// only a privileged job is read as one.
#[test]
fn the_repository_scripts_of_a_privileged_job_are_found() {
    let found = repository_scripts(
        "# scripts/old.sh is gone\nscripts/release-images.sh \\\n  copy && ./scripts/x/y.sh\n\
         \"${repo_root}/scripts/image-test.sh\" '$ROOT/scripts/q.sh' deployments/scripts/no.sh \
         .github/scripts/no.sh\n",
    );
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [
            "scripts/image-test.sh",
            "scripts/q.sh",
            "scripts/release-images.sh",
            "scripts/x/y.sh"
        ]
    );
    assert_eq!(commands("a \\\n b\n# c\nd"), ["a  b", "d"]);
    // A word split by a continuation is one word.
    assert_eq!(commands("car\\\ngo build"), ["cargo build"]);
    let workflow = workflow(RUNHOLD_WORKFLOW);
    assert!(privileged(&workflow, &workflow["jobs"]["release"]));
    assert!(!privileged(&workflow, &workflow["jobs"]["build"]));
}

/// The negative control of [`Assembly::dist_problems`]: another binary, one that lost its mode, and
/// a `checksums.txt` that does not list them all are each one problem.
#[test]
fn an_assembled_dist_that_is_not_the_hand_over_is_refused() {
    let assets = ["app-linux-amd64", "app-linux-arm64"];
    let workflow = workflow(SSE_WORKFLOW);
    let assembly = Assembly {
        workflow: &workflow,
        split: &SSE,
        record: "",
        assemble: "",
        assets: &assets,
        settings: &[],
    };
    let dist = || {
        let dir = ScratchRepo::new();
        for asset in assets {
            dir.write(&format!("dist/{asset}"), &format!("built {asset}\n"));
        }
        let (passed, output) = dir.run(
            std::path::Path::new("bash"),
            &["-c", "cd dist && chmod 0755 app-* && sha256sum app-linux-amd64 app-linux-arm64 > checksums.txt"],
        );
        assert!(passed, "{output}");
        dir
    };
    assert_eq!(
        strings(&assembly.dist_problems(&dist(), &assets)),
        Vec::<String>::new()
    );
    let edits: [(&str, Tamper); 3] = [
        ("dist/app-linux-arm64: reads", &|dir| {
            dir.write("dist/app-linux-arm64", "built app-linux-arm64\n");
        }),
        ("has mode 644", &|dir| {
            let (passed, output) = dir.run(
                std::path::Path::new("chmod"),
                &["0644", "dist/app-linux-amd64"],
            );
            assert!(passed, "{output}");
        }),
        ("dist/checksums.txt", &|dir| {
            dir.write("dist/checksums.txt", "");
        }),
    ];
    for (want, edit) in edits {
        let dir = dist();
        edit(&dir);
        // The first edit leaves the bytes, so the binary reads as built where published was wanted.
        let from_build: &[&str] = if want.starts_with("dist/app-linux-arm64") {
            &assets[..1]
        } else {
            &assets
        };
        assert_one(want, &assembly.dist_problems(&dir, from_build), want);
    }
    let missing = assembly.run_step(&dist(), "release", "No such step", &[]);
    assert!(missing.is_err_and(|error| error.contains("has no step")));
    // An asset whose name holds a space is one argument of sha256sum.
    let spaced = ["app one", "app two"];
    let dir = ScratchRepo::new();
    for asset in spaced {
        dir.write(&format!("dist/{asset}"), &format!("built {asset}\n"));
    }
    let (passed, output) = dir.run(
        std::path::Path::new("bash"),
        &[
            "-c",
            "cd dist && chmod 0755 app\\ * && sha256sum 'app one' 'app two' > checksums.txt",
        ],
    );
    assert!(passed, "{output}");
    let assembly = Assembly {
        assets: &spaced,
        ..assembly
    };
    assert_eq!(
        strings(&assembly.dist_problems(&dir, &spaced)),
        Vec::<String>::new()
    );
}

/// The negative control of the publisher that no Dependabot root reaches: its implicit
/// `success()` skips it after a failed build, which `!cancelled()` and its gates do not.
#[test]
fn a_publisher_a_failed_build_skips_is_refused() {
    let text = "jobs:\n  gate:\n    runs-on: x\n  notify:\n    needs: [gate]\n    if: always()\n    \
                runs-on: x\n  guard:\n    runs-on: x\n  build:\n    runs-on: x\n    outputs:\n      \
                attempt: ${{ github.run_attempt }}\n    steps:\n      - uses: actions/upload-artifact@0\n        \
                with:\n          name: bin-${{ github.run_attempt }}\n  release:\n    \
                needs: [guard, build]\n    if: ${{ needs.guard.result == 'success' }}\n    \
                runs-on: x\n    steps:\n      - name: Download the built binaries\n        \
                if: ${{ needs.build.result == 'success' }}\n        with:\n          \
                name: bin-${{ needs.build.outputs.attempt }}\n";
    let split = ReleaseSplit {
        gates: &["guard"],
        conditions: ConditionModel::DependabotRoot("gate"),
        ..SSE
    };
    assert_one(
        "implicit success()",
        &split.condition_problems(&workflow(text)),
        "release is skipped after a failed build",
    );
    let survives = text.replace("if: ${{ needs.guard", "if: ${{ !cancelled() && needs.guard");
    assert_eq!(
        strings(&split.condition_problems(&workflow(&survives))),
        Vec::<String>::new()
    );
}

/// The record step's output is read before its `dist/` is handed over, and a second record in the
/// same directory is refused rather than nesting `built/dist/`.
#[test]
fn a_record_is_read_before_the_hand_over_and_runs_once() {
    let workflow = workflow(SSE_WORKFLOW);
    let record = "Record the sha256 of each binary";
    let assembly = Assembly {
        workflow: &workflow,
        split: &SSE,
        record,
        assemble: "Assemble the release binaries",
        assets: &[
            "swarm-scheduler-exporter-linux-amd64",
            "swarm-scheduler-exporter-linux-arm64",
        ],
        settings: &["APP_NAME", "PLATFORMS"],
    };
    let dir = ScratchRepo::new();
    let first = assembly.record(&dir);
    assert!(first.is_ok(), "{first:?}");
    let again = assembly.record(&dir);
    assert!(
        again
            .as_ref()
            .is_err_and(|error| error.contains("built/ is already there")),
        "{again:?}"
    );
    assert!(!dir.path().join("built/dist").exists());
    let mut silent = workflow.clone();
    let at = position(&silent, "build", record);
    silent["jobs"]["build"]["steps"][at]["run"] = "true".into();
    let dir = ScratchRepo::new();
    let unread = Assembly {
        workflow: &silent,
        ..assembly
    }
    .record(&dir);
    assert!(
        unread
            .as_ref()
            .is_err_and(|error| error.contains("not one sha256sums value")),
        "{unread:?}"
    );
    assert!(dir.path().join("dist").exists() && !dir.path().join("built").exists());
}

/// The repository scripts a privileged step runs are found from its working directory: its own,
/// its job's default or the workflow's; a variable's directory roots one; and a directory this
/// check cannot place is a problem.
#[test]
fn the_scripts_of_a_step_are_found_from_its_working_directory() {
    let text = "permissions:\n  contents: write\ndefaults:\n  run:\n    working-directory: wf\n\
                jobs:\n  own:\n    runs-on: x\n    steps:\n      - name: own\n        \
                working-directory: ./sub/\n        run: scripts/a.sh && $ROOT/scripts/d.sh\n  \
                job:\n    runs-on: x\n    defaults:\n      run:\n        working-directory: tools\n    \
                steps:\n      - name: job default\n        run: ./scripts/b.sh\n  workflow:\n    \
                runs-on: x\n    steps:\n      - name: workflow default\n        \
                run: bash scripts/c.sh\n      - name: expression\n        \
                working-directory: ${{ inputs.dir }}\n        run: scripts/e.sh\n      \
                - name: up\n        working-directory: ..\n        run: scripts/f.sh\n";
    let read = std::cell::RefCell::new(Vec::new());
    let problems = strings(&SSE.script_scan_problems(
        &workflow(text),
        &|script| {
            read.borrow_mut().push(script.to_owned());
            Some(if script == "sub/scripts/a.sh" {
                "scripts/g.sh\n".to_owned()
            } else {
                String::new()
            })
        },
        &[],
    ));
    let mut read = read.into_inner();
    read.sort();
    assert_eq!(
        read,
        [
            "scripts/d.sh",
            "sub/scripts/a.sh",
            "sub/scripts/g.sh",
            "tools/scripts/b.sh",
            "wf/scripts/c.sh"
        ]
    );
    assert_eq!(problems.len(), 2, "{problems:#?}");
    assert!(
        problems
            .iter()
            .all(|problem| problem.contains("so the scripts it runs cannot be established")),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("\"${{ inputs.dir }}\"")),
        "{problems:#?}"
    );
}

/// A step runs as GitHub runs it: `bash -e` when it names no shell, `bash --noprofile --norc -eo
/// pipefail` when it names bash, and any other shell, its own or a default, is refused.
#[test]
fn a_step_runs_in_the_shell_github_gives_it() {
    let text = "jobs:\n  j:\n    runs-on: x\n    steps:\n      - name: errexit\n        \
                run: |\n          false\n          echo reached\n      - name: pipe\n        \
                run: |\n          false | true\n          echo reached\n      - name: pipefail\n        \
                shell: bash\n        run: |\n          false | true\n          echo reached\n      \
                - name: python\n        shell: python\n        run: print(1)\n  k:\n    \
                runs-on: x\n    defaults:\n      run:\n        shell: sh\n    steps:\n      \
                - name: sh\n        run: echo\n";
    let workflow = workflow(text);
    let assembly = Assembly {
        workflow: &workflow,
        split: &SSE,
        record: "",
        assemble: "",
        assets: &[],
        settings: &[],
    };
    let dir = ScratchRepo::new();
    let errexit = assembly.run_step(&dir, "j", "errexit", &[]);
    assert!(errexit.is_err(), "{errexit:?}");
    let pipe = assembly.run_step(&dir, "j", "pipe", &[]);
    assert!(pipe.is_ok(), "{pipe:?}");
    let pipefail = assembly.run_step(&dir, "j", "pipefail", &[]);
    assert!(pipefail.is_err(), "{pipefail:?}");
    for (job, step, shell) in [("j", "python", "\"python\""), ("k", "sh", "\"sh\"")] {
        let refused = assembly.run_step(&dir, job, step, &[]);
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.contains(&format!("runs in the shell {shell}"))),
            "{refused:?}"
        );
    }
}

/// A record step that writes two `sha256sums` values is refused rather than read as one.
#[test]
fn a_record_of_two_values_is_refused() {
    let mut workflow = workflow(SSE_WORKFLOW);
    let record = "Record the sha256 of each binary";
    let at = position(&workflow, "build", record);
    workflow["jobs"]["build"]["steps"][at]["run"] = "{ echo 'sha256sums<<EOF'; echo a; echo EOF; \
         echo 'sha256sums<<EOF'; echo b; echo EOF; } >> \"$GITHUB_OUTPUT\"\n"
        .into();
    let assembly = Assembly {
        workflow: &workflow,
        split: &SSE,
        record,
        assemble: "",
        assets: &["app"],
        settings: &[],
    };
    let two = assembly.record(&ScratchRepo::new());
    assert!(
        two.as_ref()
            .is_err_and(|error| error.contains("not one sha256sums value")),
        "{two:?}"
    );
}

/// The negative control of the tag gate's own tolerance and of a push with options: a gate that
/// may fail, and a `git push` with an option before the remote ahead of the last checks.
#[test]
fn a_gate_that_may_fail_or_an_early_push_is_refused() {
    let mut workflow = workflow(SSE_WORKFLOW);
    let at = position(&workflow, "release", "Gate the tag");
    workflow["jobs"]["release"]["steps"][at]["continue-on-error"] = true.into();
    assert_one(
        "continue-on-error",
        &SSE.order_problems(&workflow),
        "\"Gate the tag\" has continue-on-error: true",
    );
    let mut workflow = self::workflow(SSE_WORKFLOW);
    let at = position(&workflow, "release", "Gate the tag");
    workflow["jobs"]["release"]["steps"][at]["if"] = "inputs.dry_run".into();
    assert_one(
        "a gate the push does not imply",
        &SSE.order_problems(&workflow),
        "\"Push the tag\" can push the tag where it does not run, \"Gate the tag\"",
    );
    // A status function lets the push run after the gate failed.
    let mut workflow = self::workflow(SSE_WORKFLOW);
    let at = position(&workflow, "release", "Push the tag");
    replace(
        &mut workflow["jobs"]["release"]["steps"][at]["if"],
        "${{ ",
        "${{ always() && ",
    );
    assert_one(
        "always()",
        &SSE.order_problems(&workflow),
        "\"Push the tag\" can push the tag after it fails, \"Gate the tag\"",
    );
    let mut workflow = self::workflow(SSE_WORKFLOW);
    insert_before(
        &mut workflow,
        AUDIT_WAIT,
        run("git push --atomic origin v1"),
    );
    assert_one(
        "git push --atomic",
        &SSE.order_problems(&workflow),
        "publishes before the last checks",
    );
}

/// A step runs from its working directory, with the harness's `GITHUB_OUTPUT` at the root; one
/// the harness cannot place is refused.
#[test]
fn a_step_runs_from_its_working_directory() {
    let text = "jobs:\n  j:\n    runs-on: x\n    steps:\n      - name: tools\n        \
                working-directory: tools\n        run: basename \"$PWD\" >> \"$GITHUB_OUTPUT\"\n      \
                - name: where\n        working-directory: tools\n        run: echo \"$PWD\" >> \"$GITHUB_OUTPUT\"\n      \
                - name: expression\n        working-directory: ${{ inputs.dir }}\n        run: echo\n";
    let workflow = workflow(text);
    let assembly = Assembly {
        workflow: &workflow,
        split: &SSE,
        record: "",
        assemble: "",
        assets: &[],
        settings: &[],
    };
    let dir = ScratchRepo::new();
    let missing = assembly.run_step(&dir, "j", "tools", &[]);
    assert!(
        missing
            .as_ref()
            .is_err_and(|error| error.contains("which does not exist")),
        "{missing:?}"
    );
    dir.write("tools/.keep", "");
    let tools = assembly.run_step(&dir, "j", "tools", &[]);
    assert_eq!(tools, Ok("tools\n".to_owned()));
    // CDPATH does not take the step elsewhere.
    dir.write("other/tools/.keep", "");
    let other = dir.path().join("other").to_string_lossy().into_owned();
    let found = assembly.run_step(&dir, "j", "where", &[("CDPATH", other.as_str())]);
    assert_eq!(
        found,
        Ok(format!("{}\n", dir.path().join("tools").display()))
    );
    let unplaced = assembly.run_step(&dir, "j", "expression", &[]);
    assert!(
        unplaced
            .as_ref()
            .is_err_and(|error| error.contains("which this harness cannot place")),
        "{unplaced:?}"
    );
}

/// One script run from two working directories is read from each: what it runs is found from
/// either.
#[test]
fn a_script_run_from_two_directories_is_read_from_each() {
    let text = "permissions:\n  contents: write\njobs:\n  release:\n    runs-on: x\n    steps:\n      \
                - name: one\n        working-directory: one\n        run: $ROOT/scripts/shared.sh\n      \
                - name: two\n        working-directory: two\n        run: $ROOT/scripts/shared.sh\n";
    let read = std::cell::RefCell::new(Vec::new());
    let problems = strings(&SSE.script_scan_problems(
        &workflow(text),
        &|script| {
            read.borrow_mut().push(script.to_owned());
            Some(if script == "scripts/shared.sh" {
                "scripts/helper.sh\n".to_owned()
            } else {
                String::new()
            })
        },
        &[],
    ));
    assert_eq!(problems, Vec::<String>::new());
    let mut read = read.into_inner();
    read.sort();
    read.dedup();
    assert_eq!(
        read,
        [
            "one/scripts/helper.sh",
            "scripts/shared.sh",
            "two/scripts/helper.sh"
        ]
    );
}

/// A repository script named under an expression's directory is a problem: no one can tell which
/// file it is.
#[test]
fn a_script_under_an_expression_is_refused() {
    let text = "permissions:\n  contents: write\njobs:\n  release:\n    runs-on: x\n    steps:\n      \
                - name: one\n        run: bash \"${{ github.workspace }}/scripts/x.sh\"\n";
    assert_one(
        "expression",
        &SSE.script_scan_problems(&workflow(text), &|_| Some(String::new()), &[]),
        "runs scripts/x.sh under an expression, which this check cannot resolve",
    );
}
