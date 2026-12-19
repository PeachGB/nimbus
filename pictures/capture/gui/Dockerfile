# Two images for the desktop pictures: `build` compiles nimbus-gui, `display` shows it on a
# virtual X screen with Mesa's software Vulkan driver, so neither needs a GPU or a desktop.
# Both base images are pinned by digest. `display` also takes its packages from a dated
# snapshot, because another Mesa or font version draws slightly different pixels.

# rust:1.100.1-trixie
FROM rust@sha256:a3425cc9e3be1e8aca3742fa9d3e149779c8c53f444da067f6747d5d0d6af882 AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
      pkg-config libfontconfig1-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
  && rm -rf /var/lib/apt/lists/*

# debian:trixie-slim
FROM debian@sha256:353279db7fe205451ab3aaf24621c31ce51c344b72fc8a1e9e8003dc03833747 AS display
RUN rm -f /etc/apt/sources.list.d/* \
  && printf 'deb [check-valid-until=no] http://snapshot.debian.org/archive/%s\n' \
       'debian/20261218T000000Z trixie main' \
       'debian-security/20261218T000000Z trixie-security main' > /etc/apt/sources.list \
  && apt-get update && apt-get install -y --no-install-recommends \
      xvfb xdotool imagemagick mesa-vulkan-drivers libvulkan1 libfontconfig1 libfreetype6 \
      libxkbcommon0 libxkbcommon-x11-0 libxcb1 fontconfig fonts-noto-core \
  && rm -rf /var/lib/apt/lists/*
