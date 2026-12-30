//! Optional template binding, independent of the version 3 reply shape.
//! A private map travels with the filled bytes. It holds no template values.
use super::{DocumentKind, JobReportV2, JobRequestV2};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{fs, ops::Range, path::Path};

pub const BIND_TEMPLATE_V4: &str = "bind_template_v4";
/// Inspect-only. A fixed layer can never stand in for a filled template.
pub const FIXED_MAP_VERSION: u32 = 3;
pub const TEMPLATE_MAP: &str = "template-map.json";
pub const TEMPLATE_LAYOUT_VERSION: u32 = 1;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldRole {
    Text,
    Barcode,
    Caption,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSource {
    pub field: usize,
    pub object: Option<usize>,
    pub kind: String,
    pub role: FieldRole,
    pub template_bytes: Range<usize>,
    pub expected: Option<ExpectedArea>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundField {
    pub source: FieldSource,
    pub bytes: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateMap {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbols: Option<super::SymbolMap>,
    pub design: bool,
    pub kind: DocumentKind,
    pub dpmm: i32,
    pub source_sha256: String,
    pub values_sha256: String,
    pub template_sha256: String,
    pub template_len: usize,
    pub input_sha256: String,
    pub input_len: usize,
    pub fields: Vec<BoundField>,
}

impl TemplateMap {
    /// Copy only the verified private metadata before publishing the job.
    pub fn copy_checked(from: &Path, to: &Path, digest: &str) -> Result<()> {
        ensure!(
            fs::symlink_metadata(from)?.is_file(),
            "Missing template field map"
        );
        let data = crate::engine::read_metadata(from)?;
        ensure!(
            JobReportV2::input_digest(&data) == digest,
            "Template field map changed"
        );
        let map: Self = serde_json::from_slice(&data)?;
        map.validate()?;
        if let Some(symbols) = map.symbols {
            let masks = symbols.read_masks(from)?;
            crate::paths::atomic_write(&to.with_file_name(super::SYMBOL_MASKS), &masks)?;
        }
        crate::paths::atomic_write(to, &data)
    }

    pub fn load(path: &Path, expected: &str) -> Result<Self> {
        ensure!(
            fs::symlink_metadata(path)?.is_file(),
            "Missing template field map"
        );
        let bytes = crate::engine::read_metadata(path)?;
        ensure!(
            JobReportV2::input_digest(&bytes) == expected,
            "Template field map changed"
        );
        let map: Self = serde_json::from_slice(&bytes)?;
        map.validate()?;
        Ok(map)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(
                (self.version, self.symbols.is_some()),
                (super::SYMBOL_MAP_VERSION | FIXED_MAP_VERSION, true)
                    | (TEMPLATE_LAYOUT_VERSION, false)
            ) && self.kind != DocumentKind::Design
                && self.fields.is_empty() == (self.version == FIXED_MAP_VERSION)
                && (self.version != FIXED_MAP_VERSION
                    || (self.values_sha256 == JobReportV2::input_digest(&[])
                        && self
                            .symbols
                            .as_ref()
                            .is_some_and(|s| s.inventory.iter().all(|i| !i.variable))))
                && self.dpmm > 0
                && self.template_len > 0
                && (1..=crate::MAX_INPUT_BYTES).contains(&(self.input_len as u64))
                && [
                    &self.source_sha256,
                    &self.values_sha256,
                    &self.template_sha256,
                    &self.input_sha256
                ]
                .iter()
                .all(|s| super::job_v2::digest(s))
                && (self.design || self.template_sha256 == self.source_sha256),
            "Incomplete template identity"
        );
        let (mut source, mut input) = (0, 0);
        for (i, f) in self.fields.iter().enumerate() {
            let s = &f.source;
            let t = &s.template_bytes;
            ensure!(
                s.field == i + 1
                    && !s.kind.is_empty()
                    && s.kind.len() <= 64
                    && t.start >= source
                    && t.end <= self.template_len
                    && t.start < t.end
                    && f.bytes.start >= input
                    && f.bytes.end <= self.input_len
                    && f.bytes.start <= f.bytes.end
                    && s.object != Some(0)
                    && s.object.is_some() == (self.design || self.kind != DocumentKind::Zpl)
                    && s.expected.is_some() == self.design
                    && s.expected
                        .as_ref()
                        .is_none_or(|b| b.left < b.right && b.top < b.bottom),
                "Invalid source for template field {}",
                i + 1
            );
            source = t.end;
            input = f.bytes.end;
        }
        if let Some(symbols) = &self.symbols {
            symbols.validate(self)?;
        }
        Ok(())
    }

    pub fn check_job(&self, request: &JobRequestV2, bytes: &[u8]) -> Result<()> {
        ensure!(
            (self.version != FIXED_MAP_VERSION || request.output == super::JobOutput::Inspect)
                && self.kind == request.kind
                && self.dpmm == request.settings.dpmm
                && self.input_len == bytes.len()
                && self.input_sha256 == JobReportV2::input_digest(bytes),
            "The filled job or resolution changed. Refresh the template preview."
        );
        Ok(())
    }
}

/// Physical ink on this page. Object overflow is informational. Barcode and
/// paper risks are always evaluated by the normal quality report.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldPlacement {
    pub field: usize,
    pub object: Option<usize>,
    pub page: usize,
    pub element: usize,
    pub bounds_dots: [i64; 4],
    pub quiet_dots: Option<[i64; 4]>,
    pub exceeds_object: Option<bool>,
}

/// Only the negotiated bound operation returns field evidence. Its map
/// digest participates in the report ID even on a page without visible ink.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplatePage {
    pub map_sha256: String,
    pub placements: Vec<FieldPlacement>,
}

impl TemplatePage {
    pub fn source(&self, element: usize) -> Option<&FieldPlacement> {
        self.placements
            .binary_search_by_key(&element, |p| p.element)
            .ok()
            .map(|i| &self.placements[i])
    }

    pub(crate) fn validate(&self, map: &TemplateMap, page: usize) -> Result<()> {
        let mut previous = 0;
        for p in &self.placements {
            let source = &map
                .fields
                .get(p.field.wrapping_sub(1))
                .ok_or_else(|| anyhow::anyhow!("Unknown field"))?
                .source;
            let [l, t, r, b] = p.bounds_dots;
            ensure!(
                p.page == page
                    && p.element > previous
                    && l < r
                    && t < b
                    && p.object == source.object
                    && p.exceeds_object.is_some() == source.expected.is_some(),
                "Invalid placement for template field {}",
                p.field
            );
            previous = p.element;
        }
        Ok(())
    }
}

impl JobReportV2 {
    pub fn template_digest(&self) -> Option<&str> {
        self.pages
            .first()?
            .template
            .as_ref()
            .map(|t| t.map_sha256.as_str())
    }
}

pub fn proof_settings(width_mm: f64, height_mm: f64, dpmm: i32) -> crate::Settings {
    crate::Settings {
        width_mm,
        height_mm,
        dpmm,
        output_dir: std::env::temp_dir(),
        format: crate::OutputFormat::Png,
        job_policy: super::JobPolicy {
            paper: super::PaperMode::Fixed,
            clock_unix_ms: Some(0),
            declared_copies: false,
        },
        ..Default::default()
    }
}
