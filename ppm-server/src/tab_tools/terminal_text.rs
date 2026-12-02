//! A terminal's output as text, the way its screen shows it (`terminal-text.ts`). The reference replays the raw bytes through
//! `@xterm/headless`; ppm-rs has no terminal emulator crate, so this replays them through the subset of xterm.js's input handler
//! a shell and its line editor use: printing with wraparound, carriage return, line feed and scrolling, cursor moves, erases,
//! insert/delete of characters and lines, scroll regions, saved cursors and the alternate screen. Everything else (colors,
//! modes, OSC titles, device queries) moves nothing on the screen and is skipped. A carriage return, cursor move or erase is
//! applied rather than stripped, so a progress bar reads as its last state and a line editor's redraws as the line typed.

/// xterm's scrollback in rows, as the reference sets it.
const SCROLLBACK: usize = 100_000;
/// Cells kept in the scrollback at most: older rows go first once it holds more. A blank row costs none, so the row
/// count is the reference's; a row costs as many cells as reach its last printed column. More than `read_terminal`
/// can return (1,000 lines of 1,000 columns).
const SCROLLBACK_CELLS: usize = 1_000_000;
/// The work one replay may do (a character read, a cell written, a row moved or blanked): past it the replay stops, and
/// `render` replays only the last `TAIL_BYTES` of the output instead, where the latest state is (or, when even that is
/// too much, the state it reached). Ordinary output costs a few units a byte, so only escape sequences that scroll or
/// insert lines by the thousand reach it; one sequence does at most `MAX_SEQUENCE_WORK`.
const WORK_BUDGET: u64 = 40_000_000;
const TAIL_BYTES: usize = 64 * 1024;
#[cfg(test)]
const MAX_SEQUENCE_WORK: u64 = (SCROLLBACK + 500) as u64 * 3;

pub(super) struct Screen {
    /// Oldest first. A row the terminal wrapped is joined back to the line it continues.
    pub lines: Vec<String>,
    /// A full-screen program (an editor, `top`) has the screen: `lines` is that screen alone.
    pub full_screen: bool,
}

#[derive(Clone, PartialEq)]
enum Cell {
    /// Never written, or erased: a space inside a line, nothing at its end.
    Null,
    /// A printed character.
    Char(char),
    /// A printed character with the combining marks drawn on it, appended in place (amortized: a long run of marks
    /// on one character is linear, and bounded by the output's size).
    Marked(String),
    /// The second column of a wide character.
    Pad,
}

/// A row's cells up to the last one written; the rest of the row is null cells, which take no memory.
#[derive(Clone)]
struct Row {
    cells: Vec<Cell>,
    wrapped: bool,
}

impl Row {
    fn blank(wrapped: bool) -> Row {
        Row { cells: Vec::new(), wrapped }
    }

    /// Sets cell `x`; answers how many cells the row grew by.
    fn set(&mut self, x: usize, cell: Cell) -> usize {
        if x >= self.cells.len() {
            if cell == Cell::Null {
                return 0;
            }
            let grown = x + 1 - self.cells.len();
            self.cells.resize(x + 1, Cell::Null);
            self.cells[x] = cell;
            return grown;
        }
        self.cells[x] = cell;
        0
    }

    /// Nulls `from..to`; answers how many cells it touched.
    fn erase(&mut self, from: usize, to: usize) -> usize {
        let len = self.cells.len();
        if to >= len {
            self.cells.truncate(from.min(len));
            return len.saturating_sub(from);
        }
        for cell in &mut self.cells[from.min(to)..to] {
            *cell = Cell::Null;
        }
        to.saturating_sub(from)
    }

    /// `translateToString(trimRight)`: a null cell is a space, and trimming drops only the cells nothing was printed in.
    fn text(&self, trim: bool, cols: usize) -> String {
        let end = if trim {
            self.cells.iter().rposition(|c| matches!(c, Cell::Char(_) | Cell::Marked(_))).map_or(0, |i| i + 1)
        } else {
            self.cells.len()
        };
        let mut out = String::new();
        for cell in &self.cells[..end] {
            match cell {
                Cell::Null => out.push(' '),
                Cell::Char(c) => out.push(*c),
                Cell::Marked(s) => out.push_str(s),
                Cell::Pad => {}
            }
        }
        if !trim {
            out.extend(std::iter::repeat_n(' ', cols.saturating_sub(self.cells.len())));
        }
        out
    }
}

