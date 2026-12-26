"""End-to-end check of a debug build against real windows.

    cargo build --bin LockIT && cargo build --examples && python tests/e2e.py <target dir> [section ...]

Sections run at the same time, each with its own copy of Lock.IT, configuration
folder and simulated Bluetooth devices, and apart from a copy that is in use.
Small test windows and PIN prompts appear while it runs (under a minute).
"""
import base64, ctypes, hashlib, json, os, shutil, subprocess, sys, tempfile, time, winreg
from ctypes import wintypes as wt
from pathlib import Path

SECTIONS = ["pin", "keyboard", "devices", "idle", "short", "apppin", "recovery", "windows", "notify"]
if len(sys.argv) != 3:
    names = sys.argv[2:] or SECTIONS
    runs = [subprocess.Popen([sys.executable, __file__, sys.argv[1] if len(sys.argv) > 1 else "target", n], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) for n in names]
    for r in runs: print(r.communicate()[0], flush=True)
    failed = [n for n, r in zip(names, runs) if r.returncode]
    sys.exit(f"FAILED: {', '.join(failed)}" if failed else print("All sections passed."))
section = sys.argv[2]
if section not in SECTIONS: sys.exit(f"Unknown section {section}")

target = Path(sys.argv[1]) / "debug"
u = ctypes.WinDLL("user32", use_last_error=True)
u.SendMessageW.argtypes = [wt.HWND, wt.UINT, ctypes.c_size_t, ctypes.c_void_p]
u.PostMessageW.argtypes = [wt.HWND, wt.UINT, ctypes.c_size_t, ctypes.c_ssize_t]
u.FindWindowW.restype = u.GetDlgItem.restype = wt.HWND
u.GetDlgItem.argtypes = [wt.HWND, ctypes.c_int]
u.FindWindowExW.restype = wt.HWND
u.FindWindowExW.argtypes = [wt.HWND, wt.HWND, wt.LPCWSTR, wt.LPCWSTR]
u.IsWindowVisible.argtypes = u.IsWindowEnabled.argtypes = [wt.HWND]

INSTANCE = f"-e2e-{section}"
work = Path(tempfile.mkdtemp(prefix="wg-e2e-"))
conf, fake = work / "cfg", work / "devices.txt"
conf.mkdir()
PHONE, WATCH = "aa:bb:cc:dd:ee:01", "aa:bb:cc:dd:ee:02"
PHONE_LE = "11:22:33:44:55:66"  # the phone's other half, which never answers
A, B = APPS = [f"wg{section}_a", f"wg{section}_b"]
for a in APPS:
    shutil.copy(target / "examples/dummy_app.exe", work / f"{a}.exe")

def devices(phone, watch):
    tmp = fake.with_suffix(".new")
    # True: connected. "idle": not connected, but answers when asked.
    tmp.write_text(f"{PHONE}+{PHONE_LE} Phone {str(phone).lower()}\n{WATCH} Watch {str(watch).lower()}\n")
    tmp.replace(fake)

def pin_hash(pin):
    salt = os.urandom(16)
    return {"algorithm": "pbkdf2_hmac_sha256", "iterations": 310000, "salt": base64.b64encode(salt).decode(),
            "hash": base64.b64encode(hashlib.pbkdf2_hmac("sha256", pin.encode(), salt, 310000)).decode()}

def config(trusted, app_pin=None, away=3):
    # PIN 4821, in the format the original Python version writes.
    (conf / "config.json").write_text(json.dumps({
        "config_version": 5,
        "pin": {"algorithm": "pbkdf2_hmac_sha256", "iterations": 310000, "salt": "AAECAwQFBgcICQoLDA0ODw==", "hash": "tcGJWSbmlzI2X58BbZmcDsxiKNmEVEuKIKIOSzrs11w="},
        "protected_apps": [{"id": a, "name": f"{a}.exe", "path": str(work / f"{a}.exe"), "relock_on_close": True} for a in APPS],
        "settings": {"enable_global_hotkey": section == "devices", "monitor_ms": 250, "away_seconds": away},
        "trusted_devices": [{"address": a, "name": n} for a, n in trusted],
        "app_pin": app_pin and pin_hash(app_pin),
    }))

