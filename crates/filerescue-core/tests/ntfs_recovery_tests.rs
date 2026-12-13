use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use filerescue_core::{
    is_same_drive, list_drives, recover_items, scan_ntfs, validate_output_dir, ImageFileReader,
    RecoveryHealth, RescueError,
};

const SECTOR_SIZE: usize = 512;
const SECTORS_PER_CLUSTER: usize = 8;
const CLUSTER_SIZE: usize = SECTOR_SIZE * SECTORS_PER_CLUSTER; // 4096
const MFT_RECORD_SIZE: usize = 1024;
const MFT_LCN: usize = 4;

fn make_mft_record(
    in_use: bool,
    is_dir: bool,
    parent_id: u64,
    name: &str,
    resident_data: Option<&[u8]>,
    non_resident_runs: Option<(&[(u64, u64)], u64)>, // (lcn, count), real_size
) -> Vec<u8> {
    let mut rec = vec![0u8; MFT_RECORD_SIZE];
    rec[0..4].copy_from_slice(b"FILE");
    // USA offset = 48, USA count = 3 (1 USN + 2 sector fixups for 1024-byte record)
    rec[4..6].copy_from_slice(&48u16.to_le_bytes());
    rec[6..8].copy_from_slice(&3u16.to_le_bytes());

    let first_attr: u16 = 56;
    rec[20..22].copy_from_slice(&first_attr.to_le_bytes());

    let mut flags: u16 = 0;
    if in_use {
        flags |= 0x01;
    }
    if is_dir {
        flags |= 0x02;
    }
    rec[22..24].copy_from_slice(&flags.to_le_bytes());

    // USN = 0x1234
    rec[48..50].copy_from_slice(&0x1234u16.to_le_bytes());

    let mut pos = first_attr as usize;

    // $FILE_NAME (0x30)
    let name_u16: Vec<u16> = name.encode_utf16().collect();
    let fn_content_len = 66 + name_u16.len() * 2;
    let fn_attr_len = (24 + fn_content_len + 7) & !7;
    rec[pos..pos + 4].copy_from_slice(&0x30u32.to_le_bytes());
    rec[pos + 4..pos + 8].copy_from_slice(&(fn_attr_len as u32).to_le_bytes());
    rec[pos + 8] = 0; // resident
    rec[pos + 16..pos + 20].copy_from_slice(&(fn_content_len as u32).to_le_bytes());
    rec[pos + 20..pos + 22].copy_from_slice(&24u16.to_le_bytes());

    let cpos = pos + 24;
    rec[cpos..cpos + 8].copy_from_slice(&parent_id.to_le_bytes());
    rec[cpos + 64] = name_u16.len() as u8;
    rec[cpos + 65] = 1; // Win32 namespace
    for (i, ch) in name_u16.iter().enumerate() {
        rec[cpos + 66 + i * 2..cpos + 66 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
    }
    pos += fn_attr_len;

    // $DATA (0x80)
    if let Some(bytes) = resident_data {
        let attr_len = (24 + bytes.len() + 7) & !7;
        rec[pos..pos + 4].copy_from_slice(&0x80u32.to_le_bytes());
        rec[pos + 4..pos + 8].copy_from_slice(&(attr_len as u32).to_le_bytes());
        rec[pos + 8] = 0; // resident
        rec[pos + 16..pos + 20].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        rec[pos + 20..pos + 22].copy_from_slice(&24u16.to_le_bytes());
        rec[pos + 24..pos + 24 + bytes.len()].copy_from_slice(bytes);
        pos += attr_len;
    } else if let Some((runs, real_size)) = non_resident_runs {
        let mut encoded_runs = Vec::new();
        let mut prev_lcn: i64 = 0;
        for &(lcn, count) in runs {
            let delta = (lcn as i64) - prev_lcn;
            prev_lcn = lcn as i64;
            let len_bytes = count.to_le_bytes();
            let off_bytes = delta.to_le_bytes();
            // Use 2 bytes for length and 3 bytes for signed offset (covers up to 8M clusters).
            encoded_runs.push((3u8 << 4) | 2u8);
            encoded_runs.extend_from_slice(&len_bytes[..2]);
            encoded_runs.extend_from_slice(&off_bytes[..3]);
        }
        encoded_runs.push(0); // end of runlist

        let runlist_off: u16 = 64;
        let attr_len = (runlist_off as usize + encoded_runs.len() + 7) & !7;
        rec[pos..pos + 4].copy_from_slice(&0x80u32.to_le_bytes());
        rec[pos + 4..pos + 8].copy_from_slice(&(attr_len as u32).to_le_bytes());
        rec[pos + 8] = 1; // non-resident
        rec[pos + 32..pos + 34].copy_from_slice(&runlist_off.to_le_bytes());
        rec[pos + 48..pos + 56].copy_from_slice(&real_size.to_le_bytes());
        rec[pos + runlist_off as usize..pos + runlist_off as usize + encoded_runs.len()]
            .copy_from_slice(&encoded_runs);
        pos += attr_len;
    }

    // End marker
    rec[pos..pos + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());

    // Apply USA fixup simulation: save bytes at 510..512 and 1022..1024 into USA, write USN there.
    let fix1 = [rec[510], rec[511]];
    let fix2 = [rec[1022], rec[1023]];
    rec[50..52].copy_from_slice(&fix1);
    rec[52..54].copy_from_slice(&fix2);
    rec[510..512].copy_from_slice(&0x1234u16.to_le_bytes());
    rec[1022..1024].copy_from_slice(&0x1234u16.to_le_bytes());

    rec
}

fn build_synthetic_ntfs_image() -> Vec<u8> {
    let total_clusters = 128usize;
    let mut img = vec![0u8; total_clusters * CLUSTER_SIZE];

    // Boot sector (sector 0)
    img[3..11].copy_from_slice(b"NTFS    ");
    img[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
    img[13] = SECTORS_PER_CLUSTER as u8;
    let total_sectors = (total_clusters * SECTORS_PER_CLUSTER) as u64;
    img[40..48].copy_from_slice(&total_sectors.to_le_bytes());
    img[48..56].copy_from_slice(&(MFT_LCN as u64).to_le_bytes());
    img[64] = (-10i8) as u8; // 2^10 = 1024 bytes per MFT record

    // $MFT spans 8 clusters (32 records) starting at LCN 4..12
    let mft_size = (8 * CLUSTER_SIZE) as u64;
    let write_mft_rec = |img: &mut [u8], rec_id: usize, rec: &[u8]| {
        let off = MFT_LCN * CLUSTER_SIZE + rec_id * MFT_RECORD_SIZE;
        img[off..off + MFT_RECORD_SIZE].copy_from_slice(rec);
    };

    // Record 0: $MFT
    let rec0 = make_mft_record(true, false, 5, "$MFT", None, Some((&[(MFT_LCN as u64, 8)], mft_size)));
    write_mft_rec(&mut img, 0, &rec0);

    // Record 5: Root directory `.`
    let rec5 = make_mft_record(true, true, 5, ".", None, None);
    write_mft_rec(&mut img, 5, &rec5);

    // $Bitmap at LCN 12 (mark clusters 0..20 as allocated, plus cluster 50 as allocated for overwritten test)
    let mut bitmap = vec![0u8; 32];
    for c in 0..20usize {
        bitmap[c / 8] |= 1 << (c % 8);
    }
    bitmap[50 / 8] |= 1 << (50 % 8);
    let rec6 = make_mft_record(true, false, 5, "$Bitmap", Some(&bitmap), None);
    write_mft_rec(&mut img, 6, &rec6);

    // Record 24: Active directory `Photos`
    let rec24 = make_mft_record(true, true, 5, "Photos", None, None);
    write_mft_rec(&mut img, 24, &rec24);

    // Record 25: Deleted directory `Vacation` inside `Photos`
    let rec25 = make_mft_record(false, true, 24, "Vacation", None, None);
    write_mft_rec(&mut img, 25, &rec25);

    // Record 26: Deleted resident file `notes.txt` inside `Vacation`
    let notes_bytes = b"Remember to pack passport and camera!";
    let rec26 = make_mft_record(false, false, 25, "notes.txt", Some(notes_bytes), None);
    write_mft_rec(&mut img, 26, &rec26);

    // Record 27: Deleted fragmented non-resident file `big_photo.bin` (clusters 30..31 and 40..41, unallocated -> Good)
    let mut photo_payload = vec![0u8; 9000];
    for (i, b) in photo_payload.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    img[30 * CLUSTER_SIZE..30 * CLUSTER_SIZE + CLUSTER_SIZE].copy_from_slice(&photo_payload[..CLUSTER_SIZE]);
    img[40 * CLUSTER_SIZE..40 * CLUSTER_SIZE + (9000 - CLUSTER_SIZE)]
        .copy_from_slice(&photo_payload[CLUSTER_SIZE..]);
    let rec27 = make_mft_record(
        false,
        false,
        25,
        "big_photo.bin",
        None,
        Some((&[(30, 1), (40, 2)], 9000)),
    );
    write_mft_rec(&mut img, 27, &rec27);

    // Record 28: Deleted file `overwritten.bin` at cluster 50 (marked allocated in $Bitmap -> Overwritten)
    let rec28 = make_mft_record(
        false,
        false,
        5,
        "overwritten.bin",
        None,
        Some((&[(50, 1)], 1024)),
    );
    write_mft_rec(&mut img, 28, &rec28);

    // Record 29 & 30: Deleted Recycle Bin $I / $R pair
    let mut i_bytes = vec![0u8; 28];
    i_bytes[0..8].copy_from_slice(&2u64.to_le_bytes()); // v2
    let orig_path = "C:\\Users\\Arghya\\Documents\\secret_plan.txt";
    let orig_u16: Vec<u16> = orig_path.encode_utf16().collect();
    i_bytes[24..28].copy_from_slice(&(orig_u16.len() as u32).to_le_bytes());
    for ch in orig_u16 {
        i_bytes.extend_from_slice(&ch.to_le_bytes());
    }
    let rec29 = make_mft_record(false, false, 5, "$I999ABC.txt", Some(&i_bytes), None);
    write_mft_rec(&mut img, 29, &rec29);

    let rec30 = make_mft_record(false, false, 5, "$R999ABC.txt", Some(b"Top secret!"), None);
    write_mft_rec(&mut img, 30, &rec30);

    img
}

#[test]
fn test_validate_output_dir_detects_same_drive() {
    assert!(is_same_drive(Some('C'), Path::new("C:\\Recovered")));
    assert!(!is_same_drive(Some('C'), Path::new("D:\\Recovered")));

    let err = validate_output_dir(Some('C'), Path::new("C:\\Recovered"), false).unwrap_err();
    assert!(matches!(err, RescueError::InvalidDestination(_)));

    // Allowed when user confirms single-drive override
    assert!(validate_output_dir(Some('C'), Path::new("C:\\Recovered"), true).is_ok());
    assert!(validate_output_dir(Some('C'), Path::new("D:\\Recovered"), false).is_ok());
    assert!(validate_output_dir(None, Path::new("C:\\Recovered"), false).is_ok());
}

#[test]
fn test_list_drives_returns_at_least_one_drive() {
    let drives = list_drives();
    assert!(!drives.is_empty(), "Expected at least one mounted Windows drive");
}

#[test]
fn test_ntfs_scan_and_selective_recovery() {
    let tmp_dir = std::env::temp_dir().join("filerescue_test_ntfs");
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();

    let img_path = tmp_dir.join("test_disk.img");
    let img_bytes = build_synthetic_ntfs_image();
    fs::write(&img_path, &img_bytes).unwrap();

    let reader = ImageFileReader::open(&img_path).unwrap();
    let cancel = AtomicBool::new(false);
    let scan = scan_ntfs(&reader, "D:\\", &cancel, |_| {}).unwrap();
    assert!(!scan.cancelled);

    // Should find Vacation (dir), notes.txt, big_photo.bin, overwritten.bin, $I999ABC.txt, secret_plan.txt (renamed from $R999ABC.txt)
    let notes = scan.deleted_items.iter().find(|i| i.name == "notes.txt").unwrap();
    assert_eq!(notes.path, "D:\\Photos\\Vacation\\notes.txt");
    assert_eq!(notes.health, RecoveryHealth::Good);

    let big = scan.deleted_items.iter().find(|i| i.name == "big_photo.bin").unwrap();
    assert_eq!(big.size_bytes, 9000);
    assert_eq!(big.health, RecoveryHealth::Good);

    let ov = scan.deleted_items.iter().find(|i| i.name == "overwritten.bin").unwrap();
    assert_eq!(ov.health, RecoveryHealth::Overwritten);

    let r_file = scan.deleted_items.iter().find(|i| i.name == "secret_plan.txt").unwrap();
    assert_eq!(r_file.path, "C:\\Users\\Arghya\\Documents\\secret_plan.txt");

    // Recover only notes.txt and big_photo.bin (selective recovery)
    let out_dir = tmp_dir.join("recovered_out");
    let selected = vec![notes, big];
    let summary = recover_items(&reader, &selected, &out_dir, true, &cancel, |_| {}).unwrap();
    assert_eq!(summary.recovered_files, 2);
    assert!(summary.failed_items.is_empty());

    let recovered_notes = fs::read(out_dir.join("Photos\\Vacation\\notes.txt")).unwrap();
    assert_eq!(recovered_notes, b"Remember to pack passport and camera!");

    let recovered_big = fs::read(out_dir.join("Photos\\Vacation\\big_photo.bin")).unwrap();
    assert_eq!(recovered_big.len(), 9000);
    for (i, &b) in recovered_big.iter().enumerate() {
        assert_eq!(b, (i % 251) as u8);
    }

    // Ensure unselected file was NOT recovered
    assert!(!out_dir.join("overwritten.bin").exists());

    let _ = fs::remove_dir_all(&tmp_dir);
}
