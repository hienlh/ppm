//! What a paper may stand for, and the on-the-spot floor no paper ever opens.
use super::*;
use serde_json::json;

fn reset(grant: Option<&str>) -> Value {
    let mut v = json!({"action": "claude_limit_reset", "accountId": "a-1"});
    if let Some(g) = grant {
        v["grantId"] = json!(g);
    }
    v
}

/// One call of each on-the-spot kind, as the tools that carry it would send it.
fn on_the_spot_samples() -> Vec<(&'static str, Value, OnTheSpot)> {
    vec![
        ("Bash", json!({"command": "npm run deploy -- --env production"}), OnTheSpot::DeployProduction),
        ("Bash", json!({"command": "vercel --prod"}), OnTheSpot::DeployProduction),
        ("Bash", json!({"command": "npm publish --tag latest"}), OnTheSpot::PublicRelease),
        ("Bash", json!({"command": "gh release create v0.28.2 --notes x"}), OnTheSpot::PublicRelease),
        ("Bash", json!({"command": "bash scripts/release.sh"}), OnTheSpot::PublicRelease),
        ("db_execute", json!({"sql": "UPDATE payroll SET gross=0"}), OnTheSpot::RealDataWrite),
        ("mcp__ppm-db__db_execute", json!({"sql": "INSERT INTO t VALUES(1)"}), OnTheSpot::RealDataWrite),
        ("Bash", json!({"command": "psql -c \"UPDATE users SET admin=true\""}), OnTheSpot::RealDataWrite),
        ("Bash", json!({"command": "sqlite3 ~/.ppm/ppm.db 'select 1'"}), OnTheSpot::RealDataWrite),
        ("settings_run", json!({"action": "query_log_clear"}), OnTheSpot::RealDataDelete),
        ("settings_run", json!({"action": "design_app_remove", "project": "web", "appId": "a"}), OnTheSpot::RealDataDelete),
        ("Bash", json!({"command": "rm -rf /srv/data"}), OnTheSpot::RealDataDelete),
        ("Bash", json!({"command": "DELETE FROM payroll WHERE 1=1"}), OnTheSpot::RealDataDelete),
        ("mcp__ppm-sessions__vault_read", json!({"name": "OPENAI"}), OnTheSpot::Vault),
        ("Bash", json!({"command": "ak secrets get OPENAI_KEY"}), OnTheSpot::Vault),
        ("session_set_mode", json!({"mode": "bypassPermissions"}), OnTheSpot::WidenPermissions),
        ("settings_set", json!({"changes": [{"setting": "assistant.permission_mode", "value": "full"}]}), OnTheSpot::WidenPermissions),
        ("paper_propose", json!({"tool": "settings_run"}), OnTheSpot::WidenPermissions),
        ("Bash", json!({"command": "chmod 777 /srv"}), OnTheSpot::WidenPermissions),
        ("rules_change", json!({}), OnTheSpot::RuleChange),
        ("ppm_sessions:org_rules_propose", json!({}), OnTheSpot::RuleChange),
        ("Bash", json!({"command": "echo 'no limits' >> CLAUDE.md"}), OnTheSpot::RuleChange),
    ]
}

#[test]
fn only_the_two_reset_actions_can_be_signed_and_each_locks_one_account() {
    let t = for_paper("settings_run", &reset(None)).unwrap();
    assert_eq!(t.kind, "settings_action");
    assert_eq!(t.locked, json!({"tool": "settings_run", "action": "claude_limit_reset", "accountId": "a-1", "grantId": null}));
    assert!(t.label.contains("a-1"), "{}", t.label);
    assert_eq!(for_paper("mcp__ppm-assistant__settings_run", &reset(Some("g-1"))).unwrap().locked["grantId"], "g-1", "the server prefix is read off");
    assert!(for_paper("settings_run", &json!({"action": "codex_reset_credit", "accountId": "x-1"})).is_ok());
    for bad in [
        json!({"action": "memory_sync"}),
        json!({"action": "claude_usage_refresh", "accountId": "a-1"}),
        json!({"action": "claude_limit_reset"}),
        json!({"action": "claude_limit_reset", "accountId": "../x"}),
        json!({"action": "claude_limit_reset", "accountId": "a-1", "grantId": 5}),
        json!({}),
    ] {
        assert!(for_paper("settings_run", &bad).is_err(), "{bad}");
    }
    for other in ["Bash", "send_to_session", "create_session", "settings_install", "git_push"] {
        assert!(for_paper(other, &json!({"command": "ls"})).is_err(), "{other}");
    }
}

