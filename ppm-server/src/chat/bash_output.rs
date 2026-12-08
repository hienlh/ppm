//! A running Bash or PowerShell command's output, streamed to the chat as `bash_output` while the tool card waits for
//! its result: the tailing half of TS `services/bash-output-spy.ts` (`background_shells::find_output_file` is the
//! discovery half). The CLI writes each command's stdout to `…/tasks/<id>.output`; a spy reads what was added every
//! 100 ms and sends the complete lines, a partial last line waiting for its newline. A foreground command's spy ends with
//! its tool result, a background one's with its task, its `KillShell` or the CLI (`Spies`); one whose file cannot be read
//! ends by itself. The chat's actor owns the spies' tasks (`Turn::bash_spy_tasks`), so an actor that is gone, a panic or
//! an abort included, takes every spy with it. There is no cap on the server, as in TS: the browser keeps the last
//! 500,000 characters.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::broadcast;

/// TS `setInterval(…, 100)` in `startSpy`.
const POLL: Duration = Duration::from_millis(100);

/// The frame TS's socket sends a chat for each read (`broadcast`, not numbered or replayed).
pub(crate) fn frame(tool_use_id: &str, content: &str, line_count: u64) -> Value {
    json!({"type": "bash_output", "toolUseId": tool_use_id, "content": content, "lineCount": line_count})
}

/// One command's `.output` file as read so far (TS `SpyEntry`: `bytesRead`, `lineBuffer`, and its `lineCounters` entry).
pub(crate) struct Tail {
    path: String,
    read: u64,
    /// Bytes after the last newline sent. Kept as bytes, so a character split between two reads is sent whole; TS
    /// decodes each read on its own and sends such a character as two U+FFFD (gaps.md G12 j).
    partial: Vec<u8>,
    lines: u64,
}

impl Tail {
    pub(crate) fn new(path: &str) -> Self {
        Tail { path: path.to_owned(), read: 0, partial: Vec::new(), lines: 0 }
    }

    /// TS `pollFile`: what was added since the last read, as complete lines with the running line count, or `None` when
    /// the file did not grow or the new bytes end mid-line. A file that shrank is left alone, as in TS. An error (the file
    /// cannot be read) ends the spy.
    pub(crate) async fn poll(&mut self) -> std::io::Result<Option<(String, u64)>> {
        let size = tokio::fs::metadata(&self.path).await?.len();
        if size <= self.read {
            return Ok(None);
        }
        let mut file = tokio::fs::File::open(&self.path).await?;
        file.seek(std::io::SeekFrom::Start(self.read)).await?;
        let mut chunk = Vec::new();
        file.take(size - self.read).read_to_end(&mut chunk).await?;
        self.read += chunk.len() as u64;
        self.partial.extend_from_slice(&chunk);
        // A newline byte never sits inside a UTF-8 character, so the lines up to the last one decode whole.
        let Some(last) = self.partial.iter().rposition(|&b| b == b'\n') else { return Ok(None) };
        let rest = self.partial.split_off(last + 1);
        let complete = std::mem::replace(&mut self.partial, rest);
        self.lines += complete.iter().filter(|&&b| b == b'\n').count() as u64;
        Ok(Some((String::from_utf8_lossy(&complete).into_owned(), self.lines)))
    }
}

/// Starts a spy's task in the set its actor owns, first letting go of the ones that ended (a `JoinSet` keeps each until
/// it is joined).
pub(crate) fn spawn_in<F>(tasks: &mut tokio::task::JoinSet<()>, task: F) -> tokio::task::AbortHandle
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    while tasks.try_join_next().is_some() {}
    tasks.spawn(task)
}

/// Sends `path`'s new lines as `bash_output` for `tool_use_id` every 100 ms, until the file cannot be read (TS: the spy
/// stops itself) or the task running this is aborted (`Spies::stop`).
pub(crate) async fn stream(path: &str, tool_use_id: &str, events: &broadcast::Sender<Value>) {
    let mut tail = Tail::new(path);
    // The first read a tick after the start, as `setInterval`; a slow read skips the ticks it covered, as TS's `polling`.
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + POLL, POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        match tail.poll().await {
            Ok(Some((content, lines))) => {
                let _ = events.send(frame(tool_use_id, &content, lines));
            }
            Ok(None) => {}
            Err(_) => return,
        }
    }
}

struct Spy {
    background: bool,
    task: tokio::task::AbortHandle,
}

/// One chat's running spies by tool call (TS `activeSpies`, filtered by session): what stops one. Their tasks belong to
/// the chat's actor, which ends any still running when it goes.
#[derive(Default)]
pub(crate) struct Spies(HashMap<String, Spy>);

impl Spies {
    /// TS `startSpy`'s "already spying this tool".
    pub(crate) fn contains(&self, tool_use_id: &str) -> bool {
        self.0.contains_key(tool_use_id)
    }

