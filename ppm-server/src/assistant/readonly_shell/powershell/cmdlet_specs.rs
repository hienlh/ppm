//! The cmdlets a PowerShell script may run without asking, each with every parameter it may be
//! given and what kind of value that parameter takes. Port of `powershell-cmdlet-specs.ts`.
//!
//! A parameter not listed asks — PowerShell itself accepts any unique prefix of a parameter name,
//! but here only full names and the listed aliases count, so a prefix can never bind to a
//! parameter PPM did not judge.

use std::sync::LazyLock;

/// What kind of value a parameter takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParamKind {
    /// No value (`-Recurse`, or `-Recurse:$true`/`$false`).
    Switch,
    /// A file system path, judged by `judge_read_path`; refuses wildcards.
    Path,
    /// `-LiteralPath`: a file system path that never expands wildcards.
    LiteralPath,
    /// A literal string or number, or a list of them.
    Text,
    /// A literal name pattern (`*.json`) naming no folder: `-Filter` goes to the Windows file
    /// search as written, and `Test-Path <dir> -Filter ..\x` answers for a file outside `<dir>`.
    Pattern,
    /// Any expression the expression judge accepts.
    Expr,
    /// Property names, calculated properties or script blocks (`Select-Object Name, @{…}`).
    Props,
    /// One literal member name (`-ExpandProperty`).
    Member,
    /// A script block the cmdlet runs over its input.
    Block,
    /// `-ErrorAction` / `-WarningAction`.
    Action,
    /// `-ErrorVariable`: a plain local name.
    ErrorVariable,
}

use ParamKind::*;

pub(crate) type PositionalFor = fn(usize, bool) -> Option<&'static str>;

pub(crate) struct CmdletSpec {
    pub name: &'static str,
    pub params: Vec<(String, ParamKind)>,
    pub aliases: &'static [(&'static str, &'static str)],
    /// Parameter each positional argument binds to, in order.
    pub positional: &'static [&'static str],
    /// Positional binding that depends on the argument (`Where-Object { … }` vs `Where-Object Name`).
    pub positional_for: Option<PositionalFor>,
    /// Parameters that may be bound more than once (ForEach-Object's extra script blocks).
    pub repeatable: &'static [&'static str],
    /// Must start its pipeline: given pipeline input it would read a path or object it was handed
    /// (`'C:\secret' | Get-Content`), which no rule here would see.
    pub source: bool,
    /// Given no path, reads the current location.
    pub uses_cwd: bool,
    /// Given no path, does nothing useful and waits for a mandatory parameter: ask.
    pub needs_path: bool,
    pub recursive_when: &'static [&'static str],
}

impl CmdletSpec {
    pub(crate) fn param(&self, name: &str) -> Option<ParamKind> {
        self.params.iter().find(|(p, _)| p == name).map(|(_, k)| *k)
    }
    pub(crate) fn alias(&self, written: &str) -> Option<&'static str> {
        self.aliases.iter().find(|(a, _)| *a == written).map(|(_, p)| *p)
    }
}

/// Parameters every cmdlet accepts. `-OutVariable` and `-Debug` are not here: one writes a variable
/// PPM cannot see, the other prompts.
pub(crate) fn common_param(name: &str) -> Option<ParamKind> {
    match name {
        "erroraction" | "warningaction" => Some(Action),
        "errorvariable" => Some(ErrorVariable),
        "whatif" | "verbose" => Some(Switch),
        _ => None,
    }
}

pub(crate) fn common_alias(written: &str) -> Option<&'static str> {
    match written {
        "ea" => Some("erroraction"),
        "wa" => Some("warningaction"),
        "ev" => Some("errorvariable"),
        "wi" => Some("whatif"),
        "vb" => Some("verbose"),
        _ => None,
    }
}

/// CIM/WMI classes a script may list: none of them carries a command line or a secret.
pub(crate) const CIM_CLASSES: &[&str] = &[
    "win32_operatingsystem", "win32_pagefileusage", "win32_logicaldisk", "win32_processor", "win32_computersystem",
    "win32_physicalmemory",
];
/// Event logs a script may read with `Get-WinEvent -FilterHashtable`.
pub(crate) const EVENT_LOGS: &[&str] = &["system", "application"];

const COMPARISONS: &[&str] = &[
    "eq", "ne", "gt", "ge", "lt", "le", "like", "notlike", "match", "notmatch", "contains", "notcontains", "in", "notin", "is", "isnot",
];

