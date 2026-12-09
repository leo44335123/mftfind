use std::process::Command;

fn run(args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_mftfind"))
        .args(args)
        .output()
        .expect("binary should be runnable");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.success(),
    )
}

#[test]
fn version_and_help() {
    let (v, _, ok) = run(&["--version"]);
    assert!(ok);
    assert!(v.contains("mftfind"));
    let (h, _, ok) = run(&["--help"]);
    assert!(ok);
    assert!(h.contains("build") && h.contains("find"));
}

#[test]
fn list_without_cache_is_ok() {
    let (_, _, ok) = run(&["list"]);
    assert!(ok);
}

#[test]
fn find_reports_missing_index() {
    // 用一个几乎不可能存在的盘符避免误用真实缓存
    let (_, err, ok) = run(&["find", "-d", "Q"]);
    assert!(!ok);
    assert!(err.contains("build") || err.contains("索引"));
}

#[test]
fn build_without_admin_reports_permission() {
    // 当前会话通常非管理员：应给出明确提示而非崩溃
    let (_, err, _) = run(&["build", "-d", "Q"]);
    assert!(err.contains("error") || err.contains("管理员") || err.contains("无法打开"));
}
