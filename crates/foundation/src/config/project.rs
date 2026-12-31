use super::params::AnalysisParams;
use crate::Result;
use fancy_regex::Regex;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct ProjectConfig {
    pub analysis: AnalysisParams,
    pub se_categories: BTreeMap<String, String>,
    pub nonverbal_patterns: Vec<Regex>,
    pub hash: String,
}

impl ProjectConfig {
    pub fn new(
        analysis: AnalysisParams,
        se_categories: BTreeMap<String, String>,
        hash: String,
    ) -> Result<Self> {
        Ok(Self {
            nonverbal_patterns: analysis.nonverbal.compile_patterns()?,
            analysis,
            se_categories,
            hash,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonverbal_patterns_match_whole_tokens() {
        let mut analysis = AnalysisParams::default();
        analysis.nonverbal.patterns = vec!["tap+|hm".into()];
        let project = ProjectConfig::new(analysis, BTreeMap::new(), String::new()).unwrap();
        let matches = |token| project.nonverbal_patterns[0].is_match(token).unwrap();
        assert!(matches("tapp"));
        assert!(matches("hm"));
        assert!(!matches("tapping"));
        assert!(!matches("ohm"));
    }
}
