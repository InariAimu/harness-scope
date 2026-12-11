import { describe, expect, it } from "vitest";
import type { SessionMessage, SessionMeta } from "@/types";
import {
  assignReviews,
  parseGuardianReviews,
  reviewSignature,
  summarizeReviews,
  type SecurityReview,
} from "./reviews";
import { buildTurns } from "./turns";

const reviewSession = (sessionId: string): SessionMeta => ({
  providerId: "codex",
  sessionId,
  sourcePath: `C:/logs/${sessionId}.jsonl`,
  sessionKind: "review",
});

const textMessage = (
  role: string,
  text: string,
  parentTurnId?: string,
): SessionMessage => ({
  role,
  parentTurnId,
  blocks: [{ type: "text", text }],
});

const actionRequest = (action: unknown, parentTurnId?: string) =>
  textMessage(
    "user",
    [
      "The Codex agent has requested the following action:",
      ">>> APPROVAL REQUEST START",
      "Planned action JSON:",
      JSON.stringify(action, null, 2),
      ">>> APPROVAL REQUEST END",
    ].join("\n"),
    parentTurnId,
  );

const verdict = (value: Record<string, unknown>) =>
  textMessage("assistant", JSON.stringify(value));

const callMessage = (
  id: string,
  turnId: string,
  input: string,
): SessionMessage => ({
  role: "assistant",
  turnId,
  blocks: [
    {
      type: "tool_call",
      id,
      rawName: "exec",
      kind: "shell",
      title: "exec",
      inputPreview: input,
      inputTotalLen: input.length,
    },
  ],
});

const question = (turnId: string): SessionMessage => ({
  role: "user",
  turnId,
  blocks: [{ type: "text", text: "question" }],
});

describe("parseGuardianReviews", () => {
  it("extracts allow/deny verdicts with parent turns and action signatures", () => {
    const reviews = parseGuardianReviews(reviewSession("guardian"), [
      actionRequest(
        {
          tool: "exec_command",
          command: ["pwsh.exe", "-Command", "git add -- src/a.rs"],
        },
        "turn-1",
      ),
      verdict({
        outcome: "allow",
        rationale: "Reversible local edit.",
        risk_level: "low",
        user_authorization: "high",
      }),
      actionRequest(
        {
          tool: "apply_patch",
          patch: "*** Begin Patch\n*** Update File: a.rs\n*** End Patch",
        },
        "turn-2",
      ),
      verdict({
        outcome: "deny",
        rationale: "Irreversible deletion.",
        risk_level: "high",
        user_authorization: "low",
      }),
    ]);

    expect(reviews).toHaveLength(2);
    expect(reviews[0]).toMatchObject({
      parentTurnId: "turn-1",
      outcome: "allow",
      signature: "git add -- src/a.rs",
      riskLevel: "low",
      userAuthorization: "high",
    });
    expect(reviews[1]).toMatchObject({
      parentTurnId: "turn-2",
      outcome: "deny",
      signature: "*** Begin Patch\n*** Update File: a.rs\n*** End Patch",
    });
  });

  it("ignores assistant text that is not a verdict", () => {
    const reviews = parseGuardianReviews(reviewSession("guardian"), [
      actionRequest({ command: ["pwsh.exe", "-Command", "git status"] }),
      textMessage("assistant", "Planning the review"),
      verdict({ outcome: "allow", rationale: "ok" }),
    ]);
    expect(reviews).toHaveLength(1);
    expect(reviews[0].outcome).toBe("allow");
  });

  it("reads the command out of the supported action shapes", () => {
    expect(reviewSignature({ command: "git status" })).toBe("git status");
    expect(
      reviewSignature({
        command: ["pwsh.exe", "-NoProfile", "-Command", "cargo test"],
      }),
    ).toBe("cargo test");
    expect(
      reviewSignature({ command: ["cmd.exe", "/c", "echo", "hi"] }),
    ).toBe("echo hi");
    expect(reviewSignature({ arguments: { code: "await sky.click()" } })).toBe(
      "await sky.click()",
    );
    expect(
      reviewSignature({ original_command: "openssl s_client", chars: "q" }),
    ).toBe("openssl s_client");
  });
});

