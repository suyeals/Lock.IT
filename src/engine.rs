//! The guard itself. One thread owns all state, the tray icon, the shortcut and
//! the PIN prompt; the main window only sends commands and shows snapshots.

use crate::bluetooth::{self, Device, Presence, Tracker};
use crate::config::{self, App, Config, PinRecord, Settings, Theme, TrustedDevice};
use crate::notify;
use crate::policy::{Access, Policy};
use crate::prompt::Prompt;
use crate::win;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

pub const CLASS: &str = "LockITEngine";
/// Posted by a second launch to bring up the running copy.
pub const WM_SHOW_MAIN: u32 = WM_APP + 1;
const WM_COMMANDS: u32 = WM_APP + 2;
const WM_DEVICES: u32 = WM_APP + 3;
const WM_TRAY: u32 = WM_APP + 4;
#[cfg(debug_assertions)]
const WM_TEST_CRASH: u32 = WM_APP + 9;
const TIMER_MONITOR: usize = 1;
const TIMER_COOLDOWN: usize = 2;
const HOTKEY_ID: i32 = 1;
/// These come and go; losing one to an error is just a missed answer.
pub const ASK_THREAD: &str = "bluetooth-ask";

const FAILED_LIMIT: u32 = 3;
const COOLDOWN: Duration = Duration::from_secs(15);
const DEVICE_POLL: Duration = Duration::from_secs(1);
/// This many failed queries in a row are worth telling the user about.
const DEVICE_FAILURES: u32 = 3;
/// Apps lock immediately at startup, but the PIN window waits this long, since a
/// trusted phone usually answers in the meantime and opens them.
const DEVICE_STARTUP_WAIT: Duration = Duration::from_secs(6);

pub type Reply = Result<String, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinKind {
    /// Opens protected apps.
    Lock,
    /// Opens the Lock.IT window and exits from the tray.
    App,
}

