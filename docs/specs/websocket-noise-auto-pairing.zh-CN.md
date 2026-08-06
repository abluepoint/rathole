# 基于 WSS 的端到端 Noise 自动配对传输规格

## Problem Statement

现有 WSS 部署可以让公网入口表现为标准 HTTPS/WebSocket 服务，并允许 Nginx 在同一域名、可配置公网端口和专用路径下转发 rathole 流量。但是，当客户端到 Nginx 之间的 TLS 被授权网络中的中间代理终止和解密后，Nginx 代理侧仍能直接看到 WebSocket Binary 消息体中的 rathole 应用协议，包括固定的 Hello/Auth 结构、服务认证相关数据和转发业务内容。外层 HTTPS 因而不能单独满足“代理终止 TLS 后仍保持端到端保密”的要求。

部署管理员需要一种新的、显式选择的 WSS 传输方式：公网和代理侧继续使用标准 WebSocket，WebSocket Upgrade 完成后立即在客户端与 rathole 服务端之间建立独立的端到端 Noise 安全层，再承载现有 bincode 协议。该方式应降低普通端口扫描、默认特征库和被动 DPI 直接命中 rathole 明文特征的概率，并保证代理侧无法恢复 token、Hello/Auth 或业务数据。

该能力还必须避免把密钥配置变成新的部署负担。服务端和客户端首次运行时应自动生成各自的静态身份；首次连接使用进程级强 `default_token` 完成自动配对，后续连接固定服务端公钥并认证每个客户端的独立身份。身份必须持久化、失败关闭且不能在认证失败后自动降级到首次配对或 plain WSS。

本规格只适用于客户端、服务端和相关网络均由部署方管理或已经获得明确授权的场景。它不承诺绝对不可识别，也不以绕过第三方安全控制、主动探测或终端审计为目标。

## Solution

新增独立传输类型 `websocket-noise`。它复用现有 WebSocket 的 TLS、同域名和可配置 path 能力，但不会在 WebSocket Upgrade 后立即发送现有 rathole Hello/Auth。客户端和服务端先在 WebSocket Binary 消息中完成 Noise 握手；只有 Noise 握手、身份授权和必要的配对状态提交全部成功后，才把加密流交给现有 rathole 应用协议。

客户端尚未固定服务端公钥时，使用 `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s` 完成首次自动配对。配对 PSK 由双方进程级 `default_token` 通过固定、带域分离的 SHA-256 派生为 32 字节，token 本身不出现在 WebSocket 消息体中。服务端在加密握手内获得客户端静态公钥并自动登记；客户端获得并固定服务端静态公钥。服务端先原子提交客户端登记，客户端再原子提交服务端 pin，双方完成加密确认后才允许发送 Hello/Auth。

客户端已经固定服务端公钥后，所有新连接使用 `Noise_IK_25519_ChaChaPoly_BLAKE2s`。服务端从 IK 握手中取得客户端静态公钥，并在交付应用流之前检查登记表。IK 失败、客户端未登记或服务端 pin 不匹配时立即关闭连接，客户端不得自动回退 XXpsk3。plain WSS 客户端也不能连接 `websocket-noise` 服务端。

每个客户端进程拥有独立、自动生成并持久化的 X25519 静态身份；服务端拥有自己的持久静态身份和客户端登记表。Docker 镜像默认使用 `/app/ids`，原生运行默认使用配置文件解析后所在目录的 `ids/`。`--state-dir` 优先级最高，环境变量 `RATHOLE_STATE_DIR` 次之；Docker 镜像通过该环境变量把默认值设为 `/app/ids`。状态采用版本化、可读的 TOML 文件，私钥不额外加密，但 Unix 文件权限必须为 `0600`、目录权限必须为 `0700`，并使用排他锁、排他创建和同目录原子写入。

`websocket-noise` 强制要求客户端和服务端各自配置进程级 `default_token`。解析后所有 service token 必须与该值一致；任一 service 使用不同 token 时启动失败。`default_token` 的 UTF-8 字节长度必须至少为 32 字节，文档要求使用密码学安全随机源生成；实现不使用不可靠的“熵评分”推测随机性。

