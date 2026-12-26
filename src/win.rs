//! Processes, top-level windows, shell helpers and the startup entry.

use crate::config::App;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, BSTR, GUID, HSTRING, Interface, PCWSTR, PWSTR, w};

pub struct Proc {
    pub name: String,
    pub parent: u32,
}
pub type Procs = HashMap<u32, Proc>;

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn processes() -> Procs {
    let mut out = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            out.insert(
                e.th32ProcessID,
                Proc {
                    name: from_wide(&e.szExeFile),
                    parent: e.th32ParentProcessID,
                },
            );
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn with_process<T>(pid: u32, f: impl FnOnce(HANDLE) -> Option<T>) -> Option<T> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let r = f(h);
        let _ = CloseHandle(h);
        r
    }
}

pub fn process_path(pid: u32) -> Option<String> {
    with_process(pid, |h| unsafe {
        let mut buf = vec![0u16; 32768];
        let mut n = buf.len() as u32;
        QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut n)
            .ok()?;
        Some(String::from_utf16_lossy(&buf[..n as usize]))
    })
}

fn started_at(pid: u32) -> Option<u64> {
    with_process(pid, |h| unsafe {
        let mut t = [FILETIME::default(); 4];
        let [a, b, c, d] = &mut t;
        GetProcessTimes(h, a, b, c, d).ok()?;
        Some((t[0].dwHighDateTime as u64) << 32 | t[0].dwLowDateTime as u64)
    })
}

pub fn normalize(path: &str) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| PathBuf::from(path))
        .to_string_lossy()
        .to_lowercase()
}

/// Processes of a protected app: exact path matches, else the same file name
/// (portable or updated copies), plus everything they started.
pub fn target_pids(app: &App, procs: &Procs) -> BTreeSet<u32> {
    let same_name: BTreeSet<u32> = procs
        .iter()
        .filter(|(_, p)| p.name.to_lowercase() == app.name.to_lowercase())
        .map(|(&pid, _)| pid)
        .collect();
    if same_name.is_empty() {
        return same_name;
    }
    let wanted = normalize(&app.path);
    let exact: BTreeSet<u32> = same_name
        .iter()
        .copied()
        .filter(|&pid| {
            !app.path.is_empty() && process_path(pid).is_some_and(|p| normalize(&p) == wanted)
        })
        .collect();
    let roots = if exact.is_empty() { same_name } else { exact };
    descendants(procs, roots, std::process::id(), started_at)
}

/// Windows reuses process IDs, so a "parent" younger than its child is a
/// different process. `own` is never included, whoever started Lock.IT.
fn descendants(
    procs: &Procs,
    roots: BTreeSet<u32>,
    own: u32,
    started: impl Fn(u32) -> Option<u64>,
) -> BTreeSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, p) in procs {
        children.entry(p.parent).or_default().push(pid);
    }
    let mut stack: Vec<u32> = roots.into_iter().filter(|&p| p != own).collect();
    let mut out: BTreeSet<u32> = stack.iter().copied().collect();
    while let Some(parent) = stack.pop() {
        for &pid in children.get(&parent).into_iter().flatten() {
            if pid == own || out.contains(&pid) {
                continue;
            }
            if let (Some(p), Some(c)) = (started(parent), started(pid))
                && p > c
            {
                continue;
            }
            out.insert(pid);
            stack.push(pid);
        }
    }
    out
}

pub fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

pub fn window_pid(h: isize) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd(h), Some(&mut pid)) };
    pid
}

/// All visible top-level windows with their process.
pub fn visible_windows() -> Vec<(isize, u32)> {
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                (*(l.0 as *mut Vec<isize>)).push(h.0 as isize);
            }
        }
        true.into()
    }
    let mut found: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut found as *mut _ as isize));
    }
    found.into_iter().map(|h| (h, app_pid(h))).collect()
}

/// The process a window belongs to as the user sees it. One Windows process
/// frames the windows of all Store apps; the app itself owns a child window.
pub fn app_pid(h: isize) -> u32 {
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let (frame, app) = &mut *(l.0 as *mut (u32, u32));
            let pid = window_pid(h.0 as isize);
            if pid != 0 && pid != *frame && class(h) == "Windows.UI.Core.CoreWindow" {
                *app = pid;
                return false.into();
            }
        }
        true.into()
    }
    let pid = window_pid(h);
    let mut found = (pid, pid);
    if class(hwnd(h)) == "ApplicationFrameWindow" {
        unsafe {
            let _ = EnumChildWindows(
                Some(hwnd(h)),
                Some(cb),
                LPARAM(&mut found as *mut _ as isize),
            );
        }
    }
    found.1
}

