//! The rules that decide whether an app may be open right now. No Windows calls.

use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Needs the PIN, or a trusted device to connect.
    Locked,
    /// Locked by hand. Only the PIN opens it, whatever devices are nearby.
    PinRequired,
    /// Opened with the PIN until the app closes.
    Unlocked,
    /// Open because a trusted device is connected.
    Trusted,
}

impl Access {
    pub fn is_open(self) -> bool {
        matches!(self, Access::Unlocked | Access::Trusted)
    }
}

#[derive(Default)]
pub struct Policy {
    unlocked: BTreeSet<String>,
    pin_required: BTreeSet<String>,
    device_present: bool,
}

impl Policy {
    pub fn new(pin_required: impl IntoIterator<Item = String>) -> Self {
        Self {
            pin_required: pin_required.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn access(&self, id: &str) -> Access {
        if self.unlocked.contains(id) {
            Access::Unlocked
        } else if self.pin_required.contains(id) {
            Access::PinRequired
        } else if self.device_present {
            Access::Trusted
        } else {
            Access::Locked
        }
    }

    pub fn device_present(&self) -> bool {
        self.device_present
    }

    pub fn pin_required(&self) -> impl Iterator<Item = &String> {
        self.pin_required.iter()
    }

    /// Lock by hand (Lock, Lock All, shortcut): overrides trusted devices.
    pub fn lock(&mut self, id: &str) {
        self.unlocked.remove(id);
        self.pin_required.insert(id.to_owned());
    }

    pub fn unlock_with_pin(&mut self, id: &str) {
        self.pin_required.remove(id);
        self.unlocked.insert(id.to_owned());
    }

    /// Returns true if the app was unlocked and is now locked again.
    pub fn app_closed(&mut self, id: &str) -> bool {
        self.unlocked.remove(id)
    }

    pub fn forget(&mut self, id: &str) {
        self.unlocked.remove(id);
        self.pin_required.remove(id);
    }

    /// Returns true if presence changed. When the last trusted device leaves,
    /// every open app locks, including those opened with the PIN.
    pub fn set_device_present(&mut self, present: bool) -> bool {
        let changed = self.device_present != present;
        if changed && !present {
            self.unlocked.clear();
        }
        self.device_present = present;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_until_pin_and_relocks_on_close() {
        let mut p = Policy::default();
        assert_eq!(p.access("a"), Access::Locked);
        p.unlock_with_pin("a");
        assert_eq!(p.access("a"), Access::Unlocked);
        assert_eq!(p.access("b"), Access::Locked);
        assert!(p.app_closed("a"));
        assert_eq!(p.access("a"), Access::Locked);
        assert!(!p.app_closed("a"));
    }

    #[test]
    fn trusted_device_opens_apps_across_restarts_of_the_app() {
        let mut p = Policy::default();
        assert!(p.set_device_present(true));
        assert!(!p.set_device_present(true));
        assert!(p.access("a").is_open());
        p.app_closed("a");
        assert!(p.access("a").is_open());
    }

    #[test]
    fn lock_all_beats_a_present_device_until_the_pin_per_app() {
        let mut p = Policy::default();
        p.set_device_present(true);
        p.lock("a");
        p.lock("b");
        assert_eq!(p.access("a"), Access::PinRequired);
        // Neither closing the app nor the device leaving and returning clears it.
        p.app_closed("a");
        p.set_device_present(false);
        p.set_device_present(true);
        assert_eq!(p.access("a"), Access::PinRequired);
        p.unlock_with_pin("a");
        assert!(p.access("a").is_open());
        assert_eq!(p.access("b"), Access::PinRequired);
        // After that PIN, trust applies again to the app's next launch.
        p.app_closed("a");
        assert_eq!(p.access("a"), Access::Trusted);
    }

    #[test]
    fn device_leaving_locks_everything_and_returning_reopens() {
        let mut p = Policy::default();
        p.set_device_present(true);
        p.unlock_with_pin("a");
        p.set_device_present(false);
        assert_eq!(p.access("a"), Access::Locked);
        assert_eq!(p.access("b"), Access::Locked);
        p.set_device_present(true);
        assert!(p.access("a").is_open() && p.access("b").is_open());
    }

    #[test]
    fn pin_unlock_survives_when_no_device_was_ever_present() {
        let mut p = Policy::default();
        p.unlock_with_pin("a");
        assert!(!p.set_device_present(false));
        assert_eq!(p.access("a"), Access::Unlocked);
    }

    #[test]
    fn manual_locks_are_restored_after_a_restart() {
        let mut p = Policy::new(["a".to_owned()]);
        p.set_device_present(true);
        assert_eq!(p.access("a"), Access::PinRequired);
        assert_eq!(p.access("b"), Access::Trusted);
    }
}
