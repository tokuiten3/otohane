#[path = "support/assertions.rs"]
mod assertions;
#[path = "support/audio.rs"]
mod audio;
#[path = "support/cli.rs"]
mod cli;
#[path = "support/edit.rs"]
mod edit;
#[path = "support/files.rs"]
mod files;
#[path = "support/observations.rs"]
mod observations;
#[path = "support/recordings.rs"]
mod recordings;
#[path = "support/rollout.rs"]
mod rollout;
#[path = "support/work.rs"]
mod work;

#[path = "../../../io/tests/support/mod.rs"]
pub(super) mod io_fixture;

pub(super) use assertions::*;
pub(super) use audio::*;
pub(super) use cli::*;
pub(super) use edit::*;
pub(super) use files::*;
pub(super) use observations::*;
pub(super) use recordings::*;
pub(super) use rollout::*;
pub(super) use work::*;

macro_rules! integration_tests {
    ($($module:ident => { $($(#[$attr:meta])* $test:ident),+ $(,)? }),+ $(,)?) => {
        $($(
            #[test]
            $(#[$attr])*
            fn $test() {
                $module::$test();
            }
        )+)+
    };
}
pub(super) use integration_tests;
