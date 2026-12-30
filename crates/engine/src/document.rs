//! Shared document types and input handling for jobs and previews.
use crate::{Settings, MAX_INPUT_BYTES};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

mod job;
mod job_v2;
mod renderer;
pub use job::render_job;
pub use job_v2::{render_job_v2, render_job_v3, render_job_v4};
pub use renderer::{
    bind_template, check_input_format, detect, parse, preview, render, vector_pdf,
    UnsupportedBarTender,
};
mod template;
pub(crate) use job_v2::{render_bound, render_bound_design, render_explained};
pub(crate) use template::{bind_design, bind_template_v4};
mod masks;
pub(crate) mod proofs;
pub use template::{TemplateRecord, TemplateReport, FILLED_JOB, TEMPLATE_REPORT};

pub use labelize_printer_core::document::DocumentKind;
pub fn read_input(path: &Path) -> Result<Vec<u8>> {
    let file = fs::File::open(path).context("Cannot open label file")?;
    ensure!(file.metadata()?.is_file(), "Choose a regular file");
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_INPUT_BYTES,
        "Input must be 1 byte to 64 MiB"
    );
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
pub struct PreviewRequest {
    pub input: PathBuf,
    pub kind: DocumentKind,
    pub settings: Settings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<TemplateRecord>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewPage {
    pub file: PathBuf,
    pub width_mm: f64,
    pub height_mm: f64,
    pub width: u32,
    pub height: u32,
}
