//! Windows destination handles. Each output name is opened relative to a pinned parent.

use std::ffi::{c_void, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GETFINALPATHNAMEBYHANDLE_FLAGS, VOLUME_NAME_GUID, VOLUME_NAME_NT,
};

use crate::{RescueError, Result};

pub(crate) struct Destination {
    pub path: PathBuf,
    pub device: String,
    volume: String,
    pub max_component: usize,
    pub path_units: usize,
    pub max_file_size: u64,
    // Keep every ancestor open without delete sharing, even after opening the next one.
    ancestors: Vec<File>,
    missing: Vec<OsString>,
}

impl Destination {
    pub fn open(path: &Path) -> Result<Self> {
        if path.as_os_str().is_empty() {
            return Err(invalid("Select an output folder."));
        }
        let path = std::path::absolute(path)?;
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return Err(invalid("Use an absolute path to a local volume."));
        };
        match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
            Prefix::Verbatim(name) if volume_prefix(name) => {}
            _ => return Err(invalid("Use a local drive or volume GUID path.")),
        }
        if parts.next() != Some(Component::RootDir) {
            return Err(invalid("Use an absolute path to a local volume."));
        }

        let mut root = prefix.as_os_str().to_os_string();
        root.push(r"\");
        let root = OpenOptions::new()
            .access_mode(DIRECTORY_ACCESS)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(Path::new(&root))?;
        check_directory(&root)?;
        let (volume, mut path_units) = volume_of(&root).map_err(|e| {
            invalid(format!("Cannot identify the output volume: {e}"))
        })?;
        let device = device_of(&root).map_err(|e| {
            invalid(format!("Cannot identify the output volume device: {e}"))
        })?;
        let (max_component, max_file_size) = volume_limits(&root)?;
        let mut ancestors = vec![root];
        let mut missing = Vec::new();

        for part in parts {
            let Component::Normal(name) = part else {
                return Err(invalid("The output path contains an invalid component."));
            };
            validate_component(name, max_component)?;
            path_units += 1 + name.encode_wide().count();
            if path_units > MAX_PATH_UNITS {
                return Err(invalid("The output path exceeds the Windows path length limit."));
            }
            if missing.is_empty() {
                match open_child(ancestors.last().unwrap(), name, Child::Directory) {
                    Ok(dir) => {
                        check_directory(&dir)?;
                        ancestors.push(dir);
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(invalid(format!("Cannot open output folder {:?}: {e}", name)));
                    }
                }
            }
            missing.push(name.to_os_string());
        }

        Ok(Self {
            path, device, volume, max_component, path_units, max_file_size, ancestors, missing,
        })
    }

    pub fn existing_root(&self) -> Option<&File> {
        self.missing.is_empty().then(|| self.root())
    }

    pub fn root(&self) -> &File {
        self.ancestors.last().unwrap()
    }

    pub fn create_missing(&mut self) -> Result<()> {
        for name in std::mem::take(&mut self.missing) {
            let dir = create_directory(self.root(), &name).map_err(|e| {
                invalid(format!("Cannot reserve output folder {:?}: {e}", name))
            })?;
            self.ancestors.push(dir);
        }
        Ok(())
    }

    pub fn check_space(&self, bytes: u64) -> Result<()> {
        let path: Vec<u16> = self.volume.encode_utf16().chain([0]).collect();
        let mut available = 0;
        // Query the GUID rather than a drive letter that can be reassigned.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut available), None, None) }
            .map_err(|e| invalid(format!("Cannot check available output space: {e}")))?;
        if bytes > available {
            return Err(invalid(format!(
                "Recovery needs at least {bytes} bytes. The destination has {available} bytes available."
            )));
        }
        Ok(())
    }
}

