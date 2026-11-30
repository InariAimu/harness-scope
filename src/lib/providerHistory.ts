import { visibleBalances } from "./subscriptionMetrics";
import type {
  ProviderAccountObservation,
  SubscriptionMetrics,
} from "@/types/providerAccounts";

export interface HistoryMetric {
  key: string;
  kind: "balance" | "quota";
  name: string;
  unit: string;
  bucketId: string | null;
  id: string;
  field: "remaining" | "used" | "total";
  durationMinutes?: number;
}
export interface HistoryPoint {
  at: number;
  sequence: number;
  value: number | null;
  segment: string;
  sample?: ProviderAccountObservation;
  /** Display-only start of a known quota cycle; never an observation for estimates. */
  resetAnchor?: true;
  /** A same-cycle replenishment starts a new measurement interval, not a reset. */
  quotaAdjustment?: true;
  /** Canonical deadline for derived Codex cycle keys and inferred anchors only. */
  cycleResetAt?: number;
  /** Rolling deadlines may move at every refresh even when usage is unchanged. */
  rollingSeries?: string;
}

function numeric(value: unknown) {
  if (value == null || value === "") return null;
  const n = Number(value);
  return Number.isFinite(n) ? n : null;
}
/** Capabilities come from returned data; a manual subscription is not a quota. */
export function historyMetrics(data?: SubscriptionMetrics): HistoryMetric[] {
  const metrics: HistoryMetric[] = [];
  for (const b of visibleBalances(data)) {
    const field = b.remaining != null ? "remaining" : b.used != null ? "used" : b.total != null ? "total" : null;
    if (!field) continue;
    metrics.push({kind:"balance", key:JSON.stringify(["balance",b.groupId ?? null,b.id,field,b.unit]),
      id:b.id, name:b.name, field, unit:b.unit ?? "", bucketId:b.groupId ?? null});
  }
  for (const w of data?.windows ?? []) {
    metrics.push({kind:"quota",key:JSON.stringify(["quota",w.groupId,w.id]),id:w.id,
      name:w.groupName ?? w.groupId ?? w.name,field:"remaining",unit:"%",bucketId:w.groupId,
      durationMinutes:w.durationMinutes ?? undefined});
  }
  return metrics;
}

export function observationPoint(
  sample: ProviderAccountObservation,
  metric: HistoryMetric,
  canonicalReset?: number,
): HistoryPoint {
  const data = sample.data;
  let value: number | null = null;
  let boundary: unknown = null;
  if (metric.kind === "quota") {
    const w = sample.windows.find(
      (w) => w.bucketId === metric.bucketId && w.windowId === metric.id,
    );
    if (
      w &&
      ["ok", "rate-limited"].includes(w.status) &&
      (w.resetsAt == null || w.resetsAt * 1000 > sample.observedAtMs) &&
      (w.startsAt == null || w.startsAt * 1000 <= sample.observedAtMs)
    )
      value = numeric(w.remainingPercent);
    if (value != null && (value < 0 || value > 100)) value = null;
    const item = sample.metrics?.windows.find(i => i.groupId === metric.bucketId && i.id === metric.id);
    boundary = [canonicalReset ?? w?.resetsAt, w?.durationMinutes, item?.planType, item?.windowType, item?.unit, item?.total];
  } else {
    const b = sample.metrics?.balances.find(i => (i.groupId ?? null) === metric.bucketId && i.id === metric.id && (i.unit ?? "") === metric.unit);
    value = numeric(b?.[metric.field]);
    boundary = [canonicalReset ?? b?.resetsAt,b?.windowType,b?.available,b?.unlimited,b?.planType,b?.total];
  }
  const segment = JSON.stringify([
    sample.subscriptionId ? (sample.provider.startsWith("custom") ? "custom" : sample.provider) : sample.provider,
    sample.subscriptionId ?? sample.accountRevision,
    data.identity,
    data.identitySource,
    data.kind === "codexQuota" ? data.planType : null,
    boundary,
  ]);
  return {
    at: sample.observedAtMs,
    sequence: sample.sequence,
    value,
    segment,
    sample,
    cycleResetAt: canonicalReset,
  };
}

