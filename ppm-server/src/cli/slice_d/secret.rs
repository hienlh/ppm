//! A secret a `ppm` settings command needs (a bot token, an access token, an MCP server's env or
//! header value), typed by a person at a terminal with the echo off. Never taken as an argument.
//!
//! Ports `src/cli/utils/secret-prompt.ts` and `src/cli/utils/tty-prompt.ts` (`b22b8718`): refused
//! from an AI chat and without a terminal on both ends; raw mode rather than a line reader, so the
//! echo can be switched off.

use super::{ai_chat_refusal_text, fail};
use crate::{basic::appearance::js_trim, cli::client::in_ai_chat};
use std::io::{IsTerminal, Read, Write};

/// A terminal on both ends: someone is there to answer.
pub(crate) fn can_ask_on_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// `promptSecret`: the typed answer, trimmed. Exits on a refusal or a cancelled prompt.
pub(super) fn prompt_secret(question: &str, what: &str, where_str: &str) -> String {
    if in_ai_chat() {
        fail(&ai_chat_refusal_text(what, where_str));
    }
    if !can_ask_on_terminal() {
        fail(&format!(
            "{what} is typed at a terminal, never passed as an argument, and this command has none. Run it in a terminal, or set it in PPM → {where_str}."
        ));
    }
    match ask_on_terminal(question, true) {
        Some(typed) => js_trim(&typed).to_owned(),
        None => fail("Cancelled; nothing was changed."),
    }
}

/// What typing did to the answer so far: the text to echo, and the end of the line if reached.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Typed {
    pub echo: String,
    /// `Some(Some(answer))` for Enter, `Some(None)` for Ctrl+C / Ctrl+D.
    pub done: Option<Option<String>>,
}

/// The line editor of `askOnTerminal`'s `onData`: one chunk at a time, one code point at a time.
#[derive(Default)]
pub(super) struct LineEditor {
    value: String,
    hidden: bool,
}

impl LineEditor {
    pub(super) fn new(hidden: bool) -> LineEditor {
        LineEditor { value: String::new(), hidden }
    }

    pub(super) fn feed(&mut self, chunk: &str) -> Typed {
        let mut echo = String::new();
        for ch in chunk.chars() {
            match ch {
                '\r' | '\n' => {
                    return Typed { echo, done: Some(Some(std::mem::take(&mut self.value))) }
                }
                '\u{3}' | '\u{4}' => return Typed { echo, done: Some(None) },
                '\u{7f}' | '\u{8}' => {
                    if self.value.pop().is_some() && !self.hidden {
                        echo.push_str("\u{8} \u{8}");
                    }
                }
                // Arrow keys and the rest of the control sequences are not part of an answer.
                c if c < ' ' => {}
                c => {
                    self.value.push(c);
                    if !self.hidden {
                        echo.push(c);
                    }
                }
            }
        }
        Typed { echo, done: None }
    }
}

/// Node's `StringDecoder('utf8')`: complete characters out, an incomplete tail kept for the next
/// read, invalid bytes as U+FFFD.
fn decode_chunk(pending: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                out.push_str(s);
                pending.clear();
                return out;
            }
            Err(e) => {
                let good = e.valid_up_to();
                out.push_str(std::str::from_utf8(&pending[..good]).unwrap_or_default());
                match e.error_len() {
                    None => {
                        pending.drain(..good);
                        return out;
                    }
                    Some(bad) => {
                        out.push('\u{fffd}');
                        pending.drain(..good + bad);
                    }
                }
            }
        }
    }
}

/// The terminal would not switch to raw mode (the echo would stay on), so nothing was asked.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RawModeUnavailable;

