//! The manager's answer to a card reply, on Telegram: a message threaded under the card's message (TS
//! `assistant-telegram-card-followups.ts`).
//!
//! - **Replied on Telegram**: answered in that chat, under the card the user replied to. Within `CARD_FOLLOWUP_LOUD_MS` of
//!   the reply it rings whatever the hour: the user is holding the phone and waiting. A later answer (the reply started a
//!   long task) still comes, but silently while the user is at PPM or in quiet hours.
//! - **Replied in PPM**: the answer is under the card there already. A card that also went to Telegram gets it under each
//!   of its copies too, following that card's rules: silent while the user is at PPM, and not sent at all during quiet
//!   hours (nothing waits on the phone, so nothing is saved up for the morning).
//! - **The turn was stopped** before it answered: a Telegram reply gets one line saying so, with the link; a PPM reply gets
//!   nothing.
//! - **The manager answered with a new card**: the card is the answer and the turn's text is never sent. A card that did
//!   not go under the user's message (held, refused, a relayed approval) is only named, in one line.
//!
//! Every send goes through the bridge's lane for that chat and its access check, like a card. Absolute paths in the
//! manager's answer are primed via `prime_paths` before formatting so they link into PPM's file browser.
use super::{
    card_format::Detail,
    card_relay::{LiveStore, RelayStore},
    followup_format::{format_card_followup, format_new_card_pointer, FollowupFormatInput},
    ports::BoxFut,
    send_queue::{send_built_message_task, send_message_task, Message, SendQueue, SendTaskOptions},
};
use crate::{
    assistant::{
        card_followup::{CardFollowupDelivery, CardFollowupSink},
        card_followup_tracker::Origin,
    },
    notifications::format::notification_path,
    Server,
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

/// How long after a reply typed on Telegram its answer still rings, whatever the hour.
pub const CARD_FOLLOWUP_LOUD_MS: i64 = 30 * 60_000;

/// The card's messages on Telegram.
pub trait FollowupRefs: Send + Sync {
    /// The card's own copies, as (chat, message id): an earlier follow-up is an answer, never a copy to answer under.
    fn refs(&self, card_id: &str) -> Vec<(String, i64)>;
    /// Records a sent follow-up as one of the card's messages, so a reply to it reaches the manager.
    fn record(&self, card_id: &str, chat: &str, message_id: i64);
}

impl FollowupRefs for LiveStore {
    fn refs(&self, card_id: &str) -> Vec<(String, i64)> {
        RelayStore::refs(self, card_id)
    }

    fn record(&self, card_id: &str, chat: &str, message_id: i64) {
        LiveStore::record(self, card_id, chat, message_id, true);
    }
}

/// The link that opens the manager chat in PPM: this server's own address until a public base exists (the same one every
/// notification carries). The chat's provider is the card's project's manager chat's.
pub fn live_chat_link(s: &Server, card: &Value, session_id: &str) -> Option<String> {
    let project = card["projectName"].as_str().filter(|p| !p.is_empty())?;
    let provider = card["projectKey"].as_str().and_then(|key| {
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).ok()?;
        db.query_row("SELECT provider_id FROM manager_chats WHERE project_key=?", [key], |r| r.get::<_, String>(0)).ok()
    });
    let base = crate::notifications::cached_link_base(s);
    Some(format!("{base}{}", notification_path(project, session_id, provider.as_deref(), None)))
}

type Flag = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct Deps {
    pub queue: SendQueue,
    pub refs: Arc<dyn FollowupRefs>,
    /// Opens the manager chat in PPM, for the card and the chat's session; none when no link could be made.
    pub chat_link: Arc<dyn Fn(&Value, &str) -> Option<String> + Send + Sync>,
    /// Whether the user is at PPM, so a message goes out without a sound.
    pub in_ppm: Flag,
    pub detail_of: Arc<dyn Fn(&Value) -> Detail + Send + Sync>,
    /// Whether a quiet window is running now.
    pub quiet: Flag,
    pub can_send: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// The clock the reply's time was taken on.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Whether this card went to this chat threaded under the user's reply.
    pub threaded_in: Arc<dyn Fn(&str, &str) -> bool + Send + Sync>,
    /// Checks absolute paths in the follow-up text before formatting so they become `/files?path=` links.
    pub fallback_chats: Option<Arc<dyn Fn() -> Vec<String> + Send + Sync>>,
    pub prime_paths: Option<Arc<dyn Fn(String) -> BoxFut<()> + Send + Sync>>,
}

