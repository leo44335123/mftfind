//! NTFS MFT 原始解析器（零外部依赖，仅 Windows）。
//! 直接读取卷设备 \\.\X: 的主文件表，绕过目录树遍历。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Clone, Copy)]
pub struct Extent {
    pub lcn: u64,
    pub clusters: u64,
}

#[derive(Debug, Clone)]
pub struct VolumeInfo {
    #[allow(dead_code)]
    pub drive: char,
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub mft_lcn: u64,
    pub record_size: usize,
    pub total_clusters: u64,
    pub extents: Vec<Extent>,
    pub total_records: u32,
}

#[derive(Debug, Clone)]
pub struct FileRec {
    pub name: String,
    pub parent: u32,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    pub attrs: u32,
}

#[derive(Debug, Clone)]
pub struct IndexedFile {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
    pub attrs: u32,
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([
        b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7],
    ])
}

pub fn open_volume(drive: char) -> Result<File, String> {
    let path = format!(r"\\.\{}:", drive);
    File::open(&path).map_err(|e| {
        format!(
            "无法打开卷 {path}：{e}。MFT 直接读取需要管理员权限，请右键以管理员身份运行。"
        )
    })
}

fn cluster_bytes(info: &VolumeInfo) -> u64 {
    info.bytes_per_sector as u64 * info.sectors_per_cluster as u64
}

pub fn read_volume_info(file: &mut File, drive: char) -> Result<VolumeInfo, String> {
    let mut boot = [0u8; 512];
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("定位引导扇区失败: {e}"))?;
    file.read_exact(&mut boot)
        .map_err(|e| format!("读取引导扇区失败: {e}"))?;
    if &boot[3..11] != b"NTFS    " {
        return Err(format!("{drive}: 不是 NTFS 卷"));
    }
    let bps = le16(&boot, 0x0B);
    let spc = boot[0x0D];
    let mft_lcn = le64(&boot, 0x30);
    let cpm = boot[0x40] as i8;
    let record_size = if cpm >= 0 {
        (cpm as u64 * spc as u64 * bps as u64) as usize
    } else {
        1usize << (-cpm as u32)
    };
    let total_clusters = le64(&boot, 0x28);
    if bps == 0 || spc == 0 || record_size < 256 {
        return Err(format!("{drive}: BPB 参数异常"));
    }
    let info = VolumeInfo {
        drive,
        bytes_per_sector: bps,
        sectors_per_cluster: spc,
        mft_lcn,
        record_size,
        total_clusters,
        extents: Vec::new(),
        total_records: 0,
    };
    Ok(info)
}

/// 解析 DATA run list，得到 MFT 的物理盘区（支持碎片化 MFT）。
fn parse_data_runs(buf: &[u8], start: usize) -> (Vec<Extent>, u64) {
    let mut extents = Vec::new();
    let mut total = 0u64;
    let mut i = start;
    let mut lcn: i64 = 0;
    while i < buf.len() {
        let header = buf[i];
        i += 1;
        if header == 0 {
            break;
        }
        let len_size = (header & 0x0F) as usize;
        let off_size = (header >> 4) as usize;
        if len_size == 0 || i + len_size + off_size > buf.len() {
            break;
        }
        let mut length = 0u64;
        for j in 0..len_size {
            length |= (buf[i] as u64) << (8 * j);
            i += 1;
        }
        let mut delta = 0i64;
        if off_size > 0 {
            for j in 0..off_size {
                delta |= (buf[i] as i64) << (8 * j);
                i += 1;
            }
            let sign_bit = 1i64 << (8 * off_size - 1);
            if delta & sign_bit != 0 {
                delta -= 1i64 << (8 * off_size);
            }
            lcn += delta;
        }
        if length > 0 && lcn >= 0 {
            extents.push(Extent {
                lcn: lcn as u64,
                clusters: length,
            });
            total += length;
        }
    }
    (extents, total)
}

