use super::{display_path, identifier};
use anyhow::{Result, bail, ensure};
use optimal_workspace::Workspace;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const MAX_WORKFLOW_BYTES: usize = 64 * 1024;
const MAX_FRONT_MATTER_BYTES: usize = 8192;
const MAX_DIRECTORY_ENTRIES: usize = 128;
const MAX_WORKFLOWS_PER_SCOPE: usize = 64;
const MAX_DESCRIPTION_BYTES: usize = 512;
const MAX_NAME_BYTES: usize = 120;
const MAX_ARGUMENTS: usize = 16;
const PROJECT_WORKFLOW_DIR: &str = ".optimal/workflows";
const GLOBAL_WORKFLOW_DIR: &str = "workflows";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowArgument {
    pub name: String,
    pub label: String,
    pub description: Option<String>,
    pub default: Option<String>,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedWorkflow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub arguments: Vec<WorkflowArgument>,
    pub prompt: String,
    pub source_dir: String,
    pub file_path: String,
    pub workspace: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowProjectGroup {
    pub workspace: String,
    pub workflows: Vec<SavedWorkflow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowScan {
    pub global: Vec<SavedWorkflow>,
    pub projects: Vec<WorkflowProjectGroup>,
    pub warnings: Vec<String>,
}

#[derive(Deserialize)]
struct RawWorkflowMetadata {
    name: Option<String>,
    description: String,
    #[serde(default)]
    arguments: Vec<RawWorkflowArgument>,
}

#[derive(Deserialize)]
struct RawWorkflowArgument {
    name: String,
    label: Option<String>,
    description: Option<String>,
    default: Option<String>,
    required: Option<bool>,
}

fn valid_workflow_id(id: &str) -> bool {
    identifier(id) && !id.contains("..") && !id.ends_with('.')
}

fn normalize_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_workflow(
    id: &str,
    bytes: &[u8],
    source_dir: String,
    file_path: String,
    workspace: Option<String>,
) -> Option<SavedWorkflow> {
    if bytes.len() > MAX_WORKFLOW_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}');
    if text.contains('\0') {
        return None;
    }
    let (start, rest) = text.split_once('\n')?;
    if start.trim_end() != "---" {
        return None;
    }
    let mut length = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let raw: RawWorkflowMetadata = serde_yaml_ng::from_str(&rest[..length]).ok()?;
            let body = rest[length + line.len()..].trim();
            if body.is_empty() || raw.arguments.len() > MAX_ARGUMENTS {
                return None;
            }
            let name = raw
                .name
                .map(|value| normalize_text(&value))
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| id.to_owned());
            let description = normalize_text(&raw.description);
            if name.len() > MAX_NAME_BYTES
                || description.is_empty()
                || description.len() > MAX_DESCRIPTION_BYTES
            {
                return None;
            }
            let mut seen = BTreeSet::new();
            let mut arguments = Vec::with_capacity(raw.arguments.len());
            for arg in raw.arguments {
                if !identifier(&arg.name) || !seen.insert(arg.name.clone()) {
                    return None;
                }
                let label = arg
                    .label
                    .map(|value| normalize_text(&value))
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| arg.name.clone());
                let arg_description = arg
                    .description
                    .map(|value| normalize_text(&value))
                    .filter(|value| !value.is_empty());
                if label.len() > MAX_NAME_BYTES
                    || arg_description
                        .as_ref()
                        .is_some_and(|value| value.len() > MAX_DESCRIPTION_BYTES)
                {
                    return None;
                }
                let required = arg.required.unwrap_or(arg.default.is_none());
                arguments.push(WorkflowArgument {
                    name: arg.name,
                    label,
                    description: arg_description,
                    default: arg.default,
                    required,
                });
            }
            return Some(SavedWorkflow {
                id: id.to_owned(),
                name,
                description,
                arguments,
                prompt: body.to_owned(),
                source_dir,
                file_path,
                workspace,
            });
        }
        length += line.len();
        if length > MAX_FRONT_MATTER_BYTES {
            break;
        }
    }
    None
}