describe("assignReviews", () => {
  it("matches a review to the reviewed call in the same parent turn", () => {
    const messages = [
      question("t1"),
      callMessage(
        "call-1",
        "t1",
        'const r = await tools.exec_command({cmd:"git status --short"});',
      ),
      callMessage(
        "call-2",
        "t1",
        'const r = await tools.exec_command({cmd:"git add -- src/a.rs"});',
      ),
    ];
    const turns = buildTurns(messages);
    const reviews: SecurityReview[] = [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t1",
        signature: "git add -- src/a.rs",
        outcome: "allow",
      },
    ];

    const byStep = assignReviews(turns, messages, reviews);
    const matched = turns[0].steps.find((step) => byStep.has(step.id));
    expect(matched?.kind).toBe("tool");
    if (matched?.kind === "tool") {
      expect(matched.call?.id).toBe("call-2");
    }
  });

  it("matches long commands when the parent only has a truncated preview", () => {
    const script = [
      "$ErrorActionPreference='Stop'",
      "Remove-CleanWorktree -Repo talnix-hub -Path E:\\codex_temp\\one",
      "Remove-CleanWorktree -Repo talnix-hub -Path E:\\codex_temp\\two",
      "Remove-CleanWorktree -Repo talnix-hub -Path E:\\codex_temp\\three",
      "# trailing text that does not fit in the parent preview",
    ].join("\n");
    const parentInput =
      'const r = await tools.exec_command({cmd:"$ErrorActionPreference=\'Stop\'\\nRemove-CleanWorktree -Repo talnix-hub -Path E:\\\\codex_temp\\\\one\\nRemove-CleanWorktree -Repo talnix-hub -Path E:\\\\codex_temp\\\\two\\nRemove-CleanWorktree -Repo talnix-hub -Path E:\\\\codex_temp\\\\three';
    const messages = [question("t1"), callMessage("call-1", "t1", parentInput)];
    const turns = buildTurns(messages);
    const byStep = assignReviews(turns, messages, [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t1",
        signature: script,
        outcome: "deny",
      },
    ]);

    expect(byStep.size).toBe(1);
    expect(byStep.get(turns[0].steps[0].id)?.[0].outcome).toBe("deny");
  });

  it("keeps several reviews that audit one exec step on that step", () => {
    const messages = [
      question("t1"),
      callMessage(
        "call-1",
        "t1",
        'exec({code:"await tools.exec_command({cmd:\\"git add a\\"}); await tools.exec_command({cmd:\\"git add b\\"})"})',
      ),
    ];
    const turns = buildTurns(messages);
    const byStep = assignReviews(turns, messages, [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t1",
        signature: "git add a",
        outcome: "allow",
      },
      {
        key: "r2",
        sessionId: "guardian",
        parentTurnId: "t1",
        signature: "git add b",
        outcome: "allow",
      },
    ]);
    expect(byStep.get(turns[0].steps[0].id)).toHaveLength(2);
    expect(summarizeReviews(byStep.get(turns[0].steps[0].id)!)).toMatchObject({
      outcome: "allow",
    });
  });

  it("distributes identical reviews across identical calls in order", () => {
    const messages = [
      question("t1"),
      callMessage("call-1", "t1", 'exec_command({cmd:"cargo test"})'),
      callMessage("call-2", "t1", 'exec_command({cmd:"cargo test"})'),
    ];
    const turns = buildTurns(messages);
    const byStep = assignReviews(turns, messages, [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t1",
        signature: "cargo test",
        outcome: "allow",
      },
      {
        key: "r2",
        sessionId: "guardian",
        parentTurnId: "t1",
        signature: "cargo test",
        outcome: "allow",
      },
    ]);
    expect(byStep.size).toBe(2);
  });

  it("does not assign a review across turns when the scoped turn has a step", () => {
    const messages = [
      question("t1"),
      callMessage("call-1", "t1", 'exec_command({cmd:"git status"})'),
      question("t2"),
      callMessage("call-2", "t2", 'exec_command({cmd:"git diff"})'),
    ];
    const turns = buildTurns(messages);
    const byStep = assignReviews(turns, messages, [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t2",
        signature: "unmatched command",
        outcome: "allow",
      },
    ]);
    expect(byStep.size).toBe(1);
    const matched = turns[1].steps.find((step) => byStep.has(step.id));
    expect(matched).toBeDefined();
    const firstTurnMatched = turns[0].steps.some((step) => byStep.has(step.id));
    expect(firstTurnMatched).toBe(false);
  });
});
