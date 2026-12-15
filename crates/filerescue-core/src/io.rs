//! Raw Windows drive/volume I/O, sector-aligned reads, and drive enumeration.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION,
    ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileIdInfo, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandleEx, GetLogicalDrives,
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, QueryDosDeviceW, ReadFile,
    SetFilePointerEx,
    FILE_ATTRIBUTE_NORMAL, FILE_BEGIN, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageAccessAlignmentProperty, StorageDeviceSeekPenaltyProperty,
    StorageDeviceTrimProperty, DISK_GEOMETRY, FSCTL_ALLOW_EXTENDED_DASD_IO, FSCTL_GET_VOLUME_BITMAP,
    GET_LENGTH_INFORMATION, IOCTL_DISK_GET_DRIVE_GEOMETRY, IOCTL_DISK_GET_LENGTH_INFO,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::ntfs::count_allocated;
use crate::{check_cancel, ClusterAllocation, RescueError, Result};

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
    /// Storage properties reported by the device during drive enumeration.
    pub storage: StorageCapabilities,
}

/// Independent storage property observations for a live volume.
#[derive(Debug, Clone, Copy)]
pub struct StorageCapabilities {
    /// Windows reports whether the device incurs a seek penalty.
    pub seek_penalty: Option<bool>,
    /// The device reports whether TRIM is enabled. This is a device-wide observation.
    pub trim_enabled: Option<bool>,
    pub observed_at: SystemTime,
}

impl StorageCapabilities {
    pub fn seek_label(self) -> &'static str {
        match self.seek_penalty {
            Some(true) => "Seek penalty reported",
            Some(false) => "No seek penalty reported",
            None => "Seek penalty unknown",
        }
    }

    pub fn trim_label(self) -> &'static str {
        match self.trim_enabled {
            Some(true) => "Device TRIM enabled",
            Some(false) => "Device TRIM disabled",
            None => "Device TRIM unknown",
        }
    }
}

/// Abstraction over a raw block device or disk image file.
pub trait RawReader: Send + Sync {
    /// Logical transfer sector size in bytes, or a nominal size for byte-addressable readers.
    fn sector_size(&self) -> u32;

    /// Actual device logical sector size when the reader requires aligned transfers.
    fn device_sector_size(&self) -> Option<u32> {
        None
    }

    /// The pinned NT volume device name for live media. Reader adapters must forward it.
    /// Offline image and in-memory readers have no live volume device.
    fn live_volume_device(&self) -> Option<&str> {
        None
    }

    /// Refresh a live allocation range. Live reader adapters can forward the underlying query.
    /// The default implementation reports all requested clusters as unknown.
    fn live_allocation(&self, clusters: Range<u64>, cancel: &AtomicBool) -> Result<ClusterAllocation> {
        check_cancel(cancel)?;
        Ok(ClusterAllocation { unknown: clusters.end - clusters.start, ..Default::default() })
    }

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

        let handle = open_raw_volume_handle(letter).ok().map(HandleGuard);
        let storage = storage_capabilities(handle.as_ref().map(|guard| guard.0));

        drives.push(DriveInfo {
            letter,
            label,
            filesystem,
            total_bytes,
            free_bytes: total_free,
            kind,
            storage,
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

pub(crate) fn volume_device(guid: &str) -> Result<String> {
    let name = guid.strip_prefix(r"\\?\").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "Invalid volume GUID path")
    })?;
    let wide: Vec<u16> = name.trim_end_matches('\\').encode_utf16().chain([0]).collect();
    let mut target = [0; 1024];
    if unsafe { QueryDosDeviceW(PCWSTR(wide.as_ptr()), Some(&mut target)) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let target = utf16_z_to_string(&target);
    let device = target.trim_end_matches('\\');
    let mut parts = device.split('\\');
    if matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(""), Some(namespace), Some(name), None)
            if namespace.eq_ignore_ascii_case("Device") && !name.is_empty()
    ) {
        return Ok(device.to_owned());
    }
    Err(io::Error::other("Volume GUID has no direct NT device name").into())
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
                Err(native_io_error(e).into())
            }
        }
    }
}

