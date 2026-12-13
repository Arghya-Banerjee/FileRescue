//! NTFS Boot Sector, MFT, Data Run, $Bitmap, and Recycle Bin ($I/$R) parser.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::io::RawReader;
use crate::{DeletedFile, RecoveryHealth, RescueError, Result};

const ATTR_STANDARD_INFO: u32 = 0x10;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;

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
    /// Larger files stored across disk clusters via data runs.
    NonResident {
        runs: Vec<DataRun>,
        real_size: u64,
    },
    /// Directory or zero-byte entry with no `$DATA` attribute.
    Empty,
}

/// Parsed NTFS volume boot sector (`$Boot`).
#[derive(Debug, Clone, Copy)]
pub struct NtfsBootSector {
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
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
        let sectors_per_cluster = sector[13];
        if bytes_per_sector == 0 || !bytes_per_sector.is_power_of_two() || sectors_per_cluster == 0 {
            return Err(RescueError::InvalidFilesystem(
                "Invalid NTFS sector or cluster geometry".into(),
            ));
        }

        let cluster_size = (bytes_per_sector as u32) * (sectors_per_cluster as u32);
        let total_sectors = u64::from_le_bytes(sector[40..48].try_into().unwrap());
        let mft_lcn = u64::from_le_bytes(sector[48..56].try_into().unwrap());
        let raw_clusters_per_mft = sector[64] as i8;

        let mft_record_size = if raw_clusters_per_mft > 0 {
            (raw_clusters_per_mft as u32) * cluster_size
        } else if raw_clusters_per_mft < 0 {
            let shift = (-raw_clusters_per_mft) as u32;
            if shift >= 20 {
                return Err(RescueError::InvalidFilesystem(
                    "Invalid MFT record size shift".into(),
                ));
            }
            1u32 << shift
        } else {
            return Err(RescueError::InvalidFilesystem(
                "Zero MFT record size in boot sector".into(),
            ));
        };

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
    pub records_scanned: u64,
    pub total_records: u64,
    pub deleted_found: usize,
}

/// Result of scanning an NTFS volume.
#[derive(Debug)]
pub struct ScanResult {
    pub boot: NtfsBootSector,
    pub deleted_items: Vec<DeletedFile>,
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
    let mut boot_buf = [0u8; 512];
    reader.read_exact_at(0, &mut boot_buf)?;
    let boot = NtfsBootSector::parse(&boot_buf)?;

    let mft_start_offset = boot
        .mft_lcn
        .checked_mul(boot.cluster_size as u64)
        .ok_or_else(|| RescueError::InvalidFilesystem("MFT offset overflow".into()))?;

    let mut mft0_buf = vec![0u8; boot.mft_record_size as usize];
    reader.read_exact_at(mft_start_offset, &mut mft0_buf)?;
    let mft0 = parse_mft_record(&mut mft0_buf)?
        .ok_or_else(|| RescueError::InvalidFilesystem("Invalid $MFT record 0".into()))?;

    let mft_runs = match mft0.data {
        DataSource::NonResident { runs, real_size } => (runs, real_size),
        _ => {
            return Err(RescueError::InvalidFilesystem(
                "$MFT record 0 has no non-resident data runs".into(),
            ))
        }
    };

    let mft_total_bytes = mft_runs.1;
    let total_records = mft_total_bytes / (boot.mft_record_size as u64);

    // Try loading $Bitmap (MFT record 6) so we can report cluster overwrite health.
    let bitmap = load_bitmap(reader, &boot, &mft_runs.0).unwrap_or_default();

    // Map of MFT record ID -> (name, parent_id) for all directories (active & deleted)
    // so we can reconstruct full folder paths.
    let mut dir_tree: HashMap<u64, (String, u64)> = HashMap::new();
    let mut raw_deleted: Vec<(u64, ParsedMftRecord)> = Vec::new();
    // Deleted Recycle Bin $I files keyed by (parent_id, suffix) e.g. "ABC123.jpg"
    let mut recycle_info_map: HashMap<(u64, String), String> = HashMap::new();

    // Stream $MFT in batches of 512 records (~512 KiB per read) for high speed.
    const BATCH_RECORDS: usize = 512;
    let rec_size = boot.mft_record_size as usize;
    let mut batch_buf = vec![0u8; BATCH_RECORDS * rec_size];

    let mut record_id: u64 = 0;
    let mut mft_byte_offset: u64 = 0;
    let mut cancelled = false;

    while mft_byte_offset < mft_total_bytes {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }

