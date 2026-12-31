//! Optional device facts. A failure can never authorize an output, even if
//! the running application has never seen its reason or unit before.
use super::{BodyStatus, DocumentKind, FieldRole, Identity};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub const DEVICE_FEEDBACK_V1: &str = "device_feedback_v1";
pub const MAX_DEVICE_DETAILS: usize = 1024 * 1024;

impl Identity {
    pub fn supports_device_feedback(&self) -> bool {
        self.supports_device_capabilities()
            && self.supports_bound_output()
            && self.capabilities.iter().any(|s| s == DEVICE_FEEDBACK_V1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceIssue {
    pub code: String,
    pub disposition: String,
    pub language: Option<DocumentKind>,
    pub symbology: Option<String>,
    pub actual: Option<i64>,
    pub minimum: Option<i64>,
    pub maximum: Option<i64>,
    pub unit: Option<String>,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceSource {
    Design,
    Template,
    Device,
}

/// Object and field numbers start at one. Keep absent identities absent.
/// The same variable name can be used by several objects and captions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocatedIssue {
    pub source: DeviceSource,
    pub object: Option<usize>,
    pub field: Option<usize>,
    pub role: Option<FieldRole>,
    pub issue: DeviceIssue,
}

#[derive(Clone, Debug)]
pub struct DeviceFailure {
    pub issues: Vec<LocatedIssue>,
    pub fallback: String,
}

impl std::fmt::Display for DeviceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.fallback)
    }
}
impl std::error::Error for DeviceFailure {}

fn token(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl DeviceFailure {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=256).contains(&self.issues.len())
                && self.fallback.len() <= MAX_DEVICE_DETAILS
                && serde_json::to_vec(&self.issues)?.len() <= MAX_DEVICE_DETAILS,
            "Excessive device details"
        );
        for item in &self.issues {
            let i = &item.issue;
            ensure!(
                item.object.is_none_or(|n| (1..=100).contains(&n))
                    && item.field.is_none_or(|n| n > 0 && n <= 2048)
                    && token(&i.code)
                    && token(&i.disposition)
                    && i.unit.as_deref().is_none_or(token)
                    && i.symbology.as_deref().is_none_or(token)
                    && i.minimum.zip(i.maximum).is_none_or(|(min, max)| min <= max),
                "Invalid device issue"
            );
        }
        Ok(())
    }
}

/// All four sides are left, top, right, bottom in symbol-local modules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarginPolicy {
    pub symbology: String,
    pub design_modules: [u16; 4],
    pub encoder_modules: [u16; 4],
    pub inspection_modules: Option<[u16; 4]>,
    pub unchecked_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarginStatus {
    NotRequired,
    Unsupported,
    Checked,
    Intruded,
    Clipped,
    Failed,
}

/// One actual occurrence, in physical paper dots. A bitmap uses its
/// supplied mask. An omitted field has neither a mask nor a margin policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarginInspection {
    pub status: MarginStatus,
    pub reason: Option<String>,
    pub widths_dots: Option<[i64; 4]>,
    pub clipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_modules: Option<[u16; 4]>,
}

impl MarginInspection {
    pub(super) fn validate(&self, body: BodyStatus, intrusion: bool) -> Result<()> {
        use MarginStatus::*;
        let widths = self.widths_dots;
        let inspected = matches!(self.status, Checked | Intruded | Clipped);
        ensure!(
            inspected == widths.is_some()
                && widths.is_none_or(|w| w.iter().all(|d| (0..=32000).contains(d)))
                && self.reason.as_deref().is_none_or(token)
                && (self.status == Checked) == self.reason.is_none()
                && (!self.clipped || matches!(self.status, Clipped | Intruded))
                && (self.status != Clipped || self.clipped)
                && (self.status != Failed || body == BodyStatus::Missing)
                && (self.status != Checked
                    || (body != BodyStatus::Missing && widths != Some([0; 4])))
                && (self.status == Failed || (self.status == Intruded) == intrusion),
            "Inconsistent barcode margin evidence"
        );
        Ok(())
    }
}

