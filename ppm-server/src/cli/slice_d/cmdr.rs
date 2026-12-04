//! Commander 14.0.3 emulation for the `ppm` subcommands of slice (d).
//!
//! The TS CLI is a `commander` program; every usage error, help page and "Did you mean" hint a
//! user sees comes from it. This module ports the parts of `lib/command.js`, `lib/help.js`,
//! `lib/option.js` and `lib/suggestSimilar.js` those commands use, so a family only *declares*
//! its tree (`Cmd::new("get [key]", "…").opt("--json", "Print JSON")`) and gets Commander's
//! parsing, errors and help byte for byte:
//!
//! - options are read wherever they stand, `--` ends them, `-abc` groups and `--opt=value` work,
//!   the first unknown option (and everything after it) is set aside for the sub-command level;
//! - a leaf refuses unknown options first, then missing operands, then surplus ones;
//! - a group with no sub-command prints its help to stderr and exits 1; `help [command]` exists
//!   on every group;
//! - help wraps descriptions at 80 columns (the terminal's width when the stream is a TTY) and
//!   pads terms to the longest one.
//!
//! Nothing here prints: a caller gets either [`Matches`] or an [`Exit`] to emit.

use crate::basic::appearance::utf16_len;
use icu_collator::Collator;
use regex::Regex;
use std::{cmp::Ordering, io::IsTerminal, process, sync::OnceLock};

// =========================================================================
// Declarations
// =========================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OptKind {
    Flag,
    /// `<value>`
    Required,
    /// `[value]`: takes the next token as its value unless that looks like an option.
    Optional,
}

#[derive(Clone, Debug)]
pub struct Opt {
    flags: String,
    desc: String,
    short: Option<String>,
    long: String,
    kind: OptKind,
    variadic: bool,
    is_version: bool,
    /// Declared with `requiredOption`: the command refuses to run without it.
    mandatory: bool,
    /// `.option(flags, desc, collect, [])`: each use adds one value to a list.
    collect: bool,
    /// The JSON of the default, as help prints it: `(default: "50")`, `(default: [])`.
    default_json: Option<String>,
    /// `new Option(...).hideHelp()`: parsed like any option, never listed or suggested.
    hidden: bool,
}

impl Opt {
    /// `flags` as Commander takes them: `--json`, `-n, --name <name>`, `--exclude <globs...>`.
    pub fn new(flags: &str, desc: &str) -> Opt {
        let (short, long, rest) = split_option_flags(flags);
        let (kind, variadic) = match rest {
            Some(r) if r.starts_with('<') => (OptKind::Required, r.ends_with("...>")),
            Some(r) if r.starts_with('[') => (OptKind::Optional, false),
            Some(r) => panic!("unsupported option value spec '{r}' in '{flags}'"),
            None => (OptKind::Flag, false),
        };
        Opt {
            flags: flags.to_owned(),
            desc: desc.to_owned(),
            short,
            long,
            kind,
            variadic,
            is_version: false,
            mandatory: false,
            collect: false,
            default_json: None,
            hidden: false,
        }
    }

    fn is(&self, arg: &str) -> bool {
        self.short.as_deref() == Some(arg) || self.long == arg
    }
}

/// Commander's `splitOptionFlags` for the shapes the CLI declares: optional short, a long, and
/// an optional `<value>` spec.
fn split_option_flags(flags: &str) -> (Option<String>, String, Option<&str>) {
    let mut parts = flags
        .split([' ', '|', ','])
        .filter(|s| !s.is_empty())
        .peekable();
    let mut short = None;
    let mut long = None;
    if let Some(p) = parts.peek() {
        let b = p.as_bytes();
        if b.len() == 2 && b[0] == b'-' && b[1] != b'-' {
            short = parts.next().map(str::to_owned);
        }
    }
    if let Some(p) = parts.peek() {
        if p.starts_with("--") && p.len() > 2 {
            long = parts.next().map(str::to_owned);
        }
    }
    let long = long.unwrap_or_else(|| panic!("option '{flags}' has no long flag"));
    let rest = parts.next();
    // The value spec is the remainder of the original string from its first token.
    let spec = rest.map(|r| {
        let at = flags.find(r).expect("token comes from flags");
        &flags[at..]
    });
    (short, long, spec)
}

#[derive(Clone, Debug)]
struct Arg {
    name: String,
    required: bool,
    variadic: bool,
    /// `.argument(spec, description)`: when any operand has one, help lists them all.
    desc: String,
}

impl Arg {
    fn display(&self) -> String {
        let name = format!("{}{}", self.name, if self.variadic { "..." } else { "" });
        if self.required {
            format!("<{name}>")
        } else {
            format!("[{name}]")
        }
    }
}

#[derive(Clone, Debug)]
pub struct Cmd {
    name: String,
    desc: String,
    args: Vec<Arg>,
    opts: Vec<Opt>,
    subs: Vec<Cmd>,
    version: Option<String>,
    /// `.allowUnknownOption()`: an option the command does not declare is not an error.
    allow_unknown: bool,
    /// `.allowExcessArguments()`: more operands than declared are not an error.
    allow_excess: bool,
    /// Has an action of its own as well as sub-commands (`results` runs by itself and has `delete`).
    action: bool,
}

