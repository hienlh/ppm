use super::*;
use crate::accounts::{codex_fallback, store};
fn fixture(key: &str) -> Value { serde_json::from_str::<Value>(include_str!("codex_credit_fixtures.json")).unwrap()[key].clone() }
fn account(db:&Connection,id:&str,plan:&str) {
    let a=json!({"id":id,"label":id,"planType":plan,"type":"chatgpt","home":format!("/fixture/{id}"),"status":"active","dailyGuardEnabled":false});
    db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('codex',?1,?2,'fixture-not-a-credential')",rusqlite::params![id,a.to_string()]).unwrap();
}
#[test]
fn recorded_status_is_not_inferred_from_false_credits() {
    assert!(depletion(&fixture("success")).is_none());
    assert!(depletion(&fixture("complete")).is_none());
    assert!(depletion(&fixture("depletion")).is_some());
    assert!(depletion(&fixture("error")).is_some());
    assert!(depletion(&json!({"error":{"codex_error_info":"usage_limit_exceeded"}})).is_some());
    let usage=crate::chat::codex_usage::quota(&fixture("success"));
    assert_eq!(usage["sevenDay"],0.02);
    assert_eq!(usage["sevenDayResetsAt"],"2026-12-22T09:13:06.000Z");
    assert!(usage.get("fiveHour").is_none());
    assert_eq!(usage["codexRateLimits"]["rateLimits"]["credits"]["hasCredits"],false);
}
#[test]
fn hold_persists_until_reset_and_one_card_survives_repeated_refusals_and_dismissal() {
    let temp=tempfile::tempdir().unwrap(); let server=crate::test_server(temp.path().to_path_buf());
    let db=server._db_anchor.lock().unwrap(); account(&db,"work","business");
    let usage=crate::chat::codex_usage::quota(&fixture("success"));
    let now=1797325800;
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('Fixture Project','/fixture/notice-project',0)",[]).unwrap();
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('fixture-chat','Fixture Project','fixture','now')",[]).unwrap();
    let card=record(&db,"work","fixture-chat","Workspace credits depleted",&usage,now).unwrap().unwrap();
    assert_eq!(card["projectName"],"Fixture Project");
    assert_eq!(card["payload"]["accountLabel"],"work");
    assert_eq!(card["payload"]["detected"],true);
    assert!(card["provenance"].is_null());
    let body=card["body"].as_str().unwrap();
    assert!(body.contains("work · Fixture Project"));
    assert!(body.contains("workspace credits used up"));
    assert!(!body.contains("T09:13") && body.contains("Dec 22"));
    assert!(active(&store::account(&db,"codex","work").unwrap().unwrap(),now));
    assert!(record(&db,"work","fixture-chat","Workspace credits depleted",&usage,now+5).unwrap().is_none());
    db.execute("UPDATE assistant_cards SET status='dismissed' WHERE id=?1",[card["id"].as_str().unwrap()]).unwrap();
    assert!(record(&db,"work","fixture-chat","Workspace credits depleted",&usage,now+10).unwrap().is_none());
    assert_eq!(db.query_row("SELECT count(*) FROM assistant_cards",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert!(!active(&store::account(&db,"codex","work").unwrap().unwrap(),1797930786));
    let cleared=clear(&db,"work",now+20).unwrap(); assert!(!active(&cleared,now+20));
}
#[test]
fn a_card_insert_failure_rolls_back_the_hold_so_a_retry_can_create_the_notice() {
    let temp=tempfile::tempdir().unwrap();let s=crate::test_server(temp.path().to_path_buf());let db=s._db_anchor.lock().unwrap();
    account(&db,"work","business");
    db.execute_batch("CREATE TRIGGER fail_card BEFORE INSERT ON assistant_cards BEGIN SELECT RAISE(ABORT,'fixture failure'); END;").unwrap();
    assert!(record(&db,"work","fixture","depleted",&json!({}),1).is_err());
    assert!(!active(&store::account(&db,"codex","work").unwrap().unwrap(),2));
    db.execute_batch("DROP TRIGGER fail_card").unwrap();
    assert!(record(&db,"work","fixture","depleted",&json!({}),2).unwrap().is_some());
}
#[tokio::test]
async fn healthy_pin_without_allowlist_is_unchanged_but_depleted_pin_never_rotates_to_personal() {
    let temp=tempfile::tempdir().unwrap(); let s=crate::test_server(temp.path().to_path_buf());
    {
        let db=s._db_anchor.lock().unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('Nxsys','/fixture/project',0)",[]).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('fixture-session','Nxsys','fixture','now')",[]).unwrap();
        for (id,plan) in [("work","business"),("personal","plus"),("other","business")] { account(&db,id,plan); }
        crate::accounts::bind(&db,"fixture-session","codex","work").unwrap();
    }
    for id in ["work","personal","other"] {s.account_codex.set_quota(id,json!({"fiveHour":0.02,"sevenDay":0.02}));}
    assert_eq!(crate::accounts::session_login(s.clone(),"fixture-session".into(),"codex").await.unwrap().unwrap().0,"work");
    // The refusal can arrive in account/rateLimits/read before any turn starts.
    let mut depleted=fixture("success");
    depleted["rateLimits"]["rateLimitReachedType"]=json!("workspace_member_credits_depleted");
    depleted["rateLimits"]["primary"]["usedPercent"]=json!(100);
    s.account_codex.set_quota("work",crate::chat::codex_usage::quota(&depleted));
    let error=crate::accounts::session_login(s.clone(),"fixture-session".into(),"codex").await.unwrap_err();
    assert!(error.1.contains("No allowed fallback"));
    {
        let db=s._db_anchor.lock().unwrap();let mut a=store::account(&db,"codex","work").unwrap().unwrap();a["status"]=json!("disabled");store::update(&db,"codex",&a).unwrap();
    }
    assert!(crate::accounts::session_login(s.clone(),"fixture-session".into(),"codex").await.unwrap_err().1.contains("No allowed fallback"));
    {
        let db=s._db_anchor.lock().unwrap();let mut a=store::account(&db,"codex","work").unwrap().unwrap();a["status"]=json!("active");a["dailyGuardEnabled"]=json!(true);store::update(&db,"codex",&a).unwrap();
        clear(&db,"work",chrono::Utc::now().timestamp()+1).unwrap();
    }
    assert!(crate::accounts::codex_turn_guard(s.clone(),"fixture-session".into()).await.unwrap().is_none(),"old quota cannot block an explicit retry");
    assert_eq!(crate::accounts::session_login(s.clone(),"fixture-session".into(),"codex").await.unwrap().unwrap().0,"work");
    {
        let db=s._db_anchor.lock().unwrap();record(&db,"work","fixture-session","Workspace credits depleted",&json!({}),chrono::Utc::now().timestamp()+2).unwrap();
    }
    {
        let db=s._db_anchor.lock().unwrap();
        db.execute("INSERT INTO project_settings(name,extra) VALUES('Nxsys','{\"codexFallbackAccounts\":[\"personal\",\"other\"]}')",[]).unwrap();
        assert!(codex_fallback::allowed(&db,"Nxsys",&store::account(&db,"codex","personal").unwrap().unwrap()),"a project's name alone restricts nothing");
        db.execute("UPDATE project_settings SET extra='{\"codexFallbackAccounts\":[\"personal\",\"other\"],\"codexBusinessOnly\":true}' WHERE name='Nxsys'",[]).unwrap();
        assert!(!codex_fallback::allowed(&db,"Nxsys",&store::account(&db,"codex","personal").unwrap().unwrap()));
    }
    assert_eq!(crate::accounts::session_login(s.clone(),"fixture-session".into(),"codex").await.unwrap().unwrap().0,"other");
    {
        let db=s._db_anchor.lock().unwrap();
        db.execute("UPDATE project_settings SET extra='{}' WHERE name='Nxsys'",[]).unwrap();
        assert!(codex_fallback::authorize(&db,"fixture-session","other").is_err(),"revoked while quota read was pending");
        db.execute("DELETE FROM managed_accounts WHERE provider='codex'",[]).unwrap();
    }
    assert!(crate::accounts::session_login(s.clone(),"fixture-session".into(),"codex").await.is_err(),"a deleted pin never becomes ambient");
}

#[test]
fn unknown_reset_stays_held_and_clearing_is_always_protected() {
    let temp=tempfile::tempdir().unwrap(); let s=crate::test_server(temp.path().to_path_buf()); let db=s._db_anchor.lock().unwrap();
    account(&db,"work","business"); record(&db,"work","fixture-chat","Workspace credits depleted",&json!({}),1).unwrap();
    assert!(active(&store::account(&db,"codex","work").unwrap().unwrap(),i64::MAX));
    let entry=crate::assistant::settings_accounts::account_rows(&db).into_iter().find(|e|e.key=="accounts.codex.work.credit_hold").unwrap();
    assert_eq!(entry.tier,crate::assistant::settings_catalog::Tier::Card);
    assert!((entry.never.unwrap())(&json!(true)).is_some());
}

#[test]
fn a_cleared_or_expired_incident_is_not_recreated_from_cached_evidence() {
    let stale=json!({"lastFetchedAt":"2026-12-15T09:10:00.000Z"});
    let fresh=json!({"lastFetchedAt":"2026-12-15T09:20:01.000Z"});
    let cutoff="2026-12-15T09:20:00Z".parse::<jiff::Timestamp>().unwrap().as_second();
    for hold in [json!({"clearedAt":cutoff}),json!({"until":cutoff})] {
        let account=json!({"creditHold":hold});
        assert!(!reading_current(&account,&stale,cutoff));
        assert!(reading_current(&account,&fresh,cutoff));
    }
}

#[tokio::test]
async fn business_only_is_a_per_project_flag_off_by_default_and_the_assistant_reads_and_sets_it() {
    let temp=tempfile::tempdir().unwrap(); let s=crate::test_server(temp.path().to_path_buf());
    {
        let db=s._db_anchor.lock().unwrap();
        account(&db,"work","business"); account(&db,"personal","plus");
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('Client Work','/fixture/client',0)",[]).unwrap();
    }
    let put=|body:Value| codex_fallback::set_route(axum::extract::State(s.clone()),axum::Json(body));
    // Off by default: a personal account may be approved and is allowed.
    let r=put(json!({"project":"Client Work","accountIds":["personal"]})).await.unwrap();
    assert_eq!(r.0["data"]["businessOnly"],json!(false));
    {
        let db=s._db_anchor.lock().unwrap();
        assert!(!codex_fallback::business_only(&db,"Client Work"));
        assert!(codex_fallback::allowed(&db,"Client Work",&store::account(&db,"codex","personal").unwrap().unwrap()));
    }
    // Turning it on alone keeps the approved list, and the personal account no longer qualifies.
    let r=put(json!({"project":"Client Work","businessOnly":true})).await.unwrap();
    assert_eq!((r.0["data"]["accountIds"].clone(),r.0["data"]["businessOnly"].clone()),(json!(["personal"]),json!(true)));
    {
        let db=s._db_anchor.lock().unwrap();
        assert!(codex_fallback::business_only(&db,"Client Work"));
        assert!(!codex_fallback::allowed(&db,"Client Work",&store::account(&db,"codex","personal").unwrap().unwrap()));
    }
    // While it is on, a personal account cannot be approved; a Business one can.
    assert!(put(json!({"project":"Client Work","accountIds":["personal"]})).await.is_err());
    put(json!({"project":"Client Work","accountIds":["work"]})).await.unwrap();
    assert!(put(json!({"project":"Client Work"})).await.is_err(),"nothing to change");
    assert!(put(json!({"project":"Client Work","businessOnly":"yes"})).await.is_err());
    // The Assistant sees one card-tier row per project, read from and written to the same flag.
    let db=s._db_anchor.lock().unwrap();
    let row=crate::assistant::settings_accounts::account_rows(&db).into_iter().find(|e|e.key=="accounts.codex.business_only.Client Work").unwrap();
    assert_eq!(row.tier,crate::assistant::settings_catalog::Tier::Card);
    assert_eq!((row.read)(&db),json!(true));
    let call=(row.write)(&db,&json!(false));
    assert_eq!((call.method,call.path.as_str(),call.body),("PUT","/api/codex-fallback",json!({"project":"Client Work","businessOnly":false})));
    assert!(!row.note.unwrap_or_default().to_ascii_lowercase().contains("nxsys"));
}