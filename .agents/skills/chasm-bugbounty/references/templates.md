# Private investigation templates

Copy a needed template into the engagement's authorized local evidence directory. Do not automatically create a project in an untrusted repository or publish it. Replace bracketed placeholders with actual observations; leave unknowns explicit. Templates do not prove impact or imply bounty eligibility.

## Engagement and authorization record

```text
Engagement ID:
Objective:
Program scope source and date:
Exact listed asset entry (verbatim):
Candidate address/URL and chain:
Asset match and proxy/dependency relationship:
Authorized user/program context:
Allowed local/live methods:
Explicit exclusions and stop conditions:
Approved provider/egress/routing:
Traffic budget and time window:
Data handling/retention restrictions:
Local project execution authorized? [yes/no, source]
External disclosure/submission authorized? [yes/no, exact channel]
Unknown decisions blocking testing:
```

## Source and deployment identity

```text
Workspace ID / network epoch / view revision:
Source label (no credential URL):
Chain ID / genesis hash:
Pinned block number / hash / timestamp:
Transaction hash / blockHash / transactionIndex:
Direct/proxy/beacon/clone/unknown:
Proxy address and identifying evidence:
Implementation/beacon/clone target at pinned block:
Runtime bytecode digest and algorithm:
Source repo / commit / relevant files:
ABI / compiler / optimizer / viaIR / library provenance:
Initialization / roles / flags / dependency configuration:
Matching method and differences not explained:
Identity verdict: matched | conditional | mismatched | unavailable
```

## Candidate ledger

| ID | Exact asset | Hypothesis / invariant | Attacker controls and prerequisites | Evidence IDs | Counter-evidence / missing link | Verdict | Next safe discriminator |
|---|---|---|---|---|---|---|---|
| [candidate ID] | [listed asset] | [specific falsifiable claim] | [reachable inputs/roles] | [actual references] | [observed or unavailable] | [verdict] | [small allowed test] |

Do not populate this with plausible findings that were not observed. Keep rejected candidates so the same disproven idea is not repeatedly tested.

## Experiment / Repeater record

```text
Experiment ID / candidate ID:
Intent and allowed method:
Source identity / pinned block/hash:
Relevant runtime/ABI/configuration:
Baseline request and outcome:
Variant request and single changed variable:
Positive control:
Negative control:
Gas/time/scan bound:
Raw response or sanitized error code:
Directly observed difference:
Persistent effect demonstrated? [no for eth_call]
Possible benign explanation:
Assumptions and test not run:
Capture ID / case ID / evidence IDs:
Next experiment or stop reason:
```

For a transaction at block N, state whether the experiment uses end-of-block N, N-1, a local reproduction, or a supported verified replay. Never label it exact prestate just because the block matches the receipt.

## Evidence manifest

```json
{
  "schemaVersion": 1,
  "engagementId": "REPLACE_WITH_LOCAL_ENGAGEMENT_ID",
  "classification": "private research notes, not an importable Chasm case",
  "source": {
    "chainId": "REPLACE_WITH_OBSERVED_DECIMAL_STRING",
    "genesisHash": "REPLACE_WITH_OBSERVED_HASH",
    "blockNumber": "REPLACE_WITH_PINNED_QUANTITY",
    "blockHash": "REPLACE_WITH_OBSERVED_HASH"
  },
  "evidence": [],
  "limitations": ["REPLACE_WITH_OBSERVED_COVERAGE_AND_UNRUN_TESTS"],
  "secretsReviewed": false,
  "externalSharingAuthorized": false
}
```

This is an organizational manifest, not Chasm's case import schema. Export an actual case from Chasm if an importable case bundle is needed. Do not invent evidence digests or timestamps. Review all attachments for private program data, not just secrets with recognizable keys.

## Local PoC record

```text
Source commit / runtime/config match:
Toolchain versions:
Disposable harness path:
Execution authorization and dependency review:
Attacker setup (ordinary capabilities only):
Victim/protocol fixture setup (not attacker powers):
Seed / deterministic inputs:
Reproduction command (no secret or broadcast flag):
Control assertions and results:
Security invariant:
Before/after state and balances:
Proven unauthorized outcome:
Fees/repayments/gas/liquidity assumptions:
Exact stdout/stderr artifact and exit code:
Tests skipped or failed:
How fixture differs from deployed asset:
```

## Private report draft (report-ready candidates only)

```markdown
# [Specific unauthorized outcome] in [exact affected component]

Status: private draft, not submitted
Proposed severity: [program rubric, supported rationale]

## Scope and affected deployment
- Exact program asset entry and scope source/date:
- Network/chain ID, proxy and implementation addresses:
- Source commit/runtime/configuration match:
- Relevant block/hash and whether the issue still exists:

## Summary
[Who can cross which boundary, under which demonstrated prerequisites.]

## Root cause
[Exact code path and file:line references tied to the matched source.]

## Attacker capabilities and prerequisites
[Separate reachable capabilities from fixture/admin setup.]

## Reproduction
[Small allowed local PoC and exact command, with no secrets or live broadcast.]

## Expected versus observed
[Control behavior, asserted invariant, exact redacted request/response or before/after.]

## Impact
[Directly proven unauthorized result; measured amounts only if supported.]

## Evidence and controls
[Case/evidence/tx/block references, provenance, digests, positive/negative controls.]

## Limitations
[Archive/replay/tool gaps, conditions, no-impact branches, tests not run.]

## Remediation
[Specific change addressing the root cause, with a regression test.]

## Disclosure
[Approved private channel and reporting window; pending explicit submission approval.]
```

## Session handoff

```text
Completed observations:
Exact source/block/commit used:
Case/evidence/output paths:
Current candidate verdicts:
Disproven hypotheses and decisive evidence:
Unfinished tests / required authorization:
Next smallest safe step:
Client/approval status (no token):
Temporary local fixtures owned by this task:
```
