import type { SessionMessage, SessionMeta } from "@/types";
import {
  getSessionKey,
  getSessionLineageKey,
  isReviewSession,
  type SessionLineage,
} from "../utils";
import type { SessionTurn, ToolStep } from "./turns";

/**
 * 一个 guardian 文件可能包含同一父线程多个分段的审核。
 * 读取全部直属审核日志，等解析出每条动作后再按父 turn / 请求时间划分。
 */
export const guardianSessionsFor = (
  parent: SessionMeta,
  lineage: SessionLineage,
): SessionMeta[] =>
  (lineage.children.get(getSessionLineageKey(parent)) ?? []).filter(
    isReviewSession,
  );

/** Codex guardian 审核结论：放行或拦截。 */
export type ReviewOutcome = "allow" | "deny" | "unknown";

export interface SecurityReview {
  /** 审核记录在当前阅读页内的稳定 key。 */
  key: string;
  /** guardian 会话 ID。 */
  sessionId: string;
  /** 触发审核的父会话 turn。 */
  parentTurnId?: string;
  /** 动作对象自带的工具调用 ID（若有）。 */
  callId?: string;
  /** guardian 收到审核请求的时间戳（毫秒），用于和工具执行窗口 `[callTs, resultTs]` 配对。 */
  requestedAt?: number;
  /** 被审核动作的命令/补丁等文本，用于和父会话工具步骤配对。 */
  signature: string;
  /** 动作里的辅助上下文（如 justification / cwd），用于并行同名命令消歧。 */
  contextClues?: string[];
  outcome: ReviewOutcome;
  rationale?: string;
  riskLevel?: string;
  userAuthorization?: string;
}

export interface ReviewAssignment {
  /** 工具步骤 ID → 唯一配对上的审核记录 */
  byStep: Map<string, SecurityReview[]>;
  /** 无法唯一配对到具体工具步骤的审核记录（展示为「未关联」） */
  unmatched: SecurityReview[];
}

const ACTION_MARKER = "Planned action JSON:";
const ACTION_END = ">>> APPROVAL REQUEST END";

const messageText = (message: SessionMessage) => {
  const parts =
    message.blocks
      ?.filter((block) => block.type === "text")
      .map((block) => block.text) ?? [];
  return parts.length > 0 ? parts.join("\n") : (message.content ?? "");
};

/** 取出 guardian 用户消息里 `Planned action JSON:` 后面的动作对象。 */
const parseAction = (text: string): unknown => {
  const start = text.lastIndexOf(ACTION_MARKER);
  if (start < 0) return undefined;
  const end = text.indexOf(ACTION_END, start);
  const body = text
    .slice(start + ACTION_MARKER.length, end < 0 ? undefined : end)
    .trim();
  try {
    return JSON.parse(body) as unknown;
  } catch {
    return undefined;
  }
};

type ActionShape = {
  call_id?: unknown;
  callId?: unknown;
  tool_call_id?: unknown;
  toolCallId?: unknown;
  justification?: unknown;
  cwd?: unknown;
  command?: unknown;
  patch?: unknown;
  chars?: unknown;
  original_command?: unknown;
  arguments?: unknown;
};

/** 取出动作对象里可靠的工具调用 ID（若有）。 */
export const reviewCallId = (action: unknown): string | undefined => {
  if (!action || typeof action !== "object") return undefined;
  const value = action as ActionShape;
  for (const candidate of [
    value.call_id,
    value.callId,
    value.tool_call_id,
    value.toolCallId,
  ]) {
    if (typeof candidate === "string" && candidate.trim()) {
      return candidate.trim();
    }
  }
  return undefined;
};

/** 取出动作里的辅助上下文（justification / cwd），用于并行同命令消歧。 */
const reviewContextClues = (action: unknown): string[] | undefined => {
  if (!action || typeof action !== "object") return undefined;
  const value = action as ActionShape;
  const clues = [value.justification, value.cwd]
    .filter((item): item is string => typeof item === "string")
    .map((item) => item.trim())
    .filter(Boolean);
  return clues.length > 0 ? clues : undefined;
};

/** 审核动作的可匹配文本：shell 取实际命令，补丁取补丁正文。 */
export const reviewSignature = (action: unknown): string => {
  if (!action || typeof action !== "object") return "";
  const value = action as ActionShape;
  if (Array.isArray(value.command)) {
    const commands = value.command.filter(
      (item): item is string => typeof item === "string",
    );
    const flag = commands.findIndex((item) =>
      ["-Command", "-c", "/c", "-lc"].includes(item),
    );
    if (flag >= 0 && flag + 1 < commands.length) {
      return commands.slice(flag + 1).join(" ").trim();
    }
    return commands.at(-1)?.trim() ?? "";
  }
  if (typeof value.command === "string") return value.command.trim();
  if (typeof value.patch === "string") return value.patch.trim();
  if (value.arguments && typeof value.arguments === "object") {
    const args = value.arguments as Record<string, unknown>;
    for (const key of ["code", "cmd", "command", "script"]) {
      if (typeof args[key] === "string") return args[key].trim();
    }
    return JSON.stringify(args);
  }
  if (typeof value.original_command === "string") {
    return value.original_command.trim();
  }
  if (typeof value.chars === "string") return value.chars.trim();
  return "";
};