fn scan_scope(
    base: &Path,
    project: bool,
    warnings: &mut Vec<String>,
) -> (Vec<SavedWorkflow>, usize) {
    let dir = if project {
        PROJECT_WORKFLOW_DIR
    } else {
        GLOBAL_WORKFLOW_DIR
    };
    if !base.is_absolute() || !base.join(dir).exists() {
        return (Vec::new(), 0);
    }
    let Ok(root) = Workspace::open_for_extensions(base) else {
        return (Vec::new(), 0);
    };
    let Ok(names) = root.extension_names(dir, MAX_DIRECTORY_ENTRIES) else {
        warnings.push(format!(
            "Cannot read {dir} or more than {MAX_DIRECTORY_ENTRIES} entries."
        ));
        return (Vec::new(), 0);
    };
    let mut workflows = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut invalid = 0;
    let source_dir = display_path(&base.join(dir));
    let workspace = project.then(|| display_path(base));
    for entry in names {
        let Some(id) = entry.strip_suffix(".md") else {
            continue;
        };
        if !valid_workflow_id(id) || seen_ids.contains(id) {
            continue;
        }
        let relative = format!("{dir}/{entry}");
        let Ok(bytes) = root.extension_file(&relative, MAX_WORKFLOW_BYTES) else {
            invalid += 1;
            continue;
        };
        let file_path = display_path(&base.join(dir).join(&entry));
        let Some(workflow) =
            parse_workflow(id, &bytes, source_dir.clone(), file_path, workspace.clone())
        else {
            invalid += 1;
            continue;
        };
        if workflows.len() >= MAX_WORKFLOWS_PER_SCOPE {
            warnings.push(format!(
                "Workflow limit reached in {source_dir}. Remove unused workflows to see more."
            ));
            break;
        }
        seen_ids.insert(id.to_owned());
        workflows.push(workflow);
    }
    workflows.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    (workflows, invalid)
}

pub fn inspect_workflows(profile: &Path, projects: &[PathBuf]) -> WorkflowScan {
    let mut scan = WorkflowScan::default();
    let (global, mut invalid) = scan_scope(profile, false, &mut scan.warnings);
    scan.global = global;
    let mut seen_projects = BTreeSet::new();
    for project in projects {
        if !project.is_absolute() || !project.exists() {
            continue;
        }
        let canonical = fs::canonicalize(project).unwrap_or_else(|_| project.clone());
        if !seen_projects.insert(canonical) {
            continue;
        }
        let (workflows, project_invalid) = scan_scope(project, true, &mut scan.warnings);
        invalid += project_invalid;
        if !workflows.is_empty() {
            scan.projects.push(WorkflowProjectGroup {
                workspace: display_path(project),
                workflows,
            });
        }
    }
    if invalid > 0 {
        let noun = if invalid == 1 { "file" } else { "files" };
        scan.warnings
            .push(format!("{invalid} invalid workflow {noun} skipped."));
    }
    scan
}

pub fn global_workflows_dir(profile: &Path) -> PathBuf {
    profile.join(GLOBAL_WORKFLOW_DIR)
}

pub fn project_workflows_dir(project: &Path) -> PathBuf {
    project.join(PROJECT_WORKFLOW_DIR)
}

pub fn render_workflow_prompt(
    workflow: &SavedWorkflow,
    values: &BTreeMap<String, String>,
) -> Result<String> {
    let mut resolved = BTreeMap::new();
    for arg in &workflow.arguments {
        let supplied = values
            .get(&arg.name)
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let value = supplied
            .or(arg.default.as_deref())
            .map(str::to_owned)
            .unwrap_or_default();
        if arg.required && value.trim().is_empty() {
            bail!("Enter a value for {}.", arg.label);
        }
        resolved.insert(arg.name.as_str(), value);
    }
    let template = workflow.prompt.as_str();
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        rendered.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            rendered.push_str(&rest[open..]);
            return Ok(rendered);
        };
        let key = after_open[..close].trim();
        if let Some(value) = resolved.get(key) {
            rendered.push_str(value);
        } else {
            rendered.push_str(&rest[open..open + 2 + close + 2]);
        }
        rest = &after_open[close + 2..];
    }
    rendered.push_str(rest);
    Ok(rendered)
}

