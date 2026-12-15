//! Binds discovered NTFS records to the source opened for their scan.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::io::{volume_guid, ImageIdentity};
use crate::recovery::OutputPlan;
use crate::{
    check_cancel, scan_ntfs, DeletedFile, ImageFileReader, NtfsBootSector, RawReader,
    RecoveryMode, RecoveryProgress, RecoverySummary, RescueError, Result, ScanProgress, ScanResult,
    StorageCapabilities, VolumeReader,
};

/// User-selected location for a new scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanSource {
    Drive(char),
    Image(PathBuf),
}

enum OpenedSource {
    Volume {
        letter: char,
        guid: String,
        reader: VolumeReader,
        storage: StorageCapabilities,
        boot_sector: Box<[u8; 512]>,
    },
    Image {
        path: PathBuf,
        identity: ImageIdentity,
        reader: ImageFileReader,
    },
}

impl OpenedSource {
    fn reader(&self) -> &dyn RawReader {
        match self {
            Self::Volume { reader, .. } => reader,
            Self::Image { reader, .. } => reader,
        }
    }

    fn verify(&self) -> Result<()> {
        let unchanged = match self {
            Self::Volume {
                letter,
                guid,
                reader,
                boot_sector,
                ..
            } => {
                let current_guid = volume_guid(*letter).map_err(source_unavailable)?;
                if current_guid != *guid {
                    return Err(RescueError::SourceChanged(format!(
                        "drive {letter}: now points to a different volume"
                    )));
                }
                let mut current_boot = [0; 512];
                reader.read_exact_at(0, &mut current_boot)?;
                current_boot == **boot_sector
            }
            Self::Image { path, identity, .. } => {
                // This handle is only used to check the directory entry. Recovery reads the
                // original open file even if the path changes immediately after this check.
                let current = ImageFileReader::open_pinned(path)
                    .and_then(|reader| reader.identity())
                    .map_err(source_unavailable)?;
                current == *identity
            }
        };
        if unchanged {
            Ok(())
        } else {
            Err(RescueError::SourceChanged(
                "the media identity has changed".into(),
            ))
        }
    }
}

fn source_unavailable(error: RescueError) -> RescueError {
    RescueError::SourceChanged(error.to_string())
}

/// Immutable scan results and the open, read-only source needed to recover them.
pub struct ScanSession {
    source: OpenedSource,
    result: ScanResult,
}

impl ScanSession {
    pub fn scan(
        source: ScanSource,
        cancel: &AtomicBool,
        on_progress: impl FnMut(ScanProgress),
    ) -> Result<Self> {
        check_cancel(cancel)?;
        let (source, root_prefix) = match source {
            ScanSource::Drive(letter) => {
                let guid = volume_guid(letter)?;
                check_cancel(cancel)?;
                let reader = VolumeReader::open_by_guid(&guid)?;
                let storage = reader.storage_capabilities();
                let mut boot_sector = Box::new([0; 512]);
                check_cancel(cancel)?;
                reader.read_exact_at(0, boot_sector.as_mut())?;
                (
                    OpenedSource::Volume {
                        letter,
                        guid,
                        reader,
                        storage,
                        boot_sector,
                    },
                    format!("{letter}:\\"),
                )
            }
            ScanSource::Image(path) => {
                let path = std::path::absolute(path)?;
                let reader = ImageFileReader::open_pinned(&path)?;
                check_cancel(cancel)?;
                let identity = reader.identity()?;
                (
                    OpenedSource::Image { path, identity, reader },
                    "IMG:\\".into(),
                )
            }
        };
        let mut result = scan_ntfs(source.reader(), &root_prefix, cancel, on_progress)?;
        if !result.cancelled && check_cancel(cancel).is_ok() {
            source.verify()?;
        }
        result.cancelled |= cancel.load(Ordering::Relaxed);
        Ok(Self { source, result })
    }

    pub fn items(&self) -> &[DeletedFile] {
        &self.result.deleted_items
    }

