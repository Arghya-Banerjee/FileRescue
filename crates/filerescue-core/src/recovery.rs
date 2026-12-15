//! Plans recovery outputs and writes them under a pinned Windows destination.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_HASH_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE,
};

use crate::destination::{
    create_directory, is_device_name, occupied, Destination, StagedFile, MAX_PATH_UNITS,
    STAGE_PREFIX,
};
use crate::io::{volume_device, volume_guid, RawReader};
use crate::ntfs::{mapped_clusters, DataSource};
use crate::{check_cancel, DeletedFile, RescueError, Result};

/// Cumulative progress emitted at item boundaries and after successful staged chunks.
#[derive(Debug, Clone, Default)]
pub struct RecoveryProgress {
    pub current_index: usize,
    pub total_items: usize,
    pub current_name: String,
    /// Items that reached a complete, partial, failed or skipped result.
    pub items_finished: usize,
    pub current_size: u64,
    pub current_bytes_written: u64,
    /// Logical bytes in fully obtained chunks, including declared zero ranges.
    pub bytes_handled: u64,
    /// Bytes accepted by staging writes, including stages later discarded.
    pub bytes_written: u64,
    /// Bytes published under complete or explicit partial names.
    pub bytes_committed: u64,
}

/// Summary returned after a recovery batch finishes.
#[derive(Debug, Clone, Default)]
pub struct RecoverySummary {
    pub recovered_files: usize,
    pub recovered_dirs: usize,
    /// Legacy error list for failed and unsupported items. Use `outcomes` for individual statuses.
    pub failed_items: Vec<(String, String)>,
    /// Original item path and the relative output path for successful renames.
    pub renamed_items: Vec<(String, PathBuf)>,
    /// Bytes published as complete files.
    pub total_bytes_written: u64,
    pub bytes_handled: u64,
    pub bytes_written: u64,
    pub bytes_committed: u64,
    pub cancelled: bool,
    /// One result per planned item, in plan order.
    pub outcomes: Vec<RecoveryOutcome>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecoveryMode {
    #[default]
    CompleteOnly,
    /// Keep the contiguous, fully transferred prefix after a source read error.
    SalvageReadablePrefix,
}

#[derive(Debug, Clone)]
pub struct RecoveryOutcome {
    pub item_id: u64,
    pub source_path: String,
    pub status: RecoveryStatus,
}

/// Outcome of one planned item. Published paths are relative to the destination root.
#[derive(Debug, Clone)]
pub enum RecoveryStatus {
    Complete { path: PathBuf, bytes: u64, sha256: Option<[u8; 32]> },
    Partial { path: PathBuf, bytes: u64, reason: String, sha256: [u8; 32] },
    Failed { reason: String },
    Skipped { reason: String },
    Cancelled,
}

/// Result of comparing a complete file's digest with an independently known original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentVerification {
    Match,
    Mismatch,
    Unavailable,
}

impl RecoveryStatus {
    pub fn verify_original_sha256(&self, expected: &[u8; 32]) -> ContentVerification {
        match self {
            Self::Complete { sha256: Some(actual), .. } if actual == expected => ContentVerification::Match,
            Self::Complete { sha256: Some(_), .. } => ContentVerification::Mismatch,
            _ => ContentVerification::Unavailable,
        }
    }
}

const PARTIAL_PREFIX: &str = ".filerescue-partial-";
const PARTIAL_SUFFIX: &str = ".partial";

/// Check whether an output resolves to the given live volume. For a decisive
/// result that reports resolution errors, use [`validate_output_dir`].
pub fn is_same_drive(source_drive: Option<char>, dest_dir: &Path) -> bool {
    same_volume(source_drive, dest_dir).unwrap_or(false)
}

const SAME_VOLUME: &str = "The output is on the scanned volume. This recovery plan requires explicit approval.";

/// Preview the live-volume policy. Recovery always checks its own pinned plan.
pub fn validate_output_dir(
    source_drive: Option<char>, dest_dir: &Path, allow_same_drive: bool,
) -> Result<()> {
    if same_volume(source_drive, dest_dir)? && !allow_same_drive {
        return Err(RescueError::InvalidDestination(SAME_VOLUME.into()));
    }
    Ok(())
}

