//! Raw Windows drive/volume I/O, sector-aligned reads, and drive enumeration.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileIdInfo, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandleEx, GetLogicalDrives,
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, ReadFile, SetFilePointerEx,
    FILE_ATTRIBUTE_NORMAL, FILE_BEGIN, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
    DISK_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_PROPERTY_QUERY,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::{RescueError, Result};

/// Drive classification returned by Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Remote,
    CdRom,
    RamDisk,
    Unknown,
}

impl DriveKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fixed => "Local Disk",
            Self::Removable => "Removable / USB",
            Self::Remote => "Network Drive",
            Self::CdRom => "Optical Drive",
            Self::RamDisk => "RAM Disk",
            Self::Unknown => "Unknown",
        }
    }
}

/// Basic information about a mounted Windows volume/drive.
#[derive(Debug, Clone)]
pub struct DriveInfo {
    /// Drive letter, e.g., `'C'`.
    pub letter: char,
    /// Volume label if available.
    pub label: String,
    /// Filesystem name, e.g., `"NTFS"`, `"exFAT"`.
    pub filesystem: String,
    /// Total capacity in bytes.
    pub total_bytes: u64,
    /// Free space in bytes.
    pub free_bytes: u64,
    /// Windows drive type.
    pub kind: DriveKind,
    /// Whether the drive reports no seek penalty (typical of SSDs where TRIM applies).
    pub is_ssd_trim: Option<bool>,
}

/// Abstraction over a raw block device or disk image file.
pub trait RawReader: Send + Sync {
    /// Physical or logical sector size in bytes (typically 512 or 4096).
    fn sector_size(&self) -> u32;

    /// Total readable size in bytes, if known.
    fn total_size(&self) -> Option<u64>;

    /// Reads exact bytes starting at `offset` into `buf`.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()>;
}

/// Lists mounted Windows drives (e.g. `C:`, `D:`).
pub fn list_drives() -> Vec<DriveInfo> {
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();

    for idx in 0..26u32 {
        if (mask & (1 << idx)) == 0 {
            continue;
        }
        let letter = (b'A' + idx as u8) as char;
        let root_str = format!("{letter}:\\\0");
        let root_wide: Vec<u16> = root_str.encode_utf16().collect();

        let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_wide.as_ptr())) };
        let kind = match drive_type {
            2 => DriveKind::Removable,
            3 => DriveKind::Fixed,
            4 => DriveKind::Remote,
            5 => DriveKind::CdRom,
            6 => DriveKind::RamDisk,
            _ => DriveKind::Unknown,
        };

        // Skip optical/network drives by default as they aren't standard raw NTFS recovery targets.
        if matches!(kind, DriveKind::CdRom | DriveKind::Remote) {
            continue;
        }

        let mut label_buf = [0u16; 256];
        let mut fs_buf = [0u16; 64];
        let mut serial = 0u32;
        let mut max_comp = 0u32;
        let mut flags = 0u32;

        let ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root_wide.as_ptr()),
                Some(&mut label_buf),
                Some(&mut serial),
                Some(&mut max_comp),
                Some(&mut flags),
                Some(&mut fs_buf),
            )
        };

        let (label, filesystem) = if ok.is_ok() {
            (utf16_z_to_string(&label_buf), utf16_z_to_string(&fs_buf))
        } else {
            (String::new(), String::new())
        };

        let mut free_bytes_avail = 0u64;
        let mut total_bytes = 0u64;
        let mut total_free = 0u64;
        let _ = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(root_wide.as_ptr()),
                Some(&mut free_bytes_avail),
                Some(&mut total_bytes),
                Some(&mut total_free),
            )
        };

        let is_ssd_trim = probe_ssd_no_seek_penalty(letter);

        drives.push(DriveInfo {
            letter,
            label,
            filesystem,
            total_bytes,
            free_bytes: total_free,
            kind,
            is_ssd_trim,
        });
    }

    drives
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn open_raw_volume_handle(letter: char) -> Result<HANDLE> {
    open_volume_handle(&format!("\\\\.\\{letter}:"))
}

