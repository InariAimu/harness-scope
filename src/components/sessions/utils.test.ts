import { describe, expect, it } from "vitest";
import {
  buildSessionLineage,
  canDeleteSession,
  getSessionKey,
  getSessionKind,
  isReviewSession,
  isSubagentSession,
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
});
