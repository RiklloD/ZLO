//! Contract tests for operator-wide WebUI route predicates.

#![deny(clippy::let_underscore_must_use)]
use ironclaw_webui::webui_v2::{
    WEBUI_V2_ROUTE_CLI_UPDATE_CANCEL, WEBUI_V2_ROUTE_CLI_UPDATE_START,
    WEBUI_V2_ROUTE_CLI_UPDATES_CHECK, WEBUI_V2_ROUTE_CLI_UPDATES_STATUS,
    WEBUI_V2_ROUTE_CREATE_THREAD, WEBUI_V2_ROUTE_IMPORT_EXTENSION, WEBUI_V2_ROUTE_INSPECTOR_PROMPT,
    WEBUI_V2_ROUTE_INSPECTOR_SNAPSHOT, WEBUI_V2_ROUTE_INSPECTOR_TOOL,
    WEBUI_V2_ROUTE_INSPECTOR_UPDATES, WEBUI_V2_ROUTE_INSTALL_EXTENSION,
    WEBUI_V2_ROUTE_LIST_SETTINGS_TOOLS, WEBUI_V2_ROUTE_OPERATOR_GET_CONFIG_KEY,
    WEBUI_V2_ROUTE_OPERATOR_LIST_CONFIG, WEBUI_V2_ROUTE_OPERATOR_LIST_EXTENSION_CONFIGURATION,
    WEBUI_V2_ROUTE_OPERATOR_LOGS, WEBUI_V2_ROUTE_OPERATOR_REPLACE_EXTENSION_CONFIGURATION,
    WEBUI_V2_ROUTE_OPERATOR_SET_CONFIG_KEY, WEBUI_V2_ROUTE_OPERATOR_STATUS,
    WEBUI_V2_ROUTE_ORCHESTRATOR_PROVIDERS, WEBUI_V2_ROUTE_ORCHESTRATOR_PROVIDERS_RESCAN,
    WEBUI_V2_ROUTE_PROFILE_CLOUD_SET, WEBUI_V2_ROUTE_PROFILE_GET, WEBUI_V2_ROUTE_PROFILES_CLOUD,
    WEBUI_V2_ROUTE_SET_SETTINGS_TOOL_PERMISSION, WEBUI_V2_ROUTE_SET_SETTINGS_TOOLS_AUTO_APPROVE,
    is_webui_v2_operator_webui_config_route_id,
};

#[test]
fn operator_route_predicate_matches_operator_config_routes_only() {
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_OPERATOR_STATUS
    ));
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_OPERATOR_LIST_CONFIG
    ));
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_OPERATOR_GET_CONFIG_KEY
    ));
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_OPERATOR_SET_CONFIG_KEY
    ));
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_OPERATOR_LOGS
    ));
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_OPERATOR_LIST_EXTENSION_CONFIGURATION
    ));
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_OPERATOR_REPLACE_EXTENSION_CONFIGURATION
    ));
    for route_id in [
        WEBUI_V2_ROUTE_INSPECTOR_SNAPSHOT,
        WEBUI_V2_ROUTE_INSPECTOR_PROMPT,
        WEBUI_V2_ROUTE_INSPECTOR_TOOL,
        WEBUI_V2_ROUTE_INSPECTOR_UPDATES,
    ] {
        assert!(is_webui_v2_operator_webui_config_route_id(route_id));
    }
    // #5499 review finding #1: the admin-only zip import route is part of the
    // operator surface — composition strips and pre-gates routes from this
    // predicate, so omitting it exposes the route (and its pre-auth body
    // buffering) in deployments that mount no operator surface.
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_IMPORT_EXTENSION
    ));
    // Which profiles may use this host's subscriptions in a cloud. Reading a
    // profile stays per caller.
    for route_id in [
        WEBUI_V2_ROUTE_PROFILES_CLOUD,
        WEBUI_V2_ROUTE_PROFILE_CLOUD_SET,
    ] {
        assert!(is_webui_v2_operator_webui_config_route_id(route_id));
    }
    assert!(!is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_PROFILE_GET
    ));
    // The CLI rescan probes the backend's host and registers runtimes for
    // every caller: operator only. Reading the providers stays per caller.
    assert!(is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_ORCHESTRATOR_PROVIDERS_RESCAN
    ));
    assert!(!is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_ORCHESTRATOR_PROVIDERS
    ));
    // The CLIs installed on the backend's host: reading them and updating
    // them are operator only.
    for route_id in [
        WEBUI_V2_ROUTE_CLI_UPDATES_STATUS,
        WEBUI_V2_ROUTE_CLI_UPDATES_CHECK,
        WEBUI_V2_ROUTE_CLI_UPDATE_START,
        WEBUI_V2_ROUTE_CLI_UPDATE_CANCEL,
    ] {
        assert!(
            is_webui_v2_operator_webui_config_route_id(route_id),
            "{route_id}"
        );
    }
    // Install stays a regular authenticated-user route: it references an
    // already-cataloged package by ref and uploads nothing.
    assert!(!is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_INSTALL_EXTENSION
    ));
    assert!(!is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_CREATE_THREAD
    ));
    assert!(!is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_LIST_SETTINGS_TOOLS
    ));
    assert!(!is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_SET_SETTINGS_TOOLS_AUTO_APPROVE
    ));
    assert!(!is_webui_v2_operator_webui_config_route_id(
        WEBUI_V2_ROUTE_SET_SETTINGS_TOOL_PERMISSION
    ));
}
