# FR-001 recovery fixtures and Windows verification

This test-only milestone establishes the 0.1.0 quick-scan baseline and reproduces six known failures. The fixtures generate their own bytes with no dependency on a live disk or a private image. Each filesystem test creates and owns a unique scratch directory under the Windows temp directory.

## Quick-scan ground truth

The baseline is a 512 KiB synthetic NTFS volume image with 512-byte sectors, 4 KiB clusters and 1 KiB MFT records. The MFT starts at LCN 4 and occupies eight clusters, so the scan visits **32 records**.

| MFT ID | Expected result | Data or evidence |
| --- | --- | --- |
| 25 | `D:\Photos\Vacation` | Deleted directory. |
| 26 | `D:\Photos\Vacation\notes.txt` | 37 resident bytes. Expected health is Good. |
| 27 | `D:\Photos\Vacation\big_photo.bin` | 9,000 bytes. The first 4,096 bytes are at offset 122,880 and the remaining 4,904 are at offset 163,840. Expected health is Good. |
| 28 | `D:\overwritten.bin` | 1,024 mapped bytes starting at LCN 50. That cluster is marked allocated, so expected health is Overwritten. |
| 29 | `D:\$I999ABC.txt` | Synthetic Recycle Bin metadata. The baseline exposes it in results. |
| 30 | `C:\Users\Example\Documents\secret_plan.txt` | A synthetic `$R` record paired by name with record 29. Contains 11 resident bytes. |

The Recycle Bin records model the baseline parser's suffix pairing. Fixtures for real Recycle Bin hierarchies belong to FR-012.

The normal test checks all six candidates and recovers only records 26 and 27. It compares all **9,037 output bytes** with the originals, checks that no extra files were exported, and compares the source image before and after recovery.

| Known payload | SHA-256 |
| --- | --- |
| `notes.txt` | `935a7e47e8db11137b34323e250a6ca53c5d37ce4192f7ebc7119ecbe90e3aa2` |
| `big_photo.bin` | `4b81efbd205e7fb4e42bc0d72d9d7413642298735289d35a74c1755883bcc45c` |
| `secret_plan.txt` (fixture payload) | `eaeb93219f2e28b2d80a2f34bab576f4888dec93335b8b3b27e882224395d82a` |

## Before committing FR-001

Run these commands in PowerShell at the repository root on the Windows build machine.

### 1. Confirm the normal tests pass

```powershell
cargo test --workspace --locked
```

The `ntfs_recovery_tests` suite should report **4 passed, 0 failed, 7 ignored**. The regular cases cover same-drive validation, the scan and byte-for-byte recovery baseline, preservation of an existing destination file, and the test reader's injected errors. The seven ignored cases are the six known defects below and an optional hardware enumeration test.

To see the quick-scan counts printed by the baseline test:

```powershell
cargo test --locked -p filerescue-core --test ntfs_recovery_tests test_ntfs_scan_and_selective_recovery -- --exact --nocapture
```

Expect `0.1.0 quick-scan baseline: 32 records visited, 6 candidates`. This baseline records detection and output correctness on a small image.

### 2. Confirm the known defects reproduce

```powershell
cargo test --locked -p filerescue-core --test ntfs_recovery_tests pending_ -- --ignored --test-threads=1
```

At FR-001 this command is expected to report **six failed tests** and exit nonzero. It builds the same tests as the normal suite but enables only the six named regressions. Confirm each failure reaches its expected assertion. A build error or a fixture setup error is a separate problem to resolve before committing.

| Regression | Expected baseline failure | Intended fix |
| --- | --- | --- |
| `pending_replaced_source_is_rejected` | An image scanned from one file is replaced at the same path. Recovery reports success using the replacement's bytes. | FR-002 |
| `pending_short_mapping_is_not_exported_as_complete` | A 9,000-byte stream with only one mapped cluster is reported recovered. The missing 4,904-byte tail becomes zeros. | FR-004 |
| `pending_torn_record_is_not_trusted` | Record 26 still appears after deliberately changing its first sector's update-sequence trailer. The other fixture records are intact. | FR-004 |
| `pending_collision_limit_preserves_existing_output` | With the original name and all 9,999 numbered alternatives occupied, recovery truncates the original scratch file. This case creates 10,000 small files and may take longer. | FR-005 |
| `pending_interrupted_export_keeps_final_path_absent` | An injected source read error at the second 1 MiB write leaves the first 1 MiB visible under the final filename. | FR-006 |
| `pending_cancel_during_only_file_stops_before_publish` | After the first successful read requests cancellation, the writer completes the only file and the summary omits cancellation. | FR-007 |

The interrupted-output case injects an unreadable source range after a successful output chunk. Destination write faults such as disk-full still need dedicated coverage during FR-006. Replace the ignore marker on each pending test when its fix passes on Windows.

### 3. Build and smoke-test the executable

```powershell
cargo build --release --locked -p filerescue-ui
```

After a successful build, the executable is `target\release\filerescue-ui.exe`. To create a copy with the public-facing filename and record its checksum:

```powershell
Copy-Item -LiteralPath .\target\release\filerescue-ui.exe -Destination .\target\release\FileRescue.exe
Get-FileHash -Algorithm SHA256 -LiteralPath .\target\release\FileRescue.exe
```

Launch the copied executable as a standard user and confirm the main window opens. If you have a disposable raw NTFS volume image, load it, scan it, and recover a known file to a separate folder. Compare the recovered data with the known original. Use the synthetic test suite above to reproduce the intentional failures.

A clean Windows x64 VM can verify whether the built executable needs the Visual C++ Redistributable. Keep that packaging check separate from the automated fixture results and record any validation still pending in the roadmap.
