//! One Telegram bot as the Assistant's bridge talks to it (`telegram-bot-client.ts`): long-polling for messages and
//! button presses, sending and editing HTML messages, inline keyboards.
//!
//! Telegram's limits are handled here so no caller has to: a 429 is waited out once (Telegram says how long), a message
//! Telegram cannot parse as HTML is resent as plain text rather than lost, and repeated edits of one message are spaced
//! out. A failure that may still have delivered the message (a timeout, a dropped connection, a cut-off 2xx, a 504) is
//! marked `maybe_sent`, because the Bot API has no idempotency key and a blind retry duplicates it.
//! The token is in every URL, so nothing here logs a URL or a raw transport error.
use super::ports::BoxFut;
use crate::notifications::{http, telegram as base};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    /// None when Telegram was never reached.
    pub error_code: Option<i64>,
    pub description: String,
    pub retry_after: Option<u64>,
    pub maybe_sent: bool,
}

pub type Reply = Result<Value, Failure>;

/// One upload: `sendDocument` or `sendAudio` with one file, or `sendMediaGroup` with several, each
/// file a form field the `media` JSON names as `attach://<field>`.
#[derive(Clone, Debug)]
pub struct Upload {
    pub method: &'static str,
    pub chat_id: String,
    pub files: Vec<UploadFile>,
    /// A single file's caption (HTML); a group's captions are inside `media`.
    pub caption: Option<String>,
    /// `sendMediaGroup` only: the items, as JSON.
    pub media: Option<String>,
    pub reply_to: Option<i64>,
    pub silent: bool,
    /// `sendVoice` only: the length in whole seconds, so the client draws it before downloading anything.
    pub duration: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct UploadFile {
    pub field: String,
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// One item of a `sendMediaGroup`.
#[derive(Clone, Debug)]
pub struct GroupItem {
    pub as_: super::media::MediaAs,
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub caption: Option<String>,
}

/// One Bot API call, answered with Telegram's JSON (`{ok,result}` or `{ok:false,error_code,...}`).
pub trait Transport: Send + Sync {
    fn call(&self, method: &str, body: Value, timeout_s: u64) -> BoxFut<Result<Value, Failure>>;
    /// The bytes of a file `getFile` named a path for; refused over `max_bytes`.
    fn download(&self, _path: &str, _max_bytes: u64) -> BoxFut<Result<Vec<u8>, Failure>> {
        Box::pin(async { Err(Failure { error_code: None, description: "file downloads are not available".into(), retry_after: None, maybe_sent: false }) })
    }
    /// Uploads files with `sendDocument`, `sendAudio` or `sendMediaGroup`.
    fn upload(&self, _upload: Upload, _timeout_s: u64) -> BoxFut<Result<Value, Failure>> {
        Box::pin(async { Err(Failure { error_code: None, description: "file uploads are not available".into(), retry_after: None, maybe_sent: false }) })
    }
}

/// A path `getFile` returns looks like `photos/file_12.jpg`; anything else is not fetched.
fn file_path_ok(path: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut segments = path.split('/');
    let first_ok = segments.next().is_some_and(|s| !s.is_empty() && s.chars().all(word));
    first_ok && segments.all(|s| !s.is_empty() && s != ".." && s.chars().all(|c| word(c) || c == '.'))
}

pub struct Curl {
    pub token: String,
}

/// curl's own error numbers: a request that was sent and then lost (timeout 28, empty reply 52, receive failure 56,
/// partial file 18, closed connection 55 on send) may well have arrived; a refused connection (7) or DNS failure (6) did not.
fn network_maybe_sent(said: &str) -> bool {
    ["(28)", "(52)", "(56)", "(18)", "(55)"].iter().any(|code| said.starts_with(code))
}

impl Transport for Curl {
    fn download(&self, path: &str, max_bytes: u64) -> BoxFut<Result<Vec<u8>, Failure>> {
        let (me, path) = (Curl { token: self.token.clone() }, path.to_owned());
        Box::pin(async move { me.fetch(&path, max_bytes).await })
    }
    fn upload(&self, upload: Upload, timeout_s: u64) -> BoxFut<Result<Value, Failure>> {
        let url = format!("{}/bot{}/{}", base::api_base(), self.token, upload.method);
        let token = self.token.clone();
        Box::pin(async move {
            let reply_params = upload
                .reply_to
                .map(|id| json!({"message_id": id, "allow_sending_without_reply": true}).to_string());
            let duration = upload.duration.map(|d| d.to_string());
            let mut parts = vec![http::FormPart::Text {
                name: "chat_id",
                value: &upload.chat_id,
            }];
            if upload.silent {
                parts.push(http::FormPart::Text {
                    name: "disable_notification",
                    value: "true",
                });
            }
            if let Some(ref rp) = reply_params {
                parts.push(http::FormPart::Text {
                    name: "reply_parameters",
                    value: rp,
                });
            }
            if let Some(ref caption) = upload.caption {
                parts.push(http::FormPart::Text {
                    name: "caption",
                    value: caption,
                });
                parts.push(http::FormPart::Text {
                    name: "parse_mode",
                    value: "HTML",
                });
            }
            if let Some(ref media) = upload.media {
                parts.push(http::FormPart::Text { name: "media", value: media });
            }
            if let Some(ref d) = duration {
                parts.push(http::FormPart::Text { name: "duration", value: d });
            }
            for f in &upload.files {
                parts.push(http::FormPart::File {
                    name: &f.field,
                    filename: &f.filename,
                    mime: &f.mime,
                    bytes: &f.bytes,
                });
            }
            let reply = http::post_multipart(&url, &parts, timeout_s)
                .await
                .map_err(|e| {
                    let said = base::scrub(&e, &token);
                    Failure { error_code: None, maybe_sent: network_maybe_sent(&said), description: said, retry_after: None }
                })?;
            match serde_json::from_slice::<Value>(&reply.body) {
                Ok(v) if v.is_object() => Ok(v),
                _ if (200..300).contains(&reply.status) || reply.status == 504 => Err(Failure {
                    error_code: None,
                    description: format!("answer cut off (HTTP {})", reply.status),
                    retry_after: None,
                    maybe_sent: true,
                }),
                _ => Err(Failure {
                    error_code: Some(reply.status as i64),
                    description: format!("not a Bot API answer (HTTP {})", reply.status),
                    retry_after: None,
                    maybe_sent: false,
                }),
            }
        })
    }
    fn call(&self, method: &str, body: Value, timeout_s: u64) -> BoxFut<Result<Value, Failure>> {
        let url = format!("{}/bot{}/{}", base::api_base(), self.token, method);
        let token = self.token.clone();
        Box::pin(async move {
            let reply = http::request("POST", &url, &[("Content-Type", "application/json")], Some(&body.to_string()), timeout_s)
                .await
                .map_err(|e| {
                    let said = base::scrub(&e, &token);
                    Failure { error_code: None, maybe_sent: network_maybe_sent(&said), description: said, retry_after: None }
                })?;
            match serde_json::from_slice::<Value>(&reply.body) {
                Ok(v) if v.is_object() => Ok(v),
                _ if (200..300).contains(&reply.status) || reply.status == 504 => Err(Failure {
                    error_code: None,
                    description: format!("answer cut off (HTTP {})", reply.status),
                    retry_after: None,
                    maybe_sent: true,
                }),
                _ => Err(Failure {
                    error_code: Some(reply.status as i64),
                    description: format!("not a Bot API answer (HTTP {})", reply.status),
                    retry_after: None,
                    maybe_sent: false,
                }),
            }
        })
    }
}

impl Curl {
    async fn fetch(&self, path: &str, max_bytes: u64) -> Result<Vec<u8>, Failure> {
        let url = format!("{}/file/bot{}/{}", base::api_base(), self.token, path);
        let nothing = |description: String, error_code: Option<i64>| Failure { error_code, description, retry_after: None, maybe_sent: false };
        // curl's own refusal of a file over the cap (error 63) is the same answer as counting the bytes.
        let reply = http::send_capped("GET", &url, &[], None, 60, false, max_bytes).await.map_err(|e| {
            let said = base::scrub(&e, &self.token);
            nothing(if said.starts_with("(63)") { "file too large".into() } else { said }, None)
        })?;
        if !(200..300).contains(&reply.status) {
            return Err(nothing(format!("download failed ({})", reply.status), Some(reply.status as i64)));
        }
        if reply.body.len() as u64 > max_bytes {
            return Err(nothing("file too large".into(), None));
        }
        Ok(reply.body)
    }
}

#[derive(Default, Clone)]
pub struct SendOptions {
    pub reply_markup: Option<Value>,
    pub reply_to: Option<i64>,
    pub silent: bool,
}

pub struct Options {
    pub edit_interval: Duration,
    pub max_retry_after_s: u64,
    pub request_timeout_s: u64,
    pub send_timeout_s: u64,
    /// How a wait is taken; a test shrinks it.
    pub scale: fn(Duration) -> Duration,
}
impl Default for Options {
    fn default() -> Self {
        Self { edit_interval: Duration::from_secs(1), max_retry_after_s: 30, request_timeout_s: 10, send_timeout_s: 30, scale: |d| d }
    }
}

pub struct Client {
    transport: Arc<dyn Transport>,
    options: Options,
    bot_id: String,
    last_edit: Mutex<HashMap<String, Instant>>,
    scrubber: Option<crate::vault::scrubber::TurnSecretScrubber>,
}

/// Telegram's HTML subset, turned into the text it reads as: tags dropped, entities decoded.
pub fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

fn failure(v: &Value) -> Failure {
    Failure {
        error_code: v["error_code"].as_i64(),
        description: v["description"].as_str().unwrap_or("no description").to_owned(),
        retry_after: v["parameters"]["retry_after"].as_u64(),
        maybe_sent: false,
    }
}

impl Client {
    pub fn new(token: &str, transport: Arc<dyn Transport>, options: Options) -> Self {
        let bot_id = token.split(':').next().unwrap_or("").to_owned();
        Self { transport, options, bot_id, last_edit: Mutex::default(), scrubber: None }
    }
    pub fn curl(token: &str) -> Self {
        Self::new(token, Arc::new(Curl { token: token.to_owned() }), Options::default())
    }
    pub fn curl_with_scrubber(token: &str, scrubber: crate::vault::scrubber::TurnSecretScrubber) -> Self {
        let mut client = Self::curl(token);
        client.scrubber = Some(scrubber);
        client
    }
    /// The bot's id: the digits before the token's colon. Safe to log.
    pub fn bot_id(&self) -> &str {
        &self.bot_id
    }

    fn without_vault_values(&self, body: &Value) -> Value {
        let Some(scrubber) = &self.scrubber else {
            return body.clone();
        };
        if !scrubber.any() {
            return body.clone();
        }
        let mut out = body.clone();
        if let Some(obj) = out.as_object_mut() {
            for key in ["text", "caption"] {
                if let Some(s) = obj.get(key).and_then(Value::as_str) {
                    let scrubbed = scrubber.scrub_telegram_html(s);
                    if scrubbed != s {
                        obj.insert(key.into(), Value::String(scrubbed));
                    }
                }
            }
        }
        out
    }

    async fn once(&self, method: &str, body: &Value, timeout_s: u64) -> Reply {
        let payload = self.without_vault_values(body);
        let v = self.transport.call(method, payload, timeout_s).await?;
        if v["ok"] == true { Ok(v["result"].clone()) } else { Err(failure(&v)) }
    }

    /// One call with the single 429 wait.
    async fn call(&self, method: &str, body: Value, timeout_s: u64) -> Reply {
        let mut res = self.once(method, &body, timeout_s).await;
        if let Err(f) = &res {
            if f.error_code == Some(429) && f.retry_after.is_some_and(|s| s <= self.options.max_retry_after_s) {
                tokio::time::sleep((self.options.scale)(Duration::from_secs(f.retry_after.unwrap()))).await;
                res = self.once(method, &body, timeout_s).await;
            }
        }
        if let Err(f) = &res {
            if f.error_code.is_some() && method != "getUpdates" {
                log_warn!("telegram", "{method} failed: {} {}", f.error_code.unwrap(), f.description);
            }
        }
        res
    }

    /// A text call: a message Telegram cannot parse as HTML goes again as plain text.
    async fn text_call(&self, method: &str, mut body: Value, timeout_s: u64) -> Reply {
        let res = self.call(method, body.clone(), timeout_s).await;
        if let Err(f) = &res {
            if f.error_code == Some(400) && f.description.to_ascii_lowercase().contains("can't parse entities") {
                log_warn!("telegram", "{method}: Telegram could not parse the HTML; sending it as plain text");
                body["text"] = json!(strip_html(body["text"].as_str().unwrap_or("")));
                body.as_object_mut().unwrap().remove("parse_mode");
                return self.call(method, body, timeout_s).await;
            }
        }
        res
    }

    /// Long-poll for messages and button presses. `offset` confirms every update before it.
    pub async fn get_updates(&self, offset: i64, timeout_s: u64) -> Reply {
        self.once("getUpdates", &json!({"offset":offset,"timeout":timeout_s,"allowed_updates":["message","callback_query"]}), timeout_s + 10).await
    }

    pub async fn send_message(&self, chat_id: &str, html: &str, options: &SendOptions) -> Reply {
        let mut body = json!({"chat_id":chat_id,"text":html,"parse_mode":"HTML","link_preview_options":{"is_disabled":true}});
        if let Some(m) = &options.reply_markup {
            body["reply_markup"] = m.clone();
        }
        if let Some(id) = options.reply_to {
            body["reply_parameters"] = json!({"message_id":id,"allow_sending_without_reply":true});
        }
        if options.silent {
            body["disable_notification"] = json!(true);
        }
        self.text_call("sendMessage", body, self.options.send_timeout_s).await
    }

    /// Replace a message's text. An edit within the interval of the last one to the same message is skipped
    /// (`Ok(None)`: throttled) unless `last`; "message is not modified" counts as success.
    pub async fn edit_message_text(&self, chat_id: &str, message_id: i64, html: &str, markup: Option<&Value>, last: bool) -> Result<Option<()>, Failure> {
        let key = format!("{chat_id}:{message_id}");
        {
            let mut seen = self.last_edit.lock().unwrap();
            let now = Instant::now();
            if !last && seen.get(&key).is_some_and(|at| now.duration_since(*at) < self.options.edit_interval) {
                return Ok(None);
            }
            if seen.len() > 500 {
                seen.retain(|_, at| now.duration_since(*at) < Duration::from_secs(60));
            }
            seen.insert(key, now);
        }
        let mut body = json!({"chat_id":chat_id,"message_id":message_id,"text":html,"parse_mode":"HTML","link_preview_options":{"is_disabled":true}});
        if let Some(m) = markup {
            body["reply_markup"] = m.clone();
        }
        match self.text_call("editMessageText", body, self.options.request_timeout_s).await {
            Ok(_) => Ok(Some(())),
            Err(f) if f.description.contains("message is not modified") => Ok(Some(())),
            Err(f) => Err(f),
        }
    }

    /// Where Telegram keeps a file (`file_path`), to be fetched with `download_file`.
    pub async fn get_file(&self, file_id: &str) -> Reply {
        self.call("getFile", json!({"file_id":file_id}), self.options.request_timeout_s).await
    }

    /// A file `get_file` named a path for, refused over `max_bytes` ("file too large") or when the path is not one
    /// Telegram hands out ("unexpected file path").
    pub async fn download_file(&self, path: &str, max_bytes: u64) -> Result<Vec<u8>, Failure> {
        if !file_path_ok(path) {
            return Err(Failure { error_code: None, description: "unexpected file path".into(), retry_after: None, maybe_sent: false });
        }
        self.transport.download(path, max_bytes).await
    }

    /// Copy messages of this chat to its bottom, in order, without uploading anything again (an album stays an album).
    /// The answer is the new messages' ids, in the same order; a message that could not be copied (deleted meanwhile)
    /// is left out, so the count may be smaller.
    pub async fn copy_messages(&self, chat_id: &str, message_ids: &[i64], silent: bool) -> Result<Vec<i64>, Failure> {
        let mut body = json!({"chat_id":chat_id,"from_chat_id":chat_id,"message_ids":message_ids});
        if silent {
            body["disable_notification"] = json!(true);
        }
        let res = self.call("copyMessages", body, self.options.request_timeout_s).await?;
        Ok(res.as_array().map(|a| a.iter().filter_map(|m| m["message_id"].as_i64()).collect()).unwrap_or_default())
    }

    pub async fn delete_message(&self, chat_id: &str, message_id: i64) -> Reply {
        self.call("deleteMessage", json!({"chat_id":chat_id,"message_id":message_id}), self.options.request_timeout_s).await
    }

    pub async fn answer_callback_query(&self, id: &str, text: Option<&str>) -> Reply {
        let mut body = json!({"callback_query_id":id});
        if let Some(t) = text {
            body["text"] = json!(t.chars().take(200).collect::<String>());
        }
        self.call("answerCallbackQuery", body, self.options.request_timeout_s).await
    }

    /// Replace the buttons under a message; `None` removes them.
    pub async fn edit_message_reply_markup(&self, chat_id: &str, message_id: i64, markup: Option<&Value>) -> Reply {
        self.call(
            "editMessageReplyMarkup",
            json!({"chat_id":chat_id,"message_id":message_id,"reply_markup":markup.cloned().unwrap_or(json!({"inline_keyboard":[]}))}),
            self.options.request_timeout_s,
        )
        .await
    }

    pub async fn set_my_commands(&self, commands: &[(&str, &str)]) -> Reply {
        let list: Vec<Value> = commands.iter().map(|(c, d)| json!({"command":c,"description":d})).collect();
        self.call("setMyCommands", json!({"commands":list}), self.options.request_timeout_s).await
    }

    pub async fn pin_chat_message(&self, chat_id: &str, message_id: i64) -> Reply {
        self.call(
            "pinChatMessage",
            json!({"chat_id":chat_id,"message_id":message_id,"disable_notification":true}),
            self.options.request_timeout_s,
        )
        .await
    }

    /// Take one message off the chat's pinned list; one already unpinned or gone counts as done.
    pub async fn unpin_chat_message(&self, chat_id: &str, message_id: i64) -> Reply {
        match self
            .call("unpinChatMessage", json!({"chat_id":chat_id,"message_id":message_id}), self.options.request_timeout_s)
            .await
        {
            Ok(v) => Ok(v),
            Err(f) if {
                let d = f.description.to_ascii_lowercase();
                d.contains("message to unpin not found") || d.contains("message not found") || d.contains("chat not found")
            } =>
            {
                Ok(json!(true))
            }
            Err(f) => Err(f),
        }
    }

    pub async fn send_document(
        &self,
        chat_id: &str,
        bytes: Vec<u8>,
        filename: &str,
        mime: &str,
        caption: Option<&str>,
        options: &SendOptions,
    ) -> Reply {
        self.send_one_file("sendDocument", "document", chat_id, bytes, filename, mime, caption, options).await
    }

    /// A file Telegram's player plays in place (MP3, M4A, Ogg, FLAC, WAV).
    pub async fn send_audio(
        &self,
        chat_id: &str,
        bytes: Vec<u8>,
        filename: &str,
        mime: &str,
        caption: Option<&str>,
        options: &SendOptions,
    ) -> Reply {
        self.send_one_file("sendAudio", "audio", chat_id, bytes, filename, mime, caption, options).await
    }

    /// A voice note (`sendVoice`): Ogg/Opus, which Telegram shows with a waveform and a play button. `duration_sec`
    /// lets the client draw the length before it downloads anything.
    pub async fn send_voice(
        &self,
        chat_id: &str,
        bytes: Vec<u8>,
        filename: &str,
        duration_sec: Option<f64>,
        caption: Option<&str>,
        options: &SendOptions,
    ) -> Reply {
        if bytes.is_empty() || bytes.len() as u64 > super::media::MAX_TELEGRAM_UPLOAD_BYTES {
            return Err(Failure { error_code: Some(400), description: "voice note must be 1 byte to 50 MB".into(), retry_after: None, maybe_sent: false });
        }
        let total = bytes.len() as u64;
        let upload = Upload {
            method: "sendVoice",
            chat_id: chat_id.to_owned(),
            files: vec![UploadFile { field: "voice".into(), filename: filename.to_owned(), mime: "audio/ogg".into(), bytes }],
            caption: self.clean_caption(caption),
            media: None,
            reply_to: options.reply_to,
            silent: options.silent,
            // JS `Math.max(1, Math.round(d))`.
            duration: duration_sec.filter(|d| d.is_finite()).map(|d| ((d + 0.5).floor() as i64).max(1) as u64),
        };
        self.send_upload(upload, total).await
    }

    /// 2 to 10 files of one family in one message (`media::group_media` makes the groups).
    pub async fn send_media_group(&self, chat_id: &str, items: Vec<GroupItem>, options: &SendOptions) -> Reply {
        use super::media::{MAX_TELEGRAM_ALBUM, MAX_TELEGRAM_UPLOAD_BYTES};
        if items.len() < 2 || items.len() > MAX_TELEGRAM_ALBUM || items.iter().any(|i| i.bytes.is_empty() || i.bytes.len() as u64 > MAX_TELEGRAM_UPLOAD_BYTES) {
            return Err(Failure { error_code: Some(400), description: "a media group takes 2 to 10 files of 1 byte to 50 MB".into(), retry_after: None, maybe_sent: false });
        }
        let mut media = Vec::new();
        let mut files = Vec::new();
        let mut total = 0u64;
        for (i, item) in items.into_iter().enumerate() {
            let field = format!("f{i}");
            let mut m = json!({"type": item.as_.api_type(), "media": format!("attach://{field}")});
            if let Some(c) = self.clean_caption(item.caption.as_deref()) {
                m["caption"] = json!(c);
                m["parse_mode"] = json!("HTML");
            }
            media.push(m);
            total += item.bytes.len() as u64;
            files.push(UploadFile { field, filename: item.filename, mime: mime_or_default(&item.mime), bytes: item.bytes });
        }
        let upload = Upload {
            method: "sendMediaGroup",
            chat_id: chat_id.to_owned(),
            files,
            caption: None,
            media: Some(Value::Array(media).to_string()),
            reply_to: options.reply_to,
            silent: options.silent,
            duration: None,
        };
        self.send_upload(upload, total).await
    }

    fn clean_caption(&self, caption: Option<&str>) -> Option<String> {
        caption.and_then(|c| {
            let scrubbed = match &self.scrubber {
                Some(s) if s.any() => s.scrub_telegram_html(c),
                _ => c.to_owned(),
            };
            super::markdown::split_telegram_html(&scrubbed, super::media::MAX_TELEGRAM_CAPTION)
                .into_iter()
                .next()
                .filter(|s| !s.is_empty())
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_one_file(
        &self,
        method: &'static str,
        field: &str,
        chat_id: &str,
        bytes: Vec<u8>,
        filename: &str,
        mime: &str,
        caption: Option<&str>,
        options: &SendOptions,
    ) -> Reply {
        if bytes.is_empty() || bytes.len() as u64 > super::media::MAX_TELEGRAM_UPLOAD_BYTES {
            return Err(Failure {
                error_code: Some(400),
                description: format!("file must be 1 byte to 50 MB for {method}"),
                retry_after: None,
                maybe_sent: false,
            });
        }
        let total = bytes.len() as u64;
        let upload = Upload {
            method,
            chat_id: chat_id.to_owned(),
            files: vec![UploadFile { field: field.to_owned(), filename: filename.to_owned(), mime: mime_or_default(mime), bytes }],
            caption: self.clean_caption(caption),
            media: None,
            reply_to: options.reply_to,
            silent: options.silent,
            duration: None,
        };
        self.send_upload(upload, total).await
    }

    async fn send_upload(&self, upload: Upload, total_bytes: u64) -> Reply {
        let timeout_s = (60 + total_bytes.div_ceil(200 * 1024)).min(600);
        let method = upload.method;
        let once = |u: Upload| async move {
            let v = self.transport.upload(u, timeout_s).await?;
            if v["ok"] == true { Ok(v["result"].clone()) } else { Err(failure(&v)) }
        };
        let mut res = once(upload.clone()).await;
        if let Err(f) = &res {
            if f.error_code == Some(429) && f.retry_after.is_some_and(|s| s <= self.options.max_retry_after_s) {
                tokio::time::sleep((self.options.scale)(Duration::from_secs(f.retry_after.unwrap()))).await;
                res = once(upload).await;
            }
        }
        if let Err(f) = &res {
            if let Some(code) = f.error_code {
                log_warn!("telegram", "{method} failed: {code} {}", f.description);
            }
        }
        res
    }
}

fn mime_or_default(mime: &str) -> String {
    if mime.is_empty() { "application/octet-stream".into() } else { mime.to_owned() }
}

#[cfg(test)]
pub mod fake {
    use super::*;

    /// Scripted answers by method, and a record of every call.
    #[derive(Default)]
    pub struct Fake {
        pub calls: Mutex<Vec<(String, Value)>>,
        answers: Mutex<HashMap<String, Vec<Result<Value, Failure>>>>,
        next_id: Mutex<i64>,
        /// file_id -> (file_path, bytes): what `getFile` and the file URL answer.
        files: Mutex<HashMap<String, (String, Vec<u8>)>>,
    }
    impl Fake {
        pub fn add_file(&self, file_id: &str, path: &str, bytes: &[u8]) {
            self.files.lock().unwrap().insert(file_id.to_owned(), (path.to_owned(), bytes.to_vec()));
        }
        pub fn new() -> Arc<Self> {
            Arc::new(Self { next_id: Mutex::new(100), ..Default::default() })
        }
        /// The next call of `method` gets this (then the default).
        pub fn script(&self, method: &str, answer: Result<Value, Failure>) {
            self.answers.lock().unwrap().entry(method.to_owned()).or_default().push(answer);
        }
        pub fn sent(&self, method: &str) -> Vec<Value> {
            self.calls.lock().unwrap().iter().filter(|(m, _)| m == method).map(|(_, b)| b.clone()).collect()
        }
        pub fn texts(&self) -> Vec<String> {
            self.sent("sendMessage").iter().map(|b| b["text"].as_str().unwrap_or("").to_owned()).collect()
        }
    }
    impl Transport for Fake {
        fn upload(&self, upload: Upload, _timeout_s: u64) -> BoxFut<Result<Value, Failure>> {
            let method = upload.method;
            let mut body = json!({"chat_id": upload.chat_id});
            match upload.media {
                Some(ref media) => {
                    body["media"] = serde_json::from_str(media).unwrap_or(Value::Null);
                    body["files"] = upload.files.iter().map(|f| json!({"field": f.field, "filename": f.filename, "mime": f.mime, "bytes": f.bytes.len()})).collect();
                }
                None => {
                    let f = &upload.files[0];
                    body["filename"] = json!(f.filename);
                    body["mime"] = json!(f.mime);
                    body["bytes"] = json!(f.bytes.len());
                }
            }
            if let Some(c) = upload.caption {
                body["caption"] = json!(c);
                body["parse_mode"] = json!("HTML");
            }
            if let Some(id) = upload.reply_to {
                body["reply_parameters"] = json!({"message_id": id, "allow_sending_without_reply": true});
            }
            if upload.silent {
                body["disable_notification"] = json!(true);
            }
            if let Some(d) = upload.duration {
                body["duration"] = json!(d);
            }
            let count = upload.files.len();
            self.calls.lock().unwrap().push((method.to_owned(), body));
            let scripted = {
                let mut all = self.answers.lock().unwrap();
                all.get_mut(method).filter(|v| !v.is_empty()).map(|v| v.remove(0))
            };
            let default = {
                let mut id = self.next_id.lock().unwrap();
                let mut sent = Vec::new();
                for _ in 0..count {
                    *id += 1;
                    sent.push(json!({"message_id":*id}));
                }
                if method == "sendMediaGroup" { json!({"ok":true,"result":sent}) } else { json!({"ok":true,"result":sent[0]}) }
            };
            Box::pin(async move { scripted.unwrap_or(Ok(default)) })
        }
        fn download(&self, path: &str, max_bytes: u64) -> BoxFut<Result<Vec<u8>, Failure>> {
            let found = self.files.lock().unwrap().values().find(|(p, _)| p == path).map(|(_, b)| b.clone());
            Box::pin(async move {
                match found {
                    None => Err(Failure { error_code: Some(404), description: "download failed (404)".into(), retry_after: None, maybe_sent: false }),
                    Some(b) if b.len() as u64 > max_bytes => Err(Failure { error_code: None, description: "file too large".into(), retry_after: None, maybe_sent: false }),
                    Some(b) => Ok(b),
                }
            })
        }
        fn call(&self, method: &str, body: Value, _timeout_s: u64) -> BoxFut<Result<Value, Failure>> {
            let asked_file = (method == "getFile").then(|| body["file_id"].as_str().unwrap_or("").to_owned());
            self.calls.lock().unwrap().push((method.to_owned(), body));
            let scripted = {
                let mut all = self.answers.lock().unwrap();
                all.get_mut(method).filter(|v| !v.is_empty()).map(|v| v.remove(0))
            };
            let default = if method == "getUpdates" {
                json!({"ok":true,"result":[]})
            } else if let Some(id) = asked_file {
                match self.files.lock().unwrap().get(&id) {
                    Some((path, bytes)) => json!({"ok":true,"result":{"file_id":id,"file_unique_id":format!("u-{id}"),"file_size":bytes.len(),"file_path":path}}),
                    None => json!({"ok":false,"error_code":400,"description":"Bad Request: invalid file_id"}),
                }
            } else if method == "sendMessage" {
                let mut id = self.next_id.lock().unwrap();
                *id += 1;
                json!({"ok":true,"result":{"message_id":*id}})
            } else if method == "copyMessages" {
                let count = self.calls.lock().unwrap().last().and_then(|(_, b)| b["message_ids"].as_array().map(Vec::len)).unwrap_or(0);
                let mut id = self.next_id.lock().unwrap();
                let made: Vec<Value> = (0..count)
                    .map(|_| {
                        *id += 1;
                        json!({"message_id":*id})
                    })
                    .collect();
                json!({"ok":true,"result":made})
            } else {
                json!({"ok":true,"result":true})
            };
            let long_poll = method == "getUpdates";
            Box::pin(async move {
                if long_poll {
                    // A real long poll waits; an instant answer would spin the poller's loop.
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                scripted.unwrap_or(Ok(default))
            })
        }
    }
    pub fn client(fake: &Arc<Fake>) -> Client {
        Client::new("1:x", fake.clone(), Options { scale: |_| Duration::ZERO, ..Default::default() })
    }
    /// A client whose edits are not spaced, for code that edits one message in quick succession.
    pub fn unthrottled(fake: &Arc<Fake>) -> Client {
        Client::new("1:x", fake.clone(), Options { scale: |_| Duration::ZERO, edit_interval: Duration::ZERO, ..Default::default() })
    }
    pub fn limited(retry_after: u64) -> Result<Value, Failure> {
        Ok(json!({"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":retry_after}}))
    }
    pub fn refused(code: i64, description: &str) -> Result<Value, Failure> {
        Ok(json!({"ok":false,"error_code":code,"description":description}))
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;

    #[tokio::test]
    async fn a_429_is_waited_out_once() {
        let fake = Fake::new();
        fake.script("sendMessage", limited(2));
        let ok = client(&fake).send_message("5", "hi", &SendOptions::default()).await;
        assert!(ok.is_ok());
        assert_eq!(fake.sent("sendMessage").len(), 2);
        fake.script("sendMessage", limited(2));
        fake.script("sendMessage", limited(2));
        assert_eq!(client(&fake).send_message("5", "hi", &SendOptions::default()).await.unwrap_err().error_code, Some(429));
        let long = Fake::new();
        long.script("sendMessage", limited(31));
        assert!(client(&long).send_message("5", "hi", &SendOptions::default()).await.is_err());
        assert_eq!(long.sent("sendMessage").len(), 1, "a wait over 30 s is the queue's to sleep, not the client's");
    }
    #[tokio::test]
    async fn unparseable_html_goes_again_as_plain_text() {
        let fake = Fake::new();
        fake.script("sendMessage", refused(400, "Bad Request: can't parse entities: Unsupported start tag"));
        client(&fake).send_message("5", "<b>a</b> &amp; b", &SendOptions::default()).await.unwrap();
        let calls = fake.sent("sendMessage");
        assert_eq!(calls[1]["text"], "a & b");
        assert!(calls[1].get("parse_mode").is_none());
    }
    #[tokio::test]
    async fn edits_of_one_message_are_spaced_unless_final() {
        let fake = Fake::new();
        let c = client(&fake);
        assert_eq!(c.edit_message_text("5", 9, "a", None, false).await.unwrap(), Some(()));
        assert_eq!(c.edit_message_text("5", 9, "b", None, false).await.unwrap(), None);
        assert_eq!(c.edit_message_text("5", 9, "c", None, true).await.unwrap(), Some(()));
        assert_eq!(c.edit_message_text("5", 10, "d", None, false).await.unwrap(), Some(()));
        fake.script("editMessageText", refused(400, "Bad Request: message is not modified"));
        assert_eq!(c.edit_message_text("5", 11, "e", None, true).await.unwrap(), Some(()));
    }
    #[test]
    fn curl_errors_say_whether_the_request_may_have_arrived() {
        for sent in ["(28) Operation timed out", "(52) Empty reply from server", "(56) Recv failure"] {
            assert!(network_maybe_sent(sent), "{sent}");
        }
        for not in ["(7) Failed to connect", "(6) Could not resolve host", "request failed"] {
            assert!(!network_maybe_sent(not), "{not}");
        }
        assert_eq!(strip_html("<b>x</b> &lt;y&gt;"), "x <y>");
    }
}
