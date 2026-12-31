//! 「＋ 添加待办」的小输入窗（v0.5 新增）：`CreateWindowExW` + `EDIT` 子控件 + 确定/取消按钮。
//!
//! 这是本版本唯一需要文本输入的地方（任务书要求：新 Win32 弹窗，Enter 确认 / Esc 取消）。
//!
//! 设计：
//! - 独立顶层窗（`WS_POPUP | WS_CAPTION | WS_SYSMENU` + `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`），
//!   按父窗 DPI 缩放（客户区 400×150 DIP），居中盖在岛上；
//! - 模态：本函数内跑**局部消息循环**（只阻塞输入期间），完成后返回；岛的消息在循环里照常派发；
//! - Enter = 确定 / Esc = 取消；确定时 trim 后为空 → 按取消处理（关闭窗口、不添加）；
//! - 关窗只用 `DestroyWindow`（绝不 `PostQuitMessage`，不会误退出 app）。

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
      AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
      GetClientRect, GetMessageW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsWindow, SetWindowTextW,
    LoadCursorW, RegisterClassW, SetForegroundWindow, SetWindowPos, ShowWindow, TranslateMessage,
    BN_CLICKED, BS_PUSHBUTTON, ES_AUTOHSCROLL, HWND_TOPMOST, IDC_ARROW, MSG, SW_SHOW, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_KEYDOWN,
    WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_GROUP,
    WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, HMENU,
};

// 系统未在 windows crate 暴露的 user32 函数：`SetFocus`（EDIT 初始焦点）。
#[link(name = "user32")]
unsafe extern "system" {
    fn SetFocus(hwnd: HWND) -> HWND;
}

const K_WINDOW_CLASS: &str = "MLandTodoInput";
/// v0.9.2：窗口标题 / 说明 / 按钮文字按当前界面语言现取（每次打开时取值）。
fn title_text() -> &'static str {
    crate::i18n::t(crate::i18n::K_TODO_TITLE)
}
const ID_EDIT: usize = 100;
const ID_OK: usize = 101;
const ID_CANCEL: usize = 102;
/// 客户区尺寸（DIP）：400×150。
const K_CLIENT_W_DIP: f32 = 400.0;
const K_CLIENT_H_DIP: f32 = 150.0;

/// 输入窗结果：`Some(text)` = 确定且非空；`None` = 取消 / 空文本确定 / 创建失败。
#[derive(Default)]
struct InputState {
    /// `None` = 还没结束；`Some(None)` = 取消/空；`Some(Some(text))` = 确定。
    result: Option<Option<String>>,
}

