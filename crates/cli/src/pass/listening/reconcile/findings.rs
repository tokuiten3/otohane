use super::*;
use crate::pass::listening::{
    attest::{MixAttestation, MixSectionStatus, MIX_ATTESTATION_SCHEMA},
    enum_value, receipt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Category {
    Cut,
    Gap,
    Click,
    Retake,
    Noise,
    Se,
    Level,
    Missing,
    Other,
}

impl Category {
    pub(super) fn preference(self) -> bool {
        matches!(self, Self::Gap | Self::Level)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Severity {
    High,
    Mid,
    Low,
}

pub(super) struct Independence {
    evidence: BTreeSet<String>,
    pub(super) models: BTreeSet<String>,
    pub(super) covered: Vec<Frames>,
    pub(super) sections: BTreeMap<String, Frames>,
}

#[derive(Default)]
pub(super) struct ParsedFile {
    pub(super) pack_sha256: Option<String>,
    pub(super) independent: Option<Independence>,
    pub(super) unknown_sections: Vec<String>,
    pub(super) findings: Vec<ParsedFinding>,
}

impl ParsedFile {
    pub(super) fn claims(&self) -> io::Result<String> {
        let mut findings: Vec<_> = self
            .findings
            .iter()
            .map(|finding| {
                let tenths = |time: Option<f64>| time.map(|time| (time * 10.0).round() as i64);
                let detail: Vec<_> = finding.detail.split_whitespace().collect();
                let section = finding.section.as_ref();
                (
                    section.map(|section| &section.id),
                    tenths(finding.program_seconds),
                    tenths(section.and_then(|section| section.seconds)),
                    finding.category,
                    finding.severity,
                    detail.concat(),
                )
            })
            .collect();
        findings.sort();
        let bytes = serde_json::to_vec(&(findings, &self.unknown_sections)).map_err(invalid)?;
        Ok(sha256_hex(bytes))
    }

    pub(super) fn keys(&self, claims: &str) -> BTreeSet<String> {
        let kind = if self.independent.is_some() {
            "answer"
        } else {
            "reference"
        };
        let mut keys: BTreeSet<_> = (!self.findings.is_empty())
            .then(|| format!("{kind}:{claims}"))
            .into_iter()
            .collect();
        keys.extend(self.independent.iter().flat_map(|i| &i.evidence).cloned());
        keys
    }
}

pub(super) struct SectionRef {
    pub(super) id: String,
    pub(super) seconds: Option<f64>,
}

pub(super) struct ParsedFinding {
    pub(super) source_id: String,
    pub(super) model: Option<String>,
    pub(super) section: Option<SectionRef>,
    pub(super) program_seconds: Option<f64>,
    pub(super) category: Category,
    pub(super) severity: Severity,
    pub(super) detail: String,
}

fn parse_time_deciseconds(text: &str) -> Option<u64> {
    let (minutes, second_fraction) = text.split_once(':')?;
    let (seconds, fraction) = second_fraction.split_once('.')?;
    if seconds.len() != 2
        || fraction.len() != 1
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
    {
        return None;
    }
    let seconds: u64 = seconds.parse().ok()?;
    if seconds >= 60 {
        return None;
    }
    let minutes: u64 = minutes.parse().ok()?;
    minutes
        .checked_mul(600)?
        .checked_add(seconds * 10 + fraction.parse::<u64>().ok()?)
}

fn required<'a>(item: &'a Value, key: &str) -> io::Result<&'a str> {
    item.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid(format!("finding missing {key}")))
}

fn labels(category: &str, severity: &str) -> io::Result<(Category, Severity)> {
    Ok((
        enum_value(category)
            .ok_or_else(|| invalid(format!("unknown finding category {category}")))?,
        enum_value(severity)
            .ok_or_else(|| invalid(format!("unknown finding severity {severity}")))?,
    ))
}

fn parse_attestation(
    doc: Value,
    source_id: &str,
    path: &Path,
    build: &Build<'_>,
) -> io::Result<ParsedFile> {
    let att: MixAttestation = serde_json::from_value(doc).map_err(invalid)?;
    if att.build_id != build.mix.build_id
        || att.mix_sha256 != build.mix.mix_sha.to_hex()
        || build
            .pack_sha256
            .as_ref()
            .is_some_and(|sha| *sha != att.pack_sha256)
    {
        return Err(invalid(format!(
            "mix attestation {} belongs to another build or pack",
            path.display()
        )));
    }
    let mut file = ParsedFile {
        pack_sha256: Some(att.pack_sha256.clone()),
        ..ParsedFile::default()
    };
    if att.authority.is_independent() {
        let proof = receipt::verify_mix(&receipt::root_for(path), &att, &build.mix.path)?;
        let heard = att
            .sections
            .iter()
            .filter(|section| section.status != MixSectionStatus::Unknown);
        file.independent = Some(Independence {
            covered: heard
                .filter_map(|section| proof.sections.get(&section.section_id).copied())
                .collect(),
            evidence: proof.listeners,
            models: proof.models,
            sections: proof.sections,
        });
    }
    for section in &att.sections {
        match section.status {
            MixSectionStatus::Unknown => file.unknown_sections.push(section.section_id.clone()),
            MixSectionStatus::Pass if !section.findings.is_empty() => {
                return Err(invalid(format!(
                    "section {} is pass but has findings",
                    section.section_id
                )));
            }
            _ => {}
        }
    }
    let model = (!att.models.is_empty()).then(|| att.models.join("+"));
    for f in att.findings {
        let (category, severity) = labels(&f.category, &f.severity)?;
        file.findings.push(ParsedFinding {
            source_id: source_id.into(),
            model: model.clone(),
            section: Some(SectionRef {
                id: f.section_id,
                seconds: Some(f.section_time_seconds),
            }),
            program_seconds: Some(f.program_time_seconds),
            category,
            severity,
            detail: f.detail,
        });
    }
    Ok(file)
}

