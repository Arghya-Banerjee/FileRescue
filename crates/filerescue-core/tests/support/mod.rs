use std::fs;
use std::io::{Error, ErrorKind};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use filerescue_core::{RawReader, Result};

pub const SECTOR_SIZE: usize = 512;
const SECTORS_PER_CLUSTER: usize = 8;
pub const CLUSTER_SIZE: usize = SECTOR_SIZE * SECTORS_PER_CLUSTER;
pub const RECORD_SIZE: usize = 1024;
const MFT_LCN: usize = 4;
const MFT_CLUSTERS: usize = 8;
const BASELINE_CLUSTERS: usize = 128;
const SEQUENCE: u64 = 1;

pub const NOTES_ID: usize = 26;
pub const PHOTO_ID: usize = 27;
pub const NOTES_NAME: &str = "notes.txt";
pub const NOTES: &[u8] = b"Remember to pack passport and camera!";
pub const PHOTO_NAME: &str = "big_photo.bin";
pub const PHOTO_SIZE: usize = 9000;
const PHOTO_FIRST_LCN: usize = 30;
const PHOTO_SECOND_LCN: usize = 40;
pub const PHOTO_FIRST_OFFSET: usize = PHOTO_FIRST_LCN * CLUSTER_SIZE;
pub const PHOTO_SECOND_OFFSET: usize = PHOTO_SECOND_LCN * CLUSTER_SIZE;
pub const RECYCLED_PATH: &str = r"C:\Users\Example\Documents\secret_plan.txt";
pub const RECYCLED_BYTES: &[u8] = b"Top secret!";

const LARGE_LCN: usize = 64;
pub const LARGE_NAME: &str = "large.bin";
pub const LARGE_SIZE: usize = 2 * 1024 * 1024 + CLUSTER_SIZE;
pub const LARGE_OFFSET: usize = LARGE_LCN * CLUSTER_SIZE;

pub fn photo_payload() -> Vec<u8> {
    (0..PHOTO_SIZE).map(|index| (index % 251) as u8).collect()
}

pub fn baseline_image() -> Vec<u8> {
    build_image(BASELINE_CLUSTERS)
}

