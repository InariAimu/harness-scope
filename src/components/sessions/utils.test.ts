import { describe, expect, it, vi } from "vitest";
import {
  buildSessionLineage,
  canDeleteSession,
  deleteSessionTargets,
  filterChildrenForSegment,
  getSessionKey,
  getSessionKind,
  isReviewSession,
  isSubagentSession,
  planSessionDeletion,
} from "./utils";
import type { SessionMeta } from "@/types";

describe("native session capabilities and identity", () => {
  const session: SessionMeta = {
    providerId: "opencode", sessionId: "ses_one", sourcePath: "/synthetic/opencode.db",
    canDelete: false,
  };
  it("keeps sessions in the same database independently selectable", () => {
    expect(getSessionKey(session)).not.toBe(getSessionKey({ ...session, sessionId: "ses_two" }));
  });
  it("only enables deletion when the backend advertises it", () => {
    expect(canDeleteSession(session)).toBe(false);
    expect(canDeleteSession({ ...session, canDelete: undefined })).toBe(false);
    expect(canDeleteSession({ ...session, providerId: "codex", canDelete: true })).toBe(true);
    expect(canDeleteSession({ ...session, canDelete: true, sourcePath: undefined })).toBe(false);
  });
});

describe("session lineage", () => {
  const root: SessionMeta = {
    providerId: "codex",
    sessionId: "root",
    sourcePath: "/root.jsonl",
  };
  const child: SessionMeta = {
    providerId: "codex",
    sessionId: "child",
    sourcePath: "/child.jsonl",
    parentSessionId: "root",
    subagentName: "review",
  };
  const grandchild: SessionMeta = {
    providerId: "codex",
    sessionId: "grandchild",
    sourcePath: "/grandchild.jsonl",
    parentSessionId: "child",
  };
  const orphan: SessionMeta = {
    providerId: "codex",
    sessionId: "orphan",
    sourcePath: "/orphan.jsonl",
    parentSessionId: "missing",
  };

  it("hides descendants behind their root and keeps orphans at the top level", () => {
    const lineage = buildSessionLineage([root, child, grandchild, orphan]);
    expect(lineage.roots.map((item) => item.sessionId)).toEqual([
      "root",
      "orphan",
    ]);
    expect(
      lineage.descendants(root).map((item) => item.sessionId),
    ).toEqual(["child", "grandchild"]);
  });

  it("does not loop when a session points at itself", () => {
    const lineage = buildSessionLineage([
      { ...root, parentSessionId: "root" },
    ]);
    expect(lineage.roots).toHaveLength(1);
    expect(lineage.descendants(lineage.roots[0])).toHaveLength(0);
  });

  it("separates subagents from guardian review children", () => {
    const guardian: SessionMeta = {
      providerId: "codex",
      sessionId: "guardian",
      sourcePath: "/guardian.jsonl",
      parentSessionId: "root",
      sessionKind: "review",
    };
    expect(getSessionKind(root)).toBe("root");
    expect(getSessionKind(child)).toBe("subagent");
    expect(getSessionKind(guardian)).toBe("review");
    expect(isSubagentSession(guardian)).toBe(false);
    expect(isReviewSession(guardian)).toBe(true);
    // Older backends only expose the native guardian label.
    expect(
      getSessionKind({ ...guardian, sessionKind: undefined, subagentName: "guardian" }),
    ).toBe("review");
  });

  it("deletes only the selected session by default and cascades children before parent when opted in", () => {
    const lineage = buildSessionLineage([root, child, grandchild]);
    const descendants = lineage.descendants(root);

    expect(
      planSessionDeletion(root, descendants, false).map((item) => item.sessionId),
    ).toEqual(["root"]);
    expect(
      planSessionDeletion(root, descendants, true).map((item) => item.sessionId),
    ).toEqual(["grandchild", "child", "root"]);
  });

  it("scopes guardian reviews and subagents to the matching rollout segment when a session spans multiple files", () => {
    const seg1: SessionMeta = {
      providerId: "codex",
      sessionId: "thread-1",
      sourcePath: "/seg1.jsonl.zst",
      createdAt: 1000,
    };
    const seg2: SessionMeta = {
      providerId: "codex",
      sessionId: "thread-1",
      sourcePath: "/seg2.jsonl",
      createdAt: 5000,
    };
    const r1: SessionMeta = {
      providerId: "codex",
      sessionId: "g1",
      sourcePath: "/g1.jsonl.zst",
      parentSessionId: "thread-1",
      sessionKind: "review",
      createdAt: 2000,
    };
    const r2: SessionMeta = {
      providerId: "codex",
      sessionId: "g2",
      sourcePath: "/g2.jsonl.zst",
      parentSessionId: "thread-1",
      sessionKind: "review",
      createdAt: 6000,
    };
    const all = [seg1, seg2, r1, r2];
    expect(
      filterChildrenForSegment(seg1, all, [r1, r2]).map((item) => item.sessionId),
    ).toEqual(["g1"]);
    expect(
      filterChildrenForSegment(seg2, all, [r1, r2]).map((item) => item.sessionId),
    ).toEqual(["g2"]);
  });

  it("stops cascade deletion before touching the parent when a child deletion fails", async () => {
    const lineage = buildSessionLineage([root, child, grandchild]);
    const targets = planSessionDeletion(root, lineage.descendants(root), true);
    const calls: string[] = [];
    const removeOne = vi.fn(async (args: { sessionId: string }) => {
      calls.push(args.sessionId);
      if (args.sessionId === "child") {
        throw new Error("Session was recently written");
      }
    });

    const result = await deleteSessionTargets(targets, removeOne);
    expect(calls).toEqual(["grandchild", "child"]);
    expect(result.deleted.map((item) => item.sessionId)).toEqual(["grandchild"]);
    expect(result.failed?.session.sessionId).toBe("child");
  });
});