fn storage_capabilities(handle: Option<HANDLE>) -> StorageCapabilities {
    StorageCapabilities {
        seek_penalty: handle.and_then(|handle| query_storage_flag(handle, StorageDeviceSeekPenaltyProperty)),
        trim_enabled: handle.and_then(|handle| query_storage_flag(handle, StorageDeviceTrimProperty)),
        observed_at: SystemTime::now(),
    }
}

// Both descriptors have two ULONG header fields followed by a BOOLEAN.
fn storage_flag(response: &[u8]) -> Option<bool> {
    let version = u32::from_le_bytes(response.get(..4)?.try_into().ok()?) as usize;
    let size = u32::from_le_bytes(response.get(4..8)?.try_into().ok()?) as usize;
    if version < 9 || size < version || size > response.len() {
        return None;
    }
    match response[8] {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn query_storage_flag(handle: HANDLE, property: STORAGE_PROPERTY_ID) -> Option<bool> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut response = [0u8; 12];
    let mut returned = 0;
    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(response.as_mut_ptr().cast()),
            response.len() as u32,
            Some(&mut returned),
            None,
        )
    }.ok()?;
    storage_flag(response.get(..returned as usize)?)
}

// Windows can round the starting LCN down and return a partial page with ERROR_MORE_DATA.
fn bitmap_page(response: &[u8], requested: Range<u64>) -> Option<(u64, u64)> {
    let start = u64::try_from(i64::from_le_bytes(response.get(..8)?.try_into().ok()?)).ok()?;
    let total = u64::try_from(i64::from_le_bytes(response.get(8..16)?.try_into().ok()?)).ok()?;
    let bits = response.get(16..)?;
    let end = start.checked_add(total.min(bits.len() as u64 * 8))?.min(requested.end);
    if requested.start < start || end <= requested.start {
        return None;
    }
    Some((end, count_allocated(bits, requested.start - start..end - start)))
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

const MAX_READ_CHUNK: usize = 4 * 1024 * 1024;

pub(crate) fn valid_sector_size(size: u32) -> bool {
    (512..=4096).contains(&size) && size.is_power_of_two()
}

fn native_io_error(error: windows::core::Error) -> io::Error {
    let code = error.code().0 as u32;
    // HRESULT_FROM_WIN32 stores the original Win32 error in the low 16 bits.
    let native = if code >> 16 == 0x8007 { code & 0xffff } else { code };
    io::Error::from_raw_os_error(native as i32)
}

fn checked_read_end(offset: u64, length: usize, limit: Option<u64>) -> io::Result<u64> {
    let end = offset
        .checked_add(length as u64)
        .filter(|&end| end <= i64::MAX as u64)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "read offset overflow"))?;
    if limit.is_some_and(|size| end > size) {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "read exceeds source length"));
    }
    Ok(end)
}

fn read_error(offset: u64, length: usize, source: io::Error) -> RescueError {
    RescueError::ReadRange { offset, length, source }
}

/// Retain byte ranges even for readers implemented outside this crate.
pub(crate) fn read_source(reader: &dyn RawReader, offset: u64, buf: &mut [u8]) -> Result<()> {
    checked_read_end(offset, buf.len(), reader.total_size())
        .map_err(|error| read_error(offset, buf.len(), error))?;
    reader.read_exact_at(offset, buf).map_err(|error| match error {
        RescueError::Io(source) => read_error(offset, buf.len(), source),
        other => other,
    })
}

#[derive(Clone, Copy)]
struct VolumeGeometry {
    logical_sector: u32,
    buffer_alignment: u32,
    length: u64,
}

// SAFETY: Access to the underlying HANDLE is serialized through a Mutex in VolumeReader.
unsafe impl Send for VolumeReader {}
unsafe impl Sync for VolumeReader {}

/// Sector-aligned raw reader for a live Windows volume.
pub struct VolumeReader {
    handle: Mutex<HandleGuard>,
    geometry: VolumeGeometry,
    device: String,
}

impl VolumeReader {
    /// Opens a Windows volume in read-only mode (requires Administrator privileges).
    pub fn open(letter: char) -> Result<Self> {
        Self::open_by_guid(&volume_guid(letter)?)
    }

