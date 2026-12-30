#[macro_use]
mod plog;
mod mcp_http;
pub(crate) mod platform;
mod loopback;
mod network;
mod group_chat;
mod notifications;
mod schedules;
mod memory;
mod tasks;
mod teams;
mod journal;
mod learn;
mod extensions;
mod lsp;
mod codex;
mod provider_input;
mod chat;
mod chat_cli_token;
mod chat_cli_token_routes;
mod mcp_handoff;
mod chat_session_processes;
mod claude;
mod claude_host;
mod accounts;
mod ascii_prefix;
mod antigravity;
mod cursor;
mod specs;
mod org;
mod assistant;
mod ai_messages;
mod collab;
mod ai_resources;
mod card_files;
mod bootstrap;
mod terminal;
mod agent_transcript;
mod api;
mod db_call;
mod body;
mod basic;
mod cli;
mod logs;
mod ops;
mod session_trace;
mod storage_retention;
mod files;
#[cfg(any(target_os = "macos", test))]
mod darwin_plist;
mod metrics;
mod voice_settings;
mod metrics_full;
mod git_repos;
mod git;
mod import;
mod import_ext;
mod storage;
mod live_home_guard;
mod protected;
mod project_key;
mod design_comments;
mod design_crud;
mod design_edit;
mod design_share;
mod design_mcp;
mod tab_tools;
mod design_shots;
mod design_preview;
mod database;
mod vault;
mod proxy;
mod web_browser;
mod work_notes;
mod jira;
mod media_h264;
mod android;
mod speech;
mod suggestions;
mod usage_breakdown;
mod next_step;
mod remote_desktop;
mod static_files;
mod user_scope;
mod app_files;
mod install_parts;
mod supervisor;
pub(crate) mod hidden_spawn;
pub(crate) mod memory_guard;
pub(crate) mod machine_guard;
mod smart_approval;
mod overnight;
mod papers;
#[cfg(test)]
mod test_alloc;
#[cfg(all(test, unix))]
mod test_fakes;
#[cfg(test)]
mod provider_lint;
#[cfg(any(windows, test))]
pub(crate) mod win_proc_tree;
use axum::response::IntoResponse;
use axum::{routing::get, Json, Router};
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddrV4};

#[derive(Clone)]
pub struct Server {
    network:network::NetworkState,
    schedules:schedules::Scheduler,
    group_runs:group_chat::engine::Runs,
    memory_install:memory::install::Installer,
    memory_host:memory::host::MemoryHostClient,
    team_outbound:teams::OutboundCache,
    journal_schedule:tokio::sync::watch::Sender<()>,
    journal_runs: std::sync::Arc<tokio::sync::Mutex<()>>,
    headless:chat::headless::Reservations,
    weak:std::sync::Weak<Server>,
    lsp_install:std::sync::Arc<tokio::sync::Mutex<()>>,
    languages:lsp::catalog::Running,
    extension_changes:std::sync::Arc<tokio::sync::Mutex<()>>,
    collab_approvals:collab::approvals::Approvals,
    deferred:collab::deferred::Deferred,
    card_withdrawals:chat::card_withdrawal::Withdrawals,
    schedule_notice_limit:collab::schedules::NoticeLimit,
    collab_unread:collab::unread::Unread,
    collab_waits:collab::waits::Waits,
    spawn_slots:collab::SpawnSlots,
    collab_slots:collab::Slots,
    collab_calls:collab::Calls,
    collab_send_guards:collab::AssistantSendGuards,
    /// Next-message suggestions: empty until `suggestions::start`.
    pub(crate) suggestions:suggestions::Suggestions,
    sessions_tokens:specs::mcp::Tokens,
    tab_tokens:tab_tools::Tokens,
    /// What an AI chat's shell presents in `PPM_CHAT_TOKEN` (`chat_cli_token`).
    chat_cli_tokens:chat_cli_token::ChatCliTokens,
    pub(crate) references:tab_tools::references::Pool,
    assistant_tokens:assistant::mcp::Tokens,
    assistant_provenance:assistant::provenance::TurnProvenance,
    assistant_approvals:assistant::approval_broker::Broker,
    /// The signed paper each chat presented in its running turn (`papers::hold`), in memory only.
    paper_holds:papers::Holds,
    full_mode:assistant::full_mode::FullMode,
    /// Files the user sent an Assistant session from Telegram, readable there unasked (in memory only).
    sent_file_grants:assistant::sent_file_grants::SentFileGrants,
    assistant_saves:assistant::save_listeners::SaveBus,
    rules_guard:org::RulesGuard,
    design_checks:design_mcp::Checks,
    db_approvals:database::mcp::Broker,
    account_oauth:accounts::oauth::Pending,
    account_codex:accounts::codex_accounts::StateStore,
    codex_models:chat::codex_catalog::ModelCache,
    account_retries:accounts::retry::RetryCounts,
    db_tokens:database::mcp::Tokens,
    spec_tokens:specs::mcp::Tokens,
    spec_runs:specs::testing::Runs,
    spec_schedulers:specs::scheduler::Controllers,
    pub(crate) spec_holds:specs::manager_hold::SpecHold,
    ext_tokens:extensions::mcp::Tokens,
    extensions:extensions::Runtime,
    extension_browser:extensions::chat_tab::Recent,
    ext_bridge:extensions::vscode_api::Bridge,
    presence:extensions::worker_api::Presence,
    notify_budget:extensions::notify::Budget,
    pub(crate) unread_order:notifications::chat_notify::UnreadOrder,
    pub(crate) memory_waits: memory_guard::waits::MemoryWaits,
    pub(crate) memory_heavy_gate: memory_guard::heavy_queue::HeavyCommandGate,
    pub(crate) spawn_tracker: memory_guard::pulse::SpawnTracker,
    protected: std::sync::Arc<protected::Protected>,
    discards:std::sync::Arc<tokio::sync::Mutex<()>>,
    db_id: (u64,u64),
    // Keeps one idle WAL connection open for the server's lifetime (like TS `db.service.ts`),
    // so short-lived request handles dropping to 0 never trigger `walClose()`'s EXCLUSIVE checkpoint+unlink.
    _db_anchor: std::sync::Arc<std::sync::Mutex<rusqlite::Connection>>,
    terminals:terminal::Sessions,
    chats:chat::socket::Chats,
    chat_approval_rules:chat::approval_rules::ChatRules,
    task_write_limiter:tasks::mcp_tools::WriteLimiter,
    pub(crate) task_unattended:tasks::unattended_card::UnattendedCards,
    shared_context:chat::shared_context::Snapshots,
    devices:std::sync::Arc<assistant::requesting_device::Devices>,
    usage:chat::usage::Usage,
    players:files::media::Players,
    previews:files::preview::Sessions,
    design_previews:design_preview::Tokens,
    pub(crate) design_shot_gate:design_shots::CaptureGate,
    design_comments:design_comments::State,
    uploads:std::sync::Arc<database::uploads::Uploads>,
    impexp_jobs:std::sync::Arc<database::Jobs>,
    table_opens:std::sync::Arc<database::TableOpens>,
    share_limits:design_share::limits::Limits,
    downloads:files::system::Downloads,
    indexes: files::index::Cache,
    watches: files::watch::Registry,
    leases: metrics::Leases,
    vault: vault::VaultState,
    proxy: proxy::ProxyState,
    pub(crate) web_browser: web_browser::WebBrowserState,
    jira: jira::JiraState,
    pub(crate) android: android::AndroidState,
    speech: speech::SpeechState,
    pub(crate) remote_desktop: remote_desktop::RemoteDesktopState,
    home: std::sync::Arc<std::path::PathBuf>,
    pub(crate) web_dist: std::sync::Arc<std::path::PathBuf>,
    token: api::LiveToken,
    events: tokio::sync::broadcast::Sender<String>,
    pub(crate) minimal_mode: bool,
    pub(crate) instance_id: String,
    pub(crate) db_file: String,
    pub(crate) port: u16,
}