const FILE_ALIASES: &[(&str, &str)] = &[("lp", "literalpath"), ("pspath", "literalpath")];

fn params(list: &[(&str, ParamKind)]) -> Vec<(String, ParamKind)> {
    list.iter().map(|(p, k)| ((*p).to_owned(), *k)).collect()
}

fn base(name: &'static str, list: &[(&str, ParamKind)]) -> CmdletSpec {
    CmdletSpec {
        name,
        params: params(list),
        aliases: &[],
        positional: &[],
        positional_for: None,
        repeatable: &[],
        source: false,
        uses_cwd: false,
        needs_path: false,
        recursive_when: &[],
    }
}

fn where_object_positional(index: usize, is_block: bool) -> Option<&'static str> {
    match index {
        0 => Some(if is_block { "filterscript" } else { "property" }),
        1 => Some("value"),
        _ => None,
    }
}

fn for_each_object_positional(index: usize, _is_block: bool) -> Option<&'static str> {
    Some(if index == 0 { "process" } else { "remainingscripts" })
}

/// `Get-Command` is not here: looking a name up can auto-load a module from the user's module
/// path, and importing a module runs its code.
static SPECS: LazyLock<Vec<CmdletSpec>> = LazyLock::new(|| {
    const FILTER_TEXT: [(&str, ParamKind); 3] = [("filter", Pattern), ("include", Pattern), ("exclude", Pattern)];
    const PROPS_ONLY: [(&str, ParamKind); 2] = [("property", Props), ("inputobject", Expr)];
    let with = |a: &[(&'static str, ParamKind)], b: &[(&'static str, ParamKind)]| -> Vec<(&'static str, ParamKind)> {
        a.iter().chain(b.iter()).copied().collect()
    };
    let mut specs = Vec::new();

    specs.push(CmdletSpec {
        aliases: &[("processname", "name"), ("pid", "id"), ("fv", "fileversioninfo")],
        positional: &["name"],
        ..base("Get-Process", &[("name", Expr), ("id", Expr), ("fileversioninfo", Switch)])
    });
    specs.push(CmdletSpec {
        positional: &["counter"],
        source: true,
        ..base("Get-Counter", &[("counter", Text), ("sampleinterval", Expr), ("maxsamples", Expr), ("listset", Expr)])
    });
    specs.push(CmdletSpec {
        aliases: &[("class", "classname")],
        positional: &["classname"],
        source: true,
        ..base(
            "Get-CimInstance",
            &[("classname", Text), ("filter", Text), ("property", Props), ("operationtimeoutsec", Expr), ("shallow", Switch)],
        )
    });
    specs.push(CmdletSpec {
        positional: &["class", "property"],
        source: true,
        ..base("Get-WmiObject", &[("class", Text), ("filter", Text), ("property", Props)])
    });
    specs.push(CmdletSpec {
        aliases: &[
            ("lp", "literalpath"), ("pspath", "literalpath"), ("s", "recurse"), ("ad", "directory"), ("af", "file"),
            ("ah", "hidden"), ("ar", "readonly"), ("as", "system"),
        ],
        positional: &["path", "filter"],
        source: true,
        uses_cwd: true,
        recursive_when: &["recurse", "depth"],
        ..base(
            "Get-ChildItem",
            &with(
                &[("path", Path), ("literalpath", LiteralPath)],
                &[
                    FILTER_TEXT[0], FILTER_TEXT[1], FILTER_TEXT[2], ("recurse", Switch), ("depth", Expr), ("file", Switch),
                    ("directory", Switch), ("hidden", Switch), ("readonly", Switch), ("system", Switch), ("force", Switch),
                    ("name", Switch), ("attributes", Text),
                ],
            ),
        )
    });
    specs.push(CmdletSpec {
        aliases: FILE_ALIASES,
        positional: &["path"],
        source: true,
        uses_cwd: true,
        ..base("Get-Item", &with(&[("path", Path), ("literalpath", LiteralPath)], &[FILTER_TEXT[0], FILTER_TEXT[1], FILTER_TEXT[2], ("force", Switch)]))
    });
    specs.push(CmdletSpec {
        aliases: &[("lp", "literalpath"), ("pspath", "literalpath"), ("head", "totalcount"), ("first", "totalcount"), ("last", "tail")],
        positional: &["path"],
        source: true,
        needs_path: true,
        ..base(
            "Get-Content",
            &with(
                &[("path", Path), ("literalpath", LiteralPath)],
                &[
                    FILTER_TEXT[0], FILTER_TEXT[1], FILTER_TEXT[2], ("totalcount", Expr), ("tail", Expr), ("raw", Switch),
                    ("encoding", Text), ("readcount", Expr), ("delimiter", Text), ("force", Switch),
                ],
            ),
        )
    });
    specs.push(CmdletSpec {
        aliases: FILE_ALIASES,
        positional: &["pattern", "path"],
        ..base(
            "Select-String",
            &[
                ("pattern", Expr), ("path", Path), ("literalpath", LiteralPath), ("include", Pattern), ("exclude", Pattern),
                ("simplematch", Switch), ("casesensitive", Switch), ("notmatch", Switch), ("allmatches", Switch), ("list", Switch),
                ("quiet", Switch), ("context", Expr), ("encoding", Text), ("raw", Switch), ("noemphasis", Switch), ("culture", Text),
                ("inputobject", Expr),
            ],
        )
    });
    specs.push(CmdletSpec {
        aliases: &[("lp", "literalpath"), ("pspath", "literalpath"), ("type", "pathtype")],
        positional: &["path"],
        source: true,
        needs_path: true,
        ..base(
            "Test-Path",
            &with(
                &[("path", Path), ("literalpath", LiteralPath)],
                &[FILTER_TEXT[0], FILTER_TEXT[1], FILTER_TEXT[2], ("pathtype", Text), ("isvalid", Switch), ("newerthan", Expr), ("olderthan", Expr)],
            ),
        )
    });
    specs.push(CmdletSpec {
        aliases: FILE_ALIASES,
        positional: &["path"],
        source: true,
        needs_path: true,
        ..base("Get-FileHash", &[("path", Path), ("literalpath", LiteralPath), ("algorithm", Text)])
    });
    specs.push(CmdletSpec {
        aliases: &[("lastwritetime", "date")],
        positional: &["date"],
        ..base(
            "Get-Date",
            &[
                ("date", Expr), ("format", Expr), ("uformat", Expr), ("year", Expr), ("month", Expr), ("day", Expr), ("hour", Expr),
                ("minute", Expr), ("second", Expr), ("millisecond", Expr), ("displayhint", Text), ("asutc", Switch),
            ],
        )
    });
    specs.push(CmdletSpec { positional: &["name"], source: true, ..base("Get-PSDrive", &[("name", Text), ("psprovider", Text)]) });
    specs.push(CmdletSpec { positional: &["driveletter"], source: true, ..base("Get-Volume", &[("driveletter", Expr)]) });
    specs.push(CmdletSpec {
        aliases: &[("servicename", "name"), ("ds", "dependentservices"), ("rs", "requiredservices")],
        positional: &["name"],
        source: true,
        ..base(
            "Get-Service",
            &[
                ("name", Expr), ("displayname", Expr), ("include", Pattern), ("exclude", Pattern), ("dependentservices", Switch),
                ("requiredservices", Switch),
            ],
        )
    });
    specs.push(CmdletSpec {
        positional: &["localaddress", "localport"],
        source: true,
        ..base(
            "Get-NetTCPConnection",
            &[
                ("localaddress", Expr), ("localport", Expr), ("remoteaddress", Expr), ("remoteport", Expr), ("state", Expr),
                ("owningprocess", Expr), ("appliedsetting", Expr), ("offloadstate", Expr),
            ],
        )
    });
    specs.push(CmdletSpec { source: true, ..base("Get-WinEvent", &[("filterhashtable", Expr), ("maxevents", Expr), ("oldest", Switch)]) });
    specs.push(CmdletSpec { source: true, ..base("Get-Location", &[]) });
    let mut where_params = params(&[("filterscript", Block), ("property", Member), ("value", Expr), ("inputobject", Expr), ("not", Switch)]);
    for op in COMPARISONS {
        where_params.push(((*op).to_owned(), Switch));
        where_params.push((format!("c{op}"), Switch));
    }
    specs.push(CmdletSpec { params: where_params, positional_for: Some(where_object_positional), ..base("Where-Object", &[]) });
    specs.push(CmdletSpec {
        positional_for: Some(for_each_object_positional),
        repeatable: &["remainingscripts"],
        ..base(
            "ForEach-Object",
            &[("process", Block), ("begin", Block), ("end", Block), ("remainingscripts", Block), ("inputobject", Expr)],
        )
    });
    specs.push(CmdletSpec {
        positional: &["property"],
        ..base(
            "Select-Object",
            &[
                ("property", Props), ("excludeproperty", Props), ("expandproperty", Member), ("first", Expr), ("last", Expr),
                ("skip", Expr), ("skiplast", Expr), ("unique", Switch), ("index", Expr), ("inputobject", Expr),
            ],
        )
    });
    specs.push(CmdletSpec {
        positional: &["property"],
        ..base(
            "Sort-Object",
            &with(
                &PROPS_ONLY,
                &[("descending", Switch), ("unique", Switch), ("casesensitive", Switch), ("top", Expr), ("bottom", Expr), ("stable", Switch), ("culture", Text)],
            ),
        )
    });
    specs.push(CmdletSpec {
        positional: &["property"],
        ..base(
            "Group-Object",
            &with(&PROPS_ONLY, &[("noelement", Switch), ("ashashtable", Switch), ("asstring", Switch), ("casesensitive", Switch), ("culture", Text)]),
        )
    });
    specs.push(CmdletSpec {
        positional: &["property"],
        ..base(
            "Measure-Object",
            &with(
                &PROPS_ONLY,
                &[
                    ("sum", Switch), ("average", Switch), ("maximum", Switch), ("minimum", Switch), ("line", Switch), ("word", Switch),
                    ("character", Switch), ("ignorewhitespace", Switch), ("standarddeviation", Switch), ("allstats", Switch),
                ],
            ),
        )
    });
    specs.push(CmdletSpec {
        positional: &["property"],
        ..base(
            "Format-Table",
            &with(&PROPS_ONLY, &[("autosize", Switch), ("wrap", Switch), ("hidetableheaders", Switch), ("repeatheader", Switch), ("groupby", Props)]),
        )
    });
    specs.push(CmdletSpec { positional: &["property"], ..base("Format-List", &with(&PROPS_ONLY, &[("groupby", Props)])) });
    specs.push(base("Out-String", &[("width", Expr), ("stream", Switch), ("inputobject", Expr)]));
    specs.push(CmdletSpec {
        positional: &["inputobject"],
        ..base("ConvertFrom-Json", &[("inputobject", Expr), ("ashashtable", Switch), ("depth", Expr), ("noenumerate", Switch)])
    });
    specs.push(base("ConvertTo-Json", &[("depth", Expr), ("compress", Switch), ("asarray", Switch), ("enumsasstrings", Switch)]));
    specs
});

