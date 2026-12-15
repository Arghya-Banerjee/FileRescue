# FileRescue implementation roadmap

**Current baseline** · 0.1.0 source snapshot  
**Delivery order** · Recovery engine → GUI → quality of life → backlog review

The first goal is reliable NTFS detection and extraction on hard drives, SSDs and raw images. The GUI redesign starts after the functional release gate. Small UI changes needed to enforce engine safety or report outcomes belong with the engine change that requires them.

The detailed findings and source references live in [AUDIT.md](AUDIT.md). This roadmap owns planned work. [CHANGELOG.md](CHANGELOG.md) records delivered changes.

## Tracking work

- Keep each `FR-NNN` ID stable. The titles below are suggested commit subjects. One ID can use several reviewable commits. Prefix follow-up commits with the same ID.
- Every row starts **Planned**. Update states to **In progress**, **Verified**, or **Deferred** by appending the state and evidence to the row. The PR or commit should record fixture names, results and any uncovered cases. Deferred items need a reason and a follow-up ID if split out.
- Move a delivered item into `CHANGELOG.md` under **Unreleased** as a user-facing change. Use the ID to trace the requirement. Record release versions and dates when releases actually ship.
- Version numbers are provisional. Each milestone gate must pass before the next milestone begins. The ordering is deliberate within the engine, with fixture work and implementation repeated in small slices.
- Static review can establish the code path. Windows build, device and benchmark claims require evidence from the appropriate runner or hardware.

## Functional release A · 0.2.0 · Trustworthy recovery

