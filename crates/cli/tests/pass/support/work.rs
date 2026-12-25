use super::audio::{write_wav, FRAMES, RATE};
use super::cli::voice_pass_options;
use super::edit::{checked_edit, gap_drops, voice_edit};
use super::files::{file_sha, save_json};
use super::observations::{analysis_at, read_archive, test_envelope, verified_speech};
use super::recordings::{profile_recording, recorded_asr_frames};
use otohane_cli::pass;
use otohane_cli::pass::edit::CheckedEdit;
use otohane_cli::pass::VoicePassOptions;
use otohane_io::snapshot::ProfileInput;
use otohane_io::work::{PrepareOptions, PreparedTrack, Work};
use otohane_plan::edit_v3::{DropReasonV3, ReadyEditLedgerV3};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{AsrTranscript, Observation, ObservationState, ObservationValue};
use otohane_plan::snapshot::ContentHash;
use otohane_plan::time::Source;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn prepared(work: &Path) -> PreparedTrack {
    prepared_track(work, "Tr1")
}

pub(crate) fn prepared_track(work: &Path, track_name: &str) -> PreparedTrack {
    prepare_catalog(work, track_name, "synthetic", None)
}

pub(crate) fn prepare_catalog(
    work: &Path,
    track_name: &str,
    profile: &str,
    catalog: Option<&[otohane_io::se::CatalogEntry]>,
) -> PreparedTrack {
    let config = Work::load(work).unwrap();
    let lane = config
        .tracks
        .iter()
        .flat_map(|track| track.lanes())
        .find(|lane| match &lane.speaker {
            Some(speaker) => track_name == format!("{}:{speaker}", lane.name),
            None => track_name == lane.name,
        })
        .unwrap();
    config
        .prepare_lane(
            &lane,
            PrepareOptions {
                clock_id: 7,
                profile: ProfileInput {
                    id: profile.into(),
                    version: "v1".into(),
                    path: work.join("profile.json"),
                },
                catalog_path: catalog.map(|_| work.join("catalog.json")),
                catalog: catalog.unwrap_or_default(),
                sync_profile: None,
            },
            &otohane_io::work::PreparationContext::new(None),
        )
        .unwrap()
}

pub(crate) struct Fixture {
    pub(crate) root: tempfile::TempDir,
    pub(crate) track: PreparedTrack,
    pub(crate) asr: Observation,
    pub(crate) envelope: Observation,
    pub(crate) audible: DisjointSpans<Source>,
    pub(crate) protected: DisjointSpans<Source>,
    pub(crate) analysis: PathBuf,
    pub(crate) analysis_id: ContentHash,
    pub(crate) output: PathBuf,
}
impl Fixture {
    pub(crate) fn new() -> Self {
        Self::with_prepared(false, false, 48_960, write_wav, prepared)
    }

    pub(crate) fn with_prepared(
        stepped_joins: bool,
        companion: bool,
        audible_head: i64,
        write_edit: impl FnOnce(&Path, bool, f64, i64),
        prepare: impl FnOnce(&Path) -> PreparedTrack,
    ) -> Self {
        Self::with_transcript(
            stepped_joins,
            companion,
            audible_head,
            write_edit,
            prepare,
            ["声"; 2],
            &[(144_000, 146_400)],
        )
    }

