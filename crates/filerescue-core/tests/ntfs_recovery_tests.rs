mod support;

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use filerescue_core::{
    is_same_drive, list_drives, recover_items, recover_items_with_mode, scan_ntfs, validate_output_dir,
    ClusterAllocation, ContentVerification, DataSource, DeletedFile, ExtentSource, ImageFileReader, RawReader, RecoveryHealth, RecoveryMode,
    RecoveryStatus, RescueError, Result, ScanResult, ScanStage,
    ScanSession, ScanSource, StreamExtent, VolumeReader,
};

use support::{
    baseline_image, data_attribute_offset, fr008_large_bitmap_image, replace_resident_bitmap, large_file_image, photo_payload, record_offset,
    short_mapping_image, sparse_photo_image, torn_record_image,
    MemoryReader, ScratchDir, CLUSTER_SIZE, LARGE_NAME, LARGE_OFFSET, NOTES, NOTES_ID, NOTES_NAME,
    PHOTO_FIRST_OFFSET, PHOTO_ID, PHOTO_NAME, PHOTO_SECOND_OFFSET, PHOTO_SIZE, RECYCLED_PATH,
    RECORD_SIZE, SECTOR_SIZE,
};

const SOURCE_ROOT: &str = r"D:\";

fn scan(reader: &dyn RawReader) -> ScanResult {
    scan_ntfs(reader, SOURCE_ROOT, &AtomicBool::new(false), |_| {}).expect("scan fixture")
}

fn candidate(scan: &ScanResult, id: usize) -> &DeletedFile {
    scan.deleted_items
        .iter()
        .find(|item| item.id == id as u64)
        .unwrap_or_else(|| panic!("missing fixture record {id}"))
}

#[test]
fn fr005_same_volume_is_blocked_for_the_low_level_writer() {
    use std::path::{Component, Prefix};
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, QueryDosDeviceW};

    struct LiveFixture<'a> {
        image: MemoryReader<'a>,
        device: String,
    }

    impl RawReader for LiveFixture<'_> {
        fn sector_size(&self) -> u32 {
            self.image.sector_size()
        }

        fn live_volume_device(&self) -> Option<&str> {
            Some(&self.device)
        }

        fn total_size(&self) -> Option<u64> {
            self.image.total_size()
        }

        fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
            self.image.read_exact_at(offset, buf)
        }
    }

    let scratch = ScratchDir::new();
    let Some(Component::Prefix(prefix)) = scratch.path().components().next() else {
        panic!("the test temp directory must be on a local drive");
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter as char,
        _ => panic!("the test temp directory must be on a local drive"),
    };
    let mut drive_root = prefix.as_os_str().to_os_string();
    drive_root.push(r"\");
    let plain_root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    let mut guid = [0; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(plain_root.as_ptr()), &mut guid) }.unwrap();
    let len = guid.iter().position(|&c| c == 0).unwrap();
    let guid = String::from_utf16(&guid[..len]).unwrap();
    let name: Vec<u16> = guid[4..].trim_end_matches('\\').encode_utf16().chain([0]).collect();
    let mut device = [0; 1024];
    assert_ne!(unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut device)) }, 0);
    let len = device.iter().position(|&c| c == 0).unwrap();
    let device = String::from_utf16(&device[..len]).unwrap();
    let data = baseline_image();
    let reader = LiveFixture { image: MemoryReader::new(&data), device };
    let result = scan(&reader);

    let dest = scratch.path().join("blocked");
    let guid_dest = Path::new(&guid).join(dest.strip_prefix(Path::new(&drive_root)).unwrap());
    for path in [&dest, &guid_dest] {
        assert!(is_same_drive(Some(letter), path));
        assert!(matches!(
            validate_output_dir(Some(letter), path, false),
            Err(RescueError::InvalidDestination(_))
        ));
        let error = recover_items(
            &reader, &[candidate(&result, NOTES_ID)], path, false,
            &AtomicBool::new(false), |_| {},
        ).unwrap_err();
        assert!(error.to_string().contains("explicit approval"), "{error}");
    }
    assert!(!dest.exists());
}

#[test]
#[ignore = "optional Windows hardware smoke test"]
fn test_list_drives_returns_at_least_one_drive() {
    let drives = list_drives();
    assert!(!drives.is_empty(), "expected at least one mounted Windows drive");
}

