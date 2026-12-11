use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct DiffFile {
    pub path: String,
    pub status: char,
    pub fingerprint: String,
}

#[derive(Default)]
struct Section {
    path: String,
    status: char,
    git: bool,
    before: Option<String>,
    body: Vec<String>,
    hunks: usize,
    added: bool,
    deleted: bool,
}

pub fn parse_diff(input: &str) -> Result<Vec<DiffFile>, String> {
    let mut files = BTreeMap::new();
    let mut current: Option<Section> = None;
    let mut remaining = (0usize, 0usize);
    let mut roots = Vec::new();
    let mut only_in = Vec::new();
    for line in input.lines() {
        // Hunk contents take precedence over file headers.
        if remaining.0 > 0 || remaining.1 > 0 {
            if let Some(prefix @ (b' ' | b'-' | b'+' | b'\\')) = line.as_bytes().first() {
                if *prefix == b' ' || *prefix == b'-' {
                    remaining.0 = remaining.0.saturating_sub(1);
                }
                if *prefix == b' ' || *prefix == b'+' {
                    remaining.1 = remaining.1.saturating_sub(1);
                }
                if let Some(section) = &mut current {
                    section.body.push(line.into());
                }
                continue;
            }
        }
        if let Some(header) = line.strip_prefix("diff --git ") {
            finish(&mut current, &mut files);
            let (before, after) = git_paths(header)?;
            current = Some(Section {
                path: git_path(if after == "/dev/null" {
                    &before
                } else {
                    &after
                }),
                status: pair_status(&before, &after),
                git: true,
                ..Section::default()
            });
            remaining = (0, 0);
        } else if line.starts_with("diff ") {
            finish(&mut current, &mut files);
            remaining = (0, 0);
        } else if let Some(raw) = line.strip_prefix("--- ") {
            if !current
                .as_ref()
                .is_some_and(|s| s.git && s.before.is_none())
            {
                finish(&mut current, &mut files);
                current = Some(Section {
                    status: 'M',
                    ..Section::default()
                });
            }
            current.as_mut().unwrap().before = Some(header_path(raw)?);
            remaining = (0, 0);
        } else if let Some(raw) = line.strip_prefix("+++ ") {
            if let Some(section) = &mut current {
                if let Some(before) = &section.before {
                    let after = header_path(raw)?;
                    if before == "/dev/null" {
                        section.status = 'A';
                    } else if after == "/dev/null" {
                        section.status = 'D';
                    }
                    section.path = if section.git {
                        git_path(if after == "/dev/null" { before } else { &after })
                    } else {
                        relative_pair(before, &after, &mut roots)
                    };
                }
            }
        } else if let Some((before, after)) = binary_paths(line) {
            let before = decode_path(before)?;
            let after = decode_path(after)?;
            if current.as_ref().is_some_and(|section| {
                section.git
                    && (section.path == git_path(&before) || section.path == git_path(&after))
            }) {
                let section = current.as_mut().unwrap();
                if before == "/dev/null" {
                    section.status = 'A';
                } else if after == "/dev/null" {
                    section.status = 'D';
                }
                section.body.push("binary".into());
            } else {
                finish(&mut current, &mut files);
                current = Some(Section {
                    path: relative_pair(&before, &after, &mut roots),
                    status: pair_status(&before, &after),
                    body: vec!["binary".into()],
                    ..Section::default()
                });
                finish(&mut current, &mut files);
            }
        } else if let Some(raw) = line.strip_prefix("Only in ") {
            finish(&mut current, &mut files);
            if let Some((dir, name)) = raw.split_once(": ") {
                only_in.push((decode_path(dir)?, decode_path(name)?));
            }
        } else if let Some(section) = &mut current {
            if let Some((before, after)) = hunk_ranges(line) {
                section.hunks += 1;
                section.added = before == (0, 0);
                section.deleted = after == (0, 0);
                remaining = (before.1, after.1);
                section.body.push(line.into());
            } else if line.starts_with('\\') && section.hunks > 0 {
                section.body.push(line.into());
            } else if section.git {
                if line.starts_with("new file mode ") || line.starts_with("copy to ") {
                    section.status = 'A';
                } else if line.starts_with("deleted file mode ") {
                    section.status = 'D';
                } else if line.starts_with("rename to ") {
                    section.status = 'M';
                }
                if let Some(raw) = line
                    .strip_prefix("rename to ")
                    .or_else(|| line.strip_prefix("copy to "))
                {
                    section.path = decode_path(raw)?;
                } else if line == "GIT binary patch" {
                    section.body.push("binary".into());
                }
            }
        }
    }
    finish(&mut current, &mut files);
    // Directory-only entries can precede the paired headers that identify roots.
    for (dir, name) in only_in {
        let path = format!("{}/{name}", dir.trim_end_matches('/'));
        let mut section = Section {
            path: path.clone(),
            status: 'M',
            body: vec!["only-in".into()],
            ..Section::default()
        };
        for (before, after) in &roots {
            if let Some(relative) = path.strip_prefix(&format!("{after}/")) {
                section.path = relative.into();
                section.status = 'A';
                break;
            }
            if let Some(relative) = path.strip_prefix(&format!("{before}/")) {
                section.path = relative.into();
                section.status = 'D';
                break;
            }
        }
        finish(&mut Some(section), &mut files);
    }
    if files.is_empty() && !input.trim().is_empty() {
        return Err("未识别到有效的 unified diff 或 git diff 内容".into());
    }
    Ok(files.into_values().collect())
}

