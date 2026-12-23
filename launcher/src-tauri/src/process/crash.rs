//! The Play card uses the same child-scoped evidence as the legacy exit notice.
use super::{
    Diagnostics, Kind, StartupError, fault_site, loader_failure_header, primary_exception, trapped_import,
};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Confidence {
    Likely,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Crash {
    pub(super) id: &'static str,
    /// How the process ended.
    exit_code: Option<u32>,
    /// The unhandled exception this child reported before it ended with
    /// another status (0xC0000409 after an access violation), if any.
    exception_code: Option<u32>,
    faulting_module: Option<String>,
    faulting_offset: Option<u64>,
    likely_cause: &'static str,
    next_steps: Vec<&'static str>,
    confidence: Confidence,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ImageError {
    Malformed,
    Load,
}

impl ImageError {
    pub(super) fn parse(line: &str) -> Option<Self> {
        // #197 and #1173 both exited 1, with different terminal errors.
        if line.starts_with("error: malformed image:") {
            Some(Self::Malformed)
        } else if line.starts_with("error: loadlibraryexw(")
            && line.contains("larp-image-")
            && line.contains(".dll) failed:")
        {
            Some(Self::Load)
        } else {
            None
        }
    }
}

struct Evidence<'a> {
    // These interpreter offsets only identify a fault on the known image.
    script_fault: Option<u64>,
    code: u32,
    module: Option<&'a str>,
    header: &'a str,
    import: Option<&'a str>,
    startup: Option<StartupError>,
    image: Option<ImageError>,
    panic: bool,
    archive: bool,
    watchdog: bool,
    rtss_dlss_fg: bool,
    /// A long wait for the graphics card was under way at the fault.
    card_wait: bool,
    /// The log had one, but not its end.
    card_waited: bool,
    offset: Option<u64>,
}

struct Rule(
    &'static str,
    fn(&Evidence) -> bool,
    Confidence,
    &'static str,
    &'static [&'static str],
);
use Confidence::{Likely, Unknown};

const BACK_UP_SAVES: &str = "Back up your saves first.";
const LOGS: &str = "Use System → Logs → Open Logs Folder to check the last error before the game closed.";
const VERIFY: &str =
    "Check the selected game folder and verify the files against your original copy.";
const UPDATE: &str = "Check for a VODKA update and try again.";
const REPORT: &str = "If it happens again, copy diagnostics and include them in a bug report.";
const DETAILS: &str = "The next runs record light crash details for a report. You can turn this off in Settings → Advanced.";
const CARD_WAIT: &str = "At one point the game waited 20 seconds or longer for the graphics card.";
const PROFILE: &str = "Try one session with the Series S profile.";
const FRAME_GEN: &str = "Try disabling frame generation and Settings → Graphics → Frame generation → Unlock frame generation.";
const SYSTEM: &str = "Review the PC checks in System.";
const ACCESS: u32 = 0xc000_0005;
const RTSS_CAUSE: &str = "RivaTuner Statistics Server (RTSS) hooked into DLSS Frame Generation and caused the crash.";
const RTSS_STEPS: &[&str] = &[
    "Close RTSS or set Application detection level to None for vodka.exe, then restart the game. MSI Afterburner can stay open without its overlay.",
    "If the game still crashes, try disabling Frame Generation.",
];
/// Where players of driver 621.47 crashed again and again (#911, #1176 and
/// #4317, #4513, with frame generation). Another driver has other code there.
const NVIDIA_SITES: [u64; 3] = [0x460b97, 0xfd8ab9, 0xb1722c];

