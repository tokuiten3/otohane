use std::{fs, io, path::Path};

use otohane_render::program::LoudnessRatio;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::super::{build_report, checks::CheckReceipt, digest, read};
pub(super) use super::evidence::FrameRange;
use super::evidence::{normalized_hash, ReviewSubject};
use crate::util::invalid;

pub(super) const PLACEMENTS_FILE: &str = "se-placements.json";
pub(super) const PLACEMENTS_SCHEMA: &str = "otohane.se-placements.v2";
pub(super) const SE_RECONCILE_RADIUS_MS: u64 = 2_000;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct SeQcFinding {
    pub(super) id: String,
    pub(super) severity: String,
    pub(super) reason: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SeMeasurementState {
    #[default]
    Unmeasured,
    Invalid,
    DigitalZero,
    BelowActivityGate,
    PartiallyMeasured,
    SignalObserved,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct SeMeasurementEvidence {
    #[serde(skip_deserializing)]
    pub(super) state: SeMeasurementState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) eligible_windows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) assessed_windows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) active_windows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) expected_active_windows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) assessed_expected_windows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) buried_windows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) digital_zero: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) with_voice: Option<LoudnessRatio>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) without_voice: Option<LoudnessRatio>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) voice_reference_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) activity_gate_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) local_voice_diff_lu: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(skip_deserializing)]
    pub(super) reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Placement<T> {
    pub(super) placement_id: String,
    pub(super) asset_id: String,
    pub(super) program: FrameRange,
    #[serde(flatten)]
    pub(super) context: T,
    pub(super) measurement: SeMeasurementEvidence,
    pub(super) qc_findings: Vec<SeQcFinding>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct ConfiguredPlayback {
    pub(super) playback: build_report::SePlayback,
    pub(super) configured_gain_db: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct NearbyPlayback {
    pub(super) distance_frames: u64,
    pub(super) playback: build_report::SePlayback,
}

pub(super) type SePlacementEvidence = Placement<ConfiguredPlayback>;
pub(super) type SePlacementCandidate = Placement<NearbyPlayback>;

impl SePlacementEvidence {
    pub(super) fn candidate(&self, distance_frames: u64) -> SePlacementCandidate {
        SePlacementCandidate {
            placement_id: self.placement_id.clone(),
            asset_id: self.asset_id.clone(),
            program: self.program,
            context: NearbyPlayback {
                distance_frames,
                playback: self.context.playback,
            },
            measurement: self.measurement.clone(),
            qc_findings: self.qc_findings.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct SeEvidence {
    pub(super) placements: Vec<SePlacementEvidence>,
    pub(super) timeline_sha256: String,
    pub(super) report_sha256: String,
    pub(super) placements_sha256: String,
}

#[derive(Deserialize)]
struct TimelineSe {
    #[serde(default)]
    se: Vec<Value>,
}

#[derive(Deserialize)]
struct PlacementsFile {
    schema: String,
    timeline_sha256: String,
    #[serde(default)]
    placements: Vec<Value>,
}

#[derive(Deserialize)]
struct PlacementFields {
    id: String,
    asset_id: String,
    program: [i64; 2],
    playback: build_report::SePlayback,
    #[serde(default)]
    gain_db: f64,
    #[serde(default)]
    fade_in_frames: i64,
    #[serde(default)]
    fade_out_frames: i64,
}

impl SeEvidence {
    pub(super) fn load(
        build_dir: &Path,
        receipt: &build_report::BuildReceipt,
        measured_report_sha256: &str,
        subject: &ReviewSubject,
    ) -> io::Result<Self> {
        let timeline_bytes = read(&build_dir.join("timeline.json"))?;
        let timeline_sha = normalized_hash(&receipt.timeline_sha256)?;
        if digest(&timeline_bytes)?.to_hex() != timeline_sha {
            return Err(invalid(
                "SE timeline does not match the sealed build report",
            ));
        }
        let timeline: TimelineSe = serde_json::from_slice(&timeline_bytes).map_err(invalid)?;
        let placements = match fs::symlink_metadata(build_dir.join(PLACEMENTS_FILE)) {
            Ok(meta) if otohane_foundation::platform::link(&meta) || !meta.is_file() => {
                return Err(invalid("SE placements must be a regular file"))
            }
            Ok(_) => {
                let published: PlacementsFile =
                    serde_json::from_slice(&read(&build_dir.join(PLACEMENTS_FILE))?)
                        .map_err(invalid)?;
                if published.schema != PLACEMENTS_SCHEMA {
                    return Err(invalid("SE placements have an unknown schema"));
                }
                if normalized_hash(&published.timeline_sha256)? != timeline_sha {
                    return Err(invalid("SE placements name a different timeline"));
                }
                if published.placements != timeline.se {
                    return Err(invalid(
                        "SE placements differ from the sealed timeline placements",
                    ));
                }
                timeline.se
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => timeline.se,
            Err(error) => return Err(error),
        };
        let mut evidence = Self {
            placements: Vec::with_capacity(placements.len()),
            timeline_sha256: timeline_sha,
            report_sha256: measured_report_sha256.to_owned(),
            placements_sha256: digest(&serde_json::to_vec(&placements).map_err(invalid)?)?.to_hex(),
        };
        let frames = subject.mix.frames;
        let mut seen = std::collections::BTreeSet::new();
        let checks: std::collections::BTreeMap<_, _> =
            build_report::se_placement_checks(receipt).collect();
        for (index, value) in placements.into_iter().enumerate() {
            let fields: PlacementFields = serde_json::from_value(value).map_err(|error| {
                invalid(format!("SE placement {} is malformed: {error}", index + 1))
            })?;
            if fields.id.trim().is_empty() || fields.asset_id.trim().is_empty() {
                return Err(invalid("SE placement has no ID or asset"));
            }
            if !seen.insert(fields.id.clone()) {
                return Err(invalid("SE placement IDs are not unique"));
            }
            if !fields.gain_db.is_finite() {
                return Err(invalid("SE placement has a non-finite gain"));
            }
            if fields.fade_in_frames < 0 || fields.fade_out_frames < 0 {
                return Err(invalid("SE placement has a negative fade"));
            }
            let program = FrameRange::new(
                u64::try_from(fields.program[0]).map_err(|_| invalid("negative SE start"))?,
                u64::try_from(fields.program[1]).map_err(|_| invalid("negative SE end"))?,
                frames,
            )
            .map_err(|_| invalid("SE placement lies outside the finished audio"))?;
            let check = checks.get(fields.id.as_str());
            let measurement = check.map_or_else(
                || SeMeasurementEvidence::unmeasured("no measurement"),
                |check| SeMeasurementEvidence::from_check(check),
            );
            let qc_findings = check
                .into_iter()
                .flat_map(|c| &c.findings)
                .map(|f| SeQcFinding {
                    id: f.id.clone(),
                    severity: f.severity.clone(),
                    reason: f.reason.clone(),
                })
                .collect();
            evidence.placements.push(SePlacementEvidence {
                placement_id: fields.id,
                asset_id: fields.asset_id,
                program,
                context: ConfiguredPlayback {
                    playback: fields.playback,
                    configured_gain_db: fields.gain_db,
                },
                measurement,
                qc_findings,
            });
        }
        evidence.placements.sort_by(|left, right| {
            (
                left.program.start,
                left.program.end,
                left.placement_id.as_str(),
            )
                .cmp(&(
                    right.program.start,
                    right.program.end,
                    right.placement_id.as_str(),
                ))
        });
        Ok(evidence)
    }

    pub(super) fn candidates(&self, frame: u64, radius: u64) -> Vec<SePlacementCandidate> {
        self.placements
            .iter()
            .filter_map(|placement| {
                let distance = distance_to_range(frame, placement.program);
                (distance <= radius).then(|| placement.candidate(distance))
            })
            .collect()
    }
}

impl SeMeasurementEvidence {
    pub(super) fn unmeasured(reason: &str) -> Self {
        Self {
            reason: Some(reason.to_owned()),
            ..Self::default()
        }
    }

    fn from_check(check: &CheckReceipt) -> Self {
        if check.state != "measured" {
            return Self::unmeasured(check.reason.as_deref().unwrap_or("not measured"));
        }
        let Some(value) = check.value.as_ref() else {
            return Self::unmeasured("measurement recorded no values");
        };
        let Ok(fields) = serde_json::from_value::<Self>(value.clone()) else {
            return Self {
                state: SeMeasurementState::Invalid,
                reason: Some("measurement values do not describe a placement".into()),
                ..Self::default()
            };
        };
        let eligible = fields.eligible_windows.unwrap_or(0);
        let assessed = fields.assessed_windows.unwrap_or(eligible);
        let state = if fields.digital_zero == Some(true) {
            SeMeasurementState::DigitalZero
        } else if eligible == 0 || assessed == 0 {
            SeMeasurementState::Unmeasured
        } else if fields.active_windows == Some(0) {
            SeMeasurementState::BelowActivityGate
        } else if assessed < eligible
            || fields
                .assessed_expected_windows
                .zip(fields.expected_active_windows)
                .is_some_and(|(assessed, expected)| assessed < expected)
        {
            SeMeasurementState::PartiallyMeasured
        } else {
            SeMeasurementState::SignalObserved
        };
        let reason = match state {
            SeMeasurementState::Unmeasured => Some("no assessed measurement window".to_owned()),
            SeMeasurementState::BelowActivityGate => {
                Some("no window rose above the activity gate".to_owned())
            }
            _ => None,
        };
        Self {
            state,
            reason,
            ..fields
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SeReconcileStatus {
    NoPlacementInWindow,
    PlacementUnmeasured,
    PlacementSilent,
    PlacementBelowGate,
    PlacementSignalObserved,
    MultipleCandidates,
    InvalidEvidence,
    UnmappedFinding,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct SeFindingReconciliation {
    pub(super) finding_id: ReviewFindingId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) source_frame: Option<u64>,
    pub(super) status: SeReconcileStatus,
    pub(super) candidates: Vec<SePlacementCandidate>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(super) struct ReviewFindingId {
    pub(super) parent_evidence_id: String,
    pub(super) ordinal: u32,
}

impl ReviewFindingId {
    pub(super) fn new(parent: &str, ordinal: u32) -> Self {
        Self {
            parent_evidence_id: parent.to_owned(),
            ordinal,
        }
    }
}

pub(super) fn distance_to_range(frame: u64, range: FrameRange) -> u64 {
    if frame < range.start {
        range.start - frame
    } else if frame >= range.end {
        frame - range.end + 1
    } else {
        0
    }
}

pub(super) fn radius_frames(sample_rate: u32) -> u64 {
    u64::from(sample_rate) * SE_RECONCILE_RADIUS_MS / 1000
}

pub(super) fn reconcile(
    finding_id: ReviewFindingId,
    source_frame: Option<u64>,
    sample_rate: u32,
    evidence: &SeEvidence,
) -> SeFindingReconciliation {
    let candidates = source_frame.map_or_else(Vec::new, |frame| {
        evidence.candidates(frame, radius_frames(sample_rate))
    });
    let status = match candidates.len() {
        0 if source_frame.is_none() => SeReconcileStatus::UnmappedFinding,
        0 => SeReconcileStatus::NoPlacementInWindow,
        1 => match candidates[0].measurement.state {
            SeMeasurementState::DigitalZero => SeReconcileStatus::PlacementSilent,
            SeMeasurementState::BelowActivityGate => SeReconcileStatus::PlacementBelowGate,
            SeMeasurementState::SignalObserved | SeMeasurementState::PartiallyMeasured => {
                SeReconcileStatus::PlacementSignalObserved
            }
            SeMeasurementState::Unmeasured => SeReconcileStatus::PlacementUnmeasured,
            SeMeasurementState::Invalid => SeReconcileStatus::InvalidEvidence,
        },
        _ => SeReconcileStatus::MultipleCandidates,
    };
    SeFindingReconciliation {
        finding_id,
        source_frame,
        status,
        candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use super::super::test_support::{id, measurement, receipt, sha, whole_mix as mix};

    fn placement(id: &str, start: u64, end: u64, state: SeMeasurementState) -> SePlacementEvidence {
        super::super::test_support::placement(
            id,
            format!("asset-{id}"),
            (start, end),
            measurement(state, None),
        )
    }

    fn evidence(placements: Vec<SePlacementEvidence>) -> SeEvidence {
        SeEvidence {
            placements,
            timeline_sha256: sha('b'),
            report_sha256: sha('c'),
            placements_sha256: sha('d'),
        }
    }

    #[test]
    fn half_open_ranges_treat_the_end_as_outside() {
        let range = FrameRange::new(100, 200, 1_000).unwrap();
        assert_eq!(distance_to_range(99, range), 1);
        assert_eq!(distance_to_range(100, range), 0);
        assert_eq!(distance_to_range(199, range), 0);
        assert_eq!(distance_to_range(200, range), 1);
    }

    #[test]
    fn candidates_include_a_continuous_se_that_started_far_earlier() {
        let evidence = evidence(vec![placement(
            "se:long:0",
            0,
            240_000,
            SeMeasurementState::SignalObserved,
        )]);
        let reconciled = reconcile(id(3), Some(180_000), 48_000, &evidence);
        assert_eq!(
            reconciled.status,
            SeReconcileStatus::PlacementSignalObserved
        );
        assert_eq!(reconciled.candidates.len(), 1);
        assert_eq!(reconciled.candidates[0].placement_id, "se:long:0");
        assert_eq!(reconciled.candidates[0].context.distance_frames, 0);
    }

    #[test]
    fn multiple_candidates_are_not_collapsed_to_the_nearest() {
        let evidence = evidence(vec![
            placement("se:a:0", 95_000, 97_000, SeMeasurementState::SignalObserved),
            placement("se:b:0", 97_000, 99_000, SeMeasurementState::DigitalZero),
        ]);
        let reconciled = reconcile(id(0), Some(96_500), 48_000, &evidence);
        assert_eq!(reconciled.status, SeReconcileStatus::MultipleCandidates);
        assert_eq!(reconciled.candidates.len(), 2);
    }

    #[test]
    fn reconciliation_distinguishes_the_signal_and_mapping_states() {
        use SeMeasurementState::*;
        use SeReconcileStatus::*;
        for (name, state, frame, end, status, count) in [
            ("se:s:0", DigitalZero, Some(0), 48_000, PlacementSilent, 1),
            (
                "se:g:0",
                BelowActivityGate,
                Some(0),
                48_000,
                PlacementBelowGate,
                1,
            ),
            (
                "se:u:0",
                Unmeasured,
                Some(1_000),
                48_000,
                PlacementUnmeasured,
                1,
            ),
            (
                "se:a:0",
                SignalObserved,
                Some(200_000),
                1_000,
                NoPlacementInWindow,
                0,
            ),
            ("", Unmeasured, None, 0, UnmappedFinding, 0),
        ] {
            let placements = frame
                .map(|_| {
                    let mut p = placement(name, 0, end, state);
                    if state == Unmeasured {
                        p.measurement = SeMeasurementEvidence::unmeasured("no measurement");
                    }
                    p
                })
                .into_iter()
                .collect();
            let result = reconcile(id(0), frame, 48_000, &evidence(placements));
            assert_eq!((result.status, result.candidates.len()), (status, count));
        }
    }

    #[test]
    fn radii_are_two_seconds() {
        assert_eq!(radius_frames(48_000), 96_000);
        assert_eq!(radius_frames(44_100), 88_200);
    }

    #[test]
    fn ratios_keep_basis_and_window_counts() {
        let value = json!({
            "eligible_windows": 8,
            "assessed_windows": 8,
            "active_windows": 7,
            "expected_active_windows": 7,
            "assessed_expected_windows": 7,
            "buried_windows": 1,
            "digital_zero": false,
            "with_voice": {"basis": "median", "windows": 6, "lu": -24.0},
            "without_voice": {"basis": "short_energy", "windows": 8, "lu": -18.0},
            "voice_reference_lufs": -16.0,
            "activity_gate_lufs": -40.0,
            "local_voice_diff_lu": 1.5,
        });
        let check = CheckReceipt {
            value: Some(value),
            ..claim("se:se:abc:0")
        };
        let evidence = SeMeasurementEvidence::from_check(&check);
        assert_eq!(evidence.state, SeMeasurementState::SignalObserved);
        let with_voice = evidence.with_voice.unwrap();
        assert_eq!(with_voice.windows, 6);
        assert_eq!(
            with_voice.basis,
            otohane_render::program::RatioBasis::Median
        );
        let without_voice = evidence.without_voice.unwrap();
        assert_eq!(
            without_voice.basis,
            otohane_render::program::RatioBasis::ShortEnergy
        );
        assert_eq!(evidence.buried_windows, Some(1));
        let absent = SeMeasurementEvidence::from_check(&CheckReceipt {
            state: "unmeasured".into(),
            reason: Some("no isolated stem".into()),
            ..claim("se:se:abc:0")
        });
        assert_eq!(absent.state, SeMeasurementState::Unmeasured);
        assert_eq!(absent.reason.as_deref(), Some("no isolated stem"));
    }

    fn claim(target: &str) -> CheckReceipt {
        CheckReceipt {
            check_id: "se.placement.level".into(),
            target: target.into(),
            snapshot_sha256: "s".repeat(64),
            timeline_sha256: "t".repeat(64),
            pcm_sha256: "p".repeat(64),
            method: json!({}),
            required: true,
            conditions: std::collections::BTreeMap::new(),
            state: "measured".into(),
            reason: None,
            value: None,
            findings: Vec::new(),
        }
    }

    #[test]
    fn partial_measurement_is_not_full_evidence() {
        let check = CheckReceipt {
            value: Some(json!({
                "eligible_windows": 10,
                "assessed_windows": 4,
                "active_windows": 3,
                "expected_active_windows": 10,
                "assessed_expected_windows": 4,
                "digital_zero": null,
            })),
            ..claim("se:se:abc:0")
        };
        assert_eq!(
            SeMeasurementEvidence::from_check(&check).state,
            SeMeasurementState::PartiallyMeasured
        );
    }

    #[test]
    fn missing_legacy_fields_are_not_invented() {
        let check = CheckReceipt {
            value: Some(json!({"digital_zero": false})),
            ..claim("se:se:abc:0")
        };
        let evidence = SeMeasurementEvidence::from_check(&check);
        assert_eq!(evidence.state, SeMeasurementState::Unmeasured);
        assert_eq!(evidence.with_voice, None);
        assert_eq!(evidence.without_voice, None);
        assert_eq!(evidence.active_windows, None);
        assert_ne!(evidence.state, SeMeasurementState::DigitalZero);
    }

    #[test]
    fn evidence_loads_only_placements_the_timeline_sealed() {
        let directory = tempfile::tempdir().unwrap();
        let build = directory.path();
        let se = json!([{
            "id": "se:abc:0",
            "asset_id": "asset-1",
            "program": [48_000, 96_000],
            "playback": "once",
            "gain_db": -6.0,
            "fade_in_frames": 0,
            "fade_out_frames": 480,
        }]);
        let timeline = serde_json::to_vec(&json!({"se": se.clone()})).unwrap();
        fs::write(build.join("timeline.json"), &timeline).unwrap();
        let timeline_sha = digest(&timeline).unwrap().to_hex();
        let mut report_receipt = receipt(timeline_sha.as_str());
        report_receipt.checks.insert(
            "se.placement.level.se:abc:0".into(),
            CheckReceipt {
                value: Some(json!({
                    "eligible_windows": 8,
                    "assessed_windows": 8,
                    "active_windows": 7,
                    "digital_zero": false,
                })),
                timeline_sha256: timeline_sha.as_str().to_owned(),
                ..claim("se:se:abc:0")
            },
        );
        let loaded = SeEvidence::load(build, &report_receipt, &sha('e'), &mix(480_000)).unwrap();
        assert_eq!(loaded.placements.len(), 1);
        assert_eq!(loaded.placements[0].placement_id, "se:abc:0");
        assert_eq!(loaded.placements[0].program.start, 48_000);
        assert_eq!(
            loaded.placements[0].measurement.state,
            SeMeasurementState::SignalObserved
        );

        let publish = |placements: Value| {
            let published = json!({"schema": PLACEMENTS_SCHEMA, "timeline_sha256": timeline_sha,
                "placements": placements, "stops":[]});
            fs::write(
                build.join(PLACEMENTS_FILE),
                serde_json::to_vec(&published).unwrap(),
            )
            .unwrap();
            SeEvidence::load(build, &report_receipt, &sha('e'), &mix(480_000))
        };
        assert!(publish(
            json!([{ "id": "se:other:0", "asset_id": "x", "program": [0, 1], "playback": "once" }])
        )
        .is_err());
        assert_eq!(publish(se).unwrap().placements.len(), 1);
        let stale = receipt(sha('9').as_str());
        let stale_loaded = SeEvidence::load(build, &stale, &sha('e'), &mix(480_000));
        assert!(stale_loaded.is_err(), "the timeline no longer matches");
    }

    #[test]
    fn placement_identity_follows_the_se_list_not_the_whole_timeline() {
        let directory = tempfile::tempdir().unwrap();
        let build = directory.path();
        let placement = |start: u64| {
            json!([{
                "id": "se:abc:0",
                "asset_id": "asset-1",
                "program": [start, start + 48_000],
                "playback": "once",
            }])
        };
        let load = |timeline: serde_json::Value| {
            let bytes = serde_json::to_vec(&timeline).unwrap();
            fs::write(build.join("timeline.json"), &bytes).unwrap();
            let timeline_hash = digest(&bytes).unwrap().to_hex();
            SeEvidence::load(build, &receipt(&timeline_hash), &sha('e'), &mix(480_000)).unwrap()
        };
        let base = load(json!({"se": placement(48_000), "voice": [1]}));
        assert_ne!(base.placements_sha256, base.timeline_sha256);
        assert_eq!(
            base.report_sha256,
            sha('e'),
            "the measurement seal is used as given"
        );
        let voice = load(json!({"se": placement(48_000), "voice": [2]}));
        assert_ne!(voice.timeline_sha256, base.timeline_sha256);
        assert_eq!(voice.placements_sha256, base.placements_sha256);
        let moved = load(json!({"se": placement(96_000), "voice": [1]}));
        assert_ne!(moved.placements_sha256, base.placements_sha256);
    }

    #[test]
    fn the_measurement_seal_survives_an_acceptance_update() {
        use super::super::super::acceptance::{Recorded, Verdict};
        let directory = tempfile::tempdir().unwrap();
        let mut report = receipt(&"7".repeat(64));
        report
            .output_wav_sha256
            .insert("mix".into(), "a".repeat(64));
        let build = directory.path().join(&report.build_id);
        fs::create_dir(&build).unwrap();
        let path = build.join(build_report::REPORT_FILE);
        let bytes = serde_json::to_vec_pretty(&report).unwrap();
        fs::write(&path, &bytes).unwrap();
        let seal = digest(&bytes).unwrap();
        fs::write(build.join(build_report::REPORT_DIGEST), seal.to_hex()).unwrap();
        let (_, _, _, before) = build_report::verified_mix_report_sealed(&path).unwrap();
        assert_eq!(before, seal);

        let verdict: Verdict = serde_json::from_value(json!({
            "status": report.status,
            "reasons": [],
            "answers": [{"id": "review"}],
        }))
        .unwrap();
        report.acceptance = Some(Recorded {
            measured_status: report.status,
            measured_reasons: report.reasons.clone(),
            verdict,
        });
        report.report_sha256 = Some(build_report::report_digest(&report).unwrap());
        fs::write(&path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        let (_, _, accepted, after) = build_report::verified_mix_report_sealed(&path).unwrap();
        assert_eq!(
            after, before,
            "an acceptance update is not a re-measurement"
        );
        assert_ne!(
            digest(&serde_json::to_vec_pretty(&accepted).unwrap()).unwrap(),
            before,
            "the whole receipt does change"
        );
    }
}