        let remaining_bytes = (mft_total_bytes - mft_byte_offset) as usize;
        let to_read = remaining_bytes.min(batch_buf.len());
        let records_in_batch = to_read / rec_size;
        if records_in_batch == 0 {
            break;
        }

        read_from_runs(
            reader,
            boot.cluster_size,
            &mft_runs.0,
            mft_byte_offset,
            &mut batch_buf[..records_in_batch * rec_size],
        )?;

        for i in 0..records_in_batch {
            let start = i * rec_size;
            let rec_slice = &mut batch_buf[start..start + rec_size];

            if let Ok(Some(parsed)) = parse_mft_record(rec_slice) {
                if !parsed.is_extension {
                    if parsed.is_dir {
                        if let Some(ref name) = parsed.name {
                            dir_tree.insert(record_id, (name.clone(), parsed.parent_id));
                        }
                    }

                    // Skip NTFS system metafiles (records 0..24) unless they are user-visible.
                    if !parsed.in_use && record_id >= 24 {
                        if let Some(ref name) = parsed.name {
                            if name.starts_with("$I") && name.len() > 2 {
                                if let Some(orig_path) =
                                    read_recycle_info_original_path(reader, boot.cluster_size, &parsed.data)
                                {
                                    recycle_info_map
                                        .insert((parsed.parent_id, name[2..].to_string()), orig_path);
                                }
                            }
                        }
                        raw_deleted.push((record_id, parsed));
                    }
                }
            }

            record_id += 1;
        }

        mft_byte_offset += (records_in_batch * rec_size) as u64;

