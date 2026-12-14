//! One summary of the exact (expiry-filtered) cards the waiting view lists.
use serde_json::{json, Map, Value};

pub(crate) fn summarize(cards: &[Value]) -> Value {
    let mut projects = std::collections::BTreeMap::<String, (usize, usize)>::new();
    for card in cards {
        // Empty is the unassigned bucket, not a synthetic project name that might collide.
        let project = card["projectName"].as_str().unwrap_or("").to_owned();
        let counts = projects.entry(project).or_default();
        if super::cards::is_report_kind(card["kind"].as_str().unwrap_or("")) {
            counts.1 += 1;
        } else {
            counts.0 += 1;
        }
    }
    let (mut decisions, mut reports) = (0, 0);
    let (mut totals, mut splits) = (Map::new(), Map::new());
    for (project, (d, r)) in projects {
        decisions += d;
        reports += r;
        totals.insert(project.clone(), json!(d + r));
        splits.insert(project, json!({"decisions": d, "reports": r}));
    }
    json!({"total": decisions + reports, "decisions": decisions, "reports": reports,
        "byProject": totals, "byProjectSplit": splits})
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
