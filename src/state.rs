use crate::diff_parser::{parse_diff, DiffFile};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::PathBuf,
};
use tokio::sync::broadcast;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CheckRecord {
    pub user_id: String,
    pub user_name: Option<String>,
    pub fingerprint: String,
    pub checked_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AuditEvent {
    pub user_id: String,
    pub user_name: Option<String>,
    pub action: String,
    pub target_type: String,
    pub path: String,
    pub affected: usize,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct SavedState {
    checks: BTreeMap<String, Vec<CheckRecord>>,
    recent_events: Vec<AuditEvent>,
}

impl SavedState {
    fn add_event(&mut self, event: AuditEvent) {
        self.recent_events.push(event);
        let excess = self.recent_events.len().saturating_sub(100);
        self.recent_events.drain(..excess);
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct FileView {
    #[serde(flatten)]
    pub file: DiffFile,
    pub check_state: String,
    pub checkers: Vec<CheckRecord>,
    pub stale_checkers: Vec<CheckRecord>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UserSummary {
    pub user_id: String,
    pub user_name: Option<String>,
    pub file_count: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Summary {
    pub total: usize,
    pub checked: usize,
    pub stale: usize,
    pub unchecked: usize,
    pub by_user: Vec<UserSummary>,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub title: String,
    pub diff_file: String,
    pub loaded_at: DateTime<Utc>,
    pub summary: Summary,
    pub files: Vec<FileView>,
    pub recent_events: Vec<AuditEvent>,
}

#[derive(Deserialize)]
pub struct CheckRequest {
    pub user_id: String,
    pub user_name: Option<String>,
    pub target_type: String,
    pub path: String,
    pub action: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Delta {
    pub changed_files: Vec<FileView>,
    pub summary: Summary,
    pub event: Option<AuditEvent>,
}

#[derive(Clone, Debug)]
pub enum SseMessage {
    Delta(Delta),
    FullReload,
}

pub struct AppState {
    pub title: String,
    pub diff_file: PathBuf,
    pub state_file: PathBuf,
    loaded_at: DateTime<Utc>,
    files: Vec<DiffFile>,
    saved: SavedState,
    pub events: broadcast::Sender<SseMessage>,
}

fn is_current(record: &CheckRecord, file: &DiffFile) -> bool {
    record.fingerprint == file.fingerprint
}

fn file_view(file: &DiffFile, saved: &SavedState) -> FileView {
    let records = saved
        .checks
        .get(&file.path)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut checkers: Vec<_> = records
        .iter()
        .filter(|record| is_current(record, file))
        .cloned()
        .collect();
    checkers.sort_by_key(|record| record.checked_at);
    let mut stale_checkers = Vec::new();
    let check_state = if !checkers.is_empty() {
        "checked"
    } else if let Some(latest) = records.iter().max_by_key(|record| record.checked_at) {
        stale_checkers = records
            .iter()
            .filter(|record| record.fingerprint == latest.fingerprint)
            .cloned()
            .collect();
        stale_checkers.sort_by_key(|record| record.checked_at);
        "stale"
    } else {
        "unchecked"
    };
    FileView {
        file: file.clone(),
        check_state: check_state.into(),
        checkers,
        stale_checkers,
    }
}

fn summarize(files: &[FileView]) -> Summary {
    let mut summary = Summary {
        total: files.len(),
        ..Summary::default()
    };
    let mut users: BTreeMap<String, (UserSummary, DateTime<Utc>)> = BTreeMap::new();
    for file in files {
        match file.check_state.as_str() {
            "checked" => summary.checked += 1,
            "stale" => summary.stale += 1,
            _ => summary.unchecked += 1,
        }
        let mut counted = BTreeSet::new();
        for record in &file.checkers {
            let (user, latest_at) = users.entry(record.user_id.clone()).or_insert_with(|| {
                (
                    UserSummary {
                        user_id: record.user_id.clone(),
                        user_name: record.user_name.clone(),
                        file_count: 0,
                    },
                    record.checked_at,
                )
            });
            if counted.insert(&record.user_id) {
                user.file_count += 1;
            }
            if record.checked_at >= *latest_at {
                user.user_name = record.user_name.clone();
                *latest_at = record.checked_at;
            }
        }
    }
    summary.by_user = users.into_values().map(|(user, _)| user).collect();
    summary.by_user.sort_by(|a, b| {
        b.file_count
            .cmp(&a.file_count)
            .then(a.user_id.cmp(&b.user_id))
    });
    summary
}

impl AppState {
    pub fn load(diff_file: PathBuf, state_file: PathBuf, title: String) -> Result<Self, String> {
        if diff_file == state_file
            || (diff_file.canonicalize().ok().is_some()
                && diff_file.canonicalize().ok() == state_file.canonicalize().ok())
        {
            return Err("diff 文件与状态文件不能是同一文件".into());
        }
        let files =
            parse_diff(&fs::read(&diff_file).map_err(|error| format!("读取 diff 失败: {error}"))?)?;
        let mut saved: SavedState = match fs::read(&state_file) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("解析状态文件失败: {error}"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => SavedState::default(),
            Err(error) => return Err(format!("读取状态文件失败: {error}")),
        };
        let excess = saved.recent_events.len().saturating_sub(100);
        saved.recent_events.drain(..excess);
        let (events, _) = broadcast::channel(128);
        Ok(Self {
            title,
            diff_file,
            state_file,
            loaded_at: Utc::now(),
            files,
            saved,
            events,
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        let files: Vec<_> = self
            .files
            .iter()
            .map(|file| file_view(file, &self.saved))
            .collect();
        Snapshot {
            title: self.title.clone(),
            diff_file: self.diff_file.display().to_string(),
            loaded_at: self.loaded_at,
            summary: summarize(&files),
            files,
            recent_events: self.saved.recent_events.clone(),
        }
    }

    fn persist(&self, saved: &SavedState) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(saved).map_err(|error| error.to_string())?;
        let mut temp_name = self.state_file.as_os_str().to_os_string();
        temp_name.push(".tmp");
        let temp_path = PathBuf::from(temp_name);
        let mut temp = fs::File::create(&temp_path)
            .map_err(|error| format!("创建临时状态文件失败: {error}"))?;
        temp.write_all(&bytes)
            .and_then(|_| temp.sync_all())
            .map_err(|error| format!("写入状态失败: {error}"))?;
        drop(temp);
        fs::rename(&temp_path, &self.state_file)
            .map_err(|error| format!("替换状态文件失败: {error}"))
    }

    pub fn apply_check(&mut self, req: CheckRequest) -> Result<Delta, String> {
        let user_id = req.user_id.trim();
        if user_id.is_empty() {
            return Err("用户标识不能为空".into());
        }
        if !matches!(req.target_type.as_str(), "file" | "dir")
            || !matches!(req.action.as_str(), "check" | "uncheck_self" | "clear_all")
        {
            return Err("无效的目标类型或操作".into());
        }
        let user_name = req
            .user_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let directory_prefix = format!("{}/", req.path);
        let targets: Vec<_> = self
            .files
            .iter()
            .filter(|file| {
                if req.target_type == "file" {
                    file.path == req.path
                } else {
                    req.path.is_empty() || file.path.starts_with(&directory_prefix)
                }
            })
            .collect();
        if targets.is_empty() && !(req.target_type == "dir" && req.path.is_empty()) {
            return Err("目标文件或目录不存在".into());
        }
        let mut next = self.saved.clone();
        let at = Utc::now();
        let mut changed_files = Vec::new();
        for file in targets {
            let records = next.checks.entry(file.path.clone()).or_default();
            let has_current = records.iter().any(|record| is_current(record, file));
            let has_self = records
                .iter()
                .any(|record| record.user_id == user_id && is_current(record, file));
            let changed = match req.action.as_str() {
                "check" if !has_self && (req.target_type == "file" || !has_current) => {
                    records.retain(|record| record.user_id != user_id);
                    records.push(CheckRecord {
                        user_id: user_id.into(),
                        user_name: user_name.clone(),
                        fingerprint: file.fingerprint.clone(),
                        checked_at: at,
                    });
                    true
                }
                "uncheck_self" => {
                    records
                        .retain(|record| !(record.user_id == user_id && is_current(record, file)));
                    has_self
                }
                "clear_all" => {
                    records.retain(|record| !is_current(record, file));
                    has_current
                }
                _ => false,
            };
            if changed {
                if records.is_empty() {
                    next.checks.remove(&file.path);
                }
                changed_files.push(file_view(file, &next));
            }
        }
        if changed_files.is_empty() {
            return Ok(Delta {
                changed_files,
                summary: self.snapshot().summary,
                event: None,
            });
        }
        let event = AuditEvent {
            user_id: user_id.into(),
            user_name,
            action: req.action,
            target_type: req.target_type,
            path: req.path,
            affected: changed_files.len(),
            at,
        };
        next.add_event(event.clone());
        self.persist(&next)?;
        self.saved = next;
        let delta = Delta {
            changed_files,
            summary: self.snapshot().summary,
            event: Some(event),
        };
        let _ = self.events.send(SseMessage::Delta(delta.clone()));
        Ok(delta)
    }

    pub fn reload(&mut self) -> Result<Snapshot, String> {
        let files = parse_diff(
            &fs::read(&self.diff_file).map_err(|error| format!("读取 diff 失败: {error}"))?,
        )?;
        let mut next = self.saved.clone();
        let at = Utc::now();
        next.add_event(AuditEvent {
            user_id: "system".into(),
            user_name: None,
            action: "reload".into(),
            target_type: "diff".into(),
            path: self.diff_file.display().to_string(),
            affected: files.len(),
            at,
        });
        self.persist(&next)?;
        self.files = files;
        self.saved = next;
        self.loaded_at = at;
        let _ = self.events.send(SseMessage::FullReload);
        Ok(self.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture {
        dir: PathBuf,
        state: AppState,
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "difftick-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            let diff = dir.join("sample.diff");
            fs::write(
                &diff,
                concat!(
                    "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
                    "diff --git a/src/b.rs b/src/b.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/b.rs\n@@ -0,0 +1 @@\n+added\n",
                    "diff --git a/src2/c.rs b/src2/c.rs\n--- a/src2/c.rs\n+++ b/src2/c.rs\n@@ -1 +1 @@\n-old\n+new\n",
                ),
            )
            .unwrap();
            let state =
                AppState::load(diff, dir.join("sample.diff.state.json"), "Test".into()).unwrap();
            Self { dir, state }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    fn request(user: &str, target: &str, path: &str, action: &str) -> CheckRequest {
        CheckRequest {
            user_id: user.into(),
            user_name: Some(" Collaborator ".into()),
            target_type: target.into(),
            path: path.into(),
            action: action.into(),
        }
    }

    #[test]
    fn file_checks_are_idempotent_and_only_remove_current_records() {
        let mut fixture = Fixture::new();
        let state = &mut fixture.state;
        let mut receiver = state.events.subscribe();
        assert!(state
            .apply_check(request(" ", "file", "src/a.rs", "check"))
            .is_err());
        assert_eq!(
            state
                .apply_check(request(" alice ", "file", "src/a.rs", "check"))
                .unwrap()
                .changed_files
                .len(),
            1
        );
        assert!(matches!(receiver.try_recv().unwrap(), SseMessage::Delta(_)));
        assert!(state
            .apply_check(request("alice", "file", "src/a.rs", "check"))
            .unwrap()
            .event
            .is_none());
        state
            .apply_check(request("bob", "file", "src/a.rs", "check"))
            .unwrap();
        let result = state
            .apply_check(request("alice", "file", "src/a.rs", "uncheck_self"))
            .unwrap();
        assert_eq!(result.changed_files[0].checkers.len(), 1);
        assert_eq!(result.changed_files[0].checkers[0].user_id, "bob");
        let result = state
            .apply_check(request("alice", "file", "src/a.rs", "clear_all"))
            .unwrap();
        assert_eq!(result.changed_files[0].check_state, "unchecked");
    }

    #[test]
    fn directory_check_preserves_colleagues_and_respects_boundaries() {
        let mut fixture = Fixture::new();
        let state = &mut fixture.state;
        state
            .apply_check(request("bob", "file", "src/a.rs", "check"))
            .unwrap();
        let delta = state
            .apply_check(request("alice", "dir", "src", "check"))
            .unwrap();
        assert_eq!(delta.changed_files.len(), 1);
        assert_eq!(delta.changed_files[0].file.path, "src/b.rs");
        let snapshot = state.snapshot();
        assert_eq!(snapshot.files[0].checkers[0].user_id, "bob");
        assert_eq!(snapshot.files[0].checkers.len(), 1);
        assert_eq!(snapshot.files[2].check_state, "unchecked");
        state
            .apply_check(request("alice", "dir", "", "check"))
            .unwrap();
        assert_eq!(state.snapshot().summary.checked, 3);
        state
            .apply_check(request("alice", "dir", "", "uncheck_self"))
            .unwrap();
        assert_eq!(state.snapshot().summary.checked, 1);
        state
            .apply_check(request("alice", "dir", "src", "clear_all"))
            .unwrap();
        assert_eq!(state.snapshot().summary.checked, 0);
    }

    #[test]
    fn reload_marks_changed_content_stale_and_recheck_replaces_own_history() {
        let mut fixture = Fixture::new();
        let state = &mut fixture.state;
        state
            .apply_check(request("alice", "file", "src/a.rs", "check"))
            .unwrap();
        state
            .apply_check(request("bob", "file", "src/a.rs", "check"))
            .unwrap();
        fs::write(
            &state.diff_file,
            "--- before/src/a.rs\t2020\n+++ after/src/a.rs\t2026\n@@ -1 +1 @@\n-old\n+new\n",
        )
        .unwrap();
        let snapshot = state.reload().unwrap();
        assert_eq!(snapshot.summary.checked, 1);
        assert_eq!(snapshot.summary.by_user.len(), 2);
        assert!(snapshot
            .summary
            .by_user
            .iter()
            .all(|user| user.file_count == 1));
        fs::write(
            &state.diff_file,
            "--- before/src/a.rs\n+++ after/src/a.rs\n@@ -1 +1 @@\n-old\n+changed\n",
        )
        .unwrap();
        let mut receiver = state.events.subscribe();
        let snapshot = state.reload().unwrap();
        assert_eq!(snapshot.summary.stale, 1);
        assert!(snapshot.summary.by_user.is_empty());
        assert_eq!(snapshot.files[0].stale_checkers.len(), 2);
        assert!(matches!(
            receiver.try_recv().unwrap(),
            SseMessage::FullReload
        ));
        state
            .apply_check(request("alice", "dir", "src", "check"))
            .unwrap();
        assert_eq!(state.saved.checks["src/a.rs"].len(), 2);
        state
            .apply_check(request("alice", "file", "src/a.rs", "clear_all"))
            .unwrap();
        let snapshot = state.snapshot();
        assert_eq!(snapshot.files[0].check_state, "stale");
        assert_eq!(snapshot.files[0].stale_checkers[0].user_id, "bob");
    }

    #[test]
    fn mixed_encoding_load_and_reload_marks_changed_gbk_content_stale() {
        let mut fixture = Fixture::new();
        let mut input = [
            b"diff --git a/\xD6\xD0\xCE\xC4.txt b/\xD6\xD0\xCE\xC4.txt\n".as_slice(),
            b"--- a/\xD6\xD0\xCE\xC4.txt\n+++ b/\xD6\xD0\xCE\xC4.txt\n@@ -1,2 +1,2 @@\n",
            "-旧\n".as_bytes(),
            b"-\xBE\xC9\n",
            "+新\n".as_bytes(),
            b"+\xD0\xC2\n",
        ]
        .concat();
        let state = &mut fixture.state;
        fs::write(&state.diff_file, &input).unwrap();
        *state = AppState::load(
            state.diff_file.clone(),
            state.state_file.clone(),
            "Mixed encodings".into(),
        )
        .unwrap();
        let snapshot = state.snapshot();
        assert_eq!(snapshot.files[0].file.path, "中文.txt");
        assert_eq!(snapshot.files[0].check_state, "unchecked");
        let fingerprint = snapshot.files[0].file.fingerprint.clone();
        state
            .apply_check(request("alice", "file", "中文.txt", "check"))
            .unwrap();
        assert_eq!(state.snapshot().files[0].check_state, "checked");
        let index = input
            .windows(2)
            .position(|part| part == b"\xD0\xC2")
            .unwrap();
        input[index + 1] = 0xC3;
        fs::write(&state.diff_file, input).unwrap();
        let snapshot = state.reload().unwrap();
        assert_ne!(snapshot.files[0].file.fingerprint, fingerprint);
        assert_eq!(snapshot.files[0].check_state, "stale");
        assert_eq!(snapshot.summary.stale, 1);
        assert_eq!(snapshot.summary.checked, 0);
        assert!(snapshot.files[0].checkers.is_empty());
        assert_eq!(snapshot.files[0].stale_checkers[0].fingerprint, fingerprint);
        assert_eq!(snapshot.files[0].stale_checkers[0].user_id, "alice");
    }

    #[test]
    fn atomic_state_recovers_and_failed_persistence_does_not_commit() {
        let mut fixture = Fixture::new();
        let state = &mut fixture.state;
        state
            .apply_check(request("alice", "file", "src/a.rs", "check"))
            .unwrap();
        assert!(!fixture.dir.join("sample.diff.state.json.tmp").exists());
        let restored = AppState::load(
            state.diff_file.clone(),
            state.state_file.clone(),
            "Restored".into(),
        )
        .unwrap();
        assert_eq!(restored.snapshot().files[0].checkers[0].user_id, "alice");
        assert_eq!(restored.snapshot().files[0].check_state, "checked");
        assert_eq!(
            restored.snapshot().files[0].checkers[0]
                .user_name
                .as_deref(),
            Some("Collaborator")
        );
        assert_eq!(
            restored.snapshot().files[0].checkers[0].fingerprint,
            state.snapshot().files[0].file.fingerprint
        );
        assert_eq!(restored.snapshot().recent_events.len(), 1);
        let mut receiver = state.events.subscribe();
        let original_path = state.state_file.clone();
        state.state_file = fixture.dir.join("missing/state.json");
        assert!(state
            .apply_check(request("bob", "file", "src/b.rs", "check"))
            .is_err());
        assert_eq!(state.snapshot().summary.checked, 1);
        assert_eq!(state.snapshot().recent_events.len(), 1);
        assert!(receiver.try_recv().is_err());
        state.state_file = original_path;
        for _ in 0..105 {
            state.reload().unwrap();
        }
        assert_eq!(state.snapshot().recent_events.len(), 100);
    }
}