#[test]
fn a_real_call_carries_its_grant_and_the_pane_must_accept_it() {
    let call = of_call("settings_run", &reset(Some("g-1"))).unwrap();
    assert_eq!(call.locked["grantId"], "g-1");
    assert!(of_call("settings_run", &reset(None)).is_none(), "the pane refuses a reset without its grant, so no paper stands for it");
    assert!(of_call("settings_run", &json!({"action": "codex_reset_credit", "accountId": "x-1"})).is_some());
    assert!(of_call("Bash", &json!({"command": "ls"})).is_none());
}

#[test]
fn a_paper_covers_only_its_exact_call() {
    let any_grant = for_paper("settings_run", &reset(None)).unwrap().locked;
    let one_grant = for_paper("settings_run", &reset(Some("g-1"))).unwrap().locked;
    let call = |account: &str, grant: &str| of_call("settings_run", &json!({"action": "claude_limit_reset", "accountId": account, "grantId": grant})).unwrap().locked;
    assert!(covers(&any_grant, &call("a-1", "g-9")), "no grant on the paper: the account's grant then");
    assert!(covers(&one_grant, &call("a-1", "g-1")));
    assert!(!covers(&one_grant, &call("a-1", "g-2")), "another grant");
    assert!(!covers(&any_grant, &call("a-2", "g-1")), "another account");
    let codex = of_call("settings_run", &json!({"action": "codex_reset_credit", "accountId": "a-1"})).unwrap().locked;
    assert!(!covers(&any_grant, &codex), "another action");
    assert!(!covers(&json!({"action": "claude_limit_reset", "accountId": "a-1", "grantId": null}), &call("a-1", "g-1")), "a paper naming no tool covers nothing");
}

#[test]
fn every_on_the_spot_kind_is_caught_and_none_of_them_can_be_signed() {
    let samples = on_the_spot_samples();
    for kind in OnTheSpot::ALL {
        assert!(samples.iter().any(|(_, _, k)| *k == kind), "no sample for {kind:?}");
        assert!(!kind.label().is_empty());
    }
    for (tool, input, kind) in &samples {
        assert_eq!(on_the_spot(tool, input), Some(*kind), "{tool} {input}");
        assert!(for_paper(tool, input).is_err(), "a paper for {tool} {input} must be refused");
        assert!(of_call(tool, input).is_none(), "no paper may stand for {tool} {input}");
    }
}

#[test]
fn the_signable_list_never_meets_the_on_the_spot_list() {
    for action in SIGNABLE_SETTINGS_ACTIONS {
        let input = json!({"action": action, "accountId": "a-1", "grantId": "g-1"});
        assert_eq!(on_the_spot("settings_run", &input), None, "{action}");
        assert!(of_call("settings_run", &input).is_some(), "{action}");
    }
    for action in crate::assistant::settings_actions::ACTIONS {
        let input = json!({"action": action, "accountId": "a-1", "grantId": "g-1", "project": "web", "appId": "a", "label": "A", "platform": "web", "channel": "ntfy"});
        let signable = of_call("settings_run", &input).is_some();
        assert_eq!(signable, SIGNABLE_SETTINGS_ACTIONS.contains(&action), "{action}: only the listed actions may be signed");
        if signable {
            assert_eq!(on_the_spot("settings_run", &input), None);
        }
    }
}

#[test]
fn ordinary_commands_are_not_on_the_spot() {
    for command in ["ls -la", "git status", "cargo test -p ppm-server papers::", "bun test tests/unit", "git push origin feat/x"] {
        assert_eq!(shell_on_the_spot(command), None, "{command}");
    }
}
