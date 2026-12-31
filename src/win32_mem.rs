//! 微信 Qt 辅助功能补丁所需的 Win32 进程/模块/内存访问封装（`wechat_channel` 私有依赖）。
//!
//! 设计约束（与 fly-island `win32/process_memory.rs` 同款，另加身份三元组复核）：
//! - 只操作**一个已校验身份**的进程：exe 路径 + 进程启动时间 + 模块基址，三者任一不符立即拒绝；
//! - 只写**目标 DLL 映射内、可写数据页**的单个字节，且写前先读回校验原值；
//! - 所有句柄 RAII 释放；`unsafe` 只出现在本文件，每处都写明满足的前置条件。
//!
//! 本模块由 `wechat_channel.rs` 通过 `#[path = "win32_mem.rs"] mod win32_mem;` 私有引入，
//! 因此接线方只需在 `main.rs` 声明 `mod wechat_channel;`，无需再声明第二个模块。

use std::{
    ffi::OsString,
    mem::size_of,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0},
    System::{
        Diagnostics::{
            Debug::{ReadProcessMemory, WriteProcessMemory},
            ToolHelp::{
                CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW,
                Process32NextW, MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE,
                TH32CS_SNAPPROCESS,
            },
        },
        Memory::{
            VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE, PAGE_READWRITE,
            PAGE_WRITECOPY,
        },
        Threading::{
            GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
            PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
        },
    },
};

/// 进程句柄（`Drop` 关闭）。
struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: 句柄由 OpenProcess 返回且只被本结构持有，此处关闭一次。
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: HANDLE 只是内核对象句柄（不透明指针），跨线程移动/共享不改变其语义；
// 关闭动作仍由唯一持有者执行，且 RemoteModule 的所有字段访问都在 Mutex 保护下。
unsafe impl Send for ProcessHandle {}

fn open_process(access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS, pid: u32) -> Option<ProcessHandle> {
    // SAFETY: OpenProcess 无指针参数；失败返回错误，成功句柄交给 RAII。
    unsafe { OpenProcess(access, false, pid) }.ok().map(ProcessHandle)
}

fn start_time_of(process: &ProcessHandle) -> Option<u64> {
    let mut started = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: 句柄以 QUERY_INFORMATION 打开（GetProcessTimes 接受），四个 FILETIME 输出都是可写局部变量。
    unsafe { GetProcessTimes(process.0, &mut started, &mut exited, &mut kernel, &mut user) }.ok()?;
    Some(((started.dwHighDateTime as u64) << 32) | started.dwLowDateTime as u64)
}

fn image_path_of(process: &ProcessHandle) -> Option<PathBuf> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: 句柄以 QUERY_LIMITED_INFORMATION 打开，缓冲区与长度均为本函数持有的可写内存。
    unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    }
    .ok()?;
    Some(PathBuf::from(OsString::from_wide(
        &buffer[..length as usize],
    )))
}

/// 进程启动时间（100 ns ticks since 1601-01-01 UTC）。用于区分“同一个 pid 的新进程”。
pub fn start_time(pid: u32) -> Option<u64> {
    let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid)?;
    start_time_of(&process)
}

/// 进程可执行文件完整路径。
pub fn image_path(pid: u32) -> Option<PathBuf> {
    let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, pid)?;
    image_path_of(&process)
}

/// 路径是否指向同一个文件（大小写不敏感；忽略 `\\?\` 前缀）。
pub fn same_path(left: &Path, right: &Path) -> bool {
    let normalize = |path: &Path| {
        let text = path.to_string_lossy();
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_lowercase()
    };
    normalize(left) == normalize(right)
}

