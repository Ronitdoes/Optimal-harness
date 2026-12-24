pub(crate) fn changes(porcelain: &str) -> Vec<serde_json::Value> {
    porcelain
        .split_inclusive('\n')
        .filter_map(|line| {
            let line = line.trim_end_matches(['\r', '\n']);
            if line.len() < 4 {
                return None;
            }
            let index = line.as_bytes()[0] as char;
            let worktree = line.as_bytes()[1] as char;
            let path = line.get(3..)?.trim_matches('"');
            if path.is_empty() {
                return None;
            }
            let status = match (index, worktree) {
                ('?', '?') => "untracked",
                ('!', '!') => "ignored",
                ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => "unmerged",
                ('R', _) | (_, 'R') => "renamed",
                ('C', _) | (_, 'C') => "copied",
                ('A', _) | (_, 'A') => "added",
                ('D', _) | (_, 'D') => "deleted",
                _ => "modified",
            };
            Some(serde_json::json!({
                "path": path,
                "status": status,
                "index": index.to_string(),
                "worktree": worktree.to_string(),
                "staged": index != ' ' && index != '?',
                "unstaged": worktree != ' ' && worktree != '?',
                "untracked": index == '?' && worktree == '?',
            }))
        })
        .collect()
}
