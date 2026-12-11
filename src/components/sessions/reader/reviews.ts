import type { SessionMessage, SessionMeta } from "@/types";
import type { SessionTurn, ToolStep } from "./turns";

/** Codex guardian 审核结论：放行或拦截。 */
export type ReviewOutcome = "allow" | "deny" | "unknown";

export interface SecurityReview {
  /** 审核记录在当前阅读页内的稳定 key。 */
  key: string;
  /** guardian 会话 ID。 */
  sessionId: string;
  /** 触发审核的父会话 turn。 */
  parentTurnId?: string;
  /** 被审核动作的命令/补丁等文本，用于和父会话工具步骤配对。 */
  signature: string;
  outcome: ReviewOutcome;
  rationale?: string;
  riskLevel?: string;
  userAuthorization?: string;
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
  command?: unknown;
  patch?: unknown;
  chars?: unknown;
  original_command?: unknown;
  arguments?: unknown;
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
    | { action: unknown; parentTurnId?: string; seq: number }
    | undefined;
  let seq = 0;
  for (const message of messages) {
    const text = messageText(message);
    if (message.role === "user") {
      const action = parseAction(text);
      if (action !== undefined) {
        pending = { action, parentTurnId: message.parentTurnId, seq: seq++ };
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
      key: `${session.providerId}:${session.sessionId}:${pending.seq}`,
      sessionId: session.sessionId,
      parentTurnId: pending.parentTurnId ?? message.parentTurnId,
      signature: reviewSignature(pending.action),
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

const REJECTED = /Rejected\(|unacceptable risk|This action was rejected/i;

/**
 * 把审核记录配到父会话的工具步骤：
 * 1. 优先限定在 guardian 记录的父 turn 内；
 * 2. 用被审核命令的前缀匹配调用参数，匹配越长越可信；
 * 3. 拦截结论额外匹配输出里带 `Rejected(...)` 的调用，避免同 turn 内两条
 *    相似命令（例如带不带 `--force` 的清理脚本）配错；
 * 4. 同一个 `exec` 可能包含多条被审核命令，允许一个步骤挂多条审核记录；
 * 5. 匹配不到时按顺序取下一个未配对的步骤。
 */
export function assignReviews(
  turns: SessionTurn[],
  messages: SessionMessage[],
  reviews: SecurityReview[],
): Map<string, SecurityReview[]> {
  const byStep = new Map<string, SecurityReview[]>();
  if (reviews.length === 0) return byStep;
  const steps = turns.flatMap((turn) =>
    turn.steps
      .filter(
        (step): step is ToolStep => step.kind === "tool" && Boolean(step.call),
      )
      .map((step) => ({
        id: step.id,
        turnId: messages[step.messageIndex]?.turnId,
        text: normalize(
          [
            step.call?.rawName ?? "",
            step.call?.title ?? "",
            step.call?.inputPreview ?? "",
          ].join("\n"),
        ),
        resultText: step.result?.preview ?? "",
        used: false,
      })),
  );
  if (steps.length === 0) return byStep;
  for (const review of reviews) {
    const inTurn = review.parentTurnId
      ? steps.filter((step) => step.turnId === review.parentTurnId)
      : [];
    const scoped = inTurn.length > 0 ? inTurn : steps;
    const scored = scoped.map((step) => {
      const rejected = REJECTED.test(step.resultText);
      let score = probeMatchLength(step.text, review.signature);
      if (review.outcome === "deny" && rejected) score += 100_000;
      if (review.outcome === "allow" && rejected) score -= 100_000;
      return { step, score };
    });
    const positive = scored.filter((entry) => entry.score > 0);
    const unusedPositive = positive.filter((entry) => !entry.step.used);
    // A repeated review for the same step shares it instead of stealing another
    // step with a similar command.
    const match =
      (unusedPositive.length > 0 ? unusedPositive : positive).sort(
        (a, b) => b.score - a.score,
      )[0]?.step ??
      scoped.find((step) => !step.used) ??
      scored[0]?.step;
    if (!match) continue;
    match.used = true;
    const entries = byStep.get(match.id);
    if (entries) entries.push(review);
    else byStep.set(match.id, [review]);
  }
  return byStep;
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
