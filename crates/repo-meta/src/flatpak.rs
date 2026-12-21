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

//! An application that Flathub builds: one version in the four files a release writes
//! ([`VersionFiles`]), the metainfo's screenshots committed beside it ([`screenshot_problems`]), and
//! translatable Rust strings `xgettext` reads as the compiler does
//! ([`string_continuation_problems`]).
//!
//! Extracted from cautes/meta/tests/version.rs, screenshots.rs and translations.rs at af4d8863b5cf,
//! themselves from gx52's.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use toml::{Table, Value};

use crate::meson::{call, keyword, literal, statements, without_comments};
use crate::{Problem, Repo, regex};

/// The version of a build no release has versioned yet; it has no `<release>`.
pub const UNRELEASED: &str = "0.0.0";

/// A `<release>` start tag, whatever the order of its attributes.
static RELEASE: LazyLock<Regex> = LazyLock::new(|| regex(r"<release\s[^>]*>"));
static VERSION_ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"\sversion\s*=\s*(?:"([^"]*)"|'([^']*)')"#));
/// The opening of a raw string, up to its quote, after what is no part of an identifier.
static RAW_STRING: LazyLock<Regex> = LazyLock::new(|| regex(r#"^[bc]?r(#*)""#));
/// A character or a byte, quotes included, which a lifetime is not.
static CHARACTER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^'(?:\\(?:[^xu]|x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f_]+\})|[^'\\])'"));
static XML_COMMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<!--.*?-->"));
static IMAGE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<image\b[^>]*>\s*(.*?)\s*</image>"));

/// A file and its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source<'source> {
    /// The file, for the problems.
    pub file: &'source str,
    /// Its text.
    pub content: &'source str,
}

/// The files that hold the application's version, which must agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionFiles<'files> {
    /// The name of the root package, whose `Cargo.lock` entry is read.
    pub package: &'files str,
    /// The root manifest.
    pub manifest: Source<'files>,
    /// The lock file.
    pub lock: Source<'files>,
    /// The `meson.build` with the `project()` call.
    pub meson: Source<'files>,
    /// The metainfo, or its template.
    pub metainfo: Source<'files>,
}

impl VersionFiles<'_> {
    /// A file whose version cannot be read, and any that differs from the manifest's; the newest
    /// `<release>` must name the version, except [`UNRELEASED`], for which there must be none.
    #[must_use]
    pub fn problems(&self) -> Vec<Problem> {
        let manifest = match manifest_version(self.manifest) {
            Ok(version) => version,
            Err(problem) => return vec![problem],
        };
        let mut problems = Vec::new();
        for (found, file) in [
            (lock_version(self.lock, self.package), self.lock.file),
            (meson_version(self.meson), self.meson.file),
        ] {
            match found {
                Ok(version) if version == manifest => {}
                Ok(version) => problems.push(Problem::at(
                    file,
                    format!(
                        "the version is {version}, but {} says {manifest}",
                        self.manifest.file
                    ),
                )),
                Err(problem) => problems.push(problem),
            }
        }
        let newest = newest_release(self.metainfo.content);
        let problem = match newest {
            Some(release) if manifest == UNRELEASED => (release == UNRELEASED)
                .then(|| format!("has a <release> for {UNRELEASED}, the version of no release")),
            Some(release) => (release != manifest).then(|| {
                format!("the newest <release> is {release}, but the version is {manifest}")
            }),
            None => (manifest != UNRELEASED)
                .then(|| format!("has no <release> for the version {manifest}")),
        };
        problems.extend(problem.map(|message| Problem::at(self.metainfo.file, message)));
        problems
    }
}

fn parse(source: Source<'_>) -> Result<Table, Problem> {
    source
        .content
        .parse()
        .map_err(|error| Problem::at(source.file, format!("parse: {error}")))
}