struct Buffer {
    lines: std::collections::VecDeque<Row>,
    ybase: usize,
    x: usize,
    y: usize,
    max: usize,
    saved: (usize, usize),
    /// Cells held by the rows above `ybase`, which nothing writes to again.
    scrolled_cells: usize,
}

impl Buffer {
    fn new(rows: usize, scrollback: usize) -> Buffer {
        Buffer {
            lines: (0..rows).map(|_| Row::blank(false)).collect(),
            ybase: 0,
            x: 0,
            y: 0,
            max: rows + scrollback,
            saved: (0, 0),
            scrolled_cells: 0,
        }
    }

    /// The screen's top row has gone into the scrollback: drop the oldest rows past the row or cell limit.
    fn scrolled(&mut self, cells: usize) {
        self.ybase += 1;
        self.scrolled_cells += cells;
        while self.ybase > 0 && (self.lines.len() > self.max || self.scrolled_cells > SCROLLBACK_CELLS) {
            let gone = self.lines.pop_front().map_or(0, |r| r.cells.len());
            self.scrolled_cells -= gone;
            self.ybase -= 1;
        }
    }
}

struct Term {
    cols: usize,
    rows: usize,
    normal: Buffer,
    alt: Buffer,
    alternate: bool,
    top: usize,
    bottom: usize,
    /// Work done so far (`WORK_BUDGET`).
    work: u64,
}

/// East Asian wide and fullwidth ranges xterm draws two columns wide (its Unicode 6 table, the default).
fn wide(c: char) -> bool {
    let c = c as u32;
    matches!(c,
        0x1100..=0x115F | 0x2329..=0x232A | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE10..=0xFE19 | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x2FFFD | 0x30000..=0x3FFFD)
}

/// Combining marks and other characters xterm draws on the character before them.
fn zero_width(c: char) -> bool {
    let c = c as u32;
    matches!(c,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x0610..=0x061A | 0x064B..=0x065F | 0x0E31 | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E | 0x1160..=0x11FF | 0x200B..=0x200F | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0xE0100..=0xE01EF)
}

impl Term {
    fn new(cols: usize, rows: usize) -> Term {
        Term { cols, rows, normal: Buffer::new(rows, SCROLLBACK), alt: Buffer::new(rows, 0), alternate: false, top: 0, bottom: rows - 1, work: 0 }
    }

    fn buf(&mut self) -> &mut Buffer {
        if self.alternate { &mut self.alt } else { &mut self.normal }
    }

    fn row(&mut self, y: usize) -> &mut Row {
        let b = self.buf();
        let at = b.ybase + y;
        &mut b.lines[at]
    }

    fn restrict(&mut self) {
        let (cols, rows) = (self.cols, self.rows);
        let b = self.buf();
        b.x = b.x.min(cols - 1);
        b.y = b.y.min(rows - 1);
    }

    /// One line up inside the scroll region; with the region at the top of the screen the top line goes to the scrollback.
    fn scroll(&mut self, wrapped: bool) {
        let (rows, top, bottom) = (self.rows, self.top, self.bottom);
        // Rows moved: below the region at the top of the screen, the region itself inside one.
        self.work += if top == 0 { rows - bottom } else { bottom - top + 1 } as u64;
        let b = self.buf();
        if top == 0 {
            let entering = b.lines[b.ybase].cells.len();
            b.lines.insert(b.ybase + bottom + 1, Row::blank(wrapped));
            b.scrolled(entering);
        } else {
            b.lines.remove(b.ybase + top);
            b.lines.insert(b.ybase + bottom, Row::blank(wrapped));
        }
    }

    fn scroll_down(&mut self) {
        let (rows, top, bottom) = (self.rows, self.top, self.bottom);
        self.work += (rows - top) as u64;
        let b = self.buf();
        b.lines.remove(b.ybase + bottom);
        b.lines.insert(b.ybase + top, Row::blank(false));
    }

    fn line_feed(&mut self) {
        let (cols, bottom, rows) = (self.cols, self.bottom, self.rows);
        let b = self.buf();
        b.y += 1;
        let scroll = b.y == bottom + 1;
        if scroll {
            b.y -= 1;
        } else if b.y >= rows {
            b.y = rows - 1;
        }
        if b.x >= cols {
            b.x -= 1;
        }
        if scroll {
            self.scroll(false);
        }
    }

