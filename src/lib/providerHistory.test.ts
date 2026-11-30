import { expect, it } from "vitest";
import {
  defaultHistoryPair,
  historyMetrics,
  historyPoints,
  historyPlotPoints,
  historyEstimateReason,
} from "./providerHistory";
import type {
  ProviderAccountObservation,
  ProviderData,
  SubscriptionMetrics,
} from "@/types/providerAccounts";

const custom = (percent: string | null): ProviderData => ({
  kind: "customUsage",
  items: [
    {
      id: "shared",
      planName: "Plan",
      unit: "USD",
      remaining: "20",
      used: null,
      total: null,
      usedPercent: percent,
      resetsAt: 10000,
      durationMinutes: 300,
      windowType: "fixed",
    },
  ],
});
const customMetrics = (percent: string | null): SubscriptionMetrics => ({
  version:1, balances:[{id:"shared",name:"Plan",unit:"USD",remaining:"20"}],
  windows:percent == null ? [] : [{id:"shared",name:"Plan",groupId:null,groupName:null,planType:"Plan",
    windowType:"fixed",status:"ok",usedPercent:Number(percent),durationMinutes:300,resetsAt:10000}],
});
const sample = (
  sequence: number,
  at: number,
  remaining: string,
  revision = "one",
): ProviderAccountObservation => ({
  version: 1,
  sequence,
  refreshId: String(sequence),
  accountId: "account",
  accountName: "A",
  accountRevision: revision,
  provider: "custom",
  observedAtMs: at,
  observedAtLocal: "",
  timeZone: "Asia/Shanghai",
  utcOffsetSeconds: 28800,
  source: "refresh",
  data: custom(String(100 - Number(remaining))),
  metrics: customMetrics(String(100 - Number(remaining))),
  windows: [
    {
      bucketId: null,
      windowId: "shared",
      usedPercent: 100 - Number(remaining),
      remainingPercent: remaining,
      status: "ok",
      durationMinutes: 300,
      durationSource: "customQuery",
      resetsAt: 10000,
      resetsAtLocal: null,
      startsAt: 0,
      startsAtLocal: null,
      activeAtSample: true,
      fullQuotaAnchor: null,
    },
  ],
});

it("identifies balance and quota capabilities independently for mixed custom data", () => {
  expect(historyMetrics(customMetrics(null)).map((m) => m.kind)).toEqual(["balance"]);
  const mixed = historyMetrics(customMetrics("20"));
  expect(mixed.map((m) => m.kind)).toEqual(["balance", "quota"]);
  expect(mixed[0].key).not.toBe(mixed[1].key);
  expect(historyMetrics()).toEqual([]);
});

it("retains reversals as boundaries and breaks at account changes and gaps", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const values = [
    sample(1, 1000, "80"),
    sample(2, 61000, "70"),
    sample(3, 121000, "85"),
    sample(4, 181000, "80", "two"),
    sample(5, 1000000, "75", "two"),
  ];
  const points = historyPoints(values, metric, 120000);
  expect(points.filter((p) => p.sample).length).toBe(5);
  expect(points.filter((p) => !p.sample).length).toBe(3);
  expect(defaultHistoryPair(points)).toEqual([]);
  expect(points.some((p) => p.value === 100)).toBe(false);
});

it("merges interleaved device readings without changing raw samples or dropping resets", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const readings = [80, 70, 75, 74, 60, 65, 98, 97].map((value, i) => ({
    ...sample(20 - i, 1000 + i * 60000, String(value), i % 2 ? "b" : "a"),
    refreshId: `reading-${i}`, subscriptionId: "shared", deviceId: i % 2 ? "b" : "a",
  }));
  readings[6].windows[0].resetsAt = 20000;
  readings[7].windows[0].resetsAt = 20000;
  const before = JSON.stringify(readings);
  const points = historyPoints([...readings].reverse(), metric, 300000);
  expect(points.filter((p) => p.sample).map((p) => p.value)).toEqual([80, 70, 75, 74, 60, 65, 98, 97]);
  expect(defaultHistoryPair(points)).toEqual([14, 13]);
  expect(JSON.stringify(readings)).toBe(before);
  expect(historyPoints(readings, metric, 300000)).toEqual(points);
});

