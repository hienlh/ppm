//! What the Assistant may name but never change. A secret is never read either: `settings_get` answers only
//! whether one is stored, and the agent is sent to the field in PPM with `/?openSettings=<category>`. A secret typed
//! into a chat would stay in its history, reach the AI provider and, from a Telegram turn, go back out over Telegram.
use super::settings_catalog::{Refused, Uncovered};
use rusqlite::Connection;
use serde_json::Value;

const SECRET: &str = "It is a secret: the Assistant never reads or writes it. The user types it into PPM.";

fn row(db: &Connection, key: &str) -> Value {
    crate::notifications::read(db, key).unwrap_or(Value::Null)
}
fn has_text(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}
fn field_set(key: &'static str, field: &'static str) -> impl Fn(&Connection) -> bool {
    move |db| has_text(&row(db, key)[field])
}

fn auth_token(db: &Connection) -> bool {
    field_set("auth", "token")(db)
}
fn telegram_bot_token(db: &Connection) -> bool {
    field_set("telegram", "bot_token")(db)
}
fn ntfy_token(db: &Connection) -> bool {
    field_set("ntfy", "token")(db)
}
fn fcm(db: &Connection) -> bool {
    let v = row(db, "fcm");
    has_text(&v) || v.as_object().is_some_and(|o| !o.is_empty())
}
fn assistant_bot_token(db: &Connection) -> bool {
    !super::telegram::bots::token(db).is_empty()
}
fn provider_api_key(db: &Connection) -> bool {
    let ai = crate::chat::prepare::config(db).unwrap_or(Value::Null);
    ai["providers"].as_object().is_some_and(|p| p.values().any(|v| has_text(&v["api_key"])))
}
fn embedding_api_key(db: &Connection) -> bool {
    let ai = crate::chat::prepare::config(db).unwrap_or(Value::Null);
    has_text(&ai["memory"]["embedding"]["api_key"])
}
fn tunnel_token(db: &Connection) -> bool {
    field_set("tunnel", "namedTunnelToken")(db)
}
fn share_host_token(db: &Connection) -> bool {
    field_set("share_host", "token")(db)
}
fn proxy_auth_key(db: &Connection) -> bool {
    db.query_row("SELECT value FROM config WHERE key='proxy_auth_key'", [], |r| r.get::<_, String>(0)).is_ok_and(|k| !k.is_empty())
}

const fn refused(key: &'static str, category: &'static str, label: &'static str, reason: &'static str) -> Refused {
    Refused { key, category, label, reason, is_set: None, use_instead: None }
}
const fn secret(key: &'static str, category: &'static str, label: &'static str, is_set: fn(&Connection) -> bool) -> Refused {
    Refused { key, category, label, reason: SECRET, is_set: Some(is_set), use_instead: None }
}

