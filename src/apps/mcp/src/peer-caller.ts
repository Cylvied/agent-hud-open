// Strict metadata projection for the local, human-reviewed mailbox only.
// The host must independently verify the current caller against its local
// allowlist and live session projection. This is not a general authentication
// claim about other processes running as the same OS account.
export type PeerCaller = {
  client: "codex" | "antigravity";
  sessionId: string;
  turnId: string | null;
};

const canonicalId = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(value);
const record = (value: unknown): Record<string, unknown> | null =>
  value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
const present = (meta: Record<string, unknown>, key: string) =>
  Object.hasOwn(meta, key);
const codexKeys = [
  "openai/threadId",
  "openai/thread_id",
  "codexThreadId",
  "codex_thread_id",
] as const;
const genericKeys = ["threadId", "thread_id"] as const;
const agyKey = "antigravity.google/conversation_id";
const turnKey = "x-codex-turn-metadata";
const otherClients = ["ai.opencode/sessionID"] as const;
const subagentKeys = [
  "agent_id",
  "agentId",
  "subagent_id",
  "subagentId",
  "parent_thread_id",
  "parentThreadId",
] as const;
const subagentNamed = (value: Record<string, unknown>) =>
  subagentKeys.some((key) => present(value, key) && value[key] != null);

export function peerCaller(
  meta: Record<string, unknown> | undefined,
  startedBy: string | undefined = process.env.AGENTHUD_MCP_CLIENT,
): PeerCaller | null {
  if (!record(meta) || !meta) return null;
  if (otherClients.some((key) => present(meta, key))) return null;
  if (startedBy === "codex") {
    if (present(meta, agyKey) || subagentNamed(meta)) return null;
    let raw = meta[turnKey];
    if (typeof raw === "string") {
      try {
        raw = JSON.parse(raw);
      } catch {
        return null;
      }
    }
    const turn = record(raw);
    if (
      !turn ||
      subagentNamed(turn) ||
      !canonicalId(turn.thread_id) ||
      !canonicalId(turn.turn_id)
    )
      return null;
    const thread = turn.thread_id;
    if (
      [...codexKeys, ...genericKeys].some(
        (key) => present(meta, key) && meta[key] !== thread,
      )
    )
      return null;
    return { client: "codex", sessionId: thread, turnId: turn.turn_id };
  }
  if (startedBy === "antigravity") {
    if (present(meta, turnKey) || codexKeys.some((key) => present(meta, key)))
      return null;
    const sessionId = meta[agyKey];
    if (!canonicalId(sessionId)) return null;
    if (
      genericKeys.some((key) => present(meta, key) && meta[key] !== sessionId)
    )
      return null;
    return { client: "antigravity", sessionId, turnId: null };
  }
  return null;
}
