.PHONY: run reopen open open-rune reopen-rune check check-rune test-integration logs metrics import-sequelace usage-report

run:
	./scripts/run.sh

# Close all running MyDBMS instances, rebuild the current source, and launch
# the newly built app. This is the clean implementation-complete smoke launch.
reopen: run

# Launch the last successfully built app without compiling or regenerating FFI.
# Use `make reopen` when source changes need to be included.
open:
	./scripts/open-existing.sh

# Launch the existing native Rune app bundle without rebuilding it.
open-rune:
	./scripts/run-rune.sh open

# Close only the previous Rune app instance, rebuild the native app, and launch it.
reopen-rune:
	./scripts/run-rune.sh reopen

check:
	./scripts/check.sh

check-rune:
	./scripts/check-rune.sh

# Full-cycle integration tests: Docker MySQL, seed fixtures, cargo --ignored tests,
# and the opt-in Swift -> generated FFI -> Rust -> MySQL boundary tests.
test-integration:
	./scripts/test-integration.sh --swift

logs:
	/usr/bin/log stream --style compact --level debug --predicate 'subsystem == "dev.mydbms.prototype"'

metrics:
	./scripts/metrics.sh

import-sequelace:
	./scripts/import-sequelace.sh "$${SEQUELACE_PLIST:-$$HOME/Downloads/SequelAceFavorites.plist}"

# Read-only usage/flow report from the bounded local store: pagination-depth
# histogram over 7/30/90 days, top flows, and hit rates. Never writes.
usage-report:
	python3 ./scripts/usage-report.py