function companionChanged(previous: ProviderAccountObservation, current: ProviderAccountObservation, metric: HistoryMetric, change: number) {
  const relevant = (b: { groupId?: string | null }) => b.groupId == null || b.groupId === metric.bucketId;
  const balances = (s: ProviderAccountObservation) => (s.metrics?.balances ?? []).filter(relevant);
  const before = balances(previous), after = balances(current);
  if (before.length !== after.length) return true;
  for (const b of before) {
    const next = after.find(n => n.id === b.id && n.groupId === b.groupId && n.unit === b.unit);
    if (!next || b.total !== next.total || b.available !== next.available || b.unlimited !== next.unlimited ||
        b.resetsAt !== next.resetsAt || b.planType !== next.planType || b.windowType !== next.windowType) return true;
    if (metric.kind === "balance" && (b.id !== metric.id || (b.unit ?? "") !== metric.unit)) continue;
    for (const field of ["remaining", "used", "purchased", "granted"] as const) {
      const old = numeric(b[field]), value = numeric(next[field]);
      if (old == null || value == null) { if (old !== value) return true; continue; }
      const delta = Math.sign(value - old) * (field === "used" ? -1 : 1);
      if (metric.kind === "quota" ? delta > 0 : delta !== 0 && delta !== change * (metric.field === "used" ? -1 : 1)) return true;
    }
  }
  if (metric.kind === "balance") {
    const windows = (s: ProviderAccountObservation) => (s.metrics?.windows ?? []).filter(relevant);
    const earlier = windows(previous), later = windows(current);
    return earlier.length !== later.length || earlier.some(w => {
      const n = later.find(n => n.id === w.id && n.groupId === w.groupId);
      return !n || n.resetsAt !== w.resetsAt || n.total !== w.total || n.planType !== w.planType ||
        n.unit !== w.unit || n.windowType !== w.windowType || n.durationMinutes !== w.durationMinutes ||
        n.status === "unknown" || w.status === "unknown" || n.usedPercent < w.usedPercent;
    });
  }
  return false;
}

/** Order raw samples before splitting measurement intervals and collapsing equal runs. */
export function historyPoints(
  samples: ProviderAccountObservation[],
  metric: HistoryMetric,
  maxGapMs: number,
) {
  const ordered = [...samples].sort(
    (a, b) => a.observedAtMs - b.observedAtMs || a.refreshId.localeCompare(b.refreshId),
  );
  const points: HistoryPoint[] = [];
  const revisions = new Map<string, string>();
  let direction = 0;
  let interval = 0;
  const codexResets = new Map<string, number>();
  let epoch = 0;
  for (const sample of ordered) {
    let point = observationPoint(sample, metric);
    if (sample.subscriptionId) {
      const source = sample.deviceId ?? "local";
      const previousRevision = revisions.get(source);
      if (previousRevision != null && previousRevision !== sample.accountRevision) epoch++;
      revisions.set(source, sample.accountRevision);
    }
    const w = sample.windows.find((w) => w.bucketId === metric.bucketId && w.windowId === metric.id);
    if (metric.kind === "quota" && sample.provider === "openai-codex" && w?.resetsAt != null) {
      // Normalize derived cycle keys only; keep the original deadline in the sample.
      const key = `${observationPoint(sample, metric, 0).segment}:${epoch}`;
      const previousReset = codexResets.get(key);
      const reset = previousReset != null && Math.abs(w.resetsAt - previousReset) <= 1
        ? previousReset : w.resetsAt;
      codexResets.set(key, reset);
      point = observationPoint(sample, metric, reset);
    }
    point.segment = `${point.segment}:${epoch}`;
    const definition = sample.metrics?.windows.find(i => i.groupId === metric.bucketId && i.id === metric.id);
    const rolling = metric.kind === "quota" && definition?.windowType === "rolling";
    if (rolling) point.rollingSeries = `${observationPoint(sample, metric, 0).segment}:${epoch}`;
    const previous = points.at(-1);
    const flatRolling = point.rollingSeries != null &&
      previous?.rollingSeries === point.rollingSeries && previous.value === point.value;
    const base = point.segment;
    const same = previous?.segment === `${base}:interval:${interval}`;
    const gap = !!previous && point.at - previous.at > maxGapMs;
    const change = previous?.value != null && point.value != null ? Math.sign(point.value-previous.value) : 0;
    const companion = previous?.sample && companionChanged(previous.sample, sample, metric, change);
    const reversal = same && (metric.kind === "quota" ? change > 0 : change !== 0 && direction !== 0 && change !== direction);
    const split = previous && ((!same && !flatRolling) || gap || reversal || companion ||
      (change !== 0 && point.at === previous.at));
    if (!same || gap || point.value == null) direction = 0;
    if (split) {
      interval++;
      if (reversal || companion) point.quotaAdjustment = true;
      points.push({...point,value:null,sample:undefined,quotaAdjustment:undefined});
    }
    if (change !== 0 && same && !gap) direction = change;
    point.segment = `${base}:interval:${interval}`;
    points.push(point);
  }
  // Determine gaps and revision boundaries before reducing each flat run.
  return points.filter((point, index) => {
    const previous = points[index - 1], next = points[index + 1];
    return point.value == null || !previous || !next ||
      (previous.rollingSeries ?? previous.segment) !== (point.rollingSeries ?? point.segment) ||
      (next.rollingSeries ?? next.segment) !== (point.rollingSeries ?? point.segment) ||
      previous.value !== point.value || next.value !== point.value;
  });
}

