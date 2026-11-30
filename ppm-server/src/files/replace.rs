use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Edit {
    line: usize,
    column: usize,
    text: String,
    replacement: String,
}

fn apply(text: &str, matches: &[Edit]) -> Option<String> {
    let mut starts = vec![if text.starts_with('\u{feff}') { 3 } else { 0 }];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let mut edits = Vec::new();
    for edit in matches {
        let start = *starts.get(edit.line.checked_sub(1)?)?;
        let end = starts.get(edit.line).map(|i| i - 1).unwrap_or(text.len());
        let line = &text[start..end];
        let mut column = 0;
        let mut byte = 0;
        for ch in line.chars() {
            if column >= edit.column {
                break;
            }
            column += ch.len_utf16();
            byte += ch.len_utf8();
        }
        if column != edit.column || !line[byte..].starts_with(&edit.text) {
            return None;
        }
        edits.push((
            start + byte,
            start + byte + edit.text.len(),
            &edit.replacement,
        ));
    }
    edits.sort_by_key(|edit| edit.0);
    let mut output = String::new();
    let mut cursor = 0;
    for (start, end, replacement) in edits {
        output.push_str(text.get(cursor..start)?);
        output.push_str(replacement);
        cursor = end;
    }
    output.push_str(&text[cursor..]);
    Some(output)
}

fn edit_file(root: &Project, file: &str, edits: &[Edit]) -> Result<bool, String> {
    let path = std::path::Path::new(file);
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
        || path.is_absolute() && !path.starts_with(&root.path)
    {
        return Err("outside the project".into());
    }
    if file
        .split(['/', '\\'])
        .any(|s| matches!(s, ".git" | "node_modules"))
    {
        return Err("inside .git or node_modules".into());
    }
    let bytes = root.bytes(file).map_err(|e| match e.0 {
        StatusCode::NOT_FOUND => "file not found".into(),
        StatusCode::FORBIDDEN if e.1 == "outside the project" => e.1,
        StatusCode::FORBIDDEN => "access denied".into(),
        _ => e.1,
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "not UTF-8 text")?;
    let Some(updated) = apply(text, edits) else {
        return Ok(false);
    };
    root.write(file, updated.as_bytes()).map_err(|e| e.1)?;
    Ok(true)
}

pub(super) async fn run(
    State(s): State<Server>,
    Path(project): Path<String>,
    Json(body): Json<Value>,
) -> Reply {
    let files = body["files"]
        .as_array()
        .ok_or_else(|| bad("Replace request has no files"))?;
    if files.len() > 20_000 {
        return Err(Failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Replace request names more than 20000 files".into(),
        ));
    }
    let total: usize = files
        .iter()
        .filter_map(|f| f["matches"].as_array())
        .map(Vec::len)
        .sum();
    if total > 20_000 {
        return Err(Failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Replace request carries more than 20000 matches".into(),
        ));
    }
    let input = files
        .iter()
        .map(|f| {
            let file = f["file"]
                .as_str()
                .ok_or_else(|| bad("Missing file"))?
                .to_owned();
            let edits: Vec<Edit> =
                serde_json::from_value(f["matches"].clone()).map_err(|_| bad("Invalid matches"))?;
            Ok((file, edits))
        })
        .collect::<Result<Vec<_>, Failure>>()?;
    in_project(s, project, String::new(), move |root, _| {
        let root = root.confined();
        let mut replaced = 0;
        let mut files = 0;
        let mut skipped = Vec::new();
        let mut failed = Vec::new();
        for (file, edits) in input {
            if edits.is_empty() {
                continue;
            }
            match edit_file(&root, &file, &edits) {
                Ok(true) => {
                    replaced += edits.len();
                    files += 1;
                }
                Ok(false) => skipped.push(json!({"file":file,"reason":"changed"})),
                Err(reason) => failed.push(json!({"file":file,"reason":reason})),
            }
        }
        Ok(Json(
            json!({"replaced":replaced,"files":files,"skipped":skipped,"failed":failed}),
        ))
    })
    .await
}
