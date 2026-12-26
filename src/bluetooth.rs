//! Lists paired Bluetooth devices, whether Windows has a live connection to
//! each, and works out from that which trusted devices are nearby.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};
use windows::Devices::Bluetooth::GenericAttributeProfile::GattCommunicationStatus;
use windows::Devices::Bluetooth::{
    BluetoothCacheMode, BluetoothDevice, BluetoothError, BluetoothLEDevice,
};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationKind};
use windows::Foundation::Collections::IIterable;
use windows::Foundation::IReference;
use windows::Win32::Foundation::ERROR_TIMEOUT;
use windows::core::{GUID, HSTRING, Interface, Result, RuntimeType};
use windows_future::{AsyncStatus, IAsyncOperation};

/// One physical device. Phones usually pair twice, as a classic and as a Low
/// Energy device with unrelated addresses; both are kept here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Lower-case `aa:bb:cc:dd:ee:ff`, the classic one first. Never empty.
    pub addresses: Vec<String>,
    pub name: String,
    pub connected: bool,
    /// Windows IDs used to ask the device whether it is there.
    pub classic_id: Option<String>,
    pub low_energy_id: Option<String>,
}

impl Device {
    pub fn address(&self) -> &str {
        &self.addresses[0]
    }

    pub fn has(&self, address: &str) -> bool {
        self.addresses.iter().any(|a| a == address)
    }
}

const IS_CONNECTED: &str = "System.Devices.Aep.IsConnected";
const CONTAINER_ID: &str = "System.Devices.Aep.ContainerId";
/// Listing takes milliseconds. A driver that hangs must not freeze detection,
/// or a phone that left would count as nearby for good.
const LIST_LIMIT: Duration = Duration::from_secs(5);
const ASK_LIMIT: Duration = Duration::from_secs(15);

/// Waits for a Windows operation, but gives up and cancels it after `limit`.
pub fn wait<T: RuntimeType + 'static>(operation: IAsyncOperation<T>, limit: Duration) -> Result<T> {
    let end = Instant::now() + limit;
    while operation.Status()? == AsyncStatus::Started {
        if Instant::now() >= end {
            let _ = operation.Cancel();
            return Err(ERROR_TIMEOUT.to_hresult().into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    operation.GetResults()
}

/// Reads paired devices without opening them: opening a Low Energy device can
/// make Windows start connecting to it, which would distort the result.
pub fn paired_devices() -> Result<Vec<Device>> {
    let mut found = Vec::new();
    let selectors = [
        (
            false,
            BluetoothDevice::GetDeviceSelectorFromPairingState(true)?,
        ),
        (
            true,
            BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)?,
        ),
    ];
    for (low_energy, selector) in selectors {
        let props: IIterable<HSTRING> =
            vec![HSTRING::from(IS_CONNECTED), HSTRING::from(CONTAINER_ID)].into();
        let list = wait(
            DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
                &selector,
                &props,
                DeviceInformationKind::AssociationEndpoint,
            )?,
            LIST_LIMIT,
        )?;
        for info in &list {
            let id = info.Id()?.to_string_lossy();
            let Some(address) = address_from_id(&id) else {
                continue;
            };
            let props = info.Properties()?;
            let connected = props
                .Lookup(&HSTRING::from(IS_CONNECTED))
                .and_then(|v| v.cast::<IReference<bool>>())
                .and_then(|v| v.Value())
                .unwrap_or(false);
            let container = props
                .Lookup(&HSTRING::from(CONTAINER_ID))
                .and_then(|v| v.cast::<IReference<GUID>>())
                .and_then(|v| v.Value())
                .map_or(0, |g| g.to_u128());
            found.push(Endpoint {
                low_energy,
                id,
                address,
                container,
                name: info.Name()?.to_string_lossy().trim().to_owned(),
                connected,
            });
        }
    }
    Ok(merge(found))
}

struct Endpoint {
    low_energy: bool,
    id: String,
    address: String,
    container: u128,
    name: String,
    connected: bool,
}

