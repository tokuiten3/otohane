use std::{collections::BTreeMap, fs, io, path::Path};

use otohane_plan::se::SePlacement;
use otohane_render::projection::session::SeRegionProjection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::invalid;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeRenderReport {
    pub schema: String,
    pub snapshot_sha256: String,
    pub ir_sha256: String,
    pub pan_mapping: Value,
    pub se_rate_conversions: BTreeMap<String, Value>,
    pub placement_sources: BTreeMap<String, PlacementSource>,
    pub findings: Vec<SrcClipping>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementSource {
    pub asset_id: String,
    pub asset_rate: u32,
    pub source: [i64; 2],
    pub program: [i64; 2],
    pub track_id: String,
    pub net_gain_db: f64,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SrcClipping {
    pub kind: String,
    pub severity: String,
    pub asset_id: String,
    pub clipped_samples: u64,
}

impl SeRenderReport {
    pub(super) fn new(snapshot_sha256: String, ir_sha256: String) -> Self {
        Self {
            schema: "otohane.se-render-report.v1".into(),
            snapshot_sha256,
            ir_sha256,
            pan_mapping: json!({
                "version": "soundcraft-dual-panner-v1",
                "mono_center": {
                    "law": "minus_3_db",
                    "gain_db_per_channel": -3,
                    "output_gain_per_channel": 10_f64.powf(-3.0 / 20.0),
                },
                "stereo_center": {"law": "dual_panner", "left": -1, "right": 1, "gain_db": 0},
            }),
            se_rate_conversions: BTreeMap::new(),
            placement_sources: BTreeMap::new(),
            findings: Vec::new(),
        }
    }

    pub(super) fn conversion(&mut self, id: &str, record: Value) -> io::Result<()> {
        let clipped = record["clipped_samples"]
            .as_u64()
            .ok_or_else(|| invalid("SE rate conversion has no clipping count"))?;
        if clipped > 0 {
            self.findings.push(SrcClipping {
                kind: "se_src_clipping".into(),
                severity: "report".into(),
                asset_id: id.into(),
                clipped_samples: clipped,
            });
        }
        self.se_rate_conversions.insert(id.into(), record);
        Ok(())
    }

    pub(super) fn placement(&mut self, effect: &SePlacement, region: &SeRegionProjection) {
        let source = effect.source();
        let program = effect.program();
        self.placement_sources.insert(
            effect.id().as_str().into(),
            PlacementSource {
                asset_id: effect.asset().media().id().as_str().into(),
                asset_rate: source.clock().rate().hz(),
                source: [source.start().value(), source.end().value()],
                program: [program.start().value(), program.end().value()],
                track_id: region.track_id.clone(),
                net_gain_db: region.instruction_gain_db,
            },
        );
    }
}

pub(super) fn write(path: &Path, document: &impl Serialize) -> io::Result<()> {
    fs::write(path, serde_json::to_vec_pretty(document).map_err(invalid)?)
}
