//! Verified standalone runtime packages, separate from full Studio installers.
use super::{
    agent, asset_url, cancelled, copy_verified, digest, manifest_digest, Asset, Release, RELEASES,
};
use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use labelize_printer_core::{
    engine::{
        self as runtime,
        protocol::{Identity, PROTOCOL},
        Installed,
    },
    paths::{atomic_write, private_dir},
    AppPaths,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Component, Path},
    sync::atomic::AtomicBool,
    time::Duration,
};

const MAX_PACKAGE: u64 = 256 * 1024 * 1024;
pub fn cleanup(paths: &AppPaths) -> Result<()> {
    let download = runtime::lock(paths, "download.lock")?;
    download
        .try_lock_exclusive()
        .context("Another engine download is in progress")?;
    for entry in fs::read_dir(runtime::root(paths))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let orphan = [".download-", ".unpack-"].iter().any(|prefix| {
            name.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.len() >= 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        });
        if orphan && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    pub installed: Installed,
    pub tag: String,
    pub notes: String,
    pub release_url: String,
    pub archive: Asset,
    pub sums: Asset,
}
pub fn parse_tag(tag: &str) -> Option<(Version, u32)> {
    let rest = tag.strip_prefix(&format!("engine-p{PROTOCOL}-v"))?;
    let (version, revision) = rest.rsplit_once("-r")?;
    let version = Version::parse(version).ok()?;
    let revision = revision.parse::<u32>().ok()?;
    (revision > 0 && version.pre.is_empty() && version.build.is_empty())
        .then_some((version, revision))
}
fn find(release: &Release, name: &str, limit: u64) -> Result<Asset> {
    let assets: Vec<_> = release.assets.iter().filter(|a| a.name == name).collect();
    ensure!(
        assets.len() == 1,
        "Engine release must contain exactly one {name}"
    );
    let asset = assets[0].clone();
    ensure!(
        asset.state == "uploaded" && asset.size > 0 && asset.size <= limit,
        "Invalid engine asset size or state"
    );
    digest(&asset)?;
    asset_url(&asset.browser_download_url, &release.tag_name)?;
    ensure!(
        asset.browser_download_url == format!("{RELEASES}/download/{}/{name}", release.tag_name),
        "Invalid engine asset URL"
    );
    Ok(asset)
}
fn fetch(asset: &Asset, cancel: &AtomicBool) -> Result<Vec<u8>> {
    let mut response = agent(Duration::from_secs(30))
        .get(&asset.browser_download_url)
        .call()?;
    let mut bytes = Vec::new();
    copy_verified(
        response.body_mut().as_reader(),
        &mut bytes,
        asset.size,
        &digest(asset)?,
        cancel,
        |_, _| {},
    )?;
    Ok(bytes)
}
/// Installed legacy engines remain valid for compatible documents and
/// rollback. Newly offered updates must protect new instruction exports.
fn validate_offer(identity: &Identity) -> Result<()> {
    identity.validate()?;
    ensure!(
        identity.supports_diagnostics_v4(),
        "This engine update is missing version 4 job diagnostics"
    );
    ensure!(
        identity.supports_template_binding(),
        "This engine update is missing template binding"
    );
    ensure!(
        identity.supports_field_origins(),
        "This engine update cannot retain template field origins"
    );
    ensure!(
        identity.supports_device_capabilities() && identity.supports_job_reasons(),
        "This engine update cannot report printer constraints and media reasons"
    );
    Ok(())
}

