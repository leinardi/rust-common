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

//! What [`yaml::parse`] reads from every way to write a scalar, a tag, a null, a merge and a
//! document. Users' files depend on each row: it says what the pinned serde-saphyr reads, so a new
//! parser version that changes one is a change for the consumers' users.

use config_layer::yaml;
use config_layer::{Location, Map, Origin, Raw};

/// A value without its origins: `Int(8)`, `Text("a")`, `[..]` and `{key: ..}`.
fn shown(value: &Raw) -> String {
    match value {
        Raw::List(items) => {
            let items: Vec<String> = items.iter().map(|item| shown(&item.value)).collect();
            format!("[{}]", items.join(", "))
        }
        Raw::Map(entries) => shown_map(entries),
        scalar @ (Raw::Null
        | Raw::Bool(_)
        | Raw::Int(_)
        | Raw::Wide(_)
        | Raw::Float(_)
        | Raw::Text(_)) => format!("{scalar:?}"),
    }
}

fn shown_map(entries: &Map) -> String {
    let entries: Vec<String> = entries
        .iter()
        .map(|(key, node)| format!("{key}: {}", shown(&node.value)))
        .collect();
    format!("{{{}}}", entries.join(", "))
}

/// What a file reads as: its mapping, or `error: ` with the message.
fn reads(source: &str) -> String {
    match yaml::parse(source) {
        Ok(map) => shown_map(&map),
        Err(error) => format!("error: {error}"),
    }
}

/// Each source reads as its row says.
fn assert_rows(rows: &[(&str, &str)]) {
    for &(source, want) in rows {
        assert_eq!(reads(source), want, "{source:?}");
    }
}

/// Radix prefixes in either case, legacy octal, `_` between digits; a decimal with a leading zero and
/// an 8 or a 9 is text, and so are dates, durations, versions and `yes`.
#[test]
fn plain_scalars() {
    assert_rows(&[
        ("a: 8080", "{a: Int(8080)}"),
        ("a: -5", "{a: Int(-5)}"),
        ("a: +5", "{a: Int(5)}"),
        ("a: 0", "{a: Int(0)}"),
        ("a: -0", "{a: Int(0)}"),
        ("a: 010", "{a: Int(8)}"),
        ("a: -010", "{a: Int(-8)}"),
        ("a: +0755", "{a: Int(493)}"),
        ("a: 08", "{a: Text(\"08\")}"),
        ("a: 099", "{a: Text(\"099\")}"),
        ("a: -08", "{a: Text(\"-08\")}"),
        ("a: 00", "{a: Int(0)}"),
        ("a: 0o17", "{a: Int(15)}"),
        ("a: 0O17", "{a: Int(15)}"),
        ("a: 0x1F", "{a: Int(31)}"),
        ("a: 0X1F", "{a: Int(31)}"),
        ("a: -0x1F", "{a: Int(-31)}"),
        ("a: -0X1F", "{a: Int(-31)}"),
        ("a: 0b101", "{a: Int(5)}"),
        ("a: 0B101", "{a: Int(5)}"),
        ("a: 0o8", "{a: Text(\"0o8\")}"),
        ("a: 0x", "{a: Text(\"0x\")}"),
        ("a: 0xZZ", "{a: Text(\"0xZZ\")}"),
        ("a: 1_000", "{a: Int(1000)}"),
        ("a: 1__000", "{a: Text(\"1__000\")}"),
        ("a: 1_", "{a: Text(\"1_\")}"),
        ("a: _1", "{a: Text(\"_1\")}"),
        ("a: 0x_1F", "{a: Int(31)}"),
        ("a: 0b1_0", "{a: Int(2)}"),
        ("a: 0_10", "{a: Int(8)}"),
        ("a: 1_000.5", "{a: Text(\"1_000.5\")}"),
        ("a: 1.10", "{a: Float(1.1)}"),
        ("a: 1.", "{a: Float(1.0)}"),
        ("a: .5", "{a: Float(0.5)}"),
        ("a: -.5", "{a: Float(-0.5)}"),
        ("a: 1e3", "{a: Float(1000.0)}"),
        ("a: 1e-3", "{a: Float(0.001)}"),
        ("a: 01.5", "{a: Float(1.5)}"),
        ("a: 1.2.3", "{a: Text(\"1.2.3\")}"),
        ("a: 1:30", "{a: Text(\"1:30\")}"),
        ("a: 30s", "{a: Text(\"30s\")}"),
        ("a: 2026-12-25", "{a: Text(\"2026-12-25\")}"),
        ("a: yes", "{a: Text(\"yes\")}"),
        ("a: No", "{a: Text(\"No\")}"),
        ("a: on", "{a: Text(\"on\")}"),
        ("a: OFF", "{a: Text(\"OFF\")}"),
        ("a: y", "{a: Text(\"y\")}"),
        ("a: =", "{a: Text(\"=\")}"),
        ("a: inf", "{a: Text(\"inf\")}"),
        ("a: NaN", "{a: Text(\"NaN\")}"),
        ("a: Infinity", "{a: Text(\"Infinity\")}"),
    ]);
}

