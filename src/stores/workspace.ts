import { computed, nextTick, ref, watch } from "vue";
import { defineStore } from "pinia";
import { backend } from "../services/backend";
import { useMessageStore } from "./messages";
import type { AppState, ProviderBucket, ProviderConfigInput, ProviderConfigView, ProviderCounts } from "../types";

const PROVIDER_SWITCH_MIN_MS = 500;
const errorText = (reason: unknown) => reason instanceof Error ? reason.message : String(reason);

export const useWorkspaceStore = defineStore("workspace", () => {
  const messages = useMessageStore();
  const appState = ref<AppState | null>(null);
  const providerBuckets = ref<ProviderBucket[]>([]);
  const activeProfileId = ref<string | null>(null);
  const providerConfigSwitching = ref(false);
  const error = ref<string | null>(null);
  const details = ref(new Map<string, { config: ProviderConfigView; apiKey: string | null }>());
  const failures = ref(new Map<string, string>());
  const counts = ref(new Map<string, ProviderCounts>());
  const profiles = computed(() => appState.value?.profiles.filter((p) =>
    p.discoveryState === "active" || p.discoveryState === "pending") ?? []);
  const activeProfile = computed(() => profiles.value.find((p) => p.id === activeProfileId.value));
  const currentProviderId = computed(() => providerBuckets.value.find((p) => p.isCurrent)?.providerId ?? null);
  let generation = 0;
  let statsRequest = 0;
  const cardRequests = new Map<string, number>();

  function clearCards() {
    generation++;
    statsRequest++;
    cardRequests.clear();
    providerBuckets.value = [];
    details.value.clear();
    failures.value.clear();
    counts.value.clear();
    error.value = null;
    messages.removeMessage("session-stats");
    messages.removeMessage("profile-issue");
  }

  watch(activeProfileId, clearCards, { flush: "sync" });

  async function discover() {
    const epoch = generation;
    const state = appState.value ?? await backend.getAppState();
    const report = await backend.discoverProfiles();
    if (epoch !== generation) return false;
    appState.value = { ...state, profiles: report.profiles };
    if (!activeProfile.value) activeProfileId.value = profiles.value[0]?.id ?? null;
    const issue = report.issues.find((item) => item.profileId === activeProfileId.value);
    if (issue) messages.showMessage(issue.message, "warning", { key: "profile-issue" });
    else messages.removeMessage("profile-issue");
    return true;
  }

  async function loadDetail(bucket: ProviderBucket, request: number) {
    const { profileId, providerId } = bucket;
    const current = () => profileId === activeProfileId.value && cardRequests.get(providerId) === request;
    try {
      const config = await backend.providerConfigRead(profileId, providerId);
      if (!current()) return;
      const apiKey = providerId !== "openai" && config.configured && config.apiKeyMasked
        ? await backend.providerConfigRevealKey(profileId, providerId) : null;
      if (current()) {
        details.value.set(providerId, { config, apiKey });
        failures.value.delete(providerId);
      }
    } catch (reason) {
      if (current()) {
        details.value.delete(providerId);
        failures.value.set(providerId, errorText(reason));
      }
    }
  }

  async function loadCounts(profileId: string, cards: ProviderBucket[], request: number) {
    const sequence = ++statsRequest;
    let warning: string | null;
    try {
      const result = await backend.providerSessionStats(profileId);
      if (profileId !== activeProfileId.value) return;
      for (const { providerId } of cards) {
        if (cardRequests.get(providerId) !== request) continue;
        const value = result.providers[providerId];
        if (value) counts.value.set(providerId, value);
      }
      warning = result.warning;
    } catch {
      warning = "会话统计暂不可用，请刷新后重试";
    }
    if (sequence !== statsRequest || profileId !== activeProfileId.value) return;
    if (warning) messages.showMessage(warning, "warning", { key: "session-stats" });
    else messages.removeMessage("session-stats");
  }

  // Only the configured list is needed to open the workspace. A slow rollout
  // scan or a single unavailable credential must not hold the other cards.
  let nextRequest = 0;
  async function refreshProviders(singleId?: string) {
    const profileId = activeProfileId.value;
    if (!profileId) return false;
    const request = ++nextRequest;
    const epoch = singleId ? generation : ++generation;
    const current = () => epoch === generation && profileId === activeProfileId.value;
    error.value = null;
    try {
      const { providerBuckets: buckets } = await backend.providerWorkspace(profileId);
      if (!current()) return false;
      if (singleId && (cardRequests.get(singleId) ?? 0) > request) return false;
      const fresh = buckets.find((p) => p.providerId === singleId);
      const currentId = buckets.find((p) => p.isCurrent)?.providerId ?? null;
      const index = providerBuckets.value.findIndex((p) => p.providerId === singleId);
      const single = fresh && index >= 0 && currentId === currentProviderId.value;
      const cards = single ? [fresh] : buckets;
      if (single) {
        providerBuckets.value[index] = fresh;
      } else {
        providerBuckets.value = buckets;
        cardRequests.clear();
        details.value.clear();
        failures.value.clear();
        counts.value.clear();
      }
      for (const card of cards) {
        const id = card.providerId;
        cardRequests.set(id, request);
        details.value.delete(id);
        failures.value.delete(id);
        counts.value.delete(id);
        void loadDetail(card, request);
      }
      void loadCounts(profileId, cards, request);
      return true;
    } catch (reason) {
      if (current()) {
        if (!singleId) clearCards();
        error.value = errorText(reason);
      }
      return false;
    }
  }

  async function saveProviderConfig(input: ProviderConfigInput) {
    if (activeProfileId.value !== input.profileId || !activeProfile.value) throw new Error("未选择配置目录");
    if (providerBuckets.value.some((p) => p.providerId === input.providerId) && !details.value.has(input.providerId)) {
      throw new Error("该供应商详情尚未加载成功，请刷新后重试");
    }
    return backend.providerConfigSave(input);
  }

  async function switchProvider(providerId: string) {
    const profileId = activeProfileId.value;
    if (!profileId || providerConfigSwitching.value) throw new Error("未选择存储位置或供应商切换正在进行");
    const startedAt = Date.now();
    providerConfigSwitching.value = true;
    try {
      await nextTick();
      if (profileId !== activeProfileId.value) throw new Error("当前配置目录已变化，请重新选择");
      const result = await backend.providerSwitch(profileId, providerId);
      if (profileId === activeProfileId.value) await refreshProviders();
      if (profileId === activeProfileId.value && activeProfile.value) {
        activeProfile.value.discoveryState = "active";
        activeProfile.value.providerId = result.providerId;
      }
      return result;
    } finally {
      const remaining = PROVIDER_SWITCH_MIN_MS - (Date.now() - startedAt);
      if (remaining > 0) await new Promise<void>((resolve) => window.setTimeout(resolve, remaining));
      providerConfigSwitching.value = false;
    }
  }

  return {
    appState, activeProfileId, activeProfile, profiles, currentProviderId, providerBuckets,
    details, failures, counts, providerConfigSwitching, error, discover, clearCards,
    refreshProviders, saveProviderConfig, switchProvider,
  };
});