状态不存在时按首次运行规则初始化；状态损坏、版本未知、权限异常、目录不可写或状态关系不一致时失败关闭，不静默修复。客户端状态完全丢失后会生成新身份并重新登记，旧服务端登记由管理员手工清理。服务端身份丢失或被显式删除后会生成新身份，已经固定旧公钥的客户端必须由管理员显式删除 server pin 后才能重新配对。

不新增身份管理 CLI。管理员必须先停止服务并备份状态目录，再通过可读状态文件完成维护：删除服务端登记表中的客户端条目执行吊销；删除客户端 server pin 执行重新配对；删除本地 identity 文件执行显式身份轮换。客户端 identity 被删除时，新身份生成会使旧 pin 失效并进入重新配对；服务端 identity 被删除时，登记表可保留，但所有客户端都必须重新固定新服务端公钥。

公网拓扑保持为客户端 WSS → TLS 解密代理 → Nginx 终止 TLS → 回环明文 WebSocket → 端到端 Noise → 现有 rathole 协议。外部仍可观察域名、地址、端口、WebSocket path、连接时长、Binary 帧大小与时序以及标准 Noise 握手形态；这些元数据不属于本规格的保密承诺。

## User Stories

1. As a rathole 部署管理员, I want an explicit `websocket-noise` transport, so that I can enable end-to-end protection without changing existing transports.
2. As a network owner using an authorized TLS inspection proxy, I want WebSocket message bodies to remain encrypted after HTTPS termination, so that the proxy cannot read tunnel application data.
3. As a security-conscious operator, I want the rathole Hello/Auth exchange to occur only inside Noise, so that product-specific application bytes are not exposed before authentication.
4. As a security-conscious operator, I want service tokens to remain absent from proxy-side WebSocket bodies, so that TLS inspection does not reveal bootstrap or application credentials.
5. As a deployment administrator, I want the new transport to reuse standard WSS and Nginx routing, so that it works with the existing same-domain deployment model.
6. As a deployment administrator, I want the public Nginx address and port to remain configurable, so that the feature does not require standard port 443.
7. As a website operator, I want the existing site and `websocket-noise` endpoint to share one domain and a configured path, so that no independent subdomain is required.
8. As a rathole operator, I want the Nginx-to-rathole hop to remain plain WebSocket on loopback, so that TLS terminates at Nginx while Noise still spans the actual endpoints.
9. As an existing rathole user, I want TCP, TLS, Noise and plain WebSocket transports to keep their current behavior, so that adding the new type does not silently change old deployments.
10. As a rathole maintainer, I want `websocket-noise` to be a separate transport type rather than a runtime boolean on WebSocket, so that the security boundary remains explicit and testable.
11. As a first-time client operator, I want the client identity generated automatically, so that I do not have to create or paste a private key before connecting.
12. As a first-time server operator, I want the server identity generated automatically, so that a secure default startup does not require manual key provisioning.
13. As a client operator, I want the first connection to pair using the existing process-level token, so that no additional bootstrap secret has to be distributed.
14. As a server operator, I want every newly paired client to retain its own static identity, so that one client can later be revoked without rotating all other clients.
15. As a client operator, I want the server public key fixed after pairing, so that a different or regenerated server identity is rejected instead of silently trusted.
16. As a server operator, I want paired connections to use Noise IK, so that both the server identity and the individual client identity are authenticated before Hello/Auth.
17. As a server operator, I want a valid bootstrap token to authorize automatic registration of a new client, so that first-run deployment remains zero-touch for keys.
18. As a security-conscious operator, I want an IK failure never to trigger automatic XXpsk3 fallback, so that a pin or authorization failure cannot be converted into a downgrade.
19. As a security-conscious operator, I want plain WSS and malformed Noise clients rejected, so that the new endpoint never exposes a compatibility path to clear application messages.
20. As a configuration author, I want `default_token` to be mandatory for `websocket-noise`, so that the bootstrap trust root is never implicit.
21. As a configuration author, I want short bootstrap tokens rejected at startup, so that accidental weak secrets do not protect automatic client enrollment.
22. As a configuration author, I want every resolved service token to equal `default_token`, so that the transport can select one unambiguous bootstrap PSK before any service Hello exists.
23. As a configuration author, I want a differing per-service token to fail startup with a local configuration error, so that the server does not try multiple tokens on incoming handshakes.
24. As a client operator, I want multiple services starting concurrently to share one pairing operation, so that the client is registered once and all later connections use the committed pin.
25. As a server operator, I want an interrupted first pairing to be safely retryable for the same client key, so that crashes do not create ambiguous or duplicate authorization state.
26. As a security-conscious operator, I want application traffic released only after both sides confirm durable pairing state, so that Hello/Auth cannot race ahead of identity persistence.
27. As a Docker operator, I want `/app/ids` created with UID/GID `1000:1000`, so that the non-root process can initialize identity state.
28. As a Docker operator, I want `/app/ids` declared as persistent state, so that container replacement does not silently replace the server identity or client pin.
29. As a native-binary operator, I want identity state beside the resolved configuration directory by default, so that state location is deterministic without relying on HOME.
30. As an operator with a custom filesystem layout, I want CLI and environment overrides for the state directory, so that read-only application directories and managed volumes are supported.
31. As a security-conscious operator, I want private state files readable only by the process owner, so that automatic initialization does not create broadly readable private keys.
32. As an operator, I want corrupt, unknown-version or permission-invalid state to fail closed, so that the process never silently replaces trusted identity material.
33. As an operator, I want state writes to be atomic and protected by an exclusive process lock, so that concurrent startup or interruption cannot leave partially committed trust state.
34. As an administrator, I want readable versioned state files, so that I can inspect and back up identity metadata without a dedicated management service.
35. As an administrator, I want to revoke one client by deleting its server registration entry while the service is stopped, so that other clients remain authorized.
36. As a client administrator, I want to delete the server pin to request an explicit re-pair, so that a deliberate server identity change can be accepted without an automatic fallback.
37. As an administrator, I want to delete an identity file to perform an explicit key rotation, so that identities never rotate on an unattended timer.
38. As an administrator, I want old client identities to remain visible after a client loses state, so that cleanup is deliberate and auditable rather than automatic.
39. As a server operator, I want client registration entries to have stable fingerprints and optional local aliases, so that audit logs and manual maintenance can identify a client without logging its raw key.
40. As an auditor, I want local logs to contain only source, role or alias, key fingerprint and a generic failure stage, so that troubleshooting does not expose token, private keys or business content.
41. As a remote peer, I want failed handshakes to receive only standard WebSocket closure without product-specific text, so that unauthenticated failures disclose minimal implementation detail.
42. As a rathole maintainer, I want the WebSocket Upgrade and Noise handshake to share one five-second attempt deadline, so that unauthenticated peers cannot hold handshake resources indefinitely.
43. As a rathole maintainer, I want each Noise handshake message limited to 4 KiB and non-Binary messages rejected, so that the pre-authentication parser has a small, deterministic resource bound.
44. As a rathole maintainer, I want encrypted records to fail on tampering or truncation, so that corrupted traffic is never passed to the existing protocol decoder.
45. As a rathole user, I want existing bincode protocol versions and service authentication behavior to remain unchanged inside Noise, so that the feature does not require an application protocol migration.
46. As a TCP service user, I want TCP forwarding to work through `websocket-noise`, so that the new security layer supports the primary tunnel use case.
47. As a UDP service user, I want UDP forwarding to work through `websocket-noise`, so that the new security layer is not limited to TCP services.
48. As a maintainer, I want a proxy-side capture test proving token, Hello/Auth and a known payload marker are absent from WebSocket Binary bodies, so that the central confidentiality claim is executable.
49. As a maintainer, I want first pairing, persisted state and later IK connections covered at the real client/server boundary, so that the lifecycle is tested as users experience it.
50. As a maintainer, I want no fixed client-registration limit, so that enrollment policy remains controlled by possession of the bootstrap token rather than an arbitrary default count.
51. As an operator, I want documentation to warn that the client registry can grow without bound, so that I can monitor and clean state according to my deployment needs.
52. As an operator, I want accurate limitations documented, so that I do not mistake message confidentiality for concealment of path, Noise framing, frame sizes, timing or endpoint metadata.

