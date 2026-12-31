use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use otohane_io::snapshot::hash_path;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    ensure_output_writable,
    facts::{self, Authority, Confidence, DropFact, FactClass, FactStore, FACTS_SCHEMA},
    log_check::{verify_log, LogReport, MediaSpec},
    normalized_hash,
    pack::{DropPack, MixPack, DROP_PACK_SCHEMA, MIX_PACK_SCHEMA},
    publish_json_bytes_exclusive,
    receipt::{self, Kind, ReceiptDraft},
    reject_input_output_collision,
    rollout::answer_json,
    waveform::LOG_VERIFIED_NCC_MIN,
    Frames,
};
use crate::commands::cli_args::ArgCursor;
use crate::pass::{destinations::resolve_path_lexically, read};
use crate::util::{invalid, sha256_hex};

pub(crate) const MIX_ATTESTATION_SCHEMA: &str = "otohane.mix-attestation.v1";

pub(crate) const HELP: &str = "\
otohane attest --pack DIR --log JSONL [--log JSONL ...] [--verdicts FILE] --out FILE [--merge-cache FILE] [--waveform-ncc-min FLOAT] [--json]
otohane attest --pack DIR --verdicts FILE [--owner-confirm] --out FILE [--merge-cache FILE] [--json]
otohane attest --pack DIR --log JSONL [--log JSONL ...] --diagnose [--waveform-ncc-min FLOAT] [--json]

attest は聴取パックと回答を照合して証跡を保存します。外部送信は行いません。
  --log FILE           Astra は全レートの波形と compaction == 0 を検証します。
                       Antigravity は波形の代わりに WAV の media_sha256_prefix128、尺、トークン増分を照合します。
                       どちらも全編の網羅を確認し、
                       同じログの最終回答（pack_sha256 を含む JSON）と判定の一致を検証し log_verified を付与。
                       回答や判定に model があれば、ログに記録された唯一のモデル名と一致する必要があります
  --verdicts FILE      判定 JSON。--log 指定時は省略でき、省略時はログの最終回答から組み立てます
  --owner-confirm      本人の直接聴取確認（--log と排他）。owner_confirmed を付与
  （どちらも省略時）   自己申告として authority: attested で保存（公開 build の確定には使えない）
  --merge-cache FILE   drop パック時、既存の区間キャッシュと受領記録を引き継いで出力。置き換えた過去の証跡は
                       history に残します。--out には別のパスを指定します
  --diagnose           照合結果だけを返し、証跡は保存しません（--out と併用不可）
  --waveform-ncc-min   0.99 以上の値だけが証跡に使えます。0.99 未満は診断のみ（--out と併用不可）

--out は新しいパスか、同じ内容のファイルがあるパスを指定します。
independent な証跡は <stem>.receipts/ に受領記録（パック・判定・ログの写し）を残し、check / build が毎回再検証します。
ログには音声そのものが含まれます。受領記録は公開リポジトリへ入れないでください。";

