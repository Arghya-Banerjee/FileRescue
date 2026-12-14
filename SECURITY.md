# Security policy

Report credible risks involving writes outside the recovery destination, unexpected source writes, disclosure of other files' contents, elevation boundaries, or unsafe processing of disk images privately.

Use **Security → Report a vulnerability** if private reporting is available on the GitHub repository. If it is unavailable, contact the maintainer through an established private channel. For an ordinary recovery issue, use the bug template with a synthetic example or redacted details.

Include the affected version or commit, Windows version, source type, expected behavior and impact. Describe the minimum steps to observe the issue. Redact paths, volume identifiers, filenames and any recovered content. Keep disk images and sensitive files out of public issues, pull requests and CI logs. Coordinate disclosure with the maintainer once the report has been assessed.

The current development branch is the focus for fixes. Check the [changelog](CHANGELOG.md) for release status.