/// Joins the entries of one physical device: same address, or same container,
/// which is how Windows itself ties them together.
fn merge(found: Vec<Endpoint>) -> Vec<Device> {
    /// Stands for "part of this computer" rather than for a device.
    const THIS_PC: u128 = 0x00000000_0000_0000_ffff_ffffffffffff;
    let mut by_container: BTreeMap<u128, usize> = BTreeMap::new();
    let mut list: Vec<Device> = Vec::new();
    // Classic first, so that its address leads and its name wins.
    let (classic, low_energy): (Vec<_>, Vec<_>) = found.into_iter().partition(|e| !e.low_energy);
    for e in classic.into_iter().chain(low_energy) {
        let known = (e.container != 0 && e.container != THIS_PC).then_some(e.container);
        let at = known
            .and_then(|c| by_container.get(&c).copied())
            .or_else(|| list.iter().position(|d| d.has(&e.address)))
            .unwrap_or_else(|| {
                list.push(Device {
                    addresses: Vec::new(),
                    name: String::new(),
                    connected: false,
                    classic_id: None,
                    low_energy_id: None,
                });
                list.len() - 1
            });
        if let Some(c) = known {
            by_container.insert(c, at);
        }
        let d = &mut list[at];
        d.connected |= e.connected;
        if d.name.is_empty() {
            d.name = e.name;
        }
        if !d.has(&e.address) {
            d.addresses.push(e.address);
        }
        (if e.low_energy {
            &mut d.low_energy_id
        } else {
            &mut d.classic_id
        })
        .get_or_insert(e.id);
    }
    for d in &mut list {
        if d.name.is_empty() {
            d.name = format!("Bluetooth device {}", d.address());
        }
    }
    // Not by connection: idle phones connect and drop all the time, and rows
    // must not move under the pointer.
    list.sort_by_key(|d| (d.name.to_lowercase(), d.addresses.clone()));
    list
}

/// Asks a paired device directly whether it is in range. Phones drop the link
/// to Windows whenever nothing uses it, but still answer this while idle.
/// Blocks for several seconds when nobody answers.
pub fn answers(device: &Device) -> bool {
    // A phone's Low Energy half stays silent while idle, so only devices
    // without a classic half are asked that way.
    let ask = || -> Result<bool> {
        if let Some(id) = &device.classic_id {
            let d = wait(BluetoothDevice::FromIdAsync(&HSTRING::from(id))?, ASK_LIMIT)?;
            let found = wait(
                d.GetRfcommServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)?,
                ASK_LIMIT,
            )?;
            // Out of range can be reported as success with an empty list.
            Ok(found.Error()? == BluetoothError::Success && found.Services()?.Size()? > 0)
        } else if let Some(id) = &device.low_energy_id {
            let d = wait(
                BluetoothLEDevice::FromIdAsync(&HSTRING::from(id))?,
                ASK_LIMIT,
            )?;
            let found = wait(
                d.GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)?,
                ASK_LIMIT,
            )?;
            Ok(found.Status()? == GattCommunicationStatus::Success)
        } else {
            Ok(false)
        }
    };
    ask().unwrap_or(false)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Presence {
    /// Not seen yet, and not yet known to be away either.
    #[default]
    Checking,
    Nearby,
    /// Silent, but still counted as nearby for this many seconds.
    Leaving(u32),
    Away,
}

impl Presence {
    pub fn here(self) -> bool {
        matches!(self, Presence::Nearby | Presence::Leaving(_))
    }
}

/// Unanswered questions needed before a silent device counts as gone, so that a
/// single lost one can't lock the apps when the chosen time is short.
const MISSES: u32 = 2;
/// Past the chosen time plus this, silence alone is enough. Leaves room for one
/// question that runs into its limit and a slow answer to the next.
const EXTRA: Duration = Duration::from_secs(20);

/// What is known about one trusted device.
#[derive(Default)]
struct Track {
    seen: Option<Instant>,
    /// Keyboards and the like hold their link as long as they are on, so losing
    /// it needs no second opinion. Idle phones drop theirs all the time.
    steady: bool,
    /// Unanswered questions since it was last seen.
    misses: u32,
    /// When the question still under way was asked.
    asked: Option<Instant>,
    ask_at: Option<Instant>,
}

