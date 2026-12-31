import { invoke, isTauri } from "@tauri-apps/api/core";
import type {
  AppState,
  DiscoveryReport,
  Profile,
  ProviderConfigInput,
  ProviderConfigTemplate,
  ProviderConfigView,
  ProviderSwitchResult,
  ProviderBucket,
  SessionStats,
  ProviderWorkspaceSnapshot,
} from "../types";

export const default711EvBaseUrl = "https://ai-cn.711ev.com/v1";

const now = new Date().toISOString();
const demoProfiles: Profile[] = [
  {
    id: "demo-account",
    name: "当前登录账号",
    kind: "chat_gpt_account",
    codexHome: "~/.codex",
    providerId: "custom",
    appPath: null,
    discoverySource: "Codex 默认目录",
    discoveryState: "active",
    lastSeenAt: now,
    unavailableReason: null,
    providers: [
      { id: "OpenAI-API", sourceFile: "~/.codex/config.toml", active: false },
      { id: "SHUAI-API", sourceFile: "~/.codex/config.toml", active: false },
      { id: "custom", sourceFile: "~/.codex/config.toml", active: true },
    ],
    configProfiles: [],
    createdAt: now,
    updatedAt: now,
  },
  {
    id: "demo-relay",
    name: "开发 API",
    kind: "custom_api",
    codexHome: "~/.codex-development",
    providerId: "relay",
    appPath: null,
    discoverySource: "已发现的存储位置",
    discoveryState: "active",
    lastSeenAt: now,
    unavailableReason: null,
    providers: [
      { id: "openai", sourceFile: "~/.codex-development/config.toml", active: false },
      { id: "relay", sourceFile: "~/.codex-development/config.toml", active: true },
    ],
    configProfiles: [
      {
        name: "development",
        sourceFile: "~/.codex-development/development.config.toml",
        providerId: "relay",
        active: true,
      },
    ],
    createdAt: now,
    updatedAt: now,
  },
];

const demoProviderBuckets: ProviderBucket[] = [
  {
    profileId: "demo-account",
    providerId: "openai",
    isCurrent: false,
    configured: true,
  },
  {
    profileId: "demo-account",
    providerId: "custom",
    isCurrent: true,
    configured: true,
  },
  {
    profileId: "demo-account",
    providerId: "OpenAI-API",
    isCurrent: false,
    configured: true,
  },
  {
    profileId: "demo-account",
    providerId: "SHUAI-API",
    isCurrent: false,
    configured: false,
  },
];

export const backend = {
  async getAppState(): Promise<AppState> {
    if (!isTauri()) {
      return {
        dataDir: "CodexLocalSync.data",
        platform: "browser-preview",
        profiles: demoProfiles,
      };
    }
    return invoke<AppState>("get_app_state");
  },

  async discoverProfiles(): Promise<DiscoveryReport> {
    if (!isTauri()) {
      return {
        candidatesScanned: 6,
        discoveredCount: demoProfiles.length,
        addedCount: 0,
        refreshedCount: demoProfiles.length,
        removedCount: 0,
        unavailableCount: 0,
        issues: [],
        profiles: demoProfiles,
      };
    }
    return invoke<DiscoveryReport>("discover_profiles");
  },

  async providerConfigTemplates(): Promise<ProviderConfigTemplate[]> {
    if (!isTauri()) {
      return [{
        id: "711ev",
        fixedProviderId: "711EV",
        fixedBaseUrl: default711EvBaseUrl,
      }];
    }
    return invoke<ProviderConfigTemplate[]>("provider_config_templates");
  },

  async providerConfigRead(profileId: string, providerId: string): Promise<ProviderConfigView> {
    if (!isTauri()) {
      const isOfficial = providerId.toLocaleLowerCase() === "openai";
      const configured = isOfficial || providerId !== "SHUAI-API";
      return {
        profileId,
        providerId,
        baseUrl: isOfficial ? null : providerId === "711EV" ? default711EvBaseUrl : "https://api.example.com/v1",
        envKey: null,
        requiresOpenaiAuth: isOfficial ? null : true,
        experimentalBearerTokenPresent: !isOfficial,
        authJsonApiKeyPresent: !isOfficial,
        activeKeyFilesMatchDatabase: !isOfficial,
        configFile: "~/.codex/config.toml",
        authFile: "~/.codex/auth.json",
        authKind: isOfficial ? "oauth" : "database_api_key",
        authStorage: "file",
        officialAuthSnapshotStatus: isOfficial ? "available" : "missing",
        officialAuthCapturedAt: null,
        apiKeyMasked: isOfficial ? null : "sk-••••...demo",
        managedByTool: !isOfficial,
        configured,
        canSwitch: configured,
        switchBlockedReason: null,
        hasPendingChanges: false,
        configFingerprint: "preview",
      };
    }
    return invoke<ProviderConfigView>("provider_config_read", { profileId, providerId });
  },

  async providerConfigRevealKey(profileId: string, providerId: string): Promise<string> {
    if (!isTauri()) return "sk-demo-provider-key";
    return invoke<string>("provider_config_reveal_key", { profileId, providerId });
  },

  async providerConfigSave(input: ProviderConfigInput): Promise<ProviderConfigView> {
    if (!isTauri()) {
      return this.providerConfigRead(input.profileId, input.providerId);
    }
    return invoke<ProviderConfigView>("provider_config_save", { input });
  },

  async providerSwitch(profileId: string, providerId: string): Promise<ProviderSwitchResult> {
    if (!isTauri()) {
      return {
        profileId,
        providerId,
        configFile: "~/.codex/config.toml",
        authFile: "~/.codex/auth.json",
        restarted: false,
        warning: null,
      };
    }
    return invoke<ProviderSwitchResult>("provider_switch", { profileId, providerId });
  },

  async restartCodexClient(profileId: string): Promise<boolean> {
    if (!isTauri()) return true;
    return invoke<boolean>("restart_codex_client", { profileId });
  },

  async providerWorkspace(profileId: string): Promise<ProviderWorkspaceSnapshot> {
    if (!isTauri()) {
      if (profileId === "demo-relay") {
        return { providerBuckets: [
          { profileId, providerId: "openai", configured: true, isCurrent: false },
          { profileId, providerId: "relay", configured: true, isCurrent: true },
        ] };
      }
      return { providerBuckets: demoProviderBuckets.map((bucket) => ({ ...bucket, profileId })) };
    }
    return invoke<ProviderWorkspaceSnapshot>("provider_workspace", { profileId });
  },

  async providerSessionStats(profileId: string): Promise<SessionStats> {
    if (!isTauri()) {
      return {
        providers: profileId === "demo-relay" ? {
          openai: { activeRootThreadCount: 1, archivedThreadCount: 0, internalThreadCount: 0, totalBytes: 1024 },
          relay: { activeRootThreadCount: 2, archivedThreadCount: 0, internalThreadCount: 0, totalBytes: 2048 },
        } : {
          openai: { activeRootThreadCount: 0, archivedThreadCount: 0, internalThreadCount: 0, totalBytes: 0 },
          custom: { activeRootThreadCount: 3, archivedThreadCount: 0, internalThreadCount: 1, totalBytes: 682424 },
          "OpenAI-API": { activeRootThreadCount: 9, archivedThreadCount: 1, internalThreadCount: 1, totalBytes: 1984523 },
          "SHUAI-API": { activeRootThreadCount: 6, archivedThreadCount: 0, internalThreadCount: 1, totalBytes: 68004 },
        },
        warning: null,
      };
    }
    return invoke<SessionStats>("provider_session_stats", { profileId });
  },
};
