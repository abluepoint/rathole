# rathole P2P v1 协议与使用

## 连接方式

每个 P2P 服务对应一个提供端、一个访问端和一条已授权的 TCP 中继规则。服务端继续运行原 rathole 协议，只需让访问端能连接该规则的原始 TCP 监听端口。两端都需要含 `p2p` 功能的客户端。未设置 `p2p` 的服务沿用原转发。当前支持转发 TCP 字节流，直连承载使用 IPv4 UDP 上的 QUIC。

```text
业务程序 → 访问端环回端口                         提供端 → 本机目标
                 ├─ Noise 配对与协商 → TCP 中继 ─────┤
                 ├─ 成功后走 Noise IK / QUIC ────────┤
                 └─ 双方允许时沿用 Noise 加密中继 ────┘
```

访问端每接受一条本机 TCP 连接，就向指定中继入口建立一条新连接。提供端通过原有控制通道获得数据通道，在连接业务目标前先验证访问端。双方完成路径选择后，提供端才连接本地目标。普通浏览器无法直接连接启用了 P2P 的中继端口。若原服务需要公开访问，另设专用 TCP 规则。

## 配置

使用 Rust 1.90 构建默认功能集。提供端保留已有的服务名称、服务令牌和外层传输，例如 WebSocket 或 websocket-noise。中继服务端沿用原配置。下例假设服务端控制地址为 `relay.example.org:2333`，服务 `preview` 的 TCP 入口为 `relay.example.org:5001`。两个客户端使用不同的配置文件和持久状态目录。替换以下占位符后再启动。

```toml
# provider.toml
[client]
remote_addr = "relay.example.org:2333"

[client.services.preview]
local_addr = "127.0.0.1:5174"
token = "<已有的服务令牌>"

[client.services.preview.p2p]
role = "provider"
mode = "auto"
secret = "<独立随机的32字节密钥，编码为64个小写十六进制字符>"
# stun_server = "stun.example.org:3478"
```

```toml
# visitor.toml
[client]
remote_addr = "relay.example.org:5001"

[client.services.visit]
local_addr = "127.0.0.1:15001"

[client.services.visit.p2p]
role = "visitor"
mode = "auto"
secret = "<与提供端相同的独立密钥>"
# stun_server = "stun.example.org:3478"
```

两端分别启动 `rathole --client --state-dir ./provider-ids provider.toml` 和 `rathole --client --state-dir ./visitor-ids visitor.toml`。访问端业务程序连接 `127.0.0.1:15001`。访问端直接使用 TCP 连接服务规则入口，不需要服务令牌。配置文件设为 0600。若与 Summer Client 配合，`secret` 对应配对文件去掉 `p2p-v1:` 前缀后的内容。不要把密钥放进命令行、管理下发或日志。

## 配对与信任

1. 为每个设备对的每条规则生成新的 32 字节随机密钥，使用可信渠道交给访问端。两端在指定目录下按密钥摘要隔离状态，复用原来的私有文件权限、锁和原子写入。每个目录只固定一个对端公钥。不得复用服务令牌或管理密码。
2. 首次使用 `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s`。PSK 为 SHA-256 作用于 ASCII 字符串 `rathole/p2p/bootstrap-psk/v1`、一个零字节和解码后的 32 字节密钥。协商流的 Noise prologue 为 `rathole/p2p/relay/v1`。沿用原来的 2 字节小端长度、4 KiB 握手帧上限和 5 秒握手超时。
3. 提供端验证密钥并保存访问端公钥后发送加密的 `pair-ready-v1`。访问端收到后固定提供端公钥并回复 `pair-commit-v1`，提供端再回复 `pair-done-v1`。持有同一密钥的新设备不能覆盖已有公钥。首次配对依赖密钥的保密性，泄露时应在两端轮换。
4. 已有固定公钥的访问端只使用 `Noise_IK_25519_ChaChaPoly_BLAKE2s`，提供端校验访问端公钥。IK 失败立即终止。严禁自动改用首次配对或普通 TCP。更换设备需同时更新两端密钥，或恢复原身份与固定公钥。

