use super::fixtures::{ObservationScenario, ReplayCase, ReplayFixture};
use crate::machine_observations::check_public_machine_observations;

pub(super) fn public_machine_observations_bind_local_and_replay() {
    let case = ReplayCase::new(ObservationScenario::Machine);
    let ReplayFixture {
        track, asr, local, ..
    } = &case.data;
    check_public_machine_observations(case.root(), asr, local, track);
}

pub(super) fn installed_cloud_asr_replays_and_switches_only_on_terminal_provider_failure() {
    let case = ReplayCase::new(ObservationScenario::Machine);
    crate::machine_observations::check_cloud_observations(case.root(), &case.data.asr);
}
