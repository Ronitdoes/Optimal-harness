use super::*;
use serde::Deserialize;

const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_FRONT_MATTER_BYTES: usize = 8192;
const MAX_DIRECTORY_ENTRIES: usize = 512;
const MAX_SKILLS: usize = 64;
const MAX_DESCRIPTION_BYTES: usize = 512;
const MAX_CATALOG_BYTES: usize = 16 * 1024;
const PROJECT_DIRS: &[&str] = &[
    ".optimal/skills",
    ".agents/skills",
    ".opencode/skills",
    ".claude/skills",
];

#[derive(Deserialize)]
struct Metadata {
    name: String,
    description: String,
}

enum Source {
    File {
        root: Arc<Workspace>,
        relative: String,
    },
    Bundled(&'static [u8]),
}

pub(super) struct Skill {
    source: Source,
    directory: String,
    description: String,
    digest: String,
}

fn parse(bytes: &[u8]) -> Option<(Metadata, &str)> {
    let text = std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}');
    let (start, rest) = text.split_once('\n')?;
    if start.trim_end() != "---" || text.contains('\0') {
        return None;
    }
    let mut length = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let mut metadata: Metadata = serde_yaml_ng::from_str(&rest[..length]).ok()?;
            let body = rest[length + line.len()..].trim();
            metadata.description = metadata
                .description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            return (identifier(&metadata.name)
                && !body.is_empty()
                && (1..=MAX_DESCRIPTION_BYTES).contains(&metadata.description.len()))
            .then_some((metadata, body));
        }
        length += line.len();
        if length > MAX_FRONT_MATTER_BYTES {
            break;
        }
    }
    None
}

impl Extensions {
    pub(super) fn add_computer_use_skill(&mut self) {
        let bytes = include_bytes!("computer_use/SKILL.md");
        let (meta, _) = parse(bytes).expect("bundled computer-use skill");
        self.skill_bytes += meta.name.len() + meta.description.len() + 4;
        self.skills.insert(
            meta.name,
            Skill {
                source: Source::Bundled(bytes),
                directory: "Built into Optimal".into(),
                description: meta.description,
                digest: digest(bytes),
            },
        );
    }

    pub(super) fn scan_skills(&mut self, base: &Path, project: bool) {
        let dirs = if project {
            PROJECT_DIRS
        } else {
            &["skills"][..]
        };
        if !base.is_absolute() || !dirs.iter().any(|d| base.join(d).exists()) {
            return;
        }
        let Ok(root) = Workspace::open_for_extensions(base) else {
            return;
        };
        let root = Arc::new(root);
        for dir in dirs {
            if !base.join(dir).exists() {
                continue;
            }
            let Ok(names) = root.extension_names(dir, MAX_DIRECTORY_ENTRIES) else {
                self.warnings.push(format!(
                    "Cannot read {dir} or more than {MAX_DIRECTORY_ENTRIES} entries."
                ));
                continue;
            };
            for folder in names {
                if !identifier(&folder) {
                    continue;
                }
                let relative = format!("{dir}/{folder}/SKILL.md");
                let Some(bytes) = root.extension_file(&relative, MAX_MANIFEST_BYTES).ok() else {
                    continue;
                };
                let Some((meta, _)) = parse(&bytes) else {
                    self.invalid_skills += 1;
                    continue;
                };
                if meta.name == "computer-use" || self.skills.contains_key(&meta.name) {
                    continue;
                }
                let size = meta.name.len() + meta.description.len() + 4;
                if self.skills.len() >= MAX_SKILLS || self.skill_bytes + size > MAX_CATALOG_BYTES {
                    if !self.skills_truncated {
                        self.warnings.push(
                            "Skill index limit reached. Remove unused skills to see more.".into(),
                        );
                        self.skills_truncated = true;
                    }
                    return;
                }
                self.skill_bytes += size;
                self.skills.insert(
                    meta.name,
                    Skill {
                        source: Source::File {
                            root: root.clone(),
                            relative,
                        },
                        directory: display_path(&base.join(dir).join(folder)),
                        description: meta.description,
                        digest: digest(&bytes),
                    },
                );
            }
        }
    }

    pub(super) fn skill_catalog(&self) -> String {
        self.skills
            .iter()
            .map(|(id, skill)| format!("\n{id} — {}", skill.description))
            .collect()
    }

    pub(super) fn skill_entries(&self) -> Vec<Entry> {
        self.skills
            .iter()
            .map(|(name, skill)| Entry {
                name: name.clone(),
                detail: skill.description.clone(),
                source: skill.directory.clone(),
                requires_mcp: matches!(skill.source, Source::Bundled(_))
                    && !self.bundled_computer(),
            })
            .collect()
    }

    pub(super) async fn load_skill(&self, id: &str, cancel: &CancellationToken) -> ToolOutcome {
        let Some(skill) = self.skills.get(id) else {
            return ToolOutcome::Denied;
        };
        let bytes = match &skill.source {
            Source::Bundled(bytes) => Some(bytes.to_vec()),
            Source::File { root, relative } => {
                let root = root.clone();
                let relative = relative.clone();
                tokio::task::spawn_blocking(move || {
                    root.extension_file(&relative, MAX_MANIFEST_BYTES)
                })
                .await
                .ok()
                .and_then(Result::ok)
            }
        };
        if cancel.is_cancelled() {
            return ToolOutcome::Interrupted { result: None };
        }
        if let Some(bytes) = bytes
            && digest(&bytes) == skill.digest
            && let Some((_, body)) = parse(&bytes)
        {
            let mut result = json!({
                "id": id, "directory": skill.directory, "content": body, "sha256": skill.digest
            });
            if matches!(skill.source, Source::Bundled(_))
                && id == "computer-use"
                && self.bundled_computer()
                && let ToolOutcome::Success {
                    result: Value::Object(page),
                } = mcp::bundled_catalog()
            {
                result.as_object_mut().unwrap().extend(page);
            }
            return ToolOutcome::Success { result };
        }
        failed(
            ToolFailureCode::RevisionMismatch,
            "Skill changed or became unreadable. Start a new task to refresh the index.",
        )
    }
}
