#!/bin/sh
# Regenerate assets/i18n/template.toml from the sources (every tr("…"), trf!("…"),
# trn!("…", "…") and n_("…") call, plus the labels of the lower crates), then check
# all translations against it.
set -e
cd "$(dirname "$0")/.."
CAPTARE_UPDATE_I18N=1 cargo test -p captare --quiet i18n
cargo test -p captare --quiet i18n
