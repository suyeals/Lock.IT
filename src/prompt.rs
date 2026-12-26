//! The always-on-top PIN window. Plain Win32 so it works even while the main
//! window is hidden or was never opened.

use crate::engine::{self, Event};
use std::cell::RefCell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArcI, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath,
    GdipDeletePen, GdipDrawPath, GdipFillPath, GdipSetSmoothingMode, GdiplusStartup,
    GdiplusStartupInput, SmoothingModeAntiAlias, UnitPixel,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_LIMITTEXT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const ID_EDIT: usize = 100;
const ID_OK: usize = 1; // IDOK, so Enter submits
const W: i32 = 380;
const H: i32 = 286;

#[derive(Clone, Copy)]
struct Colors {
    bg: u32,
    field: u32,
    border: u32,
    text: u32,
    muted: u32,
    error: u32,
    accent: u32,
    pressed: u32,
    disabled: u32,
}

const fn rgb(v: u32) -> u32 {
    (v & 0xff) << 16 | (v & 0xff00) | v >> 16
}
const DARK: Colors = Colors {
    bg: rgb(0x1b1f27),
    field: rgb(0x262b35),
    border: rgb(0x454d5c),
    text: rgb(0xeef1f6),
    muted: rgb(0xa9b2c1),
    error: rgb(0xff9a8f),
    accent: rgb(0x7450c8),
    pressed: rgb(0x5d3ea8),
    disabled: rgb(0x3a414e),
};
const LIGHT: Colors = Colors {
    bg: rgb(0xffffff),
    field: rgb(0xf5f7fa),
    border: rgb(0xb9c2cf),
    text: rgb(0x1a2130),
    muted: rgb(0x566174),
    error: rgb(0xb3261e),
    accent: rgb(0x5f3bb3),
    pressed: rgb(0x4b2d92),
    disabled: rgb(0x9aa5b5),
};

struct View {
    heading: String,
    message: String,
    action: &'static str,
    error: bool,
    colors: Colors,
    dpi: i32,
    icon: Option<HICON>,
    field_brush: HBRUSH,
    big: HFONT,
    normal: HFONT,
    pin: HFONT,
}

impl View {
    fn px(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }
    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: self.px(x),
            top: self.px(y),
            right: self.px(x + w),
            bottom: self.px(y + h),
        }
    }
    fn make_fonts(&mut self) {
        self.drop_fonts();
        self.big = font(self.px(21), 600);
        self.normal = font(self.px(14), 400);
        self.pin = font(self.px(20), 600);
    }
    fn drop_fonts(&mut self) {
        for f in [self.big, self.normal, self.pin] {
            if !f.is_invalid() {
                unsafe {
                    let _ = DeleteObject(f.into());
                }
            }
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.drop_fonts();
        unsafe {
            let _ = DeleteObject(self.field_brush.into());
            if let Some(i) = self.icon {
                let _ = DestroyIcon(i);
            }
        }
    }
}

