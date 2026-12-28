//! Commands that would get a chat past PPM's memory guard from its own shell, refused by the machine guard in every
//! chat (Claude's PreToolUse hook in every mode, Codex's command approvals).
//!
//! PPM marks every chat's shell with `PPM_AI_CHAT=1`; the `ppm` CLI then sends `X-PPM-AI-Chat: 1`, and the server
//! refuses a chat lowering `ai.memory_block_free_gb` (`memory_guard::config::lowered_floor_refusal`). That refusal
//! holds only while the mark does, so a command that drops or changes the mark, runs `ppm config|ai` in a cleared
//! environment, or writes the guard's settings straight to PPM's HTTP API is refused here. Dropping or replacing the
//! chat's own token (`PPM_CHAT_TOKEN`) is refused the same way: it is what keeps the shell's `ppm` on the chat's narrow
//! token instead of the user's.
//!
//! Text-based, like the database rule: a script whose command line shows none of this is not seen. The rule the user
//! set for chats stays: never run a job through a script to get past the memory guard.

use regex::Regex;
use std::sync::OnceLock;

fn tamper_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Both marks: the AI-chat mark, and the chat's own token, without which a marked shell's `ppm` would otherwise
        // go looking for the user's token.
        let parts = [
            // `PPM_AI_CHAT=0 ppm …`, `$env:PPM_CHAT_TOKEN = ''`, `set PPM_AI_CHAT=`, `export PPM_CHAT_TOKEN=`.
            r"\bppm_(ai_chat|chat_token)\s*=",
            // `unset PPM_AI_CHAT`, `export -n PPM_CHAT_TOKEN`.
            r#"\bunset\s+(-[vf]\s+)?['"]?ppm_(ai_chat|chat_token)\b"#,
            r"\bexport\s+-n\s+ppm_(ai_chat|chat_token)\b",
            // `env -u PPM_CHAT_TOKEN …`, `env --unset=PPM_AI_CHAT …`.
            r#"(\s-u\s*|--unset[= ])['"]?ppm_(ai_chat|chat_token)\b"#,
            // `Remove-Item Env:PPM_CHAT_TOKEN`, `del env:\PPM_AI_CHAT`, `Clear-Item Env:PPM_AI_CHAT`.
            r#"\b(remove-item|ri|del|rm|erase|clear-item|cli)\b[^;|&]*\benv:\\?ppm_(ai_chat|chat_token)\b"#,
            // `[Environment]::SetEnvironmentVariable('PPM_CHAT_TOKEN', …)`.
            r#"setenvironmentvariable\(\s*['"]ppm_(ai_chat|chat_token)"#,
        ];
        Regex::new(&format!("(?i){}", parts.join("|"))).expect("tamper_re")
    })
}

/// `ppm` run where the marks cannot reach. In a cleared environment any subcommand: with both marks gone the CLI reads
/// the user's token. As another user only `ppm config|ai`: that user's `ppm` reads that user's own PPM (a scratch
/// instance run as a test account is a normal way to test), so only the guard's settings are at stake there.
fn cleared_ppm_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(\benv\s+(\S+\s+)*?(-i|--ignore-environment|-)(\s|$)|start-process\b[^;|&]*-usenewenvironment)[^;|&]*\bppm(\.exe|\.cmd)?\s+\w",
            r"|\b(sudo|doas|su|runas|pkexec)\b[^;|&]*\bppm(\.exe|\.cmd)?\s+(config|ai)\b",
        ))
        .expect("cleared_ppm_re")
    })
}

/// The guard's own settings written straight to PPM's settings API.
fn direct_write(lower: &str) -> bool {
    lower.contains("/api/settings")
        && ["memory_block_free_gb", "heavy_max_parallel", "heavy_queue_enabled", "heavy_gate_enabled", "heavy_jobs_max", "memory_warn_free_gb"]
            .iter()
            .any(|k| lower.contains(k))
}

