use super::*;
use crate::protocol::desktop::{
    ContextCategoryBreakdown, ContextContributor, ContextSetupRow, ContextSnapshot,
    ContextTurnPoint,
};
use optimal_core::agent::{
    ContextCategory, ContextSetupSnapshot, compaction_threshold_tokens, estimate_message_parts,
};
use optimal_core::model::Content;
use std::collections::HashMap;

const TOP_ITEMS_LIMIT: usize = 8;

fn category_index(category: ContextCategory) -> usize {
    match category {
        ContextCategory::Shell => 0,
        ContextCategory::Files => 1,
        ContextCategory::Thinking => 2,
        ContextCategory::HttpMedia => 3,
        ContextCategory::Planning => 4,
        ContextCategory::Messages => 5,
        ContextCategory::Notices => 6,
    }
}

type BranchRow = (i64, i64, i64, i64, Option<i64>);

fn find_branch(db: &Connection, key: &SessionKey) -> Result<Option<BranchRow>> {
    Ok(db
        .prepare_cached(
            "SELECT b.id, b.session_id,
                    (SELECT COUNT(*) FROM branches b2 WHERE b2.session_id = b.session_id),
                    b.rewound,
                    b.head
             FROM branches b JOIN sessions s ON s.id = b.session_id
             WHERE s.name = ?1 AND b.name = ?2",
        )?
        .query_row(params![key.session, key.branch], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .optional()?)
}

fn share_pct(tokens: u64, denom: u64) -> f64 {
    if denom == 0 || tokens == 0 {
        return 0.0;
    }
    (tokens as f64 / denom as f64) * 100.0
}

fn allocate_proportional(weights: &[u64], target: u64) -> Vec<u64> {
    let total_weight: u128 = weights.iter().map(|&w| w as u128).sum();
    if total_weight == 0 || target == 0 {
        return vec![0; weights.len()];
    }
    let target_u128 = target as u128;
    let mut allocated = Vec::with_capacity(weights.len());
    let mut remainders = Vec::with_capacity(weights.len());
    let mut assigned: u128 = 0;

    for (idx, &w) in weights.iter().enumerate() {
        let exact = (w as u128) * target_u128;
        let floor = exact / total_weight;
        let rem = exact % total_weight;
        allocated.push(floor as u64);
        remainders.push((rem, w, idx));
        assigned += floor;
    }

    let mut leftover = target_u128.saturating_sub(assigned) as usize;
    remainders.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    for &(_, _, idx) in remainders.iter() {
        if leftover == 0 {
            break;
        }
        allocated[idx] = allocated[idx].saturating_add(1);
        leftover -= 1;
    }
    allocated
}

type ContributorSource = Option<(usize, Option<usize>)>;

#[derive(Default)]
struct CategoryAccum {
    tokens: u64,
    input_tokens: u64,
    output_tokens: u64,
    count: usize,
    items: Vec<(ContextContributor, ContributorSource)>,
}

impl CategoryAccum {
    fn record(
        &mut self,
        tokens: u64,
        is_input: bool,
        bump_count: bool,
        label: Option<String>,
        source: ContributorSource,
    ) {
        self.tokens = self.tokens.saturating_add(tokens);
        if is_input {
            self.input_tokens = self.input_tokens.saturating_add(tokens);
        } else {
            self.output_tokens = self.output_tokens.saturating_add(tokens);
        }
        if bump_count {
            self.count += 1;
        }
        if let Some(label) = label
            && tokens > 0
        {
            self.items.push((
                ContextContributor {
                    detail: None,
                    label,
                    tokens,
                    is_input,
                },
                source,
            ));
        }
    }
}

fn contributor_detail(
    source: ContributorSource,
    messages: &[Message],
    summary: &str,
    label: &str,
) -> String {
    use optimal_core::agent::context_preview;
    match source {
        None => context_preview(summary),
        Some((idx, None)) => messages[idx]
            .content
            .iter()
            .find_map(|c| match c {
                Content::Reasoning { text } => Some(context_preview(text)),
                _ => None,
            })
            .unwrap_or_else(|| {
                "The provider supplied opaque continuation data without readable reasoning.".into()
            }),
        Some((idx, Some(part))) => match &messages[idx].content[part] {
            Content::Text { text } | Content::Reasoning { text } => context_preview(text),
            Content::Image { .. } => {
                format!("{}\nImage content is excluded from text previews.", label)
            }
            Content::ToolCall(call) => context_preview(&call.arguments),
            Content::ToolResult { result, .. } => {
                context_preview(&serde_json::to_string_pretty(result).unwrap_or_default())
            }
        },
    }
}

struct AttemptRecord {
    run_id: Option<i64>,
    sequence: i64,
    model: Option<String>,
    provider: Option<String>,
    attempt: ModelAttempt,
    message_cursor: usize,
    compaction_count: usize,
    checkpoint_through: usize,
}

impl Database {
    pub(crate) async fn context_snapshot(
        &self,
        key: SessionKey,
    ) -> Result<Option<ContextSnapshot>> {
        self.read_work(move |db| compute_snapshot(db, &key)).await
    }
}

fn compute_snapshot(db: &Connection, key: &SessionKey) -> Result<Option<ContextSnapshot>> {
    let Some((branch_id, session_id, branch_count, rewound, head_opt)) = find_branch(db, key)?
    else {
        return Ok(None);
    };
    let Some(head_id) = head_opt else {
        return Ok(Some(ContextSnapshot::default()));
    };

    let mut messages: Vec<Message> = Vec::new();
    let mut checkpoints: Vec<Checkpoint> = Vec::new();
    let mut attempts: Vec<AttemptRecord> = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut current_provider: Option<String> = None;
    let mut current_model: Option<String> = None;
    let mut last_setup: Option<ContextSetupSnapshot> = None;

    let mut consume =
        |sequence: i64, run_id: Option<i64>, kind: &str, payload: &str| -> Result<()> {
            match kind {
                "run_started" => {
                    let value: Value = serde_json::from_str(payload)?;
                    if let Some(p) = value["provider"].as_str() {
                        current_provider = Some(p.to_owned());
                    }
                    if let Some(m) = value["model"].as_str() {
                        current_model = Some(m.to_owned());
                    }
                }
                "message" => {
                    let message: Message = serde_json::from_str(payload)?;
                    for part in &message.content {
                        if let Content::ToolCall(call) = part {
                            tool_names.insert(call.id.clone(), call.name.clone());
                        }
                    }
                    messages.push(message);
                }
                "compaction" => {
                    let checkpoint: Checkpoint = serde_json::from_str(payload)?;
                    if checkpoint.through <= messages.len() {
                        checkpoints.push(checkpoint);
                    }
                }
                "model_attempt" => {
                    let attempt: ModelAttempt = serde_json::from_str(payload)?;
                    if attempt.setup_breakdown.is_some() {
                        last_setup = attempt.setup_breakdown.clone();
                    }
                    let checkpoint_through = checkpoints.last().map_or(0, |c| c.through);
                    attempts.push(AttemptRecord {
                        run_id,
                        sequence,
                        model: current_model.clone(),
                        provider: current_provider.clone(),
                        attempt,
                        message_cursor: messages.len(),
                        compaction_count: checkpoints.len(),
                        checkpoint_through,
                    });
                }
                _ => {}
            }
            Ok(())
        };

    if branch_count == 1 && rewound == 0 {
        let mut stmt = db.prepare_cached(
            "SELECT sequence, run_id, kind, payload FROM events
             WHERE session_id = ?1
               AND sequence <= (SELECT sequence FROM events WHERE id = ?2)
               AND kind IN ('message', 'compaction', 'run_started', 'model_attempt')
             ORDER BY sequence ASC",
        )?;
        let mut rows = stmt.query(params![session_id, head_id])?;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let run_id: Option<i64> = row.get(1)?;
            let kind = row
                .get_ref(2)?
                .as_str()
                .map_err(|_| error("invalid event kind"))?;
            let payload = row
                .get_ref(3)?
                .as_str()
                .map_err(|_| error("invalid event payload"))?;
            consume(seq, run_id, kind, payload)?;
        }
    } else {
        let mut stmt = db.prepare_cached(&format!(
            "{} SELECT e.sequence, e.run_id, e.kind, e.payload
               FROM trail t JOIN events e ON e.id = t.id
               WHERE e.kind IN ('message', 'compaction', 'run_started', 'model_attempt')
               ORDER BY e.id ASC",
            journal::BRANCH_TRAIL
        ))?;
        let mut rows = stmt.query([branch_id])?;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let run_id: Option<i64> = row.get(1)?;
            let kind = row
                .get_ref(2)?
                .as_str()
                .map_err(|_| error("invalid event kind"))?;
            let payload = row
                .get_ref(3)?
                .as_str()
                .map_err(|_| error("invalid event payload"))?;
            consume(seq, run_id, kind, payload)?;
        }
    }

    let active_checkpoint = checkpoints.last();
    let active_from = active_checkpoint.map_or(0, |c| c.through);
    let active_provider = attempts
        .last()
        .and_then(|a| a.provider.as_deref())
        .or(current_provider.as_deref());
    let active_model = attempts
        .last()
        .and_then(|a| a.model.as_deref())
        .or(current_model.as_deref());

    let mut accums: [CategoryAccum; 7] = Default::default();
    let mut message_framing_tokens: u64 = 0;
    let mut excluded_reasoning_tokens: u64 = 0;

    if let Some(cp) = active_checkpoint
        && !cp.summary.is_empty()
    {
        let summary_tokens = (cp.summary.len() as u64).div_ceil(4);
        accums[category_index(ContextCategory::Notices)].record(
            summary_tokens,
            true,
            true,
            Some("Compaction summary".into()),
            None,
        );
        message_framing_tokens = message_framing_tokens.saturating_add(16);
    }

    for (index, message) in messages.iter().enumerate().skip(active_from) {
        let parsed = estimate_message_parts(message, active_provider, active_model, &tool_names);
        message_framing_tokens = message_framing_tokens.saturating_add(parsed.framing_tokens);
        excluded_reasoning_tokens =
            excluded_reasoning_tokens.saturating_add(parsed.excluded_reasoning_tokens);
        for part in parsed.parts {
            let bump = part.is_tool_call || (!part.is_tool_result && part.tokens > 0);
            accums[category_index(part.category)].record(
                part.tokens,
                part.is_input,
                bump,
                part.detail_label,
                Some((index, part.content_index)),
            );
        }
    }

    let mut timeline: Vec<ContextTurnPoint> = Vec::with_capacity(attempts.len());
    let mut prev_total: u64 = 0;
    let mut prev_cats = [0u64; 7];
    let mut prev_compactions = 0usize;
    let mut peak_added_tokens = 0u64;
    let mut peak_added_index: Option<usize> = None;

    let mut total_cached = 0u64;
    let mut total_uncached = 0u64;
    let mut total_cache_creation = 0u64;
    let mut cache_prompt_denom = 0u64;
    let mut cache_reported = false;
    let mut latest_cache_hit_ratio: Option<f64> = None;

    for (idx, record) in attempts.iter().enumerate() {
        let compaction_before = record.compaction_count > prev_compactions;
        let from = record.checkpoint_through.min(record.message_cursor);
        let mut cat_totals = [0u64; 7];
        if record.checkpoint_through > 0
            && let Some(cp) = checkpoints.get(record.compaction_count.saturating_sub(1))
            && !cp.summary.is_empty()
        {
            cat_totals[category_index(ContextCategory::Notices)] =
                (cp.summary.len() as u64).div_ceil(4);
        }
        let mut local_msg_tokens = 0u64;
        for message in &messages[from..record.message_cursor] {
            let parsed = estimate_message_parts(
                message,
                record.provider.as_deref(),
                record.model.as_deref(),
                &tool_names,
            );
            local_msg_tokens = local_msg_tokens.saturating_add(parsed.framing_tokens);
            for part in parsed.parts {
                cat_totals[category_index(part.category)] =
                    cat_totals[category_index(part.category)].saturating_add(part.tokens);
                local_msg_tokens = local_msg_tokens.saturating_add(part.tokens);
            }
        }
        let setup_est = record
            .attempt
            .setup_breakdown
            .as_ref()
            .or(last_setup.as_ref())
            .map_or(0, ContextSetupSnapshot::total_tokens);
        let local_total = local_msg_tokens.saturating_add(setup_est);
        let reported_prompt = record
            .attempt
            .usage
            .as_ref()
            .map(|u| u.prompt_tokens)
            .filter(|&n| n > 0);
        let total_tokens = reported_prompt
            .or(record.attempt.estimated_input_tokens)
            .unwrap_or(local_total);

        let mut deltas = [0u64; 7];
        for c in 0..7 {
            deltas[c] = if compaction_before || idx == 0 {
                cat_totals[c]
            } else {
                cat_totals[c].saturating_sub(prev_cats[c])
            };
        }
        let added_tokens = if idx == 0 {
            total_tokens
        } else {
            total_tokens.saturating_sub(prev_total)
        };
        if idx > 0 && added_tokens > peak_added_tokens {
            peak_added_tokens = added_tokens;
            peak_added_index = Some(idx + 1);
        } else if idx == 0 && peak_added_index.is_none() {
            peak_added_tokens = added_tokens;
            peak_added_index = Some(1);
        }

        let (cached_tokens, cache_creation_tokens, uncached_tokens) = if let Some(usage) =
            &record.attempt.usage
            && let Some(cached) = usage.cached_input_tokens
            && usage.prompt_tokens > 0
        {
            let created = usage.cache_creation_tokens.unwrap_or(0);
            let uncached = usage
                .prompt_tokens
                .saturating_sub(cached)
                .saturating_sub(created);
            cache_reported = true;
            total_cached = total_cached.saturating_add(cached);
            total_cache_creation = total_cache_creation.saturating_add(created);
            total_uncached = total_uncached.saturating_add(uncached);
            cache_prompt_denom = cache_prompt_denom.saturating_add(usage.prompt_tokens);
            latest_cache_hit_ratio =
                Some((cached as f64 / usage.prompt_tokens as f64).clamp(0., 1.));
            (Some(cached), usage.cache_creation_tokens, Some(uncached))
        } else {
            (None, None, None)
        };

        timeline.push(ContextTurnPoint {
            index: idx + 1,
            run_id: record.run_id,
            sequence: record.sequence,
            model: record.model.clone(),
            total_tokens,
            added_tokens,
            category_deltas: deltas,
            category_totals: cat_totals,
            cached_tokens,
            cache_creation_tokens,
            uncached_tokens,
            compaction_before,
            estimated: reported_prompt.is_none(),
        });

        prev_total = total_tokens;
        prev_cats = cat_totals;
        prev_compactions = record.compaction_count;
    }

    let session_total: u64 = accums.iter().map(|a| a.tokens).sum();
    let setup_estimated = last_setup.is_none();
    let (tool_tokens, instruction_tokens, base_framing, tool_items, instruction_items) =
        if let Some(setup) = &last_setup {
            let mut tools = setup.tools.clone();
            tools.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
            let mut instructions = setup.instructions.clone();
            instructions.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
            (
                setup.tool_tokens,
                setup.instruction_tokens,
                setup.framing_tokens,
                tools,
                instructions,
            )
        } else {
            (0, 0, 16, Vec::new(), Vec::new())
        };

    let raw_local_base = session_total
        .saturating_add(tool_tokens)
        .saturating_add(instruction_tokens)
        .saturating_add(base_framing)
        .saturating_add(message_framing_tokens);
    let local_estimated_tokens =
        raw_local_base.saturating_add(raw_local_base.saturating_mul(15).div_ceil(100));

    let latest_attempt = attempts.last().map(|r| &r.attempt);
    let reported_prompt = latest_attempt
        .and_then(|a| a.usage.as_ref())
        .map(|u| u.prompt_tokens)
        .filter(|&n| n > 0);
    let estimated = reported_prompt.is_none();
    let used_tokens = reported_prompt
        .or_else(|| latest_attempt.and_then(|a| a.estimated_input_tokens))
        .unwrap_or(local_estimated_tokens);
    let calibration_delta = used_tokens as i64 - raw_local_base as i64;
    let raw_setup_sum = tool_tokens.saturating_add(instruction_tokens);

    let (session_target, scaled_tool_tokens, scaled_instruction_tokens) = if session_total > 0 {
        if raw_setup_sum <= used_tokens {
            (used_tokens - raw_setup_sum, tool_tokens, instruction_tokens)
        } else {
            let scaled = allocate_proportional(&[tool_tokens, instruction_tokens], used_tokens);
            (0, scaled[0], scaled[1])
        }
    } else if raw_setup_sum > 0 {
        let scaled = allocate_proportional(&[tool_tokens, instruction_tokens], used_tokens);
        (0, scaled[0], scaled[1])
    } else {
        (0, tool_tokens, instruction_tokens)
    };

    let raw_cat_weights: Vec<u64> = accums.iter().map(|a| a.tokens).collect();
    let scaled_cat_tokens = if session_total > 0 {
        allocate_proportional(&raw_cat_weights, session_target)
    } else {
        vec![0; accums.len()]
    };

    let window_tokens = latest_attempt
        .and_then(|a| a.context_window_tokens)
        .filter(|&w| w > 0)
        .or_else(|| {
            latest_attempt
                .is_some_and(|a| a.context_limit_fallback)
                .then_some(optimal_core::model::DEFAULT_CONTEXT_TOKENS)
        });
    let requested_output_tokens = latest_attempt.and_then(|a| a.requested_output_tokens);
    let reserve_tokens = window_tokens.map(|window| {
        requested_output_tokens
            .unwrap_or(32_768)
            .min(32_768)
            .min((window / 4).max(1))
    });
    let fixed_for_threshold = tool_tokens
        .saturating_add(instruction_tokens)
        .saturating_add(base_framing);
    let compaction_threshold = window_tokens.and_then(|window| {
        compaction_threshold_tokens(
            window,
            None,
            reserve_tokens.unwrap_or(0),
            fixed_for_threshold
                .saturating_add(fixed_for_threshold.saturating_mul(15).div_ceil(100)),
        )
    });

    let total_accounted = scaled_cat_tokens
        .iter()
        .copied()
        .sum::<u64>()
        .saturating_add(scaled_tool_tokens)
        .saturating_add(scaled_instruction_tokens);
    let share_denom = used_tokens.max(total_accounted);
    let mut categories: Vec<ContextCategoryBreakdown> = ContextCategory::ALL
        .into_iter()
        .map(|category| {
            let idx = category_index(category);
            let mut accum = std::mem::take(&mut accums[idx]);
            let raw_tokens = accum.tokens;
            let tokens = scaled_cat_tokens[idx];
            let scale = if raw_tokens > 0 {
                tokens as f64 / raw_tokens as f64
            } else {
                1.0
            };
            let (input_tokens, output_tokens) = if raw_tokens > 0 && tokens != raw_tokens {
                let parts =
                    allocate_proportional(&[accum.input_tokens, accum.output_tokens], tokens);
                (parts[0], parts[1])
            } else {
                (accum.input_tokens, accum.output_tokens)
            };
            accum.items.sort_by(|(a, _), (b, _)| {
                b.tokens.cmp(&a.tokens).then_with(|| a.label.cmp(&b.label))
            });
            accum.items.truncate(TOP_ITEMS_LIMIT);
            if tokens != raw_tokens {
                for (item, _) in &mut accum.items {
                    item.tokens = ((item.tokens as f64) * scale).round() as u64;
                }
            }
            ContextCategoryBreakdown {
                category,
                tokens,
                input_tokens,
                output_tokens,
                share_pct: share_pct(tokens, share_denom),
                count: accum.count,
                top_items: accum
                    .items
                    .into_iter()
                    .map(|(mut item, source)| {
                        item.detail = Some(contributor_detail(
                            source,
                            &messages,
                            active_checkpoint.map_or("", |cp| cp.summary.as_str()),
                            &item.label,
                        ));
                        item
                    })
                    .collect(),
            }
        })
        .collect();
    categories.sort_by_key(|a| std::cmp::Reverse(a.tokens));
    let session_total: u64 = categories.iter().map(|c| c.tokens).sum();

    let (mut project_items, instruction_items): (Vec<_>, Vec<_>) = instruction_items
        .into_iter()
        .partition(|item| item.name.starts_with(optimal_core::agent::PROJECT_SOURCE));
    let mut setup_rows = Vec::new();
    let mut system_tokens = scaled_instruction_tokens;
    if !project_items.is_empty() {
        let mut project_tokens = 0u64;
        for item in &mut project_items {
            item.name = item.name[optimal_core::agent::PROJECT_SOURCE.len()..].to_owned();
            project_tokens = project_tokens.saturating_add(item.tokens);
        }
        let split = allocate_proportional(
            &[
                project_tokens,
                instruction_tokens.saturating_sub(project_tokens),
            ],
            scaled_instruction_tokens,
        );
        system_tokens = split[1];
        setup_rows.push(ContextSetupRow {
            id: "project_instructions".into(),
            label: "Project instructions".into(),
            tokens: split[0],
            share_pct: share_pct(split[0], share_denom),
            estimated: true,
            items: project_items,
        });
    }
    setup_rows.extend([
        ContextSetupRow {
            id: "tool_catalog".into(),
            label: "Tool catalog".into(),
            tokens: scaled_tool_tokens,
            share_pct: share_pct(scaled_tool_tokens, share_denom),
            estimated: setup_estimated,
            items: tool_items,
        },
        ContextSetupRow {
            id: "system".into(),
            label: "System instructions".into(),
            tokens: system_tokens,
            share_pct: share_pct(system_tokens, share_denom),
            estimated: setup_estimated,
            items: instruction_items,
        },
    ]);
    setup_rows.sort_by_key(|a| std::cmp::Reverse(a.tokens));
    let setup_total: u64 = setup_rows.iter().map(|r| r.tokens).sum();

    let cache_hit_ratio = (cache_reported && cache_prompt_denom > 0)
        .then_some((total_cached as f64 / cache_prompt_denom as f64).clamp(0., 1.));

    Ok(Some(ContextSnapshot {
        model: active_model.map(str::to_owned),
        provider: active_provider.map(str::to_owned),
        used_tokens,
        local_estimated_tokens,
        calibration_delta,
        window_tokens,
        estimated,
        compaction_threshold_tokens: compaction_threshold,
        reserve_tokens,
        requested_output_tokens,
        cache_reported,
        cache_hit_ratio,
        latest_cache_hit_ratio,
        cached_input_tokens: total_cached,
        uncached_input_tokens: total_uncached,
        cache_creation_tokens: total_cache_creation,
        session_total,
        setup_total,
        categories,
        setup_rows,
        tool_details: std::collections::BTreeMap::new(),
        timeline,
        peak_added_tokens,
        peak_added_index,
        excluded_reasoning_tokens,
        active_checkpoint_through: active_checkpoint.map(|c| c.through),
        compaction_count: checkpoints.len(),
        message_count: messages.len(),
        attempt_count: attempts.len(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use optimal_core::agent::ContextSetupItem;
    use optimal_core::model::{FinishReason, OutputLimitSource, TokenUsage, ToolCall};
    use optimal_core::session::tool_message;

    #[tokio::test]
    async fn snapshot_breaks_down_categories_cache_and_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("ctx.sqlite"))
            .await
            .unwrap();
        let mut store = db.attach("ctx-session", "main").await.unwrap();
        store
            .begin(
                RunSpec {
                    provider: "anthropic".into(),
                    model: "claude-sonnet".into(),
                    scope: serde_json::Value::Null,
                    reasoning: optimal_core::model::ReasoningSetting::Auto,
                },
                false,
            )
            .await
            .unwrap();
        store
            .append(vec![
                Message::text(Role::User, "Inspect the workspace and run tests."),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        Content::Reasoning {
                            text: "I should read Cargo.toml and run cargo test.".into(),
                        },
                        Content::ToolCall(ToolCall {
                            id: "t1".into(),
                            name: "read_file".into(),
                            arguments: r#"{"path":"Cargo.toml"}"#.into(),
                        }),
                        Content::ToolCall(ToolCall {
                            id: "t2".into(),
                            name: "execute_command".into(),
                            arguments: r#"{"command":"cargo test"}"#.into(),
                        }),
                    ],
                    metadata: optimal_core::model::MessageMetadata {
                        provider: Some("anthropic".into()),
                        model: Some("claude-sonnet".into()),
                        ..Default::default()
                    },
                },
                tool_message(
                    "t1",
                    &ToolOutcome::Success {
                        result: serde_json::json!({"content": "a".repeat(800)}),
                    },
                ),
                tool_message(
                    "t2",
                    &ToolOutcome::Success {
                        result: serde_json::json!({"stdout": "b".repeat(1200)}),
                    },
                ),
            ])
            .await
            .unwrap();
        store
            .record_model_attempt(ModelAttempt {
                requested_output_tokens: Some(4096),
                output_limit_source: OutputLimitSource::Explicit,
                estimated_input_tokens: Some(900),
                context_window_tokens: Some(200_000),
                context_limit_fallback: false,
                context_overflow: false,
                usage: Some(TokenUsage {
                    prompt_tokens: 1_000,
                    completion_tokens: 120,
                    total_tokens: 1_120,
                    cached_input_tokens: Some(750),
                    cache_creation_tokens: Some(50),
                    cost: None,
                }),
                finish_reason: Some(FinishReason::Stop),
                duration_ms: Some(300),
                provider_requests: 1,
                provider_retries: 0,
                outcome: Some(optimal_core::model::ModelAttemptOutcome::Finished),
                degeneration_reason: None,
                setup_breakdown: Some(ContextSetupSnapshot {
                    tools: vec![ContextSetupItem {
                        detail: None,
                        name: "read_file".into(),
                        tokens: 80,
                    }],
                    instructions: vec![
                        ContextSetupItem {
                            detail: None,
                            name: "Agent guidance".into(),
                            tokens: 90,
                        },
                        ContextSetupItem {
                            detail: None,
                            name: format!("{}src/AGENTS.md", optimal_core::agent::PROJECT_SOURCE),
                            tokens: 30,
                        },
                    ],
                    tool_tokens: 80,
                    instruction_tokens: 120,
                    framing_tokens: 16,
                }),
            })
            .await
            .unwrap();
        store
            .finish(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, "All checks passed.")),
            )
            .await
            .unwrap();

        let mut snap = db
            .context_snapshot(SessionKey {
                session: "ctx-session".into(),
                branch: "main".into(),
            })
            .await
            .unwrap()
            .expect("snapshot");

        let previews: Vec<_> = snap
            .categories
            .iter()
            .flat_map(|c| &c.top_items)
            .filter_map(|i| i.detail.as_deref())
            .collect();
        assert!(previews.iter().any(|text| text.contains(&"a".repeat(800))));
        assert!(previews.iter().any(|text| text.contains(&"b".repeat(1200))));
        assert!(!snap.summary_json().unwrap().contains(&"b".repeat(1200)));
        let wire = serde_json::to_string(&snap).unwrap();
        assert!(wire.contains(&"b".repeat(1200)));
        assert_eq!(snap.used_tokens, 1_000);
        assert!(!snap.estimated);
        assert!(snap.cache_reported);
        assert!((snap.cache_hit_ratio.unwrap() - 0.75).abs() < 1e-6);
        assert_eq!(snap.cached_input_tokens, 750);
        assert_eq!(snap.cache_creation_tokens, 50);
        assert_eq!(snap.uncached_input_tokens, 200);
        assert_eq!(snap.timeline.len(), 1);
        assert_eq!(snap.setup_total, 200);
        let project = snap
            .setup_rows
            .iter()
            .find(|r| r.id == "project_instructions")
            .unwrap();
        assert_eq!(project.tokens, 30);
        assert_eq!(project.items[0].name, "src/AGENTS.md");
        assert_eq!(
            snap.setup_rows
                .iter()
                .find(|r| r.id == "system")
                .unwrap()
                .tokens,
            90
        );
        assert_eq!(snap.session_total, 800);
        assert!(snap.setup_rows.iter().all(|r| r.id != "framing"));
        assert_eq!(snap.session_total + snap.setup_total, snap.used_tokens);
        assert!(
            snap.categories
                .iter()
                .find(|c| c.category == ContextCategory::Shell)
                .unwrap()
                .tokens
                > snap
                    .categories
                    .iter()
                    .find(|c| c.category == ContextCategory::Files)
                    .unwrap()
                    .tokens
        );
        assert!(snap.compaction_threshold_tokens.is_some());
    }

    #[test]
    fn allocate_proportional_sums_exactly() {
        let out = allocate_proportional(&[1, 1, 1], 100);
        assert_eq!(out.iter().sum::<u64>(), 100);
        assert_eq!(out, vec![34, 33, 33]);

        let skewed = allocate_proportional(&[150, 95, 33, 5], 363);
        assert_eq!(skewed.iter().sum::<u64>(), 363);
        assert!(skewed[0] > skewed[1] && skewed[1] > skewed[2] && skewed[2] > skewed[3]);
    }
}
