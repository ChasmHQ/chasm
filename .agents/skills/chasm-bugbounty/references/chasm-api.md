# Chasm production API and MCP

Snapshot date: 2026-11-13. Source anchors and hashes are in `source-manifest.json`. Check the running server's catalog/schema before using this reference. This is a description of implemented capabilities, not a security-testing authorization.

## Connection and discovery

Open Chasm normally, optionally with a positional project path. **Tools > Automation / AI Access** is also accessible from Welcome. Access starts off; the user enables it and pairs each client locally. The application announces a random loopback port. Do not assume port3000 (workspace debugger) or9315 (developer inspection).

- Base: `http://127.0.0.1:<displayed-port>`.
- HTTP: `/api/v1/...`; MCP Streamable HTTP: `/mcp`.
- Use `Authorization: Bearer <securely configured token>` on every request, including MCP discovery/initialize. Never substitute a real token into documentation or logs.
- Exact `Host` with the displayed127.0.0.1:port is required; any browser `Origin` is rejected. There is no browser CORS control client to work around this with.
- Scopes are `read`, `ui`, `analyze`. The local pairing options always include read; choose analysis without UI when navigation is unnecessary.
- The control host survives workspace switches. Workspace services and the selected source do not. Context/source generations reject stale work.

Discovery order: read safe application state, catalog, schema; list actual MCP tool definitions. API `/schema` requires read scope. No production prompts, resources or event-subscription interface is advertised in this snapshot. Do not fabricate them.

## Transports share one facade

| HTTP route | MCP tool and arguments | Required scope |
|---|---|---|
| `POST /api/v1/query` | `chasm_query` with the query body | read |
| `POST /api/v1/command` | `chasm_command` with the command body | ui |
| `GET /api/v1/requests/<requestId>` | `chasm_request_status` with `{"requestId":"..."}` | ui |
| `POST /api/v1/analyze` | `chasm_analyze` with the analysis body | analyze |
| `GET /api/v1/schema` | Get query/command schemas from app.catalog and analysis schema from tools/list | read |

MCP client tool namespaces vary. Use the names actually exposed by the connected client, with these logical tool names as a guide.

## Safe queries

```json
{"query":"app.state"}
```

Other query values: `app.catalog`, `workspace.artifacts`, `jobs.list`. Extra fields are rejected. State is allowlisted and contains no key/password/token/raw RPC URL. Job output text is deliberately unavailable until its redaction boundary is migrated; names/status/namespace-qualified IDs/transaction hashes are available. Artifact IDs are workspace-scoped, and legacy same-name ambiguity is rejected.

## Semantic command envelope

```json
{
  "requestId":"synthetic-nav-001",
  "context":{"workspaceId":"REPLACE_WITH_APP_STATE","networkEpoch":1,"viewRevision":0},
  "command":{"actionId":"ui.navigate","params":{"activity":"explorer"}}
}
```

This example is inert. Replace the entire context with the current `app.state.context`, not just the workspace string. IDs returned by queries are not permanent identifiers across process/workspace changes.

| actionId | Exact params | Notes |
|---|---|---|
| `ui.navigate` | `{"activity":"contracts\|explorer\|converter\|macros\|debugger\|wallet"}` | One listed enum string, not the literal pipe-separated text |
| `ui.document.select` / `ui.document.close` | `{"id":"<returned-document-id>"}` | Select/close existing document |
| `contracts.select` | `{"id":"<returned-artifact-id>"}` | Rejects name collisions |
| `contracts.function.select` | `{"id":"<returned-function-id>"}` | Query artifacts after contract selection for available function IDs |
| `deployments.select` | `{"id":"<returned-deployment-id>"}` | Rejects ambiguous artifact resolution |
| `deployments.remove` | `{"id":"<returned-deployment-id>"}` | Local once-only approval; record removal only |
| `converter.edit` | `{"tool":0,"mode":0,"input":"42"}` | tool0 hex,1 units,2 keccak,3 selector; valid mode is tool-specific |
| `ui.layout` | `{"sidebar_width":250,"collapsed":false,"zoom_percent":100}` | Snake_case params; width180..460; zoom100/110/125/150; optional params may be omitted |
| `contracts.address.edit` | `{"address":"0x0000000000000000000000000000000000000001"}` | Empty or exact20-byte address |
| `contracts.constructor.edit` | `{"index":0,"value":"42"}` | Constructor field position, not an entity row index; ABI validation remains local service responsibility |
| `contracts.value.edit` | `{"wei":"0"}` | Exact uint256 decimal, no float |
| `workspace.open` | Not remotely available | Use the native picker; schema presence is not availability |

Converter modes: hex0 decimal-to-hex,1 hex-to-decimal,2 text-to-hex,3 hex-to-text; units0 wei,1 gwei,2 ether; keccak0 UTF-8,1 hex bytes; selector0 canonical signature. Preserve text whitespace and exact integer strings.

Request IDs are1..128 ASCII letters/digits or `-_.:`. Deduplication is per authenticated client, across HTTP/MCP. Same payload returns the previous result; changed payload conflicts. Accepted terminal failures are retained. On uncertain timeout, check status before any new ID. Normal result statuses include `completed`, `failed`, `pending_approval`, `cancelled` and `rejected`. A `failed` result can follow partial local effects such as changed layout followed by a settings-save failure; inspect before retrying.