fn same_volume(source_drive: Option<char>, dest_dir: &Path) -> Result<bool> {
    let destination = Destination::open(dest_dir)?;
    match source_drive {
        Some(letter) => Ok(volume_device(&volume_guid(letter)?)?.eq_ignore_ascii_case(&destination.device)),
        None => Ok(false),
    }
}

/// Recover items from a reader. Exports from a live volume to itself require a
/// [session plan](crate::ScanSession::plan_recovery) and explicit approval.
pub fn recover_items<F>(
    reader: &dyn RawReader,
    items: &[&DeletedFile],
    dest_dir: &Path,
    preserve_structure: bool,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<RecoverySummary>
where
    F: FnMut(RecoveryProgress),
{
    recover_items_with_mode(reader, items, dest_dir, preserve_structure, RecoveryMode::CompleteOnly,
        cancel, on_progress)
}

/// Recover items with an explicit output policy. Same-volume approval still requires a session plan.
pub fn recover_items_with_mode(
    reader: &dyn RawReader,
    items: &[&DeletedFile],
    dest_dir: &Path,
    preserve_structure: bool,
    mode: RecoveryMode,
    cancel: &AtomicBool,
    on_progress: impl FnMut(RecoveryProgress),
) -> Result<RecoverySummary> {
    let plan = OutputPlan::new(reader, items.iter().copied().enumerate(), dest_dir,
        preserve_structure, mode)?;
    plan.recover(reader, |index| items[index], false, cancel, on_progress)
}

pub(crate) struct OutputPlan {
    destination: Destination,
    same_volume: bool,
    bytes: u64,
    dirs: Vec<PlannedName>,
    entries: Vec<Entry>,
}

impl OutputPlan {
    pub fn new<'a>(
        reader: &dyn RawReader,
        items: impl Iterator<Item = (usize, &'a DeletedFile)>,
        dest_dir: &Path,
        preserve_structure: bool,
        mode: RecoveryMode,
    ) -> Result<Self> {
        let destination = Destination::open(dest_dir)?;
        let same_volume = reader.live_volume_device()
            .is_some_and(|source| source.eq_ignore_ascii_case(&destination.device));
        let mut planner = NamePlanner {
            destination: &destination,
            used: HashSet::new(),
            original_dirs: HashMap::new(),
            dirs: Vec::new(),
        };
        let mut entries = Vec::new();
        let mut bytes = 0u64;

        for (index, item) in items {
            let output = item.data.validate_export(reader.total_size()).and_then(|()| {
                check_scan_allocation(reader, item)?;
                let size = if item.is_dir { 0 } else { item.data.logical_size() };
                if size > destination.max_file_size {
                    return Err(RescueError::InvalidDestination(
                        "The file exceeds the output filesystem's maximum file size.".into(),
                    ));
                }
                let total = bytes.checked_add(size).ok_or_else(|| {
                    RescueError::InvalidDestination("The recovery size exceeds the supported limit.".into())
                })?;
                let (output, renamed) = planner.plan(item, preserve_structure, mode)?;
                bytes = total;
                Ok((output, renamed))
            });
            entries.push(Entry { index, output });
        }

        if bytes != 0 {
            destination.check_space(bytes)?;
        }
        let dirs = planner.dirs;
        Ok(Self { destination, same_volume, bytes, dirs, entries })
    }

    pub fn requires_confirmation(&self) -> bool {
        self.same_volume
    }

    pub fn destination(&self) -> &Path {
        &self.destination.path
    }

    pub fn planned_bytes(&self) -> u64 {
        self.bytes
    }

    pub fn recover<'a>(
        mut self,
        reader: &dyn RawReader,
        item_at: impl Fn(usize) -> &'a DeletedFile,
        allow_same_volume: bool,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(RecoveryProgress),
    ) -> Result<RecoverySummary> {
        if self.same_volume && !allow_same_volume {
            return Err(RescueError::InvalidDestination(SAME_VOLUME.into()));
        }
        if self.bytes != 0 && !cancel.load(Ordering::Relaxed) {
            self.destination.check_space(self.bytes)?;
        }

        let mut summary = RecoverySummary::default();
        let mut opened = HashMap::new();
        let mut progress = RecoveryProgress { total_items: self.entries.len(), ..RecoveryProgress::default() };
        for (index, entry) in self.entries.into_iter().enumerate() {
            let item = item_at(entry.index);
            let started = !summary.cancelled && check_cancel(cancel).is_ok();
            if started {
                progress.current_index = index + 1;
                progress.current_name.clone_from(&item.name);
                progress.current_size = if item.is_dir { 0 } else { item.data.logical_size() };
                progress.current_bytes_written = 0;
                on_progress(progress.clone());
            }

            let status = if !started || check_cancel(cancel).is_err() {
                RecoveryStatus::Cancelled
            } else {
                let output = entry.output.and_then(|(output, renamed)| {
                    if let Output::File { .. } = &output {
                        refresh_live_allocation(reader, item, cancel)?;
                    }
                    check_cancel(cancel)?;
                    Ok((output, renamed))
                });
                if output.is_ok() && self.destination.existing_root().is_none() {
                    self.destination.create_missing()?;
                }
                let result = output.and_then(|(output, renamed)| {
                    let root = self.destination.root();
                    let status = match output {
                        Output::Directory(id) => {
                            ensure_parent(root, &self.dirs, &mut opened, Some(id))?;
                            summary.recovered_dirs += 1;
                            RecoveryStatus::Complete { path: relative_path(&self.dirs, &self.dirs[id]), bytes: 0, sha256: None }
                        }
                        Output::File { complete, partial } => {
                            let parent = ensure_parent(root, &self.dirs, &mut opened, complete.parent)?;
                            let status = stage_and_publish(parent, &self.dirs, &complete, partial.as_ref(), cancel,
                                |out, hash| write_recovered_file(reader, item, out, hash, cancel, &mut progress, &mut on_progress))?;
                            if let RecoveryStatus::Complete { bytes, .. } = &status {
                                summary.recovered_files += 1;
                                summary.total_bytes_written += *bytes;
                            }
                            status
                        }
                    };
                    if let (RecoveryStatus::Complete { .. }, Some(relative)) = (&status, renamed) {
                        summary.renamed_items.push((item.path.clone(), relative));
                    }
                    Ok(status)
                });
                match result {
                    Ok(status) => status,
                    Err(RescueError::Cancelled) => RecoveryStatus::Cancelled,
                    Err(error @ (RescueError::UnsupportedStream(_) | RescueError::AllocationBlocked(_))) => RecoveryStatus::Skipped {
                        reason: error.to_string(),
                    },
                    Err(error) => RecoveryStatus::Failed { reason: error.to_string() },
                }
            };
            match &status {
                RecoveryStatus::Complete { bytes, .. } | RecoveryStatus::Partial { bytes, .. } => {
                    progress.bytes_committed += *bytes;
                }
                RecoveryStatus::Failed { reason } | RecoveryStatus::Skipped { reason } => {
                    summary.failed_items.push((item.path.clone(), reason.clone()));
                }
                RecoveryStatus::Cancelled => summary.cancelled = true,
            }
            summary.outcomes.push(RecoveryOutcome { item_id: item.id, source_path: item.path.clone(), status });
            if started {
                if !summary.cancelled {
                    progress.items_finished += 1;
                }
                on_progress(progress.clone());
            }
        }
        summary.bytes_handled = progress.bytes_handled;
        summary.bytes_written = progress.bytes_written;
        summary.bytes_committed = progress.bytes_committed;
        Ok(summary)
    }
}