pub(crate) fn volume_guid(letter: char) -> Result<String> {
    let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    let mut guid = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut guid) }
        .map_err(|_| std::io::Error::last_os_error())?;
    Ok(utf16_z_to_string(&guid))
}

fn open_volume_handle(path: &str) -> Result<HANDLE> {
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // GENERIC_READ = 0x80000000
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0x8000_0000u32,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };

    match handle {
        Ok(h) if h != INVALID_HANDLE_VALUE => Ok(h),
        Ok(_) => Err(std::io::Error::last_os_error().into()),
        Err(e) => {
            if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                Err(RescueError::AccessDenied)
            } else {
                Err(std::io::Error::from_raw_os_error(e.code().0).into())
            }
        }
    }
}

fn probe_ssd_no_seek_penalty(letter: char) -> Option<bool> {
    let handle = open_raw_volume_handle(letter).ok()?;
    let _guard = HandleGuard(handle);

    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut desc = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut returned = 0u32;

    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some((&mut desc as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast()),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            Some(&mut returned),
            None,
        )
    };

    if ok.is_ok() && returned as usize >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() {
        Some(!desc.IncursSeekPenalty)
    } else {
        None
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

// SAFETY: Access to the underlying HANDLE is serialized through a Mutex in VolumeReader.
unsafe impl Send for VolumeReader {}
unsafe impl Sync for VolumeReader {}

/// Sector-aligned raw reader for a live Windows volume (`\\.\X:`).
pub struct VolumeReader {
    handle: Mutex<HANDLE>,
    sector_size: u32,
    total_size: Option<u64>,
}

impl Drop for VolumeReader {
    fn drop(&mut self) {
        if let Ok(h) = self.handle.lock() {
            if *h != INVALID_HANDLE_VALUE && !h.is_invalid() {
                unsafe {
                    let _ = CloseHandle(*h);
                }
            }
        }
    }
}

impl VolumeReader {
    /// Opens a Windows volume in read-only mode (requires Administrator privileges).
    pub fn open(letter: char) -> Result<Self> {
        Ok(Self::from_handle(open_raw_volume_handle(letter)?))
    }

    pub(crate) fn open_by_guid(guid: &str) -> Result<Self> {
        // CreateFile opens the volume itself when the GUID path has no trailing backslash.
        let handle = open_volume_handle(guid.trim_end_matches('\\'))?;
        Ok(Self::from_handle(handle))
    }

    fn from_handle(handle: HANDLE) -> Self {
        let (sector_size, total_size) = query_geometry(handle).unwrap_or((512, None));
        Self {
            handle: Mutex::new(handle),
            sector_size: sector_size.max(512),
            total_size,
        }
    }

    fn read_aligned_block(&self, aligned_offset: u64, buf: &mut [u8]) -> Result<()> {
        let guard = self
            .handle
            .lock()
            .map_err(|_| std::io::Error::other("Volume handle lock poisoned"))?;
        let handle = *guard;

        let mut new_pos = 0i64;
        unsafe {
            SetFilePointerEx(handle, aligned_offset as i64, Some(&mut new_pos), FILE_BEGIN)
                .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
        }

        let mut total_read = 0usize;
        while total_read < buf.len() {
            let mut bytes_read = 0u32;
            unsafe {
                ReadFile(
                    handle,
                    Some(&mut buf[total_read..]),
                    Some(&mut bytes_read),
                    None,
                )
                .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
            }
            if bytes_read == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "Unexpected EOF while reading raw volume",
                )
                .into());
            }
            total_read += bytes_read as usize;
        }
        Ok(())
    }
}

fn query_geometry(handle: HANDLE) -> Option<(u32, Option<u64>)> {
    let mut geom = DISK_GEOMETRY_EX::default();
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
            None,
            0,
            Some((&mut geom as *mut DISK_GEOMETRY_EX).cast()),
            std::mem::size_of::<DISK_GEOMETRY_EX>() as u32,
            Some(&mut returned),
            None,
        )
    };
    if ok.is_ok() {
        let bps = geom.Geometry.BytesPerSector;
        let size = geom.DiskSize as u64;
        Some((if bps > 0 { bps } else { 512 }, if size > 0 { Some(size) } else { None }))
    } else {
        None
    }
}

