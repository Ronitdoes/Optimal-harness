use crate::app::{Desktop, theme::*};
use anyhow::{Context as _, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_kit::component::{
    Selectable, Sizable, WindowExt, button::Button, input::InlineToken, tooltip::Tooltip,
};
use gpui_kit::{
    App, ClipboardEntry, ClipboardItem, Context, Div, Focusable, Image, ImageFormat, ObjectFit,
    PathPromptOptions, Window, div, img, prelude::*, px, relative, rgba,
};
use optimal_runtime::protocol::desktop::{
    AttachedPrompt, AttachmentContent, MAX_ATTACHED_IMAGE_BYTES, MAX_ATTACHED_TEXT_BYTES,
    MAX_ATTACHMENTS, PromptAttachment, image_type,
};
use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    fs::File,
    hash::{Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

const MAX_TAG_RESULTS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptSegment<'a> {
    Text(&'a str),
    FileChip(&'a str),
}

/// Splits `text` into text runs and inline file chips for exact standalone
/// `@<name>` tokens present in `attachments`. Returns the segments and the set
/// of attachment indices rendered inline so callers omit them from the bottom row.
pub(crate) fn split_inline_attachments<'a>(
    text: &'a str,
    attachments: &[String],
) -> (Vec<PromptSegment<'a>>, std::collections::HashSet<usize>) {
    let mut inline_indices = std::collections::HashSet::new();
    if text.is_empty() || attachments.is_empty() || !text.contains('@') {
        return (vec![PromptSegment::Text(text)], inline_indices);
    }
    let mut candidates: Vec<(usize, &str)> = attachments
        .iter()
        .enumerate()
        .filter(|(_, name)| !name.is_empty())
        .map(|(idx, name)| (idx, name.as_str()))
        .collect();
    // Match longer names first to avoid prefix collisions (e.g. a.md.bak vs a.md).
    candidates.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

    let mut segments = Vec::new();
    let mut cursor = 0usize;
    let mut plain_start = 0usize;
    while let Some(rel_at) = text[cursor..].find('@') {
        let at = cursor + rel_at;
        let preceded_ok = at == 0
            || text[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
        let after_at = at + 1;
        let matched = if preceded_ok {
            candidates.iter().find_map(|&(idx, name)| {
                let rest = text.get(after_at..)?;
                if !rest.starts_with(name) {
                    return None;
                }
                let end = after_at + name.len();
                let followed_ok = end == text.len()
                    || text[end..].chars().next().is_some_and(char::is_whitespace);
                followed_ok.then_some((idx, name, end))
            })
        } else {
            None
        };
        if let Some((idx, _name, end)) = matched {
            if plain_start < at {
                segments.push(PromptSegment::Text(&text[plain_start..at]));
            }
            segments.push(PromptSegment::FileChip(&text[after_at..end]));
            inline_indices.insert(idx);
            cursor = end;
            plain_start = end;
        } else {
            cursor = after_at;
        }
    }
    if plain_start < text.len() {
        segments.push(PromptSegment::Text(&text[plain_start..]));
    }
    (segments, inline_indices)
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    File,
    Image,
}

pub(crate) fn at_query(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let prefix = text.get(..cursor)?;
    let start = prefix.rfind(char::is_whitespace).map_or(0, |ws| {
        ws + prefix[ws..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &prefix[start..];
    let query = token.strip_prefix('@')?;
    Some((start, query))
}

#[cfg(unix)]
pub(crate) fn collect_workspace_files(root: &Path) -> Vec<String> {
    optimal_workspace::Workspace::open(root)
        .and_then(|workspace| workspace.attachment_paths())
        .unwrap_or_default()
}

#[cfg(windows)]
pub(crate) fn collect_workspace_files(root: &Path) -> Vec<String> {
    use std::collections::VecDeque;
    const MAX_TAGGED_FILES: usize = 5_000;
    if !root.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if kind.is_dir() {
                if matches!(
                    name_str,
                    ".git" | "target" | "node_modules" | ".next" | ".venv" | "__pycache__"
                ) || name_str.starts_with(".optimal-recovery-")
                {
                    continue;
                }
                subdirs.push(entry.path());
            } else if kind.is_file()
                && !name_str.starts_with(".optimal-recovery-")
                && let Ok(rel) = entry.path().strip_prefix(root)
            {
                let normalized = rel.to_string_lossy().replace('\\', "/");
                if !normalized.is_empty() {
                    files.push(normalized);
                    if files.len() >= MAX_TAGGED_FILES {
                        break;
                    }
                }
            }
        }
        if files.len() >= MAX_TAGGED_FILES {
            break;
        }
        subdirs.sort();
        queue.extend(subdirs);
    }
    files.sort_by(|a, b| {
        let da = a.matches('/').count();
        let db = b.matches('/').count();
        da.cmp(&db).then_with(|| a.cmp(b))
    });
    files
}

fn matching_workspace_files<'a>(files: &'a [String], query: &str) -> Vec<&'a str> {
    let q = query.trim().to_ascii_lowercase().replace('\\', "/");
    if q.is_empty() {
        return files
            .iter()
            .take(MAX_TAG_RESULTS)
            .map(String::as_str)
            .collect();
    }
    let mut ranked: Vec<(u8, usize, usize, &str)> = Vec::new();
    for path in files {
        let lower = path.to_ascii_lowercase();
        let file_name = lower.rsplit('/').next().unwrap_or(lower.as_str());
        let tier = if file_name.starts_with(&q) {
            Some(0)
        } else if file_name.contains(&q) {
            Some(1)
        } else if lower.contains(&q) {
            Some(2)
        } else if is_subsequence(&q, &lower) {
            Some(3)
        } else {
            None
        };
        if let Some(tier) = tier {
            ranked.push((tier, file_name.len(), path.len(), path.as_str()));
        }
    }
    ranked.sort_unstable();
    ranked
        .into_iter()
        .take(MAX_TAG_RESULTS)
        .map(|(_, _, _, path)| path)
        .collect()
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = needle.chars();
    let Some(mut target) = chars.next() else {
        return true;
    };
    for ch in haystack.chars() {
        if ch == target {
            if let Some(next) = chars.next() {
                target = next;
            } else {
                return true;
            }
        }
    }
    false
}

fn kind_for_path(path: &Path) -> Kind {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png" | "jpg" | "jpeg" | "gif" | "webp") => Kind::Image,
        _ => Kind::File,
    }
}

pub(crate) fn cached_data_url_image(url: &str) -> Option<Arc<Image>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Arc<Image>>>> = OnceLock::new();
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    let key = hasher.finish();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(found) = guard.get(&key)
    {
        return Some(Arc::clone(found));
    }
    let (mime, encoded) = url.strip_prefix("data:")?.split_once(";base64,")?;
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => return None,
    };
    let bytes = STANDARD.decode(encoded).ok()?;
    let decoded = Arc::new(Image::from_bytes(format, bytes));
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&decoded));
    }
    Some(decoded)
}

