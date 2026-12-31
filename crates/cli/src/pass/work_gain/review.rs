use super::{GainReceipt, MAX_OFFSET_BOOST_DB};
use crate::pass::checks::mix_review;
use otohane_plan::decisions::Severity;
use std::{collections::BTreeMap, io};

pub(in crate::pass) fn check_offset_boost(
    track_id: &str,
    gain: &GainReceipt,
    physical: &[otohane_render::physical_qc::PhysicalResult],
) -> io::Result<Option<otohane_plan::measurement::MeasurementResult<serde_json::Value>>> {
    use serde_json::json;

    let Some(track) = gain.tracks.get(track_id) else {
        return Ok(None);
    };
    if track.offset_db < MAX_OFFSET_BOOST_DB {
        return Ok(None);
    }
    let record = mix_review(
        physical,
        "gain offset review",
        "gain-offset-boost-check",
        BTreeMap::from([(
            "max_offset_boost_db".into(),
            format!("{MAX_OFFSET_BOOST_DB:.1}"),
        )]),
        "CAL-03",
    )?;
    let id = "gain.offset.boost".to_owned();
    let applied_gain_db = track.applied_gain_db.unwrap_or_default();
    let reason = format!(
        "トラック間オフセットが {:+.1} dB（適用ゲイン {:+.1} dB、中央値 {:.1} LUFS に対し {:.1} LUFS）と大きく、ノイズ床が耳につく恐れがあります",
        track.offset_db, applied_gain_db, gain.median_lufs, track.integrated_lufs
    );
    let value = json!({
        "track_id": track_id,
        "offset_db": track.offset_db,
        "applied_gain_db": applied_gain_db,
        "integrated_lufs": track.integrated_lufs,
        "median_lufs": gain.median_lufs,
        "max_offset_boost_db": MAX_OFFSET_BOOST_DB,
    });
    record(id, Severity::Review, reason, value).map(Some)
}
