import { computed, onScopeDispose, ref, shallowRef } from "vue";
import { appUpdater } from "../services/appUpdater";
import { useMessageStore } from "../stores/messages";
import type { ApplicationUpdate, UpdateDownloadProgress } from "../types";

const messageKey = "application-update";
const phases = {
  connecting: { status: "正在连接下载服务器…", button: "正在连接…" },
  downloading: { status: "正在下载更新包", button: "正在下载…" },
  installing: { status: "下载完成，正在校验并安装…", button: "正在安装…" },
  restarting: { status: "正在重启应用…", button: "正在重启…" },
};

function updateFailure(error: unknown, phase: UpdateDownloadProgress["phase"]) {
  if (phase === "restarting") return "更新已安装，自动重启失败，请重新启动应用";
  // Tauri can reject with a string. Don't expose URLs (including signed query strings).
  const detail = (error instanceof Error ? error.message : String(error)).split("https://")[0];
  if (/signature|minisign|base64|invalid (byte|padding|last symbol)|签名/i.test(detail)) {
    return "更新包签名校验失败，请重新下载";
  }
  return phase === "installing" ? "更新安装失败，请重试" : "更新包下载失败，请检查网络后重试";
}

export function useAppUpdate() {
  const messages = useMessageStore();
  const updateInfo = shallowRef<ApplicationUpdate | null>(null);
  const updateOpen = ref(false);
  const updateChecking = ref(false);
  const updateProgress = shallowRef<UpdateDownloadProgress | null>(null);
  const updateInstalling = computed(() => updateProgress.value !== null);
  const restartPending = ref(false);
  const waiting = ref(false);
  const downloadSpeed = ref<number | null>(null);
  const updateStatus = computed(() => {
    if (!updateProgress.value) return "";
    return waiting.value ? "正在等待网络响应，请检查网络或系统代理…" : phases[updateProgress.value.phase].status;
  });
  const updateButton = computed(() => {
    if (!updateProgress.value) return restartPending.value ? "重启应用" : "立即更新";
    return waiting.value ? "等待网络…" : phases[updateProgress.value.phase].button;
  });
  let speedTimer: number | undefined;
  let idleTimer: number | undefined;
  let disposed = false;

  function stopSampling() {
    window.clearInterval(speedTimer);
    window.clearTimeout(idleTimer);
    waiting.value = false;
    downloadSpeed.value = null;
  }

  function resetIdleTimer() {
    waiting.value = false;
    window.clearTimeout(idleTimer);
    idleTimer = window.setTimeout(() => { waiting.value = true; }, 10_000);
  }

  function trackDownload() {
    let bytes = 0;
    const samples = [{ at: performance.now(), bytes }];
    resetIdleTimer();
    speedTimer = window.setInterval(() => {
      const now = performance.now();
      // Average the last three one-second intervals using actual elapsed time.
      const first = samples[0];
      const elapsed = now - first.at;
      if (elapsed > 0) downloadSpeed.value = Math.round((bytes - first.bytes) * 1000 / elapsed);
      samples.push({ at: now, bytes });
      if (samples.length > 3) samples.shift();
    }, 1000);

    return (progress: UpdateDownloadProgress) => {
      if (disposed) return;
      if (progress.phase === "installing") {
        stopSampling();
      } else if (progress.downloadedBytes > bytes) {
        bytes = progress.downloadedBytes;
        resetIdleTimer();
      }
      updateProgress.value = progress;
    };
  }

  async function checkUpdate() {
    if (updateChecking.value || updateOpen.value) return;
    if (restartPending.value) { updateOpen.value = true; return; }
    updateChecking.value = true;
    messages.removeMessage(messageKey);
    try {
      const info = await appUpdater.check();
      if (disposed) return;
      updateInfo.value = info;
      updateOpen.value = Boolean(info);
      if (!info) messages.showMessage(`当前已是最新版本 ${__APP_VERSION__}`, "success", { key: messageKey });
    } catch (error) {
      if (disposed) return;
      updateInfo.value = null;
      const message = /request|network|connect|timed? ?out|dns|proxy|fetch failed/i.test(String(error))
        ? "无法连接 GitHub，请检查网络或系统代理后重试"
        : "检查更新失败，请稍后重试";
      messages.showMessage(message, "danger", { key: messageKey });
    } finally {
      updateChecking.value = false;
    }
  }

  function closeUpdate() {
    if (!updateInstalling.value) updateOpen.value = false;
  }

  async function installUpdate() {
    if (!updateOpen.value || !updateInfo.value || updateInstalling.value) return;
    messages.removeMessage(messageKey);
    updateProgress.value = { phase: "connecting", downloadedBytes: 0, totalBytes: null, percent: null };
    try {
      if (!restartPending.value) {
        await appUpdater.install(trackDownload());
        if (disposed) return;
        stopSampling();
        restartPending.value = true;
      }
      updateProgress.value = { ...updateProgress.value, phase: "restarting" };
      await appUpdater.relaunch();
    } catch (error) {
      stopSampling();
      if (disposed) return;
      messages.showMessage(updateFailure(error, updateProgress.value.phase), "danger", { key: messageKey });
      updateProgress.value = null;
    }
  }

  onScopeDispose(() => {
    disposed = true;
    stopSampling();
  });

  return {
    updateInfo, updateOpen, updateChecking, updateInstalling, updateProgress,
    downloadSpeed, updateStatus, updateButton, checkUpdate, installUpdate, closeUpdate,
  };
}
