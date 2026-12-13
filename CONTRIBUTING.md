# Contributing to pasmo

Use English for issues, pull requests and screenshots. For sensitive reports, follow the [security policy](SECURITY.md) instead of opening a public issue.

## Report a problem or a hardware result

Search existing issues first. Choose **Bug report** for a reproducible problem or **Device compatibility** for a hardware result, including a successful one. Report the exact connection tested. A successful read does not establish write support. Do not change device settings just to submit a report. Remove device identifiers, addresses, local paths and personal data from attachments.

## Submit a change

1. Fork the repository, branch from `main` and follow the [build instructions](docs/development.md#prerequisites). You can edit and test profiles offline.
2. Keep the change focused. For GUI work, follow the [localization rules](docs/development.md#localization) and exercise both English and Polish. For device changes, read the [session rules](docs/architecture.md) and [hardware checks](docs/implementation-plan.md#hardware-checks). Never retry an uncertain write.
3. Run the [local checks](docs/development.md#checks). Update the relevant guide and include tests for changed behavior where practical. Preserve license notices and document the source and license of new assets.
4. Open a pull request describing the problem, the change, checks run and anything left untested. Distinguish simulated results from physical tests. Include English screenshots for visible changes.
