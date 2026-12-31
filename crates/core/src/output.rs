use crate::{
    engine::protocol::{JobOutput, JobPage, JobReplyV2, JobRequestV2},
    paths::atomic_write,
    *,
};
use anyhow::{Context, Result};
use flate2::{write::ZlibEncoder, Compression};
use image::GrayImage;
use lopdf::{dictionary, Document, Object, Stream};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

pub struct RenderedPage {
    pub pixels: GrayImage,
    pub width_mm: f64,
    pub height_mm: f64,
    pub dpi_x: f64,
    pub dpi_y: f64,
}

/// In-process callers and the scheduler use the same durable commit protocol.
pub fn render_job(paths: &AppPaths, original: &JobRecord) -> Result<OutputReceipt> {
    let store = Store::open(paths.clone())?;
    let lock = delivery::JobLock::acquire(paths, &original.id)?;
    let mut job = store.job(&original.id)?;
    if job.state == JobState::Saved {
        return OutputReceipt::committed(&job);
    }
    anyhow::ensure!(
        job.lifecycle.revision == original.lifecycle.revision,
        "Refresh the job before rendering"
    );
    store.claim(&mut job)?;
    let result = prepare(&store, &lock, &mut job).and_then(|_| lock.commit(&store, &mut job));
    if let Err(error) = &result {
        store.attempt_failed(&job, format!("{error:#}"))?;
    }
    result
}

/// Run only in the isolated child. The parent must still verify the receipt,
/// persist commit intent and publish the whole directory under the job lock.
pub fn prepare(store: &Store, lock: &delivery::JobLock, job: &mut JobRecord) -> Result<()> {
    lock.check(store, job)?;
    anyhow::ensure!(
        job.state == JobState::Processing && job.lifecycle.intent.is_none(),
        "Stale worker"
    );
    if let Err(e) = job
        .verify_input(&store.paths)
        .and_then(|_| job.check_target())
    {
        store.pause_dependency(job, &e)?;
        return Err(e);
    }
    if matches!(job.input, PrintJobInput::RasterPages { .. }) {
        return render_job_inner(&store.paths, job, None);
    }
    // A v1 map from an older design has no record of flattened barcodes.
    // Read-only history still works. Only the original can provide a new check.
    if job.lifecycle.version == 6 && job.template_map_digest().is_some() {
        use engine::protocol::{TemplateMap, TEMPLATE_MAP};
        let map = TemplateMap::load(
            &store.paths.job_dir(&job.id)?.join(TEMPLATE_MAP),
            job.template_map_digest().context("Missing field map")?,
        )?;
        if map.design {
            let error = anyhow::anyhow!(
                "Reopen the original design and bind the record again to check all barcodes"
            );
            store.pause_dependency(job, &error)?;
            return Err(error);
        }
    }
    if job.needs_fresh_review() {
        let error = anyhow::anyhow!("Retry with the current engine to review this older job");
        store.pause_dependency(job, &error)?;
        return Err(error);
    }
    let client = match engine::Client::pinned(&store.paths, job.engine.as_ref()) {
        Ok(c) => c,
        Err(e) => {
            store.pause_dependency(job, &e)?;
            return Err(e);
        }
    };
    if job.requires_diagnostics_v3() {
        if job.settings.job_policy.declared_copies && !client.identity.supports_declared_copies() {
            let error=anyhow::anyhow!("This job needs an engine that supports declared copies. Restore a compatible engine or retry with the current engine.");
            store.pause_dependency(job, &error)?;
            return Err(error);
        }
        if !job.accepts_engine(&client.identity) {
            let error = anyhow::anyhow!("This export requires version {} diagnostics. Restore a compatible engine or retry with the current engine.",job.report_generation());
            store.pause_dependency(job, &error)?;
            return Err(error);
        }
        // Only a job without prior consent or delivery intent may enter
        // this path from an older queue. Preserve its exact paper policy.
        if job.lifecycle.version < 4 {
            job.lifecycle.version = 4;
        }
        job.settings
            .job_policy
            .clock_unix_ms
            .get_or_insert_with(|| chrono::Utc::now().timestamp_millis());
    }
    job.engine = Some(client.identity.clone());
    store.put(job)?;
    let verified = if job.requires_diagnostics_v3() {
        Some(verify_export(store, job, &client)?)
    } else {
        None
    };
    client.scope(|| render_job_inner(&store.paths, job, verified))
}