    pub(crate) fn with_transcript(
        stepped_joins: bool,
        companion: bool,
        audible_head: i64,
        write_edit: impl FnOnce(&Path, bool, f64, i64),
        prepare: impl FnOnce(&Path) -> PreparedTrack,
        text: [&str; 2],
        performance: &[(i64, i64)],
    ) -> Self {
        Self::with_audio(
            stepped_joins,
            companion,
            audible_head,
            write_edit,
            |_| {},
            "{edit: edit.wav}",
            prepare,
            text,
            performance,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The fixture declares independent media, script and timeline inputs"
    )]
    pub(crate) fn with_audio(
        stepped_joins: bool,
        companion: bool,
        audible_head: i64,
        write_edit: impl FnOnce(&Path, bool, f64, i64),
        write_extra: impl FnOnce(&Path),
        audio: &str,
        prepare: impl FnOnce(&Path) -> PreparedTrack,
        text: [&str; 2],
        performance: &[(i64, i64)],
    ) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let work = temporary.path();
        let track_list = if companion {
            "tracks:\n  - Tr1\n  - track: Tr2\n    audio: {edit: second.wav}"
        } else {
            "tracks: [Tr1]"
        };
        write_config(work, track_list, audio, "");
        fs::write(work.join("script.txt"), "台詞です\n別の台詞です\n").unwrap();
        fs::write(work.join("profile.json"), b"{}").unwrap();
        write_edit(&work.join("edit.wav"), stepped_joins, 2_000.0, audible_head);
        write_extra(work);
        if companion {
            write_wav(&work.join("second.wav"), false, 4_000.0, audible_head);
        }
        let track = prepare(work);
        let clock = track.snapshot.bundle().clock();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let spans = |parts: &[(i64, i64)]| {
            DisjointSpans::new(
                clock,
                parts
                    .iter()
                    .map(|&(start, end)| range(start, end))
                    .collect(),
            )
            .unwrap()
        };
        let mut sounds = vec![(0, audible_head), (335_040, FRAMES)];
        sounds.extend_from_slice(performance);
        let audible = spans(&sounds);
        let protected = spans(&[(47_520, 48_960), (335_040, 336_480)]);
        let asr = verified_speech(&track, &[(text[0], 0, 48_000), (text[1], 336_000, FRAMES)]);
        let envelope = test_envelope(&track, |range| audible.intersects(range).unwrap());
        let analysis_root = work.join("analysis");
        let analysis_id = pass::analyze_recorded(
            &track,
            &asr,
            &envelope,
            &audible,
            &protected,
            None,
            &analysis_root,
        )
        .unwrap();

        let output = work.join("output");
        Self {
            root: temporary,
            track,
            asr,
            envelope,
            audible,
            protected,
            analysis: analysis_root,
            analysis_id,
            output,
        }
    }

    pub(crate) fn analysis_path(&self) -> PathBuf {
        self.analysis
            .join(self.analysis_id.to_hex())
            .join("analysis.json")
    }

    pub(crate) fn archived_analysis(&self) -> otohane_io::analysis::AnalysisArtifact {
        analysis_at(&self.track, &self.analysis, self.analysis_id)
    }

    pub(crate) fn edit(&self, keep_all: bool) -> ReadyEditLedgerV3 {
        let archive = self.archived_analysis();
        let drops = if keep_all {
            vec![]
        } else {
            gap_drops(&archive, DropReasonV3::Wait)
        };
        voice_edit(&archive, &drops, &[])
    }

    pub(crate) fn options<'a>(&'a self, binary: &'a Path) -> VoicePassOptions<'a> {
        voice_pass_options(
            self.root.path(),
            binary,
            &self.output,
            self.track.snapshot.bundle().clock(),
        )
    }

    pub(crate) fn finish(&self, binary: &Path) -> pass::VoicePassOutcome {
        self.pass(binary)
            .track(&prepared(self.root.path()))
            .build(&self.edit(false))
            .unwrap()
    }
}

pub(crate) struct BuildHarness<'a> {
    fixture: &'a Fixture,
    track: &'a PreparedTrack,
    analysis: ContentHash,
    options: VoicePassOptions<'a>,
}

impl Fixture {
    pub(crate) fn pass<'a>(&'a self, renderer: &'a Path) -> BuildHarness<'a> {
        BuildHarness {
            fixture: self,
            track: &self.track,
            analysis: self.analysis_id,
            options: self.options(renderer),
        }
    }
}

impl<'a> BuildHarness<'a> {
    pub(crate) fn track(mut self, track: &'a PreparedTrack) -> Self {
        self.track = track;
        self
    }
    pub(crate) fn analysis(mut self, id: ContentHash) -> Self {
        self.analysis = id;
        self
    }
    pub(crate) fn output(mut self, path: &'a Path) -> Self {
        self.options.output = path;
        self
    }
    pub(crate) fn options(mut self, options: VoicePassOptions<'a>) -> Self {
        self.options = options;
        self
    }
    pub(crate) fn build(
        self,
        edit: &ReadyEditLedgerV3,
    ) -> Result<pass::VoicePassOutcome, pass::VoicePassError> {
        pass::finish_edit(
            self.track,
            &self.fixture.analysis,
            self.analysis,
            edit,
            self.options,
            vec![],
        )
    }
    pub(crate) fn check(
        self,
        edit: &Path,
        id: otohane_io::build_artifacts::BuildId,
        update: bool,
    ) -> Result<pass::VoicePassOutcome, pass::VoicePassError> {
        pass::check_published_edit(
            self.track,
            &self.fixture.analysis,
            self.analysis,
            checked_edit(edit),
            self.options,
            id,
            update,
        )
    }
}

