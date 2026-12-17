import { command, getScope } from "@/lib/client";
import type { SpeedDaily, SpeedTrends } from "@/types/speed";
import type {
  UsageSummary,
  UsageSummaryByApp,
  DailyStats,
  ProviderStats,
  ModelStats,
  RequestLog,
  LogFilters,
  ModelPricing,
  ModelsDevSyncConfig,
  ModelsDevSyncState,
  PaginatedLogs,
  SessionSyncResult,
  ProviderLimitStatus,
} from "@/types/usage";
const query = <T>(kind: string, args: Record<string, unknown> = {}) =>
  command<T>("usage_query", { kind, scope: getScope(), ...args });
const filters = (
  startDate?: number,
  endDate?: number,
  appType?: string,
  providerName?: string,
  model?: string,
) => ({ startDate, endDate, appType, providerName, model });
export function collectSessionUsageIds(
  sessionId: string,
  linkedSessionIds: readonly string[] = [],
): string[] {
  const seen = new Set<string>();
  const ids: string[] = [];
  for (const id of [sessionId, ...linkedSessionIds]) {
    if (!id || seen.has(id)) continue;
    seen.add(id);
    ids.push(id);
  }
  return ids;
}
export const usageApi = {
  hasUsage: () => query<boolean>("hasUsage"),
  getSidebarTodaySummary: () => query<UsageSummary>("todaySummary", { scope: "all" }),
  getUsageSummary: (...args: Parameters<typeof filters>) =>
    query<UsageSummary>("summary", filters(...args)),
  getUsageSummaryByApp: (
    startDate?: number,
    endDate?: number,
    providerName?: string,
    model?: string,
  ) =>
    query<UsageSummaryByApp[]>("summaryByApp", {
      startDate,
      endDate,
      providerName,
      model,
    }),
  getUsageTrends: (...args: Parameters<typeof filters>) =>
    query<DailyStats[]>("trends", filters(...args)),
  getSpeedTrends: (...args: Parameters<typeof filters>) =>
    query<SpeedTrends>("speedTrends", filters(...args)),
  getSpeedDaily: (appType?: string, providerName?: string, model?: string) =>
    query<SpeedDaily>("speedDaily", filters(0, Math.floor(Date.now() / 1000), appType, providerName, model)),
  getUsageFirstDate: (
    appType?: string,
    providerName?: string,
    model?: string,
  ) => query<string | null>("firstDate", { appType, providerName, model }),
  getModelStats: (...args: Parameters<typeof filters>) =>
    query<ModelStats[]>("models", filters(...args)),
  getProviderStats: (...args: Parameters<typeof filters>) =>
    query<ProviderStats[]>("providers", filters(...args)),
  getRequestLogs: (f: LogFilters, page = 0, pageSize = 20) =>
    query<PaginatedLogs>("logs", { ...f, filters: f, page, pageSize }),
  getRequestDetail: (requestId: string) =>
    query<RequestLog>("detail", { requestId }),
  getSessionUsageSummary: (
    appType: string,
    sessionId: string,
    linkedSessionIds?: string[],
  ) =>
    query<UsageSummary>("summary", {
      scope: "local",
      appType,
      sessionIds: collectSessionUsageIds(sessionId, linkedSessionIds),
    }),
  getSessionUsageLastSync: () => command<number | null>("last_scan"),
  syncSessionUsage: () => command<SessionSyncResult>("scan"),
  rebuildCodexUsage: () => command<SessionSyncResult>("rescan"),
  getModelPricing: () => command<ModelPricing[]>("prices"),
  getPricingSettings: () =>
    command<import("@/types/usage").PricingSettings>("pricing_settings"),
  savePricingSettings: (
    patch: Partial<import("@/types/usage").PricingSettings>,
  ) =>
    command<import("@/types/usage").PricingSettings>("save_pricing_settings", {
      patch,
    }),
  repriceUsage: (model?: string) => command<number>("reprice_usage", { model }),
  updateModelPricing: (
    modelId: string,
    displayName: string,
    inputCost: string,
    outputCost: string,
    cacheReadCost: string,
    cacheCreationCost: string,
    source = "manual",
    sourceKey?: string,
    currency = "USD",
    provider?: string | null,
    requestTariff?: ModelPricing["requestTariff"],
  ) =>
    command<number>("save_prices", {
      entries: [
        {
          modelId,
          displayName,
          inputCostPerMillion: inputCost,
          outputCostPerMillion: outputCost,
          cacheReadCostPerMillion: cacheReadCost,
          cacheCreationCostPerMillion: cacheCreationCost,
          source,
          sourceKey,
          currency,
          provider: provider?.trim() || null,
          requestTariff,
        },
      ],
    }),
  updateModelPricingBatch: (entries: ModelPricing[]) =>
    command<number>("save_prices", { entries }),
  updateModelPricingBatchDetailed: (entries: ModelPricing[]) =>
    command<{ saved: number; usageChanged: number }>("save_prices_detailed", {
      entries,
    }),
  deleteModelPricing: (modelId: string, provider?: string | null) =>
    command<void>("delete_price", { modelId, provider }),
  getModelsNeedingPrices: () => command<string[]>("models_needing_prices"),
  getModelsDevSyncConfig: () => command<ModelsDevSyncState>("models_config"),
  saveModelsDevSyncConfig: (config: ModelsDevSyncConfig) =>
    command<ModelsDevSyncState>("save_models_config", { config }),
  recordModelsDevSyncResult: (syncedAt: number | null, error: string | null) =>
    command<void>("record_models_sync", { syncedAt, error }),
  checkProviderLimits: (
    _providerId: string,
    _appType: string,
  ): Promise<ProviderLimitStatus> =>
    Promise.reject(
      new Error("Provider limits are not collected from session logs"),
    ),
};
