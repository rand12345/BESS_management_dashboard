# LLM providers and report narratives

Startup asks `NarratorFactory` to build the configured `Narrator`. The plant report handler
builds statistics first and asks for a narrative when the request sets the narrative flag. It returns
those statistics if the narrator is unavailable, the request fails or cost coverage is
insufficient for the cost prompt. [Factory](../../backend/src/adapters/registry.rs),
[narrator port](../../backend/src/ports/mod.rs), [report handler](../../backend/src/adapters/rest_api.rs).

`report_prompt` formats site statistics and alert counts. The cost prompt uses the
coverage and derived values in `CostReport`. The adapters translate the prompt to Ollama
generate, OpenAI-compatible chat completions or Anthropic Messages. `narrative_http`
centralizes timeouts, redirects, parsing and error strings that omit upstream response
bodies. [Cost prompt](../../backend/src/domain/cost_prompt.rs), [Ollama](../../backend/src/adapters/ollama.rs),
[OpenAI-compatible](../../backend/src/adapters/openai_compatible.rs),
[Anthropic](../../backend/src/adapters/anthropic.rs), [HTTP helper](../../backend/src/adapters/narrative_http.rs).

Provider unit tests exercise request and response formats. REST tests cover prompt construction
and failed narration, and the configuration tests cover the serialized settings.
[Report tests](../../backend/src/adapters/rest_api.rs),
[configuration coverage](../../backend/src/adapters/configuration_docs.rs).
See the [LLM provider guide](../plugins/llm-provider.md) for setup and extension.
