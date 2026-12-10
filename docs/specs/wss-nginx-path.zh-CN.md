# 同域名 Nginx WSS 与可配置 WebSocket 路径规格

## Problem Statement

当前 rathole 的 WebSocket 客户端固定向 `/` 发起握手，服务端接受 WebSocket 握手时也不校验请求路径。这使部署方难以在不能使用独立子域名的情况下，将 rathole 与现有 HTTPS 网站稳定地放在同一个域名下：Nginx 无法依据一个双方共同约定的专用路径进行精确分流，错误路径也可能被后端接受。

现有示例经常使用 `2333`，但端口并非源码中的固定默认值。单纯更换端口不能改变明文 TCP、Noise 或 rathole 直接终止 TLS 时呈现的服务形态。部署方需要让公网入口表现为由 Nginx 提供的标准 TLS/WSS 服务，并让 rathole 后端只在回环地址的稳定高位端口接收 Nginx 转发，从而降低普通端口扫描、默认特征库和被动 DPI 直接识别 rathole 默认部署形态的概率。

该能力必须保持现有 WebSocket 配置兼容，不改变 rathole 内层 bincode Hello、Auth、控制命令和协议版本，也不把路径当作认证凭据。

## Solution

为 WebSocket 传输增加可选的静态 `path` 配置。未配置时使用 `/`，使现有配置无需修改即可继续运行；新部署可以在客户端和服务端配置同一个以 `/` 开头的专用路径。

客户端在 WebSocket 握手 URL 中使用该路径。服务端在升级 WebSocket 前，对 HTTP 请求 URI 的 path 部分做大小写敏感的精确匹配；路径不匹配时拒绝升级并返回普通 HTTP 404 响应。配置值必须是绝对路径，不能包含 query 或 fragment。运行时只比较 URI 的 path 部分，query 不参与路由或认证。

公网部署使用现有网站域名和 Nginx。Nginx 在部署方选择的公网地址及端口终止受信任 TLS，通过精确 `location` 将专用 WebSocket 路径转发到仅监听回环地址稳定高位端口的 rathole WebSocket 后端；其他请求继续由现有网站处理。公网端口可以是 443，也可以是部署环境允许的其他端口。

客户端到 Nginx 使用启用 TLS 的 WebSocket 传输，Nginx 到回环后端使用不启用 TLS 的 WebSocket 传输。认证继续由 rathole 现有 token 完成，不增加自定义 Header、Cookie、签名参数或其他握手层认证。

交付内容包括源码行为、自动化测试、中文配置与部署文档，以及同域名、可配置公网监听端口的 Nginx WSS 示例。

## User Stories

1. As a rathole 部署管理员, I want to configure a dedicated WebSocket path, so that Nginx can route rathole traffic without requiring a separate subdomain.
2. As an existing rathole WebSocket user, I want configurations without `path` to continue using `/`, so that upgrading does not require an immediate configuration migration.
3. As a rathole client operator, I want the client to send the configured path during the WebSocket handshake, so that it reaches the matching Nginx route.
4. As a rathole server operator, I want the server to accept only the configured path, so that unrelated WebSocket requests are not upgraded by the rathole backend.
5. As a website operator, I want rathole and the existing website to share one domain, so that deployment does not depend on creating an additional DNS name.
6. As a website operator, I want non-rathole paths to continue reaching the existing website, so that adding rathole does not replace or disrupt normal HTTPS content.
7. As an infrastructure administrator, I want the public Nginx listen address and port to remain configurable, so that the deployment works when 443 is unavailable or inappropriate.
8. As an infrastructure administrator, I want the rathole server listener bound to a loopback address, so that the WebSocket backend is not directly exposed to the public network.
9. As an infrastructure administrator, I want the loopback backend to use a stable high port selected by the deployment, so that Nginx upstream configuration is deterministic without relying on the common example port.
10. As a security-conscious operator, I want public traffic to use a standard trusted TLS/WSS endpoint, so that passive observers cannot read the inner rathole protocol bytes.
11. As a security-conscious operator, I want path mismatches to receive a generic HTTP rejection, so that the backend does not disclose rathole-specific protocol details before authentication.
12. As a configuration author, I want invalid relative paths to be rejected during configuration validation, so that malformed deployments fail early instead of panicking or retrying indefinitely.
13. As a configuration author, I want query and fragment markers rejected in configured paths, so that routing semantics remain unambiguous across the client, server and Nginx.
14. As a configuration author, I want path matching to be case-sensitive and exact, so that `/Tunnel`, `/tunnel` and nested paths cannot be confused.
15. As a rathole user, I want query parameters to be excluded from path matching and authentication semantics, so that the path remains a routing selector rather than a secret.
16. As a rathole user, I want existing token authentication to remain authoritative, so that the security model and service configuration do not change.
17. As a rathole maintainer, I want the inner Hello, Auth and control protocol to remain unchanged, so that current clients, servers and service behavior stay compatible.
18. As a rathole maintainer, I want custom-path forwarding tested through real client and server instances, so that configuration parsing, URL construction, handshake validation and data forwarding are verified together.
19. As a rathole maintainer, I want legacy `/` behavior covered by automated tests, so that future changes cannot silently break old WebSocket configurations.
20. As a rathole maintainer, I want an actual wrong-path WebSocket handshake test, so that rejection behavior is verified without depending on private implementation fields.
21. As a deployment administrator, I want a complete Chinese Nginx and rathole configuration example, so that I can adapt the domain, certificate paths, public port, backend port and service definitions safely.
22. As a deployment administrator, I want the documentation to explain the limits of this design, so that I do not mistake WSS routing for protection against targeted active probing or traffic analysis.

