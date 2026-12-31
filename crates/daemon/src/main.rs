use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use interprocess::local_socket::prelude::*;
use labelize_printer_core::{
    ipc,
    paths::{atomic_write, private_file},
    platform, *,
};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(
    version,
    about = "Labelize Studio background service and local control client"
)]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Run the system listeners explicitly until stopped.
    Serve,
    /// Resume this profile. Listen only for a verified, enabled printer.
    Run,
    /// Show or change the independently installed Labelize engine.
    Engine {
        #[arg(long, conflicts_with_all = ["rollback", "bundled"])]
        activate: Option<String>,
        #[arg(long, conflicts_with = "bundled")]
        rollback: bool,
        #[arg(long)]
        bundled: bool,
    },
    #[command(hide = true)]
    PrepareUpdate {
        token: String,
    },
    #[command(hide = true)]
    CancelUpdate {
        token: String,
    },
    #[command(hide = true)]
    CommitUpdate {
        token: String,
    },
    #[command(hide = true)]
    Preview {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export a portable design as a host-filled printer-language template.
    ExportTemplate {
        input: PathBuf,
        #[arg(long, default_value = "zpl")]
        language: design::TemplateLanguage,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        dpmm: i32,
        /// Confirm this exact template, destination and sample review.
        #[arg(long)]
        review_id: Option<String>,
        #[arg(long, requires = "review_id")]
        accept_warnings: bool,
        #[arg(long, requires = "review_id")]
        accept_missing_barcodes: bool,
        #[arg(long, requires = "review_id")]
        accept_damaged_barcodes: bool,
    },
    Status,
    /// Inspect recent jobs and settings even if no background service is running.
    History,
    Refresh,
    Submit {
        path: PathBuf,
        /// Bind a design to native printer commands with a JSON record.
        #[arg(long, requires = "values")]
        template_language: Option<design::TemplateLanguage>,
        /// Path to a UTF-8 JSON object mapping field names to strings.
        #[arg(long, requires = "template_language")]
        values: Option<PathBuf>,
        /// Choose pdf or png for this job, or zpl for a design.
        #[arg(long, value_parser = parse_output_format)]
        format: Option<OutputFormat>,
        /// Use declared media per page, or keep the configured paper for every page.
        #[arg(long,value_parser=["follow","fixed"])]
        paper: Option<String>,
        /// Expand declared sets and copies once for printer-language input.
        #[arg(long)]
        declared_copies: bool,
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "Label print job")]
        title: String,
    },
    IngestRaster {
        manifest: PathBuf,
        #[arg(long)]
        wait: bool,
    },
    #[command(hide = true)]
    BeginRaster {
        title: String,
        source: String,
    },
    #[command(hide = true)]
    AbortRaster {
        id: String,
        error: String,
    },
    Job {
        id: String,
        /// Read the complete report or the structured rejection and source position.
        #[arg(long)]
        report: bool,
    },
    /// List jobs needing attention independently from the latest 100.
    Held {
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Resolve one held revision. Reissuing can duplicate a delivery.
    Resolve {
        id: String,
        #[arg(long)]
        revision: u64,
        #[arg(long,value_parser=["delivered","reissue","resume-original","retry-current"])]
        decision: String,
        #[arg(long)]
        allow_duplicate: bool,
    },
    /// Accept the warnings in one specific revision of a held job.
    Approve {
        id: String,
        #[arg(long)]
        revision: u64,
        /// Explicitly accept missing barcode symbols on this specific job.
        #[arg(long)]
        accept_missing_barcodes: bool,
        /// Accept affected symbols that may not scan on this job only.
        #[arg(long)]
        accept_damaged_barcodes: bool,
    },
    Cancel {
        id: String,
        #[arg(long)]
        revision: u64,
    },
    Retry {
        id: String,
        #[arg(long)]
        wait: bool,
    },
    TestPrint {
        #[arg(long)]
        wait: bool,
    },
    Settings {
        #[arg(long)]
        file: Option<PathBuf>,
    },
    Install,
    Uninstall,
    Stop,
    Watch,
    #[command(hide = true)]
    Worker {
        id: String,
        attempt: String,
    },
}

fn parse_output_format(value: &str) -> Result<OutputFormat> {
    match value {
        "pdf" => Ok(OutputFormat::Pdf),
        "png" => Ok(OutputFormat::Png),
        "zpl" => Ok(OutputFormat::Zpl),
        _ => bail!("Choose pdf, png, or zpl"),
    }
}

/// Keep stdout machine-readable. Show a bounded sample from the verified
/// report without echoing source text or the data encoded in a barcode.
fn review_hint(id: &str, report: &engine::protocol::JobReportV2) {
    use engine::protocol::{ElementKind, QualityFinding, Visibility};
    let mut shown = 0;
    let mut show = |page: &engine::protocol::JobPageV2, detail: String| {
        if shown < 4 {
            eprintln!(
                "Page {} · copy {} of {} · {detail}",
                page.number, page.copy, page.copies
            );
            shown += 1;
        }
    };
    for (index, page) in report.pages.iter().enumerate() {
        let origin = |element, kind: &str| {
            if let Some(source) = report.design_object(index, element) {
                return format!("object {source} · {kind}");
            }
            let native = format!("{kind} element {element}");
            let Some(location) = page.template.as_ref().and_then(|m| m.source(element)) else {
                return native;
            };
            match location.object {
                Some(n) => format!("object {n} · {native}"),
                None => format!("field {} · {native}", location.field),
            }
        };
        if let Some(quality) = report.quality.as_ref().and_then(|q| q.pages.get(index)) {
            for finding in &quality.findings {
                if let QualityFinding::Occluded(b) = finding {
                    let [left, top, right, bottom] = b.affected_dots;
                    show(page, format!("{} may not scan · {} changed dots in x [{left}, {right}), y [{top}, {bottom})",
                        origin(b.element, &b.symbology), b.changed_dots));
                }
            }
        }
        for finding in &page.findings {
            if let (Some(ElementKind::Barcode), Some(element), Some(visibility)) =
                (finding.kind, finding.element, finding.visibility)
            {
                match visibility {
                    Visibility::Outside => show(
                        page,
                        format!("{} is outside the paper", origin(element, "barcode")),
                    ),
                    Visibility::Partial => show(
                        page,
                        format!("{} is clipped and may not scan", origin(element, "barcode")),
                    ),
                    Visibility::Unknown => {}
                }
            }
        }
        if let Some(facts) = report.integrity.as_ref().and_then(|i| i.pages.get(index)) {
            for omitted in &facts.omissions {
                show(
                    page,
                    format!(
                        "{} is missing · source bytes [{}, {})",
                        omitted.symbology, omitted.bytes.start, omitted.bytes.end
                    ),
                );
            }
        }
    }
    eprintln!("Review all findings with `job {id} --report` before approving or cancelling.");
}