pub static REFUSED_SETTINGS: &[Refused] = &[
    Refused { key:"remote_desktop.passkeys", category:"remote-access", label:"Remote Desktop passkeys",
        reason:"Owner-only read access. Use remote_desktop_passkeys_list; credential material and physical synced-device inventories are never exposed.",
        is_set:None, use_instead:Some("remote_desktop_passkeys_list") },
    Refused { key:"remote_desktop.passkey_remove", category:"remote-access", label:"Remove Remote Desktop passkey",
        reason:"Always requires an approval card, including Full mode. This protection cannot be changed. Use remote_desktop_passkey_remove; synced removal revokes every copy on every device.",
        is_set:None, use_instead:Some("remote_desktop_passkey_remove") },
    Refused { key:"remote_desktop.admin_unlock", category:"remote-desktop", label:"Remote Desktop admin screens: passkey or own Tailscale devices",
        reason:"Always requires an approval card, including Full mode, in both directions, and the card has an Undo. Read it with remote_desktop_admin_unlock_get and change it with remote_desktop_admin_unlock_set; it can only choose inside the ceiling an administrator allowed on the machine (update.ps1 -AdminUnlock).",
        is_set:None, use_instead:Some("remote_desktop_admin_unlock_set") },
    refused("remote_desktop.owner_binding", "remote-desktop", "Console Host PPM owner binding", "Administrator-only provisioning. No automatic adoption. The owner retrieves /api/console-host/owner-public-key while authenticated and an elevated administrator runs its provisioningCommand. Re-provision after PPM password changes."),
    refused("auth.password", "general", "General → PPM's password", "Only the user sets PPM's password, in Settings → General."),
    secret("auth.token", "general", "General → Access token", auth_token),
    refused("port", "general", "General → Port", "It takes effect only after a restart and can cut the address the user reaches PPM at. The user changes it in Settings or with `ppm config set port`."),
    refused("host", "general", "General → Listen address", "It decides who on the network can reach PPM and takes effect only after a restart. The user changes it."),
    secret("telegram.bot_token", "notifications", "Notifications → Telegram bot token", telegram_bot_token),
    refused("ntfy.server", "notifications", "Notifications → ntfy server and topic", "A new server drops the stored token, which only the user can type again: the user sets ntfy up in Settings → Notifications."),
    secret("ntfy.token", "notifications", "Notifications → ntfy access token", ntfy_token),
    secret("fcm", "notifications", "Notifications → Firebase (Android app)", fcm),
    secret("assistant.telegram.bot_token", "assistant", "PPM Assistant → Telegram bot token", assistant_bot_token),
    refused("assistant.mcp_servers", "assistant", "PPM Assistant → MCP servers", "Their commands, environment and headers can hold secrets and run programs: the user edits them in Settings → PPM Assistant."),
    refused("assistant.settings_tools", "assistant", "PPM Assistant → Let the Assistant change settings", "Only the user turns these tools on or off."),
    secret("ai.providers.*.api_key", "ai-provider", "AI Provider → API key", provider_api_key),
    secret("ai.memory.embedding.api_key", "memory", "Memory → Embedding API key", embedding_api_key),
    refused("ai.providers.*.cli_command", "ai-provider", "AI Provider → Command line, base URL, API key variable", "They decide which program runs and where requests go: the user changes them in Settings → AI Provider."),
    refused("ai.providers.*.base_url", "ai-provider", "AI Provider → Base URL", "It decides where a provider's requests, and the account's token, are sent: the user changes it in Settings → AI Provider."),
    refused("memory.embedding.url", "memory", "Memory → Embedding endpoint", "It decides where the memory's text is sent: the user sets it in Settings → Memory."),
    refused("memory.embedding.model", "memory", "Memory → Embedding model", "It goes with the endpoint the user chose: the user sets it in Settings → Memory."),
    refused("ai.mcp_servers", "ai-provider", "AI Provider → MCP servers for chats", "An MCP server is a program every chat runs, with its own secrets: the user adds it in Settings."),
    Refused {
        key: "tunnel.enabled", category: "remote-access", label: "Remote Access → Public link", reason: "Use the `public_link_set` tool to switch it off, which asks every time; switching it on is the user's alone.",
        is_set: None, use_instead: Some("public_link_set"),
    },
    refused("tunnel.named", "remote-access", "Remote Access → Own domain, Tailscale, review links", "They need a Cloudflare or Tailscale sign-in only the user can do, in Settings → Remote Access."),
    secret("tunnel.namedTunnelToken", "remote-access", "Remote Access → Named tunnel token", tunnel_token),
    secret("share_host.token", "remote-access", "Remote Access → Review address token", share_host_token),
    refused("vault", "vault", "Vault", "The vault has its own tools and password cards (`vault_list`, `vault_read`, `vault_propose`); its tiers and passwords are the user's alone."),
    refused("remembered_approvals", "approvals", "Approvals → Allow & remember (switch, new rules)", "Whether requests are approved without a card, and which, is the user's alone: the switch is in Settings → Approvals and a rule is made only by pressing Allow & remember on a card. The Assistant can list rules and remove one (`approvals.rules.<id>`)."),
    refused("hard_limits_in_bypass", "approvals", "Approvals → Always-ask limits also in Bypass", "Which requests a Bypass chat asks about is the user's alone: the user changes it in Settings → Approvals."),
    refused("accounts.sign_in", "accounts", "Accounts → Sign in, add, remove, export, import", "Signing in needs the user, and an export holds the accounts' tokens."),
    refused("proxy.enabled", "proxy", "API Proxy → Enable Proxy", "The API proxy hands out the user's accounts: the user switches it in Settings → API Proxy."),
    secret("proxy.auth_key", "proxy", "API Proxy → Auth key", proxy_auth_key),
];