fn check_scan_allocation(reader: &dyn RawReader, item: &DeletedFile) -> Result<()> {
    for range in &item.allocation.mapped_ranges {
        if range.clusters.reused != 0 {
            return Err(RescueError::AllocationBlocked(format!(
                "the scan found {} allocated clusters in stream bytes {:?}", range.clusters.reused, range.logical
            )));
        }
    }
    if reader.live_volume_device().is_none() {
        if let Some(range) = item.allocation.mapped_ranges.iter().find(|range| range.clusters.unknown != 0) {
            return Err(RescueError::AllocationBlocked(format!(
                "the image bitmap did not cover {} mapped clusters in stream bytes {:?}", range.clusters.unknown, range.logical
            )));
        }
    }
    Ok(())
}

fn refresh_live_allocation(reader: &dyn RawReader, item: &DeletedFile, cancel: &AtomicBool) -> Result<()> {
    if reader.live_volume_device().is_none() {
        return Ok(());
    }
    let DataSource::NonResident(map) = &item.data else { return Ok(()) };
    for extent in map.extents() {
        let Some(range) = mapped_clusters(extent, item.cluster_size) else { continue };
        check_cancel(cancel)?;
        let observed = reader.live_allocation(range.clone(), cancel).map_err(|error| match error {
            RescueError::Cancelled => error,
            _ => RescueError::AllocationBlocked(format!("live bitmap query for LCN {range:?} failed ({error})")),
        })?;
        if observed.free != range.end - range.start || observed.reused != 0 || observed.unknown != 0 {
            return Err(RescueError::AllocationBlocked(format!(
                "live LCN {range:?} contains {} allocated and {} unknown clusters for stream bytes {:?}",
                observed.reused, observed.unknown, extent.logical,
            )));
        }
    }
    Ok(())
}