pub(crate) fn script_line(track: &PreparedTrack, number: usize) -> &otohane_io::script::Line {
    track
        .script
        .lines
        .iter()
        .find(|line| line.line_number == number)
        .unwrap()
}

pub(crate) fn asset(work: &Path, id: &str, frames: i64) -> otohane_io::se::CatalogEntry {
    let path = work.join(format!("{id}.wav"));
    otohane_io::se::CatalogEntry {
        id: id.into(),
        category_id: None,
        rate: RATE,
        channels: 2,
        frames: frames as u64,
        sha256: otohane_io::snapshot::hash_path(&path).unwrap().to_hex(),
        path,
    }
}

pub(crate) fn write_config(work: &Path, tracks: &str, audio: &str, extra: &str) {
    fs::write(work.join("otohane.yaml"), format!("work_id: synthetic\n{tracks}\nscript: script.txt\nediting_profile: profile.json\naudio: {audio}\noutput: output\n{extra}")).unwrap();
}

impl Fixture {
    pub(crate) fn analyze(
        &self,
        asr: &Observation,
        envelope: &Observation,
        audible: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
        borrowable: Option<&DisjointSpans<Source>>,
    ) -> (ContentHash, otohane_io::analysis::AnalysisArtifact) {
        let id = pass::analyze_recorded(
            &self.track,
            asr,
            envelope,
            audible,
            protected,
            borrowable,
            &self.analysis,
        )
        .unwrap();
        (id, analysis_at(&self.track, &self.analysis, id))
    }

    pub(crate) fn published_build_count(&self) -> usize {
        fs::read_dir(self.output.join("synthetic_Tr1"))
            .unwrap()
            .count()
    }

    pub(crate) fn reference_render(
        &self,
        binary: &Path,
        ready: &ReadyEditLedgerV3,
    ) -> otohane_render::voice_build::VoiceBuildEvidence {
        use otohane_plan::{edit_v3::plan_voice_v3, gain_plan::GainOutcome};
        use otohane_render::{
            gain::{measure_work_gain_for_work_cached, RetainedTrack},
            voice_build::{render_with_work_and_qc_with_runtime, VoiceQcInputs},
        };
        let mut plan = self.options(binary).plan;
        let snapshot = &self.track.snapshot;
        let root = self.root.path();
        let retained = plan_voice_v3(snapshot, ready, plan.clone()).unwrap();
        let work = self.track.load_build_work(root).unwrap();
        let gain = measure_work_gain_for_work_cached(
            &work,
            &[RetainedTrack {
                snapshot,
                ir: &retained,
            }],
            None,
            &Default::default(),
            None,
        )
        .unwrap()
        .outcome;
        let GainOutcome::Ready(gain) = gain else {
            panic!("{gain:?}")
        };
        plan.gain = gain.tracks.as_slice()[0].voice_gain;
        let reference_ir = plan_voice_v3(snapshot, ready, plan).unwrap();
        render_with_work_and_qc_with_runtime(
            &self.track,
            &reference_ir,
            &work,
            binary,
            &root.join("reference"),
            None,
            VoiceQcInputs::default(),
            None,
        )
        .unwrap()
    }
}

pub(crate) fn recorded_work(root: &Path, script: &str, segments: Value) -> PathBuf {
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    synthetic_work(&work, "raw.wav");
    fs::write(work.join("script.txt"), script).unwrap();
    let wav = work.join("raw.wav");
    write_wav(&wav, false, 2_000.0, 48_000);
    save_json(
        root.join("asr.json"),
        &recorded_asr_frames(file_sha(&wav), FRAMES, segments),
    );
    save_json(root.join("profile.json"), &json!({}));
    save_json(
        root.join("recording.json"),
        &profile_recording("synthetic", json!({"Tr1":{"asr":"asr.json"}})),
    );
    work
}