it("retains large replenishments as separate measurement intervals without inventing resets", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const readings = [5, 1, 51, 50, 50, 53, 49].map((value, i) => ({
    ...sample(20 - i, 1000 + i * 60000, String(value), i % 2 ? "b" : "a"),
    subscriptionId: "shared", deviceId: i % 2 ? "b" : "a",
  }));
  const before = JSON.stringify(readings);
  const points = historyPoints([...readings].reverse(), metric, 300000);
  const valid = points.filter((p) => p.sample);
  expect(valid.map((p) => p.value)).toEqual([5, 1, 51, 50, 50, 53, 49]);
  expect(valid.filter((p) => p.quotaAdjustment).map((p) => p.value)).toEqual([51,53]);
  expect(defaultHistoryPair(points)).toEqual([15, 14]);
  expect(valid[1].segment).not.toBe(valid[2].segment);
  expect(valid[2].segment).not.toBe(valid.at(-1)!.segment);
  const chart = historyPlotPoints(points, metric, 0);
  expect(chart.map((p) => p.value)).toEqual([5, 1, null, 51, 50, 50, null, 53, 49]);
  expect(chart.some((p) => p.resetAnchor)).toBe(false);
  expect(JSON.stringify(readings)).toBe(before);
  expect(historyEstimateReason("quota_adjusted", true)).toContain("同一测量区间");
  expect(historyEstimateReason("quota_adjusted", false)).toContain("measurement interval");
});

it("splits even the smallest observed replenishment", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const readings = [1, 20.99, 21, 20, 39.99, 40, 39].map((value, i) =>
    sample(i + 1, 1000 + i * 60000, String(value)));
  const points = historyPoints(readings, metric, 300000);
  expect(points.filter((p) => p.sample).map((p) => p.value)).toEqual([1, 20.99, 21, 20, 39.99, 40, 39]);
  expect(points.filter((p) => p.quotaAdjustment).map((p) => p.value)).toEqual([20.99,21,39.99,40]);
  expect(defaultHistoryPair(points)).toEqual([6, 7]);
  expect(defaultHistoryPair(historyPoints(readings.slice(0, 3), metric, 300000))).toEqual([]);
});

it("keeps Codex adjustment boundaries across one-second deadline jitter and device handoffs", () => {
  const metric = { ...historyMetrics(customMetrics("20"))[1], bucketId: "codex", id: "primary" };
  const readings = [4, 3, 51, 50, 49].map((value, i) => {
    const s = cycleSample(i + 1, 3660000 + i * 60000, String(value), 3600 + i % 2);
    s.provider = "openai-codex";
    s.subscriptionId = "shared"; s.deviceId = i % 2 ? "b" : "a";
    s.accountRevision = s.deviceId;
    s.windows[0].bucketId = "codex"; s.windows[0].windowId = "primary";
    s.data = { kind: "codexQuota", identity: "a".repeat(64), identitySource: "accountId", planType: "prolite", buckets: [{ id: "codex", name: null, planType: null, credits: null, windows: [] }] };
    return s;
  });
  const before = JSON.stringify(readings);
  const points = historyPoints(readings, metric, 300000);
  expect(points.filter((p) => p.quotaAdjustment).map((p) => p.sequence)).toEqual([3]);
  expect(defaultHistoryPair(points)).toEqual([3, 5]);
  const chart = historyPlotPoints(points, metric, 3600000);
  expect(chart.map((p) => p.value)).toEqual([100, 4, 3, null, 51, 50, 49]);
  expect(chart.filter((p) => p.resetAnchor)).toHaveLength(1);
  expect(JSON.stringify(readings)).toBe(before);
  const reset = structuredClone(readings.at(-1)!);
  reset.sequence = 6; reset.refreshId = "6"; reset.observedAtMs += 60000;
  reset.windows[0].resetsAt! += 3600;
  reset.windows[0].remainingPercent = "98";
  expect(historyPoints([...readings, reset], metric, 300000).at(-1)?.quotaAdjustment).toBeUndefined();
});

it("does not filter replenishment without a fixed reset window or fabricate out-of-range points", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const readings = [sample(1, 1000, "70"), sample(2, 61000, "80")];
  for (const r of readings) {
    r.metrics!.windows[0].windowType = "rolling";
  }
  expect(historyPoints(readings, metric, 300000).filter((p) => p.sample)).toHaveLength(2);
  const points = historyPoints([sample(1, 1000, "101"), sample(2, 61000, "-1")], metric, 300000);
  expect(points.map((p) => p.value)).toEqual([null, null]);
});

it("keeps duplicate timestamps and only defaults to the latest continuous segment", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const points = historyPoints(
    [sample(3, 181000, "70"), sample(1, 1000, "80"), sample(2, 1000, "80")],
    metric,
    300000,
  );
  expect(points.map((p) => p.sequence)).toEqual([1, 2, 3]);
  expect(defaultHistoryPair(points)).toEqual([1, 3]);
  const changed = sample(4, 241000, "65");
  changed.windows[0].resetsAt = 20000;
  expect(
    defaultHistoryPair(
      historyPoints([...points.map((p) => p.sample!), changed], metric, 300000),
    ),
  ).toEqual([]);
});

