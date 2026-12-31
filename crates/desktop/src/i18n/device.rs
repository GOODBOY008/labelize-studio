//! Format device facts only at display time. Both unknown and known
//! failures have already stopped the operation at the engine boundary.
use super::{Language, Text};
use labelize_printer_core::engine::protocol::{
    FieldRole, LocatedIssue, MarginInspection, MarginPolicy, MarginStatus,
};

fn sides<T: ToString>(values: &[T; 4]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" / ")
}

impl Language {
    pub(super) fn device_issues(self, issues: &[LocatedIssue]) -> String {
        issues
            .iter()
            .map(|issue| self.located_issue(issue))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn located_issue(self, problem: &LocatedIssue) -> String {
        let i = &problem.issue;
        if i.code == "studio.template" {
            return self.diagnostic(&i.detail);
        }
        let mut parts = Vec::new();
        if let Some(field) = problem.field {
            parts.push(self.format(Text::SourceField, &[("number", &field.to_string())]));
        }
        let quiet = match (
            i.code.as_str(),
            problem.object,
            i.actual,
            i.minimum,
            i.unit.as_deref(),
        ) {
            ("barcode.quiet_too_small", Some(n), Some(value), Some(min), Some("modules")) => {
                Some((n, value, min))
            }
            _ => None,
        };
        // The localized quiet-zone sentence already names the barcode.
        if let Some(role) = problem
            .role
            .filter(|role| quiet.is_none() || !matches!(role, FieldRole::Barcode))
        {
            parts.push(
                self.text(match role {
                    FieldRole::Text => Text::ObjectText,
                    FieldRole::Caption => Text::ReportCaption,
                    FieldRole::Barcode => Text::ReportBarcode,
                })
                .into(),
            );
        }
        if let Some(language) = i.language {
            parts.push(language.name().to_owned());
        }
        if let Some((number, actual, minimum)) = quiet {
            parts.insert(
                0,
                self.format(
                    Text::DeviceQuietIssue,
                    &[
                        ("number", &number.to_string()),
                        ("actual", &actual.to_string()),
                        ("minimum", &minimum.to_string()),
                    ],
                ),
            );
            return parts.join(" · ");
        }
        if let Some(number) = problem.object {
            parts.insert(
                0,
                self.format(Text::SourceObject, &[("number", &number.to_string())]),
            );
        } else if parts.is_empty() {
            parts.push(self.text(Text::DeviceDiagnostic).into());
        }
        let range = i.actual.is_some() && i.minimum.is_some() && i.maximum.is_some();
        let minimum = i.actual.is_some() && i.minimum.is_some();
        let key = match i.code.as_str() {
            "barcode.pdf417_columns" if range => Text::DevicePdfColumns,
            "barcode.pdf417_security" if range => Text::DevicePdfLevel,
            "barcode.leading_quiet" if minimum => Text::DeviceLeadingSpace,
            "barcode.top_margin" if minimum => Text::DeviceTopSpace,
            "barcode.sample_changed" => Text::DeviceReencode,
            "barcode.height_range" => Text::DiagnosticDplHeight,
            "device.resolution" => Text::DeviceDensity,
            "device.stock"
            | "device.inline_template"
            | "field.target"
            | "field.kind"
            | "font.target" => Text::DeviceTarget,
            "field.origin" => Text::DeviceFieldOrigin,
            "field.expression" => Text::DiagnosticMissingExpression,
            "field.size" => Text::DeviceFieldSize,
            "field.position_range" | "shape.range" => Text::DiagnosticDplPosition,
            "shape.extent" => Text::DeviceRectangle,
            "font.utf8" => Text::DiagnosticCjkProfile,
            "font.extent" | "font.size" => Text::DeviceTextSize,
            "text.alignment" => Text::DiagnosticZplWrappedAlign,
            "text.lines" | "text.block" => Text::DeviceTextLines,
            "template.canvas" => Text::DeviceCanvas,
            "template.no_variables" => Text::DiagnosticNoVariableFields,
            "template.unexpected_variable" => Text::DeviceFixedVariable,
            "barcode.empty" => Text::DiagnosticEmptyBarcode,
            "barcode.module_fit"
            | "barcode.module_invalid"
            | "barcode.object_width"
            | "barcode.object_height"
            | "barcode.extent" => Text::DiagnosticBarcodeFit,
            "barcode.module_unavailable" if i.actual.is_some() => Text::DevicePitch,
            "barcode.rotation" if i.actual.is_some() => Text::DeviceTurn,
            "barcode.caption_height" => Text::DeviceCaptionReserve,
            "barcode.guard_height" => Text::DiagnosticBarcodeHeight,
            "barcode.square_only" => Text::DeviceSquare,
            "barcode.encoding" | "field.encoding" => Text::DeviceSample,
            "device.gap" | "device.page_height" | "device.page_width" if range => {
                Text::DeviceTargetRange
            }
            "device.encoding" | "font.ascii" => Text::DiagnosticTemplateCharset,
            "field.reverse" => Text::DiagnosticReverseFields,
            "field.outside_media" | "field.bounds" | "field.region" | "font.placement" => {
                Text::DeviceBounds
            }
            "font.unknown" | "font.unavailable" => Text::DeviceUnsupportedFont,
            "font.caption_fit" | "caption.fit" => Text::DiagnosticDeviceCaption,
            "font.metrics" => Text::DiagnosticFontMetrics,
            "font.magnification" => Text::DiagnosticFontMagnification,
            "font.fit" => Text::DiagnosticSampleOverflow,
            "font.path" => Text::DiagnosticFontPath,
            "font.required" => Text::DiagnosticUnicodeFont,
            "text.height" => Text::DiagnosticZplTextHeight,
            "text.wrap" | "text.single_line" => Text::DiagnosticSingleLine,
            "template.writer"
            | "field.writer"
            | "template.directory"
            | "barcode.pitch_inconsistent" => Text::DeviceCannotWrite,
            _ => Text::DeviceLimit,
        };
        let value = |v: Option<i64>| v.map(|n| n.to_string()).unwrap_or_default();
        parts.push(self.format(
            key,
            &[
                ("actual", &value(i.actual)),
                ("minimum", &value(i.minimum)),
                ("maximum", &value(i.maximum)),
            ],
        ));
        if matches!(
            key,
            Text::DeviceLimit | Text::DeviceCannotWrite | Text::DeviceSample
        ) {
            parts.push(format!("{} · {}", i.code, i.detail));
        }
        parts.join(" · ")
    }

    fn margin_widths<T: ToString>(self, key: Text, widths: &[T; 4]) -> String {
        self.format(key, &[("widths", &sides(widths))])
    }

    pub fn margin_policy(self, policy: &MarginPolicy) -> Vec<String> {
        vec![
            self.text(Text::MarginOrder).into(),
            self.margin_widths(Text::MarginDesign, &policy.design_modules),
            self.margin_widths(Text::MarginEncoder, &policy.encoder_modules),
            match policy.inspection_modules {
                Some(widths) => self.margin_widths(Text::MarginProbe, &widths),
                None if policy.unchecked_reason.as_deref() == Some("quiet.not_required") => {
                    self.text(Text::MarginNone).into()
                }
                None => self.text(Text::MarginUnsupported).into(),
            },
        ]
    }

    pub(super) fn margin_observation(self, number: usize, check: &MarginInspection) -> String {
        use MarginStatus::*;
        let mut parts = vec![self.format(Text::SourceObject, &[("number", &number.to_string())])];
        if check.design_modules.is_some() || check.widths_dots.is_some() {
            parts.push(self.text(Text::MarginOrder).into());
        }
        if let Some(design) = check.design_modules {
            parts.push(self.margin_widths(Text::MarginDesign, &design));
        }
        parts.push(
            self.text(match check.status {
                NotRequired => Text::MarginNone,
                Unsupported => Text::MarginUnsupported,
                Failed => Text::MarginFailure,
                Intruded => Text::MarginIntruded,
                Clipped => Text::MarginClipped,
                Checked => Text::MarginInspected,
            })
            .into(),
        );
        if check.clipped && check.status == Intruded {
            parts.push(self.text(Text::MarginClipped).into());
        }
        if let Some(dots) = check.widths_dots {
            parts.push(self.margin_widths(Text::MarginPhysical, &dots));
        }
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Message;
    use labelize_printer_core::document::DocumentKind;
    use labelize_printer_core::engine::protocol::{DeviceFailure, DeviceIssue, DeviceSource};

    #[test]
    fn issue_text_follows_the_locale_without_parsing_the_fallback() {
        let mut failure = DeviceFailure {
            fallback: "Arbitrary engine wording".into(),
            issues: vec![LocatedIssue {
                source: DeviceSource::Template,
                object: Some(2),
                field: Some(1),
                role: Some(FieldRole::Barcode),
                issue: DeviceIssue {
                    code: "barcode.quiet_too_small".into(),
                    symbology: Some("code128".into()),
                    actual: Some(9),
                    minimum: Some(10),
                    maximum: None,
                    unit: Some("modules".into()),
                    language: Some(DocumentKind::Epl),
                    detail: "anything".into(),
                    disposition: "invalid".into(),
                },
            }],
        };
        let message = Message::from_error(&anyhow::Error::new(failure.clone()));
        let zh = message.display(Language::Chinese);
        assert!(zh.contains("对象 2 的条码静区为 9 个模块，至少需要 10 个模块"));
        assert!(zh.contains("字段 1"));
        assert_eq!(zh.matches("条码").count(), 1);
        let en = message.display(Language::English);
        assert!(en.contains("Object 2") && en.contains("9 modules") && en.contains("10 modules"));
        failure.issues[0].issue.detail = "Entirely different text".into();
        assert_eq!(Language::Chinese.device_issues(&failure.issues), zh);
        assert_eq!(Language::English.device_issues(&failure.issues), en);
        failure.issues[0].issue.code = "barcode.unknown_to_this_host".into();
        for lang in [Language::Chinese, Language::English] {
            let text = lang.device_issues(&failure.issues);
            assert!(
                text.contains("barcode.unknown_to_this_host")
                    && text.contains("Entirely different text")
            );
        }
    }

    #[test]
    fn pdf_limits_come_from_the_issue_even_when_a_printer_changes() {
        let mut issue = LocatedIssue {
            source: DeviceSource::Template,
            object: Some(4),
            field: Some(2),
            role: Some(FieldRole::Barcode),
            issue: DeviceIssue {
                code: "barcode.pdf417_columns".into(),
                symbology: Some("pdf417".into()),
                actual: Some(31),
                minimum: Some(5),
                maximum: Some(27),
                unit: Some("columns".into()),
                language: Some(DocumentKind::Tspl),
                detail: "arbitrary text".into(),
                disposition: "invalid".into(),
            },
        };
        for lang in [Language::Chinese, Language::English] {
            let message = lang.located_issue(&issue);
            for value in ["PDF417", "31", "5", "27"] {
                assert!(message.contains(value), "{message}");
            }
            assert!(!message.contains("arbitrary"));
        }
        issue.issue.minimum = None;
        let text = Language::Chinese.located_issue(&issue);
        assert!(text.contains("barcode.pdf417_columns") && text.contains("arbitrary text"));
    }

    #[test]
    fn native_padding_does_not_imply_an_inspection() {
        let mut m = MarginInspection {
            status: MarginStatus::NotRequired,
            design_modules: Some([2; 4]),
            reason: Some("quiet.not_required".into()),
            widths_dots: None,
            clipped: false,
        };
        let zh = Language::Chinese.margin_observation(2, &m);
        assert!(zh.contains("2 / 2 / 2 / 2") && zh.contains("无需额外检查"));
        m.status = MarginStatus::Intruded;
        m.widths_dots = Some([0, 30, 0, 30]);
        m.clipped = true;
        let en = Language::English.margin_observation(2, &m);
        assert!(en.contains("0 / 30 / 0 / 30") && en.contains("Ink") && en.contains("clipped"));
    }
}
