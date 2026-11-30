import type { AccountProvider, SubscriptionMetrics, WindowMetric } from "@/types/providerAccounts";
import { codexWindowLabel } from "./codexSubscription";

export function visibleBalances(metrics?: SubscriptionMetrics) {
  return (metrics?.balances ?? []).filter(
    b => b.unit !== "credits" || Number(b.remaining ?? NaN) !== 0,
  );
}

export function subscriptionGroupLabel(
  provider: AccountProvider | undefined,
  id: string | null | undefined,
  name?: string | null,
) {
  const label = name ?? id;
  if (provider === "openai-codex" && id === "codex" && label?.toLowerCase() === "codex") return null;
  return label;
}

export function metricGroups(metrics: SubscriptionMetrics | undefined, provider: AccountProvider | undefined) {
  const groups = new Map<string | null, WindowMetric[]>();
  for (const window of metrics?.windows ?? []) {
    const group = groups.get(window.groupId);
    if (group) group.push(window);
    else groups.set(window.groupId, [window]);
  }
  return [...groups.entries()].map(([id, windows]) => ({
    id, name: subscriptionGroupLabel(provider, id, windows[0].groupName), plan: windows[0].planType,
    windows: windows.sort((a,b) => (a.durationMinutes ?? Infinity) - (b.durationMinutes ?? Infinity)),
  }));
}

export function windowLabel(w: WindowMetric, zh: boolean) {
  if (w.durationMinutes) return codexWindowLabel(w.durationMinutes,zh);
  if (w.id === "rolling") return zh ? "5 小时窗口" : "5-hour window";
  if (w.id === "weekly") return zh ? "每周窗口" : "Weekly window";
  if (w.id === "monthly") return zh ? "每月窗口" : "Monthly window";
  return w.name;
}