    fn print(&mut self, c: char) {
        if zero_width(c) {
            let cols = self.cols;
            let b = self.buf();
            if b.x > 0 {
                let (x, y) = (b.x.min(cols) - 1, b.y);
                let row = self.row(y);
                let mut at = x;
                while at > 0 && row.cells.get(at) == Some(&Cell::Pad) {
                    at -= 1;
                }
                match row.cells.get_mut(at) {
                    Some(Cell::Marked(text)) => text.push(c),
                    Some(cell @ Cell::Char(_)) => {
                        let Cell::Char(base) = *cell else { unreachable!() };
                        *cell = Cell::Marked(format!("{base}{c}"));
                    }
                    _ => {}
                }
            }
            return;
        }
        let width = if wide(c) { 2 } else { 1 };
        let cols = self.cols;
        if self.buf().x + width > cols {
            let (x, y) = (self.buf().x, self.buf().y);
            // A wide character that does not fit leaves the last column empty.
            if x < cols {
                self.row(y).set(x, Cell::Null);
            }
            let bottom = self.bottom;
            let rows = self.rows;
            let b = self.buf();
            b.x = 0;
            b.y += 1;
            if b.y == bottom + 1 {
                b.y -= 1;
                self.scroll(true);
            } else {
                if b.y >= rows {
                    b.y = rows - 1;
                }
                let y = b.y;
                self.row(y).wrapped = true;
            }
        }
        let (x, y) = (self.buf().x, self.buf().y);
        let row = self.row(y);
        let mut grown = row.set(x, Cell::Char(c));
        if width == 2 {
            grown += row.set(x + 1, Cell::Pad);
        }
        self.work += grown as u64;
        self.buf().x += width;
    }

    fn erase(&mut self, y: usize, from: usize, to: usize) {
        let cols = self.cols;
        let touched = self.row(y).erase(from.min(cols), to.min(cols));
        self.work += touched as u64;
    }

    /// Blanks screen row `y`.
    fn clear_row(&mut self, y: usize) {
        self.work += 1;
        *self.row(y) = Row::blank(false);
    }

