# `prom serve`: flows over HTTP

`prom serve` exposes the flows of a project as a small JSON API, so a prom
program can be the backend of a real application. Each request runs one flow,
exactly as `prom run` would, and is traced the same way.

```
prom serve <file-or-folder> [--port 8080] [--host 127.0.0.1]
           [--workers N] [--max-body 1MB] [--timeout 300] [--no-trace]
```

```sh
$ prom serve examples/reply/reply.prom
listening on http://127.0.0.1:8080
prom serve: 1 flow(s), 10 worker(s), traces in .prom-traces/; the files were read once, so restart after editing them

$ curl -s --json '{"message": "Is size M in stock?"}' localhost:8080/flows/reply
{"result":"Yes, size M is in stock.","trace":"2026-12-01T16-02-38.856Z-reply"}
```

The first line on stdout is always `listening on http://<address>`, with
the port the system chose when `--port 0` is given. Everything else goes to
stderr.

## What is served

Given a **file**, the server exposes the flows of that file (the entry
module). They may still use the other modules and documents of the project.
Given a **folder**, it exposes the flows of every module in the project.

The project is checked and loaded once, at start. A project with errors is
not served (`prom check` shows them). Nothing is reloaded while the server
runs: after editing a `.prom` file, a document or `prom.toml`, restart it.

The project is read and checked by the lexer, parser and checker written in
prom, and the server runs the trees of that parser. With `--rust-frontend`
(or `PROM_FRONTEND=rust`), the Rust ones, kept for one release; it answers
exactly the same. `--selfhost` is still taken and changes nothing.
`--selfhost=compare` reads it with both front ends first, says on stderr
whether they agree, and does not start when they do not ([core.md](core.md)
§10).

## Endpoints

| Request | Reply |
|---|---|
| `GET /` | The flows, with their inputs and result as JSON Schemas |
| `POST /flows/<flow>` | Run a flow of the file that was given |
| `POST /flows/<module>/<flow>` | Run a flow of a folder's module, e.g. `/flows/billing/handle` for `/billing`. `/flows/<flow>` also works when the folder has one module |
| `GET /traces/<id>` | The trace of a run, as in [trace.md](trace.md) |

### `GET /`

```json
{
  "prom": "0.2.0",
  "flows": [
    {
      "module": "/reply",
      "flow": "reply",
      "path": "/flows/reply",
      "inputs": [{"name": "message", "schema": {"type": "string"}}],
      "result": {"anyOf": [{"type": "string"}, {"type": "null"}]}
    }
  ]
}
```

`path` is where to `POST` to run the flow. `inputs` are in the order the flow
declares them. Each `schema` is the JSON Schema of the input's type, the same
one prom uses for answers ([providers.md](providers.md)); records given as
inputs may also carry fields their type does not declare (core.md §5.6).
`result` is the schema of what the flow `gives`, or `null` for a flow that
gives nothing. For `gives text, optional` it is
`{"anyOf": [<schema>, {"type": "null"}]}`.

### `POST /flows/...`

The body is a JSON object with one field per input, sent with
`Content-Type: application/json`, as `prom run --input` takes it. An empty
body is `{}`. Fields the flow does not declare are ignored.

| Status | Body | When |
|---|---|---|
| `200` | `{"result": ..., "trace": "<id>"}` | The flow finished. `result` is `null` for a flow that gives nothing, and for a flow with `gives ..., optional` that ended with a plain `finish` |
| `422` | `{"stop": "<message>", "trace": "<id>"}` | The flow ended with `stop with` |
| `400` | `{"error": "..."}` | The body is not a JSON object, or an input is missing or has the wrong shape. The messages are those of `prom run`: ``flow `reply` needs input `message` ``, ``input `ticket`: ...`` |
| `500` | `{"error": "...", "trace": "<id>"}` | The run failed: a provider error, a question that got no answer, an error in the program |
| `504` | `{"error": "...", "trace": "<id>"}` | The flow did not finish within `--timeout` |

`trace` is `null` with `--no-trace`.

### Other replies

| Status | When |
|---|---|
| `401` | `PROM_SERVE_TOKEN` is set and the request has no `Authorization: Bearer <token>` with it |
| `404` | No such flow, trace or endpoint |
| `405` | A known path with another method |
| `408` | The request did not arrive within 30 s |
| `411` | A body sent in chunks: send a `Content-Length` |
| `413` | The body is larger than `--max-body` |
| `415` | A `POST` body that is not `application/json` |
| `421` | Without a token, on a loopback address: a `Host` header that is not `localhost`, `127.0.0.1` or `[::1]` (see below) |

Every reply is JSON, with `Connection: close`: one request per connection.

## Traces

Every request that runs a flow is traced as `prom run` traces a run
([trace.md](trace.md)), in `.prom-traces/` in the project root. The trace id
is the file name without `.json`; it is known as soon as the run starts, and
`GET /traces/<id>` returns the file once the run has ended (`404` with
"has not finished" until then). The traces replay with `prom replay` like any
other.

`--no-trace` writes no trace, gives no ids, and turns `GET /traces/` off.

Traces hold the inputs of every request and the answers of the AI. Anyone who
may call the server may read every trace in `.prom-traces/`, including those
of `prom run`.

## Concurrency and limits

- Requests are handled by a fixed pool of worker threads, `--workers`
  (default: the number of CPUs, at most 32; at most 256). A request holds a
  worker until it is answered, so at most that many flows run at once; more
  requests wait for a free worker. Questions inside `together` still run at
  the same time, as in `prom run`.
- The project is loaded once and shared, read-only, by all requests. The AI
  provider chosen for `auto` is chosen once.
- `--max-body` (default `1MB`; `512k`, `2MB` or a number of bytes) limits the
  request body. A larger `Content-Length` is refused with `413` before the
  body is read.
- `--timeout` (default `300` seconds) limits each run, from its start to its
  answer. When it passes, the reply is `504`, and the run stops before its
  next question; its trace records why.
- The request line and headers may take up to 16 KB and must arrive within
  30 s.

## Security

- The server listens on `127.0.0.1` unless `--host` says otherwise
  (`--host 0.0.0.0` for every interface). On any other address without a
  token it prints a warning: whoever can reach it can run the flows, and
  spend the AI provider's credits.
- When `PROM_SERVE_TOKEN` is set (and not empty), every request must carry
  `Authorization: Bearer <token>`. The token is compared in constant time.
- Without a token on a loopback address, the `Host` header must name this
  computer. This stops a web page from reaching the server through a name of
  its own that points at `127.0.0.1` (DNS rebinding). A reverse proxy on the
  same computer should set `Host: localhost`, or the server should have a
  token.
- `POST` bodies must be `application/json`, so a web page on another site
  cannot send one without the browser asking the server first, and the
  server never says yes: there are no CORS headers.
- Replies never contain environment variables or API keys; neither do traces
  ([trace.md](trace.md#what-is-never-recorded)). Error messages of the run are
  passed on as they are, and may name files of the project.
- One line per request goes to stderr: method, path (without the query),
  status, milliseconds, and the trace id or `-`:

  ```
  POST /flows/reply 200 93ms 2026-12-01T16-02-38.856Z-reply
  ```

`prom serve` speaks plain HTTP. To serve over HTTPS or on the internet, put
it behind a reverse proxy that handles TLS, and set a token.

## Not supported

- Keep-alive connections, chunked request bodies and HTTPS.
- Streaming the answers of a run while it runs: the reply comes when the run
  ends.
- Reloading: restart the server after changing the project.
- `prom serve` is not part of the browser playground (WebAssembly).
