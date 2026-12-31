use super::*;

use labelize_printer_core::engine::{
    protocol::{DeviceCapabilities, DeviceQuery},
    Client, DeviceCache,
};

#[derive(Default)]
pub(super) struct DeviceHints {
    cache: Arc<DeviceCache>,
    lookup: Lookup<Arc<DeviceCapabilities>>,
    task: Option<Task<()>>,
}

const BACKOFF: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1500),
    Duration::from_secs(4),
];

#[derive(Default)]
enum State<T> {
    #[default]
    Idle,
    Pending,
    Ready(T),
    Unsupported,
    Waiting(Instant),
    Failed,
    Invalid,
}

/// Owned by a single tab. The engine cache is replaced on engine activation.
/// The ticket also distinguishes A -> B -> A changes within the same engine.
struct Lookup<T> {
    query: Option<DeviceQuery>,
    ticket: u64,
    failures: usize,
    state: State<T>,
}

impl<T> Default for Lookup<T> {
    fn default() -> Self {
        Self {
            query: None,
            ticket: 0,
            failures: 0,
            state: State::Idle,
        }
    }
}

impl<T> Lookup<T> {
    fn start(&mut self, query: DeviceQuery, now: Instant) -> Option<u64> {
        if self.query != Some(query) {
            self.query = Some(query);
            self.failures = 0;
        } else {
            match self.state {
                State::Idle => {}
                State::Waiting(next) if now >= next => {}
                _ => return None,
            }
        }
        self.ticket = self.ticket.wrapping_add(1);
        self.state = State::Pending;
        Some(self.ticket)
    }

    fn finish(&mut self, ticket: u64, now: Instant, result: Result<Option<T>>) {
        if ticket != self.ticket || !matches!(self.state, State::Pending) {
            return;
        }
        self.state = match result {
            Ok(Some(data)) => State::Ready(data),
            Ok(None) => State::Unsupported,
            Err(e) if DeviceCache::invalid_reply(&e) => State::Invalid,
            Err(_) => {
                let delay = BACKOFF.get(self.failures);
                self.failures += 1;
                delay.map_or(State::Failed, |d| State::Waiting(now + *d))
            }
        };
    }

    fn retry(&mut self) {
        if matches!(self.state, State::Failed | State::Invalid) {
            self.failures = 0;
            self.state = State::Idle;
        }
    }
}

impl Studio {
    fn device_query(&self) -> Option<DeviceQuery> {
        let doc = self.design.as_ref()?;
        Some(DeviceQuery {
            language: self.template_language.document_kind(),
            dpmm: self.options.dpmm,
            page_height: labelize_printer_core::design::canvas_extent(
                doc.height_mm,
                self.options.dpmm,
            ),
        })
    }

    pub(super) fn device_hints(&self) -> Option<&DeviceCapabilities> {
        match &self.hints.lookup.state {
            State::Ready(data) if self.device_query() == self.hints.lookup.query => Some(data),
            _ => None,
        }
    }

    /// The regular workbench tick also drives the retry clock. No per-keystroke
    /// requests or timer tasks survive tab closure.
    pub(super) fn refresh_device_hints(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.device_query() else {
            if self.hints.lookup.query.is_some() {
                self.hints = DeviceHints::default();
            }
            return;
        };
        let lookup = &mut self.hints.lookup;
        let debounce = lookup.query != Some(query);
        let Some(ticket) = lookup.start(query, Instant::now()) else {
            return;
        };
        let paths = self.paths.clone();
        let cache = self.hints.cache.clone();
        self.hints.task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
            }
            let shared = cache.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let client = Client::new(&paths)?;
                    shared.get(&client, query)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if Arc::ptr_eq(&s.hints.cache, &cache) {
                    s.hints.lookup.finish(ticket, Instant::now(), result);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn unavailable_hint(&self) -> &'static str {
        self.t(match self.hints.lookup.state {
            State::Invalid => Text::DeviceInvalidReply,
            State::Pending | State::Waiting(_) => Text::DeviceChecking,
            _ => Text::DeviceUnknown,
        })
    }