    fn csi(&mut self, private: bool, params: &[usize], final_: char) {
        let p = |i: usize, d: usize| params.get(i).copied().filter(|n| *n > 0).unwrap_or(d);
        let (cols, rows) = (self.cols, self.rows);
        match (private, final_) {
            (false, 'A') => {
                let top = self.top;
                let b = self.buf();
                b.y = if b.y >= top { b.y.saturating_sub(p(0, 1)).max(top) } else { b.y.saturating_sub(p(0, 1)) };
                self.restrict();
            }
            (false, 'B') => {
                let bottom = self.bottom;
                let b = self.buf();
                b.y = if b.y <= bottom { (b.y + p(0, 1)).min(bottom) } else { (b.y + p(0, 1)).min(rows - 1) };
                self.restrict();
            }
            (false, 'C' | 'a') => {
                self.buf().x += p(0, 1);
                self.restrict();
            }
            (false, 'D') => {
                self.restrict();
                let b = self.buf();
                b.x = b.x.saturating_sub(p(0, 1));
            }
            (false, 'E') => {
                let b = self.buf();
                b.y = (b.y + p(0, 1)).min(rows - 1);
                b.x = 0;
            }
            (false, 'F') => {
                let b = self.buf();
                b.y = b.y.saturating_sub(p(0, 1));
                b.x = 0;
            }
            (false, 'G' | '`') => {
                self.buf().x = p(0, 1) - 1;
                self.restrict();
            }
            (false, 'H' | 'f') => {
                let b = self.buf();
                b.y = p(0, 1) - 1;
                b.x = p(1, 1) - 1;
                self.restrict();
            }
            (false, 'd') => {
                self.buf().y = p(0, 1) - 1;
                self.restrict();
            }
            (false, 'J') => {
                self.restrict();
                let (x, y) = (self.buf().x, self.buf().y);
                match params.first().copied().unwrap_or(0) {
                    0 => {
                        self.erase(y, x, cols);
                        // Erasing a row from its first column ends the wrap that joined it to the row above (xterm's `clearWrap`).
                        if x == 0 {
                            self.row(y).wrapped = false;
                        }
                        for j in y + 1..rows {
                            self.clear_row(j);
                        }
                    }
                    1 => {
                        for j in 0..y {
                            self.clear_row(j);
                        }
                        self.erase(y, 0, x + 1);
                        self.row(y).wrapped = false;
                        if x + 1 >= cols && y + 1 < rows {
                            self.row(y + 1).wrapped = false;
                        }
                    }
                    2 => {
                        for j in 0..rows {
                            self.clear_row(j);
                        }
                    }
                    3 => {
                        let b = self.buf();
                        let base = b.ybase;
                        b.lines.drain(..base);
                        b.ybase = 0;
                        b.scrolled_cells = 0;
                        self.work += base as u64;
                    }
                    _ => {}
                }
            }
            (false, 'K') => {
                self.restrict();
                let (x, y) = (self.buf().x, self.buf().y);
                match params.first().copied().unwrap_or(0) {
                    0 => {
                        self.erase(y, x, cols);
                        if x == 0 {
                            self.row(y).wrapped = false;
                        }
                    }
                    1 => self.erase(y, 0, x + 1),
                    2 => {
                        self.erase(y, 0, cols);
                        self.row(y).wrapped = false;
                    }
                    _ => {}
                }
            }
            (false, '@') => {
                self.restrict();
                let (x, y, n) = (self.buf().x, self.buf().y, p(0, 1));
                let n = n.min(cols - x);
                let row = self.row(y);
                if x < row.cells.len() {
                    row.cells.splice(x..x, std::iter::repeat_n(Cell::Null, n));
                    row.cells.truncate(cols);
                }
                self.work += cols as u64;
            }
            (false, 'P') => {
                self.restrict();
                let (x, y, n) = (self.buf().x, self.buf().y, p(0, 1));
                let row = self.row(y);
                let len = row.cells.len();
                if x < len {
                    row.cells.drain(x..(x + n.min(cols - x)).min(len));
                }
                self.work += cols as u64;
            }
            (false, 'X') => {
                self.restrict();
                let (x, y) = (self.buf().x, self.buf().y);
                self.erase(y, x, x + p(0, 1));
            }
            (false, 'L' | 'M') => {
                self.restrict();
                let (y, top, bottom) = (self.buf().y, self.top, self.bottom);
                if y < top || y > bottom {
                    return;
                }
                let n = p(0, 1).min(bottom - y + 1);
                self.work += (n * (rows - y)) as u64;
                for _ in 0..n {
                    let b = self.buf();
                    let base = b.ybase;
                    if final_ == 'L' {
                        b.lines.remove(base + bottom);
                        b.lines.insert(base + y, Row::blank(false));
                    } else {
                        b.lines.remove(base + y);
                        b.lines.insert(base + bottom, Row::blank(false));
                    }
                }
                self.buf().x = 0;
            }
            // Past the region's height (or, at the top of the screen, the whole buffer) more scrolling changes nothing.
            (false, 'S') => {
                let most = if self.top == 0 { self.buf().max } else { self.bottom - self.top + 1 };
                for _ in 0..p(0, 1).min(most) {
                    self.scroll(false);
                }
            }
            (false, 'T') => {
                for _ in 0..p(0, 1).min(self.bottom - self.top + 1) {
                    self.scroll_down();
                }
            }
            (false, 'r') => {
                let top = p(0, 1) - 1;
                let bottom = params.get(1).copied().filter(|n| *n > 0 && *n <= rows).unwrap_or(rows) - 1;
                if top < bottom {
                    self.top = top;
                    self.bottom = bottom;
                    let b = self.buf();
                    b.x = 0;
                    b.y = 0;
                }
            }
            (false, 's') => {
                let b = self.buf();
                b.saved = (b.x, b.y);
            }
            (false, 'u') => {
                let b = self.buf();
                (b.x, b.y) = b.saved;
                self.restrict();
            }
            (true, 'h' | 'l') => {
                for mode in params {
                    if matches!(mode, 47 | 1047 | 1049) {
                        self.switch(final_ == 'h', *mode == 1049);
                    }
                }
            }
            _ => {}
        }
    }

