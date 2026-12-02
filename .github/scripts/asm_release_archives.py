MACOS_ARM64 = "aarch64-apple-darwin"
LINUX_MUSL = "x86_64-unknown-linux-musl"
LINUX_MUSL_V3 = f"{LINUX_MUSL}-v3"
RELEASE_TARGETS = (MACOS_ARM64, LINUX_MUSL, LINUX_MUSL_V3)

PACKAGE_PREFIXES = {
    "codex": "asm-package",
    "codex-app-server": "asm-app-server-package",
}
SINGLE_BINARIES = {
    "asm": ("codex", "bin/codex"),
    "asm-app-server": ("codex-app-server", "codex-app-server"),
    "asm-code-mode-host": ("codex-code-mode-host", "codex-code-mode-host"),
    "asm-exec-server": ("codex-exec-server", "codex-exec-server"),
}


def archive_names(target: str) -> tuple[str, ...]:
    return tuple(
        f"{prefix}-{target}.tar.gz"
        for prefix in (*PACKAGE_PREFIXES.values(), *SINGLE_BINARIES)
    )
