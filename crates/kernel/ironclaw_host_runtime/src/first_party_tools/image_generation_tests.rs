use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_filesystem::{CasExpectation, Entry, InMemoryBackend, RootFilesystem};
use ironclaw_host_api::{
    dispatch::RuntimeDispatchErrorKind,
    ids::{CapabilityId, RunId},
    image_generation::{
        GeneratedImage, ImageGenerationError, ImageGenerationOutput, ImageGenerationRequest,
        ImageGenerator, MAX_IMAGE_BYTES,
    },
    mount::{MountGrant, MountPermissions, MountView},
    path::{MountAlias, VirtualPath},
    resource::ResourceScope,
};
use ironclaw_outbound::{OutboundStateStore, ReplyAttachmentIntentPort};
use serde_json::{Value, json};

use super::{GENERATE_IMAGE_CAPABILITY_ID, GenerateImageHandler, safe_stem};
use crate::{
    FirstPartyCapabilityError, FirstPartyCapabilityHandler, FirstPartyCapabilityRequest,
    HostProcessPort, InvocationServices,
};

const WORKSPACE_TARGET: &str = "/projects/image-generation-tests";
const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];

/// A backend that records every request and answers with a fixed result.
struct StubGenerator {
    answer: Result<ImageGenerationOutput, ImageGenerationError>,
    requests: Mutex<Vec<ImageGenerationRequest>>,
}

#[async_trait]
impl ImageGenerator for StubGenerator {
    async fn generate(
        &self,
        request: ImageGenerationRequest,
    ) -> Result<ImageGenerationOutput, ImageGenerationError> {
        self.requests.lock().expect("requests lock").push(request);
        self.answer.clone()
    }
}

fn one_image(
    filename: &str,
    bytes: Vec<u8>,
) -> Result<ImageGenerationOutput, ImageGenerationError> {
    Ok(ImageGenerationOutput {
        images: vec![GeneratedImage {
            filename: filename.to_string(),
            bytes,
        }],
        summary: "A red fox at dusk.".to_string(),
    })
}

struct Harness {
    root: Arc<InMemoryBackend>,
    store: Arc<OutboundStateStore<InMemoryBackend>>,
    generator: Arc<StubGenerator>,
    handler: GenerateImageHandler,
    run_id: RunId,
}

impl Harness {
    fn new(answer: Result<ImageGenerationOutput, ImageGenerationError>) -> Self {
        let store =
            Arc::new(ironclaw_outbound::test_support::in_memory_backed_outbound_state_store());
        let generator = Arc::new(StubGenerator {
            answer,
            requests: Mutex::new(Vec::new()),
        });
        let intent_port: Arc<dyn ReplyAttachmentIntentPort> = store.clone();
        Self {
            root: Arc::new(InMemoryBackend::new()),
            store,
            handler: GenerateImageHandler {
                generator: generator.clone(),
                intent_port,
            },
            generator,
            run_id: RunId::new(),
        }
    }

    async fn call(&self, input: Value) -> Result<Value, FirstPartyCapabilityError> {
        self.call_with(Some(self.run_id), Some(workspace_mount()), input)
            .await
    }

    async fn call_with(
        &self,
        run_id: Option<RunId>,
        mounts: Option<MountView>,
        input: Value,
    ) -> Result<Value, FirstPartyCapabilityError> {
        let mut request = FirstPartyCapabilityRequest::request_for_test(
            CapabilityId::new(GENERATE_IMAGE_CAPABILITY_ID).expect("capability id"),
            ResourceScope::system(),
            input,
            None,
        );
        request.run_id = run_id;
        request.mounts = mounts;
        request.services = InvocationServices {
            filesystem: self.root.clone(),
            runtime_http_egress: None,
            tool_call_http_egress: None,
            runtime_secret_material_stager: None,
            process: Arc::new(HostProcessPort::new()),
            secret_store: None,
            audit_sink: None,
            unsafe_raw_diagnostics_allowed: false,
            post_edit_check: None,
        };
        self.handler
            .dispatch(request)
            .await
            .map(|result| result.output)
    }

    async fn seed(&self, name: &str, bytes: Vec<u8>) {
        self.root
            .put(&target(name), Entry::bytes(bytes), CasExpectation::Absent)
            .await
            .expect("seed workspace file");
    }

    async fn stored(&self, name: &str) -> Option<Vec<u8>> {
        self.root
            .get(&target(name))
            .await
            .expect("read workspace file")
            .map(|versioned| versioned.entry.body)
    }

    fn requests(&self) -> Vec<ImageGenerationRequest> {
        self.generator
            .requests
            .lock()
            .expect("requests lock")
            .clone()
    }
}

fn target(name: &str) -> VirtualPath {
    VirtualPath::new(format!("{WORKSPACE_TARGET}/{name}")).expect("file target")
}

