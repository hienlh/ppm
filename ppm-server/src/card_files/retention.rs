//! What leaves `<home>/card-files/` and in which order.
//!
//! A file goes when its age passes the retention days, or when the folder passes its size limit. Under the size limit the
//! order is: a copy of bytes another file still keeps (same sha256), then the files of cards that are no longer open
//! (answered, withdrawn, or gone), then the oldest of the rest. A file a card that is still open shows is only dropped
//! past a hard ceiling (one and a half times the days or the size), so an open card does not lose its attachment to a
//! limit it is still within reach of. A file younger than an hour is never touched: its card may not be filed yet.
use super::valid_id;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

/// A copy staged less than this long ago is left alone: the card that names it is written a moment later.
const GRACE_MS: i64 = 60 * 60_000;
/// The hard ceiling for files an open card shows, as a ratio (3/2) of the limit.
const HARD_NUM: u64 = 3;
const HARD_DEN: u64 = 2;
/// Suffixes of the copies made from `<id>.bin` that go with it and count toward its size.
const DERIVED: [&str; 2] = ["telegram.mp4", "smooth.mp4"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub id: String,
    /// When the copy was made (the `.bin`'s modified time), in milliseconds.
    pub at_ms: i64,
    /// The `.bin` and its derived copies.
    pub bytes: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub ttl_ms: i64,
    pub max_bytes: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub removed: usize,
    pub freed: u64,
}

fn hard_bytes(max: u64) -> u64 {
    max.saturating_mul(HARD_NUM) / HARD_DEN
}

/// The ids to remove, oldest and least needed first. Pure: `open` is the ids the open cards show.
pub(crate) fn plan(entries: &[Entry], open: &HashSet<String>, now_ms: i64, limits: &Limits) -> Vec<String> {
    let hard_ttl = limits.ttl_ms.saturating_mul(HARD_NUM as i64) / HARD_DEN as i64;
    let young = |e: &Entry| now_ms.saturating_sub(e.at_ms) < GRACE_MS;
    let mut gone: HashSet<usize> = HashSet::new();

    // Past the days.
    for (i, e) in entries.iter().enumerate() {
        if young(e) {
            continue;
        }
        let age = now_ms.saturating_sub(e.at_ms);
        let ceiling = if open.contains(&e.id) { hard_ttl } else { limits.ttl_ms };
        if age > ceiling {
            gone.insert(i);
        }
    }
    let mut total: u64 = entries.iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|(_, e)| e.bytes).sum();

    // Past the size: duplicates, then closed cards' files, each oldest first.
    if total > limits.max_bytes {
        let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, e) in entries.iter().enumerate().filter(|(i, _)| !gone.contains(i)) {
            if let Some(sha) = e.sha256.as_deref().filter(|s| !s.is_empty()) {
                groups.entry(sha).or_default().push(i);
            }
        }
        // Each group keeps one copy: one an open card shows, else the newest.
        let mut spare: HashSet<usize> = HashSet::new();
        for members in groups.values().filter(|m| m.len() > 1) {
            let keeper = members
                .iter()
                .copied()
                .find(|i| open.contains(&entries[*i].id))
                .unwrap_or_else(|| members.iter().copied().max_by_key(|i| (entries[*i].at_ms, entries[*i].id.clone())).unwrap_or(members[0]));
            spare.extend(members.iter().copied().filter(|i| *i != keeper));
        }
        let oldest_first = |a: &usize, b: &usize| (entries[*a].at_ms, &entries[*a].id).cmp(&(entries[*b].at_ms, &entries[*b].id));
        let closed = |i: &usize| !gone.contains(i) && !young(&entries[*i]) && !open.contains(&entries[*i].id);
        let mut duplicates: Vec<usize> = spare.iter().copied().filter(|i| closed(i)).collect();
        duplicates.sort_by(oldest_first);
        let mut others: Vec<usize> = (0..entries.len()).filter(|i| closed(i) && !spare.contains(i)).collect();
        others.sort_by(oldest_first);
        for i in duplicates.into_iter().chain(others) {
            if total <= limits.max_bytes {
                break;
            }
            total = total.saturating_sub(entries[i].bytes);
            gone.insert(i);
        }
    }

    // Past the hard ceiling: files open cards show, oldest first.
    let ceiling = hard_bytes(limits.max_bytes);
    if total > ceiling {
        let mut shown: Vec<usize> = (0..entries.len()).filter(|i| !gone.contains(i) && !young(&entries[*i]) && open.contains(&entries[*i].id)).collect();
        shown.sort_by(|a, b| (entries[*a].at_ms, &entries[*a].id).cmp(&(entries[*b].at_ms, &entries[*b].id)));
        for i in shown {
            if total <= ceiling {
                break;
            }
            total = total.saturating_sub(entries[i].bytes);
            gone.insert(i);
        }
    }

    let mut out: Vec<usize> = gone.into_iter().collect();
    out.sort_by(|a, b| (entries[*a].at_ms, &entries[*a].id).cmp(&(entries[*b].at_ms, &entries[*b].id)));
    out.into_iter().map(|i| entries[i].id.clone()).collect()
}