fn class(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn is_window(h: isize) -> bool {
    unsafe { IsWindow(Some(hwnd(h))).as_bool() }
}

/// Async so that a hung app can't freeze Lock.IT. False if Windows refused,
/// which happens when the app runs as administrator and Lock.IT doesn't.
pub fn hide(h: isize) -> bool {
    unsafe { ShowWindowAsync(hwnd(h), SW_HIDE).as_bool() }
}

/// Without `activate`, whatever the user is typing in keeps the keyboard.
pub fn show(h: isize, activate: bool) -> bool {
    unsafe {
        is_window(h)
            && ShowWindowAsync(hwnd(h), if activate { SW_SHOW } else { SW_SHOWNA }).as_bool()
    }
}

pub fn title(h: isize) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd(h), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

#[derive(Clone)]
pub struct RunningWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub exe: String,
    pub path: String,
}

pub fn running_windows() -> Vec<RunningWindow> {
    let procs = processes();
    let own = std::process::id();
    let mut out: Vec<RunningWindow> = visible_windows()
        .into_iter()
        .filter(|&(h, pid)| pid != 0 && pid != own && !cloaked(h))
        .map(|(h, pid)| RunningWindow {
            hwnd: h,
            pid,
            title: title(h).trim().to_owned(),
            exe: procs
                .get(&pid)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "?".into()),
            path: process_path(pid).unwrap_or_default(),
        })
        // Explorer owns the desktop and can't be protected.
        .filter(|w| !w.title.is_empty() && !w.exe.eq_ignore_ascii_case("explorer.exe"))
        .collect();
    out.sort_by_key(|w| (w.title.to_lowercase(), w.exe.to_lowercase(), w.pid));
    out
}

/// Suspended Store apps keep "visible" windows that aren't on screen.
fn cloaked(h: isize) -> bool {
    let mut v = 0u32;
    unsafe {
        DwmGetWindowAttribute(hwnd(h), DWMWA_CLOAKED, &mut v as *mut _ as *mut _, 4).is_ok()
            && v != 0
    }
}

pub fn open(target: impl AsRef<std::ffi::OsStr>) -> Result<(), String> {
    let t = HSTRING::from(target.as_ref());
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &t,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if r.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("Windows could not open {}", t.to_string_lossy()))
    }
}

/// The local time, as `14:05:09`.
pub fn clock() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

pub fn own_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

/// 32x32 premultiplied RGBA icon of an executable.
pub fn exe_icon(path: &str) -> Option<Vec<u8>> {
    const N: i32 = 32;
    if path.is_empty() || !Path::new(path).exists() {
        return None;
    }
    unsafe {
        let icon = exe_hicon(path)?;
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: N,
                biHeight: -N,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let mut out = None;
        if let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, bmp.into());
            if DrawIconEx(dc, 0, 0, icon, N, N, 0, None, DI_NORMAL).is_ok() {
                let _ = GdiFlush();
                let mut px =
                    std::slice::from_raw_parts(bits as *const u8, (N * N * 4) as usize).to_vec();
                // Old icons have no alpha channel, so every pixel looks transparent.
                let no_alpha = px.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
                for p in px.as_chunks_mut::<4>().0 {
                    p.swap(0, 2);
                    if no_alpha && (p[0] | p[1] | p[2]) != 0 {
                        p[3] = 255;
                    }
                }
                out = Some(px);
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(dc);
        let _ = DestroyIcon(icon);
        out
    }
}

/// The caller destroys the icon.
pub fn exe_hicon(path: &str) -> Option<HICON> {
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            &HSTRING::from(path),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    (ok != 0 && !info.hIcon.is_invalid()).then_some(info.hIcon)
}

/// Windows shows notifications only for app IDs it knows. Gives this one a name
/// and an icon.
pub fn register_app_id(id: &HSTRING) -> bool {
    let icon = crate::config::dir().join("icon.png");
    if !icon.exists() {
        let _ = std::fs::create_dir_all(crate::config::dir());
        let _ = std::fs::write(&icon, include_bytes!("../assets/lockit_icon.png"));
    }
    let key = HSTRING::from(format!(
        r"Software\Classes\AppUserModelId\{}",
        id.to_string_lossy()
    ));
    let set = |name: PCWSTR, value: &str| {
        let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &key,
                name,
                REG_SZ.0,
                Some(value.as_ptr() as *const _),
                (value.len() * 2) as u32,
            )
        }
        .is_ok()
    };
    set(w!("DisplayName"), "Lock.IT") && set(w!("IconUri"), &icon.to_string_lossy())
}

