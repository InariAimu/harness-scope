import { describe, expect, it } from "vitest";
import type { SessionMessage, SessionMeta } from "@/types";
import { buildSessionLineage, filterChildrenForSegment } from "../utils";
import { getAgentReaderStyle } from "./agentStyles";
import { transcriptToMarkdown } from "./exportMarkdown";
import { assignSubagents, groupSubagentSegments, mergeSubagentMessages, type SubagentTranscript } from "./subagents";
import { selectMessageVersions } from "./versions";
import { buildTurns } from "./turns";

const session = (sessionId: string, createdAt?: number): SessionMeta => ({
  providerId: "codex",
  sessionId,
  sourcePath: `C:/logs/${sessionId}.jsonl`,
  subagentName: "research",
  createdAt,
});

const message = (
  id: string,
  role: string,
  ts: number,
  text: string,
  turnId?: string,
): SessionMessage => ({
  id,
  role,
  ts,
  turnId,
  blocks: [{ type: "text", text }],
});

describe("mergeSubagentMessages", () => {
  it("inserts a child after the parent turn that was active when it started", () => {
    const parent = [
      message("p1", "user", 100, "question one", "t1"),
      message("p2", "assistant", 200, "answer one", "t1"),
      message("p3", "user", 400, "question two", "t2"),
    ];
    const child = [
      message("antigravity:initialization", "system", 0, "private system prompt"),
      message("c1", "user", 300, "delegated task", "t1"),
      message("c2", "assistant", 350, "delegated answer", "t1"),
    ];

    const merged = mergeSubagentMessages(parent, [
      { session: session("child"), messages: child },
    ]);

    expect(merged.map((item) => item.id)).toEqual([
      "p1",
      "p2",
      "c1",
      "c2",
      "p3",
    ]);
    expect(merged[2].blocks?.[0]).toEqual({
      type: "event",
      kind: "sub_agent",
      text: "research",
    });
    expect(merged[2].sourcePath).toBe("C:/logs/child.jsonl");
    expect(merged[2].turnId).toBe("sub:child:t1");
    expect(merged.some((item) => item.id === "antigravity:initialization")).toBe(false);
  });

  it("retains both files of a single agent in the reader and Markdown, even with reused ids", () => {
    const root = session("root", 100);
    const first = { ...session("agent", 200), parentSessionId: "root", sourcePath: "/a.jsonl" };
    const second = { ...first, createdAt: 300, sourcePath: "/b.jsonl" };
    const all = [second, first, first, root];
    const files = filterChildrenForSegment(root, all, buildSessionLineage(all).descendants(root));
    expect(files).toHaveLength(2);
    expect(groupSubagentSegments(files)).toEqual([[first, second]]);

    const merged = mergeSubagentMessages(
      [message("parent", "user", 100, "parent question", "t1")],
      files.map((file): SubagentTranscript => ({
        session: file,
        messages: [
          {
            ...message("q", "user", file.createdAt!, "task", "t1"),
            versionGroup: "reused",
            versionIndex: 0,
            versionSelected: true,
          },
          {
            role: "assistant",
            turnId: "t1",
            blocks: [{
              type: "tool_call", id: "call", rawName: "invoke_subagent",
              kind: "agent", title: "invoke_subagent", inputPreview: "{}", inputTotalLen: 2,
            }],
          },
          {
            role: "tool",
            turnId: "t1",
            blocks: [{
              type: "tool_result", callId: "call", status: "success",
              preview: file.sourcePath!, totalLen: 8, lineCount: 1, truncated: false,
            }],
          },
          message("reply", "assistant", file.createdAt! + 1, file === first ? "body A" : "body B", "t1"),
        ],
      })),
    );
    const turns = buildTurns(selectMessageVersions(merged, {}));
    expect(turns.map((turn) => turn.sourcePath)).toEqual([undefined, "/a.jsonl", "/b.jsonl"]);
    expect(new Set(turns.map((turn) => turn.key)).size).toBe(3);
    for (const turn of turns.slice(1)) {
      expect(turn.question?.text).toBe("task");
      expect(turn.steps.find((step) => step.kind === "tool")?.result?.preview).toBe(turn.sourcePath);
    }
    expect(turns.slice(1).map((turn) => turn.final?.text)).toEqual(["body A", "body B"]);
    const assignment = assignSubagents(turns, files);
    expect(assignment.byStep.size).toBe(0);
    expect([...assignment.counts]).toEqual([[0, 1]]);
    const markdown = transcriptToMarkdown("root", turns, {
      appName: "Codex", youLabel: "User", style: getAgentReaderStyle("codex"), t: (key) => key,
    });
    expect(markdown.match(/body [AB]/g)).toEqual(["body A", "body B"]);
  });

  it("appends children without timestamps and keeps messages without blocks readable", () => {
    const parent = [message("p1", "user", 100, "question")];
    const child: SessionMessage[] = [
      {
        id: "c1",
        role: "assistant",
        content: "legacy text",
      },
    ];

    const merged = mergeSubagentMessages(parent, [
      { session: session("child"), messages: child },
    ]);

    expect(merged).toHaveLength(3);
    expect(merged[1].blocks?.[0]).toEqual({
      type: "event",
      kind: "sub_agent",
      text: "research",
    });
    expect(merged[2].id).toBe("c1");
    expect(merged[2].content).toBe("legacy text");
  });

  it("keeps a subagent without user turns as its own readable turn", () => {
    const parent = [
      message("p1", "user", 100, "question", "t1"),
      message("p2", "assistant", 200, "answer", "t1"),
    ];
    const child: SessionMessage[] = [
      {
        id: "c1",
        role: "assistant",
        ts: 300,
        blocks: [
          {
            type: "tool_call",
            id: "call-1",
            rawName: "read_file",
            kind: "read",
            title: "read_file",
            inputPreview: '{"path":"a"}',
            inputTotalLen: 12,
          },
        ],
      },
      message("c2", "assistant", 350, "subagent final answer"),
      {
        id: "c3",
        role: "tool",
        ts: 360,
        blocks: [
          {
            type: "tool_result",
            callId: "call-1",
            status: "success",
            preview: "file body",
            totalLen: 9,
            lineCount: 1,
            truncated: false,
          },
        ],
      },
    ];

    const merged = mergeSubagentMessages(parent, [
      { session: session("child"), messages: child },
    ]);
    expect(merged[2].turnId).toBe("sub:child:all");

    const turns = buildTurns(merged);
    expect(turns).toHaveLength(2);
    expect(turns[1].leadingEvents[0].block.kind).toBe("sub_agent");
    expect(turns[1].steps.some((step) => step.kind === "tool")).toBe(true);
    expect(turns[1].final?.text).toBe("subagent final answer");
  });
});

