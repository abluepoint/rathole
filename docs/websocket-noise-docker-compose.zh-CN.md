# `websocket-noise` Docker Compose 部署指南

本文分别提供服务端和客户端 Compose 示例，适用于 Nginx 在公网终止 TLS、rathole 在 WSS Upgrade 后建立 Noise 加密流的部署方式。

配套文件：

- [服务端 Compose](../examples/websocket_noise_docker_compose/server/compose.yml)
- [服务端配置](../examples/websocket_noise_docker_compose/server/server.toml)
- [客户端 Compose](../examples/websocket_noise_docker_compose/client/compose.yml)
- [客户端配置](../examples/websocket_noise_docker_compose/client/client.toml)

示例默认使用本地镜像 `rathole:websocket-noise-amd64`。ARM64 主机启动时设置：

```bash
export RATHOLE_IMAGE=rathole:websocket-noise-arm64
```

不要把真实 token 提交到 Git。生成新 token：

```bash
openssl rand -hex 32
```

生成结果是包含 32 字节随机熵的 64 位十六进制字符串。客户端与服务端的 `default_token` 必须完全一致。

## 服务端 Compose

### 网络关系

```text
公网 WSS
  → 宿主机 Nginx
  → 127.0.0.1:12333
  → Docker 发布端口
  → rathole 容器 0.0.0.0:12333

公网业务连接
  → 宿主机 6768
  → rathole 容器 0.0.0.0:6768
```

服务端容器内必须监听 `0.0.0.0:12333`。如果在容器内配置为 `127.0.0.1:12333`，Docker 发布端口无法访问该监听器，Nginx 会返回 502。

### 准备目录

```bash
mkdir -p rathole-server
cd rathole-server
```

将示例中的 `compose.yml` 和 `server.toml` 复制到该目录，然后完成以下替换：

1. 将 `REPLACE_ME` 替换为新生成的 token。
2. 将 `/_tunnel/ws` 替换为实际 WebSocket path，并同步修改 Nginx 和客户端。
3. 按实际业务修改 `orca`、容器端口 `6768` 和宿主机发布端口。

配置文件包含 token。在 Linux 上建议让容器运行用户读取该文件：

```bash
sudo chown 1000:1000 server.toml
sudo chmod 600 server.toml
```

### 启动与验证

```bash
docker compose config --quiet
docker compose up -d
docker compose ps
docker compose logs --tail 100 rathole-server
```

宿主机验证后端监听：

```bash
nc -vz 127.0.0.1 12333
```

Nginx 对应配置：

```nginx
location = /_tunnel/ws {
    proxy_pass http://127.0.0.1:12333;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $connection_upgrade;
    proxy_set_header Host $host;
    proxy_read_timeout 1h;
    proxy_send_timeout 1h;
}
```

如果 Nginx 也运行在 Docker 中，不要使用 `127.0.0.1`。应将两个容器加入同一用户自定义网络，并使用服务名，例如：

```nginx
proxy_pass http://rathole-server:12333;
```

这种拓扑下可以删除服务端 Compose 中 `127.0.0.1:12333:12333` 的端口发布，但 rathole 容器内仍应监听 `0.0.0.0:12333`。

## 客户端 Compose

客户端示例默认面向 Linux Docker Engine，使用 `network_mode: host`。这样 `client.toml` 中的 `127.0.0.1:6767` 指向客户端宿主机，而不是容器自身。

### 准备目录

```bash
mkdir -p rathole-client
cd rathole-client
mkdir -p ids
```

将示例中的 `compose.yml` 和 `client.toml` 复制到该目录，然后完成以下替换：

1. 将 `example.com:8443` 改为实际公网域名和端口。
2. 将 TLS `hostname` 改为证书覆盖的实际域名。
3. 将 `REPLACE_ME` 替换为与服务端相同的新 token。
4. 将 WebSocket path 改为与服务端、Nginx 完全一致的值。
5. 将 `127.0.0.1:6767` 改为客户端机器上的实际本地服务地址。

客户端示例将状态直接保存到当前部署目录的 `./ids`，便于备份、迁移和检查，不使用 Docker 命名卷。在 Linux 上设置配置文件和状态目录权限：