    pub(crate) fn open_by_guid(guid: &str) -> Result<Self> {
        // CreateFile opens the volume itself when the GUID path has no trailing backslash.
        let device = volume_device(guid)?;
        let guard = HandleGuard(open_volume_handle(guid.trim_end_matches(std::path::MAIN_SEPARATOR))?);
        if !device.eq_ignore_ascii_case(&volume_device(guid)?) {
            return Err(RescueError::SourceChanged("the volume device changed while opening".into()));
        }
        Self::from_handle(guard, device)
    }

    pub fn storage_capabilities(&self) -> StorageCapabilities {
        let handle = self.handle.lock().ok();
        storage_capabilities(handle.as_ref().map(|guard| guard.0))
    }

    fn from_handle(guard: HandleGuard, device: String) -> Result<Self> {
        let handle = guard.0;
        let geometry = query_geometry(handle)?;
        // The read-only handle can now reach the final sectors. Our length check
        // applies to every request, including its rounded transfer window.
        let mut returned = 0;
        unsafe {
            DeviceIoControl(
                handle,
                FSCTL_ALLOW_EXTENDED_DASD_IO,
                None,
                0,
                None,
                0,
                Some(&mut returned),
                None,
            )
        }
        .map_err(native_io_error)?;
        Ok(Self { handle: Mutex::new(guard), geometry, device })
    }
}

fn query_geometry(handle: HANDLE) -> io::Result<VolumeGeometry> {
    let mut alignment = STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR::default();
    let alignment_size = std::mem::size_of_val(&alignment) as u32;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageAccessAlignmentProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut returned = 0;
    let alignment_result = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
            std::mem::size_of_val(&query) as u32,
            Some((&mut alignment as *mut STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR).cast()),
            alignment_size,
            Some(&mut returned),
            None,
        )
    };
    let (logical_sector, buffer_alignment) = match alignment_result {
        Ok(()) => {
            if returned < alignment_size || alignment.Size < alignment_size {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Incomplete storage alignment data"));
            }
            (alignment.BytesPerLogicalSector, alignment.BytesPerPhysicalSector)
        }
        Err(error) => {
            let error = native_io_error(error);
            // Some volume drivers expose only the older logical geometry query.
            if ![
                ERROR_INVALID_FUNCTION,
                ERROR_NOT_SUPPORTED,
                ERROR_INVALID_PARAMETER,
                ERROR_CALL_NOT_IMPLEMENTED,
            ]
            .iter()
            .any(|code| error.raw_os_error() == Some(code.0 as i32))
            {
                return Err(error);
            }
            let mut disk = DISK_GEOMETRY::default();
            unsafe { query_volume_info(handle, IOCTL_DISK_GET_DRIVE_GEOMETRY, &mut disk)? };
            (disk.BytesPerSector, 4096)
        }
    };
    let mut size = GET_LENGTH_INFORMATION::default();
    unsafe { query_volume_info(handle, IOCTL_DISK_GET_LENGTH_INFO, &mut size)? };
    if !valid_sector_size(logical_sector)
        || !buffer_alignment.is_power_of_two()
        || buffer_alignment < logical_sector
        || buffer_alignment as usize > MAX_READ_CHUNK
        || size.Length <= 0
        || size.Length as u64 % u64::from(logical_sector) != 0
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid raw volume geometry or length"));
    }
    Ok(VolumeGeometry { logical_sector, buffer_alignment, length: size.Length as u64 })
}

// Safety: the output type must match the IOCTL and allow every returned bit pattern.
unsafe fn query_volume_info<T>(handle: HANDLE, code: u32, info: &mut T) -> io::Result<()> {
    let size = std::mem::size_of_val(info) as u32;
    let mut returned = 0;
    unsafe {
        DeviceIoControl(handle, code, None, 0, Some((info as *mut T).cast()), size,
            Some(&mut returned), None)
    }
    .map_err(native_io_error)?;
    if returned < size {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Incomplete raw volume geometry or length"));
    }
    Ok(())
}

