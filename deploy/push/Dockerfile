# Runtime image of the push gateway. deploy/push.sh cross-builds the binary next to this file
# (Debian bookworm, so its glibc matches) and docker compose builds the image on the host.
FROM docker.io/library/debian:bookworm-slim
RUN apt-get update -qq \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --no-create-home brumm-push \
 && install -d -o brumm-push -m 700 /data
COPY brumm-push /usr/local/bin/brumm-push
USER brumm-push
ENTRYPOINT ["/usr/local/bin/brumm-push"]