pub(crate) fn open_image_preview(name: String, url: String, window: &mut Window, app: &mut App) {
    let Some(decoded) = cached_data_url_image(&url) else {
        return;
    };
    window.defer(app, move |window, app| {
        window.open_dialog(app, move |dialog, _, _| {
            let preview = Arc::clone(&decoded);
            dialog
                .title(name.clone())
                .centered()
                .width(px(760.))
                .close_button(true)
                .bg(rgba(0x1a1a1cf5))
                .border_1()
                .border_color(rgba(LINE))
                .on_ok(|_, _, _| false)
                .child(
                    div()
                        .w_full()
                        .max_h(px(540.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .overflow_hidden()
                        .bg(rgba(PANEL))
                        .child(
                            img(preview)
                                .max_w(px(720.))
                                .max_h(px(520.))
                                .object_fit(ObjectFit::Contain),
                        ),
                )
                .footer(
                    div().flex().justify_end().child(
                        Button::new("close-image-preview")
                            .label("Close")
                            .small()
                            .on_click(|_, window, app| window.close_dialog(app)),
                    ),
                )
        });
    });
}

fn decode_attachment(name: &str, kind: Kind, bytes: Vec<u8>) -> Result<PromptAttachment> {
    let content = match kind {
        Kind::File => {
            let text = String::from_utf8(bytes)
                .with_context(|| format!("{name} must be a UTF-8 text file."))?;
            AttachmentContent::Text(text.trim_start_matches('\u{feff}').to_owned())
        }
        Kind::Image => {
            let mime = image_type(&bytes)
                .with_context(|| format!("{name} must be a PNG, JPEG, GIF or WebP image."))?;
            AttachmentContent::Image(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
        }
    };
    Ok(PromptAttachment {
        name: name.to_owned(),
        content,
    })
}

fn load_project(root: &Path, path: &str, kind: Kind) -> Result<Vec<PromptAttachment>> {
    #[cfg(windows)]
    {
        load(vec![root.join(path)], kind)
    }
    #[cfg(unix)]
    {
        let limit = match kind {
            Kind::File => MAX_ATTACHED_TEXT_BYTES,
            Kind::Image => MAX_ATTACHED_IMAGE_BYTES,
        };
        let bytes = optimal_workspace::Workspace::open(root)?.attachment(path, limit)?;
        Ok(vec![decode_attachment(path, kind, bytes)?])
    }
}

fn load(paths: Vec<PathBuf>, kind: Kind) -> Result<Vec<PromptAttachment>> {
    ensure!(
        paths.len() <= MAX_ATTACHMENTS,
        "Attach up to {MAX_ATTACHMENTS} files."
    );
    let mut remaining = match kind {
        Kind::File => MAX_ATTACHED_TEXT_BYTES,
        Kind::Image => MAX_ATTACHED_IMAGE_BYTES,
    };
    let mut attachments = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("An attachment has an invalid filename.")?;
        let file = File::open(&path).with_context(|| format!("Could not open {name}."))?;
        ensure!(file.metadata()?.is_file(), "{name} is not a regular file.");
        let mut bytes = Vec::new();
        file.take(remaining as u64 + 1)
            .read_to_end(&mut bytes)
            .with_context(|| format!("Could not read {name}."))?;
        ensure!(
            bytes.len() <= remaining,
            "The selected files exceed the attachment size limit."
        );
        remaining -= bytes.len();
        attachments.push(decode_attachment(name, kind, bytes)?);
    }
    Ok(attachments)
}

impl Desktop {
    pub(crate) fn active_at_query<'a>(
        &self,
        text: &'a str,
        cx: &Context<Self>,
    ) -> Option<(usize, &'a str)> {
        let input = self.fields.prompt.read(cx);
        let range = input.selected_range();
        (range.start == range.end)
            .then(|| at_query(text, range.start))
            .flatten()
    }

    pub(crate) fn ensure_workspace_files(&mut self, cx: &mut Context<Self>) {
        if self.workspace.is_empty() || self.workspace_files_owner == self.workspace {
            return;
        }
        let workspace = self.workspace.clone();
        self.workspace_files_owner = workspace.clone();
        self.workspace_files.clear();
        self.workspace_files_loading = true;
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            let root = PathBuf::from(&workspace);
            let files = tokio::task::spawn_blocking(move || collect_workspace_files(&root))
                .await
                .unwrap_or_default();
            let _ = channel
                .send(crate::app::Update::WorkspaceFiles { workspace, files })
                .await;
        });
        cx.notify();
    }

    pub(crate) fn attachment_menu_open(&self, window: &Window, cx: &Context<Self>) -> bool {
        let input = self.fields.prompt.read(cx);
        if self.attachment_picker_open
            || self.attachment_menu_dismissed
            || !input.focus_handle(cx).is_focused(window)
        {
            return false;
        }
        let text = input.value();
        self.active_at_query(&text, cx).is_some()
    }

    pub(crate) fn at_menu_count(&self, text: &str, cx: &Context<Self>) -> usize {
        let Some((_, query)) = self.active_at_query(text, cx) else {
            return 0;
        };
        let matches = if self.workspace.is_empty() {
            0
        } else {
            matching_workspace_files(&self.workspace_files, query).len()
        };
        matches + 1
    }

    pub(crate) fn accept_selected_at_item(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let text = self.fields.prompt.read(cx).value().to_string();
        let Some((_, query)) = self.active_at_query(&text, cx) else {
            return false;
        };
        let matches: Vec<String> = if self.workspace.is_empty() {
            Vec::new()
        } else {
            matching_workspace_files(&self.workspace_files, query)
                .into_iter()
                .map(str::to_owned)
                .collect()
        };
        let total = matches.len() + 1;
        let selected = self.at_selection.min(total.saturating_sub(1));
        if let Some(rel_path) = matches.get(selected) {
            self.tag_workspace_file(rel_path, window, cx);
        } else {
            self.pick_attachments(Kind::File, window, cx);
        }
        true
    }

    pub(crate) fn tag_workspace_file(
        &mut self,
        rel_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.fields.prompt.read(cx);
        let text = input.value().to_string();
        let cursor = input.selected_range().start.min(text.len());
        let query_range = at_query(&text, cursor).map(|(start, _)| start);
        let mut attached = false;
        if !self.workspace.is_empty() {
            let full_path = Path::new(&self.workspace).join(rel_path);
            let kind = kind_for_path(&full_path);
            let mut next_attachment = match load_project(Path::new(&self.workspace), rel_path, kind)
            {
                Ok(items) => items,
                Err(error) => {
                    self.notice = Some(error.to_string());
                    Vec::new()
                }
            };
            if let Some(mut item) = next_attachment.pop() {
                item.name = rel_path.to_owned();
                if self.attachments.contains(&item) {
                    attached = true;
                } else {
                    let mut attachments = self.attachments.clone();
                    attachments.push(item);
                    let prompt = AttachedPrompt {
                        text: String::new(),
                        attachments,
                    };
                    match prompt.validate() {
                        Ok(()) => {
                            self.attachments = prompt.attachments;
                            self.notice = None;
                            attached = true;
                        }
                        Err(error) => {
                            self.notice = Some(error.to_string());
                        }
                    }
                }
            }
        }
        if attached && let Some(start) = query_range {
            let needs_space = !text[cursor..].starts_with(char::is_whitespace);
            let token = InlineToken::new(rel_path, format!("@{rel_path}")).with_label(rel_path);
            let inserted = self.fields.prompt.update(cx, |input, cx| {
                if input
                    .replace_range_with_token(start..cursor, token, window, cx)
                    .is_ok()
                {
                    if needs_space {
                        input.insert(" ", window, cx);
                    }
                    Some(input.value().to_string())
                } else {
                    None
                }
            });
            self.attachment_menu_dismissed = true;
            self.at_selection = 0;
            if let Some(updated_text) = inserted {
                self.inline_file_tags.insert(rel_path.to_owned());
                self.prompt_changed(&updated_text, cx);
            } else {
                let before = &text[..start];
                let after = &text[cursor..];
                let after = if before.ends_with(char::is_whitespace) && after.starts_with(' ') {
                    &after[1..]
                } else {
                    after
                };
                self.set_draft_with_cursor(format!("{before}{after}"), start, window, cx);
            }
        } else if let Some(start) = query_range {
            self.attachment_menu_dismissed = true;
            self.at_selection = 0;
            let _ = start;
        }
        self.focus_prompt(window, cx);
        cx.notify();
    }

    pub(crate) fn pick_attachments(&mut self, kind: Kind, window: &Window, cx: &mut Context<Self>) {
        if self.prompt_locked() || self.attachment_picker_open {
            return;
        }
        if self.attachments.len() >= MAX_ATTACHMENTS {
            self.notice = Some(format!("Attach up to {MAX_ATTACHMENTS} files."));
            cx.notify();
            return;
        }
        let input = self.fields.prompt.read(cx);
        let marker_draft = matches!(kind, Kind::File).then(|| input.value());
        let owner = (self.selected.clone(), self.workspace.clone());
        self.attachment_picker_open = true;
        self.attachment_menu_dismissed = true;
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(
                match kind {
                    Kind::File => "Attach text files",
                    Kind::Image => "Attach PNG, JPEG, GIF or WebP images",
                }
                .into(),
            ),
        });
        let runtime = self.runtime.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => Some(
                    runtime
                        .spawn_blocking(move || load(paths, kind))
                        .await
                        .context("Could not load attachments.")
                        .and_then(|result| result),
                ),
                Ok(Ok(_)) => None,
                _ => Some(Err(anyhow::anyhow!(
                    "Could not open the attachment picker."
                ))),
            };
            let _ = view.update_in(cx, |this, window, cx| {
                this.attachment_picker_open = false;
                if owner.0 == this.selected && owner.1 == this.workspace {
                    if let Some(result) = result {
                        this.notice = match result.and_then(|new| {
                            let mut attachments = this.attachments.clone();
                            attachments.extend(
                                new.into_iter()
                                    .filter(|item| !this.attachments.contains(item)),
                            );
                            let prompt = AttachedPrompt {
                                text: String::new(),
                                attachments,
                            };
                            prompt.validate()?;
                            Ok(prompt.attachments)
                        }) {
                            Ok(attachments) => {
                                this.attachments = attachments;
                                let current = this.fields.prompt.read(cx).value();
                                if marker_draft.as_ref() == Some(&current)
                                    && let Some((start, "")) = at_query(&current, current.len())
                                {
                                    this.set_draft(current[..start].to_owned(), window, cx);
                                }
                                None
                            }
                            Err(error) => Some(error.to_string()),
                        };
                    }
                    this.focus_prompt(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn attachment_menu(&self, cx: &mut Context<Self>) -> Div {
        let text = self.fields.prompt.read(cx).value();
        let query = self
            .active_at_query(&text, cx)
            .map_or("", |(_, query)| query);
        let matches: Vec<String> = if self.workspace.is_empty() {
            Vec::new()
        } else {
            matching_workspace_files(&self.workspace_files, query)
                .into_iter()
                .map(str::to_owned)
                .collect()
        };
        let total = matches.len() + 1;
        let selected = self.at_selection.min(total.saturating_sub(1));
        let browse_index = matches.len();
        let loading = self.workspace_files_loading && matches.is_empty();

        div()
            .absolute()
            .bottom(relative(1.))
            .left_2()
            .w(px(360.))
            .max_w(relative(1.))
            .mb_1()
            .p_1()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD))
            .shadow_md()
            .occlude()
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
            .when(loading, |menu| {
                menu.child(div().px_2().py_1().child(muted("Indexing project files…")))
            })
            .children(matches.into_iter().enumerate().map(|(index, rel_path)| {
                let (dir, name) = match rel_path.rsplit_once('/') {
                    Some((dir, name)) => (Some(dir.to_owned()), name.to_owned()),
                    None => (None, rel_path.clone()),
                };
                let target = rel_path.clone();
                row_button(("at-file", index), rel_path)
                    .tab_stop(false)
                    .selected(index == selected)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(icon(FILE, 13.))
                                    .child(div().truncate().child(name)),
                            )
                            .when_some(dir, |row, dir| {
                                row.child(muted(dir).max_w(px(170.)).truncate())
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.tag_workspace_file(&target, window, cx);
                    }))
            }))
            .child(
                row_button("attach-text-files", "Browse files…")
                    .tab_stop(false)
                    .selected(browse_index == selected)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon(PLUS, 13.))
                            .child("Browse files…"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pick_attachments(Kind::File, window, cx);
                    })),
            )
    }

    pub(crate) fn has_image_attachments(&self) -> bool {
        self.attachments
            .iter()
            .any(|attachment| matches!(attachment.content, AttachmentContent::Image(_)))
    }

    pub(crate) fn image_attachment_chips(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .pt_2()
            .children(
                self.attachments
                    .iter()
                    .enumerate()
                    .filter_map(|(index, attachment)| {
                        let AttachmentContent::Image(url) = &attachment.content else {
                            return None;
                        };
                        let preview_name = attachment.name.clone();
                        let preview_url = url.clone();
                        let tip_name = attachment.name.clone();
                        let thumb = cached_data_url_image(url)
                            .map(|image| {
                                img(image)
                                    .size_full()
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element()
                            })
                            .unwrap_or_else(|| icon(FILE, 18.).into_any_element());
                        Some(
                            div()
                                .id(("attachment-image", index))
                                .relative()
                                .size(px(56.))
                                .flex_none()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgba(LINE))
                                .bg(rgba(PANEL))
                                .overflow_hidden()
                                .cursor_pointer()
                                .tooltip(move |window, app| {
                                    Tooltip::new(tip_name.clone()).build(window, app)
                                })
                                .on_click(move |_, window, app| {
                                    open_image_preview(
                                        preview_name.clone(),
                                        preview_url.clone(),
                                        window,
                                        app,
                                    );
                                })
                                .child(thumb)
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(2.))
                                        .right(px(2.))
                                        .rounded_full()
                                        .bg(rgba(0x141414d8))
                                        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(
                                            icon_button(
                                                ("remove-attachment", index),
                                                CLOSE,
                                                "Remove attachment",
                                            )
                                            .accessibility_label(format!(
                                                "Remove {}",
                                                attachment.name
                                            ))
                                            .xsmall()
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    if index < this.attachments.len() {
                                                        this.attachments.remove(index);
                                                    }
                                                    this.focus_prompt(window, cx);
                                                    cx.notify();
                                                }),
                                            ),
                                        ),
                                )
                                .into_any_element(),
                        )
                    }),
            )
    }

    pub(crate) fn file_attachment_chips(
        &self,
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        let inline_tokens: std::collections::HashSet<String> = self
            .fields
            .prompt
            .read(cx)
            .tokens()
            .iter()
            .map(|span| span.token().id().to_string())
            .collect();
        self.attachments
            .iter()
            .enumerate()
            .filter_map(|(index, attachment)| {
                let AttachmentContent::Text(_) = &attachment.content else {
                    return None;
                };
                if inline_tokens.contains(&attachment.name) {
                    return None;
                }
                Some(
                    div()
                        .flex_none()
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .rounded_md()
                        .bg(rgba(PANEL))
                        .child(icon(FILE, 13.))
                        .child(
                            div()
                                .max_w(px(175.))
                                .truncate()
                                .child(attachment.name.clone()),
                        )
                        .child(
                            icon_button(("remove-attachment", index), CLOSE, "Remove attachment")
                                .accessibility_label(format!("Remove {}", attachment.name))
                                .xsmall()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if index < this.attachments.len() {
                                        this.attachments.remove(index);
                                    }
                                    this.focus_prompt(window, cx);
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(crate) fn paste_clipboard(
        &mut self,
        clipboard: &ClipboardItem,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.prompt_locked() || self.attachment_picker_open {
            return false;
        }
        let mut added = Vec::new();
        for entry in clipboard.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    let ext = match image.format {
                        ImageFormat::Png => "png",
                        ImageFormat::Jpeg => "jpg",
                        ImageFormat::Gif => "gif",
                        ImageFormat::Webp => "webp",
                        _ => continue,
                    };
                    let Some(mime) = image_type(&image.bytes) else {
                        continue;
                    };
                    let n = self.attachments.len() + added.len() + 1;
                    added.push(PromptAttachment {
                        name: format!("screenshot-{n}.{ext}"),
                        content: AttachmentContent::Image(format!(
                            "data:{mime};base64,{}",
                            STANDARD.encode(&image.bytes)
                        )),
                    });
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    for path in paths.paths() {
                        if let Ok(items) = load(vec![path.clone()], Kind::Image)
                            .or_else(|_| load(vec![path.clone()], Kind::File))
                        {
                            added.extend(items);
                        }
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        if added.is_empty() {
            return false;
        }
        let mut attachments = self.attachments.clone();
        attachments.extend(
            added
                .into_iter()
                .filter(|item| !self.attachments.contains(item)),
        );
        let prompt = AttachedPrompt {
            text: String::new(),
            attachments,
        };
        match prompt.validate() {
            Ok(()) => {
                self.attachments = prompt.attachments;
                self.notice = None;
            }
            Err(error) => {
                self.notice = Some(error.to_string());
            }
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_marker_matches_a_standalone_at_sign() {
        assert_eq!(at_query("@", 1), Some((0, "")));
        assert_eq!(at_query("Review @", 8), Some((7, "")));
        assert_eq!(at_query("Review @view.rs", 15), Some((7, "view.rs")));
        assert_eq!(
            at_query("Review @src/main.rs now", 19),
            Some((7, "src/main.rs"))
        );
        assert_eq!(at_query("name@", 5), None);
        assert_eq!(at_query("name@example.com", 16), None);
        assert_eq!(at_query("Review @view ", 13), None);
    }

    #[test]
    fn matching_workspace_files_ranks_filenames_above_subpaths() {
        let files = vec![
            "src/other/view_helper.rs".to_owned(),
            "docs/readme.md".to_owned(),
            "src/bin/app/view.rs".to_owned(),
        ];
        assert_eq!(
            matching_workspace_files(&files, "view.rs"),
            vec!["src/bin/app/view.rs", "src/other/view_helper.rs"]
        );
        assert_eq!(
            matching_workspace_files(&files, "readme"),
            vec!["docs/readme.md"]
        );
        assert_eq!(
            matching_workspace_files(&files, "view"),
            vec!["src/bin/app/view.rs", "src/other/view_helper.rs"]
        );
    }

    #[test]
    fn cached_data_url_image_decodes_valid_png_data_url() {
        let url = concat!(
            "data:image/png;base64,",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO2X9lQAAAAASUVORK5CYII="
        );
        let decoded = cached_data_url_image(url).expect("PNG data URL should decode");
        assert_eq!(decoded.format, ImageFormat::Png);
        assert!(!decoded.bytes.is_empty());
        assert!(cached_data_url_image("not-a-data-url").is_none());
    }

    #[test]
    fn split_inline_attachments_replaces_exact_standalone_mentions_in_place() {
        let attachments = vec![
            "docs/harness-e2e-problems-2026-12-20.md".to_owned(),
            "other.txt".to_owned(),
        ];
        let (segments, inline) = split_inline_attachments(
            "check whether these problems are solved @docs/harness-e2e-problems-2026-12-20.md",
            &attachments,
        );
        assert_eq!(
            segments,
            vec![
                PromptSegment::Text("check whether these problems are solved "),
                PromptSegment::FileChip("docs/harness-e2e-problems-2026-12-20.md"),
            ]
        );
        assert!(inline.contains(&0));
        assert!(!inline.contains(&1));

        let mid = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        let (segments, inline) = split_inline_attachments("compare @a.rs and @b.rs please", &mid);
        assert_eq!(
            segments,
            vec![
                PromptSegment::Text("compare "),
                PromptSegment::FileChip("a.rs"),
                PromptSegment::Text(" and "),
                PromptSegment::FileChip("b.rs"),
                PromptSegment::Text(" please"),
            ]
        );
        assert_eq!(inline.len(), 2);

        // Non-boundary and unmatched mentions stay plain text.
        let (segments, inline) =
            split_inline_attachments("email@a.rs and @a.rs2 and @missing.rs", &mid);
        assert_eq!(
            segments,
            vec![PromptSegment::Text("email@a.rs and @a.rs2 and @missing.rs")]
        );
        assert!(inline.is_empty());

        // Longer attachment name wins prefix matching.
        let prefixed = vec!["docs/a.md".to_owned(), "docs/a.md.bak".to_owned()];
        let (segments, inline) = split_inline_attachments("check @docs/a.md.bak", &prefixed);
        assert_eq!(
            segments,
            vec![
                PromptSegment::Text("check "),
                PromptSegment::FileChip("docs/a.md.bak"),
            ]
        );
        assert!(inline.contains(&1));
        assert!(!inline.contains(&0));
    }
}