        on_progress(ScanProgress {
            records_scanned: record_id,
            total_records,
            deleted_found: raw_deleted.len(),
        });
    }

    let mut deleted_items = Vec::with_capacity(raw_deleted.len());
    for (id, rec) in raw_deleted {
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

        let size_bytes = match &rec.data {
            DataSource::Resident(bytes) => bytes.len() as u64,
            DataSource::NonResident { real_size, .. } => *real_size,
            DataSource::Empty => 0,
        };

        let health = if rec.is_dir || size_bytes == 0 {
            RecoveryHealth::Good
        } else {
            assess_health(&rec.data, &bitmap)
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
            cluster_size: boot.cluster_size,
            data: rec.data,
        });
    }

    Ok(ScanResult {
        boot,
        deleted_items,
        cancelled,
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

fn load_bitmap(reader: &dyn RawReader, boot: &NtfsBootSector, mft_runs: &[DataRun]) -> Result<Vec<u8>> {
    let rec_size = boot.mft_record_size as usize;
    let mut rec6 = vec![0u8; rec_size];
    read_from_runs(reader, boot.cluster_size, mft_runs, 6 * rec_size as u64, &mut rec6)?;
    let parsed = parse_mft_record(&mut rec6)?
        .ok_or_else(|| RescueError::InvalidFilesystem("Invalid $Bitmap record".into()))?;

    match parsed.data {
        DataSource::Resident(bytes) => Ok(bytes),
        DataSource::NonResident { runs, real_size } => {
            // Cap bitmap read at 256 MiB (covers up to 8 TiB at 4 KiB clusters).
            let max_bytes = real_size.min(256 * 1024 * 1024) as usize;
            let mut buf = vec![0u8; max_bytes];
            read_from_runs(reader, boot.cluster_size, &runs, 0, &mut buf)?;
            Ok(buf)
        }
        DataSource::Empty => Ok(Vec::new()),
    }
}

fn assess_health(data: &DataSource, bitmap: &[u8]) -> RecoveryHealth {
    match data {
        DataSource::Resident(_) | DataSource::Empty => RecoveryHealth::Good,
        DataSource::NonResident { runs, .. } => {
            if bitmap.is_empty() {
                return RecoveryHealth::Unknown;
            }
            let mut total_clusters = 0u64;
            let mut allocated_clusters = 0u64;

            for run in runs {
                let Some(start_lcn) = run.lcn else { continue };
                // Sample up to 4096 clusters per run to stay instantaneous on huge files.
                let step = (run.cluster_count / 4096).max(1);
                let mut idx = 0u64;
                while idx < run.cluster_count {
                    let lcn = start_lcn + idx;
                    let byte_idx = (lcn / 8) as usize;
                    let bit_idx = (lcn % 8) as u8;
                    if byte_idx < bitmap.len() {
                        total_clusters += 1;
                        if (bitmap[byte_idx] & (1 << bit_idx)) != 0 {
                            allocated_clusters += 1;
                        }
                    }
                    idx += step;
                }
            }

            if total_clusters == 0 {
                RecoveryHealth::Unknown
            } else if allocated_clusters == 0 {
                RecoveryHealth::Good
            } else if allocated_clusters < total_clusters {
                RecoveryHealth::PartiallyOverwritten
            } else {
                RecoveryHealth::Overwritten
            }
        }
    }
}

fn read_recycle_info_original_path(
    reader: &dyn RawReader,
    cluster_size: u32,
    data: &DataSource,
) -> Option<String> {
    let bytes: Vec<u8> = match data {
        DataSource::Resident(b) => b.clone(),
        DataSource::NonResident { runs, real_size } => {
            let len = (*real_size).min(4096) as usize;
            if len < 28 {
                return None;
            }
            let mut buf = vec![0u8; len];
            read_from_runs(reader, cluster_size, runs, 0, &mut buf).ok()?;
            buf
        }
        DataSource::Empty => return None,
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

/// Reads bytes from a list of NTFS data runs starting at `logical_offset`.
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
    let cs = cluster_size as u64;
    let mut cur_logical = 0u64;
    let mut out_pos = 0usize;

    for run in runs {
        let run_bytes = run.cluster_count.saturating_mul(cs);
        let run_end = cur_logical.saturating_add(run_bytes);

        if run_end <= logical_offset {
            cur_logical = run_end;
            continue;
        }

        let start_in_run = logical_offset.saturating_sub(cur_logical);
        let avail_in_run = run_bytes - start_in_run;
        let to_read = (out.len() - out_pos).min(avail_in_run as usize);

        match run.lcn {
            Some(lcn) => {
                let disk_offset = lcn.saturating_mul(cs).saturating_add(start_in_run);
                reader.read_exact_at(disk_offset, &mut out[out_pos..out_pos + to_read])?;
            }
            None => {
                // Sparse run: zero-fill.
                out[out_pos..out_pos + to_read].fill(0);
            }
        }

        out_pos += to_read;
        cur_logical = run_end;
        if out_pos >= out.len() {
            break;
        }
    }

    if out_pos < out.len() {
        // Zero-fill any tail beyond allocated runs (e.g. sparse trailing bytes).
        out[out_pos..].fill(0);
    }
    Ok(())
}

/// Applies the NTFS Update Sequence Array (fixup) and parses an MFT record.
fn parse_mft_record(rec: &mut [u8]) -> Result<Option<ParsedMftRecord>> {
    if rec.len() < 48 || &rec[0..4] != b"FILE" {
        return Ok(None);
    }

    let usa_offset = u16::from_le_bytes([rec[4], rec[5]]) as usize;
    let usa_count = u16::from_le_bytes([rec[6], rec[7]]) as usize;
    let first_attr_offset = u16::from_le_bytes([rec[20], rec[21]]) as usize;
    let flags = u16::from_le_bytes([rec[22], rec[23]]);
    let base_record_ref = u64::from_le_bytes(rec[32..40].try_into().unwrap()) & 0x0000_FFFF_FFFF_FFFF;

    // Apply NTFS fixup array so sector boundaries (510, 1022, ...) hold original bytes.
    if usa_count >= 1 && usa_offset + usa_count * 2 <= rec.len() {
        let usn = [rec[usa_offset], rec[usa_offset + 1]];
        for i in 1..usa_count {
            let sector_end = i * 512 - 2;
            if sector_end + 2 <= rec.len() && rec[sector_end..sector_end + 2] == usn {
                let fixup_pos = usa_offset + i * 2;
                rec[sector_end] = rec[fixup_pos];
                rec[sector_end + 1] = rec[fixup_pos + 1];
            }
        }
    }

    let in_use = (flags & 0x01) != 0;
    let is_dir = (flags & 0x02) != 0;
    let is_extension = base_record_ref != 0;

    let mut name: Option<String> = None;
    let mut name_namespace: u8 = 2; // Prefer Win32/POSIX over DOS 8.3 (namespace 2).
    let mut parent_id: u64 = 5;
    let mut modified_filetime: Option<u64> = None;
    let mut data = DataSource::Empty;

    let mut offset = first_attr_offset;
    while offset + 8 <= rec.len() {
        let attr_type = u32::from_le_bytes(rec[offset..offset + 4].try_into().unwrap());
        if attr_type == ATTR_END {
            break;
        }
        let attr_len = u32::from_le_bytes(rec[offset + 4..offset + 8].try_into().unwrap()) as usize;
        if attr_len < 16 || offset + attr_len > rec.len() {
            break;
        }

        let non_resident = rec[offset + 8] != 0;
        let attr_name_len = rec[offset + 9];

        match attr_type {
            ATTR_STANDARD_INFO if !non_resident && offset + 24 <= rec.len() => {
                let content_off =
                    u16::from_le_bytes([rec[offset + 20], rec[offset + 21]]) as usize;
                let abs = offset + content_off;
                if abs + 16 <= offset + attr_len {
                    let mod_ft = u64::from_le_bytes(rec[abs + 8..abs + 16].try_into().unwrap());
                    if mod_ft > 0 {
                        modified_filetime = Some(mod_ft);
                    }
                }
            }
            ATTR_FILE_NAME if !non_resident && offset + 24 <= rec.len() => {
                let content_len =
                    u32::from_le_bytes(rec[offset + 16..offset + 20].try_into().unwrap()) as usize;
                let content_off =
                    u16::from_le_bytes([rec[offset + 20], rec[offset + 21]]) as usize;
                let abs = offset + content_off;
                if content_len >= 66 && abs + 66 <= offset + attr_len {
                    let p_ref = u64::from_le_bytes(rec[abs..abs + 8].try_into().unwrap())
                        & 0x0000_FFFF_FFFF_FFFF;
                    let fname_len = rec[abs + 64] as usize;
                    let ns = rec[abs + 65];
                    let fname_bytes_end = abs + 66 + fname_len * 2;
                    if fname_bytes_end <= offset + attr_len {
                        // Prefer Win32 (1), Win32+DOS (3), or POSIX (0) over DOS-only (2).
                        if name.is_none() || (name_namespace == 2 && ns != 2) {
                            let mut u16s = Vec::with_capacity(fname_len);
                            for chunk in rec[abs + 66..fname_bytes_end].chunks_exact(2) {
                                u16s.push(u16::from_le_bytes([chunk[0], chunk[1]]));
                            }
                            name = Some(String::from_utf16_lossy(&u16s));
                            name_namespace = ns;
                            parent_id = p_ref;
                        }
                    }
                }
            }
            ATTR_DATA if attr_name_len == 0 => {
                if !non_resident && offset + 24 <= rec.len() {
                    let data_len =
                        u32::from_le_bytes(rec[offset + 16..offset + 20].try_into().unwrap()) as usize;
                    let data_off =
                        u16::from_le_bytes([rec[offset + 20], rec[offset + 21]]) as usize;
                    let abs = offset + data_off;
                    if abs + data_len <= offset + attr_len {
                        data = DataSource::Resident(rec[abs..abs + data_len].to_vec());
                    }
                } else if non_resident && offset + 56 <= rec.len() {
                    let runlist_off =
                        u16::from_le_bytes([rec[offset + 32], rec[offset + 33]]) as usize;
                    let real_size =
                        u64::from_le_bytes(rec[offset + 48..offset + 56].try_into().unwrap());
                    let abs_run = offset + runlist_off;
                    if abs_run <= offset + attr_len {
                        let runs = parse_data_runs(&rec[abs_run..offset + attr_len]);
                        data = DataSource::NonResident { runs, real_size };
                    }
                }
            }
            _ => {}
        }

        offset += attr_len;
    }

    Ok(Some(ParsedMftRecord {
        in_use,
        is_dir,
        is_extension,
        name,
        parent_id,
        modified_filetime,
        data,
    }))
}

/// Decodes NTFS variable-length Data Runs.
pub fn parse_data_runs(bytes: &[u8]) -> Vec<DataRun> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut current_lcn: i64 = 0;

    while pos < bytes.len() {
        let header = bytes[pos];
        pos += 1;
        if header == 0 {
            break;
        }

        let len_size = (header & 0x0F) as usize;
        let off_size = ((header >> 4) & 0x0F) as usize;

        if len_size == 0 || len_size > 8 || off_size > 8 || pos + len_size + off_size > bytes.len() {
            break;
        }

        let mut len_buf = [0u8; 8];
        len_buf[..len_size].copy_from_slice(&bytes[pos..pos + len_size]);
        let cluster_count = u64::from_le_bytes(len_buf);
        pos += len_size;

        let lcn = if off_size == 0 {
            None
        } else {
            let sign_byte = bytes[pos + off_size - 1];
            let is_negative = (sign_byte & 0x80) != 0;
            let mut off_buf = if is_negative { [0xFFu8; 8] } else { [0u8; 8] };
            off_buf[..off_size].copy_from_slice(&bytes[pos..pos + off_size]);
            let delta = i64::from_le_bytes(off_buf);
            pos += off_size;
            current_lcn = current_lcn.saturating_add(delta);
            if current_lcn < 0 {
                None
            } else {
                Some(current_lcn as u64)
            }
        };

        runs.push(DataRun { lcn, cluster_count });
    }

    runs
}
