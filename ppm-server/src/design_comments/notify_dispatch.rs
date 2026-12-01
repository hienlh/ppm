//! The production [`Sink`]: hands a reviewer notification to the notification dispatcher
//! (`notifications::broadcast`, TS `notificationService.broadcast("design_review", …)`).
use super::notify::{Delivery, OnSend, Outcome, Payload, Sink};
use crate::{
    notifications::{self, DetailStyle, Options},
    Server,
};
use std::sync::{Mutex, Weak};

pub struct Dispatch(pub Weak<Server>);

impl Sink for Dispatch {
    fn send(&self, p: Payload, on_send: OnSend) -> Delivery {
        let server = self.0.upgrade();
        Box::pin(async move {
            // No server left to deliver through: the same as a switched-off notification.
            let Some(s) = server else { return Outcome::Off };
            // The dispatcher's callback may be asked for more than once; ours runs once.
            let once = Mutex::new(Some(on_send));
            let outcome = notifications::broadcast(
                &s,
                "design_review",
                notifications::Payload {
                    title: p.title,
                    body: p.body,
                    project: p.project,
                    detail: p.detail,
                    detail_style: Some(DetailStyle::Quote),
                    path: p.path,
                    ..Default::default()
                },
                Options {
                    coalesce_key: Some(p.coalesce_key),
                    on_send: Some(Box::new(move || {
                        if let Some(f) = once.lock().unwrap().take() {
                            f();
                        }
                    })),
                    ..Default::default()
                },
            )
            .await;
            match outcome {
                notifications::Outcome::Sent => Outcome::Sent,
                notifications::Outcome::Off => Outcome::Off,
                notifications::Outcome::Replaced => Outcome::Replaced,
                notifications::Outcome::Seen => Outcome::Seen,
            }
        })
    }
}
