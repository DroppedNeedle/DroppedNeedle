# The mock slskd and MusicBrainz (droppedneedle-mocks) as an image, for the
# browser journeys in e2e-container.sh. Built from the repository root:
#   docker build -f server/scripts/e2e-mocks.Dockerfile .

FROM debian:bookworm-slim AS manifest

WORKDIR /app

# Keep only the workspace header, package metadata, lints and the four
# dependencies testkit inherits, so unrelated edits to server/Cargo.toml
# produce identical bytes and preserve the builder cache layer.
COPY server/Cargo.toml ./server/Cargo.toml
RUN awk ' \
    /^\[workspace\]$/ { sec="ws"; print; print "members = [\"testkit\"]"; next } \
    /^\[workspace\.package\]$/ { sec="pkg"; print ""; print; next } \
    /^\[workspace\.lints(\.[^]]+)?\]$/ { sec="lints"; print ""; print; next } \
    /^\[workspace\.dependencies\]$/ { sec="deps"; print ""; print; next } \
    /^\[/ { sec=""; next } \
    sec=="ws" && /^resolver[ \t]*=/ { print; next } \
    (sec=="pkg" || sec=="lints") && !/^[ \t]*(#|$)/ { print; next } \
    sec=="deps" && /^(axum|serde_json|tokio|uuid)[ \t]*=/ { print; next } \
    ' server/Cargo.toml > /tmp/mocks-workspace.toml

FROM rust:1.100.0-bookworm AS builder

WORKDIR /app

# Only testkit, the workspace lock file and the fixtures testkit embeds go into
# this build, so changes to the rest of server/ keep every layer cached. A
# one-member workspace manifest lets Cargo resolve testkit's pinned dependencies
# from server/Cargo.lock without copying the other workspace crates.
COPY server/Cargo.lock ./server/Cargo.lock
COPY server/testkit/Cargo.toml ./server/testkit/Cargo.toml
COPY --from=manifest /tmp/mocks-workspace.toml ./server/Cargo.toml
RUN mkdir -p server/testkit/src/bin \
    && printf 'fn main() {}\n' > server/testkit/src/bin/droppedneedle-mocks.rs \
    && touch server/testkit/src/lib.rs

RUN --mount=type=cache,id=dn-e2e-mocks-registry,target=/usr/local/cargo/registry \
    cargo build --manifest-path server/Cargo.toml -p droppedneedle-testkit --bin droppedneedle-mocks \
    && cargo clean --manifest-path server/Cargo.toml -p droppedneedle-testkit \
    && rm -rf server/testkit/src

COPY server/testkit/ ./server/testkit/
COPY server/tests/fixtures/ ./server/tests/fixtures/
RUN --mount=type=cache,id=dn-e2e-mocks-registry,target=/usr/local/cargo/registry \
    cargo build --locked --manifest-path server/Cargo.toml -p droppedneedle-testkit --bin droppedneedle-mocks \
    && cp server/target/debug/droppedneedle-mocks /usr/local/bin/droppedneedle-mocks \
    && rm -rf server/target

FROM debian:bookworm-slim

COPY --from=builder /usr/local/bin/droppedneedle-mocks /usr/local/bin/droppedneedle-mocks

USER nobody
ENTRYPOINT ["/usr/local/bin/droppedneedle-mocks"]
