import { OptionSelect } from "@/components/ui/option-select";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useHarnessDescriptors } from "@/lib/harnessRegistry";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useTranslation } from "react-i18next";
import { RefreshCw, Folder } from "lucide-react";
import { sessionsApi } from "@/lib/api";
import type { SessionMeta } from "@/types";
import { useSessionTranscript } from "@/lib/query/sessions";
import { AppPageHeader } from "@/components/shell/AppPageHeader";
import { SessionReader } from "@/components/sessions/reader/SessionReader";
import { guardianSessionsFor } from "@/components/sessions/reader/reviews";
import { SessionItem } from "@/components/sessions/SessionItem";
import { Button } from "@/components/ui/button";
import { SearchField } from "@/components/ui/search-field";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { toast } from "@/lib/toast";
import {
  getSessionKey,
  getSessionLineageKey,
  buildSessionLineage,
  getDeletableDescendants,
  deleteSessionTargets,
  filterChildrenForSegment,
  getSessionSegments,
  isReviewSession,
  isSubagentSession,
  planSessionDeletion,
} from "@/components/sessions/utils";
import { extractErrorMessage } from "@/utils/errorUtils";
import { APP_DISPLAY_NAME } from "@/components/shell/AppGlyph";

type SessionListRow =
  | { kind: "heading"; key: string }
  | { kind: "session"; session: SessionMeta; first: boolean; last: boolean };

