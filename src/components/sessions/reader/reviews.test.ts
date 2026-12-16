import { describe, expect, it } from "vitest";
import type { SessionMessage, SessionMeta } from "@/types";
import { buildSessionLineage } from "../utils";
import {
  assignReviews,
  guardianSessionsFor,
  parseGuardianReviews,
  reviewCallId,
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
  ts?: number,
): SessionMessage => ({
  role,
  parentTurnId,
  ts,
  blocks: [{ type: "text", text }],
});

const actionRequest = (action: unknown, parentTurnId?: string, ts?: number) =>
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
    ts,
  );

const verdict = (value: Record<string, unknown>) =>
  textMessage("assistant", JSON.stringify(value));

const callMessage = (
  id: string,
  turnId: string,
  input: string,
  output?: string,
  times?: { callTs?: number; resultTs?: number },
): SessionMessage[] => {
  const msgs: SessionMessage[] = [
    {
      role: "assistant",
      turnId,
      ts: times?.callTs,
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
    },
  ];
  if (output !== undefined || times?.resultTs !== undefined) {
    const text = output ?? "ok";
    msgs.push({
      role: "tool",
      turnId,
      ts: times?.resultTs,
      blocks: [
        {
          type: "tool_result",
          callId: id,
          status: output !== undefined ? "error" : "success",
          preview: text,
          lineCount: text.split("\n").length,
          totalLen: text.length,
          truncated: false,
        },
      ],
    });
  }
  return msgs;
};

const question = (turnId: string): SessionMessage => ({
  role: "user",
  turnId,
  blocks: [{ type: "text", text: "question" }],
});