/// The program that owns a tray icon, by the number Windows gave the icon.
pub fn tray_icon_program(key: &str) -> Option<String> {
    let path = HSTRING::from(format!(r"Control Panel\NotifyIconSettings\{key}"));
    let mut buf = [0u16; 2048];
    let mut bytes = size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &path,
            w!("ExecutablePath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
    };
    r.is_ok().then(|| from_wide(&buf))
}

const LINK_TARGET: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25),
    pid: 2,
};
const LINK_ARGUMENTS: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x436f2667_14e2_4feb_b30a_146c53b5b674),
    pid: 100,
};

/// App IDs in the Start menu and the file names of their programs, lower case.
pub fn start_menu_programs() -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    let mut read = || -> windows::core::Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let folder: IShellItem =
                SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
            let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut item = [None];
                items.Next(&mut item, None)?;
                let Some(item) = item[0].take() else {
                    return Ok(());
                };
                let take = |p: PWSTR| {
                    let s = p.to_string().unwrap_or_default().to_lowercase();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                };
                let Ok(id) = item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING).map(take) else {
                    continue;
                };
                let link: IShellItem2 = item.cast()?;
                let target = link.GetString(&LINK_TARGET).map(take).unwrap_or_default();
                let arguments = link
                    .GetString(&LINK_ARGUMENTS)
                    .map(take)
                    .unwrap_or_default();
                out.insert(id, link_programs(&target, &arguments));
            }
        }
    };
    let _ = read();
    out
}

/// Some shortcuts start an updater or helper that is told the real program, as
/// in `Update.exe --processStart Discord.exe`. Expects lower case.
fn link_programs(target: &str, arguments: &str) -> Vec<String> {
    let target = crate::config::file_name(target).replace("_proxy.exe", ".exe");
    let named = arguments
        .split([' ', '"', '='])
        .filter(|a| a.ends_with(".exe"))
        .map(crate::config::file_name);
    [target]
        .into_iter()
        .chain(named)
        .filter(|p| !p.is_empty())
        .collect()
}

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// Fallback when the startup task can't be made. Not "LockIT": an older,
/// unrelated Lock.IT uses that name.
const RUN_VALUE: PCWSTR = w!("Lock.IT 2");
const OLD_RUN_VALUE: PCWSTR = w!("WindowGuard");

/// The command Windows runs at sign-in under this name, whichever copy set it.
fn startup_command() -> Option<String> {
    let mut buf = [0u16; 2048];
    let mut bytes = size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
    };
    r.is_ok().then(|| from_wide(&buf))
}

fn own_startup_command() -> String {
    format!("\"{}\" --startup", own_exe().display())
}

// Windows holds back programs in the Run key until the desktop has settled, long
// enough to open and read an app first. A sign-in task starts without that wait.

/// Whether this copy starts with Windows: `None` if nothing is registered for
/// it, `Some(false)` if its task was switched off in Task Scheduler.
pub fn startup_state() -> Option<bool> {
    let task = with_tasks(|folder| unsafe {
        let task = folder.GetTask(&BSTR::from(task_name()))?;
        Ok((
            String::from_utf16_lossy(&task.Xml()?),
            task.Enabled()?.as_bool(),
        ))
    });
    match task {
        Ok((xml, on))
            if xml
                .to_lowercase()
                .contains(&escape(&own_exe().to_string_lossy()).to_lowercase()) =>
        {
            Some(on)
        }
        _ => startup_command()
            .is_some_and(|c| c.eq_ignore_ascii_case(&own_startup_command()))
            .then_some(true),
    }
}

pub fn set_startup(enabled: bool) -> Result<(), String> {
    let made = with_tasks(move |folder| unsafe {
        let name = BSTR::from(task_name());
        if enabled {
            let none = VARIANT::default();
            folder.RegisterTask(
                &name,
                &BSTR::from(task_xml()),
                TASK_CREATE_OR_UPDATE.0,
                &none,
                &none,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &none,
            )?;
        } else if folder.GetTask(&name).is_ok() {
            folder.DeleteTask(&name, 0)?;
        }
        Ok(())
    });
    if enabled && made.is_err() {
        set_run_value()?;
    } else {
        made.map_err(|e| {
            format!(
                "Could not change the Windows startup setting: {}",
                e.message()
            )
        })?;
        delete_run_value(RUN_VALUE)?;
    }
    // Otherwise Window Guard 1.0 would start as well.
    delete_run_value(OLD_RUN_VALUE)
}

