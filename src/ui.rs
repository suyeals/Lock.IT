//! The main window. Shows the engine's latest snapshot and sends it commands.

use crate::bluetooth::{Device, Presence};
use crate::config::{self, INTERVALS, Theme};
use crate::engine::{AppView, Command, PinKind, Reply, Shared, Snapshot};
use crate::policy::Access;
use crate::win::{self, RunningWindow};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, RichText, Sense,
    Stroke, TextureHandle, Ui, Vec2, vec2,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, mpsc::TryRecvError};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindowAsync};

const VERSION: &str = concat!("Lock.IT v", env!("CARGO_PKG_VERSION"));
const REPO: &str = "https://github.com/suyeals/Lock.IT";
const ORIGINAL_REPO: &str = "https://github.com/gexos/window-guard";
const HELP: &str = include_str!("../LockIT_Help.html");
const ICON: &[u8] = include_bytes!("../assets/lockit_icon.png");

struct Palette {
    bg: Color32,
    side: Color32,
    card: Color32,
    line: Color32,
    control: Color32,
    hover: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    good: Color32,
    warn: Color32,
    bad: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}
const DARK: Palette = Palette {
    bg: hex(0x161a21),
    side: hex(0x11141a),
    card: hex(0x1f242d),
    line: hex(0x303744),
    control: hex(0x2b323e),
    hover: hex(0x364050),
    text: hex(0xeef1f6),
    muted: hex(0xa3adbd),
    accent: hex(0x7450c8),
    good: hex(0x6fd3a0),
    warn: hex(0xf0b95c),
    bad: hex(0xff9a8f),
};
const LIGHT: Palette = Palette {
    bg: hex(0xf4f6f9),
    side: hex(0xe9edf3),
    card: hex(0xffffff),
    line: hex(0xd6dce5),
    control: hex(0xe8ecf2),
    hover: hex(0xdae1ea),
    text: hex(0x1a2130),
    muted: hex(0x566174),
    accent: hex(0x5f3bb3),
    good: hex(0x0f7348),
    warn: hex(0x8a5700),
    bad: hex(0xb3261e),
};

fn pal(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Apps,
    Devices,
    Settings,
    Diagnostics,
    About,
}

#[derive(Default)]
struct PinForm {
    current: String,
    new: String,
    again: String,
}

enum Dialog {
    Pin(PinKind, PinForm),
    AddRunning {
        windows: Vec<RunningWindow>,
        filter: String,
    },
    Remove {
        id: String,
        name: String,
    },
    Trust {
        device: Device,
        pin: String,
    },
}

pub struct Gui {
    shared: Arc<Shared>,
    page: Page,
    dialog: Option<Dialog>,
    dialog_error: String,
    focus_first: bool,
    /// Replies still on their way; the flag marks the one the dialog waits for.
    pending: Vec<(Receiver<Reply>, bool)>,
    /// An error from an action outside a dialog.
    error: Option<String>,
    /// First-run PIN questions already shown, so Cancel is respected.
    asked: (bool, bool),
    icons: HashMap<String, Option<TextureHandle>>,
    logo: Option<TextureHandle>,
    report: String,
    hwnd: isize,
}

pub fn run(shared: Arc<Shared>) -> eframe::Result {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/tray_icon_32.png"))
        .unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Lock.IT")
            .with_inner_size([940.0, 620.0])
            .with_min_inner_size([760.0, 480.0])
            .with_icon(icon),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "Lock.IT",
        options,
        Box::new(|cc| Ok(Box::new(Gui::new(cc, shared)))),
    )
}

