use super::*;
use crate::platform::fixed_drive;
use crate::save_import::{TITLE, check_importable, plain_dir, shown_slots};
use std::io::Read as _;

const FORMER: &str = "Used before";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSource {
    /// The `data` folder holding `7952987A\saves`.
    pub data_dir: PathBuf,
    pub label: String,
    pub chosen: bool,
    /// Story save slots (`SARC*`) the game shows.
    pub slots: usize,
    /// Slots of other profiles, which it does not show.
    pub other_profiles: usize,
    /// Newest save, seconds since 1970.
    pub newest: u64,
    /// The folder in use has no saves that an import would replace.
    pub importable: bool,
    /// False for a folder used before on a network or removable drive.
    pub checked: bool,
}

/// `previous` are the data folders the launcher used before. Without them only
/// `extra`, the folder the player picked, is looked at. `configs` are the
/// folders launcher-config.json can live in, `launcher` that of the running
/// launcher.
pub fn find_saves(
    current: &Path,
    extra: Option<&Path>,
    previous: Option<Vec<PathBuf>>,
    configs: &[PathBuf],
    launcher: Option<&Path>,
) -> Vec<SaveSource> {
    let Some(previous) = previous else {
        return collect_sources(current, Vec::new(), extra);
    };
    let mut candidates: Vec<_> = previous
        .into_iter()
        .map(|dir| (dir, FORMER.to_owned()))
        .collect();
    // Nobody asked for these. A path in some file must not make the launcher
    // contact another machine.
    let found = own_candidates(configs, launcher)
        .into_iter()
        .map(|dir| (dir, "Another VODKA folder".to_owned()))
        .chain(crate::platform::save_candidates());
    candidates.extend(found.filter(|(dir, _)| fixed_drive(dir)));
    collect_sources(current, candidates, extra)
}

/// The data folders other copies of the launcher used. A release unpacked
/// into a new folder, or a switch between a portable and an installed
/// configuration, starts with a data folder of its own.
fn own_candidates(configs: &[PathBuf], launcher: Option<&Path>) -> Vec<PathBuf> {
    let mut folders = configs.to_vec();
    let cores = configs.iter().filter_map(|dir| remembered(dir, "larpExe"));
    folders.extend(cores.filter_map(|core| core.parent().map(Path::to_owned)));
    for near in launcher
        .into_iter()
        .flat_map(|dir| dir.ancestors().skip(1).take(2))
    {
        for release in releases(near) {
            // Unpacking often adds a folder of the same name inside.
            folders.extend(releases(&release));
            folders.push(release);
        }
    }
    folders.retain(|dir| fixed_drive(dir));
    let mut found = Vec::new();
    for folder in folders {
        // The same places the launcher picks its first data folder from.
        found.extend(remembered(&folder, "dataDir"));
        found.extend(remembered(&folder, "gameDir").map(|dir| dir.join("data")));
        found.push(folder.join("data"));
    }
    found
}

/// Folders in `dir` that are or were a release, by name or by what they hold.
fn releases(dir: &Path) -> Vec<PathBuf> {
    if !fixed_drive(dir) {
        return Vec::new();
    }
    let folders = fs::read_dir(dir).into_iter().flatten().flatten();
    // A folder with more than this is not where someone unpacks releases.
    folders
        .take(2000)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_ascii_lowercase(),
                entry.path(),
            )
        })
        .filter(|(name, dir)| {
            name.contains("vodka")
                || name.contains("larp")
                || dir.join("launcher-config.json").is_file()
                || dir.join("vodka.exe").is_file()
        })
        .map(|(_, dir)| dir)
        .take(50)
        .collect()
}

/// A path that the launcher configuration in `folder` names.
fn remembered(folder: &Path, key: &str) -> Option<PathBuf> {
    let file = folder.join("launcher-config.json");
    // Not a link, a pipe or a device. A longer file does not parse.
    if !fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let mut bytes = Vec::new();
    let file = fs::File::open(file).ok()?;
    file.take(1024 * 1024).read_to_end(&mut bytes).ok()?;
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let config: serde_json::Value = serde_json::from_slice(json).ok()?;
    let path = PathBuf::from(config["paths"][key].as_str()?);
    path.is_absolute().then_some(path)
}

fn chosen_data_dirs(folder: &Path) -> impl Iterator<Item = PathBuf> {
    // Import expects the data root even when the picker starts inside the title.
    let title = if folder
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("saves"))
    {
        folder.parent()
    } else {
        Some(folder)
    };
    let data = title
        .filter(|dir| {
            dir.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(TITLE))
        })
        .and_then(Path::parent);
    data.into_iter()
        .map(Path::to_owned)
        .chain([folder.to_owned(), folder.join("data")])
}

