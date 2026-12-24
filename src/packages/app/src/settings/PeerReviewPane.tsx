import { useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { Button } from "@agent-hud/ui/components/button";
import {
  Page,
  Section,
  Row,
  Pill,
  useText,
  type SettingsPaneProps,
} from "./SettingsPrimitives";

type Envelope = {
  msg_id: string;
  reply_to: string | null;
  from_host: string;
  from_alias: string;
  to_host: string;
  to_alias: string;
  text: string;
  sig: string;
  expires_at_ms: number;
};
type Entry = {
  direction: "inbound" | "outbound";
  status: string;
  native_status?: string | null;
  agent_origin?: { client: string; session_id: string } | null;
  envelope: Envelope;
};
type Target = { client: string; session_id: string; thread_id: string };
type NativePreview = {
  id: string;
  sig: string;
  target: Target;
  from_host: string;
  from_alias: string;
  exact_text: string;
  reply_to: string | null;
};
type State = {
  enabled: boolean;
  config_path?: string;
  demo?: boolean;
  local_host?: string;
  local_alias?: string;
  peer_host?: string;
  peer_alias?: string;
  rows?: Entry[];
  approved_target?: Target | null;
};

export function PeerReviewPane({ snapshot }: SettingsPaneProps) {
  const t = useText(snapshot);
  const [state, setState] = useState<State | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [text, setText] = useState("");
  const [parent, setParent] = useState<string | null>(null);
  const [review, setReview] = useState<Entry | null>(null);
  const [nativeReview, setNativeReview] = useState<NativePreview | null>(null);
  async function prepareNative(entry: Entry) {
    if (busy || !isTauri()) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      setNativeReview(
        await invoke<NativePreview>("native_peer_review", {
          method: "prepare_native_delivery",
          params: { id: entry.envelope.msg_id, sig: entry.envelope.sig },
        }),
      );
    } catch (e) {
      setError(String(e));
      setNativeReview(null);
    } finally {
      setBusy(false);
    }
  }
  async function call(method: string, params: Record<string, unknown> = {}) {
    if (busy || !isTauri()) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      if (method !== "state") {
        const result = await invoke<{
          status?: string;
          peer_receipt?: string;
          local_path?: string;
          row?: Entry;
        }>("native_peer_review", { method, params });
        if (
          result.status === "unknown" ||
          result.status === "native_unknown" ||
          result.peer_receipt === "unknown"
        )
          setNotice(
            t(
              "Delivery is uncertain. Do not retry this message.",
              "投递结果不明，不要重试此条消息。",
            ),
          );
        if (method === "stage" && result.row) {
          setState((current) =>
            current
              ? { ...current, rows: [...(current.rows ?? []), result.row!] }
              : current,
          );
          setText("");
          setParent(null);
          setReview(null);
          return;
        }
        if (result.status === "native_prepared")
          setNotice(
            `${t("Local reviewed handoff saved for manual use", "已保存本机人工接续资料")} · ${result.local_path ?? ""}`,
          );
      }
      setState(
        await invoke<State>("native_peer_review", {
          method: "state",
          params: {},
        }),
      );
      if (method === "stage") {
        setText("");
        setParent(null);
      }
      if (method !== "state") {
        setReview(null);
        setNativeReview(null);
      }
    } catch (e) {
      setError(String(e));
      setReview(null);
    } finally {
      setBusy(false);
    }
  }
  return (
    <Page>
      <Section
        title={t("Reviewed peer messages", "人工审核的跨端消息")}
        subtitle={t(
          "Explicit review only. No background transfer or agent execution.",
          "仅限显式人工审核，不在后台传输或自动启动代理。",
        )}
        action={
          <Button
            variant="outline"
            disabled={busy || !isTauri()}
            onClick={() => void call("state")}
          >
            {t("Refresh", "刷新")}
          </Button>
        }
      >
        <Row
          title={
            state?.enabled
              ? t("Configured pair", "已配置的通信双方")
              : t("Disabled by default", "默认关闭")
          }
          subtitle={
            state?.enabled
              ? `${state.local_host}/${state.local_alias} ↔ ${state.peer_host}/${state.peer_alias}`
              : t(
                  "A private owner configuration and a dedicated mounted mailbox are required. Open or refresh this page explicitly; no service is listening.",
                  "需要本机私有配置和专用已挂载消息目录。仅在手动刷新时读取，无常驻监听。",
                )
          }
        />
        {state?.config_path && (
          <Row
            title={t("Local configuration location", "本机配置位置")}
            subtitle={state.config_path}
          />
        )}
        {!isTauri() && (
          <Row title={t("Desktop app required", "需要桌面应用")} />
        )}
        {notice && (
          <Row title={t("Review receipt", "审核回执")} subtitle={notice} />
        )}
        {error && (
          <Row title={t("Peer mailbox error", "消息箱错误")} subtitle={error} />
        )}
      </Section>
      {state?.enabled && (
        <>
          <Section
            title={t("Outgoing draft", "待发草稿")}
            footer={t(
              "Preparing a draft writes it locally only. A separate review confirmation publishes it to the peer's pending inbox.",
              "准备草稿仅写入本机。另一步审核确认后才写入对端待审收件箱。",
            )}
          >
            <Row
              title={
                parent
                  ? t("Reply to reviewed message", "回复已审核消息")
                  : t("Message text", "消息文本")
              }
              subtitle={
                parent ??
                `${state.local_host}/${state.local_alias} → ${state.peer_host}/${state.peer_alias}`
              }
              below={
                <textarea
                  aria-label={t("Message text", "消息文本")}
                  value={text}
                  rows={5}
                  onChange={(e) => setText(e.target.value)}
                  style={{ width: "100%", resize: "vertical", padding: 8 }}
                />
              }
            >
              <Button
                disabled={
                  busy ||
                  !text.trim() ||
                  new TextEncoder().encode(text).length > 8192
                }
                onClick={() => void call("stage", { text, reply_to: parent })}
              >
                {t("Prepare", "准备草稿")}
              </Button>
            </Row>
          </Section>
          <Section
            title={t(
              "Pending and recently reviewed messages",
              "待审与近期消息",
            )}
          >
            {(state.rows ?? []).length === 0 && (
              <Row title={t("No fresh messages", "没有有效期内的消息")} />
            )}
            {(state.rows ?? []).map((entry) => {
              const e = entry.envelope;
              return (
                <Row
                  key={`${entry.direction}:${e.msg_id}`}
                  title={`${e.from_host}/${e.from_alias} → ${e.to_host}/${e.to_alias}`}
                  subtitle={`${e.msg_id}${e.reply_to ? ` · reply to ${e.reply_to}` : ""}${entry.agent_origin ? ` · ${t("Local initiating session", "本机发起会话")}: ${entry.agent_origin.client}/${entry.agent_origin.session_id}` : ""}`}
                  tag={
                    <Pill>
                      {entry.status}
                      {entry.native_status ? ` · ${entry.native_status}` : ""}
                    </Pill>
                  }
                  below={
                    <pre
                      style={{
                        whiteSpace: "pre-wrap",
                        overflowWrap: "anywhere",
                        margin: 0,
                      }}
                    >
                      {e.text}
                    </pre>
                  }
                >
                  {entry.direction === "inbound" &&
                    entry.status === "accepted" &&
                    state.approved_target &&
                    !entry.native_status && (
                      <Button
                        variant="outline"
                        disabled={busy}
                        onClick={() => void prepareNative(entry)}
                      >
                        {t("Review local handoff", "审核本机接续")}
                      </Button>
                    )}
                  {entry.native_status === "native_unknown" &&
                    state.approved_target?.client === "codex" && (
                      <Button
                        variant="outline"
                        disabled={busy}
                        onClick={() =>
                          void call("recover_native_receipt", {
                            id: e.msg_id,
                            sig: e.sig,
                          })
                        }
                      >
                        {t("Read existing receipt", "读取已有回执")}
                      </Button>
                    )}
                  {entry.status === "pending" && (
                    <Button disabled={busy} onClick={() => setReview(entry)}>
                      {t("Review", "审核")}
                    </Button>
                  )}
                  {entry.direction === "inbound" &&
                    entry.status === "accepted" && (
                      <Button
                        variant="outline"
                        disabled={busy}
                        onClick={() => {
                          setParent(e.msg_id);
                          setText("");
                        }}
                      >
                        {t("Draft reply", "准备回复")}
                      </Button>
                    )}
                </Row>
              );
            })}
          </Section>
          {nativeReview && (
            <Section
              title={t("Confirm this exact local handoff", "确认此次本机接续")}
              footer={t(
                "A separate native confirmation is required. A queued result is not agent consumption; a prepared file requires manual action.",
                "还需要一次原生确认。已入队不代表代理已处理；本机资料需要人工操作。",
              )}
            >
              <Row
                title={`${nativeReview.target.client} / ${nativeReview.target.session_id}`}
                subtitle={`Thread: ${nativeReview.target.thread_id} · ${nativeReview.from_host}/${nativeReview.from_alias}`}
                below={
                  <pre
                    style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}
                  >
                    {nativeReview.exact_text}
                  </pre>
                }
              >
                <Button
                  variant="outline"
                  disabled={busy}
                  onClick={() => setNativeReview(null)}
                >
                  {t("Cancel", "取消")}
                </Button>
                <Button
                  disabled={busy}
                  onClick={() =>
                    void call("confirm_native_delivery", {
                      id: nativeReview.id,
                      sig: nativeReview.sig,
                    })
                  }
                >
                  {t("Confirm local handoff", "确认本机接续")}
                </Button>
              </Row>
            </Section>
          )}
          {review && (
            <Section
              title={
                review.direction === "outbound"
                  ? t(
                      "Confirm publishing this exact message",
                      "确认发布此条消息",
                    )
                  : t(
                      "Confirm reviewing this exact message",
                      "确认审核此条消息",
                    )
              }
              footer={t(
                "This is a message-box action, not an agent command. No tool calls or automatic delivery to a live session.",
                "这是消息箱操作，不是代理指令。不调用工具，不自动投递到运行中会话。",
              )}
            >
              <Row
                title={`${review.envelope.from_host}/${review.envelope.from_alias} → ${review.envelope.to_host}/${review.envelope.to_alias}`}
                subtitle={`${review.envelope.msg_id}${review.agent_origin ? ` · ${t("Local initiating session", "本机发起会话")}: ${review.agent_origin.client}/${review.agent_origin.session_id}` : ""}`}
                below={
                  <pre
                    style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}
                  >
                    {review.envelope.text}
                  </pre>
                }
              >
                <Button
                  variant="outline"
                  disabled={busy}
                  onClick={() => setReview(null)}
                >
                  {t("Cancel", "取消")}
                </Button>
                {review.direction === "inbound" && (
                  <Button
                    variant="outline"
                    disabled={busy}
                    onClick={() =>
                      void call("reject", {
                        id: review.envelope.msg_id,
                        sig: review.envelope.sig,
                      })
                    }
                  >
                    {t("Reject", "拒绝")}
                  </Button>
                )}
                <Button
                  disabled={busy}
                  onClick={() =>
                    void call(
                      review.direction === "outbound" ? "publish" : "review",
                      { id: review.envelope.msg_id, sig: review.envelope.sig },
                    )
                  }
                >
                  {review.direction === "outbound"
                    ? t("Publish reviewed message", "发布已审核消息")
                    : t("Mark reviewed", "标记为已审核")}
                </Button>
              </Row>
            </Section>
          )}
        </>
      )}
    </Page>
  );
}
