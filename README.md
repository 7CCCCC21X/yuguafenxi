# Polymarket 涨跌市场(BTC / ETH / SOL / XRP × 5 分钟 / 15 分钟 / 1 小时 / 4 小时 / 每天, 共 20 个) · 盈亏统计

统计 [Polymarket](https://polymarket.com) **加密货币涨跌市场**(Up or Down)的盈亏: 每天哪些地址赚得最多、某个地址每天赚亏多少、
它是怎么交易的、每一轮谁赚谁亏。网页看板默认同时管全部 20 个市场, 页面顶上可以切换, 还有一页**全部市场**把它们合起来看。

整个工具是一个用 Rust 写的程序 `poly`, 有三个命令:

| 命令 | 用途 |
| :-- | :-- |
| `poly web` | **网页看板**: 在浏览器里看每天的盈利排行榜、全部市场合计、单个地址的交易画像和每日盈亏、逐轮复盘、观察列表和备注名 |
| `poly rank` | **盈利地址排行榜**(命令行): 某一天(或最近几天)某个市场所有地址的盈亏排名; 已结算的轮次缓存在本地 |
| `poly pnl` | **单个账户的每日盈亏**(命令行): 一个(或几个)地址每天的盈亏、成交额、胜率、手续费 |

- 只读 Polymarket 的**公开**接口(Gamma + Data API), **不需要 API Key, 也不需要私钥**, 不会下单或动用资金。
- 编译出来就是一个可执行文件: 看板的页面也打在里面, 运行时不用装 Python、Node 或别的东西; 数据存在本地的 SQLite 文件里。
- 按"每一轮"计算真实的现金流盈亏(买卖现金 + 结算时持仓的价值 − 吃单手续费), 再按天汇总。

> 这是参照 [Profit-and-loss](https://github.com/7CCCCC21X/Profit-and-loss)(Predict.fun 版)写的 Polymarket 版本, 目前是第一版,
> 只做了核心功能: 排行榜、地址每日盈亏、看板。实时盯盘、对手方页面、订单簿录制与回测还没有做(见"已知限制 / 以后要做的")。

## 准备

### 1. 编译出 `poly`

装好 [Rust](https://rustup.rs)(1.85 及以上)和 C 编译器(Debian / Ubuntu: `sudo apt install build-essential cmake`; macOS: `xcode-select --install`),
在仓库目录里执行一次:

```bash
cargo build --release      # 第一次要一两分钟, 编译出来的程序是 target/release/poly
```

下文的 `poly` 指的就是这个程序: 可以写全路径 `./target/release/poly`, 也可以拷到 PATH 里(或 `cargo install --path . --locked`)。
它是一个独立的文件, 运行时不需要仓库里的其他文件。`poly --help`、`poly web --help` 可以看到每个命令的全部参数。

只打算用 Docker 或 Railway 部署的话, 不用自己编译: 构建镜像时会编译(见"部署到服务器")。

### 2. 不需要 API Key

Polymarket 的行情和成交都是公开的, 直接就能用。参数可以写在命令行, 也可以写在当前目录的 `.env` 里(照 [.env.example](.env.example) 复制一份),
或者设成同名的环境变量(两边都有时以环境变量为准)。

### 3. 数据放在哪

| 文件 | 内容 |
| :-- | :-- |
| `cache/poly.sqlite3` | 轮次列表、每个地址在每一轮的持仓与盈亏、地址的公开名字。删掉就是从头再拉 |
| `watchlist.json` | 看板里的观察列表 |
| `remarks.json` | 看板里给地址起的备注名(默认和观察列表放在同一个目录) |

`--cache-dir`(`POLY_CACHE_DIR`)换缓存目录, `--watchlist`、`--remarks` 换另外两个文件。

## 一、网页看板 `poly web`

```bash
poly web                     # 打开 http://127.0.0.1:8787
poly web --backfill 7        # 后台把最近 7 天(含今天)都拉下来
poly --series btc-updown-5m,btc-updown-15m web   # 只管这两个市场
```

启动后在后台不停地同步: 先列出每个市场每天的轮次(Gamma `/events`), 等一轮结算了, 就把这一轮的全部成交拉下来
(Data API `/v2/trades`, 20 轮一批), 算出每个地址这一轮的盈亏存进 SQLite。今天和当前打开的市场优先。
页面上的数据会跟着自动刷新; 右上角能看到同步进度。

### 20 个市场

| 资产 | 5 分钟 | 15 分钟 | 1 小时 | 4 小时 | 每天 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| BTC | `btc-updown-5m` | `btc-updown-15m` | `btc-updown-1h` | `btc-updown-4h` | `btc-updown-1d` |
| ETH | `eth-updown-5m` | `eth-updown-15m` | `eth-updown-1h` | `eth-updown-4h` | `eth-updown-1d` |
| SOL | `sol-updown-5m` | `sol-updown-15m` | `sol-updown-1h` | `sol-updown-4h` | `sol-updown-1d` |
| XRP | `xrp-updown-5m` | `xrp-updown-15m` | `xrp-updown-1h` | `xrp-updown-4h` | `xrp-updown-1d` |

`--series`(`POLY_SERIES`)用逗号分隔挑其中几个, 第一个是默认打开的; 不写就是全部 20 个。
每天的轮次在美东中午 12 点(UTC 17:00)开盘, 算在它**结束**的那一天。

### 页面

| 页面 | 内容 |
| :-- | :-- |
| 排行榜 | 选定市场、选定日期(或最近 3 / 7 / 14 / 30 天)全部地址的盈亏排名: 盈亏、成交额、轮数、胜率、手续费、吃单占比; 可按地址 / 名字搜索、按成交额过滤、只看观察列表; 导出 CSV |
| 全部市场 | 20 个市场合起来的排名, 每个市场的成交额、手续费、地址数、轮数; 点一个地址看它在各个市场的分布 |
| 地址 | 一个地址的画像: 总盈亏、每个市场的盈亏、每天的盈亏 / 成交额图、每小时盈亏、交易风格(做市 / 吃单 / 混合, 单边 / 双边)和每一轮的明细 |
| 轮次复盘 | 一天里每一轮的结果(Up / Down)、成交额、参与人数、赚得最多和亏得最多的地址 |
| 单轮 | 一轮的全部参与者(买卖了多少、净持仓、盈亏)和每一笔吃单成交以及对应的挂单方 |
| 观察列表 | 加进来的地址在这段日期里的表现; 可以给地址起备注名, 全站显示 |
| 说明 | 口径和快捷键 |

快捷键: `1`–`6` 切页面, `←` / `→` 前一天 / 后一天, `/` 跳到搜索框。地址栏会记住当前的页面、市场和日期, 可以直接收藏或发给别人。

### 参数

| 参数 | 环境变量 | 默认 | 说明 |
| :-- | :-- | :-- | :-- |
| `--host` | `POLY_HOST` | `127.0.0.1` | 对外开放用 `0.0.0.0`(必须设访问密码) |
| `--port` | `PORT` | `8787` | 部署平台给的 `PORT` 优先 |
| `--backfill` | `POLY_BACKFILL` | `2` | 后台自动补拉今天往前几天(含今天) |
| `--workers` | `POLY_WORKERS` | `8` | 同时拉几批成交 |
| `--watchlist` | `POLY_WATCHLIST` | `watchlist.json` | 观察列表文件 |
| `--remarks` | `POLY_REMARKS` | 观察列表同目录的 `remarks.json` | 备注名文件 |
| `--password` | `POLY_WEB_PASSWORD` | 无 | 访问密码, 至少 8 位 |
| `--no-password` | `POLY_WEB_NO_PASSWORD` | 否 | 对外开放但不要密码(前面另有访问控制时才用) |
| `--offline` | | 否 | 只看缓存, 不在后台拉新数据 |
| `--series` | `POLY_SERIES` | 全部 | 全局参数, 管哪些市场 |
| `--cache-dir` | `POLY_CACHE_DIR` | `cache` | 全局参数 |
| `--tz` | `POLY_TZ` | `Asia/Shanghai` | 全局参数, 按哪个时区划分每一天; 换时区后已缓存的轮次会按新时区重新归到每一天 |

全局参数写在命令名前面: `poly --tz UTC web`。

### 部署到服务器

仓库里带了 [Dockerfile](Dockerfile)。镜像里只有 `poly` 一个程序, 缓存、观察列表、备注名都放在 `/data`:

```bash
docker build -t poly .
docker run -d --name poly -p 8787:8787 -v poly-data:/data \
  -e POLY_WEB_PASSWORD='换成你自己的长密码' poly
```

**Railway**: 新建项目选这个仓库, 它会自动用 Dockerfile 构建(启动命令留空); 在 Variables 里加 `POLY_WEB_PASSWORD`,
再加一个 Volume 挂到 `/data`(不挂的话每次重新部署都要从头拉数据, 观察列表也会丢)。
健康检查用 `/healthz`。想多补几天就加 `POLY_BACKFILL=7`。

### 看板的安全说明

- 监听 `127.0.0.1` 时只有本机能打开, 不需要密码。
- 监听其他地址(`0.0.0.0`、Docker、Railway)时**必须**设 `POLY_WEB_PASSWORD`(至少 8 位), 否则拒绝启动;
  确实不要密码(前面已有反向代理的密码、IP 白名单或 VPN)才设 `POLY_WEB_NO_PASSWORD=true`。
- 登录后用 Cookie 保持; 改了密码, 之前登录的都会失效。看板只读公开数据, 没有任何能动资金的操作。

### 接口

页面用到的 JSON 接口(设了密码时也要登录):

| 接口 | 说明 |
| :-- | :-- |
| `GET /api/meta` | 市场列表、时区、今天是哪天 |
| `GET /api/status?market=&end=&days=` | 后台同步状态和这段日期的进度 |
| `GET /api/board?market=&end=&days=` | 排行榜 |
| `GET /api/overall?end=&days=[&a=地址]` | 全部市场合计 |
| `GET /api/address?wallet=&market=&end=&days=` | 地址画像 |
| `GET /api/rounds?market=&end=` | 一天的轮次 |
| `GET /api/round?slug=` | 一轮的明细 |
| `GET/POST /api/watch`, `GET /api/remarks`, `POST /api/remark` | 观察列表与备注名 |
| `GET /api/export.csv?market=&end=&days=` | 排行榜导出 |

## 二、盈利地址排行榜 `poly rank`

```bash
poly rank                                    # 默认市场(第一个, BTC 5 分钟)今天的排名
poly --series btc-updown-15m rank --date 2026-12-06
poly --series eth-updown-1h rank --days 7 --top 50 --csv eth1h.csv
```

| 参数 | 默认 | 说明 |
| :-- | :-- | :-- |
| `--date` | 今天 | 哪一天(YYYY-MM-DD, 按 `--tz` 划分) |
| `--days` | `1` | 往前合计几天(含 `--date` 那天) |
| `--top` | `30` | 列前多少名 |
| `--bottom` | `10` | 再列亏得最多的多少名 |
| `--csv` | | 全部名次写进 CSV |
| `--offline` | 否 | 只看缓存 |

和看板共用同一个缓存: 已结算的轮次只拉一次, 之后再看很快。还没结算的轮次不算在内(结束后大约 20 秒结算)。

## 三、账户每日盈亏 `poly pnl`

```bash
poly pnl --address 0x1bc32be106439240f59aa25668e613831a5cdc6e            # 全部 20 个市场, 最近 7 天
poly --series btc-updown-15m pnl --address 0xaaa…,0xbbb… --days 3 --end 2026-12-06
```

`pnl` 不走缓存, 直接拉这个地址的全部成交(Data API 按 `user=` 查), 挑出涨跌市场的, 再查这些轮次的结算结果, 按天、按市场列出盈亏、成交额、轮数、胜率、手续费。
它和 `rank` / 看板是两条独立的数据路径, 可以用来互相核对(实测同一天同一个地址两边的数字完全一致)。

## 计算方法

每个地址在每一轮:

```
盈亏 = 卖出收到的现金 − 买入花掉的现金 + 净持有 Up 份数 × Up 的结算价 + 净持有 Down 份数 × Down 的结算价 − 吃单手续费
```

- 结算价: 赢的一边 1, 输的一边 0, 平局(极少)各 0.5。
- 成交来自 Data API `/v2/trades`, 每笔成交有吃单方和挂单方两条记录, 两边都算。
- 拆分 / 合并(split / merge)不在成交记录里, 但只用成交计算出来的现金流盈亏仍然是对的(持仓可能出现负数, 结算时正好抵掉)。
- 手续费只收吃单方: `份数 × 费率 × (p × (1 − p))^指数`, 费率和指数取自每个市场的 `feeSchedule`(BTC 5 分钟 / 15 分钟目前是 0.05, 其他是 0.01)。
  这是**按公式估算**的, 接口里没有每笔实际收了多少。
- 同一轮里全部地址的盈亏加手续费合计为 0(实测 BTC 15 分钟一天 48 轮、1861 个地址, 误差 0.003 USDC)。

### 为什么和 Polymarket 网页上显示的不完全一样

- 挂单返佣(maker rebate)是每天另外发的, 这里没有算进去, 所以做市地址的实际收益会比这里略高。
- 开盘前的预挂成交也算在这一轮里。
- 网页上的盈亏按持仓的当前价格计算, 这里只算已经结算的轮次。

## 已知限制 / 以后要做的

- 只算已结算的轮次; 正在进行的一轮不算。
- 不含挂单返佣; 手续费是按公式估算的。
- 还没有: 实时盯当前一轮、对手方页面、按成交价位的盈亏、订单簿录制与策略回测、离线快照。
- 目前只在 Linux 上实际运行和测试过。

## 开发

```bash
cargo test                 # 盈亏计算、手续费、时区划分的单元测试
cargo build --release
```

| 文件 | 内容 |
| :-- | :-- |
| `src/markets.rs` | 20 个市场和它们在 Gamma 上的 series id |
| `src/api.rs` | Gamma / Data API 客户端(限速、重试、翻页) |
| `src/pnl.rs` | 每轮每个地址的盈亏计算 |
| `src/store.rs` | SQLite 缓存 |
| `src/sync.rs` | 后台同步 |
| `src/report.rs` | 看板接口的 JSON |
| `src/web.rs` | HTTP 服务、登录、接口 |
| `web/` | 看板页面(编译时打进程序) |