/// Who gets the answer, under which message, and whether without a sound.
pub struct Target {
    pub chat_id: String,
    pub reply_to: Option<i64>,
    pub silent: Flag,
}

pub struct CardFollowups {
    deps: Deps,
}

impl CardFollowups {
    pub fn new(deps: Deps) -> Self {
        CardFollowups { deps }
    }

    pub fn targets(&self, d: &CardFollowupDelivery) -> Vec<Target> {
        let card_id = d.card["id"].as_str().unwrap_or_default();
        let refs = self.deps.refs.refs(card_id);
        match &d.result.origin {
            Origin::Telegram { chat_id, reply_to, .. } => {
                let reply_to = reply_to.or_else(|| refs.iter().find(|(c, _)| c == chat_id).map(|(_, m)| *m));
                // Held phone, minutes not hours: a late answer follows the quiet rules, but still arrives, silently, since
                // the user asked on the phone and is waiting there.
                let loud = (self.deps.now)() - d.result.replied_at <= CARD_FOLLOWUP_LOUD_MS;
                let silent: Flag = if loud {
                    Arc::new(|| false)
                } else {
                    let (quiet, in_ppm) = (self.deps.quiet.clone(), self.deps.in_ppm.clone());
                    Arc::new(move || quiet() || in_ppm())
                };
                if (self.deps.can_send)(chat_id) { vec![Target { chat_id: chat_id.clone(), reply_to, silent }] } else { Vec::new() }
            }
            Origin::Ppm => {
                // A stopped turn is said only to a reply typed on Telegram; a PPM reply has the chat at hand. A new card goes
                // to every chat by itself, as every card does: nothing to add under the old one.
                if d.result.stopped || !d.result.new_cards.is_empty() {
                    return Vec::new();
                }
                if (self.deps.quiet)() {
                    log_info!("telegram", "card {card_id}: the manager's answer stays in PPM (quiet hours)");
                    return Vec::new();
                }
                let mut seen: Vec<&str> = Vec::new();
                let mut targets = Vec::new();
                for (chat, message) in &refs {
                    if !(self.deps.can_send)(chat) || seen.contains(&chat.as_str()) {
                        continue;
                    }
                    seen.push(chat);
                    targets.push(Target { chat_id: chat.clone(), reply_to: Some(*message), silent: self.deps.in_ppm.clone() });
                }
                targets
            }
        }
    }

    /// The manager answered with a new card. A card that went to this chat under the user's reply is the whole answer, so
    /// nothing more is sent; one that did not is only named, in one line under the reply.
    fn unthreaded_cards(&self, d: &CardFollowupDelivery, chat: &str) -> Vec<String> {
        d.result.new_cards.iter().filter(|c| !(self.deps.threaded_in)(&c.id, chat)).map(|c| c.title.clone()).collect()
    }

