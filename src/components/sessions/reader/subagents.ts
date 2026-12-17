import type { SessionBlock, SessionMessage, SessionMeta } from "@/types";
import { getSessionKey, getSessionLineageKey, getSubagentLabel } from "../utils";
import { messageGroups, type SessionTurn, type ToolStep } from "./turns";

/** 合并到父会话阅读页的一份子代理会话。 */
export interface SubagentTranscript {
  session: SessionMeta;
  messages: SessionMessage[];
}

/** Keep the logical agent count separate from the files that make up its transcript. */
export function groupSubagentSegments(subagents: SessionMeta[]) {
  const groups = new Map<string, SessionMeta[]>();
  for (const agent of subagents) {
    const key = getSessionLineageKey(agent);
    const group = groups.get(key);
    if (group) group.push(agent);
    else groups.set(key, [agent]);
  }
  for (const group of groups.values()) {
    group.sort((a, b) =>
      (a.createdAt ?? Infinity) - (b.createdAt ?? Infinity) ||
      getSessionKey(a).localeCompare(getSessionKey(b)),
    );
  }
  return [...groups.values()];
}

export const segmentLabel = (child: SessionMeta, index: number, count: number) =>
  getSubagentLabel(child) + (count > 1 ? ` (${index + 1}/${count})` : "");

const isInitialization = (message: SessionMessage) => {
  const id = message.id ?? "";
  return (
    id.endsWith(":initialization") ||
    (message.role === "system" && id.includes("initialization"))
  );
};

const startTime = (messages: SessionMessage[], session: SessionMeta) =>
  messages.find((message) => message.ts !== undefined)?.ts ?? session.createdAt;

const withSource = (
  messages: SessionMessage[],
  session: SessionMeta,
  scope: string,
): SessionMessage[] =>
  messages
    .filter((message) => !isInitialization(message))
    .map((message) => ({
      ...message,
      // Version groups and tool/turn ids can repeat in a continuation file.
      // Calls are paired within a turn, so distinct turn keys isolate them too.
      versionGroup: message.versionGroup
        ? `sub:${scope}:${message.versionGroup}`
        : undefined,
      // Antigravity subagents have no user turns, so they need a stable synthetic
      // turn id or their steps would be folded into the parent's last turn.
      turnId: message.turnId
        ? `sub:${scope}:${message.turnId}`
        : `sub:${scope}:all`,
      sourcePath: session.sourcePath,
    }));

const withHeader = (messages: SessionMessage[], label: string) => {
  if (messages.length === 0) return messages;
  const event: SessionBlock = { type: "event", kind: "sub_agent", text: label };
  const first = messages[0];
  if (first.blocks && first.blocks.length > 0) {
    messages[0] = { ...first, blocks: [event, ...first.blocks] };
  } else {
    messages.unshift({
      role: "system",
      turnId: first.turnId,
      ts: first.ts,
      sourcePath: first.sourcePath,
      content: "",
      blocks: [event],
    });
  }
  return messages;
};

/** 子代理消息插入到父会话中“子代理开始时间”所在轮之后。 */
const insertionIndex = (
  parentLength: number,
  groups: ReturnType<typeof messageGroups>,
  parent: SessionMessage[],
  start: number | undefined,
) => {
  if (start === undefined) return parentLength;
  let index: number | undefined;
  for (const group of groups) {
    let ts: number | undefined;
    for (let i = group.start; i <= group.end; i += 1) {
      if (parent[i]?.ts !== undefined) {
        ts = parent[i].ts;
        break;
      }
    }
    if (ts === undefined) continue;
    if (ts <= start) index = group.end + 1;
    else break;
  }
  return index ?? parentLength;
};

/**
 * 把子代理会话按开始时间并入父会话消息流。
 * - 子代理的初始化提示词不展示（父会话的初始化仍保留）。
 * - 每条子代理消息带上来源路径，块全文/图片仍从原文件读取。
 * - 子代理标题以 `sub_agent` 事件放在该会话第一轮之前。
 */
