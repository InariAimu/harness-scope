use clap::Parser;
use harness_scope_core::Engine;
use std::{path::PathBuf, sync::Arc};

#[derive(Parser)]
#[command(about = "Harness Scope local API and self-hosted usage sync")]
struct Args {
    #[arg(long, default_value = "harness-scope.db")]
    db: PathBuf,
    #[arg(long, default_value = "127.0.0.1:8787")]
    bind: String,
    #[arg(long, env = "HARNESS_SCOPE_TOKEN")]
    token: Option<String>,
    #[arg(long, env = "HARNESS_SCOPE_DISPLAY_TOKEN")]
    display_token: Option<String>,
    #[arg(long)]
    local: bool,
    /// Migrate and reclaim obsolete SQLite pages while the service is stopped, then exit.
    #[arg(long)]
    compact: bool,
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if args.compact {
        Engine::compact_database(&args.db, args.local)?;
        println!("Database migration and compaction complete");
        return Ok(());
    }
    let engine = Arc::new(if args.local {
        Engine::open(&args.db)?
    } else {
        Engine::open_sync_server(&args.db)?
    });
    let router = if args.local {
        let address: std::net::SocketAddr = args.bind.parse()?;
        anyhow::ensure!(
            address.ip().is_loopback(),
            "Local command API must bind a loopback address"
        );
        engine.start_background();
        harness_scope_service::local_router(engine)
    } else {
        let worker = Arc::downgrade(&engine);
        let router = harness_scope_service::server_router_with_display(
            engine,
            args.token
                .ok_or_else(|| anyhow::anyhow!("HARNESS_SCOPE_TOKEN or --token is required"))?,
            args.display_token,
        )?;
        std::thread::spawn(move || loop {
            let Some(engine) = worker.upgrade() else {
                break;
            };
            let delay = match engine.archive_server_batch() {
                Ok(true) => 1,
                Ok(false) => 60,
                Err(e) => {
                    eprintln!("Server archive deferred: {e:#}");
                    60
                }
            };
            drop(engine);
            std::thread::sleep(std::time::Duration::from_secs(delay));
        });
        router
    };
    let listener = tokio::net::TcpListener::bind(&args.bind).await?;
    println!(
        "Harness Scope listening on {} ({})",
        args.bind,
        if args.local {
            "local development"
        } else {
            "usage sync"
        }
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
