//! Pinned element comments of a design, for the owner and for reviewers on a share link.
//! Ported from the TS `design-comments*` services and routes (reference b22b8718).
pub(crate) mod guest;
pub(crate) mod html_source;
pub(crate) mod model;
pub(crate) mod notify;
pub(crate) mod notify_dispatch;
pub(crate) mod owner;
pub(crate) mod quote;
pub(crate) mod service;
pub(crate) mod store;

pub(crate) use store::{resolve_design_dir, State};