/// Beyond 64 bits an integer is a float in every base; non-finite floats reach the typed read in
/// YAML's spellings, and another case is text.
#[test]
fn numbers_beyond_64_bits_and_non_finite_floats() {
    assert_rows(&[
        ("a: 9223372036854775807", "{a: Int(9223372036854775807)}"),
        ("a: 9223372036854775808", "{a: Wide(9223372036854775808)}"),
        ("a: 18446744073709551615", "{a: Wide(18446744073709551615)}"),
        (
            "a: 18446744073709551616",
            "{a: Float(1.8446744073709552e19)}",
        ),
        ("a: -9223372036854775808", "{a: Int(-9223372036854775808)}"),
        (
            "a: -9223372036854775809",
            "{a: Float(-9.223372036854776e18)}",
        ),
        (
            "a: 340282366920938463463374607431768211455",
            "{a: Float(3.402823669209385e38)}",
        ),
        ("a: 0xFFFFFFFFFFFFFFFF", "{a: Wide(18446744073709551615)}"),
        (
            "a: 0x10000000000000000",
            "{a: Float(1.8446744073709552e19)}",
        ),
        (
            "a: 0o7777777777777777777777777",
            "{a: Float(3.777893186295716e22)}",
        ),
        (
            "a: 0777777777777777777777777",
            "{a: Float(4.722366482869645e21)}",
        ),
        (
            "a: 18_446_744_073_709_551_616",
            "{a: Float(1.8446744073709552e19)}",
        ),
        ("a: 1e400", "{a: Float(inf)}"),
        ("a: -1e400", "{a: Float(-inf)}"),
        ("a: .inf", "{a: Float(inf)}"),
        ("a: -.INF", "{a: Float(-inf)}"),
        ("a: +.Inf", "{a: Float(inf)}"),
        ("a: .iNf", "{a: Text(\".iNf\")}"),
        ("a: .nan", "{a: Float(NaN)}"),
        ("a: .NaN", "{a: Float(NaN)}"),
        ("a: .nAn", "{a: Text(\".nAn\")}"),
        ("a: +.nan", "{a: Text(\"+.nan\")}"),
        ("a: -.NaN", "{a: Text(\"-.NaN\")}"),
    ]);
}

/// An absent value, `~`, `null`, `Null` and `NULL` are null; quoted or in another case they are
/// text.
#[test]
fn nulls() {
    assert_rows(&[
        ("a:", "{a: Null}"),
        ("a: ~", "{a: Null}"),
        ("a: null", "{a: Null}"),
        ("a: Null", "{a: Null}"),
        ("a: NULL", "{a: Null}"),
        ("a: nUlL", "{a: Text(\"nUlL\")}"),
        ("a: \"null\"", "{a: Text(\"null\")}"),
        ("a: \"~\"", "{a: Text(\"~\")}"),
        ("a: \"\"", "{a: Text(\"\")}"),
        ("a: ''", "{a: Text(\"\")}"),
        ("a: \n  ~", "{a: Null}"),
    ]);
}