pub enum Command {
    Add {
        name: String,
        path: String,
    },
    Remove(String),
    Lock(String),
    LockAll,
    Unlock(String),
    SetPin {
        kind: PinKind,
        current: String,
        new: String,
    },
    Trust {
        address: String,
        name: String,
        pin: String,
    },
    Untrust(String),
    Settings(Settings),
    Startup(bool),
    Exit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppView {
    pub id: String,
    pub name: String,
    pub path: String,
    pub access: Access,
    pub running: bool,
    /// Windows refused to hide it (it runs with higher rights).
    pub blocked: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub apps: Vec<AppView>,
    pub trusted: Vec<(TrustedDevice, Presence)>,
    /// Paired devices, or why Windows couldn't list them.
    pub paired: Vec<Device>,
    pub device_error: Option<String>,
    pub pin_set: bool,
    pub app_pin_set: bool,
    pub settings: Settings,
    pub startup: bool,
    pub hotkey_failed: bool,
    pub status: String,
    /// What happened and when, newest last.
    pub history: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct DeviceUpdate {
    paired: Vec<Device>,
    error: Option<String>,
    /// By the address stored for each trusted device.
    presence: BTreeMap<String, Presence>,
}

#[derive(Default)]
pub struct Shared {
    snapshot: Mutex<Arc<Snapshot>>,
    commands: Mutex<Vec<(Command, Sender<Reply>)>>,
    devices: Mutex<Option<DeviceUpdate>>,
    engine: AtomicIsize,
    /// The main window, once it exists.
    pub main: AtomicIsize,
    pub ctx: OnceLock<eframe::egui::Context>,
    /// Windows doesn't let Lock.IT read notifications.
    pub notifications_denied: AtomicBool,
    show_requested: Mutex<bool>,
    show_signal: Condvar,
}

impl Shared {
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot.lock().unwrap().clone()
    }

    pub fn send(&self, command: Command) -> Receiver<Reply> {
        let (tx, rx) = channel();
        self.commands.lock().unwrap().push((command, tx));
        self.post(WM_COMMANDS);
        rx
    }

    fn post(&self, msg: u32) {
        let h = self.engine.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(Some(win::hwnd(h)), msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Blocks the main thread until someone wants to see the main window.
    pub fn wait_for_show(&self) {
        let mut wanted = self.show_requested.lock().unwrap();
        while !*wanted {
            wanted = self.show_signal.wait(wanted).unwrap();
        }
    }

    /// Asks the engine for the main window, which may want the Lock.IT PIN first.
    pub fn request_main(&self) {
        self.post(WM_SHOW_MAIN);
    }

    fn main_visible(&self) -> bool {
        let h = self.main.load(Ordering::Acquire);
        h != 0 && unsafe { IsWindowVisible(win::hwnd(h)).as_bool() }
    }

    fn show_main(&self) {
        *self.show_requested.lock().unwrap() = true;
        self.show_signal.notify_all();
        let h = self.main.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                let h = win::hwnd(h);
                let _ = ShowWindowAsync(
                    h,
                    if IsIconic(h).as_bool() {
                        SW_RESTORE
                    } else {
                        SW_SHOW
                    },
                );
                let _ = SetForegroundWindow(h);
            }
        }
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }
}

pub enum Event {
    Tick,
    StartupCheck,
    Cooldown,
    Commands,
    Devices,
    LockAll,
    ShowMain,
    Exit,
    PromptSubmit,
    PromptClose,
    TaskbarCreated,
}

thread_local! {
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
}

/// Queues an event from a window procedure and runs it unless the engine is
/// already busy further up the stack, in which case that call picks it up.
/// Running it here keeps protection alive while a menu is open or the prompt is
/// being dragged, when Windows runs its own message loop.
pub fn push(event: Event) {
    EVENTS.with(|q| q.borrow_mut().push_back(event));
    ENGINE.with(|e| {
        if let Ok(mut e) = e.try_borrow_mut()
            && let Some(engine) = e.as_mut()
        {
            while let Some(ev) = EVENTS.with(|q| q.borrow_mut().pop_front()) {
                engine.handle(ev);
            }
            engine.publish();
        }
    });
}

/// The icon that build.rs embeds.
const ICON_ID: usize = 1;

pub fn app_icon(size: i32) -> HICON {
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        LoadImageW(
            Some(inst.into()),
            PCWSTR(ICON_ID as *const u16),
            IMAGE_ICON,
            size,
            size,
            LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

struct Limiter {
    failed: u32,
    until: Option<Instant>,
}

impl Limiter {
    fn wait_seconds(&self) -> Option<u64> {
        let left = self.until?.checked_duration_since(Instant::now())?;
        (!left.is_zero()).then(|| left.as_secs() + 1)
    }

    /// Shared by every place that asks for the PIN, so none is a way around it.
    fn check(&mut self, record: &Option<PinRecord>, pin: &str) -> Result<(), String> {
        if let Some(s) = self.wait_seconds() {
            return Err(too_many(s));
        }
        if record.as_ref().is_some_and(|r| r.verify(pin)) {
            self.failed = 0;
            return Ok(());
        }
        self.failed += 1;
        if self.failed >= FAILED_LIMIT {
            self.failed = 0;
            self.until = Some(Instant::now() + COOLDOWN);
            return Err(too_many(COOLDOWN.as_secs()));
        }
        let left = FAILED_LIMIT - self.failed;
        Err(format!(
            "Incorrect PIN. {left} {} left.",
            if left == 1 { "try" } else { "tries" }
        ))
    }
}

fn too_many(seconds: u64) -> String {
    format!("Too many attempts. Try again in {seconds} seconds.")
}

#[derive(Clone, PartialEq)]
enum Target {
    /// `requested`: opened from the main window, not because a window was hidden.
    App {
        id: String,
        requested: bool,
    },
    ShowMain,
    Exit,
}

struct Current {
    target: Target,
    prompt: Prompt,
}

impl Current {
    fn is_app(&self, app: &str) -> bool {
        matches!(&self.target, Target::App { id, .. } if id == app)
    }
}

struct Engine {
    hwnd: HWND,
    shared: Arc<Shared>,
    dir: PathBuf,
    cfg: Config,
    policy: Policy,
    running: BTreeMap<String, BTreeSet<u32>>,
    hidden: BTreeMap<String, BTreeSet<isize>>,
    saved_hidden: BTreeSet<isize>,
    blocked: BTreeSet<String>,
    queue: VecDeque<String>,
    current: Option<Current>,
    limiter: Limiter,
    /// Separate, so wrong guesses at one PIN don't block the other.
    app_limiter: Limiter,
    devices: DeviceUpdate,
    started: Instant,
    hotkey_failed: bool,
    startup: bool,
    status: String,
    history: Vec<String>,
    /// The last noted state of each trusted device.
    noted: BTreeMap<String, &'static str>,
}

/// Starts the guard thread and waits until it accepts commands.
pub fn start(shared: Arc<Shared>) {
    let (tx, rx) = channel();
    let s = shared.clone();
    std::thread::Builder::new()
        .name("guard".into())
        .spawn(move || {
            run(s, tx);
            // Without the guard there is no protection; don't pretend otherwise.
            std::process::exit(1);
        })
        .expect("start guard thread");
    let _ = rx.recv();
    notify::start(shared.clone());
    std::thread::Builder::new()
        .name("bluetooth".into())
        .spawn(move || watch_devices(shared))
        .expect("start Bluetooth thread");
}

fn query_devices() -> Result<Vec<Device>, String> {
    // Debug builds can read devices from a file, one `address name state` per
    // line, so tests don't have to disconnect real hardware. State: true, false,
    // or idle for one that only answers when asked. A phone with two addresses
    // has them joined by a plus sign.
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("LOCKIT_FAKE_DEVICES") {
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        let parse = |line: &str| {
            let mut p = line.split_whitespace();
            Some(Device {
                addresses: p.next()?.split('+').map(Into::into).collect(),
                name: p.next()?.into(),
                connected: p.next()? == "true",
                classic_id: line.contains('+').then(String::new),
                low_energy_id: None,
            })
        };
        return Ok(text.lines().filter_map(parse).collect());
    }
    bluetooth::paired_devices().map_err(|e| {
        if e.message().is_empty() {
            e.to_string()
        } else {
            e.message()
        }
    })
}

fn device_answers(device: &Device) -> bool {
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("LOCKIT_FAKE_DEVICES") {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        return text
            .lines()
            .any(|l| l.starts_with(device.address()) && l.ends_with(" idle"));
    }
    bluetooth::answers(device)
}

/// A trusted device is nearby while Windows has a link to it, while it answers
/// when asked, and for the chosen time after either.
fn watch_devices(shared: Arc<Shared>) {
    let mut last: Option<DeviceUpdate> = None;
    let mut tracker = Tracker::default();
    let mut failures = 0;
    let (tx, rx) = channel::<(String, bool, Instant)>();
    loop {
        let snap = shared.snapshot();
        let grace = Duration::from_secs(snap.settings.away_seconds.into());
        let trusted: Vec<&str> = snap
            .trusted
            .iter()
            .map(|(t, _)| t.address.as_str())
            .collect();
        tracker.keep(&trusted);
        for (address, yes, at) in rx.try_iter() {
            tracker.answered(&address, yes, at, grace);
        }
        // While Windows can't list devices, trusted ones count as silent, so
        // the chosen time still applies when Bluetooth restarts briefly.
        let (paired, problem) = match query_devices() {
            Ok(list) => (list, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        failures = if problem.is_some() { failures + 1 } else { 0 };
        // One time for all, so that a live link never looks a little old.
        let now = Instant::now();
        for &address in &trusted {
            let device = paired.iter().find(|d| d.has(address));
            if let Some(d) = device.filter(|d| d.connected) {
                tracker.connected(address, now, d.classic_id.is_none());
            } else if tracker.ask(address, now) {
                let asked = device.cloned().is_some_and(|d| {
                    let (tx, address) = (tx.clone(), address.to_owned());
                    let ask = move || {
                        let yes = device_answers(&d);
                        let _ = tx.send((address, yes, Instant::now()));
                    };
                    std::thread::Builder::new()
                        .name(ASK_THREAD.into())
                        .spawn(ask)
                        .is_ok()
                });
                if !asked {
                    tracker.answered(address, false, now, grace);
                }
            }
        }
        let presence = trusted
            .iter()
            .map(|a| ((*a).to_owned(), tracker.state(a, now, grace)))
            .collect();
        let update = match (&last, problem) {
            (Some(l), Some(_)) if failures < DEVICE_FAILURES => DeviceUpdate {
                presence,
                ..l.clone()
            },
            (_, error) => DeviceUpdate {
                paired,
                error,
                presence,
            },
        };
        if last.as_ref() != Some(&update) {
            *shared.devices.lock().unwrap() = Some(update.clone());
            shared.post(WM_DEVICES);
            last = Some(update);
        }
        std::thread::sleep(DEVICE_POLL);
    }
}

fn run(shared: Arc<Shared>, ready: Sender<()>) {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = config::instance_name(CLASS);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&class);
        // Never shown. A normal window, because message-only ones don't hear
        // that Explorer restarted.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            &class_name,
            w!("Lock.IT"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst),
            None,
        )
        .expect("create guard window");
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")) as isize,
            Ordering::Relaxed,
        );

        let dir = config::dir();
        let cfg = Config::load(&dir);
        let mut engine = Engine {
            hwnd,
            policy: Policy::new(cfg.pin_required.iter().cloned()),
            dir,
            cfg,
            running: BTreeMap::new(),
            hidden: BTreeMap::new(),
            saved_hidden: BTreeSet::new(),
            blocked: BTreeSet::new(),
            queue: VecDeque::new(),
            current: None,
            limiter: Limiter {
                failed: 0,
                until: None,
            },
            app_limiter: Limiter {
                failed: 0,
                until: None,
            },
            devices: DeviceUpdate::default(),
            started: Instant::now(),
            hotkey_failed: false,
            startup: false,
            status: "Protection is on.".into(),
            history: vec![format!("{}  Lock.IT started", win::clock())],
            noted: BTreeMap::new(),
            shared: shared.clone(),
        };
        engine.recover_hidden();
        engine.tray(NIM_ADD);
        engine.apply_hotkey();
        engine.set_timer();
        engine.publish();
        ENGINE.with(|e| *e.borrow_mut() = Some(engine));
        shared.engine.store(hwnd.0 as isize, Ordering::Release);
        push(Event::Tick); // lock what is already open before anything else
        let _ = ready.send(());
        push(Event::StartupCheck);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let prompt = ENGINE.with(|e| {
                e.borrow()
                    .as_ref()
                    .and_then(|e| e.current.as_ref().map(|c| c.prompt.hwnd))
            });
            if prompt.is_some_and(|p| Prompt::dialog_message(p, &msg)) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == TIMER_COOLDOWN => push(Event::Cooldown),
        WM_TIMER => push(Event::Tick),
        WM_COMMANDS => push(Event::Commands),
        WM_DEVICES => push(Event::Devices),
        WM_HOTKEY => push(Event::LockAll),
        WM_SHOW_MAIN => push(Event::ShowMain),
        #[cfg(debug_assertions)]
        WM_TEST_CRASH => panic!("asked to crash by a test"),
        WM_TRAY => match lp.0 as u32 & 0xffff {
            WM_LBUTTONUP => push(Event::ShowMain),
            WM_RBUTTONUP => tray_menu(hwnd),
            _ => {}
        },
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) as u32 => {
            push(Event::TaskbarCreated)
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

fn tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Open Lock.IT"));
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Lock all now"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, 3, w!("Exit"));
        let _ = SetMenuDefaultItem(menu, 1, 0);
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(hwnd); // or the menu won't close on an outside click
        let choice = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        match choice.0 {
            1 => push(Event::ShowMain),
            2 => push(Event::LockAll),
            3 => push(Event::Exit),
            _ => {}
        }
    }
}

impl Engine {
    fn handle(&mut self, event: Event) {
        match event {
            Event::Tick => self.tick(),
            Event::StartupCheck => self.check_startup(),
            Event::Commands => {
                let list = std::mem::take(&mut *self.shared.commands.lock().unwrap());
                for (command, reply) in list {
                    let r = self.command(command);
                    if let Ok(text) = &r
                        && !text.is_empty()
                    {
                        self.status = text.clone();
                    }
                    let _ = reply.send(r);
                }
            }
            Event::Devices => {
                let update = self.shared.devices.lock().unwrap().take();
                if let Some(u) = update {
                    self.devices = u;
                    self.update_presence();
                }
            }
            Event::LockAll => match self.lock_all() {
                Ok(s) => self.status = s,
                Err(e) => {
                    self.status = e;
                    self.gate(Target::ShowMain);
                }
            },
            Event::ShowMain => self.gate(Target::ShowMain),
            Event::Exit => self.gate(Target::Exit),
            Event::PromptSubmit => self.submit(),
            Event::PromptClose => {
                if let Some(c) = &self.current {
                    match &c.target {
                        Target::App { id, requested } if !requested || self.has_hidden(id) => {
                            c.prompt.refuse_close()
                        }
                        _ => self.close_prompt(),
                    }
                }
            }
            Event::Cooldown => self.cooldown(),
            Event::TaskbarCreated => self.tray(NIM_ADD),
        }
    }

