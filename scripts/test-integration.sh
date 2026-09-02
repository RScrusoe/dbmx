#!/bin/sh
# Runs Rust integration tests against a real MySQL 8 container.
#
# Usage:
#   ./scripts/test-integration.sh            # ensure mysql, seed, cargo test, teardown
#   ./scripts/test-integration.sh --keep     # leave the container running for iteration
#   ./scripts/test-integration.sh --swift    # additionally run Swift live-engine tests
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$project_root"

container_name="mydbms-it-mysql"
host_port="13306"
root_password="mydbms-test"
database="mydbms_it"
image="mysql:8.0"
seed_file="$project_root/tests/support/mysql_seed.sql"

keep=0
run_swift=0
for arg in "$@"; do
    case "$arg" in
        --keep) keep=1 ;;
        --swift) run_swift=1 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done

if ! command -v docker >/dev/null 2>&1; then
    echo "error: docker CLI not found. Install Docker Desktop first." >&2
    exit 1
fi

if ! docker info >/dev/null 2>&1; then
    echo "error: Docker is not running." >&2
    echo "       Start Docker Desktop, wait for it to finish launching, then re-run:" >&2
    echo "         make test-integration" >&2
    exit 1
fi

mysql_ready() {
    # A real authenticated query, not mysqladmin ping: the entrypoint runs a
    # temporary socket-only server during initialization that answers pings
    # before the root password exists.
    docker exec "$container_name" mysql -uroot -p"$root_password" -e 'SELECT 1' >/dev/null 2>&1
}

state=$(docker inspect -f '{{.State.Status}}' "$container_name" 2>/dev/null || true)
if [ -n "$state" ] && [ "$state" != "running" ]; then
    echo "removing $container_name (was $state)..."
    docker rm -f "$container_name" >/dev/null
    state=""
fi

if [ -z "$state" ]; then
    echo "starting $image as $container_name on 127.0.0.1:$host_port ..."
    if ! docker run -d --name "$container_name" \
        -e MYSQL_ROOT_PASSWORD="$root_password" \
        -e MYSQL_DATABASE="$database" \
        -p "127.0.0.1:$host_port:3306" \
        "$image" >/dev/null; then
        echo "error: could not start the MySQL container." >&2
        echo "       If port $host_port is already in use, stop that process first." >&2
        docker rm -f "$container_name" >/dev/null 2>&1 || true
        exit 1
    fi
fi

echo "waiting for MySQL to accept connections..."
tries=0
until mysql_ready; do
    tries=$((tries + 1))
    if [ "$tries" -ge 90 ]; then
        docker logs --tail 40 "$container_name" >&2 || true
        echo "error: MySQL did not become ready within 90 seconds." >&2
        exit 1
    fi
    sleep 1
done
echo "mysql is ready."

echo "seeding deterministic fixtures from tests/support/mysql_seed.sql ..."
seed_attempt=0
seed_max_attempts=10
while :; do
    if docker exec -i "$container_name" mysql -uroot -p"$root_password" <"$seed_file" >/dev/null; then
        break
    fi
    seed_attempt=$((seed_attempt + 1))
    if [ "$seed_attempt" -ge "$seed_max_attempts" ]; then
        echo "error: MySQL fixture seeding failed after $seed_max_attempts attempts." >&2
        docker logs --tail 40 "$container_name" >&2 || true
        exit 1
    fi
    echo "fixture seed was not accepted yet; retrying ($seed_attempt/$seed_max_attempts) ..." >&2
    sleep 1
done

export MYDBMS_TEST_MYSQL_URL="mysql://root:${root_password}@127.0.0.1:${host_port}/${database}"
# Swift live tests use the same disposable endpoint but open their own state
# file, so the generated bindings exercise the real engine boundary.
export MYDBMS_IT_ENGINE_URL="$MYDBMS_TEST_MYSQL_URL"
# Legacy discrete-variable contract used by older #[ignore] tests.
export MYSQL_TEST_HOST="127.0.0.1"
export MYSQL_TEST_PORT="$host_port"
export MYSQL_TEST_USERNAME="root"
export MYSQL_TEST_PASSWORD="$root_password"
export MYSQL_TEST_DATABASE="$database"

status=0
echo "running cargo integration tests (--ignored) ..."
cargo test --locked --workspace -- --ignored || status=$?

if [ "$run_swift" -eq 1 ]; then
    export CLANG_MODULE_CACHE_PATH="$project_root/.build/clang-module-cache"
    export SWIFTPM_MODULECACHE_OVERRIDE="$CLANG_MODULE_CACHE_PATH"
    export MYDBMS_IT_STATE_PATH="$(mktemp -d)/state.sqlite"
    echo "running swift live-engine tests ..."
    swift test --disable-sandbox -Xswiftc -warnings-as-errors \
        --filter LiveEngineInteractionTests || status=$?
fi

if [ "$keep" -eq 1 ]; then
    echo "keeping $container_name running (connect: mysql -h 127.0.0.1 -P $host_port -u root -p)"
else
    echo "tearing down $container_name ..."
    docker rm -f "$container_name" >/dev/null
fi

exit "$status"
