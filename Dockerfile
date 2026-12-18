# syntax=docker/dockerfile:1
# Saga Router: static musl binary in an empty image (no shell, no libc).
#
#   docker build -t saga-router .
#   docker run -d --name saga -p 20128:20128 -v saga:/data saga-router
#   docker exec saga /saga-router keys create omp
#
# With the /admin dashboard (then set its password before using it):
#   docker build --build-arg FEATURES=dashboard -t saga-router:dashboard .
#   docker exec -i saga /saga-router dashboard-password

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
ARG FEATURES=""
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p saga-server ${FEATURES:+--features "$FEATURES"} \
    && cp target/release/saga-router /saga-router
# Data folder owned by the runtime user; Docker copies this ownership into
# a new named volume mounted at /data.
RUN mkdir -m 700 /data && chown 10001:10001 /data

FROM scratch
COPY --from=build /saga-router /saga-router
COPY --from=build --chown=10001:10001 /data /data
USER 10001:10001
ENV SAGA_HOME=/data \
    SAGA_HOST=0.0.0.0 \
    RUST_LOG=info
EXPOSE 20128
VOLUME ["/data"]
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/saga-router", "healthcheck"]
ENTRYPOINT ["/saga-router"]
CMD ["serve"]