fn set_run_value() -> Result<(), String> {
    let cmd: Vec<u16> = own_startup_command().encode_utf16().chain([0]).collect();
    run_result(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            REG_SZ.0,
            Some(cmd.as_ptr() as *const _),
            (cmd.len() * 2) as u32,
        )
    })
}

fn delete_run_value(name: PCWSTR) -> Result<(), String> {
    let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, name) };
    if r == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        run_result(r)
    }
}

fn run_result(r: WIN32_ERROR) -> Result<(), String> {
    if r == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "Could not change the Windows startup setting (error {}).",
            r.0
        ))
    }
}

/// Runs on its own thread, which can be set up for COM without affecting others.
fn with_tasks<T: Send + 'static>(
    f: impl FnOnce(&ITaskFolder) -> windows::core::Result<T> + Send + 'static,
) -> windows::core::Result<T> {
    std::thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let r = (|| {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let none = VARIANT::default();
            service.Connect(&none, &none, &none, &none)?;
            f(&service.GetFolder(&BSTR::from("\\"))?)
        })();
        CoUninitialize();
        r
    })
    .join()
    .unwrap_or_else(|_| Err(E_FAIL.into()))
}

fn user() -> (String, String) {
    let var = |n| std::env::var(n).unwrap_or_default();
    (var("USERDOMAIN"), var("USERNAME"))
}

/// Tasks are shared by all accounts on the PC, so the name includes the user.
fn task_name() -> String {
    format!("Lock.IT 2 startup ({})", user().1)
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn task_xml() -> String {
    let (domain, name) = user();
    let who = escape(&format!("{domain}\\{name}"));
    let exe = escape(&own_exe().to_string_lossy());
    // The defaults would skip it on battery, end it after three days and run it
    // at low priority.
    format!(
        r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<RegistrationInfo><Description>Starts Lock.IT at sign-in, before other startup apps.</Description></RegistrationInfo>
<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{who}</UserId></LogonTrigger></Triggers>
<Principals><Principal id="Author"><UserId>{who}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority></Settings>
<Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>--startup</Arguments></Exec></Actions>
</Task>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn procs(list: &[(u32, u32)]) -> Procs {
        list.iter()
            .map(|&(pid, parent)| {
                (
                    pid,
                    Proc {
                        name: "x".into(),
                        parent,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn follows_children_but_not_itself_or_reused_ids() {
        let p = procs(&[(10, 1), (11, 10), (12, 11), (13, 10), (14, 10), (20, 1)]);
        // 13 is older than its supposed parent; 14 is Lock.IT itself.
        let start = |pid| Some(if pid == 13 { 1 } else { pid as u64 });
        assert_eq!(descendants(&p, [10].into(), 14, start), [10, 11, 12].into());
    }

    #[test]
    fn unknown_start_times_still_count_as_children() {
        let p = procs(&[(10, 1), (11, 10)]);
        assert_eq!(descendants(&p, [10].into(), 0, |_| None), [10, 11].into());
    }

    #[test]
    fn shortcuts_name_the_real_program() {
        assert_eq!(
            link_programs(r"c:\d\update.exe", "--processstart discord.exe"),
            ["update.exe", "discord.exe"]
        );
        assert_eq!(
            link_programs(r"c:\c\chrome_proxy.exe", "--app-id=x"),
            ["chrome.exe"]
        );
        assert!(link_programs("", "").is_empty());
    }

    #[test]
    fn paths_compare_case_insensitively() {
        assert_eq!(normalize("C:/Apps/Foo.EXE"), normalize(r"c:\apps\foo.exe"));
    }

    /// Needs a real sign-in session. Leaves nothing behind.
    #[test]
    #[ignore = "registers and removes a real startup task"]
    fn startup_task_round_trip() {
        assert_eq!(startup_state(), None);
        with_tasks(|f| unsafe {
            let none = VARIANT::default();
            f.RegisterTask(
                &BSTR::from(task_name()),
                &BSTR::from(task_xml()),
                TASK_CREATE_OR_UPDATE.0,
                &none,
                &none,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &none,
            )
            .map(|_| ())
        })
        .unwrap();
        let state = startup_state();
        with_tasks(|f| unsafe { f.DeleteTask(&BSTR::from(task_name()), 0) }).unwrap();
        assert_eq!(state, Some(true));
        assert_eq!(startup_state(), None);
    }
}
