//! Allowlist-based getopt argument parser for the Assistant's read-only shell classifier.
//! Exact port of `services/assistant/readonly-shell/readonly-argv-parser.ts` (pin `b22b8718`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValueKind {
    Text,
    Number,
    Path,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FlagSpec<'a> {
    pub flags: &'a [&'a str],
    pub values: &'a [(&'a str, ValueKind)],
    pub attached: &'a [&'a str],
    pub numeric_shorthand: bool,
    pub clusters: bool,
}

impl Default for FlagSpec<'_> {
    fn default() -> Self {
        Self { flags: &[], values: &[], attached: &[], numeric_shorthand: false, clusters: true }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedFlag {
    pub name: String,
    pub value: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedArgv {
    pub flags: Vec<ParsedFlag>,
    pub positionals: Vec<String>,
    pub value_paths: Vec<String>,
}

fn is_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if matches!(b.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start {
        return false;
    }
    let suffix = &b[i..];
    suffix.len() <= 2 && suffix.iter().all(|c| c.is_ascii_alphabetic())
}

fn value_kind(values: &[(&str, ValueKind)], name: &str) -> Option<ValueKind> {
    values.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

fn take_value(
    out: &mut ParsedArgv,
    spec: &FlagSpec<'_>,
    name: &str,
    value: Option<&str>,
) -> Result<(), String> {
    let Some(value) = value else {
        return Err(format!("{name} needs a value"));
    };
    let kind = value_kind(spec.values, name).unwrap();
    if kind == ValueKind::Number && !is_number(value) {
        return Err(format!("{name} takes a number, not {:?}", value));
    }
    if kind == ValueKind::Path {
        out.value_paths.push(value.to_owned());
    }
    out.flags.push(ParsedFlag { name: name.to_owned(), value: Some(value.to_owned()) });
    Ok(())
}

pub(crate) fn parse_argv(args: &[String], spec: &FlagSpec<'_>, permute: bool) -> Result<ParsedArgv, String> {
    let mut out = ParsedArgv::default();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            out.positionals.extend(args[i + 1..].iter().cloned());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            out.positionals.push(arg.clone());
            i += 1;
            continue;
        }
        if !permute && !out.positionals.is_empty() {
            return Err(format!("{arg} after a positional argument may be read as a file name"));
        }
        if spec.flags.contains(&arg.as_str()) {
            out.flags.push(ParsedFlag { name: arg.clone(), value: None });
            i += 1;
            continue;
        }
        if spec.numeric_shorthand
            && arg.len() > 1
            && arg.as_bytes()[0] == b'-'
            && arg.as_bytes()[1..].iter().all(|b| b.is_ascii_digit())
        {
            out.flags.push(ParsedFlag { name: "-n".into(), value: Some(arg[1..].to_owned()) });
            i += 1;
            continue;
        }
        if arg.starts_with("--") {
            let (name, eq_val) = match arg.find('=') {
                Some(pos) => (&arg[..pos], Some(&arg[pos + 1..])),
                None => (arg.as_str(), None),
            };
            if spec.attached.contains(&name) {
                out.flags.push(ParsedFlag { name: name.to_owned(), value: eq_val.map(str::to_owned) });
                i += 1;
                continue;
            }
            if value_kind(spec.values, name).is_none() {
                return Err(format!("{name} is not a flag PPM knows to only read"));
            }
            let val = match eq_val {
                Some(v) => Some(v),
                None => {
                    i += 1;
                    args.get(i).map(String::as_str)
                }
            };
            take_value(&mut out, spec, name, val)?;
            i += 1;
            continue;
        }
        if !spec.clusters {
            if value_kind(spec.values, arg.as_str()).is_none() {
                return Err(format!("{arg} is not a flag PPM knows to only read"));
            }
            i += 1;
            take_value(&mut out, spec, arg, args.get(i).map(String::as_str))?;
            i += 1;
            continue;
        }
        // Short cluster (ASCII single-letter flags; non-ASCII fails closed).
        let bytes = arg.as_bytes();
        let mut j = 1;
        while j < bytes.len() {
            if !bytes[j].is_ascii() {
                return Err(format!("{arg} is not a flag PPM knows to only read"));
            }
            let short = format!("-{}", bytes[j] as char);
            if spec.flags.contains(&short.as_str()) {
                out.flags.push(ParsedFlag { name: short, value: None });
                j += 1;
                continue;
            }
            if value_kind(spec.values, &short).is_none() {
                return Err(format!("{short} is not a flag PPM knows to only read"));
            }
            let rest = &arg[j + 1..];
            let val = if !rest.is_empty() {
                Some(rest)
            } else {
                i += 1;
                args.get(i).map(String::as_str)
            };
            take_value(&mut out, spec, &short, val)?;
            break;
        }
        i += 1;
    }
    Ok(out)
}

pub(crate) fn has_flag(parsed: &ParsedArgv, names: &[&str]) -> bool {
    parsed.flags.iter().any(|f| names.contains(&f.name.as_str()))
}

pub(crate) fn flag_values<'a>(parsed: &'a ParsedArgv, names: &[&str]) -> Vec<&'a str> {
    parsed
        .flags
        .iter()
        .filter(|f| names.contains(&f.name.as_str()))
        .filter_map(|f| f.value.as_deref())
        .collect()
}
