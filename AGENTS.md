# Working on pasmo

Use English for project documentation, code, comments, diagnostics, examples, commit messages and review material. The only exception is translated GUI text. Keep public screenshots in English. Preserve user data, protocol tokens and third-party notices as supplied.

## Before editing

- For device, transport or session changes, read [Architecture](docs/architecture.md) and the [hardware checks](docs/implementation-plan.md). Never send a hardware write without explicit permission for that operation. Never retry an uncertain write, even on a different connection.
- For GUI changes, read [Localization](docs/development.md#localization). Ship English and Polish together, including error states, accessibility labels and native menus. Keep translations out of `pasmo-core`.
- For builds, dependencies, packaging or CI, read [Development](docs/development.md). For the reasons behind the stack or protocol choices, see [Research](docs/research-stack.md).

## Keep documentation current

Update affected documents in the same change as the behavior they describe. Before committing, check each applicable row:

| Change | Update |
| --- | --- |
| Getting started, product scope or support claims | [README](README.md) |
| Controls, connection steps, profiles, privacy or recovery | [User guide](docs/user-guide.md) |
| Module boundaries, session rules or device limits | [Architecture](docs/architecture.md) |
| Toolchain, checks, localization or distribution | [Development](docs/development.md) |
| Milestones, release criteria or physical test evidence | [Implementation plan](docs/implementation-plan.md) |

Keep one authoritative explanation per topic and link to it. Preserve the research as a dated snapshot. Distinguish implemented features from hardware-verified combinations. Record the app version, OS, device, firmware, connection and result for each hardware test. Never include device identifiers or secrets.

## Before handing off

Run the relevant checks in [Development](docs/development.md#checks). For GUI changes, exercise the affected view in both languages. Verify edited Markdown links, commands and UI names against their targets. Report what passed and what still requires hardware, permissions or signing credentials.
