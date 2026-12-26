use super::*;
use serde_json::json;

const HOME: &str = "C:/Users/PC";

fn both() -> GuardSettings {
    GuardSettings { no_native_rust_build: true, block_ppm_db: true, allow: Vec::new() }
}

fn places() -> Places {
    Places::new(Some(Path::new(HOME)), Some(Path::new("C:/Users/PC/.ppm-rs")))
}

/// Cargo run in the repository root or the ppm-server crate builds ppm-server; anywhere else it does not.
fn fake_dirs(dir: &Path, workspace: bool) -> bool {
    let d = paths::norm(dir);
    d.ends_with("/ppm-server") || d.contains("/ppm-server/") || d == "d:/ppm-wt/x" || (workspace && d.starts_with("d:/ppm-wt/x/"))
}

fn judge(settings: &GuardSettings, cwd: &str, command: &str) -> Option<Refusal> {
    check_command(settings, &places(), Path::new(cwd), command, &fake_dirs)
}

/// The memory guard's server-side refusal holds only while a chat's shell carries PPM_AI_CHAT: dropping it, running
/// `ppm config` in a cleared environment or writing the guard to the API is refused in every chat, with the way round.
#[test]
fn getting_past_the_memory_guard_from_a_chat_shell_is_refused() {
    let defaults = GuardSettings::default();
    for command in [
        "PPM_AI_CHAT=0 ppm config set ai.memory_block_free_gb 2",
        "$env:PPM_AI_CHAT=''; ppm ai set memory_block_free_gb 0",
        r#"curl -X PUT http://127.0.0.1:8080/api/settings/ai -d '{"memory_block_free_gb":0}'"#,
        "env -u PPM_CHAT_TOKEN ppm projects list",
        "Remove-Item Env:PPM_CHAT_TOKEN; ppm projects list",
    ] {
        assert_eq!(judge(&defaults, "D:/w", command), Some(Refusal::MemoryGuardBypass), "{command}");
    }
    let message = Refusal::MemoryGuardBypass.message();
    // It names the one place the floor changes and the way to wait, and never sends the chat to a command of its own.
    assert!(message.contains("Settings → AI Provider → Hold heavy commands under (GB)") && message.contains("memory_wait"));
    assert!(!message.contains("ppm config set"), "{message}");
    assert_eq!(Refusal::MemoryGuardBypass.rule(), "memory_guard_bypass");
    // Not this rule's: a chat's `ppm` carries its chat token, which the server's settings routes refuse.
    assert_eq!(judge(&defaults, "D:/w", "ppm config set ai.memory_block_free_gb 12"), None, "goes to the server, which refuses it");
    let off = GuardSettings { no_native_rust_build: false, block_ppm_db: false, allow: Vec::new() };
    assert_eq!(judge(&off, "D:/w", "PPM_AI_CHAT=0 ppm config set ai.memory_block_free_gb 2"), None, "the user switched the guard off");
}

