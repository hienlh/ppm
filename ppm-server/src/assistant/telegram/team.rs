//! `/team` on Telegram (`assistant-telegram-team.ts` + `assistant-telegram-team-facts.ts`): the
//! agent org chart as one message that edits itself, with no AI turn. View only — nothing a button
//! does writes anything.
//!
//! - The deck holds only where the user is (project filter, page, the member opened); every redraw
//!   reads the chart again (`org::view_in_db`, what `GET /api/org` answers), so it never shows a
//!   member the chart no longer has.
//! - Every redraw mints the message's buttons as one new group and drops the last one, so a second
//!   press on an old keyboard is "no longer valid". Decks live in memory: after a restart a press
//!   says "send /team again".
//! - Edits go through the send queue with one key per message, so a burst of presses folds into the
//!   newest edit; the first message is sent with `resend_once: false` (`ifMaybeSent: "drop"`) — a
//!   second copy of a list that edits itself would only confuse which one is live.
//! - The command exists only while the agent org chart is switched on.
use super::{
    buttons::Codes,
    card_format::Detail,
    followup_format::{place_link, PlacedLink, OPEN_IN_PPM},
    inbound::Action,
    ports::BoxFut,
    send_queue::{edit_message_task, send_message_task, Message, SendQueue, SendTaskOptions},
    team_draw::{draw_team, find_team_row, TeamDeckView, TeamDrawContext, TeamOp, TeamPress},
    team_list::{page_of, team_project_names, team_rows, TeamRow},
};
use crate::{
    api,
    notifications::{
        self,
        format::{escape_html, notification_path, truncate_text},
    },
    Server,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

/// Most decks held at once; the oldest goes first.
pub const MAX_TEAM_DECKS: usize = 50;
pub const TEAM_GONE_TOAST: &str = "This list is no longer open — send /team again.";
pub const TEAM_OFF_TEXT: &str =
    "The team view is not available. Turn on the agent org chart in PPM first.";

type ChatLinkFn =
    Arc<dyn Fn(String, Option<String>, String) -> BoxFut<Result<String, String>> + Send + Sync>;
type BaseUrlFn = Arc<dyn Fn() -> BoxFut<Option<String>> + Send + Sync>;

pub struct TeamDeps {
    pub queue: SendQueue,
    pub codes: Arc<Codes<Action>>,
    /// Whether the agent org chart is on; tests pin it.
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The chart as `GET /api/org` answers it; tests hand in their own.
    pub load_view: Arc<dyn Fn() -> BoxFut<Result<Value, String>> + Send + Sync>,
    /// Per-member chat link override (used in tests). When `None`, `base_url` is resolved once per
    /// page and combined with `notification_path`.
    pub chat_link: Option<ChatLinkFn>,
    /// PPM's public base URL (or localhost fallback), resolved once per page on the live server.
    pub base_url: Option<BaseUrlFn>,
    /// How much of a project's members may reach the phone, by the project's folder.
    pub detail: Arc<dyn Fn(&str) -> Detail + Send + Sync>,
    /// How many merged rule lines apply to a session (`orgRuleLineCount`).
    pub rule_lines: Arc<dyn Fn(&str) -> u64 + Send + Sync>,
}

#[derive(Default)]
struct DeckLinks {
    detail: Option<PlacedLink>,
    rows: HashMap<String, String>,
}

struct TeamDeck {
    id: String,
    chat_id: String,
    message_id: Option<i64>,
    view: TeamDeckView,
    /// Pages the last drawing had, for the paging buttons.
    pages: usize,
    /// Bumped on every render, so its buttons get a group of their own.
    seq: u64,
}

#[derive(Default)]
struct DeckStore {
    map: HashMap<String, TeamDeck>,
    order: VecDeque<String>,
}

fn group_of(deck: &TeamDeck) -> String {
    format!("team:{}:{}", deck.id, deck.seq)
}

/// Edits the deck's message in place; a newer edit for the chat replaces one still waiting.
pub fn edit_team_message(
    queue: &SendQueue,
    chat_id: &str,
    message_id: i64,
    html: String,
    rows: Vec<Vec<Value>>,
) {
    let mut opts = SendTaskOptions::new("team deck");
    opts.key = Some(format!("team:{chat_id}:{message_id}"));
    queue.enqueue(
        chat_id,
        edit_message_task(
            chat_id,
            message_id,
            html,
            Some(json!({"inline_keyboard": rows})),
            opts,
            true,
        ),
    );
}

pub struct TelegramTeam {
    deps: TeamDeps,
    decks: Arc<Mutex<DeckStore>>,
    /// The newest `/team` call per chat: an older one that finishes after it is dropped.
    latest_show: Mutex<HashMap<String, u64>>,
    show_count: AtomicU64,
}

impl TelegramTeam {
    pub fn new(deps: TeamDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            decks: Arc::new(Mutex::new(DeckStore::default())),
            latest_show: Mutex::default(),
            show_count: AtomicU64::new(0),
        })
    }

    pub fn live(s: Server, queue: SendQueue, codes: Arc<Codes<Action>>) -> Arc<Self> {
        let enabled_s = s.clone();
        let view_s = s.clone();
        let base_s = s.clone();
        let detail_s = s.clone();
        let rules_s = s;
        Self::new(TeamDeps {
            queue,
            codes,
            enabled: Arc::new(move || {
                crate::storage::open_known(&enabled_s.home, Some(enabled_s.db_id))
                    .ok()
                    .and_then(|db| crate::org::is_enabled(&db).ok())
                    .unwrap_or(false)
            }),
            load_view: Arc::new(move || {
                let s = view_s.clone();
                Box::pin(async move {
                    let view_server = s.clone();
                    api::db(s, move |db| crate::org::view_in_db(db, &view_server, None))
                        .await
                        .map_err(|e| e.1)
                })
            }),
            chat_link: None,
            base_url: Some(Arc::new(move || {
                let s = base_s.clone();
                Box::pin(async move {
                    Some(
                        notifications::public_base_url(&s)
                            .await
                            .unwrap_or_else(|| format!("http://localhost:{}", notifications::port())),
                    )
                })
            })),
            detail: Arc::new(move |project_path| {
                crate::storage::open_known(&detail_s.home, Some(detail_s.db_id))
                    .ok()
                    .and_then(|db| crate::tasks::store::project_telegram_detail(&db, project_path))
                    .unwrap_or(Detail::Title)
            }),
            rule_lines: Arc::new(move |session_id| {
                crate::storage::open_known(&rules_s.home, Some(rules_s.db_id))
                    .map(|db| crate::org::rules::merged::count_rule_lines_in_db(&db, session_id))
                    .unwrap_or(0)
            }),
        })
    }

    fn enabled(&self) -> bool {
        (self.deps.enabled)()
    }

    /// `/team [project]`: a new deck, sent as a new message.
    pub fn show(
        self: &Arc<Self>,
        chat_id: &str,
        args: &str,
        reply: Arc<dyn Fn(String) + Send + Sync>,
    ) {
        let me = self.clone();
        let chat = chat_id.to_owned();
        let args = args.to_owned();
        tokio::spawn(async move {
            me.show_async(&chat, &args, reply).await;
        });
    }

    pub async fn show_async(
        self: &Arc<Self>,
        chat_id: &str,
        args: &str,
        reply: Arc<dyn Fn(String) + Send + Sync>,
    ) {
        if !self.enabled() {
            reply(escape_html(TEAM_OFF_TEXT));
            return;
        }
        let call = self.show_count.fetch_add(1, Ordering::Relaxed) + 1;
        self.latest_show.lock().unwrap().insert(chat_id.to_owned(), call);
        let view = match (self.deps.load_view)().await {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[telegram] /team failed for chat {chat_id}: {e}");
                reply("⚠️ Something went wrong; see PPM's log.".into());
                return;
            }
        };
        if self.latest_show.lock().unwrap().get(chat_id).copied() != Some(call) {
            return;
        }
        let mut project_name: Option<String> = None;
        let asked = args.trim();
        if !asked.is_empty() {
            let names = team_project_names(&view);
            let wanted = asked.to_lowercase();
            project_name = names.iter().find(|n| n.to_lowercase() == wanted).cloned();
            if project_name.is_none() {
                let list = names
                    .iter()
                    .map(|n| format!("<code>{}</code>", escape_html(n)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let suffix =
                    if list.is_empty() { String::new() } else { format!(" Try: {list}.") };
                reply(format!(
                    "No project called \"{}\" has a team.{suffix}",
                    escape_html(&truncate_text(asked, 60))
                ));
                return;
            }
        }
        // One deck per chat: an older one's buttons would only hold codes the bot's other cards need.
        self.forget_chat(chat_id);
        self.evict_oldest();
        let deck_id = uuid::Uuid::new_v4().to_string()[..12].to_owned();
        let initial_view = TeamDeckView { project_name, page: 0, detail: None };
        {
            let mut store = self.decks.lock().unwrap();
            store.order.push_back(deck_id.clone());
            store.map.insert(
                deck_id.clone(),
                TeamDeck {
                    id: deck_id.clone(),
                    chat_id: chat_id.to_owned(),
                    message_id: None,
                    view: initial_view.clone(),
                    pages: 1,
                    seq: 0,
                },
            );
        }
        let links = self.links_for(&initial_view, &view).await;
        // A newer /team (or a disconnect) replaced this deck while the links were made.
        if self.latest_show.lock().unwrap().get(chat_id).copied() != Some(call)
            || !self.decks.lock().unwrap().map.contains_key(&deck_id)
        {
            return;
        }
        let Some((html, rows)) = self.draw(&deck_id, &view, &links) else {
            return;
        };
        let markup = (!rows.is_empty()).then(|| json!({"inline_keyboard": rows}));
        let mut opts = SendTaskOptions::new("team deck");
        opts.resend_once = false;
        let decks_sent = self.decks.clone();
        let deck_id_sent = deck_id.clone();
        opts.on_sent = Some(Arc::new(move |msg_id, _silent| {
            if let Some(d) = decks_sent.lock().unwrap().map.get_mut(&deck_id_sent) {
                d.message_id = Some(msg_id);
            }
        }));
        let this_drop = self.clone();
        let deck_id_drop = deck_id;
        opts.on_dropped = Some(Arc::new(move |_why| {
            this_drop.drop_deck(&deck_id_drop);
        }));
        self.deps.queue.enqueue(
            chat_id,
            send_message_task(
                &self.deps.queue,
                chat_id,
                Message { html, markup, fallback_html: None, reply_to: None },
                opts,
            ),
        );
    }

    /// The chat was disconnected, or asked for a new deck: its decks and their buttons go.
    pub fn forget_chat(&self, chat_id: &str) {
        let groups: Vec<String> = {
            let mut store = self.decks.lock().unwrap();
            let ids: Vec<String> = store
                .map
                .values()
                .filter(|d| d.chat_id == chat_id)
                .map(|d| d.id.clone())
                .collect();
            let mut groups = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some(d) = store.map.remove(id) {
                    groups.push(group_of(&d));
                }
            }
            if !ids.is_empty() {
                let DeckStore { map, order } = &mut *store;
                order.retain(|id| map.contains_key(id));
            }
            groups
        };
        for group in groups {
            self.deps.codes.drop_group(&group);
        }
    }

    pub fn stop(&self) {
        let groups: Vec<String> = {
            let mut store = self.decks.lock().unwrap();
            let groups = store.map.values().map(group_of).collect();
            store.map.clear();
            store.order.clear();
            groups
        };
        self.latest_show.lock().unwrap().clear();
        for group in groups {
            self.deps.codes.drop_group(&group);
        }
    }

    #[cfg(test)]
    pub fn size(&self) -> usize {
        self.decks.lock().unwrap().map.len()
    }

    fn drop_deck(&self, id: &str) {
        let group = {
            let mut store = self.decks.lock().unwrap();
            let Some(deck) = store.map.remove(id) else {
                return;
            };
            store.order.retain(|x| x != id);
            group_of(&deck)
        };
        self.deps.codes.drop_group(&group);
    }

    fn evict_oldest(&self) {
        let mut groups = Vec::new();
        {
            let mut store = self.decks.lock().unwrap();
            while store.map.len() >= MAX_TEAM_DECKS {
                let Some(oldest) = store.order.pop_front() else {
                    break;
                };
                if let Some(deck) = store.map.remove(&oldest) {
                    groups.push(group_of(&deck));
                }
            }
        }
        for group in groups {
            self.deps.codes.drop_group(&group);
        }
    }

    /// Acts on a deck button; returns the toast to show.
    pub async fn press(&self, chat_id: &str, press: &TeamPress, group: &str) -> String {
        enum Check {
            Gone,
            Position(String),
            Stale,
            Proceed,
        }
        let check = {
            let store = self.decks.lock().unwrap();
            match store.map.get(&press.ref_id) {
                Some(deck) if deck.chat_id == chat_id => {
                    if press.op == TeamOp::Position {
                        Check::Position(format!("Page {} of {}", deck.view.page + 1, deck.pages))
                    } else if group != group_of(deck) {
                        Check::Stale
                    } else {
                        Check::Proceed
                    }
                }
                _ => Check::Gone,
            }
        };
        match check {
            Check::Gone => {
                self.deps.codes.drop_group(group);
                return TEAM_GONE_TOAST.into();
            }
            Check::Position(toast) => return toast,
            Check::Stale => return "This button is no longer valid.".into(),
            Check::Proceed => {}
        }
        if !self.enabled() {
            self.drop_deck(&press.ref_id);
            return "The team view is turned off.".into();
        }
        let view = match (self.deps.load_view)().await {
            Ok(v) => v,
            Err(e) => {
                // The buttons stay as they are: nothing was changed, and a press may be tried again.
                eprintln!(
                    "[telegram] /team press {:?} in chat {chat_id}: could not read the chart: {e}",
                    press.op
                );
                return "Could not read the team; see PPM's log.".into();
            }
        };
        // Re-check under the lock after loading the view, then mutate state in one step.
        let acted = {
            let mut store = self.decks.lock().unwrap();
            match store.map.get_mut(&press.ref_id) {
                Some(deck) if deck.chat_id == chat_id && group == group_of(deck) => {
                    let toast = act(deck, press, &view);
                    Some((toast, deck.message_id, deck.view.clone(), deck.seq))
                }
                _ => None,
            }
        };
        let Some((toast, message_id, deck_view, expected_seq)) = acted else {
            return "This button is no longer valid.".into();
        };
        // Spent now, so a second press on this keyboard that raced the first one is refused.
        self.deps.codes.drop_group(group);
        if let Some(msg_id) = message_id {
            let links = self.links_for(&deck_view, &view).await;
            let still_same = self
                .decks
                .lock()
                .unwrap()
                .map
                .get(&press.ref_id)
                .is_some_and(|d| d.seq == expected_seq);
            if still_same {
                if let Some((html, rows)) = self.draw(&press.ref_id, &view, &links) {
                    edit_team_message(&self.deps.queue, chat_id, msg_id, html, rows);
                }
            }
        }
        toast
    }

    async fn links_for(&self, deck: &TeamDeckView, view: &Value) -> DeckLinks {
        let shown = deck.detail.as_deref().and_then(|sid| find_team_row(view, sid));
        if let Some(row) = shown {
            let url = self.member_link(&row).await;
            return DeckLinks {
                detail: url.map(|u| place_link(&u, OPEN_IN_PPM)),
                rows: HashMap::new(),
            };
        }
        // PPM's address is looked up once per page, not per member: finding it may run the Tailscale CLI.
        let page = page_of(&team_rows(view, deck.project_name.as_deref()), deck.page).rows;
        let base: Option<String> = if self.deps.chat_link.is_none() {
            let Some(base_fn) = &self.deps.base_url else {
                return DeckLinks::default();
            };
            match base_fn().await {
                Some(b) => Some(b.trim_end_matches('/').to_owned()),
                None => return DeckLinks::default(),
            }
        } else {
            None
        };
        let mut rows = HashMap::new();
        for row in &page {
            let url = if let Some(ref base) = base {
                let prov = (!row.provider_id.is_empty()).then_some(row.provider_id.as_str());
                Some(format!(
                    "{base}{}",
                    notification_path(&row.project_name, &row.session_id, prov, None)
                ))
            } else {
                self.member_link(row).await
            };
            if let Some(u) = url {
                rows.insert(row.session_id.clone(), u);
            }
        }
        DeckLinks { detail: None, rows }
    }

    async fn member_link(&self, row: &TeamRow) -> Option<String> {
        let prov = (!row.provider_id.is_empty()).then(|| row.provider_id.clone());
        if let Some(make) = &self.deps.chat_link {
            return match make(row.project_name.clone(), prov, row.session_id.clone()).await {
                Ok(u) => Some(u),
                Err(e) => {
                    eprintln!("[telegram] /team: no link for a member of {}: {e}", row.project_name);
                    None
                }
            };
        }
        let base_fn = self.deps.base_url.as_ref()?;
        let base = base_fn().await?;
        let path = notification_path(&row.project_name, &row.session_id, prov.as_deref(), None);
        Some(format!("{}{path}", base.trim_end_matches('/')))
    }

    /// The deck's message as it stands, with a fresh group of buttons.
    fn draw(&self, deck_id: &str, view: &Value, links: &DeckLinks) -> Option<(String, Vec<Vec<Value>>)> {
        let (chat_id, old_group, new_group, new_seq, deck_view) = {
            let mut store = self.decks.lock().unwrap();
            let deck = store.map.get_mut(deck_id)?;
            let old_group = group_of(deck);
            deck.seq += 1;
            let new_group = group_of(deck);
            (deck.chat_id.clone(), old_group, new_group, deck.seq, deck.view.clone())
        };
        self.deps.codes.drop_group(&old_group);
        let detail_of = |project_name: &str| -> Detail {
            let path = view["projects"]
                .as_array()
                .and_then(|ps| ps.iter().find(|p| p["name"].as_str() == Some(project_name)))
                .and_then(|p| p["path"].as_str());
            let Some(path) = path else {
                return Detail::Title;
            };
            (self.deps.detail)(path)
        };
        let rule_lines_of = |session_id: &str| -> u64 { (self.deps.rule_lines)(session_id) };
        let key = |text: &str, op: TeamOp, session_id: Option<String>, project_name: Option<String>| {
            let code = self.deps.codes.mint(
                &chat_id,
                &new_group,
                Action::Team(TeamPress {
                    ref_id: deck_id.to_owned(),
                    op,
                    session_id,
                    project_name,
                }),
            );
            json!({"text": text, "callback_data": code})
        };
        let drawn = draw_team(
            &deck_view,
            &TeamDrawContext {
                view,
                detail_of: &detail_of,
                rule_lines_of: &rule_lines_of,
                link: links.detail.as_ref(),
                row_links: Some(&links.rows),
                note: None,
            },
            &key,
        );
        let pages =
            page_of(&team_rows(view, drawn.view.project_name.as_deref()), drawn.view.page).pages;
        let committed = {
            let mut store = self.decks.lock().unwrap();
            match store.map.get_mut(deck_id) {
                Some(deck) if deck.seq == new_seq => {
                    deck.view = drawn.view;
                    deck.pages = pages;
                    true
                }
                _ => false,
            }
        };
        if !committed {
            self.deps.codes.drop_group(&new_group);
            return None;
        }
        Some((drawn.html, drawn.rows))
    }
}

