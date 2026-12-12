# Bracket: the Rust server plus the built site, in one small image.
#   podman build -t bracket . && podman run -p 8787:8787 bracket

FROM rust:1-bookworm AS build
# The browser runs the same pricing code as the server, compiled to WebAssembly.
RUN rustup target add wasm32-unknown-unknown
# Must match the wasm-bindgen version in Cargo.lock (scripts/build-wasm.mjs checks).
RUN cargo install wasm-bindgen-cli --version 0.2.130 --locked
RUN curl -fsSL https://deb.nodesource.com/setup_24.x | bash - && apt-get install -y --no-install-recommends nodejs && corepack enable
WORKDIR /app
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY . .
RUN pnpm build

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /app/target/release/bracket /app/bracket
COPY --from=build /app/dist /app/dist
# DATABASE_URL (and SUPABASE_URL / SUPABASE_ANON_KEY for logins) come from the host, e.g. Render's dashboard.
ENV PROD=1 PORT=8787 DIST_DIR=/app/dist
EXPOSE 8787
CMD ["/app/bracket"]
