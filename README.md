# difftick

difftick 是单二进制的 diff 文件清单协作核对工具。读取 diff 文件并提供网页，供多人逐文件确认核对进度，无需访问代码仓库。

## 支持格式

支持普通 unified diff 和 git unified diff，文件变更统一显示为新增（A）、修改（M）、删除（D）。

按原始字节解析 diff 并计算指纹，支持多编码与混用编码文件；非 UTF-8 路径按 UTF-8 / GB18030 回退解码。

普通 diff：

```sh
diff -ruN old_dir/ new_dir/ > changes.diff
diff -ru old_dir/ new_dir/ > changes.diff
diff -u old_file new_file > changes.diff
```

git diff：

```sh
git diff <base> <head> > changes.diff
git diff > changes.diff
git diff --no-index old_dir/ new_dir/ > changes.diff
```

普通 diff 的成对路径按最长公共后缀归一化；`Only in` 条目根据已识别的两侧根目录判定新增或删除，无法匹配时显示为修改。二进制文件列入清单。

## 构建与启动

```sh
cargo build --release
./target/release/difftick changes.diff
```

浏览器打开 `http://localhost:8080`。协作者通过服务所在机器的地址访问。

| 参数 | 说明 | 默认值 |
| --- | --- | --- |
| `diff_file` | diff 文件路径，必填 | — |
| `--bind <SocketAddr>` | 监听地址 | `0.0.0.0:8080` |
| `--state <PathBuf>` | 状态文件路径 | `<diff_file>.state.json` |
| `--title <String>` | 页面与报告标题 | diff 文件名 |

```sh
./target/release/difftick changes.diff --bind 127.0.0.1:9000 --state checks.json --title "文件核对"
```

## 使用

- 设置用户标识和可选备注名，在目录树中逐文件或按目录勾选；目录批量勾选保留已有协作者记录。
- 同一文件支持多人确认，使用 `+1` 追加自己的核对记录；可撤回自己的记录或清除当前核对记录。
- 按核对状态、协作者或路径搜索筛选，通过实时同步查看进度和最近 100 条动态。
- 更新 diff 文件后点击“重新加载 diff”。内容 fingerprint 变化时，原核对记录显示为“需复核”。fingerprint 基于变更状态和 diff 正文，不包含时间戳、目录根前缀或索引元数据。
- 核对记录和动态持久化到本地状态文件，重启后恢复。
- 点击“导出报告”获取 Markdown 格式的协作者进度、完整文件清单及剩余核对项。

```sh
cargo test
```