struct Entry {
    index: usize,
    output: Result<(Output, Option<PathBuf>)>,
}

#[derive(Clone)]
struct PlannedName {
    parent: Option<usize>,
    name: String,
    path_units: usize,
}

enum Output {
    Directory(usize),
    File { complete: PlannedName, partial: Option<PlannedName> },
}

struct NamePlanner<'a> {
    destination: &'a Destination,
    used: HashSet<(Option<usize>, String)>,
    original_dirs: HashMap<Vec<String>, usize>,
    dirs: Vec<PlannedName>,
}

impl NamePlanner<'_> {
    fn plan(&mut self, item: &DeletedFile, preserve: bool, mode: RecoveryMode) -> Result<(Output, Option<PathBuf>)> {
        let parts = output_components(item, preserve);
        let (leaf, parents) = parts.split_last().unwrap();
        let mut parent = None;
        for end in 1..=parents.len() {
            parent = Some(self.dir_for(&parents[..end], parent, &parents[end - 1])?);
        }

        let output = if item.is_dir {
            let id = if preserve {
                self.dir_for(&parts, parent, leaf)?
            } else {
                self.add_dir(parent, leaf)?
            };
            Output::Directory(id)
        } else {
            let complete = self.reserve(parent, leaf, false)?;
            let partial = (mode == RecoveryMode::SalvageReadablePrefix
                && matches!(&item.data, DataSource::NonResident(_)))
                .then(|| self.reserve(parent, leaf, true)).transpose()?;
            Output::File { complete, partial }
        };
        let name = match &output {
            Output::Directory(id) => &self.dirs[*id],
            Output::File { complete, .. } => complete,
        };
        let renamed = (name.name != *leaf || self.has_renamed_parent(name.parent, parents))
            .then(|| relative_path(&self.dirs, name));
        Ok((output, renamed))
    }

    fn dir_for(&mut self, parts: &[String], parent: Option<usize>, leaf: &str) -> Result<usize> {
        if let Some(&id) = self.original_dirs.get(parts) {
            return Ok(id);
        }
        let id = self.add_dir(parent, leaf)?;
        self.original_dirs.insert(parts.to_vec(), id);
        Ok(id)
    }

    fn add_dir(&mut self, parent: Option<usize>, leaf: &str) -> Result<usize> {
        let name = self.reserve(parent, leaf, false)?;
        let id = self.dirs.len();
        self.dirs.push(name);
        Ok(id)
    }

    fn reserve(&mut self, parent: Option<usize>, leaf: &str, partial: bool) -> Result<PlannedName> {
        let sanitized = sanitize_component(leaf);
        let parent_units = parent.map_or(self.destination.path_units, |id| self.dirs[id].path_units);
        let (prefix, suffix) = if partial { (PARTIAL_PREFIX, PARTIAL_SUFFIX) } else { ("", "") };
        let limit = self.destination.max_component.min(MAX_PATH_UNITS.saturating_sub(parent_units + 1))
            .saturating_sub(prefix.len() + suffix.len());
        if limit == 0 {
            return Err(RescueError::InvalidDestination("The planned output path is too long.".into()));
        }
        for counter in 0..=9999 {
            let name = format!("{prefix}{}{suffix}", numbered_name(&sanitized, counter, limit));
            let key = (parent, name.to_uppercase());
            if self.used.contains(&key) {
                continue;
            }
            if parent.is_none() {
                if let Some(root) = self.destination.existing_root() {
                    if occupied(root, OsStr::new(&name))? {
                        continue;
                    }
                }
            }
            self.used.insert(key);
            let path_units = parent_units + 1 + name.encode_utf16().count();
            return Ok(PlannedName { parent, name, path_units });
        }
        Err(RescueError::InvalidDestination(format!(
            "No available output name for {leaf:?} after 9,999 numbered alternatives."
        )))
    }

    fn has_renamed_parent(&self, mut parent: Option<usize>, originals: &[String]) -> bool {
        for original in originals.iter().rev() {
            let dir = &self.dirs[parent.expect("one planned directory per original ancestor")];
            if dir.name != *original {
                return true;
            }
            parent = dir.parent;
        }
        false
    }

}

