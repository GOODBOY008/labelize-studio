use super::*;
use std::{path::Path, str::FromStr};
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TemplateLanguage {
    #[default]
    Zpl,
    Tspl,
    Epl,
    Cpcl,
    Dpl,
}
impl TemplateLanguage {
    pub const ALL: [Self; 5] = [Self::Zpl, Self::Tspl, Self::Epl, Self::Cpcl, Self::Dpl];
    pub fn from_template_path(path: &Path) -> Option<Self> {
        let stem = Path::new(path.file_stem()?);
        if !stem.extension()?.eq_ignore_ascii_case("tpl") {
            return None;
        }
        path.extension()?.to_str()?.parse().ok()
    }
    pub fn document_kind(self) -> crate::document::DocumentKind {
        use crate::document::DocumentKind;
        match self {
            Self::Zpl => DocumentKind::Zpl,
            Self::Tspl => DocumentKind::Tspl,
            Self::Epl => DocumentKind::Epl,
            Self::Cpcl => DocumentKind::Cpcl,
            Self::Dpl => DocumentKind::Dpl,
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zpl => "zpl",
            Self::Tspl => "tspl",
            Self::Epl => "epl",
            Self::Cpcl => "cpcl",
            Self::Dpl => "dpl",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Zpl => "ZPL",
            Self::Tspl => "TSPL/TSC",
            Self::Epl => "EPL2",
            Self::Cpcl => "CPCL",
            Self::Dpl => "DPL",
        }
    }
    pub fn supports_utf8(self) -> bool {
        matches!(self, Self::Zpl | Self::Tspl | Self::Cpcl)
    }
}
impl FromStr for TemplateLanguage {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "zpl" => Ok(Self::Zpl),
            "tspl" | "tsc" => Ok(Self::Tspl),
            "epl" | "epl2" => Ok(Self::Epl),
            "cpcl" => Ok(Self::Cpcl),
            "dpl" => Ok(Self::Dpl),
            _ => anyhow::bail!("Choose zpl, tspl, epl, cpcl or dpl"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemplateEncoding {
    #[default]
    #[serde(rename = "ascii")]
    Ascii,
    #[serde(rename = "utf-8")]
    Utf8,
}
impl TemplateEncoding {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ascii => "US-ASCII",
            Self::Utf8 => "UTF-8",
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrinterProfile {
    pub font: String,
    pub encoding: TemplateEncoding,
    /// Zero retains the continuous stock used by earlier exports.
    #[serde(skip_serializing_if = "continuous")]
    pub epl_gap_dots: u16,
}
fn continuous(dots: &u16) -> bool {
    *dots == 0
}
impl PrinterProfile {
    pub(crate) fn validate(&self, lang: TemplateLanguage) -> Result<()> {
        ensure!(
            lang != TemplateLanguage::Zpl,
            "Use printer_font for the ZPL font"
        );
        ensure!(
            lang == TemplateLanguage::Epl || self.epl_gap_dots == 0,
            "A label gap is only supported on the EPL profile"
        );
        ensure!(
            self.encoding == TemplateEncoding::Ascii || lang.supports_utf8(),
            "{}: unsupported device encoding {}",
            lang.name(),
            self.encoding.name()
        );
        ensure!(
            self.font.len() <= 64
                && self
                    .font
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "{}: invalid device font identifier",
            lang.name()
        );
        Ok(())
    }
}

impl DesignDocument {
    pub fn printer_profile(&self, language: TemplateLanguage) -> PrinterProfile {
        if language == TemplateLanguage::Zpl {
            PrinterProfile {
                font: self.printer_font.clone(),
                encoding: TemplateEncoding::Utf8,
                ..Default::default()
            }
        } else {
            self.printer_profiles
                .get(&language)
                .cloned()
                .unwrap_or_default()
        }
    }
    pub fn set_printer_profile(
        &mut self,
        language: TemplateLanguage,
        profile: PrinterProfile,
    ) -> Result<()> {
        if language == TemplateLanguage::Zpl {
            self.printer_font = profile.font;
        } else {
            profile.validate(language)?;
            if profile == PrinterProfile::default() {
                self.printer_profiles.remove(&language);
            } else {
                self.printer_profiles.insert(language, profile);
            }
        }
        self.version = self.portable_version();
        Ok(())
    }
}
