# Rune source manifests

The app uses the Rune checkout at `../../../../rune`, pinned for this migration
to `f73f72cdc563534e4f7de9f5a79bed007ac42384`. Each small manifest here points
its `lib.path` at that checkout's crate source. This keeps Cargo's workspace root
inside the standalone app (the repository nests the Rune checkout inside a
different workspace), so neither workspace root manifest needs to be edited.

The ignored checkout must be provisioned locally at the exact revision above
from `https://github.com/anomalyco/rune.git`. Builds do not clone or fetch it.
`scripts/prepare-rune.sh` verifies that revision and idempotently applies the
tracked patches in `apps/rune-dbms/patches/`. Both `make check-rune` and
`make reopen-rune` run this preparation before Cargo; a missing checkout,
unexpected revision, or conflicting patch fails the build without resetting
local changes. For direct Cargo invocations, run `sh scripts/prepare-rune.sh`
first.

The Rune shim enables the native macOS features used by the app and leaves the
Linux D-Bus feature disabled. This also avoids resolving Rune's optional Tokio
requirement against MyDBMS's exact Tokio pin. `rune-kit` and the OpenCode theme
use the same upstream crate source and assets. Optional Mermaid and test-only
reference renderer manifests are resolution stubs; neither is enabled or linked
by this app.
