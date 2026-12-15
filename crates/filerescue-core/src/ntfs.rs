//! NTFS Boot Sector, MFT, Data Run, $Bitmap, and Recycle Bin ($I/$R) parser.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use crate::io::{read_source, valid_sector_size, RawReader};
use crate::{check_cancel, AllocationEvidence, ClusterAllocation, DeletedFile, MappedAllocation, RecoveryHealth, RescueError, Result};

const ATTR_STANDARD_INFO: u32 = 0x10;
const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;
const STREAM_COMPRESSED: u16 = 0x00FF;
const STREAM_ENCRYPTED: u16 = 0x4000;
const STREAM_SPARSE: u16 = 0x8000;
const FILE_REPARSE_POINT: u32 = 0x0400;
const FILE_COMPRESSED: u32 = 0x0800;
const FILE_OFFLINE: u32 = 0x1000;
const FILE_ENCRYPTED: u32 = 0x4000;
const FIXUP_STRIDE: usize = 512;
const MAX_CLUSTER_SIZE: u32 = 2 * 1024 * 1024;
const MAX_RECORD_SIZE: u32 = 64 * 1024;
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;

fn invalid(message: &str) -> RescueError {
    RescueError::InvalidFilesystem(message.into())
}

/// A contiguous run of clusters on disk (or a sparse zero-filled run when `lcn` is `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRun {
    pub lcn: Option<u64>,
    pub cluster_count: u64,
}

/// Where a file's bytes live in NTFS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataSource {
    /// Small files stored directly inside the MFT record.
    Resident(Vec<u8>),
    /// A stream stored outside the MFT record, with validated logical byte ranges.
    NonResident(StreamMap),
    /// Directory with no unnamed data stream.
    Empty,
    /// A known stream or file type that this reader cannot safely export.
    Unsupported { reason: &'static str, logical_size: u64 },
}

impl DataSource {
    pub(crate) fn logical_size(&self) -> u64 {
        match self {
            Self::Resident(bytes) => bytes.len() as u64,
            Self::NonResident(map) => map.logical_size,
            Self::Empty => 0,
            Self::Unsupported { logical_size, .. } => *logical_size,
        }
    }

    pub(crate) fn validate_export(&self, source_size: Option<u64>) -> Result<()> {
        match self {
            Self::NonResident(map) => map.validate_export(source_size),
            Self::Unsupported { reason, .. } => Err(RescueError::UnsupportedStream(*reason)),
            _ => Ok(()),
        }
    }
}

/// The origin of a logical range before any source I/O is attempted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtentSource {
    Mapped { disk_offset: u64 },
    Sparse,
    Uninitialized,
    Missing,
}

/// A byte range within the logical stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamExtent {
    pub logical: Range<u64>,
    pub source: ExtentSource,
}

/// Validated size metadata and extents for a nonresident stream.
/// Read failures are reported separately as [RescueError::UnreadableStreamRange].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamMap {
    allocated_size: u64,
    initialized_size: u64,
    logical_size: u64,
    extents: Vec<StreamExtent>,
}

impl StreamMap {
    /// Allocated physical bytes, including allocation beyond the logical end.
    pub fn allocated_size(&self) -> u64 {
        self.allocated_size
    }

    pub fn initialized_size(&self) -> u64 {
        self.initialized_size
    }

    pub fn logical_size(&self) -> u64 {
        self.logical_size
    }

    pub fn extents(&self) -> &[StreamExtent] {
        &self.extents
    }

    fn new(
        allocated_size: u64,
        initialized_size: u64,
        logical_size: u64,
        mut extents: Vec<StreamExtent>,
    ) -> Self {
        let covered = extents.last().map_or(0, |extent| extent.logical.end);
        extents.retain(|extent| extent.logical.start < initialized_size);
        if let Some(last) = extents.last_mut() {
            last.logical.end = last.logical.end.min(initialized_size);
        }
        if covered < initialized_size {
            extents.push(StreamExtent {
                logical: covered..initialized_size,
                source: ExtentSource::Missing,
            });
        }
        if initialized_size < logical_size {
            extents.push(StreamExtent {
                logical: initialized_size..logical_size,
                source: ExtentSource::Uninitialized,
            });
        }
        Self { allocated_size, initialized_size, logical_size, extents }
    }