impl Gui {
    fn new(cc: &eframe::CreationContext<'_>, shared: Arc<Shared>) -> Self {
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        };
        shared.main.store(hwnd, Ordering::Release);
        unsafe {
            let _ = DwmSetWindowAttribute(
                win::hwnd(hwnd),
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &DWMWCP_ROUND as *const _ as *const _,
                4,
            );
        }
        let _ = shared.ctx.set(cc.egui_ctx.clone());
        style(&cc.egui_ctx);
        Self {
            shared,
            page: Page::Apps,
            dialog: None,
            dialog_error: String::new(),
            focus_first: false,
            pending: Vec::new(),
            error: None,
            asked: (false, false),
            icons: HashMap::new(),
            logo: None,
            report: String::new(),
            hwnd,
        }
    }

    fn send(&mut self, command: Command, from_dialog: bool) {
        self.error = None;
        self.dialog_error.clear();
        self.pending.push((self.shared.send(command), from_dialog));
    }

    fn open_dialog(&mut self, d: Dialog) {
        self.dialog = Some(d);
        self.dialog_error.clear();
        self.focus_first = true;
    }

    fn busy(&self) -> bool {
        self.pending.iter().any(|p| p.1)
    }

    fn collect_replies(&mut self, ctx: &egui::Context) {
        let mut done = Vec::new();
        self.pending.retain(|(rx, dialog)| match rx.try_recv() {
            Ok(r) => {
                done.push((r, *dialog));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        for (reply, dialog) in done {
            match (reply, dialog) {
                (Ok(_), true) => self.dialog = None,
                (Err(e), true) => {
                    self.dialog_error = e;
                    self.focus_first = true;
                }
                (Ok(_), false) => {}
                (Err(e), false) => self.error = Some(e),
            }
        }
        if !self.pending.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
    }

    fn icon(&mut self, ctx: &egui::Context, path: &str) -> Option<TextureHandle> {
        self.icons
            .entry(path.to_owned())
            .or_insert_with(|| {
                let px = win::exe_icon(path)?;
                let img = egui::ColorImage::from_rgba_premultiplied([32, 32], &px);
                Some(ctx.load_texture(path, img, Default::default()))
            })
            .clone()
    }

    fn app_icon(&mut self, ui: &mut Ui, path: &str, size: f32) {
        match self.icon(&ui.ctx().clone(), path) {
            Some(t) => {
                ui.add(egui::Image::new(&t).fit_to_exact_size(Vec2::splat(size)));
            }
            None => {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
                ui.painter().rect_filled(r, 10, pal(ui).control);
            }
        }
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let snap = self.shared.snapshot();
        ctx.set_theme(match snap.settings.theme {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        });
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if snap.settings.close_to_tray {
                unsafe {
                    let _ = ShowWindowAsync(win::hwnd(self.hwnd), SW_HIDE);
                }
            } else {
                self.send(Command::Exit, false);
            }
        }
        self.collect_replies(&ctx);

        // First run: ask for one PIN, then the other.
        if self.dialog.is_none() && !snap.pin_set && !self.asked.0 {
            self.asked.0 = true;
            self.open_dialog(Dialog::Pin(PinKind::Lock, PinForm::default()));
        } else if self.dialog.is_none() && snap.pin_set && !snap.app_pin_set && !self.asked.1 {
            self.asked = (true, true);
            self.open_dialog(Dialog::Pin(PinKind::App, PinForm::default()));
        }

        let p = pal(ui);
        ui.painter().rect_filled(ui.max_rect(), 0, p.bg);
        egui::Panel::left("nav")
            .exact_size(228.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(p.side)
                    .corner_radius(20)
                    .outer_margin(Margin {
                        left: 12,
                        right: 0,
                        top: 12,
                        bottom: 12,
                    })
                    .inner_margin(Margin::symmetric(12, 18)),
            )
            .show(ui, |ui| self.sidebar(ui, &snap));
        egui::Panel::bottom("status")
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(p.bg)
                    .inner_margin(Margin::symmetric(28, 10)),
            )
            .show(ui, |ui| {
                let (text, color) = match &self.error {
                    Some(e) => (e.as_str(), p.bad),
                    None => (snap.status.as_str(), p.muted),
                };
                ui.label(RichText::new(text).size(13.0).color(color));
            });
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin {
                left: 28,
                right: 28,
                top: 24,
                bottom: 0,
            }))
            .show(ui, |ui| match self.page {
                Page::Apps => self.apps_page(ui, &snap),
                Page::Devices => self.devices_page(ui, &snap),
                Page::Settings => self.settings_page(ui, &snap),
                Page::Diagnostics => self.diagnostics_page(ui),
                Page::About => self.about_page(ui),
            });
        self.show_dialog(&ctx, &snap);
    }
}

