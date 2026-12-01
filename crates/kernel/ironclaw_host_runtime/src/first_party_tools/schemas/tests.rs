use super::resolve_builtin_input_schema_ref;

#[test]
fn json_schema_is_flat_and_discloses_operation_inputs_in_descriptions() {
    let schema = resolve_builtin_input_schema_ref("schemas/builtin/json.input.v1.json")
        .expect("JSON schema is registered");
    // The per-operation contract is enforced at dispatch
    // (`json::reject_fields_outside_operation` + `query_input`), so the
    // model-facing schema carries no top-level combinator.
    assert_flat_top_level(&schema);
    assert_eq!(schema["required"], serde_json::json!(["operation"]));
    assert_eq!(
        schema["properties"]["operation"]["enum"],
        serde_json::json!([
            "parse",
            "stringify",
            "query",
            "validate",
            "length",
            "last",
            "slice",
            "aggregate"
        ])
    );
    let operation_description = schema["properties"]["operation"]["description"]
        .as_str()
        .expect("operation description");
    for disclosure in [
        "parse/validate: data",
        "data or file_path",
        "start and end",
        "function",
    ] {
        assert!(
            operation_description.contains(disclosure),
            "operation description must disclose {disclosure:?}: {operation_description}"
        );
    }
    assert!(
        schema["properties"]["data"].get("type").is_none(),
        "data stays untyped so null payloads are never treated as sentinels"
    );
    assert_eq!(schema["properties"]["file_path"]["maxLength"], 4096);
    assert!(
        schema["properties"]["file_path"]["description"]
            .as_str()
            .is_some_and(|description| description.contains("8388608 bytes"))
    );
    assert_eq!(schema["properties"]["path"]["maxLength"], 4096);
    assert!(
        schema["properties"]["path"]["description"]
            .as_str()
            .is_some_and(|description| description.contains("$.nodes"))
    );
    assert_eq!(schema["properties"]["start"]["minimum"], 0);
    assert_eq!(schema["properties"]["end"]["minimum"], 0);
    assert_eq!(schema["properties"]["value_index"]["minimum"], 0);
    assert_eq!(
        schema["properties"]["function"]["enum"],
        serde_json::json!(["sum", "average", "min", "max"])
    );
}

#[test]
fn apply_patch_and_read_file_schemas_are_flat() {
    let apply_patch = resolve_builtin_input_schema_ref("schemas/builtin/apply_patch.input.v1.json")
        .expect("apply_patch schema is registered");
    assert_flat_top_level(&apply_patch);
    assert_eq!(apply_patch["required"], serde_json::json!(["path"]));
    let edit_item = &apply_patch["properties"]["edits"]["anyOf"][0]["items"];
    assert_eq!(edit_item["required"], serde_json::json!(["new_string"]));
    for field in ["old_string", "new_string", "anchor", "end_anchor"] {
        assert!(
            edit_item["properties"].get(field).is_some(),
            "edits item declares {field}"
        );
    }

    let read_file = resolve_builtin_input_schema_ref("schemas/builtin/read_file.input.v1.json")
        .expect("read_file schema is registered");
    assert_flat_top_level(&read_file);
    assert!(
        read_file.get("required").is_none(),
        "path or paths: neither is individually required"
    );
    assert_eq!(read_file["properties"]["paths"]["maxItems"], 16);
    assert_eq!(read_file["properties"]["hashline"]["type"], "boolean");
}

/// Top-level combinators are what providers reject (strict tool schemas)
/// and what triggers a verbose flattening hint in the tool description.
fn assert_flat_top_level(schema: &serde_json::Value) {
    for keyword in ["oneOf", "anyOf", "allOf", "not", "if", "then", "else"] {
        assert!(
            schema.get(keyword).is_none(),
            "schema must not carry a top-level {keyword}"
        );
    }
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
}

#[test]
fn base_shell_schema_keeps_managed_credentials_out_of_local_profiles() {
    let schema = resolve_builtin_input_schema_ref("schemas/builtin/shell.input.v1.json")
        .expect("shell schema is registered");

    assert!(
        schema["properties"].get("credential_contexts").is_none(),
        "base shell schema must omit managed credential contexts"
    );
    assert_eq!(schema["required"], serde_json::json!(["command"]));
    assert!(
        schema["properties"]["command"]["description"]
            .as_str()
            .is_some_and(|description| !description.contains("credential_contexts"))
    );
}