impl Server {
    /// Actual bound loopback port for internal MCP and extension-host callbacks.
    /// Falls back to `PPM_RS_PORT` / `8303` only in unit tests that construct `Server` with `port: 0`.
    pub(crate) fn loopback_port(&self) -> u16 {
        if self.port != 0 {
            self.port
        } else {
            std::env::var("PPM_RS_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|&p| p != 0)
                .unwrap_or(8303)
        }
    }

    /// Active DB profile name (`None` for default `ppm-rs.db`/`ppm.db`, `Some("dev")` for `ppm.dev.db`).
    pub(crate) fn profile_name(&self) -> Option<&str> {
        storage::profile_of_db_file(&self.db_file)
    }

    /// Environment every chat or terminal child carries so `ppm …` reaches this server
    /// (`b22b8718:src/services/ppm-instance-env.ts`). Both keys are always set (empty string for
    /// default profile / non-listening server) so stray inherited env vars are overwritten.
    pub(crate) fn instance_env(&self) -> [(&'static str, String); 2] {
        [
            ("PPM_PROFILE", self.profile_name().unwrap_or("").to_owned()),
            (
                "PPM_INSTANCE_ID",
                if self.port != 0 {
                    self.instance_id.clone()
                } else {
                    String::new()
                },
            ),
        ]
    }

    /// Extra environment for PPM Assistant sessions (`b22b8718:src/services/assistant/assistant-shell-env.ts`).
    pub(crate) fn assistant_shell_env(&self) -> Vec<(&'static str, String)> {
        let dir = self.home.to_string_lossy().into_owned();
        let db_path = self.home.join(&self.db_file).to_string_lossy().into_owned();
        let mut out = vec![("PPM_HOME", dir.clone())];
        // In TS's folder `PPM_HOME` alone names it; `PPM_RS_HOME` there would make a child take it for a
        // ppm-rs-only folder, which may not sit under `.ppm`.
        if storage::home_kind() == storage::HomeKind::RsHome {
            out.push(("PPM_RS_HOME", dir.clone()));
        }
        out.extend([("PPM_LIVE_HOME", dir), ("PPM_ASSISTANT_DB", db_path)]);
        out.extend(self.instance_env());
        out
    }

    /// Environment injected into spawned AI chat provider processes.
    pub(crate) fn chat_child_env(&self, project: &str) -> Vec<(&'static str, String)> {
        let mut out = vec![("PPM_AI_CHAT", "1".to_owned())];
        if project == "__assistant__" {
            out.extend(self.assistant_shell_env());
        } else {
            out.extend(self.instance_env());
        }
        out
    }
}
static PROCESS_STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub(crate) fn process_uptime_secs() -> f64 {
    PROCESS_STARTED
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

fn main() -> std::process::ExitCode {
    match main_inner() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            // Rust's own report (`main` returning the error) prints its Debug form, which writes a message of several
            // lines as one escaped line: a refusal that gives the commands fixing it (ppm/462, which a server started
            // by PPM 0.27 for its upgrade prints into ppm.log) is printed as written. Every other error as before.
            let text = e.to_string();
            if text.contains('\n') {
                eprintln!("Error: {text}");
            } else {
                eprintln!("Error: {e:?}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn main_inner() -> storage::Result<()> {
    platform::ensure_home_env();
    let _ = PROCESS_STARTED.set(std::time::Instant::now());
    plog::install_panic_hook();
    supervisor::sd_notify::capture_shim_launch();
    if std::env::args().nth(1).as_deref() == Some(speech::tts::synth::SENTINEL) {
        speech::tts::synth::main();
    }
    if std::env::args().nth(1).as_deref() == Some("__memory__") {
        return memory::host::run_stdio_worker();
    }
    if std::env::args().nth(1).as_deref() == Some("__judge_shell__") {
        return assistant::shell_decision::run_judge_shell_cli().map_err(Into::into);
    }
    if std::env::args().nth(1).as_deref() == Some("__smart_check__") {
        return smart_approval::run_smart_check_cli().map_err(Into::into);
    }
    if std::env::args().nth(1).as_deref() == Some("__smart_judge_check__") {
        return smart_approval::run_smart_judge_check_cli().map_err(Into::into);
    }
    if std::env::args().nth(1).as_deref() == Some("__pm_upgrade__") {
        let args: Vec<String> = std::env::args().collect();
        return ops::pm_upgrade::run_helper_cli(&args);
    }
    if std::env::args().nth(1).as_deref() == Some("__ensure_supervisor__") {
        let args: Vec<String> = std::env::args().collect();
        return supervisor::watchdog::run_ensure_supervisor_cli(&args);
    }
    run()
}
#[tokio::main]
async fn run() -> storage::Result<()> {
    let raw_args: Vec<String> = std::env::args().collect();
    let parsed_argv = match cli::profile_argv::extract_profile_argv(&raw_args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("✗ {e}");
            std::process::exit(1);
        }
    };
    let args = parsed_argv.argv.clone();
    let global_profile = parsed_argv.profile.clone();
    if args.get(1).map(String::as_str) == Some("check-claude") && cli::unknown_command::dev_doors_on() {
        let cli = args.get(2).ok_or("expected Claude CLI path")?;
        // The switch from the environment (`PPM_RS_CLAUDE_SDK_HOST`): this door opens no database.
        chat::sdk_host::init_cli(None, &storage::data_home_path()?);
        claude::check(std::path::Path::new(cli), &std::env::current_dir()?).await?;
        println!("Claude initialization succeeded");
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("__search__") {
        return files::search::host::main().await;
    }
    if args.get(1).map(String::as_str) == Some("import-snapshot") {
        let home = storage::data_home_path()?;
        import::run_cli(&args[2..], &home)?;
        return Ok(());
    }
    if cli::is_cli_subcommand(&parsed_argv.argv) || cli::is_extension_alias(&parsed_argv) {
        return cli::run_parsed(parsed_argv).await;
    }
    let home = storage::data_home()?;
    // Every mode from here on (supervisor, edge, share host, server) has `ppm.log` as its stderr.
    plog::use_records();
    if let Some(sup_opts) = supervisor::parse_supervise_args(&args) {
        return supervisor::run_supervisor(home, sup_opts, args).await;
    }
    if let Some(edge_opts) = supervisor::parse_edge_args(&args) {
        return supervisor::edge::run_edge(home, edge_opts.public_port, edge_opts.host).await;
    }
    if let Some(share_host_port) = supervisor::share_host_gateway::parse_share_host_args(&args) {
        return supervisor::share_host_gateway::run_share_host_worker(home, share_host_port).await;
    }
    let serve_opts = supervisor::parse_serve_args(&args);
    if serve_opts.is_none() {
        // A first word no command, alias or internal mode took must not start a server.
        if let Some(root_form) = cli::unknown_command::guard(&parsed_argv) {
            return cli::run_parsed(root_form).await;
        }
    }
    let serve_profile = serve_opts.as_ref().and_then(|so| so.profile.as_deref());
    if global_profile.is_some() || serve_profile.is_some() {
        let env_val = storage::env_profile_raw();
        let effective = cli::profile_argv::resolve_command_profile(
            global_profile.as_deref(),
            serve_profile,
            env_val.as_deref(),
        )
        .map_err(|e| -> storage::Error { e.into() })?;
        storage::set_db_profile(effective.as_deref())?;
    } else {
        // Validate any raw `PPM_PROFILE` env value before touching the database.
        let _ = storage::active_profile_resolved()?;
    }
    let (bind_addr, publish_server_port, minimal_mode) = if let Some(ref so) = serve_opts {
        let ip = supervisor::edge::parse_bind_ip(&so.host);
        (std::net::SocketAddr::new(ip, so.port), so.port == 0, so.minimal)
    } else {
        let port: u16 = std::env::var("PPM_RS_PORT")
            .unwrap_or_else(|_| "8303".into())
            .parse()?;
        if port == 0 || port % 2 == 0 || [3210, 8080, 8081].contains(&port) {
            return Err("choose a free odd scratch port".into());
        }
        let minimal = args.iter().any(|a| a == "--minimal");
        (
            std::net::SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
            false,
            minimal,
        )
    };

    let effective_profile = storage::active_profile_resolved()?;
    let db_file = storage::db_file_name(effective_profile.as_deref())?;
    // Started as the server of a PPM 0.27 binary install whose upgrade stalled (proven: its parent is 0.27's supervisor
    // running this binary renamed aside, and 0.27's data is not moved yet): hand over to PPM's watchdog check, which
    // stops 0.27 and starts this build, before the open below refuses the unmoved data. After a hand-over this server
    // exits: the build it started runs its own server, and one carrying on here (once the data is moved) would run
    // beside it with no supervisor above it.
    #[cfg(windows)]
    if serve_opts.is_some() && supervisor::stalled_027_serve_role::hand_over(&home, &db_file) {
        return Ok(());
    }
    let token_door = args.get(1).map(String::as_str) == Some("token") && cli::unknown_command::dev_doors_on();
    // The door prints the user's token: not in an AI chat's shell (advisory, keyed on the shell's marks).
    if let Some(why) = token_door
        .then(|| cli::ai_chat_shell::dev_door_refusal("token", cli::ai_chat_shell::AiShellMarks::from_env()))
        .flatten()
    {
        eprintln!("{why}");
        std::process::exit(1);
    }
    // A server started by hand must not join a live PPM's database (an inherited PPM_RS_HOME beats a script's PPM_HOME).
    // The `token` dev door only prints the token, and contract suites ask a running scratch server for it.
    if !token_door {
        live_home_guard::check_server_start(&home, &db_file)?;
    }
    // The port is taken BEFORE the database is opened (and migrated): a CLI that finds the port refused and no
    // endpoint file writes the database itself, so a server still migrating with its port free would be written
    // under. Bound first, the port reads as held (connects queue in the backlog) until the endpoint is published.
    let bound = if token_door { None } else { Some(tokio::net::TcpListener::bind(bind_addr).await?) };
    let db = storage::open_db_file(&home, &db_file, None)?;
    let token: String = db.query_row("SELECT token FROM auth", [], |r| r.get(0))?;
    if token_door {
        println!("{token}");
        return Ok(());
    }
    chat::prepare::repair_default_provider(&db).map_err(|f| f.1)?;
    plog::apply_config_level(notifications::read(&db, "log_level").as_ref().and_then(|v| v.as_str()));
    // Before anything reads a project's rows: an install TypeScript PPM keyed another way is put right (ppm/284).
    let new_rules = project_key::repair_at_start(&db, cfg!(windows), || {
        let path = storage::db_path(&home).map_err(|e| e.to_string())?;
        database::backup::backup_db_sync(database::backup::BackupReason::Premigrate, database::backup::BackupOptions::for_path(&path)).map(|b| b.path)
    });
    memory::fold_dirs::at_start(&home);
    chat::sdk_host::init(chat::sdk_host::switch_in(&db), home.clone());
    chat::sdk_host::start_if_on();
    install_parts::start_if_needed(home.clone());
    let listener = bound.expect("bound above unless the token door, which returned");
    let port = listener.local_addr()?.port();
    let public_port = std::env::var("PPM_PUBLIC_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&p| p != 0)
        .unwrap_or(port);
    notifications::set_port(public_port);
    #[cfg(windows)]
    win_proc_tree::priority::log_priority_raise("server");
    let instance: String = db.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    extensions::catalog::seed(&db)?;
    let _ = vault::service::sweep_files(&db, &home);
    if !minimal_mode {
        if let Ok(deleted) = proxy::cleanup_old_requests(&db, 30) {
            if deleted > 0 {
                eprintln!("[proxy] cleaned up {deleted} proxy request logs older than 30 days");
            }
        }
    }
    let _ = jira::db::reset_zombie_results(&db);
    // Once, before the pollers, the backup scheduler and the first request: what accounts deleted earlier left behind (ppm/184).
    match storage::db_path(&home) {
        Ok(path) => {
            if let Err(e) = accounts::orphans::sweep_orphans_at_start(&db, &path) {
                log_error!("accounts", "Leftover rows of deleted accounts not removed: {e}");
            }
        }
        Err(e) => log_error!("accounts", "Leftover rows of deleted accounts not removed: {e}"),
    }
    let db_anchor = std::sync::Arc::new(std::sync::Mutex::new(db.detach()));
    let db_path = storage::db_path(&home)?;
    let user_home = platform::user_home_dir().ok_or("HOME required")?;
    let protected = std::sync::Arc::new(protected::Protected::new_for_db(&home, &user_home, &db_path)?);
    let refreshed=protected.clone();
    std::thread::Builder::new().name("credential-inodes".into()).spawn(move||loop{
        std::thread::sleep(std::time::Duration::from_secs(1));
        if let Err(e)=refreshed.refresh(){eprintln!("Credential metadata refresh failed: {e}");}
    })?;
    let db_id = platform::file_identity_from_path(&db_path)?;
    let root = std::sync::Arc::new_cyclic(|weak| Server {
        network:network::NetworkState::with_port(public_port),
        schedules:Default::default(),
        group_runs:Default::default(),
        memory_install:Default::default(),
        memory_host:Default::default(),
        team_outbound:Default::default(),
        weak:weak.clone(),
        journal_schedule:tokio::sync::watch::channel(()).0,
        journal_runs:Default::default(),
        headless:Default::default(),
        lsp_install:Default::default(),
        languages:Default::default(),
        extension_changes:Default::default(),
        collab_approvals:Default::default(),
        deferred:Default::default(),
        card_withdrawals:Default::default(),
        schedule_notice_limit:Default::default(),
        collab_unread:Default::default(),
        collab_waits:Default::default(),
        spawn_slots:Default::default(),
        collab_slots:Default::default(),
        collab_calls:Default::default(),
        collab_send_guards:Default::default(),
        suggestions:Default::default(),
        sessions_tokens:Default::default(),
        tab_tokens:Default::default(),
        chat_cli_tokens:Default::default(),
        references:tab_tools::references::Pool::for_home(&home),
        assistant_tokens:Default::default(),
        assistant_provenance:Default::default(),
        assistant_approvals:Default::default(),
        paper_holds:Default::default(),
        full_mode:Default::default(),
        sent_file_grants:Default::default(),
        assistant_saves:Default::default(),
        rules_guard:Default::default(),
        design_checks:Default::default(),
        db_approvals:Default::default(),
        account_oauth:Default::default(),
        account_codex:Default::default(),
        codex_models:Default::default(),
        account_retries:Default::default(),
        db_tokens:Default::default(),
        spec_tokens:Default::default(),
        spec_runs:Default::default(),
        spec_schedulers:Default::default(),
        spec_holds:Default::default(),
        ext_tokens:Default::default(),
        extensions:Default::default(),
        extension_browser:Default::default(),
        ext_bridge:Default::default(),
        presence:Default::default(),
        notify_budget:Default::default(),
        unread_order:Default::default(),
        memory_waits:memory_guard::waits::MemoryWaits::for_home(&home),
        memory_heavy_gate:Default::default(),
        spawn_tracker:Default::default(),
        protected,
        discards:Default::default(),
        db_id,
        _db_anchor: db_anchor,
        terminals:Default::default(),
        chats:Default::default(),
        devices:Default::default(),
        usage:Default::default(),
        players:Default::default(),
        previews:Default::default(),
        design_previews:Default::default(),
        design_shot_gate:Default::default(),
        design_comments:Default::default(),
        uploads:Default::default(),
        impexp_jobs:Default::default(),
        table_opens:Default::default(),
        share_limits:Default::default(),
        downloads:Default::default(),
        indexes: Default::default(),
        chat_approval_rules: Default::default(),
        task_write_limiter: Default::default(),
        task_unattended: Default::default(),
        shared_context: Default::default(),
        watches: Default::default(),
        leases: Default::default(),
        vault: Default::default(),
        proxy: Default::default(),
        web_browser: Default::default(),
        jira: Default::default(),
        android: Default::default(),
        speech: Default::default(),
        remote_desktop: Default::default(),
        home: home.into(),
        web_dist: app_files::web_dir().into(),
        token: api::LiveToken::new(token),
        events: tokio::sync::broadcast::channel(128).0,
        minimal_mode,
        instance_id: instance.clone(),
        db_file: db_file.clone(),
        port,
    });
    let state=(*root).clone();
    let _assistant_perm_sub = {
        let s = state.clone();
        state.assistant_saves.subscribe(move |before, after| {
            if assistant::save_listeners::startup_permissions_changed(before, after) {
                s.chats.on_assistant_permissions_changed(&s);
            }
        })
    };
    state.design_comments.notifier().set_sink(std::sync::Arc::new(design_comments::notify_dispatch::Dispatch(root.weak.clone())));
    let app = build_app(state, instance, minimal_mode);
    root.web_browser.register_own_port(port);
    if public_port != port {
        root.web_browser.register_own_port(public_port);
    }
    {
        let wb_home = root.home.clone();
        tokio::spawn(async move {
            web_browser::cdp::kill_orphan_chrome(&wb_home).await;
        });
        let refs = root.clone();
        tokio::spawn(async move { refs.references.sweep().await });
    }
    #[cfg(windows)]
    {
        let reap_home = (*root.home).clone();
        let snap_home = (*root.home).clone();
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                win_proc_tree::lineage::reap_tracked_descendants(&reap_home, &[])
            })
            .await;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let h = snap_home.clone();
                let pid = std::process::id();
                let _ = tokio::task::spawn_blocking(move || {
                    win_proc_tree::lineage::snapshot_server_descendants(&h, pid);
                })
                .await;
            }
        });
    }
    remote_desktop::start(&root);
    assistant::chat_control::install((*root).clone());
    chat::sdk_host::install_server((*root).clone());
    let devices=root.devices.clone();
    let chats=root.chats.clone();
    assistant::device_broker::assistant_ui_broker().set_delivery(
        Some(std::sync::Arc::new(move |id,frame|devices.deliver(id,frame,true))),
        Some(std::sync::Arc::new(move |id|chats.assistant_canonical(id))),
    );
    // A tab tool only opens a tab: the sender's device when it is there, else every device showing the chat.
    let devices=root.devices.clone();
    let chats=root.chats.clone();
    assistant::device_broker::tab_open_broker().set_delivery(
        Some(std::sync::Arc::new(move |id,frame|devices.deliver(id,frame,false))),
        Some(std::sync::Arc::new(move |id|chats.canonical_of(id))),
    );
    // `list_tabs` / `close_tabs` ask every device showing the chat and hear from each.
    let devices=root.devices.clone();
    let chats=root.chats.clone();
    tab_tools::tabs::tabs_broker().set_delivery(
        Some(std::sync::Arc::new(move |id,frame,device|devices.deliver_each(id,frame,device))),
        Some(std::sync::Arc::new(move |id|chats.canonical_of(id))),
    );
    assistant::provenance::start((*root).clone());
    speech::voice_chat_learning::start((*root).clone());
    // Before anything reads which voice models are installed: an install a crash cut is finished or undone.
    speech::tts::install::recover_at_start(&root.home);
    speech::voice_reply::follower::start((*root).clone());
    suggestions::start((*root).clone());
    assistant::card_followup::start((*root).clone());
    // ppm/154: rough runs reviewed once their chat has been quiet (only with Learn from rough runs on).
    learn::triggers::start((*root).clone());
    // ppm/154 phase C: each lesson's effect measured once a day (SQL only), retire cards when effects are on.
    learn::effects::start((*root).clone());
    // The next-step box (ppm/155) listens to every chat through the lifecycle bus, as the suggestions do.
    next_step::live::start((*root).clone());
    // ppm/196: the day's "Lessons today" card is kept on its own clock (hourly, and just after midnight).
    learn::daily::start((*root).clone());
    let shutdown_signals = ShutdownSignals::install(&root.home);
    for project in new_rules {
        org::write_joined_rules(&root, project).await;
    }
    assistant::startup::start((*root).clone());
    // Chats a manager handed work to that stopped where nothing will start them again: told to that manager.
    tasks::child_alerts::start((*root).clone());
    // Pages and phones showing a task read its chats' states again when one starts, waits on a card or ends.
    tasks::live_state_events::start((*root).clone());
    collab::turn_routing::start((*root).clone());
    // AI chats paused by their loop guard go on by themselves after the time the user set (`ai_pair_reopen_minutes`).
    ai_messages::pairs::start((*root).clone());
    // Tasks marked as waiting on the user with nothing in front of the user: told to their manager once a day.
    tasks::wait_nudge::start((*root).clone());
    // Deferred cards (a script schedule waiting to be allowed in PPM): armed again, overdue ones expire.
    collab::deferred_live::start(&root);
    specs::manager_hold::start((*root).clone());
    memory_guard::start((*root).clone());
    basic::mcp_auth::start_chat_sync((*root).clone());
    assistant::telegram::bridge::sync(&root, false).await;
    tokio::spawn(database::audit_retention::schedule((*root).clone()));
    tokio::spawn(session_trace::schedule_cleanup((*root).clone()));
    // Card files and session baselines: pruned shortly after start and every day.
    tokio::spawn(storage_retention::schedule((*root).clone()));
    tokio::spawn(proxy::schedule_cleanup((*root).clone()));
    ops::memory_diagnostics::start((*root).clone());
    chat_session_processes::start((*root).clone(), db_path.clone());
    if !minimal_mode {
        tokio::spawn(extensions::startup((*root).clone()));
        let mem_server = (*root).clone();
        tokio::spawn(async move {
            if let Ok(ai) = api::db(mem_server.clone(), |db| Ok(chat::prepare::config(db)?)).await {
                let source = ai["memory"]["embedding"]["source"].as_str().unwrap_or("off");
                if memory::enabled(&ai) && matches!(source, "local" | "api") {
                    let _ = mem_server.memory_host.kick(&mem_server, None).await;
                }
            }
        });
    }
    if serve_opts.is_some() || std::env::var_os("PPM_DB_BACKUP_ENABLE").is_some() {
        tokio::spawn(database::backup::schedule(db_path.clone()));
    }
    spawn_usage_pollers(&root);
    tokio::spawn(journal::schedule((*root).clone()));
    tokio::spawn(overnight::night::serve((*root).clone()));
    tokio::spawn(schedules::serve((*root).clone()));
    basic::settings_ai::bootstrap_codex_probe((*root).clone());
    {
        let root_jira = (*root).clone();
        tokio::spawn(async move {
            root_jira.jira.watchers.start_all(root_jira.clone()).await;
        });
    }
    basic::system_procs::install_protect_sources(basic::system_procs::ProtectSources::new(
        (*root.home).clone(),
        root.network.active_tunnels.clone(),
    ));
    tokio::spawn(network::tunnel_spawn::run_ghost_cleanup(
        root.network.active_tunnels.clone(),
        (*root.home).clone(),
        root.network.frame_ancestors.clone(),
    ));
    if serve_opts.is_some() {
        let _ = network::supervisor_state::update_status_if_exists(&root.home, |obj| {
            obj.insert("serverVersion".into(), json!(ops::upgrade::VERSION));
        });
    }
    root.network.tunnel_service.adopt_from_status_on_startup(&root.home);
    tokio::spawn(network::tailscale::ensure_service_on_startup((*root).clone()));
    if publish_server_port {
        let _ = std::fs::write(supervisor::state::server_port_file(&root.home), port.to_string());
    }
    let shutdown_net = root.network.clone();
    let shutdown_home = (*root.home).clone();
    let _activity_guard = if publish_server_port {
        supervisor::recycle::start_server_activity_reporter((*root).clone())
    } else {
        None
    };
    let hello_port = if publish_server_port {
        ops::cli_hello::start_cli_hello_listener((*root).clone(), port).await
    } else {
        None
    };
    if let Some(so) = &serve_opts {
        root.network.share_host.start_here(&root.home, so, port).await;
    }
    let bind_host = serve_opts
        .as_ref()
        .map(|so| so.host.as_str())
        .unwrap_or("127.0.0.1");
    let endpoint_guard = ops::endpoint_file::publish_server_endpoint(
        &root.home,
        &ops::endpoint_file::PublishEndpointInfo {
            port,
            host: bind_host,
            db_file: &db_file,
            version: ops::upgrade::VERSION,
            instance_id: &root.instance_id,
            hello_port,
        },
    )
    .ok();
    serve_until_shutdown(
        listener,
        app,
        &root,
        &shutdown_net,
        &shutdown_home,
        endpoint_guard,
        _activity_guard,
        shutdown_signals,
    )
    .await
}

async fn serve_until_shutdown(
    listener: tokio::net::TcpListener,
    app: Router,
    root: &Server,
    shutdown_net: &network::NetworkState,
    shutdown_home: &std::path::Path,
    endpoint_guard: Option<ops::endpoint_file::EndpointGuard>,
    activity_guard: Option<supervisor::recycle::ServerActivityGuard>,
    shutdown_signals: ShutdownSignals,
) -> storage::Result<()> {
    #[cfg(windows)]
    {
        use axum::serve::ListenerExt;
        let listener = listener.tap_io(|stream| {
            storage::platform_win::clear_socket_inherit(stream);
        });
        let serve = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        );
        finish_serve_or_signal(
            serve,
            root,
            shutdown_net,
            shutdown_home,
            endpoint_guard,
            activity_guard,
            shutdown_signals,
        )
        .await
    }
    #[cfg(not(windows))]
    {
        let serve = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        );
        finish_serve_or_signal(
            serve,
            root,
            shutdown_net,
            shutdown_home,
            endpoint_guard,
            activity_guard,
            shutdown_signals,
        )
        .await
    }
}

