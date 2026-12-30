# Build Stage
FROM --platform="${BUILDPLATFORM}" rust:1.92.0-slim-trixie
USER 0:0
WORKDIR /home/rust/src

ARG TARGETARCH

ARG CARGO_BUILD_JOBS=10
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
# Hosted CI runners pass "thin": full LTO of every service exhausts their memory.
ARG CARGO_PROFILE_RELEASE_LTO=true
ENV CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO}

# Install build requirements
RUN dpkg --add-architecture "${TARGETARCH}"
RUN apt-get update && \
    apt-get install -y \
    make \
    pkg-config \
    libdav1d-dev:"${TARGETARCH}" \
    libssl-dev:"${TARGETARCH}"
COPY scripts/build-image-layer.sh /tmp/
RUN sh /tmp/build-image-layer.sh tools

# Build all dependencies
COPY Cargo.toml Cargo.lock ./
COPY vendor ./vendor
COPY crates/bonfire/Cargo.toml ./crates/bonfire/
COPY crates/delta/Cargo.toml ./crates/delta/
COPY crates/core/config/Cargo.toml ./crates/core/config/
COPY crates/core/database/Cargo.toml ./crates/core/database/
COPY crates/core/files/Cargo.toml ./crates/core/files/
COPY crates/core/models/Cargo.toml ./crates/core/models/
COPY crates/core/parser/Cargo.toml ./crates/core/parser/
COPY crates/core/permissions/Cargo.toml ./crates/core/permissions/
COPY crates/core/presence/Cargo.toml ./crates/core/presence/
COPY crates/core/result/Cargo.toml ./crates/core/result/
COPY crates/core/coalesced/Cargo.toml ./crates/core/coalesced/
COPY crates/core/ratelimits/Cargo.toml ./crates/core/ratelimits/
COPY crates/common/otel/Cargo.toml ./crates/common/otel/
COPY crates/services/autumn/Cargo.toml ./crates/services/autumn/
COPY crates/services/january/Cargo.toml ./crates/services/january/
COPY crates/services/gifbox/Cargo.toml ./crates/services/gifbox/
COPY crates/services/activities/Cargo.toml ./crates/services/activities/
COPY crates/core/activity-ticket/Cargo.toml ./crates/core/activity-ticket/
COPY crates/daemons/crond/Cargo.toml ./crates/daemons/crond/
COPY crates/daemons/pushd/Cargo.toml ./crates/daemons/pushd/
COPY crates/daemons/voice-ingress/Cargo.toml ./crates/daemons/voice-ingress/
RUN sh /tmp/build-image-layer.sh deps

# Build all apps
# Authoritative product version for API root `zrzur` field (see crates/delta/build.rs).
# The image has no .git, so the commit comes in as a build arg: the API root
# then names the exact source of this build (AGPL section 13, audit ZR-003).
ARG ZRZUR_GIT_COMMIT=
ENV ZRZUR_GIT_COMMIT=${ZRZUR_GIT_COMMIT}
COPY ZRZUR_VERSION ./ZRZUR_VERSION
COPY crates ./crates
RUN sh /tmp/build-image-layer.sh apps