impl Gui {
    fn sidebar(&mut self, ui: &mut Ui, snap: &Snapshot) {
        ui.horizontal(|ui| {
            let logo = self.logo(ui.ctx());
            ui.add(egui::Image::new(&logo).fit_to_exact_size(Vec2::splat(30.0)));
            ui.label(semibold("Lock.IT", 18.0));
        });
        ui.add_space(20.0);
        for (page, name) in [
            (Page::Apps, "Protected apps"),
            (Page::Devices, "Trusted devices"),
            (Page::Settings, "Settings"),
            (Page::Diagnostics, "Diagnostics"),
            (Page::About, "Help and about"),
        ] {
            let p = pal(ui);
            let on = self.page == page;
            let b = egui::Button::new(RichText::new(name).size(14.0).color(if on {
                Color32::WHITE
            } else {
                p.text
            }))
            .fill(if on { p.accent } else { Color32::TRANSPARENT })
            .stroke(Stroke::NONE)
            .right_text("")
            .min_size(vec2(ui.available_width(), 36.0));
            if ui.add(b).clicked() {
                self.page = page;
                self.error = None;
                if page == Page::Diagnostics {
                    self.report = report(snap);
                }
            }
            ui.add_space(2.0);
        }
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            if snap.settings.enable_global_hotkey && !snap.hotkey_failed {
                ui.label(muted(ui, "Ctrl+Shift+L"));
            }
            let b = egui::Button::new(RichText::new("Lock all now").size(14.0))
                .min_size(vec2(ui.available_width(), 38.0));
            let r = ui.add_enabled(snap.pin_set && !snap.apps.is_empty(), b);
            if r.on_hover_text("Every app then needs the PIN, even with a trusted device nearby")
                .clicked()
            {
                self.send(Command::LockAll, false);
            }
        });
    }

    fn logo(&mut self, ctx: &egui::Context) -> TextureHandle {
        self.logo
            .get_or_insert_with(|| {
                let d = eframe::icon_data::from_png_bytes(ICON).unwrap_or_default();
                let img = egui::ColorImage::from_rgba_unmultiplied(
                    [d.width as usize, d.height as usize],
                    &d.rgba,
                );
                let opt = egui::TextureOptions {
                    mipmap_mode: Some(egui::TextureFilter::Linear),
                    ..egui::TextureOptions::LINEAR
                };
                ctx.load_texture("logo", img, opt)
            })
            .clone()
    }

    fn apps_page(&mut self, ui: &mut Ui, snap: &Snapshot) {
        ui.horizontal(|ui| {
            ui.label(semibold("Protected apps", 24.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if primary(ui, "Add running app").clicked() {
                    self.open_dialog(Dialog::AddRunning {
                        windows: win::running_windows(),
                        filter: String::new(),
                    });
                }
                if ui
                    .button("Browse...")
                    .on_hover_text("Choose a program file (.exe)")
                    .clicked()
                {
                    self.browse();
                }
            });
        });
        ui.add_space(4.0);
        ui.label(muted(ui, "A locked app's windows stay hidden until you enter the app lock PIN or a trusted device is nearby."));
        ui.add_space(14.0);

        if !snap.pin_set {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(
                            "Set a PIN to turn protection on. Until then, nothing is locked.",
                        )
                        .color(pal(ui).warn),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary(ui, "Set PIN").clicked() {
                            self.open_dialog(Dialog::Pin(PinKind::Lock, PinForm::default()));
                        }
                    });
                });
            });
            ui.add_space(8.0);
        } else if !snap.app_pin_set {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Set a Lock.IT PIN. Until then, anyone can open this window from the tray.").color(pal(ui).warn));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary(ui, "Set PIN").clicked() {
                            self.open_dialog(Dialog::Pin(PinKind::App, PinForm::default()));
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
        if snap.apps.is_empty() {
            card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(semibold("No apps yet", 16.0));
                ui.label(muted(
                    ui,
                    "Open the app you want to protect, then choose Add running app.",
                ));
            });
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for a in &snap.apps {
                    card(ui, |ui| self.app_row(ui, snap, a));
                    ui.add_space(8.0);
                }
            });
    }

    fn app_row(&mut self, ui: &mut Ui, snap: &Snapshot, a: &AppView) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            self.app_icon(ui, &a.path, 32.0);
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Remove").clicked() {
                    if snap.settings.confirm_remove {
                        self.open_dialog(Dialog::Remove { id: a.id.clone(), name: config::display_name(&a.name).to_owned() });
                    } else {
                        self.send(Command::Remove(a.id.clone()), false);
                    }
                }
                let open = a.access.is_open();
                let b = egui::Button::new(if open { "Lock" } else { "Unlock" }).min_size(vec2(68.0, 0.0));
                if ui.add_enabled(snap.pin_set, b).clicked() {
                    self.send(if open { Command::Lock(a.id.clone()) } else { Command::Unlock(a.id.clone()) }, false);
                }
                ui.add_space(8.0);
                let (text, color) = match a.access {
                    _ if !snap.pin_set => ("Not protected yet", p.warn),
                    _ if a.blocked => ("Can't be hidden", p.bad),
                    Access::Locked => ("Locked", p.text),
                    Access::PinRequired => ("Locked, PIN only", p.text),
                    Access::Unlocked => ("Unlocked", p.good),
                    Access::Trusted => ("Open, device nearby", p.good),
                };
                let r = ui.label(RichText::new(text).size(13.0).color(color));
                if a.blocked {
                    r.on_hover_text("This app runs as administrator. Run Lock.IT as administrator to protect it.");
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(semibold(config::display_name(&a.name), 15.0)).truncate());
                        if a.running {
                            ui.label(muted(ui, "Running"));
                        }
                    });
                    ui.add(egui::Label::new(muted(ui, &a.path)).truncate()).on_hover_text(&a.path);
                });
            });
        });
    }

    fn browse(&mut self) {
        if let Some(f) = rfd::FileDialog::new()
            .set_title("Choose an app")
            .add_filter("Windows programs", &["exe"])
            .pick_file()
        {
            let path = f.to_string_lossy().into_owned();
            self.send(
                Command::Add {
                    name: config::file_name(&path),
                    path,
                },
                false,
            );
        }
    }

    fn devices_page(&mut self, ui: &mut Ui, snap: &Snapshot) {
        ui.horizontal(|ui| {
            ui.label(semibold("Trusted devices", 24.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("Bluetooth settings")
                    .on_hover_text("Pair or connect a device in Windows")
                    .clicked()
                    && let Err(e) = win::open("ms-settings:bluetooth")
                {
                    self.error = Some(e);
                }
            });
        });
        ui.add_space(4.0);
        ui.label(muted(
            ui,
            "While a trusted device is nearby, apps open without the PIN, even if it drops its Bluetooth connection to save power. They lock when it stops answering for the time chosen in Settings. Lock all always wins: those apps need the PIN.",
        ));
        ui.add_space(14.0);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if let Some(e) = &snap.device_error {
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Windows can't read Bluetooth devices right now, so no device counts as nearby.").color(pal(ui).bad));
                    ui.label(muted(ui, e));
                });
                ui.add_space(8.0);
            }
            if let Some((text, open)) = summary(snap) {
                ui.label(RichText::new(text).color(if open { pal(ui).good } else { pal(ui).warn }));
                ui.add_space(8.0);
            }
            for (d, presence) in &snap.trusted {
                card(ui, |ui| {
                    let (state, good) = match presence {
                        Presence::Nearby => ("Nearby".to_owned(), true),
                        Presence::Leaving(0) => ("No answer, checking once more".into(), false),
                        Presence::Leaving(s) => (format!("No answer, gone in {s} s"), false),
                        Presence::Checking => ("Checking...".into(), false),
                        Presence::Away => ("Not nearby".into(), false),
                    };
                    device_row(ui, &d.name, &d.address, (&state, good), |ui| {
                        if ui.button("Remove").clicked() {
                            self.send(Command::Untrust(d.address.clone()), false);
                        }
                    });
                });
                ui.add_space(8.0);
            }
            let others: Vec<&Device> = snap.paired.iter().filter(|d| !snap.trusted.iter().any(|(t, _)| d.has(&t.address))).collect();
            if snap.trusted.is_empty() {
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(semibold("No trusted devices", 16.0));
                    ui.label(muted(ui, "Choose something you carry with you. A mouse or keyboard that stays at the desk would keep apps open when you leave."));
                });
                ui.add_space(8.0);
            }
            ui.add_space(12.0);
            ui.label(semibold("Paired with this PC", 16.0));
            ui.label(muted(ui, "Not used until you choose Trust. After that, a phone moves to the top of this page and shows as Nearby while it is in range."));
            ui.add_space(6.0);
            if others.is_empty() {
                ui.label(muted(ui, "No other paired devices. Pair one in Bluetooth settings and it appears here."));
            }
            for d in others {
                card(ui, |ui| {
                    device_row(ui, &d.name, d.address(), ("Not trusted", false), |ui| {
                        let b = ui.add_enabled(snap.pin_set, egui::Button::new("Trust"));
                        if b.on_disabled_hover_text("Set a PIN first").clicked() {
                            self.open_dialog(Dialog::Trust { device: d.clone(), pin: String::new() });
                        }
                    });
                });
                ui.add_space(8.0);
            }
        });
    }

    fn settings_page(&mut self, ui: &mut Ui, snap: &Snapshot) {
        ui.label(semibold("Settings", 24.0));
        ui.add_space(14.0);
        let mut s = snap.settings.clone();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            card(ui, |ui| {
                setting(ui, "App lock PIN", if snap.pin_set { "Opens your protected apps." } else { "Not set, so nothing is locked." }, |ui| {
                    if ui.button(if snap.pin_set { "Change PIN" } else { "Set PIN" }).clicked() {
                        self.open_dialog(Dialog::Pin(PinKind::Lock, PinForm::default()));
                    }
                });
                let note = if snap.app_pin_set { "Opens this window from the tray, and is needed to exit." } else { "Not set, so anyone can open this window." };
                setting(ui, "Lock.IT PIN", note, |ui| {
                    if ui.add_enabled(snap.pin_set, egui::Button::new(if snap.app_pin_set { "Change PIN" } else { "Set PIN" })).clicked() {
                        self.open_dialog(Dialog::Pin(PinKind::App, PinForm::default()));
                    }
                });
            });
            ui.add_space(8.0);
            card(ui, |ui| {
                let mut startup = snap.startup;
                if toggle(ui, "Start with Windows", "Starts at sign-in, before your other startup apps.", &mut startup) {
                    self.send(Command::Startup(startup), false);
                }
                toggle(ui, "Start hidden", "When started by Windows, show only the tray icon.", &mut s.start_hidden_at_startup);
                toggle(ui, "Close to tray", "The close button hides this window and protection stays on.", &mut s.close_to_tray);
                toggle(ui, "Confirm before removing an app", "", &mut s.confirm_remove);
                let note = if snap.hotkey_failed { "Another program already uses Ctrl+Shift+L." } else { "Press Ctrl+Shift+L anywhere to lock all apps." };
                toggle(ui, "Lock all shortcut", note, &mut s.enable_global_hotkey);
                let denied = s.hide_notifications && self.shared.notifications_denied.load(Ordering::Relaxed);
                let note = if denied {
                    "Windows blocks this. Turn on notification access in Settings > Privacy & security > Notifications."
                } else {
                    "While an app is locked, its notifications only say which app they are from."
                };
                toggle(ui, "Hide notification content", note, &mut s.hide_notifications);
            });
            ui.add_space(8.0);
            card(ui, |ui| {
                setting(ui, "Appearance", "", |ui| {
                    egui::ComboBox::from_id_salt("theme").selected_text(theme_name(s.theme)).width(130.0).show_ui(ui, |ui| {
                        for t in [Theme::System, Theme::Light, Theme::Dark] {
                            ui.selectable_value(&mut s.theme, t, theme_name(t));
                        }
                    });
                });
                setting(ui, "Lock when a trusted device is gone for", "Shorter locks sooner after you leave, but a weak signal may lock apps while you are here.", |ui| {
                    egui::ComboBox::from_id_salt("away").selected_text(duration(s.away_seconds)).width(130.0).show_ui(ui, |ui| {
                        for t in config::AWAY_SECONDS {
                            ui.selectable_value(&mut s.away_seconds, t, duration(t));
                        }
                    });
                });
                setting(ui, "Check for windows every", "Shorter hides windows sooner and uses more CPU.", |ui| {
                    egui::ComboBox::from_id_salt("ms").selected_text(format!("{} ms", s.monitor_ms)).width(130.0).show_ui(ui, |ui| {
                        for ms in INTERVALS {
                            ui.selectable_value(&mut s.monitor_ms, ms, format!("{ms} ms"));
                        }
                    });
                });
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Open configuration folder").clicked() {
                    let _ = std::fs::create_dir_all(config::dir());
                    self.error = win::open(config::dir()).err();
                }
                if ui.button("Open program folder").clicked() {
                    self.error = win::open(win::own_exe().parent().unwrap_or(&win::own_exe())).err();
                }
                if ui.button("Exit Lock.IT").on_hover_text("Shows all hidden windows and stops protection").clicked() {
                    self.send(Command::Exit, false);
                }
            });
            ui.add_space(16.0);
        });
        if s != snap.settings {
            self.send(Command::Settings(s), false);
        }
    }

    fn diagnostics_page(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(semibold("Diagnostics", 24.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Save...").clicked() {
                    let name = format!("LockIT_Diagnostics_v{}.txt", env!("CARGO_PKG_VERSION"));
                    if let Some(f) = rfd::FileDialog::new()
                        .set_file_name(name)
                        .add_filter("Text files", &["txt"])
                        .save_file()
                    {
                        self.error = std::fs::write(f, &self.report)
                            .err()
                            .map(|e| format!("Could not save the report: {e}"));
                    }
                }
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(self.report.clone());
                }
                if ui.button("Refresh").clicked() {
                    self.report = report(&self.shared.snapshot());
                }
            });
        });
        ui.add_space(4.0);
        ui.label(muted(
            ui,
            "Contains window titles and file paths. Check it before you share it.",
        ));
        ui.add_space(12.0);
        card(ui, |ui| {
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                ui.add(
                    egui::Label::new(RichText::new(&self.report).monospace().size(12.0))
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .selectable(true),
                );
            });
        });
    }

    fn about_page(&mut self, ui: &mut Ui) {
        ui.label(semibold("Help and about", 24.0));
        ui.add_space(14.0);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let logo = self.logo(ui.ctx());
                ui.add(egui::Image::new(&logo).fit_to_exact_size(Vec2::splat(64.0)));
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(semibold(VERSION, 18.0));
                    ui.label(
                        "Locks your apps with a PIN, and opens them while your phone is nearby.",
                    );
                    ui.label(muted(
                        ui,
                        "Based on Window Guard by Giorgos Xanthopoulos (gexos). MIT License.",
                    ));
                });
            });
        });
        ui.add_space(8.0);
        card(ui, |ui| {
            setting(ui, "User guide", "Opens in your browser.", |ui| {
                if ui.button("Open guide").clicked() {
                    let f = config::dir().join("LockIT_Help.html");
                    self.error = config::write_atomic(&f, HELP)
                        .map_err(|e| e.to_string())
                        .and_then(|_| win::open(&f))
                        .err();
                }
            });
            for (title, note, repo) in [
                (
                    "Lock.IT on GitHub",
                    "Source code, downloads and problem reports.",
                    REPO,
                ),
                (
                    "Original project",
                    "Window Guard by gexos, which this is based on.",
                    ORIGINAL_REPO,
                ),
            ] {
                setting(ui, title, note, |ui| {
                    if ui.button("Copy link").on_hover_text(repo).clicked() {
                        ui.ctx().copy_text(repo.into());
                    }
                    for (name, tail) in [
                        ("Issues", "/issues"),
                        ("Releases", "/releases"),
                        ("Repository", ""),
                    ] {
                        let link = format!("{repo}{tail}");
                        if ui.button(name).on_hover_text(&link).clicked() {
                            self.error = win::open(&link).err();
                        }
                    }
                });
            }
        });
        ui.add_space(12.0);
        ui.label(muted(ui, "Lock.IT hides windows for privacy. Someone who can end the program or edit its files can get past it. To secure the whole PC, lock Windows with Windows+L."));
    }

    fn show_dialog(&mut self, ctx: &egui::Context, snap: &Snapshot) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut command = None;
        let mut close = false;
        let busy = self.busy();
        let first = std::mem::take(&mut self.focus_first);
        let error = self.dialog_error.clone();
        let mut local_error = None;
        // egui remembers a size per id, so dialogs of different sizes can't share one.
        let kind = match dialog {
            Dialog::Pin(PinKind::Lock, _) => 0,
            Dialog::Pin(PinKind::App, _) => 4,
            Dialog::AddRunning { .. } => 1,
            Dialog::Remove { .. } => 2,
            Dialog::Trust { .. } => 3,
        };
        let frame = Frame::popup(&ctx.global_style())
            .inner_margin(24)
            .corner_radius(24);
        let modal = egui::Modal::new(egui::Id::unique(("dialog", kind))).frame(frame).show(ctx, |ui| {
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let p = pal(ui);
            match &mut dialog {
                Dialog::Pin(kind, f) => {
                    let app = *kind == PinKind::App;
                    let (set, name, note) = if app {
                        (snap.app_pin_set, "Lock.IT PIN", "Opens Lock.IT from the tray. Use a different PIN from the app lock PIN.")
                    } else {
                        (snap.pin_set, "app lock PIN", "Opens your protected apps.")
                    };
                    let confirm = set || app; // the first Lock.IT PIN needs the app lock PIN
                    ui.set_width(340.0);
                    ui.label(semibold(&format!("{} {name}", if set { "Change" } else { "Set" }), 19.0));
                    ui.label(muted(ui, &format!("{note} 4 to 12 digits. A forgotten PIN can't be recovered.")));
                    ui.add_space(10.0);
                    if confirm {
                        pin_field(ui, if set { "Current PIN" } else { "App lock PIN, to confirm it's you" }, &mut f.current, first);
                    }
                    pin_field(ui, "New PIN", &mut f.new, first && !confirm);
                    pin_field(ui, "New PIN again", &mut f.again, false);
                    let ok = buttons(ui, "Save PIN", &error, !busy && !f.new.is_empty(), &mut close);
                    if ok || (enter && !busy && !f.again.is_empty()) {
                        if !config::valid_pin(&f.new) {
                            local_error = Some("Use 4 to 12 digits.");
                        } else if f.new != f.again {
                            local_error = Some("The new PINs don't match.");
                        } else {
                            command = Some(Command::SetPin { kind: *kind, current: std::mem::take(&mut f.current), new: f.new.clone() });
                        }
                    }
                }
                Dialog::Trust { device, pin } => {
                    ui.set_width(340.0);
                    ui.label(semibold(&format!("Trust {}?", device.name), 19.0));
                    ui.label(muted(ui, "Anyone at this PC can open your protected apps while this device is nearby."));
                    ui.add_space(10.0);
                    pin_field(ui, "App lock PIN, to confirm", pin, first);
                    let ok = buttons(ui, "Trust device", &error, !busy && !pin.is_empty(), &mut close);
                    if ok || (enter && !busy && !pin.is_empty()) {
                        command = Some(Command::Trust { address: device.address().to_owned(), name: device.name.clone(), pin: std::mem::take(pin) });
                    }
                }
                Dialog::Remove { id, name } => {
                    ui.set_width(340.0);
                    ui.label(semibold(&format!("Remove {name}?"), 19.0));
                    ui.label(muted(ui, "It will open without the PIN from now on."));
                    if buttons(ui, "Remove app", &error, !busy, &mut close) {
                        command = Some(Command::Remove(id.clone()));
                    }
                }
                Dialog::AddRunning { windows, filter } => {
                    ui.set_width(600.0);
                    ui.horizontal(|ui| {
                        ui.label(semibold("Add running app", 19.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Refresh").clicked() {
                                *windows = win::running_windows();
                            }
                            let r = ui.add(egui::TextEdit::singleline(filter).hint_text("Search").desired_width(180.0));
                            if first {
                                r.request_focus();
                            }
                        });
                    });
                    ui.add_space(8.0);
                    let needle = filter.to_lowercase();
                    let mut shown = 0;
                    egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                        for w in windows.iter().filter(|w| w.title.to_lowercase().contains(&needle) || w.exe.to_lowercase().contains(&needle)) {
                            shown += 1;
                            let r = Frame::new().fill(p.bg).corner_radius(14).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    self.app_icon(ui, &w.path, 24.0);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let known = snap.apps.iter().any(|a| a.path.eq_ignore_ascii_case(&w.path));
                                        if known {
                                            ui.label(muted(ui, "Protected"));
                                        } else if ui.add_enabled(!busy, egui::Button::new("Add")).clicked() {
                                            command = Some(Command::Add { name: w.exe.clone(), path: w.path.clone() });
                                        }
                                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            ui.add(egui::Label::new(&w.title).truncate());
                                            ui.add(egui::Label::new(muted(ui, &w.exe)).truncate());
                                        });
                                    });
                                });
                            });
                            r.response.on_hover_text(if w.path.is_empty() { "Location unavailable" } else { &w.path });
                            ui.add_space(6.0);
                        }
                    });
                    if shown == 0 {
                        ui.label(muted(ui, "No matching windows. Open the app, then choose Refresh."));
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&error).color(p.bad));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            close |= ui.button("Close").clicked();
                        });
                    });
                }
            }
        });
        close |= modal.should_close() && !busy;
        if !close {
            self.dialog = Some(dialog);
        }
        if let Some(c) = command {
            self.send(c, true);
        } else if let Some(e) = local_error {
            self.dialog_error = e.into();
        }
    }
}

