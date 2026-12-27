use super::*;
use std::{fs, io::Read, path::PathBuf};

const MAX_ENTRY_BYTES: u64 = 128 * 1024;

fn display_name(entry: &str) -> Option<&str> {
    let mut lines = entry.lines().map(str::trim);
    lines.find(|line| *line == "[Desktop Entry]")?;
    let mut name = None;
    let mut application = false;
    for line in lines.take_while(|line| !line.starts_with('[')) {
        match line.split_once('=') {
            Some(("Type", "Application")) => application = true,
            Some(("Name", value)) => name = Some(value),
            Some(("Hidden" | "NoDisplay", "true")) => return None,
            _ => {}
        }
    }
    name.filter(|_| application)
}

pub(super) fn resolve(
    name: &str,
    cancel: &CancellationToken,
    deadline: Instant,
    directories: &[&str],
) -> Result<PathBuf, LaunchError> {
    let mut selected = None;
    let mut remaining = MAX_ENTRIES;
    let wanted = name.to_lowercase();
    for directory in directories {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries {
            check(cancel, deadline)?;
            remaining = remaining.checked_sub(1).ok_or(LaunchError::Unavailable)?;
            let path = entry.map_err(|_| LaunchError::Unavailable)?.path();
            if path.extension().is_none_or(|ext| ext != "desktop") || !path.is_file() {
                continue;
            }
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            let mut data = String::new();
            if file
                .take(MAX_ENTRY_BYTES + 1)
                .read_to_string(&mut data)
                .is_err()
                || data.len() as u64 > MAX_ENTRY_BYTES
            {
                continue;
            }
            if display_name(&data).is_some_and(|label| label.to_lowercase() == wanted)
                && selected.replace(path).is_some()
            {
                return Err(LaunchError::Ambiguous);
            }
        }
    }
    selected.ok_or(LaunchError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_launch_matches_only_a_unique_visible_application() {
        let dir = tempfile::tempdir().unwrap();
        let find = || {
            resolve(
                "editor",
                &CancellationToken::new(),
                Instant::now() + TIMEOUT,
                &[dir.path().to_str().unwrap()],
            )
        };
        let entry = "[Desktop Entry]\nName=Editor\nType=Application\n";
        let hidden = dir.path().join("hidden.desktop");
        fs::write(hidden, format!("{entry}Hidden=true\n")).unwrap();
        fs::write(
            dir.path().join("file.desktop"),
            "[Desktop Entry]\nType=Link\nName=Editor",
        )
        .unwrap();
        assert_eq!(find(), Err(LaunchError::NotFound));
        let valid = dir.path().join("editor.desktop");
        fs::write(&valid, entry).unwrap();
        assert_eq!(find(), Ok(valid));
        fs::write(dir.path().join("other.desktop"), entry).unwrap();
        assert_eq!(find(), Err(LaunchError::Ambiguous));
    }
}
