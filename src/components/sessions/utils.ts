import type { ReactNode } from "react";
import { createElement } from "react";
import type { AppId } from "@/lib/api";
import type { SessionKind, SessionMeta } from "@/types";

export const UNKNOWN_PROJECT_DIR_KEY = "__unknown_project_dir__";

/** 会话来源（Claude Desktop 没有自己的会话记录，用 Claude Code 的）。 */
export const SESSION_APP_IDS = [
  "claude",
  "codex",
  "opencode",
  "dsh",
  "cherry",
  "lmstudio",
  "hermes",
  "gemini",
  "antigravity",
  "pi",
  "grokbuild",
  "openclaw",
  "mcode",
] as const satisfies readonly AppId[];

export type SessionAppId = (typeof SESSION_APP_IDS)[number];

export const isSessionAppId = (value: string): value is SessionAppId =>
  (SESSION_APP_IDS as readonly string[]).includes(value);

/** 「会话记录在哪里」对话框：各来源的默认位置（改过配置目录的按改过的读）。 */
export const SESSION_SOURCE_PATHS: Record<SessionAppId, string[]> = {
  claude: ["~/.claude/projects"],
  codex: ["~/.codex/sessions", "~/.codex/archived_sessions"],
  gemini: ["~/.gemini/tmp/<project>/chats"],
  antigravity: ["~/.gemini/antigravity/conversations/*.db"],
  grokbuild: ["~/.grok/sessions", "~/.grok/archived_sessions"],
  opencode: ["~/.local/share/opencode"],
  dsh: ["$DSH_HOME/sessions", "~/.dsh/sessions"],
  cherry: ["%APPDATA%/CherryStudio/Data/cherrystudio.sqlite"],
  lmstudio: ["~/.lmstudio/conversations"],
  openclaw: ["~/.openclaw/agents/<agent>/sessions"],
  hermes: ["~/.hermes/state.db", "~/.hermes/sessions"],
  pi: ["~/.pi/agent/sessions"],
  mcode: ["~/.minimax"],
};

/** MiniMax Code 的会话只能在 MiniMax Code 里删（后端也会拒绝）。 */
export const canDeleteSession = (session: SessionMeta) =>
  Boolean(session.sourcePath) && session.canDelete === true;

export interface SessionProjectGroup {
  key: string;
  projectDir: string | null;
  label: string;
  sessions: SessionMeta[];
  latest: number;
}

export type SessionTimeBucket = "today" | "yesterday" | "thisWeek" | "earlier";

export interface SessionTimeGroup {
  bucket: SessionTimeBucket;
  sessions: SessionMeta[];
}

export const getSessionKey = (session: SessionMeta) =>
  `${session.providerId}:${session.sessionId}:${session.sourcePath ?? ""}`;

/** 会话在父子关系里的稳定标识：同一应用内 sessionId 唯一。 */
export const getSessionLineageKey = (session: SessionMeta) =>
  `${session.providerId}:${session.sessionId}`;

/** 会话类型；旧后端没有 sessionKind 时按父会话和 guardian 标签推断。 */
export const getSessionKind = (session: SessionMeta): SessionKind => {
  if (session.sessionKind) return session.sessionKind;
  if (session.subagentName === "guardian") return "review";
  return session.parentSessionId?.trim() ? "subagent" : "root";
};

export const isSubagentSession = (session: SessionMeta) =>
  getSessionKind(session) === "subagent";

export const isReviewSession = (session: SessionMeta) =>
  getSessionKind(session) === "review";

/** 子代理在 UI 上的名字：原生 agent 名 → 标题 → ID 前缀。 */
export const getSubagentLabel = (session: SessionMeta) =>
  session.subagentName?.trim() ||
  session.title?.trim() ||
  session.sessionId.slice(0, 8);

export interface SessionLineage {
  /** 没有父会话（或父会话不在当前列表里）的会话。 */
  roots: SessionMeta[];
  /** 直接子会话；键为 getSessionLineageKey(parent)。 */
  children: Map<string, SessionMeta[]>;
  /** 全部后代（递归），按列表原顺序。 */
  descendants: (session: SessionMeta) => SessionMeta[];
}

