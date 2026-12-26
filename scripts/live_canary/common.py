from __future__ import annotations

import asyncio
import json
import os
import re
import select
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
E2E_DIR = ROOT / "tests" / "e2e"
DEFAULT_VENV = E2E_DIR / ".venv"

class CanaryError(RuntimeError):
    pass


@dataclass
class ProbeResult:
    provider: str
    mode: str
    success: bool
    latency_ms: int
    details: dict[str, Any] = field(default_factory=dict)


@dataclass
class GatewayStack:
    base_url: str
    gateway_token: str
    db_path: Path
    mock_llm_url: str
    gateway_proc: subprocess.Popen[str]
    mock_llm_proc: subprocess.Popen[str]
    tempdirs: list[tempfile.TemporaryDirectory[str]]


def run(cmd: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None) -> None:
    rendered = " ".join(shlex.quote(part) for part in cmd)
    print(f"+ {rendered}", flush=True)
    subprocess.run(cmd, cwd=cwd or ROOT, env=env, check=True)


def venv_python(venv_dir: Path) -> Path:
    if os.name == "nt":
        return venv_dir / "Scripts" / "python.exe"
    return venv_dir / "bin" / "python"


def bootstrap_python(venv_dir: Path) -> Path:
    if not venv_dir.exists():
        run([sys.executable, "-m", "venv", str(venv_dir)])
    python = venv_python(venv_dir)
    run([str(python), "-m", "pip", "install", "--upgrade", "pip"])
    run([str(python), "-m", "pip", "install", "-e", str(E2E_DIR)])
    return python


def install_playwright(python: Path, mode: str) -> None:
    resolved = mode
    if mode == "auto":
        resolved = "with-deps" if os.environ.get("CI") else "plain"
    if resolved == "skip":
        return
    cmd = [str(python), "-m", "playwright", "install"]
    if resolved == "with-deps":
        cmd.append("--with-deps")
    cmd.append("chromium")
    try:
        run(cmd, cwd=E2E_DIR)
    except subprocess.CalledProcessError:
        if resolved != "with-deps":
            raise
        print(
            "[live-canary] playwright install --with-deps failed; "
            "retrying browser-only install",
            flush=True,
        )
        run([str(python), "-m", "playwright", "install", "chromium"], cwd=E2E_DIR)


def cargo_build_reborn() -> None:
    run(
        [
            "cargo",
            "build",
            "-p",
            "ironclaw",
            "--bin", "zlo",
        ],
        cwd=ROOT,
    )


def env_str(name: str, default: str | None = None) -> str | None:
    value = os.environ.get(name, default)
    if value is None:
        return None
    value = value.strip()
    return value or None


def env_secret(name: str) -> str | None:
    """Read a canary secret, preferring the `<NAME>_PATH` file variant.

    The CI workflow materialises sensitive secrets (tokens, client
    secrets, passwords) into mode-0600 tempfiles rather than exposing
    them directly as job env vars, and then exports `<NAME>_PATH`
    pointing at the file. This helper reads from that file when the
    path is set; otherwise it falls back to the raw env var so local
    development via `config.env` (see
    `scripts/auth_live_canary/config.example.env`) keeps working
    unchanged.

    Trailing newlines are stripped so a file written with
    `printf '%s\\n' "$SECRET"` matches a raw env var carrying the
    same value. Empty files collapse to `None` (same shape as an
    unset var).
    """
    path = env_str(f"{name}_PATH")
    if path:
        try:
            value = Path(path).read_text(encoding="utf-8")
        except OSError:
            return None
        value = value.rstrip("\r\n")
        return value or None
    return env_str(name)


def required_env(name: str, *, message: str | None = None) -> str:
    value = env_str(name)
    if value:
        return value
    raise CanaryError(message or f"{name} is required")


def required_secret(name: str, *, message: str | None = None) -> str:
    """File-aware variant of `required_env` for sensitive secrets."""
    value = env_secret(name)
    if value:
        return value
    raise CanaryError(message or f"{name} is required")


