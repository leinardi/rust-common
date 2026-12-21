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

//! The negative controls of the application checks.
//!
//! Extracted from cautes/meta/tests/version.rs, screenshots.rs and translations.rs at af4d8863b5cf.

use super::{Source, VersionFiles, screenshot_problems, string_continuation_problems};
use crate::scratch::ScratchRepo;
use crate::strings;

fn manifest(version: &str) -> String {
    format!(
        "[workspace]\nmembers = [\".\"]\n\n[package]\nname = \"app\"\nversion = \"{version}\"\n"
    )
}

/// A lock file with the app next to a member at `0.0.0`.
fn lock(version: &str) -> String {
    format!(
        "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"{version}\"\n\n[[package]]\nname = \
         \"device\"\nversion = \"0.0.0\"\n"
    )
}

fn meson(version: &str) -> String {
    format!(
        "# The app.\nproject(\n    'app',\n    'rust',\n    version: '{version}',\n    \
         meson_version: '>= 1.1',\n)\n\ndependency('gtk4', version: '>= 4.22')\n"
    )
}

fn metainfo(releases: &[&str]) -> String {
    let entries: Vec<String> = releases
        .iter()
        .map(|version| format!("    <release version=\"{version}\" date=\"2026-11-02\"/>\n"))
        .collect();
    format!(
        "<component>\n  <!-- <release version=\"9.9.9\"/> -->\n  <releases>\n{}  \
         </releases>\n</component>\n",
        entries.concat()
    )
}

fn problems(manifest: &str, lock: &str, meson: &str, metainfo: &str) -> Vec<String> {
    let source = |file, content| Source { file, content };
    strings(
        &VersionFiles {
            package: "app",
            manifest: source("Cargo.toml", manifest),
            lock: source("Cargo.lock", lock),
            meson: source("meson.build", meson),
            metainfo: source("app.metainfo.xml", metainfo),
        }
        .problems(),
    )
}

fn at(version: &str, releases: &[&str]) -> Vec<String> {
    problems(
        &manifest(version),
        &lock(version),
        &meson(version),
        &metainfo(releases),
    )
}

#[test]
fn one_version_is_accepted() {
    for (version, releases) in [
        ("0.0.0", &["0.7.6", "0.7.5"][..]),
        ("0.0.0", &[]),
        ("1.0.0", &["1.0.0", "0.7.6"]),
    ] {
        assert_eq!(at(version, releases), Vec::<String>::new(), "{version}");
    }
    for (build, info) in [
        (
            "project('app', 'rust', version: '1.0.0')\n".to_owned(),
            metainfo(&["1.0.0"]),
        ),
        (
            "project('app', # version: '2.0.0'\n  version : '1.0.0', default_options: ['x=1'])\n"
                .to_owned(),
            metainfo(&["1.0.0"]),
        ),
        (
            meson("1.0.0"),
            "<releases><release version='1.0.0'/></releases>".to_owned(),
        ),
        (
            meson("1.0.0"),
            "<releases><release version = \"1.0.0\"/></releases>".to_owned(),
        ),
    ] {
        assert_eq!(
            problems(&manifest("1.0.0"), &lock("1.0.0"), &build, &info),
            Vec::<String>::new(),
            "{build}{info}"
        );
    }
    let reordered = "<releases>\n<release date=\"2026-11-02\" version=\"1.0.0\">\n</releases>\n";
    assert_eq!(
        problems(
            &manifest("1.0.0"),
            &lock("1.0.0"),
            &meson("1.0.0"),
            reordered
        ),
        Vec::<String>::new()
    );
}

#[test]
fn a_version_that_differs_is_refused() {
    let released = metainfo(&["1.0.1"]);
    let (toml, locked, built) = (manifest("1.0.1"), lock("1.0.1"), meson("1.0.1"));
    for (found, want) in [
        (
            problems(&toml, &lock("1.0.0"), &built, &released),
            "Cargo.lock: the version is 1.0.0, but Cargo.toml says 1.0.1",
        ),
        (
            problems(&toml, &locked, &meson("1.0.0"), &released),
            "meson.build: the version is 1.0.0, but Cargo.toml says 1.0.1",
        ),
        (
            problems(
                &manifest("0.0.0"),
                &lock("0.0.0"),
                &meson("0.0.0"),
                "<release version='0.0.0'/>",
            ),
            "app.metainfo.xml: has a <release> for 0.0.0, the version of no release",
        ),
        (
            at("1.0.1", &["1.0.0", "1.0.1"]),
            "app.metainfo.xml: the newest <release> is 1.0.0, but the version is 1.0.1",
        ),
        (
            at("1.0.1", &[]),
            "app.metainfo.xml: has no <release> for the version 1.0.1",
        ),
        (
            at("0.0.0", &["0.0.0"]),
            "app.metainfo.xml: has a <release> for 0.0.0, the version of no release",
        ),
        (
            problems(&toml, "version = 4\n", &built, &released),
            "Cargo.lock: has 0 versions of app, want one",
        ),
        (
            problems(&toml, &locked, "project(\n    'app',\n)\n", &released),
            "meson.build: project() has 0 versions, want one",
        ),
        (
            problems(&toml, &locked, "x = 1\n", &released),
            "meson.build: does not open with a project() call",
        ),
        (
            problems("[workspace]\n", &locked, &built, &released),
            "Cargo.toml: has no [package] version",
        ),
    ] {
        assert_eq!(found, [want]);
    }
    assert!(problems("[", &locked, &built, &released)[0].starts_with("Cargo.toml: parse: "));
}

