<div align="center">

# cursor-byok
cursor-byok is a local implementation of Cursor's backend.
<br>
<br>
<a href="https://trendshift.io/repositories/39260?utm_source=repository-badge&amp;utm_medium=badge&amp;utm_campaign=badge-repository-39260" target="_blank" rel="noopener noreferrer"><img src="https://trendshift.io/api/badge/repositories/39260" alt="leookun/cursor-byok | Trendshift" width="250" height="55" /></a>

[User Guide](https://docs.leokun.cn) · [Download](https://github.com/leookun/cursor-byok/releases/latest) · [Report an Issue](https://github.com/leookun/cursor-byok/issues) · [中文版本说明](./README-CN.md)

[![Release](https://img.shields.io/github/v/release/leookun/cursor-byok?style=flat-square)](https://github.com/leookun/cursor-byok/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/leookun/cursor-byok/total?style=flat-square)](https://github.com/leookun/cursor-byok/releases)
[![License](https://img.shields.io/github/license/leookun/cursor-byok?style=flat-square)](./LICENSE)
[![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey?style=flat-square)](https://github.com/leookun/cursor-byok/releases/latest)



</div>

![Connect cursor-byok to a wide range of model APIs](./images/en-brand-1.png)

![cursor-byok dashboard](./images/en-home-1.png)

## About

cursor-byok is an open-source local model gateway for Cursor. It runs a service on your machine that connects Cursor to the model APIs you configure, routes model requests through your own providers, and preserves Cursor Agent capabilities such as tool calling, Skills, and MCP.

You can connect OpenAI- and Anthropic-compatible services, customize endpoints, model IDs, API keys, and request parameters, and use model channels beyond the options built into the platform.

> [!IMPORTANT]
> cursor-byok is free and open source, but the model APIs you connect may charge for usage. This is an independent project and is not affiliated with or endorsed by Cursor or its developers.

## Features

- **Bring your own model channels:** Configure your own API endpoint, credentials, and model IDs.
- **Multiple API protocols:** Use OpenAI-compatible (Responses or Chat Completions), Anthropic Messages, or the native Gemini protocol.
- **Model management:** Add, duplicate, edit, reorder, and batch-test multiple model configurations.
- **Model catalog and plugins:** Connect accounts through built-in plugin providers and sync the models each account can actually call.
- **Backup keys and concurrency:** Keep optional backup API keys per model and limit concurrency per key; backups are used when a retry follows a rejected or rate-limited key.
- **Connection benchmarks:** Measure time to first token, generation speed, and inspect raw provider responses.
- **Agent workflows:** Keep tool calling, Skills, MCP, multi-turn conversations, and background tasks available.
- **Session metrics:** Track token usage, cache hit rate, conversation turns, and estimated value.
- **Cross-platform:** Run on macOS, Windows, and Linux.

## What's New in 1.0.3

- **Per-account model catalogs:** Model sync now queries every configured account and merges the results, so paid-only models are listed and calls only go to an account that reports that model.
- **Plugin model management:** The model dialog saves changes and closes only after they succeed, and shows sync errors in place instead of silently failing.
- **Background task results:** A completion notification without a model reuses the conversation's last model, progress-only notifications no longer fail the parent run, late results are picked up by the next run, and Task cards settle to a success, error, or cancelled state.
- **Request diagnostics:** The calls page can opt in to local request metadata capture and compare the structure of two recorded calls. Bodies, keys, and full URLs are not stored.
- **Model enable and auto-disable:** Models can be enabled or disabled, with the reason shown in the list.

## Quick Start

1. Download the latest build for your platform from [GitHub Releases](https://github.com/leookun/cursor-byok/releases/latest).
2. Launch cursor-byok, open **Model Settings**, and enter the endpoint, API key, and model ID.
3. Test the model configuration. Once it passes, return to the dashboard and start the service.
4. After upgrading Cursor or configuring a model for the first time, quit Cursor completely and restart it, then start a new conversation and select the configured model.

For complete installation steps, system configuration, and Frequently Asked Questions, see the [User Guide](https://docs.leokun.cn).

## Model Management

**Before upgrading, quit the application and back up the entire data directory.** On first launch the gateway writes the model and provider document to `models.json` next to the SQLite database. It verifies the document before retiring the old model table. Primary and backup keys, headers and private URLs stay in SQLite. Back up and restore both files together; reverting to an older version requires the pre-upgrade backup. Do not put credentials in model descriptions or extra parameters.

Grok Build inference follows the client by default. Native `RunInference` requests leave tool scheduling to the client; traditional Agent runs use the local runtime. To use the server-side Multitask executor, select traditional mode in Settings, restart the client and start a new conversation.

Models may opt into shared provider connections, including the endpoint, headers, keys and per-key concurrency. Usage estimates use current reference prices (models.dev, then LiteLLM, with optional custom fallback), not actual invoices. Only explicitly configured loopback gateways are queried for quotas. CPAMC requires embedded quota metadata. Gzip compression applies to new detail records when beneficial; restoring from the statistics trash restores summaries, not deleted payloads.

Model configurations support OpenAI-compatible (Responses or Chat Completions), Anthropic Messages, and the native Gemini protocol. Each model channel can independently define its context window, maximum output tokens, reasoning effort, custom headers, and additional request parameters. Models can also carry optional backup API keys, a per-key concurrency limit, and an enable/auto-disable state.

![cursor-byok model settings](./images/en-model-1.png)

## How It Works

```text
Cursor client
    │
    │ Agent requests and tool results
    ▼
cursor-byok local service
    │
    │ OpenAI- / Anthropic-compatible requests
    ▼
Your model API
```

cursor-byok handles protocol adaptation, model request forwarding, tool-call coordination, and conversation state on your machine. API keys and application settings are stored locally; requests are still sent to the model provider you configure.

## Why This Project

Many Agent products bundle their tool capabilities with a fixed set of models, subscriptions, and billing options, leaving users limited to the channels offered by the platform.

cursor-byok is built to return model choice to the user. Developers can make full use of the APIs and credits they already have, choose the models and providers that fit their needs, and self-host related services when required.

## Roadmap

The project will continue to improve model compatibility, Agent tooling, local runtime stability, and the self-hosting experience while exploring support for more IDE, chat, and Agent workflows.

See the [release roadmap](https://github.com/leookun/cursor-byok/discussions/32) for plans and progress.

## Community and Support

- [User Guide](https://docs.leokun.cn)
- [GitHub Issues](https://github.com/leookun/cursor-byok/issues)
- [Telegram community](https://t.me/cursor_byok)
- QQ groups: `1087822011`



## Development and Contributing

Issues and pull requests are welcome. See the [Contributing Guide](./CONTRIBUTING_EN.md) for prerequisites, build commands, project structure, and contribution guidelines.


## License

This project is open source under the [MIT License](./LICENSE).