    pub fn boot(&self) -> &NtfsBootSector {
        &self.result.boot
    }

    pub fn allocation_observed_at(&self) -> std::time::SystemTime {
        self.result.allocation_observed_at
    }

    pub fn storage_capabilities(&self) -> Option<StorageCapabilities> {
        match &self.source {
            OpenedSource::Volume { storage, .. } => Some(*storage),
            OpenedSource::Image { .. } => None,
        }
    }

    pub fn cancelled(&self) -> bool {
        self.result.cancelled
    }

    pub fn source_letter(&self) -> Option<char> {
        match &self.source {
            OpenedSource::Volume { letter, .. } => Some(*letter),
            OpenedSource::Image { .. } => None,
        }
    }

    /// Build a read-only destination plan for the selected items from this session.
    pub fn plan_recovery(
        self: &Arc<Self>,
        selected_ids: &HashSet<u64>,
        dest_dir: &Path,
        preserve_structure: bool,
    ) -> Result<SessionRecoveryPlan> {
        self.plan_recovery_with_mode(selected_ids, dest_dir, preserve_structure, RecoveryMode::CompleteOnly)
    }

    /// Bind the selected recovery mode to the same read-only plan as the output names.
    pub fn plan_recovery_with_mode(
        self: &Arc<Self>,
        selected_ids: &HashSet<u64>,
        dest_dir: &Path,
        preserve_structure: bool,
        mode: RecoveryMode,
    ) -> Result<SessionRecoveryPlan> {
        let output = self.prepare_output(selected_ids, dest_dir, preserve_structure, mode)?;
        Ok(SessionRecoveryPlan { session: Arc::clone(self), output })
    }

    /// Recover with the default policy, which blocks writes to the live source volume.
    pub fn recover(
        &self,
        selected_ids: &HashSet<u64>,
        dest_dir: &Path,
        preserve_structure: bool,
        cancel: &AtomicBool,
        on_progress: impl FnMut(RecoveryProgress),
    ) -> Result<RecoverySummary> {
        let output = self.prepare_output(selected_ids, dest_dir, preserve_structure, RecoveryMode::CompleteOnly)?;
        self.execute(output, false, cancel, on_progress)
    }

    fn prepare_output(
        &self,
        selected_ids: &HashSet<u64>,
        dest_dir: &Path,
        preserve_structure: bool,
        mode: RecoveryMode,
    ) -> Result<OutputPlan> {
        self.source.verify()?;
        let items = self.items().iter().enumerate().filter(|(_, item)| {
            selected_ids.contains(&item.id)
        });
        OutputPlan::new(self.source.reader(), items, dest_dir, preserve_structure, mode)
    }

    fn execute(
        &self,
        output: OutputPlan,
        allow_same_volume: bool,
        cancel: &AtomicBool,
        on_progress: impl FnMut(RecoveryProgress),
    ) -> Result<RecoverySummary> {
        self.source.verify()?;
        output.recover(
            self.source.reader(), |index| &self.items()[index], allow_same_volume,
            cancel, on_progress,
        )
    }
}

/// A single-use recovery plan bound to the scan, selection, output names and open destination.
pub struct SessionRecoveryPlan {
    session: Arc<ScanSession>,
    output: OutputPlan,
}

impl SessionRecoveryPlan {
    pub fn requires_confirmation(&self) -> bool {
        self.output.requires_confirmation()
    }

    pub fn destination(&self) -> &Path {
        self.output.destination()
    }

    pub fn planned_bytes(&self) -> u64 {
        self.output.planned_bytes()
    }

    /// Execute this exact plan. Pass approval only after reviewing this plan's destination.
    pub fn recover(
        self,
        allow_same_volume: bool,
        cancel: &AtomicBool,
        on_progress: impl FnMut(RecoveryProgress),
    ) -> Result<RecoverySummary> {
        self.session.execute(self.output, allow_same_volume, cancel, on_progress)
    }
}