## Implementation Decisions

- Add `websocket-noise` as a distinct transport selection. Existing `websocket`, `noise`, `tls` and `tcp` selections retain their existing configuration and runtime behavior.
- Reuse the existing WebSocket configuration for TLS selection and path construction/validation. The path remains routing metadata, not an authentication secret.
- Require builds that expose `websocket-noise` to include both Noise support and one supported WebSocket TLS backend. A complete feature matrix is not required, but unsupported feature combinations must fail clearly at compile time or startup.
- Refactor the current Noise stream handling into a reusable layer over an arbitrary asynchronous byte stream, then compose it over the established WebSocket tunnel. Keep the existing TCP Noise transport behavior compatible.
- Do not add a runtime boolean to the existing WebSocket transport. Client and server dispatch through a dedicated `WebsocketNoiseTransport`-equivalent abstraction so plain WebSocket can never be selected accidentally after a Noise failure.
- Perform the WebSocket Upgrade first and begin Noise immediately afterward. Before Noise completion, accept only WebSocket Binary messages; reject Text or other application messages and do not parse any rathole bincode value.
- Use `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s` only when the client has no server pin. Use `Noise_IK_25519_ChaChaPoly_BLAKE2s` whenever a valid server pin exists.
- Derive the 32-byte XXpsk3 PSK as SHA-256 over a fixed versioned domain-separation label followed by the UTF-8 bytes of `default_token`. The derivation is deterministic across endpoints and never transmits the token or derived PSK.
- Require `default_token` under the active client or server block. Validate its UTF-8 byte length as at least 32. Documentation must require generation from a cryptographically secure random source; implementation must not claim to prove randomness through heuristic entropy scoring.
- Resolve each service token using existing inheritance rules, then require every resolved value to equal `default_token` for `websocket-noise`. Reject the entire configuration before listening or connecting if any value differs.
- Preserve the existing service-level Hello/Auth and protocol version after Noise. The new layer changes transport confidentiality and peer identity, not the application protocol contract.
- Give every client process one persistent X25519 identity shared by that process's control and data connections. Give every server process one persistent X25519 identity and a registry of authorized client public keys.
- Let the first standard Noise handshake message select XXpsk3 pairing or IK without a product name, custom WebSocket subprotocol, custom header or plaintext service selector. Invalid or ambiguous handshake shapes close the connection; the server must not try a list of service tokens or fall back to plain WSS.
- During XXpsk3, automatically accept a client only after PSK authentication succeeds. Register the learned client public key with a stable fingerprint and an optional human-readable alias that is never used for authorization.
- Make pairing idempotent for the same client public key. A retry after an interrupted commit may reuse the existing identical registry entry, but must not replace a different key or bypass PSK authentication.
- Commit first pairing in this order: server atomically persists the client registration; server sends an encrypted readiness acknowledgement; client atomically persists the server pin; client sends an encrypted commit confirmation; server sends an encrypted completion acknowledgement. Neither endpoint exposes the byte stream to Hello/Auth until the final acknowledgement succeeds.
- Serialize first pairing inside one client process. Concurrent service connections wait for the same pairing result; after the pin is committed, waiting and future connections use IK.
- During IK, authenticate the pinned server key and obtain the initiating client static key from the encrypted handshake. The server must confirm that key is present in the registry before exposing the application stream.
- Never automatically retry XXpsk3 after an IK error. Re-pairing requires the operator to remove the client server-pin state explicitly.
- Keep automatic registration open to any new client that possesses the valid strong bootstrap token. Do not impose a default maximum client count. Document that the registry may grow without bound and requires operator monitoring and cleanup.
- Use a versioned, human-readable TOML state model with separate logical artifacts for server identity, server client registry, client identity and client server pin. Encode keys safely for text storage and include fingerprints for operator comparison.
- Use stable operator-facing state filenames: `server-identity.toml`, `server-clients.toml`, `client-identity.toml` and `client-server-pin.toml`. These names form part of the documented manual maintenance contract.
- Store private keys without additional at-rest encryption. On Unix, require the state directory to be owned by the runtime user with mode `0700` and every state file containing identity or registry data to use mode `0600`; unsafe ownership or permissions fail startup.
- Acquire an exclusive lock for the state directory before reading or modifying trust state. A second process using the same directory fails rather than sharing identities concurrently.
- Create new files with exclusive creation and persist updates through a temporary file in the same directory, durable flush and atomic rename. Never expose partially written registry or pin state as valid.
- Treat malformed TOML, unknown state versions, invalid key encodings, inconsistent fingerprints, unsafe permissions and unwritable state as fatal. Do not silently regenerate or repair these cases.
- Treat an absent client server-pin file as an explicit request to run XXpsk3. Treat an absent client identity file as an explicit client identity rotation: generate a new identity and invalidate the old pin before re-pairing. Treat an absent server identity file as explicit server rotation: generate a new identity while retaining the registry, after which clients pinned to the old server fail until reset.
- If server identity exists but the server registry artifact is unexpectedly missing, fail closed rather than silently authorizing an empty or reconstructed registry. A completely empty first-run state directory initializes both artifacts together.
- Use `--state-dir` as the highest-precedence state location, `RATHOLE_STATE_DIR` as the second priority and the resolved configuration file's parent `ids/` directory as the native fallback. One state directory represents one logical client/server identity context and must not be reused for unrelated endpoints.
- In the Docker image, set the default state directory to `/app/ids`, pre-create it for UID/GID `1000:1000`, apply private directory permissions and declare it as persistent volume state. Documentation must recommend an explicit named or bind-mounted volume.
- Share one five-second deadline across WebSocket Upgrade plus Noise handshake and pairing acknowledgement for each connection attempt. Apply the deadline on both initiator and responder paths.
- Limit each pre-application Noise handshake or pairing message to 4 KiB. After successful handoff, retain the existing WebSocket message/frame limits and existing transport behavior.
- On invalid PSK, unregistered client, pin mismatch, malformed message, tampering, truncation or timeout, close with a standard generic WebSocket failure and no product-specific reason text. Do not send detailed authentication errors to the remote peer.
- Keep local audit logs limited to source address where available, client alias or role, a shortened cryptographic fingerprint and a generic stage such as identity load, WebSocket upgrade, Noise handshake, authorization or pairing commit. Never log token, PSK, raw private keys, full business payloads or decrypted Hello/Auth.
- Do not add `rathole` or another product identifier to WebSocket headers, subprotocols, query parameters or pre-Noise messages.
- Continue using the existing same-domain Nginx WSS topology. Nginx terminates outer TLS and forwards plain WebSocket over loopback; it never terminates or possesses the endpoint Noise keys.
- Apply transport configuration changes through the existing instance restart behavior. Static identities do not rotate automatically when configuration reloads or time passes.