/** 把平铺会话列表按 parentSessionId 组装成会话树。 */
export function buildSessionLineage(sessions: SessionMeta[]): SessionLineage {
  const keys = new Set(sessions.map(getSessionLineageKey));
  const children = new Map<string, SessionMeta[]>();
  const roots: SessionMeta[] = [];
  for (const session of sessions) {
    const parent = session.parentSessionId?.trim();
    const parentKey = parent
      ? `${session.providerId}:${parent}`
      : undefined;
    if (parentKey && parentKey !== getSessionLineageKey(session) && keys.has(parentKey)) {
      const entries = children.get(parentKey);
      if (entries) entries.push(session);
      else children.set(parentKey, [session]);
    } else {
      roots.push(session);
    }
  }
  const descendants = (session: SessionMeta) => {
    const result: SessionMeta[] = [];
    // A logical thread can span several files. Keep all files, but expand
    // its children only once and never follow a cycle back to the root.
    const rootKey = getSessionLineageKey(session);
    const seenFiles = new Set<string>();
    const expanded = new Set<string>();
    const walk = (key: string) => {
      if (expanded.has(key)) return;
      expanded.add(key);
      const next = new Set<string>();
      for (const child of children.get(key) ?? []) {
        const childKey = getSessionLineageKey(child);
        const fileKey = getSessionKey(child);
        if (childKey === rootKey || seenFiles.has(fileKey)) continue;
        seenFiles.add(fileKey);
        result.push(child);
        next.add(childKey);
      }
      next.forEach(walk);
    };
    walk(rootKey);
    return result;
  };
  return { roots, children, descendants };
}

/**
 * 同一个 `(providerId, sessionId)` 可能因 Codex 续写/压缩分成多个 rollout 文件。
 * 找出同线程的所有分段（按 `createdAt` 升序）。
 */
export function getSessionSegments(
  session: SessionMeta,
  allSessions: readonly SessionMeta[],
): SessionMeta[] {
  const lineageKey = getSessionLineageKey(session);
  const segments = allSessions.filter(
    (item) => getSessionLineageKey(item) === lineageKey,
  );
  if (segments.length <= 1) return segments;
  return [...segments].sort((a, b) => {
    const diff =
      (a.createdAt ?? Number.MAX_SAFE_INTEGER) -
      (b.createdAt ?? Number.MAX_SAFE_INTEGER);
    if (diff !== 0) return diff;
    return (a.sourcePath ?? "").localeCompare(b.sourcePath ?? "");
  });
}

/**
 * 当父线程拆成多个 rollout 分段文件时，按各分段的 `[createdAt, next.createdAt)` 窗口
 * 把子会话（Guardian 审核 / 子代理）归到对应分段，避免后段打开时把前段的审核全当成「未关联」。
 */
export function filterChildrenForSegment(
  session: SessionMeta,
  allSessions: readonly SessionMeta[],
  children: readonly SessionMeta[],
): SessionMeta[] {
  if (children.length === 0) return [];
  const segments = getSessionSegments(session, allSessions);
  if (segments.length <= 1) return [...children];
  const targetKey = getSessionKey(session);
  const index = segments.findIndex((item) => getSessionKey(item) === targetKey);
  if (index < 0) return [...children];
  const start = index === 0 ? -Infinity : segments[index].createdAt;
  const end =
    index + 1 < segments.length ? segments[index + 1].createdAt : Infinity;
  return children.filter((child) => {
    const created = child.createdAt;
    if (created === undefined) return true;
    if (start !== undefined && created < start) return false;
    if (end !== undefined && created >= end) return false;
    return true;
  });
}

/**
 * 删除以文件为单位，不能复用阅读页对未知时间的宽松归属。
 * 同一父线程分段时，Guardian 文件可能混有多段记录；也不能
 * 顺着别段的子代理，把恰好在本段启动的孙会话删掉。
 */
export function getDeletableDescendants(
  target: SessionMeta,
  all: readonly SessionMeta[],
  lineage: SessionLineage,
): SessionMeta[] {
  const segments = getSessionSegments(target, all);
  const index = segments.findIndex((s) => getSessionKey(s) === getSessionKey(target));
  if (index < 0) return [];
  const children = lineage.descendants(target);
  if (segments.length === 1) return children.filter(canDeleteSession);

  const starts = segments.map((s) => s.createdAt ?? NaN);
  if (starts.some((t, i) => !Number.isFinite(t) || (i > 0 && t <= starts[i - 1]))) {
    return [];
  }
  const start = starts[index];
  const end = starts[index + 1] ?? Infinity;
  // 任一文件归属不明确，就保留该逻辑子会话的所有分段和后代。
  const excluded = new Set<string>();
  for (const child of children) {
    const created = child.createdAt ?? NaN;
    const last = child.lastActiveAt ?? created;
    if (
      !canDeleteSession(child) || isReviewSession(child) ||
      !Number.isFinite(created) || created < start || created >= end ||
      // 子会话与续写分段同一时刻（例如整秒日志），不能据此认定归属。
      (index > 0 && created === start) ||
      !Number.isFinite(last) || last < created || last >= end
    ) {
      excluded.add(getSessionLineageKey(child));
    }
  }
  // descendants 按父先子后遍历，仅接受父链也在删除范围内的文件。
  const included = new Set([getSessionLineageKey(target)]);
  return children.filter((child) => {
    const key = getSessionLineageKey(child);
    const parent = child.providerId + ":" + child.parentSessionId?.trim();
    if (excluded.has(key) || !included.has(parent)) return false;
    included.add(key);
    return true;
  });
}

