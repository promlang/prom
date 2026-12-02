# Traces and replay

> Trace format version 1.

Every `prom run` records each question it asked: what the AI saw, what it
answered, and what it cost. The record is a **trace**, a JSON file. Replaying
a trace answers every question from the file instead of from the AI, so the
run is reproduced exactly, offline and for free. A trace can also become a
`test`, turning one real run into a regression test that never calls the AI.

## Recording

`prom run` writes one trace per run to `.prom-traces/` in the project root
(the folder with `prom.toml`, or the folder of a lone file), and prints its
path:

```
$ prom run reply.prom "Is size M in stock?"
ask kind -> question  claude-opus-5-5  120 in / 3 out  812 ms
ask response -> Yes, size M is in stock.  claude-opus-5-5  150 in / 9 out  1240 ms
trace: .prom-traces/2026-12-01T14-03-22.104Z-reply.json
Yes, size M is in stock.
```

The file name is the start time in UTC, then the flow, so names sort by
time. `--no-trace` skips the file. A run is recorded whether it finishes,
stops or fails; a run that never starts (a file with errors) is not.

`.prom-traces/` holds the values your program was given and the AI's
answers. It is in the `.gitignore` of this repository; add it to yours unless
you mean to share traces.

### What is never recorded

A trace contains what the program and its documents say and what the run was
given. It never contains API keys or the values of environment variables:
the provider `options` of a request (which only name the variable holding a
key) are left out, and nothing is read from the environment. Paths are
relative to the project root.

## The file

```json
{
  "trace": 1,
  "prom": "0.1.0",
  "file": "reply.prom",
  "module": "/reply",
  "flow": "reply",
  "inputs": {"message": "Is size M in stock?"},
  "started": "2026-12-01T14:03:22Z",
  "ended": "2026-12-01T14:03:24Z",
  "millis": 2061,
  "outcome": {"kind": "finished", "value": "Yes, size M is in stock."},
  "modules": [
    {"module": "/reply", "file": "reply.prom", "hash": "fnv1a64:2975754f9f8fd96c"}
  ],
  "steps": [
    {
      "module": "/reply",
      "flow": "reply",
      "step": "kind",
      "model": "claude-opus-5-5",
      "provider": "anthropic",
      "prompt": "Is this customer message a question, a complaint, or spam?",
      "documents": [],
      "values": [{"name": "message", "value": "Is size M in stock?"}],
      "request": {
        "system": ["<instructions>", "Question:\nIs this customer message ..."],
        "input": "message:\n\"Is size M in stock?\"",
        "schema": {"type": "object", "properties": {"answer": {"type": "string", "enum": ["question", "complaint", "spam"]}}, "required": ["answer"], "additionalProperties": false}
      },
      "answer": "question",
      "usage": {"input_tokens": 120, "output_tokens": 3, "cache_read_tokens": 0},
      "attempts": 1,
      "millis": 812,
      "source": "ai"
    }
  ],
  "totals": {"questions": 2, "input_tokens": 270, "output_tokens": 12, "cache_read_tokens": 0, "millis": 2052}
}
```

| Field | Meaning |
|---|---|
| `trace` | The format version, `1`. |
| `prom` | The version of prom that wrote the file. |
| `file`, `module`, `flow` | The file that was run (relative to the project root), its module, and the flow. |
| `inputs` | The inputs of the flow, as JSON (as `--input` takes them). |
| `started`, `ended`, `millis` | Start and end time in UTC, and the length of the run in milliseconds. |
| `outcome` | How the run ended: `{"kind": "finished", "value": ...}`, `{"kind": "stopped", "message": ...}` (a `stop with`), or `{"kind": "error", "message": ...}`. |
| `modules` | Every module of the project with a hash of its source, so a replay can tell whether the program changed. The hash (64-bit FNV-1a) only detects changes; it is not a security measure. |
| `steps` | One entry per question, in path order (core.md §6.2). Questions inside `together` are in the order they are written, not the order they were answered. A run that failed also has the question that got no answer (`error`) and, when a `together` block failed, what its other branches asked (`failed_block`); see below. |
| `totals` | The number of questions, the tokens of all of them, and the time spent asking. |
| `replay_of` | Only in the trace of a replay: the trace that was replayed. |

Each step:

