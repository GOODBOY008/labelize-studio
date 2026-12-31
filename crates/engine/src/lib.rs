//! Independently packaged native implementation of Studio's engine protocol.
pub use labelize_printer_core::*;
pub mod design;
pub mod document;
mod feedback;
use anyhow::{ensure, Result};
use engine::protocol::{
    Identity, Operation, PageArtifact, CAPABILITIES, JOB_CAPABILITIES, PROTOCOL,
};
pub use feedback::respond;
use std::{fs, path::Path};

pub fn identity() -> Identity {
    Identity {
        protocol: PROTOCOL,
        // A shared target directory can contain build metadata from a different pin.
        // Advertise the SDK whose renderer is actually linked into this executable.
        labelize_version: labelize::VERSION.into(),
        revision: env!("LABELIZE_ENGINE_REVISION").parse().unwrap(),
        target: engine::protocol::target().into(),
        capabilities: CAPABILITIES
            .iter()
            .chain(JOB_CAPABILITIES)
            .chain([
                &engine::protocol::DIAGNOSTICS_V2,
                &engine::protocol::DIAGNOSTICS_V3,
                &engine::protocol::DIAGNOSTICS_V4,
                &engine::protocol::BIND_TEMPLATE_V3,
                &engine::protocol::BIND_TEMPLATE_V4,
                &engine::protocol::DEVICE_CAPABILITIES_V1,
                &engine::protocol::DEVICE_FEEDBACK_V1,
                &engine::protocol::JOB_REASONS_V1,
                &engine::protocol::DESIGN_OUTPUT,
                &engine::protocol::BOUND_OUTPUT,
                &engine::protocol::TEMPLATE_EXPORT,
                &engine::protocol::DECLARED_COPIES,
            ])
            .map(|v| (*v).into())
            .collect(),
        design_versions: (1..=design::TEMPLATE_VERSION).collect(),
    }
}
pub fn execute(operation: Operation) -> Result<serde_json::Value> {
    execute_with_feedback(operation, false)
}

