FROM rust:1.99-bookworm AS build
WORKDIR /backend
COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/backend/target \
    cargo build --locked --release --jobs 2 --bins && cp target/release/magnat-backend target/release/magnat-metrics /usr/local/bin/

FROM debian:bookworm-slim AS metrics
COPY --from=build /usr/local/bin/magnat-metrics /usr/local/bin/magnat-metrics
HEALTHCHECK --interval=10s --timeout=5s --start-period=10s CMD ["magnat-metrics", "--healthcheck"]
ENTRYPOINT ["/usr/local/bin/magnat-metrics"]

FROM debian:bookworm-slim AS backend
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates python3 python3-reportlab fonts-dejavu-core libreoffice-writer libreoffice-impress libreoffice-calc poppler-utils && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/magnat-backend /usr/local/bin/magnat-backend
WORKDIR /backend
COPY scripts/project-estimate.py scripts/project-execution.py scripts/finance-report.py ./scripts/
COPY scripts/templates ./scripts/templates
USER 1000:1000
ENV MAGNAT_BACKEND_BIND=0.0.0.0:3100
EXPOSE 3100
HEALTHCHECK --interval=10s --timeout=8s --start-period=10s CMD ["magnat-backend", "--healthcheck"]
ENTRYPOINT ["/usr/local/bin/magnat-backend"]
