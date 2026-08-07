# 同域名 Nginx WSS 部署指南

本方案让 rathole 与现有 HTTPS 网站共用同一个域名，由 Nginx 在公网终止 TLS，并只把一个精确 WebSocket 路径转发给仅监听回环地址的 rathole 服务端。

```text
rathole 客户端
  └─ TLS + WebSocket → example.com:8443/_tunnel/ws
                         └─ Nginx
                            ├─ /_tunnel/ws → ws://127.0.0.1:42080
                            └─ 其他路径      → 现有网站
```

公网端口由部署环境决定。网络策略允许且不会与现有入口冲突时通常建议使用 443，也可以使用 8443 等其他端口；若不是 443，客户端 `remote_addr` 和访问策略必须包含实际端口。

## 配置文件

配套示例位于：

- [客户端配置](../examples/websocket_nginx_wss/client.toml)
- [服务端配置](../examples/websocket_nginx_wss/server.toml)
- [Nginx 配置](../examples/websocket_nginx_wss/nginx.conf)
- [`websocket-noise` 服务端与客户端 Docker Compose 指南](./websocket-noise-docker-compose.zh-CN.md)

示例使用以下三项部署值，修改时必须保持三处一致：

| 配置项 | 示例值 | 使用位置 |
| --- | --- | --- |
| 公网监听地址 | `0.0.0.0` | Nginx `listen`；按部署网络边界修改 |
| 公网端口 | `8443` | 客户端 `remote_addr` 与 Nginx `listen` |
| 站点域名 | `example.com` | 客户端 `remote_addr`、TLS `hostname`、Nginx `server_name` 与证书 SAN |
| WebSocket path | `/_tunnel/ws` | 客户端、服务端和 Nginx 精确 `location` |
| 回环后端 | `127.0.0.1:42080` | 服务端 `bind_addr` 与 Nginx `proxy_pass` |

客户端到 Nginx 的 `[client.transport.websocket].tls` 必须为 `true`。Nginx 已经终止 TLS，因此服务端回环连接的 `[server.transport.websocket].tls` 使用 `false`。

如果 TLS 会在受管代理处终止，而仍需让代理无法读取 rathole 的 token、Hello/Auth 和转发内容，请在两端把 transport 类型改为 `websocket-noise`，并按 [`websocket-noise` 中文部署指南](./websocket-noise.zh-CN.md)配置独立状态目录。Nginx 的同域名、任意公网端口和精确 path 拓扑保持不变。

## 部署步骤

1. 把示例域名、端口、路径、证书路径、服务 token 和实际业务地址替换为部署值。
2. 在服务端启动 `rathole server.toml`，确认只监听预期的回环地址和高位端口。
3. 将 Nginx 示例中的 `map` 放入 `http` 上下文，将 `server` 块合并到现有网站配置。保留现有网站的 fallback，不要为 rathole 创建独立子域名。
4. 执行 `nginx -t`，确认配置通过后再按现有运维流程平滑重载 Nginx。
5. 在客户端启动 `rathole client.toml`，确认实际转发服务可访问。

若 Nginx 与 rathole 服务端不在同一网络命名空间，不能直接照搬 `127.0.0.1`；应改用只对反向代理可达的私有地址，并通过防火墙限制来源。Nginx 在宿主机、rathole 在 Docker 时，rathole 应在容器内监听 `0.0.0.0`，Docker 再将该端口发布到宿主机 `127.0.0.1`；具体示例见 [Docker Compose 指南](./websocket-noise-docker-compose.zh-CN.md)。

## 路径行为

- 配置值必须以 `/` 开头，不能包含重复 `/`、query 或 fragment。Nginx 默认会合并重复斜杠，因此 rathole 在启动前拒绝这类歧义配置。
- 服务端按大小写敏感的 URI path 精确匹配；`/_tunnel/ws` 与 `/_Tunnel/ws`、`/_tunnel/ws/` 均不同。
- 请求 `/_tunnel/ws?trace=1` 时，只比较 `/_tunnel/ws`，query 不参与路由或认证。
- 错误路径返回普通 HTTP 404，不建立 rathole tunnel。
- path 不是秘密，也不能替代 rathole token。请为 token 使用独立的高强度随机值，并确保客户端与服务端一致。

## 安全边界

该拓扑让公网侧呈现由 Nginx 提供的标准 TLS/WSS 和正常网站 fallback，可降低普通端口扫描、默认特征库以及只能观察加密外层的被动 DPI 直接识别默认 rathole 传输的概率。

它不承诺对抗针对性主动探测、TLS 指纹关联、长期流量统计或包长/时序分析，也没有实现浏览器指纹仿真、随机填充和流量整形。Nginx、TLS 证书、系统补丁、访问控制以及 rathole token 仍需按正常生产安全要求维护。

## 排障

- Nginx 返回 404：核对客户端 path、Nginx 精确 `location` 和服务端 path 的大小写及尾部斜杠。
- TLS 证书错误：核对 `remote_addr`、`hostname`、证书 SAN 和系统信任链；不要通过关闭证书验证绕过问题。
- Nginx 返回 502：确认 rathole 服务端正在监听配置的回环地址和端口，且 Nginx 所在网络命名空间可以访问它。
- 连接一段时间后断开：核对 Nginx 的 `proxy_read_timeout`、`proxy_send_timeout` 以及中间负载均衡器的空闲超时。