/// Built-in aliases, on every platform unless listed under Windows only (pwsh on Linux runs `ls`
/// and `cat` as programs).
const ALIASES: &[(&str, &str)] = &[
    ("gci", "Get-ChildItem"), ("dir", "Get-ChildItem"), ("gi", "Get-Item"), ("gc", "Get-Content"), ("sls", "Select-String"),
    ("gps", "Get-Process"), ("gcim", "Get-CimInstance"), ("gwmi", "Get-WmiObject"), ("gsv", "Get-Service"), ("gl", "Get-Location"),
    ("pwd", "Get-Location"), ("gdr", "Get-PSDrive"), ("where", "Where-Object"), ("?", "Where-Object"), ("foreach", "ForEach-Object"),
    ("%", "ForEach-Object"), ("select", "Select-Object"), ("group", "Group-Object"), ("measure", "Measure-Object"),
    ("ft", "Format-Table"), ("fl", "Format-List"),
];
const WINDOWS_ALIASES: &[(&str, &str)] =
    &[("ls", "Get-ChildItem"), ("cat", "Get-Content"), ("type", "Get-Content"), ("ps", "Get-Process"), ("sort", "Sort-Object")];

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(a, _)| *a == key).map(|(_, t)| *t)
}

/// The cmdlet `name` runs, through the fixed alias table; `None` for anything else.
pub(crate) fn resolve_cmdlet(name: &str, platform: &str) -> Option<&'static CmdletSpec> {
    let lower = name.to_lowercase();
    let target = lookup(ALIASES, &lower)
        .or_else(|| if platform == "win32" { lookup(WINDOWS_ALIASES, &lower) } else { None })
        .map(str::to_lowercase)
        .unwrap_or(lower);
    SPECS.iter().find(|spec| spec.name.to_lowercase() == target)
}

/// Whether `name` is one of PowerShell's built-in aliases on any platform (never a program then).
pub(crate) fn is_builtin_alias(name: &str) -> bool {
    let lower = name.to_lowercase();
    lookup(ALIASES, &lower).is_some() || lookup(WINDOWS_ALIASES, &lower).is_some()
}
