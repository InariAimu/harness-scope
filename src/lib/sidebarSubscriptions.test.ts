import { describe, expect, it } from "vitest";
import { quotaCountdown, quotaWindowShortLabel, snapshotAge } from "./sidebarSubscriptions";
import { metricGroups, visibleBalances } from "./subscriptionMetrics";
import type { SubscriptionMetrics } from "@/types/providerAccounts";

describe("sidebar subscription summaries", () => {
  it("hides zero credits and the default Codex group label while retaining the quota window", () => {
    const weekly = { id: "weekly", name: "Weekly", groupId: "codex", groupName: null,
      windowType: "fixed" as const, durationMinutes: 10080, usedPercent: 38, status: "ok" as const, resetsAt: null };
    const credits = { id: "credits", name: "Credits", unit: "credits" };
    const metrics: SubscriptionMetrics = {
      version: 1,
      windows: [weekly],
      balances: [
        { ...credits, remaining: "0.00" }, { ...credits, remaining: "2.5" },
        { ...credits, remaining: null }, { id: "CNY", name: "CNY", unit: "CNY", remaining: "0" },
      ],
    };
    expect(visibleBalances(metrics).map(b => b.remaining)).toEqual(["2.5", null, "0"]);
    expect(metricGroups(metrics, "openai-codex")[0]).toMatchObject({ id: "codex", name: null, windows: [weekly] });
    const named = { ...weekly, groupName: "Code review" };
    expect(metricGroups({ ...metrics, windows: [named] }, "openai-codex")[0].name).toBe("Code review");
    expect(metricGroups(metrics, "custom")[0].name).toBe("codex");
  });
  it("never invents time remaining for expired or invalid resets", () => {
    expect(quotaCountdown(99, 100)).toBe("—");
    expect(quotaCountdown(100, 100)).toBe("—");
    expect(quotaCountdown(NaN, 100)).toBe("—");
    expect(quotaCountdown(101, 100)).toBe("1m");
    expect(quotaCountdown(100 + 163 * 60, 100)).toBe("2h43m");
    expect(quotaCountdown(100 + (3 * 24 + 8) * 3600, 100)).toBe("3d8h");
  });
  it("uses official durations and keeps missing snapshots distinct from fresh data", () => {
    const window = { id: "primary", usedPercent: 12, resetsAt: 100, status: "ok" as const };
    expect(quotaWindowShortLabel({ ...window, durationMinutes: 10080 }, true)).toBe("周");
    expect(quotaWindowShortLabel({ ...window, durationMinutes: 300 }, true)).toBe("5h");
    expect(quotaWindowShortLabel(window, true)).toBe("—");
    expect(snapshotAge(undefined, 100, true)).toBe("未查询");
    expect(snapshotAge(101, 100, true)).toBe("刚刚");
    expect(snapshotAge(100, 280, true)).toBe("3分钟前");
  });
});
