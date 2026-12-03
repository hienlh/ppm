//! Commander-compatible argument checking for commands that declare a fixed option set
//! (TS `commander@14`): unknown options and surplus operands are refused *before* the command
//! does any work, with Commander's wording and its "Did you mean" hint.

/// A command's declared shape. `flags` are its own boolean long options (without the dashes
/// being optional: write them as `"--json"`).
pub struct Spec {
    pub command: &'static str,
    pub flags: &'static [&'static str],
    /// Number of declared operands (`[backup]` is 1, `backup` has 0).
    pub operands: usize,
}

pub enum Outcome {
    Help,
    Version,
    Run(Parsed),
}

pub struct Parsed {
    /// The declared flags that were given, in order, as written (`--json`).
    pub flags: Vec<String>,
    pub operands: Vec<String>,
}

impl Parsed {
    pub fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    /// `flags`, then `--`, then the operands: a form in which an operand that starts with `-`
    /// can never be read as a flag again.
    pub fn normalized(&self) -> Vec<String> {
        let mut out = self.flags.clone();
        if !self.operands.is_empty() {
            out.push("--".into());
            out.extend(self.operands.iter().cloned());
        }
        out
    }
}

/// Parses `args` (the tokens after the command name) the way Commander does: options and
/// operands may mix, `--` ends options, `-h/--help` and `-V/--version` are honoured, the first
/// unknown option (and everything after it) is set aside and refused after help is considered.
/// `Err` is the complete stderr text.
pub fn parse(spec: &Spec, args: &[String]) -> Result<Outcome, String> {
    let mut flags = Vec::new();
    let mut operands: Vec<String> = Vec::new();
    let mut unknown: Vec<&str> = Vec::new();
    let mut help = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        if !unknown.is_empty() {
            unknown.push(arg);
            continue;
        }
        if arg == "--" {
            operands.extend(args[i..].iter().cloned());
            break;
        }
        match arg {
            "-h" | "--help" => help = true,
            "-V" | "--version" => return Ok(Outcome::Version),
            a if spec.flags.contains(&a) => flags.push(a.to_owned()),
            a if a.len() > 1 && a.starts_with('-') => unknown.push(a),
            a => operands.push(a.to_owned()),
        }
    }
    if help || unknown.iter().any(|a| *a == "-h" || *a == "--help") {
        return Ok(Outcome::Help);
    }
    if let Some(first) = unknown.first() {
        return Err(unknown_option(spec, first));
    }
    if operands.len() > spec.operands {
        return Err(format!(
            "error: too many arguments for '{}'. Expected {} argument{} but got {}.",
            spec.command,
            spec.operands,
            if spec.operands == 1 { "" } else { "s" },
            operands.len()
        ));
    }
    Ok(Outcome::Run(Parsed { flags, operands }))
}

fn unknown_option(spec: &Spec, flag: &str) -> String {
    let mut candidates: Vec<&str> = spec.flags.to_vec();
    candidates.extend(["--help", "--version"]);
    let suggestion = if flag.starts_with("--") {
        suggest_similar(flag, &candidates)
    } else {
        String::new()
    };
    format!("error: unknown option '{flag}'{suggestion}")
}

/// Commander's `suggestSimilar` for long options.
fn suggest_similar(word: &str, candidates: &[&str]) -> String {
    const MAX_DISTANCE: usize = 3;
    let word: Vec<char> = word[2..].chars().collect();
    let mut seen: Vec<&str> = Vec::new();
    for c in candidates {
        if !seen.contains(c) {
            seen.push(c);
        }
    }
    let mut similar: Vec<String> = Vec::new();
    let mut best = MAX_DISTANCE;
    for cand in seen {
        let cand = &cand[2..];
        let cand_chars: Vec<char> = cand.chars().collect();
        if cand_chars.len() <= 1 {
            continue;
        }
        let distance = edit_distance(&word, &cand_chars);
        let length = word.len().max(cand_chars.len());
        let similarity = (length - distance.min(length)) as f64 / length as f64;
        if similarity > 0.4 {
            if distance < best {
                best = distance;
                similar = vec![cand.to_owned()];
            } else if distance == best {
                similar.push(cand.to_owned());
            }
        }
    }
    similar.sort();
    let similar: Vec<String> = similar.into_iter().map(|c| format!("--{c}")).collect();
    match similar.len() {
        0 => String::new(),
        1 => format!("\n(Did you mean {}?)", similar[0]),
        _ => format!("\n(Did you mean one of {}?)", similar.join(", ")),
    }
}

