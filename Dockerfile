# 网页看板的容器镜像, 分两步构建:
#   1. 编译 poly(Rust 写的; 页面文件也打在这个程序里);
#   2. 运行用的镜像里只放这一个程序(和 HTTPS 要用的根证书), 以非 root 用户 poly 运行。
# Railway 这类平台会自动用这个文件构建, 启动命令留空即可; 用法见 README 的"部署到服务器"。

FROM rust:1-slim-bookworm AS build
WORKDIR /build
# aws-lc-rs(HTTPS)编译要 cmake 和 C 编译器
RUN apt-get update && apt-get install -y --no-install-recommends cmake build-essential && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src target/release/poly* target/release/deps/poly* target/release/.fingerprint/poly-*
COPY src ./src
COPY web ./web
RUN touch src/main.rs && cargo build --release --locked \
    && ./target/release/poly --help | grep -q "web"

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 1000 poly \
    && useradd --system --uid 1000 --gid poly --home-dir /data --shell /usr/sbin/nologin poly \
    && mkdir -p /data/cache && chown -R poly:poly /data && chmod 700 /data/cache
COPY --from=build /build/target/release/poly /usr/local/bin/poly
WORKDIR /app

# 缓存、观察列表、备注名、会话都放在 /data: 把持久化的盘挂到这里, 重新部署后数据还在
ENV POLY_CACHE_DIR=/data/cache
ENV POLY_HOST=0.0.0.0
ENV POLY_WATCHLIST=/data/watchlist.json

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD poly healthcheck --port "${PORT:-8787}"

# 端口用平台给的 PORT, 没有就是 8787。访问密码从环境变量 POLY_WEB_PASSWORD 来, 不要写进镜像。
# Railway / 反向代理后如需识别真实客户端 IP 和 HTTPS, 在部署环境变量按需设置 POLY_TRUST_PROXY_CIDRS(如 private 或 100.64.0.0/10)和 POLY_COOKIE_SECURE=true。
# Railway 挂载的新卷默认属主是 root: 启动时如果以 root 进来, 先把 /data 交给 poly 再立刻降权运行(已用 --user 非 root 启动的直接跑)。
CMD ["/bin/sh", "-c", "mkdir -p /data/cache && if [ \"$(id -u)\" = '0' ]; then chown -R poly:poly /data && chmod 700 /data/cache && exec setpriv --reuid=poly --regid=poly --init-groups -- poly web --port \"${PORT:-8787}\"; else exec poly web --port \"${PORT:-8787}\"; fi"]