pub fn delete_workflow(base: &Path, project: bool, id: &str) -> Result<()> {
    ensure!(valid_workflow_id(id), "Invalid workflow id.");
    ensure!(base.is_absolute(), "Workflow scope must be absolute.");
    let rel_dir = if project {
        PROJECT_WORKFLOW_DIR
    } else {
        GLOBAL_WORKFLOW_DIR
    };
    let canonical_base = fs::canonicalize(base)?;
    let dir = base.join(rel_dir);
    let canonical_dir = fs::canonicalize(&dir)?;
    ensure!(
        canonical_dir.starts_with(&canonical_base),
        "Workflow directory escapes its root."
    );
    let target = dir.join(format!("{id}.md"));
    let meta = fs::symlink_metadata(&target)?;
    ensure!(
        meta.file_type().is_file(),
        "Refusing to remove a non-regular workflow entry."
    );
    let canonical_parent = target
        .parent()
        .map(fs::canonicalize)
        .transpose()?
        .unwrap_or_default();
    ensure!(
        canonical_parent == canonical_dir,
        "Workflow path does not match its directory."
    );
    fs::remove_file(&target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_global_and_project_workflows_and_renders_single_pass() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let project = root.path().join("repo");
        fs::create_dir_all(global_workflows_dir(&profile)).unwrap();
        fs::create_dir_all(project_workflows_dir(&project)).unwrap();

        fs::write(
            global_workflows_dir(&profile).join("deep-research.md"),
            "---\nname: Deep research\ndescription: Research a topic carefully.\narguments:\n  - name: topic\n    label: Topic\n  - name: depth\n    default: concise\n---\nResearch {{topic}} with a {{depth}} summary.\n",
        )
        .unwrap();
        fs::write(
            project_workflows_dir(&project).join("release-notes.md"),
            "---\ndescription: Summarize merged changes.\narguments:\n  - name: since\n    label: Starting ref\n    default: HEAD~10\n---\nCompare {{since}} to HEAD.\n",
        )
        .unwrap();
        fs::write(
            project_workflows_dir(&project).join("broken.md"),
            "no front matter",
        )
        .unwrap();

        let scan = inspect_workflows(&profile, &[project.clone(), project.clone()]);
        assert_eq!(scan.global.len(), 1);
        assert_eq!(scan.global[0].name, "Deep research");
        assert_eq!(scan.global[0].arguments.len(), 2);
        assert!(scan.global[0].arguments[0].required);
        assert!(!scan.global[0].arguments[1].required);
        assert_eq!(scan.projects.len(), 1);
        assert_eq!(scan.projects[0].workflows.len(), 1);
        assert_eq!(scan.projects[0].workflows[0].name, "release-notes");
        assert_eq!(scan.warnings, ["1 invalid workflow file skipped."]);

        let missing = render_workflow_prompt(&scan.global[0], &BTreeMap::new());
        assert!(missing.is_err());

        let mut values = BTreeMap::new();
        values.insert("topic".into(), "{{depth}} safety".into());
        let rendered = render_workflow_prompt(&scan.global[0], &values).unwrap();
        assert_eq!(
            rendered,
            "Research {{depth}} safety with a concise summary."
        );

        delete_workflow(&project, true, "release-notes").unwrap();
        let after = inspect_workflows(&profile, &[project]);
        assert!(after.projects.is_empty());
    }

    #[test]
    fn rejects_invalid_ids_and_null_bytes() {
        assert!(!valid_workflow_id(""));
        assert!(!valid_workflow_id("../escape"));
        assert!(!valid_workflow_id("foo..bar"));
        assert!(!valid_workflow_id("trailing."));
        assert!(valid_workflow_id("review-pr"));
        assert!(
            parse_workflow(
                "bad",
                b"---\ndescription: hi\n---\nbody\0text",
                "dir".into(),
                "dir/bad.md".into(),
                None,
            )
            .is_none()
        );
    }

    #[test]
    fn skips_invalid_arguments_and_duplicates() {
        let content =
            b"---\ndescription: test\narguments:\n  - name: ok\n  - name: ok\n---\nRun {{ok}}.";
        assert!(parse_workflow("dup", content, "dir".into(), "dir/dup.md".into(), None).is_none());
        let bad_arg = b"---\ndescription: test\narguments:\n  - name: ../bad\n---\nRun.";
        assert!(
            parse_workflow(
                "badarg",
                bad_arg,
                "dir".into(),
                "dir/badarg.md".into(),
                None
            )
            .is_none()
        );
    }

    #[test]
    fn rejects_symlink_workflow_files() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let outside = root.path().join("secret.md");
        fs::create_dir_all(global_workflows_dir(&profile)).unwrap();
        fs::write(&outside, "---\ndescription: outside\n---\nSecret prompt.").unwrap();
        let link = global_workflows_dir(&profile).join("linked.md");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&outside, &link).is_err() {
            return;
        }
        let scan = inspect_workflows(&profile, &[]);
        assert!(scan.global.is_empty());
        assert!(delete_workflow(&profile, false, "linked").is_err());
    }
}
