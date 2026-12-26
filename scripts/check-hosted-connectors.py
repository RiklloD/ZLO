#!/usr/bin/env python3
"""Asks every bundled hosted-MCP connector's server whether its manifest still fits.

Read-only: it fetches the two public OAuth metadata documents and registers
nothing. It repeats the checks the auth engine makes before a sign-in
(crates/domains/ironclaw_auth/src/engine/dcr.rs), so what fails here fails for a
person who presses Connect. Vendors move; run it before a release.

    python3 scripts/check-hosted-connectors.py            # all of them, ~10 s
    python3 scripts/check-hosted-connectors.py linear hex
"""
import concurrent.futures
import json
import sys
import tomllib
import urllib.error
import urllib.request
from pathlib import Path
from urllib.parse import urlsplit

PACKAGES = Path(__file__).resolve().parent.parent / "crates/extensions/packages"


def fetch(url):
    request = urllib.request.Request(
        url, headers={"User-Agent": "ZLO/1.0", "Accept": "application/json"}
    )
    try:
        with urllib.request.urlopen(request, timeout=20) as answer:
            return json.loads(answer.read(64 * 1024))
    except (urllib.error.URLError, TimeoutError, ValueError, OSError):
        return None


def origin(url):
    parts = urlsplit(url)
    return f"{parts.scheme}://{parts.netloc}"


def check(manifest):
    """What is wrong, or an empty list."""
    mcp = manifest["mcp"]
    server = mcp["server"]
    resource = mcp.get("oauth_resource", server)
    recipe = next(iter(manifest["auth"].values()))
    if recipe["method"] != "oauth2_code" or "client_credentials" in recipe:
        return []  # An operator's own client: the engine reads no metadata.
    path = urlsplit(resource).path.rstrip("/")
    known = "/.well-known/oauth-protected-resource"
    places = (
        [mcp["oauth_resource_metadata"]]
        if "oauth_resource_metadata" in mcp
        else [origin(resource) + known + path, origin(resource) + known]
    )
    about = next((found for place in places if (found := fetch(place))), None)
    if about is None:
        return ["no protected-resource metadata: set [mcp].oauth_resource_metadata"]
    wrong = []
    if about.get("resource") != resource:
        wrong.append(f"names its resource {about.get('resource')}: set [mcp].oauth_resource")
    issuer = (about.get("authorization_servers") or [None])[0]
    if issuer is None:
        return [*wrong, "names no authorization server"]
    path = urlsplit(issuer).path.rstrip("/")
    places = [
        f"{origin(issuer)}/.well-known/oauth-authorization-server{path}",
        f"{origin(issuer)}/.well-known/openid-configuration{path}",
        f"{origin(issuer)}{path}/.well-known/openid-configuration",
    ]
    auth = next((found for place in places if (found := fetch(place))), None)
    if auth is None:
        return [*wrong, f"no metadata at {issuer}"]
    if not auth.get("registration_endpoint"):
        wrong.append("registers no clients any more: it needs [admin_configuration]")
    offered = set(about.get("scopes_supported") or []) | set(auth.get("scopes_supported") or [])
    gone = [scope for scope in recipe["scopes"] if offered and scope not in offered]
    if gone:
        wrong.append(f"no longer knows the scopes {', '.join(gone)}")
    return wrong


def main():
    wanted = set(sys.argv[1:])
    manifests = {}
    for path in sorted(PACKAGES.glob("*/manifest.toml")):
        manifest = tomllib.loads(path.read_text())
        if "mcp" in manifest and manifest.get("auth") and (not wanted or manifest["id"] in wanted):
            manifests[manifest["id"]] = manifest
    if unknown := wanted - manifests.keys():
        sys.exit(f"not hosted connectors: {', '.join(sorted(unknown))}")
    with concurrent.futures.ThreadPoolExecutor(16) as pool:
        results = dict(zip(manifests, pool.map(check, manifests.values())))
    for name, wrong in results.items():
        for what in wrong:
            print(f"{name}: {what}")
    bad = sum(1 for wrong in results.values() if wrong)
    print(f"{len(results) - bad} of {len(results)} connectors fit their servers")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