describe("parseGuardianReviews", () => {
  it("extracts allow/deny verdicts with parent turns, call IDs, timestamps, and action signatures", () => {
    const reviews = parseGuardianReviews(reviewSession("guardian"), [
      actionRequest(
        {
          call_id: "call-1",
          tool: "exec_command",
          command: ["pwsh.exe", "-Command", "git add -- src/a.rs"],
          justification: "Stage the edited source file",
          cwd: "E:/repo",
        },
        "turn-1",
        1_796_623_433_787,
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
      callId: "call-1",
      requestedAt: 1_796_623_433_787,
      contextClues: ["Stage the edited source file", "E:/repo"],
      outcome: "allow",
      signature: "git add -- src/a.rs",
      riskLevel: "low",
      userAuthorization: "high",
    });
    expect(reviews[1]).toMatchObject({
      parentTurnId: "turn-2",
      callId: undefined,
      outcome: "deny",
      signature: "*** Begin Patch\n*** Update File: a.rs\n*** End Patch",
    });
  });

  it("extracts call IDs from supported field names", () => {
    expect(reviewCallId({ call_id: "c1" })).toBe("c1");
    expect(reviewCallId({ callId: "c2" })).toBe("c2");
    expect(reviewCallId({ tool_call_id: "c3" })).toBe("c3");
    expect(reviewCallId({ toolCallId: "c4" })).toBe("c4");
    expect(reviewCallId({ command: "git status" })).toBeUndefined();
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

describe("shared guardian logs", () => {
  it("loads the same direct log for both rollouts and assigns its records separately", () => {
    const a: SessionMeta = {
      providerId: "codex",
      sessionId: "thread",
      sourcePath: "/a.jsonl",
      createdAt: 1_000,
    };
    const b = { ...a, sourcePath: "/b.jsonl", createdAt: 5_000 };
    const guardian = {
      ...reviewSession("guardian"),
      parentSessionId: a.sessionId,
      createdAt: 1_100,
    };
    const child = {
      ...a,
      sessionId: "agent",
      sourcePath: "/child.jsonl",
      parentSessionId: a.sessionId,
    };
    const nested = { ...reviewSession("nested"), parentSessionId: "agent" };
    const lineage = buildSessionLineage([a, b, guardian, child, nested]);
    const log = [
      actionRequest({ call_id: "call", command: "git status" }, "A", 1_200),
      verdict({ outcome: "allow" }),
      actionRequest({ call_id: "call", command: "git diff" }, "B", 5_200),
      verdict({ outcome: "deny" }),
      actionRequest({ call_id: "missing" }, "B", 5_220),
      verdict({ outcome: "deny", rationale: "unlinked" }),
    ];
    for (const [parent, turnId, outcome] of [
      [a, "A", "allow"],
      [b, "B", "deny"],
    ] as const) {
      const files = guardianSessionsFor(parent, lineage);
      expect(files).toEqual([guardian]);
      const reviews = files.flatMap((file) => parseGuardianReviews(file, log));
      const messages = [question(turnId), ...callMessage("call", turnId, "cmd")];
      const { byStep, unmatched } = assignReviews(
        buildTurns(messages), messages, reviews, { hasSiblingSegments: true },
      );
      expect([...byStep.values()].flat().map((r) => r.outcome)).toEqual([outcome]);
      expect(unmatched.map((r) => r.rationale)).toEqual(
        turnId === "B" ? ["unlinked"] : [],
      );
    }
  });

  it("uses parent timestamps without letting merged child calls widen the window", () => {
    const messages = [
      question("B"),
      ...callMessage("call", "B", "git diff", undefined, {
        callTs: 5_000,
        resultTs: 5_400,
      }),
      ...callMessage("call", "sub:child:A", "git status", undefined, {
        callTs: 1_000,
        resultTs: 1_300,
      }).map((message) => ({ ...message, sourcePath: "/child.jsonl" })),
    ];
    const reviews = parseGuardianReviews(reviewSession("guardian"), [
      actionRequest({ call_id: "call" }, undefined, 1_200),
      verdict({ outcome: "allow" }),
      actionRequest({ call_id: "call" }, undefined, 5_200),
      verdict({ outcome: "deny" }),
    ]);
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, reviews, {
      hasSiblingSegments: true,
    });
    expect(byStep.get(turns[0].steps[0].id)).toEqual([reviews[1]]);
    expect(byStep.size).toBe(1);
    expect(unmatched).toEqual([]);
  });

  it("keeps only this segment's unlinked verdict when it has no tool steps", () => {
    const messages = [question("B")];
    const reviews = parseGuardianReviews(reviewSession("guardian"), [
      actionRequest({ command: "git status" }, "A"),
      verdict({ outcome: "allow" }),
      actionRequest({ command: "git diff" }, "B"),
      verdict({ outcome: "deny" }),
    ]);
    const { unmatched } = assignReviews(buildTurns(messages), messages, reviews, {
      hasSiblingSegments: true,
    });
    expect(unmatched).toEqual([reviews[1]]);
  });
});

describe("assignReviews", () => {
  it("matches reliably by callId even when commands are identical or prefixes differ", () => {
    const messages = [
      question("t1"),
      ...callMessage("call-1", "t1", 'exec_command({cmd:"cargo test"})'),
      ...callMessage("call-2", "t1", 'exec_command({cmd:"cargo test"})'),
    ];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t1",
        callId: "call-2",
        signature: "different representation",
        outcome: "deny",
      },
    ]);

    expect(unmatched).toHaveLength(0);
    expect(byStep.size).toBe(1);
    const matched = turns[0].steps.find((step) => byStep.has(step.id));
    expect(matched?.kind).toBe("tool");
    if (matched?.kind === "tool") {
      expect(matched.call?.id).toBe("call-2");
    }
  });

  it("marks a review unmatched when callId is present but does not match any step", () => {
    const messages = [
      question("t1"),
      ...callMessage("call-1", "t1", 'exec_command({cmd:"cargo test"})'),
    ];
    const turns = buildTurns(messages);
    const review: SecurityReview = {
      key: "r1",
      sessionId: "guardian",
      parentTurnId: "t1",
      callId: "call-missing",
      signature: "cargo test",
      outcome: "allow",
    };
    const { byStep, unmatched } = assignReviews(turns, messages, [review]);
    expect(byStep.size).toBe(0);
    expect(unmatched).toEqual([review]);
  });

  it("matches a review to the reviewed call in the same parent turn", () => {
    const messages = [
      question("t1"),
      ...callMessage(
        "call-1",
        "t1",
        'const r = await tools.exec_command({cmd:"git status --short"});',
      ),
      ...callMessage(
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

    const { byStep, unmatched } = assignReviews(turns, messages, reviews);
    expect(unmatched).toHaveLength(0);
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
    const messages = [question("t1"), ...callMessage("call-1", "t1", parentInput)];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t1",
        signature: script,
        outcome: "deny",
      },
    ]);

    expect(unmatched).toHaveLength(0);
    expect(byStep.size).toBe(1);
    expect(byStep.get(turns[0].steps[0].id)?.[0].outcome).toBe("deny");
  });

  it("keeps several reviews that audit one exec step on that step", () => {
    const messages = [
      question("t1"),
      ...callMessage(
        "call-1",
        "t1",
        'exec({code:"await tools.exec_command({cmd:\\"git add a\\"}); await tools.exec_command({cmd:\\"git add b\\"})"})',
      ),
    ];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, [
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
    expect(unmatched).toHaveLength(0);
    expect(byStep.get(turns[0].steps[0].id)).toHaveLength(2);
    expect(summarizeReviews(byStep.get(turns[0].steps[0].id)!)).toMatchObject({
      outcome: "allow",
    });
  });

  it("marks ambiguous identical calls without callId or rejection distinction as unmatched", () => {
    const messages = [
      question("t1"),
      ...callMessage("call-1", "t1", 'exec_command({cmd:"cargo test"})'),
      ...callMessage("call-2", "t1", 'exec_command({cmd:"cargo test"})'),
    ];
    const turns = buildTurns(messages);
    const r1: SecurityReview = {
      key: "r1",
      sessionId: "guardian",
      parentTurnId: "t1",
      signature: "cargo test",
      outcome: "allow",
    };
    const r2: SecurityReview = {
      key: "r2",
      sessionId: "guardian",
      parentTurnId: "t1",
      signature: "cargo test",
      outcome: "deny",
    };
    const { byStep, unmatched } = assignReviews(turns, messages, [r1, r2]);
    expect(byStep.size).toBe(0);
    expect(unmatched).toEqual([r1, r2]);
  });

  it("disambiguates identical calls when one was rejected and the other was not", () => {
    const messages = [
      question("t1"),
      ...callMessage("call-1", "t1", 'exec_command({cmd:"cargo test"})'),
      ...callMessage(
        "call-2",
        "t1",
        'exec_command({cmd:"cargo test"})',
        "Rejected(unacceptable risk)",
      ),
    ];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, [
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
        outcome: "deny",
      },
    ]);
    expect(unmatched).toHaveLength(0);
    expect(byStep.get(turns[0].steps[0].id)?.[0].outcome).toBe("allow");
    expect(byStep.get(turns[0].steps[1].id)?.[0].outcome).toBe("deny");
  });

  it("does not attach an unmatched review to an unrelated tool call in the turn", () => {
    const messages = [
      question("t1"),
      ...callMessage("call-1", "t1", 'exec_command({cmd:"git status"})'),
      question("t2"),
      ...callMessage(
        "call-2",
        "t2",
        'exec_command({cmd:"git diff"})',
        "Rejected(unrelated command)",
      ),
    ];
    const turns = buildTurns(messages);
    const review: SecurityReview = {
      key: "r1",
      sessionId: "guardian",
      parentTurnId: "t2",
      signature: "rm -rf /tmp/other",
      outcome: "deny",
    };
    const { byStep, unmatched } = assignReviews(turns, messages, [review]);
    expect(byStep.size).toBe(0);
    expect(unmatched).toEqual([review]);
  });

  it("does not leak a review to another turn when its parentTurnId has no tool steps", () => {
    const messages = [
      question("t1"),
      ...callMessage("call-1", "t1", 'exec_command({cmd:"git status"})'),
      question("t2"),
    ];
    const turns = buildTurns(messages);
    const review: SecurityReview = {
      key: "r1",
      sessionId: "guardian",
      parentTurnId: "t2",
      signature: "git status",
      outcome: "allow",
    };
    const { byStep, unmatched } = assignReviews(turns, messages, [review]);
    expect(byStep.size).toBe(0);
    expect(unmatched).toEqual([review]);
  });

  it("matches by execution window [callTs, resultTs] when an exec preview truncates the audited command", () => {
    const messages = [
      question("t1"),
      ...callMessage(
        "call-1",
        "t1",
        "const preamble = '...long js setup truncated before the audited command...';",
        undefined,
        { callTs: 10_000, resultTs: 15_000 },
      ),
      ...callMessage(
        "call-2",
        "t1",
        "const nextStep = '...another exec call...';",
        undefined,
        { callTs: 16_000, resultTs: 20_000 },
      ),
    ];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, [
      {
        key: "r1",
        sessionId: "guardian",
        parentTurnId: "t1",
        requestedAt: 10_040,
        signature: "git checkout -- src/app.tsx",
        outcome: "allow",
      },
    ]);
    expect(unmatched).toHaveLength(0);
    expect(byStep.size).toBe(1);
    expect(byStep.get(turns[0].steps[0].id)?.[0].key).toBe("r1");
  });

  it("disambiguates concurrent identical commands in the same timestamp window via justification/cwd", () => {
    const messages = [
      question("t1"),
      ...callMessage(
        "call-hub",
        "t1",
        '{"cmd":"git fetch --prune origin","justification":"Fetch hub repo"}',
        undefined,
        { callTs: 10_000, resultTs: 12_000 },
      ),
      ...callMessage(
        "call-link",
        "t1",
        '{"cmd":"git fetch --prune origin","justification":"Fetch link repo"}',
        undefined,
        { callTs: 10_002, resultTs: 12_100 },
      ),
    ];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, [
      {
        key: "r-link",
        sessionId: "guardian",
        parentTurnId: "t1",
        requestedAt: 10_040,
        signature: "git fetch --prune origin",
        contextClues: ["Fetch link repo"],
        outcome: "allow",
      },
    ]);
    expect(unmatched).toHaveLength(0);
    expect(byStep.size).toBe(1);
    expect(byStep.get(turns[0].steps[1].id)?.[0].key).toBe("r-link");
  });

  it("leaves a review unmatched when requestedAt falls outside all call execution windows and command does not match", () => {
    const messages = [
      question("t1"),
      ...callMessage(
        "call-1",
        "t1",
        'exec_command({cmd:"git status"})',
        undefined,
        { callTs: 10_000, resultTs: 11_000 },
      ),
    ];
    const turns = buildTurns(messages);
    const review: SecurityReview = {
      key: "r1",
      sessionId: "guardian",
      parentTurnId: "t1",
      requestedAt: 12_500,
      signature: "rm -rf /tmp/unrelated",
      outcome: "deny",
    };
    const { byStep, unmatched } = assignReviews(turns, messages, [review]);
    expect(byStep.size).toBe(0);
    expect(unmatched).toEqual([review]);
  });

  it("extends an async exec cell window through its matching wait call", () => {
    const messages: SessionMessage[] = [
      question("t1"),
      {
        role: "assistant",
        turnId: "t1",
        ts: 10_000,
        blocks: [
          {
            type: "tool_call",
            id: "exec-1",
            rawName: "exec",
            kind: "shell",
            title: "exec",
            inputPreview: "const setup = 'long script truncated before command';",
            inputTotalLen: 1500,
          },
        ],
      },
      {
        role: "tool",
        turnId: "t1",
        ts: 10_100,
        blocks: [
          {
            type: "tool_result",
            callId: "exec-1",
            status: "success",
            preview: "Script running with cell ID g7:16\nWall time 0.1 seconds",
            lineCount: 2,
            totalLen: 55,
            truncated: false,
          },
        ],
      },
      {
        role: "assistant",
        turnId: "t1",
        ts: 10_200,
        blocks: [
          {
            type: "tool_call",
            id: "wait-1",
            rawName: "wait",
            kind: "other",
            title: "wait",
            inputPreview: '{"cell_id":"g7:16","max_tokens":4000}',
            inputTotalLen: 37,
          },
        ],
      },
      {
        role: "tool",
        turnId: "t1",
        ts: 15_000,
        blocks: [
          {
            type: "tool_result",
            callId: "wait-1",
            status: "success",
            preview: "Script completed",
            lineCount: 1,
            totalLen: 16,
            truncated: false,
          },
        ],
      },
    ];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(turns, messages, [
      {
        key: "r-async",
        sessionId: "guardian",
        parentTurnId: "t1",
        requestedAt: 10_500,
        signature: "git add -- src/main.rs",
        outcome: "allow",
      },
    ]);
    expect(unmatched).toHaveLength(0);
    expect(byStep.size).toBe(1);
    const matched = turns[0].steps.find((step) => byStep.has(step.id));
    expect(matched?.kind).toBe("tool");
    if (matched?.kind === "tool") {
      expect(matched.call?.id).toBe("exec-1");
    }
  });

  it("ignores reviews belonging to sibling rollout segments when hasSiblingSegments is true", () => {
    const messages = [
      question("t-seg2"),
      ...callMessage("call-2", "t-seg2", 'exec_command({cmd:"git status"})', undefined, {
        callTs: 20_000,
        resultTs: 21_000,
      }),
    ];
    const turns = buildTurns(messages);
    const { byStep, unmatched } = assignReviews(
      turns,
      messages,
      [
        {
          key: "r-seg1",
          sessionId: "guardian",
          parentTurnId: "t-seg1",
          requestedAt: 5_000,
          signature: "git diff",
          outcome: "allow",
        },
        {
          key: "r-seg2",
          sessionId: "guardian",
          parentTurnId: "t-seg2",
          requestedAt: 20_100,
          signature: "git status",
          outcome: "allow",
        },
      ],
      { hasSiblingSegments: true },
    );
    expect(unmatched).toHaveLength(0);
    expect(byStep.size).toBe(1);
    expect(byStep.get(turns[0].steps[0].id)?.[0].key).toBe("r-seg2");
  });
});
