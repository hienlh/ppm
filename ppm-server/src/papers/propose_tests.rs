//! What `paper_propose` reads before its card: the terms it refuses outright, and what the card shows.
use super::*;

const NOW: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

fn args(until: Value) -> Value {
    json!({"tool": "settings_run", "call": {"action": "claude_limit_reset", "accountId": "a-1"}, "validUntil": until, "reason": "reset at 07:30"})
}

fn terms_of(a: &Value) -> Result<Terms, String> {
    terms(a, a["tool"].as_str().unwrap_or(""), &a["call"], "miu-main", NOW)
}

#[test]
fn terms_default_to_one_use_from_now_and_refuse_what_cannot_be_signed() {
    let t = terms_of(&args(json!(NOW + HOUR))).unwrap();
    assert_eq!((t.from, t.until, t.uses, t.reason.as_str(), t.chat.as_str()), (NOW, NOW + HOUR, 1, "reset at 07:30", "miu-main"));
    let mut earlier = args(json!(NOW + HOUR));
    earlier["validFrom"] = json!(NOW - HOUR);
    assert_eq!(terms_of(&earlier).unwrap().from, NOW, "a start in the past opens now");

    let refused = |mut a: Value, edit: fn(&mut Value)| {
        edit(&mut a);
        terms_of(&a).err().unwrap_or_default()
    };
    assert!(refused(args(json!(NOW + HOUR)), |a| a["call"]["action"] = json!("query_log_clear")).contains("only when it happens"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["tool"] = json!("create_session")).contains("may allow only"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["uses"] = json!(0)).contains("1 to 5"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["uses"] = json!("two")).contains("whole number"));
    assert!(refused(args(json!(NOW + 7 * 24 * HOUR + 1)), |_| {}).contains("7 days"));
    assert!(refused(args(Value::Null), |_| {}).contains("`validUntil` is required"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["reason"] = json!("  ")).contains("`reason` is required"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["call"]["grantId"] = json!(7)).contains("grantId"));
}

#[test]
fn a_message_to_a_chat_locks_its_exact_text() {
    let a = json!({"tool": "send_to_session", "call": {"sessionId": "ql-nxsys", "message": "Release NX-6910 at 09:00"}, "validUntil": NOW + HOUR, "reason": "send at 09:00"});
    let t = terms_of(&a).unwrap();
    assert_eq!(t.target.kind, "session_message");
    assert_eq!(t.target.locked["target"], "ql-nxsys");
    assert_eq!(t.target.locked["textSha256"], crate::papers::store::sha256_hex("Release NX-6910 at 09:00"));
    let mut empty = a.clone();
    empty["call"]["message"] = json!("  ");
    assert!(terms_of(&empty).is_err(), "no text, nothing to lock");
}

#[test]
fn the_card_says_what_is_signed_for_whom_where_to_sign_and_why_it_asks() {
    let t = terms_of(&args(json!(NOW + HOUR))).unwrap();
    let card = summary(&t, Card::default(), "miu-main", "");
    assert!(card["headline"].as_str().unwrap().starts_with("Sign a paper: "));
    let facts = card["facts"].as_array().unwrap();
    let fact = |label: &str| facts.iter().find(|f| f["label"] == label).map(|f| f["value"].as_str().unwrap_or("").to_owned()).unwrap_or_default();
    assert!(fact("Allows").contains("a-1"));
    assert!(fact("Only for").contains("this Assistant chat (miu-main"));
    assert_eq!(fact("Uses"), "1");
    assert!(fact("Sign it").contains("on Telegram"), "the card says where a press signs");
    assert!(fact("Asks because").contains("even in Full mode"));
    let other = Terms { chat: "ql-nxsys-01".into(), ..terms_of(&args(json!(NOW + HOUR))).unwrap() };
    assert_eq!(summary(&other, Card::default(), "miu-main", "chat ql-nxsys in nxsys").as_object().unwrap()["facts"][1]["value"], "chat ql-nxsys in nxsys");
}

