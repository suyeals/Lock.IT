# Lock.IT v2.2

Locks the windows of chosen Windows apps behind a PIN, and opens them while your phone or another trusted Bluetooth device is nearby.

Based on [Window Guard](https://github.com/gexos/window-guard) by Giorgos Xanthopoulos (gexos). On first run it imports `%APPDATA%\WindowGuard\config.json`; its own settings are in `%APPDATA%\Lock.IT`.

## How locking works

| Situation | Protected apps |
| --- | --- |
| No trusted device nearby | Need the app lock PIN. Each unlock lasts until that app closes. |
| Any trusted device nearby | Open without the PIN. |
| Last trusted device gone for 15 or 30 seconds, or 1, 2 or 5 minutes (default 30 seconds) | All lock, and reopen when one returns. |
| Lock, Lock all or Ctrl+Shift+L | Need the PIN per app, whatever is nearby. Survives restarts. |

"Nearby" means connected in Windows, or answering a direct check. Idle phones drop the connection but still answer. A phone that Windows pairs twice, as a classic and a Low Energy device, counts as one device.

A second, separate Lock.IT PIN opens the main window and is needed to exit from the tray.

This is a privacy tool, not a security boundary: anyone who can end the program or edit its configuration can get past it.

## Build

Needs Rust and the Visual Studio C++ build tools.

```powershell
cargo build --release
```

The result is a single file, `target\release\LockIT.exe`, distributed as `Lock.IT.exe`. If linking fails with `LNK1104`, the folder path is too long; set `CARGO_TARGET_DIR` to a short path.

## Test

```powershell
cargo test
cargo build --bin LockIT --example dummy_app
python tests/e2e.py target
```

The end-to-end test opens small windows for under a minute. It uses its own configuration and simulated Bluetooth devices, and can run beside an installed copy. `cargo run --example bt_probe` lists the real paired devices, and `cargo run --example bt_probe -- <name>` also shows whether one answers while idle.

## Code

- `policy.rs`: the rules for when an app may be open
- `engine.rs`: monitoring, tray, shortcut, commands
- `prompt.rs`: the PIN window
- `bluetooth.rs`: paired devices, and which trusted ones are nearby
- `win.rs`: processes, windows, startup entry
- `ui.rs`: the main window
- `config.rs`: settings file and PIN hash

Problems and suggestions: [Issues](https://github.com/suyeals/Lock.IT/issues). Downloads: [Releases](https://github.com/suyeals/Lock.IT/releases).

MIT License. See [LICENSE](LICENSE).