async fn finish_serve_or_signal<F>(
    serve: F,
    root: &Server,
    shutdown_net: &network::NetworkState,
    shutdown_home: &std::path::Path,
    endpoint_guard: Option<ops::endpoint_file::EndpointGuard>,
    activity_guard: Option<supervisor::recycle::ServerActivityGuard>,
    shutdown_signals: ShutdownSignals,
) -> storage::Result<()>
where
    F: std::future::IntoFuture<Output = std::io::Result<()>>,
{
    enum Outcome {
        Signal(&'static str),
        ServeOk,
        ServeErr(std::io::Error),
    }
    let outcome = tokio::select! {
        res = serve => match res {
            Ok(()) => Outcome::ServeOk,
            Err(e) => Outcome::ServeErr(e),
        },
        trigger = shutdown_signals.wait() => Outcome::Signal(trigger),
    };
    // Unified teardown while the Tokio runtime is still alive. A listener `Err` deliberately skips
    // `record_clean_stop` so the next start reports a crash, then exits with code 1.
    let exit_code = match outcome {
        Outcome::Signal(trigger) => {
            tokio::join!(
                assistant::startup::shutdown(root, trigger),
                shutdown_net.shutdown(shutdown_home),
            );
            0
        }
        Outcome::ServeOk => {
            tokio::join!(
                assistant::startup::shutdown(root, "serve-exit"),
                shutdown_net.shutdown(shutdown_home),
            );
            0
        }
        Outcome::ServeErr(e) => {
            log_warn!("server", "HTTP listener exited with error: {e}");
            tokio::join!(
                assistant::startup::shutdown_unclean(root),
                shutdown_net.shutdown(shutdown_home),
            );
            1
        }
    };
    drop(endpoint_guard);
    drop(activity_guard);
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let _ = std::io::Write::flush(&mut std::io::stderr());
    // Exit directly once teardown finishes (matching TS `src/server/index.ts` and avoiding
    // `#[tokio::main]` dropping the runtime while an in-flight `spawn_blocking` task is inside
    // `Handle::block_on` with a timer, which shuts down the time driver first and panics that worker
    // at `tokio/src/runtime/time/entry.rs` with "A Tokio 1.x context was found, but it is being shutdown.").
    std::process::exit(exit_code);
}

struct ShutdownSignals {
    #[cfg(unix)]
    term: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    int: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    home: std::path::PathBuf,
    #[cfg(windows)]
    sig_int: Option<tokio::signal::windows::CtrlC>,
    #[cfg(windows)]
    sig_break: Option<tokio::signal::windows::CtrlBreak>,
    #[cfg(windows)]
    sig_close: Option<tokio::signal::windows::CtrlClose>,
    #[cfg(windows)]
    sig_shutdown: Option<tokio::signal::windows::CtrlShutdown>,
}

impl ShutdownSignals {
    fn install(_home: &std::path::Path) -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let term = signal(SignalKind::terminate()).ok();
            let int = signal(SignalKind::interrupt()).ok();
            if term.is_none() {
                log_warn!("assistant-startup", "could not listen for SIGTERM; a stop will read as a crash");
            }
            Self { term, int }
        }
        #[cfg(windows)]
        {
            use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};
            let sig_int = ctrl_c().ok();
            let sig_break = ctrl_break().ok();
            let sig_close = ctrl_close().ok();
            let sig_shutdown = ctrl_shutdown().ok();
            if sig_int.is_none() && sig_break.is_none() && sig_close.is_none() && sig_shutdown.is_none() {
                log_warn!("assistant-startup", "could not install Windows console control handlers; relying on .server-shutdown polling");
            }
            Self {
                home: _home.to_path_buf(),
                sig_int,
                sig_break,
                sig_close,
                sig_shutdown,
            }
        }
    }

    async fn wait(mut self) -> &'static str {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = async {
                    if let Some(s) = self.term.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; }
                } => "SIGTERM",
                _ = async {
                    if let Some(s) = self.int.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; }
                } => "SIGINT",
            }
        }
        #[cfg(windows)]
        {
            let shutdown_file = self.home.join(".server-shutdown");
            let mut poll = tokio::time::interval(std::time::Duration::from_millis(200));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    res = async { self.sig_int.as_mut().unwrap().recv().await }, if self.sig_int.is_some() => {
                        if res.is_some() { return "SIGINT"; }
                        self.sig_int = None;
                    }
                    res = async { self.sig_break.as_mut().unwrap().recv().await }, if self.sig_break.is_some() => {
                        if res.is_some() { return "SIGTERM"; }
                        self.sig_break = None;
                    }
                    res = async { self.sig_close.as_mut().unwrap().recv().await }, if self.sig_close.is_some() => {
                        if res.is_some() { return "SIGTERM"; }
                        self.sig_close = None;
                    }
                    res = async { self.sig_shutdown.as_mut().unwrap().recv().await }, if self.sig_shutdown.is_some() => {
                        if res.is_some() { return "SIGTERM"; }
                        self.sig_shutdown = None;
                    }
                    _ = poll.tick() => {
                        if assistant::startup::take_shutdown_file(&shutdown_file) {
                            return "shutdown file";
                        }
                    }
                }
            }
        }
    }
}

/// Method-not-allowed fallback for public `/api/*` routes mounted ahead of `authMiddleware`:
/// in Hono, an unmatched method falls through to `authMiddleware` (401 when unauthenticated)
/// and then to the static/404 fallback when authenticated.
async fn api_unmatched_with_auth(
    axum::extract::State(s): axum::extract::State<Server>,
    method: axum::http::Method,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let authed = s.token.is(
        headers
            .get("Authorization")
            .and_then(|x| x.to_str().ok())
            .and_then(|x| x.strip_prefix("Bearer ")),
    );
    if !authed && api::auth_enabled(&s).await {
        return api::Failure(axum::http::StatusCode::UNAUTHORIZED, "Unauthorized".into())
            .into_response();
    }
    static_files::unmatched_for(&s, &method, &uri, &headers).await
}

pub(crate) fn build_app(state: Server, instance: String, minimal_mode: bool) -> Router {
    let guard_state = state.clone();
    let protected = protected_routes(&state);
    let app = protected
        .route("/api/assistant-mcp", axum::routing::any(assistant::mcp::handle))
        .route("/api/sessions-mcp", axum::routing::any(specs::mcp::sessions))
        .route("/api/design-mcp", axum::routing::any(design_mcp::handle))
        .route("/api/db-tools-mcp", axum::routing::any(database::mcp::handle))
        .route("/api/tab-tools-mcp", axum::routing::any(tab_tools::handle))
        .route("/api/mcp-auth/callback", get(basic::mcp_auth::callback).fallback(api_unmatched_with_auth))
        .route("/api/specs-mcp", axum::routing::any(specs::mcp::handle))
        .merge(design_share::routes())
        .merge(proxy::routes())
        .route("/api/design-preview/content/{token}/{*asset}", get(design_preview::content).fallback(api_unmatched_with_auth))
        .route("/api/ext-mcp", axum::routing::any(extensions::mcp::handle))
        .route("/api/html-preview/content/{token}/{*asset}", get(files::preview::content).fallback(api_unmatched_with_auth))
        .route("/api/health", get(move || async move { api::ok(json!({"status": "running", "instanceId": instance})) }).fallback(static_files::unmatched_req))
        .merge(ops::cli_hello::routes())
        .route(
            "/api/info",
            get(|axum::extract::State(s): axum::extract::State<Server>| async move {
                let active = s.network.tunnel_service.get_tunnel_url(&s.home).is_some();
                let device_name = api::db(s.clone(), |c| {
                    Ok(basic::settings_store::get(c, "device_name")?
                        .and_then(|v| v.as_str().map(str::to_string))
                        .filter(|n| !n.is_empty()))
                })
                .await
                .ok()
                .flatten();
                api::ok(json!({"version": ops::upgrade::VERSION, "build": ops::upgrade::BUILD_SHA, "minimal_mode": s.minimal_mode, "device_name": device_name, "tunnel_active": active}))
            })
            .fallback(api_unmatched_with_auth),
        )
        .route(
            "/ws/health",
            get(|ws: Result<axum::extract::WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>| async {
                match ws {
                    Ok(ws) => ws.on_upgrade(health_socket),
                    // What the reference answers a plain request on a socket path.
                    Err(_) => (axum::http::StatusCode::BAD_REQUEST, "WebSocket upgrade failed").into_response(),
                }
            }),
        )
        .route("/ws/project/{project}/terminal/{id}", get(terminal::upgrade))
        .route("/ws/project/{project}/group/{id}", get(group_chat::socket::upgrade))
        .route("/ws/project/{project}/chat/{id}", get(chat::socket::upgrade))
        .route("/ws/project/{name}/lsp", get(lsp::socket::upgrade))
        .route("/ws/extensions", get(extensions::upgrade))
        .route("/ws/web-browser", get(web_browser::ws_upgrade))
        .route("/ws/android", get(android::ws_upgrade))
        .route("/ws/remote-desktop", get(remote_desktop::ws_upgrade))
        .route("/ws/console-host-relay", get(ops::console_host_relay::ws_upgrade))
        .route("/ws/global", get(api::socket))
        .fallback(static_files::unmatched_req)
        .method_not_allowed_fallback(static_files::unmatched_req)
        .with_state(state);
    // Outside the router, so a preflight is answered even where a route exists but not for that method (axum adds `Allow` to those).
    // The design share pages (`/s`) are mounted ahead of the reference's CORS layer, so this layer leaves them alone.
    let app = axum::Router::new()
        .fallback_service(app)
        // Bun.serve's default `maxRequestBodySize`. A route that names a limit of its own (`.layer(DefaultBodyLimit::max(..))`)
        // sits inside this layer and wins; one that names none no longer stops at axum's 2 MiB.
        .layer(axum::extract::DefaultBodyLimit::max(128 * 1024 * 1024))
        .layer(axum::middleware::from_fn(ops::memory_diagnostics::track_requests))
        .layer(axum::middleware::from_fn(basic::cors::headers))
        // Outside the CORS layer: the reference refuses before any router runs.
        .layer(axum::middleware::from_fn_with_state(guard_state, ws_guard));
    if minimal_mode {
        app.layer(axum::middleware::from_fn(minimal_mode_guard))
    } else {
        app
    }
}