#[test]
fn a_merge_without_declared_money_paths_says_so_loudly_and_names_nxsys() {
    assert!(undeclared_warning("nxsys/nxsys-backend").starts_with("The Nxsys project has not declared"));
    assert!(undeclared_warning("Nxsys-Tech/payroll-ui").starts_with("The Nxsys project"), "an owner named nxsys counts too");
    let other = undeclared_warning("hienlh/ppm");
    assert!(other.contains(".ppm/papers.json") && !other.contains("Nxsys"), "{other}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merge_proposal_reads_the_branches_from_github_and_warns_when_nothing_is_declared() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    crate::papers::conditions::fake_pr("acme/propose-repo", 7, json!({"title": "Fix tax bands", "state": "OPEN", "baseRefName": "develop", "headRefName": "fix/tax", "headRefOid": "0123456789abcdef0123456789abcdef01234567"}));
    let a = json!({"tool": "shell", "call": {"command": "gh pr merge 7 --repo acme/propose-repo --squash"}, "validUntil": crate::notifications::now_ms() + HOUR, "reason": "merge when green"});
    let (t, card) = prepare(&s, "miu-main", &a, crate::notifications::now_ms()).await.unwrap();
    assert_eq!((t.target.kind, t.target.locked["base"].as_str(), t.target.locked["head"].as_str()), ("merge", Some("develop"), Some("fix/tax")));
    assert_eq!(t.target.locked["blindCheck"], false);
    assert_eq!(t.target.locked["declaredPaths"], json!([]), "what the project declared when signed, locked with the paper");
    assert!(card["warning"].as_str().unwrap().contains("declares no money or rules paths"), "{card}");
    assert_eq!(card["body"]["text"], "gh pr merge 7 --repo acme/propose-repo --squash");

    let mut marked = a.clone();
    marked["call"]["blindCheck"] = json!(true);
    let (t, card) = prepare(&s, "miu-main", &marked, crate::notifications::now_ms()).await.unwrap();
    assert_eq!(t.target.locked["blindCheck"], true);
    assert!(card.get("warning").is_none(), "a merge marked for a blind check needs no warning");

    let unknown = json!({"tool": "shell", "call": {"command": "gh pr merge 8 --repo acme/propose-repo"}, "validUntil": crate::notifications::now_ms() + HOUR, "reason": "x"});
    assert!(prepare(&s, "miu-main", &unknown, crate::notifications::now_ms()).await.is_err(), "a PR GitHub does not show cannot be signed");
    let elsewhere = json!({"tool": "shell", "chat": "no-such-chat", "call": {"command": "gh pr merge 7 --repo acme/propose-repo"}, "validUntil": crate::notifications::now_ms() + HOUR, "reason": "x"});
    assert!(prepare(&s, "miu-main", &elsewhere, crate::notifications::now_ms()).await.unwrap_err().contains("names no chat"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_proposal_reads_and_shows_its_draft_file() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let draft = dir.path().join("release-note.md");
    std::fs::write(&draft, "Hi team, NX-6910 ships at 09:00.").unwrap();
    let path = draft.to_string_lossy().into_owned();
    let command = format!("gh pr comment 412 --repo nxsys/nxsys-backend --body-file {path}");
    let a = json!({"tool": "shell", "call": {"command": command, "draftFile": path}, "validUntil": crate::notifications::now_ms() + HOUR, "reason": "post at 09:00"});
    let (t, card) = prepare(&s, "miu-main", &a, crate::notifications::now_ms()).await.unwrap();
    assert_eq!(t.target.kind, "message");
    assert_eq!(t.target.locked["draft"]["sha256"], crate::papers::store::sha256_hex("Hi team, NX-6910 ships at 09:00."));
    assert_eq!(card["body"]["text"], "Hi team, NX-6910 ships at 09:00.", "the user reads the exact text");

    let mut missing = a.clone();
    missing["call"]["draftFile"] = json!(dir.path().join("nope.md").to_string_lossy());
    assert!(prepare(&s, "miu-main", &missing, crate::notifications::now_ms()).await.is_err());
    let mut unnamed = a.clone();
    unnamed["call"]["command"] = json!("gh pr comment 412 --repo nxsys/nxsys-backend --body-file /tmp/other.md");
    assert!(prepare(&s, "miu-main", &unnamed, crate::notifications::now_ms()).await.unwrap_err().contains("does not send the draft file"));
    let main = json!({"tool": "shell", "call": {"command": "gh pr merge 9 --repo acme/propose-main"}, "validUntil": crate::notifications::now_ms() + HOUR, "reason": "x"});
    crate::papers::conditions::fake_pr("acme/propose-main", 9, json!({"state": "OPEN", "baseRefName": "main", "headRefName": "fix/x"}));
    assert!(prepare(&s, "miu-main", &main, crate::notifications::now_ms()).await.unwrap_err().contains("merge into main"), "signed on the spot");
}
