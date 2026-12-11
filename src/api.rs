use crate::state::{AppState, Delta, ReviewRequest, Snapshot, SseMessage};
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
        .route("/api/review", post(review))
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

async fn review(
    State(state): State<SharedState>,
    Json(req): Json<ReviewRequest>,
) -> Result<Json<Delta>, (StatusCode, String)> {
    state
        .lock()
        .await
        .apply_review(req)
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
        summary.reviewed as f64 * 100.0 / summary.total as f64
    };
    let mut text = format!("# {} — 检视覆盖报告\n\n已检视 **{} / {} ({percent:.1}%)**；未检视 **{}**；需复核 **{}**。\n\nDiff：{}\n\n加载时间：{}\n\n## 评审人及文件清单\n\n",
        markdown_text(&snapshot.title), summary.reviewed, summary.total, summary.unreviewed, summary.stale,
        inline_code(&snapshot.diff_file), snapshot.loaded_at.to_rfc3339());
    if summary.by_user.is_empty() {
        text.push_str("暂无当前版本的检视记录。\n\n");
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
                .reviewers
                .iter()
                .any(|reviewer| reviewer.user_id == user.user_id)
            {
                text.push_str(&format!("- [x] {}\n", inline_code(&file.file.path)));
            }
        }
        text.push('\n');
    }
    text.push_str("## 完整文件清单\n\n");
    for file in &snapshot.files {
        let status = match file.review_state.as_str() {
            "reviewed" => format!(
                "已检视：{}",
                file.reviewers
                    .iter()
                    .map(|record| inline_code(&record.user_id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            "stale" => format!(
                "需复核 (原：{})",
                file.stale_reviewers
                    .iter()
                    .map(|record| inline_code(&record.user_id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ => "未检视".into(),
        };
        text.push_str(&format!(
            "- [{}] {} [{}]{} — {status}\n",
            if file.review_state == "reviewed" {
                "x"
            } else {
                " "
            },
            inline_code(&file.file.path),
            file.file.status,
            file.file
                .old_path
                .as_ref()
                .map(|path| format!(" ← {}", inline_code(path)))
                .unwrap_or_default()
        ));
    }
    text.push_str("\n## 剩余未检视 / 需复核\n\n");
    if summary.unreviewed + summary.stale == 0 {
        text.push_str("全部文件已检视。\n");
    }
    for file in snapshot
        .files
        .iter()
        .filter(|file| file.review_state != "reviewed")
    {
        text.push_str(&format!(
            "- [ ] {} — {}\n",
            inline_code(&file.file.path),
            if file.review_state == "stale" {
                "需复核"
            } else {
                "未检视"
            }
        ));
    }
    (
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        text,
    )
}