fn read_aligned_block(handle: HANDLE, offset: u64, buf: &mut [u8]) -> Result<()> {
    let length = buf.len();
    unsafe { SetFilePointerEx(handle, offset as i64, None, FILE_BEGIN) }
        .map_err(|error| read_error(offset, length, native_io_error(error)))?;

    let mut bytes_read = 0;
    unsafe { ReadFile(handle, Some(buf), Some(&mut bytes_read), None) }
        .map_err(|error| read_error(offset, length, native_io_error(error)))?;
    let bytes_read = bytes_read as usize;
    if bytes_read < length {
        return Err(read_error(
            offset + bytes_read as u64,
            length - bytes_read,
            io::Error::new(io::ErrorKind::UnexpectedEof, "short raw volume read"),
        ));
    }
    Ok(())
}

fn read_volume_range(
    geometry: VolumeGeometry,
    offset: u64,
    buf: &mut [u8],
    mut read_block: impl FnMut(u64, &mut [u8]) -> Result<()>,
) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let end = checked_read_end(offset, buf.len(), Some(geometry.length))
        .map_err(|error| read_error(offset, buf.len(), error))?;
    let sector = u64::from(geometry.logical_sector);
    let mut start = offset / sector * sector;
    // The known volume length is sector-aligned, so rounding up stays within it.
    let aligned_end = end.div_ceil(sector) * sector;
    let scratch_len = (aligned_end - start).min(MAX_READ_CHUNK as u64) as usize;
    let alignment = geometry.buffer_alignment as usize;
    let mut scratch = vec![0; scratch_len + alignment - 1];
    let padding = scratch.as_ptr().align_offset(alignment);
    let scratch = &mut scratch[padding..padding + scratch_len];

    let mut written = 0;
    let mut prefix = (offset - start) as usize;
    while start < aligned_end {
        let chunk_len = (aligned_end - start).min(scratch_len as u64) as usize;
        read_block(start, &mut scratch[..chunk_len])?;
        let copy_len = (chunk_len - prefix).min(buf.len() - written);
        buf[written..written + copy_len].copy_from_slice(&scratch[prefix..prefix + copy_len]);
        written += copy_len;
        start += chunk_len as u64;
        prefix = 0;
    }
    Ok(())
}

impl RawReader for VolumeReader {
    fn sector_size(&self) -> u32 {
        self.geometry.logical_sector
    }

    fn device_sector_size(&self) -> Option<u32> {
        Some(self.sector_size())
    }

    fn live_volume_device(&self) -> Option<&str> {
        Some(&self.device)
    }

    fn live_allocation(&self, clusters: Range<u64>, cancel: &AtomicBool) -> Result<ClusterAllocation> {
        let mut response = vec![0u8; 16 + 64 * 1024];
        let mut allocation = ClusterAllocation::default();
        let mut start = clusters.start;
        while start < clusters.end {
            check_cancel(cancel)?;
            let input = i64::try_from(start)
                .map_err(|_| io::Error::other("Volume bitmap cluster is outside the LCN range"))?;
            let mut returned = 0;
            {
                let handle = self.handle.lock()
                    .map_err(|_| io::Error::other("Volume handle lock poisoned"))?;
                let result = unsafe {
                    DeviceIoControl(
                        handle.0,
                        FSCTL_GET_VOLUME_BITMAP,
                        Some((&input as *const i64).cast()),
                        std::mem::size_of::<i64>() as u32,
                        Some(response.as_mut_ptr().cast()),
                        response.len() as u32,
                        Some(&mut returned),
                        None,
                    )
                };
                if let Err(error) = result {
                    let error = native_io_error(error);
                    if error.raw_os_error() != Some(ERROR_MORE_DATA.0 as i32) {
                        return Err(error.into());
                    }
                }
            }
            check_cancel(cancel)?;
            let Some((next, reused)) = response.get(..returned as usize)
                .and_then(|page| bitmap_page(page, start..clusters.end))
            else {
                allocation.unknown = clusters.end - start;
                break;
            };
            allocation.free += next - start - reused;
            allocation.reused += reused;
            start = next;
        }
        Ok(allocation)
    }