pub fn check(current: &Identity) -> Result<Option<Offer>> {
    let current_version = (Version::parse(&current.labelize_version)?, current.revision);
    let client = agent(Duration::from_secs(20));
    let mut candidates = Vec::new();
    for page in 1..=17 {
        let mut response = client.get(&format!("https://api.github.com/repos/GOODBOY008/labelize-studio/releases?per_page=30&page={page}"))
            .header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", "2022-11-28").call()
            .context("Could not check Labelize engines (offline, rate limited, or timed out)")?;
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 2 * 1024 * 1024,
            "Engine releases response is too large"
        );
        let releases: Vec<Release> = serde_json::from_slice(&bytes)?;
        let done = releases.len() < 30;
        candidates.extend(
            releases
                .into_iter()
                .filter(|r| !r.draft && !r.prerelease)
                .filter_map(|r| {
                    parse_tag(&r.tag_name)
                        .filter(|v| *v > current_version)
                        .map(|v| (v, r))
                }),
        );
        if done {
            break;
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    for ((version, revision), release) in candidates {
        ensure!(
            release.html_url == format!("{RELEASES}/tag/{}", release.tag_name),
            "Invalid engine release page"
        );
        let target = runtime::protocol::target();
        // Missing platform packages do not make that release compatible.
        if !release
            .assets
            .iter()
            .any(|a| a.name == format!("engine-{target}.json"))
        {
            continue;
        }
        let metadata = find(&release, &format!("engine-{target}.json"), 65536)?;
        let installed: Installed =
            serde_json::from_slice(&fetch(&metadata, &AtomicBool::new(false))?)?;
        if validate_offer(&installed.identity).is_err() {
            continue;
        }
        ensure!(
            installed.identity.labelize_version == version.to_string()
                && installed.identity.revision == revision
                && installed.identity.package_id() == release.tag_name,
            "Engine release and metadata disagree"
        );
        let archive = find(
            &release,
            &format!("labelize-studio-engine-{target}.tar.gz"),
            MAX_PACKAGE,
        )?;
        let sums = find(&release, "SHA256SUMS", 65536)?;
        return Ok(Some(Offer {
            installed,
            tag: release.tag_name,
            notes: release
                .body
                .unwrap_or_default()
                .chars()
                .take(16000)
                .collect(),
            release_url: release.html_url,
            archive,
            sums,
        }));
    }
    Ok(None)
}
pub fn install(
    paths: &AppPaths,
    offer: &Offer,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> Result<String> {
    cancelled(cancel)?;
    validate_offer(&offer.installed.identity)?;
    ensure!(
        offer.tag == offer.installed.identity.package_id(),
        "Invalid engine package ID"
    );
    let _download = runtime::lock(paths, "download.lock")?;
    _download
        .try_lock_exclusive()
        .context("Another engine download is in progress")?;
    private_dir(&runtime::root(paths))?;
    let stage = tempfile::Builder::new()
        .prefix(".download-")
        .tempdir_in(runtime::root(paths))?;
    let sums = fetch(&offer.sums, cancel)?;
    let expected = manifest_digest(std::str::from_utf8(&sums)?, &offer.archive.name)?;
    ensure!(
        expected == digest(&offer.archive)?,
        "Engine checksum manifest disagrees with GitHub"
    );
    let archive_path = stage.path().join("package.tar.gz");
    let mut file = fs::File::create(&archive_path)?;
    let mut response = agent(Duration::from_secs(30 * 60))
        .get(&offer.archive.browser_download_url)
        .call()?;
    copy_verified(
        response.body_mut().as_reader(),
        &mut file,
        offer.archive.size,
        &expected,
        cancel,
        &mut progress,
    )?;
    file.sync_all()?;
    drop(file);
    install_archive(paths, &archive_path, &expected, &offer.installed, cancel)
}

/// Stage an archive against the trusted digest and manifest obtained from the
/// official release. Selection is a separate daemon operation after validation.
pub fn install_archive(
    paths: &AppPaths,
    archive_path: &Path,
    archive_sha256: &str,
    expected: &Installed,
    cancel: &AtomicBool,
) -> Result<String> {
    cancelled(cancel)?;
    expected.identity.validate()?;
    ensure!(
        fs::metadata(archive_path)?.len() <= MAX_PACKAGE
            && runtime::hash(archive_path)? == archive_sha256,
        "Engine archive checksum mismatch"
    );
    private_dir(&runtime::root(paths))?;
    let stage = tempfile::Builder::new()
        .prefix(".unpack-")
        .tempdir_in(runtime::root(paths))?;
    let unpacked = stage.path().join("unpacked");
    private_dir(&unpacked)?;
    unpack(fs::File::open(archive_path)?, &unpacked, cancel)?;
    let manifest: Installed =
        serde_json::from_slice(&runtime::read_metadata(&unpacked.join("engine.json"))?)?;
    ensure!(
        manifest.identity == expected.identity && manifest.binary_sha256 == expected.binary_sha256,
        "Downloaded engine manifest changed"
    );
    let binary = unpacked.join(runtime::BINARY);
    ensure!(
        runtime::hash(&binary)? == manifest.binary_sha256,
        "Engine executable checksum mismatch"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    }
    ensure!(
        runtime::health_check(&binary, cancel)? == manifest.identity,
        "Engine executable and manifest disagree"
    );
    atomic_write(
        &unpacked.join("installed.json"),
        &serde_json::to_vec(&manifest)?,
    )?;
    cancelled(cancel)?;
    let destination = runtime::package_dir(paths, &manifest.identity);
    if destination.exists() {
        ensure!(
            runtime::hash(&destination.join(runtime::BINARY))? == manifest.binary_sha256,
            "Existing engine package is damaged; publish a new package revision"
        );
    } else {
        fs::rename(&unpacked, &destination)?;
    }
    Ok(manifest.identity.package_id())
}
fn unpack(reader: impl Read, directory: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    let mut size = 0;
    let mut names = std::collections::HashSet::new();
    for entry in archive.entries()? {
        cancelled(cancel)?;
        let mut entry = entry?;
        let name = entry.path()?.into_owned();
        ensure!(
            names.len() < 4096 && names.insert(name.clone()),
            "Duplicate or excessive engine archive entries"
        );
        ensure!(
            !name.as_os_str().is_empty()
                && name.components().all(|c| matches!(c, Component::Normal(_)))
                && !name.to_string_lossy().contains(['\\', ':']),
            "Unsafe engine archive path"
        );
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "Engine archive contains a link or special file"
        );
        size += entry.size();
        ensure!(size <= MAX_PACKAGE, "Unpacked engine exceeds size limit");
        let destination = directory.join(&name);
        if kind.is_dir() {
            private_dir(&destination)?;
        } else {
            if let Some(parent) = destination.parent() {
                private_dir(parent)?;
            }
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(destination)?;
            std::io::copy(&mut entry, &mut file)?;
            file.sync_all()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_legacy_identity_can_be_restored_but_cannot_be_offered_as_a_job_update() {
        use runtime::protocol::{CAPABILITIES, JOB_CAPABILITIES};
        let mut identity = Identity {
            protocol: PROTOCOL,
            labelize_version: "1.15.0".into(),
            revision: 1,
            target: runtime::protocol::target().into(),
            capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
            design_versions: (1..=4).collect(),
        };
        identity.validate().unwrap();
        assert!(validate_offer(&identity).is_err());
        for cap in JOB_CAPABILITIES {
            identity.capabilities.push(cap.to_string());
        }
        identity.validate().unwrap();
        assert!(validate_offer(&identity).is_err());
        identity
            .capabilities
            .push(runtime::protocol::DIAGNOSTICS_V2.into());
        identity.validate().unwrap();
        assert!(validate_offer(&identity).is_err());
        identity
            .capabilities
            .push(runtime::protocol::DIAGNOSTICS_V3.into());
        identity.validate().unwrap();
        assert!(validate_offer(&identity).is_err());
        identity
            .capabilities
            .push(runtime::protocol::BIND_TEMPLATE_V3.into());
        identity.validate().unwrap();
        assert!(validate_offer(&identity).is_err());
        identity
            .capabilities
            .push(runtime::protocol::DIAGNOSTICS_V4.into());
        assert!(validate_offer(&identity).is_err());
        identity
            .capabilities
            .push(runtime::protocol::BIND_TEMPLATE_V4.into());
        assert!(validate_offer(&identity).is_err());
        identity
            .capabilities
            .push(runtime::protocol::DEVICE_CAPABILITIES_V1.into());
        assert!(validate_offer(&identity).is_err());
        identity
            .capabilities
            .push(runtime::protocol::JOB_REASONS_V1.into());
        validate_offer(&identity).unwrap();
        identity.protocol += 1;
        assert!(validate_offer(&identity).is_err());
    }

    #[test]
    fn channel_tags_cannot_be_confused_with_application_or_prerelease_versions() {
        assert_eq!(
            parse_tag("engine-p1-v1.14.0-r2"),
            Some((Version::new(1, 14, 0), 2))
        );
        for tag in [
            "v1.14.0",
            "engine-p2-v1.14.0-r1",
            "engine-p1-v1.14.0-rc.1-r1",
            "engine-p1-v1.14.0-r0",
            "engine-p1-v../r1",
        ] {
            assert!(parse_tag(tag).is_none(), "{tag}");
        }
    }
    fn archive(link: bool, duplicate: bool) -> Vec<u8> {
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut archive = tar::Builder::new(gzip);
        let mut header = tar::Header::new_gnu();
        header.set_size(if link { 0 } else { 4 });
        header.set_mode(0o600);
        if link {
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_link_name("../outside").unwrap();
        }
        header.set_cksum();
        archive
            .append_data(
                &mut header,
                "engine.json",
                if link { &b""[..] } else { &b"test"[..] },
            )
            .unwrap();
        if duplicate {
            archive
                .append_data(&mut header, "engine.json", &b"test"[..])
                .unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }
    #[test]
    fn extraction_rejects_links_duplicates_and_cancellation() {
        for (link, duplicate, cancelled) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let temp = tempfile::tempdir().unwrap();
            assert!(unpack(
                &archive(link, duplicate)[..],
                temp.path(),
                &AtomicBool::new(cancelled)
            )
            .is_err());
            assert!(!temp.path().parent().unwrap().join("outside").exists());
        }
        let temp = tempfile::tempdir().unwrap();
        unpack(
            &archive(false, false)[..],
            temp.path(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(fs::read(temp.path().join("engine.json")).unwrap(), b"test");
    }
    #[test]
    fn engine_releases_never_enter_the_full_installer_flow() {
        let release = Release {
            tag_name: "engine-p1-v9.0.0-r1".into(),
            html_url: "invalid".into(),
            body: None,
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        };
        assert!(
            super::super::select_release(release, "0.6.0", super::super::Target::MacArm)
                .unwrap()
                .is_none()
        );
    }
}
