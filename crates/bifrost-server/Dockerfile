# syntax=docker/dockerfile:1
# Contexto = raiz do workspace:
#   docker build -f crates/bifrost-server/Dockerfile -t bifrost-server:v2 .

# --- Compilação ---
FROM rust:1-bookworm AS construcao
# aws-lc-sys (cripto do str0m, do JWT e do rustls) compila C: precisa de cmake e clang.
RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake clang \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p bifrost-server \
 && install -Dm755 target/release/bifrost-server /saida/bifrost-server

# --- Execução: sem shell, sem gerenciador de pacotes, usuário não-root (65532) ---
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=construcao /saida/bifrost-server /usr/local/bin/bifrost-server
USER nonroot:nonroot
ENV BIFROST_ESCUTA=127.0.0.1:8090 \
    RUST_LOG=bifrost_server=info,str0m=warn
# Nada é gravado em disco: rode com sistema de arquivos só leitura (read_only: true).
EXPOSE 8090/tcp 40000/udp
ENTRYPOINT ["/usr/local/bin/bifrost-server"]
