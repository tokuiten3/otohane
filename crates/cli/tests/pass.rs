#![cfg(test)]
#![cfg(unix)]

#[path = "pass/analysis.rs"]
mod analysis;
#[path = "pass/audition_se.rs"]
mod audition_se;
#[path = "pass/checks.rs"]
mod checks;
#[path = "pass/crossfade.rs"]
mod crossfade;
#[path = "pass/edit_v3_build.rs"]
mod edit_v3_build;
#[path = "pass/excerpt.rs"]
mod excerpt;
#[path = "pass/gap_cover.rs"]
mod gap_cover;
#[path = "pass/loud_splice.rs"]
mod loud_splice;
#[path = "pass/machine_observations.rs"]
mod machine_observations;
#[path = "pass/map.rs"]
mod map;
#[path = "pass/mix.rs"]
mod mix;
#[path = "pass/observations.rs"]
mod observations;
#[path = "pass/pack_attest_reconcile.rs"]
mod pack_attest_reconcile;
#[path = "pass/parallel_work.rs"]
mod parallel_work;
#[path = "pass/post_build.rs"]
mod post_build;
#[path = "pass/probe.rs"]
mod probe;
#[path = "pass/se.rs"]
mod se;
#[path = "pass/speakers.rs"]
mod speakers;
#[path = "pass/support.rs"]
mod support;
#[path = "pass/transcript.rs"]
mod transcript;
#[path = "pass/verify.rs"]
mod verify;
#[path = "pass/work_gain.rs"]
mod work_gain;
#[path = "pass/workflow.rs"]
mod workflow;
