# Changelog

This log records user-facing changes. Planned work lives in the [roadmap](ROADMAP.md). Version headings receive dates when a release ships.

## [Unreleased]

## [0.2.0]

### Added

- FR-001 adds deterministic NTFS recovery fixtures and captures the 0.1.0 quick-scan baseline.
- Added the staged implementation roadmap, static audit, and contribution and security guidance.
- Added the MIT license text, issue and pull request templates, and a Windows CI workflow.

### Changed

- FR-009 documents the 0.2.0 integrity release gate, with a reproducible desktop fixture, both Windows builds, hardware coverage, and a PR evidence checklist.
- Updated the README to describe current NTFS image support, recovery limitations and planned work.

### Fixed

- FR-008 reports device TRIM separately from seek penalty, counts allocation evidence across each mapped range, and withholds conflicted or unresolved files. Published files and salvage prefixes report SHA-256 separately from original-content verification.
- FR-007 checks cancellation during recovery and NTFS scan stages. The desktop app counts handled, written and committed bytes separately, shows each file issue, and clears Busy if a worker exits without a result.
- FR-006 publishes recovered files only after staging, length validation and a flush. The final rename preserves existing items, and the recovery summary distinguishes complete, partial, failed, skipped and cancelled items. An opt-in mode can save a readable prefix as a `.partial` file.
- FR-005 resolves the destination volume before live recovery and binds same-volume approval to the planned outputs. The writer blocks reparse traversal, checks available space, and reserves files and directories without overwriting existing items.
- FR-004 rejects torn NTFS records and invalid attributes, refuses exports with missing initialized data or unsupported stream types, and reports unreadable logical byte ranges. Explicit sparse and uninitialized ranges recover as zeros.
- FR-003 rejects invalid NTFS geometry and truncated sources, bounds and aligns raw volume reads, and reports failed byte ranges with the underlying I/O error.
- FR-002 binds recovery to the source opened during scanning. Changing sources clears the old results, and recovery rejects a replaced image or reassigned drive letter.

## [0.1.0] · Source baseline

This entry describes the 0.1.0 source baseline. A publication date is unavailable in this checkout.

### Added

- Windows desktop app for scanning NTFS volumes and raw images of NTFS volumes.
- Discovery of unused MFT records, basic path reconstruction, and best-effort Recycle Bin metadata pairing.
- Selective extraction of resident files and ordinary nonresident streams, with optional directory structure preservation.
- Allocation-based health estimates, a drive-letter destination warning, scan and recovery progress, and result filtering.
- Synthetic NTFS test coverage for discovery and selective extraction.

See the [static audit](AUDIT.md) for the limitations of this baseline.