struct VerifiedExport {
    scratch: tempfile::TempDir,
    pages: Vec<JobPage>,
}

/// Analyze and, only when authorized, render into a private workspace.
/// Nothing in the user's destination exists on behalf of a pending review.
fn verify_export(
    store: &Store,
    job: &mut JobRecord,
    client: &engine::Client,
) -> Result<VerifiedExport> {
    let (input, kind) = job
        .label_input(&store.paths)?
        .context("Missing printer-language input")?;
    let scratch = tempfile::tempdir()?;
    let output = if job.settings.format == OutputFormat::Pdf
        && job.settings.render_mode == RenderMode::Vector
    {
        JobOutput::VectorPdf
    } else {
        JobOutput::Render
    };
    let result = (|| -> Result<JobReplyV2> {
        let proof = job.lifecycle.confirmation.as_ref();
        if let Some(proof) = proof {
            proof.verify(job)?;
        }
        let request = JobRequestV2 {
            input,
            kind,
            settings: job.settings.clone(),
            output,
            directory: scratch.path().to_owned(),
            expected_report_id: proof.map(|p| p.report_id.clone()),
        };
        let reply = if job.requires_design_coverage() {
            match job.template_map_digest() {
                Some(digest) => client.bound_output(&request, digest, None)?,
                None => client.design_output(&request, None)?,
            }
        } else if let Some(digest) = job.template_map_digest() {
            client.bound_job_v4(&request, digest, None)?
        } else if job.requires_diagnostics_v4() {
            client.job_v4(&request, None)?
        } else {
            client.job_v3(&request, None)?
        };
        job.verify_input(&store.paths)?;
        Ok(reply)
    })();
    // A checked design rejection is deterministic for this input. A
    // missing process or a malformed reply still uses dependency recovery.
    let mut device_issues = Vec::new();
    let reply = match result {
        Err(error) => {
            let Some(device) = error.downcast_ref::<engine::protocol::DeviceFailure>() else {
                store.pause_dependency(job, &error)?;
                return Err(error);
            };
            device.validate()?;
            job.verify_input(&store.paths)?;
            device_issues.clone_from(&device.issues);
            JobReplyV2::Rejected {
                failure: engine::protocol::JobFailure {
                    code: device.issues[0].issue.code.clone(),
                    page: None,
                    bytes: None,
                    integrity: None,
                    message: device.fallback.clone(),
                },
            }
        }
        Ok(reply) => reply,
    };
    let report = match reply {
        JobReplyV2::Rejected { failure } => {
            let (path, _) = job
                .label_input(&store.paths)?
                .context("Missing failed job input")?;
            let mut problem = document::JobProblem::new(failure, &document::read_input(&path)?);
            problem.device_issues = device_issues;
            anyhow::ensure!(
                job.lifecycle.input_sha256.as_ref() == Some(&problem.input_sha256),
                "The job input changed during inspection"
            );
            // Persist the structured rejection in the same transaction as
            // the failed state. A scheduler restart cannot replay a hard error.
            job.state = JobState::Failed;
            job.error = Some(problem.to_string());
            job.lifecycle.problem = Some(Box::new(problem.clone()));
            job.updated_at = chrono::Utc::now().to_rfc3339();
            store.put(job)?;
            return Err(problem.into());
        }
        JobReplyV2::Analyzed { report, .. }
            if report.required_consent() == approval::Consent::NoWarnings =>
        {
            // A previously checked snapshot changed. Even a clean new report
            // cannot be substituted for that export without a fresh review.
            job.lifecycle.confirmation = None;
            let error = anyhow::anyhow!(
                "Export details changed. Check the job and retry with the current engine"
            );
            store.pause_dependency(job, &error)?;
            return Err(error);
        }
        JobReplyV2::Analyzed { report, .. } => {
            store.record_report(job, &report, true)?;
            anyhow::bail!("Review the print job before exporting");
        }
        JobReplyV2::Ready { report, .. } => report,
    };
    // The adapter cannot authorize a job. An incorrect approval category
    // must never allow even a matching report to reach the final sink.
    if !job.permits_report(&report)? {
        store.record_report(job, &report, true)?;
        anyhow::bail!("Review the barcode risks before exporting");
    }
    store.record_report(job, &report, false)?;
    Ok(VerifiedExport {
        scratch,
        pages: report.pages.iter().map(|p| p.page(output)).collect(),
    })
}

