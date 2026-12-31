//! Per-user engine selection, process isolation and cross-process activation.
mod device;
#[cfg(feature = "render")]
mod template_export;
#[cfg(feature = "render")]
pub use template_export::{TemplateCandidate, TemplateSave};
pub mod protocol;
use crate::{
    paths::{atomic_write, private_dir},
    AppPaths, WORKER_TIMEOUT_SECONDS,
};
use anyhow::{bail, ensure, Context, Result};
pub use device::DeviceCache;
use fs2::FileExt;
use protocol::{Envelope, Identity, Operation, Response, PROTOCOL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime},
};

pub const BINARY: &str = if cfg!(windows) {
    "labelize-studio-engine.exe"
} else {
    "labelize-studio-engine"
};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub identity: Identity,
    pub binary_sha256: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub active: Option<Installed>,
    pub previous: Option<Installed>,
    pub generation: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub identity: Identity,
    pub generation: u64,
    pub rollback_available: bool,
    pub recovery: Option<String>,
}
impl Status {
    /// Ignore queued asynchronous replies that predate the durable selection.
    pub fn is_current(&self, paths: &AppPaths) -> bool {
        match state(paths) {
            Ok(current) => current.generation == self.generation,
            Err(_) => self.recovery.is_some(),
        }
    }
}
pub fn root(paths: &AppPaths) -> PathBuf {
    paths.root.join("engines")
}
pub fn package_dir(paths: &AppPaths, identity: &Identity) -> PathBuf {
    root(paths).join(identity.package_id())
}
pub fn state(paths: &AppPaths) -> Result<State> {
    let file = root(paths).join("active.json");
    match fs::File::open(file) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(65537).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 65536, "Engine state is too large");
            Ok(serde_json::from_slice(&bytes)?)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e.into()),
    }
}
pub fn lock(paths: &AppPaths, name: &str) -> Result<fs::File> {
    private_dir(&root(paths))?;
    Ok(fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root(paths).join(name))?)
}
pub fn hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}
pub fn bundled_binary() -> Result<PathBuf> {
    bundled_binary_for(&std::env::current_exe()?)
}

fn bundled_binary_for(caller: &Path) -> Result<PathBuf> {
    let sibling = caller.with_file_name(BINARY);
    if sibling.is_file() {
        return Ok(sibling);
    }
    if let Some(profile) = cargo_test_profile(caller) {
        let binary = profile.join(BINARY);
        if binary.is_file() {
            return Ok(binary);
        }
    }
    bail!("Missing bundled Labelize engine; reinstall Studio")
}

fn cargo_test_profile(caller: &Path) -> Option<&Path> {
    let dir = caller.parent()?;
    if dir.ends_with("deps") {
        return dir.parent();
    }
    // Cargo 1.101 runs tests from build/<package>/<unit>/out/<name>-<unit>.
    // Match the complete layout. Never search ancestors for an engine or
    // let an environment variable redirect an installed application.
    let (_, hash) = caller.file_stem()?.to_str()?.rsplit_once('-')?;
    let unit = dir.parent()?;
    let package = unit.parent()?;
    let build = package.parent()?;
    if hash.len() != 16
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        || !dir.ends_with("out")
        || !unit.ends_with(hash)
        || !matches!(
            package.file_name()?.to_str()?,
            "labelize-printer-core"
                | "labelize-printer-daemon"
                | "labelize-printer-updater"
                | "labelize-studio-engine"
                | "labelize-printer"
        )
        || !build.ends_with("build")
    {
        return None;
    }
    build.parent()
}

pub fn inspect(binary: &Path) -> Result<Identity> {
    let temp = tempfile::tempdir()?;
    let output = temp.path().join("info.json");
    let mut command = Command::new(binary);
    command.arg("info").arg("--output").arg(&output);
    run(
        command,
        &temp.path().join("engine.log"),
        None,
        Duration::from_secs(15),
    )?;
    let info: Identity = serde_json::from_slice(&read_metadata(&output)?)?;
    info.validate()?;
    Ok(info)
}
#[derive(Default)]
pub struct StatusCache {
    // A selection has at most two installed candidates (active and previous).
    digests: VecDeque<(PathBuf, SystemTime, u64, String)>,
}

impl StatusCache {
    fn digest(&mut self, path: &Path, metadata: &fs::Metadata) -> Result<String> {
        let Ok(modified) = metadata.modified() else {
            return hash(path);
        };
        let len = metadata.len();
        if let Some((_, _, _, digest)) = self
            .digests
            .iter()
            .find(|(p, m, l, _)| p == path && *m == modified && *l == len)
        {
            return Ok(digest.clone());
        }
        let digest = hash(path)?;
        self.digests.retain(|(p, _, _, _)| p != path);
        self.digests
            .push_front((path.into(), modified, len, digest.clone()));
        self.digests.truncate(2);
        Ok(digest)
    }
}

fn validate_metadata(
    paths: &AppPaths,
    installed: &Installed,
    cache: Option<&mut StatusCache>,
) -> Result<PathBuf> {
    installed.identity.validate()?;
    let binary = package_dir(paths, &installed.identity).join(BINARY);
    let metadata = fs::symlink_metadata(&binary)?;
    ensure!(
        metadata.file_type().is_file(),
        "Installed engine must be a regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o111 != 0,
            "Installed engine is not executable"
        );
    }
    let digest = match cache {
        Some(cache) => cache.digest(&binary, &metadata)?,
        None => hash(&binary)?,
    };
    ensure!(
        digest == installed.binary_sha256,
        "Installed engine checksum mismatch"
    );
    Ok(binary)
}
fn validate_installed(paths: &AppPaths, installed: &Installed) -> Result<PathBuf> {
    let binary = validate_metadata(paths, installed, None)?;
    ensure!(
        inspect(&binary)? == installed.identity,
        "Installed engine identity mismatch"
    );
    Ok(binary)
}

