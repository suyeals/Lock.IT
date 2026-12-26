# Contributing

Bug reports and improvements are welcome.

**Bugs:** use the **Bug report** form. Say which versions of Lock.IT and Windows you use, which program you were protecting, what you did and what happened. **Diagnostics** in Lock.IT helps, but remove private window titles, file paths and device names first.

**Ideas:** describe the problem you want to solve. A small example helps.

**Pull requests:** keep them focused and say what you tested. Before you send one, run:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --bin LockIT --examples
python tests/e2e.py target
```

Update the user guide and changelog if behaviour changes.

Please don't describe Lock.IT as tamper-proof or as a replacement for Windows account security. It isn't.
