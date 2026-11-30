import type { UsageSummary } from "./usage";
import type {
  CodexAllowanceMode,
  ResolvedCodexCapacity,
} from "./codexAllowances";

export type AccountProvider = "deepseek" | "opencode-go" | "openai-codex" | "google" | "custom" | `custom:${string}`;
export interface CustomQuerySettings {
  enabled: boolean;
  baseUrl: string;
  script: string;
  timeoutSeconds: number;
}
export interface CustomUsageItem {
  id: string;
  planName: string | null;
  unit: string | null;
  remaining: string | null;
  used: string | null;
  total: string | null;
  usedPercent: string | null;
  resetsAt: number | null;
  durationMinutes: number | null;
  windowType: "fixed" | "rolling" | null;
}
export interface CustomUsage { kind: "customUsage"; items: CustomUsageItem[] }
export interface ProviderSessionSource {
  providerId: string | null;
  providerName: string | null;
  accountId: string | null;
  model: string;
  requests: number;
}
export type CodexPlan = "plus" | "pro100" | "pro200" | "pro500";
export interface CodexSettings {
  plan: CodexPlan;
  binaryPath: string | null;
  homePath: string | null;
}
export interface AccountLink {
  harness: string;
  provider: string;
}
export interface AccountSubscription {
  planName: string;
  monthlyFee: string | null;
  currency: string;
  periodStart: string | null;
  renewalDate: string | null;
}
export interface ProviderAccount {
  id: string;
  sharedSubscriptionId?: string;
  provider: AccountProvider;
  name: string;
  showInSidebar: boolean;
  links: AccountLink[];
  subscription: AccountSubscription;
  refresh: RefreshPolicy;
  codex?: CodexSettings;
  custom?: CustomQuerySettings;
}
export interface RefreshPolicy {
  foregroundSeconds: number;
  backgroundSeconds: number;
}
export interface QuotaWindow {
  id: string;
  durationMinutes?: number;
  usedPercent: number;
  status: "ok" | "rate-limited" | "unknown";
  resetsAt: number;
}
export interface AntigravityQuotaWindow extends Omit<QuotaWindow, "resetsAt" | "durationMinutes"> {
  name: string;
  durationMinutes: number | null;
  resetsAt: number | null;
}
export interface AntigravityQuota {
  kind: "antigravityQuota";
  groups: { id: string; name: string; windows: AntigravityQuotaWindow[] }[];
}
export type ProviderData =
  | {
      kind: "balance";
      available: boolean;
      balances: {
        currency: string;
        total: string;
        granted: string;
        toppedUp: string;
      }[];
    }
  | { kind: "quota"; windows: QuotaWindow[] }
  | AntigravityQuota
  | CustomUsage
  | CodexQuota;
export interface CodexQuota {
  kind: "codexQuota";
  planType: string | null;
  buckets: {
    id: string;
    name: string | null;
    planType: string | null;
    windows: QuotaWindow[];
    credits: {
      hasCredits: boolean | null;
      unlimited: boolean | null;
      balance: string | null;
    } | null;
  }[];
}
export interface BalanceMetric {
  id: string;
  name: string;
  groupId?: string | null;
  unit: string | null;
  remaining?: string | null;
  used?: string | null;
  total?: string | null;
  purchased?: string | null;
  granted?: string | null;
  available?: boolean | null;
  unlimited?: boolean | null;
  resetsAt?: number | null;
  windowType?: "fixed" | "rolling" | null;
  planType?: string | null;
}
export interface WindowMetric extends AntigravityQuotaWindow {
  groupId: string | null;
  groupName: string | null;
  windowType: "fixed" | "rolling" | null;
  planType?: string | null;
  total?: string | null;
  unit?: string | null;
}
export interface SubscriptionMetrics {
  version: 1;
  balances: BalanceMetric[];
  windows: WindowMetric[];
}