    fn validate_export(&self, source_size: Option<u64>) -> Result<()> {
        for extent in &self.extents {
            let length = extent.logical.end - extent.logical.start;
            match extent.source {
                ExtentSource::Missing => {
                    return Err(RescueError::MissingStreamRange {
                        offset: extent.logical.start,
                        length,
                    });
                }
                ExtentSource::Mapped { disk_offset }
                    if source_size.is_some_and(|limit| disk_offset + length > limit) =>
                {
                    return Err(RescueError::InvalidFilesystem(format!(
                        "Mapped byte range at {disk_offset} ({length} bytes) exceeds the source length"
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn validate_metadata(&self) -> Result<()> {
        self.validate_export(None)?;
        if self.extents.iter().any(|extent| !matches!(extent.source, ExtentSource::Mapped { .. })) {
            return Err(invalid("NTFS metadata stream contains sparse or uninitialized bytes"));
        }
        Ok(())
    }

    pub(crate) fn read_exact_at(&self, reader: &dyn RawReader, offset: u64, out: &mut [u8]) -> Result<()> {
        self.read_range(reader, offset, out, None)
    }

    pub(crate) fn read_exact_at_cancellable(
        &self, reader: &dyn RawReader, offset: u64, out: &mut [u8], cancel: &AtomicBool,
    ) -> Result<()> {
        self.read_range(reader, offset, out, Some(cancel))
    }

    fn read_range(
        &self, reader: &dyn RawReader, offset: u64, out: &mut [u8], cancel: Option<&AtomicBool>,
    ) -> Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        let end = vcn_end(offset, out.len() as u64)?;
        if end > self.logical_size {
            let missing_start = offset.max(self.logical_size);
            return Err(RescueError::MissingStreamRange {
                offset: missing_start,
                length: end - missing_start,
            });
        }

        let first = self.extents.partition_point(|extent| extent.logical.end <= offset);
        let mut cursor = offset;
        for extent in &self.extents[first..] {
            if let Some(cancel) = cancel {
                check_cancel(cancel)?;
            }
            let next = extent.logical.end.min(end);
            let chunk = &mut out[(cursor - offset) as usize..(next - offset) as usize];
            match extent.source {
                ExtentSource::Mapped { disk_offset } => {
                    let physical = disk_offset + (cursor - extent.logical.start);
                    read_source(reader, physical, chunk).map_err(|source| {
                        RescueError::UnreadableStreamRange {
                            offset: cursor,
                            length: chunk.len() as u64,
                            source: Box::new(source),
                        }
                    })?;
                }
                ExtentSource::Sparse | ExtentSource::Uninitialized => chunk.fill(0),
                ExtentSource::Missing => {
                    return Err(RescueError::MissingStreamRange {
                        offset: cursor,
                        length: next - cursor,
                    });
                }
            }
            cursor = next;
            if cursor == end {
                return Ok(());
            }
        }
        Err(RescueError::MissingStreamRange { offset: cursor, length: end - cursor })
    }
}

/// Parsed NTFS volume boot sector (`$Boot`).
#[derive(Debug, Clone, Copy)]
pub struct NtfsBootSector {
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u32,
    pub cluster_size: u32,
    pub total_sectors: u64,
    pub mft_lcn: u64,
    pub mft_record_size: u32,
}

impl NtfsBootSector {
    pub fn parse(sector: &[u8]) -> Result<Self> {
        if sector.len() < 512 {
            return Err(RescueError::InvalidFilesystem(
                "Boot sector shorter than 512 bytes".into(),
            ));
        }
        if &sector[3..11] != b"NTFS    " {
            return Err(RescueError::InvalidFilesystem(
                "Drive is not formatted as NTFS".into(),
            ));
        }

        let bytes_per_sector = u16::from_le_bytes([sector[11], sector[12]]);
        let sectors_per_cluster = match sector[13] {
            encoded @ 1..=128 => u32::from(encoded),
            encoded @ 0xf4..=0xff => 1u32 << (encoded as i8).unsigned_abs(),
            _ => return Err(invalid("Invalid sectors per cluster")),
        };
        let cluster_size = u32::from(bytes_per_sector) * sectors_per_cluster;
        if !valid_sector_size(bytes_per_sector.into())
            || !sectors_per_cluster.is_power_of_two()
            || cluster_size > MAX_CLUSTER_SIZE
        {
            return Err(invalid("Invalid NTFS sector or cluster geometry"));
        }

        let total_sectors = u64::from_le_bytes(sector[40..48].try_into().unwrap());
        let volume_bytes = total_sectors
            .checked_mul(u64::from(bytes_per_sector))
            .filter(|&bytes| bytes <= i64::MAX as u64)
            .ok_or_else(|| invalid("NTFS volume length overflow"))?;
        let mft_lcn = u64::from_le_bytes(sector[48..56].try_into().unwrap());
        let record_encoding = sector[64] as i8;
        let mft_record_size = match record_encoding {
            1..=127 => u32::from(record_encoding as u8) * cluster_size,
            -128..=-1 => 1u32.checked_shl(record_encoding.unsigned_abs().into()).unwrap_or(0),
            0 => 0,
        };
        if !(FIXUP_STRIDE as u32..=MAX_RECORD_SIZE).contains(&mft_record_size)
            || !mft_record_size.is_power_of_two()
        {
            return Err(invalid("Invalid or unsupported MFT record size"));
        }

        let cluster_bytes = u64::from(cluster_size);
        let mft_end = mft_lcn.checked_mul(cluster_bytes)
            .and_then(|start| start.checked_add(u64::from(mft_record_size)));
        if mft_lcn == 0 || mft_lcn >= volume_bytes / cluster_bytes
            || mft_end.is_none_or(|end| end > volume_bytes)
        {
            return Err(invalid("MFT record 0 lies outside the NTFS volume"));
        }

        Ok(Self {
            bytes_per_sector,
            sectors_per_cluster,
            cluster_size,
            total_sectors,
            mft_lcn,
            mft_record_size,
        })
    }
}

/// Progress update emitted during an NTFS scan.
#[derive(Debug, Clone)]
pub struct ScanProgress {
    pub stage: ScanStage,
    pub records_scanned: u64,
    pub total_records: u64,
    pub deleted_found: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStage {
    Preparing,
    ReadingBitmap,
    ReadingRecords,
    ResolvingPaths,
}

/// Result of scanning an NTFS volume.
#[derive(Debug)]
pub struct ScanResult {
    /// Time the scan started acquiring allocation evidence.
    pub allocation_observed_at: SystemTime,
    pub boot: NtfsBootSector,
    pub deleted_items: Vec<DeletedFile>,
    /// FILE records rejected after signature recognition.
    pub rejected_records: u64,
    /// The first rejected record ID and parser error, retained for diagnostics.
    pub first_rejection: Option<(u64, String)>,
    pub cancelled: bool,
}

struct ParsedMftRecord {
    in_use: bool,
    is_dir: bool,
    is_extension: bool,
    name: Option<String>,
    parent_id: u64,
    modified_filetime: Option<u64>,
    data: DataSource,
}

/// Scans an NTFS volume/image for permanently deleted files and folders.
pub fn scan_ntfs<F>(
    reader: &dyn RawReader,
    root_prefix: &str,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<ScanResult>
where
    F: FnMut(ScanProgress),
{
    on_progress(ScanProgress {
        stage: ScanStage::Preparing, records_scanned: 0, total_records: 0, deleted_found: 0,
    });
    check_cancel(cancel)?;
    let mut boot_buf = [0u8; 512];
    let result = read_source(reader, 0, &mut boot_buf);
    check_cancel(cancel)?;
    result?;
    let boot = NtfsBootSector::parse(&boot_buf)?;
    let volume_bytes = boot.total_sectors * u64::from(boot.bytes_per_sector);
    if reader
        .device_sector_size()
        .is_some_and(|sector| sector != u32::from(boot.bytes_per_sector))
    {
        return Err(invalid("NTFS sector size differs from the device logical sector size"));
    }
    if let Some(source_size) = reader.total_size() {
        if volume_bytes > source_size {
            return Err(RescueError::InvalidFilesystem(format!(
                "NTFS volume declares {volume_bytes} bytes but the source contains {source_size} bytes"
            )));
        }
    }

    let cluster_bytes = u64::from(boot.cluster_size);
    let mft_start_offset = boot.mft_lcn * cluster_bytes;
    let mut mft0_buf = vec![0u8; boot.mft_record_size as usize];
    check_cancel(cancel)?;
    let result = read_source(reader, mft_start_offset, &mut mft0_buf);
    check_cancel(cancel)?;
    result?;
    let mft0 = parse_mft_record(&mut mft0_buf, &boot)?
        .ok_or_else(|| invalid("Invalid $MFT record 0"))?;
    if !mft0.in_use || mft0.is_dir || mft0.is_extension {
        return Err(invalid("$MFT record 0 must be an in-use base file record"));
    }

    let mft_map = match mft0.data {
        DataSource::NonResident(map) => map,
        DataSource::Unsupported { reason, .. } => return Err(RescueError::UnsupportedStream(reason)),
        _ => return Err(invalid("$MFT record 0 has no nonresident data stream")),
    };
    mft_map.validate_metadata()?;
    let mft_total_bytes = mft_map.logical_size();
    let record_bytes = u64::from(boot.mft_record_size);
    if mft_map.extents.first().map(|extent| extent.source)
        != Some(ExtentSource::Mapped { disk_offset: mft_start_offset })
        || mft_total_bytes < record_bytes
        || mft_total_bytes % record_bytes != 0
        || mft_total_bytes > volume_bytes
    {
        return Err(invalid("Invalid $MFT size or physical mapping"));
    }
    let total_records = mft_total_bytes / record_bytes;

    // The allocation bitmap is optional. Record 6 must fit inside the MFT stream.
    let allocation_observed_at = SystemTime::now();
    let bitmap = if total_records > 6 {
        on_progress(ScanProgress {
            stage: ScanStage::ReadingBitmap, records_scanned: 0, total_records, deleted_found: 0,
        });
        match load_bitmap(reader, &boot, &mft_map, cancel) {
            Ok(bitmap) => bitmap,
            Err(RescueError::Cancelled) => return Err(RescueError::Cancelled),
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };
    check_cancel(cancel)?;

    // Map of MFT record ID -> (name, parent_id) for all directories (active & deleted)
    // so we can reconstruct full folder paths.
    let mut dir_tree: HashMap<u64, (String, u64)> = HashMap::new();
    let mut raw_deleted: Vec<(u64, ParsedMftRecord)> = Vec::new();
    // Deleted Recycle Bin $I files keyed by (parent_id, suffix) e.g. "ABC123.jpg"
    let mut recycle_info_map: HashMap<(u64, String), String> = HashMap::new();

    // Keep the usual 512-record batch while capping its byte size.
    const BATCH_RECORDS: usize = 512;
    let rec_size = boot.mft_record_size as usize;
    let batch_records = BATCH_RECORDS.min(MAX_BATCH_BYTES / rec_size);
    let mut batch_buf = vec![0u8; batch_records * rec_size];

    let mut record_id: u64 = 0;
    let mut mft_byte_offset: u64 = 0;
    let mut rejected_records = 0;
    let mut first_rejection = None;

    on_progress(ScanProgress {
        stage: ScanStage::ReadingRecords, records_scanned: 0, total_records, deleted_found: 0,
    });
    while mft_byte_offset < mft_total_bytes && check_cancel(cancel).is_ok() {
        let remaining_records = (mft_total_bytes - mft_byte_offset) / record_bytes;
        let records_in_batch = remaining_records.min(batch_records as u64) as usize;

        match mft_map.read_exact_at_cancellable(
            reader,
            mft_byte_offset,
            &mut batch_buf[..records_in_batch * rec_size],
            cancel,
        ) {
            Ok(()) => {}
            Err(RescueError::Cancelled) => break,
            Err(_) if check_cancel(cancel).is_err() => break,
            Err(error) => return Err(error),
        }

        for i in 0..records_in_batch {
            if check_cancel(cancel).is_err() {
                break;
            }
            let start = i * rec_size;
            let rec_slice = &mut batch_buf[start..start + rec_size];
            match parse_mft_record(rec_slice, &boot) {
                Ok(Some(parsed)) if !parsed.is_extension => {
                    if parsed.is_dir && !matches!(&parsed.data, DataSource::Unsupported { .. }) {
                        if let Some(ref name) = parsed.name {
                            dir_tree.insert(record_id, (name.clone(), parsed.parent_id));
                        }
                    }

                    // Skip NTFS system metafiles (records 0..24).
                    if !parsed.in_use && record_id >= 24 {
                        if let Some(ref name) = parsed.name {
                            if name.starts_with("$I") && name.len() > 2 {
                                if let Some(orig_path) = read_recycle_info_original_path(reader, &parsed.data) {
                                    recycle_info_map
                                        .insert((parsed.parent_id, name[2..].to_string()), orig_path);
                                }
                            }
                        }
                        raw_deleted.push((record_id, parsed));
                    }
                }
                Err(error) => {
                    rejected_records += 1;
                    if first_rejection.is_none() {
                        first_rejection = Some((record_id, error.to_string()));
                    }
                }
                _ => {}
            }

            record_id += 1;
        }

        mft_byte_offset += (records_in_batch * rec_size) as u64;

        on_progress(ScanProgress {
            stage: ScanStage::ReadingRecords,
            records_scanned: record_id,
            total_records,
            deleted_found: raw_deleted.len(),
        });
    }

    if check_cancel(cancel).is_ok() {
        on_progress(ScanProgress {
            stage: ScanStage::ResolvingPaths,
            records_scanned: record_id,
            total_records,
            deleted_found: raw_deleted.len(),
        });
    }
    let mut deleted_items = Vec::new();
    for (id, rec) in raw_deleted {
        if check_cancel(cancel).is_err() {
            break;
        }
        let mut name = match rec.name {
            Some(n) if !n.is_empty() => n,
            _ => continue,
        };

        // Resolve full path using directory tree.
        let mut full_path = build_full_path(root_prefix, rec.parent_id, &name, &dir_tree);

        // If this is a Recycle Bin $Rxxxxxx.ext file and we found a matching $Ixxxxxx.ext,
        // restore its original filename and path!
        if name.starts_with("$R") && name.len() > 2 {
            if let Some(orig_path) = recycle_info_map.get(&(rec.parent_id, name[2..].to_string())) {
                if let Some(orig_name) = orig_path.rsplit(['\\', '/']).next() {
                    if !orig_name.is_empty() {
                        name = orig_name.to_string();
                    }
                }
                full_path = orig_path.clone();
            }
        }

        let size_bytes = rec.data.logical_size();
        let (health, allocation) = match assess_allocation(&rec.data, boot.cluster_size, &bitmap, cancel) {
            Ok(observation) => observation,
            Err(_) => break,
        };

        deleted_items.push(DeletedFile {
            id,
            name,
            path: full_path,
            size_bytes,
            is_dir: rec.is_dir,
            parent_id: rec.parent_id,
            modified_filetime: rec.modified_filetime,
            health,
            allocation,
            cluster_size: boot.cluster_size,
            data: rec.data,
        });
    }

    Ok(ScanResult {
        allocation_observed_at,
        boot,
        deleted_items,
        rejected_records,
        first_rejection,
        cancelled: cancel.load(Ordering::Relaxed),
    })
}

fn build_full_path(
    root_prefix: &str,
    parent_id: u64,
    leaf_name: &str,
    dir_tree: &HashMap<u64, (String, u64)>,
) -> String {
    let mut parts = vec![leaf_name.to_string()];
    let mut cur = parent_id;
    // Guard against cycles in damaged MFTs.
    for _ in 0..64 {
        // MFT record 5 is the NTFS root directory `.`.
        if cur == 5 || cur == 0 {
            break;
        }
        match dir_tree.get(&cur) {
            Some((dir_name, next_parent)) => {
                if dir_name != "." {
                    parts.push(dir_name.clone());
                }
                if *next_parent == cur {
                    break;
                }
                cur = *next_parent;
            }
            None => {
                parts.push("[Unknown Folder]".to_string());
                break;
            }
        }
    }
    parts.reverse();
    let trimmed_root = root_prefix.trim_end_matches(['\\', '/']);
    format!("{trimmed_root}\\{}", parts.join("\\"))
}

fn load_bitmap(
    reader: &dyn RawReader, boot: &NtfsBootSector, mft: &StreamMap, cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let rec_size = boot.mft_record_size as usize;
    let mut rec6 = vec![0u8; rec_size];
    mft.read_exact_at_cancellable(reader, 6 * rec_size as u64, &mut rec6, cancel)?;
    check_cancel(cancel)?;
    let parsed = parse_mft_record(&mut rec6, boot)?
        .ok_or_else(|| invalid("Invalid $Bitmap record"))?;
    if !parsed.in_use || parsed.is_dir || parsed.is_extension {
        return Err(invalid("$Bitmap must be an in-use base file record"));
    }

    match parsed.data {
        DataSource::Resident(bytes) => Ok(bytes),
        DataSource::NonResident(map) => {
            map.validate_metadata()?;
            let volume_clusters = boot.total_sectors / u64::from(boot.sectors_per_cluster);
            let max_bytes = map.logical_size().min(volume_clusters.div_ceil(8)).min(256 * 1024 * 1024);
            const BITMAP_CHUNK_BYTES: usize = 1024 * 1024;
            let mut buf = Vec::with_capacity(max_bytes as usize);
            while buf.len() < max_bytes as usize {
                check_cancel(cancel)?;
                let start = buf.len();
                buf.resize((start + BITMAP_CHUNK_BYTES).min(max_bytes as usize), 0);
                if map.read_exact_at_cancellable(reader, start as u64, &mut buf[start..], cancel).is_err() {
                    check_cancel(cancel)?;
                    buf.truncate(start);
                    break;
                }
            }
            check_cancel(cancel)?;
            Ok(buf)
        }
        _ => Ok(Vec::new()),
    }
}

pub(crate) fn mapped_clusters(extent: &StreamExtent, cluster_size: u32) -> Option<Range<u64>> {
    let ExtentSource::Mapped { disk_offset } = extent.source else { return None };
    let cluster_size = u64::from(cluster_size);
    let start = disk_offset / cluster_size;
    let end = (disk_offset + (extent.logical.end - extent.logical.start)).div_ceil(cluster_size);
    Some(start..end)
}

/// Count set bits over a half-open interval already bounded to the available bytes.
pub(crate) fn count_allocated(bitmap: &[u8], range: Range<u64>) -> u64 {
    let first_full = range.start.div_ceil(8);
    let past_full = range.end / 8;
    let count_edges = |bits: Range<u64>| {
        bits.filter(|&bit| bitmap[(bit / 8) as usize] & (1 << (bit % 8)) != 0).count() as u64
    };
    if first_full >= past_full {
        return count_edges(range);
    }

    let full = &bitmap[first_full as usize..past_full as usize];
    let words = full.chunks_exact(8);
    let tail: u64 = words.remainder().iter().map(|byte| u64::from(byte.count_ones())).sum();
    let middle: u64 = words.map(|word| u64::from(u64::from_le_bytes(word.try_into().unwrap()).count_ones())).sum();
    count_edges(range.start..first_full * 8) + middle + tail + count_edges(past_full * 8..range.end)
}

fn assess_allocation(
    data: &DataSource, cluster_size: u32, bitmap: &[u8], cancel: &AtomicBool,
) -> Result<(RecoveryHealth, AllocationEvidence)> {
    let mut evidence = AllocationEvidence::default();
    if let DataSource::NonResident(map) = data {
        for extent in map.extents() {
            check_cancel(cancel)?;
            let length = extent.logical.end - extent.logical.start;
            match extent.source {
                ExtentSource::Sparse => evidence.sparse_bytes += length,
                ExtentSource::Uninitialized => evidence.uninitialized_bytes += length,
                ExtentSource::Missing => evidence.missing_bytes += length,
                ExtentSource::Mapped { .. } => {
                    let range = mapped_clusters(extent, cluster_size).unwrap();
                    let observed_end = range.end.min(bitmap.len() as u64 * 8).max(range.start);
                    let mut clusters = ClusterAllocation { unknown: range.end - observed_end, ..Default::default() };
                    let mut start = range.start;
                    while start < observed_end {
                        check_cancel(cancel)?;
                        let end = (start + 512 * 1024).min(observed_end);
                        let allocated = count_allocated(bitmap, start..end);
                        clusters.reused += allocated;
                        clusters.free += end - start - allocated;
                        start = end;
                    }
                    evidence.clusters.reused += clusters.reused;
                    evidence.clusters.free += clusters.free;
                    evidence.clusters.unknown += clusters.unknown;
                    evidence.mapped_ranges.push(MappedAllocation { logical: extent.logical.clone(), clusters });
                }
            }
        }
    }

    let clusters = evidence.clusters;
    let health = if clusters.reused != 0 {
        if clusters.free == 0 && clusters.unknown == 0 && evidence.missing_bytes == 0 {
            RecoveryHealth::Overwritten
        } else {
            RecoveryHealth::PartiallyOverwritten
        }
    } else if clusters.unknown != 0 || evidence.missing_bytes != 0 || matches!(data, DataSource::Unsupported { .. }) {
        RecoveryHealth::Unknown
    } else {
        RecoveryHealth::Good
    };
    Ok((health, evidence))
}

fn read_recycle_info_original_path(reader: &dyn RawReader, data: &DataSource) -> Option<String> {
    let bytes: Vec<u8> = match data {
        DataSource::Resident(b) => b.clone(),
        DataSource::NonResident(map) => {
            map.validate_export(None).ok()?;
            let len = map.logical_size().min(4096) as usize;
            if len < 28 {
                return None;
            }
            let mut buf = vec![0u8; len];
            map.read_exact_at(reader, 0, &mut buf).ok()?;
            buf
        }
        _ => return None,
    };

    if bytes.len() < 28 {
        return None;
    }

    let version = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
    let utf16_slice = if version == 2 {
        // Windows 10/11 $I format: path char count (u32) at 24..28, UTF-16LE at 28..
        let char_count = u32::from_le_bytes(bytes[24..28].try_into().ok()?) as usize;
        let end = 28usize.saturating_add(char_count.saturating_mul(2)).min(bytes.len());
        &bytes[28..end]
    } else if version == 1 {
        // Windows Vista/7/8 $I format: fixed 520-byte UTF-16LE path at 24..
        &bytes[24..]
    } else {
        return None;
    };

    let mut u16s = Vec::with_capacity(utf16_slice.len() / 2);
    for chunk in utf16_slice.chunks_exact(2) {
        let code = u16::from_le_bytes([chunk[0], chunk[1]]);
        if code == 0 {
            break;
        }
        u16s.push(code);
    }
    let path = String::from_utf16_lossy(&u16s);
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

fn vcn_end(start: u64, length: u64) -> Result<u64> {
    start.checked_add(length)
        .filter(|&end| end <= i64::MAX as u64)
        .ok_or_else(|| invalid("Data run VCN byte range overflow"))
}

struct RunLayout {
    extents: Vec<StreamExtent>,
    end: u64,
    allocated: u64,
}

fn map_runs(
    cluster_size: u32,
    runs: &[DataRun],
    first_vcn: u64,
    physical_limit: Option<u64>,
) -> Result<RunLayout> {
    if !(512..=MAX_CLUSTER_SIZE).contains(&cluster_size) || !cluster_size.is_power_of_two() {
        return Err(invalid("Invalid data run cluster size"));
    }
    let cluster_bytes = u64::from(cluster_size);
    let mut logical = first_vcn.checked_mul(cluster_bytes)
        .filter(|&offset| offset <= i64::MAX as u64)
        .ok_or_else(|| invalid("First VCN byte offset overflow"))?;
    let mut extents = Vec::with_capacity(runs.len());
    let mut physical_ranges = Vec::new();
    let mut allocated = 0;
    for run in runs {
        let length = run.cluster_count.checked_mul(cluster_bytes)
            .filter(|&count| count > 0)
            .ok_or_else(|| invalid("Invalid data run length"))?;
        let end = vcn_end(logical, length)?;
        let source = if let Some(lcn) = run.lcn {
            let disk_offset = lcn.checked_mul(cluster_bytes)
                .ok_or_else(|| invalid("Data run LCN byte offset overflow"))?;
            let disk_end = disk_offset.checked_add(length)
                .filter(|&end| end <= i64::MAX as u64)
                .ok_or_else(|| invalid("Data run LCN byte range overflow"))?;
            if physical_limit.is_some_and(|limit| disk_end > limit) {
                return Err(RescueError::InvalidFilesystem(format!(
                    "Data run at byte {disk_offset} ({length} bytes) exceeds the volume length"
                )));
            }
            physical_ranges.push((disk_offset, disk_end));
            allocated = vcn_end(allocated, length)?;
            ExtentSource::Mapped { disk_offset }
        } else {
            ExtentSource::Sparse
        };
        extents.push(StreamExtent { logical: logical..end, source });
        logical = end;
    }

    physical_ranges.sort_unstable();
    if physical_ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(invalid("Data runs overlap on disk"));
    }
    Ok(RunLayout { extents, end: logical, allocated })
}

/// Reads bytes from explicit NTFS data runs. A request beyond the runs is a missing range.
pub fn read_from_runs(
    reader: &dyn RawReader,
    cluster_size: u32,
    runs: &[DataRun],
    logical_offset: u64,
    out: &mut [u8],
) -> Result<()> {
    if out.is_empty() {
        return Ok(());
    }
    let layout = map_runs(cluster_size, runs, 0, reader.total_size())?;
    let map = StreamMap::new(layout.allocated, layout.end, layout.end, layout.extents);
    map.read_exact_at(reader, logical_offset, out)
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn fixup_record(rec: &mut [u8]) -> Result<Range<usize>> {
    const FILE_HEADER: usize = 42;
    if rec.len() < FIXUP_STRIDE || rec.len() % FIXUP_STRIDE != 0 {
        return Err(invalid("Invalid FILE record length"));
    }
    let usa_offset = usize::from(u16_at(rec, 4));
    let usa_count = usize::from(u16_at(rec, 6));
    let first_attr = usize::from(u16_at(rec, 20));
    let used = u32_at(rec, 24) as usize;
    let allocated = u32_at(rec, 28) as usize;
    let usa_end = usa_offset + usa_count * 2;
    if usa_offset < FILE_HEADER || usa_offset % 2 != 0
        || usa_count != rec.len() / FIXUP_STRIDE + 1
        || usa_end > FIXUP_STRIDE - 2 || usa_end > first_attr
    {
        return Err(invalid("Invalid FILE update sequence array placement or count"));
    }
    if allocated != rec.len() || used > allocated || used % 8 != 0
        || first_attr % 8 != 0 || first_attr + 4 > used
    {
        return Err(invalid("Invalid FILE record bounds or first attribute offset"));
    }

    let sequence = u16_at(rec, usa_offset);
    if sequence == 0 || sequence == u16::MAX {
        return Err(invalid("Invalid FILE update sequence number"));
    }
    for i in 1..usa_count {
        let trailer = i * FIXUP_STRIDE - 2;
        if u16_at(rec, trailer) != sequence {
            return Err(RescueError::InvalidFilesystem(format!(
                "Torn FILE record at byte {trailer}: update sequence mismatch"
            )));
        }
    }
    for i in 1..usa_count {
        let trailer = i * FIXUP_STRIDE - 2;
        let original = u16_at(rec, usa_offset + 2 * i).to_le_bytes();
        rec[trailer..trailer + 2].copy_from_slice(&original);
    }
    Ok(first_attr..used)
}

fn check_attribute_payload(attr: &[u8], header: usize, payload: usize) -> Result<()> {
    if payload < header || payload > attr.len() {
        return Err(invalid("Attribute payload starts outside its record"));
    }
    let name_length = usize::from(attr[9]) * 2;
    if name_length != 0 {
        let name_offset = usize::from(u16_at(attr, 10));
        if name_offset < header || name_offset % 2 != 0 || name_offset + name_length > payload {
            return Err(invalid("Attribute name exceeds its bounds or overlaps the payload"));
        }
    }
    Ok(())
}

fn resident_value(attr: &[u8]) -> Result<&[u8]> {
    if attr.len() < 24 {
        return Err(invalid("Truncated resident attribute header"));
    }
    let length = u32_at(attr, 16) as usize;
    let offset = usize::from(u16_at(attr, 20));
    check_attribute_payload(attr, 24, offset)?;
    // Bound the value by the attribute, including on 32-bit builds.
    attr[offset..].get(..length).ok_or_else(|| invalid("Resident value exceeds its attribute"))
}

// Size fields describe the whole stream only on the fragment starting at VCN zero.
fn nonresident_map(attr: &[u8], boot: &NtfsBootSector, flags: u16) -> Result<Option<StreamMap>> {
    if attr.len() < 64 {
        return Err(invalid("Truncated nonresident attribute header"));
    }
    let first_vcn = u64_at(attr, 16);
    let last_vcn = u64_at(attr, 24);
    let sparse_or_compressed = flags & (STREAM_SPARSE | STREAM_COMPRESSED) != 0;
    let has_total_allocated = first_vcn == 0 && sparse_or_compressed;
    let header = if has_total_allocated { 72 } else { 64 };
    let pairs_offset = usize::from(u16_at(attr, 32));
    check_attribute_payload(attr, header, pairs_offset)?;
    let runs = parse_data_runs(&attr[pairs_offset..])?;
    if !sparse_or_compressed && runs.iter().any(|run| run.lcn.is_none()) {
        return Err(invalid("Sparse mapping in a stream without sparse or compression flags"));
    }
    let volume_bytes = boot.total_sectors * u64::from(boot.bytes_per_sector);
    let layout = map_runs(boot.cluster_size, &runs, first_vcn, Some(volume_bytes))?;
    let cluster_bytes = u64::from(boot.cluster_size);
    let empty_vcn_range = first_vcn == 0 && last_vcn == u64::MAX && runs.is_empty();
    if !empty_vcn_range && (first_vcn > last_vcn || runs.is_empty()
        || last_vcn.checked_add(1).and_then(|count| count.checked_mul(cluster_bytes)) != Some(layout.end))
    {
        return Err(invalid("Mapping pairs do not cover the declared VCN range"));
    }
    if first_vcn != 0 {
        return Ok(None);
    }

    let reserved = u64_at(attr, 40);
    let logical = u64_at(attr, 48);
    let initialized = u64_at(attr, 56);
    let allocated = if has_total_allocated { u64_at(attr, 64) } else { reserved };
    if reserved > i64::MAX as u64 || reserved % cluster_bytes != 0
        || allocated % cluster_bytes != 0 || allocated > reserved || allocated > volume_bytes
        || initialized > logical || logical > reserved || layout.end > reserved
        || logical > volume_bytes.max(layout.end)
        || layout.allocated > allocated || (layout.end == reserved && layout.allocated != allocated)
    {
        return Err(invalid("Inconsistent nonresident allocation, initialized length, or logical size"));
    }
    Ok(Some(StreamMap::new(allocated, initialized, logical, layout.extents)))
}

fn stream_flags_error(flags: u16, compression_unit: u8) -> Option<&'static str> {
    if flags & STREAM_ENCRYPTED != 0 {
        Some("NTFS encrypted data streams are unsupported")
    } else if flags & STREAM_COMPRESSED != 0 || (compression_unit != 0 && flags & STREAM_SPARSE == 0) {
        Some("NTFS compressed data streams are unsupported")
    } else if flags & !(STREAM_COMPRESSED | STREAM_ENCRYPTED | STREAM_SPARSE) != 0 {
        Some("The NTFS data stream has unsupported attribute flags")
    } else {
        None
    }
}

fn file_flags_error(flags: u32, is_dir: bool) -> Option<&'static str> {
    if flags & (FILE_REPARSE_POINT | FILE_OFFLINE) != 0 {
        Some("Reparse points and offline files are unsupported")
    } else if !is_dir && flags & FILE_ENCRYPTED != 0 {
        Some("NTFS encrypted files are unsupported")
    } else if !is_dir && flags & FILE_COMPRESSED != 0 {
        Some("NTFS compressed files are unsupported")
    } else {
        None
    }
}

fn parse_mft_record(rec: &mut [u8], boot: &NtfsBootSector) -> Result<Option<ParsedMftRecord>> {
    if !rec.starts_with(b"FILE") {
        return Ok(None);
    }
    let attribute_range = fixup_record(rec)?;
    let flags = u16_at(rec, 22);
    let in_use = flags & 0x01 != 0;
    let is_dir = flags & 0x02 != 0;
    // A reference to record 0 can have a nonzero sequence and is still an extension.
    let is_extension = u64_at(rec, 32) != 0;

    let mut name = None;
    let mut name_namespace = 2; // Prefer Win32 or POSIX over a DOS-only alias.
    let mut parent_id = 5;
    let mut modified_filetime = None;
    let mut data = None;
    let mut unsupported = None;
    let mut named_data = false;
    let mut remaining = &rec[attribute_range];

    loop {
        if remaining.len() < 4 {
            return Err(invalid("Missing FILE attribute end marker"));
        }
        let kind = u32_at(remaining, 0);
        if kind == ATTR_END {
            break;
        }
        if remaining.len() < 16 {
            return Err(invalid("Truncated attribute header"));
        }
        let length = u32_at(remaining, 4) as usize;
        if length < 16 || length % 8 != 0 || length > remaining.len() {
            return Err(invalid("Invalid attribute length within FILE bytes in use"));
        }
        let (attr, next) = remaining.split_at(length);
        remaining = next;
        let named = attr[9] != 0;
        let stream_flags = u16_at(attr, 12);

        let value = match attr[8] {
            0 => Some(resident_value(attr)?),
            1 => {
                let map = nonresident_map(attr, boot, stream_flags)?;
                if kind == ATTR_DATA && !named {
                    unsupported = unsupported.or(stream_flags_error(stream_flags, attr[34]));
                    if let Some(map) = map {
                        if data.replace(DataSource::NonResident(map)).is_some() {
                            return Err(invalid("Multiple base unnamed data streams in FILE record"));
                        }
                    } else {
                        unsupported = unsupported.or(Some("Unnamed data requires extension records"));
                    }
                }
                None
            }
            _ => return Err(invalid("Invalid resident/nonresident attribute form")),
        };

        match kind {
            ATTR_STANDARD_INFO => {
                let value = value.filter(|bytes| !named && bytes.len() >= 48)
                    .ok_or_else(|| invalid("Invalid standard information attribute"))?;
                let timestamp = u64_at(value, 8);
                modified_filetime = (timestamp != 0).then_some(timestamp);
                unsupported = unsupported.or(file_flags_error(u32_at(value, 32), is_dir));
            }
            ATTR_FILE_NAME => {
                let value = value.filter(|bytes| !named && bytes.len() >= 66)
                    .ok_or_else(|| invalid("Invalid filename attribute"))?;
                let count = usize::from(value[64]);
                let namespace = value[65];
                let filename = value[66..].get(..count * 2)
                    .filter(|bytes| !bytes.is_empty() && namespace <= 3)
                    .ok_or_else(|| invalid("Filename exceeds its declared value or has an invalid namespace"))?;
                if name.is_none() || (name_namespace == 2 && namespace != 2) {
                    let chars: Vec<u16> = filename.chunks_exact(2)
                        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                        .collect();
                    name = Some(String::from_utf16_lossy(&chars));
                    name_namespace = namespace;
                    parent_id = u64_at(value, 0) & 0x0000_FFFF_FFFF_FFFF;
                }
                unsupported = unsupported.or(file_flags_error(u32_at(value, 56), is_dir));
            }
            ATTR_DATA => {
                if named {
                    named_data = true;
                } else if let Some(bytes) = value {
                    unsupported = unsupported.or(stream_flags_error(stream_flags, 0));
                    if data.replace(DataSource::Resident(bytes.to_vec())).is_some() {
                        return Err(invalid("Multiple base unnamed data streams in FILE record"));
                    }
                }
            }
            ATTR_ATTRIBUTE_LIST => {
                unsupported = unsupported.or(Some("NTFS attribute list assembly is unsupported"));
            }
            ATTR_REPARSE_POINT => {
                unsupported = unsupported.or(Some("NTFS reparse points are unsupported"));
            }
            _ => {}
        }
    }

    let data = if let Some(reason) = unsupported {
        DataSource::Unsupported { reason, logical_size: data.as_ref().map_or(0, DataSource::logical_size) }
    } else if let Some(data) = data {
        data
    } else if is_dir && !named_data {
        DataSource::Empty
    } else {
        let reason = if named_data { "Only named NTFS data streams were found" } else { "Unnamed NTFS data stream is missing" };
        DataSource::Unsupported { reason, logical_size: 0 }
    };

    Ok(Some(ParsedMftRecord { in_use, is_dir, is_extension, name, parent_id, modified_filetime, data }))
}

/// Decodes a terminated mapping-pair sequence. A zero LCN field width is an explicit sparse run.
pub fn parse_data_runs(bytes: &[u8]) -> Result<Vec<DataRun>> {
    let mut runs = Vec::new();
    let mut remaining = bytes;
    let mut current_lcn = 0i64;
    while let Some((&header, tail)) = remaining.split_first() {
        if header == 0 {
            return Ok(runs);
        }

        let len_size = usize::from(header & 0x0F);
        let off_size = usize::from(header >> 4);
        if !(1..=8).contains(&len_size) || off_size > 8 {
            return Err(invalid("Invalid mapping-pair field width"));
        }
        let fields = tail.get(..len_size + off_size)
            .ok_or_else(|| invalid("Truncated mapping pair"))?;
        remaining = &tail[fields.len()..];

        let (len, off) = fields.split_at(len_size);
        let mut len_buf = [0u8; 8];
        len_buf[..len_size].copy_from_slice(len);
        let cluster_count = u64::from_le_bytes(len_buf);
        if cluster_count == 0 || cluster_count > i64::MAX as u64 {
            return Err(invalid("Invalid mapping-pair cluster count"));
        }

        let lcn = if off_size == 0 {
            None
        } else {
            let fill = if off[off_size - 1] & 0x80 != 0 { 0xFF } else { 0 };
            let mut off_buf = [fill; 8];
            off_buf[..off_size].copy_from_slice(off);
            let delta = i64::from_le_bytes(off_buf);
            current_lcn = current_lcn.checked_add(delta)
                .filter(|&lcn| lcn >= 0)
                .ok_or_else(|| invalid("Data run LCN delta overflows or becomes negative"))?;
            Some(current_lcn as u64)
        };
        runs.push(DataRun { lcn, cluster_count });
    }
    Err(invalid("Missing mapping-pair terminator"))
}