describe("assignSubagents", () => {
  const invoke = (id: string, ts: number, turnId: string): SessionMessage => ({
    id,
    role: "assistant",
    ts,
    turnId,
    blocks: [
      {
        type: "tool_call",
        id,
        rawName: "invoke_subagent",
        kind: "agent",
        title: "invoke_subagent",
        inputPreview: "{}",
        inputTotalLen: 2,
      },
    ],
  });

  it("pairs invoke_subagent steps with subagents and counts each turn", () => {
    const turns = buildTurns([
      invoke("call-1", 100, "t1"),
      message("q2", "user", 200, "second question", "t2"),
      invoke("call-2", 210, "t2"),
    ]);
    const { byStep, counts } = assignSubagents(turns, [
      session("first", 150),
      session("second", 220),
    ]);
    expect(byStep.size).toBe(2);
    expect(counts.get(0)).toBe(1);
    expect(counts.get(1)).toBe(1);
  });

  it("falls back to start time when the agent has no invoke step", () => {
    const turns = buildTurns([
      message("q1", "user", 100, "first question", "t1"),
      message("a1", "assistant", 150, "first answer", "t1"),
      message("q2", "user", 500, "second question", "t2"),
      message("a2", "assistant", 550, "second answer", "t2"),
    ]);
    const { byStep, counts } = assignSubagents(turns, [
      session("first", 200),
      session("second", 600),
    ]);
    expect(byStep.size).toBe(0);
    expect(counts.get(0)).toBe(1);
    expect(counts.get(1)).toBe(1);
  });
});
