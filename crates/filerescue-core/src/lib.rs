//! Core recovery engine for FileRescue.
//!
//! This crate handles raw Windows volume access, NTFS parsing,
//! deleted file discovery, and safe cluster recovery.

mod destination;
pub mod io;
pub mod ntfs;
pub mod recovery;
mod session;

pub use io::{list_drives, DriveInfo, DriveKind, ImageFileReader, RawReader, StorageCapabilities, VolumeReader};
pub use ntfs::{
    scan_ntfs, DataRun, DataSource, ExtentSource, NtfsBootSector, ScanProgress, ScanResult, ScanStage,
    StreamExtent, StreamMap,
};
pub use recovery::{
    is_same_drive, recover_items, recover_items_with_mode, validate_output_dir, RecoveryMode,
    ContentVerification, RecoveryOutcome, RecoveryProgress, RecoveryStatus, RecoverySummary,
};
pub use session::{ScanSession, ScanSource, SessionRecoveryPlan};

use std::sync::atomic::{AtomicBool, Ordering};

use thiserror::Error;

/// Errors returned by the FileRescue core engine.
#[derive(Debug, Error)]
pub enum RescueError {
    #[error("Operation cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Source read at byte {offset} ({length} bytes): {source}")]
    ReadRange {
        offset: u64,
        length: usize,
        #[source]
        source: std::io::Error,
    },

    #[error("Missing stream data at byte {offset} ({length} bytes)")]
    MissingStreamRange { offset: u64, length: u64 },

    #[error("Unreadable stream data at byte {offset} ({length} bytes): {source}")]
    UnreadableStreamRange {
        offset: u64,
        length: u64,
        #[source]
        source: Box<RescueError>,
    },

    #[error("Unsupported recovery source: {0}")]
    UnsupportedStream(&'static str),

    #[error("Recovery withheld because {0}.")]
    AllocationBlocked(String),

    #[error("Access denied. Please run FileRescue as Administrator.")]
    AccessDenied,

    #[error("Unsupported or invalid filesystem: {0}")]
    InvalidFilesystem(String),

    #[error("Cannot verify the scanned source: {0}. Restore the source or scan again.")]
    SourceChanged(String),

    #[error("Invalid recovery destination: {0}")]
    InvalidDestination(String),
}

pub type Result<T> = std::result::Result<T, RescueError>;

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(RescueError::Cancelled);
    }
    Ok(())
}

/// Observed allocation of the physical clusters covering initialized stream bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClusterAllocation {
    pub free: u64,
    /// Currently allocated, a conflict for a deleted stream.
    pub reused: u64,
    pub unknown: u64,
}

/// Exact allocation counts for a physically mapped NTFS extent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedAllocation {
    pub logical: std::ops::Range<u64>,
    pub clusters: ClusterAllocation,
}

/// Scan evidence. Declared zero ranges and missing bytes use logical byte counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllocationEvidence {
    pub clusters: ClusterAllocation,
    pub mapped_ranges: Vec<MappedAllocation>,
    pub sparse_bytes: u64,
    pub uninitialized_bytes: u64,
    pub missing_bytes: u64,
}

/// Summary of the scan’s stream and cluster allocation evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryHealth {
    /// All mapped clusters were observed free, or the stream has no mapped clusters.
    Good,
    /// Some mapped clusters were observed allocated.
    PartiallyOverwritten,
    /// All mapped clusters were observed allocated.
    Overwritten,
    /// Stream or allocation evidence is incomplete.
    Unknown,
}

impl RecoveryHealth {
    pub fn label(self) -> &'static str {
        match self {
            Self::Good => "No conflict",
            Self::PartiallyOverwritten => "Conflict",
            Self::Overwritten => "Allocated",
            Self::Unknown => "Unknown",
        }
    }
}

/// Metadata and data location for a discovered deleted file or folder.
#[derive(Debug, Clone)]
pub struct DeletedFile {
    pub id: u64,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub is_dir: bool,
    pub parent_id: u64,
    pub modified_filetime: Option<u64>,
    pub health: RecoveryHealth,
    pub allocation: AllocationEvidence,
    pub cluster_size: u32,
    pub data: DataSource,
}
