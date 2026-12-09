//! 索引持久化与极速查询：紧凑二进制缓存 + mmap 零拷贝加载 + 并行内存扫描。
//!
//! 性能设计：
//! - 主索引用 mmap 映射，不整块读入用户态；
//! - 偏移表缓存以 #[repr(C)] 裸结构存储，mmap 后直接 cast 成 &[Entry]，零解析零构造；
//! - 查询阶段路径以 &str 借用自映射字节，避免 166 万次堆分配。

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::mmap::Backing;
use crate::mft::IndexedFile;
use crate::pattern::Pattern;

const MAGIC: &[u8; 8] = b"MFTIDX01";
const VERSION: u32 = 2;
const HEADER_LEN: usize = 21;
const ENT_MAGIC: &[u8; 8] = b"MFTENT01";
const ENT_HEADER: usize = 16;

pub fn cache_path(drive: char) -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("mftfind").join(format!("{drive}.idx"))
}

/// 定长条目元数据。repr(C) 保证内存布局与缓存文件一致：
/// off@0(4) len@4(2) flags@6(1) pad@7(1) size@8(8) mtime@16(8) = 24 字节，8 字节对齐。
#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    off: u32,
    len: u16,
    flags: u8,
    _pad: u8,
    size: u64,
    mtime: i64,
}

const _: () = assert!(std::mem::size_of::<Entry>() == 24);

/// 偏移表来源：mmap 映射（零拷贝）或 owned 向量（回退解析）。
enum EntryStore {
    Mapped(Backing, usize), // backing + 条目数
    Owned(Vec<Entry>),
}

// EntryStore 跨线程只读共享是安全的（Backing::Mapped 已 impl Send+Sync）。
unsafe impl Send for EntryStore {}
unsafe impl Sync for EntryStore {}

/// 索引：主数据字节 + 偏移表。
pub struct Index {
    data: Backing,
    store: EntryStore,
}

/// 查询结果：路径以 &str 借用自 Index，零拷贝。
pub struct Hit<'a> {
    pub path: &'a str,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
}

fn entries_path(path: &Path) -> PathBuf {
    path.with_extension("ent")
}

