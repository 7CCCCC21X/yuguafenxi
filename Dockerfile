# 网页看板的容器镜像, 分两步构建:
#   1. 编译 poly(Rust 写的; 页面文件也打在这个程序里);
#   2. 运行用的镜像里只放这一个程序(和 HTTPS 要用的根证书)。
# Railway 这类平台会自动用这个文件构建, 启动命令留空即可; 用法见 README 的"部署到服务器"。

FROM rust:1-slim-bookworm AS build
WORKDIR /build
# aws-lc-rs(HTTPS)编译要 cmake 和 C 编译器
RUN apt-get update && apt-get install -y --no-install-recommends cmake build-essential && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY web ./web
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /build/target/release/poly /usr/local/bin/poly
WORKDIR /app

# 缓存、观察列表、备注名都放在 /data: 把持久化的盘挂到这里, 重新部署后数据还在
ENV POLY_CACHE_DIR=/data/cache
STOPSIGNAL SIGINT

# 端口用平台给的 PORT, 没有就是 8787。访问密码从环境变量 POLY_WEB_PASSWORD 来, 不要写进镜像。
CMD ["/bin/sh", "-c", "exec poly web --host 0.0.0.0 --port \"${PORT:-8787}\" --watchlist /data/watchlist.json"]
