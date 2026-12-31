//! Protocol 1 deliberately carries portable documents and settings, never Rust ASTs or database handles.
use crate::{document::DocumentKind, Settings};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PROTOCOL: u32 = 1;
// Optional protocol-1 extension. Keep the original six operations sufficient
// for documents that have not opted into the new media policy.
pub const JOB_CAPABILITIES: &[&str] = &["job_media_v1", "job_diagnostics_v1"];
pub const DIAGNOSTICS_V2: &str = "job_diagnostics_v2";
pub const DIAGNOSTICS_V4: &str = "job_diagnostics_v4";
pub const DIAGNOSTICS_V3: &str = "job_diagnostics_v3";
pub const DECLARED_COPIES: &str = "job_declared_copies_v1";
pub const BIND_TEMPLATE_V3: &str = "bind_template_v3";
mod coverage;
pub use coverage::*;
mod feedback;
pub use feedback::*;
mod device;
pub use device::*;
mod template;
pub use template::*;
mod quality;
pub use quality::*;
mod integrity;
pub use integrity::*;
pub mod job_v2;
pub use job_v2::*;
pub mod job;
pub use job::*;
pub const CAPABILITIES: &[&str] = &[
    "detect",
    "render",
    "vector_pdf",
    "preview",
    "design_zpl",
    "export_template",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub protocol: u32,
    pub labelize_version: String,
    pub revision: u32,
    pub target: String,
    pub capabilities: Vec<String>,
    pub design_versions: Vec<u32>,
}
impl Identity {
    pub fn package_id(&self) -> String {
        format!(
            "engine-p{}-v{}-r{}",
            self.protocol, self.labelize_version, self.revision
        )
    }
    pub fn supports_jobs(&self) -> bool {
        JOB_CAPABILITIES
            .iter()
            .all(|cap| self.capabilities.iter().any(|v| v == cap))
    }
    pub fn supports_diagnostics_v2(&self) -> bool {
        self.supports_jobs() && self.capabilities.iter().any(|c| c == DIAGNOSTICS_V2)
    }
    pub fn supports_diagnostics_v4(&self) -> bool {
        self.supports_diagnostics_v3() && self.capabilities.iter().any(|c| c == DIAGNOSTICS_V4)
    }
    pub fn supports_diagnostics_v3(&self) -> bool {
        self.supports_diagnostics_v2() && self.capabilities.iter().any(|c| c == DIAGNOSTICS_V3)
    }
    // Job reports and filling a template without a legacy render are separate
    // operations. Earlier v3 adapters only provide the former.
    pub fn supports_declared_copies(&self) -> bool {
        self.supports_diagnostics_v3() && self.capabilities.iter().any(|c| c == DECLARED_COPIES)
    }
    pub fn supports_device_capabilities(&self) -> bool {
        self.capabilities
            .iter()
            .any(|c| c == DEVICE_CAPABILITIES_V1)
    }
    pub fn supports_job_reasons(&self) -> bool {
        self.supports_diagnostics_v4() && self.capabilities.iter().any(|c| c == JOB_REASONS_V1)
    }
    pub fn supports_field_origins(&self) -> bool {
        self.supports_diagnostics_v4() && self.capabilities.iter().any(|c| c == BIND_TEMPLATE_V4)
    }
    pub fn supports_template_binding(&self) -> bool {
        self.supports_diagnostics_v3() && self.capabilities.iter().any(|c| c == BIND_TEMPLATE_V3)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.capabilities.iter().all(|c| match c.as_str() {
                DEVICE_FEEDBACK_V1 => self.supports_device_feedback(),
                DESIGN_OUTPUT => self.supports_design_output(),
                BOUND_OUTPUT => self.supports_bound_output(),
                TEMPLATE_EXPORT => self.supports_template_export(),
                _ => true,
            }),
            "Design output capabilities lack required diagnostics or binding"
        );
        ensure!(
            !self.capabilities.iter().any(|c| c == JOB_REASONS_V1)
                || self.supports_diagnostics_v4(),
            "Job reasons require version 4 diagnostics"
        );
        ensure!(
            !self.capabilities.iter().any(|c| c == BIND_TEMPLATE_V4)
                || self.supports_diagnostics_v4(),
            "Field origins require version 4 diagnostics"
        );
        ensure!(
            !self.capabilities.iter().any(|c| c == DECLARED_COPIES)
                || self.supports_diagnostics_v3(),
            "Declared copies require version 3 diagnostics"
        );
        ensure!(
            !self.capabilities.iter().any(|c| c == BIND_TEMPLATE_V3)
                || self.supports_diagnostics_v3(),
            "Template binding requires version 3 diagnostics"
        );
        ensure!(
            !self.capabilities.iter().any(|c| c == DIAGNOSTICS_V4)
                || self.supports_diagnostics_v3(),
            "Version 4 diagnostics require version 3 integrity checks"
        );
        ensure!(
            !self.capabilities.iter().any(|c| c == DIAGNOSTICS_V3)
                || self.supports_diagnostics_v2(),
            "Version 3 diagnostics require the version 2 job protocol"
        );
        ensure!(
            !self.capabilities.iter().any(|c| c == DIAGNOSTICS_V2) || self.supports_jobs(),
            "Version 2 diagnostics require the job protocol"
        );
        ensure!(
            self.supports_jobs()
                || !self
                    .capabilities
                    .iter()
                    .any(|cap| JOB_CAPABILITIES.contains(&cap.as_str())),
            "Incomplete job capabilities"
        );
        ensure!(
            self.protocol == PROTOCOL && self.revision > 0,
            "Incompatible engine protocol"
        );
        ensure!(
            self.target == target(),
            "Engine platform does not match Studio"
        );
        ensure!(
            self.labelize_version.len() <= 64
                && self
                    .labelize_version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)),
            "Invalid engine version"
        );
        ensure!(
            CAPABILITIES
                .iter()
                .all(|c| self.capabilities.iter().any(|v| v == c)),
            "Engine is missing required capabilities"
        );
        ensure!(
            (1..=4).all(|v| self.design_versions.contains(&v)),
            "Engine cannot read existing design documents"
        );
        Ok(())
    }
}
pub fn target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else {
        "unsupported"
    }
}