## Testing Decisions

- Tests must assert externally observable behavior and durable state transitions rather than private helper layouts. The primary seam is the existing integration harness running real rathole client and server instances from configuration and forwarding real TCP or UDP traffic.
- Extend the highest-level seam with an in-process WebSocket relay representing the TLS-termination proxy. The relay forwards Binary frames between real endpoints while capturing, tampering with or truncating selected message bodies; a real Nginx container is not required.
- Test first-run XXpsk3 pairing with empty writable client and server state directories. Assert that both identities, the server registry and the client server pin are durably created with expected versions and safe Unix permissions.
- Test a second connection using persisted state and verify that it succeeds through IK without changing the registered client or server pin.
- Test multiple services starting concurrently from one client. Assert that one client identity and one registry entry are committed and that all service connections proceed after the shared pairing result.
- Test wrong bootstrap token during first pairing. The connection must fail, no server registration or client pin may be committed, and no Hello/Auth may reach the server application decoder.
- Test a syntactically valid but incorrect pinned server public key. IK must fail and the client must not retry XXpsk3.
- Test an unauthorized paired client by deleting its server registry entry while preserving the client pin. The next IK connection must fail even though the client still possesses a valid bootstrap token.
- Test explicit re-pairing by deleting the client server-pin artifact. The existing client identity must complete XXpsk3 again and be re-registered without an automatic fallback from a failed IK attempt.
- Test server identity rotation by removing the server identity artifact. A newly generated server identity must cause old client pins to fail until the pin is explicitly reset.
- Test that a plain WebSocket client cannot connect to a `websocket-noise` server and that the server does not inspect or accept a plain rathole Hello.
- Test configuration validation for missing `default_token`, token shorter than 32 UTF-8 bytes and any service whose resolved token differs from `default_token`. Each case must fail before listening or connecting.
- Test valid TCP forwarding through `websocket-noise` using the existing TCP integration pattern.
- Test valid UDP forwarding through `websocket-noise` using the existing UDP integration pattern.
- Capture every proxy-side WebSocket Binary message body across pairing, IK and forwarded traffic. Scan both individual bodies and their concatenation; the configured token bytes, serialized Hello/Auth samples and a known forwarded payload marker must not occur in plaintext.
- Assert that the WebSocket Upgrade request does not contain a product-specific header or subprotocol introduced by this feature.
- Modify an encrypted Binary body in the relay and assert integrity failure closes the connection before corrupted plaintext is delivered.
- Truncate an encrypted body or terminate the stream mid-record and assert failure closure without application delivery.
- Send a non-Binary WebSocket message during the Noise phase and a Noise message larger than 4 KiB; both must fail within the handshake boundary.
- Test the combined five-second handshake deadline with a peer that completes WebSocket Upgrade but stalls before Noise completion.
- Test state failures for an unwritable directory, malformed state content, unknown version, unsafe Unix permissions, inconsistent key fingerprints and a second process holding the state lock. Each must fail closed without replacing state.
- Test idempotent recovery from a connection loss after server registration but before client pin confirmation. A retry with the same client key must produce one registry entry and complete pairing safely.
- Reuse existing configuration parser, WebSocket loopback handshake and TCP/UDP integration patterns. Add only the relay seam needed to observe and mutate proxy-side Binary bodies.
- Run formatting and targeted tests for configuration, state, WebSocket+Noise handshakes and real TCP/UDP forwarding, plus one complete build with the relevant default feature set. Report executed, failed and skipped test counts separately from build results.
- Do not require the old transport full regression suite, a real Nginx container chain or the complete optional-feature build matrix for acceptance of this specification.

