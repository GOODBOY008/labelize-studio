//! Optional, read-only native template configuration. All ranges and
//! margins are supplied by the running engine. Missing data stays unknown.
use super::DocumentKind;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub const DEVICE_CAPABILITIES_V1: &str = "device_capabilities_v1";
pub const JOB_REASONS_V1: &str = "job_reasons_v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceQuery {
    pub language: DocumentKind,
    pub dpmm: i32,
    pub page_height: u32,
}

impl DeviceQuery {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.language != DocumentKind::Design && self.dpmm > 0 && self.page_height > 0,
            "Expected a printer language, density and page height"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DotRange {
    pub min: u32,
    pub max: u32,
}
impl DotRange {
    fn valid(&self) -> bool {
        self.min > 0 && self.min <= self.max
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceFont {
    pub id: String,
    pub default: bool,
    pub utf8: bool,
    pub max_magnification: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FontPath {
    pub drives: String,
    pub max_bytes: usize,
    pub punctuation: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Pdf417Options {
    pub automatic_at_bind: bool,
    pub max_columns: u8,
    pub min_security: u8,
    pub max_security: u8,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SymbolCapabilities {
    pub kind: String,
    pub quiet: [u16; 4],
    pub symmetric_quiet: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margins: Option<super::MarginPolicy>,
    pub rotations: Vec<u16>,
    pub module_dots: Vec<DotRange>,
    pub rectangular: Option<bool>,
    pub pdf417: Option<Pdf417Options>,
    pub requires_binding: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    pub version: u32,
    pub language: DocumentKind,
    pub dpmm: i32,
    pub page_height: u32,
    pub page_width: DotRange,
    pub continuous: bool,
    pub gap_dots: Option<DotRange>,
    pub encodings: Vec<String>,
    pub fonts: Vec<DeviceFont>,
    pub font_path: Option<FontPath>,
    pub text_rotations: Vec<u16>,
    pub text_blocks: bool,
    pub reverse: bool,
    pub symbols: Vec<SymbolCapabilities>,
}

impl DeviceCapabilities {
    /// Activation and later inspector queries must agree on which optional
    /// fields the engine negotiated. A legacy response has no margin policy.
    pub(crate) fn validate_reply(&self, query: DeviceQuery, feedback: bool) -> Result<()> {
        self.validate(query)?;
        ensure!(
            self.symbols.iter().all(|s| s.margins.is_some() == feedback),
            "Missing or unexpected margin policy"
        );
        Ok(())
    }

    pub fn validate(&self, query: DeviceQuery) -> Result<()> {
        query.validate()?;
        let name =
            |s: &str| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_graphic());
        let turns =
            |v: &[u16]| (1..=4).contains(&v.len()) && v.iter().all(|n| *n < 360 && n % 90 == 0);
        ensure!(
            self.version == 1
                && self.language == query.language
                && self.dpmm == query.dpmm
                && self.page_height == query.page_height
                && self.page_width.valid()
                && self.gap_dots.as_ref().is_none_or(DotRange::valid)
                && (1..=16).contains(&self.encodings.len())
                && self.encodings.iter().all(|s| name(s))
                && self.fonts.len() <= 256
                && self
                    .fonts
                    .iter()
                    .all(|f| name(&f.id) && f.max_magnification > 0)
                && self
                    .font_path
                    .as_ref()
                    .is_none_or(|p| name(&p.drives) && p.max_bytes > 0 && name(&p.punctuation))
                && turns(&self.text_rotations)
                && (1..=128).contains(&self.symbols.len()),
            "Invalid printer capability response"
        );
        let mut seen = std::collections::BTreeSet::new();
        for s in &self.symbols {
            ensure!(
                name(&s.kind)
                    && seen.insert(&s.kind)
                    && turns(&s.rotations)
                    && s.margins.as_ref().is_none_or(|m| m.symbology == s.kind
                        && m.design_modules == s.quiet
                        && m.inspection_modules.is_some() != m.unchecked_reason.is_some()
                        && m.inspection_modules.is_none_or(|widths| widths != [0; 4])
                        && m.unchecked_reason.as_deref().is_none_or(name))
                    && (1..=128).contains(&s.module_dots.len())
                    && s.module_dots.iter().all(DotRange::valid)
                    && s.module_dots.windows(2).all(|w| w[0].max < w[1].min)
                    && s.pdf417
                        .as_ref()
                        .is_none_or(|p| p.min_security <= p.max_security),
                "Inconsistent printer symbol capabilities"
            );
        }
        Ok(())
    }

    #[cfg(feature = "render")]
    pub fn symbol(&self, kind: crate::design::ObjectKind) -> Option<&SymbolCapabilities> {
        let id = match kind {
            crate::design::ObjectKind::DataMatrix => "datamatrix".to_owned(),
            _ => serde_json::to_value(kind).ok()?.as_str()?.to_owned(),
        };
        self.symbols.iter().find(|s| s.kind == id)
    }
}

/// Optional arguments for media.approximate. There is no language-dependent
/// matching of the human-readable fallback.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "code", deny_unknown_fields)]
pub enum MediaReason {
    #[serde(rename = "media.continuous")]
    Continuous { feed_dots: u16 },
    #[serde(rename = "media.black_mark")]
    BlackMark {
        mark_dots: Option<u16>,
        offset_dots: Option<i32>,
    },
    #[serde(rename = "media.offset")]
    Offset { offset_dots: i32 },
    #[serde(rename = "media.extension")]
    VariableLength,
    #[serde(rename = "media.calibration")]
    Calibration,
}
