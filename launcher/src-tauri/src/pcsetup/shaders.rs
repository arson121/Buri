use super::*;
/// Summary of files inside `shader-replace/` compared against VODKA's own shipped list.
#[derive(Debug, Default)]
pub struct ShaderPackAudit {
    pub vodka_files: usize,
    missing: std::collections::BTreeSet<&'static str>,
    /// Shader files and pack markers that are not VODKA's (see [`release_shader_name`]).
    pub foreign_files: Vec<PathBuf>,
    pub foreign_dxil: usize,
    pub has_victory_marker: bool,
    pub is_source_tree: bool,
}

/// Resolves the active `shader-replace` directory the same way `process.rs` does.
pub fn resolve_shader_replace_dir(config: &Config, root: &Path) -> Option<PathBuf> {
    if !config.paths.shader_replace.as_os_str().is_empty() {
        return config
            .paths
            .shader_replace
            .is_dir()
            .then(|| config.paths.shader_replace.clone());
    }
    crate::platform::shader_dir(root)
}

/// Whether `chosen` is the folder the game uses when the setting is blank
/// (#4278): the same folder by resolved path, so that choosing it by hand
/// leaves the setting blank instead of changing what the warm cache is
/// keyed by when the path is written differently. A folder that only an
/// environment variable selects is not the bundled one.
pub fn is_bundled_shader_dir(larp_exe: &Path, chosen: &Path) -> bool {
    if environment_override().is_some() {
        return false;
    }
    let Some(bundled) = larp_exe.parent().and_then(crate::platform::shader_dir) else {
        return false;
    };
    bundled.canonicalize().is_ok_and(|bundled| chosen.canonicalize().is_ok_and(|chosen| chosen == bundled))
}

/// On Linux this variable selects the folder while the setting is blank.
fn environment_override() -> Option<PathBuf> {
    let value = crate::platform::WRAPPED.then(|| std::env::var_os("LARP_SHADER_REPLACE"))?;
    value.filter(|dir| !dir.is_empty()).map(PathBuf::from)
}

