# codex-network-proxy

ASM keeps this crate for network policy, configuration validation, and compatibility with
existing exec-server messages. It does not provide a local HTTP or SOCKS5 proxy, HTTPS
interception, or credential signing.

Starting a managed or standalone proxy returns an unsupported error. An enabled managed-network
policy cannot silently fall back to unrestricted execution. Executors can still accept a
portable route supplied by a compatible controller.
