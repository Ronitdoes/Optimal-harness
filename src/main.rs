mod harness;
#[cfg(feature = "probes")]
mod probes;

#[cfg(feature = "probes")]
use anyhow::anyhow;
use anyhow::{Result, bail};
#[cfg(feature = "probes")]
use optimal::protocol::{Command, connect};
#[cfg(feature = "probes")]
use std::{path::Path, time::Duration};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(all(windows, feature = "probes"))]
    if let Some(code) = probes::isolation::fixture_exit_code(&args) {
        std::process::exit(code);
    }
    run(args)
}

#[tokio::main]
async fn run(args: Vec<std::ffi::OsString>) -> Result<()> {
    let command = args.first().and_then(|arg| arg.to_str());
    match command {
        #[cfg(feature = "service")]
        Some("serve") => serve(&args[1..]).await?,
        Some("demo") if args.len() == 1 => {
            harness::demo(&mut optimal::session::MemorySessionStore::default()).await?
        }
        #[cfg(feature = "persistence")]
        Some("demo") if args.len() == 3 && args[1] == "--db" => {
            let db = optimal::session::sqlite::Database::open(&args[2]).await?;
            harness::demo(&mut db.attach("demo", "main").await?).await?;
        }
        #[cfg(feature = "persistence")]
        Some("session") => harness::session_command(&args[1..]).await?,
        #[cfg(all(windows, feature = "keychain"))]
        Some("credentials") if args.len() == 2 => harness::credential_command(args[1].to_str())?,
        #[cfg(feature = "openrouter")]
        Some("models") if args.len() == 1 => harness::models().await?,
        #[cfg(feature = "openrouter")]
        Some("chat") if args.len() >= 3 => harness::chat(&args[1..]).await?,
        #[cfg(all(windows, feature = "workspace", feature = "openrouter"))]
        Some("workspace-chat") => harness::workspace_chat(&args[1..]).await?,
        #[cfg(feature = "probes")]
        Some("events") if args.len() == 1 => {
            let (commands, mut events) = connect(&tokio::runtime::Handle::current());
            commands
                .send(Command::start_demo(1))
                .map_err(|_| anyhow!("the Tokio command receiver closed"))?;
            while let Some(event) = events.recv().await {
                println!("{}", serde_json::to_string(&event)?);
            }
        }
        #[cfg(feature = "probes")]
        Some("http") if args.len() == 1 => {
            tokio::time::timeout(Duration::from_secs(5), probes::http::run()).await??;
        }
        #[cfg(feature = "probes")]
        Some("sqlite" | "files" | "isolation") if args.len() <= 2 => {
            let current = std::env::current_dir()?;
            let root = args.get(1).map(Path::new).unwrap_or(&current);
            match command {
                Some("sqlite") => probes::sqlite::run(root).await?,
                Some("files") => probes::files::run(root)?,
                _ => probes::isolation::run(root)?,
            }
        }
        None if args.is_empty() => print_usage(),
        Some("--help" | "-h") if args.len() == 1 => print_usage(),
        _ => bail!("Unknown command or argument count. See optimal --help."),
    }
    Ok(())
}

fn print_usage() {
    println!("Usage:");
    println!("  optimal demo");
    #[cfg(feature = "service")]
    println!("  optimal serve <database> [--instance <name>] [--demo]");
    #[cfg(feature = "persistence")]
    {
        println!("  optimal demo --db <database>");
        println!("  optimal session <database> <pending|recover>");
        println!("  optimal session <database> <approve|deny> <approval-id>");
        println!("  optimal session <database> replay <session> [after-sequence]");
        println!("  optimal session <database> fork <session> <source-branch> <new-branch>");
    }
    #[cfg(all(windows, feature = "keychain"))]
    println!("  optimal credentials <import|clear>");
    #[cfg(feature = "openrouter")]
    {
        println!("  optimal models");
        println!("  optimal chat [token options] <model-id> <prompt> [follow-up ...]");
        println!(
            "  Token options: --max-context-tokens N, --max-input-tokens N, --max-output-tokens N, or --provider-selected-output"
        );
        #[cfg(all(windows, feature = "workspace"))]
        println!(
            "  optimal workspace-chat [token options] [--allow-write] [--allow-shell] [--protect <path>] <workspace> <model-id> <prompt> [follow-up ...]"
        );
        println!("  Without --db, manual approvals require an interactive terminal.");
        #[cfg(all(windows, feature = "workspace", feature = "persistence"))]
        println!(
            "  With workspace-chat use --db <database> [--session <name>] [--branch <name>] and --resume to continue an interrupted run without a prompt."
        );
        println!("  Supply an OpenRouter API key from the keychain or OPENROUTER_API_KEY.");
    }
    #[cfg(feature = "probes")]
    {
        println!("  optimal <events|http|sqlite|files|isolation> [scratch-parent]");
        println!(
            "  sqlite, files, and isolation use a temporary directory under the current directory or scratch-parent."
        );
    }
}

#[cfg(feature = "service")]
async fn serve(args: &[std::ffi::OsString]) -> Result<()> {
    use anyhow::Context;
    use optimal::{
        service::{DEFAULT_INSTANCE, Endpoint, Service},
        session::sqlite::Database,
    };
    use tokio_util::sync::CancellationToken;
    let (database, mut args) = args
        .split_first()
        .context("serve requires a database path")?;
    let mut demo = false;
    let mut instance = DEFAULT_INSTANCE;
    while let Some((flag, rest)) = args.split_first() {
        args = rest;
        match flag.to_str() {
            Some("--demo") => demo = true,
            Some("--instance") => {
                let (name, rest) = args.split_first().context("--instance needs a name")?;
                instance = name.to_str().context("the instance name must be Unicode")?;
                args = rest;
            }
            _ => bail!("Unknown service option. See optimal --help."),
        }
    }
    let endpoint = Endpoint::for_user(instance)?;
    let service = Service::new(Database::open(database).await?, demo).await?;
    let shutdown = CancellationToken::new();
    let signal = shutdown.clone();
    let handler = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    let result = service.serve(endpoint, shutdown).await;
    handler.abort();
    result
}
