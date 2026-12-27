//! Compiles scripts, and keeps the finished programs.
//!
//! Speed is the point. A script that was compiled before starts at once,
//! without a compiler; any other is built in one of two slots whose store is
//! warm, so that only the script itself is new to the compiler.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ironclaw_host_api::script::{ScriptBuild, ScriptError};
use ironclaw_host_os::program::file_name;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::cache::{SlotFolder, blocking, internal, prune_programs, use_program};
use crate::report;
use crate::sdk;
use crate::toolchain::{Toolchain, ToolchainFinder};
use crate::wrap::Prepared;

const SLOTS: usize = 2;
const COMPILE_TIMEOUT: Duration = Duration::from_secs(120);
/// Most a compiler may say that is kept; the rest is read and let go.
const MAX_COMPILER_OUTPUT: usize = 1024 * 1024;
const SLOT_POLL: Duration = Duration::from_millis(100);

/// A finished program.
#[derive(Debug, Clone)]
pub(crate) struct Compiled {
    pub(crate) program: PathBuf,
    /// Zero when it was compiled before.
    pub(crate) compile_ms: u64,
}

pub(crate) struct Compiler {
    cache: PathBuf,
    toolchain: ToolchainFinder,
    permits: Arc<Semaphore>,
    /// Slots nobody in this process builds in.
    free: Arc<Mutex<Vec<usize>>>,
    /// One lock for each program being built, so that the same script asked
    /// for twice is compiled once.
    building: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// A slot of this process, given back on drop. File work that runs on while
/// its caller is gone holds the slot too, so nobody else builds under it.
struct Slot {
    index: usize,
    free: Arc<Mutex<Vec<usize>>>,
    folder: SlotFolder,
    _lock: File,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(self.index);
    }
}

/// Forgets a program's lock once nobody waits for it.
struct Building<'a> {
    compiler: &'a Compiler,
    key: &'a str,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for Building<'_> {
    fn drop(&mut self) {
        let mut building = self
            .compiler
            .building
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        drop(std::mem::take(&mut self.lock));
        // Only the map's own is left: nobody else has it.
        if building
            .get(self.key)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            building.remove(self.key);
        }
    }
}

impl Compiler {
    pub(crate) fn new(cache: PathBuf) -> Self {
        Self {
            cache,
            toolchain: ToolchainFinder::default(),
            permits: Arc::new(Semaphore::new(SLOTS)),
            free: Arc::new(Mutex::new((0..SLOTS).collect())),
            building: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) async fn ready(&self) -> Result<(), ScriptError> {
        self.toolchain.get().await.map(|_| ())
    }

    pub(crate) async fn compile(
        &self,
        prepared: &Prepared,
        build: ScriptBuild,
    ) -> Result<Compiled, ScriptError> {
        let toolchain = self.toolchain.get().await?;
        let key = key(&toolchain, build, &prepared.text);
        let program = self.cache.join("programs").join(file_name(&key));
        if self.cached(&program).await? {
            return Ok(Compiled {
                program,
                compile_ms: 0,
            });
        }
        let building = self.building(&key);
        let _only = building.lock.lock().await;
        // Somebody else may have built it while we waited.
        if self.cached(&program).await? {
            return Ok(Compiled {
                program,
                compile_ms: 0,
            });
        }
        let slot = Arc::new(self.slot(build).await?);
        let started = Instant::now();
        self.build(&slot, &toolchain, prepared, build, &program)
            .await?;
        let compile_ms = millis(started.elapsed()).max(1);
        drop(slot);
        let folder = self.cache.join("programs");
        if let Err(error) =
            blocking("tidying up old programs", move || prune_programs(&folder)).await
        {
            // The program is there; the next build tidies up again.
            tracing::debug!(%error, "old script programs were not pruned");
        }
        tracing::debug!(compile_ms, ?build, "script compiled");
        Ok(Compiled {
            program,
            compile_ms,
        })
    }

    async fn cached(&self, program: &Path) -> Result<bool, ScriptError> {
        let program = program.to_path_buf();
        blocking("looking for the compiled script", move || {
            use_program(&program)
        })
        .await
    }

    fn building<'a>(&'a self, key: &'a str) -> Building<'a> {
        let lock = self
            .building
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_string())
            .or_default()
            .clone();
        Building {
            compiler: self,
            key,
            lock,
        }
    }