def reserve_loopback_port() -> int:
    """Pick a free loopback port by binding and closing a throwaway socket.

    Known TOCTOU: the kernel releases the port the moment this
    function returns, so a concurrent process COULD claim it before
    the caller's subprocess re-binds. For subprocesses that accept
    `--port 0` and print the bound port on stdout (e.g. `mock_llm.py`),
    prefer the "bind-then-report" pattern via `wait_for_port_line`
    instead — that pattern is race-free because the child is the only
    party that ever binds.

    This helper remains for callers whose subprocess expects a
    pre-chosen port via env var (e.g. the ironclaw gateway, which
    reads `GATEWAY_PORT` as a fixed u16 and does not support
    port-0 discovery). The race window there is on the order of
    milliseconds on an otherwise idle canary runner; if you see
    `EADDRINUSE` failures in practice, wrap the subprocess start in
    a retry loop that re-reserves on bind failure.
    """
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_for_port_line(
    proc: subprocess.Popen[str],
    pattern: re.Pattern[str],
    timeout: float,
) -> re.Match[str]:
    # Use select() so the deadline is actually enforced; readline() alone can
    # block forever if the child never prints a newline.
    deadline = time.monotonic() + timeout
    stdout = proc.stdout
    if stdout is None:
        raise CanaryError("process has no stdout pipe")
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise CanaryError("Timed out waiting for service port announcement")
        ready, _, _ = select.select([stdout], [], [], min(remaining, 0.5))
        if not ready:
            if proc.poll() is not None:
                raise CanaryError("process exited before printing its port")
            continue
        line = stdout.readline()
        if not line:
            if proc.poll() is not None:
                raise CanaryError("process exited before printing its port")
            continue
        match = pattern.search(line)
        if match:
            return match


async def wait_for_ready(url: str, timeout: float = 60.0, interval: float = 0.5) -> None:
    import httpx

    deadline = time.monotonic() + timeout
    async with httpx.AsyncClient(timeout=10.0) as client:
        while time.monotonic() < deadline:
            try:
                response = await client.get(url)
                if response.status_code == 200:
                    return
            except httpx.HTTPError:
                pass
            await asyncio.sleep(interval)
    raise CanaryError(f"Timed out waiting for readiness: {url}")


