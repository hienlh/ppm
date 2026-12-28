//! Commands that would get a chat past PPM's memory guard from its own shell, refused by the machine guard in every
//! chat (Claude's PreToolUse hook in every mode, Codex's command approvals).
//!
//! PPM marks every chat's shell with `PPM_AI_CHAT=1`; the `ppm` CLI then sends `X-PPM-AI-Chat: 1`, and the server
//! refuses a chat lowering `ai.memory_block_free_gb` (`memory_guard::config::lowered_floor_refusal`). That refusal
//! holds only while the mark does, so a command that drops or changes the mark, runs `ppm config|ai` in a cleared
//! environment, or writes the guard's settings straight to PPM's HTTP API is refused here.
//!
//! Text-based, like the database rule: a script whose command line shows none of this is not seen. The rule the user
//! set for chats stays: never run a job through a script to get past the memory guard.

use regex::Regex;
use std::sync::OnceLock;

fn tamper_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let parts = [
            // `PPM_AI_CHAT=0 ppm …`, `$env:PPM_AI_CHAT = ''`, `set PPM_AI_CHAT=`, `export PPM_AI_CHAT=`.
            r"\bppm_ai_chat\s*=",
            // `unset PPM_AI_CHAT`, `export -n PPM_AI_CHAT`.
            r#"\bunset\s+(-[vf]\s+)?['"]?ppm_ai_chat\b"#,
            r"\bexport\s+-n\s+ppm_ai_chat\b",
            // `env -u PPM_AI_CHAT …`, `env --unset=PPM_AI_CHAT …`.
            r#"(\s-u\s*|--unset[= ])['"]?ppm_ai_chat\b"#,
            // `Remove-Item Env:PPM_AI_CHAT`, `del env:\PPM_AI_CHAT`, `Clear-Item Env:PPM_AI_CHAT`.
            r#"\b(remove-item|ri|del|rm|erase|clear-item|cli)\b[^;|&]*\benv:\\?ppm_ai_chat\b"#,
            // `[Environment]::SetEnvironmentVariable('PPM_AI_CHAT', …)`.
            r#"setenvironmentvariable\(\s*['"]ppm_ai_chat"#,
        ];
        Regex::new(&format!("(?i){}", parts.join("|"))).expect("tamper_re")
    })
}

/// `ppm config …` / `ppm ai …` run where the mark cannot reach: a cleared environment or another user.
fn cleared_ppm_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(\benv\s+(\S+\s+)*?(-i|--ignore-environment|-)(\s|$)|\b(sudo|doas|su|runas|pkexec)\b|start-process\b[^;|&]*-usenewenvironment)[^;|&]*\bppm(\.exe|\.cmd)?\s+(config|ai)\b",
        )
        .expect("cleared_ppm_re")
    })
}

/// The guard's own settings written straight to PPM's settings API.
fn direct_write(lower: &str) -> bool {
    lower.contains("/api/settings")
        && ["memory_block_free_gb", "heavy_max_parallel", "heavy_gate_enabled", "heavy_jobs_max", "memory_warn_free_gb"]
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
            r#"curl -X PUT http://127.0.0.1:8080/api/settings/ai -d '{"heavy_gate_enabled":false}'"#,
            r#"curl -X PUT http://127.0.0.1:8080/api/settings/ai -d '{"heavy_jobs_max":0}'"#,
            r#"Invoke-RestMethod -Method Put -Uri http://127.0.0.1:8080/api/settings/ai -Body '{"heavy_max_parallel":8}'"#,
        ] {
            assert!(bypasses(c), "expected refused: {c}");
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