| Field | Meaning |
|---|---|
| `module`, `flow`, `step` | Which question: the module, the flow, and the `ask` name. |
| `model`, `provider` | The model asked, and the provider that carried the question (`auto` resolved to the one used). |
| `prompt`, `documents`, `values` | What the question showed the AI (core.md §7): its prompt, the names of the documents given `with`, and the values, in order. |
| `request` | The request of the first attempt exactly as it went to the provider ([providers.md](providers.md)): `system`, `input` and `schema`. |
| `retries` | Only when an answer had the wrong shape and the question was asked again: the `retry` field of each later attempt, in order (`{"answer": ..., "problem": ...}`). Attempt *n* + 1 sent `request` plus `"retry": retries[n - 1]`. |
| `answer` | The answer, as JSON, after it was checked against its type. `null` for a question that got no answer. |
| `error` | Only for a question that got no answer (three answers of the wrong shape, a provider error): why. The run ended with this error. |
| `failed_block` | Only `true`, for a question asked in a branch of a `together` block that failed: one branch failed, so the block failed as a whole and this answer was never used. Such steps are in the order the branches are written, after the steps before the block. |
| `usage` | Tokens, as the provider reported them, summed over attempts; `null` when there were none. |
| `attempts` | How many times the question was asked (1 to 3). `0` for an answer taken from a trace. |
| `millis` | How long the question took. |
| `source` | `ai` when the AI answered, `replay` when the answer came from a trace. |
| `from` | Only `"cache"`, for an answer reused from the answer cache (`--reuse-answers`, core.md §10): the AI gave it in an earlier run, for exactly the same request, and was not asked again. Such a step has `source: "ai"` and `usage: null`, since it cost nothing this time. It is absent when any attempt went to the AI. |

Within version 1, fields may be added; readers ignore fields they do not
know. `from` was added after prom 0.5.0, within version 1: a reader that
does not know it sees a reused answer as one from the AI, which it was.
`retries`, `error` and `failed_block` were added after prom 0.2.0,
within version 1: a trace without them reads as before. A step with `error` or
`failed_block` is not on the run's path: `prom replay` matches the path
without them, and prom 0.2.0 replaying such a trace (only ever of a run that
failed) reports that those questions were not asked. A change that an existing reader could not handle raises `trace`
to `2` and is listed in the CHANGELOG.

## `prom trace <trace.json>`

Shows a trace for people: each question with its prompt, values, documents
and answer, then tokens, attempts and time, and the totals.
`prom replay <trace.json> --show` does the same.

```
trace .prom-traces/2026-12-01T14-03-22.104Z-reply.json  (prom 0.1.0, trace format 1)
run      reply.prom, flow reply
started  2026-12-01T14:03:22Z, took 2.1 s
input    message: "Is size M in stock?"

1. kind  flow reply in /reply, claude-opus-5-5 via anthropic
   prompt
     Is this customer message a question, a complaint, or spam?
   values
     message: "Is size M in stock?"
   answer   "question"
   120 in / 3 out, 1 attempt(s), 812 ms, from the AI
...
outcome  finished with "Yes, size M is in stock."
totals   2 question(s), 270 in / 12 out tokens, 2.1 s asking of 2.1 s in all
```

The layout of this view may change in any release; tools should read the
JSON.

## `prom replay <trace.json>`

Replay repeats one recorded run. To reuse answers across any runs while
you develop, see the answer cache (`--reuse-answers`, core.md §10), which
answers only a request that is exactly the same as an earlier one.

Runs the same flow of the same file with the same inputs, and answers each
question from the trace instead of the AI. It never calls the AI.

Answers are matched to questions by module, flow and `ask` name, and taken in
the order the trace has them for that question, like `pretend a is x then y`
in a test. The program is read from the project the trace is in: the folder
that holds `.prom-traces/`, or the current folder for a trace kept elsewhere.

The replay prints the result as `prom run` would, and on stderr one line per
question: its answer, and whether the request the AI would see now is the
same as the recorded one (`replayed, same request`), or which parts changed
(`request changed: system`, when a prompt or document was edited). Then it
compares the outcome with the recorded one.

A question the trace recorded with an `error` fails again with the same
message, and the steps of a failed `together` block are answered from the
trace like the others, so a run that failed replays the same way: the same
questions, in the same order, ending with the same error.

The run **diverges** when the program now asks other questions than the trace
recorded: a question the trace has no answer for, questions in another order,
a recorded question that is no longer asked, or a recorded answer that no
longer fits its question's type. The replay names the first divergent
question:

```
diverged: `tone` (flow `reply` in /reply) is asked, but the trace has no answer for it
```

When the questions are the same but a module's source changed, the replay
says so in a note.

The replay writes its own trace (with `"source": "replay"` on every step and
`replay_of` naming the original) unless `--no-trace` is given.

Exit codes: `0` when the run took the same path and ended the same way; `1`
when it diverged or the outcome differs; `2` when the command is used the
wrong way (no file, not a trace, an unknown format version).

## From trace to test

`prom replay <trace.json> --to-test` replays the trace and prints a `test`
block to paste into the program's file:

```prom
test "recorded run 2026-12-01T14:03:22Z":
    message: "Is size M in stock?"
    pretend kind is question
    pretend response is "Yes, size M is in stock."
    expect steps: kind, response
    expect result: "Yes, size M is in stock."
```

It has the inputs of the run, a `pretend` for every question that was
answered (`then` when a question was asked more than once, `module.question`
for a question in another file), and `expect steps:` and `expect result:`
for a run that finished (`expect result:` only for a flow with `gives`;
`missing` when it ended without a result), or `expect stop:` for one that
stopped. Every question is pretended, so the
test is an offline test: `prom test --offline` runs it with no AI call. The
test describes the program as it is now; when the replay diverges, no test
is printed and the exit code is `1`. A run that ended with an error, or
asked no question, cannot become a test.