export function SessionsPage({ onSettings }: { onSettings: () => void }) {
  const { i18n } = useTranslation();
  const l = (zh: string, en: string) =>
    i18n.language.startsWith("zh") ? zh : en;
  const client = useQueryClient();
  const list = useQuery({
    queryKey: ["sessions"],
    queryFn: sessionsApi.list,
    refetchInterval: 60000,
    staleTime: 30000,
  });
  const [selected, setSelected] = useState<SessionMeta | null>(null);
  const [readerParent, setReaderParent] = useState<SessionMeta | null>(null);
  const [search, setSearch] = useState("");
  const [app, setApp] = useState("all");
  const [group, setGroup] = useState("project");
  const [deleting, setDeleting] = useState<SessionMeta | null>(null);
  const [busy, setBusy] = useState(false);
  const [selection, setSelection] = useState(false);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const listScrollRef = useRef<HTMLDivElement>(null);
  const listOffset = useRef(0);
  const harnesses = useHarnessDescriptors();
  const visibleHarnessIds = harnesses.map((h) => h.id).join(",");
  useEffect(() => {
    const visible = new Set(visibleHarnessIds.split(","));
    if (app !== "all" && !visible.has(app)) setApp("all");
  }, [visibleHarnessIds, app]);
  const transcript = useSessionTranscript(
    selected?.providerId,
    selected?.sourcePath,
    selected?.sessionId,
  );
  const copy = (s: string, message?: string) =>
    void navigator.clipboard
      .writeText(s)
      .then(() => toast.success(message || l("已复制", "Copied")))
      .catch((e) => toast.error(String(e)));
  const all = useMemo(() => list.data ?? [], [list.data]);
  const lineage = useMemo(() => buildSessionLineage(all), [all]);
  const rows = useMemo(
    () => {
      const query = search.trim().toLowerCase();
      return lineage.roots.filter((s) => {
        if (app !== "all" && s.providerId !== app) return false;
        if (isReviewSession(s)) return false;
        if (!query) return true;
        return [s, ...lineage.descendants(s)].some((item) =>
          `${item.title} ${item.summary} ${item.projectDir} ${item.sessionId}`
            .toLowerCase()
            .includes(query),
        );
      });
    },
    [lineage, app, search],
  );
  const selectedChildren = useMemo(
    () => (selected ? lineage.descendants(selected) : []),
    [lineage, selected],
  );
  const selectedHasSiblingSegments = useMemo(
    () => (selected ? getSessionSegments(selected, all).length > 1 : false),
    [all, selected],
  );
  const selectedSegmentChildren = useMemo(
    () =>
      selected
        ? filterChildrenForSegment(selected, all, selectedChildren)
        : [],
    [all, selected, selectedChildren],
  );
  const selectedSubagents = useMemo(
    () => selectedSegmentChildren.filter(isSubagentSession),
    [selectedSegmentChildren],
  );
  const selectedReviews = useMemo(
    () => (selected ? guardianSessionsFor(selected, lineage) : []),
    [selected, lineage],
  );
  const selectedUsageChildIds = useMemo(
    () =>
      [...new Set(selectedChildren.map((child) => child.sessionId))].sort(),
    [selectedChildren],
  );
  const openSubagent = (child: SessionMeta) => {
    setReaderParent(selected);
    setSelected(child);
  };
  const closeReader = () => {
    if (readerParent) {
      setSelected(readerParent);
      setReaderParent(null);
    } else {
      setSelected(null);
    }
  };
  const deletingChildren = useMemo(
    () =>
      deleting
        ? getDeletableDescendants(deleting, all, lineage)
        : [],
    [all, deleting, lineage],
  );
  const index = rows.findIndex(
    (s) =>
      s.sourcePath === selected?.sourcePath &&
      s.sessionId === selected?.sessionId &&
      s.providerId === selected?.providerId,
  );
  const remove = async (includeChildren: boolean) => {
    if (!deleting?.sourcePath) return;
    setBusy(true);
    try {
      const targets = planSessionDeletion(
        deleting,
        deletingChildren,
        includeChildren,
      );
      const result = await deleteSessionTargets(targets, sessionsApi.delete);
      if (result.deleted.length > 0) {
        const deletedKeys = new Set(result.deleted.map(getSessionKey));
        if (selected && deletedKeys.has(getSessionKey(selected))) {
          if (readerParent && !deletedKeys.has(getSessionKey(readerParent))) {
            setSelected(readerParent);
          } else {
            setSelected(null);
          }
          setReaderParent(null);
        } else if (
          readerParent &&
          deletedKeys.has(getSessionKey(readerParent))
        ) {
          setReaderParent(null);
        }
        setDeleting(null);
        await client.invalidateQueries();
      }
      if (result.failed) {
        const reason =
          extractErrorMessage(result.failed.error) ||
          String(result.failed.error);
        toast.error(
          result.deleted.length > 0
            ? l(
                `已删除 ${result.deleted.length} 个会话文件，其余删除失败：${reason}`,
                `Deleted ${result.deleted.length} session file(s), but remaining deletion failed: ${reason}`,
              )
            : reason,
        );
        return;
      }
      toast.success(
        l(
          "会话已删除，已采集用量继续保留",
          "Session deleted; collected usage retained",
        ),
      );
    } finally {
      setBusy(false);
    }
  };
  const listRows = useMemo(() => {
    const groups = new Map<string, SessionMeta[]>();
    for (const s of rows) {
      const key = group === "project"
        ? s.projectDir || (i18n.language.startsWith("zh") ? "其他会话" : "Other sessions")
        : new Date(s.lastActiveAt || s.createdAt || 0).toLocaleDateString();
      const entries = groups.get(key);
      if (entries) entries.push(s);
      else groups.set(key, [s]);
    }
    const result: SessionListRow[] = [];
    for (const [key, sessions] of groups) {
      result.push({ kind: "heading", key });
      sessions.forEach((session, i) => result.push({
        kind: "session", session, first: i === 0, last: i === sessions.length - 1,
      }));
    }
    return result;
  }, [rows, group, i18n.language]);
  const virtualizer = useVirtualizer({
    count: listRows.length,
    getScrollElement: () => listScrollRef.current,
    estimateSize: (i) => listRows[i]?.kind === "heading" ? 40 : 56,
    getItemKey: (i) => {
      const row = listRows[i];
      if (!row) return i;
      return row.kind === "heading" ? `group:${row.key}` : `session:${getSessionKey(row.session)}`;
    },
    overscan: 8,
    initialOffset: () => listOffset.current,
  });
  useLayoutEffect(() => {
    if (!selected && listScrollRef.current) {
      listScrollRef.current.scrollTop = listOffset.current;
    }
  }, [selected]);
  const resetListOffset = () => {
    listOffset.current = 0;
    if (listScrollRef.current) listScrollRef.current.scrollTop = 0;
  };
  return (
    <>
      {selected ? (
        <SessionReader
          session={selected}
          subagents={selectedSubagents}
          reviews={selectedReviews}
          usageChildIds={selectedUsageChildIds}
          hasSiblingSegments={selectedHasSiblingSegments}
          backToParent={
            readerParent
              ? readerParent.title || readerParent.sessionId
              : undefined
          }
          onOpenSubagent={openSubagent}
          appName={APP_DISPLAY_NAME[selected.providerId] ?? selected.providerId}
          transcript={transcript}
          listQuery={search}
          launchTerminal={null}
          hasPrev={!readerParent && index > 0}
          hasNext={!readerParent && index >= 0 && index < rows.length - 1}
          onPrev={() => setSelected(rows[index - 1])}
          onNext={() => setSelected(rows[index + 1])}
          onBack={closeReader}
          onLaunch={() => copy(selected.resumeCommand || "")}
          onCopy={(text, message) => copy(text, message)}
          onOpenTerminalSettings={onSettings}
          onReload={() => void transcript.refetch()}
          onDelete={() => setDeleting(selected)}
        />
      ) : (
        <>
          <AppPageHeader
            title={l("会话", "Sessions")}
            titleExtra={
              <span className="text-caption text-fg-3">{rows.length}</span>
            }
            actions={
              <Button
                variant="neutral"
                size="compact"
                onClick={() => void list.refetch()}
              >
                <RefreshCw size={14} />
                {l("刷新", "Refresh")}
              </Button>
            }
          />
          <div className="scope-page flex flex-col overflow-hidden">
            <div className="flex shrink-0 items-center gap-3 mb-6">
              <SearchField
                className="max-w-sm flex-1"
                placeholder={l(
                  "搜索会话、项目、ID…",
                  "Search sessions, projects, IDs…",
                )}
                value={search}
                onValueChange={(value) => {
                  resetListOffset();
                  setSearch(value);
                }}
                clearLabel={l("清除搜索", "Clear search")}
              />
              <OptionSelect
                aria-label="Session harness"
                className="scope-select"
                value={app}
                onValueChange={(value) => {
                  resetListOffset();
                  setApp(value);
                }}
              >
                <option value="all">{l("全部应用", "All applications")}</option>
                {harnesses.map((h) => (
                  <option key={h.id} value={h.id}>
                    {h.name}
                  </option>
                ))}
              </OptionSelect>
              <OptionSelect
                aria-label="Session grouping"
                className="scope-select"
                value={group}
                onValueChange={(value) => {
                  resetListOffset();
                  setGroup(value);
                }}
              >
                <option value="project">{l("按项目分组", "By project")}</option>
                <option value="time">{l("按时间分组", "By date")}</option>
              </OptionSelect>
            </div>
            {list.isLoading && <p>{l("读取会话中…", "Loading sessions…")}</p>}
            {list.isError && (
              <p className="text-danger-text">{String(list.error)}</p>
            )}
            {!list.isLoading && rows.length === 0 && (
              <div className="scope-card text-center text-fg-2 py-12">
                {l(
                  "没有找到会话。可在「应用」页配置日志目录。",
                  "No sessions found. Configure log directories in Applications.",
                )}
              </div>
            )}
            <div
              ref={listScrollRef}
              role="region"
              onScroll={(event) => { listOffset.current = event.currentTarget.scrollTop; }}
              className="min-h-0 flex-1 overflow-y-auto overscroll-contain"
              aria-label={l("会话列表", "Session list")}
            >
              <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
                {virtualizer.getVirtualItems().map((item) => {
                  const row = listRows[item.index];
                  if (!row) return null;
                  const position = {
                    height: item.size,
                    transform: `translateY(${item.start}px)`,
                  };
                  if (row.kind === "heading") return (
                    <div key={item.key} className="absolute left-0 top-0 w-full" style={position}>
                      <h2 className="flex h-full items-center gap-2 text-caption text-fg-2">
                        <Folder size={13} />{row.key}
                      </h2>
                    </div>
                  );
                  const s = row.session;
                  return (
                    <div key={item.key} className="absolute left-0 top-0 w-full" style={position}>
                      <div className={`h-full overflow-hidden border-x border-border ${row.first ? "rounded-t-panel border-t" : ""} ${row.last ? "rounded-b-panel border-b" : ""}`}>
                        <SessionItem
                          session={s}
                          subagentCount={
                            new Set(
                              filterChildrenForSegment(
                                s,
                                all,
                                lineage.descendants(s).filter(isSubagentSession),
                              ).map(getSessionLineageKey),
                            ).size
                          }
                          showAppIcon
                          showDir={group !== "project"}
                          selectionMode={selection}
                          isChecked={checked.has(getSessionKey(s))}
                          searchQuery={search}
                          launchTerminal={null}
                          bordered={!row.first}
                          openButtonId={`open-${s.sessionId}`}
                          onOpen={() => setSelected(s)}
                          onToggleChecked={(value) =>
                            setChecked((old) => {
                              const next = new Set(old);
                              value
                                ? next.add(getSessionKey(s))
                                : next.delete(getSessionKey(s));
                              return next;
                            })
                          }
                          onStartSelect={() => setSelection(true)}
                          onLaunch={() => copy(s.resumeCommand || "")}
                          onCopyResume={() => copy(s.resumeCommand || "")}
                          onCopyId={() => copy(s.sessionId)}
                          onCopySource={() => copy(s.sourcePath || "")}
                          onDelete={() => setDeleting(s)}
                        />
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          </div>
        </>
      )}
      <ConfirmDialog
        isOpen={!!deleting}
        title={l("删除本机会话", "Delete local session")}
        message={l(
          "删除当前原始会话文件；删除前会采集并保存用量，历史统计继续保留。最近仍在写入的会话不能删除。",
          "Delete the selected original session file after collecting its usage. Historical usage is retained. Recently active sessions cannot be deleted.",
        )}
        checkboxLabel={
          deletingChildren.length > 0
            ? l(
                `同时删除 ${deletingChildren.length} 个关联子会话文件（子代理 / 审核记录）`,
                `Also delete ${deletingChildren.length} linked child session file(s) (subagents / reviews)`,
              )
            : undefined
        }
        checkboxDefaultChecked={false}
        pending={busy}
        onCancel={() => setDeleting(null)}
        onConfirm={(includeChildren) => void remove(includeChildren)}
      />
    </>
  );
}