const METAINFO: &str = "data/app.metainfo.xml";
const SHOTS: &str = "data/screenshots";

/// A repository whose metainfo has these images and which tracks these files.
fn pictures(images: &[&str], files: &[(&str, &str)]) -> Vec<String> {
    let scratch = ScratchRepo::new();
    let images: Vec<String> = images
        .iter()
        .map(|url| format!("<screenshot><image>{url}</image></screenshot>\n"))
        .collect();
    scratch.write(METAINFO, &images.concat());
    for (path, content) in files {
        scratch.write(path, content);
    }
    scratch.git(&["add", "-A"]);
    strings(&screenshot_problems(&scratch.repo(), METAINFO, SHOTS))
}

#[test]
fn screenshots_are_committed_pngs() {
    // The signature's first byte is no UTF-8 text, so the good picture is written apart.
    let scratch = ScratchRepo::new();
    scratch.write(
        METAINFO,
        "<image type=\"source\">https://example.org/main/data/screenshots/main.png</image>\n",
    );
    scratch.write("data/screenshots/README.md", "");
    std::fs::write(
        scratch.path().join("data/screenshots/main.png"),
        b"\x89PNG\r\n\x1a\nrest",
    )
    .unwrap();
    scratch.git(&["add", "-A"]);
    assert_eq!(screenshot_problems(&scratch.repo(), METAINFO, SHOTS), []);

    // The same picture through a link is not committed.
    let (shot, outside) = (
        scratch.path().join("data/screenshots/main.png"),
        scratch.path().join("outside.png"),
    );
    std::fs::rename(&shot, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &shot).unwrap();
    scratch.git(&["add", "-A"]);
    assert_eq!(
        strings(&screenshot_problems(&scratch.repo(), METAINFO, SHOTS)),
        ["data/screenshots/main.png: is not a PNG"]
    );

    let url = "https://example.org/main/data/screenshots/main.png";
    for (images, files, want) in [
        (
            &[url][..],
            &[][..],
            &["data/app.metainfo.xml: names data/screenshots/main.png, which git does not have"][..],
        ),
        (
            &[url],
            &[("data/screenshots/main.png", "GIF89a")],
            &["data/screenshots/main.png: is not a PNG"],
        ),
        (
            &["https://example.org/other/main.png"],
            &[("data/screenshots/main.png", "")],
            &[
                "data/app.metainfo.xml: the image https://example.org/other/main.png is no PNG in \
                 data/screenshots",
                "data/screenshots/main.png: is in no <screenshot> of data/app.metainfo.xml",
            ],
        ),
        (
            &[],
            &[],
            &["data/app.metainfo.xml: has no screenshot; the check would pass on nothing"],
        ),
    ] {
        assert_eq!(pictures(images, files), want);
    }
    assert_eq!(
        screenshot_problems(&scratch.repo(), "data/none.xml", SHOTS).len(),
        1
    );
}

#[test]
fn a_continued_string_is_refused() {
    let source = |path: &str, text: &str| vec![(path.to_owned(), text.to_owned())];
    let continued = "gettext(\"one \\\n    two\")\n";
    assert_eq!(
        strings(&string_continuation_problems(&source(
            "src/a.rs", continued
        ))),
        [
            "src/a.rs:1: a string continued with `\\`, which xgettext extracts with its indentation; keep \
          it on one line"
        ]
    );
    let quoted =
        "let (quote, byte) = ('\"', b'\\'');\nlet x: &'static str = \"one \\\n    two\";\n";
    assert_eq!(
        strings(&string_continuation_problems(&source("src/a.rs", quoted))),
        [
            "src/a.rs:2: a string continued with `\\`, which xgettext extracts with its indentation; keep \
          it on one line"
        ]
    );
    let raw_name = "text!(r#r\"one \\\n    two\")\n";
    assert_eq!(
        string_continuation_problems(&source("src/a.rs", raw_name)).len(),
        1
    );
    for clean in [
        "let path = \"C:\\\\\n\";\n",
        "gettext(\"one\")\n",
        "let script = r#\"echo \"one\" \\\n    two\"#;\n",
        "let script = br\"echo one \\\n    two\";\n",
        "// a \"path \\\nlet x = 1;\n",
        "/* a /* nested */ \"one \\\n two\" */\n",
    ] {
        assert_eq!(string_continuation_problems(&source("src/a.rs", clean)), []);
    }
    assert_eq!(
        strings(&string_continuation_problems(&source(
            "data/a.blp",
            continued
        ))),
        ["no Rust source to read; the check would pass on nothing"]
    );
}