fn font(height: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

thread_local! {
    /// Borrowed only around GDI calls, which never re-enter the window procedure.
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

pub struct Prompt {
    pub hwnd: HWND,
    edit: HWND,
    button: HWND,
}

impl Prompt {
    /// Without `exe_path` it shows the Lock.IT icon.
    pub fn open(
        heading: &str,
        title: &str,
        exe_path: Option<&str>,
        message: &str,
        action: &'static str,
        dark: bool,
    ) -> Option<Self> {
        unsafe {
            let inst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            let class_name = crate::config::instance_name("LockITPrompt");
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: inst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: engine::app_icon(32),
                hIconSm: engine::app_icon(16),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&class); // fails harmlessly after the first time

            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
            let (mut dx, mut dy) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(monitor, &mut mi);

            let colors = if dark { DARK } else { LIGHT };
            let mut view = View {
                heading: heading.to_owned(),
                message: message.to_owned(),
                action,
                error: false,
                colors,
                dpi: dx as i32,
                icon: crate::win::exe_hicon(
                    exe_path.unwrap_or(&crate::win::own_exe().to_string_lossy()),
                ),
                field_brush: CreateSolidBrush(COLORREF(colors.field)),
                big: HFONT::default(),
                normal: HFONT::default(),
                pin: HFONT::default(),
            };
            view.make_fonts();
            let mut r = view.rect(0, 0, W, H);
            VIEW.with(|v| *v.borrow_mut() = Some(view));

            let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, WS_EX_TOPMOST, dx);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let a = mi.rcWork;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                &class_name,
                &HSTRING::from(title),
                style,
                (a.left + a.right - w) / 2,
                (a.top + a.bottom - h) / 2,
                w,
                h,
                None,
                None,
                Some(inst),
                None,
            )
            .ok()?;
            let on: i32 = dark as i32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &on as *const _ as *const _,
                4,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &DWMWCP_ROUND as *const _ as *const _,
                4,
            );
            let edit_style = WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WINDOW_STYLE((ES_PASSWORD | ES_CENTER | ES_NUMBER) as u32);
            let edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                edit_style,
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(ID_EDIT as *mut _)),
                Some(inst),
                None,
            )
            .ok()?;
            let button = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                &HSTRING::from(action),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(ID_OK as *mut _)),
                Some(inst),
                None,
            )
            .ok()?;
            SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(12)), None);
            layout(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let p = Self { hwnd, edit, button };
            p.focus();
            Some(p)
        }
    }

    /// Windows only lets the app that received the last input take the
    /// foreground, so on refusal send one unassigned key and try again.
    pub fn focus(&self) {
        unsafe {
            if !SetForegroundWindow(self.hwnd).as_bool() || GetForegroundWindow() != self.hwnd {
                let key = |flags| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0xE8),
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                };
                SendInput(
                    &[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)],
                    size_of::<INPUT>() as i32,
                );
                let _ = SetForegroundWindow(self.hwnd);
            }
            let _ = SetFocus(Some(self.edit));
        }
    }

    pub fn take_text(&self) -> String {
        let mut buf = [0u16; 32];
        let n = unsafe { GetWindowTextW(self.edit, &mut buf) } as usize;
        unsafe {
            let _ = SetWindowTextW(self.edit, w!(""));
        }
        String::from_utf16_lossy(&buf[..n])
    }

    pub fn set_message(&self, text: &str, error: bool) {
        VIEW.with(|v| {
            if let Some(v) = v.borrow_mut().as_mut() {
                v.message = text.to_owned();
                v.error = error;
            }
        });
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Returns true if that was a change.
    pub fn set_enabled(&self, on: bool) -> bool {
        unsafe {
            if IsWindowEnabled(self.edit).as_bool() == on {
                return false;
            }
            let _ = EnableWindow(self.edit, on);
            let _ = EnableWindow(self.button, on);
            if on {
                let _ = SetFocus(Some(self.edit));
            }
            true
        }
    }

    pub fn refuse_close(&self) {
        unsafe {
            let _ = MessageBeep(MB_ICONWARNING);
        }
        self.set_message("Enter the app lock PIN to open this app.", false);
        self.focus();
    }

    /// Handles Tab and Enter inside the prompt.
    pub fn dialog_message(hwnd: HWND, msg: &MSG) -> bool {
        unsafe { IsDialogMessageW(hwnd, msg).as_bool() }
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        VIEW.with(|v| v.borrow_mut().take());
    }
}

fn with_view<T>(f: impl FnOnce(&View) -> T) -> Option<T> {
    VIEW.with(|v| v.try_borrow().ok()?.as_ref().map(f))
}