fn print_device_issues(issues: &[engine::protocol::LocatedIssue]) {
    if !issues.is_empty() {
        eprintln!(
            "{}",
            serde_json::json!({"status":"rejected","device_issues":issues})
        );
    }
}

fn main() {
    if let Err(error) = run() {
        if let Some(failure) = error.downcast_ref::<engine::protocol::DeviceFailure>() {
            print_device_issues(&failure.issues);
        }
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let paths = match cli.data_dir {
        Some(p) => AppPaths::new(p)?,
        None => AppPaths::discover()?,
    };
    let (request, wait) = match cli.command {
        Action::Serve => {
            // Legacy per-user startup entries used "serve". A launch agent
            // may not reactivate listeners after a user disabled the queue.
            let login = std::env::var_os("LABELIZE_PRINTER_HOME").is_some()
                && (std::env::var_os("INVOCATION_ID").is_some()
                    || std::env::var("XPC_SERVICE_NAME")
                        .is_ok_and(|s| s == "com.labelize.printer"));
            return serve(paths, !login);
        }
        Action::Run => return serve(paths, false),
        Action::Engine {
            activate,
            rollback,
            bundled,
        } => {
            let request = if bundled {
                Request::RestoreBundledEngine
            } else if rollback {
                Request::RollbackEngine
            } else if let Some(package_id) = activate {
                Request::ActivateEngine {
                    package_id,
                    expected_generation: None,
                }
            } else {
                Request::EngineStatus
            };
            let status = control::engine_request(&paths, &request)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            return Ok(());
        }
        Action::ExportTemplate {
            input,
            language,
            output,
            dpmm,
            review_id,
            accept_warnings,
            accept_missing_barcodes,
            accept_damaged_barcodes,
        } => {
            use approval::Consent;
            let bytes = document::read_input(&input)?;
            let review = engine::Client::new(&paths)?
                .prepare_template(&bytes, language, dpmm)?
                .select(&output, Some(&input))?;
            let needed = review.required_consent();
            eprintln!("Fixed content and available samples checked. Check each actual record from the original design. Background images in a standalone template cannot be verified.");
            for (label, part) in [
                ("Fixed layer", review.fixed()),
                ("Sample record", review.sample()),
            ] {
                if let Some(r) = part {
                    eprintln!(
                        "{label}: {} missing, {} damaged, {} warnings",
                        r.missing_barcodes(),
                        r.damaged_barcodes(),
                        r.quality.as_ref().map_or(0, |q| q.warnings)
                    );
                    for symbols in r.coverage.iter().flat_map(|c| &c.pages) {
                        for item in symbols
                            .iter()
                            .filter(|v| v.body != engine::protocol::BodyStatus::Intact)
                        {
                            eprintln!(
                                "  object {} · {} · {:?}",
                                item.source.object, item.source.kind, item.body
                            );
                        }
                    }
                    for (i, page) in r.pages.iter().enumerate() {
                        for entry in &page.findings {
                            eprintln!(
                                "  page {} · {} · {}",
                                page.number, entry.code, entry.message
                            );
                        }
                        if let Some(quality) = r.quality.as_ref().and_then(|q| q.pages.get(i)) {
                            use engine::protocol::QualityFinding::*;
                            for finding in &quality.findings {
                                let (element, reason) = match finding {
                                    QuietZone(v) => (v.element, "ink in the quiet zone"),
                                    QuietClipped(v) => {
                                        (v.element, "quiet zone extends beyond the paper")
                                    }
                                    Caption(v) => (v.element, "caption changed"),
                                    Occluded(v) => (v.element, "barcode may not scan"),
                                    Uncertain(v) => (v.element, "check barcode contrast"),
                                    Approximate {
                                        element, reason, ..
                                    } => (*element, reason.as_str()),
                                };
                                if let Some(object) = r.design_object(i, element) {
                                    eprintln!("  object {object} · {reason}");
                                } else {
                                    eprintln!("  page {} · {reason}", page.number);
                                }
                            }
                        }
                    }
                }
            }
            let given = match (
                accept_warnings,
                accept_missing_barcodes,
                accept_damaged_barcodes,
            ) {
                (true, false, false) => Consent::Warnings,
                (false, true, true) => Consent::MissingAndDamagedBarcodes,
                (false, true, false) => Consent::MissingBarcodes,
                (false, false, true) => Consent::DamagedBarcodes,
                (false, false, false) => Consent::NoWarnings,
                _ => bail!("Choose the specific barcode risk instead of general warnings"),
            };
            let review = if let Some(id) = review_id {
                anyhow::ensure!(
                    given == needed && needed != Consent::NoWarnings,
                    "Review the template and choose the matching risk decision"
                );
                review.resume(&paths, &id)?
            } else if needed != Consent::NoWarnings {
                let flag = match needed {
                    Consent::Warnings => "--accept-warnings",
                    Consent::MissingAndDamagedBarcodes => {
                        "--accept-missing-barcodes --accept-damaged-barcodes"
                    }
                    Consent::MissingBarcodes => "--accept-missing-barcodes",
                    Consent::DamagedBarcodes => "--accept-damaged-barcodes",
                    Consent::NoWarnings => bail!("The template review changed"),
                };
                let path = review.path().to_owned();
                let id = review.defer(&paths)?;
                bail!("Template was not saved. Review {} before repeating this command with --review-id {id} {flag}", path.display());
            } else {
                review
            };
            let id = review.review_id().to_string();
            review.save(&paths, &id, given)?;
            return Ok(());
        }
        Action::Preview { request, output } => {
            let request: document::PreviewRequest =
                serde_json::from_slice(&document::read_input(&request)?)?;
            engine::Client::new(&paths)?.scope(|| document::preview(&request, &output))?;
            return Ok(());
        }
        Action::Worker { id, attempt } => return worker(&paths, &id, &attempt),
        Action::BeginRaster { title, source } => {
            let job: JobRecord =
                ipc::request(&paths, Request::BeginRaster { title, source })?.decode()?;
            println!("{}", job.id);
            return Ok(());
        }
        Action::PrepareUpdate { token } => (Request::PrepareUpdate { token }, false),
        Action::CancelUpdate { token } => (Request::CancelUpdate { token }, false),
        Action::CommitUpdate { token } => (Request::CommitUpdate { token }, false),
        action @ (Action::History | Action::Refresh) => {
            let status =
                control::LocalSession::default().read(&paths, matches!(action, Action::Refresh))?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            return Ok(());
        }
        Action::Status => (Request::Status, false),
        Action::Submit {
            path,
            template_language,
            values,
            format,
            paper,
            declared_copies,
            wait,
            title,
        } => {
            let path = fs::canonicalize(path)?;
            let bytes = document::read_input(&path)?;
            let kind = engine::Client::new(&paths)?
                .scope(|| document::DocumentKind::detect(&path, &bytes))?;
            if let (Some(language), Some(record)) = (template_language, values) {
                anyhow::ensure!(
                    kind == document::DocumentKind::Design && !declared_copies,
                    "Template records require the original design"
                );
                let mut settings = Store::open(paths.clone())?.settings()?;
                if let Some(fmt) = format {
                    settings.format = fmt;
                }
                settings.job_policy.paper = if paper.as_deref() == Some("follow") {
                    engine::protocol::PaperMode::Follow
                } else {
                    engine::protocol::PaperMode::Fixed
                };
                let record = document::TemplateRecord {
                    language,
                    values: serde_json::from_slice(&engine::read_metadata(&record)?)?,
                };
                let submission =
                    DocumentSubmission::bind_design(&paths, &bytes, record, settings, title)?;
                let job = submission.send(&paths)?;
                return show_response(&paths, Response::success(job), wait);
            }
            if kind == document::DocumentKind::Zpl
                && format.is_none()
                && paper.is_none()
                && !declared_copies
            {
                (Request::SubmitZpl { path, title }, wait)
            } else {
                let mut settings = Store::open(paths.clone())?.settings()?;
                if let Some(format) = format {
                    settings.format = format;
                }
                if declared_copies {
                    anyhow::ensure!(
                        kind != document::DocumentKind::Design,
                        "Designs do not contain printer quantities"
                    );
                    settings.job_policy.declared_copies = true;
                }
                if let Some(paper) = paper {
                    anyhow::ensure!(
                        kind != document::DocumentKind::Design,
                        "Designs use their own paper size"
                    );
                    settings.job_policy.paper = if paper == "fixed" {
                        engine::protocol::PaperMode::Fixed
                    } else {
                        engine::protocol::PaperMode::Follow
                    };
                }
                (
                    Request::SubmitDocument {
                        engine: None,
                        path,
                        title,
                        language: kind,
                        settings,
                    },
                    wait,
                )
            }
        }
        Action::IngestRaster { manifest, wait } => (
            Request::SubmitRaster {
                manifest: fs::canonicalize(manifest)?,
            },
            wait,
        ),
        Action::AbortRaster { id, error } => (Request::AbortRaster { id, error }, false),
        Action::Resolve {
            id,
            revision,
            decision,
            allow_duplicate,
        } => {
            let decision = match decision.as_str() {
                "delivered" => Decision::ConfirmDelivered,
                "reissue" => {
                    anyhow::ensure!(
                        allow_duplicate,
                        "Reissuing can duplicate a delivery. Confirm with --allow-duplicate"
                    );
                    Decision::Reissue
                }
                "resume-original" => Decision::ResumeOriginal,
                "retry-current" => Decision::RetryCurrent,
                _ => unreachable!(),
            };
            (
                Request::Decide {
                    id,
                    revision,
                    decision,
                },
                false,
            )
        }
        Action::Held { offset } => (
            Request::Jobs {
                filter: JobFilter::Held,
                offset,
            },
            false,
        ),
        Action::Approve {
            id,
            revision,
            accept_missing_barcodes,
            accept_damaged_barcodes,
        } => {
            use labelize_printer_core::approval::Consent;
            let store = Store::open(paths.clone())?;
            let current = store.job(&id)?;
            anyhow::ensure!(
                current.lifecycle.revision == revision,
                "This job changed. Refresh its details"
            );
            if current.supports_report_confirmation() {
                let report = store.job_report(&id, revision)?;
                let required = report.required_consent();
                let consent = match (accept_missing_barcodes, accept_damaged_barcodes) {
                    (true, true) => Consent::MissingAndDamagedBarcodes,
                    (true, false) => Consent::MissingBarcodes,
                    (false, true) => Consent::DamagedBarcodes,
                    (false, false) => Consent::Warnings,
                };
                if consent != required {
                    review_hint(&id, &report);
                    println!("{}", serde_json::to_string_pretty(&report)?);
                    let flags = match required {
                        Consent::MissingAndDamagedBarcodes => {
                            "--accept-missing-barcodes --accept-damaged-barcodes"
                        }
                        Consent::MissingBarcodes => "--accept-missing-barcodes",
                        Consent::DamagedBarcodes => "--accept-damaged-barcodes",
                        _ => bail!(
                            "No matching barcode risk. Review this job without barcode overrides."
                        ),
                    };
                    bail!("Barcode risk. Check this report and explicitly accept the indicated risks with {flags}");
                }
                (
                    Request::DecideV2 {
                        id,
                        revision,
                        report_id: report.report_id,
                        consent,
                    },
                    false,
                )
            } else {
                bail!("This older job needs a new review. Use resolve {id} --revision {revision} --decision retry-current");
            }
        }
        Action::Cancel { id, revision } => (
            Request::Decide {
                id,
                revision,
                decision: Decision::Cancel,
            },
            false,
        ),
        Action::Job { id, report: false } => (Request::Job { id }, false),
        Action::Job { id, report: true } => {
            let store = Store::open(paths.clone())?;
            let job = store.job(&id)?;
            if let Some(problem) = &job.lifecycle.problem {
                let mut rejection = serde_json::to_value(problem)?;
                rejection["status"] = "rejected".into();
                rejection["version"] = 3.into();
                println!("{}", serde_json::to_string_pretty(&rejection)?);
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&store.job_report(&id, job.lifecycle.revision)?)?
                );
            }
            return Ok(());
        }
        Action::Retry { id, wait } => (Request::Retry { id }, wait),
        Action::TestPrint { wait } => (Request::TestPrint, wait),
        Action::Install => (Request::Install, false),
        Action::Uninstall => (Request::Uninstall, false),
        Action::Stop => (Request::Shutdown, false),
        Action::Watch => (Request::Watch, false),
        Action::Settings { file } => {
            if let Some(file) = file {
                let settings: Settings = serde_json::from_slice(&fs::read(file)?)?;
                control::save(&paths, settings)?;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&Store::open(paths.clone())?.settings()?)?
            );
            return Ok(());
        }
    };
    match &request {
        Request::Job { id } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&Store::open(paths.clone())?.job(id)?)?
            );
            return Ok(());
        }
        Request::Jobs { filter, offset } => {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &Store::open(paths.clone())?.list_jobs(*filter, *offset)?
                )?
            );
            return Ok(());
        }
        _ => {}
    }
    let needs_runner = matches!(
        request,
        Request::Install
            | Request::Uninstall
            | Request::SubmitDocument { .. }
            | Request::SubmitZpl { .. }
            | Request::Retry { .. }
            | Request::Decide { .. }
            | Request::DecideV2 { .. }
            | Request::TestPrint
    );
    if matches!(request, Request::Shutdown) {
        if let Some(reply) = ipc::stop_if_running(&paths)? {
            let value: serde_json::Value = reply.decode()?;
            println!("{}", serde_json::to_string_pretty(&value)?);
        }
        return Ok(());
    }
    if matches!(request, Request::Watch) {
        let startup = platform::startup_lock(&paths)?;
        fs2::FileExt::lock_exclusive(&startup)?;
        let mut stream = match interprocess::local_socket::Stream::connect(ipc::endpoint(&paths)?) {
            Ok(stream) => stream,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                // A fast local export may have finished and closed its pipe
                // before this client launched. Read history without waking it.
                let last = control::LocalSession::default().read(&paths, false)?;
                drop(startup);
                println!("{}", serde_json::to_string(&Response::success(last))?);
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        drop(startup);
        ipc::write_json(
            &mut stream,
            &AuthenticatedRequest {
                token: paths.token()?,
                request,
            },
        )?;
        let mut reader = BufReader::new(stream);
        loop {
            let response: Response = ipc::read_json(&mut reader)?;
            println!("{}", serde_json::to_string(&response)?);
            // A local runner ends the stream after its last snapshot. EOF
            // within a frame still fails the normal IPC size/format checks.
            if reader.fill_buf()?.is_empty() {
                return Ok(());
            }
        }
    }
    let response = if needs_runner {
        platform::request_work(&paths, request)?
    } else {
        ipc::request(&paths, request)?
    };
    show_response(&paths, response, wait)
}

