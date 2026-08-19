.PHONY: run open check logs metrics import-sequelace

run:
	./scripts/run.sh

# Launch the last successfully built app without compiling or regenerating FFI.
# Use `make run` when source changes need to be included.
open:
	./scripts/open-existing.sh

check:
	./scripts/check.sh

logs:
	/usr/bin/log stream --style compact --level debug --predicate 'subsystem == "dev.mydbms.prototype"'

metrics:
	./scripts/metrics.sh

import-sequelace:
	./scripts/import-sequelace.sh "$${SEQUELACE_PLIST:-$$HOME/Downloads/SequelAceFavorites.plist}"
