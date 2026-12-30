use super::*;
use gpui_component::ActiveTheme;
use labelize_printer_core::{
    approval::ReportRef,
    document::SourcePosition,
    engine::protocol::{JobReportV2, QualityFinding},
};

#[derive(Default)]
pub(super) struct JobView {
    selected: Option<String>,
    expanded: bool,
    scroll: ScrollHandle,
    excerpt: Option<ExcerptRequest>,
    diagnostic: Option<DiagnosticRequest>,
    serial: u64,
}

struct DiagnosticRequest {
    id: String,
    revision: u64,
    language: Language,
    detail: Option<Diagnostic>,
    _task: Task<()>,
}

struct Diagnostic {
    page: String,
    impact: Option<Impact>,
}

#[derive(Clone, Copy)]
struct Impact {
    quiet: [i64; 4],
    symbol: [i64; 4],
    occluded: bool,
    affected: [i64; 4],
}

struct ExcerptRequest {
    id: String,
    revision: u64,
    result: Option<Result<Excerpt, Text>>,
}

struct Excerpt {
    offset: usize,
    position: Option<SourcePosition>,
    lines: Vec<(usize, String)>,
}

// Both the generated subdirectory and the filename contain the job UUID.
// Show the configured export root when it really contains this file.
fn saved_output_label(file: &Path, output_dir: &Path) -> String {
    const LIMIT: usize = 36;
    if !output_dir.as_os_str().is_empty()
        && file.starts_with(output_dir)
        && file
            .file_name()
            .is_some_and(|name| name.to_string_lossy().chars().count() > LIMIT)
    {
        return path_label(output_dir, LIMIT);
    }
    path_label(file, LIMIT)
}

impl JobView {
    pub(super) fn select(&mut self, id: Option<String>) {
        self.selected = id;
        self.expanded = false;
        self.scroll.set_offset(Point::default());
        self.excerpt = None;
        self.diagnostic = None;
        self.serial += 1;
    }

    // Load only the selected report. A status refresh must not reopen the
    // database for the same job, or apply a late result to another revision.
    fn show_diagnostic(
        &mut self,
        job: Option<&JobRecord>,
        paths: &AppPaths,
        language: Language,
        cx: &mut Context<PrinterApp>,
    ) {
        let Some(job) = job.filter(|job| report_to_review(job).is_some()) else {
            self.diagnostic = None;
            return;
        };
        let revision = job.lifecycle.revision;
        if self
            .diagnostic
            .as_ref()
            .is_some_and(|r| r.id == job.id && r.revision == revision && r.language == language)
        {
            return;
        }
        let id = job.id.clone();
        let paths = paths.clone();
        let selected = job.clone();
        let work = cx.background_executor().spawn(async move {
            let report = verified_report(&paths, &selected)?;
            diagnostic(&report, language)
        });
        let active = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let detail = work.await;
            let _ = this.update(cx, |app, cx| {
                if let Some(req) = &mut app.job_view.diagnostic {
                    if req.id == active && req.revision == revision && req.language == language {
                        req.detail = detail;
                        cx.notify();
                    }
                }
            });
        });
        self.diagnostic = Some(DiagnosticRequest {
            id,
            revision,
            language,
            detail: None,
            _task: task,
        });
    }

    pub(super) fn reconcile(&mut self, snapshot: &Snapshot) {
        if self
            .selected
            .as_ref()
            .is_some_and(|id| !snapshot.jobs.iter().any(|j| &j.id == id))
        {
            self.select(None);
        }
        if self.excerpt.as_ref().is_some_and(|req| {
            !snapshot
                .jobs
                .iter()
                .any(|job| job.id == req.id && job.lifecycle.revision == req.revision)
        }) {
            self.excerpt = None;
        }
    }
}

// Source offsets belong to the submitted bytes. Do not fall back to a file
// with the same name or a later revision of a draft.
fn excerpt(bytes: &[u8], digest: &str, offset: usize) -> Option<Excerpt> {
    let (position, lines) = match captured_input(bytes, digest, offset)? {
        CapturedInput::Binary(hex) => (None, vec![(0, hex)]),
        CapturedInput::Text {
            position,
            before,
            after,
        } => {
            // A marker between CR and LF still belongs to one line break.
            let after = if before.ends_with('\r') {
                after.strip_prefix('\n').unwrap_or(after)
            } else {
                after
            };
            let normalize = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
            let prefix = normalize(before);
            let first = position.line.saturating_sub(prefix.matches('\n').count());
            let marked = format!("{prefix}▏{}", normalize(after));
            let lines = marked
                .split('\n')
                .enumerate()
                .filter_map(|(i, line)| {
                    let n = first + i;
                    (n.abs_diff(position.line) <= 2).then(|| (n, line.to_owned()))
                })
                .collect();
            (Some(position), lines)
        }
    };
    Some(Excerpt {
        offset,
        position,
        lines,
    })
}

fn report_to_review(job: &JobRecord) -> Option<&ReportRef> {
    job.lifecycle
        .report
        .as_ref()
        .filter(|r| r.summary.affected_pages > 0 || r.required_consent() != Consent::NoWarnings)
}

fn verified_report(paths: &AppPaths, job: &JobRecord) -> Option<JobReportV2> {
    let reference = job.lifecycle.report.as_ref()?;
    let report = labelize_printer_core::Store::open(paths.clone())
        .ok()?
        .job_report(&job.id, job.lifecycle.revision)
        .ok()?;
    (reference == &ReportRef::from(&report)).then_some(report)
}

fn first_issue(report: &JobReportV2) -> Option<usize> {
    let mut first = None;
    for (index, page) in report.pages.iter().enumerate() {
        let quality = report.quality.as_ref().and_then(|q| q.pages.get(index));
        if page.summary.outside_barcodes > 0
            || quality.is_some_and(|q| q.damaged_barcodes > 0)
            || report
                .integrity
                .as_ref()
                .and_then(|i| i.pages.get(index))
                .is_some_and(|p| !p.omissions.is_empty())
        {
            return Some(index);
        }
        if page.summary.affected_pages > 0 || quality.is_some_and(|q| !q.findings.is_empty()) {
            first.get_or_insert(index);
        }
    }
    first
}