/// 按 exe 文件名（大小写不敏感，如 `Weixin.exe`）枚举正在运行的进程 id。
pub fn running_process_ids(names: &[&str]) -> Vec<u32> {
    let mut result = Vec::new();
    // SAFETY: 快照无指针参数；失败时为无效句柄，下面的分支会提前返回。
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return result;
    };
    let snapshot = ProcessHandle(snapshot);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: 快照句柄有效，entry 可写且 dwSize 已设置。
    if unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_err() {
        return result;
    }
    loop {
        let name = entry.szExeFile.split(|&ch| ch == 0).next().unwrap_or(&[]);
        let name = String::from_utf16_lossy(name);
        if names.iter().any(|wanted| name.eq_ignore_ascii_case(wanted)) {
            result.push(entry.th32ProcessID);
        }
        // SAFETY: 同一个快照与可写 entry 在迭代期间保持有效。
        if unsafe { Process32NextW(snapshot.0, &mut entry) }.is_err() {
            break;
        }
    }
    result
}

fn find_module(pid: u32, name: &str) -> Option<(PathBuf, usize, usize)> {
    // SAFETY: 快照创建无指针参数；进程 id 来自已校验的窗口/进程。
    let snapshot = ProcessHandle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid) }.ok()?);
    let mut entry = MODULEENTRY32W {
        dwSize: size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: 快照有效，entry 可写且 dwSize 已设置。
    unsafe { Module32FirstW(snapshot.0, &mut entry) }.ok()?;
    loop {
        let module = entry.szModule.split(|&ch| ch == 0).next()?;
        if String::from_utf16_lossy(module).eq_ignore_ascii_case(name) {
            let path = entry.szExePath.split(|&ch| ch == 0).next()?;
            return Some((
                PathBuf::from(OsString::from_wide(path)),
                entry.modBaseAddr as usize,
                entry.modBaseSize as usize,
            ));
        }
        // SAFETY: 同一快照与可写 entry 有效直到迭代结束。
        unsafe { Module32NextW(snapshot.0, &mut entry) }.ok()?;
    }
}

/// 一个已定位并校验过的远程 DLL 映射。
pub struct RemoteModule {
    process: ProcessHandle,
    pid: u32,
    path: PathBuf,
    pub started_at: u64,
    base: usize,
    size: usize,
}

impl RemoteModule {
    /// 打开 `pid` 中由 `executable` 加载的 `module`，并校验 exe 路径 + 启动时间 + 模块归属。
    pub fn open(pid: u32, executable: &Path, module: &str) -> Option<Self> {
        let access = PROCESS_QUERY_INFORMATION
            | PROCESS_SYNCHRONIZE
            | PROCESS_VM_OPERATION
            | PROCESS_VM_READ
            | PROCESS_VM_WRITE;
        let process = open_process(access, pid)?;
        let image = image_path_of(&process)?;
        if !same_path(&image, executable) {
            return None;
        }
        let started_at = start_time_of(&process)?;
        let (path, base, size) = find_module(pid, module)?;
        let executable_dir = executable.parent()?;
        let module_dir = path.parent()?;
        // 安装布局：DLL 与 exe 同目录，或位于 exe 下的一级版本子目录（Weixin 4.x）。
        if !same_path(module_dir, executable_dir)
            && !module_dir
                .parent()
                .is_some_and(|parent| same_path(parent, executable_dir))
        {
            return None;
        }
        let remote = Self {
            process,
            pid,
            path,
            started_at,
            base,
            size,
        };
        // 模块快照以 pid 为键：进程在枚举期间退出时，其 pid 可能已被新进程复用。
        (!remote.exited()).then_some(remote)
    }

    pub fn exited(&self) -> bool {
        // SAFETY: 句柄持有 SYNCHRONIZE 权限，0 超时只查询信号状态。
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_OBJECT_0 }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn base(&self) -> u64 {
        self.base as u64
    }

    /// 进程启动时间 + DLL 基址是否仍与打开时一致（写前必须复核）。
    pub fn verify_identity(&self) -> bool {
        if self.exited() {
            return false;
        }
        let Some(current) = start_time(self.pid) else {
            return false;
        };
        if current != self.started_at {
            return false;
        }
        find_module(self.pid, module_name(&self.path))
            .is_some_and(|(path, base, size)| {
                base == self.base && size == self.size && same_path(&path, &self.path)
            })
    }

