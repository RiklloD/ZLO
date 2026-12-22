//! Capability-surface authority disclosure.

use std::sync::Arc;

use ironclaw_host_api::{
    ids::CapabilityId,
    mount::MountView,
    path::PROJECT_ALIAS,
    resolution::{Resolution, ResolutionBatch},
};
use ironclaw_host_runtime::{
    APPLY_PATCH_CAPABILITY_ID, GLOB_CAPABILITY_ID, GREP_CAPABILITY_ID, LIST_DIR_CAPABILITY_ID,
    READ_FILE_CAPABILITY_ID, SHELL_CAPABILITY_ID, WRITE_FILE_CAPABILITY_ID,
};
use ironclaw_loop_contracts::{
    AgentLoopHostError, CapabilityCallCandidate, CapabilityDescriptorView, LoopCapabilityPort,
    LoopRequest, LoopRequestBatch, ProviderToolCall, ProviderToolCallCapabilityIds,
    ProviderToolDefinition, RegisterProviderToolCallRequest, VisibleCapabilityRequest,
    VisibleCapabilitySurface,
};

pub fn wrap_surface_disclosure(
    inner: Arc<dyn LoopCapabilityPort>,
    workspace_mounts: &MountView,
) -> Arc<dyn LoopCapabilityPort> {
    let disclosure = HostSurfaceDisclosure::from_workspace_mounts(workspace_mounts);
    if !disclosure.enabled() {
        return inner;
    }
    Arc::new(HostSurfaceDisclosurePort { inner, disclosure })
}

struct HostSurfaceDisclosurePort {
    inner: Arc<dyn LoopCapabilityPort>,
    disclosure: HostSurfaceDisclosure,
}

#[async_trait::async_trait]
impl LoopCapabilityPort for HostSurfaceDisclosurePort {
    fn requires_ordered_batch_invocation(&self, invocations: &[LoopRequest]) -> bool {
        self.inner.requires_ordered_batch_invocation(invocations)
    }

    fn tool_definitions(&self) -> Result<Vec<ProviderToolDefinition>, AgentLoopHostError> {
        let mut definitions = self.inner.tool_definitions()?;
        for definition in &mut definitions {
            self.disclosure.apply_to_tool_definition(definition);
        }
        Ok(definitions)
    }

    fn provider_tool_call_capability_ids(
        &self,
        tool_call: &ProviderToolCall,
    ) -> Result<ProviderToolCallCapabilityIds, AgentLoopHostError> {
        self.inner.provider_tool_call_capability_ids(tool_call)
    }

    fn validate_provider_tool_call(
        &self,
        tool_call: &ProviderToolCall,
    ) -> Result<(), AgentLoopHostError> {
        self.inner.validate_provider_tool_call(tool_call)
    }

    async fn register_provider_tool_call(
        &self,
        request: RegisterProviderToolCallRequest,
    ) -> Result<CapabilityCallCandidate, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.inner.register_provider_tool_call(request)).await
    }

    async fn visible_capabilities(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        let mut surface = Box::pin(self.inner.visible_capabilities(request)).await?;
        for descriptor in &mut surface.descriptors {
            self.disclosure.apply_to_descriptor(descriptor);
        }
        Ok(surface)
    }

    async fn invoke_capability(
        &self,
        request: LoopRequest,
    ) -> Result<Resolution, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.inner.invoke_capability(request)).await
    }

    async fn invoke_capability_batch(
        &self,
        request: LoopRequestBatch,
    ) -> Result<ResolutionBatch, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.inner.invoke_capability_batch(request)).await
    }
}

struct HostSurfaceDisclosure {
    scoped_roots_note: Option<String>,
    shell_note: &'static str,
}

impl HostSurfaceDisclosure {
    fn from_workspace_mounts(workspace_mounts: &MountView) -> Self {
        let aliases = model_visible_workspace_aliases(workspace_mounts);
        let project = aliases.contains(&PROJECT_ALIAS);
        Self {
            scoped_roots_note: if project {
                Some(PROJECT_ROOTS_NOTE.to_string())
            } else {
                confirmed_host_roots_note(&aliases)
            },
            shell_note: if project {
                PROJECT_SHELL_NOTE
            } else {
                LOCAL_HOST_SHELL_NOTE
            },
        }
    }

    fn enabled(&self) -> bool {
        self.scoped_roots_note.is_some()
    }

    fn apply_to_descriptor(&self, descriptor: &mut CapabilityDescriptorView) {
        self.apply_to_surface_fields(
            &descriptor.capability_id,
            &mut descriptor.safe_description,
            &mut descriptor.parameters_schema,
        );
    }

    fn apply_to_tool_definition(&self, definition: &mut ProviderToolDefinition) {
        self.apply_to_surface_fields(
            &definition.capability_id,
            &mut definition.description,
            &mut definition.parameters,
        );
    }

    fn apply_to_surface_fields(
        &self,
        capability_id: &CapabilityId,
        description: &mut String,
        parameters_schema: &mut serde_json::Value,
    ) {
        if capability_id.as_str() == SHELL_CAPABILITY_ID {
            append_description_note(description, self.shell_note);
            return;
        }
        if !scoped_path_capability(capability_id.as_str()) {
            return;
        }
        let Some(note) = self.scoped_roots_note.as_deref() else {
            return;
        };
        append_description_note(description, note);
        append_path_schema_note(parameters_schema, note);
    }
}

const LOCAL_HOST_SHELL_NOTE: &str = "Runs on the local host with configured host process and network access. Local-host shell command paths may use /workspace and /host aliases when those roots are configured; they are translated to the confirmed local workspace and host-home paths before execution.";

