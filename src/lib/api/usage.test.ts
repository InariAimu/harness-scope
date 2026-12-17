import { beforeEach, describe, expect, it, vi } from "vitest";
import { command, getScope } from "@/lib/client";
import { collectSessionUsageIds, usageApi } from "./usage";

vi.mock("@/lib/client", () => ({
  command: vi.fn(),
  getScope: vi.fn(() => "local"),
}));

describe("sidebar today summary", () => {
  it.each(["local", "remote-device"])(
    "queries all devices when the dashboard is scoped to %s",
    async (scope) => {
      vi.mocked(getScope).mockReturnValueOnce(scope);
      await usageApi.getSidebarTodaySummary();
      expect(command).toHaveBeenLastCalledWith("usage_query", {
        kind: "todaySummary",
        scope: "all",
      });
    },
  );
});

describe("session usage summary query", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(command).mockResolvedValue({
      totalRequests: 0,
      realTotalTokens: 0,
    });
  });

  it("deduplicates parent and linked session ids in order", () => {
    expect(collectSessionUsageIds("parent", [])).toEqual(["parent"]);
    expect(
      collectSessionUsageIds("parent", ["child-1", "parent", "child-2", "child-1", ""]),
    ).toEqual(["parent", "child-1", "child-2"]);
  });

  it("queries only parent sessionIds without layering sessionId when there are no subagents", async () => {
    await usageApi.getSessionUsageSummary("codex", "parent", []);
    expect(command).toHaveBeenCalledWith("usage_query", {
      kind: "summary",
      scope: "local",
      appType: "codex",
      sessionIds: ["parent"],
    });
    const payload = vi.mocked(command).mock.calls[0][1] as Record<string, unknown>;
    expect("sessionId" in payload).toBe(false);
  });

  it("includes both parent and linked subagent/guardian ids in sessionIds", async () => {
    await usageApi.getSessionUsageSummary("codex", "parent", [
      "child-1",
      "guardian-1",
      "parent",
    ]);
    expect(command).toHaveBeenCalledWith("usage_query", {
      kind: "summary",
      scope: "local",
      appType: "codex",
      sessionIds: ["parent", "child-1", "guardian-1"],
    });
    const payload = vi.mocked(command).mock.calls[0][1] as Record<string, unknown>;
    expect("sessionId" in payload).toBe(false);
  });

  it("still includes parent id when linked subagents have not been imported yet", async () => {
    await usageApi.getSessionUsageSummary("codex", "parent", [
      "child-not-imported",
    ]);
    expect(command).toHaveBeenCalledWith("usage_query", {
      kind: "summary",
      scope: "local",
      appType: "codex",
      sessionIds: ["parent", "child-not-imported"],
    });
  });
});
