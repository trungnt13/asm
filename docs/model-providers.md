# Model Providers and Model Resolution in ASM

ASM is designed so you can run extra model providers and native runtimes alongside the core OpenAI provider without duplicating endpoint configuration, model metadata, or picker definitions.

To keep those concerns decoupled, ASM separates model setup into **three configuration concerns** and **one derived view**:

| User question | Ownership |
| :--- | :--- |
| Where do requests go, and how do I authenticate? | **Provider** (`[model_providers.<id>]`, or a `NativeRuntime` prefix). Multiple models can share one connection. |
| What can this model do? | **Catalog** (`ModelInfo`). Owns capabilities, context limits, reasoning levels, tool mode, and prompt metadata. |
| What name can I select, and which provider should handle it? | **Route** (`[external_models."<canonical-slug>"]`, optional). Binds a canonical model ID to a provider ID and can assign a unique alias. |
| Should I see it in the picker? | **Derived view** (`ModelPreset`), with an optional `[model_picker_visibility]` preference. Hiding a model does not disable explicit selection or resume; showing it does not grant access ([porting-from-codex.md](porting-from-codex.md#catalog-bound-model-providers)). |

## Why routes stay separate from metadata

Keeping `[external_models]` routing-only prevents duplicating endpoint or capability facts. If a `lab` provider is already configured and its catalog describes `lab-model-v2`, adding a shorthand selector requires only one route entry:

```toml
[model_providers.lab]
name = "Lab Gateway"
base_url = "https://lab.example.com/v1"
model_catalog_url = "https://lab.example.com/models"
env_key = "LAB_API_KEY"
wire_api = "responses"

[external_models."lab-model-v2"]
model_provider = "lab"
alias = "lab/fast"
```

Adding `lab/fast` does not duplicate endpoint config, copy context-window metadata, or create a separate catalog row. Conversely, updating a model's metadata in the catalog cannot silently redirect existing threads to another provider.

## Example `config.toml` (base case, extensions, and rejected edge cases)

```toml
# =============================================================================
# 1. BASE CASE (OpenAI + shipped Fireworks / Gemini / Claude / Cursor)
# =============================================================================
# Nothing below is required for defaults.
# - OpenAI models work via ChatGPT login or OPENAI_API_KEY.
# - Fireworks (deepseek-v4.1-flash, glm-5.3) works by setting FIREWORKS_API_KEY.
# - Gemini (gemini-4-neon) works by setting GEMINI_API_KEY.
# - Claude Code / Cursor Agent native models work when their CLIs are installed.
#
# Selecting an alias here normalizes to the canonical slug at startup:
model = "gpt-6.2-sol"          # or e.g. "fireworks/glm-5.3", "claude/opus-5.5"

# Optional: hide bundled external_models.json entries from picker discovery
# while keeping their routing and aliases active when selected explicitly.
# load_external_models_json = false

# Optional (note: global — see "Using extra providers alongside OpenAI" below):
# Replaces the startup catalog with a local JSON file (supplemented by
# external_models.json when load_external_models_json = true).
# model_catalog_json = "custom-models.json"


# =============================================================================
# 2. PROVIDERS (transport, auth, optional remote catalog)
# =============================================================================

# Built-in `openai`: identity, base_url, and auth are NOT replaceable here.
# Only `model_catalog_url` (allowed ChatGPT hosts only) and
# `standalone_web_search_provider` are honored.
# [model_providers.openai]
# model_catalog_url = "https://chatgpt.com/backend-api/codex/models"

# Shipped third-party override (`fireworks`): replaces the built-in definition
# in FULL (include base_url, env_key, wire_api, etc.).
[model_providers.fireworks]
name = "Fireworks (Corp Proxy)"
base_url = "https://proxy.example.com/fireworks/v1"
env_key = "CORP_FIREWORKS_KEY"
wire_api = "responses"

# Shipped third-party override (`gemini`): replaces in full, MUST retain
# wire_api = "gemini_interactions" and an `x-goog-api-key` env header.
[model_providers.gemini]
name = "Gemini (Custom Endpoint)"
base_url = "https://gemini-proxy.example.com/v1beta"
wire_api = "gemini_interactions"
env_http_headers = { "x-goog-api-key" = "GEMINI_API_KEY" }

# Custom third-party provider with its own remote `/models` catalog.
[model_providers.lab]
name = "Lab Gateway"
base_url = "https://lab.example.com/v1"
model_catalog_url = "https://lab.example.com/models"
env_key = "LAB_API_KEY"
wire_api = "responses"         # or "chat_completions"

# Another custom provider (e.g. corporate router for rebinding a Fireworks model).
[model_providers.corp]
name = "Corp Router"
base_url = "https://router.example.com/v1"
env_key = "CORP_API_KEY"
wire_api = "responses"


# =============================================================================
# 3. ROUTES & ALIASES (user config / user profiles only — never project config)
#    Keys are ALWAYS canonical slugs. Only `model_provider` and `alias` exist.
# =============================================================================

# 3a. Bind a custom model to `lab` and give it a short alias.
#     Works alongside OpenAI (`-m lab/fast` routes to `lab` with canonical
#     `lab-model-v2`; OpenAI stays the default provider for everything else).
[external_models."lab-model-v2"]
model_provider = "lab"
alias = "lab/fast"

# 3b. Add or override an alias on a bundled model WITHOUT changing its provider
#     (omitted `model_provider` inherits `gemini`).
[external_models."gemini-4-neon"]
alias = "gemini/4-neon"

# 3c. Rebind a bundled non-Gemini model to another provider
#     (omitted `alias` inherits `fireworks/glm-5.3`; existing threads saved
#     under `fireworks` are rejected on resume/turn rather than sent to `corp`,
#     and can recover via a same-provider fork to another model).
[external_models."accounts/fireworks/models/glm-5p3"]
model_provider = "corp"

# 3d. Override alias on a native runtime model (no `model_provider` allowed).
[external_models."claude-code/opus-5-5"]
alias = "opus"


# =============================================================================
# 4. PICKER VISIBILITY (derived view preference — ALWAYS keyed by canonical slug)
# =============================================================================
[model_picker_visibility]
"gemini-4-neon" = false                     # hide from picker; `-m gemini/4-neon` still works
"cursor-agent/claude-haiku-5-5" = true      # unhide a bundled hidden entry


# =============================================================================
# 5. REJECTED / INVALID EDGE CASES (all produce config or startup errors)
# =============================================================================

# INVALID — bundled Gemini models cannot be rebound away from `gemini`:
# [external_models."gemini-4-neon"]
# model_provider = "gemini-alt"

# INVALID — no external_models entry may bind to a non-`gemini` provider with
# wire_api = "gemini_interactions":
# [model_providers.gemini-alt]
# name = "Alt Gemini"
# base_url = "https://alt.example.com/v1beta"
# wire_api = "gemini_interactions"
# env_http_headers = { "x-goog-api-key" = "GEMINI_API_KEY" }
# [external_models."custom-gemini"]
# model_provider = "gemini-alt"

# INVALID — native runtime models cannot bind an HTTP `model_provider`:
# [external_models."claude-code/opus-5-5"]
# model_provider = "lab"

# INVALID — non-native external_models entry without `model_provider` (if not bundled):
# [external_models."unknown-model"]
# alias = "u/m"

# INVALID — alias colliding with any bundled ID, another alias, model_catalog_json ID,
# or active catalog model ID:
# [external_models."lab-model-v2"]
# model_provider = "lab"
# alias = "gpt-6.2-sol"
```

## Layer details and exact rules

### 1. Provider (`[model_providers.<id>]` or `NativeRuntime`)

Defines transport and authentication: `base_url`, `wire_api` (`responses`, `chat_completions`, or `gemini_interactions` in [lib.rs](../codex-rs/model-provider-info/src/lib.rs)), auth/headers, and optional `model_catalog_url`.

- **Built-in provider override rules:**
  - `openai` is **not** fully replaceable: its built-in identity, inference routing, and authentication are retained, and `[model_providers.openai]` only accepts an allowed ChatGPT-host `model_catalog_url` and `standalone_web_search_provider` ([lib.rs](../codex-rs/model-provider-info/src/lib.rs)).
  - Shipped third-party defaults (`fireworks`, `gemini`) are inserted only if not already configured, so a user-defined table for those IDs replaces the shipped definition in full ([config/mod.rs](../codex-rs/core/src/config/mod.rs)).
- **Native runtimes** (`claude-code/…`, `cursor-agent/…`) are identified from the canonical slug prefix (`NativeRuntime::for_model`) and cannot specify an HTTP `model_provider` ([external_models.rs](../codex-rs/models-manager/src/external_models.rs)).

### 2. Catalog (`ModelInfo`, selected by provider configuration)

Defines model capabilities and metadata (`slug`, `display_name`, `description`, `context_window`, `supported_reasoning_levels`, `tool_mode`, `input_modalities`, `visibility`, `priority`, `model_messages`).

Catalog selection in [provider.rs](../codex-rs/model-provider/src/provider.rs) follows a branch order rather than a remote-first merge:

1. **Unsupported/retired provider:** empty static catalog.
2. **Explicit local catalog (`model_catalog_json`):** `StaticModelsManager` (checked *before* constructing any remote endpoint manager). When `load_external_models_json = true`, bundled external entries supplement it without overriding exact-slug entries already in the file.
3. **`wire_api = "gemini_interactions"`:** `StaticModelsManager::for_bundled_provider("gemini")` (bundled Gemini entries).
4. **Remote-capable manager (`OpenAiModelsManager`):** uses `model_catalog_url` (`with_provider_catalog()`) when configured, or OpenAI `/models` discovery/cache with bundled `models.json` (plus `external_models.json` when `load_external_models_json = true`) as fallback.

If a selected model is missing from the chosen catalog, ASM synthesizes fallback metadata; fallback metadata only supplies default capabilities and is not evidence that the provider serves that model.

### 3. Route (`[external_models."<canonical-slug>"]`, user layers only)

Overlays `model_provider` and `alias` onto bundled routes (`BUNDLED_ROUTES` from [external_models.json](../codex-rs/models-manager/external_models.json)) without creating catalog rows or patching metadata ([external_models.rs](../codex-rs/models-manager/src/external_models.rs)).

- **Identity vs. selector:** A `slug` identifies a catalog row; the route references a connection by **provider ID**. For a saved HTTP conversation, the durable identity is **(canonical model, provider ID)**. An `alias` is only an input selector for that identity ([session/mod.rs](../codex-rs/core/src/session/mod.rs)).
- **Outgoing wire model:** The canonical slug is usually sent as the API `model`, but provider wire logic may translate it—for example, Fireworks translates `accounts/fireworks/models/deepseek-v4p1-flash-1017` with `service_tier = "ultrafast"` to `accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast` without changing the saved canonical slug ([fireworks.rs](../codex-rs/core/src/client/fireworks.rs)).
- **Gemini restriction:** Bundled Gemini models cannot be rebound away from `gemini`, and no `[external_models]` entry may bind to a non-`gemini` provider with `wire_api = "gemini_interactions"` ([external_models.rs](../codex-rs/models-manager/src/external_models.rs), [config/mod.rs](../codex-rs/core/src/config/mod.rs)).
- **Resolution invariants:** Aliases normalize before validation and requests; ambiguous aliases (colliding with another alias, bundled ID, `model_catalog_json` ID, or active catalog ID) fail; rebinding or repurposing a saved model ID as an alias must never silently redirect existing history.
- **Subagent routing from catalog-bound parents:** When a parent thread runs on a catalog-bound third-party provider (such as `gemini` or `fireworks`), user-spawned children resolve explicit models through one shared route check: native runtimes select their runtime, explicitly bound models select their bound provider, and unbound models route back to the user's configured non-bound base HTTP provider (default `openai`, honoring `requirements.toml`, user profiles, and `config.toml`). The destination catalog must contain the selected model, and inheritance alone never switches providers. If the configured base provider is itself catalog-bound or unavailable, unbound child models are rejected before startup ([external_model_provider.rs](../codex-rs/core/src/config/external_model_provider.rs), [child_config.rs](../codex-rs/core/src/agent/child_config.rs)).

### 4. Derived Picker & UI View (`ModelPreset`, `[model_picker_visibility]`)

- **`model/list` (`app-server`):** Filters the active catalog by provider scope, policy, and credential presence ([model_catalog.rs](../codex-rs/app-server/src/model_catalog.rs)), applies `[model_picker_visibility]` overrides by exact canonical slug, and emits `ModelPreset` (`model` = canonical slug, `display_name`, `description`, `show_in_picker`, `is_default`).
- **TUI & `spawn_agent`:** TUI labels models by `display_name` and prefixes picker descriptions with the alias when present (`"{alias} — {description}"` in [model_popups.rs](../codex-rs/tui/src/chatwidget/model_popups.rs)); `spawn_agent` filters its `<model_catalog>` and resolves context windows through the same subagent route check, using the base provider's loaded or bundled catalog for models routed there, without performing discovery ([model_catalog.rs](../codex-rs/core/src/agent/model_catalog.rs), [turn_context.rs](../codex-rs/core/src/session/turn_context.rs), [spec_plan.rs](../codex-rs/core/src/tools/spec_plan.rs)).

## Using extra providers alongside OpenAI (practical caveats)

Keep these three seams in mind when mixing custom providers with the default OpenAI provider:

1. **Global `model_catalog_json` vs. per-provider `model_catalog_url`:** Top-level `model_catalog_json` applies globally and replaces OpenAI's bundled and remote `/models` discovery unless you include OpenAI models in that file or isolate it in a `--profile`. To keep OpenAI discovery live while using an extra provider, prefer `model_catalog_url` on `[model_providers.<id>]` plus `[external_models."<slug>"]` bindings; note that `model/list` on the default `openai` provider does not aggregate other providers' `model_catalog_url` entries into the OpenAI picker, though bound models remain directly selectable (e.g. `-m lab/fast`) and appear when targeting that provider.
2. **Per-provider override asymmetry:** `[model_providers.openai]` keeps built-in auth/routing, `[model_providers.fireworks]` replaces the shipped definition in full and allows rebinding, and `[model_providers.gemini]` replaces the shipped definition in full while requiring `gemini_interactions` + `x-goog-api-key` and disallowing rebinds to other provider IDs.
3. **Canonical keys vs. alias selectors:** Aliases are accepted anywhere you *select* a model (`model`, `-m`, `/model`, RPC, `spawn_agent`), while config tables (`[external_models."<slug>"]` and `[model_picker_visibility]`) are always keyed by exact canonical slug.

## Implementation Reference

```mermaid
flowchart TD
    V["Derived View: ModelPreset &amp; UI<br/>model/list + [model_picker_visibility] + TUI/spawn_agent alias display"]
    R["Route: [external_models.'&lt;canonical-slug&gt;']<br/>slug -&gt; optional provider ID + optional alias"]
    C["Catalog: ModelInfo (keyed by slug)<br/>model_catalog_json | Gemini bundled | remote /models + bundled fallback"]
    P["Provider / Runtime<br/>[model_providers.&lt;id&gt;] (responses | chat_completions | gemini_interactions)<br/>or NativeRuntime (claude-code/..., cursor-agent/...)"]

    V -->|"projects &amp; filters by slug"| C
    V -->|"reads alias &amp; provider binding"| R
    R -->|"normalizes alias -&gt; slug;<br/>binds slug -&gt; provider ID"| P
    C -->|"selected by provider config"| P
```

| Identifier | Where it lives | Accepted as input? | Durable identity / wire behavior |
| :--- | :--- | :--- | :--- |
| **`alias`** (e.g. `fireworks/glm-5.3`, `claude/opus-5.5`) | `[external_models]` / `external_models.json` | Yes (CLI `-m`, `/model`, RPC, `spawn_agent`) | Selector only — normalized to canonical `slug` before validation and requests ([external_model_provider.rs](../codex-rs/core/src/config/external_model_provider.rs)) |
| **Canonical `slug`** (e.g. `accounts/fireworks/models/glm-5p3`, `gpt-6-luna`) | `ModelInfo.slug`, `ModelPreset.model` | Yes | Persisted in `SessionMeta` / `TurnContext` and used as `[model_picker_visibility]` key; usually sent on the wire, unless translated by provider wire logic (e.g. Fireworks `ultrafast`) |
| **`display_name`** (e.g. `GLM 5.3`, `GPT-6-Luna`) | `ModelInfo.display_name` | No | UI/picker/status-line display label only |
| **`model_provider`** (e.g. `openai`, `fireworks`, `gemini`, `lab`) | `[model_providers.<id>]`, optional binding in `[external_models]` | Yes (default or override; overridden by bound route) | Persisted in `SessionMeta.model_provider`; together with canonical `slug`, defines the saved HTTP conversation identity |