/** 审核结论是末尾一段 JSON；只接受带 outcome 的对象。 */
const parseVerdict = (text: string) => {
  const trimmed = text.trim();
  const start = trimmed.indexOf("{");
  const end = trimmed.lastIndexOf("}");
  if (start < 0 || end <= start) return undefined;
  try {
    const value = JSON.parse(trimmed.slice(start, end + 1)) as Record<
      string,
      unknown
    >;
    if (typeof value.outcome !== "string") return undefined;
    return value;
  } catch {
    return undefined;
  }
};

/**
 * 从 guardian 会话消息里还原每次审核：用户消息带被审核动作，随后的助手消息
 * 给出 `{outcome, rationale, risk_level, user_authorization}`。
 */
export function parseGuardianReviews(
  session: SessionMeta,
  messages: SessionMessage[],
): SecurityReview[] {
  const reviews: SecurityReview[] = [];
  let pending:
    | {
        action: unknown;
        parentTurnId?: string;
        requestedAt?: number;
        seq: number;
      }
    | undefined;
  let seq = 0;
  for (const message of messages) {
    const text = messageText(message);
    if (message.role === "user") {
      const action = parseAction(text);
      if (action !== undefined) {
        pending = {
          action,
          parentTurnId: message.parentTurnId,
          requestedAt: message.ts,
          seq: seq++,
        };
      }
      continue;
    }
    if (!pending) continue;
    const verdict = parseVerdict(text);
    if (!verdict) continue;
    const outcome =
      verdict.outcome === "allow"
        ? "allow"
        : verdict.outcome === "deny"
          ? "deny"
          : "unknown";
    reviews.push({
      key: `${getSessionKey(session)}:${pending.seq}`,
      sessionId: session.sessionId,
      parentTurnId: pending.parentTurnId ?? message.parentTurnId,
      callId: reviewCallId(pending.action),
      requestedAt: pending.requestedAt,
      signature: reviewSignature(pending.action),
      contextClues: reviewContextClues(pending.action),
      outcome,
      rationale:
        typeof verdict.rationale === "string" ? verdict.rationale : undefined,
      riskLevel:
        typeof verdict.risk_level === "string" ? verdict.risk_level : undefined,
      userAuthorization:
        typeof verdict.user_authorization === "string"
          ? verdict.user_authorization
          : undefined,
    });
    pending = undefined;
  }
  return reviews;
}

/**
 * 父会话工具行里展示的文本可能只是前 400 字的预览，而且 Codex `exec` 外面还包着
 * JS。去掉转义和空白后，用审核命令的前缀做包含匹配。
 */
