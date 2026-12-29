use crate::app::{Desktop, Reply, ReplyError, SessionKey, theme::*};
use gpui_kit::{
    App, Context, Div, Entity, Focusable, IntoElement, Window,
    component::{
        Disableable, Sizable,
        button::ButtonVariants,
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        radio::Radio,
    },
    div,
    prelude::*,
    px, rgb, rgba,
};
use optimal_core::questions::{
    Answer, Answers, Question, QuestionCard, QuestionKind, QuestionStatus,
};
use optimal_runtime::protocol::desktop::{Frame, Request};
use std::collections::BTreeSet;

struct Entry {
    selected: BTreeSet<String>,
    other: bool,
    input: Entity<InputState>,
}

pub(crate) struct Draft {
    current: usize,
    entries: Vec<Entry>,
    submitting: bool,
    error: Option<String>,
}

impl Draft {
    fn answers(&self, card: &QuestionCard, app: &App) -> Result<Answers, String> {
        let answers = card
            .form
            .questions
            .iter()
            .zip(&self.entries)
            .map(|(question, entry)| {
                let text = entry.input.read(app).value().to_string();
                let answer = if question.kind == QuestionKind::FreeText && !text.trim().is_empty() {
                    Answer::Text { text }
                } else if entry.other || !entry.selected.is_empty() {
                    Answer::Selection {
                        option_ids: entry.selected.iter().cloned().collect(),
                        other: entry.other.then_some(text),
                    }
                } else {
                    Answer::Skipped
                };
                (question.id.clone(), answer)
            })
            .collect();
        card.form.normalize_answers(answers)
    }
}

impl Desktop {
    pub(crate) fn has_pending_questions(&self) -> bool {
        self.pending_question().is_some()
    }

    pub(crate) fn pending_question(&self) -> Option<&QuestionCard> {
        self.transcript
            .questions
            .iter()
            .rev()
            .find(|card| card.status == QuestionStatus::Pending)
    }