fn finish(current: &mut Option<Section>, files: &mut BTreeMap<String, DiffFile>) {
    let Some(mut section) = current.take().filter(|section| !section.path.is_empty()) else {
        return;
    };
    if !section.git && section.status == 'M' && section.hunks == 1 {
        if section.added {
            section.status = 'A';
        } else if section.deleted {
            section.status = 'D';
        }
    }
    if section.body.is_empty() {
        section.body.push("empty".into());
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in std::iter::once(section.status as u8).chain(
        section
            .body
            .iter()
            .flat_map(|line| line.bytes().chain(std::iter::once(b'\n'))),
    ) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    files.insert(
        section.path.clone(),
        DiffFile {
            path: section.path,
            status: section.status,
            fingerprint: format!("{hash:016x}"),
        },
    );
}

fn pair_status(before: &str, after: &str) -> char {
    if before == "/dev/null" {
        'A'
    } else if after == "/dev/null" {
        'D'
    } else {
        'M'
    }
}

fn relative_pair(before: &str, after: &str, roots: &mut Vec<(String, String)>) -> String {
    if before == "/dev/null" {
        return after.into();
    }
    if after == "/dev/null" {
        return before.into();
    }
    let left: Vec<_> = before.split('/').collect();
    let right: Vec<_> = after.split('/').collect();
    let common = left
        .iter()
        .rev()
        .zip(right.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return after.into();
    }
    let before_root = left[..left.len() - common].join("/");
    let after_root = right[..right.len() - common].join("/");
    if !before_root.is_empty() && !after_root.is_empty() {
        roots.push((before_root, after_root));
    }
    right[right.len() - common..].join("/")
}

fn hunk_ranges(line: &str) -> Option<((usize, usize), (usize, usize))> {
    fn range(raw: &str) -> Option<(usize, usize)> {
        let (start, count) = raw.split_once(',').unwrap_or((raw, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    }
    let mut parts = line.split_whitespace();
    if parts.next()? != "@@" {
        return None;
    }
    let before = range(parts.next()?.strip_prefix('-')?)?;
    let after = range(parts.next()?.strip_prefix('+')?)?;
    if parts.next()? != "@@" {
        return None;
    }
    Some((before, after))
}

fn binary_paths(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix("Binary files ")?
        .strip_suffix(" differ")?
        .split_once(" and ")
}

fn header_path(raw: &str) -> Result<String, String> {
    decode_path(raw.split('\t').next().unwrap_or(raw))
}

fn git_path(path: &str) -> String {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .trim_start_matches("./")
        .into()
}

fn git_paths(raw: &str) -> Result<(String, String), String> {
    let split = if raw.starts_with('"') {
        let mut escaped = false;
        raw.char_indices().skip(1).find_map(|(index, ch)| {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(index + 1);
            }
            None
        })
    } else {
        raw.find(" b/")
            .or_else(|| raw.find(" \""))
            .or_else(|| raw.find(' '))
    }
    .ok_or("无效的 diff 文件头")?;
    Ok((
        decode_path(&raw[..split])?,
        decode_path(raw[split..].trim_start())?,
    ))
}

fn decode_path(raw: &str) -> Result<String, String> {
    let decoded = if raw.starts_with('"') {
        let inner = raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .ok_or("路径缺少结束双引号")?;
        let bytes = inner.as_bytes();
        let mut output = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            index += 1;
            if byte != b'\\' {
                output.push(byte);
                continue;
            }
            let escaped = *bytes.get(index).ok_or("路径转义不完整")?;
            index += 1;
            match escaped {
                b'\\' | b'"' => output.push(escaped),
                b't' => output.push(b'\t'),
                b'n' => output.push(b'\n'),
                b'r' => output.push(b'\r'),
                b'a' => output.push(7),
                b'b' => output.push(8),
                b'f' => output.push(12),
                b'v' => output.push(11),
                b'0'..=b'7' => {
                    let mut value = (escaped - b'0') as u16;
                    for _ in 0..2 {
                        let next = *bytes.get(index).ok_or("八进制转义需要三位数字")?;
                        if !(b'0'..=b'7').contains(&next) {
                            return Err("无效的八进制路径转义".into());
                        }
                        value = value * 8 + (next - b'0') as u16;
                        index += 1;
                    }
                    output.push(u8::try_from(value).map_err(|_| "八进制路径字节超出范围")?);
                }
                _ => return Err("不支持的路径转义".into()),
            }
        }
        String::from_utf8(output).map_err(|error| format!("路径不是 UTF-8: {error}"))?
    } else {
        raw.to_owned()
    };
    let path = decoded.trim_start_matches("./");
    if path.is_empty() {
        return Err("文件路径不能为空".into());
    }
    Ok(path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_changes_and_destination_paths() {
        let files = parse_diff(concat!(
            "diff --git a/added b/added\nnew file mode 100644\n--- /dev/null\n+++ b/added\n@@ -0,0 +1 @@\n+new\n",
            "diff --git a/deleted b/deleted\ndeleted file mode 100644\n--- a/deleted\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n",
            "diff --git a/from b/moved\nrename from from\nrename to moved\n",
            "diff --git a/source b/copied\ncopy from source\ncopy to copied\n",
            "diff --git a/changed b/changed\nindex abc..def 100644\n--- a/changed\n+++ b/changed\n@@ -1 +1 @@\n-old\n+new\n",
            "diff --git a/empty b/empty\nnew file mode 100644\n",
        )).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.status))
                .collect::<Vec<_>>(),
            vec![
                ("added", 'A'),
                ("changed", 'M'),
                ("copied", 'A'),
                ("deleted", 'D'),
                ("empty", 'A'),
                ("moved", 'M')
            ]
        );
        assert!(files.iter().all(|f| f.fingerprint.len() == 16
            && f.fingerprint
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))));
    }

    #[test]
    fn decodes_c_quoted_utf8_and_paths_with_spaces() {
        let files = parse_diff(concat!(
            "diff --git \"a/\\344\\270\\255\\346\\226\\207\\\\\\\".txt\" \"b/\\344\\270\\255\\346\\226\\207\\\\\\\".txt\"\n",
            "diff --git a/a file b/a file\n--- a/a file\n+++ b/a file\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/./src/a b/./src/a\n",
        )).unwrap();
        assert_eq!(files[0].path, "a file");
        assert_eq!(files[1].path, "src/a");
        assert_eq!(files[2].path, "中文\\\".txt");
        assert_eq!(decode_path(r#""./a\tb\n.txt""#).unwrap(), "a\tb\n.txt");
        assert!(decode_path(r#""bad\777""#).is_err());
        assert!(decode_path(r#""bad\12""#).is_err());
    }

    #[test]
    fn parses_recursive_new_files_and_deletions() {
        let files = parse_diff(concat!(
            "diff -ruN dir_a/sub/a.rs dir_b/sub/a.rs\n--- dir_a/sub/a.rs\t2020-01-01\n+++ dir_b/sub/a.rs\t2026-01-01\n@@ -0,0 +1 @@\n+added\n",
            "diff -ruN dir_a/sub/b.rs dir_b/sub/b.rs\n--- dir_a/sub/b.rs\t2020\n+++ dir_b/sub/b.rs\t2026\n@@ -1 +0,0 @@\n-removed\n",
            "diff -ruN dir_a/sub/c.rs dir_b/sub/c.rs\n--- dir_a/sub/c.rs\n+++ dir_b/sub/c.rs\n@@ -1 +1 @@\n-a\n+b\n@@ -3 +3 @@\n-c\n+d\n",
        )).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.status))
                .collect::<Vec<_>>(),
            vec![("sub/a.rs", 'A'), ("sub/b.rs", 'D'), ("sub/c.rs", 'M')]
        );
    }

    #[test]
    fn resolves_recursive_only_in_entries_after_learning_roots() {
        let files = parse_diff(concat!(
            "Only in ./new_dir/sub: added.txt\nOnly in old_dir: gone.txt\nOnly in other: unknown.txt\n",
            "diff -ru old_dir/sub/a.rs new_dir/sub/a.rs\n--- old_dir/sub/a.rs\n+++ new_dir/sub/a.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "Binary files old_dir/sub/data.bin and new_dir/sub/data.bin differ\n",
        )).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.status))
                .collect::<Vec<_>>(),
            vec![
                ("gone.txt", 'D'),
                ("other/unknown.txt", 'M'),
                ("sub/a.rs", 'M'),
                ("sub/added.txt", 'A'),
                ("sub/data.bin", 'M')
            ]
        );
    }

    #[test]
    fn parses_single_file_headers_and_null_paths() {
        let files =
            parse_diff("--- ./foo.txt\t2020\n+++ ./bar.txt\t2026\n@@ -1 +1 @@\n-old\n+new\n")
                .unwrap();
        assert_eq!((files[0].path.as_str(), files[0].status), ("bar.txt", 'M'));
        let files = parse_diff("--- /dev/null\n+++ ./new.txt\n@@ -0,0 +1 @@\n+new\n--- ./gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n").unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.status))
                .collect::<Vec<_>>(),
            vec![("gone.txt", 'D'), ("new.txt", 'A')]
        );
    }

    #[test]
    fn hunk_counts_keep_header_like_content_inside_the_file() {
        let files = parse_diff(concat!(
            "--- before/a\n+++ after/a\n@@ -1,3 +1,3 @@ heading\n--- removed heading\n+++ added heading\n context\n-last\n+next\n\\ No newline at end of file\n",
            "--- before/b\n+++ after/b\n@@ -1 +1 @@\n--- another heading\n+++ another heading\n",
        )).unwrap();
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        let changed = parse_diff("--- before/a\n+++ after/a\n@@ -1,3 +1,3 @@ heading\n--- changed heading\n+++ added heading\n context\n-last\n+next\n\\ No newline at end of file\n").unwrap();
        assert_ne!(files[0].fingerprint, changed[0].fingerprint);
    }

    #[test]
    fn binary_sections_and_standalone_lines_use_normalized_paths() {
        let files = parse_diff(concat!(
            "diff --git a/data b/data\nBinary files a/data and b/data differ\n",
            "diff --git a/patch b/patch\nGIT binary patch\nliteral 3\nencoded\n",
            "Binary files /dev/null and added differ\n",
            "Binary files gone and /dev/null differ\n",
        ))
        .unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.status))
                .collect::<Vec<_>>(),
            vec![("added", 'A'), ("data", 'M'), ("gone", 'D'), ("patch", 'M')]
        );
    }

    #[test]
    fn fingerprints_ignore_metadata_and_roots_but_track_status_and_body() {
        let git = "diff --git a/sub/a b/sub/a\nindex aaa..bbb 100644\n--- a/sub/a\n+++ b/sub/a\n@@ -1 +1 @@\n-old\n+new\n";
        let plain = "diff -ru before/sub/a after/sub/a\n--- before/sub/a\t2020\n+++ after/sub/a\t2026\n@@ -1 +1 @@\n-old\n+new\n";
        let expected = parse_diff(git).unwrap()[0].fingerprint.clone();
        for input in [
            git.replace("aaa..bbb", "ccc..ddd"),
            plain.into(),
            plain
                .replace("before/", "first/")
                .replace("after/", "second/")
                .replace("2026", "2030"),
        ] {
            assert_eq!(parse_diff(&input).unwrap()[0].fingerprint, expected);
        }
        assert_ne!(
            parse_diff(&git.replace("+new", "+changed")).unwrap()[0].fingerprint,
            expected
        );
        let empty = parse_diff("diff --git a/a b/a\n").unwrap();
        let added = parse_diff("diff --git a/a b/a\nnew file mode 100644\n").unwrap();
        assert_ne!(empty[0].fingerprint, added[0].fingerprint);
    }

    #[test]
    fn sorts_deduplicates_and_rejects_non_diff_input() {
        let files = parse_diff(
            "diff --git a/z b/z\ndiff --git a/a b/a\ndiff --git a/z b/z\nnew file mode 100644\n",
        )
        .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "a");
        assert_eq!(files[1].status, 'A');
        assert!(parse_diff("").unwrap().is_empty());
        assert!(parse_diff(" \n\t").unwrap().is_empty());
        for input in ["hello world", "--- incomplete", "diff -u foo bar\n"] {
            assert_eq!(
                parse_diff(input).unwrap_err(),
                "未识别到有效的 unified diff 或 git diff 内容"
            );
        }
    }
}
