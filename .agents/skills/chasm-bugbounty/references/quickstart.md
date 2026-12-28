# Quickstart: connect and do the common tasks

These sequences run against the real app in `python tests/live/ui_flows.py ai` in the Chasm checkout, except forking, which needs a network.

## Connect

The user does this part, once per app start. The port and the token are new each time.

1. In Chasm, open a project, then **Tools > Automation / AI Access** and press **Enable local API / MCP**.
2. Choose a tier and press **Create client token**. *Limited* reads. *Partial* also edits forms and simulates, and asks the user before each chain, build or signer action. *Full* asks only for Send, Deploy, a Macro run that is not a dry run, and discarding saved state. The step debugger needs *Full*.
3. Add the MCP endpoint shown in the panel to the client. For Claude Code:

   ```bash
   claude mcp add --transport http chasm http://127.0.0.1:<port>/mcp --header "Authorization: Bearer <token>"
   ```

The token is a credential: the user enters it into the client, not into the chat. Without MCP, the same requests work over HTTP: `POST /api/v1/query` and `POST /api/v1/command`.

## The loop

1. `chasm_query {"query":"app.state"}` and keep `context`. Wait until `workspaceReady` is true.
2. `chasm_command` with that `context`, a new `requestId` and one action:

   ```json
   {
     "requestId": "deploy-vault-1",
     "context": {"workspaceId": "workspace-0000000000000001", "networkEpoch": 1, "viewRevision": 4},
     "command": {"actionId": "contracts.deploy.open", "params": {}}
   }
   ```

3. Read `app.state` again before the next command. Most actions change `context`, and an old one is refused with `stale_context`.
4. Act on the answer:

| Answer | Next |
|---|---|
| `completed` | Done, or the callback ran. Read the matching view for the outcome. |
| `effect: "job_started"` | Poll `jobs.list` until that `jobId` leaves `running`. |
| `pending_approval` | Ask the user to press **Approve once** in Chasm (120 seconds). Poll `chasm_request_status` with the same `requestId`. Do not send the command again. |
| `failed` or `error` | Read `code` and `message`. `not_ready` names what is missing. |

After any change also check `busy`, `notice` and `status` in `app.state`.

## Recipes

Only `actionId` and `params` are listed; each line is one command.

**Deploy a contract**

1. `workspace.artifacts` gives the artifact `id`.
2. `contracts.select {"id": "<artifact id>"}`
3. `wallet.dev_account {"index": 0}` uses a public Anvil test account.
4. `contracts.deploy.open {}`
5. `contracts.constructor.edit {"index": 0, "value": "My Vault"}`, once per field. Amounts are in wei.
6. `contracts.deploy_form`: continue only if `ready` is true; otherwise report `blockReason`.
7. `contracts.deploy {}`. The user approves it. The new instance opens in its own tab and appears in `app.state.deployments`.

**Call a function**

1. `deployments.select {"id": "<deployment id>"}`
2. `contracts.view` lists the functions with their `id`.
3. `contracts.function.select {"id": "<function id>"}`
4. `contracts.request.edit {"arguments": "[\"1000\"]", "value": "0"}`. `arguments` is a JSON array written as a string; `value` is wei.
5. `contracts.simulate {}` changes nothing. `contracts.send {}` makes a transaction on the local node, and the user approves it.
6. Follow the job, then read `callStatus` and `simple` in `contracts.view`.

**Find out why a call reverted** (Full tier)

1. Read the decoded reason. A Simulate that reverts ends as a `failed` job with the reason in its `summary`, and in `simple` of `contracts.view`. A Send that would revert is stopped before signing, with the reason in `callStatus`.
2. `debugger.trace {}` traces that call. Poll `debugger.state` until `debugger.trace.loaded` is true and `busy` is false.
3. `debugger.trace.seek {"step": <total - 1>}` goes to the failing step.
4. Read `sourceLine` and `stack` in `debugger.state`. `variables`, `calls` and `gas` are filled only while their tab shows: first send `debugger.trace.view {"tab": 4}` for variables, 3 for calls or 5 for gas.
5. `debugger.trace.step {"action": "step-back"}` walks back from there. Other actions: `step`, `next`, `finish`, `op`, `continue`.

**Read state**

- `contracts.storage.variables {}`, then `variables` in `contracts.view`.
- `contracts.storage.mapping {"variable": "balanceOf", "key": "0x..."}` for one mapping entry, then `mappingEntry` in `contracts.view`. A mapping of mappings needs every key: `"key": "0xowner, 0xspender"`.
- Account balance: `chasm_analyze {"op": "chain", "context": <context>, "request": {"op": "account", "address": "0x...", "block": "latest"}}`.

**Prepare the chain**

- `chain.cheat {"action": "deal", "address": "0x...", "value": "10"}` sets a balance in ether. Also `time`, `mine`, `nonce`, `storage` and `code`.
- `app.state.timeline` lists a restore point before each change, newest first. `chain.timeline.revert {"index": 0}` returns to one.
- `wallet.impersonate {"address": "0x..."}` acts as an address on the local node without its key.

**Fork a network**

1. `network.save {"profile": {"id": "sepolia", "fork_url_env": "MY_RPC_VARIABLE"}}`. Prefer an environment variable when the URL holds a key.
2. `network.switch {"id": "sepolia"}`. The project reopens, so wait for a new `workspaceId`.
3. `contracts.import {"address": "0x..."}` opens a verified contract. This contacts the RPC and Sourcify, so do it only when the user allows network access.

## Limits

- Signing works only against the node Chasm runs for the project. **Live Wallet** transfers on a public network are made by the user.
- No tier can unlock a keystore, read a key or approve its own request.
- The project folder is opened by the user.
- `app.catalog` has every action with its schema and tier.
