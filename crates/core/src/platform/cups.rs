#[cfg(target_os = "linux")]
use super::linux::run_lpadmin_as_admin;
#[cfg(target_os = "macos")]
use super::macos::run_lpadmin_as_admin;
use super::{sibling_binary, QUEUE_NAME};
use crate::{PlatformStatus, Settings};
use anyhow::{ensure, Result};
use std::process::Command;

const LPADMIN: &str = "/usr/sbin/lpadmin";

pub(super) fn diagnostics(status: &mut PlatformStatus) {
    status.queue_installed = queue_installed();
    if !sibling_binary("labelize-printer-ipp").is_ok_and(|path| path.is_file()) {
        status.notes.push(
            "IPP adapter is missing. Run bash scripts/build/native.sh or install the complete package."
                .into(),
        );
    }
}

pub(super) fn install_queue(settings: &Settings) -> Result<()> {
    check_registration(settings)?;
    let url = format!("ipp://127.0.0.1:{}/ipp/print", settings.ipp_port);
    lpadmin(&[
        "-p",
        QUEUE_NAME,
        "-E",
        "-v",
        &url,
        "-m",
        "everywhere",
        "-D",
        "Labelize Printer",
        "-o",
        "printer-is-shared=false",
        "-o",
        "printer-error-policy=retry-job",
    ])
}

pub(super) fn uninstall_queue(settings: &Settings) -> Result<()> {
    if check_registration(settings)? {
        lpadmin(&["-x", QUEUE_NAME])?;
    }
    Ok(())
}

fn queue_installed() -> bool {
    Command::new("lpstat")
        .args(["-p", QUEUE_NAME])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn matches_endpoint(uri: &str, settings: &Settings) -> bool {
    settings.setup_complete && uri == format!("ipp://127.0.0.1:{}/ipp/print", settings.ipp_port)
}

fn registered_uri() -> Result<Option<String>> {
    let result = Command::new("lpstat")
        .env("LC_ALL", "C")
        .args(["-v", QUEUE_NAME])
        .output()?;
    if !result.status.success() {
        let message = String::from_utf8_lossy(&result.stderr).to_lowercase();
        // A failed scheduler or permissions check cannot prove absence.
        if message.contains("does not exist")
            || message.contains("no destinations")
            || message.contains("unknown destination")
            || message.contains("invalid destination")
        {
            return Ok(None);
        }
        let listing = Command::new("lpstat")
            .env("LC_ALL", "C")
            .arg("-v")
            .output()?;
        ensure!(
            listing.status.success()
                && !String::from_utf8_lossy(&listing.stdout).contains(QUEUE_NAME),
            "Cannot verify the system print queue"
        );
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&result.stdout);
    let prefix = format!("device for {QUEUE_NAME}: ");
    let uri = text.trim().strip_prefix(&prefix).unwrap_or_default();
    ensure!(
        !uri.is_empty() && !uri.contains('\n'),
        "Unexpected system printer status"
    );
    Ok(Some(uri.into()))
}

pub(super) fn has_managed_queue(settings: &Settings) -> Result<bool> {
    Ok(registered_uri()?.is_some_and(|uri| matches_endpoint(&uri, settings)))
}

fn check_registration(settings: &Settings) -> Result<bool> {
    let Some(uri) = registered_uri()? else {
        return Ok(false);
    };
    ensure!(
        matches_endpoint(&uri, settings),
        "A different printer already uses the LabelizePrinter queue name"
    );
    Ok(true)
}

fn lpadmin(args: &[&str]) -> Result<()> {
    if !Command::new(LPADMIN)
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
    {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        run_lpadmin_as_admin(LPADMIN, args)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_queue_must_match_the_saved_endpoint_and_the_enabling_profile() {
        let mut s = Settings::default();
        let actual = format!("ipp://127.0.0.1:{}/ipp/print", s.ipp_port);
        assert!(!matches_endpoint(&actual, &s));
        s.setup_complete = true;
        assert!(matches_endpoint(&actual, &s));
        for foreign in [
            "ipp://127.0.0.1:12345/ipp/print",
            "ipp://example.com:8631/ipp/print",
            "ipp://127.0.0.1:8631/other/ipp/print",
        ] {
            assert!(!matches_endpoint(foreign, &s));
        }
    }
}