impl super::Response {
    pub(crate) fn into_result(self, feedback: bool) -> Result<serde_json::Value> {
        if !self.device_issues.is_empty() {
            ensure!(
                feedback && self.result.is_none(),
                "Unexpected or conflicting device diagnostics"
            );
            let failure = DeviceFailure {
                issues: self.device_issues,
                fallback: self
                    .error
                    .ok_or_else(|| anyhow::anyhow!("Missing device failure"))?,
            };
            failure.validate()?;
            return Err(failure.into());
        }
        if let Some(error) = self.error {
            anyhow::bail!("{error}");
        }
        self.result
            .ok_or_else(|| anyhow::anyhow!("Engine response has no result"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::protocol::Response;

    fn problem() -> LocatedIssue {
        LocatedIssue {
            source: DeviceSource::Template,
            object: Some(2),
            field: Some(1),
            role: Some(FieldRole::Barcode),
            issue: DeviceIssue {
                code: "future.device_reason".into(),
                disposition: "future".into(),
                language: Some(DocumentKind::Zpl),
                symbology: Some("code128".into()),
                actual: None,
                minimum: None,
                maximum: None,
                unit: None,
                detail: "Technical details".into(),
            },
        }
    }

    #[test]
    fn unknown_issues_reject_and_conflicting_responses_never_succeed() {
        let reply = || Response {
            engine: Identity {
                protocol: 1,
                labelize_version: "1.0.0".into(),
                revision: 1,
                target: "test".into(),
                capabilities: vec![],
                design_versions: vec![],
            },
            result: None,
            error: Some("Replacement wording".into()),
            device_issues: vec![problem()],
        };
        let err = reply().into_result(true).unwrap_err();
        assert_eq!(
            err.downcast_ref::<DeviceFailure>().unwrap().issues,
            [problem()]
        );
        assert!(reply().into_result(false).is_err());
        let mut mixed = reply();
        mixed.result = Some(serde_json::json!({"written":true}));
        assert!(mixed.into_result(true).is_err());
        let mut malformed = reply();
        malformed.device_issues[0].object = Some(0);
        assert!(malformed.into_result(true).is_err());
    }

    #[test]
    fn device_report_limits_are_inclusive_and_do_not_poison_later_requests() {
        let mut report = DeviceFailure {
            issues: vec![problem(); 256],
            fallback: "unavailable".into(),
        };
        report.validate().unwrap();
        report.issues.push(problem());
        assert!(report.validate().is_err());
        report.issues.truncate(1);
        let spare = MAX_DEVICE_DETAILS - serde_json::to_vec(&report.issues).unwrap().len();
        report.issues[0].issue.detail.push_str(&"x".repeat(spare));
        report.validate().unwrap();
        report.issues[0].issue.detail.push('x');
        assert!(report.validate().is_err());
        report.issues = vec![problem()];
        report.fallback = "x".repeat(MAX_DEVICE_DETAILS);
        report.validate().unwrap();
        report.fallback.push('x');
        assert!(report.validate().is_err());
        report.fallback.clear();
        report.validate().unwrap();
    }

    #[test]
    fn margin_evidence_is_not_inferred_from_zero_or_a_missing_symbol() {
        let mut m = MarginInspection {
            status: MarginStatus::Checked,
            reason: None,
            widths_dots: Some([0, 20, 0, 20]),
            clipped: false,
            design_modules: None,
        };
        m.validate(BodyStatus::Intact, false).unwrap();
        assert!(m.validate(BodyStatus::Missing, false).is_err());
        assert!(m.validate(BodyStatus::Intact, true).is_err());
        m.widths_dots = Some([0; 4]);
        assert!(m.validate(BodyStatus::Intact, false).is_err());
        m.status = MarginStatus::NotRequired;
        m.reason = Some("quiet.not_required".into());
        assert!(m.validate(BodyStatus::Intact, false).is_err());
        m.widths_dots = None;
        m.validate(BodyStatus::Intact, false).unwrap();
    }
}