fn layout(hwnd: HWND) {
    let Some((field, button, pin)) = with_view(|v| {
        (
            v.rect(44, 176, W - 88, 26),
            v.rect(32, 224, W - 64, 38),
            v.pin,
        )
    }) else {
        return;
    };
    unsafe {
        for (id, r) in [(ID_EDIT, field), (ID_OK, button)] {
            if let Ok(c) = GetDlgItem(Some(hwnd), id as i32) {
                let _ = SetWindowPos(
                    c,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if id == ID_EDIT {
                    SendMessageW(c, WM_SETFONT, Some(WPARAM(pin.0 as usize)), Some(LPARAM(1)));
                }
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// A rounded box with smooth edges, which plain GDI can't draw.
unsafe fn fill(dc: HDC, r: RECT, color: u32, border: u32, radius: i32) {
    static START: std::sync::Once = std::sync::Once::new();
    let argb = |c: u32| 0xff00_0000 | rgb(c);
    unsafe {
        START.call_once(|| {
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            GdiplusStartup(&mut 0, &input, std::ptr::null_mut());
        });
        let (mut g, mut path) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut brush, mut pen) = (std::ptr::null_mut(), std::ptr::null_mut());
        GdipCreateFromHDC(dc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipCreatePath(FillModeAlternate, &mut path);
        let (d, right, bottom) = (radius * 2, r.right - 1, r.bottom - 1);
        GdipAddPathArcI(path, r.left, r.top, d, d, 180.0, 90.0);
        GdipAddPathArcI(path, right - d, r.top, d, d, 270.0, 90.0);
        GdipAddPathArcI(path, right - d, bottom - d, d, d, 0.0, 90.0);
        GdipAddPathArcI(path, r.left, bottom - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
        GdipCreateSolidFill(argb(color), &mut brush);
        GdipCreatePen1(argb(border), 1.0, UnitPixel, &mut pen);
        GdipFillPath(g, brush as *mut _, path);
        GdipDrawPath(g, pen, path);
        GdipDeleteBrush(brush as *mut _);
        GdipDeletePen(pen);
        GdipDeletePath(path);
        GdipDeleteGraphics(g);
    }
}

unsafe fn text(dc: HDC, s: &str, mut r: RECT, font: HFONT, color: u32, format: DRAW_TEXT_FORMAT) {
    unsafe {
        let old = SelectObject(dc, font.into());
        SetTextColor(dc, COLORREF(color));
        SetBkMode(dc, TRANSPARENT);
        let mut buf: Vec<u16> = s.encode_utf16().collect();
        DrawTextW(dc, &mut buf, &mut r, format | DT_CENTER | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

unsafe fn paint(v: &View, dc: HDC, client: RECT) {
    unsafe {
        let bg = CreateSolidBrush(COLORREF(v.colors.bg));
        FillRect(dc, &client, bg);
        let _ = DeleteObject(bg.into());
        if let Some(icon) = v.icon {
            let s = v.px(40);
            let _ = DrawIconEx(
                dc,
                (client.right - s) / 2,
                v.px(22),
                icon,
                s,
                s,
                0,
                None,
                DI_NORMAL,
            );
        }
        text(
            dc,
            &v.heading,
            v.rect(24, 72, W - 48, 32),
            v.big,
            v.colors.text,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let color = if v.error {
            v.colors.error
        } else {
            v.colors.muted
        };
        text(
            dc,
            &v.message,
            v.rect(24, 108, W - 48, 44),
            v.normal,
            color,
            DT_WORDBREAK,
        );
        fill(
            dc,
            v.rect(32, 166, W - 64, 44),
            v.colors.field,
            v.colors.border,
            v.px(18),
        );
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                with_view(|v| paint(v, dc, client));
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = HDC(wp.0 as *mut _);
                if let Some(b) = with_view(|v| {
                    SetTextColor(dc, COLORREF(v.colors.text));
                    SetBkColor(dc, COLORREF(v.colors.field));
                    v.field_brush
                }) {
                    return LRESULT(b.0 as isize);
                }
            }
            WM_DRAWITEM => {
                let d = &*(lp.0 as *const DRAWITEMSTRUCT);
                with_view(|v| {
                    let bg = CreateSolidBrush(COLORREF(v.colors.bg));
                    FillRect(d.hDC, &d.rcItem, bg);
                    let _ = DeleteObject(bg.into());
                    let c = if d.itemState.0 & ODS_DISABLED.0 != 0 {
                        v.colors.disabled
                    } else if d.itemState.0 & ODS_SELECTED.0 != 0 {
                        v.colors.pressed
                    } else {
                        v.colors.accent
                    };
                    fill(d.hDC, d.rcItem, c, c, v.px(19));
                    text(
                        d.hDC,
                        v.action,
                        d.rcItem,
                        v.normal,
                        rgb(0xffffff),
                        DT_SINGLELINE | DT_VCENTER,
                    );
                });
                return LRESULT(1);
            }
            WM_DPICHANGED => {
                VIEW.with(|v| {
                    if let Ok(mut v) = v.try_borrow_mut()
                        && let Some(v) = v.as_mut()
                    {
                        v.dpi = (wp.0 & 0xffff) as i32;
                        v.make_fonts();
                    }
                });
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                layout(hwnd);
                return LRESULT(0);
            }
            WM_ACTIVATE if wp.0 & 0xffff != 0 => {
                if let Ok(e) = GetDlgItem(Some(hwnd), ID_EDIT as i32) {
                    let _ = SetFocus(Some(e));
                }
                return LRESULT(0);
            }
            WM_COMMAND if wp.0 == ID_OK => {
                engine::push(Event::PromptSubmit);
                return LRESULT(0);
            }
            WM_CLOSE => {
                engine::push(Event::PromptClose);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
