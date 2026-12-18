use super::*;

fn archive_item_details(item: &mut TranscriptItem, total_bytes: &mut usize) -> bool {
    let mut archived_any = false;
    for block in &mut item.message.content {
        if let Content::ToolResult { result, .. } = block
            && result["details_archived"] != true
        {
            optimal_core::presentation::diff::archive(result);
            archived_any = true;
        }
    }
    if archived_any {
        let new_bytes =
            serde_json::to_vec(&item.message).map_or(item.bytes, |encoded| encoded.len() + 96);
        if new_bytes < item.bytes {
            *total_bytes -= item.bytes - new_bytes;
            item.bytes = new_bytes;
        }
    }
    archived_any
}

pub(super) fn archive_heavy_details(
    items: &mut [TranscriptItem],
    total_bytes: &mut usize,
    viewport: Viewport,
    budget: usize,
) {
    let (low, high) = viewport.visible.unwrap_or((i64::MAX, i64::MIN));
    for item in items.iter_mut() {
        if *total_bytes <= budget {
            return;
        }
        if item.sequence < low || item.sequence > high {
            archive_item_details(item, total_bytes);
        }
    }
    for item in items.iter_mut() {
        if *total_bytes <= budget {
            return;
        }
        archive_item_details(item, total_bytes);
    }
}

pub(super) fn trim(
    items: &mut Vec<TranscriptItem>,
    bytes: &mut usize,
    limit: usize,
    viewport: Viewport,
    older: bool,
) -> bool {
    let mut first = 0;
    let mut end = items.len();
    let (low, high) = viewport.visible.unwrap_or_default();
    while end - first > 1 && (end - first > limit || *bytes > WINDOW_BYTES) {
        let can_trim_front =
            viewport.following || items[first].sequence < low || viewport.visible.is_none();
        let can_trim_back =
            !viewport.following && (items[end - 1].sequence > high || viewport.visible.is_none());
        // Never discard the newly fetched prefix to keep a collapsed page at
        // the tail. Otherwise the next upward request repeats the same cursor.
        // A reader may have reversed direction while the page was in flight.
        // Stop evicting the suffix once it reaches their visible messages.
        if (older && viewport.following) || (can_trim_back && (older || !can_trim_front)) {
            end -= 1;
            *bytes -= items[end].bytes;
        } else if can_trim_front {
            *bytes -= items[first].bytes;
            first += 1;
        } else if items[end - 1].sequence != viewport.anchor.map_or(low, |anchor| anchor.sequence) {
            end -= 1;
            *bytes -= items[end].bytes;
        } else {
            *bytes -= items[first].bytes;
            first += 1;
        }
    }
    items.truncate(end);
    items.drain(..first);
    first > 0
}

// A page changes the ends of the window. Keep the longest shared run measured.
pub(super) fn patch_list(list: &ListState, old: &[RowKey], new: &[RowKey]) {
    let before = list.item_count();
    let old_positions: HashMap<_, _> = old
        .iter()
        .take(before)
        .copied()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect();
    let (mut old_start, mut new_start, mut length) = (0, 0, 0);
    let (mut previous, mut run) = (None, 0);
    for (index, key) in new.iter().enumerate() {
        let position = old_positions.get(key).copied();
        run = if position.is_some() && position == previous.map(|before| before + 1) {
            run + 1
        } else {
            usize::from(position.is_some())
        };
        previous = position;
        if run > length {
            length = run;
            old_start = position.unwrap() + 1 - run;
            new_start = index + 1 - run;
        }
    }
    list.splice(old_start + length..before, new.len() - new_start - length);
    if old_start != 0 || new_start != 0 {
        list.splice(0..old_start, new_start);
    }
}