type KnownFiles = [(u64, &'static str)];

/// The lighting-tile shaders of releases before v0.9.0 that vodka.exe refuses
/// to start with: the files of `LEGACY_TILE_DXIL` in
/// `crates/larp-gpu/src/shader_replace.rs`, here by size and SHA-256. The
/// runtime stays the judge. This only finds out early, and says which folder.
const OLD_TILE_SHADERS: &KnownFiles = &[
    (300_020, "1f3ccd52ec2410d679d327a257cc652f4adbe89b1ad9ca2585eaf2d323234198"), // 1250dc0656b3c091
    (40_456, "b55732c13a2772c315a1decba02280781c14af5360dac84f93b36d71ef6c0526"), // 17829ac71aab4e8d
    (40_636, "652504ef701942416cff57600051c4ef5a1f6b7844e6e943c99dee7b275dc9e0"), // 191ecaed66eea3b1
    (289_836, "4f354d92a23c340425ea2bb92f013ed7783b382e183f2cb3b1280eec5463ff5a"), // 221925bf9ed4e06e
    (206_220, "1932d4a3e215764cdea167b6aace90d490259f2ac6ad24c52234749e97fd663a"), // 22f3f0f74693bff9
    (200_448, "257ce4368e3c14ef627f3742fc84da3d2b3bc5dce503ea719f2ccb868111f055"), // 534b3645dd344ab2
    (245_936, "b2af581eab02508304eabc62a4c6bec7fe66b8edcdeff373d18f0fc84768ebba"), // 693d1d787d4a22eb
    (333_200, "61bd3a8fbd572d082781e20b4ed1093b86ae7437498a90fa2b0ea1354e81b639"), // 7ec122fc9eedf367
    (219_156, "60d1e1e67aa65197fbd30007ff79299b9f996550fec408926cbe9de6e517f681"), // 813783478ebb80e6
    (30_476, "127e5ef9ae6042493f7cbef4c68af3bf3d96ff3c0e589802fd1929cfdc305197"), // a1b20bc47e3c9597
    (243_600, "271293723b9e8c9fca3ccc4c9deff310c46afba681a5559ec92290cf234d0af5"), // a41f0b553a07e79d
    (42_268, "ec6762f7fb63730ba87c2eed85290405ce28d8aadbaf8f0b9170137398e4a1c1"), // afeea48bbb9913ad
    (12_556, "bb6a0c16ec509927230f369ec1357d452dab06bb41c6f2221254439ea72e460e"), // b8f3f7979d6bbc50
    (31_552, "0de24e4fdf3b3a18d3628372f8f1c231833cfec5d1909afc5266901796d7e1e3"), // e8c962358d862e3f
    (279_560, "616afe7303eae7f4fdf6b73c4507589872d2e9a5c46b8225644ec79195a578c6"), // fb515ca95d694c18
    (327_640, "709660f7e5ae36dd14028c3a200ecf4ff57af608eb63eebdfa9775f5e19b1fe3"), // ffd9788ba9fec033
    (113_784, "6cc5bd57d9a5496af2ba30ad24c15c677db0eb38d503fb1c52f082831f5d9f0c"), // nvidia-od/191ecaed66eea3b1
    (12_584, "e94226343b3d829f928b4ffcd83693c5d36508b5304370b3556083a62d2d4f66"), // b8f3f7979d6bbc50 (larp-60fps)
    (12_540, "28c2cce78829cfb3bc112e7d0a9187837c4cbba16d9a0a06d688036656a6fab7"), // heap-2097152/b8f3f7979d6bbc50 (LarpCity 1.3.1)
];

fn is_known_file(path: &Path, known: &KnownFiles) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() || !known.iter().any(|&(size, _)| size == meta.len()) {
        return false;
    }
    fs::read(path).is_ok_and(|bytes| {
        let digest = format!("{:x}", Sha256::digest(&bytes));
        known.contains(&(bytes.len() as u64, digest.as_str()))
    })
}

/// Whether `dir` holds a lighting-tile shader the runtime would refuse. Like
/// the runtime, it looks at every compute shader under its exact name and
/// ignores retired files.
fn has_old_tile_shaders(dir: &Path, known: &KnownFiles) -> bool {
    let loaded = |name: &str| {
        let retired = SHIPPED_SHADERS.binary_search(&name).is_ok() && RELEASE_SHADERS.binary_search(&name).is_err();
        name.strip_suffix(".compute.dxil").is_some_and(|hash| {
            hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }) && !retired
    };
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_name().to_str().is_some_and(loaded))
        .map(|entry| entry.path())
        .chain([dir.join(super::SHADOW_OD)])
        .any(|path| is_known_file(&path, known))
}

/// A folder chosen in Settings, or by the environment variable, outlives every
/// update and reinstall, so files from an older release in it stop each start
/// until the choice changes. Offers the bundled folder when that one holds
/// exactly this release's pack. Nothing is deleted.
pub(crate) fn check_old_custom_folder(config: &Config, root: &Path) -> Option<Check> {
    old_selected_folder(&config.paths.shader_replace, environment_override(), root, OLD_TILE_SHADERS)
}

/// The variable comes first. On Linux its folder can already stand in the
/// setting here, and changing the setting does not help while it is set.
fn old_selected_folder(setting: &Path, variable: Option<PathBuf>, root: &Path, known: &KnownFiles) -> Option<Check> {
    if let Some(selected) = variable {
        let dir: &Path = if setting.as_os_str().is_empty() { &selected } else { setting };
        let next = if dir == selected {
            "The environment variable LARP_SHADER_REPLACE selects it. Remove the variable and restart VODKA to use the bundled shaders."
        } else {
            "The setting selects it, and the environment variable LARP_SHADER_REPLACE selects another folder. Clear the setting, remove the variable and restart VODKA to use the bundled shaders."
        };
        return has_old_tile_shaders(dir, known).then(|| old_folder(dir, next));
    }
    if setting.as_os_str().is_empty() {
        return None;
    }
    old_custom_folder(setting, root, known, |dir| ensure_bundled(dir).is_ok())
}