    fn send_to(&self, d: &CardFollowupDelivery, all: Vec<Target>, durable: Option<(&Server, &str)>) -> bool {
        let mut complete = true;
        let card_id = d.card["id"].as_str().unwrap_or_default().to_owned();
        let mut pointers: HashMap<String, Vec<String>> = HashMap::new();
        let mut targets = all;
        if !d.result.new_cards.is_empty() && !d.result.stopped {
            targets.retain(|t| {
                let left = self.unthreaded_cards(d, &t.chat_id);
                if left.is_empty() {
                    log_info!("telegram", "card {card_id}: the manager answered with a new card, sent under the user's reply; no follow-up");
                    return false;
                }
                pointers.insert(t.chat_id.clone(), left);
                true
            });
            if targets.is_empty() {
                return true;
            }
        }
        let project = d.card["projectName"].as_str().filter(|p| !p.is_empty()).map(str::to_owned);
        let url = if let Some((server,_))=durable {
            let mut query=url::form_urlencoded::Serializer::new(String::new());
            query.append_pair("card",&card_id); if let Some(project)=&project {query.append_pair("project",project);}
            Some(format!("{}/waiting?{}",crate::notifications::cached_link_base(server).trim_end_matches('/'),query.finish()))
        } else {project.as_ref().and_then(|_| (self.deps.chat_link)(&d.card, &d.result.session_id))};
        let detail = (self.deps.detail_of)(&d.card);
        let prime = self.deps.prime_paths.clone();
        let primed = Arc::new(tokio::sync::OnceCell::<()>::new());
        let build_answer = {
            let text = d.result.text.clone();
            let overflow = d.result.overflow;
            let stopped = d.result.stopped;
            // The user's words as the card keeps them (vault-scrubbed), quoted above the answer.
            let reply = d.stored["reply"].as_str().map(str::to_owned);
            let project = project.clone();
            let url = url.clone();
            Arc::new(move || {
                let mut input = FollowupFormatInput::new(&text, detail);
                input.overflow = overflow;
                input.project_name = project.as_deref();
                input.url = url.as_deref();
                input.stopped = stopped;
                input.reply = reply.as_deref();
                format_card_followup(&input)
            })
        };
        let sync_answer = prime.is_none().then(|| build_answer());
        for t in targets {
            let mut opts = SendTaskOptions::new("card follow-up");
            opts.silent = Some(t.silent.clone());
            // The answer reads like a conversation, so the natural reply is to it: that reply has to reach the same manager,
            // as a reply to the card does, not the Assistant.
            let (refs, card, chat) = (self.deps.refs.clone(), card_id.clone(), t.chat_id.clone());
            let durable_sent=durable.map(|(s,e)|(s.clone(),e.to_owned(),chat.clone()));
            opts.on_sent = Some(Arc::new(move |message_id, _silent| {
                refs.record(&card, &chat, message_id);
                if let Some((s,event,chat))=&durable_sent {crate::assistant::card_reply_outbox::finish(s,event,chat,Some(message_id));}
            }));
            if let Some((server,event))=durable {
                let claim=crate::storage::open_known(&server.home,Some(server.db_id))
                    .and_then(|db|Ok(crate::assistant::card_reply_outbox::claim(&db,event,&t.chat_id)?));
                match claim { Ok(true)=>{}, Ok(false)=>continue, Err(_)=>{complete=false;continue;} }
                opts.resend_once=false;
                opts.key=Some(format!("reply:{event}:{}",t.chat_id));
                let (s,event,chat)=(server.clone(),event.to_owned(),t.chat_id.clone());
                opts.on_dropped=Some(Arc::new(move |_|crate::assistant::card_reply_outbox::finish(&s,&event,&chat,None)));
            }
            if let Some(left) = pointers.get(&t.chat_id) {
                let formatted = format_new_card_pointer(project.as_deref(), left, url.as_deref());
                let message = Message { html: formatted.html, markup: formatted.markup, fallback_html: formatted.fallback_html, reply_to: t.reply_to };
                self.enqueue(&t.chat_id, send_message_task(&self.deps.queue, &t.chat_id, message, opts), durable);
                continue;
            }
            if let Some(ref prime_fn) = prime {
                let prime_fn = prime_fn.clone();
                let primed = primed.clone();
                let raw_text = d.result.text.clone();
                let build_answer = build_answer.clone();
                let reply_to = t.reply_to;
                let task = send_built_message_task(
                    &self.deps.queue,
                    &t.chat_id,
                    Arc::new(move || {
                        let (prime_fn, primed, raw_text, build_answer) =
                            (prime_fn.clone(), primed.clone(), raw_text.clone(), build_answer.clone());
                        Box::pin(async move {
                            let _ = primed
                                .get_or_init(|| async move {
                                    prime_fn(raw_text).await;
                                })
                                .await;
                            let formatted = build_answer();
                            Arc::new(Message {
                                html: formatted.html,
                                markup: formatted.markup,
                                fallback_html: formatted.fallback_html,
                                reply_to,
                            })
                        })
                    }),
                    opts,
                );
                self.enqueue(&t.chat_id, task, durable);
            } else {
                let formatted = sync_answer.clone().unwrap();
                let message = Message { html: formatted.html, markup: formatted.markup, fallback_html: formatted.fallback_html, reply_to: t.reply_to };
                self.enqueue(&t.chat_id, send_message_task(&self.deps.queue, &t.chat_id, message, opts), durable);
            }
        }
        complete
    }