/// `askOnTerminal`: ask `question` and return what was typed, or `None` when it was cancelled
/// with Ctrl+C or Ctrl+D (or the input ended). `hidden` shows nothing of what is typed.
pub(crate) fn ask_on_terminal(question: &str, hidden: bool) -> Option<String> {
    let mut stdout = std::io::stdout();
    let mut stdin = std::io::stdin().lock();
    match ask_with(question, hidden, raw::enter, &mut stdin, &mut stdout) {
        Ok(answer) => answer,
        Err(RawModeUnavailable) => fail(
            "The terminal could not be switched to raw mode, so a secret cannot be typed without it showing; nothing was read or changed.",
        ),
    }
}

/// The body of `ask_on_terminal` with the terminal's raw mode, input and output handed in.
/// `enter` must succeed before the question is shown or a byte is read: the TS calls `setRawMode`
/// before it installs its data handler, and a prompt that read a secret with the echo still on
/// would print it. The guard it returns restores the terminal when dropped.
fn ask_with<G, R: Read, W: Write>(
    question: &str,
    hidden: bool,
    enter: impl FnOnce() -> Option<G>,
    input: &mut R,
    out: &mut W,
) -> Result<Option<String>, RawModeUnavailable> {
    // Raw before the question is shown (the TS writes it first): no key typed on sight of the
    // prompt can be echoed or take Ctrl+C as a signal in between.
    let raw = enter().ok_or(RawModeUnavailable)?;
    let _ = write!(out, "{question}");
    let _ = out.flush();
    let mut editor = LineEditor::new(hidden);
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = [0u8; 1024];
    let answer = loop {
        let n = match input.read(&mut buf) {
            Ok(0) | Err(_) => break None,
            Ok(n) => n,
        };
        pending.extend_from_slice(&buf[..n]);
        let typed = editor.feed(&decode_chunk(&mut pending));
        if !typed.echo.is_empty() {
            let _ = write!(out, "{}", typed.echo);
            let _ = out.flush();
        }
        if let Some(done) = typed.done {
            break done;
        }
    };
    drop(raw);
    let _ = writeln!(out);
    let _ = out.flush();
    Ok(answer)
}

#[cfg(unix)]
mod raw {
    use rustix::termios::{
        tcgetattr, tcsetattr, ControlModes, InputModes, LocalModes, OptionalActions, OutputModes,
        SpecialCodeIndex, Termios,
    };

    /// libuv's `UV_TTY_MODE_RAW`, which is what Node's `setRawMode(true)` does; restored on drop.
    pub(super) struct Guard(Termios);

    pub(super) fn enter() -> Option<Guard> {
        let stdin = std::io::stdin();
        let saved = tcgetattr(&stdin).ok()?;
        let mut raw = saved.clone();
        raw.input_modes &= !(InputModes::BRKINT
            | InputModes::ICRNL
            | InputModes::INPCK
            | InputModes::ISTRIP
            | InputModes::IXON);
        raw.output_modes |= OutputModes::ONLCR;
        raw.control_modes |= ControlModes::CS8;
        raw.local_modes &=
            !(LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN | LocalModes::ISIG);
        raw.special_codes[SpecialCodeIndex::VMIN] = 1;
        raw.special_codes[SpecialCodeIndex::VTIME] = 0;
        tcsetattr(&stdin, OptionalActions::Drain, &raw).ok()?;
        Some(Guard(saved))
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = tcsetattr(&std::io::stdin(), OptionalActions::Drain, &self.0);
        }
    }
}

#[cfg(windows)]
mod raw {
    //! libuv's raw mode on a Windows console: no echo, no line buffering, no Ctrl+C processing.
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const ENABLE_PROCESSED_INPUT: u32 = 0x1;
    const ENABLE_LINE_INPUT: u32 = 0x2;
    const ENABLE_ECHO_INPUT: u32 = 0x4;

    extern "system" {
        fn GetStdHandle(which: u32) -> isize;
        fn GetConsoleMode(handle: isize, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: isize, mode: u32) -> i32;
    }

    pub(super) struct Guard {
        handle: isize,
        saved: u32,
    }

