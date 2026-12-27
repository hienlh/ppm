//! The pieces of the design store that mimic JavaScript, checked against what JavaScript answers.
use super::{
    json::{self, js_number, J},
    jsdate,
    manifest::{self, normalize_title, parse_variants, safe_entry},
    store::slug_from_title,
};

#[test]
fn numbers_print_as_javascript_does() {
    let cases = [
        (1.0, "1"), (2.5, "2.5"), (-0.0, "0"), (1e21, "1e+21"), (1e-7, "1e-7"), (0.000001, "0.000001"), (0.1, "0.1"),
        (123456789012345680000.0, "123456789012345680000"), (1.5e30, "1.5e+30"), (-1.5e-9, "-1.5e-9"), (100.0, "100"), (1e20, "100000000000000000000"),
    ];
    for (n, text) in cases {
        assert_eq!(js_number(n), text);
    }
}
#[test]
fn json_parse_matches_json_parse() {
    // Correctly rounded: serde_json's default parser answered ...670000 here.
    assert_eq!(json::parse("123456789012345680000"), Some(J::Num(123456789012345680000.0)));
    for bad in ["", "{", "[1,]", "01", "1.", "-", "\"a\nb\"", "{'a':1}", "[1] x", "\"\\x\"", "nul", "\u{feff}{}"] {
        assert_eq!(json::parse(bad), None, "{bad:?}");
    }
    // Repeated keys keep their first place; integer-like keys come first, ascending.
    let J::Obj(o) = json::parse(r#"{"b":1,"3":"x","a":2,"1":"y","b":9}"#).unwrap() else { panic!() };
    let keys: Vec<_> = o.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["1", "3", "b", "a"]);
    assert_eq!(o[2].1, J::Num(9.0));
    assert_eq!(json::parse(r#""\ud83d\ude00 \u00e9""#), Some(J::Str("😀 é".into())));
}
#[test]
fn stringify_matches_json_stringify() {
    let v = json::parse(r#"{"a":[],"b":{},"c":[1,{"d":null}],"e":"q\"\u0007\u007f\u2028"}"#).unwrap();
    assert_eq!(json::stringify(&v), "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    {\n      \"d\": null\n    }\n  ],\n  \"e\": \"q\\\"\\u0007\u{7f}\u{2028}\"\n}");
}
#[test]
fn dates() {
    assert_eq!(jsdate::parse_ms("2026-12-01T00:00:00.000Z"), Some(1796083200000));
    assert_eq!(jsdate::parse_ms("2026-12-01"), Some(1796083200000));
    assert_eq!(jsdate::parse_ms("2026-12-01T10:00:00+07:00"), Some(1796094000000));
    assert_eq!(jsdate::parse_ms("2026-12-01T10:00:00.1234567Z"), Some(1796119200123));
    assert_eq!(jsdate::parse_ms("2026-12-01T24:00:00Z"), Some(1796169600000));
    assert_eq!(jsdate::parse_ms("2026-02-30"), jsdate::parse_ms("2026-03-02"));
    for bad in ["", "garbage", "2026-13-01", "2026-12-01T25:00Z", "2026-12-01T10:00:00,5Z", "2026-12-01T24:00:01Z", "-000000"] {
        assert_eq!(jsdate::parse_ms(bad), None, "{bad:?}");
    }
    // Bun reads "-000000-01-01" as the legacy "-0 0 1 1"-style date (Jan 1 2001 here, local time): same as the corpus.
    let bangkok = jiff::tz::TimeZone::get("Asia/Bangkok").unwrap();
    assert_eq!(jsdate::parse_ms_in("-000000-01-01", &bangkok), Some(978282000000));
    assert_eq!(jsdate::iso(1700000000123), "2023-11-14T22:13:20.123Z");
    for (ms, want) in [(0, "1970-01-01T00:00:00.000Z"), (-1, "1969-12-31T23:59:59.999Z"), (253402300799999, "9999-12-31T23:59:59.999Z"), (253402300800000, "+010000-01-01T00:00:00.000Z"),
        (-62167219200000, "0000-01-01T00:00:00.000Z"), (-62167219200001, "-000001-12-31T23:59:59.999Z"), (8640000000000000, "+275760-09-13T00:00:00.000Z"), (-8640000000000000, "-271821-04-20T00:00:00.000Z")] {
        assert_eq!(jsdate::iso(ms), want);
    }
}
#[test]
fn slugs() {
    for (title, slug) in [
        ("Landing page — v2", "landing-page-v2"), ("Trang chủ đẹp Đà Nẵng", "trang-chu-dep-da-nang"), ("!!! ???", ""),
        ("😀 𝒳 ﬁne İstanbul ǅ", "x-fine-istanbul-dz"), ("Systems", ""), ("  --a--b--  ", "a-b"),
    ] {
        assert_eq!(slug_from_title(title), slug, "{title:?}");
    }
    let cut = slug_from_title(&format!("{} tail", "a".repeat(62)));
    assert_eq!(cut, "a".repeat(62));
}
#[test]
fn titles_and_entries() {
    assert_eq!(normalize_title(&J::Str("\u{1}  Spaced\t\tout\u{7f} \n title  ".into())).as_deref(), Some("Spaced out title"));
    assert_eq!(normalize_title(&J::Str("\u{a0}\u{feff}".into())), None);
    assert_eq!(normalize_title(&J::Num(5.0)), None);
    assert_eq!(normalize_title(&J::Str("é".repeat(130))).unwrap().chars().count(), 120);
    for ok in ["index.html", "a/b.htm", "-x.HTML", "A_b.c-d.html"] {
        assert!(safe_entry(ok), "{ok}");
    }
    for bad in ["../x.html", ".hidden.html", "a b.html", "x.txt", "a//b.html", "a/.b.html", "x.htm.", &format!("{}.html", "a".repeat(196))] {
        assert!(!safe_entry(bad), "{bad}");
    }
}
#[test]
fn manifest_round_trip_keeps_what_the_agent_wrote() {
    let raw = r#"{"tweaks":[{"b":1,"a":2.50}],"title":"T","kind":"slides","x":{"z":1,"y":[]},"updatedAt":"2026-03-04T05:06:07Z"}"#;
    let (m, valid) = manifest::parse(Some(raw), "slug", "2026-01-01T00:00:00.000Z");
    assert!(valid);
    assert_eq!((m.kind, m.title.as_str(), m.created_at.as_str()), ("slides", "T", "2026-01-01T00:00:00.000Z"));
    assert_eq!(
        manifest::serialize(&m),
        "{\n  \"title\": \"T\",\n  \"kind\": \"slides\",\n  \"entry\": \"index.html\",\n  \"createdAt\": \"2026-01-01T00:00:00.000Z\",\n  \"updatedAt\": \"2026-03-04T05:06:07Z\",\n  \"tweaks\": [\n    {\n      \"b\": 1,\n      \"a\": 2.5\n    }\n  ],\n  \"x\": {\n    \"z\": 1,\n    \"y\": []\n  }\n}\n"
    );
    let (none, valid) = manifest::parse(Some("[]"), "slug", "2026-01-01T00:00:00.000Z");
    assert!(!valid);
    assert_eq!(none.title, "slug");
}
#[test]
fn variants() {
    let list = json::parse(r#"[{"file":"b.html","label":" Bold "},{"file":"index.html"},{"file":"B.HTML"},"str",{"file":"../x.html"},{"file":"c.htm"},{"file":"d.html"},{"file":"e.html"},{"file":"f.html"}]"#).unwrap();
    let (files, warnings) = parse_variants(Some(&list), "index.html");
    let names: Vec<_> = files.iter().map(|(f, _)| f.as_str()).collect();
    assert_eq!(names, ["index.html", "b.html", "c.htm", "d.html", "e.html"]);
    assert_eq!(files[1].1, "Bold");
    assert!(warnings.contains(&"Variant 1 must be the entry page index.html; it was moved in front.".to_string()));
    assert!(warnings.contains(&"B.HTML is listed twice in design.json; the second entry was skipped.".to_string()));
    assert!(warnings.contains(&"Variant 4 in design.json has no file name and was skipped.".to_string()));
    assert_eq!(warnings.last().unwrap(), "design.json lists 6 variants; only the first 5 are shown.");
    assert_eq!(parse_variants(None, "a.html").0, [("a.html".to_string(), String::new())]);
}

#[test]
fn uncapped_variants_keep_everything_the_canvas_cap_drops() {
    let list = json::parse(r#"[{"file":"index.html"},{"file":"b.html"},{"file":"c.html"},{"file":"d.html"},{"file":"e.html"},{"file":"f.html"},{"file":"g.html"}]"#).unwrap();
    let (all, warnings) = manifest::parse_variants_uncapped(Some(&list), "index.html");
    assert_eq!(all.len(), 7);
    assert!(warnings.is_empty(), "{warnings:?}");
    let (capped, warnings) = parse_variants(Some(&list), "index.html");
    assert_eq!(capped, all[..manifest::MAX_VARIANTS]);
    assert_eq!(warnings, ["design.json lists 7 variants; only the first 5 are shown."]);
}

#[test]
fn staleness_classification() {
    use super::system_writes::{is_theme_config_file, stale_from_changed_paths};
    let v = |p: &[&str]| stale_from_changed_paths(&p.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    for yes in ["tailwind.config.ts", "web/Tailwind.Config.JS", "postcss.config.cjs", "design/tokens.json", "src/my-theme.txt", "a/Variables.scss", "styles/_vars.scss", "theme/_x.LESS"] {
        assert!(is_theme_config_file(yes), "{yes}");
    }
    for no in ["src/Theme_notes.txt", "tokens_x.json", "styles/vars.scss", "styles/sub/_x.scss", "xtailwind.config.ts", "tailwind.config", "src/th\\303\\251me.txt"] {
        assert!(!is_theme_config_file(no), "{no}");
    }
    let many = |n: usize| (0..n).map(|i| format!("ui/{i}.TSX")).collect::<Vec<_>>();
    assert_eq!(stale_from_changed_paths(&many(19)), serde_json::json!({"stale": false, "changedFiles": 19, "unknown": false}));
    assert_eq!(stale_from_changed_paths(&many(20))["stale"], true);
    assert_eq!(v(&["README.md"]), serde_json::json!({"stale": false, "changedFiles": 1, "unknown": false}));
    assert_eq!(v(&[]), serde_json::json!({"stale": false, "changedFiles": 0, "unknown": false}));
}

/// `date_corpus.json` is Bun's own answer for every input in every zone (`tests/contracts/gen-date-corpus.mjs`).
#[test]
fn date_corpus() {
    let corpus: serde_json::Value = serde_json::from_str(include_str!("date_corpus.json")).unwrap();
    let inputs: Vec<&str> = corpus["inputs"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let mut wrong = Vec::new();
    let mut total = 0;
    for (zone, answers) in corpus["zones"].as_object().unwrap() {
        let tz = jiff::tz::TimeZone::get(zone).unwrap();
        for (input, want) in inputs.iter().zip(answers.as_array().unwrap()) {
            total += 1;
            let got = jsdate::parse_ms_in(input, &tz);
            // tzdata history: Bun's copy has America/Sao_Paulo on standard time in Dec 1950, jiff's on summer time.
            if got != want.as_i64() && !(zone == "America/Sao_Paulo" && *input == "12/1/50") {
                wrong.push(format!("{zone} {input:?}: want {want}, got {got:?}"));
            }
        }
    }
    let shown: Vec<_> = wrong.iter().take(60).cloned().collect();
    assert!(wrong.is_empty(), "{} of {total} differ:\n{}", wrong.len(), shown.join("\n"));
}
