//! Per-user engine selection, process isolation and cross-process activation.
pub mod protocol;
use crate::{
    paths::{atomic_write, private_dir},
    AppPaths, WORKER_TIMEOUT_SECONDS,
};
use anyhow::{bail, ensure, Context, Result};
use fs2::FileExt;
use protocol::{Envelope, Identity, Operation, Response, PROTOCOL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs,
    io::Read,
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
    let sibling = crate::platform::sibling_binary("labelize-studio-engine")?;
    // Cargo integration-test executables live one directory below the binaries.
    if sibling.is_file() {
        return Ok(sibling);
    }
    let parent = sibling.parent().context("Missing engine directory")?;
    if parent.file_name().is_some_and(|n| n == "deps") {
        let binary = parent
            .parent()
            .context("Missing build directory")?
            .join(BINARY);
        if binary.is_file() {
            return Ok(binary);
        }
    }
    bail!("Missing bundled Labelize engine; reinstall Studio")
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
        let temp = tempfile::tempdir()?;
        let request = temp.path().join("request.json");
        let response = temp.path().join("response.json");
        atomic_write(
            &request,
            &serde_json::to_vec(&Envelope {
                protocol: PROTOCOL,
                operation,
            })?,
        )?;
        let mut command = Command::new(&self.binary);
        command
            .arg("run")
            .arg("--request")
            .arg(request)
            .arg("--response")
            .arg(&response);
        run(
            command,
            &temp.path().join("engine.log"),
            cancel,
            Duration::from_secs(WORKER_TIMEOUT_SECONDS),
        )?;
        let response: Response = serde_json::from_slice(&read_metadata(&response)?)?;
        ensure!(
            response.engine == self.identity,
            "Engine changed during operation"
        );
        if let Some(error) = response.error {
            bail!("{error}");
        }
        response.result.context("Engine response has no result")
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
pub fn installation_lock(paths: &AppPaths) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(paths.root.join("update.lock"))?;
    file.try_lock_exclusive()
        .context("Another Studio or engine update is in progress")?;
    Ok(file)
}
/// Validate executable compatibility and a real, bounded render before promotion.
pub fn health_check(binary: &Path, cancel: &AtomicBool) -> Result<Identity> {
    let identity = inspect(binary)?;
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("input");
    let directory = temp.path().join("pages");
    atomic_write(&input, b"^XA^PW80^LL40^FO8,8^GB16,16,4^FS^XZ")?;
    let request = temp.path().join("request.json");
    let response = temp.path().join("response.json");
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
    atomic_write(
        &request,
        &serde_json::to_vec(&Envelope {
            protocol: PROTOCOL,
            operation,
        })?,
    )?;
    let mut command = Command::new(binary);
    command
        .arg("run")
        .arg("--request")
        .arg(request)
        .arg("--response")
        .arg(&response);
    run(
        command,
        &temp.path().join("health.log"),
        Some(cancel),
        Duration::from_secs(30),
    )?;
    let response: Response = serde_json::from_slice(&read_metadata(&response)?)?;
    ensure!(
        response.engine == identity && response.error.is_none(),
        "Engine health check failed"
    );
    let pages: Vec<protocol::PageArtifact> =
        serde_json::from_value(response.result.context("Missing health result")?)?;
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
    Ok(identity)
}
pub fn read_metadata(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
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