    fn enqueue(&self, chat: &str, mut task: super::send_queue::Task, durable: Option<(&Server, &str)>) {
        if let Some((server,event))=durable {
            let (s,event,run)=(server.clone(),event.to_owned(),task.run.clone());
            task.run=Arc::new(move |client| {
                let (s,event,run)=(s.clone(),event.clone(),run.clone());
                Box::pin(async move {
                    let current=crate::storage::open_known(&s.home,Some(s.db_id)).and_then(|db|Ok(crate::assistant::card_reply_outbox::current(&db,&event)?));
                    match current {
                        Ok(true)=>run(client).await,
                        Ok(false)=>super::send_queue::Outcome::Done,
                        Err(_)=>super::send_queue::Outcome::Failed("Could not verify card reply delivery".into()),
                    }
                })
            });
        }
        self.deps.queue.enqueue(chat,task);
    }
}

impl CardFollowupSink for CardFollowups {
    fn send_durable(&self,s:&Server,event:&str,d:CardFollowupDelivery)->bool {
        if d.result.origin==Origin::Ppm && (d.result.stopped || !d.result.new_cards.is_empty()) {return true}
        let mut targets=self.targets(&d);
        if targets.is_empty() && d.result.origin==Origin::Ppm && !(self.deps.quiet)() && self.deps.refs.refs(&d.result.card_id).is_empty() {
            targets=self.deps.fallback_chats.as_ref().map(|chats|chats().into_iter()
                .filter(|c|(self.deps.can_send)(c)).map(|chat_id|Target {chat_id,reply_to:None,silent:self.deps.in_ppm.clone()}).collect()).unwrap_or_default();
        }
        if targets.is_empty() {return false}
        self.send_to(&d,targets,Some((s,event)))
    }
    fn send(&self, d: CardFollowupDelivery) {
        let targets = self.targets(&d);
        if targets.is_empty() {
            return;
        }
        self.send_to(&d, targets, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::{
        card_followup_tracker::{FollowupResult, NewCard},
        telegram::{
            client::fake::{client, Fake},
            send_queue::Options,
        },
    };
    use serde_json::json;
    use std::{sync::Mutex, time::Duration};

    #[derive(Default)]
    struct Refs {
        copies: Mutex<Vec<(String, i64)>>,
        recorded: Mutex<Vec<(String, String, i64)>>,
    }
    impl FollowupRefs for Refs {
        fn refs(&self, _card: &str) -> Vec<(String, i64)> {
            self.copies.lock().unwrap().clone()
        }
        fn record(&self, card: &str, chat: &str, message_id: i64) {
            self.recorded.lock().unwrap().push((card.into(), chat.into(), message_id));
        }
    }

    struct Rig {
        sink: CardFollowups,
        fake: Arc<Fake>,
        refs: Arc<Refs>,
        now: Arc<Mutex<i64>>,
        in_ppm: Arc<Mutex<bool>>,
        quiet: Arc<Mutex<bool>>,
        threaded: Arc<Mutex<Vec<(String, String)>>>,
    }

    fn rig(copies: Vec<(&str, i64)>, detail: Detail, link: Option<&'static str>) -> Rig {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(client(&fake)), Options { can_send: Arc::new(|c| c != "banned"), scale: |_| Duration::ZERO });
        let refs = Arc::new(Refs::default());
        *refs.copies.lock().unwrap() = copies.into_iter().map(|(c, m)| (c.to_owned(), m)).collect();
        let (now, in_ppm, quiet) = (Arc::new(Mutex::new(1_000_000)), Arc::new(Mutex::new(false)), Arc::new(Mutex::new(false)));
        let threaded = Arc::new(Mutex::new(Vec::new()));
        let (n, p, q, t) = (now.clone(), in_ppm.clone(), quiet.clone(), threaded.clone());
        let sink = CardFollowups::new(Deps {
            queue,
            refs: refs.clone(),
            chat_link: Arc::new(move |_, _| link.map(str::to_owned)),
            in_ppm: Arc::new(move || *p.lock().unwrap()),
            detail_of: Arc::new(move |_| detail),
            quiet: Arc::new(move || *q.lock().unwrap()),
            can_send: Arc::new(|c| c != "banned"),
            now: Arc::new(move || *n.lock().unwrap()),
            threaded_in: Arc::new(move |card, chat| t.lock().unwrap().contains(&(card.to_owned(), chat.to_owned()))),
            prime_paths: None,
            fallback_chats: None,
        });
        Rig { sink, fake, refs, now, in_ppm, quiet, threaded }
    }

    fn card() -> Value {
        json!({"id": "c1", "projectName": "ppm", "status": "answered", "kind": "needs_decision"})
    }

    fn delivery(origin: Origin, text: &str) -> CardFollowupDelivery {
        CardFollowupDelivery {
            result: FollowupResult {
                card_id: "c1".into(),
                client_message_id: None,
                origin,
                session_id: "S".into(),
                text: text.into(),
                stopped: false,
                error: None,
                overflow: false,
                new_cards: Vec::new(),
                replied_at: 1_000_000,
                reply: None,
            },
            card: card(),
            stored: json!({}),
        }
    }

    fn telegram(chat: &str, reply_to: Option<i64>) -> Origin {
        Origin::Telegram { chat_id: chat.into(), reply_to, message_id: Some(99) }
    }

    const LINK: Option<&str> = Some("https://ppm.example.com/project/ppm?openChat=S");

    fn durable_server() -> (tempfile::TempDir, Server) {
        let temp=tempfile::tempdir().unwrap();let s=crate::test_server(temp.path());
        let db=crate::storage::open_known(&s.home,Some(s.db_id)).unwrap();
        db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at) VALUES('c1','needs_decision','Draft','','{}','answered',0,0)",[]).unwrap();
        crate::assistant::card_reply_requests::create(&db,"c1","r","S",&json!({"channel":"ppm"}),"Revise",0).unwrap();
        crate::assistant::card_reply_requests::answer(&db,"c1","r","Revised","result",None,1).unwrap();
        (temp,s)
    }
    #[tokio::test]
    async fn durable_reply_quiet_hours_then_duplicate_pumps_send_once() {
        let (_temp,s)=durable_server();let r=rig(vec![("5",70)],Detail::Full,LINK);
        *r.quiet.lock().unwrap()=true;
        assert!(!r.sink.send_durable(&s,"r:result:1",delivery(Origin::Ppm,"Revised")));
        assert!(r.fake.sent("sendMessage").is_empty());
        *r.quiet.lock().unwrap()=false;
        for _ in 0..3 {assert!(r.sink.send_durable(&s,"r:result:1",delivery(Origin::Ppm,"Revised")));}
        r.sink.sink_queue().when_idle().await;
        let sent=r.fake.sent("sendMessage");assert_eq!(sent.len(),1);
        // Scratch servers use a local HTTP base: Telegram renders that link inline instead of as an HTTPS button.
        assert!(sent[0].to_string().contains("/waiting?card=c1"));
    }
    #[tokio::test]
    async fn durable_reply_uncertain_send_is_never_retried() {
        let (_temp,s)=durable_server();let r=rig(vec![("5",70)],Detail::Full,LINK);
        r.fake.script("sendMessage",Err(super::super::client::Failure {error_code:None,description:"uncertain".into(),retry_after:None,maybe_sent:true}));
        r.sink.send_durable(&s,"r:result:1",delivery(Origin::Ppm,"Revised"));
        r.sink.sink_queue().when_idle().await;
        r.sink.send_durable(&s,"r:result:1",delivery(Origin::Ppm,"Revised"));
        r.sink.sink_queue().when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(),1);
    }
    #[tokio::test]
    async fn durable_reply_closed_before_send_is_not_delivered() {
        let (_temp,s)=durable_server();let r=rig(vec![("5",70)],Detail::Full,LINK);
        let db=crate::storage::open_known(&s.home,Some(s.db_id)).unwrap();
        crate::assistant::card_reply_requests::control(&db,"c1","r","close",2).unwrap();
        r.sink.send_durable(&s,"r:result:1",delivery(Origin::Ppm,"Revised"));
        r.sink.sink_queue().when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty());
    }
    #[tokio::test]
    async fn durable_linked_card_survives_reopen_without_extra_phone_messages() {
        for (origin, copies) in [(Origin::Ppm, vec![]), (Origin::Ppm, vec![("5",70)]), (telegram("5",Some(7)), vec![("5",70)])] {
            let (_temp,s)=durable_server();let mut r=rig(copies,Detail::Full,LINK);
            r.sink.deps.fallback_chats=Some(Arc::new(||vec!["5".into()]));
            r.threaded.lock().unwrap().push(("new-card".into(),"5".into()));
            let db=crate::storage::open_known(&s.home,Some(s.db_id)).unwrap();
            db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at) VALUES('new-card','done','Revised draft','','{}','open',1,1)",[]).unwrap();
            db.execute("UPDATE assistant_card_replies SET origin_json=? WHERE id='r'",[origin.to_value().to_string()]).unwrap();
            crate::assistant::card_reply_requests::answer(&db,"c1","r","Result: Revised draft","result",Some("new-card"),2).unwrap();
            drop(db);
            // Read the result card from durable storage, not an in-memory tracker delivery.
            for _ in 0..2 {crate::assistant::card_reply_outbox::tick_with_sink(&s,&r.sink,3).await;}
            r.sink.sink_queue().when_idle().await;
            assert!(r.fake.sent("sendMessage").is_empty());
            let db=crate::storage::open_known(&s.home,Some(s.db_id)).unwrap();
            assert_eq!(db.query_row("SELECT count(*) FROM assistant_reply_outbox WHERE dispatched=0",[],|row|row.get::<_,i64>(0)).unwrap(),0);
        }
    }
    #[tokio::test]
    async fn durable_old_link_and_progress_link_do_not_hide_phone_messages() {
        use crate::assistant::{card_reply_requests as store, card_reply_outbox};
        for overdue in [false,true] {
            for origin in [Origin::Ppm,telegram("5",Some(7))] {
                let (_temp,s)=durable_server();let r=rig(vec![("5",70)],Detail::Full,LINK);
                r.threaded.lock().unwrap().push(("linked".into(),"5".into()));
                let db=crate::storage::open_known(&s.home,Some(s.db_id)).unwrap();
                db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at) VALUES('linked','done','Reference','','{}','open',?1,?1)",[if overdue {11} else {0}]).unwrap();
                db.execute("UPDATE assistant_card_replies SET state='pending',created_at=10,origin_json=? WHERE id='r'",[origin.to_value().to_string()]).unwrap();
                db.execute("DELETE FROM assistant_reply_outbox",[]).unwrap();
                store::answer(&db,"c1","r",if overdue {"Still working"} else {"Completed with the old reference"},if overdue {"progress"} else {"result"},Some("linked"),20).unwrap();
                if overdue {
                    let revision=store::get(&db,"c1","r").unwrap().unwrap()["revision"].as_i64().unwrap();
                    store::enqueue(&db,"r","overdue",revision,30).unwrap();
                }
                drop(db);
                card_reply_outbox::tick_with_sink(&s,&r.sink,40).await;
                r.sink.sink_queue().when_idle().await;
                let sent=r.fake.sent("sendMessage");assert_eq!(sent.len(),1);
                let text=sent[0]["text"].as_str().unwrap();
                assert!(text.contains(if overdue {"still waiting"} else {"Completed with the old reference"}));
            }
        }
    }
    #[tokio::test]
    async fn durable_ppm_stop_never_falls_back_to_reachable_chats() {
        let (_temp,s)=durable_server();let mut r=rig(vec![],Detail::Full,LINK);
        r.sink.deps.fallback_chats=Some(Arc::new(||vec!["5".into()]));
        let mut stopped=delivery(Origin::Ppm,"");stopped.result.stopped=true;
        assert!(r.sink.send_durable(&s,"r:result:1",stopped));
        r.sink.sink_queue().when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty());
    }

    #[tokio::test]
    async fn a_telegram_reply_is_answered_in_its_chat_under_the_card_and_rings() {
        let r = rig(vec![("5", 70), ("6", 71)], Detail::Full, LINK);
        r.sink.send(delivery(telegram("5", Some(7)), "Yes, go ahead."));
        r.sink.sink_queue().when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["chat_id"], "5");
        assert_eq!(sent[0]["reply_parameters"]["message_id"], 7, "under the card the user replied to");
        assert!(sent[0].get("disable_notification").is_none_or(Value::is_null), "the user is waiting on the phone");
        let text = sent[0]["text"].as_str().unwrap();
        assert!(text.starts_with("💬 <b>The manager's answer to your reply</b> · ppm\nYes, go ahead."), "{text}");
        assert_eq!(sent[0]["reply_markup"]["inline_keyboard"][0][0]["text"], "Open in PPM");
        assert_eq!(*r.refs.recorded.lock().unwrap(), vec![("c1".to_owned(), "5".to_owned(), 101)], "a reply to the answer reaches the same manager");
    }

    #[tokio::test]
    async fn a_telegram_reply_with_no_message_named_goes_under_the_cards_copy_in_that_chat() {
        let r = rig(vec![("6", 71), ("5", 70)], Detail::Full, None);
        r.sink.send(delivery(telegram("5", None), "Fine."));
        r.sink.sink_queue().when_idle().await;
        assert_eq!(r.fake.sent("sendMessage")[0]["reply_parameters"]["message_id"], 70);
    }

    #[tokio::test]
    async fn a_late_answer_is_silent_while_the_user_is_at_ppm_or_in_quiet_hours_and_an_early_one_never_is() {
        let r = rig(vec![("5", 70)], Detail::Full, None);
        *r.in_ppm.lock().unwrap() = true;
        *r.quiet.lock().unwrap() = true;
        r.sink.send(delivery(telegram("5", None), "Early."));
        *r.now.lock().unwrap() += CARD_FOLLOWUP_LOUD_MS + 1;
        r.sink.send(delivery(telegram("5", None), "Late."));
        r.sink.sink_queue().when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert!(sent[0].get("disable_notification").is_none_or(Value::is_null), "within 30 minutes it rings whatever the hour");
        assert_eq!(sent[1]["disable_notification"], true);
        *r.in_ppm.lock().unwrap() = false;
        *r.quiet.lock().unwrap() = false;
        r.sink.send(delivery(telegram("5", None), "Late but free."));
        r.sink.sink_queue().when_idle().await;
        assert!(r.fake.sent("sendMessage")[2].get("disable_notification").is_none_or(Value::is_null));
    }

    #[tokio::test]
    async fn a_ppm_reply_is_answered_under_each_copy_once_per_chat_and_not_in_quiet_hours() {
        let r = rig(vec![("5", 70), ("5", 72), ("6", 71), ("banned", 73)], Detail::Full, None);
        *r.in_ppm.lock().unwrap() = true;
        r.sink.send(delivery(Origin::Ppm, "Answer."));
        r.sink.sink_queue().when_idle().await;
        let sent = r.fake.sent("sendMessage");
        let chats: Vec<_> = sent.iter().map(|m| m["chat_id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(chats, ["5", "6"], "one per chat, never to a chat the bridge cannot send to");
        assert!(sent.iter().all(|m| m["disable_notification"] == true), "silent while the user is at PPM");
        assert_eq!(sent[0]["reply_parameters"]["message_id"], 70);

        *r.quiet.lock().unwrap() = true;
        r.sink.send(delivery(Origin::Ppm, "Again."));
        r.sink.sink_queue().when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), 2, "nothing is saved up for the morning");
        let none = rig(vec![], Detail::Full, None);
        none.sink.send(delivery(Origin::Ppm, "A card that never went to Telegram."));
        none.sink.sink_queue().when_idle().await;
        assert!(none.fake.sent("sendMessage").is_empty());
    }

    #[tokio::test]
    async fn a_telegram_reply_is_not_answered_in_a_chat_the_bridge_cannot_send_to() {
        let r = rig(vec![], Detail::Full, None);
        r.sink.send(delivery(telegram("banned", None), "x"));
        r.sink.sink_queue().when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty());
    }

    #[tokio::test]
    async fn a_stopped_turn_is_one_line_to_a_telegram_reply_and_nothing_to_a_ppm_one() {
        let r = rig(vec![("5", 70)], Detail::Full, LINK);
        let mut d = delivery(telegram("5", None), "");
        d.result.stopped = true;
        r.sink.send(d);
        let mut p = delivery(Origin::Ppm, "");
        p.result.stopped = true;
        r.sink.send(p);
        r.sink.sink_queue().when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 1);
        assert!(sent[0]["text"].as_str().unwrap().starts_with("⏹ <i>The manager's turn was stopped before it answered; see the chat.</i> · ppm"));
    }

    #[tokio::test]
    async fn a_new_card_threaded_under_the_reply_is_the_answer_and_one_that_was_not_is_only_named() {
        let r = rig(vec![("5", 70)], Detail::Full, None);
        let mut d = delivery(telegram("5", None), "Card sent, see it.");
        d.result.new_cards = vec![NewCard { id: "n1".into(), title: "Decide <deploy>".into() }];
        r.threaded.lock().unwrap().push(("n1".into(), "5".into()));
        r.sink.send(d.clone());
        r.sink.sink_queue().when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty(), "the card itself went under the user's message");

        r.threaded.lock().unwrap().clear();
        r.sink.send(d.clone());
        r.sink.sink_queue().when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 1);
        let text = sent[0]["text"].as_str().unwrap();
        assert!(text.contains("The manager answered with a new card:") && text.contains("<b>Decide &lt;deploy&gt;</b>"), "{text}");
        assert!(!text.contains("Card sent"), "the turn's text is never repeated");

        let mut p = d;
        p.result.origin = Origin::Ppm;
        r.sink.send(p);
        r.sink.sink_queue().when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), 1, "a PPM reply gets nothing: the new card reaches Telegram on its own");
    }

    #[tokio::test]
    async fn a_title_only_project_keeps_the_answer_off_the_phone() {
        let r = rig(vec![("5", 70)], Detail::Title, None);
        r.sink.send(delivery(telegram("5", None), "private details"));
        r.sink.sink_queue().when_idle().await;
        let text = r.fake.sent("sendMessage")[0]["text"].as_str().unwrap().to_owned();
        assert!(!text.contains("private details") && text.contains("details stay in PPM"), "{text}");
    }

    #[tokio::test]
    async fn followup_primes_path_links_before_formatting_once_across_targets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("followup.log");
        std::fs::write(&file, "done").unwrap();
        let path = file.to_string_lossy().into_owned();
        let path_for_prime = path.clone();
        let primed_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_ref = primed_count.clone();
        let mut r = rig(vec![("5", 70), ("6", 71)], Detail::Full, LINK);
        r.sink.deps.prime_paths = Some(Arc::new(move |_md| {
            let p = path_for_prime.clone();
            let c = count_ref.clone();
            Box::pin(async move {
                c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let href = super::super::path_links::file_browser_link("http://localhost:8303", &p);
                super::super::path_links::cache_set(p, Some(href), crate::notifications::now_ms());
            })
        }));
        r.sink.send(delivery(Origin::Ppm, &format!("Saved to `{path}`.")));
        r.sink.sink_queue().when_idle().await;
        assert_eq!(primed_count.load(std::sync::atomic::Ordering::Relaxed), 1);
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 2);
        let expected_href = super::super::path_links::file_browser_link("http://localhost:8303", &path);
        for msg in sent {
            let html = msg["text"].as_str().unwrap();
            assert!(html.contains(&format!("<a href=\"{expected_href}\">{path}</a>")), "{html}");
        }
    }

    impl CardFollowups {
        fn sink_queue(&self) -> &SendQueue {
            &self.deps.queue
        }
    }
}