impl RawReader for VolumeReader {
    fn sector_size(&self) -> u32 {
        self.sector_size
    }

    fn total_size(&self) -> Option<u64> {
        self.total_size
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }

        let sector = self.sector_size as u64;
        let aligned_start = (offset / sector) * sector;
        let prefix = (offset - aligned_start) as usize;
        let total_needed = prefix + buf.len();
        let aligned_len = total_needed.div_ceil(sector as usize) * (sector as usize);

        // Read in up to 4 MiB aligned chunks to avoid huge temporary allocations.
        const MAX_CHUNK: usize = 4 * 1024 * 1024;
        let max_aligned_chunk = (MAX_CHUNK / sector as usize).max(1) * (sector as usize);

        if aligned_len <= max_aligned_chunk {
            let mut scratch = vec![0u8; aligned_len];
            self.read_aligned_block(aligned_start, &mut scratch)?;
            buf.copy_from_slice(&scratch[prefix..prefix + buf.len()]);
            return Ok(());
        }

        let mut dst_pos = 0usize;
        let mut cur_aligned_offset = aligned_start;
        let mut first_prefix = prefix;
        let mut scratch = vec![0u8; max_aligned_chunk];

        while dst_pos < buf.len() {
            let remaining_needed = first_prefix + (buf.len() - dst_pos);
            let chunk_len = remaining_needed
                .div_ceil(sector as usize)
                .saturating_mul(sector as usize)
                .min(max_aligned_chunk);

            self.read_aligned_block(cur_aligned_offset, &mut scratch[..chunk_len])?;

            let avail = chunk_len - first_prefix;
            let to_copy = avail.min(buf.len() - dst_pos);
            buf[dst_pos..dst_pos + to_copy]
                .copy_from_slice(&scratch[first_prefix..first_prefix + to_copy]);

            dst_pos += to_copy;
            cur_aligned_offset += chunk_len as u64;
            first_prefix = 0;
        }

        Ok(())
    }
}

/// Raw reader backed by a disk image file (`.img`) for safe testing and offline analysis.
pub struct ImageFileReader {
    file: Mutex<File>,
    sector_size: u32,
    total_size: u64,
}

#[derive(PartialEq, Eq)]
pub(crate) struct ImageIdentity {
    volume_serial: u64,
    file_id: [u8; 16],
    len: u64,
}

impl ImageFileReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_file(File::open(path)?)
    }

    pub(crate) fn open_pinned(path: &Path) -> Result<Self> {
        // Allow rename and replacement so they can be detected, but prevent in-place writes.
        let file = OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
            .open(path)?;
        Self::from_file(file)
    }

    fn from_file(file: File) -> Result<Self> {
        let total_size = file.metadata()?.len();
        Ok(Self {
            file: Mutex::new(file),
            sector_size: 512,
            total_size,
        })
    }

    pub(crate) fn identity(&self) -> Result<ImageIdentity> {
        let file = self
            .file
            .lock()
            .map_err(|_| std::io::Error::other("Image file lock poisoned"))?;
        let mut info = FILE_ID_INFO::default();
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(file.as_raw_handle()),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        }
        .map_err(|_| std::io::Error::last_os_error())?;
        if info.FileId.Identifier == [0; 16] {
            return Err(std::io::Error::other("The image filesystem returned no file ID").into());
        }
        Ok(ImageIdentity {
            volume_serial: info.VolumeSerialNumber,
            file_id: info.FileId.Identifier,
            len: self.total_size,
        })
    }
}

impl RawReader for ImageFileReader {
    fn sector_size(&self) -> u32 {
        self.sector_size
    }

    fn total_size(&self) -> Option<u64> {
        Some(self.total_size)
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let mut f = self
            .file
            .lock()
            .map_err(|_| std::io::Error::other("Image file lock poisoned"))?;
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(buf)?;
        Ok(())
    }
}