env = dict(os.environ, LOCKIT_CONFIG_DIR=str(conf), LOCKIT_FAKE_DEVICES=str(fake), LOCKIT_INSTANCE=INSTANCE)
procs, passed = [], 0

def run(*cmd):
    p = subprocess.Popen([str(c) for c in cmd], env=env)
    procs.append(p)
    return p

def app(name): return run(work / f"{name}.exe", name)
def guard(): return run(target / "LockIT.exe", "--startup")
def win(name): return u.FindWindowW("WGDummy", name)
def shown(name): return bool(win(name)) and bool(u.IsWindowVisible(win(name)))
def prompt():
    h = u.FindWindowW("LockITPrompt" + INSTANCE, None)
    return h if h and u.IsWindowVisible(h) else None  # shown only once complete

def prompt_for():
    b = ctypes.create_unicode_buffer(200)
    if not prompt(): return None
    u.GetWindowTextW(wt.HWND(prompt()), b, 200)
    return b.value.rsplit(" ", 1)[-1]

def pid_of(h):
    pid = wt.DWORD()
    u.GetWindowThreadProcessId(wt.HWND(h), ctypes.byref(pid))
    return pid.value

def engine_pid():
    h = u.FindWindowW("LockITEngine" + INSTANCE, None)
    return pid_of(h) if h else None

def main_window():
    h = None
    while h := u.FindWindowExW(None, h, None, "Lock.IT"):
        c = ctypes.create_unicode_buffer(64)
        u.GetClassNameW(wt.HWND(h), c, 64)
        if not c.value.startswith("LockIT") and u.IsWindowVisible(h) and pid_of(h) == g.pid: return h

def engine(msg, lp=0, vk=0): u.PostMessageW(u.FindWindowW("LockITEngine" + INSTANCE, None), msg, vk, lp)

def enter(pin):
    h = prompt()
    u.SendMessageW(u.GetDlgItem(h, 100), 0x000C, 0, ctypes.cast(ctypes.c_wchar_p(pin), ctypes.c_void_p))
    u.SendMessageW(h, 0x0111, 1, None)

def check(what, cond, timeout=5.0):
    global passed
    t = time.time()
    while time.time() - t < timeout:
        if cond():
            passed += 1
            print(f"ok    {what} ({time.time() - t:.1f}s)", flush=True)
            return
        time.sleep(0.03)
    raise SystemExit(f"FAIL  {what}")

def stays(what, cond, seconds=1.5):
    global passed
    end = time.time() + seconds
    while time.time() < end:
        if not cond(): raise SystemExit(f"FAIL  {what}")
        time.sleep(0.03)
    passed += 1
    print(f"ok    {what}", flush=True)

def clean_registry():
    # What Lock.IT registers for this instance, and what Windows notes about the test apps' tray icons.
    try: winreg.DeleteKey(winreg.HKEY_CURRENT_USER, rf"Software\Classes\AppUserModelId\LockIT.Desktop.2{INSTANCE}")
    except OSError: pass
    try: icons = winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Control Panel\NotifyIconSettings", 0, winreg.KEY_ALL_ACCESS)
    except OSError: return
    for name in [winreg.EnumKey(icons, i) for i in range(winreg.QueryInfoKey(icons)[0])]:
        try:
            with winreg.OpenKey(icons, name) as k: path = winreg.QueryValueEx(k, "ExecutablePath")[0]
            if Path(path).name in [f"{a}.exe" for a in APPS]: winreg.DeleteKey(icons, name)
        except OSError: pass