fn workspace_mount() -> MountView {
    MountView::new(vec![MountGrant::new(
        MountAlias::new("/workspace").expect("workspace alias"),
        VirtualPath::new(WORKSPACE_TARGET).expect("workspace target"),
        MountPermissions::read_write(),
    )])
    .expect("workspace mount")
}

#[tokio::test]
async fn generate_image_lands_in_the_workspace_and_attaches_to_the_reply() {
    let harness = Harness::new(one_image("../Fox picture.jpeg", PNG.to_vec()));
    let output = harness
        .call(json!({"prompt": "  a red fox  ", "aspect_ratio": "16:9", "filename": "fox"}))
        .await
        .expect("image generated");

    // The name is sanitized and the type follows the bytes, not the name.
    let image = &output["images"][0];
    assert_eq!(image["path"], "/workspace/generated-images/Fox-picture.png");
    assert_eq!(image["filename"], "Fox-picture.png");
    assert_eq!(image["mime_type"], "image/png");
    assert_eq!(image["size_bytes"], 12);
    assert_eq!(image["attached"], true);
    assert!(
        image["attachment_ref"]
            .as_str()
            .is_some_and(|handle| handle.starts_with("att_"))
    );
    assert_eq!(output["summary"], "A red fox at dusk.");
    assert_eq!(
        harness.stored("generated-images/Fox-picture.png").await,
        Some(PNG.to_vec())
    );

    let requests = harness.requests();
    assert_eq!(requests[0].prompt, "a red fox");
    assert_eq!(requests[0].aspect_ratio.as_deref(), Some("16:9"));
    assert_eq!(requests[0].filename.as_deref(), Some("fox"));

    // A second image of the same name never overwrites the first.
    let again = harness
        .call(json!({"prompt": "a red fox"}))
        .await
        .expect("second image generated");
    assert_eq!(
        again["images"][0]["path"],
        "/workspace/generated-images/Fox-picture-2.png"
    );
    assert_eq!(
        harness.stored("generated-images/Fox-picture.png").await,
        Some(PNG.to_vec())
    );

    let intents = harness
        .store
        .seal(&ResourceScope::system(), &harness.run_id)
        .await
        .expect("seal registered intents");
    assert_eq!(intents.len(), 2);
    assert_eq!(
        intents[0].path.as_str(),
        "/workspace/generated-images/Fox-picture.png"
    );
    assert_eq!(intents[0].mime_type, "image/png");
    assert_eq!(intents[0].size_bytes, 12);
}

#[tokio::test]
async fn generate_image_reads_reference_images_through_the_scoped_workspace() {
    let harness = Harness::new(one_image("edit.png", PNG.to_vec()));
    harness.seed("photos/source.png", PNG.to_vec()).await;
    harness.seed("notes.txt", b"not an image".to_vec()).await;
    // A file outside the workspace mount, which no workspace path reaches.
    harness
        .root
        .put(
            &VirtualPath::new("/projects/other-tenant/secret.png").expect("outside target"),
            Entry::bytes(PNG.to_vec()),
            CasExpectation::Absent,
        )
        .await
        .expect("seed outside file");

    harness
        .call(json!({
            "prompt": "make it snow",
            "reference_images": ["/workspace/photos/source.png"]
        }))
        .await
        .expect("edit generated");
    let requests = harness.requests();
    assert_eq!(requests[0].reference_images.len(), 1);
    assert_eq!(requests[0].reference_images[0].bytes, PNG);
    assert_eq!(requests[0].reference_images[0].mime_type, "image/png");

    for refused in [
        "/workspace/../other-tenant/secret.png",
        "/projects/other-tenant/secret.png",
        "/workspace/missing.png",
        "/workspace/notes.txt",
        "/workspace/photos",
        "/workspace/",
    ] {
        let error = harness
            .call(json!({"prompt": "make it snow", "reference_images": [refused]}))
            .await
            .expect_err(refused);
        assert_eq!(
            error.kind(),
            Some(RuntimeDispatchErrorKind::InputEncode),
            "{refused}"
        );
    }
    // No refused reference reached the backend.
    assert_eq!(harness.requests().len(), 1);
}

