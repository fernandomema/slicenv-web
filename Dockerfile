# syntax=docker/dockerfile:1
# slicenv-web-server: Slicenv in the browser (WebAssembly) + slicing server + Bambu Cloud gateway.
# Build:  docker build -t slicenv-web .   (heavy: ~20-40 min cold; do it in CI or on a roomy host)

# ---- 1. Rust: wasm app (pkg/) + native server ---------------------------------------------------
FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends g++ pkg-config && rm -rf /var/lib/apt/lists/*
WORKDIR /src
# rustup reads rust-toolchain.toml (1.100.0); the wasm target and the matching wasm-bindgen CLI go with it.
COPY rust-toolchain.toml ./
RUN rustup show active-toolchain || rustup toolchain install \
	&& rustup target add wasm32-unknown-unknown \
	&& cargo install wasm-bindgen-cli --version 0.2.129 --locked
# build-web-app.sh looks for the Lucide icons under ~/.cargo/registry
RUN ln -sfn "$CARGO_HOME" /root/.cargo
COPY . .
ENV CARGO_TARGET_DIR=/src/target-web
RUN ./build-web-app.sh \
	&& cargo build -p web-server --release \
	&& install -D target-web/release/slicenv-web-server /out/slicenv-web-server \
	&& cp -r crates/app/www /out/www

# ---- 2. Bambu Studio (slicing CLI only), same pinned build as print-crm ---------------------------
FROM ubuntu:24.04 AS studio
ARG BAMBU_URL=https://github.com/bambulab/BambuStudio/releases/download/v02.09.02.65/BambuStudio_ubuntu24.04-v02.09.02.65-20261208142859.AppImage
ARG BAMBU_SHA256=7a94fed5e851157dd6ec18877a7657dd6d6407284c592736d3144555ed5bc04c
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /tmp/bambu
RUN curl -fsSL -o bs.AppImage "$BAMBU_URL" \
	&& echo "$BAMBU_SHA256  bs.AppImage" | sha256sum -c - \
	&& chmod +x bs.AppImage && ./bs.AppImage --appimage-extract >/dev/null \
	&& chmod -R a+rX squashfs-root && mv squashfs-root /opt/bambu-studio

# ---- 3. Runtime -------------------------------------------------------------------------------
FROM ubuntu:24.04
# curl: the plugin gateway signs in through the system curl. The libs are the ones the AppImage needs.
RUN apt-get update && apt-get install -y --no-install-recommends \
		tini ca-certificates curl libstdc++6 \
		libgtk-3-0t64 libwebkit2gtk-4.1-0 libgl1 libglu1-mesa libegl1 libosmesa6 \
		libgstreamer1.0-0 libgstreamer-plugins-base1.0-0 libfontconfig1 libdbus-1-3 libx11-6 \
		libwayland-client0 libwayland-server0 libsecret-1-0 \
	&& rm -rf /var/lib/apt/lists/* \
	&& useradd --system --create-home --uid 10001 app \
	&& mkdir -p /data /tmp/slicenv && chown app /data /tmp/slicenv
COPY --from=studio /opt/bambu-studio /opt/bambu-studio
COPY --from=build /out/slicenv-web-server /usr/local/bin/slicenv-web-server
COPY --from=build /out/www /opt/slicenv/www
USER app
ENV HOME=/home/app
VOLUME /data
EXPOSE 8080
# The Bambu network plugin is NOT in the image: with --allow-plugin-download it is fetched into /data on request.
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1
ENTRYPOINT ["/usr/bin/tini", "--", "slicenv-web-server", "--www", "/opt/slicenv/www", "--engine", "/opt/bambu-studio/AppRun", "--kind", "bambu", "--profiles", "/opt/bambu-studio/resources/profiles", "--vendors", "BBL", "--bind", "0.0.0.0", "--port", "8080", "--data-dir", "/data", "--scratch", "/tmp/slicenv"]
CMD []