struct Lease {
    _file: fs::File,
}
#[derive(Clone)]
pub struct Client {
    pub identity: Identity,
    pub generation: u64,
    pub recovery: Option<String>,
    binary: PathBuf,
    _lease: Arc<Lease>,
}
thread_local! { static CURRENT: RefCell<Option<Client>> = const { RefCell::new(None) }; }
impl Client {
    pub fn discover() -> Result<Self> {
        if let Some(client) = CURRENT.with(|c| c.borrow().clone()) {
            return Ok(client);
        }
        Self::new(&AppPaths::discover()?)
    }
    pub fn new(paths: &AppPaths) -> Result<Self> {
        if let Some(client) = CURRENT.with(|c| c.borrow().clone()) {
            return Ok(client);
        }
        // The gate prevents writer starvation while existing readers finish.
        let gate = lock(paths, "gate.lock")?;
        FileExt::lock_shared(&gate)?;
        let usage = lock(paths, "usage.lock")?;
        FileExt::lock_shared(&usage)?;
        let (identity, binary, generation, recovery) = resolve(paths)?;
        Ok(Self {
            identity,
            binary,
            generation,
            recovery,
            _lease: Arc::new(Lease { _file: usage }),
        })
    }
    pub fn pinned(paths: &AppPaths, expected: Option<&Identity>) -> Result<Self> {
        let mut client = Self::new(paths)?;
        if let Some(expected) = expected.filter(|id| **id != client.identity) {
            expected.validate()?;
            let file = package_dir(paths, expected).join("installed.json");
            if file.is_file() {
                let installed: Installed = serde_json::from_slice(&read_metadata(&file)?)?;
                ensure!(
                    &installed.identity == expected,
                    "Pinned engine identity mismatch"
                );
                client.binary = validate_installed(paths, &installed)?;
            } else {
                let binary = bundled_binary()?;
                ensure!(
                    &inspect(&binary)? == expected,
                    "The engine used for this preview is no longer available; preview again"
                );
                client.binary = binary;
            }
            client.identity = expected.clone();
        }
        Ok(client)
    }
    pub fn scope<T>(&self, run: impl FnOnce() -> Result<T>) -> Result<T> {
        struct Reset(Option<Client>);
        impl Drop for Reset {
            fn drop(&mut self) {
                CURRENT.with(|c| *c.borrow_mut() = self.0.take());
            }
        }
        let _reset = Reset(CURRENT.with(|c| c.replace(Some(self.clone()))));
        run()
    }
    pub fn call(
        &self,
        operation: Operation,
        cancel: Option<&AtomicBool>,
    ) -> Result<serde_json::Value> {
        invoke(
            &self.binary,
            &self.identity,
            operation,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
        )
    }

    pub fn job_v2(
        &self,
        request: &protocol::JobRequestV2,
        cancel: Option<&AtomicBool>,
    ) -> Result<protocol::JobReplyV2> {
        run_diagnostics(
            protocol::Diagnostics::V2,
            &self.binary,
            &self.identity,
            request,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
        )
    }

