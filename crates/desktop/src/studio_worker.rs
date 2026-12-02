use anyhow::{bail, Result};
use labelize_printer_core::{
    document::{
        DocumentKind, PreviewPage, PreviewRequest, TemplateRecord, TemplateReport, FILLED_JOB,
        TEMPLATE_REPORT,
    },
    engine::protocol::Identity,
    ipc,
    paths::{atomic_write, private_dir},
    platform, AppPaths, JobRecord, JobState, Request, Settings, WORKER_TIMEOUT_SECONDS,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

pub struct Preview {
    pub directory: Arc<tempfile::TempDir>,
    pub pages: Vec<PreviewPage>,
    pub template: Option<TemplateReport>,
    pub engine: Identity,
}

pub fn preview(
    paths: &AppPaths,
    bytes: Vec<u8>,
    kind: DocumentKind,
    settings: Settings,
    template: Option<TemplateRecord>,
    cancelled: Arc<AtomicBool>,
) -> Result<Preview> {
    anyhow::ensure!(!cancelled.load(Ordering::Acquire), "Preview cancelled");
    let cache = paths.root.join("previews");
    private_dir(&cache)?;
    let engine = labelize_printer_core::engine::Client::new(paths)?;
    let directory = tempfile::Builder::new()
        .prefix(&format!("{}-", engine.identity.package_id()))
        .tempdir_in(cache)?;
    let input = directory.path().join("input");
    atomic_write(&input, &bytes)?;
    let request_path = directory.path().join("request.json");
    let has_template = template.is_some();
    atomic_write(
        &request_path,
        &serde_json::to_vec(&PreviewRequest {
            input,
            kind,
            settings,
            template,
        })?,
    )?;
    let value = engine.call(
        labelize_printer_core::engine::protocol::Operation::Preview {
            request: request_path,
            directory: directory.path().into(),
        },
        Some(&cancelled),
    )?;
    let pages: Vec<PreviewPage> = serde_json::from_value(value)?;
    anyhow::ensure!(
        pages.len() <= labelize_printer_core::MAX_PAGES,
        "Invalid engine page count"
    );
    for page in &pages {
        labelize_printer_core::validate_pixels(page.width, page.height)?;
        labelize_printer_core::validate_media(page.width_mm, page.height_mm)?;
        anyhow::ensure!(
            page.file.components().count() == 1
                && page.file.file_name().is_some()
                && !page.file.is_absolute(),
            "Invalid engine preview path"
        );
    }
    let template = if has_template {
        Some(serde_json::from_slice(&fs::read(
            directory.path().join(TEMPLATE_REPORT),
        )?)?)
    } else {
        None
    };
    Ok(Preview {
        directory: Arc::new(directory),
        pages,
        template,
        engine: engine.identity.clone(),
    })
}

pub fn export_template(
    paths: &AppPaths,
    bytes: Vec<u8>,
    language: labelize_printer_core::design::TemplateLanguage,
    dpmm: i32,
) -> Result<Vec<u8>> {
    labelize_printer_core::engine::Client::new(paths)?.export_template(&bytes, language, dpmm)
}

pub enum ExportInput {
    Source {
        bytes: Vec<u8>,
        preview_engine: Option<Identity>,
    },
    Filled(Arc<tempfile::TempDir>, Identity),
}

impl ExportInput {
    fn stage(self, input: &Path, active_engine: &Identity) -> Result<Identity> {
        match self {
            Self::Source {
                bytes,
                preview_engine,
            } => {
                atomic_write(input, &bytes)?;
                Ok(preview_engine.unwrap_or_else(|| active_engine.clone()))
            }
            Self::Filled(preview, expected) => {
                anyhow::ensure!(
                    active_engine == &expected,
                    "Labelize engine changed; refresh the parameter preview before exporting"
                );
                fs::copy(preview.path().join(FILLED_JOB), input)?;
                Ok(expected)
            }
        }
    }
}

pub fn submit(
    paths: &AppPaths,
    source: ExportInput,
    kind: DocumentKind,
    settings: Settings,
    title: String,
) -> Result<JobRecord> {
    platform::ensure_daemon(paths)?;
    let engine = labelize_printer_core::engine::Client::new(paths)?;
    let directory = tempfile::Builder::new()
        .prefix("document-")
        .tempdir_in(paths.root.join("incoming"))?;
    let input = directory.path().join("input");
    let selected = source.stage(&input, &engine.identity)?;
    let job: JobRecord = ipc::request(
        paths,
        Request::SubmitDocument {
            engine: Some(selected),
            path: input,
            title,
            language: kind,
            settings,
        },
    )?
    .decode()?;
    // The daemon has durably copied the input before responding. Closing the
    // desktop after submission cannot interrupt this output job.
    drop(directory);
    Ok(job)
}

pub fn wait_for_output(paths: &AppPaths, id: String) -> Result<Vec<PathBuf>> {
    let start = Instant::now();
    loop {
        let job: JobRecord = ipc::request(paths, Request::Job { id: id.clone() })?.decode()?;
        match job.state {
            JobState::Saved => return Ok(job.output_files),
            JobState::Failed => bail!("{}", job.error.unwrap_or_else(|| "Output failed".into())),
            _ => {}
        }
        if start.elapsed() > Duration::from_secs(WORKER_TIMEOUT_SECONDS + 30) {
            bail!("The job is still in the background queue. Check Recent jobs before submitting again.");
        }
        thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use labelize_printer_core::engine::protocol::{target, CAPABILITIES, PROTOCOL};

    #[test]
    fn source_submission_keeps_the_preview_engine_across_an_activation() {
        let preview_engine = Identity {
            protocol: PROTOCOL,
            labelize_version: "1.13.0".into(),
            revision: 1,
            target: target().into(),
            capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
            design_versions: (1..=4).collect(),
        };
        let current = Identity {
            revision: 2,
            ..preview_engine.clone()
        };
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("input");
        let bytes = b"^XA^FO20,20^FDpreviewed^FS^XZ";

        for (preview, expected) in [
            (Some(preview_engine.clone()), &preview_engine),
            (None, &current),
        ] {
            let source = ExportInput::Source {
                bytes: bytes.to_vec(),
                preview_engine: preview,
            };
            let selected = source.stage(&input, &current).unwrap();
            assert_eq!(&selected, expected);
            assert_eq!(fs::read(&input).unwrap(), bytes);
        }
    }
}
