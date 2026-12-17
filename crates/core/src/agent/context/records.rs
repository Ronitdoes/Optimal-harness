use super::*;

pub(crate) const READ: &str = "read_compacted_record";
pub(crate) const SEARCH: &str = "search_compacted_history";

pub(crate) fn reserved(name: &str) -> bool {
    matches!(name, READ | SEARCH)
}

pub(crate) fn definitions() -> [ToolDefinition; 2] {
    let string = || Field {
        kind: FieldType::String,
        required: true,
    };
    [
        ToolDefinition {
            name: READ.into(),
            description: "Read archived M/T/L record by id. Continue at next_offset (UTF-8 bytes)."
                .into(),
            fields: [
                ("id".into(), string()),
                (
                    "offset".into(),
                    Field {
                        kind: FieldType::Integer,
                        required: false,
                    },
                ),
            ]
            .into(),
        },
        ToolDefinition {
            name: SEARCH.into(),
            description: "Find archived turns, calls and ledgers by keywords.".into(),
            fields: [("query".into(), string())].into(),
        },
    ]
}

// Addresses depend only on the visible prefix. A partial turn grows under the same ID.
pub(super) fn starts(history: &[Message]) -> impl DoubleEndedIterator<Item = usize> + '_ {
    history
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (i == 0 || m.role == Role::User).then_some(i))
}

pub(super) fn visit(
    history: &[Message],
    mut emit: impl FnMut(String, usize, usize, &[Message], Option<&crate::model::ToolCall>),
) {
    let mut starts = starts(history).chain([history.len()]).peekable();
    let mut t = 0;
    let mut m = 0;
    while let Some(start) = starts.next() {
        let Some(&end) = starts.peek() else { break };
        m += 1;
        emit(format!("M{m}"), start, end, &history[start..end], None);
        for i in start..end {
            for part in &history[i].content {
                if let Content::ToolCall(call) = part {
                    t += 1;
                    let results = &history[i + 1..end];
                    let n = results.iter().take_while(|m| m.role == Role::Tool).count();
                    emit(format!("T{t}"), i, i + 1 + n, &results[..n], Some(call));
                }
            }
        }
    }
}

pub(super) fn result<'a>(messages: &'a [Message], id: &str) -> Option<&'a Value> {
    messages
        .iter()
        .flat_map(|m| &m.content)
        .find_map(|c| match c {
            Content::ToolResult { call_id, result } if call_id == id => Some(result),
            _ => None,
        })
}

fn page(id: &str, text: &str, offset: usize) -> Option<Value> {
    if !text.is_char_boundary(offset) {
        return None;
    }
    let end =
        text.floor_char_boundary((offset.saturating_add(ARTIFACT_PAGE_BYTES)).min(text.len()));
    Some(json!({"id":id,"text":&text[offset..end],"next_offset":(end<text.len()).then_some(end)}))
}

pub(super) fn lookup(
    history: &[Message],
    checkpoints: &[Checkpoint],
    id: Option<&str>,
    query: &str,
    offset: usize,
) -> Option<Value> {
    let through = checkpoints.last()?.through;
    let history = history.get(..through)?;
    let query = query.trim().to_lowercase();
    let terms: std::collections::BTreeSet<_> = query.split_whitespace().take(16).collect();
    if id.is_none() && (terms.is_empty() || query.len() > 512) {
        return None;
    }
    let mut hits = Vec::new();
    let mut found = None;
    let mut consider = |key: String, text: String| {
        if id.is_some() {
            found = page(&key, &text, offset);
            return;
        }
        let lower = text.to_lowercase();
        let mut score = 0;
        let mut first = usize::MAX;
        for term in &terms {
            if let Some(i) = lower.find(term) {
                first = first.min(i);
                score += 10 + lower.matches(term).take(5).count();
            }
        }
        if score == 0 {
            return;
        }
        if lower.contains(&query) {
            score += 20
        }
        let start = text.floor_char_boundary(first.saturating_sub(80).min(text.len()));
        let end = text.floor_char_boundary((start + 350).min(text.len()));
        hits.push((score, key, start, text[start..end].to_owned()));
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
        hits.truncate(5);
    };
    visit(history, |key, _, _, messages, call| {
        if id.is_some_and(|v| v != key) {
            return;
        }
        let text = if let Some(call) = call {
            json!({"call":call,"result":result(messages,&call.id)}).to_string()
        } else {
            // Never surface provider reasoning or replay metadata in a tool result.
            let parts: Vec<_> = messages
                .iter()
                .filter(|m| !m.metadata.hidden)
                .map(|m| {
                    let blocks: Vec<_> = m
                        .content
                        .iter()
                        .filter(|p| !matches!(p, Content::Reasoning { .. }))
                        .collect();
                    json!({"role":m.role,"content":blocks})
                })
                .collect();
            serde_json::to_string(&parts).unwrap_or_default()
        };
        consider(key, text)
    });
    for (i, saved) in checkpoints[..checkpoints.len() - 1].iter().enumerate() {
        let key = format!("L{}", i + 1);
        if id.is_none_or(|v| v == key) {
            consider(key, saved.summary.clone())
        }
    }
    if id.is_some() {
        return found;
    }
    Some(
        json!({"matches":hits.into_iter().map(|(_,id,offset,text)|json!({"id":id,"offset":offset,"excerpt":text})).collect::<Vec<_>>() }),
    )
}

pub(crate) fn retrieve(
    history: &[Message],
    checkpoints: &[Checkpoint],
    call: &ValidatedCall,
) -> ToolOutcome {
    let args = call.arguments();
    let id = (call.name() == READ).then(|| args["id"].as_str().unwrap_or_default());
    let offset = args
        .get("offset")
        .map_or(0, |v| v.as_u64().unwrap_or(u64::MAX)) as usize;
    match lookup(
        history,
        checkpoints,
        id,
        args["query"].as_str().unwrap_or_default(),
        offset,
    ) {
        Some(result) => ToolOutcome::Success { result },
        None => ToolOutcome::Failed {
            message: "Invalid archive ID, query or UTF-8 offset.".into(),
            code: Some(crate::tools::ToolFailureCode::InvalidArgument),
        },
    }
}
