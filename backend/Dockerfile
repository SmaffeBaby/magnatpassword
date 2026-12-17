FROM rust:1.99-bookworm AS build
WORKDIR /backend
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/backend/target \
    cargo build --locked --release --jobs 2 && cp target/release/magnat-backend /usr/local/bin/magnat-backend

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/magnat-backend /usr/local/bin/magnat-backend
USER 1000:1000
ENV MAGNAT_BACKEND_BIND=0.0.0.0:3100
EXPOSE 3100
HEALTHCHECK --interval=10s --timeout=8s --start-period=10s CMD ["magnat-backend", "--healthcheck"]
ENTRYPOINT ["/usr/local/bin/magnat-backend"]
