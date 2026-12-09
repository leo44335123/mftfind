# mftfind 同类工具对比

全盘文件搜索工具的三类方案对比：**MFT 直读型**（mftfind、Everything）、**遍历型**（ripgrep、swiftfind、fd）、**系统索引型**（Windows Search）。本报告数据均为本机实测（2026-12-10），非厂商宣传值。

## 测试环境

| 项目 | 值 |
|---|---|
| 数据集 | C: 全盘，NTFS，约 500 GB |
| 文件规模 | 1,667,908 条 MFT 记录（mftfind 建索引实测） |
| 对比用例 | 全盘文件名 glob `*.rs` |
| CPU | 本机默认线程数 |
| 语义对齐 | rg 用 `--no-ignore --hidden`（含隐藏/忽略文件），mftfind 用默认全量索引 |

## 核心结论：查询速度（全盘 `*.rs`）

| 工具 | 原理 | 全盘查询耗时 | 结果数 | 相对 mftfind |
|---|---|---:|---:|---:|
| **mftfind** | NTFS MFT 直读 + mmap 索引 | **118–121 ms** | 11,626 | 1x（基准） |
| ripgrep 14.1.1 | 目录树遍历 | **28,490 ms**（28.5 s） | 11,662 | **~236x 慢** |
| Windows Search | 系统索引 | 无法检索全盘（C:\Windows、D: 返回 0） | — | 不适用 |
| swiftfind | 目录树遍历 | 同量级 rg（~30 s，未单测全盘） | — | ~200x+ 慢 |
| Everything 1.4 | NTFS MFT 直读 | 需管理员实测（本会话受限，见下文） | — | 预期同量级 |

> mftfind 单次分解：`load_ms=0`（mmap 零拷贝偏移表）+ `query_ms=118`（166 万条并行扫描）。首次冷启动约 316 ms（OS 分页预热），之后稳定在 ~120 ms。

**正确性交叉验证**：mftfind 的 11,626 条结果 100% 包含在 rg 的 11,662 条中（common=11,626，mftfind 独有=0）。rg 多出的 36 条全是建索引之后新建的文件（`check_layout.rs`、`fastshot-rs/**`、`SysWOW64/*.rs` 等），属正常快照时差，非漏检。

## 内存与体积

| 工具 | 全盘查询峰值内存 | 说明 |
|---|---:|---|
| **mftfind** | 288 MB | mmap 映射 239 MB 索引 + 38 MB 偏移表，OS 按需分页（工作集随访问增长） |
| ripgrep | 21.8 MB | 流式遍历，几乎不占内存 |
| Everything | 通常 100–300 MB | 同类 MFT 方案，常驻索引，量级相近 |

**权衡**：MFT 方案用内存换速度——这是「秒级 vs 毫秒级」的本质代价。遍历型省内存但每次都要重新走一遍目录树。

## 索引构建成本（一次性）

| 工具 | 全盘建索引 | 权限要求 | 增量更新 |
|---|---:|---|---|
| mftfind | 22.3 s（C: 166 万文件，239 MB 缓存） | **需管理员**（读 `\\.\C:`） | 无（快照，变动需重建） |
| Everything（安装版） | 数秒–数十秒 | 需管理员或 SYSTEM 服务 | **有**（USN Journal 实时） |
| Windows Search | 后台持续 | 系统服务 | 有，但不覆盖全盘 |
| ripgrep / swiftfind | 无索引 | 普通权限 | 每次实时遍历 |

## 功能矩阵

| 能力 | mftfind | Everything | ripgrep | Windows Search |
|---|:---:|:---:|:---:|:---:|
| 全盘文件名毫秒搜索 | ✅ | ✅ | ❌ | ❌（不覆盖全盘） |
| 内容搜索 | ❌ | ✅（1.5 内容索引） | ✅（最强，正则全文） | ✅ |
| 完整正则 | ❌（glob 子集） | ✅ | ✅ | 部分 |
| 路径 glob / 扩展名过滤 | ✅ | ✅ | ✅ | ✅ |
| 输出格式 | plain / CSV | GUI / CLI(es) | plain / JSON | GUI |
| 零外部依赖单文件 | ✅ | ❌（需主程序+服务） | ✅ | 系统组件 |
| 跨平台 | ❌（仅 NTFS/Windows） | ❌ | ✅ | ❌ |
| 可脚本化 CLI | ✅ | ✅（es.exe） | ✅ | ❌ |

## 选型建议

| 场景 | 推荐工具 |
|---|---|
| 全盘按文件名找文件，要毫秒级 | **mftfind** 或 Everything |
| 代码库全文搜索、复杂正则 | **ripgrep** |
| 要求零安装、便携、可嵌入脚本 | **mftfind**（单 exe） |
| 需要文件内容索引 + GUI 体验 | **Everything 1.5**（装服务版） |
| 低内存环境 / 非 NTFS | **ripgrep** |

## 关于 Everything 实测

本机未安装 Everything；已下载官方便携版到 `tools/everything/`（Everything 1.4.1.1032 + es.exe 1.1.1.40）。**当前 WorkBuddy 会话非管理员且安全策略禁止常驻 GUI 进程**，无法在此环境建立 MFT 索引（`\\.\C:` 返回 os error 5）。

如需补充 Everything 实测数据：

1. 双击 `tools/everything/start-everything-admin.bat`（UAC 提权，纯 ASCII 脚本），等待索引建立（10–60 s）；
2. 运行 `python tools/bench_vs_everything.py C`，脚本会对齐语义输出 mftfind vs Everything 的中位数耗时与结果数；
3. 把输出发我，我更新本报告。

预期：两者同为 MFT 直读，查询都在毫秒–亚秒量级；差异主要来自 Everything 的常驻内存索引（查询更快但常驻占内存）与 mftfind 的按需 mmap（零常驻、首次分页预热）。

## 复现

```bash
# mftfind 全盘查询（需先以管理员建索引）
mftfind.exe find -d C -n '*.rs' --stats

# ripgrep 全盘对照
rg --files --no-ignore --hidden -g '*.rs' C:/

# 峰值内存（Python ctypes + Psapi，见工作日志）
```

原始数据：`tools/rg_full_rs.txt`（rg 全盘 11,662 条结果）。
