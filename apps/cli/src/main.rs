mod harness;
mod perf;
#[cfg(feature = "probes")]
mod probes;

#[cfg(feature = "probes")]
use anyhow::anyhow;
use anyhow::{Result, bail};
#[cfg(feature = "probes")]
use optimal_runtime::protocol::{Command, connect};
#[cfg(feature = "probes")]
use std::{path::Path, time::Duration};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(all(windows, feature = "probes"))]
    if let Some(code) = probes::isolation::fixture_exit_code(&args) {
        std::process::exit(code);
    }
    #[cfg(all(windows, feature = "service"))]
    let _running = if args.first().is_some_and(|arg| arg == "serve") {
        optimal_runtime::service::installation::protect_running_app()?
    } else {
        None
    };
    use optimal_core::perf;
    if std::env::var_os("OPTIMAL_PROFILE").as_deref() == Some(std::ffi::OsStr::new("1")) {
        perf::enable();
    }
    let start = perf::INIT_NS.timer();
    let command = args.first().and_then(|a| a.to_str());
    match command {
        Some("--help" | "-h") if args.len() == 1 => {
            print_usage();
            return Ok(());
        }
        Some("--version" | "-V") if args.len() == 1 => {
            println!("optimal {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        None if args.is_empty() => {
            print_usage();
            return Ok(());
        }
        _ => {}
    }
    let mut builder = if matches!(
        command,
        Some("workspace-chat" | "chat" | "session" | "models" | "providers" | "demo")
    ) {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    let runtime = builder.enable_all().build()?;
    drop(start);
    let result = runtime.block_on(run(args));
    let shutdown = perf::SHUTDOWN_NS.timer();
    drop(runtime);
    drop(shutdown);
    if perf::enabled() {
        eprintln!("OPTIMAL_PROFILE {}", perf::snapshot());
    }
    result
}

async fn run(args: Vec<std::ffi::OsString>) -> Result<()> {
    let command = args.first().and_then(|arg| arg.to_str());
    match command {
        #[cfg(feature = "service")]
        Some("serve") => serve(&args[1..]).await?,
        #[cfg(all(windows, feature = "service"))]
        Some("service-stop") => service_stop(&args[1..]).await?,
        Some("demo") if args.len() == 1 => {
            harness::demo(&mut optimal_core::session::MemorySessionStore::default()).await?
        }
        #[cfg(feature = "persistence")]
        Some("demo") if args.len() == 3 && args[1] == "--db" => {
            let db = optimal_runtime::storage::sqlite::Database::open(&args[2]).await?;
            harness::demo(&mut db.attach("demo", "main").await?).await?;
        }
        #[cfg(feature = "persistence")]
        Some("session") => harness::session_command(&args[1..]).await?,
        #[cfg(all(windows, feature = "keychain"))]
        Some("credentials") if (2..=4).contains(&args.len()) => {
            harness::credential_command(&args[1..]).await?
        }
        #[cfg(feature = "openrouter")]
        Some("providers") if args.len() == 1 => harness::providers()?,
        #[cfg(feature = "openrouter")]
        Some("models") => harness::models(&args[1..]).await?,
        #[cfg(feature = "openrouter")]
        Some("run") => harness::provider_operation(&args[1..]).await?,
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
        Some("--version" | "-V") if args.len() == 1 => {
            println!("optimal {}", env!("CARGO_PKG_VERSION"));
        }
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
    #[cfg(all(windows, feature = "service"))]
    println!("  optimal service-stop [--instance <name>]");
    #[cfg(all(windows, feature = "workspace", feature = "service"))]
    println!(
        "  workspace-chat --reuse-service [--service-instance <name>] creates a durable session on an existing service."
    );
    #[cfg(feature = "persistence")]
    {
        println!("  optimal demo --db <database>");
        println!("  optimal session <database> <pending|recover>");
        println!("  optimal session <database> backup <destination>");
        println!("  optimal session <database> <approve|deny> <approval-id>");
        println!("  optimal session <database> replay <session> [after-sequence]");
        println!("  optimal session <database> fork <session> <source-branch> <new-branch>");
    }
    #[cfg(all(windows, feature = "keychain"))]
    println!("  optimal credentials <import|clear|login> [--provider ID]");
    #[cfg(feature = "openrouter")]
    {
        println!("  optimal providers");
        println!("  optimal models [--provider ID] [--all]");
        println!(
            "  optimal run <operation> --provider ID --model ID --json OPTIONS [--input PATH] [--output PATH]"
        );
        println!(
            "  optimal chat [--provider ID] [token options] <model-id> <prompt> [follow-up ...]"
        );
        println!("  Chat tool output: --show-tools summary|json|full|off (default: summary)");
        println!(
            "  Token options: --max-context-tokens N, --max-input-tokens N, --max-output-tokens N, or --provider-selected-output"
        );
        #[cfg(all(windows, feature = "workspace"))]
        println!(
            "  optimal workspace-chat [--provider ID] [token options] [--wall-time-seconds N] [--allow-write] [--allow-shell] [--protect <path>] <workspace> <model-id> <prompt> [follow-up ...]"
        );
        #[cfg(all(windows, feature = "workspace"))]
        println!("  --wall-time-seconds sets an optional per-run workspace chat deadline.");
        println!("  --allow-shell enables approved Windows commands with access to live files.");
        println!("  Without --db, manual approvals require an interactive terminal.");
        #[cfg(all(windows, feature = "workspace", feature = "persistence"))]
        println!(
            "  With workspace-chat use --db <database> [--approval-stdin] [--session <name>] [--branch <name>] and --resume to continue an interrupted run without a prompt."
        );
        println!(
            "  OpenRouter is the default provider. Run optimal providers for credential environment variables."
        );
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
    use optimal_runtime::{
        service::{
            DEFAULT_INSTANCE, Endpoint, Service,
            startup_log::{Event, StartupLog},
        },
        storage::sqlite::Database,
    };
    use tokio_util::sync::CancellationToken;
    let (database, mut args) = args
        .split_first()
        .context("serve requires a database path")?;
    let mut demo = false;
    let mut managed = false;
    let mut instance = DEFAULT_INSTANCE;
    while let Some((flag, rest)) = args.split_first() {
        args = rest;
        match flag.to_str() {
            Some("--demo") => demo = true,
            Some("--managed-startup-log") => managed = true,
            Some("--instance") => {
                let (name, rest) = args.split_first().context("--instance needs a name")?;
                instance = name.to_str().context("the instance name must be Unicode")?;
                args = rest;
            }
            _ => bail!("Unknown service option. See optimal --help."),
        }
    }
    let endpoint = Endpoint::for_user(instance)?;
    let log = if managed {
        let parent = std::path::Path::new(database)
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .context("managed service needs a database directory")?;
        Some(StartupLog::open(parent).context("Could not open the managed service log")?)
    } else {
        None
    };
    let record = |event| {
        if let Some(log) = &log {
            let _ = log.record(event);
        }
    };
    record(Event::OpeningDatabase);
    let database = Database::open(database)
        .await
        .inspect_err(|_| record(Event::DatabaseOpenFailed))?;
    record(Event::RecoveringSessions);
    let service = Service::new(database, demo)
        .await
        .inspect_err(|_| record(Event::SessionRecoveryFailed))?;
    let shutdown = CancellationToken::new();
    let signal = shutdown.clone();
    let handler = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    record(Event::BindingEndpoint);
    let result = service
        .serve_with_ready(endpoint, shutdown, || record(Event::Ready))
        .await;
    record(if result.is_ok() {
        Event::Stopped
    } else {
        Event::EndpointFailed
    });
    handler.abort();
    result
}

#[cfg(all(windows, feature = "service"))]
async fn service_stop(args: &[std::ffi::OsString]) -> Result<()> {
    use anyhow::Context;
    use optimal_runtime::service::{self, DEFAULT_INSTANCE, Endpoint};
    let instance = match args {
        [] => DEFAULT_INSTANCE,
        [flag, name] if flag == "--instance" => {
            name.to_str().context("the instance name must be Unicode")?
        }
        _ => bail!("Use optimal service-stop [--instance <name>]."),
    };
    service::stop(&Endpoint::for_user(instance)?).await?;
    println!("Optimal service stopped.");
    Ok(())
}