/// Decides when to ask each trusted device and when it counts as gone.
#[derive(Default)]
pub struct Tracker {
    tracks: HashMap<String, Track>,
}

impl Tracker {
    /// Forgets devices that are no longer trusted.
    pub fn keep(&mut self, trusted: &[&str]) {
        self.tracks.retain(|a, _| trusted.contains(&a.as_str()));
        for a in trusted {
            self.tracks.entry((*a).to_owned()).or_default();
        }
    }

    pub fn connected(&mut self, address: &str, now: Instant, steady: bool) {
        if let Some(t) = self.tracks.get_mut(address) {
            t.steady = steady;
            (t.seen, t.misses) = (Some(now), 0);
        }
    }

    pub fn answered(&mut self, address: &str, yes: bool, now: Instant, grace: Duration) {
        let company = self
            .tracks
            .iter()
            .any(|(a, t)| a != address && state(t, now, grace).here());
        let Some(t) = self.tracks.get_mut(address) else {
            return;
        };
        t.asked = None;
        let pause = if yes {
            (t.seen, t.misses) = (Some(now), 0);
            (grace / 5).clamp(Duration::from_secs(3), Duration::from_secs(20))
        } else {
            t.misses += 1;
            // Looking for an absent device keeps the radio busy, which other
            // Bluetooth devices can feel. Look less often once it is clearly
            // away, and rarely if another trusted device is here anyway.
            Duration::from_secs(match t.misses {
                0..=3 => 1,
                _ if company => 15,
                _ => 3,
            })
        };
        t.ask_at = Some(now + pause);
    }

    /// True if the device should be asked now; notes that it was.
    pub fn ask(&mut self, address: &str, now: Instant) -> bool {
        // Longer than the two steps of a question can take together.
        const LOST: Duration = Duration::from_secs(40);
        let Some(t) = self.tracks.get_mut(address) else {
            return false;
        };
        let busy = t
            .asked
            .is_some_and(|at| now.saturating_duration_since(at) < LOST);
        if busy || t.ask_at.is_some_and(|at| at > now) {
            return false;
        }
        t.asked = Some(now);
        true
    }

    pub fn state(&self, address: &str, now: Instant, grace: Duration) -> Presence {
        self.tracks
            .get(address)
            .map_or(Presence::Checking, |t| state(t, now, grace))
    }
}

fn state(t: &Track, now: Instant, grace: Duration) -> Presence {
    match t.seen.map(|s| now.saturating_duration_since(s)) {
        Some(silent)
            if silent < grace || (!t.steady && t.misses < MISSES && silent < grace + EXTRA) =>
        {
            if t.misses > 0 || (t.steady && !silent.is_zero()) {
                Presence::Leaving(grace.saturating_sub(silent).as_secs_f32().ceil() as u32)
            } else {
                Presence::Nearby
            }
        }
        None if t.misses == 0 => Presence::Checking,
        _ => Presence::Away,
    }
}