/// 读取 MFT 第 0 号记录，解析其 $DATA 属性以得到 MFT 自身的盘区。
pub fn discover_mft_extents(file: &mut File, info: &mut VolumeInfo) -> Result<(), String> {
    let byte_off = info.mft_lcn * cluster_bytes(info);
    let mut rec = vec![0u8; info.record_size];
    file.seek(SeekFrom::Start(byte_off))
        .map_err(|e| format!("定位 MFT 记录 0 失败: {e}"))?;
    file.read_exact(&mut rec)
        .map_err(|e| format!("读取 MFT 记录 0 失败: {e}"))?;
    if &rec[0..4] != b"FILE" {
        return Err("MFT 记录 0 签名无效".to_owned());
    }
    let first = le16(&rec, 0x14) as usize;
    let used = (le32(&rec, 0x18) as usize).min(rec.len());
    let mut off = first;
    let mut found = false;
    while off + 8 <= used {
        let ty = le32(&rec, off);
        if ty == 0xFFFFFFFF {
            break;
        }
        let len = le32(&rec, off + 4) as usize;
        if len < 8 || off + len > used {
            break;
        }
        if ty == 0x80 && rec[off + 8] != 0 {
            let runs_off = le16(&rec, off + 0x20) as usize;
            if runs_off < len {
                let (extents, total) = parse_data_runs(&rec[off..off + len], runs_off);
                if !extents.is_empty() {
                    info.extents = extents;
                    info.total_records = (total * cluster_bytes(info) / info.record_size as u64) as u32;
                    found = true;
                }
            }
            break;
        }
        off += len;
    }
    if !found {
        // 回退：假定 MFT 从 mft_lcn 起连续，容量按卷大小估算（上限 800 万条）
        let cap = info.total_clusters * cluster_bytes(info) / info.record_size as u64;
        info.extents = vec![Extent {
            lcn: info.mft_lcn,
            clusters: cap.min(8_000_000),
        }];
        info.total_records = (cap.min(8_000_000)) as u32;
    }
    Ok(())
}

fn apply_fixup(buf: &mut [u8], bps: usize) -> bool {
    if buf.len() < 48 {
        return false;
    }
    let usa_off = le16(buf, 0x04) as usize;
    let usa_cnt = le16(buf, 0x06) as usize;
    if usa_cnt < 1 || usa_off + usa_cnt * 2 > buf.len() || bps < 2 {
        return false;
    }
    let usn = le16(buf, usa_off);
    for k in 1..usa_cnt {
        let pos = k * bps - 2;
        if pos + 2 > buf.len() {
            return false;
        }
        if le16(buf, pos) != usn {
            return false;
        }
        let fix = le16(buf, usa_off + k * 2);
        buf[pos..pos + 2].copy_from_slice(&fix.to_le_bytes());
    }
    true
}

fn filetime_to_unix(ft: u64) -> i64 {
    if ft == 0 {
        return 0;
    }
    ((ft / 10_000_000) as i64) - 11_644_473_600
}

