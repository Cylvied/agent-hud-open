# Reviewed peer mailbox (opt-in source-build feature)

The Settings page **Reviewed peer messages** is an experimental, human-reviewed file mailbox. It is off by default. It does not register MCP tools, start a session by itself, execute commands, open a listener, or send messages in the background. A separately reviewed, optional native local handoff is described below. An explicit refresh reads only the dedicated mailbox. Preparing a draft is a local write; a separate preview and a native confirmation dialog (Cancel is the default) publishes the exact reviewed envelope into the paired peer's waiting inbox. Review or reject on the receiving side produces an authenticated review receipt, not an agent-delivery receipt.

## Requirements and setup boundary

- Establish a trusted private file-sharing channel separately. The first transport is an **already mounted filesystem** shared by two trusted owner accounts. In that dedicated directory create `messages/` and `review-receipts/` subdirectories. Do not use the root of a general file share. Keep access limited to the two intended people/accounts. This feature does not mount shares, enable SSH, change ACLs, or create network credentials. A filesystem must support exclusive hard-link publication within a directory; on unsupported filesystems the app returns `unknown`, and **does not retry**.
- The two local Agent HUD data directories must be distinct from the shared directory. Each owner may opt in by creating a private `peer-review-private/config.json` at the local configuration location displayed on Refresh, inside an explicitly owner-protected `peer-review-private` directory. Protect it with owner-only permissions (mode `0600` on Unix; restrict ACL on Windows). Pair only one approved host/alias in each direction. The two owners must establish a shared 32-byte secret over an already trusted channel, not Git or the shared directory. No key is displayed or provisioned by this app. Example schema (placeholders, not deployable credentials):

```json
{
  "enabled": true,
  "shared_dir": "<absolute path to dedicated mounted directory>",
  "local_host": "host-a",
  "local_alias": "review",
  "peer_host": "host-b",
  "peer_alias": "review",
  "key_hex": "<64 lowercase hexadecimal digits, privately supplied>"
}
```

Swap local and peer fields on the second host. To disable the feature, set `enabled` to false in the local config or remove the config. It is never used in Demo mode. The app keeps its own private `ledger` child directory within `peer-review-private` to retain drafts and one-shot claims; don't delete this ledger while a message might be in flight. Mailbox text is authenticated but not encrypted at rest: the underlying share must be private and the transport secured. Never include passwords, keys, or sensitive contents in test messages.

## Status meanings

- `pending`: draft or authenticated inbox row awaiting a person. Never executes an agent action.
- `queued`: sender has published a file exclusively into the dedicated mailbox, not proof that the receiving app or agent read it.
- `accepted` / `rejected`: receiving person reviewed/rejected the exact signed message. The review receipt binds the message ID, original signature, and configured recipient alias. An accepted row can be used as the parent of another reviewed draft.
- `unknown`: an attempt was reserved in the local ledger but publication was uncertain. Do not retry that ID. Likewise, review can have succeeded locally while the peer receipt is uncertain.
- `native_queued` is acceptance by the existing local Codex queue after separate human confirmation; `native_prepared` is an approved local data file for manual use, not execution. `native_unknown` is a reserved but uncertain local attempt. `consumed` / `replied` as native agent execution states are **not implemented by this screen**. They cannot be inferred from a file transfer or approval. A fresh reply is separately signed and correlated with the reviewed inbound ID.

Messages use the existing v1 fixture envelope, a strict pair route, HMAC-SHA256, a 10-minute validity window, UUIDs and an 8 KiB text limit. The human-review receipt has its own type and directory (not interchangeable with the older smoke-only receipt). Expired authenticated rows appear as `expired`; invalid messages and orphan replies are never actionable. A reply must correlate to a real prior published reciprocal-route message in the local ledger. The review button passes only the row ID and exact envelope signature. The native host revalidates both and routing, shows the exact peer, ID and escaped message text in a native confirmation dialog, and revalidates again after confirmation. Review and reject share an exclusive local decision claim. A duplicate or wrong signature is refused. No command or path in message text is interpreted. The ledger is local and not synchronized via the share.

## Optional local handoff (separate approval)

Without an `approved_target` this screen cannot hand off anything to a native session. An owner may explicitly extend the local private config with one exact approved target (`client`: `codex` or `antigravity`, `session_id` and `thread_id`: exact native UUIDs). This mapping is never transmitted or taken from the inbound envelope. The app only offers handoff for an accepted, still fresh, previously reviewed inbound message. It presents the exact source-labelled text (including source alias, ID and correlation) and configured target, then asks again in a native local confirmation dialog and revalidates the complete preview. A one-shot durable claim is created before any local action. Windows Codex accepts only an already-open, verified native queue owner; no starts, CLI fallback, session takeover, or automatic retries. Other platforms/clients currently produce a local approved-data file for manual handling, not an executable or automatic Sidecar. Mac official Sidecar handoff tooling remains a separate follow-up.

## Verification and limitations

The source includes host fixtures that exercise two separate local ledgers and a dedicated test mailbox (no real Agent, network share, or credentials), plus a Playwright test for the actual Settings UI component with a fake native bridge. The app is not configured against a live peer by default. A previously verified manual Tailscale SCP exchange is not evidence that a mounted share supports this feature; direct SFTP transport, live remote mailbox mount compatibility, and the **actual App-native local handoff** need separate implementation/testing and human approval. The lower-level Windows native adapter has its own synthetic regression suite and isolated owner checks, not proof that this App-native gate has already sent a peer message. Existing Python smoke adapters are not invoked by this panel.