/**
 * 规划要删除的会话文件顺序：
 * - 默认只删当前单会话；
 * - 显式勾选级联时，先删最深层后代再删父会话，避免父会话先删掉而子会话中途失败留下孤儿。
 */
export function planSessionDeletion(
  target: SessionMeta,
  deletableDescendants: readonly SessionMeta[],
  includeChildren: boolean,
): SessionMeta[] {
  if (!includeChildren || deletableDescendants.length === 0) {
    return [target];
  }
  const seen = new Set<string>();
  const ordered: SessionMeta[] = [];
  for (const session of [...deletableDescendants].reverse()) {
    const key = getSessionKey(session);
    if (seen.has(key) || key === getSessionKey(target)) continue;
    seen.add(key);
    ordered.push(session);
  }
  ordered.push(target);
  return ordered;
}

export interface SessionDeleteBatchResult {
  deleted: SessionMeta[];
  failed?: { session: SessionMeta; error: unknown };
}

/** 依次删除规划好的目标会话；任一失败立即停止并返回已删除清单。 */
export async function deleteSessionTargets(
  targets: readonly SessionMeta[],
  removeOne: (args: {
    providerId: string;
    sessionId: string;
    sourcePath: string;
  }) => Promise<unknown>,
): Promise<SessionDeleteBatchResult> {
  const deleted: SessionMeta[] = [];
  for (const session of targets) {
    if (!session.sourcePath) continue;
    try {
      await removeOne({
        providerId: session.providerId,
        sessionId: session.sessionId,
        sourcePath: session.sourcePath,
      });
      deleted.push(session);
    } catch (error) {
      return { deleted, failed: { session, error } };
    }
  }
  return { deleted };
}

export const getSessionTime = (session: SessionMeta) =>
  session.lastActiveAt ?? session.createdAt ?? 0;

export const sortSessionsByTime = (sessions: SessionMeta[]) =>
  [...sessions].sort((a, b) => getSessionTime(b) - getSessionTime(a));

/** Codex / Grok Build 把归档的会话放在 archived_sessions 目录下。 */
export const isArchivedSession = (session: SessionMeta) =>
  (session.providerId === "codex" || session.providerId === "grokbuild") &&
  /[\\/]archived_sessions[\\/]/.test(session.sourcePath ?? "");

export const getBaseName = (value?: string | null) => {
  if (!value) return "";
  const trimmed = value.trim();
  if (!trimmed) return "";
  const normalized = trimmed.replace(/[\\/]+$/, "");
  const parts = normalized.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || trimmed;
};

/** 家目录写成 ~，路径短一些。 */
export const shortenHomePath = (value: string) =>
  value
    .replace(/^\/Users\/[^/]+(?=\/|$)/, "~")
    .replace(/^\/home\/[^/]+(?=\/|$)/, "~")
    .replace(/^[A-Za-z]:\\Users\\[^\\]+(?=\\|$)/, "~");

/** 「10月1日 08:12」这类短格式，跟随系统语言。 */
export const formatShortDateTime = (value?: number) => {
  if (!value) return "";
  return new Date(value).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
};

/** 阅读页里单条消息的时间：月日 + 时分，不是今年的再带上年份（如「10月1日 16:29」） */
export const formatMessageTime = (value?: number) => {
  if (!value) return "";
  const date = new Date(value);
  return date.toLocaleString(undefined, {
    ...(date.getFullYear() !== new Date().getFullYear()
      ? { year: "numeric" as const }
      : {}),
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
};

export const formatClock = (value?: number) => {
  if (!value) return "";
  return new Date(value).toLocaleTimeString(undefined, {
    hour: "2-digit",
    minute: "2-digit",
  });
};

export const formatRelativeTime = (
  value: number | undefined,
  t: (key: string, options?: Record<string, unknown>) => string,
) => {
  if (!value) return "";
  const now = Date.now();
  const diff = now - value;
  const minutes = Math.floor(diff / 60000);
  const hours = Math.floor(diff / 3600000);
  const days = Math.floor(diff / 86400000);

  if (minutes < 1) return t("sessionManager.justNow");
  if (minutes < 60) return t("sessionManager.minutesAgo", { count: minutes });
  if (hours < 24) return t("sessionManager.hoursAgo", { count: hours });
  if (days < 7) return t("sessionManager.daysAgo", { count: days });
  return new Date(value).toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
  });
};

