//! Codex asking whether an MCP tool may run (`codex-mcp-approval.ts`), recognised so the chat's
//! approval pipeline answers or shows it like any other approval. The user's own servers are set to
//! ask before every call (`default_tools_approval_mode = "prompt"`, see [`prompt_config`]), and
//! codex delivers the question in one of two shapes:
//!  - `mcpServer/elicitation/request`, a form with no fields whose `_meta.codex_approval_kind`
//!    starts `mcp_tool_call`, answered with `accept` / `decline` / `cancel`;
//!  - `item/tool/requestUserInput` with one question whose id starts `mcp_tool_call_approval`,
//!    answered by picking one of its options.
//! Only a one-time allow is ever sent, never "allow for the session" or "always", so every call
//! asks again.

use serde_json::{json, Map, Value};
use std::sync::OnceLock;

use regex::Regex;

use crate::basic::appearance::js_trim;

const APPROVAL_QUESTION_PREFIX: &str = "mcp_tool_call_approval";

#[derive(Clone, Debug, PartialEq)]
pub enum CodexMcpApproval {
    Elicitation { tool: String, input: Value },
    Question { tool: String, input: Value, question_id: String, allow: String, deny: Option<String> },
}

impl CodexMcpApproval {
    /// The card's tool label: `mcp__<server>__<tool>`, or "MCP tool" when the question names no server.
    pub fn tool(&self) -> &str {
        match self {
            Self::Elicitation { tool, .. } | Self::Question { tool, .. } => tool,
        }
    }

    /// The card's input, every string redacted and capped (`redactFields`).
    pub fn card_input(&self) -> Value {
        match self {
            Self::Elicitation { input, .. } | Self::Question { input, .. } => super::codex_redact::redact_fields(input),
        }
    }

    /// Codex's answer (`codexMcpApprovalResponse`): a one-time allow, a decline, or — for a
    /// request PPM drops unanswered by a person — a cancel.
    pub fn response(&self, approved: bool, aborted: bool) -> Value {
        match self {
            Self::Elicitation { .. } => json!({
                "action": if approved { "accept" } else if aborted { "cancel" } else { "decline" },
                "content": if approved { json!({}) } else { Value::Null },
                "_meta": Value::Null,
            }),
            Self::Question { question_id, allow, deny, .. } => {
                let answer = if approved { Some(allow) } else { deny.as_ref() };
                let answers: Vec<&String> = answer.into_iter().collect();
                let mut by_id = Map::new();
                by_id.insert(question_id.clone(), json!({ "answers": answers }));
                json!({ "answers": by_id })
            }
        }
    }
}

/// How a Codex approval waiting on PPM is answered: the legacy `approved`/`denied`, the v2
/// `accept`/`decline`, or an MCP tool call's own shape.
#[derive(Clone, Debug, PartialEq)]
pub enum CodexApprovalAnswer {
    Legacy,
    V2,
    Mcp(Box<CodexMcpApproval>),
    /// A `request_user_input` question card, with the questions it showed (`codex_user_input`).
    Questions(Vec<Value>),
}

impl CodexApprovalAnswer {
    /// The `result` of the JSON-RPC response for a person's (or Smart's) allow or deny. A question card answered with
    /// no answers (a decline, a withdrawn card) is an empty answer map.
    pub fn result(&self, approved: bool) -> Value {
        match self {
            Self::Legacy => json!({"decision": if approved { "approved" } else { "denied" }}),
            Self::V2 => json!({"decision": if approved { "accept" } else { "decline" }}),
            Self::Mcp(approval) => approval.response(approved, false),
            Self::Questions(questions) => super::codex_user_input::response(questions, None),
        }
    }

    /// The `result` for a card the user answered: a question card carries the answers in `cmd`, a skip carries none.
    pub fn result_for(&self, approved: bool, cmd: &Value) -> Value {
        match self {
            Self::Questions(questions) if approved => {
                let by_id = super::codex_user_input::answers_by_id(questions, cmd);
                super::codex_user_input::response(questions, Some(&by_id))
            }
            _ => self.result(approved),
        }
    }
}

fn tool_label(server: &str, tool: Option<&str>) -> String {
    match tool {
        Some(tool) => format!("mcp__{server}__{tool}"),
        None => format!("mcp__{server}"),
    }
}

fn string_field<'a>(record: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| record.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
}