// Specific evidence precedes code-only fallbacks. One row per rule, first match wins.
#[rustfmt::skip]
const RULES: &[Rule] = &[
    Rule("http-init", |e| e.import.is_some_and(|i| i.eq_ignore_ascii_case("libHttpClient.GDK.dll!HCInitialize")), Likely, "The game could not start its HTTP client (libHttpClient.GDK.dll!HCInitialize).", &[VERIFY, UPDATE]),
    Rule("import", |e| e.import.is_some(), Likely, "A function required by the game was unavailable.", &[LOGS, VERIFY, UPDATE]),
    Rule("gpu", |e| matches!(e.code, 0x887a_0005..=0x887a_0007) || e.header.starts_with("host gpu failure:"), Likely, "The graphics device stopped responding or became unavailable.", &[SYSTEM, PROFILE]),
    Rule("commit-limit", |e| e.header.starts_with("windows commit limit reached"), Likely, "Virtual memory ran out.", &["Close memory-intensive apps.", if crate::platform::WRAPPED { "Check available RAM and swap in System." } else { "Check that Windows manages the paging file and has free disk space." }]),
    Rule("llvm-memory", |e| e.header.starts_with("llvm error: out of memory"), Likely, "The compiler ran out of memory.", &["Close memory-intensive apps.", SYSTEM]),
    Rule("agility", |e| e.startup == Some(StartupError::Agility), Likely, "Direct3D reported an invalid SDK configuration.", &[if crate::platform::WRAPPED { "Check the runner and vkd3d-proton in System." } else { "Check the Agility SDK in System → Runtimes." }]),
    Rule("d3d12", |e| matches!(e.startup, Some(StartupError::D3d12(_) | StartupError::EnhancedBarriers)), Likely, "Direct3D 12 could not start with the required features.", &[SYSTEM, LOGS]),
    Rule("game-build", |e| e.startup == Some(StartupError::GameBuild), Likely, "VODKA could not recognize this game build.", &[VERIFY, UPDATE]),
    Rule("malformed-image", |e| e.image == Some(ImageError::Malformed), Likely, "VODKA could not read the executable image.", &[SYSTEM, VERIFY]),
    Rule("load-image", |e| e.image == Some(ImageError::Load), Likely, "Windows could not load the cached game image.", &[LOGS, VERIFY, UPDATE]),
    Rule("panic", |e| e.panic, Likely, "VODKA stopped on an internal error.", &[UPDATE]),
    Rule("archive", |e| e.archive, Likely, "The game repeatedly failed to read an archive.", &[VERIFY, "Check the storage drive for errors."]),
    Rule("gpu-wait", |e| e.watchdog && e.card_wait, Likely, CARD_WAIT, &[SYSTEM, PROFILE]),
    Rule("gpu-waited", |e| e.watchdog && e.card_waited, Likely, CARD_WAIT, &[SYSTEM, PROFILE]),
    Rule("watchdog", |e| e.watchdog, Likely, "The game may have timed out waiting for a frame or shader compilation.", &["Try Play again to reuse completed shaders.", "Close memory-intensive apps."]),
    Rule("rtss-dlss-fg", |e| e.rtss_dlss_fg, Likely, RTSS_CAUSE, RTSS_STEPS),
    Rule("nvidia-driver", |e| e.module == Some("nvwgf2umx.dll") && e.offset.is_some_and(|at| NVIDIA_SITES.contains(&at)), Likely, "The game crashed inside the NVIDIA driver. Other players reported the same address with driver 621.47. The cause is not known yet.", &["Turn off frame generation.", "Close overlays such as RTSS, MSI Afterburner and Discord.", "Try another NVIDIA driver version."]),
    Rule("amd-compiler", |e| e.code == ACCESS && e.module == Some("amdxc64.dll"), Likely, "The crash occurred in the AMD shader compiler.", &[UPDATE, PROFILE]),
    Rule("frame-gen", |e| e.code == ACCESS && matches!(e.module, Some("nvwgf2umx.dll" | "sl.interposer.dll" | "mfgunlocker.dll")), Likely, "The crash occurred in a graphics driver or frame generation component.", &[FRAME_GEN, SYSTEM]),
    Rule("mission-call", |e| e.script_fault == Some(0x3de5cea), Likely, "The game crashed while running a mission script.", &[BACK_UP_SAVES, "If this happened during the catering delivery, an earlier save may help. Load a save from before the previous mission, replay that mission, save, then restart the game."]),
    Rule("mission-read", |e| e.script_fault == Some(0x3de5030), Likely, "The game crashed while running a mission script.", &["Try the mission again.", BACK_UP_SAVES, "This crash seems more common on hard disks. One player got past it on an SSD. Try copying the game to an SSD and running it from there. Please include the crash log in your report.", LOGS]),
    Rule("access", |e| e.code == ACCESS, Unknown, "The game tried to access invalid memory. The cause is unknown.", &[LOGS, SYSTEM]),
    Rule("instruction", |e| e.code == 0xc000_001d, Unknown, "The processor encountered an invalid instruction.", &[SYSTEM, "Include your CPU model in the report."]),
    Rule("breakpoint", |e| e.code == 0x8000_0003, Unknown, "The game stopped at a breakpoint or a failed internal check.", &[LOGS, VERIFY]),
    Rule("cpp", |e| e.code == 0xe06d_7363, Unknown, "The game or one of its components could not handle a C++ exception.", &[LOGS, UPDATE]),
    Rule("dxr", |e| e.code == 78, Likely, "The game could not use hardware ray tracing.", &[SYSTEM]),
    Rule("unknown", |_| true, Unknown, "The game closed unexpectedly. The exit code alone does not explain why.", &[LOGS, UPDATE]),
];

