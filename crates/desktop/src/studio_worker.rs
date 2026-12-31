use anyhow::Result;
use labelize_printer_core::{
    approval::{Confirmation, Consent, TemplateBinding},
    document::{
        DocumentKind, PreviewPage, PreviewRequest, TemplateRecord, TemplateReport, FILLED_JOB,
        TEMPLATE_REPORT,
    },
    engine::{
        protocol::{
            Identity, JobOutput, JobReport, JobReportV2, JobRequestV2, TemplateMap, TEMPLATE_MAP,
        },
        Client,
    },
    paths::{atomic_write, private_dir},
    AppPaths, JobRecord, Settings,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub struct Preview {
    pub kind: DocumentKind,
    pub directory: Arc<tempfile::TempDir>,
    pub pages: Vec<PreviewPage>,
    pub template: Option<TemplateReport>,
    pub binding: Option<TemplateBinding>,
    pub engine: Identity,
    pub report: Option<JobReport>,
    pub analysis: Option<JobReportV2>,
    pub problem: Option<Box<labelize_printer_core::document::JobProblem>>,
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
    let mut binding = template
        .as_ref()
        .map(|record| serde_json::to_vec(record).map(|data| TemplateBinding::new(&bytes, &data)))
        .transpose()?;
    let language = template
        .as_ref()
        .map(|record| record.language.document_kind());
    let result = labelize_printer_core::document::preview_detailed(
        &engine,
        &PreviewRequest {
            input,
            kind,
            settings,
            template,
        },
        directory.path(),
        Some(&cancelled),
    );
    let (bundle, problem) = match result {
        Ok(bundle) => (bundle, None),
        Err(error) => {
            let problem = error.downcast::<labelize_printer_core::document::JobProblem>()?;
            (
                labelize_printer_core::document::PreviewBundle {
                    pages: Vec::new(),
                    analysis: None,
                    report: None,
                },
                Some(Box::new(problem)),
            )
        }
    };
    let template = if let Some(language) = language {
        let mut report: TemplateReport = serde_json::from_slice(
            &labelize_printer_core::engine::read_metadata(&directory.path().join(TEMPLATE_REPORT))?,
        )?;
        if engine.identity.supports_field_origins() {
            if report.problems.is_empty() {
                let file = directory.path().join(TEMPLATE_MAP);
                let digest = labelize_printer_core::engine::hash(&file)?;
                let map = TemplateMap::load(&file, &digest)?;
                let b = binding
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("Missing record"))?;
                anyhow::ensure!(
                    map.source_sha256 == b.source_sha256 && map.values_sha256 == b.values_sha256,
                    "The source document or record changed"
                );
                b.map_sha256 = Some(digest);
                let placements = bundle
                    .analysis
                    .iter()
                    .flat_map(|r| r.pages.iter())
                    .filter_map(|p| p.template.as_ref())
                    .flat_map(|t| t.placements.iter());
                for p in placements.filter(|p| p.exceeds_object == Some(true)) {
                    let field = map
                        .fields
                        .get(p.field.wrapping_sub(1))
                        .ok_or_else(|| anyhow::anyhow!("Unknown template field"))?;
                    if let Some(id) = field.source.object {
                        report
                            .overflow
                            .push((p.page, id, field.source.kind.clone()));
                    }
                }
            }
        } else if language == DocumentKind::Zpl {
            // Old adapters use a field ordinal in the wire property 'object',
            // including when they exported the file from a design internally.
            for problem in &mut report.problems {
                problem.field = problem.object.take();
            }
        }
        Some(report)
    } else {
        None
    };
    Ok(Preview {
        kind,
        directory: Arc::new(directory),
        pages: bundle.pages,
        binding,
        template,
        engine: engine.identity.clone(),
        report: bundle.report,
        analysis: bundle.analysis,
        problem,
    })
}

pub fn export_template(
    paths: &AppPaths,
    bytes: Vec<u8>,
    language: labelize_printer_core::design::TemplateLanguage,
    dpmm: i32,
) -> Result<labelize_printer_core::engine::TemplateCandidate> {
    labelize_printer_core::engine::Client::new(paths)?.prepare_template(&bytes, language, dpmm)
}