#[derive(Serialize, Deserialize)]
pub struct Envelope {
    pub protocol: u32,
    pub operation: Operation,
    /// Only ask a capable engine for the extended fields. A legacy
    /// envelope must always get the old successful reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_feedback: Option<u8>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Operation {
    DeviceCapabilitiesV1 {
        query: DeviceQuery,
    },
    RenderExplainedJobV4 {
        request: Box<JobRequestV2>,
        map_sha256: Option<String>,
    },
    BindTemplateV4 {
        request: PathBuf,
        directory: PathBuf,
    },
    RenderBoundJobV4 {
        request: Box<JobRequestV2>,
        map_sha256: String,
    },
    /// Fill and validate variables without rendering through a legacy path.
    BindTemplateV3 {
        request: PathBuf,
        directory: PathBuf,
    },
    PrepareTemplateV1 {
        input: PathBuf,
        language: String,
        dpmm: i32,
        directory: PathBuf,
    },
    BindDesignV1 {
        request: PathBuf,
        directory: PathBuf,
    },
    RenderBoundV1 {
        request: Box<JobRequestV2>,
        map_sha256: String,
    },
    RenderDesignV1 {
        request: Box<JobRequestV2>,
    },
    RenderJobV4 {
        request: Box<JobRequestV2>,
    },
    RenderJobV3 {
        request: Box<JobRequestV2>,
    },
    RenderJobV2 {
        request: Box<JobRequestV2>,
    },
    RenderJobV1 {
        request: Box<JobRequest>,
    },
    Detect {
        input: PathBuf,
        source_name: PathBuf,
    },
    Render {
        input: PathBuf,
        kind: DocumentKind,
        settings: Settings,
        directory: PathBuf,
    },
    VectorPdf {
        input: PathBuf,
        kind: DocumentKind,
        settings: Settings,
        output: PathBuf,
    },
    Preview {
        request: PathBuf,
        directory: PathBuf,
    },
    DesignZpl {
        input: PathBuf,
        dpmm: i32,
        output: PathBuf,
    },
    ExportTemplate {
        input: PathBuf,
        language: String,
        dpmm: i32,
        output: PathBuf,
    },
}
#[derive(Serialize, Deserialize)]
pub struct Response {
    pub engine: Identity,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_issues: Vec<LocatedIssue>,
}
#[derive(Serialize, Deserialize)]
pub struct PageArtifact {
    pub file: PathBuf,
    pub width_mm: f64,
    pub height_mm: f64,
    pub dpi_x: f64,
    pub dpi_y: f64,
}