pub(super) fn classify(
    code: Option<i32>,
    diagnostics: &Diagnostics,
    tail: &str,
    stack: &super::FaultStack,
    startup: Option<StartupError>,
    vendor: Option<u32>,
) -> Crash {
    let exit_code = code.map(|raw| raw as u32);
    let hex = exit_code.unwrap_or_default();
    let header = loader_failure_header(tail).unwrap_or_default();
    let import = (hex == 0xc000_0409)
        .then(|| trapped_import(header))
        .flatten();
    // Unlike a trapped import, an exception record includes registers and
    // stack frames. fault_site checks only matching unhandled headers.
    let lower = tail.to_ascii_lowercase();
    let lower_header = header.to_ascii_lowercase();
    // Keep the exit status and this child's primary exception apart: rules
    // about the fault follow the exception, rules about the exit the status.
    let primary = primary_exception(hex, &lower);
    let fault = primary.map_or(hex, |(code, _)| code);
    let site = primary.map_or_else(|| fault_site(&lower, hex), |(_, site)| site);
    let site = site.filter(|(name, _)| {
        name.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    });
    let module = site.map(|(name, _)| name);
    let evidence = Evidence {
        script_fault: match (fault, site) {
            (ACCESS, Some(("larp-image-b99f876b74d4a77f.dll", offset))) => Some(offset),
            _ => None,
        },
        code: fault,
        rtss_dlss_fg: fault == ACCESS
            && matches!(super::last_unhandled(&lower), Some((ACCESS, _)))
            && stack.rtss_dlss_fg(),
        card_wait: super::card_wait_at_fault(tail).is_some_and(|s| s >= 20),
        card_waited: diagnostics.waited_on_card(),
        module,
        offset: site.map(|(_, offset)| offset),
        header: lower_header.strip_prefix("larp: ").unwrap_or(&lower_header),
        import,
        startup,
        image: (hex == 1 && tail.is_empty() && diagnostics.panic.is_none())
            .then_some(diagnostics.image_error)
            .flatten(),
        panic: matches!(hex, 101 | 0xc000_0409)
            && ((diagnostics.panic.is_some() && tail.is_empty())
                || tail.starts_with("larp: panic on thread ")),
        archive: diagnostics.archive_hint(Kind::Play, code).is_some(),
        watchdog: matches!(fault, ACCESS | 0x8000_0003)
            && site.is_some_and(|(name, offset)| {
                name.starts_with("larp-image-")
                    && name.ends_with(".dll")
                    && matches!(offset, 0x2215c35 | 0x23cf683)
            }),
    };
    let &Rule(id, _, confidence, likely_cause, steps) = RULES
        .iter()
        .find(|rule| rule.1(&evidence))
        .expect("fallback rule");
    let mut next_steps = steps.to_vec();
    if id == "amd-compiler" && vendor == Some(0x1002) {
        next_steps.insert(0, "Check for an AMD Radeon driver update.");
    }
    next_steps.push(REPORT);
    Crash {
        id,
        exit_code,
        exception_code: primary.map(|(code, _)| code),
        faulting_module: module.map(str::to_owned),
        faulting_offset: site.map(|(_, offset)| offset),
        likely_cause,
        next_steps,
        confidence,
    }
}