it("preserves zero while unknown and expired windows produce gaps", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const zero = sample(1, 1000, "0");
  const unknown = sample(2, 61000, "50");
  unknown.windows[0].status = "unknown";
  const expired = sample(3, 10000000, "80");
  const points = historyPoints([zero, unknown, expired], metric, 300000).filter(
    (p) => p.sample,
  );
  expect(points.map((p) => p.value)).toEqual([0, null, null]);
});

it("joins sequential devices by shared subscription and event time, not insertion sequence", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const early = { ...sample(9, 1000, "80", "a-revision"), subscriptionId: "shared", deviceId: "a" };
  const late = { ...sample(2, 181000, "70", "b-revision"), subscriptionId: "shared", deviceId: "b" };
  const points = historyPoints([late, early], metric, 300000);
  expect(points.filter((p) => !p.sample)).toHaveLength(0);
  expect(defaultHistoryPair(points)).toEqual([9, 2]);
  const changed = { ...sample(3, 241000, "60", "changed-b"), subscriptionId: "shared", deviceId: "b" };
  expect(defaultHistoryPair(historyPoints([early, late, changed], metric, 300000))).toEqual([]);
});

const cycleSample = (sequence: number, at: number, remaining: string, start: number) => {
  const row = sample(sequence, at, remaining);
  Object.assign(row.windows[0], {
    startsAt: start,
    resetsAt: start + 3600,
    durationMinutes: 60,
    fullQuotaAnchor: { at: start, atLocal: null, remainingPercent: "100", source: "resetMinusDuration", observed: false },
  });
  return row;
};

it("joins chart gaps and unknown readings without changing estimate boundaries", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const unknown = sample(2, 61000, "75");
  unknown.windows[0].status = "unknown";
  const points = historyPoints([
    sample(1, 1000, "80"), unknown, sample(3, 1000000, "70", "changed"),
  ], metric, 120000);
  const chart = historyPlotPoints(points, metric, 0);
  expect(chart.map((p) => p.value)).toEqual([80, 70]);
  expect(chart.map((p) => p.sequence)).toEqual([1, 3]);
  expect(defaultHistoryPair(points)).toEqual([]);
});

it("starts each known cycle at 100% without connecting the previous cycle to it", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const readings = [
    cycleSample(1, 3540000, "5", 0),
    cycleSample(2, 3660000, "97", 3600),
    cycleSample(3, 4260000, "93", 3600),
  ];
  const before = JSON.stringify(readings);
  const points = historyPoints(readings, metric, 900000);
  const chart = historyPlotPoints(points, metric, 0);
  expect(chart.map((p) => [p.at, p.value])).toEqual([
    [0, 100], [3540000, 5], [3600000, null], [3600000, 100], [3660000, 97], [4260000, 93],
  ]);
  expect(chart.filter((p) => p.resetAnchor)).toHaveLength(2);
  expect(chart.filter((p) => p.resetAnchor).every((p) => !p.sample)).toBe(true);
  expect(chart.filter((p) => p.sample)).toHaveLength(3);
  expect(defaultHistoryPair(points)).toEqual([2, 3]);
  expect(JSON.stringify(readings)).toBe(before);
});

it("deduplicates cycle anchors across devices and respects the selected time range", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const a = { ...cycleSample(8, 3660000, "97", 3600), subscriptionId: "shared", deviceId: "a" };
  const b = { ...cycleSample(2, 4260000, "93", 3600), subscriptionId: "shared", deviceId: "b", accountRevision: "b" };
  const points = historyPoints([b, a], metric, 900000);
  const chart = historyPlotPoints(points, metric, 3600000);
  expect(chart.map((p) => p.value)).toEqual([100, 97, 93]);
  expect(historyPlotPoints(points, metric, 3600001).map((p) => p.value)).toEqual([97, 93]);
  expect(defaultHistoryPair(points)).toEqual([8, 2]);
});

it("keeps an actual 100% reset reading selectable without a duplicate inferred point", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const readings = [cycleSample(1, 3540000, "5", 0), cycleSample(2, 3600000, "100", 3600), cycleSample(3, 3660000, "97", 3600)];
  const points = historyPoints(readings, metric, 900000);
  const chart = historyPlotPoints(points, metric, 1000);
  expect(chart.map((p) => p.value)).toEqual([5, null, 100, 97]);
  expect(chart[2].sample).toBe(readings[1]);
  expect(chart.some((p) => p.resetAnchor)).toBe(false);
  expect(defaultHistoryPair(points)).toEqual([2, 3]);
});