## Implementation Decisions

- Extend the WebSocket transport configuration with an optional string path whose default value is `/`.
- Preserve deserialization compatibility for all existing WebSocket configurations that only specify whether TLS is enabled.
- Validate the configured value before startup: it must begin with `/`, must not contain `?` or `#`, and must be usable as the path component of a WebSocket URL.
- Keep the configured path static for the lifetime of the transport. Dynamic, rotating or per-service paths are not introduced.
- Use the configured path when constructing every client WebSocket handshake request, including control and data connections created by the existing transport abstraction.
- Validate the path during the server-side HTTP Upgrade handshake, before constructing the WebSocket tunnel and before processing any rathole application message.
- Compare only the request URI path component with the configured value. Matching is exact and case-sensitive; query parameters do not participate.
- Reject path mismatches with a generic HTTP 404 response and do not include rathole-specific response content.
- Keep the existing TLS selection controlled by the WebSocket transport's TLS option. A deployment behind Nginx uses TLS on the client-facing connection and plain WebSocket only on the loopback Nginx-to-rathole connection.
- Keep the existing rathole token authentication flow unchanged. The WebSocket path is routing metadata and is never documented or treated as an authentication secret.
- Keep the existing bincode Hello, Auth, control command and protocol version unchanged.
- Do not introduce Host or Origin allowlists as part of this change. Nginx remains responsible for virtual-host selection and public HTTP behavior.
- Document a same-domain Nginx topology with an exact WebSocket location, HTTP/1.1 upstream proxying, Upgrade and Connection headers, long-lived connection timeouts, a configurable public listen port and a loopback-only upstream.
- Document that 443 is recommended when it fits the deployment but is not required by the feature or example.
- Document that the existing website remains the fallback for all non-matching paths and that the rathole backend must not be exposed on a public interface.
- Add a paired client/server configuration example using the same path, a public domain and configurable public and backend ports.

## Testing Decisions

- Tests must assert externally observable behavior rather than private fields or a particular helper-function layout.
- The primary test seam is the existing end-to-end integration harness that starts real rathole client and server instances from configuration files and verifies forwarded TCP or UDP traffic. Add custom-path coverage at this seam so configuration parsing, client request construction, server validation and tunnel operation are proven together.
- Preserve an end-to-end test using legacy WebSocket configuration without `path` to prove that `/` remains the default and old configuration files continue to work.
- Add a focused asynchronous transport-handshake test using real loopback sockets for the negative case. A client requesting a different path must fail the WebSocket upgrade, while the server reports a handshake rejection rather than creating a tunnel.
- Add configuration parser tests covering the default path, a valid custom absolute path, a relative path, a path containing `?`, and a path containing `#`.
- Include case-sensitive mismatch coverage so a path differing only by letter case is rejected.
- Query parameters may be included in a direct handshake test to prove that matching uses the URI path component only; they must not be accepted as part of the configured value.
- Reuse the repository's current configuration-test and integration-test patterns rather than adding a separate test framework.
- Run formatting checks, the targeted configuration and WebSocket tests, the existing integration suite with WebSocket features, and a complete project build before declaring implementation complete.
- Record the number of executed, failed and skipped tests separately from build and formatting results.

## Out of Scope

- Browser TLS fingerprint emulation or reproducing a specific browser's ClientHello.
- Random padding, packet-length shaping, traffic morphing, cover traffic or timing perturbation.
- Guarantees against targeted active probing, endpoint compromise or dedicated statistical traffic analysis.
- Hiding generic metadata such as destination address, public port, TLS SNI where applicable, connection duration, packet sizes or timing.
- Changing the inner bincode protocol, Hello/Auth messages, command encoding or protocol version.
- Adding WebSocket handshake authentication through custom headers, cookies, signed URLs, query parameters or mutual TLS.
- Treating the configured path as a password, token or confidential value.
- Supporting an independent subdomain as a requirement; deployments may still choose one, but this specification targets the constrained same-domain case.
- Automatically installing, modifying, reloading or managing Nginx, certificates, DNS or firewall rules.
- Adding Caddy, Apache, HAProxy, CDN or cloud load-balancer examples in this change.
- Selecting a mandatory public port. Port 443 remains a recommendation, not a protocol requirement.
- Automatically choosing or randomizing the loopback backend port.
- Per-service WebSocket paths, multiple accepted paths, wildcard paths or regular-expression matching.

## Further Notes

- Threat model: reduce recognition by ordinary port scans, default signature databases and passive DPI; targeted active detection is explicitly not a success criterion.
- WSS encrypts the rathole application bytes in transit between the client and Nginx, but it does not make long-lived tunnel traffic indistinguishable from ordinary short-lived browser traffic.
- A non-standard public TLS port can still be discovered as TLS by scanning. The purpose of making the port configurable is deployment compatibility, not proof of invisibility.
- Nginx must use the same case-sensitive path value as both rathole endpoints. Configuration drift should produce a failed WebSocket handshake, not a fallback connection.
- The example path must be presented as an editable routing value rather than a universal default, so deployments do not converge on a new recognizable path.
- Rollback consists of removing the custom path from both endpoints, restoring `/` routing, or returning to an earlier binary; the default-path compatibility requirement keeps this rollback straightforward.