    fn command(&mut self, command: Command) -> Reply {
        match command {
            Command::Add { name, path } => self.add(name, path),
            Command::Remove(id) => {
                let name = self.name(&id)?;
                self.reveal(&id, false);
                self.policy.forget(&id);
                self.running.remove(&id);
                self.blocked.remove(&id);
                self.cfg.protected_apps.retain(|a| a.id != id);
                self.save()?;
                Ok(format!("{name} is no longer protected."))
            }
            Command::Lock(id) => {
                let name = self.name(&id)?;
                self.need_pin()?;
                self.policy.lock(&id);
                self.save()?;
                self.tick();
                Ok(format!("{name} is locked. Only the PIN opens it."))
            }
            Command::LockAll => self.lock_all(),
            Command::Unlock(id) => {
                self.name(&id)?;
                self.need_pin()?;
                if let Some(c) = &self.current {
                    c.prompt.focus();
                    if c.is_app(&id) {
                        return Ok(String::new());
                    }
                    return Err("Answer the PIN window that is already open first.".into());
                }
                self.queue.retain(|q| *q != id);
                self.open_app_prompt(id, true);
                Ok(String::new())
            }
            Command::SetPin { kind, current, new } => {
                // The first Lock.IT PIN is confirmed with the app lock PIN, so
                // that nobody else can choose it.
                if kind == PinKind::App && self.cfg.app_pin.is_some() {
                    self.app_limiter.check(&self.cfg.app_pin, &current)?;
                } else if self.cfg.pin.is_some() {
                    self.limiter.check(&self.cfg.pin, &current)?;
                } else if kind == PinKind::App {
                    return Err("Set the app lock PIN first.".into());
                }
                if !config::valid_pin(&new) {
                    return Err("Use 4 to 12 digits.".into());
                }
                let (this, other) = match kind {
                    PinKind::Lock => (&mut self.cfg.pin, &self.cfg.app_pin),
                    PinKind::App => (&mut self.cfg.app_pin, &self.cfg.pin),
                };
                if other.as_ref().is_some_and(|o| o.verify(&new)) {
                    return Err("The two PINs must be different.".into());
                }
                *this = Some(PinRecord::create(&new));
                self.save()?;
                Ok(match kind {
                    PinKind::Lock => "App lock PIN saved.",
                    PinKind::App => "Lock.IT PIN saved.",
                }
                .into())
            }
            Command::Trust { address, name, pin } => {
                self.need_pin()?;
                self.limiter.check(&self.cfg.pin, &pin)?;
                let Some(device) = self.devices.paired.iter().find(|d| d.has(&address)) else {
                    return Err("That device is no longer paired with this PC.".into());
                };
                if !self
                    .cfg
                    .trusted_devices
                    .iter()
                    .any(|t| device.has(&t.address))
                {
                    self.cfg.trusted_devices.push(TrustedDevice {
                        address,
                        name: name.clone(),
                    });
                }
                self.save()?;
                self.note(&format!("{name}: trusted"));
                Ok(format!("{name} is now trusted."))
            }
            Command::Untrust(address) => {
                let name = self
                    .cfg
                    .trusted_devices
                    .iter()
                    .find(|d| d.address == address)
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                self.cfg.trusted_devices.retain(|d| d.address != address);
                self.save()?;
                self.noted.remove(&address);
                self.note(&format!("{name}: no longer trusted"));
                self.update_presence();
                Ok("Device removed from trusted devices.".into())
            }
            Command::Settings(s) => {
                let old = std::mem::replace(&mut self.cfg.settings, s);
                self.save()?;
                if old.enable_global_hotkey != self.cfg.settings.enable_global_hotkey {
                    self.apply_hotkey();
                }
                self.set_timer();
                Ok("Settings saved.".into())
            }
            Command::Startup(on) => {
                win::set_startup(on)?;
                self.startup = win::startup_state() == Some(true);
                self.cfg.start_with_windows = on;
                self.save()?;
                Ok(if on {
                    "Lock.IT will start with Windows."
                } else {
                    "Lock.IT won't start with Windows."
                }
                .into())
            }
            Command::Exit => self.exit(),
        }
    }

