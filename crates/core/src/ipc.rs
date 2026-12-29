use crate::*;
use anyhow::{Context, Result};
#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::{prelude::*, ListenerOptions, Name, Stream};
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

const MAX_MESSAGE: u64 = 4 * 1024 * 1024;

// Keep the profile lock shared across generations, but make it impossible
// for an old daemon to deserialize a new request and silently drop fields.
const CURRENT: &str = "labelize-v5";
const PREVIOUS: &str = "labelize-v4";
const THIRD: &str = "labelize-v3";
const SECOND: &str = "labelize-v2";
const LEGACY: &str = "labelize-printer";

fn endpoint_id(paths: &AppPaths, namespace: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for b in paths.root.to_string_lossy().bytes() {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    format!("{namespace}-{hash:016x}")
}

#[cfg(unix)]
fn socket_path(paths: &AppPaths, namespace: &str) -> PathBuf {
    unix_path(&std::env::temp_dir(), &endpoint_id(paths, namespace))
}

#[cfg(unix)]
fn unix_path(temp: &Path, id: &str) -> PathBuf {
    let default = temp.join(id).join("ipc.sock");
    // macOS sun_path holds 104 bytes including the trailing NUL. Keep
    // existing short endpoints byte-for-byte, including on Linux.
    let capacity = if cfg!(target_os = "linux") { 108 } else { 104 };
    if default.is_absolute() && default.as_os_str().len() < capacity {
        default
    } else {
        // SAFETY: geteuid has no arguments or memory preconditions.
        let uid = unsafe { libc::geteuid() };
        Path::new("/tmp")
            .join(format!("{id}-{uid}"))
            .join("ipc.sock")
    }
}

#[cfg(unix)]
fn check_parent(socket: &Path, create: bool) -> Result<()> {
    let parent = socket.parent().context("Missing IPC directory")?;
    if create {
        match fs::DirBuilder::new().mode(0o700).create(parent) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let meta = match fs::symlink_metadata(parent) {
        Err(e) if !create && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    // Never chmod or follow an existing directory supplied by another user.
    // SAFETY: geteuid has no arguments or memory preconditions.
    let uid = unsafe { libc::geteuid() };
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "Unsafe IPC directory: {}",
        parent.display()
    );
    Ok(())
}

pub fn endpoint(paths: &AppPaths) -> Result<Name<'static>> {
    endpoint_for(paths, CURRENT)
}

fn endpoint_for(paths: &AppPaths, namespace: &str) -> Result<Name<'static>> {
    #[cfg(unix)]
    {
        let socket = socket_path(paths, namespace);
        check_parent(&socket, false)?;
        Ok(socket.to_fs_name::<GenericFilePath>()?.into_owned())
    }
    #[cfg(windows)]
    {
        Ok(endpoint_id(paths, namespace)
            .to_ns_name::<GenericNamespaced>()?
            .into_owned())
    }
}

pub fn listener(paths: &AppPaths) -> Result<interprocess::local_socket::Listener> {
    #[cfg(unix)]
    {
        let socket = socket_path(paths, CURRENT);
        check_parent(&socket, true)?;
        // The caller holds the exclusive daemon lock before removing a stale socket.
        match fs::symlink_metadata(&socket) {
            Ok(meta) if meta.file_type().is_socket() => fs::remove_file(&socket)?,
            Ok(_) => anyhow::bail!("Unexpected entry at the IPC socket path"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let options = ListenerOptions::new().name(endpoint(paths)?);
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::{
            local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
        };
        use std::os::windows::process::CommandExt;
        let result = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
            ])
            .creation_flags(0x08000000)
            .output()?;
        anyhow::ensure!(
            result.status.success(),
            "Cannot determine the current user's SID"
        );
        let sid = String::from_utf8(result.stdout)?;
        let sid = sid.trim();
        anyhow::ensure!(
            sid.starts_with("S-1-")
                && sid
                    .chars()
                    .all(|c| c == 'S' || c == '-' || c.is_ascii_digit()),
            "Invalid user SID"
        );
        let sddl = widestring::U16CString::from_str(format!("D:P(A;;GA;;;{sid})"))?;
        options.security_descriptor(SecurityDescriptor::deserialize(&sddl)?)
    };
    let listener = options.create_sync()?;
    #[cfg(unix)]
    crate::paths::private_file(&socket_path(paths, CURRENT))?;
    Ok(listener)
}

pub(crate) fn connect(paths: &AppPaths) -> Result<Stream> {
    Stream::connect(endpoint(paths)?).context("Cannot connect to the background service")
}

pub fn request(paths: &AppPaths, request: Request) -> Result<Response> {
    exchange(paths, connect(paths)?, request)
}

/// An explicit stop is the only compatible operation during a manual
/// upgrade. Let the old owner refuse shutdown while it still has work.
pub fn stop_if_running(paths: &AppPaths) -> Result<Option<Response>> {
    fn connect(paths: &AppPaths, namespace: &str) -> Result<Option<Stream>> {
        match Stream::connect(endpoint_for(paths, namespace)?) {
            Ok(stream) => Ok(Some(stream)),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
    if let Some(active) = connect(paths, CURRENT)? {
        return exchange(paths, active, Request::Shutdown).map(Some);
    }
    if !paths.database().try_exists()? {
        return Ok(None);
    }
    let db = rusqlite::Connection::open_with_flags(
        paths.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let namespace = match version {
        1 => LEGACY,
        2 => SECOND,
        3 => THIRD,
        4 => PREVIOUS,
        _ => return Ok(None),
    };
    if let Some(previous) = connect(paths, namespace)? {
        return exchange(paths, previous, Request::Shutdown).map(Some);
    }
    Ok(None)
}

pub(crate) fn exchange(paths: &AppPaths, mut stream: Stream, request: Request) -> Result<Response> {
    write_json(
        &mut stream,
        &AuthenticatedRequest {
            token: paths.token()?,
            request,
        },
    )?;
    read_json(&mut BufReader::new(stream))
}

pub fn write_json(writer: &mut impl Write, value: &impl serde::Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_MESSAGE,
        "IPC response exceeds limit"
    );
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

pub fn read_json<T: serde::de::DeserializeOwned>(reader: &mut impl BufRead) -> Result<T> {
    let mut bytes = Vec::new();
    reader.take(MAX_MESSAGE + 1).read_until(b'\n', &mut bytes)?;
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_MESSAGE && bytes.last() == Some(&b'\n'),
        "Invalid or oversized IPC message"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn long_endpoint_is_short_private_and_distinct_per_profile() -> Result<()> {
        let short = Path::new("/tmp");
        let default = unix_path(short, "labelize-v2-0001");
        assert_eq!(default, short.join("labelize-v2-0001/ipc.sock"));
        let long = short.join("纸".repeat(40));
        let first = unix_path(&long, "labelize-v2-0001");
        assert!(first.as_os_str().len() < 104);
        assert_ne!(first, unix_path(&long, "labelize-v2-0002"));
        assert_ne!(first, unix_path(&long, "labelize-printer-0001"));
        let tmp = tempfile::tempdir()?;
        let real = tmp.path().join("real");
        check_parent(&real.join("ipc.sock"), true)?;
        assert_eq!(fs::metadata(&real)?.mode() & 0o777, 0o700);
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias)?;
        for create in [true, false] {
            assert!(check_parent(&alias.join("ipc.sock"), create).is_err());
        }
        Ok(())
    }
}