/// Optimal string alignment distance, as in Commander.
fn edit_distance(a: &[char], b: &[char]) -> usize {
    if a.len().abs_diff(b.len()) > 3 {
        return a.len().max(b.len());
    }
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for j in 1..=b.len() {
        for i in 1..=a.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    const BACKUP: Spec = Spec { command: "backup", flags: &["--json"], operands: 0 };
    const RESTORE: Spec =
        Spec { command: "restore", flags: &["--list", "--force", "--json"], operands: 1 };

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn err(spec: &Spec, a: &[&str]) -> String {
        match parse(spec, &args(a)) {
            Err(e) => e,
            Ok(_) => panic!("expected an error for {a:?}"),
        }
    }

    #[test]
    fn unknown_options_match_commander() {
        assert_eq!(err(&BACKUP, &["--foo"]), "error: unknown option '--foo'");
        assert_eq!(
            err(&RESTORE, &["--lsit"]),
            "error: unknown option '--lsit'\n(Did you mean --list?)"
        );
        assert_eq!(
            err(&RESTORE, &["--list", "--jsno"]),
            "error: unknown option '--jsno'\n(Did you mean --json?)"
        );
        assert_eq!(err(&RESTORE, &["-x"]), "error: unknown option '-x'");
        assert_eq!(
            err(&BACKUP, &["--json=1"]),
            "error: unknown option '--json=1'\n(Did you mean --json?)"
        );
        // The first unknown wins and swallows what follows.
        assert_eq!(
            err(&RESTORE, &["--list", "--json", "--foo", "--bar"]),
            "error: unknown option '--foo'"
        );
        // A command declares no `--profile`: only the tokens before the command are read.
        assert_eq!(err(&BACKUP, &["--profile", "dev"]), "error: unknown option '--profile'");
    }

    #[test]
    fn surplus_operands_match_commander() {
        assert_eq!(
            err(&BACKUP, &["extra"]),
            "error: too many arguments for 'backup'. Expected 0 arguments but got 1."
        );
        assert_eq!(
            err(&BACKUP, &["--", "x"]),
            "error: too many arguments for 'backup'. Expected 0 arguments but got 1."
        );
        assert_eq!(
            err(&BACKUP, &["-"]),
            "error: too many arguments for 'backup'. Expected 0 arguments but got 1."
        );
        assert_eq!(
            err(&RESTORE, &["a", "b"]),
            "error: too many arguments for 'restore'. Expected 1 argument but got 2."
        );
    }

    #[test]
    fn help_version_and_operands() {
        assert!(matches!(parse(&BACKUP, &args(&["--foo", "-h"])), Ok(Outcome::Help)));
        assert!(matches!(parse(&RESTORE, &args(&["a", "b", "--help"])), Ok(Outcome::Help)));
        assert!(matches!(parse(&BACKUP, &args(&["-V"])), Ok(Outcome::Version)));
        // Commander prints the version the moment it reads it; help is only considered afterwards.
        assert!(matches!(parse(&BACKUP, &args(&["-h", "-V"])), Ok(Outcome::Version)));
        // `--foo` came first, so a later `-V` is just part of what is refused.
        assert_eq!(err(&BACKUP, &["--foo", "-V"]), "error: unknown option '--foo'");
        let Ok(Outcome::Run(p)) = parse(&RESTORE, &args(&["--list", "x"])) else {
            panic!("--list x runs");
        };
        assert!(p.has("--list") && !p.has("--force"));
        assert_eq!(p.operands, vec!["x"]);
        let Ok(Outcome::Run(p)) = parse(&RESTORE, &args(&["--", "--weird"])) else {
            panic!("operand after -- runs");
        };
        assert_eq!(p.operands, vec!["--weird"]);
        assert_eq!(p.normalized(), vec!["--", "--weird"]);
    }
}
