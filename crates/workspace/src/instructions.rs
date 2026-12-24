use optimal_core::model::{Content, Message, Role};
#[cfg(unix)]
use optimal_core::{model::BoxFuture, tools::ProjectInstruction};
use std::collections::BTreeSet;

pub(crate) const MAX_FILE_BYTES: usize = 64 * 1024;
const MAX_CANDIDATES: usize = 24;
const MAX_PATH_BYTES: usize = 512;
const MAX_MESSAGES: usize = 128;

fn add_paths(paths: &mut BTreeSet<String>, raw: &str, directory: bool) {
    if raw.len() > MAX_PATH_BYTES || raw.contains(':') || raw.chars().any(char::is_control) {
        return;
    }
    let path = raw.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    let mut parts = path.trim_end_matches('/').split('/').collect::<Vec<_>>();
    if parts.iter().any(|part| {
        matches!(*part, "" | "." | ".." | ".git") || optimal_core::tools::protected_dotenv(part)
    }) {
        return;
    }
    if !directory && !path.ends_with('/') {
        parts.pop();
    }
    let mut prefix = String::new();
    for part in parts {
        if paths.len() >= MAX_CANDIDATES {
            break;
        }
        prefix.push_str(part);
        prefix.push('/');
        paths.insert(format!("{prefix}AGENTS.md"));
    }
}

pub(crate) fn candidates(task: &[Message]) -> BTreeSet<String> {
    let mut paths = BTreeSet::from(["AGENTS.md".to_owned()]);
    for msg in task
        .first()
        .into_iter()
        .chain(task.iter().skip(1).rev().take(MAX_MESSAGES))
    {
        if paths.len() >= MAX_CANDIDATES {
            break;
        }
        if msg.role == Role::User {
            for attachment in &msg.metadata.attachments {
                add_paths(&mut paths, attachment, false);
            }
        }
        for (index, part) in msg.content.iter().enumerate() {
            match part {
                Content::Text { text } if msg.role == Role::User && index == 0 => {
                    for word in text.split_whitespace().take(2048) {
                        if word.contains(['/', '\\']) {
                            add_paths(
                                &mut paths,
                                word.trim_matches(['@', '`', '"', '\'', '(', ')', ',', ';']),
                                false,
                            );
                        }
                    }
                }
                Content::ToolCall(call)
                    if msg.role == Role::Assistant && call.arguments.len() <= MAX_FILE_BYTES =>
                {
                    let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments)
                    else {
                        continue;
                    };
                    let directory = matches!(
                        call.name.as_str(),
                        "list_files" | "search" | "execute_command" | "git_status" | "git_diff"
                    );
                    if let Some(path) = args["path"].as_str() {
                        add_paths(&mut paths, path, directory);
                    }
                    if let Some(file) = args["file"].as_str() {
                        add_paths(&mut paths, file, false);
                    }
                    if let Some(ops) = args["operations"].as_array() {
                        for op in ops.iter().take(64) {
                            if let Some(path) = op["path"].as_str() {
                                add_paths(&mut paths, path, false);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    paths
}

#[cfg(unix)]
pub(crate) fn load(
    task: &[Message],
    read: impl Fn(&str) -> Option<Vec<u8>> + Send + 'static,
) -> BoxFuture<'static, Vec<ProjectInstruction>> {
    let paths = candidates(task);
    Box::pin(async move {
        tokio::task::spawn_blocking(move || {
            let mut paths = paths.into_iter().collect::<Vec<_>>();
            paths.sort_by_key(|path| path.matches('/').count());
            #[cfg(windows)]
            let mut seen = BTreeSet::new();
            paths
                .into_iter()
                .filter_map(|path| {
                    #[cfg(windows)]
                    if !seen.insert(path.to_uppercase()) {
                        return None;
                    }
                    let bytes = read(&path)?;
                    let text = std::str::from_utf8(&bytes)
                        .ok()?
                        .trim_start_matches('\u{feff}')
                        .trim();
                    if text.is_empty() || text.contains('\0') {
                        return None;
                    }
                    Some(ProjectInstruction {
                        path,
                        text: text.to_owned(),
                    })
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use optimal_core::tools::ToolRegistry;
    use std::time::Duration;

    async fn refreshed(
        tools: &impl ToolRegistry,
        task: &[Message],
        expected: usize,
    ) -> Vec<optimal_core::tools::ProjectInstruction> {
        for _ in 0..100 {
            let files = tools.project_instructions(task).await;
            if files.len() == expected {
                return files;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tools.project_instructions(task).await
    }

    #[tokio::test]
    async fn project_instructions_follow_only_the_task_and_refresh_between_requests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src/ui")).unwrap();
        for name in ["AGENTS.md", "src/AGENTS.md", "src/ui/AGENTS.md"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        #[cfg(windows)]
        let tools = crate::Workspace::open(&root, Default::default(), Default::default())
            .unwrap()
            .start_run();
        #[cfg(unix)]
        let tools = crate::Workspace::open(&root).unwrap();
        let task = [Message::text(
            Role::User,
            "Check @src/ui/main.rs and src/ui/test.rs",
        )];
        let mut attached = Message::text(Role::User, "Review this file");
        attached.metadata.attachments.push("src/ui/main.rs".into());
        assert_eq!(tools.project_instructions(&[attached]).await.len(), 3);
        let read = tools.project_instructions(&task).await;
        assert_eq!(
            read.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["AGENTS.md", "src/AGENTS.md", "src/ui/AGENTS.md"]
        );
        std::fs::remove_file(root.join("src/ui/AGENTS.md")).unwrap();
        std::fs::write(root.join("src/AGENTS.md"), "updated").unwrap();
        let updated = refreshed(&tools, &task, 2).await;
        assert_eq!(updated.len(), 2);
        assert_eq!(updated[1].text, "updated");
        let unrelated = [Message::text(
            Role::User,
            "../src/main.rs /src/main.rs .env/src/file",
        )];
        assert_eq!(refreshed(&tools, &unrelated, 1).await.len(), 1);
        std::fs::write(root.join("AGENTS.md"), vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();
        assert!(refreshed(&tools, &[], 0).await.is_empty());
    }
}