pub enum ExportInput {
    Source {
        bytes: Vec<u8>,
        preview_engine: Option<Identity>,
    },
    Filled(
        Arc<tempfile::TempDir>,
        Identity,
        TemplateBinding,
        DocumentKind,
    ),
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
            Self::Filled(preview, expected, binding, original) => {
                anyhow::ensure!(
                    active_engine == &expected,
                    "Labelize engine changed; refresh the parameter preview before exporting"
                );
                anyhow::ensure!(
                    binding.map_sha256.is_some() == expected.supports_field_origins(),
                    "Refresh the template preview to restore the field map"
                );
                if original == DocumentKind::Design {
                    anyhow::ensure!(expected.supports_bound_output() && binding.map_sha256.is_some(),
                        "This design needs a barcode-aware engine. Update or restore it and refresh the preview.");
                }
                if let Some(map) = binding.map_sha256.as_deref() {
                    TemplateMap::copy_checked(
                        &preview.path().join(TEMPLATE_MAP),
                        &input.with_file_name(TEMPLATE_MAP),
                        map,
                    )?;
                }
                fs::copy(preview.path().join(FILLED_JOB), input)?;
                Ok(expected)
            }
        }
    }
}

/// Nothing in this directory is admitted to the queue. Cancelling the prompt
/// drops the frozen input without creating a job or retaining a decision.
pub struct PreparedExport {
    input: tempfile::TempDir,
    request: labelize_printer_core::DocumentSubmission,
    template: Option<TemplateBinding>,
    pub report: Option<JobReportV2>,
}

pub fn preflight(
    paths: &AppPaths,
    source: ExportInput,
    kind: DocumentKind,
    mut settings: Settings,
    title: String,
) -> Result<PreparedExport> {
    settings.validate_for(Some(kind))?;
    let engine = Client::new(paths)?;
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("input");
    let bound = matches!(&source, ExportInput::Filled(_, _, _, DocumentKind::Design));
    let template = match &source {
        ExportInput::Source { .. } => None,
        ExportInput::Filled(_, _, binding, _) => Some(binding.clone()),
    };
    let identity = source.stage(&input, &engine.identity)?;
    anyhow::ensure!(
        identity == engine.identity,
        "Engine changed. Refresh the preview before exporting"
    );
    let id = uuid::Uuid::new_v4().to_string();
    let digest = labelize_printer_core::engine::hash(&input)?;
    let report = {
        anyhow::ensure!(
            kind != DocumentKind::Design || identity.supports_design_output(),
            "Update or restore a compatible engine to check design barcodes before exporting"
        );
        anyhow::ensure!(
            identity.supports_diagnostics_v4(),
            "Update or restore an engine with version 4 diagnostics before exporting"
        );
        settings
            .job_policy
            .clock_unix_ms
            .get_or_insert_with(|| chrono::Utc::now().timestamp_millis());
        let request = JobRequestV2 {
            input,
            kind,
            directory: directory.path().join("inspect"),
            settings: settings.clone(),
            output: JobOutput::Inspect,
            expected_report_id: None,
        };
        let result = if kind == DocumentKind::Design {
            engine.design_output(&request, None)?
        } else if let Some(map) = template.as_ref().and_then(|t| t.map_sha256.as_deref()) {
            if bound {
                engine.bound_output(&request, map, None)?
            } else {
                engine.bound_job_v4(&request, map, None)?
            }
        } else {
            engine.job_v4(&request, None)?
        };
        if let labelize_printer_core::engine::protocol::JobReplyV2::Rejected { failure } = result {
            let bytes =
                labelize_printer_core::document::read_input(&directory.path().join("input"))?;
            return Err(labelize_printer_core::document::JobProblem::new(failure, &bytes).into());
        }
        let report = result.report()?;
        anyhow::ensure!(
            report.input_sha256 == digest,
            "Input changed during inspection"
        );
        Some(report.clone())
    };
    let bound_design = template.clone().filter(|_| bound);
    Ok(PreparedExport {
        template,
        input: directory,
        report,
        request: labelize_printer_core::DocumentSubmission {
            bound_design,
            id,
            title,
            language: kind,
            settings,
            engine: identity,
            input_sha256: digest,
            approval: None,
            confirmation: None,
        },
    })
}