    pub(crate) fn sync_question_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for card in &self.transcript.questions {
            if card.status != QuestionStatus::Pending {
                self.question_drafts.remove(&card.id);
                continue;
            }
            self.question_drafts.entry(card.id).or_insert_with(|| {
                let id = card.id;
                let entries: Vec<Entry> = card
                    .form
                    .questions
                    .iter()
                    .map(|_| {
                        let input = cx
                            .new(|cx| InputState::new(window, cx).placeholder("Type your answer"));
                        cx.subscribe(&input, move |this, _, event, cx| {
                            if matches!(event, InputEvent::Change) {
                                this.remeasure_question(id);
                                cx.notify();
                            }
                        })
                        .detach();
                        Entry {
                            selected: BTreeSet::new(),
                            other: false,
                            input,
                        }
                    })
                    .collect();
                if card
                    .form
                    .questions
                    .first()
                    .is_some_and(|q| q.kind == QuestionKind::FreeText)
                    && let Some(first) = entries.first()
                {
                    let focus = first.input.read(cx).focus_handle(cx);
                    window.on_next_frame(move |window, app| focus.focus(window, app));
                }
                Draft {
                    current: 0,
                    entries,
                    submitting: false,
                    error: None,
                }
            });
        }
    }

    fn submit_questions(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(key) = self.selected.clone() else {
            return;
        };
        let Some(card) = self
            .transcript
            .questions
            .iter()
            .find(|card| card.id == id && card.status == QuestionStatus::Pending)
        else {
            return;
        };
        let Some(draft) = self.question_drafts.get_mut(&id) else {
            return;
        };
        if draft.submitting {
            return;
        }
        match draft.answers(card, cx) {
            Ok(answers) => {
                draft.submitting = true;
                draft.error = None;
                self.send(
                    Request::AnswerQuestions {
                        key: key.clone(),
                        id,
                        answers,
                    },
                    Reply::AnswerQuestions(key, id),
                );
            }
            Err(error) => draft.error = Some(error),
        }
        self.remeasure_question(id);
        cx.notify();
    }

    pub(crate) fn finish_question_submission(
        &mut self,
        key: &SessionKey,
        id: i64,
        result: Result<Frame, ReplyError>,
    ) {
        if let Some(draft) = self.question_drafts.get_mut(&id) {
            draft.submitting = false;
            if let Err(error) = &result {
                draft.error = Some(error.message.clone());
            }
        }
        if self.selected.as_ref() == Some(key) {
            if let Ok(Frame::QuestionAnswered { card, resume_error }) = result {
                self.transcript.upsert_question(card);
                self.notice = resume_error;
            }
            self.remeasure_question(id);
        }
    }

    pub(crate) fn pending_question_composer(
        &self,
        card: &QuestionCard,
        _compact: bool,
        view: &Entity<Self>,
        app: &App,
    ) -> Div {
        let id = card.id;
        let shell = div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_1()
            .rounded(px(17.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(PANEL))
            .shadow_sm();
        let Some(draft) = self.question_drafts.get(&id) else {
            return shell.child(
                div()
                    .p_3()
                    .rounded(px(13.))
                    .bg(rgba(COMPOSER))
                    .border_1()
                    .border_color(rgba(LINE))
                    .child(muted("The agent needs your input")),
            );
        };
        let index = draft.current;
        let question = &card.form.questions[index];
        let entry = &draft.entries[index];
        let count = card.form.questions.len();
        let single = question.kind == QuestionKind::SingleSelect;
        let enabled = !draft.submitting && self.connected;
        let show_input = question.kind == QuestionKind::FreeText || entry.other;
        let navigate = |target: usize| {
            let view = view.clone();
            move |_: &gpui_kit::ClickEvent, window: &mut Window, app: &mut App| {
                view.update(app, |this, cx| {
                    let Some(draft) = this.question_drafts.get_mut(&id) else {
                        return;
                    };
                    draft.current = target;
                    if let Some(card) = this.transcript.questions.iter().find(|card| card.id == id)
                        && (card.form.questions[target].kind == QuestionKind::FreeText
                            || draft.entries[target].other)
                    {
                        draft.entries[target]
                            .input
                            .read(cx)
                            .focus_handle(cx)
                            .focus(window, cx);
                    }
                    cx.notify();
                });
            }
        };
        let submit = view.clone();
        let cancel_view = view.clone();
        let header = div()
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded(px(12.))
            .overflow_hidden()
            .child(
                div().absolute().inset_0().child(
                    self.prompt_ripple
                        .clone()
                        .cached(div().size_full().style().clone()),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(icon(MESSAGE, 13.).text_color(rgb(GOLD)))
                    .child(
                        div()
                            .typography(TypographyRole::SecondaryLabel)
                            .text_color(rgb(TEXT))
                            .child("Question"),
                    )
                    .when(count > 1, |row| {
                        row.child(muted(format!("{} of {count}", index + 1)))
                    }),
            )
            .when(!self.transcript.activity.active, |bar| {
                bar.child(
                    button(("cancel-question-run", id as usize), "Cancel run")
                        .ghost()
                        .xsmall()
                        .disabled(!enabled)
                        .on_click(move |_, _, app| {
                            cancel_view.update(app, |this, _| {
                                if let Some(key) = this.selected.clone() {
                                    this.send(
                                        Request::Stop { key: key.clone() },
                                        Reply::Control(key),
                                    );
                                }
                            })
                        }),
                )
            });

        let body = div()
            .id(("question-composer", id as usize))
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(13.))
            .border_1()
            .border_color(rgba(FOCUS))
            .bg(rgba(COMPOSER))
            .capture_key_down({
                let submit = submit.clone();
                move |event, _, app| {
                    if event.keystroke.key == "enter" && event.keystroke.modifiers.control {
                        submit.update(app, |this, cx| this.submit_questions(id, cx));
                        app.stop_propagation();
                    }
                }
            })
            .child(question_heading(question))
            .children(
                question
                    .options
                    .iter()
                    .enumerate()
                    .map(|(option_index, option)| {
                        let chosen = entry.selected.contains(&option.id);
                        let option_id = option.id.clone();
                        let view = view.clone();
                        let toggle = move |checked: &bool, _: &mut Window, app: &mut App| {
                            view.update(app, |this, cx| {
                                let Some(draft) = this.question_drafts.get_mut(&id) else {
                                    return;
                                };
                                let entry = &mut draft.entries[index];
                                if single {
                                    entry.selected.clear();
                                    entry.other = false;
                                }
                                if single || *checked {
                                    entry.selected.insert(option_id.clone());
                                } else {
                                    entry.selected.remove(&option_id);
                                }
                                cx.notify();
                            });
                        };
                        let choice_id = ("question-option", index * 8 + option_index);
                        let label = if option.recommended {
                            format!("{} · Recommended", option.label)
                        } else {
                            option.label.clone()
                        };
                        let control = if single {
                            Radio::new(choice_id)
                                .label(label)
                                .checked(chosen)
                                .disabled(!enabled)
                                .on_change(toggle)
                                .into_any_element()
                        } else {
                            Checkbox::new(choice_id)
                                .label(label)
                                .checked(chosen)
                                .disabled(!enabled)
                                .on_change(toggle)
                                .into_any_element()
                        };
                        div().flex().flex_col().gap_1().child(control).children(
                            option
                                .description
                                .as_ref()
                                .map(|text| muted(text.clone()).pl_6()),
                        )
                    }),
            )
            .when(question.allow_other, |panel| {
                let view = view.clone();
                let toggle = move |checked: &bool, window: &mut Window, app: &mut App| {
                    view.update(app, |this, cx| {
                        let Some(draft) = this.question_drafts.get_mut(&id) else {
                            return;
                        };
                        let entry = &mut draft.entries[index];
                        entry.other = single || *checked;
                        if single {
                            entry.selected.clear();
                        }
                        if entry.other {
                            let focus = entry.input.read(cx).focus_handle(cx);
                            window.on_next_frame(move |window, app| focus.focus(window, app));
                        }
                        cx.notify();
                    });
                };
                let choice = ("question-other", index);
                if single {
                    panel.child(
                        Radio::new(choice)
                            .label("Other")
                            .checked(entry.other)
                            .disabled(!enabled)
                            .on_change(toggle),
                    )
                } else {
                    panel.child(
                        Checkbox::new(choice)
                            .label("Other")
                            .checked(entry.other)
                            .disabled(!enabled)
                            .on_change(toggle),
                    )
                }
            })
            .when(show_input, |panel| {
                panel.child(
                    Input::new(&entry.input)
                        .disabled(!enabled)
                        .aria_label(question.title.clone()),
                )
            })
            .children(
                draft
                    .error
                    .as_ref()
                    .map(|message| muted(message.clone()).text_color(rgb(GOLD))),
            )
            .child(
                div()
                    .pt_1()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(count > 1, |bar| {
                                bar.child(
                                    button(("previous-question", id as usize), "Previous")
                                        .ghost()
                                        .small()
                                        .disabled(index == 0 || !enabled)
                                        .on_click(navigate(index.saturating_sub(1))),
                                )
                                .child(
                                    button(("next-question", id as usize), "Next")
                                        .ghost()
                                        .small()
                                        .disabled(index + 1 == count || !enabled)
                                        .on_click(navigate((index + 1).min(count - 1))),
                                )
                            })
                            .when(!question.required, |bar| {
                                let view = view.clone();
                                bar.child(
                                    button(("skip-question", id as usize), "Skip")
                                        .ghost()
                                        .small()
                                        .disabled(!enabled)
                                        .on_click(move |_, window, app| {
                                            view.update(app, |this, cx| {
                                                let Some(draft) = this.question_drafts.get_mut(&id)
                                                else {
                                                    return;
                                                };
                                                let entry = &mut draft.entries[index];
                                                entry.selected.clear();
                                                entry.other = false;
                                                entry.input.update(cx, |input, cx| {
                                                    input.set_value("", window, cx)
                                                });
                                                if index + 1 < count {
                                                    draft.current += 1;
                                                }
                                                cx.notify();
                                            })
                                        }),
                                )
                            }),
                    )
                    .child(
                        button(
                            ("submit-questions", id as usize),
                            if draft.submitting {
                                "Submitting…"
                            } else {
                                "Submit answers"
                            },
                        )
                        .primary()
                        .small()
                        .disabled(!enabled || draft.answers(card, app).is_err())
                        .on_click(move |_, _, app| {
                            submit.update(app, |this, cx| this.submit_questions(id, cx))
                        }),
                    ),
            );

        shell.child(header).child(body)
    }

    pub(crate) fn question_card(&self, card: &QuestionCard, view: &Entity<Self>, app: &App) -> Div {
        let id = card.id;
        let run_id = card.run_id;
        let panel = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD))
            .child(muted(match card.status {
                QuestionStatus::Pending => "The agent needs your input",
                QuestionStatus::Answered => "Answers submitted",
                QuestionStatus::Cancelled => "Questions cancelled",
            }));
        if card.status != QuestionStatus::Pending {
            let resume = card.status == QuestionStatus::Answered
                && !self.transcript.activity.active
                && !self.has_pending_questions()
                && self
                    .transcript
                    .questions
                    .last()
                    .is_some_and(|last| last.id == id)
                && self.transcript.durable_status.as_deref()
                    == Some(optimal_runtime::protocol::desktop::QUESTION_CONTINUATION_STATUS);
            return panel
                .children(
                    card.form
                        .questions
                        .iter()
                        .map(|question| historical(question, card.answers.get(&question.id))),
                )
                .when(resume, |panel| {
                    let view = view.clone();
                    panel.child(
                        button(("resume-question", id as usize), "Resume run")
                            .small()
                            .on_click(move |_, _, app| {
                                view.update(app, |this, _| {
                                    if let Some(key) = this.selected.clone() {
                                        this.send(
                                            Request::ResumeQuestionRun {
                                                key: key.clone(),
                                                run_id,
                                            },
                                            Reply::Control(key),
                                        );
                                    }
                                })
                            }),
                    )
                });
        }
        let Some(draft) = self.question_drafts.get(&id) else {
            return panel;
        };
        let index = draft.current;
        let question = &card.form.questions[index];
        let entry = &draft.entries[index];
        let count = card.form.questions.len();
        let single = question.kind == QuestionKind::SingleSelect;
        let enabled = !draft.submitting && self.connected;
        let show_input = question.kind == QuestionKind::FreeText || entry.other;
        let navigate = |target: usize| {
            let view = view.clone();
            move |_: &gpui_kit::ClickEvent, window: &mut Window, app: &mut App| {
                view.update(app, |this, cx| {
                    let Some(draft) = this.question_drafts.get_mut(&id) else {
                        return;
                    };
                    draft.current = target;
                    if let Some(card) = this.transcript.questions.iter().find(|card| card.id == id)
                        && (card.form.questions[target].kind == QuestionKind::FreeText
                            || draft.entries[target].other)
                    {
                        draft.entries[target]
                            .input
                            .read(cx)
                            .focus_handle(cx)
                            .focus(window, cx);
                    }
                    this.remeasure_question(id);
                    cx.notify();
                });
            }
        };
        let submit = view.clone();
        div().child(
            panel
                .id(("question-card", id as usize))
                .capture_key_down({
                    let submit = submit.clone();
                    move |event, _, app| {
                        if event.keystroke.key == "enter" && event.keystroke.modifiers.control {
                            submit.update(app, |this, cx| this.submit_questions(id, cx));
                            app.stop_propagation();
                        }
                    }
                })
                .child(question_heading(question))
                .children(
                    question
                        .options
                        .iter()
                        .enumerate()
                        .map(|(option_index, option)| {
                            let chosen = entry.selected.contains(&option.id);
                            let option_id = option.id.clone();
                            let view = view.clone();
                            let toggle = move |checked: &bool, _: &mut Window, app: &mut App| {
                                view.update(app, |this, cx| {
                                    let Some(draft) = this.question_drafts.get_mut(&id) else {
                                        return;
                                    };
                                    let entry = &mut draft.entries[index];
                                    if single {
                                        entry.selected.clear();
                                        entry.other = false;
                                    }
                                    if single || *checked {
                                        entry.selected.insert(option_id.clone());
                                    } else {
                                        entry.selected.remove(&option_id);
                                    }
                                    this.remeasure_question(id);
                                    cx.notify();
                                });
                            };
                            let choice_id = ("question-option", index * 8 + option_index);
                            let label = if option.recommended {
                                format!("{} · Recommended", option.label)
                            } else {
                                option.label.clone()
                            };
                            let control = if single {
                                Radio::new(choice_id)
                                    .label(label)
                                    .checked(chosen)
                                    .disabled(!enabled)
                                    .on_change(toggle)
                                    .into_any_element()
                            } else {
                                Checkbox::new(choice_id)
                                    .label(label)
                                    .checked(chosen)
                                    .disabled(!enabled)
                                    .on_change(toggle)
                                    .into_any_element()
                            };
                            div().flex().flex_col().gap_1().child(control).children(
                                option
                                    .description
                                    .as_ref()
                                    .map(|text| muted(text.clone()).pl_6()),
                            )
                        }),
                )
                .when(question.allow_other, |panel| {
                    let view = view.clone();
                    let toggle = move |checked: &bool, window: &mut Window, app: &mut App| {
                        view.update(app, |this, cx| {
                            let Some(draft) = this.question_drafts.get_mut(&id) else {
                                return;
                            };
                            let entry = &mut draft.entries[index];
                            entry.other = single || *checked;
                            if single {
                                entry.selected.clear();
                            }
                            if entry.other {
                                let focus = entry.input.read(cx).focus_handle(cx);
                                window.on_next_frame(move |window, app| focus.focus(window, app));
                            }
                            this.remeasure_question(id);
                            cx.notify();
                        });
                    };
                    let choice = ("question-other", index);
                    if single {
                        panel.child(
                            Radio::new(choice)
                                .label("Other")
                                .checked(entry.other)
                                .disabled(!enabled)
                                .on_change(toggle),
                        )
                    } else {
                        panel.child(
                            Checkbox::new(choice)
                                .label("Other")
                                .checked(entry.other)
                                .disabled(!enabled)
                                .on_change(toggle),
                        )
                    }
                })
                .when(show_input, |panel| {
                    panel.child(
                        Input::new(&entry.input)
                            .disabled(!enabled)
                            .aria_label(question.title.clone()),
                    )
                })
                .children(
                    draft
                        .error
                        .as_ref()
                        .map(|message| muted(message.clone()).text_color(rgb(GOLD))),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .when(count > 1, |bar| {
                            bar.child(muted(format!("{} of {count}", index + 1)))
                                .child(
                                    button(("previous-question", id as usize), "Previous")
                                        .ghost()
                                        .small()
                                        .disabled(index == 0 || !enabled)
                                        .on_click(navigate(index.saturating_sub(1))),
                                )
                                .child(
                                    button(("next-question", id as usize), "Next")
                                        .ghost()
                                        .small()
                                        .disabled(index + 1 == count || !enabled)
                                        .on_click(navigate((index + 1).min(count - 1))),
                                )
                        })
                        .when(!question.required, |bar| {
                            let view = view.clone();
                            bar.child(
                                button(("skip-question", id as usize), "Skip")
                                    .ghost()
                                    .small()
                                    .disabled(!enabled)
                                    .on_click(move |_, window, app| {
                                        view.update(app, |this, cx| {
                                            let Some(draft) = this.question_drafts.get_mut(&id)
                                            else {
                                                return;
                                            };
                                            let entry = &mut draft.entries[index];
                                            entry.selected.clear();
                                            entry.other = false;
                                            entry.input.update(cx, |input, cx| {
                                                input.set_value("", window, cx)
                                            });
                                            if index + 1 < count {
                                                draft.current += 1;
                                            }
                                            this.remeasure_question(id);
                                            cx.notify();
                                        })
                                    }),
                            )
                        })
                        .child(
                            button(
                                ("submit-questions", id as usize),
                                if draft.submitting {
                                    "Submitting…"
                                } else {
                                    "Submit answers"
                                },
                            )
                            .small()
                            .disabled(!enabled || draft.answers(card, app).is_err())
                            .on_click(move |_, _, app| {
                                submit.update(app, |this, cx| this.submit_questions(id, cx))
                            }),
                        )
                        .when(!self.transcript.activity.active, |bar| {
                            let view = view.clone();
                            bar.child(
                                button(("cancel-question-run", id as usize), "Cancel run")
                                    .ghost()
                                    .small()
                                    .disabled(!enabled)
                                    .on_click(move |_, _, app| {
                                        view.update(app, |this, _| {
                                            if let Some(key) = this.selected.clone() {
                                                this.send(
                                                    Request::Stop { key: key.clone() },
                                                    Reply::Control(key),
                                                );
                                            }
                                        })
                                    }),
                            )
                        }),
                ),
        )
    }
}

fn question_heading(question: &Question) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(title(question.title.clone()))
        .children(
            question
                .description
                .as_ref()
                .map(|text| muted(text.clone())),
        )
}

fn historical(question: &Question, answer: Option<&Answer>) -> Div {
    let (chosen, other) = match answer {
        Some(Answer::Selection { option_ids, other }) => (option_ids.as_slice(), other.as_deref()),
        _ => (&[][..], None),
    };
    question_heading(question)
        .children(question.options.iter().map(|option| {
            let selected = chosen.contains(&option.id);
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(muted(format!(
                    "{}{}{}",
                    if selected { "Selected · " } else { "" },
                    option.label,
                    if option.recommended {
                        " · Recommended"
                    } else {
                        ""
                    }
                )))
                .children(
                    option
                        .description
                        .as_ref()
                        .map(|text| muted(text.clone()).pl_3()),
                )
        }))
        .children(other.map(|text| div().child(format!("Other · {text}"))))
        .children(match answer {
            Some(Answer::Text { text }) => Some(div().child(text.clone())),
            Some(Answer::Skipped) => Some(muted("Skipped")),
            _ => None,
        })
}
