use crate::commands::util::InvalidResultExt;
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use super::util::sha256_hex;
use otohane_dsp::synchronization::SyncProfile;
use otohane_io::{
    se::CatalogEntry,
    snapshot::ProfileInput,
    work::{PreparationContext, PrepareOptions, PreparedTrack, Profile, Track, Work},
};
use otohane_perception::{
    observation::{load_ctc_replay, Binding},
    replay::ReplayStore,
    setup::require_executable,
};
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{
        AsrPositionEvidence, AsrSegment, AsrTranscript, MethodIdentity, MethodIdentityInput,
        Observation, ObservationInput, ObservationOrigin, ObservationState, ObservationSubject,
        ObservationValue,
    },
    snapshot::{AudioRole, ContentHash, VersionedContent},
    time::{Clock, Program, Source},
};
use serde::Deserialize;

use super::{invalid, observation::Acquisition, state::read_json};
use crate::pass::{
    self,
    dialogue::{RecordedDialogue, RecordedWord},
};

const SOUNDCRAFT: &str = "soundcraft-cli";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    schema: String,
    profile_id: String,
    profile_version: String,
    default_profile: Option<PathBuf>,
    pub soundcraft: PathBuf,
    pub g2p_dictionary_sha256: Option<String>,
    pub acquisition: Option<Acquisition>,
    catalog: Option<PathBuf>,
    #[serde(default)]
    assets: Vec<CatalogEntry>,
    synchronization: Option<SyncProfile>,
    pub tracks: BTreeMap<String, RecordedInput>,
    #[serde(skip)]
    default_machine_track: RecordedInput,
}

#[derive(Clone)]
pub(super) struct PreparationPolicy {
    pub(super) profile: ProfileInput,
    pub(super) catalog: Option<PathBuf>,
    sync_profile: Option<SyncProfile>,
    installed: bool,
}