/// IDs look like `Bluetooth#Bluetooth<adapter>-<device>`, both as MAC addresses.
fn address_from_id(id: &str) -> Option<String> {
    let tail = id.rsplit_once('-')?.1.to_ascii_lowercase();
    let valid = tail.len() == 17
        && tail.split(':').count() == 6
        && tail
            .split(':')
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()));
    valid.then_some(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_secs(15);

    fn at(start: Instant, s: u64) -> Instant {
        start + Duration::from_secs(s)
    }

    #[test]
    fn a_short_gap_is_not_leaving() {
        let (mut k, t) = (Tracker::default(), Instant::now());
        k.keep(&["a"]);
        assert_eq!(k.state("a", t, GRACE), Presence::Checking);
        k.connected("a", t, false);
        k.answered("a", false, at(t, 9), GRACE);
        assert_eq!(k.state("a", at(t, 14), GRACE), Presence::Leaving(1));
        // One lost question isn't enough, even past the time; two are.
        assert_eq!(k.state("a", at(t, 16), GRACE), Presence::Leaving(0));
        k.answered("a", false, at(t, 16), GRACE);
        assert_eq!(k.state("a", at(t, 16), GRACE), Presence::Away);
        k.answered("a", true, at(t, 20), GRACE);
        assert_eq!(k.state("a", at(t, 34), GRACE), Presence::Nearby);
        // After sleep, or if questions hang, silence alone is enough.
        assert_eq!(k.state("a", at(t, 55), GRACE), Presence::Away);
    }

    #[test]
    fn misses_do_not_shorten_the_chosen_time() {
        let (mut k, t) = (Tracker::default(), Instant::now());
        k.keep(&["a"]);
        k.connected("a", t, false);
        for s in 1..5 {
            k.answered("a", false, at(t, s), GRACE);
        }
        assert_eq!(k.state("a", at(t, 14), GRACE), Presence::Leaving(1));
        assert_eq!(k.state("a", at(t, 15), GRACE), Presence::Away);
    }

    #[test]
    fn a_keyboard_switched_off_counts_down_to_the_exact_time() {
        let (mut k, t) = (Tracker::default(), Instant::now());
        k.keep(&["a"]);
        k.connected("a", t, true);
        assert_eq!(k.state("a", t, GRACE), Presence::Nearby);
        assert_eq!(k.state("a", at(t, 5), GRACE), Presence::Leaving(10));
        assert_eq!(k.state("a", at(t, 15), GRACE), Presence::Away);
        k.connected("a", at(t, 16), true);
        assert_eq!(k.state("a", at(t, 16), GRACE), Presence::Nearby);
    }

    #[test]
    fn asks_one_question_at_a_time_and_backs_off() {
        let (mut k, t) = (Tracker::default(), Instant::now());
        k.keep(&["a", "b"]);
        assert!(k.ask("a", t) && !k.ask("a", at(t, 5)));
        k.answered("a", true, at(t, 5), GRACE);
        assert!(!k.ask("a", at(t, 7)) && k.ask("a", at(t, 8)));
        for _ in 0..4 {
            k.answered("b", false, at(t, 8), GRACE);
        }
        assert!(
            !k.ask("b", at(t, 20)) && k.ask("b", at(t, 23)),
            "a is here, so b is asked rarely"
        );
        k.keep(&["b"]);
        assert!(!k.ask("a", at(t, 99)), "no longer trusted");
        assert_eq!(k.state("a", at(t, 9), GRACE), Presence::Checking);
    }

    #[test]
    fn both_halves_of_a_phone_are_one_device() {
        let e = |low_energy, address: &str, container, name: &str, connected| Endpoint {
            low_energy,
            id: format!("id-{address}"),
            address: address.into(),
            container,
            name: name.into(),
            connected,
        };
        let list = merge(vec![
            e(true, "le", 7, "S2", true),
            e(false, "classic", 7, "S2", false),
            e(true, "mouse", 0, "Mouse", false),
            e(true, "keys", 0, "", false),
            e(false, "watch", 0, "Watch", false),
            e(true, "watch", 0, "Watch", false),
        ]);
        assert_eq!(list.len(), 4);
        let phone = list.iter().find(|d| d.has("le")).unwrap();
        assert_eq!(phone.addresses, ["classic", "le"]);
        assert!(phone.connected);
        assert_eq!(
            (phone.classic_id.as_deref(), phone.low_energy_id.as_deref()),
            (Some("id-classic"), Some("id-le"))
        );
        assert!(list.iter().any(|d| d.name == "Bluetooth device keys"));
        assert_eq!(
            list.iter().find(|d| d.has("watch")).unwrap().addresses,
            ["watch"]
        );
    }

    #[test]
    fn parses_device_addresses() {
        assert_eq!(
            address_from_id("BluetoothLE#BluetoothLE00:11:22:33:44:55-AA:bb:cc:dd:ee:0f")
                .as_deref(),
            Some("aa:bb:cc:dd:ee:0f")
        );
        assert_eq!(address_from_id("Bluetooth#nonsense"), None);
        assert_eq!(address_from_id("x-aa:bb:cc:dd:ee:zz"), None);
    }
}