    pub(crate) fn insert(&mut self, tool_use_id: &str, background: bool, task: tokio::task::AbortHandle) {
        if let Some(old) = self.0.insert(tool_use_id.to_owned(), Spy { background, task }) {
            old.task.abort();
        }
    }

    /// TS `stopSpy`.
    pub(crate) fn stop(&mut self, tool_use_id: &str) {
        if let Some(spy) = self.0.remove(tool_use_id) {
            spy.task.abort();
        }
    }

    /// A tool result: a foreground command's spy ends with it, a background command keeps running after its result and
    /// its spy keeps reading (TS: `stopSpy` unless `entry.backgroundToolUseIds` holds the call).
    pub(crate) fn stop_foreground(&mut self, tool_use_id: &str) {
        if self.0.get(tool_use_id).is_some_and(|s| !s.background) {
            self.stop(tool_use_id);
        }
    }

    /// The spy ended by itself: its entry goes, so the call is no longer counted as watched.
    pub(crate) fn forget(&mut self, tool_use_id: &str) {
        self.0.remove(tool_use_id);
    }

    /// TS `stopAllForSession`, when the CLI that ran the commands is gone.
    pub(crate) fn stop_all(&mut self) {
        for (_, spy) in self.0.drain() {
            spy.task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[tokio::test]
    async fn complete_lines_go_out_and_a_partial_line_waits_for_its_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b1.output");
        let path_s = path.to_string_lossy().into_owned();
        let mut tail = Tail::new(&path_s);
        assert!(tail.poll().await.is_err(), "no file yet: the spy would stop");
        let mut f = std::fs::File::create(&path).unwrap();
        assert_eq!(tail.poll().await.unwrap(), None, "empty");
        f.write_all(b"one\ntw").unwrap();
        assert_eq!(tail.poll().await.unwrap(), Some(("one\n".to_string(), 1)));
        assert_eq!(tail.poll().await.unwrap(), None, "nothing new");
        f.write_all(b"o").unwrap();
        assert_eq!(tail.poll().await.unwrap(), None, "still mid-line");
        f.write_all(b"\nthree\nfour\n\n").unwrap();
        assert_eq!(tail.poll().await.unwrap(), Some(("two\nthree\nfour\n\n".to_string(), 5)), "the count runs on");
        // A character split between two reads comes out whole.
        f.write_all(&"é".as_bytes()[..1]).unwrap();
        assert_eq!(tail.poll().await.unwrap(), None);
        f.write_all(&"é\n".as_bytes()[1..]).unwrap();
        assert_eq!(tail.poll().await.unwrap(), Some(("é\n".to_string(), 6)));
        // A file that shrank is left alone (TS: `size <= bytesRead`).
        f.set_len(2).unwrap();
        assert_eq!(tail.poll().await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_stream_sends_bash_output_frames_and_ends_when_the_file_goes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b2.output");
        std::fs::write(&path, "a\nb\npart").unwrap();
        let (tx, mut rx) = broadcast::channel(16);
        let path_s = path.to_string_lossy().into_owned();
        let task = tokio::spawn(async move { stream(&path_s, "toolu_1", &tx).await });
        let first = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(first, json!({"type": "bash_output", "toolUseId": "toolu_1", "content": "a\nb\n", "lineCount": 2}));
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"ial\n").unwrap();
        let second = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(second["content"], "partial\n");
        assert_eq!(second["lineCount"], 3);
        std::fs::remove_file(&path).unwrap();
        tokio::time::timeout(Duration::from_secs(2), task).await.expect("the spy ends once its file is gone").unwrap();
    }

    #[tokio::test]
    async fn a_result_ends_only_a_foreground_spy_and_stop_all_ends_every_one() {
        let forever = || tokio::spawn(std::future::pending::<()>());
        let (fg, bg, other) = (forever(), forever(), forever());
        let mut spies = Spies::default();
        spies.insert("fg", false, fg.abort_handle());
        spies.insert("bg", true, bg.abort_handle());
        spies.insert("other", false, other.abort_handle());
        spies.stop_foreground("fg");
        spies.stop_foreground("bg");
        assert!(fg.await.unwrap_err().is_cancelled());
        assert!(spies.contains("bg") && !spies.contains("fg"));
        spies.stop("bg");
        assert!(bg.await.unwrap_err().is_cancelled());
        spies.stop_all();
        assert!(other.await.unwrap_err().is_cancelled(), "the CLI going stops what is left");
    }

    #[tokio::test]
    async fn the_set_lets_go_of_ended_spies_and_its_owner_going_ends_the_rest() {
        let mut tasks = tokio::task::JoinSet::new();
        spawn_in(&mut tasks, async {});
        tokio::time::sleep(Duration::from_millis(50)).await;
        let forever = spawn_in(&mut tasks, std::future::pending());
        assert_eq!(tasks.len(), 1, "the ended task was let go of");
        drop(tasks);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(forever.is_finished(), "dropping the set ends its tasks");
    }
}