/// A form whose schema asks for nothing: what a yes/no approval looks like as an elicitation.
fn asks_for_nothing(schema: Option<&Value>) -> bool {
    let Some(schema) = schema.and_then(Value::as_object) else { return true };
    schema.get("properties").and_then(Value::as_object).is_none_or(Map::is_empty)
}

/// The approval this server request carries, or `None` when it is anything else.
pub fn codex_mcp_approval(method: &str, params: &Value) -> Option<CodexMcpApproval> {
    let params = params.as_object()?;
    match method {
        "mcpServer/elicitation/request" => {
            let server = params.get("serverName").and_then(Value::as_str).unwrap_or("");
            let empty = json!({});
            let meta = params.get("_meta").filter(|m| m.is_object()).unwrap_or(&empty);
            let approval = match meta.get("codex_approval_kind").and_then(Value::as_str) {
                Some(kind) => kind.starts_with("mcp_tool_call"),
                None => params.get("mode").and_then(Value::as_str) == Some("form") && asks_for_nothing(params.get("requestedSchema")),
            };
            if server.is_empty() || !approval {
                return None;
            }
            let tool = string_field(meta, &["tool_name", "tool_title"]);
            let mut input = Map::new();
            input.insert("server".into(), json!(server));
            if let Some(tool) = tool {
                input.insert("tool".into(), json!(tool));
            }
            if let Some(message) = params.get("message").and_then(Value::as_str) {
                input.insert("message".into(), json!(message));
            }
            if let Some(arguments) = meta.get("tool_params") {
                input.insert("arguments".into(), arguments.clone());
            }
            Some(CodexMcpApproval::Elicitation { tool: tool_label(server, tool), input: Value::Object(input) })
        }
        "item/tool/requestUserInput" => {
            let questions = params.get("questions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let question = questions.iter().find(|q| {
                q.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with(APPROVAL_QUESTION_PREFIX))
            })?;
            if questions.len() != 1 {
                return None;
            }
            let labels: Vec<&str> = question
                .get("options")
                .and_then(Value::as_array)
                .map(|options| options.iter().filter_map(|o| o.get("label").and_then(Value::as_str)).filter(|l| !l.is_empty()).collect())
                .unwrap_or_default();
            let allow = labels
                .iter()
                .find(|l| **l == "Allow")
                .or_else(|| labels.iter().find(|l| js_trim(l).eq_ignore_ascii_case("allow")))?;
            let deny = labels.iter().find(|l| {
                let t = js_trim(l);
                ["cancel", "decline", "deny"].iter().any(|w| t.eq_ignore_ascii_case(w))
            });
            let text = ["header", "question"]
                .iter()
                .filter_map(|k| question.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
                .collect::<Vec<_>>()
                .join(" — ");
            // The question names the server and tool only in its wording; read them when it does.
            static SERVER: OnceLock<Regex> = OnceLock::new();
            static TOOL: OnceLock<Regex> = OnceLock::new();
            let server = SERVER
                .get_or_init(|| Regex::new(r"(?-u:\b)([A-Za-z0-9_-]+) MCP server(?-u:\b)").expect("server regex"))
                .captures(&text)
                .map(|c| c[1].to_owned());
            let tool = TOOL
                .get_or_init(|| Regex::new(r#"(?-u:\b)tool ["“']([A-Za-z0-9_.:-]+)["”']"#).expect("tool regex"))
                .captures(&text)
                .map(|c| c[1].to_owned());
            let mut input = Map::new();
            if !text.is_empty() {
                input.insert("message".into(), json!(text));
            }
            Some(CodexMcpApproval::Question {
                tool: server.map_or_else(|| "MCP tool".to_owned(), |s| tool_label(&s, tool.as_deref())),
                input: Value::Object(input),
                question_id: question["id"].as_str().unwrap_or_default().to_owned(),
                allow: (*allow).to_owned(),
                deny: deny.map(|d| (*d).to_owned()),
            })
        }
        _ => None,
    }
}

/// PPM's own MCP servers on a Codex thread, which never ask (`PPM_OWN_SERVERS`).
const PPM_OWN_SERVERS: &[&str] = &["ppm_design", "ppm_tabs", "ppm_db", "ppm_sessions", "ppm_assistant", "ppm_specs"];

/// A config Codex could not report, or one naming a server PPM cannot address safely
/// (`CodexMcpConfigUnreadableError`): the chat is refused rather than started with servers acting unasked.
#[derive(Debug)]
pub struct ConfigUnreadable(pub String);

impl ConfigUnreadable {
    /// The chat's refusal, worded as the reference's.
    pub fn refusal(&self) -> String {
        format!(
            "Codex could not report its MCP configuration ({}), so PPM cannot make your own MCP servers ask before they act, and will not start this chat. Update Codex (npm i -g @openai/codex) and try again.",
            self.0
        )
    }
}

fn safe_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

/// The MCP server names in the effective config `config/read` answered: none when it names no
/// table, a refusal on a name PPM cannot address (`readCodexMcpServerNames`).
pub fn server_names(config_read: &Value) -> Result<Vec<String>, ConfigUnreadable> {
    let names: Vec<String> = config_read
        .get("config")
        .and_then(|c| c.get("mcp_servers"))
        .and_then(Value::as_object)
        .map(|servers| servers.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(unsafe_name) = names.iter().find(|n| !safe_name(n)) {
        return Err(ConfigUnreadable(format!(
            "a server name PPM cannot address: {}; rename it in your Codex config",
            json!(unsafe_name)
        )));
    }
    Ok(names)
}

/// Asks the app-server for its effective config and reads the user's MCP server names; a
/// request that fails or takes over 15 s refuses the chat (`CONTROL_REQUEST_TIMEOUT_MS`).
pub async fn read_server_names(rpc: &mut crate::codex::Client, cwd: &std::path::Path) -> Result<Vec<String>, ConfigUnreadable> {
    let asked = tokio::time::timeout(
        std::time::Duration::from_millis(15_000),
        rpc.request("config/read", json!({"cwd": cwd, "includeLayers": false})),
    )
    .await;
    match asked {
        Ok(Ok(config)) => server_names(&config),
        Ok(Err(e)) => Err(ConfigUnreadable(e.to_string())),
        Err(_) => Err(ConfigUnreadable("codex config/read timed out after 15000ms".into())),
    }
}

/// `mcp_servers.<name>.default_tools_approval_mode = "prompt"` for each of the user's servers,
/// PPM's own left as they are (`userServersPromptConfig`).
pub fn prompt_config(names: &[String]) -> Map<String, Value> {
    names
        .iter()
        .filter(|n| safe_name(n) && !PPM_OWN_SERVERS.contains(&n.as_str()))
        .map(|n| (format!("mcp_servers.{n}.default_tools_approval_mode"), json!("prompt")))
        .collect()
}

const PROMPT_KEY_SUFFIX: &str = ".default_tools_approval_mode";

/// `planSmartMcpPrompts`, for an ordinary chat's thread/start or thread/resume `params` on a freshly
/// opened app-server: the user's own MCP servers are set to ask, so each call reaches PPM's approval
/// pipeline. Keys from an earlier app-server are dropped first (the account-switch respawn reads the
/// new one's config). Bypass with its always-ask limits off asks for nothing, so nothing is set; a
/// config Codex cannot report refuses the chat.
pub async fn plan_prompts(rpc: &mut crate::codex::Client, cwd: &std::path::Path, params: &mut Value) -> Result<(), ConfigUnreadable> {
    if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
        config.retain(|k, _| !(k.starts_with("mcp_servers.") && k.ends_with(PROMPT_KEY_SUFFIX)));
    }
    if params["sandbox"] == "danger-full-access" && params["approvalPolicy"] == "never" {
        return Ok(());
    }
    let names = read_server_names(rpc, cwd).await.inspect_err(|e| {
        log_warn!("codex", "refusing a codex chat: {}", super::codex_redact::redact_truncate(&json!(e.refusal()), 300));
    })?;
    let prompts = prompt_config(&names);
    if !prompts.is_empty() {
        if !params["config"].is_object() {
            params["config"] = json!({});
        }
        params["config"].as_object_mut().expect("config is an object").extend(prompts);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elicitation_with_a_codex_approval_kind_is_an_approval() {
        let p = json!({"serverName":"github","message":"Run it?","mode":"form","requestedSchema":{"type":"object","properties":{}},
            "_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"create_issue","tool_params":{"title":"x"}}});
        let a = codex_mcp_approval("mcpServer/elicitation/request", &p).unwrap();
        assert_eq!(a.tool(), "mcp__github__create_issue");
        assert_eq!(a.card_input(), json!({"server":"github","tool":"create_issue","message":"Run it?","arguments":{"title":"x"}}));
        assert_eq!(a.response(true, false), json!({"action":"accept","content":{},"_meta":null}));
        assert_eq!(a.response(false, false), json!({"action":"decline","content":null,"_meta":null}));
        assert_eq!(a.response(false, true), json!({"action":"cancel","content":null,"_meta":null}));
    }

    #[test]
    fn elicitation_without_a_kind_counts_only_as_an_empty_form() {
        let empty = json!({"serverName":"s","mode":"form","requestedSchema":{"properties":{}}});
        let a = codex_mcp_approval("mcpServer/elicitation/request", &empty).unwrap();
        assert_eq!(a.tool(), "mcp__s");
        assert_eq!(a.card_input(), json!({"server":"s"}));
        assert!(codex_mcp_approval("mcpServer/elicitation/request", &json!({"serverName":"s","mode":"form"})).is_some());
        let fields = json!({"serverName":"s","mode":"form","requestedSchema":{"properties":{"name":{"type":"string"}}}});
        assert!(codex_mcp_approval("mcpServer/elicitation/request", &fields).is_none());
        assert!(codex_mcp_approval("mcpServer/elicitation/request", &json!({"serverName":"s","mode":"url"})).is_none());
        // A kind that is not an MCP tool call, or no server, is never an approval.
        let other = json!({"serverName":"s","mode":"form","_meta":{"codex_approval_kind":"other"}});
        assert!(codex_mcp_approval("mcpServer/elicitation/request", &other).is_none());
        assert!(codex_mcp_approval("mcpServer/elicitation/request", &json!({"serverName":"","_meta":{"codex_approval_kind":"mcp_tool_call"}})).is_none());
        // A tool title stands in for a missing name; a `null` tool_params still counts as arguments.
        let titled = json!({"serverName":"s","_meta":{"codex_approval_kind":"mcp_tool_call_x","tool_name":"","tool_title":"Search","tool_params":null}});
        let a = codex_mcp_approval("mcpServer/elicitation/request", &titled).unwrap();
        assert_eq!(a.tool(), "mcp__s__Search");
        assert_eq!(a.card_input(), json!({"server":"s","tool":"Search","arguments":null}));
    }

    fn question(id: &str, options: &[&str], text: &str) -> Value {
        json!({"questions":[{"id":id,"header":"Approve","question":text,"options":options.iter().map(|l| json!({"label":l})).collect::<Vec<_>>()}]})
    }

    #[test]
    fn a_question_approval_names_server_and_tool_from_its_wording() {
        let p = question(
            "mcp_tool_call_approval_1",
            &["Allow", "Allow for this session", "Allow and don't ask me again", "Cancel"],
            "The github MCP server wants to run tool \"create_issue\".",
        );
        let a = codex_mcp_approval("item/tool/requestUserInput", &p).unwrap();
        assert_eq!(a.tool(), "mcp__github__create_issue");
        assert_eq!(a.card_input(), json!({"message":"Approve — The github MCP server wants to run tool \"create_issue\"."}));
        assert_eq!(a.response(true, false), json!({"answers":{"mcp_tool_call_approval_1":{"answers":["Allow"]}}}));
        assert_eq!(a.response(false, false), json!({"answers":{"mcp_tool_call_approval_1":{"answers":["Cancel"]}}}));
        assert_eq!(a.response(false, true), json!({"answers":{"mcp_tool_call_approval_1":{"answers":["Cancel"]}}}));
    }

    #[test]
    fn a_question_approval_without_deny_or_server_and_the_ones_that_are_not() {
        let p = question("mcp_tool_call_approval", &[" allow "], "Run something?");
        let a = codex_mcp_approval("item/tool/requestUserInput", &p).unwrap();
        assert_eq!(a.tool(), "MCP tool");
        assert_eq!(a.response(true, false), json!({"answers":{"mcp_tool_call_approval":{"answers":[" allow "]}}}));
        assert_eq!(a.response(false, false), json!({"answers":{"mcp_tool_call_approval":{"answers":[]}}}));
        // No Allow option, another question id, or a second question: not an approval.
        assert!(codex_mcp_approval("item/tool/requestUserInput", &question("mcp_tool_call_approval", &["Allow for this session"], "")).is_none());
        assert!(codex_mcp_approval("item/tool/requestUserInput", &question("q1", &["Allow"], "")).is_none());
        let two = json!({"questions":[{"id":"mcp_tool_call_approval","options":[{"label":"Allow"}]},{"id":"q2"}]});
        assert!(codex_mcp_approval("item/tool/requestUserInput", &two).is_none());
        assert!(codex_mcp_approval("item/commandExecution/requestApproval", &p).is_none());
        // The deny option is matched trimmed, the way ECMAScript trims (U+FEFF included).
        let p = question("mcp_tool_call_approval", &["Allow", "\u{feff}Decline"], "");
        let a = codex_mcp_approval("item/tool/requestUserInput", &p).unwrap();
        assert_eq!(a.response(false, false), json!({"answers":{"mcp_tool_call_approval":{"answers":["\u{feff}Decline"]}}}));
        assert_eq!(a.card_input(), json!({"message":"Approve"}));
    }

    #[test]
    fn every_answer_shape_allows_and_denies() {
        assert_eq!(CodexApprovalAnswer::Legacy.result(true), json!({"decision":"approved"}));
        assert_eq!(CodexApprovalAnswer::Legacy.result(false), json!({"decision":"denied"}));
        assert_eq!(CodexApprovalAnswer::V2.result(true), json!({"decision":"accept"}));
        assert_eq!(CodexApprovalAnswer::V2.result(false), json!({"decision":"decline"}));
        let p = json!({"serverName":"s","_meta":{"codex_approval_kind":"mcp_tool_call"}});
        let mcp = CodexApprovalAnswer::Mcp(Box::new(codex_mcp_approval("mcpServer/elicitation/request", &p).unwrap()));
        assert_eq!(mcp.result(true), json!({"action":"accept","content":{},"_meta":null}));
        assert_eq!(mcp.result(false), json!({"action":"decline","content":null,"_meta":null}));
        let qs = super::super::codex_user_input::normalize_request(&json!({"questions":[{"id":"a","question":"Pick?","options":[{"label":"x"}]}]}));
        let ask = CodexApprovalAnswer::Questions(qs);
        assert_eq!(ask.result_for(true, &json!({"answersById":{"a":["x"]}})), json!({"answers":{"a":{"answers":["x"]}}}));
        // A skip and a forced decline (superseded, withdrawn, mode change) answer nothing.
        assert_eq!(ask.result_for(false, &json!({"answersById":{"a":["x"]}})), json!({"answers":{}}));
        assert_eq!(ask.result(false), json!({"answers":{}}));
        assert_eq!(CodexApprovalAnswer::V2.result_for(true, &json!({})), json!({"decision":"accept"}));
    }

    #[test]
    fn card_input_is_redacted_field_by_field() {
        let p = json!({"serverName":"s","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"t","tool_params":{"token":"abcdefghijklmnop","n":3}}});
        let a = codex_mcp_approval("mcpServer/elicitation/request", &p).unwrap();
        assert_eq!(a.card_input(), json!({"server":"s","tool":"t","arguments":{"token":"***","n":3}}));
    }

    #[test]
    fn server_names_refuse_only_an_unsafe_name() {
        assert_eq!(server_names(&json!({"config":{}})).unwrap(), Vec::<String>::new());
        assert_eq!(server_names(&json!({})).unwrap(), Vec::<String>::new());
        assert_eq!(server_names(&json!({"config":{"mcp_servers":null}})).unwrap(), Vec::<String>::new());
        assert_eq!(server_names(&json!({"config":{"mcp_servers":[]}})).unwrap(), Vec::<String>::new());
        assert_eq!(server_names(&json!({"config":{"mcp_servers":{"github":{},"my-db_2":{}}}})).unwrap(), vec!["github", "my-db_2"]);
        let e = server_names(&json!({"config":{"mcp_servers":{"ok":{},"a.b":{}}}})).unwrap_err();
        assert_eq!(
            e.refusal(),
            "Codex could not report its MCP configuration (a server name PPM cannot address: \"a.b\"; rename it in your Codex config), so PPM cannot make your own MCP servers ask before they act, and will not start this chat. Update Codex (npm i -g @openai/codex) and try again."
        );
    }

    #[test]
    fn prompt_config_sets_only_the_users_servers_to_ask() {
        let names = ["github", "ppm_tabs", "ppm_sessions", "x"].map(String::from);
        let cfg = prompt_config(&names);
        assert_eq!(
            Value::Object(cfg),
            json!({"mcp_servers.github.default_tools_approval_mode":"prompt","mcp_servers.x.default_tools_approval_mode":"prompt"})
        );
    }
}
