//! Safe file and folder recovery writer.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::io::RawReader;
use crate::ntfs::DataSource;
use crate::{DeletedFile, RescueError, Result};

/// Progress update emitted during recovery.
#[derive(Debug, Clone)]
pub struct RecoveryProgress {
    pub current_index: usize,
    pub total_items: usize,
    pub current_name: String,
    pub bytes_written: u64,
}

/// Summary returned after a recovery batch finishes.
#[derive(Debug, Clone, Default)]
pub struct RecoverySummary {
    pub recovered_files: usize,
    pub recovered_dirs: usize,
    pub failed_items: Vec<(String, String)>,
    pub total_bytes_written: u64,
    pub cancelled: bool,
}

/// Returns `true` if `dest_dir` is located on the same drive letter as `source_drive`.
pub fn is_same_drive(source_drive: Option<char>, dest_dir: &Path) -> bool {
    if let Some(src_letter) = source_drive {
        if let Some(dest_letter) = extract_drive_letter(dest_dir) {
            return dest_letter.eq_ignore_ascii_case(&src_letter);
        }
    }
    false
}

/// Ensures the destination folder is non-empty and, unless `allow_same_drive` is `true`,
/// is not on the same drive being scanned.
pub fn validate_output_dir(
    source_drive: Option<char>,
    dest_dir: &Path,
    allow_same_drive: bool,
) -> Result<()> {
    if dest_dir.as_os_str().is_empty() {
        return Err(RescueError::InvalidDestination(
            "Please select an output folder.".into(),
        ));
    }

    if !allow_same_drive && is_same_drive(source_drive, dest_dir) {
        let src_letter = source_drive.unwrap_or('?');
        return Err(RescueError::InvalidDestination(format!(
            "Output folder is on the same drive ({}:\\). Writing there can overwrite the deleted data you are trying to rescue.",
            src_letter.to_ascii_uppercase()
        )));
    }

    Ok(())
}

fn extract_drive_letter(path: &Path) -> Option<char> {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(bytes[0] as char)
    } else {
        None
    }
}

/// Recovers the selected deleted files/folders into `dest_dir`.
///
/// Low-level writer for callers that already guarantee that `items` came from
/// `reader`. Use [ScanSession::recover](crate::ScanSession::recover) for images
/// and live volumes to verify the source before writing.
pub fn recover_items<F>(
    reader: &dyn RawReader,
    items: &[&DeletedFile],
    dest_dir: &Path,
    preserve_structure: bool,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<RecoverySummary>
where
    F: FnMut(RecoveryProgress),
{
    fs::create_dir_all(dest_dir)?;

    let mut summary = RecoverySummary::default();
    let total_items = items.len();

    for (idx, item) in items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        on_progress(RecoveryProgress {
            current_index: idx + 1,
            total_items,
            current_name: item.name.clone(),
            bytes_written: summary.total_bytes_written,
        });

        if let Err(error) = item.data.validate_export(reader.total_size()) {
            summary.failed_items.push((item.path.clone(), error.to_string()));
            continue;
        }

        let target_path = if preserve_structure {
            let rel = sanitize_relative_path(&item.path, &item.name);
            dest_dir.join(rel)
        } else {
            dest_dir.join(sanitize_component(&item.name))
        };

        if item.is_dir {
            match fs::create_dir_all(&target_path) {
                Ok(()) => summary.recovered_dirs += 1,
                Err(e) => summary.failed_items.push((item.path.clone(), e.to_string())),
            }
            continue;
        }

        if let Some(parent) = target_path.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                summary.failed_items.push((item.path.clone(), e.to_string()));
                continue;
            }
        }

        let unique_path = make_unique_path(&target_path);
        match write_recovered_file(reader, item, &unique_path) {
            Ok(written) => {
                summary.recovered_files += 1;
                summary.total_bytes_written += written;
            }
            Err(e) => {
                summary.failed_items.push((item.path.clone(), e.to_string()));
            }
        }
    }

    Ok(summary)
}

fn write_recovered_file(reader: &dyn RawReader, item: &DeletedFile, dest: &Path) -> Result<u64> {
    match &item.data {
        DataSource::Empty => {
            File::create(dest)?;
            Ok(0)
        }
        DataSource::Resident(bytes) => {
            File::create(dest)?.write_all(bytes)?;
            Ok(bytes.len() as u64)
        }
        DataSource::NonResident(map) => {
            const CHUNK_SIZE: usize = 1024 * 1024;
            let mut out_file = File::create(dest)?;
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut offset = 0;
            let size = map.logical_size();
            while offset < size {
                let to_read = (size - offset).min(CHUNK_SIZE as u64) as usize;
                map.read_exact_at(reader, offset, &mut buf[..to_read])?;
                out_file.write_all(&buf[..to_read])?;
                offset += to_read as u64;
            }
            Ok(size)
        }
        DataSource::Unsupported { reason, .. } => Err(RescueError::UnsupportedStream(*reason)),
    }
}

fn sanitize_relative_path(full_path: &str, fallback_name: &str) -> PathBuf {
    let mut rel = PathBuf::new();
    // Strip drive prefix like `C:\` if present.
    let without_drive = if full_path.len() >= 2 && full_path.as_bytes()[1] == b':' {
        &full_path[2..]
    } else {
        full_path
    };

    for comp in Path::new(without_drive).components() {
        if let Component::Normal(os_str) = comp {
            let clean = sanitize_component(&os_str.to_string_lossy());
            if !clean.is_empty() && clean != "." && clean != ".." {
                rel.push(clean);
            }
        }
    }

    if rel.as_os_str().is_empty() {
        rel.push(sanitize_component(fallback_name));
    }
    rel
}

fn sanitize_component(name: &str) -> String {
    let mut cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    cleaned = cleaned.trim_end_matches([' ', '.']).to_string();
    if cleaned.is_empty() {
        "recovered_item".to_string()
    } else {
        cleaned
    }
}

fn make_unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for counter in 1..=9999 {
        let candidate = parent.join(format!("{stem} ({counter}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}
