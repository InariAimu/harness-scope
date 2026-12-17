import { memo } from "react";
import { ShieldAlert, ShieldCheck } from "lucide-react";

import { cn } from "@/lib/utils";
import { useReaderT } from "./i18n";
import {
  reviewSignaturePreview,
  summarizeReviews,
  uniqueReviews,
  type SecurityReview,
} from "./reviews";

const tone = (outcome: string) =>
  outcome === "deny"
    ? "text-danger-text"
    : outcome === "unknown"
      ? "text-fg-3"
      : "text-success-text";

/** 工具行右侧的审核标记：通过 / 拦截；悬停显示审核意见。 */
export const SecurityReviewBadge = memo(function SecurityReviewBadge({
  reviews,
  className,
  showLabel = false,
}: {
  reviews: SecurityReview[];
  className?: string;
  /** 详情区始终显示文字；行内只在中宽以上显示，避免挤压命令标题。 */
  showLabel?: boolean;
}) {
  const rt = useReaderT();
  const { outcome } = summarizeReviews(reviews);
  const label =
    outcome === "deny"
      ? rt("reviewDenied")
      : outcome === "unknown"
        ? rt("reviewUnknown")
        : rt("reviewAllowed");
  const rationale = [
    ...new Set(reviews.map((review) => review.rationale).filter(Boolean)),
  ].join("\n");
  const Icon = outcome === "deny" ? ShieldAlert : ShieldCheck;
  return (
    <span
      title={rationale ? `${label} · ${rationale}` : label}
      aria-label={label}
      className={cn(
        "inline-flex shrink-0 items-center gap-1 whitespace-nowrap text-caption",
        tone(outcome),
        className,
      )}
    >
      <Icon aria-hidden className="h-3 w-3" strokeWidth={1.75} />
      <span className={showLabel ? undefined : "hidden md:inline"}>{label}</span>
    </span>
  );
});

/** 审核详情卡片列表（步骤内和「未关联」区共用）。 */
export const SecurityReviewCards = memo(function SecurityReviewCards({
  reviews,
  unmatched = false,
}: {
  reviews: SecurityReview[];
  unmatched?: boolean;
}) {
  const rt = useReaderT();
  const shown = uniqueReviews(reviews);
  return (
    <div className="space-y-2">
      {shown.map((review) => (
        <div
          key={review.key}
          className="space-y-1 rounded-[8px] bg-subtle px-3 py-2 text-caption"
        >
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
            <SecurityReviewBadge reviews={[review]} showLabel />
            {unmatched && (
              <span className="rounded-control border border-border px-1.5 py-0.5 text-fg-3">
                {rt("reviewUnmatched")}
              </span>
            )}
            {review.riskLevel && (
              <span className="text-fg-3">
                {rt("reviewRisk", { level: review.riskLevel })}
              </span>
            )}
            {review.userAuthorization && (
              <span className="text-fg-3">
                {rt("reviewAuthorization", {
                  level: review.userAuthorization,
                })}
              </span>
            )}
          </div>
          {(unmatched || shown.length > 1) && review.signature && (
            <p
              title={review.signature}
              className="truncate font-mono text-fg-3"
            >
              {reviewSignaturePreview(review.signature)}
            </p>
          )}
          {review.rationale && (
            <p className="whitespace-pre-wrap break-words text-fg-2">
              {review.rationale}
            </p>
          )}
        </div>
      ))}
    </div>
  );
});

/** 无法唯一匹配到具体工具步骤的审核记录，独立显示为「未关联」。 */
export const UnmatchedSecurityReviews = memo(function UnmatchedSecurityReviews({
  reviews,
}: {
  reviews: SecurityReview[];
}) {
  const rt = useReaderT();
  const shown = uniqueReviews(reviews);
  if (shown.length === 0) return null;
  const summary = summarizeReviews(shown);
  return (
    <details
      open={summary.outcome === "deny"}
      className="shrink-0 border-b border-border px-6 py-2 text-caption"
    >
      <summary className="flex cursor-pointer list-none items-center gap-2 text-fg-2 hover:text-fg-1">
        <SecurityReviewBadge reviews={shown} showLabel />
        <span className="rounded-control border border-border px-1.5 py-0.5 text-fg-3">
          {rt("reviewUnmatched")}
        </span>
        <span>{rt("unmatchedReviews", { count: shown.length })}</span>
      </summary>
      <p className="my-2 text-fg-3">{rt("unmatchedReviewsNote")}</p>
      <div className="max-h-48 overflow-auto">
        <SecurityReviewCards reviews={shown} unmatched />
      </div>
    </details>
  );
});
