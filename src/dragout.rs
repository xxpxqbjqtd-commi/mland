//! v0.16.1：从岛内「剪贴板」页把文件 / 文本**拖出去**（OLE 拖放源：`IDataObject` + `IDropSource` + `DoDragDrop`）。
//!
//! - 文件行（`拖入` / `文件`）→ `IDataObject` 提供 `CF_HDROP`（`DROPFILES` + UTF-16 路径双 NUL 结尾，`TYMED_HGLOBAL`）；
//!   拖到资源管理器 / 桌面 / 支持文件拖放的 App → 复制文件（`DROPEFFECT_COPY`，不移动/不删除原文件）。
//! - 文本行 → 提供 `CF_UNICODETEXT`；拖到编辑器 / 终端等 → 粘贴文本。
//! - `EnumFormatEtc(DATADIR_GET)` 列出当前对象支持的格式；`QueryGetData`/`GetData` 校验 `lindex=-1`、
//!   `DVASPECT_CONTENT`、`TYMED_HGLOBAL`。`GetData` 每次新建全局内存块，所有权随 `STGMEDIUM` 交给目标
//!   （`ReleaseStgMedium` 释放；失败由目标/系统处理）。
//! - `IDropSource::QueryContinueDrag`：Esc → 取消；左右键都松开 → 放下；否则继续；`GiveFeedback` → 默认拖放光标。
//! - 不调用 `OleInitialize` 以外任何全局状态；`DoDragDrop` 在 UI 线程执行（阻塞直到放下/取消，期间由 OLE 消息循环驱动）。

use std::cell::Cell;

use windows::core::{implement, BOOL, HRESULT};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_INVALIDARG, E_NOTIMPL, HGLOBAL, HWND, S_FALSE, S_OK,
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IDataObject, IDataObject_Impl, IEnumFORMATETC,
    IEnumFORMATETC_Impl, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropSource,
    IDropSource_Impl,
};
use windows::Win32::System::SystemServices::{MODIFIERKEYS_FLAGS, MK_LBUTTON, MK_RBUTTON};
use windows::Win32::UI::Shell::DROPFILES;

/// 单条拖出最多携带的路径数（与 `clipboard::K_MAX_FILES` 一致）。
const K_MAX_PATHS: usize = 20;
/// 单条文本拖出最多携带的字符数（与 `clipboard::K_MAX_TEXT_CHARS` 一致）。
const K_MAX_TEXT_CHARS: usize = 4000;

fn alloc_hdrop(paths: &[String]) -> Option<HGLOBAL> {
    let wides: Vec<Vec<u16>> = paths
        .iter()
        .take(K_MAX_PATHS)
        .map(|p| p.encode_utf16().chain(std::iter::once(0)).collect())
        .collect();
    if wides.is_empty() {
        return None;
    }
    let header = std::mem::size_of::<DROPFILES>();
    let payload: usize = wides.iter().map(|w| w.len() * 2).sum::<usize>() + 2;
    let total = header + payload;
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, total).ok()?;
        let p = GlobalLock(hglobal);
        if p.is_null() {
            return None;
        }
        let df = DROPFILES {
            pFiles: header as u32,
            pt: windows::Win32::Foundation::POINT { x: 0, y: 0 },
            fNC: false.into(),
            fWide: true.into(),
        };
        std::ptr::write(p as *mut DROPFILES, df);
        let mut off = header;
        for w in &wides {
            let b = w.len() * 2;
            std::ptr::copy_nonoverlapping(w.as_ptr() as *const u8, (p as *mut u8).add(off), b);
            off += b;
        }
        *(p as *mut u8).add(off) = 0;
        *(p as *mut u8).add(off + 1) = 0;
        let _ = GlobalUnlock(hglobal);
        Some(hglobal)
    }
}

fn alloc_wide(s: &str) -> Option<HGLOBAL> {
    let wide: Vec<u16> = s.encode_utf16().take(K_MAX_TEXT_CHARS).chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes).ok()?;
        let p = GlobalLock(hglobal);
        if p.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, p as *mut u8, bytes);
        let _ = GlobalUnlock(hglobal);
        Some(hglobal)
    }
}

