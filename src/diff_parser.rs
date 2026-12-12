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
    body: Vec<Vec<u8>>,
    hunks: usize,
    added: bool,
    deleted: bool,
}

pub fn parse_diff(input: &[u8]) -> Result<Vec<DiffFile>, String> {
    let input = input.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(input);
    let mut files = BTreeMap::new();
    let mut current: Option<Section> = None;
    let mut remaining = (0usize, 0usize);
    let mut roots = Vec::new();
    let mut only_in = Vec::new();
    for line in input.split_inclusive(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // Hunk contents take precedence over file headers.
        if remaining.0 > 0 || remaining.1 > 0 {
            if let Some(prefix @ (b' ' | b'-' | b'+' | b'\\')) = line.first() {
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
        if let Some(header) = line.strip_prefix(b"diff --git ") {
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
        } else if line.starts_with(b"diff ") {
            finish(&mut current, &mut files);
            remaining = (0, 0);
        } else if let Some(raw) = line.strip_prefix(b"--- ") {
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
        } else if let Some(raw) = line.strip_prefix(b"+++ ") {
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
                section.body.push(b"binary".to_vec());
            } else {
                finish(&mut current, &mut files);
                current = Some(Section {
                    path: relative_pair(&before, &after, &mut roots),
                    status: pair_status(&before, &after),
                    body: vec![b"binary".to_vec()],
                    ..Section::default()
                });
                finish(&mut current, &mut files);
            }
        } else if let Some(raw) = line.strip_prefix(b"Only in ") {
            finish(&mut current, &mut files);
            if let Some(split) = raw.windows(2).position(|part| part == b": ") {
                only_in.push((decode_path(&raw[..split])?, decode_path(&raw[split + 2..])?));
            }
        } else if let Some(section) = &mut current {
            if let Some((before, after)) = hunk_ranges(line) {
                section.hunks += 1;
                section.added = before == (0, 0);
                section.deleted = after == (0, 0);
                remaining = (before.1, after.1);
                section.body.push(line.into());
            } else if line.starts_with(b"\\") && section.hunks > 0 {
                section.body.push(line.into());
            } else if section.git {
                if line.starts_with(b"new file mode ") || line.starts_with(b"copy to ") {
                    section.status = 'A';
                } else if line.starts_with(b"deleted file mode ") {
                    section.status = 'D';
                } else if line.starts_with(b"rename to ") {
                    section.status = 'M';
                }
                if let Some(raw) = line
                    .strip_prefix(b"rename to ")
                    .or_else(|| line.strip_prefix(b"copy to "))
                {
                    section.path = decode_path(raw)?;
                } else if line == b"GIT binary patch" {
                    section.body.push(b"binary".to_vec());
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
            body: vec![b"only-in".to_vec()],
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
    if files.is_empty() && !input.iter().all(|byte| byte.is_ascii_whitespace()) {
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
        section.body.push(b"empty".to_vec());
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in std::iter::once(section.status as u8).chain(
        section
            .body
            .iter()
            .flat_map(|line| line.iter().copied().chain(std::iter::once(b'\n'))),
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

fn hunk_ranges(line: &[u8]) -> Option<((usize, usize), (usize, usize))> {
    fn range(raw: &[u8]) -> Option<(usize, usize)> {
        let raw = std::str::from_utf8(raw).ok()?;
        let (start, count) = raw.split_once(',').unwrap_or((raw, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    }
    let mut parts = line
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|part| !part.is_empty());
    if parts.next()? != b"@@" {
        return None;
    }
    let before = range(parts.next()?.strip_prefix(b"-")?)?;
    let after = range(parts.next()?.strip_prefix(b"+")?)?;
    if parts.next()? != b"@@" {
        return None;
    }
    Some((before, after))
}

fn binary_paths(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let raw = line
        .strip_prefix(b"Binary files ")?
        .strip_suffix(b" differ")?;
    let split = raw.windows(5).position(|part| part == b" and ")?;
    Some((&raw[..split], &raw[split + 5..]))
}

fn header_path(raw: &[u8]) -> Result<String, String> {
    decode_path(raw.split(|&byte| byte == b'\t').next().unwrap_or(raw))
}

fn git_path(path: &str) -> String {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .trim_start_matches("./")
        .into()
}

fn git_paths(raw: &[u8]) -> Result<(String, String), String> {
    let split = if raw.starts_with(b"\"") {
        let mut escaped = false;
        raw.iter().enumerate().skip(1).find_map(|(index, &byte)| {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                return Some(index + 1);
            }
            None
        })
    } else {
        raw.windows(3)
            .position(|part| part == b" b/")
            .or_else(|| raw.windows(2).position(|part| part == b" \""))
            .or_else(|| raw.iter().position(|&byte| byte == b' '))
    }
    .ok_or("无效的 diff 文件头")?;
    Ok((
        decode_path(&raw[..split])?,
        decode_path(raw[split..].trim_ascii_start())?,
    ))
}

fn decode_path(raw: &[u8]) -> Result<String, String> {
    let decoded = if raw.starts_with(b"\"") {
        let bytes = raw
            .strip_prefix(b"\"")
            .and_then(|s| s.strip_suffix(b"\""))
            .ok_or("路径缺少结束双引号")?;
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
        decode_path_bytes(&output)
    } else {
        decode_path_bytes(raw)
    };
    let path = decoded.trim_start_matches("./");
    if path.is_empty() {
        return Err("文件路径不能为空".into());
    }
    Ok(path.to_owned())
}

fn decode_path_bytes(bytes: &[u8]) -> String {
    if let Ok(path) = std::str::from_utf8(bytes) {
        return path.to_owned();
    }
    bytes
        .split(|&byte| byte == b'/')
        .map(|segment| {
            if let Ok(path) = std::str::from_utf8(segment) {
                return path.to_owned();
            }
            if let Some(path) =
                encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(segment)
            {
                return path.into_owned();
            }
            let mut output = String::new();
            let mut remaining = segment;
            while let Err(error) = std::str::from_utf8(remaining) {
                let valid = error.valid_up_to();
                output.push_str(std::str::from_utf8(&remaining[..valid]).unwrap());
                let end = valid + error.error_len().unwrap_or(remaining.len() - valid);
                for byte in &remaining[valid..end] {
                    output.push_str(&format!("\\x{byte:02X}"));
                }
                remaining = &remaining[end..];
            }
            output.push_str(std::str::from_utf8(remaining).unwrap());
            output
        })
        .collect::<Vec<_>>()
        .join("/")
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
        ).as_bytes()).unwrap();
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
        ).as_bytes()).unwrap();
        assert_eq!(files[0].path, "a file");
        assert_eq!(files[1].path, "src/a");
        assert_eq!(files[2].path, "中文\\\".txt");
        assert_eq!(decode_path(br#""./a\tb\n.txt""#).unwrap(), "a\tb\n.txt");
        assert!(decode_path(br#""bad\777""#).is_err());
        assert!(decode_path(br#""bad\12""#).is_err());
        for (raw, error) in [
            (b"\"unfinished".as_slice(), "路径缺少结束双引号"),
            (b"\"bad\\\"".as_slice(), "路径转义不完整"),
            (br#""bad\12x""#.as_slice(), "无效的八进制路径转义"),
            (br#""bad\q""#.as_slice(), "不支持的路径转义"),
            (b"./".as_slice(), "文件路径不能为空"),
        ] {
            assert_eq!(decode_path(raw).unwrap_err(), error);
        }
    }

    #[test]
    fn parses_recursive_new_files_and_deletions() {
        let files = parse_diff(concat!(
            "diff -ruN dir_a/sub/a.rs dir_b/sub/a.rs\n--- dir_a/sub/a.rs\t2020-01-01\n+++ dir_b/sub/a.rs\t2026-01-01\n@@ -0,0 +1 @@\n+added\n",
            "diff -ruN dir_a/sub/b.rs dir_b/sub/b.rs\n--- dir_a/sub/b.rs\t2020\n+++ dir_b/sub/b.rs\t2026\n@@ -1 +0,0 @@\n-removed\n",
            "diff -ruN dir_a/sub/c.rs dir_b/sub/c.rs\n--- dir_a/sub/c.rs\n+++ dir_b/sub/c.rs\n@@ -1 +1 @@\n-a\n+b\n@@ -3 +3 @@\n-c\n+d\n",
        ).as_bytes()).unwrap();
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
        ).as_bytes()).unwrap();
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
            parse_diff(b"--- ./foo.txt\t2020\n+++ ./bar.txt\t2026\n@@ -1 +1 @@\n-old\n+new\n")
                .unwrap();
        assert_eq!((files[0].path.as_str(), files[0].status), ("bar.txt", 'M'));
        let files = parse_diff(b"--- /dev/null\n+++ ./new.txt\n@@ -0,0 +1 @@\n+new\n--- ./gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n").unwrap();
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
        ).as_bytes()).unwrap();
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        let changed = parse_diff(b"--- before/a\n+++ after/a\n@@ -1,3 +1,3 @@ heading\n--- changed heading\n+++ added heading\n context\n-last\n+next\n\\ No newline at end of file\n").unwrap();
        assert_ne!(files[0].fingerprint, changed[0].fingerprint);
    }

    #[test]
    fn binary_sections_and_standalone_lines_use_normalized_paths() {
        let files = parse_diff(
            concat!(
                "diff --git a/data b/data\nBinary files a/data and b/data differ\n",
                "diff --git a/patch b/patch\nGIT binary patch\nliteral 3\nencoded\n",
                "Binary files /dev/null and added differ\n",
                "Binary files gone and /dev/null differ\n",
            )
            .as_bytes(),
        )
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
        let expected = parse_diff(git.as_bytes()).unwrap()[0].fingerprint.clone();
        assert_eq!(expected, "ed771334a00642bb");
        for input in [
            git.replace("aaa..bbb", "ccc..ddd"),
            plain.into(),
            plain
                .replace("before/", "first/")
                .replace("after/", "second/")
                .replace("2026", "2030"),
        ] {
            assert_eq!(
                parse_diff(input.as_bytes()).unwrap()[0].fingerprint,
                expected
            );
        }
        assert_ne!(
            parse_diff(git.replace("+new", "+changed").as_bytes()).unwrap()[0].fingerprint,
            expected
        );
        let empty = parse_diff(b"diff --git a/a b/a\n").unwrap();
        let added = parse_diff(b"diff --git a/a b/a\nnew file mode 100644\n").unwrap();
        assert_ne!(empty[0].fingerprint, added[0].fingerprint);
    }

    #[test]
    fn parses_mixed_encoding_bodies_and_fingerprints_raw_bytes() {
        let mut input = [
            "--- before/utf8\n+++ after/utf8\n@@ -1 +1 @@ 中文\n-旧\n+新\n".as_bytes(),
            b"--- before/gbk\n+++ after/gbk\n@@ -1 +1 @@\n-\xBE\xC9\n+\xD0\xC2\n",
            b"--- before/mixed\n+++ after/mixed\n@@ -1,2 +1,2 @@ \xD6\xD0\xCE\xC4\n",
            "-旧 ".as_bytes(),
            b"\xBE\xC9\n-",
            "UTF-8 旧\n+新 ".as_bytes(),
            b"\xD0\xC2\n+",
            "UTF-8 新\n".as_bytes(),
        ]
        .concat();
        let files = parse_diff(&input).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.status))
                .collect::<Vec<_>>(),
            vec![("gbk", 'M'), ("mixed", 'M'), ("utf8", 'M')]
        );
        assert_eq!(files[2].fingerprint, "5b5c4685ddd8dc1c");
        let index = input
            .windows(2)
            .rposition(|part| part == b"\xD0\xC2")
            .unwrap();
        input[index + 1] = 0xC3;
        let changed = parse_diff(&input).unwrap();
        assert_eq!(files[0].fingerprint, changed[0].fingerprint);
        assert_ne!(files[1].fingerprint, changed[1].fingerprint);
        assert_eq!(files[2].fingerprint, changed[2].fingerprint);
    }

    #[test]
    fn decodes_raw_quoted_gbk_and_mixed_directory_paths() {
        let input = [
            b"diff --git a/raw/\xD6\xD0\xCE\xC4.txt b/raw/\xD6\xD0\xCE\xC4.txt\n".as_slice(),
            b"--- a/raw/\xD6\xD0\xCE\xC4.txt\t2020\n+++ b/raw/\xD6\xD0\xCE\xC4.txt\t2026\n",
            b"diff --git \"a/quoted/\\326\\320\\316\\304.txt\" \"b/quoted/\\326\\320\\316\\304.txt\"\n",
            "diff --git a/目录/".as_bytes(),
            b"\xD6\xD0\xCE\xC4.txt b/",
            "目录/".as_bytes(),
            b"\xD6\xD0\xCE\xC4.txt\n",
        ]
        .concat();
        let files = parse_diff(&input).unwrap();
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["quoted/中文.txt", "raw/中文.txt", "目录/中文.txt"]
        );
    }

    #[test]
    fn escapes_undecodable_path_bytes_and_preserves_utf8_fragments() {
        let input = [
            "diff --git a/目录/中文".as_bytes(),
            b"\xFF.txt b/",
            "目录/中文".as_bytes(),
            b"\xFF.txt\ndiff --git a/",
            "目录/中文".as_bytes(),
            b"\xFE.txt b/",
            "目录/中文".as_bytes(),
            b"\xFE.txt\n",
        ]
        .concat();
        let files = parse_diff(&input).unwrap();
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec![r"目录/中文\xFE.txt", r"目录/中文\xFF.txt"]
        );
        assert_eq!(decode_path(b"./incomplete\x81").unwrap(), r"incomplete\x81");
        assert_eq!(decode_path(b"\xFFa\xFEb").unwrap(), r"\xFFa\xFEb");
    }

    #[test]
    fn accepts_utf8_bom_and_crlf_without_changing_fingerprints() {
        let plain = "--- before/中文\n+++ after/中文\n@@ -1 +1 @@\n-旧\n+新\n";
        let input = [
            b"\xEF\xBB\xBF".as_slice(),
            plain.replace('\n', "\r\n").as_bytes(),
        ]
        .concat();
        let files = parse_diff(&input).unwrap();
        assert_eq!(files[0].path, "中文");
        assert_eq!(
            files[0].fingerprint,
            parse_diff(plain.as_bytes()).unwrap()[0].fingerprint
        );
        assert_eq!(
            files[0].fingerprint,
            parse_diff(plain.trim_end_matches('\n').as_bytes()).unwrap()[0].fingerprint
        );
        assert!(parse_diff(b"\xEF\xBB\xBF").unwrap().is_empty());
        assert!(parse_diff(b"\xEF\xBB\xBF \r\n\t").unwrap().is_empty());
        assert!(parse_diff("\u{a0}".as_bytes()).is_err());
    }

    #[test]
    fn sorts_deduplicates_and_rejects_non_diff_input() {
        let files = parse_diff(
            b"diff --git a/z b/z\ndiff --git a/a b/a\ndiff --git a/z b/z\nnew file mode 100644\n",
        )
        .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "a");
        assert_eq!(files[1].status, 'A');
        assert!(parse_diff(b"").unwrap().is_empty());
        assert!(parse_diff(b" \n\t").unwrap().is_empty());
        for input in ["hello world", "--- incomplete", "diff -u foo bar\n"] {
            assert_eq!(
                parse_diff(input.as_bytes()).unwrap_err(),
                "未识别到有效的 unified diff 或 git diff 内容"
            );
        }
    }
}
