use crate::design::TemplateLanguage;
pub type TemplateValues = std::collections::BTreeMap<String, String>;
use serde::{Deserialize, Serialize};

pub const FILLED_JOB: &str = "filled.job";
pub const TEMPLATE_REPORT: &str = "template.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct TemplateRecord {
    pub language: TemplateLanguage,
    pub values: TemplateValues,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TemplateProblem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub fields: Vec<String>,
    pub object: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<crate::engine::protocol::FieldRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_bytes: Option<std::ops::Range<usize>>,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TemplateReport {
    #[serde(skip)]
    pub overflow: Vec<(usize, usize, String)>,
    pub fields: Vec<String>,
    pub problems: Vec<TemplateProblem>,
}