/// The same for a conversation that works in a folder of the person's.
const PROJECT_SHELL_NOTE: &str = "Runs on the person's computer. A command starts in /project, the folder this conversation works in, unless workdir says otherwise; /project and /workspace work in commands too.";
const PROJECT_ROOTS_NOTE: &str = "/project is the folder this conversation works in: the person's own files, and their project if it is one. /workspace is your scratch space, and holds what you were sent. Begin a path with one of the two.";

fn scoped_path_capability(capability_id: &str) -> bool {
    matches!(
        capability_id,
        READ_FILE_CAPABILITY_ID
            | WRITE_FILE_CAPABILITY_ID
            | LIST_DIR_CAPABILITY_ID
            | GLOB_CAPABILITY_ID
            | GREP_CAPABILITY_ID
            | APPLY_PATCH_CAPABILITY_ID
    )
}

fn model_visible_workspace_aliases(workspace_mounts: &MountView) -> Vec<&str> {
    let mut aliases = Vec::new();
    for mount in &workspace_mounts.mounts {
        let alias = mount.alias.as_str();
        let shown = matches!(alias, "/workspace" | "/host" | PROJECT_ALIAS);
        if shown && !aliases.contains(&alias) {
            aliases.push(alias);
        }
    }
    aliases
}

fn confirmed_host_roots_note(aliases: &[&str]) -> Option<String> {
    if !aliases.contains(&"/host") {
        return None;
    }
    let roots = aliases.join(", ");
    let mut note = format!("Available scoped roots: {roots}.");
    note.push_str(" /host is the confirmed host home mount; prefer /host over raw home paths.");
    note.push_str(" In local-host shell, the same roots are available as command path aliases.");
    Some(note)
}

fn append_description_note(description: &mut String, note: &str) {
    if description.contains(note) {
        return;
    }
    if !description.ends_with('.') {
        description.push('.');
    }
    description.push(' ');
    description.push_str(note);
}

fn append_path_schema_note(schema: &mut serde_json::Value, note: &str) {
    let Some(path) = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
        .and_then(|properties| properties.get_mut("path"))
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    let Some(description) = path
        .get("description")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
    else {
        return;
    };
    if description.contains(note) {
        return;
    }
    path.insert(
        "description".to_string(),
        serde_json::Value::String(format!("{description} {note}")),
    );
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ironclaw_host_api::{
        mount::{MountGrant, MountPermissions, MountView},
        path::{MountAlias, VirtualPath},
    };

    use super::*;

    #[test]
    fn disclosure_is_disabled_without_confirmed_host_mount() {
        let workspace_mounts = workspace_mount_view(&[]).expect("workspace mounts build");

        let disclosure = HostSurfaceDisclosure::from_workspace_mounts(&workspace_mounts);

        assert!(disclosure.scoped_roots_note.is_none());
    }

    /// An agent is told where the person's project is, and that its commands
    /// start there, wherever a tool takes a path.
    #[test]
    fn a_project_folder_is_named_where_a_path_is_taken() {
        let mut view = workspace_mount_view(&[]).expect("workspace mounts build");
        view.mounts.push(MountGrant::new(
            MountAlias::new(PROJECT_ALIAS).expect("alias"),
            VirtualPath::new("/projects/folders/a1").expect("target"),
            MountPermissions::read_write(),
        ));
        let disclosure = HostSurfaceDisclosure::from_workspace_mounts(&view);
        let note = |id: &str| {
            let mut description = "Does it.".to_string();
            let mut schema = serde_json::json!({"properties": {"path": {"description": "Where."}}});
            let id = CapabilityId::new(id).expect("capability");
            disclosure.apply_to_surface_fields(&id, &mut description, &mut schema);
            (
                description,
                schema["properties"]["path"]["description"].to_string(),
            )
        };
        let (read, path) = note(READ_FILE_CAPABILITY_ID);
        assert!(read.contains("/project is the folder this conversation works in"));
        assert!(path.contains("Begin a path with one of the two."));
        let (shell, _) = note(SHELL_CAPABILITY_ID);
        assert!(shell.contains("starts in /project"), "{shell}");
        assert!(!read.contains("/projects/folders") && !shell.contains("/projects/folders"));
    }

    #[test]
    fn disclosure_redacts_raw_host_home_aliases() {
        let workspace_mounts =
            workspace_mount_view(&[Path::new("/Users/alice")]).expect("workspace mounts build");

        let disclosure = HostSurfaceDisclosure::from_workspace_mounts(&workspace_mounts);
        let note = disclosure
            .scoped_roots_note
            .expect("confirmed host mount is disclosed");

        assert!(note.contains("/workspace, /host"));
        assert!(!note.contains("/Users/alice"));
    }

    fn workspace_mount_view(host_home_aliases: &[&Path]) -> Result<MountView, String> {
        let mut mounts = vec![mount("/workspace", "/projects/workspace")?];
        if !host_home_aliases.is_empty() {
            mounts.push(mount("/host", "/projects/host")?);
            for alias in host_home_aliases {
                let alias = alias
                    .to_str()
                    .ok_or_else(|| "host alias must be UTF-8".to_string())?;
                mounts.push(mount(alias, "/projects/host")?);
            }
        }
        MountView::new(mounts).map_err(|error| error.to_string())
    }

    fn mount(alias: &str, target: &str) -> Result<MountGrant, String> {
        Ok(MountGrant::new(
            MountAlias::new(alias).map_err(|error| error.to_string())?,
            VirtualPath::new(target).map_err(|error| error.to_string())?,
            MountPermissions::read_write(),
        ))
    }
}