pub(super) fn parse(path: &Path, build: &Build<'_>) -> io::Result<ParsedFile> {
    let bytes = read(path)?;
    let source_id = sha256_hex(&bytes);
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(doc) if doc.get("schema").and_then(Value::as_str) == Some(MIX_ATTESTATION_SCHEMA) => {
            parse_attestation(doc, &source_id, path, build)
        }
        Ok(doc) => parse_json(doc, &source_id, path, build),
        Err(_) => parse_text(&bytes, &source_id, path),
    }
}

fn parse_json(
    doc: Value,
    source_id: &str,
    path: &Path,
    build: &Build<'_>,
) -> io::Result<ParsedFile> {
    let mut file = ParsedFile::default();
    let Some(items) = doc.get("findings").and_then(Value::as_array) else {
        return Err(invalid(
            "findings JSON must be otohane.mix-attestation.v1 or contain a findings array",
        ));
    };
    for (key, expected) in [
        ("build_id", Some(build.mix.build_id.clone())),
        ("mix_sha256", Some(build.mix.mix_sha.to_hex())),
        ("pack_sha256", build.pack_sha256.clone()),
    ] {
        let claimed = doc.get(key).and_then(Value::as_str);
        if claimed.is_some() && expected.is_some() && claimed != expected.as_deref() {
            return Err(invalid(format!(
                "findings {} have another {key}",
                path.display()
            )));
        }
    }
    let seconds = |item: &Value, key: &str| item.get(key).and_then(Value::as_f64);
    let default_model = doc.get("model").and_then(Value::as_str);
    for item in items {
        let (category, severity) =
            labels(required(item, "category")?, required(item, "severity")?)?;
        let local = seconds(item, "section_time_seconds")
            .or_else(|| seconds(item, "time_seconds"))
            .or_else(|| seconds(item, "time_deciseconds").map(|time| time / 10.0));
        let section = item
            .get("section_id")
            .and_then(Value::as_str)
            .map(|id| SectionRef {
                id: id.to_owned(),
                seconds: local,
            });
        let model = item
            .get("model")
            .and_then(Value::as_str)
            .or(default_model)
            .map(str::to_owned);
        file.findings.push(ParsedFinding {
            source_id: source_id.to_owned(),
            model,
            program_seconds: seconds(item, "program_time_seconds")
                .or(local.filter(|_| section.is_none())),
            section,
            category,
            severity,
            detail: required(item, "detail")?.to_owned(),
        });
    }
    Ok(file)
}

fn parse_text(bytes: &[u8], source_id: &str, path: &Path) -> io::Result<ParsedFile> {
    let mut file = ParsedFile::default();
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("findings must be UTF-8"))?;
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (part, deciseconds, category, severity, detail) =
            parse_text_line(line).ok_or_else(|| {
                invalid(format!(
                    "findings {} line {} is not `partN | M:SS.d | category | severity | detail`",
                    path.display(),
                    index + 1
                ))
            })?;
        file.findings.push(ParsedFinding {
            source_id: source_id.to_owned(),
            model: None,
            section: Some(SectionRef {
                id: format!("part{part}"),
                seconds: Some(deciseconds as f64 / 10.0),
            }),
            program_seconds: None,
            category,
            severity,
            detail: detail.to_owned(),
        });
    }
    if file.findings.is_empty() {
        return Err(invalid(format!(
            "findings {} has no finding",
            path.display()
        )));
    }
    Ok(file)
}

fn parse_text_line(line: &str) -> Option<(usize, u64, Category, Severity, &str)> {
    let mut fields = line.splitn(5, '|').map(str::trim);
    Some((
        fields.next()?.strip_prefix("part")?.parse().ok()?,
        parse_time_deciseconds(fields.next()?)?,
        enum_value(fields.next()?)?,
        enum_value(fields.next()?)?,
        fields.next().filter(|detail| !detail.is_empty())?,
    ))
}
