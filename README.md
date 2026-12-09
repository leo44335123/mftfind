# mftfind — NTFS MFT 全盘极速文件搜索

不做目录树遍历，直接解析 NTFS 的 **$MFT（主文件表）**。首次建索引数秒，之后查询 **毫秒级**（166 万文件全盘索引实测 total ~140ms，其中加载 0–1ms）。零外部依赖，单文件绿色运行。

## 为什么快

| 阶段 | 传统遍历（rg/find/swiftfind） | mftfind |
|---|---|---|
| 全盘扫描 | 逐目录 `readdir` + `stat`，几十秒到几分钟 | 顺序读 $MFT 记录，一次解析全部元数据，约 22 秒（C: 166 万文件） |
| 后续查询 | 每次重新遍历 | mmap 零拷贝加载 + 并行内存扫描，**毫秒级** |

原理：NTFS 把每个文件/目录的元数据都存在 $MFT 里（每条 1 KB，含文件名、父目录引用、大小、时间）。直接读它就能拿到全盘文件清单，无需打开任何一个目录。

### 三层零拷贝优化

1. **MFT 直读**：绕过目录树，顺序解析 $MFT 记录。
2. **mmap 映射**：索引文件（~240MB）不整块读入用户态，由 OS 按需分页；偏移表以 `#[repr(C)]` 裸结构存储，mmap 后直接转型为 `&[Entry]`，**零解析零构造**（加载 922ms → 0–1ms）。
3. **借用式查询**：路径以 `&str` 直接从映射字节切片匹配，避免 166 万次 `String` 堆分配。

## 快速开始

### 1. 建索引（需管理员，仅一次）

双击 `build-admin.bat`（会自动 UAC 提权），或手动以管理员身份打开终端：

```bat
mftfind.exe info -d C       :: 查看卷 MFT 元数据
mftfind.exe build -d C      :: 扫描 C: 全盘并建索引
mftfind.exe build -d D      :: 需要的话再建 D:
```

> **提示信息为英文是刻意为之**：`cmd.exe` 按 OEM 代码页解析 `.bat` 字节流，写入中文会乱码，甚至吞掉命令开头字符（例如 `Start-Process` 被截成 `rt-Process`）。若需中文说明请阅读本文档。
>
> **若双击后 UAC 未弹出或窗口一闪而过**：右键开始菜单 →「终端(管理员)」或「命令提示符(管理员)」，`cd` 到本目录后直接运行上面的 `mftfind.exe` 命令。

索引缓存写到 `%LOCALAPPDATA%\mftfind\C.idx`（主数据）+ `C.ent`（偏移表加速缓存）。查询时若 `C.ent` 缺失或过期，会自动解析主索引并重建缓存。**升级/重建索引后请删掉 `C.ent`**，确保偏移表与新索引一致。

### 2. 查询（普通权限即可，毫秒级）

```bat
mftfind.exe find -d C -n "*.rs" --stats
mftfind.exe find -d C -n "*.docx" -e docx --limit 50
mftfind.exe find -d D -p "**/project/**/*.rs" --format csv
mftfind.exe find -d C --dirs --limit 20
mftfind.exe list                       :: 查看已有索引
```

`--stats` 会打印 `load_ms / query_ms / total_ms`，用于验证毫秒级性能。

## 命令与选项

| 命令 | 说明 | 权限 |
|---|---|---|
| `build -d X` | 扫描 X: 全盘建索引 | **管理员** |
| `find -d X [选项]` | 内存索引查询 | 普通 |
| `info -d X` | 显示卷 MFT 元数据 | 管理员 |
| `list` | 列出本地索引缓存 | 普通 |

`find` 选项：`-n/--name` 文件名 glob、`-p/--path` 完整路径 glob、`-e/--ext` 扩展名、`--dirs`/`--files`、`--case-sensitive`、`-l/--limit`、`-j/--threads`、`--format csv`、`--stats`、`--refresh`（重建索引）。

glob 语法：`*` 任意字符、`?` 单字符、`[abc]` / `[!a-z]` 字符类、`**/` 跨零层或多层目录；含 `/` 时按完整路径匹配，否则只匹配文件名。默认不区分大小写。

## 实现结构

| 文件 | 职责 |
|---|---|
| `src/mft.rs` | BPB 解析、MFT 盘区发现（支持碎片化）、USA 修复、属性解析、路径重建 |
| `src/index.rs` | 紧凑二进制缓存、mmap 零拷贝偏移表、并行内存查询 |
| `src/mmap.rs` | 零依赖 Windows 内存映射封装（CreateFileMappingW/MapViewOfFile） |
| `src/pattern.rs` | 零依赖 glob 匹配引擎 |
| `src/main.rs` | CLI 与编排 |
| `tests/smoke.rs` | 二进制端到端测试 |
| `build-admin.bat` | 一键 UAC 提权建索引脚本 |

## 已知限制

- **仅 NTFS**：不支持 FAT32/exFAT/ReFS；`build` 需管理员读取原始卷 `\\.\X:`。
- **硬链接**：当前每条记录只索引一个（Win32 优先）文件名，硬链接的其它路径不重复列出。
- **路径重建**：按父引用链递归，深度上限 512；极端深目录可能被截断。
- **索引时效性**：缓存是快照，文件变动后需 `build -d X` 或 `find --refresh -d X` 重建（未来可接 USN Journal 增量更新）。
- **当前会话**：本工作区的执行环境为非管理员，无法在此实测真实全盘建索引；解析器已用合成 MFT 记录单元测试验证，真实扫描请通过 `build-admin.bat` 在你本机以管理员运行。

## 构建与测试

```bat
cargo test --offline
cargo build --release --offline
```
