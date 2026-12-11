use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct DiffFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: char,
    pub old_blob: String,
    pub new_blob: String,
}

pub fn parse_diff(input: &str) -> Result<Vec<DiffFile>, String> {
    let mut files = BTreeMap::new();
    for (index, line) in input.lines().enumerate() {
        if !line.starts_with(':') {
            continue;
        }
        let parsed = parse_line(line).map_err(|error| format!("第 {} 行: {error}", index + 1))?;
        files.insert(parsed.path.clone(), parsed);
    }
    Ok(files.into_values().collect())
}

fn parse_line(line: &str) -> Result<DiffFile, String> {
    let parts: Vec<_> = line.split('\t').collect();
    let fields: Vec<_> = parts[0].split_whitespace().collect();
    if fields.len() != 5 || fields[0].len() <= 1 {
        return Err("无效的 raw diff 元数据".into());
    }
    let status = fields[4].chars().next().ok_or("缺少文件状态")?;
    if !matches!(status, 'A' | 'M' | 'D' | 'T' | 'R' | 'C')
        || !fields[4][1..].bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(format!("不支持的文件状态: {}", fields[4]));
    }
    let moved = matches!(status, 'R' | 'C');
    if parts.len() != if moved { 3 } else { 2 } {
        return Err("文件路径字段数量不正确".into());
    }
    Ok(DiffFile {
        path: decode_path(parts[if moved { 2 } else { 1 }])?,
        old_path: if moved {
            Some(decode_path(parts[1])?)
        } else {
            None
        },
        status,
        old_blob: fields[2].into(),
        new_blob: fields[3].into(),
    })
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
    let mut path = decoded.as_str();
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    if path.is_empty() {
        return Err("文件路径不能为空".into());
    }
    Ok(path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_statuses_and_rename_copy_destinations() {
        let input = "ignored\n\n:000000 100644 000000 aaaaaa A\t./a\n\
                     :100644 100644 aaaaaa bbbbbb M\tb\n\
                     :100644 000000 aaaaaa 000000 D\tc\n\
                     :100644 100755 aaaaaa bbbbbb T\td\n\
                     :100644 100644 aaaaaa bbbbbb R092\told-e\te\n\
                     :100644 100644 aaaaaa bbbbbb C100\told-f\tf\n";
        let files = parse_diff(input).unwrap();
        assert_eq!(
            files.iter().map(|file| file.status).collect::<String>(),
            "AMDTRC"
        );
        assert_eq!(files[0].path, "a");
        assert!(files[0].old_path.is_none());
        assert_eq!(files[4].old_path.as_deref(), Some("old-e"));
        assert_eq!(files[5].old_path.as_deref(), Some("old-f"));
        assert_eq!(
            (&*files[4].old_blob, &*files[4].new_blob),
            ("aaaaaa", "bbbbbb")
        );
    }

    #[test]
    fn decodes_c_quoted_paths_as_utf8_bytes() {
        let files = parse_diff(concat!(
            ":100644 100644 aaa bbb R100\t\"./old\\tname\"\t",
            "\"./\\344\\270\\255\\346\\226\\207\\\\\\\"\\n.txt\"\n"
        ))
        .unwrap();
        assert_eq!(files[0].path, "中文\\\"\n.txt");
        assert_eq!(files[0].old_path.as_deref(), Some("old\tname"));
        assert!(decode_path(r#""bad\777""#).is_err());
        assert!(decode_path(r#""bad\12""#).is_err());
    }

    #[test]
    fn sorts_deduplicates_and_rejects_malformed_raw_lines() {
        let files = parse_diff(":1 2 a b M\tz\n:1 2 a b A\t./a\n:1 2 a c M\ta\n").unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "a");
        assert_eq!(files[0].new_blob, "c");
        assert!(parse_diff(":1 2 a b R100\tonly-one-path").is_err());
        assert!(parse_diff(":broken").is_err());
    }
}
