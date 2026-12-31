//! Design evidence is private to a single frozen document. The host owns the
//! list of visible objects. Only the engine interprets the artwork and printer
//! records used to check those objects.
use super::{job_v2::digest, FieldRole, Identity, JobReportV2, TemplateMap};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, ops::Range, path::Path};

/// Reserved private placement IDs distinguish artwork from parsed records.
pub const ARTWORK_BASE: usize = 1_000_000;
pub const DESIGN_OUTPUT: &str = "design_output_v1";
pub const BOUND_OUTPUT: &str = "bound_output_v1";
pub const TEMPLATE_EXPORT: &str = "template_export_v1";
pub const SYMBOL_MAP_VERSION: u32 = 2;
pub const SYMBOL_MASKS: &str = "symbol-masks.bin";
pub const MAX_MASK_BYTES: usize = 16 * 1024 * 1024;

impl Identity {
    pub fn supports_design_output(&self) -> bool {
        self.supports_diagnostics_v4() && self.capabilities.iter().any(|s| s == DESIGN_OUTPUT)
    }
    pub fn supports_bound_output(&self) -> bool {
        self.supports_design_output()
            && self.supports_field_origins()
            && self.capabilities.iter().any(|s| s == BOUND_OUTPUT)
    }
    pub fn supports_template_export(&self) -> bool {
        self.supports_bound_output() && self.capabilities.iter().any(|s| s == TEMPLATE_EXPORT)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSymbol {
    pub object: usize,
    pub kind: String,
    pub variable: bool,
}

impl SourceSymbol {
    /// Count visible barcode objects before selecting a printer or flattening
    /// layers. Locked objects remain printable. No drawing code is involved.
    #[cfg(feature = "render")]
    pub fn inventory(source: &[u8]) -> Result<Vec<Self>> {
        let design: crate::design::DesignDocument = serde_json::from_slice(source)?;
        ensure!(design.objects.len() <= 100, "Too many design objects");
        let mut items = Vec::new();
        for (i, o) in design.objects.iter().enumerate() {
            if o.style.visible && o.kind.is_barcode() {
                items.push(Self {
                    object: i + 1,
                    kind: serde_json::to_value(o.kind)?
                        .as_str()
                        .context("Invalid object kind")?
                        .to_owned(),
                    variable: o.variable,
                });
            }
        }
        Ok(items)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSymbol {
    pub object: usize,
    pub bytes: Range<usize>,
}

/// The map digest binds the inventory, exact output ranges and packed masks.
/// Never recover this information by reopening a printer file in isolation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolMap {
    pub inventory: Vec<SourceSymbol>,
    pub native: Vec<NativeSymbol>,
    pub masks_sha256: String,
    pub masks_len: usize,
}

impl SymbolMap {
    pub fn validate(&self, map: &TemplateMap) -> Result<()> {
        ensure!(
            map.design
                && self.inventory.len() <= 100
                && self.native.len() <= self.inventory.len()
                && (1..=MAX_MASK_BYTES).contains(&self.masks_len)
                && digest(&self.masks_sha256),
            "Invalid symbol map"
        );
        let mut previous = 0;
        let mut variables = BTreeSet::new();
        for s in &self.inventory {
            ensure!(
                s.object > previous && s.object <= 100 && !s.kind.is_empty() && s.kind.len() <= 64,
                "Invalid design symbol inventory"
            );
            previous = s.object;
            if s.variable {
                variables.insert(s.object);
            }
        }
        let mut seen = BTreeSet::new();
        let mut end = 0;
        for record in &self.native {
            let source = self
                .inventory
                .iter()
                .find(|s| s.object == record.object)
                .context("Unknown native symbol")?;
            ensure!(
                seen.insert(record.object)
                    && !record.bytes.is_empty()
                    && record.bytes.start >= end
                    && record.bytes.end <= map.input_len,
                "Invalid native symbol range"
            );
            end = record.bytes.end;
            if source.variable {
                ensure!(
                    map.fields
                        .iter()
                        .any(|f| f.source.role == FieldRole::Barcode
                            && f.source.object == Some(record.object)
                            && f.bytes == record.bytes),
                    "Native barcode does not match its field"
                );
                variables.remove(&record.object);
            } else {
                ensure!(
                    map.fields
                        .iter()
                        .all(|f| f.bytes.end <= record.bytes.start
                            || f.bytes.start >= record.bytes.end),
                    "Fixed barcode overlaps a variable field"
                );
            }
        }
        ensure!(
            variables.is_empty()
                && map
                    .fields
                    .iter()
                    .filter(|f| f.source.role == FieldRole::Barcode)
                    .count()
                    == self.inventory.iter().filter(|s| s.variable).count(),
            "Missing bound symbol"
        );
        Ok(())
    }

    pub fn read_masks(&self, adjacent: &Path) -> Result<Vec<u8>> {
        let path = adjacent.with_file_name(SYMBOL_MASKS);
        ensure!(
            self.masks_len <= MAX_MASK_BYTES && fs::symlink_metadata(&path)?.is_file(),
            "Missing or invalid symbol masks"
        );
        let data = crate::engine::read_bounded_metadata(&path, self.masks_len as u64)?;
        ensure!(
            data.len() == self.masks_len && JobReportV2::input_digest(&data) == self.masks_sha256,
            "The fixed artwork changed. Refresh the preview."
        );
        Ok(data)
    }
}

/// Only fully accounted results cross the export boundary. The SDK may
/// additionally describe an unassessed symbol, which must reject the export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyStatus {
    Intact,
    Damaged,
    Missing,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolResult {
    pub source: SourceSymbol,
    pub element: Option<usize>,
    pub body: BodyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection: Option<super::MarginInspection>,
}

/// Studio design templates represent a single format with one occurrence
/// per source object per copy. Page identity is supplied by the enclosing
/// page report. No new template fields are inferred from raw media.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignCoverage {
    pub source_sha256: String,
    pub pages: Vec<Vec<SymbolResult>>,
}

impl DesignCoverage {
    pub fn check_inventory(
        &self,
        source: &str,
        inventory: &[SourceSymbol],
        pages: usize,
    ) -> Result<()> {
        ensure!(
            digest(source)
                && self.source_sha256 == source
                && self.pages.len() == pages
                && pages != 0
                && inventory.len() <= 100
                && pages <= crate::MAX_PAGES
                && pages * inventory.len() <= 2048,
            "Incomplete design coverage"
        );
        for symbols in &self.pages {
            let mut elements = BTreeSet::new();
            ensure!(
                symbols.len() == inventory.len(),
                "Missing design symbol results"
            );
            for (s, expected) in symbols.iter().zip(inventory) {
                ensure!(
                    &s.source == expected
                        && match s.element {
                            Some(e) => e > 0 && elements.insert(e),
                            None => s.body == BodyStatus::Missing,
                        },
                    "Design symbol identity changed"
                );
            }
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "render"))]
mod tests {
    use super::*;
    use crate::design::{DesignDocument, DesignObject, ObjectKind};
    #[test]
    fn inventory_precedes_flattening_and_includes_locked_objects() -> Result<()> {
        let mut fixed = DesignObject::new(ObjectKind::Code128);
        fixed.style.locked = true;
        let mut hidden = fixed.clone();
        hidden.style.visible = false;
        let mut variable = DesignObject::new(ObjectKind::Qr);
        variable.variable = true;
        let design = DesignDocument {
            objects: vec![
                fixed,
                DesignObject::new(ObjectKind::Rectangle),
                hidden,
                variable,
            ],
            ..Default::default()
        };
        let bytes = serde_json::to_vec(&design)?;
        let required = SourceSymbol::inventory(&bytes)?;
        assert_eq!(
            required
                .iter()
                .map(|i| (i.object, i.variable))
                .collect::<Vec<_>>(),
            [(1, false), (4, true)]
        );
        let sha = JobReportV2::input_digest(&bytes);
        let entries: Vec<_> = required
            .iter()
            .map(|s| SymbolResult {
                source: s.clone(),
                element: Some(s.object),
                body: BodyStatus::Intact,
                inspection: None,
            })
            .collect();
        let report = DesignCoverage {
            source_sha256: sha.clone(),
            pages: vec![entries.clone()],
        };
        report.check_inventory(&sha, &required, 1)?;
        for bad in [
            vec![],
            vec![entries[0].clone()],
            vec![entries[1].clone(), entries[0].clone()],
            vec![entries[0].clone(), entries[0].clone()],
        ] {
            let mut tampered = report.clone();
            tampered.pages[0] = bad;
            assert!(tampered.check_inventory(&sha, &required, 1).is_err());
        }
        assert!(report.check_inventory(&sha, &required, 2).is_err());
        assert!(report
            .check_inventory(&"0".repeat(64), &required, 1)
            .is_err());
        Ok(())
    }
    #[test]
    fn capability_dependencies_are_explicit() {
        use crate::engine::protocol::*;
        let mut identity = Identity {
            protocol: 1,
            labelize_version: "1.16.6".into(),
            revision: 3,
            target: target().into(),
            design_versions: (1..=5).collect(),
            capabilities: CAPABILITIES
                .iter()
                .chain(JOB_CAPABILITIES)
                .copied()
                .chain([
                    DIAGNOSTICS_V2,
                    DIAGNOSTICS_V3,
                    DIAGNOSTICS_V4,
                    BIND_TEMPLATE_V4,
                    TEMPLATE_EXPORT,
                ])
                .map(String::from)
                .collect(),
        };
        assert!(identity.validate().is_err());
        identity.capabilities.push(BOUND_OUTPUT.into());
        assert!(identity.validate().is_err());
        identity.capabilities.push(DESIGN_OUTPUT.into());
        identity.validate().unwrap();
        identity.capabilities.retain(|v| v != BIND_TEMPLATE_V4);
        assert!(identity.validate().is_err());
    }

    #[test]
    fn packed_evidence_is_bound_to_the_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(SYMBOL_MASKS);
        let data = b"mask";
        let mut m = SymbolMap {
            inventory: vec![],
            native: vec![],
            masks_len: data.len(),
            masks_sha256: JobReportV2::input_digest(data),
        };
        assert!(m.read_masks(&path).is_err());
        fs::write(&path, data)?;
        assert_eq!(m.read_masks(&path)?, data);
        fs::write(&path, b"MASK")?;
        assert!(m.read_masks(&path).is_err());
        let mut full = vec![0x55; MAX_MASK_BYTES];
        m.masks_len = full.len();
        m.masks_sha256 = JobReportV2::input_digest(&full);
        fs::write(&path, &full)?;
        assert_eq!(m.read_masks(&path)?.len(), MAX_MASK_BYTES);
        full.push(1);
        fs::write(&path, &full)?;
        assert!(m.read_masks(&path).is_err());
        m.masks_len = full.len();
        m.masks_sha256 = JobReportV2::input_digest(&full);
        assert!(m.read_masks(&path).is_err());
        fs::write(&path, data)?;
        m.masks_len = data.len();
        m.masks_sha256 = JobReportV2::input_digest(data);
        assert_eq!(m.read_masks(&path)?, data);
        Ok(())
    }

    #[test]
    fn coverage_has_bounded_counts_and_private_response_sizes() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("response");
        for limit in [1024 * 1024, 4 * 1024 * 1024] {
            fs::write(&path, vec![b' '; limit])?;
            assert_eq!(
                crate::engine::read_bounded_metadata(&path, limit as u64)?.len(),
                limit
            );
            fs::write(&path, vec![b' '; limit + 1])?;
            assert!(crate::engine::read_bounded_metadata(&path, limit as u64).is_err());
        }
        let o = DesignObject::new(ObjectKind::Code128);
        let mut doc = DesignDocument {
            objects: vec![o.clone(); 100],
            ..Default::default()
        };
        let inventory = SourceSymbol::inventory(&serde_json::to_vec(&doc)?)?;
        assert_eq!(inventory.len(), 100);
        doc.objects.push(o);
        assert!(SourceSymbol::inventory(&serde_json::to_vec(&doc)?).is_err());
        let page = inventory[..64]
            .iter()
            .cloned()
            .map(|s| SymbolResult {
                element: Some(s.object),
                source: s,
                body: BodyStatus::Intact,
                inspection: None,
            })
            .collect::<Vec<_>>();
        let sha = "a".repeat(64);
        let mut c = DesignCoverage {
            source_sha256: sha.clone(),
            pages: vec![page.clone(); 32],
        };
        c.check_inventory(&sha, &inventory[..64], 32)?;
        c.pages.push(page);
        assert!(c.check_inventory(&sha, &inventory[..64], 33).is_err());
        Ok(())
    }
}

