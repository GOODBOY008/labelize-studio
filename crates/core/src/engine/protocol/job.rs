//! Portable metadata for the optional, capability-gated print job operation.
use crate::{document::DocumentKind, validate_media, validate_pixels, Settings, MAX_PAGES};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{ops::Range, path::PathBuf};

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperMode {
    /// Historical document without an explicit paper choice.
    #[default]
    Compatible,
    Follow,
    Fixed,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobPolicy {
    pub paper: PaperMode,
    /// Omit the default in protocol messages and existing approval digests.
    #[serde(default, skip_serializing_if = "is_false")]
    pub declared_copies: bool,
    pub clock_unix_ms: Option<i64>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl JobPolicy {
    pub fn is_legacy(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOutput {
    Inspect,
    Preview,
    Render,
    VectorPdf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest {
    pub input: PathBuf,
    pub directory: PathBuf,
    pub kind: DocumentKind,
    pub settings: Settings,
    pub policy: JobPolicy,
    pub output: JobOutput,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaSource {
    Declared,
    Inherited,
    Fallback,
    Fixed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobWarning {
    pub code: String,
    pub page: usize,
    pub bytes: Option<Range<usize>>,
    pub declaration: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobPage {
    pub number: usize,
    pub format: usize,
    pub copy: usize,
    pub copies: usize,
    pub file: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub width_mm: f64,
    pub height_mm: f64,
    pub width_source: MediaSource,
    pub height_source: MediaSource,
    pub declared_width_mm: Option<f64>,
    pub declared_height_mm: Option<f64>,
    pub warnings: Vec<JobWarning>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobReport {
    pub version: u32,
    pub kind: DocumentKind,
    pub policy: JobPolicy,
    pub output: JobOutput,
    pub pages: Vec<JobPage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobFailure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<Box<super::FailureContext>>,
    pub code: String,
    pub page: Option<usize>,
    pub bytes: Option<Range<usize>>,
    pub message: String,
}

impl std::fmt::Display for JobFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(page) = self.page {
            write!(f, "Page {page} · ")?;
        }
        f.write_str(&self.message)
    }
}
impl std::error::Error for JobFailure {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobReply {
    Ready(JobReport),
    Rejected(JobFailure),
}

impl JobReport {
    pub fn warnings(&self) -> impl Iterator<Item = &JobWarning> {
        self.pages.iter().flat_map(|p| &p.warnings)
    }

    pub fn validate(&self, request: &JobRequest) -> Result<()> {
        request.settings.validate_for(Some(request.kind))?;
        ensure!(
            self.version == 1
                && self.kind == request.kind
                && self.policy == request.policy
                && self.output == request.output,
            "Engine did not apply the requested paper policy"
        );
        ensure!(
            (1..=MAX_PAGES).contains(&self.pages.len()),
            "Invalid engine page count"
        );
        let mut total = 0_u64;
        let mut format = 0;
        let mut previous: Option<&JobPage> = None;
        for (i, page) in self.pages.iter().enumerate() {
            if page.copy == 1 {
                ensure!(
                    previous.is_none_or(|p| p.copy == p.copies),
                    "Incomplete engine copy sequence"
                );
                format += 1;
            } else {
                ensure!(
                    previous.is_some_and(|p| p.copy + 1 == page.copy && p.copies == page.copies),
                    "Invalid engine copy sequence"
                );
            }
            ensure!(
                page.number == i + 1
                    && page.format == format
                    && page.copy >= 1
                    && page.copy <= page.copies
                    && page.copies <= MAX_PAGES,
                "Invalid engine page order"
            );
            previous = Some(page);
            validate_media(page.width_mm, page.height_mm)?;
            validate_pixels(page.width, page.height)?;
            let settings = &request.settings;
            for (size, declared, configured, source, pixels) in [
                (
                    page.width_mm,
                    page.declared_width_mm,
                    settings.width_mm,
                    page.width_source,
                    page.width,
                ),
                (
                    page.height_mm,
                    page.declared_height_mm,
                    settings.height_mm,
                    page.height_source,
                    page.height,
                ),
            ] {
                ensure!(
                    declared.is_none_or(|v| v.is_finite() && v > 0.),
                    "Invalid declared media"
                );
                ensure!(
                    (source == MediaSource::Fixed) == (self.policy.paper == PaperMode::Fixed),
                    "Engine selected the wrong paper mode"
                );
                let expected = match source {
                    MediaSource::Fixed => Some(configured),
                    MediaSource::Fallback => declared.is_none().then_some(configured),
                    MediaSource::Declared | MediaSource::Inherited => declared,
                };
                ensure!(
                    expected.is_some_and(|n| (n - size).abs() < 1e-8),
                    "Inconsistent engine media"
                );
                let dots = size * settings.dpmm as f64;
                let scale = f64::from(settings.output_scale());
                // Match Labelize's canvas_dots boundary. Only floating-point
                // noise around an integral dot is allowed to round down.
                let expected = if (dots - dots.round()).abs() <= dots.abs() * f64::EPSILON * 4. {
                    dots.round()
                } else {
                    dots.ceil()
                };
                ensure!(
                    f64::from(pixels) == expected * scale,
                    "Invalid engine pixel dimensions"
                );
            }
            if self.output == JobOutput::Preview {
                total += u64::from(page.width) * u64::from(page.height);
                ensure!(total <= 128 * 1024 * 1024, "Preview exceeds 128 Mi pixels");
            }
            let expected = matches!(self.output, JobOutput::Preview | JobOutput::Render)
                .then(|| PathBuf::from(format!("page-{}.png", i + 1)));
            ensure!(page.file == expected, "Unexpected engine output path");
            ensure!(
                page.warnings.len() <= 64
                    && page.warnings.iter().all(|d| d.page == page.number
                        && !d.code.is_empty()
                        && d.code.len() <= 96
                        && d.message.len() <= 1024
                        && d.bytes.as_ref().is_none_or(
                            |b| b.start <= b.end && b.end <= crate::MAX_INPUT_BYTES as usize
                        )
                        && d.declaration.as_ref().is_none_or(|v| v.len() <= 384)),
                "Invalid engine diagnostics"
            );
        }
        ensure!(
            previous.is_some_and(|p| p.copy == p.copies),
            "Missing final copy"
        );
        Ok(())
    }
}
