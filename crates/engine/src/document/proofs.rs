//! Private programs for standalone-template checks. Neither program is
//! distributed with the template or used to authorize a real order.
use super::{
    bind_design, masks, read_input, DocumentKind, PreviewRequest, TemplateRecord, FILLED_JOB,
};
use crate::design::{checked::intents, DesignDocument, TemplateLanguage};
use crate::{engine::protocol::*, paths::atomic_write};
use anyhow::{ensure, Result};
use std::{fs, path::Path};

pub(crate) fn write(
    input: &Path,
    language: TemplateLanguage,
    dpmm: i32,
    directory: &Path,
) -> Result<()> {
    fs::create_dir(directory)?;
    let bytes = read_input(input)?;
    let design: DesignDocument = serde_json::from_slice(&bytes)?;
    design.validate(dpmm)?;
    let inventory: Vec<_> = SourceSymbol::inventory(&bytes)?
        .into_iter()
        .filter(|s| !s.variable)
        .collect();
    let settings = proof_settings(design.width_mm, design.height_mm, dpmm);
    let template = design.compile_template(language, dpmm)?;
    let candidate = template.as_bytes();
    ensure!(
        (1..=crate::MAX_INPUT_BYTES).contains(&(candidate.len() as u64)),
        "Invalid template size"
    );
    if !inventory.is_empty() {
        let mut masks = intents(&design, dpmm, true, false, 1, false)?;
        let (fixed, native) = design.fixed_program(language, dpmm)?;
        masks.retain(|m| !native.iter().any(|n| n.object == m.id.source));
        let packed = masks::encode(&masks)?;
        let map = TemplateMap {
            version: FIXED_MAP_VERSION,
            dpmm,
            design: true,
            kind: language.document_kind(),
            source_sha256: JobReportV2::input_digest(&bytes),
            values_sha256: JobReportV2::input_digest(&[]),
            template_sha256: JobReportV2::input_digest(candidate),
            template_len: candidate.len(),
            input_sha256: JobReportV2::input_digest(&fixed),
            input_len: fixed.len(),
            fields: vec![],
            symbols: Some(SymbolMap {
                inventory,
                native: serde_json::from_value(serde_json::to_value(native)?)?,
                masks_len: packed.len(),
                masks_sha256: JobReportV2::input_digest(&packed),
            }),
        };
        map.validate()?;
        let layer = directory.join("fixed");
        fs::create_dir(&layer)?;
        atomic_write(&layer.join(SYMBOL_MASKS), &packed)?;
        atomic_write(&layer.join(TEMPLATE_MAP), &serde_json::to_vec(&map)?)?;
        atomic_write(&layer.join(FILLED_JOB), &fixed)?;
    }
    let values = design.print_samples()?;
    if !values.is_empty() {
        let req = PreviewRequest {
            input: input.into(),
            settings,
            kind: DocumentKind::Design,
            template: Some(TemplateRecord { language, values }),
        };
        ensure!(
            bind_design(&req, &directory.join("sample"))?,
            "Correct the sample fields before saving this template"
        );
    }
    // Only publish the private candidate after every layer has been prepared.
    atomic_write(&directory.join("template"), candidate)
}

// Older hosts can copy a successful legacy artifact to any destination and
// cannot bind consent to the new report. Inspect privately before writing it.
fn clean(reply: JobReplyV2) -> Result<()> {
    let report = reply.report()?;
    ensure!(
        report.complete && report.required_consent() == crate::approval::Consent::NoWarnings,
        "This design needs a barcode or print warning review. Update Studio before exporting"
    );
    Ok(())
}

fn checked_layer(dir: &Path, settings: &crate::Settings) -> Result<()> {
    let path = dir.join(TEMPLATE_MAP);
    let digest = crate::engine::hash(&path)?;
    let map = TemplateMap::load(&path, &digest)?;
    let mut settings = settings.clone();
    settings.job_policy.clock_unix_ms.get_or_insert(0);
    let req = JobRequestV2 {
        input: dir.join(FILLED_JOB),
        directory: dir.join("inspect"),
        kind: map.kind,
        output: JobOutput::Inspect,
        settings,
        expected_report_id: None,
    };
    clean(super::render_bound_design(&req, &digest, false)?)
}

pub(crate) fn legacy_template(
    input: &Path,
    language: TemplateLanguage,
    dpmm: i32,
) -> Result<Vec<u8>> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source");
    let data = read_input(input)?;
    atomic_write(&source, &data)?;
    let design: DesignDocument = serde_json::from_slice(&data)?;
    let dir = temp.path().join("private");
    write(&source, language, dpmm, &dir)?;
    let settings = proof_settings(design.width_mm, design.height_mm, dpmm);
    if design
        .objects
        .iter()
        .any(|o| o.style.visible && o.kind.is_barcode() && !o.variable)
    {
        checked_layer(&dir.join("fixed"), &settings)?;
    }
    if !design.print_samples()?.is_empty() {
        checked_layer(&dir.join("sample"), &settings)?;
    }
    read_input(&dir.join("template"))
}

pub(crate) fn legacy_direct(bytes: &[u8], mut settings: crate::Settings) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("design");
    atomic_write(&input, bytes)?;
    settings.job_policy.clock_unix_ms.get_or_insert(0);
    clean(crate::design::checked::run(
        &JobRequestV2 {
            input,
            kind: DocumentKind::Design,
            settings,
            output: JobOutput::Inspect,
            expected_report_id: None,
            directory: temp.path().join("scratch"),
        },
        false,
    )?)
}

/// A legacy preview with a record also returns reusable printer bytes.
/// Pin the original until the old binding path has finished reading it.
pub(crate) fn legacy_request(
    mut request: PreviewRequest,
    execute: impl FnOnce(&PreviewRequest) -> Result<serde_json::Value>,
) -> Result<serde_json::Value> {
    if request.kind != DocumentKind::Design || request.template.is_none() {
        return execute(&request);
    }
    let temp = tempfile::tempdir()?;
    let data = read_input(&request.input)?;
    request.input = temp.path().join("design");
    atomic_write(&request.input, &data)?;
    let dir = temp.path().join("checked");
    if bind_design(&request, &dir)? {
        checked_layer(&dir, &request.settings)?;
    }
    execute(&request)
}
