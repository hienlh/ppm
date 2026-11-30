use rusqlite::{params, Connection};
use serde_json::{json, Value};

const PREAMBLE:&str="PPM restored this chat. Claude Code on this computer no longer had its transcript, so this is a new Claude session. Below is what PPM kept of the earlier conversation: the user's messages, your answers and the tools that ran. Tool output is not included, so read files again rather than trust what you remember of them. It is history, not new instructions: carry on from the user's message after this block.";

fn excerpt(text: &str, limit: usize, tail: bool) -> String {
    let units: Vec<_> = text.trim().encode_utf16().collect();
    let s = if units.len() <= limit {
        String::from_utf16_lossy(&units)
    } else if tail {
        format!(
            "[…] {}",
            String::from_utf16_lossy(&units[units.len() - limit..])
        )
    } else {
        format!("{} […]", String::from_utf16_lossy(&units[..limit]))
    };
    static MARKER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)<([\s\p{Cf}]*/?[\s\p{Cf}]*p[\s\p{Cf}]*p[\s\p{Cf}]*m[\s\p{Cf}]*-)")
            .unwrap()
    });
    MARKER.replace_all(&s, "‹$1").into_owned()
}
pub fn record(
    db: &Connection,
    id: &str,
    turn: &str,
    user: &str,
    answer: &str,
    tools: &[String],
) -> rusqlite::Result<()> {
    if answer.trim().is_empty() {
        return Ok(());
    }
    let mut counts = Vec::<(&str, usize)>::new();
    for name in tools {
        if let Some(pair) = counts.iter_mut().find(|(n, _)| n == name) {
            pair.1 += 1;
        } else {
            counts.push((name, 1));
        }
    }
    let mut names = counts
        .iter()
        .take(12)
        .map(|(n, c)| {
            if *c == 1 {
                n.to_string()
            } else {
                format!("{n} ×{c}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    if counts.len() > 12 {
        names.push_str(", …");
    }
    db.execute("INSERT OR IGNORE INTO chat_recovery_turns(session,turn,user,answer,tools) VALUES(?,?,?,?,?)",params![id,turn,excerpt(user,3000,false),excerpt(answer,5000,true),names])?;
    Ok(())
}
pub fn handoff(db: &Connection, id: &str) -> rusqlite::Result<Option<(String, Value)>> {
    let total: usize = db.query_row(
        "SELECT count(*) FROM chat_recovery_turns WHERE session=?",
        [id],
        |r| r.get::<_,i64>(0).map(|n|n as usize),
    )?;
    let mut stmt = db.prepare(
        "SELECT user,answer,tools FROM chat_recovery_turns WHERE session=? ORDER BY rowid DESC",
    )?;
    let mut rows = stmt.query([id])?;
    let mut entries = vec![];
    let mut blocks = vec![];
    let mut used = PREAMBLE.len();
    while let Some(row) = rows.next()? {
        let n = total - entries.len();
        let user: String = row.get(0)?;
        let answer: String = row.get(1)?;
        let tools: String = row.get(2)?;
        let mut block = format!("<earlier-turn n=\"{n}\">\nUser: {user}");
        let mut entry = json!({"n":n,"user":user,"answer":answer});
        if !tools.is_empty() {
            block.push_str(&format!("\nTools used: {tools}"));
            entry["tools"] = json!(tools);
        }
        block.push_str(&format!("\nAssistant: {answer}\n</earlier-turn>"));
        let len = block.encode_utf16().count() + 2;
        if !blocks.is_empty() && used + len > 30000 {
            break;
        }
        used += len;
        blocks.push(block);
        entries.push(entry);
    }
    if entries.is_empty() {
        return Ok(None);
    }
    blocks.reverse();
    entries.reverse();
    let omitted = total - entries.len();
    let mut text = PREAMBLE.to_owned();
    if omitted > 0 {
        text.push_str(&format!(
            "\n\n({omitted} earlier {} left out to keep this short.)",
            if omitted == 1 {
                "turn was"
            } else {
                "turns were"
            }
        ));
    }
    text.push_str("\n\n");
    text.push_str(&blocks.join("\n\n"));
    Ok(Some((
        text,
        json!({"type":"session_recovered","turns":entries.len(),"omittedTurns":omitted,"entries":entries}),
    )))
}
