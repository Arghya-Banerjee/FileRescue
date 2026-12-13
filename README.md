<div align="center">

# FileRescue

![Alt text](https://github.com/Arghya-Banerjee/FileRescue/blob/7792b449e2ae83477492e7e78add21c9f7eee8f6/public/Github_Banner.png)

### Free, Open-Source Windows NTFS File Recovery — Built in Rust

[![Rust](https://img.shields.io/badge/Rust-2021_Edition-DEA584?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows_10_%2F_11-0078D4?style=for-the-badge&logo=windows&logoColor=white)](#prerequisites)
[![UI](https://img.shields.io/badge/GUI-egui_%2F_eframe_0.31-3B82F6?style=for-the-badge)](https://github.com/emilk/egui)
[![License: MIT](https://img.shields.io/badge/License-MIT-10B981?style=for-the-badge)](LICENSE)

*Fast, non-destructive raw NTFS Master File Table (MFT) scanning and selective cluster recovery wrapped in a modern, translucent Acrylic Glass desktop interface.*

</div>

---

## Overview

**FileRescue** is a native Windows desktop utility for discovering and recovering deleted files and folders from NTFS volumes and raw disk images (`.img`, `.raw`, `.bin`). Built with a clean separation between its low-level recovery engine (`filerescue-core`) and its hardware-accelerated GUI (`filerescue-ui`), FileRescue scans raw MFT records off the main thread, estimates file recoverability against the `$Bitmap` cluster allocation table, and safely restores selected items without modifying the source drive.

---

## Key Features

| Feature | Description |
| :--- | :--- |
| **Raw NTFS MFT Scanning** | Parses NTFS boot sectors (`$MFT`, `$Bitmap`) and reconstructs deleted file/folder hierarchies and original paths. |
| **Disk Image Support** | Scan physical Windows volumes (`\\.\X:`) or offline raw disk image files (`.img`, `.raw`, `.bin`). |
| **Recoverability Health Check** | Checks cluster allocation status to classify items as **Good**, **Partial**, **Overwritten**, or **Unknown**. |
| **SSD TRIM Awareness** | Queries Windows storage properties to warn when a drive has active TRIM (where deleted clusters may be zeroed). |
| **Same-Drive Overwrite Guard** | Detects when the chosen output folder resides on the scanned source drive and displays prominent live + modal warnings. |
| **Acrylic Glass UI & Themes** | Translucent frosted-glass panels over an atmospheric backdrop with smooth hover/selection animations and a **System / Dark / Light** theme switcher. |
| **Virtual-Scrolled Results** | Handles 100,000+ discovered items smoothly with instant search, category filters (`Files`, `Folders`, `Photos`, `Docs`, `Videos`, `Archives`), and `Good Health Only` filtering. |
| **Folder-Aware Selection** | Checking or unchecking a deleted folder automatically toggles all discovered items nested inside it. |

---

## Architecture

FileRescue is organized as a two-crate Cargo workspace so the recovery engine remains cleanly decoupled from the UI layer and independently testable.

```mermaid
flowchart LR
    subgraph UI["filerescue-ui (egui / eframe)"]
        MAIN["main.rs\nApp State, Virtual Table,\nFilters & Modals"]
        THEME["theme.rs\nAcrylic Glass Palette,\nBackdrop & Animations"]
        MAIN --- THEME
    end

    subgraph WORKER["Background Worker Threads"]
        SCAN["Scan Thread\nmpsc::Sender + AtomicBool"]
        REC["Recovery Thread\nmpsc::Sender + AtomicBool"]
    end

    subgraph CORE["filerescue-core"]
        IO["io.rs\nVolumeReader, ImageFileReader,\nDrive Enumeration & TRIM"]
        NTFS["ntfs.rs\nBoot Sector, MFT Parser,\nDataRun & $Bitmap Health"]
        RECOV["recovery.rs\nSafe Cluster Extraction &\nSame-Drive Validation"]
        LIB["lib.rs\nPublic API & RescueError"]
    end

    OS["Windows Win32 Storage APIs\n& Raw Disk / .img Files"]

    MAIN -->|"Start / Cancel"| WORKER
    WORKER -->|"Progress & Results"| MAIN
    SCAN --> NTFS
    REC --> RECOV
    NTFS --> IO
    RECOV --> IO
    IO --> OS
```

### How It Works

1. **Source Selection (`io.rs`)**: Enumerates mounted Windows drives via Win32 APIs (filesystem, free/total bytes, drive kind, and TRIM status) or opens a raw disk image via `ImageFileReader`.
2. **Non-Blocking Scan (`ntfs.rs`)**: Spawns a background thread that reads the NTFS boot sector, walks MFT records, reconstructs parent-child paths, and checks data runs against `$Bitmap` to compute `RecoveryHealth`.
3. **Filtering & Selection (`main.rs`)**: Results stream back over `std::sync::mpsc` and are indexed for instant search and category filtering inside a virtual-scrolled table.
4. **Safe Recovery (`recovery.rs`)**: Validates the destination directory (`validate_output_dir` / `is_same_drive`), then reads resident or non-resident data runs and writes recovered files with optional directory-structure preservation.

---

## Folder Structure

```text
FileRescue/
├── Cargo.toml                              # Workspace manifest & shared dependencies
├── Cargo.lock                              # Locked dependency versions
├── README.md                               # Project documentation
└── crates/
    ├── filerescue-core/                    # Core raw I/O, NTFS parser & recovery engine
    │   ├── Cargo.toml
    │   ├── src/
    │   │   ├── lib.rs                      # Public exports, DeletedFile, RecoveryHealth, RescueError
    │   │   ├── io.rs                       # RawReader trait, VolumeReader, ImageFileReader, list_drives
    │   │   ├── ntfs.rs                     # NtfsBootSector, scan_ntfs, MFT & $Bitmap parsing
    │   │   └── recovery.rs                 # recover_items, validate_output_dir, is_same_drive
    │   └── tests/
    │       └── ntfs_recovery_tests.rs      # Integration tests for NTFS scanning & selective recovery
    └── filerescue-ui/                      # Native Windows GUI (egui / eframe)
        ├── Cargo.toml                      # UI crate manifest (optional `require-admin` feature)
        ├── app.manifest                    # Windows UAC manifest requesting Administrator privileges
        ├── build.rs                        # Embeds app.manifest when `require-admin` is enabled
        └── src/
            ├── main.rs                     # Application state, layout, controls & virtual table
            └── theme.rs                    # Acrylic glass theme palette, backdrop & animations
```

---

## Visual Theme & Color Palette

The UI uses a layered **Acrylic Glass** aesthetic with semantic color coding so warnings, health states, and primary actions remain immediately scannable in both **Dark** and **Light** modes:

| Role | Dark Mode | Light Mode | Usage |
| :--- | :--- | :--- | :--- |
| **Backdrop Base** | `#0A0E17` | `#ECF2FA` | Deep atmospheric canvas behind translucent panels |
| **Primary Accent** | `#3B82F6` | `#2563EB` | Active selections, `Scan for Deleted Files` CTA, badges |
| **Recovery Emerald** | `#10B981` | `#059669` | `Recover Selected` CTA, `Good` health, success banners |
| **Warning Amber** | `#FBBF24` | `#B45309` | SSD TRIM notice, Same-Drive live & modal warnings |
| **Danger Rose** | `#F87171` | `#B91C1C` | `Overwritten` health status, error banners |

---

## Getting Started

### Prerequisites

- **Windows 10 or Windows 11** (x64)
- **[Rust Toolchain](https://rustup.rs/)** (Edition 2021, `stable-x86_64-pc-windows-msvc`)
- **Visual Studio 2022 Build Tools** (or Visual Studio with the *Desktop development with C++* workload for `link.exe`)

> [!IMPORTANT]
> Reading raw physical volumes (`\\.\C:`, `\\.\D:`, etc.) on Windows requires **Administrator privileges**. Scanning offline `.img` / `.raw` / `.bin` disk images works without elevation.

### Build & Run

```powershell
# 1. Clone the repository
git clone https://github.com/your-org/FileRescue.git
cd FileRescue

# 2. Run the test suite
cargo test --workspace

# 3. Launch the GUI (development build)
cargo run -p filerescue-ui

# 4. Build an optimized release binary
cargo build --release -p filerescue-ui

# 5. Optional: Build with embedded UAC Administrator manifest
cargo build --release -p filerescue-ui --features require-admin
```

---

## Safety & Recovery Best Practices

- **Avoid writing to the source drive**: Saving recovered files onto the same drive you are scanning can overwrite the unallocated clusters of other deleted files. Always recover to a separate drive or USB stick when possible.
- **Act quickly on SSDs**: Modern SSDs with TRIM enabled may erase unallocated blocks shortly after deletion.
- **Use Disk Images for critical data**: If a drive is failing, create a raw `.img` backup first and scan the image file in FileRescue.

---

## Contributing

Contributions are warmly welcome! Whether you want to improve filesystem support, add unit tests, or refine the UI:

1. **Fork** the repository and create a feature branch (`git checkout -b feat/your-feature`).
2. **Keep core and UI decoupled**: Put filesystem/recovery logic in [`crates/filerescue-core`](crates/filerescue-core) and presentation logic in [`crates/filerescue-ui`](crates/filerescue-ui).
3. **Verify everything builds & passes**:
   ```powershell
   cargo test --workspace
   cargo clippy --workspace
   ```
4. **Open a Pull Request** describing what changed and how it was tested.

### Great Areas to Contribute
- Additional filesystem parsers (e.g., **exFAT**, **FAT32**) in `filerescue-core`
- File-signature (header/footer) deep carving for damaged MFT records
- File preview pane for images and text files before recovery
- Automated UI/integration benchmarks

---

## License

Licensed under the [MIT License](Cargo.toml).