/// A quoted or block scalar is text, whatever it spells: only a typing profile parses it.
#[test]
fn quoted_and_block_scalars_are_text() {
    assert_rows(&[
        ("a: \"8080\"", "{a: Text(\"8080\")}"),
        ("a: '8080'", "{a: Text(\"8080\")}"),
        ("a: \"010\"", "{a: Text(\"010\")}"),
        ("a: \"1.5\"", "{a: Text(\"1.5\")}"),
        ("a: \"true\"", "{a: Text(\"true\")}"),
        ("a: 'False'", "{a: Text(\"False\")}"),
        ("a: \"tRuE\"", "{a: Text(\"tRuE\")}"),
        ("a: \"yes\"", "{a: Text(\"yes\")}"),
        ("a: \".nan\"", "{a: Text(\".nan\")}"),
        ("a: |\n  8080", "{a: Text(\"8080\\n\")}"),
        ("a: |-\n  8080", "{a: Text(\"8080\")}"),
        ("a: >\n  8080", "{a: Text(\"8080\\n\")}"),
        ("a: >-\n  true", "{a: Text(\"true\")}"),
        ("a: |-\n  null", "{a: Text(\"null\")}"),
        ("a: |-\n  tRuE", "{a: Text(\"tRuE\")}"),
        ("a: \"80\\\n  80\"", "{a: Text(\"8080\")}"),
        ("a: \"80\n  80\"", "{a: Text(\"80 80\")}"),
        ("a: \"\\x38\"", "{a: Text(\"8\")}"),
    ]);
}

/// A standard tag decides the type of any scalar, quoted or not, and refuses text of another type;
/// an unknown one changes nothing.
#[test]
fn standard_tags() {
    assert_rows(&[
        ("a: !!int 5", "{a: Int(5)}"),
        ("a: !!int \"5\"", "{a: Int(5)}"),
        ("a: !!int '010'", "{a: Int(8)}"),
        ("a: !!int \"0x1F\"", "{a: Int(31)}"),
        ("a: !!int \"1_000\"", "{a: Int(1000)}"),
        ("a: !!int |-\n  5", "{a: Int(5)}"),
        ("a: !!int \" 5 \"", "{a: Int(5)}"),
        (
            "a: !!int 18446744073709551615",
            "{a: Wide(18446744073709551615)}",
        ),
        ("a: !!float 1", "{a: Float(1.0)}"),
        ("a: !!float \"1.5\"", "{a: Float(1.5)}"),
        ("a: !!float 010", "{a: Float(8.0)}"),
        (
            "a: !!float 08",
            "error: invalid floating point at line 1, column 12",
        ),
        (
            "a: !!float .nAn",
            "error: invalid floating point at line 1, column 12",
        ),
        ("a: !!float \"1e3\"", "{a: Float(1000.0)}"),
        ("a: !!bool true", "{a: Bool(true)}"),
        ("a: !!bool \"true\"", "{a: Bool(true)}"),
        ("a: !!bool 'FALSE'", "{a: Bool(false)}"),
        ("a: !!null", "{a: Null}"),
        ("a: !!null \"\"", "{a: Null}"),
        ("a: !!null ~", "{a: Null}"),
        ("a: !!null \"Null\"", "{a: Null}"),
        (
            "a: !!null other",
            "error: unexpected value for unit at line 1, column 11",
        ),
        (
            "a: !!null 0",
            "error: unexpected value for unit at line 1, column 11",
        ),
        ("a: !!str 5", "{a: Text(\"5\")}"),
        ("a: !!str true", "{a: Text(\"true\")}"),
        ("a: !!str", "{a: Text(\"\")}"),
        ("a: !!str ~", "{a: Text(\"~\")}"),
        ("a: !!str 1.10", "{a: Text(\"1.10\")}"),
        ("a: !!binary aGVsbG8=", "{a: Text(\"hello\")}"),
        (
            "a: !!timestamp",
            "error: cannot deserialize tagged scalar into string at line 1, column 15",
        ),
        (
            "a: !!timestamp ~",
            "error: cannot deserialize tagged scalar into string at line 1, column 16",
        ),
        ("a: ! 5", "{a: Text(\"5\")}"),
        ("a: ! true", "{a: Text(\"true\")}"),
        ("a: ! ~", "{a: Text(\"~\")}"),
        ("a: !!x 5", "{a: Int(5)}"),
        ("a: !<tag:yaml.org,2002:int> \"5\"", "{a: Int(5)}"),
        ("a: !!map {b: 1}", "{a: {b: Int(1)}}"),
        ("a: !!seq [1]", "{a: [Int(1)]}"),
        ("a: !!set {b}", "{a: {b: Null}}"),
        ("a: !!omap [b: 1]", "{a: [{b: Int(1)}]}"),
        (
            "a: !!time",
            "error: tag `!!time` requires the `robotics` Cargo feature and `angle_conversions: true` at line 1, column 10",
        ),
        (
            "a: !!degrees ~",
            "error: tag `!!degrees` requires the `robotics` Cargo feature and `angle_conversions: true` at line 1, column 14",
        ),
    ]);
}