pub(super) trait Answer: DeserializeOwned + Serialize {
    type Item: Clone + PartialEq;
    fn pack_sha256(&self) -> &str;
    fn model(&self) -> Option<&str>;
    fn items(&self) -> &[Self::Item];
    fn id(item: &Self::Item) -> &str;
    fn assemble(pack_sha256: &str, items: Vec<Self::Item>) -> Self;
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DropAnswer {
    pack_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    verdicts: Vec<DropVerdict>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DropVerdict {
    item_id: String,
    segment_id: String,
    source_range: Frames,
    clip_wav_sha256: String,
    class: FactClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heard_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confidence: Option<Confidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl Answer for DropAnswer {
    type Item = DropVerdict;
    fn pack_sha256(&self) -> &str {
        &self.pack_sha256
    }
    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
    fn items(&self) -> &[DropVerdict] {
        &self.verdicts
    }
    fn id(item: &DropVerdict) -> &str {
        &item.item_id
    }
    fn assemble(pack_sha256: &str, verdicts: Vec<DropVerdict>) -> Self {
        Self {
            pack_sha256: pack_sha256.into(),
            model: None,
            verdicts,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MixAnswer {
    pack_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    sections: Vec<MixSectionVerdict>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixSectionVerdict {
    pub section_id: String,
    pub status: MixSectionStatus,
    pub findings: Vec<MixFindingInput>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MixSectionStatus {
    Pass,
    Findings,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixFindingInput {
    pub time_seconds: f64,
    pub category: String,
    pub severity: String,
    pub detail: String,
}

impl Answer for MixAnswer {
    type Item = MixSectionVerdict;
    fn pack_sha256(&self) -> &str {
        &self.pack_sha256
    }
    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
    fn items(&self) -> &[MixSectionVerdict] {
        &self.sections
    }
    fn id(item: &MixSectionVerdict) -> &str {
        &item.section_id
    }
    fn assemble(pack_sha256: &str, sections: Vec<MixSectionVerdict>) -> Self {
        Self {
            pack_sha256: pack_sha256.into(),
            model: None,
            sections,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixAttestation {
    pub schema: String,
    pub pack_sha256: String,
    pub build_id: String,
    pub mix_sha256: String,
    pub authority: Authority,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_sha256s: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Value>,
    pub sections: Vec<MixSectionVerdict>,
    pub findings: Vec<NormalizedMixFinding>,
}

impl MixAttestation {
    pub(super) fn same_claims(&self, other: &Self) -> io::Result<bool> {
        let claims = |attestation: &Self| {
            serde_json::to_value(Self {
                verification: None,
                ..attestation.clone()
            })
            .map_err(invalid)
        };
        Ok(claims(self)? == claims(other)?)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NormalizedMixFinding {
    pub section_id: String,
    pub section_time_seconds: f64,
    pub program_time_seconds: f64,
    pub program_frame: u64,
    pub category: String,
    pub severity: String,
    pub detail: String,
}

pub(super) struct Accepted<I> {
    pub authority: Authority,
    pub verdicts_sha256: String,
    pub verdicts: Vec<u8>,
    pub declared_model: Option<String>,
    pub items: Vec<(I, Vec<usize>)>,
    pub reports: Vec<LogReport>,
    min_ncc: f64,
}

impl<I> Accepted<I> {
    fn models(&self) -> Vec<String> {
        if self.reports.is_empty() {
            return self.declared_model.iter().cloned().collect();
        }
        let distinct: BTreeSet<_> = self.reports.iter().flat_map(|r| &r.models).collect();
        distinct.into_iter().cloned().collect()
    }

    fn log_sha256s(&self) -> Vec<String> {
        self.reports.iter().map(|r| r.log_sha256.clone()).collect()
    }

    fn verification(&self) -> io::Result<Option<Value>> {
        (!self.reports.is_empty())
            .then(|| verification(self.min_ncc, &self.reports))
            .transpose()
    }
}

fn verification(min_ncc: f64, reports: &[LogReport]) -> io::Result<Value> {
    Ok(json!({
        "waveform_ncc_min": min_ncc,
        "proves": "content_heard",
        "does_not_prove": "stereo_image_or_channel_balance",
        "logs": serde_json::to_value(reports).map_err(invalid)?,
    }))
}

pub(super) struct Subject {
    pub pack_sha256: String,
    pub media: Vec<MediaSpec>,
    pub item_media: BTreeMap<String, String>,
}

pub(super) enum Witness {
    Declared,
    Owner,
    Logs { paths: Vec<PathBuf>, min_ncc: f64 },
}

impl Witness {
    fn authority(&self) -> Authority {
        match self {
            Self::Declared => Authority::Attested,
            Self::Owner => Authority::OwnerConfirmed,
            Self::Logs { .. } => Authority::LogVerified,
        }
    }

    fn paths(&self) -> &[PathBuf] {
        match self {
            Self::Logs { paths, .. } => paths,
            _ => &[],
        }
    }

    fn min_ncc(&self) -> f64 {
        match self {
            Self::Logs { min_ncc, .. } => *min_ncc,
            _ => LOG_VERIFIED_NCC_MIN,
        }
    }
}

fn answered<'a, A: Answer>(
    answer: &'a A,
    subject: &Subject,
) -> io::Result<BTreeMap<&'a str, &'a A::Item>> {
    if normalized_hash(answer.pack_sha256())? != subject.pack_sha256 {
        return Err(invalid("verdicts pack_sha256 does not match pack"));
    }
    let mut items = BTreeMap::new();
    for item in answer.items() {
        let id = A::id(item);
        if !subject.item_media.contains_key(id) {
            return Err(invalid(format!("foreign verdict item {id}")));
        }
        if items.insert(id, item).is_some() {
            return Err(invalid(format!("duplicate verdict item {id}")));
        }
    }
    Ok(items)
}

fn bind_answer<A: Answer>(report: &LogReport, subject: &Subject) -> io::Result<A> {
    let fail = |reason: String| {
        invalid(format!(
            "independent log verification failed: {reason} (log {})",
            report.log_sha256
        ))
    };
    let problems = report.problems();
    if !problems.is_empty() {
        return Err(fail(problems.join(", ")));
    }
    let body = report
        .final_answer
        .as_deref()
        .ok_or_else(|| fail("missing_final_answer".into()))?;
    let answer: A = serde_json::from_str(answer_json(body))
        .map_err(|error| fail(format!("unbound_answer({error})")))?;
    let items =
        answered(&answer, subject).map_err(|error| fail(format!("unbound_answer({error})")))?;
    if items.is_empty() {
        return Err(fail("unbound_answer(no items)".into()));
    }
    if let Some(model) = answer
        .model()
        .filter(|model| !report.models.contains(*model))
    {
        return Err(fail(format!(
            "model_mismatch(answer {model:?}, log {:?})",
            report.models
        )));
    }
    for id in items.keys() {
        let media = &subject.item_media[*id];
        if !report.covers(media) {
            let ratio = report
                .media
                .iter()
                .find(|m| &m.media_id == media)
                .map_or(0.0, |m| m.coverage_ratio);
            return Err(fail(format!("incomplete_coverage({media}:{ratio:.3})")));
        }
    }
    Ok(answer)
}

fn verify_logs(witness: &Witness, media: &[MediaSpec]) -> io::Result<Vec<LogReport>> {
    let mut seen = BTreeSet::new();
    witness
        .paths()
        .iter()
        .map(|path| {
            let report = verify_log(path, media, witness.min_ncc())?;
            if report.replay_keys().any(|key| !seen.insert(key)) {
                return Err(invalid("the same --log was supplied twice"));
            }
            Ok(report)
        })
        .collect()
}

pub(super) fn accept<A: Answer>(
    subject: &Subject,
    verdicts: Option<&[u8]>,
    witness: &Witness,
) -> io::Result<Accepted<A::Item>> {
    if subject.media.is_empty() || subject.item_media.is_empty() {
        return Err(invalid("no_media: this pack has nothing to attest"));
    }
    let reports = verify_logs(witness, &subject.media)?;
    let mut spoken: BTreeMap<String, (A::Item, Vec<usize>)> = BTreeMap::new();
    for (index, report) in reports.iter().enumerate() {
        let answer: A = bind_answer(report, subject)?;
        for item in answer.items() {
            let id = A::id(item);
            match spoken.get_mut(id) {
                Some((known, sources)) if known == item => sources.push(index),
                Some(_) => {
                    return Err(invalid(format!("logs disagree on verdict item {id}")));
                }
                None => {
                    spoken.insert(id.into(), (item.clone(), vec![index]));
                }
            }
        }
    }
    let verdicts = match verdicts {
        Some(bytes) => bytes.to_vec(),
        None if reports.is_empty() => return Err(invalid("--verdicts is required without --log")),
        None => {
            let items = spoken.values().map(|(item, _)| item.clone()).collect();
            serde_json::to_vec_pretty(&A::assemble(&subject.pack_sha256, items)).map_err(invalid)?
        }
    };
    let declared: A = serde_json::from_slice(&verdicts).map_err(invalid)?;
    let items = answered(&declared, subject)?;
    if items.len() != subject.item_media.len() {
        return Err(invalid("incomplete verdict coverage for pack"));
    }
    let items = if reports.is_empty() {
        items
            .into_values()
            .map(|item| (item.clone(), Vec::new()))
            .collect()
    } else {
        for (id, item) in &items {
            if spoken.get(*id).map(|(spoken, _)| spoken) != Some(*item) {
                return Err(invalid(format!(
                    "verdict {id} is not the final answer recorded in the supplied logs"
                )));
            }
        }
        if let Some(model) = declared.model() {
            if !reports.iter().all(|report| report.models.contains(model)) {
                return Err(invalid(
                    "verdicts model differs from the model recorded in the logs",
                ));
            }
        }
        spoken.into_values().collect()
    };
    Ok(Accepted {
        authority: witness.authority(),
        verdicts_sha256: sha256_hex(&verdicts),
        verdicts,
        declared_model: declared.model().map(str::to_owned),
        items,
        reports,
        min_ncc: witness.min_ncc(),
    })
}

pub(super) fn drop_facts(
    pack: &DropPack,
    pack_sha256: &str,
    accepted: &Accepted<DropVerdict>,
    receipt_sha256: Option<&str>,
) -> io::Result<Vec<DropFact>> {
    let items: BTreeMap<_, _> = pack.items.iter().map(|i| (i.item_id.as_str(), i)).collect();
    accepted
        .items
        .iter()
        .map(|(verdict, logs)| {
            let item = items
                .get(verdict.item_id.as_str())
                .ok_or_else(|| invalid("foreign verdict item"))?;
            if verdict.segment_id != item.segment_id
                || verdict.source_range != item.source_range
                || normalized_hash(&verdict.clip_wav_sha256)? != item.clip_wav_sha256
            {
                return Err(invalid(format!(
                    "drop verdict {} does not match pack item range or clip_wav_sha256",
                    verdict.item_id
                )));
            }
            let reports: Vec<_> = logs.iter().map(|&i| &accepted.reports[i]).collect();
            let mut fact = DropFact {
                source_sha256: item.source_sha256.clone(),
                source_range: item.source_range,
                context_range: item.context_range,
                clip_wav_sha256: item.clip_wav_sha256.clone(),
                class: verdict.class,
                heard_text: verdict.heard_text.clone(),
                confidence: verdict.confidence,
                note: verdict.note.clone(),
                authority: accepted.authority,
                model: reports
                    .iter()
                    .flat_map(|r| &r.models)
                    .next()
                    .or(accepted.declared_model.as_ref())
                    .cloned(),
                pack_sha256: Some(pack_sha256.into()),
                evidence_sha256: Some(accepted.verdicts_sha256.clone()),
                log_sha256s: reports.iter().map(|r| r.log_sha256.clone()).collect(),
                receipt_sha256: receipt_sha256.map(str::to_owned),
                history: Vec::new(),
            };
            fact.validate()?;
            Ok(fact)
        })
        .collect()
}

pub(super) fn mix_attestation(
    pack: &MixPack,
    pack_sha256: &str,
    accepted: &Accepted<MixSectionVerdict>,
    receipt_sha256: Option<&str>,
) -> io::Result<MixAttestation> {
    let sections: BTreeMap<_, _> = pack
        .sections
        .iter()
        .map(|s| (s.section_id.as_str(), s))
        .collect();
    let rate = f64::from(pack.sample_rate);
    let mut findings = Vec::new();
    for (verdict, _) in &accepted.items {
        let id = &verdict.section_id;
        let section = sections
            .get(id.as_str())
            .ok_or_else(|| invalid("foreign verdict item"))?;
        if (verdict.status == MixSectionStatus::Findings) == verdict.findings.is_empty()
            && verdict.status != MixSectionStatus::Unknown
        {
            return Err(invalid(format!(
                "section {id}: pass must have no findings and findings must list at least one"
            )));
        }
        for finding in &verdict.findings {
            let time = finding.time_seconds;
            if !time.is_finite() || time < 0.0 || time >= section.duration_seconds {
                return Err(invalid(format!(
                    "finding timestamp {time} out of section {id} range"
                )));
            }
            if finding.detail.trim().is_empty() {
                return Err(invalid("finding detail must not be empty"));
            }
            let [start, end] = section.program_range;
            let program_frame = (start + (time * rate).round() as i64).min(end - 1) as u64;
            findings.push(NormalizedMixFinding {
                section_id: id.clone(),
                section_time_seconds: time,
                program_time_seconds: program_frame as f64 / rate,
                program_frame,
                category: finding.category.clone(),
                severity: finding.severity.clone(),
                detail: finding.detail.clone(),
            });
        }
    }
    Ok(MixAttestation {
        schema: MIX_ATTESTATION_SCHEMA.into(),
        pack_sha256: pack_sha256.into(),
        build_id: pack.build_id.clone(),
        mix_sha256: pack.mix_sha256.clone(),
        authority: accepted.authority,
        models: accepted.models(),
        log_sha256s: accepted.log_sha256s(),
        receipt_sha256: receipt_sha256.map(str::to_owned),
        verification: accepted.verification()?,
        sections: accepted
            .items
            .iter()
            .map(|(item, _)| item.clone())
            .collect(),
        findings,
    })
}

fn verify_pack_files(pack_dir: &Path, files: &BTreeMap<String, String>) -> io::Result<()> {
    let root = fs::canonicalize(pack_dir)?;
    for (rel, expected) in files {
        let file = pack_dir.join(rel);
        let meta = fs::symlink_metadata(&file)?;
        if !meta.is_file() || !fs::canonicalize(&file)?.starts_with(&root) {
            return Err(invalid(format!("invalid pack file {rel}")));
        }
        if hash_path(&file)?.to_hex() != *expected {
            return Err(invalid(format!("pack file modified: {rel}")));
        }
    }
    Ok(())
}

struct Request {
    pack_dir: PathBuf,
    pack_bytes: Vec<u8>,
    pack_sha256: String,
    verdicts: Option<Vec<u8>>,
    witness: Witness,
    merge_cache: Option<PathBuf>,
    out: Option<PathBuf>,
}

fn check_destinations(out_path: &Path, inputs: &[(&str, &Path)]) -> io::Result<()> {
    let receipt_root = receipt::root_for(out_path);
    let out_resolved = resolve_path_lexically(out_path)?;
    let receipt_resolved = resolve_path_lexically(&receipt_root)?;
    if out_resolved == receipt_resolved {
        return Err(invalid(
            "--out collides with its listening receipts directory (.receipts)",
        ));
    }
    reject_input_output_collision(out_path, inputs)?;
    reject_input_output_collision(&receipt_root, inputs)?;
    for &(flag, input) in inputs {
        let input_resolved = resolve_path_lexically(input)?;
        if input_resolved.starts_with(&receipt_resolved) {
            return Err(invalid(format!(
                "{flag} must not be inside the listening receipts directory"
            )));
        }
    }

    Ok(())
}

impl Request {
    fn load(args: &[String]) -> io::Result<Self> {
        let mut cursor = ArgCursor::new(args);
        let mut single: BTreeMap<&str, &str> = BTreeMap::new();
        let mut logs = Vec::new();
        let mut switches = BTreeSet::new();
        while let Some(flag) = cursor.next() {
            let bare = !cursor.has_inline_value();
            match flag {
                "--owner-confirm" | "--diagnose" if bare => {
                    if !switches.insert(flag) {
                        return Err(invalid(format!("duplicate {flag}")));
                    }
                }
                "--pack" | "--verdicts" | "--out" | "--merge-cache" | "--waveform-ncc-min" => {
                    let value = cursor.value().ok_or_else(|| invalid(HELP))?;
                    if single.insert(flag, value).is_some() {
                        return Err(invalid(format!("duplicate {flag}")));
                    }
                }
                "--log" => {
                    let value = cursor.value().ok_or_else(|| invalid(HELP))?;
                    logs.push(PathBuf::from(value));
                }
                _ => return Err(invalid(format!("unsupported argument {flag}\n{HELP}"))),
            }
        }
        let owner = switches.contains("--owner-confirm");
        let diagnose = switches.contains("--diagnose");
        if owner && !logs.is_empty() {
            return Err(invalid("--owner-confirm conflicts with --log"));
        }
        let min_ncc = match single.get("--waveform-ncc-min") {
            None => LOG_VERIFIED_NCC_MIN,
            Some(raw) => raw
                .parse::<f64>()
                .ok()
                .filter(|v| *v > 0.0 && *v <= 1.0 && !logs.is_empty())
                .ok_or_else(|| invalid("--waveform-ncc-min must be in (0, 1] and needs --log"))?,
        };
        if diagnose && logs.is_empty() {
            return Err(invalid("--diagnose requires --log"));
        }
        let out = single.get("--out").map(PathBuf::from);
        let diagnostic = diagnose || min_ncc < LOG_VERIFIED_NCC_MIN;
        if diagnostic && out.is_some() {
            return Err(invalid(
                "--out cannot be used with --diagnose or --waveform-ncc-min < 0.99",
            ));
        }
        if !diagnostic && out.is_none() {
            return Err(invalid(HELP));
        }
        let pack_dir = PathBuf::from(single.get("--pack").ok_or_else(|| invalid(HELP))?);
        let merge_cache = single.get("--merge-cache").map(PathBuf::from);
        if let Some(out_path) = out.as_deref() {
            let mut inputs: Vec<(&str, &Path)> = vec![("--pack", pack_dir.as_path())];
            if let Some(verdicts_path) = single.get("--verdicts") {
                inputs.push(("--verdicts", Path::new(verdicts_path)));
            }
            for log in &logs {
                inputs.push(("--log", log.as_path()));
            }
            if let Some(cache_path) = merge_cache.as_deref() {
                inputs.push(("--merge-cache", cache_path));
            }
            check_destinations(out_path, &inputs)?;
        }
        let pack_bytes = read(&pack_dir.join("pack.json"))?;
        let pack_sha256 = sha256_hex(&pack_bytes);
        if fs::read_to_string(pack_dir.join("pack.sha256"))?.trim() != pack_sha256 {
            return Err(invalid("pack.sha256 does not match pack.json"));
        }
        Ok(Self {
            pack_dir,
            pack_bytes,
            pack_sha256,
            verdicts: single
                .get("--verdicts")
                .map(|path| read(Path::new(path)))
                .transpose()?,
            witness: if owner {
                Witness::Owner
            } else if logs.is_empty() {
                Witness::Declared
            } else {
                Witness::Logs {
                    paths: logs,
                    min_ncc,
                }
            },
            merge_cache,
            out,
        })
    }

    fn receipt<'a, I>(
        &'a self,
        kind: Kind,
        accepted: &'a Accepted<I>,
    ) -> io::Result<Option<ReceiptDraft<'a>>> {
        let logs = accepted
            .log_sha256s()
            .into_iter()
            .zip(self.witness.paths().iter().cloned())
            .collect();
        ReceiptDraft::new(
            kind,
            accepted.authority,
            &self.pack_bytes,
            &accepted.verdicts,
            logs,
        )
    }

    fn publish(
        out: &Path,
        bytes: &[u8],
        draft: Option<&ReceiptDraft<'_>>,
        carried: Option<(&Path, BTreeSet<String>)>,
    ) -> io::Result<()> {
        ensure_output_writable(out, bytes)?;
        let root = receipt::root_for(out);
        if let Some((source, ids)) = carried {
            receipt::carry(&receipt::root_for(source), &root, &ids)?;
        }
        if let Some(draft) = draft {
            draft.store(&root)?;
        }
        publish_json_bytes_exclusive(out, bytes)
    }

    fn diagnose<A: Answer>(&self, subject: &Subject) -> io::Result<Value> {
        let reports = verify_logs(&self.witness, &subject.media)?;
        let answers: Vec<_> = reports
            .iter()
            .map(|report| {
                match bind_answer::<A>(report, subject) {
                    Ok(_) => json!({"log_sha256": report.log_sha256, "bound": true}),
                    Err(error) => json!({"log_sha256": report.log_sha256, "bound": false, "reason": error.to_string()}),
                }
            })
            .collect();
        Ok(json!({
            "schema": "otohane.attest-diagnostic.v1",
            "authority": null,
            "written": false,
            "pack_sha256": self.pack_sha256,
            "answers": answers,
            "verification": verification(self.witness.min_ncc(), &reports)?,
        }))
    }
}

pub(crate) fn run(args: &[String]) -> io::Result<Value> {
    let request = Request::load(args)?;
    let schema: Value = serde_json::from_slice(&request.pack_bytes).map_err(invalid)?;
    match schema.get("schema").and_then(Value::as_str) {
        Some(DROP_PACK_SCHEMA) => attest_drop(&request),
        Some(MIX_PACK_SCHEMA) => attest_mix(&request),
        _ => Err(invalid("unsupported pack schema")),
    }
}

fn attest_drop(request: &Request) -> io::Result<Value> {
    let pack: DropPack = serde_json::from_slice(&request.pack_bytes).map_err(invalid)?;
    verify_pack_files(&request.pack_dir, &pack.files)?;
    pack.layout()?;
    let wavs = pack.wavs(&request.pack_dir);
    let subject = Subject {
        pack_sha256: request.pack_sha256.clone(),
        media: pack.media(&wavs)?,
        item_media: pack.item_media(),
    };
    let Some(out) = &request.out else {
        return request.diagnose::<DropAnswer>(&subject);
    };
    let accepted = accept::<DropAnswer>(&subject, request.verdicts.as_deref(), &request.witness)?;
    let (existing, carry_source) = match &request.merge_cache {
        Some(path) if path.try_exists()? => {
            let facts = facts::load_store(path)?.facts;
            let ids: BTreeSet<String> =
                facts.iter().flat_map(DropFact::receipts).cloned().collect();
            (facts, Some((path.as_path(), ids)))
        }
        _ => (Vec::new(), None),
    };
    let draft = request.receipt(Kind::DropPack, &accepted)?;
    let facts = drop_facts(
        &pack,
        &request.pack_sha256,
        &accepted,
        draft.as_ref().map(ReceiptDraft::id),
    )?;
    let recorded = facts.len();
    let store = FactStore {
        schema: FACTS_SCHEMA.into(),
        facts: facts::merge_facts(existing, facts),
    };
    let bytes = serde_json::to_vec_pretty(&store).map_err(invalid)?;
    Request::publish(out, &bytes, draft.as_ref(), carry_source)?;
    Ok(json!({
        "schema": FACTS_SCHEMA,
        "out": out,
        "pack_sha256": request.pack_sha256,
        "models": accepted.models(),
        "authority": accepted.authority,
        "recorded_count": recorded,
        "facts_count": store.facts.len(),
        "receipt_sha256": draft.as_ref().map(ReceiptDraft::id),
        "log_sha256s": accepted.log_sha256s(),
        "verification": accepted.verification()?,
    }))
}

fn attest_mix(request: &Request) -> io::Result<Value> {
    if request.merge_cache.is_some() {
        return Err(invalid("--merge-cache applies only to drop packs"));
    }
    let pack: MixPack = serde_json::from_slice(&request.pack_bytes).map_err(invalid)?;
    verify_pack_files(&request.pack_dir, &pack.files)?;
    let wavs = pack.wavs(&request.pack_dir);
    let subject = Subject {
        pack_sha256: request.pack_sha256.clone(),
        media: pack.media(&wavs)?,
        item_media: pack.item_media(),
    };
    let Some(out) = &request.out else {
        return request.diagnose::<MixAnswer>(&subject);
    };
    let accepted = accept::<MixAnswer>(&subject, request.verdicts.as_deref(), &request.witness)?;
    let draft = request.receipt(Kind::MixPack, &accepted)?;
    let attestation = mix_attestation(
        &pack,
        &request.pack_sha256,
        &accepted,
        draft.as_ref().map(ReceiptDraft::id),
    )?;
    let bytes = serde_json::to_vec_pretty(&attestation).map_err(invalid)?;
    Request::publish(out, &bytes, draft.as_ref(), None)?;
    let unknown: Vec<_> = attestation
        .sections
        .iter()
        .filter(|section| section.status == MixSectionStatus::Unknown)
        .map(|section| section.section_id.as_str())
        .collect();
    Ok(json!({
        "schema": MIX_ATTESTATION_SCHEMA,
        "out": out,
        "pack_sha256": request.pack_sha256,
        "build_id": pack.build_id,
        "authority": accepted.authority,
        "models": attestation.models,
        "sections_count": attestation.sections.len(),
        "unknown_sections": unknown,
        "findings_count": attestation.findings.len(),
        "receipt_sha256": draft.as_ref().map(ReceiptDraft::id),
        "log_sha256s": attestation.log_sha256s,
        "verification": attestation.verification,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_from_the_same_antigravity_session_are_not_independent() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["first", "second"].map(|name| {
            let path = dir.path().join(name);
            fs::write(
                &path,
                json!({"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":name,
                "media":[{"uri":"/brain/11111111-2222-3333-4444-555555555555/media.wav"}]})
                .to_string(),
            )
            .unwrap();
            path
        });
        let error = verify_logs(
            &Witness::Logs {
                paths: paths.into(),
                min_ncc: LOG_VERIFIED_NCC_MIN,
            },
            &[],
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "the same --log was supplied twice");
    }

    #[test]
    fn mixed_rollout_formats_are_refused() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), b"\n{}\n{\"step_index\":0}\n").unwrap();
        let error = verify_log(file.path(), &[], LOG_VERIFIED_NCC_MIN).unwrap_err();
        assert_eq!(error.to_string(), "mixed log formats");
    }

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn request_rejects_receipt_root_collisions_duplicate_switches_and_flag_value_stripping() {
        assert!(HELP.contains("<stem>.receipts/"));
        assert!(!HELP.contains("<out>.receipts/"));

        let root = tempfile::tempdir().expect("tempdir");
        let pack = root.path().join("foo.receipts");
        fs::create_dir(&pack).expect("create pack");
        let out_json = root.path().join("foo.json");
        let out_receipts = root.path().join("bar.receipts");
        let verdicts_inside = root.path().join("baz.receipts").join("verdicts.json");
        fs::create_dir_all(root.path().join("baz.receipts")).expect("create baz.receipts");
        fs::write(&verdicts_inside, "{}").expect("write verdicts");

        let err = Request::load(&words(&[
            "--pack",
            &pack.display().to_string(),
            "--out",
            &out_receipts.display().to_string(),
        ]))
        .err()
        .expect("expected self collision");
        assert!(err.to_string().contains(".receipts"), "{err}");

        assert!(Request::load(&words(&[
            "--pack",
            &pack.display().to_string(),
            "--out",
            &out_json.display().to_string(),
        ]))
        .is_err());

        let other_pack = root.path().join("other-pack");
        fs::create_dir(&other_pack).expect("create other-pack");
        let baz_json = root.path().join("baz.json");
        assert!(Request::load(&words(&[
            "--pack",
            &other_pack.display().to_string(),
            "--verdicts",
            &verdicts_inside.display().to_string(),
            "--out",
            &baz_json.display().to_string(),
        ]))
        .is_err());

        for dup in [
            &[
                "--pack",
                "p",
                "--out",
                "o.json",
                "--owner-confirm",
                "--owner-confirm",
            ][..],
            &[
                "--pack",
                "p",
                "--log",
                "a.jsonl",
                "--diagnose",
                "--diagnose",
            ],
        ] {
            let err = Request::load(&words(dup))
                .err()
                .expect("expected duplicate switch error");
            assert!(err.to_string().contains("duplicate"), "{err}");
        }

        assert!(Request::load(&words(&[
            "--pack",
            "p",
            "--log",
            "a.jsonl",
            "--out",
            "--diagnose",
        ]))
        .is_err());
    }
}
