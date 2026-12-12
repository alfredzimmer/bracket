# Bracket: the Rust server plus the built site, in one small image.
#   podman build -t bracket . && podman run -p 8787:8787 bracket
#
# Layers are ordered so a normal code change rebuilds only our own crates and the site. The ~300 Rust dependencies are
# compiled in their own layer (cargo-chef), which is reused until Cargo.toml / Cargo.lock change; npm packages likewise
# until package.json / pnpm-lock.yaml change.

# Tools: Rust with the WebAssembly target, wasm-bindgen, cargo-chef and Node. Rarely changes.
FROM rust:1-bookworm AS tools
# The browser runs the same pricing code as the server, compiled to WebAssembly.
RUN rustup target add wasm32-unknown-unknown
# Must match the wasm-bindgen version in Cargo.lock (scripts/build-wasm.mjs checks).
RUN cargo install wasm-bindgen-cli --version 0.2.130 --locked
RUN cargo install cargo-chef --version 0.1.78 --locked
RUN curl -fsSL https://deb.nodesource.com/setup_24.x | bash - && apt-get install -y --no-install-recommends nodejs && corepack enable
WORKDIR /app

# The dependency list ("recipe") from the manifests alone. Cheap; its output only changes with Cargo.toml / Cargo.lock.
FROM tools AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM tools AS build
# Dependencies only, exactly as the real builds compile them (same profile, packages and target).
COPY --from=planner /app/recipe.json recipe.json
COPY .cargo .cargo
RUN cargo chef cook --release -p bracket-server --recipe-path recipe.json
RUN cargo chef cook --release -p bracket-pricing-wasm --target wasm32-unknown-unknown --recipe-path recipe.json
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
# Now the source: only our crates and the site compile from here.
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