/// Checked again when the player clicks: the files may have changed since.
pub(crate) fn ensure_bundled_shaders(root: &Path) -> Result<()> {
    if let Some(dir) = environment_override() {
        anyhow::bail!(
            "The environment variable LARP_SHADER_REPLACE selects the shader folder {}. Remove the variable and restart VODKA to use the bundled shaders.",
            dir.display()
        );
    }
    ensure_bundled(&root.join("shader-replace"))
}

fn ensure_bundled(dir: &Path) -> Result<()> {
    anyhow::ensure!(
        super::bundled_pack_complete(dir, super::SHADER_PACK_SHA256),
        "The bundled shaders are not complete. Extract the complete VODKA release again."
    );
    Ok(())
}

fn old_folder(dir: &Path, next: &str) -> Check {
    Check::new("shader-folder", "Shader replacements", Status::Bad, format!(
        "The selected shader folder {} holds files from an older VODKA release. This version cannot start with them, \
         and reinstalling does not change the setting. {next}",
        dir.display()
    ))
}

fn old_custom_folder(dir: &Path, root: &Path, known: &KnownFiles, complete: impl Fn(&Path) -> bool) -> Option<Check> {
    if !has_old_tile_shaders(dir, known) {
        return None;
    }
    let bundled = root.join("shader-replace");
    let same = |a: &Path, b: &Path| a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b));
    if same(&bundled, dir) {
        return None;
    }
    Some(if complete(&bundled) {
        old_folder(dir, "Switch to the bundled shaders to play. The old folder is kept.").fix("Use bundled shaders", false, false)
    } else {
        old_folder(dir, "Extract the complete VODKA release again to restore the bundled shaders, then switch to them.")
    })
}

/// Common filename grammar. Only the updater accepts future sidecar types.
pub(crate) fn shader_extension(name: &str) -> Option<&str> {
    let mut parts = name.split('.');
    let hash = parts.next()?;
    if hash.len() != 16
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(parts.next()?, "compute" | "pixel" | "vertex" | "mesh")
    {
        return None;
    }
    let ext = parts.next()?;
    parts.next().is_none().then_some(ext)
}

/// Match the shader filenames packaged by scripts/build-release.ps1.
pub(crate) fn release_shader_name(name: &str) -> bool {
    shader_extension(name).is_some_and(|ext| PACK_EXTENSIONS.contains(&ext))
}

/// Audits `dir` for foreign shader-pack files (e.g. Victory/ReVictory or LarpCity packs
/// mixed into VODKA's `shader-replace/`).
pub fn audit_shader_replace(dir: &Path) -> ShaderPackAudit {
    let mut audit = ShaderPackAudit::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return audit;
    };
    let files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    // Dev checkouts pointing directly at `shaders/replace` contain `.hlsl` sources.
    if files.iter().any(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("hlsl"))
    }) {
        audit.is_source_tree = true;
        audit.vodka_files = files.len();
        return audit;
    }
    audit.missing.extend(RELEASE_SHADERS.iter().copied());
    for path in files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if RELEASE_SHADERS.binary_search(&lower.as_str()).is_ok() {
            audit.vodka_files += 1;
            audit.missing.remove(name);
        } else if SHIPPED_SHADERS.binary_search(&lower.as_str()).is_ok() {
            // The renderer skips retired files. Neither count nor remove them.
            continue;
        } else if lower == ".shader-pack-version" || release_shader_name(&lower) {
            if lower == ".shader-pack-version" {
                audit.has_victory_marker = true;
            }
            if lower.ends_with(".dxil") {
                audit.foreign_dxil += 1;
            }
            audit.foreign_files.push(path);
        }
    }
    audit.foreign_files.sort();
    audit
}

