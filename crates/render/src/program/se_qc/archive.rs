use super::*;
use crate::soundcraft::render::{IsolatedSeRenderer, ProjectionRender};
use sha2::{Digest, Sha256};
use std::{
    cell::{OnceCell, RefCell},
    fs,
};
const RECEIPT: &str = "se-qc.json";
const STEMS: &str = "se-stems";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IsolatedReceipt {
    placement_id: String,
    program_session_sha256: String,
    origin_frame: i64,
    end_frame: i64,
    region_ids: Vec<String>,
    renderer_binary_sha256: String,
    isolated_session_sha256: ContentHash,
    wav: WavReadback,
}

impl IsolatedReceipt {
    fn matches(
        &self,
        placement: &SePlacement,
        inputs: &ProgramPcm,
        origin: i64,
        stop: i64,
        regions: &[String],
    ) -> bool {
        self.placement_id == placement.id().as_str()
            && self.program_session_sha256 == inputs.session_sha256
            && self.renderer_binary_sha256 == inputs.renderer_sha256
            && self.origin_frame == origin
            && self.end_frame == stop
            && self.region_ids == regions
    }
}

#[derive(Deserialize)]
struct MediaManifest {
    snapshot_sha256: String,
    ir_sha256: String,
    session_sha256: String,
    media: Vec<MediaRecord>,
}

impl ProgramPcm {
    fn from_render(rendered: &ProjectionRender) -> io::Result<Self> {
        let wav = |name: &str| {
            rendered
                .wavs
                .get(name)
                .cloned()
                .ok_or_else(|| invalid(format!("missing {name} WAV readback")))
        };
        Ok(Self {
            snapshot_sha256: rendered.snapshot_sha256.clone(),
            timeline_sha256: rendered.ir_sha256.clone(),
            session_sha256: rendered.session_sha256.clone(),
            renderer_sha256: rendered.soundcraft.binary_sha256.clone(),
            voice: wav("voice")?,
            se: wav("se")?,
            isolate_partial_overlap: true,
            isolated_receipts: None,
        })
    }

    pub(super) fn conditions(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "contract".into(),
                "CAL-22/CAL-23/CAL-24/CAL-25/CAL-26".into(),
            ),
            (
                "windows".into(),
                "400 ms / 100 ms; overlap at least half; K weighted; exact event fallback".into(),
            ),
            ("voice_pcm_sha256".into(), self.voice.pcm_sha256.clone()),
            (
                "pcm_identity".into(),
                "SoundCraft packed PCM24 readback".into(),
            ),
        ])
    }
}

pub fn archive_se_levels(
    qc: SeLevelInputs<'_>,
    rendered: &ProjectionRender,
    binary: &Path,
    voice: Option<&crate::physical_qc::VoiceWav>,
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    let ir = qc.binding.ir();
    let soundcraft = qc.soundcraft;
    if ir.se().is_empty() {
        return Ok(vec![]);
    }
    let mut inputs = ProgramPcm::from_render(rendered)?;
    let isolated = OnceCell::new();
    let receipts = RefCell::new(BTreeMap::new());
    let measured = measure(qc, &inputs, &rendered.media, voice, |placement, span| {
        let renderer = isolated
            .get_or_init(|| IsolatedSeRenderer::open_for_projection(binary, soundcraft, rendered))
            .as_ref()
            .map_err(invalid)?;
        let (bus, proof, hash) =
            isolate(renderer, placement, span, ir.length(), soundcraft, &inputs)?;
        receipts
            .borrow_mut()
            .insert(placement.id().as_str().to_owned(), hash);
        Ok((bus, proof))
    })?;
    inputs.isolated_receipts = Some(receipts.into_inner());
    fs::write(
        soundcraft.join(RECEIPT),
        serde_json::to_vec_pretty(&inputs).map_err(invalid)?,
    )?;
    Ok(measured)
}