/// A local tag is ignored, also one named as a standard one (`!int`).
#[test]
fn local_tags() {
    assert_rows(&[
        ("a: !int 5", "{a: Int(5)}"),
        ("a: !int \"5\"", "{a: Text(\"5\")}"),
        ("a: !int |-\n  5", "{a: Text(\"5\")}"),
        ("a: !float \"1.5\"", "{a: Text(\"1.5\")}"),
        ("a: !float 1", "{a: Int(1)}"),
        ("a: !bool \"true\"", "{a: Text(\"true\")}"),
        ("a: !bool true", "{a: Bool(true)}"),
        ("a: !null", "{a: Null}"),
        ("a: !null other", "{a: Text(\"other\")}"),
        ("a: !str 5", "{a: Int(5)}"),
        ("a: !str true", "{a: Bool(true)}"),
        ("a: !str 1.10", "{a: Float(1.1)}"),
        ("a: !str", "{a: Null}"),
        ("a: !str ~", "{a: Null}"),
        ("a: !binary aGVsbG8=", "{a: Text(\"aGVsbG8=\")}"),
        ("a: !<!int> \"5\"", "{a: Text(\"5\")}"),
        ("a: !x 5", "{a: Int(5)}"),
        ("a: !x \"5\"", "{a: Text(\"5\")}"),
        ("a: !x true", "{a: Bool(true)}"),
        ("a: !x", "{a: Null}"),
        ("a: !x {b: 1}", "{a: {b: Int(1)}}"),
        ("a: !x [1]", "{a: [Int(1)]}"),
        ("!!str a: !int \"5\"", "{a: Text(\"5\")}"),
        (
            "a: &x !int \"5\"\nb: *x",
            "{a: Text(\"5\"), b: Text(\"5\")}",
        ),
        (
            "%TAG !y! tag:yaml.org,2002:\n---\na: !y!int \"5\"",
            "{a: Int(5)}",
        ),
        (
            "%TAG ! tag:yaml.org,2002:\n---\na: !int \"5\"",
            "{a: Int(5)}",
        ),
    ]);
}