impl PreparationPolicy {
    pub(super) fn same_as(&self, other: &Self) -> bool {
        self.profile.id == other.profile.id
            && self.profile.version == other.profile.version
            && self.profile.path == other.profile.path
            && self.catalog == other.catalog
            && self.sync_profile == other.sync_profile
            && self.installed == other.installed
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordedInput {
    asr: Option<PathBuf>,
    pub script_match: Option<PathBuf>,
    local_alignment: Option<PathBuf>,
    #[serde(default)]
    protected: Vec<[i64; 2]>,
    #[serde(default)]
    confirmed_clean: Vec<[i64; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedAsr {
    schema: String,
    edit_sha256: String,
    coverage: Vec<[i64; 2]>,
    segments: Vec<RecordedSegment>,
    unplaced_ranges: Option<Vec<[i64; 2]>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedSegment {
    text: String,
    range: [i64; 2],
    position_verified: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedLocalAlignment {
    schema: String,
    snapshot_sha256: String,
    asr_sha256: String,
    replay_dir: PathBuf,
    emission_method: MethodIdentity,
    g2p_dictionary_sha256: String,
    line_romanizations: BTreeMap<String, String>,
    segment_words: BTreeMap<usize, Vec<RecordedWord>>,
    #[serde(default)]
    line_words: BTreeMap<String, Vec<RecordedWord>>,
    #[serde(default)]
    line_phones: BTreeMap<String, Vec<String>>,
}

impl RecordedLocalAlignment {
    fn load(
        path: &Path,
        track: &PreparedTrack,
        asr: &Observation,
        expected_dictionary: Option<&str>,
    ) -> io::Result<RecordedDialogue> {
        let bytes = fs::read(path)?;
        let recorded: Self = serde_json::from_slice(&bytes).or_invalid()?;
        let snapshot = &track.snapshot;
        let snapshot_hash = ContentHash::parse_hex(&recorded.snapshot_sha256).or_invalid()?;
        let asr_hash = ContentHash::parse_hex(&recorded.asr_sha256).or_invalid()?;
        let dictionary_hash =
            ContentHash::parse_hex(&recorded.g2p_dictionary_sha256).or_invalid()?;
        if recorded.schema != "otohane.v2-recorded-local-alignment.v1"
            || snapshot_hash != snapshot.identity()
            || !asr
                .method()
                .is_some_and(|method| method.parameters_hash == asr_hash)
        {
            return Err(invalid("局所整列の記録が解析入力と一致しません"));
        }
        let expected_dictionary = expected_dictionary
            .ok_or_else(|| invalid("局所整列には実行設定の g2p_dictionary_sha256 が必要です"))
            .and_then(|value| ContentHash::parse_hex(value).or_invalid())?;
        if dictionary_hash != expected_dictionary {
            return Err(invalid("記録済み G2P の辞書 SHA が実行設定と一致しません"));
        }
        let base = path
            .parent()
            .ok_or_else(|| invalid("局所整列の設定に親フォルダがありません"))?;
        let store = ReplayStore::new(base.join(&recorded.replay_dir));
        let emissions = load_ctc_replay(
            &store,
            snapshot,
            &Binding {
                id: "ctc-emissions".into(),
                snapshot_id: snapshot.identity(),
                subject: asr.subject().clone(),
            },
            &recorded.emission_method,
        )
        .or_invalid()?
        .ok_or_else(|| invalid("原音・モデル・条件が一致する記録済み CTC emission がありません"))?;
        Ok(RecordedDialogue {
            emissions,
            recording_sha256: ContentHash::parse_hex(&sha256_hex(bytes)).or_invalid()?,
            g2p_dictionary_sha256: dictionary_hash,
            line_romanizations: recorded.line_romanizations,
            line_phones: recorded.line_phones,
            segment_words: recorded.segment_words,
            line_words: recorded.line_words,
        })
    }
}

fn test_input_override() -> io::Result<Option<(PathBuf, bool)>> {
    #[cfg(debug_assertions)]
    {
        match (
            env::var_os("OTOHANE_RECORDING"),
            env::var_os("OTOHANE_MACHINE"),
        ) {
            (Some(path), None) => Ok(Some((PathBuf::from(path), false))),
            (None, Some(path)) => Ok(Some((PathBuf::from(path), true))),
            (None, None) => Ok(None),
            _ => Err(invalid(
                "OTOHANE_RECORDING と OTOHANE_MACHINE の一方を指定してください",
            )),
        }
    }
    #[cfg(not(debug_assertions))]
    {
        Ok(None)
    }
}

impl Settings {
    pub fn open() -> io::Result<Self> {
        let Some((path, machine)) = test_input_override()? else {
            return Self::installed();
        };
        let mut settings: Self = read_json(&path)?;
        let expected = if machine {
            "otohane.v2-machine-inputs.v1"
        } else {
            "otohane.v2-recorded-inputs.v1"
        };
        if settings.schema != expected || machine != settings.acquisition.is_some() {
            return Err(invalid("入力設定の schema または観測経路が一致しません"));
        }
        if machine && settings.g2p_dictionary_sha256.is_some() {
            return Err(invalid(
                "通常の観測設定の辞書 SHA は acquisition.asr_method で指定してください",
            ));
        }
        let root = fs::canonicalize(&path)?;
        let root = root
            .parent()
            .ok_or_else(|| invalid("設定の親ディレクトリがありません"))?;
        let resolve = |path: &mut PathBuf| {
            if path.is_relative() {
                *path = root.join(&*path);
            }
        };
        resolve(&mut settings.soundcraft);
        if let Some(acquisition) = &mut settings.acquisition {
            acquisition.resolve_paths(root);
        }
        for path in settings
            .default_profile
            .iter_mut()
            .chain(settings.catalog.iter_mut())
        {
            resolve(path);
        }
        for asset in &mut settings.assets {
            resolve(&mut asset.path);
        }
        for (name, input) in &mut settings.tracks {
            if machine && (input.asr.is_some() || input.local_alignment.is_some()) {
                return Err(invalid(
                    "通常の観測設定にトラック別の記録済みASRや局所整列を混在できません",
                ));
            }
            if !machine && input.asr.is_none() {
                return Err(invalid(format!("{name} に記録済み ASR の設定がありません")));
            }
            for path in input
                .asr
                .iter_mut()
                .chain(input.script_match.iter_mut())
                .chain(input.local_alignment.iter_mut())
            {
                resolve(path);
            }
        }
        Ok(settings)
    }

    fn installed() -> io::Result<Self> {
        let profile = otohane_foundation::config::Resource::EditingProfile
            .resolve()
            .map_err(invalid)?;
        let machine_soundcraft = otohane_foundation::config::machine_home()
            .ok()
            .and_then(|home| {
                otohane_foundation::config::MachineConfig::load_from_home(&home)
                    .ok()
                    .flatten()
                    .and_then(|cfg| cfg.resolve_soundcraft(&home))
            });
        let explicit_soundcraft = env::var_os("OTOHANE_SOUNDCRAFT_BINARY")
            .filter(|value| !value.is_empty())
            .or_else(|| machine_soundcraft.map(PathBuf::into_os_string));
        let soundcraft = find_soundcraft(
            explicit_soundcraft.as_deref(),
            env::var_os("PATH").as_deref(),
        )
        .unwrap_or_else(|| PathBuf::from(SOUNDCRAFT));
        Ok(Self {
            schema: String::new(),
            profile_id: String::new(),
            profile_version: String::new(),
            default_profile: Some(profile),
            soundcraft,
            g2p_dictionary_sha256: None,
            acquisition: Some(Acquisition::Installed),
            catalog: None,
            assets: Vec::new(),
            synchronization: Some(SyncProfile::CALIBRATED_48_KHZ),
            tracks: BTreeMap::new(),
            default_machine_track: RecordedInput::default(),
        })
    }

    pub fn require_soundcraft(&self) -> io::Result<()> {
        if self.soundcraft != Path::new(SOUNDCRAFT) {
            let canonical = self.soundcraft.canonicalize().map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "SoundCraft が見つかりません（OTOHANE_SOUNDCRAFT_BINARY を確認してください）: {}: {error}",
                        self.soundcraft.display()
                    ),
                )
            })?;
            if canonical.is_file() && require_executable(&canonical).is_ok() {
                return Ok(());
            }
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "SoundCraft を実行できません（OTOHANE_SOUNDCRAFT_BINARY を確認してください）: {}",
                    self.soundcraft.display()
                ),
            ));
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "SoundCraft が見つかりません。soundcraft-cli を PATH に置くか、OTOHANE_SOUNDCRAFT_BINARY で指定してください: https://github.com/storytold/soundcraft",
        ))
    }

    pub fn final_asr(
        &self,
        enabled: bool,
        prompt: Option<&str>,
    ) -> io::Result<Option<otohane_render::cutcheck::script::CloudScriptMatch>> {
        if enabled {
            return if matches!(self.acquisition, Some(Acquisition::Installed)) {
                super::observation::final_asr(prompt).map(Some)
            } else {
                Err(invalid("--final-asr requires an installed ASR route"))
            };
        }
        match env::var("OTOHANE_FINAL_ASR").as_deref() {
            Err(env::VarError::NotPresent) | Ok("off") => Ok(None),
            Ok("on") if matches!(self.acquisition, Some(Acquisition::Installed)) => {
                super::observation::final_asr(prompt).map(Some)
            }
            _ => Err(invalid(
                "OTOHANE_FINAL_ASR requires on/off and an installed ASR route",
            )),
        }
    }

    pub(super) fn preparation_policy(
        &self,
        work: &Work,
        track: &Track,
    ) -> io::Result<PreparationPolicy> {
        let path = match &work.profile {
            Profile::Explicit(path) => path,
            Profile::DistributedDefault => self
                .default_profile
                .as_ref()
                .ok_or_else(|| invalid("既定の編集プロファイルの所在が設定されていません"))?,
        };
        let installed = matches!(self.acquisition, Some(Acquisition::Installed));
        let (profile_id, profile_version) = if installed {
            #[derive(Deserialize)]
            struct ProfileIdentity {
                profile_id: String,
                schema_version: String,
            }
            let profile: ProfileIdentity = read_json(path).map_err(|error| {
                let hint = match &work.profile {
                    Profile::Explicit(_) => "",
                    Profile::DistributedDefault => {
                        "。otohane install を実行するか、OTOHANE_HOME/config/editing-profile.v1.json を確認してください"
                    }
                };
                io::Error::new(
                    error.kind(),
                    format!("編集プロファイルを読めません: {}: {error}{hint}", path.display()),
                )
            })?;
            (profile.profile_id, profile.schema_version)
        } else {
            (self.profile_id.clone(), self.profile_version.clone())
        };
        let catalog = if work.is_intake() {
            None
        } else if work.is_v1() {
            work.se_libraries.first().cloned()
        } else if installed && work.se_labels.is_some() {
            installed_catalog()?
        } else {
            self.catalog.clone()
        };
        Ok(PreparationPolicy {
            profile: ProfileInput {
                id: profile_id,
                version: profile_version,
                path: path.clone(),
            },
            catalog,
            sync_profile: track.audio.processed.as_ref().and(self.synchronization),
            installed,
        })
    }

    pub(super) fn prepare_with_context(
        &self,
        work: &Work,
        track: &Track,
        policy: &PreparationPolicy,
        context: &PreparationContext,
    ) -> io::Result<PreparedTrack> {
        let installed_assets;
        let assets: &[CatalogEntry] = if work.is_intake() || work.is_v1() {
            &[]
        } else if policy.installed && work.se_labels.is_some() {
            installed_assets = policy
                .catalog
                .as_deref()
                .zip(work.se_labels.as_deref())
                .map(|(path, labels)| context.load_catalog(path, labels))
                .transpose()?
                .unwrap_or_default();
            installed_assets.as_slice()
        } else {
            self.assets.as_slice()
        };
        let prepared = work.prepare_lane(
            track,
            PrepareOptions {
                clock_id: 7,
                profile: policy.profile.clone(),
                catalog_path: policy.catalog.clone(),
                catalog: assets,
                sync_profile: policy.sync_profile,
            },
            context,
        )?;
        if !policy.same_as(&self.preparation_policy(work, track)?) {
            return Err(invalid("preparation policy changed during read"));
        }
        prepared.verify_reusable_inputs(work, track, &policy.profile, policy.catalog.as_deref())?;
        context.verify_track_audio(track, &prepared.snapshot)?;
        context.verify_se_assets(&prepared)?;
        if policy.installed
            && prepared
                .processed_sync
                .as_ref()
                .is_some_and(|sync| sync.sample_rate != 48_000)
        {
            return Err(invalid(
                "既定の同期 profile は 48 kHz だけで較正されています",
            ));
        }
        Ok(prepared)
    }

    pub fn input(&self, track: &Track) -> io::Result<&RecordedInput> {
        let key = track
            .speaker
            .as_ref()
            .map(|speaker| format!("{}:{speaker}", track.name));
        self.input_for_name(key.as_ref().unwrap_or(&track.name))
    }

    pub(super) fn input_for_name(&self, name: &str) -> io::Result<&RecordedInput> {
        self.tracks
            .get(name)
            .or_else(|| {
                self.acquisition
                    .as_ref()
                    .map(|_| &self.default_machine_track)
            })
            .ok_or_else(|| invalid(format!("{name} に記録済み入力の設定がありません")))
    }
}