#[test]
fn trigger_create_requires_structured_execution_contract() {
    let schema = resolve_builtin_input_schema_ref("schemas/builtin/trigger_create.input.v1.json")
        .expect("trigger_create schema is registered");
    assert!(
        schema["properties"].get("prompt").is_none(),
        "new trigger creation must not advertise the legacy raw prompt path"
    );
    assert_eq!(
        schema["required"],
        serde_json::json!(["name", "execution_contract", "schedule"])
    );
    assert_eq!(
        schema["properties"]["execution_contract"]["required"],
        serde_json::json!([
            "version",
            "goal",
            "success_criteria",
            "output_instructions",
            "no_result_text",
            "policy"
        ])
    );
    assert_eq!(
        schema["properties"]["execution_contract"]["properties"]["policy"]["required"],
        serde_json::json!(["result_delivery"])
    );
    assert!(
        schema["properties"]["execution_contract"]["properties"]["policy"]["properties"]
            .get("allowed_capability_ids")
            .is_none(),
        "the model must not predict a future run's capability surface"
    );
    // Kept in the schema so the handler's refusal, which tells the model to
    // ask the person, is what it reads (not a bare "unexpected field").
    assert!(
        schema["properties"]["execution_contract"]["properties"]["policy"]["properties"]
            ["computer_use_reads"]["description"]
            .as_str()
            .is_some_and(|description| description.starts_with("Leave this out. Only the person")),
        "only the person turns on screen reading for an automation"
    );
    assert!(
        schema["properties"]["execution_contract"]["properties"]["policy"]["properties"]
            ["result_delivery"]["description"]
            .as_str()
            .is_some_and(|description| description.contains("otherwise use deliver")),
        "neutral wording must have the safe delivery fallback"
    );
    let goal_description =
        schema["properties"]["execution_contract"]["properties"]["goal"]["description"]
            .as_str()
            .expect("execution-contract goal description is a string");
    assert!(
        goal_description
            .contains("may use the linked integration capabilities available to the owning user")
            && !goal_description.contains("unavailable to scheduled automations"),
        "the execution-contract schema must allow future scheduled loop-runs to use the owning user's linked integrations: {goal_description}"
    );
}