fn show_response(paths: &AppPaths, response: Response, wait: bool) -> Result<()> {
    if wait {
        let job: JobRecord = response.decode()?;
        let result = control::wait_for_job(paths, &job.id)
            .inspect_err(|_| {
                // A failure to load a hint must never replace the actual job error.
                let Ok(store) = Store::open(paths.clone()) else {
                    return;
                };
                let Ok(current) = store.job(&job.id) else {
                    return;
                };
                if let Some(problem) = &current.lifecycle.problem {
                    print_device_issues(&problem.device_issues);
                }
                if current.state == JobState::Held
                    && current.lifecycle.hold == Some(HoldReason::Approval)
                {
                    if let Ok(report) = store.job_report(&job.id, current.lifecycle.revision) {
                        review_hint(&job.id, &report);
                    }
                }
            })
            .with_context(|| format!("Print job {}", job.id))?;
        println!("{}", serde_json::to_string(&result)?);
    } else {
        let data: serde_json::Value = response.decode()?;
        println!("{}", serde_json::to_string_pretty(&data)?);
    }
    Ok(())
}

/// The Windows driver sends jobs to exactly this RAW endpoint. A healthy
/// control socket alone says nothing about ownership of the print port.
#[cfg(any(windows, test))]
fn check_raw_listener(listener: Option<&TcpListener>, port: u16) -> Result<()> {
    let address = listener
        .context("RAW listener unavailable. Check the configured print port")?
        .local_addr()?;
    anyhow::ensure!(
        address == std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        "RAW listener is on a different print port"
    );
    Ok(())
}