fn find_soundcraft(explicit: Option<&OsStr>, path: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(value) = explicit.filter(|value| !value.is_empty()) {
        // `require_soundcraft` rejects an unusable path; commands that never render ignore it.
        return Some(std::path::absolute(value).map_or_else(
            |_| PathBuf::from(value),
            |path| path.canonicalize().unwrap_or(path),
        ));
    }
    path.into_iter()
        .flat_map(env::split_paths)
        .map(|dir| dir.join(otohane_foundation::platform::program(SOUNDCRAFT)))
        .filter_map(|path| path.canonicalize().ok())
        .find(|path| path.is_file() && require_executable(path).is_ok())
}

pub(super) fn audition_catalog() -> io::Result<(Option<PathBuf>, Vec<CatalogEntry>)> {
    if test_input_override()?.is_some() {
        let settings = Settings::open()?;
        return Ok((settings.catalog, settings.assets));
    }
    Ok((installed_catalog()?, Vec::new()))
}

fn installed_catalog() -> io::Result<Option<PathBuf>> {
    let machine = otohane_foundation::config::machine_home()?;
    let configured = match fs::read(machine.join("machine.json")) {
        Ok(bytes) => {
            let value = otohane_persistence::strict_json_loads(&bytes).or_invalid()?;
            otohane_perception::setup_machine::validate_machine(&value).or_invalid()?;
            value
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(configured["work"]["se_catalog"].as_str().map(|value| {
        let path = Path::new(value);
        if let Ok(suffix) = path.strip_prefix("~") {
            otohane_foundation::tempspace::home_dir()
                .unwrap_or_default()
                .join(suffix)
        } else {
            machine.join(path)
        }
    }))
}

impl RecordedInput {
    fn recorded_asr(&self, track: &PreparedTrack) -> io::Result<Observation> {
        let snapshot = &track.snapshot;
        let source = snapshot
            .audio(AudioRole::Edit)
            .ok_or_else(|| invalid("原音がありません"))?;
        let path = self
            .asr
            .as_ref()
            .ok_or_else(|| invalid("記録済み ASR の所在がありません"))?;
        let bytes = fs::read(path)?;
        let document: RecordedAsr = serde_json::from_slice(&bytes).or_invalid()?;
        if document.schema != "otohane.v2-recorded-asr.v1"
            || source.sha256() != ContentHash::parse_hex(&document.edit_sha256).or_invalid()?
        {
            return Err(invalid("記録済みASRがこの原音に束縛されていません"));
        }
        let digest = ContentHash::parse_hex(&sha256_hex(bytes)).or_invalid()?;
        let version = VersionedContent::new(
            "recorded-asr".into(),
            "otohane.v2-recorded-asr.v1".into(),
            digest,
        )
        .or_invalid()?;
        let method = MethodIdentity::new(MethodIdentityInput {
            implementation: version.clone(),
            runtime: version,
            parameters: BTreeMap::new(),
            parameters_hash: digest,
            models: BTreeMap::new(),
            provider: "recorded-observation".into(),
        })
        .or_invalid()?;
        let clock = source.clock();
        let segments = document
            .segments
            .into_iter()
            .map(|segment| {
                let [start, end] = segment.range;
                Ok(AsrSegment {
                    text: segment.text,
                    range: SourceRange::from_values(clock, start, end).or_invalid()?,

                    position: if segment.position_verified {
                        AsrPositionEvidence::ProviderVerified
                    } else {
                        AsrPositionEvidence::Unverified
                    },
                })
            })
            .collect::<io::Result<_>>()?;
        Observation::new(
            ObservationInput {
                id: "recorded-asr".into(),
                snapshot_id: snapshot.identity(),
                subject: ObservationSubject {
                    role: AudioRole::Edit,
                    media_id: Some(source.media().id().clone()),
                    range: snapshot.bundle().extent(),
                },
                method: Some(method),
                origin: Some(ObservationOrigin::Replay { cache_key: digest }),
                state: ObservationState::Observed(ObservationValue::Asr(AsrTranscript {
                    coverage: spans(clock, &document.coverage)?,
                    segments,
                    unaligned: Vec::new(),
                    unplaced_ranges: document
                        .unplaced_ranges
                        .as_deref()
                        .map(|bounds| spans(clock, bounds))
                        .transpose()?,
                })),
                provenance: None,
            },
            snapshot,
        )
        .or_invalid()
    }

    pub fn dialogue_observations(
        &self,
        track: &PreparedTrack,
        expected_dictionary: Option<&str>,
        acquisition: Option<&Acquisition>,
        edit_path: &Path,
    ) -> io::Result<(Observation, Option<RecordedDialogue>)> {
        if let Some(acquisition) = acquisition {
            let (observation, local) = acquisition.acquire(track, edit_path)?;
            Ok((observation, Some(local)))
        } else {
            let observation = self.recorded_asr(track)?;
            let local = self
                .local_alignment
                .as_ref()
                .map(|path| {
                    RecordedLocalAlignment::load(path, track, &observation, expected_dictionary)
                })
                .transpose()?;
            Ok((observation, local))
        }
    }

    pub fn run_analysis(
        &self,
        track: &PreparedTrack,
        work: &Work,
        analysis_root: &Path,
        expected_dictionary: Option<&str>,
        acquisition: Option<&Acquisition>,
        edit_path: &Path,
    ) -> io::Result<ContentHash> {
        let (dialogue, pcm) = std::thread::scope(|scope| {
            let pcm = scope.spawn(|| pass::observe_loaded_pcm(track, work));
            (
                self.dialogue_observations(track, expected_dictionary, acquisition, edit_path),
                pcm.join(),
            )
        });
        let (observation, local) = dialogue?;
        let clock = track.snapshot.bundle().clock();
        let protected = spans(clock, &self.protected)?;
        let confirmed_clean = spans(clock, &self.confirmed_clean)?;
        let pcm = pcm.unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        pass::analyze_loaded_pcm(
            track,
            pcm,
            pass::AnalysisInputs {
                asr: &observation,
                protected: &protected,
                confirmed_clean: Some(&confirmed_clean),
                local: local.as_ref(),
                additional: &[],
            },
            analysis_root,
        )
    }
}

pub(super) fn program_clock(track: &PreparedTrack) -> io::Result<Clock<Program>> {
    Clock::new(8, track.snapshot.bundle().clock().rate()).or_invalid()
}

fn spans(clock: Clock<Source>, bounds: &[[i64; 2]]) -> io::Result<DisjointSpans<Source>> {
    let ranges = bounds
        .iter()
        .map(|&[start, end]| SourceRange::from_values(clock, start, end).or_invalid())
        .collect::<io::Result<Vec<_>>>()?;
    DisjointSpans::new(clock, ranges).or_invalid()
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn soundcraft_explicit_binary_never_falls_back_to_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let explicit = root.join("custom-cli");
        let bin = root.join("bin");
        let on_path = bin.join("soundcraft-cli");
        for candidate in [&explicit, &on_path] {
            fs::create_dir_all(candidate.parent().unwrap()).unwrap();
            fs::write(candidate, "#!/bin/sh\n").unwrap();
            fs::set_permissions(candidate, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let find_explicit = || find_soundcraft(Some(explicit.as_os_str()), Some(bin.as_os_str()));
        assert_eq!(find_explicit().as_ref(), Some(&explicit));
        fs::set_permissions(&explicit, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(find_explicit().as_ref(), Some(&explicit));
        fs::remove_file(&explicit).unwrap();
        assert_eq!(find_explicit().as_ref(), Some(&explicit));

        let find_on_path = || find_soundcraft(Some(OsStr::new("")), Some(bin.as_os_str()));
        assert_eq!(find_on_path().as_ref(), Some(&on_path));
        fs::remove_file(&on_path).unwrap();
        assert_eq!(find_on_path(), None);
    }

    #[test]
    fn require_soundcraft_verifies_executable_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let binary = root.join("soundcraft-bin");
        fs::write(&binary, "#!/bin/sh\n").unwrap();
        let mut settings = Settings {
            schema: String::new(),
            profile_id: String::new(),
            profile_version: String::new(),
            default_profile: None,
            soundcraft: binary.clone(),
            g2p_dictionary_sha256: None,
            acquisition: None,
            catalog: None,
            assets: Vec::new(),
            synchronization: None,
            tracks: BTreeMap::new(),
            default_machine_track: RecordedInput::default(),
        };
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(settings.require_soundcraft().is_err());
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(settings.require_soundcraft().is_ok());
        fs::remove_file(&binary).unwrap();
        assert!(settings.require_soundcraft().is_err());
        settings.soundcraft = PathBuf::from(SOUNDCRAFT);
        assert!(settings.require_soundcraft().is_err());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
    fn soundcraft_search_resolves_symlinks_to_the_executable() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let binary = root.join("soundcraft-release");
        fs::write(&binary, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let link = root.join("soundcraft-cli");
        std::os::unix::fs::symlink(&binary, &link).unwrap();

        assert_eq!(
            find_soundcraft(Some(link.as_os_str()), None).as_ref(),
            Some(&binary)
        );
        assert_eq!(
            find_soundcraft(None, Some(root.as_os_str())).as_ref(),
            Some(&binary)
        );
    }
}