/** Join display gaps, but preserve resets and quota-adjustment boundaries. */
export function historyPlotPoints(
  points: HistoryPoint[],
  metric: HistoryMetric,
  startAtMs: number,
): HistoryPoint[] {
  const samples = points.filter((p) => p.sample && p.value != null);
  const anchors = new Map<number, HistoryPoint>();
  if (metric.kind === "quota") {
    for (const point of samples) {
      const w = point.sample!.windows.find(
        (w) => w.bucketId === metric.bucketId && w.windowId === metric.id,
      );
      // A moving lookback deadline does not establish a fixed cycle start.
      if (point.rollingSeries != null) continue;
      const anchor = w?.fullQuotaAnchor;
      if (
        !anchor || !w.activeAtSample || w.resetsAt == null ||
        w.durationMinutes == null || w.durationMinutes <= 0 ||
        anchor.at !== w.startsAt || anchor.at !== w.resetsAt - w.durationMinutes * 60
      ) continue;
      const at = (point.cycleResetAt == null
        ? anchor.at : point.cycleResetAt - w.durationMinutes * 60) * 1000;
      if (!Number.isSafeInteger(at) || at < 0 || at < startAtMs || at > point.at) continue;
      anchors.set(at, { at, value: 100, sequence: 0, segment: `reset:${at}`, resetAnchor: true });
    }
  }
  // Keep a real 100% reading at the exact reset time instead of drawing it twice.
  const observedFull = new Set(samples.filter((p) => p.value === 100).map((p) => p.at));
  const ordered = [
    ...samples,
    ...[...anchors.values()].filter((p) => !observedFull.has(p.at)),
  ].sort((a, b) => a.at - b.at || Number(!!b.resetAnchor) - Number(!!a.resetAnchor));
  const result: HistoryPoint[] = [];
  const breaks = new Set<number>();
  for (const point of ordered) {
    if ((anchors.has(point.at) || point.quotaAdjustment) && !breaks.has(point.at)) {
      if (result.length) {
        result.push({ at: point.at, value: null, sequence: 0, segment: point.segment });
      }
      breaks.add(point.at);
    }
    result.push(point);
  }
  return result;
}

export function defaultHistoryPair(points: HistoryPoint[]) {
  const valid = points.filter((p) => p.sample && p.value != null);
  const last = valid.at(-1);
  if (!last) return [];
  // A break, even one which later returns to the same key, ends the usable segment.
  const lastIndex = points.indexOf(last);
  let start = lastIndex;
  while (
    start > 0 &&
    points[start - 1].sample &&
    points[start - 1].value != null &&
    points[start - 1].segment === last.segment
  )
    start--;
  const first = points
    .slice(start, lastIndex)
    .find((p) => last.at - p.at >= 60_000);
  return first ? [first.sequence, last.sequence] : [];
}