    pub(super) fn enter() -> Option<Guard> {
        // SAFETY: plain kernel32 calls on the process's own stdin handle.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut saved = 0u32;
            if GetConsoleMode(handle, &mut saved) == 0 {
                return None;
            }
            let raw = saved & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT);
            if SetConsoleMode(handle, raw) == 0 {
                return None;
            }
            Some(Guard { handle, saved })
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: restores the mode read in `enter`.
            unsafe {
                SetConsoleMode(self.handle, self.saved);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_ends_the_line_and_drops_the_rest_of_the_chunk() {
        let mut e = LineEditor::new(true);
        let t = e.feed("abc\rdef");
        assert_eq!(t, Typed { echo: String::new(), done: Some(Some("abc".into())) });
    }

    #[test]
    fn ctrl_c_and_ctrl_d_cancel() {
        for key in ["\u{3}", "\u{4}"] {
            let mut e = LineEditor::new(true);
            assert_eq!(e.feed(&format!("ab{key}cd")).done, Some(None));
        }
    }

    #[test]
    fn backspace_removes_a_whole_code_point_and_echoes_only_when_visible() {
        let mut hidden = LineEditor::new(true);
        let t = hidden.feed("a😀\u{7f}b\n");
        assert_eq!(t.done, Some(Some("ab".into())));
        assert_eq!(t.echo, "");

        let mut shown = LineEditor::new(false);
        let t = shown.feed("a😀\u{7f}\u{7f}\u{7f}");
        // The third backspace has nothing to remove, so it echoes nothing.
        assert_eq!(t.echo, "a😀\u{8} \u{8}\u{8} \u{8}");
        assert_eq!(shown.feed("\r").done, Some(Some(String::new())));
    }

    #[test]
    fn escape_sequences_leave_only_their_printable_tail() {
        // An arrow key is ESC [ A: ESC is dropped, "[A" is typed text (as in the TS loop).
        let mut e = LineEditor::new(true);
        assert_eq!(e.feed("x\u{1b}[Ay\n").done, Some(Some("x[Ay".into())));
    }

    #[test]
    fn the_decoder_keeps_a_split_character_and_replaces_invalid_bytes() {
        let bytes = "é€".as_bytes();
        let mut pending = bytes[..3].to_vec(); // é + first byte of €
        assert_eq!(decode_chunk(&mut pending), "é");
        pending.extend_from_slice(&bytes[3..]);
        assert_eq!(decode_chunk(&mut pending), "€");
        let mut bad = vec![b'a', 0xff, b'b'];
        assert_eq!(decode_chunk(&mut bad), "a\u{fffd}b");
    }

    /// Fails the test the moment the prompt touches the terminal's input or output.
    struct Untouchable;
    impl Read for Untouchable {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("a secret was read although raw mode never came on");
        }
    }
    impl Write for Untouchable {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            panic!("the prompt was written although raw mode never came on");
        }
        fn flush(&mut self) -> std::io::Result<()> {
            panic!("the prompt was flushed although raw mode never came on");
        }
    }

    #[test]
    fn no_raw_mode_means_no_prompt_and_no_read() {
        let mut io = Untouchable;
        let mut out = Untouchable;
        let got = ask_with("token: ", true, || None::<()>, &mut io, &mut out);
        assert_eq!(got, Err(RawModeUnavailable));
    }

    #[test]
    fn with_raw_mode_the_question_is_shown_after_it_and_the_guard_goes_before_the_newline() {
        use std::cell::RefCell;
        let events = RefCell::new(Vec::<&str>::new());
        struct Guard<'a>(&'a RefCell<Vec<&'static str>>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push("restored");
            }
        }
        let mut input: &[u8] = b"abc\r";
        let mut out = Vec::new();
        let got = ask_with(
            "token: ",
            true,
            || {
                events.borrow_mut().push("raw");
                Some(Guard(&events))
            },
            &mut input,
            &mut out,
        );
        assert_eq!(got, Ok(Some("abc".to_owned())));
        assert_eq!(String::from_utf8(out).unwrap(), "token: \n");
        assert_eq!(*events.borrow(), ["raw", "restored"]);
    }
}