    fn total_size(&self) -> Option<u64> {
        Some(self.geometry.length)
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let handle = self.handle.lock()
            .map_err(|_| io::Error::other("Volume handle lock poisoned"))?;
        read_volume_range(self.geometry, offset, buf, |start, block| {
            read_aligned_block(handle.0, start, block)
        })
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
        if buf.is_empty() {
            return Ok(());
        }
        let length = buf.len();
        let with_range = |error| read_error(offset, length, error);
        checked_read_end(offset, length, Some(self.total_size)).map_err(with_range)?;
        let mut f = self.file.lock()
            .map_err(|_| io::Error::other("Image file lock poisoned"))
            .map_err(with_range)?;
        f.seek(SeekFrom::Start(offset)).map_err(with_range)?;
        f.read_exact(buf).map_err(with_range)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr003_volume_transfers_align_and_stop_at_the_tail() {
        for (logical, physical) in [(512, 512), (512, 4096), (4096, 4096)] {
            let length = MAX_READ_CHUNK as u64 + u64::from(logical);
            let geometry = VolumeGeometry { logical_sector: logical, buffer_alignment: physical, length };
            let mut out = vec![0; length as usize - 3];
            let mut calls = Vec::new();
            let expected_byte = |offset: u64| (offset % 251) as u8;
            read_volume_range(geometry, 3, &mut out, |offset, block| {
                assert_eq!(offset % u64::from(logical), 0);
                assert_eq!(block.len() % logical as usize, 0);
                assert_eq!(block.as_ptr() as usize % physical as usize, 0);
                assert!(offset + block.len() as u64 <= length);
                calls.push((offset, block.len()));
                for (i, byte) in block.iter_mut().enumerate() {
                    *byte = expected_byte(offset + i as u64);
                }
                Ok(())
            }).unwrap();
            assert_eq!(calls, [(0, MAX_READ_CHUNK), (MAX_READ_CHUNK as u64, logical as usize)]);
            assert!(out.iter().copied().eq((3..length).map(expected_byte)));

            let err = read_volume_range(geometry, length - 1, &mut [0; 2], |_, _| {
                panic!("out-of-bounds read reached the device")
            }).unwrap_err();
            assert!(matches!(err, RescueError::ReadRange { offset, length: 2, source }
                if offset == geometry.length - 1 && source.kind() == io::ErrorKind::UnexpectedEof));
        }
    }

    #[test]
    fn fr003_preserves_win32_error_codes() {
        let error = windows::core::Error::from_hresult(ERROR_ACCESS_DENIED.to_hresult());
        assert_eq!(native_io_error(error).raw_os_error(), Some(5));
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::*;

    #[test]
    fn fr008_seek_and_trim_states_are_independent() {
        let descriptor = |flag| [12, 0, 0, 0, 12, 0, 0, 0, flag, 0, 0, 0];
        let observed_at = SystemTime::now();
        let ssd = StorageCapabilities {
            seek_penalty: storage_flag(&descriptor(0)),
            trim_enabled: storage_flag(&descriptor(1)),
            observed_at,
        };
        let hdd = StorageCapabilities {
            seek_penalty: storage_flag(&descriptor(1)),
            trim_enabled: storage_flag(&descriptor(0)),
            observed_at,
        };
        let unknown = StorageCapabilities {
            trim_enabled: storage_flag(&descriptor(0)[..8]),
            ..ssd
        };
        assert_eq!((ssd.seek_label(), ssd.trim_label()), ("No seek penalty reported", "Device TRIM enabled"));
        assert_eq!((hdd.seek_label(), hdd.trim_label()), ("Seek penalty reported", "Device TRIM disabled"));
        assert_eq!((unknown.seek_label(), unknown.trim_label()), ("No seek penalty reported", "Device TRIM unknown"));
        assert_eq!(storage_flag(&descriptor(2)), None);
    }

    #[test]
    fn fr008_live_bitmap_pages_check_rounded_start_and_returned_coverage() {
        let mut page = 16_i64.to_le_bytes().to_vec();
        page.extend_from_slice(&11_i64.to_le_bytes());
        page.extend_from_slice(&[0b1000_0111, 0b1111_1101]);
        assert_eq!(bitmap_page(&page, 19..32), Some((27, 3)));
        assert_eq!(bitmap_page(&page[..17], 19..32), Some((24, 1)));
        assert_eq!(bitmap_page(&page, 15..20), None);
        assert_eq!(bitmap_page(&page, 27..30), None);
    }
}
