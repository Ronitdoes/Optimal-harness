use super::*;
use crate::services::automation::Workflow;
use optimal_core::{
    model::ToolCall,
    tools::{ToolOutcome, ToolPolicy, ToolRegistry},
};
use serde_json::json;
use std::fs;

pub(crate) async fn run() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let home = scratch.path().canonicalize()?;
    let root = home.join("project");
    fs::create_dir(&root)?;
    fs::write(home.join("shared.txt"), "outside")?;
    let host = Connection::new(
        format!("check-{}", std::process::id()),
        Some(home.join("profile")),
        true,
    )
    .await?
    .0;
    let skill = root.join(".optimal/skills/parity");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: parity\ndescription: Check a build\n---\nRun tests.",
    )?;
    let (defaults, warnings) = optimal_runtime::service::extensions::inspect(
        &host.directory,
        std::path::Path::new(""),
        true,
    );
    ensure!(
        warnings.is_empty()
            && defaults.len() == 1
            && defaults[0].name == "computer-use"
            && !defaults[0].requires_mcp
            && !host.directory.join("mcp.json").exists(),
        "Computer use must be available in a fresh chat without MCP configuration"
    );
    fs::write(
        host.directory.join("mcp.json"),
        r#"{"mcp":{"fixture":{"type":"local","command":["unused"]}}}"#,
    )?;
    for (skills, names) in [
        (true, &["computer-use", "parity"][..]),
        (false, &["fixture"][..]),
    ] {
        let (entries, warnings) =
            optimal_runtime::service::extensions::inspect(&host.directory, &root, skills);
        ensure!(
            warnings.is_empty()
                && entries
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .eq(names.iter().copied()),
            "Extension discovery failed"
        );
        ensure!(
            entries
                .iter()
                .all(|entry| entry.requires_mcp == (entry.name == "fixture"))
        );
    }
    let mut config = SessionConfig {
        workspace: root.to_string_lossy().into_owned(),
        model: "optimal/demo".into(),
        provider: optimal_providers::default_provider(),
        tokens: Default::default(),
        reasoning: Default::default(),
        protected: vec![],
        allow_write: false,
        allow_shell: false,
        full_control: false,
    };
    let mut menus = BTreeMap::new();
    for (mode, label) in composer::permission_menu() {
        mode.apply(&mut config);
        #[cfg(windows)]
        let tools = optimal_workspace::Workspace::open_granted(
            &root,
            optimal_workspace::WorkspaceGrant {
                allow_write: config.allow_write,
                allow_shell: config.allow_shell,
                full_control: config.full_control,
                ..Default::default()
            },
            optimal_workspace::WorkspacePrograms::discover(
                optimal_providers::credential_environment,
            ),
            false,
        )?
        .start_run();
        #[cfg(unix)]
        let tools = optimal_workspace::Workspace::open_with_permissions(
            &root,
            config.allow_write,
            config.allow_shell,
        )?
        .with_full_control(config.full_control)?;
        let names: Vec<_> = tools.definitions().iter().map(|d| d.name.clone()).collect();
        menus.insert(label, names);
        if mode != Permissions::default() {
            continue;
        }
        ensure!(
            config.allow_write && config.allow_shell && !config.full_control,
            "unexpected permission default"
        );
        let call = |name: &str, args: serde_json::Value| -> Result<_> {
            let def = tools
                .definitions()
                .iter()
                .find(|d| d.name == name)
                .context("missing workspace tool")?;
            Ok(def.validate(&ToolCall {
                id: "parity".into(),
                name: name.into(),
                arguments: args.to_string(),
            })?)
        };
        let token = CancellationToken::new();
        let read = call("read_file", json!({"path":"../shared.txt"}))?;
        ensure!(!tools.requires_approval(&read));
        ensure!(
            matches!(tools.execute(&read,&token).await,ToolOutcome::Success{result} if result["lines"][0]["text"]=="outside"),
            "sibling file read failed"
        );
        let write = call("write_file", json!({"path":"demo.txt","content":"test"}))?;
        ensure!(tools.requires_approval(&write) && !root.join("demo.txt").exists());
        let cmd = call("execute_command", json!({"command":"echo optimal-test"}))?;
        ensure!(tools.requires_approval(&cmd));
        let outcome = tools.execute(&cmd, &token).await;
        ensure!(
            matches!(&outcome,ToolOutcome::Success{result} if result["stdout"].as_str().is_some_and(|s|s.contains("optimal-test"))),
            "Command check failed: {outcome:?}"
        );
    }
    ensure!(menus.len() == 4);
    terminal::check_terminal(&root)?;
    let key = SessionKey {
        session: "parity".into(),
        branch: "main".into(),
    };
    Permissions::ReadOnly.apply(&mut config);
    host.execute(
        json!({"type":"configure","session":key.session,"configuration":config}),
        None,
    )
    .await?;
    let mut job = Workflow::new("scheduled".into(), key.clone(), SMOKE_PROMPT.into(), 60)?;
    job.next = 0;
    host.automation.save(job)?;
    time::timeout(Duration::from_secs(20), async {
        loop {
            if host
                .database
                .replay("parity", 0)
                .await?
                .iter()
                .any(|e| e.kind == "message")
                && !host.service.desktop_activity().0
            {
                break;
            }
            time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    host.automation.remove("scheduled")?;
    let secret = zeroize::Zeroizing::new(host.enable()?);
    ensure!(secret.len() == 64 && host.automation.enabled());
    host.automation.disable();
    ensure!(!host.automation.enabled());
    let providers = host.execute(json!({"type":"providers"}), None).await?;
    ensure!(
        providers.to_string().contains("github-copilot"),
        "Missing Copilot catalog entry"
    );
    let snapshot = home.join("backup.sqlite");
    host.execute(json!({"type":"backup","destination":snapshot}), None)
        .await?;
    optimal_runtime::storage::sqlite::restore_profile(&snapshot, &home.join("restored"))?;
    println!(
        "{}",
        json!({"version":env!("CARGO_PKG_VERSION"),"permissions":menus,"default":"Ask before edits and commands","offline_checks":"passed"})
    );
    Ok(())
}