    /// Render and verify against the frozen template map beside the input.
    pub fn bound_job_v4(
        &self,
        request: &protocol::JobRequestV2,
        map_sha256: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<protocol::JobReplyV2> {
        run_diagnostics_with_map(
            protocol::Diagnostics::V4,
            &self.binary,
            &self.identity,
            request,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
            Some(map_sha256),
        )
    }

    pub fn bound_output(
        &self,
        request: &protocol::JobRequestV2,
        map_sha256: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<protocol::JobReplyV2> {
        run_diagnostics_with_map(
            protocol::Diagnostics::V5,
            &self.binary,
            &self.identity,
            request,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
            Some(map_sha256),
        )
    }

    pub fn design_output(
        &self,
        request: &protocol::JobRequestV2,
        cancel: Option<&AtomicBool>,
    ) -> Result<protocol::JobReplyV2> {
        ensure!(
            request.kind == crate::document::DocumentKind::Design,
            "Expected design input"
        );
        run_diagnostics(
            protocol::Diagnostics::V5,
            &self.binary,
            &self.identity,
            request,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
        )
    }

    pub fn job_v4(
        &self,
        request: &protocol::JobRequestV2,
        cancel: Option<&AtomicBool>,
    ) -> Result<protocol::JobReplyV2> {
        run_diagnostics(
            protocol::Diagnostics::V4,
            &self.binary,
            &self.identity,
            request,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
        )
    }
    pub fn job_v3(
        &self,
        request: &protocol::JobRequestV2,
        cancel: Option<&AtomicBool>,
    ) -> Result<protocol::JobReplyV2> {
        run_diagnostics(
            protocol::Diagnostics::V3,
            &self.binary,
            &self.identity,
            request,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
        )
    }

    pub fn render_job(&self, request: &protocol::JobRequest) -> Result<protocol::JobReport> {
        self.render_job_cancel(request, None)
    }
    pub fn render_job_cancel(
        &self,
        request: &protocol::JobRequest,
        cancel: Option<&AtomicBool>,
    ) -> Result<protocol::JobReport> {
        run_job(
            &self.binary,
            &self.identity,
            request,
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
        )
    }

    #[cfg(feature = "render")]
    pub fn export_template(
        &self,
        bytes: &[u8],
        language: crate::design::TemplateLanguage,
        dpmm: i32,
    ) -> Result<Vec<u8>> {
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("input");
        let output = temp.path().join("template");
        atomic_write(&input, bytes)?;
        self.call(
            Operation::ExportTemplate {
                input,
                language: language.extension().into(),
                dpmm,
                output: output.clone(),
            },
            None,
        )?;
        crate::document::read_input(&output)
    }
    #[cfg(feature = "render")]
    pub fn design_zpl(&self, bytes: &[u8], dpmm: i32) -> Result<String> {
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        atomic_write(&input, bytes)?;
        self.call(
            Operation::DesignZpl {
                input,
                dpmm,
                output: output.clone(),
            },
            None,
        )?;
        Ok(String::from_utf8(crate::document::read_input(&output)?)?)
    }
}
fn resolve(paths: &AppPaths) -> Result<(Identity, PathBuf, u64, Option<String>)> {
    resolve_using(paths, None, None)
}
fn resolve_using(
    paths: &AppPaths,
    bundled: Option<&Identity>,
    mut cache: Option<&mut StatusCache>,
) -> Result<(Identity, PathBuf, u64, Option<String>)> {
    let mut recovery = None;
    let state = state(paths).unwrap_or_else(|e| {
        recovery = Some(format!("{e:#}"));
        State::default()
    });
    // None is an explicit bundled selection, not an invitation to pick the
    // previous download. Previous is considered only if the selected source fails.
    let mut candidates = vec![state.active.as_ref()];
    if let Some(previous) = state.previous.as_ref() {
        candidates.push(Some(previous));
    }
    if state.active.is_some() {
        candidates.push(None);
    }
    let mut last_error = None;
    for candidate in candidates {
        let selected = (|| -> Result<(Identity, PathBuf)> {
            if let Some(installed) = candidate {
                let binary = match cache.as_deref_mut() {
                    Some(cache) => validate_metadata(paths, installed, Some(cache))?,
                    None => validate_installed(paths, installed)?,
                };
                Ok((installed.identity.clone(), binary))
            } else {
                let binary = bundled_binary()?;
                let identity = if cache.is_none() {
                    inspect(&binary)?
                } else {
                    bundled.cloned().context(
                        "Bundled engine information is unavailable; restart after repairing Studio",
                    )?
                };
                Ok((identity, binary))
            }
        })();
        match selected {
            Ok((identity, binary)) => return Ok((identity, binary, state.generation, recovery)),
            Err(error) => {
                recovery = Some(format!("{error:#}"));
                last_error = Some(error);
            }
        }
    }
    Err(last_error.context("No usable Labelize engine")?)
}

pub fn status(paths: &AppPaths) -> Result<Status> {
    let (identity, _, generation, recovery) = resolve(paths)?;
    Ok(Status {
        identity,
        generation,
        rollback_available: state(paths).is_ok_and(|s| s.active.is_some() || s.previous.is_some()),
        recovery,
    })
}
/// Report trusted, previously health-checked metadata without creating child
/// processes. Daemons use this off their admission/status thread; render clients
/// still probe the actual executable before each operation.
pub fn status_from_metadata(paths: &AppPaths, bundled: Option<&Identity>) -> Result<Status> {
    StatusCache::default().status(paths, bundled)
}
impl StatusCache {
    /// Routine status ticks reuse the digest while an installed binary's file
    /// metadata is unchanged. Activation and execution always rehash directly.
    pub fn status(&mut self, paths: &AppPaths, bundled: Option<&Identity>) -> Result<Status> {
        let (identity, _, generation, recovery) = resolve_using(paths, bundled, Some(self))?;
        Ok(Status {
            identity,
            generation,
            recovery,
            rollback_available: state(paths)
                .is_ok_and(|s| s.active.is_some() || s.previous.is_some()),
        })
    }
}
/// Only a preinstalled, health-checked package ID can be selected. New work waits
/// at the gate; receiving and spooling print jobs remain available.
pub fn activate(paths: &AppPaths, package_id: Option<&str>) -> Result<Status> {
    activate_if_current(paths, package_id, None)
}
pub fn activate_if_current(
    paths: &AppPaths,
    package_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Status> {
    let _install = installation_lock(paths)?;
    crate::maintenance::require_ready(paths)?;
    let gate = lock(paths, "gate.lock")?;
    gate.lock_exclusive()?;
    let usage = lock(paths, "usage.lock")?;
    usage.lock_exclusive()?;
    let mut state = match state(paths) {
        Ok(state) => state,
        Err(error) if package_id.is_none() => {
            fs::copy(
                root(paths).join("active.json"),
                root(paths).join(format!("active-corrupt-{}.json", uuid::Uuid::new_v4())),
            )
            .context(error.to_string())?;
            State::default()
        }
        Err(error) => return Err(error),
    };
    ensure!(
        expected_generation.is_none_or(|expected| state.generation == expected),
        "The selected engine changed; check its current version and try again"
    );
    let next = match package_id {
        Some(id) => {
            ensure!(
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)),
                "Invalid engine package ID"
            );
            let installed: Installed = serde_json::from_slice(&read_metadata(
                &root(paths).join(id).join("installed.json"),
            )?)?;
            ensure!(
                installed.identity.package_id() == id,
                "Engine package ID mismatch"
            );
            validate_installed(paths, &installed)?;
            Some(installed)
        }
        None => {
            inspect(&bundled_binary()?)?;
            None
        }
    };
    if state.active == next && root(paths).join("active.json").exists() {
        drop(usage);
        drop(gate);
        return status(paths);
    }
    state.previous = state.active.take();
    state.active = next;
    state.generation += 1;
    atomic_write(
        &root(paths).join("active.json"),
        &serde_json::to_vec(&state)?,
    )?;
    drop(usage);
    drop(gate);
    status(paths)
}
pub fn rollback(paths: &AppPaths) -> Result<Status> {
    let state = state(paths)?;
    let previous = state.previous.map(|p| p.identity.package_id());
    activate_if_current(paths, previous.as_deref(), Some(state.generation))
}
/// Owns the update lock until the maintenance operation ends.
#[derive(Debug)]
#[must_use]
pub struct InstallationLock(fs::File);

impl Drop for InstallationLock {
    fn drop(&mut self) {
        // A concurrently spawned process can still have a duplicate file
        // descriptor when we finish. Release the lock before closing ours
        // so an immediate rollback can acquire it without a retry.
        let _ = FileExt::unlock(&self.0);
    }
}

pub fn installation_lock(paths: &AppPaths) -> Result<InstallationLock> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(paths.root.join("update.lock"))?;
    file.try_lock_exclusive()
        .context("Another Studio or engine update is in progress")?;
    Ok(InstallationLock(file))
}
fn invoke(
    binary: &Path,
    identity: &Identity,
    operation: Operation,
    cancel: Option<&AtomicBool>,
    timeout: Duration,
) -> Result<serde_json::Value> {
    let feedback = identity.supports_device_feedback();
    let limit = if let Operation::DeviceCapabilitiesV1 { query } = &operation {
        query.validate()?;
        ensure!(
            identity.supports_device_capabilities(),
            "This engine cannot report device constraints"
        );
        128 * 1024
    } else if matches!(&operation, Operation::PrepareTemplateV1 { .. }) {
        ensure!(
            identity.supports_template_export(),
            "Update or restore an engine that checks templates"
        );
        1024
    } else if matches!(&operation, Operation::BindDesignV1 { .. }) {
        ensure!(
            identity.supports_bound_output(),
            "This design needs barcode-aware binding support"
        );
        1024 * 1024
    } else if matches!(&operation, Operation::BindTemplateV4 { .. }) {
        ensure!(
            identity.supports_field_origins(),
            "Engine cannot bind with field origins"
        );
        1024 * 1024
    } else if matches!(&operation, Operation::BindTemplateV3 { .. }) {
        ensure!(
            identity.supports_template_binding(),
            "This engine cannot bind templates without rendering"
        );
        1024 * 1024
    } else if let Operation::RenderBoundV1 { request, .. } = &operation {
        ensure!(
            identity.supports_bound_output(),
            "This bound design requires a newer engine"
        );
        request.validate()?;
        4 * 1024 * 1024
    } else if let Operation::RenderDesignV1 { request } = &operation {
        ensure!(
            identity.supports_design_output()
                && request.kind == crate::document::DocumentKind::Design,
            "This design requires a newer engine"
        );
        request.validate_for(protocol::Diagnostics::V5)?;
        4 * 1024 * 1024
    } else if let Operation::RenderJobV4 { request }
    | Operation::RenderBoundJobV4 { request, .. }
    | Operation::RenderExplainedJobV4 { request, .. } = &operation
    {
        if matches!(&operation, Operation::RenderExplainedJobV4 { .. }) {
            ensure!(
                identity.supports_job_reasons(),
                "Engine cannot explain media settings"
            );
        }
        if matches!(
            &operation,
            Operation::RenderBoundJobV4 { .. }
                | Operation::RenderExplainedJobV4 {
                    map_sha256: Some(_),
                    ..
                }
        ) {
            ensure!(
                identity.supports_field_origins(),
                "Engine cannot check template field origins"
            );
        }
        ensure!(
            identity.supports_diagnostics_v4(),
            "This export requires version 4 diagnostics. Update or restore a compatible engine."
        );
        ensure!(
            !request.settings.job_policy.declared_copies || identity.supports_declared_copies(),
            "This engine cannot expand declared copies"
        );
        4 * 1024 * 1024
    } else if let Operation::RenderJobV3 { request } = &operation {
        ensure!(
            !request.settings.job_policy.declared_copies || identity.supports_declared_copies(),
            "This engine cannot expand declared copies"
        );
        ensure!(
            identity.supports_diagnostics_v3(),
            "This export requires version 3 diagnostics. Update or restore a compatible engine."
        );
        4 * 1024 * 1024
    } else if matches!(&operation, Operation::RenderJobV2 { .. }) {
        ensure!(
            identity.supports_diagnostics_v2(),
            "This job requires version 2 diagnostics. Update or restore a compatible engine."
        );
        4 * 1024 * 1024
    } else if matches!(&operation, Operation::RenderJobV1 { .. }) {
        ensure!(identity.supports_jobs(),"This job requires a compatible Labelize engine. Update or restore the previous engine.");
        4 * 1024 * 1024
    } else {
        1024 * 1024
    };
    let temp = tempfile::tempdir()?;
    let request = temp.path().join("request.json");
    let response = temp.path().join("response.json");
    atomic_write(
        &request,
        &serde_json::to_vec(&Envelope {
            protocol: PROTOCOL,
            operation,
            device_feedback: feedback.then_some(1),
        })?,
    )?;
    let mut command = Command::new(binary);
    command
        .arg("run")
        .arg("--request")
        .arg(request)
        .arg("--response")
        .arg(&response);
    run(command, &temp.path().join("engine.log"), cancel, timeout)?;
    // Errors may need room for the issue table and a legacy fallback.
    // Keep each operation's original limit for successful responses.
    let reply = read_bounded_metadata(&response, if feedback { 4 * 1024 * 1024 } else { limit })?;
    let response: Response = serde_json::from_slice(&reply)?;
    ensure!(
        reply.len() as u64 <= limit
            || (feedback && response.result.is_none() && !response.device_issues.is_empty()),
        "Engine response too large"
    );
    ensure!(
        &response.engine == identity,
        "Engine changed during operation"
    );
    response.into_result(feedback)
}

