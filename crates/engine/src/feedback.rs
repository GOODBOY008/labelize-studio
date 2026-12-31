//! Add design provenance without interpreting the SDK's English diagnostics.
use super::{execute_with_feedback, identity};
use crate::document::DocumentKind;
use crate::engine::protocol::{
    DeviceFailure, DeviceSource, FieldRole, LocatedIssue, Operation, Response,
};

#[derive(Clone, Copy)]
pub(crate) struct Location {
    pub source: DeviceSource,
    pub language: Option<DocumentKind>,
    pub object: Option<usize>,
    pub field: Option<usize>,
    pub role: Option<FieldRole>,
}

impl Location {
    pub(crate) fn device() -> Self {
        Self {
            source: DeviceSource::Device,
            language: None,
            object: None,
            field: None,
            role: None,
        }
    }

    /// Preserve application-level problems when the same design also
    /// contains SDK failures. They are never interpreted as device rules.
    pub(crate) fn application(self, detail: String) -> LocatedIssue {
        LocatedIssue {
            source: self.source,
            object: self.object,
            field: self.field,
            role: self.role,
            issue: crate::engine::protocol::DeviceIssue {
                code: "studio.template".into(),
                disposition: "invalid".into(),
                language: self.language,
                symbology: None,
                actual: None,
                minimum: None,
                maximum: None,
                unit: None,
                detail,
            },
        }
    }

    pub(crate) fn attach(self, error: anyhow::Error) -> anyhow::Error {
        let Some(original) = error.downcast_ref::<labelize::native::DeviceIssue>() else {
            return error;
        };
        let mut issue: crate::engine::protocol::DeviceIssue =
            match serde_json::to_value(original).and_then(serde_json::from_value) {
                Ok(value) => value,
                Err(e) => return anyhow::Error::new(e).context("Invalid device diagnostic"),
            };
        issue.language = issue.language.or(self.language);
        let issues = vec![LocatedIssue {
            source: self.source,
            object: self.object,
            field: self.field,
            role: self.role,
            issue,
        }];
        DeviceFailure {
            issues,
            fallback: format!("{error:#}"),
        }
        .into()
    }
}

pub fn respond(operation: Operation, feedback: bool) -> Response {
    match execute_with_feedback(operation, feedback) {
        Ok(value) => Response {
            engine: identity(),
            result: Some(value),
            error: None,
            device_issues: vec![],
        },
        Err(error) => {
            let mut device_issues = vec![];
            let error = Location::device().attach(error);
            let mut fallback = format!("{error:#}");
            if feedback {
                if let Some(failure) = error.downcast_ref::<DeviceFailure>() {
                    match failure.validate() {
                        Ok(()) => device_issues.clone_from(&failure.issues),
                        Err(e) => fallback = e.to_string(),
                    }
                }
            }
            Response {
                engine: identity(),
                result: None,
                error: Some(fallback),
                device_issues,
            }
        }
    }
}

impl Location {
    pub(crate) fn design(index: usize) -> Self {
        Self {
            object: Some(index),
            source: DeviceSource::Design,
            role: Some(FieldRole::Barcode),
            ..Self::device()
        }
    }

    pub(crate) fn template(
        doc: &crate::design::DesignDocument,
        language: DocumentKind,
        index: usize,
        caption: bool,
    ) -> Self {
        let object = &doc.objects[index - 1];
        let role = if caption {
            Some(FieldRole::Caption)
        } else if object.kind.is_barcode() {
            Some(FieldRole::Barcode)
        } else if object.kind == crate::design::ObjectKind::Text {
            Some(FieldRole::Text)
        } else {
            None
        };
        let field = object.variable.then(|| {
            // Count source fields even if a prior sample was rejected and
            // therefore contributed no bytes to the output directory.
            1 + usize::from(caption)
                + doc.objects[..index - 1]
                    .iter()
                    .filter(|o| o.style.visible && o.variable)
                    .map(|o| {
                        1 + usize::from(
                            o.kind.is_barcode() && !o.kind.is_matrix() && o.style.human_readable,
                        )
                    })
                    .sum::<usize>()
        });
        Self {
            source: DeviceSource::Template,
            language: Some(language),
            object: Some(index),
            field,
            role,
        }
    }
}