## 路径协商

下表为认证后的 Noise 明文格式，整数用大端序。双向交换时双方先写再读。协议版本通过 Noise prologue 绑定。整体协商超时 8 秒。

| 顺序 | 消息 | 处理 |
| --- | --- | --- |
| 1 | 双方各发策略 u8 | 0 为 `auto`，1 为 `direct`，2 为 `relay`。仅直连与仅中继冲突时关闭；仅中继与自动组合时跳过后续协商 |
| 2 | 双方各发候选就绪标志 u8 | 0 表示不可用，1 表示可用。任一方不可用则按策略回退或关闭 |
| 3 | 双方各发 IPv4 u32、UDP 端口 u16 | 未配置 STUN 时从到中继的本机路由选地址。配置后查询 STUN 映射，复用同一个套接字打洞和运行 QUIC。仅接受有效单播候选和不低于 1024 的端口 |
| 4 | 提供端发 32 字节随机数、证书长度 u16、DER 证书 | 每次连接单独生成临时证书，上限 2048 字节。访问端只信任通过 Noise 收到的本次证书，验证固定名称 `p2p.rathole.invalid` |
| 5 | 在直连 QUIC 双向流重新执行 Noise IK | 双方校验已固定身份。prologue 为 `rathole/p2p/direct/v1`、一个零字节和第 4 步的随机数，使直连与本次协商关联 |
| 6 | 双方在原 Noise 中继各发直连就绪标志 u8 | 双方都为 1 才释放中继数据流并使用直连。网络路径不可用时，只有双方均允许中继才能继续使用原加密流 |

候选准备上限 1.1 秒，STUN 查询上限 850 毫秒。两端分别发送 3 个单字节 UDP 探测包，间隔 15 毫秒。访问端发起 QUIC，提供端仅接受候选地址和端口匹配的连接。QUIC 建路与直连 IK 各限时 2.2 秒。直连身份验证、协议字段或证书验证失败均终止连接。整个过程不提前发送业务数据。

一个连接只选一次路径。直连中断后由上层建立新连接，不迁移存量 TCP 连接，也不重放业务数据。提供端随原控制通道终止而关闭关联会话。每条规则限制并发，提供端最多 128 个数据通道任务，包含待用通道。UDP 被禁、映射随目的地址变化或 NAT 不支持回环时，打洞可能失败。默认不使用第三方 STUN。双方会获知对方的候选地址，中继仍可见连接时序、长度及外层协议元数据。

## Rust 实现与验证

- [Noise Protocol Framework](https://noiseprotocol.org/noise.html) 与 [snow](https://docs.rs/snow/0.9.6/snow/struct.Builder.html) 定义身份握手和 prologue。沿用仓库的 snowstorm 流实现，见 [共享配对逻辑](../../src/transport/noise_pair.rs)。
- [rust-libp2p DCUtR](https://github.com/libp2p/rust-libp2p/blob/master/protocols/dcutr/src/behaviour.rs) 和 [DCUtR 规范](https://github.com/libp2p/specs/blob/master/relay/DCUtR.md) 提供了先通过中继协调、再建立直连的参考。本实现自有消息格式，不宣称兼容 libp2p。
- [stunclient](https://docs.rs/stunclient/0.4.2/stunclient/struct.StunClient.html) 查询映射地址。[Quinn](https://docs.rs/quinn/0.11.12/quinn/struct.Endpoint.html) 和[证书示例](https://github.com/quinn-rs/quinn/blob/main/quinn/examples/common/mod.rs) 用于同套接字 QUIC、临时证书与可靠双向流。实现见 [direct.rs](../../src/p2p/direct.rs)。
- 运行 `cargo test --locked` 验证配置和既有转发。配套 Summer 仓库的 `summer-client/tests/test_p2p.py` 启动真实的两端进程及 WebSocket 中继，通过本地 STUN 测试服务验证直连、回退、重连、身份拒绝和中继字节数。真实跨公网环境需要另行验证 NAT 和防火墙条件。
