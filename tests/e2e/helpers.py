"""Shared helpers for E2E tests."""

import asyncio
import re
import time
from contextlib import asynccontextmanager

import aiohttp
import httpx

# Stand-in bearer token for harness self-tests that never reach a real server.
AUTH_TOKEN = "e2e-test-token"
EMULATE_GOOGLE_BEARER = "mock-refreshed-access-token"
EMULATE_GOOGLE_SECONDARY_BEARER = "emulate-google-secondary-token"
EMULATE_SLACK_BEARER = "emulate-slack-token"
EMULATE_SLACK_LIMITED_BEARER = "emulate-slack-limited-token"
EMULATE_GITHUB_BEARER = "ghp_emulate_github_token"
EMULATE_GITHUB_SECONDARY_BEARER = "ghp_emulate_github_secondary_token"

# Bearer token for the Reborn WebUI v2 surface (`ironclaw-reborn serve`).
# Must be >= 32 bytes: `serve` also uses this value as the SSO session-signing
# key and refuses to bind with a shorter secret.
REBORN_V2_AUTH_TOKEN = "e2e-reborn-v2-bearer-token-0123456789abcdef"


def capture_native_dialogs(page) -> list[str]:
    """Dismiss and record browser-native dialogs opened by a page."""
    native_dialogs: list[str] = []

    async def dismiss_native_dialog(dialog) -> None:
        native_dialogs.append(dialog.type)
        await dialog.dismiss()

    page.on("dialog", dismiss_native_dialog)
    return native_dialogs


