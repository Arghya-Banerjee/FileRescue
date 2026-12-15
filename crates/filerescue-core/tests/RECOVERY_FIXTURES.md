# Recovery fixtures and Windows verification

These fixtures preserve the 0.1.0 quick-scan baseline and exercise later recovery changes. The fixtures generate their own bytes with no dependency on a live disk or a private image. Each filesystem test creates and owns a unique scratch directory under the Windows temp directory.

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

## Baseline checks and remaining regressions

Run these commands in PowerShell at the repository root on the Windows build machine.

### 1. Confirm the normal tests pass

```powershell
cargo test --workspace --locked
```

With FR-007 applied, the `ntfs_recovery_tests` suite should report **34 passed, 0 failed, 2 ignored**. Both ignored cases are optional Windows hardware checks.

To see the quick-scan counts printed by the baseline test:

```powershell
cargo test --locked -p filerescue-core --test ntfs_recovery_tests test_ntfs_scan_and_selective_recovery -- --exact --nocapture
```

Expect `0.1.0 quick-scan baseline: 32 records visited, 6 candidates`. This baseline records detection and output correctness on a small image.

### 2. Check the recovery regressions

The image replacement, short-mapping, torn-record and collision exhaustion regressions run in the normal suite. The collision exhaustion case creates 10,000 small files. See the FR-002 and FR-004 checks below.

The interrupted-output and single-file cancellation regressions run in the normal suite. The FR-006 and FR-007 sections below give focused verification commands.

### 3. Build and smoke-test the executable

```powershell
cargo build --release --locked -p filerescue-ui
```

After a successful build, the executable is `target\release\filerescue-ui.exe`. To create a copy with the public-facing filename and record its checksum:

```powershell
Copy-Item -LiteralPath .\target\release\filerescue-ui.exe -Destination .\target\release\FileRescue.exe
Get-FileHash -Algorithm SHA256 -LiteralPath .\target\release\FileRescue.exe
```

Launch the copied executable as a standard user and confirm the main window opens. If you have a disposable raw NTFS volume image, load it, scan it, and recover a known file to a separate folder. Compare the recovered data with the known original. The automated suite injects source and destination faults into its own fixtures.

A clean Windows x64 VM can verify whether the built executable needs the Visual C++ Redistributable. Keep that packaging check separate from the automated fixture results and record any validation still pending in the roadmap.

## Before committing FR-002

On Windows x64 with the MSVC Rust toolchain, run these commands in PowerShell from the repository root. Run the tests and builds before the manual checks.

```powershell
.\check-files.bat
cargo test --workspace --locked
cargo build --locked -p filerescue-ui
cargo build --locked -p filerescue-ui --features require-admin --target-dir target\require-admin
```

Expect all four commands to exit successfully. In `ntfs_recovery_tests`, check that `test_replaced_source_is_rejected` and `test_recovery_keeps_open_reader_if_path_changes_after_validation` both pass. The first checks that a replacement at the original path is refused before any output is created and can be recovered after a new scan. The second changes the path after validation and compares the recovered nonresident bytes with the original payload.

Use two disposable raw NTFS volume images (A and B) with distinct known deleted files and two disposable mounted NTFS volumes. Recover to an empty folder on a separate volume for each case.

1. **Change the selected image.** Launch `.\target\debug\filerescue-ui.exe` and scan image A. Check an item, then use **Load Disk Image (.img)...** to select B. Verify A's rows and selection clear immediately and recovery is disabled. Scan B and verify that its own checked file recovers with the expected bytes.
2. **Replace the image at its existing path.** Scan a scratch copy of A and check an item. Leave FileRescue open. In PowerShell, use `Move-Item -LiteralPath .\media.img -Destination .\original.img` to rename the scanned copy, then `Copy-Item -LiteralPath .\B.img -Destination .\media.img` to replace it. Keep the selected source unchanged in FileRescue. Attempt recovery and verify the source error appears and the destination stays empty. Scan again and verify B's own results appear.
3. **Reassign a drive letter.** Launch `.\target\require-admin\debug\filerescue-ui.exe` and approve the Administrator prompt. In Disk Management, assign the two disposable NTFS volumes letters `R:` and `S:` if available. Scan `R:`, check a recoverable item and leave FileRescue open. In Disk Management, use **Change Drive Letter and Paths** to move the original `R:` to a spare letter, then move `S:` to `R:`. Attempt recovery without changing the selected source or scanning again. Verify that recovery reports the source changed and the destination stays empty. Scan `R:` again and verify the results belong to the second volume. Restore the test drive letters after closing FileRescue.

