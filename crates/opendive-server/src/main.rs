use anyhow::Result;
use clap::Parser;
use opendive_server::build_router;
use opendive_server::engines::create_engine;
use opendive_server::zdr::ZdrServerLedger;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "opendive-server",
    version,
    about = "Pure-Rust Zero-Data-Retention streaming inference server for OpenDive"
)]
struct Args {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    #[arg(long, default_value_t = 8787)]
    port: u16,

    /// Engine backend: mock_fast | upstream_proxy (llama.cpp llama-server / vLLM / SGLang)
    #[arg(long, default_value = "mock_fast", env = "OPENDIVE_SERVER_ENGINE")]
    engine: String,

    /// Upstream C++/CUDA/Vulkan inference URL when using upstream_proxy
    #[arg(long, env = "OPENDIVE_UPSTREAM_URL")]
    upstream: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_target(false)
        .init();

    let args = Args::parse();
    let engine = create_engine(&args.engine, args.upstream.as_deref())?;
    let ledger = ZdrServerLedger::new();
    let app = build_router(engine.clone(), ledger);

    let addr = format!("{}:{}", args.host, args.port);
    let listener = TcpListener::bind(&addr).await?;
    println!(
        "OpenDive Rust ZDR Server listening on http://{} (engine={}, disk_writes=0)",
        listener.local_addr()?,
        engine.name()
    );

    axum::serve(listener, app).await?;
    Ok(())
}
