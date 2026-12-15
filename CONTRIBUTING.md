# Contributing to FileRescue

Start with the [roadmap](ROADMAP.md) and [audit](AUDIT.md). Pick a planned item and keep the associated `FR-NNN` identifier in the branch, commit subject or pull request title. Use the proposed subject as a starting point. A small change with a reproducible example is easier to validate than several unrelated fixes.

## Build and validate

Use a Windows x64 development machine with stable Rust for the MSVC target and Visual Studio Build Tools with the Desktop development with C++ workload. The Windows [CI workflow](.github/workflows/ci.yml) tests the locked workspace and builds the optional elevation-feature app.

```powershell
cargo test --workspace --locked
cargo build --locked -p filerescue-ui
cargo build --locked -p filerescue-ui --features require-admin --target-dir target\require-admin
```

Use ordinary isolated images for repeatable tests. Hardware checks should use disposable sources and a separate recovery destination. For engine changes, report fixture origin, geometry, expected discovery and output, and verification results. A hash of a recovered file alone does not establish that the file matches the original. For UI changes, report Windows version, display scaling and the workflow exercised. Mention validation that remains pending.

Keep filesystem and output-safety logic in the core crate. Keep presentation and job orchestration in the UI crate. Use generated fixtures or sanitized test images. Never commit private disk images, real recovered data, keys or personal paths.

See the [recovery fixture guide](crates/filerescue-core/tests/RECOVERY_FIXTURES.md) for the quick-scan ground truth, the opt-in regression expectations, and Windows packaging checks.

For changes to output publication, run the [FR-006 Windows checks](crates/filerescue-core/tests/RECOVERY_FIXTURES.md#before-committing-fr-006) as well. The write-fault fixtures use a local NTFS temp directory and run without elevation.

For changes to scan or recovery cancellation, progress, or background job handling, run the [FR-007 Windows checks](crates/filerescue-core/tests/RECOVERY_FIXTURES.md#before-committing-fr-007).

## Open a change

Use [AGENTS.md](AGENTS.md) for the repository maintenance checklist before handing off a change.

1. Reference the roadmap ID and describe the before-and-after behavior.
2. Add a targeted regression test for changed detection, extraction or write safety when existing coverage misses the behavior.
3. Record the required validation and remaining limitations in the pull request. Add user-facing changes under **Unreleased** in [CHANGELOG.md](CHANGELOG.md).
4. Update the relevant roadmap row with verification evidence when the work is accepted. Follow [SECURITY.md](SECURITY.md) for risks that warrant a private report.

## Prepare a release

For the 0.2.0 engine release, run the [combined FR-008 and FR-009 Windows checks](crates/filerescue-core/tests/RECOVERY_FIXTURES.md#before-committing-fr-008-and-fr-009) and retain the command results, hardware matrix, hashes and gaps in the release PR. Confirm the roadmap gate for the proposed version. Review the supported source and stream matrix, and finish the Windows smoke tests for that build. Move the relevant changelog entries under the release version and date. Update the workspace version and lockfile together on a Rust-enabled machine. Tag the validated commit, produce checksums for published assets, and document signing status. This repository's CI runs checks only. Publication remains a maintainer action.
