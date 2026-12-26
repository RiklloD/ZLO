"""pytest fixtures for E2E tests.

Session-scoped: build the binaries, start the mock LLM and the provider emulators.
Function-scoped: mock LLM state reset and the prompt-cache gate.
"""

import asyncio
from collections.abc import AsyncIterator
from contextlib import AsyncExitStack, aclosing, asynccontextmanager
import json
import os
import signal
import shutil
import socket
import subprocess
import sys
from pathlib import Path
from typing import Any

import httpx
import pytest

from hermetic_process import forward_hermetic_process_env
from helpers import (
    EMULATE_GITHUB_BEARER,
    EMULATE_GOOGLE_BEARER,
    EMULATE_SLACK_BEARER,
    wait_for_port_line,
    wait_for_ready,
)
from provider_fault_proxy import ProviderFaultProxyWorld

# Project root (two levels up from tests/e2e/)
ROOT = Path(__file__).resolve().parent.parent.parent

EMULATE_NPM_PACKAGE = "emulate@0.7.0"
EMULATE_CLI_PATH = os.environ.get("IRONCLAW_EMULATE_CLI")
EMULATE_GOOGLE_SEED = ROOT / "tests/e2e/fixtures/emulate/google_gmail.yaml"
EMULATE_SLACK_SEED = ROOT / "tests/e2e/fixtures/emulate/slack.yaml"
EMULATE_GITHUB_SEED = ROOT / "tests/e2e/fixtures/emulate/github.yaml"
EMULATE_GOOGLE_READY_TOKEN = EMULATE_GOOGLE_BEARER
EMULATE_SLACK_READY_TOKEN = EMULATE_SLACK_BEARER
EMULATE_GITHUB_READY_TOKEN = EMULATE_GITHUB_BEARER
EMULATE_STARTUP_ATTEMPTS = 120
EMULATE_STARTUP_POLL_SECONDS = 0.5

# test-tools/*.zip are git-ignored build artifacts (test-tools/README.md);
# rebuild whenever a tool's manifest/schema/prompt/wasm-src changes so an
# uploaded fixture always matches checked-in source.
TEST_TOOLS_DIR = ROOT / "test-tools"
BUILD_TEST_TOOLS_SCRIPT = ROOT / "scripts" / "build-test-tools.sh"
TEST_TOOL_NAMES = ("ascii-renderer", "hacker-news", "market-data")


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    """Forward final pytest outcomes to the optional Reborn artifact recorder."""
    outcome = yield
    report = outcome.get_result()
    from reborn_webui_harness import (
        _finalize_registered_artifact_bundles,
        _mark_registered_artifact_bundles_failed,
    )

    if report.failed:
        _mark_registered_artifact_bundles_failed(item.nodeid)
    if report.when == "teardown":
        _finalize_registered_artifact_bundles(item.nodeid)


def _latest_mtime(path: Path) -> float:
    """Return the newest mtime under a file or directory."""
    if not path.exists():
        return 0.0
    if path.is_file():
        return path.stat().st_mtime

    latest = path.stat().st_mtime
    for root, dirnames, filenames in os.walk(path):
        dirnames[:] = [dirname for dirname in dirnames if dirname != "target"]
        for name in filenames:
            child = Path(root) / name
            try:
                latest = max(latest, child.stat().st_mtime)
            except FileNotFoundError:
                continue
    return latest


def _cargo_target_dir() -> Path:
    """Resolve the actual cargo target directory.

    Checks (in order):
    1. CARGO_TARGET_DIR env var
    2. build.target-dir in ~/.cargo/config.toml
    3. Falls back to {ROOT}/target
    """
    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target:
        return Path(env_target)

    # Check ~/.cargo/config.toml for build.target-dir
    cargo_config = Path.home() / ".cargo" / "config.toml"
    if cargo_config.exists():
        try:
            for line in cargo_config.read_text().splitlines():
                line = line.strip()
                if line.startswith("target-dir"):
                    # Parse: target-dir = "/path/to/dir"
                    _, _, value = line.partition("=")
                    value = value.strip().strip('"').strip("'")
                    if value:
                        return Path(value)
        except Exception:
            pass

    return ROOT / "target"


def _binary_needs_rebuild(binary: Path) -> bool:
    """Rebuild when the binary is missing or older than embedded sources."""
    if not binary.exists():
        return True

    binary_mtime = binary.stat().st_mtime
    inputs = [
        ROOT / "Cargo.toml",
        ROOT / "Cargo.lock",
        ROOT / "build.rs",
        ROOT / "providers.json",
        ROOT / "crates",
    ]
    return any(_latest_mtime(path) > binary_mtime for path in inputs)