#[test]
fn test_ntfs_scan_and_selective_recovery() {
    let scratch = ScratchDir::new();
    let image_path = scratch.path().join("baseline.img");
    let image = baseline_image();
    fs::write(&image_path, &image).unwrap();

    let reader = ImageFileReader::open(&image_path).unwrap();
    let cancel = AtomicBool::new(false);
    let mut final_progress = None;
    let scan = scan_ntfs(&reader, SOURCE_ROOT, &cancel, |progress| {
        final_progress = Some(progress);
    })
    .unwrap();

    assert!(!scan.cancelled);
    let candidates: Vec<_> = scan
        .deleted_items
        .iter()
        .map(|item| (item.id, item.name.as_str()))
        .collect();
    let expected: &[(u64, &str)] = &[
        (25, "Vacation"),
        (26, NOTES_NAME),
        (27, PHOTO_NAME),
        (28, "overwritten.bin"),
        (29, "$I999ABC.txt"),
        (30, "secret_plan.txt"),
    ];
    assert_eq!(candidates.as_slice(), expected);

    let progress = final_progress.expect("fixture scan should report progress");
    assert_eq!(
        (progress.records_scanned, progress.total_records, progress.deleted_found),
        (32, 32, 6)
    );
    println!("0.1.0 quick-scan baseline: 32 records visited, 6 candidates");

    let notes = candidate(&scan, NOTES_ID);
    assert_eq!(notes.path, r"D:\Photos\Vacation\notes.txt");
    assert_eq!(notes.health, RecoveryHealth::Good);

    let photo = candidate(&scan, PHOTO_ID);
    assert_eq!(photo.size_bytes, PHOTO_SIZE as u64);
    assert_eq!(photo.health, RecoveryHealth::Good);
    assert_eq!(candidate(&scan, 28).health, RecoveryHealth::Overwritten);
    assert_eq!(candidate(&scan, 30).path, RECYCLED_PATH);

    let out = scratch.path().join("out");
    let summary = recover_items(&reader, &[notes, photo], &out, true, &cancel, |_| {}).unwrap();
    assert_eq!(summary.recovered_files, 2);
    assert_eq!(summary.recovered_dirs, 0);
    assert_eq!(summary.total_bytes_written, (NOTES.len() + PHOTO_SIZE) as u64);
    assert!(matches!(&summary.outcomes[0].status, RecoveryStatus::Complete { path, bytes, .. }
        if path.as_path() == Path::new(r"Photos\Vacation\notes.txt") && *bytes == NOTES.len() as u64));
    assert!(summary.failed_items.is_empty());
    assert!(!summary.cancelled);

    let vacation = out.join("Photos").join("Vacation");
    assert_eq!(fs::read(vacation.join(NOTES_NAME)).unwrap().as_slice(), NOTES);
    assert_eq!(fs::read(vacation.join(PHOTO_NAME)).unwrap(), photo_payload());
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    assert_eq!(fs::read_dir(out.join("Photos")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(vacation).unwrap().count(), 2);
    assert_eq!(fs::read(&image_path).unwrap(), image);
}

#[test]
fn test_ordinary_output_collision_keeps_original() {
    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let scan = scan(&reader);
    let notes = candidate(&scan, NOTES_ID);
    let scratch = ScratchDir::new();

    let original = scratch.path().join(NOTES_NAME);
    fs::write(&original, b"existing output").unwrap();

    let summary = recover_items(
        &reader,
        &[notes],
        scratch.path(),
        false,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();

    assert_eq!(summary.recovered_files, 1);
    assert!(summary.failed_items.is_empty());
    assert_eq!(fs::read(original).unwrap().as_slice(), b"existing output");
    let recovered = fs::read(scratch.path().join("notes (1).txt")).unwrap();
    assert_eq!(recovered.as_slice(), NOTES);
}

#[test]
fn test_fixture_reader_reports_faults_at_the_requested_range() {
    let mut reader = MemoryReader::new(&[10, 20, 30, 40]);
    reader.unreadable = Some(2..3);
    let mut pair = [0; 2];

    reader.read_exact_at(0, &mut pair).unwrap();
    assert_eq!(pair, [10, 20]);
    assert!(reader.read_exact_at(1, &mut pair).is_err());
    assert!(reader.read_exact_at(3, &mut pair).is_err());

    let cancel = AtomicBool::new(false);
    reader.cancel_after_read = Some(&cancel);
    assert_eq!(pair, [10, 20]);
    reader.read_exact_at(3, &mut pair[..1]).unwrap();
    assert_eq!(pair[0], 40);
    assert!(cancel.load(Ordering::Relaxed));
}

#[test]
fn test_replaced_source_is_rejected() {
    let scratch = ScratchDir::new();
    let image_path = scratch.path().join("media.img");
    fs::write(&image_path, baseline_image()).unwrap();

    let cancel = AtomicBool::new(false);
    let session = ScanSession::scan(ScanSource::Image(image_path.clone()), &cancel, |_| {}).unwrap();
    assert!(session.items().iter().any(|item| item.id == PHOTO_ID as u64));

    replace_image(&image_path, &scratch.path().join("previous.img"));

    let ids = HashSet::from([PHOTO_ID as u64]);
    let out = scratch.path().join("out");
    let outcome = session.recover(&ids, &out, false, &cancel, |_| {});
    assert!(matches!(outcome, Err(RescueError::SourceChanged(_))));
    assert!(!out.exists(), "source verification must precede destination creation");

    let replacement = ScanSession::scan(ScanSource::Image(image_path), &cancel, |_| {}).unwrap();
    let summary = replacement.recover(&ids, &out, false, &cancel, |_| {}).unwrap();
    assert_eq!(summary.recovered_files, 1);
    assert_eq!(fs::read(out.join(PHOTO_NAME)).unwrap(), vec![0xa6; PHOTO_SIZE]);
}

#[test]
fn test_recovery_keeps_open_reader_if_path_changes_after_validation() {
    let scratch = ScratchDir::new();
    let image_path = scratch.path().join("media.img");
    fs::write(&image_path, baseline_image()).unwrap();

    let cancel = AtomicBool::new(false);
    let session = ScanSession::scan(ScanSource::Image(image_path.clone()), &cancel, |_| {}).unwrap();
    let ids = HashSet::from([PHOTO_ID as u64]);
    let out = scratch.path().join("out");

    let mut replaced = false;
    let summary = session.recover(&ids, &out, false, &cancel, |_| {
        if !replaced {
            replace_image(&image_path, &scratch.path().join("previous.img"));
            replaced = true;
        }
    }).unwrap();
    assert_eq!(summary.recovered_files, 1);
    assert_eq!(fs::read(out.join(PHOTO_NAME)).unwrap(), photo_payload());
}

fn replace_image(image_path: &Path, previous: &Path) {
    fs::rename(image_path, previous).unwrap();
    let mut image = baseline_image();
    image[PHOTO_FIRST_OFFSET..PHOTO_FIRST_OFFSET + CLUSTER_SIZE].fill(0xa6);
    image[PHOTO_SECOND_OFFSET..PHOTO_SECOND_OFFSET + PHOTO_SIZE - CLUSTER_SIZE].fill(0xa6);
    fs::write(image_path, image).unwrap();
}

#[test]
fn fr003_rejects_bad_boot_geometry_before_reading_mft() {
    let invalid_fields: &[(usize, &[u8])] = &[
        (11, &[0, 1]),      // 256-byte sector
        (13, &[3]),         // Non-power-of-two sectors per cluster
        (40, &[0xff; 8]),  // Volume length overflow
        (48, &[0xff; 8]),  // MFT offset overflow
        (64, &[0x80]),      // Signed exponent -128
        (64, &[127]),       // Oversized positive record encoding
        (64, &[0xff]),      // Record smaller than a fixup stride
    ];
    for &(offset, value) in invalid_fields {
        let mut image = baseline_image();
        image[offset..offset + value.len()].copy_from_slice(value);
        let mut reader = MemoryReader::new(&image);
        reader.unreadable = Some(SECTOR_SIZE..image.len());
        let err = scan_ntfs(&reader, SOURCE_ROOT, &AtomicBool::new(false), |progress| {
            assert_eq!(progress.stage, ScanStage::Preparing, "MFT scan started with invalid boot geometry");
        }).unwrap_err();
        assert!(matches!(err, RescueError::InvalidFilesystem(_)), "boot byte {offset}: {err}");
    }
}

#[test]
fn fr003_accepts_4k_image_sectors_and_large_cluster_encoding() {
    let mut image = baseline_image();
    image[11..13].copy_from_slice(&4096_u16.to_le_bytes());
    image[13] = 1;
    let sectors = image.len() as u64 / 4096;
    image[40..48].copy_from_slice(&sectors.to_le_bytes());
    let result = scan(&MemoryReader::new(&image));
    assert_eq!(result.boot.bytes_per_sector, 4096);
    assert_eq!(candidate(&result, NOTES_ID).name, NOTES_NAME);

    image[11..13].copy_from_slice(&512_u16.to_le_bytes());
    image[13] = (-8_i8) as u8; // 256 sectors per cluster
    image[40..48].copy_from_slice(&2048_u64.to_le_bytes());
    let boot = filerescue_core::NtfsBootSector::parse(&image).unwrap();
    assert_eq!(boot.cluster_size, 128 * 1024);
}

#[test]
fn fr003_rejects_truncated_images_and_reports_failed_read_ranges() {
    let scratch = ScratchDir::new();
    let path = scratch.path().join("truncated.img");
    let mut image = baseline_image();
    image.pop();
    fs::write(&path, &image).unwrap();
    let reader = ImageFileReader::open(path).unwrap();
    let err = scan_ntfs(&reader, SOURCE_ROOT, &AtomicBool::new(false), |_| {}).unwrap_err();
    assert!(matches!(err, RescueError::InvalidFilesystem(message) if message.contains("source contains")));

    let last = image.len() as u64 - 1;
    let mut tail = [0; 2];
    reader.read_exact_at(last, &mut tail[..1]).unwrap();
    assert_eq!(tail[0], *image.last().unwrap());
    let err = reader.read_exact_at(last, &mut tail).unwrap_err();
    assert!(matches!(err, RescueError::ReadRange { offset, length: 2, source }
        if offset == last && source.kind() == std::io::ErrorKind::UnexpectedEof));

    let image = baseline_image();
    let mut reader = MemoryReader::new(&image);
    let mft_offset = 4 * CLUSTER_SIZE;
    reader.unreadable = Some(mft_offset..mft_offset + SECTOR_SIZE);
    let err = scan_ntfs(&reader, SOURCE_ROOT, &AtomicBool::new(false), |_| {}).unwrap_err();
    assert!(matches!(err, RescueError::ReadRange { offset, length: 1024, source }
        if offset == mft_offset as u64 && source.kind() == std::io::ErrorKind::Other));
}

#[test]
fn fr003_checks_mft_size_vcn_and_physical_volume_bounds() {
    // The fixture's first MFT attribute is a resident filename followed by nonresident data.
    let mft_start = 4 * CLUSTER_SIZE;
    let first_attr = mft_start + 56;
    let baseline = baseline_image();
    let name_size = u32::from_le_bytes(baseline[first_attr + 4..first_attr + 8].try_into().unwrap());
    let data_attr = first_attr + name_size as usize;
    for (offset, value) in [
        (data_attr + 16, 1),                             // Base stream starts after VCN zero
        (data_attr + 24, u64::MAX),                      // Last VCN arithmetic overflow
        (data_attr + 48, 9 * CLUSTER_SIZE as u64),       // MFT stream exceeds its mapped bytes
        (data_attr + 48, 8 * CLUSTER_SIZE as u64 - 1),   // Partial MFT record
        (40, 11 * (CLUSTER_SIZE / SECTOR_SIZE) as u64), // MFT run crosses the declared volume
    ] {
        let mut image = baseline.clone();
        image[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        let err = scan_ntfs(&MemoryReader::new(&image), SOURCE_ROOT, &AtomicBool::new(false), |progress| {
            assert_eq!(progress.stage, ScanStage::Preparing, "MFT scan started with invalid metadata");
        }).unwrap_err();
        assert!(matches!(err, RescueError::InvalidFilesystem(_)), "metadata byte {offset}: {err}");
    }

    // Backing bytes exist for the photo, but its second run starts past the declared NTFS end.
    let mut image = baseline;
    image[40..48].copy_from_slice(&(40 * (CLUSTER_SIZE / SECTOR_SIZE) as u64).to_le_bytes());
    let result = scan(&MemoryReader::new(&image));
    assert_eq!(candidate(&result, NOTES_ID).name, NOTES_NAME);
    assert!(result.deleted_items.iter().all(|item| item.id != PHOTO_ID as u64));
}

#[test]
fn fr003_rejects_invalid_run_arithmetic() {
    use filerescue_core::ntfs::{parse_data_runs, read_from_runs};
    use filerescue_core::DataRun;

    assert!(parse_data_runs(&[0x11, 1, 0xff, 0]).is_err()); // Negative physical LCN
    let mut overflow = vec![0x81, 1];
    overflow.extend_from_slice(&i64::MAX.to_le_bytes());
    overflow.extend_from_slice(&[0x11, 1, 1, 0]);
    assert!(parse_data_runs(&overflow).is_err());

    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let run = DataRun { lcn: Some(u64::MAX), cluster_count: 1 };
    let sparse = DataRun { lcn: None, cluster_count: u64::MAX };
    let mut out = [0; 2];
    assert!(read_from_runs(&reader, CLUSTER_SIZE as u32, &[run], 0, &mut out).is_err());
    assert!(read_from_runs(&reader, CLUSTER_SIZE as u32, &[sparse], 0, &mut out).is_err());
    assert!(read_from_runs(&reader, CLUSTER_SIZE as u32, &[], u64::MAX, &mut out).is_err());
}

#[test]
#[ignore = "requires Administrator and a disposable mounted NTFS volume"]
fn fr003_live_volume_tail() {
    let drive = std::env::var("FILERESCUE_TEST_DRIVE").expect("set FILERESCUE_TEST_DRIVE");
    assert!(drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic());
    let expected_sector: u32 = std::env::var("FILERESCUE_TEST_LOGICAL_SECTOR")
        .expect("set FILERESCUE_TEST_LOGICAL_SECTOR").parse().unwrap();
    let reader = VolumeReader::open(drive.chars().next().unwrap().to_ascii_uppercase()).unwrap();
    let sector = reader.sector_size();
    assert_eq!(sector, expected_sector);
    let length = reader.total_size().unwrap();
    let mut boot = [0; 512];
    reader.read_exact_at(0, &mut boot).unwrap();
    let boot = filerescue_core::NtfsBootSector::parse(&boot).unwrap();
    assert_eq!(u32::from(boot.bytes_per_sector), sector);

    let mut aligned = vec![0; 2 * sector as usize];
    let tail_start = length - aligned.len() as u64;
    reader.read_exact_at(tail_start, &mut aligned).unwrap();
    let mut unaligned = vec![0; aligned.len() - 3];
    reader.read_exact_at(tail_start + 3, &mut unaligned).unwrap();
    assert_eq!(unaligned.as_slice(), &aligned[3..]);

    let mut last = [0; 1];
    reader.read_exact_at(length - 1, &mut last).unwrap();
    assert_eq!(Some(&last[0]), aligned.last());
    let err = reader.read_exact_at(length, &mut last).unwrap_err();
    assert!(matches!(err, RescueError::ReadRange { offset, length: 1, source }
        if offset == length && source.kind() == std::io::ErrorKind::UnexpectedEof));
    println!("Volume {drive}: {length} bytes, {sector}-byte logical sectors");
}

#[test]
fn fr004_short_mapping_is_not_exported_as_complete() {
    let image = short_mapping_image();
    let reader = MemoryReader::new(&image);
    let scan = scan(&reader);
    assert_eq!(candidate(&scan, NOTES_ID).name, NOTES_NAME);
    let photo = candidate(&scan, PHOTO_ID);
    assert_eq!(photo.health, RecoveryHealth::Unknown);
    let DataSource::NonResident(map) = &photo.data else { panic!("missing nonresident map") };
    assert_eq!(map.extents().last(), Some(&StreamExtent {
        logical: CLUSTER_SIZE as u64..PHOTO_SIZE as u64,
        source: ExtentSource::Missing,
    }));

    let scratch = ScratchDir::new();
    let summary = recover_items(
        &reader, &[photo], scratch.path(), false, &AtomicBool::new(false), |_| {},
    ).unwrap();
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(summary.total_bytes_written, 0);
    assert_eq!(summary.failed_items.len(), 1);
    assert!(summary.failed_items[0].1.contains("byte 4096 (4904 bytes)"));
    assert!(!scratch.path().join(PHOTO_NAME).exists());
}

#[test]
fn fr004_torn_record_is_not_trusted() {
    let first_trailer = torn_record_image();
    let mut second_trailer = baseline_image();
    second_trailer[record_offset(NOTES_ID) + RECORD_SIZE - 2] ^= 1;
    for image in [first_trailer, second_trailer] {
        let scan = scan(&MemoryReader::new(&image));
        assert_eq!(candidate(&scan, PHOTO_ID).name, PHOTO_NAME);
        assert!(scan.deleted_items.iter().all(|item| item.id != NOTES_ID as u64));
        assert_eq!(scan.rejected_records, 1);
        let (id, reason) = scan.first_rejection.unwrap();
        assert_eq!(id, NOTES_ID as u64);
        assert!(reason.contains("update sequence mismatch"), "{reason}");
    }
}

#[test]
fn fr004_rejects_attribute_ranges_outside_the_record_or_value() {
    let baseline = baseline_image();
    let record = record_offset(NOTES_ID);
    let data = data_attribute_offset(&baseline, NOTES_ID);
    let data_len = u32::from_le_bytes(baseline[data + 4..data + 8].try_into().unwrap()) as usize;
    let cases: &[(usize, &[u8], &str)] = &[
        (record + 4, &[54, 0], "update sequence array"),
        (record + 6, &[2, 0], "update sequence array"),
        (record + 20, &[57, 0], "first attribute offset"),
        (record + 24, &[56, 0, 0, 0], "FILE record bounds"),
        (record + 56 + 16, &[66, 0, 0, 0], "Filename exceeds"),
        (data + 4, &[16, 0, 0, 0], "Truncated resident attribute"),
        (data + 8, &[2], "Invalid resident/nonresident attribute form"),
        (data + 16, &[0xff; 4], "Resident value exceeds"),
        (data + 20, &[16, 0], "Attribute payload starts outside"),
        (data + data_len, &[0; 4], "Truncated attribute header"),
    ];
    for &(offset, value, expected) in cases {
        let mut image = baseline.clone();
        image[offset..offset + value.len()].copy_from_slice(value);
        let scan = scan(&MemoryReader::new(&image));
        assert_eq!(candidate(&scan, PHOTO_ID).name, PHOTO_NAME);
        assert!(scan.deleted_items.iter().all(|item| item.id != NOTES_ID as u64));
        let (id, reason) = scan.first_rejection.unwrap();
        assert_eq!(id, NOTES_ID as u64);
        assert!(reason.contains(expected), "{reason}");
    }
}

#[test]
fn fr004_rejects_malformed_mapping_pairs_and_vcn_coverage() {
    use filerescue_core::ntfs::{parse_data_runs, read_from_runs};
    use filerescue_core::DataRun;
    let invalid_pairs: &[&[u8]] = &[
        &[0x19, 1, 1, 0],
        &[0x11, 0, 1, 0],
        &[0x21, 1, 2],
        &[0x11, 1, 30],
    ];
    for pairs in invalid_pairs {
        assert!(parse_data_runs(pairs).is_err(), "{pairs:?}");
    }
    assert_eq!(
        parse_data_runs(&[0x11, 1, 40, 0x01, 1, 0x11, 1, 0xf6, 0]).unwrap(),
        [
            DataRun { lcn: Some(40), cluster_count: 1 },
            DataRun { lcn: None, cluster_count: 1 },
            DataRun { lcn: Some(30), cluster_count: 1 },
        ],
    );

    let baseline = baseline_image();
    let data = data_attribute_offset(&baseline, PHOTO_ID);
    let cases: &[(usize, &[u8], &str)] = &[
        (data + 24, &[3], "Mapping pairs do not cover"),
        (data + 32, &[56, 0], "Attribute payload starts outside"),
        (data + 56, &[0xff; 8], "Inconsistent nonresident allocation"),
        (data + 64, &[0x01, 1, 0], "without sparse or compression flags"),
        (data + 64, &[0x11, 2, 30, 0x11, 1, 1, 0], "overlap on disk"),
    ];
    for &(offset, value, expected) in cases {
        let mut image = baseline.clone();
        image[offset..offset + value.len()].copy_from_slice(value);
        let scan = scan(&MemoryReader::new(&image));
        assert_eq!(candidate(&scan, NOTES_ID).name, NOTES_NAME);
        assert!(scan.deleted_items.iter().all(|item| item.id != PHOTO_ID as u64));
        let (id, reason) = scan.first_rejection.unwrap();
        assert_eq!(id, PHOTO_ID as u64);
        assert!(reason.contains(expected), "{reason}");
    }

    let reader = MemoryReader::new(&baseline);
    let err = read_from_runs(&reader, CLUSTER_SIZE as u32, &[], 0, &mut [0xff; 2]).unwrap_err();
    assert!(matches!(err, RescueError::MissingStreamRange { offset: 0, length: 2 }));
}

#[test]
fn fr004_zeroes_only_sparse_and_uninitialized_bytes() {
    let initialized = 2 * CLUSTER_SIZE + 10;
    let image = sparse_photo_image(initialized);
    let mut reader = MemoryReader::new(&image);
    reader.unreadable = Some(PHOTO_SECOND_OFFSET + 10..PHOTO_SECOND_OFFSET + CLUSTER_SIZE);
    let scan = scan(&reader);
    let photo = candidate(&scan, PHOTO_ID);
    let DataSource::NonResident(map) = &photo.data else { panic!("missing nonresident map") };
    assert_eq!(photo.allocation.clusters, ClusterAllocation { free: 2, reused: 0, unknown: 0 });
    assert_eq!(photo.allocation.sparse_bytes, CLUSTER_SIZE as u64);
    assert_eq!(photo.allocation.uninitialized_bytes, (PHOTO_SIZE - initialized) as u64);
    assert_eq!(map.allocated_size(), 2 * CLUSTER_SIZE as u64);
    assert_eq!(map.initialized_size(), initialized as u64);
    assert_eq!(map.logical_size(), PHOTO_SIZE as u64);
    assert_eq!(
        map.extents().iter().map(|extent| extent.source).collect::<Vec<_>>(),
        [
            ExtentSource::Mapped { disk_offset: PHOTO_FIRST_OFFSET as u64 },
            ExtentSource::Sparse,
            ExtentSource::Mapped { disk_offset: PHOTO_SECOND_OFFSET as u64 },
            ExtentSource::Uninitialized,
        ],
    );

    let scratch = ScratchDir::new();
    let summary = recover_items(
        &reader, &[photo], scratch.path(), false, &AtomicBool::new(false), |_| {},
    ).unwrap();
    assert_eq!(summary.recovered_files, 1);
    assert_eq!(summary.total_bytes_written, PHOTO_SIZE as u64);
    assert!(summary.failed_items.is_empty());
    let payload = photo_payload();
    let mut expected = vec![0; PHOTO_SIZE];
    expected[..CLUSTER_SIZE].copy_from_slice(&payload[..CLUSTER_SIZE]);
    expected[2 * CLUSTER_SIZE..initialized].copy_from_slice(&payload[CLUSTER_SIZE..CLUSTER_SIZE + 10]);
    assert_eq!(fs::read(scratch.path().join(PHOTO_NAME)).unwrap(), expected);
}

#[test]
fn fr004_refuses_unsupported_streams_before_creating_outputs() {
    let baseline = baseline_image();
    let data = data_attribute_offset(&baseline, NOTES_ID);
    let filename = record_offset(25) + 56;
    let cases: &[(usize, usize, &[u8], &str)] = &[
        (NOTES_ID, data + 12, &[1, 0], "compressed"),
        (NOTES_ID, data + 12, &[0, 0x40], "encrypted"),
        (NOTES_ID, data, &[0xc0], "reparse"),
        (NOTES_ID, data, &[0x20], "attribute list"),
        (25, filename + 24 + 56, &[0, 4], "Reparse"),
    ];
    for &(id, offset, value, expected) in cases {
        let mut image = baseline.clone();
        image[offset..offset + value.len()].copy_from_slice(value);
        assert_unsupported(&image, id, expected);
    }

    let mut compressed = sparse_photo_image(PHOTO_SIZE);
    let compressed_data = data_attribute_offset(&compressed, PHOTO_ID);
    compressed[compressed_data + 12..compressed_data + 14].copy_from_slice(&0x8001_u16.to_le_bytes());
    compressed[compressed_data + 34] = 4;
    assert_unsupported(&compressed, PHOTO_ID, "compressed");

    let mut image = baseline.clone();
    image[data + 9] = 1;
    image[data + 10..data + 12].copy_from_slice(&24_u16.to_le_bytes());
    image[data + 16..data + 20].copy_from_slice(&1_u32.to_le_bytes());
    image[data + 20..data + 22].copy_from_slice(&32_u16.to_le_bytes());
    image[data + 24..data + 26].copy_from_slice(&u16::from(b'x').to_le_bytes());
    assert_unsupported(&image, NOTES_ID, "Only named");

    // The same named attribute alongside valid unnamed data leaves the main stream intact.
    let length = u32::from_le_bytes(image[data + 4..data + 8].try_into().unwrap()) as usize;
    let mut with_named = baseline;
    let named_start = data + length;
    let end = named_start + length;
    with_named[named_start..end].copy_from_slice(&image[data..named_start]);
    with_named[named_start + 14..named_start + 16].copy_from_slice(&2_u16.to_le_bytes());
    with_named[end..end + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let start = record_offset(NOTES_ID);
    let used = (end + 4 - start).next_multiple_of(8) as u32;
    with_named[start + 24..start + 28].copy_from_slice(&used.to_le_bytes());
    let result = scan(&MemoryReader::new(&with_named));
    assert!(matches!(&candidate(&result, NOTES_ID).data, DataSource::Resident(bytes) if bytes.as_slice() == NOTES));
}

fn assert_unsupported(image: &[u8], id: usize, reason: &str) {
    let reader = MemoryReader::new(image);
    let scan = scan(&reader);
    let entry = candidate(&scan, id);
    assert!(matches!(&entry.data, DataSource::Unsupported { .. }));
    assert_eq!(entry.health, RecoveryHealth::Unknown);
    let scratch = ScratchDir::new();
    let summary = recover_items(
        &reader, &[entry], scratch.path(), false, &AtomicBool::new(false), |_| {},
    ).unwrap();
    assert_eq!(summary.recovered_files + summary.recovered_dirs, 0);
    assert!(matches!(&summary.outcomes[0].status, RecoveryStatus::Skipped { reason: detail }
        if detail.contains(reason)));
    assert_eq!(summary.failed_items.len(), 1);
    assert!(summary.failed_items[0].1.contains(reason), "{:?}", summary.failed_items);
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn fr004_reports_unreadable_logical_and_physical_ranges() {
    let image = baseline_image();
    let mut reader = MemoryReader::new(&image);
    reader.unreadable = Some(PHOTO_SECOND_OFFSET..PHOTO_SECOND_OFFSET + SECTOR_SIZE);
    let scan = scan(&reader);
    let scratch = ScratchDir::new();
    let summary = recover_items(
        &reader, &[candidate(&scan, PHOTO_ID)], scratch.path(), false,
        &AtomicBool::new(false), |_| {},
    ).unwrap();
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(summary.failed_items.len(), 1);
    let message = &summary.failed_items[0].1;
    assert!(message.contains("Unreadable stream data at byte 4096 (4904 bytes)"), "{message}");
    assert!(message.contains(&format!("Source read at byte {PHOTO_SECOND_OFFSET}")), "{message}");
    assert!(message.contains("injected unreadable fixture range"), "{message}");
}

#[test]
fn fr004_preserves_declared_empty_streams() {
    let mut image = baseline_image();
    let data = data_attribute_offset(&image, NOTES_ID);
    image[data + 16..data + 20].fill(0);
    let reader = MemoryReader::new(&image);
    let scan = scan(&reader);
    let notes = candidate(&scan, NOTES_ID);
    assert!(matches!(&notes.data, DataSource::Resident(bytes) if bytes.is_empty()));
    let scratch = ScratchDir::new();
    let summary = recover_items(
        &reader, &[notes], scratch.path(), false, &AtomicBool::new(false), |_| {},
    ).unwrap();
    assert_eq!(summary.recovered_files, 1);
    assert_eq!(fs::metadata(scratch.path().join(NOTES_NAME)).unwrap().len(), 0);
}

#[test]
fn fr005_collision_limit_preserves_existing_output() {
    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let scan = scan(&reader);
    let scratch = ScratchDir::new();
    let original = scratch.path().join(NOTES_NAME);
    fs::write(&original, b"existing output").unwrap();
    for suffix in 1..=9999 {
        fs::write(scratch.path().join(format!("notes ({suffix}).txt")), b"").unwrap();
    }

    let outcome = recover_items(
        &reader,
        &[candidate(&scan, NOTES_ID)],
        scratch.path(),
        false,
        &AtomicBool::new(false),
        |_| {},
    );

    assert_eq!(
        fs::read(original).unwrap().as_slice(),
        b"existing output",
        "an occupied output name must never be truncated"
    );
    let summary = outcome.unwrap();
    assert_eq!(summary.recovered_files, 0);
    assert!(summary.failed_items[0].1.contains("9,999"));
}


#[test]
fn fr005_plans_reserved_names_and_case_file_folder_collisions() {
    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let result = scan(&reader);
    let template = candidate(&result, NOTES_ID);
    let item = |name: &str, path: &str, is_dir: bool| {
        let mut item = template.clone();
        item.name = name.into();
        item.path = path.into();
        item.is_dir = is_dir;
        item
    };
    let folder = item("Mixed", r"IMG:\Mixed", true);
    let nested = item("NUL.txt", r"IMG:\Mixed\NUL.txt", false);
    let file = item("mixed", r"IMG:\mixed", false);
    let named_stream = item("COM¹.log:stream", r"IMG:\COM¹.log:stream", false);
    let other_folder = item("MiXeD.", r"IMG:\MiXeD.", true);
    let scratch = ScratchDir::new();

    let summary = recover_items(
        &reader, &[&folder, &nested, &file, &named_stream, &other_folder],
        scratch.path(), true, &AtomicBool::new(false), |_| {},
    ).unwrap();
    assert!(summary.failed_items.is_empty(), "{:?}", summary.failed_items);
    assert_eq!(summary.recovered_dirs, 2);
    assert_eq!(summary.renamed_items.len(), 4);
    assert_eq!(fs::read(scratch.path().join(r"Mixed\_NUL.txt")).unwrap(), NOTES);
    assert_eq!(fs::read(scratch.path().join("mixed (1)")).unwrap(), NOTES);
    assert_eq!(fs::read(scratch.path().join("_COM¹.log_stream")).unwrap(), NOTES);
    assert!(scratch.path().join("MiXeD (2)").is_dir());
}

fn make_junction(base: &Path, link: &str, target: &str) {
    let output = std::process::Command::new("cmd.exe")
        .current_dir(base)
        .args(["/d", "/c", "mklink", "/j", link, target])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn fr005_rejects_junctions_in_destination_and_avoids_preexisting_output_junction() {
    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let result = scan(&reader);
    let notes = candidate(&result, NOTES_ID);
    let scratch = ScratchDir::new();
    let root = scratch.path().join("output");
    let outside = scratch.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    make_junction(scratch.path(), r"output\Photos", "outside");

    let error = recover_items(
        &reader, &[notes], &root.join(r"Photos\new"), true,
        &AtomicBool::new(false), |_| {},
    ).unwrap_err();
    assert!(matches!(error, RescueError::InvalidDestination(_)));

    let summary = recover_items(
        &reader, &[notes], &root, true, &AtomicBool::new(false), |_| {},
    ).unwrap();
    assert!(summary.failed_items.is_empty(), "{:?}", summary.failed_items);
    assert_eq!(fs::read(root.join(r"Photos (1)\Vacation\notes.txt")).unwrap(), NOTES);
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

#[test]
fn fr005_late_file_collision_never_truncates_the_winner() {
    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let result = scan(&reader);
    let scratch = ScratchDir::new();
    let path = scratch.path().join(NOTES_NAME);
    let summary = recover_items(
        &reader, &[candidate(&result, NOTES_ID)], scratch.path(), false,
        &AtomicBool::new(false), |progress| {
            if progress.bytes_written == 0 && progress.items_finished == 0 {
                fs::write(&path, b"other writer").unwrap();
            }
        },
    ).unwrap();
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(summary.failed_items.len(), 1);
    assert_eq!(fs::read(path).unwrap(), b"other writer");
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 1);
}

#[test]
fn fr005_late_junction_cannot_redirect_a_planned_folder() {
    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let result = scan(&reader);
    let scratch = ScratchDir::new();
    let root = scratch.path().join("out");
    let outside = scratch.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    let summary = recover_items(
        &reader, &[candidate(&result, NOTES_ID)], &root, true,
        &AtomicBool::new(false), |progress| {
            if progress.items_finished == 0 {
                make_junction(scratch.path(), r"out\Photos", "outside");
            }
        },
    ).unwrap();
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(summary.failed_items.len(), 1);
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

#[test]
fn fr005_plan_keeps_the_selection_root_and_names_after_review() {
    let scratch = ScratchDir::new();
    let image = scratch.path().join("fixture.img");
    fs::write(&image, baseline_image()).unwrap();
    let cancel = AtomicBool::new(false);
    let session = std::sync::Arc::new(
        ScanSession::scan(ScanSource::Image(image), &cancel, |_| {}).unwrap(),
    );
    let mut selected = HashSet::from([NOTES_ID as u64]);
    let destination = scratch.path().join("planned");
    let plan = session.plan_recovery(&selected, &destination, true).unwrap();
    selected.insert(PHOTO_ID as u64);
    assert!(!plan.requires_confirmation());
    assert_eq!(plan.destination(), destination.as_path());
    assert_eq!(plan.planned_bytes(), NOTES.len() as u64);
    assert!(!destination.exists());

    let summary = plan.recover(false, &cancel, |_| {}).unwrap();
    assert!(summary.failed_items.is_empty(), "{:?}", summary.failed_items);
    assert_eq!(summary.recovered_files, 1);
    assert_eq!(fs::read(destination.join(r"Photos\Vacation\notes.txt")).unwrap(), NOTES);
    assert!(!destination.join(r"Photos\Vacation\big_photo.bin").exists());
}

const FIRST_CHUNK: usize = 1024 * 1024;
const SECOND_CHUNK_OFFSET: usize = LARGE_OFFSET + FIRST_CHUNK;

#[test]
fn fr006_source_failure_cleans_staging() {
    let image = large_file_image();
    let scan = scan(&MemoryReader::new(&image));
    let scratch = ScratchDir::new();
    let mut reader = MemoryReader::new(&image);
    reader.unreadable = Some(SECOND_CHUNK_OFFSET..SECOND_CHUNK_OFFSET + SECTOR_SIZE);

    let summary = recover_items(
        &reader,
        &[candidate(&scan, PHOTO_ID)],
        scratch.path(),
        false,
        &AtomicBool::new(false),
        |_| {},
    ).unwrap();
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(summary.total_bytes_written, 0);
    assert!(matches!(&summary.outcomes[0].status, RecoveryStatus::Failed { reason }
        if reason.contains("Unreadable stream data at byte 1048576")));
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn fr006_salvage_publishes_only_the_readable_prefix() {
    let image = large_file_image();
    let result = scan(&MemoryReader::new(&image));
    let scratch = ScratchDir::new();
    let original = scratch.path().join(".filerescue-partial-large.bin.partial");
    fs::write(&original, b"existing salvage").unwrap();
    let mut reader = MemoryReader::new(&image);
    reader.unreadable = Some(SECOND_CHUNK_OFFSET..SECOND_CHUNK_OFFSET + SECTOR_SIZE);

    let summary = recover_items_with_mode(
        &reader, &[candidate(&result, PHOTO_ID)], scratch.path(), false,
        RecoveryMode::SalvageReadablePrefix, &AtomicBool::new(false), |_| {},
    ).unwrap();
    let RecoveryStatus::Partial { path, bytes, reason, sha256 } = &summary.outcomes[0].status else {
        panic!("expected partial output: {:?}", summary.outcomes);
    };
    assert_eq!(*sha256, fixture_sha256("bf63d8a95fcc2e64619813aae35fdcbe871fdd9264caa3f365eb3aed0f679129"));
    assert_eq!(path.as_path(), Path::new(".filerescue-partial-large (1).bin.partial"));
    assert_eq!(*bytes, FIRST_CHUNK as u64);
    assert!(reason.contains("Unreadable stream data at byte 1048576"), "{reason}");
    assert_eq!(fs::read(scratch.path().join(path)).unwrap().as_slice(), &image[LARGE_OFFSET..SECOND_CHUNK_OFFSET]);
    assert_eq!(fs::read(original).unwrap(), b"existing salvage");
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 2);
    assert!(!scratch.path().join(LARGE_NAME).exists());
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(summary.total_bytes_written, 0);
    assert_eq!(summary.bytes_committed, FIRST_CHUNK as u64);
}

#[test]
fn fr006_process_exit_leaves_only_a_staging_name() {
    const CHILD_OUTPUT: &str = "FILERESCUE_FR006_INTERRUPT_OUTPUT";
    if let Some(output) = std::env::var_os(CHILD_OUTPUT) {
        let image = large_file_image();
        let result = scan(&MemoryReader::new(&image));
        let mut reader = MemoryReader::new(&image);
        let interrupt = |offset| {
            if offset == SECOND_CHUNK_OFFSET as u64 {
                std::process::exit(86);
            }
        };
        reader.before_read = Some(&interrupt);
        let summary = recover_items(&reader, &[candidate(&result, PHOTO_ID)], Path::new(&output),
            false, &AtomicBool::new(false), |_| {}).unwrap();
        panic!("expected interruption during recovery: {summary:?}");
    }

    let scratch = ScratchDir::new();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fr006_process_exit_leaves_only_a_staging_name"])
        .env(CHILD_OUTPUT, scratch.path())
        .output().unwrap();
    assert_eq!(child.status.code(), Some(86), "{}\n{}",
        String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
    let entries: Vec<_> = fs::read_dir(scratch.path()).unwrap().map(|entry| entry.unwrap()).collect();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].file_name().to_string_lossy().starts_with(".filerescue-stage-"));
    assert_eq!(entries[0].metadata().unwrap().len(), FIRST_CHUNK as u64);
    assert!(!scratch.path().join(LARGE_NAME).exists());
}

#[test]
fn fr006_cancellation_prevents_publish_and_marks_remaining_items() {
    let image = large_file_image();
    let result = scan(&MemoryReader::new(&image));
    let scratch = ScratchDir::new();
    let cancel = AtomicBool::new(false);
    let mut reader = MemoryReader::new(&image);
    reader.cancel_after_read = Some(&cancel);
    let item = candidate(&result, PHOTO_ID);

    let summary = recover_items(&reader, &[item, item], scratch.path(), false, &cancel, |_| {}).unwrap();
    assert!(cancel.load(Ordering::Relaxed));
    assert!(summary.cancelled);
    assert_eq!(summary.outcomes.len(), 2);
    assert!(summary.outcomes.iter().all(|outcome| matches!(&outcome.status, RecoveryStatus::Cancelled)));
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn fr007_cancel_during_read_stops_before_writing_or_reading_again() {
    let image = large_file_image();
    let scan = scan(&MemoryReader::new(&image));
    let scratch = ScratchDir::new();
    let cancel = AtomicBool::new(false);
    let mut reader = MemoryReader::new(&image);
    reader.cancel_after_read = Some(&cancel);
    let check_cancel = |offset| {
        assert!(offset < SECOND_CHUNK_OFFSET as u64 || !cancel.load(Ordering::Relaxed),
            "started reading another chunk after cancellation");
    };
    reader.before_read = Some(&check_cancel);

    let summary = recover_items(
        &reader,
        &[candidate(&scan, PHOTO_ID)],
        scratch.path(),
        false,
        &cancel,
        |_| {},
    )
    .unwrap();

    assert!(cancel.load(Ordering::Relaxed), "the fixture did not request cancellation");
    assert!(summary.cancelled, "cancellation was ignored during the only file");
    assert_eq!(summary.recovered_files, 0);
    assert_eq!(summary.bytes_handled, FIRST_CHUNK as u64);
    assert_eq!(summary.bytes_written, 0);
    assert_eq!(summary.bytes_committed, 0);
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn fr007_cancel_after_staged_chunk_discards_it_in_salvage_mode() {
    let image = large_file_image();
    let result = scan(&MemoryReader::new(&image));
    let scratch = ScratchDir::new();
    let cancel = AtomicBool::new(false);
    let check_read = |offset| assert_eq!(offset, LARGE_OFFSET as u64, "started another source read");
    let mut reader = MemoryReader::new(&image);
    reader.before_read = Some(&check_read);

    let summary = recover_items_with_mode(
        &reader, &[candidate(&result, PHOTO_ID)], scratch.path(), false, RecoveryMode::SalvageReadablePrefix,
        &cancel, |progress| {
            if progress.bytes_written != 0 {
                assert_eq!(progress.bytes_written, FIRST_CHUNK as u64);
                assert_eq!(progress.bytes_committed, 0);
                cancel.store(true, Ordering::Relaxed);
            }
        },
    ).unwrap();
    assert!(matches!(&summary.outcomes[0].status, RecoveryStatus::Cancelled));
    assert_eq!(summary.bytes_written, FIRST_CHUNK as u64);
    assert_eq!(summary.bytes_committed, 0);
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn fr007_progress_distinguishes_discarded_writes_and_later_commits() {
    let image = large_file_image();
    let result = scan(&MemoryReader::new(&image));
    let baseline = baseline_image();
    let baseline_result = scan(&MemoryReader::new(&baseline));
    let notes = candidate(&baseline_result, NOTES_ID);
    let scratch = ScratchDir::new();
    let mut reader = MemoryReader::new(&image);
    reader.unreadable = Some(SECOND_CHUNK_OFFSET..SECOND_CHUNK_OFFSET + SECTOR_SIZE);
    let mut updates = Vec::new();
    let summary = recover_items(
        &reader, &[candidate(&result, PHOTO_ID), notes], scratch.path(), false,
        &AtomicBool::new(false), |progress| updates.push(progress),
    ).unwrap();
    assert!(updates.iter().any(|progress| progress.items_finished == 1
        && progress.bytes_written == FIRST_CHUNK as u64 && progress.bytes_committed == 0));
    let last = updates.last().unwrap();
    assert_eq!(last.items_finished, 2);
    assert_eq!(last.bytes_handled, FIRST_CHUNK as u64 + NOTES.len() as u64);
    assert_eq!(last.bytes_written, last.bytes_handled);
    assert_eq!(last.bytes_committed, NOTES.len() as u64);
    assert_eq!(summary.bytes_written, last.bytes_written);
    assert_eq!(summary.bytes_committed, last.bytes_committed);
    assert!(matches!(&summary.outcomes[0].status, RecoveryStatus::Failed { .. }));
    assert!(matches!(&summary.outcomes[1].status, RecoveryStatus::Complete { .. }));
    assert_eq!(fs::read(scratch.path().join(NOTES_NAME)).unwrap().as_slice(), NOTES);
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 1);
}

#[test]
fn fr007_scan_cancels_during_preparation_and_before_bitmap_io() {
    use std::sync::atomic::AtomicUsize;

    let image = baseline_image();
    for (stage, expected_reads) in [(ScanStage::Preparing, 0), (ScanStage::ReadingBitmap, 2)] {
        let reads = AtomicUsize::new(0);
        let count_read = |_| { reads.fetch_add(1, Ordering::Relaxed); };
        let mut reader = MemoryReader::new(&image);
        reader.before_read = Some(&count_read);
        let cancel = AtomicBool::new(false);
        let result = scan_ntfs(&reader, SOURCE_ROOT, &cancel, |progress| {
            if progress.stage == stage {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(&result, Err(RescueError::Cancelled)), "{stage:?}: {result:?}");
        assert_eq!(reads.load(Ordering::Relaxed), expected_reads);
    }
}

#[test]
fn fr007_scan_stops_after_an_inflight_mft_read_or_before_path_resolution() {
    let image = baseline_image();
    for stage in [ScanStage::ReadingRecords, ScanStage::ResolvingPaths] {
        let cancel = AtomicBool::new(false);
        let mft_read_armed = AtomicBool::new(false);
        let interrupt_read = |_| {
            if mft_read_armed.load(Ordering::Relaxed) {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let mut reader = MemoryReader::new(&image);
        reader.before_read = Some(&interrupt_read);
        let mut records = 0;
        let result = scan_ntfs(&reader, SOURCE_ROOT, &cancel, |progress| {
            records = progress.records_scanned;
            if progress.stage == stage {
                if stage == ScanStage::ReadingRecords {
                    mft_read_armed.store(true, Ordering::Relaxed);
                } else {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        }).unwrap();
        assert!(result.cancelled, "{stage:?}");
        assert!(result.deleted_items.is_empty(), "{stage:?}");
        assert_eq!(records, if stage == ScanStage::ReadingRecords { 0 } else { 32 });
    }
}


#[test]
fn fr008_exact_counts_find_an_isolated_reused_cluster() {
    let image = fr008_large_bitmap_image();
    let reader = MemoryReader::new(&image);
    let scan = scan(&reader);
    let item = candidate(&scan, PHOTO_ID);
    assert_eq!(item.health, RecoveryHealth::PartiallyOverwritten);
    assert_eq!(item.allocation.clusters, ClusterAllocation { free: 8195, reused: 1, unknown: 0 });
}

#[test]
fn fr008_unknown_and_reused_clusters_are_withheld_in_both_modes() {
    let mut image = baseline_image();
    replace_resident_bitmap(&mut image, &[0, 0, 0, 0x40, 0]);
    let reads = std::sync::atomic::AtomicUsize::new(0);
    let before_read = |_| { reads.fetch_add(1, Ordering::Relaxed); };
    let mut reader = MemoryReader::new(&image);
    reader.before_read = Some(&before_read);
    let scan = scan(&reader);
    let conflict = candidate(&scan, PHOTO_ID);
    let unknown = candidate(&scan, 28);
    assert_eq!(conflict.allocation.clusters, ClusterAllocation { free: 0, reused: 1, unknown: 2 });
    assert_eq!(unknown.health, RecoveryHealth::Unknown);
    assert_eq!(unknown.allocation.clusters.unknown, 1);
    reads.store(0, Ordering::Relaxed);

    let scratch = ScratchDir::new();
    let destination = scratch.path().join("withheld");
    for mode in [RecoveryMode::CompleteOnly, RecoveryMode::SalvageReadablePrefix] {
        let summary = recover_items_with_mode(
            &reader, &[conflict, unknown], &destination, false, mode,
            &AtomicBool::new(false), |_| {},
        ).unwrap();
        assert_eq!(summary.bytes_committed, 0);
        assert!(matches!(&summary.outcomes[0].status, RecoveryStatus::Skipped { reason }
            if reason.contains("allocated clusters")));
        assert!(matches!(&summary.outcomes[1].status, RecoveryStatus::Skipped { reason }
            if reason.contains("did not cover")));
    }
    assert_eq!(reads.load(Ordering::Relaxed), 0);
    assert!(!destination.exists());
}

#[test]
fn fr008_rechecks_live_allocation_after_the_scan() {
    struct LiveBitmap<'a> {
        reader: MemoryReader<'a>,
        reused: AtomicBool,
    }

    impl RawReader for LiveBitmap<'_> {
        fn sector_size(&self) -> u32 { self.reader.sector_size() }
        fn total_size(&self) -> Option<u64> { self.reader.total_size() }
        fn live_volume_device(&self) -> Option<&str> { Some("fr008-fixture-volume") }
        fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
            self.reader.read_exact_at(offset, buf)
        }

        fn live_allocation(&self, range: std::ops::Range<u64>, _: &AtomicBool) -> Result<ClusterAllocation> {
            let reused = u64::from(self.reused.load(Ordering::Relaxed));
            Ok(ClusterAllocation { free: range.end - range.start - reused, reused, unknown: 0 })
        }
    }

    let image = baseline_image();
    let reader = LiveBitmap { reader: MemoryReader::new(&image), reused: AtomicBool::new(false) };
    let scan = scan(&reader);
    let photo = candidate(&scan, PHOTO_ID);
    assert_eq!(photo.health, RecoveryHealth::Good);
    let scratch = ScratchDir::new();
    let output = scratch.path().join("live");
    let cancel = AtomicBool::new(false);
    let summary = recover_items(&reader, &[photo], &output, false, &cancel, |_| {
        reader.reused.store(true, Ordering::Relaxed);
    }).unwrap();
    assert!(matches!(&summary.outcomes[0].status, RecoveryStatus::Skipped { reason }
        if reason.contains("live LCN") && reason.contains("1 allocated")));
    assert_eq!(summary.bytes_handled, 0);
    assert!(!output.exists());

    reader.reused.store(false, Ordering::Relaxed);
    let summary = recover_items(&reader, &[photo], &output, false, &cancel, |_| {}).unwrap();
    assert_eq!(summary.recovered_files, 1);
    assert_eq!(fs::read(output.join(PHOTO_NAME)).unwrap(), photo_payload());
}

fn fixture_sha256(hex: &str) -> [u8; 32] {
    assert_eq!(hex.len(), 64);
    std::array::from_fn(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap())
}

#[test]
fn fr009_reports_original_hash_results_and_preserves_source_and_existing_output() {
    let original = fixture_sha256("4b81efbd205e7fb4e42bc0d72d9d7413642298735289d35a74c1755883bcc45c");
    let zeros = fixture_sha256("1631d7a5072e5527ca677bb4035bb86ab97976a30514b268e9b0bd91ac7100ee");
    let cancel = AtomicBool::new(false);
    for zeroed in [false, true] {
        let mut image = baseline_image();
        if zeroed {
            image[PHOTO_FIRST_OFFSET..PHOTO_FIRST_OFFSET + CLUSTER_SIZE].fill(0);
            image[PHOTO_SECOND_OFFSET..PHOTO_SECOND_OFFSET + PHOTO_SIZE - CLUSTER_SIZE].fill(0);
        }

        let scratch = ScratchDir::new();
        let image_path = scratch.path().join("source.img");
        fs::write(&image_path, &image).unwrap();
        let output = scratch.path().join("output");
        fs::create_dir(&output).unwrap();
        fs::write(output.join(PHOTO_NAME), b"existing").unwrap();
        let session = ScanSession::scan(ScanSource::Image(image_path.clone()), &cancel, |_| {}).unwrap();
        let selected = HashSet::from([PHOTO_ID as u64, 28]);
        let summary = session.recover(&selected, &output, false, &cancel, |_| {}).unwrap();
        assert_eq!(summary.recovered_files, 1);
        assert_eq!(summary.bytes_committed, PHOTO_SIZE as u64);

        let photo = &summary.outcomes.iter().find(|outcome| outcome.item_id == PHOTO_ID as u64).unwrap().status;
        let RecoveryStatus::Complete { path, sha256: Some(digest), .. } = photo else {
            panic!("readable export should complete with a digest");
        };
        assert_eq!(*digest, if zeroed { zeros } else { original });
        let expected = if zeroed { ContentVerification::Mismatch } else { ContentVerification::Match };
        assert_eq!(photo.verify_original_sha256(&original), expected);
        assert_eq!(fs::read(output.join(path)).unwrap(), if zeroed { vec![0; PHOTO_SIZE] } else { photo_payload() });

        let conflict = &summary.outcomes.iter().find(|outcome| outcome.item_id == 28).unwrap().status;
        assert!(matches!(conflict, RecoveryStatus::Skipped { .. }));
        assert_eq!(conflict.verify_original_sha256(&original), ContentVerification::Unavailable);
        assert_eq!(fs::read(output.join(PHOTO_NAME)).unwrap(), b"existing");
        assert_eq!(fs::read_dir(&output).unwrap().count(), 2);
        assert_eq!(fs::read(&image_path).unwrap(), image);
    }
}

#[test]
#[ignore = "requires Administrator and a disposable mounted NTFS volume"]
fn fr008_live_storage_and_bitmap() {
    let drive = std::env::var("FILERESCUE_TEST_DRIVE").expect("set FILERESCUE_TEST_DRIVE");
    assert!(drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic());
    let reader = VolumeReader::open(drive.chars().next().unwrap().to_ascii_uppercase()).unwrap();
    let storage = reader.storage_capabilities();
    let allocation = reader.live_allocation(0..8, &AtomicBool::new(false)).unwrap();
    assert_eq!(allocation.unknown, 0);
    assert_eq!(allocation.free + allocation.reused, 8);
    println!("Volume {drive}: {} · {} · {allocation:?}", storage.trim_label(), storage.seek_label());
}

#[test]
#[ignore = "explicitly creates a disposable desktop smoke fixture"]
fn fr009_write_smoke_image() {
    let root = std::env::var_os("FILERESCUE_SMOKE_DIR").expect("set FILERESCUE_SMOKE_DIR");
    let root = Path::new(&root);
    fs::create_dir(root).expect("use a fresh fixture directory");
    fs::write(root.join("source.img"), baseline_image()).unwrap();
    fs::write(root.join(PHOTO_NAME), photo_payload()).unwrap();
    fs::create_dir(root.join("output")).unwrap();
    println!("Fixture directory: {}", root.display());
}
