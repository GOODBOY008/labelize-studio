use super::*;

fn paper_size(width: &str, height: &str, dpmm: i32) -> Option<(f64, f64, u32, u32)> {
    let w = width.trim().parse::<f64>().ok()?;
    let h = height.trim().parse::<f64>().ok()?;
    labelize_printer_core::validate_media(w, h).ok()?;
    let dots = |mm| labelize_printer_core::design::canvas_extent(mm, dpmm);
    Some((w, h, dots(w), dots(h)))
}

/// Keep the full editable path in the native input. Long paths get a
/// presentation-only label when idle, without changing the saved value.
#[derive(IntoElement)]
struct OutputPath {
    input: Entity<InputState>,
    disabled: bool,
}

impl RenderOnce for OutputPath {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let value = self.input.read(cx).value().to_string();
        let focused = self.input.focus_handle(cx).is_focused(window);
        let compact = !focused && value.chars().count() > 34;
        let input = self.input;
        div()
            .relative()
            .w_full()
            .min_w_0()
            .id("settings-output-path")
            .debug_selector(move || {
                if focused {
                    "editing-output-path".into()
                } else {
                    "settings-output-path".into()
                }
            })
            .child(
                Input::new(&input)
                    .small()
                    .h(px(32.))
                    .font_family(branding::MONO)
                    .text_xs()
                    .disabled(self.disabled),
            )
            .when(compact, |d| {
                d.child(
                    div()
                        .id("short-display-path")
                        .debug_selector(|| "short-display-path".into())
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .bg(rgb(SURFACE))
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_color(rgb(MUTED))
                        .child(Icon::new(IconName::Folder).size(px(14.)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(branding::MONO)
                                .child(path_label(Path::new(&value), 34)),
                        )
                        .when(!self.disabled, |d| {
                            d.cursor_text()
                                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                    input.update(cx, |input, cx| input.focus(w, cx));
                                })
                        })
                        .tooltip(move |w, cx| {
                            gpui_component::tooltip::Tooltip::new(value.clone())
                                .max_w(px(480.))
                                .build(w, cx)
                        }),
                )
            })
    }
}
impl PrinterApp {
    pub(super) fn settings_page(&self, available: Pixels, cx: &mut Context<Self>) -> Div {
        let horizontal = available < px(784.);
        let compact = available < px(560.);
        let mut tabs = div()
            .flex()
            .flex_shrink_0()
            .gap_1()
            .bg(rgb(0xffffff))
            .p_2()
            .border_color(rgb(BORDER))
            .when(horizontal, |d| d.w_full().flex_wrap().border_b_1())
            .when(!horizontal, |d| {
                d.w(px(200.)).flex_col().h_full().border_r_1()
            });
        for (id, page, icon, title) in [
            (
                "settings-output-tab",
                Page::Settings,
                Icon::new(IconName::Settings2),
                Text::OutputDefaults,
            ),
            (
                "settings-printer-tab",
                Page::Setup,
                Icon::new(Glyph::Printer),
                Text::SystemPrinter,
            ),
            (
                "settings-update-tab",
                Page::Updates,
                Icon::new(IconName::ArrowDown),
                Text::SoftwareUpdate,
            ),
            (
                "settings-engine-tab",
                Page::Engine,
                Icon::new(Glyph::Engine),
                Text::LabelizeEngine,
            ),
        ] {
            let update = match page {
                Page::Updates => self.updates.offer.is_some() || self.updates.recovery.is_some(),
                Page::Engine => self.updates.engine_offer.is_some(),
                _ => false,
            };
            let tab = if horizontal {
                choice_button(id, page == self.page)
                    .ghost()
                    .small()
                    .compact()
                    .when(compact, |b| b.icon(icon.clone()))
                    .when(!compact || page == self.page, |b| b.label(self.text(title)))
            } else {
                nav_button(id, false, page == self.page, self.text(title)).icon(icon)
            };
            tabs = tabs.child(
                tab.debug_selector(|| id.into())
                    .tooltip(self.text(title))
                    .when(update, |b| {
                        b.child(div().size(px(6.)).rounded_full().bg(rgb(ACCENT)))
                    })
                    .on_click(cx.listener(move |s, _, w, cx| s.change_page(page, w, cx))),
            );
        }
        let mut body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .w_full()
            .max_w(px(if self.page == Page::Settings {
                952.
            } else {
                1140.
            }))
            .gap_3()
            .p(if compact { px(10.) } else { px(16.) });
        if self.page == Page::Setup {
            if let Some(snapshot) = &self.snapshot {
                for note in snapshot
                    .platform
                    .notes
                    .iter()
                    .filter(|n| !n.starts_with("Install the official ZDesigner"))
                {
                    body = body.child(banner(self.preferences.language.diagnostic(note), true));
                }
            }
        }
        body = body.child(match self.page {
            Page::Setup => self.setup(compact, cx).into_any_element(),
            Page::Settings => self
                .settings(compact, available >= px(1010.), cx)
                .into_any_element(),
            Page::Updates => self.update_page(compact, cx).into_any_element(),
            Page::Engine => self.engine_update_card(compact, cx).into_any_element(),
            _ => unreachable!(),
        });
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(horizontal, |d| d.flex_col())
            .child(tabs)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .min_w_0()
                    .flex_1()
                    .child(scroll_area("settings-scroll", &self.scroll, body))
                    .when(matches!(self.page, Page::Setup | Page::Settings), |d| {
                        d.child(self.footer(compact, cx))
                    }),
            )
    }

    fn paper_sample(&self, cx: &App) -> Div {
        let mut panel = div()
            .debug_selector(|| "settings-paper".into())
            .w(px(210.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .bg(rgb(SURFACE))
            .text_xs()
            .text_color(rgb(MUTED))
            .child(self.text(Text::PaperPreview));
        let Some((w, h, pixels_x, pixels_y)) = paper_size(
            &self.width.read(cx).value(),
            &self.height.read(cx).value(),
            self.draft.dpmm,
        ) else {
            return panel.child(
                div()
                    .text_color(rgb(ERROR))
                    .child(self.text(Text::InvalidMedia)),
            );
        };
        let scale = (166.0 / w).min(150.0 / h);
        let (paper_w, paper_h) = ((w * scale).max(2.) as f32, (h * scale).max(2.) as f32);
        let dots = format!("{pixels_x} × {pixels_y}");
        let inside = paper_w >= 100. && paper_h >= 62. && dots.len() <= 11;
        let paper = div()
            .w(px(paper_w))
            .h(px(paper_h))
            .bg(rgb(0xffffff))
            .rounded(px(2.))
            .border_1()
            .border_color(rgb(0xbac5d9))
            .shadow_sm()
            .when(paper_w > 30. && paper_h > 30., |d| {
                d.p(px(6.)).child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_dashed()
                        .rounded_sm()
                        .border_color(rgb(0x86a8ed))
                        .when(inside, |area| {
                            area.child(
                                div()
                                    .text_color(rgb(TEXT))
                                    .font_family(branding::MONO)
                                    .child(dots.clone()),
                            )
                            .child("px")
                        }),
                )
            });
        panel = panel
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(154.))
                    .child(paper),
            )
            .child(
                div()
                    .font_family(branding::MONO)
                    .child(format!("{w} × {h} mm")),
            )
            .when(!inside, |d| {
                d.child(
                    div()
                        .font_family(branding::MONO)
                        .text_color(rgb(TEXT))
                        .child(format!("{dots} px")),
                )
            })
            .child(
                div()
                    .font_family(branding::MONO)
                    .child(format!("{} dpmm", self.draft.dpmm)),
            )
            .child(self.text(Text::DefaultCanvas));
        panel
    }
    fn form(&self, compact: bool, with_preview: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.busy() || self.snapshot.is_none();
        let format_row = [
            ("pdf", OutputFormat::Pdf, "PDF"),
            ("png", OutputFormat::Png, "PNG"),
        ]
        .into_iter()
        .fold(button_row(), |row, (id, format, label)| {
            row.child(
                choice_button(id, self.draft.format == format)
                    .debug_selector(move || format!("settings-format-{id}"))
                    .small()
                    .outline()
                    .h(px(32.))
                    .text_size(px(13.))
                    .label(label)
                    .tooltip(self.text(if format == OutputFormat::Pdf {
                        Text::PdfFormat
                    } else {
                        Text::PngFormat
                    }))
                    .disabled(disabled)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.draft.format = format;
                        cx.notify();
                    })),
            )
        });
        #[cfg(windows)]
        let fixed_resolution = self.driver_resolution();
        #[cfg(not(windows))]
        let fixed_resolution: Option<i32> = None;
        let dpi_row = [(8, "203 dpi / 8 dpmm"), (12, "300 dpi / 12 dpmm")]
            .into_iter()
            .fold(button_row(), |row, (dpmm, label)| {
                row.child(
                    choice_button(("dpmm", dpmm as usize), self.draft.dpmm == dpmm)
                        .debug_selector(move || format!("settings-dpmm-{dpmm}"))
                        .small()
                        .outline()
                        .h(px(32.))
                        .text_size(px(13.))
                        .label(label)
                        .disabled(disabled || fixed_resolution.is_some())
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.draft.dpmm = dpmm;
                            cx.notify();
                        })),
                )
            });
        let dir = div()
            .flex()
            .min_w_0()
            .gap_2()
            .when(compact, |this| this.flex_col().items_start())
            .when(!compact, |this| this.items_center())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(!compact, |this| this.flex_1())
                    .child(OutputPath {
                        input: self.output_dir.clone(),
                        disabled,
                    }),
            )
            .child(
                Button::new("browse")
                    .outline()
                    .h(px(32.))
                    .small()
                    .label(self.text(Text::Browse))
                    .disabled(disabled)
                    .on_click(cx.listener(|app, _, window, cx| app.choose_directory(window, cx))),
            );
        let field = |label: &'static str, child: Div| -> Div {
            if compact {
                return super::field(label, child);
            }
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(132.))
                        .flex_shrink_0()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(child))
        };
        let info = |text: &'static str| {
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .when(!compact, |d| d.ml(px(144.)))
                .child(text)
        };
        let fields = div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(section_title(self.text(Text::OutputDefaults)).text_size(px(14.)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.text(Text::DefaultScope)),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(field(self.text(Text::OutputFolder), dir))
            .child(field(
                self.text(Text::LabelSize),
                button_row()
                    .items_center()
                    .child(
                        div().w(px(84.)).child(
                            Input::new(&self.width)
                                .small()
                                .h(px(32.))
                                .font_family(branding::MONO)
                                .disabled(disabled),
                        ),
                    )
                    .child("×")
                    .child(
                        div().w(px(84.)).child(
                            Input::new(&self.height)
                                .small()
                                .h(px(32.))
                                .font_family(branding::MONO)
                                .disabled(disabled),
                        ),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child("mm")),
            ))
            .child(field(self.text(Text::ZplResolution), dpi_row))
            .when(fixed_resolution.is_some(), |d| {
                d.child(info(self.text(Text::DriverResolution)))
            })
            .child(field(self.text(Text::OutputFormat), format_row))
            .child(field(
                self.text(Text::RenderMode),
                button_row().children(
                    [
                        (RenderMode::Raster, Text::RasterMode),
                        (RenderMode::Vector, Text::VectorMode),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (mode, label))| {
                        choice_button(("default-render-mode", i), self.draft.render_mode == mode)
                            .debug_selector(move || format!("settings-mode-{i}"))
                            .small()
                            .outline()
                            .h(px(32.))
                            .text_size(px(13.))
                            .label(self.text(label))
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.draft.render_mode = mode;
                                cx.notify();
                            }))
                    }),
                ),
            ))
            .child(field(
                self.text(Text::Antialias),
                div().flex().items_center().child(
                    div().debug_selector(|| "default-antialias".into()).child(
                        gpui_component::checkbox::Checkbox::new("default-antialias")
                            .small()
                            .checked(self.draft.antialias)
                            .disabled(disabled)
                            .label(self.text(Text::EnableAntialias))
                            .on_click(cx.listener(|s, checked: &bool, _, cx| {
                                s.draft.antialias = *checked;
                                cx.notify();
                            })),
                    ),
                ),
            ))
            .when(
                self.draft.render_mode == RenderMode::Vector
                    && self.draft.format == OutputFormat::Png,
                |panel| {
                    panel.child(field(
                        self.text(Text::PngScale),
                        button_row().children((1..=4u32).map(|scale| {
                            choice_button(
                                ("default-png-scale", scale as usize),
                                self.draft.png_scale == scale,
                            )
                            .small()
                            .outline()
                            .h(px(32.))
                            .text_size(px(13.))
                            .label(format!("{scale}×"))
                            .disabled(disabled)
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    app.draft.png_scale = scale;
                                    cx.notify();
                                },
                            ))
                        })),
                    ))
                },
            )
            .child(info(self.text(
                if self.draft.render_mode == RenderMode::Vector {
                    Text::VectorDescription
                } else {
                    Text::AntialiasDescription
                },
            )))
            .when(self.printer_enabled() || self.page == Page::Setup, |d| {
                d.child(info(self.text(Text::MediaDescription)))
                    .child(info(self.text(Text::RenderDefaultsDescription)))
            })
            .when(self.page == Page::Setup || self.printer_enabled(), |form| {
                form.child(
                    button_row().child(
                        choice_button("autostart", self.draft.autostart)
                            .small()
                            .outline()
                            .h(px(32.))
                            .text_size(px(13.))
                            .label(if self.draft.autostart {
                                self.text(Text::AutostartOn)
                            } else {
                                self.text(Text::AutostartOff)
                            })
                            .disabled(disabled)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.draft.autostart = !app.draft.autostart;
                                cx.notify();
                            })),
                    ),
                )
            });
        card(compact)
            .when(!compact, |d| d.p_4().gap_6())
            .flex_row()
            .items_start()
            .child(fields)
            .when(with_preview, |d| d.child(self.paper_sample(cx)))
    }

    fn setup(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let backend = if self.connected() && !self.printer_enabled() {
            self.text(Text::LocalExports)
        } else if self.printer_ready() {
            self.text(Text::PrinterReady)
        } else if self.printer_enabled() {
            self.text(Text::PrinterNotReady)
        } else if self.connection_error.is_some() {
            self.text(Text::Disconnected)
        } else {
            self.text(Text::Connecting)
        };
        let queue = if self.queue_installed() {
            self.text(Text::QueueAdded)
        } else {
            self.text(Text::QueueMissing)
        };
        #[allow(unused_mut)]
        let mut status = card(compact)
            .child(section_title("Labelize Printer"))
            .child(
                button_row()
                    .items_center()
                    .child(badge(
                        backend,
                        if self.printer_ready() {
                            0x17603d
                        } else {
                            MUTED
                        },
                    ))
                    .child(badge(queue, MUTED))
                    .child(self.refresh_button(cx)),
            );
        #[cfg(windows)]
        {
            let no_drivers = self
                .snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.platform.windows_drivers.is_empty());
            if no_drivers {
                status = status
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child(self.text(Text::InstallDriver)),
                    )
                    .child(
                        button_row().child(
                            Button::new("download-driver")
                                .label(self.text(Text::DownloadDriver))
                                .on_click(cx.listener(|app, _, _, cx| {
                                    if let Err(error) = open::that_detached(
                                        labelize_printer_core::platform::DRIVER_URL,
                                    ) {
                                        app.notice = Some(Err(Message::WithDetail(
                                            Text::DriverDownloadError,
                                            error.to_string(),
                                        )));
                                        cx.notify();
                                    }
                                })),
                        ),
                    );
            } else {
                status = status
                    .child(field(
                        self.text(Text::ZplDriver),
                        Select::new(&self.driver)
                            .placeholder(self.text(Text::SelectDriver))
                            .w_full()
                            .disabled(self.busy()),
                    ))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(
                        if self.draft.windows_driver.is_some() && self.driver_resolution().is_none()
                        {
                            self.text(Text::ChooseResolution)
                        } else {
                            self.text(Text::DisableStatusCheck)
                        },
                    ));
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .min_w_0()
            .child(status)
            .child(self.form(compact, false, cx))
            .when(self.printer_enabled(), |this| {
                this.child(
                    card(compact)
                        .child(section_title(self.text(Text::SystemQueue)))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(self.text(Text::BackgroundPrinting)),
                        )
                        .child(
                            button_row().child(
                                Button::new("remove-queue")
                                    .label(self.text(Text::RemovePrinter))
                                    .disabled(self.busy() || !self.connected())
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.confirm_remove(window, cx)
                                    })),
                            ),
                        ),
                )
            })
    }

    fn settings(
        &self,
        compact: bool,
        with_preview: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .min_w_0()
            .child(self.form(compact, with_preview, cx))
            .when(!self.printer_enabled(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(self.text(Text::LocalExportHint)),
                )
            })
    }

    fn footer(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.busy() || !self.connected();
        let mut actions = button_row().items_center().justify_end();
        match self.page {
            Page::Setup => {
                actions = actions
                    .child(
                        Button::new("test-setup")
                            .label(if self.activity == Some(Activity::Test) {
                                self.text(Text::Submitting)
                            } else {
                                self.text(Text::SaveAndTest)
                            })
                            .disabled(disabled)
                            .on_click(
                                cx.listener(|app, _, _, cx| app.submit_form(Activity::Test, cx)),
                            ),
                    )
                    .child(
                        Button::new("install")
                            .primary()
                            .label(if self.activity == Some(Activity::Install) {
                                self.text(Text::Configuring)
                            } else if self.printer_enabled() {
                                self.text(Text::RepairPrinter)
                            } else {
                                self.text(Text::AddPrinter)
                            })
                            .disabled(!self.can_install())
                            .on_click(
                                cx.listener(|app, _, _, cx| app.submit_form(Activity::Install, cx)),
                            ),
                    );
            }
            Page::Settings => {
                actions = actions
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(self.text(Text::DefaultsNote)),
                        )
                    })
                    .child(
                        Button::new("open-output")
                            .ghost()
                            .small()
                            .label(self.text(Text::OpenOutputFolder))
                            .on_click(cx.listener(|app, _, _, cx| {
                                let path = PathBuf::from(app.output_dir.read(cx).value().as_str());
                                app.open_path(&path, cx);
                            })),
                    )
                    .child(
                        Button::new("save")
                            .small()
                            .h(px(36.))
                            .debug_selector(move || "save-settings".into())
                            .icon(Glyph::Save)
                            .primary()
                            .label(if self.activity == Some(Activity::Save) {
                                self.text(Text::Saving)
                            } else {
                                self.text(Text::SaveSettings)
                            })
                            .disabled(disabled)
                            .on_click(
                                cx.listener(|app, _, _, cx| app.submit_form(Activity::Save, cx)),
                            ),
                    );
            }
            Page::Studio | Page::Recent | Page::Jobs | Page::Updates | Page::Engine => {}
        }
        div()
            .flex()
            .justify_center()
            .flex_shrink_0()
            .bg(rgb(0xffffff))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(div().w_full().px_4().py_3().child(actions))
    }
}

#[cfg(test)]
mod tests {
    use super::paper_size;

    #[test]
    fn paper_sample_follows_native_canvas_rounding_and_rejects_unfinished_values() {
        assert_eq!(paper_size("102", "152", 8), Some((102., 152., 816, 1216)));
        assert_eq!(
            paper_size(" 100.1 ", " 50 ", 12),
            Some((100.1, 50., 1202, 600))
        );
        for invalid in ["", "NaN", "bad", "-", "-1", "0", "4001"] {
            assert!(paper_size(invalid, "152", 8).is_none());
            assert!(paper_size("102", invalid, 12).is_none());
        }
    }
}
