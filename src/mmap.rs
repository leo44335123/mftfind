//! 零依赖内存映射文件封装。
//! Windows 下用 kernel32 的 CreateFileMappingW/MapViewOfFile，避免把 239MB 索引整块读入用户态；
//! 非 Windows 平台回退到 std::fs::read（本工具面向 NTFS，仅作可移植性兜底）。

use std::path::Path;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const PAGE_READONLY: u32 = 0x0000_0002;
    const FILE_MAP_READ: u32 = 0x0000_0004;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *mut c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
        fn GetFileSizeEx(h_file: *mut c_void, lp_file_size: *mut i64) -> i32;
        fn CreateFileMappingW(
            h_file: *mut c_void,
            lp_attributes: *mut c_void,
            fl_protect: u32,
            dw_maximum_size_high: u32,
            dw_maximum_size_low: u32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            h_file_mapping_object: *mut c_void,
            dw_desired_access: u32,
            dw_file_offset_high: u32,
            dw_file_offset_low: u32,
            dw_number_of_bytes_to_map: usize,
        ) -> *const u8;
        fn UnmapViewOfFile(lp_base_address: *const u8) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub struct Mmap {
        ptr: *const u8,
        len: usize,
        map: *mut c_void,
        file: *mut c_void,
    }

    impl Mmap {
        pub fn open(path: &Path) -> Result<Self, String> {
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let file = CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ,
                    std::ptr::null_mut(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                );
                if file.is_null() || file as usize == usize::MAX {
                    return Err(format!("CreateFileW 失败: {}", std::io::Error::last_os_error()));
                }
                let mut size: i64 = 0;
                if GetFileSizeEx(file, &mut size) == 0 || size <= 0 {
                    CloseHandle(file);
                    return Err("无法获取索引文件大小".to_owned());
                }
                let map = CreateFileMappingW(
                    file,
                    std::ptr::null_mut(),
                    PAGE_READONLY,
                    0,
                    0,
                    std::ptr::null(),
                );
                if map.is_null() {
                    CloseHandle(file);
                    return Err(format!("CreateFileMappingW 失败: {}", std::io::Error::last_os_error()));
                }
                let ptr = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
                if ptr.is_null() {
                    CloseHandle(map);
                    CloseHandle(file);
                    return Err(format!("MapViewOfFile 失败: {}", std::io::Error::last_os_error()));
                }
                Ok(Mmap { ptr, len: size as usize, map, file })
            }
        }

        pub fn as_slice(&self) -> &[u8] {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    // 映射为只读，跨线程共享不可变切片是安全的。
    unsafe impl Send for Mmap {}
    unsafe impl Sync for Mmap {}

    impl Drop for Mmap {
        fn drop(&mut self) {
            unsafe {
                UnmapViewOfFile(self.ptr);
                CloseHandle(self.map);
                CloseHandle(self.file);
            }
        }
    }
}

/// 统一 backing：Windows 走 mmap，其它平台走 owned Vec。
pub enum Backing {
    #[cfg(windows)]
    Mapped(win::Mmap),
    #[allow(dead_code)] // Windows 下走 Mmap；非 Windows 平台使用
    Owned(Vec<u8>),
}

impl Backing {
    pub fn open(path: &Path) -> Result<Self, String> {
        #[cfg(windows)]
        {
            Ok(Backing::Mapped(win::Mmap::open(path)?))
        }
        #[cfg(not(windows))]
        {
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            Ok(Backing::Owned(data))
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        match self {
            #[cfg(windows)]
            Backing::Mapped(m) => m.as_slice(),
            Backing::Owned(v) => v,
        }
    }
}