impl DesignCoverage {
    pub fn check_bound(&self, map: &TemplateMap, report: &JobReportV2) -> Result<()> {
        let symbols = map.symbols.as_ref().context("Missing design symbol map")?;
        self.check_inventory(&map.source_sha256, &symbols.inventory, report.pages.len())?;
        for (items, page) in self.pages.iter().zip(&report.pages) {
            let layout = page.template.as_ref().context("Missing field placements")?;
            for item in items {
                let object = item.source.object;
                let native = symbols.native.iter().any(|n| n.object == object);
                if !native {
                    ensure!(
                        item.element == Some(ARTWORK_BASE + object),
                        "Incorrect artwork identity"
                    );
                } else if let Some(id) = item.element {
                    ensure!(id < ARTWORK_BASE, "Incorrect native barcode identity");
                    let field = layout.source(id);
                    if item.source.variable {
                        let placement = field.context("Missing native field placement")?;
                        ensure!(
                            placement.object == Some(object)
                                && map
                                    .fields
                                    .get(placement.field.wrapping_sub(1))
                                    .is_some_and(|f| f.source.role == FieldRole::Barcode),
                            "Wrong bound barcode placement"
                        );
                    } else {
                        ensure!(field.is_none(), "Fixed barcode cannot be a variable field");
                    }
                }
            }
        }
        Ok(())
    }