/// 写入裸 Entry 数组缓存：MFTENT01 + count + [Entry; count]（内存布局直写）。
fn save_entries(path: &Path, entries: &[Entry]) -> Result<(), String> {
    let tmp = path.with_extension("ent.tmp");
    let mut f = File::create(&tmp).map_err(|e| e.to_string())?;
    f.write_all(ENT_MAGIC).map_err(|e| e.to_string())?;
    f.write_all(&(entries.len() as u64).to_le_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: Entry 为 repr(C) POD 结构，直接按字节写入；读回时同布局 cast。
    let raw = unsafe {
        std::slice::from_raw_parts(
            entries.as_ptr() as *const u8,
            entries.len() * std::mem::size_of::<Entry>(),
        )
    };
    f.write_all(raw).map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

/// 尝试用 mmap 加载偏移表。成功则零拷贝，返回 None 表示需回退解析。
fn try_mmap_entries(path: &Path, expected: usize) -> Option<EntryStore> {
    let backing = Backing::open(path).ok()?;
    let bytes = backing.as_slice();
    if bytes.len() < ENT_HEADER || &bytes[0..8] != ENT_MAGIC {
        #[cfg(test)] eprintln!("DBG reject: header/magic");
        return None;
    }
    let count = u64::from_le_bytes(bytes[8..16].try_into().ok()?) as usize;
    if count != expected || bytes.len() != ENT_HEADER + count * std::mem::size_of::<Entry>() {
        #[cfg(test)] eprintln!("DBG reject: count/len");
        return None;
    }
    let payload = &bytes[ENT_HEADER..];
    let ptr = payload.as_ptr();
    if (ptr as usize) % std::mem::align_of::<Entry>() != 0 {
        #[cfg(test)] eprintln!("DBG reject: align");
        return None;
    }
    // SAFETY: 缓存由 save_entries 以相同 repr(C) 布局写入，count 已校验，字节数匹配。
    let _ = unsafe { std::slice::from_raw_parts(ptr as *const Entry, count) };
    Some(EntryStore::Mapped(backing, count))
}

/// 写入主索引 + 偏移表缓存。
pub fn save_index(path: &Path, drive: char, files: &[IndexedFile]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建缓存目录失败: {e}"))?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp).map_err(|e| format!("创建索引文件失败: {e}"))?;
    f.write_all(MAGIC).map_err(|e| e.to_string())?;
    f.write_all(&VERSION.to_le_bytes()).map_err(|e| e.to_string())?;
    f.write_all(&[drive as u8]).map_err(|e| e.to_string())?;
    f.write_all(&(files.len() as u64).to_le_bytes())
        .map_err(|e| e.to_string())?;

    let mut entries: Vec<Entry> = Vec::with_capacity(files.len());
    let mut off = HEADER_LEN as u32;
    for item in files {
        let bytes = item.path.as_bytes();
        if bytes.len() > u16::MAX as usize {
            continue;
        }
        let flags = (item.is_dir as u8) | ((item.attrs.min(255) as u8) << 1);
        entries.push(Entry {
            off: off + 2, // 跳过 2 字节长度前缀，指向路径字节起点
            len: bytes.len() as u16,
            flags,
            _pad: 0,
            size: item.size,
            mtime: item.mtime,
        });
        off += 2 + bytes.len() as u32 + 17;
        f.write_all(&(bytes.len() as u16).to_le_bytes())
            .map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.write_all(&item.size.to_le_bytes()).map_err(|e| e.to_string())?;
        f.write_all(&item.mtime.to_le_bytes()).map_err(|e| e.to_string())?;
        f.write_all(&[flags]).map_err(|e| e.to_string())?;
    }
    f.flush().map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| format!("写入索引文件失败: {e}"))?;
    // 偏移表写失败仅损失加速，不影响主索引可用性
    let _ = save_entries(&entries_path(path), &entries);
    Ok(())
}

/// 加载索引：优先 mmap 偏移表缓存（零拷贝），否则解析主索引建表并生成缓存。
pub fn load_index(path: &Path) -> Result<Index, String> {
    let backing = Backing::open(path).map_err(|e| format!("打开索引失败: {e}"))?;
    let data = backing.as_slice();
    if data.len() < HEADER_LEN || &data[0..8] != MAGIC {
        return Err("索引文件格式无效".to_owned());
    }
    let version = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    // v1 与 v2 字节布局相同，兼容读取
    if version != VERSION && version != 1 {
        return Err(format!("索引版本不匹配: {version}"));
    }
    let count = u64::from_le_bytes(data[13..21].try_into().unwrap()) as usize;

    // 快路径：mmap 偏移表，零解析零构造
    if let Some(store) = try_mmap_entries(&entries_path(path), count) {
        return Ok(Index { data: backing, store });
    }

    // 回退：解析变长记录建偏移表（兼容旧缓存），并写缓存供下次走快路径
    let mut entries = Vec::with_capacity(count);
    let mut pos = HEADER_LEN;
    for _ in 0..count {
        if pos + 2 > data.len() {
            break;
        }
        let len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + len + 17 > data.len() {
            break;
        }
        let off = pos as u32;
        pos += len;
        let size = u64::from_le_bytes(data[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let mtime = i64::from_le_bytes(data[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let flags = data[pos];
        pos += 1;
        entries.push(Entry { off, len: len as u16, flags, _pad: 0, size, mtime });
    }
    let store = EntryStore::Owned(entries);
    if let EntryStore::Owned(ref e) = store {
        let _ = save_entries(&entries_path(path), e);
    }
    Ok(Index { data: backing, store })
}

impl Index {
    pub fn len(&self) -> usize {
        match &self.store {
            EntryStore::Mapped(_, n) => *n,
            EntryStore::Owned(v) => v.len(),
        }
    }

    #[inline]
    fn entries(&self) -> &[Entry] {
        match &self.store {
            EntryStore::Mapped(b, n) => {
                let bytes = b.as_slice();
                // SAFETY: count 与字节数在 try_mmap_entries 中已校验，对齐已检查。
                unsafe { std::slice::from_raw_parts(bytes[ENT_HEADER..].as_ptr() as *const Entry, *n) }
            }
            EntryStore::Owned(v) => v,
        }
    }

    /// 路径切片零拷贝：save_index 保证写入的是合法 UTF-8。
    #[inline]
    pub fn path(&self, i: usize) -> &str {
        let e = &self.entries()[i];
        let s = e.off as usize;
        // SAFETY: 索引中的路径由 save_index 从 String::as_bytes() 写入，恒为合法 UTF-8。
        unsafe { std::str::from_utf8_unchecked(&self.data.as_slice()[s..s + e.len as usize]) }
    }
}

pub struct QueryOptions {
    pub name: Option<Pattern>,
    pub path: Option<Pattern>,
    pub extension: Option<String>,
    pub dirs_only: bool,
    pub files_only: bool,
    pub limit: usize,
    pub threads: usize,
}

#[inline]
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[inline]
fn extension(path: &str) -> &str {
    let name = file_name(path);
    name.rsplit_once('.').map_or("", |(_, ext)| ext)
}

/// 并行内存查询：把索引下标分给多个线程，命中项只存下标，最终零拷贝构造 Hit。
pub fn query<'a>(index: &'a Index, opts: &QueryOptions) -> Vec<Hit<'a>> {
    let n = index.len();
    let threads = opts.threads.max(1);
    let counter = AtomicUsize::new(0);
    let limit = opts.limit;
    let chunk = ((n / threads) + 1023) / 1024 + 1;

    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut local: Vec<usize> = Vec::new();
                    let entries = index.entries();
                    loop {
                        let start = counter.fetch_add(chunk, Ordering::Relaxed);
                        if start >= n {
                            break;
                        }
                        let end = (start + chunk).min(n);
                        for i in start..end {
                            if limit > 0 && local.len() >= limit {
                                break;
                            }
                            let e = &entries[i];
                            if opts.dirs_only && e.flags & 1 == 0 {
                                continue;
                            }
                            if opts.files_only && e.flags & 1 != 0 {
                                continue;
                            }
                            let p = index.path(i);
                            if let Some(ext) = &opts.extension {
                                if !extension(p).eq_ignore_ascii_case(ext) {
                                    continue;
                                }
                            }
                            if let Some(pat) = &opts.name {
                                if !pat.is_full_match(file_name(p)) {
                                    continue;
                                }
                            }
                            if let Some(pat) = &opts.path {
                                if !pat.is_full_match(p) {
                                    continue;
                                }
                            }
                            local.push(i);
                        }
                    }
                    local
                })
            })
            .collect();

        let mut results: Vec<Hit<'a>> = Vec::new();
        let entries = index.entries();
        for h in handles {
            if let Ok(part) = h.join() {
                for i in part {
                    let e = &entries[i];
                    results.push(Hit {
                        path: index.path(i),
                        size: e.size,
                        mtime: e.mtime,
                        is_dir: e.flags & 1 != 0,
                    });
                    if limit > 0 && results.len() >= limit {
                        break;
                    }
                }
                if limit > 0 && results.len() >= limit {
                    break;
                }
            }
        }
        results
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::Pattern;

    fn sample() -> Vec<IndexedFile> {
        vec![
            IndexedFile { path: "C:/Users/a.rs".into(), size: 1, mtime: 0, is_dir: false, attrs: 0 },
            IndexedFile { path: "C:/Users/b.txt".into(), size: 2, mtime: 0, is_dir: false, attrs: 0 },
            IndexedFile { path: "C:/Users/src".into(), size: 0, mtime: 0, is_dir: true, attrs: 0 },
        ]
    }

    #[test]
    fn save_load_roundtrip() {
        let files = sample();
        let dir = std::env::temp_dir().join(format!("mftfind-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.idx");
        save_index(&p, 'C', &files).unwrap();
        assert!(entries_path(&p).exists(), "offset table cache should be written");
        let loaded = load_index(&p).unwrap();
        assert_eq!(loaded.len(), files.len());
        assert_eq!(loaded.path(0), "C:/Users/a.rs");
        assert_eq!(loaded.path(2), "C:/Users/src");
        assert!(matches!(loaded.store, EntryStore::Mapped(..)), "should load via mmap fast path");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn query_glob_and_ext() {
        let files = sample();
        let dir = std::env::temp_dir().join(format!("mftfind-q-{}-{}", std::process::id(), 1));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.idx");
        save_index(&p, 'C', &files).unwrap();
        let index = load_index(&p).unwrap();
        let opts = QueryOptions {
            name: Some(Pattern::glob("*.rs", false).unwrap()),
            path: None,
            extension: None,
            dirs_only: false,
            files_only: false,
            limit: 0,
            threads: 2,
        };
        let out = query(&index, &opts);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].path, "C:/Users/a.rs");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn query_dirs_only() {
        let files = sample();
        let dir = std::env::temp_dir().join(format!("mftfind-q-{}-{}", std::process::id(), 2));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.idx");
        save_index(&p, 'C', &files).unwrap();
        let index = load_index(&p).unwrap();
        let opts = QueryOptions {
            name: None, path: None, extension: None,
            dirs_only: true, files_only: false,
            limit: 0, threads: 2,
        };
        let out = query(&index, &opts);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].path, "C:/Users/src");
        assert!(out[0].is_dir);
        fs::remove_dir_all(&dir).ok();
    }
}