fn diagnostic(report: &JobReportV2, language: Language) -> Option<Diagnostic> {
    let index = first_issue(report)?;
    let page = report.pages.get(index)?;
    let integrity = report.integrity.as_ref().and_then(|i| i.pages.get(index));
    let quality = report.quality.as_ref().and_then(|q| q.pages.get(index));
    let impact = quality.and_then(|q| {
        q.findings
            .iter()
            .filter_map(|f| match f {
                QualityFinding::Occluded(b) => Some((0, b)),
                QualityFinding::QuietZone(b)
                | QualityFinding::QuietClipped(b)
                | QualityFinding::Uncertain(b)
                | QualityFinding::Caption(b) => Some((1, b)),
                QualityFinding::Approximate { .. } => None,
            })
            .min_by_key(|(priority, _)| *priority)
            .map(|(priority, b)| Impact {
                occluded: priority == 0,
                quiet: b.quiet_dots,
                symbol: b.bounds_dots,
                affected: b.affected_dots,
            })
    });
    // Keep the master-detail view short. The full report and confirmation
    // dialog still enumerate every finding, page and copy.
    let text = language.page_report(report, page, integrity, quality);
    // The first four lines identify the page, copy, symbol and overlap.
    // The complete report retains dot coordinates and byte offsets.
    let lines = if impact.is_some_and(|area| area.occluded) {
        4
    } else {
        6
    };
    let page = text.lines().take(lines).collect::<Vec<_>>().join("\n");
    Some(Diagnostic { page, impact })
}

impl Impact {
    // Draw only geometry supplied by the verified report. This is a diagram
    // of changed dots, never an invented scannable barcode.
    fn diagram(self) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |area, _, window, _| {
                let [x, y, r, b] = self.quiet;
                let scale =
                    (area.size.width / (r - x) as f32).min(area.size.height / (b - y) as f32);
                let origin = area.center()
                    - point(scale * (r - x) as f32 * 0.5, scale * (b - y) as f32 * 0.5);
                let bounds = |[l, t, r, b]: [i64; 4]| {
                    Bounds::new(
                        origin + point(scale * (l - x) as f32, scale * (t - y) as f32),
                        size(
                            (scale * (r - l) as f32).max(px(1.)),
                            (scale * (b - t) as f32).max(px(1.)),
                        ),
                    )
                };
                window.paint_quad(fill(bounds(self.quiet), rgb(0xffffff)));
                window.paint_quad(outline(bounds(self.quiet), rgb(MUTED), BorderStyle::Dashed));
                window.paint_quad(fill(bounds(self.symbol), rgb(0xcbd5e1)));
                window.paint_quad(outline(bounds(self.symbol), rgb(MUTED), BorderStyle::Solid));
                window.paint_quad(fill(bounds(self.affected), rgb(0xfbbf24)));
                window.paint_quad(outline(
                    bounds(self.affected),
                    rgb(WARNING),
                    BorderStyle::Solid,
                ));
            },
        )
        .w(px(140.))
        .h(px(60.))
    }
}

fn load_excerpt(paths: &AppPaths, job: &JobRecord) -> Option<Excerpt> {
    let (digest, offset) = if let Some(problem) = &job.lifecycle.problem {
        (
            problem.input_sha256.clone(),
            problem.failure.bytes.as_ref()?.start,
        )
    } else {
        let report = verified_report(paths, job)?;
        let offset = first_issue(&report)
            .and_then(|page| crate::studio::review_offset(&report, page))
            .or_else(|| {
                (0..report.pages.len()).find_map(|page| crate::studio::review_offset(&report, page))
            })?;
        (report.input_sha256, offset)
    };
    let (path, _) = job.label_input(paths).ok()??;
    let bytes = labelize_printer_core::document::read_input(&path).ok()?;
    excerpt(&bytes, &digest, offset)
}

fn output_format(job: &JobRecord) -> &'static str {
    match job.settings.format {
        OutputFormat::Pdf => "PDF",
        OutputFormat::Png => "PNG",
        OutputFormat::Zpl => "ZPL",
    }
}

fn visible_jobs<'a>(jobs: &'a [JobRecord], query: &str) -> Vec<&'a JobRecord> {
    let query = query.trim().to_lowercase();
    jobs.iter()
        .filter(|job| {
            query.is_empty()
                || job.title.to_lowercase().contains(&query)
                || job.id.to_lowercase().contains(&query)
        })
        .collect()
}