fn volume_prefix(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.len() == 44 && name.to_ascii_lowercase().starts_with("volume{") && name.ends_with('}')
        && name[7..43].bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn device_of(dir: &File) -> io::Result<String> {
    let path = final_path(dir, VOLUME_NAME_NT)?;
    let path = path.to_string_lossy();
    let mut parts = path.splitn(4, '\\');
    if let (Some(""), Some(namespace), Some(device)) =
        (parts.next(), parts.next(), parts.next())
    {
        if namespace.eq_ignore_ascii_case("Device") && !device.is_empty() {
            return Ok(format!(r"\Device\{device}"));
        }
    }
    Err(io::Error::other("Windows returned no local NT volume device"))
}

pub(crate) const MAX_PATH_UNITS: usize = 32_766;

fn volume_of(dir: &File) -> io::Result<(String, usize)> {
    let path = final_path(dir, VOLUME_NAME_GUID)?;
    if let Some(Component::Prefix(prefix)) = Path::new(&path).components().next() {
        if matches!(prefix.kind(), Prefix::Verbatim(name) if volume_prefix(name)) {
            return Ok((format!("{}\\", prefix.as_os_str().to_string_lossy()), path.encode_wide().count()));
        }
    }
    Err(io::Error::other("Windows returned no local volume GUID"))
}

fn final_path(dir: &File, flags: GETFINALPATHNAMEBYHANDLE_FLAGS) -> io::Result<OsString> {
    let mut buf = vec![0; 512];
    loop {
        let n = unsafe { GetFinalPathNameByHandleW(HANDLE(dir.as_raw_handle()), &mut buf, flags) };
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n as usize >= buf.len() {
            buf.resize(n as usize + 1, 0);
            continue;
        }
        return Ok(OsString::from_wide(&buf[..n as usize]));
    }
}

fn volume_limits(dir: &File) -> Result<(usize, u64)> {
    let mut max_component = 0;
    let mut fs_name = [0; 32];
    unsafe {
        GetVolumeInformationByHandleW(
            HANDLE(dir.as_raw_handle()), None, None, Some(&mut max_component), None,
            Some(&mut fs_name),
        )
    }
    .map_err(|e| invalid(format!("Cannot query output filesystem limits: {e}")))?;
    if max_component == 0 {
        return Err(invalid("The output filesystem returned an invalid name limit."));
    }
    let length = fs_name.iter().position(|&unit| unit == 0).unwrap_or(fs_name.len());
    let name = String::from_utf16_lossy(&fs_name[..length]);
    let max_file_size = match name.as_str() {
        "FAT" | "FAT32" => u32::MAX as u64,
        _ => i64::MAX as u64,
    };
    Ok((max_component.min(255) as usize, max_file_size))
}

fn validate_component(name: &OsStr, max_component: usize) -> Result<()> {
    let wide: Vec<_> = name.encode_wide().collect();
    if wide.is_empty()
        || wide.len() > max_component
        || wide.iter().any(|&c| c < 32 || (c < 128 && b"<>:\"/\\|?*".contains(&(c as u8))))
        || matches!(wide.last(), Some(32 | 46))
        || is_device_name(&name.to_string_lossy())
    {
        return Err(invalid(format!("Invalid output path component {:?}", name)));
    }
    Ok(())
}

pub(crate) fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].into_iter().any(|prefix| {
            matches!(stem.strip_prefix(prefix), Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
        })
}

fn invalid(message: impl Into<String>) -> RescueError {
    RescueError::InvalidDestination(message.into())
}

fn check_directory(dir: &File) -> Result<()> {
    let attrs = dir.metadata()?.file_attributes();
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Err(invalid("Output folders must be ordinary directories. Junctions, mount points and other reparse points are blocked."));
    }
    Ok(())
}

pub(crate) fn occupied(parent: &File, name: &OsStr) -> io::Result<bool> {
    match open_child(parent, name, Child::Probe) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(true),
        // An unopenable entry can still occupy the name.
        Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 1920)) => Ok(true),
        Err(e) => Err(e),
    }
}

pub(crate) fn create_directory(parent: &File, name: &OsStr) -> Result<File> {
    let dir = open_child(parent, name, Child::NewDirectory)?;
    check_directory(&dir)?;
    Ok(dir)
}

pub(crate) const STAGE_PREFIX: &str = ".filerescue-stage-";

/// Owns an unpublished file. Renaming and cleanup both use the original handle.
pub(crate) struct StagedFile {
    pub file: File,
    published: bool,
}

impl StagedFile {
    pub fn create(parent: &File) -> io::Result<Self> {
        static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let serial = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
            let name = format!("{STAGE_PREFIX}{:08x}-{serial:016x}.tmp", std::process::id());
            match open_child(parent, OsStr::new(&name), Child::Stage) {
                Ok(file) => return Ok(Self { file, published: false }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "No available staging name"))
    }

    pub fn finalize(&self, expected_bytes: u64) -> io::Result<()> {
        if self.file.metadata()?.len() != expected_bytes {
            return Err(io::Error::other("Staged file length differs from the expected output length"));
        }
        self.file.sync_all()
    }

    pub fn publish(mut self, name: &OsStr) -> io::Result<()> {
        if validate_component(name, 255).is_err() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe output name"));
        }
        let mut info = RenameInformation {
            replace: 0,
            // A null root and a simple name rename within the file's existing parent.
            root: null_mut(),
            name_length: 0,
            name: [0; 258],
        };
        for (slot, unit) in info.name.iter_mut().zip(name.encode_wide()) {
            *slot = unit;
            info.name_length += size_of::<u16>() as u32;
        }
        set_file_information(&self.file, &mut info, FILE_RENAME_INFORMATION)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = set_file_information(&self.file, &mut 1u8, FILE_DISPOSITION_INFORMATION);
        }
    }
}