pub(crate) fn check_shader_replace(config: &Config, root: &Path) -> Check {
    let title = "Shader replacements";
    let Some(dir) = resolve_shader_replace_dir(config, root) else {
        return Check::new(
            "shaders",
            title,
            Status::Bad,
            if crate::platform::WRAPPED {
                "Missing shader-replace folder. Extract the complete Linux archive or select a shader folder."
            } else {
                "Missing shader-replace folder next to vodka.exe. Extract the full vodka-win64.zip archive (including shader-replace) into one folder."
            },
        );
    };
    let audit = audit_shader_replace(&dir);
    if !audit.foreign_files.is_empty() {
        let n = audit.foreign_files.len();
        let detail = if audit.has_victory_marker {
            format!(
                "Found {n} foreign file(s) in shader-replace (Victory / ReVictory shader pack detected via .shader-pack-version). Foreign shader packs use a different layout and cause missing pipelines / a black 3D world."
            )
        } else if audit.foreign_dxil > 0 {
            format!(
                "Found {n} unrecognized file(s) in shader-replace ({} foreign .dxil). Mixing shader packs from other forks (Victory, LarpCity, etc.) causes missing pipelines and a black 3D world.",
                audit.foreign_dxil
            )
        } else {
            format!(
                "Found {n} unrecognized extra file(s) in shader-replace. Clean them so only VODKA's shipped shaders remain."
            )
        };
        let status = if audit.has_victory_marker || audit.foreign_dxil > 0 {
            Status::Bad
        } else {
            Status::Warn
        };
        return Check::new("shaders", title, status, detail).fix(
            "Remove foreign shaders",
            false,
            false,
        );
    }
    if audit.vodka_files == 0 && !audit.is_source_tree {
        return Check::new(
            "shaders",
            title,
            Status::Bad,
            if crate::platform::WRAPPED {
                "The shader-replace folder has no VODKA shader files. Restore shader-replace from the matching Linux archive."
            } else {
                "The shader-replace folder has no VODKA shader files. Extract shader-replace again from the complete release archive."
            },
        );
    }
    if config.paths.shader_replace.as_os_str().is_empty()
        && !audit.is_source_tree
        && !audit.missing.is_empty()
    {
        let missing = audit.missing.len();
        let names = audit.missing.into_iter().collect::<Vec<_>>().join(", ");
        // @HombaGay420 (#3806): identify the pack scanned for the selected runtime.
        return Check::new(
            "shaders",
            title,
            Status::Warn,
            format!(
                "Incomplete bundled shader pack ({missing} missing) in {}. This is the shader-replace folder next to the selected vodka.exe: \
                 restore it from the matching VODKA release, or select the vodka.exe of the new release in Settings → Launcher → Folders → VODKA core. Missing files: {names}",
                dir.display()
            ),
        );
    }
    Check::new(
        "shaders",
        title,
        Status::Ok,
        format!(
            "Clean ({} VODKA shader files, no foreign shader packs).",
            audit.vodka_files
        ),
    )
}

