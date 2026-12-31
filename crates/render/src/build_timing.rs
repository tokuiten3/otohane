use serde::Serialize;
use std::{collections::BTreeMap, time::Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingStage {
    Build,
    PrepareTrack,
    SoundcraftSession,
    ReadVerifiedPcm24Mix,
    ReadVerifiedPcm24Voice,
    PublishReport,
    WorkGainResolve,
    VoiceTimelineHash,
    SoundcraftBinaryHash,
    SoundcraftSessionWrite,
    SoundcraftInspect,
    SoundcraftMediaVerify,
    SoundcraftBounceVoice,
    SoundcraftBounceSe,
    SoundcraftBounceMix,
    SoundcraftWavVerify,
    IsolatedSeBounce,
    IsolatedSeMediaVerify,
    IsolatedSeLoudness,
    SeLevelQc,
    PhysicalQc,
    SeamQc,
    GapQc,
    DialogueQc,
    JoinQc,
    OnsetQc,
    CutcheckSourceResample,
    CutcheckAlignment,
    CutcheckBind,
    AsrInference,
    JapaneseKana,
    ScriptMatch,
    CacheLookup,
    CacheRead,
    CacheWrite,
}

#[derive(Debug, Default, Clone, Serialize)]
struct StageStats {
    calls: u64,
    elapsed_ns: u64,
    max_elapsed_ns: u64,
    bytes_read: u64,
    cache_hits: u64,
    cache_misses: u64,
    process_launches: u64,
}

#[derive(Debug)]
struct BuildTiming {
    started: Instant,
    stages: BTreeMap<TimingStage, StageStats>,
}

impl BuildTiming {
    fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": "otohane.build-timing.v1",
            "total_elapsed_ns": self.started.elapsed().as_nanos() as u64,
            "stages": self.stages,
        })
    }
}

use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
};
static CURRENT: Mutex<Option<BuildTiming>> = Mutex::new(None);

fn current() -> MutexGuard<'static, Option<BuildTiming>> {
    CURRENT.lock().unwrap_or_else(|error| error.into_inner())
}

fn enabled_from_env() -> bool {
    cfg!(debug_assertions)
        && std::env::var_os("OTOHANE_BUILD_TIMING").is_some_and(|value| {
            !value.is_empty() && value != "0" && value != "off" && value != "false"
        })
}

fn write_timing_report(path: &Path, text: &str) -> otohane_persistence::Result<()> {
    let mut bytes = Vec::with_capacity(text.len() + 1);
    bytes.extend_from_slice(text.as_bytes());
    bytes.push(b'\n');
    otohane_persistence::create_immutable_bytes(path, &bytes)
}

pub struct TimingGuard {
    owns_session: bool,
}

impl Drop for TimingGuard {
    fn drop(&mut self) {
        if !self.owns_session {
            return;
        }
        if let Some(report) = finish() {
            let text = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into());
            if let Some(path) =
                std::env::var_os("OTOHANE_BUILD_TIMING_JSON").filter(|value| !value.is_empty())
            {
                let path = Path::new(&path);
                if let Err(error) = write_timing_report(path, &text) {
                    eprintln!("otohane build timing: {}: {error}", path.display());
                }
            } else {
                eprintln!("{text}");
            }
        }
    }
}

pub fn install() -> Option<TimingGuard> {
    if !enabled_from_env() {
        return None;
    }
    Some(install_session())
}

fn install_session() -> TimingGuard {
    let mut current = current();
    if current.is_some() {
        return TimingGuard {
            owns_session: false,
        };
    }
    *current = Some(BuildTiming {
        started: Instant::now(),
        stages: BTreeMap::new(),
    });
    TimingGuard { owns_session: true }
}

pub fn finish() -> Option<serde_json::Value> {
    current().take().map(|timing| timing.report())
}

fn streaming() -> bool {
    cfg!(debug_assertions) && std::env::var_os("OTOHANE_STAGE_TIMING").is_some_and(|v| v == "1")
}

pub struct StageTimer(TimingStage, Instant);