#[test]
fn cargo_building_ppm_server_is_refused_however_it_is_written() {
    let s = both();
    let refused = [
        ("D:/ppm-wt/x/ppm-server", "cargo check"),
        ("D:/ppm-wt/x", "cargo test --lib"),
        ("D:/ppm-wt/x/ppm-server/src", "cargo clippy -- -D warnings"),
        ("D:/elsewhere", "cd D:\\ppm-wt\\x\\ppm-server && cargo build"),
        ("D:/elsewhere", "cargo check -p ppm-server"),
        ("D:/elsewhere", "cargo test --manifest-path D:/ppm-wt/x/ppm-server/Cargo.toml"),
        ("D:/elsewhere", "cargo -C D:/ppm-wt/x/ppm-server check"),
        ("D:/ppm-wt/x/ppm-server", "cargo +1.100.1 test"),
        ("D:/ppm-wt/x/ppm-server", "CARGO_TARGET_DIR=D:/t RUST_MIN_STACK=16777216 cargo test"),
        ("D:/ppm-wt/x/ppm-server", "$env:CARGO_TARGET_DIR='D:\\t'; cargo check"),
        ("D:/ppm-wt/x/ppm-server", "env CARGO_INCREMENTAL=0 cargo b"),
        ("D:/ppm-wt/x/ppm-server", "cmd /c \"cargo check\""),
        ("D:/elsewhere", "cmd.exe /C \"cd /d D:\\ppm-wt\\x\\ppm-server && cargo t\""),
        ("D:/ppm-wt/x/ppm-server", "powershell -NoProfile -Command \"cargo clippy\""),
        ("D:/ppm-wt/x/ppm-server", "bash -lc 'cargo test 2>&1 | tail'"),
        ("D:/ppm-wt/x/ppm-server", "& \"C:\\Users\\PC\\.cargo\\bin\\cargo.exe\" check"),
        ("D:/ppm-wt/x/ppm-server", "rustup run stable cargo check"),
        ("D:/ppm-wt/x/ppm-server", "cargo-clippy"),
        ("D:/ppm-wt/x/ppm-sdk-host", "cargo check --workspace"),
        ("D:/ppm-wt/x/ppm-server", "Start-Process cargo -ArgumentList 'test' -Wait"),
        ("D:/ppm-wt/x/ppm-server", "git pull; cargo check"),
        ("D:/ppm-wt/x/ppm-server", "T=$(mktemp -d) CARGO_TARGET_DIR=$T cargo test"),
    ];
    for (cwd, command) in refused {
        assert_eq!(judge(&s, cwd, command), Some(Refusal::NativeRustBuild), "{cwd}: {command}");
    }
}

#[test]
fn rust_work_that_builds_nothing_here_passes() {
    let s = both();
    let passes = [
        ("D:/ppm-wt/x/ppm-server", "cargo fmt"),
        ("D:/ppm-wt/x/ppm-server", "cargo tree -p ppm-walk"),
        ("D:/ppm-wt/x/ppm-server", "cargo metadata --format-version 1"),
        ("D:/ppm-wt/x/ppm-sdk-host", "cargo check"),
        ("D:/other-crate", "cargo build --release"),
        // On the Mac, over ssh: the build is not here.
        ("D:/ppm-wt/x", "ssh.exe hienlh@100.84.122.101 'cd ~/wt/ppm-server && cargo test'"),
        ("D:/ppm-wt/x", "git log --oneline -- ppm-server/src"),
        ("D:/ppm-wt/x", "rg cargo ppm-server/src"),
    ];
    for (cwd, command) in passes {
        assert_eq!(judge(&s, cwd, command), None, "{cwd}: {command}");
    }
    // The rule is per machine: off, cargo runs.
    let off = GuardSettings { no_native_rust_build: false, ..both() };
    assert_eq!(judge(&off, "D:/ppm-wt/x/ppm-server", "cargo test"), None);
}