Record the Windows version, test results and the outcomes of the three manual checks in the FR-002 roadmap entry.

## Before committing FR-003

From the repository root on Windows x64 with stable Rust for MSVC and the Visual Studio C++ build tools, run in PowerShell:

```powershell
.\check-files.bat
cargo test --workspace --locked
cargo test --locked -p filerescue-core fr003_ -- --nocapture
cargo build --locked -p filerescue-ui
cargo build --locked -p filerescue-ui --features require-admin --target-dir target\require-admin
```

Expect each command to exit 0. The targeted command should pass two core unit tests and five integration tests, with the live-volume test ignored. It covers aligned transfer windows across a 4 MiB boundary, Win32 error code preservation, malformed boot data, truncated images, MFT and data-run bounds, and a synthetic image declaring 4 KiB sectors. The workspace tests also verify the original 32-record, six-candidate baseline and compare the recovered payloads byte for byte.

### Live volume checks

Use an elevated PowerShell window and a disposable mounted NTFS volume for each geometry. Replace `R` with the test drive letter without the colon. Confirm the logical and physical sector sizes with `fsutil` before running the test. [Windows sector information](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/fsutil-fsinfo)

| Geometry | Logical bytes | Physical bytes |
| --- | ---: | ---: |
| 512n | 512 | 512 |
| 512e | 512 | 4096 |
| 4Kn | 4096 | 4096 |

```powershell
$env:FILERESCUE_TEST_DRIVE = 'R'
fsutil fsinfo sectorinfo "${env:FILERESCUE_TEST_DRIVE}:"
$env:FILERESCUE_TEST_LOGICAL_SECTOR = '512'  # Use '4096' for 4Kn.
cargo test --locked -p filerescue-core --test ntfs_recovery_tests fr003_live_volume_tail -- --ignored --exact --nocapture
```

Expect one test to pass per device. It checks that the boot sector agrees with the reported logical size, reads the aligned and unaligned windows ending at the Windows-reported volume length, compares their overlapping bytes, and rejects a read beginning at that length.

Launch `.\target\require-admin\debug\filerescue-ui.exe` and scan each test volume. For a volume with a known readable deleted fixture, recover it to an empty folder on a separate physical drive and compare its SHA-256 with the original. Record the Windows version, sector sizes, test results and any unavailable geometries in the FR-003 roadmap entry. Simulated transfers and 4 KiB image geometry cover the code paths. Device results require the corresponding hardware.

## Before committing FR-004

From the repository root on Windows x64 with stable Rust for MSVC and the Visual Studio C++ build tools, run these PowerShell commands. The first command uses the separately transferred file checker when it is present. Use a fresh FR-004 target directory for the workspace tests.

```powershell
if (Test-Path .\check-files.bat) { .\check-files.bat }
cargo test --workspace --locked --target-dir target\fr004-verify
cargo test --locked -p filerescue-core --test ntfs_recovery_tests --target-dir target\fr004-verify fr004_ -- --nocapture
cargo build --locked -p filerescue-ui --target-dir target\fr004-verify
cargo build --locked -p filerescue-ui --features require-admin --target-dir target\fr004-require-admin
```

The workspace tests should report two passing core unit tests, 19 passing integration tests, five ignored integration tests, and successful doctests. The focused command should report eight passed and zero failed. Both builds should exit successfully.

The focused tests exercise torn trailers, malformed attribute headers and sizes, invalid mapping pairs and VCN ranges, a missing initialized tail, unreadable source ranges, unsupported stream types, and valid empty streams. The sparse fixture declares a 9,000-byte stream with 8,202 initialized bytes and 8,192 physically allocated bytes. The test compares all 9,000 output bytes against the known mapped payload and the declared zero ranges, and injects a source fault just after the initialized boundary to verify that those bytes are never read. The original fragmented-file and resident-file fixtures also compare the recovered bytes with the originals.