const FILE_RENAME_INFORMATION: u32 = 10;
const FILE_DISPOSITION_INFORMATION: u32 = 13;

#[repr(C)]
struct RenameInformation {
    replace: u32, // Zero for both ReplaceIfExists and the Flags union member.
    root: RawHandle,
    name_length: u32,
    name: [u16; 258],
}

fn set_file_information<T>(file: &File, info: &mut T, class: u32) -> io::Result<()> {
    let mut status_block = IoStatusBlock { status: 0, information: 0 };
    // The staging handle is synchronous and the information buffer lives through the call.
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(), &mut status_block, (info as *mut T).cast(), size_of::<T>() as u32, class,
        )
    };
    if status < 0 {
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32));
    }
    Ok(())
}

enum Child {
    Probe,
    Directory,
    NewDirectory,
    Stage,
}

const FILE_READ_ATTRIBUTES: u32 = 0x80;
const SYNCHRONIZE: u32 = 0x0010_0000;
const DIRECTORY_ACCESS: u32 = FILE_READ_ATTRIBUTES | SYNCHRONIZE | 0x20; // FILE_TRAVERSE

fn open_child(parent: &File, name: &OsStr, child: Child) -> io::Result<File> {
    // Single-component lookup is part of the containment boundary.
    if validate_component(name, 255).is_err() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe child name"));
    }
    const FILE_OPEN: u32 = 1;
    const FILE_CREATE: u32 = 2;
    const FILE_DIRECTORY_FILE: u32 = 1;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const OBJ_DONT_REPARSE: u32 = 0x1000;

    let probing = matches!(child, Child::Probe);
    let (access, disposition, options, share) = match child {
        Child::Probe => (FILE_READ_ATTRIBUTES | SYNCHRONIZE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, 7),
        Child::Directory => (DIRECTORY_ACCESS, FILE_OPEN, FILE_OPEN_REPARSE_POINT, 3),
        // FILE_DIRECTORY_FILE has a restricted set of compatible options.
        // OBJ_DONT_REPARSE and FILE_CREATE protect this single-component create.
        Child::NewDirectory => (DIRECTORY_ACCESS, FILE_CREATE, FILE_DIRECTORY_FILE, 3),
        Child::Stage => (
            0x4000_0000 | 0x0001_0000 | FILE_READ_ATTRIBUTES | SYNCHRONIZE, // GENERIC_WRITE | DELETE
            FILE_CREATE, FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT, 0,
        ),
    };

    let wide: Vec<u16> = name.encode_wide().collect();
    let len = (wide.len() * size_of::<u16>()) as u16;
    let mut name = UnicodeString { length: len, maximum_length: len, buffer: wide.as_ptr() };
    let attributes = ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root: parent.as_raw_handle(),
        name: &mut name,
        flags: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        security_descriptor: null(),
        security_qos: null(),
    };
    let mut handle = null_mut();
    let mut status_block = IoStatusBlock { status: 0, information: 0 };
    // All pointers remain valid for the call. FILE_CREATE has exclusive, no-replace semantics.
    let status = unsafe {
        NtCreateFile(
            &mut handle, access, &attributes, &mut status_block, null(), 0, share, disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT, null(), 0,
        )
    };
    const STATUS_REPARSE_POINT_ENCOUNTERED: i32 = 0xc000_050bu32 as i32;
    if probing && status == STATUS_REPARSE_POINT_ENCOUNTERED {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    if status < 0 {
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32));
    }
    // NtCreateFile returned a new owned handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root: RawHandle,
    name: *mut UnicodeString,
    flags: u32,
    security_descriptor: *const c_void,
    security_qos: *const c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: usize,
    information: usize,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtCreateFile(
        handle: *mut RawHandle,
        access: u32,
        attributes: *const ObjectAttributes,
        status_block: *mut IoStatusBlock,
        allocation: *const i64,
        file_attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        ea_len: u32,
    ) -> i32;

    fn RtlNtStatusToDosError(status: i32) -> u32;

    fn NtSetInformationFile(
        handle: RawHandle,
        status_block: *mut IoStatusBlock,
        info: *mut c_void,
        length: u32,
        class: u32,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr005_rejects_more_than_available_space() {
        let destination = Destination::open(&std::env::temp_dir()).unwrap();
        let error = destination.check_space(u64::MAX).unwrap_err();
        assert!(error.to_string().contains("bytes available"), "{error}");
    }
}