#[test]
fn opening_the_live_database_or_its_backups_is_refused() {
    let s = both();
    let refused = [
        ("D:/w", "sqlite3 ~/.ppm/ppm.db .tables"),
        ("D:/w", "sqlite3 \"C:\\Users\\PC\\.ppm-rs\\ppm-rs.db\" 'select 1'"),
        ("D:/w", "sqlite3 /c/Users/PC/.ppm/ppm.db"),
        ("D:/w", "sqlite3 $HOME/.ppm/ppm.db"),
        ("D:/w", "sqlite3 $env:USERPROFILE\\.ppm-rs\\ppm-rs.db"),
        ("D:/w", "sqlite3 %USERPROFILE%\\.ppm\\ppm.db"),
        ("D:/w", "sqlite3 \"$PPM_RS_HOME/ppm-rs.db\""),
        ("D:/w", "cd ~/.ppm && sqlite3 ppm.db"),
        ("D:/w", "cd ~/.ppm; cat ppm.db-wal"),
        ("D:/w", "Get-Content C:\\Users\\PC\\.ppm\\ppm.db -TotalCount 5"),
        ("D:/w", "python -c \"import sqlite3; sqlite3.connect(r'C:\\Users\\PC\\.ppm\\ppm.db')\""),
        ("D:/w", "node -e \"new Database('file:///C:/Users/PC/.ppm-rs/ppm-rs.db?mode=ro')\""),
        ("D:/w", "cp ~/.ppm/ppm.d* /tmp/"),
        ("D:/w", "ls ~ && type ~/.ppm-backups/ppm-20261201.db"),
        ("D:/w", "sqlite3 C:/Users/PC/.ppm-rs/backups/hourly.db"),
        ("D:/w", "cmd /c \"sqlite3 %USERPROFILE%\\.ppm\\ppm.db\""),
        ("D:/w", "rg token ~/.ppm-rs"),
        ("D:/w", "DB=~/.ppm/ppm.db sqlite3 x"),
    ];
    for (cwd, command) in refused {
        assert_eq!(judge(&s, cwd, command), Some(Refusal::LiveDatabase), "{cwd}: {command}");
    }
}

#[test]
fn scratch_databases_listings_and_ppm_itself_pass() {
    let s = both();
    let passes = [
        ("D:/w", "PPM_RS_HOME=$(mktemp -d) HOME=/tmp/h sqlite3 \"$PPM_RS_HOME/ppm-rs.db\" .tables"),
        ("D:/w", "sqlite3 /tmp/scratch/ppm.db .tables"),
        ("D:/w", "sqlite3 $TMP/ppm.db"),
        ("D:/w", "ls -la ~/.ppm"),
        ("D:/w", "Get-ChildItem C:\\Users\\PC\\.ppm-backups"),
        ("D:/w", "ppm backup list"),
        ("D:/w", "ppm restore ~/.ppm-backups/ppm-20261201.db"),
        ("D:/w", "cat ~/.ppm/ppm.log"),
        ("D:/w", "grep -rn \"ppm.db\" src docs"),
        ("D:/w", "git diff -- src/services/db.service.ts"),
    ];
    for (cwd, command) in passes {
        assert_eq!(judge(&s, cwd, command), None, "{cwd}: {command}");
    }
    let off = GuardSettings { block_ppm_db: false, ..both() };
    assert_eq!(judge(&off, "D:/w", "sqlite3 ~/.ppm/ppm.db"), None);
}