/// 解析单条 MFT 记录。返回 None 表示未使用 / 损坏 / 扩展记录。
pub fn parse_record(buf: &mut [u8], bps: usize, record_size: usize) -> Option<FileRec> {
    if buf.len() < record_size || &buf[0..4] != b"FILE" {
        return None;
    }
    if !apply_fixup(buf, bps) {
        return None;
    }
    let flags = le16(buf, 0x16);
    if flags & 0x0001 == 0 {
        return None; // 未使用
    }
    if le64(buf, 0x20) != 0 {
        return None; // 扩展记录（属性列表），跳过
    }
    let is_dir = flags & 0x0002 != 0;
    let used = (le32(buf, 0x18) as usize).min(buf.len());
    let mut off = le16(buf, 0x14) as usize;
    let mut name: Option<(String, u32, u8)> = None;
    let mut size = 0u64;
    let mut mtime = 0i64;
    let mut attrs = 0u32;

    while off + 8 <= used {
        let ty = le32(buf, off);
        if ty == 0xFFFFFFFF {
            break;
        }
        let len = le32(buf, off + 4) as usize;
        if len < 8 || off + len > used {
            break;
        }
        let non_resident = buf[off + 8] != 0;
        let value_len = if non_resident {
            0
        } else {
            le32(buf, off + 0x10) as usize
        };
        let value_off = if non_resident {
            0
        } else {
            le16(buf, off + 0x14) as usize
        };
        let has_value = !non_resident && off + 0x18 <= used && value_off + value_len <= len;

        if has_value && ty == 0x30 {
            // $FILE_NAME
            let p = off + value_off;
            if p + 0x42 <= used {
                let parent_ref = le64(buf, p);
                let parent = (parent_ref & 0x0000_FFFF_FFFF_FFFF) as u32;
                let nlen = buf[p + 0x40] as usize;
                let ns = buf[p + 0x41];
                if p + 0x42 + nlen * 2 <= used {
                    let units: Vec<u16> = (0..nlen)
                        .map(|i| le16(buf, p + 0x42 + i * 2))
                        .collect();
                    if let Ok(n) = String::from_utf16(&units) {
                        if !n.is_empty() && n != "." && n != ".." {
                            let score = match ns {
                                1 | 3 => 3,
                                0 => 2,
                                _ => 1,
                            };
                            let prev = name.as_ref().map_or(0, |(_, _, s)| *s);
                            if score > prev {
                                name = Some((n, parent, score));
                            }
                        }
                    }
                }
            }
        } else if ty == 0x80 {
            // $DATA：resident 用 value_len，non-resident 用 real size
            size = if non_resident {
                if off + 0x38 <= used {
                    le64(buf, off + 0x30)
                } else {
                    0
                }
            } else {
                value_len as u64
            };
        } else if has_value && ty == 0x10 && value_len >= 0x24 {
            // $STANDARD_INFORMATION
            let p = off + value_off;
            mtime = filetime_to_unix(le64(buf, p + 0x08));
            attrs = le32(buf, p + 0x20);
        }
        off += len;
    }

    name.map(|(n, parent, _)| FileRec {
        name: n,
        parent,
        is_dir,
        size,
        mtime,
        attrs,
    })
}

/// 全盘扫描：顺序读取 MFT 所有盘区，返回按记录号索引的表。
pub fn scan_mft(file: &mut File, info: &VolumeInfo, progress: impl Fn(u32, u32)) -> Vec<Option<FileRec>> {
    let cb = cluster_bytes(info);
    let rs = info.record_size as u64;
    let total = info.total_records;
    let mut records: Vec<Option<FileRec>> = vec![None; total as usize];
    let chunk_records = 512usize;
    let mut buf = vec![0u8; chunk_records * info.record_size];
    let mut global_idx = 0u32;

    for extent in &info.extents {
        let extent_bytes = extent.clusters * cb;
        let extent_records = (extent_bytes / rs) as usize;
        let start_byte = extent.lcn * cb;
        if file.seek(SeekFrom::Start(start_byte)).is_err() {
            break;
        }
        let mut done = 0usize;
        while done < extent_records {
            let n = chunk_records.min(extent_records - done);
            let slice = &mut buf[..n * info.record_size];
            if file.read_exact(slice).is_err() {
                break;
            }
            for i in 0..n {
                let idx = global_idx + i as u32;
                if (idx as usize) < records.len() {
                    records[idx as usize] =
                        parse_record(&mut slice[i * info.record_size..(i + 1) * info.record_size],
                                     info.bytes_per_sector as usize, info.record_size);
                }
            }
            global_idx += n as u32;
            done += n;
            progress(global_idx.min(total), total);
        }
    }
    records
}

fn cached_relative(
    records: &[Option<FileRec>],
    cache: &mut std::collections::HashMap<u32, String>,
    idx: u32,
    depth: usize,
) -> Option<String> {
    if depth > 512 {
        return None;
    }
    if let Some(v) = cache.get(&idx) {
        return Some(v.clone());
    }
    let rec = records.get(idx as usize)?.as_ref()?;
    let parent = rec.parent;
    let tail = if parent == 5 || parent == 0 || parent as usize >= records.len() || records[parent as usize].is_none() {
        rec.name.clone()
    } else {
        let p = cached_relative(records, cache, parent, depth + 1)?;
        format!("{p}/{}", rec.name)
    };
    cache.insert(idx, tail.clone());
    Some(tail)
}

