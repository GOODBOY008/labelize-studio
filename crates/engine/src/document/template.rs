use super::DocumentKind;
use crate::design::{DesignDocument, TemplateLanguage};
use anyhow::{ensure, Result};
use labelize::{Language, PrintTemplate, TemplateValues};
use serde::{Deserialize, Serialize};

pub const FILLED_JOB: &str = "filled.job";
pub const TEMPLATE_REPORT: &str = "template.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct TemplateRecord {
    pub language: TemplateLanguage,
    pub values: TemplateValues,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TemplateProblem {
    pub fields: Vec<String>,
    pub object: usize,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TemplateReport {
    pub fields: Vec<String>,
    pub problems: Vec<TemplateProblem>,
}

impl TemplateRecord {
    fn compile(&self, bytes: &[u8], kind: DocumentKind, dpmm: i32) -> Result<PrintTemplate> {
        if kind == DocumentKind::Design {
            return serde_json::from_slice::<DesignDocument>(bytes)?
                .compile_template(self.language, dpmm);
        }
        ensure!(
            kind == self.language.document_kind(),
            "Template language mismatch"
        );
        let language =
            Language::from_name(self.language.extension()).expect("known printer language");
        Ok(PrintTemplate::load(language, bytes)?)
    }

    pub(super) fn prepare(
        &self,
        bytes: &[u8],
        kind: DocumentKind,
        dpmm: i32,
    ) -> Result<(TemplateReport, Option<Vec<u8>>)> {
        let template = self.compile(bytes, kind, dpmm)?;
        let report = TemplateReport {
            fields: template.fields().iter().map(|f| f.name.clone()).collect(),
            problems: template
                .validate(&self.values)
                .into_iter()
                .map(|p| TemplateProblem {
                    fields: p.fields,
                    object: p.usage.object,
                    kind: p.usage.kind,
                    message: p.message,
                })
                .collect(),
        };
        let job = if report.problems.is_empty() {
            let job = template.fill(&self.values)?;
            ensure!(
                job.len() as u64 <= crate::MAX_INPUT_BYTES,
                "Filled job exceeds 64 MiB"
            );
            Some(job)
        } else {
            None
        };
        Ok((report, job))
    }
}

/// Keep the version 3 operation and its two artifacts byte-compatible. Only
/// callers negotiating field origins receive the new validation and map.
pub(crate) fn bind_template_v4(
    request: &super::PreviewRequest,
    directory: &std::path::Path,
) -> Result<bool> {
    bind(request, directory, false)
}

pub(crate) fn bind_design(
    request: &super::PreviewRequest,
    directory: &std::path::Path,
) -> Result<bool> {
    ensure!(
        request.kind == DocumentKind::Design,
        "Expected an original design"
    );
    bind(request, directory, true)
}

fn bind(
    request: &super::PreviewRequest,
    directory: &std::path::Path,
    checked: bool,
) -> Result<bool> {
    use crate::{
        engine::protocol::{
            JobReportV2, SourceSymbol, SymbolMap, TemplateMap, SYMBOL_MAP_VERSION, SYMBOL_MASKS,
            TEMPLATE_LAYOUT_VERSION, TEMPLATE_MAP,
        },
        paths::atomic_write,
    };
    use labelize::template::Binding;
    let bytes = super::renderer::binding_input(request, directory)?;
    let record = request
        .template
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Expected a template record"))?;
    // Capture the expected objects before authoring a printer template. The
    // writer alone knows which fixed objects actually became native records.
    let intended = if checked {
        let design: DesignDocument = serde_json::from_slice(&bytes)?;
        design.validate(request.settings.dpmm)?;
        Some((
            SourceSymbol::inventory(&bytes)?,
            crate::design::checked::intents(&design, request.settings.dpmm, true, false, 1, false)?,
        ))
    } else {
        None
    };
    let template = record.compile(&bytes, request.kind, request.settings.dpmm)?;
    let names: Vec<_> = template.fields().iter().map(|f| &f.name).collect();
    let write_report = |problems: Vec<serde_json::Value>| -> Result<()> {
        let meta = serde_json::to_vec(&serde_json::json!({"fields":names,"problems":problems}))?;
        ensure!(
            meta.len() <= 1024 * 1024,
            "Template report exceeds size limit"
        );
        atomic_write(&directory.join(TEMPLATE_REPORT), &meta)
    };
    match template.bind(&record.values, crate::MAX_INPUT_BYTES as usize)? {
        Binding::Invalid { problems } => {
            write_report(problems.into_iter().map(|p|serde_json::json!({
                "fields":p.fields,"object":p.source.object,"kind":p.source.kind,"message":p.message,
                "field":p.source.field,"role":p.source.role,"template_bytes":p.source.template_bytes,
                "reason":p.reason
            })).collect())?;
            Ok(false)
        }
        Binding::Bound { bytes: job, fields } => {
            let mut packed = None;
            let symbols = if let Some((inventory, mut masks)) = intended {
                let native = template.bound_barcodes(&fields)?;
                masks.retain(|m| !native.iter().any(|n| n.object == m.id.source));
                let data = super::masks::encode(&masks)?;
                let symbols = SymbolMap {
                    inventory,
                    native: serde_json::from_value(serde_json::to_value(&native)?)?,
                    masks_len: data.len(),
                    masks_sha256: JobReportV2::input_digest(&data),
                };
                packed = Some(data);
                Some(symbols)
            } else {
                None
            };
            let map = TemplateMap {
                version: if checked {
                    SYMBOL_MAP_VERSION
                } else {
                    TEMPLATE_LAYOUT_VERSION
                },
                symbols,
                dpmm: request.settings.dpmm,
                design: request.kind == DocumentKind::Design,
                kind: record.language.document_kind(),
                source_sha256: JobReportV2::input_digest(&bytes),
                values_sha256: JobReportV2::input_digest(&serde_json::to_vec(record)?),
                template_sha256: JobReportV2::input_digest(template.as_bytes()),
                template_len: template.as_bytes().len(),
                input_sha256: JobReportV2::input_digest(&job),
                input_len: job.len(),
                fields: serde_json::from_value(serde_json::to_value(fields)?)?,
            };
            map.validate()?;
            let metadata = serde_json::to_vec(&map)?;
            ensure!(
                metadata.len() <= 1024 * 1024,
                "Template field map exceeds size limit"
            );
            if let Some(data) = packed {
                atomic_write(&directory.join(SYMBOL_MASKS), &data)?;
            }
            write_report(Vec::new())?;
            atomic_write(&directory.join(TEMPLATE_MAP), &metadata)?;
            atomic_write(&directory.join(FILLED_JOB), &job)?;
            Ok(true)
        }
    }
}