export interface ProviderAccountView {
  metrics?: SubscriptionMetrics;
  billingPeriod?: { periodStart: string; renewalDate: string };
  historyVersion?: number;
  subscriptionSyncPending?: number;
  account: ProviderAccount;
  keyConfigured: boolean;
  canRefresh?: boolean;
  snapshot: { fetchedAt: number; data: ProviderData } | null;
  lastAttemptAt: number | null;
  error: string | null;
  refreshing: boolean;
  weeklyUsageWindow?: WeeklyUsageWindow | null;
}
/** Actual successful refreshes. Window/reset/anchor timestamps use Unix seconds. */
export interface ProviderAccountObservation {
  subscriptionId?: string;
  deviceId?: string;
  version: 1;
  sequence: number;
  refreshId: string;
  accountId: string;
  accountName: string;
  accountRevision: string;
  provider: AccountProvider;
  observedAtMs: number;
  observedAtLocal: string;
  timeZone: string;
  utcOffsetSeconds: number;
  source: "refresh";
  metrics?: SubscriptionMetrics;
  data: ProviderData & { identity?: string | null; identitySource?: string };
  windows: {
    bucketId: string | null;
    windowId: string;
    usedPercent: number;
    remainingPercent: string | null;
    status: QuotaWindow["status"];
    durationMinutes: number | null;
    durationSource: "provider" | "providerRule" | "customQuery" | null;
    resetsAt: number | null;
    resetsAtLocal: string | null;
    startsAt: number | null;
    startsAtLocal: string | null;
    activeAtSample: boolean;
    fullQuotaAnchor: {
      at: number;
      atLocal: string;
      remainingPercent: "100";
      source: "resetMinusDuration";
      observed: false;
    } | null;
  }[];
}
export interface ProviderAccountHistoryQuery {
  id: string;
  /** Inclusive start / exclusive end, in Unix milliseconds. */
  startAtMs?: number;
  endAtMs?: number;
  beforeSequence?: number;
  limit?: number;
}
export interface ProviderAccountHistory {
  observations: ProviderAccountObservation[];
  nextCursor: number | null;
}
export interface ProviderAccountEstimateQuery {
  metricKind?: "balance" | "quota";
  field?: "remaining" | "used" | "total";
  unit?: string;
  id: string;
  firstSequence: number;
  lastSequence: number;
  bucketId: string | null;
  windowId: string;
}
export interface ProviderAccountEstimate {
  status: "ready" | "unavailable";
  reason: string | null;
  basis: "observedMix" | "observedBalance";
  balanceChange?: string;
  unit?: string;
  firstSequence: number;
  lastSequence: number;
  sampleStartMs: number;
  sampleEndMs: number;
  pricingAt: number;
  deltaPercent?: string;
  linkedUsd?: string;
  totalEquivalentUsd?: string;
  remainingEquivalentUsd?: string;
  requests: number;
  unpricedRequests: number;
  deviceCount?: number;
  modelCount: number;
  models: { model: string; requests: number; costUsd: string }[];
}
export type AccountUsageRange = "today" | "month" | "subscription" | "weekly";
export interface WeeklyUsageWindow {
  startDate: number;
  resetsAt: number;
  bucket: string | null;
}
export interface AccountSave {
  id?: string;
  sharedSubscriptionId?: string;
  provider: AccountProvider;
  name: string;
  showInSidebar?: boolean;
  links: AccountLink[];
  subscription: AccountSubscription;
  apiKey?: string;
  clearApiKey?: boolean;
  refresh: RefreshPolicy;
  codex?: CodexSettings;
  custom?: CustomQuerySettings;
}

export interface CodexReferenceWindow {
  id: "rolling" | "weekly";
  budgetUsd: string | null;
  capacity: ResolvedCodexCapacity | null;
  remainingUsd?: string;
  officialRemainingPercent?: string;
  resetsAt: number | null;
  status: "ready" | "unavailable";
  reason: string | null;
  runtimeSeconds?: number;
  exhaustsBeforeReset?: boolean;
  requestBudget?: string;
  requestsPerDay?: string;
  requestsPerHour?: string;
  tokensPerDay?: string;
  usdPerDay?: string;
  activeHoursPerDay?: string;
  requiredIntensity?: string;
}
export interface CodexReference {
  asOf: number;
  model: string | null;
  allowanceModel?: string | null;
  models: string[];
  plan: CodexPlan;
  multiplier: number;
  monthlyFeeUsd: string;
  mode: CodexAllowanceMode;
  catalogVersion: string;
  catalogRevision: string;
  quotaFetchedAt: number | null;
  bucket: string;
  pace: string;
  sample: {
    startDate?: number;
    endDate?: number;
    durationSeconds?: number;
    windowStart?: number | null;
    windowMinutes?: number | null;
    requests: number;
    tokens: number;
    unpricedRequests: number;
    costUsd: string;
    spanSeconds: number;
    lastAt: number | null;
    reason: string | null;
    rateUsdPerHour: string;
    requestsPerHour: string;
  };
  calibration: {
    currentWindowTarget: { intensity: string; durationMinutes: number } | null;
    identityVerified: boolean;
    historyPoints: number;
    windows: {
      id: string;
      durationMinutes: number;
      resetsAt: number;
      status: "ready" | "unavailable";
      reason: string | null;
      observations: number;
      sampleStart?: number;
      sampleEnd?: number;
      spanSeconds?: number;
      deltaPercent?: string;
      observedPercentPerHour?: string;
      linkedRequests?: number;
      unpricedRequests?: number;
      linkedUsd?: string;
      modelCount?: number;
      modelPercentPerHour?: string;
      requiredPercentPerHour?: string;
      requiredIntensity?: string;
      requiredUsdPerHour?: string;
      requiredRequestsPerHour?: string;
      coversReset?: boolean;
      runtimeSeconds?: number;
    }[];
  };
  windows: CodexReferenceWindow[];
  nextEvent: {
    window: "rolling" | "weekly";
    at: number;
    kind: "exhaustion" | "reset";
  } | null;
  dailyBudget: {
    window: "rolling" | "weekly";
    requests: string;
    tokens: string;
    usd: string;
  } | null;
}
export interface AccountRoute extends AccountLink {
  records: number;
}
export interface AccountUsage {
  linked: boolean;
  startDate: number;
  endDate: number;
  timezone: string;
  summary: UsageSummary;
  models: { model: string; summary: UsageSummary }[];
  weeklyUsageWindow?: WeeklyUsageWindow | null;
}