fn formatetc(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// 拖出数据对象（文件与/或文本）。`#[implement(IDataObject)]` 生成 COM 胶水；内部只需实现 `IDataObject_Impl`。
#[implement(IDataObject)]
struct ClipDragData {
    paths: Vec<String>,
    text: Option<String>,
}

impl ClipDragData {
    fn supports(&self, cf: u16) -> bool {
        (cf == CF_HDROP.0 && !self.paths.is_empty())
            || (cf == CF_UNICODETEXT.0 && self.text.is_some())
    }

    fn formats(&self) -> Vec<u16> {
        let mut v = Vec::new();
        if !self.paths.is_empty() {
            v.push(CF_HDROP.0);
        }
        if self.text.is_some() {
            v.push(CF_UNICODETEXT.0);
        }
        v
    }

    fn hglobal_for(&self, cf: u16) -> Option<HGLOBAL> {
        if cf == CF_HDROP.0 && !self.paths.is_empty() {
            alloc_hdrop(&self.paths)
        } else if cf == CF_UNICODETEXT.0 {
            self.text.as_deref().and_then(alloc_wide)
        } else {
            None
        }
    }
}

impl IDataObject_Impl for ClipDragData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let f = unsafe { &*pformatetcin };
        if f.lindex != -1
            || f.dwAspect != DVASPECT_CONTENT.0
            || (f.tymed & TYMED_HGLOBAL.0 as u32) == 0
            || !self.supports(f.cfFormat)
        {
            if self.supports(f.cfFormat) {
                crate::logline!(
                    "drag data GetData reject cf={} tymed=0x{:X} aspect={} lindex={}",
                    f.cfFormat,
                    f.tymed,
                    f.dwAspect,
                    f.lindex
                );
            }
            return Err(DV_E_FORMATETC.into());
        }
        let Some(hglobal) = self.hglobal_for(f.cfFormat) else {
            return Err(E_INVALIDARG.into());
        };
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hglobal },
            pUnkForRelease: std::mem::ManuallyDrop::new(None::<windows::core::IUnknown>),
        })
    }

    fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        let f = unsafe { &*pformatetc };
        if f.lindex == -1
            && f.dwAspect == DVASPECT_CONTENT.0
            && (f.tymed & TYMED_HGLOBAL.0 as u32) != 0
            && self.supports(f.cfFormat)
        {
            S_OK
        } else {
            if self.supports(f.cfFormat) {
                crate::logline!(
                    "drag data QueryGetData reject cf={} tymed=0x{:X} aspect={} lindex={}",
                    f.cfFormat,
                    f.tymed,
                    f.dwAspect,
                    f.lindex
                );
            }
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(&self, _pformatectin: *const FORMATETC, _pformatectout: *mut FORMATETC) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: BOOL,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        Ok(ClipFormatEnum { formats: self.formats(), pos: Cell::new(0) }.into())
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: windows::core::Ref<'_, windows::Win32::System::Com::IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(E_NOTIMPL.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<windows::Win32::System::Com::IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}

/// `IEnumFORMATETC`：按 `ClipDragData::formats()` 列出支持的格式（拖放目标常用它发现 CF_HDROP）。
#[implement(IEnumFORMATETC)]
struct ClipFormatEnum {
    formats: Vec<u16>,
    pos: Cell<usize>,
}

impl IEnumFORMATETC_Impl for ClipFormatEnum_Impl {
    fn Next(&self, celt: u32, rgelt: *mut FORMATETC, pceltfetched: *mut u32) -> HRESULT {
        if rgelt.is_null() {
            return E_INVALIDARG;
        }
        let mut fetched = 0usize;
        let mut i = self.pos.get();
        while fetched < celt as usize && i < self.formats.len() {
            unsafe {
                *rgelt.add(fetched) = formatetc(self.formats[i]);
            }
            fetched += 1;
            i += 1;
        }
        self.pos.set(i);
        if !pceltfetched.is_null() {
            unsafe {
                *pceltfetched = fetched as u32;
            }
        }
        if fetched == celt as usize {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> windows::core::Result<()> {
        let next = self.pos.get().saturating_add(celt as usize);
        if next > self.formats.len() {
            return Err(S_FALSE.into());
        }
        self.pos.set(next);
        Ok(())
    }

    fn Reset(&self) -> windows::core::Result<()> {
        self.pos.set(0);
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumFORMATETC> {
        Ok(ClipFormatEnum { formats: self.formats.clone(), pos: Cell::new(self.pos.get()) }.into())
    }
}

/// 拖放源：Esc 取消、左右键都松开 → 放下、其余继续；使用系统默认拖放光标。
#[implement(IDropSource)]
struct ClipDropSource;

impl IDropSource_Impl for ClipDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        let mk = grfkeystate.0;
        if (mk & MK_LBUTTON.0) == 0 && (mk & MK_RBUTTON.0) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 开始一次 OLE 拖出（阻塞直到放下/取消）。返回 `(DoDragDrop HRESULT 原始值, 最终 DROPEFFECT)`。
/// - `paths` 非空 → 提供 CF_HDROP（允许 `DROPEFFECT_COPY`；不删除源文件）；
/// - `text` 为 `Some` → 同时提供 CF_UNICODETEXT（文本行拖出）。
pub fn drag_out(_hwnd: HWND, paths: &[String], text: Option<&str>) -> (i32, u32) {
    if paths.is_empty() && text.is_none() {
        return (0, 0);
    }
    let data = ClipDragData {
        paths: paths.iter().take(K_MAX_PATHS).cloned().collect(),
        text: text.map(|t| t.chars().take(K_MAX_TEXT_CHARS).collect()),
    };
    let data_obj: IDataObject = data.into();
    let drop_src: IDropSource = ClipDropSource.into();
    let mut effect = DROPEFFECT_NONE;
    let hr = unsafe { DoDragDrop(&data_obj, &drop_src, DROPEFFECT_COPY, &mut effect) };
    (hr.0, effect.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::System::Memory::GlobalSize;
    use windows::Win32::System::Ole::ReleaseStgMedium;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    fn query(obj: &IDataObject, cf: u16, tymed: u32, aspect: u32, lindex: i32) -> HRESULT {
        let mut f = formatetc(cf);
        f.tymed = tymed;
        f.dwAspect = aspect;
        f.lindex = lindex;
        unsafe { obj.QueryGetData(&f as *const FORMATETC) }
    }

    fn get_hglobal(obj: &IDataObject, cf: u16) -> HGLOBAL {
        let f = formatetc(cf);
        let st = unsafe { obj.GetData(&f as *const FORMATETC) }.expect("GetData");
        assert_eq!(st.tymed, TYMED_HGLOBAL.0 as u32);
        unsafe { st.u.hGlobal }
    }

    #[test]
    fn files_data_object_exposes_cf_hdrop() {
        let a = "C:\\tmp\\a.txt".to_string();
        let b = "C:\\tmp\\b c.txt".to_string();
        let obj: IDataObject = ClipDragData { paths: vec![a.clone(), b.clone()], text: None }.into();
        assert_eq!(query(&obj, CF_HDROP.0, TYMED_HGLOBAL.0 as u32, DVASPECT_CONTENT.0, -1), S_OK);
        // 不支持的格式 / 错误 tymed / 错误 aspect / 非 -1 lindex → DV_E_FORMATETC。
        assert_eq!(query(&obj, CF_UNICODETEXT.0, TYMED_HGLOBAL.0 as u32, DVASPECT_CONTENT.0, -1), DV_E_FORMATETC);
        assert_eq!(query(&obj, CF_HDROP.0, 0, DVASPECT_CONTENT.0, -1), DV_E_FORMATETC);
        assert_eq!(query(&obj, CF_HDROP.0, TYMED_HGLOBAL.0 as u32, 0, -1), DV_E_FORMATETC);
        assert_eq!(query(&obj, CF_HDROP.0, TYMED_HGLOBAL.0 as u32, DVASPECT_CONTENT.0, 0), DV_E_FORMATETC);
        let f = formatetc(CF_HDROP.0);
        let mut st = unsafe { obj.GetData(&f as *const FORMATETC) }.expect("GetData hdrop");
        let hg = unsafe { st.u.hGlobal };
        assert!(unsafe { GlobalSize(hg) } > 20);
        let hdrop = HDROP(hg.0);
        let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
        assert_eq!(count, 2);
        let len = unsafe { DragQueryFileW(hdrop, 0, None) } as usize;
        let mut buf = vec![0u16; len + 1];
        let got = unsafe { DragQueryFileW(hdrop, 0, Some(&mut buf)) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..got]), a);
        let len2 = unsafe { DragQueryFileW(hdrop, 1, None) } as usize;
        let mut buf2 = vec![0u16; len2 + 1];
        let got2 = unsafe { DragQueryFileW(hdrop, 1, Some(&mut buf2)) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf2[..got2]), b);
        unsafe { ReleaseStgMedium(&mut st) };
        // 释放后 hGlobal 不应再被使用；这里只确认没有双重释放崩溃（由 ReleaseStgMedium 负责）。
    }

    #[test]
    fn text_data_object_exposes_cf_unicodetext() {
        let obj: IDataObject = ClipDragData { paths: vec![], text: Some("剪贴板 drag-out 文本".into()) }.into();
        assert_eq!(query(&obj, CF_UNICODETEXT.0, TYMED_HGLOBAL.0 as u32, DVASPECT_CONTENT.0, -1), S_OK);
        assert_eq!(query(&obj, CF_HDROP.0, TYMED_HGLOBAL.0 as u32, DVASPECT_CONTENT.0, -1), DV_E_FORMATETC);
        let mut st = unsafe { obj.GetData(&formatetc(CF_UNICODETEXT.0) as *const FORMATETC) }.expect("GetData text");
        let p = unsafe { GlobalLock(st.u.hGlobal) };
        assert!(!p.is_null());
        let mut len = 0usize;
        unsafe {
            while *(p as *const u16).add(len) != 0 && len < 10_000 {
                len += 1;
            }
        }
        let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p as *const u16, len) });
        unsafe {
            let _ = GlobalUnlock(st.u.hGlobal);
        }
        assert_eq!(s, "剪贴板 drag-out 文本");
        unsafe { ReleaseStgMedium(&mut st) };
    }

    #[test]
    fn enum_formatetc_lists_supported_formats() {
        let obj: IDataObject = ClipDragData {
            paths: vec!["C:\\x".into()],
            text: Some("hi".into()),
        }
        .into();
        let en = unsafe { obj.EnumFormatEtc(DATADIR_GET.0 as u32) }.expect("EnumFormatEtc");
        let mut arr = [FORMATETC::default(); 4];
        let mut fetched = 0u32;
        let hr = unsafe { en.Next(&mut arr, Some(&mut fetched)) };
        assert_eq!(hr, S_FALSE);
        assert_eq!(fetched, 2);
        assert_eq!(arr[0].cfFormat, CF_HDROP.0);
        assert_eq!(arr[1].cfFormat, CF_UNICODETEXT.0);
        assert_eq!(arr[0].tymed, TYMED_HGLOBAL.0 as u32);
        assert_eq!(arr[0].lindex, -1);
        // Skip / Reset / Clone 基本语义。
        unsafe { en.Reset() }.unwrap();
        unsafe { en.Skip(1) }.unwrap();
        let mut one = [FORMATETC::default(); 1];
        let mut n = 0u32;
        assert_eq!(unsafe { en.Next(&mut one, Some(&mut n)) }, S_OK);
        assert_eq!(one[0].cfFormat, CF_UNICODETEXT.0);
        // 不支持的方向 → E_NOTIMPL。
        assert!(unsafe { obj.EnumFormatEtc(2) }.is_err());
        let _ = POINT { x: 0, y: 0 };
    }
}
