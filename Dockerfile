# Etapa de compilación estática (musl) para obtener un único binario Linux sin dependencias
FROM rust:1.83-alpine AS builder

RUN apk add --no-cache musl-dev
WORKDIR /src

COPY Cargo.toml ./
COPY src ./src

RUN cargo build --release --target x86_64-unknown-linux-musl

# Etapa de exportación limpia (copiar con: docker build --output type=local,dest=./dist .)
FROM scratch AS export
COPY --from=builder /src/target/x86_64-unknown-linux-musl/release/foam-unsch-watch /foam-unsch-watch
