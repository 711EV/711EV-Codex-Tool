<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { Check, ChevronsUpDown, CircleAlert, CircleCheck, Database, Download, Edit3, ExternalLink, Eye, EyeOff, ImagePlus, Info, LoaderCircle, Plus, RefreshCw, Rocket, Server, TriangleAlert } from "lucide-vue-next";
import { isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import DesktopTitlebar from "./components/DesktopTitlebar.vue";
import AppTooltip from "./components/AppTooltip.vue";
import ModalDialog from "./components/ModalDialog.vue";
import WorkspaceGate from "./components/WorkspaceGate.vue";
import OpenAILogo from "./components/OpenAILogo.vue";
import { backend, default711EvBaseUrl } from "./services/backend";
import { useAppUpdate } from "./composables/useAppUpdate";
import { useImageMcp } from "./composables/useImageMcp";
import { useWorkspaceStore } from "./stores/workspace";
import { useMessageStore, type MessageTone } from "./stores/messages";
import type { ProviderConfigInput, ProviderBucket } from "./types";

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
const switchPrompt = ref<string | null>(null);
const switchRestarting = ref(false);
const {
  updateInfo, updateOpen, updateChecking, updateInstalling, updateProgress,
  downloadSpeed, updateStatus, updateButton, checkUpdate, installUpdate, closeUpdate,
} = useAppUpdate();
const showDownloadStats = computed(() => updateProgress.value?.phase === "downloading");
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

watch(() => workspace.activeProfileId, () => {
  providerRefreshing.value = {};
  configDialog.value = null;
  configDraft.value = { profileId: "", providerId: "", baseUrl: "", apiKey: "", template: "other" };
  configKeyVisible.value = false;
  switchPrompt.value = null;
}, { flush: "sync" });

function handleKeydown(event: KeyboardEvent) {
  if (event.key !== "Escape") return;
  if (updateOpen.value) {
    event.preventDefault();
    closeUpdate();
    return;
  }
  if (storageMenuOpen.value) {
    storageMenuOpen.value = false;
    event.preventDefault();
    return;
  }
  if (imageMcpPrompt.value) {
    closeImageMcp();
  } else if (switchPrompt.value && !switchRestarting.value) {
    switchPrompt.value = null;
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
  const config = workspace.details.get(provider.providerId)?.config;
  if (!config || (provider.isCurrent && config.authKind === "unknown")) return "未知";
  if (provider.isCurrent && config.authKind === "oauth") return "已认证";
  if (config.officialAuthSnapshotStatus === "conflict") return "备份异常";
  if (!provider.isCurrent && config.officialAuthSnapshotStatus === "available") return "有备份";
  return "未认证";
}
function formatBytes(value: number | null | undefined) {
  if (value == null) return "—";
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / 1024 / 1024).toFixed(1)} MB`;
}
function providerApiKeyValue(providerId: string) {
  return workspace.details.get(providerId)?.apiKey ?? "未配置";
}
function providerBaseUrlValue(providerId: string) {
  const config = workspace.details.get(providerId)?.config;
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
async function openExternal(url: string, failureMessage?: string) {
  try {
    if (isTauri()) await openUrl(url); else window.open(url, "_blank", "noopener,noreferrer");
  } catch (error) { notify(failureMessage ?? `无法打开链接：${error instanceof Error ? error.message : String(error)}`, "danger"); }
}
async function refreshProviders(manual = true) {
  if (providersRefreshing.value || workspace.providerConfigSwitching) return;
  providersRefreshing.value = true;
  try {
    // A user-initiated full refresh also brings repaired homes back into the selector.
    if (manual && !await workspace.discover()) return;
    if (!await workspace.refreshProviders()) return;
    void refreshImageMcp();
    if (manual) notify("供应商列表已刷新", "success");
  } catch (error) {
    workspace.error = error instanceof Error ? error.message : String(error);
  } finally {
    providersRefreshing.value = false;
  }
}

async function refreshProvider(provider: ProviderBucket) {
  const { providerId, profileId } = provider;
  if (providerRefreshing.value[providerId] || workspace.activeProfileId !== profileId) return;
  providerRefreshing.value[providerId] = true;
  try {
    if (!await workspace.refreshProviders(providerId)) return;
    if (workspace.currentProviderId === providerId) void refreshImageMcp();
  } finally {
    if (workspace.activeProfileId === profileId) delete providerRefreshing.value[providerId];
  }
}

function providerUseState(provider: ProviderBucket) {
  const id = provider.providerId;
  if (workspace.failures.has(id)) return "failed";
  const config = workspace.details.get(id)?.config;
  if (!config) return "loading";
  if (!provider.configured) return "unconfigured";
  if (!config.canSwitch) return "blocked";
  if (!provider.isCurrent) return "available";
  const needsLogin = isOfficial(id) && config.authKind !== "oauth";
  return needsLogin || config.hasPendingChanges ? "available" : "current";
}
function providerUseLabel(provider: ProviderBucket) {
  const state = providerUseState(provider);
  if (state === "failed") return "读取失败";
  if (state === "loading") return "加载中";
  if (state === "blocked") return "暂不可用";
  if (state === "unconfigured") return "暂无配置";
  if (state === "current") return "正在使用";
  if (!provider.isCurrent) return "立即使用";
  return isOfficial(provider.providerId) ? "重新应用" : "应用更改";
}
async function selectProfile(profileId: string) {
  if (workspace.providerConfigSwitching || !workspace.profiles.some((profile) => profile.id === profileId)) return;
  workspace.activeProfileId = profileId;
  await workspace.refreshProviders();
}
async function openConfig(mode: "add" | "edit", provider?: ProviderBucket) {
  if (imageMcpBusy.value) return;
  if (workspaceBlocked.value || !workspace.activeProfile) { notify("未选择配置目录", "warning"); return; }
  if (provider && !workspace.profiles.some((profile) => profile.id === provider.profileId)) { notify("未选择配置目录", "warning"); return; }
  if (mode === "edit" && (!provider || isOfficial(provider.providerId))) { notify("官方供应商不支持修改", "warning"); return; }
  if (mode === "edit" && provider) {
    const detail = workspace.details.get(provider.providerId);
    if (provider.profileId !== workspace.activeProfileId || !detail) return;
    const { config, apiKey } = detail;
    configDraft.value = { profileId: config.profileId, providerId: config.providerId, baseUrl: config.baseUrl ?? "", apiKey: apiKey ?? "", template: config.providerId === "711EV" ? "711ev" : "other" };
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
    configDraft.value.baseUrl = default711EvBaseUrl;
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
  const draft = configDraft.value;
  try {
    await workspace.saveProviderConfig({ ...draft, providerId: draft.providerId.trim(), template: configUse711Ev.value ? "711ev" : "other" });
    if (draft !== configDraft.value) return;
    configDialog.value = null;
    configUse711Ev.value = false;
    await refreshProviders(false);
    notify("供应商配置已保存", "success");
  } catch (error) {
    if (draft === configDraft.value) notify(error instanceof Error ? error.message : String(error), "danger");
  } finally { configSaving.value = false; }
}
async function useProvider(provider: ProviderBucket) {
  if (imageMcpBusy.value) return;
  if (providerUseState(provider) !== "available" || workspace.providerConfigSwitching) return;
  try {
    if (workspace.activeProfileId !== provider.profileId) return;
    const result = await workspace.switchProvider(provider.providerId);
    if (workspace.activeProfileId !== provider.profileId) return;
    if (result.warning) notify(result.warning, "warning", { key: "provider-switch-warning" });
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
const updateTooltip = computed(() => updateInfo.value ? `当前版本 v${appVersion}，发现新版本 v${updateInfo.value.version}` : `当前版本 v${appVersion}，点击检查更新`);
async function initializeWorkspace() {
  if (initializationInFlight || disposed) return;
  initializationInFlight = true;
  initializationState.value = "checking";
  initializationError.value = null;
  storageMenuOpen.value = false;
  try {
    await workspace.discover();
    if (disposed) return;
    if (!workspace.activeProfile) {
      initializationState.value = "missing";
      return;
    }
    // A broken directory must not hide the selector for the remaining ones.
    const candidates = [workspace.activeProfile, ...workspace.profiles.filter((p) => p.id !== workspace.activeProfileId)];
    for (const profile of candidates) {
      workspace.activeProfileId = profile.id;
      const loaded = await workspace.refreshProviders();
      if (disposed) return;
      if (loaded) {
        initializationState.value = "ready";
        return;
      }
    }
    throw new Error(workspace.error ?? "没有可用的配置目录");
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
    }).catch(() => {
      if (!disposed) notify("无法监听托盘更新请求，请使用底部的检查更新按钮", "danger");
    });
  }
  void initializeWorkspace();
});
onUnmounted(() => { disposed = true; workspace.clearCards(); window.removeEventListener("keydown", handleKeydown); document.removeEventListener("pointerdown", closeStorageMenuFromOutside); unlistenTrayUpdate?.(); messages.dispose(); });
</script>

<template>
  <div class="app-frame" @contextmenu.prevent>
    <DesktopTitlebar />
    <main class="app-content" :aria-busy="initializingApp ? 'true' : 'false'">
      <template v-if="!workspaceBlocked">
        <section ref="storageRoot" class="storage-bar">
          <button type="button" class="storage-select" data-testid="storage-location-switch" :disabled="!hasMultipleStorageLocations || imageMcpBusy || workspace.providerConfigSwitching" :aria-expanded="storageMenuOpen && hasMultipleStorageLocations" aria-haspopup="menu" @click="toggleStorageMenu">
            <Database :size="15" aria-hidden="true" />
            <span class="storage-label">{{ workspace.activeProfile?.discoveryState === "pending" ? "待创建" : "配置目录" }}</span>
            <span class="storage-select-path">{{ workspace.activeProfile?.codexHome ?? "未发现存储位置" }}</span>
            <ChevronsUpDown :size="14" aria-hidden="true" />
          </button>
          <button type="button" class="icon-button storage-refresh" data-testid="rediscover-providers" aria-label="刷新当前配置目录" :disabled="providersRefreshing || workspace.providerConfigSwitching" @click="refreshProviders()"><RefreshCw :size="16" :class="{ spinning: providersRefreshing }" /></button>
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
          <article v-for="provider in workspace.providerBuckets" :key="JSON.stringify([provider.profileId, provider.providerId])" class="provider-card" :class="{ 'provider-card--current': provider.isCurrent }">
            <header class="provider-card-header"><div class="provider-card-name"><OpenAILogo v-if="isOfficial(provider.providerId)" :size="20" /><Server v-else :size="19" /><strong>{{ providerDisplayName(provider.providerId) }}</strong></div><button type="button" class="provider-use-button" :class="`provider-use-button--${providerUseState(provider)}`" :disabled="providerUseState(provider) !== 'available' || workspace.providerConfigSwitching" @click="useProvider(provider)">{{ providerUseLabel(provider) }}</button></header>
            <div class="provider-card-info">
              <div class="provider-card-meta">
                <div v-if="workspace.failures.has(provider.providerId)" class="provider-stat provider-read-error">
                  <span>读取失败</span><strong>{{ workspace.failures.get(provider.providerId) }}</strong>
                </div>
                <div v-else-if="!workspace.details.has(provider.providerId)" class="provider-stat"><span>加载中</span></div>
                <div v-else-if="isOfficial(provider.providerId)" class="provider-stat"><span>认证状态</span><strong>{{ authStatusLabel(provider) }}</strong></div>
                <template v-else><div class="provider-stat provider-stat--copyable"><span>API 地址</span><AppTooltip class="provider-copy-tooltip" :content="providerBaseUrlValue(provider.providerId)"><button type="button" class="provider-copy-value" :disabled="providerBaseUrlValue(provider.providerId) === '未配置'" aria-label="复制 API 地址" @click="copyTextValue('API 地址', providerBaseUrlValue(provider.providerId))"><strong>{{ providerBaseUrlValue(provider.providerId) }}</strong></button></AppTooltip></div><div class="provider-stat provider-stat--copyable"><span>API 密钥</span><AppTooltip class="provider-copy-tooltip" :content="providerApiKeyValue(provider.providerId)"><button type="button" class="provider-copy-value" :disabled="providerApiKeyValue(provider.providerId) === '未配置'" aria-label="复制 API 密钥" @click="copyTextValue('API 密钥', providerApiKeyValue(provider.providerId))"><strong>{{ providerApiKeyValue(provider.providerId) }}</strong></button></AppTooltip></div></template>
              </div>
              <div v-if="workspace.details.get(provider.providerId)?.config.switchBlockedReason" class="provider-warning">
                {{ workspace.details.get(provider.providerId)?.config.switchBlockedReason }}
              </div>
              <div class="provider-card-stats" aria-label="会话统计">
                <div class="provider-stat"><span>主会话</span><strong>{{ workspace.counts.get(provider.providerId)?.activeRootThreadCount ?? "—" }}</strong></div>
                <div class="provider-stat"><span>归档会话</span><strong>{{ workspace.counts.get(provider.providerId)?.archivedThreadCount ?? "—" }}</strong></div>
                <div class="provider-stat"><span>子会话</span><strong>{{ workspace.counts.get(provider.providerId)?.internalThreadCount ?? "—" }}</strong></div>
                <div class="provider-stat"><span>总会话大小</span><strong>{{ formatBytes(workspace.counts.get(provider.providerId)?.totalBytes) }}</strong></div>
              </div>
            </div>
            <footer class="provider-card-actions">
              <button v-if="!isOfficial(provider.providerId)" type="button" class="card-action-button" :disabled="!workspace.details.has(provider.providerId)" :aria-label="provider.configured === false ? '添加供应商配置' : '修改供应商配置'" @click="openConfig('edit', provider)"><Plus v-if="provider.configured === false" :size="14" /><Edit3 v-else :size="14" />{{ provider.configured === false ? '添加配置' : '修改配置' }}</button>
              <a v-if="provider.isCurrent" class="card-action-button" aria-label="会话恢复"
                :href="restoreChatsUrl" target="_blank" rel="noopener noreferrer"
                @click.prevent="openExternal(restoreChatsUrl, '恢复会话教程打开失败，请重试')">
                <ExternalLink :size="14" aria-hidden="true" />会话恢复
              </a>
              <button type="button" class="card-action-button" aria-label="刷新当前供应商信息" :disabled="providerRefreshing[provider.providerId]" @click="refreshProvider(provider)"><RefreshCw :size="14" :class="{ spinning: providerRefreshing[provider.providerId] }" />刷新</button>
            </footer>
          </article>
          <button type="button" class="add-provider-button" data-testid="add-provider" @click="openConfig('add')"><Plus :size="17" />添加配置</button>
        </section>
      </template>
      <WorkspaceGate v-else :state="gateState" :error="initializationError" @retry="initializeWorkspace" @download="openExternal(clientDownloadUrl)" />
    </main>
    <footer class="app-footer"><AppTooltip content="生图功能仅支持711EV使用" placement="top-start" :disabled="!imageMcpBlockedByProvider || workspaceBlocked"><button type="button" data-testid="image-mcp" :class="{ 'image-mcp-ready': imageMcpStatus === 'ready', 'image-mcp-repair': imageMcpStatus === 'repair' }" :aria-label="imageMcpLabel" :disabled="!imageMcpEligible || !workspace.activeProfileId || workspaceBlocked || imageMcpBusy || imageMcpChecking || configSaving || switchRestarting || workspace.providerConfigSwitching" @click="prepareImageMcp"><LoaderCircle v-if="imageMcpBusy" :size="14" class="spinning" /><ImagePlus v-else :size="14" />{{ imageMcpLabel }}</button></AppTooltip><button type="button" aria-label="打开推荐梯子" @click="openExternal('https://www.tntv2.net/auth/register?code=oow59s')"><Rocket :size="14" />推荐梯子</button><button type="button" aria-label="打开 711EV 中转站" @click="openExternal('https://ai.711ev.com/')"><Server :size="14" />中转站</button><AppTooltip :content="updateTooltip" placement="top-end"><button type="button" :disabled="updateChecking || updateInstalling" data-testid="check-application-update" @click="checkUpdate"><LoaderCircle v-if="updateChecking" :size="14" class="spinning" /><RefreshCw v-else :size="14" />检查更新</button></AppTooltip></footer>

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
    <ModalDialog v-if="switchPrompt && !workspaceBlocked" title="是否重启 ChatGPT？" :close-disabled="switchRestarting" @close="switchPrompt = null"><p>配置已写入当前 CODEX_HOME。重启 ChatGPT 后，新供应商配置才会生效。</p><template #actions><div class="modal-actions"><button class="secondary-button" :disabled="switchRestarting" @click="switchPrompt = null">暂不重启</button><span class="spacer" /><button class="primary-button" :disabled="switchRestarting" @click="restartAfterSwitch"><LoaderCircle v-if="switchRestarting" :size="15" class="spinning" /><RefreshCw v-else :size="15" />立即重启</button></div></template></ModalDialog>
    <ModalDialog v-if="updateOpen && updateInfo" :title="`发现新版本 ${updateInfo.version}`"
      modal-class="application-update-modal" backdrop-class="high-priority"
      :close-disabled="updateInstalling" @close="closeUpdate">
      <p class="application-update-notes">{{ updateInfo.body || "发现新版本，建议立即更新。" }}</p>
      <div v-if="updateProgress" class="application-update-progress">
        <div class="update-progress-row">
          <span role="status">{{ updateStatus }}</span>
          <strong v-if="showDownloadStats && updateProgress.percent != null">{{ updateProgress.percent }}%</strong>
        </div>
        <div v-if="showDownloadStats || updateProgress.phase === 'connecting'"
          class="update-progress-track" :class="{ 'scan-progress': updateProgress.percent == null }"
          role="progressbar" aria-label="更新包下载进度" :aria-valuenow="updateProgress.percent ?? undefined">
          <span v-if="updateProgress.percent == null" />
          <span v-else :style="{ width: updateProgress.percent + '%' }" />
        </div>
        <div v-if="showDownloadStats" class="update-progress-row update-progress-stats">
          <span>
            {{ formatBytes(updateProgress.downloadedBytes) }}<template v-if="updateProgress.totalBytes != null"> / {{ formatBytes(updateProgress.totalBytes) }}</template>
          </span>
          <span>{{ downloadSpeed == null ? "—" : formatBytes(downloadSpeed) + "/s" }}</span>
        </div>
      </div>
      <template #actions>
        <div class="modal-actions">
          <button type="button" class="secondary-button" :disabled="updateInstalling" @click="closeUpdate">稍后</button>
          <span class="spacer" />
          <button type="button" class="primary-button" :disabled="updateInstalling" @click="installUpdate">
            <LoaderCircle v-if="updateInstalling" :size="14" class="spinning" aria-hidden="true" />
            {{ updateButton }}
          </button>
        </div>
      </template>
    </ModalDialog>
    <ModalDialog v-if="imageMcpPrompt && !workspaceBlocked" :title="imageMcpPrompt.mode === 'repair' ? '修复生图' : '生图配置完成'" :close-disabled="imageMcpBusy" @close="closeImageMcp"><p>{{ imageMcpPrompt.mode === 'repair' ? '修复生图会关闭 ChatGPT 客户端。请先保存未完成的工作，修复完成后将重新启动。' : '重启 ChatGPT 后生图功能才能生效。' }}</p><template #actions><div class="modal-actions"><button class="secondary-button" :disabled="imageMcpBusy" @click="closeImageMcp">取消</button><span class="spacer" /><button class="primary-button" :disabled="imageMcpBusy" @click="confirmImageMcp"><LoaderCircle v-if="imageMcpBusy" :size="15" class="spinning" /><span>{{ imageMcpBusy ? '处理中…' : imageMcpPrompt.mode === 'repair' ? '重启并修复' : '立即重启' }}</span></button></div></template></ModalDialog>
    <TransitionGroup name="message" tag="div" class="app-message-region" role="status" aria-live="polite" aria-relevant="additions text"><div v-for="message in messages.messages" :key="message.id" class="app-message-notice"><div class="app-message" :class="`app-message--${message.tone}`" @mouseenter="messages.pauseMessage(message.id)" @mouseleave="messages.resumeMessage(message.id)"><CircleCheck v-if="message.tone === 'success'" class="app-message-icon app-message-icon--success" :size="15" aria-hidden="true" /><CircleAlert v-else-if="message.tone === 'danger'" class="app-message-icon app-message-icon--danger" :size="15" aria-hidden="true" /><TriangleAlert v-else-if="message.tone === 'warning'" class="app-message-icon app-message-icon--warning" :size="15" aria-hidden="true" /><Info v-else class="app-message-icon app-message-icon--info" :size="15" aria-hidden="true" /><span>{{ message.content }}</span></div></div></TransitionGroup>
  </div>
</template>