fn relative_path(dirs: &[PlannedName], name: &PlannedName) -> PathBuf {
    let mut components = vec![name.name.as_str()];
    let mut parent = name.parent;
    while let Some(id) = parent {
        let dir = &dirs[id];
        components.push(&dir.name);
        parent = dir.parent;
    }
    components.into_iter().rev().collect()
}

fn ensure_parent<'a>(
    root: &'a File,
    dirs: &[PlannedName],
    opened: &'a mut HashMap<usize, File>,
    parent: Option<usize>,
) -> Result<&'a File> {
    let mut missing = Vec::new();
    let mut current = parent;
    while let Some(id) = current {
        if opened.contains_key(&id) {
            break;
        }
        missing.push(id);
        current = dirs[id].parent;
    }
    for id in missing.into_iter().rev() {
        let dir = &dirs[id];
        let handle = dir.parent.map_or(root, |index| &opened[&index]);
        let child = create_directory(handle, OsStr::new(&dir.name)).map_err(|e| {
            RescueError::InvalidDestination(format!(
                "Cannot reserve planned folder {:?}: {e}", dir.name,
            ))
        })?;
        opened.insert(id, child);
    }
    Ok(parent.map_or(root, |id| &opened[&id]))
}

struct OutputHash(BCRYPT_HASH_HANDLE);

impl OutputHash {
    fn new() -> Result<Self> {
        let mut hash = BCRYPT_HASH_HANDLE::default();
        // Windows 10 and later provide a SHA-256 algorithm pseudo-handle.
        check_hash_status(unsafe {
            BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, None, None, 0)
        })?;
        Ok(Self(hash))
    }

    fn update(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        check_hash_status(unsafe { BCryptHashData(self.0, bytes, 0) })
    }

    fn finish(self) -> Result<[u8; 32]> {
        let mut digest = [0; 32];
        check_hash_status(unsafe { BCryptFinishHash(self.0, &mut digest, 0) })?;
        Ok(digest)
    }
}

fn check_hash_status(status: NTSTATUS) -> Result<()> {
    if status.0 < 0 {
        return Err(io::Error::other(format!("SHA-256 failed (NTSTATUS {:08X})", status.0 as u32)).into());
    }
    Ok(())
}

impl Drop for OutputHash {
    fn drop(&mut self) {
        let _ = unsafe { BCryptDestroyHash(self.0) };
    }
}

enum Transfer {
    Complete(u64),
    SourceError { bytes: u64, error: RescueError },
}

