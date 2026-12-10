FROM rust:bookworm as builder
RUN apt update && apt install -y libssl-dev
WORKDIR /home/rust/src
COPY . .
ARG FEATURES
RUN cargo build --locked --release --features ${FEATURES:-default}
RUN mkdir -p build-out/
RUN cp target/release/rathole build-out/
RUN mkdir -p build-out/ids && chmod 0700 build-out/ids



FROM gcr.io/distroless/cc-debian12
WORKDIR /app
COPY --from=builder --chown=1000:1000 /home/rust/src/build-out/rathole .
COPY --from=builder --chown=1000:1000 --chmod=0700 /home/rust/src/build-out/ids ./ids
ENV RATHOLE_STATE_DIR=/app/ids
VOLUME ["/app/ids"]
USER 1000:1000
ENTRYPOINT ["./rathole"]
