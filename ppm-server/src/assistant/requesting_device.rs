//! Which device a UI tool's request goes to (`deliverToChattingDevice` of the pinned `ws/chat.ts`, `strict` form).
//!
//! The device the user is talking from is the one that sent the turn's message (`note_sender`), so the Assistant's UI
//! operations (switching project, running a command, opening a tab) happen on that screen and on no other:
//!  - the sender's socket, while it is still connected and still showing the chat (`non_viewer` sockets — a CLI stopping a
//!    turn — can neither open a tab nor answer, and are skipped);
//!  - when it has gone, the *same tab* reconnected (a network blip, or a Codex rename reopening the chat under the
//!    thread id), found by the per-tab `client_id` the sender carried: one socket only, even when a duplicated tab carries
//!    the same id;
//!  - otherwise nowhere: a locked phone, a closed laptop, a message that came from Telegram or a watch. A non-strict call
//!    (a tab tool, which only opens a tab) goes to every device showing the chat instead.
//! A request is never buffered for replay: a device that reconnects later must not act on it again.
//!
//! The chat socket layer owns the connections; it registers each one here with a [`Socket`] that sends one text frame
//! without waiting (a failed send evicts the socket, as in TS).
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

/// One open chat socket. `send` answers false when the frame could not be sent (the socket is dead).
pub(crate) trait Socket: Send + Sync {
    fn send(&self, frame: &str) -> bool;
}

#[derive(Clone)]
pub(crate) struct Client {
    /// Unique per socket.
    pub id: u64,
    /// The browser tab's own id, `?clientId=` on the socket; absent for an older bundle.
    pub client_id: Option<String>,
    /// A socket that shows nothing.
    pub non_viewer: bool,
    pub socket: Arc<dyn Socket>,
}

#[derive(Default)]
struct Entry {
    clients: Vec<Client>,
    last_sender: Option<u64>,
    last_sender_client_id: Option<String>,
    /// The tab ids of the sockets that closed lately: the message a socket sent is noted when its turn starts, which can be
    /// after that socket went (a tab that reconnects right after sending). The pinned build reads the id off the socket
    /// object itself, so it is never lost; here the id is looked up by socket number.
    departed: Vec<(u64, Option<String>)>,
}

/// How many closed sockets' tab ids are remembered per session.
const DEPARTED_KEPT: usize = 16;

#[derive(Default)]
pub(crate) struct Devices(Mutex<HashMap<String, Entry>>);

impl Devices {
    /// Connected browser viewers; event consumers do not count.
    pub(crate) fn watching(&self, session: &str) -> bool {
        self.0.lock().unwrap().get(session).is_some_and(|e| e.clients.iter().any(|c| !c.non_viewer))
    }

    pub(crate) fn connect(&self, session: &str, client: Client) {
        self.0.lock().unwrap().entry(session.to_owned()).or_default().clients.push(client);
    }

    /// A socket closed (TS `evictClient`).
    pub(crate) fn disconnect(&self, session: &str, socket: u64) {
        if let Some(entry) = self.0.lock().unwrap().get_mut(session) {
            evict(entry, socket);
        }
    }

    /// The session's entry goes away (the session ended).
    pub(crate) fn drop_session(&self, session: &str) {
        self.0.lock().unwrap().remove(session);
    }

    /// The session was re-keyed (a provider rename): its sockets and its sender move with it.
    pub(crate) fn rekey(&self, old: &str, new: &str) {
        let mut all = self.0.lock().unwrap();
        if let Some(entry) = all.remove(old) {
            all.insert(new.to_owned(), entry);
        }
    }

    /// A message opened or joined a turn. `sender` is the socket that typed it, `None` when nobody at a PPM screen did
    /// (Telegram, a watch, another session's AI): the UI tools then answer "no device" rather than drive the screen the
    /// user last typed on, which may be in another room. `keep` leaves the previous sender alone (a message that is not
    /// the user's own turn start).
    pub(crate) fn note_sender(&self, session: &str, sender: Option<u64>, keep: bool) {
        if keep {
            return;
        }
        let mut all = self.0.lock().unwrap();
        let entry = all.entry(session.to_owned()).or_default();
        match sender {
            Some(id) => {
                entry.last_sender = Some(id);
                // A tab that sends no id (an older bundle) must not inherit the previous sender's.
                entry.last_sender_client_id = entry
                    .clients
                    .iter()
                    .find(|c| c.id == id)
                    .map(|c| c.client_id.clone())
                    .or_else(|| entry.departed.iter().find(|(socket, _)| *socket == id).map(|(_, client_id)| client_id.clone()))
                    .flatten();
                // The user typed to this chat from this tab: a manager's `open_for_user` opens there
                // (`userDevices.fromChatSocket`). Only a viewer socket carries a sender, so a CLI stopping a turn never
                // counts. A socket with no tab id leaves the device as it was: a script's loopback socket has none either.
                if let Some(client_id) = &entry.last_sender_client_id {
                    let device = super::user_devices::UserDevice::Browser { client_id: client_id.clone(), at: jiff::Timestamp::now().as_millisecond() };
                    super::user_devices::DEVICES.note(session, device);
                }
            }
            None => {
                entry.last_sender = None;
                entry.last_sender_client_id = None;
            }
        }
    }