/// Every route behind `api::protect`, which decides who may call them: the user's token, a ticket, or an AI chat's own
/// token for the few routes it reaches (`chat_cli_token_routes`). Built apart from the rest so a test can read the
/// routes it registers.
pub(crate) fn protected_routes(state: &Server) -> Router<Server> {
    Router::new()
        .merge(network::routes())
        .merge(bootstrap::routes())
        .merge(basic::routes())
        .merge(ops::debug_crash::routes())
        .merge(ops::upgrade::routes())
        .merge(ops::console_host::routes())
        .merge(web_browser::routes())
        .merge(android::routes())
        .merge(remote_desktop::routes())
        .merge(session_trace::routes())
        .merge(logs::routes())
        .merge(database::routes())
        .merge(design_comments::owner::routes())
        .merge(design_crud::routes())
        .merge(design_edit::routes())
        .route("/api/design-shares/address", get(design_share::address::get))
        .route("/api/project/{name}/designs/{slug}/history", get(design_share::restore::list))
        .route("/api/project/{name}/designs/{slug}/history/{id}/restore", axum::routing::post(design_share::restore::apply))
        .route("/api/design-shots/{name}", get(design_shots::content))
        .route("/api/project/{name}/designs/{slug}/shares", axum::routing::post(design_share::links::create).get(design_share::links::list))
        .route("/api/project/{name}/designs/{slug}/shares/{id}", axum::routing::delete(design_share::links::delete).patch(design_share::links::update))
        .route("/api/project/{name}/designs/{slug}/shares/{id}/changes", get(design_share::links::changes))
        .route("/api/design-preview", axum::routing::post(design_preview::mint))
        .merge(journal::routes())
        .merge(overnight::routes())
        .merge(learn::routes())
        .merge(notifications::routes())
        .merge(schedules::routes())
        .merge(teams::routes())
        .merge(tasks::routes())
        .merge(group_chat::routes())
        .merge(memory::routes())
        .merge(lsp::catalog::routes())
        .merge(lsp::install::routes())
        .merge(extensions::catalog::routes())
        .route("/api/extensions/contributions", get(extensions::http_contributions))
        .merge(accounts::routes())
        .merge(antigravity::routes())
        .merge(specs::routes())
        .merge(work_notes::routes::routes())
        .merge(org::routes())
        .merge(assistant::routes())
        .merge(collab::routes())
        .merge(ai_resources::routes())
        .merge(card_files::routes())
        .merge(chat::prepare::routes())
        .merge(chat::bookmarks::routes())
        .merge(chat::sessions::routes())
        .merge(chat::mode_change::routes())
        .merge(chat::codex_catalog::routes())
        .merge(chat::slash::routes())
        .merge(chat::drafts::routes())
        .merge(chat::links::routes())
        .merge(chat::change_count::routes())
        .merge(chat::history::routes())
        .merge(chat::usage::routes())
        .merge(usage_breakdown::routes())
        .merge(chat::effort::routes())
        .merge(files::routes())
        .merge(git::routes())
        .merge(metrics::routes())
        .merge(voice_settings::routes())
        .merge(speech::routes())
        .merge(suggestions::routes())
        .merge(vault::routes())
        .merge(jira::routes())
        .route("/api/loopback/callback", axum::routing::post(loopback::callback))
        .route("/api/project/{name}/shell/run", axum::routing::post(terminal::run::run))
        .route("/api/auth/check", get(|| async { api::ok(json!(true)) }))
        .route("/api/projects", get(api::list).post(api::add))
        .route(
            "/api/project/{name}/workspace",
            get(api::workspace).put(api::save_workspace),
        )
        .route("/api/project/{name}/tags", get(api::tags))
        .route("/api/project/{name}/git/repos", get(api::repos))
        .route("/api/settings/{key}", get(api::setting))
        .route(
            "/api/settings/ui-prefs",
            get(|s: axum::extract::State<Server>| {
                api::setting(s, axum::extract::Path("ui-prefs".into()))
            })
            .put(api::prefs),
        )
        .route("/api/project/{name}/designs/{slug}/check/{id}", axum::routing::post(design_mcp::answer))
        .route("/api", axum::routing::any(static_files::unmatched_req))
        .route("/api/", axum::routing::any(static_files::unmatched_req))
        .route("/api/{*path}", axum::routing::any(static_files::unmatched_req))
        .method_not_allowed_fallback(static_files::unmatched_req)
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            schedules::after_task_write,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            api::protect,
        ))
}

/// Every socket but the health probe is authenticated at upgrade time, whatever the path: `/ws/nope`
/// without the token is a 401 text/plain, not the app shell (the reference checks `/ws/*` before it
/// looks at which socket was asked for). The browser sends the token as `?token=`; as with
/// `URLSearchParams.get`, the first one counts. With authentication switched off in the settings every
/// upgrade is allowed, as in the reference's `isWsUpgradeAuthorized`.
async fn ws_guard(
    axum::extract::State(s): axum::extract::State<Server>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path();
    if path.starts_with("/ws/") && path != "/ws/health" {
        if !api::ws_authorized(&s, req.uri().query()).await {
            return (axum::http::StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
        }
    }
    next.run(req).await
}

/// The probe's socket is answered with a close frame, as the reference does for a socket type it has
/// no handler for (`ws.close(1008, "unknown socket type")`): a bare drop reads as 1006 to a client.
async fn health_socket(mut socket: axum::extract::ws::WebSocket) {
    use axum::extract::ws::{CloseFrame, Message};
    let _ = socket
        .send(Message::Close(Some(CloseFrame { code: 1008, reason: "unknown socket type".into() })))
        .await;
}

fn is_minimal_path_disabled(path: &str) -> bool {
    use regex::Regex;
    use std::sync::LazyLock;
    static WS_ALLOWED_FIXED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/ws/(health|global)/?$").unwrap());
    static WS_ALLOWED_CHAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/ws/project/[^/]+/chat(?:/|$)").unwrap());
    static ROOT_BLOCKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/(proxy|s)(/|$)").unwrap());
    static API_BLOCKED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^/api/(db|db-tools-mcp|tab-tools-mcp|sessions-mcp|design-mcp|design-preview|design-shares|system|extensions|schedules|jira|ppmbot|group-chat|remote-desktop|android|lsp|preview|html-preview|share-host|tunnels|logs)(/|$)").unwrap()
    });
    static SETTINGS_BLOCKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/api/settings/(design|clawbot)(/|$)").unwrap());
    static PROJECT_BLOCKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/api/project/[^/]+/(git|lsp|designs)(/|$)").unwrap());

    if path.starts_with("/ws/") {
        return !WS_ALLOWED_FIXED.is_match(path) && !WS_ALLOWED_CHAT.is_match(path);
    }
    ROOT_BLOCKED.is_match(path)
        || API_BLOCKED.is_match(path)
        || SETTINGS_BLOCKED.is_match(path)
        || PROJECT_BLOCKED.is_match(path)
}

async fn minimal_mode_guard(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if is_minimal_path_disabled(req.uri().path()) {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "Unavailable in minimal mode. Restart PPM without --minimal to enable this feature."})),
        )
            .into_response();
    }
    next.run(req).await
}