#[test]
fn trigger_run_requires_only_a_trigger_id() {
    let schema = resolve_builtin_input_schema_ref("schemas/builtin/trigger_run.input.v1.json")
        .expect("trigger_run schema is registered");

    assert_eq!(schema["required"], serde_json::json!(["trigger_id"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["trigger_id"]["type"], "string");
}

#[test]
fn trigger_status_requires_a_trigger_and_accepts_an_exact_run() {
    let schema = resolve_builtin_input_schema_ref("schemas/builtin/trigger_status.input.v1.json")
        .expect("trigger_status schema is registered");

    assert_eq!(schema["required"], serde_json::json!(["trigger_id"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["trigger_id"]["type"], "string");
    assert_eq!(schema["properties"]["run_id"]["type"], "string");
}

#[test]
fn operator_config_schemas_are_registered() {
    let input = resolve_builtin_input_schema_ref(
        "schemas/builtin/operator_config_set_auto_approve.input.v1.json",
    )
    .expect("operator config auto-approve input schema is registered");
    let output = resolve_builtin_input_schema_ref(
        "schemas/builtin/operator_config_set_auto_approve.output.v1.json",
    )
    .expect("operator config auto-approve output schema is registered");

    assert_eq!(input["required"], serde_json::json!(["enabled"]));
    assert_eq!(
        output["properties"]["key"]["const"],
        "agent.auto_approve_tools"
    );
    let tool_input = resolve_builtin_input_schema_ref(
        "schemas/builtin/operator_config_set_tool_permission.input.v1.json",
    )
    .expect("operator config tool-permission input schema is registered");
    let tool_output = resolve_builtin_input_schema_ref(
        "schemas/builtin/operator_config_set_tool_permission.output.v1.json",
    )
    .expect("operator config tool-permission output schema is registered");

    assert_eq!(
        tool_input["properties"]["state"]["enum"],
        serde_json::json!(["default", "always_allow", "ask_each_time", "disabled"])
    );
    assert_eq!(
        tool_output["required"],
        serde_json::json!(["key", "capability_id", "state", "tenant_id", "user_id"])
    );
}

/// The schema's advisory `content.maxLength` and the port's authoritative
/// byte cap (`ironclaw_outbound::MODEL_DELIVERY_MAX_CONTENT_BYTES`) must
/// carry the same number: the schema is what the model sees, the port is
/// what enforces, and silent drift between them turns a schema-valid call
/// into an unexplained rejection.
#[test]
fn outbound_deliver_schema_content_bound_matches_the_port_byte_cap() {
    let input = resolve_builtin_input_schema_ref("schemas/builtin/outbound_deliver.input.v1.json")
        .expect("outbound_deliver input schema is registered");
    assert_eq!(
        input["properties"]["content"]["maxLength"],
        serde_json::json!(ironclaw_outbound::MODEL_DELIVERY_MAX_CONTENT_BYTES),
    );
}

#[test]
fn ironhub_schemas_require_explicit_catalog_completeness_metadata() {
    let input = resolve_builtin_input_schema_ref("schemas/builtin/ironhub_install.input.v1.json")
        .expect("IronHub install input schema is registered");
    let install_output =
        resolve_builtin_input_schema_ref("schemas/builtin/ironhub_install.output.v1.json")
            .expect("IronHub install output schema is registered");
    let search_output =
        resolve_builtin_input_schema_ref("schemas/builtin/ironhub_search.output.v1.json")
            .expect("IronHub search output schema is registered");

    assert!(input["properties"].get("acknowledge_unverified").is_none());
    assert!(
        input["properties"].get("private_manifest_url").is_none(),
        "model-visible IronHub install must not choose a private manifest source"
    );
    assert_eq!(input["additionalProperties"], false);
    assert_eq!(
        install_output["properties"]["phase"]["enum"],
        serde_json::json!(["discovered", "installed"])
    );
    assert_eq!(
        search_output["required"],
        serde_json::json!([
            "phase",
            "total_entries",
            "returned_entries",
            "catalog_total",
            "truncated",
            "entries"
        ])
    );
    assert_eq!(
        search_output["properties"]["total_entries"]["type"],
        "integer"
    );
    assert_eq!(
        search_output["properties"]["returned_entries"]["type"],
        "integer"
    );
    assert_eq!(
        search_output["properties"]["catalog_total"]["type"],
        "integer"
    );
    assert_eq!(search_output["properties"]["truncated"]["type"], "boolean");
    assert_eq!(search_output["additionalProperties"], false);
}

#[test]
fn hosted_mcp_registration_schema_requires_explicit_non_auto_auth() {
    let input = resolve_builtin_input_schema_ref(
        "schemas/builtin/extension_register_hosted_mcp.input.v1.json",
    )
    .expect("hosted MCP registration input schema is registered");

    assert_eq!(
        input["required"],
        serde_json::json!(["desired_id", "desired_name", "endpoint", "auth_type"])
    );
    assert_eq!(
        input["properties"]["auth_type"]["enum"],
        serde_json::json!(["no_auth", "bearer", "oauth"])
    );
    assert_eq!(input["additionalProperties"], false);
}

#[test]
fn reply_attachment_output_schema_exposes_only_opaque_identity_and_safe_metadata() {
    let output = resolve_builtin_input_schema_ref(
        "schemas/builtin/attach_workspace_file_to_reply.output.v1.json",
    )
    .expect("reply attachment output schema is registered");

    assert!(output["properties"].get("path").is_none());
    assert_eq!(
        output["properties"]["attachment_ref"]["pattern"],
        "^att_[0-9a-f]{64}$"
    );
    assert_eq!(
        output["required"],
        serde_json::json!([
            "attached",
            "attachment_ref",
            "filename",
            "mime_type",
            "size_bytes"
        ])
    );
    assert_eq!(output["additionalProperties"], false);
}

#[test]
fn skill_management_mutation_schemas_are_registered() {
    for reference in [
        "schemas/builtin/skill_update.input.v1.json",
        "schemas/builtin/skill_update.output.v1.json",
        "schemas/builtin/skill_auto_activate_set.input.v1.json",
        "schemas/builtin/skill_auto_activate_set.output.v1.json",
        "schemas/builtin/skill_auto_activate_learned_set.input.v1.json",
        "schemas/builtin/skill_auto_activate_learned_set.output.v1.json",
    ] {
        assert!(
            resolve_builtin_input_schema_ref(reference).is_some(),
            "{reference} should be registered"
        );
    }
}
