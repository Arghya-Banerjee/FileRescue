<div align="center">

# FileRescue

![FileRescue project banner](public/Github_Banner.png)

**Free, open-source NTFS file recovery for Windows.**

Find deleted files, inspect the clues NTFS still holds, and recover the items you select.

[![Windows 10 and 11, x64](https://img.shields.io/badge/Windows-10_%2F_11_x64-1676D2?style=flat-square&logo=windows&logoColor=white)](#build-from-source)
[![NTFS recovery](https://img.shields.io/badge/Filesystem-NTFS-455A73?style=flat-square)](#what-filerescue-supports)
[![MIT license](https://img.shields.io/badge/License-MIT-16805C?style=flat-square)](LICENSE)

[Recover a file](#recover-a-file) · [Build from source](#build-from-source) · [Roadmap](ROADMAP.md) · [Changelog](CHANGELOG.md)

</div>

---

> [!IMPORTANT]
> **FileRescue is an early preview.** Saving a complete export confirms that the expected logical bytes were obtained and published under the recovery policy. Original content remains unverified until you compare it against independent evidence. Save to a separate physical drive and verify the recovered files. [Known recovery issues](AUDIT.md#release-blocking-findings)

<a name="overview"></a>

## Find the file you need

- **Scan a drive or an image.** FileRescue reads the NTFS Master File Table in the background and reconstructs filenames and folder paths where the records survive.
- **Browse the results.** Search by name or path, filter by file type or allocation evidence, and browse in System, Dark, or Light mode.
- **Choose what to recover.** Select individual files or a folder and its discovered descendants. Keep the reconstructed folder structure if it helps you find the results later.

## Recover a file

1. **Choose a source.** Select a mounted NTFS volume or open a raw NTFS volume image. Use an offline copy where possible.
2. **Scan and review.** Click **Scan for Deleted Files**, then search or filter the results and check the items you want. Changing the selected source clears the results and checked items. Scan the new source before recovering.
3. **Choose a destination.** Select a folder on a different physical drive. Click **Recover Selected**, then verify the outputs before relying on them.

> [!NOTE]
> **Recovering from an SSD?** A deleted filename or path can survive after TRIM has made the original data unavailable. The drive view reports the device’s TRIM setting and seek penalty separately. A free cluster can contain original data, zeros or unrelated bytes. Use the original file or a known checksum to verify an export. [Microsoft guidance on NTFS delete notifications](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/fsutil-behavior)

Recovery uses the same open source as the scan. If an image is replaced at its original path or a drive letter is reassigned, restore the scanned source or scan again. Before copying a live file, FileRescue queries its mapped clusters again. The scan, refresh and reads can observe different states on a mounted volume.

For live recovery, FileRescue checks the actual output volume and asks for approval when it matches the scanned volume. The approval applies to the reviewed destination and checked items. Another partition of the same physical drive can still be risky. An offline image can be recovered to its host volume.

Use a local output folder reached through ordinary directories. FileRescue rejects junctions, mounted folders and other reparse points in the selected path. To use a volume mounted in a folder, choose its drive letter or volume GUID path. Recovery checks available space in advance and chooses alternate names for occupied paths. If another program takes a planned name during recovery, FileRescue reports a failure for that output and preserves the existing item.

FileRescue writes each file to a temporary sibling, checks its length, flushes it, and then publishes it under the planned name. The summary counts complete files, partial files, failures, skipped items and cancellations. A forced exit can leave a `.filerescue-stage-*.tmp` file in the output folder. You can remove it after the job has ended.

To keep a readable prefix after a source read error, enable **Keep readable prefixes as .partial files** before starting recovery. If one or more full chunks were copied successfully, FileRescue saves that prefix under a separate `.filerescue-partial-*.partial` name. A destination write failure or cancellation observed before publication discards the staged output. The mode uses the same source validation as ordinary recovery.

FileRescue checks NTFS geometry against the source before scanning. A volume image must include the declared NTFS byte range. On a live volume, Windows must report a volume length and logical sector geometry. Source read errors include the affected byte offset and length.

Use **Cancel** during scanning or **Cancel Recovery** during export. FileRescue shows **Cancelling** while the current I/O operation settles. A cancelled scan can show entries whose paths and allocation checks were already resolved. Cancelling recovery discards the active staged file and keeps files already published.

Recovery progress shows bytes **handled** in fully read or synthesized chunks, **written** to staging files, and **committed** under complete or explicit partial names. Written bytes can include a stage that is later discarded. The item count advances when an item finishes, fails or is skipped. Expand **File details** to see failures, skips and the SHA-256 of each published file or partial prefix. To compare with a known original, run `Get-FileHash -Algorithm SHA256 -LiteralPath <path>` on both files. A matching digest verifies the bytes, and a mismatch identifies different content.

The scanner skips torn NTFS records and records with invalid attributes. Recovery refuses files with missing initialized bytes. Declared sparse and uninitialized ranges recover as zeros. Compressed and encrypted streams, reparse points, offline files, and files requiring attribute-list assembly are unsupported. Recovery exports the ordinary unnamed stream when present. Alternate streams are omitted.

## What FileRescue supports

| Source or method | Early preview |
| --- | --- |
| **Mounted NTFS volumes** | Administrator privileges are required for raw volume access. |
| **Raw NTFS volume images** | Open `.img`, `.raw`, or `.bin` files whose NTFS boot sector is at byte zero. Administrator privileges are unnecessary for this workflow. |
| **Recovery method** | NTFS metadata discovery and selective extraction of resident and ordinary nonresident files. |
| **Planned** | Whole-disk GPT and MBR images, deeper metadata search, and file carving. FAT32 is a future candidate. [Implementation roadmap](ROADMAP.md) |

<details>
<summary>How allocation evidence works</summary>

Hover over **Allocation** for mapped cluster counts and the sizes of declared sparse, uninitialized and missing ranges. **No conflict** includes streams without physical data and streams whose mapped clusters were observed free. **Conflict** and **Allocated** identify allocation reuse evidence. **Unknown** marks incomplete evidence or unsupported data.

Both recovery modes withhold files with an observed allocation conflict or unresolved mapped-cluster evidence. On a live volume the fresh query can resolve unknown scan coverage. The image bitmap reader retains up to 256 MiB of verified bitmap data. The app reports device capability and allocation observation times separately. A raw image carries no live TRIM or seek-penalty measurement. FileRescue checks NTFS metadata structure during scanning. Payload-format checks and known-original hash comparison are separate from export.

</details>

## Build from source

Use a Windows 10 or 11 x64 checkout with [stable Rust](https://rustup.rs/) for `x86_64-pc-windows-msvc` and Visual Studio Build Tools with **Desktop development with C++**. From the repository root, launch the desktop app with:

```powershell
cargo run --locked -p filerescue-ui
```

For a release build:

```powershell
cargo build --release --locked -p filerescue-ui
```

The executable is `target/release/filerescue-ui.exe`. To embed a manifest that requests Administrator privileges at launch, add `--features require-admin` to the build command.

<details>
<summary>Inside FileRescue</summary>

The [core crate](crates/filerescue-core) handles raw volume and image reads, NTFS parsing, and recovery writes. The [desktop crate](crates/filerescue-ui) uses egui and eframe for the results view and runs scan and recovery jobs on worker threads.

```mermaid
flowchart LR
    Source["NTFS volume or volume image"] --> Scan["Background NTFS scan"]
    Scan --> Browse["Search and select results"]
    Browse --> Extract["Background recovery"]
    Scan -->|Retained source handle| Extract
    Extract --> Destination["Chosen output folder"]
```

For workspace tests and release checks, see [CONTRIBUTING.md](CONTRIBUTING.md).

</details>

## Help improve FileRescue

The [roadmap](ROADMAP.md) tracks recovery correctness and SSD behavior first, followed by the desktop redesign and quality-of-life work. You can read the [audit](AUDIT.md) for the technical findings or follow the [changelog](CHANGELOG.md) for delivered changes.

If you hit a problem, a small reproducible example with synthetic data is especially useful. See the [contribution guide](CONTRIBUTING.md) or report sensitive issues through the [security policy](SECURITY.md).

## License

[MIT](LICENSE).