#[tokio::test]
async fn generate_image_rejects_invalid_and_oversized_backend_output() {
    for (name, answer) in [
        ("not an image", one_image("fox.png", b"<html>".to_vec())),
        ("empty", one_image("fox.png", Vec::new())),
        (
            "oversized",
            one_image("fox.png", {
                let mut bytes = vec![0; MAX_IMAGE_BYTES + 1];
                bytes[..PNG.len()].copy_from_slice(PNG);
                bytes
            }),
        ),
        (
            "no image",
            Ok(ImageGenerationOutput {
                images: Vec::new(),
                summary: String::new(),
            }),
        ),
        (
            "one bad of two",
            Ok(ImageGenerationOutput {
                images: vec![
                    GeneratedImage {
                        filename: "good.png".into(),
                        bytes: PNG.to_vec(),
                    },
                    GeneratedImage {
                        filename: "bad.png".into(),
                        bytes: b"GIF89a".to_vec(),
                    },
                ],
                summary: String::new(),
            }),
        ),
    ] {
        let harness = Harness::new(answer);
        let error = harness
            .call(json!({"prompt": "a red fox"}))
            .await
            .expect_err(name);
        assert_eq!(
            error.kind(),
            Some(RuntimeDispatchErrorKind::OperationFailed),
            "{name}"
        );
        // Nothing landed and nothing was attached.
        assert_eq!(harness.stored("generated-images/fox.png").await, None);
        assert_eq!(harness.stored("generated-images/good.png").await, None);
        let intents = harness
            .store
            .seal(&ResourceScope::system(), &harness.run_id)
            .await
            .expect("seal");
        assert!(intents.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn generate_image_reports_backend_failures_with_their_safe_message() {
    for (error, expected) in [
        (ImageGenerationError::Unavailable, "not available"),
        (ImageGenerationError::UsageLimited, "quota is reached"),
        (ImageGenerationError::SignInRequired, "needs sign-in"),
        (ImageGenerationError::Timeout, "timed out"),
    ] {
        let harness = Harness::new(Err(error));
        let failure = harness
            .call(json!({"prompt": "a red fox"}))
            .await
            .expect_err(expected);
        assert_eq!(
            failure.kind(),
            Some(RuntimeDispatchErrorKind::OperationFailed)
        );
        assert!(
            failure
                .safe_summary()
                .is_some_and(|summary| summary.contains(expected)),
            "{expected}: {:?}",
            failure.safe_summary()
        );
    }

    let harness = Harness::new(Err(ImageGenerationError::InvalidRequest {
        field: "aspect_ratio",
        reason: "must be one of 1:1, 16:9",
    }));
    let failure = harness
        .call(json!({"prompt": "a red fox", "aspect_ratio": "5:1"}))
        .await
        .expect_err("invalid aspect ratio");
    assert_eq!(failure.kind(), Some(RuntimeDispatchErrorKind::InputEncode));
}

#[tokio::test]
async fn generate_image_checks_its_input_before_calling_the_backend() {
    let harness = Harness::new(one_image("fox.png", PNG.to_vec()));
    for input in [
        json!({"prompt": "   "}),
        json!({"prompt": "x".repeat(4_001)}),
        json!({"prompt": "a fox", "output_dir": "/etc"}),
        json!({"prompt": "a fox", "reference_images": vec!["/workspace/a.png"; 5]}),
    ] {
        let error = harness.call(input.clone()).await.expect_err("bad input");
        assert_eq!(
            error.kind(),
            Some(RuntimeDispatchErrorKind::InputEncode),
            "{input}"
        );
    }
    let no_run = harness
        .call_with(None, Some(workspace_mount()), json!({"prompt": "a fox"}))
        .await
        .expect_err("missing run");
    assert_eq!(
        no_run.kind(),
        Some(RuntimeDispatchErrorKind::OperationFailed)
    );
    let no_mounts = harness
        .call_with(Some(RunId::new()), None, json!({"prompt": "a fox"}))
        .await
        .expect_err("missing mounts");
    assert_eq!(
        no_mounts.kind(),
        Some(RuntimeDispatchErrorKind::FilesystemDenied)
    );
    assert_eq!(harness.requests().len(), 0);
}

#[tokio::test]
async fn generate_image_keeps_the_file_when_the_reply_cannot_carry_it() {
    let harness = Harness::new(one_image("late.png", PNG.to_vec()));
    harness
        .store
        .seal(&ResourceScope::system(), &harness.run_id)
        .await
        .expect("seal run before the call");
    let output = harness
        .call(json!({"prompt": "a red fox"}))
        .await
        .expect("image generated");
    let image = &output["images"][0];
    assert_eq!(image["attached"], false);
    assert!(image.get("attachment_ref").is_none());
    assert!(image["attachment_note"].is_string());
    assert_eq!(
        harness.stored("generated-images/late.png").await,
        Some(PNG.to_vec())
    );
}

#[test]
fn stems_are_plain_bounded_names() {
    assert_eq!(safe_stem("fox.png"), "fox");
    assert_eq!(safe_stem("../../etc/passwd"), "passwd");
    assert_eq!(safe_stem("a b\u{e9}c.tar.gz"), "a-b-c-tar");
    assert_eq!(safe_stem(".."), "image");
    assert_eq!(safe_stem(""), "image");
    assert_eq!(safe_stem(&"x".repeat(200)).chars().count(), 80);
}