def _find_free_port() -> int:
    """Bind to port 0 and return the OS-assigned port."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _reserve_loopback_sockets(count: int) -> list[socket.socket]:
    """Bind loopback sockets and keep them open until the server starts."""
    sockets: list[socket.socket] = []
    try:
        while len(sockets) < count:
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.bind(("127.0.0.1", 0))
            sockets.append(sock)
        return sockets
    except Exception:
        for sock in sockets:
            sock.close()
        raise

async def _stop_process(
    proc: asyncio.subprocess.Process,
    *,
    sig: int | None = None,
    timeout: float,
    process_group: bool = False,
) -> None:
    """Signal a subprocess and wait briefly without masking exit races."""
    async def _drain_pipes() -> None:
        try:
            await asyncio.wait_for(proc.communicate(), timeout=1)
        except (asyncio.TimeoutError, ValueError):
            pass

    signal_to_send = signal.SIGKILL if sig is None else sig
    try:
        if process_group:
            os.killpg(proc.pid, signal_to_send)
        elif sig is None:
            proc.kill()
        else:
            proc.send_signal(sig)
    except ProcessLookupError:
        try:
            await asyncio.wait_for(proc.wait(), timeout=timeout)
        except asyncio.TimeoutError:
            pass
        return

    if proc.returncode is None:
        try:
            await asyncio.wait_for(proc.wait(), timeout=timeout)
        except asyncio.TimeoutError:
            pass
    await _drain_pipes()


def _emulate_unavailable(reason: str) -> None:
    if os.environ.get("CI") == "true":
        pytest.fail(reason)
    pytest.skip(reason)


def emulate_build_label() -> str:
    """Which Emulate this process talks to, for reporting."""
    if globals()["EMULATE_CLI_PATH"]:
        return f"pinned fork CLI at {EMULATE_CLI_PATH}"
    return f"npm fallback {EMULATE_NPM_PACKAGE} (NOT what CI runs)"


def skip_if_emulate_capability_absent(reason: str) -> None:
    """Skip on the npm fallback; FAIL on the pinned build CI uses.

    These guards exist because the npm package lacks endpoints the pinned
    fork implements, so on the fallback a skip is the honest outcome. On the
    pinned build the capability is expected to be there — a skip would mean
    the fork regressed, and reporting that as "skipped" is how a coverage
    loss hides in a green run.

    Measured on `test_emulate_reborn_provider_contracts.py` against
    unmodified main: the npm fallback gave 1 failed / 10 passed / 3 skipped,
    the pinned fork gave 14 passed. A local run was quietly exercising less
    than CI with nothing saying so.
    """
    if globals()["EMULATE_CLI_PATH"]:
        pytest.fail(
            f"{reason} — but this run uses the pinned Emulate fork, which is "
            "expected to expose it. Treat as a capability regression in the "
            "pinned build, not an environment quirk."
        )
    pytest.skip(f"{reason} (npm fallback; the pinned fork CI uses has it)")


def pytest_report_header() -> str:
    """Name the Emulate build in the pytest header.

    Without this the fallback and the pinned fork produce identical-looking
    runs, and "it passed locally" silently means something weaker than CI.
    """
    return f"emulate: {emulate_build_label()}"


def _wasip2_target_missing() -> bool:
    try:
        installed = subprocess.run(
            ["rustup", "target", "list", "--installed"],
            capture_output=True,
            text=True,
            check=True,
            timeout=15,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return True
    return "wasm32-wasip2" not in installed.split()


def _test_tool_zip_stale(tool: str) -> bool:
    zip_path = TEST_TOOLS_DIR / f"{tool}.zip"
    if not zip_path.exists():
        return True
    # wasm-src/target/ is a build cache, not a source input; _latest_mtime
    # already skips directories literally named "target".
    return _latest_mtime(TEST_TOOLS_DIR / tool) > zip_path.stat().st_mtime


@pytest.fixture(scope="session")
def test_tool_zips() -> dict[str, Path]:
    """Build (or reuse) the test-tools/*.zip fixture bundles.

    Mirrors the `ironclaw_reborn_binary` staleness pattern: rebuild only the tools
    whose manifest/schema/prompt/wasm-src changed since their zip was last
    built, via `scripts/build-test-tools.sh`.
    """
    stale = [tool for tool in TEST_TOOL_NAMES if _test_tool_zip_stale(tool)]
    if stale:
        if _wasip2_target_missing():
            _emulate_unavailable(
                "wasm32-wasip2 target not installed "
                "(run: rustup target add wasm32-wasip2) "
                f"-- required to build test-tools/: {', '.join(stale)}"
            )
        print(f"Building test-tools/ fixtures (stale: {', '.join(stale)})...")
        subprocess.run(
            ["bash", str(BUILD_TEST_TOOLS_SCRIPT), *stale],
            cwd=ROOT,
            check=True,
            timeout=300,
        )
    return {tool: TEST_TOOLS_DIR / f"{tool}.zip" for tool in TEST_TOOL_NAMES}


def _forward_coverage_env(env: dict[str, str]) -> None:
    """Forward CI instrumentation and hermetic controls to child processes."""
    cov_env_prefixes = ("CARGO_LLVM_COV", "LLVM_")
    cov_env_extras = ("CARGO_ENCODED_RUSTFLAGS", "CARGO_INCREMENTAL")
    for key, val in os.environ.items():
        if key.startswith(cov_env_prefixes) or key in cov_env_extras:
            env[key] = val
    forward_hermetic_process_env(env)


@pytest.fixture(scope="session")
def ironclaw_reborn_binary():
    """Ensure the Reborn `ironclaw` binary is built with the WebChat v2 surface.

    The WebUI v2 SPA and the `serve` subcommand are compiled unconditionally.
    Returns the binary path.
    """
    target_dir = _cargo_target_dir()
    binary = target_dir / "debug" / "zlo"
    if _binary_needs_rebuild(binary):
        print("Building Reborn ironclaw (this may take a while)...")
        subprocess.run(
            [
                "cargo", "build",
                "-p", "ironclaw",
                "--bin", "zlo",
            ],
            cwd=ROOT,
            check=True,
            timeout=600,
        )
    assert binary.exists(), (
        f"Binary not found at {binary}. "
        f"Cargo target dir resolved to: {target_dir}"
    )
    return str(binary)


@pytest.fixture(scope="session")
def ironclaw_reborn_sso_binary():
    """Build the debug-only Reborn binary variant used by the SSO mock."""
    target_dir = _cargo_target_dir() / "e2e-sso"
    binary = target_dir / "debug" / "zlo"
    if _binary_needs_rebuild(binary):
        print("Building Reborn ironclaw with test support (this may take a while)...")
        subprocess.run(
            [
                "cargo", "build",
                "-p", "ironclaw",
                "--bin", "zlo",
                "--features", "test-support",
                "--target-dir", str(target_dir),
            ],
            cwd=ROOT,
            check=True,
            timeout=600,
        )
    assert binary.exists(), (
        f"Binary not found at {binary}. "
        f"Cargo target dir resolved to: {target_dir}"
    )
    return str(binary)


@pytest.fixture(scope="session")
async def mock_llm_server():
    """Start the mock LLM server. Yields the base URL."""
    server_script = Path(__file__).parent / "mock_llm.py"
    proc = await asyncio.create_subprocess_exec(
        sys.executable, str(server_script), "--port", "0",
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    try:
        port = await wait_for_port_line(proc, r"MOCK_LLM_PORT=(\d+)", timeout=10)
        url = f"http://127.0.0.1:{port}"
        await wait_for_ready(f"{url}/v1/models", timeout=10)
        yield url
    finally:
        proc.send_signal(signal.SIGTERM)
        try:
            await asyncio.wait_for(proc.wait(), timeout=5)
        except asyncio.TimeoutError:
            proc.kill()


@pytest.fixture(autouse=True)
async def assert_prompt_cache_reuse(request):
    """Fail any mock-LLM test that churns the provider-cached prompt prefix.

    Prompt-cache regressions are invisible to functional assertions — the model
    still answers correctly, it just costs several times more (#6985 measured
    the hit rate collapsing 82% -> 29%). Rather than pin this in one dedicated
    scenario, every test that drives the mock asserts it: the mock records each
    request's leading system block and flags a change that the advertised tool
    surface does not explain.

    Only requests made by THIS test are considered — the counters reset first.
    Tests that legitimately rewrite the prefix (e.g. deliberately reconfiguring
    the system prompt mid-conversation) opt out with
    `@pytest.mark.allow_prompt_cache_churn("reviewable reason")`.
    """
    if "mock_llm_server" not in request.fixturenames:
        yield
        return
    allow_churn = _required_marker_reason(request, "allow_prompt_cache_churn")
    disable_gate = _required_marker_reason(request, "disable_prompt_cache_gate")
    if disable_gate is not None:
        yield
        return
    url = request.getfixturevalue("mock_llm_server")
    async with httpx.AsyncClient() as client:
        response = await client.post(f"{url}/__mock/cache_stats/reset", timeout=5)
        response.raise_for_status()
        yield
        if allow_churn is not None:
            return
        response = await client.get(f"{url}/__mock/cache_stats", timeout=5)
        response.raise_for_status()
        stats = response.json()
    violations = stats.get("violations") or []
    assert not violations, (
        "the provider-cached system prompt changed while the advertised tool "
        "surface stayed identical — per-call content (a clock, a nudge, a "
        "counter) is sitting in the cached prefix and every model call is "
        f"paying full input cost for it (#6985):\n{json.dumps(violations, indent=2)}"
    )


def _required_marker_reason(request, marker_name: str) -> str | None:
    marker = request.node.get_closest_marker(marker_name)
    if marker is None:
        return None
    if (
        len(marker.args) != 1
        or marker.kwargs
        or not isinstance(marker.args[0], str)
        or not marker.args[0].strip()
    ):
        pytest.fail(
            f"@pytest.mark.{marker_name} requires exactly one non-empty reason string"
        )
    return marker.args[0].strip()


async def _run_emulate_server(
    *,
    service: str,
    seed_path: Path,
    ready_method: str,
    ready_path: str,
    ready_headers: dict[str, str],
    ready_json: dict[str, Any] | None = None,
    port: int | None = None,
) -> AsyncIterator[dict[str, str]]:
    """Start a pinned Emulate service and wait for a seeded endpoint."""
    if EMULATE_CLI_PATH:
        emulate_cli = Path(EMULATE_CLI_PATH)
        if not emulate_cli.is_file():
            _emulate_unavailable(
                f"IRONCLAW_EMULATE_CLI does not exist: {emulate_cli}"
            )
        if shutil.which("node") is None:
            _emulate_unavailable(
                f"node is required to run the Emulate {service} E2E fixture"
            )
        command = ["node", str(emulate_cli)]
    elif shutil.which("npx") is None:
        _emulate_unavailable(
            f"npx is required to run the Emulate {service} E2E fixture"
        )
    else:
        command = ["npx", "--yes", EMULATE_NPM_PACKAGE]

    port = port or _find_free_port()
    url = f"http://127.0.0.1:{port}"
    env = {
        **os.environ,
        "NO_COLOR": "1",
        "EMULATE_PORT": str(port),
    }
    proc = await asyncio.create_subprocess_exec(
        *command,
        "--service",
        service,
        "--port",
        str(port),
        "--seed",
        str(seed_path),
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
        env=env,
        start_new_session=True,
    )

    try:
        async with httpx.AsyncClient() as client:
            last_error = ""
            for _ in range(EMULATE_STARTUP_ATTEMPTS):
                if proc.returncode is not None:
                    break
                try:
                    response = await client.request(
                        ready_method,
                        f"{url}{ready_path}",
                        headers=ready_headers,
                        json=ready_json,
                        timeout=2,
                    )
                    if response.status_code == 200:
                        yield {"url": url}
                        return
                    last_error = f"HTTP {response.status_code}: {response.text[:400]}"
                except httpx.HTTPError as exc:
                    last_error = str(exc)
                await asyncio.sleep(EMULATE_STARTUP_POLL_SECONDS)

        stdout = b""
        stderr = b""
        try:
            stdout, stderr = await asyncio.wait_for(proc.communicate(), timeout=2)
        except asyncio.TimeoutError:
            pass
        _emulate_unavailable(
            f"Emulate {service} failed to start. "
            f"Last probe error: {last_error}\n"
            f"stdout:\n{stdout.decode('utf-8', errors='replace')[:2000]}\n"
            f"stderr:\n{stderr.decode('utf-8', errors='replace')[:2000]}"
        )
    finally:
        if proc.returncode is None:
            await _stop_process(
                proc, sig=signal.SIGINT, timeout=5, process_group=True
            )
        await _stop_process(proc, timeout=2, process_group=True)


async def _bootstrap_emulate_github_access(
    client: httpx.AsyncClient, url: str
) -> None:
    """Grant the primary fixture actor write access to the seeded org repo."""
    headers = {"Authorization": f"Bearer {EMULATE_GITHUB_READY_TOKEN}"}
    team = await client.post(
        f"{url}/orgs/nearai/teams",
        headers=headers,
        json={
            "name": "Provider Contract",
            "permission": "push",
            "privacy": "closed",
        },
        timeout=5,
    )
    if team.status_code != 201:
        raise RuntimeError(
            "Failed to create Emulate GitHub provider team: "
            f"{team.status_code} {team.text[:400]}"
        )
    membership = await client.put(
        f"{url}/orgs/nearai/teams/provider-contract/memberships/reborn-dev",
        headers=headers,
        json={"role": "maintainer"},
        timeout=5,
    )
    if membership.status_code != 200:
        raise RuntimeError(
            "Failed to grant Emulate GitHub provider membership: "
            f"{membership.status_code} {membership.text[:400]}"
        )


@asynccontextmanager
async def _emulate_service(
    *,
    service: str,
    seed_path: Path,
    ready_method: str,
    ready_path: str,
    ready_headers: dict[str, str],
    port: int | None = None,
) -> AsyncIterator[dict[str, str]]:
    generator = _run_emulate_server(
        service=service,
        seed_path=seed_path,
        ready_method=ready_method,
        ready_path=ready_path,
        ready_headers=ready_headers,
        port=port,
    )
    async with aclosing(generator):
        async for server in generator:
            yield server


@asynccontextmanager
async def _emulate_github_service(
    *, port: int | None = None
) -> AsyncIterator[dict[str, str]]:
    """Start GitHub Emulate and grant the seeded actor repository access."""
    async with _emulate_service(
        service="github",
        seed_path=EMULATE_GITHUB_SEED,
        ready_method="GET",
        ready_path="/user",
        ready_headers={
            "Authorization": f"Bearer {EMULATE_GITHUB_READY_TOKEN}",
        },
        port=port,
    ) as server:
        async with httpx.AsyncClient() as client:
            await _bootstrap_emulate_github_access(client, server["url"])
        yield server


class ResettableEmulateProviderWorld:
    """Restart seeded provider processes on stable ports between journeys."""

    def __init__(self) -> None:
        reserved = _reserve_loopback_sockets(3)
        services = ("google", "slack", "github")
        self._ports = {
            service: sock.getsockname()[1]
            for service, sock in zip(services, reserved, strict=True)
        }
        self._reservations = dict(zip(services, reserved, strict=True))
        self._stacks: dict[str, AsyncExitStack] = {}

    @property
    def servers(self) -> dict[str, dict[str, str]]:
        return {
            service: {"url": f"http://127.0.0.1:{port}"}
            for service, port in self._ports.items()
        }

    async def start(self, services: set[str] | None = None) -> None:
        selected = set(self._ports) if services is None else services
        for service in sorted(selected):
            if service in self._stacks:
                raise RuntimeError(f"Emulate {service} provider is already running")
            await self._start_service(service)

    async def _start_service(self, service: str) -> None:
        stack = AsyncExitStack()
        try:
            if service == "google":
                context = _emulate_service(
                    service=service,
                    seed_path=EMULATE_GOOGLE_SEED,
                    ready_method="GET",
                    ready_path="/gmail/v1/users/me/messages",
                    ready_headers={
                        "Authorization": f"Bearer {EMULATE_GOOGLE_READY_TOKEN}",
                    },
                    port=self._ports[service],
                )
            elif service == "slack":
                context = _emulate_service(
                    service=service,
                    seed_path=EMULATE_SLACK_SEED,
                    ready_method="POST",
                    ready_path="/api/auth.test",
                    ready_headers={
                        "Authorization": f"Bearer {EMULATE_SLACK_READY_TOKEN}",
                    },
                    port=self._ports[service],
                )
            elif service == "github":
                context = _emulate_github_service(port=self._ports[service])
            else:
                raise ValueError(f"Unknown Emulate provider service: {service}")
            reservation = self._reservations.pop(service, None)
            if reservation is not None:
                reservation.close()
            await stack.enter_async_context(context)
        except BaseException:
            await stack.aclose()
            raise
        self._stacks[service] = stack

    async def reset(self, services: set[str]) -> None:
        await self.close(services, reserve=True)
        await self.start(services)

    async def close(
        self,
        services: set[str] | None = None,
        *,
        reserve: bool = False,
    ) -> None:
        selected = set(self._stacks) if services is None else services
        for service in sorted(selected, reverse=True):
            stack = self._stacks.pop(service, None)
            if stack is not None:
                await stack.aclose()
            if reserve:
                self._reservations[service] = await self._reserve_service_port(
                    service
                )
        if services is None:
            reservations, self._reservations = self._reservations, {}
            for sock in reservations.values():
                sock.close()

    async def _reserve_service_port(self, service: str) -> socket.socket:
        last_error: OSError | None = None
        for _ in range(20):
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                sock.bind(("127.0.0.1", self._ports[service]))
                return sock
            except OSError as exc:
                sock.close()
                last_error = exc
                await asyncio.sleep(0.1)
        raise last_error or OSError(
            f"could not reserve Emulate {service} port {self._ports[service]}"
        )


@pytest.fixture(scope="module")
async def resettable_emulate_provider_world():
    """Keep stable provider URLs while restoring seed state per journey."""
    world = ResettableEmulateProviderWorld()
    try:
        await world.start()
        yield world
    finally:
        await world.close()


@pytest.fixture(scope="module")
async def provider_fault_proxy_world(resettable_emulate_provider_world):
    """Proxy stable Emulate worlds through independently resettable faults."""
    world = ProviderFaultProxyWorld(
        {
            service: server["url"]
            for service, server in resettable_emulate_provider_world.servers.items()
        }
    )
    try:
        await world.start()
        yield world
    finally:
        await world.close()


@pytest.fixture(scope="session")
async def emulate_google_server():
    """Start Emulate Google with seeded Gmail, Calendar, and Drive data."""
    async for server in _run_emulate_server(
        service="google",
        seed_path=EMULATE_GOOGLE_SEED,
        ready_method="GET",
        ready_path="/gmail/v1/users/me/messages",
        ready_headers={
            "Authorization": f"Bearer {EMULATE_GOOGLE_READY_TOKEN}",
        },
    ):
        yield server


@pytest.fixture(scope="session")
async def emulate_slack_server():
    """Start Emulate Slack with a seeded workspace and bot token."""
    async for server in _run_emulate_server(
        service="slack",
        seed_path=EMULATE_SLACK_SEED,
        ready_method="POST",
        ready_path="/api/auth.test",
        ready_headers={
            "Authorization": f"Bearer {EMULATE_SLACK_READY_TOKEN}",
        },
    ):
        yield server


@pytest.fixture(scope="session")
async def emulate_github_server():
    """Start Emulate GitHub with a seeded user, org, and repository."""
    async with _emulate_github_service() as server:
        yield server


@pytest.fixture(autouse=True)
async def reset_mock_llm_state(mock_llm_server):
    """Reset mutable mock LLM state between tests.

    The mock server is session-scoped, so scenario tests that override the
    fake GitHub API URL or OAuth counters must not leak that state into later
    tests.
    """
    yield
    async with httpx.AsyncClient() as client:
        response = await client.post(
            f"{mock_llm_server}/__mock/set_github_api_url",
            json={"url": "https://api.github.com"},
            timeout=10,
        )
        response.raise_for_status()
        response = await client.post(
            f"{mock_llm_server}/__mock/oauth/reset",
            timeout=10,
        )
        response.raise_for_status()
        response = await client.post(
            f"{mock_llm_server}/__mock/chat_requests/reset",
            timeout=10,
        )
        response.raise_for_status()
        response = await client.post(
            f"{mock_llm_server}/__mock/llm_trace/reset",
            timeout=10,
        )
        response.raise_for_status()
        response = await client.post(
            f"{mock_llm_server}/__mock/llm_faults/reset",
            timeout=10,
        )
        response.raise_for_status()
        response = await client.post(
            f"{mock_llm_server}/__mock/capability_policy/reset",
            timeout=10,
        )
        if response.status_code != 404:
            response.raise_for_status()


# ---------------------------------------------------------------------------
# Slack E2E fixtures
# ---------------------------------------------------------------------------

@pytest.fixture(scope="session")
async def fake_slack_server():
    """Start the fake Slack API server for E2E tests."""
    fake_api_path = Path(__file__).parent / "fake_slack_api.py"
    proc = await asyncio.create_subprocess_exec(
        sys.executable,
        str(fake_api_path),
        "--port",
        "0",
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    port = await wait_for_port_line(proc, r"FAKE_SLACK_PORT=(\d+)")
    base_url = f"http://127.0.0.1:{port}"
    await wait_for_ready(f"{base_url}/__mock/sent_messages", timeout=10)
    yield base_url
    proc.send_signal(signal.SIGINT)
    try:
        await asyncio.wait_for(proc.wait(), timeout=5)
    except asyncio.TimeoutError:
        proc.kill()