export const formatSessionTitle = (session: SessionMeta) => {
  return (
    session.title ||
    getBaseName(session.projectDir) ||
    session.sessionId.slice(0, 8)
  );
};

/** 第二行的「最后：…」：summary 和标题相同时不写。 */
export const getSessionLastText = (session: SessionMeta) => {
  const summary = session.summary?.trim();
  if (!summary) return "";
  if (summary === formatSessionTitle(session).trim()) return "";
  return summary;
};

/**
 * 按项目目录分组（选了「全部应用」时跨应用合并）。组按组内最近一条排序，未知目录排最后；
 * 组内保持传入顺序。
 */
export const groupSessionsByProject = (
  sessions: SessionMeta[],
  unknownDirectoryLabel: string,
): SessionProjectGroup[] => {
  const groups = new Map<string, SessionProjectGroup>();

  sessions.forEach((session) => {
    const projectDir = session.projectDir?.trim() || null;
    const key = projectDir ?? UNKNOWN_PROJECT_DIR_KEY;
    let group = groups.get(key);
    if (!group) {
      group = {
        key,
        projectDir,
        label: projectDir
          ? getBaseName(projectDir) || projectDir
          : unknownDirectoryLabel,
        sessions: [],
        latest: 0,
      };
      groups.set(key, group);
    }
    group.sessions.push(session);
    group.latest = Math.max(group.latest, getSessionTime(session));
  });

  return Array.from(groups.values()).sort((a, b) => {
    if (a.projectDir === null) return 1;
    if (b.projectDir === null) return -1;
    return b.latest - a.latest;
  });
};

const startOfDay = (value: number) => {
  const date = new Date(value);
  date.setHours(0, 0, 0, 0);
  return date.getTime();
};

/** 本周从周一算起。 */
export const getSessionTimeBucket = (
  value: number,
  now = Date.now(),
): SessionTimeBucket => {
  const today = startOfDay(now);
  const day = startOfDay(value);
  if (day >= today) return "today";
  const yesterday = startOfDay(today - 12 * 3600000);
  if (day >= yesterday) return "yesterday";
  const weekday = (new Date(today).getDay() + 6) % 7; // 周一 = 0
  const weekStart = startOfDay(today - weekday * 86400000 + 12 * 3600000);
  return day >= weekStart ? "thisWeek" : "earlier";
};

/** 按时间平铺：今天 / 昨天 / 本周 / 更早（传入的会话已按时间倒序）。 */
export const groupSessionsByTime = (
  sessions: SessionMeta[],
  now = Date.now(),
): SessionTimeGroup[] => {
  const order: SessionTimeBucket[] = [
    "today",
    "yesterday",
    "thisWeek",
    "earlier",
  ];
  const buckets = new Map<SessionTimeBucket, SessionMeta[]>();
  sessions.forEach((session) => {
    const bucket = getSessionTimeBucket(getSessionTime(session), now);
    const list = buckets.get(bucket) ?? [];
    list.push(session);
    buckets.set(bucket, list);
  });
  return order
    .filter((bucket) => buckets.has(bucket))
    .map((bucket) => ({ bucket, sessions: buckets.get(bucket)! }));
};

/** 恢复命令前面加上进入项目目录（POSIX shell）。 */
export const buildCdResumeCommand = (projectDir: string, command: string) =>
  `cd '${projectDir.replace(/'/g, `'\\''`)}' && ${command}`;

export const highlightText = (text: string, query: string): ReactNode => {
  if (!query) return text;
  const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const parts = text.split(new RegExp(`(${escaped})`, "gi"));
  if (parts.length === 1) return text;
  return parts.map((part, i) =>
    i % 2 === 1
      ? createElement(
          "mark",
          {
            key: i,
            className: "rounded-sm bg-warning-soft px-0.5 text-inherit",
          },
          part,
        )
      : part,
  );
};

export const countMatches = (text: string, query: string) => {
  const needle = query.trim().toLowerCase();
  if (!needle) return 0;
  const haystack = text.toLowerCase();
  let count = 0;
  let at = haystack.indexOf(needle);
  while (at >= 0) {
    count += 1;
    at = haystack.indexOf(needle, at + needle.length);
  }
  return count;
};