    /// Each kind of build has a slot it likes, whose store knows that kind.
    async fn slot(&self, build: ScriptBuild) -> Result<Slot, ScriptError> {
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|error| internal("waiting for the compiler", &error))?;
        let liked = match build {
            ScriptBuild::Once => 0,
            ScriptBuild::Kept => 1,
        };
        let index = {
            let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
            match free.iter().position(|index| *index == liked) {
                Some(position) => Some(free.swap_remove(position)),
                None => free.pop(),
            }
        }
        .ok_or_else(|| internal("waiting for the compiler", &"no build slot was free"))?;
        // From here on the slot goes back however this ends.
        let mut returned = ReturnSlot {
            index: Some(index),
            free: &self.free,
        };
        let folder = SlotFolder::new(&self.cache, index);
        let lock = loop {
            let folder = folder.clone();
            if let Some(lock) =
                blocking("preparing the build folder", move || folder.try_lock()).await?
            {
                break lock;
            }
            tokio::time::sleep(SLOT_POLL).await;
        };
        returned.index = None;
        Ok(Slot {
            index,
            free: Arc::clone(&self.free),
            folder,
            _lock: lock,
            _permit: permit,
        })
    }

    async fn build(
        &self,
        slot: &Arc<Slot>,
        toolchain: &Toolchain,
        prepared: &Prepared,
        build: ScriptBuild,
        program: &Path,
    ) -> Result<(), ScriptError> {
        let stamp = format!("{} {}", sdk::digest(), toolchain.version);
        let mut again = true;
        loop {
            let (held, stamp, text) = (Arc::clone(slot), stamp.clone(), prepared.text.clone());
            blocking("preparing the build folder", move || {
                held.folder.prepare(&stamp, &text)
            })
            .await?;
            let output = self.run_compiler(&slot.folder, toolchain, build).await?;
            if output.success {
                let (held, program) = (Arc::clone(slot), program.to_path_buf());
                return blocking("keeping the compiled script", move || {
                    if let Some(folder) = program.parent() {
                        std::fs::create_dir_all(folder)?;
                    }
                    std::fs::rename(held.folder.output(), program)
                })
                .await;
            }
            let diagnostics = report::diagnostics(&output.text, &prepared.lines);
            if !diagnostics.is_empty() {
                return Err(ScriptError::DoesNotCompile { diagnostics });
            }
            tracing::debug!(output = %output.text, "the compiler failed without a diagnostic");
            let failure = failure(&output.text, prepared);
            if !again || matches!(failure, ScriptError::Unavailable { .. }) {
                return Err(failure);
            }
            // A build that was cut can leave a store nothing opens any more.
            again = false;
            let held = Arc::clone(slot);
            blocking("clearing the build folder", move || {
                held.folder.forget_store()
            })
            .await?;
        }
    }

    async fn run_compiler(
        &self,
        folder: &SlotFolder,
        toolchain: &Toolchain,
        build: ScriptBuild,
    ) -> Result<CompilerOutput, ScriptError> {
        let mut command = Command::new(&toolchain.blood);
        command
            .args(["build", sdk::ENTRY, "-o"])
            .arg(folder.output())
            .arg("--db")
            .arg(folder.store())
            // Not `--json`: that gives syntax errors in another shape than
            // the rest, and without the sentence that explains them.
            .args(["--format=compact", "--color", "never"])
            .current_dir(folder.work())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if build == ScriptBuild::Once {
            command.arg("--dev");
        }
        let own_cache = self.cache.join("blood");
        command
            .env_clear()
            .envs(ironclaw_host_os::program::system_env())
            .env("PATH", &toolchain.path)
            .env("XDG_CACHE_HOME", &own_cache)
            .env("BLOOD_CACHE_DIR", &own_cache)
            .env("BLOOD_CACHE_MAX_GB", "1")
            .env("BLOOD_TOOLCHAIN", "local")
            .env("BLOOD_OFFLINE", "1")
            // On disk: `/tmp` lives in memory on many computers.
            .env("TMPDIR", folder.tmp());
        // HOME and the runtime folder: a queueing wrapper needs them. The
        // others say which Clang and which SDK of Apple's to link with.
        for name in [
            "HOME",
            "XDG_RUNTIME_DIR",
            "BLOOD_CC",
            "SDKROOT",
            "DEVELOPER_DIR",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let (mut child, mut group) = crate::spawn::spawn(command)
            .await
            .map_err(|error| internal("starting the compiler", &error))?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let work = async {
            let (stdout, stderr, status) =
                tokio::join!(read_bounded(stdout), read_bounded(stderr), child.wait());
            status.map(|status| CompilerOutput {
                success: status.success(),
                text: format!("{stdout}\n{stderr}"),
            })
        };
        let result = tokio::time::timeout(COMPILE_TIMEOUT, work).await;
        group.kill();
        match result {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(error)) => Err(internal("running the compiler", &error)),
            Err(_elapsed) => Err(ScriptError::Internal {
                reason: format!(
                    "compiling took longer than {} seconds",
                    COMPILE_TIMEOUT.as_secs()
                ),
            }),
        }
    }
}

/// Gives a slot back that was taken and not yet made a [`Slot`].
struct ReturnSlot<'a> {
    index: Option<usize>,
    free: &'a Mutex<Vec<usize>>,
}

impl Drop for ReturnSlot<'_> {
    fn drop(&mut self) {
        if let Some(index) = self.index.take() {
            self.free
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(index);
        }
    }
}

struct CompilerOutput {
    success: bool,
    text: String,
}

/// Reads to the end, keeping the first [`MAX_COMPILER_OUTPUT`] bytes.
async fn read_bounded(from: Option<impl AsyncRead + Unpin>) -> String {
    let Some(mut from) = from else {
        return String::new();
    };
    let mut kept = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        match from.read(&mut chunk).await {
            Ok(0) => break,
            Ok(count) => {
                let room = MAX_COMPILER_OUTPUT.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..count.min(room)]); // safety: bytes
            }
            Err(error) => {
                tracing::debug!(%error, "the compiler's output broke off");
                break;
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// The compiler failed and said nothing about the script: it is the computer.
fn failure(output: &str, prepared: &Prepared) -> ScriptError {
    if output.contains("Blood requires Clang") || output.contains("was not found. Install") {
        return ScriptError::Unavailable {
            reason: "Blood needs Clang 16 or newer to link a script's program: install the `clang` package, or on a Mac run `xcode-select --install`".to_string(),
        };
    }
    let words = output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| report::clean(line, &prepared.lines))
        .unwrap_or_else(|| "it said nothing".to_string());
    ScriptError::Internal {
        reason: format!("the compiler failed: {words}"),
    }
}

fn key(toolchain: &Toolchain, build: ScriptBuild, text: &str) -> String {
    let kind = match build {
        ScriptBuild::Once => "once",
        ScriptBuild::Kept => "kept",
    };
    let mut hash = Sha256::new();
    for part in [sdk::digest(), toolchain.version.as_str(), kind, text] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
