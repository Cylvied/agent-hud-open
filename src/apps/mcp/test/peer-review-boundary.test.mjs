import { test } from "node:test";
import assert from "node:assert/strict";
import { peerCaller } from "../src/peer-caller.ts";

const thread = "11111111-1111-4111-8111-111111111111";
const turn = "22222222-2222-4222-8222-222222222222";
const other = "33333333-3333-4333-8333-333333333333";
const codex = { "x-codex-turn-metadata": { thread_id: thread, turn_id: turn } };
const agy = { "antigravity.google/conversation_id": thread };

test("peer Codex identity requires exact launcher and native qualified thread and turn", () => {
  const expected = { client: "codex", sessionId: thread, turnId: turn };
  assert.deepEqual(peerCaller(codex, "codex"), expected);
  assert.deepEqual(
    peerCaller(
      { ...codex, threadId: thread, "openai/threadId": thread },
      "codex",
    ),
    expected,
  );
  assert.deepEqual(
    peerCaller(
      {
        "x-codex-turn-metadata": JSON.stringify(codex["x-codex-turn-metadata"]),
      },
      "codex",
    ),
    expected,
  );
  for (const client of ["", "claudeCode", "opencode", "antigravity", "Codex"])
    assert.equal(peerCaller(codex, client), null);
});

test("peer identity fails closed on generic-only, incomplete and malformed Codex metadata", () => {
  for (const meta of [
    undefined,
    {},
    { threadId: thread },
    { "openai/threadId": thread },
    { "x-codex-turn-metadata": { thread_id: thread } },
    { "x-codex-turn-metadata": { thread_id: thread, turn_id: "missing" } },
    { "x-codex-turn-metadata": "{bad" },
    { "x-codex-turn-metadata": [] },
    {
      "x-codex-turn-metadata": {
        thread_id: thread.toUpperCase().replace(/1/g, "A"),
        turn_id: turn,
      },
    },
  ])
    assert.equal(peerCaller(meta, "codex"), null);
});

test("peer Codex metadata rejects conflicting sessions and other qualified identities", () => {
  for (const key of [
    "threadId",
    "thread_id",
    "openai/threadId",
    "openai/thread_id",
    "codexThreadId",
    "codex_thread_id",
    "antigravity.google/conversation_id",
    "ai.opencode/sessionID",
  ])
    assert.equal(peerCaller({ ...codex, [key]: other }, "codex"), null);
  assert.equal(peerCaller({ ...codex, threadId: null }, "codex"), null);
});

test("peer AGY requires exact launcher, exact qualified session, no cross-client or conflicting metadata", () => {
  assert.deepEqual(peerCaller(agy, "antigravity"), {
    client: "antigravity",
    sessionId: thread,
    turnId: null,
  });
  assert.equal(peerCaller(agy, "codex"), null);
  assert.equal(peerCaller({ thread_id: thread }, "antigravity"), null);
  assert.equal(peerCaller({ ...agy, ...codex }, "antigravity"), null);
  assert.equal(peerCaller({ ...agy, thread_id: other }, "antigravity"), null);
  assert.equal(
    peerCaller({ ...agy, "ai.opencode/sessionID": thread }, "antigravity"),
    null,
  );
  assert.equal(
    peerCaller(
      { "antigravity.google/conversation_id": "not-a-uuid" },
      "antigravity",
    ),
    null,
  );
});

test("peer Codex explicitly identified subagent cannot inherit root caller identity", () => {
  const thread = "10000000-0000-4000-8000-000000000001",
    turn = "30000000-0000-4000-8000-000000000001";
  assert.equal(
    peerCaller(
      {
        agent_id: "child",
        "x-codex-turn-metadata": { thread_id: thread, turn_id: turn },
      },
      "codex",
    ),
    null,
  );
  assert.equal(
    peerCaller(
      {
        "x-codex-turn-metadata": {
          thread_id: thread,
          turn_id: turn,
          parent_thread_id: "parent",
        },
      },
      "codex",
    ),
    null,
  );
});
