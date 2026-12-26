//! Keeps the content of notifications private while their app is locked.
//!
//! Windows can't hide only the text, so each notification of a locked app is
//! removed as soon as it arrives and replaced by one that just names the app.
//! Banners take Windows a moment to draw; removed quickly enough, they never
//! appear. There is no event for programs without a package, hence the polling.

use crate::bluetooth::wait;
use crate::config::{self, display_name, file_name};
use crate::engine::{AppView, Shared};
use crate::win;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{NotificationKinds, ToastNotification, ToastNotificationManager};
use windows::core::{HSTRING, Result};

const APP_ID: &str = "LockIT.Desktop.2";
const GROUP: &str = "locked";
const POLL: Duration = Duration::from_millis(20);
const IDLE: Duration = Duration::from_millis(200);
const LIMIT: Duration = Duration::from_secs(2);
/// Reading the Start menu takes a quarter of a second, so not for every stranger.
const REINDEX: Duration = Duration::from_secs(60);

pub fn start(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("notifications".into())
        .spawn(move || watch(&shared))
        .expect("start notification thread");
}

/// Removes every placeholder, as nothing is locked once Lock.IT has gone.
pub fn clear() {
    let _ = ToastNotificationManager::History().and_then(|h| h.ClearWithId(&app_id()));
}

fn app_id() -> HSTRING {
    config::instance_name(APP_ID)
}

fn watch(shared: &Shared) {
    clear();
    let registered = win::register_app_id(&app_id());
    let mut hider = Hider::default();
    loop {
        let snap = shared.snapshot();
        let active = registered && snap.pin_set && snap.settings.hide_notifications;
        let locked: Vec<&AppView> = snap
            .apps
            .iter()
            .filter(|a| active && !a.access.is_open())
            .collect();
        hider.set_locked(&locked);
        if locked.is_empty() {
            std::thread::sleep(IDLE);
            continue;
        }
        let allowed = hider.sweep(&locked).is_ok();
        shared
            .notifications_denied
            .store(!allowed, Ordering::Relaxed);
        std::thread::sleep(if allowed { POLL } else { LIMIT });
    }
}

#[derive(Default)]
struct Hider {
    listener: Option<UserNotificationListener>,
    /// How many notifications were hidden for each locked app.
    hidden: BTreeMap<String, u32>,
    /// Apps locked since the last sweep. What they had already shown is hidden
    /// too, but without announcing it as new.
    fresh: HashSet<String>,
    /// Notifications of other apps, so each one is looked up only once.
    ignored: HashSet<u32>,
    programs: HashMap<String, Vec<String>>,
    indexed: Option<Instant>,
}

impl Hider {
    fn set_locked(&mut self, locked: &[&AppView]) {
        self.hidden.retain(|id, count| {
            let keep = locked.iter().any(|a| a.id == *id);
            if !keep && *count > 0 {
                let _ = remove_placeholder(id);
            }
            keep
        });
        for app in locked {
            if !self.hidden.contains_key(&app.id) {
                self.hidden.insert(app.id.clone(), 0);
                self.fresh.insert(app.id.clone());
                self.ignored.clear();
            }
        }
    }

    /// Fails if Windows doesn't let Lock.IT read notifications.
    fn sweep(&mut self, locked: &[&AppView]) -> Result<()> {
        let listener = match &self.listener {
            Some(l) => l.clone(),
            None => {
                let l = UserNotificationListener::Current()?;
                if l.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
                    return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
                }
                self.listener.insert(l).clone()
            }
        };
        let list = match wait(
            listener.GetNotificationsAsync(NotificationKinds::Toast)?,
            LIMIT,
        ) {
            Ok(list) => list,
            Err(e) => {
                self.listener = None;
                return Err(e);
            }
        };
        let mut present = HashSet::new();
        let mut arrived: BTreeMap<&str, (&AppView, String, u32)> = BTreeMap::new();
        for item in &list {
            let id = item.Id()?;
            present.insert(id);
            if self.ignored.contains(&id) {
                continue;
            }
            // Fails for programs that have been uninstalled since.
            let Ok(info) = item.AppInfo() else {
                self.ignored.insert(id);
                continue;
            };
            let source = info.AppUserModelId().unwrap_or_default().to_string_lossy();
            let name = info
                .DisplayInfo()
                .and_then(|d| d.DisplayName())
                .unwrap_or_default()
                .to_string_lossy();
            match self.owner(&source, &name, locked) {
                Some(app) => {
                    let _ = listener.RemoveNotification(id);
                    arrived.entry(&app.id).or_insert_with(|| (app, name, 0)).2 += 1;
                }
                None => {
                    self.ignored.insert(id);
                }
            }
        }
        self.ignored.retain(|id| present.contains(id));
        for (id, (app, name, new)) in arrived {
            let count = self.hidden.entry(id.to_owned()).or_default();
            *count += new;
            let _ = show_placeholder(app, &name, *count, self.fresh.contains(id));
        }
        self.fresh.clear();
        Ok(())
    }

    fn owner<'a>(
        &mut self,
        source: &str,
        name: &str,
        locked: &[&'a AppView],
    ) -> Option<&'a AppView> {
        let source = source.to_lowercase();
        if source == app_id().to_string_lossy().to_lowercase() {
            return None;
        }
        let mut programs = programs_of(&source, &self.programs);
        if programs.is_empty() && self.indexed.is_none_or(|at| at.elapsed() > REINDEX) {
            self.programs = win::start_menu_programs();
            self.indexed = Some(Instant::now());
            programs = programs_of(&source, &self.programs);
        }
        locked
            .iter()
            .copied()
            .find(|a| belongs(&source, name, &programs, &a.name, &a.path))
    }
}