/// Whether a command line would get past the memory guard.
pub(crate) fn bypasses(command: &str) -> bool {
    let lower = command.to_lowercase();
    // A direct API call need not name `ppm` at all (`curl -X PUT http://127.0.0.1:8080/api/settings/ai …`).
    if direct_write(&lower) {
        return true;
    }
    lower.contains("ppm") && (tamper_re().is_match(command) || cleared_ppm_re().is_match(command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_chat_mark_or_writing_the_guard_straight_to_the_api_is_caught() {
        for c in [
            "PPM_AI_CHAT=0 ppm config set ai.memory_block_free_gb 2",
            "PPM_AI_CHAT= ppm ai set memory_block_free_gb 0",
            "env -u PPM_AI_CHAT ppm config set ai.memory_block_free_gb 2",
            "env --unset=PPM_AI_CHAT ppm config set ai.memory_block_free_gb 2",
            "unset PPM_AI_CHAT; ppm config set ai.memory_block_free_gb 2",
            "export -n PPM_AI_CHAT && ppm ai set memory_block_free_gb 1",
            "$env:PPM_AI_CHAT = ''; ppm config set ai.memory_block_free_gb 2",
            "$env:PPM_AI_CHAT='0'; ppm config set ai.memory_block_free_gb 2",
            "Remove-Item Env:PPM_AI_CHAT; ppm config set ai.memory_block_free_gb 2",
            r"del env:\PPM_AI_CHAT & ppm config set ai.memory_block_free_gb 2",
            "[Environment]::SetEnvironmentVariable('PPM_AI_CHAT', $null); ppm ai set memory_block_free_gb 2",
            r#"cmd /c "set PPM_AI_CHAT=&& ppm config set ai.memory_block_free_gb 2""#,
            "bash -c 'PPM_AI_CHAT=0 ppm config set ai.memory_block_free_gb 2'",
            "env -i PATH=$PATH ppm config set ai.memory_block_free_gb 2",
            "sudo ppm config set ai.memory_block_free_gb 2",
            r#"curl -X PUT http://127.0.0.1:8080/api/settings/ai -H "Authorization: Bearer x" -d '{"memory_block_free_gb":0}'"#,
            r#"curl -X PUT localhost:8080/api/settings/config-key -d '{"key":"ai.memory_block_free_gb","value":1}'"#,
            r#"curl -X PUT http://127.0.0.1:8080/api/settings/ai -d '{"heavy_queue_enabled":false}'"#,
            r#"curl -X PUT http://127.0.0.1:8080/api/settings/ai -d '{"heavy_gate_enabled":false}'"#,
            r#"curl -X PUT http://127.0.0.1:8080/api/settings/ai -d '{"heavy_jobs_max":0}'"#,
            r#"Invoke-RestMethod -Method Put -Uri http://127.0.0.1:8080/api/settings/ai -Body '{"heavy_max_parallel":8}'"#,
        ] {
            assert!(bypasses(c), "expected refused: {c}");
        }
    }

    #[test]
    fn dropping_or_replacing_the_chat_token_is_caught() {
        for c in [
            "env -u PPM_CHAT_TOKEN ppm projects list",
            "env --unset=PPM_CHAT_TOKEN ppm git status -p demo",
            "unset PPM_CHAT_TOKEN; ppm projects list",
            "unset -v 'PPM_CHAT_TOKEN' && ppm ext list",
            "export -n PPM_CHAT_TOKEN; ppm projects list",
            "PPM_CHAT_TOKEN= ppm projects list",
            "PPM_CHAT_TOKEN=other ppm projects list",
            "export PPM_CHAT_TOKEN=abc && ppm chat send x hi",
            "Remove-Item Env:PPM_CHAT_TOKEN; ppm projects list",
            r"del env:\PPM_CHAT_TOKEN & ppm projects list",
            "$env:PPM_CHAT_TOKEN = ''; ppm projects list",
            "$env:PPM_CHAT_TOKEN=$null; ppm.exe projects list",
            r#"cmd /c "set PPM_CHAT_TOKEN=&& ppm projects list""#,
            "[Environment]::SetEnvironmentVariable('PPM_CHAT_TOKEN', $null); ppm projects list",
            // A cleared environment drops both marks, whatever the subcommand.
            "env -i PATH=$PATH ppm projects list",
            "env - HOME=$HOME ppm.exe git status -p demo",
        ] {
            assert!(bypasses(c), "expected refused: {c}");
        }
        // Reading the token's presence, naming it in a search, or a test account's own scratch PPM is fine.
        for c in [
            "echo ${PPM_CHAT_TOKEN:+set}",
            "rg -n PPM_CHAT_TOKEN ppm-server/src",
            "env | grep -c PPM_CHAT",
            "sudo -u ppmsvc ppm projects list",
            "env -i PATH=$PATH cargo test -p ppm-server",
        ] {
            assert!(!bypasses(c), "expected allowed: {c}");
        }
    }

    #[test]
    fn reading_the_mark_working_on_ppm_code_and_the_plain_cli_pass() {
        for c in [
            "echo $PPM_AI_CHAT",
            "ppm config set ai.memory_block_free_gb 12",
            "ppm config get ai.memory_block_free_gb",
            "ppm ai get",
            "rg -n memory_block_free_gb ppm-server/src",
            "git grep -n PPM_AI_CHAT -- src",
            "grep -rn heavy_max_parallel src/web",
            "curl http://127.0.0.1:8080/api/settings/ai",
            "env | grep PPM",
            "sudo apt-get install ripgrep",
            "npx tsc --noEmit",
        ] {
            assert!(!bypasses(c), "expected allowed: {c}");
        }
    }
}