impl PreparedExport {
    pub fn submit(mut self, paths: &AppPaths, consent: Consent) -> Result<JobRecord> {
        let identity = self.request.engine.clone();
        let digest = self.request.input_sha256.clone();
        anyhow::ensure!(
            self.report.is_some(),
            "Refresh the export review before submitting"
        );
        if let Some(report) = self.report {
            self.request.confirmation = Some(Confirmation::for_input(
                &self.request.id,
                0,
                &self.request.settings,
                &report,
                consent,
                self.template,
            )?);
        }
        let active = Client::new(paths)?;
        anyhow::ensure!(
            active.identity == identity,
            "Engine changed. Refresh the preview before exporting"
        );
        drop(active);
        let map = self
            .request
            .confirmation
            .as_ref()
            .and_then(|p| p.template.as_ref()?.map_sha256.clone());
        self.request.stage(paths, |dest| {
            if let Some(map) = &map {
                TemplateMap::copy_checked(
                    &self.input.path().join(TEMPLATE_MAP),
                    &dest.with_file_name(TEMPLATE_MAP),
                    map,
                )?;
            }
            fs::copy(self.input.path().join("input"), dest)?;
            anyhow::ensure!(
                labelize_printer_core::engine::hash(dest)? == digest,
                "Input changed after preview"
            );
            Ok(identity)
        })?;
        self.request.send(paths)
    }
}

