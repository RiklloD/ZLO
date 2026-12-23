"""For `dev/engine-check` and `dev/first-day`, on macOS: the bundle's app and its engine, off-screen, with a data folder
made for them.

HOME and ZLO_HOME are both replaced: with the person's HOME an engine would read their Keychain, and with their
ZLO_HOME it would be theirs. It serves on a port of its own (ZLO_CHECK_PORT, default 3331). Only processes started here
are signalled. The app runs under `dev/apart`, and stand-ins that write down what they were asked take the place of what
would come up on the screen.
"""
import json, os, re, shutil, signal, socket, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
APP = Path(sys.argv[1] if len(sys.argv) > 1 else HERE / "build/ZLO Blood.app").resolve()
EXE, ENGINE = APP / "Contents/MacOS/zlo-blood", APP / "Contents/MacOS/zlo-backend"
PORT = int(os.environ.get("ZLO_CHECK_PORT", "3331"))
if sys.platform != "darwin": sys.exit("this check is for macOS")
for f in (EXE, ENGINE):
    if not f.is_file(): sys.exit(f"no {f}: ./bundle-macos.sh first")

ROOT = Path(tempfile.mkdtemp(prefix="zlo-check-")).resolve()
PERSON, DATA, GIVEN = ROOT / "person", ROOT / "data", ROOT / "given"
SETTINGS = PERSON / "Library/Application Support/ZLO"
for d in (SETTINGS, DATA, GIVEN, ROOT / "tmp", ROOT / "bin"): d.mkdir(parents=True)
for name in ("open", "osascript", "security"):
    (ROOT / "bin" / name).write_text(f'#!/bin/sh\necho "{name} $*" >> "{ROOT}/asked"\nexit 1\n')
    (ROOT / "bin" / name).chmod(0o755)
(DATA / "config.toml").write_text(f'api_version = "ironclaw.runtime/v1"\n\n[boot]\nprofile = "local-dev"\n\n[webui]\nlisten_host = "127.0.0.1"\nlisten_port = {PORT}\n')
ENV = {"HOME": str(PERSON), "ZLO_HOME": str(DATA), "USER": f"zlo-check-{os.getpid()}", "PATH": f"{ROOT}/bin:/usr/bin:/bin:/usr/sbin:/sbin",
       "SHELL": "/bin/zsh", "TMPDIR": f"{ROOT}/tmp/", "LANG": "en_US.UTF-8", "ZLO_NO_NOTIFICATIONS": "1", "IRONCLAW_REBORN_LOG": "info,ironclaw::folder_grants=debug,zlo::folder_grants=debug"}
RUNTIME = Path("/tmp") / f"zlo-{ENV['USER']}"
started, bad = [], 0


def say(ok, what):
    global bad
    bad += not ok
    print(("ok     " if ok else "FAILED ") + what, flush=True)
    return ok


def out(*args):
    return subprocess.run(args, capture_output=True, text=True, env=ENV).stdout


def proc(pid):
    """(parent, command line) of a process, none once it is gone."""
    line = out("/bin/ps", "-ww", "-o", "ppid=,stat=,command=", "-p", str(pid)).split(None, 2)
    return (int(line[0]), line[2].strip()) if len(line) == 3 and "Z" not in line[1] else None


def free():
    with socket.socket() as s:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try: s.bind(("127.0.0.1", PORT)); return True
        except OSError: return False


def until(what, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if (got := what()): return got
        time.sleep(0.05)
    return None


def written():
    """The engine of the pid file, when it is ours and lives."""
    try: pid = int((DATA / "zlo-backend.pid").read_text().split()[0])
    except (OSError, ValueError, IndexError): return None
    p = proc(pid)
    if not p or not p[1].startswith(str(ENGINE)): return None
    if pid not in started: started.append(pid)
    return pid


def serving():
    pid = written()
    return pid if pid and f":{PORT}" in out("/usr/sbin/lsof", "-nP", "-a", "-p", str(pid), "-iTCP", "-sTCP:LISTEN") else None


def launch(*steps, page=None, thread=None, apart=True):
    args = ([str(HERE / "dev/apart")] if apart else []) + [str(EXE), "--drive", str(ROOT / "end.png"), "--size", "1440x900"] + (["--page", page] if page else []) + (["--thread", thread] if thread else [])
    with open(ROOT / "app.log", "a") as log: p = subprocess.Popen(args + ["--", *steps], env=ENV, stdout=log, stderr=log, stdin=subprocess.DEVNULL)
    started.append(p.pid)
    return p


def ends(p, seconds):
    t = time.monotonic()
    try: p.wait(seconds)
    except subprocess.TimeoutExpired: return None
    return time.monotonic() - t


def ready():
    if not free(): return say(False, f"port {PORT} is taken: set ZLO_CHECK_PORT")
    if "login.keychain" in out("/usr/bin/security", "default-keychain"): return say(False, "this HOME has a Keychain: nothing was started")
    return True


def asked():
    return (ROOT / "asked").read_text() if (ROOT / "asked").exists() else ""


def run(check):
    """Runs `check`, ends what it started and takes the folder away, unless something failed."""
    try:
        if ready(): check()
    finally:
        for pid in started:
            p = proc(pid)
            if p and str(APP) in p[1]: os.kill(pid, signal.SIGKILL)
        if bad:
            print(f"what is left of it: {ROOT}")
        else:
            shutil.rmtree(ROOT)
        if RUNTIME.is_dir(): shutil.rmtree(RUNTIME)
    print("all as it should be" if not bad else f"{bad} failed")
    sys.exit(bool(bad))