    fn name(&self, id: &str) -> Result<String, String> {
        let app = self
            .cfg
            .protected_apps
            .iter()
            .find(|a| a.id == id)
            .ok_or("That app is no longer in the list.")?;
        Ok(config::display_name(&app.name).to_owned())
    }

    fn need_pin(&self) -> Result<(), String> {
        if self.cfg.pin.is_some() {
            Ok(())
        } else {
            Err("Set a PIN first.".into())
        }
    }

    fn save(&mut self) -> Result<(), String> {
        self.cfg.pin_required = self.policy.pin_required().cloned().collect();
        self.cfg
            .save(&self.dir)
            .map_err(|e| format!("Could not save the configuration: {e}"))
    }

    fn add(&mut self, name: String, path: String) -> Reply {
        if path.is_empty() {
            return Err("Windows didn't reveal this program's location. Use Browse, or run Lock.IT as administrator.".into());
        }
        let key = win::normalize(&path);
        if key == win::normalize(&win::own_exe().to_string_lossy()) {
            return Err("Lock.IT can't protect itself.".into());
        }
        // Everything opened from the desktop is Explorer's child, taskbar included.
        if name.eq_ignore_ascii_case("explorer.exe") {
            return Err(
                "Windows Explorer runs the desktop and taskbar, so it can't be locked.".into(),
            );
        }
        if self
            .cfg
            .protected_apps
            .iter()
            .any(|a| !a.path.is_empty() && win::normalize(&a.path) == key)
        {
            return Err("That app is already protected.".into());
        }
        let shown = config::display_name(&name).to_owned();
        self.cfg.protected_apps.push(App {
            id: config::new_id(),
            name,
            path,
            relock_on_close: true,
        });
        self.save()?;
        self.tick();
        Ok(format!("{shown} is now protected."))
    }

