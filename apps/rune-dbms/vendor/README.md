# Rune source manifests

The app uses the Rune checkout at `../../../../rune`, pinned to upstream
`cca5df6fafb4721d96fe105f126ebfd2ec351bb6` with no local patches. Each manifest
here mirrors the upstream crate manifest (workspace-inherited fields inlined,
dev-dependencies/tests dropped) and points `lib.path` and `build` at that
checkout. This keeps Cargo's workspace root inside the standalone app, so
neither workspace root manifest is edited. The app workspace `exclude`s
`vendor/` so these shims are not workspace members.

Build scripts run from the shim directory, so `rune/src` and
`rune-highlights/vendor` are symlinks into the checkout. The app's
`[patch.crates-io]` mirrors Rune's own vendored crates (wgpu-hal, winit,
parley_engine, accesskit_*), which upstream requires of every app.

The ignored checkout must be provisioned locally at the exact revision above
from `https://github.com/anomalyco/rune.git`. Builds do not clone or fetch it.
`scripts/prepare-rune.sh` only verifies that revision; `make check-rune` and
`make reopen-rune` run it before Cargo. For direct Cargo invocations, run
`sh scripts/prepare-rune.sh` first.

Deviation: the `native-file-dialog` feature omits rfd's Linux `dbus` backend,
whose zbus dependency needs a newer Tokio than MyDBMS's exact Tokio pin.
