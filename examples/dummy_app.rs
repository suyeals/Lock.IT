//! A plain window with the title given on the command line, used by tests/e2e.py.
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn main() {
    let title = HSTRING::from(std::env::args().nth(1).unwrap_or_else(|| "Dummy".into()));
    unsafe {
        let class = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: w!("WGDummy"), ..Default::default() };
        RegisterClassW(&class);
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        CreateWindowExW(WS_EX_NOACTIVATE, w!("WGDummy"), &title, style, 40, 40, 320, 160, None, None, None, None).unwrap();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            DispatchMessageW(&m);
        }
    }
}
