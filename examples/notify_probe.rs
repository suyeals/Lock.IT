//! Counts waiting notifications that contain the given text, for tests/e2e.py.
//! Prints nothing about any other notification.
use windows::UI::Notifications::Management::UserNotificationListener;
use windows::UI::Notifications::{NotificationKinds, UserNotification};
use windows::core::Result;

fn contains(item: &UserNotification, text: &str) -> Result<bool> {
    for binding in &item.Notification()?.Visual()?.Bindings()? {
        for element in &binding.GetTextElements()? {
            if element.Text()?.to_string_lossy().contains(text) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn main() -> Result<()> {
    let text = std::env::args().nth(1).expect("text to look for");
    let list = UserNotificationListener::Current()?
        .GetNotificationsAsync(NotificationKinds::Toast)?
        .join()?;
    let found = list
        .into_iter()
        .filter(|n| contains(n, &text).unwrap_or(false))
        .count();
    println!("{found}");
    Ok(())
}
