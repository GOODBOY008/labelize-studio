use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PAGES: usize = 1000;
pub const MAX_PAGE_PIXELS: u64 = 16 * 1024 * 1024;
pub const RAW_IDLE_TIMEOUT_SECONDS: u64 = 30;
pub const WORKER_TIMEOUT_SECONDS: u64 = 300;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    Pdf,
    Png,
    Zpl,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    #[default]
    Raster,
    Vector,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    #[serde(
        default,
        skip_serializing_if = "crate::engine::protocol::JobPolicy::is_legacy"
    )]
    pub job_policy: crate::engine::protocol::JobPolicy,
    pub output_dir: PathBuf,
    pub format: OutputFormat,
    #[serde(default)]
    pub render_mode: RenderMode,
    #[serde(default)]
    pub antialias: bool,
    /// PNG pixels per source dot in vector mode. PDF keeps its physical size.
    #[serde(default = "default_png_scale")]
    pub png_scale: u32,
    pub width_mm: f64,
    pub height_mm: f64,
    pub dpmm: i32,
    pub raw_port: u16,
    pub ipp_port: u16,
    pub autostart: bool,
    pub setup_complete: bool,
    pub windows_driver: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        let output_dir = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(|p| p.to_path_buf()))
            .or_else(|| directories::UserDirs::new().map(|d| d.home_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Labelize");
        Self {
            output_dir,
            job_policy: Default::default(),
            format: OutputFormat::Pdf,
            render_mode: RenderMode::Raster,
            antialias: false,
            png_scale: 1,
            width_mm: 102.0,
            height_mm: 152.0,
            dpmm: 8,
            raw_port: 9100,
            ipp_port: 8631,
            autostart: false,
            setup_complete: false,
            windows_driver: None,
        }
    }
}

