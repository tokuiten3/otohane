use crate::util::{invalid, InvalidResultExt};
use crate::{pass::dialogue::RecordedDialogue, workflow::observation_unavailable};
use otohane_io::{filesystem::clone_or_copy, snapshot::hash_path, work::PreparedTrack};
use otohane_perception::{
    asr_alignment::{align_asr_windows, split_transcript_windows, RawTranscript},
    observation::{
        live_asr, live_ctc_emissions, load_ctc_replay, load_replay, publish_ctc_replay,
        publish_replay, replay_key, Binding, RawEmissions,
    },
    replay::ReplayStore,
};
use otohane_plan::{
    observation::{MethodIdentity, ModelIdentity, Observation, ObservationSubject},
    snapshot::{AudioIdentity, AudioRole, ContentHash},
};
use serde::Deserialize;
use std::{
    io,
    path::{Path, PathBuf},
};
mod g2p;
pub(super) use native::final_asr;
mod native;
use g2p::{dialogue, G2p, G2pBinding, G2pInput};

#[derive(Deserialize)]
#[serde(from = "Box<ConfiguredAcquisition>")]
pub(super) enum Acquisition {
    Configured(Box<ConfiguredAcquisition>),
    Installed,
    External(crate::pass::pack::asr::Response),
}

impl From<Box<ConfiguredAcquisition>> for Acquisition {
    fn from(value: Box<ConfiguredAcquisition>) -> Self {
        Self::Configured(value)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfiguredAcquisition {
    route: Route,
    asr_method: MethodIdentity,
    emission_method: MethodIdentity,
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum Route {
    Replay { cache: PathBuf },
}

fn emitted_matrix(observation: &Observation) -> io::Result<ContentHash> {
    observation
        .provenance()
        .and_then(|provenance| provenance.output_hashes.get("emission_sha256"))
        .copied()
        .ok_or_else(|| invalid("観測に emission の行列 SHA がありません"))
}

impl Acquisition {
    pub fn cloud_asr_selected(&self) -> bool {
        matches!(self, Self::Installed)
    }

    pub fn resolve_paths(&mut self, root: &Path) {
        if let Self::Configured(config) = self {
            config.resolve_paths(root);
        }
    }

    pub fn acquire(
        &self,
        track: &PreparedTrack,
        edit_path: &Path,
    ) -> io::Result<(Observation, RecordedDialogue)> {
        let _turn = otohane_foundation::execution::observation_turn();
        match self {
            Self::Configured(config) => config.acquire(track),
            Self::Installed => native::acquire(track, edit_path, None),
            Self::External(response) => native::acquire(track, edit_path, Some(response)),
        }
    }
}

impl ConfiguredAcquisition {
    pub fn resolve_paths(&mut self, root: &Path) {
        let resolve = |path: &mut PathBuf| *path = root.join(&*path);
        match &mut self.route {
            Route::Replay { cache } => resolve(cache),
        }
    }

    pub fn acquire(&self, track: &PreparedTrack) -> io::Result<(Observation, RecordedDialogue)> {
        match &self.route {
            Route::Replay { cache } => {
                let source = track
                    .snapshot
                    .audio(AudioRole::Edit)
                    .ok_or_else(|| invalid("原音がありません"))?;
                let inputs =
                    ObservationInputs::new(track, source, &self.asr_method, &self.emission_method)?;
                let (voice, emissions, g2p) = inputs.replay(cache)?;
                dialogue(voice, emissions, g2p, inputs.dictionary)
            }
        }
    }
}

fn isolate_source(dir: &Path, edit: &Path, expected: ContentHash) -> io::Result<PathBuf> {
    let path = dir.join("edit.wav");
    clone_or_copy(edit, &path)?;
    if hash_path(&path)? != expected {
        return Err(invalid("複製した原音の SHA が snapshot と一致しません"));
    }
    Ok(path)
}

struct ObservationInputs<'a> {
    track: &'a PreparedTrack,
    source: &'a AudioIdentity,
    asr: Binding,
    ctc: Binding,
    asr_method: &'a MethodIdentity,
    emission_method: &'a MethodIdentity,
    asr_key: ContentHash,
    dictionary: ContentHash,
}

impl<'a> ObservationInputs<'a> {
    fn new(
        track: &'a PreparedTrack,
        source: &'a AudioIdentity,
        asr_method: &'a MethodIdentity,
        emission_method: &'a MethodIdentity,
    ) -> io::Result<Self> {
        let snapshot = &track.snapshot;
        let binding = |id: &str| Binding {
            id: id.into(),
            subject: ObservationSubject {
                role: AudioRole::Edit,
                media_id: Some(source.media().id().clone()),
                range: snapshot.bundle().extent(),
            },
        };
        let asr = binding("cloud-asr");
        let ctc = binding("ctc-emissions");
        let asr_key = replay_key(snapshot, &asr, asr_method)
            .or_invalid()?
            .ok_or_else(|| invalid("ASR の既知モデル SHA が必要です"))?;
        let Some(ModelIdentity::Known { sha256: dictionary }) = asr_method.models.get("g2p") else {
            return Err(invalid("既知の G2P 辞書 SHA が必要です"));
        };
        Ok(Self {
            track,
            source,
            asr,
            ctc,
            asr_method,
            emission_method,
            asr_key,
            dictionary: *dictionary,
        })
    }
    fn g2p_binding(&self, voice: &Observation) -> io::Result<G2pBinding> {
        G2pBinding::new(
            self.track,
            voice,
            self.asr_key,
            self.dictionary,
            self.source.sha256(),
        )
    }
    fn replay(&self, cache: &Path) -> io::Result<(Observation, Observation, G2p)> {
        let store = ReplayStore::new(cache);
        let (voice, emissions) = self.replay_audio(&store)?.ok_or_else(|| {
            observation_unavailable(
                "asr_replay_missing",
                "同じ原音と条件の ASR replay がありません",
            )
        })?;
        let g2p = self.replay_g2p(&store, &voice)?.ok_or_else(|| {
            observation_unavailable(
                "g2p_replay_missing",
                "同じ台本・ASR・辞書の G2P replay がありません",
            )
        })?;
        Ok((voice, emissions, g2p))
    }

    fn replay_audio(&self, store: &ReplayStore) -> io::Result<Option<(Observation, Observation)>> {
        let snapshot = &self.track.snapshot;
        let Some(voice) = load_replay(store, snapshot, &self.asr, self.asr_method)
            .map_err(|error| observation_unavailable("asr_replay_invalid", error))?
        else {
            return Ok(None);
        };
        let (emissions, _) = self.restore_ctc(store)?.ok_or_else(|| {
            observation_unavailable(
                "emission_replay_missing",
                "同じ原音と条件の CTC emission replay がありません",
            )
        })?;
        if emitted_matrix(&voice)? != emitted_matrix(&emissions)? {
            return Err(observation_unavailable(
                "emission_replay_invalid",
                "ASR と CTC replay の行列 SHA が一致しません",
            ));
        }
        Ok(Some((voice, emissions)))
    }

    fn replay_g2p(&self, store: &ReplayStore, voice: &Observation) -> io::Result<Option<G2p>> {
        self.g2p_binding(voice)?.load(store)
    }

    fn restore_ctc(&self, store: &ReplayStore) -> io::Result<Option<(Observation, RawEmissions)>> {
        load_ctc_replay(store, &self.track.snapshot, &self.ctc, self.emission_method)
            .map_err(|e| observation_unavailable("emission_replay_invalid", e))
    }

    fn record_ctc(
        &self,
        store: &ReplayStore,
        raw: RawEmissions,
    ) -> io::Result<(Observation, RawEmissions)> {
        let snapshot = &self.track.snapshot;
        let observed = live_ctc_emissions(snapshot, &self.ctc, self.emission_method, &raw)
            .map_err(|e| observation_unavailable("server_emission_identity_mismatch", e))?;
        publish_ctc_replay(store, snapshot, &self.ctc, &observed, &raw)
            .map_err(|e| observation_unavailable("emission_replay_invalid", e))?;
        Ok((observed, raw))
    }

    fn finish(
        &self,
        store: &ReplayStore,
        raw: &RawTranscript,
        (emissions, raw_emission): (Observation, RawEmissions),
        identity: &serde_json::Value,
    ) -> io::Result<(Observation, Observation, G2p)> {
        let snapshot = &self.track.snapshot;
        let units = split_transcript_windows(raw)
            .map_err(|e| observation_unavailable("server_observation_invalid", e))?;
        let input = G2pInput::new(self.track, &units);
        let readings = input.readings()?;
        let document = align_asr_windows(raw, &units, &raw_emission, &readings, identity)
            .map_err(|e| observation_unavailable("server_observation_invalid", e))?;
        let voice = live_asr(snapshot, &self.asr, self.asr_method, &document)
            .map_err(|e| observation_unavailable("server_asr_identity_mismatch", e))?;
        if emitted_matrix(&voice)? != emitted_matrix(&emissions)? {
            return Err(observation_unavailable(
                "emission_replay_invalid",
                "ASR と CTC の行列 SHA が一致しません",
            ));
        }
        let g2p = input.bind(&voice, &readings, self.dictionary)?;
        let binding = self.g2p_binding(&voice)?;
        binding.publish(store, &g2p)?;
        publish_replay(store, snapshot, &self.asr, &voice, &document)
            .map_err(|e| observation_unavailable("asr_replay_invalid", e))?;
        Ok((voice, emissions, g2p))
    }
}