def stop_process(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    proc.send_signal(signal.SIGINT)
    try:
        proc.wait(timeout=10)
        return
    except subprocess.TimeoutExpired:
        proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


async def api_request(
    method: str,
    base_url: str,
    path: str,
    *,
    token: str,
    json_body: Any | None = None,
    timeout: float = 30.0,
) -> Any:
    import httpx

    headers = {"Authorization": f"Bearer {token}"}
    async with httpx.AsyncClient(timeout=timeout) as client:
        response = await client.request(
            method,
            f"{base_url}{path}",
            headers=headers,
            json=json_body,
        )
    return response


def write_results(output_dir: Path, results: list[ProbeResult], base_url: str) -> Path:
    output_dir.mkdir(parents=True, exist_ok=True)
    path = output_dir / "results.json"
    payload = {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "base_url": base_url,
        "results": [asdict(result) for result in results],
    }
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return path


def load_e2e_helpers(*names: str) -> tuple[Any, ...]:
    sys.path.insert(0, str(E2E_DIR))
    helpers = __import__("helpers", fromlist=list(names))
    return tuple(getattr(helpers, name) for name in names)


def _drain_to_file(stream: Any, path: Path) -> threading.Thread:
    """Drain a subprocess stdout/stderr stream to a file in a daemon thread.

    Without this, ``subprocess.Popen(stdout=PIPE)`` deadlocks: the kernel
    pipe buffer (64 KiB on Linux, varies on macOS) fills under sustained
    log output and the child blocks on its next write. That manifests on
    CI as IronClaw freezing mid-request — locally the pipe fills more
    slowly so the symptom is masked. See PR #2978-ish (this fix).
    """

    def _drain() -> None:
        try:
            with path.open("a", encoding="utf-8", errors="replace") as fh:
                for line in stream:
                    fh.write(line)
                    fh.flush()
        except Exception:  # noqa: BLE001
            pass

    thread = threading.Thread(target=_drain, daemon=True)
    thread.start()
    return thread


async def start_reborn_gateway_stack(
    *,
    venv_dir: Path,
    owner_user_id: str,
    temp_prefix: str,
    gateway_token_prefix: str,
    extra_gateway_env: dict[str, str] | None = None,
    rewrite_google_oauth: bool = False,
    log_dir: Path | None = None,
) -> GatewayStack:
    """Start the shipping Reborn binary for v2 lifecycle live canaries."""
    python = venv_python(venv_dir)
    mock_llm_proc = subprocess.Popen(
        [str(python), str(E2E_DIR / "mock_llm.py"), "--port", "0"],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
    )
    tempdirs = [
        tempfile.TemporaryDirectory(prefix=f"{temp_prefix}-home-"),
        tempfile.TemporaryDirectory(prefix=f"{temp_prefix}-runtime-"),
    ]
    home_tmp, runtime_tmp = tempdirs
    gateway_proc: subprocess.Popen[str] | None = None

    try:
        match = wait_for_port_line(
            mock_llm_proc,
            re.compile(r"MOCK_LLM_PORT=(\d+)"),
            timeout=30.0,
        )
        mock_llm_url = f"http://127.0.0.1:{match.group(1)}"
        await wait_for_ready(f"{mock_llm_url}/v1/models", timeout=30.0)
        if log_dir is not None and mock_llm_proc.stdout is not None:
            log_dir.mkdir(parents=True, exist_ok=True)
            _drain_to_file(mock_llm_proc.stdout, log_dir / "mock_llm.log")

        gateway_port = reserve_loopback_port()
        gateway_token = f"{gateway_token_prefix}-{uuid.uuid4().hex}"
        home_dir = Path(home_tmp.name)
        reborn_home = Path(runtime_tmp.name) / "reborn-home"
        reborn_home.mkdir(parents=True, exist_ok=True)
        config_path = reborn_home / "config.toml"
        config_path.write_text(
            f"""api_version = "ironclaw.runtime/v1"

[boot]
profile = "local-dev"

[identity]
default_owner = "{owner_user_id}"
tenant = "auth-live-canary"
default_agent = "auth-live-canary-agent"

[webui]
env_token_var = "IRONCLAW_REBORN_WEBUI_TOKEN"
env_user_id_var = "IRONCLAW_REBORN_WEBUI_USER_ID"

[llm.default]
provider_id = "openai"
model = "mock-model"
api_key_env = "MOCK_LLM_API_KEY"
base_url = "{mock_llm_url}/v1"
""",
            encoding="utf-8",
        )
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(home_dir),
            "IRONCLAW_REBORN_HOME": str(reborn_home),
            "IRONCLAW_REBORN_PROFILE": "local-dev",
            "IRONCLAW_REBORN_WEBUI_TOKEN": gateway_token,
            "IRONCLAW_REBORN_WEBUI_USER_ID": owner_user_id,
            "MOCK_LLM_API_KEY": "mock-api-key",
            "NO_PROXY": "127.0.0.1,localhost,::1",
            "no_proxy": "127.0.0.1,localhost,::1",
            "RUST_LOG": "ironclaw=warn,ironclaw_turn_runner=warn",
            "RUST_BACKTRACE": "1",
        }
        if extra_gateway_env:
            env.update(extra_gateway_env)
        if rewrite_google_oauth:
            env["IRONCLAW_REBORN_TEST_HTTP_REWRITE_MAP"] = (
                f"oauth2.googleapis.com={mock_llm_url.removeprefix('http://')}"
            )
        gateway_proc = subprocess.Popen(
            [
                str(ROOT / "target" / "debug" / "zlo"),
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                str(gateway_port),
            ],
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
            env=env,
        )
        if log_dir is not None and gateway_proc.stdout is not None:
            log_dir.mkdir(parents=True, exist_ok=True)
            _drain_to_file(gateway_proc.stdout, log_dir / "gateway.log")
        base_url = f"http://127.0.0.1:{gateway_port}"
        await wait_for_ready(f"{base_url}/api/health", timeout=60.0)
        return GatewayStack(
            base_url=base_url,
            gateway_token=gateway_token,
            db_path=reborn_home,
            mock_llm_url=mock_llm_url,
            gateway_proc=gateway_proc,
            mock_llm_proc=mock_llm_proc,
            tempdirs=tempdirs,
        )
    except Exception:
        if gateway_proc is not None:
            stop_process(gateway_proc)
        stop_process(mock_llm_proc)
        for tempdir in tempdirs:
            tempdir.cleanup()
        raise


def stop_gateway_stack(stack: GatewayStack) -> None:
    stop_process(stack.gateway_proc)
    stop_process(stack.mock_llm_proc)
    for tempdir in stack.tempdirs:
        tempdir.cleanup()
