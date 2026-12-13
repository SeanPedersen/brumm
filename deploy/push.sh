#!/usr/bin/env bash
# Cross-builds the APNs push gateway (brumm-push, see PUSH.md) for x86_64 Linux in a Debian
# bookworm container and runs it next to the web client on the Docker host from deploy/.env.
#
# The APNs key goes only to the host, into a root-only directory; the container reads it through
# a read-only bind mount. Registrations (device tokens) live in the push-data Docker volume.
# The host's .env needs COMPOSE_PROFILES=push, so deploy.sh keeps the gateway running too.
#
# Usage: deploy/push.sh
set -euo pipefail

DEPLOY_DIR_LOCAL="$(cd "$(dirname "$0")" && pwd)"
REPO_DIR="$(dirname "$DEPLOY_DIR_LOCAL")"
ENV_FILE="$DEPLOY_DIR_LOCAL/.env"
TARGET_TRIPLE=x86_64-unknown-linux-gnu
CROSS_DIR="$REPO_DIR/target/cross-$TARGET_TRIPLE"
BUILDER_IMAGE=localhost/brumm-cross-x86_64
BASE_IMAGE=docker.io/library/rust:1-bookworm

[[ -f "$ENV_FILE" ]] || { echo "missing $ENV_FILE (copy .env.example)" >&2; exit 1; }
set -a; source "$ENV_FILE"; set +a
: "${DEPLOY_HOST:?set DEPLOY_HOST in .env}" "${DEPLOY_DIR:?set DEPLOY_DIR in .env}"
: "${PUSH_URL:?set PUSH_URL in .env}" "${APNS_KEY_FILE:?set APNS_KEY_FILE in .env}"
: "${APNS_ENVIRONMENT:?}" "${APNS_TEAM_ID:?}" "${APNS_TOPIC:?}" "${APNS_KEY_ID:?}"
[[ "${COMPOSE_PROFILES:-}" == *push* ]] || { echo "set COMPOSE_PROFILES=push in .env" >&2; exit 1; }
APNS_KEY_FILE="${APNS_KEY_FILE/#\~/$HOME}"
[[ -r "$APNS_KEY_FILE" ]] || { echo "cannot read APNS_KEY_FILE $APNS_KEY_FILE" >&2; exit 1; }

CONTAINER="$(command -v podman || command -v docker)" || { echo "needs podman or docker" >&2; exit 1; }

if ! "$CONTAINER" image inspect "$BUILDER_IMAGE" >/dev/null 2>&1; then
    echo "→ Creating the builder image $BUILDER_IMAGE"
    "$CONTAINER" build -t "$BUILDER_IMAGE" -f - "$DEPLOY_DIR_LOCAL" <<EOF
FROM $BASE_IMAGE
RUN apt-get update -qq \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
      gcc-x86-64-linux-gnu libc6-dev-amd64-cross \
 && rm -rf /var/lib/apt/lists/* \
 && rustup target add $TARGET_TRIPLE
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar
EOF
fi

echo "→ Building brumm-push for $TARGET_TRIPLE"
mkdir -p "$CROSS_DIR/target" "$CROSS_DIR/registry"
"$CONTAINER" run --rm \
    -v "$REPO_DIR":/src:ro,z \
    -v "$CROSS_DIR/target":/target:z \
    -v "$CROSS_DIR/registry":/usr/local/cargo/registry:z \
    -e CARGO_TARGET_DIR=/target \
    -w /src "$BUILDER_IMAGE" \
    cargo build --locked --profile dist --target "$TARGET_TRIPLE" -p brumm-push

echo "→ Syncing to $DEPLOY_HOST:$DEPLOY_DIR"
ssh "$DEPLOY_HOST" "mkdir -p '$DEPLOY_DIR/push' && sudo install -d -m 700 '$DEPLOY_DIR/secrets'"
rsync -az "$DEPLOY_DIR_LOCAL/Caddyfile" "$DEPLOY_DIR_LOCAL/docker-compose.yml" "$ENV_FILE" \
  "$DEPLOY_HOST:$DEPLOY_DIR/"
rsync -az "$DEPLOY_DIR_LOCAL/push/Dockerfile" "$CROSS_DIR/target/$TARGET_TRIPLE/dist/brumm-push" \
  "$DEPLOY_HOST:$DEPLOY_DIR/push/"
ssh "$DEPLOY_HOST" "sudo tee '$DEPLOY_DIR/secrets/apns.p8' >/dev/null && sudo chmod 444 '$DEPLOY_DIR/secrets/apns.p8'" \
  < "$APNS_KEY_FILE"

echo "→ Starting the gateway"
ssh "$DEPLOY_HOST" "cd '$DEPLOY_DIR' && sudo docker compose up -d --build push && sudo docker compose up -d --force-recreate web"

echo "✓ Push gateway at $PUSH_URL"