    fn lock_all(&mut self) -> Reply {
        self.need_pin()?;
        for a in &self.cfg.protected_apps {
            self.policy.lock(&a.id);
        }
        self.save()?;
        self.tick();
        Ok("All protected apps are locked. Each one needs the PIN.".into())
    }

    /// Looks at every protected app once: relocks closed ones and hides the
    /// windows of locked ones.
    fn tick(&mut self) {
        // With no PIN there would be no way to get the windows back.
        if self.cfg.pin.is_none() {
            return;
        }
        let procs = win::processes();
        let visible = win::visible_windows();
        for app in self.cfg.protected_apps.clone() {
            let now = win::target_pids(&app, &procs);
            let before = self.running.insert(app.id.clone(), now.clone());
            if now.is_empty()
                && before.is_some_and(|b| !b.is_empty())
                && self.policy.app_closed(&app.id)
            {
                self.status = format!(
                    "{} closed and is locked again.",
                    config::display_name(&app.name)
                );
            }
            let hidden = self.hidden.entry(app.id.clone()).or_default();
            hidden.retain(|&h| win::is_window(h));
            self.blocked.remove(&app.id);
            if self.policy.access(&app.id).is_open() {
                continue;
            }
            for &(h, _) in visible.iter().filter(|(_, pid)| now.contains(pid)) {
                if win::hide(h) {
                    hidden.insert(h);
                } else {
                    self.blocked.insert(app.id.clone());
                }
            }
            let waiting_for_pin = self.current.as_ref().is_some_and(|c| c.is_app(&app.id));
            if !hidden.is_empty() && !waiting_for_pin && !self.queue.contains(&app.id) {
                self.queue.push_back(app.id.clone());
            }
        }
        self.save_hidden();
        // The app closed its windows itself, so there is nothing left to unlock.
        if self.current.as_ref().is_some_and(
            |c| matches!(&c.target, Target::App { id, requested: false } if !self.has_hidden(id)),
        ) {
            self.close_prompt();
        }
        let may_answer = !self.cfg.trusted_devices.is_empty()
            && !self.policy.device_present()
            && self.started.elapsed() < DEVICE_STARTUP_WAIT;
        if !may_answer {
            self.next_prompt();
        }
    }