impl Settings {
    pub fn output_scale(&self) -> u32 {
        if self.render_mode == RenderMode::Vector && self.format == OutputFormat::Png {
            self.png_scale
        } else {
            1
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !self.output_dir.is_absolute() {
            bail!("Output directory must be an absolute path");
        }
        if ![8, 12].contains(&self.dpmm) {
            bail!("Resolution must be 8 or 12 dots/mm");
        }
        if !(1..=4).contains(&self.png_scale) {
            bail!("PNG scale must be between 1 and 4");
        }
        validate_media(self.width_mm, self.height_mm)?;
        validate_pixels(
            (self.width_mm * self.dpmm as f64).ceil() as u32,
            (self.height_mm * self.dpmm as f64).ceil() as u32,
        )?;
        if self.raw_port < 1024 || self.ipp_port < 1024 || self.raw_port == self.ipp_port {
            bail!("Choose distinct RAW and IPP ports between 1024 and 65535");
        }
        Ok(())
    }

    /// A missing document kind denotes the system print queue.
    pub fn validate_for(&self, document: Option<crate::document::DocumentKind>) -> Result<()> {
        if self.format == OutputFormat::Zpl
            && document != Some(crate::document::DocumentKind::Design)
        {
            bail!("ZPL export requires a design document");
        }
        self.validate()
    }
}

fn default_png_scale() -> u32 {
    1
}

pub fn validate_media(width: f64, height: f64) -> Result<()> {
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || width > 4000.0
        || height > 4000.0
    {
        bail!("Invalid physical page dimensions");
    }
    Ok(())
}

pub fn validate_pixels(width: u32, height: u32) -> Result<()> {
    if width == 0
        || height == 0
        || width > 32000
        || height > 32000
        || u64::from(width) * u64::from(height) > MAX_PAGE_PIXELS
    {
        bail!("Page exceeds the 32000-dot / 16-Mipixel canvas limit");
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RasterPage {
    pub file: PathBuf,
    pub width_mm: f64,
    pub height_mm: f64,
    pub dpi_x: f64,
    pub dpi_y: f64,
}

/// PAPPL supplies final physical page order. Copies have already been expanded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RasterManifest {
    #[serde(default)]
    pub job_id: Option<String>,
    pub title: String,
    pub source_job_id: String,
    #[serde(default)]
    pub error: Option<String>,
    pub pages: Vec<RasterPage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrintJobInput {
    Zpl {
        file: PathBuf,
    },
    LabelFile {
        file: PathBuf,
        language: crate::document::DocumentKind,
    },
    RasterPages {
        pages: Vec<RasterPage>,
    },
}

impl PrintJobInput {
    pub fn validate_paths(&self) -> Result<()> {
        let check = |file: &std::path::Path| {
            anyhow::ensure!(
                file.file_name() == Some(file.as_os_str()),
                "Invalid job input path"
            );
            Ok(())
        };
        match self {
            Self::Zpl { file } | Self::LabelFile { file, .. } => check(file),
            Self::RasterPages { pages } => pages.iter().try_for_each(|p| check(&p.file)),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Receiving,
    Queued,
    Processing,
    Held,
    Committing,
    Cancelled,
    Saved,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldReason {
    Approval,
    Dependency,
    VerifyDelivery,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lifecycle {
    /// Zero denotes a pre-migration record with no commit protocol.
    pub version: u32,
    pub revision: u64,
    pub request_fingerprint: Option<String>,
    pub input_sha256: Option<String>,
    pub hold: Option<HoldReason>,
    pub warnings: Vec<crate::approval::Notice>,
    /// A random token binds a child to the specific attempt that started it.
    pub attempt: Option<String>,
    pub automatic_retries: u32,
    pub delivery_generation: u32,
    pub target: Option<crate::delivery::Target>,
    pub decisions: Vec<DecisionRecord>,
    pub intent: Option<CommitIntent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<Box<crate::document::JobProblem>>,
    /// Digests of the original template and typed record. Keep the values private.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<crate::approval::TemplateBinding>,
    pub warning_key: Option<String>,
    pub approval: Option<String>,
    /// Only a bounded reference is carried by history snapshots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<crate::approval::ReportRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<crate::approval::Confirmation>,
}

/// The desktop allocates the UUID before sending. It also serves as the job
/// primary key, so a lost reply cannot turn a resend into another job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentSubmission {
    /// A checked design compiled into printer bytes. Required even for a
    /// background submission with no interactive confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_design: Option<crate::approval::TemplateBinding>,
    pub id: String,
    pub title: String,
    pub language: crate::document::DocumentKind,
    pub settings: Settings,
    pub engine: crate::engine::protocol::Identity,
    pub input_sha256: String,
    #[serde(default)]
    pub approval: Option<String>,
    // Omit on legacy requests to keep their submission fingerprints stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<crate::approval::Confirmation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JobRecord {
    #[serde(default)]
    pub lifecycle: Lifecycle,
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub state: JobState,
    pub source: String,
    pub input: PrintJobInput,
    pub settings: Settings,
    pub transport_complete: bool,
    pub page_count: usize,
    pub output_files: Vec<PathBuf>,
    pub error: Option<String>,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<crate::engine::protocol::Identity>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitIntent {
    pub attempt: String,
    pub directory: PathBuf,
    pub receipt_sha256: String,
    pub file_count: usize,
    pub page_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileProof {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputReceipt {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub attempt: String,
    #[serde(default)]
    pub attempt_number: u32,
    #[serde(default)]
    pub input_sha256: String,
    #[serde(default)]
    pub snapshot_sha256: String,
    #[serde(default)]
    pub manifest: Vec<FileProof>,
    pub job_id: String,
    pub page_count: usize,
    pub files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<crate::engine::protocol::Identity>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PlatformStatus {
    pub queue_installed: bool,
    pub autostart_installed: bool,
    pub ipp_running: bool,
    pub windows_drivers: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    #[serde(default)]
    pub notices: RecoverySummary,
    pub version: String,
    #[serde(default)]
    pub engine: Option<crate::engine::Status>,
    pub settings: Settings,
    pub jobs: Vec<JobRecord>,
    #[serde(default)]
    pub held_count: usize,
    #[serde(default)]
    pub job_total: usize,
    #[serde(default)]
    pub job_offset: usize,
    #[serde(default)]
    pub job_filter: JobFilter,
    pub raw_listening: bool,
    pub platform: PlatformStatus,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobFilter {
    #[default]
    All,
    Active,
    Saved,
    Failed,
    Held,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Cancel,
    /// The operator restored the saved engine or destination.
    ResumeOriginal,
    /// User-initiated retry with the currently selected engine.
    RetryCurrent,
    ConfirmDelivered,
    Reissue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub at: String,
    pub decision: Decision,
    pub attempt: Option<String>,
    pub engine: Option<crate::engine::protocol::Identity>,
    pub previous_intent: Option<CommitIntent>,
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<crate::approval::Confirmation>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RecoverySummary {
    pub through: u64,
    pub resumed: usize,
    pub reconciled: usize,
    pub interrupted: usize,
    pub approval: usize,
    pub verify: usize,
    pub dependency: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JobList {
    pub total: usize,
    pub held: usize,
    pub offset: usize,
    pub jobs: Vec<JobRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Request {
    AcknowledgeNotices {
        through: u64,
    },
    EngineStatus,
    ActivateEngine {
        package_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
    },
    RollbackEngine,
    RestoreBundledEngine,
    Status,
    RefreshPlatform,
    SaveSettings {
        settings: Settings,
    },
    SubmitZpl {
        path: PathBuf,
        title: String,
    },
    SubmitDocumentV5 {
        submission: Box<DocumentSubmission>,
    },
    SubmitDocumentV4 {
        submission: Box<DocumentSubmission>,
    },
    SubmitDocumentV3 {
        submission: Box<DocumentSubmission>,
    },
    SubmitDocumentV2 {
        submission: Box<DocumentSubmission>,
    },
    SubmitDocument {
        path: PathBuf,
        title: String,
        language: crate::document::DocumentKind,
        settings: Settings,
        #[serde(default)]
        engine: Option<crate::engine::protocol::Identity>,
    },
    SubmitRaster {
        manifest: PathBuf,
    },
    BeginRaster {
        title: String,
        source: String,
    },
    AbortRaster {
        id: String,
        error: String,
    },
    Job {
        id: String,
    },
    Jobs {
        filter: JobFilter,
        offset: usize,
    },
    JobReport {
        id: String,
        revision: u64,
    },
    DecideV2 {
        id: String,
        revision: u64,
        report_id: String,
        consent: crate::approval::Consent,
    },
    Decide {
        id: String,
        revision: u64,
        decision: Decision,
    },
    Retry {
        id: String,
    },
    TestPrint,
    Install,
    Uninstall,
    PrepareUpdate {
        token: String,
    },
    CancelUpdate {
        token: String,
    },
    CommitUpdate {
        token: String,
    },
    Shutdown,
    Watch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthenticatedRequest {
    pub token: String,
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn success(value: impl Serialize) -> Self {
        Self {
            ok: true,
            data: Some(serde_json::to_value(value).expect("serializable response")),
            error: None,
        }
    }
    pub fn error(error: impl std::fmt::Display) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(error.to_string()),
        }
    }
    pub fn decode<T: serde::de::DeserializeOwned>(self) -> Result<T> {
        if !self.ok {
            bail!(
                "{}",
                self.error.unwrap_or_else(|| "Unknown daemon error".into())
            );
        }
        Ok(serde_json::from_value(
            self.data.unwrap_or(serde_json::Value::Null),
        )?)
    }
}
