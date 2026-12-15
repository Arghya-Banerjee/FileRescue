# FileRescue workspace instructions

## Start a change

- For roadmap work, read the relevant item in [ROADMAP.md](ROADMAP.md), use its `FR-NNN` ID, and keep the change scoped to that item. Use [AUDIT.md](AUDIT.md) for the original findings and source references.
- Keep the planned order of recovery engine work, then GUI, then quality-of-life work. Follow the user's scope for the current task.

## Review the affected files before handoff

| If the change affects… | Update… |
| --- | --- |
| Which required files exist | Add, remove, or rename the corresponding paths in `check-files.bat` when present. Include project sources, tests, docs, assets, manifests, and GitHub configuration that must transfer. Editing a file at the same path leaves the list valid. |
| User-visible behavior, a fix, compatibility, or packaging | Add a brief entry under **Unreleased** in [CHANGELOG.md](CHANGELOG.md). Include the roadmap ID where it helps trace the change. |
| How users install, run, or use FileRescue | Update [README.md](README.md) to match the current behavior. Update [CONTRIBUTING.md](CONTRIBUTING.md) when development or release steps change. |
| A planned roadmap item | Record its status and available verification evidence in [ROADMAP.md](ROADMAP.md). Keep Windows verification pending until it has run. |

## Validate and hand off

- Run `check-files.bat` when available after changing the required file list or preparing a transfer. The script is Git-ignored and must be carried separately when transferring through Git.
- Use static checks in this editing workspace. Run Rust builds and tests on the Rust-enabled Windows test machine or CI using [CONTRIBUTING.md](CONTRIBUTING.md).
- Keep maintenance edits tied to the actual change.

### Final handoff order

1. **Changes.** Summarize the work and any relevant limitations.
2. **Testing.** Give the exact commands to verify the change and the expected results. State which checks ran and which are pending.
3. **Changed files.** List only repository-relative paths, one per line, without per-file descriptions.
4. **Branch name.** Suggest a new branch name. Use the roadmap ID when applicable, for example `fr-001/recovery-regression-fixtures`.
5. **Commit message.** Provide a concise subject and a short body explaining what changed and why. Include the roadmap ID when applicable.
6. **Pull request.** Provide a title and a ready-to-paste description with a brief summary and testing status. Include the roadmap ID when applicable.