fn act(deck: &mut TeamDeck, press: &TeamPress, view: &Value) -> String {
    match press.op {
        TeamOp::Prev | TeamOp::Next => {
            let pages = page_of(&team_rows(view, deck.view.project_name.as_deref()), 0).pages;
            deck.view.page =
                (deck.view.page + if press.op == TeamOp::Prev { pages - 1 } else { 1 }) % pages;
            deck.view.detail = None;
            format!("Page {} of {pages}", deck.view.page + 1)
        }
        TeamOp::Filter => {
            deck.view.project_name = press.project_name.clone();
            deck.view.page = 0;
            deck.view.detail = None;
            deck.view.project_name.clone().unwrap_or_else(|| "All projects".into())
        }
        TeamOp::Open => {
            if let Some(sid) = press.session_id.as_deref() {
                if find_team_row(view, sid).is_some() {
                    deck.view.detail = Some(sid.to_owned());
                    return "Open".into();
                }
            }
            deck.view.detail = None;
            "That agent is no longer on the team.".into()
        }
        TeamOp::Back => {
            deck.view.detail = None;
            "Back".into()
        }
        TeamOp::Refresh => "Refreshed".into(),
        TeamOp::Position => "This button is no longer valid.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        buttons::Take,
        client::fake::{client, Fake},
        send_queue::Options as QueueOptions,
    };
    use std::{sync::atomic::AtomicBool, time::Duration};

    fn sample_view(member_count: usize, include_a1: bool) -> Value {
        let mut members = Vec::new();
        for i in 1..=member_count {
            let sid = format!("a{i}");
            if sid == "a1" && !include_a1 {
                continue;
            }
            members.push(json!({
                "sessionId": sid,
                "providerId": "claude",
                "title": format!("Agent {i}"),
                "chatTitle": format!("Task {i}"),
                "state": if i % 3 == 0 { "needs" } else if i % 2 == 0 { "working" } else { "idle" },
                "schedules": i % 2,
                "departmentId": null,
                "archivedAt": null,
                "reportsTo": {"kind": "manager", "sessionId": "m-alpha"},
                "currentTask": null
            }));
        }
        json!({
            "enabled": true,
            "projects": [
                {
                    "name": "alpha",
                    "path": "/p/alpha",
                    "departments": [],
                    "manager": {"sessionId": "m-alpha", "providerId": "claude", "chatTitle": "Alpha lead", "state": "working", "schedules": 1, "currentTask": null},
                    "members": members,
                    "childCounts": {}
                },
                {
                    "name": "beta",
                    "path": "/p/beta",
                    "departments": [],
                    "manager": {"sessionId": "m-beta", "providerId": "codex", "chatTitle": "Secret beta", "state": "idle", "schedules": 2, "currentTask": null},
                    "members": [],
                    "childCounts": {}
                }
            ]
        })
    }

    fn setup(view: Arc<Mutex<Value>>, enabled: Arc<AtomicBool>) -> (Arc<Fake>, SendQueue, Arc<Codes<Action>>, Arc<TelegramTeam>) {
        let fake = Fake::new();
        let queue = SendQueue::new(
            Arc::new(client(&fake)),
            QueueOptions { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO },
        );
        let codes = Arc::new(Codes::system_clock());
        let team = TelegramTeam::new(TeamDeps {
            queue: queue.clone(),
            codes: codes.clone(),
            enabled: Arc::new(move || enabled.load(Ordering::Relaxed)),
            load_view: Arc::new(move || {
                let v = view.lock().unwrap().clone();
                Box::pin(async move { Ok(v) })
            }),
            chat_link: Some(Arc::new(|proj, prov, sid| {
                Box::pin(async move {
                    Ok(format!(
                        "https://ppm.example.com{}",
                        notification_path(&proj, &sid, prov.as_deref(), None)
                    ))
                })
            })),
            base_url: None,
            detail: Arc::new(|path| if path == "/p/alpha" { Detail::Full } else { Detail::Title }),
            rule_lines: Arc::new(|sid| if sid == "a1" { 3 } else { 0 }),
        });
        (fake, queue, codes, team)
    }

    fn find_code(msg: &Value, label_contains: &str) -> String {
        for row in msg["reply_markup"]["inline_keyboard"].as_array().unwrap() {
            for btn in row.as_array().unwrap() {
                if btn["text"].as_str().is_some_and(|t| t.contains(label_contains)) {
                    if let Some(cd) = btn["callback_data"].as_str() {
                        return cd.to_owned();
                    }
                }
            }
        }
        panic!("button matching {label_contains:?} not found in {}", msg["reply_markup"]);
    }

    #[tokio::test]
    async fn full_deck_flow_paging_filter_detail_stale_and_org_off() {
        let view = Arc::new(Mutex::new(sample_view(11, true)));
        let enabled = Arc::new(AtomicBool::new(false));
        let (fake, queue, codes, team) = setup(view.clone(), enabled.clone());

        // Org off → TEAM_OFF_TEXT.
        let replies = Arc::new(Mutex::new(Vec::<String>::new()));
        let r = replies.clone();
        team.show_async("7", "", Arc::new(move |h| r.lock().unwrap().push(h))).await;
        assert_eq!(*replies.lock().unwrap(), [TEAM_OFF_TEXT]);

        // Turn org on; unknown project replies with available names.
        enabled.store(true, Ordering::Relaxed);
        replies.lock().unwrap().clear();
        let r = replies.clone();
        team.show_async("7", "missing", Arc::new(move |h| r.lock().unwrap().push(h))).await;
        assert_eq!(
            *replies.lock().unwrap(),
            ["No project called \"missing\" has a team. Try: <code>alpha</code>, <code>beta</code>."]
        );

        // Show deck → page 1 of 2 (13 total rows across alpha+beta).
        let r = replies.clone();
        team.show_async("7", "", Arc::new(move |h| r.lock().unwrap().push(h))).await;
        queue.when_idle().await;
        let first = fake.sent("sendMessage").pop().unwrap();
        assert!(first["text"].as_str().unwrap().contains("👥 <b>Team</b> · 1 / 2"));
        assert!(first["text"].as_str().unwrap().contains("Alpha lead"));

        // Press Next → edits message in place to page 2 / 2.
        let next_code = find_code(&first, "›");
        let Take::Ok { action: Action::Team(next_press), group: next_group } =
            codes.peek(Some(&next_code), "7")
        else {
            panic!("missing next action");
        };
        assert_eq!(team.press("7", &next_press, &next_group).await, "Page 2 of 2");
        queue.when_idle().await;
        let edits = fake.sent("editMessageText");
        let page2 = edits.last().unwrap();
        assert!(page2["text"].as_str().unwrap().contains("👥 <b>Team</b> · 2 / 2"));

        // Stale code from page 1 is no longer valid.
        assert!(matches!(codes.peek(Some(&next_code), "7"), Take::No));
        assert_eq!(team.press("7", &next_press, &next_group).await, "This button is no longer valid.");

        // Position button returns page toast without dropping buttons.
        let pos_code = find_code(page2, "2 / 2");
        let Take::Ok { action: Action::Team(pos_press), group: pos_group } =
            codes.peek(Some(&pos_code), "7")
        else {
            panic!("missing pos action");
        };
        assert_eq!(team.press("7", &pos_press, &pos_group).await, "Page 2 of 2");
        assert!(matches!(codes.peek(Some(&pos_code), "7"), Take::Ok { .. }));

        // Filter to beta (title-only): hides beta's chatTitle.
        let beta_code = find_code(page2, "beta");
        let Take::Ok { action: Action::Team(beta_press), group: beta_group } =
            codes.peek(Some(&beta_code), "7")
        else {
            panic!("missing beta action");
        };
        assert_eq!(team.press("7", &beta_press, &beta_group).await, "beta");
        queue.when_idle().await;
        let beta_edit = fake.sent("editMessageText").pop().unwrap();
        assert!(beta_edit["text"].as_str().unwrap().contains("👥 <b>Team</b> · beta"));
        assert!(!beta_edit["text"].as_str().unwrap().contains("Secret beta"));

        // Back to All, open a1, verify Rules: 3 lines + Open in PPM button, then archive a1 and Refresh.
        let all_code = find_code(&beta_edit, "All");
        let Take::Ok { action: Action::Team(all_press), group: all_group } =
            codes.peek(Some(&all_code), "7")
        else {
            panic!("missing all");
        };
        assert_eq!(team.press("7", &all_press, &all_group).await, "All projects");
        queue.when_idle().await;
        let all_edit = fake.sent("editMessageText").pop().unwrap();
        let open_code = find_code(&all_edit, "Agent 1");
        let Take::Ok { action: Action::Team(open_press), group: open_group } =
            codes.peek(Some(&open_code), "7")
        else {
            panic!("missing open");
        };
        assert_eq!(team.press("7", &open_press, &open_group).await, "Open");
        queue.when_idle().await;
        let detail_edit = fake.sent("editMessageText").pop().unwrap();
        assert!(detail_edit["text"].as_str().unwrap().contains("Rules: 3 lines"));
        assert_eq!(
            detail_edit["reply_markup"]["inline_keyboard"][0][0]["text"],
            OPEN_IN_PPM
        );

        // Remove a1 from view and press Refresh → returns to list with missing-agent note.
        *view.lock().unwrap() = sample_view(11, false);
        let refresh_code = find_code(&detail_edit, "Refresh");
        let Take::Ok { action: Action::Team(ref_press), group: ref_group } =
            codes.peek(Some(&refresh_code), "7")
        else {
            panic!("missing refresh");
        };
        assert_eq!(team.press("7", &ref_press, &ref_group).await, "Refreshed");
        queue.when_idle().await;
        let after_gone = fake.sent("editMessageText").pop().unwrap();
        assert!(after_gone["text"].as_str().unwrap().contains("<i>That agent is no longer on the team.</i>"));

        // Turn org off mid-deck → press drops deck and returns off toast.
        enabled.store(false, Ordering::Relaxed);
        let refresh2 = find_code(&after_gone, "Refresh");
        let Take::Ok { action: Action::Team(r2_press), group: r2_group } =
            codes.peek(Some(&refresh2), "7")
        else {
            panic!("missing refresh2");
        };
        assert_eq!(team.press("7", &r2_press, &r2_group).await, "The team view is turned off.");
        assert_eq!(team.size(), 0);
        assert_eq!(team.press("7", &r2_press, &r2_group).await, TEAM_GONE_TOAST);
    }

    #[tokio::test]
    async fn evicts_oldest_deck_at_max_team_decks() {
        let view = Arc::new(Mutex::new(sample_view(1, true)));
        let enabled = Arc::new(AtomicBool::new(true));
        let (_fake, queue, _codes, team) = setup(view, enabled);
        for i in 0..=MAX_TEAM_DECKS {
            team.show_async(&format!("chat-{i}"), "", Arc::new(|_| {})).await;
        }
        queue.when_idle().await;
        assert_eq!(team.size(), MAX_TEAM_DECKS);
    }
}
