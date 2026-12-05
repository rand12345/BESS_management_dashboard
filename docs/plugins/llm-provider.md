# Report narrative providers

Report narration is opt-in at both ends. Enable a provider in `[narrative]` and request the report
with `?narrative=true`. The REST adapter builds a prompt from the report aggregates and configured
metadata. With a remote provider this content leaves the dashboard. Missing providers, unusable
responses and timeouts leave the report statistics available with a null JSON `narrative`. CSV
includes a narrative section only when one was generated. Cost data with inadequate coverage
suppresses narration. [Report handler and prompt](../../backend/src/adapters/rest_api.rs), [cost
prompt](../../backend/src/domain/cost_prompt.rs).

| Provider | Request and result |
| --- | --- |
| `ollama` | POST `/api/generate`. Uses the native prompt field, disables thinking and streaming and sets `options.num_predict`. Reads the response text from `response`. Accepts an optional bearer credential. |
| `openai_compatible` | POST `/v1/chat/completions`. Sends a single user message with `max_tokens` and streaming disabled. Uses a bearer key when configured and available, and selects the first nonempty `choices[].message.content`. Use a chat model that accepts `max_tokens`. The base URL may already end in `/v1`. |
| `anthropic` | POST `/v1/messages`. Sends `x-api-key`, `anthropic-version: 2023-06-01`, `max_tokens` and a user message. Joins nonempty text content blocks in order. The default base URL is `https://api.anthropic.com`. |

[Ollama adapter](../../backend/src/adapters/ollama.rs) and [Generate
API](https://docs.ollama.com/api/generate), [chat
adapter](../../backend/src/adapters/openai_compatible.rs) and [Chat
API](https://developers.openai.com/api/reference/resources/chat), [Anthropic
adapter](../../backend/src/adapters/anthropic.rs) and [Messages
API](https://platform.claude.com/docs/en/api/messages/create).

Choose any model supported by the selected service. OpenAI-compatible servers include OpenAI, LM
Studio, llama.cpp server, vLLM, OpenRouter and the Ollama compatibility endpoint. See the example
fragments and defaults in [configuration](../configuration.md). A legacy `[ollama]` block still
enables the native API by default and retains the historical 45-second, 220-token limits. The loader
warns and prefers an explicit `[narrative]` table when both exist.
[Loader](../../backend/src/adapters/toml_config.rs), [default
values](../../backend/src/ports/mod.rs).

To add a provider, implement the async `Narrator` port, decode documented response shapes, and use
sanitized errors. The shared transport bounds request time, refuses redirects and drops upstream
error bodies. Add the constructor to `NarratorFactory::ENTRIES` and an example fragment under
`config/examples/`. Test the adapter through a local mock and exercise success, empty or invalid
content, slow responses and failed HTTP responses through the report handler. Each response fixture
should cite its vendor documentation in a `PROVENANCE` comment and identify a documentation-derived
shape as distinct from a live capture. [Port](../../backend/src/ports/mod.rs),
[registry](../../backend/src/adapters/registry.rs),
[transport](../../backend/src/adapters/narrative_http.rs), [report
tests](../../backend/src/adapters/rest_api.rs).