fn run_job(
    binary: &Path,
    identity: &Identity,
    request: &protocol::JobRequest,
    cancel: Option<&AtomicBool>,
    timeout: Duration,
) -> Result<protocol::JobReport> {
    request.settings.validate_for(Some(request.kind))?;
    ensure!(
        request.kind != crate::document::DocumentKind::Design,
        "Expected a printer language"
    );
    let value = invoke(
        binary,
        identity,
        Operation::RenderJobV1 {
            request: Box::new(request.clone()),
        },
        cancel,
        timeout,
    )?;
    let report = match serde_json::from_value::<protocol::JobReply>(value)? {
        protocol::JobReply::Ready(report) => report,
        protocol::JobReply::Rejected(failure) => return Err(failure.into()),
    };
    report.validate(request)?;
    validate_artifacts(&request.directory, request.output, &report.pages)?;
    Ok(report)
}

fn validate_artifacts(
    directory: &Path,
    output: protocol::JobOutput,
    pages: &[protocol::JobPage],
) -> Result<()> {
    for page in pages {
        if let Some(file) = &page.file {
            let path = directory.join(file);
            ensure!(
                fs::symlink_metadata(&path)?.is_file(),
                "Invalid engine output"
            );
            let mut image = fs::File::open(&path)?;
            ensure!(
                (45..=128 * 1024 * 1024).contains(&image.metadata()?.len()),
                "Invalid engine PNG length"
            );
            let mut header = [0; 24];
            image.read_exact(&mut header)?;
            let mut end = [0; 12];
            image.seek(SeekFrom::End(-12))?;
            image.read_exact(&mut end)?;
            ensure!(
                header[..8] == *b"\x89PNG\r\n\x1a\n"
                    && header[8..16] == *b"\0\0\0\rIHDR"
                    && end == *b"\0\0\0\0IEND\xae\x42\x60\x82"
                    && header[16..20] == page.width.to_be_bytes()
                    && header[20..24] == page.height.to_be_bytes(),
                "Invalid engine page dimensions"
            );
        }
    }
    if output == protocol::JobOutput::VectorPdf {
        let output = directory.join("output.pdf");
        let meta = fs::symlink_metadata(&output)?;
        ensure!(
            meta.is_file() && meta.len() <= 512 * 1024 * 1024,
            "Invalid engine PDF"
        );
        let mut header = [0; 5];
        fs::File::open(output)?.read_exact(&mut header)?;
        ensure!(&header == b"%PDF-", "Invalid engine PDF");
    }
    Ok(())
}