Only native local interaction can accept an approval. Approval binds client, exact payload, context/target and expiry (120 seconds), and is consumed once. No `approval.accept`, generic click, secret-input or raw RPC method is exposed. Do not use any alternative connector to press Approve.

## Structured analysis requests

Chain operations are nested under `op:chain`:

```json
{
  "op":"chain",
  "context":{"workspaceId":"REPLACE_WITH_APP_STATE","networkEpoch":1,"viewRevision":0},
  "request":{"op":"storage","address":"0x0000000000000000000000000000000000000001","slot":"0","block":"0x10"}
}
```

| request.op | Required fields | Optional fields |
|---|---|---|
| `block` | `selector` | `full_tx:false` |
| `transaction` | `hash` | None; full tx and receipt returned |
| `account` | `address`, `block` | None; balance/nonce/code |
| `storage` | `address`, `slot`, `block` | None |
| `simulate` | `call`, `block` | Call fields below |
| `history` | `from_block`, `count` | `full_tx:false`; count1..20, ascending consecutive block page |

A block selector is `latest`, a decimal/0x block number, an integer that fitsu64, or exact0x32-byte block hash. Prefer string quantities for clients that round JSON integers. No pending/safe/finalized tag is promised by this schema. `latest` resolves once; historical state failures never fallback. Number-pinned state reads recheck hash after the operation; source/chain identity is checked and workspace-lifetime changes invalidate captures.

A simulation's call object permits `from`, `to`, `data`, `value`, `gas`, `gasPrice`, all strings if present. Use explicit `to` for contract experiments. `data` is even-length0x bytes; values/gas/slots accept exact decimal or0x uint256 quantities. Gas defaults to5000000 and is capped at30000000; use a small sufficient bound. Do not add signing, access-list, state-override, arbitrary RPC method or RPC URL fields. `eth_call` does not change the chain, but can be expensive and still requires program/egress permission.

Historical reads return source envelope fields `chain_id` (decimal string), `genesis_block_hash`, `block:{number,hash}` and `data`. The analysis service wraps success with `captureId`, `result`, `coverage` and `contentTrust`. Requests, source and result bodies use mixed naming exactly as shown; do not normalize snake_case into camelCase.

Offline analysis operations:

```json
{"op":"history"}
```
```json
{"op":"case_list"}
```
```json
{"op":"case_load","id":"<returned-case-id>"}
```
```json
{"op":"case_compare","case_id":"<case-id>","left":"<evidence-id>","right":"<evidence-id>"}
```

Process history holds at most50 successful captures and16MiB, not a complete address index. It can contain captures from different workspaces; check each capture's context and response source before comparing. The full history response may exceed a transport limit; there is no history-pagination parameter to invent. Save important results locally before eviction and use narrowly selected case evidence.

Case create/save/notes/bookmarks/import/export are native-only. The API cannot save a capture or run a passive filesystem scan. The local **Investigation / Repeater** panel and **Investigation / Open for Analysis** on Welcome expose those workflows. Passive inventory reports names/sizes of bounded source/ABI/build-info candidates, not parsed full project contents or trusted deployment metadata.

## Error handling

HTTP errors contain `error:{code,message}`. MCP also has protocol/transport errors and tool `isError`; a successful transport does not imply a successful command/query. Preserve codes and raw returned data privately, redacting credentials. Sanitized provider errors may omit revert details; do not claim a missing revert reason was decoded.

| Code/state | Response |
|---|---|
| `unauthorized`, `scope_denied` | Ask for local pairing/appropriate scope; do not scrape a token or self-elevate |
| `stale_context`, `stale_source` | Read state/catalog again; verify source. Do not relabel old output as current |
| `request_id_conflict` | Retrieve original status; reconcile effects before a new request |
| `pending_approval` | Wait for a human local decision, not automation |
| `tx_pending` | Explicit null tx block number; no mined receipt conclusion |
| `incomplete` | Mined tx without receipt; do not report pending |
| `not_found`, `rpc_error`, `reorg` | Separate missing data/provider refusal/changed source from vulnerability impact |
| `timeout`, `ui_timeout`, `busy`, `rate_limited` | Back off or shrink the request; resolve command status first |
| `response_too_large`, `too_large` | Reduce full_tx/history size; do not bypass the bound |
| `case_error` | Verify case ID/schema/integrity/permissions locally, without arbitrary file probing |

Bounds in this snapshot:128KiB HTTP request,8MiB response,4 concurrent requests,120 requests per client per60seconds; body timeout5s, control HTTP handler15s, analysis12s, individual RPC10s. Use a lower engagement-specific budget; these ceilings are not a recommended probe rate. History count20 is a maximum, not a complete scan.

## Unsupported paths

Remote broadcast/signing, keystore operations/secrets, compile/project execution, mutating/admin RPC, debugger commands, arbitrary project paths and case mutations are intentionally unavailable. No indexer, trace or exact replay is supplied by these analysis tools. An imported case is inert and must not initiate network activity. Do not reuse Chasm's legacy web router to bypass these boundaries.