    fn switch(&mut self, to_alt: bool, save: bool) {
        if to_alt == self.alternate {
            return;
        }
        if to_alt {
            if save {
                self.normal.saved = (self.normal.x, self.normal.y);
            }
            let (x, y) = (self.normal.x, self.normal.y);
            self.alt = Buffer::new(self.rows, 0);
            (self.alt.x, self.alt.y) = (x, y);
            self.alternate = true;
        } else {
            self.alternate = false;
            (self.normal.x, self.normal.y) = (self.alt.x, self.alt.y);
            if save {
                (self.normal.x, self.normal.y) = self.normal.saved;
            }
            self.restrict();
        }
    }

    /// Replays `raw`; false when it stopped at `WORK_BUDGET`.
    fn write(&mut self, raw: &str) -> bool {
        let mut it = raw.chars().peekable();
        while let Some(c) = it.next() {
            self.work += 1;
            if self.work > WORK_BUDGET {
                return false;
            }
            match c {
                '\x1b' => match it.next() {
                    Some('[') => self.read_csi(&mut it),
                    Some(']' | 'P' | 'X' | '^' | '_') => {
                        // A string ends at BEL or ST (ESC \).
                        while let Some(c) = it.next() {
                            if c == '\x07' || c == '\u{9c}' {
                                break;
                            }
                            if c == '\x1b' {
                                if it.peek() == Some(&'\\') {
                                    it.next();
                                }
                                break;
                            }
                        }
                    }
                    Some('(' | ')' | '*' | '+' | '-' | '.' | '/' | '#' | '%' | ' ') => {
                        it.next();
                    }
                    Some('7') => {
                        let b = self.buf();
                        b.saved = (b.x, b.y);
                    }
                    Some('8') => {
                        let b = self.buf();
                        (b.x, b.y) = b.saved;
                        self.restrict();
                    }
                    Some('D') => self.index(),
                    Some('E') => {
                        self.buf().x = 0;
                        self.index();
                    }
                    Some('M') => {
                        let top = self.top;
                        let b = self.buf();
                        if b.y == top {
                            self.scroll_down();
                        } else if b.y > 0 {
                            b.y -= 1;
                        }
                    }
                    Some('c') => {
                        let work = self.work;
                        *self = Term::new(self.cols, self.rows);
                        self.work = work;
                    }
                    _ => {}
                },
                '\u{9b}' => self.read_csi(&mut it),
                '\r' => self.buf().x = 0,
                '\n' | '\x0b' | '\x0c' => self.line_feed(),
                '\x08' => {
                    self.restrict();
                    let b = self.buf();
                    b.x = b.x.saturating_sub(1);
                }
                '\t' => {
                    let cols = self.cols;
                    let b = self.buf();
                    b.x = ((b.x / 8 + 1) * 8).min(cols - 1);
                }
                c if (c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32)) => {}
                c => self.print(c),
            }
        }
        true
    }

    fn index(&mut self) {
        let (bottom, rows) = (self.bottom, self.rows);
        let b = self.buf();
        if b.y == bottom {
            self.scroll(false);
        } else if b.y + 1 < rows {
            b.y += 1;
        }
    }

    fn read_csi(&mut self, it: &mut std::iter::Peekable<std::str::Chars>) {
        let mut private = false;
        let mut other = false;
        let mut params = vec![0usize];
        for c in it.by_ref() {
            match c {
                '0'..='9' => {
                    let last = params.last_mut().unwrap();
                    *last = last.saturating_mul(10).saturating_add(c as usize - '0' as usize).min(99_999);
                }
                ';' | ':' => params.push(0),
                '?' => private = true,
                '<' | '=' | '>' | '!' | '"' | '$' | '\'' | ' ' | '#' | '*' | '+' => other = true,
                '\x18' | '\x1a' => return,
                c if ('\x40'..='\x7e').contains(&c) => {
                    if !other {
                        self.csi(private, &params, c);
                    }
                    return;
                }
                _ => {}
            }
        }
    }
}

/// Replays `raw` on a terminal of the PTY's size.
pub(super) fn render(raw: &str, cols: u16, rows: u16) -> Screen {
    let cols = (cols as usize).clamp(20, 1000);
    let rows = (rows as usize).clamp(2, 500);
    screen_of(&replay(raw, cols, rows), cols)
}

