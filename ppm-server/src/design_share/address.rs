use crate::{api, bootstrap::choices, Server};
use axum::extract::State;
use serde_json::{json, Value};
use std::io::Read;

fn alive(value: &Value) -> bool {
    use rustix::process::{test_kill_process, Pid};
    value
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0)
        .and_then(Pid::from_raw)
        .is_some_and(|pid| {
            matches!(
                test_kill_process(pid),
                Ok(()) | Err(rustix::io::Errno::PERM)
            )
        })
}

fn origin(value: &Value) -> Option<String> {
    let url = url::Url::parse(value.as_str()?).ok()?;
    matches!(url.scheme(), "https" | "http").then(|| url.origin().ascii_serialization())
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn address(status: &Value, share: &Value) -> Value {
    let supervised = alive(&status["supervisorPid"]);
    if share["enabled"] != true {
        let connected =
            supervised && (status["tunnelPid"].is_null() || alive(&status["tunnelPid"]));
        let url = connected.then(|| origin(&status["shareUrl"])).flatten();
        let kind = if url.is_none() {
            "none"
        } else if status["tunnelMode"] == "named" {
            "named"
        } else {
            "quick"
        };
        return json!({"kind":kind,"url":url,"via":"ppm","warning":supervised.then(|| nonempty(&status["tunnelWarning"])).flatten()});
    }

    let named = nonempty(&share["hostname"]).is_some()
        && (share["mode"] == "shared"
            || (share["mode"] == "named"
                && ["token", "accountID", "zoneID"]
                    .iter()
                    .all(|k| nonempty(&share[*k]).is_some())));
    let live =
        (supervised && alive(&status["shareHostPid"]) && alive(&status["shareHostTunnelPid"]))
            .then(|| origin(&status["shareHostUrl"]))
            .flatten();
    let mut warning = nonempty(&status["shareHostWarning"]);
    if live.is_none() {
        if !supervised {
            warning =
                Some("Review addresses run under `ppm start`; this PPM was started without it.");
        } else if !status["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|v| v == "reshare"))
        {
            warning = Some(
                "This PPM was started before review addresses existed. Run `ppm restart` to apply.",
            );
        } else if named && warning.is_none() {
            warning = Some("The review address is not connected right now. Links work again once it reconnects.");
        }
    }
    let url =
        live.or_else(|| named.then(|| format!("https://{}", share["hostname"].as_str().unwrap())));
    let kind = if url.is_none() {
        "none"
    } else if named {
        "named"
    } else {
        "quick"
    };
    json!({"kind":kind,"url":url,"warning":warning,"via":"share-host"})
}

pub(crate) async fn get(State(s): State<Server>) -> api::Reply {
    let path = s.home.join("status.json");
    api::db(s, move |db| {
        let status = std::fs::File::open(path)
            .ok()
            .and_then(|file| serde_json::from_reader(file.take(1024 * 1024)).ok())
            .unwrap_or(Value::Null);
        let mut result = address(&status, &choices::read(db, "share_host")?);
        result["enabled"] = json!(choices::read(db, "tunnel")?["enabled"]
            .as_bool()
            .unwrap_or(true));
        result["authEnabled"] = json!(choices::read(db, "auth")?["enabled"]
            .as_bool()
            .unwrap_or(true));
        Ok(api::ok(result))
    })
    .await
}
