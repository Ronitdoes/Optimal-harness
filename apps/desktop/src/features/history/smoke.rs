use super::*;

impl Desktop {
    pub(crate) fn mark_history_smoke_open(&mut self) {
        if !self.smoke_started
            && self
                .smoke
                .as_ref()
                .is_some_and(|smoke| matches!(smoke.mode, SmokeMode::Conversation { long: true }))
        {
            self.history.smoke_opened_at = Some(Instant::now());
        }
    }

    pub(crate) fn visible_local_prompt_count(&self) -> usize {
        if self.history_has_newer() {
            0
        } else {
            self.local_prompts.len()
        }
    }

    pub(crate) fn history_has_newer(&self) -> bool {
        self.history.newest > self.transcript.items.last().map(|item| item.sequence)
    }

    pub(crate) fn at_history_start(&self) -> bool {
        !self.history.older
    }

    pub(crate) fn loading_older(&self) -> bool {
        matches!(self.history.loading, Some(HistoryCursor::Before { .. }))
    }

    pub(crate) fn request_latest(&mut self) {
        self.history.jump = true;
        self.history.retry = None;
        self.request_history(HistoryCursor::Latest);
    }

    pub(super) fn request_older_for_smoke(&mut self) {
        if let Some(item) = self.transcript.items.first() {
            self.request_history(HistoryCursor::Before {
                sequence: item.sequence,
            });
        }
    }

    pub(crate) fn start_history_smoke(&mut self, cx: &mut Context<Self>) {
        self.history.smoke_wheel_step = Some(0);
        cx.notify();
    }

    pub(crate) fn advance_history_smoke(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::components::scroll::{show_jump_button, smoke_scroll_step};
        // Run each movement after layout so the next probe sees the same
        // measured rows and follow state as a real wheel gesture.
        if let Some(step) = self.history.smoke_wheel_step.take() {
            let remaining = self.list.max_offset_for_scrollbar().y
                + self.list.scroll_px_offset_for_scrollbar().y;
            eprintln!(
                "History smoke: wheel step {step}, remaining {remaining:?}, following {}",
                self.list.is_following_tail()
            );
            match step {
                0 => {
                    if let Some(opened) = self.history.smoke_opened_at.take() {
                        eprintln!(
                            "History smoke: initial {} messages in {:.2?}",
                            self.transcript.items.len(),
                            opened.elapsed()
                        );
                    }
                    smoke_scroll_step(&self.list, px(-60.));
                    self.history.smoke_wheel_step = Some(1);
                }
                1 if show_jump_button(&self.list) && (remaining - px(60.)).abs() <= px(1.) => {
                    smoke_scroll_step(&self.list, px(60.));
                    self.history.smoke_wheel_step = Some(2);
                }
                2 if self.list.is_following_tail()
                    && !show_jump_button(&self.list)
                    && remaining.abs() <= px(1.) =>
                {
                    self.history.smoke_scrolled_at = Some(Instant::now());
                    self.list.scroll_to(ListOffset {
                        item_ix: 0,
                        offset_in_item: px(10.),
                    });
                }
                _ => {
                    eprintln!("History smoke: wheel failed to leave and return to the end");
                    cx.quit();
                    return;
                }
            }
            cx.notify();
            return;
        }
        let Some(before) = self.history.smoke_anchor.take() else {
            return;
        };
        let after = self.scroll_bookmark();
        let drift = after.map(|after| (before.offset - after.offset).abs());
        let row_count = self.smoke_rendered_rows.borrow().len();
        eprintln!(
            "History smoke: loaded {}, constructed {} rows, anchor drift {:?}, scroll to stable page {:.2?}",
            self.transcript.items.len(),
            row_count,
            drift,
            self.history
                .smoke_scrolled_at
                .take()
                .map(|time| time.elapsed())
        );
        self.history.smoke_verified = after.is_some_and(|after| after.key == before.key)
            && drift.is_some_and(|drift| drift <= px(1.))
            && row_count < self.list.item_count();
        if !self.history.smoke_verified {
            cx.quit();
            return;
        }
        // Exercise the same selection as "Open tool output" before switching tabs.
        let Some(tool) = self
            .transcript
            .items
            .iter()
            .find(|row| row.message.role == Role::Tool)
        else {
            eprintln!("History smoke: no tool output in the seeded history");
            cx.quit();
            return;
        };
        let selected_tool = (tool.sequence, tool.event_id);
        self.select_tool_detail(tool.sequence, tool.event_id);
        let key = self.selected.clone();
        let started = Instant::now();
        self.activate_session(None, window, cx);
        self.activate_session(key, window, cx);
        let desktop = cx.weak_entity();
        window.on_next_frame(move |window, app| {
            let _ = desktop.update(app, |this, cx| {
                let restored = this.scroll_bookmark().is_some_and(|anchor| {
                    anchor.key == before.key && (anchor.offset - before.offset).abs() <= px(1.)
                });
                let tool_restored = this.detail == Some(selected_tool);
                eprintln!(
                    "History smoke: warm tab switch {:.2?}, anchor restored {restored}, tool selection restored {tool_restored}",
                    started.elapsed()
                );
                this.history.smoke_verified &= restored && tool_restored;
                this.submit_smoke_prompt(SMOKE_PROMPT, true, window, cx);
                this.request_older_for_smoke();
            });
        });
        cx.notify();
    }