fn run_diagnostics(
    operation: protocol::Diagnostics,
    binary: &Path,
    identity: &Identity,
    request: &protocol::JobRequestV2,
    cancel: Option<&AtomicBool>,
    timeout: Duration,
) -> Result<protocol::JobReplyV2> {
    run_diagnostics_with_map(operation, binary, identity, request, cancel, timeout, None)
}

fn run_diagnostics_with_map(
    operation: protocol::Diagnostics,
    binary: &Path,
    identity: &Identity,
    request: &protocol::JobRequestV2,
    cancel: Option<&AtomicBool>,
    timeout: Duration,
    map_sha256: Option<&str>,
) -> Result<protocol::JobReplyV2> {
    use protocol::JobReplyV2;
    request.validate_for(operation)?;
    let input = crate::document::read_input(&request.input)?;
    let dir = &request.directory;
    // Always use an isolated, empty destination. Never validate stale files
    // left by another operation as the result of this one.
    if dir.try_exists()? {
        ensure!(
            fs::symlink_metadata(dir)?.is_dir() && fs::read_dir(dir)?.next().is_none(),
            "Expected an empty private artifact directory"
        );
    }
    let map = map_sha256
        .map(|digest| {
            ensure!(
                identity.supports_field_origins(),
                "Engine is missing template field support"
            );
            let map = protocol::TemplateMap::load(
                &request.input.with_file_name(protocol::TEMPLATE_MAP),
                digest,
            )?;
            map.check_job(request, &input)?;
            ensure!(
                map.symbols.is_some() == (operation == protocol::Diagnostics::V5),
                "Mismatched template evidence version"
            );
            if let Some(symbols) = &map.symbols {
                symbols.read_masks(&request.input)?;
            }
            Ok::<_, anyhow::Error>(map)
        })
        .transpose()?;
    let response = invoke(
        binary,
        identity,
        match operation {
            protocol::Diagnostics::V5 if map_sha256.is_some() => Operation::RenderBoundV1 {
                request: Box::new(request.clone()),
                map_sha256: map_sha256.context("Missing map digest")?.into(),
            },
            protocol::Diagnostics::V5 => Operation::RenderDesignV1 {
                request: Box::new(request.clone()),
            },
            protocol::Diagnostics::V2 => Operation::RenderJobV2 {
                request: Box::new(request.clone()),
            },
            protocol::Diagnostics::V4 if identity.supports_job_reasons() => {
                Operation::RenderExplainedJobV4 {
                    request: Box::new(request.clone()),
                    map_sha256: map_sha256.map(str::to_owned),
                }
            }
            protocol::Diagnostics::V4 => match map_sha256 {
                Some(digest) => Operation::RenderBoundJobV4 {
                    request: Box::new(request.clone()),
                    map_sha256: digest.into(),
                },
                None => Operation::RenderJobV4 {
                    request: Box::new(request.clone()),
                },
            },
            protocol::Diagnostics::V3 => Operation::RenderJobV3 {
                request: Box::new(request.clone()),
            },
        },
        cancel,
        timeout,
    )?;
    let reply: JobReplyV2 = serde_json::from_value(response)?;
    reply.validate_for(operation, request, identity, &input)?;
    if let Ok(report) = reply.report() {
        ensure!(
            report.template_digest() == map_sha256,
            "Missing or unexpected template field evidence"
        );
        if let Some(coverage) = &report.coverage {
            ensure!(
                coverage
                    .pages
                    .iter()
                    .flatten()
                    .all(|s| s.inspection.is_some() == identity.supports_device_feedback()),
                "Missing or unexpected device checks"
            );
        }
        let explained = matches!(
            operation,
            protocol::Diagnostics::V4 | protocol::Diagnostics::V5
        ) && identity.supports_job_reasons();
        ensure!(
            report
                .pages
                .iter()
                .flat_map(|p| &p.findings)
                .all(|f| f.reason.is_some() == (explained && f.code == "media.approximate")),
            "Missing or unexpected media reason"
        );
        if let Some(map) = map {
            if map.symbols.is_some() {
                report
                    .coverage
                    .as_ref()
                    .context("Missing bound symbol evidence")?
                    .check_bound(&map, report)?;
            }
            for page in &report.pages {
                page.template
                    .as_ref()
                    .context("Missing page field evidence")?
                    .validate(&map, page.number)?;
            }
        }
    }
    let count = if dir.try_exists()? {
        ensure!(
            fs::symlink_metadata(dir)?.is_dir(),
            "Invalid artifact directory"
        );
        fs::read_dir(dir)?.take(crate::MAX_PAGES + 1).count()
    } else {
        0
    };
    if let JobReplyV2::Ready { report, artifacts } = &reply {
        ensure!(count == artifacts.len(), "Unexpected engine output files");
        let pages = report
            .pages
            .iter()
            .map(|p| p.page(request.output))
            .collect::<Vec<_>>();
        if request.output == protocol::JobOutput::Render
            && request.settings.format == crate::OutputFormat::Zpl
        {
            let m = fs::symlink_metadata(dir.join("output.zpl"))?;
            ensure!(
                m.is_file() && (1..=crate::MAX_INPUT_BYTES).contains(&m.len()),
                "Invalid design ZPL"
            );
        } else {
            validate_artifacts(dir, request.output, &pages)?;
        }
    } else {
        ensure!(count == 0, "Engine returned unapproved files");
    }
    Ok(reply)
}

