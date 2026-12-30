use super::*;

use labelize_printer_core::engine::{
    protocol::{DeviceCapabilities, DeviceQuery},
    Client, DeviceCache,
};

#[derive(Default)]
pub(super) struct DeviceHints {
    cache: Arc<DeviceCache>,
    query: Option<DeviceQuery>,
    data: Option<Arc<DeviceCapabilities>>,
    task: Option<Task<()>>,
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
        if self.device_query() != self.hints.query {
            return None;
        }
        self.hints.data.as_deref()
    }

    /// Called by the existing workbench tick, never by a key handler.
    /// Drop a pending response after a switch, even on A → B → A rollback.
    pub(super) fn refresh_device_hints(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.device_query() else {
            return;
        };
        if self.hints.query == Some(query) {
            return;
        }
        self.hints.query = Some(query);
        self.hints.data = None;
        let paths = self.paths.clone();
        let cache = self.hints.cache.clone();
        self.hints.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let shared = cache.clone();
            let data = cx
                .background_executor()
                .spawn(async move {
                    let client = Client::new(&paths).ok()?;
                    shared.get(&client, query).ok().flatten()
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.hints.query == Some(query) && Arc::ptr_eq(&s.hints.cache, &cache) {
                    s.hints.data = data;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn barcode_hints(&self, o: &DesignObject) -> String {
        let Some(cap) = self.device_hints().and_then(|c| c.symbol(o.kind)) else {
            return self.t(Text::DeviceUnknown).to_owned();
        };
        let mut lines = vec![self.language.format(
            Text::QuietZoneMinimum,
            &[("modules", &cap.symmetric_quiet.to_string())],
        )];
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
            None => self.t(Text::DeviceUnknown).to_owned(),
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
        panel = panel.child(div().text_xs().text_color(rgb(MUTED)).child(hint));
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
        self.submitting = true;
        self.notice = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<_> = async {
                let template =
                    cx.background_executor()
                        .spawn(async move {
                            studio_worker::export_template(&paths, bytes, language, dpmm)
                        })
                        .await?;
                let picker = this.update_in(cx, |_, _, cx| {
                    cx.prompt_for_new_path(&directory, Some(&name))
                })?;
                let Some(path) = picker.await?? else {
                    return Ok(None);
                };
                ensure!(
                    !source.as_ref().is_some_and(
                        |p| session::canonical_path(p) == session::canonical_path(&path)
                    ),
                    "Choose a different path from the editable design"
                );
                cx.background_executor()
                    .spawn(async move {
                        atomic_write(&path, &template)?;
                        Ok(Some(path))
                    })
                    .await
            }
            .await;
            let _ = this.update_in(cx, |s, _, cx| {
                s.submitting = false;
                match result {
                    Ok(Some(path)) => {
                        s.notice = Some(Ok(Message::formatted(
                            Text::TemplateSavedTo,
                            [("path", path.display().to_string())],
                        )))
                    }
                    Ok(None) => {}
                    Err(e) => s.fail(format!("{e:#}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
