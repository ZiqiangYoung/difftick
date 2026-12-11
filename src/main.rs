mod api;
mod diff_parser;
mod state;

use clap::Parser;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::sync::Mutex;

#[derive(Parser)]
#[command(about = "协作跟踪 git raw diff 的文件级检视进度")]
struct Args {
    /// git diff --raw -M baseline HEAD 输出的文件
    diff_file: PathBuf,
    #[arg(long, default_value = "0.0.0.0:8080")]
    bind: SocketAddr,
    #[arg(long)]
    state: Option<PathBuf>,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    mr_url: Option<String>,
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let args = Args::parse();
    let state_file = args.state.unwrap_or_else(|| {
        let mut name = args.diff_file.as_os_str().to_os_string();
        name.push(".state.json");
        PathBuf::from(name)
    });
    let title = args.title.unwrap_or_else(|| {
        args.diff_file
            .file_name()
            .unwrap_or(args.diff_file.as_os_str())
            .to_string_lossy()
            .into_owned()
    });
    let state = state::AppState::load(args.diff_file, state_file, title, args.mr_url)?;
    let count = state.snapshot().summary.total;
    let listener = tokio::net::TcpListener::bind(args.bind)
        .await
        .map_err(|error| format!("监听失败: {error}"))?;
    println!(
        "监听地址: http://{}",
        listener.local_addr().map_err(|error| error.to_string())?
    );
    println!("已加载文件: {count}");
    println!("状态文件: {}", state.state_file.display());
    let shared = Arc::new(Mutex::new(state));
    let shutdown_state = shared.clone();
    axum::serve(listener, api::router(shared))
        .with_graceful_shutdown(async move {
            if let Err(error) = tokio::signal::ctrl_c().await {
                eprintln!("监听 Ctrl-C 失败: {error}");
            }
            // Close broadcast senders so long-lived SSE responses can finish gracefully.
            let mut state = shutdown_state.lock().await;
            let (sender, _) = tokio::sync::broadcast::channel(1);
            state.events = sender;
        })
        .await
        .map_err(|error| format!("服务异常: {error}"))
}