impl Crash {
    /// The cause and the steps that are its own, a line each, for the exit
    /// notice and the launcher log.
    pub(super) fn message(&self) -> String {
        let steps = self.next_steps.iter().filter(|step| **step != REPORT);
        std::iter::once(&self.likely_cause)
            .chain(steps)
            .copied()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Says that the next runs record details (`gpu_details`), before the
    /// request for a report that ends the steps.
    pub(super) fn details_follow(&mut self) {
        let last = self.next_steps.len().saturating_sub(1);
        self.next_steps.insert(last, DETAILS);
    }
}

/// The card for an exit code alone, for other modules' tests.
#[cfg(test)]
pub(crate) fn for_exit(code: u32) -> Crash {
    classify(Some(code as i32), &Diagnostics::default(), "", &Default::default(), None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::Line;

    fn card(code: u32, stderr: &[&str], vendor: Option<u32>) -> Crash {
        let mut d = Diagnostics::default();
        for text in stderr {
            d.observe(
                Kind::Play,
                &Line {
                    source: "stderr",
                    text: text.to_string(),
                },
                &text.to_ascii_lowercase(),
            );
        }
        let tail = d.fault.join("\n");
        let code = Some(code as i32);
        classify(
            code,
            &d,
            &tail,
            &d.stack,
            d.startup_error(Kind::Play, code, &tail),
            vendor,
        )
    }

    #[test]
    fn mission_advice_requires_the_known_image_and_primary_access_violation() {
        let call = "larp: unhandled exception 0xc0000005 at larp-image-b99f876b74d4a77f.dll+0x3de5cea";
        let read = "larp: unhandled exception 0xc0000005 at larp-image-b99f876b74d4a77f.dll+0x3de5030 (read 0x2c)";
        for code in [ACCESS, 0xc0000409] {
            let delivery = card(code, &[call], None);
            assert_eq!(delivery.id, "mission-call");
            assert_eq!(delivery.next_steps[0], "Back up your saves first.");
            assert!(delivery.next_steps[1].contains("previous mission"));
            let load = card(code, &[read], None);
            assert_eq!(load.id, "mission-read");
            assert_eq!(&load.next_steps[..2], &["Try the mission again.", "Back up your saves first."]);
            assert!(load.next_steps[2].contains("copying the game to an SSD"));
            assert!(load.next_steps[2].contains("crash log"));
            assert!(!load.next_steps.join(" ").contains("reinstall"));
        }
        assert_eq!(card(ACCESS, &[&call.replace("b99f", "b98f")], None).id, "access");
        assert_eq!(card(ACCESS, &[&read.replace("5030", "5031")], None).id, "access");
        assert_eq!(card(0x80000003, &[&call.replace("c0000005", "80000003")], None).id, "breakpoint");
    }

    #[test]
    fn require_matching_site_and_hardware_for_driver_advice() {
        let amd = "larp: unhandled exception 0xc0000005 at AMDxc64.dll+0xd5aab3";
        let result = card(ACCESS, &[amd], Some(0x1002));
        assert_eq!(result.id, "amd-compiler");
        assert_eq!(result.faulting_module.as_deref(), Some("amdxc64.dll"));
        assert!(result.next_steps[0].contains("Radeon"));
        assert_eq!(result.exit_code, Some(ACCESS));
        let file = format!("{amd}\n  rax 0x0 rbx 0x1\n  #0 other.dll+0x1234");
        let from_file = classify(
            Some(ACCESS as i32),
            &Diagnostics::default(),
            &file,
            &Default::default(),
            None,
            None,
        );
        assert_eq!(from_file.faulting_module, result.faulting_module);
        for vendor in [None, Some(0x10de)] {
            assert!(
                !card(ACCESS, &[amd], vendor)
                    .next_steps
                    .join(" ")
                    .contains("driver")
            );
        }
        assert_eq!(card(1, &[amd], None).faulting_module, None);
        let other = "larp: unhandled exception 0xc0000005 at other.dll+0x18";
        assert_eq!(
            card(ACCESS, &[amd, other, "#1 amdxc64.dll+0x1234"], None).id,
            "access"
        );
        assert_eq!(card(ACCESS, &[], None).confidence, Unknown);
        assert_eq!(
            card(
                ACCESS,
                &["larp: unhandled exception 0xc0000005 at larp-image-abc.dll+0x23cf683"],
                None
            )
            .id,
            "watchdog"
        );
    }

    #[test]
    fn code_only_rules_do_not_invent_a_module_or_driver_version() {
        for (code, expected) in [
            (0x8000_0003, "breakpoint"),
            (0xe06d_7363, "cpp"),
            (0xc000_001d, "instruction"),
            (0x887a_0005, "gpu"),
            (0x887a_0006, "gpu"),
            (0x887a_0007, "gpu"),
            (78, "dxr"),
            (0xc000_0409, "unknown"),
        ] {
            let crash = card(code, &[], None);
            assert_eq!(crash.id, expected);
            assert_eq!(crash.faulting_module, None);
            assert!(!crash.next_steps.join(" ").contains("driver"));
        }
    }

    #[test]
    fn details_for_the_next_runs_are_announced_before_the_report_step() {
        let mut crash = card(0x887a_0005, &[], None);
        let steps = crash.next_steps.len();
        crash.details_follow();
        assert_eq!(crash.next_steps.len(), steps + 1);
        assert_eq!(crash.next_steps[steps - 1..], [DETAILS, REPORT]);
    }

    #[test]
    fn history_keeps_the_last_crash_and_its_unsigned_code() {
        let crash = card(
            ACCESS,
            &["larp: unhandled exception 0xc0000005 at other.dll+0x1234"],
            None,
        );
        let mut history = crate::diagnostics::History::default();
        history.record(0, &[], Some(&crash));
        history.record(0, &[], None);
        let value = serde_json::to_value(history.last_crash().map(|(_, c)| c)).unwrap();
        assert_eq!(value["exitCode"], ACCESS);
        assert_eq!(value["faultingModule"], "other.dll");
        assert_eq!(value["confidence"], "unknown");
        assert!(value["likelyCause"].is_string());
        assert!(value["nextSteps"].as_array().unwrap().len() >= 2);
    }

    const FAST_FAIL: u32 = 0xc000_0409;
    const DRIVER_AV: &str =
        "larp: unhandled exception 0xc0000005 at nvwgf2umx.dll+0x460be7 (read 0x444: unmapped)";

    /// #2624: a first-chance and then an unhandled access violation in the
    /// driver, its registers and frames, the title's output, then crash
    /// reporter lines, and the process ends with 0xC0000409.
    fn issue_2624_stderr() -> Vec<String> {
        let first = DRIVER_AV.replace("unhandled", "first-chance");
        let mut lines = vec![first.clone(), "  rax 0x0 rbx 0x444".into()];
        let frames = ["nvwgf2umx.dll+0x460be7", "nvwgf2umx.dll+0x7c8bc7", "vodka.exe+0x5e6b71", "vodka.exe+0x5e5ab6"];
        lines.extend(frames.iter().enumerate().map(|(i, f)| format!("  #{i:<2} {f}")));
        lines.push(DRIVER_AV.into());
        lines.push("  rax 0x0 rbx 0x444".into());
        lines.extend(frames.iter().enumerate().map(|(i, f)| format!("  #{i:<2} {f}")));
        lines.push("  title said: frame 1234".into());
        lines.push("crash reporter: writing a minidump".into());
        lines.push("larp: crash reporter finished, unhandled exception reports: 1".into());
        lines.push("thread 'main' panicked at the crash reporter".into());
        lines
    }

    #[test]
    fn fail_fast_after_a_driver_fault_reports_both_codes_and_the_site() {
        let lines = issue_2624_stderr();
        let lines: Vec<_> = lines.iter().map(String::as_str).collect();
        let crash = card(FAST_FAIL, &lines, Some(0x10de));
        assert_eq!(crash.id, "frame-gen");
        assert_eq!(crash.exit_code, Some(FAST_FAIL));
        assert_eq!(crash.exception_code, Some(ACCESS));
        assert_eq!(crash.faulting_module.as_deref(), Some("nvwgf2umx.dll"));
        assert_eq!(crash.faulting_offset, Some(0x460be7));
        let value = serde_json::to_value(&crash).unwrap();
        assert_eq!(value["exitCode"], FAST_FAIL);
        assert_eq!(value["exceptionCode"], ACCESS);
        assert_eq!(value["faultingOffset"], 0x460be7);

        // The same child's crash file record: registers, frames, title output.
        let record = format!(
            "unix time 19, process 42\n{DRIVER_AV}\n  rax 0x0\n  #0  nvwgf2umx.dll+0x460be7\n  #1  nvwgf2umx.dll+0x7c8bc7\n  \
             title said: frame 1234\nunix time 20, process 142\nlarp: host GPU failure: unrelated\n"
        );
        let tail = super::super::latest_crash_record(&record, 42, 17).unwrap();
        let from_file = classify(Some(FAST_FAIL as i32), &Diagnostics::default(), tail, &Default::default(), None, None);
        assert_eq!((from_file.id, from_file.exception_code), ("frame-gen", Some(ACCESS)));
        assert_eq!(from_file.faulting_module.as_deref(), Some("nvwgf2umx.dll"));

        // The message is the one for the fault itself, as translated.
        let message = super::super::diagnose_run(Kind::Play, Some(FAST_FAIL as i32), None, tail);
        assert_eq!(message, super::super::diagnose_run(Kind::Play, Some(ACCESS as i32), None, tail));
        assert!(message.contains("NVIDIA / Frame Gen driver") && !message.contains("This code alone"));
    }

    #[test]
    #[cfg(windows)]
    fn fail_fast_exit_uses_the_latest_matching_child_record() {
        use crate::process::{RunReport, diagnose_exit};
        use std::{fs, os::windows::process::ExitStatusExt, process::ExitStatus};

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("7952987A");
        fs::create_dir(&data).unwrap();
        let other = "larp: unhandled exception 0xc0000005 at other.dll+0x12";
        let records = format!(
            "unix time 16, process 42\n{other}\nunix time 18, process 42\n{other}\n\
             unix time 19, process 42\n{DRIVER_AV}\n  #0  other.dll+0x21\n\
             unix time 20, process 142\n{other}\n"
        );
        fs::write(data.join("crashes.log"), records).unwrap();
        let report = RunReport {
            exit: ExitStatus::from_raw(FAST_FAIL),
            pid: 42,
            started: 17,
            unknown_prepare: false,
            compatibility_mode: false,
            diagnostics: Diagnostics::default(),
        };
        let (message, startup, crash) = diagnose_exit(Kind::Play, &report, temp.path(), temp.path(), None);
        let crash = crash.unwrap();
        assert_eq!(startup, None);
        assert!(message.contains("NVIDIA / Frame Gen driver"));
        assert_eq!((crash.exit_code, crash.exception_code), (Some(FAST_FAIL), Some(ACCESS)));
        assert_eq!(crash.faulting_module.as_deref(), Some("nvwgf2umx.dll"));
        assert_eq!(crash.faulting_offset, Some(0x460be7));
    }

    #[test]
    fn fail_fast_after_a_watchdog_fault_keeps_the_watchdog_rule() {
        let av = "larp: unhandled exception 0xc0000005 at larp-image-abc.dll+0x23cf683";
        let crash = card(FAST_FAIL, &[av], None);
        assert_eq!((crash.id, crash.exit_code, crash.exception_code), ("watchdog", Some(FAST_FAIL), Some(ACCESS)));
        // A fault without a site still names the primary code.
        let crash = card(FAST_FAIL, &["larp: unhandled exception 0xc0000005 at 0x7ff612340000"], None);
        assert_eq!((crash.id, crash.exception_code, crash.faulting_module), ("access", Some(ACCESS), None));
    }

    #[test]
    fn a_watchdog_after_a_long_card_wait_names_the_graphics_card() {
        let av = "larp: unhandled exception 0xc0000005 at larp-image-abc.dll+0x23cf683";
        let bp = "larp: unhandled exception 0x80000003 at larp-image-abc.dll+0x2215c35";
        let trace = |said: &str| format!("2026-12-20T10:00:00.000000Z  WARN larp_gpu::host::cardwait: card wait {said}");
        let waits = |wait: u32, s: u32| trace(&format!("{wait}: the relay not finished after {s} s; it waits for the graphics queue to reach 7"));
        let ended = |wait: u32, ms: u32| trace(&format!(r#"ended what="the relay" wait={wait} ms={ms}"#));
        let (early, stuck, second) = (waits(1, 5), waits(1, 20), waits(2, 20));
        let (late, unsaid) = (ended(1, 27_100), ended(0, 1_200));
        for (code, fault) in [(ACCESS, av), (0x8000_0003, bp)] {
            for lines in [
                vec![&*early, &*stuck, fault],
                vec![&*stuck, &*unsaid, fault],
                vec![&*stuck, &*second, &*late, fault],
            ] {
                assert_eq!(card(code, &lines, None).id, "gpu-waited", "{lines:?}");
            }
            // Only the fault's own report tells that a wait was under way.
            for lines in [
                vec![fault, "  card wait under way: 27 s", "  rax 0x0", "  #0 a.dll+0x1"],
                vec![&*stuck, "[logging: dropped 3 events while output was slow]", fault, "  card wait under way: 20 s"],
            ] {
                assert_eq!(card(code, &lines, None).id, "gpu-wait", "{lines:?}");
            }
            // The card went on, however late, the wait was a short one so
            // far, or the words are the title's or another module's.
            let quoted = format!("title said: {stuck}");
            let other = stuck.replace("cardwait", "other");
            for lines in [
                vec![fault],
                vec![&*early, fault],
                vec![&*stuck, &*late, fault],
                // Its end was written only behind the fault.
                vec![&*stuck, fault, "  rax 0x0", &*late],
                vec![fault, &*stuck],
                vec![fault, "  card wait under way: 12 s"],
                vec![fault, "title said: card wait under way: 27 s"],
                vec!["  card wait under way: 27 s", fault],
                vec![&*quoted, fault],
                vec![&*other, fault],
            ] {
                assert_eq!(card(code, &lines, None).id, "watchdog", "{lines:?}");
            }
        }
        // Not the watchdog: the wait explains nothing.
        assert_eq!(card(ACCESS, &[&stuck, "larp: unhandled exception 0xc0000005 at other.dll+0x1"], None).id, "access");
    }

    #[test]
    fn known_nvidia_addresses_get_their_own_advice() {
        for site in ["0x460b97", "0xb1722c", "0xfd8ab9"] {
            let line = format!("larp: unhandled exception 0xc0000005 at nvwgf2umx.dll+{site} (read 0x8: unmapped)");
            let crash = card(ACCESS, &[&line], Some(0x10de));
            assert_eq!(crash.id, "nvidia-driver", "{site}");
            assert!(crash.likely_cause.contains("not known yet"));
            let message = crash.message();
            assert!(message.lines().eq([crash.likely_cause].into_iter().chain(crash.next_steps[..3].iter().copied())), "{message}");
        }
        for site in ["nvwgf2umx.dll+0x460be7", "nvwgf2umx.dll+0xb1724e"] {
            assert_eq!(card(ACCESS, &[&format!("larp: unhandled exception 0xc0000005 at {site}")], None).id, "frame-gen");
        }
        let other = "larp: unhandled exception 0xc0000005 at other.dll+0x460b97";
        assert_eq!(card(ACCESS, &[other], None).id, "access");
        // The fail-fast that only Windows Error Reporting sees has no address
        // in the log: nothing is claimed for it.
        assert_eq!(card(FAST_FAIL, &[], Some(0x10de)).id, "unknown");
    }

    #[test]
    fn lone_fail_fast_and_handled_exceptions_name_nothing() {
        for lines in [
            &[][..],
            &["larp: first-chance exception 0xc0000005 at nvwgf2umx.dll+0x460be7 (read 0x444: unmapped)"],
            &["larp: first-chance exception 0x80000003 at larp-image-abc.dll+0x2219650", "  #0  nvwgf2umx.dll+0x1"],
            &["  title said: unhandled exception 0xc0000005 at nvwgf2umx.dll+0x460be7"],
        ] {
            let crash = card(FAST_FAIL, lines, Some(0x10de));
            assert_eq!(crash.id, "unknown", "{lines:?}");
            assert_eq!((crash.exception_code, crash.faulting_module, crash.faulting_offset), (None, None, None));
            let tail = lines.join("\n");
            let message = super::super::diagnose_run(Kind::Play, Some(FAST_FAIL as i32), None, &tail);
            assert!(message.contains("This code alone"), "{message}");
        }
        // A fail-fast reported as the unhandled exception itself is one code.
        let own = card(FAST_FAIL, &["larp: unhandled exception 0xc0000409 at other.dll+0x1234"], None);
        assert_eq!((own.exception_code, own.faulting_module.as_deref()), (None, Some("other.dll")));
        // Another exit status never borrows an earlier fault.
        let crash = card(1, &[DRIVER_AV], None);
        assert_eq!((crash.exception_code, crash.faulting_module), (None, None));
    }

    #[test]
    fn earlier_children_never_supply_the_primary_fault() {
        let earlier = format!(
            "unix time 16, process 42\n{DRIVER_AV}\n  #0  nvwgf2umx.dll+0x460be7\n\
             unix time 18, process 41\n{DRIVER_AV}\n  #0  nvwgf2umx.dll+0x460be7\n"
        );
        // The same process ID from an earlier launch, and another process.
        assert_eq!(super::super::latest_crash_record(&earlier, 42, 17), None);
        // This child's own later record without a fault replaces nothing.
        let later = format!("{earlier}unix time 19, process 42\nlarp: panic on thread \"main\": stopped\n");
        let tail = super::super::latest_crash_record(&later, 42, 17).unwrap();
        let mut diagnostics = Diagnostics::default();
        diagnostics.panic = Some("panicked at stopped".into());
        let crash = classify(Some(FAST_FAIL as i32), &diagnostics, tail, &Default::default(), None, None);
        assert_eq!((crash.id, crash.exception_code, crash.faulting_module), ("panic", None, None));
        // On stderr a later fault replaces an earlier one of the same child.
        let crash = card(FAST_FAIL, &[DRIVER_AV, "larp: unhandled exception 0xc0000409 at vodka.exe+0x10"], None);
        assert_eq!((crash.exception_code, crash.faulting_module.as_deref()), (None, Some("vodka.exe")));
    }

    #[test]
    fn specific_failures_require_terminal_evidence() {
        let http = "larp: unimplemented import libHttpClient.GDK.dll!HCInitialize called";
        let malformed = "Error: malformed image: Could not read file magic";
        let load =
            r"Error: LoadLibraryExW(C:\cache\images\larp-image-123.dll) failed: (os error 998)";
        assert_eq!(card(0xc0000409, &[http], None).id, "http-init");
        assert_eq!(card(0xc0000409, &[http], None).faulting_module, None);
        assert_eq!(
            card(
                0xc0000409,
                &["title said: libHttpClient.GDK.dll!HCInitialize"],
                None
            )
            .id,
            "unknown"
        );
        assert_eq!(card(1, &[malformed], None).id, "malformed-image");
        assert_eq!(
            card(1, &[load, "Stack backtrace:", "  0: main"], None).id,
            "load-image"
        );
        for lines in [
            &[http][..],
            &[malformed, "Error: different"],
            &["Error: unrelated (os error 998)"],
            &[],
        ] {
            assert_eq!(card(1, lines, None).id, "unknown");
        }
        assert_eq!(
            card(101, &["thread panicked at src/lib.rs"], None).id,
            "panic"
        );
        let unknown = classify(None, &Diagnostics::default(), "", &Default::default(), None, None);
        assert_eq!(unknown.exit_code, None);
        assert_eq!(unknown.confidence, Unknown);
        assert!(RULES.iter().all(|r| !r.4.is_empty()));
    }

    #[test]
    fn the_crash_reporters_breakpoint_defers_to_the_fault_it_follows() {
        const BREAKPOINT: u32 = 0x8000_0003;
        let av = "larp: unhandled exception 0xc0000005 at VCRUNTIME140.dll+0x1cc66 \
                  (read 0xf8: nothing mapped there)";
        let reporter =
            "larp: unhandled exception 0x80000003 at larp-image-b99f876b74d4a77f.dll+0x22106e0";
        let log = format!(
            "unix time 18, process 42\n{av}\n  #0  VCRUNTIME140.dll+0x1cc66\n\
             unix time 19, process 42\n{reporter}\n"
        );
        let record = super::super::crash_record(&log, 42, 17).unwrap();
        let code = Some(BREAKPOINT as i32);
        let from_file = classify(code, &Diagnostics::default(), &record, &Default::default(), None, None);
        for crash in [card(BREAKPOINT, &[av, reporter], None), from_file] {
            assert_eq!(crash.id, "access");
            assert_eq!(crash.exit_code, Some(BREAKPOINT));
            assert_eq!(crash.exception_code, Some(0xc000_0005));
            assert_eq!(crash.faulting_module.as_deref(), Some("vcruntime140.dll"));
            assert_eq!(crash.faulting_offset, Some(0x1cc66));
        }
        // Alone, the breakpoint is still the fault.
        let alone = card(BREAKPOINT, &[reporter], None);
        assert_eq!((alone.id, alone.exception_code), ("breakpoint", None));
        assert_eq!(alone.faulting_offset, Some(0x22106e0));
        // An exit at a breakpoint nothing reported does not borrow the fault.
        let unreported = card(BREAKPOINT, &[av], None);
        assert_eq!((unreported.id, unreported.exception_code), ("breakpoint", None));
        assert_eq!(unreported.faulting_module, None);
    }
}
