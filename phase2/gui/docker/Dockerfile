FROM ubuntu:20.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential cmake pkg-config \
    qtbase5-dev qttools5-dev-tools \
    libx11-dev xvfb xauth \
    libxkbcommon-x11-0 libxcb-xinerama0 libxcb-icccm4 libxcb-image0 \
    libxcb-keysyms1 libxcb-randr0 libxcb-render-util0 libxcb-shape0 libxcb-xkb1 \
    fonts-wqy-zenhei ca-certificates \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
