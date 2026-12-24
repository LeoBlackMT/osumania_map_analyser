# Linux 壳构建环境（与 .github/workflows/shell-build.yml 的 build-linux 同一套依赖）。
# 用法（由 release.ps1 -Linux / -All 调用，也可手写）：
#   docker build -t mma-shell-linux-builder -f desktop/docker/Dockerfile desktop/docker
#   docker run --rm -v "<repo>:/src" -w /src/desktop \
#     -e MMA_FEEDBACK_SIGNING_SEED -e MMA_FEEDBACK_KEY_ID \
#     -e CARGO_TARGET_DIR=/src/desktop/target-linux \
#     mma-shell-linux-builder bash build-linux.sh
# 允许用本地已有的 rust 镜像（避免 registry 元数据 502）。
ARG BASE_IMAGE=rust:latest
FROM ${BASE_IMAGE}

# 国内网络下 deb.debian.org 经常 502：换阿里云镜像并加重试。
RUN sed -i 's|deb.debian.org|mirrors.aliyun.com|g; s|security.debian.org|mirrors.aliyun.com|g' \
        /etc/apt/sources.list.d/debian.sources \
    && apt-get -o Acquire::Retries=5 update \
    && apt-get -o Acquire::Retries=5 install -y --no-install-recommends \
        libwebkit2gtk-4.1-dev \
        libgtk-3-dev \
        libayatana-appindicator3-dev \
        librsvg2-dev \
        libxdo-dev \
        libssl-dev \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

# crates.io 在国内经常超时（rsproxy.cn 偶发 504）：换 USTC 稀疏镜像（仅构建镜像内生效）。
RUN mkdir -p /usr/local/cargo \
    && printf '[source.crates-io]\nreplace-with = "ustc"\n\n[source.ustc]\nregistry = "sparse+https://mirrors.ustc.edu.cn/crates.io-index/"\n\n[registries.ustc]\nindex = "sparse+https://mirrors.ustc.edu.cn/crates.io-index/"\n\n[net]\nretry = 5\n' \
        > /usr/local/cargo/config.toml

WORKDIR /src