impl PrinterApp {
    fn toggle_excerpt(&mut self, job: &JobRecord, cx: &mut Context<Self>) {
        self.job_view.selected = Some(job.id.clone());
        self.job_view.serial += 1;
        let serial = self.job_view.serial;
        if self
            .job_view
            .excerpt
            .take()
            .is_some_and(|req| req.id == job.id && req.revision == job.lifecycle.revision)
        {
            cx.notify();
            return;
        }
        self.job_view.excerpt = Some(ExcerptRequest {
            id: job.id.clone(),
            revision: job.lifecycle.revision,
            result: None,
        });
        let job = job.clone();
        let paths = self.paths.clone();
        let work = cx
            .background_executor()
            .spawn(async move { load_excerpt(&paths, &job).ok_or(Text::JobSnapshotUnavailable) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |s, cx| {
                if s.job_view.serial == serial {
                    if let Some(req) = &mut s.job_view.excerpt {
                        req.result = Some(result);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn excerpt_panel(&self, req: &ExcerptRequest, cx: &App) -> Div {
        let language = self.preferences.language;
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(ACCENT))
            .bg(rgb(0xffffff))
            .text_xs();
        match &req.result {
            None => panel = panel.child(Icon::new(IconName::LoaderCircle)),
            Some(Err(key)) => {
                panel = panel.child(div().text_color(rgb(ERROR)).child(self.text(*key)))
            }
            Some(Ok(proof)) => {
                let caption = match proof.position {
                    Some(pos) => language.format(
                        Text::JobLineColumn,
                        &[
                            ("line", &pos.line.to_string()),
                            ("column", &pos.column.to_string()),
                        ],
                    ),
                    None => language.format(
                        Text::JobSnapshotTitle,
                        &[("offset", &proof.offset.to_string())],
                    ),
                };
                panel = panel.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(PRIMARY))
                        .child(caption),
                );
                for (number, content) in &proof.lines {
                    panel = panel.child(
                        div()
                            .flex()
                            .min_w_0()
                            .p_1()
                            .gap_2()
                            .font_family(cx.theme().mono_font_family.clone())
                            .when(proof.position.is_some_and(|p| p.line == *number), |d| {
                                d.bg(rgb(0xfffbeb)).border_l_2().border_color(rgb(WARNING))
                            })
                            .when(*number != 0, |d| {
                                d.child(div().text_color(rgb(MUTED)).child(number.to_string()))
                            })
                            .child(div().min_w_0().flex_1().child(content.clone())),
                    );
                }
            }
        }
        panel
    }

    fn job_badge(&self, job: &JobRecord) -> Div {
        let (key, icon, fg, bg) = match job.state {
            JobState::Receiving => (Text::Receiving, IconName::ArrowDown, ACCENT, TINT),
            JobState::Queued => (Text::Queued, IconName::Loader, ACCENT, TINT),
            JobState::Processing => (Text::Processing, IconName::LoaderCircle, ACCENT, TINT),
            JobState::Committing => (Text::Committing, IconName::ArrowDown, ACCENT, TINT),
            JobState::Held => (
                match job.lifecycle.hold {
                    Some(HoldReason::Approval) => Text::AwaitingApproval,
                    Some(HoldReason::VerifyDelivery) => Text::VerifyDelivery,
                    _ => Text::JobPaused,
                },
                IconName::TriangleAlert,
                WARNING,
                0xfffbeb,
            ),
            JobState::Cancelled => (Text::JobCancelled, IconName::CircleX, MUTED, SUBTLE),
            JobState::Saved => (Text::Saved, IconName::CircleCheck, SUCCESS, 0xecfdf5),
            JobState::Failed => (Text::Failed, IconName::CircleX, ERROR, 0xfef2f2),
        };
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py(px(3.))
            .rounded(px(4.))
            .text_xs()
            .text_color(rgb(fg))
            .bg(rgb(bg))
            .child(Icon::new(icon).size(px(13.)))
            .child(self.text(key))
    }

    fn job_metadata(&self, job: &JobRecord) -> String {
        let source = if job.source == "test" {
            self.text(Text::TestSource)
        } else {
            match &job.input {
                PrintJobInput::Zpl { .. } => "ZPL",
                PrintJobInput::LabelFile {
                    language: DocumentKind::Design,
                    ..
                } => self.text(Text::DesignSource),
                PrintJobInput::LabelFile { language, .. } => language.name(),
                PrintJobInput::RasterPages { .. } => self.text(Text::SystemPrint),
            }
        };
        let mut text = source.to_string();
        if job.page_count > 0 {
            text.push_str(" · ");
            text.push_str(&self.preferences.language.page_count(job.page_count));
        }
        text
    }

    fn job_time(job: &JobRecord, detail: bool) -> String {
        chrono::DateTime::parse_from_rfc3339(&job.created_at)
            .map(|time| {
                let local = time.with_timezone(&chrono::Local);
                let format = if detail {
                    "%Y-%m-%d %H:%M:%S"
                } else if local.date_naive() == chrono::Local::now().date_naive() {
                    "%H:%M:%S"
                } else {
                    "%m-%d %H:%M:%S"
                };
                local.format(format).to_string()
            })
            .unwrap_or_else(|_| job.created_at.clone())
    }

    fn job_subtitle(&self, job: &JobRecord) -> String {
        if let Some(report) = report_to_review(job) {
            return self
                .preferences
                .language
                .report_summary(report)
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
        }
        if let Some(problem) = &job.lifecycle.problem {
            return self
                .preferences
                .language
                .job_problem(problem, job.lifecycle.template.is_some());
        }
        if let Some(error) = &job.error {
            return self.preferences.language.diagnostic(error);
        }
        if let Some(file) = job
            .output_files
            .first()
            .filter(|_| job.state == JobState::Saved)
        {
            return saved_output_label(file, &job.settings.output_dir);
        }
        self.job_metadata(job)
    }

    pub(super) fn jobs(&mut self, available: Pixels, short: bool, cx: &mut Context<Self>) -> Div {
        let jobs = self
            .snapshot
            .as_ref()
            .map_or(&[][..], |s| s.jobs.as_slice());
        let (filter, offset, total, held) = self
            .snapshot
            .as_ref()
            .map(|s| (s.job_filter, s.job_offset, s.job_total, s.held_count))
            .unwrap_or_default();
        let filtered = visible_jobs(jobs, &self.jobs_search.read(cx).value());
        let compact = available < px(820.);
        let list_width = (available * 0.4).clamp(px(338.), px(440.));
        let chosen = self.job_view.selected.as_deref();
        let selected = filtered
            .iter()
            .copied()
            .find(|j| Some(j.id.as_str()) == chosen)
            .or_else(|| {
                if compact {
                    None
                } else {
                    filtered.first().copied()
                }
            });
        self.job_view
            .show_diagnostic(selected, &self.paths, self.preferences.language, cx);
        let mut page = div().flex().flex_1().min_w_0().min_h_0();
        if compact {
            if let Some(job) = selected {
                return page.child(self.job_detail(job, available, true, short, cx));
            }
        }
        let mut filters = button_row().gap_1().items_center();
        for (kind, label) in [
            (JobFilter::All, Text::All),
            (JobFilter::Active, Text::InProgress),
            (JobFilter::Held, Text::HeldJobs),
            (JobFilter::Saved, Text::Saved),
            (JobFilter::Failed, Text::Failed),
        ] {
            let title = self.text(label);
            let label = if kind == JobFilter::Held {
                format!("{title} ({held})")
            } else if kind == filter && kind == JobFilter::All {
                format!("{title} ({total})")
            } else {
                title.to_string()
            };
            filters = filters.child(
                choice_button(("jobs-filter", kind as usize), kind == filter)
                    .debug_selector(move || format!("jobs-filter-{}", kind as usize))
                    .small()
                    .h(px(28.))
                    .compact()
                    .outline()
                    .label(label)
                    .disabled(self.busy() || !self.connected())
                    .on_click(cx.listener(move |s, _, _, cx| s.send(Work::Browse(kind, 0), cx))),
            );
        }
        let search = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .p_3()
            .gap_2()
            .bg(rgb(SURFACE))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.jobs_search)
                                .small()
                                .h(px(32.))
                                .text_size(px(13.))
                                .prefix(IconName::Search),
                        ),
                    )
                    .child(
                        Button::new("test-job")
                            .outline()
                            .h(px(32.))
                            .small()
                            .label(self.text(if self.activity == Some(Activity::Test) {
                                Text::Submitting
                            } else {
                                Text::TestZpl
                            }))
                            .disabled(self.busy() || !self.connected())
                            .on_click(cx.listener(|app, _, _, cx| app.send(Work::Test(None), cx))),
                    ),
            )
            .child(filters);
        let mut list = div().flex().flex_col().w_full().min_w_0();
        if filtered.is_empty() {
            list = list.child(div().p_4().text_color(rgb(MUTED)).child(self.text(
                if jobs.is_empty() && filter == JobFilter::All {
                    Text::NoJobs
                } else {
                    Text::NoMatchingJobs
                },
            )));
        }
        for (index, job) in filtered.iter().enumerate() {
            let id = job.id.clone();
            let active = selected.is_some_and(|j| j.id == id);
            let title = format!("{} → {}", job.title, output_format(job));
            let tip = match job.output_files.first() {
                Some(file) if job.state == JobState::Saved => {
                    format!("{title}\n{}", file.display())
                }
                _ => title.clone(),
            };
            list = list.child(
                div()
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || format!("job-row-{index}"))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .flex_shrink_0()
                    .p_3()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(rgb(0xf2f5ff)).relative().child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(2.))
                                .bg(rgb(ACCENT)),
                        )
                    })
                    .hover(|d| d.bg(rgb(TINT)))
                    .tooltip(move |w, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone())
                            .max_w(px(440.))
                            .build(w, cx)
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(branding::MONO)
                                    .child(title),
                            )
                            .child(self.job_badge(job)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .w_full()
                            .gap_2()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .child(self.job_subtitle(job)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(Self::job_time(job, false)),
                            ),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.job_view.select(Some(id.clone()));
                        cx.notify();
                    })),
            );
        }
        let mut left = div()
            .min_h_0()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .when(compact, |d| d.flex_1())
            .when(!compact, |d| {
                d.w(list_width)
                    .flex_shrink_0()
                    .border_r_1()
                    .border_color(rgb(BORDER))
            })
            .child(search)
            .child(scroll_area("jobs-scroll", &self.scroll, list));
        if total > jobs.len() {
            let end = offset + jobs.len();
            left = left.child(
                button_row()
                    .flex_shrink_0()
                    .p_2()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        Button::new("newer-jobs")
                            .small()
                            .icon(IconName::ChevronLeft)
                            .tooltip(self.text(Text::NewerJobs))
                            .disabled(offset == 0 || self.busy())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.send(Work::Browse(filter, offset.saturating_sub(100)), cx)
                            })),
                    )
                    .child(div().text_xs().child(self.preferences.language.format(
                        Text::JobPageRange,
                        &[
                            ("first", &(offset + 1).to_string()),
                            ("last", &end.to_string()),
                            ("total", &total.to_string()),
                        ],
                    )))
                    .child(
                        Button::new("older-jobs")
                            .small()
                            .icon(IconName::ChevronRight)
                            .tooltip(self.text(Text::OlderJobs))
                            .disabled(end >= total || self.busy())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.send(Work::Browse(filter, end), cx)
                            })),
                    ),
            );
        }
        page = page.child(left);
        if let Some(job) = selected {
            page = page.child(self.job_detail(job, available - list_width, false, short, cx));
        } else if !compact {
            page = page.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_6()
                    .text_color(rgb(MUTED))
                    .child(Icon::new(IconName::Inbox).size(px(32.)))
                    .child(self.text(if !jobs.is_empty() || filter != JobFilter::All {
                        Text::NoMatchingJobs
                    } else if self.queue_installed() {
                        Text::PrintFirstJob
                    } else {
                        Text::SetupFirstJob
                    })),
            );
        }
        page
    }

    fn job_summary(&self, job: &JobRecord, compact: bool, cx: &Context<Self>) -> Div {
        let id = job.id.clone();
        let output_dir = job
            .destination()
            .unwrap_or_else(|_| job.settings.output_dir.clone())
            .to_string_lossy()
            .into_owned();
        let mode = self.text(if job.settings.render_mode == RenderMode::Vector {
            Text::VectorMode
        } else {
            Text::RasterMode
        });
        let output = if matches!(job.input, PrintJobInput::RasterPages { .. })
            || job.settings.format == OutputFormat::Zpl
        {
            output_format(job).to_string()
        } else {
            let scale = job.settings.output_scale();
            let mut value = format!(
                "{} · {mode} · {} dpmm",
                output_format(job),
                job.settings.dpmm
            );
            if scale > 1 {
                value.push_str(&format!(" · {scale}×"));
            }
            value
        };
        let column = |label: Text, value: String| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w(px(120.))
                .text_xs()
                .child(div().text_color(rgb(MUTED)).child(self.text(label)))
                .child(div().font_family(branding::MONO).child(value))
        };
        let attention = report_to_review(job)
            .map(|r| r.required_consent())
            .filter(|c| c.high_risk());
        let heading = attention.map_or_else(
            || job.title.clone(),
            |c| self.text(review_labels(c).0).to_owned(),
        );
        let full_id = self
            .preferences
            .language
            .format(Text::JobId, &[("id", &job.id)]);
        let short_id = if job.id.chars().count() > 14 {
            format!("{}…", job.id.chars().take(8).collect::<String>())
        } else {
            job.id.clone()
        };
        let tip = full_id.clone();
        let mut row = card(true)
            .debug_selector(|| "job-summary".into())
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.job_badge(job))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .id("job-number")
                                .text_xs()
                                .font_family(branding::MONO)
                                .text_color(rgb(MUTED))
                                .child(
                                    self.preferences
                                        .language
                                        .format(Text::JobId, &[("id", &short_id)]),
                                )
                                .tooltip(move |w, cx| {
                                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx)
                                }),
                        )
                    })
                    .child(
                        Button::new("job-details")
                            .debug_selector(|| "job-details".into())
                            .small()
                            .ghost()
                            .label(self.text(Text::JobOptions))
                            .icon(if self.job_view.expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.job_view.selected = Some(id.clone());
                                s.job_view.expanded = !s.job_view.expanded;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(
                button_row()
                    .gap_4()
                    .child(if attention.is_some() {
                        column(Text::JobSourceName, job.title.clone())
                            .min_w(px(144.))
                            .max_w(px(220.))
                    } else {
                        column(Text::InputType, self.job_metadata(job))
                    })
                    .child(column(Text::OutputFormat, output).min_w(px(158.)))
                    .child(
                        column(Text::OutputFolder, path_label(&job.settings.output_dir, 32))
                            .flex_1()
                            .min_w(px(150.))
                            .id("output-path")
                            .tooltip(move |w, cx| {
                                gpui_component::tooltip::Tooltip::new(output_dir.clone())
                                    .max_w(px(480.))
                                    .build(w, cx)
                            }),
                    ),
            );
        if self.job_view.expanded {
            row = row.child(
                button_row()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .justify_between()
                    .child(Self::job_time(job, true))
                    .when(attention.is_some(), |d| d.child(self.job_metadata(job)))
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(full_id),
                    ),
            );
            if let Ok(destination) = job.destination() {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(destination.to_string_lossy().into_owned()),
                );
            }
            if let Some(intent) = &job.lifecycle.intent {
                row = row.child(div().text_xs().child(format!(
                    "{} · {}",
                    job.updated_at,
                    self.preferences.language.format(
                        Text::JobAttemptEvidence,
                        &[
                            ("attempt", &job.attempts.to_string()),
                            ("pages", &intent.page_count.to_string()),
                            ("count", &intent.file_count.to_string())
                        ]
                    )
                )));
                if job.state == JobState::Held {
                    let files = (0..intent.file_count.min(labelize_printer_core::MAX_PAGES))
                        .filter_map(|i| job.file_name(i).ok())
                        .collect::<Vec<_>>()
                        .join("\n");
                    row = row
                        .child(
                            div()
                                .text_xs()
                                .id("expected-files")
                                .max_h(px(160.))
                                .overflow_y_scroll()
                                .child(files),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(intent.receipt_sha256.clone()),
                        );
                }
            }
            for record in &job.lifecycle.decisions {
                let action = match record.decision {
                    Decision::Approve => record
                        .confirmation
                        .as_ref()
                        .map_or(Text::AcceptWarning, |c| review_labels(c.consent).1),
                    Decision::Cancel => Text::CancelJob,
                    Decision::RetryCurrent => Text::UseCurrentEngine,
                    Decision::ResumeOriginal => Text::ResumeOriginal,
                    Decision::ConfirmDelivered => Text::MarkDelivered,
                    Decision::Reissue => Text::ReissueJob,
                };
                row = row.child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "{} · {}",
                    record.at,
                    self.text(action)
                )));
            }
            for file in &job.output_files {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(file.to_string_lossy().into_owned()),
                );
            }
        }
        if let Some(problem) = &job.lifecycle.problem {
            let language = self.preferences.language;
            row = row.child(
                div()
                    .text_sm()
                    .text_color(rgb(ERROR))
                    .child(language.job_problem(problem, job.lifecycle.template.is_some())),
            );
        } else if let Some(error) = &job.error {
            row = row.child(
                div()
                    .text_sm()
                    .text_color(rgb(ERROR))
                    .child(self.preferences.language.diagnostic(error)),
            );
        }

        row
    }

    fn diagnostic_card(&self, job: &JobRecord, reference: &ReportRef, cx: &Context<Self>) -> Div {
        let consent = reference.required_consent();
        let color = if consent.high_risk() {
            ERROR
        } else if consent == Consent::Warnings {
            WARNING
        } else {
            ACCENT
        };
        let selected = job.clone();
        let finding = self
            .job_view
            .diagnostic
            .as_ref()
            .and_then(|r| r.detail.as_ref());
        let barcode_impact = finding.and_then(|detail| detail.impact);
        let mut diagnostic = card(true)
            .debug_selector(|| "job-diagnostic".into())
            .gap_2()
            .child(
                button_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .text_color(rgb(color))
                            .child(
                                Icon::new(if consent == Consent::NoWarnings {
                                    IconName::Info
                                } else {
                                    IconName::TriangleAlert
                                })
                                .size(px(16.)),
                            )
                            .child(section_title(self.text(if barcode_impact.is_some() {
                                Text::ScanRisk
                            } else {
                                Text::ReportDetails
                            }))),
                    )
                    .child(
                        Button::new("report-details")
                            .small()
                            .outline()
                            .label(self.text(Text::FullReport))
                            .tooltip(self.text(Text::ReportDetails))
                            .disabled(self.busy())
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.open_job_report(&selected, false, w, cx)
                            })),
                    ),
            )
            .child(
                div().text_xs().text_color(rgb(MUTED)).child(
                    self.preferences
                        .language
                        .report_summary(reference)
                        .replace('\n', "  ·  "),
                ),
            );
        if let Some(finding) = finding {
            diagnostic = diagnostic.child(div().h(px(1.)).bg(rgb(BORDER))).child(
                button_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.))
                            .text_xs()
                            .line_height(relative(1.45))
                            .child(finding.page.clone()),
                    )
                    .when_some(finding.impact, |d, impact| {
                        d.child(
                            div()
                                .debug_selector(|| "diagnostic-geometry".into())
                                .flex_shrink_0()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(SURFACE))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_1()
                                .child(impact.diagram())
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(WARNING))
                                        .child(self.text(Text::AffectedRegion)),
                                ),
                        )
                    }),
            );
            if barcode_impact.is_some_and(|area| area.occluded) {
                diagnostic = diagnostic.child(
                    div()
                        .debug_selector(|| "diagnostic-advice".into())
                        .text_xs()
                        .line_height(relative(1.45))
                        .text_color(rgb(PRIMARY))
                        .child(self.text(Text::OverlapSuggestion)),
                );
            }
        }
        diagnostic
    }

    fn held_controls(
        &self,
        job: &JobRecord,
        can_inspect: bool,
        mut controls: Div,
        cx: &Context<Self>,
    ) -> (Div, Div) {
        let mut row = div().flex().flex_col().gap_2().min_w_0();
        let key = job.lifecycle.hold;
        let actions = match key {
            Some(HoldReason::Dependency) => Some([
                (Decision::ResumeOriginal, Text::ResumeOriginal),
                (Decision::RetryCurrent, Text::UseCurrentEngine),
            ]),
            Some(HoldReason::VerifyDelivery) => Some([
                (Decision::ConfirmDelivered, Text::MarkDelivered),
                (Decision::Reissue, Text::ReissueJob),
            ]),
            _ => None,
        };
        if matches!(key, Some(HoldReason::Approval | HoldReason::Dependency)) {
            let cancel = job.clone();
            controls = controls.child(
                Button::new("cancel-job")
                    .ghost()
                    .h(px(32.))
                    .debug_selector(|| "job-cancel-job".into())
                    .small()
                    .compact()
                    .label(self.text(Text::CancelJob))
                    .disabled(self.busy())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.confirm_job(&cancel, Decision::Cancel, w, cx)
                    })),
            );
        }
        if let Some(actions) = actions {
            if key == Some(HoldReason::VerifyDelivery) {
                row = row.child(
                    div()
                        .text_sm()
                        .child(self.text(Text::MissingDeliveryEvidence)),
                );
            }
            if let Some(engine) = &job.engine {
                row = row.child(div().text_xs().child(engine.package_id()));
            }
            let parent = job.settings.output_dir.clone();
            controls = controls.child(
                Button::new("inspect-destination")
                    .small()
                    .label(self.text(Text::OpenFolder))
                    .on_click(cx.listener(move |s, _, _, cx| s.open_path(&parent, cx))),
            );
            for (index, (decision, label)) in actions.into_iter().enumerate() {
                if decision == Decision::ResumeOriginal && job.needs_fresh_review() {
                    continue;
                }
                let held = job.clone();
                controls = controls.child(
                    Button::new(("resolve", index))
                        .small()
                        .label(self.text(label))
                        .disabled(self.busy())
                        .on_click(cx.listener(move |s, _, window, cx| {
                            s.confirm_job(&held, decision, window, cx)
                        })),
                );
            }
        }
        if key == Some(HoldReason::Approval) {
            if !job.lifecycle.warnings.is_empty() {
                row = row.child(
                    div().text_xs().text_color(rgb(0x734103)).child(
                        self.preferences
                            .language
                            .print_warnings(&job.lifecycle.warnings),
                    ),
                );
            }
            let (label, action) = if job.needs_fresh_review() {
                row = row.child(div().text_xs().child(self.text(Text::LegacyReview)));
                (Text::UseCurrentEngine, Decision::RetryCurrent)
            } else {
                (
                    job.lifecycle
                        .report
                        .as_ref()
                        .map_or(Text::AcceptWarning, |r| {
                            review_labels(r.required_consent()).1
                        }),
                    Decision::Approve,
                )
            };
            let preview = job.clone();
            let approve = job.clone();
            controls = controls
                .child(
                    Button::new("accept-approximation")
                        .debug_selector(|| "job-accept-approximation".into())
                        .outline()
                        .h(px(32.))
                        .icon(IconName::TriangleAlert)
                        .text_color(rgb(WARNING))
                        .small()
                        .compact()
                        .label(self.text(label))
                        .disabled(self.busy())
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.confirm_job(&approve, action, w, cx)),
                        ),
                )
                .child(div().flex_1())
                .child(
                    Button::new("preview-held")
                        .debug_selector(|| "preview-held".into())
                        .outline()
                        .h(px(32.))
                        .icon(IconName::Eye)
                        .when(!can_inspect, |b| b.primary())
                        .small()
                        .compact()
                        .label(self.text(Text::Preview))
                        .tooltip(self.text(Text::RefreshJobPreview))
                        .disabled(self.busy())
                        .on_click(
                            cx.listener(move |s, _, _, cx| s.preview_held_job(preview.clone(), cx)),
                        ),
                );
        }
        (row, controls)
    }

    fn job_controls(
        &self,
        job: &JobRecord,
        can_inspect: bool,
        inspecting: bool,
        cx: &Context<Self>,
    ) -> (Div, Div) {
        let mut controls = button_row().items_center().justify_end();
        let mut row = div().flex().flex_col().gap_2().min_w_0();
        if let Some(file) = job
            .output_files
            .first()
            .filter(|_| job.state == JobState::Saved)
        {
            let file = file.clone();
            if let Some(folder) = file.parent().map(Path::to_path_buf) {
                controls = controls.child(
                    Button::new("folder")
                        .small()
                        .label(self.text(Text::OpenFolder))
                        .on_click(cx.listener(move |app, _, _, cx| app.open_path(&folder, cx))),
                );
            }
            controls = controls.child(
                Button::new("open")
                    .debug_selector(|| "job-open".into())
                    .primary()
                    .icon(IconName::ExternalLink)
                    .small()
                    .label(if job.output_files.len() > 1 {
                        self.text(Text::OpenFirstPage)
                    } else {
                        self.text(Text::OpenFile)
                    })
                    .on_click(cx.listener(move |app, _, _, cx| app.open_path(&file, cx))),
            );
        }
        if job.state == JobState::Held {
            (row, controls) = self.held_controls(job, can_inspect, controls, cx);
        }
        if job.state == JobState::Failed && job.transport_complete {
            let id = job.id.clone();
            controls = controls.child(
                Button::new("retry")
                    .debug_selector(|| "job-retry".into())
                    .primary()
                    .small()
                    .label(self.text(Text::Retry))
                    .disabled(self.busy() || !self.connected())
                    .on_click(
                        cx.listener(move |app, _, _, cx| app.send(Work::Retry(id.clone()), cx)),
                    ),
            );
        }

        if can_inspect {
            let original = job.clone();
            controls = controls.child(
                Button::new("inspect-job-snapshot")
                    .h(px(32.))
                    .debug_selector(|| "inspect-job-snapshot".into())
                    .small()
                    .compact()
                    .icon(IconName::SquareTerminal)
                    .when(job.state == JobState::Held, |b| b.primary())
                    .selected(inspecting)
                    .label(self.text(Text::JobSourceSnapshot))
                    .on_click(cx.listener(move |s, _, _, cx| s.toggle_excerpt(&original, cx))),
            );
        }
        if job.state != JobState::Saved && job.state != JobState::Cancelled {
            row = row.child(
                card(true)
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(Icon::new(Glyph::Locked).size(px(16.)))
                    .child(div().flex_1().child(self.text(Text::JobOutputPending)))
                    .child(
                        Button::new("pending-result")
                            .small()
                            .ghost()
                            .icon(IconName::ExternalLink)
                            .label(self.text(Text::OpenResult))
                            .disabled(true),
                    ),
            );
        }
        (row, controls)
    }

    fn job_detail(
        &self,
        job: &JobRecord,
        available: Pixels,
        compact: bool,
        short: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        // Resolve the column once so a long translated finding cannot change
        // the width of its neighbours while the report loads.
        let width = available.min(px(732.));
        let inset = px(if compact { 12. } else { 16. });
        let card_width = (width - inset * 2.).max(px(0.));
        let mut details = div()
            .w(width)
            .p(inset)
            .flex()
            .flex_col()
            .gap_3()
            .child(self.job_summary(job, compact, cx).w(card_width));
        let scope = match &job.input {
            PrintJobInput::RasterPages { .. } => Some(Text::RasterCoverage),
            _ if job.requires_design_coverage()
                && job
                    .lifecycle
                    .report
                    .as_ref()
                    .is_some_and(|r| r.version == 5) =>
            {
                Some(Text::SourceCoverage)
            }
            _ if job
                .lifecycle
                .report
                .as_ref()
                .is_some_and(|r| r.version == 4) =>
            {
                Some(Text::NativeCoverage)
            }
            _ => None,
        };
        if let Some(text) = scope {
            details = details.child(
                div()
                    .w(card_width)
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(self.text(text)),
            );
        }
        let report = report_to_review(job);
        let can_inspect = job
            .lifecycle
            .problem
            .as_ref()
            .is_some_and(|p| p.failure.bytes.is_some())
            || report.is_some();
        if let Some(reference) = report {
            details = details.child(self.diagnostic_card(job, reference, cx).w(card_width));
        }
        let request = self
            .job_view
            .excerpt
            .as_ref()
            .filter(|r| r.id == job.id && r.revision == job.lifecycle.revision);
        if let Some(req) = request {
            details = details.child(self.excerpt_panel(req, cx));
        }
        let (extra, controls) = self.job_controls(job, can_inspect, request.is_some(), cx);
        let mut panel = div()
            .flex_1()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .when(compact, |d| {
                d.child(
                    div().flex().p_1().flex_shrink_0().child(
                        Button::new("back-to-jobs")
                            .debug_selector(|| "back-to-jobs".into())
                            .small()
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label(self.text(Text::BackToJobs))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.job_view.select(None);
                                cx.notify();
                            })),
                    ),
                )
            });
        let details = details.child(extra);
        if short {
            panel = panel.child(scroll_area(
                "job-detail-scroll",
                &self.job_view.scroll,
                details.child(controls),
            ));
        } else {
            panel = panel
                .child(scroll_area(
                    "job-detail-scroll",
                    &self.job_view.scroll,
                    details,
                ))
                .child(
                    div()
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(0xffffff))
                        .flex_shrink_0()
                        .p_3()
                        .child(controls),
                );
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::{
        diagnostic, excerpt, visible_jobs, AppPaths, DocumentKind, ExcerptRequest, JobFilter,
        JobReportV2, Language, Settings, SourcePosition, Work,
    };
    use crate::ui::tests::Fixture;
    use gpui::TestAppContext;
    use std::sync::{atomic::AtomicBool, Arc};

    const OVERLAPPING_EPL: &[u8] =
        b"N\nq816\nQ1216,24\nB60,60,0,1,2,4,40,N,\"ABC123\"\nLO80,60,20,20\nP1\n";

    #[test]
    fn exported_files_with_long_ids_show_their_destination_in_the_list() {
        use std::path::Path;
        let folder = Path::new("工作").join("本地导出");
        let base = "20261230-150647_12345678-1234-1234-1234-123456789012";
        let output = folder.join(base).join(format!("{base}.pdf"));
        assert_eq!(
            super::saved_output_label(&output, &folder),
            folder.to_string_lossy()
        );
        let short = folder.join("1234.pdf");
        assert_eq!(
            super::saved_output_label(&short, &folder),
            short.to_string_lossy()
        );
        let leaf = Path::new(output.file_name().unwrap());
        assert!(super::saved_output_label(leaf, &folder).ends_with(".pdf"));
        assert!(super::saved_output_label(&output, Path::new("different")).ends_with(".pdf"));
    }

    #[test]
    fn snapshot_numbers_unicode_and_binary_offsets_are_verified() {
        let text = "A\r\n二\rB\n运单😀 C\rD\r\nE\nF";
        let bytes = text.as_bytes();
        let digest = JobReportV2::input_digest(bytes);
        let offset = text.find('😀').unwrap();
        let view = excerpt(bytes, &digest, offset).unwrap();
        assert_eq!(view.position, Some(SourcePosition { line: 4, column: 3 }));
        assert_eq!(
            view.lines,
            [
                (2, "二".to_owned()),
                (3, "B".into()),
                (4, "运单▏😀 C".into()),
                (5, "D".into()),
                (6, "E".into())
            ]
        );
        assert_eq!(
            excerpt(bytes, &digest, 2).unwrap().lines[1],
            (2, "▏二".into())
        );
        assert!(excerpt(b"new source", &digest, 0).is_none());
        assert!(excerpt(bytes, &digest, bytes.len() + 1).is_none());
        let binary = b"\x02L\rBUG\xff";
        let view = excerpt(binary, &JobReportV2::input_digest(binary), 6).unwrap();
        assert!(view.position.is_none());
        assert_eq!(view.lines[0].1, "02 4C 0D 42 55 47 ▏ FF");
    }

    #[test]
    fn diagnostic_geometry_and_text_come_from_the_engine_report() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = AppPaths::new(dir.path().into())?;
        let data = OVERLAPPING_EPL.to_vec();
        let rendered = crate::studio_worker::preview(
            &paths,
            data.clone(),
            DocumentKind::Epl,
            Settings::default(),
            None,
            Arc::new(AtomicBool::new(false)),
        )?;
        let report = rendered.analysis.as_ref().unwrap();
        for &lang in Language::ALL {
            let detail = diagnostic(report, lang).unwrap();
            assert!(detail.page.contains("Code 128"));
            assert!(!detail.page.contains("ABC123") && !detail.page.contains("%{"));
            assert!(detail.impact.unwrap().occluded);
            assert_eq!(detail.impact.unwrap().affected, [80, 60, 100, 80]);
        }
        let offset = crate::studio::review_offset(report, 0).unwrap();
        let original = excerpt(&data, &report.input_sha256, offset).unwrap();
        assert_eq!(
            original.position,
            Some(SourcePosition { line: 4, column: 1 })
        );
        Ok(())
    }

    #[gpui::test]
    fn default_window_keeps_risk_actions_together_in_both_languages(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let mut f = Fixture::new(cx);
        let paths = AppPaths::new(f.dir.path().into()).unwrap();
        let rendered = crate::studio_worker::preview(
            &paths,
            OVERLAPPING_EPL.to_vec(),
            DocumentKind::Epl,
            Settings::default(),
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let report = super::ReportRef::from(rendered.analysis.as_ref().unwrap());
        f.cx.simulate_resize(size(px(1280.), px(786.)));
        for &language in Language::ALL {
            f.cx.update(|_, cx| {
                f.app.update(cx, |s, cx| {
                    s.preferences.language = language;
                    let held = &mut s.snapshot.as_mut().unwrap().jobs[0];
                    held.title = "barcode-check.epl".into();
                    held.settings.output_dir = paths
                        .root
                        .join("native-comparison")
                        .join("NativeTrial")
                        .join("本地导出");
                    held.lifecycle.report = Some(report.clone());
                    cx.notify();
                })
            });
            f.cx.run_until_parked();
            f.click("nav-2");
            // The fixture uses no on-disk job store. Deliver the actual
            // engine diagnostic after the first paint, as the worker does.
            f.cx.update(|_, cx| {
                f.app.update(cx, |s, cx| {
                    let req = s.job_view.diagnostic.as_mut().unwrap();
                    req.detail = diagnostic(rendered.analysis.as_ref().unwrap(), language);
                    cx.notify();
                })
            });
            f.cx.run_until_parked();
            let summary = f.cx.debug_bounds("job-summary").unwrap();
            let risk = f.cx.debug_bounds("job-diagnostic").unwrap();
            let geometry = f.cx.debug_bounds("diagnostic-geometry").unwrap();
            let advice = f.cx.debug_bounds("diagnostic-advice").unwrap();
            assert_eq!(summary.size.width, risk.size.width);
            assert!(geometry.bottom() < advice.top() && advice.bottom() <= risk.bottom());
            assert!(summary.size.height < px(120.), "{summary:?}");
            let buttons = [
                "job-cancel-job",
                "job-accept-approximation",
                "preview-held",
                "inspect-job-snapshot",
            ]
            .map(|name| f.cx.debug_bounds(name).unwrap());
            for pair in buttons.windows(2) {
                assert_eq!(pair[0].top(), pair[1].top(), "{buttons:?}");
                assert!(
                    pair[0].right() < pair[1].left() && pair[1].right() <= px(1280.),
                    "{buttons:?}"
                );
            }
            f.click("nav-0");
        }
    }

    #[gpui::test]
    fn selection_filters_and_stale_job_revisions_do_not_mix(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        f.click("nav-2");
        assert!(f.cx.debug_bounds("job-accept-approximation").is_some());
        assert!(f.cx.debug_bounds("job-open").is_none());
        f.click("job-details");
        f.cx.update(|_, cx| {
            f.app.update(cx, |s, _| {
                assert_eq!(s.job_view.selected.as_deref(), Some("fixture-held"));
                let snapshot = s.snapshot.as_mut().unwrap();
                let held = &mut snapshot.jobs[0];
                s.job_view.excerpt = Some(ExcerptRequest {
                    id: held.id.clone(),
                    revision: held.lifecycle.revision,
                    result: None,
                });
                held.lifecycle.revision += 1;
                s.job_view.reconcile(snapshot);
                assert!(s.job_view.excerpt.is_none());
                assert_eq!(visible_jobs(&snapshot.jobs, "  SHIP ").len(), 1);
                assert_eq!(visible_jobs(&snapshot.jobs, "运单")[0].id, "fixture-held");
                assert!(visible_jobs(&snapshot.jobs, "absent").is_empty());
            })
        });
        f.click("job-row-1");
        assert!(f.cx.debug_bounds("job-open").is_some());
        f.cx.update(|_, cx| {
            let view = &f.app.read(cx).job_view;
            assert_eq!(view.selected.as_deref(), Some("fixture-saved"));
            assert!(!view.expanded);
        });
        f.click("jobs-filter-4");
        assert!(matches!(
            f.commands.try_recv(),
            Ok(Work::Browse(JobFilter::Held, 0))
        ));
    }
}