const normalize = (text: string) =>
  text
    .replace(/\\r/g, "\r")
    .replace(/\\n/g, "\n")
    .replace(/\\t/g, "\t")
    .replace(/\\"/g, '"')
    .replace(/\\\\/g, "\\")
    .replace(/\s+/g, "");

const probePrefixes = (signature: string) => {
  const normalized = normalize(signature);
  if (normalized.length < 6) return [];
  const sizes = [240, 120, 60];
  return [...new Set(sizes.map((size) => normalized.slice(0, size)))]
    .filter((probe) => probe.length >= 6)
    .sort((a, b) => b.length - a.length);
};

const probeMatchLength = (stepText: string, signature: string) =>
  probePrefixes(signature).reduce(
    (longest, probe) =>
      stepText.includes(probe) ? Math.max(longest, probe.length) : longest,
    0,
  );

const contextClueScore = (stepText: string, clues?: string[]) =>
  clues?.reduce(
    (sum, clue) => sum + probeMatchLength(stepText, clue),
    0,
  ) ?? 0;

const REJECTED = /Rejected\(|unacceptable risk|This action was rejected/i;
const RUNNING_CELL = /Script running with cell ID\s+([^\s'"]+)/i;
const WAIT_CELL_ID = /["']?cell_id["']?\s*[:=]\s*["']([^"']+)["']/i;

interface IndexedToolStep {
  id: string;
  rawName: string;
  callId?: string;
  turnId?: string;
  callTs?: number;
  endTs?: number;
  text: string;
  rejected: boolean;
}

export interface AssignReviewsOptions {
  /** 当前阅读的只是同 sessionId 多段 rollout 中的一段（忽略属于其他分段的审核） */
  hasSiblingSegments?: boolean;
}

const narrowByBestScore = (
  candidates: IndexedToolStep[],
  scoreOf: (step: IndexedToolStep) => number,
  requirePositive: boolean,
): IndexedToolStep[] => {
  const scored = candidates.map((step) => ({ step, score: scoreOf(step) }));
  const best = Math.max(0, ...scored.map((entry) => entry.score));
  if (best === 0) return requirePositive ? [] : candidates;
  return scored
    .filter((entry) => entry.score === best)
    .map((entry) => entry.step);
};

const narrowByOutcome = (
  candidates: IndexedToolStep[],
  outcome: ReviewOutcome,
): IndexedToolStep[] => {
  if (candidates.length <= 1) return candidates;
  if (outcome === "deny") {
    const rejected = candidates.filter((step) => step.rejected);
    if (rejected.length > 0) return rejected;
  } else if (outcome === "allow") {
    const nonRejected = candidates.filter((step) => !step.rejected);
    if (nonRejected.length > 0) return nonRejected;
  }
  return candidates;
};

const flattenToolSteps = (turn: SessionTurn): ToolStep[] =>
  turn.steps.flatMap((step) =>
    step.kind === "tool"
      ? [step]
      : step.kind === "merged"
        ? step.children
        : [],
  );

/**
 * 把审核记录配到父会话的工具步骤：
 * 1. 有可靠 `callId` 时只按 `callId` 精确配对（找不到或不唯一则记为「未关联」）；
 * 2. 限定在 guardian 记录的父 turn 内；若父会话已有 turnId 且对应 turn 内无步骤，
 *    不跨 turn 猜测；
 * 3. 优先按工具执行时间窗口 `[callTs, resultTs]` 精确框住审核请求时间 `requestedAt`
 *    （Codex 在工具调用执行并等待审批期间发出审核请求，可覆盖被预览截断的长 `exec` 脚本）；
 *    若同一毫秒窗口内有多个并行调用，再依次用命令前缀、上下文（justification/cwd）和
 *    `Rejected(...)` 一致性消歧；
 * 4. 没有可用时间窗口时退回严格命令前缀匹配（要求真正命中且唯一）；
 * 5. 只有命中唯一时才挂到对应步骤，其余一律放入 `unmatched` 展示为「未关联」，
 *    绝不按顺序硬挂到无关命令。
 */
export function assignReviews(
  turns: SessionTurn[],
  messages: SessionMessage[],
  reviews: SecurityReview[],
  options: AssignReviewsOptions = {},
): ReviewAssignment {
  const byStep = new Map<string, SecurityReview[]>();
  const unmatched: SecurityReview[] = [];
  if (reviews.length === 0) return { byStep, unmatched };
  const cellOwners = new Map<string, IndexedToolStep>();
  const steps: IndexedToolStep[] = turns.flatMap((turn) =>
    flattenToolSteps(turn)
      // 合并阅读时，子代理可能复用父会话的 callId，不能参与父级审核配对。
      .filter(
        (step) => Boolean(step.call) && !messages[step.messageIndex]?.sourcePath,
      )
      .map((step) => {
        const rawName = step.call?.rawName ?? "";
        const resultPreview = step.result?.preview ?? "";
        const resultTs =
          step.resultMessageIndex !== undefined
            ? messages[step.resultMessageIndex]?.ts
            : undefined;
        const indexed: IndexedToolStep = {
          id: step.id,
          rawName,
          callId: step.call?.id?.trim() || undefined,
          turnId: messages[step.messageIndex]?.turnId,
          callTs: messages[step.messageIndex]?.ts,
          endTs: resultTs,
          text: normalize(
            [
              rawName,
              step.call?.title ?? "",
              step.call?.inputPreview ?? "",
            ].join("\n"),
          ),
          rejected: REJECTED.test(resultPreview),
        };
        if (rawName === "exec") {
          const running = RUNNING_CELL.exec(resultPreview);
          if (running?.[1]) {
            cellOwners.set(running[1], indexed);
          }
        } else if (rawName === "wait" && resultTs !== undefined) {
          const waited = WAIT_CELL_ID.exec(step.call?.inputPreview ?? "");
          const owner = waited?.[1] ? cellOwners.get(waited[1]) : undefined;
          if (owner && (owner.endTs === undefined || resultTs > owner.endTs)) {
            owner.endTs = resultTs;
          }
        }
        return indexed;
      }),
  );
  const turnIds = new Set<string>();
  const hasTurnIds = steps.some((step) => Boolean(step.turnId));
  let segmentStartTs: number | undefined;
  let segmentEndTs: number | undefined;
  for (const message of messages) {
    if (message.sourcePath) continue;
    if (message.turnId) turnIds.add(message.turnId);
    if (message.ts === undefined) continue;
    segmentStartTs =
      segmentStartTs === undefined
        ? message.ts
        : Math.min(segmentStartTs, message.ts);
    segmentEndTs =
      segmentEndTs === undefined
        ? message.ts
        : Math.max(segmentEndTs, message.ts);
  }

  const belongsToOtherSegment = (review: SecurityReview) => {
    if (!options.hasSiblingSegments) return false;
    if (review.parentTurnId && turnIds.size > 0) {
      return !turnIds.has(review.parentTurnId);
    }
    if (
      review.requestedAt !== undefined &&
      segmentStartTs !== undefined &&
      segmentEndTs !== undefined
    ) {
      return (
        review.requestedAt < segmentStartTs || review.requestedAt > segmentEndTs
      );
    }
    // 父会话尚未加载时，不能把整份共享日志暂时当成本段的未关联审核。
    return steps.length === 0;
  };

  const attach = (stepId: string, review: SecurityReview) => {
    const entries = byStep.get(stepId);
    if (entries) entries.push(review);
    else byStep.set(stepId, [review]);
  };

  for (const review of reviews) {
    // 先判断分段再查 callId，避免其他分段的同名调用覆盖本段的结论。
    if (belongsToOtherSegment(review)) continue;
    if (review.callId) {
      let idMatches = steps.filter((step) => step.callId === review.callId);
      if (idMatches.length > 1 && review.parentTurnId) {
        const sameTurn = idMatches.filter(
          (step) => step.turnId === review.parentTurnId,
        );
        if (sameTurn.length > 0) idMatches = sameTurn;
      }
      if (idMatches.length === 1) attach(idMatches[0].id, review);
      else unmatched.push(review);
      continue;
    }

    const scoped =
      review.parentTurnId && hasTurnIds
        ? steps.filter((step) => step.turnId === review.parentTurnId)
        : steps;
    if (scoped.length === 0) {
      unmatched.push(review);
      continue;
    }

    const allBracketed =
      review.requestedAt !== undefined
        ? scoped.filter(
            (step) =>
              step.callTs !== undefined &&
              step.endTs !== undefined &&
              step.callTs <= review.requestedAt! &&
              review.requestedAt! <= step.endTs,
          )
        : [];
    // Background `exec` cells run across subsequent `wait` calls; prefer the owning
    // tool call over `wait` when both cover `requestedAt`.
    const nonWaitBracketed = allBracketed.filter(
      (step) => step.rawName !== "wait",
    );
    const bracketed =
      nonWaitBracketed.length > 0 ? nonWaitBracketed : allBracketed;

    let top: IndexedToolStep[];
    if (bracketed.length > 0) {
      top = bracketed;
      if (top.length > 1) {
        top = narrowByBestScore(
          top,
          (step) => probeMatchLength(step.text, review.signature),
          false,
        );
      }
      if (top.length > 1) {
        top = narrowByBestScore(
          top,
          (step) => contextClueScore(step.text, review.contextClues),
          false,
        );
      }
      top = narrowByOutcome(top, review.outcome);
    } else {
      top = narrowByBestScore(
        scoped,
        (step) => probeMatchLength(step.text, review.signature),
        true,
      );
      if (top.length > 1) {
        top = narrowByBestScore(
          top,
          (step) => contextClueScore(step.text, review.contextClues),
          false,
        );
      }
      top = narrowByOutcome(top, review.outcome);
    }

    if (top.length === 1) attach(top[0].id, review);
    else unmatched.push(review);
  }
  return { byStep, unmatched };
}

export interface ReviewSummary {
  outcome: ReviewOutcome;
  reviews: SecurityReview[];
}

/** 一个步骤上可能有多条审核记录；只要有一条拦截，整体就显示拦截。 */
export const summarizeReviews = (reviews: SecurityReview[]): ReviewSummary => ({
  outcome: reviews.some((review) => review.outcome === "deny")
    ? "deny"
    : reviews.every((review) => review.outcome === "allow")
      ? "allow"
      : "unknown",
  reviews,
});

/** 合并同一动作的重复审核（guardian 可能对重试/并行动作重复出结论）。 */
export const uniqueReviews = (reviews: SecurityReview[]) => {
  const seen = new Set<string>();
  return reviews.filter((review) => {
    const key = [
      review.outcome,
      review.rationale ?? "",
      review.riskLevel ?? "",
      review.userAuthorization ?? "",
      review.callId ?? "",
      review.signature,
    ].join("\u0000");
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
};

/** 详情区显示被审核命令的首行，便于区分同一个 exec 里的多条动作。 */
export const reviewSignaturePreview = (signature: string) => {
  const line = signature.split(/\r?\n/).find((value) => value.trim()) ?? "";
  return line.length > 160 ? `${line.slice(0, 160)}…` : line;
};