impl Cmd {
    /// `"get [key]"`, `"set <key> <value>"`, `"reset [command]"`, `"files"`.
    pub fn new(name_and_args: &str, desc: &str) -> Cmd {
        let mut it = name_and_args.split_whitespace();
        let name = it.next().expect("a command has a name").to_owned();
        let args = it
            .map(|tok| {
                let (required, inner) = match (tok.strip_prefix('<'), tok.strip_prefix('[')) {
                    (Some(i), _) => (true, i.strip_suffix('>').expect("closing >")),
                    (_, Some(i)) => (false, i.strip_suffix(']').expect("closing ]")),
                    _ => panic!("bad argument spec '{tok}'"),
                };
                let (name, variadic) = match inner.strip_suffix("...") {
                    Some(n) => (n, true),
                    None => (inner, false),
                };
                Arg { name: name.to_owned(), required, variadic, desc: String::new() }
            })
            .collect();
        Cmd {
            name,
            desc: desc.to_owned(),
            args,
            opts: Vec::new(),
            subs: Vec::new(),
            version: None,
            allow_unknown: false,
            allow_excess: false,
            action: false,
        }
    }

    /// The description of an operand declared in the name (`.argument("[command]", "…")`).
    pub fn arg_desc(mut self, name: &str, desc: &str) -> Cmd {
        let arg = self
            .args
            .iter_mut()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("no operand named '{name}'"));
        arg.desc = desc.to_owned();
        self
    }

    /// Commander's `.allowUnknownOption()`.
    pub fn allow_unknown_option(mut self) -> Cmd {
        self.allow_unknown = true;
        self
    }

    /// Commander's `.allowExcessArguments()`.
    pub fn allow_excess_arguments(mut self) -> Cmd {
        self.allow_excess = true;
        self
    }

    pub fn opt(mut self, flags: &str, desc: &str) -> Cmd {
        self.opts.push(Opt::new(flags, desc));
        self
    }

    #[allow(dead_code)] // declared by the families after Family 1
    /// `.option(flags, desc, collect, [])`: repeat the option to build a list.
    pub fn collect_opt(mut self, flags: &str, desc: &str) -> Cmd {
        let mut o = Opt::new(flags, desc);
        o.collect = true;
        o.default_json = Some("[]".to_owned());
        self.opts.push(o);
        self
    }

    #[allow(dead_code)] // declared by the families after Family 1
    /// `.option(flags, desc, default)`: help shows `(default: <json>)`; reading it is the
    /// handler's (`Matches::value` is `None` when the option was not given).
    pub fn opt_default(mut self, flags: &str, desc: &str, default_json: &str) -> Cmd {
        let mut o = Opt::new(flags, desc);
        o.default_json = Some(default_json.to_owned());
        self.opts.push(o);
        self
    }

    #[allow(dead_code)] // declared by the families after Family 1
    /// Commander's `requiredOption`.
    pub fn required_opt(mut self, flags: &str, desc: &str) -> Cmd {
        let mut o = Opt::new(flags, desc);
        o.mandatory = true;
        self.opts.push(o);
        self
    }

    /// `.action(...)` on a command that also has sub-commands: with no sub-command named it runs.
    pub fn runs(mut self) -> Cmd {
        self.action = true;
        self
    }

    /// `.addOption(new Option(flags, desc).hideHelp())`.
    pub fn hidden_opt(mut self, flags: &str, desc: &str) -> Cmd {
        let mut o = Opt::new(flags, desc);
        o.hidden = true;
        self.opts.push(o);
        self
    }

    pub fn sub(mut self, sub: Cmd) -> Cmd {
        self.subs.push(sub);
        self
    }

    /// The root program: `-V, --version`.
    pub fn program(name: &str, desc: &str, version: &str) -> Cmd {
        let mut c = Cmd::new(name, desc);
        let mut v = Opt::new("-V, --version", "output the version number");
        v.is_version = true;
        c.opts.push(v);
        c.version = Some(version.to_owned());
        c
    }

    fn is_leaf(&self) -> bool {
        self.subs.is_empty()
    }

    fn find_sub(&self, name: &str) -> Option<&Cmd> {
        self.subs.iter().find(|c| c.name == name)
    }

    fn find_opt(&self, arg: &str) -> Option<&Opt> {
        self.opts.iter().find(|o| o.is(arg))
    }

    /// Commander adds an implicit `help [command]` to every command with sub-commands, unless the
    /// command has an action handler of its own (`_getHelpCommand`).
    fn has_help_command(&self) -> bool {
        !self.subs.is_empty() && !self.action && self.find_sub("help").is_none()
    }

    /// `subcommandTerm`: `name [options] <args>`; `[options]` when it declares any option.
    fn term(&self) -> String {
        let args: Vec<String> = self.args.iter().map(Arg::display).collect();
        let mut t = self.name.clone();
        if !self.opts.is_empty() {
            t.push_str(" [options]");
        }
        if !args.is_empty() {
            t.push(' ');
            t.push_str(&args.join(" "));
        }
        t
    }

    /// `usage()`: `[options] [command] <args>`; the built-in help option is always there.
    fn usage(&self) -> String {
        let mut parts = vec!["[options]".to_owned()];
        if !self.subs.is_empty() {
            parts.push("[command]".to_owned());
        }
        parts.extend(self.args.iter().map(Arg::display));
        parts.join(" ")
    }
}