fn render_job_inner(
    paths: &AppPaths,
    job: &JobRecord,
    verified: Option<VerifiedExport>,
) -> Result<()> {
    job.settings.validate_for(match &job.input {
        PrintJobInput::LabelFile { language, .. } => Some(*language),
        _ => None,
    })?;
    anyhow::ensure!(
        job.transport_complete,
        "Incomplete transport cannot be rendered"
    );
    let base = job.output_base()?;
    fs::create_dir_all(&job.settings.output_dir).context("Cannot create output directory")?;
    let final_dir = job.destination()?;
    let temp_dir = job.staging()?;
    // Never remove or reuse a pre-existing staging directory.
    fs::create_dir(&temp_dir)?;
    let result = (|| -> Result<()> {
        paths::private_dir(&temp_dir)?;
        let mut sink = PageSink::new(
            job.settings.format,
            temp_dir.clone(),
            final_dir.clone(),
            &base,
        );
        match &job.input {
            PrintJobInput::Zpl { .. } | PrintJobInput::LabelFile { .. } => {
                job.label_input(paths)?
                    .context("Missing verified document")?;
                let output = verified.context("Missing verified engine output")?;
                sink.artifacts(&job.settings, output.scratch.path(), output.pages)?;
            }
            PrintJobInput::RasterPages { pages } => {
                anyhow::ensure!(
                    !pages.is_empty() && pages.len() <= MAX_PAGES,
                    "Invalid raster page count"
                );
                for page in pages {
                    let file = job_file(paths, &job.id, &page.file)?;
                    let (w, h) = image::ImageReader::open(&file)?
                        .with_guessed_format()?
                        .into_dimensions()?;
                    validate_pixels(w, h)?;
                    let mut reader = image::ImageReader::open(&file)?.with_guessed_format()?;
                    let mut limits = image::Limits::default();
                    limits.max_image_width = Some(32000);
                    limits.max_image_height = Some(32000);
                    limits.max_alloc = Some(MAX_PAGE_PIXELS * 4);
                    reader.limits(limits);
                    let pixels = reader.decode()?.into_luma8();
                    sink.push(RenderedPage {
                        pixels,
                        width_mm: page.width_mm,
                        height_mm: page.height_mm,
                        dpi_x: page.dpi_x,
                        dpi_y: page.dpi_y,
                    })?;
                }
            }
        }
        let (count, files) = sink.finish()?;
        OutputReceipt::prepare(job, paths, count, files)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&temp_dir);
    }
    result
}

fn job_file(paths: &AppPaths, id: &str, path: &Path) -> Result<PathBuf> {
    anyhow::ensure!(
        path.components().count() == 1 && path.file_name().is_some() && !path.is_absolute(),
        "Invalid job file path"
    );
    Ok(paths.job_dir(id)?.join(path))
}

struct PageSink {
    format: OutputFormat,
    temp_dir: PathBuf,
    final_dir: PathBuf,
    base: String,
    document: Document,
    pages_id: (u32, u16),
    kids: Vec<Object>,
    files: Vec<PathBuf>,
    count: usize,
}