    /// Keeps the startup entry pointing at this copy, for instance after an
    /// update or a move, and replaces the slower one of version 1.0.
    fn check_startup(&mut self) {
        let mut state = win::startup_state();
        if state.is_none()
            && self.cfg.start_with_windows
            && std::env::var_os("LOCKIT_CONFIG_DIR").is_none()
        {
            if let Err(e) = win::set_startup(true) {
                self.status = e;
            }
            state = win::startup_state();
        }
        self.startup = state == Some(true);
    }

    /// Opens the main window or exits, after the Lock.IT PIN if there is one.
    fn gate(&mut self, target: Target) {
        if self.cfg.app_pin.is_none() || (target == Target::ShowMain && self.shared.main_visible())
        {
            return self.pass(target);
        }
        if let Some(c) = &self.current {
            if c.target == target {
                return c.prompt.focus();
            }
            // Its turn comes back once this one is answered or closed.
            if let Target::App {
                id,
                requested: false,
            } = &c.target
            {
                self.queue.push_front(id.clone());
            }
        }
        self.current = None; // before opening another: there is one prompt at a time
        let (heading, message, action) = match target {
            Target::Exit => (
                "Exit Lock.IT",
                "Enter the Lock.IT PIN to stop protection.",
                "Exit",
            ),
            _ => ("Open Lock.IT", "Enter the Lock.IT PIN.", "Open"),
        };
        let dark = is_dark(self.cfg.settings.theme);
        if let Some(prompt) = Prompt::open(heading, "Lock.IT", None, message, action, dark) {
            self.current = Some(Current { target, prompt });
            self.cooldown();
        }
    }

    fn pass(&mut self, target: Target) {
        match target {
            Target::Exit => self.exit(),
            _ => self.shared.show_main(),
        }
    }

    fn has_hidden(&self, id: &str) -> bool {
        self.hidden.get(id).is_some_and(|h| !h.is_empty())
    }

    fn next_prompt(&mut self) {
        while self.current.is_none() {
            let Some(id) = self.queue.pop_front() else {
                return;
            };
            if self.has_hidden(&id) && !self.policy.access(&id).is_open() {
                self.open_app_prompt(id, false);
            }
        }
    }

    fn open_app_prompt(&mut self, id: String, requested: bool) {
        let Some(app) = self.cfg.protected_apps.iter().find(|a| a.id == id) else {
            return;
        };
        let message = if self.policy.device_present() {
            "Locked by hand. Enter the PIN, even with your trusted device connected."
        } else {
            "Enter the app lock PIN to open this app."
        };
        let dark = is_dark(self.cfg.settings.theme);
        if let Some(prompt) = {
            let name = config::display_name(&app.name);
            Prompt::open(
                &format!("{name} is locked"),
                &format!("Lock.IT - {name}"),
                Some(&app.path),
                message,
                "Unlock",
                dark,
            )
        } {
            self.current = Some(Current {
                target: Target::App { id, requested },
                prompt,
            });
            self.cooldown();
        }
    }