#[test]
fn registration_requires_our_listener_on_the_configured_port() -> Result<()> {
    let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let ours = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let saved = busy.local_addr()?.port();
    assert!(check_raw_listener(None, saved).is_err());
    assert!(check_raw_listener(Some(&ours), saved).is_err());
    check_raw_listener(Some(&ours), ours.local_addr()?.port())
}

struct Service {
    paths: AppPaths,
    // "serve" is an explicit diagnostic listener. "run" is profile-driven.
    explicit: bool,
    printer: AtomicBool,
    raw_worker: AtomicBool,
    bundled_engine: Option<engine::protocol::Identity>,
    engine_status: Mutex<Option<engine::Status>>,
    raw_listening: AtomicBool,
    platform: Mutex<PlatformStatus>,
    adapter: Mutex<Option<Child>>,
    configuration: Mutex<()>,
    admission: Mutex<maintenance::Admission>,
    raw_listener: Mutex<Option<TcpListener>>,
}

fn serve(paths: AppPaths, explicit: bool) -> Result<()> {
    // A successful exit prevents login supervisors from restarting during installation.
    if maintenance::pending(&paths).exists() {
        return Ok(());
    }
    let owner = match DataOwner::acquire(&paths) {
        Ok(owner) => owner,
        Err(_) if ipc::request(&paths, Request::Status).is_ok() => return Ok(()),
        Err(e) => return Err(e),
    };
    // A helper may have acquired ownership or committed an update while
    // this process was starting.
    if maintenance::pending(&paths).exists() {
        return Ok(());
    }
    paths.ensure_token()?;
    let store = Store::open_owned(paths.clone(), &owner)?;
    store.recover()?;
    submission::recover_submissions(&store)?;
    let mut settings = store.settings()?;
    let diagnostics = platform::startup_diagnostics(&paths, &settings);
    let managed = settings.setup_complete && diagnostics.queue_installed;
    let listen = managed || (explicit && !settings.setup_complete);
    let raw_listener = if listen && (explicit || cfg!(windows)) {
        Some(bind_raw(&mut settings))
    } else {
        None
    };
    if listen && !settings.setup_complete {
        settings.ipp_port = available_port(settings.ipp_port, settings.raw_port)?;
        store.save_settings(&settings)?;
    }
    // Complete the one executable probe before accepting IPC or installer handoff.
    // Steady-state status reporting never starts child processes.
    let bundled_engine = engine::bundled_binary()
        .and_then(|p| engine::inspect(&p))
        .ok();
    let mut engine_cache = engine::StatusCache::default();
    let engine_status = engine_cache.status(&paths, bundled_engine.as_ref()).ok();
    let listener = ipc::listener(&paths)?;
    let service = Arc::new(Service {
        bundled_engine,
        engine_status: Mutex::new(engine_status),
        platform: Mutex::new(diagnostics),
        paths: paths.clone(),
        explicit,
        printer: AtomicBool::new(listen),
        raw_worker: AtomicBool::new(false),
        raw_listening: AtomicBool::new(false),
        adapter: Mutex::new(None),
        configuration: Mutex::new(()),
        admission: Mutex::new(maintenance::Admission::default()),
        raw_listener: Mutex::new(None),
    });
    let engine_service = service.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(1));
        let status = engine_cache
            .status(
                &engine_service.paths,
                engine_service.bundled_engine.as_ref(),
            )
            .ok();
        if status
            .as_ref()
            .is_none_or(|s| s.is_current(&engine_service.paths))
        {
            *engine_service.engine_status.lock().unwrap() = status;
        }
    });
    if listen {
        if let Err(error) = start_adapter(&service, &settings) {
            stop_adapter(&service);
            service
                .platform
                .lock()
                .unwrap()
                .notes
                .push(format!("IPP: {error:#}"));
        }
    }
    match raw_listener {
        Some(Ok(socket)) => enable_raw(&service, socket)?,
        Some(Err(error)) => {
            service
                .platform
                .lock()
                .unwrap()
                .notes
                .push(format!("RAW listener: {error:#}"));
            // The configured endpoint may be busy only during startup.
            start_raw_worker(&service);
        }
        None => {}
    }
    let scheduler_paths = paths.clone();
    thread::spawn(move || schedule(scheduler_paths));
    #[cfg(unix)]
    {
        let service = service.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_secs(5));
            if !service.printer.load(Ordering::SeqCst) {
                continue;
            }
            let mut gate = service.admission.lock().unwrap();
            if !gate.accepting() || !service.printer.load(Ordering::SeqCst) {
                continue;
            }
            let _configuration = service.configuration.lock().unwrap();
            // Inspect the child under the same gate as install and removal.
            // A concurrent repair may already have replaced it.
            // Initial setup and a failed spawn leave no child to reap.
            let stopped = service
                .adapter
                .lock()
                .unwrap()
                .as_mut()
                .is_none_or(|child| child.try_wait().is_ok_and(|s| s.is_some()));
            if stopped {
                let restart = || -> Result<()> {
                    let store = Store::open(service.paths.clone())?;
                    store.interrupt_ipp_receptions()?;
                    start_adapter(&service, &store.settings()?)
                };
                if let Err(error) = restart() {
                    // A process that timed out before publishing readiness
                    // must not suppress the next retry.
                    stop_adapter(&service);
                    eprintln!("IPP restart: {error:#}");
                }
            }
        });
    }
    let connections = Arc::new(AtomicUsize::new(0));
    eprintln!("Labelize Studio ready; data={}", paths.root.display());
    listener.set_nonblocking(interprocess::local_socket::ListenerNonblockingMode::Accept)?;
    let mut last_busy = Instant::now();
    let startup_lock = platform::startup_lock(&paths)?;
    loop {
        // Take the startup lock *before* the final nonblocking accept.
        // A control client may release it as soon as its connection is
        // queued, without waiting for a potentially slow engine change.
        let check_idle = !service.printer.load(Ordering::SeqCst)
            && connections.load(Ordering::SeqCst) == 0
            && last_busy.elapsed() >= Duration::from_millis(1200)
            && fs2::FileExt::try_lock_exclusive(&startup_lock).is_ok();
        let accepted = listener.accept();
        if check_idle {
            if accepted
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
            {
                let mut gate = service.admission.lock().unwrap();
                if gate.accepting() && gate.raw_connections == 0 && !store.has_active_jobs()? {
                    drop(listener);
                    drop(store);
                    drop(owner);
                    return Ok(());
                }
            }
            fs2::FileExt::unlock(&startup_lock)?;
            last_busy = Instant::now();
        }
        let connection = match accepted {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(e) => {
                eprintln!("IPC accept: {e}");
                continue;
            }
        };
        if connections.fetch_add(1, Ordering::SeqCst) >= 16 {
            connections.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let service = service.clone();
        let connections = connections.clone();
        thread::spawn(move || {
            let result = handle_connection(connection, &service);
            if let Err(error) = result {
                eprintln!("IPC: {error:#}");
            }
            connections.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

fn snapshot(service: &Service) -> Result<Snapshot> {
    let store = Store::open(service.paths.clone())?;
    let mut platform = service.platform.lock().unwrap().clone();
    platform.ipp_running = service
        .adapter
        .lock()
        .unwrap()
        .as_mut()
        .is_some_and(|c| c.try_wait().is_ok_and(|s| s.is_none()));
    let raw_listening = service.raw_listening.load(Ordering::SeqCst);
    let ipp_running = platform.ipp_running;
    platform.notes.retain(|note| {
        !(raw_listening && note.starts_with("RAW listener: ")
            || ipp_running && note.starts_with("IPP: "))
    });
    control::snapshot(
        &store,
        service.engine_status.lock().unwrap().clone(),
        platform,
        raw_listening,
    )
}

fn handle_connection(
    stream: interprocess::local_socket::Stream,
    service: &Arc<Service>,
) -> Result<()> {
    // On macOS accepted Unix sockets inherit O_NONBLOCK from the listener.
    // Only accept() should be nonblocking. Frames may arrive in fragments.
    stream.set_nonblocking(false)?;
    let mut reader = BufReader::new(stream);
    let envelope: AuthenticatedRequest = ipc::read_json(&mut reader)?;
    if envelope.token != service.paths.token()? {
        ipc::write_json(reader.get_mut(), &Response::error("Access denied"))?;
        return Ok(());
    }
    if matches!(envelope.request, Request::Watch) {
        loop {
            // Query the full active set before taking the final snapshot.
            // A job can be older than the most recent 100 display records.
            let finished = !service.printer.load(Ordering::SeqCst)
                && !Store::open(service.paths.clone())?.has_active_jobs()?;
            let response = Response::success(snapshot(service)?);
            ipc::write_json(reader.get_mut(), &response)?;
            if finished {
                return Ok(());
            }
            thread::sleep(Duration::from_secs(1));
        }
    }
    let shutdown = matches!(
        envelope.request,
        Request::Shutdown | Request::CommitUpdate { .. }
    );
    let response = match dispatch(envelope.request, service) {
        Ok(data) => Response::success(data),
        Err(error) => Response::error(format!("{error:#}")),
    };
    let written = ipc::write_json(reader.get_mut(), &response);
    // A disappearing client must not leave a committed service paused forever.
    if shutdown && response.ok {
        thread::spawn(|| {
            thread::sleep(Duration::from_millis(200));
            std::process::exit(0);
        });
    }
    written
}

fn dispatch(request: Request, service: &Arc<Service>) -> Result<serde_json::Value> {
    // Engine activation must never hold print admission while render leases drain.
    let engine_status = match &request {
        Request::EngineStatus => Some(engine::status_from_metadata(
            &service.paths,
            service.bundled_engine.as_ref(),
        )?),
        Request::ActivateEngine {
            package_id,
            expected_generation,
        } => Some(engine::activate_if_current(
            &service.paths,
            Some(package_id),
            *expected_generation,
        )?),
        Request::RollbackEngine => Some(engine::rollback(&service.paths)?),
        Request::RestoreBundledEngine => Some(engine::activate(&service.paths, None)?),
        _ => None,
    };
    if let Some(status) = engine_status {
        if status.is_current(&service.paths) {
            *service.engine_status.lock().unwrap() = Some(status.clone());
        }
        return Ok(serde_json::to_value(status)?);
    }
    // Serialize admission with update preparation, including imports before DB insertion.
    let mut admission = service.admission.lock().unwrap();
    if !matches!(
        &request,
        Request::Status
            | Request::RefreshPlatform
            | Request::Job { .. }
            | Request::JobReport { .. }
            | Request::Jobs { .. }
            | Request::Watch
            | Request::PrepareUpdate { .. }
            | Request::CancelUpdate { .. }
            | Request::CommitUpdate { .. }
            | Request::Shutdown
    ) {
        admission.require_accepting()?;
    }
    let store = Store::open(service.paths.clone())?.with_engine(
        service
            .engine_status
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.identity.clone()),
    );
    Ok(match request {
        Request::AcknowledgeNotices { through } => {
            store.acknowledge_notices(through)?;
            serde_json::Value::Null
        }
        Request::EngineStatus
        | Request::ActivateEngine { .. }
        | Request::RollbackEngine
        | Request::RestoreBundledEngine => {
            unreachable!()
        }
        Request::Status => serde_json::to_value(snapshot(service)?)?,
        Request::RefreshPlatform => {
            *service.platform.lock().unwrap() =
                platform::verified_diagnostics(&service.paths, &store.settings()?);
            serde_json::to_value(snapshot(service)?)?
        }
        Request::SaveSettings { settings } => {
            let _configuration = service.configuration.lock().unwrap();
            control::save_owned(&store, &settings)?;
            serde_json::to_value(settings)?
        }
        Request::SubmitZpl { path, title } => {
            serde_json::to_value(store.import_zpl(&path, &title, "local-zpl")?)?
        }
        Request::SubmitDocumentV5 { submission } => {
            serde_json::to_value(store.accept_v5(&submission)?)?
        }
        Request::SubmitDocumentV4 { submission } => {
            serde_json::to_value(store.accept_v4(&submission)?)?
        }
        Request::SubmitDocumentV3 { submission } => {
            serde_json::to_value(store.accept_v3(&submission)?)?
        }
        Request::SubmitDocumentV2 { submission } => {
            serde_json::to_value(store.accept_document(&submission)?)?
        }
        Request::SubmitDocument {
            path,
            title,
            language,
            settings,
            engine,
        } => serde_json::to_value(
            store.import_document_with_engine(&path, &title, language, settings, engine)?,
        )?,
        Request::SubmitRaster { manifest } => {
            serde_json::to_value(store.import_raster(&manifest)?)?
        }
        Request::BeginRaster { title, source } => {
            let _configuration = service.configuration.lock().unwrap();
            anyhow::ensure!(
                source.starts_with("ipp-") && source.len() <= 100,
                "Invalid IPP source ID"
            );
            serde_json::to_value(store.create(
                &title,
                &format!("ipp:{source}"),
                PrintJobInput::RasterPages { pages: Vec::new() },
                JobState::Receiving,
            )?)?
        }
        Request::AbortRaster { id, error } => {
            let job = store.job(&id)?;
            anyhow::ensure!(job.source.starts_with("ipp:"), "Not an IPP task");
            if job.state == JobState::Receiving {
                serde_json::to_value(store.transition(
                    &id,
                    JobState::Failed,
                    Some(error.chars().take(4000).collect()),
                )?)?
            } else {
                serde_json::to_value(job)?
            }
        }
        Request::Job { id } => serde_json::to_value(store.job(&id)?)?,
        Request::JobReport { id, revision } => {
            serde_json::to_value(store.job_report(&id, revision)?)?
        }
        Request::DecideV2 {
            id,
            revision,
            report_id,
            consent,
        } => serde_json::to_value(store.confirm_report(&id, revision, &report_id, consent)?)?,
        Request::Jobs { filter, offset } => serde_json::to_value(store.list_jobs(filter, offset)?)?,
        Request::Decide {
            id,
            revision,
            decision,
        } => serde_json::to_value(store.decide(&id, revision, decision)?)?,
        Request::Retry { id } => serde_json::to_value(store.retry(&id)?)?,
        Request::TestPrint => {
            let settings = store.settings()?;
            let width = (settings.width_mm * settings.dpmm as f64).round() as u32;
            let height = (settings.height_mm * settings.dpmm as f64).round() as u32;
            let data = format!("^XA^PW{width}^LL{height}^FO24,24^A0N,32,32^FDLabelize Printer^FS^FO24,80^A0N,22,22^FDZPL to PDF / PNG^FS^FO24,130^BY2^BCN,80,Y,N,N^FD1234567890^FS^XZ");
            let path = service.paths.root.join("incoming/test.zpl");
            atomic_write(&path, data.as_bytes())?;
            serde_json::to_value(store.import_zpl(&path, "Labelize test print", "test")?)?
        }
        Request::Install | Request::Uninstall => {
            let _configuration = service.configuration.lock().unwrap();
            let _maintenance = engine::installation_lock(&service.paths)?;
            maintenance::require_ready(&service.paths)?;
            anyhow::ensure!(
                !store.has_active_jobs()? && admission.raw_connections == 0,
                "Wait for active print jobs before changing printer registration"
            );
            if matches!(request, Request::Install) {
                install(service, &store)?;
            } else {
                uninstall(service, &store)?;
            }
            *service.platform.lock().unwrap() =
                platform::verified_diagnostics(&service.paths, &store.settings()?);
            serde_json::to_value(snapshot(service)?)?
        }
        Request::PrepareUpdate { token } => {
            // Drain a connection already in the TCP backlog before deciding idle.
            let mut listener = service.raw_listener.lock().unwrap();
            if let Some(socket) = listener.as_ref() {
                if let Ok((stream, _)) = socket.accept() {
                    admission.raw_connections += 1;
                    let service = service.clone();
                    thread::spawn(move || {
                        let engine = service
                            .engine_status
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|s| s.identity.clone());
                        if let Err(error) = spool_raw(stream, service.paths.clone(), engine) {
                            eprintln!("RAW reception: {error:#}");
                        }
                        service.admission.lock().unwrap().raw_connections -= 1;
                    });
                    bail!("A RAW connection arrived; wait for the print job before installing");
                }
            }
            admission.prepare(token, store.has_active_jobs()?)?;
            // Stop TCP acknowledgements for new jobs, not only application-level imports.
            listener.take();
            service.raw_listening.store(false, Ordering::SeqCst);
            serde_json::json!({ "prepared": true })
        }
        Request::CancelUpdate { token } => {
            admission.cancel(&token)?;
            serde_json::json!({ "cancelled": true })
        }
        Request::CommitUpdate { token } => {
            anyhow::ensure!(
                maintenance::pending(&service.paths).is_file(),
                "Missing durable update handoff"
            );
            admission.commit(&token)?;
            if let Some(mut adapter) = service.adapter.lock().unwrap().take() {
                let _ = adapter.kill();
                adapter.wait()?;
            }
            serde_json::json!({ "stopping": true })
        }
        Request::Shutdown => {
            let _configuration = service.configuration.lock().unwrap();
            anyhow::ensure!(
                !store.has_active_jobs()?,
                "Wait for active jobs before stopping the background service"
            );
            anyhow::ensure!(
                admission.raw_connections == 0,
                "Wait for RAW connections before stopping"
            );
            if admission.accepting() {
                let token = uuid_token();
                admission.prepare(token.clone(), false)?;
                admission.commit(&token)?;
            }
            if let Some(mut adapter) = service.adapter.lock().unwrap().take() {
                let _ = adapter.kill();
                let _ = adapter.wait();
            }
            serde_json::json!({ "stopping": true })
        }
        Request::Watch => unreachable!(),
    })
}

fn stop_adapter(service: &Service) {
    if let Some(mut child) = service.adapter.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn enable_raw(service: &Arc<Service>, socket: TcpListener) -> Result<()> {
    socket.set_nonblocking(true)?;
    *service.raw_listener.lock().unwrap() = Some(socket);
    service.raw_listening.store(true, Ordering::SeqCst);
    start_raw_worker(service);
    Ok(())
}

fn start_raw_worker(service: &Arc<Service>) {
    if !service.raw_worker.swap(true, Ordering::SeqCst) {
        let service = service.clone();
        thread::spawn(move || receive_raw(service));
    }
}

fn stop_listeners(service: &Service) {
    service.printer.store(false, Ordering::SeqCst);
    service.raw_listener.lock().unwrap().take();
    service.raw_listening.store(false, Ordering::SeqCst);
    stop_adapter(service);
}

fn install(service: &Arc<Service>, store: &Store) -> Result<()> {
    let mut settings = store.settings()?;
    let already_listening = service.printer.load(Ordering::SeqCst);
    let previous = platform::has_managed_queue(&settings)?;
    let mut registered = false;
    let mut login = false;
    let result = (|| -> Result<()> {
        if (cfg!(windows) || service.explicit) && service.raw_listener.lock().unwrap().is_none() {
            let socket = bind_raw(&mut settings)?;
            enable_raw(service, socket)?;
        }
        #[cfg(unix)]
        {
            if !settings.setup_complete && !already_listening {
                settings.ipp_port = available_port(settings.ipp_port, settings.raw_port)?;
            }
            start_adapter(service, &settings)?;
        }
        #[cfg(windows)]
        check_raw_listener(
            service.raw_listener.lock().unwrap().as_ref(),
            settings.raw_port,
        )?;
        platform::install_queue(&service.paths, &settings)?;
        registered = true;
        settings.setup_complete = true;
        if settings.autostart {
            login = true;
            platform::set_autostart(&service.paths, true)?;
        }
        store.save_settings(&settings)?;
        service.printer.store(true, Ordering::SeqCst);
        Ok(())
    })();
    if let Err(error) = result {
        // Never remove a pre-existing queue on a failed repair.
        if !already_listening {
            stop_listeners(service);
        }
        if !previous && registered {
            if login {
                platform::set_autostart(&service.paths, false)
                    .with_context(|| format!("Login rollback failed after {error:#}"))?;
            }
            platform::uninstall_queue(&service.paths, &settings)
                .with_context(|| format!("Queue rollback failed after {error:#}"))?;
        }
        return Err(error);
    }
    Ok(())
}

fn uninstall(service: &Service, store: &Store) -> Result<()> {
    let previous = store.settings()?;
    // The Windows uninstaller also calls this for workstations that
    // never enabled a printer. Do not touch a same-name foreign queue.
    if !previous.setup_complete {
        return Ok(());
    }
    let installed = platform::has_managed_queue(&previous)?;
    platform::uninstall_queue(&service.paths, &previous)?;
    let mut settings = previous.clone();
    settings.setup_complete = false;
    settings.autostart = false;
    let result = (|| -> Result<()> {
        if previous.autostart {
            platform::set_autostart(&service.paths, false)?;
        }
        store.save_settings(&settings)
    })();
    if let Err(error) = result {
        if installed {
            platform::install_queue(&service.paths, &previous)
                .with_context(|| format!("Queue restoration failed after {error:#}"))?;
        }
        if previous.autostart {
            platform::set_autostart(&service.paths, true)
                .with_context(|| format!("Login restoration failed after {error:#}"))?;
        }
        return Err(error);
    }
    stop_listeners(service);
    Ok(())
}

fn candidate_ports(preferred: u16) -> impl Iterator<Item = u16> {
    (preferred..=u16::MAX).take(100)
}

fn available_port(preferred: u16, excluded: u16) -> Result<u16> {
    for port in candidate_ports(preferred) {
        if port != excluded && TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return Ok(port);
        }
    }
    bail!("No available localhost port near {preferred}")
}

fn bind_raw(settings: &mut Settings) -> Result<TcpListener> {
    if settings.setup_complete {
        return Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, settings.raw_port))?);
    }
    for port in candidate_ports(settings.raw_port) {
        if port == settings.ipp_port {
            continue;
        }
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            settings.raw_port = port;
            return Ok(listener);
        }
    }
    bail!("Cannot bind a local RAW print port")
}

