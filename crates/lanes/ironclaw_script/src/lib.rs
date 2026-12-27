//! The script lane: compiles a short Blood program, runs it in a closed box
//! and hands every effect it asks for to its [`ScriptHost`].
//!
//! The lane decides nothing. What a script may use was fixed when the call
//! that carries it was approved, and the host checks every call against it.
//! See `README.md` for the parts and
//! `ironclaw_host_api::script` for the contract.

#![deny(clippy::let_underscore_must_use)]

mod cache;
mod calls;
mod compile;
mod http;
mod process;
mod report;
mod sandbox;
mod scan;
mod sdk;
mod spawn;
mod toolchain;
mod wrap;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::script::{
    MAX_SCRIPT_INPUT_BYTES, MAX_SCRIPT_TIMEOUT, ScriptBuild, ScriptError, ScriptHost,
    ScriptOutcome, ScriptRequest, ScriptRunner,
};
use tokio::sync::Semaphore;

pub use http::HttpScriptOps;

/// Programs that run at the same time; the next one waits.
const PROGRAMS_AT_ONCE: usize = 8;

/// Compiles and runs scripts on this computer.
pub struct BloodScriptRunner {
    compiler: compile::Compiler,
    sandbox: sandbox::Sandbox,
    running: Semaphore,
    /// Where the empty folders the programs run in are made.
    folders: PathBuf,
}

impl BloodScriptRunner {
    /// `cache_dir` is the runner's own: it holds finished programs and the
    /// compiler's stores, and may be deleted while ZLO is not running. It has
    /// to be on a disk, not in memory. Nothing is touched before the first
    /// script.
    pub fn for_host(cache_dir: PathBuf) -> Self {
        // The compiler works in folders of its own and wants whole paths.
        let cache = std::path::absolute(&cache_dir).unwrap_or(cache_dir);
        Self {
            folders: cache.join("run"),
            compiler: compile::Compiler::new(cache),
            sandbox: sandbox::Sandbox::for_host(),
            running: Semaphore::new(PROGRAMS_AT_ONCE),
        }
    }

    /// Compile a program that does nothing, once per SDK version, so that the
    /// first real script finds a warm store. Meant for the background: what
    /// goes wrong is told again by the first script.
    pub async fn warm(&self) {
        let prepared = match wrap::prepare(sdk::PLACEHOLDER) {
            Ok(prepared) => prepared,
            Err(error) => {
                tracing::debug!(%error, "the placeholder script was refused");
                return;
            }
        };
        // One for each slot, as each kind has its own.
        for build in [ScriptBuild::Once, ScriptBuild::Kept] {
            if let Err(error) = self.compiler.compile(&prepared, build).await {
                tracing::debug!(%error, ?build, "scripts were not warmed up");
                return;
            }
        }
    }
}

#[async_trait]
impl ScriptRunner for BloodScriptRunner {
    async fn ready(&self) -> Result<(), ScriptError> {
        self.compiler.ready().await
    }

    async fn check(&self, source: &str, build: ScriptBuild) -> Result<(), ScriptError> {
        let prepared = wrap::prepare(source)?;
        self.compiler.compile(&prepared, build).await.map(|_| ())
    }

    async fn run(
        &self,
        request: ScriptRequest,
        host: Arc<dyn ScriptHost>,
    ) -> Result<ScriptOutcome, ScriptError> {
        let prepared = wrap::prepare(&request.source)?;
        let input_bytes = request.input.to_string().len();
        if input_bytes > MAX_SCRIPT_INPUT_BYTES {
            return Err(ScriptError::Invalid {
                reason: format!(
                    "the input has {input_bytes} bytes; {MAX_SCRIPT_INPUT_BYTES} is the most"
                ),
            });
        }
        let compiled = self.compiler.compile(&prepared, request.build).await?;
        let _place = self
            .running
            .acquire()
            .await
            .map_err(|error| cache::internal("waiting for a place to run", &error))?;
        process::run(
            process::Run {
                program: &compiled.program,
                folders: &self.folders,
                input: &request.input,
                timeout: request
                    .timeout
                    .clamp(Duration::from_millis(1), MAX_SCRIPT_TIMEOUT),
                lines: &prepared.lines,
                compile_ms: compiled.compile_ms,
            },
            &self.sandbox,
            host,
        )
        .await
    }

    fn guide(&self, topic: Option<&str>) -> Result<&'static str, String> {
        sdk::guide(topic)
    }
}