fn stage_and_publish(
    parent: &File,
    dirs: &[PlannedName],
    complete: &PlannedName,
    partial: Option<&PlannedName>,
    cancel: &AtomicBool,
    write: impl FnOnce(&mut File, &mut OutputHash) -> Result<Transfer>,
) -> Result<RecoveryStatus> {
    check_cancel(cancel)?;
    let mut staging = StagedFile::create(parent)?;
    let mut hash = OutputHash::new()?;
    let transfer = write(&mut staging.file, &mut hash);
    if cancel.load(Ordering::Relaxed) {
        return Ok(RecoveryStatus::Cancelled);
    }
    let (name, bytes, reason) = match transfer? {
        Transfer::Complete(bytes) => (complete, bytes, None),
        Transfer::SourceError { bytes, error } => match partial {
            Some(name) if bytes != 0 => (name, bytes, Some(error.to_string())),
            _ => return Err(error),
        },
    };
    let finalization = staging.finalize(bytes);
    if cancel.load(Ordering::Relaxed) {
        return Ok(RecoveryStatus::Cancelled);
    }
    finalization?;
    let sha256 = hash.finish()?;
    check_cancel(cancel)?;
    staging.publish(OsStr::new(&name.name)).map_err(|error| {
        RescueError::InvalidDestination(format!("Cannot publish planned output {:?}: {error}", name.name))
    })?;
    let path = relative_path(dirs, name);
    Ok(match reason {
        Some(reason) => RecoveryStatus::Partial { path, bytes, reason, sha256 },
        None => RecoveryStatus::Complete { path, bytes, sha256: Some(sha256) },
    })
}

fn write_recovered_file(
    reader: &dyn RawReader,
    item: &DeletedFile,
    out: &mut impl Write,
    hash: &mut OutputHash,
    cancel: &AtomicBool,
    progress: &mut RecoveryProgress,
    on_progress: &mut impl FnMut(RecoveryProgress),
) -> Result<Transfer> {
    match &item.data {
        DataSource::Empty => Ok(Transfer::Complete(0)),
        DataSource::Resident(bytes) => {
            write_chunk(out, bytes, cancel, progress)?;
            hash.update(bytes)?;
            on_progress(progress.clone());
            Ok(Transfer::Complete(bytes.len() as u64))
        }
        DataSource::NonResident(map) => {
            const CHUNK_SIZE: usize = 1024 * 1024;
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut offset = 0;
            let size = map.logical_size();
            while offset < size {
                check_cancel(cancel)?;
                let to_read = (size - offset).min(CHUNK_SIZE as u64) as usize;
                match map.read_exact_at_cancellable(reader, offset, &mut buf[..to_read], cancel) {
                    Ok(()) => {}
                    Err(RescueError::Cancelled) => return Err(RescueError::Cancelled),
                    Err(error) => return Ok(Transfer::SourceError { bytes: offset, error }),
                }
                write_chunk(out, &buf[..to_read], cancel, progress)?;
                hash.update(&buf[..to_read])?;
                offset += to_read as u64;
                on_progress(progress.clone());
            }
            Ok(Transfer::Complete(size))
        }
        DataSource::Unsupported { reason, .. } => Err(RescueError::UnsupportedStream(*reason)),
    }
}