    pub(crate) fn probe_history(&mut self, direction: i8, moving: bool) -> bool {
        if direction != 0 {
            self.history.direction = direction;
            if direction < 0 {
                self.history.jump = false;
            }
        }
        let correction = self
            .history
            .correction
            .take()
            .filter(|_| direction == 0 && !moving);
        if let Some((index, offset)) = correction {
            let actual = self.list.logical_scroll_top();
            if actual.item_ix == index
                && (actual.offset_in_item - offset).abs() > px(1.)
                && self
                    .list
                    .bounds_for_item(index)
                    .is_some_and(|bounds| offset < bounds.size.height)
            {
                self.list.scroll_to(ListOffset {
                    item_ix: index,
                    offset_in_item: offset,
                });
                return true;
            }
        }
        if !self.history.seeded {
            return false;
        }
        let offset = -self.list.scroll_px_offset_for_scrollbar().y;
        let end = self.list.max_offset_for_scrollbar().y;
        // GPUI resumes tail following when layout reaches the bottom.
        // The scrollbar estimate alone cannot establish that the last row
        // is visible, especially while a history page is being measured.
        if self.history.loading.is_some()
            || self
                .history
                .retry
                .is_some_and(|retry| retry > Instant::now())
        {
            return false;
        }
        if self.history.jump {
            self.history.auto_fill = false;
            return self.request_history(HistoryCursor::Latest);
        }
        if let Some(first) = self.transcript.items.first()
            && self.history.older
        {
            let viewport_height = self.list.viewport_bounds().size.height;
            let underfilled = viewport_height > px(0.) && end <= EDGE;
            let split_run_at_start = first.run_id.is_some_and(|run_id| {
                self.transcript.runs.contains_key(&run_id) && first.message.role != Role::User
            });
            let near_top = offset <= EDGE || {
                let top = self.list.logical_scroll_top();
                top.item_ix == 0 && top.offset_in_item <= EDGE
            };
            let manual_up = self.history.direction < 0
                || (!self.list.is_following_tail() && self.history.direction == 0);
            if underfilled || split_run_at_start {
                self.history.auto_fill =
                    self.list.is_following_tail() && self.history.direction == 0;
                return self.request_history(HistoryCursor::Before {
                    sequence: first.sequence,
                });
            }
            if near_top && manual_up {
                self.history.auto_fill = false;
                return self.request_history(HistoryCursor::Before {
                    sequence: first.sequence,
                });
            }
        }
        if let Some(last) = self.transcript.items.last()
            && self.history_has_newer()
            && end - offset <= EDGE
            && self.history.direction >= 0
            && (self.history.direction > 0 || end > EDGE)
        {
            self.history.auto_fill = false;
            return self.request_history(HistoryCursor::After {
                sequence: last.sequence,
            });
        }
        false
    }
}