pub fn wait_for_output(paths: &AppPaths, id: String) -> Result<Vec<PathBuf>> {
    Ok(labelize_printer_core::control::wait_for_job(paths, &id)?.output_files)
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
    #[test]
    fn direct_design_preview_and_export_share_one_report() -> Result<()> {
        use labelize_printer_core::{OutputFormat, RenderMode, Store};
        let tmp = tempfile::tempdir()?;
        let paths = AppPaths::new(tmp.path().join("profile"))?;
        let store = Store::open(paths.clone())?;
        for (format, mode) in [
            (OutputFormat::Png, RenderMode::Raster),
            (OutputFormat::Pdf, RenderMode::Vector),
            (OutputFormat::Zpl, RenderMode::Raster),
        ] {
            for cover in [false, true] {
                let design = serde_json::json!({
                    "version": 2, "width_mm": 60, "height_mm": 40,
                    "objects": [
                        {"kind":"code128","x":5,"y":3,"width":35,"height":16,
                         "text":"ABC123","font_mm":4,"stroke_mm":0.5},
                        {"kind":"rectangle","x":5,"y":3,"width":35,"height":16,
                         "text":"","font_mm":4,"stroke_mm":0.5,"style":{"visible":cover,"filled":true}}
                    ]
                });
                let bytes = serde_json::to_vec(&design)?;
                let mut settings = Settings {
                    format,
                    render_mode: mode,
                    width_mm: 60.,
                    height_mm: 40.,
                    dpmm: 8,
                    output_dir: tmp.path().join("files"),
                    ..Default::default()
                };
                let shown = preview(
                    &paths,
                    bytes.clone(),
                    DocumentKind::Design,
                    settings.clone(),
                    None,
                    Arc::new(AtomicBool::new(false)),
                )?;
                assert_eq!(shown.pages.len(), 1);
                let analysis = shown
                    .analysis
                    .as_ref()
                    .expect("missing design preview evidence");
                assert_eq!(analysis.version, 5);
                assert_eq!(analysis.damaged_barcodes(), usize::from(cover));
                settings.job_policy.clock_unix_ms =
                    shown.report.as_ref().unwrap().policy.clock_unix_ms;
                assert!(settings.job_policy.clock_unix_ms.is_some());
                let prepared = preflight(
                    &paths,
                    ExportInput::Source {
                        bytes,
                        preview_engine: Some(shown.engine),
                    },
                    DocumentKind::Design,
                    settings,
                    "design".into(),
                )?;
                assert_eq!(
                    prepared.report.as_ref().unwrap().report_id,
                    analysis.report_id
                );
            }
        }
        assert!(store.jobs(1)?.is_empty());
        assert!(!tmp.path().join("files").exists());
        Ok(())
    }

    #[test]
    fn frozen_preflight_explains_all_warnings_in_both_languages_and_never_queues_on_cancel(
    ) -> Result<()> {
        use labelize_printer_core::{engine::protocol::PaperMode, OutputFormat, Store};
        let tmp = tempfile::tempdir()?;
        let paths = AppPaths::new(tmp.path().join("profile"))?;
        let store = Store::open(paths.clone())?;
        let mut settings = Settings {
            format: OutputFormat::Png,
            output_dir: tmp.path().join("files"),
            width_mm: 60.,
            height_mm: 40.,
            ..Default::default()
        };
        settings.job_policy.paper = PaperMode::Fixed;
        let source=b"N\nq640\nQ320,24\nLO4,4,20,4\nP1\nN\nQabc,24\nQ320,24\nB520,30,0,1,2,2,50,N,\"PRIVATE\"\nP1\n".to_vec();
        let shown = preview(
            &paths,
            source.clone(),
            DocumentKind::Epl,
            settings.clone(),
            None,
            Arc::new(AtomicBool::new(false)),
        )?;
        let analysis = shown.analysis.as_ref().unwrap();
        assert_eq!(analysis.pages[0].summary.info, 1);
        settings.job_policy.clock_unix_ms = analysis.profile.policy.clock_unix_ms;
        let export = preflight(
            &paths,
            ExportInput::Source {
                bytes: source,
                preview_engine: Some(shown.engine.clone()),
            },
            DocumentKind::Epl,
            settings.clone(),
            "Example".into(),
        )?;
        let report = export.report.as_ref().unwrap();
        assert_eq!(analysis.report_id, report.report_id);
        let consent = report.required_consent();
        assert_eq!(consent, Consent::MissingBarcodes);
        let (_, action) = crate::ui::review_labels(consent);
        for lang in crate::i18n::Language::ALL.iter().copied() {
            let msg = lang.job_report(report);
            assert!(
                msg.contains("Qabc,24") && !msg.contains("PRIVATE") && !msg.contains("%{"),
                "{msg}"
            );
            assert!(msg.contains("60 × 40") && msg.contains("80 × 40"), "{msg}");
            let action = lang.text(action);
            if lang.locale() == "zh-CN" {
                assert!(
                    msg.contains("第 2 页")
                        && msg.contains("条码完全超出")
                        && msg.contains("第 1 个对象（条码）"),
                    "{msg}"
                );
                assert_eq!(action, "确认缺少条码并导出");
            } else {
                assert!(
                    msg.contains("Page 2") && msg.contains("Object 1 (Barcode)"),
                    "{msg}"
                );
                assert!(action.contains("missing barcodes"));
            }
        }
        assert!(export.submit(&paths, Consent::Warnings).is_err());
        assert!(store.jobs(5)?.is_empty());
        assert!(!settings.output_dir.exists());
        Ok(())
    }

    #[test]
    fn identical_printer_jobs_share_all_risk_evidence_but_have_distinct_source_maps() -> Result<()>
    {
        use labelize_printer_core::{
            design::TemplateLanguage, engine::protocol::PaperMode, OutputFormat,
        };
        let tmp = tempfile::tempdir()?;
        let paths = AppPaths::new(tmp.path().join("profile"))?;
        let mut settings = Settings {
            format: OutputFormat::Png,
            output_dir: tmp.path().join("files"),
            width_mm: 60.,
            height_mm: 50.,
            dpmm: 8,
            ..Default::default()
        };
        settings.job_policy.paper = PaperMode::Fixed;
        settings.job_policy.clock_unix_ms = Some(0);
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/print-templates");
        let mut records = Vec::new();
        for name in ["first.json", "second.json"] {
            let template = TemplateRecord {
                language: TemplateLanguage::Epl,
                values: serde_json::from_slice(&fs::read(samples.join(name))?)?,
            };
            let mut pair = Vec::new();
            for (kind, file) in [
                (DocumentKind::Design, "shipping.labelize.json"),
                (DocumentKind::Epl, "shipping.tpl.epl"),
            ] {
                let shown = preview(
                    &paths,
                    fs::read(samples.join(file))?,
                    kind,
                    settings.clone(),
                    Some(template.clone()),
                    Arc::new(AtomicBool::new(false)),
                )?;
                assert!(shown.template.as_ref().unwrap().problems.is_empty());
                let report = shown.analysis.as_ref().unwrap();
                let filled = fs::read(shown.directory.path().join(FILLED_JOB))?;
                assert_eq!(report.input_sha256, JobReportV2::input_digest(&filled));
                // The QR starts at dot 584, outside the 480-dot fixed sheet.
                assert_eq!(report.summary.outside_barcodes, 1);
                let checked = preflight(
                    &paths,
                    ExportInput::Filled(
                        shown.directory,
                        shown.engine,
                        shown.binding.unwrap(),
                        kind,
                    ),
                    DocumentKind::Epl,
                    settings.clone(),
                    file.into(),
                )?;
                assert_eq!(checked.report.as_ref().unwrap().report_id, report.report_id);
                assert!(checked.submit(&paths, Consent::Warnings).is_err());
                pair.push(report.clone());
            }
            assert_ne!(pair[0].report_id, pair[1].report_id);
            assert_ne!(pair[0].template_digest(), pair[1].template_digest());
            // Only the original can attest to coverage of flattened artwork.
            assert_eq!(pair[0].version, 5);
            assert!(pair[0].coverage.take().is_some());
            assert!(pair[1].coverage.is_none());
            pair[0].version = 4;
            for item in &mut pair {
                for page in &mut item.pages {
                    assert!(page.template.take().is_some());
                }
                item.report_id = item.semantic_id()?;
            }
            assert_eq!(pair[0], pair[1]);
            records.push(pair.remove(0));
        }
        assert_ne!(records[0], records[1]);
        assert!(!settings.output_dir.exists());
        Ok(())
    }

    #[test]
    fn filled_zpl_uses_the_same_verified_bytes_and_counts_as_raw_input() -> Result<()> {
        use labelize_printer_core::{
            design::TemplateLanguage, engine::protocol::PaperMode, OutputFormat,
        };
        let tmp = tempfile::tempdir()?;
        let paths = AppPaths::new(tmp.path().join("profile"))?;
        let mut settings = Settings {
            format: OutputFormat::Png,
            width_mm: 60.,
            height_mm: 40.,
            output_dir: tmp.path().join("out"),
            ..Default::default()
        };
        settings.job_policy.paper = PaperMode::Fixed;
        settings.job_policy.clock_unix_ms = Some(0);
        let bytes = b"^XA\n^CI28\n^FXLabelize field text^FS\n^FO5,5^A0N,30,30^FH^FD{{order}}^FS\n^FO0,40^B7N,5,2,3,3,Y^FD344566700123456789012345678901234567890123456789^FS^PQ2^XZ";
        let mut last = None;
        for value in ["First", "Other"] {
            let shown = preview(
                &paths,
                bytes.to_vec(),
                DocumentKind::Zpl,
                settings.clone(),
                Some(TemplateRecord {
                    language: TemplateLanguage::Zpl,
                    values: [("order".into(), value.into())].into(),
                }),
                Arc::new(AtomicBool::new(false)),
            )?;
            assert!(shown.template.as_ref().unwrap().problems.is_empty());
            let filled = fs::read(shown.directory.path().join(FILLED_JOB))?;
            let report = shown.analysis.as_ref().unwrap();
            assert_eq!(report.required_consent(), Consent::MissingBarcodes);
            assert_eq!(report.missing_barcodes(), 2);
            assert_eq!(report.summary.outside_barcodes, 0);
            let missing = &report.integrity.as_ref().unwrap().pages[0].omissions[0];
            assert!(filled[missing.bytes.clone()].starts_with(b"^B7"));
            assert_ne!(last.as_ref(), Some(&report.report_id));
            last = Some(report.report_id.clone());
            for language in crate::i18n::Language::ALL.iter().copied() {
                let text = language.job_report(report);
                assert!(
                    text.contains("PDF417") && !text.contains("%{") && !text.contains("3445667"),
                    "{text}"
                );
                assert!(
                    text.contains(if language.locale() == "zh-CN" {
                        "第 2 页"
                    } else {
                        "Page 2"
                    }),
                    "{text}"
                );
            }
            let raw = preview(
                &paths,
                filled,
                DocumentKind::Zpl,
                settings.clone(),
                None,
                Arc::new(AtomicBool::new(false)),
            )?;
            // All printer evidence must agree when only the source map is removed.
            let mut plain = report.clone();
            for p in &mut plain.pages {
                assert!(p.template.take().is_some());
            }
            plain.report_id = plain.semantic_id()?;
            assert_ne!(plain.report_id, report.report_id);
            assert_eq!(raw.analysis.as_ref(), Some(&plain));
            let checked = preflight(
                &paths,
                ExportInput::Filled(
                    shown.directory,
                    shown.engine,
                    shown.binding.unwrap(),
                    DocumentKind::Zpl,
                ),
                DocumentKind::Zpl,
                settings.clone(),
                "submitted".into(),
            )?;
            assert_eq!(checked.report.as_ref(), Some(report));
            assert!(checked.submit(&paths, Consent::Warnings).is_err());
            assert!(!settings.output_dir.exists());
        }
        Ok(())
    }

    #[test]
    fn standalone_markers_never_claim_the_printed_element_is_a_design_object() -> Result<()> {
        use labelize_printer_core::{design::TemplateLanguage, engine::protocol::PaperMode};
        let root = tempfile::tempdir()?;
        let paths = AppPaths::new(root.path().join("profile"))?;
        let mut settings = Settings {
            width_mm: 40.,
            height_mm: 40.,
            dpmm: 8,
            ..Default::default()
        };
        settings.job_policy.paper = PaperMode::Fixed;
        let source = b"^XA\n^FO2,2^GB8,8,8^FS\n^FXLabelize field code128^FS\n^FO400,80^BY2,3,1^BCN,80,N,N,N,A^FH^FD{{code}}^FS\n^XZ\n";
        let shown = preview(
            &paths,
            source.to_vec(),
            DocumentKind::Zpl,
            settings,
            Some(TemplateRecord {
                language: TemplateLanguage::Zpl,
                values: [("code".into(), "ABC123".into())].into(),
            }),
            Arc::new(AtomicBool::new(false)),
        )?;
        let report = shown.analysis.unwrap();
        let field = report.pages[0]
            .template
            .as_ref()
            .unwrap()
            .source(2)
            .unwrap();
        assert_eq!((field.object, field.field), (None, 1));
        for lang in crate::i18n::Language::ALL.iter().copied() {
            let s = lang.job_report(&report);
            assert!(
                s.contains(if lang.locale() == "zh-CN" {
                    "字段 1"
                } else {
                    "Field 1"
                }),
                "{s}"
            );
            assert!(!s.contains("ABC123") && !s.contains("%{"));
        }
        Ok(())
    }

    #[test]
    fn desktop_preserves_failure_positions_and_binary_offsets_in_both_languages() -> Result<()> {
        use labelize_printer_core::document::SourcePosition;
        let root = tempfile::tempdir()?;
        let paths = AppPaths::new(root.path().join("profile"))?;
        for (kind, input, end) in [
            (
                DocumentKind::Zpl,
                "^XA^FD终^FS^XZ\r\n^XA^FD演示^FS".as_bytes(),
                "^XZ",
            ),
            (DocumentKind::Dpl, b"\x02L\rD11\r", "E or X"),
        ] {
            let result = preview(
                &paths,
                input.to_vec(),
                kind,
                Settings::default(),
                None,
                Arc::new(AtomicBool::new(false)),
            )?;
            let problem = result.problem.unwrap();
            assert!(result.pages.is_empty());
            assert_eq!(problem.failure.bytes, Some(input.len()..input.len()));
            assert_eq!(
                problem.position,
                if kind == DocumentKind::Zpl {
                    Some(SourcePosition {
                        line: 2,
                        column: 12,
                    })
                } else {
                    None
                }
            );
            for language in crate::i18n::Language::ALL.iter().copied() {
                let text = language.job_problem(&problem, false);
                assert!(
                    text.contains(end)
                        && text.contains(&input.len().to_string())
                        && !text.contains("%{"),
                    "{text}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn quality_review_names_the_symbol_and_requires_the_matching_localized_action() -> Result<()> {
        use labelize_printer_core::{engine::protocol::PaperMode, OutputFormat, Store};
        let dir = tempfile::tempdir()?;
        let paths = AppPaths::new(dir.path().join("profile"))?;
        let store = Store::open(paths.clone())?;
        let mut settings = Settings {
            format: OutputFormat::Png,
            output_dir: dir.path().join("result"),
            width_mm: 60.,
            height_mm: 40.,
            ..Default::default()
        };
        settings.job_policy.paper = PaperMode::Fixed;
        settings.job_policy.declared_copies = true;
        let damaged = b"N\nB60,60,0,1,2,4,40,N,\"ABC123\"\nLO80,60,20,20\nP2\n";
        let missing = b"N\nB550,60,0,1,2,4,40,N,\"ABC123\"\nP1\n";
        let quiet = b"N\nB60,60,0,1,2,4,40,N,\"ABC123\"\nLO262,60,1,10\nP1\n";
        let approximate = b"N\nb20,20,Q,m1,\"ABC123\"\nP1\n";
        for (source, consent, english, chinese) in [
            (
                damaged.to_vec(),
                Consent::DamagedBarcodes,
                "may not scan",
                "可能无法扫码",
            ),
            (
                [damaged.as_slice(), missing].concat(),
                Consent::MissingAndDamagedBarcodes,
                "may not scan",
                "可能无法扫码",
            ),
            (quiet.to_vec(), Consent::Warnings, "clear margin", "静区"),
            (
                approximate.to_vec(),
                Consent::Warnings,
                "Model 1",
                "Model 1",
            ),
        ] {
            let view = preview(
                &paths,
                source.clone(),
                DocumentKind::Epl,
                settings.clone(),
                None,
                Arc::new(AtomicBool::new(false)),
            )?;
            let report = view.analysis.as_ref().unwrap();
            assert_eq!(report.version, 4);
            assert_eq!(report.required_consent(), consent);
            let span = report.quality.as_ref().unwrap().pages[0].findings[0]
                .bytes()
                .unwrap();
            assert_eq!(span.start, 2);
            let (_, action) = crate::ui::review_labels(consent);
            for &locale in crate::i18n::Language::ALL {
                let text = locale.job_report(report);
                let zh = locale.locale() == "zh-CN";
                assert!(
                    !text.contains("ABC123")
                        && !text.contains("%{")
                        && text.contains(if zh { chinese } else { english }),
                    "{text}"
                );
                assert!(text.contains("[2, "));
                if consent.accepts_damage() {
                    assert!(text.contains("20 × 20") && text.contains("Code 128"));
                    assert!(
                        text.contains(if zh { "第 2 份" } else { "Copy 2" }),
                        "{text}"
                    );
                    assert_ne!(
                        locale.text(action),
                        locale.text(crate::i18n::Text::AcceptWarning)
                    );
                    assert!(locale
                        .text(action)
                        .contains(if zh { "风险" } else { "risk" }));
                }
            }
            settings.job_policy.clock_unix_ms = report.profile.policy.clock_unix_ms;
            let export = preflight(
                &paths,
                ExportInput::Source {
                    bytes: source,
                    preview_engine: Some(view.engine.clone()),
                },
                DocumentKind::Epl,
                settings.clone(),
                "Check".into(),
            )?;
            assert_eq!(export.report.as_ref().unwrap().report_id, report.report_id);
            // A canceled preflight never stages a submission. No report is
            // allowed to use another category of consent.
            if consent.accepts_damage() {
                assert!(export.submit(&paths, Consent::Warnings).is_err());
            } else {
                drop(export);
            }
            assert!(store.jobs(10)?.is_empty());
            assert!(!settings.output_dir.exists());
        }
        let prefix = b"N\nb315,165,Q,m1,\"EARLIER\"\n";
        let mixed = [prefix.as_slice(), &damaged[2..]].concat();
        let view = preview(
            &paths,
            mixed,
            DocumentKind::Epl,
            settings,
            None,
            Arc::new(AtomicBool::new(false)),
        )?;
        let report = view.analysis.as_ref().unwrap();
        assert_eq!(report.required_consent(), Consent::DamagedBarcodes);
        for page in 0..2 {
            assert_eq!(
                crate::studio::review_offset(report, page),
                Some(prefix.len())
            );
        }
        assert_eq!(crate::studio::review_offset(report, 2), None);
        Ok(())
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;
    use anyhow::Context;
    use labelize_printer_core::{
        design::{DesignDocument, DesignObject, ObjectKind, TemplateLanguage},
        engine::protocol::{DeviceFailure, FieldRole},
        Store,
    };
    #[test]
    fn invalid_device_design_never_enters_the_queue() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = AppPaths::new(tmp.path().join("profile"))?;
        let store = Store::open(paths.clone())?;
        let settings = Settings {
            width_mm: 80.,
            height_mm: 40.,
            dpmm: 8,
            output_dir: tmp.path().join("files"),
            ..Default::default()
        };
        let mut first = DesignObject::new(ObjectKind::Text);
        first.style.visible = false;
        let mut code = DesignObject::new(ObjectKind::Code128);
        code.x = 4.;
        code.y = 4.;
        code.width = 60.;
        code.height = 24.;
        code.text = "{{id}}".into();
        code.variable = true;
        code.style.quiet_modules = 9;
        let doc = DesignDocument {
            version: 5,
            width_mm: 80.,
            height_mm: 40.,
            objects: vec![first, code],
            samples: [("id".into(), "ABC123".into())].into(),
            ..Default::default()
        };
        let bytes = serde_json::to_vec(&doc)?;
        let direct = preflight(
            &paths,
            ExportInput::Source {
                bytes: bytes.clone(),
                preview_engine: None,
            },
            DocumentKind::Design,
            settings.clone(),
            "blocked".into(),
        );
        let image = preview(
            &paths,
            bytes.clone(),
            DocumentKind::Design,
            settings.clone(),
            None,
            Arc::new(AtomicBool::new(false)),
        );
        let tpl = export_template(&paths, bytes.clone(), TemplateLanguage::Zpl, 8);
        for (i, err) in [direct.err(), image.err(), tpl.err()]
            .into_iter()
            .enumerate()
        {
            let err = err.context("Unexpected accepted output")?;
            let problem = err
                .downcast_ref::<DeviceFailure>()
                .with_context(|| format!("Lost device failure: {err:#}"))?;
            let item = &problem.issues[0];
            assert_eq!(item.object, Some(2));
            assert_eq!(item.role, Some(FieldRole::Barcode));
            assert_eq!(item.issue.code, "barcode.quiet_too_small");
            assert_eq!((item.issue.actual, item.issue.minimum), (Some(9), Some(10)));
            if i == 2 {
                assert_eq!(item.field, Some(1));
            }
        }
        assert!(store.jobs(1)?.is_empty());
        assert!(!settings.output_dir.exists());
        assert_eq!(bytes, serde_json::to_vec(&doc)?);
        Ok(())
    }
}
