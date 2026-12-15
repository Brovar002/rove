use super::*;
impl Rove {
    pub(super) fn install_review(
        &mut self,
        id: u64,
        review: Option<Review>,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.ai.task(id) else { return };
        t.update_changes(review.as_ref());
        t.record.changes = t.state.changes.len();
        t.review = review;
        let preview =
            t.record.changes > 0 && !t.in_flow() && self.ai.current == id && !self.quitting;
        self.ai.recount();
        if preview {
            self.preview_ai(id, "0".into(), cx);
        }
    }
    pub(super) fn preview_ai(&mut self, id: u64, key: String, cx: &mut Context<Self>) {
        let Some(t) = self.ai.task(id).filter(|t| !t.busy()) else {
            return;
        };
        let Some(change) = key
            .parse::<usize>()
            .ok()
            .and_then(|i| t.review.as_ref()?.changes.get(i))
            .cloned()
        else {
            return;
        };
        let Some(workspace) = t.workspace.clone() else {
            return;
        };
        t.clear_preview();
        t.state.hunk_loading = true;
        let allow_parts = !t.record.review_only;
        t.state.selected_change = Some(key.clone());
        t.state.selected_diff = tr::common::LOADING_DIFF.get().into();
        let generation = t.preview_generation;
        let ticket = t.ticket;
        let read = cx.background_executor().spawn(async move {
            let text = workspace.preview(&change)?;
            let hunks = if allow_parts {
                workspace.hunks(&change)?
            } else {
                Vec::new()
            };
            Ok::<_, io::Error>((text, hunks))
        });
        cx.spawn(async move |view, cx| {
            let result = read.await;
            let _ = view.update(cx, |this, cx| {
                let Some(t) = this.ai.turn(ticket) else {
                    return;
                };
                if generation != t.preview_generation
                    || t.state.selected_change.as_ref() != Some(&key)
                {
                    return;
                }
                t.state.hunk_loading = false;
                match result {
                    Ok((text, hunks)) => {
                        t.state.selected_diff = text;
                        t.show_parts(&key, hunks);
                    }
                    Err(error) => {
                        t.state.selected_diff = tr::tasks::diff_read_failed(&error);
                    }
                }
                this.sync_ai(cx);
            });
        })
        .detach();
    }