impl Drop for StageTimer {
    fn drop(&mut self) {
        emit(self.0, self.1.elapsed().as_nanos() as u64);
    }
}

#[must_use]
pub fn start(stage: TimingStage) -> Option<StageTimer> {
    streaming().then(|| StageTimer(stage, Instant::now()))
}

#[cfg(unix)]
#[expect(unsafe_code, reason = "getrusage requires a writable rusage pointer")]
fn maxrss_bytes(who: libc::c_int) -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::uninit();
    // SAFETY: usage points to writable, aligned storage for one rusage.
    if unsafe { libc::getrusage(who, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: getrusage initialized the output on success.
    let rss = unsafe { usage.assume_init() }.ru_maxrss;
    let scale = if cfg!(target_os = "macos") { 1 } else { 1024 };
    u64::try_from(rss).ok()?.checked_mul(scale)
}

#[cfg(unix)]
fn peak_rss() -> (Option<u64>, Option<u64>) {
    (
        maxrss_bytes(libc::RUSAGE_SELF),
        maxrss_bytes(libc::RUSAGE_CHILDREN),
    )
}

#[cfg(not(unix))]
fn peak_rss() -> (Option<u64>, Option<u64>) {
    (None, None)
}

fn emit(stage: TimingStage, elapsed_ns: u64) {
    use std::io::Write;
    let (own, children) = peak_rss();
    let event = serde_json::json!({
        "schema":"otohane.stage-timing.v1",
        "stage":stage,
        "elapsed_ms":elapsed_ns as f64 / 1e6,
        "maxrss_bytes":own,
        "children_maxrss_bytes":children,
    });
    let _ = std::io::stderr().write_all(format!("{event}\n").as_bytes());
}

pub fn measure<T>(stage: TimingStage, f: impl FnOnce() -> T) -> T {
    if current().is_none() && !streaming() {
        return f();
    }
    let started = Instant::now();
    let result = f();
    record_elapsed(stage, started.elapsed().as_nanos() as u64);
    result
}

fn mutate(stage: TimingStage, f: impl FnOnce(&mut StageStats)) {
    if let Some(timing) = current().as_mut() {
        f(timing.stages.entry(stage).or_default());
    }
}

pub fn record_elapsed(stage: TimingStage, elapsed_ns: u64) {
    if streaming() {
        emit(stage, elapsed_ns);
    }
    mutate(stage, |stats| {
        stats.calls += 1;
        stats.elapsed_ns += elapsed_ns;
        stats.max_elapsed_ns = stats.max_elapsed_ns.max(elapsed_ns);
    });
}

pub fn record_cache_hit(stage: TimingStage) {
    mutate(stage, |stats| stats.cache_hits += 1);
}

pub fn record_cache_miss(stage: TimingStage) {
    mutate(stage, |stats| stats.cache_misses += 1);
}

pub fn record_bytes(stage: TimingStage, bytes: u64) {
    mutate(stage, |stats| stats.bytes_read += bytes);
}

pub fn record_process_launch(stage: TimingStage) {
    mutate(stage, |stats| stats.process_launches += 1);
}
#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;

    #[test]
    fn parallel_measurements_share_one_timing_session() {
        let guard = install_session();
        assert!(guard.owns_session);
        let nested = install_session();
        assert!(!nested.owns_session);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..100 {
                        measure(TimingStage::WorkGainResolve, || ());
                    }
                });
            }
        });
        drop(nested);
        let report = finish().expect("the owning guard keeps the session");
        assert_eq!(report["stages"]["work_gain_resolve"]["calls"], 400);
        drop(guard);
    }

    #[test]
    fn write_timing_report_refuses_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("timing.json");
        write_timing_report(&target, r#"{"first":true}"#).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "{\"first\":true}\n"
        );
        assert!(write_timing_report(&target, r#"{"second":true}"#).is_err());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "{\"first\":true}\n"
        );
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a symlink exists only to prove timing output rejects it"
    )]
    fn write_timing_report_refuses_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        let link = dir.path().join("timing.json");
        std::fs::write(&victim, b"untouched").unwrap();
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(write_timing_report(&link, r#"{"pwned":true}"#).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
    }
}