fn build_image(total_clusters: usize) -> Vec<u8> {
    let mut image = vec![0; total_clusters * CLUSTER_SIZE];
    image[..3].copy_from_slice(&[0xeb, 0x52, 0x90]);
    image[3..11].copy_from_slice(b"NTFS    ");
    image[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
    image[13] = SECTORS_PER_CLUSTER as u8;
    let total_sectors = (image.len() / SECTOR_SIZE) as u64;
    image[40..48].copy_from_slice(&total_sectors.to_le_bytes());
    image[48..56].copy_from_slice(&(MFT_LCN as u64).to_le_bytes());
    image[64] = (-10_i8) as u8;
    image[510..512].copy_from_slice(&[0x55, 0xaa]);

    put_record(
        &mut image,
        0,
        make_record(
            true,
            false,
            5,
            "$MFT",
            None,
            Some((&[(MFT_LCN, MFT_CLUSTERS)], MFT_CLUSTERS * CLUSTER_SIZE)),
        ),
    );
    put_record(&mut image, 5, make_record(true, true, 5, ".", None, None));

    // Mark the metadata region and the reused cluster for record 28.
    let mut bitmap = vec![0_u8; total_clusters.div_ceil(8)];
    for cluster in (0_usize..20).chain([50]) {
        bitmap[cluster / 8] |= 1 << (cluster % 8);
    }
    put_record(
        &mut image,
        6,
        make_record(true, false, 5, "$Bitmap", Some(&bitmap), None),
    );

    put_record(&mut image, 24, make_record(true, true, 5, "Photos", None, None));
    put_record(&mut image, 25, make_record(false, true, 24, "Vacation", None, None));
    put_record(
        &mut image,
        NOTES_ID,
        make_record(false, false, 25, NOTES_NAME, Some(NOTES), None),
    );

    let photo = photo_payload();
    image[PHOTO_FIRST_OFFSET..PHOTO_FIRST_OFFSET + CLUSTER_SIZE]
        .copy_from_slice(&photo[..CLUSTER_SIZE]);
    image[PHOTO_SECOND_OFFSET..PHOTO_SECOND_OFFSET + PHOTO_SIZE - CLUSTER_SIZE]
        .copy_from_slice(&photo[CLUSTER_SIZE..]);
    put_photo_record(
        &mut image,
        &[(PHOTO_FIRST_LCN, 1), (PHOTO_SECOND_LCN, 2)],
    );

    put_record(
        &mut image,
        28,
        make_record(false, false, 5, "overwritten.bin", None, Some((&[(50, 1)], 1024))),
    );

    // The baseline parser matches these two root-level records by suffix.
    // A real Recycle Bin hierarchy will need a separate fixture for FR-012.
    let original_path: Vec<u16> = RECYCLED_PATH.encode_utf16().collect();
    let mut recycle_info = vec![0; 28];
    recycle_info[..8].copy_from_slice(&2_u64.to_le_bytes());
    recycle_info[8..16].copy_from_slice(&(RECYCLED_BYTES.len() as u64).to_le_bytes());
    recycle_info[24..28].copy_from_slice(&(original_path.len() as u32).to_le_bytes());
    recycle_info.extend(original_path.into_iter().flat_map(u16::to_le_bytes));
    put_record(
        &mut image,
        29,
        make_record(false, false, 5, "$I999ABC.txt", Some(&recycle_info), None),
    );
    put_record(
        &mut image,
        30,
        make_record(false, false, 5, "$R999ABC.txt", Some(RECYCLED_BYTES), None),
    );
    image
}

pub fn short_mapping_image() -> Vec<u8> {
    let mut image = baseline_image();
    put_photo_record(&mut image, &[(PHOTO_FIRST_LCN, 1)]);
    // Keep the declared size and allocation of the original stream, with one mapped VCN.
    let attr = data_attribute_offset(&image, PHOTO_ID);
    image[attr + 40..attr + 48].copy_from_slice(&(3 * CLUSTER_SIZE as u64).to_le_bytes());
    image
}

pub fn sparse_photo_image(initialized: usize) -> Vec<u8> {
    let mut image = baseline_image();
    let start = record_offset(PHOTO_ID);
    let offset = data_attribute_offset(&image, PHOTO_ID);
    let length = 88;
    let attr = &mut image[offset..offset + length];
    attr.fill(0);
    attr[..4].copy_from_slice(&0x80_u32.to_le_bytes());
    attr[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    attr[8] = 1;
    attr[12..14].copy_from_slice(&0x8000_u16.to_le_bytes());
    attr[14..16].copy_from_slice(&1_u16.to_le_bytes());
    attr[24..32].copy_from_slice(&2_u64.to_le_bytes());
    attr[32..34].copy_from_slice(&72_u16.to_le_bytes());
    attr[40..48].copy_from_slice(&(3 * CLUSTER_SIZE as u64).to_le_bytes());
    attr[48..56].copy_from_slice(&(PHOTO_SIZE as u64).to_le_bytes());
    attr[56..64].copy_from_slice(&(initialized as u64).to_le_bytes());
    attr[64..72].copy_from_slice(&(2 * CLUSTER_SIZE as u64).to_le_bytes());
    // One mapped cluster, one sparse cluster, one mapped cluster. Sparse runs keep the LCN base.
    attr[72..81].copy_from_slice(&[
        0x11, 1, PHOTO_FIRST_LCN as u8, 0x01, 1,
        0x11, 1, (PHOTO_SECOND_LCN - PHOTO_FIRST_LCN) as u8, 0,
    ]);
    let end = offset + length;
    image[end..end + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let used = (end + 4 - start).next_multiple_of(8);
    image[start + 24..start + 28].copy_from_slice(&(used as u32).to_le_bytes());
    image
}

pub fn torn_record_image() -> Vec<u8> {
    let mut image = baseline_image();
    image[record_offset(NOTES_ID) + SECTOR_SIZE - 2] ^= 1;
    image
}

pub fn replace_resident_bitmap(image: &mut [u8], bitmap: &[u8]) {
    put_record(image, 6, make_record(true, false, 5, "$Bitmap", Some(bitmap), None));
}

/// The historic sampling step for this span was two clusters.
pub fn fr008_large_bitmap_image() -> Vec<u8> {
    const FIRST: usize = 64;
    const MAPPED: usize = 8196;
    const BITMAP_LCN: usize = 20;
    let mut image = baseline_image();
    image.resize((FIRST + MAPPED) * CLUSTER_SIZE, 0);
    let sectors = (image.len() / SECTOR_SIZE) as u64;
    image[40..48].copy_from_slice(&sectors.to_le_bytes());

    let bitmap_bytes = (FIRST + MAPPED).div_ceil(8);
    put_record(&mut image, 6, make_record(
        true, false, 5, "$Bitmap", None, Some((&[(BITMAP_LCN, 1)], bitmap_bytes)),
    ));
    let reused = FIRST + 1;
    image[BITMAP_LCN * CLUSTER_SIZE + reused / 8] = 1 << (reused % 8);
    put_record(&mut image, PHOTO_ID, make_record(
        false, false, 25, PHOTO_NAME, None, Some((&[(FIRST, MAPPED)], MAPPED * CLUSTER_SIZE)),
    ));
    image
}

pub fn large_file_image() -> Vec<u8> {
    let clusters = LARGE_SIZE / CLUSTER_SIZE;
    let mut image = build_image(LARGE_LCN + clusters + 1);
    image[LARGE_OFFSET..LARGE_OFFSET + LARGE_SIZE].fill(0x5a);
    put_record(
        &mut image,
        PHOTO_ID,
        make_record(
            false,
            false,
            25,
            LARGE_NAME,
            None,
            Some((&[(LARGE_LCN, clusters)], LARGE_SIZE)),
        ),
    );
    image
}

fn put_photo_record(image: &mut [u8], runs: &[(usize, usize)]) {
    put_record(
        image,
        PHOTO_ID,
        make_record(false, false, 25, PHOTO_NAME, None, Some((runs, PHOTO_SIZE))),
    );
}

pub fn record_offset(id: usize) -> usize {
    MFT_LCN * CLUSTER_SIZE + id * RECORD_SIZE
}

// Fixture records put one resident filename before their optional data attribute.
pub fn data_attribute_offset(image: &[u8], id: usize) -> usize {
    let start = record_offset(id);
    let first = start + u16::from_le_bytes(image[start + 20..start + 22].try_into().unwrap()) as usize;
    first + u32::from_le_bytes(image[first + 4..first + 8].try_into().unwrap()) as usize
}

fn put_record(image: &mut [u8], id: usize, mut record: [u8; RECORD_SIZE]) {
    record[44..48].copy_from_slice(&(id as u32).to_le_bytes());
    let start = record_offset(id);
    image[start..start + RECORD_SIZE].copy_from_slice(&record);
}

fn make_record(
    in_use: bool,
    is_dir: bool,
    parent_id: u64,
    name: &str,
    resident_data: Option<&[u8]>,
    nonresident: Option<(&[(usize, usize)], usize)>,
) -> [u8; RECORD_SIZE] {
    const FIRST_ATTRIBUTE: usize = 56;
    const UPDATE_SEQUENCE: [u8; 2] = [0x34, 0x12];
    let mut record = [0; RECORD_SIZE];
    record[..4].copy_from_slice(b"FILE");
    record[4..6].copy_from_slice(&48_u16.to_le_bytes());
    record[6..8].copy_from_slice(&3_u16.to_le_bytes());
    record[16..18].copy_from_slice(&(SEQUENCE as u16).to_le_bytes());
    record[18..20].copy_from_slice(&(in_use as u16).to_le_bytes());
    record[20..22].copy_from_slice(&(FIRST_ATTRIBUTE as u16).to_le_bytes());
    let flags = (in_use as u16) | ((is_dir as u16) << 1);
    record[22..24].copy_from_slice(&flags.to_le_bytes());
    record[28..32].copy_from_slice(&(RECORD_SIZE as u32).to_le_bytes());

    let name: Vec<u16> = name.encode_utf16().collect();
    let mut value = vec![0; 66];
    let parent_reference = (SEQUENCE << 48) | parent_id;
    value[..8].copy_from_slice(&parent_reference.to_le_bytes());
    value[64] = u8::try_from(name.len()).expect("fixture filename too long");
    value[65] = 1; // Win32 namespace
    value.extend(name.into_iter().flat_map(u16::to_le_bytes));

    let mut pos = FIRST_ATTRIBUTE;
    pos += write_resident(&mut record[pos..], 0x30, 0, &value);

    if let Some(bytes) = resident_data {
        pos += write_resident(&mut record[pos..], 0x80, 1, bytes);
    }
    if let Some((runs, real_size)) = nonresident {
        pos += write_nonresident(&mut record[pos..], runs, real_size);
    }

    record[pos..pos + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let bytes_in_use = (pos + 4).next_multiple_of(8) as u32;
    record[24..28].copy_from_slice(&bytes_in_use.to_le_bytes());
    let attribute_count: u16 = if resident_data.is_some() || nonresident.is_some() {
        2
    } else {
        1
    };
    record[40..42].copy_from_slice(&attribute_count.to_le_bytes());

    record[48..50].copy_from_slice(&UPDATE_SEQUENCE);
    for sector in 1..=2 {
        let trailer = sector * SECTOR_SIZE - 2;
        let original = [record[trailer], record[trailer + 1]];
        let fixup = 48 + sector * 2;
        record[fixup..fixup + 2].copy_from_slice(&original);
        record[trailer..trailer + 2].copy_from_slice(&UPDATE_SEQUENCE);
    }
    record
}

fn write_resident(attribute: &mut [u8], kind: u32, id: u16, value: &[u8]) -> usize {
    let len = (24 + value.len()).next_multiple_of(8);
    attribute[..4].copy_from_slice(&kind.to_le_bytes());
    attribute[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    attribute[14..16].copy_from_slice(&id.to_le_bytes());
    attribute[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
    attribute[20..22].copy_from_slice(&24_u16.to_le_bytes());
    attribute[24..24 + value.len()].copy_from_slice(value);
    len
}

fn write_nonresident(attribute: &mut [u8], runs: &[(usize, usize)], real_size: usize) -> usize {
    let mut encoded_runs = Vec::new();
    let mut previous_lcn = 0_i32;
    let mut clusters = 0_u64;
    for &(lcn, count) in runs {
        let lcn = i32::try_from(lcn).expect("fixture LCN too large");
        let count = u16::try_from(count).expect("fixture run too large");
        encoded_runs.push(0x42); // two count bytes and four signed delta bytes
        encoded_runs.extend_from_slice(&count.to_le_bytes());
        encoded_runs.extend_from_slice(&(lcn - previous_lcn).to_le_bytes());
        previous_lcn = lcn;
        clusters += u64::from(count);
    }
    encoded_runs.push(0);

    let len = (64 + encoded_runs.len()).next_multiple_of(8);
    attribute[..4].copy_from_slice(&0x80_u32.to_le_bytes());
    attribute[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    attribute[8] = 1;
    attribute[14..16].copy_from_slice(&1_u16.to_le_bytes());
    attribute[24..32].copy_from_slice(&(clusters - 1).to_le_bytes());
    attribute[32..34].copy_from_slice(&64_u16.to_le_bytes());
    attribute[40..48].copy_from_slice(&(clusters * CLUSTER_SIZE as u64).to_le_bytes());
    attribute[48..56].copy_from_slice(&(real_size as u64).to_le_bytes());
    attribute[56..64].copy_from_slice(&(real_size as u64).to_le_bytes());
    attribute[64..64 + encoded_runs.len()].copy_from_slice(&encoded_runs);
    len
}

pub struct MemoryReader<'a> {
    bytes: &'a [u8],
    pub unreadable: Option<Range<usize>>,
    pub cancel_after_read: Option<&'a AtomicBool>,
    pub before_read: Option<&'a (dyn Fn(u64) + Sync)>,
}

impl<'a> MemoryReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            unreadable: None,
            cancel_after_read: None,
            before_read: None,
        }
    }
}

impl RawReader for MemoryReader<'_> {
    fn sector_size(&self) -> u32 {
        SECTOR_SIZE as u32
    }

    fn total_size(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if let Some(before_read) = self.before_read {
            before_read(offset);
        }
        let out_of_bounds = || Error::new(ErrorKind::UnexpectedEof, "read outside fixture");
        let start = usize::try_from(offset).map_err(|_| out_of_bounds())?;
        let end = start.checked_add(buf.len()).ok_or_else(out_of_bounds)?;
        let bytes = self.bytes.get(start..end).ok_or_else(out_of_bounds)?;
        if start != end
            && self
                .unreadable
                .as_ref()
                .is_some_and(|bad| start < bad.end && bad.start < end)
        {
            return Err(Error::other("injected unreadable fixture range").into());
        }
        buf.copy_from_slice(bytes);
        if let Some(cancel) = self.cancel_after_read {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}

pub struct ScratchDir(PathBuf);

impl ScratchDir {
    pub fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir();
        loop {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("filerescue-fixture-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("cannot create fixture directory {}: {err}", path.display()),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // This directory was exclusively created by this test.
        let _ = fs::remove_dir_all(&self.0);
    }
}