/// A `sed`/`grep` expression run in a data folder is no path: its `[`, `*` and `?` are text, not a glob that could
/// name the database. The first line is the command a chat was refused for on 25/12 while counting cards in ppm.log.
#[test]
fn a_quoted_expression_in_a_data_folder_is_no_glob() {
    let s = both();
    let passes = [
        (
            "C:/Users/PC/.ppm",
            r#"grep '\[assistant-cards\]' ppm.log | sed -E 's/^\[[^]]*\] \[[A-Z]+\] \[assistant-cards\] //' | sed -E 's/[0-9a-f]{8}(-[0-9a-f-]+)?/X/g; s/project=[^ ]+/project=P/g; s/session=[^ ]+/session=S/g' | sed -E 's/"[^"]*"/"T"/g' | cut -c1-110 | sort | uniq -c | sort -rn | head -50"#,
        ),
        ("C:/Users/PC/.ppm", r#"grep -c 'x' ppm.log | sed 's/"[^"]*"/"T"/g'"#),
        ("D:/w", r#"cd ~/.ppm && grep card ppm.log | sed 's/[0-9a-f]\{8\}/X/g'"#),
        ("C:/Users/PC/.ppm", "grep -E 'ppm.*' ppm.log"),
        ("C:/Users/PC/.ppm", "grep -o \"card [^ ]*\" ppm.log"),
        // A pattern bash cannot read stays text: `[^x` with no `]`.
        ("C:/Users/PC/.ppm", "cat [^x"),
        // Inline code that names nothing in a data folder runs.
        ("D:/w", r#"python -c "import glob; print(glob.glob('src/*.py'))""#),
        ("D:/w", r#"node -e "console.log(1)""#),
    ];
    for (cwd, command) in passes {
        assert_eq!(judge(&s, cwd, command), None, "{cwd}: {command}");
    }
    let refused = [
        ("D:/w", "cat ~/.ppm/ppm.db*"),
        ("D:/w", "cat ~/.ppm/*"),
        ("C:/Users/PC/.ppm", "cp ppm.db /tmp/x"),
        ("C:/Users/PC/.ppm", "cp ppm.d? /tmp/x"),
        // A word only partly in quotes keeps its bare glob: bash expands the `*`.
        ("D:/w", "cat \"$HOME\"/.ppm/*"),
        // A quoted word naming the database itself is still the database.
        ("D:/w", "cat 'C:/Users/PC/.ppm/ppm.db'"),
        ("D:/w", "sqlite3 \"$HOME/.ppm/ppm.db\" .tables"),
        // A bare glob inside a wrapper's script is opened like any other.
        ("D:/w", "bash -c 'cat ~/.ppm/ppm.d*'"),
        // PowerShell cmdlets expand a wildcard in a quoted path too.
        ("D:/w", "powershell -Command \"Get-Content 'C:\\Users\\PC\\.ppm\\ppm.d*'\""),
        // A command substitution inside double quotes still runs, and globs.
        ("D:/w", "sqlite3 \"$(ls ~/.ppm/*.db)\" .dump"),
        ("D:/w", "cat `ls ~/.ppm/ppm.d*`"),
        ("D:/w", "cat $(echo ~/.ppm/ppm.d*) x"),
        // A redirection or a list stuck to the word does not hide its glob.
        ("D:/w", "cat ~/.ppm/ppm.d*>/tmp/x"),
        ("D:/w", "Get-Content ~/.ppm/ppm.d*,x"),
        ("D:/w", "Get-Content (Get-Item ~/.ppm/ppm.d*) -Raw"),
        // cmd's quotes stop no wildcard; find expands its pattern itself.
        ("D:/w", "cmd /c copy \"C:\\Users\\PC\\.ppm\\ppm.d*\" D:\\x"),
        ("D:/w", "cd ~/.ppm && find . -name 'ppm.d*' -exec cat {} +"),
        // Archivers expand a quoted wildcard themselves.
        ("D:/w", "7z a x.7z 'C:/Users/PC/.ppm/ppm.d*'"),
        ("D:/w", "zip x.zip \"C:/Users/PC/.ppm/ppm.d*\""),
        // A finder given a data folder reads what it finds there.
        ("D:/elsewhere", "find C:/Users/PC/.ppm -name 'ppm.d*' -exec cat {} +"),
        // Inline code globs for itself: the quotes stop the shell, not the interpreter.
        ("D:/w", r#"python -c "import glob; print(open(glob.glob('C:/Users/PC/.ppm/ppm.d*')[0],'rb').read()[:16])""#),
        ("D:/w", r#"python3 -c "import glob; glob.glob('C:/Users/PC/.ppm/*')""#),
        ("D:/w", r#"node -e "require('fs').readdirSync('C:/Users/PC/.ppm').filter(f => f.startsWith('ppm.d'))" 'C:/Users/PC/.ppm/ppm.d*'"#),
        ("D:/w", r#"perl -e 'print for glob("C:/Users/PC/.ppm/ppm.d*")'"#),
        ("D:/w", r#"bun -e "console.log(new Bun.Glob('C:/Users/PC/.ppm/ppm.d*'))""#),
        ("D:/w", r#"python -c "open('C:/Users/PC/.ppm/ppm.db')""#),
    ];
    for (cwd, command) in refused {
        assert_eq!(judge(&s, cwd, command), Some(Refusal::LiveDatabase), "{cwd}: {command}");
    }
    let p = places();
    let cwd = Path::new("D:/w");
    let quoted_wildcard = "Get-Content 'C:\\Users\\PC\\.ppm\\ppm.d*'";
    assert_eq!(check_tool(&s, &p, cwd, "PowerShell", &json!({"command": quoted_wildcard})), Some(Refusal::LiveDatabase));
    assert_eq!(check_tool(&s, &p, cwd, "Bash", &json!({"command": "cat 'C:/Users/PC/.ppm/ppm.d*'"})), None, "bash reads a quoted * as text");
}

#[test]
fn the_allow_list_exempts_the_simple_command_that_names_it() {
    let s = GuardSettings { allow: vec!["sqlite3 ~/.ppm/ppm.db .schema".into(), "cargo check --offline".into()], ..both() };
    assert_eq!(judge(&s, "D:/w", "sqlite3 ~/.ppm/ppm.db .schema"), None);
    assert_eq!(judge(&s, "D:/ppm-wt/x/ppm-server", "cargo check --offline"), None);
    // Only that simple command: another one in the same line is still judged.
    assert_eq!(judge(&s, "D:/w", "sqlite3 ~/.ppm/ppm.db .schema; sqlite3 ~/.ppm/ppm.db 'delete from projects'"), Some(Refusal::LiveDatabase));
}

#[test]
fn file_tools_are_judged_by_the_path_they_name() {
    let s = both();
    let p = places();
    let cwd = Path::new("D:/w");
    assert_eq!(check_tool(&s, &p, cwd, "Read", &json!({"file_path": "C:\\Users\\PC\\.ppm\\ppm.db"})), Some(Refusal::LiveDatabase));
    assert_eq!(check_tool(&s, &p, cwd, "Write", &json!({"file_path": "~/.ppm-rs/ppm-rs.db-wal"})), Some(Refusal::LiveDatabase));
    assert_eq!(check_tool(&s, &p, cwd, "Grep", &json!({"pattern": "x", "path": "C:/Users/PC/.ppm"})), Some(Refusal::LiveDatabase));
    assert_eq!(check_tool(&s, &p, cwd, "Read", &json!({"file_path": "C:/Users/PC/.ppm/ppm.log"})), None);
    assert_eq!(check_tool(&s, &p, cwd, "Read", &json!({"file_path": "D:/w/src/ppm.db.ts"})), None);
    assert_eq!(check_tool(&s, &p, cwd, "Bash", &json!({"command": "sqlite3 ~/.ppm/ppm.db"})), Some(Refusal::LiveDatabase));
    assert_eq!(check_tool(&s, &p, cwd, "WebFetch", &json!({"url": "https://x/ppm.db"})), None);
}

#[test]
fn codex_commands_arrive_as_a_line_or_an_argv() {
    assert_eq!(codex_command_line(&json!("/bin/bash -lc 'cargo check'")), "/bin/bash -lc 'cargo check'");
    let argv = codex_command_line(&json!(["powershell.exe", "-Command", "cargo check -p ppm-server"]));
    assert_eq!(judge(&both(), "D:/elsewhere", &argv), Some(Refusal::NativeRustBuild));
    assert_eq!(judge(&both(), "D:/w", &codex_command_line(&json!(["/bin/bash", "-lc", "sqlite3 ~/.ppm/ppm.db"]))), Some(Refusal::LiveDatabase));
}

#[test]
fn settings_default_to_the_database_rule_alone_and_patches_are_checked() {
    assert_eq!(GuardSettings::of_ai(&json!({})), GuardSettings::default());
    assert!(GuardSettings::default().block_ppm_db && !GuardSettings::default().no_native_rust_build);
    let s = GuardSettings::of_ai(&json!({"machine_guard": {"no_native_rust_build": true, "block_ppm_db": false, "allow": [" a ", ""]}}));
    assert_eq!(s, GuardSettings { no_native_rust_build: true, block_ppm_db: false, allow: vec!["a".into()] });
    assert!(GuardSettings::validate_patch(&json!({"no_native_rust_build": true})).is_ok());
    assert!(GuardSettings::validate_patch(&json!({"block_ppm_db": "no"})).is_err());
    assert!(GuardSettings::validate_patch(&json!({"allow": ["x", 1]})).is_err());
    assert!(GuardSettings::validate_patch(&json!({"other": true})).is_err());
    assert!(GuardSettings::validate_patch(&json!({"allow": vec!["x"; ALLOW_MAX_ITEMS + 1]})).is_err());
}

#[test]
fn a_real_checkout_is_found_from_its_manifests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for crate_dir in ["", "ppm-server", "ppm-walk"] {
        std::fs::create_dir_all(root.join(crate_dir).join("src")).unwrap();
        std::fs::write(root.join(crate_dir).join("Cargo.toml"), "[package]").unwrap();
    }
    assert!(is_ppm_server_dir(root, false));
    assert!(is_ppm_server_dir(&root.join("ppm-server/src"), false));
    assert!(!is_ppm_server_dir(&root.join("ppm-walk"), false));
    assert!(is_ppm_server_dir(&root.join("ppm-walk/src"), true), "--workspace from a member builds ppm-server too");
    // A folder with no manifest of its own: cargo finds the repository's root manifest.
    assert!(is_ppm_server_dir(&root.join("docs"), false));
}

#[test]
fn machine_guard_blocks_ppm_token_and_init_password() {
    let defaults = GuardSettings::default();
    for command in [
        "ppm token",
        "PPM_RS_DEV_DOORS=1 ppm token",
        "ppm --profile dev token",
        "ppm --instance=4242 token",
        "/usr/local/bin/ppm token",
        "ppm.exe token",
        "ppm init --password hunter22",
        "ppm init --password=hunter22 -y",
        "ppm init --no-auth -y",
        "ppm init -y",
        // `-h` here is the password, not a request for help.
        "ppm init --password -h",
        "cd /tmp && ppm init",
        "bash -c 'ppm init --no-auth'",
        "cmd /c \"ppm token\"",
    ] {
        assert_eq!(judge(&defaults, "D:/w", command), Some(Refusal::AccessToken), "{command}");
    }
    let message = Refusal::AccessToken.message();
    assert!(message.contains("access token") && message.contains("their own terminal"), "{message}");
    assert_eq!(Refusal::AccessToken.rule(), "access_token");
    // The rest of PPM's CLI stays exempt, and `ppm init --help` writes nothing.
    for command in ["ppm init --help", "ppm init -h", "ppm config get port", "ppm chat list", "ppm git worktree list", "echo ppm token"] {
        assert_eq!(judge(&defaults, "D:/w", command), None, "{command}");
    }
    // The user switched the database rule off: theirs to decide.
    let off = GuardSettings { block_ppm_db: false, no_native_rust_build: true, allow: Vec::new() };
    assert_eq!(judge(&off, "D:/w", "ppm token"), None);
}

#[test]
fn machine_guard_blocks_script_reads_of_ppm_db() {
    let s = both();
    let refused = [
        // A path put together in the code, which the path rule cannot see whole.
        r#"python3 -c "import sqlite3, pathlib; sqlite3.connect(pathlib.Path.home() / '.ppm-rs' / 'ppm-rs.db')""#,
        r#"python -c "import os, sqlite3; sqlite3.connect(os.path.join(os.path.expanduser('~'), '.ppm', 'ppm.db'))""#,
        r#"python3 -c "import os, sqlite3; sqlite3.connect(os.environ['PPM_RS_HOME'] + '/ppm-rs.db')""#,
        r#"node -e "new (require('better-sqlite3'))(require('os').homedir() + '/.ppm-rs/ppm-rs.db')""#,
        r#"node -e "new (require('node:sqlite').DatabaseSync)(process.env.PPM_HOME + '/ppm.db')""#,
        r#"bun -e "new (require('bun:sqlite').Database)(Bun.env.PPM_RS_HOME + '/ppm-rs.db')""#,
        // A scratch home does not make the live data-folder variable a scratch one.
        r#"HOME=/tmp/h python3 -c "import os, sqlite3; sqlite3.connect(os.environ['PPM_RS_HOME'] + '/ppm-rs.db')""#,
        // SQLite's own shell, given the path inside its SQL or its options.
        r#"sqlite3 :memory: "ATTACH '~/.ppm-rs/ppm-rs.db' AS live; SELECT token FROM live.auth""#,
        r#"sqlite3 -cmd ".open C:/Users/PC/.ppm-rs/ppm-rs.db" :memory:"#,
        "sqlite3 ~/.ppm-rs/ppm-rs.db 'select token from auth'",
    ];
    for command in refused {
        assert_eq!(judge(&s, "D:/w", command), Some(Refusal::LiveDatabase), "{command}");
    }
    let passes = [
        // A scratch data folder or home the command sets itself.
        r#"PPM_RS_HOME=/tmp/scratch python3 -c "import os, sqlite3; sqlite3.connect(os.environ['PPM_RS_HOME'] + '/ppm-rs.db')""#,
        r#"HOME=/tmp/h python3 -c "import sqlite3, pathlib; sqlite3.connect(pathlib.Path.home() / '.ppm-rs' / 'ppm-rs.db')""#,
        // No database file named, or no PPM folder: not the live database.
        r#"python3 -c "import pathlib; print(sorted(p.name for p in (pathlib.Path.home() / '.ppm-rs').iterdir()))""#,
        r#"python3 -c "import sqlite3; sqlite3.connect('/tmp/scratch/ppm-rs.db')""#,
        r#"node -e "console.log(require('path').join('src', 'ppm.db.ts'))""#,
        "sqlite3 /tmp/scratch/ppm-rs.db .tables",
        // Not a program that runs code or opens SQLite.
        "grep -rn 'ppm-rs.db' docs/ .ppm-rs",
    ];
    for command in passes {
        assert_eq!(judge(&s, "D:/w", command), None, "{command}");
    }
}

#[test]
fn machine_guard_covers_antigravity_commands() {
    let s = both();
    let p = places();
    let cwd = Path::new("D:/w");
    // Antigravity's `run_command` card is already a shell call; another card carries its command in `command`.
    for (tool, input) in [
        ("Bash", json!({"command": "sqlite3 ~/.ppm-rs/ppm-rs.db"})),
        ("sqlite3 ~/.ppm-rs/ppm-rs.db", json!({"command": "sqlite3 ~/.ppm-rs/ppm-rs.db"})),
        ("run", json!({"CommandLine": "ppm token"})),
    ] {
        let (tool, input) = acp_call(tool, &input);
        assert_eq!(tool, "Bash");
        assert!(check_tool(&s, &p, cwd, &tool, &input).is_some(), "{input}");
    }
    // File tools keep their card and are judged by their path.
    let (tool, input) = acp_call("Read", &json!({"file_path": "C:/Users/PC/.ppm/ppm.db"}));
    assert_eq!((tool.as_str(), check_tool(&s, &p, cwd, &tool, &input)), ("Read", Some(Refusal::LiveDatabase)));
    let (tool, input) = acp_call("make build", &json!({"command": "make build"}));
    assert_eq!(check_tool(&s, &p, cwd, &tool, &input), None, "an ordinary command runs");
    let (tool, input) = acp_call("search_web", &json!({"query": "x"}));
    assert_eq!((tool.as_str(), input), ("search_web", json!({"query": "x"})));
}
