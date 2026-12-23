//! How much NVIDIA's driver keeps of finished shaders for the game: an
//! estimate, and read only. Other programs' files are in the same folder,
//! under names that do not tell whose they are. The game lists the files it
//! had mapped (`crates/larp-gpu`'s `drivercache.rs`), which shows that it used
//! them, not that no one else does. So nothing here opens or deletes one.

use crate::pcsetup::{Check, Facts, Status};
use std::{
    collections::BTreeMap,
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// The game's list, in the shader cache folder: a creation time and a name
/// each line.
const LIST: &str = "pipelines/driver-cache-files.txt";
const TITLE: &str = "NVIDIA shader cache for VODKA";

fn folder() -> Option<PathBuf> {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    local.is_absolute().then(|| local.join("NVIDIA").join("DXCache"))
}

/// The listed files still in `dir`, with their sizes. A file made since the
/// game listed its name can be another program's and is left out, as is any
/// line that is not a plain name.
fn listed(dir: &Path, list: &str) -> BTreeMap<PathBuf, u64> {
    list.lines()
        .filter_map(|line| {
            let (made, name) = line.split_once(' ')?;
            let stem = name.strip_suffix(".nvph")?;
            if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let path = dir.join(name);
            let file = fs::symlink_metadata(&path).ok()?;
            (file.is_file() && made.parse::<u64>().ok() == Some(file.creation_time())).then(|| (path, file.len()))
        })
        .collect()
}

/// In GB, rounded up so that a small file is not shown as nothing.
fn gb(bytes: u64) -> String {
    format!("{:.1}", (bytes as f64 / (1u64 << 30) as f64 * 10.0).ceil() / 10.0)
}

pub(crate) fn check(facts: &Facts, cache_dir: &Path) -> Option<Check> {
    if facts.vendor != 0x10de {
        return None;
    }
    let list = fs::read_to_string(cache_dir.join(LIST)).ok();
    Some(row(list.zip(folder()).map(|(list, dir)| listed(&dir, &list).values().sum())))
}

fn row(bytes: Option<u64>) -> Check {
    let new = |status, detail: String| Check::new("drivercache", TITLE, status, detail);
    match bytes {
        None => new(Status::Info, "No estimate yet.".into()),
        // Not the same as an empty cache: the list can be older than a driver
        // update, or a file's data can be out of reach.
        Some(0) => new(Status::Info, "No matching files observed.".into()),
        // NVIDIA's own steps (its support answer 5735). There is none for the
        // files of one game.
        Some(bytes) => new(
            Status::Info,
            format!(
                "About {} GB, estimated from the files the driver opened for VODKA. A very large cache makes starting the game slower. To clear the cache of all games, set Shader Cache Size to Off in the NVIDIA app under Graphics, restart Windows and follow NVIDIA's guide \"Deleting NVIDIA Shader Cache files\".",
                gb(bytes)
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(dir: &Path, name: &str) -> String {
        format!("{} {name}\n", fs::metadata(dir.join(name)).unwrap().creation_time())
    }

    #[test]
    fn only_listed_files_are_counted() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("DXCache");
        fs::create_dir(&dir).unwrap();
        for name in ["0a1b.nvph", "0a1c.nvph", "0a1d.nvph", "list.txt"] {
            fs::write(dir.join(name), [0; 3000]).unwrap();
        }
        fs::write(temp.path().join("out.nvph"), "keep").unwrap();
        let mut list = line(&dir, "0a1b.nvph") + &line(&dir, "0a1b.nvph");
        // Made again since by whoever, not a cache file, outside, gone.
        list += "1 0a1d.nvph\n";
        list += &line(&dir, "list.txt");
        list += &format!("{} ../out.nvph\n", fs::metadata(temp.path().join("out.nvph")).unwrap().creation_time());
        list += "5 0a1e.nvph\n5\n\n .nvph\n";
        assert_eq!(listed(&dir, &list).into_iter().collect::<Vec<_>>(), [(dir.join("0a1b.nvph"), 3000)]);
    }

    #[test]
    fn the_row_is_an_estimate_with_nothing_to_apply() {
        for bytes in [None, Some(0), Some(1), Some(17 << 30)] {
            let row = row(bytes);
            assert_eq!((row.status, row.fix.is_none(), row.admin, row.reboot), (Status::Info, true, false, false));
        }
        assert_eq!(row(None).detail, "No estimate yet.");
        assert_eq!(row(Some(0)).detail, "No matching files observed.");
        assert!(row(Some(17 << 30)).detail.starts_with("About 17.0 GB, estimated"));
        assert!(row(Some(300 << 20)).detail.starts_with("About 0.3 GB, estimated"));
        let other = Facts { vendor: 0x1002, ..Facts::default() };
        assert!(check(&other, Path::new("")).is_none());
    }
}
