use super::*;
use crate::branding;
use gpui_component::checkbox::Checkbox;
fn group_title(text: &'static str) -> Div {
    div()
        .mt_1()
        .pt_3()
        .border_t_1()
        .border_color(rgb(BORDER))
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(13.))
        .child(text)
}

use labelize_printer_core::design::ObjectStyle;

impl Studio {
    fn style_choices<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        selected: T,
        options: impl IntoIterator<Item = (T, &'static str)>,
        change: fn(&mut ObjectStyle, T),
        cx: &mut Context<Self>,
    ) -> Div {
        let locked = self.selected_object().is_some_and(|o| o.style.locked);
        row()
            .gap_1()
            .children(options.into_iter().enumerate().map(|(i, (value, title))| {
                Button::new((id, i))
                    .small()
                    .compact()
                    .flex_grow()
                    .label(title)
                    .selected(selected == value)
                    .when(selected == value && !locked, |b| {
                        b.text_color(rgb(ACCENT)).font_weight(FontWeight::MEDIUM)
                    })
                    .disabled(locked)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.change_style(w, cx, |style| change(style, value))
                    }))
            }))
    }
    pub(super) fn object_properties(&self, cx: &mut Context<Self>) -> Div {
        let Some(o) = self.selected_object() else {
            return div();
        };
        let style = &o.style;
        let measure = |idx, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .debug_selector(move || format!("measurement-label-{idx}"))
                        .w(px(if self.language == Language::English {
                            42.
                        } else {
                            16.
                        }))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_color(rgb(MUTED))
                        .child(label),
                )
                .child(
                    div()
                        .debug_selector(move || format!("measurement-value-{idx}"))
                        .flex_1()
                        .min_w_0()
                        .child(self.input(idx)),
                )
        };
        let mut content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        gpui_component::Icon::new(Self::object_glyph(o.kind))
                            .size(px(16.))
                            .text_color(rgb(ACCENT)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.t(Text::ObjectProperties)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .child(format!("· {}", self.object_name(o.kind))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.t(Text::Selection)),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.t(Text::Name)),
                    )
                    .child(div().flex_1().min_w_0().child(self.input(9)))
                    .child(
                        Button::new("object-visible")
                            .ghost()
                            .small()
                            .icon(if style.visible {
                                IconName::Eye
                            } else {
                                IconName::EyeOff
                            })
                            .tooltip(self.t(Text::ToggleVisibility))
                            .on_click(cx.listener(|s, _, w, cx| {
                                if let Some(i) = s.selected {
                                    s.layer_flag(i, false, w, cx)
                                }
                            })),
                    )
                    .child(
                        Button::new("object-lock")
                            .ghost()
                            .small()
                            .selected(style.locked)
                            .icon(if style.locked {
                                Glyph::Locked
                            } else {
                                Glyph::Unlocked
                            })
                            .tooltip(self.t(if style.locked {
                                Text::Unlock
                            } else {
                                Text::Lock
                            }))
                            .on_click(cx.listener(|s, _, w, cx| {
                                if let Some(i) = s.selected {
                                    s.layer_flag(i, true, w, cx)
                                }
                            })),
                    ),
            )
            .when(style.locked, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(self.t(Text::UnlockHelp)),
                )
            })
            .child(section(self.t(Text::DimensionsAndPosition)))
            .child(field_row().child(measure(2, "X")).child(measure(3, "Y")))
            .child(
                field_row()
                    .child(measure(4, self.t(Text::ObjectWidth)))
                    .child(measure(5, self.t(Text::ObjectHeight))),
            )
            .child(section(self.t(Text::Rotation)))
            .child(
                segments().children([0, 90, 180, 270].into_iter().map(|angle| {
                    segment(
                        ("object-rotation", angle as usize),
                        format!("{angle}°"),
                        style.rotation == angle,
                    )
                    .disabled(style.locked)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let result = s.edit_design(w, cx, |d, i| {
                            d.rotate(i, angle)?;
                            Ok(i)
                        });
                        if let Err(e) = result {
                            s.fail(e, cx);
                        }
                    }))
                })),
            );
        if o.kind.has_content() {
            content = content
                .child(
                    div()
                        .mt_1()
                        .pt_3()
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(self.t(Text::ContentAndVariables)),
                        )
                        .child(
                            div().debug_selector(|| "bind-variable".into()).child(
                                Checkbox::new("bind-variable")
                                    .small()
                                    .checked(o.variable)
                                    .disabled(style.locked)
                                    .label(self.t(Text::BindVariables))
                                    .on_click(cx.listener(|s, checked: &bool, w, cx| {
                                        if let Err(e) = s.edit_design(w, cx, |d, i| {
                                            d.set_variable(i, *checked)?;
                                            Ok(i)
                                        }) {
                                            s.fail(format!("{e:#}"), cx);
                                        }
                                    })),
                            ),
                        ),
                )
                .child(self.field(
                    8,
                    if o.variable {
                        self.t(Text::TemplateContent)
                    } else {
                        self.t(Text::Content)
                    },
                ));
            if o.variable {
                if self.sample_inputs.len() != 1 {
                    content = content.child(section(self.t(Text::SampleValues)));
                }
                for (name, input) in &self.sample_inputs {
                    content = content.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(MUTED)).child(
                                if self.sample_inputs.len() == 1 {
                                    format!("{} ({name})", self.t(Text::SampleValues))
                                } else {
                                    name.clone()
                                },
                            ))
                            .child(
                                Input::new(input)
                                    .small()
                                    .h(px(28.))
                                    .font_family(branding::MONO)
                                    .disabled(self.loading),
                            ),
                    );
                }
            }
        }
        if o.kind == ObjectKind::Text {
            content = content
                .child(self.style_choices(
                    "text-wrap",
                    style.wrap,
                    [
                        (false, self.t(Text::ManualBreaks)),
                        (true, self.t(Text::WrapText)),
                    ],
                    |s, v| s.wrap = v,
                    cx,
                ))
                .child(self.field(10, self.t(Text::LineSpacing)));
        }
        if o.kind.is_shape() {
            content = content.child(self.field(7, self.t(Text::Stroke)));
            if o.kind != ObjectKind::Line {
                content = content.child(self.style_choices(
                    "shape-filled",
                    style.filled,
                    [(false, self.t(Text::Outline)), (true, self.t(Text::Filled))],
                    |s, v| s.filled = v,
                    cx,
                ));
            }
            if o.kind == ObjectKind::Rectangle {
                content = content.child(self.field(11, self.t(Text::CornerRadius)));
            }
            if o.kind == ObjectKind::Line {
                content = content.child(self.style_choices(
                    "line-direction",
                    style.line_direction,
                    [
                        (LineDirection::Horizontal, self.t(Text::Horizontal)),
                        (LineDirection::Vertical, self.t(Text::Vertical)),
                        (LineDirection::Down, "↘"),
                        (LineDirection::Up, "↗"),
                    ],
                    |s, v| s.line_direction = v,
                    cx,
                ));
            }
        }
        if o.kind == ObjectKind::Image {
            content = content
                .child(self.style_choices(
                    "image-fit",
                    style.image_fit,
                    [
                        (ImageFit::Contain, self.t(Text::Contain)),
                        (ImageFit::Cover, self.t(Text::Cover)),
                        (ImageFit::Stretch, self.t(Text::Stretch)),
                    ],
                    |s, v| s.image_fit = v,
                    cx,
                ))
                .child(self.field(16, self.t(Text::Threshold)))
                .child(
                    Button::new("replace-image")
                        .small()
                        .label(self.t(Text::ReplaceImage))
                        .disabled(style.locked || self.loading)
                        .on_click(cx.listener(|s, _, w, cx| s.pick_file(3, w, cx))),
                );
        }
        if o.kind.is_barcode() {
            content = content
                .child(group_title(self.t(Text::BarcodeSettings)))
                .child(
                    field_row()
                        .child(self.field(12, self.t(Text::ModuleWidth)))
                        .child(self.field(13, self.t(Text::QuietZone))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(self.barcode_hints(o)),
                )
                .children(self.retry_device_button("retry-symbol-device", cx))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(self.t(Text::WholeDots)),
                );
            if !o.kind.is_matrix() {
                content = content.child(
                    div().debug_selector(|| "barcode-caption".into()).child(
                        Checkbox::new("barcode-caption")
                            .small()
                            .checked(style.human_readable)
                            .disabled(style.locked)
                            .label(self.t(Text::ShowCaption))
                            .on_click(cx.listener(|s, checked: &bool, w, cx| {
                                s.change_style(w, cx, |st| st.human_readable = *checked)
                            })),
                    ),
                );
            }
            match o.kind {
                ObjectKind::Qr => {
                    content = content.child(section(self.t(Text::ErrorCorrection))).child(
                        self.style_choices(
                            "qr-ecc",
                            style.qr_ecc,
                            [
                                (QrEcc::L, "L"),
                                (QrEcc::M, "M"),
                                (QrEcc::Q, "Q"),
                                (QrEcc::H, "H"),
                            ],
                            |s, v| s.qr_ecc = v,
                            cx,
                        ),
                    );
                }
                ObjectKind::DataMatrix => {
                    content = content.child(self.style_choices(
                        "matrix-shape",
                        style.matrix_shape,
                        [
                            (MatrixShape::Square, self.t(Text::Square)),
                            (MatrixShape::Rectangle, self.t(Text::Rectangular)),
                        ],
                        |s, v| s.matrix_shape = v,
                        cx,
                    ));
                }
                ObjectKind::Pdf417 => {
                    content = content
                        .child(self.field(14, self.t(Text::PdfColumns)))
                        .child(self.field(15, self.t(Text::PdfCorrection)));
                }
                ObjectKind::Ean13 | ObjectKind::Ean8 | ObjectKind::Upca => {
                    content = content.child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.t(Text::OptionalCheckDigit)),
                    );
                }
                ObjectKind::Itf => {
                    content = content.child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.t(Text::EvenDigits)),
                    );
                }
                _ => {}
            }
        }
        if o.kind == ObjectKind::Text
            || (o.kind.is_barcode() && style.human_readable && !o.kind.is_matrix())
        {
            content = content
                .child(group_title(self.t(Text::ObjectAppearance)))
                .child(self.field(6, self.t(Text::FontSize)))
                .child(section(self.t(Text::Font)))
                .child(self.style_choices(
                    "object-font",
                    style.font,
                    [
                        (TextFont::Document, self.t(Text::DocumentFont)),
                        (TextFont::Monospace, self.t(Text::MonoFont)),
                        (TextFont::BoldMonospace, self.t(Text::MonoBoldFont)),
                        (TextFont::CondensedBold, self.t(Text::CondensedBoldFont)),
                    ],
                    |s, v| s.font = v,
                    cx,
                ));
        }
        if o.kind == ObjectKind::Text || o.kind == ObjectKind::Image || o.kind.is_barcode() {
            content = content
                .child(section(self.t(Text::ContentAlignment)))
                .child(self.style_choices(
                    "content-horizontal",
                    style.horizontal,
                    [
                        (HorizontalAlign::Left, self.t(Text::Left)),
                        (HorizontalAlign::Center, self.t(Text::Center)),
                        (HorizontalAlign::Right, self.t(Text::Right)),
                    ],
                    |s, v| s.horizontal = v,
                    cx,
                ));
            if !o.kind.is_barcode() || o.kind.is_matrix() {
                content = content.child(self.style_choices(
                    "content-vertical",
                    style.vertical,
                    [
                        (VerticalAlign::Top, self.t(Text::Top)),
                        (VerticalAlign::Middle, self.t(Text::Middle)),
                        (VerticalAlign::Bottom, self.t(Text::Bottom)),
                    ],
                    |s, v| s.vertical = v,
                    cx,
                ));
            }
        }
        content = content
            .child(section(self.t(Text::Background)))
            .child(self.style_choices(
                "object-background",
                style.background,
                [
                    (Background::Transparent, self.t(Text::Transparent)),
                    (Background::White, self.t(Text::White)),
                    (Background::Black, self.t(Text::Black)),
                ],
                |s, v| s.background = v,
                cx,
            ))
            .child(group_title(self.t(Text::AlignToLabel)))
            .child(
                div().grid().grid_cols(3).gap_1().children(
                    [
                        (Alignment::Left, self.t(Text::Left)),
                        (Alignment::Center, self.t(Text::HorizontalCenter)),
                        (Alignment::Right, self.t(Text::Right)),
                        (Alignment::Top, self.t(Text::Top)),
                        (Alignment::Middle, self.t(Text::VerticalCenter)),
                        (Alignment::Bottom, self.t(Text::Bottom)),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (alignment, title))| {
                        Button::new(("align-object", i))
                            .small()
                            .compact()
                            .label(title)
                            .disabled(style.locked)
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.align_object(alignment, w, cx)),
                            )
                    }),
                ),
            )
            .child(section(self.t(Text::LayerOrder)))
            .child(
                field_row().gap_1().children(
                    [
                        (LayerOrder::Front, self.t(Text::BringToFront)),
                        (LayerOrder::Raise, self.t(Text::MoveForward)),
                        (LayerOrder::Lower, self.t(Text::MoveBackward)),
                        (LayerOrder::Back, self.t(Text::SendToBack)),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (order, title))| {
                        Button::new(("layer-order", i))
                            .small()
                            .compact()
                            .label(title)
                            .disabled(style.locked)
                            .on_click(cx.listener(move |s, _, w, cx| s.reorder_layer(order, w, cx)))
                    }),
                ),
            )
            .child(
                row()
                    .child(
                        Button::new("duplicate-object")
                            .small()
                            .compact()
                            .flex_1()
                            .icon(IconName::Copy)
                            .label(self.t(Text::Duplicate))
                            .on_click(cx.listener(|s, _, w, cx| s.duplicate(w, cx))),
                    )
                    .child(
                        Button::new("delete-object")
                            .small()
                            .compact()
                            .flex_1()
                            .ghost()
                            .icon(IconName::Delete)
                            .label(self.t(Text::Delete))
                            .disabled(style.locked)
                            .on_click(cx.listener(|s, _, w, cx| s.delete(w, cx))),
                    ),
            );
        content
    }
}
