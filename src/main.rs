mod index;
mod mmap;
mod mft;
mod pattern;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use index::QueryOptions;
use pattern::Pattern;

const VERSION: &str = "0.1.0";

const HELP: &str = r#"mftfind - NTFS MFT 全盘极速文件搜索（直接读主文件表，非目录遍历）

原理：绕过目录树，直接解析 NTFS 的 $MFT。首次建索引约数秒，之后查询在内存中完成，毫秒级。
注意：build 需要管理员权限（读取 \\.\C: 原始卷）；find 只读缓存，普通权限即可。

用法:
  mftfind <命令> [选项]

命令:
  build -d <盘符>              扫描指定 NTFS 卷并建立索引（需管理员）
  find  -d <盘符> [选项] <模式> 在索引中极速查询（普通权限）
  info  -d <盘符>              显示卷 MFT 元数据（需管理员）
  list                         列出已建立的本地索引

find 选项:
  -n, --name <GLOB>     按文件名匹配（* ? [abc] [!a-z]，含 / 按相对路径匹配）
  -p, --path <GLOB>     按完整路径匹配
  -e, --ext <EXT>       按扩展名过滤（如 rs,txt）
      --dirs            只输出目录
      --files           只输出文件
      --case-sensitive  区分大小写（默认不区分）
  -l, --limit <N>       最多输出 N 条
  -j, --threads <N>     查询线程数（默认 CPU 核数）
      --format <plain|csv>  输出格式
      --stats           输出查询耗时统计到 stderr
      --refresh         强制重新扫描建索引后再查询（需管理员）

通用:
  -d, --drive <X>       盘符字母（如 C、D）
  -h, --help            帮助
  -V, --version         版本

示例:
  mftfind build -d C
  mftfind find -d C -n '*.rs' --stats
  mftfind find -d C -n '*.docx' -e docx --limit 50
  mftfind find -d D -p '**/project/**/*.rs' --format csv
"#;

fn parse_drive(args: &[String]) -> Result<char, String> {
    for (i, a) in args.iter().enumerate() {
        if (a == "-d" || a == "--drive") && i + 1 < args.len() {
            let s = args[i + 1].trim_end_matches(':').trim_end_matches('\\');
            let c = s.chars().next().ok_or("盘符为空")?;
            if !c.is_ascii_alphabetic() {
                return Err(format!("无效盘符: {s}"));
            }
            return Ok(c.to_ascii_uppercase());
        }
    }
    Err("缺少 -d/--drive 盘符参数".to_owned())
}

fn parse_usize(args: &[String], flags: &[&str], default: usize) -> Result<usize, String> {
    for (i, a) in args.iter().enumerate() {
        if flags.contains(&a.as_str()) {
            if i + 1 >= args.len() {
                return Err(format!("{a} 缺少数值"));
            }
            return args[i + 1]
                .parse()
                .map_err(|_| format!("{a} 需要非负整数"));
        }
    }
    Ok(default)
}

fn flag(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|a| names.contains(&a.as_str()))
}

fn value_of(args: &[String], names: &[&str]) -> Option<String> {
    for (i, a) in args.iter().enumerate() {
        if names.contains(&a.as_str()) && i + 1 < args.len() {
            return Some(args[i + 1].clone());
        }
    }
    None
}

fn cmd_build(args: &[String]) -> Result<(), String> {
    let drive = parse_drive(args)?;
    let started = Instant::now();
    eprintln!("[1/3] 读取 {drive}: 卷元数据...");
    let files = mft::full_scan(drive, |cur, total| {
        if total > 0 && cur % 100_000 == 0 && cur > 0 {
            eprintln!("      扫描进度 {cur}/{total}");
        }
    })?;
    eprintln!("[2/3] 重建 {} 条完整路径...", files.len());
    let path = index::cache_path(drive);
    eprintln!("[3/3] 写入索引 {:?}...", path);
    index::save_index(&path, drive, &files)?;
    eprintln!(
        "OK build drive={drive}: files={} elapsed={}ms cache={:?}",
        files.len(),
        started.elapsed().as_millis(),
        path
    );
    Ok(())
}

fn cmd_info(args: &[String]) -> Result<(), String> {
    let drive = parse_drive(args)?;
    let mut file = mft::open_volume(drive)?;
    let mut info = mft::read_volume_info(&mut file, drive)?;
    mft::discover_mft_extents(&mut file, &mut info)?;
    println!("drive={drive}:");
    println!("  bytes_per_sector={}", info.bytes_per_sector);
    println!("  sectors_per_cluster={}", info.sectors_per_cluster);
    println!("  mft_lcn={}", info.mft_lcn);
    println!("  mft_record_size={}", info.record_size);
    println!("  mft_extents={} total_clusters={}", info.extents.len(), info.total_clusters);
    println!("  estimated_records={}", info.total_records);
    Ok(())
}

fn cmd_list(_args: &[String]) -> Result<(), String> {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("mftfind");
    if !base.exists() {
        println!("（无索引缓存）");
        return Ok(());
    }
    let mut found = 0;
    for entry in std::fs::read_dir(&base).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) == Some("idx") {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            println!("{:?}  {:.2} MB", p, size as f64 / 1024.0 / 1024.0);
            found += 1;
        }
    }
    if found == 0 {
        println!("（无索引缓存）");
    }
    Ok(())
}

fn cmd_find(args: &[String]) -> Result<(), String> {
    let drive = parse_drive(args)?;
    if flag(args, &["--refresh"]) {
        cmd_build(args)?;
    }
    let cache = index::cache_path(drive);
    let started = Instant::now();
    let index = index::load_index(&cache).map_err(|e| {
        format!("{e}；请先运行 mftfind build -d {drive}（需管理员）")
    })?;
    let load_ms = started.elapsed().as_millis();

    let sensitive = flag(args, &["--case-sensitive"]);
    let name_pat = value_of(args, &["-n", "--name"])
        .map(|s| Pattern::glob(&s, !sensitive))
        .transpose()?;
    let path_pat = value_of(args, &["-p", "--path"])
        .map(|s| Pattern::glob(&s, !sensitive))
        .transpose()?;
    let ext = value_of(args, &["-e", "--ext"]);
    let opts = QueryOptions {
        name: name_pat,
        path: path_pat,
        extension: ext,
        dirs_only: flag(args, &["--dirs"]),
        files_only: flag(args, &["--files"]),
        limit: parse_usize(args, &["-l", "--limit"], 0)?,
        threads: parse_usize(args, &["-j", "--threads"],
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4))?,
    };

    let results = index::query(&index, &opts);
    let total_ms = started.elapsed().as_millis();

    let csv = value_of(args, &["--format"]).as_deref() == Some("csv");
    for item in &results {
        if csv {
            println!("\"{}\",{},{},{}", item.path.replace('"', "\"\""), item.size,
                item.mtime, if item.is_dir { "dir" } else { "file" });
        } else {
            println!("{}", item.path);
        }
    }
    if flag(args, &["--stats"]) {
        eprintln!(
            "stats indexed_files={} results={} load_ms={} query_ms={} total_ms={}",
            index.len(), results.len(), load_ms, total_ms.saturating_sub(load_ms), total_ms
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || flag(&args, &["-h", "--help"]) {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if flag(&args, &["-V", "--version"]) {
        println!("mftfind {VERSION}");
        return ExitCode::SUCCESS;
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let result = match cmd {
        "build" => cmd_build(rest),
        "find" | "query" => cmd_find(rest),
        "info" => cmd_info(rest),
        "list" => cmd_list(rest),
        other => Err(format!("未知命令: {other}\n{HELP}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}
