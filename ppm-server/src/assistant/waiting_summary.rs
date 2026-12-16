//! One summary of the exact (expiry-filtered) cards the waiting view lists.
use serde_json::{json, Map, Value};

pub(crate) fn summarize(cards: &[Value]) -> Value {
    let mut projects = std::collections::BTreeMap::<String, (usize, usize, usize)>::new();
    for card in cards {
        // Empty is the unassigned bucket, not a synthetic project name that might collide.
        let project = card["projectName"].as_str().unwrap_or("").to_owned();
        let counts = projects.entry(project).or_default();
        if card["status"] != "open" && card["replyRequests"].as_array().is_some_and(|rs|rs.iter().any(|r|r["state"]!="closed")) { counts.2 += 1; }
        else if super::cards::is_report_kind(card["kind"].as_str().unwrap_or("")) {
            counts.1 += 1;
        } else {
            counts.0 += 1;
        }
    }
    let (mut decisions, mut reports, mut replies) = (0, 0, 0);
    let (mut totals, mut splits) = (Map::new(), Map::new());
    for (project, (d, r, q)) in projects {
        decisions += d;
        reports += r;
        replies += q;
        totals.insert(project.clone(), json!(d + r + q));
        let mut split = json!({"decisions": d, "reports": r});
        if q > 0 { split["replies"] = json!(q); }
        splits.insert(project, split);
    }
    let mut summary = json!({"total": decisions + reports + replies, "decisions": decisions, "reports": reports,
        "byProject": totals, "byProjectSplit": splits});
    if replies > 0 { summary["replies"] = json!(replies); }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_parts_sum_to_totals_including_unassigned() {
        let cards = vec![json!({"projectName":"alpha","kind":"approval"}),
            json!({"projectName":"alpha","kind":"done"}),
            json!({"projectName":"beta","kind":"failed"}),
            json!({"projectName":null,"kind":"budget"})];
        let counts = summarize(&cards);
        for part in ["decisions", "reports"] {
            let sum: u64 = counts["byProjectSplit"].as_object().unwrap().values()
                .map(|v| v[part].as_u64().unwrap()).sum();
            assert_eq!(sum, counts[part].as_u64().unwrap());
        }
        assert_eq!(counts["total"], cards.len());
        assert_eq!(counts["byProject"][""], 1);
    }
}