/// Says in one line why apps are open or locked. True while they are open.
fn summary(snap: &Snapshot) -> Option<(String, bool)> {
    let names = |f: fn(&Presence) -> bool| {
        snap.trusted
            .iter()
            .filter(|(_, p)| f(p))
            .map(|(d, _)| d.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let nearby = names(|p| *p == Presence::Nearby);
    let last = snap
        .trusted
        .iter()
        .filter_map(|(_, p)| {
            if let Presence::Leaving(s) = p {
                Some(*s)
            } else {
                None
            }
        })
        .max();
    Some(if snap.trusted.is_empty() {
        return None;
    } else if !nearby.is_empty() {
        (
            format!(
                "Apps are open because of: {nearby}. They lock when every trusted device is gone."
            ),
            true,
        )
    } else if let Some(s) = last {
        (
            format!("No trusted device answers. Apps lock in {s} seconds."),
            false,
        )
    } else {
        (
            "No trusted device is nearby. Apps need the PIN.".into(),
            false,
        )
    })
}

fn duration(seconds: u32) -> String {
    match seconds {
        60 => "1 minute".into(),
        s if s > 60 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

fn theme_name(t: Theme) -> &'static str {
    match t {
        Theme::System => "Match Windows",
        Theme::Light => "Light",
        Theme::Dark => "Dark",
    }
}

fn semibold(text: &str, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, FontFamily::Name("semibold".into())))
}

fn muted(ui: &Ui, text: &str) -> RichText {
    RichText::new(text).size(13.0).color(pal(ui).muted)
}

fn primary(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(pal(ui).accent))
}

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(20)
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, add)
        .inner
}

