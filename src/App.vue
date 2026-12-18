<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { Check, ChevronsUpDown, CircleAlert, CircleCheck, Database, Download, Edit3, ExternalLink, Eye, EyeOff, Folder, ImagePlus, Info, LoaderCircle, Plus, RefreshCw, Rocket, Server, Trash2, TriangleAlert } from "lucide-vue-next";
import { isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import DesktopTitlebar from "./components/DesktopTitlebar.vue";
import AppTooltip from "./components/AppTooltip.vue";
import ModalDialog from "./components/ModalDialog.vue";
import WorkspaceGate from "./components/WorkspaceGate.vue";
import OpenAILogo from "./components/OpenAILogo.vue";
import { appUpdater } from "./services/appUpdater";
import { backend } from "./services/backend";
import { useImageMcp } from "./composables/useImageMcp";
import { useWorkspaceStore } from "./stores/workspace";
import { useMessageStore, type MessageTone } from "./stores/messages";
import type { ApplicationUpdate, ProviderConfigInput, ProviderConfigView, ProviderSessionRecord, ProviderBucket } from "./types";

const workspace = useWorkspaceStore();
const messages = useMessageStore();
const {
  busy: imageMcpBusy, checking: imageMcpChecking, eligible: imageMcpEligible, status: imageMcpStatus,
  blockedByProvider: imageMcpBlockedByProvider,
  label: imageMcpLabel, prompt: imageMcpPrompt, prepare: prepareImageMcp,
  confirm: confirmImageMcp, close: closeImageMcp, refresh: refreshImageMcp,
} = useImageMcp(
  computed(() => workspace.activeProfile?.discoveryState === "pending" ? null : workspace.activeProfileId),
  computed(() => workspace.providerBuckets.find((provider) => provider.isCurrent)?.providerId ?? null),
  computed(() => workspace.providerConfigSwitching),
);
const appVersion = __APP_VERSION__;
const configDialog = ref<"add" | "edit" | null>(null);
const configDraft = ref<ProviderConfigInput>({ profileId: "", providerId: "", baseUrl: "", apiKey: "", template: "other" });
const configUse711Ev = ref(false);
const configSaving = ref(false);
const configKeyVisible = ref(false);
const cleanupOpen = ref(false);
const cleanupLoading = ref(false);
const cleanupProviderId = ref<string | null>(null);
const cleanupSessions = ref<ProviderSessionRecord[]>([]);
const cleanupSelected = ref<string[]>([]);
const forcePrompt = ref(false);
const pendingOperation = ref<(() => Promise<void>) | null>(null);
const pendingOperationLabel = ref("当前操作");
const operationBusy = ref(false);
const switchPrompt = ref<string | null>(null);
const switchRestarting = ref(false);
const updateInfo = ref<ApplicationUpdate | null>(null);
const updateOpen = ref(false);
const updateChecking = ref(false);
const updateInstalling = ref(false);
const providerConfigs = ref<Record<string, ProviderConfigView | null>>({});
const providerApiKeys = ref<Record<string, string>>({});
const providerSizes = ref<Record<string, number>>({});
const providerRefreshing = ref<Record<string, boolean>>({});
const providersRefreshing = ref(false);
const storageRoot = ref<HTMLElement | null>(null);
const storageMenuOpen = ref(false);
const hasMultipleStorageLocations = computed(() => workspace.profiles.length > 1);
const initializationState = ref<"checking" | "missing" | "failed" | "ready">("checking");
const initializationError = ref<string | null>(null);
const initializingApp = computed(() => initializationState.value === "checking");
const workspaceBlocked = computed(() => initializationState.value !== "ready" || !workspace.activeProfile);
const gateState = computed(() => initializationState.value === "ready" ? "missing" : initializationState.value);
const clientDownloadUrl = "https://openai.com/zh-Hans-CN/codex/";
const restoreChatsUrl = "https://docs.711ev.com/chatgpt-faq/faq/restore-chats.html";
let initializationInFlight = false;
let disposed = false;
let unlistenTrayUpdate: UnlistenFn | null = null;

function handleKeydown(event: KeyboardEvent) {
  if (event.key !== "Escape") return;
  if (storageMenuOpen.value) {
    storageMenuOpen.value = false;
    event.preventDefault();
    return;
  }
  if (imageMcpPrompt.value) {
    closeImageMcp();
  } else if (forcePrompt.value) {
    cancelForcePrompt();
  } else if (switchPrompt.value && !switchRestarting.value) {
    switchPrompt.value = null;
  } else if (updateOpen.value && !updateInstalling.value) {
    updateOpen.value = false;
  } else if (cleanupOpen.value && !operationBusy.value) {
    cleanupOpen.value = false;
  } else if (configDialog.value && !configSaving.value) {
    configDialog.value = null;
  } else {
    return;
  }
  event.preventDefault();
}

function toggleStorageMenu() {
  if (!hasMultipleStorageLocations.value || imageMcpBusy.value) return;
  storageMenuOpen.value = !storageMenuOpen.value;
}
function selectStorageLocation(profileId: string) {
  storageMenuOpen.value = false;
  if (profileId !== workspace.activeProfileId) void selectProfile(profileId);
}
function closeStorageMenuFromOutside(event: PointerEvent) {
  if (!storageRoot.value?.contains(event.target as Node)) storageMenuOpen.value = false;
}

function notify(content: string, tone: MessageTone = "neutral", options?: { duration?: number; key?: string }) {
  messages.showMessage(content, tone, options);
}
function isOfficial(providerId: string) { return providerId.toLowerCase() === "openai"; }
function providerDisplayName(providerId: string) { return isOfficial(providerId) ? "官方账号" : providerId; }
function authStatusLabel(provider: ProviderBucket) {
  const config = providerConfigs.value[provider.providerId];
  if (!config) return "未知";
  if (provider.isCurrent && config.authKind === "oauth") return "已认证";
  if (config.officialAuthSnapshotStatus === "conflict") return "备份异常";
  if (!provider.isCurrent && config.officialAuthSnapshotStatus === "available") return "有备份";
  return "未认证";
}
function formatBytes(value: number) {
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / 1024 / 1024).toFixed(1)} MB`;
}
function providerApiKeyValue(providerId: string) {
  return providerApiKeys.value[providerId] ?? "未配置";
}
function providerBaseUrlValue(providerId: string) {
  const config = providerConfigs.value[providerId];
  return config?.configured ? config.baseUrl ?? "未配置" : "未配置";
}
async function copyTextValue(label: string, value: string | null | undefined) {
  const text = value?.trim();
  if (!text || text === "未配置") {
    notify(`${label}暂无可复制内容`, "warning", { key: "provider-copy" });
    return;
  }
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
    } else {
      const textarea = document.createElement("textarea");
      textarea.value = text;
      textarea.style.position = "fixed";
      textarea.style.left = "-9999px";
      document.body.appendChild(textarea);
      try {
        textarea.select();
        if (!document.execCommand("copy")) throw new Error("当前环境不支持剪贴板写入");
      } finally {
        textarea.remove();
      }
    }
    notify(`${label}已复制`, "success", { key: "provider-copy" });
  } catch (error) {
    notify(`${label}复制失败：${error instanceof Error ? error.message : String(error)}`, "danger", { key: "provider-copy" });
  }
}
function providerTotalSize(providerId: string) {
  return providerSizes.value[providerId] ?? 0;
}
function statusLabel(session: ProviderSessionRecord) {
  if (session.archived) return "已归档";
  if (session.sourceKind === "internal" || session.parentThreadId) return "子会话";
  return "主会话";
}
function toggleCleanupSession(session: ProviderSessionRecord) {
  if (operationBusy.value) return;
  cleanupSelected.value = cleanupSelected.value.includes(session.threadId)
    ? cleanupSelected.value.filter((id) => id !== session.threadId)
    : [...cleanupSelected.value, session.threadId];
}

async function openExternal(url: string, failureMessage?: string) {
  try {
    if (isTauri()) await openUrl(url); else window.open(url, "_blank", "noopener,noreferrer");
  } catch (error) { notify(failureMessage ?? `无法打开链接：${error instanceof Error ? error.message : String(error)}`, "danger"); }
}
async function refreshProviders(showMessage = true, requireSuccess = false) {
  if (providersRefreshing.value) return;
  providersRefreshing.value = true;
  try {
    await workspace.refreshProviders();
    if (requireSuccess && workspace.error) throw new Error(workspace.error);
    const profileId = workspace.activeProfileId;
    if (profileId) {
      const entries = await Promise.all(workspace.providerBuckets.map(async (provider) => {
        try {
          const [config, snapshot] = await Promise.all([
            backend.providerConfigRead(profileId, provider.providerId),
            backend.providerWorkspace(profileId, provider.providerId),
          ]);
          const apiKey = !isOfficial(provider.providerId) && config.configured && config.apiKeyMasked
            ? await backend.providerConfigRevealKey(profileId, provider.providerId).catch(() => null)
            : null;
          return [provider.providerId, { config, apiKey, size: snapshot.providerSessions.reduce((sum, session) => sum + session.sizeBytes, 0) }] as const;
        } catch (error) {
          if (requireSuccess) throw error;
          return [provider.providerId, { config: null, apiKey: null, size: 0 }] as const;
        }
      }));
      providerConfigs.value = Object.fromEntries(entries.map(([id, value]) => [id, value.config]));
      providerSizes.value = Object.fromEntries(entries.map(([id, value]) => [id, value.size]));
      providerApiKeys.value = Object.fromEntries(entries.flatMap(([id, value]) => value.apiKey ? [[id, value.apiKey]] : []));
    } else {
      providerConfigs.value = {};
      providerSizes.value = {};
      providerApiKeys.value = {};
    }
    await refreshImageMcp();
    if (showMessage && !workspace.error) notify("供应商列表已刷新", "success");
  } finally {
    providersRefreshing.value = false;
  }
}
async function refreshProvider(provider: ProviderBucket) {
  const providerId = provider.providerId;
  if (providerRefreshing.value[providerId]) return;
  const profileId = provider.profileId || workspace.activeProfileId;
  if (!profileId) {
    notify("未选择配置目录", "warning");
    return;
  }
  providerRefreshing.value = { ...providerRefreshing.value, [providerId]: true };
  try {
    const [config, snapshot] = await Promise.all([
      backend.providerConfigRead(profileId, providerId),
      backend.providerWorkspace(profileId, providerId),
    ]);
    if (workspace.activeProfileId !== profileId) return;
    const currentId = snapshot.providerBuckets.find((item) => item.isCurrent)?.providerId ?? null;
    if (currentId !== workspace.currentProviderId) {
      // A different provider was applied outside the tool. Refresh both affected cards together.
      await refreshProviders(false, true);
      notify("供应商列表已刷新", "success");
      return;
    }
    const apiKey = !isOfficial(providerId) && config.configured && config.apiKeyMasked
      ? await backend.providerConfigRevealKey(profileId, providerId).catch(() => null)
      : null;
    if (workspace.activeProfileId !== profileId) return;
    const freshBucket = snapshot.providerBuckets.find((item) => item.providerId === providerId);
    const bucketIndex = workspace.providerBuckets.findIndex((item) => item.providerId === providerId);
    if (freshBucket && bucketIndex >= 0) {
      workspace.providerBuckets[bucketIndex] = { ...workspace.providerBuckets[bucketIndex], ...freshBucket };
    }
    providerConfigs.value[providerId] = config;
    const nextApiKeys = { ...providerApiKeys.value };
    if (apiKey) nextApiKeys[providerId] = apiKey;
    else delete nextApiKeys[providerId];
    providerApiKeys.value = nextApiKeys;
    providerSizes.value = {
      ...providerSizes.value,
      [providerId]: snapshot.providerSessions.reduce((sum, session) => sum + session.sizeBytes, 0),
    };
    if (freshBucket?.isCurrent) await refreshImageMcp();
    notify(`${providerDisplayName(providerId)} 信息已刷新`, "success");
  } catch (error) {
    notify(error instanceof Error ? error.message : String(error), "danger");
  } finally {
    const next = { ...providerRefreshing.value };
    delete next[providerId];
    providerRefreshing.value = next;
  }
}
function providerUseState(provider: ProviderBucket) {
  if (provider.configured === false) return "unconfigured";
  if (!provider.isCurrent) return "available";
  const config = providerConfigs.value[provider.providerId];
  const needsLogin = isOfficial(provider.providerId) && config && config.authKind !== "oauth";
  return needsLogin || config?.hasPendingChanges ? "available" : "current";
}
function providerUseLabel(provider: ProviderBucket) {
  const state = providerUseState(provider);
  if (state === "unconfigured") return "暂无配置";
  if (state === "current") return "正在使用";
  if (!provider.isCurrent) return "立即使用";
  return isOfficial(provider.providerId) ? "重新应用" : "应用更改";
}
async function selectProfile(profileId: string) {
  await workspace.selectProfile(profileId);
  await refreshProviders(false);
}
async function openConfig(mode: "add" | "edit", provider?: ProviderBucket) {
  if (imageMcpBusy.value) return;
  if (workspaceBlocked.value || !workspace.activeProfile) { notify("未选择配置目录", "warning"); return; }
  if (provider && !workspace.profiles.some((profile) => profile.id === provider.profileId)) { notify("未选择配置目录", "warning"); return; }
  if (mode === "edit" && (!provider || isOfficial(provider.providerId))) { notify("官方供应商不支持修改", "warning"); return; }
  if (mode === "edit" && provider) {
    const config = await backend.providerConfigRead(provider.profileId, provider.providerId);
    configDraft.value = { profileId: config.profileId, providerId: config.providerId, baseUrl: config.baseUrl ?? "", apiKey: "", template: config.providerId === "711EV" ? "711ev" : "other" };
    if (config.managedByTool && config.apiKeyMasked) {
      try { configDraft.value.apiKey = await backend.providerConfigRevealKey(config.profileId, config.providerId); } catch { /* key stays empty */ }
    }
    configUse711Ev.value = config.providerId === "711EV";
  } else {
    configDraft.value = { profileId: workspace.activeProfileId ?? "", providerId: "", baseUrl: "", apiKey: "", template: "other" };
    configUse711Ev.value = false;
  }
  configKeyVisible.value = false;
  configDialog.value = mode;
}
function toggle711EvPreset() {
  configUse711Ev.value = !configUse711Ev.value;
  configDraft.value.template = configUse711Ev.value ? "711ev" : "other";
  if (configUse711Ev.value) {
    configDraft.value.providerId = "711EV";
    configDraft.value.baseUrl = "https://ai.711ev.com/v1";
  } else {
    configDraft.value.providerId = "";
    configDraft.value.baseUrl = "";
    configDraft.value.apiKey = "";
  }
}
function closeConfig() { if (!configSaving.value) configDialog.value = null; }
async function saveConfig() {
  if (configSaving.value) return;
  if (workspaceBlocked.value || !workspace.profiles.some((profile) => profile.id === configDraft.value.profileId)) { notify("未选择配置目录", "warning"); return; }
  if (!configDraft.value.providerId.trim()) { notify("请填写供应商名称", "warning"); return; }
  configSaving.value = true;
  try {
    await workspace.saveProviderConfig({ ...configDraft.value, providerId: configDraft.value.providerId.trim(), template: configUse711Ev.value ? "711ev" : "other" });
    configDialog.value = null;
    configUse711Ev.value = false;
    await refreshProviders(false);
    notify("供应商配置已保存", "success");
  } catch (error) { notify(error instanceof Error ? error.message : String(error), "danger"); }
  finally { configSaving.value = false; }
}
async function useProvider(provider: ProviderBucket) {
  if (imageMcpBusy.value) return;
  if (providerUseState(provider) !== "available" || workspace.providerConfigSwitching) return;
  try {
    await workspace.selectProvider(provider.providerId);
    if (workspace.activeProfileId !== provider.profileId) return;
    await workspace.switchProvider(provider.providerId);
    if (workspace.activeProfileId !== provider.profileId) return;
    const config = workspace.providerConfig;
    if (config?.profileId === provider.profileId && config.providerId === provider.providerId) {
      providerConfigs.value[provider.providerId] = config;
      // Switching to a relay can capture a new official login for this directory.
      const official = providerConfigs.value.openai;
      if (official && !isOfficial(provider.providerId)) {
        official.officialAuthSnapshotStatus = config.officialAuthSnapshotStatus;
      }
    }
    switchPrompt.value = provider.providerId;
  } catch (error) { notify(error instanceof Error ? error.message : String(error), "danger"); }
}
async function restartAfterSwitch() {
  if (!switchPrompt.value || switchRestarting.value || !workspace.activeProfileId) return;
  switchRestarting.value = true;
  try {
    await backend.restartCodexClient(workspace.activeProfileId);
    notify("ChatGPT 已重启，并会读取刚刚写入的供应商配置", "success");
    switchPrompt.value = null;
  } catch (error) { notify(error instanceof Error ? error.message : String(error), "danger"); }
  finally { switchRestarting.value = false; }
}
async function openCleanup(provider: ProviderBucket) {
  if (imageMcpBusy.value) return;
  cleanupProviderId.value = provider.providerId;
  cleanupSelected.value = [];
  cleanupSessions.value = [];
  cleanupLoading.value = true;
  cleanupOpen.value = true;
  try {
    cleanupSessions.value = (await backend.providerWorkspace(provider.profileId, provider.providerId)).providerSessions
      .filter((session) => statusLabel(session) === "已归档" || statusLabel(session) === "子会话");
  } catch (error) { notify(error instanceof Error ? error.message : String(error), "danger"); }
  finally { cleanupLoading.value = false; }
}
function closeCleanup() { if (!operationBusy.value) cleanupOpen.value = false; }
function requestCloseAndRun(label: string, operation: () => Promise<void>) {
  pendingOperationLabel.value = label;
  pendingOperation.value = operation;
  forcePrompt.value = true;
}
function cancelForcePrompt() { if (!operationBusy.value) { forcePrompt.value = false; pendingOperation.value = null; } }
async function confirmForceClose() {
  if (!pendingOperation.value || operationBusy.value) return;
  operationBusy.value = true;
  try { forcePrompt.value = false; await pendingOperation.value(); }
  catch (error) { notify(error instanceof Error ? error.message : String(error), "danger"); }
  finally { operationBusy.value = false; pendingOperation.value = null; }
}
async function deleteSelectedCleanup() {
  const providerId = cleanupProviderId.value;
  const selectedIds = [...cleanupSelected.value];
  if (!providerId || !selectedIds.length) {
    notify("请至少选择一条要删除的会话", "warning");
    return;
  }
  const selectedSessions = cleanupSessions.value.filter((session) => selectedIds.includes(session.threadId));
  const childIds = selectedSessions.filter((session) => statusLabel(session) === "子会话").map((session) => session.threadId);
  const archivedIds = selectedSessions.filter((session) => statusLabel(session) === "已归档").map((session) => session.threadId);
  const availableIds = new Set<string>();
  if (workspace.activeProfileId && childIds.length) {
    const preview = await backend.invalidChildCleanupPreview(workspace.activeProfileId, providerId);
    preview.items.forEach((item) => availableIds.add(item.threadId));
  }
  if (workspace.activeProfileId && archivedIds.length) {
    const preview = await backend.archiveCleanupPreview(workspace.activeProfileId, providerId);
    preview.items.forEach((item) => availableIds.add(item.threadId));
  }
  const validSelectedIds = selectedIds.filter((id) => availableIds.has(id));
  if (validSelectedIds.length !== selectedIds.length) {
    cleanupSelected.value = validSelectedIds;
    notify("部分会话已发生变化，请刷新后重试", "warning");
    return;
  }
  requestCloseAndRun("删除选中会话", async () => {
    let deletedCount = 0;
    if (childIds.length) {
      const result = await workspace.cleanupInvalidChildSessions(providerId, childIds, true);
      deletedCount += result.deleted.length;
    }
    if (archivedIds.length) {
      const result = await workspace.cleanupArchivedSessions(providerId, archivedIds, true);
      deletedCount += result.deleted.length;
    }
    notify(`会话清理完成：已删除 ${deletedCount} 条`, "success");
    cleanupSelected.value = [];
    const provider = workspace.providerBuckets.find((item) => item.providerId === providerId);
    if (provider) await openCleanup(provider);
  });
}
async function cleanChildren() {
  const providerId = cleanupProviderId.value;
  if (!providerId || !workspace.activeProfileId) return;
  try {
    const preview = await backend.invalidChildCleanupPreview(workspace.activeProfileId, providerId);
    if (!preview.totalCount) { notify("当前供应商没有可清理的子会话"); return; }
    requestCloseAndRun("清理子会话", async () => {
      const result = await workspace.cleanupInvalidChildSessions(providerId, preview.items.map((item) => item.threadId), true);
      notify(`子会话清理完成：已删除 ${result.deleted.length} 条`, "success");
      const provider = workspace.providerBuckets.find((item) => item.providerId === providerId);
      if (provider) await openCleanup(provider);
    });
  } catch (error) { notify(error instanceof Error ? error.message : String(error), "danger"); }
}
async function cleanArchived() {
  const providerId = cleanupProviderId.value;
  if (!providerId || !workspace.activeProfileId) return;
  try {
    const preview = await backend.archiveCleanupPreview(workspace.activeProfileId, providerId);
    if (!preview.totalCount) { notify("当前供应商没有可清理的归档会话"); return; }
    requestCloseAndRun("清理归档", async () => {
      const result = await workspace.cleanupArchivedSessions(providerId, preview.items.map((item) => item.threadId), true);
      notify(`归档清理完成：已删除 ${result.deleted.length} 条`, "success");
      const provider = workspace.providerBuckets.find((item) => item.providerId === providerId);
      if (provider) await openCleanup(provider);
    });
  } catch (error) { notify(error instanceof Error ? error.message : String(error), "danger"); }
}

const updateTooltip = computed(() => updateInfo.value ? `当前版本 v${appVersion}，发现新版本 v${updateInfo.value.version}` : `当前版本 v${appVersion}，点击检查更新`);
async function checkUpdate() {
  if (updateChecking.value || updateInstalling.value) return;
  updateChecking.value = true;
  try { updateInfo.value = await appUpdater.check(); updateOpen.value = Boolean(updateInfo.value); if (!updateInfo.value) notify(`当前已是最新版本 ${appVersion}`, "success"); }
  catch (error) { notify(`检查更新失败：${error instanceof Error ? error.message : String(error)}`, "danger"); }
  finally { updateChecking.value = false; }
}
async function installUpdate() {
  if (!updateInfo.value || updateInstalling.value) return;
  updateInstalling.value = true;
  try { await appUpdater.install(() => {}); }
  catch (error) { notify(`升级失败：${error instanceof Error ? error.message : String(error)}`, "danger"); updateInstalling.value = false; }
}
async function initializeWorkspace() {
  if (initializationInFlight || disposed) return;
  initializationInFlight = true;
  initializationState.value = "checking";
  initializationError.value = null;
  storageMenuOpen.value = false;
  try {
    await workspace.initialize();
    if (disposed) return;
    if (!workspace.activeProfile) {
      initializationState.value = "missing";
      return;
    }
    // Keep the gate until the discovered directory and all provider details
    // are ready. Ordinary refresh errors must not change this entry state.
    await refreshProviders(false, true);
    if (!disposed) initializationState.value = "ready";
  } catch (error) {
    if (disposed) return;
    initializationError.value = error instanceof Error ? error.message : String(error);
    initializationState.value = "failed";
  } finally {
    initializationInFlight = false;
  }
}
onMounted(() => {
  window.addEventListener("keydown", handleKeydown);
  document.addEventListener("pointerdown", closeStorageMenuFromOutside);
  if (isTauri()) {
    void listen("app://check-update", () => { void checkUpdate(); }).then((unlisten) => {
      if (disposed) unlisten(); else unlistenTrayUpdate = unlisten;
    }).catch((error) => {
      if (!disposed) notify(`更新通知监听失败：${String(error)}`, "danger");
    });
  }
  void initializeWorkspace();
});
onUnmounted(() => { disposed = true; window.removeEventListener("keydown", handleKeydown); document.removeEventListener("pointerdown", closeStorageMenuFromOutside); unlistenTrayUpdate?.(); messages.dispose(); });
</script>

<template>
  <div class="app-frame" @contextmenu.prevent>
    <DesktopTitlebar />
    <main class="app-content" :aria-busy="initializingApp ? 'true' : 'false'">
      <template v-if="!workspaceBlocked">
        <section ref="storageRoot" class="storage-bar">
          <button type="button" class="storage-select" data-testid="storage-location-switch" :disabled="!hasMultipleStorageLocations || imageMcpBusy" :aria-expanded="storageMenuOpen && hasMultipleStorageLocations" aria-haspopup="menu" @click="toggleStorageMenu">
            <Database :size="15" aria-hidden="true" />
            <span class="storage-label">{{ workspace.activeProfile?.discoveryState === "pending" ? "待创建" : "配置目录" }}</span>
            <span class="storage-select-path">{{ workspace.activeProfile?.codexHome ?? "未发现存储位置" }}</span>
            <ChevronsUpDown :size="14" aria-hidden="true" />
          </button>
          <button type="button" class="icon-button storage-refresh" data-testid="rediscover-providers" aria-label="刷新当前配置目录" :disabled="providersRefreshing" @click="refreshProviders()"><RefreshCw :size="16" :class="{ spinning: providersRefreshing }" /></button>
          <div v-if="storageMenuOpen && hasMultipleStorageLocations" class="storage-location-menu" role="menu">
            <button v-for="profile in workspace.profiles" :key="profile.id" type="button" class="storage-location-option" :class="{ active: profile.id === workspace.activeProfileId }" role="menuitemradio" :aria-checked="profile.id === workspace.activeProfileId" @click="selectStorageLocation(profile.id)">
              <Database :size="15" aria-hidden="true" />
              <span class="storage-location-copy"><strong>{{ profile.name }}</strong><small>{{ profile.codexHome }}</small></span>
              <Check v-if="profile.id === workspace.activeProfileId" class="storage-location-check" :size="15" aria-hidden="true" />
            </button>
          </div>
        </section>
        <div v-if="workspace.error" class="inline-error"><CircleAlert :size="16" />{{ workspace.error }}</div>
        <section class="provider-cards" aria-label="供应商列表">
          <article v-for="provider in workspace.providerBuckets" :key="provider.providerId" class="provider-card" :class="{ 'provider-card--current': provider.isCurrent }">
            <header class="provider-card-header"><div class="provider-card-name"><OpenAILogo v-if="isOfficial(provider.providerId)" :size="20" /><Server v-else :size="19" /><strong>{{ providerDisplayName(provider.providerId) }}</strong></div><button type="button" class="provider-use-button" :class="`provider-use-button--${providerUseState(provider)}`" :disabled="providerUseState(provider) !== 'available' || workspace.providerConfigSwitching" @click="useProvider(provider)">{{ providerUseLabel(provider) }}</button></header>
            <div class="provider-card-info">
              <div class="provider-card-meta">
                <div v-if="isOfficial(provider.providerId)" class="provider-stat"><span>认证状态</span><strong>{{ authStatusLabel(provider) }}</strong></div>
                <template v-else><div class="provider-stat provider-stat--copyable"><span>API 地址</span><AppTooltip class="provider-copy-tooltip" :content="providerBaseUrlValue(provider.providerId)"><button type="button" class="provider-copy-value" :disabled="providerBaseUrlValue(provider.providerId) === '未配置'" aria-label="复制 API 地址" @click="copyTextValue('API 地址', providerBaseUrlValue(provider.providerId))"><strong>{{ providerBaseUrlValue(provider.providerId) }}</strong></button></AppTooltip></div><div class="provider-stat provider-stat--copyable"><span>API 密钥</span><AppTooltip class="provider-copy-tooltip" :content="providerApiKeyValue(provider.providerId)"><button type="button" class="provider-copy-value" :disabled="providerApiKeyValue(provider.providerId) === '未配置'" aria-label="复制 API 密钥" @click="copyTextValue('API 密钥', providerApiKeyValue(provider.providerId))"><strong>{{ providerApiKeyValue(provider.providerId) }}</strong></button></AppTooltip></div></template>
              </div>
              <div class="provider-card-stats" aria-label="会话统计">
                <div class="provider-stat"><span>主会话</span><strong>{{ provider.activeRootThreadCount }}</strong></div><div class="provider-stat"><span>归档会话</span><strong>{{ provider.archivedThreadCount }}</strong></div><div class="provider-stat"><span>子会话</span><strong>{{ provider.internalThreadCount }}</strong></div><div class="provider-stat"><span>总会话大小</span><strong>{{ formatBytes(providerTotalSize(provider.providerId)) }}</strong></div>
              </div>
            </div>
            <footer class="provider-card-actions" :class="{ 'provider-card-actions--four': provider.isCurrent && !isOfficial(provider.providerId), 'provider-card-actions--two': !provider.isCurrent && !isOfficial(provider.providerId), 'provider-card-actions--one': isOfficial(provider.providerId) }">
              <button v-if="!isOfficial(provider.providerId)" type="button" class="card-action-button" :aria-label="provider.configured === false ? '添加供应商配置' : '修改供应商配置'" @click="openConfig('edit', provider)"><Plus v-if="provider.configured === false" :size="14" /><Edit3 v-else :size="14" />{{ provider.configured === false ? '添加配置' : '修改配置' }}</button>
              <a v-if="provider.isCurrent" class="card-action-button" aria-label="会话恢复"
                :href="restoreChatsUrl" target="_blank" rel="noopener noreferrer"
                @click.prevent="openExternal(restoreChatsUrl, '恢复会话教程打开失败，请重试')">
                <ExternalLink :size="14" aria-hidden="true" />会话恢复
              </a>
              <button v-if="workspace.activeProfile?.discoveryState !== 'pending'" type="button" class="card-action-button" aria-label="清理当前配置目录下的会话" @click="openCleanup(provider)"><Trash2 :size="14" />会话清理</button>
              <button type="button" class="card-action-button" aria-label="刷新当前供应商信息" :disabled="providerRefreshing[provider.providerId]" @click="refreshProvider(provider)"><RefreshCw :size="14" :class="{ spinning: providerRefreshing[provider.providerId] }" />刷新</button>
            </footer>
          </article>
          <button type="button" class="add-provider-button" data-testid="add-provider" @click="openConfig('add')"><Plus :size="17" />添加配置</button>
        </section>
      </template>
      <WorkspaceGate v-else :state="gateState" :error="initializationError" @retry="initializeWorkspace" @download="openExternal(clientDownloadUrl)" />
    </main>
    <footer class="app-footer"><AppTooltip content="生图功能仅支持711EV使用" placement="top-start" :disabled="!imageMcpBlockedByProvider || workspaceBlocked"><button type="button" data-testid="image-mcp" :class="{ 'image-mcp-ready': imageMcpStatus === 'ready', 'image-mcp-repair': imageMcpStatus === 'repair' }" :aria-label="imageMcpLabel" :disabled="!imageMcpEligible || !workspace.activeProfileId || workspaceBlocked || imageMcpBusy || imageMcpChecking || operationBusy || configSaving || switchRestarting || workspace.providerConfigSwitching" @click="prepareImageMcp"><LoaderCircle v-if="imageMcpBusy" :size="14" class="spinning" /><ImagePlus v-else :size="14" />{{ imageMcpLabel }}</button></AppTooltip><button type="button" aria-label="打开推荐梯子" @click="openExternal('https://www.tntv2.net/auth/register?code=oow59s')"><Rocket :size="14" />推荐梯子</button><button type="button" aria-label="打开 711EV 中转站" @click="openExternal('https://ai.711ev.com/')"><Server :size="14" />中转站</button><AppTooltip :content="updateTooltip" placement="top-end"><button type="button" :disabled="updateChecking || updateInstalling" data-testid="check-application-update" @click="checkUpdate"><LoaderCircle v-if="updateChecking" :size="14" class="spinning" /><RefreshCw v-else :size="14" />检查更新</button></AppTooltip></footer>

    <ModalDialog v-if="configDialog && !workspaceBlocked" :title="configDialog === 'add' ? '添加配置' : '修改配置'"
      modal-class="provider-config-modal" :close-disabled="configSaving" @close="closeConfig">
      <button v-if="configDialog === 'add'" type="button" class="provider-template-option"
        :class="{ active: configUse711Ev }" role="switch" :aria-checked="configUse711Ev" @click="toggle711EvPreset">
        <strong>使用711EV配置</strong>
        <span class="provider-toggle-switch" :class="{ active: configUse711Ev }" aria-hidden="true"><span /></span>
      </button>
      <div class="provider-config-fields">
        <label>供应商名称<input v-model="configDraft.providerId" :disabled="configDialog === 'edit'" placeholder="例如 711EV-Codex" /></label>
        <label>API 地址<input v-model="configDraft.baseUrl" placeholder="https://api.example.com/v1" /></label>
        <div class="provider-key-field">
          <label for="provider-api-key">API 密钥</label>
          <div class="secret-field">
            <input id="provider-api-key" v-model="configDraft.apiKey" :type="configKeyVisible ? 'text' : 'password'"
              autocomplete="new-password" placeholder="sk-xxxxxxxx" />
            <button type="button" class="secret-toggle" @mousedown.prevent
              :aria-label="configKeyVisible ? '隐藏 API 密钥' : '显示 API 密钥'"
              :title="configKeyVisible ? '隐藏 API 密钥' : '显示 API 密钥'" @click="configKeyVisible = !configKeyVisible">
              <EyeOff v-if="configKeyVisible" :size="16" /><Eye v-else :size="16" />
            </button>
          </div>
        </div>
      </div>
      <template #actions>
        <div class="modal-actions">
          <button class="secondary-button" :disabled="configSaving" @click="closeConfig">取消</button>
          <span class="spacer" />
          <button class="primary-button" :disabled="configSaving" @click="saveConfig">
            <LoaderCircle v-if="configSaving" :size="15" class="spinning" /><span v-else>保存配置</span>
          </button>
        </div>
      </template>
    </ModalDialog>
    <ModalDialog v-if="cleanupOpen && !workspaceBlocked" title="会话清理" modal-class="cleanup-modal" :close-disabled="operationBusy" @close="closeCleanup"><div v-if="cleanupLoading" class="empty-state"><LoaderCircle :size="22" class="spinning" />正在读取会话</div><div v-else class="cleanup-list"><section class="cleanup-group"><h3><span class="cleanup-group-heading"><span>{{ providerDisplayName(cleanupProviderId ?? '') }}</span><small>{{ cleanupSessions.length }} 条</small></span></h3><label v-for="session in cleanupSessions" :key="session.threadId" class="cleanup-row"><input type="checkbox" :checked="cleanupSelected.includes(session.threadId)" :disabled="operationBusy" @change="toggleCleanupSession(session)" /><span class="cleanup-title"><AppTooltip class="cleanup-value-tooltip" :content="session.title"><strong>{{ session.title }}</strong></AppTooltip><AppTooltip class="cleanup-value-tooltip" :content="session.cwd ?? session.threadId"><small><Folder :size="12" />{{ session.cwd ?? session.threadId }}</small></AppTooltip></span><span class="action-badge" :title="statusLabel(session)">{{ statusLabel(session) }}</span><span class="cleanup-size" :title="formatBytes(session.sizeBytes)">{{ formatBytes(session.sizeBytes) }}</span></label></section></div><template #actions><div class="modal-actions cleanup-actions"><button class="secondary-button" :disabled="operationBusy" @click="closeCleanup">取消</button><span class="spacer" /><button class="primary-button" :disabled="!cleanupSelected.length || operationBusy" @click="deleteSelectedCleanup"><Trash2 :size="15" />删除选中</button></div></template></ModalDialog>
    <ModalDialog v-if="forcePrompt && !workspaceBlocked" :title="`关闭 ChatGPT 后继续${pendingOperationLabel}`" modal-class="force-close-modal" backdrop-class="high-priority" :close-disabled="operationBusy" @close="cancelForcePrompt"><div class="force-close-warning"><TriangleAlert :size="18" /><span>执行{{ pendingOperationLabel }}前需要关闭 ChatGPT 客户端，请先保存未完成的工作。点击“立即关闭”后，工具会关闭客户端并继续当前操作。</span></div><template #actions><div class="modal-actions"><button class="secondary-button" :disabled="operationBusy" @click="cancelForcePrompt">取消</button><span class="spacer" /><button class="primary-button" :disabled="operationBusy" @click="confirmForceClose"><LoaderCircle v-if="operationBusy" :size="15" class="spinning" /><span>{{ operationBusy ? '处理中…' : '立即关闭' }}</span></button></div></template></ModalDialog>
    <ModalDialog v-if="switchPrompt && !workspaceBlocked" title="是否重启 ChatGPT？" :close-disabled="switchRestarting" @close="switchPrompt = null"><p>配置已写入当前 CODEX_HOME。重启 ChatGPT 后，新供应商配置才会生效。</p><template #actions><div class="modal-actions"><button class="secondary-button" :disabled="switchRestarting" @click="switchPrompt = null">暂不重启</button><span class="spacer" /><button class="primary-button" :disabled="switchRestarting" @click="restartAfterSwitch"><LoaderCircle v-if="switchRestarting" :size="15" class="spinning" /><RefreshCw v-else :size="15" />立即重启</button></div></template></ModalDialog>
    <ModalDialog v-if="updateOpen && updateInfo" :title="`发现新版本 ${updateInfo.version}`" :close-disabled="updateInstalling" @close="updateOpen = false"><p>{{ updateInfo.body || '发现新版本，建议立即更新。' }}</p><template #actions><div class="modal-actions"><button class="secondary-button" @click="updateOpen = false">稍后</button><span class="spacer" /><button class="primary-button" :disabled="updateInstalling" @click="installUpdate">{{ updateInstalling ? '正在更新…' : '立即更新' }}</button></div></template></ModalDialog>
    <ModalDialog v-if="imageMcpPrompt && !workspaceBlocked" :title="imageMcpPrompt.mode === 'repair' ? '修复生图' : '生图配置完成'" :close-disabled="imageMcpBusy" @close="closeImageMcp"><p>{{ imageMcpPrompt.mode === 'repair' ? '修复生图会关闭 ChatGPT 客户端。请先保存未完成的工作，修复完成后将重新启动。' : '重启 ChatGPT 后生图功能才能生效。' }}</p><template #actions><div class="modal-actions"><button class="secondary-button" :disabled="imageMcpBusy" @click="closeImageMcp">取消</button><span class="spacer" /><button class="primary-button" :disabled="imageMcpBusy" @click="confirmImageMcp"><LoaderCircle v-if="imageMcpBusy" :size="15" class="spinning" /><span>{{ imageMcpBusy ? '处理中…' : imageMcpPrompt.mode === 'repair' ? '重启并修复' : '立即重启' }}</span></button></div></template></ModalDialog>
    <TransitionGroup name="message" tag="div" class="app-message-region" role="status" aria-live="polite" aria-relevant="additions text"><div v-for="message in messages.messages" :key="message.id" class="app-message-notice"><div class="app-message" :class="`app-message--${message.tone}`" @mouseenter="messages.pauseMessage(message.id)" @mouseleave="messages.resumeMessage(message.id)"><CircleCheck v-if="message.tone === 'success'" class="app-message-icon app-message-icon--success" :size="15" aria-hidden="true" /><CircleAlert v-else-if="message.tone === 'danger'" class="app-message-icon app-message-icon--danger" :size="15" aria-hidden="true" /><TriangleAlert v-else-if="message.tone === 'warning'" class="app-message-icon app-message-icon--warning" :size="15" aria-hidden="true" /><Info v-else class="app-message-icon app-message-icon--info" :size="15" aria-hidden="true" /><span>{{ message.content }}</span></div></div></TransitionGroup>
  </div>
</template>