    pub(super) fn retry_device_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        (self.device_query() == self.hints.lookup.query
            && matches!(self.hints.lookup.state, State::Failed | State::Invalid))
        .then(|| {
            Button::new(id)
                .small()
                .label(self.t(Text::DeviceRetry))
                .on_click(cx.listener(|s, _, _, cx| {
                    s.hints.lookup.retry();
                    s.refresh_device_hints(cx);
                }))
        })
    }

    pub(super) fn barcode_hints(&self, o: &DesignObject) -> String {
        let Some(cap) = self.device_hints().and_then(|c| c.symbol(o.kind)) else {
            return self.unavailable_hint().to_owned();
        };
        let mut lines = vec![self.language.format(
            Text::QuietZoneMinimum,
            &[("modules", &cap.symmetric_quiet.to_string())],
        )];
        if let Some(policy) = &cap.margins {
            lines.extend(self.language.margin_policy(policy));
        }
        if o.variable {
            let pitches = cap
                .module_dots
                .iter()
                .map(|r| {
                    if r.min == r.max {
                        r.min.to_string()
                    } else {
                        format!("{}–{}", r.min, r.max)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let rotations = cap
                .rotations
                .iter()
                .map(|r| format!("{r}°"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(self.language.format(
                Text::DeviceSymbol,
                &[
                    ("printer", self.template_language.name()),
                    ("pitches", &pitches),
                    ("rotations", &rotations),
                ],
            ));
            if cap.rectangular == Some(false) {
                lines.push(self.t(Text::DeviceSquare).to_owned());
            }
            if let Some(spec) = &cap.pdf417 {
                lines.push(self.language.format(
                    Text::DevicePdf,
                    &[
                        ("columns", &spec.max_columns.to_string()),
                        ("min", &spec.min_security.to_string()),
                        ("max", &spec.max_security.to_string()),
                    ],
                ));
            }
            if cap.requires_binding {
                lines.push(self.t(Text::DeviceCheckRecord).to_owned());
            }
        }
        lines.join("\n")
    }

    pub(super) fn template_options(&self, cx: &mut Context<Self>) -> Div {
        let lang = self.template_language;
        let current = self.design.as_ref().unwrap().printer_profile(lang);
        let mut panel =
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(section(self.t(Text::TemplateLanguage)))
                .child(
                    row()
                        .flex_wrap()
                        .children(TemplateLanguage::ALL.into_iter().enumerate().map(
                            |(i, target)| {
                                Button::new(("template-language", i))
                                    .small()
                                    .label(target.name())
                                    .selected(lang == target)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.select_template_language(target, w, cx);
                                    }))
                            },
                        )),
                )
                .child(self.field(17, self.t(Text::DeviceFont)));
        let caps = self.device_hints();
        let hint = match caps {
            None => self.unavailable_hint().to_owned(),
            Some(c) => {
                if let Some(path) = &c.font_path {
                    self.language.format(
                        Text::DevicePath,
                        &[
                            ("drives", &path.drives),
                            ("max", &path.max_bytes.to_string()),
                        ],
                    )
                } else {
                    let fonts = c
                        .fonts
                        .iter()
                        .filter(|f| current.encoding == TemplateEncoding::Ascii || f.utf8)
                        .map(|f| f.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    if fonts.is_empty() {
                        self.t(Text::DeviceNoFont).to_owned()
                    } else {
                        self.language.format(
                            Text::DeviceFonts,
                            &[("fonts", &fonts), ("encoding", current.encoding.name())],
                        )
                    }
                }
            }
        };
        panel = panel
            .child(div().text_xs().text_color(rgb(MUTED)).child(hint))
            .children(self.retry_device_button("retry-template-device", cx));
        if lang == TemplateLanguage::Epl {
            panel = panel.child(self.field(18, self.t(Text::LabelGap)));
            if let Some(gap) = caps.and_then(|c| c.gap_dots.as_ref()) {
                let mut description = self.language.format(
                    Text::DeviceGap,
                    &[("min", &gap.min.to_string()), ("max", &gap.max.to_string())],
                );
                if caps.is_some_and(|c| c.continuous) {
                    description.push(' ');
                    description.push_str(self.t(Text::GapHint));
                }
                panel = panel.child(div().text_xs().text_color(rgb(MUTED)).child(description));
            }
        }
        // Retain the original setting even when the current target cannot
        // export it. A missing query does not rewrite or disable the draft.
        if lang != TemplateLanguage::Zpl
            && (caps.is_none_or(|c| c.encodings.len() > 1)
                || current.encoding == TemplateEncoding::Utf8)
        {
            panel = panel.child(
                row().children(
                    [TemplateEncoding::Ascii, TemplateEncoding::Utf8]
                        .into_iter()
                        .enumerate()
                        .map(|(i, encoding)| {
                            Button::new(("template-encoding", i))
                                .small()
                                .label(encoding.name())
                                .disabled(caps.is_some_and(|c| {
                                    !c.encodings.iter().any(|e| {
                                        e == match encoding {
                                            TemplateEncoding::Ascii => "ascii",
                                            TemplateEncoding::Utf8 => "utf8",
                                        }
                                    })
                                }))
                                .selected(current.encoding == encoding)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.set_template_encoding(encoding, w, cx);
                                }))
                        }),
                ),
            );
        }
        panel
    }
    pub(super) fn select_template_language(
        &mut self,
        target: TemplateLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.template_language == target {
            return;
        }
        if let Err(e) = self.apply_fields(cx) {
            self.fail(e, cx);
            return;
        }
        self.template_language = target;
        self.persist_version += 1;
        if self.parameter_mode {
            self.invalidate_preview(cx);
        }
        self.sync_form(window, cx);
    }

    pub(super) fn set_template_encoding(
        &mut self,
        encoding: TemplateEncoding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = self.apply_fields(cx) {
            self.fail(e, cx);
            return;
        }
        let Some(mut design) = self.design.clone() else {
            return;
        };
        let lang = self.template_language;
        let mut profile = design.printer_profile(lang);
        if encoding == profile.encoding {
            return;
        }
        profile.encoding = encoding;
        if let Err(e) = design.set_printer_profile(lang, profile) {
            self.fail(e, cx);
            return;
        }
        self.remember();
        self.design = Some(design);
        self.changed(cx);
        self.sync_form(window, cx);
    }

    pub(super) fn read_samples(&self, design: &mut DesignDocument, cx: &App) {
        for (key, input) in &self.sample_inputs {
            design
                .samples
                .insert(key.clone(), input.read(cx).value().to_string());
        }
    }

    pub(super) fn sync_sample_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names = self
            .selected_object()
            .and_then(|o| o.variable_names().ok())
            .unwrap_or_default();
        self.sample_inputs.retain(|key, _| names.contains(key));
        for name in names {
            let value = self
                .design
                .as_ref()
                .and_then(|d| d.samples.get(&name))
                .cloned()
                .unwrap_or_default();
            let input = self.sample_inputs.entry(name).or_insert_with(|| {
                let input = cx.new(|cx| InputState::new(window, cx).multi_line(true).rows(2));
                cx.subscribe(&input, |s, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) && s.form_changed(cx) {
                        s.changed(cx);
                    }
                })
                .detach();
                input
            });
            if input.read(cx).value().as_str() != value {
                input.update(cx, |i, cx| i.set_value(value, window, cx));
            }
        }
    }

    pub(super) fn export_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.submitting || self.design.is_none() {
            return;
        }
        let bytes = match self.payload(cx) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.fail(format!("{e:#}"), cx);
                return;
            }
        };
        if !self
            .design
            .as_ref()
            .is_some_and(|d| d.objects.iter().any(|o| o.variable && o.style.visible))
        {
            self.notice = Some(Err(Text::BindVisibleField.into()));
            cx.notify();
            return;
        }
        let source = self.file.clone();
        let filename = source
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("label");
        let name = format!(
            "{}.tpl.{}",
            filename.strip_suffix(".labelize.json").unwrap_or(filename),
            self.template_language.extension()
        );
        let directory = source
            .as_ref()
            .and_then(|p| p.parent())
            .unwrap_or(&self.options.output_dir)
            .to_owned();
        let paths = self.paths.clone();
        let dpmm = self.options.dpmm;
        let language = self.template_language;
        let revision = self.revision;
        self.submitting = true;
        self.notice = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<_> = async {
                let job_paths = paths.clone();
                let candidate = cx
                    .background_executor()
                    .spawn(async move {
                        studio_worker::export_template(&job_paths, bytes, language, dpmm)
                    })
                    .await?;
                let picker = this.update_in(cx, |_, _, cx| {
                    cx.prompt_for_new_path(&directory, Some(&name))
                })?;
                let Some(path) = picker.await?? else {
                    return Ok(None);
                };
                let review = cx
                    .background_executor()
                    .spawn(async move { candidate.select(&path, source.as_deref()) })
                    .await?;
                let consent = review.required_consent();
                if consent != labelize_printer_core::approval::Consent::NoWarnings {
                    let prompt = this.update_in(cx, |s, w, cx| {
                        let mut details = vec![
                            review.path().display().to_string(),
                            s.t(Text::TemplateScope).to_owned(),
                        ];
                        for (label, part) in [
                            (Text::TemplateFixedProof, review.fixed()),
                            (Text::TemplateSampleProof, review.sample()),
                        ] {
                            if let Some(report) = part {
                                details.push(format!(
                                    "{}\n{}",
                                    s.t(label),
                                    s.language.job_report(report)
                                ));
                            }
                        }
                        let (heading, accept) = crate::ui::review_labels(consent);
                        crate::ui::confirm_output(
                            w,
                            cx,
                            s.language,
                            heading,
                            accept,
                            details.join("\n\n"),
                        )
                    })?;
                    if prompt.recv().await != Ok(true) {
                        return Ok(None);
                    }
                }
                ensure!(
                    this.update(cx, |s, _| s.revision == revision
                        && s.template_language == language
                        && s.options.dpmm == dpmm)?,
                    "The design changed. Review the template again"
                );
                let id = review.review_id().to_string();
                cx.background_executor()
                    .spawn(async move { review.save(&paths, &id, consent).map(Some) })
                    .await
            }
            .await;
            let _ = this.update_in(cx, |s, _, cx| {
                s.submitting = false;
                match result {
                    Ok(Some(path)) => {
                        s.notice = Some(Ok(Message::formatted(
                            Text::CheckedTemplateSaved,
                            [("path", path.display().to_string())],
                        )))
                    }
                    Ok(None) => {}
                    Err(e) => s.notice = Some(Err(Message::from_error(&e))),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod device_tests {
    use super::{DeviceQuery, DocumentKind, Duration, Instant, Lookup, State};

    const A: DeviceQuery = DeviceQuery {
        language: DocumentKind::Zpl,
        dpmm: 8,
        page_height: 320,
    };
    const B: DeviceQuery = DeviceQuery {
        dpmm: 12,
        page_height: 480,
        ..A
    };

    #[test]
    fn transient_failure_recovers_on_the_same_query_and_stops_polling() {
        let mut request = Lookup::default();
        let now = Instant::now();
        let first = request.start(A, now).unwrap();
        assert_eq!(request.start(A, now), None);
        request.finish(first, now, Err(anyhow::anyhow!("offline")));
        assert_eq!(request.start(A, now + Duration::from_millis(499)), None);
        let retry = request.start(A, now + Duration::from_millis(500)).unwrap();
        request.finish(retry, now, Ok(Some(10)));
        assert!(matches!(request.state, State::Ready(10)));
        assert_eq!(request.start(A, now + Duration::from_secs(100)), None);
    }

    #[test]
    fn retries_are_bounded_and_manual_retry_is_single_flight() {
        let mut request = Lookup::<usize>::default();
        let mut now = Instant::now();
        for delay in [500, 1500, 4000] {
            let id = request.start(A, now).unwrap();
            request.finish(id, now, Err(anyhow::anyhow!("offline")));
            now += Duration::from_millis(delay);
            assert_eq!(request.start(A, now - Duration::from_millis(1)), None);
        }
        let last = request.start(A, now).unwrap();
        request.finish(last, now, Err(anyhow::anyhow!("still offline")));
        assert!(matches!(request.state, State::Failed));
        now += Duration::from_secs(60);
        assert_eq!(request.start(A, now), None);
        request.retry();
        let manual = request.start(A, now).unwrap();
        request.retry();
        assert_eq!(request.start(A, now), None);
        request.finish(manual, now, Ok(Some(42)));
        assert!(matches!(request.state, State::Ready(42)));
    }

    #[test]
    fn unsupported_and_invalid_replies_do_not_schedule_retries() {
        let mut request = Lookup::<usize>::default();
        let now = Instant::now();
        let a = request.start(A, now).unwrap();
        request.finish(a, now, Ok(None));
        request.retry();
        assert!(matches!(request.state, State::Unsupported));
        assert_eq!(request.start(A, now + Duration::from_secs(30)), None);
        let b = request.start(B, now).unwrap();
        request.finish(
            b,
            now,
            Err(serde_json::from_str::<usize>("bad").unwrap_err().into()),
        );
        assert!(matches!(request.state, State::Invalid));
        assert_eq!(request.start(B, now + Duration::from_secs(30)), None);
    }

    #[test]
    fn late_results_for_a_b_a_cannot_replace_current_data() {
        let mut request = Lookup::default();
        let now = Instant::now();
        let old = request.start(A, now).unwrap();
        let other = request.start(B, now).unwrap();
        let latest = request.start(A, now).unwrap();
        request.finish(old, now, Ok(Some(1)));
        assert!(matches!(request.state, State::Pending));
        request.finish(latest, now, Ok(Some(2)));
        request.finish(other, now, Err(anyhow::anyhow!("offline")));
        assert!(matches!(request.state, State::Ready(2)));
    }
}
