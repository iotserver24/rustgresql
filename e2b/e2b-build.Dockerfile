FROM rust:1.94-bookworm
ENV DEBIAN_FRONTEND=noninteractive
# E2B's builder does not always inherit the base image PATH, so pin it.
ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

# Build deps common for a database engine in Rust (tls, grpc/prost, C crates).
RUN apt-get update && apt-get install -y --no-install-recommends \
      git curl ca-certificates pkg-config libssl-dev build-essential \
      clang cmake protobuf-compiler zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*

# The base image's toolchain ships without rustfmt/clippy; add them (full path:
# ENV PATH is not applied to RUN steps) before linking so they get linked too.
RUN /usr/local/cargo/bin/rustup component add rustfmt clippy
# E2B's builder does not apply ENV PATH to RUN steps, and rustup proxies need
# RUSTUP_HOME. Link the real toolchain binaries so rustc/cargo work with no env.
RUN for f in /usr/local/rustup/toolchains/*/bin/*; do \
      ln -sf "$f" "/usr/local/bin/$(basename "$f")"; \
    done
RUN { \
      echo 'export RUSTUP_HOME=/usr/local/rustup'; \
      echo 'export CARGO_HOME=/usr/local/cargo'; \
    } > /etc/profile.d/rust.sh

RUN rustc --version && cargo --version && rustfmt --version && cargo clippy --version
WORKDIR /home/user