impl PageSink {
    fn new(format: OutputFormat, temp_dir: PathBuf, final_dir: PathBuf, base: &str) -> Self {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        Self {
            format,
            temp_dir,
            final_dir,
            base: base.into(),
            document,
            pages_id,
            kids: Vec::new(),
            files: Vec::new(),
            count: 0,
        }
    }
    fn artifacts(
        &mut self,
        settings: &Settings,
        scratch: &Path,
        pages: Vec<JobPage>,
    ) -> Result<()> {
        let vector_pdf =
            self.format == OutputFormat::Pdf && settings.render_mode == RenderMode::Vector;
        if self.format == OutputFormat::Zpl {
            anyhow::ensure!(pages.len() == 1, "Expected a single design");
            let name = format!("{}.zpl", self.base);
            atomic_write(
                &self.temp_dir.join(&name),
                &fs::read(scratch.join("output.zpl"))?,
            )?;
            self.files.push(self.final_dir.join(name));
            self.count = 1;
        } else if vector_pdf {
            let name = format!("{}.pdf", self.base);
            atomic_write(
                &self.temp_dir.join(&name),
                &fs::read(scratch.join("output.pdf"))?,
            )?;
            self.files.push(self.final_dir.join(name));
            self.count = pages.len();
        } else {
            let dpi = 25.4 * f64::from(settings.dpmm) * f64::from(settings.output_scale());
            for page in pages {
                let file = scratch.join(page.file.context("Missing engine output")?);
                let pixels = image::open(file)?.to_luma8();
                anyhow::ensure!(
                    pixels.dimensions() == (page.width, page.height),
                    "Output dimensions changed"
                );
                self.push(RenderedPage {
                    pixels,
                    width_mm: page.width_mm,
                    height_mm: page.height_mm,
                    dpi_x: dpi,
                    dpi_y: dpi,
                })?;
            }
        }
        Ok(())
    }

    fn push(&mut self, page: RenderedPage) -> Result<()> {
        validate_pixels(page.pixels.width(), page.pixels.height())?;
        validate_media(page.width_mm, page.height_mm)?;
        anyhow::ensure!(
            page.dpi_x.is_finite()
                && page.dpi_y.is_finite()
                && page.dpi_x > 0.0
                && page.dpi_y > 0.0,
            "Invalid page resolution"
        );
        self.count += 1;
        anyhow::ensure!(self.count <= MAX_PAGES, "Page count limit exceeded");
        if self.format == OutputFormat::Png {
            let name = format!("{}-{:04}.png", self.base, self.count);
            let file = fs::File::create(self.temp_dir.join(&name))?;
            let mut encoder = png::Encoder::new(
                BufWriter::new(&file),
                page.pixels.width(),
                page.pixels.height(),
            );
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_pixel_dims(Some(png::PixelDimensions {
                xppu: (page.dpi_x / 0.0254).round() as u32,
                yppu: (page.dpi_y / 0.0254).round() as u32,
                unit: png::Unit::Meter,
            }));
            let mut writer = encoder.write_header()?;
            writer.write_image_data(page.pixels.as_raw())?;
            writer.finish()?;
            file.sync_all()?;
            self.files.push(self.final_dir.join(name));
        } else {
            let width_pt = page.width_mm * 72.0 / 25.4;
            let height_pt = page.height_mm * 72.0 / 25.4;
            let mut compressor = ZlibEncoder::new(Vec::new(), Compression::default());
            compressor.write_all(page.pixels.as_raw())?;
            let image_id = self.document.add_object(Stream::new(dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => page.pixels.width() as i64,
                "Height" => page.pixels.height() as i64, "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8, "Filter" => "FlateDecode",
            }, compressor.finish()?));
            let content = format!("q {width_pt} 0 0 {height_pt} 0 0 cm /PageImage Do Q");
            let content_id = self
                .document
                .add_object(Stream::new(dictionary! {}, content.into_bytes()));
            let page_id = self.document.add_object(dictionary! {
                "Type" => "Page", "Parent" => self.pages_id,
                "MediaBox" => vec![0.into(), 0.into(), Object::Real(width_pt as f32), Object::Real(height_pt as f32)],
                "Contents" => content_id,
                "Resources" => dictionary! { "XObject" => dictionary! { "PageImage" => image_id } },
            });
            self.kids.push(page_id.into());
        }
        Ok(())
    }
    fn finish(mut self) -> Result<(usize, Vec<PathBuf>)> {
        anyhow::ensure!(self.count > 0, "Cannot save an empty print job");
        if self.format == OutputFormat::Pdf && self.files.is_empty() {
            self.document.objects.insert(
                self.pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages", "Kids" => self.kids, "Count" => self.count as i64,
                }),
            );
            let catalog = self
                .document
                .add_object(dictionary! { "Type" => "Catalog", "Pages" => self.pages_id });
            self.document.trailer.set("Root", catalog);
            let name = format!("{}.pdf", self.base);
            let mut file = fs::File::create(self.temp_dir.join(&name))?;
            self.document.save_to(&mut file)?;
            file.sync_all()?;
            self.files.push(self.final_dir.join(name));
        }
        Ok((self.count, self.files))
    }
}