| ID and proposed commit subject | Scope | Evidence to close |
| --- | --- | --- |
| `FR-001 test: establish recovery regression fixtures` | Build a deterministic image builder and fault-injecting reader, use unique scratch destinations, and capture the 0.1.0 quick-scan baseline. Add fixtures first for short mapping, torn record, source replacement, output collision, cancellation and interrupted write. | **In progress.** The [fixture guide](crates/filerescue-core/tests/RECOVERY_FIXTURES.md) records the baseline and six opt-in regressions. Windows compilation, test results and binary smoke checks are pending. |
| `FR-002 fix: bind recovery plans to scanned media` | Introduce immutable scan sessions and stable input identity. Keep the opened source and media details associated with each result. Pin recovery to that session and validate any reopen. | **Implemented.** Static review traces recovery to the session's retained reader and results. Automated fixtures cover path replacement before recovery and after validation. Windows build, test and GUI smoke results are pending, including source selection and drive-letter reassignment. See the [FR-002 checks](crates/filerescue-core/tests/RECOVERY_FIXTURES.md#before-committing-fr-002). |
| `FR-003 fix: validate geometry and raw volume read bounds` | Check boot geometry, sector alignment, record and batch sizes, VCN/LCN arithmetic, volume bounds and buffer limits. Preserve native read errors and identify bad byte ranges. | **Implemented.** Static review traced checked NTFS geometry, MFT buffers, run arithmetic and aligned raw reads to the Windows volume length. Fixtures cover malformed and truncated sources, run bounds, and simulated 512n, 512e and 4Kn tail transfers. Windows compilation, fixture results and the live device matrix are pending. See the [FR-003 checks](crates/filerescue-core/tests/RECOVERY_FIXTURES.md#before-committing-fr-003). |
| `FR-004 fix: reject torn records and incomplete extent maps` | Enforce fixups, attribute-local bounds and mapping-pair validation. Track allocated, initialized and logical sizes. Represent mapped, sparse, uninitialized, missing and unreadable ranges. Detect unsupported compressed, encrypted and special streams before export. | **Implemented.** Static review traced strict record fixups, attribute-local bounds, and exact VCN coverage to the stream reader and export preflight. Fixtures cover torn records, missing initialized bytes, sparse and uninitialized output, unreadable ranges, and unsupported streams. Windows compilation and fixture results are pending. See the [FR-004 checks](crates/filerescue-core/tests/RECOVERY_FIXTURES.md#before-committing-fr-004). |
| `FR-005 fix: enforce safe destinations in the recovery writer` | Resolve and compare actual volumes, check destination containment and control reparse traversal. Plan safe names, file/directory collisions and capacity. Apply checks to every caller and bind confirmation to the immutable plan. | **Implemented.** Static review traced resolved volume checks and handle-relative exclusive creation to both recovery entry points. Fixtures cover volume aliases, reparse barriers, reserved names, and late and exhausted collisions. Windows compilation, fixture results, and desktop smoke checks are pending. See the [FR-005 checks](crates/filerescue-core/tests/RECOVERY_FIXTURES.md#before-committing-fr-005). |
| `FR-006 fix: publish recovered files atomically` | Stage output on the destination filesystem. Commit with no-replace semantics after verified writes and finalization. Track complete, partial, failed, skipped and cancelled outcomes. Offer deliberate salvage as a separate mode. | Mid-write failure, disk full, a bad source range and interruption leave no partial file under a completed name. Successful fixture outputs match their expected hashes. |
| `FR-007 fix: report recovery progress and cancellation by chunk` | Make recovery cancellable during file streaming and scan stages where control is available. Separate bytes handled, written and committed. Propagate worker disconnection, terminal state and per-file errors. | Cancelling the only large file reaches a terminal state and follows its staging policy. Progress stays meaningful with failures, and an unexpected worker exit clears Busy. |
| `FR-008 fix: distinguish SSD trim support from readable data` | Query discard support explicitly instead of inferring it from seek penalty. Calculate allocation coverage accurately using bitmap ranges. Report free, reused, unknown and sparse ranges separately from read success and content validation. Withhold conflicted ranges by default and refresh live evidence where useful. | SSD/HDD and unknown-capability fixtures show distinct states. A free or zero-filled physical range never implies intact data. Known structural or hash mismatches are reported. |
| `FR-009 test: verify recovery integrity release gates` | Run the documented regression and fault matrix, Windows builds with and without the elevation feature, and the compatibility checks relevant to changed I/O. Document supported streams and known limitations. | Zero false complete outcomes on the integrity corpus, zero unintended source writes or overwrites, and explicit gaps in the release notes. Retain evidence in the release PR. |

**0.2.0 gate** · The writer fails safely on ambiguous input and users can distinguish what was recovered from what was observed. Completion means the expected bytes were read and committed under the chosen policy. Output hashing identifies the result. A known-original hash match or a named format verification check is reported separately.

## Functional release B · 0.3.0 · Higher NTFS detection and verified extraction

| ID and proposed commit subject | Scope | Evidence to close |
| --- | --- | --- |
| `FR-010 feat: bootstrap a complete NTFS metadata view` | Support the backup boot record and applicable MFT mirror records. Assemble MFT and bitmap extension attributes by validated record sequence, stream name and VCN. Preserve scan results across bounded unreadable regions. | Recover candidates beyond the first MFT extent and from a valid redundant bootstrap. A damaged region is reported with exact coverage rather than losing the scan. |
| `FR-011 feat: resolve NTFS links and metadata-only candidates` | Preserve file references, alternate names and hard links. Reconstruct ancestry only where sequences match. Keep data-backed unnamed candidates and label uncertain paths. | Fixtures cover reused parent slots, hard links, deep paths, cycles and orphan candidates without merging unrelated files. |
| `FR-012 feat: recover validated Recycle Bin entries` | Handle allocated and purged Recycle Bin entries and validated `$I`/`$R` matches. Preserve original path, original size, deletion time and folder descendants where evidence permits. | Restored names and paths match independent ground truth. Wrong ancestry, ambiguous pairings and truncated records are reported. |
| `FR-013 feat: extract sparse and compressed NTFS streams` | Implement explicit sparse output, initialized-size semantics and validated NTFS compression units. Inventory named streams and preserve unsupported EFS/WOF states with reasons. | Independent NTFS images verify sparse and compressed outputs by hash, including unit-boundary and fragmented cases. |
| `FR-014 feat: scan NTFS volumes inside partitioned images` | Validate bounded GPT/MBR partition slices and choose an NTFS volume explicitly. Identify unsupported or locked sources before an NTFS scan starts. | Correct candidates from standalone NTFS, GPT and MBR images. Invalid bounds, malformed partitions and unsupported formats produce actionable statuses. |
| `FR-015 feat: recover candidates from NTFS metadata remnants` | Add a bounded deep scan for directory index evidence and valid inactive record fragments. Keep provenance, confidence and deduplication. Treat journal evidence as a name/path clue. | Measure improved detection after primary metadata loss and document false positives on negative controls. |
| `FR-016 feat: carve selected file formats with validation` | Add opt-in signature scans for a small, explicitly supported format set. Check boundaries and internal structure, deduplicate overlapping candidates and cap false-positive work. | Report precision and hash-verified extraction on intact, truncated and fragmented examples. Signature-only hits carry limited confidence. |
| `FR-017 perf: streamline extent reads and benchmark recovery` | Reuse aligned buffers, use sequential extent cursors, cap on-demand bitmap storage, and measure I/O locality before changing concurrency. Ship reproducible comparison methodology and results. | Compare against 0.1.0 and selected tools on identical images and budgets. Report detection recall, false positives, name fidelity, hash-verified output, first result, elapsed time and peak memory. |

**0.3.0 gate** · Demonstrate higher detection recall and verified extraction on agreed fixture classes and quantify speed and precision. Preserve the 0.2.0 safety gate. Break out traditional HDD deletion, SSD deletion with discard observed, SSD deletion with unknown discard state, resident data, and intentionally overwritten data. Keep quick-scan and deep-scan results separate.

### SSD and TRIM acceptance rules

- Record trim capability, source type and observation time separately. On a live source the MFT, allocation bitmap and content can come from different points in time.
- A free cluster is an allocation observation. Device-returned zeros may be the original bytes or a result of discard. Use metadata, structure and known hashes where available, and express uncertainty when they cannot distinguish the cases.
- Validate with Windows-created fixtures and independently captured ground truth. Exercise freshly deleted data, observed zero reads after discard, resident records, partial reuse, and images acquired before and after deletion. Simulated zero reads cover code behavior; hardware tests cover device behavior.
- Report detection and exact content recovery independently. For a file whose payload has been discarded, surviving names, sizes and path evidence still count as detection. An offline image or backup captured earlier may contain the payload. Benchmark claims should identify which source was evaluated.

## GUI release · 0.4.0 · Responsive recovery workspace

| ID and proposed commit subject | Scope | Evidence to close |
| --- | --- | --- |
| `FR-018 refactor: separate job state from egui rendering` | Model source, scan, review, recovery and terminal states. Discover drives asynchronously, deliver bounded result batches and coalesce progress. Provide stable row IDs and background indexing. | Scroll, selection and search stay responsive under scan load. Stale events cannot replace a newer session. |
| `FR-019 feat: build a resizable results workspace` | Create a compact source sidebar, sortable columns, breadcrumbs, folder navigation and optional inspector. Use original FileRescue styling informed by Prism, Arke and rustyfiles. | Verify dense results, long names, Unicode and narrow layouts at 100%, 150% and 200% scaling. |
| `FR-020 feat: add evidence preview and selection review` | Display provenance and readable ranges, run bounded previews off-thread and show explicit recursive, filtered and hidden selection. Provide a destination review sheet and a persistent activity view. | Verify correct selection of mixed folders and filtered results. Preview failures remain isolated and each job opens its own destination. |
| `FR-021 test: verify workspace accessibility and responsiveness` | Test keyboard navigation, screen-reader control names, focus, contrast, reduced motion and responsive behavior. Establish a repeatable 100k-row benchmark. | Report hardware and p95 frame/search latency. Validate at least one Windows screen-reader path and document any remaining gaps. |

**0.4.0 gate** · The comparative feel comes from a responsive results browser and clear job states. Ship only after the UI meets measured interaction budgets and preserves validated recovery behavior.

## Quality-of-life release · 0.5.0

| ID and proposed commit subject | Scope | Evidence to close |
| --- | --- | --- |
| `FR-022 feat: persist workspace preferences` | Remember theme, density, columns and pane widths. Provide reset and migration defaults. | Preferences survive upgrade and restart. Scanned file paths and source IDs are stored only when the user explicitly saves a session. |
| `FR-023 feat: add recovery reports and useful shortcuts` | Export redacted reports, copy original/output paths, support common keyboard actions, and retry eligible failures against verified session identity. | Verify that exported reports have clear outcome categories and offer control over private path content. |
| `FR-024 build: package and document Windows releases` | Document reproducible builds and supported platforms. Produce portable assets and checksums, validate normal and elevated builds, and distinguish signing status. | A clean Windows test system can verify published checksums and exercise startup, image scan and safe export. |
| `FR-025 docs: publish recovery support and limitations` | Add end-user guidance aligned to the actual releases, including image scope, SSD limits, known performance and how to report problematic fixtures privately. | Screenshots, compatibility statements and benchmark numbers match the tagged build and dated evidence. |

**0.5.0 gate** · An independent user can find the right Windows build, verify the package, understand recovery evidence and report problems without exposing recovered content.

## Backlog review after 0.5.0

Review corpus results and real issue reports before assigning another milestone or new IDs. Possible follow-ups include resumable acquisition with a bad-range map, interrupted-job resume against immutable sources, supported exFAT/FAT32 providers, richer damaged-partition discovery, and additional validated formats. Promote an item only after specifying its sample data, measurable benefit, and effect on scan time and recovery safety.