/// File names of the programs behind a notification's app ID.
fn programs_of(source: &str, start_menu: &HashMap<String, Vec<String>>) -> Vec<String> {
    // Tray icon balloons: Windows makes up an ID and notes the program.
    if let Some(key) = source.strip_prefix("notifyicongeneratedaumid_") {
        return win::tray_icon_program(key)
            .map(|p| file_name(&p).to_lowercase())
            .into_iter()
            .collect();
    }
    if let Some(found) = start_menu.get(source) {
        return found.clone();
    }
    // Browsers add the profile or web app to their own ID, as in `Chrome.UserData.Profile1`.
    start_menu
        .iter()
        .filter(|(id, _)| {
            source
                .strip_prefix(id.as_str())
                .is_some_and(|rest| rest.starts_with('.'))
        })
        .max_by_key(|(id, _)| id.len())
        .map(|(_, found)| found.clone())
        .unwrap_or_default()
}

fn belongs(source: &str, shown_name: &str, programs: &[String], exe: &str, path: &str) -> bool {
    let exe = exe.to_lowercase();
    if let Some(family) = store_family(path) {
        return source.split('!').next() == Some(&family);
    }
    if !programs.is_empty() {
        return programs.contains(&exe);
    }
    // Some programs use their path as the ID. The name is the last resort.
    file_name(source) == exe || shown_name.eq_ignore_ascii_case(display_name(&exe))
}

/// The package family of a Store app, from its folder
/// `WindowsApps\Name_1.0.0.0_x64__publisher`.
fn store_family(path: &str) -> Option<String> {
    let path = path.to_lowercase();
    let folder = path.split_once("\\windowsapps\\")?.1.split('\\').next()?;
    let (name, publisher) = (folder.split('_').next()?, folder.rsplit_once('_')?.1);
    Some(format!("{name}_{publisher}"))
}

/// Notification tags can't be longer than this.
fn tag(app: &str) -> HSTRING {
    app.chars().take(64).collect::<String>().into()
}

fn show_placeholder(app: &AppView, name: &str, count: u32, quiet: bool) -> Result<()> {
    let name = win::escape(if name.trim().is_empty() {
        display_name(&app.name)
    } else {
        name
    });
    let text = placeholder_text(&name, count);
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(format!(
        "<toast><visual><binding template='ToastGeneric'><text>{text}</text><text>Unlock the app to read it.</text></binding></visual></toast>"
    )))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    toast.SetTag(&tag(&app.id))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
    toast.SetSuppressPopup(quiet)?;
    ToastNotificationManager::CreateToastNotifierWithId(&app_id())?.Show(&toast)
}

fn placeholder_text(name: &str, count: u32) -> String {
    match count {
        1 => format!("You got a notification from {name}"),
        n => format!("You got {n} notifications from {name}"),
    }
}

fn remove_placeholder(app: &str) -> Result<()> {
    ToastNotificationManager::History()?.RemoveGroupedTagWithId(
        &tag(app),
        &HSTRING::from(GROUP),
        &app_id(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owns(source: &str, exe: &str, path: &str) -> bool {
        let menu = HashMap::from([
            ("chrome".to_owned(), vec!["chrome.exe".to_owned()]),
            (
                "com.squirrel.discord.discord".to_owned(),
                vec!["discord.exe".to_owned()],
            ),
        ]);
        let source = source.to_lowercase();
        belongs(&source, "", &programs_of(&source, &menu), exe, path)
    }

    #[test]
    fn finds_the_program_behind_a_notification() {
        assert!(owns(
            "com.squirrel.Discord.Discord",
            "Discord.exe",
            r"C:\d\Discord.exe"
        ));
        assert!(owns("Chrome", "chrome.exe", r"C:\c\chrome.exe"));
        assert!(owns(
            "Chrome.UserData.Profile1",
            "chrome.exe",
            r"C:\c\chrome.exe"
        ));
        assert!(!owns("Chromecast", "chrome.exe", r"C:\c\chrome.exe"));
        assert!(!owns("Chrome", "Discord.exe", r"C:\d\Discord.exe"));
        assert!(owns(
            r"{6D809377-6AF0-444B-8957-A3773F02200E}\Foo\foo.exe",
            "Foo.exe",
            r"C:\Program Files\Foo\Foo.exe"
        ));
    }

    #[test]
    fn matches_store_apps_by_package() {
        let path = r"C:\Program Files\WindowsApps\5319275A.WhatsAppDesktop_2.2_x64__cv1g1gvanyjgm\WhatsApp.exe";
        assert!(owns(
            "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App",
            "WhatsApp.exe",
            path
        ));
        assert!(!owns(
            "5319275A.Other_cv1g1gvanyjgm!App",
            "WhatsApp.exe",
            path
        ));
    }

    #[test]
    fn placeholders_name_only_the_app() {
        assert_eq!(
            placeholder_text("WhatsApp", 1),
            "You got a notification from WhatsApp"
        );
        assert_eq!(
            placeholder_text("Google Chrome", 3),
            "You got 3 notifications from Google Chrome"
        );
    }

    #[test]
    fn falls_back_to_the_shown_name() {
        assert!(belongs(
            "unknown.id",
            "Slack",
            &[],
            "slack.exe",
            r"C:\s\slack.exe"
        ));
        assert!(!belongs(
            "unknown.id",
            "",
            &[],
            "slack.exe",
            r"C:\s\slack.exe"
        ));
    }
}
