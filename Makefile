.PHONY: run reopen open check test-integration logs metrics import-sequelace

run:
	./scripts/run.sh

# Close all running MyDBMS instances, rebuild the current source, and launch
# the newly built app. This is the clean implementation-complete smoke launch.
reopen: run

# Launch the last successfully built app without compiling or regenerating FFI.
# Use `make reopen` when source changes need to be included.
open:
	./scripts/open-existing.sh

check:
	./scripts/check.sh

# Full-cycle integration tests: Docker MySQL, seed fixtures, cargo --ignored tests.
test-integration:
	./scripts/test-integration.sh

logs:
	/usr/bin/log stream --style compact --level debug --predicate 'subsystem == "dev.mydbms.prototype"'

metrics:
	./scripts/metrics.sh

import-sequelace:
	./scripts/import-sequelace.sh "$${SEQUELACE_PLIST:-$$HOME/Downloads/SequelAceFavorites.plist}"