/// 从 MFT 记录表重建完整路径（含盘符），处理硬链接（多个文件名/父目录）。
pub fn build_paths(records: &[Option<FileRec>], drive: char) -> Vec<IndexedFile> {
    let mut cache = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(records.len());
    for (idx, rec) in records.iter().enumerate() {
        let Some(rec) = rec else { continue };
        if idx == 5 {
            continue; // 根目录本身不输出
        }
        let rel = cached_relative(records, &mut cache, idx as u32, 0).unwrap_or_else(|| rec.name.clone());
        out.push(IndexedFile {
            path: format!("{}:/{rel}", drive),
            size: rec.size,
            mtime: rec.mtime,
            is_dir: rec.is_dir,
            attrs: rec.attrs,
        });
    }
    out
}

pub fn full_scan(drive: char, progress: impl Fn(u32, u32)) -> Result<Vec<IndexedFile>, String> {
    let mut file = open_volume(drive)?;
    let mut info = read_volume_info(&mut file, drive)?;
    discover_mft_extents(&mut file, &mut info)?;
    let records = scan_mft(&mut file, &info, progress);
    Ok(build_paths(&records, drive))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(buf: &mut [u8], off: usize, ty: u32, len: usize, resident: bool) {
        buf[off..off + 4].copy_from_slice(&ty.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&(len as u32).to_le_bytes());
        buf[off + 8] = if resident { 0 } else { 1 };
    }

    #[test]
    fn parse_filename_attribute() {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        // USA: 仅 USN，无扇区修复项（count=1），fixup 循环不执行
        rec[0x04..0x06].copy_from_slice(&0x30u16.to_le_bytes());
        rec[0x06..0x08].copy_from_slice(&1u16.to_le_bytes());
        rec[0x30..0x32].copy_from_slice(&0x1234u16.to_le_bytes());
        rec[0x14..0x16].copy_from_slice(&56u16.to_le_bytes());
        rec[0x16..0x18].copy_from_slice(&1u16.to_le_bytes()); // in use, file
        rec[0x18..0x1C].copy_from_slice(&400u32.to_le_bytes());
        let base = 56;
        attr(&mut rec, base, 0x30, 120, true);
        let voff = 0x18;
        let vlen = 0x4A;
        rec[base + 0x10..base + 0x14].copy_from_slice(&(vlen as u32).to_le_bytes());
        rec[base + 0x14..base + 0x16].copy_from_slice(&(voff as u16).to_le_bytes());
        let p = base + voff;
        rec[p..p + 8].copy_from_slice(&5u64.to_le_bytes()); // parent = root
        let name: Vec<u16> = "hello.rs".encode_utf16().collect();
        rec[p + 0x40] = name.len() as u8;
        rec[p + 0x41] = 1; // Win32
        for (i, u) in name.iter().enumerate() {
            rec[p + 0x42 + i * 2..p + 0x44 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        let parsed = parse_record(&mut rec, 512, 1024).unwrap();
        assert_eq!(parsed.name, "hello.rs");
        assert_eq!(parsed.parent, 5);
        assert!(!parsed.is_dir);
    }

    #[test]
    fn data_runs_relative_lcn() {
        // run1: header=0x11 (len 1B, off 1B), len=8, offset=+16
        // run2: header=0x11, len=2, offset=-4 (0xFC)
        // end: 0x00
        let bytes = [0x11, 0x08, 0x10, 0x11, 0x02, 0xFC, 0x00];
        let (extents, total) = parse_data_runs(&bytes, 0);
        assert_eq!(extents.len(), 2);
        assert_eq!(extents[0].lcn, 16);
        assert_eq!(extents[0].clusters, 8);
        assert_eq!(extents[1].lcn, 12);
        assert_eq!(extents[1].clusters, 2);
        assert_eq!(total, 10);
    }

    #[test]
    fn path_reconstruction() {
        let mut records = vec![None; 8];
        records[5] = Some(FileRec {
            name: "".into(), parent: 5, is_dir: true, size: 0, mtime: 0, attrs: 0,
        });
        records[6] = Some(FileRec {
            name: "Users".into(), parent: 5, is_dir: true, size: 0, mtime: 0, attrs: 0,
        });
        records[7] = Some(FileRec {
            name: "a.txt".into(), parent: 6, is_dir: false, size: 9, mtime: 0, attrs: 0,
        });
        let out = build_paths(&records, 'C');
        assert_eq!(out.len(), 2);
        assert!(out.iter().any(|f| f.path == "C:/Users/a.txt"));
    }
}