## Out of Scope

- A guarantee that traffic is absolutely unidentifiable or indistinguishable from ordinary browser activity.
- Evasion of third-party security monitoring, targeted active probing, endpoint compromise, malware inspection or host-based audit controls.
- Browser TLS fingerprint emulation, custom ClientHello imitation, domain fronting or impersonating an unrelated application protocol.
- Random padding, packet-length shaping, traffic morphing, cover traffic, multiplexing camouflage or timing perturbation.
- Hiding destination address, public port, TLS SNI where applicable, WebSocket path, connection duration, Binary frame sizes, timing or the fact that Noise is used.
- Replacing WSS with HTTP/2 CONNECT, gRPC, QUIC, WebTransport or another carrier protocol.
- Changing the current bincode Hello/Auth/control/data protocol or its protocol version.
- Trying multiple service tokens, exposing a plaintext service selector or negotiating plain/Noise operation on one endpoint.
- Automatic fallback from IK to XXpsk3 or from `websocket-noise` to plain WebSocket.
- Requiring an independent subdomain or a mandatory public port such as 443.
- Automatic installation, certificate management, reconfiguration or reload of Nginx, DNS or firewall rules.
- A dedicated identity-management CLI, API or web interface.
- Automatic static-key rotation, expiration or unattended trust repair.
- Additional encryption of private state files at rest beyond filesystem ownership and permissions.
- A fixed maximum number of automatically registered clients or automatic pruning of old client identities.
- A full regression run for every old transport, a real Nginx container integration environment or a complete Cargo feature matrix.
- Supporting one shared state directory for multiple unrelated remote servers, tenants or independent rathole identity contexts.

## Further Notes

- Security boundary: the TLS inspection proxy and Nginx may observe standard WebSocket traffic and Noise ciphertext, but they do not receive endpoint Noise private keys and cannot recover token, Hello/Auth or forwarded payloads from message bodies.
- Bootstrap trust: possession of the strong `default_token` authorizes enrollment of a new client identity. Anyone who obtains that token can add identities until the token is changed; there is intentionally no default enrollment count limit.
- After pairing, the token remains in use by the unchanged service authentication protocol, while peer identity and session encryption are provided by Noise IK. Existing and future clients must therefore keep service-token configuration synchronized with the server.
- Client-state loss creates a new identity and a new server registry entry; the old entry remains until manually removed. Server-state loss changes the server identity and causes all existing client pins to reject it.
- Manual state maintenance is intentionally operationally simple but sharp-edged. The service must be stopped and the whole state directory backed up before editing or deleting entries.
- The public WebSocket path must remain deployment-specific and should not be presented as a universal secret value. Its visibility does not weaken Noise confidentiality, but widespread reuse can create a recognizable routing convention.
- The new transport lowers exposure of product-specific plaintext under the stated passive-monitoring model; it does not remove all traffic-analysis signals and must not be described as “undetectable.”