#[cfg(all(test, unix))]
fn raise_test_nofile_limit() {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    let cur = getrlimit(Resource::Nofile);
    // macOS defaults soft RLIMIT_NOFILE to 256 (while maximum is RLIM_INFINITY, which macOS
    // rejects if passed verbatim to setrlimit). Cap at 8192 (below macOS OPEN_MAX = 10240) so
    // parallel `cargo test` never hits EMFILE at the default shell ulimit.
    let desired = match cur.maximum {
        Some(max) => max.min(8192),
        None => 8192,
    };
    if cur.current.is_some_and(|c| c < desired) {
        let _ = setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(desired),
                maximum: cur.maximum,
            },
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
#[used]
#[link_section = "__DATA,__mod_init_func"]
static RAISE_NOFILE_BEFORE_TESTS: extern "C" fn() = {
    extern "C" fn init() {
        raise_test_nofile_limit();
    }
    init
};

#[cfg(all(test, target_os = "linux"))]
#[used]
#[link_section = ".init_array"]
static RAISE_NOFILE_BEFORE_TESTS: extern "C" fn() = {
    extern "C" fn init() {
        raise_test_nofile_limit();
    }
    init
};

/// Builds an offline in-process [`Server`] bound to `home`/`db_file` for CLI direct-fallback
/// requests (`cli::direct`), without starting listeners, background threads, or endpoint files.
pub(crate) fn open_offline_server(
    home: &std::path::Path,
    db_file: &str,
) -> Result<(Server, String), String> {
    storage::platform_win::create_private_dir_all(home).map_err(|e| e.to_string())?;
    let db = storage::open_db_file(home, db_file, None).map_err(|e| e.to_string())?;
    let db_anchor = std::sync::Arc::new(std::sync::Mutex::new(db.detach()));
    let db_id =
        platform::file_identity_from_path(&home.join(db_file)).map_err(|e| e.to_string())?;
    let user_home = platform::user_home_dir().unwrap_or_else(|| home.to_path_buf());
    let protected = std::sync::Arc::new(
        protected::Protected::new_for_db(home, &user_home, &home.join(db_file))
            .map_err(|e| e.to_string())?,
    );
    let mut tok_bytes = [0u8; 16];
    platform::fill_random_bytes(&mut tok_bytes).map_err(|e| e.to_string())?;
    let direct_token: String = tok_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let root = std::sync::Arc::new_cyclic(|weak| Server {
        network: network::NetworkState::with_port(0),
        schedules: Default::default(),
        group_runs: Default::default(),
        memory_install: Default::default(),
        team_outbound: Default::default(),
        weak: weak.clone(),
        journal_schedule: tokio::sync::watch::channel(()).0,
        journal_runs: Default::default(),
        headless: Default::default(),
        lsp_install: Default::default(),
        languages: Default::default(),
        extension_changes: Default::default(),
        collab_approvals: Default::default(),
        deferred: Default::default(),
        card_withdrawals: Default::default(),
        schedule_notice_limit: Default::default(),
        chat_approval_rules: Default::default(),
        task_write_limiter: Default::default(),
        task_unattended: Default::default(),
        shared_context: Default::default(),
        collab_unread: Default::default(),
        collab_waits: Default::default(),
        spawn_slots: Default::default(),
        collab_slots: Default::default(),
        collab_calls: Default::default(),
        collab_send_guards: Default::default(),
        suggestions: Default::default(),
        sessions_tokens: Default::default(),
        tab_tokens: Default::default(),
        chat_cli_tokens: Default::default(),
        references: tab_tools::references::Pool::for_home(&home),
        assistant_tokens: Default::default(),
        assistant_provenance: Default::default(),
        assistant_approvals: Default::default(),
        paper_holds: Default::default(),
        full_mode: Default::default(),
        sent_file_grants: Default::default(),
        assistant_saves: Default::default(),
        rules_guard: Default::default(),
        design_checks: Default::default(),
        db_approvals: Default::default(),
        account_oauth: Default::default(),
        account_codex: Default::default(),
        codex_models: Default::default(),
        account_retries: Default::default(),
        db_tokens: Default::default(),
        spec_tokens: Default::default(),
        spec_runs: Default::default(),
        spec_schedulers: Default::default(),
        spec_holds: Default::default(),
        ext_tokens: Default::default(),
        extensions: Default::default(),
        extension_browser: Default::default(),
        ext_bridge: Default::default(),
        presence: Default::default(),
        notify_budget: Default::default(),
        unread_order: Default::default(),
        memory_host: Default::default(),
        memory_waits: memory_guard::waits::MemoryWaits::for_home(home),
        memory_heavy_gate: Default::default(),
        spawn_tracker: Default::default(),
        protected,
        discards: Default::default(),
        db_id,
        _db_anchor: db_anchor,
        terminals: Default::default(),
        chats: Default::default(),
        devices: Default::default(),
        usage: Default::default(),
        players: Default::default(),
        previews: Default::default(),
        design_previews: Default::default(),
        design_shot_gate: Default::default(),
        design_comments: Default::default(),
        uploads: Default::default(),
        impexp_jobs: Default::default(),
        table_opens: Default::default(),
        share_limits: Default::default(),
        downloads: Default::default(),
        indexes: Default::default(),
        watches: Default::default(),
        leases: Default::default(),
        vault: Default::default(),
        proxy: Default::default(),
        web_browser: Default::default(),
        jira: Default::default(),
        android: Default::default(),
        speech: Default::default(),
        remote_desktop: Default::default(),
        home: home.to_path_buf().into(),
        web_dist: std::path::PathBuf::from("dist/web").into(),
        token: api::LiveToken::new(direct_token.clone()),
        events: tokio::sync::broadcast::channel(16).0,
        minimal_mode: false,
        instance_id: "cli-direct".into(),
        db_file: db_file.to_owned().into(),
        port: 0,
    });
    let server = (*root).clone();
    server.assistant_provenance.install_live(server.clone());
    Ok((server, direct_token))
}

/// The background loops that keep each provider's quota warm (TS `startProviderUsagePolling`).
pub(crate) fn spawn_usage_pollers(root: &Server) {
    tokio::spawn(accounts::poll_managed_usage(root.clone()));
    tokio::spawn(antigravity::usage::poll(
        root.clone(),
        antigravity::usage::POLL_INTERVAL,
    ));
    tokio::spawn(accounts::codex_usage_cache::poll(
        root.clone(),
        accounts::codex_usage_cache::POLL_INTERVAL,
    ));
}

#[cfg(test)]
pub(crate) fn test_server(home: impl AsRef<std::path::Path>) -> Server {
    #[cfg(unix)]
    raise_test_nofile_limit();
    let home = home.as_ref().to_path_buf();
    std::fs::create_dir_all(&home).expect("create test home");
    let db = storage::open(&home).expect("open test db");
    let db_anchor = std::sync::Arc::new(std::sync::Mutex::new(db.detach()));
    let db_id = platform::file_identity_from_path(&home.join("ppm-rs.db")).expect("stat test db");
    let protected = std::sync::Arc::new(protected::Protected::new(&home, &home).expect("protected"));
    let root = std::sync::Arc::new_cyclic(|weak| Server {
        network: network::NetworkState::with_port(0),
        schedules: Default::default(),
        group_runs: Default::default(),
        memory_install: Default::default(),
        memory_host: Default::default(),
        team_outbound: Default::default(),
        weak: weak.clone(),
        journal_schedule: tokio::sync::watch::channel(()).0,
        journal_runs: Default::default(),
        headless: Default::default(),
        lsp_install: Default::default(),
        languages: Default::default(),
        extension_changes: Default::default(),
        collab_approvals: Default::default(),
        deferred: Default::default(),
        card_withdrawals: Default::default(),
        schedule_notice_limit: Default::default(),
        chat_approval_rules: Default::default(),
        task_write_limiter: Default::default(),
        task_unattended: Default::default(),
        shared_context: Default::default(),
        collab_unread: Default::default(),
        collab_waits: Default::default(),
        spawn_slots: Default::default(),
        collab_slots: Default::default(),
        collab_calls: Default::default(),
        collab_send_guards: Default::default(),
        suggestions: Default::default(),
        sessions_tokens: Default::default(),
        tab_tokens: Default::default(),
        chat_cli_tokens: Default::default(),
        references: tab_tools::references::Pool::for_home(&home),
        assistant_tokens: Default::default(),
        assistant_provenance: Default::default(),
        assistant_approvals: Default::default(),
        paper_holds: Default::default(),
        full_mode: Default::default(),
        sent_file_grants: Default::default(),
        assistant_saves: Default::default(),
        rules_guard: Default::default(),
        design_checks: Default::default(),
        db_approvals: Default::default(),
        account_oauth: Default::default(),
        account_codex: Default::default(),
        codex_models: Default::default(),
        account_retries: Default::default(),
        db_tokens: Default::default(),
        spec_tokens: Default::default(),
        spec_runs: Default::default(),
        spec_schedulers: Default::default(),
        spec_holds: Default::default(),
        ext_tokens: Default::default(),
        extensions: Default::default(),
        extension_browser: Default::default(),
        ext_bridge: Default::default(),
        presence: Default::default(),
        notify_budget: Default::default(),
        unread_order: Default::default(),
        memory_waits: memory_guard::waits::MemoryWaits::for_home(&home),
        memory_heavy_gate: Default::default(),
        spawn_tracker: Default::default(),
        protected,
        discards: Default::default(),
        db_id,
        _db_anchor: db_anchor,
        terminals: Default::default(),
        chats: Default::default(),
        devices: Default::default(),
        usage: Default::default(),
        players: Default::default(),
        previews: Default::default(),
        design_previews: Default::default(),
        design_shot_gate: Default::default(),
        design_comments: Default::default(),
        uploads: Default::default(),
        impexp_jobs: Default::default(),
        table_opens: Default::default(),
        share_limits: Default::default(),
        downloads: Default::default(),
        indexes: Default::default(),
        watches: Default::default(),
        leases: Default::default(),
        vault: Default::default(),
        proxy: Default::default(),
        web_browser: Default::default(),
        jira: Default::default(),
        android: Default::default(),
        speech: Default::default(),
        remote_desktop: Default::default(),
        home: home.into(),
        web_dist: std::path::PathBuf::from("dist/web").into(),
        token: api::LiveToken::new("test-token".into()),
        events: tokio::sync::broadcast::channel(128).0,
        minimal_mode: false,
        instance_id: "test-instance".into(),
        db_file: "ppm-rs.db".into(),
        port: 0,
    });
    let server = (*root).clone();
    server.assistant_provenance.install_live(server.clone());
    server
}

#[cfg(test)]
mod router_fallback_tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::{header, HeaderMap, Method, Request, StatusCode},
    };
    use tower::ServiceExt;

    fn fixture_app() -> (tempfile::TempDir, Server, Router) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let dist = dir.path().join("web");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::create_dir_all(dist.join("design-share-page")).unwrap();
        std::fs::write(dist.join("index.html"), "<!doctype html><div id=root></div>").unwrap();
        std::fs::write(dist.join("assets/chunk-abc.js"), "console.log(1);").unwrap();
        std::fs::write(dist.join("assets/chunk-abc.js.br"), b"BR-CHUNK").unwrap();
        std::fs::write(dist.join("sw.js"), "self.skipWaiting();").unwrap();
        std::fs::write(dist.join("design-share-page/index.html"), "GUEST-SHELL").unwrap();

        let mut server = test_server(&home);
        let demo_path = dir.path().join("demo");
        std::fs::create_dir_all(&demo_path).unwrap();
        {
            let conn = server._db_anchor.lock().unwrap();
            conn.execute(
                "INSERT INTO projects(name, path, sort_order) VALUES('demo', ?1, 0)",
                [demo_path.to_str().unwrap()],
            )
            .unwrap();
        }
        server.web_dist = dist.into();
        let app = build_app(server.clone(), "test-instance".into(), false);
        (dir, server, app)
    }

    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        extra: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let res = app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn unknown_api_and_wrong_methods_match_hono_auth_and_fallbacks() {
        let (_dir, server, app) = fixture_app();
        let auth = [("Authorization", "Bearer test-token")];

        // Unknown /api paths: 401 unauth, OPTIONS -> 204 CORS, authed GET/HEAD -> app shell (or 404 for subresource), other -> 404 Not Found.
        for path in ["/api", "/api/", "/api/no-such-route", "/api/project/demo/no-such-route"] {
            let (st, hdrs, _) = send(&app, Method::OPTIONS, path, &[]).await;
            assert_eq!(st, StatusCode::NO_CONTENT, "OPTIONS {path}");
            assert_eq!(hdrs[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");

            for m in [Method::GET, Method::HEAD, Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
                let (st, hdrs, _) = send(&app, m.clone(), path, &[]).await;
                assert_eq!(st, StatusCode::UNAUTHORIZED, "unauth {m} {path}");
                assert_eq!(hdrs[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
            }

            let (st, hdrs, body) = send(&app, Method::GET, path, &auth).await;
            assert_eq!(st, StatusCode::OK, "authed GET {path}");
            assert_eq!(hdrs[header::CONTENT_TYPE], "text/html; charset=UTF-8");
            assert_eq!(hdrs[header::CACHE_CONTROL], "no-cache");
            assert!(body.contains("<div id=root>"));

            let (st, hdrs, body) = send(&app, Method::HEAD, path, &auth).await;
            assert_eq!(st, StatusCode::OK, "authed HEAD {path}");
            assert_eq!(hdrs[header::CONTENT_TYPE], "text/html; charset=UTF-8");
            assert!(body.is_empty(), "HEAD body must be empty for {path}");

            let (st, _, body) = send(&app, Method::GET, path, &[auth[0], ("Sec-Fetch-Dest", "script")]).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "authed subresource GET {path}");
            assert_eq!(body, "Not found");

            for m in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
                let (st, hdrs, body) = send(&app, m.clone(), path, &auth).await;
                assert_eq!(st, StatusCode::NOT_FOUND, "authed {m} {path}");
                assert_eq!(hdrs[header::CONTENT_TYPE], "text/plain; charset=UTF-8");
                assert_eq!(body, "404 Not Found");
            }
        }

        // Wrong method on mounted protected routes (including Router::layer sub-routers): 401 unauth, Hono fallback authed, NEVER 405.
        for (m, path, authed_status) in [
            (Method::DELETE, "/api/projects", StatusCode::NOT_FOUND),
            (Method::GET, "/api/chat/sessions/read", StatusCode::OK),
            (Method::HEAD, "/api/chat/sessions/read", StatusCode::OK),
            (Method::GET, "/api/loopback/callback", StatusCode::OK),
            (Method::DELETE, "/api/schedules", StatusCode::NOT_FOUND),
            (Method::GET, "/api/speech/test", StatusCode::OK),
            (Method::GET, "/api/settings/device-name", StatusCode::OK),
            (Method::GET, "/api/project/demo/designs/systems/y/showcase", StatusCode::OK),
            (Method::GET, "/api/project/missing-proj/designs/systems/y/showcase", StatusCode::NOT_FOUND),
            (Method::HEAD, "/api/logs/unknown", StatusCode::OK),
            (Method::HEAD, "/api/upgrade/unknown", StatusCode::OK),
            (Method::HEAD, "/api/debug/crash", StatusCode::OK),
        ] {
            let (st, hdrs, _) = send(&app, m.clone(), path, &[]).await;
            assert_eq!(st, StatusCode::UNAUTHORIZED, "unauth {m} {path}");
            assert!(hdrs.get(header::ALLOW).is_none(), "no spurious Allow on unauth {m} {path}");
            let (st, hdrs, body) = send(&app, m.clone(), path, &auth).await;
            assert_eq!(st, authed_status, "authed {m} {path}");
            assert!(hdrs.get(header::ALLOW).is_none(), "no spurious Allow on authed {m} {path}");
            if m == Method::HEAD {
                assert!(body.is_empty(), "HEAD body must be empty for {path}");
            }
        }

        // Unregistered project & __assistant__ outside /chat return JSON 404 before static fallback.
        for path in [
            "/api/project/missing-proj/no-such-route",
            "/api/project/__assistant__/no-such-route",
        ] {
            let (st, hdrs, body) = send(&app, Method::GET, path, &auth).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "GET {path}");
            assert_eq!(hdrs[header::CONTENT_TYPE], "application/json");
            assert!(body.contains("Project not found:"));
            let (st, _, body) = send(&app, Method::HEAD, path, &auth).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "HEAD {path}");
            assert!(body.is_empty());
        }
        let (st, _, _) = send(&app, Method::GET, "/api/project/__assistant__/chat/no-such-route", &auth).await;
        assert_eq!(st, StatusCode::OK);

        // Public /api/* wrong methods: /api/health is auth-exempt; /api/info & callbacks fall through to auth.
        let (st, _, body) = send(&app, Method::POST, "/api/health", &[]).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body, "404 Not Found");

        for path in [
            "/api/info",
            "/api/mcp-auth/callback",
            "/api/design-preview/content/tok/a.html",
            "/api/html-preview/content/tok/a.html",
        ] {
            let expected_acao = if path.starts_with("/api/design-preview/content/") { "null" } else { "*" };
            let (st, hdrs, _) = send(&app, Method::POST, path, &[]).await;
            assert_eq!(st, StatusCode::UNAUTHORIZED, "unauth POST {path}");
            assert_eq!(hdrs[header::ACCESS_CONTROL_ALLOW_ORIGIN], expected_acao, "unauth ACAO {path}");
            let (st, hdrs, body) = send(&app, Method::POST, path, &auth).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "authed POST {path}");
            assert_eq!(hdrs[header::ACCESS_CONTROL_ALLOW_ORIGIN], expected_acao, "authed ACAO {path}");
            assert_eq!(body, "404 Not Found");
        }

        // /api/cli/* keeps Access-Control-Allow-Origin: null on auth failures and fallthroughs.
        let (st, hdrs, _) = send(&app, Method::POST, "/api/cli/hello", &[]).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(hdrs[header::ACCESS_CONTROL_ALLOW_ORIGIN], "null");
        let (st, hdrs, body) = send(&app, Method::HEAD, "/api/cli/unknown", &auth).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hdrs[header::ACCESS_CONTROL_ALLOW_ORIGIN], "null");
        assert!(body.is_empty());

        // Intentional 405 on HEAD grid-export and MCP endpoints is preserved; POST grid-export falls through to 404.
        let (st, hdrs, body) = send(&app, Method::HEAD, "/api/db/grid-export/nope", &auth).await;
        assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(hdrs[header::ALLOW], "GET");
        assert!(body.is_empty());
        let (st, hdrs, body) = send(&app, Method::POST, "/api/db/grid-export/nope", &auth).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert!(hdrs.get(header::ALLOW).is_none());
        assert_eq!(body, "404 Not Found");

        let tab_token = server.tab_tokens.mint("session-fallback-test");
        let tab_auth = format!("Bearer {tab_token}");
        let (st, hdrs, _) = send(
            &app,
            Method::PUT,
            "/api/tab-tools-mcp",
            &[("Authorization", tab_auth.as_str())],
        )
        .await;
        assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(hdrs[header::ALLOW], "POST, DELETE");
    }

    #[tokio::test]
    async fn design_share_and_static_fallbacks_preserve_isolation_and_white_screen_rules() {
        let (_dir, _server, app) = fixture_app();

        // /s/* stays outside CORS and always returns invalid page (404, INVALID_PAGE_CSP, no ACAO) for unknown paths and wrong methods.
        for (m, path) in [
            (Method::GET, "/s"),
            (Method::HEAD, "/s"),
            (Method::OPTIONS, "/s"),
            (Method::GET, "/s/"),
            (Method::POST, "/s/"),
            (Method::GET, "/s/unknown"),
            (Method::HEAD, "/s/unknown"),
            (Method::OPTIONS, "/s/unknown"),
            (Method::POST, "/s/unknown"),
            (Method::GET, "/s/unknown/extra"),
            (Method::OPTIONS, "/s/unknown/info"),
            (Method::POST, "/s/unknown/info"),
            (Method::OPTIONS, "/s/unknown/f/a.js"),
            (Method::POST, "/s/unknown/f/a.js"),
            (Method::DELETE, "/s/unknown/comments"),
            (Method::HEAD, "/s/unknown/comments/123"),
        ] {
            let (st, hdrs, body) = send(&app, m.clone(), path, &[]).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{m} {path}");
            assert!(hdrs.get(header::ALLOW).is_none(), "no spurious Allow on {m} {path}");
            assert!(hdrs.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(), "no ACAO on {m} {path}");
            assert!(hdrs.get("content-security-policy").is_some(), "CSP required on {m} {path}");
            assert_eq!(hdrs["cache-control"], "no-store");
            assert_eq!(hdrs["referrer-policy"], "no-referrer");
            assert_eq!(hdrs["x-robots-tag"], "noindex, nofollow");
            assert_eq!(hdrs["x-content-type-options"], "nosniff");
            if m == Method::HEAD {
                assert!(body.is_empty(), "HEAD body must be empty for {path}");
            } else {
                assert!(body.contains("<!doctype html>") || body.contains("<html"), "invalid page html on {m} {path}");
            }
        }

        // Missing /assets/ and /monacoeditorwork/ never return HTML, even for document navigations.
        for path in ["/assets/missing-chunk.js", "/assets/", "/monacoeditorwork/editor.worker.js"] {
            let (st, hdrs, body) = send(&app, Method::GET, path, &[("Sec-Fetch-Dest", "document")]).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "GET {path}");
            assert_eq!(hdrs[header::CONTENT_TYPE], "text/plain; charset=UTF-8");
            assert_eq!(body, "Not found");

            let (st, _, body) = send(&app, Method::HEAD, path, &[]).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "HEAD {path}");
            assert!(body.is_empty());

            let (st, _, _) = send(&app, Method::OPTIONS, path, &[]).await;
            assert_eq!(st, StatusCode::NO_CONTENT, "OPTIONS {path}");

            let (st, _, body) = send(&app, Method::POST, path, &[]).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "POST {path}");
            assert_eq!(body, "404 Not Found");
        }

        // Project route ending in `.js`: HTML shell on document/empty/absent, 404 on subresource, 204 on OPTIONS, 404 Not Found on POST.
        let js_route = "/project/demo/editor/src/main.js";
        for dest in [None, Some("document"), Some("empty")] {
            let extra: Vec<(&str, &str)> = dest.into_iter().map(|d| ("Sec-Fetch-Dest", d)).collect();
            let (st, hdrs, body) = send(&app, Method::GET, js_route, &extra).await;
            assert_eq!(st, StatusCode::OK, "GET {js_route} dest={dest:?}");
            assert_eq!(hdrs[header::CONTENT_TYPE], "text/html; charset=UTF-8");
            assert!(body.contains("<div id=root>"));
        }
        for dest in ["script", "style", "worker", "font", "image", "serviceworker"] {
            let (st, _, body) = send(&app, Method::GET, js_route, &[("Sec-Fetch-Dest", dest)]).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "GET {js_route} dest={dest}");
            assert_eq!(body, "Not found");
        }
        let (st, _, body) = send(&app, Method::HEAD, js_route, &[("Sec-Fetch-Dest", "document")]).await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.is_empty());
        let (st, _, _) = send(&app, Method::OPTIONS, js_route, &[]).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (st, _, body) = send(&app, Method::POST, js_route, &[]).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body, "404 Not Found");

        // Existing asset + POST must be 404 Not Found (never 405 from ServeDir).
        let (st, hdrs, body) = send(&app, Method::GET, "/assets/chunk-abc.js", &[("Accept-Encoding", "br")]).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hdrs[header::CONTENT_ENCODING], "br");
        assert_eq!(hdrs[header::CACHE_CONTROL], "public, max-age=31536000, immutable");
        assert_eq!(body, "BR-CHUNK");
        let (st, _, body) = send(&app, Method::POST, "/assets/chunk-abc.js", &[]).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body, "404 Not Found");

        // Direct access to design-share-page blocked.
        let (st, _, body) = send(&app, Method::GET, "/design-share-page/index.html", &[]).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body, "Not found");
    }

    async fn send_body(
        app: &Router,
        method: Method,
        uri: &str,
        content_type: Option<&str>,
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("Authorization", "Bearer test-token");
        if let Some(content_type) = content_type {
            req = req.header(header::CONTENT_TYPE, content_type);
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// POSTs `prefix` then `extra` bytes of filler as a stream (no length known up front, as a chunked upload sends it).
    async fn post_stream(app: &Router, uri: &str, content_type: &str, prefix: &'static str, extra: usize) -> StatusCode {
        const MIB: usize = 1024 * 1024;
        let filler = axum::body::Bytes::from(vec![b'x'; MIB]);
        let mut chunks = vec![Ok::<_, std::io::Error>(axum::body::Bytes::from_static(prefix.as_bytes()))];
        chunks.extend((0..extra / MIB).map(|_| Ok(filler.clone())));
        chunks.push(Ok(filler.slice(..extra % MIB)));
        let req = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("Authorization", "Bearer test-token")
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from_stream(futures_util::stream::iter(chunks)))
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    /// Victor L7: chat send, chat upload and the project image had no body limit at all. They take Bun.serve's 128 MiB
    /// as every other route does, and a body over it is a 413.
    #[tokio::test]
    async fn chat_send_upload_and_project_image_refuse_a_body_over_128_mib() {
        let (_dir, _server, app) = fixture_app();
        let over = 128 * 1024 * 1024 + 1;
        let part = |name: &str| format!("--b\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"a.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n");
        let upload: &'static str = Box::leak(part("files").into_boxed_str());
        // A field that is not the image is skipped, not size-checked by the handler: only the body limit stops it.
        let other: &'static str = Box::leak(part("other").into_boxed_str());
        let cases = [
            ("/api/project/demo/chat/sessions/x/messages", "application/json", ""),
            ("/api/project/demo/chat/upload", "multipart/form-data; boundary=b", upload),
            ("/api/project/demo/chat/upload", "application/x-www-form-urlencoded", ""),
            ("/api/projects/demo/image", "multipart/form-data; boundary=b", other),
        ];
        for (uri, kind, prefix) in cases {
            assert_eq!(post_stream(&app, uri, kind, prefix, over).await, StatusCode::PAYLOAD_TOO_LARGE, "{uri} {kind}");
            assert_ne!(post_stream(&app, uri, kind, prefix, 16).await, StatusCode::PAYLOAD_TOO_LARGE, "{uri} {kind} small");
        }
    }

    #[tokio::test]
    async fn a_delete_with_no_usable_body_answers_as_the_reference_does() {
        let (_dir, _server, app) = fixture_app();
        let json = Some("application/json");
        // /api/fs/delete and /rmdir read the body with `.catch(() => ({}))`: any body that is not
        // JSON means no path, which is a 400, never the extractor's 415.
        for route in ["/api/fs/delete", "/api/fs/rmdir"] {
            for (content_type, body) in [(None, ""), (json, ""), (json, "{nope"), (Some("text/plain"), "path=/x"), (json, "{}"), (json, "[1]")] {
                let (status, _, text) = send_body(&app, Method::DELETE, route, content_type, body).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{route} {content_type:?} {body:?}");
                assert_eq!(text, r#"{"ok":false,"error":"path is required"}"#, "{route} {content_type:?} {body:?}");
            }
        }
        // The project route has no catch: Bun's own parse error reaches the generic handler, a 500.
        let route = "/api/project/demo/files/delete";
        for (content_type, body, status, error) in [
            (None, "", 500, "JSON Parse error: Unexpected EOF"),
            (json, "", 500, "JSON Parse error: Unexpected EOF"),
            (json, "{nope", 500, "JSON Parse error: Expected '}'"),
            (json, r#"{"path":"#, 500, "JSON Parse error: Unexpected EOF"),
            (Some("text/plain"), "path=/x", 500, "JSON Parse error: Unexpected identifier \\\"path\\\""),
            (json, "{}", 400, "Missing required field: path"),
            (json, r#"{"path":""}"#, 400, "Missing required field: path"),
        ] {
            let (got, _, text) = send_body(&app, Method::DELETE, route, content_type, body).await;
            assert_eq!(got.as_u16(), status, "{content_type:?} {body:?}");
            assert_eq!(text, format!(r#"{{"ok":false,"error":"{error}"}}"#), "{content_type:?} {body:?}");
        }
        // The project is resolved before the body is read, as the reference's middleware does.
        let (status, _, text) = send_body(&app, Method::DELETE, "/api/project/nope/files/delete", None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(text, r#"{"ok":false,"error":"Project not found: nope"}"#);
    }

    #[tokio::test]
    async fn patch_on_a_static_sibling_of_the_id_route_reaches_the_id_handler() {
        let (_dir, _server, app) = fixture_app();
        let json = Some("application/json");
        let siblings: [(&str, &[&str]); 4] = [
            ("/api/accounts/", &["active", "settings", "pick", "test-raw-token", "export", "import", "test-export", "usage"]),
            ("/api/codex-accounts/", &["export", "import", "strategy", "usage", "pick", "api-key", "browser-login", "device-login"]),
            ("/api/extensions/", &["install", "dev-link", "contributions", "commands/execute"]),
            ("/api/projects/", &["suggest-dirs", "last-clone-dir"]),
        ];
        for (prefix, names) in siblings {
            for name in names {
                let uri = format!("{prefix}{name}");
                let (status, _, text) = send_body(&app, Method::PATCH, &uri, json, "{}").await;
                // The same answer as an id nobody has: the handler ran, the router did not refuse.
                let (other, _, other_text) = send_body(&app, Method::PATCH, &format!("{prefix}9371"), json, "{}").await;
                assert_eq!(status, other, "PATCH {uri}: {text}");
                assert_ne!(text, "404 Not Found", "PATCH {uri}");
                // An answer that names the id names `name` where the other names 9371. Replacing every `name` in the
                // text is not enough on its own: an answer that only happens to contain the word ("label, status or
                // usageCaps required" for `usage`) would be rewritten into one neither handler gave.
                assert!(text == other_text || text.replace(name, "9371") == other_text, "PATCH {uri}: {text} / {other_text}");
            }
        }
        // The routes that were already PATCH keep their own handler.
        let (status, _, text) = send_body(&app, Method::PATCH, "/api/projects/reorder", json, "{}").await;
        assert_ne!((status, text.as_str()), (StatusCode::NOT_FOUND, "404 Not Found"));
    }

    #[tokio::test]
    async fn any_ws_path_without_the_token_is_refused_before_routing() {
        let (_dir, _server, app) = fixture_app();
        for uri in ["/ws/nope", "/ws/global", "/ws/project/demo/terminal/1", "/ws/nope?token=wrong", "/ws/nope/deeper"] {
            let (status, headers, text) = send(&app, Method::GET, uri, &[]).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
            assert!(headers[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/plain"), "{uri}");
            assert_eq!(text, "Unauthorized", "{uri}");
        }
        // With the token the path is routed on as before: an unknown one is the app shell.
        let (status, _, text) = send(&app, Method::GET, "/ws/nope?token=test-token", &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains("<div id=root>"));
        // The health probe is the one socket that needs no token.
        let (status, _, text) = send(&app, Method::GET, "/ws/health", &[]).await;
        assert_ne!(text, "Unauthorized");
        assert_ne!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_first_token_in_the_query_is_the_one_that_counts() {
        let (_dir, _server, app) = fixture_app();
        // URLSearchParams.get takes the first value; a map that keeps the last would flip both.
        let (status, _, text) = send(&app, Method::GET, "/ws/nope?token=test-token&token=wrong", &[]).await;
        assert_eq!(status, StatusCode::OK, "first token good: {text}");
        let (status, _, text) = send(&app, Method::GET, "/ws/nope?token=wrong&token=test-token", &[]).await;
        assert_eq!((status, text.as_str()), (StatusCode::UNAUTHORIZED, "Unauthorized"), "first token bad");
        let (status, _, _) = send(&app, Method::GET, "/ws/nope?x=1&token=test%2Dtoken", &[]).await;
        assert_eq!(status, StatusCode::OK, "a percent-encoded token is decoded");
    }

    #[tokio::test]
    async fn with_authentication_off_no_socket_path_needs_a_token() {
        let (_dir, server, app) = fixture_app();
        server
            ._db_anchor
            .lock()
            .unwrap()
            .execute("INSERT INTO settings(key,value) VALUES('auth','{\"enabled\":false}')", [])
            .unwrap();
        // An unknown path is routed on (the app shell), a known one reaches its own handler, which
        // refuses a plain request for want of an upgrade: neither is the guard's 401.
        let (status, _, text) = send(&app, Method::GET, "/ws/nope", &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains("<div id=root>"));
        for uri in ["/ws/global", "/ws/project/demo/terminal/1", "/ws/extensions"] {
            let (status, _, text) = send(&app, Method::GET, uri, &[]).await;
            assert_ne!(text, "Unauthorized", "{uri}");
            assert_ne!(status, StatusCode::UNAUTHORIZED, "{uri}");
        }
        // And back on: the same requests are refused again.
        server
            ._db_anchor
            .lock()
            .unwrap()
            .execute("UPDATE settings SET value='{\"enabled\":true}' WHERE key='auth'", [])
            .unwrap();
        let (status, _, _) = send(&app, Method::GET, "/ws/nope", &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn with_authentication_off_http_api_routes_and_password_checks_need_no_token() {
        let (_dir, server, app) = fixture_app();
        // With auth enabled (default), protected HTTP APIs and unmatched methods on public routes require auth.
        assert_eq!(send(&app, Method::GET, "/api/settings/proxy", &[]).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&app, Method::POST, "/api/info", &[]).await.0, StatusCode::UNAUTHORIZED);

        server
            ._db_anchor
            .lock()
            .unwrap()
            .execute("INSERT INTO settings(key,value) VALUES('auth','{\"enabled\":false}')", [])
            .unwrap();
        // Protected HTTP routes and public-route method fallbacks now allow unauthenticated requests.
        assert_eq!(send(&app, Method::GET, "/api/settings/proxy", &[]).await.0, StatusCode::OK);
        assert_eq!(send(&app, Method::POST, "/api/info", &[]).await.0, StatusCode::NOT_FOUND);

        // Password-gated routes skip the PPM password check when auth.enabled is false.
        let req = Request::builder()
            .method(Method::PUT)
            .uri("/api/settings/auth/password")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"password":"newpass1","confirm":"newpass1"}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Re-enabling auth restores 401 enforcement immediately.
        server
            ._db_anchor
            .lock()
            .unwrap()
            .execute("UPDATE settings SET value='{\"enabled\":true}' WHERE key='auth'", [])
            .unwrap();
        assert_eq!(send(&app, Method::GET, "/api/settings/proxy", &[]).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&app, Method::POST, "/api/info", &[]).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn password_lockout_is_shared_between_password_change_and_db_export() {
        let _guard = database::ppm_password::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        database::ppm_password::reset_for_tests();
        let (_dir, _server, app) = fixture_app();
        let auth = [("authorization", "Bearer test-token"), ("content-type", "application/json")];

        // 3 wrong guesses on PUT /api/settings/auth/password
        for _ in 0..3 {
            let req = Request::builder()
                .method(Method::PUT)
                .uri("/api/settings/auth/password")
                .header(auth[0].0, auth[0].1)
                .header(auth[1].0, auth[1].1)
                .body(Body::from(r#"{"current":"wrong","password":"abcd","confirm":"abcd"}"#))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }
        // 4th wrong guess on POST /api/db/connections/export -> 403
        let req4 = Request::builder()
            .method(Method::POST)
            .uri("/api/db/connections/export")
            .header(auth[0].0, auth[0].1)
            .header(auth[1].0, auth[1].1)
            .body(Body::from(r#"{"ppmPassword":"wrong"}"#))
            .unwrap();
        assert_eq!(app.clone().oneshot(req4).await.unwrap().status(), StatusCode::FORBIDDEN);
        // 5th wrong guess on POST /api/db/connections/export -> 429 (shared counter hits 5!)
        let req5 = Request::builder()
            .method(Method::POST)
            .uri("/api/db/connections/export")
            .header(auth[0].0, auth[0].1)
            .header(auth[1].0, auth[1].1)
            .body(Body::from(r#"{"ppmPassword":"wrong"}"#))
            .unwrap();
        assert_eq!(app.clone().oneshot(req5).await.unwrap().status(), StatusCode::TOO_MANY_REQUESTS);
        // Now even the RIGHT password on PUT /api/settings/auth/password is locked out with 429!
        let req6 = Request::builder()
            .method(Method::PUT)
            .uri("/api/settings/auth/password")
            .header(auth[0].0, auth[0].1)
            .header(auth[1].0, auth[1].1)
            .body(Body::from(r#"{"current":"test-token","password":"abcd","confirm":"abcd"}"#))
            .unwrap();
        assert_eq!(app.clone().oneshot(req6).await.unwrap().status(), StatusCode::TOO_MANY_REQUESTS);
        database::ppm_password::reset_for_tests();
    }

    /// The tool pass-through switch: off by default, flipped by its own route, which takes a boolean only and never
    /// answers the proxy key.
    #[tokio::test]
    async fn proxy_tool_passthrough_switch_is_off_by_default_and_flips_on_its_own_route() {
        let (_dir, _server, app) = fixture_app();
        let auth = ("authorization", "Bearer test-token");
        let (st, _, body) = send(&app, Method::GET, "/api/settings/proxy", &[auth]).await;
        assert_eq!(st, StatusCode::OK);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["data"]["oauthToolPassthrough"], false);
        let put = |body: &'static str| {
            Request::builder()
                .method(Method::PUT)
                .uri("/api/settings/proxy/oauth-tool-passthrough")
                .header(auth.0, auth.1)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap()
        };
        let resp = app.clone().oneshot(put(r#"{"enabled":true}"#)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap();
        let answered: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(answered["data"], serde_json::json!({"oauthToolPassthrough": true}), "the switch only, never the key");
        let (_, _, body) = send(&app, Method::GET, "/api/settings/proxy", &[auth]).await;
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["data"]["oauthToolPassthrough"], true);
        assert_eq!(app.clone().oneshot(put(r#"{"enabled":"yes"}"#)).await.unwrap().status(), StatusCode::BAD_REQUEST);
        assert_eq!(app.clone().oneshot(put(r#"{"enabled":false}"#)).await.unwrap().status(), StatusCode::OK);
        // A chat holding the user's token is refused, and the switch stays off: only the Assistant's card flips it.
        let mut from_chat = put(r#"{"enabled":true}"#);
        from_chat.headers_mut().insert("x-ppm-ai-chat", "1".parse().unwrap());
        assert_eq!(app.clone().oneshot(from_chat).await.unwrap().status(), StatusCode::FORBIDDEN);
        let (_, _, body) = send(&app, Method::GET, "/api/settings/proxy", &[auth]).await;
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["data"]["oauthToolPassthrough"], false);
    }

    #[tokio::test]
    async fn proxy_settings_and_logs_environment_reflect_live_tunnel_url() {
        let (_dir, server, app) = fixture_app();
        std::fs::write(
            server.home.join("status.json"),
            r#"{"shareUrl":"https://unit-live.trycloudflare.com"}"#,
        )
        .unwrap();
        let (st, _, body) = send(&app, Method::GET, "/api/settings/proxy", &[("authorization", "Bearer test-token")]).await;
        assert_eq!(st, StatusCode::OK);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["data"]["tunnelUrl"], "https://unit-live.trycloudflare.com");
        assert_eq!(parsed["data"]["proxyEndpoint"], "https://unit-live.trycloudflare.com/proxy/v1/messages");
        assert_eq!(parsed["data"]["openAiEndpoint"], "https://unit-live.trycloudflare.com/proxy/v1/chat/completions");

        let (st_env, _, body_env) = send(&app, Method::GET, "/api/logs/environment", &[("authorization", "Bearer test-token")]).await;
        assert_eq!(st_env, StatusCode::OK);
        let env_json: serde_json::Value = serde_json::from_str(&body_env).unwrap();
        let tunnel_row = env_json["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r[0] == "Tunnel")
            .unwrap();
        assert_eq!(tunnel_row[1], "quick tunnel");
    }

    /// A real HTTP/1.1 upgrade over TCP; the status line is what the browser's handshake sees.
    async fn handshake(addr: std::net::SocketAddr, uri: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = format!(
            "GET {uri} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        tcp.write_all(request.as_bytes()).await.unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0u8; 512];
        while !seen.windows(2).any(|w| w == b"\r\n") {
            let n = tcp.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed before a status line: {uri}");
            seen.extend_from_slice(&chunk[..n]);
        }
        String::from_utf8_lossy(&seen).lines().next().unwrap().to_owned()
    }

    #[tokio::test]
    async fn a_real_upgrade_is_decided_once_by_the_first_token_or_by_auth_being_off() {
        let (_dir, server, app) = fixture_app();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let sockets = ["/ws/project/demo/terminal/1", "/ws/project/demo/lsp", "/ws/project/demo/group/1", "/ws/global"];
        let upgraded = "HTTP/1.1 101 Switching Protocols";
        let refused = "HTTP/1.1 401 Unauthorized";
        for path in sockets {
            for (query, want) in [
                ("token=test-token", upgraded),
                // Both orders: the guard and the handler must read the same value.
                ("token=test-token&token=wrong", upgraded),
                ("token=wrong&token=test-token", refused),
                ("token=wrong", refused),
                ("", refused),
            ] {
                assert_eq!(handshake(addr, &format!("{path}?{query}")).await, want, "{path}?{query}");
            }
        }
        // Switched off, no token is needed and a wrong one does not matter, at the handler too.
        server
            ._db_anchor
            .lock()
            .unwrap()
            .execute("INSERT INTO settings(key,value) VALUES('auth','{\"enabled\":false}')", [])
            .unwrap();
        for path in sockets {
            for query in ["", "token=wrong", "token=wrong&token=test-token", "token=test-token&token=wrong"] {
                assert_eq!(handshake(addr, &format!("{path}?{query}")).await, upgraded, "auth off: {path}?{query}");
            }
        }
    }

    #[tokio::test]
    async fn an_unknown_project_is_a_404_before_the_body_of_a_delete_is_read() {
        let (_dir, _server, app) = fixture_app();
        // Past axum's own default body limit (2 MiB): an extractor running first would answer 413.
        let big = "x".repeat(3 * 1024 * 1024);
        let (status, _, text) = send_body(&app, Method::DELETE, "/api/project/nope/files/delete", Some("application/json"), &big).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(text, r#"{"ok":false,"error":"Project not found: nope"}"#);
        // A project that exists reads it, as the reference does (Bun's limit is 128 MiB), and answers for
        // a body that is not JSON; the engine quotes at most 200 characters of the word.
        let (status, _, text) = send_body(&app, Method::DELETE, "/api/project/demo/files/delete", Some("application/json"), &big).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(text, format!(r#"{{"ok":false,"error":"JSON Parse error: Unexpected identifier \"{}...\""}}"#, "x".repeat(200)));
    }

    #[tokio::test]
    async fn mcp_and_extension_callbacks_use_bound_server_port_3210() {
        let (_dir, mut server, _app) = fixture_app();
        server.port = 3210;
        assert_eq!(server.loopback_port(), 3210);

        let asst = assistant::mcp::Access::new(&server, "s-port-3210").expect("assistant mcp");
        assert_eq!(asst.config()["url"], "http://127.0.0.1:3210/api/assistant-mcp");
        let asst_cfg: serde_json::Value =
            asst.config_file().config().clone();
        assert_eq!(
            asst_cfg["mcpServers"]["ppm-assistant"]["url"],
            "http://127.0.0.1:3210/api/assistant-mcp"
        );

        let specs = specs::mcp::Access::new(&server, "demo", "s-port-3210", true).expect("specs mcp");
        let specs_cfg: serde_json::Value =
            specs.config_file().config().clone();
        assert_eq!(
            specs_cfg["mcpServers"]["ppm-specs"]["url"],
            "http://127.0.0.1:3210/api/specs-mcp"
        );
        assert_eq!(
            specs_cfg["mcpServers"]["ppm-sessions"]["url"],
            "http://127.0.0.1:3210/api/sessions-mcp"
        );
        // Claude's per-call MCP timeout must match the TS PPM, or the CLI's 60 s default drops a
        // long task_green/task_red/suite_check mid-run (2026-12-07, nesku).
        assert_eq!(specs_cfg["mcpServers"]["ppm-specs"]["timeout"], 1_800_000);
        assert_eq!(specs_cfg["mcpServers"]["ppm-sessions"]["timeout"], 7_320_000);

        let tabs = tab_tools::Access::new(&server, "s-port-3210").expect("tab tools mcp");
        let tabs_cfg: serde_json::Value =
            tabs.config_file().unwrap().config().clone();
        assert_eq!(
            tabs_cfg["mcpServers"]["ppm-tabs"]["url"],
            "http://127.0.0.1:3210/api/tab-tools-mcp"
        );
        // ppm/271: the browser's card waits inside the call (60 min), then the call works (45 s) + 2 min margin.
        assert_eq!(tabs_cfg["mcpServers"]["ppm-tabs"]["timeout"], 3_765_000);
        // Codex is given no tool that shows a card, so its calls keep a minute.
        let remote = tab_tools::Access::remote(&server, "s-port-3210");
        assert_eq!(remote.thread_config()["tool_timeout_sec"], 60);

        let ext = extensions::mcp::Access::new(&server, "s-port-3210", "demo", "chat")
            .expect("ext mcp");
        let ext_cfg: serde_json::Value =
            ext.config_file().config().clone();
        assert_eq!(
            ext_cfg["mcpServers"]["ppm-ext"]["url"],
            "http://127.0.0.1:3210/api/ext-mcp"
        );
        assert_eq!(ext_cfg["mcpServers"]["ppm-ext"]["timeout"], 630_000);

        // Seed an AI-accessible saved SQLite entry so `database::mcp::Access::offered` generates
        // its MCP config and we verify the callback URL hits 3210 too.
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS saved_sqlite(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL UNIQUE,path TEXT NOT NULL,group_name TEXT,color TEXT,readonly INTEGER NOT NULL,ai_access INTEGER NOT NULL,sort_order INTEGER NOT NULL,created_at TEXT DEFAULT CURRENT_TIMESTAMP,updated_at TEXT DEFAULT CURRENT_TIMESTAMP);
                 INSERT INTO saved_sqlite(name,path,readonly,ai_access,sort_order) VALUES('demo-db','/tmp/demo.db',1,1,0);",
            )
            .unwrap();
        }
        let dbm = database::mcp::Access::offered(&server, "demo", "s-port-3210")
            .await
            .expect("db mcp offered")
            .expect("db mcp enabled");
        let dbm_cfg: serde_json::Value =
            dbm.config_file().config().clone();
        assert_eq!(
            dbm_cfg["mcpServers"]["ppm-db"]["url"],
            "http://127.0.0.1:3210/api/db-tools-mcp"
        );
        assert_eq!(dbm_cfg["mcpServers"]["ppm-db"]["timeout"], 3_900_000);

        server
            ._db_anchor
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO session_designs(session_id,design_slug) VALUES('s-port-3210','demo-design')",
                [],
            )
            .unwrap();
        let des = design_mcp::Access::new(&server, "demo", "s-port-3210")
            .await
            .expect("design mcp");
        let des_cfg: serde_json::Value =
            des.config_file().config().clone();
        assert_eq!(
            des_cfg["mcpServers"]["ppm-design"]["url"],
            "http://127.0.0.1:3210/api/design-mcp"
        );
        assert_eq!(des_cfg["mcpServers"]["ppm-design"]["timeout"], 45_000);
    }

    #[test]
    fn instance_and_assistant_env_propagate_profile_instance_id_and_assistant_db() {
        let dir = tempfile::tempdir().unwrap();
        let (mut server, _direct_token) = open_offline_server(dir.path(), "ppm-rs.db").unwrap();
        // Offline server (port == 0): empty PPM_PROFILE and empty PPM_INSTANCE_ID
        assert_eq!(server.profile_name(), None);
        assert_eq!(
            server.instance_env(),
            [("PPM_PROFILE", String::new()), ("PPM_INSTANCE_ID", String::new())]
        );

        // Live server on default profile
        server.port = 8303;
        server.instance_id = "inst-abc123".into();
        assert_eq!(
            server.instance_env(),
            [
                ("PPM_PROFILE", String::new()),
                ("PPM_INSTANCE_ID", "inst-abc123".into()),
            ]
        );

        // Live server on named profile `dev`
        server.db_file = "ppm.dev.db".into();
        assert_eq!(server.profile_name(), Some("dev"));
        assert_eq!(
            server.instance_env(),
            [
                ("PPM_PROFILE", "dev".into()),
                ("PPM_INSTANCE_ID", "inst-abc123".into()),
            ]
        );

        // Assistant shell env adds PPM_HOME, PPM_RS_HOME, PPM_LIVE_HOME, PPM_ASSISTANT_DB
        let aenv: std::collections::HashMap<_, _> =
            server.chat_child_env("__assistant__").into_iter().collect();
        assert_eq!(aenv.get("PPM_AI_CHAT").map(String::as_str), Some("1"));
        assert_eq!(aenv.get("PPM_PROFILE").map(String::as_str), Some("dev"));
        assert_eq!(
            aenv.get("PPM_INSTANCE_ID").map(String::as_str),
            Some("inst-abc123")
        );
        let expected_home = dir.path().to_string_lossy().into_owned();
        let expected_db = dir.path().join("ppm.dev.db").to_string_lossy().into_owned();
        assert_eq!(aenv.get("PPM_HOME"), Some(&expected_home));
        assert_eq!(aenv.get("PPM_RS_HOME"), Some(&expected_home));
        assert_eq!(aenv.get("PPM_LIVE_HOME"), Some(&expected_home));
        assert_eq!(aenv.get("PPM_ASSISTANT_DB"), Some(&expected_db));

        // Regular project chat carries PPM_AI_CHAT + instance_env without PPM_ASSISTANT_DB
        let penv: std::collections::HashMap<_, _> =
            server.chat_child_env("demo").into_iter().collect();
        assert_eq!(penv.get("PPM_AI_CHAT").map(String::as_str), Some("1"));
        assert_eq!(penv.get("PPM_PROFILE").map(String::as_str), Some("dev"));
        assert_eq!(
            penv.get("PPM_INSTANCE_ID").map(String::as_str),
            Some("inst-abc123")
        );
        assert!(!penv.contains_key("PPM_ASSISTANT_DB"));
    }
}

/// The card-file viewer reads a registered copy by its id and nothing else: `GET /api/card-files/{id}` is the only way
/// in, it answers GET only, behind the login, for an id PPM registered; the file doors (`/api/fs/*`) keep refusing the
/// PPM folder, the copies under it included, on a default `.ppm-rs` home and on a custom one.
#[cfg(test)]
mod card_file_view_tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::{header, HeaderMap, Method, Request, StatusCode},
    };
    use tower::ServiceExt;

    const ID: &str = "0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210";

    fn register(home: &std::path::Path, id: &str, name: &str, mime: &str, bytes: &[u8]) {
        let dir = home.join("card-files");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.bin")), bytes).unwrap();
        let record = serde_json::json!({
            "id": id, "name": name, "size": bytes.len(), "kind": "other", "mime": mime, "sha256": "0".repeat(64),
            "projectPath": "/work", "createdAt": "2026-01-01T00:00:00.000Z",
        });
        std::fs::write(dir.join(format!("{id}.json")), record.to_string()).unwrap();
    }

    async fn call(app: &Router, method: Method, uri: &str, authed: bool) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(uri);
        if authed {
            req = req.header("Authorization", "Bearer test-token");
        }
        let res = app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        (status, headers, to_bytes(res.into_body(), 1024 * 1024).await.unwrap().to_vec())
    }

    #[tokio::test]
    async fn a_registered_copy_is_served_read_only_by_its_id_on_a_default_and_a_custom_home() {
        for name in [".ppm-rs", "custom-ppm-home"] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join(name);
            let server = test_server(&home);
            let app = build_app(server, "test-instance".into(), false);
            register(&home, ID, "report.md", "text/markdown", b"# report\n");
            // the copy Read used to place where the editor could not read it
            let view_copy = home.join("uploads/card-files").join(ID);
            std::fs::create_dir_all(&view_copy).unwrap();
            std::fs::write(view_copy.join("report.md"), b"# report\n").unwrap();

            // the viewer: info, then the bytes, as a read-only attachment that no browser runs as a page
            let (status, _, body) = call(&app, Method::GET, &format!("/api/card-files/{ID}/info"), true).await;
            assert_eq!(status, StatusCode::OK, "{name}: info");
            assert!(String::from_utf8_lossy(&body).contains("report.md"));
            let (status, headers, body) = call(&app, Method::GET, &format!("/api/card-files/{ID}"), true).await;
            assert_eq!((status, body.as_slice()), (StatusCode::OK, b"# report\n".as_slice()), "{name}: bytes");
            assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream", "{name}: text is never served as a page");
            assert!(headers[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("attachment"));
            assert_eq!(headers["x-content-type-options"], "nosniff");
            assert!(headers["content-security-policy"].to_str().unwrap().contains("sandbox"));

            // behind the login, and nothing can be written through it
            for uri in [format!("/api/card-files/{ID}"), format!("/api/card-files/{ID}/info")] {
                assert_eq!(call(&app, Method::GET, &uri, false).await.0, StatusCode::UNAUTHORIZED, "{name}: {uri} needs the login");
            }
            for method in [Method::PUT, Method::POST, Method::DELETE, Method::PATCH] {
                let (status, _, _) = call(&app, method.clone(), &format!("/api/card-files/{ID}"), true).await;
                assert!(!status.is_success(), "{name}: {method} on a card file must not succeed ({status})");
            }
            assert_eq!(std::fs::read(home.join("card-files").join(format!("{ID}.bin"))).unwrap(), b"# report\n");

            // an id that is not registered, and anything that is not an id, is refused
            assert_eq!(call(&app, Method::GET, &format!("/api/card-files/{OTHER}"), true).await.0, StatusCode::NOT_FOUND, "{name}: unregistered id");
            for bad in ["..%2Fppm-rs.db", "%2e%2e%2fppm-rs.db", "0123456789abcdef0123456789abcde", "0123456789ABCDEF0123456789ABCDEF", "0123456789abcdef0123456789abcdez", "..%5Cppm-rs.db", "card-files%2F0123456789abcdef0123456789abcdef.bin"] {
                let (status, _, body) = call(&app, Method::GET, &format!("/api/card-files/{bad}"), true).await;
                assert!(!status.is_success(), "{name}: {bad} must be refused ({status})");
                assert!(!String::from_utf8_lossy(&body).contains("# report"), "{name}: {bad} must not reach a copy");
            }

            // the file doors are unchanged: the PPM folder, its card files and their view copies stay refused
            for path in [home.join("card-files").join(format!("{ID}.bin")), view_copy.join("report.md"), home.join("ppm-rs.db")] {
                let uri = format!("/api/fs/read?path={}", path.to_string_lossy().replace('\\', "/"));
                let (status, _, body) = call(&app, Method::GET, &uri, true).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{name}: /api/fs/read of {} must stay denied", path.display());
                assert!(String::from_utf8_lossy(&body).contains("Access denied"));
            }
        }
    }
}


#[cfg(all(test, unix))]
mod shutdown_panic_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CHILD_HOME_ENV: &str = "PPM_TEST_P137_HOME";
    const CHILD_MODE_ENV: &str = "PPM_TEST_P137_MODE";

    #[test]
    #[ignore = "child process for shutdown_panic_tests"]
    fn shutdown_child() {
        let Some(home) = std::env::var_os(CHILD_HOME_ENV) else { return };
        let mode = std::env::var(CHILD_MODE_ENV).unwrap_or_default();
        let home = std::path::PathBuf::from(home);
        plog::use_records();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let res: storage::Result<()> = rt.block_on(async move {
            let server = test_server(&home);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let port = listener.local_addr()?.port();
            let endpoint_guard = ops::endpoint_file::publish_server_endpoint(
                &server.home,
                &ops::endpoint_file::PublishEndpointInfo {
                    port,
                    host: "127.0.0.1",
                    db_file: "ppm-rs.db",
                    version: ops::upgrade::VERSION,
                    instance_id: &server.instance_id,
                    hello_port: None,
                },
            )
            .ok();
            let app = Router::new().route("/health", get(|| async { "ok" }));
            let shutdown_signals = ShutdownSignals::install(&server.home);
            assistant::chat_control::install(server.clone());
            assistant::startup::start(server.clone()).expect("assistant startup");
            let _pty = server.terminals.create_marked(&home, home.clone()).expect("create test pty");
            if mode == "locked_with_block_on" || mode == "serve_err" {
                // Production had live PTY sessions (`terminal.sessions=22`) so `terminals.kill_all()`
                // yields on its 500ms grace sleep right after `record_clean_stop`, plus an in-flight
                // `spawn_blocking` task calling `Handle::current().block_on(sleep)` (like `specs::read::view`
                // or `org::rules::managed_file::update`).
                let (tx, rx) = tokio::sync::oneshot::channel();
                tokio::task::spawn_blocking(move || {
                    let _ = tx.send(());
                    tokio::runtime::Handle::current().block_on(async {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    });
                });
                let _ = rx.await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if mode == "serve_err" {
                assert!(
                    endpoint_guard.as_ref().and_then(|g| g.path()).is_some_and(|p| p.exists()),
                    "endpoint file must exist before listener error"
                );
            }
            println!("\nP137-READY");
            let _ = std::io::stdout().flush();
            let shutdown_net = server.network.clone();
            let shutdown_home = (*server.home).clone();
            if mode == "serve_err" {
                finish_serve_or_signal(
                    async { Err(std::io::Error::other("simulated listener error")) },
                    &server,
                    &shutdown_net,
                    &shutdown_home,
                    endpoint_guard,
                    None,
                    shutdown_signals,
                )
                .await
            } else {
                serve_until_shutdown(
                    listener,
                    app,
                    &server,
                    &shutdown_net,
                    &shutdown_home,
                    endpoint_guard,
                    None,
                    shutdown_signals,
                )
                .await
            }
        });
        res.unwrap();
    }

    fn spawn_child(home: &std::path::Path, mode: &str) -> std::process::Child {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "shutdown_panic_tests::shutdown_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_HOME_ENV, home)
            .env(CHILD_MODE_ENV, mode)
            .env("PPM_RS_HOME", home)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn shutdown child");
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).expect("read child stdout");
            assert!(n > 0, "child exited before printing P137-READY");
            if line.contains("P137-READY") {
                break;
            }
        }
        child
    }

    fn wait_child(child: &mut std::process::Child, timeout: Duration) -> (std::process::ExitStatus, String) {
        let mut stderr_pipe = child.stderr.take().unwrap();
        let stderr_reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr_pipe.read_to_string(&mut s);
            s
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(st) = child.try_wait().expect("try_wait child") {
                break st;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let st = child.wait().expect("wait killed child");
                let stderr = stderr_reader.join().unwrap_or_default();
                panic!("child timed out after {timeout:?} (status={st:?}):\n{stderr}");
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let stderr = stderr_reader.join().unwrap_or_default();
        (status, stderr)
    }

    fn read_run_log(home: &std::path::Path) -> Vec<assistant::restart_news::ServerRun> {
        let db = storage::open(home).expect("open db");
        let raw: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key='server_run_log'", [], |r| r.get(0))
            .ok();
        assistant::restart_news::parse_runs(raw.as_deref())
    }

    #[test]
    fn sigterm_with_locked_db_and_inflight_block_on_never_panics_and_marks_unclean() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = spawn_child(dir.path(), "locked_with_block_on");
        let pid = child.id();
        let endpoint = ops::endpoint_file::endpoint_file_path("ppm-rs.db", pid, dir.path());
        assert!(endpoint.exists(), "endpoint file should be published before SIGTERM");

        // Hold the SQLite write lock across the entire shutdown so `server_run_log` hits `database is locked`.
        let lock_conn = rusqlite::Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

        unsafe {
            assert_eq!(libc::kill(pid as libc::pid_t, libc::SIGTERM), 0);
        }

        let (status, stderr) = wait_child(&mut child, Duration::from_secs(15));
        lock_conn.execute_batch("COMMIT;").unwrap();
        drop(lock_conn);

        assert!(
            !stderr.contains("panicked"),
            "shutdown must never panic when server_run_log hits a locked DB:\n{stderr}"
        );
        assert!(
            status.success(),
            "shutdown must exit 0 even when server_run_log could not be saved (status={status:?}):\n{stderr}"
        );
        assert!(
            stderr.contains("could not save server_run_log: database is locked"),
            "expected WARN when server_run_log could not be saved:\n{stderr}"
        );
        assert!(!endpoint.exists(), "endpoint file must be removed on clean shutdown");

        // The run was left without stoppedAt, so the next start reads it as unclean (like TS).
        let runs = read_run_log(dir.path());
        assert_eq!(runs.len(), 1, "expected the initial run in server_run_log: {runs:?}");
        assert_eq!(runs[0].stopped_at, None, "locked write must leave stoppedAt unset");
        let next = assistant::restart_news::describe_start(
            runs[0].started_at + 10_000,
            ops::upgrade::VERSION,
            None,
            None,
            runs.last(),
            None,
        );
        assert_eq!(next["cleanStop"], serde_json::json!(false));
        assert_eq!(next["kind"], serde_json::json!("crash"));
    }

    #[test]
    fn sigterm_with_transient_db_write_lock_retries_via_busy_timeout_and_records_clean_stop() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = spawn_child(dir.path(), "transient_lock");
        let pid = child.id();
        let endpoint = ops::endpoint_file::endpoint_file_path("ppm-rs.db", pid, dir.path());
        assert!(endpoint.exists(), "endpoint file should be published before SIGTERM");

        // Hold the SQLite write lock briefly (300ms < 5000ms busy_timeout), then release it.
        let lock_conn = rusqlite::Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

        unsafe {
            assert_eq!(libc::kill(pid as libc::pid_t, libc::SIGTERM), 0);
        }
        std::thread::sleep(Duration::from_millis(300));
        lock_conn.execute_batch("COMMIT;").unwrap();
        drop(lock_conn);

        let (status, stderr) = wait_child(&mut child, Duration::from_secs(10));
        assert!(
            !stderr.contains("panicked"),
            "shutdown must never panic:\n{stderr}"
        );
        assert!(
            status.success(),
            "shutdown must exit 0 (status={status:?}):\n{stderr}"
        );
        assert!(!endpoint.exists(), "endpoint file must be removed on clean shutdown");

        let runs = read_run_log(dir.path());
        assert_eq!(runs.len(), 1, "expected one run in server_run_log: {runs:?}");
        assert!(
            runs[0].stopped_at.is_some(),
            "transient lock (< busy_timeout) must be retried so stoppedAt is saved: {runs:?}"
        );
        assert_eq!(runs[0].stop_trigger.as_deref(), Some("SIGTERM"));
        let next = assistant::restart_news::describe_start(
            runs[0].started_at + 10_000,
            ops::upgrade::VERSION,
            None,
            None,
            runs.last(),
            None,
        );
        assert_eq!(next["cleanStop"], serde_json::json!(true));
    }

    #[test]
    fn serve_error_exits_1_without_clean_stop_or_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = spawn_child(dir.path(), "serve_err");
        let pid = child.id();
        let endpoint = ops::endpoint_file::endpoint_file_path("ppm-rs.db", pid, dir.path());

        let (status, stderr) = wait_child(&mut child, Duration::from_secs(10));
        assert!(
            !stderr.contains("panicked"),
            "listener error teardown must never panic:\n{stderr}"
        );
        assert_eq!(
            status.code(),
            Some(1),
            "listener error must exit with code 1 (status={status:?}):\n{stderr}"
        );
        assert!(
            stderr.contains("simulated listener error"),
            "listener error should be logged:\n{stderr}"
        );
        assert!(!endpoint.exists(), "endpoint file must be removed during error teardown");

        // No stoppedAt written: next start must classify this exit as a crash, not a clean stop.
        let runs = read_run_log(dir.path());
        assert_eq!(runs.len(), 1, "expected one run in server_run_log: {runs:?}");
        assert_eq!(runs[0].stopped_at, None, "listener Err must not write stoppedAt");
        assert_eq!(runs[0].stop_trigger, None, "listener Err must not write stopTrigger");
        let next = assistant::restart_news::describe_start(
            runs[0].started_at + 10_000,
            ops::upgrade::VERSION,
            None,
            None,
            runs.last(),
            None,
        );
        assert_eq!(next["cleanStop"], serde_json::json!(false));
        assert_eq!(next["kind"], serde_json::json!("crash"));
    }
}

/// ppm/10: the server takes its port before it opens (and migrates) its database. A CLI that sees the port refused and
/// no endpoint file writes the database itself, so the other order leaves a window in which a starting server is
/// written under. A source test, because the order cannot be observed from a unit: the real binary would have to be
/// stopped mid-migration.
#[cfg(test)]
mod serve_order_tests {
    #[test]
    fn the_port_is_bound_before_the_database_is_opened() {
        let src = include_str!("main.rs");
        let bind = src.find("TcpListener::bind(bind_addr)").expect("the server binds its port");
        let open = src.find("storage::open_db_file(&home, &db_file, None)").expect("the server opens its database");
        assert!(bind < open, "bind (at {bind}) must come before the database is opened (at {open})");
    }
}