    pub(super) fn apply_ai(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.ai.writing() {
            return;
        }
        let Some(t) = self.ai.task(id).filter(|t| {
            !t.in_flow()
                && !t.busy()
                && t.client.is_none()
                && !t.record.review_only
                && !t.state.hunk_loading
        }) else {
            return;
        };
        let (Some(workspace), Some(review)) = (t.workspace.clone(), t.review.clone()) else {
            return;
        };
        let selected: Vec<_> = t
            .state
            .changes
            .iter()
            .filter(|c| c.selected)
            .filter_map(|row| review.changes.get(row.key.parse::<usize>().ok()?))
            .map(|c| c.path.clone())
            .collect();
        if selected.is_empty() {
            return;
        }
        let partial = t.partial.clone();
        t.record.phase = Phase::Applying;
        t.state.error = None;
        let ticket = t.ticket;
        self.ai.persist(id);
        let work = cx.background_executor().spawn(async move {
            let result = if partial.is_empty() {
                workspace.apply(&review, &selected)
            } else {
                workspace.apply_parts(&review, &selected, &partial)
            };
            result.map(|report| {
                let refreshed = Workspace::load(&workspace.task_dir)
                    .and_then(|workspace| workspace.review().map(|review| (workspace, review)));
                (report, refreshed)
            })
        });
        cx.spawn(async move |entity, cx| {
            let result = work.await;
            let _ = entity.update(cx, |this, cx| {
                let Some(t) = this.ai.turn(ticket) else {
                    return;
                };
                match result {
                    Ok((report, refreshed)) => {
                        t.record.phase = Phase::Applied;
                        t.record.message(
                            format!("apply-{}", chrono::Utc::now().timestamp_millis()),
                            "info",
                            tr::tasks::CHANGES_ACCEPTED.get().into(),
                            tr::tasks::AppliedFilesAndBackup {
                                backup: &report.backup_dir.display(),
                                files: &report.applied.len(),
                            }
                            .render(),
                            false,
                        );
                        match refreshed {
                            Ok((workspace, review)) => {
                                if !review.changes.is_empty() {
                                    t.record.phase = Phase::Completed;
                                }
                                t.workspace = Some(workspace);
                                this.install_review(id, Some(review), cx);
                            }
                            Err(error) => {
                                t.state.error =
                                    Some(tr::tasks::applied_diff_refresh_failed(&error));
                                this.install_review(id, None, cx);
                            }
                        }
                    }
                    Err(error) => {
                        t.record.phase = Phase::Completed;
                        t.state.error = Some(error.to_string());
                    }
                }
                this.ai.persist(id);
                if !this.quitting {
                    for side in 0..2 {
                        let tab = this.panes[side].tab();
                        if tab.archive.is_none() && tab.remote.is_none() {
                            this.reload(side, cx);
                        }
                    }
                    this.sync_ai(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn select_ai(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.ai.tasks.iter().find(|t| t.key == key) {
            let preview = t.state.selected_change.is_none() && !t.state.changes.is_empty();
            let id = t.ticket.id;
            self.ai.current = id;
            if preview {
                self.preview_ai(id, "0".into(), cx);
            }
            return;
        }
        let Some(stored) = key.strip_prefix("saved:") else {
            return;
        };
        let Some((directory, summary)) = self
            .ai
            .history
            .iter()
            .find(|(_, r)| r.id == stored)
            .cloned()
        else {
            return;
        };
        if self.ai.tasks.iter().any(|t| t.record.id == stored) {
            return;
        }
        let id = self.ai.insert(Task {
            key: key.to_owned(),
            record: summary,
            reviewing: true,
            ..Default::default()
        });
        let writer = self.ai.store.sender.clone();
        let load = cx.background_executor().spawn(async move {
            let (done, receive) = mpsc::sync_channel(0);
            writer
                .send(StoreEvent::Flush(done))
                .map_err(|_| io::Error::other(tr::tasks::STORAGE_UNAVAILABLE.get()))?;
            receive
                .recv_timeout(std::time::Duration::from_secs(2))
                .map_err(|_| io::Error::other(tr::tasks::STORAGE_TIMEOUT.get()))?;
            let record = read_record(&directory)?;
            let workspace = Workspace::load(&directory)?;
            if record.id != workspace.id {
                return Err(io::Error::other(tr::tasks::WORKING_COPY_MISMATCH.get()));
            }
            let review = workspace.review()?;
            if record.review_only
                && record.flow.is_none()
                && record.reviewed_digest.as_deref()
                    != Some(collaboration::signature(&review)?.as_str())
            {
                return Err(io::Error::other(tr::tasks::REVIEW_COPY_CHANGED.get()));
            }
            Ok((workspace, review, record))
        });
        cx.spawn(async move |entity, cx| {
            let result = load.await;
            let _ = entity.update(cx, |this, cx| {
                let Some(t) = this.ai.task(id) else { return };
                t.reviewing = false;
                match result {
                    Ok((workspace, review, record)) => {
                        t.source = workspace.source_root.clone();
                        t.state.context_paths = vec![
                            tr::tasks::original_path(&workspace.source_root.display()),
                            tr::tasks::working_copy(&workspace.working_root.display()),
                        ];
                        t.state.error = record.error.clone();
                        t.workspace = Some(workspace);
                        t.record = record;
                        this.install_review(id, Some(review), cx);
                    }
                    Err(e) => {
                        t.record.phase = Phase::Failed;
                        t.state.error = Some(e.to_string());
                    }
                }
                this.sync_ai(cx);
            });
        })
        .detach();
    }
}