    /// 读取模块内 RVA 处的 `N` 个字节。
    pub fn read<const N: usize>(&self, rva: u32) -> Option<[u8; N]> {
        let address = self.address(rva, N)?;
        let mut buffer = [0u8; N];
        let mut read = 0usize;
        // SAFETY: 内核校验远程地址；buffer 可写 N 字节，长度 N 由类型保证。
        unsafe {
            ReadProcessMemory(
                self.process.0,
                address as *const core::ffi::c_void,
                buffer.as_mut_ptr().cast(),
                N,
                Some(&mut read),
            )
        }
        .ok()?;
        (read == N).then_some(buffer)
    }

    /// 读取模块内 RVA 处的变长字节（仅用于小段校验数据）。
    pub fn read_vec(&self, rva: u32, length: usize) -> Option<Vec<u8>> {
        let address = self.address(rva, length)?;
        let mut buffer = vec![0u8; length];
        let mut read = 0usize;
        // SAFETY: 同上；buffer 可写 length 字节。
        unsafe {
            ReadProcessMemory(
                self.process.0,
                address as *const core::ffi::c_void,
                buffer.as_mut_ptr().cast(),
                length,
                Some(&mut read),
            )
        }
        .ok()?;
        (read == length).then_some(buffer)
    }

    /// 比较后把目标 DLL 可写数据页里的一个字节从 `before` 改成 `after`。
    pub fn set_data_byte(&self, rva: u32, before: u8, after: u8) -> bool {
        let Some(address) = self.address(rva, 1) else {
            return false;
        };
        let mut memory = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: VirtualQueryEx 接收有效输出缓冲区并校验远程地址。
        let queried = unsafe {
            VirtualQueryEx(
                self.process.0,
                Some(address as *const core::ffi::c_void),
                &mut memory,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0
            || memory.AllocationBase as usize != self.base
            || memory.Type != MEM_IMAGE
            || memory.State != MEM_COMMIT
            || ![PAGE_READWRITE, PAGE_WRITECOPY].contains(&memory.Protect)
            || self.read::<1>(rva) != Some([before])
        {
            return false;
        }
        let mut written = 0usize;
        // SAFETY: 内核校验目标进程中的地址；&after 是 1 字节有效来源。
        let result = unsafe {
            WriteProcessMemory(
                self.process.0,
                address as *const core::ffi::c_void,
                std::ptr::from_ref(&after).cast(),
                1,
                Some(&mut written),
            )
        };
        result.is_ok() && written == 1
    }

    fn address(&self, rva: u32, length: usize) -> Option<usize> {
        let offset = rva as usize;
        (offset.checked_add(length)? <= self.size).then(|| self.base.checked_add(offset))?
    }
}

fn module_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Weixin.dll")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_process_has_a_start_time_and_a_path() {
        let pid = std::process::id();
        assert!(start_time(pid).is_some_and(|ticks| ticks > 0));
        assert_eq!(start_time(u32::MAX), None);
        let image = image_path(pid).expect("current image path");
        assert!(image.is_file());
    }

    #[test]
    fn same_path_ignores_case_and_the_extended_prefix() {
        assert!(same_path(
            Path::new(r"\\?\C:\Tencent\Weixin\Weixin.exe"),
            Path::new(r"c:\tencent\weixin\weixin.EXE")
        ));
        assert!(!same_path(
            Path::new(r"C:\Tencent\Weixin\Weixin.exe"),
            Path::new(r"C:\Tencent\Weixin\WeChat.exe")
        ));
    }

    #[test]
    fn running_process_ids_are_empty_for_unknown_names() {
        assert!(running_process_ids(&["definitely-not-a-real-process.exe"]).is_empty());
    }
}
