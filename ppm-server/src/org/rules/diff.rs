//! The Rules screen compares nonblank lines in order and displays their original spelling.
fn lines(text: &str) -> Vec<(&str, String)> {
    text.lines()
        .filter_map(|line| {
            let key = line
                .replace(['‘', '’'], "'")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            (!key.is_empty()).then_some((line, key))
        })
        .collect()
}

pub(super) fn changes(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let (added, removed, _) = annotated(before, after);
    (added, removed)
}

pub(super) fn annotated(before: &str, after: &str) -> (Vec<String>, Vec<String>, Vec<Option<String>>) {
    let a = lines(before);
    let b = lines(after);
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x.1 == y.1).count();
    let heading = |key: &str| {
        let rest = key.trim_start_matches('#');
        (1..=6).contains(&(key.len()-rest.len())) && rest.starts_with(' ') && rest.len()>1
    };
    let mut under=b[..prefix].iter().rev().find(|(_,key)|heading(key)).map(|(_,key)|key.clone());
    let mut headings=Vec::new();
    let a = &a[prefix..];
    let b = &b[prefix..];
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x.1 == y.1)
        .count();
    let a = &a[..a.len() - suffix];
    let b = &b[..b.len() - suffix];
    let width = b.len() + 1;
    let cells = (a.len() + 1).saturating_mul(width);
    if cells > 2_000_000 {
        return Default::default();
    }
    let mut lengths = vec![0u32; cells];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let k = i * width + j;
            lengths[k] = if a[i].1 == b[j].1 {
                lengths[k + width + 1] + 1
            } else {
                lengths[k + 1].max(lengths[k + width])
            };
        }
    }
    let (mut added, mut removed) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i].1 == b[j].1 {
            if heading(&b[j].1) {under=Some(b[j].1.clone());}
            i += 1;
            j += 1;
        } else if j < b.len()
            && (i == a.len() || lengths[i * width + j + 1] >= lengths[(i + 1) * width + j])
        {
            added.push(b[j].0.to_owned());
            headings.push(under.clone());
            if heading(&b[j].1) {under=Some(b[j].1.clone());}
            j += 1;
        } else {
            removed.push(a[i].0.to_owned());
            i += 1;
        }
    }
    (added, removed, headings)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_in_order_preserving_source_spelling() {
        assert_eq!(
            changes("A\nB\n  don’t edit", "B\nA\n\ndon't   edit"),
            (vec!["B".to_string()], vec!["B".to_string()])
        );
    }
}
