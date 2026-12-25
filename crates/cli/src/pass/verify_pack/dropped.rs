use crate::commands::util::InvalidResultExt;
use std::{collections::BTreeMap, fs, io, path::Path};

use otohane_io::{
    audio::{with_verified_audio, AudioReader},
    filesystem::{publish_directory, publish_file},
    snapshot::hash_path,
    work::Work,
};
use otohane_plan::{
    decisions::SourceBinding,
    edit_v3::{EditLedgerV3, NonLexicalDrop, SegmentKindV3},
    interval::DisjointSpans,
    snapshot::ContentHash,
    time::Source,
};
use serde::{Deserialize, Serialize};

use super::{clips, invalid, listening_index_changed, Inputs, Manifest, Timeline};
use crate::pass::{drop_levels, edit::AdjacentNonLexicalLine};

const DIRECTORY: &str = "dropped";
type Range = [i64; 2];

#[derive(Default)]
pub(super) struct Plan {
    candidates: Vec<Candidate>,
    quiet_floor_dbfs: Option<f64>,
}

struct Candidate {
    clip: DroppedClip,
    include: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DroppedClip {
    pub(super) clip_id: String,
    pub(super) segment_id: String,
    reason: otohane_plan::edit_v3::DropReasonV3,
    note: Option<String>,
    heard: Option<String>,
    source_range: Range,
    wav: String,
    wav_sha256: String,
    program_context: ProgramContext,
    #[serde(default)]
    applied_gain_db: f64,
    #[serde(default)]
    post_gain_peak_l_dbfs: f64,
    #[serde(default)]
    post_gain_peak_r_dbfs: f64,
    #[serde(default)]
    post_gain_peak_dbfs: f64,
    #[serde(default)]
    post_gain_rms_dbfs: f64,
    #[serde(default)]
    post_gain_max_200ms_dbfs: f64,
    #[serde(default)]
    floor_excess_db: Option<f64>,
    #[serde(default)]
    pub(super) non_quiet_wait_drop: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) non_lexical_lines: Vec<AdjacentNonLexicalLine>,
}

impl DroppedClip {
    pub(super) fn required_clip(&self) -> Option<clips::Clip> {
        self.non_quiet_wait_drop.then(|| {
            clips::Clip::dropped(
                self.clip_id.clone(),
                self.wav.clone(),
                self.wav_sha256.clone(),
                self.source_range,
                self.applied_gain_db,
            )
        })
    }

