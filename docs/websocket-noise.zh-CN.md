# `websocket-noise` 中文部署指南

`websocket-noise` 是独立 transport 类型：先完成 WebSocket/WSS Upgrade，再在 WebSocket Binary 消息体中建立 Noise 加密流，最后才传输现有的 rathole Hello/Auth 和业务数据。它适用于客户端、服务端和中间网络均由同一组织管理或已获得明确授权，同时外层 TLS 可能在 Nginx、负载均衡器或受管安全代理处终止的环境。

它不承诺“不可识别”。公网地址、端口、SNI、WebSocket path、连接持续时间、帧大小、时序以及 Noise framing 仍可能被观察；本功能不包含浏览器 TLS 指纹仿真、域名前置、随机填充、流量整形或主动探测规避。

## 信任模型

- 首次配对使用 `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s`。
- 配对完成后固定服务端公钥，后续连接使用 `Noise_IK_25519_ChaChaPoly_BLAKE2s`。
- 每个客户端状态目录拥有独立静态身份；服务端维护一个已登记客户端公钥列表。
- IK 失败不会自动回退首次配对。需要重新配对时，管理员必须停服务、备份状态目录并删除客户端的 `client-server-pin.toml`。
- `default_token` 同时承担首次登记的 bootstrap secret 和原有服务认证 token。任何持有该 token 的新客户端都能登记；登记数量不设上限，服务端 registry 可能持续增长。

## 配置约束

`websocket-noise` 要求：

1. 客户端和服务端都必须配置 `default_token`。
2. token 的 UTF-8 编码至少 32 字节，应由密码学安全随机源生成。
3. 所有 service 解析后的 token 必须与 `default_token` 完全一致。
4. 两端的 WebSocket path 必须一致；path 只是路由信息，不是认证秘密。

### 服务端（Nginx 后端）

```toml
[server]
bind_addr = "127.0.0.1:42080"
default_token = "替换为至少32字节的高强度随机值"

[server.transport]
type = "websocket-noise"

[server.transport.websocket]
tls = false
path = "/_tunnel/ws"

[server.services.ssh]
bind_addr = "0.0.0.0:5202"
```

### 客户端（连接公网 WSS）

```toml
[client]
remote_addr = "example.com:8443"
default_token = "与服务端完全一致的至少32字节随机值"

[client.transport]
type = "websocket-noise"

[client.transport.tls]
hostname = "example.com"
# 使用私有 CA 时再配置 trusted_root；不要关闭证书校验。

[client.transport.websocket]
tls = true
path = "/_tunnel/ws"

[client.services.ssh]
local_addr = "127.0.0.1:22"
```

公网端口不要求是 443；可使用 8443 或现有入口允许的其他端口。该方案不要求独立子域名，可与现有网站共用 `example.com`。Nginx 配置沿用[同域名 WSS 指南](./websocket-nginx-wss.zh-CN.md)中的精确 `location`、Upgrade headers 和网站 fallback。

## 状态目录

优先级从高到低：

1. `--state-dir /path/to/ids`
2. `RATHOLE_STATE_DIR=/path/to/ids`
3. 配置文件所在目录的 `ids/`

一个状态目录只用于一个逻辑客户端或服务端身份上下文，不要在无关端点之间复用。Unix 上目录必须由运行用户拥有且权限为 `0700`，状态文件必须为 `0600`；权限、所有者、TOML、版本、密钥编码或指纹异常都会失败关闭。

稳定文件名如下：

| 角色 | 文件 | 用途 |
| --- | --- | --- |
| 服务端 | `server-identity.toml` | 服务端静态身份 |
| 服务端 | `server-clients.toml` | 已登记客户端公钥与指纹 |
| 客户端 | `client-identity.toml` | 客户端静态身份 |
| 客户端 | `client-server-pin.toml` | 固定的服务端公钥 |

进程会对状态目录持有排他锁。不要让两个 rathole 进程共享同一状态目录。所有人工操作都应先停止服务并完整备份目录：

- 撤销客户端：从服务端 registry 删除对应条目。
- 显式重新配对：删除客户端 pin，保留客户端 identity。
- 轮换客户端身份：删除客户端 identity；下次启动会生成新身份并使旧 pin 失效。
- 轮换服务端身份：删除服务端 identity，保留 registry；旧客户端 pin 会拒绝新身份，需逐个显式重置。

不要手工“修复”损坏或未知版本状态；应从已验证备份恢复。

## Docker

镜像默认设置 `RATHOLE_STATE_DIR=/app/ids`，以 UID/GID `1000:1000` 运行，并声明 `/app/ids` 为持久卷。Nginx 在宿主机、rathole 在容器内时，容器专用 `server.toml` 应使用 `bind_addr = "0.0.0.0:42080"`，再仅向宿主机回环地址发布该端口。生产部署应显式挂载命名卷或 bind mount：

```bash
docker run --rm \
  -p 127.0.0.1:42080:42080 \
  -v "$PWD/server.toml:/app/server.toml:ro" \
  -v rathole-server-ids:/app/ids \
  rathole:local --server /app/server.toml
```

客户端应使用独立状态目录；配套 Compose 示例默认挂载部署目录下的 `./ids`。不要把客户端和服务端指向同一个状态目录。

服务端和客户端的完整 Docker Compose 示例、容器网络说明、权限准备、启动验证及 502 排障见 [`websocket-noise` Docker Compose 部署指南](./websocket-noise-docker-compose.zh-CN.md)。服务端运行在容器内时，应在容器内监听 `0.0.0.0`，再通过 Docker 仅向宿主机回环地址发布 Nginx 后端端口；不要把容器内的 `127.0.0.1` 误当作宿主机回环地址。

## 验证与排障

- 首次启动后应生成 identity、服务端 registry 和客户端 pin；第二次连接或进程重启后应继续成功且 registry 不重复登记相同公钥。
- token 错误时不会提交服务端登记或客户端 pin。
- pin 不匹配、客户端未登记、状态损坏、权限不安全、消息被篡改/截断或握手超时都会关闭连接，不会降级为普通 WebSocket。
- 外层代理能看到 WebSocket Binary 消息及其长度和时序，但不能从消息体直接读取 token、Hello/Auth 或转发内容。
- `websocket-noise` 将单个 WebSocket Binary 消息/帧限制为 4 KiB，并自动分片更大的加密记录；这不会改变应用看到的连续字节流，也不会影响原有 `websocket` transport 的限制。
- Nginx 404、502、证书错误和空闲超时的排查方式见[同域名 WSS 指南](./websocket-nginx-wss.zh-CN.md)。