fn setting(ui: &mut Ui, title: &str, note: &str, control: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(40.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            control(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    if note.is_empty() {
                        ui.add_space(8.0);
                    }
                    ui.label(title);
                    if !note.is_empty() {
                        ui.label(muted(ui, note));
                    }
                });
            });
        });
    });
}

fn toggle(ui: &mut Ui, title: &str, note: &str, on: &mut bool) -> bool {
    let mut changed = false;
    setting(ui, title, note, |ui| {
        let (rect, mut r) = ui.allocate_exact_size(vec2(42.0, 24.0), Sense::click());
        if r.clicked() {
            *on = !*on;
            changed = true;
            r.mark_changed();
        }
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *on, title));
        let p = pal(ui);
        let t = ui.ctx().animate_bool(r.id, *on);
        let fill = if *on { p.accent } else { p.control };
        ui.painter().rect(
            rect,
            12,
            fill,
            Stroke::new(1.0, if *on { p.accent } else { p.muted }),
            egui::StrokeKind::Inside,
        );
        let x = egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), t);
        ui.painter().circle_filled(
            egui::pos2(x, rect.center().y),
            7.5,
            if *on { Color32::WHITE } else { p.muted },
        );
        if r.has_focus() {
            ui.painter().rect_stroke(
                rect.expand(3.0),
                15,
                Stroke::new(2.0, p.accent),
                egui::StrokeKind::Inside,
            );
        }
    });
    changed
}

