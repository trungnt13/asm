# Diagnostic rollout traces

SEN does not record or replay diagnostic rollout trace bundles. The Rust
facade remains for upstream callers, and the `[rollout_trace]` configuration
still parses. `CODEX_ROLLOUT_TRACE_ROOT` has no effect. The former
`codex debug trace-reduce` command reports that trace reduction is unsupported.

This does not change canonical session rollouts, history, or resume.
