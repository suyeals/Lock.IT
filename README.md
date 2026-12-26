<p align="center"><img src="assets/lockit_icon.png" alt="Lock.IT icon" width="128"></p>

# Lock.IT

[![Rust 2024](https://img.shields.io/badge/Rust-2024-B7410E?logo=rust&logoColor=white)](https://www.rust-lang.org/)
![Platform](https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011-0078D6)
[![License: MIT](https://img.shields.io/badge/License-MIT-green)](LICENSE)
[![Latest release](https://img.shields.io/github/v/release/suyeals/Lock.IT?color=E0703A)](https://github.com/suyeals/Lock.IT/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/suyeals/Lock.IT/total?color=brightgreen)](https://github.com/suyeals/Lock.IT/releases)

Lock.IT is a small Windows tool for locking the apps you choose with a PIN. It hides an app's windows while it is locked and shows them again when you enter the PIN, or when your phone is nearby. Walk away with the phone and the apps lock by themselves.

**[Download Lock.IT.exe](https://github.com/suyeals/Lock.IT/releases/latest/download/Lock.IT.exe)** · [All releases](https://github.com/suyeals/Lock.IT/releases) · [Changelog](CHANGELOG.md) · [Report a problem](https://github.com/suyeals/Lock.IT/issues)

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/apps-light.png">
    <img src="assets/screenshots/apps.png" alt="The Protected apps page, with three apps open because a trusted phone is nearby" width="820">
  </picture>
</p>

## What it does

- **Locks any desktop or Store app** behind a PIN. Each app unlocks separately and locks again when it closes.
- **Opens apps while your phone is nearby.** Any paired Bluetooth device can be trusted, even a phone that Windows shows as not connected.
- **Locks when you leave**, after 15 or 30 seconds, or 1, 2 or 5 minutes, with a live countdown.
- **Hides notification content** of locked apps: "You got a notification from WhatsApp".
- **Locks everything at once** with one button or **Ctrl+Shift+L**.
- **Protects itself** with a second PIN, and restarts after an unexpected error without opening your apps.
- **One small file.** No installer, account or network access.

> [!IMPORTANT]
> Lock.IT is a privacy tool, not a replacement for your Windows login. Someone who can end the program or edit its files can get past it. To secure the whole PC, press **Windows+L**.

## Getting started

1. Download `Lock.IT.exe` from [Releases](https://github.com/suyeals/Lock.IT/releases/latest) and run it. It isn't code-signed, so SmartScreen may ask you to confirm the first time.
2. Set two different PINs: one opens your apps, the other opens Lock.IT itself.
3. Open the app you want to protect, choose **Add running app**, and pick it from the list.
4. To use your phone, pair it in Windows, open **Trusted devices** and choose **Trust**.

For portable apps, add the program that owns the window, such as `firefox.exe`, not its launcher.

## Screenshots

| Trusted devices | Settings |
| --- | --- |
| ![Trusted devices page, showing a phone nearby and a watch that is not](assets/screenshots/devices.png) | ![Settings page](assets/screenshots/settings.png) |

<p align="center"><img src="assets/screenshots/prompt.png" alt="PIN window for a locked app" width="380"></p>

## When apps lock

| Situation | Protected apps |
| --- | --- |
| No trusted device nearby | Need the app lock PIN. Each unlock lasts until that app closes. |
| Any trusted device nearby | Open without the PIN. |
| Last trusted device gone for the chosen time | All lock, and reopen when a device returns. |
| **Lock**, **Lock all** or **Ctrl+Shift+L** | Need the PIN, whatever is nearby, even after a restart. |

A device is nearby when Windows is connected to it or when it answers a direct check. Phones drop idle connections to save power but still answer. Any one trusted device keeps apps open, so don't trust a keyboard or mouse that stays at the desk.

## Where settings are stored

```text
%APPDATA%\Lock.IT\config.json
```

The file holds your app list, trusted devices and salted PIN hashes, never the PINs. Keep it and any diagnostics report private: they can contain names, window titles and file paths.

## Build from source

Install [Rust](https://rustup.rs) and the Visual Studio C++ build tools, then run:

```powershell
cargo build --release
```

The program is `target\release\LockIT.exe`. If linking fails with `LNK1104`, the folder path is too long; set `CARGO_TARGET_DIR` to a short one.

## Tests

```powershell
cargo test
cargo build --bin LockIT --examples
python tests/e2e.py target
```

The end-to-end tests drive real windows for about half a minute, with their own settings and simulated Bluetooth devices. They can run beside an installed copy.

To see how Windows reports your real paired devices, run `cargo run --example bt_probe`. Add `-- <name>` to check whether one answers while idle.

## Source layout

| File | Purpose |
| --- | --- |
| `src/policy.rs` | Rules for when an app may be open |
| `src/engine.rs` | Monitoring, tray icon, shortcut and commands |
| `src/notify.rs` | Hides notification content of locked apps |
| `src/bluetooth.rs` | Paired devices, and which trusted ones are nearby |
| `src/prompt.rs` | PIN window |
| `src/ui.rs` | Main window |
| `src/win.rs` | Processes, windows, Start menu and startup entry |
| `src/config.rs` | Settings file and PIN hashes |

## Contributing

Bugs and ideas are welcome in [Issues](https://github.com/suyeals/Lock.IT/issues). See the [contributing notes](CONTRIBUTING.md) and [security notes](SECURITY.md).

## Support this project

Lock.IT is free and open source. If you find it useful, you can help by [giving it a star](https://github.com/suyeals/Lock.IT/stargazers), sharing it, or [reporting a bug](https://github.com/suyeals/Lock.IT/issues).

## Credits and license

Lock.IT is based on [Window Guard](https://github.com/gexos/window-guard) by **Giorgos Xanthopoulos (gexos)**, and imports its settings on first run.

Released under the [MIT License](LICENSE).