fn device_row(
    ui: &mut Ui,
    name: &str,
    address: &str,
    (state, good): (&str, bool),
    action: impl FnOnce(&mut Ui),
) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            action(ui);
            ui.add_space(8.0);
            ui.label(
                RichText::new(state)
                    .size(13.0)
                    .color(if good { p.good } else { p.muted }),
            );
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(egui::Label::new(semibold(name, 15.0)).truncate());
                ui.label(muted(ui, address));
            });
        });
    });
}

fn pin_field(ui: &mut Ui, label: &str, value: &mut String, focus: bool) {
    let l = ui.label(label);
    let r = ui
        .add(
            egui::TextEdit::singleline(value)
                .password(true)
                .char_limit(12)
                .desired_width(f32::INFINITY),
        )
        .labelled_by(l.id);
    value.retain(|c| c.is_ascii_digit());
    if focus {
        r.request_focus();
    }
    ui.add_space(6.0);
}

/// Error line plus Cancel and the main action. True when the action is chosen.
fn buttons(ui: &mut Ui, action: &str, error: &str, enabled: bool, close: &mut bool) -> bool {
    if !error.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(error).color(pal(ui).bad));
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let r = ui
                .add_enabled_ui(enabled, |ui| primary(ui, action))
                .inner
                .clicked();
            *close |= ui.button("Cancel").clicked();
            r
        })
        .inner
    })
    .inner
}