    /// Hands `frame` (already serialised) to the device chatting in `session`; how many sockets it went to.
    pub(crate) fn deliver(&self, session: &str, payload: &Value, strict: bool) -> usize {
        let frame = payload.to_string();
        let (clients, last_sender, client_id) = {
            let all = self.0.lock().unwrap();
            let Some(entry) = all.get(session) else { return 0 };
            (entry.clients.clone(), entry.last_sender, entry.last_sender_client_id.clone())
        };
        let send_to = |targets: Vec<&Client>| -> usize {
            let mut sent = 0;
            // A socket that shows nothing can neither open a tab nor answer.
            for client in targets.into_iter().filter(|c| !c.non_viewer) {
                if client.socket.send(&frame) {
                    sent += 1;
                } else if let Some(entry) = self.0.lock().unwrap().get_mut(session) {
                    evict(entry, client.id);
                }
            }
            sent
        };
        if let Some(sender) = clients.iter().find(|c| Some(c.id) == last_sender) {
            if send_to(vec![sender]) > 0 {
                return 1;
            }
        }
        // What is left after a failed send evicted its socket.
        let clients = self.0.lock().unwrap().get(session).map(|e| e.clients.clone()).unwrap_or_default();
        if !strict {
            return send_to(clients.iter().collect());
        }
        // The sender's socket is gone; the same tab reconnected is still the device the user is talking from.
        let Some(id) = client_id.filter(|id| !id.is_empty()) else { return 0 };
        for client in clients.iter().filter(|c| c.client_id.as_deref() == Some(&id)) {
            if send_to(vec![client]) > 0 {
                return 1;
            }
        }
        0
    }
}

/// One socket a frame went to, and the name a tool gives its device: the browser tab's own id, or `socket-<n>` for a
/// tab that sends none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reached {
    pub socket: u64,
    pub device: String,
}

pub(crate) fn device_name(client: &Client) -> String {
    client.client_id.clone().filter(|id| !id.is_empty()).unwrap_or_else(|| format!("socket-{}", client.id))
}

impl Devices {
    /// Hands `payload` to one socket of every device showing `session` — or of the one named `device` — and says which
    /// took it. A browser tab can hold two sockets of one chat (a reconnect not yet noticed, the chat in two panes);
    /// they are one device, so only the first live one is asked and its tabs are listed once. A tool that has to hear
    /// from each device (`list_tabs`, `close_tabs`) waits for exactly these.
    pub(crate) fn deliver_each(&self, session: &str, payload: &Value, device: Option<&str>) -> Vec<Reached> {
        let frame = payload.to_string();
        let clients = self.0.lock().unwrap().get(session).map(|e| e.clients.clone()).unwrap_or_default();
        let mut reached = Vec::new();
        let mut asked = HashSet::new();
        for client in clients.iter().filter(|c| !c.non_viewer) {
            let name = device_name(client);
            if device.is_some_and(|d| d != name) || asked.contains(&name) {
                continue;
            }
            if client.socket.send(&frame) {
                asked.insert(name.clone());
                reached.push(Reached { socket: client.id, device: name });
            } else if let Some(entry) = self.0.lock().unwrap().get_mut(session) {
                evict(entry, client.id);
            }
        }
        reached
    }
}