def press_lock_all():
    # Only send the keys if Lock.IT holds the shortcut, so nothing else gets them.
    if hotkey_taken:  # by another program: send what Windows would send
        return engine(0x0312)
    if u.RegisterHotKey(None, 9, 0x4006, 0x4C):
        u.UnregisterHotKey(None, 9)
        raise SystemExit("FAIL  the shortcut is not registered")
    for vk, up in [(0x11, 0), (0x10, 0), (0x4C, 0), (0x4C, 2), (0x10, 2), (0x11, 2)]:
        u.keybd_event(vk, 0, up, 0)

if u.FindWindowW("LockITEngine" + INSTANCE, None):
    raise SystemExit("This section is already running.")
sections = [section]
hotkey_taken = not u.RegisterHotKey(None, 9, 0x4006, 0x4C)
if not hotkey_taken: u.UnregisterHotKey(None, 9)
try:
    if "pin" in sections:
        print("-- PIN only")
        devices(False, False); config([])
        a = app(A); check("test app opens", lambda: shown(A))
        g = guard()
        check("locked app is hidden and the prompt appears", lambda: not shown(A) and prompt_for() == A)
        u.PostMessageW(prompt(), 0x0010, 0, 0)
        stays("the prompt can't be closed", lambda: prompt() and not shown(A), 0.7)
        enter("0000"); stays("a wrong PIN keeps it locked", lambda: not shown(A) and prompt(), 0.7)
        enter("4821"); check("the PIN opens it", lambda: shown(A) and not prompt())
        stays("it stays open", lambda: shown(A))
        b = app(B); check("a second app is still locked", lambda: win(B) and not shown(B) and prompt_for() == B)
        b.kill(); check("the prompt goes away when that app closes", lambda: not prompt())
        a.kill(); a.wait(); time.sleep(0.8); a = app(A)
        check("after closing, the app needs the PIN again", lambda: win(A) and not shown(A) and prompt())
        g.kill(); g.wait()
        stays("Lock.IT is killed while the app is hidden", lambda: not shown(A), 0.3)
        g = guard(); check("the next start finds the hidden window", lambda: prompt_for() == A)
        enter("4821"); check("and the PIN restores it", lambda: shown(A))
        a.kill(); a.wait(); time.sleep(0.6); a = app(A); check("locked again", lambda: prompt() and not shown(A))
        for _ in range(3): enter("1111")
        check("three wrong PINs disable the prompt", lambda: not u.IsWindowEnabled(u.GetDlgItem(prompt(), 100)))
        enter("4821"); stays("the right PIN is refused during the wait", lambda: not shown(A), 0.7)
        g.kill(); g.wait(); a.kill()
    if "devices" in sections:
        print("-- Trusted devices")
        (conf / "hidden.json").unlink(missing_ok=True)
        devices(True, True); config([(PHONE, "Phone"), (WATCH, "Watch")])
        g = guard(); time.sleep(1.5)
        a = app(A); b = app(B)
        check("apps open while devices are connected", lambda: shown(A) and shown(B))
        stays("with no flash or prompt", lambda: shown(A) and shown(B) and not prompt())
        devices(False, True); stays("one of two devices is enough", lambda: shown(A) and shown(B), 2)
        devices(False, False); stays("a short dropout changes nothing", lambda: shown(A) and shown(B) and not prompt(), 2)
        check("the last device leaving locks both", lambda: not shown(A) and not shown(B) and prompt(), 8)
        devices(True, False); check("a device returning reopens both", lambda: shown(A) and shown(B) and not prompt())
        press_lock_all(); check("Ctrl+Shift+L locks all with a device connected", lambda: not shown(A) and not shown(B) and prompt())
        devices(False, False); time.sleep(5); devices(True, True)
        stays("the device returning doesn't undo Lock All", lambda: not shown(A) and not shown(B), 2.5)
        first = prompt_for(); other = next(x for x in APPS if x != first)
        enter("4821"); check("the PIN opens only the first app", lambda: shown(first) and not shown(other) and prompt_for() == other)
        g.kill(); g.wait(); g = guard()
        check("Lock All survives a restart of Lock.IT", lambda: prompt_for() == other and not shown(other) and shown(first))
        enter("4821"); check("its own PIN entry opens the second app", lambda: shown(other) and not prompt())
        fake.unlink(); check("losing Bluetooth altogether locks the apps", lambda: not shown(A) and not shown(B), 8)
        g.kill(); g.wait(); a.kill(); b.kill(); a.wait(); b.wait()
    if "idle" in sections:
        print("-- Idle phone")
        (conf / "hidden.json").unlink(missing_ok=True)
        devices("idle", False); config([(PHONE_LE, "Phone")], away=8)  # trusted by its silent half
        a = app(A); check("test app opens", lambda: shown(A))
        g = guard()
        check("at sign-in the app is hidden before the phone has answered", lambda: not shown(A), 2)
        check("the phone's answer opens it", lambda: shown(A) and not prompt())
        stays("an idle phone keeps it open", lambda: shown(A) and not prompt(), 12)
        devices(False, False); check("a phone that stops answering locks it", lambda: not shown(A) and prompt(), 16)
        g.kill(); g.wait(); a.kill(); a.wait()
    if "apppin" in sections:
        print("-- Lock.IT PIN")
        (conf / "hidden.json").unlink(missing_ok=True)
        config([], app_pin="7777")
        a = app(A); check("test app opens", lambda: shown(A))
        g = guard(); check("the app is locked", lambda: not shown(A) and prompt_for() == A)
        engine(0x8001); check("opening from the tray asks for a PIN", lambda: prompt_for() == "Lock.IT" and not main_window())
        enter("4821"); stays("the app lock PIN doesn't open Lock.IT", lambda: prompt_for() == "Lock.IT" and not main_window(), 0.7)
        u.PostMessageW(prompt(), 0x0010, 0, 0); check("closing it brings the app's prompt back", lambda: prompt_for() == A)
        enter("7777"); stays("the Lock.IT PIN doesn't open the app", lambda: not shown(A), 0.7)
        enter("4821"); check("the app lock PIN does", lambda: shown(A) and not prompt())
        engine(0x8001); check("asked again", lambda: prompt_for() == "Lock.IT")
        enter("7777"); check("the Lock.IT PIN opens the window", main_window, 10)
        u.PostMessageW(main_window(), 0x0010, 0, 0); check("closing hides it in the tray", lambda: not main_window())
        engine(0x8001); check("and opening it needs the PIN again", lambda: prompt_for() == "Lock.IT" and not main_window())
        enter("7777"); check("the PIN shows it again", main_window)
        u.PostMessageW(main_window(), 0x0010, 0, 0); check("hidden", lambda: not main_window())
        for _ in range(4):  # another section's prompt may take the focus, which closes the menu
            engine(0x8004, 0x0205); time.sleep(0.5)  # tray menu, then its last item
            for vk in (0x26, 0x0D): engine(0x0100, vk=vk); time.sleep(0.2)
            if prompt(): break
        check("Exit asks for the PIN", lambda: prompt_for() == "Lock.IT" and g.poll() is None)
        enter("7777"); check("and then exits", lambda: g.poll() is not None)
    if "short" in sections:
        print("-- 15 seconds")
        devices("idle", False); config([(PHONE, "Phone")], away=15)
        g = guard(); time.sleep(2.5); a = app(A)  # after the phone's first answer
        check("an idle phone opens the app", lambda: shown(A) and not prompt(), 8)
        stays("and keeps it open", lambda: shown(A), 8)
        devices(False, False); gone = time.time()
        stays("still open 10 s after it left", lambda: shown(A), 10)
        check("locked in time", lambda: not shown(A) and prompt(), 10)
        took = time.time() - gone
        check(f"after {took:.0f} s, no more than 15 plus the check itself", lambda: took <= 18)
    if "keyboard" in sections:
        print("-- A keyboard that is switched off, at the 15 second setting")
        devices(False, True); config([(WATCH, "Keyboard")], away=15)
        g = guard(); time.sleep(2.5); a = app(A)
        check("test app opens", lambda: shown(A))
        stays("a connected keyboard keeps the app open", lambda: shown(A) and not prompt(), 2)
        devices(False, False); gone = time.time()
        stays("still open 12 s after it was switched off", lambda: shown(A), 12)
        check("then it locks", lambda: not shown(A) and prompt(), 6)
        took = time.time() - gone
        check(f"after {took:.1f} s", lambda: 13.5 <= took <= 17)
        devices(False, True); check("switching it on opens the app", lambda: shown(A) and not prompt())
    if "windows" in sections:
        print("-- An app with two windows")
        devices(False, False); config([])
        second = f"{A}-second"
        a = run(work / f"{A}.exe", A, second); check("both windows open", lambda: shown(A) and shown(second))
        g = guard(); check("both are hidden", lambda: not shown(A) and not shown(second) and prompt())
        enter("4821"); check("the PIN brings both back", lambda: shown(A) and shown(second))
    if "notify" in sections:
        print("-- Notifications")
        def found(text): return int(subprocess.run([target / "examples/notify_probe.exe", text], capture_output=True, text=True).stdout or -1)
        def notify(): u.PostMessageW(win(A), 0x8000, 0, 0)
        secret, hidden = f"secret-{A}", "Unlock the app to read it"
        devices(True, False); config([(PHONE, "Phone")], away=1)
        a = app(A); check("test app opens", lambda: shown(A))
        g = guard(); time.sleep(1.5)
        notify(); check("an open app's notification is left alone", lambda: found(secret) == 1)
        stays("and stays", lambda: found(secret) == 1 and found(hidden) == 0, 1)
        devices(False, False); check("the app locks", lambda: not shown(A) and prompt(), 8)
        check("what it had shown is hidden", lambda: found(secret) == 0 and found(hidden) == 1)
        notify(); check("a new one is counted without its text", lambda: found("You got 2 notifications from") == 1 and found(secret) == 0)
        stays("its text doesn't come back", lambda: found(secret) == 0, 1)
        enter("4821"); check("unlocking removes the placeholder", lambda: shown(A) and found(hidden) == 0)
        notify(); check("and notifications are normal again", lambda: found(secret) == 1)
    if "recovery" in sections:
        print("-- Recovery")
        devices(False, False); config([])
        a = app(A); check("test app opens", lambda: shown(A))
        g = guard(); check("locked", lambda: not shown(A) and prompt())
        engine(0x8009)  # makes a debug build crash
        check("a crash ends Lock.IT", lambda: g.poll() is not None)
        check("a fresh copy takes over", lambda: engine_pid() not in (None, g.pid) and prompt_for() == A, 10)
        stays("the app stayed hidden", lambda: not shown(A), 0.5)
        check("the crash was noted", lambda: "asked to crash" in (conf / "crash.log").read_text())
        again = engine_pid(); engine(0x8009)
        check("a second crash right away isn't repeated for ever", lambda: engine_pid() is None)
        stays("nothing restarts", lambda: engine_pid() is None, 2)
        check("the hidden window is still on record", lambda: (conf / "hidden.json").exists() and not shown(A))
        (conf / "config.json").unlink()  # what the guide says to do about a forgotten PIN
        g = guard(); check("without a configuration the window comes back", lambda: shown(A), 10)
    print(f"\n{section}: all {passed} checks passed.")
finally:
    if engine_pid(): subprocess.run(["taskkill", "/F", "/PID", str(engine_pid())], capture_output=True)
    for p in procs:
        if p.poll() is None: p.kill()
    for p in procs: p.wait()
    clean_registry()
    shutil.rmtree(work, ignore_errors=True)