/// Replays `raw`, or only its last `TAIL_BYTES` when the whole of it is more work than `WORK_BUDGET`.
fn replay(raw: &str, cols: usize, rows: usize) -> Term {
    let mut term = Term::new(cols, rows);
    if term.write(raw) {
        return term;
    }
    let mut start = raw.len().saturating_sub(TAIL_BYTES);
    while !raw.is_char_boundary(start) {
        start += 1;
    }
    let mut term = Term::new(cols, rows);
    term.write(&raw[start..]);
    term
}

fn screen_of(term: &Term, cols: usize) -> Screen {
    let buffer = if term.alternate { &term.alt } else { &term.normal };
    let mut lines: Vec<String> = Vec::new();
    for (i, line) in buffer.lines.iter().enumerate() {
        // A row the next one continues runs to the edge: its trailing spaces are the line's own.
        let text = line.text(!buffer.lines.get(i + 1).is_some_and(|n| n.wrapped), cols);
        match lines.last_mut() {
            Some(last) if line.wrapped => last.push_str(&text),
            _ => lines.push(text),
        }
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    Screen { lines, full_screen: term.alternate }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(raw: &str, cols: u16) -> Vec<String> {
        render(raw, cols, 5).lines
    }

    #[test]
    fn carriage_returns_and_erases_leave_the_last_state() {
        assert_eq!(lines("10%\r50%\r100%\r\ndone\r\n", 80), ["100%", "done"]);
        assert_eq!(lines("echo hellx\x08\x1b[Ko world\r\n", 80), ["echo hello world"]);
        assert_eq!(lines("$ git sta\x1b[90mtus\x1b[0m\x1b[3D\x1b[K\r\n", 80), ["$ git sta"]);
    }

    #[test]
    fn a_wrapped_row_joins_the_line_it_continues() {
        let long = "x".repeat(25);
        assert_eq!(lines(&format!("{long}\r\nnext\r\n"), 20), [long.as_str(), "next"]);
        // A line exactly as wide as the screen does not wrap until something more is printed.
        assert_eq!(lines(&format!("{}\r\nnext", "y".repeat(20)), 20), ["y".repeat(20), "next".into()]);
    }

    #[test]
    fn scrolled_lines_stay_and_trailing_blank_lines_go() {
        let raw: String = (1..=8).map(|n| format!("line {n}\r\n")).collect();
        let got = lines(&raw, 80);
        assert_eq!(got.len(), 8);
        assert_eq!(got[0], "line 1");
        assert_eq!(got[7], "line 8");
        assert_eq!(lines("a\r\n\r\nb\r\n\r\n\r\n", 80), ["a", "", "b"]);
    }

    #[test]
    fn a_full_screen_program_shows_its_screen_alone() {
        let raw = "before\r\n\x1b[?1049h\x1b[H\x1b[2Jtop - 10:00\r\nTasks: 1\x1b[3;1Hrow three";
        let screen = render(raw, 80, 5);
        assert!(screen.full_screen);
        assert_eq!(screen.lines, ["top - 10:00", "Tasks: 1", "row three"]);
        let back = render(&format!("{raw}\x1b[?1049lafter\r\n"), 80, 5);
        assert!(!back.full_screen);
        assert_eq!(back.lines, ["before", "after"]);
    }

    #[test]
    fn a_line_editor_redraw_after_a_resize_starts_a_line_of_its_own() {
        // bash's own redraw on SIGWINCH, captured from a PTY: the 80-column line replayed at 30 columns, then cleared from two
        // rows up and printed again. Erasing a row from its first column ends its wrap, as in xterm.
        let typed = format!("$ printf '%s\\n' alpha beta \"mark=$PPM_AI_CHAT\" {}", "z".repeat(50));
        let raw = format!("\x1b[?2004h{typed}\r\x1b[K\r\x1b[A\x1b[K\r{typed}\r\n\x1b[?2004l\ralpha\r\n$ ");
        let got = render(&raw, 30, 12).lines;
        assert_eq!(got, [&typed[..typed.len() - 37], &typed, "alpha", "$ "]);
    }

    #[test]
    fn titles_colors_and_queries_print_nothing() {
        assert_eq!(lines("\x1b]0;user@host: ~\x07\x1b[?2004h\x1b[1;32mok\x1b[0m\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\\r\n", 80), ["oklink"]);
    }

    #[test]
    fn printed_spaces_are_kept_and_erased_cells_are_not() {
        assert_eq!(lines("a  \r\n", 80), ["a  "]);
        assert_eq!(lines("abc\x1b[2D\x1b[K\r\n", 80), ["a"]);
        assert_eq!(lines("a\x1b[5Cb\r\n", 80), ["a     b"]);
    }

    /// What a replay holds and did: rows, cells kept, work.
    fn held(raw: &str, cols: usize, rows: usize) -> (usize, usize, u64) {
        let term = replay(raw, cols, rows);
        let b = &term.normal;
        (b.lines.len(), b.lines.iter().map(|r| r.cells.len()).sum(), term.work)
    }

    #[test]
    fn blank_lines_keep_no_cells() {
        // A megabyte of line feeds at the widest screen: the reference's row count, and no cell for any of them.
        let (rows, cells, work) = held(&"\n".repeat(1_000_000), 1000, 500);
        assert_eq!(rows, 500 + SCROLLBACK);
        assert_eq!(cells, 0);
        assert!(work <= WORK_BUDGET, "{work}");
    }

    #[test]
    fn a_full_width_scrollback_is_capped_in_cells() {
        // Every row reaching the last column: a megabyte of `ESC[999G x CR LF`.
        let raw = "\x1b[999Gx\r\n".repeat(110_000);
        let (rows, cells, _) = held(&raw, 1000, 500);
        assert!(cells <= SCROLLBACK_CELLS + 500 * 1000, "{cells}");
        assert!(rows < 2_000, "{rows}");
        let got = render(&format!("{raw}last"), 1000, 500).lines;
        assert_eq!(got.last().unwrap(), "last");
    }

    #[test]
    fn repeated_scrolls_stop_at_the_budget() {
        // 99,999-line scrolls and line inserts, over and over, at the top of the screen and inside a region.
        let storm = "\x1b[99999S\x1b[99999T\x1b[99999L\x1b[99999M\x1b[999Gx".repeat(30_000);
        for region in ["", "\x1b[2;400r\x1b[200;1H"] {
            let started = std::time::Instant::now();
            let raw = format!("{region}{storm}");
            let mut whole = Term::new(1000, 500);
            assert!(!whole.write(&raw), "the storm is over budget");
            assert!(whole.work <= WORK_BUDGET + MAX_SEQUENCE_WORK, "{}", whole.work);
            let term = replay(&raw, 1000, 500);
            assert!(term.work <= WORK_BUDGET + MAX_SEQUENCE_WORK, "{}", term.work);
            let cells: usize = term.normal.lines.iter().map(|r| r.cells.len()).sum();
            assert!(cells <= SCROLLBACK_CELLS + 500 * 1000, "{cells}");
            assert!(started.elapsed() < std::time::Duration::from_secs(30), "{:?}", started.elapsed());
        }
    }

    #[test]
    fn output_after_a_storm_is_read_from_the_tail() {
        let storm = "\x1b[99999S\x1b[99999L".repeat(20_000);
        let after: String = (1..=7000).map(|n| format!("line {n}\r\n")).collect();
        assert!(after.len() > TAIL_BYTES);
        let got = render(&format!("{storm}{after}the end"), 80, 24).lines;
        assert_eq!(got.last().unwrap(), "the end");
        assert_eq!(got[got.len() - 2], "line 7000");
    }

    #[test]
    fn a_long_run_of_combining_marks_is_appended_in_place() {
        // 500,000 marks on one character: linear, not a copy of the whole run per mark.
        let raw = format!("e{}\r\nnext", "\u{301}".repeat(500_000));
        let started = std::time::Instant::now();
        let got = render(&raw, 80, 5).lines;
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(got[0].chars().count(), 500_001);
        assert_eq!(got[1], "next");
        assert_eq!(lines("e\u{301}\u{302}x\r\n", 80), ["e\u{301}\u{302}x"]);
    }

    #[test]
    fn wide_characters_take_two_columns() {
        assert_eq!(lines("日本語日本語日本語日本\r\n", 20), ["日本語日本語日本語日本"]);
        assert_eq!(lines("日本語日本語日本語日本語\r\n", 20), ["日本語日本語日本語日本語"]);
    }
}
