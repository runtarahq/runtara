# runtara-runner-process and the runtara-run it starts, both built from
# source: this repository, and runtara at RUNTARA_REF (revisions.env).
#
#   docker build --build-arg RUNTARA_REF=$(. ./revisions.env; echo $RUNTARA_REF) -t runtara-runner-process .
ARG RUST_IMAGE=rust:1.99.1-bookworm
FROM ${RUST_IMAGE} AS build
ARG RUNTARA_REF
RUN test -n "${RUNTARA_REF}" || { echo "RUNTARA_REF is required" >&2; exit 1; }
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src ./src
RUN cargo build --release --locked \
    && install -D -m 0755 target/release/runtara-runner-process /out/bin/runtara-runner-process
# runtara-run from the same runtara the runner is built against.
RUN cargo install --locked --git https://github.com/runtarahq/runtara --rev "${RUNTARA_REF}" \
        --root /out runtara-run

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    # runtara's image user (uid 10001, group 0), so the files a deployment
    # makes for runtara-executor are this runner's too; and runtara's
    # arbitrary-uid pattern for /data, writable under any uid.
    && useradd --system --uid 10001 --gid 0 --home-dir /home/runner --create-home runner \
    && mkdir -p /data && chown -R 10001:0 /data && chmod -R g=u /data
COPY --from=build /out/bin/ /usr/local/bin/
COPY LICENSE /usr/share/licenses/runtara-runner-process/LICENSE
USER runner
VOLUME /data
ENV RUNTARA_EXECUTOR_STATE_DIR=/data/runner \
    RUNTARA_EXECUTOR_RUN_BIN=/usr/local/bin/runtara-run
EXPOSE 7443
CMD ["runtara-runner-process"]
