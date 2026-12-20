# King Orch 👑

**King Orch** is a local-first studio for private, restriction-free communication with Large Language Models (LLMs) through a multi-agent system. It ships as a desktop application (Windows) and as an Android port that shares the same Rust core.

## 🌟 Core Philosophy

- **Local-first:** Run your `.gguf` models on your own hardware. The application uses a local `llama-server.exe` process and does not require an external LLM provider.
- **Explicit control:** No API keys are required for local inference, and the user controls the model, context, and agent workflow.
- **File-native agents:** Agents and workflows are ordinary `.md` and YAML files that can be inspected, edited, versioned, and shared.

## 📱 Platforms

- **Desktop (Windows):** Tauri 2 application. Local GGUF inference runs in a separate `llama-server.exe` process; the cloud LLM gateway runs as a detached `cloud-routers-gateway.exe`.
- **Android:** the same Rust core is compiled as `staticlib` / `cdylib` / `rlib` (`king_orch_lib`). The cloud LLM gateway runs **in-process** (an axum server inside a tokio task), so the phone talks to cloud models without a separate gateway binary. Local GGUF inference stays desktop-only.
- **Profile transfer PC ↔ Android:** a one-time LAN handoff over a QR code. The payload is encrypted with an Argon2id-derived key and ChaCha20Poly1305; only portable settings travel (providers with keys, combos, relays, theme, translator), while machine-specific paths, local models, and window state stay on the source device. On Windows the app checks for an inbound firewall rule before showing the QR, so a dead QR is never displayed.

## 📖 Why was this project created?

King Orch started as an environment for building and testing an AI psychotherapist agent with user-defined rules and logic. It evolved into a universal local studio for storing, composing, and running multi-agent workflows.

## ⚙️ Features

- **Multi-agent orchestration:** Agents and workflows can delegate work to other agents and tools.
- **Shared session state:** The session `messages[]` array is the source of truth, while agent results are stored as messages with their namespace and author.
- **Tool integration:** Built-in tools and MCP integrations can support web search, file operations, local RAG, coding tools, and external services.
- **YAML workflow graph:** Routing, branching, conditions, and node sequencing are defined in visual YAML graphs.
- **Local model management:** The llama-engine plugin manages local GGUF models, model metadata, backend installation, and model selection.
- **Signal bus:** Agents emit structured signals through the `emit_signal` tool under a per-agent JSON-schema contract (SSOT: `agents/<team>/signals/root.schema.json`). The contract is compiled to GBNF, so the model physically cannot emit an off-contract key or value; free-form reasoning lives in a separate think block.
- **Context compaction:** Long conversations are compacted in stages — old messages are truncated head/tail, accumulated thoughts are summarized into theses, and overflow / server / timeout failures are classified before retrying.
- **Model triage:** A battery of 19 probes (9 structural, the rest quality/advisory) checks known failure classes of small models — parroting, think-budget burn, yes-bias, restart-instead-of-continue, repetition loops, JSON reliability, instruction following, and more — and produces a verdict plus a weighted score.
- **Coding bench:** Built-in suites (HumanEvalPack, EvalPlus, refactor, custom TypeScript, MCQ, QuixBugs) are fetched into `tasks_for_test_llm/` and run against local models with per-suite reports.

## Agent Modes

The current architecture has two entry-point modes and structural agent roles. The legacy `primary`, `router`, and `worker` frontmatter modes are not separate execution modes.

### Workflow mode

A YAML workflow is the entry point. The workflow engine executes graph nodes such as LLM workers, fact extractors, switches, conditions, and sub-workflows. Routing is controlled by the graph rather than by instructions hidden in an agent prompt.

### Direct Markdown agent mode

When no YAML workflow matches the selected ID, King Orch runs the matching Markdown agent through the legacy orchestrator. The `.md` file contains the agent's business and communication logic, while the orchestrator handles the execution loop. Which workflows and agents appear in the chat dropdown is chosen by the user (Settings → "Agents in chat"), not by the agent files.

### Agent roles

- **Backend agents** perform specialist work inside a workflow and may be followed by outgoing graph edges.
- **Frontend agents** produce user-facing output and terminate the workflow run. The next run starts from the updated session state after the user replies.
- **Built-in workers and routers** are workflow nodes implemented by the graph engine, not obsolete frontmatter mode flags.

## 🧩 Advantages of YAML Workflow Architecture

1. **Visual process control:** The graph makes the execution path, branching conditions, agent sequence, and terminal nodes easy to inspect, control, and change visually.
2. **Logic outside prompts:** Routing and orchestration live in YAML and the workflow engine, so local LLM prompts stay focused on agent business logic instead of repeatedly reasoning about control flow.

## 🏗 Architecture overview

- **Frontend:** Controllers coordinate behavior, services encapsulate Tauri IPC, UI components render DOM, and the Store holds shared application state.
- **Backend:** The API layer exposes Tauri commands, the domain layer owns orchestration and business rules, and the infrastructure layer owns sessions, configuration, MCP, networking, and LLM integration.
- **Workflow separation:** YAML files define routing and graph execution; Markdown files define agent business logic and presentation rules.
- **Session model:** `messages[]` in the session JSON file is the single source of truth for conversation history and agent results.
- **Local inference:** On desktop the application starts a separate `llama-server.exe` process and communicates with it over localhost HTTP. The LLM engine is not linked into the application binary.
- **Cloud gateway:** The OpenAI-compatible gateway is a detached `cloud-routers-gateway.exe` on desktop and an in-process axum server on Android. Both expose the same endpoint shape, so the cloud branch of the orchestrator is shared across platforms.

## 🚀 Getting Started

1. Download a compatible `.gguf` model, such as a Llama, Gemma, or ChatML-based model.
2. Open King Orch and add the model through the local models panel.
3. Select the model, then pick the agents to show via the ⚙ button next to the agent dropdown (or Settings → "Agents in chat").
4. Start chatting.

For agent creation and workflow authoring, see [`docs/AGENT_CREATION_GUIDE.md`](docs/AGENT_CREATION_GUIDE.md).

## 🛠 Building from source

Prerequisites: Node.js + npm, a Rust toolchain, Visual Studio with the C++ workload, and the shared `rust-build-toolkit` (expected at `../cross-app-plugins/rust-build-toolkit/cli.cjs`, or point `BUILD_TOOLKIT` at its `cli.cjs`). All desktop builds go through the `.bat` wrappers, which initialize MSVC and reset profile environment overrides.

| Script | What it does |
|---|---|
| `build.bat` | Bumps the version, builds the release app, copies the VC++ redistributables, and launches the fresh build |
| `test.bat` | Runs the test suite through the toolkit |
| `generate_installer.bat` | Builds the NSIS installer (portable zip if NSIS is missing) and signs it when a signing key is configured |
| `release.bat` | Full release: build, sign, `gh release create`, `latest.json`, version commit and push |

Android builds use the canonical script, which sets `GATEWAY_HOST_VERSION` before invoking Tauri and then verifies the gateway version embedded in the built `.so`:

```bash
node scripts/android-build.cjs --apk true --aab false --target aarch64
```

The APK contains only the last built ABI, so an arm64 build must be the last one for a physical phone. The host version is read from `src-tauri/tauri.conf.json`; the toolkit bumps it during desktop builds.