The record fixup stride is 512 bytes and the stream sizes and mapping pairs come from the attribute header. [NTFS record layout](https://kernel.googlesource.com/pub/scm/linux/kernel/git/torvalds/linux/%2B/865730eec5435ce40a5dc3c615077d04c8f95098/fs/ntfs/layout.h) · [NTFS attribute header](https://learn.microsoft.com/en-us/windows/win32/devnotes/attribute-record-header)

These tests use generated images and scratch directories, so they run without elevation or a disposable NTFS volume. Record actual Windows test and build results in the FR-004 roadmap entry. Keep the FR-003 live-volume matrix pending until it has been run.

## Before committing FR-005

Use Windows x64, stable Rust for MSVC and the Visual Studio C++ build tools. Run from the repository root in PowerShell 7 on a machine with a local NTFS temp directory reached through ordinary directories.

```powershell
if (Test-Path -LiteralPath .\check-files.bat) { .\check-files.bat }
git diff --check
git diff --cached --check
cargo test --workspace --locked --target-dir target\fr005
cargo build --locked -p filerescue-ui --target-dir target\fr005
cargo build --locked -p filerescue-ui --features require-admin --target-dir target\fr005-admin
```

The integration suite should report 25 passed and 4 ignored. The FR-005 fixtures exercise direct and GUID-alias same-volume rejection, reserved names, file and folder collisions, exclusive creation after a late collision, collision exhaustion, junctions, and a read-only plan whose selection and names remain fixed. A core unit test checks that a batch larger than the available space is rejected. The optional live-volume tests and two pending recovery regressions remain ignored.

For the desktop smoke test, use two disposable mounted NTFS volumes. Substitute their drive letters for R and S below. Use an elevated PowerShell session and an unused alias letter T.

```powershell
$bytes = [Text.Encoding]::ASCII.GetBytes('FileRescue FR-005 smoke')
[IO.File]::WriteAllBytes('R:\fr005-smoke.txt', $bytes)
Remove-Item -LiteralPath 'R:\fr005-smoke.txt'
New-Item -ItemType Directory -Path 'R:\fr005-output', 'S:\fr005-output', 'S:\fr005-mount'
subst.exe T: R:\
$sourceGuid = (mountvol.exe R:\ /L | Out-String).Trim()
mountvol.exe S:\fr005-mount $sourceGuid
New-Item -ItemType Junction -Path 'S:\fr005-junction' -Target 'R:\fr005-output'
.\target\fr005-admin\debug\filerescue-ui.exe
```

1. Scan R in the app and check the deleted smoke file. Choose S:\fr005-output and recover. Compare the bytes with the original using the command below.
2. Choose R:\fr005-output and start recovery. Cancel the same-volume dialog and check that the folder is empty. Repeat with T:\fr005-output. Expect the same warning and no writes after cancellation.
3. Choose S:\fr005-junction, then S:\fr005-mount, as output in separate attempts. Each attempt should reject the destination. Verify that R:\fr005-output is still empty.
4. Choose R:\fr005-output again and start recovery. Confirm that the modal shows the intended destination and blocks changes to the underlying controls. Choose **Recover Anyway** and check that only the planned file was written to R:\fr005-output.
5. Close the app, remove the mounted-folder mapping and release the alias.

```powershell
[Convert]::ToHexString([IO.File]::ReadAllBytes('S:\fr005-output\fr005-smoke.txt')) -eq [Convert]::ToHexString($bytes)
Get-ChildItem -LiteralPath 'R:\fr005-output'
mountvol.exe S:\fr005-mount /D
subst.exe T: /D
```

Run the byte comparison in PowerShell 7 after step 1 and the directory listing after steps 2 through 4. When checking the expected file at the destination root, clear **Preserve original folder structure** before starting the job. Record the commands, Windows version and observed results in the FR-005 roadmap entry.

## Before committing FR-006

Use Windows x64, stable Rust for MSVC, the Visual Studio C++ build tools and a local NTFS temp directory reached through ordinary directories. Run from the Git checkout root in PowerShell. Carry `check-files.bat` separately if using it after a Git transfer.

```powershell
if (Test-Path -LiteralPath .\check-files.bat) { .\check-files.bat }
git diff --check
git diff --cached --check
cargo test --workspace --locked --target-dir target\fr006
cargo test --locked -p filerescue-core --target-dir target\fr006 fr006_ -- --nocapture
cargo build --locked -p filerescue-ui --target-dir target\fr006
cargo build --locked -p filerescue-ui --features require-admin --target-dir target\fr006-admin
```

Expect exit code 0 from every command that runs. The focused command passes one unit test and four integration tests. The unit test injects Win32 disk-full after writing a prefix and separately rejects a staged file of the wrong length. The integration tests check source read failure, preservation of an existing partial name during explicit salvage, cancellation and abrupt process exit. The workspace run also checks the late output collision and compares the baseline resident and fragmented output bytes with their known originals. The fixture SHA-256 values above identify those originals.

Launch `.\target\fr006\debug\filerescue-ui.exe` as a standard user. Check that **Keep readable prefixes as .partial files** starts unchecked. Load a disposable NTFS image with a known deleted file, scan it, clear **Preserve original folder structure**, choose an empty output folder and recover the file. Confirm one complete file, no `.filerescue-stage-*.tmp` files, and matching SHA-256 hashes. Replace these two paths with your original and recovered files.

```powershell
$original = 'C:\fixtures\original.bin'
$recovered = 'S:\fr006-output\original.bin'
(Get-FileHash -Algorithm SHA256 -LiteralPath $original).Hash -eq (Get-FileHash -Algorithm SHA256 -LiteralPath $recovered).Hash
Get-ChildItem -Force -LiteralPath (Split-Path -Parent $recovered)
```

Expect `True` and only the recovered file in the output folder. Enable the salvage checkbox and repeat with the readable image in a fresh output folder. Expect a complete file with the same hash. The injected source-fault fixture exercises actual partial publication. Record the Windows version, filesystem, commands and observed results in the FR-006 roadmap entry.

## Before committing FR-007

Use Windows x64, stable Rust for MSVC, the Visual Studio C++ build tools, and a local NTFS temp directory reached through ordinary directories. Run in PowerShell from the Git checkout root.

```powershell
if (Test-Path -LiteralPath .\check-files.bat) { .\check-files.bat }
git diff --check
git diff --cached --check
cargo test --workspace --locked --target-dir target\fr007
cargo test --locked -p filerescue-core --target-dir target\fr007 fr007_ -- --nocapture
cargo test --locked -p filerescue-ui --target-dir target\fr007 fr007_ -- --nocapture
cargo build --locked -p filerescue-ui --target-dir target\fr007
cargo build --locked -p filerescue-ui --features require-admin --target-dir target\fr007-admin
```

Expect exit code 0 from each command that runs. The workspace integration suite should pass 34 tests with two hardware tests ignored. The focused core command should pass one unit test and five integration tests. It checks cancellation during a source read and after the first staged chunk, including explicit salvage mode. It also checks scan cancellation during preparation, bitmap setup, an MFT read and path-resolution setup, plus counts after short writes and a failed item followed by a successful commit. The focused desktop command should pass two tests. It checks an empty connected queue, a disconnected worker in each busy state, and a terminal result containing multiple file errors followed by disconnection.

For the desktop smoke test, use a disposable NTFS volume image with a multi-GiB deleted file. Keep the PowerShell window open to inspect the same output folder afterward.

```powershell
$output = Join-Path $env:TEMP ('fr007-' + (New-Guid).Guid)
New-Item -ItemType Directory -Path $output
$output
.\target\fr007\debug\filerescue-ui.exe
```

1. Load the image, start a scan, and click **Cancel** while scanning. Check that the app acknowledges cancellation while active, reports **Scan cancelled**, and lets you scan again. A fast job can reach its terminal state before **Cancelling** is painted.
2. Finish a fresh scan, select only the large file, choose the printed output folder, and clear **Preserve original folder structure**. Start recovery. Check that **Handled** and **Written** advance during streaming while **Committed** stays zero. Click **Cancel Recovery** before publication. Expect **Recovery cancelled**, one cancelled item, zero committed bytes, and enabled controls.
3. List the folder. Expect no entries. This checks that the cancelled stage and final output are both absent. The focused fixture forces cancellation at a known chunk boundary even on systems that finish the manual transfer too quickly.

```powershell
Get-ChildItem -Force -LiteralPath $output
```

Record the Windows version, command results and observed desktop transitions in the FR-007 roadmap entry.