fn receive_raw(service: Arc<Service>) {
    loop {
        let mut admission = service.admission.lock().unwrap();
        if !service.printer.load(Ordering::SeqCst)
            || !admission.accepting()
            || admission.raw_connections >= 4
        {
            drop(admission);
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        let mut listener = service.raw_listener.lock().unwrap();
        if listener.is_none() {
            if let Ok(settings) = Store::open(service.paths.clone()).and_then(|s| s.settings()) {
                if let Ok(socket) = TcpListener::bind((Ipv4Addr::LOCALHOST, settings.raw_port)) {
                    if socket.set_nonblocking(true).is_ok() {
                        *listener = Some(socket);
                        service.raw_listening.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        if let Some(socket) = listener.as_ref() {
            match socket.accept() {
                Ok((stream, _)) => {
                    admission.raw_connections += 1;
                    let service = service.clone();
                    thread::spawn(move || {
                        let engine = service
                            .engine_status
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|s| s.identity.clone());
                        if let Err(error) = spool_raw(stream, service.paths.clone(), engine) {
                            eprintln!("RAW job: {error:#}");
                        }
                        service.admission.lock().unwrap().raw_connections -= 1;
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => (),
                Err(error) => eprintln!("RAW accept: {error}"),
            }
        }
        let retry_bind = listener.is_none();
        drop(listener);
        drop(admission);
        thread::sleep(if retry_bind {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(20)
        });
    }
}
fn uuid_token() -> String {
    uuid::Uuid::new_v4().to_string()
}

// A child exit can interrupt a timed recv on Unix. Retry EINTR only,
// preserving the original idle deadline until bytes actually arrive.
fn read_raw_chunk(stream: &mut TcpStream, buffer: &mut [u8]) -> std::io::Result<usize> {
    let deadline = Instant::now() + Duration::from_secs(RAW_IDLE_TIMEOUT_SECONDS);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(buffer) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

fn spool_raw(
    mut stream: TcpStream,
    paths: AppPaths,
    engine: Option<engine::protocol::Identity>,
) -> Result<()> {
    // macOS inherits O_NONBLOCK from the listener on accepted sockets.
    stream.set_nonblocking(false)?;
    let store = Store::open(paths.clone())?.with_engine(engine);
    let mut job = store.create(
        "Windows / RAW print",
        "raw-tcp",
        PrintJobInput::Zpl {
            file: "input.zpl".into(),
        },
        JobState::Receiving,
    )?;
    let result = (|| -> Result<()> {
        let path = paths.job_dir(&job.id)?.join("input.zpl");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        private_file(&path)?;
        let mut buffer = [0u8; 65536];
        let mut total = 0u64;
        loop {
            let count = read_raw_chunk(&mut stream, &mut buffer)
                .context("RAW reception interrupted or idle for 30 seconds")?;
            if count == 0 {
                break;
            }
            total += count as u64;
            anyhow::ensure!(total <= MAX_INPUT_BYTES, "RAW job exceeds 64 MiB");
            file.write_all(&buffer[..count])?;
        }
        anyhow::ensure!(total > 0, "Empty RAW connection");
        file.sync_all()?;
        paths::sync_parent(&path)?;
        job.transport_complete = true;
        job.state = JobState::Queued;
        store.put(&mut job)?;
        Ok(())
    })();
    if let Err(error) = result {
        store.transition(&job.id, JobState::Failed, Some(format!("{error:#}")))?;
        return Err(error);
    }
    Ok(())
}

fn schedule(paths: AppPaths) {
    loop {
        let result = (|| -> Result<()> {
            let store = Store::open(paths.clone())?;
            store.recover_workers()?;
            if let Some(mut job) = store.queued()? {
                store.claim(&mut job)?;
                if let Err(error) = process_job(&paths, &store, &job) {
                    let _guard = delivery::JobLock::acquire(&paths, &job.id)?;
                    store.attempt_failed(&job, format!("{error:#}"))?;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("Scheduler: {error:#}");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn process_job(paths: &AppPaths, store: &Store, job: &JobRecord) -> Result<()> {
    let dir = paths.job_dir(&job.id)?;
    let stderr = fs::File::create(dir.join("worker-error.log"))?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--data-dir")
        .arg(&paths.root)
        .args(["worker", &job.id, job.attempt()?])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(WORKER_TIMEOUT_SECONDS);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                if status.code() != Some(1) {
                    // A signal, panic or OS termination has the same recovery
                    // boundary as an interrupted parent. Normal render errors fail.
                    return store.recover_workers();
                }
                let mut log = String::new();
                fs::File::open(dir.join("worker-error.log"))?
                    .take(65536)
                    .read_to_string(&mut log)?;
                bail!("Render worker failed ({status}): {}", log.trim());
            }
            let guard = delivery::JobLock::acquire(paths, &job.id)?;
            let mut ready = store.job(&job.id)?;
            if ready.state != JobState::Processing {
                return Ok(());
            }
            anyhow::ensure!(ready.attempt()? == job.attempt()?, "Stale render worker");
            guard.commit(store, &mut ready)?;
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return store.recover_workers();
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn worker(paths: &AppPaths, id: &str, attempt: &str) -> Result<()> {
    let lock = delivery::JobLock::acquire(paths, id)?;
    let store = Store::open(paths.clone())?;
    let mut job = store.job(id)?;
    anyhow::ensure!(job.attempt()? == attempt, "Stale print attempt");
    match output::prepare(&store, &lock, &mut job) {
        Err(_) if job.state == JobState::Held => Ok(()),
        result => result,
    }
}

fn start_adapter(service: &Service, settings: &Settings) -> Result<()> {
    #[cfg(unix)]
    {
        let mut adapter = service.adapter.lock().unwrap();
        if let Some(mut old) = adapter.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        let executable = platform::sibling_binary("labelize-printer-ipp")?;
        anyhow::ensure!(
            executable.is_file(),
            "PAPPL adapter not found at {}",
            executable.display()
        );
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(service.paths.root.join("ipp.log"))?;
        let ready_file = service.paths.root.join("ipp-ready");
        if ready_file.exists() {
            fs::remove_file(&ready_file)?;
        }
        let child = Command::new(executable)
            .arg("--port")
            .arg(settings.ipp_port.to_string())
            .arg("--data-dir")
            .arg(&service.paths.root)
            .arg("--daemon")
            .arg(std::env::current_exe()?)
            .arg("--ready-file")
            .arg(&ready_file)
            .arg("--parent-pid")
            .arg(std::process::id().to_string())
            .arg("--width-mm")
            .arg(settings.width_mm.to_string())
            .arg("--height-mm")
            .arg(settings.height_mm.to_string())
            .arg("--dpmm")
            .arg(settings.dpmm.to_string())
            .stdout(log.try_clone()?)
            .stderr(log)
            .stdin(Stdio::null())
            .spawn()?;
        *adapter = Some(child);
        for _ in 0..50 {
            if adapter.as_mut().unwrap().try_wait()?.is_some() {
                bail!(
                    "PAPPL exited; see {}",
                    service.paths.root.join("ipp.log").display()
                );
            }
            if fs::read_to_string(&ready_file)
                .is_ok_and(|s| s.trim() == adapter.as_ref().unwrap().id().to_string())
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("PAPPL did not become ready");
    }
    #[cfg(windows)]
    {
        let _ = (service, settings);
        Ok(())
    }
}

#[test]
fn first_run_port_search_includes_the_last_port_without_wrapping() {
    assert_eq!(candidate_ports(9100).count(), 100);
    assert_eq!(candidate_ports(65534).collect::<Vec<_>>(), [65534, 65535]);
    assert_eq!(candidate_ports(65535).count(), 1);
}