fn report(snap: &Snapshot) -> String {
    use std::fmt::Write;
    let procs = win::processes();
    let mut out = format!("{VERSION} diagnostic report\n\n");
    let mut protected = std::collections::BTreeSet::new();
    for (i, a) in snap.apps.iter().enumerate() {
        let app = config::App {
            id: a.id.clone(),
            name: a.name.clone(),
            path: a.path.clone(),
            relock_on_close: true,
        };
        let pids = win::target_pids(&app, &procs);
        let _ = writeln!(
            out,
            "[{}] {}\nState: {:?}{}\nPath: {}\nProcess IDs: {:?}\n",
            i + 1,
            a.name,
            a.access,
            if a.blocked {
                " (Windows refused to hide it)"
            } else {
                ""
            },
            a.path,
            pids
        );
        protected.extend(pids);
    }
    let _ = writeln!(out, "TRUSTED DEVICES\n{}", "-".repeat(70));
    for (d, presence) in &snap.trusted {
        let _ = writeln!(out, "{} | {presence:?}", d.name);
    }
    if let Some(e) = &snap.device_error {
        let _ = writeln!(out, "Bluetooth error: {e}");
    }
    let _ = writeln!(out, "\nHISTORY\n{}", "-".repeat(70));
    for line in &snap.history {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "\nVISIBLE WINDOWS\n{}", "-".repeat(70));
    for w in win::running_windows() {
        let mark = if protected.contains(&w.pid) {
            " <== PROTECTED"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "PID={} | EXE={} | HWND={} | TITLE={}{mark}",
            w.pid, w.exe, w.hwnd, w.title
        );
    }
    out
}