fn manifest_version(manifest: Source<'_>) -> Result<String, Problem> {
    parse(manifest)?
        .get("package")
        .and_then(|package| package.get("version"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Problem::at(manifest.file, "has no [package] version"))
}

fn lock_version(lock: Source<'_>, package: &str) -> Result<String, Problem> {
    let table = parse(lock)?;
    let versions: Vec<&str> = table
        .get("package")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("name").and_then(Value::as_str) == Some(package))
        .filter_map(|entry| entry.get("version").and_then(Value::as_str))
        .collect();
    one(&versions).ok_or_else(|| {
        Problem::at(
            lock.file,
            format!("has {} versions of {package}, want one", versions.len()),
        )
    })
}

fn meson_version(meson: Source<'_>) -> Result<String, Problem> {
    let code = without_comments(meson.content);
    let project = statements(&code)
        .first()
        .and_then(|(_, statement)| call(statement, "project"))
        .ok_or_else(|| Problem::at(meson.file, "does not open with a project() call"))?;
    let versions: Vec<&str> = project
        .iter()
        .filter_map(|argument| keyword(argument, "version"))
        .filter_map(literal)
        .collect();
    one(&versions).ok_or_else(|| {
        Problem::at(
            meson.file,
            format!("project() has {} versions, want one", versions.len()),
        )
    })
}

fn one(versions: &[&str]) -> Option<String> {
    match versions {
        [version] => Some((*version).to_owned()),
        _ => None,
    }
}

/// The version of the first, newest, `<release>` of a metainfo, comments aside.
#[must_use]
pub fn newest_release(metainfo: &str) -> Option<String> {
    let markup = XML_COMMENT.replace_all(metainfo, "");
    let tag = RELEASE.find(&markup)?;
    let found = VERSION_ATTRIBUTE.captures(tag.as_str())?;
    let version = found.get(1).or_else(|| found.get(2))?;
    Some(version.as_str().to_owned())
}

/// The PNG signature.
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// What is wrong with the screenshots of the metainfo at `metainfo`: an `<image>` whose URL does not
/// name a PNG in `directory` (`data/screenshots`), one git does not track or that is no PNG, a PNG
/// tracked there that no `<image>` names, and no image at all.
///
/// # Panics
///
/// git cannot list the directory.
#[must_use]
pub fn screenshot_problems(repo: &Repo, metainfo: &str, directory: &str) -> Vec<Problem> {
    let markup = match repo.try_read(metainfo) {
        Ok(text) => XML_COMMENT.replace_all(&text, "").into_owned(),
        Err(problem) => return vec![problem],
    };
    let tracked: BTreeSet<String> = repo
        .tracked(&[directory])
        .into_iter()
        .filter(|path| is_png(path))
        .collect();
    let mut problems = Vec::new();
    let mut named = BTreeSet::new();
    for image in IMAGE.captures_iter(&markup) {
        let url = &image[1];
        let Some(path) = path_in(url, directory) else {
            problems.push(Problem::at(
                metainfo,
                format!("the image {url} is no PNG in {directory}"),
            ));
            continue;
        };
        if !tracked.contains(&path) {
            problems.push(Problem::at(
                metainfo,
                format!("names {path}, which git does not have"),
            ));
        } else if !named.contains(&path) {
            match opens_as_png(&repo.path(&path)) {
                Ok(true) => {}
                Ok(false) => problems.push(Problem::at(&path, "is not a PNG")),
                Err(error) => {
                    problems.push(Problem::at(&path, format!("cannot be read: {error}")));
                }
            }
        }
        named.insert(path);
    }
    if named.is_empty() && problems.is_empty() {
        problems.push(Problem::at(
            metainfo,
            "has no screenshot; the check would pass on nothing",
        ));
    }
    problems.extend(
        tracked
            .difference(&named)
            .map(|path| Problem::at(path, format!("is in no <screenshot> of {metainfo}"))),
    );
    problems
}

/// Whether the file at `path` opens with the PNG signature. A symbolic link is no picture: it could
/// name anything outside the repository.
fn opens_as_png(path: &Path) -> io::Result<bool> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Ok(false);
    }
    let mut opening = Vec::new();
    let length = u64::try_from(PNG_MAGIC.len()).unwrap_or(u64::MAX);
    fs::File::open(path)?
        .take(length)
        .read_to_end(&mut opening)?;
    Ok(opening == PNG_MAGIC)
}