/// Whether `key` is a refused one (a `*` stands for one segment).
pub fn refused_setting(key: &str) -> Option<&'static Refused> {
    let parts: Vec<&str> = key.split('.').collect();
    REFUSED_SETTINGS
        .iter()
        .find(|r| {
            let p: Vec<&str> = r.key.split('.').collect();
            p.len() == parts.len() && p.iter().zip(&parts).all(|(s, part)| *s == "*" || s == part)
        })
        .or_else(|| REFUSED_SETTINGS.iter().find(|r| key == r.key || key.strip_prefix(r.key).is_some_and(|rest| rest.starts_with('.'))))
}

/// The Settings categories with nothing the Assistant changes, and why.
pub static UNCOVERED_CATEGORIES: &[Uncovered] = &[
    Uncovered { category: "language-servers", reason: "Install or remove a server with `settings_install`; whether the editor uses them is kept per browser." },
    Uncovered { category: "remote-desktop", reason: "Install or remove the WebRTC relay with `settings_install`; the viewer's options are kept per browser." },
    Uncovered { category: "database-drivers", reason: "Install or remove a driver with `settings_install`." },
    Uncovered { category: "vault", reason: "The vault has its own tools and password cards." },
    Uncovered { category: "jira", reason: "Jira watchers are set up per project in Settings → Jira Watcher; `jira_config_get` reads them." },
    Uncovered { category: "extensions", reason: "Installing an extension runs its code: the user does it in Settings → Extensions." },
    Uncovered { category: "remote-access", reason: "Use `public_link_set` and `port_forward_*`; the rest needs a sign-in only the user can do." },
    Uncovered { category: "schedules", reason: "Use the schedule tools (`schedules_list`, `schedule_save`, …)." },
    Uncovered { category: "shortcuts", reason: "Key bindings are edited in Settings → Keyboard Shortcuts." },
    Uncovered { category: "web-browser", reason: "Turning it on starts a Chrome on this host, and its switches decide what that Chrome may open (this machine, the local network), whether it may be used through a public link, and whether AI chats may drive it: the user changes them in Settings → Web Browser." },
    Uncovered { category: "journal", reason: "The daily summary's switch and time are set in Settings → Journal; chats write pages through the journal tools." },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// TS `d9655127` lists the Web Browser area, between Shortcuts and Journal, as one the user changes in PPM.
    #[test]
    fn the_web_browser_area_is_changed_elsewhere() {
        let order: Vec<&str> = UNCOVERED_CATEGORIES.iter().map(|u| u.category).collect();
        let at = order.iter().position(|c| *c == "web-browser").expect("web-browser is listed");
        assert_eq!((order[at - 1], order[at + 1]), ("shortcuts", "journal"));
        assert!(UNCOVERED_CATEGORIES[at].reason.ends_with("the user changes them in Settings → Web Browser."));
    }

    #[test]
    fn secrets_and_exposure_settings_are_refused_including_wildcards_and_descendants() {
        for key in ["auth.token", "auth.password", "port", "host", "ai.providers.claude.api_key", "ai.providers.anything.cli_command", "assistant.mcp_servers", "assistant.settings_tools", "vault", "vault.tier.x", "fcm", "ntfy.token", "tunnel.enabled"] {
            assert!(refused_setting(key).is_some(), "{key} must be refused");
        }
        for key in ["auth.enabled", "notifications.ntfy", "ai.providers.claude.model", "assistant.telegram.enabled", "portal"] {
            assert!(refused_setting(key).is_none(), "{key} is not refused");
        }
        assert_eq!(refused_setting("tunnel.enabled").unwrap().use_instead, Some("public_link_set"));
        assert!(refused_setting("auth.token").unwrap().is_set.is_some());
    }
}
