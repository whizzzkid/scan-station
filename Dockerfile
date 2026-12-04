# Stage 1: Build Rust binaries. Keep dependency compilation in its own layer so
# application source changes can reuse all compiled third-party crates.
FROM rust:1.94.0-slim-bookworm AS builder

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates/scan-station/Cargo.toml crates/scan-station/Cargo.toml
COPY crates/discover-scanner/Cargo.toml crates/discover-scanner/Cargo.toml

# Cargo needs target source files to resolve the workspace. Compile placeholder
# targets first; the dependency artifacts remain cached when real sources change.
RUN mkdir -p crates/scan-station/src crates/discover-scanner/src \
 && printf 'fn main() {}\n' > crates/scan-station/src/main.rs \
 && printf '\n' > crates/scan-station/src/lib.rs \
 && printf 'fn main() {}\n' > crates/discover-scanner/src/main.rs \
 && cargo build --locked --release -p scan-station --features all-backends -p discover-scanner

COPY crates/ crates/
# COPY keeps the checkout's mtimes, which are older than the placeholder build
# above. Cargo fingerprints by mtime, so without this touch it treats the real
# sources as unchanged and ships the empty placeholder binaries.
RUN find crates -name '*.rs' -exec touch {} + \
 && cargo build --locked --release -p scan-station --features all-backends -p discover-scanner

# Stage 2: Runtime image
FROM debian:bookworm-slim

LABEL org.opencontainers.image.description="Headless scanner-button-to-PDF server for SBCs with Papra / Paperless-NGX / S3 / Google Drive / local folder uploads."
LABEL org.opencontainers.image.source="https://github.com/whizzzkid/scan-station"
LABEL org.opencontainers.image.licenses="MIT"

WORKDIR /app

# Runtime deps for sane-scan-pdf + scan-station
#   bc            — empty page detection math
#   ca-certificates — TLS root certs for HTTPS backend uploads
#   ghostscript   — ps2pdf (PostScript -> PDF)
#   imagemagick   — convert (image processing, crop, contrast)
#   netpbm        — pnmtops (PNM -> PostScript)
#   poppler-utils — pdfunite (merge scanned pages)
#   sane-utils    — scanimage, sane-find-scanner
#   sane (scanadf only) — extracted without GTK/GIMP deps
#   scanbd        — button press daemon
#   time          — page conversion timing in sane-scan-pdf (-v)
#   tzdata        — timezone support for TZ env var
#   units         — DPI unit conversion in sane-scan-pdf
#   usbutils      — lsusb for discover-scanner
#   util-linux    — flock for scan synchronization
RUN apt-get update && \
    apt-get install -y --no-install-recommends \
      bc \
      ca-certificates \
      ghostscript \
      git \
      imagemagick \
      netpbm \
      poppler-utils \
      sane-utils \
      scanbd \
      time \
      tzdata \
      units \
      usbutils \
      util-linux && \
    # Fetch only the pinned commit instead of cloning the full repository history.
    git init /app/sane-scan-pdf && \
    git -C /app/sane-scan-pdf remote add origin https://github.com/rocketraman/sane-scan-pdf.git && \
    git -C /app/sane-scan-pdf fetch --depth 1 origin 019e95cb64bb31c60e6bf48c97b2f9f5728405ab && \
    git -C /app/sane-scan-pdf checkout --detach FETCH_HEAD && \
    # Extract just scanadf from 'sane' package (avoid pulling GTK/GIMP/Adwaita bloat)
    cd /tmp && apt-get download sane && \
    dpkg --fsys-tarfile sane_*.deb | tar -xf - -C / ./usr/bin/scanadf && \
    rm -f /tmp/sane_*.deb && cd /app && \
    # Remove packages only needed for clone
    apt-get purge -y git && \
    apt-get autoremove -y && \
    # Strip bloat: transitive deps never used at runtime
    #   perl (~48MB): pulled by libsnmp40 -> libsane1, never executed
    #   libsnmp (~6MB): SNMP not used for local USB scanning
    #   poppler-data (~13MB): CJK CMap files not needed for scanned PDFs
    # Braces scope `|| true` to this purge alone; unscoped, it would also
    #   swallow a failure anywhere earlier in this && chain.
    { dpkg --force-depends --purge \
      perl perl-modules-5.36 libperl5.36 \
      libsnmp40 libsnmp-base \
      poppler-data 2>/dev/null || true; } && \
    # Clean up apt, docs, man pages, locale data, .git, caches
    apt-get clean && \
    rm -rf \
      /var/lib/apt/lists/* \
      /usr/share/doc \
      /usr/share/man \
      /usr/share/locale \
      /usr/share/info \
      /usr/share/lintian \
      /usr/share/bug \
      /app/sane-scan-pdf/.git \
      /tmp/* \
      /var/tmp/* \
      /var/log/* && \
    test -x /app/sane-scan-pdf/scan && \
    test -x /app/sane-scan-pdf/scan_perpage && \
    test -x /usr/bin/scanadf

# Copy compiled binaries from builder
COPY --from=builder /build/target/release/scan-station /usr/local/bin/scan-station
COPY --from=builder /build/target/release/discover-scanner /usr/local/bin/discover-scanner

# Create runtime directories and install scanbd configuration + scripts
RUN mkdir -p /etc/scanbd/scripts /scans /etc/scan-station
COPY conf/scanbd.conf /etc/scanbd/scanbd.conf
COPY --chmod=0755 conf/start-scanbd /usr/local/bin/start-scanbd
COPY --chmod=0755 conf/scanbd-trigger /etc/scanbd/scripts/scan-station

# Works out of the box with just env vars — no config file required.
# For multi-backend setups, mount a TOML config at /etc/scan-station/config.toml
#
# Scan settings via env vars:
#   SCAN_VENDOR       (default: fujitsu)
#   SCAN_DPI          (default: 300)
#   SCAN_MODE         (default: Color)
#   SCAN_FILE_PREFIX  (default: scan)
#   SCAN_OUTPUT_DIR   (default: /scans)
#   SCAN_ROTATE       (default: 180; 0, 90, 180, or 270)
#   SCAN_PAGE_ORDER   (default: reverse; normal or reverse)
#   SCAN_ENGINE       (default: sane-scan-pdf; or native)
#
# For backend-specific secrets (used in TOML config):
#   PAPRA_API_KEY, PAPERLESS_TOKEN, AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY

ENV TZ=Etc/UTC
VOLUME ["/scans", "/etc/scan-station"]

# Persist container env vars for scanbd, discover USB scanner, and start scanbd
CMD ["/usr/local/bin/start-scanbd"]