fn is_png(path: &str) -> bool {
    has_extension(path, "png")
}

/// Whether `path` ends in `.<extension>`, as written.
fn has_extension(path: &str, extension: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|found| found == extension)
}

/// The repository path of a URL that ends in a PNG directly in `directory`.
fn path_in(url: &str, directory: &str) -> Option<String> {
    let (base, name) = url.rsplit_once('/')?;
    let inside = base
        .strip_suffix(directory)
        .is_some_and(|before| before.ends_with('/'));
    (inside && is_png(name)).then(|| format!("{directory}/{name}"))
}

/// Every line of the Rust `sources` (path and text) that ends in a string continuation, which a raw
/// string and a comment have none of, and no Rust source at all. `xgettext` reads Rust as C, which keeps the indentation after a `\` at the end of a
/// line where Rust drops it, so the extracted message never matches the one the application looks
/// up. Pass every source that may hold a translatable string, listed in `POTFILES.in` or not: a file
/// that gains its first one is then already clean.
#[must_use]
pub fn string_continuation_problems(sources: &[(String, String)]) -> Vec<Problem> {
    let rust: Vec<&(String, String)> = sources
        .iter()
        .filter(|(path, _)| has_extension(path, "rs"))
        .collect();
    if rust.is_empty() {
        return vec![Problem::new(
            "no Rust source to read; the check would pass on nothing",
        )];
    }
    rust.into_iter()
        .flat_map(|(path, text)| {
            continued_lines(text).into_iter().map(move |line| {
                Problem::at(
                    format!("{path}:{line}"),
                    "a string continued with `\\`, which xgettext extracts with its \
                     indentation; keep it on one line",
                )
            })
        })
        .collect()
}

/// The numbers of the lines of a Rust source that end in the `\` of a string continuation.
fn continued_lines(source: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    let mut at = 0;
    while let Some(character) = source[at..].chars().next() {
        let rest = &source[at..];
        // `r#r` is an identifier too, so the `"` after it opens an ordinary string.
        let named = source[..at]
            .ends_with(|before: char| before.is_alphanumeric() || before == '_')
            || source[..at].ends_with("r#");
        at += if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            block_comment_end(rest)
        } else if let Some(raw) = RAW_STRING.captures(rest).filter(|_| !named) {
            let close = format!("\"{}", &raw[1]);
            let open = raw[0].len();
            rest[open..]
                .find(&close)
                .map_or(rest.len(), |end| open + end + close.len())
        } else if character == '"' {
            let (end, continued) = string_end(rest);
            lines.extend(
                continued
                    .into_iter()
                    .map(|offset| source[..at + offset].matches('\n').count() + 1),
            );
            end
        } else {
            CHARACTER
                .find(rest)
                .map_or(character.len_utf8(), |found| found.len())
        };
    }
    lines
}

/// Where the block comment that opens `text` ends; comments nest.
fn block_comment_end(text: &str) -> usize {
    let mut depth = 0_usize;
    let mut at = 0;
    while let Some(character) = text[at..].chars().next() {
        if text[at..].starts_with("/*") {
            depth += 1;
            at += 2;
        } else if text[at..].starts_with("*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return at;
            }
        } else {
            at += character.len_utf8();
        }
    }
    text.len()
}

/// Where the string that opens `text` ends, and where each of its continuations is.
fn string_end(text: &str) -> (usize, Vec<usize>) {
    let mut continued = Vec::new();
    let mut characters = text.char_indices().skip(1);
    while let Some((index, character)) = characters.next() {
        match character {
            '"' => return (index + 1, continued),
            '\\' => {
                if let Some((_, '\n' | '\r')) = characters.next() {
                    continued.push(index);
                }
            }
            _ => {}
        }
    }
    (text.len(), continued)
}

#[cfg(test)]
mod tests;