fn execute_with_feedback(operation: Operation, feedback: bool) -> Result<serde_json::Value> {
    use serde_json::json;
    match operation {
        Operation::DeviceCapabilitiesV1 { query } => {
            query.validate()?;
            let language = labelize::Language::from_name(query.language.name())
                .ok_or_else(|| anyhow::anyhow!("Unknown printer language"))?;
            let target =
                labelize::native::Target::new_checked(language, query.dpmm, query.page_height)?;
            let table = target.capabilities();
            let mut reply = serde_json::to_value(&table)?;
            if feedback {
                for (n, symbol) in table.symbols.iter().enumerate() {
                    reply["symbols"][n]["margins"] = serde_json::to_value(symbol.margins)?;
                }
            }
            Ok(reply)
        }
        Operation::PrepareTemplateV1 {
            input,
            language,
            dpmm,
            directory,
        } => {
            document::proofs::write(&input, language.parse()?, dpmm, &directory)?;
            Ok(json!(true))
        }
        Operation::BindDesignV1 { request, directory } => {
            let request: document::PreviewRequest =
                serde_json::from_slice(&read_bounded(&request, 1024 * 1024)?)?;
            Ok(json!(document::bind_design(&request, &directory)?))
        }
        Operation::RenderBoundV1 {
            request,
            map_sha256,
        } => Ok(serde_json::to_value(document::render_bound_design(
            &request,
            &map_sha256,
            feedback,
        )?)?),
        Operation::RenderDesignV1 { request } => Ok(serde_json::to_value(design::checked::run(
            &request, feedback,
        )?)?),
        Operation::RenderExplainedJobV4 {
            request,
            map_sha256,
        } => Ok(serde_json::to_value(document::render_explained(
            &request,
            map_sha256.as_deref(),
        )?)?),
        Operation::RenderJobV4 { request } => {
            Ok(serde_json::to_value(document::render_job_v4(&request)?)?)
        }
        Operation::RenderJobV3 { request } => {
            Ok(serde_json::to_value(document::render_job_v3(&request)?)?)
        }
        Operation::RenderJobV2 { request } => {
            Ok(serde_json::to_value(document::render_job_v2(&request)?)?)
        }
        Operation::RenderJobV1 { request } => {
            Ok(serde_json::to_value(document::render_job(&request)?)?)
        }
        Operation::Detect { input, source_name } => Ok(serde_json::to_value(document::detect(
            &source_name,
            &read_bounded(&input, MAX_INPUT_BYTES)?,
        )?)?),
        Operation::Render {
            input,
            kind,
            settings,
            directory,
        } => {
            let data = document::read_input(&input)?;
            if kind == document::DocumentKind::Design {
                document::proofs::legacy_direct(&data, settings.clone())?;
            }
            fs::create_dir_all(&directory)?;
            let mut pages = Vec::new();
            document::render(&data, kind, &settings, |page| {
                let file = format!("page-{}.png", pages.len() + 1);
                page.pixels.save(directory.join(&file))?;
                pages.push(PageArtifact {
                    file: file.into(),
                    width_mm: page.width_mm,
                    height_mm: page.height_mm,
                    dpi_x: page.dpi_x,
                    dpi_y: page.dpi_y,
                });
                Ok(())
            })?;
            Ok(serde_json::to_value(pages)?)
        }
        Operation::VectorPdf {
            input,
            kind,
            settings,
            output,
        } => {
            let data = document::read_input(&input)?;
            if kind == document::DocumentKind::Design {
                let mut proof = settings.clone();
                proof.format = OutputFormat::Pdf;
                proof.render_mode = RenderMode::Vector;
                document::proofs::legacy_direct(&data, proof)?;
            }
            let (bytes, count) = document::vector_pdf(&data, kind, &settings)?;
            paths::atomic_write(&output, &bytes)?;
            Ok(json!(count))
        }
        Operation::RenderBoundJobV4 {
            request,
            map_sha256,
        } => Ok(serde_json::to_value(document::render_bound(
            &request,
            &map_sha256,
        )?)?),
        Operation::BindTemplateV4 { request, directory } => {
            let request: document::PreviewRequest =
                serde_json::from_slice(&read_bounded(&request, 1024 * 1024)?)?;
            document::proofs::legacy_request(request, |req| {
                Ok(json!(document::bind_template_v4(req, &directory)?))
            })
        }
        Operation::BindTemplateV3 { request, directory } => {
            let request: document::PreviewRequest =
                serde_json::from_slice(&read_bounded(&request, 1024 * 1024)?)?;
            document::proofs::legacy_request(request, |req| {
                Ok(json!(document::bind_template(req, &directory)?))
            })
        }
        Operation::Preview { request, directory } => {
            let request: document::PreviewRequest =
                serde_json::from_slice(&read_bounded(&request, 1024 * 1024)?)?;
            document::proofs::legacy_request(request, |req| {
                Ok(serde_json::to_value(document::preview(req, &directory)?)?)
            })
        }
        Operation::DesignZpl {
            input,
            dpmm,
            output,
        } => {
            let data = document::read_input(&input)?;
            let design: design::DesignDocument = serde_json::from_slice(&data)?;
            let mut proof =
                engine::protocol::proof_settings(design.width_mm, design.height_mm, dpmm);
            proof.format = OutputFormat::Zpl;
            document::proofs::legacy_direct(&data, proof)?;
            paths::atomic_write(&output, design.to_zpl(dpmm)?.as_bytes())?;
            Ok(json!({"written": true}))
        }
        Operation::ExportTemplate {
            input,
            language,
            dpmm,
            output,
        } => {
            paths::atomic_write(
                &output,
                &document::proofs::legacy_template(&input, language.parse()?, dpmm)?,
            )?;
            Ok(json!({"written": true}))
        }
    }
}
pub fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Engine metadata exceeds size limit"
    );
    Ok(bytes)
}