# -- DOM Selectors --------------------------------------------------------
# Selectors for the Reborn WebUI v2 React SPA (served at /). Keep all of them
# here so changes to the frontend only need one update.
SEL_V2 = {
    "root":           "#v2-root",          # SPA mount point (index.html)
    "theme_root":     "html",
    "login_token":    "#v2-token",         # token input on the login/connect view
    "session_check_error": "[data-testid='session-check-error']",
    "session_check_retry": "[data-testid='session-check-retry']",
    "session_check_sign_out": "[data-testid='session-check-sign-out']",
    "admin_new_user_button_name": "New user",
    "admin_create_form": "form",
    "admin_display_name_input": 'input[type="text"]',
    "admin_email_input": 'input[type="email"]',
    "admin_create_user_button_name": "Create user",
    "admin_token_created_text": "Token created",
    "admin_token_value": "code",
    "admin_token_description_text": "Copy this now — it will not be shown again.",
    "admin_create_token_button_name": "Create token",
    "admin_current_role_button_name": "Current role",
    "admin_save_role_button_name": "Save role",
    "admin_member_role_name": "Member",
    "admin_admin_role_name": "Admin",
    "admin_active_status_name": "Active",
    "admin_suspended_status_name": "Suspended",
    "admin_suspend_button_name": "Suspend",
    "admin_activate_button_name": "Activate",
    "admin_users_load_more": "[data-testid='admin-users-load-more']",
    "admin_users_load_more_error": "[data-testid='admin-users-load-more-error']",
    "admin_user_detail_delete": "[data-testid='admin-user-detail-delete']",
    "admin_configuration_group_test_id": "admin-configuration-group",
    "admin_extension_configuration_heading_name": "Extension configuration",
    "admin_slack_configuration_heading_name": "Slack deployment configuration",
    "admin_bot_token_label_pattern": r"^Bot token",
    "admin_user_secrets_panel": "[data-testid='admin-user-secrets-panel']",
    "admin_secret_handle_input": "[data-testid='admin-secret-handle']",
    "admin_secret_value_input": "[data-testid='admin-secret-value']",
    "admin_secret_save": "[data-testid='admin-secret-save']",
    "admin_secret_status": "[data-testid='admin-secret-status']",
    "admin_secret_row_for": (
        "[data-testid='admin-secret-row'][data-secret-handle='{handle}']"
    ),
    "admin_secret_replace_for": (
        "[data-testid='admin-secret-replace'][data-secret-handle='{handle}']"
    ),
    "admin_secret_delete_for": (
        "[data-testid='admin-secret-delete'][data-secret-handle='{handle}']"
    ),
    "admin_secret_delete_dialog": "[data-testid='admin-secret-delete-dialog']",
    "admin_secret_delete_confirm": "[data-testid='admin-secret-delete-confirm']",
    "sidebar":        "#gateway-sidebar",  # app navigation sidebar
    "sidebar_nav_for": "nav-{id}",
    "sidebar_button": "#gateway-sidebar button",
    "workspace_heading": "[data-testid='workspace-heading']",
    "workspace_download": "[data-testid='workspace-download']",
    "workspace_directory_entry_for": (
        "[data-testid='workspace-directory-entry'][data-entry-path='{path}']"
    ),
    "workspace_tree_entry": "[data-testid='workspace-tree-entry']",
    "thread_delete_for": (
        '[data-testid="thread-delete"][data-thread-id="{id}"]'
    ),
    "confirm_dialog_cancel": '[data-testid="confirm-dialog-cancel"]',
    "confirm_dialog_confirm": '[data-testid="confirm-dialog-confirm"]',
    "sidebar_toggle": "button[aria-label='Toggle sidebar']",
    "thread_search": "input[placeholder='Search chats...']",
    "thread_load_more": "[data-testid='thread-load-more']",
    "thread_new": "[data-testid='new-chat']",
    "thread_item": "[data-testid='thread-item']",
    "sign_out_button": "button[title='Sign out']",
    "nav_chat": "a[href='/chat']",
    "nav_settings_inference": "a[href='/settings/inference']",
    "nav_settings_appearance": "a[href='/settings/appearance']",
    "settings_search_input": "input[type='search'][placeholder='Search settings...']",
    "settings_model_selector": "[data-testid='settings-model-selector']",
    "settings_model_policy_editor": "[data-testid='settings-model-policy-editor']",
    "settings_model_policy_model_input": "[data-testid='settings-model-policy-model-input']",
    "settings_model_policy_add_model": "[data-testid='settings-model-policy-add-model']",
    "settings_model_policy_save": "[data-testid='settings-model-policy-save']",
    "settings_model_policy_status": "[data-testid='settings-model-policy-status']",
    "model_capability_badges": "[data-testid='model-capability-badges']",
    "appearance_theme_light": "[data-testid='appearance-theme-light']",
    "appearance_theme_dark": "[data-testid='appearance-theme-dark']",
    "chat_composer":  "[data-testid='chat-composer']",  # message textarea on /chat
    "chat_cancel_run": "[data-testid='chat-cancel-run']",
    "attachment_file_input": "input[type=file][multiple]",
    "typing_indicator": "[data-testid='typing-indicator']",
    "connection_status": "[data-testid='connection-status']",
    "connection_status_toggle": "[data-testid='connection-status-toggle']",
    "connection_status_label": "[data-testid='connection-status-label']",
    "inspector_panel": "[data-testid='inspector-panel']",
    "inspector_prompt_content": "[data-testid='inspector-prompt-content']",
    "inspector_tab_activity": "[data-testid='inspector-tab-activity']",
    "inspector_activity_content": "[data-testid='inspector-activity-content']",
    "inspector_tab_stats": "[data-testid='inspector-tab-stats']",
    "inspector_stats_content": "[data-testid='inspector-stats-content']",
    "inspector_close": "[data-testid='inspector-close']",
    "inspector_open": "[data-testid='inspector-open']",
    "inspector_tab_prompt": "[data-testid='inspector-tab-prompt']",
    "inspector_health": "[data-testid='inspector-health']",
    "inspector_stream_state": "[data-testid='inspector-stream-state']",
    "inspector_stream_reconnects": "[data-testid='inspector-stream-reconnects']",
    "inspector_stream_updates": "[data-testid='inspector-stream-updates']",
    "msg_user":       "[data-testid='msg-user']",       # user message bubble
    "msg_assistant":  "[data-testid='msg-assistant']",  # assistant message bubble
    "msg_system":     "[data-testid='msg-system']",     # system notice bubble
    "msg_error":      "[data-testid='msg-error']",
    "message_copy_button": "button[title]",
    "message_list_scroll": "[data-testid='message-list-scroll']",
    "message_list_content": "[data-testid='message-list-content']",
    "message_list_load_older": "[data-testid='message-list-load-older']",
    "notification_bell": "[data-testid='notification-bell']",
    "notification_panel": "[data-testid='notification-panel']",
    "notification_panel_loading": "[data-testid='notification-panel-loading']",
    "notification_row": "[data-testid='notification-row']",
    "notification_unread_dot": "[data-testid='notification-unread-dot']",
    "notification_mark_all_read": "[data-testid='notification-mark-all-read']",
    "toast": "[data-testid='toast']",
    "toast_dismiss": "[data-testid='toast-dismiss']",
    "toast_viewport": "[data-rht-toaster]",
    "header_logs_link": "[data-testid='header-logs-link']",
    "header_docs_link": "[data-testid='header-docs-link']",
    "command_palette_dialog_name": "Command palette",
    "command_palette_search_placeholder": "Type a command or search",
    "command_palette_go_settings_name": "Go to Settings",
    "auth_gate":      "[data-testid='auth-gate']",
    "auth_gate_for":  "[data-testid='auth-gate'][data-auth-challenge='{kind}']",
    "auth_token_input": "[data-testid='auth-token-input']",
    "auth_oauth_open": "[data-testid='auth-oauth-open']",
    "extension_card_for": (
        "[data-testid='extension-card'][data-extension-id='{id}']"
    ),
    "extension_setup_notice": "[data-tone='info'][role='status']",
    "extension_configured_notice": "[data-tone='success'][role='status']",
    "extension_primary_action": "[data-extension-primary-action]",
    "extension_return_focus": "[data-extension-return-focus]",
    "extension_more_actions_name": "More actions",
    "extension_reconfigure_name": "Reconfigure",
    "extension_configure_dialog_name_for": "Configure {name}",
    "extension_dialog_close_name": "Close",
    "extension_dialog_save_name": "Save",
    "approval_card":  "[data-testid='approval-card']",  # approval gate card
    "approval_always": "[data-testid='approval-always']",
    "approval_primary_action": "[data-testid='approval-primary-action']",
    "busy_gate_notice": "[data-testid='busy-gate-notice']",  # gate busy notice
    "activity_run":   "[data-testid='activity-run']",
    "activity_run_toggle": "[data-testid='activity-run-toggle']",
    "tool_activity_card_for": "[data-testid='tool-activity-card'][data-tool-name='{name}']",
    "tool_activity_toggle": "[data-testid='tool-activity-toggle']",
    "tool_activity_detail": "[data-testid='tool-activity-detail']",
    "projects_grid": "[data-testid='projects-grid']",
    "projects_search_input": "[data-testid='projects-search-input']",
    "projects_summary": "[data-testid='projects-summary']",
    "projects_summary_value_for": (
        "[data-testid='projects-summary'] [data-summary-kind='{kind}'] "
        "[data-testid='projects-summary-value']"
    ),
    "project_card_for": "[data-testid='project-card'][data-project-id='{id}']",
    "project_updated_at": "[data-testid='project-updated-at']",
    "project_open_workspace": "[data-testid='project-open-workspace']",
    "project_workspace_for": "[data-testid='project-workspace'][data-project-id='{id}']",
    "project_workspace_title": "[data-testid='project-workspace-title']",
    "project_filesystem_entry_for": (
        "[data-testid='project-filesystem-entry'][data-entry-path='{path}']"
    ),
    # Download chip for an agent-produced workspace file; `{path}` selects one.
    # Clicking a chip opens the shared attachment preview modal, whose footer
    # carries the Download action.
    "workspace_file_link_for": (
        "a[data-workspace-path='{path}']"
    ),
    # Download action inside the shared attachment preview modal.
    "attachment_download": "[data-testid='attachment-download']",
    "attachment_open_workspace": "[data-testid='attachment-open-workspace']",
    "attachment_preview_pdf_frame_for": "iframe[title='{filename}']",
    "logs_scope_toolbar": "[data-testid='logs-scope-toolbar']",
    "logs_scope_chip": "[data-testid='logs-scope-chip'][data-scope-key='{key}']",
    "logs_entry": "[data-testid='logs-entry']",
    "logs_entry_row": "[data-testid='logs-entry-row']",
    "logs_entry_message": "[data-testid='logs-entry-message']",
    "logs_entry_context": "[data-testid='logs-entry-context']",
    "logs_context_chip": "[data-testid='logs-context-chip'][data-context-key='{key}']",
    "logs_level_filter": "[data-testid='logs-level-filter']",
    "logs_target_filter": "input[placeholder='Filter by target…']",
    "logs_pagination": "[data-testid='logs-pagination']",
    "logs_load_older": "[data-testid='logs-load-older']",
    "logs_load_older_error": "[data-testid='logs-load-older-error']",
    "settings_search_placeholder": "Search settings...",
    "settings_import_file": 'input[type="file"][accept=".json,application/json"]',
    "settings_tool_row_for": (
        "[data-testid='settings-tool-row'][data-tool-name='{name}']"
    ),
    "settings_tool_permission_select": (
        "[data-testid='settings-tool-permission-select']"
    ),
    "settings_tool_permission": (
        "[data-testid='settings-tool-permission-select'] button[aria-haspopup='listbox']"
    ),
    "settings_tool_lock": "[data-testid='settings-tool-lock']",
    "skill_action_result": "[data-testid='skill-action-result']",
    "llm_provider_card_for": (
        "[data-testid='llm-provider-card'][data-provider-id='{provider_id}']"
    ),
    "llm_provider_disclosure": "llm-provider-disclosure",
    "onboarding_provider_card_for": (
        "[data-testid='onboarding-provider-card']"
        "[data-provider-id='{provider_id}']"
    ),
    "onboarding_provider_setup": "[data-testid='onboarding-provider-setup']",
    "automation_row_for": (
        "[data-testid='automation-row'][data-automation-id='{id}']"
    ),
    "automation_name_button_for": (
        "[data-testid='automation-name-button'][data-automation-id='{id}']"
    ),
    "automation_action_for": (
        "[data-testid='automation-action-button'][data-automation-id='{id}']"
    ),
    "automation_run_now_for": (
        "[data-testid='automation-run-now-button'][data-automation-id='{id}']"
    ),
    "automation_delete_for": (
        "[data-testid='automation-delete-button'][data-automation-id='{id}']"
    ),
    "automation_delete_dialog_for": (
        "[data-testid='automation-delete-dialog'][data-automation-id='{id}'] "
        "[role='dialog']"
    ),
    "automation_filter_for": (
        "[data-testid='automation-filter'][data-filter='{filter}']"
    ),
    "automation_detail": "[data-testid='automation-detail-panel']",
    "automation_detail_title": "[data-testid='automation-detail-title']",
    "automation_rename_button": "[data-testid='automation-rename-button']",
    "automation_rename_input": "[data-testid='automation-rename-input']",
    "automation_rename_save": "[data-testid='automation-rename-save']",
    "automation_run_open": "[data-testid='automation-run-open']",
    "automation_run_logs": "[data-testid='automation-run-logs']",
    "skills_card": "#skills-list .ext-card",
    "skill_name_placeholder": "skill-name",
    "skill_content_placeholder": "---\\nname: example\\ndescription: ...\\n---\\n",
}


