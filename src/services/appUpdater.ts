import { isTauri } from "@tauri-apps/api/core";
import { relaunch } from "@tauri-apps/plugin-process";
import { check, type DownloadEvent, type Update } from "@tauri-apps/plugin-updater";
import type { ApplicationUpdate, UpdateDownloadProgress } from "../types";

let pendingUpdate: Update | null = null;

export const appUpdater = {
  async check(): Promise<ApplicationUpdate | null> {
    if (!isTauri()) return null;

    if (pendingUpdate) {
      await pendingUpdate.close();
      pendingUpdate = null;
    }

    pendingUpdate = await check({ timeout: 15_000 });
    if (!pendingUpdate) return null;

    return {
      currentVersion: pendingUpdate.currentVersion,
      version: pendingUpdate.version,
      date: pendingUpdate.date ?? null,
      body: pendingUpdate.body ?? null,
    };
  },

  async install(
    onProgress: (progress: UpdateDownloadProgress) => void,
  ): Promise<void> {
    const update = pendingUpdate;
    if (!update) throw new Error("请先检查可用更新");

    let totalBytes: number | null = null;
    let downloadedBytes = 0;
    let finished = false;
    const report = (event: DownloadEvent) => {
      if (finished) return;
      if (event.event === "Started") {
        const size = event.data.contentLength;
        totalBytes = size && size > 0 ? size : null;
      } else if (event.event === "Progress") {
        downloadedBytes += event.data.chunkLength;
      } else {
        // Finished precedes signature verification and the native installer.
        finished = true;
      }
      onProgress({
        phase: finished ? "installing" : "downloading",
        downloadedBytes,
        totalBytes,
        percent: totalBytes !== null
          ? Math.min(100, Math.floor(downloadedBytes * 100 / totalBytes))
          : null,
      });
    };

    try {
      await update.downloadAndInstall(report, { timeout: 120_000 });
    } finally {
      // The IPC channel may still deliver events after a failed attempt.
      finished = true;
    }
    pendingUpdate = null;
  },

  relaunch,

  async clear(): Promise<void> {
    if (!pendingUpdate) return;
    await pendingUpdate.close();
    pendingUpdate = null;
  },
};
