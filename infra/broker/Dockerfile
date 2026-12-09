# syntax=docker/dockerfile:1

FROM rust:1.89-bookworm AS builder
WORKDIR /src
COPY . .
RUN cargo build --release --locked --package millwright-broker --bin millwright-broker

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=builder /src/target/release/millwright-broker /usr/local/bin/millwright-broker
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/millwright-broker"]