/// A standard tag its text does not fit refuses the file; a local one is ignored. An integer beyond
/// 64 bits is a float, tagged or not.
#[test]
fn tags_the_text_does_not_fit() {
    assert_rows(&[
        ("a: !!int x", "error: invalid u128 at line 1, column 10"),
        ("a: !!int 1.5", "error: invalid u128 at line 1, column 10"),
        ("a: !!int \"\"", "error: invalid u128 at line 1, column 10"),
        (
            "a: !!int -9223372036854775809",
            "{a: Float(-9.223372036854776e18)}",
        ),
        (
            "a: !!int 18446744073709551616",
            "{a: Float(1.8446744073709552e19)}",
        ),
        (
            "a: !!float x",
            "error: invalid floating point at line 1, column 12",
        ),
        ("a: !!float 0x10", "{a: Float(16.0)}"),
        (
            "a: !!bool yes",
            "error: invalid boolean (true or false expected) at line 1, column 11",
        ),
        (
            "a: !!bool 1",
            "error: invalid boolean (true or false expected) at line 1, column 11",
        ),
        (
            "a: !!bool",
            "error: invalid boolean (true or false expected) at line 1, column 10",
        ),
        (
            "a: !!binary \"?\"",
            "error: invalid !!binary base64 at line 1, column 13",
        ),
        (
            "a: !!timestamp 2026-12-25",
            "error: cannot deserialize tagged scalar into string at line 1, column 16",
        ),
        ("a: !timestamp 2026-12-25", "{a: Text(\"2026-12-25\")}"),
        ("a: !time 5", "{a: Int(5)}"),
        ("a: !degrees 5", "{a: Int(5)}"),
        ("a: !radians 5", "{a: Int(5)}"),
        ("a: !include x", "{a: Text(\"x\")}"),
        ("a: !int x", "{a: Text(\"x\")}"),
        ("a: !bool yes", "{a: Text(\"yes\")}"),
        ("a: !float x", "{a: Text(\"x\")}"),
    ]);
}

/// A standard tag for another kind of node refuses the file; a local one is ignored.
#[test]
fn tags_for_another_kind_of_node() {
    assert_rows(&[
        ("a: !seq x", "{a: Text(\"x\")}"),
        ("a: !map x", "{a: Text(\"x\")}"),
        ("a: !map [1]", "{a: [Int(1)]}"),
        ("a: !seq {b: 1}", "{a: {b: Int(1)}}"),
        ("a: !int [1]", "{a: [Int(1)]}"),
        ("a: !str {b: 1}", "{a: {b: Int(1)}}"),
        (
            "a: !!map [1]",
            "error: unsupported tag `!!map` at line 1, column 10",
        ),
        (
            "a: !!seq {b: 1}",
            "error: unsupported tag `!!seq` at line 1, column 10",
        ),
        (
            "a: !!int [1]",
            "error: unsupported tag `!!int` at line 1, column 10",
        ),
    ]);
}

/// `true` or `false` in a mixed case is text, as a value and as a key, and refused under `!!bool`.
#[test]
fn mixed_case_booleans() {
    assert_rows(&[
        ("a: tRuE", "{a: Text(\"tRuE\")}"),
        ("a: \"tRuE\"", "{a: Text(\"tRuE\")}"),
        (
            "a: !!bool tRuE",
            "error: invalid boolean (true or false expected) at line 1, column 11",
        ),
        (
            "a: !!bool \"tRuE\"",
            "error: invalid boolean (true or false expected) at line 1, column 11",
        ),
        (
            "a: !!bool |-\n  tRuE",
            "error: invalid boolean (true or false expected) at line 2, column 3",
        ),
        ("a: !bool tRuE", "{a: Text(\"tRuE\")}"),
        ("a: !x tRuE", "{a: Text(\"tRuE\")}"),
        ("a: ! tRuE", "{a: Text(\"tRuE\")}"),
        ("a: !!str tRuE", "{a: Text(\"tRuE\")}"),
        (
            "a: [tRuE, {b: FaLsE}]",
            "{a: [Text(\"tRuE\"), {b: Text(\"FaLsE\")}]}",
        ),
        (
            "a: &x tRuE\nb: *x",
            "{a: Text(\"tRuE\"), b: Text(\"tRuE\")}",
        ),
        (
            "a: &x {b: tRuE}\nc: {<<: *x}",
            "{a: {b: Text(\"tRuE\")}, c: {b: Text(\"tRuE\")}}",
        ),
        ("tRuE: 1", "{tRuE: Int(1)}"),
        ("m: {tRuE: 1}", "{m: {tRuE: Int(1)}}"),
        ("m: {!!str tRuE: 1}", "{m: {tRuE: Int(1)}}"),
        (
            "m: {!!bool tRuE: 1}",
            "error: invalid boolean (true or false expected) at line 1, column 12",
        ),
        (
            "tRuE",
            "error: the configuration must be a mapping, not text",
        ),
        ("a: !!bool \"\\x74rue\"", "{a: Bool(true)}"),
        (
            "a: !!bool \"\\x74Rue\"",
            "error: invalid boolean (true or false expected) at line 1, column 11",
        ),
    ]);
}