    fn close_prompt(&mut self) {
        self.current = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_COOLDOWN);
        }
        self.next_prompt();
    }

    fn submit(&mut self) {
        let Some(c) = &self.current else { return };
        let (limiter, record) = match c.target {
            Target::App { .. } => (&mut self.limiter, &self.cfg.pin),
            _ => (&mut self.app_limiter, &self.cfg.app_pin),
        };
        if limiter.wait_seconds().is_some() {
            return self.cooldown();
        }
        let pin = c.prompt.take_text();
        if pin.is_empty() {
            return;
        }
        if let Err(message) = limiter.check(record, &pin) {
            c.prompt.set_message(&message, true);
            return self.cooldown();
        }
        let id = match c.target.clone() {
            Target::App { id, .. } => id,
            target => {
                self.current = None;
                self.pass(target);
                return self.close_prompt();
            }
        };
        self.policy.unlock_with_pin(&id);
        if let Err(e) = self.save() {
            self.status = e;
        } else if let Ok(name) = self.name(&id) {
            self.status = format!("{name} is unlocked until it closes.");
            self.note(&format!("{name}: unlocked with the PIN"));
        }
        let front = self.reveal(&id, true);
        if self.current.is_none()
            && let Some(h) = front
        {
            unsafe {
                let _ = SetForegroundWindow(win::hwnd(h));
            }
        }
    }

    /// Keeps the prompt disabled and counting down while attempts are blocked.
    fn cooldown(&mut self) {
        let Some(c) = &self.current else { return };
        let limiter = if matches!(c.target, Target::App { .. }) {
            &mut self.limiter
        } else {
            &mut self.app_limiter
        };
        match limiter.wait_seconds() {
            Some(s) => {
                c.prompt.set_enabled(false);
                c.prompt.set_message(&too_many(s), true);
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_COOLDOWN, 250, None);
                }
            }
            None => {
                limiter.until = None;
                if c.prompt.set_enabled(true) {
                    c.prompt.set_message("You can try again.", false);
                }
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_COOLDOWN);
                }
            }
        }
    }

    /// Shows an app's windows again and drops any prompt for it.
    fn reveal(&mut self, id: &str, activate: bool) -> Option<isize> {
        let windows = self.hidden.remove(id).unwrap_or_default();
        let mut front = None;
        for h in windows {
            if win::show(h, activate) {
                front = Some(h);
            }
        }
        self.save_hidden();
        self.queue.retain(|q| q != id);
        if self.current.as_ref().is_some_and(|c| c.is_app(id)) {
            self.close_prompt();
        }
        front
    }

    fn presence(&self, t: &TrustedDevice) -> Presence {
        self.devices
            .presence
            .get(&t.address)
            .copied()
            .unwrap_or_default()
    }

    fn note(&mut self, text: &str) {
        if self.history.len() >= 200 {
            self.history.remove(0);
        }
        self.history.push(format!("{}  {text}", win::clock()));
    }

    fn update_presence(&mut self) {
        for t in self.cfg.trusted_devices.clone() {
            let now = match self.presence(&t) {
                Presence::Checking => continue,
                Presence::Nearby => "nearby",
                Presence::Leaving(_) => "not answering",
                Presence::Away => "gone",
            };
            if self.noted.insert(t.address, now) != Some(now) {
                self.note(&format!("{}: {now}", t.name));
            }
        }
        let here = self
            .cfg
            .trusted_devices
            .iter()
            .find(|t| self.presence(t).here())
            .map(|t| t.name.clone());
        if !self.policy.set_device_present(here.is_some()) {
            return;
        }
        if let Some(name) = here {
            self.status = format!("{name} is nearby. Apps open without the PIN.");
            self.note(&format!("Apps open: {name} is nearby"));
            let ids: Vec<String> = self
                .cfg
                .protected_apps
                .iter()
                .map(|a| a.id.clone())
                .collect();
            for id in ids {
                if self.policy.access(&id).is_open() {
                    self.reveal(&id, false);
                }
            }
        } else {
            self.status = "No trusted device is nearby. Apps are locked.".into();
            self.note("Apps locked: no trusted device is nearby");
            self.tick();
        }
    }

    // Hidden windows are also written to disk: if Lock.IT is killed, the
    // next start finds them again instead of leaving them invisible for good.

    fn save_hidden(&mut self) {
        let all: BTreeSet<isize> = self.hidden.values().flatten().copied().collect();
        if all == self.saved_hidden {
            return;
        }
        let file = self.dir.join("hidden.json");
        let list: Vec<(isize, u32)> = all.iter().map(|&h| (h, win::app_pid(h))).collect();
        let _ = if all.is_empty() {
            std::fs::remove_file(file)
        } else {
            config::write_atomic(&file, &serde_json::to_string(&list).unwrap_or_default())
        };
        self.saved_hidden = all;
    }

    fn recover_hidden(&mut self) {
        let text = std::fs::read_to_string(self.dir.join("hidden.json")).unwrap_or_default();
        let list: Vec<(isize, u32)> = serde_json::from_str(&text).unwrap_or_default();
        if list.is_empty() {
            return;
        }
        let procs = win::processes();
        let mut left: BTreeMap<isize, u32> = list
            .iter()
            .copied()
            .filter(|&(h, pid)| win::app_pid(h) == pid)
            .collect();
        self.saved_hidden = list.into_iter().map(|x| x.0).collect();
        if self.cfg.pin.is_some() {
            for app in &self.cfg.protected_apps {
                let pids = win::target_pids(app, &procs);
                let mine: Vec<isize> = left
                    .iter()
                    .filter(|(_, pid)| pids.contains(pid))
                    .map(|(&h, _)| h)
                    .collect();
                left.retain(|h, _| !mine.contains(h));
                self.hidden.entry(app.id.clone()).or_default().extend(mine);
            }
        }
        // Nothing would ever ask for these again, for instance because the
        // configuration was deleted after a forgotten PIN.
        for h in left.into_keys() {
            win::show(h, false);
        }
    }

    fn apply_hotkey(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
            self.hotkey_failed = self.cfg.settings.enable_global_hotkey
                && RegisterHotKey(
                    Some(self.hwnd),
                    HOTKEY_ID,
                    MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                    b'L' as u32,
                )
                .is_err();
        }
    }

    fn set_timer(&self) {
        unsafe {
            SetTimer(
                Some(self.hwnd),
                TIMER_MONITOR,
                self.cfg.settings.monitor_ms,
                None,
            );
        }
    }

    fn tray(&self, action: NOTIFY_ICON_MESSAGE) {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: app_icon(unsafe { GetSystemMetrics(SM_CXSMICON) }),
            ..Default::default()
        };
        for (slot, c) in data.szTip.iter_mut().zip(HSTRING::from("Lock.IT").iter()) {
            *slot = *c;
        }
        unsafe {
            let _ = Shell_NotifyIconW(action, &data);
        }
    }

    fn publish(&self) {
        let snap = Snapshot {
            apps: self
                .cfg
                .protected_apps
                .iter()
                .map(|a| AppView {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    path: a.path.clone(),
                    access: self.policy.access(&a.id),
                    running: self.running.get(&a.id).is_some_and(|r| !r.is_empty()),
                    blocked: self.blocked.contains(&a.id),
                })
                .collect(),
            trusted: self
                .cfg
                .trusted_devices
                .iter()
                .map(|t| (t.clone(), self.presence(t)))
                .collect(),
            paired: self.devices.paired.clone(),
            device_error: self.devices.error.clone(),
            pin_set: self.cfg.pin.is_some(),
            app_pin_set: self.cfg.app_pin.is_some(),
            settings: self.cfg.settings.clone(),
            startup: self.startup,
            hotkey_failed: self.hotkey_failed,
            status: self.status.clone(),
            history: self.history.clone(),
        };
        let mut slot = self.shared.snapshot.lock().unwrap();
        if **slot != snap {
            *slot = Arc::new(snap);
            drop(slot);
            if let Some(ctx) = self.shared.ctx.get() {
                ctx.request_repaint();
            }
        }
    }

    fn exit(&mut self) -> ! {
        for h in std::mem::take(&mut self.hidden).into_values().flatten() {
            win::show(h, false);
        }
        self.save_hidden();
        self.tray(NIM_DELETE);
        notify::clear();
        std::process::exit(0);
    }
}

pub fn is_dark(theme: Theme) -> bool {
    match theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::System => {
            use windows::Win32::System::Registry::*;
            let (mut v, mut n) = (1u32, 4u32);
            unsafe {
                let _ = RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                    w!("AppsUseLightTheme"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some(&mut v as *mut _ as *mut _),
                    Some(&mut n),
                );
            }
            v == 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_wrong_pins_block_even_the_right_one() {
        let pin = Some(PinRecord::create("1234"));
        let mut l = Limiter {
            failed: 0,
            until: None,
        };
        assert!(l.check(&pin, "0000").unwrap_err().contains("2 tries"));
        assert!(l.check(&pin, "0000").unwrap_err().contains("1 try"));
        assert!(l.check(&pin, "0000").unwrap_err().contains("Too many"));
        assert!(l.check(&pin, "1234").is_err());
        l.until = Some(Instant::now());
        assert!(l.check(&pin, "1234").is_ok());
    }

    #[test]
    fn no_pin_never_matches() {
        assert!(
            Limiter {
                failed: 0,
                until: None
            }
            .check(&None, "")
            .is_err()
        );
    }
}