```bash
sudo chown 1000:1000 client.toml
sudo chmod 600 client.toml
sudo chown -R 1000:1000 ids
sudo chmod 700 ids
sudo find ids -type f -exec chmod 600 {} \;
```

如果 `ids` 中已经存在状态文件，还应确保文件权限为 `0600`。容器启动前可检查：

```bash
stat -c '%a %u:%g %n' ids
```

期望输出中的模式和所有者为 `700 1000:1000`。Docker Desktop 的 bind mount 所有者映射可能与 Linux 不同；可以使用一次性辅助容器调整本地目录，该方式已在 Docker Desktop 上验证：

```bash
docker run --rm \
  -v "$PWD/ids:/ids" \
  alpine:3.20 sh -c \
  'chown -R 1000:1000 /ids && chmod 0700 /ids && find /ids -type f -exec chmod 0600 {} \;'
```

若客户端日志停止在配置监听阶段且没有建立连接，应从辅助 Linux 容器内再次检查 `/app/ids` 的模式与 UID/GID。

### 启动与验证

```bash
docker compose config --quiet
docker compose up -d
docker compose ps
docker compose logs --tail 100 rathole-client
```

首次成功配对后，服务端卷中会生成 `server-identity.toml` 和 `server-clients.toml`，客户端本地 `./ids` 目录中会生成 `client-identity.toml` 和 `client-server-pin.toml`。

从能够访问服务端业务端口的机器验证真实转发：

```bash
nc -vz SERVER_ADDRESS 6768
```

端口可连接只证明 TCP 入口存在；还应使用实际业务客户端验证返回内容和业务行为。

### Docker Desktop 或非 host 网络

如果不能使用 `network_mode: host`，从客户端 Compose 中删除该项并加入：

```yaml
extra_hosts:
  - "host.docker.internal:host-gateway"
```

同时把 `client.toml` 改为：

```toml
[client.services.orca]
local_addr = "host.docker.internal:6767"
```

在 Linux 上，本地业务服务必须监听 Docker bridge 可到达的地址；仅监听宿主机 `127.0.0.1` 时，应优先使用 `network_mode: host`，不要为了连通而把业务端口无保护地暴露到公网。

## 状态卷与日常操作

服务端和客户端必须使用不同的状态存储：

- 服务端：`rathole-server-ids`
- 客户端：Compose 文件所在目录的 `./ids`

普通停止不会删除服务端命名卷或客户端本地状态目录：

```bash
docker compose down
```

服务端不要执行 `docker compose down -v`，否则会删除 identity 和客户端 registry，导致现有配对关系失效。客户端本地 `./ids` 不会被 `docker compose down` 删除，但升级、迁移或人工维护前仍应停止容器并完整备份该目录。

查看实际状态存储：

```bash
docker volume ls
docker inspect rathole-server
docker inspect rathole-client
ls -la ./ids
```

## 常见故障

### 服务端没有监听后端端口

```bash
docker compose ps -a
docker compose logs --tail 200 rathole-server
```

重点检查：

- `command` 是否包含 `--server /app/server.toml`。
- `server.toml` 是否成功挂载并可由 UID/GID `1000:1000` 读取。
- 容器内是否监听 `0.0.0.0:12333`。
- `/app/ids` 是否使用可写的独立命名卷。
- 运行镜像是否包含 `websocket-noise` 实现。

### Nginx 返回 502

先从 Nginx 所在网络命名空间访问 rathole 后端。Nginx 在宿主机时执行：

```bash
nc -vz 127.0.0.1 12333
```

连接被拒绝表示服务未监听、端口未发布或发布地址错误。若 Nginx 在容器内，检查两个容器是否加入同一网络，以及 `proxy_pass` 是否使用正确的服务名。

### 客户端持续重连

检查公网域名和端口、证书 SAN、TLS `hostname`、WebSocket path、两端 token，以及客户端 pin 与服务端 identity 是否匹配。IK 失败不会自动回退到首次配对；不要通过删除全部状态卷反复试错。
