//! Plans recovery outputs and writes them under a pinned Windows destination.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::destination::{
    create_directory, create_file, is_device_name, occupied, Destination, MAX_PATH_UNITS,
};
use crate::io::{volume_device, volume_guid, RawReader};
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
    /// Original item path and the relative output path for successful renames.
    pub renamed_items: Vec<(String, PathBuf)>,
    pub total_bytes_written: u64,
    pub cancelled: bool,
}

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
    let plan = OutputPlan::new(reader, items.iter().copied().enumerate(), dest_dir, preserve_structure)?;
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
                let size = if item.is_dir { 0 } else { item.data.logical_size() };
                if size > destination.max_file_size {
                    return Err(RescueError::InvalidDestination(
                        "The file exceeds the output filesystem's maximum file size.".into(),
                    ));
                }
                let total = bytes.checked_add(size).ok_or_else(|| {
                    RescueError::InvalidDestination("The recovery size exceeds the supported limit.".into())
                })?;
                let (output, renamed) = planner.plan(item, preserve_structure)?;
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
        let total_items = self.entries.len();
        for (index, entry) in self.entries.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break;
            }
            let item = item_at(entry.index);
            on_progress(RecoveryProgress {
                current_index: index + 1,
                total_items,
                current_name: item.name.clone(),
                bytes_written: summary.total_bytes_written,
            });
            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break;
            }

            if entry.output.is_ok() && self.destination.existing_root().is_none() {
                self.destination.create_missing()?;
            }
            let result = entry.output.and_then(|(output, renamed)| {
                let root = self.destination.root();
                match output {
                    Output::Directory(id) => {
                        ensure_parent(root, &self.dirs, &mut opened, Some(id))?;
                        summary.recovered_dirs += 1;
                    }
                    Output::File(name) => {
                        let parent = ensure_parent(root, &self.dirs, &mut opened, name.parent)?;
                        let file = create_file(parent, OsStr::new(&name.name)).map_err(|e| {
                            RescueError::InvalidDestination(format!(
                                "Cannot reserve planned output {:?}: {e}", name.name,
                            ))
                        })?;
                        let written = write_recovered_file(reader, item, file)?;
                        summary.recovered_files += 1;
                        summary.total_bytes_written += written;
                    }
                }
                if let Some(relative) = renamed {
                    summary.renamed_items.push((item.path.clone(), relative));
                }
                Ok(())
            });

            if let Err(error) = result {
                summary.failed_items.push((item.path.clone(), error.to_string()));
            }
        }
        Ok(summary)
    }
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
    File(PlannedName),
}

struct NamePlanner<'a> {
    destination: &'a Destination,
    used: HashSet<(Option<usize>, String)>,
    original_dirs: HashMap<Vec<String>, usize>,
    dirs: Vec<PlannedName>,
}

impl NamePlanner<'_> {
    fn plan(&mut self, item: &DeletedFile, preserve: bool) -> Result<(Output, Option<PathBuf>)> {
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
            Output::File(self.reserve(parent, leaf)?)
        };
        let name = match &output {
            Output::Directory(id) => &self.dirs[*id],
            Output::File(name) => name,
        };
        let renamed = (name.name != *leaf || self.has_renamed_parent(name.parent, parents))
            .then(|| self.relative_path(name));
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
        let name = self.reserve(parent, leaf)?;
        let id = self.dirs.len();
        self.dirs.push(name);
        Ok(id)
    }

    fn reserve(&mut self, parent: Option<usize>, leaf: &str) -> Result<PlannedName> {
        let sanitized = sanitize_component(leaf);
        let parent_units = parent.map_or(self.destination.path_units, |id| self.dirs[id].path_units);
        let limit = self.destination.max_component.min(MAX_PATH_UNITS.saturating_sub(parent_units + 1));
        if limit == 0 {
            return Err(RescueError::InvalidDestination("The planned output path is too long.".into()));
        }
        for counter in 0..=9999 {
            let name = numbered_name(&sanitized, counter, limit);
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

    fn relative_path(&self, name: &PlannedName) -> PathBuf {
        let mut components = vec![name.name.as_str()];
        let mut parent = name.parent;
        while let Some(id) = parent {
            let dir = &self.dirs[id];
            components.push(&dir.name);
            parent = dir.parent;
        }
        components.into_iter().rev().collect()
    }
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

fn write_recovered_file(reader: &dyn RawReader, item: &DeletedFile, mut out: File) -> Result<u64> {
    match &item.data {
        DataSource::Empty => Ok(0),
        DataSource::Resident(bytes) => {
            out.write_all(bytes)?;
            Ok(bytes.len() as u64)
        }
        DataSource::NonResident(map) => {
            const CHUNK_SIZE: usize = 1024 * 1024;
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut offset = 0;
            let size = map.logical_size();
            while offset < size {
                let to_read = (size - offset).min(CHUNK_SIZE as u64) as usize;
                map.read_exact_at(reader, offset, &mut buf[..to_read])?;
                out.write_all(&buf[..to_read])?;
                offset += to_read as u64;
            }
            Ok(size)
        }
        DataSource::Unsupported { reason, .. } => Err(RescueError::UnsupportedStream(*reason)),
    }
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
    } else if is_device_name(cleaned) {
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
