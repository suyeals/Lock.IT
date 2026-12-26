//! A plain window with the title given on the command line, used by tests/e2e.py.
//! A second argument is the title of a second window. WM_APP makes it show a tray notification.
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_APP {
        unsafe { notify(h) };
    }
    if m == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

unsafe fn notify(h: HWND) {
    let title = std::env::args().nth(1).unwrap_or_default();
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: h,
        uID: 1,
        uFlags: NIF_ICON | NIF_INFO,
        ..Default::default()
    };
    for (slot, c) in data.szInfoTitle.iter_mut().zip("Message".encode_utf16()) {
        *slot = c;
    }
    for (slot, c) in data
        .szInfo
        .iter_mut()
        .zip(format!("secret-{title}").encode_utf16())
    {
        *slot = c;
    }
    unsafe {
        data.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

fn main() {
    let title = HSTRING::from(std::env::args().nth(1).unwrap_or_else(|| "Dummy".into()));
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            lpszClassName: w!("WGDummy"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("WGDummy"),
            &title,
            style,
            40,
            40,
            320,
            160,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        if let Some(second) = std::env::args().nth(2) {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("WGDummy"),
                &HSTRING::from(second),
                style,
                380,
                40,
                320,
                160,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            DispatchMessageW(&m);
        }
    }
}
