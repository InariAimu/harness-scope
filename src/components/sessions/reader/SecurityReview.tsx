import { memo } from "react";
import { ShieldAlert, ShieldCheck } from "lucide-react";

import { cn } from "@/lib/utils";
import { useReaderT } from "./i18n";
import { summarizeReviews, type SecurityReview } from "./reviews";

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
