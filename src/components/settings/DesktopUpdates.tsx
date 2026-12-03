import { useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { command } from "@/lib/client";
import { toast } from "@/lib/toast";

type InstallProgress = { phase: "downloading"; percent: number } | { phase: "verifying" };
type UpdateStatus =
  | { phase: "idle" | "checking" | "current" }
  | { phase: "available"; version: string }
  | { phase: "installing"; version: string; progress?: InstallProgress };

const releasesUrl = "https://github.com/InariAimu/harness-scope/releases/latest";

export function DesktopUpdates() {
  const { i18n } = useTranslation();
  const l = (zh: string, en: string) => i18n.language.startsWith("zh") ? zh : en;
  const enabled = useQuery({
    queryKey: ["desktop-updates-enabled"],
    queryFn: () => invoke<boolean>("desktop_updates_enabled"),
    staleTime: Infinity,
  });
  const [status, setStatus] = useState<UpdateStatus>({ phase: "idle" });
  const [error, setError] = useState<string>();

  async function check() {
    setStatus({ phase: "checking" });
    setError(undefined);
    try {
      const version = await invoke<string | null>("desktop_check_update");
      setStatus(version ? { phase: "available", version } : { phase: "current" });
    } catch (cause) {
      setError(l("检查更新失败：", "Could not check for updates: ") + String(cause));
      setStatus({ phase: "idle" });
    }
  }

  async function install(version: string) {
    setStatus({ phase: "installing", version });
    setError(undefined);
    const progress = new Channel<InstallProgress>();
    progress.onmessage = (event) => setStatus((current) =>
      current.phase === "installing" ? { ...current, progress: event } : current,
    );
    try {
      await invoke("desktop_install_update", { version, progress });
    } catch (cause) {
      setError(l("更新安装失败：", "Could not install the update: ") + String(cause));
      setStatus({ phase: "available", version });
    }
  }

  const installing = status.phase === "installing";
  const progressText = installing
    ? status.progress?.phase === "verifying"
      ? l("正在验证安装包签名…", "Verifying the installer signature…")
      : l("正在下载安装包…", "Downloading the installer…")
    : undefined;
  const percent = installing && status.progress?.phase === "downloading"
    ? status.progress.percent
    : undefined;
  return (
    <section className="mt-5 space-y-2 border-t border-border pt-4" aria-label={l("应用更新", "Application updates")}>
      <h3 className="font-medium">{l("应用更新", "Application updates")}</h3>
      {enabled.isError && (
        <Button variant="neutral" onClick={() => void enabled.refetch()}>
          {l("读取更新配置失败，重试", "Could not load update settings. Retry")}
        </Button>
      )}
      {enabled.data === false && (
        <p className="text-caption text-fg-3">
          {l("从 GitHub 发行版下载并运行 Windows 安装包（*-setup.exe），再从开始菜单打开，即可在此更新。", "Download and run the Windows installer (*-setup.exe) from GitHub Releases, then open the app from the Start menu to check for updates here.")}
        </p>
      )}
      {enabled.data && (
        <>
          <div className="flex flex-wrap gap-2">
            <Button variant="neutral" disabled={status.phase === "checking" || installing} onClick={() => void check()}>
              {status.phase === "checking" ? l("正在检查…", "Checking…") : l("检查更新", "Check for updates")}
            </Button>
            {status.phase === "available" && (
              <Button onClick={() => void install(status.version)}>
                {l(`下载并安装 v${status.version}`, `Download and install v${status.version}`)}
              </Button>
            )}
          </div>
          <div role="status" className="text-caption text-fg-3">
            {status.phase === "current" && l("已是最新版本。", "You’re on the latest version.")}
            {status.phase === "available" && l("安装时应用会关闭，安装完成后重新打开。", "The app will close for installation and reopen when it completes.")}
            {progressText && <p>{progressText}{percent !== undefined && ` ${percent}%`}</p>}
          </div>
          {error && <p role="alert" className="break-all text-caption text-danger-text">{error}</p>}
        </>
      )}
      <Button variant="link" className="px-0" onClick={() => void command("open_external", { url: releasesUrl })
        .catch((cause) => toast.error(String(cause)))}>
        {l("查看 GitHub 发行版", "View GitHub release")}
      </Button>
    </section>
  );
}
