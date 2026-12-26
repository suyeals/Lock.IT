<p align="center"><img src="assets/lockit_icon.png" width="128" alt="Lock.IT icon"></p>

# Lock.IT

[![CI](https://github.com/suyeals/Lock.IT/actions/workflows/ci.yml/badge.svg)](https://github.com/suyeals/Lock.IT/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Lock.IT puts a PIN on the Windows apps you choose. Keep your phone nearby and they open without it; walk away and they lock.

## Features

- Lock any desktop or Store app behind a PIN
- Unlock automatically while a trusted Bluetooth device is nearby
- Hide what notifications say while their app is locked: "You got a notification from WhatsApp"
- Lock everything at once with Ctrl+Shift+L
- Use a second PIN to protect Lock.IT itself
- One small program file, with no installer, account or network access

Lock.IT is a privacy tool, not a security boundary. Someone who can end the program or edit its files can get past it. To secure the whole PC, press Windows+L.

## Install

Download `Lock.IT.exe` from [Releases](https://github.com/suyeals/Lock.IT/releases) and run it. It needs 64-bit Windows 10 or 11. The file isn't code-signed, so SmartScreen may ask you to confirm the first time.

The [user guide](LockIT_Help.html) is also in the app, under **Help and about**.

## When apps lock

| Situation | Protected apps |
| --- | --- |
| No trusted device nearby | Need the app lock PIN. Each unlock lasts until that app closes. |
| Any trusted device nearby | Open without the PIN. |
| Last trusted device gone for the chosen time (15 seconds to 5 minutes, 30 seconds by default) | All lock, and reopen when a device returns. |
| Lock, Lock all or Ctrl+Shift+L | Need the PIN, whatever is nearby, even after a restart. |

A device is nearby when Windows is connected to it or when it answers a direct check. Phones drop idle connections to save power but still answer.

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

## Credits and license

Lock.IT is based on [Window Guard](https://github.com/gexos/window-guard) by Giorgos Xanthopoulos (gexos), and imports its settings on first run. Released under the [MIT License](LICENSE).