fn ms_of(t: std::time::SystemTime) -> Option<i64> {
    t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as i64)
}

/// The sha256 a copy's sidecar names; `None` for a missing or unreadable one.
fn sha_of(dir: &Path, id: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Sidecar {
        sha256: Option<String>,
    }
    let text = fs::read(dir.join(format!("{id}.json"))).ok().filter(|b| b.len() <= 1024 * 1024)?;
    serde_json::from_slice::<Sidecar>(&text).ok()?.sha256
}

/// Half-written copies (`*.part`) older than an hour go; nothing else here is decided by age alone.
pub(crate) fn remove_stale_parts(home: &Path, now_ms: i64) {
    let Ok(entries) = fs::read_dir(home.join("card-files")) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().ends_with(".part") {
            continue;
        }
        let at = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(ms_of).unwrap_or(now_ms);
        if now_ms - at > GRACE_MS {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Every copy in the folder: id, age, bytes with its derived copies, and the sha256 its sidecar names.
pub(crate) fn scan(home: &Path, now_ms: i64) -> Vec<Entry> {
    let dir = home.join("card-files");
    let Ok(entries) = fs::read_dir(&dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".bin").filter(|id| valid_id(id)) else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        let mut bytes = meta.len();
        for suffix in DERIVED {
            bytes = bytes.saturating_add(fs::metadata(dir.join(format!("{id}.{suffix}"))).map(|m| m.len()).unwrap_or(0));
        }
        out.push(Entry {
            id: id.to_owned(),
            at_ms: meta.modified().ok().and_then(ms_of).unwrap_or(now_ms),
            bytes,
            sha256: sha_of(&dir, id),
        });
    }
    out
}

/// Applies the limits to the folder. `open` is the ids the open cards show.
pub(crate) fn prune(home: &Path, open: &HashSet<String>, now_ms: i64, limits: &Limits) -> Report {
    remove_stale_parts(home, now_ms);
    let entries = scan(home, now_ms);
    let sizes: HashMap<&str, u64> = entries.iter().map(|e| (e.id.as_str(), e.bytes)).collect();
    let mut report = Report::default();
    for id in plan(&entries, open, now_ms, limits) {
        super::stage::remove_card_file(home, &id);
        report.removed += 1;
        report.freed = report.freed.saturating_add(sizes.get(id.as_str()).copied().unwrap_or(0));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400_000;
    const NOW: i64 = 100 * DAY;
    const MB: u64 = 1024 * 1024;

    fn id(n: u8) -> String {
        format!("{n:02x}").repeat(16)
    }
    fn entry(n: u8, age_days: i64, mb: u64, sha: Option<&str>) -> Entry {
        Entry { id: id(n), at_ms: NOW - age_days * DAY, bytes: mb * MB, sha256: sha.map(str::to_owned) }
    }
    fn limits(days: i64, mb: u64) -> Limits {
        Limits { ttl_ms: days * DAY, max_bytes: mb * MB }
    }
    fn open_of(ids: &[u8]) -> HashSet<String> {
        ids.iter().map(|n| id(*n)).collect()
    }

    #[test]
    fn nothing_goes_while_within_days_and_size() {
        let entries = vec![entry(1, 5, 100, None), entry(2, 29, 100, None)];
        assert!(plan(&entries, &open_of(&[]), NOW, &limits(30, 1000)).is_empty());
    }

    #[test]
    fn a_closed_cards_file_goes_past_the_days_and_an_open_one_stays_until_one_and_a_half_times_the_days() {
        let entries = vec![entry(1, 31, 10, None), entry(2, 31, 10, None), entry(3, 46, 10, None)];
        let gone = plan(&entries, &open_of(&[2, 3]), NOW, &limits(30, 1000));
        assert_eq!(gone, vec![id(3), id(1)], "closed 31d and open 46d (> 45d) go, open 31d stays");
    }

    #[test]
    fn a_file_staged_within_the_hour_is_never_touched() {
        let mut young = entry(1, 0, 900, None);
        young.at_ms = NOW - 10 * 60_000;
        let mut old = entry(2, 60, 900, None);
        old.at_ms = NOW - 60 * DAY;
        assert_eq!(plan(&[young, old], &open_of(&[]), NOW, &limits(30, 100)), vec![id(2)]);
    }

    #[test]
    fn under_the_size_limit_duplicates_go_before_other_closed_files_then_the_oldest() {
        // 4 x 100 MB against a 250 MB limit: two have to go, the duplicate first and then the oldest of the rest.
        let entries = vec![
            entry(1, 10, 100, Some("aa")), // oldest closed, unique
            entry(2, 5, 100, Some("bb")),  // closed duplicate of 3 (older of the pair)
            entry(3, 2, 100, Some("bb")),  // newest of the pair: kept
            entry(4, 1, 100, Some("cc")),
        ];
        // The plan lists what goes oldest first, which is not the order it was chosen in.
        assert_eq!(plan(&entries, &open_of(&[]), NOW, &limits(30, 250)), vec![id(1), id(2)]);
    }

    #[test]
    fn the_duplicate_is_taken_first_even_when_an_older_unique_file_exists() {
        let entries = vec![entry(1, 10, 100, Some("aa")), entry(2, 5, 100, Some("bb")), entry(3, 2, 100, Some("bb"))];
        // 300 MB against 250: one file must go, and it is the older of the two identical ones, not the oldest file.
        assert_eq!(plan(&entries, &open_of(&[]), NOW, &limits(30, 250)), vec![id(2)]);
    }

    #[test]
    fn an_open_card_keeps_its_copy_and_the_closed_duplicate_is_dropped() {
        let entries = vec![entry(1, 10, 100, Some("bb")), entry(2, 2, 100, Some("bb"))];
        // 1 is older but open: it is the group's keeper, so the closed newer copy is the spare.
        assert_eq!(plan(&entries, &open_of(&[1]), NOW, &limits(30, 150)), vec![id(2)]);
    }

    #[test]
    fn open_cards_files_are_kept_over_the_limit_but_not_over_the_hard_ceiling() {
        let entries = vec![entry(1, 9, 100, None), entry(2, 8, 100, None), entry(3, 7, 100, None)];
        let open = open_of(&[1, 2, 3]);
        // 300 MB against a 250 MB limit, all open: ceiling is 375 MB, nothing goes.
        assert!(plan(&entries, &open, NOW, &limits(30, 250)).is_empty());
        // Against 150 MB the ceiling is 225 MB: the oldest open file goes, which is enough.
        assert_eq!(plan(&entries, &open, NOW, &limits(30, 150)), vec![id(1)]);
    }

    #[test]
    fn closed_files_are_dropped_before_any_open_one_is_touched() {
        let entries = vec![entry(1, 9, 100, None), entry(2, 8, 100, None), entry(3, 7, 100, None)];
        // 1 is open and oldest; 2 and 3 closed. Against 100 MB the two closed go first and that is enough.
        assert_eq!(plan(&entries, &open_of(&[1]), NOW, &limits(30, 100)), vec![id(2), id(3)]);
    }

    #[test]
    fn prune_removes_the_files_and_reports_the_bytes_with_derived_copies() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("card-files");
        fs::create_dir_all(&dir).unwrap();
        let old = id(1);
        let new = id(2);
        for (name, len) in [(format!("{old}.bin"), 10usize), (format!("{old}.json"), 2), (format!("{old}.smooth.mp4"), 5), (format!("{new}.bin"), 10), (format!("{new}.json"), 2)] {
            fs::write(dir.join(name), vec![b'x'; len]).unwrap();
        }
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86_400);
        fs::File::options().write(true).open(dir.join(format!("{old}.bin"))).unwrap().set_modified(long_ago).unwrap();
        let now = ms_of(std::time::SystemTime::now()).unwrap();
        let report = prune(home.path(), &HashSet::new(), now, &limits(30, 1000));
        assert_eq!(report, Report { removed: 1, freed: 15 });
        assert!(!dir.join(format!("{old}.bin")).exists() && !dir.join(format!("{old}.json")).exists() && !dir.join(format!("{old}.smooth.mp4")).exists());
        assert!(dir.join(format!("{new}.bin")).exists() && dir.join(format!("{new}.json")).exists());
    }

    #[test]
    fn an_old_part_file_goes_and_a_fresh_one_stays() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("card-files");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.part"), b"x").unwrap();
        fs::write(dir.join("b.part"), b"x").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 3600);
        fs::File::options().write(true).open(dir.join("a.part")).unwrap().set_modified(old).unwrap();
        remove_stale_parts(home.path(), ms_of(std::time::SystemTime::now()).unwrap());
        assert!(!dir.join("a.part").exists() && dir.join("b.part").exists());
    }
}
