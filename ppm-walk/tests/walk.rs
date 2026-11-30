use ppm_walk::{compact, walk};
use std::fs;
#[test]
fn breadth_first_cut_depth_first_output() {
    let root = std::env::temp_dir().join(format!("ppm-walk-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for dir in ["left", "right"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("child"), "").unwrap();
    }
    let names: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    for cap in [3, 4] {
        let (entries, cut) = walk(&root, &[], None, cap);
        let mut expected = vec![
            format!("d{}", names[0]),
            format!("f{}/child", names[0]),
            format!("d{}", names[1]),
        ];
        if cap == 4 {
            expected.push(format!("f{}/child", names[1]));
        }
        assert_eq!(compact(&entries), expected.join("\0").as_bytes());
        assert_eq!(cut, cap == 3);
    }
    fs::remove_dir_all(root).unwrap();
}

// Reuse ppm/4's patterns, paths and seeded generator. Its legacy JS regex is
// the oracle, including JS line terminators and backslash normalization.
#[test]
fn glob_corpus() {
    let corpus = include_str!("../../../tests/unit/services/file-glob-regex.test.ts");
    let source = corpus
        .split_once("function oldGlobRegex")
        .unwrap()
        .1
        .split_once("describe(")
        .unwrap()
        .0;
    let script = format!(
        r#"function oldGlobRegex{source}
      const paths = [...new Set([...PATHS,...randomPaths(2000)].map(p => p.replaceAll("\\\\","/")))];
      console.log(JSON.stringify(PATTERNS.map(p => [p, paths.map(s => [s, oldGlobRegex(p).test(s)])])));
    "#
    );
    let out = std::process::Command::new("bun")
        .args(["-e", &script])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cases: Vec<(String, Vec<(String, bool)>)> = serde_json::from_slice(&out.stdout).unwrap();
    for (pattern, paths) in cases {
        let re = ppm_walk::glob_to_regex(&pattern);
        for (path, expected) in paths {
            assert_eq!(re.is_match(&path), expected, "{pattern} {path:?}");
        }
    }
}
