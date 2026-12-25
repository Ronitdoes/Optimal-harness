use super::*;

impl Service {
    pub(super) fn snapshot(&self, key: &SessionKey) -> (Activity, Option<Preview>) {
        let live = self.live.lock().expect("service live state");
        if let Some(live) = live.branches.get(key) {
            (live.activity.clone(), live.preview.clone())
        } else {
            (Activity::default(), None)
        }
    }

    pub(super) async fn feed<S>(
        &self,
        stream: &mut S,
        key: SessionKey,
        mut after: i64,
        window: Option<(Option<i64>, usize)>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let mut changes = self.changes.subscribe();
        let mut ticks = time::interval(Duration::from_millis(500));
        ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut prior: Option<(Activity, Option<Preview>)> = None;
        let mut last_rewind_epoch = self
            .live
            .lock()
            .expect("service live state")
            .branches
            .get(&key)
            .map_or(0, |branch| branch.rewind_epoch);
        let mut last_catalog_version = optimal_providers::catalog_version();
        loop {
            tokio::select! {
                _ = reader.read_u8() => return Ok(()),
                _ = ticks.tick() => (),
                _ = changes.changed() => (),
            }
            let current_rewind_epoch = self
                .live
                .lock()
                .expect("service live state")
                .branches
                .get(&key)
                .map_or(0, |branch| branch.rewind_epoch);
            if current_rewind_epoch != last_rewind_epoch {
                last_rewind_epoch = current_rewind_epoch;
                prior = None;
                after = -1;
            }
            let current_catalog_version = optimal_providers::catalog_version();
            if current_catalog_version != last_catalog_version {
                last_catalog_version = current_catalog_version;
                wire::write(
                    &mut writer,
                    Frame::CatalogUpdated {
                        version: current_catalog_version,
                    },
                )
                .await?;
            }
            let (activity, preview) = self.snapshot(&key);
            if prior.is_none()
                && let Some((around, limit)) = window
            {
                let needs_snapshot = if after < 0 {
                    Ok(true)
                } else {
                    self.database
                        .window_needs_snapshot(key.clone(), after, limit)
                        .await
                };
                let seed = match needs_snapshot {
                    Ok(false) => None,
                    Ok(true) => Some(
                        self.database
                            .history_snapshot(key.clone(), around, limit)
                            .await,
                    ),
                    Err(error) => Some(Err(error)),
                };
                match seed {
                    Some(Ok(Some((through, page, state)))) => {
                        wire::write(
                            &mut writer,
                            Frame::WindowStart {
                                through,
                                page,
                                state: Box::new(state),
                            },
                        )
                        .await?;
                        after = through;
                    }
                    Some(Ok(None)) => {
                        return wire::write(&mut writer, Frame::SessionUnavailable).await;
                    }
                    Some(Err(error)) => {
                        return wire::write(
                            &mut writer,
                            Frame::Error {
                                message: error.to_string(),
                            },
                        )
                        .await;
                    }
                    None => (),
                }
            }
            let head = match self.database.find_feed_head(&key).await {
                Ok(Some(head)) if (0..=head.through).contains(&after) => head,
                Ok(None) => return wire::write(&mut writer, Frame::SessionUnavailable).await,
                Ok(Some(_)) => {
                    return wire::write(
                        &mut writer,
                        Frame::Error {
                            message: "this replay cursor is outside the session journal".into(),
                        },
                    )
                    .await;
                }
                Err(error) => {
                    return wire::write(
                        &mut writer,
                        Frame::Error {
                            message: error.to_string(),
                        },
                    )
                    .await;
                }
            };
            let before = after;
            if head.through > after {
                if window.is_some() {
                    loop {
                        let events = self
                            .database
                            .window_events(key.clone(), after, head.through)
                            .await
                            .map_err(io::Error::other)?;
                        if events.is_empty() {
                            break;
                        }
                        for (sequence, frame) in events {
                            after = sequence;
                            if let Some(frame) = frame {
                                wire::write(&mut writer, frame).await?;
                            }
                        }
                    }
                } else {
                    loop {
                        let page = self
                            .database
                            .feed_page(&key.session, head, after)
                            .await
                            .map_err(io::Error::other)?;
                        if page.is_empty() {
                            break;
                        }
                        for event in page {
                            after = event.sequence;
                            if event.branch != key.branch
                                && (event.kind.starts_with("approval_")
                                    || event.kind.starts_with("run_")
                                    || event.kind == "question_updated"
                                    || event.kind == "model_attempt"
                                    || event.kind == "preview_started")
                            {
                                continue;
                            }
                            wire::write(&mut writer, Frame::Durable { event }).await?;
                        }
                    }
                }
                after = head.through;
            }
            match &prior {
                Some((previous_activity, previous_preview))
                    if same_preview(previous_preview, &preview) =>
                {
                    if before != after || *previous_activity != activity {
                        wire::write(
                            &mut writer,
                            Frame::Cursor {
                                through: after,
                                activity: activity.clone(),
                            },
                        )
                        .await?;
                    }
                    if let (Some(old), Some(new)) = (previous_preview, &preview)
                        && (old.next_offset != new.next_offset
                            || old.reasoning.len() != new.reasoning.len())
                    {
                        wire::write(
                            &mut writer,
                            Frame::Delta {
                                id: new.id,
                                offset: old.next_offset,
                                text: new.text[old.next_offset..].to_owned(),
                                reasoning: (old.reasoning.len() != new.reasoning.len()).then(
                                    || wire::ReasoningDelta {
                                        offset: old.reasoning.len(),
                                        text: new.reasoning[old.reasoning.len()..].to_owned(),
                                    },
                                ),
                            },
                        )
                        .await?;
                    }
                }
                _ => {
                    wire::write(
                        &mut writer,
                        Frame::Snapshot {
                            through: after,
                            activity: activity.clone(),
                            preview: preview.clone(),
                        },
                    )
                    .await?;
                }
            }
            prior = Some((activity, preview));
        }
    }
}