export function mergeSubagentMessages(
  parent: SessionMessage[],
  subagents: SubagentTranscript[],
): SessionMessage[] {
  const files = new Map(
    subagents.filter(({ session }) => session.sourcePath)
      .map(({ session, messages }) => [getSessionKey(session), { session, messages }] as const),
  );
  const agentGroups = groupSubagentSegments([...files.values()].map(({ session }) => session));
  const segments = agentGroups
    .flatMap((group) => group.map((session, index) => {
      const key = getSessionKey(session);
      const scope = group.length > 1 ? key : session.sessionId;
      const messages = withSource(files.get(key)!.messages, session, scope);
      return {
        start: startTime(messages, session),
        messages: withHeader(messages, segmentLabel(session, index, group.length)),
      };
    }))
    .filter((segment) => segment.messages.length > 0)
    .sort((a, b) => (a.start ?? Infinity) - (b.start ?? Infinity));

  if (segments.length === 0) return parent;

  const groups = messageGroups(parent);
  const inserts = new Map<number, SessionMessage[]>();
  for (const segment of segments) {
    const at = insertionIndex(parent.length, groups, parent, segment.start);
    const entries = inserts.get(at);
    if (entries) entries.push(...segment.messages);
    else inserts.set(at, [...segment.messages]);
  }

  const messages: SessionMessage[] = [];
  for (let i = 0; i <= parent.length; i += 1) {
    const inserted = inserts.get(i);
    if (inserted) messages.push(...inserted);
    if (i < parent.length) messages.push(parent[i]);
  }
  return messages;
}

export interface SubagentAssignment {
  /** invoke_subagent 工具步骤 → 对应子代理 */
  byStep: Map<string, SessionMeta>;
  /** 轮次下标 → 该轮子代理数量 */
  counts: Map<number, number>;
}

/**
 * 把子代理分配到父会话轮次：
 * - 优先按 invoke_subagent 步骤顺序配对；
 * - 剩余子代理按 createdAt 落到开始时间不晚于它的最后一轮（Codex 没有显式调用步骤）。
 */
export function assignSubagents(
  turns: SessionTurn[],
  subagents: SessionMeta[],
): SubagentAssignment {
  const byStep = new Map<string, SessionMeta>();
  const counts = new Map<number, number>();
  if (subagents.length === 0) return { byStep, counts };
  const parents = turns.filter((turn) => !turn.sourcePath);
  const calls: { step: ToolStep; turn: number }[] = [];
  for (const turn of parents) {
    for (const step of turn.steps) {
      if (
        step.kind === "tool" &&
        step.call &&
        /subagent/i.test(step.call.rawName)
      ) {
        calls.push({ step, turn: turn.index });
      }
    }
  }
  calls.sort((a, b) => a.step.messageIndex - b.step.messageIndex);
  const children = groupSubagentSegments(subagents).map((group) => group[0]).sort(
    (a, b) =>
      (a.createdAt ?? Number.MAX_SAFE_INTEGER) -
      (b.createdAt ?? Number.MAX_SAFE_INTEGER),
  );
  const bump = (turn: number) =>
    counts.set(turn, (counts.get(turn) ?? 0) + 1);
  children.slice(0, calls.length).forEach((child, index) => {
    byStep.set(calls[index].step.id, child);
    bump(calls[index].turn);
  });
  for (const child of children.slice(calls.length)) {
    const start = child.createdAt;
    let turn = parents[0]?.index;
    if (start === undefined) {
      turn = parents[parents.length - 1]?.index;
    } else {
      for (const candidate of parents) {
        if (candidate.ts === undefined || candidate.ts > start) break;
        turn = candidate.index;
      }
    }
    if (turn !== undefined) bump(turn);
  }
  return { byStep, counts };
}