fn style(ctx: &egui::Context) {
    // Segoe UI ships with Windows; egui's own font stays as the fallback.
    let mut fonts = egui::FontDefinitions::default();
    let base = fonts.families[&FontFamily::Proportional].clone();
    let dir = std::path::PathBuf::from(
        std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into()),
    )
    .join("Fonts");
    for (key, file, family) in [
        ("segoe", "segoeui.ttf", FontFamily::Proportional),
        (
            "segoe-semibold",
            "seguisb.ttf",
            FontFamily::Name("semibold".into()),
        ),
    ] {
        let mut list = base.clone();
        if let Ok(bytes) = std::fs::read(dir.join(file)) {
            fonts
                .font_data
                .insert(key.into(), Arc::new(egui::FontData::from_owned(bytes)));
            list.insert(0, key.into());
        }
        fonts.families.insert(family, list);
    }
    ctx.set_fonts(fonts);

    for (theme, p) in [(egui::Theme::Dark, &DARK), (egui::Theme::Light, &LIGHT)] {
        ctx.style_mut_of(theme, |s| {
            for (kind, size) in [
                (egui::TextStyle::Body, 14.0),
                (egui::TextStyle::Button, 14.0),
                (egui::TextStyle::Small, 12.0),
            ] {
                s.text_styles.insert(kind, FontId::proportional(size));
            }
            s.spacing.button_padding = vec2(12.0, 6.0);
            s.spacing.item_spacing = vec2(8.0, 4.0);
            s.spacing.interact_size.y = 30.0;
            s.spacing.scroll = egui::style::ScrollStyle::solid();
            s.spacing.scroll.bar_width = 8.0;
            s.interaction.selectable_labels = false;
            let v = &mut s.visuals;
            v.panel_fill = p.bg;
            v.window_fill = p.card;
            v.window_corner_radius = CornerRadius::same(24);
            v.menu_corner_radius = CornerRadius::same(16);
            v.window_stroke = Stroke::new(1.0, p.line);
            v.extreme_bg_color = p.bg;
            v.override_text_color = Some(p.text);
            v.selection.bg_fill = p.accent;
            v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
            let w = &mut v.widgets;
            for (state, fill, line) in [
                (&mut w.noninteractive, p.card, p.line),
                (&mut w.inactive, p.control, p.line),
                (&mut w.hovered, p.hover, p.muted),
                (&mut w.active, p.hover, p.accent),
                (&mut w.open, p.hover, p.accent),
            ] {
                state.bg_fill = fill;
                state.weak_bg_fill = fill;
                state.bg_stroke = Stroke::new(1.0, line);
                state.fg_stroke = Stroke::new(1.0, p.text);
                state.corner_radius = CornerRadius::same(14);
                state.expansion = 0.0;
            }
        });
    }
}
