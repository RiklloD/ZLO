"""Self-tests for the mock OIDC provider (`fixtures/mock_oauth_idp.py`).

The mock feeds the Reborn SSO suite, so these pin that it stays strict about
PKCE, redirect URIs, and refresh-token client binding.
"""

import os

import httpx
import pytest

import sys

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from fixtures.mock_oauth_idp import (
    issue_oauth_code,
    start_mock_oauth_idp,
)

# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------

@pytest.fixture(scope="module")
async def mock_idp():
    """Start mock OAuth IDP."""
    async for handle in start_mock_oauth_idp():
        yield handle


@pytest.fixture(autouse=True)
def _reset_mocks(mock_idp):
    """Reset mock state between tests so dirty state from a failure doesn't bleed."""
    yield
    mock_idp.reset()


# ---------------------------------------------------------------------------
# Tests
# ---------------------------------------------------------------------------

class TestMockOAuthIdp:
    """The mock IDP issues grants and rejects malformed exchanges."""

    async def test_mock_idp_authorize_endpoint(self, mock_idp):
        """The mock IDP's /authorize endpoint issues an auth code."""
        grant = await issue_oauth_code(
            mock_idp,
            client_id="test-client",
            redirect_uri="http://127.0.0.1:9999/callback",
            scope="openid email",
        )
        assert grant.code.startswith("fake_code_")
        assert grant.state

    async def test_mock_idp_token_endpoint(self, mock_idp):
        """The mock IDP's /token endpoint issues fake access/refresh tokens."""
        redirect_uri = "http://127.0.0.1:9999/callback"
        grant = await issue_oauth_code(
            mock_idp,
            client_id="test-client",
            redirect_uri=redirect_uri,
            scope="openid email",
        )

        # Exchange code for tokens.
        async with httpx.AsyncClient() as client:
            r = await client.post(
                mock_idp.token_url,
                data={
                    "grant_type": "authorization_code",
                    "code": grant.code,
                    "redirect_uri": grant.redirect_uri,
                    "code_verifier": grant.verifier,
                },
                timeout=10,
            )
        assert r.status_code == 200, r.text
        body = r.json()
        assert body["access_token"].startswith("fake_access_")
        assert body["refresh_token"].startswith("fake_refresh_")
        assert body["token_type"] == "Bearer"

    async def test_mock_idp_rejects_missing_pkce_verifier(self, mock_idp):
        """The mock IDP rejects auth-code exchange when PKCE verifier is missing."""
        grant = await issue_oauth_code(
            mock_idp,
            client_id="google-client",
            redirect_uri="http://127.0.0.1:9999/callback",
        )

        async with httpx.AsyncClient() as client:
            r = await client.post(
                mock_idp.token_url,
                data={
                    "grant_type": "authorization_code",
                    "code": grant.code,
                    "redirect_uri": grant.redirect_uri,
                    "client_id": "google-client",
                },
                timeout=10,
            )
        assert r.status_code == 400
        assert r.json()["error"] == "invalid_grant"

    async def test_mock_idp_rejects_redirect_uri_mismatch(self, mock_idp):
        """The mock IDP binds auth codes to their original redirect_uri."""
        grant = await issue_oauth_code(
            mock_idp,
            client_id="google-client",
            redirect_uri="http://127.0.0.1:9999/callback",
        )

        async with httpx.AsyncClient() as client:
            r = await client.post(
                mock_idp.token_url,
                data={
                    "grant_type": "authorization_code",
                    "code": grant.code,
                    "redirect_uri": "http://127.0.0.1:9999/wrong-callback",
                    "code_verifier": grant.verifier,
                    "client_id": "google-client",
                },
                timeout=10,
            )
        assert r.status_code == 400
        assert r.json()["error"] == "invalid_grant"

    async def test_mock_idp_refresh_token_is_bound_to_client_id(self, mock_idp):
        """Refresh tokens must be issued and later used by the same client_id."""
        grant = await issue_oauth_code(
            mock_idp,
            client_id="google-client",
            redirect_uri="http://127.0.0.1:9999/callback",
        )
        async with httpx.AsyncClient() as client:
            token_r = await client.post(
                mock_idp.token_url,
                data={
                    "grant_type": "authorization_code",
                    "code": grant.code,
                    "redirect_uri": grant.redirect_uri,
                    "code_verifier": grant.verifier,
                    "client_id": "google-client",
                },
                timeout=10,
            )
            assert token_r.status_code == 200, token_r.text
            refresh_token = token_r.json()["refresh_token"]

            wrong_client_r = await client.post(
                mock_idp.token_url,
                data={
                    "grant_type": "refresh_token",
                    "refresh_token": refresh_token,
                    "client_id": "other-client",
                },
                timeout=10,
            )
            valid_r = await client.post(
                mock_idp.token_url,
                data={
                    "grant_type": "refresh_token",
                    "refresh_token": refresh_token,
                    "client_id": "google-client",
                },
                timeout=10,
            )
            unknown_r = await client.post(
                mock_idp.token_url,
                data={
                    "grant_type": "refresh_token",
                    "refresh_token": "fake_refresh_unknown",
                    "client_id": "google-client",
                },
                timeout=10,
            )

        assert wrong_client_r.status_code == 400
        assert valid_r.status_code == 200, valid_r.text
        assert valid_r.json()["access_token"].startswith("fake_access_")
        assert unknown_r.status_code == 400
