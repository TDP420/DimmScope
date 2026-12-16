# Report upload (`dimmscope cloud`)

DimmScope never sends data on its own. `dimmscope cloud upload` posts a JSON
report you already have to a server **you** run. There is no hosted DimmScope
service.

```bash
dimmscope run --report json --output result.json
DIMMSCOPE_API_KEY=... dimmscope cloud upload result.json --server https://collector.example.com/api --org lab-1
```

Prefer the `DIMMSCOPE_API_KEY` environment variable over `--api-key`, so the
key doesn't end up in your shell history. API keys are only sent over HTTPS,
or plain HTTP to `localhost` for testing.

## Collector API

A collector implements two endpoints under its base URL:

| Method & path | Body | Success response |
|---------------|------|------------------|
| `POST /reports` | A DimmScope JSON report (`schema_version: 1`) | any 2xx; optionally `{"id": "<upload id>"}` |
| `GET /reports?limit=N` | – | JSON array of reports |

Request headers:

- `Content-Type: application/json`
- `Authorization: Bearer <api key>` (if configured)
- `X-DimmScope-Organization: <org>` (if configured)
- `User-Agent: dimmscope/<version>`

401/403 responses are reported as authentication failures. Other non-2xx
statuses are shown with the first 500 bytes of the response body.

The report schema is the `Report` struct in `crates/dimmscope-report`.
Breaking changes increment `schema_version`.