fn evict(entry: &mut Entry, socket: u64) {
    if let Some(gone) = entry.clients.iter().find(|c| c.id == socket) {
        entry.departed.push((socket, gone.client_id.clone()));
        if entry.departed.len() > DEPARTED_KEPT {
            entry.departed.remove(0);
        }
    }
    entry.clients.retain(|c| c.id != socket);
    if entry.last_sender == Some(socket) {
        entry.last_sender = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Fake {
        frames: Mutex<Vec<String>>,
        dead: AtomicBool,
    }
    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self { frames: Mutex::default(), dead: AtomicBool::new(false) })
        }
        fn got(&self) -> usize {
            self.frames.lock().unwrap().len()
        }
    }
    impl Socket for Fake {
        fn send(&self, frame: &str) -> bool {
            if self.dead.load(Ordering::SeqCst) {
                return false;
            }
            self.frames.lock().unwrap().push(frame.to_owned());
            true
        }
    }
    fn client(id: u64, tab: Option<&str>, viewer: bool, s: &Arc<Fake>) -> Client {
        Client { id, client_id: tab.map(str::to_owned), non_viewer: !viewer, socket: s.clone() }
    }
    const REQ: fn() -> Value = || json!({"type": "assistant_ui", "requestId": "x"});

    #[test]
    fn only_the_device_that_sent_the_message_is_asked() {
        let d = Devices::default();
        let (laptop, phone) = (Fake::new(), Fake::new());
        d.connect("s", client(1, Some("a"), true, &laptop));
        d.connect("s", client(2, Some("b"), true, &phone));
        d.note_sender("s", Some(2), false);
        assert_eq!(d.deliver("s", &REQ(), true), 1);
        assert_eq!((laptop.got(), phone.got()), (0, 1));
    }

    #[test]
    fn a_message_typed_from_a_tab_makes_it_the_device_open_for_user_opens_on() {
        use super::super::user_devices::{UserDevice, DEVICES};
        let d = Devices::default();
        let (laptop, old) = (Fake::new(), Fake::new());
        let session = "s-open-for-user-device";
        d.connect(session, client(1, Some("tab-laptop-1"), true, &laptop));
        d.connect(session, client(2, None, true, &old));
        d.note_sender(session, Some(1), false);
        let now = jiff::Timestamp::now().as_millisecond();
        assert!(matches!(DEVICES.current(session, now), Some(UserDevice::Browser { client_id, .. }) if client_id == "tab-laptop-1"));
        // A socket with no tab id (an older tab, a script's loopback socket) leaves the device as it was.
        d.note_sender(session, Some(2), false);
        assert!(matches!(DEVICES.current(session, now), Some(UserDevice::Browser { client_id, .. }) if client_id == "tab-laptop-1"));
    }

    #[test]
    fn no_sender_means_no_device_for_strict_and_every_device_for_open_tab() {
        let d = Devices::default();
        let (laptop, phone) = (Fake::new(), Fake::new());
        d.connect("s", client(1, Some("a"), true, &laptop));
        d.connect("s", client(2, Some("b"), true, &phone));
        // Telegram or a watch wrote: nobody is at a PPM screen.
        d.note_sender("s", Some(1), false);
        d.note_sender("s", None, false);
        assert_eq!(d.deliver("s", &REQ(), true), 0);
        assert_eq!((laptop.got(), phone.got()), (0, 0));
        assert_eq!(d.deliver("s", &REQ(), false), 2);
    }

    #[test]
    fn a_kept_sender_survives_a_message_that_is_not_the_users() {
        let d = Devices::default();
        let laptop = Fake::new();
        d.connect("s", client(1, Some("a"), true, &laptop));
        d.note_sender("s", Some(1), false);
        d.note_sender("s", None, true);
        assert_eq!(d.deliver("s", &REQ(), true), 1);
    }

    #[test]
    fn the_same_tab_reconnected_is_the_device_but_a_different_tab_is_not() {
        let d = Devices::default();
        let (old, other, again) = (Fake::new(), Fake::new(), Fake::new());
        d.connect("s", client(1, Some("a"), true, &old));
        d.connect("s", client(2, Some("b"), true, &other));
        d.note_sender("s", Some(1), false);
        d.disconnect("s", 1);
        assert_eq!(d.deliver("s", &REQ(), true), 0, "another tab is not the device the user talks from");
        d.connect("s", client(3, Some("a"), true, &again));
        assert_eq!(d.deliver("s", &REQ(), true), 1);
        assert_eq!((other.got(), again.got()), (0, 1));
    }

    #[test]
    fn a_sender_that_closed_before_its_message_was_noted_is_still_its_tab() {
        let d = Devices::default();
        let (old, other, again) = (Fake::new(), Fake::new(), Fake::new());
        d.connect("s", client(1, Some("a"), true, &old));
        d.connect("s", client(2, Some("b"), true, &other));
        d.disconnect("s", 1);
        d.connect("s", client(3, Some("a"), true, &again));
        // The turn starts after socket 1 went: its tab id is still known.
        d.note_sender("s", Some(1), false);
        assert_eq!(d.deliver("s", &REQ(), true), 1);
        assert_eq!((other.got(), again.got()), (0, 1));
        // A socket that never existed has no tab: nobody is the device.
        d.note_sender("s", Some(99), false);
        assert_eq!(d.deliver("s", &REQ(), true), 0);
    }

    #[test]
    fn one_socket_only_even_when_a_duplicated_tab_carries_the_same_id() {
        let d = Devices::default();
        let (old, one, two) = (Fake::new(), Fake::new(), Fake::new());
        d.connect("s", client(1, Some("a"), true, &old));
        d.note_sender("s", Some(1), false);
        d.disconnect("s", 1);
        d.connect("s", client(2, Some("a"), true, &one));
        d.connect("s", client(3, Some("a"), true, &two));
        assert_eq!(d.deliver("s", &REQ(), true), 1);
        assert_eq!((one.got(), two.got()), (1, 0));
    }

    #[test]
    fn a_tab_with_no_id_does_not_inherit_the_previous_senders() {
        let d = Devices::default();
        let (old_bundle, same_id) = (Fake::new(), Fake::new());
        d.connect("s", client(1, Some("a"), true, &Fake::new()));
        d.connect("s", client(2, None, true, &old_bundle));
        d.note_sender("s", Some(1), false);
        d.note_sender("s", Some(2), false);
        d.disconnect("s", 2);
        d.connect("s", client(3, Some("a"), true, &same_id));
        assert_eq!(d.deliver("s", &REQ(), true), 0, "the id of the earlier sender must not come back");
        assert_eq!(same_id.got(), 0);
    }

    #[test]
    fn a_socket_that_shows_nothing_is_skipped_and_a_dead_one_is_evicted() {
        let d = Devices::default();
        let (hidden, dead, live) = (Fake::new(), Fake::new(), Fake::new());
        d.connect("s", client(1, Some("a"), false, &hidden));
        d.connect("s", client(2, Some("b"), true, &dead));
        d.connect("s", client(3, Some("c"), true, &live));
        d.note_sender("s", Some(1), false);
        assert_eq!(d.deliver("s", &REQ(), true), 0, "a non-viewer sender cannot answer");
        assert_eq!(d.deliver("s", &REQ(), false), 2);
        assert_eq!(hidden.got(), 0);
        dead.dead.store(true, Ordering::SeqCst);
        d.note_sender("s", Some(2), false);
        assert_eq!(d.deliver("s", &REQ(), false), 1, "falls back to the live device after evicting the dead one");
        assert_eq!(d.deliver("s", &REQ(), true), 0, "the dead sender is gone and its tab id has no live socket");
    }

    #[test]
    fn every_showing_device_or_the_one_named_takes_a_frame_and_is_named_by_its_tab() {
        let d = Devices::default();
        let (laptop, phone, hidden, dead) = (Fake::new(), Fake::new(), Fake::new(), Fake::new());
        d.connect("s", client(1, Some("tab-a"), true, &laptop));
        d.connect("s", client(2, None, true, &phone));
        d.connect("s", client(3, Some("cli"), false, &hidden));
        d.connect("s", client(4, Some("gone"), true, &dead));
        dead.dead.store(true, Ordering::SeqCst);
        let all = d.deliver_each("s", &REQ(), None);
        assert_eq!(all, vec![Reached { socket: 1, device: "tab-a".into() }, Reached { socket: 2, device: "socket-2".into() }]);
        assert_eq!((laptop.got(), phone.got(), hidden.got()), (1, 1, 0));
        // The dead socket was evicted: the next frame does not try it.
        assert_eq!(d.deliver_each("s", &REQ(), Some("gone")), vec![]);
        assert_eq!(d.deliver_each("s", &REQ(), Some("socket-2")), vec![Reached { socket: 2, device: "socket-2".into() }]);
        assert_eq!(laptop.got(), 1, "a device not named is left alone");
        assert_eq!(d.deliver_each("nobody", &REQ(), None), vec![]);
    }

    #[test]
    fn two_sockets_of_one_browser_tab_are_one_device() {
        // The same chat shown twice in one browser tab (a tab and a floating window, a split): one device, asked once.
        let d = Devices::default();
        let (first, second, other) = (Fake::new(), Fake::new(), Fake::new());
        d.connect("s", client(1, Some("tab-a"), true, &first));
        d.connect("s", client(2, Some("tab-a"), true, &second));
        d.connect("s", client(3, Some("tab-b"), true, &other));
        assert_eq!(d.deliver_each("s", &REQ(), None), vec![Reached { socket: 1, device: "tab-a".into() }, Reached { socket: 3, device: "tab-b".into() }]);
        assert_eq!((first.got(), second.got(), other.got()), (1, 0, 1));
        // The first one dead: the other socket of the same tab takes it.
        first.dead.store(true, Ordering::SeqCst);
        assert_eq!(d.deliver_each("s", &REQ(), Some("tab-a")), vec![Reached { socket: 2, device: "tab-a".into() }]);
    }

    #[test]
    fn an_unknown_session_and_a_rekeyed_one() {
        let d = Devices::default();
        let s = Fake::new();
        assert_eq!(d.deliver("nope", &REQ(), true), 0);
        d.connect("old", client(1, Some("a"), true, &s));
        d.note_sender("old", Some(1), false);
        d.rekey("old", "thread");
        assert_eq!(d.deliver("old", &REQ(), true), 0);
        assert_eq!(d.deliver("thread", &REQ(), true), 1);
    }
}