pub(crate) fn clean_shaders(config: &Config, root: &Path) -> Result<String> {
    let dir = resolve_shader_replace_dir(config, root)
        .context("Could not find the shader-replace folder to clean.")?;
    let audit = audit_shader_replace(&dir);
    let mut removed = 0usize;
    for file in &audit.foreign_files {
        fs::remove_file(file)
            .with_context(|| format!("Removing foreign shader file {}", file.display()))?;
        removed += 1;
    }
    if removed == 0 {
        Ok("shader-replace is already clean.".into())
    } else {
        Ok(format!(
            "Removed {removed} foreign file(s) from shader-replace. Run Prepare Shaders once if needed."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_folder_beside_the_core_counts_as_bundled() {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("vodka.exe");
        let bundled = temp.path().join("shader-replace");
        let other = temp.path().join("my-shaders");
        fs::create_dir(&bundled).unwrap();
        fs::create_dir(&other).unwrap();
        assert!(is_bundled_shader_dir(&exe, &bundled));
        // Written another way, it is still the same folder.
        assert!(is_bundled_shader_dir(&exe, &temp.path().join("my-shaders/../shader-replace")));
        assert!(!is_bundled_shader_dir(&exe, &other));
        assert!(!is_bundled_shader_dir(&exe, &temp.path().join("missing")));
        assert!(!is_bundled_shader_dir(Path::new(""), &bundled));
    }

    #[test]
    fn old_tile_table_follows_the_runtime() {
        // `(size, "digest"), // shader` in the same order on both sides. The
        // digests differ by design: BLAKE3 there, SHA-256 here.
        let rows = |source: &'static str, table: &str| -> Vec<(u64, &'static str)> {
            let table = source.split_once(table).unwrap().1.split_once("];").unwrap().0;
            let row = |line: &'static str| {
                let size = line.trim().strip_prefix('(')?.split_once(',')?.0;
                Some((size.replace('_', "").parse().ok()?, line.split_once("// ")?.1.trim()))
            };
            table.lines().filter_map(row).collect()
        };
        let runtime = rows(include_str!("../../../../crates/larp-gpu/src/shader_replace.rs"), "const LEGACY_TILE_DXIL");
        assert_eq!(runtime.len(), OLD_TILE_SHADERS.len());
        assert_eq!(rows(include_str!("shaders.rs"), "const OLD_TILE_SHADERS"), runtime);
        assert!(OLD_TILE_SHADERS.iter().zip(&runtime).all(|(old, row)| old.0 == row.0 && old.1.len() == 64));
    }

    #[test]
    fn old_tiles_are_found_under_every_name_the_game_loads_and_no_other() {
        // SHA-256 of "old tiles".
        let known: &KnownFiles = &[(9, "87bae65223c6f90903fd45a99d27a4d7243583efddd6dbc67401d208ef78d837")];
        let retired = SHIPPED_SHADERS
            .iter()
            .find(|name| name.ends_with(".compute.dxil") && RELEASE_SHADERS.binary_search(name).is_err())
            .unwrap();
        for (name, loaded) in [
            ("0123456789abcdef.compute.dxil", true),
            (SHADOW_OD, true),
            ("0123456789ABCDEF.COMPUTE.DXIL", false),
            ("0123456789abcdef.pixel.dxil", false),
            ("b8f3f7979d6bbc50.compute.dxil.bak", false),
            (*retired, false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let file = temp.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b"old tiles").unwrap();
            assert_eq!(has_old_tile_shaders(temp.path(), known), loaded, "{name}");
        }
    }

    #[test]
    fn an_old_custom_folder_offers_the_bundled_shaders_and_keeps_its_files() {
        // SHA-256 of "old tiles".
        let known: &KnownFiles = &[(9, "87bae65223c6f90903fd45a99d27a4d7243583efddd6dbc67401d208ef78d837")];
        let temp = tempfile::tempdir().unwrap();
        let bundled = temp.path().join("shader-replace");
        let old = temp.path().join("previous release/shader-replace");
        fs::create_dir_all(&bundled).unwrap();
        fs::create_dir_all(&old).unwrap();
        let name = "b8f3f7979d6bbc50.compute.dxil";
        fs::write(old.join(name), b"old tiles").unwrap();
        let find = |dir: &Path, complete: bool| old_custom_folder(dir, temp.path(), known, |_| complete);
        let check = find(&old, true).unwrap();
        assert_eq!((check.id, check.status), ("shader-folder", Status::Bad));
        assert_eq!(check.fix, Some("Use bundled shaders"));
        assert!(check.detail.contains(&old.display().to_string()), "{}", check.detail);
        assert_eq!(fs::read(old.join(name)).unwrap(), b"old tiles");

        // Without a complete bundled pack there is nothing to switch to. The
        // folder is still named, also when the bundled one is gone.
        for gone in [false, true] {
            if gone {
                fs::remove_dir_all(&bundled).unwrap();
            }
            let check = find(&old, false).unwrap();
            assert!(check.fix.is_none() && check.detail.contains("Extract the complete VODKA release"));
        }
        // Names alone do not make the pack of this release.
        fs::create_dir_all(bundled.join("nvidia-od")).unwrap();
        for name in RELEASE_SHADERS.iter().copied().chain([SHADOW_OD]) {
            fs::write(bundled.join(name), b"fixture").unwrap();
        }
        let error = ensure_bundled(&bundled).unwrap_err().to_string();
        assert!(error.contains("not complete"), "{error}");

        // Same size, other contents: a mod built for this release.
        fs::write(old.join(name), b"new tiles").unwrap();
        assert!(find(&old, true).is_none());
        // The bundled folder picked by hand is not a custom one.
        fs::write(bundled.join(name), b"old tiles").unwrap();
        assert!(find(&bundled, true).is_none());
    }

    #[test]
    fn no_reset_is_offered_while_the_variable_selects_the_folder() {
        // SHA-256 of "old tiles".
        let known: &KnownFiles = &[(9, "87bae65223c6f90903fd45a99d27a4d7243583efddd6dbc67401d208ef78d837")];
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("old");
        fs::create_dir_all(&old).unwrap();
        let find = |setting: &Path, variable: Option<&Path>| old_selected_folder(setting, variable.map(Path::to_owned), temp.path(), known);
        assert!(find(&old, Some(&old)).is_none(), "no old files");
        fs::write(old.join("b8f3f7979d6bbc50.compute.dxil"), b"old tiles").unwrap();
        // Blank, and as the Linux checks pass it on.
        for setting in [Path::new(""), old.as_path()] {
            let check = find(setting, Some(&old)).unwrap();
            assert!(check.fix.is_none() && check.detail.contains("Remove the variable"), "{}", check.detail);
        }
        // Both have to go when the setting names another folder.
        let both = find(&old, Some(&temp.path().join("other"))).unwrap();
        assert!(both.fix.is_none() && both.detail.contains("Clear the setting, remove the variable"), "{}", both.detail);
        assert!(find(Path::new(""), None).is_none());
        assert!(!find(&old, None).unwrap().detail.contains("variable"));
    }

    #[test]
    fn promoted_sidecars_are_required_and_survive_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("shader-replace");
        fs::create_dir(&dir).unwrap();
        let mut config = Config::default();
        config.paths.shader_replace.clear();
        for name in RELEASE_SHADERS {
            fs::write(dir.join(name), b"fixture").unwrap();
        }
        for ext in ["cbvs", "srvs", "tsrvs", "tuavs"] {
            let name = format!("2dc364df5d3278b8.compute.{ext}");
            assert!(release_shader_name(&name));
            assert!(!release_shader_name(&format!("{name}.bak")));
            let foreign = dir.join(format!("0123456789abcdef.compute.{ext}"));
            fs::write(&foreign, b"foreign").unwrap();
            assert_eq!(audit_shader_replace(&dir).foreign_files, [foreign]);
            clean_shaders(&config, temp.path()).unwrap();
            assert_eq!(check_shader_replace(&config, temp.path()).status, Status::Ok);
            fs::remove_file(dir.join(&name)).unwrap();
            let check = check_shader_replace(&config, temp.path());
            assert_eq!(check.status, Status::Warn);
            assert!(check.detail.contains("1 missing") && check.fix.is_none());
            assert!(check.detail.contains(name.as_str()));
            // #3799: name the scanned folder, which follows the selected vodka.exe.
            assert!(check.detail.contains(&dir.display().to_string()), "{}", check.detail);
            fs::write(dir.join(name), b"fixture").unwrap();
        }
    }

    #[test]
    fn bundled_warning_lists_missing_files_and_why_none_were_restored() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("shader-replace");
        fs::create_dir(&dir).unwrap();
        let mut config = Config::default();
        config.paths.shader_replace.clear();
        let stem = "2dc364df5d3278b8.compute.";
        fs::write(dir.join(format!("{stem}dxil")), b"fixture").unwrap();

        // No identifiable runtime and a partial pack: nothing is written.
        let check = crate::pcsetup::check_shader_replace(&config, temp.path());
        assert_eq!(check.status, Status::Warn);
        assert!(check.fix.is_none());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let missing: Vec<_> = RELEASE_SHADERS
            .iter()
            .copied()
            .filter(|name| !dir.join(name).is_file())
            .collect();
        assert!(missing.iter().any(|name| name.starts_with(stem)));
        let listed = format!("Missing files: {}.", missing.join(", "));
        assert!(check.detail.contains(&listed), "{}", check.detail);
        assert!(check.detail.contains("were not restored"), "{}", check.detail);
    }

    #[test]
    fn partial_bundled_shaders_are_reported_without_a_cleanup_action() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("shader-replace");
        fs::create_dir(&dir).unwrap();
        let mut config = Config::default();
        config.paths.shader_replace.clear();
        assert!(!RELEASE_SHADERS.is_empty());
        assert!(!RELEASE_SHADERS.contains(&"64ea0f3428db6a24.pixel.dxil"));
        assert!(SHIPPED_SHADERS.contains(&"6697dff15287e544.compute.dxil"));
        assert!(!RELEASE_SHADERS.contains(&"6697dff15287e544.compute.dxil"));
        for name in RELEASE_SHADERS {
            fs::write(dir.join(name), b"fixture").unwrap();
        }
        assert_eq!(
            check_shader_replace(&config, temp.path()).status,
            Status::Ok
        );
        for name in SHIPPED_SHADERS {
            fs::write(dir.join(name), b"fixture").unwrap();
        }
        assert_eq!(
            check_shader_replace(&config, temp.path()).status,
            Status::Ok
        );

        fs::remove_file(dir.join(RELEASE_SHADERS[0])).unwrap();
        let check = check_shader_replace(&config, temp.path());
        assert_eq!(check.status, Status::Warn);
        assert!(check.detail.contains("1 missing"));
        assert!(check.detail.contains(RELEASE_SHADERS[0]));
        assert!(check.fix.is_none());

        fs::write(
            dir.join(RELEASE_SHADERS[0].to_ascii_uppercase()),
            b"fixture",
        )
        .unwrap();
        let check = check_shader_replace(&config, temp.path());
        assert_eq!(check.status, Status::Warn);
        assert!(check.detail.contains("1 missing"));
        assert!(check.detail.contains(RELEASE_SHADERS[0]));
        assert!(check.fix.is_none());
    }

    #[test]
    fn retired_shaders_survive_cleanup_without_covering_missing_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("shader-replace");
        fs::create_dir(&dir).unwrap();
        let mut config = Config::default();
        config.paths.shader_replace.clear();
        let missing = RELEASE_SHADERS[0];
        for name in &RELEASE_SHADERS[1..] {
            fs::write(dir.join(name), b"fixture").unwrap();
        }
        // This retired mesh no longer has a source in shaders/replace.
        let retired = ["dxil", "views", "interface", "cbvs", "srvs", "tsrvs", "tuavs"]
            .map(|ext| dir.join(format!("adc5c689b0552cc2.mesh.{ext}")));
        for file in &retired {
            let name = file.file_name().unwrap().to_str().unwrap();
            assert!(!RELEASE_SHADERS.contains(&name));
            fs::write(file, b"old").unwrap();
        }
        let foreign = [
            dir.join("0123456789abcdef.mesh.cbvs"),
            dir.join("adc5c689b0552cc2.pixel.dxil"),
            dir.join("adc5c689b0552cc2.vertex.tuavs"),
        ];
        for file in &foreign {
            fs::write(file, b"foreign").unwrap();
        }
        let unrelated = dir.join("adc5c689b0552cc2.mesh.dxil.bak");
        fs::write(&unrelated, b"keep").unwrap();
        let audit = audit_shader_replace(&dir);
        assert_eq!(audit.foreign_files, foreign);
        assert_eq!(audit.foreign_dxil, 1);
        assert_eq!(audit.vodka_files, RELEASE_SHADERS.len() - 1);

        clean_shaders(&config, temp.path()).unwrap();
        assert!(foreign.iter().all(|file| !file.exists()));
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
        for file in retired {
            assert_eq!(fs::read(file).unwrap(), b"old");
        }
        let check = check_shader_replace(&config, temp.path());
        assert_eq!(check.status, Status::Warn);
        assert!(check.detail.contains("1 missing") && check.detail.contains(missing));
        assert!(check.fix.is_none());
    }

    #[test]
    fn a_retired_shader_alone_does_not_make_a_custom_pack_usable() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("custom");
        fs::create_dir(&dir).unwrap();
        let mut config = Config::default();
        config.paths.shader_replace = dir.clone();
        let retired = dir.join("adc5c689b0552cc2.mesh.dxil");
        fs::write(&retired, b"old").unwrap();

        let check = check_shader_replace(&config, temp.path());
        assert_eq!(check.status, Status::Bad);
        assert!(check.fix.is_none());
        clean_shaders(&config, temp.path()).unwrap();
        assert_eq!(fs::read(retired).unwrap(), b"old");

        let active = RELEASE_SHADERS
            .iter()
            .find(|name| name.ends_with(".dxil"))
            .unwrap();
        fs::write(dir.join(active), b"fixture").unwrap();
        assert_eq!(
            check_shader_replace(&config, temp.path()).status,
            Status::Ok
        );
        assert_eq!(audit_shader_replace(&dir).vodka_files, 1);
    }

    #[test]
    fn shader_replace_audit_flags_and_removes_foreign_packs() {
        assert!(
            !RELEASE_SHADERS.is_empty(),
            "build.rs should populate RELEASE_SHADERS"
        );
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("shader-replace");
        fs::create_dir_all(&dir).unwrap();
        let shipped = RELEASE_SHADERS[0];
        fs::write(dir.join(shipped), b"vodka").unwrap();
        let unrelated = [
            "vodka.exe",
            "launcher-config.json",
            "readme.txt",
            "custom.dxil",
            "user.views",
            "my.interface",
            "a53a7977fe762268.compute.dxil.bak",
        ];
        for other in unrelated {
            fs::write(dir.join(other), b"keep").unwrap();
        }

        let mut cfg = Config::default();
        cfg.paths.shader_replace = dir.clone();
        let clean = check_shader_replace(&cfg, temp.path());
        assert_eq!(clean.status, Status::Ok);
        assert!(clean.fix.is_none());

        fs::write(dir.join(".shader-pack-version"), b"1").unwrap();
        fs::write(dir.join("a53a7977fe762268.compute.dxil"), b"foreign").unwrap();
        let dirty = check_shader_replace(&cfg, temp.path());
        assert_eq!(dirty.status, Status::Bad);
        assert_eq!(dirty.fix, Some("Remove foreign shaders"));
        assert!(dirty.detail.contains("Victory"), "{}", dirty.detail);

        #[cfg(windows)]
        let msg = apply("shaders", &cfg, temp.path()).unwrap();
        #[cfg(target_os = "linux")]
        let msg = clean_shaders(&cfg, temp.path()).unwrap();
        assert!(msg.contains("Removed 2"), "{msg}");
        assert!(
            dir.join(shipped).is_file(),
            "VODKA's shipped file must remain"
        );
        assert!(!dir.join(".shader-pack-version").exists());
        assert!(!dir.join("a53a7977fe762268.compute.dxil").exists());
        for other in unrelated {
            assert!(dir.join(other).is_file(), "{other} must remain");
        }

        let after = check_shader_replace(&cfg, temp.path());
        assert_eq!(after.status, Status::Ok);
    }
}