export function historyEstimateReason(reason: string | null, zh: boolean) {
  const messages: Record<string, [string, string]> = {
    balance_adjusted: [
      "区间内余额变向或分项发生调整，请选择同一段的采样。",
      "The balance changed direction or its components changed. Select one continuous interval.",
    ],
    missing_balance: ["区间内缺少同单位余额。","A matching balance is missing in this interval."],
    insufficient_span: [
      "两个采样点需相隔至少 1 分钟，且时间不能晚于当前。",
      "Choose observations at least one minute apart, before the current time.",
    ],
    account_changed: [
      "账号配置已修改，请在最近一次保存之后重新采样。",
      "Account settings changed. Collect observations after the latest save.",
    ],
    different_window: [
      "所选区间跨账号版本、套餐或窗口重置，请重新选择同一窗口内的点。",
      "The interval crosses an account, plan or window boundary. Choose points in one window.",
    ],
    unverified_identity: [
      "当前快照无法验证 Codex 账号身份，暂不能测算。",
      "The Codex account identity cannot be verified.",
    ],
    unsupported_window: [
      "此查询未声明固定窗口，无法把净变化当作额度消耗。",
      "This query does not declare a fixed window; net changes cannot establish consumption.",
    ],
    missing_window: [
      "所选区间有缺失或不匹配的窗口数据。",
      "Window data is missing or inconsistent in this interval.",
    ],
    missing_reset: [
      "缺少窗口重置时间，无法确认两点属于同一周期。",
      "A reset time is required to establish a shared window.",
    ],
    expired_sample: [
      "采样点落在窗口有效时间之外，请刷新后重新采样。",
      "An observation is outside its active window. Refresh and collect new samples.",
    ],
    unknown_quota: [
      "所选区间有未知额度状态，请缩小采样范围。",
      "Quota status is unknown within the interval. Select a narrower interval.",
    ],
    quota_out_of_range: [
      "额度已超出 0–100%，不能可靠反推总量。",
      "Quota is outside 0–100%; capacity cannot be inferred reliably.",
    ],
    quota_decreased: [
      "结束点的额度读数已回退，请选择未被筛除的最新采样点。",
      "The ending quota reading regressed. Choose a latest sample that has not been filtered out.",
    ],
    quota_adjusted: [
      "所选区间跨越额度上调，请选择同一测量区间内的两个采样点。",
      "Remaining quota increased within this interval. Choose two observations in the same measurement interval.",
    ],
    invalid_time: [
      "区间内的采样时钟不连续，请重新选择采样点。",
      "Observation timestamps are inconsistent. Choose another interval.",
    ],
    insufficient_delta: [
      "消耗不足 1 个百分点，请扩大同一窗口内的采样范围。",
      "Consumption is below one percentage point. Choose a longer interval in the same window.",
    ],
    no_links: [
      "请先在账号编辑中关联用量路由，再重新采样。",
      "Link usage routes in Edit, then collect new samples.",
    ],
    unknown_google_model: [
      "期间存在无法归入 Google 模型组的 Antigravity 请求。",
      "Some Antigravity requests in this interval have no known Google quota group.",
    ],
    unsupported_bucket: [
      "此额度桶未关联模型计价规则，无法可靠归集同期消耗。",
      "This quota bucket is not mapped to model pricing rules.",
    ],
    legacy_usage: [
      "同期包含旧的按日汇总，无法精确分配到两个采样点之间。",
      "Legacy daily aggregates cannot be assigned to this exact interval.",
    ],
    unpriced_usage: [
      "同期有未定价请求，请补全价表后重试。",
      "Some concurrent requests are unpriced. Complete their rates and retry.",
    ],
    no_priced_usage: [
      "同期没有可计价的关联请求，无法反推额度。",
      "No attributable priced requests are available in this interval.",
    ],
    precision_limit: [
      "结果超出可计算范围，请检查单价和样本。",
      "The result exceeds the supported range. Check rates and samples.",
    ],
  };
  return reason ? (messages[reason]?.[zh ? 0 : 1] ?? reason) : "";
}