static mut STATE: InputState = InputState { result: None };
static mut EDIT_HWND: HWND = HWND(std::ptr::null_mut());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 读 EDIT 文本（含中文；空串 = 没输入）。
unsafe fn read_edit_text(edit: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(edit) }.max(0) as usize;
    if len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len + 1];
    let n = unsafe { GetWindowTextW(edit, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// 结束输入窗：记录结果并销毁窗口（消息循环检测到窗口不存在就退出）。
unsafe fn finish(hwnd: HWND, confirmed: bool) {
    let text = if confirmed { unsafe { read_edit_text(EDIT_HWND) } } else { String::new() };
    let trimmed = text.trim();
    let result = if confirmed && !trimmed.is_empty() { Some(trimmed.to_string()) } else { None };
    unsafe {
        STATE.result = Some(result);
        let _ = DestroyWindow(hwnd);
    }
    crate::logline!(
        "todo input closed confirmed={} has_text={}",
        confirmed as i32,
        trimmed.is_empty() as i32 ^ 1
    );
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as usize;
            let code = ((wp.0 >> 16) & 0xFFFF) as u32;
            if code == BN_CLICKED {
                match id {
                    ID_OK => unsafe { finish(hwnd, true) },
                    ID_CANCEL => unsafe { finish(hwnd, false) },
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe { finish(hwnd, false) };
            LRESULT(0)
        }
        WM_KEYDOWN => {
            // 焦点在 EDIT/BUTTON 上时按键先到子窗口；主循环会拦截 Enter/Esc，
            // 这里兜底处理窗口自己拿到键的情况（例如焦点在标题栏）。
            match wp.0 as u32 {
                v if v == VK_RETURN.0 as u32 => unsafe { finish(hwnd, true) },
                v if v == VK_ESCAPE.0 as u32 => unsafe { finish(hwnd, false) },
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// 注册窗口类（重复注册直接忽略：失败只可能是已注册）。
fn register_class(hinstance: HINSTANCE) {
    let class = wide(K_WINDOW_CLASS);
    let mut wc = unsafe { std::mem::zeroed::<WNDCLASSW>() };
    wc.lpfnWndProc = Some(wndproc);
    wc.hInstance = hinstance;
    wc.hCursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    wc.lpszClassName = PCWSTR::from_raw(class.as_ptr());
    unsafe {
        let _ = RegisterClassW(&wc);
    }
}

/// 打开输入窗（模态）→ `Some(trim 后非空文本)` / `None`。
///
/// `parent`：岛窗口（用来按 DPI 缩放 + 居中）；调用方负责在此期间屏蔽岛交互（`input_open`）。
  #[allow(static_mut_refs)] // 单线程 UI：模态期间只有本函数读写 STATE（与 main 的 APP 同一模式）。
  pub fn open(parent: HWND) -> Option<String> {
      open_prompt(parent, title_text(), crate::i18n::t(crate::i18n::K_TODO_PROMPT), "")
  }

  /// v0.25.0：通用文本输入窗（插件 input 组件用）：自定义标题/提示/初始值。
  #[allow(static_mut_refs)]
  pub fn open_prompt(parent: HWND, win_title: &str, prompt_text: &str, initial_text: &str) -> Option<String> {
      unsafe {
        STATE.result = None;
        EDIT_HWND = HWND(std::ptr::null_mut());
    }
    let hmodule = unsafe { GetModuleHandleW(PCWSTR::null()) }.unwrap_or_default();
    let hinstance: HINSTANCE = hmodule.into();
    register_class(hinstance);
    let scale = {
        let dpi = unsafe { GetDpiForWindow(parent) }.max(96);
        (dpi as f32 / 96.0).clamp(0.75, 4.0)
    };
    let cw = (K_CLIENT_W_DIP * scale).round() as i32;
    let ch = (K_CLIENT_H_DIP * scale).round() as i32;
    // 系统标题栏 + 边框算进外框尺寸，保证客户区恰好 400×150 DIP。
    let style = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0);
    let ex = WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0);
    let mut frame = RECT { left: 0, top: 0, right: cw, bottom: ch };
    unsafe {
        let _ = AdjustWindowRectEx(&mut frame, style, false, ex);
    }
    let (win_w, win_h) = ((frame.right - frame.left).max(cw), (frame.bottom - frame.top).max(ch));
    // 居中于岛窗口。
    let mut pr = RECT::default();
    unsafe {
        let _ = GetWindowRect(parent, &mut pr);
    }
    let px = pr.left + (pr.right - pr.left) / 2 - win_w / 2;
    let py = pr.top + (pr.bottom - pr.top) / 2 - win_h / 2;
    let class = wide(K_WINDOW_CLASS);
      let title = wide(if win_title.trim().is_empty() { "MLand" } else { win_title.trim() });
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            PCWSTR::from_raw(class.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            style,
            px,
            py,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance),
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        crate::logline!("todo input window create failed");
        return None;
    };
    // 子控件（坐标按客户区 DPI 缩放）。
    let s = |v: f32| (v * scale).round() as i32;
    let child = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0);
    let mk = |cls: &str, text: &str, ex_style: WINDOW_EX_STYLE, sty: u32, x: i32, y: i32, w: i32, h: i32, id: usize| -> HWND {
        let cls_w = wide(cls);
        let text_w = wide(text);
        unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR::from_raw(cls_w.as_ptr()),
                PCWSTR::from_raw(text_w.as_ptr()),
                WINDOW_STYLE(sty),
                x,
                y,
                w,
                h,
                Some(hwnd),
                Some(HMENU(id as *mut std::ffi::c_void)),
                Some(hinstance),
                None,
            )
        }
        .unwrap_or_default()
    };
    let mut cr = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut cr);
    }
    let (ccw, cch) = (cr.right.max(cw), cr.bottom.max(ch));
      let _label = mk(
          "STATIC",
          prompt_text,
        WINDOW_EX_STYLE(0),
        child.0,
        s(16.0),
        s(16.0),
        (ccw - s(32.0)).max(s(120.0)),
        s(20.0),
        ID_EDIT + 100,
    );
      let edit = mk(
          "EDIT",
          "",
        WS_EX_CLIENTEDGE,
        child.0 | ES_AUTOHSCROLL as u32,
        s(16.0),
        s(40.0),
        (ccw - s(32.0)).max(s(120.0)),
        s(28.0),
          ID_EDIT,
      );
      if !initial_text.is_empty() {
          let t = wide(initial_text);
          unsafe {
              let _ = SetWindowTextW(edit, PCWSTR::from_raw(t.as_ptr()));
          }
      }
    unsafe {
        EDIT_HWND = edit;
    }
    let btn_w = s(84.0);
    let btn_h = s(28.0);
    // Windows 惯例：确定在左、取消在右（靠右对齐排版）。
    let cancel_x = ccw - s(16.0) - btn_w;
    let ok_x = cancel_x - s(8.0) - btn_w;
    let btn_y = cch - s(16.0) - btn_h;
    let _ok = mk(
        "BUTTON",
        crate::i18n::t(crate::i18n::K_TODO_OK),
        WINDOW_EX_STYLE(0),
        child.0 | WS_TABSTOP.0 as u32 | WS_GROUP.0 as u32 | BS_PUSHBUTTON as u32,
        ok_x,
        btn_y,
        btn_w,
        btn_h,
        ID_OK,
    );
    let _cancel = mk(
        "BUTTON",
        crate::i18n::t(crate::i18n::K_TODO_CANCEL),
        WINDOW_EX_STYLE(0),
        child.0 | WS_TABSTOP.0 as u32 | BS_PUSHBUTTON as u32,
        cancel_x,
        btn_y,
        btn_w,
        btn_h,
        ID_CANCEL,
    );
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        // 初始焦点给 EDIT（拿不到焦点时用户点一下输入框即可）。
        SetFocus(edit);
    }
    crate::logline!(
        "todo input opened scale={:.2} client={}x{} win=({},{}) {}x{}",
        scale,
        cw,
        ch,
        px,
        py,
        win_w,
        win_h
    );
    // 局部消息循环：只阻塞输入期间；岛的消息照常派发（主循环不在这里，退出后继续）。
    let mut msg = MSG::default();
    loop {
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            break;
        }
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            // WM_QUIT：转交给外层消息循环（不能吞掉退出请求）。
            if ret.0 == 0 {
                unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        // 派发前拦截 Enter / Esc（EDIT 子控件不会替我们转成 IDOK/IDCANCEL）。
        if msg.message == WM_KEYDOWN {
            let vk = msg.wParam.0 as u32;
            if vk == VK_RETURN.0 as u32 {
                unsafe { finish(hwnd, true) };
                continue;
            }
            if vk == VK_ESCAPE.0 as u32 {
                unsafe { finish(hwnd, false) };
                continue;
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // 兜底：窗口可能还活着（WM_QUIT / 异常路径）→ 销毁，绝不泄漏顶层窗。
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    let result = unsafe { STATE.result.take() };
    unsafe {
        EDIT_HWND = HWND(std::ptr::null_mut());
    }
    match result.flatten() {
        Some(text) => {
            crate::logline!("todo input result=ok text_len={}", text.len());
            Some(text)
        }
        None => {
            crate::logline!("todo input result=cancel");
            None
        }
    }
}