fn write_chunk(
    out: &mut impl Write,
    mut bytes: &[u8],
    cancel: &AtomicBool,
    progress: &mut RecoveryProgress,
) -> Result<()> {
    progress.bytes_handled += bytes.len() as u64;
    while !bytes.is_empty() {
        check_cancel(cancel)?;
        match out.write(bytes) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "Staging write made no progress").into()),
            Ok(written) => {
                progress.bytes_written += written as u64;
                progress.current_bytes_written += written as u64;
                bytes = &bytes[written..];
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn output_components(item: &DeletedFile, preserve: bool) -> Vec<String> {
    if preserve {
        let path = &item.path;
        let path = match path.split_once(':') {
            Some((prefix, rest)) if (prefix.len() == 1 && prefix.as_bytes()[0].is_ascii_alphabetic()
                || prefix == "IMG") && rest.starts_with(['\\', '/']) => rest,
            _ => path,
        };
        let parts: Vec<_> = path.split(['\\', '/'])
            .filter(|part| !matches!(*part, "" | "." | ".."))
            .map(str::to_owned)
            .collect();
        if !parts.is_empty() {
            return parts;
        }
    }
    vec![item.name.clone()]
}

fn sanitize_component(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| match c {
        '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
        c if c.is_control() => '_',
        c => c,
    }).collect();
    let cleaned = cleaned.trim_end_matches([' ', '.']);
    if cleaned.is_empty() {
        "recovered_item".into()
    } else if is_device_name(cleaned)
        || [STAGE_PREFIX, PARTIAL_PREFIX].iter().any(|prefix| {
            cleaned.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
    {
        format!("_{cleaned}")
    } else {
        cleaned.to_owned()
    }
}

fn numbered_name(name: &str, counter: u32, limit: usize) -> String {
    if counter == 0 && name.encode_utf16().count() <= limit {
        return name.into();
    }
    let suffix = if counter == 0 { String::new() } else { format!(" ({counter})") };
    let path = Path::new(name);
    let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or(name);
    let ext = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    let suffix_len = suffix.encode_utf16().count();
    if suffix_len >= limit {
        return truncate_utf16(&counter.to_string(), limit).to_owned();
    }
    let ext = truncate_utf16(ext, (limit - suffix_len).saturating_sub(2)).trim_end_matches([' ', '.']);
    let ext_len = if ext.is_empty() { 0 } else { ext.encode_utf16().count() + 1 };
    let stem = truncate_utf16(stem, limit - suffix_len - ext_len).trim_end_matches([' ', '.']);
    let stem = if stem.is_empty() || is_device_name(stem) { "_" } else { stem };
    if ext.is_empty() {
        format!("{stem}{suffix}")
    } else {
        format!("{stem}{suffix}.{ext}")
    }
}

fn truncate_utf16(value: &str, limit: usize) -> &str {
    let mut used = 0;
    for (index, ch) in value.char_indices() {
        used += ch.len_utf16();
        if used > limit {
            return &value[..index];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn fr007_short_write_before_disk_full_counts_only_accepted_bytes() {
        struct DiskFullAfterPrefix(bool);

        impl Write for DiskFullAfterPrefix {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(io::Error::from_raw_os_error(112));
                }
                Ok(3)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut progress = RecoveryProgress::default();
        let error = write_chunk(&mut DiskFullAfterPrefix(false), b"abcdef", &AtomicBool::new(false), &mut progress)
            .unwrap_err();
        assert!(matches!(error, RescueError::Io(error) if error.raw_os_error() == Some(112)));
        assert_eq!(progress.bytes_handled, 6);
        assert_eq!(progress.bytes_written, 3);
        assert_eq!(progress.current_bytes_written, 3);
        assert_eq!(progress.bytes_committed, 0);
    }

    #[test]
    fn fr006_disk_full_and_invalid_length_never_publish() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let scratch = std::env::temp_dir().join(format!("filerescue-fr006-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&scratch).unwrap();
        let destination = Destination::open(&scratch).unwrap();
        let complete = PlannedName { parent: None, name: "full.bin".into(), path_units: 0 };
        let partial = PlannedName { parent: None, name: "full.partial".into(), path_units: 0 };
        let cancel = AtomicBool::new(false);

        const ERROR_DISK_FULL: i32 = 112;
        let disk_full = stage_and_publish(destination.root(), &[], &complete, Some(&partial), &cancel, |out, _hash| {
            out.write_all(b"prefix")?;
            Err(io::Error::from_raw_os_error(ERROR_DISK_FULL).into())
        }).unwrap_err();
        assert!(matches!(disk_full, RescueError::Io(error) if error.raw_os_error() == Some(ERROR_DISK_FULL)));
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);

        let invalid_length = stage_and_publish(destination.root(), &[], &complete, None, &cancel, |out, _hash| {
            out.write_all(b"prefix")?;
            Ok(Transfer::Complete(7))
        }).unwrap_err();
        assert!(invalid_length.to_string().contains("differs from the expected output length"));
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        drop(destination);
        std::fs::remove_dir(scratch).unwrap();
    }
}