/// A mapping key is text or refused, by the same rules as a value.
#[test]
fn mapping_keys() {
    assert_rows(&[
        ("8080: 1", "error: a mapping key must be text, not a number"),
        (
            "m: {8080: 1}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        ("m: {08: 1}", "{m: {08: Int(1)}}"),
        (
            "m: {1.5: 1}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        (
            "m: {.nan: 1}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        ("m: {nUlL: 1}", "{m: {nUlL: Int(1)}}"),
        (
            "m: {~: 1}",
            "error: a mapping key must be text, not null at line 1, column 4",
        ),
        (
            "m: {: 1}",
            "error: a mapping key must be text, not null at line 1, column 4",
        ),
        (
            "m: {true: 1}",
            "error: a mapping key must be text, not a boolean at line 1, column 4",
        ),
        (
            "m: {0X1F: 1}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        (
            "m: {0x10000000000000000: 1}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        (
            "m: {\"8080\": 1, \"true\": 2, \"~\": 3}",
            "{m: {8080: Int(1), true: Int(2), ~: Int(3)}}",
        ),
        ("m: {!!str 8080: 1}", "{m: {8080: Int(1)}}"),
        (
            "m: {!str 8080: 1}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        (
            "m: {!!int \"8080\": 1}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        ("m: {!int \"8080\": 1}", "{m: {8080: Int(1)}}"),
        (
            "m: {[1]: 2}",
            "error: a mapping key must be text, not a list at line 1, column 4",
        ),
        (
            "m: {{b: 1}: 2}",
            "error: a mapping key must be text, not a map at line 1, column 4",
        ),
        ("m: {yes: 1, on: 2}", "{m: {on: Int(2), yes: Int(1)}}"),
        ("m: {1:30: 1}", "{m: {1:30: Int(1)}}"),
        ("? a\n: 1", "{a: Int(1)}"),
        ("? a", "{a: Null}"),
    ]);
}

/// An empty document is an empty mapping; a second one is refused, and so is what cannot be scanned
/// after `...`.
#[test]
fn documents() {
    assert_rows(&[
        ("", "{}"),
        ("# only a comment\n", "{}"),
        ("---\n", "{}"),
        ("---\n...\n", "{}"),
        ("~\n", "{}"),
        ("null\n", "{}"),
        (
            "nUlL\n",
            "error: the configuration must be a mapping, not text",
        ),
        (
            "!!null other\n",
            "error: unexpected value for unit at line 1, column 8",
        ),
        (
            "\"\"\n",
            "error: the configuration must be a mapping, not text",
        ),
        (
            "!!str\n",
            "error: the configuration must be a mapping, not text",
        ),
        (
            "[]\n",
            "error: the configuration must be a mapping, not a list",
        ),
        ("{}\n", "{}"),
        (
            "text\n",
            "error: the configuration must be a mapping, not text",
        ),
        (
            "8080\n",
            "error: the configuration must be a mapping, not a number",
        ),
        (
            "08\n",
            "error: the configuration must be a mapping, not text",
        ),
        (
            "- a\n",
            "error: the configuration must be a mapping, not a list",
        ),
        (
            "a: 1\n---\n",
            "error: only single YAML document expected but multiple found at line 2, column 4",
        ),
        (
            "a: 1\n---\nb: 2\n",
            "error: only single YAML document expected but multiple found at line 3, column 1",
        ),
        (
            "a: 1\n---\n# c\n",
            "error: only single YAML document expected but multiple found at line 2, column 4",
        ),
        ("a: 1\n...\n", "{a: Int(1)}"),
        (
            "a: 1\n...\nb: 2\n",
            "error: only single YAML document expected but multiple found at line 3, column 1",
        ),
        (
            "a: 1\n...\n]\n",
            "error: misplaced bracket at line 3, column 1",
        ),
        (
            "a: 1\n...\n\"\n",
            "error: unclosed quote at line 3, column 1",
        ),
        (
            "~\n---\na: 1\n",
            "error: only single YAML document expected but multiple found at line 3, column 1",
        ),
        ("%YAML 1.1\n---\na: yes\n", "{a: Text(\"yes\")}"),
        (
            "%YAML 2.0\n---\na: 1\n",
            "error: unsupported YAML major version at line 1, column 1",
        ),
        ("a: 1\r\nb: 2\r\n", "{a: Int(1), b: Int(2)}"),
    ]);
}

/// Keys are compared as read, whatever their quotes and standard tags. A key with a local tag
/// (`!str a`) is not seen as a duplicate of the same key without it: the later value wins, as the
/// last rows show.
#[test]
fn duplicate_keys_are_refused() {
    assert_rows(&[
        (
            "a: 1\na: 2",
            "error: duplicate mapping key `a` is not allowed here at line 2, column 1",
        ),
        (
            "a: 1\n\"a\": 2",
            "error: duplicate mapping key `a` is not allowed here at line 2, column 1",
        ),
        (
            "a: {b: 1, b: 2}",
            "error: duplicate mapping key `b` is not allowed here at line 1, column 11",
        ),
        (
            "a: 1\n!!str a: 2",
            "error: duplicate mapping key `a` is not allowed here at line 2, column 7",
        ),
        (
            "m: {08: 1, 8: 2}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        (
            "m: {\"1\": 1, 1: 2}",
            "error: a mapping key must be text, not a number at line 1, column 4",
        ),
        ("!str a: 1\na: 2", "{a: Int(2)}"),
        ("!!str a: 1\n!str a: 2", "{a: Int(2)}"),
        ("!x a: 1\na: 2", "{a: Int(2)}"),
    ]);
}

/// Merge keys and aliases; an explicit key wins over a merged one wherever it stands.
#[test]
fn merges_and_anchors() {
    assert_rows(&[
        (
            "a: &x {b: 1, c: 2}\nd: {<<: *x, c: 3}",
            "{a: {b: Int(1), c: Int(2)}, d: {b: Int(1), c: Int(3)}}",
        ),
        ("d: {c: 3, <<: {b: 1, c: 2}}", "{d: {b: Int(1), c: Int(3)}}"),
        (
            "d: {<<: [{b: 1}, {b: 2, c: 3}]}",
            "{d: {b: Int(1), c: Int(3)}}",
        ),
        ("d: {<<: ~}", "{d: {}}"),
        ("d: {<<: }", "{d: {}}"),
        ("d: {<<: !!null ~}", "{d: {}}"),
        (
            "d: {<<: nUlL}",
            "error: YAML merge value must be mapping or sequence of mappings at line 1, column 9",
        ),
        (
            "d: {<<: 1}",
            "error: YAML merge value must be mapping or sequence of mappings at line 1, column 9",
        ),
        (
            "d: {<<: [1]}",
            "error: YAML merge value must be mapping or sequence of mappings at line 1, column 10",
        ),
        ("d: {\"<<\": {b: 1}}", "{d: {<<: {b: Int(1)}}}"),
        ("d: {!!str <<: {b: 1}}", "{d: {<<: {b: Int(1)}}}"),
        ("d: {!!merge <<: {b: 1}}", "{d: {b: Int(1)}}"),
        ("d: {<<: {b: 1}, <<: {c: 1}}", "{d: {b: Int(1), c: Int(1)}}"),
        ("<<: {a: 1}", "{a: Int(1)}"),
        (
            "a: &x {b: 08, c: !int \"5\"}\nd: {<<: *x}",
            "{a: {b: Text(\"08\"), c: Text(\"5\")}, d: {b: Text(\"08\"), c: Text(\"5\")}}",
        ),
        (
            "a: &x 08\nb: *x\nc: [*x]",
            "{a: Text(\"08\"), b: Text(\"08\"), c: [Text(\"08\")]}",
        ),
        ("a: &x\nb: *x", "{a: Null, b: Null}"),
        (
            "a: *x",
            "error: reference to unknown value at line 1, column 4",
        ),
        (
            "a: &x [*x]",
            "error: Recursive reference not allowed here at line 1, column 8",
        ),
        (
            "a: &x 1\nb: &x 2\nc: *x",
            "{a: Int(1), b: Int(2), c: Int(2)}",
        ),
    ]);
}

/// Forms no file has a use for, kept here to see a parser move change them.
#[test]
fn forms_of_no_use() {
    assert_rows(&[
        (
            "a: !!null <<",
            "error: unexpected value for unit at line 1, column 11",
        ),
        (
            "m: {<<: !!null other}",
            "error: YAML merge value must be mapping or sequence of mappings at line 1, column 16",
        ),
        ("{!}", "{: Null}"),
        ("<<: {a: !!int x}\na: 1", "{a: Int(1)}"),
    ]);
}

/// A value's location is its first character: past its tag and anchor, inside no quotes, on a block
/// scalar's first line of text, and for an alias the anchored value.
#[test]
fn locations() {
    for (source, line, column) in [
        ("a: 1", 1, 4),
        ("a:    1", 1, 7),
        ("a: \"1\"", 1, 4),
        ("a: !!int \"1\"", 1, 10),
        ("a: !int \"1\"", 1, 9),
        ("a: &x 1", 1, 7),
        ("a: !!str &x 1", 1, 13),
        ("a: &x !!str 1", 1, 13),
        ("a: |\n  1", 2, 3),
        ("a: !!int |-\n  1", 2, 3),
        ("a:\n  1", 2, 3),
        ("a:", 1, 2),
        ("a: !!null\nb: 1", 1, 10),
        ("a: {b: 1}", 1, 4),
        ("a:\n  b: 1", 2, 3),
        ("a:\n  - 1", 2, 3),
        ("é: 1", 1, 4),
        ("x: \"é\"\r\na: 08", 2, 4),
        ("\u{feff}a: 08", 1, 4),
        ("x: &x 08\na: *x", 1, 7),
    ] {
        let map = yaml::parse(source).expect("valid YAML");
        let (_, node) = map
            .iter()
            .find(|(key, _)| ["a", "é"].contains(&key.as_str()))
            .expect("the key");
        assert_eq!(
            node.origin,
            Origin::Yaml(Location { line, column }),
            "{source:?}"
        );
    }
}

/// No refusal shows a value of the file, wherever it breaks: neither its message nor its `Debug`,
/// which are one line each.
#[test]
fn refusals_never_show_a_value() {
    const SENTINEL: &str = "s3cr3t-Sentinel";
    for source in [
        "a: SENTINEL\na: 1",
        "a: 1\na: SENTINEL",
        "a: SENTINEL\n  b: 1",
        "a: SENTINEL: 1",
        "a: \"SENTINEL",
        "a: \"SENTINEL\" x",
        "a: 'SENTINEL' x",
        "a: \"SENTINEL\\q\"",
        "a: [SENTINEL",
        "a: {b: SENTINEL",
        "a: SENTINEL\n\tb: 1",
        "a: |\n  SENTINEL\n b: 1",
        "a: !!int SENTINEL",
        "a: !!int \"SENTINEL\"",
        "a: !!float SENTINEL",
        "a: !!bool SENTINEL",
        "a: !!binary SENTINEL",
        "a: !!null SENTINEL",
        "a: !!timestamp SENTINEL",
        "a: 1\n...\n] SENTINEL",
        "a: 1\n...\n\"SENTINEL",
        "a: !!map SENTINEL",
        "a: {<<: SENTINEL}",
        "a: {[SENTINEL]: 1}",
        "a: {{b: SENTINEL}: 1}",
        "a: SENTINEL\n---\nb: 1",
        "SENTINEL",
        "[SENTINEL]",
        "a: SENTINEL\nb: *x",
        "a: &x [SENTINEL, *x]",
    ] {
        let error = yaml::parse(&source.replace("SENTINEL", SENTINEL)).expect_err(source);
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(SENTINEL), "{source:?}: {text}");
            assert!(!text.contains('\n'), "{source:?}: {text}");
        }
        assert!(std::error::Error::source(&error).is_none(), "{source:?}");
    }
}
