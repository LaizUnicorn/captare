# Contributing to Captare

Thanks for helping. Bug reports, translations, documentation and code are all welcome.

## Reporting a bug

Open an issue with:

- what you did, what you expected and what happened instead;
- your Captare version (`captare --version`) and how you installed it (package, Flatpak,
  AppImage, built from source);
- your operating system and desktop, and whether it's Wayland or X11;
- the debug report: reproduce the problem, then choose Debug → Save Debug Report. It has
  the log, your settings without passwords, your monitors and the latest crash.

Check logs and screenshots before attaching them: they can show file names, upload links
or parts of your screen.

**Security problems:** please don't open a public issue. Use GitHub's
[private vulnerability reporting](../../security/advisories/new) instead.

## Translating

Translations are TOML files in [`assets/i18n/`](assets/i18n). Copy `template.toml` to
your language's code, translate the values, run `scripts/strip-i18n.sh` to take out the
comments saying where each text appears (`template.toml` keeps them), and run
`scripts/update-i18n.sh` to check it. Corrections to the existing translations are especially welcome: they were
machine-made and reviewed only lightly.

## Changing the code

[docs/development.md](docs/development.md) explains how to set up the tools, build and
run Captare, run a development copy next to your installed one, test, debug and build
packages.

Before opening a pull request:

1. Run the checks CI runs:
   ```sh
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   ```
2. If you changed interface text, run `scripts/update-i18n.sh`.
3. Keep the change focused on one thing, and match the style of the surrounding code.
   Don't run `cargo fmt` on the whole project: the code isn't rustfmt-formatted, and it
   would rewrite thousands of unrelated lines.
4. Describe what changed and how you tested it, on which desktop if it's about capture,
   shortcuts or windows.

CI builds the Debian and Windows packages for your pull request, and the other Linux ones too
when it touches the packaging or the dependencies, and installs each one on a clean system.
The packages appear as downloads on the CI run's page, so reviewers can try your change.

## Privacy

Captare promises to send nothing anywhere unless the user asks it to. Changes must keep
that promise: no telemetry, and no network access the user didn't start other than the
update check described in the README, which can be turned off. Tests must never contact real services; use the local mock server
(`captare_upload::mock`).

## License

By contributing, you agree that your contribution is licensed under the
[GPL-3.0-or-later](LICENSE), like the rest of Captare.