pub fn check_archived_se_levels(
    qc: SeLevelInputs<'_>,
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    let ir = qc.binding.ir();
    let soundcraft = qc.soundcraft;
    if ir.se().is_empty() {
        return Ok(vec![]);
    }
    let inputs: ProgramPcm =
        serde_json::from_slice(&fs::read(soundcraft.join(RECEIPT))?).map_err(invalid)?;
    let manifest: MediaManifest =
        serde_json::from_slice(&fs::read(soundcraft.join("render-manifest.json"))?)
            .map_err(invalid)?;
    if manifest.snapshot_sha256 != inputs.snapshot_sha256
        || manifest.ir_sha256 != inputs.timeline_sha256
        || manifest.session_sha256 != inputs.session_sha256
    {
        return Err(invalid("SE source manifest refers to a different program"));
    }
    let session_matches = OnceCell::new();
    measure(qc, &inputs, &manifest.media, None, |placement, span| {
        let receipts = inputs.isolated_receipts.as_ref().ok_or_else(|| {
            invalid("legacy SE stem receipt does not identify its placement or session")
        })?;
        let expected = receipts
            .get(placement.id().as_str())
            .ok_or_else(|| invalid("no bound SE stem receipt for this placement"))?;
        let session = session_matches.get_or_init(|| {
            crate::soundcraft::session::file_sha256(&soundcraft.join("session/program.scraft"))
        });
        if session.as_ref().ok() != Some(&inputs.session_sha256) {
            return Err(invalid(
                "archived SE program session differs from the receipt",
            ));
        }
        let path = stem_base(soundcraft, placement);
        let bytes = fs::read(path.with_extension("json"))?;
        if ContentHash::of(&bytes) != *expected {
            return Err(invalid(
                "archived SE stem receipt hash differs from the program receipt",
            ));
        }
        let receipt: IsolatedReceipt = serde_json::from_slice(&bytes).map_err(invalid)?;
        let (origin, stop, regions) = isolated_scope(placement, span, ir.length())?;
        if !receipt.matches(placement, &inputs, origin, stop, &regions) {
            return Err(invalid(
                "archived SE stem identifies a different placement or session",
            ));
        }
        let bus = Bus::read(
            &path.with_extension("wav"),
            &receipt.wav,
            stop - origin,
            origin,
        )?;
        Ok((
            bus,
            isolated_proof(origin, receipt.region_ids, &receipt.wav),
        ))
    })
}
fn isolated_scope(
    placement: &SePlacement,
    [start, end]: [i64; 2],
    frames: i64,
) -> io::Result<(i64, i64, Vec<String>)> {
    let origin = start.saturating_sub(WINDOW).max(0) / HOP * HOP;
    let stop = (end.saturating_add(WINDOW + HOP - 1) / HOP * HOP).min(frames);
    let count = placement.segment_count();
    if usize::try_from(count).map_err(invalid)? > crate::program::MAX_SESSION_REGIONS {
        return Err(invalid("SE expansion exceeds the session region limit"));
    }
    let regions = (0..count)
        .map(|iteration| region_id(placement.id().as_str(), iteration))
        .collect();
    Ok((origin, stop, regions))
}

fn stem_base(root: &Path, placement: &SePlacement) -> std::path::PathBuf {
    let id = Sha256::digest(placement.id().as_str().as_bytes());
    root.join(STEMS).join(format!("{id:x}"))
}

fn isolated_proof(origin: i64, regions: Vec<String>, wave: &WavReadback) -> IsolatedPcm {
    IsolatedPcm {
        origin_frame: origin,
        region_ids: regions,
        wav_sha256: wave.wav_sha256.clone(),
    }
}

fn isolate(
    renderer: &IsolatedSeRenderer,
    placement: &SePlacement,
    span: [i64; 2],
    frames: i64,
    soundcraft: &Path,
    inputs: &ProgramPcm,
) -> io::Result<(Bus, IsolatedPcm, ContentHash)> {
    let (origin, stop, regions) = isolated_scope(placement, span, frames)?;
    let scratch = tempfile::Builder::new()
        .prefix(".otohane-se-qc-")
        .tempdir_in(
            soundcraft
                .parent()
                .ok_or_else(|| invalid("missing SoundCraft parent"))?,
        )?;
    let output = scratch.path().join("se.wav");
    let stem = renderer
        .render(&regions, origin..stop, &output)
        .map_err(invalid)?;

    let dest = stem_base(soundcraft, placement);
    fs::create_dir_all(soundcraft.join(STEMS))?;
    let receipt = IsolatedReceipt {
        placement_id: placement.id().as_str().to_owned(),
        program_session_sha256: inputs.session_sha256.clone(),
        origin_frame: origin,
        end_frame: stop,
        region_ids: regions,
        renderer_binary_sha256: inputs.renderer_sha256.clone(),
        isolated_session_sha256: ContentHash::parse_hex(&stem.session_sha256).map_err(invalid)?,
        wav: stem.wav,
    };
    let bytes = serde_json::to_vec_pretty(&receipt).map_err(invalid)?;
    fs::rename(&output, dest.with_extension("wav"))?;
    let bus = build_timing::measure(TimingStage::IsolatedSeLoudness, || {
        Bus::read(
            &dest.with_extension("wav"),
            &receipt.wav,
            stop - origin,
            origin,
        )
    })?;
    fs::write(dest.with_extension("json"), &bytes)?;
    let proof = isolated_proof(origin, receipt.region_ids, &receipt.wav);
    Ok((bus, proof, ContentHash::of(&bytes)))
}
