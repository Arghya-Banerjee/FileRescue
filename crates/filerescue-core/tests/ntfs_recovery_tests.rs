mod support;

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use filerescue_core::{
    is_same_drive, list_drives, recover_items, scan_ntfs, validate_output_dir, DeletedFile,
    ImageFileReader, RawReader, RecoveryHealth, RecoverySummary, RescueError, Result, ScanResult,
    ScanSession, ScanSource, VolumeReader,
};

use support::{
    baseline_image, large_file_image, photo_payload, short_mapping_image, torn_record_image,
    MemoryReader, ScratchDir, CLUSTER_SIZE, LARGE_NAME, LARGE_OFFSET, NOTES, NOTES_ID, NOTES_NAME,
    PHOTO_FIRST_OFFSET, PHOTO_ID, PHOTO_NAME, PHOTO_SECOND_OFFSET, PHOTO_SIZE, RECYCLED_PATH,
    SECTOR_SIZE,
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
fn test_validate_output_dir_detects_same_drive() {
    assert!(is_same_drive(Some('C'), Path::new(r"C:\Recovered")));
    assert!(!is_same_drive(Some('C'), Path::new(r"D:\Recovered")));

    let err = validate_output_dir(Some('C'), Path::new(r"C:\Recovered"), false).unwrap_err();
    assert!(matches!(err, RescueError::InvalidDestination(_)));

    assert!(validate_output_dir(Some('C'), Path::new(r"C:\Recovered"), true).is_ok());
    assert!(validate_output_dir(Some('C'), Path::new(r"D:\Recovered"), false).is_ok());
    assert!(validate_output_dir(None, Path::new(r"C:\Recovered"), false).is_ok());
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

    let summary = session.recover(&ids, &out, false, &cancel, |_| {
        replace_image(&image_path, &scratch.path().join("previous.img"));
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
        let err = scan_ntfs(&reader, SOURCE_ROOT, &AtomicBool::new(false), |_| {
            panic!("MFT scan started with invalid boot geometry")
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
        let err = scan_ntfs(&MemoryReader::new(&image), SOURCE_ROOT, &AtomicBool::new(false), |_| {
            panic!("MFT scan started with invalid metadata")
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

// These tests specify the safe behavior for later roadmap items.
#[test]
#[ignore = "FR-004: the baseline fills missing mappings with zeros"]
fn pending_short_mapping_is_not_exported_as_complete() {
    let image = short_mapping_image();
    let reader = MemoryReader::new(&image);
    let scan = scan(&reader);
    assert_eq!(candidate(&scan, NOTES_ID).name, NOTES_NAME);

    if let Some(photo) = scan.deleted_items.iter().find(|item| item.id == PHOTO_ID as u64) {
        let scratch = ScratchDir::new();
        let outcome = recover_items(
            &reader,
            &[photo],
            scratch.path(),
            false,
            &AtomicBool::new(false),
            |_| {},
        );
        assert_rejected_export(outcome, &scratch.path().join(PHOTO_NAME));
    }
}

#[test]
#[ignore = "FR-004: the baseline accepts a mismatched update sequence"]
fn pending_torn_record_is_not_trusted() {
    let image = torn_record_image();
    let scan = scan(&MemoryReader::new(&image));
    assert_eq!(candidate(&scan, PHOTO_ID).name, PHOTO_NAME);
    assert!(
        scan.deleted_items.iter().all(|item| item.id != NOTES_ID as u64),
        "record 26 has a torn sector trailer and should not be reported as a normal candidate"
    );
}

#[test]
#[ignore = "FR-005: suffix exhaustion falls back to the occupied output name"]
fn pending_collision_limit_preserves_existing_output() {
    let image = baseline_image();
    let reader = MemoryReader::new(&image);
    let scan = scan(&reader);
    let scratch = ScratchDir::new();
    let original = scratch.path().join(NOTES_NAME);
    fs::write(&original, b"existing output").unwrap();
    for suffix in 1..=9999 {
        fs::write(scratch.path().join(format!("notes ({suffix}).txt")), b"").unwrap();
    }

    let _outcome = recover_items(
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
}

#[test]
#[ignore = "FR-006: a source read failure leaves the unfinished file at its final path"]
fn pending_interrupted_export_keeps_final_path_absent() {
    let image = large_file_image();
    let scan = scan(&MemoryReader::new(&image));
    let scratch = ScratchDir::new();
    let mut reader = MemoryReader::new(&image);
    let fault_offset = LARGE_OFFSET + 1024 * 1024;
    reader.unreadable = Some(fault_offset..fault_offset + SECTOR_SIZE);

    let outcome = recover_items(
        &reader,
        &[candidate(&scan, PHOTO_ID)],
        scratch.path(),
        false,
        &AtomicBool::new(false),
        |_| {},
    );
    assert_rejected_export(outcome, &scratch.path().join(LARGE_NAME));
}

#[test]
#[ignore = "FR-007: the baseline checks cancellation only between files"]
fn pending_cancel_during_only_file_stops_before_publish() {
    let image = large_file_image();
    let scan = scan(&MemoryReader::new(&image));
    let scratch = ScratchDir::new();
    let cancel = AtomicBool::new(false);
    let mut reader = MemoryReader::new(&image);
    reader.cancel_after_read = Some(&cancel);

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
    assert!(!scratch.path().join(LARGE_NAME).exists());
}

fn assert_rejected_export(outcome: Result<RecoverySummary>, final_path: &Path) {
    if let Ok(summary) = outcome {
        assert_eq!(summary.recovered_files, 0, "unsafe file was reported recovered");
        assert!(!summary.failed_items.is_empty(), "export failed without an explanation");
    }
    assert!(!final_path.exists(), "a failed export left a file at its final path");
}