pub(crate) fn coverage_work(root: &Path, heading: &str, repeated_read: &str) -> PathBuf {
    let script = format!("{heading}長い一度だけの未収録行\n[SE: ghost停止]\n[演技: 叫び]\nお疲れさまでした。\nこんばんは。\nあしたははれです。\nおんど。\nうん、えへへ。\nおはよう。\nおはよう。\n");
    let segments = [
        ("お疲れさまでした。", 24000, 48000),
        ("こんぱんは。", 60000, 72000),
        ("こんばんは。", 84000, 96000),
        ("あしたはれです。", 108000, 132000),
        ("おんと。", 144000, 156000),
        ("うん、えへへ。", 168000, 180000),
        (repeated_read, 192000, 204000),
        (repeated_read, 216000, 228000),
    ]
    .map(|(text, start, end)| json!({"text":text, "range":[start,end], "position_verified":true}));
    recorded_work(root, &script, json!(segments))
}

pub(crate) fn add_intake_marker(work: &Path) {
    let config = work.join("otohane.yaml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        config,
        text.replace("{edit: raw.wav}", "{edit: raw.wav, marker: marker.wav}"),
    )
    .unwrap();
    write_wav(&work.join("marker.wav"), false, 2_000.0, 48_000);
}

impl Fixture {
    pub(crate) fn spans(&self, ranges: &[(i64, i64)]) -> DisjointSpans<Source> {
        let clock = self.track.snapshot.bundle().clock();
        let ranges = ranges
            .iter()
            .map(|&(start, end)| {
                otohane_plan::interval::SourceRange::from_values(clock, start, end).unwrap()
            })
            .collect();
        DisjointSpans::new(clock, ranges).unwrap()
    }

    pub(crate) fn measure(
        &self,
        asr: &Observation,
        protected: &DisjointSpans<Source>,
        evidence: &[otohane_plan::gap_discovery::IndependentGapEvidence],
        out: &Path,
    ) -> std::io::Result<ContentHash> {
        pass::analyze_measured_pcm(
            &self.track,
            self.root.path(),
            pass::AnalysisInputs {
                asr,
                protected,
                confirmed_clean: Some(&DisjointSpans::empty(protected.clock())),
                local: None,
                additional: evidence,
            },
            out,
        )
    }
    pub(crate) fn build_edit(
        &self,
        id: ContentHash,
        ready: &ReadyEditLedgerV3,
        options: VoicePassOptions<'_>,
    ) -> Result<pass::VoicePassOutcome, pass::VoicePassError> {
        pass::finish_edit(&self.track, &self.analysis, id, ready, options, vec![])
    }

    pub(crate) fn archived(&self, id: ContentHash) -> otohane_io::analysis::AnalysisArtifact {
        read_archive(self.analysis.join(id.to_hex()), &self.track.snapshot)
    }

    pub(crate) fn analyze_asr(
        &self,
        asr: &Observation,
        clean: Option<&DisjointSpans<Source>>,
    ) -> std::io::Result<ContentHash> {
        pass::analyze_recorded(
            &self.track,
            asr,
            &self.envelope,
            &self.audible,
            &self.protected,
            clean,
            &self.analysis,
        )
    }

    pub(crate) fn transcript(&self) -> AsrTranscript {
        let ObservationState::Observed(ObservationValue::Asr(transcript)) = self.asr.state() else {
            panic!("fixture ASR")
        };
        transcript.clone()
    }

    pub(crate) fn check_edit(
        &self,
        analysis: ContentHash,
        edit: CheckedEdit,
        options: VoicePassOptions<'_>,
        build: otohane_io::build_artifacts::BuildId,
        update: bool,
    ) -> Result<pass::VoicePassOutcome, pass::VoicePassError> {
        pass::check_published_edit(
            &self.track,
            &self.analysis,
            analysis,
            edit,
            options,
            build,
            update,
        )
    }
}

pub(crate) const SCRIPT_READS: [(&str, i64, i64); 7] = [
    ("あしたはいいてんきですね", 0, 10_000),
    ("いていく…", 10_000, 13_000),
    ("いいてんきですね", 13_000, 21_000),
    ("おさきにしつれいします", 21_000, 30_000),
    ("ふぅ、ふぅ…うん", 30_000, 37_000),
    ("かたかたかたかた", 37_000, 48_000),
    ("それではまたあいましょう", 336_000, FRAMES),
];

pub(crate) fn synthetic_work(work: &Path, edit: &str) {
    fs::write(
        work.join("otohane.yaml"),
        format!(
            "work_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {{edit: {edit}}}\n"
        ),
    )
    .unwrap();
}
