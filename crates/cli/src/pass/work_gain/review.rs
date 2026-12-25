use super::{GainReceipt, MAX_OFFSET_BOOST_DB};
use crate::pass::invalid;
use otohane_plan::snapshot::ContentHash;
use std::{collections::BTreeMap, io};

pub(super) fn is_excessive_offset_boost(offset_db: f64) -> bool {
    offset_db >= MAX_OFFSET_BOOST_DB
}

pub(in crate::pass) fn check_offset_boost(
    track_id: &str,
    gain: &GainReceipt,
    physical: &[otohane_render::physical_qc::PhysicalResult],
) -> io::Result<Option<otohane_plan::measurement::MeasurementResult<serde_json::Value>>> {
    use otohane_plan::{
        decisions::Severity,
        measurement::{
            Finding, FindingInput, MeasurementContext, MeasurementContextInput, MeasurementResult,
            MeasurementState,
        },
        observation::{MethodIdentity, MethodIdentityInput},
        snapshot::VersionedContent,
    };
    use serde_json::json;

    let Some(track) = gain.tracks.get(track_id) else {
        return Ok(None);
    };
    if !is_excessive_offset_boost(track.offset_db) {
        return Ok(None);
    }
    let mix = physical
        .iter()
        .find(|result| result.context().id().as_str() == "mix.geometry")
        .ok_or_else(|| invalid("gain offset review has no measured mix identity"))?;
    let target = mix.context().target();
    let implementation =
        VersionedContent::contract("gain-offset-boost-check", "v1").map_err(invalid)?;
    let method = MethodIdentity::new(MethodIdentityInput {
        parameters: BTreeMap::from([(
            "max_offset_boost_db".into(),
            format!("{MAX_OFFSET_BOOST_DB:.1}"),
        )]),
        parameters_hash: implementation.hash(),
        implementation,
        models: BTreeMap::new(),
        runtime: mix.context().method().runtime.clone(),
        provider: "otohane-cli".into(),
    })
    .map_err(invalid)?;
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
    let context = MeasurementContext::new(MeasurementContextInput {
        id: id.clone(),
        check_id: id.clone(),
        target: target.clone(),
        method,
        required: false,
        conditions: BTreeMap::from([("contract".into(), "CAL-03".into())]),
    })
    .map_err(invalid)?;
    let material = serde_json::to_vec(&(
        &id,
        &reason,
        &value,
        target.snapshot_id().to_hex(),
        target.ir_hash().map(ContentHash::to_hex),
        target.pcm_hash().map(ContentHash::to_hex),
        context.method().implementation.hash().to_hex(),
    ))
    .map_err(invalid)?;
    let finding = Finding::new(
        FindingInput {
            id,
            fingerprint: crate::pass::digest(&material)?,
            severity: Severity::Review,
            reason,
        },
        &context,
    )
    .map_err(invalid)?;
    let result = MeasurementResult::new(context, MeasurementState::Measured(value), vec![finding])
        .map_err(invalid)?;
    Ok(Some(result))
}