fn collect_sources(
    current: &Path,
    candidates: Vec<(PathBuf, String)>,
    extra: Option<&Path>,
) -> Vec<SaveSource> {
    let importable = check_importable(current).is_ok() && current.ancestors().any(Path::exists);
    // Different data roots can share a title directory through a junction.
    let mut seen = std::collections::HashSet::new();
    let mut found: Vec<SaveSource> = Vec::new();
    // Deduplication keeps the first match, so give the explicit selection priority.
    let chosen = extra
        .into_iter()
        .flat_map(chosen_data_dirs)
        .map(|dir| (dir, "Chosen folder".to_owned(), true));
    let automatic = candidates
        .into_iter()
        .map(|(dir, label)| (dir, label, false));
    for (dir, label, chosen) in chosen.chain(automatic) {
        // Always listed, so the way back is never lost. But a share that does
        // not answer must not hold up the other folders.
        let former = label == FORMER;
        if former && found.iter().any(|source| source.data_dir == dir) {
            continue;
        }
        let checked = !former || fixed_drive(&dir);
        let (mut slots, mut newest, mut other_profiles) = (0, 0, 0);
        if checked && (!former || plain_dir(&dir.join(TITLE).join("saves"))) {
            let Ok(saves) = crate::save_import::separate_source(&dir, current) else {
                continue;
            };
            let Ok(identity) = same_file::Handle::from_path(&saves) else {
                continue;
            };
            if !seen.insert(identity) {
                continue;
            }
            (slots, newest, other_profiles) = shown_slots(&saves);
        }
        if former || slots + other_profiles > 0 {
            found.push(SaveSource {
                data_dir: dir,
                label,
                chosen,
                slots,
                other_profiles,
                newest,
                importable: importable && slots > 0,
                checked,
            });
        }
    }
    found.sort_by_key(|source| std::cmp::Reverse(source.newest));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save_import::story_slots;

    #[test]
    fn chosen_save_folders_resolve_to_the_data_root() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let title = data.join(TITLE);
        let saves = title.join("saves");
        let other = data.join("other");
        let slot = saves.join("0009000000000001/00000000-0000-0000-0000-00007952987a/SARC0001");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("save"), b"story").unwrap();
        fs::create_dir(&other).unwrap();
        // Supply all candidates here so tests never inspect real AppData.
        let find = |current: &Path, picked: &Path| collect_sources(current, vec![], Some(picked));
        for picked in [temp.path(), &data, &title, &saves] {
            let found = find(&other, picked);
            assert_eq!(found.len(), 1, "{picked:?}");
            assert_eq!(found[0].data_dir, data);
            assert_eq!(found[0].slots, 1);
            assert!(found[0].chosen);
            assert!(find(&data, picked).is_empty());
        }
        assert!(find(&other, &saves.join("0009000000000001")).is_empty());
        fs::remove_file(slot.join("save")).unwrap();
        assert!(find(&other, &saves).is_empty());
    }

    #[test]
    fn folders_of_other_launcher_copies_are_searched() {
        let temp = tempfile::tempdir().unwrap();
        let story = |data: &Path| {
            let slot = data
                .join(TITLE)
                .join("saves/0009000000000001/00000000-0000-0000-0000-00007952987a/SARC0001");
            fs::create_dir_all(&slot).unwrap();
            fs::write(slot.join("save"), b"story").unwrap();
        };
        let downloads = temp.path().join("downloads");
        let launcher = downloads.join("vodka-new");
        let current = launcher.join("data");
        let nested = downloads.join("vodka-old/vodka/data");
        let renamed = downloads.join("before/data");
        let chosen = temp.path().join("chosen");
        let unrelated = downloads.join("unrelated/data");
        for data in [&nested, &renamed, &chosen, &unrelated] {
            story(data);
        }
        fs::write(downloads.join("before/vodka.exe"), b"").unwrap();
        let config = temp.path().join("config");
        fs::create_dir(&config).unwrap();
        let json = serde_json::json!({ "paths": { "dataDir": chosen, "gameDir": "relative" } });
        fs::write(
            config.join("launcher-config.json"),
            format!("\u{feff}{json}"),
        )
        .unwrap();

        let find = || {
            let dirs = own_candidates(&[config.clone()], Some(&launcher));
            let named = dirs.into_iter().map(|dir| (dir, String::new())).collect();
            collect_sources(&current, named, None)
        };
        let found = find();
        assert_eq!(found.len(), 3);
        for data in [&nested, &renamed, &chosen] {
            assert!(
                found.iter().any(|source| source.data_dir == *data),
                "{data:?}"
            );
        }
        assert!(found.iter().all(|source| source.importable));
        story(&current);
        let found = find();
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|source| !source.importable));
    }

    #[test]
    fn a_folder_used_before_is_always_listed_and_other_profiles_are_named() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str, slot: &str| {
            let data = temp.path().join(name);
            let slot = data.join(TITLE).join("saves").join(slot).join("SARC0001");
            fs::create_dir_all(&slot).unwrap();
            fs::write(slot.join("save"), b"story").unwrap();
            data
        };
        let own = folder(
            "own",
            "0009000000000001/00000000-0000-0000-0000-00007952987a",
        );
        let foreign = folder(
            "foreign",
            "0009000000000002/00000000-0000-0000-0000-00007952987a",
        );
        let gone = temp.path().join("gone");
        let share = PathBuf::from(if cfg!(windows) {
            r"\\server\share\data"
        } else {
            "/media/stick/data"
        });
        let before = [&own, &gone, &share].map(|dir| (dir.clone(), FORMER.to_owned()));
        let find = |current: &Path| {
            let mut candidates = before.to_vec();
            candidates.push((foreign.clone(), "other".into()));
            candidates.push((temp.path().join("nothing"), "other".into()));
            collect_sources(current, candidates, None)
                .into_iter()
                .map(|s| {
                    (
                        s.data_dir,
                        s.slots,
                        s.other_profiles,
                        s.checked,
                        s.importable,
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut expected = vec![
            (own.clone(), 1, 0, true, true),
            (gone, 0, 0, true, false),
            (share, 0, 0, false, false),
            (foreign.clone(), 0, 1, true, false),
        ];
        assert_eq!(find(&temp.path().join("current")), expected);
        // The drive of the folder in use is gone.
        expected[0].4 = false;
        assert_eq!(find(Path::new("")), expected);
    }

    #[test]
    fn only_a_small_regular_configuration_is_read() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("launcher-config.json");
        let mut text = serde_json::json!({ "paths": { "dataDir": temp.path() } }).to_string();
        fs::write(&file, &text).unwrap();
        assert_eq!(remembered(temp.path(), "dataDir").unwrap(), temp.path());
        text.insert_str(1, &" ".repeat(1024 * 1024));
        fs::write(&file, &text).unwrap();
        assert!(remembered(temp.path(), "dataDir").is_none());
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(remembered(temp.path(), "dataDir").is_none());
    }

    #[test]
    fn picker_prefers_a_duplicate_choice_and_never_marks_unrelated_sources() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("automatic");
        let current = root.path().join("current");
        for dir in [&data, &current] {
            let slot = dir
                .join(TITLE)
                .join("saves/0009000000000001/00000000-0000-0000-0000-00007952987a/SARC0001");
            fs::create_dir_all(&slot).unwrap();
            fs::write(slot.join("save"), b"story").unwrap();
        }
        let find = |picked: &Path| {
            collect_sources(
                &current,
                vec![(data.clone(), "automatic".into())],
                Some(picked),
            )
        };
        let saves = data.join(TITLE).join("saves");
        let duplicate = find(&saves);
        assert_eq!(duplicate.len(), 1);
        assert!(duplicate[0].chosen);
        assert_eq!(duplicate[0].label, "Chosen folder");
        for picked in [
            saves.join("0009000000000001"),
            current.join(TITLE).join("saves"),
            root.path().join("missing"),
        ] {
            let sources = find(&picked);
            assert_eq!(sources.len(), 1, "{picked:?}");
            assert_eq!(sources[0].data_dir, data);
            assert!(!sources[0].chosen, "{picked:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn picker_and_import_reject_current_folder_with_different_casing() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let slot = data
            .join(TITLE)
            .join("saves/0009000000000001/00000000-0000-0000-0000-00007952987a/SARC0001");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("save"), b"story").unwrap();
        let case = temp.path().join("DATA");
        assert!(
            collect_sources(&data, vec![(case.clone(), "case".into())], Some(&case)).is_empty()
        );
        assert!(crate::save_import::import_saves(&case, &data).is_err());
        let canonical = data.canonicalize().unwrap();
        assert!(collect_sources(&data, vec![], Some(&canonical)).is_empty());
        assert!(crate::save_import::import_saves(&canonical, &data).is_err());
    }

    #[cfg(any(unix, windows))]
    #[cfg_attr(
        windows,
        ignore = "requires a temp volume that supports creating directory junctions"
    )]
    #[test]
    fn picker_excludes_and_deduplicates_aliased_title_directories() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let alias = temp.path().join("alias");
        let slot = data
            .join(TITLE)
            .join("saves/0009000000000001/00000000-0000-0000-0000-00007952987a/SARC0001");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("save"), b"story").unwrap();
        fs::create_dir(&alias).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(data.join(TITLE), alias.join(TITLE)).unwrap();
        #[cfg(windows)]
        {
            let result = crate::process::command("cmd.exe")
                .current_dir(temp.path())
                .args(["/d", "/c", "mklink", "/J"])
                .arg(alias.join(TITLE))
                .arg(data.join(TITLE))
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        assert!(crate::save_import::import_saves(&alias, &data).is_err());

        assert!(collect_sources(&data, vec![], Some(&alias)).is_empty());
        let automatic = vec![(data, "automatic".into())];
        let found = collect_sources(&temp.path().join("current"), automatic, Some(&alias));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].data_dir, alias);
        assert!(found[0].chosen);
    }

    use crate::save_import::save_layout;

    #[test]
    fn picker_dates_the_highest_readable_version_without_cleaning_up() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("A");
        let b = root.path().join("B");
        let saves = a.join(TITLE).join("saves");
        let slot = save_layout::container_dir(
            &saves.join("0009000000000001/00000000-0000-0000-0000-00007952987a"),
            "SARC0001",
        );
        let other = save_layout::container_dir(
            &b.join(TITLE)
                .join("saves/0009000000000001/00000000-0000-0000-0000-00007952987a"),
            "SARC0002",
        );
        let write = |slot: &Path, version: &str, name: &str, blobs: &[&str], seconds: u64| {
            let path = slot.join(version);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("0"), b"data").unwrap();
            let file = path.join("manifest");
            fs::write(&file, save_layout::manifest(name, "", blobs)).unwrap();
            let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };

        write(&slot, "v1", "SARC0001", &["story"], 100);
        write(&slot, "v2", "SARC0001", &["story", "second"], 300);
        write(&slot, "v3", "SARC0002", &["story"], 400);
        write(&slot, "v4", "SARC0001", &["story"], 500);
        fs::write(slot.join("v4/manifest"), b"torn").unwrap();
        write(&slot, "v05", "SARC0001", &["story"], 600);
        write(&slot, "v6.new", "SARC0001", &["story"], 700);
        write(&other, "v1", "SARC0002", &["story"], 200);

        let sources = || {
            collect_sources(
                root.path(),
                vec![(a.clone(), "A".into()), (b.clone(), "B".into())],
                None,
            )
            .into_iter()
            .map(|s| (s.label, s.newest))
            .collect::<Vec<_>>()
        };
        assert_eq!(sources(), [("B".into(), 200), ("A".into(), 100)]);
        fs::write(slot.join("v2/1"), b"second").unwrap();
        assert_eq!(sources(), [("A".into(), 300), ("B".into(), 200)]);
        write(&slot, "v10", "SARC0001", &["story"], 200);
        assert_eq!(story_slots(&saves), (1, 200));
        for version in ["v1", "v2", "v3", "v4", "v05", "v6.new", "v10"] {
            assert!(slot.join(version).join("0").is_file());
        }
    }

    #[test]
    fn picker_keeps_legacy_blobs_and_skips_empty_or_deleted_slots() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("profile/title");
        let legacy = game.join("SARC0001");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join(".display"), b"label").unwrap();
        fs::write(game.join("SARC0002"), b"not a directory").unwrap();
        fs::create_dir_all(game.join("SARC0003.gone")).unwrap();
        fs::write(game.join("SARC0003.gone/save"), b"deleted").unwrap();
        let torn = save_layout::container_dir(&game, "SARC0004").join("v1");
        fs::create_dir_all(&torn).unwrap();
        fs::write(torn.join("0"), b"no manifest").unwrap();
        assert_eq!(story_slots(root.path()), (0, 0));
        fs::write(legacy.join("old%20save"), b"story").unwrap();
        assert_eq!(story_slots(root.path()).0, 1);
    }

    #[test]
    fn saves_import_keeps_a_backup() {
        let temp = tempfile::tempdir().unwrap();
        let larp = temp.path().join("larp").join("data");
        let game = larp
            .join(TITLE)
            .join("saves")
            .join("0009000000000001")
            .join("00000000-0000-0000-0000-00007952987a");
        let slot = save_layout::container_dir(&game, "SARC0001").join("v1");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("0"), b"save").unwrap();
        fs::write(
            slot.join("manifest"),
            save_layout::manifest("SARC0001", "", &["story"]),
        )
        .unwrap();
        let vodka = temp.path().join("vodka");
        let own = vodka.join(TITLE).join("saves").join("old");
        fs::create_dir_all(&own).unwrap();

        // Keep the test independent of any real saves under LOCALAPPDATA.
        let found = collect_sources(&vodka, vec![(larp.clone(), "fixture".into())], None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].slots, 1);

        let message = crate::save_import::import_saves(&larp, &vodka).unwrap();
        assert!(message.contains("Imported 2"), "{message}");
        assert!(
            vodka
                .join(TITLE)
                .join("saves")
                .join("0009000000000001")
                .is_dir()
        );
        let backups = fs::read_dir(vodka.join(TITLE))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("saves-backup-"))
            .count();
        assert_eq!(backups, 1);
    }
}
