//! Voice replies (TS `src/services/voice-reply/`): an answer read aloud on this host. Listen on an answer, or
//! Auto-listen after a voice message ([`follower`]); the audio is stored in `uploads/` and indexed per session
//! ([`index`]), announced on `/ws/global` and, for a Telegram turn, sent there as a voice note.
pub(crate) mod audio;
pub(crate) mod events;
pub(crate) mod follower;
pub(crate) mod index;
pub(crate) mod lang_memo;
pub(crate) mod speak;
pub(crate) mod spoken;
