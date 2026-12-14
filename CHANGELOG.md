# Changelog

This log records user-facing changes. Planned work lives in the [roadmap](ROADMAP.md). Version headings receive dates when a release ships.

## [Unreleased]

### Added

- Added the staged implementation roadmap, static audit, and contribution and security guidance.
- Added the MIT license text, issue and pull request templates, and a Windows CI workflow.

### Changed

- Updated the README to describe current NTFS image support, recovery limitations and planned work.

## [0.1.0] · Source baseline

This entry describes the version declared in the workspace manifest. A publication date is unavailable in this checkout.

### Added

- Windows desktop app for scanning NTFS volumes and raw images of NTFS volumes.
- Discovery of unused MFT records, basic path reconstruction, and best-effort Recycle Bin metadata pairing.
- Selective extraction of resident files and ordinary nonresident streams, with optional directory structure preservation.
- Allocation-based health estimates, a drive-letter destination warning, scan and recovery progress, and result filtering.
- Synthetic NTFS test coverage for discovery and selective extraction.

See the [static audit](AUDIT.md) for the limitations of this baseline.