    fn measure(
        &mut self,
        reader: &mut AudioReader,
        quiet_floor_dbfs: Option<f64>,
    ) -> io::Result<()> {
        let levels = drop_levels::measure(
            reader,
            self.source_range,
            self.applied_gain_db,
            quiet_floor_dbfs,
        )?;
        [self.post_gain_peak_l_dbfs, self.post_gain_peak_r_dbfs] = levels.peak_dbfs;
        self.post_gain_peak_dbfs = levels.peak();
        self.post_gain_rms_dbfs = levels.rms_dbfs;
        self.post_gain_max_200ms_dbfs = levels.max_window_dbfs;
        self.floor_excess_db = levels.floor_excess_db;
        self.non_quiet_wait_drop = self.reason.is_wait_or_noise() && levels.non_quiet();
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProgramContext {
    before: Option<ProgramAnchor>,
    after: Option<ProgramAnchor>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProgramAnchor {
    source_frame: i64,
    program_frame: i64,
    seam_clip_id: Option<String>,
}

fn program_context(
    retained: &[(Range, Range)],
    seams: &BTreeMap<i64, String>,
    [start, end]: Range,
) -> ProgramContext {
    let left = retained[..retained.partition_point(|(source, _)| source[0] < start)].last();
    let right = retained.get(retained.partition_point(|(source, _)| source[1] <= end));
    let anchor = |(source, program): &(Range, Range), frame| {
        let program_frame = program[0] + (frame - source[0]);
        ProgramAnchor {
            source_frame: frame,
            program_frame,
            seam_clip_id: seams.get(&program_frame).cloned(),
        }
    };
    let shared = left == right;
    ProgramContext {
        before: left.map(|item| anchor(item, if shared { start } else { item.0[1] })),
        after: right.map(|item| anchor(item, if shared { end } else { item.0[0] })),
    }
}

pub(super) fn plan(
    ledger: &EditLedgerV3,
    audible: &DisjointSpans<Source>,
    timeline: &Timeline,
    applied_gain_db: f64,
    quiet_floor_dbfs: Option<f64>,
    non_lexical_drops: &[NonLexicalDrop],
    has_published_edit: bool,
) -> io::Result<Plan> {
    let mut retained: Vec<_> = timeline.retained_ranges().collect();
    retained.sort_unstable_by_key(|(source, _)| source[0]);
    let seams = timeline
        .seam_frames()
        .enumerate()
        .map(|(index, frame)| (frame, clips::seam_clip_id(index)))
        .collect();
    let mut candidates = Vec::new();
    let mut adjacent = BTreeMap::<_, Vec<_>>::new();
    for drop in non_lexical_drops {
        adjacent
            .entry(&drop.segment_id)
            .or_default()
            .push(drop.into());
    }
    for (index, (segment, range)) in ledger.resolved_segments().enumerate() {
        let SegmentKindV3::Drop {
            reason,
            note,
            heard,
            performance_lines,
            ..
        } = &segment.kind
        else {
            continue;
        };
        let non_lexical_lines = adjacent.remove(&segment.id).unwrap_or_default();
        let include = has_published_edit
            && (!non_lexical_lines.is_empty()
                || heard.is_some()
                || !performance_lines.is_empty()
                || audible.intersects(range).or_invalid()?);
        if !include && !reason.is_wait_or_noise() {
            continue;
        }
        let source_range = [range.start().value(), range.end().value()];
        let clip_id = ledger.binding().clip_id("drop", index);
        let clip = DroppedClip {
            wav: format!("{DIRECTORY}/{clip_id}.wav"),
            clip_id,
            segment_id: segment.id.as_str().into(),
            reason: *reason,
            note: note.clone(),
            heard: heard.as_ref().map(|id| id.as_str().into()),
            source_range,
            wav_sha256: String::new(),
            program_context: program_context(&retained, &seams, source_range),
            applied_gain_db,
            post_gain_peak_l_dbfs: 0.0,
            post_gain_peak_r_dbfs: 0.0,
            post_gain_peak_dbfs: 0.0,
            post_gain_rms_dbfs: 0.0,
            post_gain_max_200ms_dbfs: 0.0,
            floor_excess_db: None,
            non_quiet_wait_drop: false,
            non_lexical_lines,
        };
        candidates.push(Candidate { clip, include });
    }
    Ok(Plan {
        candidates,
        quiet_floor_dbfs,
    })
}

#[derive(Default)]
pub(super) struct PendingClips {
    stage: Option<tempfile::TempDir>,
    new_directory: bool,
}

pub(super) fn prepare(
    pack: &Path,
    input: &Inputs<'_>,
    source: &SourceBinding,
    plan: Plan,
    previous: Option<&Manifest>,
) -> io::Result<(Vec<DroppedClip>, PendingClips)> {
    if plan.candidates.is_empty() {
        return Ok((Vec::new(), PendingClips::default()));
    }
    let (_, _, audio) = Work::probe_track(input.work, input.track, true)?;
    let audio = audio.expect("requested source path");
    let sha = ContentHash::parse_hex(source.sha256()).or_invalid()?;
    let dir = pack.join(DIRECTORY);
    let (dropped, staged, new_directory) = with_verified_audio(&audio, sha, |reader| {
        let info = reader.info();
        if info.frames != source.frame_count() as u64
            || info.sample_rate != source.clock().rate().hz()
            || !matches!(info.channels, 1 | 2)
        {
            return Err(invalid("原音の形式が編集台帳と一致しません"));
        }
        let mut dropped = Vec::new();
        for Candidate { mut clip, include } in plan.candidates {
            clip.measure(reader, plan.quiet_floor_dbfs)?;
            if include || clip.non_quiet_wait_drop {
                dropped.push(clip);
            }
        }
        if dropped.is_empty() {
            return Ok((dropped, None, false));
        }
        if let Some(previous) = previous {
            if dropped
                .iter()
                .filter(|clip| clip.non_quiet_wait_drop)
                .any(|clip| {
                    !previous
                        .required_clips
                        .iter()
                        .any(|required| required.clip_id == clip.clip_id)
                })
            {
                return Err(listening_index_changed());
            }
        }
        let previously_published =
            previous.is_some_and(|manifest| !manifest.dropped_clips.is_empty());
        let new_directory = match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => false,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !previously_published => true,
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid("dropped はディレクトリである必要があります")),
        };
        let mut staged = None;
        for clip in &mut dropped {
            let name = format!("{}.wav", clip.clip_id);
            let path = dir.join(&name);
            let newly_annotated = !clip.non_lexical_lines.is_empty()
                && previous.is_some_and(|manifest| {
                    !manifest
                        .dropped_clips
                        .iter()
                        .any(|old| old.clip_id == clip.clip_id)
                });
            let missing = || {
                fs::symlink_metadata(&path)
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            };
            clip.wav_sha256 = if new_directory || (newly_annotated && missing()) {
                if staged.is_none() {
                    staged = Some(tempfile::tempdir_in(pack)?);
                }
                let stage = staged.as_ref().expect("temporary drop directory");
                clips::cut_range(reader, clip.source_range, Some(&stage.path().join(name)))?
            } else {
                let expected = clips::cut_range(reader, clip.source_range, None)?;
                if hash_path(&path)?.to_hex() != expected {
                    return Err(invalid(format!(
                        "クリップが原音と一致しません {}",
                        clip.clip_id
                    )));
                }
                expected
            };
        }
        Ok((dropped, staged, new_directory))
    })?;
    Ok((
        dropped,
        PendingClips {
            stage: staged,
            new_directory,
        },
    ))
}

impl PendingClips {
    pub(super) fn publish(self, pack: &Path) -> io::Result<()> {
        let Some(staged) = self.stage else {
            return Ok(());
        };
        let dir = pack.join(DIRECTORY);
        if self.new_directory {
            publish_directory(&dir, |stage| {
                for entry in fs::read_dir(staged.path())? {
                    let entry = entry?;
                    fs::rename(entry.path(), stage.join(entry.file_name()))?;
                }
                Ok(())
            })?;
        } else {
            for entry in fs::read_dir(staged.path())? {
                let entry = entry?;
                publish_file(&dir.join(entry.file_name()), |file| {
                    io::copy(&mut fs::File::open(entry.path())?, file).map(|_| ())
                })?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_anchors_follow_source_neighbors_across_reordered_items() {
        let retained = [([10, 40], [35, 65]), ([60, 90], [0, 30])];
        let seams = BTreeMap::from([(30, "seam-001".into()), (35, "seam-002".into())]);
        let context = program_context(&retained, &seams, [40, 60]);
        assert_eq!(context.before.unwrap().program_frame, 65);
        assert_eq!(context.after.unwrap().program_frame, 0);

        let head = program_context(&retained, &seams, [0, 10]);
        assert!(head.before.is_none());
        assert_eq!(
            head.after.unwrap().seam_clip_id.as_deref(),
            Some("seam-002")
        );
        let tail = program_context(&retained, &seams, [90, 100]);
        assert!(tail.after.is_none());
        assert_eq!(
            tail.before.unwrap().seam_clip_id.as_deref(),
            Some("seam-001")
        );
    }

    #[test]
    fn borrowed_wait_uses_its_rendered_endpoints() {
        let retained = [([10, 90], [0, 80])];
        let context = program_context(&retained, &BTreeMap::new(), [40, 60]);
        let before = context.before.unwrap();
        let after = context.after.unwrap();
        assert_eq!([before.program_frame, after.program_frame], [30, 50]);
        assert!(before.seam_clip_id.is_none());
        assert!(after.seam_clip_id.is_none());
    }
}