// =========================================================================
// Results
// =========================================================================

/// What a command asks of its caller instead of running: text for stdout/stderr and the exit
/// code (Commander's `help()`, `error()`, `--version`).
#[derive(Debug, PartialEq, Eq)]
pub struct Exit {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

impl Exit {
    pub fn emit(self) -> ! {
        use std::io::Write;
        let _ = std::io::stdout().write_all(self.stdout.as_bytes());
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().write_all(self.stderr.as_bytes());
        process::exit(self.code)
    }

    fn error(message: String) -> Exit {
        Exit { stdout: String::new(), stderr: format!("{message}\n"), code: 1 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OptVal {
    Flag,
    Value(String),
    Many(Vec<String>),
}

#[derive(Debug)]
pub struct Matches {
    /// Command names below the root: `["settings", "files", "set"]`.
    pub path: Vec<String>,
    /// Operands as given (a variadic last operand takes the rest).
    pub args: Vec<String>,
    opts: Vec<(String, OptVal)>,
}

impl Matches {
    pub fn flag(&self, long: &str) -> bool {
        self.opts.iter().any(|(k, _)| k == long)
    }

    /// The last value given to a `<value>` option.
    pub fn value(&self, long: &str) -> Option<&str> {
        match self.opts.iter().find(|(k, _)| k == long) {
            Some((_, OptVal::Value(v))) => Some(v),
            _ => None,
        }
    }

    /// Every value of a variadic option, in order, across repeats.
    pub fn many(&self, long: &str) -> Option<&[String]> {
        match self.opts.iter().find(|(k, _)| k == long) {
            Some((_, OptVal::Many(v))) => Some(v),
            _ => None,
        }
    }

    pub fn arg(&self, i: usize) -> Option<&str> {
        self.args.get(i).map(String::as_str)
    }
}

// =========================================================================
// Parsing (command.js)
// =========================================================================

struct Split {
    operands: Vec<String>,
    unknown: Vec<String>,
}

fn maybe_option(arg: &str) -> bool {
    arg.chars().count() > 1 && arg.starts_with('-')
}

fn negative_number_arg(chain: &[&Cmd], arg: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^-(\d+|\d*\.\d+)(e[+-]?\d+)?$").unwrap());
    if !re.is_match(arg) {
        return false;
    }
    !chain.iter().any(|c| {
        c.opts.iter().filter_map(|o| o.short.as_deref()).any(|s| {
            let b = s.as_bytes();
            b.len() == 2 && b[1].is_ascii_digit()
        })
    })
}

fn store(vals: &mut Vec<(String, OptVal)>, opt: &Opt, value: Option<String>) {
    let new = match (opt.kind, value) {
        (OptKind::Flag, _) => OptVal::Flag,
        (OptKind::Required, Some(v)) if opt.variadic || opt.collect => {
            // Commander concatenates the values of a repeated variadic or collecting option.
            let mut all = match vals.iter().find(|(k, _)| *k == opt.long) {
                Some((_, OptVal::Many(prev))) => prev.clone(),
                _ => Vec::new(),
            };
            all.push(v);
            OptVal::Many(all)
        }
        (OptKind::Required, Some(v)) => OptVal::Value(v),
        (OptKind::Required, None) => unreachable!("a required option always has a value here"),
        (OptKind::Optional, Some(v)) => OptVal::Value(v),
        // Commander stores `true` for an optional-value option given with no value.
        (OptKind::Optional, None) => OptVal::Flag,
    };
    match vals.iter_mut().find(|(k, _)| *k == opt.long) {
        Some(slot) => slot.1 = new,
        None => vals.push((opt.long.clone(), new)),
    }
}

/// `parseOptions`: `chain` is the command and its ancestors (the command last).
fn parse_options(
    chain: &[&Cmd],
    args: &[String],
    vals: &mut Vec<(String, OptVal)>,
) -> Result<Split, Exit> {
    let cmd = *chain.last().expect("a chain has a command");
    let mut operands: Vec<String> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    let mut to_unknown = false;
    let mut active_variadic: Option<&Opt> = None;
    let mut active_group: Option<String> = None;
    let mut i = 0;
    while i < args.len() || active_group.is_some() {
        let arg: String = match active_group.take() {
            Some(g) => g,
            None => {
                i += 1;
                args[i - 1].clone()
            }
        };

        if arg == "--" {
            if to_unknown {
                unknown.push(arg);
                unknown.extend(args[i..].iter().cloned());
            } else {
                operands.extend(args[i..].iter().cloned());
            }
            break;
        }

        if let Some(opt) = active_variadic {
            if !maybe_option(&arg) || negative_number_arg(chain, &arg) {
                store(vals, opt, Some(arg));
                continue;
            }
        }
        active_variadic = None;

        if maybe_option(&arg) {
            if let Some(opt) = cmd.find_opt(&arg) {
                if opt.is_version {
                    return Err(version_exit(cmd));
                }
                if opt.kind == OptKind::Required {
                    let Some(value) = args.get(i).cloned() else {
                        return Err(Exit::error(format!(
                            "error: option '{}' argument missing",
                            opt.flags
                        )));
                    };
                    i += 1;
                    store(vals, opt, Some(value));
                } else if opt.kind == OptKind::Optional {
                    // The historical rule: the next token is the value unless it is an option.
                    let value = args.get(i).filter(|a| !maybe_option(a)).cloned();
                    if value.is_some() {
                        i += 1;
                    }
                    store(vals, opt, value);
                } else {
                    store(vals, opt, None);
                }
                active_variadic = opt.variadic.then_some(opt);
                continue;
            }
        }

        // `-abc`: eat the first flag when it is known.
        let mut cs = arg.chars();
        if arg.chars().count() > 2 && cs.next() == Some('-') {
            if let Some(second) = cs.next().filter(|c| *c != '-') {
                if let Some(opt) = cmd.find_opt(&format!("-{second}")) {
                    if opt.is_version {
                        return Err(version_exit(cmd));
                    }
                    let tail: String = arg.chars().skip(2).collect();
                    if opt.kind != OptKind::Flag {
                        store(vals, opt, Some(tail));
                    } else {
                        store(vals, opt, None);
                        active_group = Some(format!("-{tail}"));
                    }
                    continue;
                }
            }
        }

        // `--name=value` for a known option that takes a value.
        if arg.starts_with("--") {
            if let Some(eq) = arg[2..].find('=').filter(|e| *e > 0).map(|e| e + 2) {
                if let Some(opt) = cmd.find_opt(&arg[..eq]) {
                    if opt.kind != OptKind::Flag {
                        store(vals, opt, Some(arg[eq + 1..].to_owned()));
                        continue;
                    }
                }
            }
        }

        if !to_unknown
            && maybe_option(&arg)
            && !(cmd.subs.is_empty() && negative_number_arg(chain, &arg))
        {
            to_unknown = true;
        }
        if to_unknown {
            unknown.push(arg);
        } else {
            operands.push(arg);
        }
    }
    Ok(Split { operands, unknown })
}

fn version_exit(cmd: &Cmd) -> Exit {
    let v = cmd.version.clone().unwrap_or_default();
    Exit { stdout: format!("{v}\n"), stderr: String::new(), code: 0 }
}

/// Parses `args` (everything after the program name) against `root`.
pub fn parse(root: &Cmd, args: &[String]) -> Result<Matches, Exit> {
    parse_command(&[root], Vec::new(), args.to_vec())
}

fn parse_command(chain: &[&Cmd], operands: Vec<String>, unknown: Vec<String>) -> Result<Matches, Exit> {
    let cmd = *chain.last().expect("a chain has a command");
    let mut vals = Vec::new();
    let parsed = parse_options(chain, &unknown, &mut vals)?;
    let mut operands = operands;
    operands.extend(parsed.operands);
    let unknown = parsed.unknown;
    let args: Vec<String> = operands.iter().chain(unknown.iter()).cloned().collect();

    if let Some(sub) = operands.first().and_then(|n| cmd.find_sub(n)) {
        let mut next = chain.to_vec();
        next.push(sub);
        return parse_command(&next, operands[1..].to_vec(), unknown);
    }
    if cmd.has_help_command() && operands.first().map(String::as_str) == Some("help") {
        return Err(dispatch_help(chain, operands.get(1).map(String::as_str)));
    }
    if !cmd.subs.is_empty() && args.is_empty() && !cmd.action {
        return Err(help_exit(chain, true));
    }
    if unknown.iter().any(|a| a == "-h" || a == "--help") {
        return Err(help_exit(chain, false));
    }
    if let Some(missing) = cmd
        .opts
        .iter()
        .find(|o| o.mandatory && !vals.iter().any(|(k, _)| *k == o.long))
    {
        return Err(Exit::error(format!(
            "error: required option '{}' not specified",
            missing.flags
        )));
    }
    let check_unknown = || -> Result<(), Exit> {
        match unknown.first() {
            Some(first) if !cmd.allow_unknown => Err(unknown_option(chain, first)),
            _ => Ok(()),
        }
    };

    if cmd.is_leaf() || cmd.action {
        check_unknown()?;
        process_arguments(chain, &args)?;
        return Ok(Matches {
            path: chain[1..].iter().map(|c| c.name.clone()).collect(),
            args,
            opts: vals,
        });
    }
    if !operands.is_empty() {
        return Err(unknown_command(cmd, &args[0]));
    }
    check_unknown()?;
    Err(help_exit(chain, true))
}

fn dispatch_help(chain: &[&Cmd], name: Option<&str>) -> Exit {
    let cmd = *chain.last().unwrap();
    match name {
        None => help_exit(chain, false),
        Some(n) => match cmd.find_sub(n) {
            Some(sub) => {
                let mut next = chain.to_vec();
                next.push(sub);
                help_exit(&next, false)
            }
            None => help_exit(chain, true),
        },
    }
}

fn process_arguments(chain: &[&Cmd], args: &[String]) -> Result<(), Exit> {
    let cmd = *chain.last().unwrap();
    for (i, a) in cmd.args.iter().enumerate() {
        if a.required && args.get(i).is_none() {
            return Err(Exit::error(format!(
                "error: missing required argument '{}'",
                a.name
            )));
        }
    }
    if cmd.args.last().is_some_and(|a| a.variadic) || cmd.allow_excess {
        return Ok(());
    }
    if args.len() > cmd.args.len() {
        let expected = cmd.args.len();
        let for_sub = if chain.len() > 1 { format!(" for '{}'", cmd.name) } else { String::new() };
        return Err(Exit::error(format!(
            "error: too many arguments{for_sub}. Expected {expected} argument{} but got {}.",
            if expected == 1 { "" } else { "s" },
            args.len()
        )));
    }
    Ok(())
}

fn unknown_option(chain: &[&Cmd], flag: &str) -> Exit {
    let mut suggestion = String::new();
    if flag.starts_with("--") {
        let mut candidates: Vec<String> = Vec::new();
        for c in chain.iter().rev() {
            candidates.extend(c.opts.iter().filter(|o| !o.hidden).map(|o| o.long.clone()));
            candidates.push("--help".to_owned());
        }
        suggestion = suggest_similar(flag, &candidates);
    }
    Exit::error(format!("error: unknown option '{flag}'{suggestion}"))
}

fn unknown_command(cmd: &Cmd, name: &str) -> Exit {
    let mut candidates: Vec<String> = cmd.subs.iter().map(|c| c.name.clone()).collect();
    if cmd.has_help_command() {
        candidates.push("help".to_owned());
    }
    let suggestion = suggest_similar(name, &candidates);
    Exit::error(format!("error: unknown command '{name}'{suggestion}"))
}

// =========================================================================
// suggestSimilar.js
// =========================================================================

fn edit_distance(a: &[u16], b: &[u16]) -> usize {
    const MAX_DISTANCE: usize = 3;
    if a.len().abs_diff(b.len()) > MAX_DISTANCE {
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
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

pub fn suggest_similar(word: &str, candidates: &[String]) -> String {
    const MAX_DISTANCE: usize = 3;
    if candidates.is_empty() {
        return String::new();
    }
    let mut unique: Vec<&str> = Vec::new();
    for c in candidates {
        if !unique.contains(&c.as_str()) {
            unique.push(c);
        }
    }
    let searching_options = word.starts_with("--");
    let strip = |s: &str| -> String {
        if searching_options {
            s.chars().skip(2).collect()
        } else {
            s.to_owned()
        }
    };
    let word_u: Vec<u16> = strip(word).encode_utf16().collect();
    let mut similar: Vec<String> = Vec::new();
    let mut best = MAX_DISTANCE;
    for cand in unique {
        let cand = strip(cand);
        let cand_u: Vec<u16> = cand.encode_utf16().collect();
        if cand_u.len() <= 1 {
            continue;
        }
        let distance = edit_distance(&word_u, &cand_u);
        let length = word_u.len().max(cand_u.len());
        let similarity = (length as f64 - distance as f64) / length as f64;
        if similarity > 0.4 {
            if distance < best {
                best = distance;
                similar = vec![cand];
            } else if distance == best {
                similar.push(cand);
            }
        }
    }
    let cmp = locale_compare_fn();
    similar.sort_by(|a, b| cmp(a, b));
    if searching_options {
        similar = similar.into_iter().map(|c| format!("--{c}")).collect();
    }
    match similar.len() {
        0 => String::new(),
        1 => format!("\n(Did you mean {}?)", similar[0]),
        _ => format!("\n(Did you mean one of {}?)", similar.join(", ")),
    }
}

/// JS `a.localeCompare(b)` (ICU root collation, as Node's default locale orders ASCII).
pub fn locale_compare_fn() -> impl Fn(&str, &str) -> Ordering {
    let collator = Collator::try_new(Default::default(), Default::default())
        .expect("ICU collation data is compiled in");
    move |a: &str, b: &str| collator.compare(a, b)
}

// =========================================================================
// Help (help.js)
// =========================================================================

/// JS `\s`: WhiteSpace and LineTerminator.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
            | '\u{feff}'
    )
}

fn trim_start_js(s: &str) -> &str {
    s.trim_start_matches(is_js_space)
}

/// `[\s]*[^\s]+` matches of `line`.
fn chunks(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut seen_word = false;
    for (i, c) in line.char_indices() {
        let space = is_js_space(c);
        match (start, seen_word, space) {
            (None, _, _) => {
                start = Some(i);
                seen_word = !space;
            }
            (Some(_), false, true) => {}
            (Some(_), false, false) => seen_word = true,
            (Some(_), true, false) => {}
            (Some(s), true, true) => {
                out.push(&line[s..i]);
                start = Some(i);
                seen_word = false;
            }
        }
    }
    if let (Some(s), true) = (start, seen_word) {
        out.push(&line[s..]);
    }
    out
}

fn box_wrap(text: &str, width: i64) -> String {
    if width < 40 {
        return text.to_owned();
    }
    let mut wrapped: Vec<String> = Vec::new();
    for raw in text.split("\r\n").flat_map(|l| l.split('\n')) {
        let cs = chunks(raw);
        let Some((first, rest)) = cs.split_first() else {
            wrapped.push(String::new());
            continue;
        };
        let mut sum: Vec<&str> = vec![first];
        let mut sum_width = utf16_len(first) as i64;
        for chunk in rest {
            let w = utf16_len(chunk) as i64;
            if sum_width + w <= width {
                sum.push(chunk);
                sum_width += w;
                continue;
            }
            wrapped.push(sum.concat());
            let next = trim_start_js(chunk);
            sum = vec![next];
            sum_width = utf16_len(next) as i64;
        }
        wrapped.push(sum.concat());
    }
    wrapped.join("\n")
}

fn preformatted(s: &str) -> bool {
    let b: Vec<char> = s.chars().collect();
    b.windows(2)
        .any(|w| w[0] == '\n' && is_js_space(w[1]) && w[1] != '\r' && w[1] != '\n')
}

fn pad_end(term: &str, width: usize) -> String {
    let len = utf16_len(term);
    format!("{term}{}", " ".repeat(width.saturating_sub(len)))
}

fn format_item(term: &str, term_width: usize, description: &str, help_width: i64) -> String {
    let indent = "  ";
    if description.is_empty() {
        return format!("{indent}{term}");
    }
    let padded = pad_end(term, term_width);
    let remaining = help_width - term_width as i64 - 2 - 2;
    let formatted = if remaining < 40 || preformatted(description) {
        description.to_owned()
    } else {
        box_wrap(description, remaining).replace('\n', &format!("\n{}", " ".repeat(term_width + 2)))
    };
    format!("{indent}{padded}  {}", formatted.replace('\n', &format!("\n{indent}")))
}

/// Width Commander wraps at: the terminal's columns for a TTY stream, otherwise 80.
fn help_width(to_stderr: bool) -> i64 {
    let is_tty = if to_stderr {
        std::io::stderr().is_terminal()
    } else {
        std::io::stdout().is_terminal()
    };
    if !is_tty {
        return 80;
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        let size = if to_stderr {
            rustix::termios::tcgetwinsize(std::io::stderr().as_fd())
        } else {
            rustix::termios::tcgetwinsize(std::io::stdout().as_fd())
        };
        if let Ok(ws) = size {
            if ws.ws_col > 0 {
                return i64::from(ws.ws_col);
            }
        }
    }
    80
}

/// `optionDescription`: a default is appended for an option that takes a value.
fn option_description(o: &Opt) -> String {
    match (&o.default_json, o.kind) {
        (Some(d), OptKind::Required) if o.desc.is_empty() => format!("(default: {d})"),
        (Some(d), OptKind::Required) => format!("{} (default: {d})", o.desc),
        _ => o.desc.clone(),
    }
}

/// The help page of the last command in `chain`.
pub fn help_text(chain: &[&Cmd], width: i64) -> String {
    let cmd = *chain.last().unwrap();
    let help_opt = Opt::new("-h, --help", "display help for command");
    let mut options: Vec<(String, String)> = cmd
        .opts
        .iter()
        .filter(|o| !o.hidden)
        .map(|o| (o.flags.clone(), option_description(o)))
        .collect();
    options.push((help_opt.flags.clone(), help_opt.desc.clone()));
    let mut commands: Vec<(String, String)> =
        cmd.subs.iter().map(|c| (c.term(), c.desc.clone())).collect();
    if cmd.has_help_command() {
        commands.push(("help [command]".to_owned(), "display help for command".to_owned()));
    }
    // `Arguments:` is listed only when some operand carries a description.
    let arguments: Vec<(String, String)> = if cmd.args.iter().any(|a| !a.desc.is_empty()) {
        cmd.args.iter().map(|a| (a.name.clone(), a.desc.clone())).collect()
    } else {
        Vec::new()
    };
    let mut usage_names: Vec<&str> = chain.iter().map(|c| c.name.as_str()).collect();
    let own = usage_names.pop().unwrap();
    let usage = format!(
        "{}{}{own} {}",
        usage_names.join(" "),
        if usage_names.is_empty() { "" } else { " " },
        cmd.usage()
    );
    page(&usage, &cmd.desc, &arguments, &options, &commands, width)
}

/// `formatHelp`'s layout: usage, the wrapped description, then the `Arguments:`, `Options:` and
/// `Commands:` lists with every term padded to the longest one of the page.
pub(crate) fn page(
    usage: &str,
    description: &str,
    arguments: &[(String, String)],
    options: &[(String, String)],
    commands: &[(String, String)],
    width: i64,
) -> String {
    let term_width =
        arguments.iter().chain(options).chain(commands).map(|(t, _)| utf16_len(t)).max().unwrap_or(0);
    let mut out: Vec<String> = vec![format!("Usage: {usage}"), String::new()];
    if !description.is_empty() {
        out.push(box_wrap(description, width));
        out.push(String::new());
    }
    if !arguments.is_empty() {
        out.push("Arguments:".to_owned());
        out.extend(arguments.iter().map(|(t, d)| format_item(t, term_width, d, width)));
        out.push(String::new());
    }
    // Commander leaves out an empty section (an alias command has `helpOption(false)`).
    if !options.is_empty() {
        out.push("Options:".to_owned());
        out.extend(options.iter().map(|(t, d)| format_item(t, term_width, d, width)));
        out.push(String::new());
    }
    if !commands.is_empty() {
        out.push("Commands:".to_owned());
        out.extend(commands.iter().map(|(t, d)| format_item(t, term_width, d, width)));
        out.push(String::new());
    }
    out.join("\n")
}

/// The width Commander wraps a help page at on stdout (`false`) or stderr (`true`).
pub(crate) fn stream_help_width(to_stderr: bool) -> i64 {
    help_width(to_stderr)
}

fn help_exit(chain: &[&Cmd], error: bool) -> Exit {
    let text = help_text(chain, help_width(error));
    if error {
        Exit { stdout: String::new(), stderr: text, code: 1 }
    } else {
        Exit { stdout: text, stderr: String::new(), code: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn tree() -> Cmd {
        Cmd::program("ppm", "Personal Project Manager — mobile-first web IDE", "9.9.9").sub(
            Cmd::new("ai", "Show or change the AI provider settings")
                .sub(
                    Cmd::new(
                        "get [key]",
                        "Show the AI settings, or one of them (e.g. default_provider, providers.claude.model); secrets are never shown",
                    )
                    .opt("--json", "Print JSON"),
                )
                .sub(Cmd::new(
                    "set <key> <value>",
                    "Change one AI setting (e.g. default_provider codex, providers.claude.effort high, ppm_tools.open_url false)",
                ))
                .sub(
                    Cmd::new("providers", "Which providers chat can use now, and why one cannot")
                        .opt("--json", "Print JSON"),
                )
                .sub(Cmd::new(
                    "probe <provider>",
                    "Check a provider again now, ahead of its next scheduled try",
                ))
                .sub(
                    Cmd::new("models <provider>", "List the models a provider offers")
                        .opt("--json", "Print JSON"),
                ),
        )
    }

    fn err_of(a: &[&str]) -> Exit {
        parse(&tree(), &argv(a)).expect_err("expected an exit")
    }

    #[test]
    fn group_help_wraps_and_aligns_like_commander() {
        // Captured from `ppm ai --help` on b22b8718 (commander 14.0.3, piped stdout).
        let golden = "Usage: ppm ai [options] [command]\n\nShow or change the AI provider settings\n\nOptions:\n  -h, --help                   display help for command\n\nCommands:\n  get [options] [key]          Show the AI settings, or one of them (e.g.\n                               default_provider, providers.claude.model);\n                               secrets are never shown\n  set <key> <value>            Change one AI setting (e.g. default_provider\n                               codex, providers.claude.effort high,\n                               ppm_tools.open_url false)\n  providers [options]          Which providers chat can use now, and why one\n                               cannot\n  probe <provider>             Check a provider again now, ahead of its next\n                               scheduled try\n  models [options] <provider>  List the models a provider offers\n  help [command]               display help for command\n";
        let e = err_of(&["ai", "--help"]);
        assert_eq!((e.code, e.stderr.as_str()), (0, ""));
        assert_eq!(e.stdout, golden);
    }

    #[test]
    fn leaf_help_wraps_the_description() {
        let golden = "Usage: ppm ai get [options] [key]\n\nShow the AI settings, or one of them (e.g. default_provider,\nproviders.claude.model); secrets are never shown\n\nOptions:\n  --json      Print JSON\n  -h, --help  display help for command\n";
        assert_eq!(err_of(&["ai", "get", "--help"]).stdout, golden);
        assert_eq!(err_of(&["ai", "help", "get"]).stdout, golden);
    }

    #[test]
    fn a_command_with_an_action_and_sub_commands_has_no_help_command_and_hides_hidden_options() {
        let root = Cmd::program("ppm", "x", "9.9.9").sub(
            Cmd::new("results", "View results")
                .runs()
                .opt("--watcher <id>", "Filter by watcher ID")
                .hidden_opt("--token <token>", "Refused")
                .sub(Cmd::new("delete <id>", "Soft-delete result")),
        );
        let help = parse(&root, &argv(&["results", "--help"])).expect_err("help exits");
        assert_eq!(
            help.stdout,
            "Usage: ppm results [options] [command]\n\nView results\n\nOptions:\n  --watcher <id>  Filter by watcher ID\n  -h, --help      display help for command\n\nCommands:\n  delete <id>     Soft-delete result\n"
        );
        assert_eq!(
            parse(&root, &argv(&["results", "help"])).expect_err("an operand").stderr,
            "error: too many arguments for 'results'. Expected 0 arguments but got 1.\n"
        );
        assert!(parse(&root, &argv(&["results", "--token", "x"])).is_ok());
        assert!(parse(&root, &argv(&["results"])).is_ok());
    }

    #[test]
    fn a_group_alone_prints_help_to_stderr_and_exits_1() {
        let e = err_of(&["ai"]);
        assert_eq!((e.code, e.stdout.as_str()), (1, ""));
        assert!(e.stderr.starts_with("Usage: ppm ai [options] [command]\n"));
    }

    #[test]
    fn errors_match_commander() {
        assert_eq!(err_of(&["ai", "bogus"]).stderr, "error: unknown command 'bogus'\n");
        assert_eq!(
            err_of(&["ai", "gett"]).stderr,
            "error: unknown command 'gett'\n(Did you mean get?)\n"
        );
        assert_eq!(
            err_of(&["ai", "set"]).stderr,
            "error: missing required argument 'key'\n"
        );
        assert_eq!(
            err_of(&["ai", "set", "a"]).stderr,
            "error: missing required argument 'value'\n"
        );
        assert_eq!(
            err_of(&["ai", "set", "a", "b", "c"]).stderr,
            "error: too many arguments for 'set'. Expected 2 arguments but got 3.\n"
        );
        assert_eq!(
            err_of(&["ai", "get", "--jsno"]).stderr,
            "error: unknown option '--jsno'\n(Did you mean --json?)\n"
        );
        assert_eq!(
            err_of(&["ai", "get", "-x"]).stderr,
            "error: unknown option '-x'\n"
        );
        assert_eq!(err_of(&["-V"]).stdout, "9.9.9\n");
        assert_eq!(err_of(&["ai", "get", "--version"]).stdout, "9.9.9\n");
    }

    #[test]
    fn options_are_read_wherever_they_stand() {
        let m = parse(&tree(), &argv(&["ai", "get", "--json", "default_provider"])).unwrap();
        assert!(m.flag("--json"));
        assert_eq!(m.arg(0), Some("default_provider"));
        let m = parse(&tree(), &argv(&["ai", "get", "k", "--json"])).unwrap();
        assert!(m.flag("--json") && m.arg(0) == Some("k"));
        let m = parse(&tree(), &argv(&["ai", "get", "--", "--json"])).unwrap();
        assert!(!m.flag("--json"));
        assert_eq!(m.arg(0), Some("--json"));
        assert_eq!(m.path, ["ai", "get"]);
    }

    fn value_tree() -> Cmd {
        Cmd::program("ppm", "x", "1").sub(
            Cmd::new("settings", "s").sub(
                Cmd::new("files", "f").sub(
                    Cmd::new("set", "Replace")
                        .opt("--exclude <globs...>", "Globs hidden")
                        .opt("--search-exclude <globs...>", "Globs left out")
                        .opt("--use-ignore-files <bool>", "Honour .gitignore")
                        .opt("-n, --name <name>", "n"),
                ),
            ),
        )
    }

    #[test]
    fn value_and_variadic_options() {
        let t = value_tree();
        let m = parse(
            &t,
            &argv(&["settings", "files", "set", "--exclude", "a", "b", "--use-ignore-files=true", "-nfoo"]),
        )
        .unwrap();
        assert_eq!(m.many("--exclude"), Some(&["a".to_owned(), "b".to_owned()][..]));
        assert_eq!(m.value("--use-ignore-files"), Some("true"));
        assert_eq!(m.value("--name"), Some("foo"));
        // A repeated variadic option concatenates.
        let m = parse(&t, &argv(&["settings", "files", "set", "--exclude", "a", "--exclude", "b"])).unwrap();
        assert_eq!(m.many("--exclude"), Some(&["a".to_owned(), "b".to_owned()][..]));
        // A required value takes the next token whatever it looks like.
        let m = parse(&t, &argv(&["settings", "files", "set", "--use-ignore-files", "--x"])).unwrap();
        assert_eq!(m.value("--use-ignore-files"), Some("--x"));
        // …and a missing one is named by its flags.
        let e = parse(&t, &argv(&["settings", "files", "set", "--use-ignore-files"])).unwrap_err();
        assert_eq!(e.stderr, "error: option '--use-ignore-files <bool>' argument missing\n");
        let e = parse(&t, &argv(&["settings", "files", "set", "--exclude"])).unwrap_err();
        assert_eq!(e.stderr, "error: option '--exclude <globs...>' argument missing\n");
    }

    #[test]
    fn a_required_option_is_checked_after_help_and_before_unknown_options() {
        let t = Cmd::program("ppm", "x", "1").sub(
            Cmd::new("bot", "b").sub(Cmd::new("set", "s").required_opt("--token-prompt", "Type it")),
        );
        let e = parse(&t, &argv(&["bot", "set"])).unwrap_err();
        assert_eq!(e.stderr, "error: required option '--token-prompt' not specified\n");
        assert!(parse(&t, &argv(&["bot", "set", "--help"])).unwrap_err().stdout.starts_with("Usage:"));
        let e = parse(&t, &argv(&["bot", "set", "--nope"])).unwrap_err();
        assert!(e.stderr.starts_with("error: required option"));
        assert!(parse(&t, &argv(&["bot", "set", "--token-prompt"])).unwrap().flag("--token-prompt"));
    }

    #[test]
    fn collecting_options_accumulate_and_show_their_default() {
        let t = Cmd::program("ppm", "x", "1").sub(
            Cmd::new("mcp", "m").sub(
                Cmd::new("add <name>", "Add")
                    .collect_opt("--arg <value>", "An argument (repeat for each)")
                    .opt_default("-n, --tail <lines>", "Lines to show", "\"50\""),
            ),
        );
        let m = parse(&t, &argv(&["mcp", "add", "x", "--arg", "-y", "--arg=z", "--arg", "w"])).unwrap();
        assert_eq!(m.many("--arg"), Some(&["-y".to_owned(), "z".to_owned(), "w".to_owned()][..]));
        let help = parse(&t, &argv(&["mcp", "add", "-h"])).unwrap_err().stdout;
        assert!(help.contains("--arg <value>       An argument (repeat for each) (default: [])"), "{help}");
        assert!(help.contains("(default: \"50\")"));
    }

    #[test]
    fn help_width_edge_cases() {
        // A description with a manual indent is left alone, a short column never wraps.
        assert_eq!(box_wrap("a b", 39), "a b");
        assert_eq!(box_wrap("aaaa bbbb", 40), "aaaa bbbb");
        assert!(preformatted("x\n  y") && !preformatted("x\ny"));
        assert_eq!(chunks("  a  b"), vec!["  a", "  b"]);
    }
}
