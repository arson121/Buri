//! Auto-export in-game phone photos (`GA4*` ASAV containers in title storage)
//! to `%USERPROFILE%\Pictures\VodkaPhotos` as `.jpg` files.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const POLL_INTERVAL: Duration = Duration::from_millis(1500);
const HEADER_SCAN_LIMIT: usize = 4096;

/// Default output directory: `%USERPROFILE%\Pictures\VodkaPhotos`.
pub fn default_output_dir() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE")?;
    Some(PathBuf::from(profile).join("Pictures").join("VodkaPhotos"))
}

/// Returns `true` for full-resolution phone photo filenames (`GA4*`),
/// skipping square thumbnails (`GA8*`) and unrelated storage files.
fn is_photo_filename(name: &str) -> bool {
    name.starts_with("GA4")
}

/// Extracts the embedded JPEG (`FF D8 FF` .. `FF D9`) from an `ASAV` phone
/// photo container, returning `None` if the file is incomplete or not a photo.
pub fn extract_jpeg(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 16 || &bytes[..4] != b"ASAV" {
        return None;
    }
    let scan_end = bytes.len().saturating_sub(3).min(HEADER_SCAN_LIMIT);
    let start = (0..scan_end).find(|&i| bytes[i] == 0xFF && bytes[i + 1] == 0xD8 && bytes[i + 2] == 0xFF)?;
    let end = (start + 2..bytes.len() - 1)
        .rev()
        .find(|&i| bytes[i] == 0xFF && bytes[i + 1] == 0xD9)?
        + 2;
    (end > start + 16).then(|| &bytes[start..end])
}

/// Scans `storage_dir` once and exports any new or updated `GA4*` photos into
/// `output_dir`. Returns the number of newly exported JPEGs.
pub fn sync_once(
    storage_dir: &Path,
    output_dir: &Path,
    seen: &mut HashMap<String, (u64, Option<SystemTime>)>,
) -> usize {
    let Ok(entries) = fs::read_dir(storage_dir) else {
        return 0;
    };
    let mut exported = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_photo_filename(name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() < 1024 {
            continue;
        }
        let sig = (meta.len(), meta.modified().ok());
        let out_path = output_dir.join(format!("{name}.jpg"));
        if seen.get(name) == Some(&sig) {
            continue;
        }
        // If already exported on disk from a previous session and unchanged,
        // record it as seen without rewriting.
        if !seen.contains_key(name) && out_path.is_file() {
            seen.insert(name.to_owned(), sig);
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Some(jpeg) = extract_jpeg(&bytes) else {
            continue;
        };
        if fs::create_dir_all(output_dir).is_err() {
            continue;
        }
        let tmp_path = output_dir.join(format!(".{name}.jpg.tmp"));
        if fs::write(&tmp_path, jpeg).is_ok() && fs::rename(&tmp_path, &out_path).is_ok() {
            seen.insert(name.to_owned(), sig);
            exported += 1;
            tracing::info!(
                photo = name,
                bytes = jpeg.len(),
                out = %out_path.display(),
                "photos: exported in-game phone photo"
            );
        } else {
            let _ = fs::remove_file(&tmp_path);
        }
    }
    exported
}

/// Spawns a lightweight background thread that watches `storage_dir` and
/// auto-exports new phone photos to `%USERPROFILE%\Pictures\VodkaPhotos`.
pub fn start(storage_dir: PathBuf) {
    let Some(output_dir) = default_output_dir() else {
        tracing::warn!("photos: USERPROFILE unset; auto-export disabled");
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("vodka-photos".into())
        .spawn(move || {
            let mut seen = HashMap::new();
            sync_once(&storage_dir, &output_dir, &mut seen);
            loop {
                std::thread::sleep(POLL_INTERVAL);
                sync_once(&storage_dir, &output_dir, &mut seen);
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "photos: failed to spawn auto-export thread");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_asav_photo(payload_len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; 396 + payload_len + 64];
        buf[..4].copy_from_slice(b"ASAV");
        buf[396..399].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
        let end = 396 + payload_len - 2;
        buf[end..end + 2].copy_from_slice(&[0xFF, 0xD9]);
        buf
    }

    #[test]
    fn extracts_jpeg_from_asav_and_ignores_thumbnails_or_garbage() {
        let photo = fake_asav_photo(1024);
        let jpg = extract_jpeg(&photo).expect("valid jpeg");
        assert_eq!(jpg.len(), 1024);
        assert_eq!(&jpg[..3], &[0xFF, 0xD8, 0xFF]);
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);

        assert!(extract_jpeg(b"NOT_ASAV\xFF\xD8\xFF\x00\xFF\xD9").is_none());
        assert!(is_photo_filename("GA411_1121544261"));
        assert!(is_photo_filename("GA412_150214949"));
        assert!(!is_photo_filename("GA811_1121544261"));
        assert!(!is_photo_filename("settings.xml"));
    }

    #[test]
    fn sync_once_exports_only_ga4_photos_and_deduplicates() {
        let base = std::env::temp_dir().join(format!("vodka-photos-test-{}", std::process::id()));
        let src = base.join("storage");
        let dst = base.join("VodkaPhotos");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&src).unwrap();

        fs::write(src.join("GA411_12345"), fake_asav_photo(1024)).unwrap();
        fs::write(src.join("GA811_12345"), fake_asav_photo(1024)).unwrap();
        fs::write(src.join("settings.xml"), b"<xml/>").unwrap();

        let mut seen = HashMap::new();
        assert_eq!(sync_once(&src, &dst, &mut seen), 1);
        assert!(dst.join("GA411_12345.jpg").is_file());
        assert!(!dst.join("GA811_12345.jpg").is_file());
        // Second pass does not re-export unchanged files.
        assert_eq!(sync_once(&src, &dst, &mut seen), 0);

        let _ = fs::remove_dir_all(&base);
    }
}