async def wait_for_ready(url: str, *, timeout: float = 60, interval: float = 0.5):
    """Poll a URL until it returns 200 or timeout."""
    deadline = time.monotonic() + timeout
    async with httpx.AsyncClient() as client:
        while time.monotonic() < deadline:
            try:
                resp = await client.get(url, timeout=5)
                if resp.status_code == 200:
                    return
            except (httpx.ConnectError, httpx.ReadError, httpx.TimeoutException):
                pass
            await asyncio.sleep(interval)
    raise TimeoutError(f"Service at {url} not ready after {timeout}s")


async def wait_for_port_line(process, pattern: str, *, timeout: float = 60) -> int:
    """Read process stdout line by line until a port-bearing line matches."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            line = await asyncio.wait_for(process.stdout.readline(), timeout=remaining)
        except asyncio.TimeoutError:
            break
        decoded = line.decode("utf-8", errors="replace").strip()
        if match := re.search(pattern, decoded):
            return int(match.group(1))
    raise TimeoutError(f"Port pattern '{pattern}' not found in stdout after {timeout}s")


# -- API helpers -----------------------------------------------------------

@asynccontextmanager
async def sse_stream(
    base_url: str,
    path: str,
    *,
    token: str,
    params: dict[str, str] | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 45,
):
    """Open an authenticated SSE stream and yield the aiohttp response."""
    request_headers = {
        "Accept": "text/event-stream",
        "Authorization": f"Bearer {token}",
    }
    if headers:
        request_headers.update(headers)
    client_timeout = aiohttp.ClientTimeout(total=timeout, sock_read=timeout)
    async with aiohttp.ClientSession(timeout=client_timeout) as session:
        async with session.get(
            f"{base_url}{path}",
            params=params,
            headers=request_headers,
        ) as response:
            yield response


async def wait_for_sse_line(response, *, predicate, timeout: float = 40) -> str:
    """Read SSE lines until ``predicate`` matches or the timeout expires."""
    async with asyncio.timeout(timeout):
        while True:
            line = await response.content.readline()
            if not line:
                raise AssertionError("SSE stream closed before a matching line arrived")
            decoded = line.decode("utf-8", errors="replace").rstrip("\r\n")
            if predicate(decoded):
                return decoded