/// Validate executable compatibility and a real, bounded render before promotion.
pub fn health_check(binary: &Path, cancel: &AtomicBool) -> Result<Identity> {
    let identity = inspect(binary)?;
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("input");
    let directory = temp.path().join("pages");
    atomic_write(&input, b"^XA^PW80^LL40^FO8,8^GB16,16,4^FS^XZ")?;
    let operation = Operation::Render {
        input,
        kind: crate::document::DocumentKind::Zpl,
        settings: crate::Settings {
            width_mm: 10.,
            height_mm: 5.,
            format: crate::OutputFormat::Png,
            ..Default::default()
        },
        directory: directory.clone(),
    };
    let pages: Vec<protocol::PageArtifact> = serde_json::from_value(invoke(
        binary,
        &identity,
        operation,
        Some(cancel),
        Duration::from_secs(30),
    )?)?;
    ensure!(
        pages.len() == 1 && pages[0].file == Path::new("page-1.png"),
        "Invalid engine health output"
    );
    let png = read_metadata(&directory.join(&pages[0].file))?;
    ensure!(
        png.len() >= 24
            && &png[..8] == b"\x89PNG\r\n\x1a\n"
            && png[16..20] == 80_u32.to_be_bytes()
            && png[20..24] == 40_u32.to_be_bytes(),
        "Engine health render has invalid dimensions"
    );
    if identity.supports_jobs() {
        let input = temp.path().join("test.epl");
        atomic_write(&input, b"N\nq96\nQ64,24,+2\nLO4,4,20,10\nP1\n")?;
        let request = protocol::JobRequest {
            input,
            directory: temp.path().join("media"),
            kind: crate::document::DocumentKind::Epl,
            policy: protocol::JobPolicy {
                paper: protocol::PaperMode::Follow,
                clock_unix_ms: Some(0),
                declared_copies: false,
            },
            output: protocol::JobOutput::Render,
            settings: crate::Settings::default(),
        };
        let result = run_job(
            binary,
            &identity,
            &request,
            Some(cancel),
            Duration::from_secs(30),
        )?;
        ensure!(
            result.pages.len() == 1
                && result.pages[0].width == 96
                && result.pages[0].height == 64
                && result
                    .warnings()
                    .any(|warning| warning.code == "media.approximate"),
            "Invalid job capabilities"
        );
    }
    if identity.supports_diagnostics_v2() {
        // A claimed capability must withhold a real missing symbol before
        // encoding, and then render only the matching, reviewed snapshot.
        use protocol::{JobOutput, JobPolicy, JobReplyV2, JobRequestV2, PaperMode};
        let input = temp.path().join("diagnostics.epl");
        atomic_write(
            &input,
            b"N\nq96\nQ64,24\nLO4,4,12,12\nB120,4,0,1,2,2,20,N,\"TEST\"\nP1\n",
        )?;
        let mut probe = JobRequestV2 {
            input,
            directory: temp.path().join("verified"),
            kind: crate::document::DocumentKind::Epl,
            output: JobOutput::Render,
            expected_report_id: None,
            settings: crate::Settings {
                format: crate::OutputFormat::Png,
                job_policy: JobPolicy {
                    paper: PaperMode::Follow,
                    clock_unix_ms: Some(0),
                    declared_copies: false,
                },
                ..Default::default()
            },
        };
        let run = |r: &JobRequestV2| {
            run_diagnostics(
                protocol::Diagnostics::V2,
                binary,
                &identity,
                r,
                Some(cancel),
                Duration::from_secs(30),
            )
        };
        let JobReplyV2::Analyzed { report, .. } = run(&probe)? else {
            bail!("Engine failed to withhold an unreviewed barcode")
        };
        ensure!(
            report.pages.len() == 1
                && report.summary.outside_barcodes == 1
                && report.pages[0].width == 96
                && report.pages[0].height == 64
                && !probe.directory.try_exists()?,
            "Engine did not identify the missing barcode"
        );
        probe.expected_report_id = Some(report.report_id);
        ensure!(
            matches!(run(&probe)?, JobReplyV2::Ready { .. }),
            "Engine failed to render the verified job"
        );
        if identity.supports_diagnostics_v3() {
            probe.kind = crate::document::DocumentKind::Zpl;
            probe.directory = temp.path().join("integrity");
            probe.expected_report_id = None;
            atomic_write(
                &probe.input,
                b"^XA^FO10,10^B7N,5,2,3,3,Y^FD123456789012345^FS^FO1,1^GB40,40,5^FS^PQ2^XZ",
            )?;
            let check = |r: &JobRequestV2| {
                run_diagnostics(
                    protocol::Diagnostics::V3,
                    binary,
                    &identity,
                    r,
                    Some(cancel),
                    Duration::from_secs(30),
                )
            };
            let JobReplyV2::Analyzed { report, .. } = check(&probe)? else {
                bail!("Engine failed to withhold an unreviewed capacity loss")
            };
            ensure!(
                report.missing_barcodes() == 2
                    && report.pages.len() == 2
                    && report
                        .integrity
                        .as_ref()
                        .is_some_and(|i| i.capacity_fields == 1)
                    && !probe.directory.try_exists()?,
                "Invalid job integrity capabilities"
            );
            probe.expected_report_id = Some(report.report_id);
            ensure!(
                matches!(check(&probe)?, JobReplyV2::Ready { .. }),
                "Engine failed to render the reviewed copies"
            );
            if identity.supports_declared_copies() {
                probe.kind = crate::document::DocumentKind::Epl;
                probe.directory = temp.path().join("copies");
                probe.output = JobOutput::Inspect;
                probe.expected_report_id = None;
                probe.settings.job_policy.declared_copies = true;
                atomic_write(&probe.input, b"N\nq96\nQ64,24\nLO4,4,12,12\nP2,2\n")?;
                let reply = check(&probe)?;
                let pages = &reply.report()?.pages;
                ensure!(
                    pages.len() == 4
                        && pages.iter().enumerate().all(|(n, page)| (
                            page.format,
                            page.copy,
                            page.copies
                        ) == (1, n + 1, 4))
                        && !probe.directory.try_exists()?,
                    "Engine failed to verify declared quantities"
                );
            }
        }
        if identity.supports_diagnostics_v4() {
            probe.kind = crate::document::DocumentKind::Epl;
            probe.directory = temp.path().join("quality");
            probe.expected_report_id = None;
            probe.output = JobOutput::Render;
            probe.settings.job_policy.declared_copies = false;
            atomic_write(
                &probe.input,
                b"N\nq384\nQ256,24\nB60,60,0,1,2,4,40,N,\"ABC123\"\nLO80,60,20,20\nP1\n",
            )?;
            let run = |r: &JobRequestV2| {
                run_diagnostics(
                    protocol::Diagnostics::V4,
                    binary,
                    &identity,
                    r,
                    Some(cancel),
                    Duration::from_secs(30),
                )
            };
            let JobReplyV2::Analyzed { report, .. } = run(&probe)? else {
                bail!("Engine did not withhold a damaged barcode");
            };
            ensure!(
                report.damaged_barcodes() == 1
                    && report.missing_barcodes() == 0
                    && !probe.directory.try_exists()?,
                "Invalid print quality capabilities"
            );
            probe.expected_report_id = Some(report.report_id);
            ensure!(
                matches!(run(&probe)?, JobReplyV2::Ready { .. }),
                "Engine failed to render the accepted quality report"
            );
            if identity.supports_job_reasons() {
                probe.output = JobOutput::Inspect;
                probe.expected_report_id = None;
                probe.directory = temp.path().join("media-reasons");
                atomic_write(&probe.input, b"N\nq384\nQ256,24,-7\nLO32,32,8,8\nP1\n")?;
                let detail = run(&probe)?;
                ensure!(
                    detail.report()?.pages[0].findings.iter().any(
                        |f| f.reason == Some(protocol::MediaReason::Offset { offset_dots: -7 })
                    ),
                    "Engine did not preserve signed media arguments"
                );
            }
        }
    }
    if identity.supports_device_capabilities() {
        let query = protocol::DeviceQuery {
            language: crate::document::DocumentKind::Epl,
            dpmm: 8,
            page_height: 256,
        };
        let caps: protocol::DeviceCapabilities = serde_json::from_value(invoke(
            binary,
            &identity,
            Operation::DeviceCapabilitiesV1 { query },
            Some(cancel),
            Duration::from_secs(30),
        )?)?;
        caps.validate_reply(query, identity.supports_device_feedback())?;
    }
    Ok(identity)
}
pub fn read_metadata(path: &Path) -> Result<Vec<u8>> {
    read_bounded_metadata(path, 1024 * 1024)
}
pub(crate) fn read_bounded_metadata(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Engine metadata exceeds size limit"
    );
    Ok(bytes)
}
fn run(
    mut command: Command,
    log: &Path,
    cancel: Option<&AtomicBool>,
    timeout: Duration,
) -> Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(log)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Child(
        command
            .spawn()
            .context("Cannot start the Labelize engine")?,
    );
    let deadline = Instant::now() + timeout;
    loop {
        ensure!(
            !cancel.is_some_and(|c| c.load(Ordering::Acquire)),
            "Preview cancelled"
        );
        if let Some(status) = child.0.try_wait()? {
            ensure!(
                status.success(),
                "Engine failed ({status}): {}",
                String::from_utf8_lossy(&read_metadata(log)?)
            );
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "Labelize engine timed out");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod artifact_tests {
    use super::*;
    use protocol::{JobOutput, JobPage, MediaSource};

    #[test]
    fn bundled_engine_lookup_recognizes_cargo_test_executables_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let profile = temp.path().join("debug");
        let unit = "28d13d62e46abf35";
        let out = profile
            .join("build/labelize-printer-core")
            .join(unit)
            .join("out");
        fs::create_dir_all(&out)?;
        let engine = profile.join(BINARY);
        fs::write(&engine, [])?;

        let harness = out.join(format!("delivery-{unit}"));
        assert_eq!(bundled_binary_for(&harness)?, engine);
        assert_eq!(bundled_binary_for(&harness.with_extension("exe"))?, engine);
        for package in [
            "labelize-printer-daemon",
            "labelize-printer-updater",
            "labelize-studio-engine",
            "labelize-printer",
        ] {
            let test = profile.join(format!("build/{package}/{unit}/out/designer-{unit}"));
            assert_eq!(bundled_binary_for(&test)?, engine);
        }
        assert_eq!(
            bundled_binary_for(&profile.join("deps/designer-abcdef"))?,
            engine
        );
        for other in [
            out.join("labelize-printer-daemon"),
            out.join("designer-aaaaaaaaaaaaaaaa"),
            profile.join(format!("build/other/{unit}/out/designer-{unit}")),
            profile.join(format!(
                "misc/labelize-studio-engine/{unit}/out/designer-{unit}"
            )),
            profile.join(format!(
                "build/labelize-studio-engine/{unit}/bin/designer-{unit}"
            )),
            profile.join("build/labelize-studio-engine/bad/out/designer-bad"),
            profile
                .join("build/labelize-printer-daemon/zzzzzzzzzzzzzzzz/out/test-zzzzzzzzzzzzzzzz"),
            profile.join("bin/labelize-printer"),
        ] {
            assert!(bundled_binary_for(&other).is_err(), "{other:?}");
        }

        let sibling = out.join(BINARY);
        fs::write(&sibling, [])?;
        assert_eq!(bundled_binary_for(&harness)?, sibling);
        Ok(())
    }

    #[test]
    fn truncated_but_dimensionally_correct_files_are_not_artifacts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let page = JobPage {
            number: 1,
            format: 1,
            copy: 1,
            copies: 1,
            file: Some("page-1.png".into()),
            width: 384,
            height: 256,
            width_mm: 48.,
            height_mm: 32.,
            width_source: MediaSource::Declared,
            height_source: MediaSource::Declared,
            declared_width_mm: Some(48.),
            declared_height_mm: Some(32.),
            warnings: Vec::new(),
        };
        let mut partial = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        partial.extend(384u32.to_be_bytes());
        partial.extend(256u32.to_be_bytes());
        for n in [24, 128] {
            partial.resize(n, 0);
            fs::write(dir.path().join("page-1.png"), &partial)?;
            assert!(
                validate_artifacts(dir.path(), JobOutput::Render, std::slice::from_ref(&page))
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn oversized_responses_fail_before_deserialization() -> Result<()> {
        let temp = tempfile::NamedTempFile::new()?;
        let limit = 4 * 1024 * 1024;
        temp.as_file().set_len(limit + 1)?;
        assert!(read_bounded_metadata(temp.path(), limit).is_err());
        temp.as_file().set_len(limit)?;
        assert_eq!(
            read_bounded_metadata(temp.path(), limit)?.len(),
            limit as usize
        );
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[test]
fn activation_releases_update_lock_even_with_inherited_descriptor() -> Result<()> {
    let home = tempfile::tempdir()?;
    let paths = AppPaths::new(home.path().join("data"))?;
    let first = installation_lock(&paths)?;
    // Another thread can be spawning a renderer. Model the duplicate
    // descriptor without forking a multithreaded test process.
    let inherited = first.0.try_clone()?;
    assert!(installation_lock(&paths).is_err());
    drop(first);
    let second = installation_lock(&paths)?;
    drop(inherited);
    assert!(installation_lock(&paths).is_err());
    drop(second);
    assert!(installation_lock(&paths).is_ok());
    Ok(())
}
