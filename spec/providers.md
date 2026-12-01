# AI providers

> Protocol version 1. Status: draft.

The core of prom has no AI client in it. It reads, checks, runs and tests `.prom` files, and decides what each question sends to the AI (core spec §7). Getting an answer from a model is the job of a **provider**: a separate package you install only if you need it.

## Installing

A provider is an executable named `prom-provider-<name>`. prom looks for it in:

1. the folders listed in the `PROM_PROVIDERS` environment variable,
2. the folder that holds the `prom` executable,
3. the folders on `PATH`.

The providers maintained with prom live in [`providers/`](../providers/):

| Name | Asks Claude through | Needs |
|---|---|---|
| `anthropic` | the Anthropic Messages API | `ANTHROPIC_API_KEY` (or the variable named by `api_key`) |
| `claude-code` | Claude Code, the `claude` command | Claude Code installed and signed in. Suited to learning and to running flows on your own machine. A service that answers other people should use an API key. |

```sh
cargo install --path providers/anthropic
cargo install --path providers/claude-code
```

## Choosing a provider

Each model in `prom.toml` names its provider:

```toml
[models.default]
provider = "claude-code"
model = "claude-opus-5-5"
```

Without `prom.toml`, or for a model without `provider`, the provider is `auto`: the first of `anthropic`, `claude-code` that is installed and ready. prom prints which one it picked.

`prom check` and `prom test --offline` never need a provider. `prom test` without `--offline` uses one only if the default model's provider can answer, and skips questions that are not pretended otherwise.

## The protocol

prom runs the provider once per question:

- `prom-provider-<name> ready` exits with status 0 if the provider can answer now (for example, its key is set). prom calls it only to resolve `auto`.
- `prom-provider-<name> ask` reads one request as JSON on stdin and writes one response as JSON on stdout, then exits.

### Request

```json
{
  "protocol": 1,
  "step": "reply.kind",
  "model": "claude-opus-5-5",
  "options": {"api_key_env": "ANTHROPIC_API_KEY"},
  "system": ["<instructions>", "Question:\n<prompt>", "Document `faq`:\n<text>"],
  "input": "message:\n\"Is size M in stock?\"",
  "schema": {"type": "object", "properties": {"answer": {"type": "string", "enum": ["question", "complaint", "spam", "other"]}}, "required": ["answer"], "additionalProperties": false},
  "retry": {"answer": "zebra", "problem": "`zebra` is not one of: question, complaint, spam, other"}
}
```

- `system` is the fixed part of the question, in order. It is the same on every run of the same question, so a provider can cache it.
- `input` holds the values named with `about`. It is the only part that changes between runs.
- `schema` is the JSON Schema of the reply: an object whose `answer` field has the shape the question expects. Every object in it is closed, and every field is required (optional fields allow `null`). A record type that holds itself is written once under `$defs`, at the root of `schema`, and referred to with `$ref`; `prom check` does not let the answer of an `ask` hold one (E0258), so a provider never receives such a schema today.
- `options` holds settings from the model's entry in `prom.toml`. `api_key_env` names the environment variable with the key; the value of a key never passes through prom.
- `retry` is present only when the previous answer had the wrong shape. It holds that answer and what was wrong with it.

### Response

One of:

```json
{"answer": "question", "usage": {"input_tokens": 1230, "output_tokens": 52, "cache_read_tokens": 601}}
{"invalid": "not valid JSON: ...", "usage": {...}}
{"error": "set ANTHROPIC_API_KEY to your Anthropic API key"}
```

- `answer` is the value of the reply's `answer` field. prom checks it against the schema and asks again (with `retry`) if it does not fit, at most 3 times in all.
- `invalid` means the model replied but the reply could not be read. prom treats it like a wrong shape.
- `error` stops the run with that message. Network retries, rate limits and similar belong inside the provider.
- `usage` is optional and is shown in the run trace.