    /// A complete count is necessary but insufficient. Every risk must also
    /// refer to the same distinct placed element (or an explicit omission).
    pub(super) fn check_results(&self, report: &JobReportV2) -> Result<()> {
        use super::{ElementKind, QualityFinding as Q, Visibility};
        let q = report.quality.as_ref().context("Missing design quality")?;
        ensure!(
            self.pages.len() == report.pages.len() && q.pages.len() == self.pages.len(),
            "Missing coverage page"
        );
        for ((symbols, layout), page) in self.pages.iter().zip(&report.pages).zip(&q.pages) {
            ensure!(
                symbols.len() == page.checked_barcodes + page.omitted_barcodes
                    && symbols.iter().filter(|s| s.element.is_none()).count()
                        == page.omitted_barcodes,
                "Incorrect number of checked symbols"
            );
            if layout.template.is_none() {
                ensure!(
                    symbols.iter().all(|s| s.source.object <= 100
                        && s.element == Some(ARTWORK_BASE + s.source.object)),
                    "Incorrect direct artwork identity"
                );
            }
            let mut damaged = BTreeSet::new();
            let mut intrusions = BTreeSet::new();
            let mut missing = BTreeSet::new();
            let mut uncertain = BTreeSet::new();
            let elements: BTreeSet<_> = symbols.iter().filter_map(|s| s.element).collect();
            for f in &layout.findings {
                if f.kind == Some(ElementKind::Barcode) {
                    let element = f.element.context("Missing barcode identity")?;
                    ensure!(elements.contains(&element), "Unattributed clipped barcode");
                    match f.visibility {
                        Some(Visibility::Partial) => {
                            damaged.insert(element);
                        }
                        Some(Visibility::Outside) => {
                            missing.insert(element);
                        }
                        _ => {}
                    }
                }
            }
            for f in &page.findings {
                let element = match f {
                    Q::Occluded(v) => {
                        damaged.insert(v.element);
                        v.element
                    }
                    Q::Uncertain(v) => {
                        uncertain.insert(v.element);
                        v.element
                    }
                    Q::QuietZone(v) => {
                        intrusions.insert(v.element);
                        v.element
                    }
                    Q::QuietClipped(v) | Q::Caption(v) => v.element,
                    Q::Approximate { element, .. } => *element,
                };
                ensure!(
                    elements.contains(&element),
                    "Unattributed design quality finding"
                );
            }
            for s in symbols {
                if let Some(margin) = &s.inspection {
                    margin.validate(s.body, s.element.is_some_and(|e| intrusions.contains(&e)))?;
                }
                let expected = match s.element {
                    None => BodyStatus::Missing,
                    Some(e) if missing.contains(&e) => BodyStatus::Missing,
                    Some(e) if damaged.contains(&e) => BodyStatus::Damaged,
                    Some(e) if uncertain.contains(&e) => BodyStatus::Uncertain,
                    _ => BodyStatus::Intact,
                };
                ensure!(
                    s.body == expected,
                    "Body result does not match its diagnostic evidence"
                );
            }
        }
        Ok(())
    }
}

impl JobReportV2 {
    /// Map a placement back to the immutable design. Printer-only inputs
    /// intentionally have no such association, including reopened templates.
    pub fn design_object(&self, page_index: usize, element: usize) -> Option<usize> {
        self.coverage
            .as_ref()?
            .pages
            .get(page_index)?
            .iter()
            .find(|s| s.element == Some(element))
            .map(|s| s.source.object)
    }
}