it("does not invent anchors for unknown, future or inconsistent window metadata", () => {
  const metric = historyMetrics(customMetrics("20"))[1];
  const valid = cycleSample(1, 3660000, "97", 3600);
  const missing = structuredClone(valid); missing.windows[0].fullQuotaAnchor = null;
  const inconsistent = structuredClone(valid); inconsistent.windows[0].fullQuotaAnchor!.at += 1;
  const inactive = structuredClone(valid); inactive.windows[0].activeAtSample = false;
  const future = cycleSample(1, 3000000, "97", 3600);
  for (const row of [missing, inconsistent, inactive, future]) {
    expect(historyPlotPoints(historyPoints([row], metric, 900000), metric, 0).some((p) => p.resetAnchor)).toBe(false);
  }
  const balance = historyMetrics(customMetrics("20"))[0];
  expect(historyPlotPoints(historyPoints([valid], balance, 900000), balance, 0).some((p) => p.resetAnchor)).toBe(false);
});

it("reduces synchronized plateaus to their chronological endpoints", () => {
  const metric = historyMetrics(customMetrics("30"))[1];
  const rows = [70, 70, 70, 70, 60, 60, 60].map((v, i) => ({
    ...sample(i + 1, 1000 + i * 60000, String(v)),
    deviceId: i % 2 ? "remote" : "local", subscriptionId: "shared",
  }));
  const sequences = (input: typeof rows) => historyPoints(input, metric, 300000)
    .filter(p => p.sample).map(p => p.sequence);
  expect(sequences([...rows].reverse())).toEqual([1, 4, 5, 7]);
  const late = { ...rows[2], sequence: 8, refreshId: "late", observedAtMs: 151000,
    windows: [{ ...rows[2].windows[0], remainingPercent: "69" }] };
  expect(sequences([...rows, late])).toEqual([1, 3, 8, 4, 5, 7]);
  expect(rows).toHaveLength(7);
});

it("reduces equal Go rolling readings with moving deadlines and preserves estimate boundaries", () => {
  const readings = [100, 100, 100, 100, 85].map((level, i) => {
    const at = (i + 1) * 60000;
    const start = Math.min(i + 1, 4) * 60;
    const row = cycleSample(i + 1, at, String(level), start);
    row.provider = "opencode-go";
    row.windows[0].windowId = "rolling";
    Object.assign(row.metrics!.windows[0],{id:"rolling",windowType:"rolling"});
    row.data = { kind: "quota", windows: [{ id: "rolling", usedPercent: 100 - level,
      durationMinutes: 60, resetsAt: start + 3600, status: "ok" }] };
    return row;
  });
  const metric = historyMetrics(readings[0].metrics)[1];
  const points = historyPoints(readings, metric, 300000);
  expect(historyPlotPoints(points, metric, 0).map((p) => p.sequence)).toEqual([1, 4, 5]);
  expect(defaultHistoryPair(points)).toEqual([4, 5]);
  expect(defaultHistoryPair(historyPoints(readings.slice(0, 4), metric, 300000))).toEqual([]);
});

it("offers distinct Google model groups and window durations", () => {
  const w = { id: "gemini-weekly", name: "Weekly", durationMinutes: 10080,
    resetsAt: null, usedPercent: 30, status: "ok" as const };
  const window = (name:string, id:string, duration:number) => ({
    ...w, id, durationMinutes:duration, groupName:name, groupId:name, windowType:"fixed" as const,
  });
  const data: SubscriptionMetrics = {version:1,balances:[],windows:[
    window("Gemini Models","gemini-weekly",10080),window("Gemini Models","gemini-5h",300),
    window("Claude and GPT models","3p-weekly",10080)]};
  expect(historyMetrics(data).map(m => [m.bucketId, m.id, m.durationMinutes])).toEqual([
    ["Gemini Models","gemini-weekly",10080],["Gemini Models","gemini-5h",300],
    ["Claude and GPT models","3p-weekly",10080],
  ]);
});

it("starts a new quota interval when a companion balance is topped up during a plateau", () => {
  const rows = [1,2,3,4].map(i => sample(i, i*90000, "70"));
  for (const row of rows.slice(2)) row.metrics!.balances[0].remaining = "25";
  const points = historyPoints(rows, historyMetrics(rows[0].metrics)[1], 300000);
  expect(points.filter(p=>p.sample).map(p=>p.sequence)).toEqual([1,2,3,4]);
  expect(defaultHistoryPair(points)).toEqual([3,4]);
});
