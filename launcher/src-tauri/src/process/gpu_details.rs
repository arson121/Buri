//! Light GPU crash details for the runs after a graphics failure.
//!
//! Most reports of one come without them, and who had a failure is the most
//! likely to have the next. The number of clean runs still to go is kept in
//! a file of the launcher's, so that it outlives a restart.

use super::*;
use std::ffi::OsStr;

pub(super) const SWITCH: &str = "LARP_D3D12_DRED";
/// Clean runs in a row after which the details go off again.
const CLEAN_RUNS: u8 = 3;

fn file(base: &Path) -> PathBuf {
    base.join("gpu-details.txt")
}

fn runs_left(base: &Path) -> u8 {
    fs::read_to_string(file(base))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
        .min(CLEAN_RUNS)
}

/// Sets the full details the player turned on, unless their own environment
/// has a value.
pub(super) fn apply_full(child: &mut Command, launch: &config::LaunchOptions, user_value: Option<&OsStr>) {
    if launch.gpu_crash_diagnostics && user_value.is_none() {
        child.env(SWITCH, "1");
    }
}

/// The player's full details, a value in their own environment and the
/// switch for this all win. Linux runners have no such data.
fn allowed(launch: &config::LaunchOptions, user_value: Option<&OsStr>) -> bool {
    !crate::platform::WRAPPED
        && launch.gpu_crash_auto
        && !launch.gpu_crash_diagnostics
        && user_value.is_none()
}

/// Sets the light details for this run if an earlier one asked for them.
pub(super) fn apply(
    child: &mut Command,
    kind: Kind,
    launch: &config::LaunchOptions,
    base: &Path,
    user_value: Option<&OsStr>,
) -> bool {
    let on = kind == Kind::Play && allowed(launch, user_value) && runs_left(base) != 0;
    if on {
        child.env(SWITCH, "hw");
    }
    on
}

/// Notes how a run ended by itself: `crash` is its diagnosis, `None` a clean
/// exit. A run the player stopped says nothing and is not noted. Whether the next runs record details because of this one.
pub(super) fn after_run(
    base: &Path,
    launch: &config::LaunchOptions,
    user_value: Option<&OsStr>,
    crash: Option<&str>,
) -> bool {
    let left = runs_left(base);
    let failed = matches!(crash, Some("gpu" | "gpu-wait"));
    let next = if !launch.gpu_crash_auto {
        0
    } else if failed && allowed(launch, user_value) {
        CLEAN_RUNS
    } else {
        left.saturating_sub(u8::from(crash.is_none()))
    };
    if next != left {
        let path = file(base);
        let result = match next {
            0 => fs::remove_file(&path),
            _ => fs::write(&path, next.to_string()),
        };
        if let Err(error) = result {
            eprintln!("could not update {}: {error}", path.display());
        }
    }
    failed && allowed(launch, user_value) && runs_left(base) != 0
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;

    fn switch(launch: &config::LaunchOptions, base: &Path, kind: Kind, user: Option<&str>) -> Option<String> {
        let mut child = Command::new("vodka.exe");
        let on = apply(&mut child, kind, launch, base, user.map(OsStr::new));
        let value = child
            .get_envs()
            .find(|(key, _)| *key == SWITCH)
            .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()));
        assert_eq!(on, value.is_some());
        value
    }

    #[test]
    fn a_graphics_failure_turns_light_details_on_until_three_clean_runs() {
        let temp = tempfile::tempdir().unwrap();
        let (base, launch) = (temp.path(), config::LaunchOptions::default());
        let next = || switch(&launch, base, Kind::Play, None);
        let ended = |crash| after_run(base, &launch, None, crash);
        assert_eq!(next(), None);
        // The title's watchdog alone is no evidence of a graphics failure, nor
        // is a long wait that may have ended.
        for crash in [None, Some("access"), Some("watchdog"), Some("gpu-waited")] {
            assert!(!ended(crash), "{crash:?}");
        }
        assert_eq!(next(), None);
        for id in ["gpu", "gpu-wait"] {
            assert!(ended(Some(id)), "{id}");
            assert_eq!(next().as_deref(), Some("hw"));
            assert_eq!(switch(&launch, base, Kind::Shaders, None), None);
            // Another crash neither counts as clean nor asks again.
            assert!(!ended(Some("access")));
            for _ in 0..CLEAN_RUNS {
                assert_eq!(next().as_deref(), Some("hw"));
                assert!(!ended(None));
            }
            assert_eq!(next(), None);
            assert!(!file(base).exists());
        }
        // A failure in between starts the count again.
        ended(Some("gpu"));
        ended(None);
        ended(Some("gpu"));
        assert_eq!(runs_left(base), CLEAN_RUNS);
    }

    #[test]
    fn an_explicit_choice_of_the_player_wins() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let mut launch = config::LaunchOptions::default();
        assert!(after_run(base, &launch, None, Some("gpu")));
        // Set by hand, whatever the value: left alone and not claimed.
        assert_eq!(switch(&launch, base, Kind::Play, Some("1")), None);
        assert!(!after_run(base, &launch, Some(OsStr::new("0")), Some("gpu")));
        // Full details: the launch itself sets them, but not over a value
        // set by hand.
        let full = |launch: &config::LaunchOptions, user: Option<&str>| {
            let mut child = Command::new("vodka.exe");
            apply_full(&mut child, launch, user.map(OsStr::new));
            child.get_envs().map(|(key, value)| (key.to_owned(), value.map(OsStr::to_owned))).collect::<Vec<_>>()
        };
        assert!(full(&launch, None).is_empty());
        launch.gpu_crash_diagnostics = true;
        assert_eq!(full(&launch, None), [(OsStr::new(SWITCH).to_owned(), Some(OsStr::new("1").to_owned()))]);
        for value in ["0", "off", "hw", ""] {
            assert!(full(&launch, Some(value)).is_empty(), "{value:?}");
        }
        assert_eq!(switch(&launch, base, Kind::Play, None), None);
        assert!(!after_run(base, &launch, None, Some("gpu")));
        // Turned off: nothing is set, and the pending runs are dropped.
        launch.gpu_crash_diagnostics = false;
        launch.gpu_crash_auto = false;
        assert_eq!(switch(&launch, base, Kind::Play, None), None);
        assert!(!after_run(base, &launch, None, Some("gpu")));
        launch.gpu_crash_auto = true;
        assert_eq!(switch(&launch, base, Kind::Play, None), None);
    }

    #[test]
    fn a_damaged_file_never_keeps_the_details_on_for_good() {
        let temp = tempfile::tempdir().unwrap();
        for (text, left) in [("", 0), ("x", 0), ("-1", 0), ("2\r\n", 2), ("200", CLEAN_RUNS), ("999", 0)] {
            fs::write(file(temp.path()), text).unwrap();
            assert_eq!(runs_left(temp.path()), left, "{text:?}");
        }
    }
}
