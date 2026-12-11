use crate::state::{AppState, CheckRequest, Delta, Snapshot, SseMessage};
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse,
    },
    routing::{get, post},
    Json, Router,
};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_stream::{wrappers::BroadcastStream, StreamExt};

type SharedState = Arc<Mutex<AppState>>;

pub fn router(state: SharedState) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../static/index.html")) }),
        )
        .route("/api/state", get(snapshot))
        .route("/api/check", post(check))
        .route("/api/reload", post(reload))
        .route("/api/events", get(events))
        .route("/api/report", get(report))
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
        .with_state(state)
}

async fn snapshot(State(state): State<SharedState>) -> Json<Snapshot> {
    Json(state.lock().await.snapshot())
}

async fn check(
    State(state): State<SharedState>,
    Json(req): Json<CheckRequest>,
) -> Result<Json<Delta>, (StatusCode, String)> {
    state
        .lock()
        .await
        .apply_check(req)
        .map(Json)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

async fn reload(State(state): State<SharedState>) -> Result<Json<Snapshot>, (StatusCode, String)> {
    state
        .lock()
        .await
        .reload()
        .map(Json)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error))
}

async fn events(State(state): State<SharedState>) -> impl IntoResponse {
    let receiver = state.lock().await.events.subscribe();
    let stream = BroadcastStream::new(receiver).map(|message| {
        let event = match message {
            Ok(SseMessage::Delta(delta)) => Event::default().event("delta").json_data(delta),
            // A lagged client refreshes its snapshot instead of silently missing updates.
            Ok(SseMessage::FullReload) | Err(_) => Event::default()
                .event("full_reload")
                .json_data(serde_json::json!({})),
        }
        .unwrap_or_else(|_| Event::default().event("full_reload").data("{}"));
        Ok::<_, Infallible>(event)
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("keep-alive"),
    )
}

fn inline_code(value: &str) -> String {
    let text = value
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    let ticks = "`".repeat(text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0) + 1);
    format!("{ticks} {text} {ticks}")
}

fn markdown_text(value: &str) -> String {
    value
        .replace(['\n', '\r'], " ")
        .chars()
        .fold(String::new(), |mut out, ch| {
            if "\\`*_[]<>#|".contains(ch) {
                out.push('\\');
            }
            out.push(ch);
            out
        })
}

async fn report(State(state): State<SharedState>) -> impl IntoResponse {
    let snapshot = state.lock().await.snapshot();
    let summary = &snapshot.summary;
    let percent = if summary.total == 0 {
        0.0
    } else {
        summary.checked as f64 * 100.0 / summary.total as f64
    };
    let mut text = format!("# {} — Diff 核对报告\n\n已核对 **{} / {} ({percent:.1}%)**；未核对 **{}**；需复核 **{}**。\n\nDiff：{}\n\n加载时间：{}\n\n## 协作者及文件清单\n\n",
        markdown_text(&snapshot.title), summary.checked, summary.total, summary.unchecked, summary.stale,
        inline_code(&snapshot.diff_file), snapshot.loaded_at.to_rfc3339());
    if summary.by_user.is_empty() {
        text.push_str("暂无当前版本的核对记录。\n\n");
    }
    for user in &summary.by_user {
        text.push_str(&format!(
            "### {}{} — {} 个文件\n\n",
            inline_code(&user.user_id),
            user.user_name
                .as_ref()
                .map(|name| format!(" ({})", markdown_text(name)))
                .unwrap_or_default(),
            user.file_count
        ));
        for file in &snapshot.files {
            if file
                .checkers
                .iter()
                .any(|checker| checker.user_id == user.user_id)
            {
                text.push_str(&format!("- [x] {}\n", inline_code(&file.file.path)));
            }
        }
        text.push('\n');
    }
    text.push_str("## 完整文件清单\n\n");
    for file in &snapshot.files {
        let status = match file.check_state.as_str() {
            "checked" => format!(
                "已核对：{}",
                file.checkers
                    .iter()
                    .map(|record| inline_code(&record.user_id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            "stale" => format!(
                "需复核 (原：{})",
                file.stale_checkers
                    .iter()
                    .map(|record| inline_code(&record.user_id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ => "未核对".into(),
        };
        text.push_str(&format!(
            "- [{}] {} [{}] — {status}\n",
            if file.check_state == "checked" {
                "x"
            } else {
                " "
            },
            inline_code(&file.file.path),
            file.file.status
        ));
    }
    text.push_str("\n## 剩余未核对 / 需复核\n\n");
    if summary.unchecked + summary.stale == 0 {
        text.push_str("全部文件已核对。\n");
    }
    for file in snapshot
        .files
        .iter()
        .filter(|file| file.check_state != "checked")
    {
        text.push_str(&format!(
            "- [ ] {} — {}\n",
            inline_code(&file.file.path),
            if file.check_state == "stale" {
                "需复核"
            } else {
                "未核对"
            }
        ));
    }
    (
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        text,
    )
}
