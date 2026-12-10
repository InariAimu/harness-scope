import { describe, expect, it } from "vitest";
import type { ThinkingBlock } from "@/types";
import { summarizeThinking } from "./toolSummary";

describe("thinking summary", () => {
  it("counts the full text when only a preview is loaded", () => {
    const block: ThinkingBlock = {
      type: "thinking",
      text: "思".repeat(400),
      totalLen: 1234,
      full: {
        kind: "session_block",
        message: 0,
        block: 0,
        field: "text",
        fingerprint: "fp",
      },
    };
    expect(summarizeThinking(block)).toMatchObject({
      chars: 1234,
      partial: true,
    });
  });

  it("falls back to the visible text without a total length", () => {
    const block: ThinkingBlock = { type: "thinking", text: "短思考" };
    expect(summarizeThinking(block)).toMatchObject({
      chars: 3,
      partial: false,
    });
  });
});
